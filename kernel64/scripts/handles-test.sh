#!/bin/sh
# handles-test.sh - the files lane's boot test, one boot for all of it:
#   - open files as handles (journal entry 115, J60 and J61): a
#     descriptor follows its file through a rename, outlives a removal
#     and a replacing rename, and is handed to a child as the file;
#   - a namespace per process (journal entry 118, J62): a directory
#     mounted at a path of the program's own, and handed to a child;
#   - names from a directory descriptor (journal entry 120, J63): the
#     *at calls, and a child given one directory as its whole tree;
#   - /tmp in memory (journal entry 126, J64): a second file service,
#     mounted at /tmp everywhere, and nothing of it on the disk;
#   - /dev (journal entry 127, J65): the devices' service, mounted at
#     /dev, and libc's /dev/stdin, /dev/stdout, /dev/stderr, /dev/tty;
#   - /proc (journal entry 188, J66): the kernel's numbers as files,
#     mounted at /proc, and libc's /proc/self, /proc/self/exe, /proc/self/fd.
#
#   usage: handles-test.sh ARCH IMAGE DISK LOG HANDLES NAMESPACE AT TMP DEV PROC
#
# HANDLES, NAMESPACE, AT, TMP, DEV and PROC are handles.c, namespace.c,
# at.c, tmp.c, dev.c and proc.c (next to this script) built for ARCH.
# One boot; TheTaaJ runs
#   with programs handles     "handles: N checks, all passed"
#   with programs namespace   "namespace: N checks, all passed"
#   with programs at          "at: N checks, all passed"
#   with programs tmptest     "tmp: N checks, all passed"
#   echo tmp-says-hello > /tmp/s, then with programs tmptest show
#   /tmp/s: the shell's /tmp is the programs'
#   with programs devtest     "dev: N checks, all passed"
#   echo dev-hidden > /dev/null: the shell's /dev, and nothing printed
#   with programs proctest    "proc: N checks, all passed"
#   cat /proc/uptime: the shell's /proc

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
HANDLES=$5
NAMESPACE=$6
AT=$7
TMP=$8
DEV=$9
PROC=${10}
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

rm -f "$DISK"
"$TFSTOOL" mkfs "$DISK" 1024 > /dev/null && truncate -s 16M "$DISK" || fail "cannot make the disk"
"$TFSTOOL" put "$DISK" handles "$HANDLES" > /dev/null || fail "cannot put handles on the disk"
"$TFSTOOL" put "$DISK" namespace "$NAMESPACE" > /dev/null || fail "cannot put namespace on the disk"
"$TFSTOOL" put "$DISK" at "$AT" > /dev/null || fail "cannot put at on the disk"
"$TFSTOOL" put "$DISK" tmptest "$TMP" > /dev/null || fail "cannot put tmptest on the disk"
"$TFSTOOL" put "$DISK" devtest "$DEV" > /dev/null || fail "cannot put devtest on the disk"
"$TFSTOOL" put "$DISK" proctest "$PROC" > /dev/null || fail "cannot put proctest on the disk"
# The shell's cat, for cat /proc/uptime: programs are on the disk, in
# /bin, since J55 - none of this disk's others is.
# From the Makefile, which knows where programs are built: a directory
# named here went on giving an old cat after hardfloat-1 moved them.
CAT=${CAT:?the path of the cat program, built for ARCH}
"$TFSTOOL" mkdir "$DISK" bin > /dev/null || fail "cannot make /bin on the disk"
"$TFSTOOL" put "$DISK" bin/cat "$CAT" > /dev/null || fail "cannot put cat on the disk"
# Its /bin signed, as a real disk's is (K106, k133-k106-1): the shell then
# checks each program against /bin/signed rather than nothing.
"$HERE/sign-disk.sh" "$DISK" || fail "cannot sign the disk"

steps="$(keys 'echo == checks ==') ret ~ $(keys 'with programs handles') ret ~~"
steps="$steps $(keys 'with programs namespace') ret ~~"
steps="$steps $(keys 'with programs at') ret ~~"
steps="$steps $(keys 'with programs tmptest') ret ~~"
steps="$steps $(keys 'echo tmp-says-hello > /tmp/s') ret ~ $(keys 'with programs tmptest show /tmp/s') ret ~~"
steps="$steps $(keys 'with programs devtest') ret ~~"
steps="$steps $(keys 'echo dev-hidden > /dev/null') ret ~ $(keys 'echo dev-after') ret ~"
steps="$steps $(keys 'with programs proctest') ret ~~"
steps="$steps $(keys 'echo == proc ==') ret ~ $(keys 'cat /proc/uptime') ret ~"
steps="$steps $(keys 'cat /proc/version') ret ~"
steps="$steps $(keys 'echo == end ==') ret ~ $(keys 'echo done') ret ~"
echo "Booting $ARCH to check open files as handles (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$steps" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 60
else
    DISK="$DISK" KEYS="$steps" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 60
fi
WORK=$LOG.clean
tr -d '\r' < "$LOG" > "$WORK"

grep -aq '^== end ==$' "$WORK" || fail "the steps did not all run"
grep -aE '^(handles|namespace|at|tmp|dev|proc): (failed|the sandboxed)' "$WORK" | head -20
# Every check(...) in each program but the function itself.
CHECKS=$(($(grep -c 'check(' "$HERE/handles.c") - 1))
grep -aq "^handles: $CHECKS checks, all passed$" "$WORK" || fail "the $CHECKS checks in handles.c did not all pass"
MOUNTS=$(($(grep -c 'check(' "$HERE/namespace.c") - 1))
grep -aq "^namespace: $MOUNTS checks, all passed$" "$WORK" || fail "the $MOUNTS checks in namespace.c did not all pass"
ATS=$(($(grep -c 'check(' "$HERE/at.c") - 1))
grep -aq "^at: $ATS checks, all passed$" "$WORK" || fail "the $ATS checks in at.c did not all pass"
TMPS=$(($(grep -c 'check(' "$HERE/tmp.c") - 1))
grep -aq "^tmp: $TMPS checks, all passed$" "$WORK" || fail "the $TMPS checks in tmp.c did not all pass"
# init's and proc's lines anywhere on a line (test-robust-1): init says
# what it started after starting the shell, whose prompt and the keys
# typed share AArch64's serial line ("ec" before "[init] started: ...",
# aarch64-pci-test.sh's round 4).
grep -aq '\[init\] started: .* fs tmp ' "$WORK" || fail "init did not start /tmp's file service"
grep -aq '^tmp-says-hello$' "$WORK" || fail "the shell's /tmp: tmptest show /tmp/s did not print what echo put there"
# /tmp is in memory: the disk has none of it, not even the directory.
"$TFSTOOL" ls "$DISK" tmp > /dev/null 2>&1 && fail "/tmp's files went to the disk"
DEVS=$(($(grep -c 'check(' "$HERE/dev.c") - 1))
grep -aq "^dev: $DEVS checks, all passed$" "$WORK" || fail "the $DEVS checks in dev.c did not all pass"
grep -aq '\[dev\] ready: full null random urandom zero$' "$WORK" || fail "init did not start /dev's service"
grep -aq '^dev: written to /dev/stdout$' "$WORK" || fail "what devtest wrote to /dev/stdout did not appear"
# The shell's > /dev/null: the line went nowhere, and the shell went on.
grep -aq '^dev-hidden$' "$WORK" && fail "echo dev-hidden > /dev/null printed it"
grep -aq '^dev-after$' "$WORK" || fail "the shell did not go on after > /dev/null"
PROCS=$(($(grep -c 'check(' "$HERE/proc.c") - 1))
grep -aq "^proc: $PROCS checks, all passed$" "$WORK" || fail "the $PROCS checks in proc.c did not all pass"
grep -aq '\[proc\] ready: ' "$WORK" || fail "init did not start /proc's service"
grep -aq '^proc: written to /proc/self/fd/1$' "$WORK" || fail "what proctest wrote to /proc/self/fd/1 did not appear"
# The shell's cat /proc/uptime: a line of two numbers, after the marker.
sed -n '/^== proc ==$/,$p' "$WORK" | grep -aqE '^[0-9]+\.[0-9][0-9] [0-9]+\.[0-9][0-9]$' || fail "the shell's cat /proc/uptime did not print two numbers"
# cat /proc/version (K227): the release and both commits - the Makefile
# gives them, so they are known here, not "unknown".
sed -n '/^== proc ==$/,$p' "$WORK" | grep -aqE "^TheTaaJ [0-9.]+ \(TheTaaJ [0-9a-f]{7,}, TheKernel [0-9a-f]{7,}, built [0-9]{4}-[0-9]{2}-[0-9]{2}\) $ARCH\$" || fail "the shell's cat /proc/version did not say the release, both commits, the day and $ARCH"
grep -aq 'not reached' "$WORK" && fail "$(grep -a 'not reached' "$WORK" | head -1)"
grep -a 'has not answered for' "$WORK" && fail "a service stopped answering during the test"
grep -aiE 'panicked at|kernel panic|page fault in kernel|CPU EXCEPTION' "$WORK" && fail "the kernel failed"
grep -a 'killed by the kernel' "$WORK" && fail "a program was killed by the kernel"
rm -f "$WORK"
echo "open files as handles ($ARCH): $CHECKS checks of descriptors through renames, removals and a child passed"
echo "a namespace per process ($ARCH): $MOUNTS checks of mounts, .., EXDEV, a read-only mount and a child passed"
echo "names from a directory ($ARCH): $ATS checks of the *at calls, a directory moved while open, and a child in a tree of its own passed"
echo "/tmp in memory ($ARCH): $TMPS checks, the shell's /tmp, and nothing of it on the disk"
echo "/dev ($ARCH): $DEVS checks of null, zero, full, random, urandom and the program's own, and the shell's > /dev/null"
echo "/proc ($ARCH): $PROCS checks of uptime, meminfo, cpuinfo, stat, PID/status, self, exe and fd, version, devices and cpuinfo's description (K227), and the shell's cat /proc/uptime and /proc/version"
