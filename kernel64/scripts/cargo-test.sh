#!/bin/sh
# cargo-test.sh - cargo on TheTaaJ (K261): Rust's build tool builds a
# project there with no network - its one dependency from a directory
# of crates beside it (vendor/, made by `cargo vendor` on the host; source
# replacement in .cargo/config.toml) - with rustc there, links it with
# lld there, and the program runs; then its tests.
#
#   usage: cargo-test.sh IMAGE DISK LOG CARGO RUSTC STD_DIR LLD LIB_DIR
#
# CARGO and RUSTC are built for TheTaaJ (tools/build-cargo.sh,
# tools/build-rustc.sh), STD_DIR the release's std for x86_64-unknown-taaj
# (its .rlib and .rmeta files), LLD lld for TheTaaJ (make llvm64), LIB_DIR
# what Rust programs are linked with there (libc.a, libunwind.a, the empty
# libm.a, librt.a, libpthread.a, cxx.ld: tools/build-cargo.sh's OUT/lib).
# On the disk: /bin/cargo, /bin/rustc - its sysroot is the directory
# above it - /lib/rustlib/x86_64-unknown-taaj/lib, lld as
# /lib/rustlib/x86_64-unknown-taaj/bin/rust-lld (where rustc looks for
# its linker), LIB_DIR's files in /lib, and the project in /hello.
# TheTaaJ runs, in /hello:
#
#   cargo -V, rustc -V          cargo 1.100.0, rustc 1.100.0
#   with programs cargo build --offline
#                               itoa compiled from vendor/, then hello,
#                               and linked
#   target/debug/hello          "hello: 42 is 42"
#   with programs cargo build --offline
#                               nothing compiled again: "Finished"
#   with programs cargo test --offline
#                               the test binary built and run: 1 passed

set -u
IMAGE=$1
DISK=$2
LOG=$3
CARGO=$4
RUSTC=$5
STD_DIR=$6
LLD=$7
LIB_DIR=$8
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
TARGET=x86_64-unknown-taaj
# The crates `cargo vendor` takes the dependency from on the host: the
# rustc release's own (no network here either).
VENDOR_FROM=${VENDOR_FROM:-$ROOT/host-tools/rustc-1.100.0/vendor}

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
directory() {
    "$TFSTOOL" ls "$DISK" "$1" > /dev/null 2>&1 || "$TFSTOOL" mkdir "$DISK" "$1" > /dev/null || fail "cannot make $1 on the disk"
}
for file in "$CARGO" "$RUSTC" "$LLD" "$LIB_DIR/libc.a" "$LIB_DIR/cxx.ld"; do
    [ -f "$file" ] || fail "no $file"
done
ls "$STD_DIR"/libstd-*.rlib > /dev/null 2>&1 || fail "no std for $TARGET in $STD_DIR"

# The project, and its dependency vendored on the host.
WORK=$(cd "$(dirname "$LOG")" && pwd)/$(basename "$LOG").work
rm -rf "$WORK"
mkdir -p "$WORK/hello/src" "$WORK/hello/.cargo" "$WORK/home"
cat > "$WORK/hello/Cargo.toml" <<'EOF'
[package]
name = "hello"
version = "0.1.0"
edition = "2021"

[dependencies]
itoa = "1"
EOF
cat > "$WORK/hello/src/main.rs" <<'EOF'
// Formats a number with the itoa crate, and checks it with std's.
fn says(n: u64) -> String {
    let mut buffer = itoa::Buffer::new();
    format!("{} is {}", buffer.format(n), n)
}

fn main() {
    println!("hello: {}", says(42));
}

#[cfg(test)]
mod tests {
    #[test]
    fn itoa_says_what_std_says() {
        for n in [0, 7, 42, 1_000_000, u64::MAX] {
            assert_eq!(super::says(n), format!("{n} is {n}"));
        }
    }
}
EOF
cat > "$WORK/home/config.toml" <<EOF
[source.crates-io]
replace-with = "release"
[source.release]
directory = "$VENDOR_FROM"
EOF
(cd "$WORK/hello" && CARGO_HOME="$WORK/home" rustup run 1.100.0 cargo vendor --offline --respect-source-config --quiet vendor > /dev/null) \
    || fail "cargo vendor on the host did not vendor itoa"
ls -d "$WORK/hello/vendor"/itoa* > /dev/null 2>&1 || fail "no itoa in vendor/"
cat > "$WORK/hello/.cargo/config.toml" <<'EOF'
# Crates from vendor/, beside the project: no network.
[source.crates-io]
replace-with = "vendored-sources"
[source.vendored-sources]
directory = "vendor"

# What a Rust program is linked with on TheTaaJ: its C library and the
# system's linker script (as tools/build-cargo.sh links cargo). The linker
# by its path: rustc would look rust-lld up in a PATH of its own making,
# and std starts a program found so only by forking, which TheTaaJ
# cannot.
[target.x86_64-unknown-taaj]
linker = "/lib/rustlib/x86_64-unknown-taaj/bin/rust-lld"
rustflags = ["-Clink-arg=-L/lib", "-Clink-arg=-T/lib/cxx.ld"]
EOF

# TheTaaJ's disk.
for d in bin lib lib/rustlib lib/rustlib/$TARGET lib/rustlib/$TARGET/lib lib/rustlib/$TARGET/bin; do directory "$d"; done
put bin/cargo "$CARGO"
put bin/rustc "$RUSTC"
put "lib/rustlib/$TARGET/bin/rust-lld" "$LLD"
for lib in "$STD_DIR"/*.rlib "$STD_DIR"/*.rmeta; do
    put "lib/rustlib/$TARGET/lib/$(basename "$lib")" "$lib"
done
for file in "$LIB_DIR"/*; do
    put "lib/$(basename "$file")" "$file"
done
for d in $(cd "$WORK/hello" && find . -type d | sort); do
    d=${d#./}
    [ "$d" = . ] && d=
    directory "hello${d:+/$d}"
done
for f in $(cd "$WORK/hello" && find . -type f | sort); do
    put "hello/${f#./}" "$WORK/hello/${f#./}"
done

step() { # step NAME COMMAND...
    out="$(keys "echo == $1 ==") ret ~"
    shift
    for command in "$@"; do out="$out $(keys "$command") ret ~~ ~~"; done
    echo "$out"
}
steps="$(keys 'cd hello') ret ~"
steps="$steps $(step version 'cargo -V' 'rustc -V')"
steps="$steps $(step build 'with programs cargo build --offline' 'target/debug/hello')"
steps="$steps $(step again 'with programs cargo build --offline')"
steps="$steps $(step test 'with programs cargo test --offline')"
steps="$steps $(keys 'echo == end ==') ret ~"

echo "Booting x86_64: cargo builds a project there (log: $LOG)..."
DISK=$DISK KEYS="$steps" SMP=2 MEMORY=2G "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 300 > /dev/null 2> "$LOG.err"
tr -d '\r' < "$LOG" > "$WORK/log"
part() { # part NAME: the lines after "== NAME ==", up to the next mark
    awk -v start="== $1 ==" '$0 == start || index($0, "> " start) && substr($0, length($0) - length(start) + 1) == start { on = 1; next } /(^|> )== [a-z-]+ ==$/ { on = 0 } on' "$WORK/log"
}
has() { # has NAME PATTERN WHY
    part "$1" | grep -aEq "$2" || fail "$3"
}

grep -aq '^== end ==$' "$WORK/log" || fail "the steps did not all run"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$WORK/log" && fail "the kernel stopped"
grep -aq 'panicked at' "$WORK/log" && fail "a program panicked: $(grep -a -A1 'panicked at' "$WORK/log" | tail -1)"
has version '^cargo 1\.100\.0' "cargo -V did not say 1.100.0"
has version '^rustc 1\.100\.0' "rustc -V did not say 1.100.0"
has build 'Compiling itoa v1\.' "cargo did not compile itoa from vendor/"
has build 'Compiling hello v0\.1\.0 \(/hello\)' "cargo did not compile hello"
has build 'Finished `dev` profile' "cargo build did not finish"
has build '^hello: 42 is 42$' "the program cargo built did not run"
has again 'Finished `dev` profile' "a second cargo build did not finish"
part again | grep -aq 'Compiling' && fail "a second cargo build compiled something again"
has test 'Running unittests src/main\.rs' "cargo test did not run the tests"
has test 'test tests::itoa_says_what_std_says \.\.\. ok' "the test did not pass"
has test '^test result: ok\. 1 passed' "cargo test did not say 1 passed"
grep -aE '"(cargo|rustc|rust-lld|hello)" killed' "$WORK/log" && fail "cargo, rustc, lld or the program was killed"
grep -a 'has not answered for' "$WORK/log" && fail "a service stopped answering during the test"

"$TFSTOOL" get "$DISK" hello/Cargo.lock > "$WORK/Cargo.lock" || fail "cargo wrote no Cargo.lock"
grep -q '^name = "itoa"$' "$WORK/Cargo.lock" || fail "Cargo.lock does not name itoa"
echo "x86_64: cargo 1.100.0 on TheTaaJ built hello with itoa from vendor/ (offline), it ran; nothing built again; cargo test passed"
