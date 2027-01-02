#!/bin/sh
# debugserver-test.sh - the host's gdb debugging a program on TheTaaJ
# (TheTaaJ K262, debug-server-1): debugserver on the machine, gdb on the
# host, QEMU's user network forwarding a host port to the machine's 1234.
#
#   usage: debugserver-test.sh IMAGE DISK LOG DEBUGEE
#
# DEBUGEE: debugee.c built -O0 -g, not stripped - on the disk as
# bin/debugee, and given to gdb here for its symbols and lines.
#
# Typed at the machine's shell:
#
#   debug debugee, then quit     started by debug (taaj::start): its
#                                three lines on the screen
#   debugserver --from 10.0.2.2 1234 debugee | cat
#   debugee                      itself, from the shell: the same lines
#
# 10.0.2.2 is the host, as QEMU's user network shows it: the only one
# debugserver lets in - and then only a connection whose first line is
# the session's secret (debug-auth-1), which debugserver writes only to
# an output that is not the screen: here a pipe into cat, on purpose, so
# that the log (cat's screen) carries it for this test to read. The
# secret goes into a file only this user may read, and gdb on the host
# connects through TheTaaJ's tools/debug-connect.py (DEBUG_CONNECT),
# which sends it first. When debugserver says it waits, gdb:
#
#   target remote, info registers rip     stopped at the program's entry
#                                         (debug-server-2: started stopped)
#   break main, continue                  stopped at main's first line
#   step                                  into square, n = 6
#   next, print result                    36
#   bt                                    square, called from main
#   watch counter, continue               a hardware watchpoint: the second
#                                         thread's store; info threads: two
#   hbreak twice, continue                a hardware breakpoint
#   stepi                                 by the CPU (op::STEP)
#   continue                              debugee exits with code 7
#
# The gdb session runs here in the background; its output is LOG.gdb.

set -u
IMAGE=$1
DISK=$2
LOG=$3
DEBUGEE=$4
HERE=$(dirname "$0")
# The host's side of debugserver's secret (debug-auth-1), TheTaaJ's.
DEBUG_CONNECT=${DEBUG_CONNECT:-$HERE/../../../tools/debug-connect.py}

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

# keys WORDS: a command line as the names of the keys that type it
# (key-names.py: the "|" of debug-auth-1's pipe too).
keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

command -v gdb > /dev/null || fail "this test needs gdb on the host (sudo apt install gdb)"
[ -f "$DEBUGEE" ] || fail "no $DEBUGEE"
[ -f "$DEBUG_CONNECT" ] || fail "no $DEBUG_CONNECT (TheTaaJ's tools/debug-connect.py)"

line() { # the line of debugee.c whose comment says TEXT
    grep -n "$1" "$HERE/debugee.c" | head -1 | cut -d: -f1
}
MAIN_LINE=$(line "main's first")
SQUARE_LINE=$(line "square's first")
NEXT_LINE=$(line "square's second")
STORE_LINE=$(line "worker's store")
TWICE_LINE=$(line "twice's")
# The program's entry, as its ELF says: where gdb must find it first.
ENTRY=$(readelf -h "$DEBUGEE" | awk '/Entry point address/ {print $4}')

port=$(python3 -I -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
# Before the connection (debug-connect.py's --then: the target is made
# between the two) and after it.
cat > "$LOG.gdbfirst" <<GDB
set pagination off
set confirm off
set width 0
file $DEBUGEE
GDB
cat > "$LOG.gdbscript" <<GDB
info registers rip
break main
continue
info line *\$pc
step
print n
next
info line *\$pc
print result
bt
watch counter
continue
info threads
delete 2
hbreak twice
continue
stepi
info registers rip
continue
GDB

rm -f "$LOG" "$LOG.gdb" "$LOG.secret"
# The gdb session, once debugserver says it waits - started with every
# descriptor above 2 closed (run under flock, this shell holds the test
# lock's), and stopped by the trap however this script ends.
helper=""
trap 'kill -TERM $helper 2>/dev/null' EXIT INT TERM
# The secret from debugserver's line in the log, into a file of mode 0600.
python3 -I -c 'import os, sys; os.closerange(3, os.sysconf("SC_OPEN_MAX")); os.execvp(sys.argv[1], sys.argv[1:])' sh -c '
    log=$1 first=$2 script=$3 out=$4 connect=$5 port=$6 secret=$7
    ticks=0
    until grep -aq "waiting for gdb on port" "$log" 2>/dev/null || [ $ticks -ge 3000 ]; do
        sleep 0.1
        ticks=$((ticks + 1))
    done
    (umask 077 && tr -d "\r" < "$log" | sed -n "s/.*debugserver: the secret for this session: \([0-9a-f]*\)\$/\1/p" | head -1 > "$secret")
    exec timeout 120 python3 -I "$connect" --secret-file "$secret" --gdb 127.0.0.1 "$port" -batch -nx -x "$first" --then -x "$script" > "$out" 2>&1 < /dev/null
' helper "$LOG" "$LOG.gdbfirst" "$LOG.gdbscript" "$LOG.gdb" "$DEBUG_CONNECT" "$port" "$LOG.secret" &
helper=$!

# debug's run first, so that the first "to stderr" is its program's.
KEYS="$(keys 'debug debugee') ret see:debugee:,to,stderr $(keys 'quit') ret ~ \
$(keys 'debugserver --from 10.0.2.2 1234 debugee | cat') ret see~~:debugserver:,debugee,exited,with,code ~ \
$(keys 'debugee') ret ~ $(keys 'echo debugger checked') ret ~"
echo "Booting x86_64 for debugserver, gdb on the host (log: $LOG)..."
DISK="$DISK" SMP=1 KEYS="$KEYS" QEMU_ARGS="-netdev user,id=n0,hostfwd=tcp:127.0.0.1:$port-:1234 -device virtio-net-pci,netdev=n0" \
    "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 60
# The session has ended with the program; let gdb finish writing.
wait $helper 2>/dev/null
helper=""

said() {
    grep -aEq "$1" "$2" || { echo "--- gdb said:"; cat "$LOG.gdb" 2>/dev/null; fail "$3"; }
}
said "^debugserver: debugee \(pid [0-9]+\) stopped (at its entry|at) 0x[0-9a-f]+; waiting for gdb on port 1234" "$LOG" "debugserver did not start the program stopped"
said "^debugserver: the secret for this session: [0-9a-f]{32}$" "$LOG" "debugserver did not write the session's secret to its pipe"
said "^debugserver: gdb connected" "$LOG" "gdb did not connect through the forwarded port, with the secret"
grep -aq "refused: \(no secret\|wrong secret\)" "$LOG" && fail "debugserver refused the client's secret: $(grep -a 'refused:' "$LOG" | head -1)"
said "^Breakpoint 1, main \(\) at .*debugee\.c:$MAIN_LINE" "$LOG.gdb" "gdb did not stop at main's first line ($MAIN_LINE)"
said "^square \(n=6\) at .*debugee\.c:$SQUARE_LINE" "$LOG.gdb" "step did not go into square, at its first line ($SQUARE_LINE), with n = 6"
said '^\$1 = 6$' "$LOG.gdb" "print n did not say 6"
said "^Line $NEXT_LINE of \".*debugee\.c\"" "$LOG.gdb" "next did not go on to square's second line ($NEXT_LINE)"
said '^\$2 = 36$' "$LOG.gdb" "print result did not say 36"
said "^#0  square \(n=6\) at .*debugee\.c:$NEXT_LINE" "$LOG.gdb" "bt did not show square first"
said "^#1  0x[0-9a-f]+ in main \(\) at .*debugee\.c:$MAIN_LINE" "$LOG.gdb" "bt did not show main, which called square"
# debug-server-2: the entry, threads, hardware slots, the CPU's step.
# Where the program was put (aslr-c-1: a C program is position-
# independent, at a random place): debugserver's stop, its bias from the
# ELF's entry a whole number of pages (0 with "aslr=off"). The debugger
# must stop there and name it _start - which it can only do if qOffsets
# moved the program's symbols by that bias.
AT=$(tr -d '\r' < "$LOG" | sed -n 's/^debugserver: debugee (pid [0-9]*) stopped at its entry \(0x[0-9a-f]*\);.*/\1/p' | head -1)
[ -n "$AT" ] || fail "debugserver did not start the program stopped at its entry"
[ $(( (AT - ENTRY) % 4096 )) -eq 0 ] || fail "the program's entry $AT is not its ELF's $ENTRY moved by whole pages"
said "^rip +$AT +$AT <_start>" "$LOG.gdb" "gdb did not find the program at its entry ($AT, named _start)"
said "^Hardware watchpoint 2: counter" "$LOG.gdb" "watch counter was not a hardware watchpoint"
said "^New value = 7" "$LOG.gdb" "the watchpoint did not stop the second thread's store"
said "^worker \(unused=.*\) at .*debugee\.c:$STORE_LINE|^worker \(unused=.*\) at .*debugee\.c:$((STORE_LINE + 1))" "$LOG.gdb" "the watchpoint's stop was not in worker, at its store"
threads=$(grep -acE '^\*? +[0-9]+ +Thread ' "$LOG.gdb")
[ "$threads" -eq 2 ] || { cat "$LOG.gdb"; fail "info threads listed $threads threads, not 2 (main and worker)"; }
said "^Hardware assisted breakpoint 3 at 0x[0-9a-f]+: file .*debugee\.c, line $TWICE_LINE" "$LOG.gdb" "hbreak was not a hardware breakpoint"
# (With two threads known, gdb says which: "Thread 1 hit Breakpoint 3".)
said "^(Thread [0-9]+ hit )?Breakpoint 3, twice \(n=36\) at .*debugee\.c:$TWICE_LINE" "$LOG.gdb" "the hardware breakpoint did not stop at twice"
said "^debugserver: stepping by the CPU \(op::STEP\)" "$LOG" "stepi did not step by the CPU"
said '^\[Inferior 1 \(.*\) exited with code 07\]' "$LOG.gdb" "the program did not finish with its exit code (7) under gdb"
# The program's own output, each of its three ways, from each of the
# three runs: the shell's, debug's and debugserver's. A program started
# through taaj::start (debug, debugserver) once printed nothing here: its
# output was the screen, but it was not told so, and what it printed
# went to the screen without its copy to the kernel's log, which is
# this log (TheTaaJ start-stdout-1).
for what in 'debugee: 36' 'debugee: written' 'debugee: to stderr'; do
    count=$(grep -ac "^$what" "$LOG")
    [ "$count" -ge 3 ] || fail "\"$what\" was printed $count times, not 3: once from the shell, once under debug, once under debugserver"
done
said '^debugserver: debugee exited with code 7' "$LOG" "debugserver did not see the program end"
said '^debugger checked' "$LOG" "the shell did not go on after debugserver"
exit 0
