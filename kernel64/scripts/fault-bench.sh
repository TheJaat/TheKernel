#!/bin/bash
# fault-bench.sh - what a page's first touch costs (fault-cost-1): boots
# the PC with 1 GiB (or MEMORY) and 2 CPUs, runs `memuser touch` three times, and
# prints its lines - 4 KiB first touches, again after a discard, read
# then written, mapped, and 2 MiB big pages (K91), in ns a touch - and
# the kernel's own split of a fault, if it was built to say one.
# A measurement, not a test: nothing is checked but that it ran.
#
#   usage: fault-bench.sh IMAGE DISK LOG

set -u
IMAGE=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}
typed() { # typed COMMAND...: each, and Enter, and quiet after it
    for command in "$@"; do
        python3 -I "$HERE/key-names.py" "$command" || fail "no keys for: $command"
        echo "ret ~"
    done
}

[ -f "$DISK" ] || fail "no test disk at $DISK"
KEYS="$(typed 'memuser touch') ~~ $(typed 'memuser touch') ~~ $(typed 'memuser touch') ~~ $(typed 'echo == end ==')"
KEYS=$(echo "$KEYS" | tr '\n' ' ')

echo "Booting with ${MEMORY:-1G} and 2 CPUs, timing first touches (log: $LOG)..."
MEMORY=${MEMORY:-1G} SMP=2 DISK="$DISK" KEYS="$KEYS" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 240 > /dev/null 2>&1

text=$LOG.text
tr -d '\r' < "$LOG" > "$text"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$text" && fail "the kernel stopped"
grep -aEq '(^|> )== end ==$' "$text" || fail "the steps did not all run"
grep -aoE 'memuser: touch: .*|\[fault\] .*' "$text"
