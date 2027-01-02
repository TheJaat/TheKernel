#!/bin/sh
# keyring-tpm-test.sh (k182-3, K182): the system keyring's master key
# kept a second time, sealed to the TPM's PCRs 0, 4, 7 and 9 and its
# counter (j102-kernel-1). One machine, one disk, one software TPM (swtpm,
# its state kept between boots) - QEMU's tpm-tis, as tpm-test.sh
# (TPM_DEVICE=tpm-crb: its CRB interface, tpm-crb-1). The boots with the
# TPM are UEFI starts (OVMF, the ISO's TheTaaJBoot, which measures the
# kernel into PCR 9): since j102-kernel-1's second review keyd seals
# nothing while PCR 9 is zero, as at a BIOS start:
#
#   first   the ring made (`keyring unlock < pass`), a kept key made, the
#           master key sealed to the TPM (`keyring tpm seal`); locked,
#           then unlocked by the TPM alone (`keyring tpm unlock`)
#   second  keyd unlocks the ring at its start, with no passphrase
#   third   another firmware (OVMF's Secure Boot build, with no keys
#           enrolled - Secure Boot off): PCR 0 is not what it was, and
#           the TPM refuses at keyd's start - a
#           firmware or kernel update, as the TPM sees it. (No program
#           can extend PCR 0, 7 or 9 to stand in for one: tpmd refuses,
#           MaK-WSL's 305.) The passphrase unlocks the ring, keyd seals
#           the copy again to the PCRs as they are, and the TPM unlocks
#           it once more
#   bios    a BIOS start (SeaBIOS) with the TPM: PCR 9 is zero, and
#           keyd does not even try the copy; after the passphrase keyd neither
#           seals it again nor lets `keyring tpm seal` seal one - it
#           says why - and the copy on the disk stays as it was
#   fourth  no TPM: keyd stays locked, `keyring tpm unlock` says no TPM
#           answers, `keyring tpm forget` removes the copy
#   sixth   the TPM again (tpm-forget-2): a copy sealed, then forgotten -
#           the TPM's counter moved on, said and exit 0 - and forgotten
#           again with none here: the counter moved on all the same
#
# Then, from the host: the copy is gone, the passphrase's file is gone,
# and the passphrase is in no log. Without swtpm it says so and passes.
#
#   usage: keyring-tpm-test.sh IMAGE DISK LOG

set -u
IMAGE=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
PASSPHRASE=tpm-keyring-passphrase
WORK="$LOG.work"
swtpm=

fail() {
    echo "FAIL: $1 (log: $LOG)"
    [ -n "$swtpm" ] && kill -TERM "$swtpm" 2>/dev/null
    exit 1
}
keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

if ! command -v swtpm > /dev/null 2>&1; then
    echo "keyring-tpm-test: swtpm is not installed - skipped (the TPM cannot be checked without one)"
    exit 0
fi
[ -f "$DISK" ] || fail "no test disk at $DISK"
rm -rf "$WORK"
mkdir -p "$WORK/state" || fail "cannot make $WORK"

# boot LOG STEPS [tpm [FIRMWARE]]: one boot on the disk, with the TPM if
# asked - the same state directory each time, so the TPM is the same
# machine's. FIRMWARE: uefi (OVMF), other (OVMF's Secure Boot build) or
# bios (SeaBIOS); with no TPM, SeaBIOS.
OVMF_CODE=${OVMF_CODE:-/usr/share/OVMF/OVMF_CODE_4M.fd}
OVMF_OTHER=${OVMF_OTHER:-/usr/share/OVMF/OVMF_CODE_4M.secboot.fd}
OVMF_VARS=${OVMF_VARS:-/usr/share/OVMF/OVMF_VARS_4M.fd}
boot() {
    case "${4:-uefi}" in
        uefi) firmware="-machine q35 -drive if=pflash,format=raw,unit=0,readonly=on,file=$OVMF_CODE -drive if=pflash,format=raw,unit=1,file=$WORK/vars" ;;
        # The Secure Boot build keeps its variables in SMM.
        other) firmware="-machine q35,smm=on -global driver=cfi.pflash01,property=secure,value=on -drive if=pflash,format=raw,unit=0,readonly=on,file=$OVMF_OTHER -drive if=pflash,format=raw,unit=1,file=$WORK/vars.other" ;;
        *) firmware= ;;
    esac
    if [ "${3:-}" = tpm ]; then
        swtpm socket --tpm2 --tpmstate "dir=$WORK/state" --ctrl "type=unixio,path=$WORK/swtpm.sock" --terminate --log "file=$WORK/swtpm.log" &
        swtpm=$!
        ticks=0
        until [ -S "$WORK/swtpm.sock" ] || [ $ticks -ge 50 ]; do
            sleep 0.1
            ticks=$((ticks + 1))
        done
        [ -S "$WORK/swtpm.sock" ] || fail "swtpm did not start"
        DISK=$DISK KEYS="$2" QEMU_ARGS="$firmware -chardev socket,id=chrtpm,path=$WORK/swtpm.sock -tpmdev emulator,id=tpm0,chardev=chrtpm -device ${TPM_DEVICE:-tpm-tis},tpmdev=tpm0" \
            "$HERE/qemu-boot.sh" "$IMAGE" "$1" 240 > /dev/null 2> "$1.err"
        kill -TERM "$swtpm" 2>/dev/null
        wait "$swtpm" 2>/dev/null
        swtpm=
        rm -f "$WORK/swtpm.sock"
    else
        DISK=$DISK KEYS="$2" "$HERE/qemu-boot.sh" "$IMAGE" "$1" 240 > /dev/null 2> "$1.err"
    fi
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
    grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$1.text" && fail "the kernel stopped"
    grep -aq 'has not answered for' "$1.text" && fail "a service stopped answering: $(grep -a 'has not answered for' "$1.text" | head -1)"
    grep -aq "$PASSPHRASE" "$1.text" && fail "the passphrase is in the log ($1)"
    return 0
}

for f in "$OVMF_CODE" "$OVMF_OTHER" "$OVMF_VARS"; do
    [ -f "$f" ] || fail "no $f (sudo apt install ovmf)"
done
cp "$OVMF_VARS" "$WORK/vars" && cp "$OVMF_VARS" "$WORK/vars.other" || fail "cannot copy the firmware's variables"
printf '%s\n' "$PASSPHRASE" > "$WORK/pass"
"$TFSTOOL" put "$DISK" pass "$WORK/pass" > /dev/null || fail "cannot put the passphrase's file on the disk"
rm -f "$WORK/pass"

echo "keyring-tpm-test: first boot - the ring made and sealed to the TPM (log: $LOG.first)..."
boot "$LOG.first" "see:[shell],ready see~~:[tpmd],a,TPM,2.0 \
$(keys 'keyring unlock < pass') ret see~~:keyring:,unlocked $(keys 'keyring make seal disk') ret see~~:keyring:,made \
$(keys 'keyring tpm seal') ret see~~:keyring: ~ $(keys 'keyring lock') ret see~~:keyring:,locked \
$(keys 'keyring tpm unlock') ret see~~:keyring: ~ $(keys 'keyring state') ret ~ $(keys 'tpmcheck pcrs') ret see~~:tpmcheck:,PCR,16 \
$(keys 'echo == end ==') ret ~" tpm
stopped "$LOG.first"
has "$LOG.first" '^== end ==$' "the first boot's steps did not all run"
has "$LOG.first" '^keyring: unlocked \(a new ring, made with this passphrase\)$' "the ring was not made"
# The loader's line ("  measured the kernel into the TPM: PCR 9 is
# <64 hex>"), as tpm-update-test.sh's pcr9 reads it: OVMF writes it to
# both its consoles, COM1 and qemu-boot.sh's virtio console, and the two
# copies cut each other anywhere - "measured  measured the kernel into
# the TPM: PCR 9 is  the kernel into ... PCR 9 is 47e6..." (batch1b's
# tpmupdate64 planted and crb.undefined boots, no whole line in either).
# A value is still needed: 64 hex digits after "PCR ... is" (test-robust-1).
grep -aoE 'PCR ([^ ]* )*is +[0-9a-f]{64}' "$LOG.first.text" | grep -q . || fail "the first boot's loader did not measure the kernel into PCR 9 (a UEFI start by TheTaaJBoot, with the TPM)"
has "$LOG.first" '^keyring: the master key sealed to the TPM \(PCRs 0, 4, 7, 9, and its counter\)' "keyring tpm seal did not seal: $(grep -a '^keyring: ' "$LOG.first.text" | sed -n 3p)"
has "$LOG.first" '^'"$PROMPT"'\[keyd\] the ring.s master key sealed to the TPM \(PCRs 0, 4, 7, 9, and the TPM.s counter: every copy sealed before no longer unseals\)$' "keyd did not say it sealed the master key"
has "$LOG.first" '^keyring: unlocked by the TPM$' "the TPM's copy did not unlock the ring: $(grep -a '^keyring: ' "$LOG.first.text" | tail -2 | head -1)"
[ "$("$TFSTOOL" get "$DISK" var/keys/ring.tpm 2>/dev/null | head -c 8)" = TAAJTPM1 ] || fail "no TPM copy in /var/keys/ring.tpm"
echo "  sealed to the TPM; unlocked by it alone"

echo "keyring-tpm-test: second boot - unlocked at the start (log: $LOG.second)..."
boot "$LOG.second" "see:[shell],ready see~~:[keyd],unlocked,by,the,TPM \
$(keys 'keyring state') ret ~ $(keys 'tpmcheck pcrs') ret see~~:tpmcheck:,PCR,16 $(keys 'echo == end ==') ret ~" tpm
stopped "$LOG.second"
has "$LOG.second" '^== end ==$' "the second boot's steps did not all run"
has "$LOG.second" '^'"$PROMPT"'\[keyd\] unlocked by the TPM \(PCRs as when it was sealed\)$' "keyd did not unlock the ring at its start"
has "$LOG.second" '^keyring: unlocked$' "keyring state did not say unlocked after the start"
echo "  unlocked at the start"

pcr0() { grep -a '^tpmcheck: PCR 0 ' "$1.text" | head -1; }
echo "keyring-tpm-test: third boot - another firmware (log: $LOG.third)..."
boot "$LOG.third" "see:[shell],ready see~~:[keyd],the,TPM ~ \
$(keys 'keyring state') ret ~ $(keys 'tpmcheck pcrs') ret see~~:tpmcheck:,PCR,16 \
$(keys 'keyring unlock < pass') ret see~~:keyring:,unlocked ~ ~ $(keys 'keyring lock') ret see~~:keyring:,locked \
$(keys 'keyring tpm unlock') ret see~~:keyring: ~ $(keys 'echo == end ==') ret ~" tpm other
stopped "$LOG.third"
has "$LOG.third" '^== end ==$' "the third boot's steps did not all run"
[ -n "$(pcr0 "$LOG.second")" ] && [ -n "$(pcr0 "$LOG.third")" ] || fail "tpmcheck pcrs did not show PCR 0"
[ "$(pcr0 "$LOG.second")" != "$(pcr0 "$LOG.third")" ] || fail "PCR 0 is the same with the other firmware ($(pcr0 "$LOG.third")): nothing for the TPM to refuse"
lacks "$LOG.third" '\[keyd\] unlocked by the TPM \(PCRs' "keyd unlocked at the start with another firmware"
has "$LOG.third" '^'"$PROMPT"'\[keyd\] the TPM would not unseal the ring.s copy \(at the start: ' "keyd did not say the TPM refused at the start"
has "$LOG.third" '^keyring: locked$' "keyring state did not say locked with another firmware"
has "$LOG.third" '^'"$PROMPT"'\[keyd\] the TPM.s copy sealed again \(the TPM would not unseal it: the PCRs changed, or a newer copy was sealed\), to PCRs 0, 4, 7, 9 as they are now$' "keyd did not seal the copy again after the passphrase"
has "$LOG.third" '^keyring: unlocked by the TPM$' "the copy sealed again did not unlock the ring"
echo "  refused with another firmware (PCR 0 changed); sealed again after the passphrase; unlocked by the TPM"

echo "keyring-tpm-test: fifth boot - a BIOS start with the TPM: PCR 9 is zero (log: $LOG.bios)..."
"$TFSTOOL" get "$DISK" var/keys/ring.tpm > "$WORK/before.tpm" 2>/dev/null || fail "no TPM copy before the BIOS start"
boot "$LOG.bios" "see:[shell],ready see~~:[keyd],the,TPM ~ \
$(keys 'keyring state') ret ~ $(keys 'tpmcheck pcrs') ret see~~:tpmcheck:,PCR,16 \
$(keys 'keyring unlock < pass') ret see~~:keyring:,unlocked ~ ~ $(keys 'keyring tpm seal') ret see~~:keyring: ~ \
$(keys 'echo == end ==') ret ~" tpm bios
stopped "$LOG.bios"
has "$LOG.bios" '^== end ==$' "the fifth boot's steps did not all run"
lacks "$LOG.bios" 'measured the kernel into the TPM' "the fifth boot was not a BIOS start"
has "$LOG.bios" '^tpmcheck: PCR 9 0{64}' "PCR 9 is not zero at a BIOS start: $(grep -a '^tpmcheck: PCR 9 ' "$LOG.bios.text" | head -1)"
lacks "$LOG.bios" '\[keyd\] unlocked by the TPM' "keyd unlocked at a BIOS start"
has "$LOG.bios" '^'"$PROMPT"'\[keyd\] the TPM could not be asked \(at the start\): PCR 9 is zero' "keyd tried the TPM's copy at a BIOS start (a copy an older keyd sealed to a zero PCR 9 would unseal there)"
has "$LOG.bios" '^keyring: locked$' "keyring state did not say locked at a BIOS start"
has "$LOG.bios" '^'"$PROMPT"'\[keyd\] the TPM could not be asked \(sealing\): PCR 9 is zero: no loader measured this start.s kernel ' \
    "keyring tpm seal at a BIOS start was not refused for PCR 9 (second review): $(grep -a '\[keyd\]' "$LOG.bios.text" | tail -3 | tr '\n' ' ')"
has "$LOG.bios" '^keyring: .*PCR 9 is zero' "keyring tpm seal did not say why it was refused: $(grep -a '^keyring: ' "$LOG.bios.text" | tail -2 | tr '\n' ' ')"
lacks "$LOG.bios" 'master key sealed to the TPM' "a copy was sealed at a BIOS start"
lacks "$LOG.bios" 'copy sealed again' "the copy was sealed again at a BIOS start"
"$TFSTOOL" get "$DISK" var/keys/ring.tpm > "$WORK/after.tpm" 2>/dev/null || fail "the TPM copy went at the BIOS start"
cmp -s "$WORK/before.tpm" "$WORK/after.tpm" || fail "the TPM copy changed at the BIOS start"
rm -f "$WORK/before.tpm" "$WORK/after.tpm"
echo "  PCR 9 zero: nothing unsealed, nothing sealed, and keyring tpm seal said why"

echo "keyring-tpm-test: fourth boot - no TPM (log: $LOG.fourth)..."
boot "$LOG.fourth" "see:[shell],ready see:[keyd],ready ~ \
$(keys 'keyring tpm unlock') ret see~~:keyring: ~ $(keys 'keyring state') ret ~ \
$(keys 'keyring tpm forget') ret see~~:keyring: ~ $(keys 'echo forget $?') ret ~ \
$(keys 'keyring tpm forget') ret see~~:keyring: ~ $(keys 'echo again $?') ret ~ \
$(keys 'rm pass') ret ~ $(keys 'echo == end ==') ret ~"
stopped "$LOG.fourth"
has "$LOG.fourth" '^== end ==$' "the fourth boot's steps did not all run"
lacks "$LOG.fourth" '\[keyd\] unlocked' "keyd unlocked the ring with no TPM"
has "$LOG.fourth" '^keyring: no TPM answers$' "keyring tpm unlock did not say no TPM answers"
has "$LOG.fourth" '^keyring: locked$' "the ring was not locked with no TPM"
has "$LOG.fourth" '^keyring: the TPM.s copy forgotten' "keyring tpm forget did not forget the copy"
has "$LOG.fourth" '^keyring: no TPM copy \(keyring tpm seal makes one\)$' "a second forget did not say there is none"
# tpm-forget-2: no TPM, no counter - nothing sealed with an epoch
# unseals: the copy forgotten exits 0; none to forget exits 1.
has "$LOG.fourth" '^forget 0$' "keyring tpm forget with no TPM did not exit 0"
has "$LOG.fourth" '^again 1$' "a second forget with no TPM did not exit 1"
"$TFSTOOL" get "$DISK" var/keys/ring.tpm > /dev/null 2>&1 && fail "the TPM copy is still on the disk"
"$TFSTOOL" get "$DISK" pass > /dev/null 2>&1 && fail "the passphrase's file was not removed"
echo "  no TPM: locked; the copy forgotten, a second forget says there is none"

# tpm-forget-2: with the TPM, TpmForget moves its epoch counter past
# every copy, and says so - the copy forgotten, and with none here too
# (a copy kept elsewhere ends): both exit 0. (The counter not moved -
# NOT_MOVED, exit 1 - is checked on the host: keyring's
# tpm_forget_answers_whether_the_counter_moved.)
echo "keyring-tpm-test: sixth boot - forgotten with the TPM (log: $LOG.sixth)..."
printf '%s\n' "$PASSPHRASE" > "$WORK/pass"
"$TFSTOOL" put "$DISK" pass "$WORK/pass" > /dev/null || fail "cannot put the passphrase's file on the disk again"
rm -f "$WORK/pass"
boot "$LOG.sixth" "see:[shell],ready see~~:[tpmd],a,TPM,2.0 \
$(keys 'keyring unlock < pass') ret see~~:keyring:,unlocked $(keys 'keyring tpm seal') ret see~~:keyring: ~ \
$(keys 'keyring tpm forget') ret see~~:keyring: ~ $(keys 'echo forget $?') ret ~ \
$(keys 'keyring tpm forget') ret see~~:keyring: ~ $(keys 'echo again $?') ret ~ \
$(keys 'rm pass') ret ~ $(keys 'echo == end ==') ret ~" tpm
stopped "$LOG.sixth"
has "$LOG.sixth" '^== end ==$' "the sixth boot's steps did not all run"
has "$LOG.sixth" '^keyring: the master key sealed to the TPM' "the sixth boot did not seal a copy to forget: $(grep -a '^keyring: ' "$LOG.sixth.text" | sed -n 2p)"
has "$LOG.sixth" '^keyring: the TPM.s copy forgotten: the passphrase alone unlocks the ring \(the TPM.s counter moved on: no copy of it kept elsewhere unseals\)$' \
    "keyring tpm forget with the TPM did not say the counter moved: $(grep -a '^keyring: ' "$LOG.sixth.text" | sed -n 3p)"
has "$LOG.sixth" '^'"$PROMPT"'\[keyd\] the TPM.s copy forgotten: the passphrase alone unlocks the ring \(the TPM.s counter moved on' "keyd did not say it moved the counter at the forget"
has "$LOG.sixth" '^forget 0$' "keyring tpm forget with the TPM did not exit 0"
has "$LOG.sixth" '^keyring: no TPM copy here; the TPM.s counter moved on: no copy kept elsewhere unseals$' \
    "a second forget with the TPM did not say the counter moved: $(grep -a '^keyring: ' "$LOG.sixth.text" | sed -n 4p)"
has "$LOG.sixth" '^'"$PROMPT"'\[keyd\] no TPM copy to forget \(the TPM.s counter moved on' "keyd did not say it moved the counter with no copy"
has "$LOG.sixth" '^again 0$' "a second forget with the TPM did not exit 0 (the counter moved)"
lacks "$LOG.sixth" 'could not be moved on' "the TPM's counter was not moved at the forget"
"$TFSTOOL" get "$DISK" var/keys/ring.tpm > /dev/null 2>&1 && fail "the TPM copy is still on the disk after the sixth boot"
"$TFSTOOL" get "$DISK" pass > /dev/null 2>&1 && fail "the passphrase's file was not removed at the sixth boot"
echo "  with the TPM: forgotten and the counter moved on; none here, the counter moved on all the same"

for f in "$LOG.first.err" "$LOG.second.err" "$LOG.third.err" "$LOG.bios.err" "$LOG.fourth.err" "$LOG.sixth.err"; do
    grep -aq "$PASSPHRASE" "$f" && fail "the passphrase is in $f"
done
rm -rf "$WORK"
echo "keyring-tpm-test: sealed to the TPM, unlocked at the start, refused with another firmware and sealed again; nothing sealed at a BIOS start (PCR 9 zero); none without a TPM; forgotten with the TPM, its counter moved on"
