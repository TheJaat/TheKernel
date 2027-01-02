#!/bin/sh
# lldb-test.sh - the host's LLDB debugging a program on TheTaaJ (TheTaaJ
# lldb-1): debugserver on the machine, lldb on the host through its
# gdb-remote plugin, QEMU's user network forwarding a host port to the
# machine's 1234. debugserver-test.sh is the same with gdb.
#
#   usage: lldb-test.sh ARCH IMAGE DISK LOG DEBUGEE
#
# ARCH: x86_64 or aarch64.
#
# DEBUGEE: debugee.c built -O0 -g, not stripped - on the disk as
# bin/debugee, and given to lldb here for its symbols and lines.
#
# LLDB: the lldb to run (default: lldb on the PATH; LLDB_LIBRARY_PATH, if
# set, is its LD_LIBRARY_PATH - for one unpacked without installing).
#
# Typed at the machine's shell:
#
#   debugserver --from 10.0.2.2 1234 debugee | cat
#
# debugserver takes only a connection whose first line is the session's
# secret (debug-auth-1), written only to an output that is not the
# screen: here a pipe into cat, on purpose, so that the log carries it
# for this test to read (on AArch64 too, whose terminal is serial). The
# secret goes into a file only this user may read, and lldb connects
# through TheTaaJ's tools/debug-connect.py (DEBUG_CONNECT), which sends
# it first. When debugserver waits, lldb on the host, in batch mode (-b):
#
#   target create, gdb-remote             stopped at the program's entry
#   register read pc                      that entry
#   breakpoint set -n square, continue    stopped in square, line and n = 6
#   bt                                    square, called from main, from
#                                         libc's start, ending at _start
#   memory region 0                       not mapped (qMemoryRegionInfo)
#   frame variable n                      (int) n = 6
#   next, frame variable result           (int) result = 36
#   step out (finish), continue           debugee exits with status 7
#
# The lldb session runs here in the background; its output is LOG.lldb,
# and the packets it sent and got are LOG.packets.

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
DEBUGEE=$5
HERE=$(dirname "$0")
LLDB=${LLDB:-lldb}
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

command -v "$LLDB" > /dev/null || fail "this test needs lldb on the host (sudo apt install lldb, or LLDB=PATH)"
[ -f "$DEBUGEE" ] || fail "no $DEBUGEE"
[ -f "$DEBUG_CONNECT" ] || fail "no $DEBUG_CONNECT (TheTaaJ's tools/debug-connect.py)"

line() { # the line of debugee.c whose comment says TEXT
    grep -n "$1" "$HERE/debugee.c" | head -1 | cut -d: -f1
}
MAIN_LINE=$(line "main's first")
SQUARE_LINE=$(line "square's first")
NEXT_LINE=$(line "square's second")
ENTRY=$(readelf -h "$DEBUGEE" | awk '/Entry point address/ {print $4}')
# The program counter, as lldb names it (qRegisterInfo).
PC=rip
[ "$ARCH" = aarch64 ] && PC=pc

port=$(python3 -I -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
# Before the connection (debug-connect.py's --then: it is made between
# the two) and after it.
cat > "$LOG.lldbfirst" <<LLDB
settings set auto-confirm true
settings set use-color false
log enable -f $LOG.packets gdb-remote packets
target create $DEBUGEE
LLDB
cat > "$LOG.lldbscript" <<LLDB
register read pc
breakpoint set -n square
continue
bt
memory region 0
frame variable n
next
frame variable result
finish
continue
LLDB

rm -f "$LOG" "$LOG.lldb" "$LOG.packets" "$LOG.secret"
# The lldb session, once debugserver says it waits - started with every
# descriptor above 2 closed (run under flock, this shell holds the test
# lock's), and stopped by the trap however this script ends.
helper=""
trap 'kill -TERM $helper 2>/dev/null' EXIT INT TERM
python3 -I -c 'import os, sys; os.closerange(3, os.sysconf("SC_OPEN_MAX")); os.execvp(sys.argv[1], sys.argv[1:])' sh -c '
    log=$1 script=$2 out=$3 lldb=$4 first=$5 connect=$6 port=$7 secret=$8
    ticks=0
    until grep -aq "waiting for gdb on port" "$log" 2>/dev/null || [ $ticks -ge 3000 ]; do
        sleep 0.1
        ticks=$((ticks + 1))
    done
    if [ -n "${LLDB_LIBRARY_PATH:-}" ]; then
        LD_LIBRARY_PATH=$LLDB_LIBRARY_PATH
        export LD_LIBRARY_PATH
    fi
    # The secret from debugserver'"'"'s line in the log, into a file of
    # mode 0600; debug-connect.py runs $LLDB.
    (umask 077 && tr -d "\r" < "$log" | sed -n "s/.*debugserver: the secret for this session: \([0-9a-f]*\)\$/\1/p" | head -1 > "$secret")
    LLDB=$lldb
    export LLDB
    exec timeout 120 python3 -I "$connect" --secret-file "$secret" --lldb 127.0.0.1 "$port" -b --no-lldbinit -s "$first" --then -s "$script" > "$out" 2>&1 < /dev/null
' helper "$LOG" "$LOG.lldbscript" "$LOG.lldb" "$LLDB" "$LOG.lldbfirst" "$DEBUG_CONNECT" "$port" "$LOG.secret" &
helper=$!

KEYS="$(keys 'debugserver --from 10.0.2.2 1234 debugee | cat') ret see~~:debugserver:,debugee,exited,with,code ~ \
$(keys 'echo debugger checked') ret ~"
NETDEV="user,id=n0,hostfwd=tcp:127.0.0.1:$port-:1234"
echo "Booting $ARCH for debugserver, lldb on the host (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$KEYS" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0 -netdev $NETDEV -device virtio-net-device,netdev=n0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 60
else
    DISK="$DISK" SMP=1 KEYS="$KEYS" QEMU_ARGS="-netdev $NETDEV -device virtio-net-pci,netdev=n0" \
        "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 60
fi
wait $helper 2>/dev/null
helper=""

said() {
    grep -aEq "$1" "$2" || { echo "--- lldb said:"; cat "$LOG.lldb" 2>/dev/null; fail "$3"; }
}
# Where the program was put (aslr-c-1: a C program is position-
# independent, at a random place): debugserver's stop, its bias from the
# ELF's entry a whole number of pages (0 with "aslr=off"). lldb
# must stop there and name it _start - which it can only do if qOffsets
# moved the program's symbols by that bias.
# The guest's lines are not anchored: the prompt or a typed key may
# come first on one (aarch64: "taaj:/> debugserver: ...", m4-all-1's
# night test). lldb's own output (.lldb) is the host's, and stays so.
AT=$(tr -d '\r' < "$LOG" | sed -n 's/.*debugserver: debugee (pid [0-9]*) stopped at its entry \(0x[0-9a-f]*\);.*/\1/p' | head -1)
[ -n "$AT" ] || fail "debugserver did not start the program stopped at its entry"
[ $(( (AT - ENTRY) % 4096 )) -eq 0 ] || fail "the program's entry $AT is not its ELF's $ENTRY moved by whole pages"
said "debugserver: debugee \(pid [0-9]+\) stopped at its entry $AT; waiting for gdb on port 1234" "$LOG" "debugserver did not start the program stopped at its entry"
said "debugserver: the secret for this session: [0-9a-f]{32}" "$LOG" "debugserver did not write the session's secret to its pipe"
said "debugserver: gdb connected" "$LOG" "lldb did not connect through the forwarded port, with the secret"
grep -aq "refused: \(no secret\|wrong secret\)" "$LOG" && fail "debugserver refused the client's secret: $(grep -a 'refused:' "$LOG" | head -1)"
said "$PC = 0x0*${AT#0x} +debugee\`_start" "$LOG.lldb" "lldb did not find the program at its entry ($AT, named _start)"
said "^Breakpoint 1: where = debugee\`square .* at debugee\.c:$SQUARE_LINE" "$LOG.lldb" "lldb did not put a breakpoint at square's first line ($SQUARE_LINE)"
said "stop reason = breakpoint 1\.1" "$LOG.lldb" "the program did not stop at the breakpoint"
said "frame #0: 0x[0-9a-f]+ debugee\`square\(n=6\) at debugee\.c:$SQUARE_LINE" "$LOG.lldb" "bt did not show square (n=6) first"
said "frame #1: 0x[0-9a-f]+ debugee\`main at debugee\.c:$MAIN_LINE" "$LOG.lldb" "bt did not show main, which called square"
# The stack ends at _start, which ends the frame chain (lldb-1): before,
# lldb went on to whatever the kernel left above the first frame
# (frames at 0xc and beyond). On AArch64 libc is built without frame
# pointers, so __taaj_c_start keeps no frame record of its own: lldb
# takes _start's record of zeros as its and ends there, without showing
# _start - but at no address that is no function's.
# Between main and __taaj_c_start is libc's c::begin since night-b2 (a
# function of its own, for its small frame): frame 2 is either, as the
# compiler may put one into the other, and _start is last whatever its
# number (night-b7: both lldb tests failed on the number).
said "frame #2: 0x[0-9a-f]+ debugee\`(c::begin|__taaj_c_start)" "$LOG.lldb" "bt did not show libc's start under main"
[ "$ARCH" = aarch64 ] || said "frame #[34]: 0x[0-9a-f]+ debugee\`_start" "$LOG.lldb" "bt did not end at _start"
! awk '/frame #[0-9]+:/ { if (last && !/frame #0:/) bad = 1; last = /frame #[1-9][0-9]*: 0x[0-9a-f]+ debugee`_start/ } END { exit !bad }' "$LOG.lldb" \
    && ! grep -aEq "frame #5:|frame #[0-9]+: 0x[0-9a-f]+ *$" "$LOG.lldb" || { cat "$LOG.lldb"; fail "bt went on past _start, to an address that is no function's"; }
said '^\[0x0+-0x0+1000\) ---' "$LOG.lldb" "memory region 0 did not say the first page is not mapped (qMemoryRegionInfo)"
said '^\(int\) n = 6$' "$LOG.lldb" "frame variable n did not say 6"
said "debugee\`square\(n=6\) at debugee\.c:$NEXT_LINE" "$LOG.lldb" "next did not go on to square's second line ($NEXT_LINE)"
said '^\(int\) result = 36$' "$LOG.lldb" "frame variable result did not say 36"
said "Return value: \(int\) \\\$0 = 36" "$LOG.lldb" "finish did not return to main with 36"
said "^Process [0-9]+ exited with status = 7" "$LOG.lldb" "the program did not finish with its exit code (7) under lldb"
said 'debugserver: debugee exited with code 7' "$LOG" "debugserver did not see the program end"
said 'debugger checked' "$LOG" "the shell did not go on after debugserver"
exit 0
