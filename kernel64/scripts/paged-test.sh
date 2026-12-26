#!/bin/sh
# paged-test.sh - programs paged in from their files (J29 part 2), on
# both CPUs:
#
#   pagedcheck            /bin/pagedprog (6 MiB of constants) copied and
#                         started from the copy, waiting; the copy written
#                         over while it runs (allowed, never ETXTBSY); the
#                         running program still reads its file as it was,
#                         and the next start reads the new one. The file
#                         service says how many pages of each paged object
#                         were asked for: fewer than it has.
#   mmappaged             mmap of a big file through the same paged
#                         objects (J79): read-only and private mappings,
#                         compared with pread, a private write kept to its
#                         mapping, the file written while mapped; then
#                         mapped shared (j79-shared-1): a write through
#                         one mapping seen in another and by pread, a
#                         pwrite seen, kept after munmap, and the file
#                         service read fewer of its pages than it has
#
#   usage: paged-test.sh ARCH IMAGE DISK LOG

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
KEYS="$(typed 'with programs pagedcheck' 'with files mmappaged /bin/pagedprog' 'echo == end ==')"
KEYS=$(echo "$KEYS" | tr '\n' ' ')

echo "Booting $ARCH: a program paged in from its file, the file written while it runs (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    MEMORY=512M KEYS="$KEYS" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 300 > /dev/null 2>&1
else
    MEMORY=512M DISK="$DISK" KEYS="$KEYS" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 300 > /dev/null 2>&1
fi
text=$LOG.text
tr -d '\r' < "$LOG" > "$text"
has() { # has PATTERN WHY
    grep -aEq "$1" "$text" || fail "$2"
}
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$text" && fail "the kernel stopped"
has '(^|> )== end ==$' "the steps did not all run"
grep -a 'pagedcheck: FAILED' "$text" && fail "pagedcheck failed"
has '^pagedcheck: /pagedrun \([0-9]+ bytes\) written while a program runs from it$' "the file was not written while the program ran"
has '^pagedprog: marker 1, [0-9]+ of its [0-9]+ table pages read, 0 words wrong$' "the running program did not keep its file as it was"
has '^pagedprog: marker 2, [0-9]+ of its [0-9]+ table pages read, 0 words wrong$' "the next start did not have the new file"
has '^pagedcheck: a program kept its file as it was when it started' "pagedcheck did not pass"
# The first run's object let go when it ended - before pagedcheck closed
# the ended process's handle, two seconds later.
gone=$(grep -anE '\[fs\] /pagedrun: its paged object let go' "$text" | head -1 | cut -d: -f1)
ended=$(grep -anE '^pagedcheck: the first run ended, its process still held$' "$text" | head -1 | cut -d: -f1)
[ -n "$gone" ] && [ -n "$ended" ] && [ "$gone" -lt "$ended" ] || fail "the first run's paged object was not let go when the program ended"
# Each paged object of /pagedrun: fewer pages asked for, with those read
# ahead, than it has.
lines=$(grep -aE '\[fs\] /pagedrun: its paged object let go: [0-9]+ of its [0-9]+ pages asked for, [0-9]+ more read ahead' "$text")
[ -n "$lines" ] || fail "the file service did not say how many pages of /pagedrun's paged object were asked for"
echo "$lines" | sed -E 's/.*let go: ([0-9]+) of its ([0-9]+) pages asked for, ([0-9]+) more.*/\1 \2 \3/' | while read -r asked pages ahead; do
    [ $((asked + ahead)) -lt "$pages" ] || { echo "FAIL: /pagedrun: $asked pages asked for and $ahead read ahead, of $pages: all read (log: $LOG)"; exit 1; }
done || exit 1
has '^mmappaged: [0-9]+ of [0-9]+ pages compared, a private write kept to its mapping, the file written while mapped: 0 wrong$' "mmap through a paged object went wrong"
has '^mmappaged: shared: [0-9]+ pages written through one mapping, seen in another and by pread; a pwrite seen; kept after munmap: 0 wrong$' "a shared mapping went wrong"
# Its object read only what was touched (and read ahead after it).
shared=$(grep -aE '\[fs\] /mapped.big: its shared object let go: [0-9]+ of its [0-9]+ pages read' "$text" | head -1)
[ -n "$shared" ] || fail "the file service did not say how many pages of the shared object it read"
echo "$shared" | sed -E 's/.*let go: ([0-9]+) of its ([0-9]+) pages read.*/\1 \2/' | {
    read -r got pages
    [ "$got" -lt "$pages" ] || fail "the shared object read all $pages pages"
} || exit 1
echo "$shared"
echo "$lines"
grep -a '^pagedprog: \|^mmappaged: ' "$text"
echo "$ARCH: a program paged in from its file kept the file as it was while it was written over; the next start had the new one; mmap through the same objects"
