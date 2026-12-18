#!/bin/sh
# tools-test.sh - the everyday tools on TheTaaJ (TheTaaJ J47, J91):
# head, tail, sort, grep, find, diff, sed, awk, xargs, tar and patch,
# from the C library's programs, and cp -r, rm -r and mv with several names, on
# both CPUs.
#
#   usage: tools-test.sh ISO A64_IMAGE DISK A64_DISK LOG HOST_TOOLS
#
# DISK and A64_DISK are each CPU's test disk (the programs in /bin).
# The C tools' output is the same as theirs built for the host
# (HOST_TOOLS, `make tools-check`'s) gives for the same command on the
# same files - which tools-check holds to GNU's - line by line, in order.

set -u
ISO=$1
A64_IMAGE=$2
DISK=$3
A64_DISK=$4
LOG=$5
HOST=$(cd "$6" && pwd)
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}

fail() {
    echo "FAIL: $1"
    exit 1
}
keys() { python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"; }

# The files the commands work on: in /t on each disk, and here for the
# host's tools.
FILES=$(mktemp -d)
trap 'rm -rf "$FILES"' EXIT
mkdir -p "$FILES/t/sub"
printf 'pear 3\napple 10\nfig -2\napple 2\nbanana 0\n' > "$FILES/t/fruit"
printf 'one\ntwo\nthree\nfour\n' > "$FILES/t/a.c"
printf 'one\n2\nthree\nfour\nfive\n' > "$FILES/t/b.c"
printf 'deep\n' > "$FILES/t/sub/c.h"
printf 't/a.c\nt/b.c\n' > "$FILES/t/names"
# What makes b.c of a.c, for patch (J50); without the dates.
(cd "$FILES" && diff -u t/a.c t/b.c | sed 's/^\(---\|+++\) \([^\t]*\)\t.*/\1 \2/' > t/ab.diff)
for disk in "$DISK" "$A64_DISK"; do
    "$TFSTOOL" mkdir "$disk" t > /dev/null && "$TFSTOOL" mkdir "$disk" t/sub > /dev/null || fail "cannot make /t on $disk"
    for f in fruit a.c b.c names ab.diff sub/c.h; do
        "$TFSTOOL" put "$disk" "t/$f" "$FILES/t/$f" > /dev/null || fail "cannot put t/$f on $disk"
    done
done

# The C tools' commands: what each prints, from the host's build.
COMMANDS="sort -n -k 2 t/fruit
sort -u t/fruit
head -n 2 t/fruit
tail -n 2 t/fruit
grep -c apple t/fruit
grep -n -E 'ap+le|fig' t/fruit
find t -name '*.c'
find t -type d
diff t/a.c t/b.c"
# J91's: each with what it needs of the files - to change them (files),
# or to start programs too (programs) - and two programs in a pipeline
# (only its first can be given more by `with`). Then the shell's
# environment for the programs it starts (TheTaaJ shell-env-1): a
# `NAME=value` before the program, an exported variable, and a pipeline
# whose programs each get their own and not the other's (the "|" shows
# where an empty value is).
COMMANDS2="with readonly sed -n 2,3p t/fruit
with readonly sed -e s/apple/APPLE/g -e /fig/d t/fruit
with readonly awk '\$2 > 2 { print \$1, \$2 * 2 }' t/fruit
with readonly awk '{ n[\$1]++ } END { print n[\"apple\"], NR }' t/fruit
with readonly sort t/fruit | awk '{ print NR \": \" \$1 }'
with programs xargs -a t/names head -n 1
with files tar -cf t.tar t
with readonly tar -tf t.tar t/sub
with readonly tar -tf t.tar
with files patch -i t/ab.diff -o t/a.out t/a.c
with readonly head -n 5 t/a.out
with files patch -R -i t/ab.diff t/a.out
with readonly head -n 5 t/a.out
GREETING=hello awk 'BEGIN { print ENVIRON[\"GREETING\"] }'
export TAAJ_EXPORTED=kept; awk 'BEGIN { print ENVIRON[\"TAAJ_EXPORTED\"] }'
LEFT=one awk 'BEGIN { print ENVIRON[\"LEFT\"], ENVIRON[\"RIGHT\"] \"|\" }' | RIGHT=two awk '{ print \$0, ENVIRON[\"RIGHT\"], ENVIRON[\"LEFT\"] \"|\" }'"
EXPECTED=$FILES/expected
: > "$EXPECTED"
(cd "$FILES" && echo "$COMMANDS" | while IFS= read -r command; do
    # shellcheck disable=SC2086 # the command is words, as the shell has them
    # find walks a directory in the order it is read: the host's is its
    # file system's, TheTaaJ's name order. Sorted, they are the same.
    case $command in
    find*) eval "PATH=$HOST:\$PATH $command" 2>&1 | LC_ALL=C sort >> "$EXPECTED" ;;
    *) eval "PATH=$HOST:\$PATH $command" >> "$EXPECTED" 2>&1 ;;
    esac
done
# The host's: the same, but for the shell's words. Its tar lists what it
# made of the same files.
echo "$COMMANDS2" | sed 's/with [a-z]* //g' | while IFS= read -r command; do
    eval "PATH=$HOST:\$PATH $command" >> "$EXPECTED" 2>&1
done)

# The C programs are given the files only when the shell is told to:
# `with readonly`, as they only read. cp, mv and rm are the shell's own
# file programs, given them as they are.
KEYS=""
while IFS= read -r command; do
    KEYS="$KEYS $(keys "$command") ret ~"
done <<EOF
$(echo "$COMMANDS" | sed 's/^/with readonly /')
$COMMANDS2
mkdir tout
with files tar -xf t.tar -C tout
with readonly find tout -type f
cp -r t tcopy
with readonly find tcopy -type f
mv tcopy/a.c tcopy/b.c tcopy/sub
with readonly find tcopy/sub
rm -r tcopy
rm -f nothing-here
with readonly find tcopy
echo == end ==
EOF

check() { # check LOG: the expected lines, in order; and cp, mv, rm
    python3 -I - "$1" "$EXPECTED" <<'PYEOF' || fail "$(basename "$1"): $(cat "$1.why" 2>/dev/null)"
import sys
log = open(sys.argv[1], errors='replace').read().splitlines()
expected = [line for line in open(sys.argv[2]).read().splitlines()]
at = 0
for line in expected:
    while at < len(log) and log[at].rstrip() != line:
        at += 1
    if at == len(log):
        open(sys.argv[1] + '.why', 'w').write(f"no line {line!r} where it should come")
        sys.exit(1)
    at += 1
for want in ['tout/t/sub/c.h', 'tout/t/fruit', 'tcopy/a.c: 19 bytes', 'tcopy/sub/c.h: 5 bytes', 'tcopy/sub/a.c', 'tcopy/sub/b.c', 'tcopy/sub/c.h',
             'find: tcopy: no such file or directory', '== end ==']:
    if not any(want in line for line in log):
        open(sys.argv[1] + '.why', 'w').write(f"no {want!r}")
        sys.exit(1)
PYEOF
}

echo "Booting x86_64 and AArch64 to use the everyday tools (logs: $LOG.*)..."
DISK="$DISK" KEYS="$KEYS" "$HERE/qemu-boot.sh" "$ISO" "$LOG.x86_64" 120 > /dev/null 2>&1
KEYS="$KEYS" QEMU_ARGS="-drive file=$A64_DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
    "$HERE/aarch64-boot.sh" "$A64_IMAGE" "$LOG.aarch64" 300 > /dev/null 2>&1
for arch in x86_64 aarch64; do
    check "$LOG.$arch"
    echo "the everyday tools ($arch): $(($(echo "$COMMANDS" | wc -l) + $(echo "$COMMANDS2" | wc -l))) commands as the host's build says, tar -x, and cp -r, mv, rm -r"
done
