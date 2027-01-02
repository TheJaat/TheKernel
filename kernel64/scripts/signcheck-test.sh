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
#   the shell     (k106-2) a second boot on a copy of the disk whose
#                 /bin/ls is cat's bytes, put on the host: the shell runs
#                 it with no names from its manifest, and says so; the
#                 signed cat still reads a file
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

# The shell (k106-2): /bin/ls replaced on the host by another program's
# bytes - not what the list says - gets no names: it cannot read the
# disk. cat, signed, still can.
CAT=$(dirname "$LS")/cat
[ -f "$CAT" ] || fail "no cat beside $LS"
SWAPPED="$DISK.swapped"
cp "$DISK" "$SWAPPED" || fail "cannot copy the disk"
"$TFSTOOL" put "$SWAPPED" bin/ls "$CAT" > /dev/null || fail "cannot put cat's bytes as /bin/ls"
STEPS="see:[shell],ready $(keys 'ls /welcome') ret ~ $(keys 'cat /welcome') ret ~ $(keys 'echo == end ==') ret ~"
if [ "$ARCH" = aarch64 ]; then
    KEYS="$STEPS" QEMU_ARGS="-smp 2 -drive file=$SWAPPED,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG.shell" 240 > /dev/null 2> "$LOG.shell.err"
else
    DISK=$SWAPPED KEYS="$STEPS" SMP=2 "$HERE/qemu-boot.sh" "$IMAGE" "$LOG.shell" 240 > /dev/null 2> "$LOG.shell.err"
fi
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.shell" && fail "the machine faulted (log: $LOG.shell)"
grep -aEq '^== end ==' "$LOG.shell" || fail "the shell's steps did not all run (log: $LOG.shell)"
# The shell's lines anywhere on a line (test-robust-1): they reach the
# serial line through the log, and on AArch64 can follow the prompt or
# land in the keys typed next, as "[shell] ran ..." does.
grep -aEq '\[shell\] ls is not signed \(.*\): started with no names from its manifest' "$LOG.shell" \
    || fail "the shell ran a /bin/ls that is not as signed with its manifest's names (log: $LOG.shell)"
grep -aEq '\[shell\] cat is not signed' "$LOG.shell" && fail "the shell took the signed cat for unsigned (log: $LOG.shell)"
LSRUN=$(sed -n '/line: "ls \/welcome"/,/line: "cat \/welcome"/p' "$LOG.shell")
echo "$LSRUN" | grep -aq '^Hello from the host' && fail "the unsigned /bin/ls read the disk (log: $LOG.shell)"
sed -n '/line: "cat \/welcome"/,$p' "$LOG.shell" | grep -aq 'Hello from the host' || fail "the signed cat could not read /welcome (log: $LOG.shell)"
# The shell's cache (MaK-WSL's review of k106-2): the same swapped disk
# with no key trusted at boot - ls runs unchecked, with its names - then
# the build's key trusted while the shell runs: the same ls has none,
# with no change to /bin/signed; the key taken away again: its names back.
"$TFSTOOL" put "$SWAPPED" later.pub "$PUB" > /dev/null || fail "cannot put later.pub"
"$TFSTOOL" rm "$SWAPPED" packages/trusted/build.pub > /dev/null || fail "cannot take build.pub off the disk"
STEPS="see:[shell],ready $(keys 'echo == unchecked ==') ret ~ $(keys 'ls /welcome') ret ~ \
$(keys 'cp /later.pub /packages/trusted/build.pub') ret ~ $(keys 'echo == trusted ==') ret ~ $(keys 'ls /welcome') ret ~ \
$(keys 'rm /packages/trusted/build.pub') ret ~ $(keys 'echo == untrusted ==') ret ~ $(keys 'ls /welcome') ret ~ $(keys 'echo == end ==') ret ~"
if [ "$ARCH" = aarch64 ]; then
    KEYS="$STEPS" QEMU_ARGS="-smp 2 -drive file=$SWAPPED,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG.later" 240 > /dev/null 2> "$LOG.later.err"
else
    DISK=$SWAPPED KEYS="$STEPS" SMP=2 "$HERE/qemu-boot.sh" "$IMAGE" "$LOG.later" 240 > /dev/null 2> "$LOG.later.err"
fi
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.later" && fail "the machine faulted (log: $LOG.later)"
grep -aEq '^== end ==' "$LOG.later" || fail "the steps with a key trusted later did not all run (log: $LOG.later)"
part() { # part FROM TO: the log between two markers' lines
    sed -n "/^== $1 ==/,/^== $2 ==/p" "$LOG.later"
}
part unchecked trusted | grep -aq '^Hello from the host' || fail "with no key trusted, ls did not run with its names (log: $LOG.later)"
part unchecked trusted | grep -aq 'is not signed' && fail "with no key trusted, ls was called unsigned (log: $LOG.later)"
part trusted untrusted | grep -aEq '\[shell\] ls is not signed \(.*\): started with no names' \
    || fail "a key trusted while the shell ran was not seen: the unsigned ls kept its names (log: $LOG.later)"
part trusted untrusted | grep -aq '^Hello from the host' && fail "the unsigned ls read the disk after a key was trusted (log: $LOG.later)"
part untrusted end | grep -aq '^Hello from the host' || fail "the key taken away again was not seen (log: $LOG.later)"
rm -f "$SWAPPED"
echo "signcheck ($ARCH): $listed programs in the signed list; signed, changed, unlisted, outside /bin and unsealed images told apart; the shell runs an unsigned /bin program with no names, and sees a key trusted or taken away while it runs"
