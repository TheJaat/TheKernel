#!/bin/sh
# top-test.sh - `top` (TheTaaJ K141): the processes with their CPU,
# memory, threads and handles, refreshed.
#
#   usage: top-test.sh ARCH ISO DISK LOG
#
# ARCH: x86_64 (ISO the PC's image) or aarch64 (ISO the kernel's Image;
# the disk on virtio-mmio) - K168, every Tier 1 test on both CPUs.
#
# One PC with two CPUs and a test disk: `forever spin &` keeps a CPU
# busy in the background, then `top -n 2` shows two frames. The busy
# program must be at the top, near 100% of a CPU; init and the shell
# must show the memory charged to them, their threads and handles.

set -u
ARCH=$1
ISO=$2
DISK=$3
LOG=$4
HERE=$(cd "$(dirname "$0")" && pwd)

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}
# A clear screen is a form feed on the PC's console and ESC [2J ESC [H on
# AArch64's serial port: neither is text.
ESC=$(printf '\033')
text() { tr -d '\r\f' < "$LOG" | sed "s/${ESC}\\[2J${ESC}\\[H//g"; }
has() { text | grep -aEq "$1" || fail "$2"; }
keys() { python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"; }

[ -f "$DISK" ] || fail "no test disk at $DISK"
echo "Booting $ARCH for top (log: $LOG)..."
STEPS="$(keys 'forever spin &') ret ~ $(keys 'top -n 2') ret ~~ $(keys 'top -x') ret ~ $(keys 'energy') ret ~ $(keys 'profile') ret ~ $(keys 'profile saver') ret ~ $(keys 'profile auto') ret ~ $(keys 'profile turbo') ret ~"
if [ "$ARCH" = aarch64 ]; then
    KEYS="$STEPS" SLOTS=2 QEMU_ARGS="-smp 2 -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$ISO" "$LOG" 60 > /dev/null 2> "$LOG.err"
else
    # One core of two hyper-threads (sched-29): the saver profile then
    # packs woken threads (K257), said in the log. QEMU's last -smp is
    # the one it takes; SMP still says 2 for the script's own counts.
    DISK=$DISK SMP=2 QEMU_ARGS="-smp 2,sockets=1,cores=1,threads=2" KEYS="$STEPS" "$HERE/qemu-boot.sh" "$ISO" "$LOG" 60 > /dev/null 2> "$LOG.err"
fi

ROW='^ +[0-9]+  '
has '^top: [0-9]+ processes, [0-9]+ threads, [0-9]+ channels; memory [0-9]+ MiB used of [0-9]+; 2 CPUs$' "top did not show the system's line"
has '^  PID  NAME +CPU% +WAKE/S +POWER% +CPU TIME +MEMORY +THREADS +HANDLES$' "top did not show its columns"
# K247: the power line - no counters under QEMU or KVM (a hypervisor),
# none on AArch64 - so the shares are of CPU time and wake-ups.
has '^power: no energy counters here - POWER% is each program.s share of the CPU time and wake-ups$' "top did not say where its power shares come from"
[ "$(text | grep -ac '^  PID  NAME')" -eq 2 ] || fail "top -n 2 did not show two frames"
# The CPUs' interrupt share in each frame (K282 step 2): in no program's
# CPU% since irq-time-1, so top says it on a line of its own.
[ "$(text | grep -acE "^interrupts: [0-9]+\.[0-9]% of the CPUs' time, most on CPU [01] \([0-9]+\.[0-9]%\) - in no program's CPU% below$")" -eq 2 ] \
    || fail "top did not show the CPUs' interrupt share in both frames (K282)"
# The busy program first in each frame, near a whole CPU (over 80%).
# And the most of the power: over half of it (it never sleeps; the
# rest wake and sleep). The kernel's own lines ("[process] 75 "top"
# exited ...", stack-night-3's aarch64-top-test) can land between the
# header and the first row on the serial line: left out first.
text | grep -av '^\[' | grep -aA1 '^  PID  NAME' | grep -aE "${ROW}forever +(8[0-9]|9[0-9]|1[0-9][0-9])\.[0-9]% +[0-9]+ +([5-9][0-9]|100)\.[0-9]%" | [ "$(wc -l)" -eq 2 ] \
    || fail "forever spin was not at the top of both frames, near 100% of a CPU and most of the power"
has "${ROW}init +[0-9]+\.[0-9]% +[0-9]+ +[0-9]+\.[0-9]% +[0-9]+\.[0-9]{3} s +[1-9][0-9]* KiB +[1-9][0-9]* +[1-9][0-9]*$" "init's row did not show its memory, threads and handles"
has "${ROW}shell +[0-9]+\.[0-9]% +[0-9]+ +[0-9]+\.[0-9]% +[0-9]+\.[0-9]{3} s +[1-9][0-9]* KiB +[1-9][0-9]* +[1-9][0-9]*$" "the shell's row did not show its memory, threads and handles"
has '^usage: top \[-n TIMES\] \[-d SECONDS\]$' "top -x did not say how to use it"
# Measuring power and the profiles (K247, K246): no counters in a
# virtual machine or on AArch64, said; balanced at boot; the saver
# set (no CPU speed control under QEMU: no HWP); auto balanced, no
# battery being read (K17); a name that is none refused.
has '^energy: no energy counters: (a virtual machine|not read on this architecture yet).*; profile balanced$' "energy did not say why there are no counters"
# The idle states' counters (idle-stats-1): ENERGY_INFO's longer reply.
# No idle-state table here (QEMU's firmware has no _CST), so halt only -
# but said, which an older kernel's reply could not.
has '^idle: halt only - no idle-state table from the power service$' "energy did not read the idle states' counters"
# K247 (m7-power-1): what each item saves, power's answer to SAVINGS
# through power.watch - with no idle-state table nothing is saved by
# one, said; AArch64's power has no ACPI to work it out from.
has '^(  idle states: none taken by the kernel \(halt only\) - nothing to save by them|savings: the power service has no firmware to work them out from \(no ACPI\))$' "energy did not say what the idle states save"
has '^profile: balanced - the CPU.s own choice, the screen off after 10 minutes; no CPU speed control here' "profile did not show the profile"
has '^profile: saver - the CPU kept slow, the screen off after 2 minutes; no CPU speed control here' "profile saver was not set"
has '^profile: balanced \(auto: no AC adapter or battery found, so balanced\)' "profile auto was not balanced"
has '^usage: profile \[saver\|balanced\|performance\|auto\]$' "profile turbo was not refused"
# The placement follows the profile (K257, sched-29): packed under the
# saver where CPUs share a core (the PC here, one core of two threads),
# as before where none do (AArch64's -smp 2); spread again at auto.
if [ "$ARCH" = aarch64 ]; then
    has '\[sched\] the saver profile: no CPUs share a core here, so threads are placed as before' "the saver profile did not say the placement stays as it was"
else
    has '\[smp\] topology: 2 CPUs on 1 cores' "the kernel did not find one core of two threads"
    has '\[sched\] the saver profile: a woken thread takes an idle hyper-thread of an awake core before it wakes a whole core' "the saver profile did not pack woken threads"
fi
has '\[sched\] the saver profile ended: woken threads spread over idle cores again' "profile auto did not spread woken threads again"
text | grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED|^top: this program was not given' && fail "something failed"
echo "top: the busy program first, near 100% and most of the power; memory, threads and handles for each; energy and the profiles; the saver's placement"
