#!/bin/sh
# wake-test.sh - wakestress.c on TheTaaJ (wake-lost-1): a parent waiting
# in poll() on a child's output pipe and its own SIGCHLD pipe, child
# after child, as ctest does - TheJat-WSL's mailbox posts 37 and 38,
# where about 1 child in 247 was never noticed and the parent waited for
# ever. Two CPUs, as the cmake tests run.
#
# Then a process that waits for child after child, its own parent asking
# after it without pause (`wakestress watched`): an end's signals and a
# waiter once waited for each other for ever (longnames64-test's hang,
# night-b19).
#
# And (cmake-hang-1) BUSY children, the parent at work in malloc and free
# as each runs and ends (`wakestress busy`): its SIGCHLD's handler then
# runs inside the allocator, and its write() must not wait for the
# heap's lock its own thread holds - cmake64-test's hang in stack-night-1
# and stack-night-2, every CPU idle, cmake in FUTEX_WAIT.
#
# And (signal-safe-1) a SIGCHLD handler that reaps with waitpid, writes,
# mallocs, reads a pipe new to it and sets a timer, while the parent does
# all of that too (`wakestress handlers`): every lock a handler may meet
# on its own thread - spawn's lists of children, the heap's, malloc's,
# the timers' - must be one no handler runs inside. Then the handler on
# a signal stack of 4 KiB, writing 1, 2000 and 20000 bytes to a pipe
# (`wakestress altstack`): a write must not run past its end. And a
# timer's signals while the program does nothing but malloc and free
# (`wakestress deferred`): one deferred inside malloc must be delivered as
# malloc's part ends. And standard input read in part, then handed to
# a child (`wakestress forward`): libc forwards the bytes it holds with
# a thread of the taaj crate's, which allocates.
#
#   usage: wake-test.sh ARCH IMAGE DISK LOG WAKESTRESS [CHILDREN [BUSY [HANDLED]]]
#
# CHILDREN (default 3000): how many. Passes if the program says it
# reaped them all.

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
PROGRAM=$5
CHILDREN=${6:-3000}
BUSY=${7:-1000}
HANDLED=${8:-500}
FORWARDED=20
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

rm -f "$DISK"
"$TFSTOOL" mkfs "$DISK" 2048 > /dev/null && truncate -s 8M "$DISK" || fail "cannot make the disk"
"$TFSTOOL" mkdir "$DISK" bin > /dev/null || fail "cannot make /bin on the disk"
"$TFSTOOL" put "$DISK" bin/wakestress "$PROGRAM" > /dev/null || fail "cannot put wakestress on the disk"
# In /bin and signed, as a real disk's programs are (K106,
# big-disks-hib-1): the shell checks each program it starts there
# against /bin/signed, rather than nothing on a disk with no key.
"$HERE/sign-disk.sh" "$DISK" || fail "cannot sign the disk"

# A step a quarter of a thousand children: each "see~~" waits up to
# ninety seconds for the next progress line.
steps="$(keys "with programs wakestress busy $BUSY") ret"
n=250
while [ "$n" -le "$BUSY" ]; do
    steps="$steps see~~:wakestress:,$n,busy,children"
    n=$((n + 250))
done
steps="$steps see~~:all,reaped $(keys "with programs wakestress handlers $HANDLED") ret"
n=250
while [ "$n" -le "$HANDLED" ]; do
    steps="$steps see~~:wakestress:,$n,handled,children"
    n=$((n + 250))
done
steps="$steps see~~:by,the,handler) $(keys "with programs wakestress altstack $HANDLED") ret"
n=250
while [ "$n" -le "$HANDLED" ]; do
    steps="$steps see~~:wakestress:,$n,altstack,children"
    n=$((n + 250))
done
steps="$steps see~~:bytes,written,by $(keys "with programs wakestress deferred $HANDLED") ret"
steps="$steps see~~:all,delivered $(keys "with programs wakestress forward $FORWARDED") ret"
steps="$steps see~~:all,read $(keys "with programs wakestress $CHILDREN") ret"
n=250
while [ "$n" -le "$CHILDREN" ]; do
    steps="$steps see~~:wakestress:,$n,children"
    n=$((n + 250))
done
WATCHED=1000
steps="$steps next~~:all,reaped $(keys "with programs wakestress watched $WATCHED") ret"
n=250
while [ "$n" -le "$WATCHED" ]; do
    steps="$steps see~~:wakestress:,$n,waited"
    n=$((n + 250))
done
steps="$steps $(keys 'echo == end ==') ret ~"

echo "Booting $ARCH to start $CHILDREN children, each waited for in poll() (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$steps" QEMU_ARGS="-smp 2 -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 120
else
    DISK="$DISK" SMP=2 KEYS="$steps" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 120
fi

tr -d '\r' < "$LOG" > "$LOG.text"
grep -a 'wakestress: failed' "$LOG.text" | head -3
grep -ac "the gap of mailbox 38" "$LOG.text" | sed "s/^/wake-test: SIGCHLDs that came before their child could be reaped: /"
grep -aq "^wakestress: $BUSY busy children, all reaped$" "$LOG.text" ||
    fail "wakestress busy did not reap all $BUSY children - last said: $(grep -a '^wakestress:' "$LOG.text" | tail -1)"
grep -aq "^wakestress: $HANDLED handled children, all reaped" "$LOG.text" ||
    fail "wakestress handlers did not reap all $HANDLED children - last said: $(grep -a '^wakestress:' "$LOG.text" | tail -1)"
grep -aq "^wakestress: $HANDLED altstack children, all reaped" "$LOG.text" ||
    fail "wakestress altstack did not reap all $HANDLED children - last said: $(grep -a '^wakestress:' "$LOG.text" | tail -1)"
grep -a "^wakestress: altstack: deepest" "$LOG.text" | head -1 | sed 's/^/wake-test: /'
grep -aq "^wakestress: $HANDLED deferred signals, all delivered$" "$LOG.text" ||
    fail "wakestress deferred did not see all $HANDLED signals - last said: $(grep -a '^wakestress:' "$LOG.text" | tail -1)"
grep -aq "^wakestress: $FORWARDED forwarded, all read$" "$LOG.text" ||
    fail "wakestress forward did not hand on all $FORWARDED streams - last said: $(grep -a '^wakestress:' "$LOG.text" | tail -1)"
grep -aq "^wakestress: $CHILDREN children, all reaped$" "$LOG.text" ||
    fail "wakestress did not reap all $CHILDREN children - last said: $(grep -a '^wakestress:' "$LOG.text" | tail -1)"
grep -aq '"wakestress" exited with code 0' "$LOG.text" || fail "wakestress did not exit with code 0"
grep -aq "^wakestress: $WATCHED waited for, watched$" "$LOG.text" ||
    fail "wakestress watched did not end - last said: $(grep -a '^wakestress:' "$LOG.text" | tail -1)"
echo "wake-test: $BUSY children ended while the parent worked in malloc, $HANDLED reaped by a handler that met every lock its thread holds, $HANDLED by one on a 4 KiB signal stack, $HANDLED signals deferred inside malloc delivered, $FORWARDED held streams forwarded, and $CHILDREN more, each noticed; $WATCHED waited for by a process asked after all the while"
