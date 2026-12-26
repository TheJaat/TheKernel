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
#   6-9. (k133-keys-test-1) "e 1" and a line typed into the first
#      entry's empty one; "e 2", ten Backspaces (past the start) and
#      "safe"; a key that is no choice, then "2" after 2 s - the countdown
#      stopped; the same, then Enter - the first entry.
#   10-17. (k133-k106-1) the editor's keys, now lineedit.h's as in the
#      UEFI loader: uefi-menu-test.sh's boots 5-11 word for word (Ctrl+W,
#      Escape, Ctrl+A/E, Left with Ctrl+K and Ctrl+U, Home, End and
#      Delete, an emptied line) and the help line; then a CD whose
#      menu.cfg says `columns 40`: the menu's lines wrapped at their
#      words to 40 columns, the field 23 cells, a line longer than it
#      edited through its window, and the kernel given it whole.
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

# More of the menu's keys (k133-keys-test-1), through int 16h:
# the first entry's empty line edited; Backspace taken past the line's
# start (nothing to take: the keys after it still go in); a key that is
# no choice stops the countdown - "2" two seconds later, longer than the
# timeout, still chooses; Enter then boots the first entry.
boot 6 "e 1 r e c o v e r y ret" "^  memory map"
grep -q "^  booting TheTaaJ$" "$OUT/boot-6.log.text" || fail "e 1 typed: the first entry did not boot after its edit"
grep -q "^  command line   recovery$" "$OUT/boot-6.log.text" || fail "e 1 typed: the kernel did not get the line typed, recovery"
boot 7 "e 2 backspace backspace backspace backspace backspace backspace backspace backspace backspace backspace s a f e ret" "^  memory map"
grep -q "^  booting Recovery$" "$OUT/boot-7.log.text" || fail "e 2 and Backspace: the recovery entry did not boot after its edit"
grep -q "^  command line   safe$" "$OUT/boot-7.log.text" \
    || fail "e 2, ten Backspaces, safe: the kernel's line is \"$(sed -n 's/^  command line   //p' "$OUT/boot-7.log.text" | head -1)\", not safe"
boot 8 "spc pause 2" "^  memory map"
grep -q "^  booting Recovery$" "$OUT/boot-8.log.text" || fail "a key that is no choice did not stop the countdown: $(grep '^  booting ' "$OUT/boot-8.log.text" | head -1)"
boot 9 "spc pause ret" "^  memory map"
grep -q "^  booting TheTaaJ$" "$OUT/boot-9.log.text" || fail "Enter did not boot the first entry"

# The editor's keys (k133-k106-1: the BIOS menu on lineedit.h): int 16h
# gives Ctrl+letter as 0x01-0x1A, Escape as 0x1B, the arrows, Home, End
# and Delete as scan codes - each booted and the kernel's line checked,
# as uefi-menu-test.sh's boots 5-11 do for OVMF's keys.
# edited N KEYS LINE WHAT: boot N, "e 2", KEYS, Enter; the kernel's line.
edited() {
    boot "$1" "e 2 $2 ret" "^  memory map"
    grep -q "^  booting Recovery$" "$OUT/boot-$1.log.text" || fail "$4: the recovery entry did not boot after its edit"
    grep -q "^  command line   $3$" "$OUT/boot-$1.log.text" \
        || fail "$4: the kernel's command line is \"$(sed -n 's/^  command line   //p' "$OUT/boot-$1.log.text" | head -1)\", not \"$3\""
}
grep -q "^  Enter boots, Esc undoes all, Ctrl+A/E home/end, Ctrl+U/K/W del start/end/word$" "$OUT/boot-4.log.text" \
    || fail "e 2 typed: the editor's help line was not said"
edited 10 "ctrl-w q u i e t" "quiet" "Ctrl+W (the word before the cursor), then typed"
edited 11 "spc d e b u g esc spc x" "recovery x" "Escape (the line given back as it was), then typed"
edited 12 "ctrl-a s a f e spc ctrl-e spc o n e" "safe recovery one" "Ctrl+A (home), typed, Ctrl+E (end), typed"
edited 13 "left left left left ctrl-k" "reco" "four Left, then Ctrl+K (to the end)"
edited 14 "left left ctrl-u" "ry" "two Left, then Ctrl+U (to the start)"
edited 15 "home x end z left delete" "xrecovery" "Home, typed, End, typed, Left, Delete (the z after the cursor, not the y before it)"
boot 16 "e 2 ctrl-u ret" "^  memory map"
grep -q "^  booting Recovery$" "$OUT/boot-16.log.text" || fail "Ctrl+U: the recovery entry did not boot"
grep -q "^  command line   " "$OUT/boot-16.log.text" && fail "Ctrl+U emptied the line, but the kernel got one: $(grep '^  command line   ' "$OUT/boot-16.log.text" | head -1)"

# A console 40 columns wide (menu.cfg's `columns 40`: VGA text mode 1,
# k133-k106-1). The serial port gets what the screen does, so the log
# shows the layout: the prompt wrapped at a word, the help in three rows,
# no row past 39 cells, the field 23 cells - a line of 30 bytes shown
# through its window, its end - and the kernel given the whole line.
# (k133-k106-2: written `columns  40`, two spaces, and an Escape in the
# third entry's name, listed as "?" and never sent on.)
printf '# the BIOS boot menu test, 40 columns (bios-menu-test.sh)\ntimeout 1\ncolumns  40\nentry TheTaaJ | \\kernel\\kernel.elf |\nentry Recovery | \\kernel\\kernel.elf | recovery\nentry Missing\033[2J | \\kernel\\nothere.elf |\n' > "$OUT/iso/kernel/menu.cfg"
"$MKISO" -b stage1.bin -e efiboot.img -o "$OUT/menu.iso" "$OUT/iso"
boot 17 "e 2 spc a s l r equal o f f spc m o r e spc o p t i o n s ret" "^  memory map"
grep -q "^Choose 1-3, Enter for 1, e to edit one;$" "$OUT/boot-17.log.text" && grep -q "^1 boots in 1 s$" "$OUT/boot-17.log.text" \
    || fail "columns 40: the prompt not wrapped at a word to 40 columns"
grep -q "^  Enter boots, Esc undoes all, Ctrl+A/E$" "$OUT/boot-17.log.text" && grep -q "^  home/end, Ctrl+U/K/W del$" "$OUT/boot-17.log.text" \
    && grep -q "^  start/end/word$" "$OUT/boot-17.log.text" || fail "columns 40: the help not wrapped at its words to 40 columns"
# The menu's rows, from its first entry to "booting", as a 40-column
# screen would show them (the raw log: "\r" to a row's start, "\b" one
# left): never a cell in the last column.
sed -n '/^  1\. TheTaaJ/,/^  booting /p' "$OUT/boot-17.log" > "$OUT/boot-17.menu"
grep -q "booting" "$OUT/boot-17.menu" || fail "columns 40: no menu found in the log"
awk '{ col = 0; n = split($0, c, ""); for (i = 1; i <= n; i++) { if (c[i] == "\r") col = 0; else if (c[i] == "\b") { if (col > 0) col-- } else if (++col > 39) { print; exit 1 } } }' "$OUT/boot-17.menu" > "$OUT/boot-17.wide" \
    || fail "columns 40: a row wider than 39 cells: $(tr -d '\r\b' < "$OUT/boot-17.wide" | cut -c1-100)"
grep -aq "  command line:  aslr=off more options $(printf '\b')" "$OUT/boot-17.log.text" \
    || fail "columns 40: the field not 23 cells showing the line's end"
grep -q "^  booting Recovery$" "$OUT/boot-17.log.text" || fail "columns 40: the recovery entry did not boot after its edit"
grep -q "^  3\. Missing?\[2J$" "$OUT/boot-17.log.text" || fail "columns 40: the Escape in an entry's name not listed as ?"
grep -aq "$(printf '\033')" "$OUT/boot-17.menu" && fail "columns 40: menu.cfg's Escape sent on"
grep -q "^  command line   recovery aslr=off more options$" "$OUT/boot-17.log.text" \
    || fail "columns 40: the kernel's line is \"$(sed -n 's/^  command line   //p' "$OUT/boot-17.log.text" | head -1)\", not the line edited"

# No menu.cfg: as before - no menu, no wait, the kernel with no line.
rm "$OUT/iso/kernel/menu.cfg"
"$MKISO" -b stage1.bin -e efiboot.img -o "$OUT/menu.iso" "$OUT/iso"
boot 5 "" "^  memory map"
grep -q "^  memory map" "$OUT/boot-5.log.text" || fail "with no menu.cfg the kernel did not start"
grep -qE "^Choose 1-|^  booting " "$OUT/boot-5.log.text" && fail "with no menu.cfg a menu was said"
grep -q "command line" "$OUT/boot-5.log.text" && fail "with no menu.cfg the kernel got a command line"

echo "the BIOS boot menu: listed, the first entry after its timeout, a number chose another with its command line, a missing kernel said so, a command line edited before booting (an empty one typed into, Backspace past its start); a key that is no choice stopped the countdown, Enter chose the first entry; the editor's keys - Ctrl+W, Escape, Ctrl+A/E, Left with Ctrl+K and Ctrl+U, Home, End and Delete - each gave the kernel the line expected; on 40 columns (written with two spaces) the menu wrapped and the line edited through a 23-cell field, an Escape in a name listed as ?; no menu.cfg, no menu"
