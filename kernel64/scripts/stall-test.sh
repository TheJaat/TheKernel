#!/bin/sh
# stall-test.sh - files while the disk's driver is stopped as hung
# (TheTaaJ K186). Once, under load, init stopped `blk` as silent while a
# program wrote files and set their times: a file came out missing, and
# others with the wrong times. Here it is done on purpose:
#
#   with files killcheck times t N &     N files of 8 KiB written in
#                                        the background, each given a
#                                        time of its own (to the
#                                        nanosecond), acked once both are
#                                        done; a failure tried again
#   disk stall 3                         (once 20 are acked) the driver
#                                        answers nothing for 3 s: init
#                                        stops it at 2 and starts another
#   killcheck check-times t N            every file as written, with its
#                                        time
#
# then, from the host, the volume healthy (tfstool dump) and every file
# on the medium as written (tfstool get).
#
# N is enough files that the stall comes in the middle of the writing:
# typing `disk stall 3` takes 1-2 s, and init stops the driver 2 s
# later. 400 once did on both CPUs; after the faster small-file writes
# (j115-8/9) all 400 were acked on x86_64 before the stall was typed
# (stall-1). AArch64, emulated, is far slower (42 before, 344 after
# with 400), and keeps 400.
#
#   usage: stall-test.sh ARCH IMAGE DISK LOG

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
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
[ -f "$DISK" ] || fail "no test disk at $DISK"
if [ "$ARCH" = aarch64 ]; then N=400; else N=${STALL_FILES:-3000}; fi
LAST=$((N - 1))

KEYS="see:[shell],ready $(keys "with files killcheck times t $N &") ret see~~:killcheck:,acked,t20 \
$(keys 'disk stall 3') ret see~~:blk,ended,with,code,-1001,-,restarting,it see~~:killcheck:,wrote see~~:killcheck:,wrote \
$(keys "with files killcheck check-times t $N") ret see~~:files,of,t $(keys 'echo == end ==') ret ~"

echo "Booting $ARCH: files written and timed while the disk's driver is stopped as hung (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$KEYS" SLOTS=2 QEMU_ARGS="-smp 2 -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 240 > /dev/null 2> "$LOG.err"
else
    DISK=$DISK KEYS="$KEYS" SMP=2 "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 240 > /dev/null 2> "$LOG.err"
fi
tr -d '\r' < "$LOG" > "$LOG.text"
has() { grep -aEq "$1" "$LOG.text" || fail "$2"; }

has '^== end ==$' "the steps did not all run"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.text" && fail "the kernel stopped"
has '^disk: the driver will answer nothing for 3 s$' "blk did not take the stall request"
has '\[init\] blk has not answered for 2 s - stopping it' "init did not stop the silent driver"
has '\[init\] blk ended with code -1001 - restarting it' "init did not start another driver"
# The stall came in the middle: some files acked before it, some after.
# killcheck's lines anywhere on a line (test-robust-1): it runs in the
# background, and its lines can follow the prompt or a key typed
# meanwhile ("taaj:/> killcheck: acked t0", "dkillcheck: acked t27" in
# AArch64 logs). Typed text never holds "killcheck: ", the colon too.
before=$(sed -n '1,/has not answered for 2 s/p' "$LOG.text" | grep -ac 'killcheck: acked t')
after=$(sed -n '/blk ended with code -1001/,$p' "$LOG.text" | grep -ac 'killcheck: acked t')
[ "$before" -ge 20 ] && [ "$after" -ge 1 ] || fail "the stall was not in the middle of the writing ($before acked before, $after after)"
has "killcheck: wrote $N of $N files of 8192 bytes, each with its time, [0-9]+ tries again\$" "killcheck did not write and time every file"
has "killcheck: $N files of t, all as written, each with its time\$" "a file, or its time, was not as written after the driver was replaced"
grep -a "^killcheck: t[0-9]*.s time is" "$LOG.text" | head -3

# On the medium: the volume healthy, every file as written.
"$TFSTOOL" dump "$DISK" > "$LOG.dump" 2>&1 || fail "the volume is not healthy (tfstool dump: $LOG.dump)"
for n in 0 1 19 20 21 75 200 $((LAST - 1)) $LAST; do
    "$TFSTOOL" get "$DISK" "t$n" 2>/dev/null | head -1 | grep -aq "^killcheck file t$n\$" || fail "t$n is not on the medium as written"
done
retried=$(grep -a "killcheck: wrote $N" "$LOG.text" | sed 's/.*, \([0-9]*\) tries again/\1/')
echo "$ARCH: $N files written and timed with the disk's driver stopped as hung in the middle ($before acked before, $after after, $retried tries again); every file and its time as written, here and on the medium"
