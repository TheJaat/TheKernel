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
#               host computes, SHA-256(zeros, SHA-256(kernel2.elf));
#               \kernel\unrun names B until a start of it comes up
#   next        the loader tries kernel B: PCR 9 is the one predicted, and
#               keyd unlocks the ring at its start from the next start's
#               copy, no passphrase; `kernels` marks B good, and keyd
#               (KernelUp, PCR 9 checked) seals the first copy again for
#               B and lets go of the next start's copy
#   old         review, bug 3: the host puts A up by hand (no `kernels
#               back`): the kernel before no longer unseals the ring - the
#               passphrase unlocks it; then `kernels back` puts B up
#               again: keyd seals for B only because B is the kernel it
#               recorded when B came up
#   back        the loader tries B: unlocked from the copy for it. Before
#               it, the host swapped kernel A's file for another kernel's
#               (kernel3): `kernels back` is refused (review, bug 2: not
#               the kernel keyd recorded for A); `kernels try
#               boot/kernel.elf` puts A up properly
#   cut         QEMU quit as soon as the loader says it tries A: A never
#               comes up (its try taken off before it ran)
#   fallback    the loader goes back to B; at "up", `kernels good b` finds
#               \kernel\tried naming A - which boot.state no longer
#               says, the loader wrote try=- - and keyd lets go of the
#               copy sealed for A's start; `kernels back` is refused: A
#               never came up (\kernel\unrun)
#   unforeseen  the control: the host puts A up to be tried by hand, with
#               no `kernels try` - A's copy was let go, so PCR 9 is one
#               no copy is sealed for, and the TPM refuses at keyd's
#               start; the passphrase unlocks the ring (and A comes up)
#   attack      review, bug 1, with Secure Boot off: the host plays an
#               attacker with the disk - an evil kernel E in B's slot,
#               \kernel\tried "a", boot.state good=b, and a menu entry
#               that boots \kernel\kernel.elf (A, the real kernel) by
#               name with "slot=b" of its own. A unseals the ring; init
#               takes slot b; `kernels good b` takes it for a fallback
#               from A and asks keyd - which checks B's file against PCR
#               9, refuses, and seals nothing for E
#   evil        E booted as the good kernel: no copy unseals for it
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
# Two more (j102-kernel-1, review): a kernel swapped into a slot by hand,
# and an attacker's.
cp "$KERNEL" "$WORK/kernel3.elf" && printf 'j102-kernel-1: a kernel swapped in by hand' >> "$WORK/kernel3.elf" || fail "cannot make kernel3.elf"
cp "$KERNEL" "$WORK/evil.elf" && printf 'j102-kernel-1: an attacker' >> "$WORK/evil.elf" || fail "cannot make evil.elf"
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
K3=$(sha "$WORK/kernel3.elf")
E=$(sha "$WORK/evil.elf")
short() { echo "${1%"${1#????????}"}"; }
state() { mtype -i "$ESP" ::/kernel/boot.state 2>/dev/null | head -c 19; }
slotfile() { # slotfile NAME: what \kernel\NAME says, "none" if it is not there
    mtype -i "$ESP" "::/kernel/$1" 2>/dev/null || echo none
}

echo "tpm-update-test: first boot - sealed, then an update's kernel put in place (log: $LOG.seal)..."
boot "$LOG.seal" "see:[shell],ready see~~:[kernels],kernel,A \
$(keys 'keyring unlock < pass') ret see~~:keyring:,unlocked $(keys 'keyring make seal disk') ret see~~:keyring:,made \
$(keys 'keyring tpm seal') ret see~~:keyring: ~ $(keys 'echo == try ==') ret ~ \
$(keys 'kernels try boot/kernel2.elf') ret see~~:the,next,start,tries ~ $(keys 'echo == end ==') ret ~"
stopped "$LOG.seal"
has "$LOG.seal" '^== end ==$' "the first boot's steps did not all run"
[ "$(pcr9 "$LOG.seal")" = "$A" ] || fail "seal: the loader's PCR 9 is \"$(pcr9 "$LOG.seal")\", not SHA-256(zeros, SHA-256(kernel.elf)) = $A - is the firmware built with TPM 2.0 support?"
has "$LOG.seal" '^\[kernels\] kernel A: good$' "seal: kernels good a did not say A is good"
has "$LOG.seal" '^keyring: the master key sealed to the TPM \(PCRs 0, 7, 9\)' "keyring tpm seal did not seal"
has "$LOG.seal" '^kernels: kernel B is now boot/kernel2\.elf ' "kernels try did not put kernel2.elf in B's place"
has "$LOG.seal" '^'"$PROMPT"'\[keyd\] the TPM.s copy sealed again for this start, and for the next: PCR 9 will be '"$B"'$' \
    "keyd did not seal a copy for the next start's PCR 9 ($B): $(grep -a '\[keyd\] the TPM' "$LOG.seal.text" | tail -1)"
has "$LOG.seal" '^kernels: the keyring.s TPM copy sealed for it too \(PCR 9 '"$B"', as computed here from the bytes on the EFI system partition\): its first start unlocks the ring without the passphrase$' \
    "kernels try did not say the TPM copy was sealed for the new kernel's PCR 9 ($B): $(grep -a '^kernels: the keyring' "$LOG.seal.text" | head -1)"
[ "$(slotfile tried)" = b ] || fail "seal: \\kernel\\tried does not name B"
[ "$(slotfile unrun)" = b ] || fail "seal: \\kernel\\unrun does not name B"
[ "$(state)" = "good=a try=b left=1" ] || fail "seal: boot.state is \"$(state)\", not good=a try=b left=1"
echo "  sealed; kernel2.elf put in B's place, the copy sealed for PCR 9 = $(short "$B")..."

echo "tpm-update-test: second boot - the update's kernel, unlocked by the TPM (log: $LOG.next)..."
boot "$LOG.next" "see:[shell],ready see~~:[kernels],kernel,B,came,up \
$(keys 'keyring state') ret ~ $(keys 'echo == end ==') ret ~"
stopped "$LOG.next"
has "$LOG.next" '^== end ==$' "the second boot's steps did not all run"
has "$LOG.next" 'trying kernel B ' "next: the loader did not try kernel B"
[ "$(pcr9 "$LOG.next")" = "$B" ] || fail "next: the loader's PCR 9 is \"$(pcr9 "$LOG.next")\", not the one predicted ($B)"
has "$LOG.next" '^'"$PROMPT"'\[keyd\] unlocked by the TPM \(the copy sealed for this start: PCRs 0, 7, 9 as predicted\)$' \
    "keyd did not unlock the ring at the update's first start: $(grep -a '\[keyd\]' "$LOG.next.text" | grep -a TPM | head -2 | tr '\n' ' ')"
has "$LOG.next" '^keyring: unlocked$' "keyring state did not say unlocked at the update's first start"
has "$LOG.next" '^\[kernels\] kernel B came up: it is the good one now$' "next: kernel B was not marked good"
has "$LOG.next" '^'"$PROMPT"'\[keyd\] kernel B came up \(PCR 9 checked\): the TPM.s copy sealed again for this start - the kernel before no longer unseals it$' \
    "next: keyd did not seal the first copy again for B (review, bug 3): $(grep -a '\[keyd\] kernel' "$LOG.next.text" | head -2 | tr '\n' ' ')"
has "$LOG.next" '^'"$PROMPT"'\[keyd\] kernel B came up \(PCR 9 checked\): the copy sealed for another kernel.s start let go$' "next: keyd did not let go of the next start's copy"
[ "$(state)" = "good=b try=- left=0" ] || fail "next: boot.state is \"$(state)\", not good=b try=- left=0"
[ "$(slotfile tried)" = none ] || fail "next: \\kernel\\tried is still there"
[ "$(slotfile unrun)" = none ] || fail "next: \\kernel\\unrun is still there"
echo "  the update's kernel measured as predicted; unlocked at its start with no passphrase; the first copy sealed again for it"

echo "tpm-update-test: third boot - the kernel before, put up by hand, no longer unseals (log: $LOG.old)..."
printf 'good=b try=a left=1            \n' > "$WORK/state.txt"
mcopy -o -i "$ESP" "$WORK/state.txt" ::/kernel/boot.state || fail "cannot write boot.state"
boot "$LOG.old" "see:[shell],ready see~~:[kernels],kernel,A,came,up \
$(keys 'keyring state') ret ~ $(keys 'keyring unlock < pass') ret see~~:keyring:,unlocked ~ \
$(keys 'kernels back') ret see~~:kernels:,kernel,B ~ $(keys 'echo == end ==') ret ~"
stopped "$LOG.old"
has "$LOG.old" '^== end ==$' "the third boot's steps did not all run"
[ "$(pcr9 "$LOG.old")" = "$A" ] || fail "old: the loader's PCR 9 is \"$(pcr9 "$LOG.old")\", not A's ($A)"
lacks "$LOG.old" '\[keyd\] unlocked by the TPM' "old: the kernel before unsealed the ring after the update came up (review, bug 3)"
has "$LOG.old" '^'"$PROMPT"'\[keyd\] the TPM would not unseal the ring.s copy \(at the start: ' "old: keyd did not say the TPM refused at the start"
has "$LOG.old" '^keyring: locked$' "old: keyring state did not say locked"
has "$LOG.old" '^kernels: kernel B \([0-9]+ KiB\), the kernel before kernel A, is tried again at the next start' "old: kernels back did not put B up again: $(grep -a '^kernels' "$LOG.old.text" | tail -2 | tr '\n' ' ')"
has "$LOG.old" '^'"$PROMPT"'\[keyd\] the TPM.s copy sealed again for this start, and for the next: PCR 9 will be '"$B"'$' "old: kernels back: keyd did not seal a copy for B's PCR 9 ($B)"
has "$LOG.old" '^kernels: the keyring.s TPM copy sealed for it too \(PCR 9 '"$B"', ' "old: kernels back did not check the copy sealed for B"
[ "$(state)" = "good=a try=b left=1" ] || fail "old: boot.state is \"$(state)\", not good=a try=b left=1 after kernels back"
echo "  the kernel before asked for the passphrase; kernels back put B, the recorded kernel, up again"

echo "tpm-update-test: fourth boot - B again; kernel A's file swapped, and kernels back refused (log: $LOG.back)..."
mcopy -o -i "$ESP" "$WORK/kernel3.elf" ::/kernel/kernel.elf || fail "cannot swap kernel A's file"
boot "$LOG.back" "see:[shell],ready see~~:[kernels],kernel,B,came,up \
$(keys 'echo == back ==') ret ~ $(keys 'kernels back') ret see~~:kernels: ~ \
$(keys 'echo == try ==') ret ~ $(keys 'kernels try boot/kernel.elf') ret see~~:the,next,start,tries ~ $(keys 'echo == end ==') ret ~"
stopped "$LOG.back"
has "$LOG.back" '^== end ==$' "the fourth boot's steps did not all run"
has "$LOG.back" 'trying kernel B ' "back: the loader did not try kernel B"
[ "$(pcr9 "$LOG.back")" = "$B" ] || fail "back: the loader's PCR 9 is \"$(pcr9 "$LOG.back")\", not B's ($B)"
has "$LOG.back" '^'"$PROMPT"'\[keyd\] unlocked by the TPM \(the copy sealed for this start: PCRs 0, 7, 9 as predicted\)$' \
    "back: keyd did not unlock the ring at kernel B's start: $(grep -a '\[keyd\]' "$LOG.back.text" | grep -a TPM | head -2 | tr '\n' ' ')"
has "$LOG.back" '^\[kernels\] kernel B came up: it is the good one now$' "back: kernel B was not marked good"
has "$LOG.back" '^kernels: keyd refused it: kernel A.s file is not the one recorded when it last came up: it changed since - not put up to be tried \(the good kernel stays\)$' \
    "back: kernels back with kernel A's file swapped was not refused (review, bug 2): $(grep -a '^kernels' "$LOG.back.text" | head -3 | tr '\n' ' ')"
lacks "$LOG.back" 'PCR 9 will be '"$K3" "back: keyd sealed a copy for the swapped-in kernel"
has "$LOG.back" '^kernels: kernel A is now boot/kernel\.elf ' "back: kernels try did not put kernel.elf in A's place"
has "$LOG.back" '^'"$PROMPT"'\[keyd\] the TPM.s copy sealed again for this start, and for the next: PCR 9 will be '"$A"'$' "back: keyd did not seal for A"
[ "$(state)" = "good=b try=a left=1" ] || fail "back: boot.state is \"$(state)\", not good=b try=a left=1"
echo "  kernel B came back with no passphrase; kernels back refused a swapped kernel A; kernels try put A up"

echo "tpm-update-test: fifth boot - cut off as soon as the loader tries A (log: $LOG.cut)..."
rm -f "$LOG.cut"
( boot "$LOG.cut" "see~~:[shell],ready" ) &
cutting=$!
ticks=0
until grep -aq 'trying kernel A ' "$LOG.cut" 2>/dev/null || [ $ticks -ge 1200 ]; do
    sleep 0.1
    ticks=$((ticks + 1))
done
echo quit | nc -U -N "$LOG.cut.monitor" > /dev/null 2>&1
wait $cutting
tr -d '\r' < "$LOG.cut" > "$LOG.cut.text"
has "$LOG.cut" 'trying kernel A ' "cut: the loader did not try kernel A"
lacks "$LOG.cut" '\[kernels\]' "cut: the boot was not cut off before init said it came up"
[ "$(state)" = "good=b try=a left=0" ] || fail "cut: boot.state is \"$(state)\", not good=b try=a left=0"
echo "  kernel A's start cut off: it never came up"

echo "tpm-update-test: sixth boot - the loader falls back to B; A's copy let go (log: $LOG.fallback)..."
boot "$LOG.fallback" "see:[shell],ready see~~:[kernels],kernel,A,was,tried \
$(keys 'keyring state') ret ~ $(keys 'echo == back ==') ret ~ $(keys 'kernels back') ret see~~:kernels: ~ $(keys 'echo == end ==') ret ~"
stopped "$LOG.fallback"
has "$LOG.fallback" '^== end ==$' "the sixth boot's steps did not all run"
has "$LOG.fallback" 'kernel A was tried and not marked good' "fallback: the loader did not go back to B"
[ "$(pcr9 "$LOG.fallback")" = "$B" ] || fail "fallback: the loader's PCR 9 is \"$(pcr9 "$LOG.fallback")\", not B's ($B)"
has "$LOG.fallback" '^'"$PROMPT"'\[keyd\] unlocked by the TPM \(PCRs 0, 7, 9 as when it was sealed\)$' "fallback: keyd did not unlock with B's own copy"
has "$LOG.fallback" '^\[kernels\] kernel A was tried and did not come up: kernel B stays the good one$' "fallback: kernels good did not tell the try failed"
has "$LOG.fallback" '^'"$PROMPT"'\[keyd\] kernel B came up \(PCR 9 checked\): the copy sealed for another kernel.s start let go$' "fallback: keyd did not let go of A's copy"
lacks "$LOG.fallback" 'sealed again for this start, and for the next' "fallback: a copy was sealed at the fallback (review, bug 1)"
has "$LOG.fallback" '^\[kernels\] no TPM copy for kernel A.s start is left: it does not unlock the ring$' "fallback: kernels did not say A's copy is gone"
has "$LOG.fallback" '^kernels: kernel A never came up' "fallback: kernels back put up a kernel that never came up: $(grep -a '^kernels' "$LOG.fallback.text" | tail -1)"
[ "$(slotfile tried)" = none ] || fail "fallback: \\kernel\\tried is still there"
[ "$(slotfile unrun)" = a ] || fail "fallback: \\kernel\\unrun does not name A, which never came up"
[ "$(state)" = "good=b try=- left=0" ] || fail "fallback: boot.state is \"$(state)\", not good=b try=- left=0"
echo "  back to B with no passphrase; the copy for A, which never came up, let go; kernels back refused it"

echo "tpm-update-test: seventh boot - A put up by hand, no copy sealed for it any more (log: $LOG.unforeseen)..."
printf 'good=b try=a left=1            \n' > "$WORK/state.txt"
mcopy -o -i "$ESP" "$WORK/state.txt" ::/kernel/boot.state || fail "cannot write boot.state"
boot "$LOG.unforeseen" "see:[shell],ready see~~:[kernels],kernel,A \
$(keys 'keyring state') ret ~ $(keys 'keyring unlock < pass') ret see~~:keyring:,unlocked ~ $(keys 'echo == end ==') ret ~"
stopped "$LOG.unforeseen"
has "$LOG.unforeseen" '^== end ==$' "the seventh boot's steps did not all run"
[ "$(pcr9 "$LOG.unforeseen")" = "$A" ] || fail "unforeseen: the loader's PCR 9 is \"$(pcr9 "$LOG.unforeseen")\", not A's ($A)"
lacks "$LOG.unforeseen" '\[keyd\] unlocked by the TPM' "keyd unlocked with the kernel whose copy was let go"
has "$LOG.unforeseen" '^'"$PROMPT"'\[keyd\] the TPM would not unseal the ring.s copy \(at the start: ' "keyd did not say the TPM refused at the start"
has "$LOG.unforeseen" '^keyring: locked$' "keyring state did not say locked with a kernel nobody sealed for"
has "$LOG.unforeseen" '^keyring: unlocked' "the passphrase did not unlock the ring"
has "$LOG.unforeseen" '^'"$PROMPT"'\[keyd\] the TPM.s copy sealed again \(the TPM would not unseal it: the PCRs changed\), to PCRs 0, 7, 9 as they are now$' "unforeseen: the first copy was not sealed again for A after the passphrase"
echo "  kernel A, put up by hand, asked for the passphrase; A's copy sealed after it"

echo "tpm-update-test: eighth boot - an attacker's menu entry, tried and boot.state; E in B's slot (log: $LOG.attack)..."
mcopy -o -i "$ESP" "$WORK/evil.elf" ::/kernel/kernel-b.elf || fail "cannot put E in B's slot"
printf 'a\n' > "$WORK/tried.txt"
mcopy -o -i "$ESP" "$WORK/tried.txt" ::/kernel/tried || fail "cannot write tried"
printf 'good=b try=- left=0            \n' > "$WORK/state.txt"
mcopy -o -i "$ESP" "$WORK/state.txt" ::/kernel/boot.state || fail "cannot write boot.state"
printf 'timeout 0\nentry TheTaaJ | \\kernel\\kernel.elf | slot=b\n' > "$WORK/menu.cfg"
mcopy -o -i "$ESP" "$WORK/menu.cfg" ::/kernel/menu.cfg || fail "cannot write menu.cfg"
boot "$LOG.attack" "see:[shell],ready see~~:kernels:,kernel,B ~ \
$(keys 'keyring state') ret ~ $(keys 'echo == end ==') ret ~"
stopped "$LOG.attack"
has "$LOG.attack" '^== end ==$' "the eighth boot's steps did not all run"
[ "$(pcr9 "$LOG.attack")" = "$A" ] || fail "attack: the loader's PCR 9 is \"$(pcr9 "$LOG.attack")\", not A's ($A)"
has "$LOG.attack" 'command line   slot=b$' "attack: the menu entry's slot=b was not the kernel's command line"
has "$LOG.attack" '^'"$PROMPT"'\[keyd\] unlocked by the TPM \(PCRs 0, 7, 9 as when it was sealed\)$' "attack: the real kernel A did not unseal the ring"
has "$LOG.attack" '^'"$PROMPT"'\[keyd\] refused \(at the kernel.s start\): kernel B.s file is not the kernel running: PCR 9 is '"$A"', that file would give '"$E"'$' \
    "attack: keyd did not refuse kernels good b with E in B's slot (review, bug 1): $(grep -a '\[keyd\]' "$LOG.attack.text" | tail -3 | tr '\n' ' ')"
has "$LOG.attack" '^kernels: the slot on the command line, B, is not the kernel running - nothing changed \(kernel B.s file is not the kernel running: ' "attack: kernels did not say why nothing changed"
lacks "$LOG.attack" 'PCR 9 will be '"$E" "attack: keyd sealed a copy for E (review, bug 1)"
lacks "$LOG.attack" 'sealed again for this start, and for the next' "attack: keyd sealed a copy for the next start"
[ "$(slotfile tried)" = a ] || fail "attack: \\kernel\\tried changed"
[ "$(state)" = "good=b try=- left=0" ] || fail "attack: boot.state changed to \"$(state)\""
echo "  kernels good b refused: B's file is not the kernel PCR 9 measured; nothing sealed for E"

echo "tpm-update-test: ninth boot - E booted as the good kernel (log: $LOG.evil)..."
mdel -i "$ESP" ::/kernel/menu.cfg || fail "cannot take the menu away"
boot "$LOG.evil" "see:[shell],ready see~~:[keyd],the,TPM ~ \
$(keys 'keyring state') ret ~ $(keys 'echo == end ==') ret ~"
stopped "$LOG.evil"
has "$LOG.evil" '^== end ==$' "the ninth boot's steps did not all run"
[ "$(pcr9 "$LOG.evil")" = "$E" ] || fail "evil: the loader's PCR 9 is \"$(pcr9 "$LOG.evil")\", not E's ($E)"
lacks "$LOG.evil" '\[keyd\] unlocked by the TPM' "evil: E unsealed the ring (review, bug 1)"
has "$LOG.evil" '^'"$PROMPT"'\[keyd\] the TPM would not unseal the ring.s copy \(at the start: ' "evil: keyd did not say the TPM refused E"
has "$LOG.evil" '^keyring: locked$' "evil: keyring state did not say locked under E"
echo "  E asked for the passphrase: no copy was ever sealed for it"

for f in "$LOG.seal.err" "$LOG.next.err" "$LOG.old.err" "$LOG.back.err" "$LOG.cut.err" "$LOG.fallback.err" "$LOG.unforeseen.err" "$LOG.attack.err" "$LOG.evil.err"; do
    grep -aq "$PASSPHRASE" "$f" && fail "the passphrase is in $f"
done
rm -rf "$WORK"
echo "tpm-update-test: an update's kernel put in place by kernels try had the TPM's copy sealed for its PCR 9, as predicted and checked; its first start unlocked the ring with no passphrase and sealed the first copy again, so the kernel before no longer unsealed it; kernels back sealed only for the kernel recorded when it came up; a start that fell back let go of the failed kernel's copy, and that kernel was then refused; an attacker's menu entry, tried and boot.state got nothing sealed for their kernel, which then could not unseal"
