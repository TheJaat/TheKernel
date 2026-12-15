#!/bin/sh
# uefi-place-test.sh - a relocatable kernel (TheTaaJ K135): the UEFI
# loader puts the kernel wherever the firmware has room, a whole number
# of 2 MiB pages up from where it is linked, and at a random such place
# when the command line says "place=random"; the kernel finds where.
#
#   usage: uefi-place-test.sh ISO_DIR BUILD_DIR OVMF
#
# An ESP with a menu of two entries - the kernel, and the kernel with
# "place=random" - booted four times, each until the kernel idles:
#   1. no key: the linked place, physical 0x100000, not moved - unless
#      the firmware keeps memory the kernel would cover there, by the
#      memory map the kernel prints: then it must be moved, clear of
#      everything the firmware keeps. OVMF keeps 0x800000 (ACPI NVS), so
#      a kernel of more than 7 MiB cannot be at its linked place there
#      (night-b5's kernel was the first);
#   2-4. "2": moved, and to more than one place over the three. Each
#      boot's kernel must pass the memory self-test - its frames are the
#      kernel's own where it was put, its code read-only and its data
#      not runnable in its own tables - and get as far as idling.
#      (`big64-test` checks every byte of an image; the plain kernel
#      has no ballast to check.)
#   5-7. "3": "place=random slide=random" - its virtual addresses moved
#      too (K135's virtual half, k135-kaslr-2), to more than one place
#      over the three, each boot as whole as 2-4: the kernel runs from
#      where the loader moved it, not where it is linked. Since
#      k135-kaslr-3 the virtual move is the default, so boots 2-4 run
#      moved too; boot 1 says "noslide", and must run at its linked
#      addresses.
# 1 GiB of memory, so that there are some 500 places to choose from.

set -eu
# TheTaaJ's own ISO writer (J24, tools/mkiso): MKISO from the Makefile.
MKISO=${MKISO:-$(cd "$(dirname "$0")/../../.." && pwd)/tools/mkiso/target/release/mkiso}
ISO_DIR=$1
BUILD=$2
OVMF=$3
HERE=$(cd "$(dirname "$0")" && pwd)
OUT=$BUILD/uefi-place64
fail() { echo "FAIL: $1 (logs: $OUT/boot-*.log)"; exit 1; }

rm -rf "$OUT"
mkdir -p "$OUT/iso"
cp -r "$ISO_DIR"/. "$OUT/iso/"
printf '# the kernel place test (uefi-place-test.sh)\ntimeout 1\nentry Linked | \\kernel\\kernel.elf | noslide\nentry Random | \\kernel\\kernel.elf | place=random\nentry Moved | \\kernel\\kernel.elf | place=random slide=random\n' > "$OUT/menu.cfg"
mcopy -o -i "$OUT/iso/efiboot.img" "$OUT/menu.cfg" ::/kernel/menu.cfg
"$MKISO" -b stage1.bin -e efiboot.img -o "$OUT/menu.iso" "$OUT/iso"

# boot N KEYS UNTIL: boots, types KEYS (QEMU key names, a short pause
# after each; or "") once the menu is up, and stops when the log has
# UNTIL - 120 s at most.
boot() {
    log=$OUT/boot-$1.log
    monitor=$OUT/boot-$1.monitor
    # Its .text too: a check must never read the last run's boot.
    rm -f "$log" "$log.text" "$monitor"
    "$HERE/boot-slots.sh" 1 qemu-system-x86_64 -accel "${TAAJ_ACCEL:-tcg}" -m 1G -smp 1 -bios "$OVMF" \
        -cdrom "$OUT/menu.iso" -boot d -display none -serial "file:$log" \
        -monitor "unix:$monitor,server,nowait" > "$OUT/boot-$1.qemu" 2>&1 &
    qemu=$!
    # The 120 s start when QEMU does - its serial file appears then:
    # boot-slots.sh may first wait for a free slot, which under make
    # test64's load took all of them (ab-test-slots, the night test of
    # 2026-12-01: "cannot open build/uefi-menu64/boot-1.log").
    while [ ! -e "$log" ] && kill -0 $qemu 2> /dev/null; do
        sleep 0.1
    done
    [ -e "$log" ] || fail "boot $1: QEMU did not start (log: $OUT/boot-$1.qemu)"
    waited=0
    typed=
    while [ $waited -lt 1200 ]; do
        if [ -n "$2" ] && [ -z "$typed" ] && grep -aq "Choose 1-3" "$log" 2>/dev/null; then
            for key in $2; do
                echo "sendkey $key" | nc -U -N "$monitor" > /dev/null 2>&1 || true
                sleep 0.3
            done
            typed=yes
        fi
        grep -aq "$3" "$log" 2>/dev/null && break
        sleep 0.1
        waited=$((waited + 1))
    done
    echo quit | nc -U -N "$monitor" > /dev/null 2>&1 || kill $qemu 2> /dev/null || true
    wait $qemu 2> /dev/null || true
    tr -d '\r' < "$log" > "$log.text"
}

IDLE='\[kernel\] idle'
# ok N: boot N got all the way, its image whole.
ok() {
    t=$OUT/boot-$1.log.text
    grep -q "$IDLE" "$t" || fail "boot $1 did not get as far as the kernel idling"
    grep -q "the kernel's own are not free" "$t" || fail "boot $1: the kernel's frames were not found where it was put"
    grep -q "^\[selftest\] protections: code RX" "$t" || fail "boot $1: the kernel's image was not mapped as built"
    grep -q "^\[selftest\] memory: all passed" "$t" || fail "boot $1: the memory self-test did not pass"
    # The panic's own words (main.rs's handler, "*** KERNEL PANIC: "), not any
    # "panic": the console self-test prints "written polled as a panic writes".
    grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$t" && fail "boot $1: the kernel panicked or stopped"
    return 0
}
virtual() { # virtual N: the virtual address the kernel said it runs at
    sed -n 's/^  kernel  *0x[0-9a-f]* bytes at physical 0x[0-9a-f]*, virtual \(0x[0-9a-f]*\).*/\1/p' "$OUT/boot-$1.log.text" | head -1
}
place() { # place N: the physical address the kernel said it was loaded at
    sed -n 's/^  kernel  *0x[0-9a-f]* bytes at physical \(0x[0-9a-f]*\),.*/\1/p' "$OUT/boot-$1.log.text" | head -1
}

boot 1 "" "$IDLE"
ok 1
# kept N AT: the first region of boot N's memory map that the firmware
# keeps and a kernel at physical AT (hexadecimal, as it prints) would
# cover; nothing if there is none.
kept() {
    size=$(sed -n 's/^  kernel  *\(0x[0-9a-f]*\) bytes at physical .*/\1/p' "$OUT/boot-$1.log.text" | head -1)
    [ -n "$size" ] || fail "boot $1: the kernel did not say its size"
    sed -n 's/^    \(0x[0-9a-f]*\) - \(0x[0-9a-f]*\)  *[0-9]* KiB  \(.*\)$/\1 \2 \3/p' "$OUT/boot-$1.log.text" |
        while read -r from to kind; do
            case $kind in usable | loader) continue ;; esac
            if [ $((from)) -lt $(($2 + size)) ] && [ $((to)) -gt $(($2)) ]; then
                echo "$from - $to ($kind)"
                break
            fi
        done
}
grep -q "^  memory map  *[0-9]* regions:" "$OUT/boot-1.log.text" || fail "boot 1: no memory map in the log"
[ "$(virtual 1)" = 0xffffffff80100000 ] || fail "with noslide the kernel did not run at its linked addresses, 0xffffffff80100000, but at '$(virtual 1)'"
grep -q "up from its linked addresses" "$OUT/boot-1.log.text" && fail "boot 1: running moved, with noslide"
in_the_way=$(kept 1 0x100000)
if [ -z "$in_the_way" ]; then
    [ "$(place 1)" = 0x100000 ] || fail "with no place=random the kernel was not at its linked place, physical 0x100000, but at '$(place 1)'"
    grep -q "moved .* MiB up" "$OUT/boot-1.log.text" && fail "boot 1: moved, with no place=random and 1 MiB free"
    linked="at its linked place, physical 0x100000, with no option"
else
    grep -q "moved [0-9]* MiB up from where it is linked (K135)" "$OUT/boot-1.log.text" || fail "boot 1: the firmware keeps $in_the_way, where the kernel is linked to be, but the kernel does not say it was moved"
    [ -z "$(kept 1 "$(place 1)")" ] || fail "boot 1: the kernel was put at $(place 1), over what the firmware keeps: $(kept 1 "$(place 1)")"
    linked="moved to physical $(place 1) with no option, as the firmware keeps $in_the_way"
fi

places=
for n in 2 3 4; do
    boot $n 2 "$IDLE"
    ok $n
    grep -q "^  booting Random$" "$OUT/boot-$n.log.text" || fail "boot $n: 2 typed, the random entry did not boot"
    grep -q "moved [0-9]* MiB up from where it is linked (K135)" "$OUT/boot-$n.log.text" || fail "boot $n: place=random, but the kernel says it was not moved"
    # The default (k135-kaslr-3): moved virtually too, with no option.
    grep -q "running [0-9]* MiB up from its linked addresses (K135)" "$OUT/boot-$n.log.text" || fail "boot $n: no noslide, but the kernel runs at its linked addresses (the virtual move is the default)"
    places="$places $(place $n)"
done
distinct=$(echo $places | tr ' ' '\n' | sort -u | wc -l)
[ "$distinct" -ge 2 ] || fail "three boots with place=random all put the kernel at$places"

virtuals=
for n in 5 6 7; do
    boot $n 3 "$IDLE"
    ok $n
    grep -q "^  booting Moved$" "$OUT/boot-$n.log.text" || fail "boot $n: 3 typed, the moved entry did not boot"
    grep -q "running [0-9]* MiB up from its linked addresses (K135)" "$OUT/boot-$n.log.text" || fail "boot $n: slide=random, but the kernel says it runs at its linked addresses"
    grep -q "relocations applied (virtual [0-9]* MiB up)" "$OUT/boot-$n.log.text" || fail "boot $n: slide=random, but the loader did not say it applied the relocations for a move"
    [ "$(virtual $n)" != 0xffffffff80100000 ] || fail "boot $n: slide=random, but the kernel runs at its linked addresses"
    virtuals="$virtuals $(virtual $n)"
done
distinct=$(echo $virtuals | tr ' ' '\n' | sort -u | wc -l)
[ "$distinct" -ge 2 ] || fail "three boots with slide=random all ran the kernel at$virtuals"
echo "a relocatable kernel (K135): $linked; with place=random at$places - each found its image whole and got to idle; at its linked addresses with noslide, moved by default (K135 step 3); with place=random slide=random running at$virtuals"
