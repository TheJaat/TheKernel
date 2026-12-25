#!/bin/sh
# armv7-test.sh - boots the ARMv7-A kernel (K175, k175-armv7-1) in QEMU's
# `virt` with a Cortex-A15, and checks what it says.
#
#   usage: armv7-test.sh KERNEL OUT
#
# KERNEL is the ELF `make kernel-armv7` makes, loaded by QEMU itself
# (`-kernel`: the tree at the RAM's start); OUT a directory for the logs.
#
# The boots:
#   checks  `noinit`: the kernel's checks - memory, paging against the
#           CPU, exceptions, interrupts, threads, the FP state - and the
#           programs' (user mode, IPC, files, kill); then PSCI switches
#           the machine off, which ends QEMU
#   disk    the same with a virtio disk: blk drives it from user mode,
#           through its GIC line, and blkcheck checks it - twice - on an
#           image of a known pattern, which must then be as the test
#           leaves it
#   init    no `noinit`: keeper and init start, with the PL011's driver
#           and the shell; a command is typed at the prompt, through
#           QEMU's serial line, and its answer must come back
set -eu

KERNEL=$1
OUT=$2
HERE=$(cd "$(dirname "$0")/.." && pwd)
mkdir -p "$OUT"
QEMU="qemu-system-arm -M virt,highmem=off -cpu cortex-a15 -m 1G -nographic -no-reboot"

# The checks boots must say these, in this order.
EXPECT='Hello from TheTaaJ!
32-bit kernel on ARMv7-A
[cpu] resumed after the breakpoint - exceptions round-trip
[cpu] LPAE on (long descriptors), the kernel running at 0x80200000
[memory] page tables of 3 levels (ArmLpae)
[paging] the kernel'"'"'s own tables, read by paging.rs and by the CPU (ATS1CPR): 12 lookups, all the same
[paging] the direct map starts at the RAM'"'"'s base: physical 0x40000000 at 0x80000000, the last frame (0x7ffff000) at 0xbffff000
[paging] the low half is empty (TTBR0 an empty table)
[paging] one address mapped to the page at
[irq] GICv2:
[timer] generic timer (virtual): counts at 62500000 Hz, interrupt 27, 100 ticks a second
[selftest] context switch: there and back with a known value in each of 8 registers, none changed
[selftest] interrupts: 5 taken with a known value in each of 12 registers, none changed
[selftest] interrupts masked for 35 ms: no tick arrived
[selftest] threads: sleep(5) took
[selftest] fpu: new threads start with the reset FP state; two threads on one CPU kept their 16 vector registers
[selftest] user: hello exited 42, spin and heapcheck exited 0, peek, cli and memro were killed; 12 processes, nothing leaked
[selftest] aslr: one program loaded 8 times:
[selftest] ipc: echo service and client - rights, transfer, backpressure, crash isolation; 0 channels left
[selftest] files: fs and fscheck, twice - every check passed, 0 channels and no frames left
[selftest] kill: spinning, yielding, sleeping, waiting and not yet started - each stopped within 3 ticks; nothing leaked
[selftest] disk:
[kernel] ARMv7-A: the checks done; no init (the command line says noinit)
[kernel] switching the machine off'

failed=0

check_bad() {
    for bad in "panicked" "KERNEL PANIC" " in the kernel at " "unexpected interrupt" "FAILED"; do
        if grep -qF "$bad" "$1"; then
            echo "armv7-test: $2: the kernel says \"$bad\" - see $1"
            return 1
        fi
    done
}

# boot NAME QEMU-ARGUMENTS...: a `noinit` boot, which must end by itself.
boot() {
    name=$1
    shift
    log=$OUT/$name.log
    rm -f "$log" "$log.text"
    if ! timeout -k 10 240 $QEMU -append noinit "$@" -kernel "$KERNEL" < /dev/null > "$log" 2>&1; then
        echo "armv7-test: $name: QEMU did not end by itself (the kernel never switched it off) - see $log"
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
        echo "armv7-test: $name: FAILED - see $log"
        failed=1
        return
    fi
    check_bad "$log.text" "$name" || { failed=1; return; }
    # The programs' faults, each by the kind the CPU reported.
    for want in "permission fault, reading" "permission fault, writing" "undefined instruction at" "translation fault, reading"; do
        grep -qF "$want" "$log.text" || { echo "armv7-test: $name: missing: $want"; failed=1; return; }
    done
    if [ "$name" = disk ]; then
        for want in "[blkcheck] 390 checks, all passed: 6143 sectors, 257 written at 1400 and the last one" \
            "[selftest] disk: blk and blkcheck, twice on one device - every check passed;"; do
            grep -qF "$want" "$log.text" || { echo "armv7-test: $name: missing: $want"; failed=1; return; }
        done
        grep -q "^\[virtio\] interrupt [0-9]* set up for the device at 0x[0-9a-f]*'s driver, off until it waits" "$log.text" \
            || { echo "armv7-test: $name: blk's interrupt was not set up through the GIC"; failed=1; return; }
        if ! "$HERE/scripts/disk-pattern.py" check "$OUT/disk.img" 6143 written > /dev/null 2>&1; then
            echo "armv7-test: $name: the disk image is not what the test should have left"
            failed=1
            return
        fi
    elif ! grep -qF "[selftest] disk: no block device a driver exists for - not run" "$log.text" || grep -q "^\[blk\]" "$log.text"; then
        echo "armv7-test: $name: a disk check where there is no disk"
        failed=1
        return
    fi
    echo "armv7-test: $name passed"
}

# The system runs until it is told otherwise, and nothing here tells it:
# QEMU is stopped once the answer came back.
init_boot() {
    log=$OUT/init.log
    rm -f "$log" "$log.text"
    keys=$OUT/init.keys
    rm -f "$keys"
    mkfifo "$keys"
    trap '' PIPE
    $QEMU -kernel "$KERNEL" < "$keys" > "$log" 2>&1 &
    qemu=$!
    exec 3> "$keys"
    waited=0
    until grep -aq "taaj:/> \|KERNEL PANIC" "$log" 2>/dev/null || [ $waited -ge 300 ]; do
        sleep 1
        waited=$((waited + 1))
    done
    sleep 2
    printf 'echo armv7 says hello\r' >&3 2>/dev/null || true
    waited=0
    until grep -aq "^armv7 says hello" "$log" 2>/dev/null || [ $waited -ge 30 ]; do
        sleep 1
        waited=$((waited + 1))
    done
    exec 3>&-
    trap - PIPE
    kill $qemu 2>/dev/null || true
    wait $qemu 2>/dev/null || true
    rm -f "$keys"
    tr -d '\r' < "$log" > "$log.text"
    for want in "[kernel] serial port at 0x9000000, interrupt 33 (level): handed to init, for a driver" \
        "[shell] ready" \
        "taaj:/> "; do
        grep -qF "$want" "$log.text" || { echo "armv7-test: init: missing: $want - see $log"; failed=1; return; }
    done
    grep -q "^armv7 says hello" "$log.text" || { echo "armv7-test: init: the shell did not answer what was typed - see $log"; failed=1; return; }
    check_bad "$log.text" init || { failed=1; return; }
    echo "armv7-test: init passed"
}

boot checks
"$HERE/scripts/disk-pattern.py" make "$OUT/disk.img" 6143
boot disk -drive file="$OUT/disk.img",if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0
init_boot

if [ $failed -ne 0 ]; then
    exit 1
fi
echo "armv7-test: every boot passed"
