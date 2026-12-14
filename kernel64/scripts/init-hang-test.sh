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
$(typed 'cat during' 'ps' 'service stop dev' 'service start dev' 'service status dev' 'echo == two ==') $(hung) next~~:adopted ~~ \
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
count 2 '^\[init\] asked to hang: doing nothing from now on$' "init did not hang twice"
count 2 '^\[keeper\] init does not answer - stopping it$' "keeper did not stop a hung init, each time and only then"
count 2 '^\[keeper\] init ended \(code -?[0-9]+\) - starting it again$' "keeper did not start init again"
count 2 '^\[init\] adopted, still running:.* registry .*shell' "the next init did not adopt the services"
count 0 'could not (stop|start) init' "keeper said it could not"
count 0 'ended with code' "a service ended with init"
# Between the hang and the next init: the shell worked by itself.
between=$(awk '/asked to hang/ { n++ } /init ended/ && n == 1 { exit } n == 1' "$text")
echo "$between" | grep -aq '^still here$' || fail "the shell did not answer while init was hung"
grep -aq '^kept$' "$text" || fail "a file written while init was hung was lost"
# `ls`, asked of the hung init, was answered by the next one.
grep -aEq '(^| )welcome( |$)' "$text" || fail "the program asked for while init was hung was not started"
grep -aE '^ *[0-9]+ ' "$text" | grep -aq 'forever' || fail "the program in the background did not outlive init"
grep -aEq '^dev stopped$' "$text" && grep -aEq '^dev started$' "$text" || fail "the next init did not supervise the services"
# Switched off in order, by the third init.
grep -aq '^\[init\] switching off: stopping the services$' "$text" || fail "poweroff did not begin"
grep -aq '^\[init\] stopped registry' "$text" || fail "the services were not stopped in order"
grep -aq 'could not finish' "$text" && fail "the machine was not switched off"
rm -f "$text" "$LOG.err"
echo "init hung twice on the only CPU, was stopped and started again by keeper within its limit, and nothing was lost: the services, a program, a file, and what was asked of init meanwhile"
