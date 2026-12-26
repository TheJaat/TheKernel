#!/bin/sh
# tpm-update-test.sh (j102-reseal-1, J102): the keyring's TPM copy sealed
# again when an update puts a new kernel in place, so that the new
# kernel's first start unlocks the ring without the passphrase. One disk
# laid out as `install` lays one out (an EFI system partition with the
# loader and kernels A and B, TaajFS after it), booted by UEFI firmware
# with a software TPM (swtpm, its state kept between boots) - the UEFI
# loader measures the kernel it boots into PCR 9 (boot-4), which a BIOS
# boot does not:
#
#   seal        the ring made (`keyring unlock < pass`), a kept key made,
#               its master key sealed to the TPM (`keyring tpm seal`);
#               then `kernels try boot/kernel2.elf` - the kernel with
#               other bytes, as an update's - puts it in kernel B's place
#               and asks keyd (keyring.kernels) to seal the copy for it:
#               keyd says the PCR 9 it predicts, which must be what the
#               host computes, SHA-256(zeros, SHA-256(kernel2.elf))
#   next        the loader tries kernel B: PCR 9 is the one predicted, and
#               keyd unlocks the ring at its start from the next start's
#               copy, no passphrase; `kernels` marks B good
#   unforeseen  the control: the host puts a third kernel in A's place, to
#               be tried, with no `kernels try` - PCR 9 is one nobody
#               sealed for, and the TPM refuses both copies at keyd's
#               start; the passphrase unlocks the ring
#
# Then, from the host: the passphrase is in no log. Without swtpm it says
# so and passes.
#
#   usage: tpm-update-test.sh DISK LOG
#
# DISK is a test disk (make-test-disk, put-boot: /boot has the kernel).
# In the environment: OVMF (the firmware's code, built with TPM 2.0
# support), OVMF_VARS (its variables, copied), LOADER (BOOTX64.EFI),
# KERNEL (kernel.elf), MKFS_FAT, TFSTOOL; TPM_DEVICE, QEMU's TPM device:
# tpm-tis (the default: the FIFO interface) or tpm-crb (the CRB
# interface, tpm-crb-1) - the same checks with either.

set -u
DISK=$1
LOG=$2
HERE=$(cd "$(dirname "$0")" && pwd)
OVMF=${OVMF:?the UEFI firmware}
OVMF_VARS=${OVMF_VARS:?the UEFI firmware variables}
LOADER=${LOADER:?the UEFI loader}
KERNEL=${KERNEL:?the kernel}
MKFS_FAT=${MKFS_FAT:-mkfs.fat}
TFSTOOL=${TFSTOOL:?tfstool}
TPM_DEVICE=${TPM_DEVICE:-tpm-tis}
PASSPHRASE=tpm-update-passphrase
WORK="$LOG.work"
DRIVE=$WORK/drive
ESP="$DRIVE@@1M"
export MTOOLS_SKIP_CHECK=1
swtpm=

fail() {
    echo "FAIL: $1 (logs: $LOG.*)"
    [ -n "$swtpm" ] && kill -TERM "$swtpm" 2>/dev/null
    exit 1
}
keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}
sha() { # sha FILE: PCR 9 after TheTaaJBoot measured FILE
    python3 -I -c '
import hashlib, sys
kernel = open(sys.argv[1], "rb").read()
print(hashlib.sha256(bytes(32) + hashlib.sha256(kernel).digest()).hexdigest())' "$1"
}

if ! command -v swtpm > /dev/null 2>&1; then
    echo "tpm-update-test: swtpm is not installed - skipped (the TPM cannot be checked without one)"
    exit 0
fi
[ -f "$DISK" ] || fail "no test disk at $DISK"
rm -rf "$WORK"
mkdir -p "$WORK/state" || fail "cannot make $WORK"

# The kernels: the build's, and two more with other bytes after its end
# (a file the loader loads as it loads the build's, measured as another).
cp "$KERNEL" "$WORK/kernel2.elf" && printf 'j102-reseal-1: the kernel of an update' >> "$WORK/kernel2.elf" || fail "cannot make kernel2.elf"
cp "$KERNEL" "$WORK/kernel3.elf" && printf 'j102-reseal-1: a kernel no update put in place' >> "$WORK/kernel3.elf" || fail "cannot make kernel3.elf"
printf '%s\n' "$PASSPHRASE" > "$WORK/pass"
"$TFSTOOL" put "$DISK" pass "$WORK/pass" > /dev/null || fail "cannot put the passphrase's file on the disk"
rm -f "$WORK/pass"
"$TFSTOOL" put "$DISK" boot/kernel2.elf "$WORK/kernel2.elf" > /dev/null || fail "cannot put kernel2.elf on the disk"

# The disk: as ab-test.sh makes it - 32 MiB of EFI system partition, A
# and B the build's kernel, A good. No signatures: Secure Boot is off.
"$MKFS_FAT" -C -n TAAJESP "$WORK/esp" 32768 > /dev/null || fail "cannot make the EFI system partition"
mmd -i "$WORK/esp" ::/EFI ::/EFI/BOOT ::/kernel || fail "mmd"
mcopy -i "$WORK/esp" "$LOADER" ::/EFI/BOOT/BOOTX64.EFI && mcopy -i "$WORK/esp" "$KERNEL" ::/kernel/kernel.elf \
    && mcopy -i "$WORK/esp" "$KERNEL" ::/kernel/kernel-b.elf || fail "mcopy"
printf 'good=a try=- left=0            \n' > "$WORK/state.txt"
mcopy -i "$WORK/esp" "$WORK/state.txt" ::/kernel/boot.state || fail "mcopy boot.state"
"$TFSTOOL" gpt "$DRIVE" "$DISK" "$WORK/esp" || fail "tfstool could not make the disk"
cp "$OVMF_VARS" "$WORK/vars" || fail "cannot copy the firmware's variables"

# boot LOG STEPS: one boot of the disk with the TPM - the same state
# directory each time, so the TPM is the same machine's.
boot() {
    swtpm socket --tpm2 --tpmstate "dir=$WORK/state" --ctrl "type=unixio,path=$WORK/swtpm.sock" --terminate --log "file=$WORK/swtpm.log" &
    swtpm=$!
    ticks=0
    until [ -S "$WORK/swtpm.sock" ] || [ $ticks -ge 50 ]; do
        sleep 0.1
        ticks=$((ticks + 1))
    done
    [ -S "$WORK/swtpm.sock" ] || fail "swtpm did not start"
    machine="-machine q35 -drive if=pflash,format=raw,unit=0,readonly=on,file=$OVMF -drive if=pflash,format=raw,unit=1,file=$WORK/vars"
    machine="$machine -drive file=$DRIVE,format=raw,if=none,id=d0 -device nvme,serial=taajtpm,drive=d0"
    machine="$machine -chardev socket,id=chrtpm,path=$WORK/swtpm.sock -tpmdev emulator,id=tpm0,chardev=chrtpm -device $TPM_DEVICE,tpmdev=tpm0"
    KEYS="$2" QEMU_ARGS="$machine" SMP=2 SLOTS=3 "$HERE/qemu-boot.sh" none "$1" 240 > /dev/null 2> "$1.err"
    kill -TERM "$swtpm" 2>/dev/null
    wait "$swtpm" 2>/dev/null
    swtpm=
    rm -f "$WORK/swtpm.sock"
    tr -d '\r' < "$1" > "$1.text"
}
# keyd's lines may follow the shell's prompt on the same line.
PROMPT='(taaj:[^>]*> )?'
has() { # has FILE PATTERN WHY
    grep -aEq "$2" "$1.text" || fail "$3"
}
lacks() { # lacks FILE PATTERN WHY
    ! grep -aEq "$2" "$1.text" || fail "$3"
}
stopped() {
    grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$1.text" && fail "the kernel stopped ($1)"
    grep -aq 'has not answered for' "$1.text" && fail "a service stopped answering: $(grep -a 'has not answered for' "$1.text" | head -1)"
    grep -aq "$PASSPHRASE" "$1.text" && fail "the passphrase is in the log ($1)"
    return 0
}
pcr9() { # the PCR 9 the loader said it measured: its first 64 hex digits,
    # so a line the serial port printed twice, run together, still reads right
    grep -ao 'measured the kernel into the TPM: PCR 9 is [0-9a-f]\{64\}' "$1.text" | head -1 | sed 's/.* is //'
}

A=$(sha "$KERNEL")
B=$(sha "$WORK/kernel2.elf")
C=$(sha "$WORK/kernel3.elf")

echo "tpm-update-test ($TPM_DEVICE): first boot - sealed, then an update's kernel put in place (log: $LOG.seal)..."
boot "$LOG.seal" "see:[shell],ready \
$(keys 'keyring unlock < pass') ret see~~:keyring:,unlocked $(keys 'keyring make seal disk') ret see~~:keyring:,made \
$(keys 'keyring tpm seal') ret see~~:keyring: ~ $(keys 'echo == try ==') ret ~ \
$(keys 'kernels try boot/kernel2.elf') ret see~~:the,next,start,tries ~ $(keys 'echo == end ==') ret ~"
stopped "$LOG.seal"
has "$LOG.seal" '^== end ==$' "the first boot's steps did not all run"
[ "$(pcr9 "$LOG.seal")" = "$A" ] || fail "seal: the loader's PCR 9 is \"$(pcr9 "$LOG.seal")\", not SHA-256(zeros, SHA-256(kernel.elf)) = $A - is the firmware built with TPM 2.0 support?"
has "$LOG.seal" '^keyring: the master key sealed to the TPM \(PCRs 0, 7, 9\)' "keyring tpm seal did not seal"
has "$LOG.seal" '^kernels: kernel B is now boot/kernel2\.elf ' "kernels try did not put kernel2.elf in B's place"
has "$LOG.seal" '^'"$PROMPT"'\[keyd\] the TPM.s copy sealed again for this start, and for the next: PCR 9 will be '"$B"'$' \
    "keyd did not seal a copy for the next start's PCR 9 ($B): $(grep -a '\[keyd\] the TPM' "$LOG.seal.text" | tail -1)"
has "$LOG.seal" '^kernels: the keyring.s TPM copy sealed for it too: its first start unlocks the ring without the passphrase$' "kernels try did not say the TPM copy was sealed for the new kernel"
mtype -i "$ESP" ::/kernel/boot.state 2>/dev/null | grep -q '^good=a try=b left=1' || fail "seal: boot.state is not good=a try=b left=1"
echo "  sealed; kernel2.elf put in B's place, the copy sealed for PCR 9 = ${B%"${B#????????}"}..."

echo "tpm-update-test: second boot - the update's kernel, unlocked by the TPM (log: $LOG.next)..."
boot "$LOG.next" "see:[shell],ready see~~:[kernels],kernel,B,came,up \
$(keys 'keyring state') ret ~ $(keys 'echo == end ==') ret ~"
stopped "$LOG.next"
has "$LOG.next" '^== end ==$' "the second boot's steps did not all run"
has "$LOG.next" '^  trying kernel B ' "next: the loader did not try kernel B"
[ "$(pcr9 "$LOG.next")" = "$B" ] || fail "next: the loader's PCR 9 is \"$(pcr9 "$LOG.next")\", not the one predicted ($B)"
has "$LOG.next" '^'"$PROMPT"'\[keyd\] unlocked by the TPM \(the copy sealed for this start: PCRs 0, 7, 9 as predicted\)$' \
    "keyd did not unlock the ring at the update's first start: $(grep -a '\[keyd\]' "$LOG.next.text" | grep -a TPM | head -2 | tr '\n' ' ')"
has "$LOG.next" '^keyring: unlocked$' "keyring state did not say unlocked at the update's first start"
has "$LOG.next" '^\[kernels\] kernel B came up: it is the good one now$' "next: kernel B was not marked good"
echo "  the update's kernel measured as predicted; unlocked at its start with no passphrase"

echo "tpm-update-test: third boot - a kernel no update sealed for (log: $LOG.unforeseen)..."
mcopy -o -i "$ESP" "$WORK/kernel3.elf" ::/kernel/kernel.elf || fail "cannot put kernel3.elf in A's place"
printf 'good=b try=a left=1            \n' > "$WORK/state.txt"
mcopy -o -i "$ESP" "$WORK/state.txt" ::/kernel/boot.state || fail "cannot write boot.state"
boot "$LOG.unforeseen" "see:[shell],ready see~~:[keyd],the,TPM ~ \
$(keys 'keyring state') ret ~ $(keys 'keyring unlock < pass') ret see~~:keyring:,unlocked ~ $(keys 'rm pass') ret ~ $(keys 'echo == end ==') ret ~"
stopped "$LOG.unforeseen"
has "$LOG.unforeseen" '^== end ==$' "the third boot's steps did not all run"
[ "$(pcr9 "$LOG.unforeseen")" = "$C" ] || fail "unforeseen: the loader's PCR 9 is \"$(pcr9 "$LOG.unforeseen")\", not kernel3's ($C)"
lacks "$LOG.unforeseen" '\[keyd\] unlocked by the TPM' "keyd unlocked with a kernel nobody sealed for"
has "$LOG.unforeseen" '^'"$PROMPT"'\[keyd\] the TPM would not unseal the ring.s copy \(at the start: ' "keyd did not say the TPM refused at the start"
has "$LOG.unforeseen" '^keyring: locked$' "keyring state did not say locked with a kernel nobody sealed for"
has "$LOG.unforeseen" '^keyring: unlocked' "the passphrase did not unlock the ring"
for f in "$LOG.seal.err" "$LOG.next.err" "$LOG.unforeseen.err"; do
    grep -aq "$PASSPHRASE" "$f" && fail "the passphrase is in $f"
done
rm -rf "$WORK"
echo "tpm-update-test: an update's kernel put in place by kernels try had the TPM's copy sealed for its PCR 9, as predicted; its first start unlocked the ring with no passphrase; a kernel nobody sealed for was refused"
