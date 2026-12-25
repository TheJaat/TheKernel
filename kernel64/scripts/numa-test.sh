#!/bin/sh
# numa-test.sh - boots the kernel on a machine of four NUMA nodes (K256)
# and checks what it read and did with them.
#
#   usage: numa-test.sh x86_64 ISO LOG ACCEL
#          numa-test.sh aarch64 IMAGE LOG
#
# The machine: four nodes in a ring, each with one CPU and a quarter of
# the memory (QEMU's -numa node, one memory backend each), and their
# distances (-numa dist; QEMU writes ACPI's SLIT on the PC, the device
# tree's distance map on AArch64):
#
#        0 --20-- 1          0: 10 20 30 20
#        |        |          1: 20 10 20 30
#       20       20          2: 30 20 10 20
#        |        |          3: 20 30 20 10
#        3 --20-- 2          (across: 30)
#
# The kernel must say the nodes and their memory, the distances, each
# node's order for frames (its own, then nearest first: ties in node
# order), the CPUs of each node, and its self-test: a thread on each CPU
# got a frame from its own node, and the last CPU's node's memory was
# written and read with that CPU offline. On the PC, under ACCEL (kvm
# or tcg), the whole boot is then checked as any (check-boot.sh).

set -u
ARCH=$1
IMAGE=$2
LOG=$3
ACCEL=${4:-tcg}
HERE=$(cd "$(dirname "$0")" && pwd)

fail() {
    echo "FAIL: $*"
    exit 1
}

need() {
    grep -a -q -E "$1" "$LOG" || fail "the log lacks: $1 (all of it in $LOG)"
}

# A quarter of the memory each: 2 GiB on the PC, 1 GiB on AArch64 (the
# emulated boot, slower; its memory starts at 1 GiB).
MIB=$([ "$ARCH" = aarch64 ] && echo 256 || echo 512)
NUMA=""
for node in 0 1 2 3; do
    NUMA="$NUMA -object memory-backend-ram,id=m$node,size=${MIB}M -numa node,nodeid=$node,cpus=$node,memdev=m$node"
done
for pair in 0,1,20 0,2,30 0,3,20 1,2,20 1,3,30 2,3,20; do
    set -- $(echo "$pair" | tr , ' ')
    NUMA="$NUMA -numa dist,src=$1,dst=$2,val=$3"
done

case "$ARCH" in
    x86_64)
        # One socket for each node, so that no CPU shares a package
        # with one of another node.
        SMP=4 TAAJ_ACCEL=$ACCEL MEMORY=2G QEMU_ARGS="-smp 4,sockets=4 $NUMA" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 60 \
            || fail "the boot did not finish"
        TABLE="SRAT"
        DISTANCES="SLIT"
        # The PC's node 0 is two ranges: below 640 KiB, and from 1 MiB.
        FIRST="51[12]"
        ;;
    aarch64)
        SLOTS=4 MEMORY=1G QEMU_ARGS="-smp 4,sockets=4 $NUMA" "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 60 \
            || fail "the boot did not finish"
        TABLE="device tree"
        DISTANCES="distance map"
        FIRST="256"
        ;;
    *)
        fail "ARCH is x86_64 or aarch64, not $ARCH"
        ;;
esac

! grep -a -q -E "panicked|KERNEL PANIC|CPU exception" "$LOG" || fail "the kernel stopped (all of it in $LOG)"
need "\[numa\] 4 nodes \($TABLE\): node 0 $FIRST MiB, node 1 $MIB MiB, node 2 $MIB MiB, node 3 $MIB MiB; [45] memory ranges kept apart in the frame allocator"
need "\[numa\] distances \($DISTANCES, 4x4\): 0: 10 20 30 20; 1: 20 10 20 30; 2: 30 20 10 20; 3: 20 30 20 10"
need "\[numa\] frames for a CPU of node n come from, in order: 0: 0 1 3 2; 1: 1 0 2 3; 2: 2 1 3 0; 3: 3 0 2 1"
need "\[numa\] CPUs by node: node 0: CPU 0; node 1: CPU 1; node 2: CPU 2; node 3: CPU 3"
need "\[smp\] NUMA: (SLIT|distance map) of 4x4 distances used; a woken thread tries the nearest other nodes first"
need "\[selftest\] NUMA \(K256\): each CPU took its frame from its own node \(CPU 0 node 0, CPU 1 node 1, CPU 2 node 2, CPU 3 node 3\); node 3's memory written and read with CPU 3 offline"
need "\[selftest\] CPU 3 taken offline and back \(K256\)"
if [ "$ARCH" = x86_64 ]; then
    SMP=4 "$HERE/check-boot.sh" "$LOG" BIOS > "$LOG.out" || { tail -5 "$LOG.out"; fail "the boot's checks (all of it in $LOG.out)"; }
fi
echo "numa-test ($ARCH, $ACCEL): four nodes read, frames from each CPU's own node"
