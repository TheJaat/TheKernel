#!/bin/bash
# memory-manager-test.sh - a machine with no memory left ends the program
# that took it, and nothing else (K86, memory-manager-1): 256 MiB, where
#
#   a quiet program holds 40 MiB and uses the file service all the while
#   one program takes memory until it is ended; then again; then two at
#   once - and while the shell still holds those two, a third must find
#   their memory free
#   the shell runs a program after each
#   one program holds memory, quiet, while another has the kernel write
#   memory it never touched (RANDOM): the system call waits for memd to
#   end the holder, and goes on (K86's rest, memory-wait-1)
#   memd itself is stopped: the kernel ends whoever asks next, as it did
#   before there was one, and the machine goes on
#
#   usage: memory-manager-test.sh ARCH IMAGE DISK LOG

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
HERE=$(cd "$(dirname "$0")" && pwd)

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}
typed() { # typed COMMAND...: each, and Enter, and quiet after it
    for command in "$@"; do
        python3 -I "$HERE/key-names.py" "$command" || fail "no keys for: $command"
        echo "ret ~"
    done
}

[ -f "$DISK" ] || fail "no test disk at $DISK"
KEYS="$(typed 'with files memuser quiet 40 &') see:memuser:,quiet,with \
$(typed 'echo == one ==' 'memuser grab') ~~ $(typed 'ls' 'echo == two ==' 'memuser grab') ~~ \
$(typed 'ls' 'echo == three ==' 'with files memuser grab memuser.go &' 'with files memuser grab memuser.go &' 'with files memuser back memuser.go') \
see~~:has,what,the,ended ~~ ~~ \
$(typed 'ls' 'echo == services ==' 'service list' 'write memuser.done yes') see:quiet,to,the,end ~ \
$(typed 'echo == calls ==' 'memuser hold &') see~~:memory,low $(typed 'memuser call 32') see~~:written,by,the,kernel ~ \
$(typed 'echo == without ==' 'service stop memd' 'memuser grab') ~~ \
$(typed 'service start memd' 'cat welcome' 'echo == end ==')"
KEYS=$(echo "$KEYS" | tr '\n' ' ')

echo "Booting $ARCH with 256 MiB and running it out of memory, five programs at it (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    MEMORY=256M KEYS="$KEYS" QEMU_ARGS="-smp 2 -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 300 > /dev/null 2>&1
else
    MEMORY=256M SMP=2 DISK="$DISK" KEYS="$KEYS" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 300 > /dev/null 2>&1
fi

text=$LOG.text
tr -d '\r' < "$LOG" > "$text"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$text" && fail "the kernel stopped"
grep -aEq '(^|> )== end ==$' "$text" || fail "the steps did not all run"
grep -aq '\[memd\] ready' "$text" || fail "memd did not start"
part() { # part NAME: the lines from its mark to the next
    awk -v start="== $1 ==" 'index($0, start) && substr($0, length($0) - length(start) + 1) == start && !/echo/ { on = 1; next } /(^|> )== [a-z]+ ==$/ { on = 0 } on' "$text"
}
chosen='\[memd\] no memory left: [0-9]+ "memuser" ended, which had [0-9]+ MiB'
for each in one:1 two:1 three:3; do
    [ "$(part "${each%:*}" | grep -acE "$chosen")" = "${each#*:}" ] || fail "part ${each%:*}: memd did not end the program that took the memory, each of them once"
    part "${each%:*}" | grep -aEq '(^| )welcome( |$)' || fail "part ${each%:*}: the shell started no program afterwards"
done
# 64 MiB (memuser.rs's `back`): the grabbers held all there was; 100
# left no margin on 256 MiB (stack-batch-2: 99 on main, 94-96 with it).
part three | grep -aq "memuser: has what the ended ones had, 64 MiB" || fail "part three: an ended program's memory did not come back while the shell held its handle"
# A system call that found no memory waited, and went on: memd ended the
# quiet holder (not the caller, which asked for far less), and the
# kernel's own line says the call waited.
# (No "^": the holder runs in the background, and its line can land
# after the shell's prompt - "taaj:/> memuser: holding 207 MiB", AArch64
# in the full test of 2026-12-16; bigmem-test's hold does the same.)
part calls | grep -aq 'memuser: holding [0-9]* MiB, memory low' || fail "part calls: the holder did not take memory until it ran low"
part calls | grep -aq '^memuser: call: RANDOM refused' && fail "part calls: a system call was refused memory instead of waiting: $(part calls | grep -a 'RANDOM refused')"
[ "$(part calls | grep -acE "$chosen")" = 1 ] || fail "part calls: memd did not end the holder, once"
part calls | grep -aq '^memuser: call: 32 MiB written by the kernel, every page' || fail "part calls: the system calls did not all finish"
part calls | grep -aEq '\[memory\] [0-9]+ "memuser": a system call waited [0-9]+ ms for memory, and went on' \
    || fail "part calls: no system call waited for memory (the test did not run memory out inside one)"
# From memd's start: before it, the kernel's own tests end programs on
# purpose.
before=$(awk '/== without ==$/ { exit } /\[memd\] ready/ { on = 1 } on' "$text")
# Nobody else was ended: no service, not the quiet one, nobody by the
# kernel for asking next. (The quiet one has 40 MiB and more; one that
# was ended for having the most had far more.)
echo "$before" | grep -a 'killed: ' | grep -av '"memuser" killed: out of memory - the machine has none left, and it was chosen, with [0-9]* MiB' | grep -a . && fail "another program was ended"
echo "$before" | grep -aE 'restarting it|has not answered|gave up on' && fail "a service did not live through it"
echo "$before" | grep -aq '^memuser: was refused memory' && fail "a program was refused memory, not ended"
grep -aEq 'memuser: quiet to the end: every byte kept; [0-9]+ rounds with the file service, 0 not as they should be$' "$text" \
    || fail "the quiet program lost its memory, or the file service: $(grep -a 'memuser: quiet to' "$text")"
# Without memd: the kernel's old way.
part without | grep -aEq 'killed: out of memory - the machine has none left$' || fail "without memd nobody was ended"
part without | grep -aEq '^memd started$' || fail "memd was not started again"
grep -aEo '\[memd\] no memory left: .*' "$text"
rm -f "$text"
echo "out of memory six times on $ARCH (once inside a system call, which waited): each time the program that had taken it was ended, and no service and no quiet program; without memd the machine lives on too"
