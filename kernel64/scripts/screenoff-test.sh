#!/bin/sh
# screenoff-test.sh ISO DISK LOG - the screen-off time kept (K244,
# settings-kept-1): the display reads `desktop.screen-off` from settingsd
# at its start, watches it, and writes it when a window sets the time.
#
#   boot 1: nothing kept - the default (10 minutes) said; a kept value
#           that is no number of minutes refused, the time left as it
#           is; one that is, taken; then `display blank 3` - kept;
#   boot 2: the same disk: the display starts with 3 minutes; then
#           "4 lock" read, "4 later" refused, and `display blank 5`
#           keeps the lock word (lock-blank-1).
set -u
ISO=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)

fail() {
    echo "FAIL: $1 (logs: $LOG.1, $LOG.2)"
    exit 1
}
text() { tr -d '\r\f' < "$1"; }
has() { text "$1" | grep -aEq "$2" || fail "$3"; }
keys() { python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"; }

[ -f "$DISK" ] || fail "no test disk at $DISK"

echo "Booting with nothing kept, then the time set three ways (log: $LOG.1)..."
STEPS="see~~:the,screen-off,time:,none,kept ~ $(keys 'setting set desktop.screen-off ten') ret see:refused ~ $(keys 'setting set desktop.screen-off 7') ret see:says,7 ~ $(keys 'display blank 3') ret see:desktop.screen-off=3 ~ $(keys 'poweroff') ret"
DISK=$DISK KEYS="$STEPS" "$HERE/qemu-boot.sh" "$ISO" "$LOG.1" 180 > /dev/null 2> "$LOG.1.err"
has "$LOG.1" '^\[display\] the screen-off time: none kept - 10 minutes$' "the display did not read desktop.screen-off, or none kept was not the default"
has "$LOG.1" '^\[display\] the screen-off time: "desktop\.screen-off=ten" refused \(NotMinutes\): kept as it is$' "a kept value that is no number was not refused"
has "$LOG.1" '^\[display\] the screen-off time: desktop\.screen-off says 7$' "a change of desktop.screen-off was not taken"
has "$LOG.1" '^\[display\] the screen goes off after 7 minutes without a key or the pointer$' "the changed time was not set"
has "$LOG.1" '^display: the screen goes off after 3 minutes idle$' "display blank 3 was not answered"
has "$LOG.1" '^\[settings\] desktop\.screen-off=3$' "the time display blank set was not kept in settingsd"

echo "Booting again with the same disk: the time lasts (log: $LOG.2)..."
STEPS="see~~:desktop.screen-off,says ~ $(keys 'setting set desktop.screen-off "4 lock"') ret see:says,4,lock ~ $(keys 'setting set desktop.screen-off "4 later"') ret see:refused ~ $(keys 'display blank 5') ret see:desktop.screen-off=5,lock ~ $(keys 'poweroff') ret"
DISK=$DISK KEYS="$STEPS" "$HERE/qemu-boot.sh" "$ISO" "$LOG.2" 180 > /dev/null 2> "$LOG.2.err"
has "$LOG.2" '^\[display\] the screen-off time: desktop\.screen-off says 3$' "the time kept in boot 1 was not read at this start"
has "$LOG.2" '^\[display\] the screen goes off after 3 minutes without a key or the pointer$' "the kept time was not set"
# lock-blank-1: "MINUTES lock" read, a word that is not "lock" refused,
# and `display blank` changing the minutes keeps the lock word.
has "$LOG.2" '^\[display\] the screen-off time: desktop\.screen-off says 4 lock$' "desktop.screen-off=4 lock was not read"
has "$LOG.2" '^\[display\] the screen-off time: "desktop\.screen-off=4 later" refused \(NotLock\): kept as it is$' "a word that is not lock was not refused"
has "$LOG.2" '^\[settings\] desktop\.screen-off=5 lock$' "display blank 5 did not keep the lock word"

echo "screenoff-test: the screen-off time read untrusted, watched, and kept across a boot"
