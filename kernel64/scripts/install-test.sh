#!/bin/sh
# install-test.sh - TheTaaJ installed on a disk, and booted from it
# (K12, the installer; K134, its kernel on the EFI system partition).
# Two boots, one after the other:
#
#   live       QEMU's default PC booted from the ISO: its system disk
#              (virtio) the test disk, /boot on it holding the loader
#              and kernel; and two empty NVMe disks, of 128 and 48 MiB,
#              which init hands on as "install.disk" and
#              "install.disk.2" (K76: several disks). `install --list`
#              shows both; `install` alone writes nothing, as there are
#              two to choose from; `install --disk 1` says what it would
#              do; then `install --disk 1 --erase-target` writes a GPT,
#              an EFI system partition (FAT, the loader and kernel) and
#              TaajFS with every file - and disk 2 is left as it was
#   installed  a q35 with UEFI firmware, no CD and no other disk: the
#              firmware finds the loader on the EFI system partition,
#              the loader the kernel beside it, and fs TaajFS in the
#              second partition - the files are there, programs run
#   bios       the same disk on a q35 with a BIOS (SeaBIOS): the boot
#              code install put before the first partition (K134's
#              BIOS half) finds the kernel on the EFI system partition
#
# Between them the host reads the disk: the table (both copies whole),
# the FAT files byte for byte, TaajFS's files.
#
#   usage: install-test.sh IMAGE DISK LOG
#
# DISK is a test disk (make-test-disk, put-boot); OVMF, in the
# environment, the UEFI firmware.

set -u
IMAGE=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
OVMF=${OVMF:?the UEFI firmware}
TARGET=$LOG.target
OTHER=$LOG.other

fail() {
    echo "FAIL: $1 (logs: $LOG.live, $LOG.installed, $LOG.bios)"
    exit 1
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

# Each step is marked in the log by a line of its own, "== NAME ==".
step() { # step NAME COMMAND...
    out="$(keys "echo == $1 ==") ret ~"
    shift
    for command in "$@"; do out="$out $(keys "$command") ret ~"; done
    echo "$out"
}

[ -f "$DISK" ] && [ -f "$DISK.long" ] || fail "no test disk at $DISK"
"$TFSTOOL" get "$DISK" boot/kernel.elf > "$LOG.kernel.elf" 2>/dev/null || fail "no /boot/kernel.elf on the test disk"
"$TFSTOOL" get "$DISK" boot/BOOTX64.EFI > "$LOG.BOOTX64.EFI" 2>/dev/null || fail "no /boot/BOOTX64.EFI on the test disk"
# 96 MiB (full-1222-fix-1): install copies every file, /boot/kernel.elf
# (12.3 MB) with them, into the target's TaajFS, and in 64 MiB (TaajFS
# 30 MiB) they no longer fitted - "no free blocks". 128 MiB since the ESP
# became 64 MiB (j102-kernel-1), for the same TaajFS: 62 MiB, by
# install's Layout::of: (128 MiB - the GPT - the ESP) in whole blocks.
rm -f "$TARGET" "$OTHER" && truncate -s 128M "$TARGET" && truncate -s 48M "$OTHER" || fail "cannot make the target disks"

# --- 1. The live system installs. -------------------------------------
live="$(step list 'install --list')"
live="$live $(step choose 'install')"
live="$live $(step dry 'install --disk 1')"
# The copy of every file, under emulation, takes a while: wait for it.
live="$live $(keys 'echo == erase ==') ret ~ $(keys 'install --disk 1 --erase-target') ret see~~:install:,done"
live="$live $(step after 'echo written')"
live="$live $(keys 'echo == end ==') ret ~"
echo "Booting x86_64 from the ISO with two empty disks, and installing on the first (log: $LOG.live)..."
DISK="$DISK" KEYS="$live" QEMU_ARGS="-drive file=$TARGET,format=raw,if=none,id=t0 -device nvme,serial=taaj0009,drive=t0 -drive file=$OTHER,format=raw,if=none,id=t1 -device nvme,serial=taaj0010,drive=t1" \
    SMP=2 SLOTS=3 "$HERE/qemu-boot.sh" "$IMAGE" "$LOG.live" 120

tr -d '\r' < "$LOG.live" > "$LOG.live.text"
part() { # part MACHINE NAME: the lines after "== NAME ==", to the next mark
    # A mark may come after the shell's prompt, on its line ("taaj:/> == info ==",
    # when the prompt is written just as the echo runs): a part not found, once.
    awk -v start="== $2 ==" '$0 == start || index($0, "> " start) && substr($0, length($0) - length(start) + 1) == start { on = 1; next } /(^|> )== [a-z-]+ ==$/ { on = 0 } on' "$LOG.$1.text"
}
has() { # has MACHINE NAME PATTERN WHY
    part "$1" "$2" | grep -aEq "$3" || fail "$1: $4"
}
logged() { # logged MACHINE PATTERN WHY: anywhere in the log
    grep -aEq "$2" "$LOG.$1.text" || fail "$1: $3"
}

grep -aq '^== end ==$' "$LOG.live.text" || fail "live: the steps did not all run"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.live.text" && fail "live: the kernel stopped"
logged live '\[init\] the second disk \(nvme, [0-9a-f:.]+\): for the installer, as "install.disk"' "init did not start a driver for the second disk"
logged live '\[init\] the third disk \(nvme, [0-9a-f:.]+\): for the installer, as "install.disk.2"' "init did not start a driver for the third disk (K76)"
has live list '^install: disk 1: 128 MiB$' "install --list did not show disk 1"
has live list '^install: disk 2: 48 MiB$' "install --list did not show disk 2"
has live choose '^install: 2 disks to install on - say which: install --disk N .*nothing written$' "install with two disks and none chosen did not refuse"
logged live '\[fs\] ready: TaajFS on the disk' "fs did not use the system disk (virtio) - did it take the second?"
has live dry '^install: disk 1, 128 MiB: an EFI system partition of 64 MiB \(the loader, the kernel\) and TaajFS of 62 MiB \(every file\)$' \
    "install did not size the second disk's partitions"
has live dry '^install: nothing written' "install without --erase-target did not stop before writing"
has live erase '^install: the partition table: EFI system partition 64 MiB, TaajFS 62 MiB$' "install did not write the partition table"
has live erase '^install: the EFI system partition \(Fat16\): EFI/BOOT/BOOTX64\.EFI, kernel/kernel\.elf, kernel/kernel\.elf\.sig$' "install did not fill the EFI system partition"
has live erase '^install: TaajFS: [0-9]+ files in [0-9]+ directories, [0-9]+ KiB$' "install did not copy the files"
has live erase '^install: the BIOS loader, before the first partition$' "install did not write the BIOS loader"
has live erase '^install: done - the machine can boot TheTaaJ from disk 1 \(UEFI or BIOS\)$' "install did not finish, for UEFI and BIOS"
grep -aE '^install: .* - disk 1 is not usable' "$LOG.live.text" && fail "live: install failed"
# Disk 2 was not chosen: every byte of it still zero.
cmp -s -n $((48 << 20)) "$OTHER" /dev/zero || fail "disk 2, not chosen, was written"

# --- 2. The host reads the installed disk. ------------------------------
# The table: sgdisk, where there is one, finds both copies whole.
if command -v sgdisk > /dev/null 2>&1; then
    sgdisk -v "$TARGET" > "$LOG.sgdisk" 2>&1 || fail "sgdisk finds the partition table damaged (in $LOG.sgdisk)"
    grep -q 'No problems found' "$LOG.sgdisk" || fail "sgdisk finds problems with the partition table (in $LOG.sgdisk)"
    sgdisk -p "$TARGET" > "$LOG.sgdisk" 2>&1
    grep -Eq '^ +1 +2048 +133119 .* EF00 +EFI system partition$' "$LOG.sgdisk" || fail "the first partition is not the EFI system partition, 64 MiB at 1 MiB (in $LOG.sgdisk)"
    grep -Eq '^ +2 +133120 .* TaajFS$' "$LOG.sgdisk" || fail "the second partition is not TaajFS, after it (in $LOG.sgdisk)"
fi
# The EFI system partition, read by mtools at its offset: the files
# byte for byte.
ESP="$TARGET@@1M"
MTOOLS_SKIP_CHECK=1 mtype -i "$ESP" ::/EFI/BOOT/BOOTX64.EFI > "$LOG.esp.efi" 2>/dev/null || fail "mtools cannot read \\EFI\\BOOT\\BOOTX64.EFI off the EFI system partition"
cmp -s "$LOG.esp.efi" "$LOG.BOOTX64.EFI" || fail "\\EFI\\BOOT\\BOOTX64.EFI on the installed disk is not the loader"
MTOOLS_SKIP_CHECK=1 mtype -i "$ESP" ::/kernel/kernel.elf > "$LOG.esp.kernel" 2>/dev/null || fail "mtools cannot read \\kernel\\kernel.elf off the EFI system partition"
cmp -s "$LOG.esp.kernel" "$LOG.kernel.elf" || fail "\\kernel\\kernel.elf on the installed disk is not the kernel"
# Its signature beside it (K107), the one /boot had: without it a Secure
# Boot machine would not boot the installed system.
"$TFSTOOL" get "$DISK" boot/kernel.elf.sig > "$LOG.kernel.sig" 2>/dev/null || fail "no /boot/kernel.elf.sig on the test disk"
MTOOLS_SKIP_CHECK=1 mtype -i "$ESP" ::/kernel/kernel.elf.sig > "$LOG.esp.sig" 2>/dev/null || fail "no \\kernel\\kernel.elf.sig on the installed disk"
cmp -s "$LOG.esp.sig" "$LOG.kernel.sig" || fail "\\kernel\\kernel.elf.sig on the installed disk is not /boot's"
# Kernel A, good, nothing tried (K132).
[ "$(MTOOLS_SKIP_CHECK=1 mtype -i "$ESP" ::/kernel/boot.state 2>/dev/null)" = "good=a try=- left=0            " ] \
    || fail "\\kernel\\boot.state on the installed disk is not \"good=a try=- left=0\""
# TaajFS, found by tfstool in the second partition.
"$TFSTOOL" get "$TARGET" long > "$LOG.long" 2>&1 && cmp -s "$LOG.long" "$DISK.long" || fail "\"long\" on the installed TaajFS is not the test disk's"
"$TFSTOOL" get "$TARGET" bin/wc > "$LOG.wc" 2>&1 && "$TFSTOOL" get "$DISK" bin/wc > "$LOG.wc.from" 2>&1 && cmp -s "$LOG.wc" "$LOG.wc.from" \
    || fail "bin/wc on the installed TaajFS is not the test disk's"

# --- 3. The installed disk boots by itself. ------------------------------
# Nothing is typed until kernels has marked kernel A good: it runs on
# its own after the shell is ready, and a key echoed meanwhile would
# land in the middle of its line.
installed="see~~:kernel,A:,good $(step files 'cat welcome' 'wc long' 'cat docs/readme')"
installed="$installed $(step write 'write saved installed' 'cat saved')"
installed="$installed $(keys 'echo == end ==') ret ~"
echo "Booting x86_64 from the installed disk alone, with UEFI firmware and no CD (log: $LOG.installed)..."
KEYS="$installed" QEMU_ARGS="-machine q35 -bios $OVMF -drive file=$TARGET,format=raw,if=none,id=t0 -device nvme,serial=taaj0009,drive=t0" \
    SMP=2 SLOTS=3 "$HERE/qemu-boot.sh" none "$LOG.installed" 90

tr -d '\r' < "$LOG.installed" > "$LOG.installed.text"
grep -aq '^== end ==$' "$LOG.installed.text" || fail "installed: the steps did not all run - did it boot?"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.installed.text" && fail "installed: the kernel stopped"
logged installed '^\[fs\] TaajFS partition: sectors 133120 to ' "fs did not find TaajFS in the installed disk's second partition"
logged installed '\[fs\] ready: TaajFS on the disk' "fs did not use the installed TaajFS"
has installed files '^Hello from the host$' "a file copied by the installer could not be read"
has installed files '^long: 300 lines, 1200 words, 4692 bytes$' "wc, copied by the installer, did not count the long file"
has installed files '^Read me, from the host$' "a file in a directory, copied by the installer, could not be read"
has installed write '^installed$' "a file written on the installed system could not be read back"
# The loader named kernel A (K132), and init had it marked good.
logged installed '^  command line   slot=a$' "the loader did not give the kernel slot=a"
logged installed '^\[kernels\] kernel A: good$' "kernels did not find kernel A good"
[ "$("$TFSTOOL" get "$TARGET" saved 2>&1)" = "installed" ] || fail "installed: \"saved\" on the disk does not hold \"installed\""

# --- 4. The installed disk boots by BIOS too. ----------------------------
bios="see~~:kernel,A:,good $(step files 'cat welcome' 'cat saved')"
bios="$bios $(keys 'echo == end ==') ret ~"
echo "Booting x86_64 from the installed disk alone, by BIOS (log: $LOG.bios)..."
KEYS="$bios" QEMU_ARGS="-machine q35 -drive file=$TARGET,format=raw,if=none,id=t0 -device nvme,serial=taaj0009,drive=t0" \
    SMP=2 SLOTS=3 "$HERE/qemu-boot.sh" none "$LOG.bios" 90
tr -d '\r' < "$LOG.bios" > "$LOG.bios.text"
grep -aq '^== end ==$' "$LOG.bios.text" || fail "bios: the steps did not all run - did it boot?"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.bios.text" && fail "bios: the kernel stopped"
logged bios '^\[FAT\] the EFI system partition read$' "the BIOS loader did not read the EFI system partition"
logged bios '^  command line   slot=a$' "the BIOS loader did not give the kernel slot=a"
logged bios '\[fs\] ready: TaajFS on the disk' "fs did not use the installed TaajFS, booted by BIOS"
has bios files '^Hello from the host$' "a file copied by the installer could not be read, booted by BIOS"
has bios files '^installed$' "the file written on the installed system could not be read, booted by BIOS"

echo "install listed two empty NVMe disks, refused to guess between them, and put TheTaaJ on the one chosen (the other left untouched) - a GPT, an EFI system partition with the loader and kernel (the host read them back byte for byte), TaajFS with every file - and a q35 booted from that disk alone, with UEFI firmware and no CD, and used its files - and by BIOS too"
