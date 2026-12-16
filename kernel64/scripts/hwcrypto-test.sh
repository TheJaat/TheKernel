#!/bin/sh
# hwcrypto-test.sh ARCH IMAGE DISK LOG - the CPU's cryptographic
# instructions against the portable code, on TheTaaJ (K181,
# k181-a64-1): `hwcrypto` (on the disk, from its list) run once on each
# CPU below. It compares AES, AES-GCM, SHA-256/384/512, HMAC, CMAC and
# the key wrap, forced portable and on the CPU's instructions, with
# known answers too.
#
#   x86_64   -cpu max: AES-NI, PCLMULQDQ, SHA-NI (and SHA512 where this
#            QEMU has it)
#   aarch64  cortex-a72: AES, PMULL and SHA256 - SHA-512 portable;
#            max: all four (SHA512 too). What the program reads is
#            ID_AA64ISAR0_EL1, which the kernel answers (id-regs-1):
#            the instruction decoded on cortex-a72, FEAT_IDST's trap on
#            max.
#
# Each boot's log is LOG.CPU; LOG says which passed.
set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
HERE=$(cd "$(dirname "$0")" && pwd)

fail() {
    echo "FAIL: $1 (log: $2)"
    exit 1
}
keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1" "$LOG"
}
[ -f "$DISK" ] || fail "no test disk at $DISK" "$LOG"

KEYS="see:[shell],ready $(keys hwcrypto) ret ~~ $(keys 'echo == end ==') ret ~"
if [ "$ARCH" = aarch64 ]; then
    cpus="cortex-a72 max"
else
    cpus="max"
fi
: > "$LOG"
for cpu in $cpus; do
    log=$LOG.$cpu
    echo "Booting $ARCH on $cpu: hwcrypto (log: $log)..."
    if [ "$ARCH" = aarch64 ]; then
        CPU=$cpu KEYS="$KEYS" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
            "$HERE/aarch64-boot.sh" "$IMAGE" "$log" 240 > /dev/null 2> "$log.err"
    else
        DISK=$DISK KEYS="$KEYS" QEMU_ARGS="-cpu $cpu" "$HERE/qemu-boot.sh" "$IMAGE" "$log" 240 > /dev/null 2> "$log.err"
    fi
    tr -d '\r' < "$log" > "$log.text"
    text=$log.text
    grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$text" && fail "the kernel stopped on $cpu" "$log"
    grep -aq 'panicked at' "$text" && fail "hwcrypto panicked on $cpu: $(grep -a -A1 'panicked at' "$text" | tail -1)" "$log"
    grep -aq '^\[hwcrypto\] FAILED' "$text" && fail "on $cpu: $(grep -a '^\[hwcrypto\] FAILED' "$text" | head -1)" "$log"
    grep -aq '^== end ==$' "$text" || fail "the steps did not all run on $cpu" "$log"
    grep -aEq '^\[hwcrypto\] [0-9]+ checks, all passed$' "$text" || fail "hwcrypto's checks did not all pass on $cpu" "$log"
    # What each CPU must offer: QEMU's models are fixed.
    case "$ARCH $cpu" in
        "aarch64 cortex-a72") want='AES true, carry-less multiply true, SHA-256 true, SHA-512 false' ;;
        "aarch64 max") want='AES true, carry-less multiply true, SHA-256 true, SHA-512 true' ;;
        *) want='AES true, carry-less multiply true, SHA-256 true' ;;
    esac
    grep -aq "^\[hwcrypto\] the CPU offers: $want" "$text" || fail "$cpu did not offer what it has: $(grep -a '^\[hwcrypto\] the CPU offers' "$text" | head -1)" "$log"
    grep -a '^\[hwcrypto\] ' "$text" | sed "s/^/$cpu: /"
    echo "$cpu passed" >> "$LOG"
done
echo "$ARCH: the CPU's AES, carry-less multiply and SHA-2 instructions give the portable code's answers on TheTaaJ ($cpus)"
exit 0
