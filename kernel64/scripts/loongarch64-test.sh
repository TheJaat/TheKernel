#!/bin/sh
# loongarch64-test.sh - boots the LoongArch64 kernel (K170, its first
# step) in QEMU's `virt` machine, and checks what it says.
#
#   usage: loongarch64-test.sh ELF OUT
#
# ELF is the kernel `make kernel-loongarch64` builds: QEMU's `-kernel`
# loads an ELF file itself, at its segments' physical addresses, and
# starts it with the MMU off (hw/loongarch/boot.c) - no firmware, no
# flat image. OUT is where the logs go.
#
# The kernel runs its checks - exceptions, its own page tables and TLB
# refill, the constant timer, threads, on one CPU; since k170-loong-1
# the programs' own (user mode, regs, ctls for the C library's
# thread-locals, jitrun, regscheck, IPC, files, kill) - and, told
# `noinit`, switches the machine off (QEMU's GED), which ends QEMU. The
# `init` boot goes on to init and the shell, and is typed at.
#
# The boots:
#   plain     the virt machine as QEMU makes it (one la464 CPU)
#   smp2      two CPUs: the second is left asleep, and says so
#   init      no `noinit`: init starts, with the serial port's driver
#             (its line through the PCH-PIC and EIOINTC) and the shell;
#             the shell's own commands are typed and answered (no disk
#             yet, so no program from /bin: see the journal's Not done)
#   fault-page, fault-null, fault-stack, fault-rodata, fault-nx
#             kernels built to fault on purpose (as riscv64-test's): each
#             fault must be caught by the exception entry and reported -
#             which, what address, the registers, a backtrace; a stack
#             overflow from a stack of its own. The kernel then stops,
#             and QEMU is ended here.
set -eu

ELF=$1
OUT=$2
mkdir -p "$OUT"
HERE=$(cd "$(dirname "$0")/.." && pwd)
TARGET=loongarch64-unknown-none-softfloat

# Every boot must say these, in this order.
EXPECT='Hello from TheTaaJ!
64-bit kernel on LoongArch
[cpu] resumed after the breakpoint - exceptions round-trip
48 physical and 48 virtual address bits, counter at 100000000 Hz
[tree] device tree at 0x100000:
[tree] memory      0x0 - 0x10000000
[tree] serial      16550 at 0x1fe001e0, named as the console
[memory] page tables of 4 levels (LoongArch)
[paging] the low half is empty
[paging] one address mapped to the page at
[timer] the constant timer: counts at 100000000 Hz
[selftest] timer: 10 interrupts
[selftest] context switch: there and back with a known value in each of 10 registers, none changed
[selftest] interrupts: 5 taken with a known value in each of 26 registers, none changed
[selftest] interrupts masked for 35 ms: no tick arrived
[selftest] threads: sleep(5) took
[hello] hello from user mode! I am process
running at privilege level 3
[regs] at the start: 28 registers zero, the stack pointer a multiple of 16
[regs] 25 registers and the stack pointer, through system calls and timer interrupts for 5 ticks: none changed
[selftest] user: hello exited 42, spin, heapcheck, regs, ctls and regscheck exited 0, peek, cli and memro were killed; 18 processes, nothing leaked
[selftest] ipc: echo service and client - rights, transfer, backpressure, crash isolation; 0 channels left
[selftest] files: fs and fscheck, twice - every check passed, 0 channels and no frames left
[selftest] kill: spinning, yielding, sleeping, waiting and not yet started - each stopped within 3 ticks; nothing leaked
[kernel] LoongArch: the checks done; no init (the command line says noinit)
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
    if ! timeout -k 10 120 qemu-system-loongarch64 -M virt -m 512M -nographic -no-reboot "$@" -kernel "$ELF" > "$log" 2>&1; then
        echo "loongarch64-test: $name: QEMU did not end by itself (the kernel never switched it off) - see $log"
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
for bad in ("panicked", "[cpu] kernel stack overflow", " in the kernel at ", "unexpected interrupt"):
    if bad in text:
        print(f"  the kernel says {bad!r}")
        sys.exit(1)
CHECK
    then
        echo "loongarch64-test: $name: FAILED - see $log"
        failed=1
        return
    fi
    # The system table QEMU made must have named the tree (the kernel
    # looks at QEMU's own address only when it did not).
    if grep -qF "the tree found at QEMU's address instead" "$log.text"; then
        echo "loongarch64-test: $name: the system table did not name the device tree - see $log"
        failed=1
        return
    fi
    # irq-time-1: the handlers' time counted apart, and not left open.
    # The clock starts after the self-tests here: "not timed" is right.
    if ! grep -qE "\[selftest\] interrupt time: ([0-9]+ timer interrupts in [0-9]+ us, [0-9]+ us in their handlers|not timed - the clock has not started)" "$log.text"; then
        echo "loongarch64-test: $name: no interrupt-time self-test line (irq-time-1) - see $log"
        failed=1
        return
    fi
    case $name in
    smp2) grep -qF "[smp] 1 more CPU(s) in the tree: left asleep" "$log.text" || { echo "loongarch64-test: $name: the second CPU was not named"; failed=1; return; } ;;
    esac
    echo "loongarch64-test: $name passed"
}

boot plain -append noinit
boot smp2 -smp 2 -append noinit

# init (k170-loong-1): no `noinit`, so after its checks the kernel
# starts init, which starts the serial port's driver (the 16550, on the
# PCH-PIC's line 2) and the shell. Commands are typed at the prompt,
# through QEMU's serial line, and their answers must come back: the
# shell's own echo and ps (the process list, the serial driver in it) -
# both the shell's own commands, as programs from /bin need a disk,
# which LoongArch has not yet (PCI); then QEMU is stopped - the
# system runs until it is told otherwise, and nothing here may tell it.
init_boot() {
    log=$OUT/init.log
    rm -f "$log" "$log.text"
    keys=$OUT/init.keys
    rm -f "$keys"
    mkfifo "$keys"
    qemu-system-loongarch64 -M virt -m 512M -nographic -no-reboot -kernel "$ELF" < "$keys" > "$log" 2>&1 &
    qemu=$!
    exec 3> "$keys"
    waited=0
    until grep -aq "taaj:/> " "$log" 2>/dev/null || [ $waited -ge 300 ]; do
        sleep 1
        waited=$((waited + 1))
    done
    sleep 2
    say() {
        printf '%s\r' "$1" >&3
        waited=0
        until grep -aq "$2" "$log" 2>/dev/null || [ $waited -ge 30 ]; do
            sleep 1
            waited=$((waited + 1))
        done
    }
    say 'echo loongarch says hello' '^loongarch says hello'
    # A command that asks the kernel (the process list): the services
    # and the serial driver, each a LoongArch program in user mode.
    say 'ps' 'processes, [0-9]* threads'
    exec 3>&-
    kill $qemu 2>/dev/null || true
    wait $qemu 2>/dev/null || true
    rm -f "$keys"
    tr -d '\r' < "$log" > "$log.text"
    for want in "[irq] PCH-PIC and EIOINTC: 32 device lines, all masked, taken on HWI1" \
        "[kernel] serial port at 0x1fe001e0, interrupt 2 (level): handed to init, for a driver" \
        "[kernel] idle - the services take it from here" \
        "[serial] serial port ready: keys in, text out" \
        "taaj:/> "; do
        grep -qF "$want" "$log.text" || { echo "loongarch64-test: init: missing: $want - see $log"; failed=1; return; }
    done
    grep -q "^loongarch says hello" "$log.text" || { echo "loongarch64-test: init: the shell did not answer what was typed - see $log"; failed=1; return; }
    grep -Eq "^ +[0-9]+  serial +running" "$log.text" || { echo "loongarch64-test: init: ps did not list the serial driver - see $log"; failed=1; return; }
    for bad in "panicked" " in the kernel at " "unexpected interrupt"; do
        if grep -qF "$bad" "$log.text"; then
            echo "loongarch64-test: init: the kernel says \"$bad\" - see $log"
            failed=1
            return
        fi
    done
    echo "loongarch64-test: init passed"
}
init_boot

# A fault kernel: built with the feature, booted until its report is
# complete (the backtrace's last line, or the overflow's one), then
# QEMU is stopped - the kernel has halted, as it does after any fault.
#
# QEMU's log of exceptions (-d int) goes through a pipe that keeps only
# the first refusal to execute: see fault-nx below.
fault() {
    name=$1
    want=$2
    dir=$HERE/target/loongarch64-$name
    (cd "$HERE" && CARGO_TARGET_DIR=$dir cargo build --release --quiet --target $TARGET --features "$name")
    python3 "$HERE/scripts/fill-symbols.py" "$dir/$TARGET/release/kernel64" > /dev/null
    log=$OUT/$name.log
    rm -f "$log" "$log.text"
    rm -f "$log.int" "$log.refused"
    mkfifo "$log.int"
    # Reads to the end: QEMU must never wait for a full pipe.
    awk '/Page Not Executable exception/ && !seen { print; fflush(); seen = 1 }' "$log.int" > "$log.refused" &
    reader=$!
    qemu-system-loongarch64 -M virt -m 512M -nographic -no-reboot -d int -D "$log.int" -kernel "$dir/$TARGET/release/kernel64" > "$log" 2>&1 &
    qemu=$!
    waited=0
    while [ $waited -lt 120 ]; do
        if grep -q "__kernel_start\|kernel stack overflow" "$log" 2>/dev/null; then
            sleep 1
            break
        fi
        # Refused, and a few seconds for the kernel to say so.
        if [ "$name" = fault-nx ] && [ -s "$log.refused" ]; then
            refused=$((${refused:-0} + 1))
            [ "$refused" -lt 5 ] || break
        fi
        sleep 1
        waited=$((waited + 1))
    done
    # A QEMU in the loop described below takes no notice of a TERM: 10 s,
    # then a KILL.
    kill $qemu 2>/dev/null || true
    waited=0
    while kill -0 $qemu 2>/dev/null && [ $waited -lt 10 ]; do
        sleep 1
        waited=$((waited + 1))
    done
    kill -9 $qemu 2>/dev/null || true
    wait $qemu 2>/dev/null || true
    wait $reader 2>/dev/null || true
    rm -f "$log.int"
    tr -d '\r' < "$log" > "$log.text"
    # fault-nx: QEMU 10.2 (read at tag v10.2.0, target/loongarch/tcg/
    # tcg_cpu.c) never delivers this exception. It first reads the
    # refused instruction for CSR.BADI, from the page it may not be
    # fetched from: refused again, for ever. Later QEMUs do not read it.
    # There, QEMU's own line is the proof - at the kernel's `DATA`, the
    # page was not executable and the CPU did not run it. What the
    # kernel says of it is not tested then, and the test says that.
    if [ "$name" = fault-nx ] && ! grep -q "\[test\] FAILED\|$want" "$log.text"; then
        data=$(sed -n 's/^\[test\] the data is at 0x\([0-9a-f]*\)$/\1/p' "$log.text")
        if [ -n "$data" ] && grep -qi "pc 0*$data " "$log.refused"; then
            echo "loongarch64-test: $name passed (the CPU refused to run data at 0x$data; this QEMU never tells the kernel, so its report is not tested)"
            return
        fi
    fi
    if grep -q "\[test\] FAILED" "$log.text" || ! grep -q "$want" "$log.text"; then
        echo "loongarch64-test: $name: FAILED - no \"$want\" - see $log"
        failed=1
        return
    fi
    echo "loongarch64-test: $name passed"
}

fault fault-page "page fault (load) in the kernel at 0x[0-9a-f]*, address 0xffffffff00000000"
fault fault-null "page fault (load) in the kernel at 0x[0-9a-f]*, address 0x0 "
fault fault-stack "kernel stack overflow: .*(the stack's guard page)"
fault fault-rodata "write to a read-only page in the kernel at"
fault fault-nx "execute of a non-executable page in the kernel at"

if [ $failed -ne 0 ]; then
    exit 1
fi
echo "loongarch64-test: all passed"
