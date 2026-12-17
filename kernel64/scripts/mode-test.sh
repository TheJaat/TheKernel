#!/bin/sh
# mode-test.sh - the screen's mode changed (K217): QEMU's standard VGA,
# its driver `bochs`, and the `mode` program.
#
#   usage: mode-test.sh ISO DISK LOG
#
# One PC with the standard VGA. The firmware's 1024x768 is kept at boot.
# `mode` lists the modes; `mode 800x600` sets that one - the driver
# gives init the new screen, init starts the display and the terminal
# again on it, and the screen saved is 800x600; `mode 1280x800` the
# same, bigger than the firmware's screen (the whole video memory is
# the new framebuffer); a mode it cannot have is refused and nothing
# changes; and the shell answers on the last screen.

set -u
ISO=$1
DISK=$2
LOG=$3
HERE=$(dirname "$0")

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

said() {
    grep -aEq "$1" "$LOG" || fail "$2"
}

keys() {
    echo "$1" | sed -e 's/ /_/g' -e 's/./& /g' -e 's/_/spc/g'
}

# (A see: is the exact text, its commas spaces: the first version's
# "see:[display],painted,800x600" was never seen, and each step
# waited its ten seconds instead of the screen.)
STEPS="$(keys 'mode') ret see:[bochs],asked,for,the,modes \
$(keys 'mode 800x600') ret see:painted,the,800x600,screen !screendump,$LOG.800.ppm \
$(keys 'mode 1280x800') ret see:painted,the,1280x800,screen !screendump,$LOG.1280.ppm \
$(keys 'mode 801x600') ret see:801x600:,refused \
$(keys 'echo still here') ret see:still,here"
echo "Booting a PC with QEMU's standard VGA, its mode changed twice (log: $LOG)..."
DISK="$DISK" SMP=1 KEYS="$STEPS" "$HERE/qemu-boot.sh" "$ISO" "$LOG" 90

said '\[bochs\] QEMU.s VGA, 16 MiB: the firmware.s 1024x768 kept until another is asked' "the driver did not start on the VGA, or not in the firmware's mode"
# Its video memory (BAR 0, prefetchable) mapped for it write-combining,
# as the firmware's framebuffer is: uncached, a screen drawn after a
# mode change would be a bus write a pixel on a real PC (K283). The
# pictures below show it is drawn right that way too.
said '\[pci\] 00:0?2\.0: BAR 0, 16 MiB of video memory, for its driver write-combining \(K283\)' "the VGA's video memory was not handed over write-combining"
said '\[bochs\] asked for the modes: 1024x768 640x480 800x600 1280x720 1280x800' "the modes were not listed, the current first"
said '\[bochs\] the screen is now 800x600' "800x600 was not set"
said '\[init\] the screen is now 800x600: the display and the terminal start again on it' "init did not take the 800x600 screen"
said '\[display\] painted the 800x600 screen' "the display did not start again on the 800x600 screen"
said '\[display\] painted the 1280x800 screen' "the display did not start again on the 1280x800 screen"
said '\[bochs\] asked for 801x600: refused - not a size it takes' "801x600 was not refused"
said '\[shell\] ran "echo still here"' "the shell did not answer after the changes"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|has not answered for|giving up on' "$LOG" && fail "something failed while the mode changed"
for size in 800x600 1280x800; do
    file="$LOG.${size%x*}.ppm"
    [ -s "$file" ] || fail "no picture of the $size screen"
    python3 -I -c '
import sys
data = open(sys.argv[1], "rb").read()
magic, size, depth, pixels = data.split(b"\n", 3)
want = tuple(map(int, sys.argv[2].split("x")))
got = tuple(map(int, size.split()))
assert got == want, "the screen is %dx%d, not %dx%d" % (got + want)
# The desktop painted: many colours, not the one of a blank screen or
# the firmware black. (Not the top rows alone: at 1280x800 the bar
# there is one colour for its first 16 rows - the first check failed
# on a screen that was right.)
colours = set(pixels[i:i + 3] for i in range(0, len(pixels), 21))
assert len(colours) > 8, "only %d colours: nothing painted" % len(colours)
' "$file" "$size" || fail "the $size screen is not what was set"
done
echo "mode: 1024x768 at boot, then 800x600, then 1280x800; 801x600 refused"
