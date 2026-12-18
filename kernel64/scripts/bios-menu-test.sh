#!/bin/sh
# bios-menu-test.sh - the BIOS loader's boot menu (TheTaaJ K133,
# k133-bios-1): a CD with \kernel\menu.cfg, booted by the PC's BIOS
# (QEMU's SeaBIOS) - stage 2 reads the menu from the CD's ISO 9660 tree
# - four times, as uefi-menu-test.sh boots the UEFI loader's:
#
#   usage: bios-menu-test.sh ISO_DIR BUILD_DIR
#
#   1. no key: after the timeout the first entry boots, no command line;
#   2. "2" typed at the menu: the kernel says its command line, recovery;
#   3. "3" typed: stage 2 says it cannot open the missing kernel;
#   4. "e", "2", " debug", Enter: the recovery entry boots with the
#      command line "recovery debug".
# And a fifth: the CD with no menu.cfg boots at once, as it always did,
# with no menu said. Keys go through QEMU's monitor to the PS/2
# keyboard, which the BIOS's int 16h reads (stage2.asm's
# bios_wait_key). Each boot stops once the kernel has said its command
# line (or not): the menu is what is tested.

set -eu
MKISO=${MKISO:-$(cd "$(dirname "$0")/../../.." && pwd)/tools/mkiso/target/release/mkiso}
ISO_DIR=$1
BUILD=$2
HERE=$(cd "$(dirname "$0")" && pwd)
OUT=$BUILD/bios-menu64
fail() { echo "FAIL: $1 (logs: $OUT/boot-*.log)"; exit 1; }

rm -rf "$OUT"
mkdir -p "$OUT/iso"
cp -r "$ISO_DIR"/. "$OUT/iso/"
# The CD's own copy: the same file, in its ISO 9660 tree (the UEFI test
# puts it on the EFI image the UEFI loader reads).
printf '# the BIOS boot menu test (bios-menu-test.sh)\ntimeout 1\nentry TheTaaJ | \\kernel\\kernel.elf |\nentry Recovery | \\kernel\\kernel.elf | recovery\nentry Missing | \\kernel\\nothere.elf |\n' > "$OUT/iso/kernel/menu.cfg"
"$MKISO" -b stage1.bin -e efiboot.img -o "$OUT/menu.iso" "$OUT/iso"

# boot N KEYS UNTIL: boots, types KEYS (QEMU key names, a short pause
# after each; or "") once the menu is up, and stops when the log has
# UNTIL - 120 s at most.
boot() {
    log=$OUT/boot-$1.log
    monitor=$OUT/boot-$1.monitor
    # Its .text too: a check must never read the last run's boot.
    rm -f "$log" "$log.text" "$monitor"
    "$HERE/boot-slots.sh" 1 qemu-system-x86_64 -accel "${TAAJ_ACCEL:-tcg}" -m 512M -smp 1 \
        -cdrom "$OUT/menu.iso" -boot d -display none -serial "file:$log" \
        -monitor "unix:$monitor,server,nowait" > "$OUT/boot-$1.qemu" 2>&1 &
    qemu=$!
    # The 120 s start when QEMU does - its serial file appears then:
    # boot-slots.sh may first wait for a free slot, which under make
    # test64's load took all of them (ab-test-slots, the night test of
    # 2026-12-01: "cannot open build/bios-menu64/boot-1.log").
    while [ ! -e "$log" ] && kill -0 $qemu 2> /dev/null; do
        sleep 0.1
    done
    [ -e "$log" ] || fail "boot $1: QEMU did not start (log: $OUT/boot-$1.qemu)"
    waited=0
    typed=
    while [ $waited -lt 1200 ]; do
        if [ -n "$2" ] && [ -z "$typed" ] && grep -aq "Choose 1-3" "$log" 2>/dev/null; then
            for key in $2; do
                echo "sendkey $key" | nc -U -N "$monitor" > /dev/null 2>&1 || true
                sleep 0.3
            done
            typed=yes
        fi
        grep -aq "$3" "$log" 2>/dev/null && break
        sleep 0.1
        waited=$((waited + 1))
    done
    echo quit | nc -U -N "$monitor" > /dev/null 2>&1 || kill $qemu 2> /dev/null || true
    wait $qemu 2> /dev/null || true
    tr -d '\r' < "$log" > "$log.text"
}

# Each boot stops at the kernel's "  memory map" line, at a line's
# start: stage 2 says "[stage2] memory map, A20 and GDT done" before the
# menu, and a plain "memory map" stopped the first boot there (K133's
# bug 3). The UEFI loader has no such line.
boot 1 "" "^  memory map"
grep -q "^  1. TheTaaJ$" "$OUT/boot-1.log.text" || fail "the menu did not list its first entry"
grep -q "^  2. Recovery (recovery)$" "$OUT/boot-1.log.text" || fail "the menu did not list the recovery entry with its command line"
grep -q "^Choose 1-3, Enter for 1, e to edit one; 1 boots in 1 s$" "$OUT/boot-1.log.text" || fail "the menu did not say its prompt"
grep -q "^  booting TheTaaJ$" "$OUT/boot-1.log.text" || fail "with no key, the first entry did not boot"
grep -q "command line" "$OUT/boot-1.log.text" && fail "the first entry has no command line, but the kernel got one"

boot 2 2 "^  memory map"
grep -q "^  booting Recovery$" "$OUT/boot-2.log.text" || fail "2 typed: the recovery entry did not boot"
grep -q "^  command line   recovery$" "$OUT/boot-2.log.text" || fail "2 typed: the kernel did not get the command line recovery"

boot 3 3 "cannot open"
grep -q "^  cannot open KERNEL/NOTHERE.ELF$" "$OUT/boot-3.log.text" || fail "3 typed: stage 2 did not say it cannot open the missing kernel"

boot 4 "e 2 spc d e b u g ret" "^  memory map"
grep -q "^Edit which? 1-3$" "$OUT/boot-4.log.text" || fail "e typed: the loader did not ask which entry to edit"
grep -q "^  booting Recovery$" "$OUT/boot-4.log.text" || fail "e 2 typed: the recovery entry did not boot after its edit"
grep -q "^  command line   recovery debug$" "$OUT/boot-4.log.text" || fail "e 2 typed: the kernel did not get the edited command line, recovery debug"

# No menu.cfg: as before - no menu, no wait, the kernel with no line.
rm "$OUT/iso/kernel/menu.cfg"
"$MKISO" -b stage1.bin -e efiboot.img -o "$OUT/menu.iso" "$OUT/iso"
boot 5 "" "^  memory map"
grep -q "^  memory map" "$OUT/boot-5.log.text" || fail "with no menu.cfg the kernel did not start"
grep -qE "^Choose 1-|^  booting " "$OUT/boot-5.log.text" && fail "with no menu.cfg a menu was said"
grep -q "command line" "$OUT/boot-5.log.text" && fail "with no menu.cfg the kernel got a command line"

echo "the BIOS boot menu: listed, the first entry after its timeout, a number chose another with its command line, a missing kernel said so, a command line edited before booting; no menu.cfg, no menu"
