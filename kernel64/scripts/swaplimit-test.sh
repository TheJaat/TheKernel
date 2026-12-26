#!/bin/sh
# swaplimit-test.sh - swap's budget per program (K290) and swap on a full
# disk (K288), TheTaaJ's swap-limits-1: a machine with little memory
# (192 MiB) and a 512 MiB disk, so each program may keep 256 MiB of
# /var/swap (half the file), on which
#
#   swapcheck two 140 var/go &
#                         one program asks for 140 MiB twice, in two
#                         sessions of its own: the second is refused -
#                         past its budget, though each session alone is
#                         within the old limit per session - and it holds
#                         the first until var/go is written, then checks it
#   swapcheck 64          meanwhile another program swaps: its budget is
#                         its own, every page right (not at once with the
#                         first's check: the two together thrashed, and
#                         under emulation took more than the boot's time)
#   swapcheck fill var/fill
#                         the disk filled until it takes nothing more
#   swapcheck 160         swapping onto the full disk: swapd's writes are
#                         refused for good, the pages given back to the
#                         program's memory, no new swap taken; swapcheck
#                         either finishes with every page right or is
#                         ended for want of memory - and nothing hangs:
#                         the shell answers
#   rm var/fill; swapcheck 64
#                         swap taken again once there is room, every
#                         page right
#
#   usage: swaplimit-test.sh ARCH IMAGE DISK LOG
#
# ARCH is x86_64 (IMAGE the ISO) or aarch64 (IMAGE the kernel). DISK is
# a test disk of 512 MiB (SWAP_TEST_DISK_BLOCKS).

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
HERE=$(cd "$(dirname "$0")" && pwd)

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

[ -f "$DISK" ] || fail "no test disk at $DISK"
# swapcheck says nothing until it is done, which takes minutes under
# emulation: each foreground line waited for with "~~" (ninety seconds),
# several times; the background one with the shell's `wait`.
LONG="~~ ~~ ~~ ~~ ~~ ~~"
# The budget: two sessions of one program, and another program meanwhile.
KEYS="$(keys 'swapcheck two 140 var/go &') ret next~~:a,second,session"
KEYS="$KEYS $(keys 'swapcheck 64') ret $LONG"
# Then the first's check.
KEYS="$KEYS $(keys 'write var/go now') ret ~ $(keys 'wait') ret $LONG $(keys 'echo == budget done ==') ret ~"
# The full disk.
KEYS="$KEYS $(keys 'swapcheck fill var/fill') ret $LONG"
# 160 MiB, not less: on a machine of 192 MiB with the file service's
# cache given back, 120 MiB fitted in memory under emulation and nothing
# went to the disk (aarch64-swaplimit-test's second boot).
KEYS="$KEYS $(keys 'swapcheck 160') ret $LONG"
KEYS="$KEYS $(keys 'echo == still answering ==') ret ~"
# Room again: the file deleted, swap taken again within a second or two.
KEYS="$KEYS $(keys 'rm var/fill') ret ~~ next~~:new,swap,taken,again"
KEYS="$KEYS $(keys 'swapcheck 64') ret $LONG"
KEYS="$KEYS $(keys 'echo == end ==') ret ~"

echo "Booting $ARCH with 192 MiB of memory: swap's budget per program, then a full disk (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    MEMORY=192M KEYS="$KEYS" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 1800 > /dev/null 2>&1
else
    MEMORY=192M DISK="$DISK" KEYS="$KEYS" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 1200 > /dev/null 2>&1
fi
tr -d '\r' < "$LOG" > "$LOG.text"
has() { # has PATTERN WHY
    grep -aEq "$1" "$LOG.text" || fail "$2"
}

has '^== end ==$' "the steps did not all run"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.text" && fail "the kernel stopped"
has '\[swapd\] each program may keep 256 MiB of it \(50% of the file, 512 MiB at most\), in all its sessions' \
    "swapd did not say each program's budget, or it is not half of a 512 MiB disk"

# The budget (K290).
grep -aq "a second session's 140 MiB was given: no budget per program" "$LOG.text" \
    && fail "one program was given 280 MiB of swap in two sessions: no budget per program (K290)"
has "swapcheck: a second session's 140 MiB was refused \(OutOfMemory\): past this program's budget" \
    "the program's second session was not refused (OutOfMemory, swapd's FULL)"
has '\[swapd\] a program asked for more swap than its budget \(256 MiB, in all its sessions\)' \
    "swapd did not say a program was past its budget"
has '(^|> )swapcheck: 64 MiB of swap memory: 16384 pages written and read back in [0-9]+ ticks; every page as written$' \
    "another program could not swap while the first held its budget"
has '(^|> )swapcheck: 140 MiB of swap memory: 35840 pages written and read back in [0-9]+ ticks; every page as written$' \
    "the program at its budget did not have its 140 MiB read back as written"
sed -n '1,/^== budget done ==$/p' "$LOG.text" | grep -aq '"swapcheck" killed: out of memory' \
    && fail "a swapcheck was ended for want of memory while the disk had room"

# The full disk (K288).
has '^swapcheck: /var/fill filled with [0-9]+ MiB: the disk took no more' "the disk was not filled"
has "\[swapd\] the disk will not take pages \(" "swapd's writes to the full disk were not refused for good - or not said"
has '\[swapd\] [0-9]+ pages given back to their programs' "no page was given back to its program's memory on the full disk"
has '^== still answering ==$' "the shell did not answer after swapping onto the full disk: something hangs"
# swapcheck 160 on the full disk: every page right, or ended for want
# of memory - never a page wrong, never a hang.
full=$(sed -n '/filled with/,/^== still answering ==$/p' "$LOG.text")
echo "$full" | grep -aq 'pages WRONG' && fail "a page was read back wrong on the full disk"
echo "$full" | grep -aEq '(^|> )swapcheck: 160 MiB of swap memory: 40960 pages written and read back in [0-9]+ ticks; every page as written$|"swapcheck" killed: out of memory' \
    || fail "swapcheck 160 on the full disk neither finished nor was ended for want of memory"
grep -aq '\[swapd\] .*pages not kept\|could not be read back: zeros\|is not as it was' "$LOG.text" && fail "swapd lost a page, or gave one changed"

# Room again.
has '\[swapd\] (the disk has room again|the file service takes pages again: every page kept), new swap taken again|\[swapd\] the disk has room again: new swap taken again' \
    "swap was not taken again once the file was deleted"
after=$(sed -n '/rm var\/fill/,$p' "$LOG.text")
echo "$after" | grep -aEq '(^|> )swapcheck: 64 MiB of swap memory: 16384 pages written and read back in [0-9]+ ticks; every page as written$' \
    || fail "swap did not work again after the file was deleted"

grep -a '^swapcheck: \|\[swapd\] ' "$LOG.text" | grep -v 'heaps. sessions' | head -20
echo "$ARCH: one program refused past its budget in a second session while another swapped; a full disk's pages given back, nothing hung, swap taken again after a delete"
