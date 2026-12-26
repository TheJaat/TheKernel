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
#      boots with the command line "recovery debug";
#   5-11. the line editor's keys (k133-keys-test-1): Ctrl+W, Escape,
#      Ctrl+A/E, Left with Ctrl+K and Ctrl+U, Home, End and Delete, each
#      on "recovery", and the line the kernel got checked;
#   12. a key that is no choice stops the countdown: "2" two seconds
#      later still chooses; 13. Enter boots the first entry.
#   14. (k133-k106-1) menu.cfg's `columns 100`: the console set to its
#      100-column mode (OVMF's 800 x 600 one), the edited line's field
#      83 cells - to the next-to-last column - not the 143 of the console's own 160 columns (OVMF at 1280 x 800).
#      (k133-k106-2) Written `columns  100`, two spaces; after the menu
#      the console's own mode put back (as wide as boot 4's) and the kernel given
#      the framebuffer boot 1's was; an Escape in an entry's name listed
#      as "?", not sent to the terminal.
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
                # "pause": 2 s with no key - longer than the menu's
                # timeout (k133-keys-test-1), so a countdown not stopped
                # would have booted the first entry meanwhile.
                if [ "$key" = pause ]; then
                    sleep 2
                    continue
                fi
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

# The line editor's keys (k133-keys-test-1; the editor is menu-edit-1's
# and menu-edit-2's, lineedit.h): each boot edits the recovery entry's
# "recovery" with keys as QEMU's PS/2 keyboard sends them, so OVMF's
# delivery of each - Ctrl+letter as 0x01-0x1A, Escape, the arrows, Home
# and End - is proven end to end, and checks the line the kernel got.
# edited N KEYS LINE WHAT: boot N, "e 2", KEYS, Enter; the kernel's line.
edited() {
    boot "$1" "e 2 $2 ret" "memory map"
    grep -q "^  booting Recovery$" "$OUT/boot-$1.log.text" || fail "$4: the recovery entry did not boot after its edit"
    grep -q "^  command line   $3$" "$OUT/boot-$1.log.text" \
        || fail "$4: the kernel's command line is \"$(sed -n 's/^  command line   //p' "$OUT/boot-$1.log.text" | head -1)\", not \"$3\""
}
grep -q "^  Enter boots, Esc undoes all, Ctrl+A/E home/end, Ctrl+U/K/W del start/end/word$" "$OUT/boot-4.log.text" \
    || fail "e 2 typed: the editor's help line was not said"
edited 5 "ctrl-w q u i e t" "quiet" "Ctrl+W (the word before the cursor), then typed"
edited 6 "spc d e b u g esc spc x" "recovery x" "Escape (the line given back as it was), then typed"
edited 7 "ctrl-a s a f e spc ctrl-e spc o n e" "safe recovery one" "Ctrl+A (home), typed, Ctrl+E (end), typed"
edited 8 "left left left left ctrl-k" "reco" "four Left, then Ctrl+K (to the end)"
edited 9 "left left ctrl-u" "ry" "two Left, then Ctrl+U (to the start)"
edited 10 "home x end z left delete" "xrecovery" "Home, typed, End, typed, Left, Delete (the z after the cursor, not the y before it)"
# Ctrl+U at the end empties the line: the kernel is given none at all.
boot 11 "e 2 ctrl-u ret" "memory map"
grep -q "^  booting Recovery$" "$OUT/boot-11.log.text" || fail "Ctrl+U: the recovery entry did not boot"
# (The editor's own prompt says "command line:"; the kernel says "command line   ...".)
grep -q "^  command line   " "$OUT/boot-11.log.text" && fail "Ctrl+U emptied the line, but the kernel got one: $(grep '^  command line   ' "$OUT/boot-11.log.text" | head -1)"

# A key that is no choice stops the countdown: 2 s later, longer than the
# timeout, "2" still chooses (the first entry would have booted after 1 s).
boot 12 "spc pause 2" "memory map"
grep -q "^  booting Recovery$" "$OUT/boot-12.log.text" || fail "a key that is no choice did not stop the countdown: $(grep '^  booting ' "$OUT/boot-12.log.text" | head -1)"
# Enter boots the first entry at once.
boot 13 "spc pause ret" "memory map"
grep -q "^  booting TheTaaJ$" "$OUT/boot-13.log.text" || fail "Enter did not boot the first entry"

# A console not 80 wide (k133-k106-1): `columns 100` sets OVMF's mode of
# 100 columns, and the editor's field is then 83 cells (100, less the
# prompt's 16 and the last column) - "recovery debug" and 69 spaces
# before the cursor's steps back, where the console's own 160 columns give 129 (boot 4).
printf '# the boot menu test, 100 columns (uefi-menu-test.sh)\ntimeout 1\ncolumns  100\nentry TheTaaJ | \\kernel\\kernel.elf |\nentry Recovery | \\kernel\\kernel.elf | recovery\nentry Missing\033[2J | \\kernel\\nothere.elf |\n' > "$OUT/menu.cfg"
mcopy -o -i "$OUT/iso/efiboot.img" "$OUT/menu.cfg" ::/kernel/menu.cfg
"$MKISO" -b stage1.bin -e efiboot.img -o "$OUT/menu.iso" "$OUT/iso"
boot 14 "e 2 spc d e b u g ret" "memory map"
grep -q "no console mode 100 columns wide" "$OUT/boot-14.log.text" && fail "columns 100: the firmware has no 100-column mode (the test's premise)"
grep -aq "  command line: recovery debug$(printf '%69s')$(printf '\b')" "$OUT/boot-14.log.text" \
    || fail "columns 100: the field not 83 cells wide"
grep -q "^  command line   recovery debug$" "$OUT/boot-14.log.text" || fail "columns 100: the kernel did not get the edited line"
# k133-k106-2: the console's mode put back after the menu, the kernel's
# framebuffer the one it had with no `columns` (boot 1), and menu.cfg's
# Escape listed as "?" (not anchored at ^: OVMF's terminal starts the
# line after a mode set with its own sequences).
# The console's own width: boot 4's field, which runs to the next-to-last
# column (OVMF's console here: 160 columns, its 1280 x 800 mode).
own=$(grep -a -o "  command line: recovery debug *$(printf '\b')" "$OUT/boot-4.log" | head -1 | tr -d '\b' | awk '{ print length($0) + 1 }')
[ -n "$own" ] && [ "$own" != 100 ] || fail "columns 100: the console's own width not found in boot 4 ($own)"
grep -q "  the console's mode put back: $own columns$" "$OUT/boot-14.log.text" \
    || fail "columns 100: the console's own $own-column mode not put back after the menu: $(grep -o "the console's mode put back.*" "$OUT/boot-14.log.text" | head -1)"
grep -q "could not be put back" "$OUT/boot-14.log.text" && fail "columns 100: $(grep 'could not be put back' "$OUT/boot-14.log.text" | head -1)"
fb1=$(grep -o "framebuffer [0-9]*x[0-9]*" "$OUT/boot-1.log.text" | head -1)
fb14=$(grep -o "framebuffer [0-9]*x[0-9]*" "$OUT/boot-14.log.text" | head -1)
[ -n "$fb1" ] && [ "$fb1" = "$fb14" ] || fail "columns 100: the kernel's $fb14, not boot 1's $fb1"
grep -q "  3\. Missing?\[2J$" "$OUT/boot-14.log.text" || fail "columns 100: the Escape in an entry's name not listed as ?"
grep -aq "Missing$(printf '\033')" "$OUT/boot-14.log" && fail "columns 100: menu.cfg's Escape sent to the terminal"

echo "the UEFI boot menu: listed, the first entry after its timeout, a number chose another with its command line, a missing kernel said so, a command line edited before booting; the editor's keys - Ctrl+W, Escape, Ctrl+A/E, Left with Ctrl+K and Ctrl+U, Home, End and Delete - each gave the kernel the line expected; a key that is no choice stopped the countdown, and Enter chose the first entry; on a 100-column console (written with two spaces) the line's field was 83 cells, the console's mode and the framebuffer put back after, an Escape in a name listed as ?"
