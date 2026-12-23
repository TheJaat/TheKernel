#!/bin/sh
# wakeparts-test.sh - a thread woken onto another CPU, taken apart
# (TheTaaJ K252): where the time goes from the waker's system call to the
# woken thread back in its program, on the CPU interrupted for it - onto
# a busy CPU (the woken thread takes it over) and onto an idle one. On a
# PC, under KVM where there is one, on 2 and 4 CPUs.
#
#   usage: wakeparts-test.sh ISO DISK LOG SCHEDBENCH
#
# DISK is a test disk (with `trace` and its manifest); each boot gets a
# copy with schedbench put on it. Each boot runs `trace -s 5 -e 0 -w` in
# the background and meanwhile `with programs schedbench split N`: 100
# wake-ups onto an idle CPU, then with every CPU busy 100 onto the
# waker's own and 100 onto another; then the split once more, untraced.
# This checks that the wakes ran, that trace saw them and took most of
# them apart step by step - never how fast: a busy host or an emulated
# CPU is slower, and that is not a failure. The numbers go to
# LOG.summary, a table for the journal, printed at the end.
set -u
ISO=$1
DISK=$2
LOG=$3
SCHEDBENCH=$4
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}

fail() {
    echo "FAIL: $1"
    exit 1
}
keys() { python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"; }

echo "Booting x86_64 on 2 and 4 CPUs to take wake-ups onto another CPU apart (logs: $LOG.*)..."
for cpus in 2 4; do
    # An earlier run's log must never be read for this one's.
    rm -f "$LOG.$cpus" "$LOG.$cpus.text" "$LOG.$cpus.out"
    cp "$DISK" "$LOG.$cpus.disk" && "$TFSTOOL" put "$LOG.$cpus.disk" schedbench "$SCHEDBENCH" > /dev/null || fail "cannot make $LOG.$cpus.disk"
    # ~~ waits up to 90 s for the line just entered; the split takes ~4 s.
    # Traced for 20 s, not 5: trace starts before schedbench is typed,
    # and on a loaded host its 5 s ran out before schedbench's busy
    # programs started (m4-all-1's first test64: 4 CPUs, "only 27 wakes
    # onto a busy CPU taken apart", trace's summary before schedbench's
    # first line).
    steps="$(keys 'trace -s 20 -e 0 -w &') ret ~ $(keys "with programs schedbench split $cpus") ret ~~ $(keys 'wait') ret ~~"
    steps="$steps $(keys 'echo == untraced ==') ret ~ $(keys "with programs schedbench split $cpus") ret ~~ $(keys 'echo == end ==') ret ~"
    DISK="$LOG.$cpus.disk" SMP=$cpus KEYS="$steps" "$HERE/qemu-boot.sh" "$ISO" "$LOG.$cpus" 90 > "$LOG.$cpus.out" 2>&1 &
done
wait

SUMMARY=$LOG.summary
HEAD="| Step (median ns) |"
RULE="|---|"
for cpus in 2 4; do
    T=$LOG.$cpus
    [ -s "$T" ] || fail "no log $T: $(tail -3 "$T.out" 2>/dev/null)"
    tr -d '\r\f' < "$T" | sed "s/$(printf '\033')\\[2J$(printf '\033')\\[H//g" > "$T.text"
    grep -aq '^== end ==$' "$T.text" || fail "$T: the steps did not all run"
    grep -aEq '^trace: (this program was not|the handle is not|tracing is on)|KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$T.text" \
        && fail "$T: $(grep -aE '^trace: (this|the handle|tracing)|PANIC|EXCEPTION|STOPPED' "$T.text" | head -1)"
    split='schedbench: wake split, [0-9]+ busy: same CPU median [0-9]+ us, worst [0-9]+ us; other CPU median [0-9]+ us, worst [0-9]+ us; other CPU, none busy: median [0-9]+ us, worst [0-9]+ us'
    [ "$(grep -acE "$split" "$T.text")" -eq 2 ] || fail "$T: schedbench did not make its wake split twice"
    seen=$(sed -n 's/^.*trace: wakes onto another CPU: \([0-9]*\) seen, \([0-9]*\) taken apart (\([0-9]*\) events lost)$/\1 \2 \3/p' "$T.text")
    [ -n "$seen" ] || fail "$T: trace did not take wakes apart"
    set -- $seen
    # 200 wakes onto another CPU (100 idle, 100 busy), and the busy
    # programs' own. One with an event lost is not taken apart, never
    # taken apart wrongly (`cross_wake::take_apart`): lost is no failure,
    # too few taken apart is.
    [ "$2" -ge 100 ] || fail "$T: trace took only $2 of $1 wakes apart"
    busy=$(sed -n 's/^trace: onto a busy CPU: \([0-9]*\)$/\1/p' "$T.text")
    idle=$(sed -n 's/^trace: onto an idle CPU: \([0-9]*\)$/\1/p' "$T.text")
    [ "${busy:-0}" -ge 50 ] || fail "$T: only ${busy:-0} wakes onto a busy CPU taken apart"
    [ "${idle:-0}" -ge 50 ] || fail "$T: only ${idle:-0} wakes onto an idle CPU taken apart"
    [ "$(grep -acE '^trace:   .* median +[0-9]+ ns, 99% +[0-9]+ ns$' "$T.text")" -eq 14 ] || fail "$T: not every step had its median, busy and idle"
    HEAD="$HEAD busy, $cpus CPUs | idle, $cpus CPUs |"
    RULE="$RULE---|---|"
    # The busy table's steps, then the idle one's.
    sed -n '/^trace: onto a busy CPU/,/^trace: onto an idle CPU/s/^trace:   \(.*[^ ]\) *median *\([0-9]*\) ns.*/\1|\2/p' "$T.text" > "$T.busy"
    sed -n '/^trace: onto an idle CPU/,$s/^trace:   \(.*[^ ]\) *median *\([0-9]*\) ns.*/\1|\2/p' "$T.text" > "$T.idle"
    traced=$(sed '/^== untraced ==$/q' "$T.text" | grep -aEo "$split" | head -1)
    untraced=$(sed -n '/^== untraced ==$/,$p' "$T.text" | grep -aEo "$split" | head -1)
    other() { echo "$1" | sed -n 's/.*other CPU median \([0-9]*\) us.*/\1/p'; }
    none() { echo "$1" | sed -n 's/.*none busy: median \([0-9]*\) us.*/\1/p'; }
    echo "schedbench's wake, timed from the program (traced), us|$(other "$traced")" >> "$T.busy"
    echo "schedbench's wake, timed from the program (traced), us|$(none "$traced")" >> "$T.idle"
    echo "schedbench's wake, not traced, us|$(other "$untraced")" >> "$T.busy"
    echo "schedbench's wake, not traced, us|$(none "$untraced")" >> "$T.idle"
    echo "wakes taken apart|$busy" >> "$T.busy"
    echo "wakes taken apart|$idle" >> "$T.idle"
done
{
    echo "$HEAD"
    echo "$RULE"
    first=$LOG.2.busy
    n=$(wc -l < "$first")
    i=1
    while [ "$i" -le "$n" ]; do
        row="| $(sed -n "${i}p" "$first" | cut -d'|' -f1) |"
        for cpus in 2 4; do
            row="$row $(sed -n "${i}p" "$LOG.$cpus.busy" | cut -d'|' -f2) | $(sed -n "${i}p" "$LOG.$cpus.idle" | cut -d'|' -f2) |"
        done
        echo "$row"
        i=$((i + 1))
    done
} > "$SUMMARY"
cat "$SUMMARY"
echo "wakes onto another CPU taken apart: every step, onto busy and idle CPUs, on 2 and 4 CPUs"
