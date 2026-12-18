#!/bin/sh
# aarch64-boot.sh - boots the AArch64 kernel image headless in QEMU's
# "virt" machine and stops as soon as the kernel is done, instead of
# waiting out a fixed timeout.
#
#   usage: aarch64-boot.sh IMAGE LOG [SECONDS]
#
# The kernel never exits, so "done" is read from its serial output: the
# idle line (or the line that says nothing more can run), a panic, or a
# CPU exception. SECONDS (default 20) is only the limit for a kernel
# that hangs silently.
#
# Environment:
#   MACHINE    QEMU machine options after "virt" (for example
#              ",virtualization=on" to be entered at exception level 2)
#   CPU        the CPU model (default cortex-a72)
#   MEMORY     how much memory (default 512M)
#   QEMU_ARGS  any further QEMU options
#   UEFI       a FAT image with a UEFI loader on it (and the kernel it
#              loads): the machine is then started by UEFI firmware,
#              which runs that loader, instead of QEMU putting IMAGE in
#              memory itself. IMAGE is not used.
#   FIRMWARE   the directory that firmware is in (default
#              /usr/share/AAVMF)
#   ACPI       "on" to let the firmware describe the machine with ACPI
#              tables, as it would by default - it then hands a loader
#              no device tree. Only with UEFI; otherwise off.
#   SLOTS      how many host CPUs the machine can keep busy (default 1):
#              say as many as it has CPUs, and one more for a boot that
#              reads a lot from its disk (QEMU's thread for the disk; see
#              qemu-boot.sh)
#   UNTIL      a pattern (grep -E) some service says after the kernel's
#              idle line: the machine is not stopped before it has, or 30 s
#              (j95-flaky-2: a busy host ended the machine 0.3 s after the
#              idle line, before init's disk driver had spoken)
#   KEYS       keys to type at the serial port once its driver is ready,
#              by the names QEMU's monitor uses ("shift-h i ret") - the
#              list the PC's boot test types, typed here as the bytes a
#              terminal sends (serial-type.py, which also says what "/"
#              and "~" in the list mean)
#   SCREEN     "1" if the machine has a screen and a virtio keyboard
#              (QEMU_ARGS gives them): KEYS are then typed on that
#              keyboard, and pointers moved, through a QMP socket
#              (qmp-type.py, which says what the tokens mean), once the
#              keyboard's driver is ready; and the screen is saved to
#              LOG.ppm at the end

set -u

# Boots are timed, so no more of them may run at once than the host has
# CPUs for: wait for a slot first (boot-slots.sh, which then runs this
# script again): one for each CPU the machine is given, said in SLOTS.
if [ -z "${TAAJ_BOOT_HELD:-}" ]; then
    exec "$(dirname "$0")/boot-slots.sh" "${SLOTS:-1}" "$0" "$@"
fi

IMAGE=$1
LOG=$2
LIMIT=${3:-20}

FINISHED="\[kernel\] idle|\[kernel\] no programs can run|KERNEL PANIC|CPU EXCEPTION|KERNEL STACK OVERFLOW|THE SYSTEM HAS STOPPED|TheTaaJBoot: .*\(status"
KEYS=${KEYS:-}

rm -f "$LOG"
: > "$LOG"
# -kernel with a flat image that has the AArch64 header: QEMU loads it
# as a loader on a real board would, and passes the device tree in x0.
#
# Or, with UEFI: firmware in the machine's two flash chips (its code,
# read-only, and the settings it keeps - a fresh copy each boot), and
# the image with the loader as a disk the firmware can read but the
# kernel has no driver for (it is on PCI), so that the kernel sees only
# the disks QEMU_ARGS gives it.
# The test disks: cache=unsafe. The machine still sees a disk with a
# write cache and still flushes it at every commit, but QEMU no longer
# turns each flush into an fsync of the image on the host. A test's image
# need not survive the host crashing, and with a dozen boots writing at
# once an fsync could take over 2 s - long enough for init to stop the
# disk driver as hung, mid-test (journal entry 117).
# (Only drives with a file: an empty CD drive refuses a cache mode.)
QEMU_ARGS=$(printf '%s' "${QEMU_ARGS:-}" | awk '{ for (i = 1; i <= NF; i++) if ($i ~ /if=none/ && $i ~ /file=/ && $i !~ /cache=/) $i = $i ",cache=unsafe"; print }')
# No card but those QEMU_ARGS give: QEMU's own (a virtio-net-pci card
# on `user` networking) was out of TheTaaJ's sight until the kernel
# found the PCI bus (K167), and the boots keep the machine they had.
QEMU_ARGS="-nic none ${QEMU_ARGS:-}"
MACHINE=${MACHINE:-}
if [ -n "${UEFI:-}" ]; then
    FIRMWARE=${FIRMWARE:-/usr/share/AAVMF}
    cp "$FIRMWARE/AAVMF_VARS.fd" "$LOG.vars"
    [ "${ACPI:-off}" = on ] || MACHINE="$MACHINE,acpi=off"
    set -- -drive "if=pflash,format=raw,readonly=on,file=$FIRMWARE/AAVMF_CODE.fd" \
           -drive "if=pflash,format=raw,file=$LOG.vars" \
           -drive "file=$UEFI,format=raw,if=none,id=esp" -device virtio-blk-pci,drive=esp
else
    set -- -kernel "$IMAGE"
fi
# The log on a virtio console too (K280) - only when TAAJ_VCONSOLE=1.
# Not by default, unlike the PC's boots: emulated, a PL011 write costs no
# VM exit, so there is little to win; QEMU's transports in memory are
# version 1 unless `-global virtio-mmio.force-legacy=false` (which moves
# the disks to the modern interface too), and vconsole drives version 2
# only; and aarch64-test counts the devices it gives each machine.
# virtio-serial-device, in memory, as the disks here are; its own
# character device appending to LOG, as the serial port's output does
# (`>>` and `append=on` below): each write whole, in order. Last on the
# command line, so the other devices keep their places.
if [ "${TAAJ_VCONSOLE:-0}" != 1 ]; then
    CONSOLE_ARGS=""
else
    # Named (id=), as every device: one without a name takes a slot in
    # /machine/peripheral-anon/device[N] (qemu-boot.sh says why).
    CONSOLE_ARGS="-chardev file,id=vcon,path=$LOG,append=on -device virtio-serial-device,id=vserial -device virtconsole,chardev=vcon,bus=vserial.0,id=vconsole0"
fi
SCREEN=${SCREEN:-}
QMP="$LOG.qmp"
if [ -n "$SCREEN" ]; then
    rm -f "$QMP" "$LOG.ppm"
    qemu-system-aarch64 -M "virt$MACHINE" -cpu "${CPU:-cortex-a72}" -m "${MEMORY:-512M}" \
        -display none -no-reboot -chardev "file,id=com1,path=$LOG,append=on" -serial chardev:com1 -monitor none -qmp "unix:$QMP,server,nowait" \
        "$@" ${QEMU_ARGS:-} $CONSOLE_ARGS 2> "$LOG.qemu" &
elif [ -n "$KEYS" ]; then
    # The serial port both ways: out to the log, in from a pipe this
    # script keeps open (QEMU would see the end of input otherwise, as
    # soon as the first writer closed it).
    FIFO="$LOG.keys"
    rm -f "$FIFO"
    mkfifo "$FIFO"
    exec 9<> "$FIFO"
    # A monitor, only to look at the CPUs if a typed line does not run.
    MONITOR="$LOG.monitor"
    rm -f "$MONITOR" "$LOG.cpus" "$LOG.stall"
    qemu-system-aarch64 -M "virt$MACHINE" -cpu "${CPU:-cortex-a72}" -m "${MEMORY:-512M}" \
        -display none -no-reboot -serial stdio -monitor "unix:$MONITOR,server,nowait" "$@" ${QEMU_ARGS:-} $CONSOLE_ARGS < "$FIFO" >> "$LOG" 2> "$LOG.qemu" &
else
    qemu-system-aarch64 -M "virt$MACHINE" -cpu "${CPU:-cortex-a72}" -m "${MEMORY:-512M}" \
        -display none -no-reboot -chardev "file,id=com1,path=$LOG,append=on" -serial chardev:com1 "$@" ${QEMU_ARGS:-} $CONSOLE_ARGS 2> "$LOG.qemu" &
fi
qemu=$!

# Poll ten times a second: the boot is over when one of the patterns
# appears, QEMU has gone, or nothing new has been printed for SECONDS -
# the count starts again whenever the log grows, so a slow boot that is
# still printing is not stopped, only a silent one (journal entry 105).
ticks=0
size=-1
while [ $ticks -lt $((LIMIT * 10)) ]; do
    if grep -aEq "$FINISHED" "$LOG" 2>/dev/null; then
        # The line that ended the boot may be followed by more (a
        # register dump): give it a moment to arrive.
        sleep 0.3
        break
    fi
    kill -0 $qemu 2>/dev/null || break
    now=$(wc -c < "$LOG" 2>/dev/null || echo 0)
    if [ "$now" != "$size" ]; then
        size=$now
        ticks=0
    fi
    sleep 0.1
    ticks=$((ticks + 1))
done

if [ -n "${UNTIL:-}" ] && grep -aq "\[kernel\] idle" "$LOG"; then
    ticks=0
    until grep -aEq "$UNTIL" "$LOG" || [ $ticks -ge 300 ]; do
        sleep 0.1
        ticks=$((ticks + 1))
    done
fi

# The driver is a process that starts after the kernel goes idle: type
# only once it says it is ready - within 30 s: with many boots at once,
# or little memory, it can be well past the kernel's last line.
if [ -n "$SCREEN" ] && grep -aq "\[kernel\] idle" "$LOG"; then
    ticks=0
    until grep -aq "\[hid\] virtio keyboard" "$LOG" || [ $ticks -ge 300 ]; do
        sleep 0.1
        ticks=$((ticks + 1))
    done
    if [ $ticks -lt 300 ]; then
        "$(dirname "$0")/qmp-type.py" "$LOG" "$QMP" "$LOG.ppm" $KEYS
    else
        echo "aarch64-boot: the virtio keyboard's driver never said it was ready - nothing typed" >&2
    fi
elif [ -n "$KEYS" ] && grep -aq "\[kernel\] idle" "$LOG"; then
    ticks=0
    until grep -aq "\[serial\] serial port ready" "$LOG" || [ $ticks -ge 300 ]; do
        sleep 0.1
        ticks=$((ticks + 1))
    done
    if [ $ticks -lt 300 ]; then
        if ! "$(dirname "$0")/serial-type.py" "$LOG" "$FIFO" $KEYS; then
            # K?-cat-stall: where each CPU is, as qemu-boot.sh keeps it -
            # twice, a second apart ($LOG.cpus), then every register and
            # the interrupt controller ($LOG.stall; a few KiB of text). The
            # test has failed already; this changes nothing of its result.
            for n in 1 2; do
                echo "info registers -a" | nc -U -N "$MONITOR" | grep -aE '^(CPU#|PC=|SP_EL[01]=|PSTATE=)' >> "$LOG.cpus"
                echo "--" >> "$LOG.cpus"
                sleep 1
            done
            {
                echo "== info registers -a"
                echo "info registers -a" | nc -U -N "$MONITOR"
                echo "== info pic"
                echo "info pic" | nc -U -N "$MONITOR"
                echo "== info irq"
                echo "info irq" | nc -U -N "$MONITOR"
            } > "$LOG.stall" 2>&1
            echo "aarch64-boot: each CPU's registers in $LOG.cpus, more in $LOG.stall" >&2
        fi
    else
        echo "aarch64-boot: the serial driver never said it was ready - nothing typed" >&2
    fi
fi

kill $qemu 2>/dev/null
wait $qemu 2>/dev/null
[ -z "$SCREEN" ] && [ -n "$KEYS" ] && { exec 9<&-; rm -f "$FIFO" "$MONITOR"; }
rm -f "$QMP"
# QEMU's own remarks: only "terminating on signal 15" is expected.
grep -v "terminating on signal" "$LOG.qemu" >&2

if ! grep -aEq "$FINISHED" "$LOG"; then
    echo "aarch64-boot: the kernel did not finish within $LIMIT seconds (log: $LOG)" >&2
    exit 1
fi
exit 0
