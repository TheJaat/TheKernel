#!/bin/sh
# cargo-test.sh - cargo on TheTaaJ (K261): Rust's build tool builds a
# project there with no network - its one dependency from a directory
# of crates beside it (vendor/, made by `cargo vendor` on the host; source
# replacement in .cargo/config.toml) - with rustc there, links it with
# lld there, and the program runs; then its tests.
#
#   usage: cargo-test.sh IMAGE DISK LOG CARGO RUSTC STD_DIR LLD LIB_DIR
#   APPEND, in the environment: the append program (make user64)
#   ARCH, in the environment: x86_64 (the default) or aarch64
#   (rustc-aarch64-1) - the machine cargo and rustc are built for and
#   booted on, and the target hello is built for. AArch64 is emulated
#   (TCG): each command is given up to nine minutes there, not three.
#   SPEED, in the environment: "check" (the default) - the edited build
#   must be faster than the cold one - or "say", only saying the two.
#   STD_STAMP, in the environment if given: x.py's .libstd-stamp, which
#   names std's own files; only those are put from STD_DIR. x.py leaves
#   the stage 2 compiler's crates there too (rustc-dev, 400 MB), which
#   the disk has no room for and a program has no use for.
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
#   append src/main.rs "// edited", cargo build --offline
#                               incremental (on by default again, cargo-2):
#                               hello alone compiled again, from rustc's
#                               session directory (locked with flock),
#                               not itoa; the program says the same
#   append src/main.rs "// cold", cargo build --offline
#           --config profile.dev.incremental=false
#                               hello compiled again in full: the time the
#                               incremental build is checked against
#   with programs cargo test --offline
#                               the test binary built and run: 1 passed
#
# hello has a module of 1000 small functions (src/lots.rs, written
# here), so that compiling it in full takes long enough for incremental's
# saving to show. Every rustc run on TheTaaJ pays some seconds that
# incremental cannot save (starting rustc, reading std's metadata,
# linking). With 300 functions, the edited build (9.5 s) and the full one
# (8.8 s) were the same within noise, though rustc's own times showed
# lots.rs's code reused (cargo-2's journal).

set -u
IMAGE=$1
DISK=$2
LOG=$3
CARGO=$4
RUSTC=$5
STD_DIR=$6
LLD=$7
LIB_DIR=$8
APPEND=${APPEND:?the append program (make user64)}
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
ARCH=${ARCH:-x86_64}
case $ARCH in
x86_64) WAIT='~~ ~~' ;;
aarch64) WAIT='~~ ~~ ~~ ~~ ~~ ~~' ;;
*) echo "FAIL: ARCH is x86_64 or aarch64, not $ARCH"; exit 1 ;;
esac
SPEED=${SPEED:-check}
TARGET=$ARCH-unknown-taaj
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
for file in "$CARGO" "$RUSTC" "$LLD" "$LIB_DIR/libc.a" "$LIB_DIR/cxx.ld" "$APPEND"; do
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
mod lots;

fn says(n: u64) -> String {
    let mut buffer = itoa::Buffer::new();
    format!("{} is {}", buffer.format(n), n)
}

fn main() {
    println!("hello: {}", says(42));
    println!("lots: {}", lots::all());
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
# 1000 functions, each with its own closures and iterators to compile.
{
    echo "// Written by cargo-test.sh: work for the compiler."
    i=0
    while [ $i -lt 1000 ]; do
        echo "fn f$i(x: u64) -> u64 {"
        echo "    let v: Vec<u64> = (0..x % 50 + $i).map(|k| k * $i + 1).filter(|k| k % 3 != 0).collect();"
        echo "    v.iter().fold($i, |a, b| a.wrapping_mul(31).wrapping_add(*b))"
        echo "}"
        i=$((i + 1))
    done
    echo "pub fn all() -> u64 {"
    echo "    let mut sum = 0u64;"
    i=0
    while [ $i -lt 1000 ]; do
        echo "    sum = sum.wrapping_add(f$i($i));"
        i=$((i + 1))
    done
    echo "    sum"
    echo "}"
} > "$WORK/hello/src/lots.rs"
cat > "$WORK/home/config.toml" <<EOF
[source.crates-io]
replace-with = "release"
[source.release]
directory = "$VENDOR_FROM"
EOF
(cd "$WORK/hello" && CARGO_HOME="$WORK/home" rustup run 1.100.0 cargo vendor --offline --respect-source-config --quiet vendor > /dev/null) \
    || fail "cargo vendor on the host did not vendor itoa"
ls -d "$WORK/hello/vendor"/itoa* > /dev/null 2>&1 || fail "no itoa in vendor/"
cat > "$WORK/hello/.cargo/config.toml" <<EOF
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
[target.$TARGET]
linker = "/lib/rustlib/$TARGET/bin/rust-lld"
rustflags = ["-Clink-arg=-L/lib", "-Clink-arg=-T/lib/cxx.ld"]
EOF

# TheTaaJ's disk.
for d in bin lib lib/rustlib lib/rustlib/$TARGET lib/rustlib/$TARGET/lib lib/rustlib/$TARGET/bin; do directory "$d"; done
put bin/cargo "$CARGO"
put append "$APPEND"
put bin/rustc "$RUSTC"
put "lib/rustlib/$TARGET/bin/rust-lld" "$LLD"
if [ -n "${STD_STAMP:-}" ]; then
    [ -f "$STD_STAMP" ] || fail "no $STD_STAMP"
    std_files=$(tr '\0' '\n' < "$STD_STAMP" | sed -n 's|^t.*/\(lib[^/]*\.r[a-z]*\)$|\1|p' | sort -u)
    [ -n "$std_files" ] || fail "$STD_STAMP names no files"
else
    std_files=$(cd "$STD_DIR" && ls *.rlib *.rmeta)
fi
for name in $std_files; do
    [ -f "$STD_DIR/$name" ] || fail "no $name in $STD_DIR"
    put "lib/rustlib/$TARGET/lib/$name" "$STD_DIR/$name"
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
    for command in "$@"; do out="$out $(keys "$command") ret $WAIT"; done
    echo "$out"
}
steps="$(keys 'cd hello') ret ~"
steps="$steps $(step version 'cargo -V' 'rustc -V')"
steps="$steps $(step build 'with programs cargo build --offline' 'target/debug/hello')"
steps="$steps $(step again 'with programs cargo build --offline')"
steps="$steps $(step edited 'with files append src/main.rs "// edited"' 'with programs cargo build --offline' 'target/debug/hello')"
steps="$steps $(step cold 'with files append src/main.rs "// cold"' 'with programs cargo build --offline --config profile.dev.incremental=false' 'target/debug/hello')"
# By name (k261-cargo-2's second review): its manifest's names, and
# carried.build-code - so its rustc is asked on that channel, and init's
# check that the program is dynamic is the one that refuses it.
steps="$steps $(step test 'cargo test --offline')"
steps="$steps $(keys 'echo == end ==') ret ~"

echo "Booting $ARCH: cargo builds a project there (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$steps" SLOTS=3 MEMORY=2G QEMU_ARGS="-smp 2 -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 900 > /dev/null 2> "$LOG.err"
else
    DISK=$DISK KEYS="$steps" SMP=2 MEMORY=2G "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 600 > /dev/null 2> "$LOG.err"
fi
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
# k261-cargo-2, second review: this rustc is the static one (libc.a from
# before posix_spawn withheld build-code from a holder's children), run
# by name and signed - the shell gives build-code only to a dynamic image.
part version | grep -a '\[registry\] shell gave rustc:' | grep -q . || fail "the shell gave rustc no names of its own (its manifest's)"
part version | grep -a '\[registry\] shell gave rustc:' | grep -aq 'build-code' && fail "the static rustc was given build-code: $(part version | grep -a 'shell gave rustc' | head -1)"
# And cargo's rustc - the same static one, signed - is refused build-code
# by init (the second review's design, init's checks on the object it
# starts): started `with programs`, cargo holds no carried.build-code, so
# it was not asked on that channel; started by name, it was, and a static
# program is refused - it could not load a library anyway.
has build "^\\[init\\] build-code not handed to rustc: not asked on carried.build-code's channel" "init did not refuse build-code to the rustc of cargo started with programs: $(part build | grep -a 'init\\] build-code' | head -2)"
has test "^\\[init\\] build-code not handed to rustc: the program is not linked against shared libraries" "init did not refuse build-code to cargo's static rustc: $(part test | grep -a 'init\\] build-code' | head -2)"
grep -aq '^\[init\] build-code handed' "$WORK/log" && fail "init handed build-code to the static rustc: $(grep -a 'init\] build-code' "$WORK/log" | head -2)"
has build 'Compiling itoa v1\.' "cargo did not compile itoa from vendor/"
has build 'Compiling hello v0\.1\.0 \(/hello\)' "cargo did not compile hello"
has build 'Finished `dev` profile' "cargo build did not finish"
has build '^hello: 42 is 42$' "the program cargo built did not run"
has again 'Finished `dev` profile' "a second cargo build did not finish"
part again | grep -aq 'Compiling' && fail "a second cargo build compiled something again"
# Incremental: the edited build compiled hello alone, faster than the
# same build without incremental, and the program said the same each
# time.
has edited 'Compiling hello v0\.1\.0 \(/hello\)' "after an edit, cargo did not compile hello again"
part edited | grep -aq 'Compiling itoa' && fail "after an edit to hello, cargo compiled itoa again"
has cold 'Compiling hello v0\.1\.0 \(/hello\)' "with incremental off, cargo did not compile hello again"
part cold | grep -aq 'Compiling itoa' && fail "with incremental off, cargo compiled itoa again"
for name in build edited cold; do
    has $name '^hello: 42 is 42$' "the program said something else after the $name build"
    [ "$(part $name | grep -a '^lots: ')" = "$(part build | grep -a '^lots: ')" ] || fail "lots: said something else after the $name build"
done
# (Not in the registry's lines: its list of names a program may ask
# for says "files.unlock files.slots", whose "lock files" matched -
# full-1217's cargo64, with nothing refused.)
grep -av '^\[registry\]' "$WORK/log" | grep -aEi 'incremental compilation|could not (create|lock)|lock file|database is locked|ENOLCK|No locks available' \
    && fail "a lock was refused (rustc's session directory, or cargo's)"
seconds() { # seconds NAME: cargo's "Finished ... in 12.34s" or "in 1m 05s", in seconds
    part "$1" | grep -a 'Finished `dev` profile' | tail -1 | awk '{
        if (match($0, / in [0-9]+m [0-9]+s/)) { split(substr($0, RSTART + 4), t, /[ms ]+/); print t[1] * 60 + t[2] }
        else if (match($0, / in [0-9.]+s/)) print substr($0, RSTART + 4, RLENGTH - 5) + 0
    }'
}
EDITED=$(seconds edited)
COLD=$(seconds cold)
[ -n "$EDITED" ] && [ -n "$COLD" ] || fail "cargo did not say how long the edited and cold builds took"
if [ "$SPEED" = check ]; then
    awk -v e="$EDITED" -v c="$COLD" 'BEGIN { exit !(e < c) }' || fail "the incremental build ($EDITED s) was not faster than one without ($COLD s)"
fi
# rustc's incremental cache: a directory for the crate, and in it a
# session finished (s-..., no longer s-...-working) beside its lock file,
# taken with flock while rustc worked in it.
CRATE_DIR=$("$TFSTOOL" ls "$DISK" hello/target/debug/incremental 2> /dev/null | grep -o 'hello-[A-Za-z0-9]*' | head -1)
[ -n "$CRATE_DIR" ] || fail "rustc kept no incremental directory (target/debug/incremental/hello-*)"
SESSIONS=$("$TFSTOOL" ls "$DISK" "hello/target/debug/incremental/$CRATE_DIR" 2> /dev/null)
echo "$SESSIONS" | grep -q 's-[^ ]*\.lock' || fail "no session lock file in $CRATE_DIR"
echo "$SESSIONS" | grep -v '\.lock' | grep -q 's-' || fail "no session directory in $CRATE_DIR"
echo "$SESSIONS" | grep -q -- '-working' && fail "a session was left unfinished (-working) in $CRATE_DIR"
has test 'Running unittests src/main\.rs' "cargo test did not run the tests"
has test 'test tests::itoa_says_what_std_says \.\.\. ok' "the test did not pass"
has test '^test result: ok\. 1 passed' "cargo test did not say 1 passed"
grep -aE '"(cargo|rustc|rust-lld|hello)" killed' "$WORK/log" && fail "cargo, rustc, lld or the program was killed"
grep -a 'has not answered for' "$WORK/log" && fail "a service stopped answering during the test"

"$TFSTOOL" get "$DISK" hello/Cargo.lock > "$WORK/Cargo.lock" || fail "cargo wrote no Cargo.lock"
grep -q '^name = "itoa"$' "$WORK/Cargo.lock" || fail "Cargo.lock does not name itoa"
echo "$ARCH: cargo 1.100.0 on TheTaaJ built hello with itoa from vendor/ (offline), it ran; nothing built again; after an edit, incremental compiled hello alone in $EDITED s (in full: $COLD s), and it said the same; cargo test passed"
