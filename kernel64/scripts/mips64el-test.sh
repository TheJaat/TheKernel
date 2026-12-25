#!/bin/sh
# mips64el-test.sh - boots the MIPS64 kernel (K173, its first step) on
# QEMU's Malta, and checks what it says.
#
#   usage: [QEMU=qemu-system-mips64el] mips64el-test.sh ELF OUT
#
# ELF is the kernel `make kernel-mips64el` builds: QEMU's `-kernel`
# loads an ELF file itself, at its segments' physical addresses, and its
# boot code jumps to the entry (hw/mips/malta.c) - no firmware, no flat
# image. OUT is where the logs go.
#
# The core is a Loongson-3A1000: MIPS64 release 2 with 48 bits of
# virtual address (QEMU's generic MIPS64 cores have 42, which would not
# hold the system's user layout; kernel64::mips64 says more).
#
# The kernel runs its first step's checks - exceptions, the XTLB refill
# over its own page tables, CP0's timer, threads, the user checks' seven
# programs, on one CPU - and resets the board (Malta has no off QEMU
# honours), which with -no-reboot ends QEMU.
set -eu

ELF=$1
OUT=$2
QEMU=${QEMU:-qemu-system-mips64el}
mkdir -p "$OUT"

# Every boot must say these, in this order.
EXPECT='Hello from TheTaaJ!
64-bit kernel on MIPS64
[cpu] resumed after the breakpoint - exceptions round-trip
64 TLB entries, FPU yes
[malta] 256 MiB of memory below the I/O
[memory] page tables of 4 levels (Mips)
[memory] heap at 0xc000c00000000000
[selftest] paging: map, alias through the direct map, unmap
[selftest] memory: all passed
[paging] xkseg'"'"'s tables, read by paging.rs and by the refill'"'"'s rules: 4 lookups, all the same
[paging] one address mapped to the page at
[timer] CP0 Count, measured against the i8254:
[selftest] timer: 10 interrupts
[selftest] context switch: there and back with a known value in each of 10 registers, none changed
[selftest] interrupts: 5 taken with a known value in each of 25 registers, none changed
[selftest] interrupts masked for 35 ms: no tick arrived
[selftest] threads: sleep(5) took
[hello] hello from user mode! I am process 1, running in user mode
[selftest] user: hello exited 42, spin, heapcheck and regs exited 0, peek, cli and memro were killed; 14 processes, nothing leaked
[kernel] MIPS64: the first step'"'"'s checks done
[kernel] switching the machine off'

failed=0
boot() {
    name=$1
    shift
    log=$OUT/$name.log
    rm -f "$log" "$log.text"
    # The kernel resets the board itself; the timeout is for a kernel
    # that does not get that far. -k 10: a QEMU that takes no notice of
    # the TERM is killed 10 s later.
    if ! timeout -k 10 180 "$QEMU" -M malta -cpu Loongson-3A1000 -m 256M -display none -monitor none -serial stdio -no-reboot "$@" -kernel "$ELF" > "$log" 2>&1; then
        echo "mips64el-test: $name: QEMU did not end by itself (the kernel never reset the board) - see $log"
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
for bad in ("panicked", "KERNEL PANIC", " in the kernel at ", "unexpected interrupt"):
    if bad in text:
        print(f"  the kernel says {bad!r}")
        sys.exit(1)
CHECK
    then
        echo "mips64el-test: $name: FAILED - see $log"
        failed=1
        return
    fi
    echo "mips64el-test: $name passed"
}

boot plain

exit $failed
