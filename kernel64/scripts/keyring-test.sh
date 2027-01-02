#!/bin/sh
# keyring-test.sh - the keyring (TheTaaJ K182): keys a program may use
# but never read, kept by keyd. Two boots of one machine on one disk:
#
#   first   keycheck - its checks through keyd's channels: sealing and
#           opening, signing, deriving, wrong kinds and lengths, the
#           ring made by the first unlock, a wrong passphrase refused and
#           unlocking paused after it, kept keys, lock closing their
#           channels, 200 keys let go of; then `keyring list`
#   second  the ring found on the disk, locked; `keycheck kept keycheck`
#           opens the kept key; keyd restarted (`service restart keyd`)
#           is locked again; `keyring unlock` refuses a passphrase typed
#           at the keyboard (the screen's lines are in the system log),
#           and takes one from a file (`keyring unlock < pass`, the file
#           put on the disk from the host and removed after); a signing
#           key made, its public key shown, and forgotten; a sealing key
#           has no public key. `ckeys` (kernel-keyring-1): a C program's
#           kernel signing key made in keyd, 1 MiB signed by SignMemory
#           and checked (taaj/keys.h), then forgotten. Then a hybrid signing key (keyring-pq-1:
#           Ed25519 and ML-DSA-65) kept as `packager`: its public key
#           written to /packages/trusted, a package the host packed
#           (its block cut off) signed with it on the machine
#           (`keyring sign packager TheTaaJ package 1 < IN > OUT`), and
#           `pkg add` takes it; a sealing key signs nothing
#
# Then, from the host: /var/keys holds the ring and the kept keys, of the
# sizes the format says, and the passphrase is not in /var/keys nor in
# the system log; pkgtool takes the machine's package, signed by the
# kept hybrid key, under the hybrid-only policy.
#
# PKG and PKGTOOL: the machine's pkg program, and the host's pkgtool. (The whole disk would not do: keycheck's program holds
# it, and the file it was given in was there.)
#
#   usage: keyring-test.sh ARCH IMAGE DISK LOG

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
PASSPHRASE=keycheck-passphrase
# No apostrophes in these words: one ("machine's") opened a quoted
# string that ran to the next line's ("host's"), so PKGTOOL's line never
# ran (found by MaK-WSL, full-1218); bash and dash read a quote inside
# ${VAR:?WORD} differently even within double quotes.
PKG=${PKG:?the pkg program for the machine}
PKGTOOL=${PKGTOOL:?pkgtool for the host}

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}
keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}
[ -f "$DISK" ] || fail "no test disk at $DISK"

# boot LOG STEPS: one boot of the machine on the disk, two CPUs.
boot() {
    if [ "$ARCH" = aarch64 ]; then
        KEYS="$2" SLOTS=2 QEMU_ARGS="-smp 2 -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
            "$HERE/aarch64-boot.sh" "$IMAGE" "$1" 240 > /dev/null 2> "$1.err"
    else
        DISK=$DISK KEYS="$2" SMP=2 "$HERE/qemu-boot.sh" "$IMAGE" "$1" 240 > /dev/null 2> "$1.err"
    fi
    tr -d '\r' < "$1" > "$1.text"
}
# keyd's lines are its own process's, written while the shell writes
# its prompt: one can come after "taaj:/> " on the same line (the
# night of 2026-12-04, twice on AArch64) - or inside a line being typed,
# "wi[keyd] ready: locked; no ring yet ..." (fsbench64's and live64's
# AArch64 logs). So they are found anywhere on a line, by keyd's own
# "[keyd] " (test-robust-1; it was "^" and an optional prompt).

has() { # has FILE PATTERN WHY
    grep -aEq "$2" "$1.text" || fail "$3"
}
stopped() {
    grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$1.text" && fail "the kernel stopped"
    grep -aq 'has not answered for' "$1.text" && fail "a service stopped answering"
    # The registry had room for 32 names; the keyring's made 34, and the
    # last two were dropped with this line alone.
    grep -aq 'a registration was dropped' "$1.text" && fail "the registry dropped a service's name"
}

echo "Booting $ARCH twice on one disk: keycheck, then the ring kept (log: $LOG.first, $LOG.second)..."
# Each Argon2id (8 MiB, 3 passes) takes seconds under TCG: keycheck's
# line waited for (see~~, ninety seconds each), not quiet.
boot "$LOG.first" "see:[shell],ready see:[keyd],ready $(keys 'keycheck') ret see~~:[keycheck],checks see~~:[keycheck],checks \
$(keys 'keyring list') ret ~ $(keys 'echo == end ==') ret ~"
stopped "$LOG.first"
has "$LOG.first" '^== end ==$' "the first boot's steps did not all run"
has "$LOG.first" '\[keyd\] ready: locked; no ring yet \(the first unlock makes one\)$' "keyd did not start on a disk with no ring"
has "$LOG.first" '\[keyd\] unlocked: a new ring made$' "the first unlock did not make the ring"
has "$LOG.first" '\[keyd\] a wrong passphrase \(1 in a row\)$' "a wrong passphrase was not refused"
has "$LOG.first" '\[keyd\] locked: [0-9]+ channels to kept keys closed$' "lock did not close the kept keys' channels"
has "$LOG.first" '^\[keycheck\] [0-9]+ checks, all passed$' "keycheck's checks did not all pass"
has "$LOG.first" '^keycheck$' "keyring list did not list the kept key"

printf '%s\n' "$PASSPHRASE" > "$LOG.pass"
"$TFSTOOL" put "$DISK" pass "$LOG.pass" > /dev/null || fail "cannot put the passphrase's file on the disk"
rm -f "$LOG.pass"
# A package for the machine to sign: packed here with a throwaway Ed25519
# key, its 102-byte block cut off.
WORK=$LOG.work
rm -rf "$WORK" && mkdir -p "$WORK" || fail "cannot make $WORK"
(
    cd "$WORK" || exit 1
    "$PKGTOOL" key throwaway --classic > /dev/null || exit 1
    printf 'signed on the machine\n' > note
    "$PKGTOOL" pack whole.pkg --key throwaway.seed --name hello --version 1.0.0 --file share/hello/note=note > /dev/null || exit 1
    head -c "$(( $(stat -c %s whole.pkg) - 102 ))" whole.pkg > unsigned.pkg
) || fail "cannot make the package to sign (in $WORK)"
# The test disk has both already since K106 (the build's key, for the
# signed list of programs): made only if missing.
for dir in packages packages/trusted; do
    "$TFSTOOL" ls "$DISK" "$dir" > /dev/null 2>&1 || "$TFSTOOL" mkdir "$DISK" "$dir" > /dev/null || fail "cannot make /$dir on the disk"
done
"$TFSTOOL" put "$DISK" bin/pkg "$PKG" > /dev/null && "$TFSTOOL" put "$DISK" unsigned.pkg "$WORK/unsigned.pkg" > /dev/null \
    || fail "cannot put pkg and the package on the disk"
# Room left for the kept keys and the signed package (the first try, on
# a disk of 3072 blocks, had 35 free, and keyd's write of a kept key was
# refused).
TFSTOOL=$TFSTOOL "$ROOT/tools/disk-room.sh" "$DISK" 192 || fail "too little room left on the disk"
boot "$LOG.second" "see:[shell],ready see:[keyd],ready $(keys 'keyring state') ret ~ $(keys 'keycheck kept keycheck') ret see~~:[keycheck],kept \
$(keys 'service restart keyd') ret see:[keyd],ready ~ $(keys 'keyring state') ret ~ \
$(keys 'keyring unlock') ret ~ $(keys 'keyring unlock < pass') ret see~~:keyring:,unlocked $(keys 'rm pass') ret ~ \
$(keys 'keyring make sign signer') ret ~ $(keys 'keyring public signer') ret ~ $(keys 'keyring public keycheck') ret ~ \
$(keys 'keyring forget signer') ret ~ \
$(keys 'ckeys') ret see~~:ckeys:,checks $(keys 'keyring forget kernel.ckeys') ret ~ \
$(keys 'keyring make sign-hybrid packager') ret ~ $(keys 'keyring public packager raw > /packages/trusted/packager.pub') ret ~ \
$(keys 'keyring sign packager TheTaaJ package 1 < /unsigned.pkg > /hello.pkg') ret see~~:keyring:,signed $(keys 'pkg add /hello.pkg') ret ~ \
$(keys 'keyring sign keycheck TheTaaJ package 1 < /unsigned.pkg > /sealed.pkg') ret ~ \
$(keys 'keyring list') ret ~ $(keys 'echo == end ==') ret ~"
stopped "$LOG.second"
has "$LOG.second" '^== end ==$' "the second boot's steps did not all run"
has "$LOG.second" '\[keyd\] ready: locked; a ring in /var/keys$' "keyd did not find the ring on the disk"
[ "$(grep -ac '^keyring: locked$' "$LOG.second.text")" -ge 2 ] || fail "keyring state did not say locked, at the boot and after keyd was restarted"
has "$LOG.second" '^\[keycheck\] kept: keycheck opened from the disk.s ring, [0-9]+ checks, all passed$' "the kept key did not open after a restart"
has "$LOG.second" '^keyring: give it from a file \(keyring unlock < FILE\), or say .keyring unlock shown.$' "keyring unlock took a passphrase typed at the keyboard"
has "$LOG.second" '^keyring: unlocked$' "keyring unlock < pass did not unlock"
has "$LOG.second" '^keyring: made signer, a sign key$' "keyring make did not make a kept key"
has "$LOG.second" '^[0-9a-f]{64}$' "keyring public did not show a 32-byte public key"
has "$LOG.second" '^keyring: not something this kind of key does$' "a sealing key's public key was not refused"
has "$LOG.second" '^keyring: forgot signer$' "keyring forget did not forget"
# taaj/keys.h (kernel-keyring-1): a C program's kernel signing key, kept
# by keyd - made, 1 MiB signed through SignMemory, checked.
has "$LOG.second" '^ckeys: [0-9]+ checks, all passed$' "ckeys: the kernel signing key in keyd did not sign 1 MiB that checks"
has "$LOG.second" '^keyring: forgot kernel\.ckeys$' "keyring forget did not forget kernel.ckeys"
has "$LOG.second" '^keyring: made packager, a sign-hybrid key$' "keyring make did not make a hybrid key"
has "$LOG.second" '^keyring: [0-9]+ bytes signed by packager, a sign-hybrid key: a block of 3411 bytes$' "keyring sign did not sign with the hybrid key"
has "$LOG.second" '^pkg: hello 1\.0\.0 in use$' "pkg did not take the package the keyring signed"
# The service's own process writes it, at any moment: after a prompt, or
# in the middle of the next line being typed (AArch64, the first run).
has "$LOG.second" '\[packages\] in use at /system: hello 1\.0\.0$' "the packages service did not take it"
has "$LOG.second" '^keyring: not something this kind of key does$' "a sealing key signed a package"

# From the host: the ring's file and the kept key's, their sizes; and
# the passphrase nowhere on the disk.
ring=$("$TFSTOOL" get "$DISK" var/keys/ring 2>/dev/null | wc -c)
key=$("$TFSTOOL" get "$DISK" var/keys/keycheck.key 2>/dev/null | wc -c)
# Version 3 since j102-kernel-1: version 2's (users-4: the master key
# wrapped - 8 + 1 + 12 + 16 of header, 24 + 32 + 16 sealed - 109 bytes),
# then the master key's check sealed under it (24 + 17 + 16) and 16 bytes
# of the TPM epoch's record: 182. Not version 1's 94 with its check.
[ "$ring" -eq 182 ] || fail "/var/keys/ring is $ring bytes, not 182 (a version 3 ring)"
[ "$key" -eq 81 ] || fail "/var/keys/keycheck.key is $key bytes, not 81"
hybrid=$("$TFSTOOL" get "$DISK" var/keys/packager.key 2>/dev/null | wc -c)
[ "$hybrid" -eq 113 ] || fail "/var/keys/packager.key is $hybrid bytes, not 113 (9 + 64 + 40)"
# The package the machine signed, and the key it trusted: checked here,
# by pkgtool, taking hybrid signatures only.
"$TFSTOOL" get "$DISK" packages/trusted/packager.pub > "$WORK/packager.pub" 2>/dev/null || fail "no /packages/trusted/packager.pub"
[ "$(stat -c %s "$WORK/packager.pub")" -eq 1984 ] || fail "packager.pub is not a hybrid public key's 1984 bytes"
"$TFSTOOL" get "$DISK" packages/hello-1.0.0.pkg > "$WORK/hello.pkg" 2>/dev/null || fail "pkg add did not keep /packages/hello-1.0.0.pkg"
"$PKGTOOL" show "$WORK/hello.pkg" --trust "$WORK/packager.pub" --policy hybrid > "$WORK/show" 2>&1 || fail "pkgtool refused the machine's package: $(cat "$WORK/show")"
grep -q '^signature hybrid: Ed25519 and ML-DSA-65$' "$WORK/show" || fail "the machine's package is not hybrid-signed"
[ "$(stat -c %s "$WORK/hello.pkg")" -eq $(( $(stat -c %s "$WORK/unsigned.pkg") + 3411 )) ] || fail "the signed package is not the bytes and a 3411-byte block"
head -c "$(stat -c %s "$WORK/unsigned.pkg")" "$WORK/hello.pkg" | cmp -s - "$WORK/unsigned.pkg" || fail "keyring sign changed the bytes it signed"
rm -rf "$WORK"
"$TFSTOOL" get "$DISK" var/keys/signer.key > /dev/null 2>&1 && fail "the forgotten key is still on the disk"
"$TFSTOOL" get "$DISK" pass > /dev/null 2>&1 && fail "the passphrase's file was not removed"
for file in var/keys/ring var/keys/keycheck.key; do
    "$TFSTOOL" get "$DISK" "$file" 2>/dev/null | grep -aq "$PASSPHRASE" && fail "the passphrase is in /$file"
done
"$TFSTOOL" get "$DISK" var/log/system.log > "$LOG.system" 2>/dev/null || fail "no system log on the disk"
grep -aq "$PASSPHRASE" "$LOG.system" && fail "the passphrase is in the system log"
grep -aq 'keyring unlock' "$LOG.system" || fail "the system log does not hold this boot's lines (so its lack of the passphrase says nothing)"
rm -f "$LOG.system"

grep -a '^\[keycheck\]' "$LOG.first.text" "$LOG.second.text" | sed 's/^[^:]*://'
echo "$ARCH: keys used through keyd's channels and never read; the ring made, kept on the disk ($ring + $key bytes), found again and unlocked; the passphrase in neither /var/keys nor the system log; a package signed on the machine by a kept hybrid key ($hybrid bytes), taken by pkg and by pkgtool"
