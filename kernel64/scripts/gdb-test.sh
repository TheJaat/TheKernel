#!/bin/sh
# gdb-test.sh - the gdb stub (TheTaaJ K198): gdb, on this machine,
# debugging the kernel through its second serial port, as it would a
# real PC's through a cable.
#
#   usage: gdb-test.sh STAGE1_BIN STAGE2_BIN BUILD_DIR
#
# The kernel is built with `gdb-stub`: it waits for gdb at boot. QEMU's
# COM2 is a TCP port here; gdb (batch) connects to it with the kernel's
# own symbols, reads the registers, walks the stack, reads memory, sets
# a breakpoint at selftest::run, continues to it, and detaches - and the
# boot must then go on to the end, as if nobody had looked.

set -eu
# TheTaaJ's own ISO writer (J24, tools/mkiso): MKISO from the Makefile.
MKISO=${MKISO:-$(cd "$(dirname "$0")/../../.." && pwd)/tools/mkiso/target/release/mkiso}
STAGE1=$1
STAGE2=$2
BUILD=$3
HERE=$(cd "$(dirname "$0")/.." && pwd)
LOG=$BUILD/gdb64.log

fail() {
    echo "FAIL: $1 (logs: $LOG, $LOG.gdb)"
    exit 1
}
text() { tr -d '\r' < "$1"; }
has() { text "$1" | grep -aEq "$2" || fail "$3"; }

command -v gdb > /dev/null || fail "gdb is not installed (sudo apt install gdb)"
target="$HERE/target/gdb-stub"
(cd "$HERE" && cargo build --release --quiet --features gdb-stub --target-dir "$target")
ELF="$target/x86_64-unknown-none/release/kernel64"
python3 "$HERE/scripts/fill-symbols.py" "$ELF" > /dev/null
iso_dir="$BUILD/gdb64"
rm -rf "$iso_dir"
mkdir -p "$iso_dir/kernel"
cp "$STAGE1" "$STAGE2" "$iso_dir/"
strip --strip-debug -o "$iso_dir/kernel/kernel.elf" "$ELF"
"$MKISO" -b stage1.bin -o "$BUILD/gdb64.iso" "$iso_dir"

RUN=$(nm -C "$ELF" | sed -n 's/^\([0-9a-f]*\) . kernel64::selftest::run$/0x\1/p' | head -1)
[ -n "$RUN" ] || fail "no kernel64::selftest::run in the kernel's symbols"
PORT=$(python3 -I -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')

echo "Booting x86_64 for gdb on COM2 (port $PORT; logs: $LOG, $LOG.gdb)..."
# The last run's log goes first: qemu-boot.sh empties it only once it
# has its boot slots, and until then the wait below found the old
# "[gdb] waiting" in it, and gdb ran with no QEMU there (K?-under-load).
rm -f "$LOG" "$LOG.gdb"
set +e
SMP=2 FINISHED_ONLY='\[kernel\] idle' QEMU_ARGS="-serial tcp:127.0.0.1:$PORT,server=on,wait=off" \
    "$HERE/scripts/qemu-boot.sh" "$BUILD/gdb64.iso" "$LOG" 90 > /dev/null 2> "$LOG.err" &
boot=$!
# Until the kernel waits for gdb - however long the boot takes to start:
# qemu-boot.sh first waits for boot slots, which in `make test64` can
# take more than the minute this once allowed. gdb then ran before QEMU
# listened, retried for its 15 s, and said "could not connect:
# Connection timed out" (entries 220, 228, 241, 242, 249; K?-under-load,
# journal entry 250).
until text "$LOG" 2>/dev/null | grep -aq '^\[gdb\] waiting for gdb on COM2' || ! kill -0 $boot 2> /dev/null; do
    sleep 0.1
done
# Where the kernel runs (K135): both loaders run it at a random 2 MiB
# step up from its linked addresses, and it says how far before it waits
# for gdb ("running N MiB up from its linked addresses"; no line, not
# moved). `break *ADDRESS` is absolute, so the breakpoint is the linked
# address plus that. gdb's own symbols are moved by the stub's qOffsets:
# its naming the stop selftest::run below is the proof the two agree.
# (python: the shell's arithmetic is signed 64-bit, these are not.)
SLIDE_MIB=$(text "$LOG" | sed -n 's/^ *running \([0-9]*\) MiB up from its linked addresses (K135)$/\1/p' | head -1)
RUN=$(python3 -I -c 'import sys; print(hex(int(sys.argv[1], 16) + int(sys.argv[2] or 0) * 2**20))' "$RUN" "$SLIDE_MIB")
# remotetimeout: gdb gives a stub 2 s to answer a packet, by default;
# the kernel polls COM2, and on a busy host answers later.
timeout 90 gdb -batch -nx -ex 'set pagination off' -ex 'set confirm off' -ex 'set remotetimeout 30' \
    -ex "target remote 127.0.0.1:$PORT" -ex 'info registers rip rsp' -ex 'bt 4' -ex 'x/2xg $rsp' \
    -ex "break *$RUN" -ex 'continue' -ex 'info registers rip' -ex 'bt 3' -ex 'detach' \
    "$ELF" > "$LOG.gdb" 2>&1
wait $boot
set -e

has "$LOG" '^\[gdb\] waiting for gdb on COM2, the second serial port' "the kernel did not wait for gdb"
# In the window's gigabyte plus a slide of under 1 GiB (K135).
has "$LOG.gdb" '^rip +0xffffffff[89ab][0-9a-f]{7} ' "gdb did not read the stopped kernel's rip"
has "$LOG.gdb" '^rsp +0xffff[0-9a-f]+ ' "gdb did not read its rsp"
has "$LOG.gdb" '^#[0-9]+ +0x[0-9a-f]+ in kernel64::kernel_main' "gdb's backtrace did not reach kernel_main"
has "$LOG.gdb" '^0xffff[0-9a-f]+( <[^>]*>)?:	0x[0-9a-f]{16}	0x[0-9a-f]{16}$' "gdb did not read the stack's memory"
has "$LOG.gdb" "^Breakpoint 1 at $RUN" "gdb did not set the breakpoint at selftest::run"
has "$LOG.gdb" "^Breakpoint 1, ($RUN in )?kernel64::selftest::run \\(\\)" "the kernel did not stop at the breakpoint"
has "$LOG.gdb" "^rip +$RUN " "at the breakpoint, rip was not selftest::run ($RUN)"
has "$LOG.gdb" 'Detaching from program|detached' "gdb did not detach"
has "$LOG" '^\[gdb\] going on$' "the kernel did not go on after gdb"
has "$LOG" '^\[kernel\] idle' "the boot did not finish after gdb detached"
text "$LOG" | grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' && fail "something failed"
echo "the gdb stub: registers, the stack, memory, a breakpoint caught, detached, the boot finished"
