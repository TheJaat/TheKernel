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
#               copy, no passphrase; `kernels` marks B good. Then
#               `kernels back` (j102-kernel-1): kernel A, the one before,
#               put up again - keyd seals for A's PCR 9, and kernels
#               checks it against its own computation
#   back        the loader tries A: unlocked from the copy for it; A marked
#               good; `kernels try boot/kernel2.elf` once more (B)
#   cut         QEMU quit as soon as the loader says it tries B: B never
#               comes up (its try taken off before it ran)
#   fallback    the loader goes back to A; at "up", `kernels good a` finds
#               \kernel\tried naming B - which boot.state no longer
#               says, the loader wrote try=- - and has keyd let go of the
#               copy sealed for B's start
#   unforeseen  the control: the host puts B up to be tried by hand, with
#               no `kernels try` - B's copy was let go, so PCR 9 is one
#               no copy is sealed for, and the TPM refuses at keyd's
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
# KERNEL (kernel.elf), MKFS_FAT, TFSTOOL.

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

# The kernels: the build's, and one more with other bytes after its end
# (a file the loader loads as it loads the build's, measured as another).
cp "$KERNEL" "$WORK/kernel2.elf" && printf 'j102-reseal-1: the kernel of an update' >> "$WORK/kernel2.elf" || fail "cannot make kernel2.elf"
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
    machine="$machine -chardev socket,id=chrtpm,path=$WORK/swtpm.sock -tpmdev emulator,id=tpm0,chardev=chrtpm -device tpm-tis,tpmdev=tpm0"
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
pcr9() { # the PCR 9 the loader said it measured: the first whole value -
    # the firmware's console and COM1 both reach the log, and their copies
    # of the loader's line can interleave ("   measured ... PCR 9 is
    # measured ... PCR 9 is 3342..."), which a check anchored at the
    # line's start missed (j102-kernel-1's final run)
    grep -aoE 'PCR 9 is [0-9a-f]{64}' "$1.text" | head -1 | sed 's/.* is //'
}

A=$(sha "$KERNEL")
B=$(sha "$WORK/kernel2.elf")

echo "tpm-update-test: first boot - sealed, then an update's kernel put in place (log: $LOG.seal)..."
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
has "$LOG.seal" '^kernels: the keyring.s TPM copy sealed for it too \(PCR 9 '"$B"', as computed here from the bytes on the EFI system partition\): its first start unlocks the ring without the passphrase$' \
    "kernels try did not say the TPM copy was sealed for the new kernel's PCR 9 ($B): $(grep -a '^kernels: the keyring' "$LOG.seal.text" | head -1)"
mtype -i "$ESP" ::/kernel/tried 2>/dev/null | grep -qx b || fail "seal: \\kernel\\tried does not name B"
mtype -i "$ESP" ::/kernel/boot.state 2>/dev/null | grep -q '^good=a try=b left=1' || fail "seal: boot.state is not good=a try=b left=1"
echo "  sealed; kernel2.elf put in B's place, the copy sealed for PCR 9 = ${B%"${B#????????}"}..."

echo "tpm-update-test: second boot - the update's kernel, unlocked by the TPM (log: $LOG.next)..."
boot "$LOG.next" "see:[shell],ready see~~:[kernels],kernel,B,came,up \
$(keys 'keyring state') ret ~ $(keys 'kernels back') ret see~~:kernels:,kernel,A ~ $(keys 'echo == end ==') ret ~"
stopped "$LOG.next"
has "$LOG.next" '^== end ==$' "the second boot's steps did not all run"
has "$LOG.next" 'trying kernel B ' "next: the loader did not try kernel B"
[ "$(pcr9 "$LOG.next")" = "$B" ] || fail "next: the loader's PCR 9 is \"$(pcr9 "$LOG.next")\", not the one predicted ($B)"
has "$LOG.next" '^'"$PROMPT"'\[keyd\] unlocked by the TPM \(the copy sealed for this start: PCRs 0, 7, 9 as predicted\)$' \
    "keyd did not unlock the ring at the update's first start: $(grep -a '\[keyd\]' "$LOG.next.text" | grep -a TPM | head -2 | tr '\n' ' ')"
has "$LOG.next" '^keyring: unlocked$' "keyring state did not say unlocked at the update's first start"
has "$LOG.next" '^\[kernels\] kernel B came up: it is the good one now$' "next: kernel B was not marked good"
has "$LOG.next" '^kernels: kernel A \([0-9]+ KiB\), the kernel before kernel B, is tried again at the next start' "kernels back did not put A up again: $(grep -a '^kernels' "$LOG.next.text" | tail -2 | tr '\n' ' ')"
has "$LOG.next" '^'"$PROMPT"'\[keyd\] the TPM.s copy sealed again for this start, and for the next: PCR 9 will be '"$A"'$' \
    "kernels back: keyd did not seal a copy for A's PCR 9 ($A)"
has "$LOG.next" '^kernels: the keyring.s TPM copy sealed for it too \(PCR 9 '"$A"', ' "kernels back did not check the copy sealed for A"
mtype -i "$ESP" ::/kernel/boot.state 2>/dev/null | grep -q '^good=b try=a left=1' || fail "next: boot.state is not good=b try=a left=1 after kernels back"
echo "  the update's kernel measured as predicted; unlocked at its start with no passphrase; kernel A put up again"

echo "tpm-update-test: third boot - back to the kernel before, unlocked by the TPM (log: $LOG.back)..."
boot "$LOG.back" "see:[shell],ready see~~:[kernels],kernel,A,came,up \
$(keys 'kernels try boot/kernel2.elf') ret see~~:the,next,start,tries ~ $(keys 'echo == end ==') ret ~"
stopped "$LOG.back"
has "$LOG.back" '^== end ==$' "the third boot's steps did not all run"
has "$LOG.back" 'trying kernel A ' "back: the loader did not try kernel A"
[ "$(pcr9 "$LOG.back")" = "$A" ] || fail "back: the loader's PCR 9 is \"$(pcr9 "$LOG.back")\", not A's ($A)"
has "$LOG.back" '^'"$PROMPT"'\[keyd\] unlocked by the TPM \(the copy sealed for this start: PCRs 0, 7, 9 as predicted\)$' \
    "keyd did not unlock the ring at kernel A's start again: $(grep -a '\[keyd\]' "$LOG.back.text" | grep -a TPM | head -2 | tr '\n' ' ')"
has "$LOG.back" '^\[kernels\] kernel A came up: it is the good one now$' "back: kernel A was not marked good"
has "$LOG.back" '^'"$PROMPT"'\[keyd\] the TPM.s copy sealed again for this start, and for the next: PCR 9 will be '"$B"'$' "back: keyd did not seal for B again"
mtype -i "$ESP" ::/kernel/boot.state 2>/dev/null | grep -q '^good=a try=b left=1' || fail "back: boot.state is not good=a try=b left=1"
echo "  kernel A came back with no passphrase; kernel B put up once more"

echo "tpm-update-test: fourth boot - cut off as soon as the loader tries B (log: $LOG.cut)..."
rm -f "$LOG.cut"
( boot "$LOG.cut" "see~~:[shell],ready" ) &
cutting=$!
ticks=0
until grep -aq 'trying kernel B ' "$LOG.cut" 2>/dev/null || [ $ticks -ge 1200 ]; do
    sleep 0.1
    ticks=$((ticks + 1))
done
echo quit | nc -U -N "$LOG.cut.monitor" > /dev/null 2>&1
wait $cutting
tr -d '\r' < "$LOG.cut" > "$LOG.cut.text"
has "$LOG.cut" 'trying kernel B ' "cut: the loader did not try kernel B"
lacks "$LOG.cut" '\[kernels\]' "cut: the boot was not cut off before init said it came up"
mtype -i "$ESP" ::/kernel/boot.state 2>/dev/null | grep -q '^good=a try=b left=0' || fail "cut: boot.state is not good=a try=b left=0"
echo "  kernel B's start cut off: it never came up"

echo "tpm-update-test: fifth boot - the loader falls back to A; B's copy let go (log: $LOG.fallback)..."
boot "$LOG.fallback" "see:[shell],ready see~~:[kernels],kernel,B,was,tried \
$(keys 'keyring state') ret ~ $(keys 'echo == end ==') ret ~"
stopped "$LOG.fallback"
has "$LOG.fallback" '^== end ==$' "the fifth boot's steps did not all run"
has "$LOG.fallback" 'kernel B was tried and not marked good' "fallback: the loader did not go back to A"
[ "$(pcr9 "$LOG.fallback")" = "$A" ] || fail "fallback: the loader's PCR 9 is \"$(pcr9 "$LOG.fallback")\", not A's ($A)"
has "$LOG.fallback" '^'"$PROMPT"'\[keyd\] unlocked by the TPM \(PCRs 0, 7, 9 as when it was sealed\)$' "fallback: keyd did not unlock with A's own copy"
has "$LOG.fallback" '^\[kernels\] kernel B was tried and did not come up: kernel A stays the good one$' "fallback: kernels good did not tell the try failed"
has "$LOG.fallback" '^'"$PROMPT"'\[keyd\] the next start.s PCRs are this start.s: the copy sealed for another kernel.s start let go$' "fallback: keyd did not let go of B's copy"
has "$LOG.fallback" '^\[kernels\] the keyring keeps no TPM copy for kernel B.s start: it does not unlock the ring$' "fallback: kernels did not say B's copy is gone"
mtype -i "$ESP" ::/kernel/tried > /dev/null 2>&1 && fail "fallback: \\kernel\\tried is still there"
echo "  back to A with no passphrase; the copy for B, which never came up, let go"

echo "tpm-update-test: sixth boot - B put up by hand, no copy sealed for it any more (log: $LOG.unforeseen)..."
printf 'good=a try=b left=1            \n' > "$WORK/state.txt"
mcopy -o -i "$ESP" "$WORK/state.txt" ::/kernel/boot.state || fail "cannot write boot.state"
boot "$LOG.unforeseen" "see:[shell],ready see~~:[keyd],the,TPM ~ \
$(keys 'keyring state') ret ~ $(keys 'keyring unlock < pass') ret see~~:keyring:,unlocked ~ $(keys 'rm pass') ret ~ $(keys 'echo == end ==') ret ~"
stopped "$LOG.unforeseen"
has "$LOG.unforeseen" '^== end ==$' "the sixth boot's steps did not all run"
[ "$(pcr9 "$LOG.unforeseen")" = "$B" ] || fail "unforeseen: the loader's PCR 9 is \"$(pcr9 "$LOG.unforeseen")\", not B's ($B)"
lacks "$LOG.unforeseen" '\[keyd\] unlocked by the TPM' "keyd unlocked with the kernel whose copy was let go"
has "$LOG.unforeseen" '^'"$PROMPT"'\[keyd\] the TPM would not unseal the ring.s copy \(at the start: ' "keyd did not say the TPM refused at the start"
has "$LOG.unforeseen" '^keyring: locked$' "keyring state did not say locked with a kernel nobody sealed for"
has "$LOG.unforeseen" '^keyring: unlocked' "the passphrase did not unlock the ring"
for f in "$LOG.seal.err" "$LOG.next.err" "$LOG.back.err" "$LOG.cut.err" "$LOG.fallback.err" "$LOG.unforeseen.err"; do
    grep -aq "$PASSPHRASE" "$f" && fail "the passphrase is in $f"
done
rm -rf "$WORK"
echo "tpm-update-test: an update's kernel put in place by kernels try had the TPM's copy sealed for its PCR 9, as predicted and checked; its first start unlocked the ring with no passphrase; kernels back did the same for the kernel before; a start that fell back let go of the failed kernel's copy, and that kernel was then refused"
