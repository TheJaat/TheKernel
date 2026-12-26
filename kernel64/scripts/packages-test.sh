#!/bin/sh
# packages-test.sh - packagefs (TheTaaJ J99): packages shown at /system,
# never unpacked, on both CPUs, each on a disk of its own.
#
# The host makes the packages with pkgtool and a key of the test's own.
# The disk starts with two in its list: `base`, good, and `broken`, a
# byte changed after it was signed - the boot must use the first and
# say why not the second. Then, typed at the shell:
#
#   pkgcheck base         /system has base's files, and nothing changes
#   pkg add /needy.pkg    refused: it needs a package not in use
#   pkg add /forged.pkg   refused: signed by a key not trusted
#   pkg add /downgraded.pkg  refused: signed with the Ed25519 half alone
#                         of the test's hybrid key (pkgsig-pq-1), though
#                         that half is trusted as a key of its own too
#   pkg add /hello1.pkg   hello 1.0.0 in use      -> pkgcheck one
#   pkg add /hello2.pkg   2.0.0 in its place      -> pkgcheck two
#   pkg remove hello      gone again              -> pkgcheck gone
#   pkg add /classic.pkg  in use: Ed25519 alone, by a key trusted as such,
#                         under the default policy
#   echo hybrid > /packages/policy
#   pkg add /classic2.pkg refused: only hybrid signatures now
#   pkg list              what is in use
#
# A package's own programs, started by name from /system/bin (J99's
# last part, j99-system-1). Each is a copy of /bin's cat under a name
# of its own, so what it prints shows what it was given:
#
#   pkg add /pcat.pkg     pcat 1.0.0: bin/pcat, manifest "uses files from
#                         files.look, uses packages", and share/pcat/says
#   pcat /system/share/pcat/says   run from /system/bin, its bytes checked
#                         against its package's signed hash: it reads its
#                         own file, so it was given its manifest's names
#   pca<Tab> /system/share/pcat/says   Tab completes a /system/bin name
#   type pcat             "pcat is /system/bin/pcat"
#   pkg add /pshadow.pkg  pshadow 1.0.0: bin/pkg (cat under /bin's pkg's
#                         name) and bin/pbad, whose manifest asks for mnt
#   pkg list              /bin's pkg still: a package cannot take a name
#                         the system has (it lists pshadow, which a cat
#                         could not)
#   type pkg              "pkg is /bin/pkg"
#   pbad /system/share/pcat/says   started with no names, and said why: a
#                         package's program is never given mnt - so it
#                         cannot read the file
#
# And from C (j99-system-2): /bin/sh is libc's sh (libc/programs/sh.c),
# signed, so given its manifest's names (init, files, files.look, tmp,
# packages ...). What it starts by name, libc's posix_spawnp path finds
# and grants - the root, /bin, then /system/bin, as the shell:
#
#   sh -c 'echo c-found; command -v pcat; command -v pkg'
#                         "/system/bin/pcat", then "/bin/pkg": libc's
#                         order is the shell's
#   sh -c 'pcat /system/share/pcat/fromc'   started by C, from
#                         /system/bin, its bytes checked: given its
#                         package's names that sh has, it reads its file
#   sh -c 'pcat /system/share/pcat/tmpnote > /tmp/note; read line < /tmp/note; echo sh: $line'
#                         a file in /tmp (sh has tmp), read back by sh:
#                         "sh: pcat read /tmp" (there is no cat in /bin
#                         here: the shell's own `cat` is not a program)
#   sh -c 'pcat /tmp/note'   pcat cannot read it: its package does not
#                         give it tmp, and sh's mounts are not handed to
#                         a package's program - "no such file", and never
#                         a line "pcat read /tmp"
#   sh -c 'psh -c "read line < /tmp/note; echo psh: \$line"'
#                         psh is libc's sh again, in pcat's package (its
#                         names): a C program reads the mounts it is
#                         handed, where cat does not - so this is the
#                         step that sees whether sh's /tmp was handed
#                         down. It must not read the note.
#   sh -c 'pbad /system/share/pcat/fromc'   libc says it is not signed
#                         and starts it with no names: it reads nothing
#
# The test's key is hybrid (pkgtool's keys are, since pkgsig-pq-1): every
# package but the classic ones is signed with Ed25519 and ML-DSA-65.
#
#   usage: packages-test.sh ISO A64_IMAGE DISK LOG PKG PKGCHECK A64_PKG A64_PKGCHECK CAT A64_CAT SH A64_SH

set -u
ISO=$1
A64_IMAGE=$2
DISK=$3
LOG=$4
CAT=$9
A64_CAT=${10}
SH=${11}
A64_SH=${12}
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
PKGTOOL=${PKGTOOL:-$ROOT/tools/pkgtool/target/release/pkgtool}

fail() {
    echo "FAIL: $1"
    exit 1
}
keys() { python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"; }

# The packages, made once for both disks.
WORK=$LOG.work
rm -rf "$WORK" && mkdir -p "$WORK" || fail "cannot make $WORK"
(
    cd "$WORK" || exit 1
    "$PKGTOOL" key trusted > /dev/null && "$PKGTOOL" key other > /dev/null || exit 1
    [ "$(stat -c %s trusted.pub)" = 1984 ] || { echo "the test's key is not hybrid"; exit 1; }
    "$PKGTOOL" key old --classic > /dev/null || exit 1
    # The hybrid key's Ed25519 half, as a key of its own: its seed is the
    # first 32 bytes of the hybrid seed, its public key the first 32 of
    # the hybrid public key.
    head -c 32 trusted.seed > half.seed && head -c 32 trusted.pub > half.pub || exit 1
    printf 'the base package\n' > note
    printf 'hello, version one\n' > greeting1
    printf 'only in version one\n' > only-one
    printf 'hello, version two\n' > greeting2
    "$PKGTOOL" pack base.pkg --key trusted.seed --name base --version 1.0.0 --summary "the base package" \
        --dir share --dir share/base --file share/base/note=note || exit 1
    "$PKGTOOL" pack broken.pkg --key trusted.seed --name broken --version 1.0.0 --file share/broken/note=note || exit 1
    "$PKGTOOL" pack hello1.pkg --key trusted.seed --name hello --version 1.0.0 --needs base:1.0.0 \
        --file share/hello/greeting=greeting1 --file share/hello/only-one=only-one --link share/hello/hi=greeting || exit 1
    "$PKGTOOL" pack hello2.pkg --key trusted.seed --name hello --version 2.0.0 --needs base:1.0.0 \
        --file share/hello/greeting=greeting2 --link share/hello/hi=greeting || exit 1
    "$PKGTOOL" pack needy.pkg --key trusted.seed --name needy --version 1.0.0 --needs absent --file share/needy=note || exit 1
    "$PKGTOOL" pack forged.pkg --key other.seed --name hello --version 3.0.0 --file share/hello/greeting=greeting2 || exit 1
    "$PKGTOOL" pack downgraded.pkg --key half.seed --name down --version 1.0.0 --file share/down=note || exit 1
    "$PKGTOOL" pack classic.pkg --key old.seed --name classic --version 1.0.0 --file share/classic=note || exit 1
    "$PKGTOOL" pack classic2.pkg --key old.seed --name classic2 --version 1.0.0 --file share/classic2=note || exit 1
    # A byte of broken's file changed after it was signed: in its last
    # file's bytes, so that what it says it is can still be read.
    size=$(stat -c %s broken.pkg)
    printf 'X' | dd of=broken.pkg bs=1 seek=$((size - 3411 - 2)) conv=notrunc 2> /dev/null || exit 1
    printf 'base 1.0.0\nbroken 1.0.0\n' > active
    # A package's programs (J99): cat, for each CPU, under other names.
    printf 'pcat read its own file\n' > says
    printf 'pcat, started by C, read its own file\n' > fromc
    printf 'pcat read /tmp\n' > tmpnote
    printf 'uses files from files.look\nuses packages\n' > pcat.manifest
    printf 'uses files from files.look\nuses packages\nuses mnt\n' > pbad.manifest
    for arch in x86_64 aarch64; do
        if [ $arch = x86_64 ]; then cat=$CAT sh=$SH; else cat=$A64_CAT sh=$A64_SH; fi
        "$PKGTOOL" pack pcat-$arch.pkg --key trusted.seed --name pcat --version 1.0.0 --manifest pcat.manifest \
            --dir bin --file bin/pcat="$cat" --file share/pcat/says=says --file share/pcat/fromc=fromc \
            --file share/pcat/tmpnote=tmpnote --file bin/psh="$sh" || exit 1
        # One package, one manifest: pbad's names are the package's, so
        # bin/pkg (a cat by /bin's pkg's name) and bin/pbad share them.
        "$PKGTOOL" pack pshadow-$arch.pkg --key trusted.seed --name pshadow --version 1.0.0 --summary "a cat by the name pkg" --manifest pbad.manifest \
            --dir bin --file bin/pkg="$cat" --file bin/pbad="$cat" || exit 1
    done
) > "$WORK/make.log" 2>&1 || fail "cannot make the packages (see $WORK/make.log)"

disk() { # disk FILE PKG PKGCHECK ARCH SH
    rm -f "$1"
    "$TFSTOOL" mkfs "$1" 2048 > /dev/null && truncate -s 8M "$1" || fail "cannot make $1"
    for dir in bin packages packages/trusted; do
        "$TFSTOOL" mkdir "$1" "$dir" > /dev/null || fail "cannot make $dir on $1"
    done
    for pair in "bin/pkg=$2" "bin/pkgcheck=$3" "packages/trusted/test.pub=$WORK/trusted.pub" \
        "packages/trusted/half.pub=$WORK/half.pub" "packages/trusted/old.pub=$WORK/old.pub" \
        "downgraded.pkg=$WORK/downgraded.pkg" "classic.pkg=$WORK/classic.pkg" "classic2.pkg=$WORK/classic2.pkg" \
        "packages/active=$WORK/active" "packages/base-1.0.0.pkg=$WORK/base.pkg" "packages/broken-1.0.0.pkg=$WORK/broken.pkg" \
        "hello1.pkg=$WORK/hello1.pkg" "hello2.pkg=$WORK/hello2.pkg" "needy.pkg=$WORK/needy.pkg" "forged.pkg=$WORK/forged.pkg" \
        "pcat.pkg=$WORK/pcat-$4.pkg" "pshadow.pkg=$WORK/pshadow-$4.pkg" "bin/sh=$5"; do
        "$TFSTOOL" put "$1" "${pair%%=*}" "${pair#*=}" > /dev/null || fail "cannot put ${pair%%=*} on $1"
    done
    # Its programs signed by the key it trusts (K106, k106-2): the shell
    # grants a /bin program its manifest only if /bin/signed lists it.
    "$PKGTOOL" sign-bin "$1.signed" --key "$WORK/trusted.seed" "$2" "$3" "$5" > /dev/null || fail "cannot sign the programs for $1"
    "$TFSTOOL" put "$1" bin/signed "$1.signed" > /dev/null || fail "cannot put bin/signed on $1"
    rm -f "$1.signed"
}

line() { echo "$(keys "$1") ret ~"; }
long() { echo "$(keys "$1") ret ~~"; }
KEYS="see~~:in,use,at,/system $(long 'pkgcheck base') $(line 'pkg add /needy.pkg') $(line 'pkg add /forged.pkg') $(line 'pkg add /downgraded.pkg')"
KEYS="$KEYS $(line 'pkg add /hello1.pkg') $(long 'pkgcheck one') $(line 'pkg add /hello2.pkg') $(long 'pkgcheck two')"
KEYS="$KEYS $(line 'pkg remove hello') $(long 'pkgcheck gone') $(line 'pkg add /classic.pkg') $(line 'echo hybrid > /packages/policy')"
KEYS="$KEYS $(line 'pkg add /classic2.pkg') $(line 'pkg list')"
# A package's programs (J99, j99-system-1).
# pkg is done when the list is written; the service shows the new set a
# little later (it watches /packages), and says so: waited for.
SHOWN="next~~:in,use,at,/system"
KEYS="$KEYS $(line 'pkg add /pcat.pkg') $SHOWN $(line 'pcat /system/share/pcat/says') $(keys 'pca') tab $(line ' /system/share/pcat/says')"
KEYS="$KEYS $(line 'type pcat') $(line 'pkg add /pshadow.pkg') $SHOWN $(line 'pkg list') $(line 'type pkg') $(line 'pbad /system/share/pcat/says')"
# From C (j99-system-2): libc's sh starts them by name.
KEYS="$KEYS $(line "sh -c 'echo c-found; command -v pcat; command -v pkg'") $(line "sh -c 'pcat /system/share/pcat/fromc'")"
KEYS="$KEYS $(line "sh -c 'pcat /system/share/pcat/tmpnote > /tmp/note; read line < /tmp/note; echo sh: \$line'") $(line "sh -c 'pcat /tmp/note'")"
KEYS="$KEYS $(line "sh -c 'psh -c \"read line < /tmp/note; echo psh: \\\$line\"'")"
KEYS="$KEYS $(line "sh -c 'pbad /system/share/pcat/fromc'")"
KEYS="$KEYS $(line 'echo == end ==')"

echo "Booting x86_64 and AArch64 to check packagefs (logs: $LOG.*)..."
disk "$DISK.x86_64" "$5" "$6" x86_64 "$SH"
disk "$DISK.aarch64" "$7" "$8" aarch64 "$A64_SH"
DISK="$DISK.x86_64" KEYS="$KEYS" "$HERE/qemu-boot.sh" "$ISO" "$LOG.x86_64" 180 > /dev/null 2>&1
KEYS="$KEYS" QEMU_ARGS="-drive file=$DISK.aarch64,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
    "$HERE/aarch64-boot.sh" "$A64_IMAGE" "$LOG.aarch64" 480 > /dev/null 2>&1

# What the commands typed say, in this order; and what the service
# says, in any order among them - it reads a new list while the next
# command may already be printing.
IN_ORDER='pkgcheck: 8 checks passed
pkg: needy needs absent, which is not in use
pkg: /forged.pkg: signed by a key not trusted
pkg: /downgraded.pkg: signed with Ed25519 alone by a key trusted only as hybrid
pkg: hello 1.0.0 in use
pkgcheck: 11 checks passed
pkg: hello 2.0.0 in use, in place of 1.0.0
pkgcheck: 8 checks passed
pkg: hello 2.0.0 no longer in use
pkgcheck: 9 checks passed
pkg: classic 1.0.0 in use
pkg: /classic2.pkg: signed with Ed25519 alone, and hybrid signatures are required
base 1.0.0  the base package
classic 1.0.0
pkg: pcat 1.0.0 in use
pcat read its own file
pcat read its own file
pcat is /system/bin/pcat
pkg: pshadow 1.0.0 in use
pshadow 1.0.0  a cat by the name pkg
pkg is /bin/pkg
pbad: not signed (the manifest of its package asks for "mnt", which no program from a package is given): started with no names
c-found
/system/bin/pcat
/bin/pkg
pcat, started by C, read its own file
sh: pcat read /tmp
cat: /tmp/note: no such file or directory
pbad: not signed (the manifest of its package asks for "mnt", which no program from a package is given): started with no names
== end =='
ANYWHERE='[packages] broken 1.0.0: not used: its signature does not check
[packages] in use at /system: base 1.0.0, hello 1.0.0
[packages] in use at /system: base 1.0.0, hello 2.0.0
[packages] in use at /system: base 1.0.0, classic 1.0.0'
for arch in x86_64 aarch64; do
    log=$LOG.$arch
    grep -aq "== end ==" "$log" || fail "$arch: the test did not finish (log: $log)"
    grep -aq "pkgcheck: FAILED" "$log" && fail "$arch: $(grep -a 'pkgcheck: FAILED' "$log" | head -1)"
    # The first set in use, before anything was typed.
    first=$(grep -a "\[packages\] in use at /system" "$log" | head -1 | tr -d '\r')
    [ "$first" = "[packages] in use at /system: base 1.0.0" ] || fail "$arch: the boot's set was \"$first\" (log: $log)"
    # A package not used is said once, not at every reading of the list
    # (four more: each pkg add and remove).
    said=$(grep -ac "broken 1.0.0: not used" "$log")
    [ "$said" = 1 ] || fail "$arch: broken's refusal was said $said times, not once (log: $log)"
    echo "$ANYWHERE" | while IFS= read -r want; do
        grep -aqF -- "$want" "$log" || { echo "FAIL: $arch: never saw \"$want\" (log: $log)"; exit 1; }
    done || exit 1
    # Each after the one before it.
    at=0
    echo "$IN_ORDER" | while IFS= read -r want; do
        found=$(grep -anF -- "$want" "$log" | awk -F: -v after="$at" '$1 > after { print $1; exit }')
        [ -n "$found" ] || { echo "FAIL: $arch: never saw \"$want\" after line $at (log: $log)"; exit 1; }
        at=$found
    done || exit 1
    # A package's program: started from /system/bin, signed by its
    # package, both times (typed, and completed by Tab); pkg never.
    [ "$(grep -ac '\[shell\] pcat: /system/bin/pcat, signed by its package' "$log")" -ge 2 ] ||
        fail "$arch: pcat was not started twice from /system/bin, signed by its package (log: $log)"
    grep -aq '\[shell\] pkg: /system/bin/pkg' "$log" && fail "$arch: a package's bin/pkg was started in place of /bin's (log: $log)"
    grep -aq '\[shell\] pbad: /system/bin/pbad, signed' "$log" && fail "$arch: pbad was given its manifest's names, mnt among them (log: $log)"
    # From C (j99-system-2): pcat read its own file once (pbad, with no
    # names, could not); and /tmp's note only by sh - never by a
    # package's program sh started, which was not given tmp.
    [ "$(grep -ac '^pcat, started by C, read its own file' "$log")" = 1 ] ||
        fail "$arch: \"pcat, started by C, read its own file\" was not said exactly once (log: $log)"
    grep -aq '\[registry\] sh gave psh: files=files.look packages swap' "$log" ||
        fail "$arch: sh did not give psh its package's names (log: $log)"
    grep -aq '^psh: pcat read /tmp' "$log" && fail "$arch: a C program from a package, started by sh, read /tmp/note: sh's mounts were handed down (log: $log)"
    grep -aq '^pcat read /tmp' "$log" && fail "$arch: a package's program started by sh read /tmp/note: it was given /tmp (log: $log)"
    echo "packagefs ($arch): checked at boot, added, replaced, removed, refused twice; hybrid signatures, a downgrade refused, Ed25519 alone under each policy"
done
for arch in x86_64 aarch64; do
    listing=$("$TFSTOOL" ls "$DISK.$arch" packages 2>&1)
    echo "$listing" | grep -q "hello-" && fail "$arch: a hello package is still in /packages: $listing"
    echo "$listing" | grep -q "base-1.0.0.pkg" || fail "$arch: base's package is gone from /packages: $listing"
    "$TFSTOOL" ls "$DISK.$arch" share > /dev/null 2>&1 && fail "$arch: something was unpacked into /share"
done
echo "packagefs: the disks hold the packages whole, and nothing unpacked"
