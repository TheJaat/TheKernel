#!/bin/sh
# thermal-test.sh ISO DISK LOG TOOL - ACPI thermal zones (K243, thermal-1).
#
# QEMU has no thermal zones, so each boot is given one in an SSDT the
# test makes (TOOL: TheTaaJ's tools/fake-ssdt.py; `-acpitable`), with
# the temperatures it chooses:
#   boot 1: 70 °C - over the fan's trip (40) and passive cooling's (60),
#           under critical (100): the fan switched on through its power
#           resource, the CPU held at the saver profile (`profile` says);
#           with two empty SSDTs more, three in all - one handle for all
#           of them (a handle each made 9, over a message's 8: no power
#           service at all on such a machine);
#   boot 2: 105 °C - over critical: `power` asks init to switch off, and
#           the machine stops cleanly (init's shutdown, then ACPI S5).
set -u
ISO=$1
DISK=$2
LOG=$3
TOOL=$4
HERE=$(cd "$(dirname "$0")" && pwd)

fail() {
    echo "FAIL: $1 (logs: $LOG.1, $LOG.2)"
    exit 1
}
text() { tr -d '\r\f' < "$1"; }
has() { text "$1" | grep -aEq "$2" || fail "$3"; }
keys() { python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"; }

[ -f "$DISK" ] || fail "no test disk at $DISK"
python3 -I "$TOOL" "$LOG.warm.aml" --tmp 70 --crt 100 --psv 60 --ac0 40 || fail "the warm SSDT could not be made"
python3 -I "$TOOL" "$LOG.empty.aml" || fail "the empty SSDT could not be made"
python3 -I "$TOOL" "$LOG.hot.aml" --tmp 105 --crt 100 --psv 60 --ac0 40 || fail "the critical SSDT could not be made"

echo "Booting x86_64 with a warm thermal zone (log: $LOG.1)..."
STEPS="see~~:passive,cooling ~ $(keys 'profile') ret ~"
DISK=$DISK QEMU_ARGS="-acpitable file=$LOG.warm.aml -acpitable file=$LOG.empty.aml -acpitable file=$LOG.empty.aml" KEYS="$STEPS" "$HERE/qemu-boot.sh" "$ISO" "$LOG.1" 180 > /dev/null 2> "$LOG.1.err"
has "$LOG.1" '^\[acpi\] power: .*, 3 SSDTs' "the kernel did not hand the three SSDTs to power"
[ "$(text "$LOG.1" | grep -ac '^\[power\] ACPI: SSDT loaded')" = 3 ] || fail "power did not load the three SSDTs from their one object"
has "$LOG.1" '^\[power\] ACPI: the firmware.s AML loaded \([0-9]+ names\); 1 thermal zones$' "power did not find the thermal zone"
has "$LOG.1" '^\[power\] thermal: \\_TZ_\.TZ00 at 70\.0 °C, critical 100\.0 °C, passive 60\.0 °C, active 0 40\.0 °C \(\\_SB_\.FAN0\)$' "the zone was not read"
has "$LOG.1" '^\[power\] thermal: \\_TZ_\.TZ00 at 70\.0 °C - fan \\_SB_\.FAN0 on \(\\_SB_\.PFAN\._ON_\)$' "the fan was not switched on through its power resource"
has "$LOG.1" '^\[power\] thermal: \\_TZ_\.TZ00 at 70\.0 °C - passive cooling on: the CPU held at the saver profile$' "passive cooling did not start"
has "$LOG.1" '^profile: saver \(held at the saver: a thermal zone asks for passive cooling\)' "the profile was not held at the saver"

echo "Booting with a zone over its critical trip (log: $LOG.2)..."
DISK=$DISK QEMU_ARGS="-acpitable file=$LOG.hot.aml" "$HERE/qemu-boot.sh" "$ISO" "$LOG.2" 180 > /dev/null 2> "$LOG.2.err"
has "$LOG.2" '^\[power\] thermal: \\_TZ_\.TZ00 at 105\.0 °C, at or over its critical 100\.0 °C - switching off, through init$' "power did not act on the critical trip"
has "$LOG.2" '^\[power\] switching off: sleep type [0-9]+/[0-9]+ into PM1 control \(ACPI S5\)$' "the machine was not switched off cleanly"

for l in "$LOG.1" "$LOG.2"; do
    text "$l" | grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' && fail "the kernel stopped ($l)"
done
echo "thermal-test: a warm zone cooled (fan on, CPU slowed), a critical one switched the machine off through init"
