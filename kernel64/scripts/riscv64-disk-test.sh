#!/bin/sh
# riscv64-disk-test.sh IMAGE DISK (K169, rv-disk-1): RISC-V with a disk
# of its own programs - the same TaajFS disk as AArch64's test disk
# (`make riscv64-disk`: every program as a package, built for RISC-V,
# the apps, the fonts). Two boots:
#
#   shell   init and the shell on the serial port, the disk attached:
#           `primes 50` - a program from the disk - and `cat welcome`,
#           a file the host put there, must answer.
#   screen  the same disk with ramfb, a virtio keyboard and tablet: the
#           display comes up with its fonts, the terminal a window.
#
# Not part of riscv64-test (nor of `make`'s default path) until the
# RISC-V branches are merged: building every program for RISC-V takes
# minutes the other CPUs' builds should not pay.
set -eu

IMAGE=$1
DISK=$2
OUT=$(dirname "$IMAGE")
failed=0

shell_boot() {
    log=$OUT/disk-shell.log
    # The last run's log must be gone before QEMU starts in the background:
    # the shell empties it only in the child, and a look before that read the
    # old run's last line, took this boot for finished and stopped it after a
    # second (riscv64-test's fault boots, the night test of 2026-12-12).
    rm -f "$log" "$log.text"
    keys=$OUT/disk-shell.keys
    copy=$OUT/disk-shell.img
    cp "$DISK" "$copy"
    rm -f "$keys"
    mkfifo "$keys"
    qemu-system-riscv64 -M virt -m 512M -nographic -no-reboot -smp 2 -kernel "$IMAGE" \
        -drive file="$copy",if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0 < "$keys" > "$log" 2>&1 &
    qemu=$!
    exec 3> "$keys"
    waited=0
    until grep -aq "taaj:/> " "$log" 2>/dev/null || [ $waited -ge 300 ]; do
        sleep 1
        waited=$((waited + 1))
    done
    sleep 2
    printf 'primes 50\r' >&3
    waited=0
    # The kernel's line ([process] N "primes" exited with code 0): the
    # shell says nothing of a program that ends with 0 (night-b19-fix-14).
    until grep -aq '"primes" exited with code' "$log" 2>/dev/null || [ $waited -ge 60 ]; do
        sleep 1
        waited=$((waited + 1))
    done
    printf 'cat welcome\r' >&3
    waited=0
    until grep -aq "^Hello from the host" "$log" 2>/dev/null || [ $waited -ge 30 ]; do
        sleep 1
        waited=$((waited + 1))
    done
    exec 3>&-
    kill $qemu 2>/dev/null || true
    wait $qemu 2>/dev/null || true
    rm -f "$keys" "$copy"
    tr -d '\r' < "$log" > "$log.text"
    for want in "[fs] ready: TaajFS on the disk" \
        "[init] started primes for the shell, from a file" \
        "primes below 50: 2 3 5 7 11 13 17 19 23 29 31 37 41 43 47" \
        '"primes" exited with code 0' \
        "Hello from the host"; do
        grep -qF "$want" "$log.text" || { echo "riscv64-disk-test: shell: missing: $want - see $log"; failed=1; return; }
    done
    bad_lines shell || return
    echo "riscv64-disk-test: shell passed"
}

screen_boot() {
    log=$OUT/disk-screen.log
    rm -f "$log" "$log.text"
    copy=$OUT/disk-screen.img
    cp "$DISK" "$copy"
    qemu-system-riscv64 -M virt -m 512M -nographic -no-reboot -smp 2 -kernel "$IMAGE" \
        -drive file="$copy",if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0 \
        -device ramfb -device virtio-keyboard-device -device virtio-tablet-device < /dev/null > "$log" 2>&1 &
    qemu=$!
    waited=0
    until grep -aq '"terminal" opened' "$log" 2>/dev/null || [ $waited -ge 300 ]; do
        sleep 1
        waited=$((waited + 1))
    done
    sleep 5
    kill $qemu 2>/dev/null || true
    wait $qemu 2>/dev/null || true
    rm -f "$copy"
    tr -d '\r' < "$log" > "$log.text"
    for want in "[fs] ready: TaajFS on the disk" \
        "[screen] ramfb: 1024x768, 32 bits a pixel" \
        "[hid] virtio keyboard at " \
        '"terminal" opened'; do
        grep -qF "$want" "$log.text" || { echo "riscv64-disk-test: screen: missing: $want - see $log"; failed=1; return; }
    done
    bad_lines screen || return
    echo "riscv64-disk-test: screen passed"
}

# What must never be said: the kernel's faults, a service gone quiet.
bad_lines() {
    for bad in "panicked" " in the kernel at " "unexpected interrupt" "has not answered for"; do
        if grep -qF "$bad" "$log.text"; then
            echo "riscv64-disk-test: $1: \"$bad\" - see $log"
            failed=1
            return 1
        fi
    done
}

shell_boot
screen_boot
[ $failed -eq 0 ] || exit 1
echo "riscv64-disk-test: all passed"
