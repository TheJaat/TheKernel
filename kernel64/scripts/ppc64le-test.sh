#!/bin/sh
# ppc64le-test.sh - boots the PowerPC64 little-endian kernel (K171,
# k171-kernel-1) in QEMU's pseries machine, and checks what it says.
#
#   usage: ppc64le-test.sh ELF OUT
#
# ELF is the kernel `make kernel-ppc64le` builds: QEMU's `-kernel` loads
# an ELF file at physical 4 MiB, and SLOF - pseries's firmware - jumps to
# it with translation off and its client interface in r5. OUT is where
# the logs go. QEMU names the QEMU (qemu-system-ppc64 if unset).
#
# The kernel asks the firmware what it needs, has it agree to radix
# (`ibm,client-architecture-support`) and quiesces it; then runs its
# checks - interrupts, its radix tree, the decrementer, an IPI through
# XICS, threads, on one CPU; the first programs (user mode, IPC, files,
# kill: `make user-ppc64le`'s, built in) - and switches the machine off
# through RTAS, which ends QEMU.
#
# The boots:
#   plain     POWER9, one CPU, 512 MiB
#   smp2      two CPUs: the second is left in the firmware's hold, and
#             the kernel says so
#   big       1 GiB and a command line
set -eu

ELF=$1
OUT=$2
QEMU=${QEMU:-qemu-system-ppc64}
mkdir -p "$OUT"

# Every boot must say these, in this order.
EXPECT='Hello from TheTaaJ!
64-bit kernel on PowerPC64 (little-endian)
client architecture agreed (radix, XICS), RTAS instantiated
[firmware] quiesced: not called again
little-endian interrupts 0, AIL 3 0, process table 0 (0: done)
[cpu] resumed after a trap - interrupts round-trip
POWER9 (PVR 0x004e
[cpu] the image at 0xc000000000400000, physical 0x400000: in the direct map
timebase 512000000 Hz
[memory] page tables of 4 levels (Radix), pages of 4 KiB
[memory] own page tables at
[selftest] protections: code RX, rodata R, data RW+NX
[paging] the kernel'"'"'s radix tree, read by paging.rs and by the CPU'"'"'s rules
[paging] code runs and is read-only, constants read-only, variables and the heap writable, neither runs; the vectors'"'"' page is code
[paging] quadrant 0 is PID 1'"'"'s empty tree
[paging] one address mapped to the page at
[timer] the timebase: counts at 512000000 Hz
[selftest] timer: 10 interrupts
[selftest] context switch: there and back with a known value in each of 18 registers, none changed
[selftest] interrupts: 5 taken with a known value in each of 29 registers, none changed
[selftest] interrupts masked for 35 ms: no tick arrived
[selftest] XICS: an IPI to server 0 waited while masked, then arrived once
[selftest] threads: sleep(5) took
[selftest] user: hello exited 42, spin and heapcheck exited 0, peek, cli and memro were killed
[selftest] ipc: echo service and client
[selftest] files: fs and fscheck, twice - every check passed
[selftest] kill: spinning, yielding, sleeping, waiting and not yet started
[cpu] programs'"'"' FP, VMX and VSX registers: made theirs on first use
[kernel] PowerPC64: the checks done
[kernel] switching the machine off'

failed=0
boot() {
    name=$1
    memory=$2
    shift 2
    log=$OUT/$name.log
    rm -f "$log" "$log.text"
    # The kernel switches the machine off itself; the timeout is for a
    # kernel that does not get that far.
    if ! timeout -k 10 240 "$QEMU" -M pseries -cpu power9 -m "$memory" -nographic -nodefaults -serial mon:stdio -no-reboot "$@" -kernel "$ELF" > "$log" 2>&1; then
        echo "ppc64le-test: $name: QEMU did not end by itself (the kernel never switched it off) - see $log"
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
for bad in ("KERNEL PANIC", "panicked", "in the kernel at", "unexpected interrupt", "could not be switched off"):
    if bad in text:
        print(f"  the boot says {bad!r}")
        sys.exit(1)
CHECK
    then
        echo "ppc64le-test: $name: FAILED - see $log"
        failed=1
        return
    fi
    case $name in
    smp2) grep -qF "[smp] 1 more CPU(s) in the firmware's hold: left there" "$log.text" || { echo "ppc64le-test: $name: the second CPU was not named"; failed=1; return; } ;;
    big)
        grep -qF "[firmware] memory 1024 MiB" "$log.text" || { echo "ppc64le-test: $name: not 1 GiB of memory"; failed=1; return; }
        grep -qF "[firmware] command line: noinit quiet=no" "$log.text" || { echo "ppc64le-test: $name: the command line was not read"; failed=1; return; } ;;
    esac
    echo "ppc64le-test: $name passed"
}

boot plain 512M
boot smp2 512M -smp 2
boot big 1G -append "noinit quiet=no"

if [ $failed -ne 0 ]; then
    exit 1
fi
echo "ppc64le-test: all passed"
