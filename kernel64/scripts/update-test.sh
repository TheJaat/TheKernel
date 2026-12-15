#!/bin/sh
# update-test.sh - system updates (TheTaaJ J102): `pkg update` switches
# the whole set at once and keeps the old one, `pkg rollback` puts it
# back, `pkg confirm` lets it go - across reboots, on both CPUs, each on
# a disk of its own.
#
# The disk starts with base 1.0.0 and hello 1.0.0 in use, and a
# repository in /repo (made by pkgtool repo on the host): base 1.1.0
# and hello 2.0.0, which needs it. Three boots of the same disk:
#
#   boot 1  base 1.0.0, hello 1.0.0 in use
#           pkg update /repo     both newer ones in use; the old set kept
#           pkg list
#   boot 2  base 1.1.0, hello 2.0.0 in use: the update outlived a reboot
#           pkg rollback         the old set back
#           pkg list
#   boot 3  base 1.0.0, hello 1.0.0 in use again
#           pkg rollback         refused: nothing kept now
#           pkg update /repo     the newer set again
#           pkg confirm          the old set let go, its packages removed
#           pkg list
#
# Between the boots, and after, the host reads the disk: which lists
# there are, and which packages are kept.
#
# update-2: each update that keeps a set takes a TaajFS snapshot first
# (pkg-update-SEQUENCE-SECONDS) and writes /packages/update.record; pkg
# list shows it; pkg rollback leaves the snapshot and says so, pkg
# confirm deletes it; both remove the record.
#
#   usage: update-test.sh ISO A64_IMAGE DISK LOG PKG A64_PKG

set -u
ISO=$1
A64_IMAGE=$2
DISK=$3
LOG=$4
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
PKGTOOL=${PKGTOOL:-$ROOT/tools/pkgtool/target/release/pkgtool}

fail() {
    echo "FAIL: $1"
    exit 1
}
keys() { python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"; }

WORK=$LOG.work
rm -rf "$WORK" && mkdir -p "$WORK/repo" || fail "cannot make $WORK"
(
    cd "$WORK" || exit 1
    "$PKGTOOL" key trusted > /dev/null || exit 1
    printf 'the base package, one\n' > base1
    printf 'the base package, one point one\n' > base11
    printf 'hello, version one\n' > hello1
    printf 'hello, version two\n' > hello2
    pack() { "$PKGTOOL" pack "$@" > /dev/null || exit 1; }
    pack base-1.0.0.pkg --key trusted.seed --name base --version 1.0.0 --file share/base/note=base1
    pack hello-1.0.0.pkg --key trusted.seed --name hello --version 1.0.0 --needs base:1.0.0 --file share/hello/greeting=hello1
    pack repo/base-1.1.0.pkg --key trusted.seed --name base --version 1.1.0 --file share/base/note=base11
    pack repo/hello-2.0.0.pkg --key trusted.seed --name hello --version 2.0.0 --needs base:1.1.0 --file share/hello/greeting=hello2
    "$PKGTOOL" repo repo --key trusted.seed --name test --sequence 1 || exit 1
    printf 'base 1.0.0\nhello 1.0.0\n' > active
) > "$WORK/make.log" 2>&1 || fail "cannot make the packages (see $WORK/make.log)"

disk() { # disk FILE PKG
    rm -f "$1"
    "$TFSTOOL" mkfs "$1" 2048 > /dev/null && truncate -s 8M "$1" || fail "cannot make $1"
    for dir in bin packages packages/trusted repo; do
        "$TFSTOOL" mkdir "$1" "$dir" > /dev/null || fail "cannot make $dir on $1"
    done
    for pair in "bin/pkg=$2" "packages/trusted/test.pub=$WORK/trusted.pub" "packages/active=$WORK/active" \
        "packages/base-1.0.0.pkg=$WORK/base-1.0.0.pkg" "packages/hello-1.0.0.pkg=$WORK/hello-1.0.0.pkg" \
        "repo/index=$WORK/repo/index" "repo/base-1.1.0.pkg=$WORK/repo/base-1.1.0.pkg" "repo/hello-2.0.0.pkg=$WORK/repo/hello-2.0.0.pkg"; do
        "$TFSTOOL" put "$1" "${pair%%=*}" "${pair#*=}" > /dev/null || fail "cannot put ${pair%%=*} on $1"
    done
}

line() { echo "$(keys "$1") ret ~"; }
long() { echo "$(keys "$1") ret ~~"; }
START="see~~:in,use,at,/system"
BOOT1="$START $(long 'pkg update /repo') $(line 'pkg list') $(line 'echo == one ==')"
BOOT2="$START $(line 'pkg rollback') $(line 'pkg list') $(line 'echo == two ==')"
BOOT3="$START $(line 'pkg rollback') $(long 'pkg update /repo') $(line 'pkg confirm') $(line 'pkg list') $(line 'echo == three ==')"

boot() { # boot ARCH N KEYS
    log=$LOG.$1.$2
    if [ "$1" = x86_64 ]; then
        DISK="$DISK.x86_64" KEYS="$3" "$HERE/qemu-boot.sh" "$ISO" "$log" 150 > /dev/null 2>&1
    else
        KEYS="$3" QEMU_ARGS="-drive file=$DISK.aarch64,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
            "$HERE/aarch64-boot.sh" "$A64_IMAGE" "$log" 400 > /dev/null 2>&1
    fi
    grep -aq "== $4 ==" "$log" || fail "$1: boot $2 did not finish (log: $log)"
    grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$log" && fail "$1: boot $2 faulted (log: $log)"
    return 0
}

# The set the packages service put in use when the boot started, before
# anything was typed.
booted() { # booted ARCH N WANT
    first=$(grep -a "\[packages\] in use at /system" "$LOG.$1.$2" | head -1 | tr -d '\r')
    [ "$first" = "[packages] in use at /system: $3" ] || fail "$1: boot $2 started with \"$first\", not $3 (log: $LOG.$1.$2)"
}

# Each line of WANT in the log, in this order.
in_order() { # in_order LOG WANT
    at=0
    echo "$2" | while IFS= read -r want; do
        found=$(grep -anF -- "$want" "$1" | awk -F: -v after="$at" '$1 > after { print $1; exit }')
        [ -n "$found" ] || { echo "FAIL: never saw \"$want\" after line $at (log: $1)"; exit 1; }
        at=$found
    done
}

# Whether the disk holds the update record.
recorded() { # recorded ARCH
    "$TFSTOOL" ls "$DISK.$1" packages 2>&1 | awk '{ print $1 }' | grep -qx 'update.record'
}

# The disk's packages directory: its package files and lists, sorted.
held() { # held ARCH
    "$TFSTOOL" ls "$DISK.$1" packages 2>&1 | awk '{ print $1 }' | grep -E '\.pkg$|^active' | sort | tr '\n' ' '
}

echo "Booting x86_64 and AArch64 three times each, to update, roll back and confirm (logs: $LOG.*)..."
for arch in x86_64 aarch64; do
    if [ $arch = x86_64 ]; then disk "$DISK.x86_64" "$5"; else disk "$DISK.aarch64" "$6"; fi

    boot $arch 1 "$BOOT1" one
    booted $arch 1 "base 1.0.0, hello 1.0.0"
    in_order "$LOG.$arch.1" "pkg: test's index 1 taken from /repo: 2 packages
pkg: hello 2.0.0 in use, in place of 1.0.0
pkg: the set before is kept (base 1.0.0, hello 1.0.0): pkg confirm once this one has run, pkg rollback to go back
pkg: kept until pkg confirm (pkg rollback goes back to it): base 1.0.0, hello 1.0.0
base 1.1.0
hello 2.0.0" || exit 1
    grep -aqF "pkg: base 1.1.0 in use, in place of 1.0.0" "$LOG.$arch.1" || fail "$arch: base 1.1.0 was not put in use"
    now=$(held $arch)
    [ "$now" = "active active.previous base-1.0.0.pkg base-1.1.0.pkg hello-1.0.0.pkg hello-2.0.0.pkg " ] || fail "$arch: after the update the disk holds: $now"
    # update-2: the snapshot before it, and the record, shown by pkg list.
    grep -aEq '^pkg: the disk as it is now kept as snapshot pkg-update-1-[0-9]+ ' "$LOG.$arch.1" || fail "$arch: no snapshot was taken before the update (log: $LOG.$arch.1)"
    grep -aEq "^pkg: the update: test's index 1 from /repo, at [0-9]+ .*, the disk as it was kept as snapshot pkg-update-1-[0-9]+" "$LOG.$arch.1" || fail "$arch: pkg list did not show the update's record (log: $LOG.$arch.1)"
    recorded $arch || fail "$arch: no /packages/update.record after the update"

    boot $arch 2 "$BOOT2" two
    booted $arch 2 "base 1.1.0, hello 2.0.0"
    in_order "$LOG.$arch.2" "pkg: back to the set before the update: base 1.0.0, hello 1.0.0
base 1.0.0
hello 1.0.0" || exit 1
    now=$(held $arch)
    [ "$now" = "active base-1.0.0.pkg hello-1.0.0.pkg " ] || fail "$arch: after the rollback the disk holds: $now"
    grep -aEq '^pkg: the disk from before the update is still kept as snapshot pkg-update-1-[0-9]+: snap rollback' "$LOG.$arch.2" || fail "$arch: pkg rollback did not say the snapshot is kept (log: $LOG.$arch.2)"
    recorded $arch && fail "$arch: the update record outlived pkg rollback"

    boot $arch 3 "$BOOT3" three
    booted $arch 3 "base 1.0.0, hello 1.0.0"
    in_order "$LOG.$arch.3" "pkg: no set is kept to go back to: nothing was updated since the last pkg confirm
pkg: test's index 1 taken from /repo: 2 packages
pkg: hello 2.0.0 in use, in place of 1.0.0
pkg: confirmed; the set before (base 1.0.0, hello 1.0.0) let go, 2 package files removed
base 1.1.0
hello 2.0.0" || exit 1
    grep -aqF "kept until pkg confirm" "$LOG.$arch.3" && fail "$arch: pkg list still showed a kept set after pkg confirm"
    grep -aEq '^pkg: snapshot pkg-update-1-[0-9]+ deleted' "$LOG.$arch.3" || fail "$arch: pkg confirm did not delete the update's snapshot (log: $LOG.$arch.3)"
    recorded $arch && fail "$arch: the update record outlived pkg confirm"
    now=$(held $arch)
    [ "$now" = "active base-1.1.0.pkg hello-2.0.0.pkg " ] || fail "$arch: after the confirm the disk holds: $now"
    echo "update ($arch): switched with a snapshot and a record, kept across a reboot, rolled back, booted the old set, updated again and confirmed"
done
