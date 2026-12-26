#!/bin/sh
# nasm-test.sh - NASM running on TheTaaJ (J23): it assembles the BIOS
# loader's own sources there, as the loader's Makefiles do on the host,
# and every file it writes is then compared, byte for byte, with what
# the same NASM built for the host writes from the same sources and
# command lines.
#
#   usage: nasm-test.sh ARCH IMAGE DISK LOG NASM_DIR HOST_NASM_DIR BOOT_DIR
#
#   ARCH           x86_64 or aarch64 (NASM writes x86 code on either)
#   IMAGE          the ISO (x86_64) or the kernel image (aarch64)
#   DISK           the disk to make and boot with
#   NASM_DIR       tools/build-nasm.sh's nasm and ndisasm for ARCH
#   HOST_NASM_DIR  the same, built for the host
#   BOOT_DIR       the bootloader (TheBootloader): its .asm and .inc files
#
# The disk: /bin/nasm and /bin/ndisasm; in /bl the loader's assembly
# sources and includes at the paths its Makefiles use (src/boot/...,
# headers/boot/...), a script, assemble, with the Makefiles' command
# lines, and bad.asm (a mistake). The steps:
#
#   time source /bl/assemble   stage1.bin, mbr.bin and diskboot.bin
#                              (-f bin, with stage1's listing), stage2.o
#                              and longmode.o (-f elf32), and mbr.bin
#                              taken apart by ndisasm
#   nasm /bl/bad.asm           the error, where it is, exit code 1
#   echo done

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
NASM_DIR=$(cd "$5" && pwd)
HOST_NASM=$(cd "$6" && pwd)/nasm
HOST_NDISASM=$(cd "$6" && pwd)/ndisasm
BOOT_DIR=$(cd "$7" && pwd)
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

said() {
    grep -aEq "$1" "$LOG" || fail "$2"
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

# The loader's assembly, as its Makefiles assemble it (config.mk's
# STAGE1_ASFLAGS and STAGE2_ASFLAGS, ARCH 32; stage1's listing too).
# One file for both sides: TheTaaJ's shell sources it, the host's sh
# runs it with HOST_NASM - a line each, so the two command lines are the
# same but for the program's name.
WORK=$(cd "$(dirname "$LOG")" && pwd)/$(basename "$LOG").work
rm -rf "$WORK"
mkdir -p "$WORK/bl"
cat > "$WORK/bl/assemble" <<'EOF'
# The BIOS loader's assembly, as its Makefiles assemble it (J23).
cd /bl
nasm -f bin -I headers/boot/stage1/ -Lm -Ls -l stage1.lst -dARCH=32 -I headers/boot/ src/boot/stage1/stage1.asm -o stage1.bin
nasm -f bin -I headers/boot/stage1/ -dARCH=32 -I headers/boot/ src/boot/stage1/mbr.asm -o mbr.bin
nasm -f bin -I headers/boot/stage1/ -dARCH=32 -I headers/boot/ src/boot/stage1/diskboot.asm -o diskboot.bin
nasm -f elf32 -I headers/boot/ -I headers/boot/stage2/asm_includes/ src/boot/stage2/stage2.asm -o stage2.o
nasm -f elf32 -I headers/boot/ -I headers/boot/stage2/asm_includes/ src/boot/stage2/longmode.asm -o longmode.o
ndisasm -b 16 -o 0x7c00 mbr.bin > mbr.dis
echo assembled: the BIOS loader, five files, and mbr.bin taken apart
EOF
printf 'bits 16\n    mov ax, nothing\n' > "$WORK/bl/bad.asm"
OUTPUTS="stage1.bin stage1.lst mbr.bin diskboot.bin stage2.o longmode.o mbr.dis"

put() {
    "$TFSTOOL" put "$DISK" "$1" "$2" > /dev/null || fail "cannot put $1 on the disk"
}
directory() {
    "$TFSTOOL" mkdir "$DISK" "$1" > /dev/null 2>&1 || true
}

rm -f "$DISK"
# 16 MiB: nasm and ndisasm (3 MB), the sources, what is written.
"$TFSTOOL" mkfs "$DISK" 4096 > /dev/null && truncate -s 16M "$DISK" || fail "cannot make the disk"
directory bin
put bin/nasm "$NASM_DIR/nasm"
put bin/ndisasm "$NASM_DIR/ndisasm"
directory bl
put bl/assemble "$WORK/bl/assemble"
put bl/bad.asm "$WORK/bl/bad.asm"
# The sources, at their own paths, on the disk and in WORK (where the
# host assembles them).
sources=$(cd "$BOOT_DIR" && find src/boot/stage1 src/boot/stage2 -name '*.asm' && find headers/boot -name '*.inc' | sort)
[ -n "$sources" ] || fail "no assembly sources in $BOOT_DIR"
for file in $sources; do
    path=bl
    for part in $(dirname "$file" | tr '/' ' '); do
        path=$path/$part
        directory "$path"
    done
    put "bl/$file" "$BOOT_DIR/$file"
    mkdir -p "$WORK/bl/$(dirname "$file")"
    cp "$BOOT_DIR/$file" "$WORK/bl/$file"
done
# In /bin and signed, as a real disk's programs are (K106,
# big-disks-hib-1): the shell checks each program it starts there
# against /bin/signed, rather than nothing on a disk with no key.
"$HERE/sign-disk.sh" "$DISK" || fail "cannot sign the disk"

steps="$(keys 'time source /bl/assemble') ret ~~ ~~"
steps="$steps $(keys 'nasm /bl/bad.asm') ret ~"
steps="$steps $(keys 'echo done') ret ~"

echo "Booting $ARCH to assemble the BIOS loader with nasm (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$steps" SLOTS=2 QEMU_ARGS="-smp 2 -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 40
else
    DISK="$DISK" SMP=2 KEYS="$steps" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 40
fi

said '\[shell\] line: "time source /bl/assemble"' "the keys did not reach the shell"
said '\[shell\] /bl/assemble line [0-9]+: "nasm -f elf32' "the script did not get to stage 2"
said '^assembled: the BIOS loader, five files, and mbr.bin taken apart' "the script did not get to its end"
grep -a "source: /bl/assemble: stopped" "$LOG" && fail "the script stopped part way: nasm or ndisasm failed"
said '^/bl/bad\.asm:2: error: symbol .nothing. not defined' "nasm did not say what is wrong in bad.asm, and where"
said '^nasm exited with code 1' "nasm did not fail on bad.asm"
said '\[shell\] line: "echo done"' "the shell did not get its keys back"
grep -a 'has not answered for' "$LOG" && fail "a service stopped answering during the test"

# ---- on the host: the same NASM, built to run here ----

# The same lines, in a copy of /bl: /bl itself is the work directory's.
sed -e "s|^cd /bl\$|cd $WORK/bl|" -e "s|^nasm |$HOST_NASM |" -e "s|^ndisasm |$HOST_NDISASM |" \
    "$WORK/bl/assemble" > "$WORK/assemble.sh"
(sh -e "$WORK/assemble.sh" > "$WORK/assemble.out" 2>&1) || fail "the host's nasm failed (see $WORK/assemble.out)"
# A listing with -Lm shows NASM's own macros, the clock's among them
# (__?TIME?__, __?POSIX_TIME?__ ...: NASM always defines them, and has
# no SOURCE_DATE_EPOCH): two runs seconds apart differ there and only
# there. In the listings those lines are left out of the comparison;
# the code itself - every other file - is compared whole.
CLOCK='%define __[?](UTC_)?(DATE|TIME)(_NUM)?[?]__|%define __[?]POSIX_TIME[?]__'
count=0
for file in $OUTPUTS; do
    "$TFSTOOL" get "$DISK" "bl/$file" > "$WORK/got" || fail "bl/$file cannot be read off the disk"
    case $file in
    *.lst)
        grep -avE "$CLOCK" "$WORK/bl/$file" > "$WORK/want.lst"
        grep -avE "$CLOCK" "$WORK/got" > "$WORK/got.lst"
        [ "$(grep -acE "$CLOCK" "$WORK/got")" -ge 5 ] || fail "$file, written by nasm on TheTaaJ, has not the clock's macros it should (see $WORK)"
        cmp -s "$WORK/want.lst" "$WORK/got.lst" \
            || fail "$file, written by nasm on TheTaaJ, is not what the same nasm on the host writes, the clock aside (see $WORK)" ;;
    *)
        cmp -s "$WORK/bl/$file" "$WORK/got" \
            || fail "$file, written by nasm on TheTaaJ, is not what the same nasm on the host writes (see $WORK)" ;;
    esac
    count=$((count + 1))
done
echo "nasm on TheTaaJ ($ARCH) assembled the BIOS loader: all $count files byte for byte as on the host ($OUTPUTS; the listing but for the clock's macros), and bad.asm's error said where"
exit 0
