#!/bin/sh
# thermal-test.sh ISO DISK LOG TOOL - ACPI thermal zones (K243, thermal-1),
# and the battery and AC adapter (K17/K246, battery-1).
#
# QEMU has no thermal zones and no battery, so each boot is given them
# in an SSDT the test makes (TOOL: TheTaaJ's tools/fake-ssdt.py; `-acpitable`), with
# the temperatures it chooses:
#   boot 1: 70 °C - over the fan's trip (40) and passive cooling's (60),
#           under critical (100): the fan switched on through its power
#           resource, the CPU held at the saver profile (`profile` says),
#           and `sysinfo` shows the zone (sysinfo-thermal-1);
#           with two empty SSDTs more, three in all - one handle for all
#           of them (a handle each made 9, over a message's 8: no power
#           service at all on such a machine);
#   boot 2: 105 °C - over critical: `power` asks init to switch off, and
#           the machine stops cleanly (init's shutdown, then ACPI S5);
#   boot 3: no zone; a battery at 30000 of 45000 mWh, discharging at
#           10000 mW, and its adapter unplugged: `power` reads both and
#           tells the kernel the source is the battery, so `profile auto`
#           is the saver; `profile balanced` leaves auto; `battery`
#           shows it (battery-2: 66%, 3:00 left, on battery); and
#           (cst-1, K157) a processor with three C-states in its _CST
#           (--cst 1), read and said by `power`, and three P-states in
#           its _PSS with _PCT and _PPC (--pss 1, pss-1), said too;
#           and (tstates-apply-1) four T-states in its _TSS with _PTC
#           and _TPC 1 (--tss 1): handed to the kernel, which refuses
#           them in a virtual machine, so _TPC's 75 % stays a speed cap;
#           and (m7-power-1, K157) its _CPC (--cpc 1: CPPC revision 3)
#           read and said, and its _PSD (--psd 1: domain 0, SW_ALL, 2
#           processors, which only it names) said as a software domain
#           whose count disagrees - the table offered for one shared
#           speed, still refused by the kernel here (no EIST in QEMU);
#           and (m7-power-1, K247) `energy` says what each item saves:
#           nothing by idle states or T-states (both refused here), the
#           75 % cap, and the battery's 10000 mW drawn;
#   boot 4: an embedded controller declared (PNP0C09, _CRS 0x62/0x66,
#           an EmbeddedControl region the zone's _TMP reads) - and none
#           on QEMU's board: the kernel hands the ports, `power` finds
#           nothing answers there (0xFF), says so, does not hang, and
#           the zone is unreadable; the shell still answers, and
#           `sysinfo` says the zone cannot be read (sysinfo-thermal-1). (An EC
#           that answers is host-tested: devices' acpi_ec, a simulated
#           one.)
#   boot 5: a GPE by the SCI (gpe-1). QEMU's q35 raises GPE 2 when a CPU
#           is plugged in (its DSDT's \_GPE._E02, CPU hotplug): booted
#           with room for more CPUs, one is added through the monitor,
#           and `power` must run _E02 by the SCI - its body reads QEMU's
#           CPU hotplug ports, which `power` does not have, so it fails,
#           and says so: the dispatch is what is tested. Then
#           (power-setting-2) settingsd is restarted and power watches it
#           again; `power.button` set to nothing makes a press do
#           nothing, and a word that is no action is refused. Then, set
#           back to off, the power button, on the same shared SCI, still
#           switches off;
#   boot 6: a lid (lid-1) that reads open for its first 30 readings (2 s
#           apart: about a minute) and closed after. `lid` shows the
#           default - suspend to RAM, which this machine can since suspend-1
#           (QEMU's \_S3) - `lid off` sets switching off, and the close then switches
#           the machine off through init. `powerwatch 2 &` (K159),
#           started first, is told the lid open, then closed.
#           lid-setting-1: power reads settingsd's `power.lid` at its
#           start (not set: the default) and watches it - `setting set
#           power.lid nothing` is taken at once, `power.lid sleep` (no
#           action) is said and ignored - but kept by settingsd, so
#           `nothing` is set again, for boot 7; `lid off` then overrides it;
#   boot 7: the same disk again (lid-setting-1): `power.lid` was left
#           at "nothing" in /etc/settings by boot 6, so power starts with
#           it - the setting lasts, where `lid off` did not.
#   boot 8: a battery at 3%, discharging, no mains (battery-critical-1,
#           K17/K246): power warns, asks init to hibernate 30 s on (it
#           cannot: nobody logged in), and 30 s after that switches off
#           through init - `power.critical` at its default;
#   boot 9: a battery that notifies (battery-trip-1, K17): its _BST
#           drains 1000 mWh a read from 30000 of 45000 down to 26000, and
#           its _BTP keeps the trip power sets - the charge's next step
#           (60 %, 27000 mWh). When the charge falls under it, _BST does
#           Notify (BAT0, 0x80), as firmware does: power must set the
#           trip, take the Notify, and set the next (55 %).
#   boot 10: a zone that notifies (m7-power-1, K17; journal 1065's
#           proposal): _TZP 600 (read every 60 s), at 50 °C under its
#           passive trip (60); the lid's third reading - standing for
#           the firmware's EC query - warms it to 62 °C and does Notify
#           (\_TZ.TZ00, 0x80). power must read it at once (well inside
#           its 60 s), start passive cooling, and work out the passive
#           formula's first sample with _TC1 4, _TC2 3: 3 x 2.0 K off
#           100 %, the CPU capped at 94 %.
#   boot 11: ACPI 4.0's fan with levels (k243-sensors-1): a zone at 50 °C
#           whose _AC0 (60) and _AC1 (45) list \_SB.FAN1, whose _FPS
#           names _AC1 at 1200 RPM and _AC0 at 4800 (a 2400 RPM state
#           between names none) and whose _FIF offers low speed
#           notification. power must run it at _AC1's own state (level
#           1), not the proportional guess (level 2); its _FSL notifies
#           (0x80), and power reads _FST again - 1150 RPM, under the
#           state's 1200, said; `sysinfo` shows the fan and its speed.
#   boot 12: a battery charging on the mains (power-watch-1): 36000 of
#           45000 mWh, _BST's charging bit, the adapter plugged in.
#           power tells its watchers the batteries charge
#           (EVENT_CHARGING) - `powerwatch 3` sees the source, the charge
#           and it - and the display, watching on its own names, shows
#           the panel's battery: "80%, charging".
# And the display watches power (power-watch-1): boot 3's panel shows
# "66%, on battery"; boot 8's warns of the low battery, once, as a
# notification (the screen reader says notifications).
set -u
ISO=$1
DISK=$2
LOG=$3
TOOL=$4
HERE=$(cd "$(dirname "$0")" && pwd)

fail() {
    echo "FAIL: $1 (logs: $LOG.1, $LOG.2, $LOG.3, $LOG.4, $LOG.5, $LOG.6, $LOG.7, $LOG.8, $LOG.9, $LOG.10, $LOG.11, $LOG.12)"
    exit 1
}
text() { tr -d '\r\f' < "$1"; }
has() { text "$1" | grep -aEq "$2" || fail "$3"; }
keys() { python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"; }

[ -f "$DISK" ] || fail "no test disk at $DISK"
python3 -I "$TOOL" "$LOG.warm.aml" --tmp 70 --crt 100 --psv 60 --ac0 40 || fail "the warm SSDT could not be made"
python3 -I "$TOOL" "$LOG.empty.aml" || fail "the empty SSDT could not be made"
python3 -I "$TOOL" "$LOG.hot.aml" --tmp 105 --crt 100 --psv 60 --ac0 40 || fail "the critical SSDT could not be made"
python3 -I "$TOOL" "$LOG.ec.aml" --ec 1 --crt 100 --psv 60 --ac0 40 || fail "the EC SSDT could not be made"
python3 -I "$TOOL" "$LOG.lid.aml" --lid-closes-after 30 --backlight 1 || fail "the lid SSDT could not be made"
python3 -I "$TOOL" "$LOG.battery.aml" --battery 1,30000,45000,10000 --ac 0 || fail "the battery SSDT could not be made"
python3 -I "$TOOL" "$LOG.flat.aml" --battery 1,1350,45000,10000 --ac 0 || fail "the flat battery SSDT could not be made"
python3 -I "$TOOL" "$LOG.cst.aml" --cst 1 --pss 1 --tss 1 --cpc 1 --psd 1 || fail "the C-states SSDT could not be made"
python3 -I "$TOOL" "$LOG.trip.aml" --battery 1,30000,45000,10000 --ac 0 --drain 1000,26000 || fail "the notifying battery's SSDT could not be made"
python3 -I "$TOOL" "$LOG.touchpad.aml" --touchpad 1 --pins 1 || fail "the touchpad's SSDT could not be made"
python3 -I "$TOOL" "$LOG.tznotify.aml" --tmp 50 --crt 100 --psv 60 --tz-notify 3,62 || fail "the notifying zone's SSDT could not be made"
python3 -I "$TOOL" "$LOG.fanlevels.aml" --tmp 50 --crt 100 --fan-levels 1 || fail "the fan with levels' SSDT could not be made"
python3 -I "$TOOL" "$LOG.charging.aml" --battery 2,36000,45000,9000 --ac 1 || fail "the charging battery's SSDT could not be made"

echo "Booting x86_64 with a warm thermal zone (log: $LOG.1)..."
STEPS="see~~:passive,cooling ~ $(keys 'profile') ret ~ $(keys 'sysinfo') ret ~"
DISK=$DISK QEMU_ARGS="-acpitable file=$LOG.warm.aml -acpitable file=$LOG.empty.aml -acpitable file=$LOG.empty.aml" KEYS="$STEPS" "$HERE/qemu-boot.sh" "$ISO" "$LOG.1" 180 > /dev/null 2> "$LOG.1.err"
has "$LOG.1" '^\[acpi\] power: .*, 3 SSDTs' "the kernel did not hand the three SSDTs to power"
[ "$(text "$LOG.1" | grep -ac '^\[power\] ACPI: SSDT loaded')" = 3 ] || fail "power did not load the three SSDTs from their one object"
has "$LOG.1" '^\[power\] ACPI: the firmware.s AML loaded \([0-9]+ names\); 1 thermal zones, 0 batteries, 0 AC adapters$' "power did not find the thermal zone"
has "$LOG.1" '^\[power\] thermal: \\_TZ_\.TZ00 at 70\.0 °C, critical 100\.0 °C, passive 60\.0 °C, active 0 40\.0 °C \(\\_SB_\.FAN0\)$' "the zone was not read"
has "$LOG.1" '^\[power\] thermal: \\_TZ_\.TZ00 at 70\.0 °C - fan \\_SB_\.FAN0 on \(\\_SB_\.PFAN\._ON_\)$' "the fan was not switched on through its power resource"
has "$LOG.1" '^\[power\] thermal: \\_TZ_\.TZ00 at 70\.0 °C - passive cooling on: the CPU held at the saver profile$' "passive cooling did not start"
has "$LOG.1" '^profile: saver \(held at the saver: a thermal zone asks for passive cooling\)' "the profile was not held at the saver"
# sysinfo-thermal-1 (K243): `sysinfo` asks power (THERMAL, through
# power.watch), which reads the zone then: its temperature and trips in
# whole degrees, the trips the table gives (no _HOT in it).
has "$LOG.1" '^  zone +\\_TZ_\.TZ00 70 °C; critical 100 °C, passive 60 °C$' "sysinfo did not show the thermal zone"
# k243-sensors-1: and the fan power drives, switched on at 40 °C.
has "$LOG.1" '^  fan +\\_SB_\.FAN0 on$' "sysinfo did not show the fan power switched on"

echo "Booting with a zone over its critical trip (log: $LOG.2)..."
DISK=$DISK QEMU_ARGS="-acpitable file=$LOG.hot.aml" "$HERE/qemu-boot.sh" "$ISO" "$LOG.2" 180 > /dev/null 2> "$LOG.2.err"
has "$LOG.2" '^\[power\] thermal: \\_TZ_\.TZ00 at 105\.0 °C, at or over its critical 100\.0 °C - switching off, through init$' "power did not act on the critical trip"
has "$LOG.2" '^\[power\] switching off: sleep type [0-9]+/[0-9]+ into PM1 control \(ACPI S5\)$' "the machine was not switched off cleanly"

echo "Booting on a fake battery (log: $LOG.3)..."
STEPS="see~~:power,source ~ $(keys 'profile auto') ret ~ $(keys 'profile balanced') ret ~ $(keys 'battery') ret ~ $(keys 'powerwatch 2') ret ~ $(keys 'top -n 2') ret ~~ $(keys 'energy') ret ~"
DISK=$DISK QEMU_ARGS="-acpitable file=$LOG.battery.aml -acpitable file=$LOG.cst.aml" KEYS="$STEPS" "$HERE/qemu-boot.sh" "$ISO" "$LOG.3" 180 > /dev/null 2> "$LOG.3.err"
# cst-1 (K157): the fake processor's _CST read and said, QEMU's own
# processors counted as having none.
has "$LOG.3" '^\[power\] C-states of \\_SB_\.CPX0: C1 halt, 1 us, 1000 mW; C2 mwait 0x10 coordinated, 50 us, 500 mW; C3 I/O 0x415, 100 us, 100 mW$' "the processor's _CST was not read"
has "$LOG.3" '^\[power\] C-states: [0-9]+ of [0-9]+ processors have no _CST$' "QEMU's processors (no _CST) were not counted"
# The table handed to the kernel (idle-states-1, K157), now that power
# holds "system.power" with the POWER right: C1's halt and C2's mwait
# (C3's port read left out). The kernel takes it where the CPU has
# MONITOR/MWAIT (KVM with cpu-pm), and refuses the whole table where it
# has not (TCG, most KVM guests): either way it was asked, not denied.
has "$LOG.3" '^\[power\] C-states: (the kernel took 2 states for every CPU|the kernel refused them \(InvalidArgument\))$' "power did not hand the C-states to the kernel"
text "$LOG.3" | grep -aq 'has no POWER right' && fail "power's system handle had no POWER right"
# top-idle-1 (K157/K247): `top` says the idle states over each refresh
# where the kernel took the table - C1's entries, C2's share of the
# CPUs' time - and says nothing of them where it refused it.
if text "$LOG.3" | grep -aq '^\[power\] C-states: the kernel took 2 states'; then
    has "$LOG.3" "^idle: C1 [0-9]+ entries; C2 [0-9]+ entries, [0-9]+\.[0-9]% of the CPUs' time$" "top did not say the idle states over its interval"
else
    text "$LOG.3" | grep -aq '^idle: C' && fail "top said idle states the kernel had refused"
fi
# pss-1 (K157's P-states): the same processor's _PSS, _PCT and _PPC
# (a method) read and said - nothing handed to the kernel yet.
has "$LOG.3" '^\[power\] P-states of \\_SB_\.CPX0: 2400 MHz 35000 mW, 1800 MHz 20000 mW, 800 MHz 6000 mW \(10 us\); control the CPU.s MSRs; _PPC 1: up to 1800 MHz$' "the processor's _PSS was not read"
has "$LOG.3" '^\[power\] P-states: [0-9]+ of [0-9]+ processors have no _PSS$' "QEMU's processors (no _PSS) were not counted"
# m7-power-1 (K157): CPPC's _CPC read and said; the _PSD's software
# domain said, and its count (2) against the one processor naming it.
has "$LOG.3" '\[power\] CPPC of \\_SB_\.CPX0: performance 8-40 \(nominal 30, lowest nonlinear 12\), 800-4000 MHz \(nominal 3000 MHz\); desired, minimum and maximum through the CPU.s MSRs; autonomous selection on$' "the processor's _CPC was not read"
has "$LOG.3" '\[power\] CPPC: [0-9]+ of [0-9]+ processors have no _CPC$' "QEMU's processors (no _CPC) were not counted"
has "$LOG.3" '\[power\] P-states: _PSD domain 0: 2 processors by its count, 1 name it - taken as coordinated by software$' "the _PSD domain's count was not checked"
has "$LOG.3" '\[power\] P-states: domain 0: SW_ALL, 1 processor \(\\_SB_\.CPX0\) - coordinated by software$' "the software-coordinated _PSD domain was not said"
# pss-2: the table handed to the kernel, which refuses it in QEMU (no
# EIST; a hypervisor) - checked, and said by both.
has "$LOG.3" '^\[perf\] a table refused: this CPU.s speed is not set through IA32_PERF_CTL here' "the kernel did not check the P-state table against the CPU"
has "$LOG.3" '^\[power\] P-states: not handed over - the kernel cannot set this CPU.s speed' "power did not hand the P-states to the kernel, or did not say the answer"
# tstates-apply-1 (K157's T-states): the same processor's _TSS, _PTC
# and _TPC (a method) read and said; the table handed to the kernel
# (THROTTLE_STATES), which checks it against the CPU and refuses it in
# QEMU (a hypervisor; no clock modulation) - so power keeps _TPC's 75 %
# as the speed cap (energy-cap-1's), and nothing is modulated.
has "$LOG.3" '\[power\] T-states of \\_SB_\.CPX0: 100% 4000 mW, 75% 3000 mW, 50% 2000 mW, 25% 1000 mW \(5 us\); control the CPU.s MSRs; _TPC 1: at most 75%$' "the processor's _TSS was not read"
has "$LOG.3" '\[power\] T-states: [0-9]+ of [0-9]+ processors have no _TSS$' "QEMU's processors (no _TSS) were not counted"
has "$LOG.3" '\[throttle\] a table refused: this CPU.s clock is not modulated through IA32_CLOCK_MODULATION here' "the kernel did not check the T-state table against the CPU"
has "$LOG.3" '\[power\] T-states: not handed over - the kernel cannot modulate this CPU.s clock .*; _TPC kept as the CPU.s speed cap$' "power did not hand the T-states to the kernel, or did not say the answer"
has "$LOG.3" '\[power\] thermal: the CPU capped at 75 % \(the firmware.s throttling limit \(_TPC\)\)$' "_TPC did not stay the speed cap when the kernel refused the T-states"
text "$LOG.3" | grep -aq '\[throttle\] every CPU' && fail "the kernel modulated the clock in a virtual machine"
has "$LOG.3" '^\[power\] ACPI: the firmware.s AML loaded \([0-9]+ names\); 0 thermal zones, 1 batteries, 1 AC adapters$' "power did not find the battery and the adapter"
has "$LOG.3" '^\[power\] battery \\_SB_\.BAT0: FAKE1 at 66%, 30000 of 45000 mWh \(design 50000\), discharging at 10000 mW$' "the battery was not read"
has "$LOG.3" '^\[power\] AC adapter \\_SB_\.ADP0: unplugged$' "the adapter was not read"
has "$LOG.3" '^\[power\] the power source: the battery - told to the kernel$' "the kernel was not told the source"
has "$LOG.3" '^profile: saver \(auto: on battery\)' "profile auto was not the saver on battery"
has "$LOG.3" '^profile: balanced - ' "profile balanced did not leave auto"
# battery-2: the shell's `battery`, power's Batteries through init:
# 30000 of 45000 mWh is 66%, at 10000 mW three hours left.
has "$LOG.3" '^battery: 66%, discharging at 10000 mW, 3:00 left; on battery$' "the shell's battery did not show the battery"
# K159: a program watching the power events is told the state first -
# the source and the charge. (Anywhere in a line: the echo of what is
# typed can come first.)
has "$LOG.3" 'powerwatch: power: on battery \(source 2\)$' "powerwatch was not told the source"
has "$LOG.3" 'powerwatch: battery: 66% \(battery 66\)$' "powerwatch was not told the charge"
# power-watch-1: the display watches power on its own names (init starts
# it as a service: no SERVICES handle), holds each suspend, and shows
# the battery in the panel - discharging here, no label.
has "$LOG.3" '^\[display\] watching power: the panel.s battery, and each suspend held until the lock is drawn$' "the display did not watch power"
has "$LOG.3" '^\[display\] the panel.s battery: 66%, on battery$' "the panel did not show the battery"
# K247 (m7-power-1): `energy`'s savings, power's answer to SAVINGS -
# the kernel took no idle states and no T-states here (no mwait or
# clock modulation under QEMU), said so; _TPC's 75 % kept as the cap;
# the battery's 10000 mW drawn, measured.
has "$LOG.3" '^savings \(the power service.s\):$' "energy did not ask power what each item saves"
has "$LOG.3" '^  idle states: none taken by the kernel \(halt only\) - nothing to save by them$' "energy's savings did not say the idle states saved nothing"
has "$LOG.3" '^  throttling: not done by the kernel \(it refused the T-states\); _TPC.s 75 % kept as the speed cap$' "energy's savings did not say why nothing is throttled"
has "$LOG.3" '^  speed cap: 75 % of the fastest - its saving is in the speeds' "energy's savings did not say the speed cap"
# K247 (small-power-1): `energy` reads the time at each speed and the
# devices' D-states from the kernel itself - here no P-state table was
# taken (QEMU's CPU has no EIST), said so; and a line for the devices.
has "$LOG.3" '^speeds: none chosen by the kernel \(no P-state table taken' "energy did not say why there is no time at each speed"
has "$LOG.3" '^devices(: no driver has changed|. power states \(D-states)' "energy did not say the devices' D-states"
has "$LOG.3" '^  drawn: 10000 mW from the battery now \(the firmware.s _BST\) - all items together$' "energy's savings did not say what is drawn from the battery"

echo "Booting with an EC declared and none there (log: $LOG.4)..."
STEPS="see~~:nothing,answers ~ $(keys 'profile') ret ~ $(keys 'sysinfo') ret ~"
DISK=$DISK QEMU_ARGS="-acpitable file=$LOG.ec.aml" KEYS="$STEPS" "$HERE/qemu-boot.sh" "$ISO" "$LOG.4" 180 > /dev/null 2> "$LOG.4.err"
has "$LOG.4" '^\[acpi\] power: .*, EC 0x62/0x66 \(a PNP0C09 device: the PC.s ports\)' "the kernel did not hand the EC's ports"
has "$LOG.4" '^\[power\] EC \\_SB_\.EC0_ at 0x62/0x66: nothing answers \(status 0xff\) - its regions are not read$' "power did not find the EC missing"
has "$LOG.4" '^\[power\] thermal: \\_TZ_\.TZ00: its temperature cannot be read \(_TMP\)$' "the zone's EC-read temperature was not refused cleanly"
has "$LOG.4" '^profile: ' "the shell did not answer after power's EC was found missing"
# sysinfo-thermal-1: the zone whose _TMP reads the missing EC is said
# unreadable, its trips all the same - and sysinfo is answered, not held.
has "$LOG.4" '^  zone +\\_TZ_\.TZ00 not readable \(_TMP\); critical 100 °C, passive 60 °C$' "sysinfo did not say the zone's temperature cannot be read"

echo "Booting for a GPE by the SCI: a CPU plugged in (log: $LOG.5)..."
CPU_TYPE="${TAAJ_CPU:-qemu64}-x86_64-cpu"
# power-setting-2: settingsd restarted (power watches it again), then
# power.button: "nothing" - a press does nothing; "reboot" - no action,
# refused; "off" - the press switches off, as before.
STEPS="see~~:GPE: ~ !device_add,$CPU_TYPE+socket-id=3+core-id=0+thread-id=0 see~~:_E02 ~ \
$(keys 'service restart settingsd') ret see:settingsd,has,gone see:watched,again ~ \
$(keys 'setting set power.button nothing') ret see:on,a,press:,nothing ~ !system_powerdown see:nothing,is,done \
$(keys 'setting set power.button reboot') ret see:is,no,action ~ $(keys 'setting set power.button off') ret ~ !system_powerdown"
# Four sockets, said: QEMU makes "2,maxcpus=4" one socket of four cores,
# and refuses a CPU for socket 3.
SLOTS=2 SMP="2,maxcpus=4,sockets=4,cores=1" DISK=$DISK KEYS="$STEPS" "$HERE/qemu-boot.sh" "$ISO" "$LOG.5" 180 > /dev/null 2> "$LOG.5.err"
has "$LOG.5" '^\[acpi\] power: .*, GPE0 0x[0-9a-f]+ \([0-9]+ bytes\)' "the kernel did not hand GPE0"
has "$LOG.5" '^\[power\] GPE: [0-9]+ enabled, by the SCI: .*0x02 \\_GPE\._E02 \(edge\)' "power did not enable _E02's GPE"
has "$LOG.5" '^\[power\] GPE 0x02: \\_GPE\._E02 (run|failed .*), by the SCI$' "the CPU's GPE did not come by the SCI"
has "$LOG.5" '^\[power\] button: power\.button - on a press: off$' "power did not say the button's default at its start"
has "$LOG.5" '^\[power\] settingsd has gone - power\.\* not watched; looking again in 2 s$' "power did not see settingsd go"
has "$LOG.5" '^\[power\] settingsd is back: power\.\* watched again$' "power did not watch the restarted settingsd"
has "$LOG.5" '^\[power\] button: power\.button - on a press: nothing$' "a change of power.button was not taken"
has "$LOG.5" '^\[power\] the power button was pressed - power\.button is nothing: nothing is done$' "a press with power.button nothing was not left alone"
has "$LOG.5" '^\[power\] button: "power\.button=reboot" is no action \(nothing, suspend, hibernate or off\): kept at nothing$' "power.button=reboot was not refused"
has "$LOG.5" '^\[power\] the power button was pressed - telling init$' "the button was not seen on the shared SCI"
has "$LOG.5" '^\[power\] switching off: sleep type [0-9]+/[0-9]+ into PM1 control \(ACPI S5\)$' "the machine was not switched off"
text "$LOG.5" | grep -aq 'a storm: disabled' && fail "a GPE stormed"

echo "Booting with a lid that closes (log: $LOG.6)..."
STEPS="see~~:LID0:,open ~ $(keys 'powerwatch 2 &') ret ~ $(keys 'lid') ret ~ $(keys 'setting set power.lid nothing') ret see:power.lid,-,on,close:,nothing ~ $(keys 'setting set power.lid sleep') ret see:is,no,action ~ $(keys 'setting set power.lid nothing') ret next:power.lid,-,on,close:,nothing ~ $(keys 'brightness 40') ret see:power.brightness,40% ~ $(keys 'brightness 101') ret see:usage:,brightness ~ $(keys 'lid off') ret ~ see~~:switching,off:,sleep,type ~"
DISK=$DISK QEMU_ARGS="-acpitable file=$LOG.lid.aml" KEYS="$STEPS" "$HERE/qemu-boot.sh" "$ISO" "$LOG.6" 180 > /dev/null 2> "$LOG.6.err"
has "$LOG.6" '^\[power\] lid \\_SB_\.LID0: open; on close: suspend - the machine is suspended to RAM \(ACPI S3\)$' "the lid was not read, or its default not suspend"
has "$LOG.6" '^lid: on close: suspend - ' "the shell's lid did not show the default"
has "$LOG.6" '^lid: on close: off - the machine is switched off, through init$' "lid off was not set"
# lid-setting-1: power.lid read at the start (not set), then watched.
has "$LOG.6" '^\[power\] lid: power\.lid - on close: suspend - the machine is suspended to RAM \(ACPI S3\)$' "power did not read power.lid at its start, or not set did not mean the default"
has "$LOG.6" '^\[power\] lid: power\.lid - on close: nothing - nothing is done$' "a change of power.lid was not taken"
has "$LOG.6" '^\[power\] lid: "power\.lid=sleep" is no action \(nothing, suspend, hibernate or off\): kept at nothing$' "power.lid=sleep was not refused, or not kept at nothing"
has "$LOG.6" '^\[power\] lid \\_SB_\.LID0: closed; on close: off' "the close was not seen"
has "$LOG.6" '^\[power\] switching off: sleep type [0-9]+/[0-9]+ into PM1 control \(ACPI S5\)$' "the close did not switch the machine off"
# brightness-1 (K220): the table's panel found (70 at the start), the
# shell's `brightness 40` kept as power.brightness and applied by power
# (40 is a level the panel lists); 101 refused by the shell.
has "$LOG.6" '^\[power\] backlight: \\_SB_\.GFX0\.LCD0, levels 10-100 \(5 levels; 100 on mains, 40 on battery\), now 70$' "power did not find the panel's backlight"
has "$LOG.6" '^brightness: 40% - ' "the shell did not keep brightness 40"
has "$LOG.6" '^\[power\] backlight: \\_SB_\.GFX0\.LCD0: power\.brightness 40% - level 40$' "power did not set the panel to the kept brightness"
has "$LOG.6" '^usage: brightness PERCENT' "brightness 101 was not refused"
# K159: powerwatch, in the background, told the lid open, then its close
# - before init began switching off (power tells its watchers first).
has "$LOG.6" 'powerwatch: lid \\_SB_\.LID0: open \(lid 1\)$' "powerwatch was not told the lid was open"
has "$LOG.6" 'powerwatch: lid \\_SB_\.LID0: closed; on close: off - the machine is switched off, through init \(lid 0\)$' "powerwatch was not told the lid closed"

echo "Booting again with the same disk: power.lid lasts (log: $LOG.7)..."
STEPS="see~~:power.lid,-,on,close: ~ $(keys 'poweroff') ret"
DISK=$DISK QEMU_ARGS="-acpitable file=$LOG.lid.aml" KEYS="$STEPS" "$HERE/qemu-boot.sh" "$ISO" "$LOG.7" 180 > /dev/null 2> "$LOG.7.err"
has "$LOG.7" '^\[power\] lid: power\.lid - on close: nothing - nothing is done$' "power.lid, set in boot 6, did not last into this start"
# brightness-1: the panel starts at 70 again (the firmware's), and power
# sets the kept 40 at its start.
has "$LOG.7" '^\[power\] backlight: \\_SB_\.GFX0\.LCD0: power\.brightness 40% - level 40$' "power.brightness, set in boot 6, was not applied at this start"

# battery-critical-1 (K17/K246): a battery at 3% (1350 of 45000 mWh),
# discharging, no mains, and power.critical left at its default,
# hibernate. Warned at once; 30 s on, init asked to hibernate - which it
# cannot here (nobody logged in: the keyring is locked), so it stays on;
# 30 s after that, still on the flat battery, switched off through init.
# Nothing typed: the steps only wait (a boot ends at its last step) for
# the two steps, then for the machine to stop by itself.
echo "Booting on a flat battery (log: $LOG.8)..."
STEPS="see~~:3%,-,asking,init,to,hibernate see~~:3%,-,switching,off,through,init see~~:into,PM1,control,(ACPI,S5)"
DISK=$DISK QEMU_ARGS="-acpitable file=$LOG.flat.aml" KEYS="$STEPS" "$HERE/qemu-boot.sh" "$ISO" "$LOG.8" 180 > /dev/null 2> "$LOG.8.err"
has "$LOG.8" '^\[power\] battery: power\.critical - at 5% on battery: hibernate - init is asked to hibernate \(with the keyring.s key\), switched off if no image is written$' "power did not say what a flat battery does"
has "$LOG.8" '^\[power\] battery critical: 3% on battery - hibernate in 30 s unless plugged in$' "power did not warn of the flat battery"
has "$LOG.8" '^\[power\] battery critical: 3% - asking init to hibernate$' "power did not ask init to hibernate"
has "$LOG.8" '^\[init\] power asks to hibernate: ' "init was not asked to hibernate"
has "$LOG.8" '^\[power\] battery critical: 3% - switching off, through init \(still on battery 30 s after: hibernate\)$' "power did not switch off when the hibernation did not happen"
has "$LOG.8" '^\[power\] switching off: sleep type [0-9]+/[0-9]+ into PM1 control \(ACPI S5\)$' "the flat battery did not switch the machine off cleanly"
# The order: warned, then asked, then off - each after its grace.
warned=$(grep -n 'battery critical: 3% on battery' "$LOG.8" | head -1 | cut -d: -f1)
asked=$(grep -n 'battery critical: 3% - asking init' "$LOG.8" | head -1 | cut -d: -f1)
off=$(grep -n 'battery critical: 3% - switching off' "$LOG.8" | head -1 | cut -d: -f1)
[ "$warned" -lt "$asked" ] && [ "$asked" -lt "$off" ] || fail "the flat battery's steps came out of order"
# power-watch-1: the desktop warns of the low battery - a notification,
# which the screen reader says - once (power tells 3% once here; the
# latch across several tellings is host-tested, gui's desktop::tests).
has "$LOG.8" '^\[display\] notification: Battery low: 3% left\. Plug in the charger\.$' "the desktop did not warn of the low battery"
[ "$(text "$LOG.8" | grep -ac '^\[display\] notification: Battery low')" = 1 ] || fail "the low battery was warned of more than once"

echo "Booting on a battery that notifies at its trip (log: $LOG.9)..."
STEPS="see~~:notify,at,24750 ~ $(keys 'poweroff') ret"
# AMD's touchpad: AMD's I2C window is given on an AMD PC only (the
# sixth review of platform-dev-1), and QEMU's host bridge is Intel's.
DISK=$DISK QEMU_ARGS="-acpitable file=$LOG.trip.aml -acpitable file=$LOG.touchpad.aml -cpu ${TAAJ_CPU:-qemu64},vendor=AuthenticAMD" KEYS="$STEPS" "$HERE/qemu-boot.sh" "$ISO" "$LOG.9" 180 > /dev/null 2> "$LOG.9.err"
# Each read drains 1000: the first says 29000 (64 %), and the trip is
# set where the reading next moves - under 60 %.
has "$LOG.9" '\[power\] battery \\_SB_\.BAT0: FAKE1 at 64%, 29000 of 45000 mWh \(design 50000\), discharging at 10000 mW$' "the notifying battery was not read"
has "$LOG.9" '\[power\] battery \\_SB_\.BAT0: the firmware asked to notify at 27000 mWh \(_BTP: the next step, 60%\)$' "power did not set the battery's trip (_BTP)"
# Under it (26000): the table's _BST notified - which it does only when
# a trip was stored, so _BTP really was run - and power took it.
has "$LOG.9" '\[power\] battery: the firmware notifies a battery.s or an adapter.s change - read at once' "power did not take the battery's Notify"
has "$LOG.9" '\[power\] battery \\_SB_\.BAT0: FAKE1 at 57%, 26000 of 45000 mWh' "the battery under its trip was not read"
has "$LOG.9" '\[power\] battery \\_SB_\.BAT0: the firmware asked to notify at 24750 mWh \(_BTP: the next step, 55%\)$' "power did not set the next trip"
set_at=$(grep -an 'notify at 27000 mWh' "$LOG.9" | head -1 | cut -d: -f1)
told_at=$(grep -an 'the firmware notifies a battery' "$LOG.9" | head -1 | cut -d: -f1)
[ -n "$set_at" ] && [ -n "$told_at" ] && [ "$set_at" -lt "$told_at" ] || fail "the battery notified before its trip was set"
[ "$(text "$LOG.9" | grep -ac 'notify at 27000 mWh')" = 1 ] || fail "the same trip was set more than once"
text "$LOG.9" | grep -aq '_BTP) failed' && fail "the battery's _BTP failed"
# The same boot, a second SSDT (i2c-hid-1, K220): a touchpad on an I2C
# controller at 00:15.1, as a laptop's firmware says it - found by power
# with its address, speed, HID descriptor register, GPIO pin and the
# controller's counts; the one switched off (TPD1) not. QEMU has no
# such controller on PCI; i2chid (started on any ACPI PC since
# platform-dev-1) must find no working controller. Matched anywhere in
# a line.
has "$LOG.9" '\[power\] I2C-HID: \\_SB_\.PCI0\.I2C1\.TPD0 at 0x15, 400 kHz, on PCI 00:15\.1; HID descriptor at 0x20; GPIO pin 0x55; the firmware.s SCL counts$' "power did not find the firmware's touchpad"
text "$LOG.9" | grep -aq 'I2C-HID: .*TPD1' && fail "power took the touchpad that is switched off"
text "$LOG.9" | grep -aq '\[i2chid\] .*a DesignWare controller' && fail "i2chid found an I2C controller on a machine with none"
# The controllers only ACPI describes (k220-k245-1, `--pins 1` in the
# same SSDT): AMD's I2C controller with a touchpad on it, AMD's and
# Intel's GPIO controllers, each with its registers and interrupt, and
# each touchpad's interrupt pin with its trigger; the GPIO controller
# switched off (GPO2) not said. Nothing is at those addresses; since
# platform-dev-1 power asks the kernel for each (abi::device::PLATFORM),
# and what the kernel answers depends on the machine (a line may be a
# PCI link's): either is said, and platform64-test checks the answers.
# Intel's is not asked for at all: its three communities leave
# 0xfdad0000 between them, which one grant of their hull would give
# (platform-dev-1's third review).
has "$LOG.9" '\[power\] ACPI-only: \\_SB_\.GPO0 \(INT344B\): Intel.s GPIO controller \(Sunrise Point-LP\) at 0xfdaf0000 \(0x10000 bytes\), 0xfdae0000 \(0x10000 bytes\), 0xfdac0000 \(0x10000 bytes\); GSI 14 \(level, active low\) - its memory ranges leave pages between them, which one grant would give too - not asked' "power did not say Intel's GPIO controller, not asked for (its communities leave 0xfdad0000 between them)"
has "$LOG.9" '\[power\] ACPI-only: \\_SB_\.GPO1 \(AMDI0030\): AMD.s GPIO controller at 0xfed81500 \(0x400 bytes\); GSI 7 \(level, active low\)' "power did not say AMD's GPIO controller"
has "$LOG.9" '\[power\] ACPI-only: \\_SB_\.I2CA \(AMDI0010\): AMD.s I2C controller, 150 MHz at 0xfedc2000 \(0x1000 bytes\); GSI 10 \(level, active high\)' "power did not say AMD's I2C controller"
text "$LOG.9" | grep -aq 'ACPI-only: .*GPO2' && fail "power said the GPIO controller that is switched off"
has "$LOG.9" '\[power\] I2C-HID: \\_SB_\.I2CA\.TPD2 at 0x2c, 1000 kHz, on a controller not on PCI; HID descriptor at 0x1; GPIO pin 0x9; SCL counts from the clock$' "power did not find the touchpad on AMD's controller"
has "$LOG.9" '\[power\] I2C-HID: \\_SB_\.PCI0\.I2C1\.TPD0.s interrupt: pin 0x55 of \\_SB_\.GPO0 \(Intel.s GPIO controller \(Sunrise Point-LP\)\), level, active low$' "power did not say the touchpad's interrupt pin"
has "$LOG.9" '\[power\] I2C-HID: \\_SB_\.I2CA\.TPD2.s interrupt: pin 0x9 of \\_SB_\.GPO1 \(AMD.s GPIO controller\), edge, both edges$' "power did not say the AMD touchpad's interrupt pin"

echo "Booting with a zone that notifies (log: $LOG.10)..."
STEPS="see~~:cap:,94% ~ $(keys 'poweroff') ret"
DISK=$DISK QEMU_ARGS="-acpitable file=$LOG.tznotify.aml" KEYS="$STEPS" "$HERE/qemu-boot.sh" "$ISO" "$LOG.10" 180 > /dev/null 2> "$LOG.10.err"
has "$LOG.10" '^\[power\] thermal: \\_TZ_\.TZ00 at 50\.0 °C, critical 100\.0 °C, passive 60\.0 °C$' "the notifying zone was not read at the start"
has "$LOG.10" '^\[power\] thermal: \\_TZ_\.TZ00: read every 60 s \(_TZP 600\)$' "the zone's _TZP was not taken"
has "$LOG.10" '\[power\] thermal: \\_TZ_\.TZ00: the firmware notifies it - read at once, not only at its period$' "power did not take the zone's Notify"
has "$LOG.10" '\[power\] thermal: \\_TZ_\.TZ00 at 62\.0 °C - passive cooling on: the CPU held at the saver profile$' "the notified zone was not read warmer"
has "$LOG.10" '\[power\] thermal: \\_TZ_\.TZ00 at 62\.0 °C - the passive formula.s cap: 94% \(_TC1 4, _TC2 3\)$' "the passive formula's first sample was not 94 %"
has "$LOG.10" '\[power\] thermal: the CPU capped at 94 % \(passive cooling\)$' "the passive formula's cap was not given to the kernel"
# Read at once: the Notify taken before the warm reading (the zone's
# own next read is 60 s off).
told_at=$(grep -an 'TZ00: the firmware notifies it' "$LOG.10" | head -1 | cut -d: -f1)
warm_at=$(grep -an 'TZ00 at 62.0 °C - passive cooling on' "$LOG.10" | head -1 | cut -d: -f1)
[ -n "$told_at" ] && [ -n "$warm_at" ] && [ "$told_at" -lt "$warm_at" ] || fail "the zone was read warm before its Notify was taken"

echo "Booting with a fan with levels (log: $LOG.11)..."
STEPS="see~~:state,changed ~ $(keys 'sysinfo') ret ~ $(keys 'poweroff') ret"
DISK=$DISK QEMU_ARGS="-acpitable file=$LOG.fanlevels.aml" KEYS="$STEPS" "$HERE/qemu-boot.sh" "$ISO" "$LOG.11" 180 > /dev/null 2> "$LOG.11.err"
has "$LOG.11" '^\[power\] thermal: \\_TZ_\.TZ00 at 50\.0 °C, critical 100\.0 °C, active 0 60\.0 °C \(\\_SB_\.FAN1\), active 1 45\.0 °C \(\\_SB_\.FAN1\)$' "the zone with two active levels was not read"
has "$LOG.11" '^\[power\] fan \\_SB_\.FAN1: variable speed \(0 RPM, 1200 RPM, 2400 RPM, 4800 RPM\); by _FPS.s trip points: _AC1 1200 RPM, _AC0 4800 RPM; it notifies a low speed \(_FIF\)$' "the fan's _FPS trip points and _FIF were not read"
has "$LOG.11" '^\[power\] fan \\_SB_\.FAN1: level 1 \(1150 RPM\) - \\_TZ_\.TZ00 at 50\.0 °C$' "the fan was not run at the state _FPS names for _AC1"
text "$LOG.11" | grep -aq 'fan \\_SB_\.FAN1: level 2' && fail "the fan was run at the proportional guess, not at _AC1's state"
has "$LOG.11" "\\[power\\] fan \\\\_SB_\\.FAN1: the firmware says its state changed \\(Notify 0x80\\) - level 1, 1150 RPM - slower than its state's 1200 RPM \\(the firmware's low speed notification, _FIF\\)$" "the fan's Notify was not taken, or its slow speed not said"
has "$LOG.11" '^  fan +\\_SB_\.FAN1 on, level 1 \(1150 RPM\)$' "sysinfo did not show the fan's level and speed"

echo "Booting on a battery that charges (log: $LOG.12)..."
STEPS="see~~:this,machine,is $(keys 'powerwatch 3') ret see:(charging,1) $(keys 'poweroff') ret"
DISK=$DISK QEMU_ARGS="-acpitable file=$LOG.charging.aml" KEYS="$STEPS" "$HERE/qemu-boot.sh" "$ISO" "$LOG.12" 180 > /dev/null 2> "$LOG.12.err"
has "$LOG.12" 'powerwatch: power: on mains \(source 1\)$' "powerwatch was not told the mains"
has "$LOG.12" 'powerwatch: battery: 80% \(battery 80\)$' "powerwatch was not told the charge"
has "$LOG.12" 'powerwatch: battery: charging \(charging 1\)$' "powerwatch was not told the batteries charge (EVENT_CHARGING)"
has "$LOG.12" '^\[display\] the panel.s battery: 80%, charging$' "the panel did not show the battery charging"
text "$LOG.12" | grep -aq '^\[display\] notification: Battery low' && fail "a battery at 80% on the mains was warned of"

for l in "$LOG.1" "$LOG.2" "$LOG.3" "$LOG.4" "$LOG.5" "$LOG.6" "$LOG.7" "$LOG.8" "$LOG.9" "$LOG.10" "$LOG.11" "$LOG.12"; do
    text "$l" | grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' && fail "the kernel stopped ($l)"
done
echo "thermal-test: a warm zone cooled (fan on, CPU slowed), a critical one switched the machine off through init; on battery, auto was the saver; a missing EC was said, not waited for; a GPE came by the SCI; a lid's close did as set, and power.lid was watched and lasted; power.button was watched, across settingsd's restart; a zone that notifies was read at once and capped by its passive formula; a fan with levels ran at the state its _FPS names, and its Notify was read; the panel showed the battery discharging and charging, and warned of it low"
