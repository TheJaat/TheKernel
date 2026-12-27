#!/bin/sh
# init-hang-test.sh - init, the supervisor of every service, hung (E3,
# init-hang-1): keeper sees that it says nothing, stops it and starts it
# again, and nothing is lost meanwhile.
#
#   usage: init-hang-test.sh ISO DISK LOG
#
# One CPU, and the hang is a loop that never waits: the worst case, as
# keeper has to get its turn on the same CPU. Typed:
#
#   a program started in the background, that outlives init
#   `service stall init`; then, while init is hung: the shell's own echo,
#   a file written by the shell, and `ls`, which asks init for a program -
#   answered by the next init
#   `service stop` and `start` of a service: adopted, and supervised
#   the registry, the other service everything depends on, crashed while
#   a program runs: the program goes on finding its services, through the
#   registry's hold (registry-hold-1, user/src/bin/namesurvive.rs), and it
#   may not crash the registry itself
#   hung again: started again again
#   `poweroff`: the services stopped in order by an init that was itself
#   started twice; keeper does not take that for a hang

set -u
ISO=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}
typed() { # typed COMMAND...: each a line
    for command in "$@"; do
        python3 -I "$HERE/key-names.py" "$command" || fail "no keys for: $command"
        echo "ret ~"
    done
}
hung() { echo "$(python3 -I "$HERE/key-names.py" 'service stall init') ret next:nothing,from,now,on ~"; }

[ -f "$DISK.long" ] || fail "no test disk at $DISK"
KEYS="$(typed 'forever sleep &' 'echo == one ==') $(hung) $(typed 'echo still here' 'echo kept > during' 'ls') next~~:adopted ~~ \
$(typed 'cat during' 'ps' 'service stop dev' 'service start dev' 'service status dev' 'service kill shell' 'service kill dev') see:dev,ended,with ~ $(typed 'service status dev' 'with files namesurvive &') see:namesurvive:,waiting \
$(typed 'registry crash') see:namespaces,taken,back $(typed 'write crashed yes') see:answer,as,before $(typed 'ls' 'echo == two ==') $(hung) next~~:adopted ~~ \
$(typed 'cat welcome' 'echo == end ==') $(python3 -I "$HERE/key-names.py" 'poweroff') ret ~~"

echo "Booting on one CPU and hanging init, twice (log: $LOG)..."
DISK="$DISK" SMP=1 KEYS="$(echo "$KEYS" | tr '\n' ' ')" QEMU_ARGS="-machine q35" "$HERE/qemu-boot.sh" "$ISO" "$LOG" 150 > /dev/null 2> "$LOG.err"

text=$LOG.text
tr -d '\r' < "$LOG" > "$text"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$text" && fail "the kernel stopped"
grep -aEq '(^|> )== end ==$' "$text" || fail "the steps did not all run"
count() { # count NUMBER PATTERN WHY
    [ "$(grep -acE "$2" "$text")" = "$1" ] || fail "$3"
}
# Not always at the line's start either: `service stall init`'s own
# "init does nothing from now on" (no newline yet) can come just before
# init's line (stack-night-3: "...from now on[init] asked to hang: ...").
count 2 '(^|> |from now on)\[init\] asked to hang: doing nothing from now on$' "init did not hang twice"
count 2 '(^|> )\[keeper\] init does not answer - stopping it$' "keeper did not stop a hung init, each time and only then"
count 2 '(^|> )\[keeper\] init ended \(code -?[0-9]+\) - starting it again$' "keeper did not start init again"
count 2 '(^|> )\[init\] adopted, still running:.* registry .*shell' "the next init did not adopt the services"
count 0 'could not (stop|start) init' "keeper said it could not"
count 2 'ended with code' "a service ended with init"
# A crash put in (service-kill-1): the service's, counted as one; never
# the shell's. Not at the line's start: the shell's "dev killed" can come
# on the serial line just before init's line, with no line between
# (inithang64-test, test64 of 2026-12-22: "dev killed[init] dev ended ...").
count 1 '(^|killed|> )\[init\] dev ended with code -1001 - restarting it$' "service kill dev did not end it, once"
grep -aEq '(^|> )dev running, restarted once' "$text" || fail "a killed service was not started again, or not counted"
grep -aEq '(^|> )service: shell is not killed: the system runs on it' "$text" || fail "service kill shell was not refused"
count 1 '(^|> )\[init\] registry ended with code 1 - restarting it$' "the registry was not crashed once and started again"
# The registry: what it had given running programs, it gives again.
count 1 '(^|> )\[registry\] namesurvive may not ask for a crash$' "a program was let crash the registry"
grep -aEq '(^|> )\[registry\] started again: [2-9] programs. namespaces taken back$' "$text" || fail "the registry did not take back what it had given the running programs"
grep -aEq '(^|> )namesurvive: both namespaces answer as before$' "$text" || fail "a running program lost its services with the registry"
grep -aq 'could not be taken back' "$text" && fail "a namespace was lost"
# Between the hang and the next init: the shell worked by itself.
between=$(awk '/asked to hang/ { n++ } /init ended/ && n == 1 { exit } n == 1' "$text")
echo "$between" | grep -aEq '(^|> )still here$' || fail "the shell did not answer while init was hung"
grep -aEq '(^|> )kept$' "$text" || fail "a file written while init was hung was lost"
# `ls`, asked of the hung init, was answered by the next one.
grep -aEq '(^| )welcome( |$)' "$text" || fail "the program asked for while init was hung was not started"
grep -aE '^ *[0-9]+ ' "$text" | grep -aq 'forever' || fail "the program in the background did not outlive init"
grep -aEq '(^|> )dev stopped$' "$text" && grep -aEq '(^|> )dev started$' "$text" || fail "the next init did not supervise the services"
# Switched off in order, by the third init.
grep -aEq '(^|> )\[init\] switching off: stopping the services$' "$text" || fail "poweroff did not begin"
grep -aEq '(^|> )\[init\] stopped registry' "$text" || fail "the services were not stopped in order"
grep -aq 'could not finish' "$text" && fail "the machine was not switched off"
rm -f "$text" "$LOG.err"
echo "init hung twice on the only CPU, was stopped and started again by keeper within its limit, and nothing was lost: the services, a program, a file, and what was asked of init meanwhile; the registry crashed and a running program still found its services"
