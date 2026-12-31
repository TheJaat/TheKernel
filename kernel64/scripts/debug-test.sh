#!/bin/sh
# debug-test.sh - the debugger (TheTaaJ K142): `debug` starts a program,
# and so holds its handle with the DEBUG right; it stops it, reads its
# registers and memory, sets a breakpoint where it runs, catches it
# there, and lets it go on past it.
#
#   usage: debug-test.sh ISO DISK LOG
#
# One PC with two CPUs and a test disk; `debug forever spin`, then:
#   stop            stopped as asked, at the loop's address (A)
#   regs            its registers
#   x pc 16         16 bytes of its code where it stopped (at a random place: K25)
#   break pc        a breakpoint at A
#   cont            it reaches the breakpoint at once (it loops there)
#   wait            stopped at a breakpoint, at A; regs: pc A+1 (after int3)
#   cont            the original byte back, pc at A: it goes on
#   stop            stopped as asked again - still looping, not crashed;
#                   the same thread id at all three stops (debug-kernel-1)
#   threads         its threads: the one, by that id
#   detach          the handle with DEBUG closed: the kernel lets the
#                   stopped thread go ("[debug] ... detached")
#   quit            it ends, killed by request (debug keeps KILL)
# Then the other way a debugger lets go - by ending: `debug forever for 500`
# (spin for 500 ticks, then exit with 0), `stop`, and Ctrl+C ends debug
# itself (`x 0 1` first: its refusal says the stop has been done). The
# kernel must detach it, and it then runs to its end.
# Between the two (round2-fixes-1's review): `stty tostop`, `debug yes &`
# - debug's first write stops its whole job, the debuggee too, which is
# in a process group of its own (APART) but not out of its job's
# terminal word - then `kill %1`: the shell's SIGKILL to the job's group
# must reach the apart debuggee, stopped there, or it stays stopped for
# ever. (`yes`, not forever: forever's detaches are counted below.)

set -u
ISO=$1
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
# The second regs, cont and stop wait with next: (test-robust-1): "pc",
# "going on" and "as asked" were printed by the first regs, cont and
# stop, so see: (anywhere in the log) let the next key go at once.
echo "Booting x86_64 for the debugger (log: $LOG)..."
DISK=$DISK SMP=2 KEYS="$(keys 'debug forever spin') ret see:debug:,started \
$(keys 'stop') ret see:stopped,as $(keys 'regs') ret see:flags $(keys 'x pc 16') ret see:0x \
$(keys 'break pc') ret see:a,breakpoint,at $(keys 'cont') ret see:going $(keys 'wait') ret see:at,a,breakpoint \
$(keys 'regs') ret next:pc $(keys 'cont') ret next:going,on $(keys 'stop') ret next:as,asked $(keys 'threads') ret see:threads: \
$(keys 'detach') ret see:detached $(keys 'quit') ret see:ended,it \
$(keys 'stty tostop') ret $(keys 'debug yes &') ret see:yes\":,stopped,by,SIGTTOU \
$(keys 'kill %1') ret see:yes\",ended,by,signal,9 $(keys 'stty -tostop') ret \
$(keys 'debug forever for 500') ret see:spin,for $(keys 'stop') ret $(keys 'x 0 1') ret see:cannot,read ctrl-c see~~:forever\",exited ~" \
    "$HERE/qemu-boot.sh" "$ISO" "$LOG" 60 > /dev/null 2> "$LOG.err"

has '^debug: started forever; commands: ' "debug did not start forever"
A=$(text | sed -n 's/^debug: thread [0-9]* of pid [0-9]* stopped as asked, at \(0x[0-9a-f]*\)$/\1/p' | head -1)
[ -n "$A" ] || fail "stop did not stop forever, as asked"
# The thread's id: the kernel's, the same at each of its stops.
T=$(text | sed -n 's/^debug: thread \([0-9]*\) of pid [0-9]* stopped as asked, at .*$/\1/p' | head -1)
has "^debug: thread $T: pc $A  sp 0x[0-9a-f]+  flags 0x[0-9a-f]+$" "regs did not give the stopped thread's pc ($A), sp and flags"
has '^ rax 0x[0-9a-f]{16}   rbx 0x[0-9a-f]{16}' "regs did not give the general registers"
has "^$A:( [0-9a-f]{2}){16}$" "x pc did not read 16 bytes of its code at $A"
has "^debug: a breakpoint at $A$" "break pc did not set a breakpoint at $A"
has "^debug: thread $T of pid [0-9]+ stopped at a breakpoint, at $A$" "forever did not stop at the breakpoint at $A"
B=$(printf '0x%x' $((A + 1)))
has "^debug: thread $T: pc $B  " "at the breakpoint, its pc was not just after the int3 ($B)"
[ "$(text | grep -acE "^debug: thread $T of pid [0-9]+ stopped as asked, at 0x[0-9a-f]+$")" -eq 2 ] \
    || fail "after the breakpoint, forever did not go on (a second stop), or its thread's id changed from $T"
has "^debug: 1 threads: $T$" "threads did not list the one thread, $T"
has '^debug: detached, it goes on undebugged$' "detach did not let go"
has '^\[debug\] [0-9]+ "forever" detached: 1 stopped threads let go; [0-9]+ touches of watched memory by the kernel not reported \(since the last detach, any process\)$' "the kernel did not detach forever, letting its stopped thread go"
has '^\[process\] [0-9]+ "forever" stopped: killed by request$' "quit did not end forever"
has '^\[process\] [0-9]+ "yes": stopped by SIGTTOU \(K45\)$' "debug yes & under tostop: the job's SIGTTOU did not stop the debuggee in its apart group"
has '^\[process\] [0-9]+ "yes" ended by signal 9 \(SIGKILL\)$' "kill %1 did not end the job's apart debuggee, stopped by SIGTTOU (the job's SIGKILL must reach it)"
has '^forever: spin for 500 ticks$' "debug did not start forever for 500"
[ "$(text | grep -acE '^\[debug\] [0-9]* "forever" detached: 1 stopped threads let go; [0-9]+ touches of watched memory by the kernel not reported \(since the last detach, any process\)$')" -eq 2 ] \
    || fail "debug ended, and the kernel did not detach the second forever"
has '^\[process\] [0-9]+ "forever" exited with code 0$' "the second forever, detached, did not run to its end (exit code 0)"
text | grep -aEq '"forever" killed: |KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED|^debug: [A-Za-z]+$' && fail "something failed"
echo "the debugger: stop, registers, memory, a breakpoint caught and gone past; thread $T by the same id throughout; detached; a background debuggee stopped with its job, ended by kill %1"
