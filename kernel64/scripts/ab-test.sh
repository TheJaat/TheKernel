#!/bin/sh
# ab-test.sh - two kernels, A and B (TheTaaJ K132), and a recovery start
# (K133): a disk laid out as `install` lays one out - an EFI system
# partition with the loader, \kernel\kernel.elf (A), \kernel\kernel-b.elf
# (B) and \kernel\boot.state; TaajFS after it - booted by itself, with
# UEFI firmware and no CD, four times:
#
#   1. good   boot.state "good=a try=b left=1", B a good kernel: the
#             loader takes the try and boots B ("slot=b"); once the
#             system is up init has `kernels` mark B good. Typed:
#             `kernels` (A, and B good), `kernels try boot/kernel.elf`
#             (A replaced, to be tried once), `kernels` again
#   2. broken the host makes A a file that is no kernel: the loader
#             takes the try (left=0) and cannot load it
#   3. back   the next start: A was tried and never marked good - the
#             loader forgets it and boots B, by itself
#   4. recovery  a menu whose one entry boots the default kernel with
#             "recovery": init starts no network and marks nothing
#
# Then the same disk is given the BIOS loader's boot code (`tfstool
# bios`: K134's BIOS half) and booted by BIOS (SeaBIOS), as on a PC
# without UEFI - the same rules, read by stage2 from FAT:
#   5. bios-good   "good=b try=a left=1": A tried; `kernels` marks it good
#   6. bios-broken B made junk, "try=b left=1": tried, and not loadable
#   7. bios-back   B given up on, A booted by itself
#   8. bios-recovery  step 4's menu, read by stage2 from FAT (K133's
#                  BIOS menu): the default kernel (A) with "recovery
#                  slot=a", boot.state left as it was
#   9. bios-named  a menu whose entry names \kernel\kernel.elf: that
#                  file, with the entry's line and no slot - a kernel
#                  chosen by name is no A/B try, as in the UEFI loader
#
# After each, boot.state is read off the disk by the host (mtools).
#
#   usage: ab-test.sh DISK LOG
#
# DISK is a test disk (make-test-disk, put-boot: /boot has the kernel).
# In the environment: OVMF, LOADER (BOOTX64.EFI), KERNEL (kernel.elf),
# MKFS_FAT, TFSTOOL; MBR, DISKBOOT, STAGE2 (the BIOS loader's pieces).

set -u
DISK=$1
LOG=$2
HERE=$(cd "$(dirname "$0")" && pwd)
OVMF=${OVMF:?the UEFI firmware}
LOADER=${LOADER:?the UEFI loader}
KERNEL=${KERNEL:?the kernel}
MKFS_FAT=${MKFS_FAT:-mkfs.fat}
TFSTOOL=${TFSTOOL:?tfstool}
MBR=${MBR:?mbr.bin}
DISKBOOT=${DISKBOOT:?diskboot.bin}
STAGE2=${STAGE2:?stage2.bin}
DRIVE=$LOG.drive
ESP="$DRIVE@@1M"
export MTOOLS_SKIP_CHECK=1

fail() {
    echo "FAIL: $1 (logs: $LOG.*)"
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
part() { # part LOG NAME: the lines after "== NAME ==", to the next mark
    # A mark may come after the shell's prompt, on its line ("taaj:/> == info ==",
    # when the prompt is written just as the echo runs): a part not found, once.
    awk -v start="== $2 ==" '$0 == start || index($0, "> " start) && substr($0, length($0) - length(start) + 1) == start { on = 1; next } /(^|> )== [a-z-]+ ==$/ { on = 0 } on' "$1"
}
state() { # boot.state, as the host reads it
    mtype -i "$ESP" ::/kernel/boot.state 2>/dev/null | tr -s ' ' | sed 's/ $//'
}

# --- The disk. ---------------------------------------------------------
# What this script makes, from a run before - not "$LOG".*, which the
# test disk is among ($LOG.disk, and make-test-disk's files beside it).
rm -f "$LOG.esp" "$LOG.drive" "$LOG.state" "$LOG.junk" "$LOG.menu" "$LOG.a" "$LOG".bios-*
# 64 MiB, as `install` makes it (ESP_SECTORS in install.rs; the user,
# 2026-12-26, j102-kernel-1: at stack-night-1 the kernel was 16.8 MB,
# and two no longer fitted in 32 - "Disk full"). It was 16:
# with the kernel at 5410 KiB (night-b3, 2026-12-12), kernels A and B and
# the new one `kernels try` writes first (kernel/new.elf, then renamed)
# no longer fitted - "copying boot/kernel.elf to the EFI system
# partition: no room left", and kernel A was never replaced. (night-b4
# had made it 24 MiB for the same reason - query-1's bigger kernel;
# main's 32 MiB taken at the merge forward.)
"$MKFS_FAT" -C -n TAAJESP "$LOG.esp" 65536 > /dev/null || fail "cannot make the EFI system partition"
mmd -i "$LOG.esp" ::/EFI ::/EFI/BOOT ::/kernel || fail "mmd"
mcopy -i "$LOG.esp" "$LOADER" ::/EFI/BOOT/BOOTX64.EFI && mcopy -i "$LOG.esp" "$KERNEL" ::/kernel/kernel.elf \
    && mcopy -i "$LOG.esp" "$KERNEL" ::/kernel/kernel-b.elf || fail "mcopy"
printf 'good=a try=b left=1            \n' > "$LOG.state"
mcopy -i "$LOG.esp" "$LOG.state" ::/kernel/boot.state || fail "mcopy boot.state"
"$TFSTOOL" gpt "$DRIVE" "$DISK" "$LOG.esp" || fail "tfstool could not make the disk"

# The machine: a q35, UEFI, the disk on NVMe, and a network card - so
# that a recovery start can be seen to leave it alone.
MACHINE="-machine q35 -bios $OVMF -drive file=$DRIVE,format=raw,if=none,id=d0 -device nvme,serial=taajab,drive=d0 -nic user,model=virtio-net-pci"

# --- 1. B tried, and good. -----------------------------------------------
keys1="see~~:[kernels],kernel,B,came,up"
keys1="$keys1 $(step show 'kernels')"
keys1="$keys1 $(keys 'echo == try ==') ret ~ $(keys 'kernels try boot/kernel.elf') ret see~~:the,next,start,tries"
keys1="$keys1 $(step after 'kernels')"
keys1="$keys1 $(keys 'echo == end ==') ret ~"
echo "Booting x86_64 from a disk with kernels A and B, B to be tried (log: $LOG.good)..."
KEYS="$keys1" QEMU_ARGS="$MACHINE" SMP=2 SLOTS=3 "$HERE/qemu-boot.sh" none "$LOG.good" 90
tr -d '\r' < "$LOG.good" > "$LOG.good.text"
L=$LOG.good.text
grep -aq '^== end ==$' "$L" || fail "good: the steps did not all run"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$L" && fail "good: the kernel stopped"
# That the loader tried B is told by the kernel's own line: slot=b on
# its command line, with boot.state naming B as the try (try=b left=1,
# set above), and "[kernels] kernel B came up" below. Not by the
# loader's "  trying kernel B (it boots this once unless marked good)":
# OVMF writes it to both its consoles, COM1 and the virtio console
# (qemu-boot.sh, K280), both appending to the one log, and the copies
# interleave - stack-batch-1's second test64 had "  trying kerot (UEFI)",
# "  trying kernel nel B (it boots ...", "B (it boots ..." and no whole
# copy. The kernel's line comes on COM1 alone, after the firmware.
# (The BIOS boots below have one console: stage2's lines are matched.)
grep -aq '^  command line   slot=b$' "$L" || fail "good: the loader did not try kernel B (the kernel was not given slot=b: $(grep -a 'command line' "$L" | head -1))"
grep -aq '^\[kernels\] kernel B came up: it is the good one now$' "$L" || fail "good: kernel B was not marked good"
grep -aEq '^\[init\] started: .* net( |;)' "$L" || fail "good: net did not start (the recovery start's comparison)"
part "$L" show | grep -aEq '^kernel A: \\kernel\\kernel\.elf \([0-9]+ KiB\)$' || fail "good: kernels did not list kernel A"
part "$L" show | grep -aEq '^kernel B: \\kernel\\kernel-b\.elf \([0-9]+ KiB\), good$' || fail "good: kernels did not list kernel B as good"
part "$L" try | grep -aEq '^kernels: kernel A is now boot/kernel\.elf \([0-9]+ KiB, signed\): the next start tries it once, and kernel B comes back if it does not come up$' \
    || fail "good: kernels try did not put the new kernel in A"
part "$L" after | grep -aEq '^kernel A: .*, being tried \(1 start left\)$' || fail "good: kernels did not say A is being tried"
[ "$(state)" = "good=b try=a left=1" ] || fail "good: boot.state is \"$(state)\", not \"good=b try=a left=1\""
mtype -i "$ESP" ::/kernel/kernel.elf > "$LOG.a" 2>/dev/null && cmp -s "$LOG.a" "$KERNEL" || fail "good: kernel A on the disk is not the kernel kernels try copied"

# --- 2 and 3. A broken: tried once, then B by itself. ---------------------
# QEMU run here: the loader is all that is watched, and a kernel that
# cannot load never says anything qemu-boot.sh waits for.
boot() { # boot NAME UNTIL: until the log has UNTIL - 120 s at most
    log=$LOG.$1
    monitor=$LOG.$1.monitor
    # The last run's text too: a check must never read a boot that did
    # not happen (the night test of 2026-12-01 read 01:39's).
    rm -f "$log" "$log.text" "$monitor"
    "$HERE/boot-slots.sh" 1 qemu-system-x86_64 -accel "${TAAJ_ACCEL:-tcg}" -m 512M -smp 1 $MACHINE -display none \
        -serial "file:$log" -monitor "unix:$monitor,server,nowait" > "$log.qemu" 2>&1 &
    qemu=$!
    # The 120 s start when QEMU does - its serial file appears then.
    # boot-slots.sh may first wait for a free slot, and under make
    # test64's load that took all of the 120 s: QEMU was stopped before
    # the loader ran, and boot.state was left as it was (ab-test-slots).
    while [ ! -e "$log" ] && kill -0 $qemu 2> /dev/null; do
        sleep 0.1
    done
    [ -e "$log" ] || fail "$1: QEMU did not start (log: $log.qemu)"
    waited=0
    while [ $waited -lt 1200 ] && ! grep -aq "$2" "$log" 2>/dev/null; do
        sleep 0.1
        waited=$((waited + 1))
    done
    echo quit | nc -U -N "$monitor" > /dev/null 2>&1 || kill $qemu 2> /dev/null || true
    wait $qemu 2> /dev/null || true
    tr -d '\r' < "$log" > "$log.text"
}
printf 'this is not a kernel\n' > "$LOG.junk"
mcopy -o -i "$ESP" "$LOG.junk" ::/kernel/kernel.elf || fail "cannot break kernel A"
echo "Booting it with kernel A broken: the try (log: $LOG.broken)..."
boot broken "cannot load the kernel"
grep -aq '^  trying kernel A ' "$LOG.broken.text" || fail "broken: the loader did not try kernel A"
grep -aq 'cannot load the kernel' "$LOG.broken.text" || fail "broken: the loader did not fail to load the broken kernel"
[ "$(state)" = "good=b try=a left=0" ] || fail "broken: boot.state is \"$(state)\", not \"good=b try=a left=0\" - the try was not taken off first"

echo "Booting it again: kernel B, by itself (log: $LOG.back)..."
boot back "memory map"
grep -aq '^  kernel A was tried and not marked good: booting kernel B$' "$LOG.back.text" || fail "back: the loader did not give up on kernel A"
grep -aq '^  command line   slot=b$' "$LOG.back.text" || fail "back: kernel B was not booted (slot=b)"
[ "$(state)" = "good=b try=- left=0" ] || fail "back: boot.state is \"$(state)\", not \"good=b try=- left=0\""

# --- 4. A recovery start. -------------------------------------------------
printf 'timeout 0\nentry Recovery | default | recovery\n' > "$LOG.menu"
mcopy -i "$ESP" "$LOG.menu" ::/kernel/menu.cfg || fail "cannot add the menu"
echo "Booting it for recovery (log: $LOG.recovery)..."
KEYS="$(step files 'cat welcome') $(keys 'echo == end ==') ret ~" QEMU_ARGS="$MACHINE" SMP=2 SLOTS=3 "$HERE/qemu-boot.sh" none "$LOG.recovery" 90
tr -d '\r' < "$LOG.recovery" > "$LOG.recovery.text"
L=$LOG.recovery.text
grep -aq '^== end ==$' "$L" || fail "recovery: the steps did not all run"
grep -aq '^  command line   recovery slot=b$' "$L" || fail "recovery: the default kernel (B) was not booted with recovery"
grep -aq '^\[init\] a recovery start: no network, and the kernel is not marked good$' "$L" || fail "recovery: init did not see the recovery start"
grep -aEq '^\[init\] started: .* net( |;)' "$L" && fail "recovery: net was started"
grep -aq '^\[kernels\]' "$L" && fail "recovery: kernels ran"
part "$L" files | grep -aq '^Hello from the host$' || fail "recovery: the files could not be read"
[ "$(state)" = "good=b try=- left=0" ] || fail "recovery: boot.state changed to \"$(state)\""

# --- 5-7. The same, by BIOS. ----------------------------------------------
mdel -i "$ESP" ::/kernel/menu.cfg || fail "cannot take the menu away"
mcopy -o -i "$ESP" "$KERNEL" ::/kernel/kernel.elf || fail "cannot put kernel A back"
printf 'good=b try=a left=1            \n' > "$LOG.state"
mcopy -o -i "$ESP" "$LOG.state" ::/kernel/boot.state || fail "mcopy boot.state"
"$TFSTOOL" bios "$DRIVE" "$MBR" "$DISKBOOT" "$STAGE2" || fail "tfstool could not give the disk the BIOS loader"
# No -bios: QEMU's own, SeaBIOS. It boots from NVMe as UEFI does.
MACHINE="-machine q35 -drive file=$DRIVE,format=raw,if=none,id=d0 -device nvme,serial=taajab,drive=d0 -nic user,model=virtio-net-pci"

echo "Booting it by BIOS, kernel A to be tried (log: $LOG.bios-good)..."
KEYS="see~~:[kernels],kernel,A,came,up $(keys 'echo == end ==') ret ~" QEMU_ARGS="$MACHINE" SMP=2 SLOTS=3 "$HERE/qemu-boot.sh" none "$LOG.bios-good" 90
tr -d '\r' < "$LOG.bios-good" > "$LOG.bios-good.text"
L=$LOG.bios-good.text
grep -aq '^== end ==$' "$L" || fail "bios-good: the steps did not all run"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$L" && fail "bios-good: the kernel stopped"
grep -aq '^\[FAT\] the EFI system partition read$' "$L" || fail "bios-good: stage2 did not read the EFI system partition"
grep -aq '^  trying kernel A (it boots this once unless marked good)$' "$L" || fail "bios-good: stage2 did not try kernel A"
grep -aq '^  command line   slot=a$' "$L" || fail "bios-good: the kernel was not given slot=a"
grep -aq '^\[kernels\] kernel A came up: it is the good one now$' "$L" || fail "bios-good: kernel A was not marked good"
[ "$(state)" = "good=a try=- left=0" ] || fail "bios-good: boot.state is \"$(state)\", not \"good=a try=- left=0\""

mcopy -o -i "$ESP" "$LOG.junk" ::/kernel/kernel-b.elf || fail "cannot break kernel B"
printf 'good=a try=b left=1            \n' > "$LOG.state"
mcopy -o -i "$ESP" "$LOG.state" ::/kernel/boot.state || fail "mcopy boot.state"
echo "Booting it by BIOS with kernel B broken: the try (log: $LOG.bios-broken)..."
boot bios-broken "cannot load the kernel"
grep -aq '^  trying kernel B ' "$LOG.bios-broken.text" || fail "bios-broken: stage2 did not try kernel B"
grep -aq '^\[stage2\] cannot load the kernel$' "$LOG.bios-broken.text" || fail "bios-broken: stage2 did not fail to load the broken kernel"
[ "$(state)" = "good=a try=b left=0" ] || fail "bios-broken: boot.state is \"$(state)\", not \"good=a try=b left=0\" - the try was not taken off first"

echo "Booting it by BIOS again: kernel A, by itself (log: $LOG.bios-back)..."
boot bios-back "^  memory map"
grep -aq '^  kernel B was tried and not marked good: booting kernel A$' "$LOG.bios-back.text" || fail "bios-back: stage2 did not give up on kernel B"
grep -aq '^  command line   slot=a$' "$LOG.bios-back.text" || fail "bios-back: kernel A was not booted (slot=a)"
[ "$(state)" = "good=a try=- left=0" ] || fail "bios-back: boot.state is \"$(state)\", not \"good=a try=- left=0\""

# --- 8-9. The BIOS loader's menu on this disk (K133). ----------------------
# "timeout 0": no wait and no key, the first entry - stage2 looks once.
printf 'timeout 0\nentry Recovery | default | recovery\n' > "$LOG.menu"
mcopy -o -i "$ESP" "$LOG.menu" ::/kernel/menu.cfg || fail "cannot add the menu"
echo "Booting it by BIOS for recovery, the menu read from FAT (log: $LOG.bios-recovery)..."
boot bios-recovery "^  memory map"
grep -aq '^  1\. Recovery (recovery)$' "$LOG.bios-recovery.text" || fail "bios-recovery: stage2 did not list the menu's entry"
grep -aq '^  booting Recovery$' "$LOG.bios-recovery.text" || fail "bios-recovery: stage2 did not boot the menu's entry"
grep -aq '^  command line   recovery slot=a$' "$LOG.bios-recovery.text" || fail "bios-recovery: the default kernel (A) was not booted with recovery, its slot last"
[ "$(state)" = "good=a try=- left=0" ] || fail "bios-recovery: boot.state changed to \"$(state)\""

printf 'timeout 0\nentry A by name | \\kernel\\kernel.elf | named\n' > "$LOG.menu"
mcopy -o -i "$ESP" "$LOG.menu" ::/kernel/menu.cfg || fail "cannot change the menu"
echo "Booting it by BIOS, the menu naming kernel A's file (log: $LOG.bios-named)..."
boot bios-named "^  memory map"
grep -aq '^  booting A by name$' "$LOG.bios-named.text" || fail "bios-named: stage2 did not boot the menu's entry"
grep -aq '^  command line   named$' "$LOG.bios-named.text" || fail "bios-named: the kernel named was not given the entry's line alone (no slot)"
grep -aq 'kernel B\|kernel A (it boots' "$LOG.bios-named.text" && fail "bios-named: stage2 made an A/B choice for a kernel named by the menu"
[ "$(state)" = "good=a try=- left=0" ] || fail "bios-named: boot.state changed to \"$(state)\""
mdel -i "$ESP" ::/kernel/menu.cfg || fail "cannot take the menu away"

echo "kernels A and B: B tried and marked good, a new A put in place by kernels try, A broken and given up on after one try, B booted by itself; a recovery start with no network that marked nothing; by BIOS too: A tried and marked good, B broken and given up on after one try, A booted by itself; and the BIOS loader's menu on FAT: recovery with A's slot, a kernel named by file with no slot"
