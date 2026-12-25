#!/bin/sh
# kill-test.sh - each disk driver killed in the middle of its I/O (K82,
# Era 15's measure): the system recovers, and nothing that was
# acknowledged is lost.
#
#   usage: kill-test.sh IMAGE DISK LOG NETDISK BIG
#
# DISK is a test disk (make-test-disk: the programs, killcheck among
# them). Four PCs at once, each with its system disk on another kind
# of controller, and so another driver: virtio (blk), SATA (ahci), NVMe
# (nvme), a USB stick (usb, its class driver usbstorage). On each, three times:
#
#   disk crash N                    the driver will die in the middle of
#                                   its Nth write from now: half of it
#                                   written, no answer (block_service.rs)
#   with files killcheck write S 12 12 files of 8 KiB, each written and
#                                   committed; every write the file
#                                   service answered is said ("acked"),
#                                   one that failed is tried again
#
# three times: `disk crash at 0` - the next write to the superblock, a
# torn one; `disk crash 17` - the 17th write from now, whoever's;
# `disk crash at 8` - the other superblock slot (TaajFS writes slot A,
# block 0, and slot B, block 1, in turn, one per commit). At a place, not a
# count, for the two that matter: since logd writes the system log to
# the disk in the background (entry 163), the Nth write from now is
# anyone's, and a count alone no longer lands on the superblock every
# time (K?-kill-points, TheTaaJ entry 174). Then
# `killcheck check` reads every file back in the running system, and
# after the machine is off the disk image is checked on the host: the
# volume healthy (tfstool dump), and every acked file exactly as
# written (tfstool get) - on the medium, not only in fs's cache.
#
# A fifth PC, at the same time, for the network card: its driver (nic,
# virtio) will die in the middle of sending its 200th frame from now
# (`niccheck crash 200`), and `httpd` serves this host two downloads of
# BIG (1 MiB, www/big.bin on NETDISK) through QEMU's own network. The
# first is under way when the driver dies: its frames meanwhile are
# lost, and TCP must send them again once init has started another
# driver - the download whole, byte for byte. The second, after, on
# the new driver.
#
# K82's rest (k82-kill-2):
#
#   a fourth set on each disk, `disk crash N` at a random N (3 to 24,
#   from a seed said at the start; KILL_SEED=S runs the same N again),
#   so that the night runs reach kill points nobody chose;
#
#   a sixth PC where two drivers die in the same few seconds: the disk's
#   (virtio, `disk crash 17`) in the middle of killcheck's writes, and
#   the network card's (`niccheck crash 200`) in the middle of a
#   download httpd serves in the background meanwhile. The same checks
#   as each alone: every acked file whole in the system and on the
#   image, both downloads byte for byte.

set -u
IMAGE=$1
DISK=$2
LOG=$3
NETDISK=$4
BIG=$5
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}

fail() {
    # The seed in every failure (k82-kill-2): set d's crash point is
    # random, and KILL_SEED runs the same one again.
    echo "FAIL: $1 (logs: $LOG.*; seed ${SEED:-not chosen yet}, KILL_SEED=${SEED:-} to run set d the same)"
    exit 1
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

[ -f "$DISK" ] || fail "no test disk at $DISK"
# The last run's logs go first: the host's side below waits for
# "httpd: serving" in $LOG.net, and found the old run's line there - its
# downloads were tried before QEMU was listening (bug 4).
# Not "$LOG".*: the test disks are $LOG.disk and $LOG.net.disk.
for part in net both blk ahci nvme usb; do
    rm -f "$LOG.$part" "$LOG.$part.out" "$LOG.$part.clean"
done
rm -f "$LOG".net.got? "$LOG".net.curl? "$LOG".both.got? "$LOG".both.curl? "$LOG.both.dump"
# NAME:HOW - HOW is `disk crash`'s argument, commas for spaces. Set d's
# N is random, from a seed said here so that a failure can be run again.
SEED=${KILL_SEED:-$(od -An -N2 -tu2 /dev/urandom | tr -d ' ')}
RANDOM_N=$((3 + SEED % 22))
echo "kill-test: set d crashes at write $RANDOM_N from now (seed $SEED; KILL_SEED=$SEED runs it again)"
SETS="a:at,0 b:17 c:at,8 d:$RANDOM_N"
NSETS=4

# The services that write on their own stopped first. logd appends the
# system log whenever the log has been quiet a moment, and each command
# typed logs lines - so the next write to the superblock after `disk
# crash at 0` could be logd's commit, not killcheck's. On a slow boot it
# was (TheTaaJ trace-read, bug 2): the driver died in logd's write, fs
# ended, and killcheck could not even be started while fs restarted
# ("run: killcheck the disk failed") - set a never written. auditd
# before logd: init sends auditd a record of each stop, which auditd
# writes when it gets to it - with auditd gone, logd's stop writes
# nothing. Then killcheck is the only one writing, and the kills land
# in its writes.
steps="$(keys 'service stop auditd') ret ~ $(keys 'service stop logd') ret ~"
for set in $SETS; do
    steps="$steps $(keys "disk crash $(echo "${set#*:}" | tr , ' ')") ret ~ $(keys "with files killcheck write ${set%:*} 12") ret ~~"
done
for set in $SETS; do
    steps="$steps $(keys "with files killcheck check ${set%:*} 12") ret ~~"
done
steps="$steps $(keys 'echo == end ==') ret ~"

# Each kind of disk: its QEMU options (the disk at $DISK.NAME).
options() {
    case $1 in
        blk) echo "" ;;
        # The CD on the SATA bus too: the PC's BIOS boots from it there.
        ahci) echo "-device ahci,id=sata -drive if=none,id=cd,media=cdrom -device ide-cd,drive=cd,bus=sata.0 -drive file=$DISK.ahci,format=raw,if=none,id=d0 -device ide-hd,drive=d0,bus=sata.2" ;;
        nvme) echo "-drive file=$DISK.nvme,format=raw,if=none,id=n0 -device nvme,serial=taaj0001,drive=n0" ;;
        # With no other disk, usb serves the stick as the system disk.
        usb) echo "-device qemu-xhci,id=xhci -drive if=none,id=stick,format=raw,file=$DISK.usb -device usb-storage,bus=xhci.0,drive=stick" ;;
    esac
}

# KILL_PARTS: which PCs to boot - by default all six; tools/kill-hunt.sh
# asks for the disks' alone, seed after seed (k82-hunt-1).
PARTS=" ${KILL_PARTS:-net both blk ahci nvme usb} "
part() { case $PARTS in *" $1 "*) return 0 ;; esac; return 1; }
DRIVERS=
for driver in blk ahci nvme usb; do
    part $driver && DRIVERS="$DRIVERS $driver"
done
echo "Booting the disk PCs ($DRIVERS ) - and killing each disk driver mid-write, $NSETS times (logs: $LOG.*)..."
for driver in $DRIVERS; do
    cp "$DISK" "$DISK.$driver" || fail "cannot copy the disk"
    # The options first: in "DISK=... QEMU_ARGS=$(options)" the shell
    # sets DISK before it runs `options`, which reads $DISK.
    args=$(options $driver)
    disk=""
    [ "$driver" = blk ] && disk="$DISK.$driver"
    DISK="$disk" KEYS="$steps" QEMU_ARGS="$args" SMP=2 SLOTS=3 \
        "$HERE/qemu-boot.sh" "$IMAGE" "$LOG.$driver" 150 > "$LOG.$driver.out" 2>&1 &
done

free_port() {
    python3 -I -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])'
}

# downloads LOG PORT BOOT: this host's side - once httpd serves, the two
# downloads. No time limit of its own: qemu-boot.sh may first wait for
# free CPUs (boot-slots.sh), under make test64 for minutes, with no QEMU
# yet and so nothing on the port - a fixed 120 s here made the downloads
# run against nothing (bug 4). It waits for the line, or for that boot
# to end.
#
# Not at the line's start: on the sixth PC httpd is in the background and
# the next line is typed at once, so its echo can come first - on
# AArch64's emulation "taaj:/> whttpd: serving ..." (k168-5): with '^' the
# downloads waited for the boot's end and found no QEMU, and `wait` (for
# httpd's two requests) ran out the time. The typed lines never have
# "httpd: serving /".
downloads() {
    until grep -aq 'httpd: serving /' "$1" 2>/dev/null; do
        kill -0 "$3" 2>/dev/null || break
        sleep 0.1
    done
    for n in 1 2; do
        # -S: curl's own error, if any, goes in the log with the time it
        # waited - "000 0" alone said nothing (bug 4).
        curl -sS --max-time 90 -o "$1.got$n" -w '%{http_code} %{size_download} after %{time_total} s\n' "http://127.0.0.1:$2/big.bin" > "$1.curl$n" 2>&1
    done
}

# The network card's PC: a port of this host passed to its port 80.
if part net; then
port=$(free_port)
net_steps="$(keys 'niccheck crash 200') ret ~ $(keys 'httpd 80 /www 2') ret ~~ $(keys 'echo == end ==') ret ~"
DISK="$NETDISK" KEYS="$net_steps" QEMU_ARGS="-netdev user,id=n0,hostfwd=tcp:127.0.0.1:$port-:80 -device virtio-net-pci,netdev=n0" SMP=1 \
    "$HERE/qemu-boot.sh" "$IMAGE" "$LOG.net" 150 > "$LOG.net.out" 2>&1 &
downloads "$LOG.net" "$port" $! &
fi

# The sixth PC: two drivers at once (k82-kill-2). httpd in the
# background, so that its download and killcheck's writes run together;
# the disk's driver dies at its 17th write from the crash's arming -
# killcheck's, with auditd and logd stopped - and the card's at its
# 200th frame, in the first download. `wait`: httpd ends after the
# second download.
if part both; then
cp "$NETDISK" "$NETDISK.both" || fail "cannot copy the network disk"
both_port=$(free_port)
both_steps="$(keys 'service stop auditd') ret ~ $(keys 'service stop logd') ret ~ $(keys 'niccheck crash 200') ret ~ $(keys 'disk crash 17') ret ~"
both_steps="$both_steps $(keys 'httpd 80 /www 2 &') ret ~ $(keys 'with files killcheck write e 12') ret ~~ $(keys 'wait') ret ~~"
both_steps="$both_steps $(keys 'with files killcheck check e 12') ret ~~ $(keys 'echo == end ==') ret ~"
DISK="$NETDISK.both" KEYS="$both_steps" QEMU_ARGS="-netdev user,id=n0,hostfwd=tcp:127.0.0.1:$both_port-:80 -device virtio-net-pci,netdev=n0" SMP=2 SLOTS=3 \
    "$HERE/qemu-boot.sh" "$IMAGE" "$LOG.both" 180 > "$LOG.both.out" 2>&1 &
downloads "$LOG.both" "$both_port" $! &
fi
wait

# The network card: killed mid-send, restarted, and both downloads whole.
if part net; then
L="$LOG.net"
tr -d '\r' < "$L" > "$L.clean"
grep -aq '^== end ==$' "$L.clean" || fail "net: the steps did not all run"
grep -aq '\[nic\] asked to die in the middle of sending frame 200 from now' "$L.clean" || fail "net: nic was not asked to die mid-send"
grep -aq '\[nic\] dying mid-send, as asked' "$L.clean" || fail "net: nic did not die mid-send (fewer than 200 frames sent?)"
grep -aq '\[init\] nic ended with code -1000 - restarting it' "$L.clean" || fail "net: init did not restart nic after it was killed"
grep -aEq '^\[pci\] [0-9a-f:.]+: bus mastering off - its driver.s last handle for it closed$' "$L.clean" || fail "net: the card's DMA was not switched off when nic was killed (K77)"
grep -aiE 'panicked at|kernel panic|page fault in kernel|CPU EXCEPTION' "$L.clean" && fail "net: the kernel failed"
for n in 1 2; do
    cmp -s "$L.got$n" "$BIG" || fail "net: download $n is not BIG byte for byte (curl said: $(cat "$L.curl$n"))"
done
echo "net: nic killed mid-send and restarted while a download was under way; it and the next arrived whole ($(wc -c < "$BIG" | tr -d ' ') bytes each)"
fi

# acked_on_disk NAME LOG IMAGE: every write killcheck said was acked is
# on the image, as written - after a healthy volume.
acked_on_disk() {
    "$TFSTOOL" dump "$3" > "$2.dump" 2>&1 || fail "$1: the disk image is not a healthy volume (tfstool dump: $2.dump)"
    acked=$(grep -aoE '^killcheck: acked [a-z]+[0-9]+' "$2.clean" | sed 's/.* //')
    for name in $acked; do
        "$TFSTOOL" get "$3" "$name" > "$2.file" 2> /dev/null || fail "$1: $name was acked, but is not on the disk"
        python3 -I "$HERE/killcheck-file.py" "$name" "$2.file" || fail "$1: $name was acked, but is not as written on the disk"
    done
}

# Two drivers at once: both killed, both restarted, nothing lost.
if part both; then
L="$LOG.both"
tr -d '\r' < "$L" > "$L.clean"
grep -aq '^== end ==$' "$L.clean" || fail "both: the steps did not all run"
grep -aq '\[nic\] dying mid-send, as asked' "$L.clean" || fail "both: nic did not die mid-send"
grep -aq '\[blk\] dying mid-write, as asked' "$L.clean" || fail "both: blk did not die mid-write"
grep -aq '\[init\] nic ended with code -1000 - restarting it' "$L.clean" || fail "both: init did not restart nic"
grep -aq '\[init\] blk ended with code -1000 - restarting it' "$L.clean" || fail "both: init did not restart blk"
grep -aq '^killcheck: wrote 12 of 12 files of 8192 bytes' "$L.clean" || fail "both: killcheck did not write all 12 files"
grep -aq '^killcheck: 12 files of e, all as written$' "$L.clean" || fail "both: the files read back are not all as written"
grep -aiE 'panicked at|kernel panic|page fault in kernel|CPU EXCEPTION' "$L.clean" && fail "both: the kernel failed"
grep -aE '^\[init\] .* giving up' "$L.clean" && fail "both: init gave a service up"
for n in 1 2; do
    cmp -s "$L.got$n" "$BIG" || fail "both: download $n is not BIG byte for byte (curl said: $(cat "$L.curl$n"))"
done
acked_on_disk both "$L" "$NETDISK.both"
[ "$(echo "$acked" | wc -w)" -ge 12 ] || fail "both: fewer than 12 writes acked"
echo "both: blk killed mid-write and nic mid-send in the same run, both restarted; $(echo "$acked" | wc -w) writes acked and on the disk, both downloads whole"
fi

for driver in $DRIVERS; do
    L="$LOG.$driver"
    tr -d '\r' < "$L" > "$L.clean"
    has() { grep -aEq "$1" "$L.clean" || fail "$driver: $2"; }
    count() { grep -acE "$1" "$L.clean"; }
    has '^== end ==$' "the steps did not all run"
    # The program that serves the disk, and so the one killed: the
    # driver's own name, but for the USB stick. Since K78 (USB as a bus,
    # devices-usb-2) `usb` is the bus's driver and a stick is served by
    # its class driver, `usbstorage` - the one `disk crash` reaches. The
    # checks below asked for "[usb]" and found none of its lines.
    program=$driver
    [ "$driver" = usb ] && program=usbstorage
    [ "$(count "\\[$program\\] asked to die in the middle of (write [0-9]+ from now|the next write to sector)")" = $NSETS ] || fail "$driver: was not asked $NSETS times to die mid-write"
    # Where the two at a place landed: each superblock slot torn - 4 of
    # its 8 sectors written.
    has "\\[$program\\] dying mid-write, as asked: [0-9]+ of [0-9]+ sectors from sector 0 written" "the superblock's write was not the one it died in"
    has "\\[$program\\] dying mid-write, as asked: [0-9]+ of [0-9]+ sectors from sector 8 written" "the other superblock slot's write was not the one it died in"
    [ "$(count "\\[$program\\] dying mid-write, as asked")" = $NSETS ] \
        || fail "$driver: did not die mid-write $NSETS times ($(count "\\[$program\\] dying mid-write") times; set d's write $RANDOM_N, seed $SEED)"
    [ "$(count "\\[init\\] $program ended with code -1000 - restarting it")" = $NSETS ] \
        || fail "$driver: init did not restart it $NSETS times after it was killed"
    # K77: each kill closed the driver's last bus-master handle, and the
    # kernel switched the device's DMA off; each new driver, on again.
    # At least so many: the network card's driver switches its own on
    # too; only the disk's driver is killed. A virtio place in memory
    # (AArch64's blk, k168-5) has no bus mastering: the kernel resets it.
    if [ "$program" = "$driver" ]; then
        [ "$(count '(^|> )\[(pci\] [0-9a-f:.]+: bus mastering off|virtio\] 0x[0-9a-f]+: reset, its DMA stopped) - its driver.s last handle for it closed$')" -ge $NSETS ] \
            || fail "$driver: its device's DMA was not switched off after each kill (K77)"
        [ "$(count '(^|> )\[(pci\] [0-9a-f:.]+: bus mastering on|virtio\] 0x[0-9a-f]+: its DMA allowed), for its driver$')" -ge $((NSETS + 1)) ] \
            || fail "$driver: its device's DMA was not switched on for each new driver (K77)"
    else
        # A class driver holds no handle of the controller's: the bus's
        # driver does, and lives on - the controller's DMA stays on, and
        # only the class driver is restarted (K78).
        grep -aEq "^\[init\] $driver ended" "$L.clean" \
            && fail "$driver: the bus's driver ended when only $program was killed"
        [ "$(count '^\[pci\] [0-9a-f:.]+: bus mastering off - its driver.s last handle for it closed$')" = 0 ] \
            || fail "$driver: the controller's DMA was switched off when only $program was killed"
    fi
    for set in $SETS; do
        s=${set%:*}
        has "^killcheck: wrote 12 of 12 files of 8192 bytes" "set $s: killcheck did not write all 12 files once the driver was back"
        has "^killcheck: 12 files of $s, all as written$" "set $s: the files read back are not all as written"
    done
    grep -aiE 'panicked at|kernel panic|page fault in kernel|CPU EXCEPTION' "$L.clean" && fail "$driver: the kernel failed"
    grep -aE '^\[init\] .* giving up' "$L.clean" && fail "$driver: init gave a service up"
    # On the medium: the volume, then every acked file, byte for byte.
    acked_on_disk "$driver" "$L" "$DISK.$driver"
    [ "$(echo "$acked" | wc -w)" -ge $((12 * NSETS)) ] || fail "$driver: fewer than $((12 * NSETS)) writes acked"
    retried=$(count '^killcheck: [a-z]+[0-9]+: .* - trying again')
    echo "$driver: killed mid-write $NSETS times (set d at write $RANDOM_N) and restarted; $(echo "$acked" | wc -w) writes acked, $retried tried again; all on the disk as written"
done
rm -f "$LOG".*.file "$NETDISK.both"
echo "kill-test: every disk driver and the network card's recovered from being killed mid-I/O, alone and two at once, and nothing acknowledged was lost (PCs:$PARTS)"
