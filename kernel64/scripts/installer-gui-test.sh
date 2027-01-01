#!/bin/sh
# installer-gui-test.sh - the installer in a window (K12, installer-gui-1):
# driven by keys alone, it refuses to write without the typed
# confirmation, fails cleanly when the disk fails part way, installs
# encrypted with a first user and plain; the disks it made boot, by
# UEFI and by BIOS, straight to a log-in with that user.
#
#   usage: installer-gui-test.sh IMAGE DISK LOG
#
# DISK is a test disk with `installer` on it (make-test-disk, put-boot);
# OVMF, in the environment, the UEFI firmware; TFSTOOL the host's tfstool.
#
# Five boots, one after the other:
#
#   refuse   the ISO, with three NVMe disks of 128 MiB filled with
#            random bytes (install.disk, .2, .3). The installer:
#            - disk 1 chosen, the user, encryption, the rehearsal, then
#              the confirmation typed wrong: Install refused; Escape
#              back to the start and out. Then disk 2, its confirmation
#              typed right but Enter never pressed: Escape back and out. Disks 1 and 2: every byte as
#              it was (their SHA-256 read before and after).
#            - disk 3, whose writes to one sector in the middle of its
#              TaajFS fail (QEMU's blkdebug: an I/O error, as a disk
#              going bad): the install starts and fails part way, says
#              so, and leaves no partition table - nothing half-bootable.
#   install  the ISO with two blank NVMe disks: disk 1 installed
#            encrypted with the first user "ada"; then disk 2 plain
#            (after its warning is acknowledged), with the user "bea".
#   uefi     disk 1 alone, q35 with UEFI firmware: locked until ada's
#            name and password; her files, a file written and read back.
#   bios     disk 1 alone by BIOS (SeaBIOS): unlocked the same, the file
#            written at the UEFI boot read.
#   plain    disk 2 alone by UEFI: a log-in as bea, a file written.
#
# Screenshots of each step of the first install are kept beside LOG
# (LOG.STEP.ppm). The passwords are test passwords; neither is in a log
# the machines wrote (the screenshots are looked at by a person: the
# fields show dots).

set -u
IMAGE=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
OVMF=${OVMF:?the UEFI firmware}
SIZE=128M
ADA=tulip-river-58
BEA=amber-stone-31

fail() {
    echo "FAIL: $1 (logs: $LOG.refuse, $LOG.install, $LOG.uefi, $LOG.bios, $LOG.plain)"
    exit 1
}
keys() { python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"; }
text() { tr -d '\r' < "$1"; }
has() { # has LOG PATTERN WHY
    text "$1" | grep -aEq -- "$2" || fail "$1: $3"
}
hasnt() { # hasnt LOG PATTERN WHY
    text "$1" | grep -aEq -- "$2" && fail "$1: $3"
    return 0
}
count() { # count LOG PATTERN: how many lines match
    text "$1" | grep -aEc -- "$2"
}
line() { echo "$(keys "$1") ret ~"; }
# A step of the installer reached: its title in the log after the last key.
at() { echo "next:[installer],step:,$(echo "$1" | tr ' ' ',')"; }
shot() { echo "!screendump,$LOG.$1.ppm"; }
# The installer started from the shell, its window open (the welcome
# step, which is not said as a step: only those moved to are).
start() { echo "$(keys 'installer') spc shift-7 ret next~~:[installer],window"; }
# The user step filled: the name, the password, it again; Enter is Next.
user() { echo "$(keys "$1") tab $(keys "$2") tab $(keys "$2") ret"; }
gpt_at() { # gpt_at IMAGE SECTOR: whether a GPT header is there
    [ "$(dd if="$1" bs=512 skip="$2" count=1 2>/dev/null | head -c 8)" = "EFI PART" ]
}
has_table() { # has_table IMAGE: the first or the backup GPT header
    sectors=$(( $(stat -c %s "$1") / 512 ))
    gpt_at "$1" 1 || gpt_at "$1" $((sectors - 1))
}

[ -f "$DISK" ] || fail "no test disk at $DISK"
"$TFSTOOL" get "$DISK" bin/installer > /dev/null 2>&1 || fail "no /bin/installer on the test disk"

# --- 1. Refusals, and a disk failing part way. --------------------------
rm -f "$LOG".*.ppm
for n in 1 2 3; do
    rm -f "$LOG.r$n" && head -c "$SIZE" /dev/urandom > "$LOG.r$n" 2>/dev/null \
        && [ "$(stat -c %s "$LOG.r$n")" -eq $((128 << 20)) ] || fail "cannot make disk $n"
done
before1=$(sha256sum < "$LOG.r1")
before2=$(sha256sum < "$LOG.r2")
before3=$(sha256sum < "$LOG.r3")
# Disk 3's writes to sector 153600 fail with EIO: 10 MiB into its TaajFS
# (which starts at 133120, after the GPT and the 64 MiB EFI system
# partition), written while the volume is made or its files copied -
# after the disk was erased, before the table is written.
cat > "$LOG.blkdebug" <<EOF
[inject-error]
event = "write_aio"
iotype = "write"
errno = "5"
sector = "153600"
once = "off"
EOF

refuse="$(start) ret $(at 'Choose the disk') ret $(at 'The first user') $(user ada $ADA)"
refuse="$refuse $(at 'Encryption') ret $(at 'Check the password') $(keys $ADA) ret $(at 'Confirm')"
# The confirmation typed wrong: Install refused, nothing written.
refuse="$refuse $(keys 'erase disk 2') ret next:[installer],refused: $(shot refused)"
# Escape, step by step back to the start, and out.
# The installer's end waited for by its window going (the display's line,
# after the program has returned), not by "closed at", which is said
# before: the next `installer` typed meanwhile could reach the closing
# window (code review of step 5). Windows 2, 3 and 4 are the three
# installers of this boot (1 is the terminal's); 2 and 3 of the next.
gone() { echo "next:[display],window,$1,closed"; }
back() { echo "esc $(at 'Check the password') esc $(at 'Encryption') esc $(at 'The first user') esc $(at 'Choose the disk') esc $(at 'Install TheTaaJ') esc $(gone "$1")"; }
refuse="$refuse $(back 2)"
# Disk 2 to the confirmation, its phrase typed but Enter never pressed:
# Escape back and out, nothing written.
refuse="$refuse $(start) ret $(at 'Choose the disk') down next:[installer],chosen:,disk,2 ret $(at 'The first user') $(user ada $ADA)"
refuse="$refuse $(at 'Encryption') ret $(at 'Check the password') $(keys $ADA) ret $(at 'Confirm') $(keys 'erase disk 2') $(back 3)"
# Disk 3, confirmed: the install starts, and fails part way.
refuse="$refuse $(start) ret $(at 'Choose the disk') down down next:[installer],chosen:,disk,3 ret $(at 'The first user') $(user ada $ADA)"
refuse="$refuse $(at 'Encryption') ret $(at 'Check the password') $(keys $ADA) ret $(at 'Confirm') $(keys 'erase disk 3') ret"
refuse="$refuse next~~:[installer],failed: $(shot failed) ret $(gone 4)"
refuse="$refuse $(keys 'echo == end ==') ret ~"
echo "Booting x86_64 from the ISO: the installer refused, cancelled, and failing part way (log: $LOG.refuse)..."
DISK="$DISK" KEYS="$refuse" QEMU_ARGS="-drive file=$LOG.r1,format=raw,if=none,id=t0 -device nvme,serial=taaj0009,drive=t0 \
-drive file=$LOG.r2,format=raw,if=none,id=t1 -device nvme,serial=taaj0010,drive=t1 \
-drive driver=raw,file.driver=blkdebug,file.config=$LOG.blkdebug,file.image.filename=$LOG.r3,if=none,id=t2 -device nvme,serial=taaj0011,drive=t2" \
    SMP=2 SLOTS=3 "$HERE/qemu-boot.sh" "$IMAGE" "$LOG.refuse" 300

grep -aq '^== end ==$' "$LOG.refuse" || text "$LOG.refuse" | grep -aq '^== end ==$' || fail "refuse: the steps did not all run"
hasnt "$LOG.refuse" 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "the kernel stopped"
has "$LOG.refuse" '^\[installer\] window [0-9]+ open, 3 disks$' "the installer did not list the three disks"
has "$LOG.refuse" '^\[installer\] refused: .*erase disk 1' "a wrong confirmation did not refuse Install"
[ "$(count "$LOG.refuse" '^\[installer\] closed at ')" -ge 3 ] || fail "$LOG.refuse: the installer did not close three times"
[ "$(count "$LOG.refuse" '^\[installer\] installing on disk')" -eq 1 ] || fail "$LOG.refuse: an install started other than disk 3's"
has "$LOG.refuse" '^\[installer\] installing on disk 3 \(encrypted\)$' "disk 3's install did not start"
has "$LOG.refuse" '^\[installer\] failed: .* Disk 3 now has no partition table' "disk 3 did not fail part way (after its erase), or did not say what it was left as"
hasnt "$LOG.refuse" '^\[installer\] done' "an install finished on the failing disk"
[ "$(sha256sum < "$LOG.r1")" = "$before1" ] || fail "disk 1, cancelled at the confirmation, was written"
[ "$(sha256sum < "$LOG.r2")" = "$before2" ] || fail "disk 2, closed at the confirmation, was written"
# Disk 3 random bytes and no table before: written to (erased), and no
# table after - a failure before any write would pass the table check.
[ "$(sha256sum < "$LOG.r3")" != "$before3" ] || fail "disk 3 was not written: it did not fail part way"
has_table "$LOG.r3" && fail "disk 3 failed part way but has a partition table: it might boot half-installed"
rm -f "$LOG.r1" "$LOG.r2" "$LOG.r3"

# --- 2. Two installs: encrypted with a user, and plain. ---------------
TARGET=$LOG.target
PLAIN=$LOG.plaindisk
rm -f "$TARGET" "$PLAIN" && truncate -s "$SIZE" "$TARGET" && truncate -s "$SIZE" "$PLAIN" || fail "cannot make the target disks"
install="$(start) $(shot welcome) ret $(at 'Choose the disk') next:[installer],chosen:,disk,1 pause $(shot disk) ret"
# The user step's picture with its fields filled: the passwords as dots.
install="$install $(at 'The first user') $(keys ada) tab $(keys $ADA) tab $(keys $ADA) pause $(shot user) ret $(at 'Encryption') $(shot encryption) ret"
install="$install $(at 'Check the password') $(keys $ADA) ret $(at 'Confirm') $(shot confirm)"
install="$install $(keys 'erase disk 1') ret $(at 'Installing') $(shot installing) next~~:[installer],done: $(shot done) ret $(gone 2)"
# Plain: Do not encrypt, then its warning acknowledged.
install="$install $(start) ret $(at 'Choose the disk') down next:[installer],chosen:,disk,2 ret"
install="$install $(at 'The first user') $(user bea $BEA) $(at 'Encryption') tab ret pause $(shot plainwarn) tab ret next:[installer],plain,chosen tab ret"
install="$install $(at 'Check the password') $(keys $BEA) ret $(at 'Confirm') $(keys 'erase disk 2') ret next~~:[installer],done: ret $(gone 3)"
install="$install $(keys 'echo == end ==') ret ~"
echo "Booting x86_64 from the ISO: two installs, encrypted and plain (log: $LOG.install)..."
DISK="$DISK" KEYS="$install" QEMU_ARGS="-drive file=$TARGET,format=raw,if=none,id=t0 -device nvme,serial=taaj0009,drive=t0 \
-drive file=$PLAIN,format=raw,if=none,id=t1 -device nvme,serial=taaj0010,drive=t1" \
    SMP=2 SLOTS=3 "$HERE/qemu-boot.sh" "$IMAGE" "$LOG.install" 300

text "$LOG.install" | grep -aq '^== end ==$' || fail "install: the steps did not all run"
hasnt "$LOG.install" 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "the kernel stopped"
has "$LOG.install" '^\[installer\] installing on disk 1 \(encrypted\)$' "disk 1 was not installed encrypted"
has "$LOG.install" '^\[installer\] done: disk 1 starts TheTaaJ' "disk 1's install did not finish"
has "$LOG.install" '^\[installer\] plain chosen and acknowledged$' "plain was not acknowledged"
has "$LOG.install" '^\[installer\] installing on disk 2 \(plain\)$' "disk 2 was not installed plain"
has "$LOG.install" '^\[installer\] done: disk 2 starts TheTaaJ' "disk 2's install did not finish"
hasnt "$LOG.install" '^\[installer\] failed' "an install failed"
# On the host: the encrypted disk holds none of the live files' words;
# the plain one does.
grep -aqF 'Read me, from the host' "$TARGET" && fail "the encrypted install holds a file's words as they were"
"$TFSTOOL" get "$PLAIN" docs/readme 2>/dev/null | grep -aq 'Read me, from the host' || fail "the plain install's docs/readme is not the live one"
"$TFSTOOL" get "$PLAIN" etc/users 2>/dev/null | grep -aq '^bea:' || fail "the plain install's user list has no bea"
"$TFSTOOL" get "$PLAIN" etc/users 2>/dev/null | grep -aq '^ada:' && fail "the plain install's user list has the other install's user"

# --- 3. The encrypted disk, by UEFI and by BIOS; the plain one. -------
LOCKED='next~~:[login],the,disk,is,locked'
pw() { echo "next~~:$1 $(keys "$2") ret"; }
unlock() { echo "$LOCKED $(keys "$1") ret $(pw [login],asking,for,the,password "$2") next~~:ready,in,another,terminal"; }
uefi="$(unlock ada $ADA) $(line 'pwd') $(line 'cat /welcome') $(line 'write /home/ada/saved installed') $(line 'cat /home/ada/saved') $(keys 'echo == end ==') ret ~ $(keys 'poweroff') ret"
echo "Booting x86_64 from the encrypted disk alone, by UEFI (log: $LOG.uefi)..."
KEYS="$uefi" QEMU_ARGS="-machine q35 -bios $OVMF -drive file=$TARGET,format=raw,if=none,id=t0 -device nvme,serial=taaj0009,drive=t0" \
    SMP=2 SLOTS=3 "$HERE/qemu-boot.sh" none "$LOG.uefi" 180
text "$LOG.uefi" | grep -aq '^== end ==$' || fail "uefi: the steps did not all run - did it boot, and unlock?"
hasnt "$LOG.uefi" 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "the kernel stopped"
has "$LOG.uefi" '^\[login\] the disk unlocked$' "ada's password did not unlock the disk"
has "$LOG.uefi" '^\[login\] user 1000 logged in \(an administrator\)$' "ada was not logged in as the first user, an administrator"
has "$LOG.uefi" '^/home/ada$' "ada's session did not start in her home"
has "$LOG.uefi" '^Hello from the host$' "a file copied by the installer could not be read"
has "$LOG.uefi" '^installed$' "a file written on the installed system could not be read back"

bios="$(unlock ada $ADA) $(line 'cat /home/ada/saved') $(keys 'echo == end ==') ret ~ $(keys 'poweroff') ret"
echo "Booting x86_64 from the encrypted disk alone, by BIOS (log: $LOG.bios)..."
KEYS="$bios" QEMU_ARGS="-machine q35 -drive file=$TARGET,format=raw,if=none,id=t0 -device nvme,serial=taaj0009,drive=t0" \
    SMP=2 SLOTS=3 "$HERE/qemu-boot.sh" none "$LOG.bios" 180
text "$LOG.bios" | grep -aq '^== end ==$' || fail "bios: the steps did not all run - did it boot, and unlock?"
hasnt "$LOG.bios" 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "the kernel stopped"
has "$LOG.bios" '^\[FAT\] the EFI system partition read$' "the BIOS loader did not read the EFI system partition"
has "$LOG.bios" '^\[login\] the disk unlocked$' "ada's password did not unlock the disk, booted by BIOS"
has "$LOG.bios" '^installed$' "the file written at the UEFI boot could not be read, booted by BIOS"

ASK='next~~:[login],ready'
plain="$ASK $(keys bea) ret $(pw [login],asking,for,the,password $BEA) next~~:ready,in,another,terminal $(line 'pwd') $(line 'write /home/bea/note plain') $(line 'cat /home/bea/note') $(keys 'echo == end ==') ret ~ $(keys 'poweroff') ret"
echo "Booting x86_64 from the plain disk alone, by UEFI (log: $LOG.plain)..."
KEYS="$plain" QEMU_ARGS="-machine q35 -bios $OVMF -drive file=$PLAIN,format=raw,if=none,id=t0 -device nvme,serial=taaj0010,drive=t0" \
    SMP=2 SLOTS=3 "$HERE/qemu-boot.sh" none "$LOG.plain" 180
text "$LOG.plain" | grep -aq '^== end ==$' || fail "plain: the steps did not all run - did it boot?"
hasnt "$LOG.plain" 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "the kernel stopped"
hasnt "$LOG.plain" 'the disk is locked' "the plain disk asked to be unlocked"
has "$LOG.plain" '^\[login\] user 1000 logged in \(an administrator\)$' "bea was not logged in as the first user"
has "$LOG.plain" '^/home/bea$' "bea's session did not start in her home"
has "$LOG.plain" '^plain$' "a file written on the plain install could not be read back"

# The passwords: in no log the machine wrote, at any boot. (qemu-boot's
# own LOG.lines, the lines the host typed, has them; deleted below.)
for log in "$LOG.refuse" "$LOG.install" "$LOG.uefi" "$LOG.bios" "$LOG.plain"; do
    hasnt "$log" 'tulip-river|amber-stone' "a password is in the log"
done
# The screenshots, each taken (QEMU's screendump writes the file).
for picture in refused failed welcome disk user encryption confirm installing done plainwarn; do
    [ -s "$LOG.$picture.ppm" ] || fail "no screenshot of the $picture step"
done
rm -f "$TARGET" "$PLAIN" "$LOG.blkdebug" "$LOG".*.lines
echo "installer: driven by keys, it refused a wrong confirmation and left two cancelled disks as they were, failed part way on a failing disk leaving no table, installed encrypted with a first user and plain after the warning; the encrypted disk booted by UEFI and by BIOS to ada's log-in, which unlocked it, and the plain one to bea's"
