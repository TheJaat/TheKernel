#!/bin/sh
# riscv64-net-test.sh IMAGE DISK LOG SITE BIG (K169, k169-1): RISC-V on
# the network, with the card most device-tree machines have in QEMU - a
# virtio-net-device in memory, its interrupt through the PLIC. What
# aarch64-net-test and aarch64-http-test ask of AArch64 (net-test.sh,
# http-test.sh), asked of RISC-V with the same programs at both ends:
#
#   wire    the card wired to wire.py on this host: `niccheck`, then
#           `niccheck restart` (the driver made to hang, init starting
#           another); both ends must agree on every frame
#   alone   the same card wired to nobody: niccheck says so (code 77)
#   http    the card on QEMU's own network (DHCP), port 80 passed to
#           this host, http-host.py fetching from httpd: 22 connections,
#           19 checks, 1 MiB compared byte for byte
#
# DISK is a copy of riscv64-disk with the site in www and BIG as
# www/big.bin (the Makefile's riscv64-net-test). Each boot writes a copy
# of it. SITE is the site's directory on this host.
set -u

IMAGE=$1
DISK=$2
LOG=$3
SITE=$4
BIG=$5
HERE=$(dirname "$0")
failed=0

fail() {
    echo "riscv64-net-test: $1 (log: $log)"
    failed=$((failed + 1))
}

# keys WORDS: a command line as the names of the keys that type it
# (http-test.sh's).
keys() {
    echo "$1" | sed -e 's/ /_/g' -e 's/./& /g' -e 's/_/spc/g' -e 's/\./dot/g' -e 's/\//slash/g'
}

# boot LOG NETDEV KEYS: two harts, the disk and one card on NETDEV; KEYS
# typed at the serial port once its driver is ready (serial-type.py,
# which also waits for each line to run). Returns when the keys are all
# typed, or the boot gave up.
boot() {
    log=$1
    rm -f "$log" "$log.text"
    : > "$log"
    copy=$log.img
    cp "$DISK" "$copy"
    fifo=$log.keys
    rm -f "$fifo"
    mkfifo "$fifo"
    # The pipe held open both ways here: QEMU would see the end of its
    # input when serial-type.py, the first writer, closes it.
    exec 9<> "$fifo"
    qemu-system-riscv64 -M virt -m 512M -display none -no-reboot -smp 2 -serial stdio -monitor none \
        -kernel "$IMAGE" -drive file="$copy",if=none,format=raw,id=d0,cache=unsafe -device virtio-blk-device,drive=d0 \
        -netdev "$2" -device virtio-net-device,netdev=n0 < "$fifo" >> "$log" 2> "$log.qemu" &
    qemu=$!
    waited=0
    until grep -aq '\[serial\] serial port ready' "$log" || [ $waited -ge 3000 ]; do
        kill -0 $qemu 2>/dev/null || break
        sleep 0.1
        waited=$((waited + 1))
    done
    if grep -aq '\[serial\] serial port ready' "$log"; then
        # shellcheck disable=SC2086
        "$HERE/serial-type.py" "$log" "$fifo" $3 || echo "riscv64-net-test: serial-type.py gave up (log: $log)"
    else
        echo "riscv64-net-test: the serial driver never said it was ready - nothing typed (log: $log)"
    fi
    kill $qemu 2>/dev/null
    wait $qemu 2>/dev/null
    exec 9<&-
    rm -f "$fifo" "$copy"
    grep -v "terminating on signal" "$log.qemu" >&2
    tr -d '\r' < "$log" > "$log.text"
}

said() {
    grep -aEq "$1" "$log.text" || fail "$2"
}

# What must never be said: the kernel's faults, a service gone quiet
# (riscv64-disk-test.sh's list).
bad_lines() {
    for bad in "panicked" " in the kernel at " "unexpected interrupt" "has not answered for"; do
        if grep -qF "$bad" "$log.text"; then
            fail "$1: \"$bad\""
            return 1
        fi
    done
}

# start_peer PROGRAM ARGS...: a program on this host that writes the
# port(s) it took to $ports; waits for that line.
start_peer() {
    rm -f "$ports"
    "$@" &
    peer=$!
    ticks=0
    until [ -s "$ports" ] || [ $ticks -ge 50 ]; do
        sleep 0.1
        ticks=$((ticks + 1))
    done
    [ -s "$ports" ] || { kill $peer 2>/dev/null; return 1; }
}

wire_boots() {
    before=$failed
    ports=$LOG.wire.ports
    log=$LOG.wire
    rm -f "$LOG.wire.host"
    start_peer "$HERE/wire.py" "$ports" "$LOG.wire.host" || { fail "the other end of the wire did not start"; return; }
    read -r ours theirs < "$ports"
    net="socket,id=n0,udp=127.0.0.1:$ours,localaddr=127.0.0.1:$theirs"
    # net-test.sh's keys: niccheck once the network service has given up
    # asking for an address (its DHCP frames would be counted with
    # niccheck's), then niccheck restart.
    boot "$LOG.wire" "$net" "see:this,machine,is n i c c h e c k ret ~ n i c c h e c k spc r e s t a r t ret ~~"
    kill -TERM $peer 2>/dev/null
    wait $peer
    cat "$LOG.wire.host" 2>/dev/null
    log=$LOG.wire
    said '\[nic\] .* at .*: address ..:..:..:..:..:.., link up' "wire: the card's driver did not start"
    if grep -aq '\[niccheck\] FAILED' "$log.text"; then
        grep -a '\[niccheck\] FAILED' "$log.text"
        fail "wire: niccheck found a fault"
    fi
    said '\[niccheck\] [0-9]* checks, all passed: card' "wire: niccheck did not finish"
    grep -q '^wire: ok' "$LOG.wire.host" 2>/dev/null || fail "wire: the other end of the wire saw something wrong"
    card=$(grep -ao 'all passed: card ..:..:..:..:..:..' "$log.text" | head -n 1 | sed 's/.*card //')
    [ -n "$card" ] && grep -q "frames from $card:" "$LOG.wire.host" || fail "wire: the card says it is '$card', and its frames say otherwise"
    sent=$(grep -ao '[0-9]* frames out' "$log.text" | head -n 1 | sed 's/ .*//')
    [ -n "$sent" ] && grep -q "^wire: ok: $((sent + 2)) frames from" "$LOG.wire.host" \
        || fail "wire: niccheck counted '$sent' frames out (and 2 more later), the wire another number"
    said '\[nic\] asked to stall' "wire: the driver was not asked to hang"
    said '\[init\] nic has not answered for 2 s - stopping it' "wire: init did not notice a driver that hangs"
    said '\[init\] nic ended with code -1001 - restarting it' "wire: init did not start the driver again"
    [ "$(grep -ac '\[nic\] .* at .*: address ' "$log.text")" -eq 2 ] || fail "wire: there should have been two drivers, one after the other"
    said '\[niccheck\] restart: [0-9]* checks, all passed' "wire: the card did not work again after its driver was restarted"
    # The restart is init's doing, after a hang it was asked for: the one
    # "has not answered" line this boot may have.
    for bad in "panicked" " in the kernel at " "unexpected interrupt"; do
        grep -qF "$bad" "$log.text" && fail "wire: \"$bad\""
    done
    [ $failed -eq $before ] && echo "riscv64-net-test: wire passed ($sent frames out, all seen by the host)"

    log=$LOG.alone
    before=$failed
    boot "$LOG.alone" "$net" "see:this,machine,is n i c c h e c k ret ~"
    said '\[niccheck\] nobody answers on this network' "alone: with nobody on the wire, niccheck did not say so"
    said 'niccheck.* exited with code 77' "alone: with nobody on the wire, niccheck did not end with code 77"
    bad_lines alone
    [ $failed -eq $before ] && echo "riscv64-net-test: alone passed"
}

http_boot() {
    before=$failed
    ports=$LOG.http.ports
    log=$LOG.http
    rm -f "$LOG.http.host"
    # http-host.py reads the machine's log to know when httpd is serving.
    : > "$LOG.http"
    start_peer "$HERE/http-host.py" "$ports" "$LOG.http.host" "$LOG.http" "$SITE" "$BIG" \
        || { fail "http: the other side (http-host.py) did not start"; return; }
    read -r port < "$ports"
    keys="$(keys 'httpd 0') ret ~ $(keys 'httpd 80 nosuch') ret ~ $(keys 'httpd 80 welcome') ret ~ \
$(keys 'cd bin') ret ~ $(keys 'httpd 80 /www 22') ret ~~ $(keys 'netinfo') ret ~"
    boot "$LOG.http" "user,id=n0,hostfwd=tcp:127.0.0.1:$port-:80" "$keys"
    kill -TERM $peer 2>/dev/null
    wait $peer
    cat "$LOG.http.host" 2>/dev/null
    log=$LOG.http
    grep -q '^host: ok: 19 checks' "$LOG.http.host" 2>/dev/null || fail "http: the host did not see what it should have"
    index=$(wc -c < "$SITE/index.html" | tr -d ' ')
    said '\[net\] this machine is 10\.0\.2\.15/24 on card ' "http: the network service has not the address QEMU's DHCP gives"
    said "\[net\] the address is DHCP's, from 10\.0\.2\.2" "http: the address was not DHCP's"
    said '^usage: httpd \[PORT \[DIRECTORY \[COUNT\]\]\]' "http: httpd took port 0"
    said '^httpd: /nosuch: no such file' "http: httpd served a directory that is not there"
    said '^httpd: /welcome: not a directory' "http: httpd served a file as a directory"
    said '^httpd: serving /www on port 80' "http: httpd did not start"
    said "^httpd: 10\.0\.2\.2 \"GET /\" 200 $index bytes" "http: the log does not show / given whole"
    said '^httpd: 10\.0\.2\.2 "HEAD /" 200 0 bytes' "http: HEAD was given a body"
    said '^httpd: 10\.0\.2\.2 "GET /big\.bin" 200 1048576 bytes' "http: the log does not show the 1 MiB given whole"
    said '^httpd: 10\.0\.2\.2 "GET /\.\./welcome" 403' "http: a way out of the site was not refused"
    said '^httpd: 10\.0\.2\.2 "POST /" 405' "http: POST was not refused"
    said '^httpd: 10\.0\.2\.2 "-" 400' "http: a broken request was not refused"
    said '^httpd: 10\.0\.2\.2 "-" 408' "http: half a request was not timed out"
    said '^httpd: 10\.0\.2\.2 "-" 431' "http: a long head was not refused"
    said '\[process\] [0-9]+ "httpd" exited with code 0' "http: httpd did not end after twenty-two connections"
    bad_lines http
    [ $failed -eq $before ] && echo "riscv64-net-test: http passed (DHCP, 22 connections, 1 MiB byte for byte)"
}

echo "riscv64-net-test: booting RISC-V with a virtio-net-device (logs: $LOG.*)"
wire_boots
http_boot
[ $failed -eq 0 ] || exit 1
echo "riscv64-net-test: all passed"
