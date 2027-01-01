#!/bin/sh
# smb-test.sh - TheTaaJ's SMB client (TheTaaJ smb-1, K302: smbfs and the
# `smb` command) against Samba on this host, through QEMU's own network
# (the host is 10.0.2.2).
#
#   usage: smb-test.sh IMAGE DISK LOG
#
# The Samba server is the test's own (TheTaaJ's tools/smb-server.sh): no
# root, on a free port of 127.0.0.1, its files in LOG.d, serving as
# whoever runs the test with a password made here. smbd is the host's,
# or SAMBA_ROOT's (Ubuntu's .debs unpacked, the smb-1 journal's testing
# note); the test is passed over, and says so, when there is none.
#
# Two proxies of the test's own stand between the machine and smbd: each
# passes the bytes on until 1 MiB has come from the server on one
# connection, then "cut" closes both ends (a server killed mid-read) and
# "quiet" sends nothing more and closes nothing (a server hung).
#
# Typed at the machine's shell (the passwords put on the disk as /pass
# and /wrong):
#
#   smb mount //10.0.2.2/share user U port P as box < /wrong
#                       refused: the wrong password (exit 3)
#   smb mount //10.0.2.2/share user U port P as box < /pass
#                       mounted, encrypted (AES-128-GCM or
#                       AES-256-GCM: Samba picks by its own order)
#   ls, cat             the share's files
#   cp big.bin /big.bin a 4 MiB file read, its SHA-256 checked after the
#                       boot (the disk read on the host)
#   cp big.bin big.copy read and written back, checked on the host
#   cp /welcome from-taaj.txt, mv it to moved.txt, mkdir made,
#   rm gone.txt         each checked on the host
#   echo > redir.txt    the shell's redirect (requests, not a stream), checked on the host
#   smb mount //10.0.2.2/secret ... as sec
#                       the share Samba requires encryption on
#   smb mount ... port CUT as cut, cp big.bin
#                       the server gone mid-read: cp fails, the mount is
#                       down, and the next ls fails at once
#   smb mount ... port QUIET as quiet, cp big.bin
#                       the server silent mid-read: cp fails within the
#                       8 s an exchange may take
#   smb list, smb unmount box, ls /mnt/smb

set -u
IMAGE=$1
DISK=$2
LOG=$3
HERE=$(dirname "$0")
ROOT=$(cd "$HERE/../../.." && pwd)

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

said() {
    grep -aEq "$1" "$LOG" || fail "$2"
}

# keys WORDS: a command line as the names of the keys that type it.
keys() {
    python3 -I -c '
import sys
names = {" ": "spc", "-": "minus", ".": "dot", ":": "shift-semicolon", "@": "shift-2", "=": "equal", "/": "slash", "_": "shift-minus", "<": "shift-comma", ">": "shift-dot"}
print(" ".join(names.get(c, "shift-" + c.lower() if c.isupper() else c) for c in sys.argv[1]))
' "$1"
}

TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
WORK=$(cd "$(dirname "$LOG")" && pwd)/$(basename "$LOG").d
rm -rf "$WORK"
mkdir -p "$WORK/samba"

free_port() {
    python3 -I -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])'
}

password=$(python3 -I -c 'import secrets; print(secrets.token_hex(12))')
user=$(id -un)
port=$(free_port)
cut_port=$(free_port)
quiet_port=$(free_port)

# The share's files: made before smbd starts (share/ is its path).
mkdir -p "$WORK/samba/share"
printf 'Hello from Samba\n' > "$WORK/samba/share/hello.txt"
printf 'to be removed\n' > "$WORK/samba/share/gone.txt"
head -c 4194304 /dev/urandom > "$WORK/samba/share/big.bin"
big_sum=$(sha256sum < "$WORK/samba/share/big.bin" | cut -d' ' -f1)

printf '%s\n' "$password" > "$WORK/pass"
printf 'not-%s\n' "$password" > "$WORK/wrong"
"$TFSTOOL" put "$DISK" pass "$WORK/pass" > /dev/null || fail "cannot put the password on the disk"
"$TFSTOOL" put "$DISK" wrong "$WORK/wrong" > /dev/null || fail "cannot put the wrong password on the disk"

# The servers end with the test (as ssh-test.sh's): each started with
# every descriptor above 2 closed, and stopped by the trap.
servers=""
trap '[ -n "$servers" ] && kill -TERM $servers 2>/dev/null' EXIT INT TERM
python3 -I -c 'import os, sys; os.closerange(3, os.sysconf("SC_OPEN_MAX")); os.execvp(sys.argv[1], sys.argv[1:])' \
    sh "$ROOT/tools/smb-server.sh" "$WORK/samba" "$port" "$password" < /dev/null > "$LOG.smbd" 2>&1 &
smbd_pid=$!
servers="$servers $smbd_pid"
ticks=0
until python3 -I -c 'import socket, sys; socket.create_connection(("127.0.0.1", int(sys.argv[1])), 1)' "$port" 2> /dev/null; do
    if ! kill -0 "$smbd_pid" 2> /dev/null; then
        if grep -q 'no smbd' "$LOG.smbd"; then
            echo "SKIPPED: no smbd here (SAMBA_ROOT=DIR names an unpacked Samba): the SMB boot test did not run"
            exit 0
        fi
        cat "$LOG.smbd"
        fail "smbd ended before it listened on $port"
    fi
    ticks=$((ticks + 1))
    [ $ticks -lt 300 ] || { cat "$LOG.smbd"; fail "smbd did not listen on $port"; }
    sleep 0.1
done
samba_version=$(LD_LIBRARY_PATH=${SAMBA_ROOT:+$SAMBA_ROOT/usr/lib/x86_64-linux-gnu:$SAMBA_ROOT/usr/lib/x86_64-linux-gnu/samba} "${SAMBA_ROOT:-}/usr/sbin/smbd" --version 2>/dev/null)

# proxy MODE PORT: cut or quiet, as the header says.
cat > "$WORK/proxy.py" <<'EOF'
import socket, sys, threading
mode, port, server = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
LIMIT = 1 << 20
listener = socket.socket()
listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
listener.bind(("127.0.0.1", port))
listener.listen(4)
held = []
def pipe(source, sink, counted):
    sent = 0
    try:
        while True:
            data = source.recv(65536)
            if not data:
                break
            if counted and sent + len(data) > LIMIT:
                sink.sendall(data[:LIMIT - sent])
                print("proxy %s: %d bytes from the server, then %s" % (mode, LIMIT, "closed" if mode == "cut" else "silence"), flush=True)
                if mode == "cut":
                    source.close()
                    sink.shutdown(socket.SHUT_RDWR)
                    sink.close()
                else:
                    held.extend([source, sink])
                    threading.Event().wait()
                return
            sink.sendall(data)
            sent += len(data)
    except OSError:
        pass
    try:
        sink.shutdown(socket.SHUT_WR)
    except OSError:
        pass
while True:
    client, _ = listener.accept()
    upstream = socket.create_connection(("127.0.0.1", server))
    threading.Thread(target=pipe, args=(client, upstream, False), daemon=True).start()
    threading.Thread(target=pipe, args=(upstream, client, True), daemon=True).start()
EOF
for mode in cut quiet; do
    if [ $mode = cut ]; then at=$cut_port; else at=$quiet_port; fi
    python3 -I "$WORK/proxy.py" $mode "$at" "$port" < /dev/null > "$LOG.$mode" 2>&1 &
    servers="$servers $!"
done
sleep 0.5

share="//10.0.2.2/share user $user port $port"
in_box=/mnt/smb/box/share
rm -f "$LOG"
KEYS="$(keys "smb mount $share as box < /wrong") ret ~~ \
$(keys "smb mount $share as box < /pass") ret ~~ \
$(keys "smb list") ret ~ \
$(keys "ls $in_box") ret ~ \
$(keys "cat $in_box/hello.txt") ret ~ \
$(keys "cp $in_box/big.bin /big.bin") ret ~~ \
$(keys "cp $in_box/big.bin $in_box/big.copy") ret ~~ \
$(keys "cp /welcome $in_box/from-taaj.txt") ret ~ \
$(keys "mv $in_box/from-taaj.txt $in_box/moved.txt") ret ~ \
$(keys "mkdir $in_box/made") ret ~ \
$(keys "rm $in_box/gone.txt") ret ~ \
$(keys "echo redirected > $in_box/redir.txt") ret ~ \
$(keys "ls $in_box") ret ~ \
$(keys "smb mount //10.0.2.2/secret user $user port $port as sec < /pass") ret ~~ \
$(keys "cat /mnt/smb/sec/secret/hello.txt") ret ~ \
$(keys "smb mount //10.0.2.2/share user $user port $cut_port as cut < /pass") ret ~~ \
$(keys "cp /mnt/smb/cut/share/big.bin /cut.bin") ret ~~ \
$(keys "ls /mnt/smb/cut/share") ret ~ \
$(keys "smb mount //10.0.2.2/share user $user port $quiet_port as quiet < /pass") ret ~~ \
$(keys "cp /mnt/smb/quiet/share/big.bin /quiet.bin") ret ~~ \
$(keys "smb list") ret ~ \
$(keys "smb unmount box") ret ~ \
$(keys "ls /mnt/smb") ret ~ \
$(keys 'echo smb checked') ret ~"

echo "Booting on QEMU's own network, for SMB to smbd on port $port (log: $LOG)..."
DISK="$DISK" SMP=2 KEYS="$KEYS" QEMU_ARGS="-netdev user,id=n0 -device virtio-net-pci,netdev=n0" \
    "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 240

p="10\.0\.2\.2:$port"
said '^\[smbfs\] ready: SMB 3\.1\.1 shares at /mnt/smb' "smbfs did not start"
said "^smb: $p: the server refused the user or password \(logon failure, 0xc000006d\)" "the wrong password was not refused as such"
said "^\[smbfs\] mounted //10\.0\.2\.2:$port/share at /mnt/smb/box/share \(AES-(128|256)-GCM\)" "the share was not mounted, encrypted with AES-GCM"
said "^box  //10\.0\.2\.2:$port/share  as $user  SMB 3\.1\.1, encrypted with AES-(128|256)-GCM  up" "smb list did not say the mount"
cipher=$(grep -aEo "mounted //10\.0\.2\.2:$port/share at /mnt/smb/box/share \(AES-[0-9]+-GCM" "$LOG" | head -1 | grep -o 'AES-[0-9]*-GCM')
said '^Hello from Samba' "the share's file could not be read"
said '^\[smbfs\] mounted //10\.0\.2\.2:[0-9]+/secret at /mnt/smb/sec/secret' "the share that requires encryption was not mounted"
[ "$(grep -ac '^Hello from Samba' "$LOG")" -ge 2 ] || fail "the file was not read through the encrypted-only share"
said '^smb checked\s*$' "the last line did not run: something hung"

# The server gone mid-read: cp failed (the mount down), and the ls after
# it failed at once.
# (The proxies' own words are in their logs, not the machine's.)
grep -aq '^proxy cut: 1048576 bytes from the server, then closed' "$LOG.cut" || fail "the cut proxy never cut"
grep -aq '^proxy quiet: 1048576 bytes from the server, then silence' "$LOG.quiet" || fail "the quiet proxy never went silent"
said "^\[smbfs\] cut \(//10\.0\.2\.2:$cut_port/share\) is down: the server closed the connection" "smbfs did not take the mount down when the server went"
grep -aEq '^cp: .*cut\.bin|^cp: .*/mnt/smb/cut/share/big\.bin' "$LOG" || fail "cp did not fail when the server went"
said "^ls: .*/mnt/smb/cut/share" "ls of a mount that is down did not fail"
# The server silent: the exchange's 8 s, then down.
said "^\[smbfs\] quiet \(//10\.0\.2\.2:$quiet_port/share\) is down: the server did not answer in time" "smbfs did not give up on a silent server"
said "^\[smbfs\] unmounted box" "smb unmount did not unmount"
# What ls and the second smb list said, in the order typed (each line
# the shell runs is in the log as `[shell] line: "..."`).
LISTED=$(awk '/\[shell\] line: "ls \/mnt\/smb\/box\/share"/ { n++ } n == 1 { print }' "$LOG" | sed '/\[shell\] ran/q')
printf '%s\n' "$LISTED" | grep -aEq '(^| )hello\.txt' || fail "ls did not list hello.txt on the share"
printf '%s\n' "$LISTED" | grep -aEq '(^| )big\.bin' || fail "ls did not list big.bin on the share"
printf '%s\n' "$LISTED" | grep -aEq '(^| )gone\.txt' || fail "ls did not list gone.txt on the share before rm"
AFTER=$(awk '/\[shell\] line: "ls \/mnt\/smb\/box\/share"/ { n++ } n == 2 { print }' "$LOG" | sed '/smb mount /q')
printf '%s\n' "$AFTER" | grep -aEq '(^| )moved\.txt' || fail "ls after the changes did not list moved.txt"
printf '%s\n' "$AFTER" | grep -aEq '(^| )made/?' || fail "ls after the changes did not list made"
! printf '%s\n' "$AFTER" | grep -aEq '(^| )gone\.txt' || fail "ls after rm still listed gone.txt"
printf '%s\n' "$AFTER" | grep -aEq '(^| )redir\.txt' || fail "ls after the redirect did not list redir.txt"
said "^cut  //10\.0\.2\.2:$cut_port/share  as $user  SMB 3\.1\.1, .*  down: the server closed the connection" "smb list did not say cut is down, and why"
said "^quiet  //10\.0\.2\.2:$quiet_port/share  as $user  SMB 3\.1\.1, .*  down: the server did not answer in time" "smb list did not say quiet is down, and why"
# The last ls /mnt/smb: the mounts left, box gone.
LAST=$(awk '/\[shell\] line: "ls \/mnt\/smb"/ { n = 1; next } /smb checked/ { n = 0 } n { print }' "$LOG")
for name in sec cut quiet; do
    printf '%s\n' "$LAST" | grep -aEq "(^| )$name/?" || fail "ls /mnt/smb did not list $name"
done
! printf '%s\n' "$LAST" | grep -aEq '(^| )box/?' || fail "ls /mnt/smb still listed box after smb unmount"

# On the host: what the machine wrote, renamed, made and removed.
share_dir="$WORK/samba/share"
[ "$(sha256sum < "$share_dir/big.copy" 2>/dev/null | cut -d' ' -f1)" = "$big_sum" ] || fail "big.copy, written back through the share, is not big.bin"
"$TFSTOOL" get "$DISK" big.bin > "$WORK/big.got" 2>/dev/null || fail "/big.bin was not written on the machine's disk"
[ "$(sha256sum < "$WORK/big.got" | cut -d' ' -f1)" = "$big_sum" ] || fail "/big.bin, read from the share, is not big.bin (SHA-256)"
[ "$(cat "$share_dir/moved.txt" 2>/dev/null)" = "Hello from the host" ] || fail "from-taaj.txt was not written and renamed to moved.txt"
[ ! -e "$share_dir/from-taaj.txt" ] || fail "from-taaj.txt is still there after mv"
[ -d "$share_dir/made" ] || fail "mkdir did not make the directory on the share"
[ ! -e "$share_dir/gone.txt" ] || fail "rm did not remove gone.txt"
[ "$(cat "$share_dir/redir.txt" 2>/dev/null)" = "redirected" ] || fail "the shell's redirect to the share did not write redir.txt"
# smbd itself said nothing was signed wrongly or refused.
! grep -aqi 'signature.*fail\|bad smb2 signature' "$LOG.smbd" "$WORK/samba/log/"* 2>/dev/null || fail "smbd logged a bad signature"

echo "SMB checked against ${samba_version:-Samba}: mount ($cipher), list, a 4 MiB read (SHA-256), write, rename, mkdir, rm, a redirect, an encryption-required share, a wrong password refused, a server gone and a server silent mid-read"
