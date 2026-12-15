#!/bin/sh
# repo-test.sh - a signed repository (TheTaaJ J101): `pkg update` and
# `pkg fetch` take an index over HTTPS, or from a directory, and the
# packages it lists - on both CPUs, each on a disk of its own.
#
# The host makes the packages and the repositories with pkgtool and a
# hybrid key of the test's own, and serves them with `openssl s_server
# -WWW` (ec-leaf, under tls/tests/certs' ec-root, which the disk has in
# /packages/anchors). Each repository is a directory of the server's:
#
#   one       index 1: base 1.0.0, hello 1.0.0 (needs base), tool
#             1.0.0 (needs lib), lib 1.0.0
#   tampered  index 2 (two's), hello-2.0.0.pkg with a byte changed
#             after the index was signed
#   two       index 2: hello 2.0.0, the others as in one
#   forged    an index signed by a key not trusted
#   forked    another index 2 (a later expiry), signed by the right key
#   expired   index 3, its time already past
#
# and on the disk, /repo: index 4, hello 3.0.0 - a USB stick's case.
# Typed at the shell:
#
#   pkg fetch hello               refused: no repository yet
#   pkg update https://H/forged   refused: signed by a key not trusted
#   pkg update https://H/one      taken; nothing in use, nothing newer
#   pkg fetch hello               hello 1.0.0 and base, which it needs
#   pkg fetch tool                tool and lib
#   pkg update https://H/tampered index 2 taken; hello 2.0.0 refused:
#                                 its SHA-256 is not the index's
#   pkg update https://H/two      hello 2.0.0 in place of 1.0.0
#   pkg update https://H/one      refused: index 1, and 2 was seen
#   pkg update https://H/forked   refused: another index 2
#   pkg update https://H/expired  refused: expired
#   pkg update /repo              hello 3.0.0, from the directory
#   pkg list
#
#   usage: repo-test.sh ISO A64_IMAGE DISK LOG PKG A64_PKG

set -u
ISO=$1
A64_IMAGE=$2
DISK=$3
# Absolute: the server is started in another directory, and its log is
# beside this one.
LOG=$(cd "$(dirname "$4")" && pwd)/$(basename "$4")
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
PKGTOOL=${PKGTOOL:-$ROOT/tools/pkgtool/target/release/pkgtool}
CERTS=$ROOT/tls/tests/certs

fail() {
    echo "FAIL: $1"
    exit 1
}
keys() { python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"; }

# The repositories, made once for both disks.
WORK=$LOG.work
rm -rf "$WORK" && mkdir -p "$WORK" || fail "cannot make $WORK"
(
    cd "$WORK" || exit 1
    "$PKGTOOL" key trusted > /dev/null && "$PKGTOOL" key other > /dev/null || exit 1
    [ "$(stat -c %s trusted.pub)" = 1984 ] || { echo "the test's key is not hybrid"; exit 1; }
    printf 'the base package\n' > note
    printf 'hello, version one\n' > greeting1
    printf 'hello, version two\n' > greeting2
    printf 'hello, version three\n' > greeting3
    mkdir -p www/one www/two www/tampered www/forged www/forked www/expired repo || exit 1
    pack() { "$PKGTOOL" pack "$@" > /dev/null || exit 1; }
    pack www/one/base-1.0.0.pkg --key trusted.seed --name base --version 1.0.0 --summary "the base package" --file share/base/note=note
    pack www/one/hello-1.0.0.pkg --key trusted.seed --name hello --version 1.0.0 --needs base:1.0.0 --file share/hello/greeting=greeting1
    pack www/one/lib-1.0.0.pkg --key trusted.seed --name lib --version 1.0.0 --file share/lib/note=note
    pack www/one/tool-1.0.0.pkg --key trusted.seed --name tool --version 1.0.0 --needs lib:1.0.0 --file share/tool/note=note
    pack hello-2.0.0.pkg --key trusted.seed --name hello --version 2.0.0 --needs base:1.0.0 --file share/hello/greeting=greeting2
    pack repo/hello-3.0.0.pkg --key trusted.seed --name hello --version 3.0.0 --needs base:1.0.0 --file share/hello/greeting=greeting3
    for dir in two tampered forged forked expired; do
        cp www/one/base-1.0.0.pkg www/one/lib-1.0.0.pkg www/one/tool-1.0.0.pkg "www/$dir/" || exit 1
        cp hello-2.0.0.pkg "www/$dir/" || exit 1
    done
    repo() { "$PKGTOOL" repo "$@" || exit 1; }
    repo www/one --key trusted.seed --name test --sequence 1
    repo www/two --key trusted.seed --name test --sequence 2
    repo www/forged --key other.seed --name test --sequence 5 --trust trusted.pub
    repo www/forked --key trusted.seed --name test --sequence 2 --expires 30
    repo www/expired --key trusted.seed --name test --sequence 3 --until 1000000000
    repo repo --key trusted.seed --name test --sequence 4
    # Two's index, and a byte of its hello changed after: the package
    # the index's hash was taken of is not the one served.
    cp www/two/index www/tampered/index || exit 1
    size=$(stat -c %s www/tampered/hello-2.0.0.pkg)
    printf 'X' | dd of=www/tampered/hello-2.0.0.pkg bs=1 seek=$((size / 2)) conv=notrunc 2> /dev/null || exit 1
    cmp -s www/two/index www/tampered/index || exit 1
) > "$WORK/make.log" 2>&1 || fail "cannot make the repositories (see $WORK/make.log)"

disk() { # disk FILE PKG
    rm -f "$1"
    "$TFSTOOL" mkfs "$1" 2048 > /dev/null && truncate -s 8M "$1" || fail "cannot make $1"
    for dir in bin packages packages/trusted packages/anchors repo; do
        "$TFSTOOL" mkdir "$1" "$dir" > /dev/null || fail "cannot make $dir on $1"
    done
    for pair in "bin/pkg=$2" "packages/trusted/test.pub=$WORK/trusted.pub" "packages/anchors/test.der=$CERTS/ec-root.der" \
        "repo/index=$WORK/repo/index" "repo/hello-3.0.0.pkg=$WORK/repo/hello-3.0.0.pkg"; do
        "$TFSTOOL" put "$1" "${pair%%=*}" "${pair#*=}" > /dev/null || fail "cannot put ${pair%%=*} on $1"
    done
    # Its programs signed by the key it trusts (K106, k106-2): the shell
    # grants a /bin program its manifest only if /bin/signed lists it.
    "$PKGTOOL" sign-bin "$1.signed" --key "$WORK/trusted.seed" "$2" > /dev/null || fail "cannot sign the programs for $1"
    "$TFSTOOL" put "$1" bin/signed "$1.signed" > /dev/null || fail "cannot put bin/signed on $1"
    rm -f "$1.signed"
}

free_port() {
    python3 -I -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])'
}
# The server must end with the test and not hold the test lock: started
# with every descriptor above 2 closed, its pid known, stopped by the
# trap (as tls-test.sh's).
servers=""
trap 'kill -TERM $servers 2>/dev/null' EXIT INT TERM
port=$(free_port)
(
    cd "$WORK/www" || exit 1
    exec python3 -I -c 'import os, sys; os.closerange(3, os.sysconf("SC_OPEN_MAX")); os.execvp(sys.argv[1], sys.argv[1:])' \
        openssl s_server -quiet -WWW -tls1_3 -accept "$port" -cert "$CERTS/ec-leaf.pem" -key "$CERTS/ec-leaf.key.pem" \
        -cert_chain "$CERTS/ec-intermediate.pem" < /dev/null > "$LOG.server" 2>&1
) &
servers="$servers $!"
ticks=0
listening() { python3 -I -c 'import socket, sys; socket.create_connection(("127.0.0.1", int(sys.argv[1])), 1).close()' "$port" 2> /dev/null; }
until listening || [ $ticks -ge 100 ]; do
    sleep 0.1
    ticks=$((ticks + 1))
done
listening || { cat "$LOG.server" 2>/dev/null; fail "openssl s_server did not start"; }

H="https://10.0.2.2:$port"
line() { echo "$(keys "$1") ret ~"; }
long() { echo "$(keys "$1") ret ~~"; }
KEYS="see~~:in,use,at,/system $(line 'pkg fetch hello') $(long "pkg update $H/forged") $(long "pkg update $H/one")"
KEYS="$KEYS $(long 'pkg fetch hello') $(long 'pkg fetch tool') $(long "pkg update $H/tampered") $(long "pkg update $H/two")"
KEYS="$KEYS $(long "pkg update $H/one") $(long "pkg update $H/forked") $(long "pkg update $H/expired") $(long 'pkg update /repo')"
KEYS="$KEYS $(line 'pkg list') $(line 'echo == end ==')"

echo "Booting x86_64 and AArch64 for a repository over HTTPS on port $port (logs: $LOG.*)..."
disk "$DISK.x86_64" "$5"
disk "$DISK.aarch64" "$6"
NETDEV="user,id=n0"
DISK="$DISK.x86_64" SMP=1 KEYS="$KEYS" QEMU_ARGS="-netdev $NETDEV -device virtio-net-pci,netdev=n0" \
    "$HERE/qemu-boot.sh" "$ISO" "$LOG.x86_64" 200 > /dev/null 2>&1
KEYS="$KEYS" QEMU_ARGS="-drive file=$DISK.aarch64,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0 -netdev $NETDEV -device virtio-net-device,netdev=n0" \
    "$HERE/aarch64-boot.sh" "$A64_IMAGE" "$LOG.aarch64" 400 > /dev/null 2>&1

# What the commands typed say, in this order. (Within one command, what
# it fetched comes before what it put in use.)
IN_ORDER="pkg: no repository yet: pkg update SOURCE
pkg: $H/forged/: the index: signed by a key not trusted
pkg: test's index 1 taken from $H/one/: 4 packages
pkg: nothing in use has a newer version there
pkg: hello 1.0.0 fetched
pkg: base 1.0.0 fetched
pkg: hello 1.0.0 in use
pkg: tool 1.0.0 fetched
pkg: lib 1.0.0 fetched
pkg: tool 1.0.0 in use
pkg: test's index 2 taken from $H/tampered/: 4 packages
pkg: $H/tampered/hello-2.0.0.pkg: its SHA-256 is not the index's: changed
pkg: test's index 2 taken from $H/two/: 4 packages
pkg: hello 2.0.0 fetched
pkg: hello 2.0.0 in use, in place of 1.0.0
pkg: $H/one/: test's index: an old index: sequence 1, and 2 has been seen
pkg: $H/forked/: test's index: another index with sequence 2, which has been seen
pkg: $H/expired/: test's index: expired: good until 1000000000
pkg: test's index 4 taken from /repo: 1 packages
pkg: hello 3.0.0 fetched
pkg: hello 3.0.0 in use, in place of 2.0.0
base 1.0.0  the base package
hello 3.0.0
lib 1.0.0
tool 1.0.0
== end =="
ANYWHERE='pkg: base 1.0.0 in use
pkg: lib 1.0.0 in use
[packages] in use at /system: base 1.0.0, hello 3.0.0, lib 1.0.0, tool 1.0.0'
for arch in x86_64 aarch64; do
    log=$LOG.$arch
    grep -aq "== end ==" "$log" || fail "$arch: the test did not finish (log: $log)"
    grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$log" && fail "$arch: the machine faulted (log: $log)"
    echo "$ANYWHERE" | while IFS= read -r want; do
        grep -aqF -- "$want" "$log" || { echo "FAIL: $arch: never saw \"$want\" (log: $log)"; exit 1; }
    done || exit 1
    at=0
    echo "$IN_ORDER" | while IFS= read -r want; do
        found=$(grep -anF -- "$want" "$log" | awk -F: -v after="$at" '$1 > after { print $1; exit }')
        [ -n "$found" ] || { echo "FAIL: $arch: never saw \"$want\" after line $at (log: $log)"; exit 1; }
        at=$found
    done || exit 1
    # The tampered hello was never put in use, and nothing older was
    # taken after a newer index.
    grep -aqF "hello 2.0.0 in use, in place of 1.0.0" "$log" || fail "$arch: hello 2.0.0 never came from two"
    [ "$(grep -acF 'hello 2.0.0 fetched' "$log")" = 1 ] || fail "$arch: the tampered hello 2.0.0 was taken as fetched (log: $log)"
    echo "repository ($arch): an index over HTTPS and from a directory; a forged, a replayed, a forked and an expired index refused; a tampered package refused; needs fetched"
done
for arch in x86_64 aarch64; do
    listing=$("$TFSTOOL" ls "$DISK.$arch" packages 2>&1)
    echo "$listing" | grep -q "hello-3.0.0.pkg" || fail "$arch: hello 3.0.0 is not in /packages: $listing"
    # hello 1.0.0 is in the set the first update replaced, kept until
    # pkg confirm (J102); 2.0.0 was never confirmed, so it is gone.
    echo "$listing" | grep -q "hello-1.0.0.pkg" || fail "$arch: hello 1.0.0, in the set kept, is not in /packages: $listing"
    echo "$listing" | grep -q "hello-2" && fail "$arch: hello 2.0.0 is still in /packages: $listing"
    seen=$("$TFSTOOL" get "$DISK.$arch" packages/seen/test 2>&1)
    case "$seen" in "4 "*) ;; *) fail "$arch: /packages/seen/test is \"$seen\", not index 4's" ;; esac
done
echo "repository: the disks hold hello 3.0.0, hello 1.0.0 of the set kept, and index 4 as the last seen"
