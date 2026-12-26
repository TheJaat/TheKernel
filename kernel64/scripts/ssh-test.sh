#!/bin/sh
# ssh-test.sh - TheTaaJ's ssh client (TheTaaJ ssh-1, K185) to OpenSSH's
# sshd on this host, through QEMU's own network (the host is 10.0.2.2).
#
#   usage: ssh-test.sh ARCH IMAGE DISK LOG
#
# ARCH, IMAGE and DISK as for tls-test.sh. The sshd is our own: no root,
# on a free port of 127.0.0.1, with a configuration, a host key and an
# authorized_keys made here, in LOG.d; it can log in only as whoever
# runs the test. Passed over, and said so, if there is no sshd (SSHD
# names one, else /usr/sbin/sshd).
#
# Typed at the machine's shell (the keys put on the disk as id_ed25519
# and stranger):
#
#   ssh -i id_ed25519 -p PORT -o UserKnownHostsFile=known_hosts USER@10.0.2.2 uname -s
#                       refused: the host's key is not known yet
#   ssh -v -i id_ed25519 -p PORT -o UserKnownHostsFile=known_hosts
#       -o StrictHostKeyChecking=accept-new USER@10.0.2.2 uname -s
#                       the key taken and added to known_hosts; the
#                       command's output, Linux. -v names the method:
#                       mlkem768x25519-sha256, sshd's default
#   ssh -i id_ed25519 -p PORT -o UserKnownHostsFile=known_hosts USER@10.0.2.2 uname -n
#                       the key known now: the host's name
#   ssh -i stranger -p PORT -o UserKnownHostsFile=known_hosts USER@10.0.2.2 uname -n
#                       refused: a key sshd does not have
#   ssh -i id_ed25519 -p PORT2 -o UserKnownHostsFile=known_hosts
#       -o StrictHostKeyChecking=accept-new USER@10.0.2.2 uname -n
#                       refused: a second sshd, whose host key is not the
#                       one known_hosts (put on the disk) has for it - a
#                       changed key, which accept-new never takes
#   ssh -v -i id_ed25519 -p PORT3 -o UserKnownHostsFile=known_hosts
#       -o StrictHostKeyChecking=accept-new USER@10.0.2.2 sh BULK
#                       a third sshd, with RekeyLimit 32K: it asks for a
#                       new key exchange every 32 KiB (ssh-rekey-1), so
#                       several while BULK (a script here) sends 300000
#                       zero bytes; -v's last line says all of them came,
#                       and through how many new exchanges
#   ssh -y -i id_ecdsa  ECDSA P-256 (TheTaaJ ssh-ecdsa-1): the public line
#                       of ssh-keygen's key file, as id_ecdsa.pub has it
#   ssh -v -i id_ecdsa -p PORT4 -o UserKnownHostsFile=known_hosts
#       -o StrictHostKeyChecking=accept-new USER@10.0.2.2 echo ecdsa ran
#                       a fourth sshd, whose only host key type is
#                       ecdsa-sha2-nistp256: its key's signature checked
#                       (-v names it), taken with accept-new; and the
#                       ECDSA user key let in (sshd's log says ECDSA)
#   ssh -v -i id_ed25519 -p PORT5 -o UserKnownHostsFile=known_hosts
#       USER@10.0.2.2 echo known ecdsa
#                       a fifth sshd with both host keys, known_hosts
#                       holding its ECDSA line alone: ssh asks for the
#                       type it knows first, and is let in

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
HERE=$(dirname "$0")

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

said() {
    grep -aEq "$1" "$LOG" || fail "$2"
}

SSHD=${SSHD:-/usr/sbin/sshd}
if [ ! -x "$SSHD" ]; then
    echo "no sshd here ($SSHD): the ssh boot test is passed over (SSHD=PATH names one)"
    exit 0
fi

# keys WORDS: a command line as the names of the keys that type it.
keys() {
    python3 -I -c '
import sys
names = {" ": "spc", "-": "minus", ".": "dot", ":": "shift-semicolon", "@": "shift-2", "=": "equal", "/": "slash", "_": "shift-minus"}
print(" ".join(names.get(c, "shift-" + c.lower() if c.isupper() else c) for c in sys.argv[1]))
' "$1"
}

ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
# Absolute: sshd reads a relative AuthorizedKeysFile from the home directory.
WORK=$(cd "$(dirname "$LOG")" && pwd)/$(basename "$LOG").d
rm -rf "$WORK"
mkdir -p "$WORK"
for key in host changed-host user stranger; do
    ssh-keygen -q -t ed25519 -N '' -C "ssh-test $key" -f "$WORK/$key" || fail "ssh-keygen"
done
for key in host_ecdsa user_ecdsa; do
    ssh-keygen -q -t ecdsa -b 256 -N '' -C "ssh-test $key" -f "$WORK/$key" || fail "ssh-keygen"
done
cat "$WORK/user.pub" "$WORK/user_ecdsa.pub" > "$WORK/authorized_keys"
"$TFSTOOL" put "$DISK" id_ed25519 "$WORK/user" > /dev/null || fail "cannot put the key on the disk"
"$TFSTOOL" put "$DISK" id_ecdsa "$WORK/user_ecdsa" > /dev/null || fail "cannot put the ECDSA key on the disk"
"$TFSTOOL" put "$DISK" stranger "$WORK/stranger" > /dev/null || fail "cannot put the stranger's key on the disk"

free_port() {
    python3 -I -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])'
}

# The servers must end with the test, and must not hold what the test was
# given (tls-test.sh): each started with every descriptor above 2 closed,
# from this shell so that its pid is known (-D: sshd itself, not a
# daemon it forks), and stopped by the trap however the script ends.
servers=""
trap '[ -n "$servers" ] && kill -TERM $servers 2>/dev/null' EXIT INT TERM
# sshd NAME PORT HOSTKEY [LINE...]: an sshd of the test's own, its log
# LOG.NAME, each LINE added to its configuration.
sshd() {
    sshd_name=$1 sshd_port=$2 sshd_key=$3
    shift 3
    # Its own lines first: sshd takes the first value of each keyword.
    : > "$WORK/${sshd_name}_config"
    for line in "$@"; do
        echo "$line" >> "$WORK/${sshd_name}_config"
    done
    set -- "$sshd_name" "$sshd_port" "$sshd_key"
    cat >> "$WORK/$1_config" <<EOF
Port $2
ListenAddress 127.0.0.1
HostKey $WORK/$3
AuthorizedKeysFile $WORK/authorized_keys
PidFile $WORK/$1.pid
PasswordAuthentication no
KbdInteractiveAuthentication no
UsePAM no
StrictModes no
LogLevel VERBOSE
EOF
    python3 -I -c 'import os, sys; os.closerange(3, os.sysconf("SC_OPEN_MAX")); os.execvp(sys.argv[1], sys.argv[1:])' \
        "$SSHD" -D -e -f "$WORK/$1_config" < /dev/null > "$LOG.$1" 2>&1 &
    servers="$servers $!"
    ticks=0
    until python3 -I -c 'import socket, sys; socket.create_connection(("127.0.0.1", int(sys.argv[1])), 1)' "$2" 2> /dev/null; do
        ticks=$((ticks + 1))
        [ $ticks -lt 100 ] || { cat "$LOG.$1"; fail "sshd $1 did not listen on $2"; }
        sleep 0.1
    done
}
port=$(free_port)
sshd sshd "$port" host
# A second, with another host key, which known_hosts on the disk says
# has the first one's: a changed key, refused even with accept-new.
changed_port=$(free_port)
sshd changed "$changed_port" changed-host
echo "[10.0.2.2]:$changed_port $(cut -d' ' -f1-2 "$WORK/host.pub")" > "$WORK/known_hosts"
# A third, the first's host key, that asks for a new key exchange every
# 32 KiB either way; DEBUG says each KEXINIT it sends (ssh-rekey-1).
rekey_port=$(free_port)
sshd rekey "$rekey_port" host "RekeyLimit 32K" "LogLevel DEBUG"
# A fourth, with an ECDSA P-256 host key alone (ssh-ecdsa-1).
ecdsa_port=$(free_port)
sshd ecdsa "$ecdsa_port" host_ecdsa "HostKeyAlgorithms ecdsa-sha2-nistp256"
# A fifth, with both host keys, known_hosts on the disk holding its
# ECDSA line alone: ssh must ask for the type it knows first (as
# OpenSSH does), or it is shown the Ed25519 key and refuses it as
# changed (ssh-ecdsa-1's review).
both_port=$(free_port)
sshd both "$both_port" host_ecdsa "HostKey $WORK/host"
echo "[10.0.2.2]:$both_port $(cut -d' ' -f1-2 "$WORK/host_ecdsa.pub")" >> "$WORK/known_hosts"
# What it sends, as a script: typed at the machine, a command's quotes,
# pipe and > did not reach its shell in this test. Zeros: the console
# shows nothing for them, where 300 KB of text took it a while.
echo 'head -c 300000 /dev/zero' > "$WORK/bulk"
"$TFSTOOL" put "$DISK" known_hosts "$WORK/known_hosts" > /dev/null || fail "cannot put known_hosts on the disk"

user=$(id -un)
known="-p $port -o UserKnownHostsFile=known_hosts $user@10.0.2.2"
rm -f "$LOG"
KEYS="$(keys "ssh -i id_ed25519 $known uname -s") ret ~~ \
$(keys "ssh -v -i id_ed25519 -o StrictHostKeyChecking=accept-new $known uname -s") ret ~~ \
$(keys "ssh -i id_ed25519 $known uname -n") ret ~~ \
$(keys "ssh -i stranger $known uname -n") ret ~~ \
$(keys "ssh -i id_ed25519 -p $changed_port -o UserKnownHostsFile=known_hosts -o StrictHostKeyChecking=accept-new $user@10.0.2.2 uname -n") ret ~~ \
$(keys "ssh -v -i id_ed25519 -p $rekey_port -o UserKnownHostsFile=known_hosts -o StrictHostKeyChecking=accept-new $user@10.0.2.2 sh $WORK/bulk") ret ~~ \
$(keys "ssh -y -i id_ecdsa") ret ~ \
$(keys "ssh -v -i id_ecdsa -p $ecdsa_port -o UserKnownHostsFile=known_hosts -o StrictHostKeyChecking=accept-new $user@10.0.2.2 echo ecdsa ran") ret ~~ \
$(keys "ssh -v -i id_ed25519 -p $both_port -o UserKnownHostsFile=known_hosts $user@10.0.2.2 echo known ecdsa") ret ~~ \
$(keys 'echo ssh checked') ret ~"
NETDEV="user,id=n0"

echo "Booting $ARCH on QEMU's own network, for SSH to sshd on port $port (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$KEYS" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0 -netdev $NETDEV -device virtio-net-device,netdev=n0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 90
else
    DISK="$DISK" SMP=1 KEYS="$KEYS" QEMU_ARGS="-netdev $NETDEV -device virtio-net-pci,netdev=n0" \
        "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 90
fi

host="\[10\.0\.2\.2\]:$port"
said "^ssh: $host's key \(SHA256:[A-Za-z0-9+/]{43}\) is not in known_hosts" "ssh took a host key it did not know"
said "^ssh: added $host's key \(SHA256:[A-Za-z0-9+/]{43}\) to known_hosts" "ssh did not add the host's key with accept-new"
said "^ssh: SSH-2\.0-OpenSSH_[^;]*; mlkem768x25519-sha256, chacha20-poly1305@openssh\.com out, chacha20-poly1305@openssh\.com in; host key SHA256:" \
    "ssh -v did not agree on ML-KEM and ChaCha20-Poly1305 with sshd"
[ "$(grep -ac '^Linux' "$LOG")" -ge 1 ] || fail "uname -s's output did not come back"
said "^$(uname -n | sed 's/\./\\./g')" "uname -n's output did not come back (the key known by then)"
said "^ssh: the server refused the key \(it takes: publickey\)" "sshd took a key it does not have"
said "^ssh: \[10\.0\.2\.2\]:$changed_port's key \(SHA256:[A-Za-z0-9+/]{43}\) is NOT the one in known_hosts" \
    "ssh took a changed host key (with accept-new)"
said '^ssh checked' "the shell did not go on after ssh"
[ "$(grep -c 'Accepted publickey for' "$LOG.sshd")" -eq 2 ] || { cat "$LOG.sshd"; fail "sshd did not accept the key twice"; }
grep -q 'Accepted publickey for' "$LOG.changed" && fail "ssh logged in to the sshd whose key changed"
# Re-keying: every byte through several new key exchanges sshd asked for.
# (Not at a line's start: the zeros, which end in no new line, come first.)
grep -q 'Accepted publickey for' "$LOG.rekey" || { cat "$LOG.rekey"; fail "sshd with RekeyLimit did not accept the key"; }
said 'ssh: 300000 bytes of output, ([2-9]|[1-9][0-9]+) new key exchanges the server asked for' \
    "the 300000 bytes did not all come through two or more new key exchanges"
exchanges=$(grep -c 'SSH2_MSG_KEXINIT sent' "$LOG.rekey")
[ "$exchanges" -ge 3 ] || { tail -40 "$LOG.rekey"; fail "sshd sent $exchanges KEXINITs: no new key exchanges to test"; }
# ECDSA P-256 (ssh-ecdsa-1): the key file's public line; the fourth
# sshd's ECDSA host key checked and taken; the ECDSA user key let in.
said "^$(cut -d' ' -f1-2 "$WORK/user_ecdsa.pub" | sed 's/[+.]/\\&/g')" "ssh -y did not print the ECDSA key's public line"
ecdsa_host_print=$(ssh-keygen -l -f "$WORK/host_ecdsa.pub" | cut -d' ' -f2)
said "^ssh: added \[10\.0\.2\.2\]:$ecdsa_port's key \($(echo "$ecdsa_host_print" | sed 's/[+.]/\\&/g')\) to known_hosts" "ssh did not take the ECDSA host key with accept-new"
said "host key $(echo "$ecdsa_host_print" | sed 's/[+.]/\\&/g') checked" "ssh -v did not check the ECDSA host key's signature"
said '^ecdsa ran' "the command over the ECDSA host key and user key did not run"
grep -q 'Accepted publickey for .* ECDSA SHA256:' "$LOG.ecdsa" || { cat "$LOG.ecdsa"; fail "sshd did not accept the ECDSA user key"; }
said '^known ecdsa' "ssh did not ask the fifth sshd for the host key type known_hosts holds (its ECDSA key)"
grep -q 'Accepted publickey for .* ED25519 SHA256:' "$LOG.both" || { cat "$LOG.both"; fail "the fifth sshd did not let the user in"; }
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG" && fail "the machine faulted"
echo "ssh: the machine's ssh ran commands on sshd, its key checked both ways; $((exchanges - 1)) new key exchanges sshd asked for, every byte through them; an ECDSA P-256 host key and user key; the host key type known_hosts holds asked for first"
