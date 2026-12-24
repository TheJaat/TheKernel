#!/bin/sh
# ipcparts-test.sh - a round trip by channel_call taken apart (TheTaaJ
# K251, step 0): where the time of a small request and its answer goes,
# in the kernel and in both programs, on one CPU and on two, on a PC
# (under KVM where there is one) and on AArch64 (emulated).
#
#   usage: ipcparts-test.sh ISO A64_IMAGE DISK A64_DISK LOG IPCBENCH A64_IPCBENCH
#
# DISK and A64_DISK are test disks (with `trace` and its manifest); each
# boot gets a copy with ipcbench put on it. Each boot runs `trace -s 4
# -c` in the background and meanwhile `with programs ipcbench calls`:
# the same requests by channel_call and by a send and a receive, which
# must get the same answers and the same refusals; then channel_calls to
# another program, ten a tick, for two seconds; and once more when
# trace is done, untraced, and `ipcbench ways` (K251's two ways compared,
# untraced: its calls to a server answering with channel_reply_receive
# must not fall in the first trace's span, which checks that none of its
# round trips were answered that way); then, traced again, `ipcbench calls replying`:
# the same calls, the server answering each with channel_reply_receive
# (K251), whose round trips trace takes apart as their own. This checks that the
# answers were the same, that the calls ran, that trace saw them and took most of them
# apart step by step with no event lost - never how fast: a busy host or
# an emulated CPU is slower, and that is not a failure. The numbers go
# to LOG.summary, a table for the journal, printed at the end.
set -u
ISO=$1
A64_IMAGE=$2
DISK=$3
A64_DISK=$4
LOG=$5
IPCBENCH=$6
A64_IPCBENCH=$7
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}

fail() {
    echo "FAIL: $1"
    exit 1
}
keys() { python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"; }
disk() { # disk FROM TO PROGRAM
    cp "$1" "$2" && "$TFSTOOL" put "$2" ipcbench "$3" > /dev/null || fail "cannot make $2"
}
# ~~ waits up to 90 s for the line just entered.
# Each trace started on the line of the program it traces (ipcparts-line-1):
# its 4 s span begins as the program does. Started on a line of its own,
# the span ran while the next line was typed a key at a time and the
# program read from the disk - on a busy host all 4 s of it: "trace: 3.99
# s ... round trips by channel_call: 0 seen" and 2000 calls untraced after
# it, every run of round 3's (MaK-WSL, 2026-12-24).
STEPS="$(keys 'trace -s 4 -e 0 -c & with programs ipcbench calls') ret ~~ ~~ $(keys 'wait') ret ~~ ~~ $(keys 'echo == untraced ==') ret ~ $(keys 'with programs ipcbench calls') ret ~~ ~~ $(keys 'with programs ipcbench ways') ret ~~ ~~ $(keys 'echo == replying ==') ret ~ $(keys 'trace -s 4 -e 0 -c & with programs ipcbench calls replying') ret ~~ ~~ $(keys 'wait') ret ~~ ~~ $(keys 'echo == end ==') ret ~"

echo "Booting x86_64 and AArch64 on 1 and 2 CPUs to take round trips apart (logs: $LOG.*)..."
for cpus in 1 2; do
    disk "$DISK" "$LOG.x86_64.$cpus.disk" "$IPCBENCH"
    DISK="$LOG.x86_64.$cpus.disk" SMP=$cpus KEYS="$STEPS" "$HERE/qemu-boot.sh" "$ISO" "$LOG.x86_64.$cpus" 150 > /dev/null 2>&1 &
    disk "$A64_DISK" "$LOG.aarch64.$cpus.disk" "$A64_IPCBENCH"
    SLOTS=$cpus KEYS="$STEPS" QEMU_ARGS="-smp $cpus -drive file=$LOG.aarch64.$cpus.disk,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$A64_IMAGE" "$LOG.aarch64.$cpus" 240 > /dev/null 2>&1 &
done
wait

SUMMARY=$LOG.summary
: > "$SUMMARY.rows"
HEAD="| Step (median ns) |"
RULE="|---|"
for arch in x86_64 aarch64; do
    for cpus in 1 2; do
        T=$LOG.$arch.$cpus
        [ -f "$T" ] || fail "no log $T"
        tr -d '\r\f' < "$T" | sed "s/$(printf '\033')\\[2J$(printf '\033')\\[H//g" > "$T.text"
        grep -aq '^== end ==$' "$T.text" || fail "$T: the steps did not all run"
        grep -aEq 'ipcbench: (could not|no |a call failed|the channel|the two ways)|^trace: (this program was not|the handle is not|tracing is on)|KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$T.text" \
            && fail "$T: $(grep -aE 'ipcbench: (could not|no |a call|the channel)|^trace: (this|the handle|tracing)|PANIC|EXCEPTION|STOPPED' "$T.text" | head -1)"
        # The replying run (K251) is checked on its own, below; the
        # checks up to it read the log before it.
        sed -n '/^== replying ==$/,$p' "$T.text" > "$T.replying"
        sed '/^== replying ==$/q' "$T.text" > "$T.text.first"
        mv "$T.text.first" "$T.text"
        grep -aq '^ipcbench: a call and a send with a receive gave the same answers, 0 to 16 bytes, and the same refusals$' "$T.text" \
            || fail "$T: $(grep -a 'ipcbench: a call and a send' "$T.text" | head -1) (the fast way and the general one, K251)"
        # K251's step 2 and reply-and-receive: a message with a handle
        # straight to a waiting receiver and queued, and an answer by
        # channel_reply_receive and by a send and a receive, alike
        # (`ipcbench ways`, after the untraced calls).
        grep -aq '^ipcbench: a request with a handle to a server waiting in its receive and to one not yet, and an answer by channel_reply_receive and by a send and a receive, gave the same answers, 0 to 16 bytes and 4095 to 16384, and the same refusals, a cycle through another channel and a receiver that cannot take the handles among them$' "$T.text" \
            || fail "$T: $(grep -aE 'ipcbench: (a request with a handle|the two ways)' "$T.text" | head -1) (one copy with handles, and channel_reply_receive, K251)"
        # Twice: traced, then with tracing off (the second, after the line
        # `== untraced ==`) - what a trace point costs while on is not
        # what it costs while off.
        [ "$(grep -acE '^ipcbench: calls, 10 a tick: [0-9]+ round trips, median [0-9]+ ns, 99% [0-9]+ ns$' "$T.text")" -eq 2 ] || fail "$T: ipcbench did not make its calls twice"
        # A wait whose deadline is gone answers as a wait does
        # (portwait-1): a ready port its key, empty ones a time-out.
        [ "$(grep -acE '^ipcbench: with its deadline gone, a ready port gave its key, an empty one and an empty channel timed out$' "$T.text")" -eq 2 ] \
            || fail "$T: $(grep -a 'ipcbench: with its deadline gone' "$T.text" | head -1) (portwait-1)"
        grep -aEq '^ipcbench: a wait with its deadline gone, nothing ready: port_wait median [0-9]+ ns, object_wait_until median [0-9]+ ns, sleep_until median [0-9]+ ns \(100 at a time\)$' "$T.text" || fail "$T: the waits with their deadline gone were not timed"
        grep -aEq '^ipcbench: an empty system call \(process_id\), timed from the program: median [0-9]+ ns, 99% [0-9]+ ns \(100 at a time\)$' "$T.text" || fail "$T: no empty system call timed"
        seen=$(sed -n 's/^.*trace: round trips by channel_call: \([0-9]*\) seen, \([0-9]*\) taken apart (\([0-9]*\) events lost)$/\1 \2 \3/p' "$T.text")
        [ -n "$seen" ] || fail "$T: trace did not take round trips apart"
        set -- $seen
        # Events are lost in bursts - a program started, its file read
        # through fs, thousands of events in a tick - and a round trip
        # with one of its events lost is not taken apart, never taken
        # apart wrongly (`round_trip::take_apart`). So lost is no failure;
        # too few taken apart is.
        [ "$1" -ge 100 ] || fail "$T: trace saw only $1 round trips"
        # Most taken apart: the rest were queued (the server not yet
        # waiting) or cut by the span's ends.
        [ $(($2 * 2)) -ge "$1" ] || fail "$T: only $2 of $1 round trips taken apart"
        [ "$(grep -acE '^trace:   .* median +[0-9]+ ns, 99% +[0-9]+ ns$' "$T.text")" -eq 21 ] || fail "$T: not every step had its median"
        # That server answers with a send and a receive: none the other way
        # (`ipcbench ways`, whose calls do go to a server replying and
        # receiving, runs after this trace's span).
        grep -aq '^trace: of those taken apart, answered by channel_reply_receive: 0$' "$T.text" || fail "$T: $(grep -a 'trace: of those taken apart' "$T.text" | head -1) (the server sends and receives)"
        machine=$([ $arch = x86_64 ] && echo "PC (${TAAJ_ACCEL:-tcg}), $cpus CPU" || echo "AArch64 (emulated), $cpus CPU")
        HEAD="$HEAD $machine |"
        RULE="$RULE---|"
        sed -n 's/^trace:   \(.*[^ ]\) *median *\([0-9]*\) ns.*/\1|\2/p' "$T.text" > "$T.steps"
        untraced=$(sed -n '/^== untraced ==$/,$p' "$T.text")
        traced=$(sed '/^== untraced ==$/q' "$T.text")
        echo "$traced" | sed -n 's/^ipcbench: calls, 10 a tick: [0-9]* round trips, median \([0-9]*\) ns.*/the round trip, timed from the program (traced)|\1/p' >> "$T.steps"
        echo "$untraced" | sed -n 's/^ipcbench: calls, 10 a tick: [0-9]* round trips, median \([0-9]*\) ns.*/the round trip, timed from the program, not traced|\1/p' >> "$T.steps"
        echo "round trips taken apart, of those seen (events lost)|$2 of $1 ($3)" >> "$T.steps"
        echo "$traced" | sed -n 's/^ipcbench: an empty system call (process_id), timed from the program: median \([0-9]*\) ns.*/an empty system call (traced)|\1/p' >> "$T.steps"
        echo "$untraced" | sed -n 's/^ipcbench: an empty system call (process_id), timed from the program: median \([0-9]*\) ns.*/an empty system call, not traced|\1/p' >> "$T.steps"
        # The server answering with channel_reply_receive (K251): every
        # round trip taken apart that way, each step's median.
        R=$T.replying
        grep -aEq '^ipcbench: calls answered by channel_reply_receive, 10 a tick: [0-9]+ round trips, median [0-9]+ ns, 99% [0-9]+ ns$' "$R" || fail "$T: ipcbench did not make its calls to a server answering with channel_reply_receive"
        replied=$(sed -n 's/^.*trace: round trips by channel_call: \([0-9]*\) seen, \([0-9]*\) taken apart (\([0-9]*\) events lost)$/\1 \2 \3/p' "$R")
        [ -n "$replied" ] || fail "$T: trace did not take the replying server's round trips apart"
        set -- $seen $replied
        [ "$4" -ge 100 ] || fail "$T: trace saw only $4 round trips to the replying server"
        [ $(($5 * 2)) -ge "$4" ] || fail "$T: only $5 of $4 round trips to the replying server taken apart"
        grep -aq "^trace: of those taken apart, answered by channel_reply_receive: $5\$" "$R" || fail "$T: $(grep -a 'trace: of those taken apart' "$R" | head -1), of $5 (each by channel_reply_receive)"
        [ "$(grep -acE '^trace:   .* median +[0-9]+ ns, 99% +[0-9]+ ns$' "$R")" -eq 21 ] || fail "$T: not every step of the replying server's round trip had its median"
        sed -n 's/^trace:   \(.*[^ ]\) *median *\([0-9]*\) ns.*/\1, the server replying and receiving in one call|\2/p' "$R" >> "$T.steps"
        sed -n 's/^ipcbench: calls answered by channel_reply_receive, 10 a tick: [0-9]* round trips, median \([0-9]*\) ns.*/the round trip to the server replying and receiving in one call, timed from the program (traced)|\1/p' "$R" >> "$T.steps"
        echo "round trips to the server replying and receiving in one call taken apart, of those seen (events lost)|$5 of $4 ($6)" >> "$T.steps"
        set -- $seen
        echo "$untraced" | sed -n 's/^ipcbench: a wait with its deadline gone, nothing ready: port_wait median \([0-9]*\) ns, object_wait_until median \([0-9]*\) ns, sleep_until median \([0-9]*\) ns.*/port_wait, its deadline gone, not traced|\1\
object_wait_until, its deadline gone, not traced|\2\
sleep_until, its time gone, not traced|\3/p' >> "$T.steps"
    done
done
{
    echo "$HEAD"
    echo "$RULE"
    first=$LOG.x86_64.1.steps
    n=$(wc -l < "$first")
    i=1
    while [ "$i" -le "$n" ]; do
        name=$(sed -n "${i}p" "$first" | cut -d'|' -f1)
        row="| $name |"
        for arch in x86_64 aarch64; do
            for cpus in 1 2; do
                row="$row $(sed -n "${i}p" "$LOG.$arch.$cpus.steps" | cut -d'|' -f2) |"
            done
        done
        echo "$row"
        i=$((i + 1))
    done
} > "$SUMMARY"
cat "$SUMMARY"
echo "round trips taken apart: every step, on 1 and 2 CPUs, on both machines, and with the server answering by channel_reply_receive"
