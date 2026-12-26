#!/bin/sh
# sparc64-test.sh - boots the SPARC64 kernel (K173) on QEMU's sun4u, and
# checks what it says.
#
#   usage: [QEMU=qemu-system-sparc64] sparc64-test.sh IMAGE OUT
#
# IMAGE is the flat image `make kernel-sparc64` makes of the kernel's
# ELF file: QEMU's `-kernel` for sun4u loads a raw image at physical
# 0x404000 and OpenBIOS jumps to its first byte. OUT is where the logs
# go.
#
# One boot: the kernel's trap table and its register windows' spill and
# fill, the TLB miss handler over its own page tables (8 KiB pages),
# %tick as the timer, threads, on one CPU; programs (k173-5: the user
# checks' seven, IPC, files, kill) - then off,
# through OpenBIOS's `power-off`, which ends QEMU. `-append` gives the
# kernel a command line (OpenBIOS's /chosen bootargs), which it says.
set -eu

IMAGE=$1
OUT=$2
QEMU=${QEMU:-qemu-system-sparc64}
mkdir -p "$OUT"

# The boot must say these, in this order.
EXPECT='Hello from TheTaaJ!
64-bit kernel on SPARC64
[cpu] the kernel'"'"'s trap table at 0x80408000, OpenBIOS'"'"'s TTEs forgotten
[cpu] resumed after `ta 1` - traps round-trip
8 register windows, 5 trap levels
[cpu] the image at 0x80404000, physical 0x404000: 
[sun4u] memory 0x0-0xfe80000 (254 MiB), OpenBIOS says
[memory] page tables of 4 levels (Sparc), pages of 8 KiB
[memory] heap at 0xffffc00000000000
[selftest] paging: map, alias through the direct map, unmap
[selftest] protections: code RX, rodata R, data RW+NX, null and stack guard unmapped
[selftest] memory: all passed
[paging] the kernel'"'"'s tables, read by paging.rs and by the miss handler'"'"'s rules: 4 lookups, all the same
[paging] one address mapped to the page at
[sun4u] command line: noinit sparc says hello
[timer] %tick, the CPU'"'"'s clock-frequency: 100000000 Hz, 100 ticks a second
[selftest] timer: 10 interrupts
[selftest] context switch: there and back with a known value in each of 13 registers, none changed
[selftest] interrupts: 5 taken with a known value in each of 19 registers, none changed
[selftest] interrupts masked for 35 ms: no tick arrived
[smp] sun4u has one CPU: nothing more to start
[selftest] threads: two yielding threads ran as
[selftest] threads: a thread that never yields was preempted
[selftest] threads: sleep(5) took 5 ticks; 200 threads spawned and reaped, nothing leaked
[hello] hello from user mode! I am process 1, running in user mode
[cpu] a program'"'"'s first FP instruction: the FPU on for its thread, registers zeroed (said once)
[regs] SPARC64: 32 FP registers (%f0-%f62) through 5 sleeps, the FPU turned on by the first: none changed
[selftest] user: hello exited 42, spin, heapcheck and regs exited 0, peek, cli and memro were killed; 14 processes, nothing leaked
[selftest] ipc: echo service and client
[selftest] files: fs and fscheck, twice - every check passed
[selftest] kill: spinning, yielding, sleeping, waiting and not yet started
[kernel] SPARC64: the checks done; no init (the command line says noinit)
[kernel] switching the machine off'

log=$OUT/plain.log
rm -f "$log" "$log.text"
# The kernel switches the machine off itself; the timeout is for a
# kernel that does not get that far. -k 10: a QEMU that takes no notice
# of the TERM is killed 10 s later.
if ! timeout -k 10 180 "$QEMU" -M sun4u -m 256M -nographic -no-reboot -append "noinit sparc says hello" -kernel "$IMAGE" > "$log" 2>&1; then
    echo "sparc64-test: plain: QEMU did not end by itself (the kernel never switched the machine off) - see $log"
    exit 1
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
for bad in ("panicked", "KERNEL PANIC", " in the kernel at ", "unexpected interrupt", "could not be"):
    if bad in text:
        print(f"  the kernel says {bad!r}")
        sys.exit(1)
CHECK
then
    echo "sparc64-test: plain: FAILED - see $log"
    exit 1
fi
echo "sparc64-test: plain passed"

# The init boot (k173-5): init, the services, the serial port's driver
# on the bridge's interrupt vectors, the shell - a command typed at the
# prompt must be answered. QEMU is stopped by the script.
log=$OUT/init.log
rm -f "$log" "$log.text"
keys=$OUT/init.keys
rm -f "$keys"
mkfifo "$keys"
timeout -k 10 400 "$QEMU" -M sun4u -m 256M -nographic -no-reboot -kernel "$IMAGE" < "$keys" > "$log" 2>&1 &
qemu=$!
exec 3> "$keys"
waited=0
until grep -aq "taaj:/> " "$log" 2>/dev/null || [ $waited -ge 300 ]; do
    sleep 1
    waited=$((waited + 1))
done
sleep 2
# A key at a time, as typed: each its own interrupt (all at once, the
# port's FIFO takes them in one or two), so that the driver's count of
# interrupts shows them arriving.
for key in e c h o ' ' s p a r c ' ' s a y s ' ' h e l l o; do
    printf '%s' "$key" >&3
    sleep 0.2
done
printf '\r' >&3
waited=0
until grep -aq "^sparc says hello" "$log" 2>/dev/null || [ $waited -ge 30 ]; do
    sleep 1
    waited=$((waited + 1))
done
exec 3>&-
kill $qemu 2>/dev/null || true
wait $qemu 2>/dev/null || true
rm -f "$keys"
tr -d '\r' < "$log" > "$log.text"
for want in "[kernel] serial port at 0x1fe020003f8, interrupt 43 (level): handed to init, for a driver" \
    "[kernel] idle - the services take it from here" \
    "[serial] serial port ready: keys in, text out" \
    "[serial] 8 interrupts taken: the port says when it has something" \
    "taaj:/> "; do
    grep -qF "$want" "$log.text" || { echo "sparc64-test: init: missing: $want - see $log"; exit 1; }
done
grep -q "^sparc says hello" "$log.text" || { echo "sparc64-test: init: the shell did not answer what was typed - see $log"; exit 1; }
for bad in "panicked" "KERNEL PANIC" " in the kernel at " "unexpected interrupt"; do
    if grep -qF "$bad" "$log.text"; then
        echo "sparc64-test: init: the kernel says \"$bad\" - see $log"
        exit 1
    fi
done
echo "sparc64-test: init passed"
