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
WORK="$LOG.d"
rm -rf "$WORK"
mkdir -p "$WORK"
for key in host user stranger; do
    ssh-keygen -q -t ed25519 -N '' -C "ssh-test $key" -f "$WORK/$key" || fail "ssh-keygen"
done
cp "$WORK/user.pub" "$WORK/authorized_keys"
"$TFSTOOL" put "$DISK" id_ed25519 "$WORK/user" > /dev/null || fail "cannot put the key on the disk"
"$TFSTOOL" put "$DISK" stranger "$WORK/stranger" > /dev/null || fail "cannot put the stranger's key on the disk"

port=$(python3 -I -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
cat > "$WORK/sshd_config" <<EOF
Port $port
ListenAddress 127.0.0.1
HostKey $WORK/host
AuthorizedKeysFile $WORK/authorized_keys
PidFile $WORK/sshd.pid
PasswordAuthentication no
KbdInteractiveAuthentication no
UsePAM no
StrictModes no
LogLevel VERBOSE
EOF

# The server must end with the test, and must not hold what the test was
# given (tls-test.sh): started with every descriptor above 2 closed,
# from this shell so that its pid is known (-D: sshd itself, not a
# daemon it forks), and stopped by the trap however the script ends.
server=""
trap '[ -n "$server" ] && kill -TERM $server 2>/dev/null' EXIT INT TERM
python3 -I -c 'import os, sys; os.closerange(3, os.sysconf("SC_OPEN_MAX")); os.execvp(sys.argv[1], sys.argv[1:])' \
    "$SSHD" -D -e -f "$WORK/sshd_config" < /dev/null > "$LOG.sshd" 2>&1 &
server=$!
ticks=0
until python3 -I -c 'import socket, sys; socket.create_connection(("127.0.0.1", int(sys.argv[1])), 1)' "$port" 2> /dev/null; do
    ticks=$((ticks + 1))
    [ $ticks -lt 100 ] || { cat "$LOG.sshd"; fail "sshd did not listen on $port"; }
    sleep 0.1
done

user=$(id -un)
known="-p $port -o UserKnownHostsFile=known_hosts $user@10.0.2.2"
rm -f "$LOG"
KEYS="$(keys "ssh -i id_ed25519 $known uname -s") ret ~~ \
$(keys "ssh -v -i id_ed25519 $known -o StrictHostKeyChecking=accept-new uname -s") ret ~~~ \
$(keys "ssh -i id_ed25519 $known uname -n") ret ~~~ \
$(keys "ssh -i stranger $known uname -n") ret ~~ $(keys 'echo ssh checked') ret ~"
NETDEV="user,id=n0"

echo "Booting $ARCH on QEMU's own network, for SSH to sshd on port $port (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$KEYS" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0 -netdev $NETDEV -device virtio-net-device,netdev=n0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 60
else
    DISK="$DISK" SMP=1 KEYS="$KEYS" QEMU_ARGS="-netdev $NETDEV -device virtio-net-pci,netdev=n0" \
        "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 60
fi

host="\[10\.0\.2\.2\]:$port"
said "^ssh: $host's key \(SHA256:[A-Za-z0-9+/]{43}\) is not in known_hosts" "ssh took a host key it did not know"
said "^ssh: added $host's key \(SHA256:[A-Za-z0-9+/]{43}\) to known_hosts" "ssh did not add the host's key with accept-new"
said "^ssh: SSH-2\.0-OpenSSH_[^;]*; mlkem768x25519-sha256, chacha20-poly1305@openssh\.com out, chacha20-poly1305@openssh\.com in; host key SHA256:" \
    "ssh -v did not agree on ML-KEM and ChaCha20-Poly1305 with sshd"
[ "$(grep -ac '^Linux' "$LOG")" -ge 1 ] || fail "uname -s's output did not come back"
said "^$(uname -n | sed 's/\./\\./g')" "uname -n's output did not come back (the key known by then)"
said "^ssh: the server refused the key \(it takes: publickey\)" "sshd took a key it does not have"
said '^ssh checked' "the shell did not go on after ssh"
[ "$(grep -c 'Accepted publickey for' "$LOG.sshd")" -eq 2 ] || { cat "$LOG.sshd"; fail "sshd did not accept the key twice"; }
grep -aiE 'panic|page fault' "$LOG" && fail "the machine faulted"
echo "ssh: the machine's ssh ran commands on sshd, its key checked both ways"
