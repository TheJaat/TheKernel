#!/bin/sh
# riscv32-test.sh - boots the RV32 kernel (K175, k175-rv32-1) in QEMU's
# `virt` under OpenSBI, and checks what it says.
#
#   usage: riscv32-test.sh KERNEL OUT
#
# KERNEL is the ELF `make kernel-riscv32` makes, loaded by QEMU itself
# (`-kernel`: 4 MiB into the RAM, where OpenSBI's fw_dynamic jumps, in
# S-mode); OUT a directory for the logs.
#
# The boots:
#   checks  `noinit`: the kernel's checks - memory, Sv32 paging against
#           the hart, traps, interrupts, threads, the FP state - and the
#           programs' (user mode, IPC, files, kill); then the SBI
#           switches the machine off, which ends QEMU
#   sbi     the same on a hart without Sstc: the timer is the SBI's
#           (set_timer with the u64 deadline in a0:a1), not stimecmp
#   disk    the same with a virtio disk: blk drives it from user mode,
#           through its PLIC line, and blkcheck checks it - twice - on
#           an image of a known pattern, which must then be as the test
#           leaves it
#   smp2    two harts (k175-rv32-2): the second started by the
#           firmware (the SBI's HSM) at entry32.rs's `secondary_start`;
#           the counting proof, threads on both, wake-ups across, a
#           kernel page moved under both (the SBI's remote fence)
#   smp4    four: OpenSBI's boot hart need not be hart 0 (its lottery),
#           and the harts' masks are 32 bits wide
#   memory  (k175-rv32-2) two boots, `noinit hmem`, with 2 GiB and 3 GiB
#           on two harts: the RAM above 0xD000_0000 (low memory's end,
#           1.25 GiB above the RAM's base) counted as high memory; the
#           kernel's checks of it (frames written, read back, copied and
#           zeroed through temporary mappings - Sv32 entries in this
#           hart's slots -, the top frame, above 4 GiB with 3 GiB);
#           copies of hmemcheck (k175-8's) filling more than the direct
#           map holds with 3 GiB; low memory filled by the kernel's frames
#           turning the pressure signal on with high memory free (k175-9)
#   init    no `noinit`: keeper and init start, with the 16550's driver
#           and the shell; a command is typed at the prompt, through
#           QEMU's serial line, and its answer must come back
set -eu

KERNEL=$1
OUT=$2
HERE=$(cd "$(dirname "$0")/.." && pwd)
mkdir -p "$OUT"
QEMU="qemu-system-riscv32 -M virt -m 1G -nographic -no-reboot"

# The checks boots must say these, in this order. The timer's line is
# looked at per boot (below): Sstc's or the SBI's.
EXPECT='Hello from TheTaaJ!
32-bit kernel on RISC-V, kernel_main at 0x
[cpu] resumed after the breakpoint - traps round-trip
[cpu] Sv32 on (the 2/2 split), the kernel loaded and running at 0x80400000
[memory] page tables of 2 levels (Sv32), pages of 4 KiB
[memory] own page tables at
[paging] the kernel'"'"'s own tables, read by paging.rs and by the hart'"'"'s rules:
[paging] code and constants are read-only, variables and the heap writable
[paging] the programs'"'"' half is empty: address 0 and 0x7ffff000, its last page, translate to nothing
[paging] one address mapped to the page at
[irq] PLIC:
[selftest] context switch: there and back with a known value in each of 12 registers, none changed
[selftest] interrupts: 5 taken with a known value in each of 26 registers, none changed
[selftest] interrupts masked for 35 ms: no tick arrived
[selftest] threads: sleep(5) took
[selftest] fpu: new threads start with the reset FP state; two threads on one CPU kept their 32 vector registers
[selftest] user: hello exited 42, spin, heapcheck, ctls and regscheck exited 0, peek, cli and memro were killed; 16 processes, nothing leaked
[selftest] aslr: one program loaded 8 times:
[selftest] jit: a program'"'"'s page writable and runnable refused (Sv32); jitrun with the jit handle ran code written at run time, from read-write and from read-only, and it stayed code; without it every READ_EXECUTE refused; fence.i here and on the other harts (the SBI'"'"'s); nothing leaked
[selftest] ipc: echo service and client - rights, transfer, backpressure, crash isolation; 0 channels left
[selftest] files: fs and fscheck, twice - every check passed, 0 channels and no frames left
[selftest] kill: spinning, yielding, sleeping, waiting and not yet started - each stopped within 3 ticks; nothing leaked
[selftest] disk:
[kernel] RISC-V 32: the checks done; no init (the command line says noinit)
[kernel] switching the machine off'

failed=0

check_bad() {
    for bad in "panicked" "KERNEL PANIC" " in the kernel at " "unexpected interrupt" "FAILED"; do
        if grep -qF "$bad" "$1"; then
            echo "riscv32-test: $2: the kernel says \"$bad\" - see $1"
            return 1
        fi
    done
}

# boot NAME TIMER QEMU-ARGUMENTS...: a `noinit` boot, which must end by
# itself; TIMER the end of the timer's line it must print.
boot() {
    name=$1
    timer=$2
    shift 2
    log=$OUT/$name.log
    rm -f "$log" "$log.text"
    if ! timeout -k 10 300 $QEMU -append noinit "$@" -kernel "$KERNEL" < /dev/null > "$log" 2>&1; then
        echo "riscv32-test: $name: QEMU did not end by itself (the kernel never switched it off) - see $log"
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
        echo "riscv32-test: $name: FAILED - see $log"
        failed=1
        return
    fi
    check_bad "$log.text" "$name" || { failed=1; return; }
    grep -qF "[timer] the hart's own: counts at 10000000 Hz, 100 ticks a second, $timer" "$log.text" \
        || { echo "riscv32-test: $name: the timer is not $timer"; failed=1; return; }
    # The programs' faults, each by the cause the hart reported.
    for want in "load page fault at" "store page fault at" "illegal instruction at"; do
        grep -qF "$want" "$log.text" || { echo "riscv32-test: $name: missing: $want"; failed=1; return; }
    done
    case "$name" in
    smp2 | smp4)
        harts=${name#smp}
        for want in "[smp] $harts harts awake" \
            "[smp] counting together: $harts harts reached ${harts}00000 of ${harts}00000 with a lock" \
            "[smp] $harts harts run threads" \
            "[selftest] smp: threads ran on all $harts CPUs at once" \
            "[selftest] shootdown: a kernel page moved to another frame under $harts CPUs"; do
            grep -qF "$want" "$log.text" || { echo "riscv32-test: $name: missing: $want"; failed=1; return; }
        done
        ;;
    *)
        grep -qF "[smp] 1 hart: no others to start" "$log.text" \
            || { echo "riscv32-test: $name: other harts on a one-hart machine"; failed=1; return; }
        ;;
    esac
    if [ "$name" = disk ]; then
        # 393: j115-commit-2 added three (WRITE_MANY_FUA), as aarch64-test.sh
        # and riscv64-test.sh count them; this line was left at 390 (K175).
        for want in "[blkcheck] 393 checks, all passed: 6143 sectors, 257 written at 1400 and the last one" \
            "[selftest] disk: blk and blkcheck, twice on one device - every check passed;"; do
            grep -qF "$want" "$log.text" || { echo "riscv32-test: $name: missing: $want"; failed=1; return; }
        done
        grep -q "^\[virtio\] interrupt [0-9]* set up for the device at 0x[0-9a-f]*'s driver, off until it waits" "$log.text" \
            || { echo "riscv32-test: $name: blk's interrupt was not set up through the PLIC"; failed=1; return; }
        if ! "$HERE/scripts/disk-pattern.py" check "$OUT/disk.img" 6143 written > /dev/null 2>&1; then
            echo "riscv32-test: $name: the disk image is not what the test should have left"
            failed=1
            return
        fi
    elif ! grep -qF "[selftest] disk: no block device a driver exists for - not run" "$log.text" || grep -q "^\[blk\]" "$log.text"; then
        echo "riscv32-test: $name: a disk check where there is no disk"
        failed=1
        return
    fi
    echo "riscv32-test: $name passed"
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
    printf 'echo riscv32 says hello\r' >&3 2>/dev/null || true
    waited=0
    until grep -aq "^riscv32 says hello" "$log" 2>/dev/null || [ $waited -ge 30 ]; do
        sleep 1
        waited=$((waited + 1))
    done
    exec 3>&-
    trap - PIPE
    kill $qemu 2>/dev/null || true
    wait $qemu 2>/dev/null || true
    rm -f "$keys"
    tr -d '\r' < "$log" > "$log.text"
    for want in "[kernel] serial port at 0x10000000, interrupt 10 (level): handed to init, for a driver" \
        "[shell] ready" \
        "taaj:/> "; do
        grep -qF "$want" "$log.text" || { echo "riscv32-test: init: missing: $want - see $log"; failed=1; return; }
    done
    grep -q "^riscv32 says hello" "$log.text" || { echo "riscv32-test: init: the shell did not answer what was typed - see $log"; failed=1; return; }
    check_bad "$log.text" init || { failed=1; return; }
    echo "riscv32-test: init passed"
}

# memory_boot SIZE: `-m SIZE`, two harts, `noinit hmem`; must end by itself.
memory_boot() {
    size=$1
    log=$OUT/memory-$size.log
    rm -f "$log" "$log.text"
    if ! timeout -k 10 600 qemu-system-riscv32 -M virt -m "$size" -smp 2 -nographic -no-reboot \
        -append "noinit hmem" -kernel "$KERNEL" < /dev/null > "$log" 2>&1; then
        echo "riscv32-test: memory $size: QEMU did not end by itself - see $log"
        failed=1
        return
    fi
    tr -d '\r' < "$log" > "$log.text"
    check_bad "$log.text" "memory $size" || { failed=1; return; }
    if ! python3 - "$log.text" "$size" <<'CHECK'
import re, sys
text = open(sys.argv[1], errors="replace").read()
size = {"2G": 2048, "3G": 3072}[sys.argv[2]]
m = re.search(r"\[memory\] (\d+) MiB above low memory \(1280 MiB\): high memory", text)
if not m or int(m.group(1)) < size - 1280 - 2:
    print(f"  high memory not all there: {m and m.group(0)}"); sys.exit(1)
if "left out" in text:
    print("  memory left out"); sys.exit(1)
m = re.search(r"top of memory: the highest free frame, at (0x[0-9a-f]+), written and read back, through temporary mappings", text)
top = {"2G": 0xFFFFF000, "3G": 0x13FFFF000}[sys.argv[2]]
if not m or int(m.group(1), 16) < top - (64 << 20):
    print(f"  the top of memory not reached through temporary mappings: {m and m.group(0)}"); sys.exit(1)
if "[selftest] high memory: 64 frames above the direct map" not in text:
    print("  no high memory self-test"); sys.exit(1)
if not re.search(r"\[selftest\] low memory: \d+ frames of it taken by the kernel, .* MiB of high memory free: the pressure signal turned on; given back, off", text):
    print("  low memory filled, and no pressure (k175-9)"); sys.exit(1)
m = re.search(r"\[selftest\] high memory: (\d+) hmemcheck processes of 640 MiB at once, .*all exited 0; (\d+) MiB in use at the most \(the direct map holds 1280 MiB\)", text)
# 3 GiB: more than the direct map; 2 GiB: two of them, 1280 MiB, more
# than the low memory left free - high memory's pages in use either way.
least = {"2G": 1024, "3G": 1280}[sys.argv[2]]
if not m or int(m.group(2)) <= least:
    print(f"  programs did not fill more than {least} MiB: {m and m.group(0)}"); sys.exit(1)
if "[smp] 2 harts awake" not in text:
    print("  not on two harts"); sys.exit(1)
if "[kernel] switching the machine off" not in text:
    print("  not switched off"); sys.exit(1)
CHECK
    then
        echo "riscv32-test: memory $size: FAILED - see $log"
        failed=1
        return
    fi
    echo "riscv32-test: memory $size passed: $(grep -o 'high memory: [0-9]* hmemcheck.*at the most' "$log.text")"
}

boot checks "compared by the hart itself (Sstc)"
boot sbi "compared by the firmware (SBI)" -cpu rv32,sstc=false
boot smp2 "compared by the hart itself (Sstc)" -smp 2
boot smp4 "compared by the hart itself (Sstc)" -smp 4
"$HERE/scripts/disk-pattern.py" make "$OUT/disk.img" 6143
boot disk "compared by the hart itself (Sstc)" -drive file="$OUT/disk.img",if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0
memory_boot 2G
memory_boot 3G
init_boot

if [ $failed -ne 0 ]; then
    exit 1
fi
echo "riscv32-test: every boot passed"
