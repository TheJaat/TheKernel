#!/bin/sh
# mips64el-test.sh - boots the MIPS64 kernel (K173) on QEMU's Malta,
# and checks what it says.
#
#   usage: [QEMU=qemu-system-mips64el] mips64el-test.sh ELF OUT [DISK]
#
# ELF is the kernel `make kernel-mips64el` builds: QEMU's `-kernel`
# loads an ELF file itself, at its segments' physical addresses, and its
# boot code jumps to the entry (hw/mips/malta.c) - no firmware, no flat
# image. OUT is where the logs go. DISK, if given, is a TaajFS image
# for the init boot, on a virtio-blk-pci disk: since k173-7 the test
# disk (`make mips64el-disk`: every program and the C programs built for
# MIPS64, and bin/diskhello).
#
# The core is a Loongson-3A1000: MIPS64 release 2 with 48 bits of
# virtual address (QEMU's generic MIPS64 cores have 42, which would not
# hold the system's user layout; kernel64::mips64 says more).
#
# Two boots:
#   plain  `-append noinit`: the kernel's checks - exceptions, the XTLB
#          refill over its own page tables, CP0's timer and the i8259
#          pair, threads, the user checks' programs, IPC, files, kill, on
#          one CPU - then the board's reset (Malta has no off QEMU
#          honours), which with -no-reboot ends QEMU.
#   init   (k173-4) no `noinit`: init, the services, the serial port's
#          driver (the 16550's receive interrupt through the i8259 pair
#          on IP2) and the shell; a command is typed at the prompt and
#          its answer must come back. Then QEMU is stopped - the system
#          runs until told otherwise, and nothing here may tell it.
#          With DISK (k173-5): the disk on Malta's PCI bus, behind the
#          GT-64120, its registers in the memory window the kernel
#          opens - blk drives it on its pin (k173-6: INTA# through the
#          PIIX4's PIRQB to IRQ 10, level), fs mounts it, and the shell
#          runs programs from /bin (k173-7): cat (the disk's `welcome`,
#          "Hello from the host"), chello and cprint - C programs on
#          MIPS64's libc - and `diskhello`, a program only this disk has.
set -eu

ELF=$1
OUT=$2
DISK=${3:-}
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
[malta] command line: noinit
[irq] i8259 pair (the PIIX4'"'"'s, on IP2): 15 device lines, all masked
[timer] CP0 Count, measured against the i8254:
[selftest] timer: 10 interrupts
[selftest] context switch: there and back with a known value in each of 10 registers, none changed
[selftest] interrupts: 5 taken with a known value in each of 25 registers, none changed
[selftest] interrupts masked for 35 ms: no tick arrived
[selftest] threads: sleep(5) took
[hello] hello from user mode! I am process 1, running in user mode
[selftest] user: hello exited 42, spin, heapcheck and regs exited 0, peek, cli and memro were killed; 14 processes, nothing leaked
[selftest] ipc: echo service and client
[selftest] files: fs and fscheck, twice - every check passed
[selftest] kill: spinning, yielding, sleeping, waiting and not yet started
[kernel] MIPS64: the checks done; no init (the command line says noinit)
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

boot plain -append noinit

init_boot() {
    log=$OUT/init.log
    rm -f "$log" "$log.text"
    keys=$OUT/init.keys
    rm -f "$keys"
    mkfifo "$keys"
    set --
    if [ -n "$DISK" ]; then
        cp "$DISK" "$OUT/init.img"
        set -- -drive file="$OUT/init.img",if=none,format=raw,id=d0 -device virtio-blk-pci,drive=d0
    fi
    timeout -k 10 400 "$QEMU" -M malta -cpu Loongson-3A1000 -m 256M -display none -monitor none -serial stdio -no-reboot "$@" -kernel "$ELF" < "$keys" > "$log" 2>&1 &
    qemu=$!
    exec 3> "$keys"
    waited=0
    until grep -aq "taaj:/> " "$log" 2>/dev/null || [ $waited -ge 300 ]; do
        sleep 1
        waited=$((waited + 1))
    done
    sleep 2
    printf 'echo mips says hello\r' >&3
    waited=0
    until grep -aq "^mips says hello" "$log" 2>/dev/null || [ $waited -ge 30 ]; do
        sleep 1
        waited=$((waited + 1))
    done
    if [ -n "$DISK" ]; then
        # Each typed once the one before has answered (k173-7).
        for typed in "cat welcome|^Hello from the host" "chello mips64el|^argv\[1\] mips64el" \
            "cprint|^cprint: 7 lines went to standard output" 'diskhello|diskhello"? exited with code 42'; do
            printf '%s\r' "${typed%%|*}" >&3
            waited=0
            until grep -aEq "${typed#*|}" "$log" 2>/dev/null || [ $waited -ge 60 ]; do
                sleep 1
                waited=$((waited + 1))
            done
        done
    fi
    exec 3>&-
    kill $qemu 2>/dev/null || true
    wait $qemu 2>/dev/null || true
    rm -f "$keys" "$OUT/init.img"
    tr -d '\r' < "$log" > "$log.text"
    for want in "[kernel] serial port at 0x180003f8, interrupt 4 (edge): handed to init, for a driver" \
        "[kernel] idle - the services take it from here" \
        "[serial] serial port ready: keys in, text out" \
        "taaj:/> "; do
        grep -qF "$want" "$log.text" || { echo "mips64el-test: init: missing: $want - see $log"; failed=1; return; }
    done
    grep -q "^mips says hello" "$log.text" || { echo "mips64el-test: init: the shell did not answer what was typed - see $log"; failed=1; return; }
    if [ -n "$DISK" ]; then
        for want in "[pci] the GT-64120's bus 0" \
            "[pci] the PIIX4's PIRQA-D to IRQ 10, 10, 11, 11, level-triggered" \
            "[pci] 00:13.0: pin INTA# wired to GSI 10 (level, active low)" \
            "its pin's interrupts (wired)" \
            "[fs] ready: TaajFS on the disk"; do
            grep -qF "$want" "$log.text" || { echo "mips64el-test: init: missing: $want - see $log"; failed=1; return; }
        done
        grep -q "^\[blk\] virtio disk at 00:13.0, the modern interface" "$log.text" || { echo "mips64el-test: init: blk did not take the PCI disk - see $log"; failed=1; return; }
        grep -q "^Hello from the host" "$log.text" || { echo "mips64el-test: init: cat welcome did not print the file - see $log"; failed=1; return; }
        for want in "Hello from C" "argc 2" "argv[1] mips64el" "printf: 42 -7 ff 0X2A [   hi] [hi   ] [00042] x 100%" \
            "sizes: 18446744073709551615 -9223372036854775808" "cprint: 7 lines went to standard output"; do
            grep -qF "$want" "$log.text" || { echo "mips64el-test: init: a C program: missing: $want - see $log"; failed=1; return; }
        done
        grep -Eq 'diskhello"? exited with code 42' "$log.text" || { echo "mips64el-test: init: diskhello, the disk's program, did not run - see $log"; failed=1; return; }
    fi
    for bad in "panicked" "KERNEL PANIC" " in the kernel at " "unexpected interrupt"; do
        if grep -qF "$bad" "$log.text"; then
            echo "mips64el-test: init: the kernel says \"$bad\" - see $log"
            failed=1
            return
        fi
    done
    echo "mips64el-test: init passed"
}
init_boot

exit $failed
