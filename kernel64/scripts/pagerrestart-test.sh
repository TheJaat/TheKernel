#!/bin/sh
# pagerrestart-test.sh - paged objects through a restart of their pager
# (k88-restart-1), on x86_64:
#
#   pagerrestart          a toucher waiting for a FILL never answered
#                         woken by the pager's close, and answered by a
#                         new pager attached; a pager of its own closed:
#                         a page there still
#                         read, one not there EFAULT after the 20 s wait
#                         for a new pager, and at once after that or once
#                         told none will come; then three programs paged
#                         from the file service, fs killed (init starts
#                         it again): one reading while fs is gone, one
#                         after it is back - both every word right - and
#                         one whose file was written over before the kill
#                         ended by SIGBUS at its first page not read
#
#   usage: pagerrestart-test.sh ARCH IMAGE DISK LOG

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
typed() { # typed COMMAND...: each, and Enter, and quiet after it
    for command in "$@"; do
        python3 -I "$HERE/key-names.py" "$command" || fail "no keys for: $command"
        echo "ret ~~"
    done
}

[ -f "$DISK" ] || fail "no test disk at $DISK"
KEYS="$(typed 'pagerrestart' 'echo == end ==')"
KEYS=$(echo "$KEYS" | tr '\n' ' ')

echo "Booting $ARCH: paged programs through a restart of the file service (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    MEMORY=512M KEYS="$KEYS" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 360 > /dev/null 2>&1
else
    MEMORY=512M DISK="$DISK" KEYS="$KEYS" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 360 > /dev/null 2>&1
fi
text=$LOG.text
tr -d '\r' < "$LOG" > "$text"
has() { # has PATTERN WHY
    grep -aEq "$1" "$text" || fail "$2"
}
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$text" && fail "the kernel stopped"
has '(^|> )== end ==$' "the steps did not all run"
grep -a 'pagerrestart: FAILED' "$text" && fail "pagerrestart failed"
# The toucher woken by its pager's close (the kernel's line, one page
# waited for), before the new pager was attached.
woke=$(grep -anE "\[memory\] a paged object's pager is gone \(1 pages waited for\)" "$text" | head -1 | cut -d: -f1)
ran=$(grep -anE '^pagerrestart: a toucher waiting for a page its pager never gave asked the new pager, and ran on$' "$text" | head -1 | cut -d: -f1)
[ -n "$ran" ] || fail "a toucher waiting for an unanswered page did not run on with a new pager"
[ -n "$woke" ] && [ "$woke" -lt "$ran" ] || fail "a toucher waiting for an unanswered page was not woken by its pager's close"
has '^pagerrestart: its pager gone, a page there was read; one not there failed \(EFAULT\) after [0-9]+ ticks, and at once after that$' "a touch of a page whose pager is gone did not fail after the wait"
has '^pagerrestart: told no pager will come, a page not there failed at once$' "a touch with no pager to come did not fail at once"
has '^pagerrestart: a file object.s pager gone, a program.s handle \(WRITE, no PAGER\) was refused MEMORY_ATTACH and MEMORY_SUPPLY; the pager.s handle attached and gave the page$' "a program's handle to a file object (no PAGER) attached as its pager, or the pager's own handle could not (memattach-pager-1)"
has "^\[fs\] paged objects taken back from the last one: 2 given a new pager, 1 whose file's version is gone \(SIGBUS for a page not read yet\), 0 ended meanwhile$" "the restarted file service did not take back its paged objects"
# /pagerlate touched pages while fs was gone: the kernel found the pager
# gone then, after the kill, before fs was back.
killed=$(grep -anE '^pagerrestart: three paged programs waiting' "$text" | head -1 | cut -d: -f1)
back=$(grep -anE '^pagerrestart: fs is back$' "$text" | head -1 | cut -d: -f1)
[ -n "$killed" ] && [ -n "$back" ] || fail "fs was not killed, or did not come back"
sed -n "${killed},${back}p" "$text" | grep -aEq "\[memory\] a paged object's pager is gone \([0-9]+ pages waited for\): its touchers wait up to 20 s" \
    || fail "no touch came while fs was gone (the kernel never found the pager gone between the kill and fs back)"
[ "$(grep -acE '^pagedprog: marker 1, [0-9]+ of its [0-9]+ table pages read, 0 words wrong$' "$text")" -ge 2 ] \
    || fail "the programs read through the restart did not read every word right"
has '^pagerrestart: /pagerlate ended with 11, /pagerkept with 11, /pagergone with -1107$' "a program ended otherwise than 11, 11 and by SIGBUS"
has '\[fs\] /pagerkept: its paged object let go' "the restarted file service did not let /pagerkept's object go when it ended"
has '^pagerrestart: paged programs ran on through a restart of their pager' "pagerrestart did not pass"
grep -a "^pagerrestart: \|^pagedprog: \|paged objects taken back\|pager is gone\|/pager[a-z]*: its paged object let go" "$text"
echo "$ARCH: paged programs ran on through a restart of the file service; a version gone was a SIGBUS; a pager gone was never a hang"
