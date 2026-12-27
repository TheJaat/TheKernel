#!/bin/sh
# procmacro-test.sh - Rust proc-macros on TheTaaJ (k261-macros-2, K261):
# rustc, a dynamic program (tools/build-rustc-dynamic.sh), compiles a
# derive of its own into a proc-macro - an unsigned library in /target -
# and then a program using it, loading the macro into itself through
# build-code (imaged's LoadFile, the user's option A: rustc's manifest
# says `uses build-code`). The program runs. Without build-code the
# macro is refused, and rustc says why.
#
#   rustc -vV        rustc 1.100.0, started from imaged's image (linked
#                    with libc.so, libunwind.so and libc++.so)
#   rustc ... --crate-type proc-macro derive.rs
#                    /target/libhello_derive.so: a library with std
#                    inside (rustc links a proc-macro's std statically
#                    unless asked otherwise), needing libc.so and
#                    libunwind.so
#   rustc ... --extern hello_derive=/target/libhello_derive.so main.rs
#                    imaged links the unsigned macro into rustc; the
#                    derive writes `fn hello()`
#   hello            "hello: derived by a proc-macro on TheTaaJ: Point"
#   with files rustc ... main.rs
#                    no build-code: rustc cannot load the macro (dlopen's
#                    EPERM, said by rustc)
#
# With CARGO in the environment (cargo for TheTaaJ, tools/build-cargo.sh;
# k261-cargo-1, `make cargo-procmacro64-test`), cargo too - run by name,
# its manifest saying `carries build-code` (the user's choice: cargo
# holds it without using it and hands it only to the rustc it starts):
#
#   cargo build      in /app: hello_derive (a path dependency, the same
#                    derive) built by rustc, then app's build script -
#                    which uses the derive itself, compiled by rustc with
#                    build-code - and app. The build script, run by cargo,
#                    starts rustc on a crate using the derive: that rustc
#                    has the build script's names, so no build-code, and
#                    must fail saying so (a build script never gets the
#                    right, nor carries it: else this rustc, the signed
#                    one, would have been handed it)
#   target/.../app   "hello: ...: Point", "build script: ...: BuildScript"
#                    and "build script's rustc: refused: ...build-code"
#   cargo build      in /serde_app: serde with its derive, and syn, quote,
#                    proc-macro2 and unicode-ident, from a local mirror
#                    (tools/cargo-mirror.py of the release's vendored
#                    crates, MIRROR_FROM) - their build scripts run
#   target/.../serde_app
#                    "serde: Point { x: 1, y: 2 }", deserialized by the
#                    derived Deserialize
#   with programs cargo build --target-dir t2
#                    cargo given no build-code to carry: its rustc cannot
#                    load hello_derive, and says it needs build-code
#   cargo build      in /long_app (k261-cargo-2's fourth review): the
#                    derive again, with 1200 more `--cfg`s for every
#                    rustc (its own .cargo/config.toml) - too long for a
#                    start's request (E2BIG), so cargo runs rustc with
#                    `@/tmp/cargo-argfile.X`; init takes that file
#                    unread (the fifth review: the stable channel guards
#                    it) and hands build-code, and long_app runs
#
#   usage: procmacro-test.sh IMAGE DISK LOG RUSTC STD_DIR LLD LIB_DIR
#
# ARCH, in the environment: x86_64 (the default) or aarch64 (k261-rest-1:
# aarch64-procmacro-test and aarch64-cargo-procmacro-test - the same steps
# and checks, IMAGE the AArch64 kernel, the boot under TCG with the disk
# on virtio-mmio, its waits longer). RUSTC is the dynamic rustc, STD_DIR its
# std for ARCH-unknown-taaj
# (rlibs, rmeta and libstd-HASH.so: rustc's sysroot, /lib/rustlib/...),
# LLD lld for TheTaaJ (rust-lld), LIB_DIR what programs link with
# (libc.a, cxx.ld - a static program - and libc.so, libunwind.so,
# libc_nonshared.a, library_note.o and the empty libm.a ... - a
# library): put in /lib. The Makefile puts the libc, libunwind, libc++
# and rustc-std packages in /system and signs rustc in /bin.

set -u
IMAGE=$1
DISK=$2
LOG=$3
RUSTC=$4
STD_DIR=$5
LLD=$6
LIB_DIR=$7
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
ARCH=${ARCH:-x86_64}
case $ARCH in
x86_64) WAIT="~~ ~~" ;;
# Under TCG each step takes some ten times as long.
aarch64) WAIT="~~ ~~ ~~ ~~ ~~ ~~" ;;
*) echo "FAIL: ARCH is x86_64 or aarch64, not $ARCH"; exit 1 ;;
esac
TARGET=$ARCH-unknown-taaj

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
for file in "$RUSTC" "$LLD" "$LIB_DIR/libc.a" "$LIB_DIR/cxx.ld" "$LIB_DIR/libc.so" "$LIB_DIR/library_note.o"; do
    [ -f "$file" ] || fail "no $file"
done
ls "$STD_DIR"/libstd-*.so > /dev/null 2>&1 || fail "no libstd-*.so in $STD_DIR"
ls "$STD_DIR"/libproc_macro-*.rlib > /dev/null 2>&1 || fail "no proc_macro for $TARGET in $STD_DIR"

WORK=$(cd "$(dirname "$LOG")" && pwd)/$(basename "$LOG").work
rm -rf "$WORK"
mkdir -p "$WORK/src"
# A derive of its own: no crate from outside (syn and quote are not on
# the disk), only proc_macro's token trees.
cat > "$WORK/src/derive.rs" <<'EOF'
//! hello_derive (k261-macros-2): #[derive(Hello)] gives the type a
//! `hello()` saying its name - written by rustc on TheTaaJ, run inside it.
extern crate proc_macro;
use proc_macro::{TokenStream, TokenTree};

#[proc_macro_derive(Hello)]
pub fn derive_hello(input: TokenStream) -> TokenStream {
    let mut tokens = input.into_iter();
    let mut name = String::new();
    while let Some(token) = tokens.next() {
        if let TokenTree::Ident(word) = &token {
            if word.to_string() == "struct" || word.to_string() == "enum" {
                if let Some(TokenTree::Ident(n)) = tokens.next() {
                    name = n.to_string();
                }
                break;
            }
        }
    }
    format!("impl {name} {{ pub fn hello() -> String {{ String::from(\"derived by a proc-macro on TheTaaJ: {name}\") }} }}")
        .parse()
        .unwrap()
}
EOF
# `extern crate`: rustc says why a crate named so did not load (a `use`
# alone looks it up quietly, and says only "can't find crate").
cat > "$WORK/src/main.rs" <<'EOF'
extern crate hello_derive;
use hello_derive::Hello;

#[derive(Hello)]
#[allow(dead_code)]
struct Point {
    x: i32,
    y: i32,
}

fn main() {
    println!("hello: {}", Point::hello());
}
EOF

# The disk: rustc in /bin (signed by the Makefile), its sysroot above it.
for d in bin lib lib/rustlib lib/rustlib/$TARGET lib/rustlib/$TARGET/lib lib/rustlib/$TARGET/bin src target; do directory "$d"; done
put bin/rustc "$RUSTC"
put "lib/rustlib/$TARGET/bin/rust-lld" "$LLD"
for file in "$STD_DIR"/*.rlib "$STD_DIR"/*.rmeta "$STD_DIR"/libstd-*.so; do
    put "lib/rustlib/$TARGET/lib/$(basename "$file")" "$file"
done
for file in "$LIB_DIR"/*; do
    put "lib/$(basename "$file")" "$file"
done
# A dynamic library's own post-link object, where rustc looks for it.
put "lib/rustlib/$TARGET/lib/library_note.o" "$LIB_DIR/library_note.o"
put src/derive.rs "$WORK/src/derive.rs"
put src/main.rs "$WORK/src/main.rs"

# cargo (k261-cargo-1): two projects, and a mirror of crates.
CARGO=${CARGO:-}
if [ -n "$CARGO" ]; then
    MIRROR_FROM=${MIRROR_FROM:-$ROOT/host-tools/rustc-1.100.0/vendor}
    SERDE="serde-1.0.228 serde_core-1.0.228 serde_derive-1.0.228 syn-2.0.118 quote-1.0.46 proc-macro2-1.0.106 unicode-ident-1.0.24"
    [ -f "$CARGO" ] || fail "no $CARGO"
    mirror_dirs=
    for crate in $SERDE; do
        [ -f "$MIRROR_FROM/$crate/Cargo.toml" ] || fail "no $crate in $MIRROR_FROM"
        mirror_dirs="$mirror_dirs $MIRROR_FROM/$crate"
    done
    # shellcheck disable=SC2086
    python3 -I "$ROOT/tools/cargo-mirror.py" "$WORK/mirror" $mirror_dirs > "$WORK/mirror.out" 2>&1 \
        || fail "cargo-mirror.py did not make the mirror: $(cat "$WORK/mirror.out")"
    mkdir -p "$WORK/app/src" "$WORK/app/hello_derive/src" "$WORK/serde_app/src" "$WORK/long_app/src" "$WORK/long_app/.cargo"
    cat > "$WORK/app/Cargo.toml" <<'EOF'
[package]
name = "app"
version = "0.1.0"
edition = "2021"

[dependencies]
hello_derive = { path = "hello_derive" }

[build-dependencies]
hello_derive = { path = "hello_derive" }
EOF
    cat > "$WORK/app/hello_derive/Cargo.toml" <<'EOF'
[package]
name = "hello_derive"
version = "0.1.0"
edition = "2021"

[lib]
proc-macro = true
EOF
    cp "$WORK/src/derive.rs" "$WORK/app/hello_derive/src/lib.rs"
    cat > "$WORK/app/src/main.rs" <<'EOF'
extern crate hello_derive;
use hello_derive::Hello;

#[derive(Hello)]
#[allow(dead_code)]
struct Point {
    x: i32,
    y: i32,
}

fn main() {
    println!("hello: {}", Point::hello());
    println!("build script: {}", env!("BUILD_SCRIPT_SAYS"));
    println!("build script's rustc: {}", env!("BUILD_SCRIPT_RUSTC"));
}
EOF
    # The build script: arbitrary code cargo runs. It uses the derive
    # (compiled by cargo's rustc, which may load it), then tries what any
    # build script could: rustc on a crate using the macro. Its rustc has
    # its names - never build-code - and must say so.
    cat > "$WORK/app/build.rs" <<'EOF'
// `extern crate`: rustc says why a crate named so did not load.
extern crate hello_derive;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(hello_derive::Hello)]
struct BuildScript;

/// A file named libhello_derive-*.so under `dir`, at any depth.
fn find(dir: &Path) -> Option<PathBuf> {
    for entry in std::fs::read_dir(dir).ok()? {
        let path = entry.ok()?.path();
        let name = path.file_name().and_then(|name| name.to_str()).unwrap_or("");
        if name.starts_with("libhello_derive-") && name.ends_with(".so") && path.is_file() {
            return Some(path);
        }
        if path.is_dir() {
            if let Some(found) = find(&path) {
                return Some(found);
            }
        }
    }
    None
}

/// The derive cargo built, somewhere under target/debug (cargo 1.100
/// keeps a crate's files in build/NAME/HASH/out).
fn derive_library(out: &Path) -> PathBuf {
    let target = out.ancestors().find(|dir| dir.file_name().is_some_and(|name| name == "target")).expect("OUT_DIR is under target/");
    find(&target.join("debug")).unwrap_or_else(|| panic!("no libhello_derive-*.so under {}", target.display()))
}

fn main() {
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let rustc = std::env::var("RUSTC").expect("RUSTC");
    let library = derive_library(&out);
    let probe = out.join("probe.rs");
    std::fs::write(&probe, "extern crate hello_derive;\n#[derive(hello_derive::Hello)]\npub struct Probe;\n").expect("probe.rs");
    let ran = Command::new(&rustc)
        .args(["--edition", "2021", "--crate-type", "lib", "--emit", "metadata", "--crate-name", "probe"])
        .arg("--extern")
        .arg(format!("hello_derive={}", library.display()))
        .arg("-o")
        .arg(out.join("libprobe.rmeta"))
        .arg(&probe)
        .output()
        .expect("rustc started");
    let said = String::from_utf8_lossy(&ran.stderr);
    if ran.status.success() {
        panic!("the build script's rustc loaded the proc-macro: the build script had build-code");
    }
    let why = said.lines().find(|line| line.contains("build-code")).unwrap_or_else(|| panic!("the build script's rustc failed, not for build-code: {said}"));
    println!("cargo:rustc-env=BUILD_SCRIPT_SAYS={}", BuildScript::hello());
    println!("cargo:rustc-env=BUILD_SCRIPT_RUSTC=refused: {}", why.trim());
    println!("cargo:rerun-if-changed=build.rs");
}
EOF
    # A long command line (the fourth review): cargo joins these flags to
    # the root's, for every rustc of this project.
    cat > "$WORK/long_app/Cargo.toml" <<'EOF'
[package]
name = "long_app"
version = "0.1.0"
edition = "2021"

[dependencies]
hello_derive = { path = "../app/hello_derive" }
EOF
    {
        echo "[target.$TARGET]"
        printf 'rustflags = ['
        n=0
        while [ $n -lt 1200 ]; do
            printf '"--cfg=k261_padding_%04d", ' $n
            n=$((n + 1))
        done
        echo ']'
    } > "$WORK/long_app/.cargo/config.toml"
    cat > "$WORK/long_app/src/main.rs" <<'EOF'
use hello_derive::Hello;

#[derive(Hello)]
#[allow(dead_code)]
struct Point {
    x: i32,
    y: i32,
}

fn main() {
    assert!(cfg!(k261_padding_1199), "the last of the long command line's flags reached rustc");
    println!("long_app: {}", Point::hello());
}
EOF
    cat > "$WORK/serde_app/Cargo.toml" <<'EOF'
[package]
name = "serde_app"
version = "0.1.0"
edition = "2021"

[dependencies]
serde = { version = "1", features = ["derive"] }
EOF
    cat > "$WORK/serde_app/src/main.rs" <<'EOF'
use serde::de::value::{Error, MapDeserializer};
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize, Serialize, PartialEq)]
struct Point {
    x: i32,
    y: i32,
}

fn serializable<T: Serialize>(_: &T) {}

fn main() {
    let fields = vec![("x", 1), ("y", 2)];
    let point = Point::deserialize(MapDeserializer::<_, Error>::new(fields.into_iter())).expect("a Point");
    serializable(&point);
    assert_eq!(point, Point { x: 1, y: 2 });
    println!("serde: {point:?}");
}
EOF
    # For every project: crates.io is the mirror; the linker, and where
    # libc.so, libunwind.so and libc_nonshared.a lie (-L native: rustc
    # looks for its post-link objects there too) - for every link, a
    # program's, a build script's and a proc-macro's: without --target
    # cargo gives a project's flags to what runs inside its build too.
    # Programs and build scripts are linked with libc.so (-crt-static),
    # as the proc-macros are: a static one needs the system's linker
    # script (libunwind's __eh_frame_start and the rest are its), which
    # would leave a proc-macro - a library - no dynamic section; and
    # cargo has no stable way to give the two different flags.
    cat > "$WORK/config.toml" <<EOF
[source.crates-io]
replace-with = "mirror"
[source.mirror]
local-registry = "/lib/crates"

[target.$TARGET]
linker = "/lib/rustlib/$TARGET/bin/rust-lld"
rustflags = ["-L", "native=/lib", "-C", "target-feature=-crt-static"]
EOF
    put_tree() { # put_tree FROM TO: a host directory, all of it
        for dir in $(cd "$1" && find . -type d | sort); do
            dir=${dir#./}
            [ "$dir" = . ] && dir=
            directory "$2${dir:+/$dir}"
        done
        for file in $(cd "$1" && find . -type f | sort); do
            put "$2/${file#./}" "$1/${file#./}"
        done
    }
    directory .cargo
    put .cargo/config.toml "$WORK/config.toml"
    put bin/cargo "$CARGO"
    put_tree "$WORK/mirror" lib/crates
    put_tree "$WORK/app" app
    put_tree "$WORK/serde_app" serde_app
    put_tree "$WORK/long_app" long_app
fi

LINK="-C linker=/lib/rustlib/$TARGET/bin/rust-lld -L native=/lib"
MACRO="rustc --edition 2021 --crate-type proc-macro --crate-name hello_derive $LINK -o /target/libhello_derive.so src/derive.rs"
PROGRAM="--edition 2021 --crate-name hello $LINK -C link-arg=-T/lib/cxx.ld --extern hello_derive=/target/libhello_derive.so -o /target/hello src/main.rs"
step() { # step NAME COMMAND...
    out="$(keys "echo == $1 ==") ret ~"
    shift
    for command in "$@"; do out="$out $(keys "$command") ret $WAIT"; done
    echo "$out"
}
steps="$(step version 'rustc -vV')"
steps="$steps $(step macro "$MACRO")"
steps="$steps $(step program "rustc $PROGRAM" 'target/hello')"
steps="$steps $(step denied "with files rustc $PROGRAM")"
if [ -n "$CARGO" ]; then
    APP=target/debug
    # A build waited for up to nine minutes (syn, compiled on TheTaaJ);
    # under TCG, longer.
    [ "$ARCH" = aarch64 ] && WAIT="~~ ~~ ~~ ~~ ~~ ~~ ~~ ~~ ~~ ~~ ~~ ~~ ~~ ~~ ~~ ~~ ~~ ~~" || WAIT="~~ ~~ ~~ ~~ ~~ ~~"
    steps="$steps $(keys 'cd /app') ret ~ $(step cargo 'cargo -V' 'cargo build --offline' "$APP/app")"
    steps="$steps $(keys 'cd /serde_app') ret ~ $(step serde 'cargo build --offline' "$APP/serde_app")"
    steps="$steps $(keys 'cd /app') ret ~ $(step nocarry 'with programs cargo build --offline --target-dir t2')"
    steps="$steps $(keys 'cd /long_app') ret ~ $(step argfile 'cargo build --offline' "$APP/long_app")"
fi
steps="$steps $(keys 'echo == end ==') ret ~"

# cargo's builds - serde's syn among them - take minutes more.
SECONDS_MAX=900
[ -z "$CARGO" ] || SECONDS_MAX=2400
echo "Booting $ARCH: rustc builds and uses a proc-macro there (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    # The disk on virtio-mmio (virtio-blk-device), as aarch64-cargo-mirror-test's.
    [ -z "$CARGO" ] && SECONDS_MAX=3600 || SECONDS_MAX=10800
    KEYS="$steps" SLOTS=3 MEMORY=2G QEMU_ARGS="-smp 2 -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" "$SECONDS_MAX" > /dev/null 2> "$LOG.err"
else
    DISK=$DISK KEYS="$steps" SMP=2 MEMORY=2G "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" "$SECONDS_MAX" > /dev/null 2> "$LOG.err"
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
has version '^rustc 1\.100\.0' "rustc -vV did not say 1.100.0: $(part version | grep -a 'rustc\|imaged\|refused' | head -3)"
has version '\[imaged\] linked /bin/rustc with .*libc\.so' "imaged did not link rustc with libc.so (is it dynamic?)"
"$TFSTOOL" ls "$DISK" target 2> /dev/null | grep -q 'libhello_derive\.so' || fail "rustc made no /target/libhello_derive.so: $(part macro | grep -a 'error' | head -3)"
has program '\[imaged\] linked the unsigned file libhello_derive\.so for a running process' "imaged did not link the unsigned macro for rustc: $(part program | grep -a 'imaged\|error' | head -3)"
has program '^hello: derived by a proc-macro on TheTaaJ: Point$' "the program using the derive did not run: $(part program | grep -a 'error\|hello' | head -3)"
[ -n "$CARGO" ] || [ "$(grep -ac '"rustc" exited with code 0$' "$WORK/log")" = 3 ] || fail "rustc did not end with 0 for -vV, the macro and the program"
has denied 'dlopen failed: .*build-code' "rustc without build-code did not say the macro needs it: $(part denied | grep -a 'error' | head -3)"
part denied | grep -aq 'linked the unsigned file' && fail "the macro was loaded without build-code"
# k261-cargo-2's second review: build-code is no name - init hands it to
# the signed, dynamic /bin/rustc as a startup handle, asked by the shell
# on carried.build-code's channel - so rustc's namespace has none, and
# neither has anything it starts (its linker, a project's `linker =
# "./evil"`): the handle itself cannot be handed on.
part program | grep -a '\[registry\] shell gave rustc:' | grep -q . || fail "the shell gave rustc no names of its own: $(part program | grep -a 'gave' | head -3)"
grep -a '\[registry\] [a-z-]* gave [a-z-]*:' "$WORK/log" | grep -aEq '[ :=]build-code( |=|$)' && fail "a namespace was given build-code: $(grep -a 'gave' "$WORK/log" | grep -a 'build-code' | head -2)"
has program '^\[init\] build-code handed to rustc: asked on carried.build-code.s channel' "init did not hand build-code to rustc typed by name: $(part program | grep -a 'init\] build-code\|error' | head -3)"
part denied | grep -aq '^\[init\] build-code handed' && fail "init handed build-code to rustc started with files"
if [ -n "$CARGO" ]; then
    grep -aq 'panicked at' "$WORK/log" && fail "a program panicked: $(grep -a -A1 'panicked at' "$WORK/log" | head -4)"
    has cargo '^cargo 1\.100\.0' "cargo -V did not say 1.100.0"
    # cargo given build-code to carry, by its manifest: the shell's own
    # carried.build-code, init's channel to ask on (k261-cargo-2's second
    # review). init hands rustc build-code; the build script's rustc asks
    # nothing - and no namespace has either name but cargo's.
    has cargo '\[registry\] shell gave cargo: .* carried\.build-code( |$)' "the shell did not give cargo build-code to carry: $(part cargo | grep -a 'registry\] shell gave' | head -2)"
    part cargo | grep -aq 'cargo gave rustc:' || fail "cargo did not give rustc a namespace of its own: $(part cargo | grep -a 'cargo gave' | head -3)"
    part cargo | grep -a 'cargo gave' | grep -aq 'build-code' && fail "cargo handed a build-code name on: $(part cargo | grep -a 'cargo gave' | grep -a 'build-code' | head -2)"
    has cargo '^\[init\] build-code handed to rustc: asked on carried.build-code.s channel' "init did not hand build-code to cargo's rustc: $(part cargo | grep -a 'init\] build-code' | head -3)"
    # Every rustc cargo starts is decided by init, and nothing else is:
    # the build script's rustc, started by a program holding no
    # carried.build-code, asks nothing (the third review).
    [ "$(part cargo | grep -ac '^\[init\] build-code')" -eq "$(part cargo | grep -ac 'cargo gave rustc:')" ] ||
        fail "init decided build-code for other than cargo's rustc starts: $(part cargo | grep -ac '^\[init\] build-code') decisions, $(part cargo | grep -ac 'cargo gave rustc:') rustc"
    part cargo | grep -aq 'cargo gave build-script' || fail "cargo started no build script (or not in its own namespace)"
    has cargo 'Compiling hello_derive v0\.1\.0 \(/app/hello_derive\)' "cargo did not compile hello_derive: $(part cargo | grep -a 'error' | head -3)"
    has cargo 'Compiling app v0\.1\.0 \(/app\)' "cargo did not compile app: $(part cargo | grep -a 'error' | head -5)"
    has cargo 'Finished `dev` profile' "cargo build did not finish: $(part cargo | grep -a 'error\|panicked' | head -5)"
    has cargo '\[imaged\] linked the unsigned file libhello_derive-[0-9a-f]*\.so for a running process' "imaged did not link hello_derive for cargo's rustc"
    has cargo '^hello: derived by a proc-macro on TheTaaJ: Point$' "app, using the derive, did not run: $(part cargo | grep -a '^hello\|error' | head -3)"
    has cargo '^build script: derived by a proc-macro on TheTaaJ: BuildScript$' "the build script did not use the derive"
    has cargo "^build script's rustc: refused: .*build-code" "the build script's rustc was not refused the macro for want of build-code: $(part cargo | grep -a 'build script' | head -3)"
    has serde 'Compiling serde_derive v1\.0\.228' "cargo did not compile serde_derive from the mirror: $(part serde | grep -a 'error' | head -5)"
    has serde 'Compiling syn v2\.' "cargo did not compile syn from the mirror"
    has serde 'Compiling serde_app v0\.1\.0 \(/serde_app\)' "cargo did not compile serde_app: $(part serde | grep -a 'error' | head -5)"
    has serde 'Finished `dev` profile' "the serde build did not finish: $(part serde | grep -a 'error\|panicked' | head -5)"
    has serde '\[imaged\] linked the unsigned file libserde_derive-[0-9a-f]*\.so for a running process' "imaged did not link serde_derive for rustc"
    has serde '^serde: Point \{ x: 1, y: 2 \}$' "serde_app did not run: $(part serde | grep -a 'serde\|error' | head -3)"
    has nocarry 'dlopen failed: .*build-code' "cargo with nothing to carry: rustc did not say the macro needs build-code: $(part nocarry | grep -a 'error' | head -3)"
    part nocarry | grep -aq '^\[init\] build-code handed' && fail "init handed build-code to the rustc of a cargo with nothing to carry"
    part nocarry | grep -aq 'linked the unsigned file' && fail "a macro was loaded by cargo's rustc with nothing carried"
    part nocarry | grep -aq 'Finished `dev` profile' && fail "cargo with nothing to carry finished a build that needs a macro"
    # The fourth review: arguments too long for a request go in cargo's
    # argument file; init takes it unread (the fifth review), says so,
    # and hands build-code.
    has argfile '^\[init\] rustc: argument file /tmp/cargo-argfile\.[^ ]* not read; the stable channel guards it$' "init did not say it took cargo's argument file unread: $(part argfile | grep -a 'init\]\|error' | head -5)"
    has argfile '^\[init\] build-code handed to rustc' "init did not hand build-code to a rustc started with an argument file: $(part argfile | grep -a 'init\] build-code' | head -3)"
    part argfile | grep -aq '^\[init\] build-code not handed' && fail "init refused build-code in the long build: $(part argfile | grep -a 'init\] build-code not' | head -3)"
    has argfile 'Compiling long_app v0\.1\.0 \(/long_app\)' "cargo did not compile long_app: $(part argfile | grep -a 'error' | head -5)"
    has argfile 'Finished `dev` profile' "the long build did not finish: $(part argfile | grep -a 'error\|panicked' | head -5)"
    has argfile '^long_app: derived by a proc-macro on TheTaaJ: Point$' "long_app did not run: $(part argfile | grep -a 'long_app\|error\|panicked' | head -3)"
fi
grep -aE '"(rustc|rust-lld|hello|cargo|app|serde_app|long_app|build-script-build)" killed' "$WORK/log" && fail "rustc, lld, cargo or a program was killed"
grep -a 'has not answered for' "$WORK/log" && fail "a service stopped answering during the test"
part program | grep -a 'imaged\] linked' | sed 's/^/procmacro-test: /'
echo "$ARCH: rustc on TheTaaJ built a proc-macro, loaded it into itself through build-code (unsigned), and the program using it ran; without build-code, refused"
[ -z "$CARGO" ] || echo "$ARCH: cargo carried build-code to its rustc alone: a derive crate and serde_derive (syn, quote, from a mirror) built and ran; its build script's rustc was refused the macro; cargo given nothing to carry, refused; a command line too long for a request went through cargo's argument file, taken unread by init"
