#!/bin/sh
# s390x-test.sh - boots the s390x kernel (K172, k172-2) in QEMU's
# s390-ccw-virtio machine, and checks what it says.
#
#   usage: s390x-test.sh ELF OUT
#
# ELF is the kernel `make kernel-s390x` builds: QEMU's `-kernel` loads an
# ELF file itself, at its segments' physical addresses, and IPLs the CPU
# at its entry with translation off (hw/s390x/ipl.c) - no firmware. OUT
# is where the logs go. QEMU_S390X names the QEMU (qemu-system-s390x if
# unset).
#
# The kernel runs its checks - interruptions, its own five-level tables,
# the clock comparator, threads, on one CPU; then the first programs
# (user mode, IPC, files, kill: `make user-s390x`'s, built in) - and
# switches the machine off (a disabled wait at QEMU's address for that),
# which ends QEMU.
#
# The boots:
#   plain     the machine as QEMU makes it (one CPU, TCG's "max" model:
#             no 1 MiB pages, execute protection on)
#   smp2      two CPUs: the second is left stopped, and says so
set -eu

ELF=$1
OUT=$2
QEMU=${QEMU_S390X:-qemu-system-s390x}
mkdir -p "$OUT"

# Every boot must say these, in this order.
EXPECT='Hello from TheTaaJ!
64-bit kernel on s390x
[cpu] resumed after an operation exception - interruptions round-trip
[cpu] translation on, loaded at 0x100000 and running at 0xffffffff80100000
[sclp] memory 512 MiB
[memory] page tables of 5 levels (S390x), pages of 4 KiB
[memory] own page tables at
[selftest] paging: five levels
[selftest] protections: code RX, rodata R, data RW+NX
[paging] the kernel'"'"'s own tables, read by paging.rs and by the CPU (lrag)
[paging] code and constants are read-only, variables and the heap writable; execute protection on
[paging] the low half holds only the lowcore
[paging] one address mapped to the page at
[timer] the TOD clock: counts at 4096000000 Hz
[selftest] timer: 10 interrupts
[selftest] context switch: there and back with a known value in each of 8 registers, none changed
[selftest] interrupts: 5 taken with a known value in each of 13 registers, none changed
[selftest] interrupts masked for 35 ms: no tick arrived
[selftest] threads: sleep(5) took
[selftest] user: hello exited 42, spin and heapcheck exited 0, peek, cli and memro were killed
[selftest] ipc: echo service and client
[selftest] files: fs and fscheck, twice - every check passed
[selftest] kill: spinning, yielding, sleeping, waiting and not yet started
[kernel] s390x: the checks done
[kernel] switching the machine off'

failed=0
boot() {
    name=$1
    shift
    log=$OUT/$name.log
    rm -f "$log" "$log.text"
    # The kernel switches the machine off itself; the timeout is for a
    # kernel that does not get that far.
    if ! timeout -k 10 120 "$QEMU" -M s390-ccw-virtio -cpu max -m 512M -nographic -monitor none -no-reboot "$@" -kernel "$ELF" > "$log" 2>&1; then
        echo "s390x-test: $name: QEMU did not end by itself (the kernel never switched it off) - see $log"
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
for bad in ("KERNEL PANIC", "panicked", "kernel stack overflow", "unexpected external", "unexpected I/O", "Guest crashed"):
    if bad in text:
        print(f"  the boot says {bad!r}")
        sys.exit(1)
CHECK
    then
        echo "s390x-test: $name: FAILED - see $log"
        failed=1
        return
    fi
    case $name in
    smp2) grep -qF "[smp] 1 more CPU(s) configured: left stopped" "$log.text" || { echo "s390x-test: $name: the second CPU was not named"; failed=1; return; } ;;
    esac
    echo "s390x-test: $name passed"
}

boot plain
boot smp2 -smp 2

if [ $failed -ne 0 ]; then
    exit 1
fi
echo "s390x-test: all passed"
