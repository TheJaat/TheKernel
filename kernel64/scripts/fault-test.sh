#!/bin/sh
# fault-test.sh - builds the kernel once per fault-* feature, boots each
# build headless, and checks the fault was caught and reported correctly.
#
#   usage: fault-test.sh STAGE1_BIN STAGE2_BIN BUILD_DIR [test...]
#
# make test64 runs each test as a part of its own, in parallel
# (fault64-page-test, ...; TheTaaJ's journal entry on splitting the long
# parts): each has its own cargo target directory, ISO and log.
#
# A protection that silently fails to fault is exactly the kind of bug
# nothing else would notice, so each one gets a boot of its own.

set -eu
# TheTaaJ's own ISO writer (J24, tools/mkiso): MKISO from the Makefile.
MKISO=${MKISO:-$(cd "$(dirname "$0")/../../.." && pwd)/tools/mkiso/target/release/mkiso}

STAGE1=$1
STAGE2=$2
BUILD=$3
shift 3
TESTS=${*:-page page-20 double rodata nx stack thread-stack init smep smap}

HERE=$(cd "$(dirname "$0")/.." && pwd)

# A test is a fault-* feature, and after an @ or a last "-" how many
# CPUs to boot with (otherwise qemu-boot.sh's 4). page-20 (or page@20): the page fault with 20 CPUs, 4
# more than the kernel uses - which the firmware keeps parked, and which
# the NMI that stops the other CPUs must not reach: it was a triple
# fault, and nothing of the report got out (journal entry 119).
#
# What each test must print. grep -E patterns.
expected() {
    case $1 in
        page)   echo "kernel read at 0x4000000000: page not present" ;;
        double) echo "CPU EXCEPTION 8: double fault" ;;
        rodata) echo "kernel write at 0x[0-9a-f]+: protection violation" ;;
        nx)     echo "kernel instruction fetch at 0x[0-9a-f]+: protection violation" ;;
        stack)  echo "kernel stack overflow" ;;
        thread-stack) echo "kernel stack overflow \\(hit the guard page at 0xffffd8" ;;
        init)   echo "THE SYSTEM HAS STOPPED: init exited with code 42" ;;
        smep)   echo "kernel instruction fetch at 0x1000000000: protection violation" ;;
        smap)   echo "kernel read at 0x1000000000: protection violation" ;;
        *)      echo "unknown fault test '$1'" >&2; exit 2 ;;
    esac
}

failed=0
for test in $TESTS; do
    name=$(echo "$test" | tr @ -)
    feature=$name
    cpus=
    case $name in
        *-[0-9]|*-[0-9][0-9]) feature=${name%-*}; cpus=${name##*-} ;;
    esac
    pattern=$(expected "$feature")
    # Separate, so builds don't evict each other - and one per test, not
    # per feature: page and page-20 run at once, and fill-symbols.py
    # writes into the kernel it was given.
    target="$HERE/target/fault-$name"
    iso_dir="$BUILD/fault64-$name"
    iso="$BUILD/fault64-$name.iso"
    log="$BUILD/fault64-$name.log"

    (cd "$HERE" && cargo build --release --quiet --features "fault-$feature" --target-dir "$target")
    python3 "$HERE/scripts/fill-symbols.py" "$target/x86_64-unknown-none/release/kernel64" > /dev/null

    rm -rf "$iso_dir"
    mkdir -p "$iso_dir/kernel"
    cp "$STAGE1" "$STAGE2" "$iso_dir/"
    strip --strip-debug -o "$iso_dir/kernel/kernel.elf" \
        "$target/x86_64-unknown-none/release/kernel64"
    "$MKISO" -b stage1.bin -o "$iso" "$iso_dir"

    # Host CPUs: one per emulated CPU (qemu-boot.sh's default), but at
    # most 4. page-20's machine has 20, and the kernel stops at its first
    # fault, right after the CPUs start: they sit idle, and the four the
    # kernel does not use the firmware keeps parked. Asking boot-slots.sh
    # for 20 of the machine's 23 slots, it held the slots' gate while it
    # waited for them - three and a half minutes in a race-hunt round -
    # and every other boot waited behind it (night 5, TheTaaJ's journal
    # entry on the slots; smp64-test, entry 117, runs alone for this).
    # SMEP and SMAP (K84): a CPU that has them - QEMU's own default
    # has neither.
    cpu_args=
    case $feature in smep|smap) cpu_args="-cpu max" ;; esac
    slots=${cpus:-${SMP:-4}}
    [ "$slots" -le 4 ] || slots=4

    # The same limit as an ordinary boot. It was 15 seconds while that
    # was plenty; the firmware and the loader take most of ten before
    # the kernel says a word, and a limit only matters to a boot that
    # hangs - a short one fails boots that are merely slow.
    LIMIT=40
    # In the init test the kernel goes idle first, and init ends after:
    # the boot is over at the stop itself, not at "idle".
    if [ "$feature" = init ]; then
        FINISHED_ONLY="THE SYSTEM HAS STOPPED" SMP=${cpus:-${SMP:-4}} SLOTS=$slots QEMU_ARGS="$cpu_args" "$HERE/scripts/qemu-boot.sh" "$iso" "$log" $LIMIT
    else
        SMP=${cpus:-${SMP:-4}} SLOTS=$slots QEMU_ARGS="$cpu_args" "$HERE/scripts/qemu-boot.sh" "$iso" "$log" $LIMIT
    fi
    # Every one of these ends with the kernel stopped - and it must have
    # said so on the screen too, where a real machine's user would look.
    screen=ok
    python3 -I "$HERE/scripts/check-last-words.py" "$log.ppm" > "$log.screen" 2>&1 || screen=bad
    # Where it happened, in words (journal entry 122): the backtrace names
    # kernel_main, which runs the fault tests - from the kernel's own
    # symbols. Not after a stack overflow (no stack to walk), nor for
    # init, which stops without a fault.
    case $feature in
        stack|thread-stack|init) ;;
        *) grep -qE "^    #[0-3] +0x[0-9a-f]+  kernel64::kernel_main\+0x" "$log" \
               || { echo "fault-$test: FAILED - no backtrace naming kernel_main"; failed=1; } ;;
    esac
    if grep -qE "$pattern" "$log" && ! grep -q "\[test\] FAILED" "$log" && [ $screen = bad ]; then
        echo "fault-$test: FAILED - reported on the serial port, but not on the screen: $(cat "$log.screen")"
        failed=1
    elif grep -qE "$pattern" "$log" && ! grep -q "\[test\] FAILED" "$log"; then
        echo "fault-$test: ok ($(grep -oE "$pattern" "$log" | head -1))"
    else
        echo "fault-$test: FAILED - expected /$pattern/"
        sed -n '/\[test\]/,$p' "$log"
        # Keep what there is: the next run overwrites these, and a boot
        # that fails once in hundreds is not seen again on demand.
        for kept in "$log" "$log.qemu" "$log.hang.ppm"; do
            [ -f "$kept" ] && cp "$kept" "$kept.failed"
        done
        echo "fault-$test: evidence kept in $log*.failed"
        failed=1
    fi
done

exit $failed
