#!/bin/sh
# compose-bench.sh - the composition benchmark (k229-measure-1, K229's
# step 2): what drawing the screen in software costs at 1024x768,
# 1920x1080 and 2560x1440 - the baseline every step of the screen drawn
# by the GPU is compared with (docs/design/k229-gpu-screen.md).
# MaK-WSL's (the desktop lane); apart from deskbench-test.sh (K114),
# whose lines other items add to.
#
#   usage: compose-bench.sh IMAGE DISK LOG
#
# One boot a screen (LOG.NAME), each on 2 CPUs - the display composes
# on one, and a virtio GPU's driver uploads on the other at the same
# time, as it would beside a busy desktop:
#
#   counter & counter & edit &     three windows beside the terminal
#   Alt+Tab                        the focus back to the terminal (1),
#                                  on top of the others
#   display bench compose          each frame timed (Server::compose_bench):
#                                  the whole screen, the back buffer to the
#                                  screen alone, a line of the terminal, its
#                                  whole content, the terminal dragged - the
#                                  windows solid, then translucent (199);
#                                  then the start menu opened 40 times, the
#                                  press and each fade frame timed (look-2)
#
# The screens (COMPOSE_BOOTS, a list of these names; all if not set):
#   vga-1024   QEMU's standard VGA (the loader's mode; gfx-bochs-1's card),
#   vga-1920   its EDID saying 1024x768, 1920x1080 or 2560x1440.
#   vga-2560   2560x1440 and up are doubled (K124): a 2560x1440 screen
#              composes a 1280x720 desktop and presents it 2x2. (5120x2880,
#              whose desktop would be 2560x1440, is not offered: the loader
#              finds no such mode and keeps 1024x768.)
#   gpu-1024   a virtio GPU of that size alone (virtio-gpu 2D: the driver
#   gpu-1920   reports after each part what TRANSFER_TO_HOST_2D and
#   gpu-2560   RESOURCE_FLUSH cost it)
#
# COMPOSE_WINDOWS (look-1): how many windows in all, 4 if not set - more
# are more counters, opened before edit (10: look-1's budget of a 1080p
# frame with ten shadowed windows).
#
# TAAJ_ACCEL (from the Makefile) says KVM or TCG; `make
# composebench64-test TAAJ_ACCEL=tcg COMPOSE_BOOTS=vga-1920` is the
# emulated run The-Jat's machines can compare with.
#
# The test checks each part was measured and printed, not how fast (a
# benchmark that fails on a slow host is a flaky test, entry 105). The
# numbers are printed here and go in the journal (k229-measure-1).

set -u
IMAGE=$1
DISK=$2
LOG=$3
HERE=$(dirname "$0")

fail() {
    echo "FAIL: $1 (log: $2)"
    exit 1
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1" "$LOG"
}

BOOTS=${COMPOSE_BOOTS:-vga-1024 vga-1920 vga-2560 gpu-1024 gpu-1920 gpu-2560}
WINDOWS=${COMPOSE_WINDOWS:-4}
case $WINDOWS in
    [4-9]|1[0-9]) ;;
    *) fail "COMPOSE_WINDOWS is 4 to 19, not $WINDOWS" "$LOG" ;;
esac
opens="counter & counter &"
n=4
while [ "$n" -lt "$WINDOWS" ]; do
    opens="$opens counter &"
    n=$((n + 1))
done
steps="$(keys "$opens edit &") ret see:window,$WINDOWS, alt-tab ~"
# Up to 270 s for the bench (three waits of 90): under TCG a translucent
# 1920x1080 frame takes tens of milliseconds, and there are ~1,800 frames.
# And a fourth (look-2): the start menu opened 40 times after, each
# fade's frames a tick apart - ~5 s under KVM, more under TCG.
steps="$steps $(keys 'display bench compose') ret see~~:compose-bench:,done see~~:compose-bench:,done see~~:compose-bench:,done see~~:compose-bench:,done ~"

for boot in $BOOTS; do
    size=${boot#*-}
    case $size in
        1024) width=1024 height=768 ;;
        1920) width=1920 height=1080 ;;
        2560) width=2560 height=1440 ;;
        *) fail "no screen named $boot" "$LOG" ;;
    esac
    case $boot in
        vga-*) args="-vga none -device VGA,edid=on,xres=$width,yres=$height,vgamem_mb=64" ;;
        gpu-*) args="-vga none -device virtio-gpu-pci,xres=$width,yres=$height" ;;
        *) fail "no screen named $boot" "$LOG" ;;
    esac
    log="$LOG.$boot"
    # A virtio GPU's 2560x1440 is doubled by hand (desktop-k232-2): its
    # scale is its dpi's now, and QEMU's EDID says 100 - 1. Doubled as
    # before, its numbers stay comparable with the earlier runs'.
    boot_steps=$steps
    [ "$boot" = gpu-2560 ] && boot_steps="$(keys 'display scale 2 0') ret see:output,0:,scale,2 $steps"
    cp "$DISK" "$log.disk" || fail "cannot copy the disk" "$log"
    echo "Booting x86_64 (${TAAJ_ACCEL:-tcg}) with a ${width}x$height screen, $boot, for the composition benchmark (log: $log)..."
    DISK="$log.disk" SMP=2 KEYS="$boot_steps" QEMU_ARGS="$args" "$HERE/qemu-boot.sh" "$IMAGE" "$log" 600
    rm -f "$log.disk"

    grep -aEq "\\[display\\] compose-bench: a ${width}x$height screen, the desktop [0-9]+x[0-9]+ \\(each pixel [0-9]x[0-9]\\), $WINDOWS windows" "$log" \
        || fail "$boot: the bench did not run on a ${width}x$height screen with $WINDOWS windows" "$log"
    for part in 'solid, the whole screen' 'the back buffer to the screen alone' 'solid, a line of the terminal' \
        "solid, the terminal's content" 'solid, the terminal dragged a pixel a frame' 'translucent, the whole screen' \
        'translucent, a line of the terminal' "translucent, the terminal's content" 'translucent, the terminal dragged a pixel a frame'; do
        grep -aEq "\\[display\\] compose-bench: $part.*: least [0-9]+ us, median [0-9]+ us, p99 [0-9]+ us \\([0-9]+ frames\\)" "$log" \
            || fail "$boot: the bench did not time: $part" "$log"
    done
    # The start menu's fade (look-2): its opening frame, with nothing
    # under it changed and after a change, and its later frames.
    for part in "opening frame \\([0-9]+x[0-9]+\\), nothing under it changed" 'opening frame, what is under it changed' 'later frames' 'press, before its first frame'; do
        grep -aEq "\\[display\\] compose-bench: the (frosted|solid) menu's $part: least [0-9]+ us, median [0-9]+ us, p99 [0-9]+ us \\([0-9]+ frames\\)" "$log" \
            || fail "$boot: the bench did not time the menu's $part" "$log"
    done
    grep -aq '\[display\] compose-bench: done' "$log" || fail "$boot: the bench did not end" "$log"
    # The doubling by hand taken (k234-k232-rest-1: first booted then):
    # QEMU's 100 dpi made it 1, `display scale 2 0` 2 - the bench's
    # desktop 1280x720, each pixel 2x2, as in the runs before the dpi.
    if [ "$boot" = gpu-2560 ]; then
        grep -aEq '\[display\] output 0: 2560x1440, [0-9]+x[0-9]+ mm, 100 dpi: scale 1' "$log" || fail "$boot: the 2560x1440 output of QEMU's 100 dpi was not at scale 1 first" "$log"
        grep -aEq '\[display\] compose-bench: a 2560x1440 screen, the desktop 1280x720 \(each pixel 2x2\)' "$log" || fail "$boot: the bench's desktop was not the screen doubled by hand" "$log"
    fi
    if [ "${boot%%-*}" = gpu ]; then
        for part in 10 11 12 13 14 15 16 17 18; do
            grep -aEq "\\[gpu\\] bench part $part: [0-9]+ batches" "$log" \
                || fail "$boot: the GPU's driver did not report part $part" "$log"
        done
        grep -a 'a flush failed' "$log" && fail "$boot: a flush failed" "$log"
    fi
    grep -a 'has not answered for' "$log" && fail "$boot: a service stopped answering" "$log"

    echo "  $boot (${TAAJ_ACCEL:-tcg}):"
    grep -aoE '\[display\] compose-bench: .*' "$log" | grep -v ': done' | sed 's/^\[display\] compose-bench: /    /'
    grep -aoE '\[gpu\] bench part 1[0-8]: .*' "$log" | sed 's/^\[gpu\] /    gpu: /'
done
exit 0
