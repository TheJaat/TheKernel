#!/bin/sh
# ppc64le-test.sh - boots the PowerPC64 little-endian kernel (K171,
# k171-kernel-1) in QEMU's pseries machine, and checks what it says.
#
#   usage: ppc64le-test.sh ELF OUT [DISK]
#
# ELF is the kernel `make kernel-ppc64le` builds: QEMU's `-kernel` loads
# an ELF file at physical 4 MiB, and SLOF - pseries's firmware - jumps to
# it with translation off and its client interface in r5. OUT is where
# the logs go. QEMU names the QEMU (qemu-system-ppc64 if unset).
#
# The kernel asks the firmware what it needs, has it agree to radix
# (`ibm,client-architecture-support`) and quiesces it; then runs its
# checks - interrupts, its radix tree, the decrementer, an IPI through
# XICS, threads; the other CPUs (k171-3); the first programs (user mode, IPC, files,
# kill: `make user-ppc64le`'s, built in) - and switches the machine off
# through RTAS, which ends QEMU.
#
# The boots (each but init with `noinit` on the command line):
#   plain     POWER9, one CPU, 512 MiB
#   smp2      two CPUs (k171-3): the second started by RTAS's start-cpu,
#             with its own stack, PID and decrementer; both count
#             together under a lock, the second sees a remap the first
#             made (tlbie, no IPI), both run threads (selftest smp) and
#             poke each other by XICS IPIs
#   smp4      four CPUs and 1 GiB: the same with three started
#   big       1 GiB and a command line
#   init      (k171-2) no `noinit`, two CPUs (k171-3): init, the services, the serial
#             driver on the vty's input (its XICS source) and the shell;
#             a command is typed at the prompt and must be answered.
#             With DISK, a TaajFS image on a virtio-blk-pci disk behind
#             the PCI host bridge - configuration through RTAS, DMA
#             through the bridge's TCE table, interrupts by MSI-X
#             messages the hypervisor gives (k171-3): blk drives it, fs mounts
#             it, and `ls`, `cat welcome` ("Hello from the host"),
#             `diskhello` (hello, exiting 42) and `chello ppc64le` (a C
#             program on PowerPC64's libc) run from it, and `cmem`, the C
#             library's strings and memory checks. Then QEMU is stopped:
#             nothing in the system switches it off.
#   bridge    (k171-3, with DISK) the disk behind a PCI-to-PCI bridge on
#             bus 1, as SLOF numbers it: found, its MSI-X messages given,
#             blk drives it and fs mounts it.
set -eu

ELF=$1
OUT=$2
DISK=${3:-}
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
[selftest] user: hello exited 42, spin, heapcheck and regscheck exited 0, peek, cli and memro were killed
[selftest] jit: a program'"'"'s page writable and runnable refused (Radix); jitrun with the jit handle ran code written at run time, from read-write and from read-only, and it stayed code; without it every READ_EXECUTE refused; each page'"'"'s data cache lines stored (dcbst) and instruction cache lines dropped on every CPU (icbi), then isync; nothing leaked
[selftest] ipc: echo service and client
[selftest] files: fs and fscheck, twice - every check passed
[selftest] kill: spinning, yielding, sleeping, waiting and not yet started
[cpu] programs'"'"' FP, VMX and VSX registers: made theirs on first use
[pci] host bridge BUID
[tce] DMA window: LIOBN
[selftest] TCE: DMA address
[kernel] PowerPC64: the checks done; no init (the command line says noinit)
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
    smp2 | smp4)
        cpus=${name#smp}
        others=$((cpus - 1))
        n=1
        while [ $n -lt "$cpus" ]; do
            grep -qF "[smp] CPU $n awake: server $n, PID $((n + 1)), translation on" "$log.text" || { echo "ppc64le-test: $name: CPU $n did not arrive"; failed=1; return; }
            n=$((n + 1))
        done
        for want in "[smp] $cpus CPUs awake: CPU 1 (id 1, server 1)" \
            "started by RTAS's start-cpu, each with its own stack and PID" \
            "[smp] counting together: $cpus CPUs reached ${cpus}00000 of ${cpus}00000 with a lock" \
            "[smp] remap: $others other CPU(s) read" \
            "[smp] $cpus CPUs run threads: each has its own decrementer (its first tick came due) and idle thread" \
            "[selftest] smp: threads ran on all $cpus CPUs at once" \
            "[selftest] wake-ups: a thread woken by a busy CPU ran on an idle one"; do
            grep -qF "$want" "$log.text" || { echo "ppc64le-test: $name: missing: $want"; failed=1; return; }
        done
        if grep -qF "FAILED" "$log.text"; then
            echo "ppc64le-test: $name: a check says FAILED"
            failed=1
            return
        fi ;;
    big)
        grep -qF "[firmware] memory 1024 MiB" "$log.text" || { echo "ppc64le-test: $name: not 1 GiB of memory"; failed=1; return; }
        grep -qF "[firmware] command line: noinit quiet=no" "$log.text" || { echo "ppc64le-test: $name: the command line was not read"; failed=1; return; } ;;
    esac
    echo "ppc64le-test: $name passed"
}

boot plain 512M -append noinit
boot smp2 512M -smp 2 -append noinit
boot smp4 1G -smp 4 -append noinit
boot big 1G -append "noinit quiet=no"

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
    timeout -k 10 600 "$QEMU" -M pseries -cpu power9 -m 512M -smp 2 -nographic -nodefaults -serial mon:stdio -no-reboot "$@" -kernel "$ELF" < "$keys" > "$log" 2>&1 &
    qemu=$!
    exec 3> "$keys"
    # type TEXT WANT SECONDS: types TEXT and Enter, a key at a time, and
    # waits for a line starting with WANT (an extended regex).
    type_and_wait() {
        printf '%s\n' "$1" | fold -w1 | while IFS= read -r key; do printf '%s' "$key" >&3; sleep 0.05; done
        printf '\r' >&3
        waited=0
        until grep -aEq "$2" "$log" 2>/dev/null || [ $waited -ge "$3" ]; do
            sleep 1
            waited=$((waited + 1))
        done
    }
    waited=0
    until grep -aq "taaj:/> " "$log" 2>/dev/null || [ $waited -ge 400 ]; do
        sleep 1
        waited=$((waited + 1))
    done
    sleep 2
    type_and_wait 'echo power says hello' '^power says hello' 30
    if [ -n "$DISK" ]; then
        type_and_wait 'ls' 'welcome' 30
        type_and_wait 'cat welcome' '^Hello from the host' 30
        type_and_wait 'diskhello' 'diskhello"? exited with code 42' 60
        type_and_wait 'chello ppc64le' '"chello" exited with code 0' 60
        type_and_wait 'cmem' '"cmem" exited with code' 60
    fi
    exec 3>&-
    kill $qemu 2>/dev/null || true
    wait $qemu 2>/dev/null || true
    rm -f "$keys" "$OUT/init.img"
    tr -d '\r' < "$log" > "$log.text"
    for want in "[kernel] the hypervisor's vty: its input on XICS source" \
        "[kernel] idle - the services take it from here" \
        "[serial] serial port ready: keys in, text out" \
        "taaj:/> "; do
        grep -qF "$want" "$log.text" || { echo "ppc64le-test: init: missing: $want - see $log"; failed=1; return; }
    done
    grep -q "^power says hello" "$log.text" || { echo "ppc64le-test: init: the shell did not answer what was typed - see $log"; failed=1; return; }
    if [ -n "$DISK" ]; then
        for want in "[pci] host bridge BUID" \
            "[selftest] TCE: DMA address" \
            "[fs] ready: TaajFS on the disk"; do
            grep -qF "$want" "$log.text" || { echo "ppc64le-test: init: missing: $want - see $log"; failed=1; return; }
        done
        grep -q "^\[blk\] virtio disk at 00:0[0-9a-f].0, the modern interface" "$log.text" || { echo "ppc64le-test: init: blk did not take the PCI disk - see $log"; failed=1; return; }
        # k171-3: its interrupts, MSI-X messages the hypervisor gave
        # (ibm,change-msi) on an XICS source - not polled - and they come.
        grep -q "^\[pci\] 00:0[0-9a-f].0: [0-9]* MSI-X message(s) from the hypervisor (ibm,change-msi)" "$log.text" || { echo "ppc64le-test: init: no MSI-X messages for the disk - see $log"; failed=1; return; }
        grep -q "^\[blk\] virtio disk at .* MSI-X interrupts" "$log.text" || { echo "ppc64le-test: init: blk polls the disk - see $log"; failed=1; return; }
        grep -qF "[pci] 10 interrupt(s) from PCI functions' messages so far" "$log.text" || { echo "ppc64le-test: init: the disk's interrupts did not come - see $log"; failed=1; return; }
        # Entry 0 to the started CPU (k171-3's review): a PCI interrupt
        # taken by a CPU other than the boot one.
        grep -q "^\[pci\] 00:0[0-9a-f].0: MSI-X entry 0 is XICS source 0x[0-9a-f]*, to CPU 1 (server 1)" "$log.text" || { echo "ppc64le-test: init: the disk's message is not routed to CPU 1 - see $log"; failed=1; return; }
        grep -q "^Hello from the host" "$log.text" || { echo "ppc64le-test: init: cat welcome did not show the disk's file - see $log"; failed=1; return; }
        grep -Eq 'diskhello"? exited with code 42' "$log.text" || { echo "ppc64le-test: init: diskhello, the disk's program, did not run - see $log"; failed=1; return; }
        for want in "Hello from C" "argc 2" "argv[1] ppc64le" "strings: 28 checks, all passed" "memory: 20 checks, all passed"; do
            grep -qxF "$want" "$log.text" || { echo "ppc64le-test: init: the C programs: missing: $want - see $log"; failed=1; return; }
        done
    fi
    for bad in "panicked" "KERNEL PANIC" " in the kernel at " "unexpected interrupt"; do
        if grep -qF "$bad" "$log.text"; then
            echo "ppc64le-test: init: the kernel says \"$bad\" - see $log"
            failed=1
            return
        fi
    done
    echo "ppc64le-test: init passed"
}
init_boot

bridge_boot() {
    log=$OUT/bridge.log
    rm -f "$log" "$log.text"
    cp "$DISK" "$OUT/bridge.img"
    timeout -k 10 600 "$QEMU" -M pseries -cpu power9 -m 512M -smp 2 -nographic -nodefaults -serial mon:stdio -no-reboot \
        -device pci-bridge,id=b1,chassis_nr=1,addr=2 -drive file="$OUT/bridge.img",if=none,format=raw,id=d0 -device virtio-blk-pci,drive=d0,bus=b1,addr=3 \
        -kernel "$ELF" < /dev/null > "$log" 2>&1 &
    qemu=$!
    waited=0
    until grep -aqF "[fs] ready: TaajFS on the disk" "$log" 2>/dev/null || [ $waited -ge 400 ]; do
        sleep 1
        waited=$((waited + 1))
    done
    sleep 2
    kill $qemu 2>/dev/null || true
    wait $qemu 2>/dev/null || true
    rm -f "$OUT/bridge.img"
    tr -d '\r' < "$log" > "$log.text"
    for want in "[pci] 00:02.0 1b36:0001 class 06.04.00" \
        "[pci] 01:03.0 1af4:1001 class 01.00.00" \
        "[pci] 01:03.0: MSI-X entry 0 is XICS source" \
        "[blk] virtio disk at 01:03.0, the modern interface" \
        "[fs] ready: TaajFS on the disk"; do
        grep -qF "$want" "$log.text" || { echo "ppc64le-test: bridge: missing: $want - see $log"; failed=1; return; }
    done
    # k171-3's review: the disk interrupts (not polled), by a message
    # routed to the started CPU, and they come.
    grep -q "^\[pci\] 01:03.0: MSI-X entry 0 is XICS source 0x[0-9a-f]*, to CPU 1 (server 1)" "$log.text" || { echo "ppc64le-test: bridge: the disk's message is not routed to CPU 1 - see $log"; failed=1; return; }
    grep -q "^\[blk\] virtio disk at 01:03.0.* MSI-X interrupts" "$log.text" || { echo "ppc64le-test: bridge: blk polls the disk - see $log"; failed=1; return; }
    grep -q "^\[pci\] [0-9]* interrupt(s) from PCI functions' messages so far" "$log.text" || { echo "ppc64le-test: bridge: the disk's interrupts did not come - see $log"; failed=1; return; }
    for bad in "panicked" "KERNEL PANIC" " in the kernel at " "unexpected interrupt" "FAILED"; do
        if grep -qF "$bad" "$log.text"; then
            echo "ppc64le-test: bridge: the kernel says \"$bad\" - see $log"
            failed=1
            return
        fi
    done
    echo "ppc64le-test: bridge passed"
}
if [ -n "$DISK" ]; then
    bridge_boot
fi

if [ $failed -ne 0 ]; then
    exit 1
fi
echo "ppc64le-test: all passed"
