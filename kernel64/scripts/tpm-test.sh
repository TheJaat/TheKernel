#!/bin/sh
# tpm-test.sh (tpmd-1, K182): the TPM, from ACPI's table to a sealed
# secret. QEMU is given a TPM 2.0 over swtpm, the software TPM, twice:
# with the FIFO interface (tpm-tis), then with the CRB interface
# (tpm-crb, tpm-crb-1: Intel's PTT's and AMD's fTPM's kind); QEMU
# writes the TPM2 table itself. Each time:
#
#   - the kernel reads the TPM2 table and hands the registers to init
#     ("[tpm] a TPM 2.0 with the FIFO interface at 0xfed40000", or "with
#     the CRB interface (control area 0xfed40040)");
#   - init takes them for tpmd ("[init] a TPM at 0xfed40000");
#   - tpmd finds a TPM 2.0 behind them - the interface the page's
#     INTF_ID names - starts it and gets random bytes from it, and
#     serves "tpm" (keyd's) and "tpm.check";
#   - `tpmcheck`, through "tpm.check": 16 random bytes, PCRs read, PCR 16
#     extended - and tpmd refusing what "tpm.check" must not do:
#     extending PCR 9, TPM2_Clear, sealing (MaK-WSL's 305). The shell
#     has "tpm.check", not "tpm".
#
# Then a second boot without a TPM: the kernel says there is no TPM2
# table, tpmd is not started, and tpmcheck says there is no TPM.
#
# Without swtpm installed it says so and passes (as the RISC-V boots do
# without their QEMU): nothing here can be checked without a TPM.
#
#   usage: tpm-test.sh IMAGE DISK LOG

set -u
IMAGE=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)
WORK="$LOG.work"

fail() {
    echo "FAIL: $1 (log: $LOG)"
    [ -n "${swtpm:-}" ] && kill -TERM "$swtpm" 2>/dev/null
    exit 1
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

if ! command -v swtpm > /dev/null 2>&1; then
    echo "tpm-test: swtpm is not installed - skipped (the TPM cannot be checked without one)"
    exit 0
fi

# with DEVICE LOG KERNEL_SAYS TPMD_SAYS: one boot with QEMU's DEVICE over
# a fresh swtpm, and every check; the kernel's and tpmd's lines name the
# interface.
with() {
    LOG=$2
    rm -rf "$WORK"
    mkdir -p "$WORK/state"
    # The software TPM, on a socket QEMU connects to; it ends when QEMU
    # does (--terminate).
    swtpm socket --tpm2 --tpmstate "dir=$WORK/state" --ctrl "type=unixio,path=$WORK/swtpm.sock" --terminate --log "file=$WORK/swtpm.log" &
    swtpm=$!
    ticks=0
    until [ -S "$WORK/swtpm.sock" ] || [ $ticks -ge 50 ]; do
        sleep 0.1
        ticks=$((ticks + 1))
    done
    [ -S "$WORK/swtpm.sock" ] || fail "swtpm did not start"

    steps="see~~:[tpmd],a,TPM,2.0 $(keys 'tpmcheck') ret see~~:tpmcheck: ~ $(keys 'echo tpm done') ret ~"
    echo "Booting x86_64 with a TPM 2.0 ($1 over swtpm) (log: $LOG)..."
    DISK="$DISK" KEYS="$steps" QEMU_ARGS="-chardev socket,id=chrtpm,path=$WORK/swtpm.sock -tpmdev emulator,id=tpm0,chardev=chrtpm -device $1,tpmdev=tpm0" \
        "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 180
    kill -TERM "$swtpm" 2>/dev/null
    wait "$swtpm" 2>/dev/null
    swtpm=

    ! grep -aq "KERNEL PANIC\|CPU EXCEPTION" "$LOG" || fail "the kernel stopped"
    said "\[tpm\] a TPM 2\.0 with $3 at 0xfed40000 \(locality 0, 0x1000 bytes\): handed to init" "the kernel did not hand locality 0's registers to init ($1)"
    said '\[init\] a TPM at 0xfed40000: for tpmd' "init did not take the TPM for tpmd"
    said "\[tpmd\] a TPM 2\.0 \(vendor 0x[0-9a-f]{4}, device 0x[0-9a-f]{4}\), $4: it answers \(8 random bytes\); serving \"tpm\" and \"tpm\.check\"" "tpmd did not find the TPM answering ($1)"
    said '\[registry\] shell gave tpmcheck: tpm\.check' "the shell did not give tpmcheck tpm.check"
    said '^tpmcheck: 16 random bytes' "tpmcheck got no random bytes through tpm.check"
    said '^tpmcheck: PCR 9 [0-9a-f]{64}' "tpmcheck did not read the PCRs"
    said '^tpmcheck: PCR 16 extended' "tpmcheck could not extend PCR 16"
    said '^tpmcheck: extending PCR 9: refused, as it must be' "tpm.check extended PCR 9"
    said '^tpmcheck: TPM2_Clear: refused, as it must be' "tpm.check carried TPM2_Clear"
    said '^tpmcheck: sealing: refused, as it must be' "tpm.check could seal"
    said '\[tpmd\] refused on "tpm\.check": command 0x126 \(command not allowed\)' "tpmd did not log the refused Clear"
    said '^tpmcheck: random bytes, PCRs read, PCR 16 extended; PCR 9, Clear and sealing refused' "tpmcheck did not finish"
    ! grep -aq 'shell may ask for: .* tpm ' "$LOG" || fail "the shell has \"tpm\""
    said '\[tpmd\] the first command served' "tpmd did not say it served the commands"
    ! grep -aq '\[tpmd\] a command not carried' "$LOG" || fail "tpmd could not carry a command: $(grep -a '\[tpmd\] a command not carried' "$LOG" | head -1)"
    echo "  $(grep -a '\[tpmd\] a TPM 2.0' "$LOG" | head -1 | tr -d '\r')"
}

said() { grep -aEq "$1" "$LOG" || fail "$2"; }
FIRST=$LOG
with tpm-tis "$FIRST" "the FIFO interface" "FIFO interface"
with tpm-crb "$FIRST.crb" "the CRB interface \(control area 0xfed40040\)" "CRB interface"
LOG=$FIRST

steps="$(keys 'tpmcheck') ret see~~:tpmcheck: ~ $(keys 'echo tpm done') ret ~"
echo "Booting x86_64 without a TPM (log: $LOG.none)..."
DISK="$DISK" KEYS="$steps" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG.none" 120
grep -aq '\[tpm\] no TPM2 table: no TPM' "$LOG.none" || fail "without a TPM, the kernel did not say there is none (log: $LOG.none)"
grep -aq '^tpmcheck: no TPM here' "$LOG.none" || fail "without a TPM, tpmcheck did not say there is none (log: $LOG.none)"
! grep -aq '\[tpmd\]' "$LOG.none" || fail "tpmd was started without a TPM (log: $LOG.none)"
echo "tpm-test: the TPM found and driven through tpm.check, by its FIFO and its CRB interface, with what it must not do refused; none without one"
