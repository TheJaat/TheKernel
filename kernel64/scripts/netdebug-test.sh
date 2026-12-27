#!/bin/sh
# netdebug-test.sh - the kernel's log over the network (TheTaaJ K225,
# netdebug-1): with `netdebug=10.0.2.15,10.0.2.2:PORT` on the command line
# the kernel keeps the Intel card for itself and sends its log to the host
# as UDP - the boot's lines, and a stopping kernel's last words.
#
#   usage: netdebug-test.sh ISO_DIR BUILD_DIR [cards]
#
# Five boots under UEFI (the command line is the loader's menu.cfg), each
# with QEMU's user network on an e1000: 10.0.2.2 is the host, whose UDP
# port PORT is tools/netdebug.py here.
#   1. the usual kernel, and a virtio card besides: the e1000 is kept by
#      the kernel and not handed to init, init gets the virtio card, and
#      the host receives the boot's lines, the same as the serial port's -
#      those said before the card was up too, from the kernel's first,
#      marked "[late] " and before the rest (k225-netdebug-1,
#      netdebug-early.py)
#   2. the fault-ud kernel (an invalid opcode in the kernel): the host
#      receives the CPU exception's last words
#   3. the gdb-stub kernel (netdebug-2): it waits for gdb on the card's UDP
#      port 6667 (forwarded by QEMU); gdb, through tools/netdebug.py --gdb,
#      reads registers, the stack and memory, stops at a breakpoint in
#      devices::offer, and detaches - and the boot goes on to the end
#   4. the same kernel under Secure Boot (k225-rest-2): OVMF's snakeoil
#      firmware, whose keys are enrolled and Secure Boot on, and the
#      loader signed with its key (sbsign) - the kernel asks the firmware,
#      says it will not wait for gdb, and boots to the end
#   5. the same kernel with no token=HEX (nor insecure) on netdebug=
#      (k225-rest-2's third review): it says it will not wait for gdb
#      over the network, and boots on.
#      (Boot 3's kernel is given a token, netdebug.py the same in a file:
#      the session is the challenge and the tagged datagrams, and the
#      token is in no log - the serial port's, nor the host's.)
# With "cards" (netdebug-cards64-test, k225-netdebug-1), instead: one
# short boot for each other card the kernel can keep - the 82574L
# (QEMU's e1000e), an RTL8139, a modern virtio card and a legacy one -
# each the machine's only card, each until the host has the card's line
# and the boot's first lines before it. And (k225-rest-1) the 82574L
# again with a kernel built with netdebug-i219-rings: set up with the
# I219's rings (e1000::pch::rings), the part of an I219's start QEMU,
# which has no I219, can run. And (k225-rest-2) the e1000 with a kernel
# built with netdebug-fail-start: its start fails, and init gets it.
# The Makefile gives KERNEL_SIGN and KERNEL_KEY: the second kernel is
# signed, as the loader wants under Secure Boot.
set -eu
SOURCE=$1
BUILD=$2
MODE=${3:-}
HERE=$(cd "$(dirname "$0")" && pwd)
KERNEL_DIR=$(cd "$HERE/.." && pwd)
TOOLS=$(cd "$HERE/../../../tools" && pwd)
MKISO=${MKISO:-$TOOLS/mkiso/target/release/mkiso}
KERNEL_SIGN=${KERNEL_SIGN:?the Makefile gives KERNEL_SIGN}
KERNEL_KEY=${KERNEL_KEY:?the Makefile gives KERNEL_KEY}
OUT=$BUILD/netdebug64${MODE:+-$MODE}
CODE=/usr/share/OVMF/OVMF_CODE_4M.fd
VARS=/usr/share/OVMF/OVMF_VARS_4M.fd
# Secure Boot on, Debian's snakeoil keys enrolled (boot 4).
SECURE_CODE=/usr/share/OVMF/OVMF_CODE_4M.snakeoil.fd
SECURE_VARS=/usr/share/OVMF/OVMF_VARS_4M.snakeoil.fd
SNAKEOIL=/usr/share/ovmf/PkKek-1-snakeoil
LIMIT=1500

fail() { echo "FAIL: $1 (logs: $OUT/*.log)"; exit 1; }
for need in "$CODE" "$VARS"; do
    [ -f "$need" ] || fail "no $need (the firmware)"
done
rm -rf "$OUT"
mkdir -p "$OUT"
# A free UDP port on this machine, for the host's end.
PORT=$(python3 -I -c 'import socket; s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
LINE="netdebug=10.0.2.15,10.0.2.2:$PORT"

# iso NAME [FEATURE]: a CD like iso64's whose loader gives the kernel
# LINE; with FEATURE, its kernel built with it (and signed).
iso() {
    rm -rf "$OUT/iso"
    mkdir -p "$OUT/iso"
    cp -r "$SOURCE"/. "$OUT/iso/"
    if [ $# -gt 1 ]; then
        target="$KERNEL_DIR/target/$2"
        (cd "$KERNEL_DIR" && cargo build --release --quiet --features "$2" --target-dir "$target")
        python3 "$HERE/fill-symbols.py" "$target/x86_64-unknown-none/release/kernel64" > /dev/null
        strip --strip-debug -o "$OUT/kernel.elf" "$target/x86_64-unknown-none/release/kernel64"
        KERNEL_ELF="$target/x86_64-unknown-none/release/kernel64"
        "$KERNEL_SIGN" sign "$KERNEL_KEY" "$OUT/kernel.elf"
        mcopy -o -i "$OUT/iso/efiboot.img" "$OUT/kernel.elf" ::/kernel/kernel.elf
        mcopy -o -i "$OUT/iso/efiboot.img" "$OUT/kernel.elf.sig" ::/kernel/kernel.elf.sig
    fi
    printf '# netdebug-test.sh\ntimeout 0\nentry TheTaaJ | \\kernel\\kernel.elf | %s\n' "$LINE" > "$OUT/menu.cfg"
    mcopy -o -i "$OUT/iso/efiboot.img" "$OUT/menu.cfg" ::/kernel/menu.cfg
    # SIGN_LOADER: the loader signed for the snakeoil firmware (boot 4).
    if [ -n "${SIGN_LOADER:-}" ]; then
        mcopy -o -i "$OUT/iso/efiboot.img" ::/EFI/BOOT/BOOTX64.EFI "$OUT/loader.efi"
        # The key's pass phrase is Debian's published "snakeoil" (the
        # ovmf package's README.Debian): a test key, nobody's secret.
        openssl pkey -in "$SNAKEOIL.key" -passin pass:snakeoil -out "$OUT/snakeoil.key" 2> "$OUT/sbsign.err" \
            || fail "the snakeoil key could not be read: $(cat "$OUT/sbsign.err")"
        sbsign --key "$OUT/snakeoil.key" --cert "$SNAKEOIL.pem" --output "$OUT/loader.signed" "$OUT/loader.efi" 2> "$OUT/sbsign.err" \
            || fail "the loader could not be signed: $(cat "$OUT/sbsign.err")"
        mcopy -o -i "$OUT/iso/efiboot.img" "$OUT/loader.signed" ::/EFI/BOOT/BOOTX64.EFI
        rm -f "$OUT/loader.efi" "$OUT/loader.signed" "$OUT/snakeoil.key"
    fi
    "$MKISO" -b stage1.bin -e efiboot.img -o "$OUT/$1.iso" "$OUT/iso" > /dev/null
    rm -rf "$OUT/iso" "$OUT/kernel.elf" "$OUT/kernel.elf.sig"
}

# run NAME UNTIL [QEMU options]: one boot, the host listening, until the
# serial log has UNTIL; then the host's end gets two seconds more - or,
# with HOST_UNTIL, up to 30 until what it received has that. The card
# kept is DEBUG_CARD (QEMU's device; an e1000 if not given); the CD is
# NAME's, or ISO's if given.
run() {
    name=$1
    until=$2
    shift 2
    log=$OUT/$name.log
    monitor=$OUT/$name.monitor
    rm -f "$log" "$monitor" "$OUT/ready"
    # HOST_ARGS: more for the host's end (gdb's port, for boot 3).
    python3 -I "$TOOLS/netdebug.py" --port "$PORT" --log "$OUT/$name.host" --ready "$OUT/ready" --seconds 600 ${HOST_ARGS:-} > /dev/null 2> "$OUT/$name.host.err" &
    host=$!
    waited=0
    until [ -e "$OUT/ready" ] || [ $waited -gt 50 ]; do sleep 0.1; waited=$((waited + 1)); done
    [ -e "$OUT/ready" ] || fail "$name: the host's end did not start"
    # FIRMWARE=secure: Secure Boot on (boot 4).
    if [ "${FIRMWARE:-}" = secure ]; then code=$SECURE_CODE; vars=$SECURE_VARS; else code=$CODE; vars=$VARS; fi
    cp "$vars" "$OUT/vars.fd"
    "$HERE/boot-slots.sh" 1 qemu-system-x86_64 -accel "${TAAJ_ACCEL:-tcg}" -machine q35 \
        -drive if=pflash,format=raw,unit=0,readonly=on,file=$code \
        -drive if=pflash,format=raw,unit=1,file=$OUT/vars.fd \
        -cdrom "$OUT/${ISO:-$name}.iso" -boot d -m 512M -smp 2 -display none -no-reboot \
        -netdev "user,id=debug${DEBUG_NET:+,$DEBUG_NET}" -device "${DEBUG_CARD:-e1000},netdev=debug" "$@" \
        -serial "file:$log" -monitor "unix:$monitor,server,nowait" > "$OUT/$name.qemu" 2>&1 &
    qemu=$!
    waited=0
    gdb_done=
    while [ $waited -lt $LIMIT ] && kill -0 $qemu 2> /dev/null; do
        grep -aqE "$until" "$log" 2> /dev/null && break
        # GDB_COMMANDS: once the kernel waits for gdb, gdb is run (boot 3).
        if [ -n "${GDB_COMMANDS:-}" ] && [ -z "$gdb_done" ] && grep -aq '^\[gdb\] waiting for gdb over the network' "$log" 2> /dev/null; then
            gdb_done=yes
            eval "timeout 120 gdb -batch -nx -ex 'set pagination off' -ex 'set confirm off' -ex 'set remotetimeout 30' $GDB_COMMANDS \"\$KERNEL_ELF\"" > "$OUT/$name.gdb" 2>&1 || true
        fi
        sleep 0.1
        [ ! -e "$log" ] || waited=$((waited + 1))
    done
    sleep 2
    if [ -n "${HOST_UNTIL:-}" ]; then
        waited=0
        until tr -d '\r' < "$OUT/$name.host" 2> /dev/null | grep -aqE "$HOST_UNTIL" || [ $waited -ge 300 ]; do sleep 0.1; waited=$((waited + 1)); done
    fi
    echo quit | nc -U -N "$monitor" > /dev/null 2>&1 || kill $qemu 2> /dev/null || true
    wait $qemu 2> /dev/null || true
    kill $host 2> /dev/null || true
    wait $host 2> /dev/null || true
    tr -d '\r' < "$log" > "$log.text" 2> /dev/null || : > "$log.text"
    tr -d '\r' < "$OUT/$name.host" > "$OUT/$name.host.text" 2> /dev/null || : > "$OUT/$name.host.text"
    rm -f "$monitor"
}
serial() { grep -aqE "$2" "$OUT/$1.log.text" || fail "$1: $3"; }
host() { grep -aqE "$2" "$OUT/$1.host.text" || fail "$1: $3 (the host received $(wc -c < "$OUT/$1.host.text") bytes)"; }

if [ "$MODE" = cards ]; then
    iso boot
    # card NAME QEMU_DEVICE MODEL: the machine's only card, kept by the
    # kernel; the host has its line, and the boot's start before it.
    card() {
        ISO=${CARD_ISO:-boot} DEBUG_CARD=$2 HOST_UNTIL='^\[netdebug\] .* kept by the kernel' \
            run "$1" '\[netdebug\] .* kept by the kernel|\[netdebug\] .* not used|KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED'
        grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$OUT/$1.log.text" && fail "$1: the kernel stopped"
        serial "$1" '\[netdebug\] [0-9a-f:.]+ '"$3"' kept by the kernel, [0-9a-f:]{17} at 10\.0\.2\.15: the log goes to 10\.0\.2\.2:'"$PORT"' too' "the kernel did not take the $3 ($(grep -a '\[netdebug\]' "$OUT/$1.log.text" | head -1))"
        host "$1" '^\[netdebug\] .* kept by the kernel' "the card's own line did not reach the host"
        early=$(python3 -I "$HERE/netdebug-early.py" "$OUT/$1.log.text" "$OUT/$1.host.text") || fail "$1: $early"
        echo "netdebug-test: $1 ($3): $early"
    }
    card e1000e e1000e 82574L
    card rtl8139 rtl8139 RTL8139
    card virtio virtio-net-pci 'virtio-net \(modern\)'
    card legacy virtio-net-pci,disable-modern=on 'virtio-net \(legacy\)'
    iso i219 netdebug-i219-rings
    CARD_ISO=i219 card i219-rings e1000e "82574L \\(the I219's rings\\)"
    rm -rf "$KERNEL_DIR/target/netdebug-i219-rings"
    # A card whose start fails (k225-rest-2, a kernel built with
    # netdebug-fail-start): let go again, its pages freed - init gets it,
    # and its driver brings the network up on it.
    iso failed netdebug-fail-start
    ISO=failed run failed '^\[net\] this machine is|KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED'
    grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$OUT/failed.log.text" && fail "failed: the kernel stopped"
    serial failed '\[netdebug\] [0-9a-f:.]+ 82540EM: the start failed on purpose .* - not used, given back to init' "the kernel did not say the card was given back ($(grep -a '\[netdebug\]' "$OUT/failed.log.text" | head -1))"
    grep -aE '\[pci\] [0-9a-f:.]+: kept by the kernel' "$OUT/failed.log.text" && fail "failed: the card was still kept from init"
    serial failed '^\[e1000\] Intel 82540EM at ' "init's driver did not get the card given back"
    serial failed '^\[net\] this machine is [0-9.]+/[0-9]+ on card ' "the network service got no address on the card given back"
    # The same on the 82574L, a PCI Express function (k225-rest-2's
    # second review): drained (Transactions Pending), reset if it offers
    # a Function Level Reset, its BARs put back - and init still drives it.
    ISO=failed DEBUG_CARD=e1000e run failed-e1000e '^\[net\] this machine is|KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED'
    grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$OUT/failed-e1000e.log.text" && fail "failed-e1000e: the kernel stopped"
    serial failed-e1000e '\[netdebug\] [0-9a-f:.]+ 82574L: the start failed on purpose .* - not used, given back to init' "the kernel did not give the 82574L back ($(grep -a '\[netdebug\]' "$OUT/failed-e1000e.log.text" | head -1))"
    grep -aq 'still had transactions pending' "$OUT/failed-e1000e.log.text" && fail "failed-e1000e: the 82574L did not drain"
    serial failed-e1000e '^\[e1000\] Intel 82574L at ' "init's driver did not get the 82574L given back"
    serial failed-e1000e '^\[net\] this machine is [0-9.]+/[0-9]+ on card ' "the network service got no address on the 82574L given back"
    if grep -aq 'reset (FLR) as it was given back' "$OUT/failed-e1000e.log.text"; then FLR="reset by FLR"; else FLR="drained (no FLR offered)"; fi
    rm -rf "$KERNEL_DIR/target/netdebug-fail-start"
    rm -f "$OUT"/*.iso "$OUT/vars.fd"
    echo "the log over the network on each other card: the 82574L, the RTL8139, a modern and a legacy virtio card each kept by the kernel, and the 82574L on the I219's rings; the boot's first lines and the card's own received by the host; a card whose start failed given back to init, which drove it - the e1000, and the 82574L $FLR"
    exit 0
fi

# 1. The usual kernel.
iso boot
run boot '\[kernel\] idle|KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' -netdev user,id=n0 -device virtio-net-pci,netdev=n0
serial boot "command line .*$LINE" "the loader did not give the kernel the option"
serial boot '\[netdebug\] [0-9a-f:.]+ 82540EM kept by the kernel, [0-9a-f:]{17} at 10\.0\.2\.15: the log goes to 10\.0\.2\.2:'"$PORT"' too' "the kernel did not take the card"
serial boot '\[pci\] [0-9a-f:.]+: kept by the kernel' "the card was not kept from init"
grep -aE '^\[pci\] .* 8086:100e ' "$OUT/boot.log.text" > /dev/null || fail "boot: no e1000 on the bus"
# The network service goes on, on the other card.
serial boot '^\[nic\] virtio network card at ' "init's network driver did not get the virtio card"
serial boot '^\[net\] this machine is [0-9.]+/[0-9]+ on card ' "the network service got no address on the virtio card"
grep -aE '^\[nic\] .*(82540EM|e1000)' "$OUT/boot.log.text" && fail "boot: a user-space driver was given the kernel's card"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$OUT/boot.log.text" && fail "boot: the kernel stopped"
serial boot '\[kernel\] idle' "the boot did not finish"
# The host has the boot's lines: from the card's own line (the first one
# kept, sent once the host answered ARP) to the end, each as the serial
# port has it.
host boot '^\[netdebug\] .* kept by the kernel' "the card's own line did not reach the host"
host boot '^\[kernel\] idle' "the boot's last line did not reach the host"
# Every kernel line after the card's, in the serial log, is also the
# host's (both are every piece of the log; programs' lines may be cut
# differently across pieces, so only the kernel's "[...]" lines are
# compared). Not the console self-test's polled line: console::write_polled
# times the serial port alone, straight to it, and so lands in the middle
# of whatever line COM1's interrupt was sending - one serial line made of
# two, which no host could have (netdebug-2's bug 1).
after=$(awk '/\[netdebug\] .* kept by the kernel/ { on = 1 } on && /^\[[a-z]+\] / && !/^\[(pci|netdebug)\]/ && !/written polled as a panic writes/ { print }' "$OUT/boot.log.text" | sort -u)
missing=$(printf '%s\n' "$after" | grep -avxFf "$OUT/boot.host.text" || true)
total=$(printf '%s\n' "$after" | grep -ac . || true)
# Only as many may be missing as the kernel said it did not send
# (netcons::tell_losses: pieces given up while another CPU was sending -
# a vCPU off its CPU on a loaded host - and bytes with no room): a piece
# lost and said is the design (the log never waits long); one lost and
# not said is a fault (m4-all-1's first test64).
if [ -n "$missing" ]; then
    lost=$(grep -aoE '^\[netdebug\] not sent: [0-9]+ pieces in all while another CPU was sending, [0-9]+ bytes in all' "$OUT/boot.log.text" | tail -1)
    pieces=$(printf '%s\n' "$lost" | sed -n 's/.*not sent: \([0-9]*\) pieces.*/\1/p')
    bytes=$(printf '%s\n' "$lost" | sed -n 's/.* \([0-9]*\) bytes in all/\1/p')
    count=$(printf '%s\n' "$missing" | grep -ac .)
    [ "${pieces:-0}" -gt 0 ] || [ "${bytes:-0}" -gt 0 ] && [ "$count" -le $(( ${pieces:-0} + ${bytes:-0} )) ] \
        || fail "boot: $count of $total kernel lines did not reach the host, and the kernel said it lost ${pieces:-no} pieces and ${bytes:-no} bytes; the first: $(printf '%s\n' "$missing" | head -1)"
    echo "netdebug-test: $count of $total kernel lines not the host's - the kernel said so ($lost)"
fi
[ "$total" -ge 20 ] || fail "boot: only $total kernel lines to compare"
# And those before it (k225-netdebug-1): kept from the kernel's first
# line, sent first once the host answered, each marked late.
early=$(python3 -I "$HERE/netdebug-early.py" "$OUT/boot.log.text" "$OUT/boot.host.text") || fail "boot: $early"
echo "netdebug-test: the boot's start: $early"

# 2. A kernel that stops: its last words to the host.
iso ud fault-ud
run ud '\*\*\* CPU EXCEPTION 6: '
serial ud '\*\*\* CPU EXCEPTION 6: ' "the kernel did not stop on the invalid opcode"
host ud '\*\*\* CPU EXCEPTION 6: ' "the CPU exception's last words did not reach the host"

# 3. gdb over the network.
command -v gdb > /dev/null || fail "gdb is not installed (sudo apt install gdb)"
# With a token (k225-rest-2's second and third reviews): the session is
# begun by the host's proof that it has it, and every datagram tagged.
# The host's end reads it from a file of this user's alone; gdb reaches
# the host's end through its Unix socket (0600).
TOKEN=$(python3 -I -c 'import secrets; print(secrets.token_hex(16))')
(umask 077 && printf '%s\n' "$TOKEN" > "$OUT/token")
PLAIN_LINE=$LINE
LINE="$PLAIN_LINE,token=$TOKEN"
iso gdb gdb-stub
LINE=$PLAIN_LINE
OFFER=$(nm -C "$KERNEL_ELF" | sed -n 's/^\([0-9a-f]*\) . kernel64::devices::offer$/0x\1/p' | head -1)
[ -n "$OFFER" ] || fail "no kernel64::devices::offer in the gdb kernel's symbols"
# The breakpoint by its linkage name (stack-night-2): a closure in offer
# (k221-rest-2's framebuffer check) makes `kernel64::devices::offer` a
# scope in the debug info too, and gdb then reads the quoted name as a
# type ("Attempt to use a type name as an expression"). The mangled name
# is the function's alone, and gdb still moves it by qOffsets.
OFFER_SYMBOL=$(nm "$KERNEL_ELF" | awk '$3 ~ /8kernel647devices5offer$/ { print $3; exit }')
[ -n "$OFFER_SYMBOL" ] || fail "no linkage name for kernel64::devices::offer in the gdb kernel's symbols"
UDP=$(python3 -I -c 'import socket; s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
DEBUG_NET="hostfwd=udp:127.0.0.1:$UDP-:6667" HOST_ARGS="--gdb-socket $OUT/gdb.sock --kernel 127.0.0.1:$UDP --token-file $OUT/token" \
GDB_COMMANDS="-ex 'target remote | nc -U $OUT/gdb.sock' -ex 'info registers rip rsp' -ex 'bt 4' -ex 'x/2xg \$rsp' -ex 'set language c' -ex \"break *'$OFFER_SYMBOL'\" -ex 'continue' -ex 'info registers rip' -ex 'bt 3' -ex 'detach'" \
    run gdb '\[kernel\] idle|KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED'
gdbout() { grep -aEq "$1" "$OUT/gdb.gdb" || fail "gdb: $2 (gdb said: $(tail -3 "$OUT/gdb.gdb" | tr '\n' ' '))"; }
serial gdb '^\[gdb\] Secure Boot: (off|the firmware has none)$' "the kernel did not ask the firmware about Secure Boot (k225-rest-2)"
serial gdb '^\[gdb\] waiting for gdb over the network' "the kernel did not wait for gdb over the network"
# K135: the kernel runs at a random 2 MiB step up, and says how far
# before it waits for gdb; no line, not moved. The breakpoint above is
# by name, so gdb moves it by the stub's qOffsets; here the kernel's own
# word gives where devices::offer must be, and rip at the stop must be
# exactly that - the two agreeing is the check. (python: the shell's
# arithmetic is signed 64-bit, these addresses are not.)
SLIDE_MIB=$(sed -n 's/^ *running \([0-9]*\) MiB up from its linked addresses (K135)$/\1/p' "$OUT/gdb.log.text" | head -1)
OFFER=$(python3 -I -c 'import sys; print(hex(int(sys.argv[1], 16) + int(sys.argv[2] or 0) * 2**20))' "$OFFER" "$SLIDE_MIB")
# In the window's gigabyte plus a slide of under 1 GiB.
gdbout '^rip +0xffffffff[89ab][0-9a-f]{7} ' "gdb did not read the stopped kernel's rip"
gdbout '^rsp +0xffff[0-9a-f]+ ' "gdb did not read its rsp"
gdbout '^#[0-9]+ +0x[0-9a-f]+ in kernel64::kernel_main' "gdb's backtrace did not reach kernel_main"
gdbout '^0xffff[0-9a-f]+( <[^>]*>)?:	0x[0-9a-f]{16}	0x[0-9a-f]{16}$' "gdb did not read the stack's memory"
gdbout "^Breakpoint 1, ($OFFER in )?kernel64::devices::offer" "the kernel did not stop at the breakpoint in devices::offer"
gdbout "^rip +$OFFER " "at the breakpoint, rip was not devices::offer ($OFFER)"
gdbout 'Detaching from program|detached' "gdb did not detach"
serial gdb '^\[gdb\] going on$' "the kernel did not go on after gdb"
serial gdb '^\[kernel\] idle' "the boot did not finish after gdb detached"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$OUT/gdb.log.text" && fail "gdb: the kernel stopped"
# And the log while gdb had it: the lines kept meanwhile reached the host.
host gdb '^\[gdb\] going on' "the log after gdb did not reach the host"
# The token (k225-rest-2's third review): shown hidden, and in no log.
serial gdb "command line .*,token=\(hidden\)" "the kernel's command line line did not hide the token"
grep -aq "$TOKEN" "$OUT/gdb.log.text" && fail "gdb: the token is in the serial log"
grep -aq "$TOKEN" "$OUT/gdb.host.text" && fail "gdb: the token reached the host in the log's datagrams"
grep -aq ', 1 session(s), 0 datagram(s) refused' "$OUT/gdb.host.err" || fail "gdb: the host's end did not have one session with no datagram refused ($(tail -1 "$OUT/gdb.host.err"))"
rm -f "$OUT/token"

# 4. The gdb-stub kernel under Secure Boot (k225-rest-2): it does not wait.
for need in "$SECURE_CODE" "$SECURE_VARS" "$SNAKEOIL.key" "$SNAKEOIL.pem"; do
    [ -f "$need" ] || fail "no $need (Secure Boot's test firmware and key: sudo apt install ovmf)"
done
command -v sbsign > /dev/null || fail "sbsign is not installed (sudo apt install sbsigntool)"
SIGN_LOADER=yes iso secure gdb-stub
FIRMWARE=secure run secure '\[kernel\] idle|KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED|\[gdb\] waiting for gdb'
serial secure '^\[gdb\] Secure Boot is on, or the firmware would not say \(Value\(1, 1\), a UEFI boot\): a kernel built with the gdb stub does not wait for gdb here' "the kernel did not refuse to wait for gdb under Secure Boot"
grep -aq '^\[gdb\] waiting for gdb' "$OUT/secure.log.text" && fail "secure: the kernel waited for gdb under Secure Boot"
serial secure '^\[kernel\] idle' "the boot did not finish under Secure Boot"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$OUT/secure.log.text" && fail "secure: the kernel stopped"

# 5. The gdb-stub kernel with no token (k225-rest-2's third review): a
# network may be anyone's, a virtual machine's too - it does not wait for
# gdb on it unless netdebug= says insecure.
iso notoken gdb-stub
run notoken '\[kernel\] idle|KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED|\[gdb\] waiting for gdb'
serial notoken '^\[gdb\] netdebug= has no token=HEX \(nor insecure\): gdb is not waited for over the network' "the kernel waited for gdb without a token"
grep -aq '^\[gdb\] waiting for gdb' "$OUT/notoken.log.text" && fail "notoken: the kernel waited for gdb without a token"
serial notoken '^\[kernel\] idle' "the boot did not finish (no token)"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$OUT/notoken.log.text" && fail "notoken: the kernel stopped"

rm -f "$OUT"/*.iso "$OUT/vars.fd"
echo "the log over the network: the card kept by the kernel, the boot's first lines ($early), $total kernel lines of the boot and a CPU exception's last words received by the host as the serial port has them; gdb over the same card: registers, the stack, memory, a breakpoint, detached, the boot finished (its session the token's challenge and tagged datagrams, the token hidden in every log); under Secure Boot the gdb-stub kernel did not wait; nor with no token"
