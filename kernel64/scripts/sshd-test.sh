#!/bin/sh
# sshd-test.sh ARCH IMAGE DISK LOG - TheTaaJ's sshd (K185, sshd-2), with
# OpenSSH's ssh on this host logging in to it through QEMU's user
# network (hostfwd: a free port here to the machine's 2222).
#
# The disk has sshd (the Makefile's list, signed); this script puts a
# host key and an authorized_keys on it, both made here by ssh-keygen.
# On the machine:
#
#   sshd -h /hostkey -a /authorized_keys -n 7 &
#
# and from here, once it says it listens, six connections:
#
#   ssh ... 'echo hello from TheTaaJ'      its output
#   ssh ... 'exit 3'                       its status
#   ssh ... cat < 100 KB                   the input back whole
#   ssh -o RekeyLimit=32K ... 'yes 0123456789 | head -c 300000'
#                                          300000 bytes through new key
#                                          exchanges this client asks for
#   ssh -i stranger ...                    refused: Permission denied
#   ssh ... 'nosuchprogram'                sh's complaint, status 127
#
# then, typed on the machine, `service restart fs` - the file service
# ended and started again under sshd, which keeps running - and a
# seventh:
#
#   ssh ... 'echo after fs restart'        its output, through the new fs
#
# sshd (libc's posix_spawn) and the session it starts kept handles to
# the file service and init from their first use (spawn-10); the old
# file service's are dead, and each must be looked up again (MaK-WSL's
# mailbox 387: libc's `kept_again` path, and a restarted file service,
# which no other test covers).
#
# Each with StrictHostKeyChecking=yes against the host key's line. Passed
# over, and said so, without ssh or ssh-keygen here.
set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
WORK=$LOG.d

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

for tool in ssh ssh-keygen; do
    command -v "$tool" > /dev/null 2>&1 || { echo "sshd-test: no $tool on this host: skipped"; exit 0; }
done

keys() {
    "$HERE/key-names.py" "$1"
}

free_port() {
    python3 -I -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])'
}

# The last run's log first: this host's side waits for a line in it.
rm -f "$LOG"
rm -rf "$WORK" && mkdir -p "$WORK" || fail "cannot make $WORK"
for key in host user stranger; do
    ssh-keygen -q -t ed25519 -N '' -C "sshd-2 $key" -f "$WORK/$key" || fail "ssh-keygen could not make the $key key"
done
"$TFSTOOL" put "$DISK" hostkey "$WORK/host" > /dev/null || fail "cannot put the host key on the disk"
"$TFSTOOL" put "$DISK" authorized_keys "$WORK/user.pub" > /dev/null || fail "cannot put authorized_keys on the disk"

port=$(free_port)
printf '[127.0.0.1]:%s %s\n' "$port" "$(cut -d' ' -f1,2 "$WORK/host.pub")" > "$WORK/known_hosts"
yes 0123456789 | head -c 300000 > "$WORK/bulk"
head -c 100000 /dev/urandom > "$WORK/input"

# This host's side: once sshd listens, the six connections, each one's
# output, errors and status kept in $WORK.
login() {
    name=$1 key=$2
    shift 2
    ssh -F /dev/null -p "$port" -i "$WORK/$key" -o IdentitiesOnly=yes -o BatchMode=yes -o ConnectTimeout=20 \
        -o StrictHostKeyChecking=yes -o "UserKnownHostsFile=$WORK/known_hosts" -o LogLevel=ERROR "$@" \
        > "$WORK/$name.out" 2> "$WORK/$name.err"
    echo $? > "$WORK/$name.code"
}
(
    waited=0
    until grep -aq 'sshd: listening on port 2222' "$LOG" 2>/dev/null; do
        [ $waited -ge 240 ] && exit 1
        sleep 0.5
        waited=$((waited + 1))
    done
    login hello user tester@127.0.0.1 'echo hello from TheTaaJ' < /dev/null
    login status user tester@127.0.0.1 'exit 3' < /dev/null
    login cat user tester@127.0.0.1 cat < "$WORK/input"
    login bulk user -o RekeyLimit=32K tester@127.0.0.1 'yes 0123456789 | head -c 300000' < /dev/null
    login stranger stranger tester@127.0.0.1 'echo no' < /dev/null
    login missing user tester@127.0.0.1 nosuchprogram < /dev/null
    # The machine restarts its file service now (STEPS); the seventh
    # once it says so.
    waited=0
    until grep -aq '^fs: restarted' "$LOG" 2>/dev/null; do
        [ $waited -ge 240 ] && exit 1
        sleep 0.5
        waited=$((waited + 1))
    done
    login afterfs user tester@127.0.0.1 'echo after fs restart' < /dev/null
    touch "$WORK/done"
) &
peer=$!

# In the background (&), so the shell takes `service restart fs` while
# sshd serves: after the sixth connection (status 127's), and once fs
# says it is ready again, `echo fs: restarted` tells this host's side.
# The firewall (K305) lets nothing in to a port a plain "net" program
# listens on without a rule: `netfilter in accept tcp port 2222` first
# (K305 review B4). Each test has its own disk, so the kept rule is
# this test's alone.
STEPS="$(keys 'netfilter in accept tcp port 2222') ret ~ $(keys 'sshd -h /hostkey -a /authorized_keys -n 7 &') ret see~~:sshd:,listening \
see~~:status,127 $(keys 'service restart fs') ret next:[fs],ready $(keys 'echo fs: restarted') ret \
see~~:sshd:,7,connections,served ~"
NETDEV="user,id=n0,hostfwd=tcp:127.0.0.1:$port-:2222"
echo "Booting $ARCH with sshd, OpenSSH's ssh logging in from this host (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$STEPS" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0 -netdev $NETDEV -device virtio-net-device,netdev=n0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 300
else
    DISK="$DISK" SMP=2 KEYS="$STEPS" QEMU_ARGS="-netdev $NETDEV -device ${NIC:-virtio-net-pci},netdev=n0" \
        "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 300
fi
kill $peer 2>/dev/null
wait $peer 2>/dev/null

said() {
    grep -aEq "$1" "$LOG" || fail "$2"
}
code() {
    [ "$(cat "$WORK/$1.code" 2>/dev/null)" = "$2" ] || fail "$3 (status $(cat "$WORK/$1.code" 2>/dev/null), $(head -c 300 "$WORK/$1.err" 2>/dev/null))"
}
[ -f "$WORK/done" ] || fail "this host's ssh did not finish its seven connections"
# sshd's lines from their start, or after the shell's prompt
# (stack-batch-1): sshd runs in the background, and on AArch64 the
# serial line is the terminal too - aarch64-sshd-test failed "sshd did
# not start" at `taaj:/> sshd: listening on port 2222; ...`.
said '(^|> )sshd: listening on port 2222; host key SHA256:' "sshd did not start"
code hello 0 "echo did not run"
[ "$(cat "$WORK/hello.out")" = "hello from TheTaaJ" ] || fail "echo's output did not come back: $(head -c 200 "$WORK/hello.out")"
code status 3 "exit 3 did not come back as status 3"
code cat 0 "cat did not run"
cmp -s "$WORK/input" "$WORK/cat.out" || fail "the input did not come back whole through cat ($(wc -c < "$WORK/cat.out") bytes of 100000)"
code bulk 0 "the bulk command did not run"
cmp -s "$WORK/bulk" "$WORK/bulk.out" || fail "the 300000 bytes did not all come through the new key exchanges ($(wc -c < "$WORK/bulk.out") bytes)"
code stranger 255 "a key not in authorized_keys was let in"
grep -q 'Permission denied (publickey)' "$WORK/stranger.err" || fail "the stranger was not told Permission denied"
code missing 127 "a program that is not there did not end with status 127"
said '(^|> )sshd: 10\.0\.2\.2: "tester" logged in with SHA256:' "sshd did not log the login"
said '(^|> )sshd: 10\.0\.2\.2: "tester" refused with SHA256:' "sshd did not log the stranger refused"
said '(^|> )sshd: 10\.0\.2\.2: done, status 3, 0 new key exchanges' "sshd did not log exit 3's status"
said '(^|> )sshd: 10\.0\.2\.2: done, status 0, [1-9][0-9]* new key exchanges' "sshd did no new key exchange for the 300000 bytes"
said '^fs: restarted' "the file service was not restarted under sshd"
code afterfs 0 "after the file service was restarted, a command did not run ($(head -c 200 "$WORK/afterfs.out" 2>/dev/null))"
[ "$(cat "$WORK/afterfs.out")" = "after fs restart" ] || fail "after the file service was restarted, echo's output did not come back: $(head -c 200 "$WORK/afterfs.out")"
said '(^|> )sshd: 7 connections served' "sshd did not end after seven connections"
grep -a 'has not answered for' "$LOG" && fail "a service stopped answering during the test"
echo "sshd: OpenSSH's ssh logged in to TheTaaJ - output, status, input, 300000 bytes through new key exchanges, a stranger refused, a command after the file service was restarted"
exit 0
