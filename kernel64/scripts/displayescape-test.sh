#!/bin/sh
# displayescape-test.sh - the sandbox-escape fuzzer's window step (TheTaaJ
# K248, displayescape-1, with ime-credit-1): a program holding only
# "windows" tries every way past the window server to another window,
# on the desktop (user/src/bin/displayescape.rs).
#
#   usage: displayescape-test.sh ARCH IMAGE DISK LOG [ROUNDS [WAIT [SEED]]]
#
# Typed in the terminal: `displayescape ROUNDS WAIT SEED &`. It opens its
# victim, then its attacker, which claims the input method's role - the
# display puts it away, and the focus goes back to the victim. While it
# waits, Ctrl+Space turns the input method on (typing into the victim)
# and off again - the hole ime-credit-1 closed: before it, that made the
# victim the input method's target for good. Then it types with no key
# of the user's to answer, and makes the rest of its attempts.
#
# Checked: the input method was turned on into the victim's window and
# off; the display refused the text typed with no key to answer; the
# verdict "every one refused; the window server still serves"; nothing
# ESCAPED; neither the kernel nor the display stopped; the terminal's
# shell answers afterwards. displayescape's exit 77 is an escape, 2 no
# window server.

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
ROUNDS=${5:-200}
WAIT=${6:-3000}
SEED=${7:-1}
HERE=$(cd "$(dirname "$0")" && pwd)

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

said() { grep -aEq "$1" "$LOG" || fail "$2"; }

# Ctrl+Space only once displayescape waits for it (its WAIT is ticks,
# and the loop ends as soon as the input method is off again); the
# verdict can take a while under emulation, after its ROUNDS random
# messages.
steps="see:[shell],ready $(keys "displayescape $ROUNDS $WAIT $SEED &") ret"
steps="$steps see~~:waiting,$WAIT,ticks,for"
steps="$steps ctrl-spc see:[display],input,method,on ctrl-spc see:[display],input,method,off"
steps="$steps see~~:the,window,server,still,serves $(keys 'echo still here') ret ~"

echo "Booting $ARCH for the window-escape fuzzer: $ROUNDS random messages, seed $SEED (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    SCREEN=1 KEYS="$steps" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0 \
-device ramfb -device virtio-keyboard-device -device virtio-tablet-device" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 600
else
    DISK="$DISK" SMP=1 KEYS="$steps" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 600
fi

! grep -aq "KERNEL PANIC\|CPU EXCEPTION" "$LOG" || { sed -n '/KERNEL PANIC\|CPU EXCEPTION/,$p' "$LOG" | head -30; fail "the kernel stopped"; }
if grep -aq "ESCAPED" "$LOG"; then
    grep -a "ESCAPED" "$LOG" | head -20
    fail "a program got past the window server"
fi
! grep -aq "display ended with code\|\[display\] .*panicked" "$LOG" || { grep -a "display ended with code\|panicked" "$LOG" | head -3; fail "the display stopped while the fuzzer ran"; }
grep -aE "displayescape: |\[display\] (input method|window [0-9]+ (is|wants to be) the input method|window [0-9]+, the input method)" "$LOG" | head -30

said '\[display\] window [0-9]+ "victim" opened' "displayescape did not open its victim (no window server?)"
VICTIM=$(grep -aoE '\[display\] window [0-9]+ "victim" opened' "$LOG" | tail -n 1 | sed 's/.*window \([0-9]*\) .*/\1/')
said '\[display\] window [0-9]+ is the input method: Ctrl\+Space turns it on' "the attacker did not get the input method's role"
# displayescape's own lines are judged as its log gives them
# (`[displayescape] ...`): on AArch64, with a screen, its standard output
# is in term's window, and only the log is on the serial line.
said "\\[displayescape\\] displayescape: the input method, waiting $WAIT ticks" "displayescape did not wait for Ctrl+Space"
said "\\[display\\] input method on, typing into window $VICTIM\b" "Ctrl+Space did not turn the input method on into the victim's window ($VICTIM)"
said "\\[display\\] input method off, typing into window $VICTIM\b" "Ctrl+Space did not turn the input method off again"
! grep -aq "displayescape: the input method was not turned on and off" "$LOG" || fail "displayescape did not see the input method turned on and off"
said "\\[display\\] window [0-9]+, the input method, typed [0-9]+ bytes with no key of the user's to answer: refused" \
    "the display did not refuse what the input method typed with no key to answer (ime-credit-1)"
said "\\[displayescape\\] displayescape: Commit as the input method, no key to answer: refused" "the input method's Commits were not judged refused"
said "\\[displayescape\\] displayescape: [0-9]+ attempts \\(and $ROUNDS random messages\\), every one refused; the window server still serves" \
    "displayescape did not finish clean"
said '\[shell\] ran "echo still here"' "the shell did not answer after the fuzzer"
grep -aE "displayescape: [0-9]+ attempts" "$LOG"
