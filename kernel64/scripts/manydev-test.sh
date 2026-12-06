#!/bin/sh
# manydev-test.sh - a machine with more PCI functions than a channel
# holds (CHANNEL_QUEUE_MAX, 32): every one must still reach init.
#
#   usage: manydev-test.sh ISO DISK LOG
#
# VMware's virtual machine has 32 PCI Express root ports. The kernel
# handed init every PCI function through one channel of 32 messages,
# before init ran: the root ports filled it, and the disk's controller,
# the network card, USB, the power button, the log and tracing were
# dropped ("could not hand it to init: QueueFull") - no disk, so no
# programs, and `ls` was "unknown command". keeper, which sends init
# those messages again whenever it starts init, had the same limit, and
# with more than 32 would not have started init at all.
#
# Here: a q35 under UEFI with 40 root ports, and the test disk on
# virtio. The kernel must hand every function to init; the disk must
# be the system's, its files listed; then init started again (K147),
# which keeper hands every message again, and the disk listed again.

set -u
ISO=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)
OVMF=${OVMF:?the UEFI firmware}

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}
keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}
step() { # step NAME COMMAND...
    out="$(keys "echo == $1 ==") ret ~"
    shift
    for command in "$@"; do out="$out $(keys "$command") ret ~"; done
    echo "$out"
}
part() { # part NAME: the lines after "== NAME ==", to the next mark
    tr -d '\r' < "$LOG" | awk -v start="== $1 ==" '$0 == start || index($0, "> " start) && substr($0, length($0) - length(start) + 1) == start { on = 1; next } /(^|> )== [a-z-]+ ==$/ { on = 0 } on'
}

[ -f "$DISK.long" ] || fail "no test disk at $DISK"
cp "$DISK" "$DISK.many" || fail "cannot copy the disk"

# 40 root ports on the root bus, eight functions to a slot from slot 8.
PORTS=
i=0
while [ $i -lt 40 ]; do
    slot=$((8 + i / 8))
    function=$((i % 8))
    more=
    [ $function = 0 ] && more=",multifunction=on"
    PORTS="$PORTS -device pcie-root-port,id=rp$i,bus=pcie.0,chassis=$((i + 1)),addr=$(printf '0x%x.%x' $slot $function)$more"
    i=$((i + 1))
done

typed="$(step first 'ls')"
typed="$typed $(keys 'service restart init') ret see:adopted"
typed="$typed $(step again 'ls')"
typed="$typed $(keys 'echo == end ==') ret ~"

echo "Booting a q35 with 40 PCI Express root ports and the disk (log: $LOG)..."
DISK="$DISK.many" SMP=2 KEYS="$typed" QEMU_ARGS="-machine q35 -bios $OVMF $PORTS" \
    "$HERE/qemu-boot.sh" "$ISO" "$LOG" 90 > /dev/null 2> "$LOG.err"

text=$(tr -d '\r' < "$LOG")
printf '%s\n' "$text" | grep -aq '^== end ==$' || fail "the steps did not all run"
printf '%s\n' "$text" | grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' && fail "the kernel stopped"
printf '%s\n' "$text" | grep -a 'could not hand' && fail "something the kernel found did not reach init"
printf '%s\n' "$text" | grep -a '\[keeper\] could not start init' && fail "keeper did not start init"
handed=$(printf '%s\n' "$text" | sed -n 's/^\[pci\] \([0-9]*\) of \([0-9]*\) functions handed to init.*/\1 \2/p' | head -1)
[ -n "$handed" ] || fail "the kernel did not say how many functions it handed to init"
set -- $handed
[ "$1" = "$2" ] || fail "the kernel handed init $1 of $2 functions"
[ "$2" -ge 40 ] || fail "only $2 functions: the root ports were not there"
printf '%s\n' "$text" | grep -aq '\[fs\] ready: TaajFS on the disk' || fail "fs did not find TaajFS on the disk"
printf '%s\n' "$text" | grep -aq '\[keeper\] init ended (code 0) - starting it again' || fail "init was not started again"
part first | grep -aq '^welcome$' || part first | grep -aqw 'welcome' || fail "ls did not list the disk's files"
part again | grep -aqw 'welcome' || fail "after init started again, ls did not list the disk's files"
echo "$2 PCI functions, every one handed to init; the disk's files listed, and again after init was started again (keeper handed it every message)"
