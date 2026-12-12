#!/bin/sh
# sdhci-test.sh - the system's disk on an SD card, in an SD card reader
# (K220): the kernel hands the SD host controller on (class 08.05,
# registers in BAR 0), init starts `sdhci` for it, and fs finds its files
# on the card as on any disk. QEMU's PC (BIOS) with `sdhci-pci` and an
# `sd-card` of 16 MiB - QEMU wants a card's size to be a power of two -
# which is a standard-capacity SD 2.0 card: addressed in bytes, not
# blocks, the case a host test alone could get wrong. QEMU's controller
# is version 2.00 with ADMA2 and only the old pin interrupt, so the
# driver polls and the data moves by the descriptor table.
#
# The steps: the disk's size, `disk check`, files read and written,
# programs loaded from the card; then the files written are read off the
# image by the host.
#
# Then the same disk as an eMMC (devices-sd-2: QEMU's `emmc` on the same
# controller): started the MMC way (CMD1, the EXT_CSD), its user area
# only, its size checked, four lines; `disk check` and a file read.
#
#   usage: sdhci-test.sh IMAGE DISK LOG
#
# DISK is a test disk of 4096 blocks (make-test-disk).

set -u
IMAGE=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}

fail() {
    echo "FAIL: $1 (log: $LOG)"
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
# The test disk's size worked out, not written (the merge forward of
# night-b2: main works the size out in its tests since night-b3). QEMU's
# sd-card wants a power of two.
BYTES=$(stat -c %s "$DISK")
SECTORS=$(( BYTES / 512 ))
KIB=$(( BYTES / 1024 ))
MIB=$(( KIB / 1024 ))
[ "$BYTES" -gt 0 ] && [ $(( BYTES & (BYTES - 1) )) = 0 ] || fail "the test disk is $BYTES bytes: QEMU's sd-card needs a power of two"

typed="$(step info 'disk')"
typed="$typed $(step check 'disk check')"
typed="$typed $(step files 'cat welcome' 'wc long' 'cat docs/readme')"
typed="$typed $(step write 'write saved card' 'cp long copy' 'wc copy')"
typed="$typed $(keys 'echo == end ==') ret ~"

echo "Booting x86_64 with the disk on an SD card in QEMU's SD card reader (log: $LOG)..."
SD="-device sdhci-pci -drive file=$DISK,format=raw,if=none,id=sd0 -device sd-card,drive=sd0"
KEYS="$typed" QEMU_ARGS="$SD" SMP=2 SLOTS=3 "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 90

tr -d '\r' < "$LOG" > "$LOG.text"
part() { # part NAME: the lines after "== NAME ==", to the next mark
    awk -v start="== $1 ==" '$0 == start || index($0, "> " start) && substr($0, length($0) - length(start) + 1) == start { on = 1; next } /(^|> )== [a-z-]+ ==$/ { on = 0 } on' "$LOG.text"
}
has() { # has NAME PATTERN WHY
    part "$1" | grep -aEq "$2" || fail "$3"
}
logged() { # logged PATTERN WHY: anywhere in the log
    grep -aEq "$1" "$LOG.text" || fail "$2"
}

grep -aq '^== end ==$' "$LOG.text" || fail "the steps did not all run"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.text" && fail "the kernel stopped"
grep -aq '\[blk\]' "$LOG.text" && fail "blk ran - there should be no virtio disk"
logged '^\[sdhci\] [0-9a-f:.]+ [0-9a-f]{4}:[0-9a-f]{4}: registers 0x[0-9a-f]+\+0x[0-9a-f]+ \(BAR 0\), 132 KiB DMA at 0x[0-9a-f]+, ' \
    "sdhci was not given the controller's registers (BAR 0) and 132 KiB of DMA memory"
logged '^\[init\] started: .* sdhci ' "init did not start sdhci"
logged "^\\[sdhci\\] SD host controller 2\\.00 at 00:0[0-9a-f]\\.0: card [^ ]+ \\(maker 0x[0-9a-f]{2}\\), SD 2\\.0\\+, $SECTORS sectors \\($MIB MiB\\), [0-9]+ kHz, 4 lines, ADMA2\$" \
    "sdhci did not start the card: SD 2.0, $SECTORS sectors, four lines, ADMA2"
logged '\[fs\] ready: TaajFS on the disk' "fs did not find TaajFS on the SD card"
has info "^disk: $SECTORS sectors of 512 bytes \\($KIB KiB\\)\$" "the card's size, from its CSD, is wrong"
has check '^disk check: all [0-9]+ checks passed$' "disk check failed through sdhci"
has files '^Hello from the host$' "a file on the card could not be read"
has files '^long: 300 lines, 1200 words, 4692 bytes$' "wc did not count the long file, read in many sectors at once"
has files '^Read me, from the host$' "a file in a directory could not be read"
has files '\[init\] started wc for the shell, from a file' "wc was not loaded from the card"
has write '^copy: 300 lines, 1200 words, 4692 bytes$' "the copy, written to the card, is not the file it was copied from"
grep -aE '\[sdhci\] (read|write|flush)' "$LOG.text" && fail "the card reported an error"

[ "$("$TFSTOOL" get "$DISK" saved 2>&1)" = "card" ] || fail "\"saved\" on the card does not hold \"card\""
"$TFSTOOL" get "$DISK" copy > "$LOG.copy" 2>&1 && cmp -s "$LOG.copy" "$DISK.long" \
    || fail "\"copy\" on the card is not byte for byte \"long\""

# The eMMC: the same image, started the MMC way.
emmc_typed="$(step info 'disk')"
emmc_typed="$emmc_typed $(step check 'disk check')"
emmc_typed="$emmc_typed $(step files 'cat welcome')"
emmc_typed="$emmc_typed $(keys 'echo == end ==') ret ~"
echo "Booting x86_64 with the disk on an eMMC behind QEMU's SD host controller (log: $LOG.emmc)..."
EMMC="-device sdhci-pci -drive file=$DISK,format=raw,if=none,id=mmc0 -device emmc,drive=mmc0"
KEYS="$emmc_typed" QEMU_ARGS="$EMMC" SMP=2 SLOTS=3 "$HERE/qemu-boot.sh" "$IMAGE" "$LOG.emmc" 90
tr -d '\r' < "$LOG.emmc" > "$LOG.text"
grep -aq '^== end ==$' "$LOG.text" || fail "the eMMC boot's steps did not all run ($LOG.emmc)"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.text" && fail "the kernel stopped on the eMMC boot"
logged "^\\[sdhci\\] SD host controller 2\\.00 at 00:0[0-9a-f]\\.0: card [^ ]+ \\(maker 0x[0-9a-f]{2}\\), eMMC \\(EXT_CSD revision [0-9]+\\), user area, $SECTORS sectors \\($MIB MiB\\), [0-9]+ kHz, 4 lines, ADMA2\$" \
    "sdhci did not start the eMMC: the MMC way, its user area, $SECTORS sectors, four lines, ADMA2"
logged '\[fs\] ready: TaajFS on the disk' "fs did not find TaajFS on the eMMC"
has info "^disk: $SECTORS sectors of 512 bytes \\($KIB KiB\\)\$" "the eMMC's size is wrong"
has check '^disk check: all [0-9]+ checks passed$' "disk check failed on the eMMC"
has files '^Hello from the host$' "a file on the eMMC could not be read"
grep -aE '\[sdhci\] (read|write|flush)' "$LOG.text" && fail "the eMMC reported an error"

echo "sdhci drove the system's disk on an SD card (standard capacity, SD 2.0, four lines, ADMA2): its size from the CSD, disk check, files read and written, a program loaded; the host read back what was written; and on an eMMC (the MMC start, its user area): disk check and a file read"
