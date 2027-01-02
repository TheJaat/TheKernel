#!/bin/sh
# aarch64-netdebug-test.sh - the kernel's log over the network on AArch64
# (TheTaaJ K225, netdebug-aarch64-1): as netdebug-test.sh's first boot on
# a PC. With `netdebug=10.0.2.15,10.0.2.2:PORT` on the command line
# (QEMU's -append, the tree's /chosen/bootargs), the kernel keeps the
# e1000 on QEMU virt's PCI Express bus for itself and sends its log to
# the host as UDP; QEMU's user network makes 10.0.2.2 this host, whose
# UDP port PORT is tools/netdebug.py.
#
#   usage: aarch64-netdebug-test.sh IMAGE DISK LOG
#
# Seven boots:
#   1. QEMU's own tree (its bridge "dma-coherent"): the e1000 is kept by
#      the kernel and not handed to init; init's network service gets the
#      virtio-mmio card and its address; the host receives the boot's
#      kernel lines, each as the serial port has it - those said before
#      the card was up too, from the kernel's first, marked "[late] "
#      (k225-netdebug-1, netdebug-early.py)
#   2. the tree without the bridge's "dma-coherent" (dtb-without.py, as
#      net-test.sh's NONCOHERENT): the card's rings are cached memory, so
#      the kernel must not take it - it says why, the card goes to init
#      as any other. It takes a virtio card in the tree's places instead
#      (k225-rest-2), whose own "dma-coherent" QEMU writes: a second
#      virtio-net-device is there for it, init's network on the first
#   3. a virtio network card on the PCI bus instead of the e1000
#      (k225-netdebug-1): the kernel keeps it, through its modern
#      interface, and the host receives the boot's lines as in 1
#   4. no PCI card, two virtio network cards in the tree's places
#      (k225-rest-1): the kernel keeps the first, through virtio-mmio's
#      version 1 (QEMU's default), init gets the other; as in 1
#   5. the same with the places' version 2 (force-legacy=false)
#   6. the gdb-stub kernel (GDB_IMAGE, GDB_ELF; k225-rest-1), its e1000
#      kept: it waits for gdb on the card's UDP port 6667 (forwarded by
#      QEMU); a scripted gdb (gdb-client.py, through tools/netdebug.py
#      --gdb, its session begun with netdebug=...,token=; k225-rest-2) reads the registers and memory, stops at a breakpoint in
#      smp::start, writes a register, steps and detaches - and the boot
#      goes on to the end. The host's gdb is only for x86 unless it is
#      gdb-multiarch, so the client speaks the protocol itself; with
#      gdb-multiarch, gdb itself does the same after it (break, step,
#      registers, memory). The session (k225-rest-2's third review) is
#      the token's challenge and tagged datagrams: netdebug.py reads the
#      token from a file, the client gives it on netdebug.py's TCP port
#      (gdb-multiarch reaches it through its 0600 Unix socket instead);
#      the token is in no log, the serial port's nor the host's.
#   7. with ESP (the UEFI loader's partition, aarch64-esp's) and the
#      Makefile's KERNEL_SIGN and KERNEL_KEY: the same gdb-stub kernel
#      started by AAVMF and TheTaaJBoot, its command line the menu's
#      (k225-rest-2's third review): the loader's "taaj,uefi" in
#      /chosen makes the kernel ask the firmware about Secure Boot (off:
#      it waits), where boot 6, QEMU's -kernel, has no firmware to ask;
#      gdb-client.py's session the same.
set -u
IMAGE=$1
DISK=$2
LOG=$3
GDB_IMAGE=${GDB_IMAGE:-}
GDB_ELF=${GDB_ELF:-}
HERE=$(cd "$(dirname "$0")" && pwd)
TOOLS=$(cd "$HERE/../../../tools" && pwd)

fail() { echo "FAIL: $1 (logs: $LOG.*)"; exit 1; }
[ -f "$DISK" ] || fail "no test disk at $DISK"
# A free UDP port on this machine, for the host's end.
PORT=$(python3 -I -c 'import socket; s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
LINE="netdebug=10.0.2.15,10.0.2.2:$PORT"

# boot NAME [QEMU options]: one boot, the host listening, until init's
# network service has its address; then the host's end gets two seconds
# more. The disk and init's card are virtio-mmio devices, as in
# net-test.sh; the kernel's card (DEBUG_CARD, an e1000 if not given) is
# on the PCI bus. No spaces in LINE, so it goes through QEMU_ARGS whole.
boot() {
    name=$1
    shift
    log=$LOG.$name
    rm -f "$log" "$log.host" "$log.ready"
    # HOST_ARGS: more for the host's end (gdb's port, for boot 6).
    python3 -I "$TOOLS/netdebug.py" --port "$PORT" --log "$log.host" --ready "$log.ready" --seconds 600 ${HOST_ARGS:-} > /dev/null 2> "$log.host.err" &
    host=$!
    waited=0
    until [ -e "$log.ready" ] || [ $waited -gt 50 ]; do sleep 0.1; waited=$((waited + 1)); done
    [ -e "$log.ready" ] || fail "$name: the host's end did not start"
    # BOOT_IMAGE: another kernel (boot 6's); DEBUG_NET: more for the
    # kernel's card's network (gdb's forwarded port). UEFI (boot 7): the
    # loader's partition instead, the command line its menu's; SECONDS:
    # the limit (UEFI firmware takes its time under TCG).
    append="-append $LINE"
    [ -z "${UEFI:-}" ] || append=
    # (Unanchored, as each serial check of it below: the shell's prompt
    # is on this same serial line, and the line can follow it - or land
    # inside a typed line, "tcpsend 10.0.2.[net] this machine is ..." in
    # AArch64's tcp log. test-robust-1.)
    UNTIL='\[net\] this machine is' \
        QEMU_ARGS="$append -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0 -netdev user,id=debug${DEBUG_NET:+,$DEBUG_NET} -device ${DEBUG_CARD:-e1000},netdev=debug -netdev user,id=n0 -device virtio-net-device,netdev=n0 $*" \
        "$HERE/aarch64-boot.sh" "${BOOT_IMAGE:-$IMAGE}" "$log" "${SECONDS_LIMIT:-60}" > "$log.out" 2>&1
    sleep 2
    kill $host 2> /dev/null || true
    wait $host 2> /dev/null || true
    tr -d '\r' < "$log" > "$log.text" 2> /dev/null || : > "$log.text"
    tr -d '\r' < "$log.host" > "$log.host.text" 2> /dev/null || : > "$log.host.text"
}
serial() { grep -aqE "$2" "$LOG.$1.text" || fail "$1: $3"; }
host() { grep -aqE "$2" "$LOG.$1.host.text" || fail "$1: $3 (the host received $(wc -c < "$LOG.$1.host.text") bytes)"; }
stopped() { grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED|panicked at' "$LOG.$1.text" && fail "$1: the kernel stopped"; }

# 1. QEMU's tree: the card kept, the log to the host.
echo "Booting AArch64 with an e1000 kept for debugging, its log to UDP port $PORT (log: $LOG.boot)..."
boot boot
stopped boot
serial boot "command line +.*$LINE" "the kernel did not have the option on its command line"
grep -aE '^\[pci\] .* 8086:100e ' "$LOG.boot.text" > /dev/null || fail "boot: no e1000 on the PCI bus"
serial boot '\[netdebug\] [0-9a-f:.]+ 82540EM kept by the kernel, [0-9a-f:]{17} at 10\.0\.2\.15: the log goes to 10\.0\.2\.2:'"$PORT"' too' "the kernel did not take the card"
serial boot '\[pci\] [0-9a-f:.]+: kept by the kernel' "the card was not kept from init"
# The network service goes on, on the other card - and no user-space
# driver was given the kernel's.
serial boot '\[net\] this machine is [0-9.]+/[0-9]+ on card ' "the network service got no address on the virtio card"
# (Anywhere on a line, test-robust-1: a driver's line after the prompt
# must not hide from this.)
grep -aE '\[e1000\] ' "$LOG.boot.text" && fail "boot: a user-space driver was given the kernel's card"
host boot '^\[netdebug\] .* kept by the kernel' "the card's own line did not reach the host"
# Every kernel line after the card's, in the serial log, is also the
# host's (netdebug-test.sh's comparison, its exceptions the same: the
# console self-test's polled line is the serial port's alone).
after=$(awk '/\[netdebug\] .* kept by the kernel/ { on = 1 } on && /^\[[a-z]+\] / && !/^\[(pci|netdebug)\]/ && !/written polled as a panic writes/ { print }' "$LOG.boot.text" | sort -u)
missing=$(printf '%s\n' "$after" | grep -avxFf "$LOG.boot.host.text" || true)
total=$(printf '%s\n' "$after" | grep -ac . || true)
[ -z "$missing" ] || fail "boot: $(printf '%s\n' "$missing" | grep -ac .) of $total kernel lines did not reach the host, the first: $(printf '%s\n' "$missing" | head -1)"
[ "$total" -ge 20 ] || fail "boot: only $total kernel lines to compare"
# And those before it (k225-netdebug-1).
early=$(python3 -I "$HERE/netdebug-early.py" "$LOG.boot.text" "$LOG.boot.host.text") || fail "boot: $early"
echo "aarch64-netdebug-test: the boot's start: $early"

# 2. A bridge that does not see the caches: the card left alone, and a
# virtio-mmio card kept instead (k225-rest-2).
qemu-system-aarch64 -M virt -cpu cortex-a72 -m 512M -display none -machine dumpdtb="$LOG.virt.dtb" 2> /dev/null \
    || fail "QEMU did not write out its device tree"
# Both the bridge's dma-coherent and the root's, which QEMU writes too and
# a device inherits since dt-coherent-1 (as net-test.sh's NONCOHERENT):
# without the root's, the bus was still coherent (k225-netdebug-1's bug 4).
python3 -I "$HERE/dtb-without.py" "$LOG.virt.dtb" "$LOG.noncoherent.dtb" pcie@10000000 dma-coherent / dma-coherent \
    || fail "the tree without the bridge's dma-coherent could not be made"
echo "Booting it again, its PCI bridge not dma-coherent: the card must be left alone, a virtio-mmio card kept instead (log: $LOG.noncoherent)..."
boot noncoherent -dtb "$LOG.noncoherent.dtb" -netdev user,id=n1 -device virtio-net-device,netdev=n1
stopped noncoherent
serial noncoherent '\[netdebug\] [0-9a-f:.]+ 82540EM: the PCI bus does not see the caches \(no dma-coherent\) - not used' "the kernel did not refuse the card on a bus that does not see the caches"
grep -aE '\[netdebug\] [0-9a-f]+:[0-9a-f.]+ .* kept by the kernel' "$LOG.noncoherent.text" && fail "noncoherent: the kernel kept the PCI card all the same"
grep -aE '\[pci\] [0-9a-f:.]+: kept by the kernel' "$LOG.noncoherent.text" && fail "noncoherent: a PCI function was kept from init"
serial noncoherent '\[netdebug\] 0x[0-9a-f]+ virtio-net \(mmio, legacy\) kept by the kernel' "the kernel did not go on to the virtio-mmio card ($(grep -a '\[netdebug\]' "$LOG.noncoherent.text" | tail -1))"
serial noncoherent '\[net\] this machine is [0-9.]+/[0-9]+ on card ' "the network service got no address"
host noncoherent '^\[netdebug\] .* virtio-net \(mmio, legacy\) kept by the kernel' "the virtio-mmio card's line did not reach the host"

# 3. A virtio card on the PCI bus kept instead.
echo "Booting it again with a virtio network card on the PCI bus for the kernel (log: $LOG.virtio)..."
DEBUG_CARD=virtio-net-pci boot virtio
stopped virtio
grep -aE '^\[pci\] .* 1af4:10(00|41) ' "$LOG.virtio.text" > /dev/null || fail "virtio: no virtio network card on the PCI bus"
serial virtio '\[netdebug\] [0-9a-f:.]+ virtio-net \(modern\) kept by the kernel, [0-9a-f:]{17} at 10\.0\.2\.15: the log goes to 10\.0\.2\.2:'"$PORT"' too' "the kernel did not take the virtio card"
serial virtio '\[net\] this machine is [0-9.]+/[0-9]+ on card ' "the network service got no address on the virtio-mmio card"
host virtio '^\[netdebug\] .* kept by the kernel' "the card's own line did not reach the host"
host virtio '^\[net\] this machine is' "the network service's line did not reach the host"
early_virtio=$(python3 -I "$HERE/netdebug-early.py" "$LOG.virtio.text" "$LOG.virtio.host.text") || fail "virtio: $early_virtio"

# 4 and 5. A virtio card in one of the tree's places (k225-rest-1): no PCI
# card at all, the kernel's card and init's both virtio-net-device.
# mmio NAME INTERFACE [QEMU options]
mmio() {
    name=$1
    interface=$2
    shift 2
    echo "Booting it again with virtio network cards in the tree's places only, $interface (log: $LOG.$name)..."
    DEBUG_CARD=virtio-net-device boot "$name" "$@"
    stopped "$name"
    serial "$name" '\[netdebug\] 0x[0-9a-f]+ virtio-net \(mmio, '"$interface"'\) kept by the kernel, [0-9a-f:]{17} at 10\.0\.2\.15: the log goes to 10\.0\.2\.2:'"$PORT"' too' "the kernel did not take the virtio-mmio card ($(grep -a '\[netdebug\]' "$LOG.$name.text" | head -1))"
    kept=$(sed -n 's/^\[netdebug\] \(0x[0-9a-f]*\) virtio-net (mmio.*/\1/p' "$LOG.$name.text" | head -1)
    serial "$name" "^\\[virtio\\] $kept: kept by the kernel for debugging over the network, not handed to init" "the kept card's place was handed to init all the same"
    serial "$name" '^\[virtio\] [0-9]+ of [0-9]+ devices handed to init' "the devices were not handed to init"
    serial "$name" '\[net\] this machine is [0-9.]+/[0-9]+ on card ' "the network service got no address on the other card"
    grep -aE '^\[pci\] [0-9a-f:.]+: kept by the kernel' "$LOG.$name.text" && fail "$name: a PCI function was kept"
    host "$name" '^\[netdebug\] .* kept by the kernel' "the card's own line did not reach the host"
    host "$name" '^\[net\] this machine is' "the network service's line did not reach the host"
    python3 -I "$HERE/netdebug-early.py" "$LOG.$name.text" "$LOG.$name.host.text" || fail "$name: the boot's first lines"
}
early_mmio=$(mmio mmio legacy) || { echo "$early_mmio"; exit 1; }
echo "$early_mmio"
early_modern=$(mmio mmio-modern modern -global virtio-mmio.force-legacy=false) || { echo "$early_modern"; exit 1; }
echo "$early_modern"

# 6. gdb over the network (k225-rest-1).
if [ -n "$GDB_IMAGE" ]; then
    [ -f "$GDB_IMAGE" ] && [ -f "$GDB_ELF" ] || fail "no gdb-stub kernel at $GDB_IMAGE ($GDB_ELF)"
    BREAK=$(nm -C "$GDB_ELF" | sed -n 's/^\([0-9a-f]*\) . kernel64::arch::aarch64::smp::start$/\1/p' | head -1)
    [ -n "$BREAK" ] || fail "no kernel64::arch::aarch64::smp::start in the gdb kernel's symbols"
    UDP=$(python3 -I -c 'import socket; s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
    TCP=$(python3 -I -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
    # With a token (k225-rest-2's second and third reviews): the
    # session is the host's proof that it has it, then tagged datagrams;
    # netdebug.py reads it from a file of this user's alone.
    TOKEN=$(python3 -I -c 'import secrets; print(secrets.token_hex(16))')
    (umask 077 && printf '%s\n' "$TOKEN" > "$LOG.token")
    PLAIN_LINE=$LINE
    LINE="$PLAIN_LINE,token=$TOKEN"
    echo "Booting the gdb-stub kernel, gdb over the e1000 (UDP $UDP, gdb's TCP $TCP; log: $LOG.gdb)..."
    rm -f "$LOG.gdb" "$LOG.gdb.client"
    # The client waits for the kernel's word, then connects.
    (
        waited=0
        until grep -aq '^\[gdb\] waiting for gdb over the network' "$LOG.gdb" 2> /dev/null || [ $waited -gt 1800 ]; do sleep 0.1; waited=$((waited + 1)); done
        TAAJ_GDB_TOKEN=$TOKEN timeout 150 python3 -I "$HERE/gdb-client.py" "$TCP" "$BREAK" 120 > "$LOG.gdb.client" 2>&1
    ) &
    client=$!
    BOOT_IMAGE=$GDB_IMAGE DEBUG_NET="hostfwd=udp:127.0.0.1:$UDP-:6667" HOST_ARGS="--gdb $TCP --kernel 127.0.0.1:$UDP --token-file $LOG.token" boot gdb
    wait $client 2> /dev/null || true
    stopped gdb
    # k225-rest-2: the stub asks the firmware first; booted without UEFI
    # (-kernel), there is none to ask.
    serial gdb '^\[gdb\] Secure Boot: no UEFI firmware to ask$' "the kernel did not say what it found of Secure Boot"
    serial gdb '^\[gdb\] waiting for gdb over the network' "the kernel did not wait for gdb over the network"
    grep -aq 'gdb-client: detached' "$LOG.gdb.client" || fail "gdb: the scripted gdb failed: $(grep -a 'FAIL' "$LOG.gdb.client" | head -1) (all: $LOG.gdb.client)"
    serial gdb '^\[gdb\] going on$' "the kernel did not go on after gdb"
    serial gdb '\[net\] this machine is' "the boot did not finish after gdb detached"
    host gdb '^\[gdb\] going on' "the log after gdb did not reach the host"
    # The token (k225-rest-2's third review): hidden, and in no log.
    serial gdb "command line +.*,token=\(hidden\)" "the kernel's command line line did not hide the token"
    grep -aq "$TOKEN" "$LOG.gdb.text" && fail "gdb: the token is in the serial log"
    grep -aq "$TOKEN" "$LOG.gdb.host.text" && fail "gdb: the token reached the host in the log's datagrams"
    grep -aq ', 1 session(s), 0 datagram(s) refused' "$LOG.gdb.host.err" || fail "gdb: the host's end did not have one session with no datagram refused ($(tail -1 "$LOG.gdb.host.err"))"
    sed 's/^/  /' "$LOG.gdb.client"
    if command -v gdb-multiarch > /dev/null; then
        echo "gdb-multiarch found: the same with gdb itself (log: $LOG.gdbm)..."
        rm -f "$LOG.gdbm" "$LOG.gdbm.gdb"
        (
            waited=0
            until grep -aq '^\[gdb\] waiting for gdb over the network' "$LOG.gdbm" 2> /dev/null || [ $waited -gt 1800 ]; do sleep 0.1; waited=$((waited + 1)); done
            timeout 150 gdb-multiarch -batch -nx -ex 'set pagination off' -ex 'set confirm off' -ex 'set remotetimeout 30' \
                -ex "target remote | nc -U $LOG.gdb.sock" -ex 'info registers pc sp' -ex 'x/2xg $sp' \
                -ex "break *0x$BREAK" -ex 'continue' -ex 'info registers pc' -ex 'stepi' -ex 'info registers pc' -ex 'bt 3' -ex 'detach' \
                "$GDB_ELF" > "$LOG.gdbm.gdb" 2>&1
        ) &
        client=$!
        BOOT_IMAGE=$GDB_IMAGE DEBUG_NET="hostfwd=udp:127.0.0.1:$UDP-:6667" HOST_ARGS="--gdb-socket $LOG.gdb.sock --kernel 127.0.0.1:$UDP --token-file $LOG.token" boot gdbm
        wait $client 2> /dev/null || true
        grep -aEq "^Breakpoint 1, 0x0*$BREAK in kernel64::arch::aarch64::smp::start" "$LOG.gdbm.gdb" || fail "gdb-multiarch: no stop at the breakpoint ($(tail -3 "$LOG.gdbm.gdb" | tr '\n' ' '))"
        grep -aEq 'Detaching from program|detached' "$LOG.gdbm.gdb" || fail "gdb-multiarch: did not detach"
        serial gdbm '^\[gdb\] going on$' "gdb-multiarch: the kernel did not go on"
        GDB_SAID="; gdb-multiarch itself: break, stepi, registers, memory, detached"
    else
        GDB_SAID="; no gdb-multiarch on this host: gdb's protocol by gdb-client.py only"
    fi
    # 7. Through UEFI and TheTaaJBoot (k225-rest-2's third review).
    UEFI_SAID="; no UEFI boot (no ESP)"
    if [ -n "${ESP:-}" ]; then
        [ -f "$ESP" ] || fail "no loader partition at $ESP"
        echo "Booting the gdb-stub kernel through AAVMF and TheTaaJBoot, gdb over the e1000 (log: $LOG.uefi)..."
        cp "$ESP" "$LOG.esp"
        cp "$GDB_IMAGE" "$LOG.Gdb"
        "${KERNEL_SIGN:?the Makefile gives KERNEL_SIGN}" sign "${KERNEL_KEY:?the Makefile gives KERNEL_KEY}" "$LOG.Gdb"
        printf '# aarch64-netdebug-test.sh, boot 7\ntimeout 0\nentry TheTaaJ | \\kernel\\Gdb | %s\n' "$LINE" > "$LOG.menu"
        mcopy -o -i "$LOG.esp" "$LOG.Gdb" ::/kernel/Gdb
        mcopy -o -i "$LOG.esp" "$LOG.Gdb.sig" ::/kernel/Gdb.sig
        mcopy -o -i "$LOG.esp" "$LOG.menu" ::/kernel/menu.cfg
        rm -f "$LOG.Gdb" "$LOG.Gdb.sig" "$LOG.menu" "$LOG.uefi" "$LOG.uefi.client"
        (
            waited=0
            until grep -aq '^\[gdb\] waiting for gdb over the network' "$LOG.uefi" 2> /dev/null || [ $waited -gt 3000 ]; do sleep 0.1; waited=$((waited + 1)); done
            TAAJ_GDB_TOKEN=$TOKEN timeout 150 python3 -I "$HERE/gdb-client.py" "$TCP" "$BREAK" 120 > "$LOG.uefi.client" 2>&1
        ) &
        client=$!
        UEFI=$LOG.esp SECONDS_LIMIT=300 DEBUG_NET="hostfwd=udp:127.0.0.1:$UDP-:6667" HOST_ARGS="--gdb $TCP --kernel 127.0.0.1:$UDP --token-file $LOG.token" boot uefi
        wait $client 2> /dev/null || true
        rm -f "$LOG.esp"
        stopped uefi
        serial uefi '^\[gdb\] Secure Boot: (off|the firmware has none)$' "the kernel started by TheTaaJBoot did not ask the firmware about Secure Boot (its taaj,uefi)"
        grep -aq 'no UEFI firmware to ask' "$LOG.uefi.text" && fail "uefi: the kernel took a UEFI boot for QEMU's -kernel"
        serial uefi '^\[gdb\] waiting for gdb over the network' "the kernel did not wait for gdb (UEFI)"
        grep -aq 'gdb-client: detached' "$LOG.uefi.client" || fail "uefi: the scripted gdb failed: $(grep -a 'FAIL' "$LOG.uefi.client" | head -1) (all: $LOG.uefi.client)"
        serial uefi '^\[gdb\] going on$' "the kernel did not go on after gdb (UEFI)"
        serial uefi "command line +.*,token=\(hidden\)" "the kernel's command line line did not hide the token (UEFI)"
        grep -aq "$TOKEN" "$LOG.uefi.text" && fail "uefi: the token is in the serial log"
        grep -aq "$TOKEN" "$LOG.uefi.host.text" && fail "uefi: the token reached the host in the log's datagrams"
        UEFI_SAID="; through AAVMF and TheTaaJBoot the same, the loader's taaj,uefi making the kernel ask the firmware (Secure Boot off)"
    fi
    rm -f "$LOG.token"
    LINE=$PLAIN_LINE
    GDB_DONE=", and gdb over the e1000, its session the token's challenge and tagged datagrams, the token in no log: the stub's registers, memory, a breakpoint, a register written, a step, detached, the boot finished${GDB_SAID}${UEFI_SAID}"
else
    GDB_DONE=", gdb not tried (no GDB_IMAGE)"
fi

echo "aarch64-netdebug-test: the e1000 kept by the kernel on AArch64's PCI bus, the boot's first lines ($early) and $total kernel lines after received by the host as UDP; not taken on a bridge without dma-coherent, a virtio-mmio card instead; a virtio card kept as well ($early_virtio); a virtio-mmio card kept, version 1 and 2${GDB_DONE}"
