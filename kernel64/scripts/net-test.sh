#!/bin/sh
# net-test.sh - the network card's test: boots a machine whose card is
# wired to a program on this host (wire.py), types `niccheck` at its
# shell, and asks both ends what they saw.
#
#   usage: net-test.sh ARCH IMAGE DISK LOG
#
# ARCH is x86_64 (IMAGE is the ISO; the card is on the PCI bus) or
# aarch64 (IMAGE is the kernel; the card is a virtio-mmio device).
# DISK is the test disk, with niccheck on it.
#
# Then the same machine with the cable going nowhere: niccheck must say
# that nobody answers, and send one frame only.
#
# NIC is the card QEMU gives the machine: virtio-net-pci (x86_64's
# default, driven by `nic`), or an Intel one - e1000 (82540EM, polled)
# or e1000e (82574L, MSI-X, K79) - driven by `e1000` - or igb (82576,
# MSI-X, igb-1) driven by `igb`. On aarch64 the default
# is a virtio-mmio card; any other is on its PCI Express bus (K167).
#
# NONCOHERENT=1 (aarch64, K206): the tree's PCI bridge is not
# "dma-coherent" (nor is the root, which QEMU also says it on and the
# kernel would take for the bridge, dt-coherent-1) - a card that does
# not see the CPUs' caches; the
# kernel maps its driver's DMA memory uncached, and every check below
# must pass the same.

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
HERE=$(dirname "$0")
if [ "$ARCH" = aarch64 ]; then NIC=${NIC:-virtio-net-device}; else NIC=${NIC:-virtio-net-pci}; fi
case "$NIC" in
    e1000*) DRIVER=e1000 ;;
    igb) DRIVER=igb ;;
    *) DRIVER=nic ;;
esac
TREE=
if [ "${NONCOHERENT:-0}" = 1 ]; then
    [ "$ARCH" = aarch64 ] || { echo "FAIL: NONCOHERENT is for aarch64's tree"; exit 1; }
    qemu-system-aarch64 -M virt -cpu cortex-a72 -m 512M -display none -machine dumpdtb="$LOG.virt.dtb" 2>/dev/null \
        || { echo "FAIL: QEMU did not write out its device tree"; exit 1; }
    python3 -I "$HERE/dtb-without.py" "$LOG.virt.dtb" "$LOG.noncoherent.dtb" pcie@10000000 dma-coherent / dma-coherent \
        || { echo "FAIL: the tree without the bridge's dma-coherent could not be made"; exit 1; }
    TREE="-dtb $LOG.noncoherent.dtb"
fi
# `niccheck`, and when it is over `niccheck restart`: the driver made
# to hang, stopped by init, started again.
# Once the network service has its address: until then it asks for one
# (DHCP, K30), and its frames would be counted with niccheck's.
KEYS="see:this,machine,is n i c c h e c k ret ~ n i c c h e c k spc r e s t a r t ret ~~"

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

# boot LOG OURS THEIRS [MORE]: the machine, its card's frames going to
# UDP port OURS on this host and coming from whoever sends to THEIRS;
# MORE typed after KEYS.
boot() {
    net="-netdev socket,id=n0,udp=127.0.0.1:$2,localaddr=127.0.0.1:$3"
    keys="$KEYS ${4:-}"
    if [ "$ARCH" = aarch64 ]; then
        KEYS="$keys" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0 $net -device $NIC,netdev=n0 $TREE" \
            "$HERE/aarch64-boot.sh" "$IMAGE" "$1" 40
    else
        DISK="$DISK" SMP=1 KEYS="$keys" QEMU_ARGS="$net -device $NIC,netdev=n0" \
            "$HERE/qemu-boot.sh" "$IMAGE" "$1" 40
    fi
}

rm -f "$LOG.ports" "$LOG.wire"
"$HERE/wire.py" "$LOG.ports" "$LOG.wire" &
wire=$!
ticks=0
until [ -s "$LOG.ports" ] || [ $ticks -ge 50 ]; do
    sleep 0.1
    ticks=$((ticks + 1))
done
[ -s "$LOG.ports" ] || { kill $wire 2>/dev/null; fail "the other end of the wire did not start"; }
read -r ours theirs < "$LOG.ports"

echo "Booting $ARCH with a network card ($DRIVER) wired to this host (log: $LOG)..."
boot "$LOG" "$ours" "$theirs"
kill -TERM $wire 2>/dev/null
wait $wire

grep -aq "\[$DRIVER\] .* at .*: address ..:..:..:..:..:.., link up" "$LOG" || fail "the card's driver ($DRIVER) did not start"
if [ -n "$TREE" ]; then
    grep -aq '^\[pci\] PCI Express: .*; devices do NOT see the caches: their DMA memory uncached' "$LOG" \
        || fail "the kernel did not read the bridge as not dma-coherent"
    grep -aq '^\[dma\] [0-9]* pages at 0x[0-9a-f]* for a device that does not see the caches: mapped uncached (K206)' "$LOG" \
        || fail "the card's DMA memory was not mapped uncached"
fi
grep -aq '\[niccheck\] FAILED' "$LOG" && { grep -a '\[niccheck\] FAILED' "$LOG"; fail "niccheck found a fault"; }
grep -aq '\[niccheck\] [0-9]* checks, all passed: card' "$LOG" || fail "niccheck did not finish"
cat "$LOG.wire" 2>/dev/null
grep -q '^wire: ok' "$LOG.wire" || fail "the other end of the wire saw something wrong"
# Both ends name the card: the address the driver read from it is the
# one its frames carry.
said=$(grep -ao 'all passed: card ..:..:..:..:..:..' "$LOG" | sed 's/.*card //')
grep -q "frames from $said:" "$LOG.wire" || fail "the card says it is $said, and its frames say otherwise"
# What niccheck counted as sent is what arrived here - nothing lost on
# the way out, and nothing sent that was not counted.
# (and two more by the second run, one to each driver.)
sent=$(grep -ao '[0-9]* frames out' "$LOG" | sed 's/ .*//')
grep -q "^wire: ok: $((sent + 2)) frames from" "$LOG.wire" || fail "niccheck counted $sent frames out (and 2 more later), the wire another number"

# The second run: the driver hung, init stopped it and started another,
# and the card worked with that one.
grep -aq "\[$DRIVER\] asked to stall" "$LOG" || fail "the driver was not asked to hang"
grep -aq "\[init\] $DRIVER has not answered for 2 s - stopping it" "$LOG" || fail "init did not notice a driver that hangs"
grep -aq "\[init\] $DRIVER ended with code -1001 - restarting it" "$LOG" || fail "init did not start the driver again"
[ "$(grep -ac "\[$DRIVER\] .* at .*: address " "$LOG")" -eq 2 ] || fail "there should have been two drivers, one after the other"
grep -aq '\[niccheck\] restart: [0-9]* checks, all passed' "$LOG" || fail "the card did not work again after its driver was restarted"

echo "Booting it again with the cable going nowhere (log: $LOG.alone)..."
# On a PC, also the cable pulled out and put back (K32), through QEMU's
# monitor: the network service says so, and asks DHCP again when it is
# back (nobody answers here: the address stays).
LINK=
[ "$ARCH" = aarch64 ] || LINK="!set_link,n0,off see:the,link,is,down !set_link,n0,on see~~:no,DHCP,server,answered:,still"
# K83 (m7-power-1): an Intel card's driver stopped and started again
# (`service restart e1000`): the old one quiets the card and puts it in
# D3hot (the 82574L; QEMU's 82540EM has no power management and stays
# in D0), the new one takes it back to D0 before it sets it up.
SLEEP=
[ "$ARCH" = x86_64 ] && [ "$DRIVER" = e1000 ] && SLEEP=" s e r v i c e spc r e s t a r t spc e 1 0 0 0 ret see:link,up e n e r g y ret see:left,D0"
# igb (igb-1): the 82576 has power management - D3hot and back, as the
# 82574L - on both machines (PCI on a PC, PCI Express on virt).
[ "$DRIVER" = igb ] && SLEEP=" s e r v i c e spc r e s t a r t spc i g b ret see:link,up e n e r g y ret see:left,D0"
boot "$LOG.alone" "$ours" "$theirs" "$LINK$SLEEP"
grep -aq '\[niccheck\] nobody answers on this network' "$LOG.alone" || { LOG="$LOG.alone"; fail "with nobody on the wire, niccheck did not say so"; }
grep -aq 'niccheck.* exited with code 77' "$LOG.alone" || { LOG="$LOG.alone"; fail "with nobody on the wire, niccheck did not end with code 77"; }
if [ -n "$LINK" ]; then
    grep -aq '\[net\] the link is down: nothing reaches the network until it is back' "$LOG.alone" || { LOG="$LOG.alone"; fail "the network service did not notice the cable pulled out (K32)"; }
    grep -aq '\[net\] the link is back: asking DHCP again' "$LOG.alone" || { LOG="$LOG.alone"; fail "the network service did not notice the cable put back (K32)"; }
    grep -aq '\[net\] no DHCP server answered: still ' "$LOG.alone" || { LOG="$LOG.alone"; fail "the address did not stay when no DHCP server answered (K32)"; }
fi
if [ -n "$SLEEP" ]; then
    LOG="$LOG.alone"
    if [ "$DRIVER" = igb ]; then
        # AArch64's log ends its lines with CR LF: read without the CRs.
        said() { tr -d '\r' < "$LOG" | grep -aq${3:-} "$1" || fail "$2"; }
        said '\[igb\] stopping (SIGTERM): the card quiet, in D3hot$' "the stopped driver did not put the 82576 in D3hot (K83)"
        said '\[pci\] .*: D0 -> D3, for its driver$' "the kernel did not say the card went to D3hot"
        said '\[igb\] the card was in D3hot - back in D0 (K83)$' "the new driver did not take the card back to D0"
        said '\[pci\] .*: D3 -> D0, for its driver$' "the kernel did not say the card came back to D0"
        said '^  [0-9a-f]{2}:[0-9a-f]{2}\.[0-7] now D0: left D0 1 time\(s\); D3hot [0-9]+\.[0-9]{2} s$' "energy did not say the card's time in D3hot (K247)" E
    elif [ "$NIC" = e1000e ]; then
        grep -aq '\[e1000\] stopping (SIGTERM): the card quiet, in D3hot$' "$LOG" || fail "the stopped driver did not put the 82574L in D3hot (K83)"
        grep -aq '\[pci\] .*: D0 -> D3, for its driver$' "$LOG" || fail "the kernel did not say the card went to D3hot"
        grep -aq '\[e1000\] the card was in D3hot - back in D0 (K83)$' "$LOG" || fail "the new driver did not take the card back to D0"
        grep -aq '\[pci\] .*: D3 -> D0, for its driver$' "$LOG" || fail "the kernel did not say the card came back to D0"
        # K247 (small-power-1): `energy` after the restart says the
        # card's time in D3hot, counted by the kernel.
        grep -aqE '^  [0-9a-f]{2}:[0-9a-f]{2}\.[0-7] now D0: left D0 1 time\(s\); D3hot [0-9]+\.[0-9]{2} s$' "$LOG" || fail "energy did not say the card's time in D3hot (K247)"
    else
        grep -aq '\[e1000\] stopping (SIGTERM): the card quiet; it has no power state to go to (NotFound) - left in D0$' "$LOG" || fail "the stopped driver did not say the 82540EM stays in D0 (K83)"
    fi
    [ "$(grep -ac "\[$DRIVER\] .* at .*: address ..:..:..:..:..:.., link up" "$LOG")" -eq 2 ] || fail "the card was not set up again, link up, after its driver's restart"
fi
exit 0
