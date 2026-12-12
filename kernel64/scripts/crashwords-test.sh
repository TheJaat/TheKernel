#!/bin/sh
# crashwords-test.sh - a panic's last words, kept by the firmware (TheTaaJ
# K224, the kernel's half; journal entry 391): the panic handler writes
# them into the UEFI variable TaajCrash (logtap::to_firmware), and the
# next boot's loader hands them over, the kernel logs them, and the
# variable is gone.
#
#   usage: crashwords-test.sh ISO_DIR BUILD_DIR
#   environment: KERNEL_SIGN, KERNEL_KEY (the Makefile's), to sign the
#                test kernel as iso64 signs its own
#
# The kernel is built with `fault-panic` (as crash-test.sh's): a boot that
# finds no last words of the boot before panics on purpose, and resets
# the machine. The firmware's variables are a file (the second flash),
# kept from one QEMU to the next, as a machine keeps them.
#
#   warm  one QEMU: boot 1 panics, writes the variable, resets; boot 2,
#         in the same memory, has both the memory's record (K188) and
#         the firmware's - the same stop, logged once
#   cold  boot 1 alone (-no-reboot: the reset ends QEMU, and its memory);
#         boot 2 in a new QEMU has only the firmware's, and logs it
#   then  a boot with nothing: the loader deleted the variable
#
# Not MaK's crashrec-test.sh, which plants and writes test records: this
# one has the kernel really panic.
set -eu
SOURCE=$1
BUILD=$2
HERE=$(cd "$(dirname "$0")" && pwd)
KERNEL_DIR=$(cd "$HERE/.." && pwd)
MKISO=${MKISO:-$HERE/../../../tools/mkiso/target/release/mkiso}
KERNEL_SIGN=${KERNEL_SIGN:?the Makefile gives KERNEL_SIGN}
KERNEL_KEY=${KERNEL_KEY:?the Makefile gives KERNEL_KEY}
OUT=$BUILD/crashwords64
CODE=/usr/share/OVMF/OVMF_CODE_4M.fd
VARS=/usr/share/OVMF/OVMF_VARS_4M.fd
LIMIT=1500

fail() { echo "FAIL: $1 (logs: $OUT/*.log)"; exit 1; }
for need in "$CODE" "$VARS"; do
    [ -f "$need" ] || fail "no $need (the firmware, with its variables in a file of their own)"
done

# The test kernel: fault-panic, in a target directory of its own (the
# same as crash-test.sh's), signed as iso64 signs the usual one.
target="$KERNEL_DIR/target/fault-panic"
(cd "$KERNEL_DIR" && cargo build --release --quiet --features fault-panic --target-dir "$target")
python3 "$HERE/fill-symbols.py" "$target/x86_64-unknown-none/release/kernel64" > /dev/null

rm -rf "$OUT"
mkdir -p "$OUT/iso"
cp -r "$SOURCE"/. "$OUT/iso/"
strip --strip-debug -o "$OUT/kernel.elf" "$target/x86_64-unknown-none/release/kernel64"
"$KERNEL_SIGN" sign "$KERNEL_KEY" "$OUT/kernel.elf"
mcopy -o -i "$OUT/iso/efiboot.img" "$OUT/kernel.elf" ::/kernel/kernel.elf
mcopy -o -i "$OUT/iso/efiboot.img" "$OUT/kernel.elf.sig" ::/kernel/kernel.elf.sig
printf '# crashwords-test.sh\ntimeout 0\nentry TheTaaJ | \\kernel\\kernel.elf | \n' > "$OUT/menu.cfg"
mcopy -o -i "$OUT/iso/efiboot.img" "$OUT/menu.cfg" ::/kernel/menu.cfg
"$MKISO" -b stage1.bin -e efiboot.img -o "$OUT/crashwords.iso" "$OUT/iso" > /dev/null
rm -rf "$OUT/iso" "$OUT/kernel.elf" "$OUT/kernel.elf.sig"

# run NAME DONE [QEMU options...]: one QEMU on the variables' file, until
# its serial log has the pattern DONE, or QEMU ends (LIMIT tenths of a
# second at most).
run() {
    name=$1
    done=$2
    shift 2
    log=$OUT/$name.log
    monitor=$OUT/$name.monitor
    rm -f "$log" "$log.text" "$monitor"
    # shellcheck disable=SC2086 # the options are words
    "$HERE/boot-slots.sh" 1 qemu-system-x86_64 -accel "${TAAJ_ACCEL:-tcg}" -machine q35 \
        -drive if=pflash,format=raw,unit=0,readonly=on,file=$CODE \
        -drive if=pflash,format=raw,unit=1,file=$OUT/vars.fd \
        -cdrom "$OUT/crashwords.iso" -boot d -m 512M -smp 1 -display none \
        -serial "file:$log" -monitor "unix:$monitor,server,nowait" "$@" > "$OUT/$name.qemu" 2>&1 &
    qemu=$!
    waited=0
    while [ $waited -lt $LIMIT ] && kill -0 $qemu 2> /dev/null; do
        grep -aq "$done" "$log" 2> /dev/null && break
        sleep 0.1
        # Counted from QEMU's start (its log is there), not while
        # boot-slots.sh waits for its turn: on a full machine that alone
        # took the whole limit, and the boot was stopped before it began.
        [ ! -e "$log" ] || waited=$((waited + 1))
    done
    # Through the monitor, so that QEMU writes the variables' file and
    # ends - not boot-slots.sh around it.
    echo quit | nc -U -N "$monitor" > /dev/null 2>&1 || kill $qemu 2> /dev/null || true
    wait $qemu 2> /dev/null || true
    tr -d '\r' < "$log" > "$log.text" 2> /dev/null || : > "$log.text"
    rm -f "$monitor"
}
has() { grep -aq "$2" "$OUT/$1.log.text" || fail "$1: $3"; }
hasnt() { ! grep -aq "$2" "$OUT/$1.log.text" || fail "$1: $3"; }
count() { grep -ac "$2" "$OUT/$1.log.text" || true; }

PANIC='\*\*\* KERNEL PANIC: panicked at '
WHY='a deliberate panic, for the crash record (fault-panic)'
WRITTEN='\[crash\] these last words ([0-9]* bytes) are in the firmware'"'"'s variable TaajCrash, for the next boot'
HANDED="the last boot's crash record: [0-9]* bytes, handed to the kernel and deleted"
SHOWN='\[crash\] | \*\*\* KERNEL PANIC: panicked at '
GOING_ON='\[test\] the boot before this one left its last words: going on as usual'

# warm: the panic, the reset, and the boot after it in the same memory.
cp "$VARS" "$OUT/vars.fd"
run warm "$GOING_ON"
has warm "$PANIC" "the kernel did not panic"
has warm "$WRITTEN" "the panic did not write the firmware's variable"
has warm "$HANDED" "the next boot's loader did not hand the record over"
has warm "\[crash\] the last boot (generation [0-9]*) stopped" "the next boot's kernel was not given the record"
has warm "$SHOWN" "the record's text does not begin with the panic"
has warm "\[crash\] | $WHY" "the record's text lost the panic's message"
has warm "$GOING_ON" "the boot after the panic did not go on"
# Logged once: the memory's record, or - if the firmware cleared the
# memory at the reset - the firmware's; never both.
memory=$(count warm "its last words ([0-9]* bytes) are in the system log")
firmware=$(count warm "its last words, kept by the firmware ([0-9]* bytes), are in the system log")
if [ "$memory" = 1 ]; then
    has warm "the firmware kept the same last words: logged once, from memory" "the same stop was not recognised"
    [ "$firmware" = 0 ] || fail "warm: the same stop was logged twice"
    warm="the memory's record logged, the firmware's recognised as the same stop"
elif [ "$firmware" = 1 ]; then
    warm="the memory was cleared at the reset; the firmware's record logged"
else
    fail "warm: the last words were not logged once (memory $memory, firmware $firmware)"
fi

# cold: the panic ends QEMU; a new one has only the firmware's record.
cp "$VARS" "$OUT/vars.fd"
run cold-1 "$WRITTEN" -no-reboot
has cold-1 "$PANIC" "the kernel did not panic"
has cold-1 "$WRITTEN" "the panic did not write the firmware's variable"
run cold-2 "$GOING_ON"
has cold-2 "$HANDED" "the loader did not hand the record over after a power cut"
has cold-2 "$SHOWN" "the record's text does not begin with the panic"
has cold-2 "\[crash\] | $WHY" "the record's text lost the panic's message"
has cold-2 "the boot before this one stopped: \"\*\*\* KERNEL PANIC: panicked at .*\" - its last words, kept by the firmware ([0-9]* bytes), are in the system log" \
    "the firmware's record was not put in the system log"
has cold-2 "$GOING_ON" "the boot after the power cut did not go on"

# then: nothing left to hand over. This boot panics again (it finds no
# last words) - which is not what is checked: only that nothing came.
run after "$PANIC" -no-reboot
hasnt after "the last boot's crash record" "the loader found a record it had deleted"
hasnt after "\[crash\] the last boot" "the kernel was given a record twice"

rm -f "$OUT/crashwords.iso" "$OUT/vars.fd"
echo "the panic's last words through the firmware: written by the panic handler, handed over and logged after a power cut; after a warm reset $warm; deleted once handed over"
