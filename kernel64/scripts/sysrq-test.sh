#!/bin/sh
# sysrq-test.sh - the kernel's state dump (K222): Ctrl+Alt+SysRq on the
# PS/2 keyboard. `kbd` decodes it and asks the kernel (KERNEL_DUMP),
# which stops each of the other three CPUs with an NMI just long enough
# to write down where it was, and prints every CPU's state and
# backtrace and every thread's state to the serial line. Then the
# system goes on: a line typed after it still runs.
#
# Checked: the dump's every part, each CPU answering, the threads
# listed - the keyboard's driver among them, on a CPU - and that the
# key itself reached nothing else (no window, no shell: the shell would
# have echoed nothing for it anyway, so the proof is the dump's own
# "asked from" line once, and the system answering after it).
#
# And the other keyboards (watchdog-1, K222's rest), at the same time:
#   - a USB keyboard (x86_64, qemu-xhci): `usbhid` sees it and asks
#     `usb`, which holds the controller's interrupt, to ask the kernel;
#   - a virtio keyboard (AArch64's `virt`, if an AArch64 kernel and disk
#     are given): `hid` asks with its own interrupt. AArch64 has no NMI
#     here: the other CPUs are said not to have been asked.
#
#   usage: sysrq-test.sh IMAGE DISK LOG [A64_IMAGE A64_DISK]
set -u
IMAGE=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)
fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}
keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}
[ -f "$DISK" ] || fail "no test disk at $DISK"
A64_IMAGE=${4:-}
A64_DISK=${5:-}
typed="$(keys 'echo before') ret ~ ctrl-alt-sysrq ~~ $(keys 'echo == end ==') ret ~"
echo "Booting x86_64 with 4 CPUs, Ctrl+Alt+SysRq pressed (log: $LOG)..."
# Each boot its own copy of the disk: they run at once.
cp "$DISK" "$LOG.usb.disk"
KEYS="$typed" DISK="$DISK" SMP=4 "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 60 &
KEYS="see:keys,from,0627:0001 $typed" DISK="$LOG.usb.disk" SMP=2 QEMU_ARGS="-device qemu-xhci,id=xhci -device usb-kbd,bus=xhci.0" \
    "$HERE/qemu-boot.sh" "$IMAGE" "$LOG.usb" 60 &
if [ -n "$A64_IMAGE" ]; then
    cp "$A64_DISK" "$LOG.a64.disk"
    SCREEN=1 SLOTS=2 KEYS="$typed" QEMU_ARGS="-smp 2 -drive file=$LOG.a64.disk,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0 \
-device ramfb -device virtio-keyboard-device" "$HERE/aarch64-boot.sh" "$A64_IMAGE" "$LOG.a64" 90 &
fi
wait
tr -d '\r' < "$LOG" > "$LOG.text"
logged() { # logged PATTERN WHY
    grep -aEq "$1" "$LOG.text" || fail "$2"
}
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.text" && fail "the kernel stopped"
logged '^\[kbd\] Ctrl\+Alt\+SysRq: the kernel.s state' "kbd did not take Ctrl+Alt+SysRq"
[ "$(grep -ac '^\[dump\] the kernel.s state, asked from CPU [0-3] (Ctrl+Alt+SysRq): 4 CPUs' "$LOG.text")" = 1 ] || fail "the kernel did not dump its state once, for 4 CPUs"
for cpu in 0 1 2 3; do
    logged "^\[dump\] CPU $cpu: (here|in the kernel at|in a program at)" "CPU $cpu was not reported"
done
grep -aq '^\[dump\] CPU [0-9]*: did not answer' "$LOG.text" && fail "a CPU did not answer the NMI"
# The asking CPU's own backtrace: it is in the kernel, in the dump.
logged '^\[dump\]     #0  0x[0-9a-f]+  .*dump' "the asking CPU's backtrace does not show the dump"
logged '^\[dump\] [0-9]+ threads:$' "the threads were not listed"
logged '^\[dump\]   thread [0-9]+ "[^"]*" of kbd \(process [0-9]+\): running on CPU [0-3]$' "the keyboard's driver, which asked, is not listed as running"
logged '^\[dump\]   thread [0-9]+ "[^"]*" of shell \(process [0-9]+\): ' "the shell's thread is not listed"
logged '^\[dump\]   thread [0-9]+ "idle[^"]*" \(the kernel.s\): ' "the idle threads are not listed"
logged '^\[dump\] done$' "the dump did not finish"
# K223: the list is read a few threads at a time, nothing allocated
# (threads::report_all): every thread once, in order of number, across
# more than one batch of 8.
listed_in_order() { # listed_in_order TEXT: "yes" if the ids ascend, no repeats, more than 8
    grep -a '^\[dump\]   thread [0-9]* ' "$1" | sed 's/^\[dump\]   thread \([0-9]*\) .*/\1/' \
        | awk 'NR > 1 && $1 <= last { bad = 1 } { last = $1 } END { print (bad || NR <= 8) ? "no" : "yes" }'
}
[ "$(listed_in_order "$LOG.text")" = yes ] || fail "the threads were not listed once each, in order, past one batch (K223)"
# And the system goes on.
logged '^== end ==$' "the system did not go on after the dump"

# The USB keyboard: usbhid asks usb, usb asks the kernel.
tr -d '\r' < "$LOG.usb" > "$LOG.usb.text"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.usb.text" && fail "the kernel stopped (USB keyboard)"
grep -aEq '^\[usbhid\] Ctrl\+Alt\+SysRq: the kernel.s state, asked of usb' "$LOG.usb.text" || fail "usbhid did not take Ctrl+Alt+SysRq (log: $LOG.usb)"
[ "$(grep -ac '^\[dump\] the kernel.s state, asked from CPU [0-1] (Ctrl+Alt+SysRq): 2 CPUs' "$LOG.usb.text")" = 1 ] || fail "the USB keyboard's Ctrl+Alt+SysRq did not dump once (log: $LOG.usb)"
grep -aEq '^\[dump\]   thread [0-9]+ "[^"]*" of usb \(process [0-9]+\): running on CPU [0-1]$' "$LOG.usb.text" || fail "usb, which asked, is not listed as running (log: $LOG.usb)"
grep -aEq '^== end ==$' "$LOG.usb.text" || fail "the system did not go on after the USB keyboard's dump (log: $LOG.usb)"
said="4 CPUs and $(grep -ac '^\[dump\]   thread ' "$LOG.text") threads reported; the system went on; the USB keyboard's too"
# The virtio keyboard (AArch64): hid asks with its interrupt.
if [ -n "$A64_IMAGE" ]; then
    tr -d '\r' < "$LOG.a64" > "$LOG.a64.text"
    grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.a64.text" && fail "the kernel stopped (AArch64)"
    # hid's and the shell's lines anywhere on a line (test-robust-1): the
    # AArch64 serial line has the shell's prompt, and they can follow it.
    grep -aEq '\[hid\] Ctrl\+Alt\+SysRq: the kernel.s state' "$LOG.a64.text" || fail "hid did not take Ctrl+Alt+SysRq (log: $LOG.a64)"
    [ "$(grep -ac '^\[dump\] the kernel.s state, asked from CPU [0-1] (Ctrl+Alt+SysRq): 2 CPUs' "$LOG.a64.text")" = 1 ] || fail "the virtio keyboard's Ctrl+Alt+SysRq did not dump once (log: $LOG.a64)"
    # With a screen, what the shell prints is in its window, not on the
    # serial line: the shell's own line that it ran is the proof.
    # K223: AArch64's list too, by the same code - every thread once, in
    # order, the idle threads and hid (which asked) among them.
    grep -aEq '^\[dump\] [0-9]+ threads:$' "$LOG.a64.text" || fail "AArch64's threads were not listed (log: $LOG.a64)"
    grep -aEq '^\[dump\]   thread [0-9]+ "idle[^"]*" \(the kernel.s\): ' "$LOG.a64.text" || fail "AArch64's idle threads are not listed (log: $LOG.a64)"
    grep -aEq '^\[dump\]   thread [0-9]+ "[^"]*" of hid \(process [0-9]+\): ' "$LOG.a64.text" || fail "hid is not listed (log: $LOG.a64)"
    [ "$(listed_in_order "$LOG.a64.text")" = yes ] || fail "AArch64's threads were not listed once each, in order (log: $LOG.a64)"
    grep -aEq '^\[dump\] done$' "$LOG.a64.text" || fail "AArch64's dump did not finish (log: $LOG.a64)"
    grep -aEq '\[shell\] ran "echo == end =="$' "$LOG.a64.text" || fail "AArch64 did not go on after the dump (log: $LOG.a64)"
    said="$said; and AArch64's virtio keyboard's"
fi
echo "sysrq-test: $said"
