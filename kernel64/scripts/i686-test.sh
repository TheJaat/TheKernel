#!/bin/sh
# i686-test.sh - boots the 32-bit kernel (K175) in QEMU's PC, and checks
# what it says.
#
#   usage: i686-test.sh KERNEL OUT
#
# KERNEL is the ELF `make kernel-i686` makes, booted by QEMU's own
# multiboot loader (`-kernel`); OUT a directory for the logs.
#
# The boots:
#   checks  one CPU, `noinit`: the kernel's checks - memory, interrupts,
#           threads, the FP state - and the programs' (user mode, ctls
#           for the C library's thread-locals, IPC, files, kill); then
#           the machine is switched off through the FADT, which ends
#           QEMU
#   init    no `noinit`: keeper and init start, with COM1's driver and
#           the shell; a command is typed at the prompt, through QEMU's
#           serial line, and its answer must come back
set -eu

KERNEL=$1
OUT=$2
mkdir -p "$OUT"

# The checks boot must say these, in this order.
EXPECT='Hello from TheTaaJ!
32-bit kernel on i686
[cpu] resumed after the breakpoint - exceptions round-trip
[selftest] fpu: new threads start with the reset FP state
[selftest] user: hello exited 42, spin, heapcheck, gs and ctls exited 0, peek, cli and memro were killed; 16 processes, nothing leaked
[selftest] aslr: one program loaded 8 times:
[selftest] ipc: echo service and client - rights, transfer, backpressure, crash isolation; 0 channels left
[selftest] files: fs and fscheck, twice - every check passed, 0 channels and no frames left
[selftest] kill: spinning, yielding, sleeping, waiting and not yet started - each stopped within 3 ticks; nothing leaked
[kernel] i686: the checks done; no init (the command line says noinit)
[kernel] switching the machine off'

failed=0

check_bad() {
    for bad in "panicked" "KERNEL PANIC" " in the kernel at " "double fault" "unexpected interrupt"; do
        if grep -qF "$bad" "$1"; then
            echo "i686-test: $2: the kernel says \"$bad\" - see $1"
            return 1
        fi
    done
}

checks_boot() {
    log=$OUT/checks.log
    rm -f "$log" "$log.text"
    if ! timeout -k 10 180 qemu-system-i386 -m 1G -display none -serial stdio -no-reboot \
        -append noinit -kernel "$KERNEL" < /dev/null > "$log" 2>&1; then
        echo "i686-test: checks: QEMU did not end by itself (the kernel never switched it off) - see $log"
        failed=1
        return
    fi
    tr -d '\r' < "$log" > "$log.text"
    if ! python3 - "$log.text" "$EXPECT" <<'CHECK'
import sys
text = open(sys.argv[1], errors="replace").read()
at = 0
for line in sys.argv[2].split("\n"):
    found = text.find(line, at)
    if found < 0:
        print(f"  missing, or out of order: {line!r}")
        sys.exit(1)
    at = found + len(line)
CHECK
    then
        echo "i686-test: checks: FAILED - see $log"
        failed=1
        return
    fi
    check_bad "$log.text" checks || { failed=1; return; }
    echo "i686-test: checks passed"
}

# The system runs until it is told otherwise, and nothing here tells it:
# QEMU is stopped once the answer came back.
init_boot() {
    log=$OUT/init.log
    rm -f "$log" "$log.text"
    keys=$OUT/init.keys
    rm -f "$keys"
    mkfifo "$keys"
    # A QEMU that ended early (a kernel that switched off, or stopped)
    # makes the typing fail, not this script: the checks below say why.
    trap '' PIPE
    qemu-system-i386 -m 1G -display none -serial stdio -no-reboot -kernel "$KERNEL" < "$keys" > "$log" 2>&1 &
    qemu=$!
    exec 3> "$keys"
    waited=0
    # A panic ends the wait: the prompt will not come.
    until grep -aq "taaj:/> \|KERNEL PANIC" "$log" 2>/dev/null || [ $waited -ge 300 ]; do
        sleep 1
        waited=$((waited + 1))
    done
    sleep 2
    printf 'echo i686 says hello\r' >&3 2>/dev/null || true
    waited=0
    until grep -aq "^i686 says hello" "$log" 2>/dev/null || [ $waited -ge 30 ]; do
        sleep 1
        waited=$((waited + 1))
    done
    exec 3>&-
    trap - PIPE
    kill $qemu 2>/dev/null || true
    wait $qemu 2>/dev/null || true
    rm -f "$keys"
    tr -d '\r' < "$log" > "$log.text"
    for want in "[kernel] COM1 at port 0x3f8, ISA IRQ 4: handed to init, for a driver" \
        "[serial] serial port ready: keys in, text out" \
        "[init] started: registry fs" \
        "[shell] ready" \
        "taaj:/> "; do
        grep -qF "$want" "$log.text" || { echo "i686-test: init: missing: $want - see $log"; failed=1; return; }
    done
    grep -q "^i686 says hello" "$log.text" || { echo "i686-test: init: the shell did not answer what was typed - see $log"; failed=1; return; }
    check_bad "$log.text" init || { failed=1; return; }
    echo "i686-test: init passed"
}

checks_boot
init_boot

if [ $failed -ne 0 ]; then
    exit 1
fi
echo "i686-test: every boot passed"
