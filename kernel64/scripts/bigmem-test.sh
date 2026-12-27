#!/bin/sh
# bigmem-test.sh - a bigger machine (Era 9, R1): TheTaaJ with 4 GB of
# memory and 4 CPUs, programs using a lot of it.
#
#   usage: bigmem-test.sh ARCH IMAGE DISK LOG BIGMEM [BIGOBJ]
#
# BIGMEM is bigmem.c (next to this script) built for ARCH; BIGOBJ, the
# program user/src/bin/bigobj.rs, if given. TheTaaJ runs:
#
#   with files bigmem        its checks: reserved memory costs nothing
#                            until touched and munmap gives it back, a
#                            file mapped, read() into untouched pages,
#                            deep stacks (main's 8 MiB, a thread's 64),
#                            60 threads of 8 MiB stacks, a big malloc
#                            ("bigmem: N checks, all passed")
#   bigmem big               touches 3 GiB, and gives it back
#   bigmem shoot-many        bigmem shoot (below), 64 pages unmapped at once (more
#                            than AArch64 forgets one by one)
#   bigmem walk              1.5 GiB touched, then mprotect, MADV_DONTNEED
#                            and munmap over all of it, each timed
#                            (K?-long-unmap)
#   bigmem faults            4 threads touch 256 MiB each at once (K69):
#                            timed, not judged
#   with programs bigmem limit
#                            lowers its limit to 64 MiB; the program it
#                            starts has it too; touching 256 MiB ends it
#                            ("out of memory")
#   bigmem overflow          a thread runs off its stack: ended
#   bigmem shoot             a page unmapped while another thread, on
#                            another CPU, reads it: the reader faults
#   bigmem hold &, bigmem exhaust
#                            the machine run out of memory (K86): the
#                            hold sees the pressure signal, so does the
#                            exhaust, which the kernel then ends ("the
#                            machine has none left"); the kernel lives on
#   bigobj                   a memory object of 1.5 GiB (K93): made,
#                            mapped on 2 MiB boundaries, every page
#                            written and read back
#   bigobj flood             paged objects of 4 GiB kept until one is
#                            refused for want of memory (k85-half-1): 16
#                            MiB of the kernel's heap each, which keeps a
#                            quarter of its 256 MiB for every other call;
#                            the kernel serves while they are held
#   bigmem report            afterwards: a program's limit is the
#                            machine's again, and all is well

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
BIGMEM=$5
BIGOBJ=${6:-}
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

WORK=$(cd "$(dirname "$LOG")" && pwd)/$(basename "$LOG").work
rm -rf "$WORK"
mkdir -p "$WORK"

rm -f "$DISK"
"$TFSTOOL" mkfs "$DISK" 1024 > /dev/null && truncate -s 4M "$DISK" || fail "cannot make the disk"
"$TFSTOOL" mkdir "$DISK" bin > /dev/null || fail "cannot make /bin on the disk"
"$TFSTOOL" put "$DISK" bin/bigmem "$BIGMEM" > /dev/null || fail "cannot put bigmem on the disk"
if [ -n "$BIGOBJ" ]; then
    "$TFSTOOL" put "$DISK" bin/bigobj "$BIGOBJ" > /dev/null || fail "cannot put bigobj on the disk"
fi
# In /bin and signed, as a real disk's programs are (K106,
# big-disks-hib-1): the shell checks each program it starts there
# against /bin/signed, rather than nothing on a disk with no key.
"$HERE/sign-disk.sh" "$DISK" || fail "cannot sign the disk"

steps="$(keys 'echo == checks ==') ret ~ $(keys 'with files bigmem') ret ~~ ~~"
steps="$steps $(keys 'echo == big ==') ret ~ $(keys 'bigmem big') ret ~~ ~~ ~~"
steps="$steps $(keys 'echo == walk ==') ret ~ $(keys 'bigmem walk') ret see~~:page,right ~"
steps="$steps $(keys 'echo == faults ==') ret ~ $(keys 'bigmem faults') ret ~~"
steps="$steps $(keys 'echo == limit ==') ret ~ $(keys 'with programs bigmem limit') ret ~~"
steps="$steps $(keys 'echo == overflow ==') ret ~ $(keys 'bigmem overflow') ret ~"
steps="$steps $(keys 'echo == shoot ==') ret ~ $(keys 'bigmem shoot') ret ~"
steps="$steps $(keys 'echo == shoot-many ==') ret ~ $(keys 'bigmem shoot-many') ret ~"
steps="$steps $(keys 'echo == exhaust ==') ret ~ $(keys 'bigmem hold &') ret see:holding"
steps="$steps $(keys 'bigmem exhaust') ret ~~ $(keys 'wait') ret ~~"
[ -n "$BIGOBJ" ] && steps="$steps $(keys 'echo == object ==') ret ~ $(keys 'bigobj') ret ~~"
[ -n "$BIGOBJ" ] && steps="$steps $(keys 'echo == flood ==') ret ~ $(keys 'bigobj flood') ret ~~"
steps="$steps $(keys 'echo == after ==') ret ~ $(keys 'bigmem report') ret ~"
steps="$steps $(keys 'echo == end ==') ret ~ $(keys 'echo done') ret ~"

echo "Booting $ARCH with 4 GB to run programs that use a lot of it (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$steps" SLOTS=4 MEMORY=4G QEMU_ARGS="-smp 4 -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 60
else
    # The later -m wins over qemu-boot.sh's own.
    DISK="$DISK" SMP=4 KEYS="$steps" QEMU_ARGS="-m 4G" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 60
fi

tr -d '\r' < "$LOG" > "$WORK/log"
part() { # part NAME: the lines after "== NAME ==", up to the next mark
    # A mark may come after the shell's prompt, on its line ("taaj:/> == info ==",
    # when the prompt is written just as the echo runs): a part not found, once.
    awk -v start="== $1 ==" '$0 == start || index($0, "> " start) && substr($0, length($0) - length(start) + 1) == start { on = 1; next } /(^|> )== [a-z-]+ ==$/ { on = 0 } on' "$WORK/log"
}
has() { # has NAME PATTERN WHY
    part "$1" | grep -aEq "$2" || fail "$3"
}

grep -aq '^== end ==$' "$WORK/log" || fail "the steps did not all run"
part checks | grep -a '^bigmem: failed' | head -10
# Every check(...) in bigmem.c but the function itself.
CHECKS=$(($(grep -c 'check(' "$HERE/bigmem.c") - 1))
has checks "^bigmem: $CHECKS checks, all passed$" "the $CHECKS checks in bigmem.c did not all pass"
has checks '"bigmem" exited with code 0' "bigmem did not exit with code 0"
has big '^bigmem: touched 3072 MiB in .*every page kept its word: yes; after munmap: 0 MiB$' "3 GiB were not touched, kept and given back"
has big '"bigmem" exited with code 0' "bigmem big did not exit with code 0"
has walk '^bigmem: walk: every page right$' "mprotect, MADV_DONTNEED or munmap over 1.5 GiB touched did not keep or give back every page"
has walk '"bigmem" exited with code 0' "bigmem walk did not exit with code 0"
has faults '^bigmem: 4 threads touched 1024 MiB at once' "bigmem faults did not run its 4 threads"
has limit '^bigmem: limit lowered to 64 MiB, raising it refused$' "the limit was not lowered, or was raised"
has limit '^bigmem: my limit is 64 MiB$' "the program bigmem started did not get its lowered limit"
has limit '"bigmem" killed: out of memory - 64 MiB used, its limit is 64 MiB' "bigmem was not ended at its limit"
has overflow '"bigmem" killed: ' "running off a thread's stack did not end the program"
# (No "^": bigmem hold runs in the background, and what it says can
# land after the shell's prompt - "taaj:/> bigmem: holding 2048 MiB",
# twice on the night of 2026-12-02 and once on net-7's test.)
has exhaust 'bigmem: holding 2048 MiB' "bigmem hold did not hold its 2 GiB"
has exhaust 'bigmem: exhaust: memory low after [0-9]+ MiB' "bigmem exhaust never saw the pressure signal"
has exhaust 'bigmem: hold: memory is running low - the signal came' "bigmem hold was never woken by the pressure signal"
has exhaust '"bigmem" killed: out of memory - the machine has none left' "bigmem exhaust was not ended when the machine ran out"
part exhaust | grep -aq 'never ran out' && fail "the machine never ran out of memory"
if [ -n "$BIGOBJ" ]; then
    part object | grep -a '^bigobj: [0-9]* MiB made'
    has object '^bigobj: all passed$' "a memory object of 1.5 GiB was not made, mapped on 2 MiB boundaries and kept"
    part flood | grep -a '^bigobj: flood: [0-9]'
    has flood '^bigobj: flood: all passed$' "paged objects of 4 GiB were not refused for want of the kernel's memory while it went on serving"
fi
part overflow | grep -aq 'out of memory' && fail "a stack overflow was taken for running out of memory"
has shoot '"bigmem" killed: ' "the reader of an unmapped page went on"
has shoot-many '^bigmem: unmapping 64 pages' "bigmem shoot-many did not unmap its 64 pages"
has shoot-many '"bigmem" killed: ' "the reader of a page unmapped with 63 others went on (long-unmap-3: the tag's entries not forgotten on every CPU)"
has after '^bigmem: my limit is [0-9]{4} MiB$' "a program afterwards did not get the machine's limit"
grep -aq 'not reached' "$WORK/log" && fail "$(grep -a 'not reached' "$WORK/log" | head -1)"
grep -a 'has not answered for' "$WORK/log" && fail "a service stopped answering during the test"
grep -aiE 'panicked at|kernel panic|page fault in kernel|CPU EXCEPTION' "$WORK/log" && fail "the kernel failed"

part big | grep -a '^bigmem: touched'
part walk | grep -aE '^bigmem: walk: |had no tick'
part faults | grep -a '^bigmem: [0-9]* threads touched'
part checks | grep -a '^bigmem: 60 threads'
echo "a bigger machine ($ARCH, 4 GB): $CHECKS checks of reserved memory, mmap and big stacks passed; 3 GiB touched and given back; a lowered limit was inherited and ended the program at 64 MiB; a stack overflow and a read of a page unmapped on another CPU both ended the program; the machine run out of memory: the pressure signal came, the program was ended, the kernel lived on"
