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
#                       CertificateVerify RSA-PSS. This s_server takes
#                       only X25519MLKEM768 (TheTaaJ mlkem-1): tlsget's
#                       hybrid share, ML-KEM-768 and X25519.
#   tlsget 10.0.2.2 EC taaj.test ec-root.der
#                       ECDSA: a P-384 root and intermediate, a P-256
#                       leaf; CertificateVerify ECDSA P-256. This
#                       s_server takes only P-256 key shares (TheTaaJ
#                       tls-4): tlsget's first, X25519's, is answered
#                       with a HelloRetryRequest, and tlsget sends a
#                       P-256 share. The others take X25519's.
#   tlsget 10.0.2.2 EC384 taaj.test ec-root.der
#                       the same with a P-384 leaf
#   tlsget 10.0.2.2 RSA taaj.test ec-root.der
#                       refused: the RSA chain is not under that root
#   tlsget 10.0.2.2 EC12 taaj.test ec-root.der
#   tlsget 10.0.2.2 RSA12 taaj.test rsa-root.der
#                       TLS 1.2 (TheTaaJ tls12-1): s_servers that speak
#                       only 1.2, with the ECDSA and the RSA chain.
#                       tlsget offers 1.2 beside 1.3, takes 1.2 only
#                       from a server that speaks no 1.3, checks the
#                       chain as in 1.3, and says "TLS 1.2 with ...";
#                       ECDHE_ECDSA's and ECDHE_RSA's ServerKeyExchange
#                       signatures checked, the extended master secret
#                       required, AEAD suites only.
#
# And the machine as the server (TheTaaJ tls-3), first:
#
#   tlsserve 8443 3 ec-leaf.pk8.der ec-leaf.der ec-intermediate.der
#                       TLS 1.3 with an ECDSA P-256 key, its CertificateVerify
#                       ecdsa_secp256r1_sha256; the host's `openssl s_client`,
#                       through a port QEMU forwards, checks the chain up to
#                       ec-root.pem and the name, and gets the page. Its
#                       key share is P-256's (-groups P-256, tls-4), which
#                       tlsserve takes, and s_client names. A second
#                       s_client sends only X25519MLKEM768's (mlkem-1):
#                       tlsserve encapsulates to its ML-KEM key. A third
#                       speaks only TLS 1.2 (tls12-1): tlsserve takes it
#                       (ECDHE_ECDSA, its ServerKeyExchange signed with
#                       the P-256 key) and says it served over TLS 1.2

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
for file in rsa-root.der ec-root.der ec-leaf.pk8.der ec-leaf.der ec-intermediate.der; do
    "$TFSTOOL" put "$DISK" "$file" "$CERTS/$file" > /dev/null || fail "cannot put $file on the disk"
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
# server VERSION KIND INTERMEDIATE PORT [OPTION...]: s_server speaking
# only TLS VERSION (1_3 or 1_2) with KIND's leaf.
server() {
    version=$1 kind=$2 intermediate=$3 port=$4
    shift 4
    python3 -I -c 'import os, sys; os.closerange(3, os.sysconf("SC_OPEN_MAX")); os.execvp(sys.argv[1], sys.argv[1:])' \
        openssl s_server -quiet -www "-tls$version" -accept "$port" -cert "$CERTS/${kind}leaf.pem" -key "$CERTS/${kind}leaf.key.pem" \
        -cert_chain "$CERTS/$intermediate.pem" "$@" < /dev/null > "$LOG.${kind}server$version" 2>&1 &
    servers="$servers $!"
}
rm -f "$LOG"
rsa_port=$(free_port)
server 1_3 rsa- rsa-intermediate "$rsa_port" -groups X25519MLKEM768
ec_port=$(free_port)
server 1_3 ec- ec-intermediate "$ec_port" -groups P-256
ec384_port=$(free_port)
server 1_3 ec384- ec-intermediate "$ec384_port"
ec12_port=$(free_port)
server 1_2 ec- ec-intermediate "$ec12_port"
rsa12_port=$(free_port)
server 1_2 rsa- rsa-intermediate "$rsa12_port"
# (s_server says ACCEPT when it listens; it is quick, and the machine
# takes far longer to boot than it to start.)

# The host's s_client to the machine's tlsserve, once it listens - started
# as the servers are (descriptors above 2 closed, stopped by the trap).
https_port=$(free_port)
python3 -I -c 'import os, sys; os.closerange(3, os.sysconf("SC_OPEN_MAX")); os.execvp(sys.argv[1], sys.argv[1:])' sh -c '
    log=$1 certs=$2 port=$3
    ticks=0
    until grep -aq "tlsserve: listening on port 8443" "$log" 2>/dev/null || [ $ticks -ge 3000 ]; do
        sleep 0.1
        ticks=$((ticks + 1))
    done
    for groups in P-256 X25519MLKEM768; do
        printf "GET / HTTP/1.0\r\n\r\n" | timeout 60 openssl s_client -tls1_3 -connect "127.0.0.1:$port" -CAfile "$certs/ec-root.pem" \
            -servername taaj.test -verify_hostname taaj.test -verify_return_error -ign_eof -groups $groups > "$log.sclient-$groups" 2>&1
    done
    mv "$log.sclient-P-256" "$log.sclient"
    printf "GET / HTTP/1.0\r\n\r\n" | timeout 60 openssl s_client -tls1_2 -connect "127.0.0.1:$port" -CAfile "$certs/ec-root.pem" \
        -servername taaj.test -verify_hostname taaj.test -verify_return_error -ign_eof > "$log.sclient-tls1_2" 2>&1
' helper "$LOG" "$CERTS" "$https_port" &
servers="$servers $!"

KEYS="$(keys 'tlsserve 8443 3 ec-leaf.pk8.der ec-leaf.der ec-intermediate.der') ret see~~:tlsserve:,3,connections,served ~ \
$(keys "tlsget 10.0.2.2 $rsa_port taaj.test rsa-root.der") ret ~~ \
$(keys "tlsget 10.0.2.2 $ec_port taaj.test ec-root.der") ret ~~ \
$(keys "tlsget 10.0.2.2 $ec384_port taaj.test ec-root.der") ret ~~ \
$(keys "tlsget 10.0.2.2 $rsa_port taaj.test ec-root.der") ret ~~ \
$(keys "tlsget 10.0.2.2 $ec12_port taaj.test ec-root.der") ret ~~ \
$(keys "tlsget 10.0.2.2 $rsa12_port taaj.test rsa-root.der") ret ~~ $(keys 'echo tls checked') ret ~"
NETDEV="user,id=n0,hostfwd=tcp:127.0.0.1:$https_port-:8443"

echo "Booting $ARCH on QEMU's own network, for TLS (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$KEYS" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0 -netdev $NETDEV -device virtio-net-device,netdev=n0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 60
else
    DISK="$DISK" SMP=1 KEYS="$KEYS" QEMU_ARGS="-netdev $NETDEV -device virtio-net-pci,netdev=n0" \
        "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 60
fi

checked=$(grep -ac '^tlsget: TLS 1\.3 with taaj\.test, TLS_[A-Z0-9_]*; its certificate checked' "$LOG")
[ "$checked" -eq 3 ] || fail "tlsget made $checked TLS 1.3 connections with a checked chain, not 3 (RSA over X25519MLKEM768, ECDSA P-256 after a HelloRetryRequest for a P-256 share, ECDSA P-384; s_server: $LOG.*server*)"
# TLS 1.2 (tls12-1): each s_server speaking only 1.2, its chain checked.
said '^tlsget: TLS 1\.2 with taaj\.test, TLS_ECDHE_ECDSA_WITH_[A-Z0-9_]*; its certificate checked' "tlsget did not speak TLS 1.2 to the ECDSA s_server (s_server: $LOG.ec-server1_2)"
said '^tlsget: TLS 1\.2 with taaj\.test, TLS_ECDHE_RSA_WITH_[A-Z0-9_]*; its certificate checked' "tlsget did not speak TLS 1.2 to the RSA s_server (s_server: $LOG.rsa-server1_2)"
[ "$(grep -ac '^tlsget: TLS 1\.2 with' "$LOG")" -eq 2 ] || fail "tlsget did not make exactly two TLS 1.2 connections"
[ "$(grep -ac '^HTTP/1\.0 200 ok' "$LOG")" -eq 5 ] || fail "tlsget did not get each s_server's page"
[ "$(grep -ac '^tlsget: [0-9]* bytes, and the server closed it in order' "$LOG")" -eq 5 ] || fail "tlsget's connections did not end in order"
said '^tlsget: refused: a certificate signed by no one trusted' "the RSA chain was taken under the ECDSA root"
said '^tls checked' "the shell did not go on after tlsget"
# The machine as the server: s_client checked its ECDSA chain and its
# CertificateVerify, and got the page.
sclient() {
    grep -aEq "$1" "$LOG.sclient" 2>/dev/null || { echo "--- s_client said:"; cat "$LOG.sclient" 2>/dev/null; fail "$2"; }
}
[ "$(grep -ac '^tlsserve: served a page over TLS 1\.3' "$LOG")" -eq 2 ] || fail "tlsserve did not serve the page over TLS 1.3 twice"
said '^tlsserve: served a page over TLS 1\.2' "tlsserve did not serve the page over TLS 1.2"
said '^tlsserve: 3 connections served' "tlsserve did not end after its three connections"
sclient 'Verify return code: 0 \(ok\)' "s_client did not verify tlsserve's ECDSA chain up to ec-root.pem"
sclient 'Peer signature type: (ecdsa_secp256r1_sha256|ECDSA)' "tlsserve's CertificateVerify was not ECDSA"
sclient 'hello over TLS from TheTaaJ' "s_client did not get tlsserve's page"
sclient '(group|Temp Key).*(secp256r1|prime256v1|P-256)' "tlsserve did not take s_client's P-256 key share"
grep -aq 'Negotiated TLS1.3 group: X25519MLKEM768' "$LOG.sclient-X25519MLKEM768" 2>/dev/null || { cat "$LOG.sclient-X25519MLKEM768" 2>/dev/null; fail "tlsserve did not take s_client's X25519MLKEM768 key share"; }
grep -aq 'hello over TLS from TheTaaJ' "$LOG.sclient-X25519MLKEM768" || fail "s_client did not get tlsserve's page over X25519MLKEM768"
# s_client speaking only TLS 1.2: the chain verified, ECDHE_ECDSA, the
# ServerKeyExchange signed ecdsa_secp256r1_sha256, the page.
sclient12() {
    grep -aEq "$1" "$LOG.sclient-tls1_2" 2>/dev/null || { echo "--- s_client -tls1_2 said:"; cat "$LOG.sclient-tls1_2" 2>/dev/null; fail "$2"; }
}
sclient12 'Protocol *: TLSv1\.2' "s_client did not speak TLS 1.2 to tlsserve"
sclient12 'Cipher is ECDHE-ECDSA-' "tlsserve's TLS 1.2 suite was not ECDHE_ECDSA"
sclient12 'Verify return code: 0 \(ok\)' "s_client -tls1_2 did not verify tlsserve's chain"
sclient12 'Peer signature type: (ecdsa_secp256r1_sha256|ECDSA)' "tlsserve's ServerKeyExchange was not signed with ECDSA P-256"
sclient12 'hello over TLS from TheTaaJ' "s_client did not get tlsserve's page over TLS 1.2"
# The build of mlkem-native that X25519MLKEM768 ran on (pq-avx2-1),
# from the CPU QEMU gave: AArch64 its Neon backends; x86_64 QEMU's own
# CPU (no AVX) the portable C, and `TAAJ_CPU=host` under KVM on a host
# with AVX2 the AVX2 build. Any other CPU: said, not checked.
backend=$(grep -a '^tlsserve: ML-KEM-768 by ' "$LOG" | head -1 | tr -d '\r')
[ -n "$backend" ] || fail "tlsserve did not say which build of mlkem-native it used"
echo "$backend (CPU: ${TAAJ_CPU:-QEMU's own}, ${TAAJ_ACCEL:-tcg})"
case "$ARCH:${TAAJ_CPU:-}:${TAAJ_ACCEL:-tcg}" in
    aarch64:*) expected="native AArch64 (Neon)" ;;
    x86_64::*) expected="portable C" ;;
    x86_64:host:kvm) grep -qw avx2 /proc/cpuinfo && expected="AVX2" || expected="portable C" ;;
    *) expected="" ;;
esac
if [ -n "$expected" ]; then
    case "$backend" in
        *"mlkem-native, $expected") ;;
        *) fail "tlsserve's ML-KEM ran on the wrong build: wanted $expected" ;;
    esac
fi
exit 0
