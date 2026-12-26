#!/bin/sh
# mips64el-test.sh - boots the MIPS64 kernel (K173) on QEMU's Malta and
# on its loongson3-virt (k173-8), and checks what it says.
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
#
# Then the same kernel on loongson3-virt (k173-8): LEFI's memory map,
# the LIOINTC, the Goldfish clock, its power register - and more CPUs,
# started through their IPI mailboxes:
#   loongson2  `-smp 2 -append noinit`: the plain boot's checks, and the
#              CPUs' - counting together, threads on both, a wake-up by
#              IPI, the TLB told on both - then off.
#   loongson4  the same on four CPUs.
#   loongson-init  `-smp 2`, with DISK on the PCI Express host (ECAM;
#              its pin on the LIOINTC): init, the shell, the same
#              commands as Malta's init boot.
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
[paging] a kernel page read under ASID 
[malta] command line: noinit
[irq] i8259 pair (the PIIX4'"'"'s, on IP2): 15 device lines, all masked
[timer] CP0 Count, measured against the i8254:
[selftest] timer: 10 interrupts
[selftest] context switch: there and back with a known value in each of 10 registers, none changed
[selftest] interrupts: 5 taken with a known value in each of 25 registers, none changed
[selftest] interrupts masked for 35 ms: no tick arrived
[selftest] threads: sleep(5) took
[hello] hello from user mode! I am process 1, running in user mode
[selftest] user: hello exited 42, spin, heapcheck, regs and regscheck exited 0, peek, cli and memro were killed; 16 processes, nothing leaked
[selftest] jit: no NX on this CPU: no page can be kept from running, W^X not held by the tables (Mips); jitrun with the jit handle ran code written at run time, from read-write and from read-only, and it stayed code; without it every READ_EXECUTE refused; each page'"'"'s lines synchronised (synci) and a hazard barrier (jr.hb); 0 other CPU(s) dropped their instruction caches on an IPI; nothing leaked
[selftest] ipc: echo service and client
[selftest] files: fs and fscheck, twice - every check passed
[selftest] kill: spinning, yielding, sleeping, waiting and not yet started
[kernel] MIPS64: the checks done; no init (the command line says noinit)
[kernel] switching the machine off'

# loongson3-virt's plain boots (k173-8): these, in this order. CPUS is
# put in where it says @CPUS@.
EXPECT_LOONGSON='Hello from TheTaaJ!
64-bit kernel on MIPS64
[board] loongson3-virt: LEFI'"'"'s tables at 0xffffffff9fc01000
[cpu] resumed after the breakpoint - exceptions round-trip
[lefi] memory 0x0+0xf000000 (240 MiB)
[lefi] memory 0x90000000+0x30000000 (768 MiB)
[lefi] @CPUS@ CPU(s), the boot core 0
[memory] page tables of 4 levels (Mips)
[selftest] memory: all passed
[paging] one address mapped to the page at
[paging] a kernel page read under ASID 
[board] command line: noinit
[irq] LIOINTC (on IP2; IPIs on IP6): 32 inputs, all held, routed to this CPU
[timer] CP0 Count, measured against the Goldfish clock:
[selftest] timer: 10 interrupts
[selftest] interrupts masked for 35 ms: no tick arrived
[clock] the Goldfish clock says
[smp] IPIs: this CPU
[smp] @CPUS@ CPUs awake: CPU 1 (CPUNum
[smp] counting together: @CPUS@ CPUs reached
[selftest] threads: sleep(5) took
[smp] @CPUS@ CPUs run threads: each has its own timer and idle thread
[selftest] wake-ups: a thread woken by a busy CPU ran on an idle one
[selftest] smp: threads ran on all @CPUS@ CPUs at once
[smp] the TLB on every CPU: a page read on
[hello] hello from user mode! I am process 1, running in user mode
[selftest] user: hello exited 42, spin, heapcheck, regs and regscheck exited 0, peek, cli and memro were killed; 16 processes, nothing leaked
[selftest] jit: no NX on this CPU: no page can be kept from running, W^X not held by the tables (Mips); jitrun with the jit handle ran code written at run time, from read-write and from read-only, and it stayed code; without it every READ_EXECUTE refused; each page'"'"'s lines synchronised (synci) and a hazard barrier (jr.hb); @OTHERS@ other CPU(s) dropped their instruction caches on an IPI; nothing leaked
[selftest] ipc: echo service and client
[selftest] files: fs and fscheck, twice - every check passed
[selftest] kill: spinning, yielding, sleeping, waiting and not yet started
[kernel] MIPS64: the checks done; no init (the command line says noinit)
[kernel] switching the machine off'

LOONGSON="-M loongson3-virt -cpu Loongson-3A1000 -m 1G -nodefaults"

failed=0
# boot NAME EXPECTED MACHINE QEMU-ARGUMENTS...
boot() {
    name=$1
    expected=$2
    machine=$3
    shift 3
    log=$OUT/$name.log
    rm -f "$log" "$log.text"
    # The kernel resets the board itself; the timeout is for a kernel
    # that does not get that far. -k 10: a QEMU that takes no notice of
    # the TERM is killed 10 s later.
    # shellcheck disable=SC2086 # the machine's words
    if ! timeout -k 10 300 "$QEMU" $machine -display none -monitor none -serial stdio -no-reboot "$@" -kernel "$ELF" > "$log" 2>&1; then
        echo "mips64el-test: $name: QEMU did not end by itself (the kernel never reset the board) - see $log"
        failed=1
        return
    fi
    tr -d '\r' < "$log" > "$log.text"
    if ! python3 - "$log.text" "$expected" <<'CHECK'
import sys
text = open(sys.argv[1], errors="replace").read()
at = 0
for line in sys.argv[2].split("\n"):
    found = text.find(line, at)
    if found < 0:
        print(f"  missing, or out of order: {line!r}")
        sys.exit(1)
    at = found + len(line)
for bad in ("panicked", "KERNEL PANIC", " in the kernel at ", "unexpected interrupt", "FAILED"):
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

boot plain "$EXPECT" "-M malta -cpu Loongson-3A1000 -m 256M" -append noinit
for cpus in 2 4; do
    boot "loongson$cpus" "$(printf '%s' "$EXPECT_LOONGSON" | sed "s/@CPUS@/$cpus/g; s/@OTHERS@/$((cpus - 1))/g")" "$LOONGSON" -smp $cpus -append noinit
done

# init_boot NAME BOARD MACHINE QEMU-ARGUMENTS...: BOARD malta or loongson.
init_boot() {
    name=$1
    board=$2
    machine=$3
    shift 3
    log=$OUT/$name.log
    rm -f "$log" "$log.text"
    keys=$OUT/init.keys
    rm -f "$keys"
    mkfifo "$keys"
    if [ -n "$DISK" ]; then
        cp "$DISK" "$OUT/init.img"
        set -- "$@" -drive file="$OUT/init.img",if=none,format=raw,id=d0 -device virtio-blk-pci,drive=d0
    fi
    # shellcheck disable=SC2086 # the machine's words
    timeout -k 10 400 "$QEMU" $machine -display none -monitor none -serial stdio -no-reboot "$@" -kernel "$ELF" < "$keys" > "$log" 2>&1 &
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
    if [ "$board" = malta ]; then
        serial="[kernel] serial port at 0x180003f8, interrupt 4 (edge): handed to init, for a driver"
    else
        serial="[kernel] serial port at 0x1fe001e0, interrupt 0 (level): handed to init, for a driver"
    fi
    for want in "$serial" \
        "[kernel] idle - the services take it from here" \
        "[serial] serial port ready: keys in, text out" \
        "taaj:/> "; do
        grep -qF "$want" "$log.text" || { echo "mips64el-test: $name: missing: $want - see $log"; failed=1; return; }
    done
    grep -q "^mips says hello" "$log.text" || { echo "mips64el-test: $name: the shell did not answer what was typed - see $log"; failed=1; return; }
    if [ -n "$DISK" ]; then
        if [ "$board" = malta ]; then
            set -- "[pci] the GT-64120's bus 0" \
                "[pci] the PIIX4's PIRQA-D to IRQ 10, 10, 11, 11, level-triggered" \
                "[pci] 00:13.0: pin INTA# wired to GSI 10 (level, active low)"
            disk=00:13.0
        else
            # QEMU's first free slot on the root bus: 00:01.0, its INTA#
            # on the LIOINTC's input 3 (GPEX's swizzle).
            set -- "[pci] PCI Express: configuration space at 0x1a000000" \
                "[pci] 00:01.0: pin INTA# wired to GSI 3 (level, active low)"
            disk=00:01.0
        fi
        for want in "$@" "its pin's interrupts (wired)" "[fs] ready: TaajFS on the disk"; do
            grep -qF "$want" "$log.text" || { echo "mips64el-test: $name: missing: $want - see $log"; failed=1; return; }
        done
        grep -q "^\[blk\] virtio disk at $disk, the modern interface" "$log.text" || { echo "mips64el-test: $name: blk did not take the PCI disk - see $log"; failed=1; return; }
        grep -q "^Hello from the host" "$log.text" || { echo "mips64el-test: $name: cat welcome did not print the file - see $log"; failed=1; return; }
        for want in "Hello from C" "argc 2" "argv[1] mips64el" "printf: 42 -7 ff 0X2A [   hi] [hi   ] [00042] x 100%" \
            "sizes: 18446744073709551615 -9223372036854775808" "cprint: 7 lines went to standard output"; do
            grep -qF "$want" "$log.text" || { echo "mips64el-test: $name: a C program: missing: $want - see $log"; failed=1; return; }
        done
        grep -Eq 'diskhello"? exited with code 42' "$log.text" || { echo "mips64el-test: $name: diskhello, the disk's program, did not run - see $log"; failed=1; return; }
    fi
    for bad in "panicked" "KERNEL PANIC" " in the kernel at " "unexpected interrupt"; do
        if grep -qF "$bad" "$log.text"; then
            echo "mips64el-test: $name: the kernel says \"$bad\" - see $log"
            failed=1
            return
        fi
    done
    echo "mips64el-test: $name passed"
}
init_boot init malta "-M malta -cpu Loongson-3A1000 -m 256M"
init_boot loongson-init loongson "$LOONGSON" -smp 2

exit $failed
