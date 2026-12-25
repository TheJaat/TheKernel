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
#   usage: procmacro-test.sh IMAGE DISK LOG RUSTC STD_DIR LLD LIB_DIR
#
# RUSTC is the dynamic rustc, STD_DIR its std for x86_64-unknown-taaj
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
TARGET=x86_64-unknown-taaj
WAIT="~~ ~~"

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
steps="$steps $(keys 'echo == end ==') ret ~"

echo "Booting x86_64: rustc builds and uses a proc-macro there (log: $LOG)..."
DISK=$DISK KEYS="$steps" SMP=2 MEMORY=2G "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 900 > /dev/null 2> "$LOG.err"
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
[ "$(grep -ac '"rustc" exited with code 0$' "$WORK/log")" = 3 ] || fail "rustc did not end with 0 for -vV, the macro and the program"
has denied 'dlopen failed: .*build-code' "rustc without build-code did not say the macro needs it: $(part denied | grep -a 'error' | head -3)"
part denied | grep -aq 'linked the unsigned file' && fail "the macro was loaded without build-code"
grep -aE '"(rustc|rust-lld|hello)" killed' "$WORK/log" && fail "rustc, lld or the program was killed"
grep -a 'has not answered for' "$WORK/log" && fail "a service stopped answering during the test"
part program | grep -a 'imaged\] linked' | sed 's/^/procmacro-test: /'
echo "x86_64: rustc on TheTaaJ built a proc-macro, loaded it into itself through build-code (unsigned), and the program using it ran; without build-code, refused"
