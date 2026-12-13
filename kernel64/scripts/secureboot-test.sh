#!/bin/sh
# secureboot-test.sh - Secure Boot and measured boot (TheTaaJ K107).
#
#   usage: secureboot-test.sh x86_64 ISO_DIR BUILD_DIR KERNEL_KEY_PUB
#          secureboot-test.sh aarch64 ESP_IMG BUILD_DIR KERNEL_KEY_PUB
#
# UEFI Secure Boot checks the loader; the loader checks the kernel's
# Ed25519 signature (KERNEL.sig, tools/kernel-sign.c) with the public key
# built into it, and measures the kernel into the TPM's PCR 9.
# x86_64: ISO_DIR is iso64's directory, its efiboot.img the ESP with the
# loader, \kernel\kernel.elf and its signature; booted from a CD, on
# OVMF. aarch64: ESP_IMG is aarch64-esp's partition, with \kernel\Image;
# booted from a virtio disk, on AAVMF. Each firmware's Secure Boot build
# has the same test key enrolled ("snakeoil": Debian's, in its PK, KEK and
# db), and the machine has a TPM 2.0 emulated by swtpm:
#
#   1. signed    the loader signed with that key (sbsign): it runs, says
#                Secure Boot is on, the kernel's signature is good, and
#                the PCR 9 it read back - which must be what the host
#                computes: SHA-256(32 zero bytes, SHA-256(the kernel));
#                the kernel starts
#   2. unsigned  the loader as built: the firmware does not run it
#   3. tampered  the signed loader, one byte of the kernel changed: the
#                loader refuses it, and the kernel never starts
#   4. off       Secure Boot off (OVMF as the other tests run it), no
#                signature: the loader says so, and boots it anyway
#
# Each boot stops once the kernel has started (its memory map, or its
# device tree read on AArch64), long before the system is
# up, or at the refusal. QEMU is run here, not by qemu-boot.sh, which is
# for whole boots.

set -eu
ARCH=$1
SOURCE=$2
BUILD=$3
PUBLIC_KEY=$4
HERE=$(cd "$(dirname "$0")" && pwd)
case $ARCH in
    x86_64)
        OUT=$BUILD/secureboot64
        FIRMWARE=/usr/share/OVMF
        CODE=$FIRMWARE/OVMF_CODE_4M.snakeoil.fd
        VARS=$FIRMWARE/OVMF_VARS_4M.snakeoil.fd
        PLAIN=$FIRMWARE/OVMF_CODE_4M.fd
        PLAIN_VARS=$FIRMWARE/OVMF_VARS_4M.fd
        LOADER=BOOTX64.EFI
        KERNEL=kernel.elf
        # What the kernel says once started: its memory map.
        STARTED="memory map"
        LIMIT=1200 ;;
    aarch64)
        OUT=$BUILD/secureboot-a64
        FIRMWARE=/usr/share/AAVMF
        CODE=$FIRMWARE/AAVMF_CODE.snakeoil.fd
        VARS=$FIRMWARE/AAVMF_VARS.snakeoil.fd
        PLAIN=$FIRMWARE/AAVMF_CODE.fd
        PLAIN_VARS=$FIRMWARE/AAVMF_VARS.fd
        LOADER=BOOTAA64.EFI
        KERNEL=Image
        STARTED="\[tree\] cpus"
        # Emulated (TCG) everywhere: AAVMF alone takes tens of seconds.
        LIMIT=3000 ;;
    *) echo "usage: secureboot-test.sh x86_64|aarch64 ESP BUILD_DIR KERNEL_KEY_PUB"; exit 2 ;;
esac
fail() { echo "FAIL: $1 (logs: $OUT/boot-*.log)"; exit 1; }

SNAKEOIL=/usr/share/ovmf/PkKek-1-snakeoil
for need in "$CODE" "$VARS" "$PLAIN" "$PLAIN_VARS" "$SNAKEOIL.key" "$SNAKEOIL.pem"; do
    [ -f "$need" ] || fail "no $need (the ovmf package's Secure Boot firmware and its test key)"
done
for tool in sbsign sbverify swtpm openssl; do
    command -v $tool > /dev/null || fail "no $tool (sudo apt install sbsigntool swtpm)"
done

rm -rf "$OUT"
mkdir -p "$OUT"
if [ "$ARCH" = x86_64 ]; then cp "$SOURCE/efiboot.img" "$OUT/esp.img"; else cp "$SOURCE" "$OUT/esp.img"; fi
mcopy -o -i "$OUT/esp.img" "::/EFI/BOOT/$LOADER" "$OUT/$LOADER"
mcopy -o -i "$OUT/esp.img" "::/kernel/$KERNEL" "$OUT/$KERNEL"
mcopy -o -i "$OUT/esp.img" "::/kernel/$KERNEL.sig" "$OUT/$KERNEL.sig" 2> /dev/null \
    || fail "the ESP has no \\kernel\\$KERNEL.sig: the build did not sign the kernel"
# Debian's test key is kept encrypted, with the passphrase "snakeoil"
# (its own tests decrypt it the same way). Decrypted into the test's
# directory: a public test key, worth nothing outside a test.
openssl pkey -in "$SNAKEOIL.key" -passin pass:snakeoil -out "$OUT/snakeoil.key" 2> /dev/null \
    || fail "openssl could not read $SNAKEOIL.key with the passphrase snakeoil"
sbsign --key "$OUT/snakeoil.key" --cert "$SNAKEOIL.pem" --output "$OUT/$LOADER.signed" "$OUT/$LOADER" > /dev/null 2>&1 \
    || fail "sbsign could not sign the loader"
sbverify --cert "$SNAKEOIL.pem" "$OUT/$LOADER.signed" > /dev/null 2>&1 || fail "the signed loader does not verify"

# esp NAME LOADER KERNEL [SIG]: an ESP for one boot - on a CD as iso64's
# (x86_64), or the partition itself, a disk (aarch64).
esp() {
    mkdir -p "$OUT/$1"
    cp "$OUT/esp.img" "$OUT/$1/efiboot.img"
    mcopy -o -i "$OUT/$1/efiboot.img" "$2" "::/EFI/BOOT/$LOADER"
    mcopy -o -i "$OUT/$1/efiboot.img" "$3" "::/kernel/$KERNEL"
    if [ $# -ge 4 ]; then
        mcopy -o -i "$OUT/$1/efiboot.img" "$4" "::/kernel/$KERNEL.sig"
    else
        mdel -i "$OUT/$1/efiboot.img" "::/kernel/$KERNEL.sig"
    fi
    if [ "$ARCH" = x86_64 ]; then
        xorriso -as mkisofs -R -J -iso-level 3 -eltorito-alt-boot -e efiboot.img -no-emul-boot \
            -o "$OUT/$1.iso" "$OUT/$1" 2> /dev/null
    fi
}

# boot NAME SECURE UNTIL: boots NAME's CD, on the Secure Boot firmware
# (SECURE yes) or the plain one, with a TPM, until the log has UNTIL -
# LIMIT tenths of a second at most.
boot() {
    log=$OUT/boot-$1.log
    monitor=$OUT/boot-$1.monitor
    rm -f "$log" "$log.text" "$monitor"
    if [ "$2" = yes ]; then code=$CODE vars=$VARS; else code=$PLAIN vars=$PLAIN_VARS; fi
    cp "$vars" "$OUT/$1.vars"
    flash="-drive if=pflash,format=raw,unit=0,readonly=on,file=$code
        -drive if=pflash,format=raw,unit=1,file=$OUT/$1.vars"
    if [ "$ARCH" = aarch64 ]; then
        # acpi=off: the kernel reads a device tree (AArch64 on ACPI is not
        # done yet). The TPM is the memory-mapped one virt has room for.
        machine="qemu-system-aarch64 -accel tcg -M virt,acpi=off -cpu cortex-a72 $flash
            -drive file=$OUT/$1/efiboot.img,format=raw,if=none,id=esp -device virtio-blk-pci,drive=esp"
        tpmdevice=tpm-tis-device
    else
        # The variables are kept in SMM on q35 under Secure Boot: OVMF's
        # Secure Boot build will not start without it.
        if [ "$2" = yes ]; then
            machine="-machine q35,smm=on -global driver=cfi.pflash01,property=secure,value=on"
        else
            machine="-machine q35"
        fi
        machine="qemu-system-x86_64 -accel ${TAAJ_ACCEL:-tcg} $machine $flash -cdrom $OUT/$1.iso -boot d"
        tpmdevice=tpm-tis
    fi
    # The TPM: a new one each boot, so PCR 9 starts at zero.
    mkdir -p "$OUT/$1.tpm"
    swtpm socket --tpm2 --tpmstate "dir=$OUT/$1.tpm" --ctrl "type=unixio,path=$OUT/$1.tpm/socket" \
        --flags startup-clear > "$OUT/$1.swtpm" 2>&1 &
    tpm=$!
    while [ ! -S "$OUT/$1.tpm/socket" ] && kill -0 $tpm 2> /dev/null; do
        sleep 0.1
    done
    # shellcheck disable=SC2086 # the machine's options are words
    "$HERE/boot-slots.sh" 1 $machine -m 512M -smp 1 \
        -chardev "socket,id=tpm,path=$OUT/$1.tpm/socket" -tpmdev emulator,id=tpm0,chardev=tpm -device $tpmdevice,tpmdev=tpm0 \
        -display none -serial "file:$log" -monitor "unix:$monitor,server,nowait" \
        > "$OUT/boot-$1.qemu" 2>&1 &
    qemu=$!
    while [ ! -e "$log" ] && kill -0 $qemu 2> /dev/null; do
        sleep 0.1
    done
    [ -e "$log" ] || fail "boot $1: QEMU did not start (log: $OUT/boot-$1.qemu)"
    waited=0
    while [ $waited -lt $LIMIT ] && kill -0 $qemu 2> /dev/null; do
        grep -aq "$3" "$log" 2> /dev/null && break
        sleep 0.1
        waited=$((waited + 1))
    done
    # QEMU itself told to quit, through its monitor: $qemu is
    # boot-slots.sh, around it, and killing that alone left QEMU running
    # - holding a boot slot and make test64's lock (this test's bug).
    echo quit | nc -U -N "$monitor" > /dev/null 2>&1 || kill $qemu 2> /dev/null || true
    wait $qemu 2> /dev/null || true
    kill $tpm 2> /dev/null || true
    wait $tpm 2> /dev/null || true
    tr -d '\r' < "$log" > "$log.text"
}

has() { grep -aq "$2" "$OUT/boot-$1.log.text" || fail "$1: $3"; }
hasnt() { ! grep -aq "$2" "$OUT/boot-$1.log.text" || fail "$1: $3"; }

# 1. Signed, all the way to the kernel.
esp signed "$OUT/$LOADER.signed" "$OUT/$KERNEL" "$OUT/$KERNEL.sig"
boot signed yes "$STARTED"
has signed "^TheTaaJBoot (UEFI" "the firmware did not run the signed loader"
has signed "^  Secure Boot: on$" "the loader did not see Secure Boot on"
has signed "^  kernel signature: good (Ed25519, key [0-9a-f]\{16\})$" "the loader did not find the kernel's signature good"
key=$(od -A n -t x1 -N 8 "$PUBLIC_KEY" | tr -d ' \n')
has signed "^  kernel signature: good (Ed25519, key $key)$" "the loader's key is not the build's ($key)"
expected=$(python3 -I -c '
import hashlib, sys
kernel = open(sys.argv[1], "rb").read()
print(hashlib.sha256(bytes(32) + hashlib.sha256(kernel).digest()).hexdigest())' "$OUT/$KERNEL")
has signed "^  measured the kernel into the TPM: PCR 9 is $expected$" \
    "PCR 9 is not SHA-256(zeros, SHA-256(the kernel)) = $expected"
has signed "$STARTED" "the kernel did not start"

# 2. The loader unsigned: the firmware refuses it.
esp unsigned "$OUT/$LOADER" "$OUT/$KERNEL" "$OUT/$KERNEL.sig"
boot unsigned yes "Access Denied"
has unsigned "Access Denied" "the firmware did not say it refused the unsigned loader"
hasnt unsigned "TheTaaJBoot" "the firmware ran an unsigned loader under Secure Boot"

# 3. One byte of the kernel changed, its signature not: refused.
cp "$OUT/$KERNEL" "$OUT/kernel.tampered"
# (Its bits turned over, not a fixed byte written: one kernel in 256 has
# that byte there already, and the copy was no different.)
python3 -I -c '
import os, sys
with open(sys.argv[1], "r+b") as copy:
    middle = os.path.getsize(sys.argv[1]) // 2
    copy.seek(middle)
    byte = copy.read(1)[0]
    copy.seek(middle)
    copy.write(bytes([byte ^ 0xFF]))' "$OUT/kernel.tampered" || fail "cannot change the copy of the kernel"
cmp -s "$OUT/$KERNEL" "$OUT/kernel.tampered" && fail "the tampered copy is the same as the kernel"
esp tampered "$OUT/$LOADER.signed" "$OUT/kernel.tampered" "$OUT/$KERNEL.sig"
boot tampered yes "not booting it"
has tampered "^  kernel signature: does not match: not booting it under Secure Boot$" "the loader did not refuse the changed kernel"
hasnt tampered "$STARTED" "the changed kernel was started"

# 4. Secure Boot off and no signature: said, and booted.
esp off "$OUT/$LOADER" "$OUT/$KERNEL"
boot off no "$STARTED"
has off "^  Secure Boot: off$" "the loader did not see Secure Boot off"
has off "^  kernel signature: none (\\\\kernel\\\\$KERNEL.sig): booting it, as Secure Boot is off$" "the loader did not say the kernel is not signed"
has off "$STARTED" "the kernel did not start with Secure Boot off"

echo "Secure Boot ($ARCH): the signed loader ran and the unsigned one did not; the loader booted the kernel whose Ed25519 signature is good, refused a changed one, and booted an unsigned one only with Secure Boot off; measured boot: PCR 9 = SHA-256(zeros, SHA-256(the kernel)), as the host computes"
