#!/bin/sh
# aarch64-menu-test.sh - the boot menu on AArch64 (TheTaaJ K133): the
# UEFI loader's partition given \kernel\menu.cfg, booted three times.
#
#   usage: aarch64-menu-test.sh ESP BUILD_DIR [FIRMWARE_DIR]
#
# ESP is the AArch64 loader's partition (`make aarch64-esp`): the loader
# and \kernel\Image. A copy gets a menu of three entries - the kernel,
# the kernel with the command line "recovery", and a kernel that is not
# there - and is booted:
#   1. no key: after the timeout the first entry boots, no command line;
#   2. "2" typed at the menu: the loader writes "recovery" into the
#      device tree's /chosen "bootargs", and the kernel says it;
#   3. "3" typed: the loader says it cannot read the missing kernel.
# Each boot stops once the kernel has read its device tree (or the
# loader has failed): the menu is what is tested. The firmware reads
# its keys from the serial port, so they are written to it here, once
# the menu is up - not by aarch64-boot.sh, which types only once the
# kernel's serial driver is ready.

set -eu
ESP=$1
BUILD=$2
FIRMWARE=${3:-/usr/share/AAVMF}
HERE=$(cd "$(dirname "$0")" && pwd)
OUT=$BUILD/menu
fail() { echo "FAIL: $1 (logs: $OUT/boot-*.log)"; exit 1; }

rm -rf "$OUT"
mkdir -p "$OUT"
cp "$ESP" "$OUT/esp.img"
printf '# the AArch64 boot menu test (aarch64-menu-test.sh)\ntimeout 1\nentry TheTaaJ | default |\nentry Recovery | \\kernel\\Image | recovery\nentry Missing | \\kernel\\nothere |\n' > "$OUT/menu.cfg"
mcopy -o -i "$OUT/esp.img" "$OUT/menu.cfg" ::/kernel/menu.cfg

# boot N KEY UNTIL: boots, writes KEY (one character, or nothing) to the
# serial port once the menu is up, and stops when the log has UNTIL -
# 120 s at most.
boot() {
    log=$OUT/boot-$1.log
    fifo=$OUT/boot-$1.in
    monitor=$OUT/boot-$1.monitor
    rm -f "$log" "$log.text" "$fifo" "$monitor"
    mkfifo "$fifo"
    cp "$FIRMWARE/AAVMF_VARS.fd" "$OUT/boot-$1.vars"
    "$HERE/boot-slots.sh" 1 qemu-system-aarch64 -M virt,acpi=off -cpu cortex-a72 -m 512M -smp 1 \
        -drive "if=pflash,format=raw,readonly=on,file=$FIRMWARE/AAVMF_CODE.fd" \
        -drive "if=pflash,format=raw,file=$OUT/boot-$1.vars" \
        -drive "file=$OUT/esp.img,format=raw,if=none,id=esp" -device virtio-blk-pci,drive=esp \
        -display none -no-reboot -monitor "unix:$monitor,server,nowait" -serial stdio < "$fifo" > "$log" 2> "$OUT/boot-$1.qemu" &
    qemu=$!
    # The write end held open, so that QEMU never reads an end of file.
    exec 3> "$fifo"
    # The 120 s start when QEMU does - its monitor's socket appears then
    # (the log is there from the start: it is QEMU's standard output).
    # boot-slots.sh may first wait for a free slot, which under make
    # test64's load can take longer than a boot: boot 2 of the night test
    # of 2026-12-02 never started within its 120 s, as uefi-menu-test.sh's
    # boots did not on 2026-12-01.
    while [ ! -S "$monitor" ] && kill -0 $qemu 2> /dev/null; do
        sleep 0.1
    done
    [ -S "$monitor" ] || fail "boot $1: QEMU did not start (log: $OUT/boot-$1.qemu)"
    waited=0
    typed=
    while [ $waited -lt 1200 ]; do
        if [ -n "$2" ] && [ -z "$typed" ] && grep -aq "Choose 1-3" "$log" 2>/dev/null; then
            printf '%s' "$2" >&3
            typed=yes
        fi
        grep -aq "$3" "$log" 2>/dev/null && break
        sleep 0.1
        waited=$((waited + 1))
    done
    # QEMU itself told to quit: $qemu is boot-slots.sh, around it.
    echo quit | nc -U -N "$monitor" > /dev/null 2>&1 || kill $qemu 2> /dev/null || true
    wait $qemu 2> /dev/null || true
    exec 3>&-
    rm -f "$fifo"
    tr -d '\r' < "$log" > "$log.text"
}

boot 1 "" "\[tree\] cpus"
grep -q "^  1. TheTaaJ$" "$OUT/boot-1.log.text" || fail "the menu did not list its first entry"
grep -q "^  2. Recovery (recovery)$" "$OUT/boot-1.log.text" || fail "the menu did not list the recovery entry with its command line"
grep -q "^  booting TheTaaJ$" "$OUT/boot-1.log.text" || fail "with no key, the first entry did not boot"
grep -q "Hello from TheTaaJ" "$OUT/boot-1.log.text" || fail "the first entry's kernel did not start"
grep -q "command line" "$OUT/boot-1.log.text" && fail "the first entry has no command line, but the kernel got one"

boot 2 2 "\[tree\] cpus"
grep -q "^  booting Recovery$" "$OUT/boot-2.log.text" || fail "2 typed: the recovery entry did not boot"
grep -q "^  command line   recovery$" "$OUT/boot-2.log.text" || fail "2 typed: the kernel did not get the command line recovery"
# The tree the loader rewrote is still whole: the kernel read its CPUs
# and its memory from it.
grep -q "^\[tree\] memory " "$OUT/boot-2.log.text" || fail "2 typed: the kernel read no memory from the rewritten tree"

boot 3 3 "cannot read"
grep -q 'cannot read \\kernel\\nothere' "$OUT/boot-3.log.text" || fail "3 typed: the loader did not say it cannot read the missing kernel"

echo "the AArch64 boot menu: listed, the first entry after its timeout, a number chose another and its command line reached the kernel through the device tree, a missing kernel said so"
