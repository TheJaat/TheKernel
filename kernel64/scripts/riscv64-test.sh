#!/bin/sh
# riscv64-test.sh - boots the RISC-V 64 kernel (K169) in
# QEMU's `virt` machine, and checks what it says.
#
#   usage: riscv64-test.sh IMAGE OBJCOPY
#
# IMAGE is the flat kernel image `make kernel-riscv64` makes; OBJCOPY
# LLVM's objcopy, for the fault kernels this script builds itself.
#
# The kernel runs its checks - threads on every hart, the programs' own
# (user mode, ctls for the C library's thread-locals, IPC, files, kill),
# a disk where there is one - and, told `noinit`, switches the machine
# off (SiFive's test device), which ends QEMU. The `init` boot goes on
# to init and the shell, and is typed at (K169's steps 6 and 7).
#
# The boots:
#   plain     the virt machine as QEMU makes it: OpenSBI below, a hart
#             with Sstc (its own timer compare register)
#   sbi-timer a hart without Sstc: the timer is set through the firmware
#   smp2      two harts: the second started by the firmware (the SBI's
#             HSM), counting together with the first, then running
#             threads (its own timer, idle thread and PLIC context)
#   smp4      four: OpenSBI's boot hart need not be hart 0 (its lottery),
#             so the boot hart's PLIC context is found by its place in
#             the tree
#   sv39      two harts without Sv48 or Sv57 (`-cpu rv64,sv48=false,
#             sv57=false`, as SiFive's U74 and T-Head's C906): entry.rs's
#             probe finds Sv48 missing and turns on Sv39, three levels,
#             the second hart in the same mode; the same layout, and every
#             check of the other boots (k169-sv39-1)
#   bigmem    sv39's two harts with 130 GiB of memory (k169-sv39-2): QEMU
#             puts the device tree at its top, 0x20_FFE0_0000, past the
#             128 GiB the direct map holds - the kernel copies it down
#             before the low mapping goes, and leaves the 2 GiB past
#             128 GiB out. The memory is not reserved on the host
#             (reserve=off): only what the guest touches is taken
#   nommu     a hart with no paging mode at all (sv39=false too): entry.rs
#             must say so through the firmware and stop (k169-sv39-2)
#   disk      two harts and a virtio disk: blk drives it from user mode,
#             through its PLIC line, and blkcheck checks it, twice
#   init      no `noinit` (which the boots above are given): init starts,
#             with the serial port's driver and the shell; a command is
#             typed and answered
#
# Every boot also runs the programs' checks - user mode, IPC, files,
# kill - and the disk check where there is a disk.
#   fault-page, fault-null, fault-stack, fault-rodata, fault-nx
#             kernels built to fault on purpose (as fault64-test's and
#             aarch64-test's): each fault must be caught by the trap
#             entry and reported - which, what address, the registers, a
#             backtrace; a stack overflow from a stack of its own. The
#             kernel then stops, and QEMU is ended here.
set -eu

IMAGE=$1
OBJCOPY=$2
OUT=$(dirname "$IMAGE")
HERE=$(cd "$(dirname "$0")/.." && pwd)
TARGET=riscv64imac-unknown-none-elf

# Every boot must say these, in this order.
EXPECT='Hello from TheTaaJ!
64-bit kernel on RISC-V
[cpu] resumed after the breakpoint - traps round-trip
[cpu] Sv48 on
[tree] memory      0x80000000
[memory] page tables of 4 levels (Sv48)
[paging] the low half is empty
[paging] one address mapped to the page at
[irq] PLIC:
[selftest] interrupts: 5 taken with a known value in each of 26 registers, none changed
[selftest] interrupts masked for 35 ms: no tick arrived
[selftest] user: hello exited 42, spin, heapcheck, regs and ctls exited 0, peek, cli and memro were killed; 16 processes, nothing leaked
[selftest] aslr: one program loaded 8 times:
[selftest] ipc: echo service and client - rights, transfer, backpressure, crash isolation; 0 channels left
[selftest] files: fs and fscheck, twice - every check passed, 0 channels and no frames left
[selftest] kill: spinning, yielding, sleeping, waiting and not yet started - each stopped within 3 ticks; nothing leaked
[selftest] disk: 
[kernel] RISC-V: the checks done; no init (the command line says noinit)
[kernel] switching the machine off'

failed=0
boot() {
    name=$1
    shift
    log=$OUT/$name.log
    # The last run's log must be gone before QEMU starts in the background:
    # the shell empties it only in the child, and a look before that read the
    # old run's last line, took this boot for finished and stopped it after a
    # second (riscv64-test's fault boots, the night test of 2026-12-12).
    rm -f "$log" "$log.text"
    # The kernel switches the machine off itself; the timeout is for a
    # kernel that does not get that far. -k 10: a QEMU that takes no
    # notice of the TERM (loongarch64's fault-nx in night-b19's reruns, still
    # there 4 minutes after) is killed 10 s later (night-b19-fix-16).
    if ! timeout -k 10 120 qemu-system-riscv64 -M virt -m 512M -nographic -no-reboot -append noinit "$@" -kernel "$IMAGE" > "$log" 2>&1; then
        echo "riscv64-test: $name: QEMU did not end by itself (the kernel never switched it off) - see $log"
        failed=1
        return
    fi
    tr -d '\r' < "$log" > "$log.text"
    # The sv39 boot says Sv39 and three levels where the others say Sv48
    # and four (k169-sv39-1): the rest is the same.
    expect=$EXPECT
    if [ "$name" = sv39 ] || [ "$name" = bigmem ]; then
        expect=$(printf '%s\n' "$EXPECT" | sed 's/^\[cpu\] Sv48 on$/[cpu] Sv39 on (3 levels; the tree agrees)/; s/^\[memory\] page tables of 4 levels (Sv48)$/[memory] page tables of 3 levels (Sv39)/')
    fi
    if ! python3 - "$log.text" "$expect" <<'CHECK'
import sys
text = open(sys.argv[1], errors="replace").read()
at = 0
for line in sys.argv[2].split("\n"):
    found = text.find(line, at)
    if found < 0:
        print(f"  missing, or out of order: {line!r}")
        sys.exit(1)
    at = found + len(line)
for bad in ("panicked", "[cpu] kernel stack overflow", " in the kernel at "):
    if bad in text:
        print(f"  the kernel says {bad!r}")
        sys.exit(1)
CHECK
    then
        echo "riscv64-test: $name: FAILED - see $log"
        failed=1
        return
    fi
    extra=""
    # QEMU's harts keep all 16 ASID bits written to satp (its
    # target/riscv/csr.c, write_satp: the value masked with SATP64_ASID,
    # as read, not booted): the switch keeps each program's entries.
    grep -qF "[memory] ASIDs: 16 bits - a switch between programs keeps" "$log.text" \
        || { echo "riscv64-test: $name: the ASIDs were not found, or not used"; failed=1; return; }
    # irq-time-1: the handlers' time counted apart, and not left open.
    grep -qE "\[selftest\] interrupt time: [0-9]+ timer interrupts in [0-9]+ us, [0-9]+ us in their handlers" "$log.text" \
        || { echo "riscv64-test: $name: no interrupt-time self-test line (irq-time-1)"; failed=1; return; }
    # How many switches kept something is asked where there is one hart:
    # there every program comes back to the hart it left. On four, the
    # check's sixteen short programs may each run on a hart once, or move,
    # and then no switch has anything to keep (m1-fixes-1: 0 kept, 20
    # forgot; 16 first runs and 4 moves).
    case $name in plain | sbi-timer) kept='[1-9][0-9]*' ;; *) kept='[0-9]+' ;; esac
    grep -qE "^\[selftest\] spaces: every TLB tag given back; $kept switches kept what the TLB held" "$log.text" \
        || { echo "riscv64-test: $name: no switch kept what the TLB held, or a tag was not given back"; failed=1; return; }
    # The disk check: only the disk boot has one (rv-devices-1).
    if [ "$name" = disk ]; then
        for want in "[blkcheck] 393 checks, all passed: 6143 sectors, 257 written at 1400 and the last one" \
            "[selftest] disk: blk and blkcheck, twice on one device - every check passed;"; do
            grep -qF "$want" "$log.text" || { echo "riscv64-test: $name: missing: $want"; failed=1; return; }
        done
        grep -q "^\[virtio\] interrupt [0-9]* set up for the device at 0x[0-9a-f]*'s driver, off until it waits" "$log.text" \
            || { echo "riscv64-test: $name: blk's interrupt was not set up through the PLIC"; failed=1; return; }
        if ! "$HERE/scripts/disk-pattern.py" check "$OUT/disk.img" 6143 written > /dev/null 2>&1; then
            echo "riscv64-test: $name: the disk image is not what the test should have left"
            failed=1
            return
        fi
    elif ! grep -qF "[selftest] disk: no block device a driver exists for - not run" "$log.text" || grep -q "^\[blk\]" "$log.text"; then
        echo "riscv64-test: $name: a disk check where there is no disk"
        failed=1
        return
    fi
    case $name in
    sbi-timer) grep -q "compared by the firmware (SBI)" "$log.text" || { echo "riscv64-test: $name: the timer was not set through the firmware"; failed=1; return; } ;;
    plain) grep -q "compared by the hart itself (Sstc)" "$log.text" || { echo "riscv64-test: $name: the timer was not Sstc's"; failed=1; return; } ;;
    big)
        # 2 GiB at 2 GiB: each GiB one page of the direct map (K91).
        grep -qF "[memory] big pages for the kernel (K91): 2 of 1024 MiB in the direct map (the CPU has them)" "$log.text" \
            || { echo "riscv64-test: $name: the direct map has not two 1 GiB pages"; failed=1; return; } ;;
    bigmem)
        # The tree moved below the direct map's end, and the memory past
        # it left out - said, not silently dropped (k169-sv39-2).
        for want in "[memory] 0x2000000000..0x2100000000: past the 128 GiB the direct map holds - not used" \
            "[tree] moved from 0x20ffe00000 to 0x" \
            "[tree] read again through the direct map: the same"; do
            grep -qF "$want" "$log.text" || { echo "riscv64-test: $name: missing: $want"; failed=1; return; }
        done ;;
    esac
    case $name in
    smp2 | smp4 | sv39 | bigmem)
        harts=${name#smp}
        case $name in sv39 | bigmem) harts=2 ;; esac
        for want in "[smp] $harts harts awake" \
            "[smp] counting together: $harts harts reached ${harts}00000 of ${harts}00000 with a lock" \
            "[smp] $harts harts run threads"; do
            grep -qF "$want" "$log.text" || { echo "riscv64-test: $name: missing: $want"; failed=1; return; }
        done
        if grep -q "FAILED\|did not answer" "$log.text"; then
            echo "riscv64-test: $name: a hart failed to start or join"
            failed=1
            return
        fi ;;
    esac
    echo "riscv64-test: $name passed$extra"
}

boot plain
boot sbi-timer -cpu rv64,sstc=false
boot smp2 -smp 2
boot smp4 -smp 4
boot sv39 -smp 2 -cpu rv64,sv48=false,sv57=false
boot bigmem -smp 2 -cpu rv64,sv48=false,sv57=false -m 130G \
    -object memory-backend-ram,id=big,size=130G,reserve=off -machine memory-backend=big

# A hart with no paging mode (k169-sv39-2): the kernel cannot run, and
# must say why through the firmware before it stops (entry.rs's probe).
# It then waits forever, so QEMU is stopped here once the line is out.
nommu_boot() {
    log=$OUT/nommu.log
    rm -f "$log" "$log.text"
    qemu-system-riscv64 -M virt -m 512M -nographic -no-reboot -append noinit -cpu rv64,sv39=false,sv48=false,sv57=false \
        -kernel "$IMAGE" > "$log" 2>&1 &
    qemu=$!
    waited=0
    while [ $waited -lt 60 ] && ! grep -q "no MMU the kernel can use - stopped" "$log" 2>/dev/null; do
        sleep 1
        waited=$((waited + 1))
    done
    kill $qemu 2>/dev/null || true
    wait $qemu 2>/dev/null || true
    tr -d '\r' < "$log" > "$log.text"
    if ! grep -qF "TheTaaJ: this hart has neither Sv48 nor Sv39 paging (satp kept neither): no MMU the kernel can use - stopped" "$log.text" \
        || grep -q "Hello from TheTaaJ" "$log.text"; then
        echo "riscv64-test: nommu: FAILED - the stop was not said, or the kernel ran on - see $log"
        failed=1
        return
    fi
    echo "riscv64-test: nommu passed"
}
nommu_boot
# 2 GiB (QEMU takes the last -m): the direct map in 1 GiB pages (K91).
boot big -m 2G
# A virtio disk (rv-devices-1): found in the tree's places, driven by
# blk through its PLIC line, checked by blkcheck - twice - on an image
# of a known pattern, which must then be as the test leaves it.
"$HERE/scripts/disk-pattern.py" make "$OUT/disk.img" 6143
boot disk -smp 2 -drive file="$OUT/disk.img",if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0

# init (rv-devices-2): no `noinit`, so after its checks the kernel
# starts init, which starts the serial port's driver (a 16550 here) and
# the shell. Something is typed at the prompt, through QEMU's serial
# line, and its answer must come back; then QEMU is stopped - the
# system runs until it is told otherwise, and nothing here may tell it.
init_boot() {
    log=$OUT/init.log
    rm -f "$log" "$log.text"
    keys=$OUT/init.keys
    rm -f "$keys"
    mkfifo "$keys"
    qemu-system-riscv64 -M virt -m 512M -nographic -no-reboot -smp 2 -kernel "$IMAGE" < "$keys" > "$log" 2>&1 &
    qemu=$!
    exec 3> "$keys"
    waited=0
    until grep -aq "taaj:/> " "$log" 2>/dev/null || [ $waited -ge 300 ]; do
        sleep 1
        waited=$((waited + 1))
    done
    sleep 2
    printf 'echo risc-v says hello\r' >&3
    waited=0
    until grep -aq "^risc-v says hello" "$log" 2>/dev/null || [ $waited -ge 30 ]; do
        sleep 1
        waited=$((waited + 1))
    done
    exec 3>&-
    kill $qemu 2>/dev/null || true
    wait $qemu 2>/dev/null || true
    rm -f "$keys"
    tr -d '\r' < "$log" > "$log.text"
    for want in "[kernel] serial port at 0x10000000, interrupt 10 (level): handed to init, for a driver" \
        "[kernel] idle - the services take it from here" \
        "[serial] serial port ready: keys in, text out" \
        "refusals, each for its reason (" \
        "; no line is the kernel's here; no firmware map here); a free page" \
        "device-tree nodes described to init (" \
        "taaj:/> "; do
        grep -qF "$want" "$log.text" || { echo "riscv64-test: init: missing: $want - see $log"; failed=1; return; }
    done
    # The platform self-test (platform-dev-1): every refusal but
    # KernelLine (the PLIC has no line of the kernel's) asked, none failed.
    if grep -q "\[selftest\] platform: FAILED" "$log.text"; then
        echo "riscv64-test: init: the platform self-test failed - see $log"
        failed=1
        return
    fi
    grep -q "^risc-v says hello" "$log.text" || { echo "riscv64-test: init: the shell did not answer what was typed - see $log"; failed=1; return; }
    for bad in "panicked" " in the kernel at " "unexpected interrupt"; do
        if grep -qF "$bad" "$log.text"; then
            echo "riscv64-test: init: the kernel says \"$bad\" - see $log"
            failed=1
            return
        fi
    done
    echo "riscv64-test: init passed"
}
init_boot

# A screen and input (rv-screen-1): QEMU's ramfb, set up through fw_cfg
# as on AArch64, a virtio keyboard and tablet for hid; init then starts
# the display, and the terminal is a window on it. And the power handle,
# the SBI's kind, for the power service. No keys typed: the lines say
# each part came up.
screen_boot() {
    log=$OUT/screen.log
    rm -f "$log" "$log.text"
    qemu-system-riscv64 -M virt -m 512M -nographic -no-reboot -smp 2 -kernel "$IMAGE" \
        -device ramfb -device virtio-keyboard-device -device virtio-tablet-device < /dev/null > "$log" 2>&1 &
    qemu=$!
    waited=0
    until grep -aq '"terminal" opened' "$log" 2>/dev/null || [ $waited -ge 300 ]; do
        sleep 1
        waited=$((waited + 1))
    done
    sleep 2
    kill $qemu 2>/dev/null || true
    wait $qemu 2>/dev/null || true
    tr -d '\r' < "$log" > "$log.text"
    for want in "[screen] ramfb: 1024x768, 32 bits a pixel" \
        "framebuffer: 1024x768, handed to init" \
        "[sbi] power: off and reset - handed to init" \
        "[power] SBI: off and reset; ready" \
        "[hid] virtio keyboard at " \
        "[hid] virtio tablet at " \
        '"terminal" opened'; do
        grep -qF "$want" "$log.text" || { echo "riscv64-test: screen: missing: $want - see $log"; failed=1; return; }
    done
    for bad in "panicked" " in the kernel at " "unexpected interrupt" "has not answered for"; do
        if grep -qF "$bad" "$log.text"; then
            echo "riscv64-test: screen: \"$bad\" - see $log"
            failed=1
            return
        fi
    done
    echo "riscv64-test: screen passed"
}
screen_boot

# A fault kernel: built with the feature, booted until its report is
# complete (the backtrace's last line, or the overflow's one), then
# QEMU is stopped - the kernel has halted, as it does after any fault.
fault() {
    name=$1
    want=$2
    dir=$HERE/target/riscv64-$name
    (cd "$HERE" && CARGO_TARGET_DIR=$dir cargo build --release --quiet --target $TARGET --features "$name")
    python3 "$HERE/scripts/fill-symbols.py" "$dir/$TARGET/release/kernel64" > /dev/null
    "$OBJCOPY" -O binary "$dir/$TARGET/release/kernel64" "$OUT/$name.Image"
    log=$OUT/$name.log
    rm -f "$log" "$log.text"
    qemu-system-riscv64 -M virt -m 512M -nographic -no-reboot -kernel "$OUT/$name.Image" > "$log" 2>&1 &
    qemu=$!
    waited=0
    while [ $waited -lt 120 ]; do
        if grep -q "__kernel_start\|kernel stack overflow" "$log" 2>/dev/null; then
            sleep 1
            break
        fi
        sleep 1
        waited=$((waited + 1))
    done
    kill $qemu 2>/dev/null || true
    wait $qemu 2>/dev/null || true
    tr -d '\r' < "$log" > "$log.text"
    if grep -q "\[test\] FAILED" "$log.text" || ! grep -q "$want" "$log.text"; then
        echo "riscv64-test: $name: FAILED - no \"$want\" - see $log"
        failed=1
        return
    fi
    echo "riscv64-test: $name passed"
}

fault fault-page "load page fault in the kernel at 0x[0-9a-f]*, address 0xffffffff00000000"
fault fault-null "load page fault in the kernel at 0x[0-9a-f]*, address 0x0 "
fault fault-stack "kernel stack overflow: .*(the stack's guard page)"
fault fault-rodata "store page fault in the kernel at"
fault fault-nx "instruction page fault in the kernel at"

if [ $failed -ne 0 ]; then
    exit 1
fi
echo "riscv64-test: all passed"
