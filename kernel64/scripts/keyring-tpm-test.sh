#!/bin/sh
# keyring-tpm-test.sh (k182-3, K182): the system keyring's master key
# kept a second time, sealed to the TPM's PCRs 0, 7 and 9. One machine,
# one disk, one software TPM (swtpm, its state kept between boots) - QEMU's
# tpm-tis, as tpm-test.sh (TPM_DEVICE=tpm-crb: its CRB interface,
# tpm-crb-1):
#
#   first   the ring made (`keyring unlock < pass`), a kept key made, the
#           master key sealed to the TPM (`keyring tpm seal`); locked,
#           then unlocked by the TPM alone (`keyring tpm unlock`)
#   second  keyd unlocks the ring at its start, with no passphrase
#   third   another firmware (QEMU's other SeaBIOS build, bios.bin): PCR 0
#           is not what it was, and the TPM refuses at keyd's start - a
#           firmware or kernel update, as the TPM sees it. (No program
#           can extend PCR 0, 7 or 9 to stand in for one: tpmd refuses,
#           MaK-WSL's 305.) The passphrase unlocks the ring, keyd seals
#           the copy again to the PCRs as they are, and the TPM unlocks
#           it once more
#   fourth  no TPM: keyd stays locked, `keyring tpm unlock` says no TPM
#           answers, `keyring tpm forget` removes the copy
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
# machine's - and another firmware if one is named.
boot() {
    firmware=
    [ -n "${4:-}" ] && firmware="-bios $4"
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
has "$LOG.first" '^keyring: the master key sealed to the TPM \(PCRs 0, 7, 9\)' "keyring tpm seal did not seal: $(grep -a '^keyring: ' "$LOG.first.text" | sed -n 3p)"
has "$LOG.first" '^'"$PROMPT"'\[keyd\] the ring.s master key sealed to the TPM \(PCRs 0, 7, 9\)$' "keyd did not say it sealed the master key"
has "$LOG.first" '^keyring: unlocked by the TPM$' "the TPM's copy did not unlock the ring: $(grep -a '^keyring: ' "$LOG.first.text" | tail -2 | head -1)"
[ "$("$TFSTOOL" get "$DISK" var/keys/ring.tpm 2>/dev/null | head -c 8)" = TAAJTPM1 ] || fail "no TPM copy in /var/keys/ring.tpm"
echo "  sealed to the TPM; unlocked by it alone"

echo "keyring-tpm-test: second boot - unlocked at the start (log: $LOG.second)..."
boot "$LOG.second" "see:[shell],ready see~~:[keyd],unlocked,by,the,TPM \
$(keys 'keyring state') ret ~ $(keys 'tpmcheck pcrs') ret see~~:tpmcheck:,PCR,16 $(keys 'echo == end ==') ret ~" tpm
stopped "$LOG.second"
has "$LOG.second" '^== end ==$' "the second boot's steps did not all run"
has "$LOG.second" '^'"$PROMPT"'\[keyd\] unlocked by the TPM \(PCRs 0, 7, 9 as when it was sealed\)$' "keyd did not unlock the ring at its start"
has "$LOG.second" '^keyring: unlocked$' "keyring state did not say unlocked after the start"
echo "  unlocked at the start"

pcr0() { grep -a '^tpmcheck: PCR 0 ' "$1.text" | head -1; }
echo "keyring-tpm-test: third boot - another firmware (log: $LOG.third)..."
boot "$LOG.third" "see:[shell],ready see~~:[keyd],the,TPM ~ \
$(keys 'keyring state') ret ~ $(keys 'tpmcheck pcrs') ret see~~:tpmcheck:,PCR,16 \
$(keys 'keyring unlock < pass') ret see~~:keyring:,unlocked ~ ~ $(keys 'keyring lock') ret see~~:keyring:,locked \
$(keys 'keyring tpm unlock') ret see~~:keyring: ~ $(keys 'echo == end ==') ret ~" tpm bios.bin
stopped "$LOG.third"
has "$LOG.third" '^== end ==$' "the third boot's steps did not all run"
[ -n "$(pcr0 "$LOG.second")" ] && [ -n "$(pcr0 "$LOG.third")" ] || fail "tpmcheck pcrs did not show PCR 0"
[ "$(pcr0 "$LOG.second")" != "$(pcr0 "$LOG.third")" ] || fail "PCR 0 is the same with the other firmware ($(pcr0 "$LOG.third")): nothing for the TPM to refuse"
lacks "$LOG.third" '\[keyd\] unlocked by the TPM \(PCRs' "keyd unlocked at the start with another firmware"
has "$LOG.third" '^'"$PROMPT"'\[keyd\] the TPM would not unseal the ring.s copy \(at the start: ' "keyd did not say the TPM refused at the start"
has "$LOG.third" '^keyring: locked$' "keyring state did not say locked with another firmware"
has "$LOG.third" '^'"$PROMPT"'\[keyd\] the TPM.s copy sealed again \(the TPM would not unseal it: the PCRs changed\), to PCRs 0, 7, 9 as they are now$' "keyd did not seal the copy again after the passphrase"
has "$LOG.third" '^keyring: unlocked by the TPM$' "the copy sealed again did not unlock the ring"
echo "  refused with another firmware (PCR 0 changed); sealed again after the passphrase; unlocked by the TPM"

echo "keyring-tpm-test: fourth boot - no TPM (log: $LOG.fourth)..."
boot "$LOG.fourth" "see:[shell],ready see:[keyd],ready ~ \
$(keys 'keyring tpm unlock') ret see~~:keyring: ~ $(keys 'keyring state') ret ~ \
$(keys 'keyring tpm forget') ret see~~:keyring: ~ $(keys 'keyring tpm forget') ret see~~:keyring: ~ \
$(keys 'rm pass') ret ~ $(keys 'echo == end ==') ret ~"
stopped "$LOG.fourth"
has "$LOG.fourth" '^== end ==$' "the fourth boot's steps did not all run"
lacks "$LOG.fourth" '\[keyd\] unlocked' "keyd unlocked the ring with no TPM"
has "$LOG.fourth" '^keyring: no TPM answers$' "keyring tpm unlock did not say no TPM answers"
has "$LOG.fourth" '^keyring: locked$' "the ring was not locked with no TPM"
has "$LOG.fourth" '^keyring: the TPM.s copy forgotten' "keyring tpm forget did not forget the copy"
has "$LOG.fourth" '^keyring: no TPM copy \(keyring tpm seal makes one\)$' "a second forget did not say there is none"
"$TFSTOOL" get "$DISK" var/keys/ring.tpm > /dev/null 2>&1 && fail "the TPM copy is still on the disk"
"$TFSTOOL" get "$DISK" pass > /dev/null 2>&1 && fail "the passphrase's file was not removed"
for f in "$LOG.first.err" "$LOG.second.err" "$LOG.third.err" "$LOG.fourth.err"; do
    grep -aq "$PASSPHRASE" "$f" && fail "the passphrase is in $f"
done
rm -rf "$WORK"
echo "keyring-tpm-test: sealed to the TPM, unlocked at the start, refused with another firmware and sealed again; none without a TPM"
