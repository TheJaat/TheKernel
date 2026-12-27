#!/bin/sh
# debugwait-test.sh - the debugger stopping a program that waits inside
# a system call (K262, small-kernel-1): the kernel's STOP wakes the
# process's threads, and one waiting in a call records its stop there
# ("as asked, in a system call"), its call going on - never cut short,
# so the program sees nothing of it.
#
#   usage: debugwait-test.sh IMAGE DISK LOG
#
# One machine with two CPUs and a test disk (x86_64 through qemu-boot.sh;
# AArch64 through tools/on-aarch64.sh). Then:
#   debug forever nap 800   one sleep of 8 s
#     stop                  stopped where it sleeps, at once: its pc just
#                           after the `syscall` or `svc` (N)
#     regs                  its registers, pc N
#     cont                  it sleeps on
#     stop                  stopped in the call again, at N
#     step                  the call finishes; stopped just after it, at N
#     cont                  the nap was whole (exit code 0)
#   debug forever wait      a receive that never ends
#     stop, regs, cont, stop    stopped in the call each time, the
#                           receive never cut short
#     quit
set -u
IMAGE=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}
text() { tr -d '\r' < "$LOG"; }
has() { text | grep -aEq "$1" || fail "$2"; }
keys() { python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"; }

[ -f "$DISK" ] || fail "no test disk at $DISK"
echo "Booting for the debugger: programs stopped inside their system calls (log: $LOG)..."
DISK=$DISK SMP=2 KEYS="\
$(keys 'debug forever nap 800') ret see:one,nap,of $(keys 'stop') ret next:in,a,system,call $(keys 'regs') ret next:flags \
$(keys 'cont') ret next:going,on $(keys 'stop') ret next:in,a,system,call $(keys 'step') ret next~~:after,a,step \
$(keys 'cont') ret next~~:nap,was $(keys 'quit') ret next:ended,it \
$(keys 'debug forever wait') ret next:until,stopped $(keys 'stop') ret next:in,a,system,call $(keys 'regs') ret next:flags \
$(keys 'cont') ret next:going,on $(keys 'stop') ret next:in,a,system,call $(keys 'quit') ret next:ended,it ~" \
    "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 120 > /dev/null 2> "$LOG.err"

text | grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' && fail "the kernel stopped"
has '^debug: started forever; commands: ' "debug did not start forever"
N=$(text | sed -n 's/^debug: thread [0-9]* of pid [0-9]* stopped as asked, in a system call, at \(0x[0-9a-f]*\)$/\1/p' | head -1)
[ -n "$N" ] || fail "stop did not stop forever's nap where it sleeps, in its system call"
T=$(text | sed -n 's/^debug: thread \([0-9]*\) of pid [0-9]* stopped as asked, in a system call, at .*$/\1/p' | head -1)
has "^debug: thread $T: pc $N  sp 0x[0-9a-f]+  flags 0x[0-9a-f]+$" "regs did not give the napping thread's registers, its pc $N"
[ "$(text | grep -acE "^debug: thread $T of pid [0-9]+ stopped as asked, in a system call, at $N$")" -eq 2 ] \
    || fail "the second stop did not find the nap still in its call, at $N (cont must leave it sleeping)"
has "^debug: thread $T of pid [0-9]+ stopped after a step, at $N$" "step did not let the call finish and stop just after it, at $N"
has '^forever: the nap was whole after [0-9]+ ticks$' "the nap did not end whole"
text | grep -aq '^forever: the nap was cut short' && fail "the nap was cut short by the debugger's stops"
has '^\[process\] [0-9]+ "forever" exited with code 0$' "the nap's forever did not exit with 0"
[ "$(text | grep -acE '^debug: thread [0-9]+ of pid [0-9]+ stopped as asked, in a system call, at 0x[0-9a-f]+$')" -eq 4 ] \
    || fail "forever wait was not stopped in its receive twice"
text | grep -aq '^forever: the wait ended' && fail "the debugger's stop cut forever's receive short"
has '^\[process\] [0-9]+ "forever" stopped: killed by request$' "quit did not end forever wait"
text | grep -aEq '"forever" killed: |^debug: [A-Za-z]+$' && fail "something failed: $(text | grep -aE '"forever" killed: |^debug: [A-Za-z]+$' | head -1)"
slept=$(text | sed -n 's/^forever: the nap was whole after \([0-9]*\) ticks$/\1/p' | head -1)
echo "debugwait-test: a sleep and a receive stopped inside their calls (at $N), never cut short (the nap of 800 ticks whole, $slept), a step over the sleep's end"
