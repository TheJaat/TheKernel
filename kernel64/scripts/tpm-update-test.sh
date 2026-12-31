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
#   hang        third review: the loader tries kernel B, in a recovery
#               start (a menu entry booting the default kernel with
#               "recovery"): keyd unlocks the ring by the copy for B's
#               start, but init never says B came up - as a B that hangs
#               before "up". Left up three minutes: keyd ends no copy
#               by itself (a timer did, after 120 s, and the fallback
#               then asked for the passphrase)
#   hangback    the loader gives up on B: kernel A, unlocked by its own
#               copy with no passphrase; `kernels good a` ends B's copy,
#               and `kernels try boot/kernel2.elf` puts B up again
#   next        the loader tries kernel B: PCR 9 is the one predicted, and
#               keyd unlocks the ring at its start from the next start's
#               copy, no passphrase; `kernels` has keyd check B (KernelUp,
#               PCR 9) and record it, marks B good, then has keyd settle
#               the copies (KernelSettle): the first sealed again for B,
#               the TPM's epoch moved on, the next start's copy let go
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
#   rollback    second review: the host puts A up to be tried by hand and
#               puts back /var/keys/ring.tpm as the first boot left it -
#               sealed for A, PCRs 0, 4 and 7 as they are, PCR 9 A's: what
#               a snapshot or a disk image of then holds. The epoch moved
#               on since: keyd refuses it at its start without asking the
#               TPM (which refuses it too: tpm2's tests); the passphrase
#               unlocks the ring and the copy is sealed again
#   attack      review, bug 1, with Secure Boot off: the host plays an
#               attacker with the disk - an evil kernel E in B's slot,
#               \kernel\tried "a", boot.state good=b, and a menu entry
#               that boots \kernel\kernel.elf (A, the real kernel) by
#               name with "slot=b" of its own. A unseals the ring; init
#               takes slot b; `kernels good b` takes it for a fallback
#               from A and asks keyd - which checks B's file against PCR
#               9, refuses, and seals nothing for E
#   evil        E booted as the good kernel: no copy unseals for it
#   loader      second review, with Secure Boot off: the real kernel A as
#               the good one, but another loader (the build's with bytes
#               after its end - one that measures the real kernel into
#               PCR 9 as ours does, and could then start any): PCR 9 is
#               A's, PCR 4 - the firmware's measurement of the loader -
#               is not, and the TPM refuses
#   control     the build's loader put back: A unseals the ring again
#   undefined   third review: the host undefines keyd's TPM counter (as
#               another system on the machine could): the ring's file
#               records the epoch, so keyd tries no copy and says why;
#               the passphrase unlocks the ring, and keyd seals again
#   redefined   the copy sealed then unlocks the ring by the TPM; and
#               `tpmcheck pcrs` says PCRs 0, 4 and 7, for the host's copies
#   planted     fifth review: the host stages a first copy for the epoch
#               above the counter holding another ring's master key (as
#               one planted would): keyd does not roll it forward - it
#               unseals, but not to this ring - so the counter does not
#               move, and the copy in place unlocks the ring
#   dead        the host increments the counter (the copy in place ended,
#               as a seal cut off part of the way through its increments
#               leaves it) and stages a first copy above it: keyd unlocks
#               the ring by the staged copy and rolls it forward - no
#               passphrase
#
# Then an upgrade (fourth review), on a disk and a TPM of its own: the
# host (tools/tpm-legacy, through swtpm's TCP port) makes a version 2 ring
# with a kept key, as the older keyring left one, and the
# copies j102-reseal-1's keyd left - no epoch, PCRs 0, 7, 9: the first
# for A, the next for kernel2.elf in B's slot, B being tried - as that
# keyd's `kernels try` would have:
#
#   upgrade     B starts with this keyd: unlocked by the old next copy;
#               `kernels good b`, and KernelSettle seals the first copy
#               anew - with the TPM's epoch - and the old next copy goes
#               (the fourth review's bug: the old first copy was removed
#               at the unlock, KernelSettle found none, and every start
#               asked for the passphrase)
#   upgraded    B again: unlocked by the TPM, by the copy sealed then
#
# Then, from the host: the passphrase is in no log. Without swtpm it says
# so and passes.
#
#   usage: tpm-update-test.sh DISK LOG
#
# DISK is a test disk (make-test-disk, put-boot: /boot has the kernel).
# In the environment: OVMF (the firmware's code, built with TPM 2.0
# support), OVMF_VARS (its variables, copied), LOADER (BOOTX64.EFI),
# KERNEL (kernel.elf), MKFS_FAT, TFSTOOL, TPM_LEGACY (tools/tpm-legacy);
# TPM_DEVICE, QEMU's TPM device: tpm-tis (the default: the FIFO
# interface) or tpm-crb (the CRB interface, tpm-crb-1) - the same checks
# with either.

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
TPM_LEGACY=${TPM_LEGACY:?tpm-legacy}
TPM_DEVICE=${TPM_DEVICE:-tpm-tis}
PASSPHRASE=tpm-update-passphrase
WORK="$LOG.work"
DRIVE=$WORK/drive
ESP="$DRIVE@@1M"
# The TPM's state and the firmware's variables (the upgrade's own later).
TPMSTATE=$WORK/state
VARS=$WORK/vars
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

# The disk: as ab-test.sh makes it - 64 MiB of EFI system partition, A
# and B the build's kernel, A good. No signatures: Secure Boot is off.
"$MKFS_FAT" -C -n TAAJESP "$WORK/esp" 65536 > /dev/null || fail "cannot make the EFI system partition"
mmd -i "$WORK/esp" ::/EFI ::/EFI/BOOT ::/kernel || fail "mmd"
mcopy -i "$WORK/esp" "$LOADER" ::/EFI/BOOT/BOOTX64.EFI && mcopy -i "$WORK/esp" "$KERNEL" ::/kernel/kernel.elf \
    && mcopy -i "$WORK/esp" "$KERNEL" ::/kernel/kernel-b.elf || fail "mcopy"
printf 'good=a try=- left=0            \n' > "$WORK/state.txt"
mcopy -i "$WORK/esp" "$WORK/state.txt" ::/kernel/boot.state || fail "mcopy boot.state"
"$TFSTOOL" gpt "$DRIVE" "$DISK" "$WORK/esp" || fail "tfstool could not make the disk"
cp "$OVMF_VARS" "$VARS" || fail "cannot copy the firmware's variables"

# boot LOG STEPS: one boot of the disk with the TPM - the same state
# directory each time, so the TPM is the same machine's.
boot() {
    swtpm socket --tpm2 --tpmstate "dir=$TPMSTATE" --ctrl "type=unixio,path=$WORK/swtpm.sock" --terminate --log "file=$WORK/swtpm.log" &
    swtpm=$!
    ticks=0
    until [ -S "$WORK/swtpm.sock" ] || [ $ticks -ge 50 ]; do
        sleep 0.1
        ticks=$((ticks + 1))
    done
    [ -S "$WORK/swtpm.sock" ] || fail "swtpm did not start"
    machine="-machine q35 -drive if=pflash,format=raw,unit=0,readonly=on,file=$OVMF -drive if=pflash,format=raw,unit=1,file=$VARS"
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
pcr9() { # the PCR 9 the loader said it measured: the first whole value -
    # the firmware's console and COM1 both reach the log, and their copies
    # of the loader's line can interleave ("   measured ... PCR 9 is
    # measured ... PCR 9 is 3342..."), which a check anchored at the
    # line's start missed (j102-kernel-1's final run); and the copies can
    # cut the words too ("PCR 9 is 9 is 9a22...", the third review's run):
    # the first 64 hex digits after "PCR " and anything up to " is " -
    # or "is  " (j102-pkg-1's run: "PCR 9 is  measured ... PCR 9 is
    # 640e...", a cut copy's space left before the value)
    grep -aoE 'PCR ([^ ]* )*is +[0-9a-f]{64}' "$1.text" | head -1 | grep -oE '[0-9a-f]{64}$'
}

# tried FILE SLOT RECOVERY WHY: the loader started kernel SLOT as its
# try - told by the kernel's own "command line ... slot=" line, not by
# the loader's "trying kernel B (it boots this once unless marked
# good)". OVMF writes that line to both of its consoles, COM1 and the
# virtio console (qemu-boot.sh, K280), and both chardevs append to the
# one log, so the two copies interleave and any part of either can be
# cut: "trying kernel rying kernel B (it" (stack-night-3), "kernel B (it
# bo boots" (stack-batch-1's first test64), and in its second test64
# "trying kernel rnel B (it boots ..." with "...sig): bB (it boots ..."
# two lines on (no "kernel B (it" left whole; the back boot, on a quiet
# host) - matching a smaller piece each time only waits for the next
# cut. The kernel's line comes after ExitBootServices, on COM1 alone
# (vconsole takes the log later, never both at once), so it is whole;
# the loader puts slot= there for the kernel it boots, and with boot.state
# naming SLOT as the try (each boot's state is set and checked) that
# kernel is the try. Its coming up is checked by each boot's "[kernels]
# kernel B came up" (the hang boot's B never does: hangback checks
# "was tried and did not come up").
tried() {
    has "$1" '^  command line   '"$3"'slot='"$2"'$' "$4: $(grep -a 'command line' "$1.text" | head -1)"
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
# The TaajFS partition inside the drive (second review: a file of keyd's
# kept and put back, as a snapshot would): its first byte, from the GPT's
# second entry, and its length, the disk image's.
FS_AT=$(python3 -I -c '
import sys
d = open(sys.argv[1], "rb").read(2048)
print(int.from_bytes(d[1024 + 128 + 32:1024 + 128 + 40], "little") * 512)' "$DRIVE")
FS_BYTES=$(stat -c %s "$DISK")
fsget() { # fsget NAME OUT: a file of the drive's TaajFS
    dd if="$DRIVE" of="$WORK/fs" bs=1M iflag=skip_bytes,count_bytes skip="$FS_AT" count="$FS_BYTES" status=none || fail "cannot read the TaajFS partition"
    "$TFSTOOL" get "$WORK/fs" "$1" > "$2" || fail "cannot get $1"
    rm -f "$WORK/fs"
}
fsthere() { # fsthere NAME: whether the drive's TaajFS has the file (its
    # directory listed: a listing that fails is a failure, not "absent")
    dd if="$DRIVE" of="$WORK/fs" bs=1M iflag=skip_bytes,count_bytes skip="$FS_AT" count="$FS_BYTES" status=none || fail "cannot read the TaajFS partition"
    "$TFSTOOL" ls "$WORK/fs" "${1%/*}" > "$WORK/fs.ls" || fail "cannot list ${1%/*}"
    rm -f "$WORK/fs"
    awk -v name="${1##*/}" '$1 == name { found = 1 } END { exit !found }' "$WORK/fs.ls"
    there=$?
    rm -f "$WORK/fs.ls"
    return $there
}
fsput() { # fsput NAME FILE: a file of the drive's TaajFS replaced
    dd if="$DRIVE" of="$WORK/fs" bs=1M iflag=skip_bytes,count_bytes skip="$FS_AT" count="$FS_BYTES" status=none || fail "cannot read the TaajFS partition"
    "$TFSTOOL" rm "$WORK/fs" "$1" > /dev/null 2>&1
    "$TFSTOOL" put "$WORK/fs" "$1" "$2" > /dev/null || fail "cannot put $1"
    dd if="$WORK/fs" of="$DRIVE" bs=1M oflag=seek_bytes seek="$FS_AT" conv=notrunc status=none || fail "cannot write the TaajFS partition"
    rm -f "$WORK/fs"
}

echo "tpm-update-test ($TPM_DEVICE): first boot - sealed, then an update's kernel put in place (log: $LOG.seal)..."
boot "$LOG.seal" "see:[shell],ready see~~:[kernels],kernel,A \
$(keys 'keyring unlock < pass') ret see~~:keyring:,unlocked $(keys 'keyring make seal disk') ret see~~:keyring:,made \
$(keys 'keyring tpm seal') ret see~~:keyring: ~ $(keys 'echo == try ==') ret ~ \
$(keys 'kernels try boot/kernel2.elf') ret see~~:the,next,start,tries ~ $(keys 'echo == end ==') ret ~"
stopped "$LOG.seal"
has "$LOG.seal" '^== end ==$' "the first boot's steps did not all run"
[ "$(pcr9 "$LOG.seal")" = "$A" ] || fail "seal: the loader's PCR 9 is \"$(pcr9 "$LOG.seal")\", not SHA-256(zeros, SHA-256(kernel.elf)) = $A - is the firmware built with TPM 2.0 support?"
has "$LOG.seal" '^\[kernels\] kernel A: good$' "seal: kernels good a did not say A is good"
has "$LOG.seal" '^keyring: the master key sealed to the TPM \(PCRs 0, 4, 7, 9, and its counter\)' "keyring tpm seal did not seal"
has "$LOG.seal" '^kernels: kernel B is now boot/kernel2\.elf ' "kernels try did not put kernel2.elf in B's place"
has "$LOG.seal" '^'"$PROMPT"'\[keyd\] the TPM.s copy sealed again for this start, and for the next: PCR 9 will be '"$B"'$' \
    "keyd did not seal a copy for the next start's PCR 9 ($B): $(grep -a '\[keyd\] the TPM' "$LOG.seal.text" | tail -1)"
has "$LOG.seal" '^kernels: the keyring.s TPM copy sealed for it too \(PCR 9 '"$B"', as computed here from the bytes on the EFI system partition\): its first start unlocks the ring without the passphrase$' \
    "kernels try did not say the TPM copy was sealed for the new kernel's PCR 9 ($B): $(grep -a '^kernels: the keyring' "$LOG.seal.text" | head -1)"
[ "$(slotfile tried)" = b ] || fail "seal: \\kernel\\tried does not name B"
[ "$(slotfile unrun)" = b ] || fail "seal: \\kernel\\unrun does not name B"
[ "$(state)" = "good=a try=b left=1" ] || fail "seal: boot.state is \"$(state)\", not good=a try=b left=1"
# The first copy as this boot left it - sealed for A - kept, as a
# snapshot or a disk image of now would keep it (the rollback boot).
fsget var/keys/ring.tpm "$WORK/first.tpm"
[ "$(head -c 8 "$WORK/first.tpm")" = TAAJTPM1 ] || fail "seal: no TPM copy in /var/keys/ring.tpm"
grep -aq TPME "$WORK/first.tpm" || fail "seal: the first copy is not bound to the TPM's epoch (no TPME object in it)"
echo "  sealed; kernel2.elf put in B's place, the copy sealed for PCR 9 = $(short "$B")..."

echo "tpm-update-test: B tried in a recovery start, never up, left three minutes (log: $LOG.hang)..."
printf 'timeout 0\nentry Recovery | default | recovery\n' > "$WORK/menu.cfg"
mcopy -o -i "$ESP" "$WORK/menu.cfg" ::/kernel/menu.cfg || fail "cannot write menu.cfg"
# Two waits of ninety seconds for the line keyd's own settle printed: it
# never comes now (with the timer it came after 120 s, ending the wait).
SETTLED="see~~:[keyd],the,TPM's,copy,sealed,again,for,this,start"
boot "$LOG.hang" "see:[shell],ready see~~:[keyd],unlocked,by,the,TPM $SETTLED $SETTLED \
$(keys 'keyring state') ret ~ $(keys 'echo == end ==') ret ~"
stopped "$LOG.hang"
has "$LOG.hang" '^== end ==$' "the hang boot's steps did not all run"
tried "$LOG.hang" b "recovery " "hang: the loader did not try kernel B in a recovery start"
has "$LOG.hang" '^\[init\] a recovery start' "hang: init did not see a recovery start"
[ "$(pcr9 "$LOG.hang")" = "$B" ] || fail "hang: the loader's PCR 9 is \"$(pcr9 "$LOG.hang")\", not B's ($B)"
has "$LOG.hang" '^'"$PROMPT"'\[keyd\] unlocked by the TPM \(the copy sealed for this start: PCRs as predicted\)$' \
    "hang: keyd did not unlock by the copy for B's start: $(grep -a '\[keyd\]' "$LOG.hang.text" | head -3 | tr '\n' ' ')"
lacks "$LOG.hang" '\[kernels\]' "hang: kernels ran in a recovery start"
lacks "$LOG.hang" 'sealed again for this start' "hang: keyd sealed the first copy for B by itself, though B never came up (third review): A's copy is ended"
lacks "$LOG.hang" '\[keyd\] .*let go' "hang: keyd let a copy go by itself, though B never came up"
has "$LOG.hang" '^keyring: unlocked$' "hang: keyring state did not say unlocked"
[ "$(state)" = "good=a try=b left=0" ] || fail "hang: boot.state is \"$(state)\", not good=a try=b left=0"
mdel -i "$ESP" ::/kernel/menu.cfg || fail "cannot take the menu away"
echo "  B unlocked by its copy, never up for three minutes: no copy sealed or ended"

echo "tpm-update-test: the loader gives up on B - A unlocks with no passphrase (log: $LOG.hangback)..."
boot "$LOG.hangback" "see:[shell],ready see~~:[kernels],kernel,B,was,tried \
$(keys 'keyring state') ret ~ $(keys 'echo == try ==') ret ~ \
$(keys 'kernels try boot/kernel2.elf') ret see~~:the,next,start,tries ~ $(keys 'echo == end ==') ret ~"
stopped "$LOG.hangback"
has "$LOG.hangback" '^== end ==$' "the hangback boot's steps did not all run"
# The loader gave up on B: told by the kernel's own line, as `tried`
# tells a try - A booted ("slot=a", on COM1 alone), with boot.state
# naming B as a try with no start left (the hang boot's check) and
# "[kernels] kernel B was tried and did not come up" below. Not by the
# loader's "  kernel B was tried and not marked good: booting kernel A":
# OVMF writes it to both its consoles, and the copies cut each other
# anywhere ("  kernel ernel B was tried ...", j102-pkg-1's run) - the
# piece this matched before was only waiting for its cut (test-robust-1).
has "$LOG.hangback" '^  command line   slot=a$' "hangback: the loader did not give up on B (kernel A not booted: $(grep -a 'command line' "$LOG.hangback.text" | head -1))"
[ "$(pcr9 "$LOG.hangback")" = "$A" ] || fail "hangback: the loader's PCR 9 is \"$(pcr9 "$LOG.hangback")\", not A's ($A)"
has "$LOG.hangback" '^'"$PROMPT"'\[keyd\] unlocked by the TPM \(PCRs as when it was sealed\)$' \
    "hangback: A's own copy did not unlock the ring after B hung (third review): $(grep -a '\[keyd\]' "$LOG.hangback.text" | head -3 | tr '\n' ' ')"
has "$LOG.hangback" '^keyring: unlocked$' "hangback: keyring state did not say unlocked"
has "$LOG.hangback" '^\[kernels\] kernel B was tried and did not come up: kernel A stays the good one$' "hangback: kernels good did not tell the try failed"
has "$LOG.hangback" '^'"$PROMPT"'\[keyd\] the TPM.s copy sealed again for this start, and for the next: PCR 9 will be '"$B"'$' "hangback: kernels try did not seal for B again"
[ "$(slotfile tried)" = b ] || fail "hangback: \\kernel\\tried does not name B"
[ "$(slotfile unrun)" = b ] || fail "hangback: \\kernel\\unrun does not name B"
[ "$(state)" = "good=a try=b left=1" ] || fail "hangback: boot.state is \"$(state)\", not good=a try=b left=1"
echo "  back to A with no passphrase; B's copy ended, and B put up again"

echo "tpm-update-test: second boot - the update's kernel, unlocked by the TPM (log: $LOG.next)..."
boot "$LOG.next" "see:[shell],ready see~~:[kernels],kernel,B,came,up \
$(keys 'keyring state') ret ~ $(keys 'echo == end ==') ret ~"
stopped "$LOG.next"
has "$LOG.next" '^== end ==$' "the second boot's steps did not all run"
tried "$LOG.next" b "" "next: the loader did not try kernel B"
[ "$(pcr9 "$LOG.next")" = "$B" ] || fail "next: the loader's PCR 9 is \"$(pcr9 "$LOG.next")\", not the one predicted ($B)"
has "$LOG.next" '^'"$PROMPT"'\[keyd\] unlocked by the TPM \(the copy sealed for this start: PCRs as predicted\)$' \
    "keyd did not unlock the ring at the update's first start: $(grep -a '\[keyd\]' "$LOG.next.text" | grep -a TPM | head -2 | tr '\n' ' ')"
has "$LOG.next" '^keyring: unlocked$' "keyring state did not say unlocked at the update's first start"
has "$LOG.next" '^\[kernels\] kernel B came up: it is the good one now$' "next: kernel B was not marked good"
has "$LOG.next" '^'"$PROMPT"'\[keyd\] kernel B came up \(PCR 9 checked\): recorded$' "next: keyd did not check and record B: $(grep -a '\[keyd\] kernel' "$LOG.next.text" | head -2 | tr '\n' ' ')"
has "$LOG.next" '^'"$PROMPT"'\[keyd\] the TPM.s copy sealed again for this start \(kernel B came up\): every copy sealed before - the kernel before.s - no longer unseals$' \
    "next: keyd did not seal the first copy again for B (review, bug 3): $(grep -a '\[keyd\] the TPM' "$LOG.next.text" | head -2 | tr '\n' ' ')"
has "$LOG.next" '^'"$PROMPT"'\[keyd\] the copy sealed for another kernel.s start let go \(kernel B came up\)$' "next: keyd did not let go of the next start's copy"
# Second review: KernelUp only checks and records; boot.state is written
# before KernelSettle seals anything (the order of the lines).
[ "$(grep -an 'kernel B came up (PCR 9 checked): recorded' "$LOG.next.text" | head -1 | cut -d: -f1)" -lt "$(grep -an 'sealed again for this start (kernel B came up)' "$LOG.next.text" | head -1 | cut -d: -f1)" ] \
    || fail "next: keyd sealed before KernelUp's record"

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
tried "$LOG.back" b "" "back: the loader did not try kernel B"
[ "$(pcr9 "$LOG.back")" = "$B" ] || fail "back: the loader's PCR 9 is \"$(pcr9 "$LOG.back")\", not B's ($B)"
has "$LOG.back" '^'"$PROMPT"'\[keyd\] unlocked by the TPM \(the copy sealed for this start: PCRs as predicted\)$' \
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
# Up to 15 minutes: QEMU may first wait for a boot slot (boot-slots.sh)
# on a loaded host, and the log is made only when it starts. Cut at the
# loader's try line or the line after it ("  Secure Boot: "), whichever
# shows whole first in either of OVMF's two interleaved copies (see
# tried): the cut needs only the loader past its try. The try itself is
# proved by boot.state below (left=0: the loader takes the try off
# before it prints the line).
until grep -aqE 'trying kernel A |Secure Boot: ' "$LOG.cut" 2>/dev/null || ! kill -0 $cutting 2>/dev/null || [ $ticks -ge 9000 ]; do
    sleep 0.1
    ticks=$((ticks + 1))
done
echo quit | nc -U -N "$LOG.cut.monitor" > /dev/null 2>&1
wait $cutting
tr -d '\r' < "$LOG.cut" > "$LOG.cut.text"
has "$LOG.cut" 'trying kernel A |Secure Boot: ' "cut: the loader did not get to its try of kernel A"
lacks "$LOG.cut" '\[kernels\]' "cut: the boot was not cut off before init said it came up"
[ "$(state)" = "good=b try=a left=0" ] || fail "cut: boot.state is \"$(state)\", not good=b try=a left=0"
echo "  kernel A's start cut off: it never came up"

echo "tpm-update-test: sixth boot - the loader falls back to B; A's copy let go (log: $LOG.fallback)..."
boot "$LOG.fallback" "see:[shell],ready see~~:[kernels],kernel,A,was,tried \
$(keys 'keyring state') ret ~ $(keys 'echo == back ==') ret ~ $(keys 'kernels back') ret see~~:kernels: ~ $(keys 'echo == end ==') ret ~"
stopped "$LOG.fallback"
has "$LOG.fallback" '^== end ==$' "the sixth boot's steps did not all run"
# The loader went back to B: the kernel's "slot=b" (A's try had no start
# left, the cut boot's check), with "[kernels] kernel A was tried and did
# not come up" below - not the loader's line, which OVMF's two copies cut
# (see hangback; test-robust-1).
has "$LOG.fallback" '^  command line   slot=b$' "fallback: the loader did not go back to B (kernel B not booted: $(grep -a 'command line' "$LOG.fallback.text" | head -1))"
[ "$(pcr9 "$LOG.fallback")" = "$B" ] || fail "fallback: the loader's PCR 9 is \"$(pcr9 "$LOG.fallback")\", not B's ($B)"
has "$LOG.fallback" '^'"$PROMPT"'\[keyd\] unlocked by the TPM \(PCRs as when it was sealed\)$' "fallback: keyd did not unlock with B's own copy"
has "$LOG.fallback" '^\[kernels\] kernel A was tried and did not come up: kernel B stays the good one$' "fallback: kernels good did not tell the try failed"
has "$LOG.fallback" '^'"$PROMPT"'\[keyd\] the copy sealed for another kernel.s start let go \(kernel B came up\)$' "fallback: keyd did not let go of A's copy"
has "$LOG.fallback" '^'"$PROMPT"'\[keyd\] the TPM.s copy sealed again for this start \(kernel B came up\)' "fallback: keyd did not move the epoch on (a copy of A's file kept elsewhere would still unseal)"
lacks "$LOG.fallback" 'sealed again for this start, and for the next' "fallback: a copy was sealed at the fallback (review, bug 1)"
has "$LOG.fallback" '^\[kernels\] no TPM copy for kernel A.s start unseals any more: it does not unlock the ring$' "fallback: kernels did not say A's copy is gone"
has "$LOG.fallback" '^kernels: kernel A never came up' "fallback: kernels back put up a kernel that never came up: $(grep -a '^kernels' "$LOG.fallback.text" | tail -1)"
[ "$(slotfile tried)" = none ] || fail "fallback: \\kernel\\tried is still there"
[ "$(slotfile unrun)" = a ] || fail "fallback: \\kernel\\unrun does not name A, which never came up"
[ "$(state)" = "good=b try=- left=0" ] || fail "fallback: boot.state is \"$(state)\", not good=b try=- left=0"
echo "  back to B with no passphrase; the copy for A, which never came up, let go; kernels back refused it"

echo "tpm-update-test: seventh boot - A put up by hand, and the first boot's ring.tpm put back (log: $LOG.unforeseen)..."
printf 'good=b try=a left=1            \n' > "$WORK/state.txt"
mcopy -o -i "$ESP" "$WORK/state.txt" ::/kernel/boot.state || fail "cannot write boot.state"
fsput var/keys/ring.tpm "$WORK/first.tpm"
boot "$LOG.unforeseen" "see:[shell],ready see~~:[kernels],kernel,A \
$(keys 'keyring state') ret ~ $(keys 'keyring unlock < pass') ret see~~:keyring:,unlocked ~ $(keys 'echo == end ==') ret ~"
stopped "$LOG.unforeseen"
has "$LOG.unforeseen" '^== end ==$' "the seventh boot's steps did not all run"
[ "$(pcr9 "$LOG.unforeseen")" = "$A" ] || fail "unforeseen: the loader's PCR 9 is \"$(pcr9 "$LOG.unforeseen")\", not A's ($A)"
lacks "$LOG.unforeseen" '\[keyd\] unlocked by the TPM' "rollback: the first boot's copy, sealed for A, unsealed after the epoch moved on (second review)"
# keyd does not even ask the TPM for a copy the counter has passed (the
# TPM's own refusal of one is tpm2's host test against swtpm).
has "$LOG.unforeseen" '^'"$PROMPT"'\[keyd\] the TPM would not unseal the ring.s copy \(at the start: the copy was sealed before the TPM.s counter last moved: a copy kept from then\)' \
    "rollback: keyd did not refuse the first boot's copy by the epoch: $(grep -a '\[keyd\] the TPM' "$LOG.unforeseen.text" | head -1)"
has "$LOG.unforeseen" '^keyring: locked$' "keyring state did not say locked with a kernel nobody sealed for"
has "$LOG.unforeseen" '^keyring: unlocked' "the passphrase did not unlock the ring"
has "$LOG.unforeseen" '^'"$PROMPT"'\[keyd\] the TPM.s copy sealed again \(the TPM would not unseal it: the PCRs changed, or a newer copy was sealed\), to PCRs 0, 4, 7, 9 as they are now$' "unforeseen: the first copy was not sealed again for A after the passphrase"
echo "  the first boot's copy for A, put back, asked for the passphrase (the epoch moved on); A's copy sealed after it"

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
has "$LOG.attack" '^'"$PROMPT"'\[keyd\] unlocked by the TPM \(PCRs as when it was sealed\)$' "attack: the real kernel A did not unseal the ring"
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

echo "tpm-update-test: tenth boot - the real kernel A, another loader (log: $LOG.loader)..."
cp "$LOADER" "$WORK/loader.efi" && printf 'j102-kernel-1: another loader' >> "$WORK/loader.efi" || fail "cannot make another loader"
mcopy -o -i "$ESP" "$WORK/loader.efi" ::/EFI/BOOT/BOOTX64.EFI || fail "cannot put the other loader in place"
printf 'good=a try=- left=0            \n' > "$WORK/state.txt"
mcopy -o -i "$ESP" "$WORK/state.txt" ::/kernel/boot.state || fail "cannot write boot.state"
mdel -i "$ESP" ::/kernel/tried 2>/dev/null
boot "$LOG.loader" "see:[shell],ready see~~:[keyd],the,TPM ~ \
$(keys 'keyring state') ret ~ $(keys 'echo == end ==') ret ~"
stopped "$LOG.loader"
has "$LOG.loader" '^== end ==$' "the tenth boot's steps did not all run"
[ "$(pcr9 "$LOG.loader")" = "$A" ] || fail "loader: the loader's PCR 9 is \"$(pcr9 "$LOG.loader")\", not A's ($A) - it must measure the real kernel"
lacks "$LOG.loader" '\[keyd\] unlocked by the TPM' "loader: another loader, the real kernel's PCR 9, unsealed the ring (second review: PCR 4)"
has "$LOG.loader" '^'"$PROMPT"'\[keyd\] the TPM would not unseal the ring.s copy \(at the start: ' "loader: keyd did not say the TPM refused"
has "$LOG.loader" '^keyring: locked$' "loader: keyring state did not say locked"
echo "  PCR 9 the real kernel's, the loader another: refused"

echo "tpm-update-test: eleventh boot - the build's loader again (log: $LOG.control)..."
mcopy -o -i "$ESP" "$LOADER" ::/EFI/BOOT/BOOTX64.EFI || fail "cannot put the loader back"
boot "$LOG.control" "see:[shell],ready see~~:[keyd],unlocked ~ \
$(keys 'keyring state') ret ~ $(keys 'echo == end ==') ret ~"
stopped "$LOG.control"
has "$LOG.control" '^== end ==$' "the eleventh boot's steps did not all run"
[ "$(pcr9 "$LOG.control")" = "$A" ] || fail "control: the loader's PCR 9 is \"$(pcr9 "$LOG.control")\", not A's ($A)"
has "$LOG.control" '^'"$PROMPT"'\[keyd\] unlocked by the TPM \(PCRs as when it was sealed\)$' "control: the build's loader and A did not unseal the ring - the tenth boot's refusal was not the loader's"
has "$LOG.control" '^keyring: unlocked$' "control: keyring state did not say unlocked"
echo "  the build's loader and A: unlocked by the TPM"

# Third review: another system on the machine undefines keyd's counter
# (the owner's authorization is empty) - played from the host, through
# swtpm's TCP port, with TPM2_NV_UndefineSpace, which tpmd never carries.
echo "tpm-update-test: the TPM's counter undefined from outside (log: $LOG.undefined)..."
PORT=$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
swtpm socket --tpm2 --tpmstate "dir=$WORK/state" --server "type=tcp,port=$PORT,bindaddr=127.0.0.1" \
    --ctrl "type=tcp,port=$((PORT + 1)),bindaddr=127.0.0.1" --flags not-need-init,startup-clear --log "file=$WORK/swtpm.log" &
swtpm=$!
python3 - "$PORT" <<'PY' || { kill -TERM "$swtpm" 2>/dev/null; fail "the counter could not be undefined from the host"; }
import socket, struct, sys, time
port = int(sys.argv[1])
for _ in range(50):
    try:
        tpm = socket.create_connection(("127.0.0.1", port))
        break
    except OSError:
        time.sleep(0.1)
else:
    sys.exit("swtpm did not answer")
# TPM2_NV_UndefineSpace (0x122): the owner (0x40000001), keyd's index;
# a password session (TPM_RS_PW) with the owner's empty authorization.
body = struct.pack(">II", 0x40000001, 0x01807A4A) + struct.pack(">IIHBH", 9, 0x40000009, 0, 0, 0)
tpm.sendall(struct.pack(">HII", 0x8002, 10 + len(body), 0x122) + body)
answer = tpm.recv(4096)
code = struct.unpack(">I", answer[6:10])[0]
sys.exit(0 if code == 0 else "NV_UndefineSpace answered %#x" % code)
PY
kill -TERM "$swtpm" 2>/dev/null
wait "$swtpm" 2>/dev/null
boot "$LOG.undefined" "see:[shell],ready see~~:[keyd],the,TPM ~ \
$(keys 'keyring state') ret ~ $(keys 'keyring unlock < pass') ret see~~:keyring:,unlocked ~ $(keys 'echo == end ==') ret ~"
stopped "$LOG.undefined"
has "$LOG.undefined" '^== end ==$' "the undefined boot's steps did not all run"
[ "$(pcr9 "$LOG.undefined")" = "$A" ] || fail "undefined: the loader's PCR 9 is \"$(pcr9 "$LOG.undefined")\", not A's ($A)"
lacks "$LOG.undefined" '\[keyd\] unlocked by the TPM' "undefined: a copy was tried with keyd's counter gone (third review)"
has "$LOG.undefined" '^'"$PROMPT"'\[keyd\] the TPM would not unseal the ring.s copy \(at the start: the TPM.s epoch counter is gone \(keyd last moved it to [0-9]*\): something else undefined it, so no copy is tried\)' \
    "undefined: keyd did not refuse every copy with its counter gone: $(grep -a '\[keyd\] the TPM' "$LOG.undefined.text" | head -1)"
has "$LOG.undefined" '^keyring: locked$' "undefined: keyring state did not say locked"
has "$LOG.undefined" '^keyring: unlocked' "undefined: the passphrase did not unlock the ring"
has "$LOG.undefined" '^'"$PROMPT"'\[keyd\] the TPM.s copy sealed again \(the TPM would not unseal it: the PCRs changed, or a newer copy was sealed\), to PCRs 0, 4, 7, 9 as they are now$' "undefined: the copy was not sealed again after the passphrase"
echo "  no copy tried with the counter gone; sealed again after the passphrase"

echo "tpm-update-test: the counter defined again by keyd's seal (log: $LOG.redefined)..."
boot "$LOG.redefined" "see:[shell],ready see~~:[keyd],unlocked ~ \
$(keys 'keyring state') ret ~ $(keys 'tpmcheck pcrs') ret see~~:tpmcheck:,PCR,16 $(keys 'echo == end ==') ret ~"
stopped "$LOG.redefined"
has "$LOG.redefined" '^== end ==$' "the redefined boot's steps did not all run"
has "$LOG.redefined" '^'"$PROMPT"'\[keyd\] unlocked by the TPM \(PCRs as when it was sealed\)$' "redefined: the copy sealed after the passphrase did not unseal"
echo "  unlocked by the TPM again"

# The upgrade (fourth review): a disk of its own - the test disk as it
# came, with no ring - and a TPM of its own, with no counter of keyd's.
pcr() { grep -a "^tpmcheck: PCR $2 " "$1.text" | head -1 | grep -oE '[0-9a-f]{64}$'; }
PCR0=$(pcr "$LOG.redefined" 0)
PCR7=$(pcr "$LOG.redefined" 7)
[ -n "$PCR0" ] && [ -n "$PCR7" ] || fail "redefined: tpmcheck pcrs did not say PCRs 0 and 7"
PCR4=$(pcr "$LOG.redefined" 4)
[ -n "$PCR4" ] || fail "redefined: tpmcheck pcrs did not say PCR 4"
[ "$(pcr "$LOG.redefined" 9)" = "$A" ] || fail "redefined: tpmcheck's PCR 9 is not A's"

# host_stage [bump] [forged]: a first copy staged for the epoch above the
# counter, sealed to A's PCRs as they are (fifth review: tools/tpm-legacy
# through swtpm's TCP port, the ring opened with the passphrase), put on
# the drive as /var/keys/ring.tpm.new - as a seal cut off before its
# increment leaves one.
host_stage() {
    rm -rf "$WORK/stage"
    mkdir -p "$WORK/stage/var/keys" || fail "cannot make $WORK/stage"
    fsget var/keys/ring "$WORK/stage/var/keys/ring"
    PORT=$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
    swtpm socket --tpm2 --tpmstate "dir=$TPMSTATE" --server "type=tcp,port=$PORT,bindaddr=127.0.0.1" \
        --ctrl "type=tcp,port=$((PORT + 1)),bindaddr=127.0.0.1" --flags not-need-init,startup-clear --log "file=$WORK/swtpm.log" &
    swtpm=$!
    printf '%s\n' "$PASSPHRASE" > "$WORK/pass"
    "$TPM_LEGACY" stage "$PORT" "$WORK/pass" "$WORK/stage" "$PCR0" "$PCR4" "$PCR7" "$A" "$@" || { rm -f "$WORK/pass"; fail "tpm-legacy could not stage a copy"; }
    rm -f "$WORK/pass"
    kill -TERM "$swtpm" 2>/dev/null
    wait "$swtpm" 2>/dev/null
    swtpm=
    fsput var/keys/ring.tpm.new "$WORK/stage/var/keys/ring.tpm.new"
    rm -rf "$WORK/stage"
}

echo "tpm-update-test: a staged copy planted - another ring's, for the epoch above the counter (log: $LOG.planted)..."
host_stage forged
boot "$LOG.planted" "see:[shell],ready see~~:[keyd],unlocked ~ \
$(keys 'keyring state') ret ~ $(keys 'echo == end ==') ret ~"
stopped "$LOG.planted"
has "$LOG.planted" '^== end ==$' "the planted boot's steps did not all run"
has "$LOG.planted" '^'"$PROMPT"'\[keyd\] the copies a cut-off seal staged for epoch [0-9]* kept: neither unseals to this ring at this start, so the TPM.s counter is not moved for them$' \
    "planted: keyd did not refuse to roll the planted copy forward (fifth review): $(grep -a '\[keyd\]' "$LOG.planted.text" | head -3 | tr '\n' ' ')"
has "$LOG.planted" '^'"$PROMPT"'\[keyd\] unlocked by the TPM \(PCRs as when it was sealed\)$' "planted: the copy in place did not unlock the ring - the counter was moved for the planted copy?"
has "$LOG.planted" '^keyring: unlocked$' "planted: keyring state did not say unlocked"
echo "  the planted copy not rolled forward: the counter not moved, the copy in place unlocked the ring"

echo "tpm-update-test: a seal cut off part of the way - the counter past the copy in place, a staged copy above it (log: $LOG.dead)..."
host_stage bump
boot "$LOG.dead" "see:[shell],ready see~~:[keyd],unlocked ~ \
$(keys 'keyring state') ret ~ $(keys 'echo == end ==') ret ~"
stopped "$LOG.dead"
has "$LOG.dead" '^== end ==$' "the dead boot's steps did not all run"
has "$LOG.dead" '^'"$PROMPT"'\[keyd\] the copies a cut-off seal staged put in place: the first \(this start.s\) unlocked the ring, and the TPM.s counter moved to them now$' \
    "dead: keyd did not unlock by the staged copy and roll it forward (fifth review): $(grep -a '\[keyd\]' "$LOG.dead.text" | head -3 | tr '\n' ' ')"
has "$LOG.dead" '^'"$PROMPT"'\[keyd\] unlocked by the TPM \(PCRs as when it was sealed\)$' "dead: the ring was not unlocked by the TPM"
has "$LOG.dead" '^keyring: unlocked$' "dead: keyring state did not say unlocked"
fsthere var/keys/ring.tpm.new && fail "dead: the staged copy is still staged"
echo "  unlocked by the staged copy, rolled forward: no passphrase though the copy in place was ended"
echo "tpm-update-test: an older keyd's ring and copies, made from the host (tools/tpm-legacy)..."
TPMSTATE=$WORK/upgrade-state
VARS=$WORK/upgrade-vars
mkdir -p "$TPMSTATE" "$WORK/upgrade-files" || fail "cannot make the upgrade's directories"
cp "$OVMF_VARS" "$VARS" || fail "cannot copy the firmware's variables"
PORT=$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
swtpm socket --tpm2 --tpmstate "dir=$TPMSTATE" --server "type=tcp,port=$PORT,bindaddr=127.0.0.1" \
    --ctrl "type=tcp,port=$((PORT + 1)),bindaddr=127.0.0.1" --flags not-need-init,startup-clear --log "file=$WORK/swtpm.log" &
swtpm=$!
printf '%s\n' "$PASSPHRASE" > "$WORK/pass"
"$TPM_LEGACY" "$PORT" "$WORK/pass" "$PCR0" "$PCR7" "$A" "$B" "$WORK/upgrade-files" || { rm -f "$WORK/pass"; fail "tpm-legacy could not make the older keyd's copies"; }
rm -f "$WORK/pass"
kill -TERM "$swtpm" 2>/dev/null
wait "$swtpm" 2>/dev/null
swtpm=
cp "$DISK" "$WORK/upgrade-disk" || fail "cannot copy the test disk"
"$TFSTOOL" mkdir "$WORK/upgrade-disk" var > /dev/null 2>&1
"$TFSTOOL" mkdir "$WORK/upgrade-disk" var/keys > /dev/null 2>&1
for f in ring disk.key ring.tpm ring.tpm.next; do
    "$TFSTOOL" put "$WORK/upgrade-disk" "var/keys/$f" "$WORK/upgrade-files/var/keys/$f" > /dev/null || fail "cannot put var/keys/$f on the upgrade's disk"
done
grep -aq TPMS "$WORK/upgrade-files/var/keys/ring.tpm" && ! grep -aq TPME "$WORK/upgrade-files/var/keys/ring.tpm" || fail "tpm-legacy: the first copy is not sealed with no epoch"
# B being tried, as the older keyd's `kernels try boot/kernel2.elf` left it.
"$MKFS_FAT" -C -n TAAJESP "$WORK/upgrade-esp" 65536 > /dev/null || fail "cannot make the upgrade's EFI system partition"
mmd -i "$WORK/upgrade-esp" ::/EFI ::/EFI/BOOT ::/kernel || fail "mmd"
mcopy -i "$WORK/upgrade-esp" "$LOADER" ::/EFI/BOOT/BOOTX64.EFI && mcopy -i "$WORK/upgrade-esp" "$KERNEL" ::/kernel/kernel.elf \
    && mcopy -i "$WORK/upgrade-esp" "$WORK/kernel2.elf" ::/kernel/kernel-b.elf || fail "mcopy"
printf 'good=a try=b left=1            \n' > "$WORK/state.txt"
printf 'b\n' > "$WORK/tried.txt"
mcopy -i "$WORK/upgrade-esp" "$WORK/state.txt" ::/kernel/boot.state && mcopy -i "$WORK/upgrade-esp" "$WORK/tried.txt" ::/kernel/tried || fail "mcopy boot.state"
DRIVE=$WORK/upgrade-drive
ESP="$DRIVE@@1M"
"$TFSTOOL" gpt "$DRIVE" "$WORK/upgrade-disk" "$WORK/upgrade-esp" || fail "tfstool could not make the upgrade's disk"
rm -f "$WORK/upgrade-disk" "$WORK/upgrade-esp"

echo "tpm-update-test: the upgrade - B with this keyd, unlocked by the older keyd's next copy (log: $LOG.upgrade)..."
boot "$LOG.upgrade" "see:[shell],ready see~~:[kernels],kernel,B,came,up \
$(keys 'keyring state') ret ~ $(keys 'echo == end ==') ret ~"
stopped "$LOG.upgrade"
has "$LOG.upgrade" '^== end ==$' "the upgrade boot's steps did not all run"
tried "$LOG.upgrade" b "" "upgrade: the loader did not try kernel B"
[ "$(pcr9 "$LOG.upgrade")" = "$B" ] || fail "upgrade: the loader's PCR 9 is \"$(pcr9 "$LOG.upgrade")\", not B's ($B)"
has "$LOG.upgrade" '^'"$PROMPT"'\[keyd\] unlocked by the TPM \(the copy sealed for this start: PCRs as predicted\)$' \
    "upgrade: keyd did not unlock by the older keyd's next copy: $(grep -a '\[keyd\]' "$LOG.upgrade.text" | grep -a TPM | head -2 | tr '\n' ' ')"
has "$LOG.upgrade" '^\[kernels\] kernel B came up: it is the good one now$' "upgrade: kernel B was not marked good"
has "$LOG.upgrade" '^'"$PROMPT"'\[keyd\] the TPM.s copy sealed again for this start \(kernel B came up\)' \
    "upgrade: KernelSettle did not seal the first copy anew (fourth review): $(grep -a '\[keyd\] .*TPM.s copy\|\[keyd\] .*no epoch' "$LOG.upgrade.text" | head -3 | tr '\n' ' ')"
has "$LOG.upgrade" '^keyring: unlocked$' "upgrade: keyring state did not say unlocked"
[ "$(state)" = "good=b try=- left=0" ] || fail "upgrade: boot.state is \"$(state)\", not good=b try=- left=0"
fsget var/keys/ring.tpm "$WORK/upgraded.tpm"
[ "$(head -c 8 "$WORK/upgraded.tpm")" = TAAJTPM1 ] || fail "upgrade: no TPM copy in /var/keys/ring.tpm"
grep -aq TPME "$WORK/upgraded.tpm" || fail "upgrade: the first copy is not bound to the TPM's epoch (no TPME object in it)"
fsthere var/keys/ring.tpm.next && fail "upgrade: the older keyd's next copy is still there"
rm -f "$WORK/upgraded.tpm"
echo "  unlocked by the older keyd's next copy; KernelSettle sealed the first copy with the TPM's epoch, the old copies gone"

echo "tpm-update-test: B again, unlocked by the copy the upgrade sealed (log: $LOG.upgraded)..."
boot "$LOG.upgraded" "see:[shell],ready see~~:[keyd],unlocked ~ \
$(keys 'keyring state') ret ~ $(keys 'echo == end ==') ret ~"
stopped "$LOG.upgraded"
has "$LOG.upgraded" '^== end ==$' "the upgraded boot's steps did not all run"
has "$LOG.upgraded" '^'"$PROMPT"'\[keyd\] unlocked by the TPM \(PCRs as when it was sealed\)$' "upgraded: the copy KernelSettle sealed did not unseal"
has "$LOG.upgraded" '^keyring: unlocked$' "upgraded: keyring state did not say unlocked"
echo "  unlocked by the TPM: no passphrase after the upgrade"

for f in "$LOG.seal.err" "$LOG.hang.err" "$LOG.hangback.err" "$LOG.next.err" "$LOG.old.err" "$LOG.back.err" "$LOG.cut.err" "$LOG.fallback.err" "$LOG.unforeseen.err" "$LOG.attack.err" "$LOG.evil.err" "$LOG.loader.err" "$LOG.control.err" "$LOG.undefined.err" "$LOG.redefined.err" "$LOG.planted.err" "$LOG.dead.err" "$LOG.upgrade.err" "$LOG.upgraded.err"; do
    grep -aq "$PASSPHRASE" "$f" && fail "the passphrase is in $f"
done
rm -rf "$WORK"
echo "tpm-update-test: a try that unlocked by its copy and never came up ended no copy, and the start falling back unlocked by the good kernel's copy; an update's kernel put in place by kernels try had the TPM's copy sealed for its PCR 9, as predicted and checked; its first start unlocked the ring with no passphrase and sealed the first copy again, so the kernel before no longer unsealed it; kernels back sealed only for the kernel recorded when it came up; a start that fell back let go of the failed kernel's copy, and the first boot's copy put back no longer unsealed (the epoch); an attacker's menu entry, tried and boot.state got nothing sealed for their kernel, which then could not unseal; another loader measuring the real kernel was refused (PCR 4); with the counter undefined from outside no copy was tried"
