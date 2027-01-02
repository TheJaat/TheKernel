#!/bin/sh
# swap-test.sh - paged memory, pages given back, and swap (K88, K89,
# E5): a machine with little memory (192 MiB), on which
#
#   pagecheck      a paged object, its own pager: every page asked for
#                  once; memory then made short, and the pages the
#                  kernel gave back asked for again, every byte right
#   swapcheck 160  160 MiB of swap memory - more than the machine has
#                  free - written and read back, every page right; the
#                  kernel sent pages to swapd, which kept them in /var/swap,
#                  encrypted (K183: none of swapcheck's markers is in the
#                  file, read from the disk afterwards)
#   swapcheck 160 & again, with the file service killed while its pages
#                  go to swapd: swapd keeps what it could not write and
#                  tries again, so every page comes back (swapd-keep-1)
#
#   usage: swap-test.sh ARCH IMAGE DISK LOG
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
# swapcheck says nothing until it is done, which takes minutes: waited
# for by its own end line (each see~~ or next~~ at most ninety seconds,
# and the next one at once once the line is there), not by quiet. How
# many: about twice the longest measured (for swapd-keep-1's test,
# stack-night-3) - on AArch64 under TCG, on a quiet host, one swapcheck
# 160 took 338 s (33804 ticks), and the second, across fs's restart,
# was still going when four waits (360 s) had run out. Eight: 720 s.
# Twenty-four (36 minutes, only ever spent on a failure) since
# stack-night-5: on the same quiet host the first swapcheck took from
# 236 s to 1089 s (23630 to 74062 ticks) in four boots of the same
# kernel and disk, more under test64's load; past the waits the next
# command was typed into a shell still running it (below).
SWAP_WAITS=24
waits() { # waits KEY: KEY, SWAP_WAITS times
    n=0
    while [ $n -lt $SWAP_WAITS ]; do
        printf '%s ' "$1"
        n=$((n + 1))
    done
}
WAIT=$(waits see~~:swapcheck:,160,MiB)
# pagecheck's last line (evict-race-1's mappings) waited for before the
# next command is typed: its echo landed in front of that line
# (stack-night-3: "spagecheck: 49 mappings made ...").
KEYS="$(keys 'pagecheck') ret see~~:read,whole,while,memory,was,short $(keys 'swapcheck 160') ret $WAIT"
# The file service restarted while pages go to swap (swapd-keep-1): a
# second swapcheck, in the background; once the kernel says pages went to
# their pagers again, fs is killed (init starts it again). swapd keeps
# what it could not write and tries again: every page comes back.
#
# Each step waits for what it needs, never for the clock alone
# (stack-night-5: the test failed in every loaded test64 since round 4,
# and passed on a quiet host). The second swapcheck's start (init's
# line) and its first pages sent to their pagers are waited for before
# fs is killed - each wait bounded - so fs restarts while its pages go
# to swap, as the step means: once the first swapcheck had outrun its
# waits, `service kill fs` sat typed ahead in the shell and ran before
# the second had started - and the second's end, waited for as text
# after the last key (next~~), was met by the first's late line, so the
# boot ended with the second still running. With these waits the
# first's line is in the log before `service kill fs` is typed, and
# next~~ can only be met by the second's. (Not see~~: on the PC,
# qemu-boot.sh's see~~ takes the text anywhere in the log - the first's
# line - and swap64-test ended at once.) The kernel says pages went to
# their pagers at the first one and then each 4096 (reclaim.rs, `say`):
# on 64 KiB pages that is 256 MiB, more than the second swapcheck sends,
# so there the waits for it may all run out (swap-margin-1).
KEYS="$KEYS $(keys 'swapcheck 160 &') ret next~~:started,swapcheck $(waits next~~:sent,to,their,pagers) $(keys 'service kill fs') ret ~"
KEYS="$KEYS $(waits next~~:swapcheck:,160,MiB) $(keys 'echo == end ==') ret ~"

echo "Booting $ARCH with 192 MiB of memory: a pager's pages given back and asked for again, then 160 MiB of swap (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    MEMORY=192M KEYS="$KEYS" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 360 > /dev/null 2>&1
else
    MEMORY=192M DISK="$DISK" KEYS="$KEYS" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 360 > /dev/null 2>&1
fi
tr -d '\r' < "$LOG" > "$LOG.text"
has() { # has PATTERN WHY
    grep -aEq "$1" "$LOG.text" || fail "$2"
}

has '^== end ==$' "the steps did not all run"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.text" && fail "the kernel stopped"
has '\[swapd\] ready: memory swapped to /var/swap' "swapd did not start"
# MEMORY_INFO (webkit-1): a paged object, a plain one and a channel.
has '^pagecheck: memory_info: paged, plain and a channel told apart$' "memory_info did not tell a paged object from plain memory"
has '^pagecheck: 512 pages read: 512 asked of the pager, 0 more read again$' "the paged object's pages were not each asked for once"
has '^pagecheck: memory short after [0-9]+ MiB taken; [1-9][0-9]* pages given back meanwhile and asked of the pager again; every byte as the pager gave it$' \
    "pages of the paged object were not given back and asked for again, or came back wrong"
# A mapping made while pages are given back loses each one given back
# after it (evict-race-1): read through, every byte is the pager's.
has '^pagecheck: [1-9][0-9]* mappings made and read whole while memory was short; every byte as the pager gave it$' \
    "a mapping made during an eviction read a page the kernel had freed"
# The pages are the machine's: 40960 of 4 KiB, 10240 of 16, 2560 of 64
# (PAGE_KIB, given by the Makefile's A64_PAGES; k161-pagesize-2).
PAGE_KIB=${PAGE_KIB:-4}
SWAP_PAGES=$((160 * 1024 / PAGE_KIB))
has "^swapcheck: 160 MiB of swap memory: $SWAP_PAGES pages written and read back in [0-9]+ ticks; every page as written\$" "swap memory was not read back as written"
# The second, in the background: its line may follow the prompt. Ended
# by memd instead, it is said so, with whom memd ended it for (its line
# names who waited, swap-restart-1): not the same failure as pages read
# back wrong.
if grep -aq '"swapcheck" killed: out of memory' "$LOG.text"; then
    fail "a swapcheck was ended for want of memory, across the file service's restart (swapd-keep-1): $(grep -a '\[memd\] no memory left' "$LOG.text" | head -1)"
fi
[ "$(grep -acE "(^|> )swapcheck: 160 MiB of swap memory: $SWAP_PAGES pages written and read back in [0-9]+ ticks; every page as written\$" "$LOG.text")" -eq 2 ] \
    || fail "swap memory was not read back as written across the file service's restart (swapd-keep-1)"
has '\[init\] fs ended with code -?[0-9]+ - restarting it' "the file service was not restarted during the second swapcheck"
grep -aq '\[swapd\] .*pages not kept\|could not be read back: zeros' "$LOG.text" && fail "swapd forgot pages, or gave zeros for one it had kept"
has '\[memory\] memory short: [0-9]+ clean pages of paged objects given back, [1-9][0-9]* sent to their pagers first' \
    "no page was sent to swapd"
has '\[swapd\] ready: .*each page encrypted with a key made at boot' "swapd did not say its pages are encrypted"

# The pages on the disk are encrypted (K183). Each page swapcheck wrote
# holds its marker - its number XOR "PAWSPAWS", so the last six bytes,
# "WSPAWS", are the same in every one - and not one may be in the file.
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
"$TFSTOOL" get "$DISK" var/swap > "$LOG.swap" 2>/dev/null || fail "no /var/swap on the disk after the boot"
pages=$(($(wc -c < "$LOG.swap") / (PAGE_KIB * 1024)))
[ "$pages" -gt 0 ] || fail "/var/swap is empty: no page was written, so nothing showed whether they are encrypted"
plain=$(python3 -I -c 'import sys; print(open(sys.argv[1], "rb").read().count(b"WSPAWS"))' "$LOG.swap")
[ "$plain" -eq 0 ] || fail "/var/swap holds $plain of swapcheck's markers as they were written: its pages are not encrypted"
rm -f "$LOG.swap"
echo "$ARCH: /var/swap holds $pages pages, and none of swapcheck's markers as written"
grep -a '^pagecheck: \|^swapcheck: \|\[memory\] memory short' "$LOG.text" | tail -4
echo "$ARCH: a pager's pages asked for as touched, given back when memory ran short and asked for again; 160 MiB of swap on a 192 MiB machine written and read back through /var/swap"
