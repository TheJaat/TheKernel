#!/bin/sh
# tls-test.sh - TLS with the public web's certificates (TheTaaJ tls-2):
# tlsget, the machine's TLS client, to `openssl s_server` on this host
# with an RSA chain and with ECDSA chains, each checked up to its root.
#
#   usage: tls-test.sh ARCH IMAGE DISK LOG
#
# ARCH, IMAGE and DISK as for net-test.sh. One boot, the card on QEMU's
# own network. The certificates are TheTaaJ's tls/tests/certs (made by
# its make-certs.sh public-web); the roots are put on the disk.
#
# Typed at the machine's shell:
#
#   tlsget 10.0.2.2 RSA taaj.test rsa-root.der
#                       RSA: a 4096-bit root, 2048-bit intermediate and
#                       leaf (PKCS #1 v1.5 signatures), the server's
#                       CertificateVerify RSA-PSS
#   tlsget 10.0.2.2 EC taaj.test ec-root.der
#                       ECDSA: a P-384 root and intermediate, a P-256
#                       leaf; CertificateVerify ECDSA P-256
#   tlsget 10.0.2.2 EC384 taaj.test ec-root.der
#                       the same with a P-384 leaf
#   tlsget 10.0.2.2 RSA taaj.test ec-root.der
#                       refused: the RSA chain is not under that root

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

# keys WORDS: a command line as the names of the keys that type it.
keys() {
    echo "$1" | sed -e 's/ /_/g' -e 's/./& /g' -e 's/-/minus/g' -e 's/_/spc/g' -e 's/\./dot/g' -e 's/:/shift-semicolon/g'
}

said() {
    grep -aEq "$1" "$LOG" || fail "$2"
}

CERTS="$HERE/../../../tls/tests/certs"
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
for root in rsa-root.der ec-root.der; do
    "$TFSTOOL" put "$DISK" "$root" "$CERTS/$root" > /dev/null || fail "cannot put $root on the disk"
done

free_port() {
    python3 -I -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])'
}
# The servers must end with the test, and must not hold what the test was
# given: run under `flock`, this shell has the shared test lock open, and
# a child keeps every descriptor it inherits - a server left running held
# the lock for hours (TheTaaJ tls-2). So each server is started with
# every descriptor above 2 closed (whatever its number), from this shell
# itself so that its pid is known, and the trap stops them all however
# the script ends.
servers=""
trap 'kill -TERM $servers 2>/dev/null' EXIT INT TERM
# server KIND INTERMEDIATE PORT: s_server with KIND's leaf.
server() {
    python3 -I -c 'import os, sys; os.closerange(3, os.sysconf("SC_OPEN_MAX")); os.execvp(sys.argv[1], sys.argv[1:])' \
        openssl s_server -quiet -www -tls1_3 -accept "$3" -cert "$CERTS/$1leaf.pem" -key "$CERTS/$1leaf.key.pem" \
        -cert_chain "$CERTS/$2.pem" < /dev/null > "$LOG.$1server" 2>&1 &
    servers="$servers $!"
}
rm -f "$LOG"
rsa_port=$(free_port)
server rsa- rsa-intermediate "$rsa_port"
ec_port=$(free_port)
server ec- ec-intermediate "$ec_port"
ec384_port=$(free_port)
server ec384- ec-intermediate "$ec384_port"
# (s_server says ACCEPT when it listens; it is quick, and the machine
# takes far longer to boot than it to start.)

KEYS="$(keys "tlsget 10.0.2.2 $rsa_port taaj.test rsa-root.der") ret ~~ \
$(keys "tlsget 10.0.2.2 $ec_port taaj.test ec-root.der") ret ~~ \
$(keys "tlsget 10.0.2.2 $ec384_port taaj.test ec-root.der") ret ~~ \
$(keys "tlsget 10.0.2.2 $rsa_port taaj.test ec-root.der") ret ~~ $(keys 'echo tls checked') ret ~"
NETDEV="user,id=n0"

echo "Booting $ARCH on QEMU's own network, for TLS (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$KEYS" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0 -netdev $NETDEV -device virtio-net-device,netdev=n0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 60
else
    DISK="$DISK" SMP=1 KEYS="$KEYS" QEMU_ARGS="-netdev $NETDEV -device virtio-net-pci,netdev=n0" \
        "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 60
fi

checked=$(grep -ac '^tlsget: TLS 1\.3 with taaj\.test, [A-Za-z0-9]*; its certificate checked' "$LOG")
[ "$checked" -eq 3 ] || fail "tlsget made $checked TLS connections with a checked chain, not 3 (RSA, ECDSA P-256, ECDSA P-384; s_server: $LOG.*server)"
[ "$(grep -ac '^HTTP/1\.0 200 ok' "$LOG")" -eq 3 ] || fail "tlsget did not get each s_server's page"
[ "$(grep -ac '^tlsget: [0-9]* bytes, and the server closed it in order' "$LOG")" -eq 3 ] || fail "tlsget's connections did not end in order"
said '^tlsget: refused: a certificate signed by no one trusted' "the RSA chain was taken under the ECDSA root"
said '^tls checked' "the shell did not go on after tlsget"
exit 0
