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
# One boot, the first step's: the kernel's trap table and its register
# windows' spill and fill, the TLB miss handler over its own page tables
# (8 KiB pages), %tick as the timer, threads, on one CPU - then off,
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
[cpu] the image at 0x80404000, physical 0x404000: 1 locked 4 MiB TTEs of its own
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
[kernel] SPARC64: no programs yet (k173-5)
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
