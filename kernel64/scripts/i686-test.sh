#!/bin/sh
# i686-test.sh - boots the 32-bit kernel (K175) in QEMU's PC, and checks
# what it says.
#
#   usage: i686-test.sh KERNEL OUT [DISK [IPCBENCH]]
#
# KERNEL is the ELF `make kernel-i686` makes, booted by QEMU's own
# multiboot loader (`-kernel`); OUT a directory for the logs; DISK the
# i686 disk (`make i686-disk`), booted from a copy - no disk boot
# without it; IPCBENCH ipcbench built for i686, put in the jit boot's
# copy's /bin (`make i686-disk` signed it for that; TFSTOOL, or the
# tree's).
#
# The boots:
#   checks  two CPUs (k175-7: the second started through the 32-bit
#           trampoline), `noinit`: the kernel's checks - memory,
#           interrupts, threads, several CPUs (threads on both, hand-offs
#           between them, one taken offline and back, wake-ups), the FP
#           state - and the programs' (user mode, ctls for the C
#           library's thread-locals, IPC, files, kill); then the machine
#           is switched off through the FADT, which ends QEMU
#   init    one CPU, no `noinit`: keeper and init start, with COM1's driver and
#           the shell; a command is typed at the prompt, through QEMU's
#           serial line, and its answer must come back
#   disk    (k175-7) two CPUs, the i686 disk on a virtio disk and a virtio network
#           card, both PCI functions the kernel hands to init: fs on the
#           disk, an address from QEMU's DHCP, the power service's ACPI;
#           `ls`, `cat welcome` and `primes 50` (a program from the disk)
#           typed and answered, then `poweroff`, which must end QEMU
#   jit     (ports-32-jit-1) the disk boot on a CPU with NX (qemu32,+nx):
#           the kernel's jit check with W^X refused by the tables;
#           jitcheck, jitdeny and `with programs ipcbench ways` typed at
#           the shell
#   panic   (k175-7) two CPUs, `panic`: the kernel panics on purpose
#           after the checks of several CPUs (the other CPU sent its
#           stopping NMI) - the panic's line and a backtrace through ebp's 4-byte
#           records naming the function that panicked and kernel_main
#   memory  (k175-8) two boots, `noinit hmem`, with 3 GiB and with 8 GiB:
#           every MiB of the RAM counted, what the direct map does not hold
#           as high memory; the kernel's checks of it (frames written,
#           copied and zeroed through temporary mappings, the highest
#           frame - above 4 GiB with 8 - written and read back; k175-9:
#           low memory filled by the kernel's frames turning the pressure
#           signal on while high memory is free, off once given back); then
#           copies of hmemcheck filling more than the direct map holds,
#           every page checked. With KVM where /dev/kvm can be opened
#           (I686_KVM=no for QEMU's own CPU); `-m 8G` asks the host for
#           up to 5 GiB, so `hmem=7` caps the programs there
set -eu

KERNEL=$1
OUT=$2
DISK=${3:-}
IPCBENCH=${4:-}
TFSTOOL=${TFSTOOL:-$(cd "$(dirname "$0")/../../.." && pwd)/tools/tfstool-rs/target/release/tfstool}
mkdir -p "$OUT"

# The checks boot must say these, in this order.
EXPECT='Hello from TheTaaJ!
32-bit kernel on i686
[cpu] resumed after the breakpoint - exceptions round-trip
[smp] CPU 1 awake: APIC id 1
[smp] 2 CPUs awake: CPU 1 started through the page at
[selftest] fpu: new threads start with the reset FP state
[smp] 2 CPUs run threads: each has its own timer and idle thread
[selftest] smp: threads ran on all 2 CPUs at once; 40000 hand-offs between two threads, none lost; nothing leaked
[selftest] CPU 1 taken offline and back (K256)
[selftest] wake-ups: a thread woken by a busy CPU ran on an idle one
[selftest] user: hello exited 42, spin, heapcheck, gs, ctls and regscheck exited 0, peek, cli and memro were killed; 18 processes, nothing leaked
[selftest] aslr: one program loaded 8 times:
[selftest] jit: no NX on this CPU: no page can be kept from running, W^X not held by the tables (X86Pae); jitrun with the jit handle ran code written at run time, from read-write and from read-only, and it stayed code; without it every READ_EXECUTE refused; no instruction-cache step (the PC'"'"'s fetches follow writes); nothing leaked
[selftest] ipc: echo service and client - rights, transfer, backpressure, crash isolation; 0 channels left
[selftest] files: fs and fscheck, twice - every check passed, 0 channels and no frames left
[selftest] kill: spinning, yielding, sleeping, waiting and not yet started - each stopped within 3 ticks; nothing leaked
[kernel] i686: the checks done; no init (the command line says noinit)
[kernel] switching the machine off'

failed=0

check_bad() {
    for bad in "panicked" "KERNEL PANIC" " in the kernel at " "double fault" "unexpected interrupt"; do
        if grep -qF "$bad" "$1"; then
            echo "i686-test: $2: the kernel says \"$bad\" - see $1"
            return 1
        fi
    done
}

checks_boot() {
    log=$OUT/checks.log
    rm -f "$log" "$log.text"
    if ! timeout -k 10 240 qemu-system-i386 -m 1G -smp 2 -display none -serial stdio -no-reboot \
        -append noinit -kernel "$KERNEL" < /dev/null > "$log" 2>&1; then
        echo "i686-test: checks: QEMU did not end by itself (the kernel never switched it off) - see $log"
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
        echo "i686-test: checks: FAILED - see $log"
        failed=1
        return
    fi
    check_bad "$log.text" checks || { failed=1; return; }
    echo "i686-test: checks passed"
}

# The system runs until it is told otherwise, and nothing here tells it:
# QEMU is stopped once the answer came back.
init_boot() {
    log=$OUT/init.log
    rm -f "$log" "$log.text"
    keys=$OUT/init.keys
    rm -f "$keys"
    mkfifo "$keys"
    # A QEMU that ended early (a kernel that switched off, or stopped)
    # makes the typing fail, not this script: the checks below say why.
    trap '' PIPE
    qemu-system-i386 -m 1G -display none -serial stdio -no-reboot -kernel "$KERNEL" < "$keys" > "$log" 2>&1 &
    qemu=$!
    exec 3> "$keys"
    waited=0
    # A panic ends the wait: the prompt will not come.
    until grep -aq "taaj:/> \|KERNEL PANIC" "$log" 2>/dev/null || [ $waited -ge 300 ]; do
        sleep 1
        waited=$((waited + 1))
    done
    sleep 2
    printf 'echo i686 says hello\r' >&3 2>/dev/null || true
    waited=0
    until grep -aq "^i686 says hello" "$log" 2>/dev/null || [ $waited -ge 30 ]; do
        sleep 1
        waited=$((waited + 1))
    done
    exec 3>&-
    trap - PIPE
    kill $qemu 2>/dev/null || true
    wait $qemu 2>/dev/null || true
    rm -f "$keys"
    tr -d '\r' < "$log" > "$log.text"
    for want in "[kernel] COM1 at port 0x3f8, ISA IRQ 4: handed to init, for a driver" \
        "[serial] serial port ready: keys in, text out" \
        "[init] started: registry fs" \
        "[shell] ready" \
        "taaj:/> "; do
        grep -qF "$want" "$log.text" || { echo "i686-test: init: missing: $want - see $log"; failed=1; return; }
    done
    grep -q "^i686 says hello" "$log.text" || { echo "i686-test: init: the shell did not answer what was typed - see $log"; failed=1; return; }
    check_bad "$log.text" init || { failed=1; return; }
    echo "i686-test: init passed"
}

# Types `$1` at the prompt, then waits up to $3 seconds for a line
# matching the regular expression $2 in the log.
type_and_wait() {
    printf '%s\r' "$1" >&3 2>/dev/null || true
    waited=0
    until grep -aq "$2" "$log" 2>/dev/null || [ $waited -ge "$3" ]; do
        sleep 1
        waited=$((waited + 1))
    done
}

disk_boot() {
    log=$OUT/disk.log
    rm -f "$log" "$log.text"
    keys=$OUT/disk.keys
    copy=$OUT/disk-boot.img
    cp "$DISK" "$copy"
    rm -f "$keys"
    mkfifo "$keys"
    trap '' PIPE
    qemu-system-i386 -m 1G -smp 2 -display none -serial stdio -no-reboot -kernel "$KERNEL" \
        -drive file="$copy",if=none,format=raw,id=d0 -device virtio-blk-pci,drive=d0 \
        -netdev user,id=n0 -device virtio-net-pci,netdev=n0 < "$keys" > "$log" 2>&1 &
    qemu=$!
    exec 3> "$keys"
    waited=0
    until grep -aq "taaj:/> \|KERNEL PANIC" "$log" 2>/dev/null || [ $waited -ge 300 ]; do
        sleep 1
        waited=$((waited + 1))
    done
    # The address before the commands: net's line comes a little after
    # the prompt - on its line, then ("taaj:/> [net] ..."): looked for
    # anywhere, or this waited its 30 s each time (test-robust-1).
    waited=0
    until grep -aq "\[net\] this machine is " "$log" 2>/dev/null || [ $waited -ge 30 ]; do
        sleep 1
        waited=$((waited + 1))
    done
    sleep 2
    type_and_wait 'ls' '^ *[0-9][0-9]*  welcome' 30
    type_and_wait 'cat welcome' '^Hello from the host' 30
    type_and_wait 'primes 50' '"primes" exited with code' 60
    # The power service switches the machine off: QEMU ends by itself.
    printf 'poweroff\r' >&3 2>/dev/null || true
    waited=0
    while kill -0 $qemu 2>/dev/null && [ $waited -lt 60 ]; do
        sleep 1
        waited=$((waited + 1))
    done
    off=yes
    if kill -0 $qemu 2>/dev/null; then
        off=no
        kill $qemu 2>/dev/null || true
    fi
    exec 3>&-
    trap - PIPE
    wait $qemu 2>/dev/null || true
    rm -f "$keys" "$copy"
    tr -d '\r' < "$log" > "$log.text"
    for want in "[pci] 00:03.0 1af4:1001 class 01.00.00" \
        "functions handed to init, each with a handle" \
        "[acpi] power: PM1a control 0x604" \
        "[blk] virtio disk at 00:03.0" \
        "[fs] ready: TaajFS on the disk" \
        "[nic] virtio network card at 00:04.0" \
        "[net] this machine is 10.0.2.15/24" \
        "[power] ACPI: off is sleep type 0/0 (\\_S5)" \
        "Hello from the host" \
        "primes below 50: 2 3 5 7 11 13 17 19 23 29 31 37 41 43 47" \
        '"primes" exited with code 0' \
        "[power] switching off: sleep type 0/0 into PM1 control (ACPI S5)"; do
        grep -qF "$want" "$log.text" || { echo "i686-test: disk: missing: $want - see $log"; failed=1; return; }
    done
    grep -q '^ *[0-9][0-9]*  welcome$' "$log.text" || { echo "i686-test: disk: ls did not list welcome - see $log"; failed=1; return; }
    if [ $off = no ]; then
        echo "i686-test: disk: poweroff did not switch the machine off - see $log"
        failed=1
        return
    fi
    check_bad "$log.text" disk || { failed=1; return; }
    echo "i686-test: disk passed (ls, cat, primes from the disk; DHCP; poweroff)"
}

# jit_boot (ports-32-jit-1): the disk boot's machine on a CPU with NX
# (`-cpu qemu32,+nx`; qemu32 itself has none): the kernel's own jit
# check now finds a program's page writable and runnable refused by the
# tables; then, typed at the shell, jitcheck (code made at run time with
# the jit handle - jit-test.sh's checks), jitdeny (refused without it)
# and `with programs ipcbench ways` (K251's register messages through
# the argument block, the same answers as through memory), and
# `poweroff`.
jit_boot() {
    log=$OUT/jit.log
    rm -f "$log" "$log.text"
    keys=$OUT/jit.keys
    copy=$OUT/jit-boot.img
    cp "$DISK" "$copy"
    if [ -z "$IPCBENCH" ] || ! "$TFSTOOL" put "$copy" bin/ipcbench "$IPCBENCH" > /dev/null; then
        echo "i686-test: jit: no ipcbench put on the disk (IPCBENCH: ${IPCBENCH:-not given})"
        failed=1
        rm -f "$copy"
        return
    fi
    rm -f "$keys"
    mkfifo "$keys"
    trap '' PIPE
    qemu-system-i386 -cpu qemu32,+nx -m 1G -smp 2 -display none -serial stdio -no-reboot -kernel "$KERNEL" \
        -drive file="$copy",if=none,format=raw,id=d0 -device virtio-blk-pci,drive=d0 < "$keys" > "$log" 2>&1 &
    qemu=$!
    exec 3> "$keys"
    waited=0
    until grep -aq "taaj:/> \|KERNEL PANIC" "$log" 2>/dev/null || [ $waited -ge 300 ]; do
        sleep 1
        waited=$((waited + 1))
    done
    sleep 2
    type_and_wait 'jitcheck' '^jitcheck: [0-9]* checks\|"jitcheck" exited' 90
    type_and_wait 'jitdeny' '^jitdeny: [0-9]* checks\|"jitdeny" exited' 90
    type_and_wait 'with programs ipcbench ways' '^ipcbench: a request with a handle\|^ipcbench: the two ways differ\|^ipcbench: could not' 240
    printf 'poweroff\r' >&3 2>/dev/null || true
    waited=0
    while kill -0 $qemu 2>/dev/null && [ $waited -lt 60 ]; do
        sleep 1
        waited=$((waited + 1))
    done
    kill $qemu 2>/dev/null || true
    exec 3>&-
    trap - PIPE
    wait $qemu 2>/dev/null || true
    rm -f "$keys" "$copy"
    tr -d '\r' < "$log" > "$log.text"
    for want in "NX on (EFER.NXE)" \
        "[selftest] jit: a program's page writable and runnable refused (X86Pae)" \
        "jitcheck: code written at run time ran: 42 and 7" \
        "jitcheck: code stays code: writable, read-only and none refused, a write faults" \
        "jitcheck: write-and-run, shared memory and files refused" \
        "jitdeny: without the jit handle every PROT_EXEC is refused, and nothing runs" \
        "ipcbench: register messages gave the same answers as messages in memory, 0 to 32 bytes" \
        "ipcbench: a request with a handle to a server waiting in its receive and to one not yet"; do
        grep -qF "$want" "$log.text" || { echo "i686-test: jit: missing: $want - see $log"; failed=1; return; }
    done
    grep -qE '^jitcheck: [0-9]+ checks, all passed$' "$log.text" || { echo "i686-test: jit: jitcheck did not pass - see $log"; failed=1; return; }
    grep -qE '^jitdeny: [0-9]+ checks, all passed$' "$log.text" || { echo "i686-test: jit: jitdeny did not pass - see $log"; failed=1; return; }
    if grep -aE '^jit(check|deny): .*WRONG|ipcbench: the two ways differ' "$log.text"; then
        echo "i686-test: jit: a check was wrong - see $log"
        failed=1
        return
    fi
    check_bad "$log.text" jit || { failed=1; return; }
    echo "i686-test: jit passed (W^X refused with NX; jitcheck, jitdeny; ipcbench's register messages)"
}

panic_boot() {
    log=$OUT/panic.log
    rm -f "$log" "$log.text"
    # A panic halts: QEMU is stopped once the backtrace is out.
    qemu-system-i386 -m 1G -smp 2 -display none -serial stdio -no-reboot \
        -append panic -kernel "$KERNEL" < /dev/null > "$log" 2>&1 &
    qemu=$!
    waited=0
    # The backtrace's line for kernel_main (not the early line that
    # says where kernel_main is).
    until grep -aq "^    #[0-9].*kernel_main+" "$log" 2>/dev/null || [ $waited -ge 180 ]; do
        sleep 1
        waited=$((waited + 1))
    done
    sleep 2
    kill $qemu 2>/dev/null || true
    wait $qemu 2>/dev/null || true
    tr -d '\r' < "$log" > "$log.text"
    if ! python3 - "$log.text" <<'CHECK'
import re, sys
text = open(sys.argv[1], errors="replace").read()
at = text.find("[kernel] i686: a panic on purpose")
if at < 0 or "[selftest] smp: threads ran on all 2 CPUs" not in text[:at]:
    print("  no panic on purpose after the checks of two CPUs"); sys.exit(1)
rest = text[at:]
if "*** KERNEL PANIC: " not in rest or "on purpose, as the command line asked" not in rest:
    print("  no panic line"); sys.exit(1)
frames = re.findall(r"^    #\d+\s+0x[0-9a-f]+  (\S+)\+0x", rest, re.M)
if not any(f.endswith("panic_on_purpose") for f in frames) or not any(f.endswith("kernel_main") for f in frames):
    print(f"  the backtrace does not name panic_on_purpose and kernel_main: {frames}"); sys.exit(1)
CHECK
    then
        echo "i686-test: panic: FAILED - see $log"
        failed=1
        return
    fi
    for bad in " in the kernel at " "double fault" "unexpected interrupt"; do
        grep -qF "$bad" "$log.text" && { echo "i686-test: panic: the kernel says \"$bad\" - see $log"; failed=1; return; }
    done
    echo "i686-test: panic passed (the backtrace names panic_on_purpose and kernel_main)"
}

# memory_boot SIZE WANT: `-m SIZE`, `noinit hmem` (or `hmem=N`, WANT).
memory_boot() {
    size=$1
    log=$OUT/memory-$size.log
    rm -f "$log" "$log.text"
    accel="-cpu qemu32"
    if [ "${I686_KVM:-yes}" = yes ] && [ -r /dev/kvm ] && [ -w /dev/kvm ]; then
        accel="-accel kvm -cpu host"
    fi
    # shellcheck disable=SC2086
    qemu-system-i386 $accel -m "$size" -smp 2 -display none -serial stdio -no-reboot \
        -append "noinit $2" -kernel "$KERNEL" < /dev/null > "$log" 2>&1 &
    qemu=$!
    # The machine switches itself off; a panic halts it, and is not
    # waited out.
    waited=0
    while kill -0 $qemu 2>/dev/null && [ $waited -lt 900 ]; do
        if grep -aq "KERNEL PANIC" "$log" 2>/dev/null; then
            sleep 2
            break
        fi
        sleep 1
        waited=$((waited + 1))
    done
    ended=yes
    if kill -0 $qemu 2>/dev/null; then
        ended=no
        kill $qemu 2>/dev/null || true
    fi
    wait $qemu 2>/dev/null || true
    tr -d '\r' < "$log" > "$log.text"
    check_bad "$log.text" "memory $size" || { failed=1; return; }
    if [ $ended = no ]; then
        echo "i686-test: memory $size: QEMU did not end by itself - see $log"
        failed=1
        return
    fi
    if ! python3 - "$log.text" "$size" <<'CHECK'
import re, sys
text = open(sys.argv[1], errors="replace").read()
size = {"3G": 3072, "8G": 8192}[sys.argv[2]]
m = re.search(r"\[boot\] (\d+) MiB usable", text)
if not m or int(m.group(1)) < size - 2:
    print(f"  not all {size} MiB counted: {m and m.group(0)}"); sys.exit(1)
m = re.search(r"\[memory\] (\d+) MiB above low memory \(1280 MiB\): high memory", text)
if not m or int(m.group(1)) < size - 1280 - 2:
    print(f"  high memory not all there: {m and m.group(0)}"); sys.exit(1)
if "left out" in text:
    print("  memory left out"); sys.exit(1)
m = re.search(r"top of memory: the highest free frame, at (0x[0-9a-f]+), written and read back, through temporary mappings", text)
top = {"3G": 0xBFFFF000, "8G": 0x23FFFF000}[sys.argv[2]]
if not m or int(m.group(1), 16) < top - (64 << 20):
    print(f"  the top of memory not reached through temporary mappings: {m and m.group(0)}"); sys.exit(1)
if "[selftest] high memory: 64 frames above the direct map" not in text:
    print("  no high memory self-test"); sys.exit(1)
if not re.search(r"\[selftest\] low memory: \d+ frames of it taken by the kernel, .* MiB of high memory free: the pressure signal turned on; given back, off", text):
    print("  low memory filled, and no pressure (k175-9)"); sys.exit(1)
m = re.search(r"\[selftest\] high memory: (\d+) hmemcheck processes of 640 MiB at once, .*all exited 0; (\d+) MiB in use at the most", text)
if not m or int(m.group(2)) <= 1280:
    print(f"  programs did not fill more than the direct map: {m and m.group(0)}"); sys.exit(1)
if "[kernel] switching the machine off" not in text:
    print("  not switched off"); sys.exit(1)
CHECK
    then
        echo "i686-test: memory $size: FAILED - see $log"
        failed=1
        return
    fi
    echo "i686-test: memory $size passed ($accel): $(grep -o 'high memory: [0-9]* hmemcheck.*at the most' "$log.text")"
}

checks_boot
init_boot
panic_boot
if [ -n "$DISK" ]; then
    disk_boot
    jit_boot
fi
memory_boot 3G hmem
memory_boot 8G hmem=7

if [ $failed -ne 0 ]; then
    exit 1
fi
echo "i686-test: every boot passed"
