#!/bin/sh
# crashstop-test.sh - every way the kernel stops leaves its last words in
# the firmware (TheTaaJ K224, crash-words-2, journal entry NNN): not only
# a panic (crashwords-test.sh) but a CPU exception the kernel cannot
# survive and init's end. All three stop in arch::halt_forever, on the CPU
# that stopped the others, which writes the variable TaajCrash there.
#
#   usage: crashstop-test.sh ISO_DIR BUILD_DIR
#
# For each of two test kernels - fault-ud (an invalid opcode in the
# kernel) and fault-init (init is a program that ends) - two boots on one
# firmware variables file: the first stops and writes its last words; the
# second's loader hands them over and its kernel shows them. The
# Makefile gives KERNEL_SIGN and KERNEL_KEY: the kernels are signed, as
# the loader wants under Secure Boot.
set -eu
SOURCE=$1
BUILD=$2
HERE=$(cd "$(dirname "$0")" && pwd)
KERNEL_DIR=$(cd "$HERE/.." && pwd)
MKISO=${MKISO:-$HERE/../../../tools/mkiso/target/release/mkiso}
KERNEL_SIGN=${KERNEL_SIGN:?the Makefile gives KERNEL_SIGN}
KERNEL_KEY=${KERNEL_KEY:?the Makefile gives KERNEL_KEY}
OUT=$BUILD/crashstop64
CODE=/usr/share/OVMF/OVMF_CODE_4M.fd
VARS=/usr/share/OVMF/OVMF_VARS_4M.fd
LIMIT=1500

fail() { echo "FAIL: $1 (logs: $OUT/*.log)"; exit 1; }
for need in "$CODE" "$VARS"; do
    [ -f "$need" ] || fail "no $need (the firmware, with its variables in a file of their own)"
done
rm -rf "$OUT"
mkdir -p "$OUT"

# iso FEATURE: a CD like iso64's, with the kernel built with FEATURE.
iso() {
    target="$KERNEL_DIR/target/$1"
    (cd "$KERNEL_DIR" && cargo build --release --quiet --features "$1" --target-dir "$target")
    python3 "$HERE/fill-symbols.py" "$target/x86_64-unknown-none/release/kernel64" > /dev/null
    rm -rf "$OUT/iso"
    mkdir -p "$OUT/iso"
    cp -r "$SOURCE"/. "$OUT/iso/"
    strip --strip-debug -o "$OUT/kernel.elf" "$target/x86_64-unknown-none/release/kernel64"
    "$KERNEL_SIGN" sign "$KERNEL_KEY" "$OUT/kernel.elf"
    mcopy -o -i "$OUT/iso/efiboot.img" "$OUT/kernel.elf" ::/kernel/kernel.elf
    mcopy -o -i "$OUT/iso/efiboot.img" "$OUT/kernel.elf.sig" ::/kernel/kernel.elf.sig
    printf '# crashstop-test.sh\ntimeout 0\nentry TheTaaJ | \\kernel\\kernel.elf | \n' > "$OUT/menu.cfg"
    mcopy -o -i "$OUT/iso/efiboot.img" "$OUT/menu.cfg" ::/kernel/menu.cfg
    "$MKISO" -b stage1.bin -e efiboot.img -o "$OUT/$1.iso" "$OUT/iso" > /dev/null
    rm -rf "$OUT/iso" "$OUT/kernel.elf" "$OUT/kernel.elf.sig"
}

# run NAME ISO UNTIL: one boot, until the log has UNTIL; -no-reboot, so
# that a machine that stops stays stopped.
run() {
    log=$OUT/$1.log
    monitor=$OUT/$1.monitor
    rm -f "$log" "$log.text" "$monitor"
    "$HERE/boot-slots.sh" 1 qemu-system-x86_64 -accel "${TAAJ_ACCEL:-tcg}" -machine q35 \
        -drive if=pflash,format=raw,unit=0,readonly=on,file=$CODE \
        -drive if=pflash,format=raw,unit=1,file=$OUT/vars.fd \
        -cdrom "$OUT/$2.iso" -boot d -m 512M -smp 2 -display none -no-reboot \
        -serial "file:$log" -monitor "unix:$monitor,server,nowait" > "$OUT/$1.qemu" 2>&1 &
    qemu=$!
    waited=0
    while [ $waited -lt $LIMIT ] && kill -0 $qemu 2> /dev/null; do
        grep -aq "$3" "$log" 2> /dev/null && break
        sleep 0.1
        # Counted from QEMU's start (its log is there), not while
        # boot-slots.sh waits for its turn: on a full machine that alone
        # took the whole limit, and the boot was stopped before it began.
        [ ! -e "$log" ] || waited=$((waited + 1))
    done
    echo quit | nc -U -N "$monitor" > /dev/null 2>&1 || kill $qemu 2> /dev/null || true
    wait $qemu 2> /dev/null || true
    tr -d '\r' < "$log" > "$log.text" 2> /dev/null || : > "$log.text"
    rm -f "$monitor"
}
has() { grep -aq "$2" "$OUT/$1.log.text" || fail "$1: $3"; }

WRITTEN='\[crash\] these last words ([0-9]* bytes) are in the firmware'"'"'s variable TaajCrash, for the next boot'
HANDED="the last boot's crash record: [0-9]* bytes, handed to the kernel and deleted"

# fault-ud: a CPU exception in the kernel.
STOP='\*\*\* CPU EXCEPTION 6: '
iso fault-ud
cp "$VARS" "$OUT/vars.fd"
run ud-1 fault-ud "$WRITTEN"
has ud-1 "$STOP" "the kernel did not stop on the invalid opcode"
has ud-1 "$WRITTEN" "the CPU exception did not write the firmware's variable"
run ud-2 fault-ud "going on as usual"
has ud-2 "$HANDED" "the next boot's loader did not hand the exception's record over"
has ud-2 "\[crash\] | $STOP" "the next boot's kernel did not show the exception's last words"

# fault-init: init ends, and the kernel stops the system.
STOP='\*\*\* THE SYSTEM HAS STOPPED: init '
iso fault-init
cp "$VARS" "$OUT/vars.fd"
run init-1 fault-init "$WRITTEN"
has init-1 "$STOP" "the kernel did not stop when init ended"
has init-1 "$WRITTEN" "init's end did not write the firmware's variable"
# The second boot stops the same way; its first words are the last boot's.
run init-2 fault-init "$WRITTEN"
has init-2 "$HANDED" "the next boot's loader did not hand init's record over"
has init-2 "\[crash\] | $STOP" "the next boot's kernel did not show init's last words"

rm -f "$OUT"/*.iso "$OUT/vars.fd"
echo "the last words through the firmware: a CPU exception's and init's end's, written as the kernel halted, handed over at the next boot"
