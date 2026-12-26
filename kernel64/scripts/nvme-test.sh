#!/bin/sh
# nvme-test.sh - the system's disk on an NVMe controller: the kernel
# hands the controller on (its BAR 0 cut short of the MSI-X table that
# follows the doorbells, an MSI-X interrupt), init starts `nvme` for
# it, and fs finds its files there as on any disk. Two machines, both
# booted at once:
#
#   pc      QEMU's default PC (BIOS), with an NVMe controller added -
#           as QEMU makes it, moving up to 512 KiB a command: each
#           request of the protocol is one command, its pages in a PRP
#           list of up to 31 entries
#   q35     QEMU's newer PC (UEFI firmware), whose controller moves at
#           most 16 KiB a command (mdts=2): a request of 128 KiB is
#           sixteen commands, each with its own part of the list. Its
#           namespace has 4 KiB blocks (K8): every request is still in
#           512-byte sectors, the driver reading the blocks at a
#           request's ends to keep what it was not asked to write. It
#           ends with `poweroff`: init has the driver flush and tell the
#           controller the power is going (CC.SHN, K8) first
#
# On each: the disk's size, `disk check` (256 sectors at once against
# one by one, and the requests the driver must refuse), files read and
# written, programs loaded from it. On pc also the watchdog: the driver
# goes silent (`disk stall`), init stops it and starts a new one, which
# turns the controller off and on again - forgetting the old driver's
# queues - and works. Then the files written are read off the disk
# image on the host.
#
#   usage: nvme-test.sh IMAGE DISK LOG
#
# DISK is a test disk (make-test-disk: welcome, long, docs/readme and
# the programs); OVMF, in the environment, the UEFI firmware.

set -u
IMAGE=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
OVMF=${OVMF:?the UEFI firmware}

fail() {
    echo "FAIL: $1 (logs: $LOG.pc, $LOG.q35)"
    exit 1
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

# Each step is marked in the log by a line of its own, "== NAME ==".
step() { # step NAME COMMAND...
    out="$(keys "echo == $1 ==") ret ~"
    shift
    for command in "$@"; do out="$out $(keys "$command") ret ~"; done
    echo "$out"
}

[ -f "$DISK" ] && [ -f "$DISK.long" ] || fail "no test disk at $DISK"
# The size the drivers must report, worked out from the image (night-b3):
# not written here as 24576 sectors, since make-test-disk's size
# (TEST_DISK_BLOCKS) grows with the programs - it went from 12 to 16 MiB
# when night-b3's branches (sh-1, git-1, ninja-1: more of libc in each C
# program, about 50 KiB a tool) left a new disk 35 blocks free.
SECTORS=$(( $(stat -c %s "$DISK") / 512 ))
KIB=$(( SECTORS / 2 ))
MIB=$(( KIB / 1024 ))
cp "$DISK" "$DISK.pc" && cp "$DISK" "$DISK.q35" || fail "cannot copy the disk"

pc="$(step info 'disk')"
pc="$pc $(step check 'disk check')"
pc="$pc $(step files 'cat welcome' 'wc long' 'cat docs/readme')"
pc="$pc $(step write 'write saved kept' 'cp long copy' 'wc copy')"
# Silent for 3 s: init gives a disk driver 2. The step waits until init
# restarts it (or ten seconds pass) - the new driver says what the old
# one said, so its own line cannot be waited for; it comes within the
# same moment - then uses the disk directly: fs keeps blocks it has
# read, so a file could come from its cache.
pc="$pc $(step stall 'disk stall 3') see:nvme,ended,with,code,-1001,-,restarting,it"
pc="$pc $(step after 'disk read 0' 'disk check' 'cat saved')"
pc="$pc $(keys 'echo == end ==') ret ~"

q35="$(step info 'disk')"
q35="$q35 $(step check 'disk check')"
q35="$q35 $(step files 'cat welcome' 'wc long' 'cp long copy' 'write saved q35')"
q35="$q35 $(keys 'echo == end ==') ret ~ $(keys 'poweroff') ret"

echo "Booting x86_64 twice with the disk on an NVMe controller: a PC with one added, and a q35 with one that moves 16 KiB a command (logs: $LOG.pc, $LOG.q35)..."
NVME_PC="-drive file=$DISK.pc,format=raw,if=none,id=n0 -device nvme,serial=taaj0001,drive=n0"
# The q35 says it is a Lenovo N60z's board (SMBIOS type 2): Linux's
# machine-keyed quirk turns APST off for any drive there - init forwards
# the machine's names, nvme matches them (dmi-quirks-1).
NVME_Q35="-machine q35 -bios $OVMF -smbios type=2,manufacturer=LENOVO,product=LXKT-ZXEG-N6 -drive file=$DISK.q35,format=raw,if=none,id=n0 -device nvme,serial=taaj0002,drive=n0,mdts=2,logical_block_size=4096,physical_block_size=4096"
KEYS="$pc" QEMU_ARGS="$NVME_PC" SMP=2 SLOTS=3 "$HERE/qemu-boot.sh" "$IMAGE" "$LOG.pc" 60 &
PC_BOOT=$!
KEYS="$q35" QEMU_ARGS="$NVME_Q35" SMP=2 SLOTS=3 "$HERE/qemu-boot.sh" "$IMAGE" "$LOG.q35" 90 &
Q35_BOOT=$!
wait $PC_BOOT
wait $Q35_BOOT

# The log without the serial line's \r, and each step's part of it.
tr -d '\r' < "$LOG.pc" > "$LOG.pc.text"
tr -d '\r' < "$LOG.q35" > "$LOG.q35.text"
part() { # part MACHINE NAME: the lines after "== NAME ==", to the next mark
    # A mark may come after the shell's prompt, on its line ("taaj:/> == info ==",
    # when the prompt is written just as the echo runs): a part not found, once.
    awk -v start="== $2 ==" '$0 == start || index($0, "> " start) && substr($0, length($0) - length(start) + 1) == start { on = 1; next } /(^|> )== [a-z-]+ ==$/ { on = 0 } on' "$LOG.$1.text"
}
has() { # has MACHINE NAME PATTERN WHY
    part "$1" "$2" | grep -aEq "$3" || fail "$1: $4"
}
logged() { # logged MACHINE PATTERN WHY: anywhere in the log
    grep -aEq "$2" "$LOG.$1.text" || fail "$1: $3"
}

for machine in pc q35; do
    grep -aq '^== end ==$' "$LOG.$machine.text" || fail "$machine: the steps did not all run"
    grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.$machine.text" && fail "$machine: the kernel stopped"
    grep -aq '\[blk\]' "$LOG.$machine.text" && fail "$machine: blk ran - there should be no virtio disk"
    # 0x2000: the registers and the first doorbells, and not the MSI-X
    # table QEMU puts after them in the same BAR.
    logged $machine '^\[nvme\] [0-9a-f:.]+ [0-9a-f]{4}:[0-9a-f]{4}: registers 0x[0-9a-f]+\+0x2000 \(BAR 0\), 1144 KiB DMA at 0x[0-9a-f]+, MSI-X$' \
        "nvme was not given the controller's registers short of the MSI-X table, and an MSI-X interrupt"
    logged $machine '^\[init\] started: .* nvme ' "init did not start nvme"
    # QEMU's controller has one power state and no APST: the driver says
    # so and asks for nothing (on a laptop SSD it gives the table).
    if [ $machine = pc ]; then
        logged $machine '^\[nvme\] APST: not offered by the controller \(1 power state\(s\)\)$' \
            "nvme did not read the controller's power states, or asked QEMU's for APST"
    else
        logged $machine '^\[nvme\] APST: off - the drive on a Lenovo N60z \(board LXKT-ZXEG-N6\) is known to fail with it' \
            "the machine's SMBIOS names did not reach nvme, or its machine-keyed quirk did not hold"
    fi
    # The power profile's disk choices reach the driver (device-idle-2,
    # init's half on device-idle-init-1): power sends the profile in
    # force on power.profile, init passes it to nvme as `options` - or,
    # if nvme is not running yet, keeps it for its next start. Matched
    # anywhere in a line: it may come on a typed echo's line.
    logged $machine '\[power\] disks: the balanced profile.s choices \(nvme\.apst=100000 ahci\.lpm=med_power_with_dipm ahci\.standby=120\) sent to init$' \
        "power did not send the profile on power.profile"
    # The line main's init prints (K246, device-idle-2): device-idle-init-1's
    # own init half, whose words this checked, was dropped in m7-1 as a
    # duplicate of main's (TheJat-WSL, mail 413); round 4 found the check left.
    logged $machine "\\[init\\] the balanced profile.s disk choices sent to nvme$" \
        "init did not take power's profile for the disk's driver"
    grep -aq 'no power.profile channel from init' "$LOG.$machine.text" && fail "$machine: power was not granted power.profile"
    # Not at the start of a line: the shell may echo the first key typed
    # just before it, on the same line.
    logged $machine '\[fs\] ready: TaajFS on the disk' "fs did not find TaajFS on the NVMe disk"
    has $machine info '^disk: '"$SECTORS"' sectors of 512 bytes \('"$KIB"' KiB\)$' "the disk's size, from its IDENTIFY answer, is wrong"
    has $machine check '^disk check: all 10 checks passed$' "disk check failed through nvme"
    has $machine files '^Hello from the host$' "a file on the NVMe disk could not be read"
    has $machine files '^long: 300 lines, 1200 words, 4692 bytes$' "wc did not count the long file, read in many sectors at once"
    has $machine files '\[init\] started wc for the shell, from a file' "wc was not loaded from the NVMe disk"
    grep -aE '\[nvme\] (read|write) of' "$LOG.$machine.text" && fail "$machine: the disk reported an error"
done

logged pc '^\[nvme\] NVMe 1\.4 controller at 00:0[0-9a-f]\.0: QEMU NVMe Ctrl; namespace 1, '"$SECTORS"' sectors \('"$MIB"' MiB\), blocks of 512 bytes, 128 KiB a command, 8 at once in 4 queue\(s\), MSI-X interrupts$' \
    "nvme did not find namespace 1, moving a whole request in one command, in four queues"
logged q35 '^\[nvme\] NVMe 1\.4 controller at 00:0[0-9a-f]\.0: QEMU NVMe Ctrl; namespace 1, '"$SECTORS"' sectors \('"$MIB"' MiB\), blocks of 4096 bytes, 16 KiB a command, 8 at once in 4 queue\(s\), MSI-X interrupts$' \
    "nvme did not take the q35 controller's limit of 16 KiB a command, or its 4 KiB blocks"
# K79: four queues, each its own MSI-X entry, round the two CPUs - the
# PC's APIC ids 0 and 1: entries 1 and 3 to CPU 1, entry 2 to CPU 0.
for machine in pc q35; do
    logged $machine '^\[pci\] [0-9a-f:.]+: MSI-X entry 1, a line of its own, message to 0xfee01000$' "MSI-X entry 1 did not go to the second CPU"
    logged $machine '^\[pci\] [0-9a-f:.]+: MSI-X entry 2, a line of its own, message to 0xfee00000$' "MSI-X entry 2 did not go to the first CPU"
    logged $machine '^\[pci\] [0-9a-f:.]+: MSI-X entry 3, a line of its own, message to 0xfee01000$' "MSI-X entry 3 did not go to the second CPU"
done
# K8: poweroff - the driver told the controller, and said so, before
# init stopped it.
logged q35 '^\[nvme\] shut down: the controller has saved its state$' "nvme did not tell the controller the power was going"
# K281 (small-power-1): the I/O queues' doorbells counted - how many of
# the tails and heads moved wrote the register (QEMU asks for each).
logged q35 '^\[nvme\] the I/O doorbells: [0-9]+ of [1-9][0-9]* tail and head moves rung \([0-9]+%\)$' "nvme did not count its doorbells"
logged q35 '^\[init\] the disk: shut down$' "init was not told the disk was shut down"

has pc files '^Read me, from the host$' "a file in a directory could not be read"
has pc write '^copy: 300 lines, 1200 words, 4692 bytes$' "the copy, written to the NVMe disk, is not the file it was copied from"
has pc stall '^disk: the driver will answer nothing for 3 s$' "nvme did not take the stall request"
has pc stall '\[nvme\] asked to stall' "nvme did not stall"
has pc stall '\[init\] nvme has not answered for 2 s - stopping it' "init did not notice that nvme stopped answering"
has pc stall '\[init\] nvme ended with code -1001 - restarting it' "init did not restart nvme"
[ "$(grep -ac '^\[nvme\] NVMe 1\.4 controller' "$LOG.pc.text")" = 2 ] \
    || fail "pc: the restarted nvme did not take the controller over"
has pc after '^0000  4a 41 46 53 ' "the restarted driver did not read sector 0 (TaajFS's JAFS)"
has pc after '^disk check: all 10 checks passed$' "disk check failed through the restarted driver"
has pc after '^kept$' "a file written before the restart was not there after it"

# What the guests wrote, read off the disk images by the host.
[ "$("$TFSTOOL" get "$DISK.pc" saved 2>&1)" = "kept" ] || fail "pc: \"saved\" on the disk does not hold \"kept\""
"$TFSTOOL" get "$DISK.pc" copy > "$LOG.copy" 2>&1 && cmp -s "$LOG.copy" "$DISK.long" \
    || fail "pc: \"copy\" on the disk is not byte for byte \"long\""
[ "$("$TFSTOOL" get "$DISK.q35" saved 2>&1)" = "q35" ] || fail "q35: \"saved\" on the disk does not hold \"q35\""
"$TFSTOOL" get "$DISK.q35" copy > "$LOG.copy" 2>&1 && cmp -s "$LOG.copy" "$DISK.long" \
    || fail "q35: \"copy\" on the disk, written 16 KiB a command, is not byte for byte \"long\""

echo "nvme drove the disk on a PC's added NVMe controller (a request a command) and on a q35's (16 KiB a command): IDENTIFY, disk check, files read and written, programs loaded, a watchdog restart that took the controller over; the host read back what was written"
