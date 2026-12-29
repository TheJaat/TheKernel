#!/bin/sh
# suspend-test.sh ISO DISK LOG TOOL WDAT_TOOL - suspend to RAM (K18, suspend-1).
#
# QEMU's PC offers ACPI S3 when asked (`-global PIIX4_PM.disable_s3=0`;
# q35's is ICH9-LPC's): its DSDT then has \_S3, and the monitor's
# `system_wakeup` wakes the machine through the firmware, which jumps to
# the FACS's waking vector. Boots 1 and 2 have one CPU; boot 3 four,
# the other three parked before the sleep and started again after it
# (suspend-2).
#   boot 1: `suspend` typed in the shell, with an SSDT (TOOL's
#           --device-power) whose device has _PS0/_PS3/_PSW and a wake
#           GPE, and a lid with one (devpower-2). Before: `uptime`, a file
#           written. Asleep (QEMU says "suspended"), three seconds, then
#           woken. After: the shell answers, `uptime` has gone on by at
#           least the time asleep (never backwards), the file written
#           before is read, a new one written and read (the disk driver
#           restarted), and the network answers a ping (its card's
#           driver restarted, DHCP again);
#   boot 2: a lid (TOOL: tools/fake-ssdt.py) that closes after 10
#           readings, the setting left at its default - suspend: the
#           close suspends the machine, the wake brings it back, and
#           the shell answers;
#   boot 3: 4 CPUs (suspend-2): `suspend` again; the 3 others parked and
#           started again (the kernel says so), `uptime` on 4 CPUs and
#           gone on, threadcheck's threads on every CPU pass, a file is
#           written and read, and the network answers. A program that
#           holds the suspend and answers too late (`powerwatch 2 hold
#           5000`, suspend-3) delays it by the wait, no more - set
#           to 1 s first with `setting set power.suspend-wait 1000`
#           (suspend-wait-1), so the log proves the setting was read.
#   boot 4: q35 with a watchdog described by the firmware (WDAT_TOOL:
#           tools/fake-wdat.py; watchdog-wdat-1). Its control register
#           is read from outside: running before the sleep, held in it,
#           running after. Read, and not waited for: QEMU's TCO stands
#           still in S3 whatever the kernel does, so a machine that
#           slept past the 24 s proved nothing (a kernel that did not
#           hold it passed). And the lock before the sleep (power-watch-1):
#           a passphrase chosen first (Ctrl+Alt+Delete, L, twice) and
#           the screen unlocked; then `suspend`: the display, holding
#           every suspend, locks and draws the lock before it says READY,
#           and only then the machine sleeps; after the wake the display
#           started again comes back locked, the keys typed go to the
#           lock and never to the shell, and after the passphrase the
#           shell answers.
# Boot 1: no passphrase chosen and nobody logged in - nothing could
# unlock a lock - so the display says it sleeps unlocked, and is still
# ready before the sleep (power-watch-1: the display watches power).
# Boot 1 also runs `powerwatch 3 hold 100` (suspend-3, K158): waited
# for, it answers, and is told the wake.
# TCG or KVM alike; every wait is bounded (qemu-boot.sh's steps).
set -u
ISO=$1
DISK=$2
LOG=$3
TOOL=$4
WDAT_TOOL=$5
HERE=$(cd "$(dirname "$0")" && pwd)

fail() {
    echo "FAIL: $1 (logs: $LOG.1, $LOG.2, $LOG.3)"
    exit 1
}
text() { tr -d '\r\f' < "$1"; }
has() { text "$1" | grep -aEq "$2" || fail "$3"; }
keys() { python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"; }

[ -f "$DISK" ] || fail "no test disk at $DISK"
python3 -I "$TOOL" "$LOG.lid.aml" --lid-closes-after 10 || fail "the lid SSDT could not be made"
python3 -I "$TOOL" "$LOG.power.aml" --device-power 1 || fail "the device power SSDT could not be made"
S3="-global PIIX4_PM.disable_s3=0 -global ICH9-LPC.disable_s3=0"

# After the wake init starts the display and the terminal again for the
# screen (it asks the screen of the driver again): keys typed before the
# terminal's new window is up are lost - "ptime" for "uptime"
# (keyd-lock-1's sixth review). Every boot waits for both, then a second:
# boot 1 too since spawn-fast-1, where it lost the "u" in two runs of
# three on a busy host (the keys came while the terminal was being
# started again; the boot's own lines came in the same order as in a
# run that passed).
SCREEN_BACK="next~~:the,display,and,the,terminal,start,again,on,it next~~:[term],console pause"

echo "Booting, suspending from the shell (log: $LOG.1)..."
STEPS="see~~:this,machine,is $(keys 'uptime') ret ~ $(keys 'echo before-sleep > before.txt') ret ~ $(keys 'powerwatch 3 hold 100 &') ret ~"
STEPS="$STEPS $(keys 'suspend') ret asleep !system_wakeup see~~:suspend:,slept"
STEPS="$STEPS $SCREEN_BACK $(keys 'uptime') ret ~ $(keys 'cat before.txt') ret ~ $(keys 'echo after-the-wake > after.txt') ret ~ $(keys 'cat after.txt') ret ~"
STEPS="$STEPS $(keys 'ping 10.0.2.2 2') ret ~~ !screendump,$LOG.1.wake.ppm $(keys 'poweroff') ret ~~"
DISK=$DISK SMP=1 KEYS="$STEPS" QEMU_ARGS="$S3 -acpitable file=$LOG.power.aml -netdev user,id=n0 -device virtio-net-pci,netdev=n0" \
    "$HERE/qemu-boot.sh" "$ISO" "$LOG.1" 240 > /dev/null 2> "$LOG.1.err"
has "$LOG.1" '^\[power\] suspend: S3 is sleep type [0-9]+/[0-9]+ \(\\_S3\)$' "power did not find S3 (\\_S3 and the kernel's handle)"
has "$LOG.1" '^\[acpi\] suspend: to S3 ' "the kernel did not start the sleep"
# devpower-2: the fake SSDT's device (_PS0/_PS3/_PSW, wake GPE 0x0e)
# and lid (wake GPE 0x0d): to D3 and armed before, to D0 after.
has "$LOG.1" '^\[power\] ACPI: 2 devices with power methods or a wake GPE; waking from S3 by GPE \[d, e\]$' "power did not find the devices' power methods and wake GPEs"
has "$LOG.1" '^\[power\] suspend: before the sleep, 2 device power methods run$' "the devices were not put to D3 and told to wake"
has "$LOG.1" '^\[power\] suspend: 2 of 2 wake GPEs enabled$' "the wake GPEs were not enabled"
has "$LOG.1" '^\[power\] suspend: after the wake, 2 device power methods run$' "the devices were not brought back to D0"
has "$LOG.1" '^\[acpi\] suspend: awake after [0-9]+ s' "the machine did not come back through the waking vector"
# s3-msrs-1: every CPU's MSRs (EFER, STAR, LSTAR, FMASK, GS_BASE, PAT,
# APIC_BASE, and SPEC_CTRL where the CPU has it) read back as before the
# sleep - SPEC_CTRL put back by the wake itself, the rest by their paths.
has "$LOG.1" '^\[acpi\] suspend: every CPU.s MSRs as before the sleep \(EFER, STAR, LSTAR, FMASK, GS_BASE, PAT, APIC_BASE' "a CPU's MSRs were not all put back after the wake"
has "$LOG.1" '^\[power\] suspend: ACPI mode, the button, [0-9]+ GPEs and the EC put back$' "power did not put its registers back"
# The disk's driver, by its program's name (disk.service: `program
# $disk` - blk for QEMU's virtio disk), never the word "disk" itself.
has "$LOG.1" '^\[init\] woke from S3: restarted after the resume:.* (blk|ahci|nvme|disk)( |$)' "init did not restart the disk's driver"
# No end of line after "back": init's line about the screen can land
# right after it, the two programs' lines in one (keyd-lock-1's sixth
# review).
has "$LOG.1" 'suspend: slept [0-9]+ s, and back' "the shell's suspend got no answer"
# suspend-screen-1: the services restarted after the wake are init's
# again, not given up - so the poweroff at the end stops them: the file
# service (told to finish first) and the disk's driver, after the wake.
woke_line=$(text "$LOG.1" | grep -aEn '\[init\] woke from S3: restarted after the resume:' | head -1 | cut -d: -f1)
[ -n "$woke_line" ] || fail "init did not say what it restarted after the wake"
for restarted in fs blk; do
    stopped_line=$(text "$LOG.1" | grep -an "^\[init\] stopped $restarted\( \|$\)" | tail -1 | cut -d: -f1)
    [ -n "$stopped_line" ] && [ "$stopped_line" -gt "$woke_line" ] \
        || fail "init did not stop $restarted at the poweroff after the wake (left given up by the restart)"
done
# The screen after the wake (screen-after-wake-1, K158): QEMU's standard
# VGA (bochs, qemu-boot.sh's -vga std) forgets its mode at the wake, a
# reset. init asks the started-again bochs for the screen it had, bochs
# sets it, and the display and the terminal start again on it. Matched
# anywhere in a line: a typed echo may share it.
size=$(text "$LOG.1" | sed -n 's/.*\[init\] after the wake: the screen (\([0-9]*x[0-9]*\)) asked of bochs again$/\1/p' | head -1)
[ -n "$size" ] || fail "init did not ask bochs for the screen after the wake"
woke_at=$(text "$LOG.1" | grep -aEn '\[init\] woke from S3: restarted after the resume:.* bochs( |$)' | head -1 | cut -d: -f1)
[ -n "$woke_at" ] || fail "init did not restart bochs after the wake"
set_at=$(text "$LOG.1" | grep -an "\\[bochs\\] the screen is now $size\$" | tail -1 | cut -d: -f1)
[ -n "$set_at" ] && [ "$set_at" -gt "$woke_at" ] || fail "bochs did not set the screen ($size) again after the wake"
has "$LOG.1" "\\[init\\] the screen is now $size: the display and the terminal start again on it\$" "the display and the terminal were not started again on the screen after the wake"
# And it shows: QEMU's screen is that mode (its text mode, 720x400,
# if nothing set one), and not one colour.
[ -f "$LOG.1.wake.ppm" ] || fail "no screen dump after the wake"
python3 -I -c '
import sys
import re
data = open(sys.argv[1], "rb").read()
header = re.match(rb"P6\s+(\d+)\s+(\d+)\s+255\s", data)
if not header:
    sys.exit("the screen dump is not a binary PPM")
size = "%sx%s" % (header[1].decode(), header[2].decode())
if size != sys.argv[2]:
    sys.exit("the screen after the wake is %s, not %s" % (size, sys.argv[2]))
pixels = data[header.end():]
if len(set(pixels[i:i + 3] for i in range(0, len(pixels), 3))) < 2:
    sys.exit("the screen after the wake is one colour")
' "$LOG.1.wake.ppm" "$size" || fail "the screen after the wake is not the one before it"
has "$LOG.1" '^before-sleep$' "the file written before the sleep was not read after it"
has "$LOG.1" '^after-the-wake$' "a file could not be written and read after the wake"
has "$LOG.1" 'bytes from 10\.0\.2\.2: seq=' "the network did not answer after the wake"
# suspend-3 (K158): `powerwatch 3 hold 100`, started before, asked to be
# waited for: told the lid, then that a suspend was coming; it answered
# after 100 ms, and power waited for it; then told it was back.
# Counts, not "1 of 1": other services may hold too (the file service,
# TheJat-WSL's fs-suspend-1: "2 of 2") - every holder ready, whichever.
text "$LOG.1" | grep -aE '^\[power\] suspend: [0-9]+ of [0-9]+ holders ready$' | awk '$3 == $5 && $3 > 0 { ok = 1 } END { exit !ok }' \
    || fail "power did not wait for the program that held"
has "$LOG.1" 'powerwatch: suspending to RAM \(suspending 0\)$' "powerwatch was not told of the suspend"
has "$LOG.1" 'powerwatch: ready after 100 ms$' "powerwatch did not answer"
has "$LOG.1" 'powerwatch: suspend: slept [0-9]+ s, and back \(woke 1\)$' "powerwatch was not told of the wake"
# power-watch-1: the display watches power on its own names and holds
# the suspend; with nothing to lock with it says so, and is ready
# before the sleep.
has "$LOG.1" '^\[display\] watching power: the panel.s battery, and each suspend held until the lock is drawn$' "the display did not watch power"
has "$LOG.1" '^\[display\] the machine sleeps unlocked: no passphrase chosen and no session.s password to check$' "the display did not say the machine sleeps unlocked"
ready_at=$(text "$LOG.1" | grep -an '^\[display\] ready for the machine to sleep$' | head -1 | cut -d: -f1)
s3_at=$(text "$LOG.1" | grep -an '^\[acpi\] suspend: to S3 ' | head -1 | cut -d: -f1)
[ -n "$ready_at" ] && [ -n "$s3_at" ] && [ "$ready_at" -lt "$s3_at" ] || fail "the display was not ready before the sleep"
# The clock: the second uptime at least 3 s (the time asleep) past the first.
text "$LOG.1" | grep -aoE '^up [0-9]+\.[0-9]+ s' | awk '{ print $2 }' > "$LOG.1.uptimes"
[ "$(wc -l < "$LOG.1.uptimes")" -ge 2 ] || fail "uptime did not answer before and after"
awk 'NR == 1 { a = $1 } NR == 2 { b = $1 } END { exit !(b >= a + 3) }' "$LOG.1.uptimes" \
    || fail "the clock did not go on across the sleep ($(tr '\n' ' ' < "$LOG.1.uptimes"))"


echo "Booting with a lid that closes, its setting suspend (log: $LOG.2)..."
STEPS="see~~:LID0:,open asleep !system_wakeup see~~:suspend:,slept $SCREEN_BACK $(keys 'uptime') ret ~ $(keys 'poweroff') ret ~~"
DISK=$DISK SMP=1 KEYS="$STEPS" QEMU_ARGS="$S3 -acpitable file=$LOG.lid.aml" \
    "$HERE/qemu-boot.sh" "$ISO" "$LOG.2" 240 > /dev/null 2> "$LOG.2.err"
has "$LOG.2" '^\[power\] lid \\_SB_\.LID0: open; on close: suspend - the machine is suspended to RAM \(ACPI S3\)$' "the lid's default was not suspend on a machine that has S3"
has "$LOG.2" '^\[power\] lid \\_SB_\.LID0: closed; on close: suspend' "the close was not seen"
has "$LOG.2" '^\[acpi\] suspend: awake after [0-9]+ s' "the lid's close did not suspend the machine, or it did not wake"
has "$LOG.2" '^up [0-9]+\.[0-9]+ s' "the shell did not answer after the wake"

echo "Booting with 4 CPUs, suspending from the shell (log: $LOG.3)..."
# suspend-wait-1: the holders' wait set to 1 s first (`power.suspend-wait`),
# so the check below proves power read the setting - not the built-in 2 s.
# It stays set on this disk for boot 4, which has no stuck holder.
STEPS="see~~:this,machine,is $(keys 'uptime') ret ~ $(keys 'setting set power.suspend-wait 1000') ret ~ $(keys 'powerwatch 2 hold 5000 &') ret ~ $(keys 'suspend') ret asleep !system_wakeup see~~:suspend:,slept $SCREEN_BACK"
STEPS="$STEPS $(keys 'uptime') ret ~ $(keys 'threadcheck') ret ~~ $(keys 'echo after-the-wake > after4.txt') ret ~ $(keys 'cat after4.txt') ret ~"
STEPS="$STEPS $(keys 'ping 10.0.2.2 2') ret ~~ $(keys 'poweroff') ret ~~"
DISK=$DISK SMP=4 KEYS="$STEPS" QEMU_ARGS="$S3 -netdev user,id=n0 -device virtio-net-pci,netdev=n0" \
    "$HERE/qemu-boot.sh" "$ISO" "$LOG.3" 300 > /dev/null 2> "$LOG.3.err"
has "$LOG.3" '^\[acpi\] suspend: awake after [0-9]+ s' "4 CPUs: the machine did not come back"
has "$LOG.3" '^\[acpi\] suspend: 3 of 3 other CPUs parked and started again$' "4 CPUs: the other CPUs were not all parked and started again"
has "$LOG.3" '^\[acpi\] suspend: every CPU.s MSRs as before the sleep \(' "4 CPUs: a CPU's MSRs were not all put back after the wake (s3-msrs-1)"
has "$LOG.3" '^\[power\] suspend: power\.suspend-wait - holders waited for 1000 ms at most$' "4 CPUs: power did not take the changed power.suspend-wait"
# suspend-3: a holder that answers too late (5 s, past the wait - 1 s,
# set above) delays the suspend, and does not stop it.
# Any count of holders (fs-suspend-1 adds the file service, "1 of 2"),
# but powerwatch among those not answering.
has "$LOG.3" '^\[power\] suspend: [0-9]+ of [1-9][0-9]* holders ready; not answered in 1000 ms, suspending anyway: (.*, )?powerwatch(, .*)?$' "4 CPUs: a stuck holder was not given up on after the 1 s set"
has "$LOG.3" 'suspend: slept [0-9]+ s, and back' "4 CPUs: the shell's suspend got no answer"
has "$LOG.3" '^up [0-9]+\.[0-9]+ s \([0-9]+ ticks\), on 4 CPUs' "4 CPUs: uptime did not answer after the wake, on 4 CPUs"
has "$LOG.3" '^threadcheck: .*all passed' "4 CPUs: threads on every CPU did not work after the wake"
has "$LOG.3" '^after-the-wake$' "4 CPUs: a file could not be written and read after the wake"
has "$LOG.3" 'bytes from 10\.0\.2\.2: seq=' "4 CPUs: the network did not answer after the wake"
text "$LOG.3" | grep -aoE '^up [0-9]+\.[0-9]+ s' | awk '{ print $2 }' > "$LOG.3.uptimes"
awk 'NR == 1 { a = $1 } NR == 2 { b = $1 } END { exit !(b >= a + 3) }' "$LOG.3.uptimes" \
    || fail "4 CPUs: the clock did not go on across the sleep ($(tr '\n' ' ' < "$LOG.3.uptimes"))"

echo "Booting q35 with the firmware's watchdog, read before, in and after a sleep (log: $LOG.4)..."
python3 -I "$WDAT_TOOL" "$LOG.wdat" || fail "the WDAT could not be made"
# power-watch-1: a passphrase (qwz) chosen and the screen unlocked
# first; after the wake, the lock, then qwz to open it.
# The holders' wait back at its 2 s (boot 3 left 1 s on this disk): the
# display locks and draws the whole screen in it under TCG.
LOCK="ctrl-alt-delete next:own,screen l next:choose,a,passphrase q w z ctrl-j next:passphrase,again q w z ctrl-j next:passphrase,chosen q w z ctrl-j next:unlocked pause"
STEPS="see~~:this,machine,is $(keys 'setting set power.suspend-wait 2000') ret ~ $LOCK ask:i,/h,0x668 $(keys 'suspend') ret asleep ask:i,/h,0x668 !system_wakeup see~~:suspend:,slept ask:i,/h,0x668 $SCREEN_BACK"
STEPS="$STEPS next~~:it,still,is !screendump,$LOG.4.locked.ppm q w z ctrl-j next:unlocked pause $(keys 'uptime') ret ~ $(keys 'poweroff') ret ~~"
DISK=$DISK SMP=2 KEYS="$STEPS" QEMU_ARGS="-machine q35 -global ICH9-LPC.noreboot=off $S3 -acpitable file=$LOG.wdat" \
    "$HERE/qemu-boot.sh" "$ISO" "$LOG.4" 300 > /dev/null 2> "$LOG.4.err"
has "$LOG.4" "^\[watchdog\] the firmware's watchdog \(ACPI's WDAT\): the machine resets 24 s after" "watchdog: the firmware's was not armed"
# The TCO's TCO1_CNT: bit 11 (0x0800) is its halt.
held=$(tr -d '\r' < "$LOG.4.asked" | sed -n 's/^port.*= 0x\([0-9a-fA-F]*\).*/\1/p' | while read -r value; do
    [ $((0x$value & 0x800)) -ne 0 ] && printf 'held ' || printf 'runs '
done)
[ "$held" = "runs held runs " ] || fail "watchdog: before, in and after the sleep it was: ${held:-not read} (wanted: runs held runs; $LOG.4.asked)"
has "$LOG.4" '^\[watchdog\] the hardware watchdog, held through the sleep, runs again$' "watchdog: it was not started again after the wake"
has "$LOG.4" '^up [0-9]+\.[0-9]+ s' "watchdog: the shell did not answer after the wake"
[ "$(text "$LOG.4" | grep -acE '^Hello from TheTaaJ')" -eq 1 ] || fail "watchdog: the machine was reset"
# power-watch-1: the lock before the sleep. In order: the passphrase
# chosen and the screen unlocked; then, the suspend asked, the screen
# locked, the display ready, the machine asleep; awake, the display
# started again still locked; the passphrase; the shell's uptime.
line_of() { text "$LOG.4" | grep -anE "$1" | awk -F: -v after="${2:-0}" '$1 > after { print $1; exit }'; }
chosen=$(line_of "^\[display\] the system.s screen: a passphrase chosen: the screen is locked$")
[ -n "$chosen" ] || fail "lock: the passphrase was not chosen"
opened=$(line_of "^\[display\] the system.s screen: unlocked" "$chosen")
[ -n "$opened" ] || fail "lock: the screen was not unlocked before the suspend"
locked=$(line_of "^\[display\] the system.s screen: the screen is locked$" "$opened")
[ -n "$locked" ] || fail "lock: the display did not lock the screen when the machine was to sleep"
ready=$(line_of "^\[display\] ready for the machine to sleep$" "$locked")
[ -n "$ready" ] || fail "lock: the display was not ready after locking"
asleep=$(line_of "^\[acpi\] suspend: to S3 " "$ready")
[ -n "$asleep" ] || fail "lock: the machine slept before the display had locked and drawn the screen"
awake=$(line_of "^\[acpi\] suspend: awake after " "$asleep")
[ -n "$awake" ] || fail "lock: no wake after the locked sleep"
still=$(line_of "^\[display\] the screen was locked: it still is$" "$awake")
[ -n "$still" ] || fail "lock: the display after the wake was not locked"
again=$(line_of "^\[display\] the system.s screen: unlocked" "$still")
[ -n "$again" ] || fail "lock: the passphrase did not open the lock after the wake"
up=$(line_of "^up [0-9]+\.[0-9]+ s" "$again")
[ -n "$up" ] || fail "lock: the shell did not answer once the lock was opened"
# What was typed at the lock went to it, never to the shell; and power
# waited for every holder, the display among them.
text "$LOG.4" | grep -aqE '\[shell\] line: "qwz"' && fail "lock: the passphrase typed at the lock reached the shell"
text "$LOG.4" | grep -aE '^\[power\] suspend: [0-9]+ of [0-9]+ holders ready$' | awk '$3 == $5 && $3 > 0 { ok = 1 } END { exit !ok }' \
    || fail "lock: power did not have every holder ready (the display among them)"
has "$LOG.4" '^\[power\] suspend: power\.suspend-wait - holders waited for 2000 ms at most$' "lock: the holders' wait was not set back to 2 s"
# The lock drawn after the wake: the screen's mode, and not one colour.
[ -f "$LOG.4.locked.ppm" ] || fail "lock: no screen dump of the lock after the wake"
python3 -I -c '
import sys
import re
data = open(sys.argv[1], "rb").read()
header = re.match(rb"P6\s+(\d+)\s+(\d+)\s+255\s", data)
if not header:
    sys.exit("the screen dump is not a binary PPM")
pixels = data[header.end():]
if len(set(pixels[i:i + 3] for i in range(0, len(pixels), 3))) < 2:
    sys.exit("the lock after the wake is one colour")
' "$LOG.4.locked.ppm" || fail "lock: the screen after the wake was not drawn"

for l in "$LOG.1" "$LOG.2" "$LOG.3" "$LOG.4"; do
    text "$l" | grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' && fail "the kernel stopped ($l)"
    # K280: the console never taken back from logd - after a resume the
    # virtio console is set up again (vconsole is restarted with the DMA
    # drivers), not left stalled for the kernel to cover with COM1.
    text "$l" | grep -aq '\[log\] the log service carried nothing for a second' && fail "the console was taken back from logd ($l): the virtio console stopped writing"
done
echo "suspend-test: suspended from the shell and by the lid, with 1 CPU and with 4, woken; the shell, the clock, the disk, the network and every CPU worked after; with a passphrase the screen was locked and drawn before the sleep, came back locked, and opened to the shell"
