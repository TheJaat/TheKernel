#!/bin/sh
# log-test.sh - the system log (TheTaaJ K136): what the kernel and the
# programs write to the debug log, kept by logd in /var/log/system.log with
# the time, the writer and a level, read with `log`, and still there
# after the machine is switched off and started again.
#
#   usage: log-test.sh ARCH ISO DISK LOG
#
# ARCH: x86_64 or aarch64 (K168; the disk on virtio-mmio there). Two
# boots of one machine on one disk (a test disk, make-test-disk). The
# kernel's self-test runs `hello` twice at every boot, before init and
# logd start: its lines show the ring keeps what came before the log
# service, and each boot adds two.
#   first   log -s hello; log -s kernel -n 2; poweroff - the services
#           stopped, fs's last writes on the disk;
#   second  log -a -s logd (both boots' start lines); log -b -s logd
#           (this boot's only); log -a -s hello (both boots' hellos).

set -u
ARCH=$1
ISO=$2
DISK=$3
LOG=$4
HERE=$(cd "$(dirname "$0")" && pwd)

fail() {
    echo "FAIL: $1"
    exit 1
}
text() { tr -d '\r' < "$1"; }
has() { # has LOG PATTERN WHY
    text "$1" | grep -aEq "$2" || fail "$1: $3"
}
count() { text "$1" | grep -acE "$2"; }
keys() { python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"; }

[ -f "$DISK" ] || fail "no test disk at $DISK"
echo "Booting $ARCH twice on one disk for the system log (logs: $LOG.first, $LOG.second)..."
# A line in the file: its date, the writer, the level, the text.
# ("early boot" before the kernel's clock runs.)
LINE='^(20[0-9][0-9]-[0-9][0-9]-[0-9][0-9] [0-9][0-9]:[0-9][0-9]:[0-9][0-9]\.[0-9]{3}|early boot {13}) '
HELLO="${LINE}hello +info +\[hello\] hello from user mode!"

# boot LOG LIMIT STEPS: one boot of the machine on the disk, two CPUs.
boot() {
    if [ "$ARCH" = aarch64 ]; then
        KEYS="$3" SLOTS=2 QEMU_ARGS="-smp 2 -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
            "$HERE/aarch64-boot.sh" "$ISO" "$1" "$2" > /dev/null 2> "$1.err"
    else
        DISK=$DISK KEYS="$3" SMP=2 "$HERE/qemu-boot.sh" "$ISO" "$1" "$2" > /dev/null 2> "$1.err"
    fi
}
# Each boot's first key waits for logd to say the system log is on the
# disk: typed before, on a loaded host, `log` found no file yet - logd
# writes the crash reports first, in the same pass (the night test of
# 2026-12-04, aarch64-log-test, twice).
KEPT='see~~:[logd],the,system,log,is,on,the,disk:'
boot "$LOG.first" 60 "$KEPT $(keys 'log -s hello') ret ~ $(keys 'log -s kernel -n 2') ret ~ $(keys 'ls /var/log/crashes') ret ~ \
$(keys 'log -s peek -n 20') ret ~ $(keys 'cat /var/log/crashes/latest') ret ~ $(keys 'poweroff') ret"
has "$LOG.first" '^\[kernel\] system log: 256 KiB ring, handed to init$' "the kernel did not hand the system log to init"
has "$LOG.first" '^\[init\] started: .* logd' "init did not start logd"
[ "$(count "$LOG.first" "$HELLO")" -eq 2 ] || fail "$LOG.first: log -s hello did not show the self-test's two hellos, with their time, name and level"
[ "$(count "$LOG.first" "${LINE}kernel +[a-z]+ ")" -ge 2 ] || fail "$LOG.first: log -s kernel -n 2 did not show two of the kernel's lines"
text "$LOG.first" | grep -aE "$LINE" | grep -avE "${LINE}(hello|kernel|peek) +" && fail "$LOG.first: log -s showed another writer's lines"
# Crash reports (K138): the self-test's programs that break rules on
# purpose (peek reads the kernel's code, twice a boot) - a file each,
# in the log as errors, and the newest as `latest` with its last lines.
[ "$(count "$LOG.first" '^ +[0-9]+  20[0-9-]+-[0-9]{6}-peek-[0-9]+$')" -eq 2 ] || fail "$LOG.first: ls /var/log/crashes did not list peek's two reports"
has "$LOG.first" "${LINE}peek +error +crash report: peek \(pid [0-9]+\)$" "log -s peek did not show its crash report"
# Not allowed, or - with separate tables for programs (K94, on with QEMU's
# own PC CPU) - nothing there: the kernel is not in peek's tables at all.
# Each CPU says it in its own words: a page fault and rip on the PC, a
# data abort and pc on AArch64 - where separate tables (K94's AArch64
# half, `KERNEL64_FEATURES=separate-tables`) make it "not mapped".
if [ "$ARCH" = aarch64 ]; then
    has "$LOG.first" "${LINE}peek +error +broke a rule: data abort in a program at 0x[0-9a-f]+: user read at 0xffffffff80100000: (protection violation|page not present|not mapped)" "peek's report did not say what it did"
    has "$LOG.first" "${LINE}peek +error +     pc 0x[0-9a-f]{16} +sp 0x[0-9a-f]{16}" "peek's report did not give its registers"
else
    has "$LOG.first" "${LINE}peek +error +broke a rule: page fault at 0x[0-9a-f]+, reading 0xffffffff80100000: (not allowed|nothing there)$" "peek's report did not say what it did"
    has "$LOG.first" "${LINE}peek +error +    rip 0x[0-9a-f]{16} +rsp 0x[0-9a-f]{16}" "peek's report did not give its registers"
fi
# Its program's code: wherever K25 put it - a random place, every run.
has "$LOG.first" "${LINE}peek +error +   0x[0-9a-f]+-0x[0-9a-f]+ r-x its program$" "peek's report did not give its memory"
# A report longer than one of the ring's records (AArch64's, with its
# 31 registers) is one report, its lines whole - not two with a header
# between the halves of a line, the file written over by its second half.
has "$LOG.first" "${LINE}peek +error +stack at 0x[0-9a-f]+: words that point into its code" "peek's report did not have its stack's line whole"
[ "$(text "$LOG.first" | grep -acE "${LINE}peek +error +crash report: peek")" -le 1 ] || fail "$LOG.first: one crash report shown as more than one"
has "$LOG.first" '^crash report: [a-z]+ \(pid [0-9]+\), 20[0-9-]+ [0-9:.]+$' "cat /var/log/crashes/latest did not show a report"
has "$LOG.first" '^broke a rule: ' "the latest report's file did not begin with what the program did"
has "$LOG.first" '^the last lines it printed \([0-9]+\):$' "the latest report did not have the program's last lines"
has "$LOG.first" '^\[init\] stopped logd' "init did not stop logd when switching off"
text "$LOG.first" | grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED|\[logd\] (could not|no system)' && fail "$LOG.first: something failed"

boot "$LOG.second" 40 "$KEPT $(keys 'log -a -s logd') ret ~ $(keys 'log -b -s logd') ret ~ $(keys 'log -a -s hello') ret ~"
[ "$(count "$LOG.second" "${LINE}logd +info +--- the system started ---$")" -eq 3 ] \
    || fail "$LOG.second: log -a -s logd did not show both boots' start, and log -b this one's only (the first boot's log not kept?)"
[ "$(count "$LOG.second" "$HELLO")" -eq 4 ] || fail "$LOG.second: log -a -s hello did not show both boots' two hellos"
text "$LOG.second" | grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED|\[logd\] (could not|no system)' && fail "$LOG.second: something failed"
echo "the system log: hello's line with its time, name and level; log -s, -n, -a, -b; kept across a switch-off"
