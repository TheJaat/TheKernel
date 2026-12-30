#!/bin/sh
# heapswap-test.sh - a program's heap made of swap (K208): on a machine
# with little memory (192 MiB),
#
#   heapswap touch 32 [reserve]    a 32 MiB block, every page touched
#                                  once: the cost a page, reserved memory
#                                  against swap pieces, twice each, in
#                                  turn; and the pages counted against
#                                  heapswap itself
#   heapswap malloc N [reserve]    many blocks of many sizes made and
#                                  given back, both ways, twice each
#   heapswapc 32                  a C program's heap made of swap through
#                                  libc's malloc by default, with
#                                  TAAJ_HEAP=swap too, and with
#                                  TAAJ_HEAP=reserved not (it says which)
#   heapswap hostile               a message too big on a session,
#                                  LiveMemory refused (K289), pieces of a page and
#                                  too many, a STORE off a page's start,
#                                  1100 answers nobody waits for, a
#                                  request too big, sessions to their
#                                  limit: swapd keeps
#                                  serving, and is never started again
#   heapswap deaf                  a "swapd" that never answers: the
#                                  heap waits 10 s, then takes reserved
#                                  memory
#   heapswap survive 8 &           a block of heap written, then swapd
#                                  ended (`service kill swapd`): the
#                                  block still as written, and the heap
#                                  grows again from the swapd started
#                                  again, in a new session
#   with programs heapswap two     the same object shared with a second
#                                  process: each one's count exact
#                                  (K92, k92-two-1)
#   heapswap thrash                a 1 MiB block touched over and over
#                                  while memory is held at the swap level:
#                                  its pages kept (mem-fast-3)
#   heapswap pressure 160          160 MiB of heap - more than the machine
#                                  has free - written and read back: the
#                                  kernel sends heap pages to swapd, which
#                                  keeps them in /var/swap, and every one
#                                  comes back as written
#
#   usage: heapswap-test.sh ARCH IMAGE DISK LOG
#
# ARCH is x86_64 (IMAGE the ISO) or aarch64 (IMAGE the kernel). DISK is
# a test disk with room for /var/swap: 160 MiB and more.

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
# heapswap pressure says nothing until it is done: waited for by its
# line (each see~~ at most ninety seconds), not by quiet.
WAIT="see~~:heapswap:,pressure see~~:heapswap:,pressure see~~:heapswap:,pressure see~~:heapswap:,pressure see~~:heapswap:,pressure see~~:heapswap:,pressure"
KEYS=""
for how in reserve swap reserve swap; do
    word=$how
    [ "$how" = swap ] && word=""
    KEYS="$KEYS $(keys "heapswap touch 32 $word") ret ~~"
done
for how in reserve swap reserve swap; do
    word=$how
    [ "$how" = swap ] && word=""
    KEYS="$KEYS $(keys "heapswap malloc 200000 $word") ret ~~"
done
# A C program: by default (swap-default-1), with TAAJ_HEAP=swap, and
# with TAAJ_HEAP=reserved - it says its heap's regions of each kind.
KEYS="$KEYS $(keys 'heapswapc 32') ret ~~"
KEYS="$KEYS $(keys 'TAAJ_HEAP=swap heapswapc 32') ret ~~"
KEYS="$KEYS $(keys 'TAAJ_HEAP=reserved heapswapc 32') ret ~~"
# swapd asked what a hostile program might ask (k208-1's review): it
# answers each, ends only that program's sessions, serves the others,
# and is never ended for it.
KEYS="$KEYS $(keys 'heapswap hostile') ret see~~:heapswap:,hostile:"
# A "swapd" that never answers: the heap waits 10 s, not for ever, and
# takes reserved memory.
KEYS="$KEYS $(keys 'heapswap deaf') ret see~~:heapswap:,deaf:"
# A swap object made with ZERO (k208-zero-1): the kernel's zeros at a
# first touch, never asked of the pager; MEMORY_DISCARD gives them back.
KEYS="$KEYS $(keys 'heapswap zero') ret see~~:heapswap:,zero:"
# The same with two processes (K92, k92-two-1): a ZERO object shared
# with a second heapswap, which it starts (so `with programs`): read
# first by each, written by each, privately by the second, discarded by
# each, and by the kernel - both processes' memory counted exactly at
# every step.
KEYS="$KEYS $(keys 'with programs heapswap two') ret see~~:heapswap:,two:"
# A swap object's page touched past the program's limit (supply-limit-1):
# the pager's answer refused, the toucher ended "out of memory" - not
# left waiting (1136's hang). In the background: a kernel that hangs it
# keeps the rest of the test going, and fails only this check.
KEYS="$KEYS $(keys 'heapswap limit &') ret see~~:killed:,out,of,memory"
# swapd ended while a heap made of it is in use: init starts it again,
# and the heap's next piece comes from a new session.
KEYS="$KEYS $(keys 'heapswap survive 8 &') ret see:heapswap:,survive:,the,first $(keys 'service kill swapd') ret ~"
KEYS="$KEYS see~~:heapswap:,survive:,a,second"
# hibernate's livelock (mem-fast-3): a 1 MiB block touched over and over
# while memory nobody can take holds the machine at the swap level. Its
# pages taken and asked for again at once must stay.
KEYS="$KEYS $(keys 'heapswap thrash') ret see~~:heapswap:,thrash:"
KEYS="$KEYS $(keys 'heapswap pressure 160') ret $WAIT $(keys 'echo == end ==') ret ~"

echo "Booting $ARCH with 192 MiB of memory: heaps made of swap, measured, then 160 MiB of heap pushed out to swap and read back (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    MEMORY=192M KEYS="$KEYS" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 300 > /dev/null 2>&1
else
    MEMORY=192M DISK="$DISK" KEYS="$KEYS" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 300 > /dev/null 2>&1
fi
tr -d '\r' < "$LOG" > "$LOG.text"
has() { # has PATTERN WHY
    grep -aEq "$1" "$LOG.text" || fail "$2"
}

has '^== end ==$' "the steps did not all run"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.text" && fail "the kernel stopped"
has '\[swapd\] ready: memory swapped to /var/swap' "swapd did not start"
grep -aE '^heapswapc?: .*WRONG' "$LOG.text" && fail "a heap's pages or blocks came back wrong"
# The pages counted are the machine's (PAGE_KIB, given by the Makefile's
# A64_PAGES; k161-pagesize-2): 32 MiB is 8192 of 4 KiB, 2048 of 16, 512
# of 64; 160 MiB five times that.
PAGE_KIB=${PAGE_KIB:-4}
TOUCH_PAGES=$((32 * 1024 / PAGE_KIB))
PRESSURE_PAGES=$((160 * 1024 / PAGE_KIB))
# A `reserve` run's heap may hold one swap piece: swap is on by default
# (swap-default-1), and the program's start grows its heap before
# heapswap turns it off. Its block, made after, is reserved memory.
[ "$(grep -acE "^heapswap: touch \(reserve\): $TOUCH_PAGES pages, [0-9]+ ns a page; .* [01] swap pieces, [1-9][0-9]* reserved regions; every page as written\$" "$LOG.text")" -eq 2 ] \
    || fail "reserved memory was not touched twice as asked"
# The swapped heap's pages are counted against the program (its own swap
# objects), not swapd: 32 MiB touched, 32 MiB more.
[ "$(grep -acE "^heapswap: touch \(swap\): $TOUCH_PAGES pages, [0-9]+ ns a page; 3[2-9] MiB more counted against heapswap; [1-9][0-9]* swap pieces, [01] reserved regions; every page as written\$" "$LOG.text")" -eq 2 ] \
    || fail "the heap was not made of swap pieces counted against its program"
[ "$(grep -acE '^heapswap: malloc \(reserve\): 200000 blocks made and given back, [0-9]+ ns each; [01] swap pieces, [1-9][0-9]* reserved regions; every block as written$' "$LOG.text")" -eq 2 ] \
    || fail "the malloc runs on reserved memory did not end well"
[ "$(grep -acE '^heapswap: malloc \(swap\): 200000 blocks made and given back, [0-9]+ ns each; [1-9][0-9]* swap pieces, [01] reserved regions; every block as written$' "$LOG.text")" -eq 2 ] \
    || fail "the malloc runs on swap pieces did not end well"
# heapswapc's three runs, in order: by default and with TAAJ_HEAP=swap
# its heap is swap pieces from a session of its own; with
# TAAJ_HEAP=reserved, reserved regions and no session (swap-default-1).
[ "$(grep -ac '^heapswapc: 32 MiB of heap from malloc: every page as written$' "$LOG.text")" -eq 3 ] || fail "heapswapc's heap did not come back as written, all three ways"
REGIONS="$(grep -aE '^heapswapc: [0-9]+ swap pieces, [0-9]+ reserved regions, [0-9]+ sessions$' "$LOG.text" | tr '\n' '|')"
echo "$REGIONS" | grep -qE '^heapswapc: [1-9][0-9]* swap pieces, [01] reserved regions, 1 sessions\|heapswapc: [1-9][0-9]* swap pieces, [01] reserved regions, 1 sessions\|heapswapc: 0 swap pieces, [1-9][0-9]* reserved regions, 0 sessions\|$' \
    || fail "a C program's heap was not swap by default and with TAAJ_HEAP=swap, and reserved with TAAJ_HEAP=reserved: $REGIONS"
# heapswap survive and limit run in the background (&): their lines may
# follow the shell's prompt on one line, so they are found after it too.
has '(^|> )heapswap: survive: a second block after the wait; 2 sessions; [2-9] swap pieces, [01] reserved regions; every page as written$' \
    "the heap did not go on, from a new session, after swapd was ended and started again"
# At the boot, and after `service kill swapd`: never for what heapswap
# hostile asked.
[ "$(grep -ac '\[swapd\] ready: memory swapped' "$LOG.text")" -eq 2 ] || fail "swapd was not started again after it was ended, or it ended for a hostile request"
# Its swap pieces are its start's (swap-default-1: on by default); what
# it made after the wait is reserved.
has '^heapswap: deaf: the heap waited [0-9]+ ticks for a swapd that never answered, then [0-9]+; [0-9]+ swap pieces, [1-9][0-9]* reserved regions; every page as written$' \
    "the heap did not give up on a swapd that never answered"
has '^heapswap: hostile: [0-9]+ more sessions then FULL, LiveMemory refused; swapd answered every step and served the others$' \
    "swapd did not stand up to a hostile program"
has "\[swapd\] refused: a pager message for an offset off a page's start" "swapd did not refuse a STORE off a page's start"
has '^heapswap: zero: 256 pages touched, 0 asked of the pager, [0-8] counted when read first, (25[6-9]|26[0-4]) once written; 128 of 128 discarded given back; ZERO alone refused; every page zeros at its first touch, as written, and zeros again once discarded; a second mapping read first saw every write$' \
    "a ZERO object's pages were asked of the pager, counted when only read (K92), not counted once written, not given back by a discard, not zeros, or a mapping read first kept the zero page after a write (k92-objects-1)"
# Exact counts but for the page tables of each process's first reads
# (0-8, as zero's): the shared zero page costs neither process a frame;
# a shared write one frame, the maker's (A), whoever writes; a private
# write a copy of B's own; the kernel's write (a message received into
# the mapping) as a shared write; a discard gives the maker's frames back,
# whoever discards, and leaves B's copies.
has '^heapswap: two: 64 pages of a ZERO object shared with a second process; read first by A: A \+[0-8], B \+0; by B: A \+0, B \+[0-8]; A wrote one: A \+1, B \+0; B wrote one: A \+1, B \+0; B wrote two privately: A \+0, B \+2; A wrote one B holds privately: A \+1, B \+0; the kernel wrote one, a message B received: A \+1, B \+0; A discarded all: A -4, B \+0; B wrote one again: A \+1, B \+0; B discarded it: A -1, B \+0; B unmapped and ended: A \+0, B -2; 0 asked of the pager; every word as each mapping should see it$' \
    "two processes sharing a ZERO object did not see each other's writes, the zero page cost a frame, or a write or discard was counted against the wrong process (K92, k92-two-1)"
has '(^|> )heapswap: limit: [0-9]+ KiB, [0-9]+ KiB used; touching 256 pages of a swap object$' "heapswap limit did not start"
has '"heapswap" killed: out of memory - [0-9]+ MiB used, its limit is [0-9]+ MiB' \
    "a swap object's page touched past the limit did not end its toucher (supply-limit-1; 1136's hang)"
grep -aqE '(^|> )heapswap: limit: WRONG' "$LOG.text" && fail "a swap object's pages were touched past the limit"
has '^heapswap: thrash: [0-9]+ MiB held, memory short in [0-9]+ of [0-9]+ rounds; [0-9]+ pages a round, .*: its pages kept$' \
    "a heap block touched over and over was taken and asked for again round after round while memory was short (the hibernate livelock, mem-fast-3)"
has '\[memory\] reclaim: [0-9]+ pages asked for again soon after they were taken' \
    "reclaim saw no page asked for again soon after it was taken (heapswap thrash, mem-fast-3)"
has "^heapswap: pressure: 160 MiB of heap: $PRESSURE_PAGES pages written and read back in [0-9]+ ticks; [1-9][0-9]* swap pieces, [01] reserved regions; every page as written\$" \
    "160 MiB of heap was not read back as written from swap pieces"
has '\[memory\] memory short: [0-9]+ clean pages of paged objects given back, [1-9][0-9]* sent to their pagers first' \
    "no heap page was sent to swapd"

ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
"$TFSTOOL" get "$DISK" var/swap > "$LOG.swap" 2>/dev/null || fail "no /var/swap on the disk after the boot"
pages=$(($(wc -c < "$LOG.swap") / (PAGE_KIB * 1024)))
rm -f "$LOG.swap"
[ "$pages" -gt 0 ] || fail "/var/swap is empty: no heap page was written to it"
grep -a '^heapswap: \|\[memory\] memory short' "$LOG.text" | tail -10
echo "$ARCH: a heap made of swap pieces counted against its program; 160 MiB of heap on a 192 MiB machine pushed out to /var/swap ($pages pages there) and read back"
