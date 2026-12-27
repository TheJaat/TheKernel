#!/bin/sh
# aarch64-cpuoff-test.sh - K79's move test on AArch64 (small-kernel-1):
# an NVMe controller's message interrupts really moved off a CPU that
# goes offline, and home again when it comes back, under load.
#
# Two `virt` machines with four CPUs, their system disk on NVMe (four
# queues, one message interrupt each: entry n on CPU n, K79) and a
# virtio-net card on PCI (receive on entry 0, CPU 0; transmit on entry
# 1, CPU 1 - the line the pings keep firing, as on the PC), booted
# with `cpuoff=cycle` (cpuoff.rs): once CPU 1's line is firing, the
# kernel takes CPU 1 offline three times - its lines moved first, then
# PSCI's CPU_OFF - waits until its line has fired again on another CPU,
# and brings it back (CPU_ON), waiting until it takes its own line again
# and runs a thread. Meanwhile the shell pings the host 40 times in the
# background and reads and writes the disk.
#
#   v2m  a GICv2 with its v2m frame: the line is a shared interrupt,
#        rerouted in the distributor (`gic::cpu_leaving`);
#   its  a GICv3 with an ITS: the line is an LPI, moved to the boot
#        CPU's collection and back (MOVI, then a SYNC for each
#        redistributor).
#
# Checked, on each: the three rounds (CPU 1 off, its line firing
# elsewhere and never on it while off, back and taking its own again,
# a thread run on it), the kernel's word that it moved the line each
# way (rerouted, or ITS events moved), and nothing lost - every ping
# answered, every disk check passed, every copy read back whole.
#
#   usage: aarch64-cpuoff-test.sh IMAGE DISK LOG
set -u
IMAGE=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)

fail() {
    echo "FAIL: $1 (logs: $LOG.v2m, $LOG.its)"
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

[ -f "$DISK" ] || fail "no test disk at $DISK"
run="see~~:this,machine,is $(keys 'ping 10.0.2.2 40 &') ret ~"
for n in 1 2 3 4 5 6 7 8; do
    run="$run $(step "disk-$n" 'disk check' "cp long copy$n" "wc copy$n")"
done
run="$run see~~:started,again,3,times,under,load see~~:40,sent,to,10.0.2.2 $(keys 'echo == end ==') ret ~"

boot() { # boot NAME MACHINE
    cp "$DISK" "$DISK.$1" || fail "cannot copy the disk"
    SLOTS=4 KEYS="$run" MACHINE="$2" QEMU_ARGS="-smp 4 -append cpuoff=cycle -device pcie-root-port,id=rp0,chassis=1 \
-drive file=$DISK.$1,format=raw,if=none,id=d0 -device nvme,serial=taaj,drive=d0,bus=rp0 \
-netdev user,id=net0 -device virtio-net-pci,netdev=net0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG.$1" 300 > /dev/null 2>&1
    rm -f "$DISK.$1"
}
echo "Booting AArch64 twice with 4 CPUs, NVMe and virtio-net, CPU 1 switched off and on under load: GICv2 with v2m, GICv3 with an ITS (logs: $LOG.v2m, $LOG.its)..."
boot v2m ""
boot its ",gic-version=3"

said=""
for machine in v2m its; do
    text="$LOG.$machine.text"
    tr -d '\r' < "$LOG.$machine" > "$text"
    logged() { # logged PATTERN WHY
        grep -aEq "$1" "$text" || fail "$machine: $2"
    }
    part() { # the lines after "== NAME ==", to the next mark
        awk -v start="== $1 ==" '$0 == start || index($0, "> " start) && substr($0, length($0) - length(start) + 1) == start { on = 1; next } /(^|> )== [a-z0-9-]+ ==$/ { on = 0 } on' "$text"
    }
    grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED|panicked' "$text" && fail "$machine: the kernel stopped"
    logged '^== end ==$' "the steps did not all run"
    logged 'cpuoff=cycle: CPU 1 is switched off' "the kernel was not given cpuoff=cycle"
    logged '^\[nvme\] .*MSI-X' "NVMe was not given MSI-X interrupts"
    if [ $machine = v2m ]; then
        logged '^\[irq\] message interrupt [0-9]+ \(v2m\), entry 1: raised on CPU 1$' "NVMe's entry 1 was not raised on CPU 1 (v2m)"
        logged '\[irq\] CPU 1 leaving: [1-9][0-9]* shared interrupt\(s\) rerouted to the boot CPU, 0 ITS event\(s\) moved' "CPU 1's shared interrupts were not rerouted as it left"
        logged '\[irq\] CPU 1 back: [1-9][0-9]* shared interrupt\(s\) routed home' "CPU 1's shared interrupts were not routed home"
        moves=$(grep -ac '\[irq\] CPU 1 leaving: [1-9][0-9]* shared' "$text")
    else
        logged '\[irq\] message interrupt [0-9]+ \(ITS\), entry 1: raised on CPU 1$' "NVMe's entry 1 was not raised on CPU 1 (ITS)"
        logged '\[irq\] CPU 1 leaving: 0 shared interrupt\(s\) rerouted to the boot CPU, [1-9][0-9]* ITS event\(s\) moved \(MOVI\)' "CPU 1's ITS events were not moved as it left"
        logged '\[irq\] CPU 1 back: 0 shared interrupt\(s\) routed home, [1-9][0-9]* ITS event\(s\) moved home' "CPU 1's ITS events were not moved home"
        grep -aq '\[irq\] ITS: events not moved' "$text" && fail "its: the ITS refused a move"
        moves=$(grep -ac '\[irq\] CPU 1 leaving: 0 shared interrupt(s) rerouted to the boot CPU, [1-9]' "$text")
    fi
    [ "$moves" -ge 3 ] || fail "$machine: CPU 1's lines were moved $moves time(s), not 3"
    grep -aq '\[cpuoff\] FAILED' "$text" && fail "$machine: $(grep -a '\[cpuoff\] FAILED' "$text" | head -1)"
    for round in 1 2 3; do
        logged "\[cpuoff\] round $round: CPU 1 Off; while off its lines took [1-9][0-9]* interrupt\(s\), on other CPUs, 0 on it; back, it took its own again and ran a thread: yes$" "round $round of the cycle did not pass"
    done
    logged '\[cpuoff\] done: CPU 1 switched off and started again 3 times under load$' "the cycle did not finish"
    for n in 1 2 3 4 5 6 7 8; do
        part "disk-$n" | grep -aEq '^disk check: all [0-9]+ checks passed$' || fail "$machine: disk check $n failed"
        part "disk-$n" | grep -aEq "^copy$n: 300 lines, 1200 words, 4692 bytes$" || fail "$machine: copy $n did not read back"
    done
    logged '40 sent to 10\.0\.2\.2, 40 answered$' "not every ping was answered"
    grep -aEq 'gave up|timed out' "$text" && fail "$machine: a driver gave up waiting: $(grep -aE 'gave up|timed out' "$text" | head -1)"
    taken=$(sed -n 's/^.*\[cpuoff\] round 1: .* while off its lines took \([0-9]*\) .*/\1/p' "$text" | head -1)
    said="$said; $machine: moved $moves times, $taken interrupt(s) elsewhere in round 1"
done
echo "aarch64-cpuoff-test: CPU 1's lines (virtio-net's transmit, NVMe's queue 1) moved off it and home again three times under load, nothing lost$said"
