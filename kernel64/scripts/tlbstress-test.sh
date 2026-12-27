#!/bin/sh
# tlbstress-test.sh - no stale translation outlives a page given back
# while its process was off a CPU (K252, k252-rest-1; K71's tags).
#
#   usage: tlbstress-test.sh IMAGE DISK LOG TLBSTRESS
#
# TLBSTRESS is tlbstress.c (next to this script) built for x86_64. One
# boot on 4 CPUs (TLBSTRESS_CPUS: another count), running
# `tlbstress 6 1500`: six processes, each a mapper and three readers,
# 1500 rounds of a page taken away, unmapped, mapped again and read, and
# four processes that only yield - 28 threads on 4 CPUs, so that a CPU
# is most often running another process when a page it read goes.
#
# Run it on a CPU model with PCIDs (`TAAJ_CPU=host`, or max) - the tags
# are what keeps a translation across switches; on QEMU's usual CPU the
# kernel has none (and keeps its tables from programs: K94), and every
# switch forgets, which it checks too. The make target's
# TLBSTRESS_OPTIONS=pcid=off boots it with them turned off on a CPU that
# has them.

set -u
IMAGE=$1
DISK=$2
LOG=$3
TLBSTRESS=$4
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
CPUS=${TLBSTRESS_CPUS:-4}

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}
keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

rm -f "$DISK"
"$TFSTOOL" mkfs "$DISK" 4096 > /dev/null && truncate -s 16M "$DISK" || fail "cannot make the disk"
"$TFSTOOL" put "$DISK" tlbstress "$TLBSTRESS" > /dev/null || fail "cannot put tlbstress on the disk"

steps="$(keys 'echo == stress ==') ret ~ $(keys 'with programs tlbstress 6 1500') ret ~~ ~~ ~~"
steps="$steps $(keys 'echo == end ==') ret ~"
echo "Booting x86_64 with $CPUS CPUs for the TLB stress (log: $LOG)..."
DISK="$DISK" SMP=$CPUS KEYS="$steps" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 60

tr -d '\r' < "$LOG" > "$LOG.text"
T=$LOG.text
grep -aq '^== end ==$' "$T" || fail "the steps did not all run"
grep -aiE 'panicked at|kernel panic|page fault in kernel|CPU EXCEPTION' "$T" && fail "the kernel failed"
grep -a 'tlbstress: STALE' "$T" | head -3
grep -aEq '^tlbstress: 6 processes x 3 readers x 1500 rounds: 0 stale reads' "$T" \
    || fail "a stale translation, or a process that did not end cleanly: $(grep -a '^tlbstress: ' "$T" | grep -av 'process [0-9]*:' | head -2)"
[ "$(grep -acE '^tlbstress: process [0-9]+: 1500 rounds, [0-9]+ at the address just given up, [0-9]+ reads, 0 stale' "$T")" -eq 6 ] \
    || fail "not every process reported 1500 clean rounds"
# The case the test is for must have happened: pages back at the address
# just given up (else no translation could be stale), in most rounds.
same=$(sed -n 's/^tlbstress: process [0-9]*: 1500 rounds, \([0-9]*\) at the address.*/\1/p' "$T" | awk '{s += $1} END {print s + 0}')
[ "$same" -ge 4500 ] || fail "only $same of 9000 pages came back at the address just given up: the stale case was hardly tried"
tags=$(grep -a '^\[memory\] PCIDs on' "$T" > /dev/null && echo "PCIDs on" || echo "no PCIDs")
grep -aq '^\[memory\] PCIDs off (pcid=off)' "$T" && tags="PCIDs off by pcid=off"
grep -a '^tlbstress: ' "$T" | grep -av 'process [0-9]*:'
grep -a '^tlbstress: process' "$T"
echo "the TLB stress ($tags, $CPUS CPUs): 6 processes x 3 readers x 1500 rounds, $same of 9000 pages back at the address just given up, no stale read"
