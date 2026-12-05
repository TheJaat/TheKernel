#!/bin/sh
# uefi-menu-test.sh - the UEFI loader's boot menu (TheTaaJ K133, journal
# entry 256): an ESP with \kernel\menu.cfg, booted three times.
#
#   usage: uefi-menu-test.sh ISO_DIR BUILD_DIR OVMF
#
# ISO_DIR is iso64's directory (stage1, stage2, the kernel, efiboot.img).
# Its ESP is copied, given a menu of three entries - the kernel, the
# kernel with the command line "recovery", and a kernel that is not
# there - and booted:
#   1. no key: after the timeout the first entry boots, no command line;
#   2. "2" typed at the menu: the kernel says its command line, recovery;
#   3. "3" typed: the loader says it cannot read the missing kernel;
#   4. "e", "2", " debug", Enter (K133's editing): the recovery entry
#      boots with the command line "recovery debug".
# Each boot stops once the kernel has said its command line (or not),
# long before the system is up: the menu is what is tested. QEMU is
# run here, not by qemu-boot.sh, which types only once the kernel's
# keyboard driver is ready - far too late for a menu in the firmware.

set -eu
# TheTaaJ's own ISO writer (J24, tools/mkiso): MKISO from the Makefile.
MKISO=${MKISO:-$(cd "$(dirname "$0")/../../.." && pwd)/tools/mkiso/target/release/mkiso}
ISO_DIR=$1
BUILD=$2
OVMF=$3
HERE=$(cd "$(dirname "$0")" && pwd)
OUT=$BUILD/uefi-menu64
fail() { echo "FAIL: $1 (logs: $OUT/boot-*.log)"; exit 1; }

rm -rf "$OUT"
mkdir -p "$OUT/iso"
cp -r "$ISO_DIR"/. "$OUT/iso/"
printf '# the boot menu test (uefi-menu-test.sh)\ntimeout 1\nentry TheTaaJ | \\kernel\\kernel.elf |\nentry Recovery | \\kernel\\kernel.elf | recovery\nentry Missing | \\kernel\\nothere.elf |\n' > "$OUT/menu.cfg"
mcopy -o -i "$OUT/iso/efiboot.img" "$OUT/menu.cfg" ::/kernel/menu.cfg
"$MKISO" -b stage1.bin -e efiboot.img -o "$OUT/menu.iso" "$OUT/iso"

# boot N KEYS UNTIL: boots, types KEYS (QEMU key names, a short pause
# after each; or "") once the menu is up, and stops when the log has
# UNTIL - 120 s at most.
boot() {
    log=$OUT/boot-$1.log
    monitor=$OUT/boot-$1.monitor
    # Its .text too: a check must never read the last run's boot.
    rm -f "$log" "$log.text" "$monitor"
    "$HERE/boot-slots.sh" 1 qemu-system-x86_64 -accel "${TAAJ_ACCEL:-tcg}" -m 512M -smp 1 -bios "$OVMF" \
        -cdrom "$OUT/menu.iso" -boot d -display none -serial "file:$log" \
        -monitor "unix:$monitor,server,nowait" > "$OUT/boot-$1.qemu" 2>&1 &
    qemu=$!
    # The 120 s start when QEMU does - its serial file appears then:
    # boot-slots.sh may first wait for a free slot, which under make
    # test64's load took all of them (ab-test-slots, the night test of
    # 2026-12-01: "cannot open build/uefi-menu64/boot-1.log").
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

boot 1 "" "memory map"
grep -q "^  1. TheTaaJ$" "$OUT/boot-1.log.text" || fail "the menu did not list its first entry"
grep -q "^  2. Recovery (recovery)$" "$OUT/boot-1.log.text" || fail "the menu did not list the recovery entry with its command line"
grep -q "^  booting TheTaaJ$" "$OUT/boot-1.log.text" || fail "with no key, the first entry did not boot"
grep -q "command line" "$OUT/boot-1.log.text" && fail "the first entry has no command line, but the kernel got one"

boot 2 2 "memory map"
grep -q "^  booting Recovery$" "$OUT/boot-2.log.text" || fail "2 typed: the recovery entry did not boot"
grep -q "^  command line   recovery$" "$OUT/boot-2.log.text" || fail "2 typed: the kernel did not get the command line recovery"

boot 3 3 "cannot read"
grep -q 'cannot read \\kernel\\nothere.elf' "$OUT/boot-3.log.text" || fail "3 typed: the loader did not say it cannot read the missing kernel"

boot 4 "e 2 spc d e b u g ret" "memory map"
grep -q "^Edit which? 1-3$" "$OUT/boot-4.log.text" || fail "e typed: the loader did not ask which entry to edit"
grep -q "^  booting Recovery$" "$OUT/boot-4.log.text" || fail "e 2 typed: the recovery entry did not boot after its edit"
grep -q "^  command line   recovery debug$" "$OUT/boot-4.log.text" || fail "e 2 typed: the kernel did not get the edited command line, recovery debug"

echo "the UEFI boot menu: listed, the first entry after its timeout, a number chose another with its command line, a missing kernel said so, a command line edited before booting"
