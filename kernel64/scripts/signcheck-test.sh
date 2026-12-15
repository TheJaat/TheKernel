#!/bin/sh
# signcheck-test.sh - signed programs (TheTaaJ K106): a test disk carries
# /bin/signed, every program the build put in /bin with its size and
# SHA-256, signed by the build's key, which it trusts in /packages/trusted.
#
#   on the host   the list on the disk opens with the build's public key
#                 and names /bin/ls with ls's hash
#   on TheTaaJ    signcheck ls cat edit: each signed, read into a memory
#                 object as the shell reads a program; one byte changed,
#                 another name, a path outside /bin, an image still mapped
#                 writable - each not signed
#
#   usage: signcheck-test.sh ARCH IMAGE DISK LOG SIGNING_PUB LS
#   (ARCH x86_64 or aarch64; LS the host's copy of the machine's ls)

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
PUB=$5
LS=$6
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

# On the host: the list as the disk holds it.
"$TFSTOOL" get "$DISK" bin/signed > "$LOG.signed" 2>/dev/null || fail "no /bin/signed on the disk"
"$TFSTOOL" get "$DISK" packages/trusted/build.pub > "$LOG.pub" 2>/dev/null || fail "no /packages/trusted/build.pub on the disk"
cmp -s "$LOG.pub" "$PUB" || fail "the disk trusts another key than the build's"
head -1 "$LOG.signed" | grep -aqx 'TheTaaJ programs 1' || fail "/bin/signed does not start \"TheTaaJ programs 1\""
want="program ls $(stat -c %s "$LS") $(sha256sum "$LS" | cut -d' ' -f1)"
grep -aqx "$want" "$LOG.signed" || fail "/bin/signed does not list ls as \"$want\""
listed=$(grep -ac '^program ' "$LOG.signed")
[ "$listed" -ge 20 ] || fail "/bin/signed lists only $listed programs"

STEPS="see:[shell],ready $(keys 'signcheck ls cat edit') ret see~~:[signcheck],passed $(keys 'echo == end ==') ret ~"
if [ "$ARCH" = aarch64 ]; then
    KEYS="$STEPS" QEMU_ARGS="-smp 2 -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 240 > /dev/null 2> "$LOG.err"
else
    DISK=$DISK KEYS="$STEPS" SMP=2 "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 240 > /dev/null 2> "$LOG.err"
fi
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG" && fail "the machine faulted"
has() { # has PATTERN WHAT
    grep -aEq "$1" "$LOG" || fail "$2"
}
has '^== end ==' "the steps did not all run"
failed=$(grep -a '\[signcheck\] FAILED' "$LOG" | head -1)
[ -z "$failed" ] || fail "signcheck: $failed"
has "\[signcheck\] /bin/signed opened: $listed programs listed" "the machine did not open the list the host read"
for name in ls cat edit; do
    has "\[signcheck\] /bin/$name: signed, [0-9]+ bytes" "/bin/$name was not signed on the machine"
done
has '\[signcheck\] /bin/ls with one byte changed: not signed \(Unsigned\("changed since it was signed"\)\)' "a changed image was not refused"
has '\[signcheck\] the same image as /tmp/ls: not signed' "an image outside /bin was not refused"
has '\[signcheck\] [0-9]+ checks, all passed' "signcheck did not pass"
echo "signcheck ($ARCH): $listed programs in the signed list; signed, changed, unlisted, outside /bin and unsealed images told apart"
