#!/bin/sh
# ninja-test.sh - Ninja on TheTaaJ (K263): ninja builds a program of two
# C files and a header with tcc, there, from a build.ninja, and builds
# again only what a change makes out of date. Ninja starts each command
# through /bin/sh with posix_spawn and waits for their output with
# ppoll, as on Linux. The objects and the program are compared byte for
# byte with what the host's cross tcc makes from the same sources.
#
#   usage: ninja-test.sh ARCH IMAGE DISK LOG TCC_DIR LIBC_A NINJA
#
# NINJA is ninja built for ARCH (make ninja64, ninja-aarch64); APPEND,
# in the environment, the append program for ARCH; SH the sh program,
# put at /bin/sh, where ninja starts its commands. TheTaaJ runs, in /proj:
#
#   ninja --version             1.12.1
#   with programs ninja         CC main.o, CC util.o, LINK prog
#   ./prog                      "prog: 42"
#   with programs ninja         ninja: no work to do.
#   append util.c, ninja        util.o alone compiled again, and the link
#   append util.h, ninja        both compiled again (each needs util.h)
#   with files ninja -t commands prog   the three commands, said
#   append main.c, ninja -n     "CC main.o" said, tcc not started; then
#                               ninja runs it, and the link
#   ninja bad.o                 FAILED: bad.o, tcc's error, and ninja
#                               exits with 1
#   with files ninja -t clean   Cleaning... 3 files.
#   with files ninja            without the right to start programs:
#                               ninja cannot start sh
#   with programs ninja, ./prog everything again; "prog: 42"

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
TCC_DIR=$(cd "$5" && pwd)
LIBC_A=$6
NINJA=$7
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
APPEND=${APPEND:?the append program, built for $ARCH}
SH=${SH:?the sh program, built for $ARCH}

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

WORK=$(cd "$(dirname "$LOG")" && pwd)/$(basename "$LOG").work
rm -rf "$WORK"
mkdir -p "$WORK"
cat > "$WORK/build.ninja" <<'EOF'
# A program of two files and a header, built with tcc.
cc = tcc

rule cc
  command = $cc -c $in -o $out
  description = CC $out

rule link
  command = $cc $in -o $out
  description = LINK $out

build main.o: cc main.c | util.h
build util.o: cc util.c | util.h
build prog: link main.o util.o
build bad.o: cc bad.c

default prog
EOF
printf '#include <stdio.h>\n#include "util.h"\n\nint main(void)\n{\n    printf("prog: %%d\\n", twice(21));\n    return 0;\n}\n' > "$WORK/main.c"
printf '#include "util.h"\n\nint twice(int x)\n{\n    return 2 * x;\n}\n' > "$WORK/util.c"
printf 'int twice(int x);\n' > "$WORK/util.h"
printf 'int f(void)\n{\n    return nothing;\n}\n' > "$WORK/bad.c"

put() {
    "$TFSTOOL" put "$DISK" "$1" "$2" > /dev/null || fail "cannot put $1 on the disk"
}

rm -f "$DISK"
"$TFSTOOL" mkfs "$DISK" 4096 > /dev/null && truncate -s 16M "$DISK" || fail "cannot make the disk"
TFSTOOL="$TFSTOOL" "$ROOT/tools/put-tcc.sh" "$DISK" "$TCC_DIR" "$LIBC_A" || fail "cannot put tcc on the disk"
put bin/ninja "$NINJA"
put bin/sh "$SH"
put bin/append "$APPEND"
"$TFSTOOL" mkdir "$DISK" proj > /dev/null || fail "cannot make proj on the disk"
for file in build.ninja main.c util.c util.h bad.c; do put "proj/$file" "$WORK/$file"; done
# In /bin and signed, as a real disk's programs are (K106,
# big-disks-hib-1): the shell checks each program it starts there
# against /bin/signed, rather than nothing on a disk with no key.
"$HERE/sign-disk.sh" "$DISK" || fail "cannot sign the disk"

# Each step is marked in the log by a line of its own, "== NAME ==".
step() { # step NAME COMMAND...
    out="$(keys "echo == $1 ==") ret ~"
    shift
    for command in "$@"; do out="$out $(keys "$command") ret ~~"; done
    echo "$out"
}
steps="$(keys 'cd proj') ret ~"
steps="$steps $(step version 'ninja --version')"
steps="$steps $(step first 'with programs ninja' './prog')"
steps="$steps $(step again 'with programs ninja')"
steps="$steps $(step source 'with files append util.c "int unused;"' 'with programs ninja')"
steps="$steps $(step header 'with files append util.h "int other(void);"' 'with programs ninja')"
steps="$steps $(step commands 'with files ninja -t commands prog')"
steps="$steps $(step dry 'with files append main.c "/* dry */"' 'with programs ninja -n' 'echo == dry-then ==' 'with programs ninja')"
steps="$steps $(step fails 'with programs ninja bad.o')"
steps="$steps $(step clean 'with files ninja -t clean')"
steps="$steps $(step refused 'with files ninja')"
steps="$steps $(step end 'with programs ninja' './prog')"
steps="$steps $(keys 'echo done') ret ~"

echo "Booting $ARCH to build a program with ninja and tcc, there (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$steps" SLOTS=3 QEMU_ARGS="-smp 2 -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 60
else
    DISK="$DISK" SMP=2 SLOTS=3 KEYS="$steps" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 60
fi

# The log without the serial line's \r, and each step's part of it.
tr -d '\r' < "$LOG" > "$WORK/log"
part() { # part NAME: the lines after "== NAME ==", up to the next mark
    awk -v start="== $1 ==" '$0 == start || index($0, "> " start) && substr($0, length($0) - length(start) + 1) == start { on = 1; next } /(^|> )== [a-z-]+ ==$/ { on = 0 } on' "$WORK/log"
}
has() { # has NAME PATTERN WHY
    part "$1" | grep -aEq "$2" || fail "$3"
}
count() { # count NAME PATTERN: how many lines match
    part "$1" | grep -aEc "$2"
}
# Which of main.o and util.o were compiled, and whether prog was linked:
# ninja's lines "[2/3] CC util.o" (its own count, then the description).
compiles() {
    printf '%s %s %s' "$(count "$1" '^\[[0-9]+/[0-9]+\] CC main\.o$')" "$(count "$1" '^\[[0-9]+/[0-9]+\] CC util\.o$')" "$(count "$1" '^\[[0-9]+/[0-9]+\] LINK prog$')"
}

grep -aq '^== end ==$' "$WORK/log" || fail "the steps did not all run"
has version '^1\.12\.1$' "ninja --version did not say 1.12.1"
[ "$(compiles first)" = "1 1 1" ] || fail "the first ninja did not compile both files and link them: $(compiles first)"
has first '^\[3/3\] LINK prog$' "ninja did not count three steps"
has first '^prog: 42$' "the program ninja built did not run"
has again '^ninja: no work to do\.$' "a second ninja did not say there was no work to do"
[ "$(compiles again)" = "0 0 0" ] || fail "a second ninja compiled something: $(compiles again)"
[ "$(compiles source)" = "0 1 1" ] || fail "after util.c changed, ninja did not compile util.c alone and link: $(compiles source)"
[ "$(compiles header)" = "1 1 1" ] || fail "after util.h changed, ninja did not compile both: $(compiles header)"
has commands '^tcc -c main\.c -o main\.o$' "ninja -t commands did not say main.o's command"
has commands '^tcc main\.o util\.o -o prog$' "ninja -t commands did not say the link"
[ "$(compiles dry)" = "1 0 1" ] || fail "ninja -n did not say it would compile main.c and link: $(compiles dry)"
part dry | grep -aq '\[init\] started tcc' && fail "ninja -n started tcc"
[ "$(compiles dry-then)" = "1 0 1" ] || fail "after ninja -n, ninja did not do what it had said: $(compiles dry-then)"
has fails '^FAILED: bad\.o $|^FAILED: bad\.o$' "ninja did not say bad.o failed"
has fails "^bad\.c:3: error: .nothing. undeclared" "tcc's error did not come through ninja"
has fails '^ninja: build stopped: subcommand failed\.$' "ninja did not stop when a command failed"
has fails 'exited with code 1' "ninja did not exit with code 1 when a command failed"
has clean '^Cleaning\.\.\. 3 files\.$' "ninja -t clean did not remove main.o, util.o and prog"
has refused '^ninja: fatal: posix_spawn' "ninja, not given the right to start programs, did not say it could not start sh"
part refused | grep -aq '\[init\] started tcc' && fail "ninja, not given the right to start programs, started tcc"
[ "$(compiles end)" = "1 1 1" ] || fail "after the clean, ninja did not build everything again: $(compiles end)"
has end '^prog: 42$' "prog, built again by ninja, did not run at the end"
grep -aE '"(ninja|tcc|sh)" killed' "$WORK/log" && fail "ninja, tcc or sh was killed"
grep -a 'has not answered for' "$WORK/log" && fail "a service stopped answering during the test"

# Ninja's own files, written on TheTaaJ: its log of what it built.
"$TFSTOOL" get "$DISK" proj/.ninja_log > "$WORK/ninja_log" || fail "ninja wrote no .ninja_log"
head -1 "$WORK/ninja_log" | grep -q '^# ninja log v[0-9]' || fail ".ninja_log is not ninja's log"

# The program and its objects, as the host's tcc makes them from the
# sources as they ended up on the disk.
mkdir -p "$WORK/host"
for file in main.c util.c util.h; do
    "$TFSTOOL" get "$DISK" "proj/$file" > "$WORK/host/$file" || fail "proj/$file cannot be read off the disk"
done
(cd "$WORK/host" && "$TCC_DIR/cross/taaj-tcc" -c main.c -o main.o && "$TCC_DIR/cross/taaj-tcc" -c util.c -o util.o \
    && "$TCC_DIR/cross/taaj-tcc" main.o util.o -o prog) || fail "the cross compiler on the host failed"
grep -q 'int unused;' "$WORK/host/util.c" && grep -q 'dry' "$WORK/host/main.c" || fail "the appended lines are not in the sources"
for file in main.o util.o prog; do
    "$TFSTOOL" get "$DISK" "proj/$file" > "$WORK/got-$file" || fail "proj/$file cannot be read off the disk"
    cmp -s "$WORK/host/$file" "$WORK/got-$file" || fail "proj/$file, built by ninja on TheTaaJ, is not what the host's tcc makes"
done

echo "ninja on TheTaaJ ($ARCH) built prog with tcc, then only what each change put out of date; -t commands, -n, a failure, -t clean, a refusal; main.o, util.o and prog byte for byte the host's tcc's"
