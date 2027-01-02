#!/bin/sh
# stick-install-test.sh - what a real PC does first (K1, K12): started
# from a USB stick with disks of its own inside, TheTaaJ installed on one
# of them, and every later start on the disk it was started from.
#
#   usage: stick-install-test.sh STICK LOG [nvme|sata]
#
# STICK is a stick image (make's hybrid64) whose TaajFS partition holds
# the test disk's files and /boot (put-boot). Every machine is a q35
# under UEFI with two disks, each an NVMe disk, or both on the one SATA
# controller (sata-disks-1): the first empty and never written. The second
# is 6 GiB on SATA - more than the 4 GiB the installer once stopped at -
# and 1 TiB on NVMe, as a PC's is (big-mount-1; a sparse file): mounting
# one took longer than the watchdog waits for the file service.
#
#   live    started from the stick: the stick's files, both disks shown
#           to the installer, and `install --disk 2 --erase-target --plain`;
#           then the installed files at /mnt/disk.2, only to be read
#   second  the stick out: started from the second disk, not the first
#   beside  started from the stick again, the installed disk beside it,
#           its files at /mnt/disk.2 and its volume unchanged by the look
#   kept    started from the installed disk, the stick still in
#
# /marker says whose files a machine has: "stick" is written before the
# install, so the copy says it too; `second` writes "internal" over it.
# OVMF, in the environment: the UEFI firmware.

set -u
STICK=$1
LOG=$2
KIND=${3:-nvme}
HERE=$(cd "$(dirname "$0")" && pwd)
OVMF=${OVMF:?the UEFI firmware}
FIRST=$LOG.first
TARGET=$LOG.target

fail() {
    echo "FAIL: $1"
    exit 1
}
keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}
typed() { # typed COMMAND...: each a line
    out=
    for command in "$@"; do out="$out $(keys "$command") ret ~"; done
    echo "$out"
}
case $KIND in
    nvme) DEVICE1="nvme,serial=taaj0011" DEVICE2="nvme,serial=taaj0012" GIB=1024 ;;
    sata) DEVICE1="ide-hd,bus=ide.0" DEVICE2="ide-hd,bus=ide.1" GIB=6 ;;
    *) fail "not a kind of disk: $KIND" ;;
esac
[ -f "$STICK" ] || fail "no stick image at $STICK"
rm -f "$FIRST" "$TARGET"
truncate -s 64M "$FIRST" && truncate -s ${GIB}G "$TARGET" && cp "$STICK" "$LOG.stick" || fail "cannot make the disks"
# qemu-boot.sh always gives a CD drive: one that nothing can boot from.
head -c 65536 /dev/zero > "$LOG.blank" || fail "cannot make the blank CD"

boot() { # boot NAME KEYS TARGET TARGET-BOOTINDEX [STICK STICK-BOOTINDEX]
    stick=
    [ $# -lt 6 ] || stick="-drive if=none,id=stick,format=raw,file=$5 -device usb-storage,bus=xhci.0,drive=stick,bootindex=$6"
    DISK= SMP=2 SLOTS=3 KEYS="$2" QEMU_ARGS="-machine q35 -bios $OVMF -device qemu-xhci,id=xhci $stick -drive if=none,id=first,format=raw,file=$FIRST.$1 -device $DEVICE1,drive=first -drive if=none,id=target,format=raw,file=$3 -device $DEVICE2,drive=target,bootindex=$4" \
        "$HERE/qemu-boot.sh" "$LOG.blank" "$LOG.$1" 150 > /dev/null 2> "$LOG.$1.err"
    tr -d '\r' < "$LOG.$1" > "$LOG.$1.text"
}
logged() { # logged MACHINE PATTERN WHY
    grep -aEq "$2" "$LOG.$1.text" || fail "$LOG.$1: $3"
}
ended() { # ended MACHINE
    grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.$1.text" && fail "$LOG.$1: the kernel stopped"
    logged "$1" '^== end ==$' "the steps did not all run"
}
for machine in live second beside kept; do
    cp --sparse=always "$FIRST" "$FIRST.$machine" || fail "cannot copy the first disk"
done

echo "Booting x86_64 from a USB stick beside two disks, and installing on the second (log: $LOG.live)..."
LIVE="$(typed 'install --list' 'echo stick > marker' 'cat /mnt/disk.2/marker') $(keys 'install --disk 2 --erase-target --plain') ret see~~:install:,done $(typed 'cat /mnt/disk.2/marker' 'echo == end ==')"
boot live "$LIVE" "$TARGET" 1 "$LOG.stick" 0
ended live
logged live '^\[init\] not started from an internal disk: the system.s disk is the USB stick' "init did not see that it was started from the stick"
logged live "^\\[usbstorage\\] port [0-9]+: the system's disk" "usbstorage did not serve the stick as the system's disk"
logged live '^install: disk 1: 64 MiB$' "the installer was not offered the first disk"
logged live "^install: disk 2: $((GIB * 1024)) MiB\$" "the installer was not offered the second disk"
logged live '^install: done - the machine can boot TheTaaJ from disk 2' "install did not finish"
# The other disk's files (mnt-disks-1): none before, its copy of the
# stick's after - found without a start between.
MOUNTED="^\\[mnt\\] ready: disk 2's TaajFS at sectors [0-9]+ to [0-9]+, at /mnt/disk\\.2, read only\$"
logged live "$MOUNTED" "the installed disk's files were not mounted"
[ "$(grep -acE '^stick$' "$LOG.live.text")" = 1 ] || fail "$LOG.live: the installed disk's marker was not read once, after the install"

echo "Booting from the installed disk, from the stick beside it, and from the disk with the stick in (logs: $LOG.*)..."
for machine in second beside kept; do
    cp --sparse=always "$TARGET" "$TARGET.$machine" || fail "cannot copy the installed disk"
done
cp "$LOG.stick" "$LOG.stick.beside" && cp "$LOG.stick" "$LOG.stick.kept" || fail "cannot copy the stick"
SECOND="$(typed 'disk' 'df' 'cat marker' 'echo internal > marker' 'cat marker' 'install --list')"
# The driver started again by the watchdog: the same disk still.
[ $KIND != sata ] || SECOND="$SECOND $(keys 'disk stall 3') ret see:ahci,ended,with,code,-1001 ~ $(typed 'disk' 'echo again > again' 'cat again')"
boot second "$SECOND $(typed 'echo == end ==')" "$TARGET.second" 0 &
# (The stick's marker is told from the disk's copy by a line of its own.)
boot beside "$(typed 'disk' 'cat marker' 'ls /mnt' 'cat /mnt/disk.2/marker' 'echo no > /mnt/disk.2/marker' 'echo no > /mnt/disk.2/new' 'cat /mnt/disk.2/marker' 'install --list' 'echo == end ==')" "$TARGET.beside" 1 "$LOG.stick.beside" 0 &
boot kept "$(typed 'disk' 'cat marker' 'echo == end ==')" "$TARGET.kept" 0 "$LOG.stick.kept" 1 &
wait
for machine in second beside kept; do ended $machine; done

BIG="^disk: $((GIB << 21)) sectors of 512 bytes"
STICKS="^disk: $(($(stat -c %s "$LOG.stick") / 512)) sectors of 512 bytes"
for machine in second kept; do
    case $KIND in
        nvme) logged $machine "^\\[init\\] started from another disk than the first: the system's disk is nvme's" "init did not choose the disk it was started from" ;;
        sata) logged $machine "^\\[init\\] the system's disk is number 2 on its SATA controller\$" "init did not choose the disk it was started from" ;;
    esac
    logged $machine "$BIG" "the system's disk is not the installed one"
    logged $machine '^stick$' "the installed disk does not hold the stick's files"
done
logged second '^internal$' "a file on the installed disk could not be written"
logged second '^install: disk 1: 64 MiB$' "the first disk was not offered to the installer"
if [ $KIND = sata ]; then
    logged second '^\[init\] ahci ended with code -1001 - restarting it$' "ahci was not started again"
    logged second '^again$' "the system's disk could not be written after ahci was started again"
    [ "$(grep -acE "$BIG" "$LOG.second.text")" = 2 ] || fail "$LOG.second: ahci started again did not serve the same disk"
fi
# All of the disk is the volume's, not its first 4 GiB.
awk -v least=$((GIB * 1000000)) '$1 ~ /^[0-9]+$/ && $NF == "/" && $1 > least { ok = 1 } END { exit !ok }' "$LOG.second.text" || fail "$LOG.second: the installed TaajFS does not fill the disk"
logged beside '^\[init\] not started from an internal disk: the system.s disk is the USB stick' "init took an installed disk for the stick it was started from"
logged beside "$STICKS" "the system's disk is not the stick"
logged beside "$MOUNTED" "the installed disk's files were not mounted"
# The stick's marker, and the disk's twice: the writes were refused.
[ "$(grep -acE '^stick$' "$LOG.beside.text")" = 3 ] || fail "$LOG.beside: the installed disk's marker was not read, or was changed"
[ "$(grep -ac 'the files are read-only here' "$LOG.beside.text")" = 2 ] || fail "$LOG.beside: a write to the installed disk was not refused"
# Its superblocks, which any change writes, are as they were.
at=$(sed -n "s/^\[mnt\] ready: disk 2's TaajFS at sectors \([0-9]*\) to .*/\1/p" "$LOG.beside.text" | head -1)
cmp -s -i $((at * 512)) -n 8192 "$TARGET" "$TARGET.beside" || fail "beside: looking at the installed disk changed it"
logged beside "^install: disk 2: $((GIB * 1024)) MiB\$" "the installed disk was not offered to the installer"
# Mounted well within the watchdog's 4 s, whatever the disk's size: 1 TiB
# would have taken about 5 s with its free map read a block at a time.
for machine in second kept; do
    ms=$(sed -n 's/.*\[fs\] ready: TaajFS on the disk.*mounted in \([0-9]*\)\..*/\1/p' "$LOG.$machine.text" | head -1)
    [ -n "$ms" ] && [ "$ms" -lt 1500 ] || fail "$LOG.$machine: mounting the installed disk took ${ms:-?} ms"
    grep -aEq '^\[init\] fs (has not answered|ended)' "$LOG.$machine.text" && fail "$LOG.$machine: the file service was stopped, or ended"
done
# Nobody chose the first disk: every byte of it still zero.
for machine in live second beside kept; do
    cmp -s -n $((64 << 20)) "$FIRST.$machine" /dev/zero || fail "$machine: the first disk was written"
done
rm -f "$FIRST".* "$TARGET".* "$LOG.stick.beside" "$LOG.stick.kept"
echo "Installing from a USB stick worked ($KIND disks): each start on the disk it was started from, the whole disk used, the other disk untouched"
