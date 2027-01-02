#!/bin/sh
# thread-test.sh - threads in a program on TheTaaJ, on 4 CPUs: pthreads
# for real, the kernel's futexes, thread pointers and per-thread errno,
# and a program that ends while some of its threads are waiting.
#
#   usage: thread-test.sh ARCH IMAGE DISK LOG THREADS THREADCHECK
#
# THREADS is threads.c (next to this script) built for ARCH, and
# THREADCHECK the Rust program (user/src/bin/threadcheck.rs). TheTaaJ
# runs:
#
#   with files threads     its checks: create and join, a mutex 8
#                          threads want, the kinds of mutex, a queue
#                          with conditions, a rwlock, once, keys,
#                          _Thread_local and errno for each thread,
#                          200 detached threads, a pipe one thread
#                          reads while another writes, and 4 threads
#                          printing to one FILE
#                          ("threads: N checks, all passed")
#   threads exit           exit(7) from a thread while others wait on a
#                          mutex, a condition and a pipe, and one spins:
#                          the program ends, with 7
#   threads last           main calls pthread_exit; the last thread
#                          ends the program, its printf flushed
#   threads speed          the same work on 1 thread and on 4
#   threadcheck            Rust: 4 threads allocate through one heap and
#                          add under a taaj::sync::Mutex; a server lent its
#                          client's priority (K65); the classes and budgets
#                          (K97-K99), and a client charged for its server
#   threadcheck share 3 &  two programs busy on one CPU, with 3 threads
#   threadcheck share 1    and with 1: about the same share each (K100)

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
THREADS=$5
THREADCHECK=$6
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
"$TFSTOOL" put "$DISK" bin/threads "$THREADS" > /dev/null || fail "cannot put threads on the disk"
"$TFSTOOL" put "$DISK" bin/threadcheck "$THREADCHECK" > /dev/null || fail "cannot put threadcheck on the disk"
# In /bin and signed, as a real disk's programs are (K106,
# big-disks-hib-1): the shell checks each program it starts there
# against /bin/signed, rather than nothing on a disk with no key.
"$HERE/sign-disk.sh" "$DISK" || fail "cannot sign the disk"

steps="$(keys 'echo == checks ==') ret ~ $(keys 'with files threads') ret ~~ ~~"
steps="$steps $(keys 'echo == exit ==') ret ~ $(keys 'threads exit') ret ~"
steps="$steps $(keys 'echo == last ==') ret ~ $(keys 'threads last') ret ~"
steps="$steps $(keys 'echo == speed ==') ret ~ $(keys 'threads speed') ret ~~"
steps="$steps $(keys 'echo == rust ==') ret ~ $(keys 'threadcheck') ret ~~"
steps="$steps $(keys 'echo == share ==') ret ~ $(keys 'threadcheck share 3 &') ret ~ $(keys 'threadcheck share 1') ret ~~ $(keys 'wait') ret ~~"
steps="$steps $(keys 'echo == end ==') ret ~ $(keys 'echo done') ret ~"

echo "Booting $ARCH to run a program's threads on 4 CPUs (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$steps" SLOTS=4 QEMU_ARGS="-smp 4 -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 40
else
    DISK="$DISK" SMP=4 KEYS="$steps" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 40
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
part checks | grep -a '^threads: failed' | head -10
# Every check(...) in threads.c but the function itself.
CHECKS=$(($(grep -c 'check(' "$HERE/threads.c") - 1))
has checks "^threads: $CHECKS checks, all passed$" "the $CHECKS checks in threads.c did not all pass"
has checks '"threads" exited with code 0' "threads did not exit with code 0"
has exit '^threads: exit\(7\) from a thread, with others waiting and one spinning$' "the thread did not get to exit(7)"
has exit '"threads" exited with code 7' "exit(7) from a thread did not end the program with 7"
part exit | grep -aq 'not reached' && fail "main went on after another thread's exit"
has last 'threads: the last thread ends the program' "the last thread's printf was not flushed when the program ended"
has last '"threads" exited with code 0' "a program whose main called pthread_exit did not end with 0"
has speed '^threads: the same work: 1 thread' "the speed run did not finish"
has rust '^threadcheck: 4 threads, 20000 additions and as many blocks, all passed$' "threadcheck did not pass"
has rust '^threadcheck: call_reply - answered, refused before sending \(4 ways\), peer gone, queue full, timed out, dropped, too big: all as a send and a receive, all passed$' "threadcheck: CHANNEL_CALL_REPLY did not end as a send and a receive would (call-reply-1)"
has rust "^threadcheck: a server is lent its client.s priority, all passed\$" "threadcheck: a server was not lent its client's priority (K65)"
has rust '"threadcheck" exited with code 0' "threadcheck did not exit with code 0"
has rust '^threadcheck: a futex word met through two mappings of one object, all passed \(K211\)$' "threadcheck: a shared futex was not met through two mappings (K211)"
# cow-race-1: a read of a page of the program's own data while another
# thread's write copied it killed the program ("not mapped"). The pages
# are the machine's: 64 blocks of 4 KiB are 64 pages at 4 KiB, 16-17 at
# 16 KiB, 4-5 at 64 KiB (PAGE_KIB, k161-pagesize-2).
case "${PAGE_KIB:-4}" in 16) COW_PAGES='1[67]' ;; 64) COW_PAGES='[45]' ;; *) COW_PAGES=64 ;; esac
has rust "^threadcheck: $COW_PAGES pages of the program's own data \\(64 blocks of 4 KiB\\) copied on write while 3 threads read them \([0-9]+ rounds\), all passed \(cow-race-1\)\$" "threadcheck: a read during a copy on write was not run again (cow-race-1)"
# unmap-walk-1: a page only read (the zero page) given back and written is
# read as written by a thread on another CPU - every CPU forgot it.
has rust "^threadcheck: a page given back while only read, then written, is read as written on another CPU \(200 rounds\), all passed \(unmap-walk-1\)\$" "threadcheck: another CPU read the zero page after a discarded page was written (unmap-walk-1)"
has rust '^threadcheck: robust lists walked as their threads ended - owned words marked, a waiter woken, another.s word kept, a loop and a bad pointer survived \(K211\)$' "threadcheck: a robust list was not walked as its thread ended (K211)"
has rust "robust list ended Loop \\(1 marked\\)" "the kernel did not say a looping robust list ended at its loop (K211)"
has rust "robust list ended BadPointer \\(1 marked\\)" "the kernel did not say a robust list ended at a bad pointer (K211)"
has rust '^threadcheck: classes and budgets, all passed$' "threadcheck: the classes or budgets did not work (K97, K99)"
has rust "^threadcheck: a server.s time is charged to its client.s budget, all passed\$" "threadcheck: a server's time was not charged to its client (K98)"
# K100: the two programs' counts over the tenths of a second both ran
# whole (the first and last of their overlap left out): about the same,
# not 3 to 1. Each line from its own "threadcheck share" on (grep -o,
# test-robust-1): "share 3" runs in the background, so on AArch64 its
# line can follow the shell's prompt; cut there, awk's fields stay right.
shared=$(part share | grep -aoE 'threadcheck share [13]: from [0-9]+:.*' | awk '
    { n = $3; sub(":", "", n); first = $5; sub(":", "", first)
      for (i = 6; i <= NF; i++) count[n, first + i - 6] = $i
      lo[n] = first; hi[n] = first + NF - 7 }
    END { if (!(3 in lo) || !(1 in lo)) exit
          a = (lo[3] > lo[1] ? lo[3] : lo[1]) + 1; b = (hi[3] < hi[1] ? hi[3] : hi[1]) - 1
          for (t = a; t <= b; t++) { three += count[3, t]; one += count[1, t] }
          print b - a + 1, three, one }')
set -- $shared
if [ $# -ne 3 ] || [ "$1" -lt 10 ] || [ "$3" -eq 0 ]; then
    fail "the two share programs did not run side by side for a second (K100): '$shared'"
else
    echo "share (K100): over $1 tenths of a second on one CPU, a program of 3 busy threads got $2, one of 1 got $3"
    [ $(($2 * 100 / $3)) -ge 50 ] && [ $(($2 * 100 / $3)) -le 200 ] ||
        fail "a program of 3 busy threads got $(($2 * 100 / $3))% of what one of 1 got beside it, not about 100 (K100)"
fi
grep -aE '"(threads|threadcheck)" killed' "$WORK/log" && fail "a threads program was killed"
grep -a 'has not answered for' "$WORK/log" && fail "a service stopped answering during the test"
grep -aiE 'panicked at|kernel panic|page fault in kernel' "$WORK/log" && fail "the kernel failed"

part speed | grep -a '^threads: the same work'
echo "threads on TheTaaJ ($ARCH): $CHECKS checks of pthreads on 4 CPUs passed; exit from a thread ended the program while others waited; the last thread ended it after main's pthread_exit; Rust threads shared one heap and a Mutex"
