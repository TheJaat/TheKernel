#!/bin/sh
# smp4-repeat.sh - boots one AArch64 kernel image on four CPUs, N times,
# and counts how often a CPU ran none of the SMP self-test's spinners
# (K?-cpu2-idle): the self-test's "threads did not run on every CPU".
#
#   usage: smp4-repeat.sh IMAGE OUT_DIR [N]
#
# N is 20 if not given. Each boot's log is kept in OUT_DIR. The same
# environment as aarch64-boot.sh: MACHINE (",virtualization=on,
# gic-version=3" for the boot that once failed, aarch64-test's
# smp4-el2v3), CPU, MEMORY; QEMU_ARGS is added after "-smp 4".
#
# Run it for the kernel before a change and after, on the same night,
# with the same load: it says, per image,
#   smp4-repeat: N boots: P passed, F with a CPU that ran no spinner
#   (C CPUs in all), S slow (a spinner on every CPU only after 2 s),
#   O ended otherwise
# A kernel from before the self-test named the CPUs it saw counts its
# failures, with "?" for the CPUs.
#
# Boots wait for slots like every other (boot-slots.sh, through
# aarch64-boot.sh): four each, so they do not crowd each other out.

set -u

IMAGE=$1
OUT=$2
N=${3:-20}
HERE=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$OUT"

passed=0
failed=0
missing=0
unnamed=0
slow=0
other=0
i=1
while [ "$i" -le "$N" ]; do
    log="$OUT/smp4-$i.log"
    SLOTS=4 QEMU_ARGS="-smp 4 ${QEMU_ARGS:-}" "$HERE/aarch64-boot.sh" "$IMAGE" "$log" 60 > /dev/null 2>&1
    if grep -aq "\[selftest\] smp: threads ran on all 4 CPUs at once" "$log"; then
        passed=$((passed + 1))
    elif seen=$(grep -aoE "threads did not run on every CPU: seen 0x[0-9a-f]+" "$log"); then
        failed=$((failed + 1))
        # The CPUs of the four not in the mask.
        mask=$((${seen##* }))
        cpu=0
        while [ "$cpu" -lt 4 ]; do
            [ $(((mask >> cpu) & 1)) -eq 0 ] && missing=$((missing + 1))
            cpu=$((cpu + 1))
        done
        echo "smp4-repeat: boot $i: CPUs seen ${seen##* } ($log)"
    elif grep -aq "threads did not run on every CPU" "$log"; then
        failed=$((failed + 1))
        unnamed=1
        echo "smp4-repeat: boot $i: a CPU ran no spinner ($log)"
    else
        other=$((other + 1))
        echo "smp4-repeat: boot $i: ended otherwise ($log)"
    fi
    grep -aq "every CPU ran a spinner only after" "$log" && slow=$((slow + 1))
    i=$((i + 1))
done
[ "$unnamed" -eq 1 ] && missing="?"
echo "smp4-repeat: $N boots: $passed passed, $failed with a CPU that ran no spinner ($missing CPUs in all), $slow slow, $other ended otherwise"
