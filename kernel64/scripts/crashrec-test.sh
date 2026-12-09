#!/bin/sh
# crashrec-test.sh - the last boot's crash, kept by the firmware (TheTaaJ
# K224, journal entry NNN): the UEFI variable TaajCrash, read by the
# loader, checked, deleted, and handed to the kernel.
#
#   usage: crashrec-test.sh x86_64 ISO_DIR BUILD_DIR
#          crashrec-test.sh aarch64 ESP_IMG BUILD_DIR
#
# The firmware's variables are a file (the second flash), kept from one
# boot to the next as a machine's would be. Each boot's menu.cfg has one
# entry, booted at once, with the command line the step needs:
#
#   x86_64
#     1 crashrec=plant   the loader writes a record, as the kernel's
#                        panic would (a test-only word)
#     2 -                the loader hands it over and deletes it; the
#                        kernel shows it
#     3 crashrec=write   the kernel writes one itself, through the
#                        firmware's SetVariable in tables of its own
#     4 -                that one handed over
#     5 -                nothing: each record is handed over once
#   aarch64 (emulated: slow) - 1, 2 and 3 as x86_64's 1, 2 and 5; the
#     kernel does not write records there yet.
set -eu
ARCH=$1
SOURCE=$2
BUILD=$3
HERE=$(cd "$(dirname "$0")" && pwd)
MKISO=${MKISO:-$HERE/../../../tools/mkiso/target/release/mkiso}
case $ARCH in
    x86_64)
        OUT=$BUILD/crashrec64
        CODE=/usr/share/OVMF/OVMF_CODE_4M.fd
        VARS=/usr/share/OVMF/OVMF_VARS_4M.fd
        # The kernel's line after the record's place: its runtime services.
        KERNEL='\kernel\kernel.elf'
        STARTED="\[efi\] runtime services"
        LIMIT=1200 ;;
    aarch64)
        OUT=$BUILD/crashrec-a64
        CODE=/usr/share/AAVMF/AAVMF_CODE.fd
        VARS=/usr/share/AAVMF/AAVMF_VARS.fd
        KERNEL='\kernel\Image'
        STARTED="\[selftest\] frames"
        LIMIT=3000 ;;
    *) echo "usage: crashrec-test.sh x86_64 ISO_DIR BUILD_DIR | aarch64 ESP_IMG BUILD_DIR"; exit 2 ;;
esac
fail() { echo "FAIL: $1 (logs: $OUT/boot-*.log)"; exit 1; }
for need in "$CODE" "$VARS"; do
    [ -f "$need" ] || fail "no $need (the firmware, with its variables in a file of their own)"
done

rm -rf "$OUT"
mkdir -p "$OUT"
cp "$VARS" "$OUT/vars.fd"
if [ "$ARCH" = x86_64 ]; then
    mkdir -p "$OUT/iso"
    cp -r "$SOURCE"/. "$OUT/iso/"
else
    cp "$SOURCE" "$OUT/esp.img"
fi

# boot N LINE: one boot, its menu's one entry with command line LINE,
# until the kernel says STARTED (LIMIT tenths of a second at most).
boot() {
    log=$OUT/boot-$1.log
    monitor=$OUT/boot-$1.monitor
    rm -f "$log" "$log.text" "$monitor"
    printf '# crashrec-test.sh, boot %s\ntimeout 0\nentry TheTaaJ | %s | %s\n' "$1" "$KERNEL" "$2" > "$OUT/menu.cfg"
    flash="-drive if=pflash,format=raw,unit=0,readonly=on,file=$CODE -drive if=pflash,format=raw,unit=1,file=$OUT/vars.fd"
    if [ "$ARCH" = x86_64 ]; then
        mcopy -o -i "$OUT/iso/efiboot.img" "$OUT/menu.cfg" ::/kernel/menu.cfg
        "$MKISO" -b stage1.bin -e efiboot.img -o "$OUT/crashrec.iso" "$OUT/iso" > /dev/null
        machine="qemu-system-x86_64 -accel ${TAAJ_ACCEL:-tcg} -machine q35 $flash -cdrom $OUT/crashrec.iso -boot d"
    else
        mcopy -o -i "$OUT/esp.img" "$OUT/menu.cfg" ::/kernel/menu.cfg
        machine="qemu-system-aarch64 -accel tcg -M virt,acpi=off -cpu cortex-a72 $flash
            -drive file=$OUT/esp.img,format=raw,if=none,id=esp -device virtio-blk-pci,drive=esp"
    fi
    # shellcheck disable=SC2086 # the machine's options are words
    "$HERE/boot-slots.sh" 1 $machine -m 512M -smp 1 -display none -serial "file:$log" \
        -monitor "unix:$monitor,server,nowait" > "$OUT/boot-$1.qemu" 2>&1 &
    qemu=$!
    while [ ! -e "$log" ] && kill -0 $qemu 2> /dev/null; do
        sleep 0.1
    done
    [ -e "$log" ] || fail "boot $1: QEMU did not start (log: $OUT/boot-$1.qemu)"
    waited=0
    while [ $waited -lt $LIMIT ] && kill -0 $qemu 2> /dev/null; do
        grep -aq "$STARTED" "$log" 2> /dev/null && break
        sleep 0.1
        waited=$((waited + 1))
    done
    # Through QEMU's monitor, so that QEMU writes the variables' file
    # and ends - not boot-slots.sh around it.
    echo quit | nc -U -N "$monitor" > /dev/null 2>&1 || kill $qemu 2> /dev/null || true
    wait $qemu 2> /dev/null || true
    tr -d '\r' < "$log" > "$log.text"
    grep -aq "$STARTED" "$log.text" || fail "boot $1: the kernel did not start"
}
has() { grep -aq "$2" "$OUT/boot-$1.log.text" || fail "boot $1: $3"; }
hasnt() { ! grep -aq "$2" "$OUT/boot-$1.log.text" || fail "boot $1: $3"; }

boot 1 crashrec=plant
has 1 "crashrec=plant: a crash record written for the next boot" "the loader did not write the test record"
hasnt 1 "\[crash\]" "a crash record before any was written"

boot 2 ""
has 2 "the last boot's crash record: [0-9]* bytes, handed to the kernel and deleted" "the loader did not find the planted record"
has 2 "\[crash\] the last boot (generation 42) stopped" "the kernel was not given the planted record"
has 2 "\[crash\] | KERNEL PANIC: planted by crashrec=plant" "the kernel did not show the planted record's text"

if [ "$ARCH" = x86_64 ]; then
    boot 3 crashrec=write
    hasnt 3 "\[crash\]" "the planted record was handed over twice: the loader did not delete it"
    has 3 "\[efi\] runtime services at 0x[0-9a-f]*: [1-9][0-9]* regions" "the kernel did not map the runtime services"
    has 3 "\[efi\] crashrec=write: a crash record of [0-9]* bytes written with SetVariable" "the kernel's SetVariable did not write the record"

    boot 4 ""
    has 4 "\[crash\] the last boot (generation 7) stopped" "the record the kernel wrote was not handed over"
    has 4 "\[crash\] | KERNEL TEST: written through SetVariable" "the kernel's record did not keep its text"
    last=5
else
    last=3
fi

boot $last ""
hasnt $last "\[crash\]" "a record handed over twice: the loader did not delete it"
hasnt $last "the last boot's crash record" "the loader found a record after the last was deleted"

if [ "$ARCH" = x86_64 ]; then
    echo "the crash record (x86_64): planted by the loader, handed over and deleted; written by the kernel through SetVariable, handed over and deleted"
else
    echo "the crash record (AArch64): planted by the loader, handed over in /chosen and deleted"
fi
