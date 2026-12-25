#!/bin/sh
# s390x-test.sh - boots the s390x kernel (K172, k172-2) in QEMU's
# s390-ccw-virtio machine, and checks what it says.
#
#   usage: s390x-test.sh ELF OUT [DISK]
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
# Then the channel subsystem (k172-3): every subchannel with a device
# is enabled and asked what it is (Sense ID); a virtio disk is driven by
# blk, in user mode, over virtio-ccw - channel commands through its
# device handle, its I/O interruptions as its line - and checked by
# blkcheck, twice.
#
# The boots:
#   plain     the machine as QEMU makes it (one CPU, TCG's "max" model:
#             no 1 MiB pages, execute protection on; its default network
#             card on subchannel 0, no disk)
#   smp2      two CPUs: the second started by sigp with a prefix area of
#             its own (k172-4), counting together with the first, both
#             running threads (selftest smp) and poking each other; the
#             second taken offline - stopped by sigp stop - and started
#             again (K256), and an I/O interruption taken by it with the
#             boot CPU's masked: they are every CPU's (k172-5); and the
#             SCLP's service signal (the console's input) likewise taken
#             by CPU 1 with CPU 0's masked (k172-6)
#             The vector facility (k172-6): "max" has it, and the
#             kernel turns it on and keeps v0-v31 at every switch - the
#             FP self-test checks 32 vector registers in two threads.
#   novx      "max" without the vector facility (vx=off): f0-f15 and
#             the FPC kept instead, the self-test checking 16
#   disk      a virtio-blk-ccw disk (disk-pattern.py's image): blk and
#             blkcheck on it, and the image read back from outside
#   init      the checks, then keeper and init with the serial driver on
#             the SCLP's console (its input kept by the kernel, read
#             through the console's device handle) and the shell; a
#             command typed at the prompt through QEMU's console, and
#             its answer. With DISK (the test disk, `make s390x-disk`:
#             every program and the C programs built for s390x, k172-4)
#             on a virtio-blk-ccw disk: init's blk drives it, fs mounts
#             it, and the shell runs programs from /bin - ls, cat (the
#             disk's `welcome`, "Hello from the host") and chello, a C
#             program on s390x's libc. QEMU's default network card
#             (virtio-net-ccw, user networking) is driven by nic over
#             virtio-ccw (k172-4): the network service takes DHCP's
#             address, and `ping 10.0.2.2 3` is answered by QEMU's
#             gateway. On two CPUs (k172-5), and then clib, the C
#             library's big check, run from /bin: all its checks pass
#             (about 4 minutes under TCG), its vector checks among them
#             (k172-6: v0-v31 each thread's own, on one CPU and on two,
#             and kept across a signal handler). The other boots say
#             `loadparm=NOINIT`, read from the SCLP (no command line
#             reaches an ELF loaded at 1 MiB): they end after the
#             checks.
set -eu

ELF=$1
OUT=$2
HERE=$(cd "$(dirname "$0")" && pwd)
DISK=${3:-}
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
[selftest] fpu: new threads start with the reset FP state; two threads on one CPU kept their
[selftest] user: hello exited 42, spin, heapcheck and regscheck exited 0, peek, cli and memro were killed
[selftest] jit: a program'"'"'s page writable and runnable refused (S390x); jitrun with the jit handle ran code written at run time, from read-write and from read-only, and it stayed code; without it every READ_EXECUTE refused; a serialisation only (z/Architecture'"'"'s fetches follow stores); nothing leaked
[selftest] ipc: echo service and client
[selftest] files: fs and fscheck, twice - every check passed
[selftest] kill: spinning, yielding, sleeping, waiting and not yet started
[css] subchannel 0x0000: device 0.0.0000, virtio kind 1
subchannel(s) with a device, each enabled in interruption subclass 3
[selftest] disk: 
[kernel] s390x: the checks done; no init (the load parameter says NOINIT)
[kernel] switching the machine off'

failed=0
boot() {
    name=$1
    shift
    log=$OUT/$name.log
    rm -f "$log" "$log.text"
    # The kernel switches the machine off itself; the timeout is for a
    # kernel that does not get that far.
    if ! timeout -k 10 120 "$QEMU" -M s390-ccw-virtio,loadparm=NOINIT -cpu "${CPU:-max}" -m 512M -nographic -monitor none -no-reboot "$@" -kernel "$ELF" < /dev/null > "$log" 2>&1; then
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
    # The vectors (k172-6): on where the CPU has them, kept by every
    # switch; f0-f15 alone where it has not.
    if [ "$name" = novx ]; then
        vectors="vectors no|kept their 16 vector registers"
    else
        vectors="vectors yes, v0-v31 on and kept at every switch|[cpu] a switch's save and load: f0-f15|kept their 32 vector registers"
    fi
    old_ifs=$IFS
    IFS='|'
    set -f
    for want in $vectors; do
        grep -qF "$want" "$log.text" || { IFS=$old_ifs; set +f; echo "s390x-test: $name: missing: $want"; failed=1; return; }
    done
    set +f
    IFS=$old_ifs
    case $name in
    smp2)
        for want in "[smp] CPU 1 awake: CPU address 1" \
            "[smp] 2 CPUs awake: CPU 1 (address 1, lowcore at" \
            "[smp] counting together: 2 CPUs reached 200000 of 200000 with a lock" \
            "[smp] 2 CPUs run threads" \
            "[selftest] smp: threads ran on all 2 CPUs at once" \
            "[selftest] CPU 1 taken offline and back (K256): stopped (sigp stop to itself) and started again by sigp restart" \
            "[css] 1 subchannel(s) with a device, each enabled in interruption subclass 3, let in on 2 of 2 CPU(s)"; do
            grep -qF "$want" "$log.text" || { echo "s390x-test: $name: missing: $want"; failed=1; return; }
        done
        # The masked CPU is the one the boot thread is on: CPU 0 most
        # often, CPU 1 if the scheduler moved it there (k172-6: seen
        # once). Either way the other CPU must take the interruption.
        for want in "\[selftest\] I/O interruptions on every CPU: with CPU (0's masked, subchannel 0x10000's was taken by CPU 1|1's masked, subchannel 0x10000's was taken by CPU 0)$" \
            "\[selftest\] service signals on every CPU: with CPU (0's masked, the SCLP's answer was taken by CPU 1|1's masked, the SCLP's answer was taken by CPU 0)$"; do
            grep -qE "$want" "$log.text" || { echo "s390x-test: $name: missing: $want"; failed=1; return; }
        done ;;
    esac
    # The disk check: only the disk boot has a disk.
    if [ "$name" = disk ]; then
        for want in "[css] subchannel 0x0001: device 0.0.0001, virtio kind 2" \
            "[blk] virtio disk on subchannel 0x10001 (device 0.0.0001), revision 1: 6143 sectors" \
            "[blkcheck] 390 checks, all passed: 6143 sectors, 257 written at 1400 and the last one" \
            "[selftest] disk: blk and blkcheck, twice on one device - every check passed;"; do
            grep -qF "$want" "$log.text" || { echo "s390x-test: $name: missing: $want"; failed=1; return; }
        done
        if ! "$HERE/disk-pattern.py" check "$OUT/disk.img" 6143 written > /dev/null 2>&1; then
            echo "s390x-test: $name: the disk image is not what the test should have left"
            failed=1
            return
        fi
    elif ! grep -qF "[selftest] disk: no block device a driver exists for - not run" "$log.text" || grep -q "^\[blk\]" "$log.text"; then
        echo "s390x-test: $name: a disk check where there is no disk"
        failed=1
        return
    fi
    echo "s390x-test: $name passed"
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
    set --
    if [ -n "$DISK" ]; then
        cp "$DISK" "$OUT/init.img"
        set -- -drive file="$OUT/init.img",if=none,format=raw,id=d0 -device virtio-blk-ccw,drive=d0
    fi
    "$QEMU" -M s390-ccw-virtio -cpu max -smp 2 -m 512M -nographic -monitor none -no-reboot "$@" -kernel "$ELF" < "$keys" > "$log" 2>&1 &
    qemu=$!
    exec 3> "$keys"
    waited=0
    # A panic ends the wait: the prompt will not come.
    until grep -aq "\[shell\] ready\|KERNEL PANIC" "$log" 2>/dev/null || [ $waited -ge 300 ]; do
        sleep 1
        waited=$((waited + 1))
    done
    sleep 2
    printf 'echo s390x says hello\r' >&3 2>/dev/null || true
    waited=0
    until grep -aq "^s390x says hello" "$log" 2>/dev/null || [ $waited -ge 30 ]; do
        sleep 1
        waited=$((waited + 1))
    done
    if [ -n "$DISK" ]; then
        # Each typed once the one before has answered: /bin's ls, cat and
        # a C program, chello (k172-4).
        for typed in "ls|^ *[0-9][0-9]*  welcome" "cat welcome|^Hello from the host" "chello s390x|^argv\[1\] s390x" "ping 10.0.2.2 3|bytes from 10.0.2.2: seq=3"; do
            printf '%s\r' "${typed%%|*}" >&3 2>/dev/null || true
            waited=0
            until grep -aq "${typed#*|}" "$log" 2>/dev/null || [ $waited -ge 60 ]; do
                sleep 1
                waited=$((waited + 1))
            done
        done
        # clib, the C library's big check, on both CPUs (k172-5): minutes
        # under TCG (4 here; 40 allowed); its last line says how it went.
        printf 'with programs clib\r' >&3 2>/dev/null || true
        waited=0
        until grep -aq "^library: [0-9]* \(checks, all passed\|of [0-9]* checks failed\)" "$log" 2>/dev/null || grep -aq "KERNEL PANIC" "$log" 2>/dev/null || [ $waited -ge 2400 ]; do
            sleep 1
            waited=$((waited + 1))
        done
    fi
    exec 3>&-
    trap - PIPE
    kill $qemu 2>/dev/null || true
    wait $qemu 2>/dev/null || true
    rm -f "$keys" "$OUT/init.img"
    tr -d '\r' < "$log" > "$log.text"
    for want in "[kernel] the SCLP's VT220 console: its input handed to init, for a driver" \
        "[sclp] the console's input: service signals let in on 2 of 2 CPU(s)" \
        "[serial] serial port ready: keys in, text out" \
        "[init] started: registry" \
        "[shell] ready" \
        "taaj:/> "; do
        grep -qF "$want" "$log.text" || { echo "s390x-test: init: missing: $want - see $log"; failed=1; return; }
    done
    grep -q "^s390x says hello" "$log.text" || { echo "s390x-test: init: the shell did not answer what was typed - see $log"; failed=1; return; }
    if [ -n "$DISK" ]; then
        for want in "[blk] virtio disk on subchannel 0x10001 (device 0.0.0001), revision 1" \
            "[fs] ready: TaajFS on the disk"; do
            grep -qF "$want" "$log.text" || { echo "s390x-test: init: missing: $want - see $log"; failed=1; return; }
        done
        grep -q "^ *[0-9][0-9]*  welcome$" "$log.text" || { echo "s390x-test: init: ls did not list the disk - see $log"; failed=1; return; }
        grep -q "^Hello from the host" "$log.text" || { echo "s390x-test: init: cat welcome did not print the file - see $log"; failed=1; return; }
        for want in "Hello from C" "argc 2" "argv[1] s390x"; do
            grep -qxF "$want" "$log.text" || { echo "s390x-test: init: chello: missing: $want - see $log"; failed=1; return; }
        done
        for want in "[nic] virtio network card on subchannel 0x10000 (device 0.0.0000), revision 1" \
            "[net] this machine is 10.0.2.15/24" \
            "56 bytes from 10.0.2.2: seq=1" "56 bytes from 10.0.2.2: seq=3"; do
            grep -qF "$want" "$log.text" || { echo "s390x-test: init: the network: missing: $want - see $log"; failed=1; return; }
        done
        grep -qF "[smp] 2 CPUs run threads" "$log.text" || { echo "s390x-test: init: not on two CPUs - see $log"; failed=1; return; }
        grep -q "^library: vectors: v0-v31 kept across [0-9]* switches on CPU 0" "$log.text" || {
            echo "s390x-test: init: clib: the vector registers were not kept - see $log"
            failed=1
            return
        }
        grep -q "^library: [0-9]* checks, all passed" "$log.text" || {
            echo "s390x-test: init: clib: $(grep -a "^library: [0-9]* of\|^clib: \|FAILED" "$log.text" | head -5 | tr '\n' ' ')- see $log"
            failed=1
            return
        }
    fi
    for bad in "KERNEL PANIC" "panicked" "kernel stack overflow" "unexpected external" "unexpected I/O" "Guest crashed"; do
        if grep -qF "$bad" "$log.text"; then
            echo "s390x-test: init: the boot says \"$bad\" - see $log"
            failed=1
            return
        fi
    done
    echo "s390x-test: init passed"
}

boot plain
boot smp2 -smp 2
CPU=max,vx=off boot novx
"$HERE/disk-pattern.py" make "$OUT/disk.img" 6143
boot disk -drive file="$OUT/disk.img",if=none,format=raw,id=d0 -device virtio-blk-ccw,drive=d0
rm -f "$OUT/disk.img"
init_boot

if [ $failed -ne 0 ]; then
    exit 1
fi
echo "s390x-test: all passed"
