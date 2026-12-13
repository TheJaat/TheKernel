#!/bin/sh
# rustc-test.sh - rustc on TheTaaJ (TheTaaJ J21): Rust's compiler, 1.100.0,
# built for x86_64 TheTaaJ (tools/build-rustc.sh), run on it:
#
#   rustc -vV        what the host's rustc 1.100.0 says, but its host
#   with files rustc ... taajfs
#                    TheTaaJ's own file system crate (taajfs/, core and
#                    alloc only), compiled on TheTaaJ for
#                    x86_64-unknown-none at -C opt-level=3, against Rust's
#                    own core, alloc and compiler_builtins of the release:
#                    the rlib is the host's rustc 1.100.0's, byte for byte
#   with files rustc ... empty
#                    an empty crate (`#![no_std]` alone) - rustc's fixed
#                    cost per run, its wall time said (rustc-startup-1:
#                    1.1 s before, mostly core's 68 MB of metadata read a
#                    message at a time); a fault only past EMPTY_MAX
#                    seconds, which is generous: it is there to be seen
#
#   usage: rustc-test.sh IMAGE DISK LOG RUSTC
#   ARCH, in the environment: x86_64 (the default) or aarch64 - the
#   machine rustc is built for and booted on (rustc-aarch64-1). What it
#   compiles is the same on both: taajfs for x86_64-unknown-none, the
#   host's rlib byte for byte, whichever CPU rustc runs on. AArch64 is
#   emulated (TCG), a few times slower than x86_64 under KVM: its compile
#   is given up to nine minutes.
#
# DISK is a test disk; RUSTC (TheTaaJ's rustc) is put on it as /bin/rustc,
# the release's libraries for x86_64-unknown-none (their .rlib and .rmeta
# files: an .rlib holds only a stub of the metadata; from the host's rustc,
# REF_RUSTC: rustup's 1.100.0 unless said) as /lib/rustlib - rustc's
# sysroot is the directory above its own - and taajfs's sources as
# /src/taajfs. The host compiles the same, and the two rlibs are compared.
# What rustc writes of where it ran must be the same on both: the sources'
# paths are remapped to /src/taajfs on both (a remapped path is recorded,
# and hashed, as such - remapping only on the host differs in the crate's
# hash), and the host's rustc runs in /, as the shell on TheTaaJ does (the
# directory is written beside each source's path). The release's own
# library sources are /rustc/COMMIT/library in its rlibs; a host toolchain
# with the rust-src component has them under its sysroot, and then writes
# that local path into inlined code's panic locations (core's slices, for
# one) - so the host maps it back to /rustc/COMMIT, which changes nothing
# where rust-src is absent (MaK-WSL's finding, 2026-12-06).

set -u
IMAGE=$1
DISK=$2
LOG=$3
RUSTC=$4
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
ARCH=${ARCH:-x86_64}
case $ARCH in
x86_64) WAIT='~~ ~~ ~~' EMPTY_MAX=${EMPTY_MAX:-10} ;;
aarch64) WAIT='~~ ~~ ~~ ~~ ~~ ~~' EMPTY_MAX=${EMPTY_MAX:-120} ;;
*) echo "FAIL: ARCH is x86_64 or aarch64, not $ARCH"; exit 1 ;;
esac
REF_RUSTC=${REF_RUSTC:-rustup run 1.100.0 rustc}
TARGET=x86_64-unknown-none
FLAGS="--edition 2021 --crate-type rlib --crate-name taajfs --target $TARGET -C opt-level=3"

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}
keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}
put() {
    "$TFSTOOL" put "$DISK" "$1" "$2" > /dev/null || fail "cannot put $1 on the disk"
}
[ -f "$DISK" ] || fail "no test disk at $DISK"
[ -f "$RUSTC" ] || fail "no rustc for TheTaaJ at $RUSTC (tools/build-rustc.sh $ARCH)"
SYSROOT=$($REF_RUSTC --print sysroot) || fail "no host rustc 1.100.0 ($REF_RUSTC)"
$REF_RUSTC -V | grep -q '^rustc 1\.100\.0 ' || fail "the host's rustc is not 1.100.0: $($REF_RUSTC -V)"
LIBS=$SYSROOT/lib/rustlib/$TARGET/lib
COMMIT=$($REF_RUSTC -vV | sed -n 's/^commit-hash: //p')
[ -n "$COMMIT" ] || fail "the host's rustc -vV says no commit-hash"
ls "$LIBS"/libcore-*.rlib > /dev/null 2>&1 || fail "the host's rustc 1.100.0 has no $TARGET (rustup target add $TARGET --toolchain 1.100.0)"

# The host's: the rlib, and what rustc -vV says.
WORK=$LOG.work
rm -rf "$WORK" && mkdir -p "$WORK/host"
WORK=$(cd "$WORK" && pwd)
(cd / && $REF_RUSTC $FLAGS --remap-path-prefix="$ROOT/taajfs/src=/src/taajfs" \
    --remap-path-prefix="$SYSROOT/lib/rustlib/src/rust=/rustc/$COMMIT" -o "$WORK/host/libtaajfs.rlib" "$ROOT/taajfs/src/lib.rs") \
    || fail "the host's rustc did not compile taajfs"
$REF_RUSTC -vV | sed "s/^host: .*/host: $ARCH-unknown-taaj/" > "$WORK/host/version"

# TheTaaJ's disk.
put bin/rustc "$RUSTC"
for dir in lib lib/rustlib lib/rustlib/$TARGET lib/rustlib/$TARGET/lib src src/taajfs out; do
    "$TFSTOOL" ls "$DISK" "$dir" > /dev/null 2>&1 || "$TFSTOOL" mkdir "$DISK" "$dir" > /dev/null || fail "cannot make $dir on the disk"
done
for lib in "$LIBS"/*.rlib "$LIBS"/*.rmeta; do
    put "lib/rustlib/$TARGET/lib/$(basename "$lib")" "$lib"
done
for src in "$ROOT"/taajfs/src/*.rs; do
    put "src/taajfs/$(basename "$src")" "$src"
done
printf '#![no_std]\n' > "$WORK/empty.rs"
put src/empty.rs "$WORK/empty.rs"

KEYS="see:[shell],ready $(keys 'rustc -vV') ret ~ $(keys "time with files rustc $FLAGS --remap-path-prefix=/src/taajfs=/src/taajfs -o /out/libtaajfs.rlib /src/taajfs/lib.rs") ret $WAIT $(keys "time with files rustc --crate-type rlib --crate-name empty --target $TARGET -o /out/libempty.rlib /src/empty.rs") ret ~~ ~~ $(keys 'echo == end ==') ret ~"
echo "Booting $ARCH: rustc, on TheTaaJ (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$KEYS" SLOTS=3 MEMORY=2G QEMU_ARGS="-smp 2 -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 600 > /dev/null 2> "$LOG.err"
else
    DISK=$DISK KEYS="$KEYS" SMP=2 MEMORY=2G "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 300 > /dev/null 2> "$LOG.err"
fi
tr -d '\r' < "$LOG" > "$LOG.text"
has() { grep -aEq "$1" "$LOG.text" || fail "$2"; }

has '^== end ==$' "the steps did not all run"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.text" && fail "the kernel stopped"
grep -aq 'panicked at' "$LOG.text" && fail "rustc panicked: $(grep -a -A1 'panicked at' "$LOG.text" | tail -1)"
grep -aq '^error' "$LOG.text" && fail "rustc said: $(grep -a '^error' "$LOG.text" | head -1)"
[ "$(grep -ac '"rustc" exited with code 0$' "$LOG.text")" = 3 ] || fail "rustc did not end with 0 all three times"

# rustc -vV: the lines from its first to LLVM's, without a service's line
# that came between them ("[net] IPv6: the router is fe80::2", the night
# test of 2026-12-12: rustc's own seven lines were right).
sed -n '/^rustc 1\.100\.0 /,/^LLVM version: /p' "$LOG.text" | grep -avE '^\[[a-z0-9]+\] ' > "$WORK/version"
cmp -s "$WORK/version" "$WORK/host/version" \
    || fail "rustc -vV on TheTaaJ is not the host's: $(diff "$WORK/host/version" "$WORK/version" | grep '^[<>]' | head -2 | tr '\n' ' ')"

"$TFSTOOL" get "$DISK" out/libtaajfs.rlib > "$WORK/libtaajfs.rlib" || fail "no /out/libtaajfs.rlib on the disk"
cmp -s "$WORK/libtaajfs.rlib" "$WORK/host/libtaajfs.rlib" \
    || fail "taajfs compiled on TheTaaJ is not the host's ($(wc -c < "$WORK/libtaajfs.rlib") and $(wc -c < "$WORK/host/libtaajfs.rlib") bytes; both in $WORK)"
# The empty crate's time: the second `time`'s (rustc -vV is not timed).
EMPTY=$(grep -aEo '^took [0-9.]+ s' "$LOG.text" | sed -n 2p | sed 's/took //; s/ s$//')
[ -n "$EMPTY" ] || fail "no time for the empty crate"
awk -v t="$EMPTY" -v max="$EMPTY_MAX" 'BEGIN { exit !(t <= max) }' || fail "the empty crate took $EMPTY s, more than $EMPTY_MAX"
cat "$WORK/version"
echo "$ARCH: rustc 1.100.0 on TheTaaJ - rustc -vV the host's; taajfs ($(cat "$ROOT"/taajfs/src/*.rs | wc -l) lines) compiled there for $TARGET in $(grep -aEo '^took [0-9.]+ s' "$LOG.text" | head -1 | sed 's/took //'), $(wc -c < "$WORK/libtaajfs.rlib") bytes, the host's rustc's byte for byte; an empty crate in $EMPTY s"
rm -rf "$WORK"
