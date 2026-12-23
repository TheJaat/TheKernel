#!/bin/sh
# repro-test.sh - the same tree built twice, in two different places,
# gives the same bytes (TheTaaJ repro-1; J25 and J97: "builds itself
# again to the same bytes").
#
#   usage: repro-test.sh ROOT LOG [TARGETS...]
#
# ROOT is TheTaaJ's checkout. Its files - what git has, the working
# tree's changes and new files included, no build output - are copied
# twice, to LOG.work/one/TheTaaJ and LOG.work/two/a/longer/place, and
# make builds TARGETS (default: the PC's and AArch64's boot images and
# what goes into them) in each, from nothing. Then every file the first
# build made is compared with the second's, byte for byte; the test
# fails with the list of those that differ (or are only on one side).
#
# Both builds are told the same things a checkout would tell make: the
# commits and the commit's time (TAAJ_COMMIT, TAAJ_KERNEL_COMMIT,
# TAAJ_BUILD_DATE, SOURCE_DATE_EPOCH, from ROOT's git; the copies have
# none), and one key to sign the kernels with (KERNEL_KEY: made by the
# first build, in LOG.work). A self-build has to be given its key, as a
# real installation keeps its own: a new key per build would be a new
# loader (kernel-key.h) and new signatures.
#
# First, a check needing no build: the top Cargo.toml's workspace
# excludes every directory with a crate that is not a member (a crate
# left out fails to build on its own: "current package believes it's
# in a workspace when it's not").
#
# REPRO_KEEP=1 keeps the two trees after a pass (a failure keeps them).
set -u
ROOT=$(cd "$1" && pwd)
LOG=$2
shift 2
TARGETS=${*:-iso64 run-iso64 cprogs64 kernel-aarch64 aarch64-esp}
fail() {
    echo "FAIL: $1"
    exit 1
}
mkdir -p "$(dirname "$LOG")"
WORK=$(cd "$(dirname "$LOG")" && pwd)/$(basename "$LOG").work

# The workspace's members and excludes against every crate in the tree.
(cd "$ROOT" && { git ls-files '*Cargo.toml'; git -C kernel ls-files '*Cargo.toml' | sed 's|^|kernel/|'; } | python3 -I -c '
import sys, tomllib
ws = tomllib.load(open("Cargo.toml", "rb"))["workspace"]
members, exclude = ws["members"], ws["exclude"]
bad = []
for manifest in sys.stdin.read().split():
    place = manifest.rsplit("/", 1)[0] if "/" in manifest else "."
    if place == ".":
        continue
    if place in members:
        continue
    if any(place == e or place.startswith(e + "/") for e in exclude):
        continue
    bad.append(place)
for place in bad:
    print("  " + place)
sys.exit(1 if bad else 0)
') > "$LOG.workspace" 2>&1 || fail "the top Cargo.toml neither has these as members nor excludes them: $(tr -s " \n" " " < "$LOG.workspace")"

# What a checkout tells make, from ROOT's git.
: "${TAAJ_COMMIT:=$(git -C "$ROOT" rev-parse --short HEAD)}"
: "${TAAJ_KERNEL_COMMIT:=$(git -C "$ROOT/kernel" rev-parse --short HEAD)}"
: "${TAAJ_BUILD_DATE:=$(TZ=UTC0 git -C "$ROOT" log -1 --format=%cd --date=format-local:%Y-%m-%d)}"
: "${SOURCE_DATE_EPOCH:=$(git -C "$ROOT" log -1 --format=%ct)}"
[ -n "$TAAJ_COMMIT" ] && [ -n "$SOURCE_DATE_EPOCH" ] || fail "ROOT is not a git checkout"

rm -rf "$WORK"
ONE=$WORK/one/TheTaaJ
TWO=$WORK/two/a/longer/place
mkdir -p "$ONE" "$TWO" || fail "cannot make $WORK"
# The tree's files: each repository's (the superproject, TheKernel,
# TheBootloader), tracked or new but not ignored, as they are in the
# working tree; a submodule's own entry and deleted files are skipped.
python3 -I -c '
import os, shutil, subprocess, sys
root, dests = sys.argv[1], sys.argv[2:]
count = 0
for repo in (".", "kernel", "bootloader"):
    base = os.path.join(root, repo)
    out = subprocess.run(["git", "-C", base, "ls-files", "-z", "--cached", "--others", "--exclude-standard"],
                         check=True, capture_output=True).stdout
    for name in sorted(set(out.decode().split("\0")) - {""}):
        path = os.path.normpath(os.path.join(repo, name))
        source = os.path.join(root, path)
        if os.path.isdir(source) and not os.path.islink(source):
            continue  # a submodule
        if not os.path.lexists(source):
            continue  # deleted in the working tree
        for dest in dests:
            target = os.path.join(dest, path)
            os.makedirs(os.path.dirname(target), exist_ok=True)
            shutil.copy2(source, target, follow_symlinks=False)
        count += 1
print(count)
' "$ROOT" "$ONE" "$TWO" > "$WORK/copied" 2> "$WORK/copy.err" || fail "cannot copy the tree: $(tail -2 "$WORK/copy.err")"

# The host's LLVM 23 (make's HOST_LLVM, host-tools/ - not a tracked file,
# so not in the copies): the kernels are stripped with its llvm-objcopy
# since image-strip-1, and the copies found none (m4-all-1's night test).
HOST_LLVM=${HOST_LLVM:-$ROOT/host-tools/llvm-23.1.5}
[ -x "$HOST_LLVM/bin/llvm-objcopy" ] || fail "no LLVM 23.1.5 in $HOST_LLVM (make host-llvm)"

# The two builds, one after the other. GIT_CEILING_DIRECTORIES: a copy
# inside ROOT (build/) must not find ROOT's repository - the stamps
# come from the command line, as above.
for tree in "$ONE" "$TWO"; do
    [ "$tree" = "$ONE" ] && name=one || name=two
    unset CARGO_TARGET_DIR
    (cd "$tree" && GIT_CEILING_DIRECTORIES=$WORK make --no-print-directory $TARGETS \
        KERNEL_KEY="$WORK/kernel.key" HOST_LLVM="$HOST_LLVM" TAAJ_COMMIT="$TAAJ_COMMIT" TAAJ_KERNEL_COMMIT="$TAAJ_KERNEL_COMMIT" \
        TAAJ_BUILD_DATE="$TAAJ_BUILD_DATE" SOURCE_DATE_EPOCH="$SOURCE_DATE_EPOCH") > "$LOG.$name" 2>&1 \
        || fail "the build in $tree failed (log: $LOG.$name): $(tail -2 "$LOG.$name")"
done

# Every file of the first build against the second's: what make writes
# (build/, the bootloader's build/) and what cargo puts out (each
# target's release directory, its own files only - deps/, build/ and
# .fingerprint/ are cargo's records, with the place in them). Not
# compared: make's dependency files (.d), which name the place by
# design, and NASM's listings (the bootloader's .lst), which show the
# clock's macros (__?TIME?__ ...: NASM always defines them and has no
# SOURCE_DATE_EPOCH; nasm-test.sh says the same) - a listing is a
# reader's aid, and the code it lists (stage1.bin, mbr.bin) is compared.
# Nor crypto-c's record of what it ran (build/crypto-c/*/crypto-c.sh and
# .log, buildrs-1): the commands, with the place in them as a .d file
# has; the objects they make are compared.
python3 -I -c '
import filecmp, os, sys
one, two = sys.argv[1], sys.argv[2]
def outputs(tree):
    found = set()
    for top in ("build", "bootloader/build"):
        for d, _, files in os.walk(os.path.join(tree, top)):
            for f in files:
                if not f.endswith((".d", ".lst")) and f not in ("crypto-c.sh", "crypto-c.log"):
                    found.add(os.path.relpath(os.path.join(d, f), tree))
    for crate in ("user", "libc", "kernel/kernel64"):
        target = os.path.join(tree, crate, "target")
        if not os.path.isdir(target):
            continue
        for triple in sorted(os.listdir(target)):
            release = os.path.join(target, triple, "release")
            if not os.path.isdir(release):
                continue
            for f in os.listdir(release):
                p = os.path.join(release, f)
                if os.path.isfile(p) and not f.endswith(".d"):
                    found.add(os.path.relpath(p, tree))
    return found
a, b = outputs(one), outputs(two)
differ = sorted(f for f in a & b if not filecmp.cmp(os.path.join(one, f), os.path.join(two, f), shallow=False))
only = sorted(a ^ b)
for f in differ:
    print("  differs: " + f)
for f in only:
    print("  only in " + ("the first: " if f in a else "the second: ") + f)
print(len(a & b) - len(differ), file=sys.stderr)
sys.exit(1 if differ or only else 0)
' "$ONE" "$TWO" > "$LOG.compare" 2> "$LOG.same" || {
    echo "FAIL: two builds of the same tree, in two places, differ ($(grep -c . "$LOG.compare") files; the trees are kept in $WORK):"
    cat "$LOG.compare"
    exit 1
}
same=$(tail -1 "$LOG.same")
iso=$(sha256sum "$ONE/build/image64.iso" 2>/dev/null | cut -c1-16)
echo "repro: $(cat "$WORK/copied") files copied to two places; built twice ($TARGETS): $same files the same, byte for byte${iso:+ (image64.iso $iso...)}"
[ "${REPRO_KEEP:-0}" = 1 ] || rm -rf "$WORK"
exit 0
