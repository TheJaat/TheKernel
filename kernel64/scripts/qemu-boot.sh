#!/bin/sh
# qemu-boot.sh - boots an ISO headless and stops as soon as the kernel is
# done, instead of waiting out a fixed timeout.
#
#   usage: qemu-boot.sh ISO LOG [SECONDS]
#
# ISO "none": no CD at all - the machine boots from a disk QEMU_ARGS
# gives it (K12's installed disk, booted by itself).
#
# The kernel never exits, so "done" is read from its serial output: the
# idle line, a panic, or a CPU exception. SECONDS (default 20) is only
# the limit for a kernel that hangs silently.
#
# Environment:
#   TAAJ_ACCEL kvm or tcg (default tcg): the Makefile sets it, kvm when
#              /dev/kvm can be opened
#   FIRMWARE_SECONDS  how long the firmware and the loader may take before
#              the kernel's first byte (default 90); SECONDS counts only
#              the silence after it
#   MEMORY     the machine's memory (default 512M)
#   QEMU_ARGS  extra QEMU options (for example the firmware)
#   TAAJ_CPU   a QEMU CPU model for every boot (default QEMU's own, which
#              has no PCIDs): `TAAJ_CPU=max make smp64-test` runs a test
#              on a CPU that has them (K71). A test's own -cpu in
#              QEMU_ARGS comes after, and wins.
#   KEYS       QEMU key names to type once the keyboard driver is ready,
#              through QEMU's monitor (`sendkey`) - e.g. "shift-h i ret".
#              A "/" waits until a new keyboard driver is ready (after a
#              crash and restart) before typing on. A "~" waits until
#              the shell has run the line just entered - for ten
#              seconds at most; "~~" waits up to ninety, for a line that
#              is meant to take a while. The script then waits
#              for the shell to echo a line. A token starting with "!"
#              is a monitor command, its commas standing for spaces:
#              "!mouse_move,100,50" moves the PS/2 mouse, and
#              "!mouse_button,1" holds its left button down (0 lets go).
#              A "+" in one stands for a comma, for the options a
#              command takes after its first word:
#              "!device_add,usb-kbd+bus=xhci.0+port=1.3+id=k" (K2).
#              "see:TEXT" waits (ten seconds at most) until TEXT is in
#              the log, its commas standing for spaces - for something
#              a program says when it is ready for the next key.
#              "see~~:TEXT" waits up to ninety seconds.
#              "next:TEXT" waits (ten seconds at most) until TEXT is in
#              the log after the last key or monitor command was sent:
#              `see:` takes TEXT anywhere in the log, so for text an
#              earlier step printed too it does not wait at all
#              (focus-check-1). "next~~:TEXT" waits up to ninety.
#              "digits:TEXT" waits (ninety seconds at most) until TEXT
#              is in the log after the last key, followed by digits,
#              and types those digits: what a program shows and the
#              test is to type back (bt-sim-1: the passkey a simulated
#              keyboard shows, typed at `bt pair`'s prompt).
#              "hold:KEY" sends only KEY's down (QMP), "letgo:KEY" only
#              its up: a key held across a driver's restart (K285).
#              "ask:COMMAND" is a monitor command whose answer is wanted:
#              added to LOG.asked ("ask:i,/h,0x668" reads a port).
#              "asleep" waits (thirty seconds at most) until the
#              machine is suspended to RAM - QEMU's monitor says
#              "suspended" - and three seconds more, so that it has
#              slept a while; then "!system_wakeup" wakes it (K18).
#              "pause" waits one second (keyd-lock-1: after a program
#              says it is ready, for what it starts last to settle).
#   DISK       a raw disk image, attached as a virtio block device -
#              DISK_DEVICE's model, virtio-blk-pci if not given (a
#              modern-only one: "virtio-blk-pci,disable-legacy=on")
#   READY_SECONDS  how long the serial line may be silent before the
#              keyboard's driver is ready (default 5); past it nothing is
#              typed. More for a machine that stands still on purpose
#              (hang-test.sh).
#   SMP        how many CPUs the machine has (default 4)
#   TAAJ_VCONSOLE  0: no virtio console - the log on COM1 alone, as before
#              K280 (for a comparison). Otherwise the machine has one, and
#              COM1 and the console both append to LOG (two QEMU character
#              devices on the one file, each write whole): the kernel's
#              early lines and a stop's on COM1, logd's batches on the
#              console, in the order they were written. (Not one device
#              multiplexed: a multiplexer takes Ctrl+A for itself, and on
#              AArch64 the tests type into the serial port.) The console
#              is the last device on the command line, so every other
#              keeps its PCI address.
#   SLOTS      how many host CPUs the boot keeps busy (default: SMP). A
#              boot that reads a lot from its disk asks for one more:
#              QEMU does the disk's work in a thread of its own, and a
#              disk driver kept waiting is stopped by init's watchdog

set -u

# Boots are timed, so no more of them may run at once than the host has
# CPUs for: wait for a slot first (boot-slots.sh, which then runs this
# script again). One slot for each CPU of the machine, unless SLOTS says.
# A wait is "~" or "~~". Any longer run was pressed as a key of no name and
# waited for nothing: hibernate-test.sh's "~~~~~~" passed only while the
# host was quick (j95-flaky-2).
case "${KEYS:-}" in *"~~~"*) echo "qemu-boot: KEYS has a wait longer than \"~~\" - there is none" >&2; exit 2 ;; esac

if [ -z "${TAAJ_BOOT_HELD:-}" ]; then
    exec "$(dirname "$0")/boot-slots.sh" "${SLOTS:-${SMP:-4}}" "$0" "$@"
fi

ISO=$1
LOG=$2
LIMIT=${3:-20}
KEYS=${KEYS:-}
DISK=${DISK:-}
# The test disks: cache=unsafe. The machine still sees a disk with a
# write cache and still flushes it at every commit, but QEMU no longer
# turns each flush into an fsync of the image on the host. A test's image
# need not survive the host crashing, and with a dozen boots writing at
# once an fsync could take over 2 s - long enough for init to stop the
# disk driver as hung, mid-test (journal entry 117).
DISK_ARGS=
if [ -n "$DISK" ]; then
    DISK_ARGS="-drive file=$DISK,format=raw,if=none,cache=unsafe,id=disk0 -device ${DISK_DEVICE:-virtio-blk-pci},drive=disk0"
fi
# (Only drives with a file: an empty CD drive refuses a cache mode.)
QEMU_ARGS=$(printf '%s' "${QEMU_ARGS:-}" | awk '{ for (i = 1; i <= NF; i++) if ($i ~ /if=none/ && $i ~ /file=/ && $i !~ /cache=/) $i = $i ",cache=unsafe"; print }')

# The screen's size. Since entry 227 the BIOS loader takes the size the
# screen says is its own (its EDID, K39), and QEMU's screen says
# 1280x800; the tests' clicks and windows are worked out for 1024x768,
# what the loader always took before. So a BIOS boot's screen says
# 1024x768 - the loader's choice is still made, from the EDID, on every
# boot. A test that brings its own screen (-vga), or UEFI (-bios: OVMF
# chose 1280x800 from the EDID all along), is left as it is.
SCREEN_ARGS=
case " ${QEMU_ARGS:-} " in
    *" -vga "* | *" -bios "*) ;;
    # (QEMU's own screen, told its size: it stays where it is, 00:02.0.
    # Named with -vga std: told its size without it, QEMU's BIOS gave
    # the loader no mode it took, and the boot had no framebuffer.)
    *) SCREEN_ARGS="-vga std -global VGA.xres=1024 -global VGA.yres=768" ;;
esac

FINISHED="\[kernel\] idle|KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED"
# FINISHED_ONLY: wait for this instead (a boot that goes idle and then
# does something more).
FINISHED=${FINISHED_ONLY:-$FINISHED}
MONITOR="$LOG.monitor"
QMP="$LOG.qmp"

start_qemu() {
    rm -f "$LOG" "$LOG.ppm" "$LOG.hang.ppm" "$LOG.qemu" "$LOG.cpus" "$LOG.stall" "$LOG.starve" "$LOG.asked" "$MONITOR" "$QMP"
    : > "$LOG"
    # TAAJ_ACCEL: kvm or tcg, worked out by TheTaaJ's Makefile (KVM when
    # /dev/kvm can be opened); emulated when this script runs on its own.
    if [ "$ISO" = none ]; then
        CD_ARGS=""
    else
        CD_ARGS="-cdrom $ISO -boot d"
    fi
    # The log (K280): COM1 and, unless TAAJ_VCONSOLE=0, a virtio console
    # (logd writes the log there once vconsole is ready: a batch of lines
    # a VM exit, where COM1 costs one a byte) - both into LOG. A test's own
    # `-serial` in QEMU_ARGS is still the second port, COM2.
    if [ "${TAAJ_VCONSOLE:-1}" = 0 ]; then
        LOG_ARGS="-serial file:$LOG"
        CONSOLE_ARGS=""
    else
        LOG_ARGS="-chardev file,id=com1,path=$LOG,append=on -serial chardev:com1"
        # Every device named (id=): one without a name takes a slot in
        # QEMU's /machine/peripheral-anon/device[N], and the virtconsole
        # did, so usb-test's hot boot unplugged it in the keyboard's place
        # (device[1]) and never saw the keyboard go (full-1219's
        # usb64-test, TheJat-WSL's mail 288).
        # VCONSOLE_PROPS: more of the device's properties, after a comma
        # (iommu-test.sh's ",disable-legacy=on,iommu_platform=on": its
        # DMA through the IOMMU, k221-rest-2).
        CONSOLE_ARGS="-chardev file,id=vcon,path=$LOG,append=on -device virtio-serial-pci,id=vserial${VCONSOLE_PROPS:-} -device virtconsole,chardev=vcon,bus=vserial.0,id=vconsole0"
    fi
    qemu-system-x86_64 -accel "${TAAJ_ACCEL:-tcg}" -m "${MEMORY:-512M}" $CD_ARGS \
        -smp "${SMP:-4}" -display none -no-reboot $LOG_ARGS \
        -monitor "unix:$MONITOR,server,nowait" -qmp "unix:$QMP,server,nowait" \
        -d cpu_reset -D "$LOG.qemu" ${TAAJ_CPU:+-cpu $TAAJ_CPU} $SCREEN_ARGS $DISK_ARGS ${QEMU_ARGS:-} $CONSOLE_ARGS &
    qemu=$!
}

# Where each CPU is, in $LOG.cpus, for a machine that stopped answering:
# a CPU spinning on a lock, halted, or in a program. Twice, a second
# apart - a CPU at the same place both times is stuck there.
# (devices-irq-dma's bug 3 left nothing else to go by.)
cpus_now() {
    for n in 1 2; do
        echo "info registers -a" | nc -U -N "$MONITOR" | grep -aE '^(CPU#|RIP=|RSP=|CS =)' >> "$LOG.cpus"
        echo "--" >> "$LOG.cpus"
        sleep 1
    done
    # K?-cat-stall: more than where each CPU is (no stall had left
    # any of it yet). All of it in $LOG.stall, the log untouched:
    # - every register of every CPU - RFLAGS says whether it
    #   takes interrupts, CR3 whose memory it is in;
    # - the interrupt controllers: the PIC and each CPU's local
    #   APIC (a request waiting, or masked: COM1's IRQ 4, a
    #   cross-CPU interrupt), and how many of each came;
    # - the kernel's own state dump (K222, Ctrl+Alt+SysRq, once
    #   debug-1 is in): every CPU's backtrace and every thread's
    #   state, if the keyboard's driver can still run;
    # - if no dump came, an NMI, which debug-1's kernel answers
    #   with the same dump from every CPU - one the keyboard
    #   cannot reach (a CPU stuck with interrupts off).
    # The test has failed already; none of this changes its result.
    {
        echo "== info registers -a"
        echo "info registers -a" | nc -U -N "$MONITOR"
        echo "== info pic"
        echo "info pic" | nc -U -N "$MONITOR"
        echo "== info irq"
        echo "info irq" | nc -U -N "$MONITOR"
        n=0
        while [ $n -lt "${SMP:-4}" ]; do
            echo "== info lapic (CPU $n)"
            printf 'cpu %d\ninfo lapic\n' $n | nc -U -N "$MONITOR"
            n=$((n + 1))
        done
    } > "$LOG.stall" 2>&1
    dumps=$(grep -ac '^\[dump\] done' "$LOG")
    keys=$(grep -ac 'Ctrl+Alt+SysRq: the kernel' "$LOG")
    press ctrl-alt-sysrq
    sleep 2
    # The keyboard's driver took the keys: the kernel is running and its
    # dump is on the way, only slow (a busy host) - waited for, up to 10 s
    # more, not cut short by the NMI. An NMI outside a dump is claimed by
    # nobody and stops the kernel (idt.rs: a CPU exception), so it is
    # only for a machine that did not answer the keys at all.
    if [ "$(grep -ac 'Ctrl+Alt+SysRq: the kernel' "$LOG")" -gt "$keys" ]; then
        n=100
        while [ "$(grep -ac '^\[dump\] done' "$LOG")" -le "$dumps" ] && [ $n -gt 0 ]; do
            sleep 0.1
            n=$((n - 1))
        done
    fi
    if [ "$(grep -ac '^\[dump\] done' "$LOG")" -le "$dumps" ]; then
        echo "nmi" | nc -U -N "$MONITOR" > /dev/null
        sleep 2
    fi
    echo "qemu-boot: more on the stall in $LOG.stall, and any [dump] lines in $LOG" >&2
}

# True if QEMU has gone and the kernel never ran: not a byte on the
# serial line, and the boot CPU reset only the two times every start
# has (power-on, and the firmware's own reset). With several CPUs QEMU
# now and then ends like this while the firmware is starting them -
# before the loader, let alone the kernel. That is not a result about
# the kernel, so such a start is done again. A kernel that resets the
# machine before its first word resets the boot CPU a third time, and
# is NOT retried.
died_in_firmware() {
    kill -0 $qemu 2>/dev/null && return 1
    [ -s "$LOG" ] && return 1
    [ "$(grep -c "CPU Reset (CPU 0)" "$LOG.qemu" 2>/dev/null)" -le 2 ]
}

start_qemu

# Types one key, by the monitor's name for it ("h", "shift-h", "ret"):
# its downs and ups in ONE QMP `input-send-event`, so QEMU queues them
# together. The monitor's `sendkey` sent the down at once and the up
# from a timer 100 ms later; under `make test64`'s load that timer ran
# more than the repeat delay (500 ms) late, and the machine, seeing a
# key held, repeated it - "withh" (K?-repeat-under-load, journal entry
# 250). A key QMP does not know by that name is sent with `sendkey`
# after all. Holding a key on purpose stays `!sendkey,KEY,MS`.
press() {
    downs="" ups=""
    for name in $(echo "$1" | tr '-' ' '); do
        event() { printf '{"type":"key","data":{"down":%s,"key":{"type":"qcode","data":"%s"}}}' "$1" "$name"; }
        downs="$downs${downs:+,}$(event true)"
        ups="$(event false)${ups:+,}$ups"
    done
    said=$(printf '{"execute":"qmp_capabilities"}\n{"execute":"input-send-event","arguments":{"events":[%s,%s]}}\n' "$downs" "$ups" \
        | nc -U -N "$QMP" 2>/dev/null)
    case $said in
        *'"error"'*|'') echo "sendkey $1" | nc -U -N "$MONITOR" > /dev/null ;;
    esac
}

# Silence judged in the guest's time, not only the host's (gui64-stall-1).
# A wait that runs out on a busy host may have been a machine that was
# not run, not one that stopped: with a dozen boots on the host, a vCPU
# waits for a host CPU, and a wall-clock timeout calls that a hang - and
# the stall path's NMI then stopped a healthy kernel in its self-tests
# (TheJat-WSL's stack-g7-1, mail 468). Each QEMU thread's run_delay
# (/proc/PID/task/TID/schedstat, the second field: nanoseconds it was
# ready to run and waited for a CPU) says how long it was kept waiting.
# `starve_mark` notes them now; `starved SECONDS` is true if, since the
# mark, one of QEMU's threads waited for the host for more than a
# quarter of those SECONDS - then the wait is given again (twice at
# most, `starve_left`), and said. A machine that is truly stuck spins
# (it gets the CPU: little waiting) or halts (it asks for none): neither
# is starved, so a real hang is still called one after SECONDS.
starve_mark() {
    for task in /proc/$qemu/task/*; do
        echo "${task##*/} $(cut -d' ' -f2 "$task/schedstat" 2>/dev/null)"
    done > "$LOG.starve" 2>/dev/null
}
starved() {
    [ "$starve_left" -gt 0 ] || return 1
    waited=$(for task in /proc/$qemu/task/*; do
        echo "${task##*/} $(cut -d' ' -f2 "$task/schedstat" 2>/dev/null)"
    done 2>/dev/null | awk 'NR == FNR { before[$1] = $2; next } ($1 in before) && $2 - before[$1] > most { most = $2 - before[$1] } END { printf "%d", most / 1000000 }' "$LOG.starve" -)
    if [ "${waited:-0}" -gt $(($1 * 250)) ]; then
        starve_left=$((starve_left - 1))
        echo "qemu-boot: note: ${1}s waited, but QEMU was kept waiting for the host's CPUs ${waited} ms of it - a busy host, not a stopped machine: waiting again" >&2
        starve_mark
        return 0
    fi
    return 1
}
starve_left=2

# Polls ten times a second until `pattern` appears in the log (true) or
# the time runs out (false): for at most `ticks` tenths of a second
# of SILENCE: the count starts again whenever the log grows. A kernel that
# hangs prints nothing more and is stopped after SECONDS, as the usage
# says; a slow one that is still printing is not. Counting the time from
# the start instead, as this once did, stopped healthy boots under the
# load of test64's own parallel parts (journal entry 105).
#
# Before the kernel's first byte there is nothing to count: the firmware
# and the BIOS loader write nothing on the serial line, and emulated they
# take most of a boot - 14 s of 18 on an idle host, up to 64 s on a busy
# one (measured on MaK). That part gets FIRMWARE_SECONDS (default 90).
wait_for() {
    pattern=$1
    ticks=$2
    left=$ticks
    firmware=$(( ${FIRMWARE_SECONDS:-90} * 10 ))
    size=0
    starve_mark
    while { [ "$left" -gt 0 ] || { starved $((ticks / 10)) && left=$ticks; }; } && [ "$firmware" -gt 0 ]; do
        grep -qE "$pattern" "$LOG" && return 0
        kill -0 $qemu 2>/dev/null || return 1   # QEMU quit (a triple fault resets; -no-reboot quits)
        now=$(wc -c < "$LOG" 2>/dev/null || echo 0)
        if [ "$now" -eq 0 ]; then
            firmware=$((firmware - 1))           # still in the firmware or the loader
        else
            if [ "$now" != "$size" ]; then
                size=$now
                left=$ticks
                starve_mark
            fi
            left=$((left - 1))
        fi
        sleep 0.1
    done
    return 1
}

wait_for "$FINISHED" $((LIMIT * 10))
finished=$?
attempt=1
while [ $finished -ne 0 ] && [ $attempt -lt 3 ] && died_in_firmware; do
    echo "qemu-boot: QEMU ended in the firmware, before the kernel ran - starting it again" >&2
    wait $qemu 2>/dev/null
    attempt=$((attempt + 1))
    start_qemu
    wait_for "$FINISHED" $((LIMIT * 10))
    finished=$?
done

if [ $finished -eq 0 ]; then
    # The driver is a process that starts after the kernel goes idle, and
    # it flushes the controller as it sets it up: type only once it is
    # ready, or the first keys are lost.
    if [ -n "$KEYS" ] && grep -q "\[kernel\] idle" "$LOG" && wait_for "\[kbd\] PS/2 keyboard ready" $(( ${READY_SECONDS:-5} * 10 )); then
        # One key at a time, with a pause: a real typist, not a burst.
        ready="\[kbd\] PS/2 keyboard ready"
        # What the waits below compare with is counted *before* a key is
        # sent, not when the wait begins: a driver that crashes at F12 is
        # back within the 50 ms after it under KVM, and a line can have run
        # by then too. Counted afterwards, the new line is already there,
        # and the wait is for one more that never comes - 90 s at "/", 10
        # at "~", every boot (journal entry 109).
        ready_before=0
        ran_before=0
        started_before=0
        # For each Enter, what the shell logs once it has run that line
        # (typed_line.py; empty if its keys are not plain text).
        python3 "$(dirname "$0")/typed_line.py" $KEYS > "$LOG.lines"
        entered=0
        mark=0
        last=
        last_before=0
        # The line just entered has run: its own "[shell] ran" line if its
        # text is known, else one "ran" more than at its Enter. Waits up to
        # $1 tenths of a second; fails if it ran out.
        has_run() {
            ticks=$1
            # A line that ends the machine (poweroff, reboot) has run when
            # QEMU is gone: the shell's "ran" line never comes. Waited for
            # as the others were, it cost every such boot test 10 s and a
            # false "did not run" (and nc's complaints at a monitor that
            # was no longer there).
            if [ -n "$last" ]; then
                while [ "$(grep -acF -- "$last" "$LOG")" -le "$last_before" ] && [ $ticks -gt 0 ] && kill -0 $qemu 2>/dev/null; do
                    sleep 0.1
                    ticks=$((ticks - 1))
                done
            else
                while [ "$(grep -c '\[shell\] ran' "$LOG")" -le "$ran_before" ] && [ $ticks -gt 0 ] && kill -0 $qemu 2>/dev/null; do
                    sleep 0.1
                    ticks=$((ticks - 1))
                done
            fi
            [ $ticks -gt 0 ]
        }
        for key in $KEYS; do
            if [ "$key" = "/" ]; then
                # Wait for one more "ready" line than there was before the
                # last key. A new driver after a crash comes in a second or
                # two; after a reboot the firmware and the loader run again
                # first, printing nothing - FIRMWARE_SECONDS, as for the
                # first boot (journal entry 105).
                ticks=$(( ${FIRMWARE_SECONDS:-90} * 10 ))
                while [ "$(grep -c "$ready" "$LOG")" -le "$ready_before" ] && [ $ticks -gt 0 ]; do
                    sleep 0.1
                    ticks=$((ticks - 1))
                done
                continue
            fi
            if [ "$key" = "~" ] || [ "$key" = "~~" ]; then
                # Wait until the line just entered has run. (Not "every line
                # entered so far": a line typed to a program that reads it is
                # not the shell's, so that count is never reached.) "~~" is
                # for a line that is meant to take a while.
                if [ "$key" = "~~" ]; then has_run 900; else has_run 100; fi
                continue
            fi
            case $key in
                pause)
                    sleep 1
                    continue
                    ;;
                asleep)
                    ticks=300
                    until echo "info status" | nc -U -N "$MONITOR" 2>/dev/null | grep -q suspended || [ $ticks -le 0 ]; do
                        sleep 0.1
                        ticks=$((ticks - 1))
                    done
                    if [ $ticks -gt 0 ]; then sleep 3; else echo "qemu-boot: the machine never went to sleep" >&2; fi
                    continue
                    ;;
                see:*|see~~:*)
                    # see~~: ninety seconds - for something that takes a
                    # while, as K117's fonts read from the disk under TCG
                    # while test64's other boots run.
                    if [ "${key#see~~:}" != "$key" ]; then want=${key#see~~:}; ticks=900; else want=${key#see:}; ticks=100; fi
                    want=$(echo "$want" | tr ',' ' ')
                    until grep -aqF -- "$want" "$LOG" || [ $ticks -le 0 ]; do
                        sleep 0.1
                        ticks=$((ticks - 1))
                    done
                    [ $ticks -gt 0 ] || echo "qemu-boot: never saw \"$want\"" >&2
                    continue
                    ;;
                ask:*)
                    echo "${key#ask:}" | tr ',+' ' ,' | nc -U -N "$MONITOR" >> "$LOG.asked"
                    continue
                    ;;
                hold:*|letgo:*)
                    # A key's down alone, or its up alone (K285,
                    # small-display-1): one QMP event, so a key can be
                    # held across a driver's restart - `sendkey`'s hold
                    # sends the up itself when its time is up.
                    if [ "${key#hold:}" != "$key" ]; then name=${key#hold:}; down=true; else name=${key#letgo:}; down=false; fi
                    said=$(printf '{"execute":"qmp_capabilities"}\n{"execute":"input-send-event","arguments":{"events":[{"type":"key","data":{"down":%s,"key":{"type":"qcode","data":"%s"}}}]}}\n' "$down" "$name" \
                        | nc -U -N "$QMP" 2>/dev/null)
                    case $said in
                        *'"error"'*|'') echo "qemu-boot: QMP did not take $key" >&2 ;;
                    esac
                    sleep 0.2
                    continue
                    ;;
                digits:*)
                    # The first TEXT after the last key, and the digits
                    # right after it (awk: TEXT taken as it is).
                    want=$(echo "${key#digits:}" | tr ',' ' ')
                    ticks=900
                    typed=
                    until typed=$(tail -c +$((mark + 1)) "$LOG" | tr -d '\r' | WANT="$want" awk '{ at = index($0, ENVIRON["WANT"]); if (at) { rest = substr($0, at + length(ENVIRON["WANT"])); if (match(rest, /^[0-9]+/)) { print substr(rest, 1, RLENGTH); exit } } }') && [ -n "$typed" ] || [ $ticks -le 0 ]; do
                        sleep 0.1
                        ticks=$((ticks - 1))
                    done
                    if [ -z "$typed" ]; then
                        echo "qemu-boot: never saw \"$want\" and digits after the last key" >&2
                        continue
                    fi
                    mark=$(stat -c %s "$LOG" 2>/dev/null || echo 0)
                    for digit in $(echo "$typed" | sed 's/./& /g'); do
                        press "$digit"
                        sleep 0.05
                    done
                    continue
                    ;;
                next:*|next~~:*)
                    if [ "${key#next~~:}" != "$key" ]; then want=${key#next~~:}; ticks=900; else want=${key#next:}; ticks=100; fi
                    want=$(echo "$want" | tr ',' ' ')
                    until tail -c +$((mark + 1)) "$LOG" | grep -aqF -- "$want" || [ $ticks -le 0 ]; do
                        sleep 0.1
                        ticks=$((ticks - 1))
                    done
                    if [ $ticks -le 0 ]; then
                        echo "qemu-boot: never saw \"$want\" after the last key" >&2
                        # Said, but before that key was sent: the wait came
                        # too late, not the program (gui64-stall-1: the menu
                        # starts its program at the press, and counter's
                        # window opened before the release was sent).
                        head -c "$mark" "$LOG" | grep -aqF -- "$want" &&
                            echo "qemu-boot: \"$want\" was in the log before the last key (at byte $mark): the step waits after the wrong key" >&2
                    fi
                    continue
                    ;;
                !*)
                    mark=$(stat -c %s "$LOG" 2>/dev/null || echo 0)
                    # Not a key: a command for the monitor. A pause after
                    # it, so the mouse's packet is read before the next.
                    echo "${key#!}" | tr ',+' ' ,' | nc -U -N "$MONITOR" > /dev/null
                    sleep 0.2
                    # A key held on purpose (sendkey,KEY,MS): its up waits in
                    # QEMU's queue behind the hold, and `press` does not
                    # queue - a key typed now would come during the hold.
                    case $key in
                        '!sendkey,'*,*) sleep "$(echo "${key##*,}" | awk '{ print $1 / 1000 }')" ;;
                    esac
                    continue
                    ;;
            esac
            # The screen off (K244: nothing typed for 10 minutes, as in a
            # long build): the first key only wakes it and is not typed -
            # user-build-test's "echo" came as "cho" (m4-all-1's night
            # test). A lone Shift wakes it first, then the key is typed.
            off=$(grep -ac '^\[display\] the screen is off' "$LOG")
            if [ "$off" -gt "$(grep -ac '\[display\] the screen is on again' "$LOG")" ]; then
                press shift
                ticks=50
                until [ "$(grep -ac '\[display\] the screen is on again' "$LOG")" -ge "$off" ] || [ $ticks -le 0 ]; do
                    sleep 0.1
                    ticks=$((ticks - 1))
                done
            fi
            ready_before=$(grep -c "$ready" "$LOG")
            mark=$(stat -c %s "$LOG" 2>/dev/null || echo 0)
            if [ "$key" = "ctrl-c" ]; then
                # Ctrl+C is pressed at something seen to be running: a
                # program started since the last Enter, then a moment for it
                # to say its first line. Sent sooner, under load, it reached
                # the shell before cat had started, and stopped nothing
                # (journal entry 117).
                ticks=100
                while [ "$(grep -ac 'for the shell' "$LOG")" -le "$started_before" ] && [ $ticks -gt 0 ]; do
                    sleep 0.1
                    ticks=$((ticks - 1))
                done
                sleep 0.3
            fi
            if [ "$key" = "ret" ]; then
                ran_before=$(grep -c '\[shell\] ran' "$LOG")
                started_before=$(grep -ac 'for the shell' "$LOG")
                entered=$((entered + 1))
                last=$(sed -n "${entered}p" "$LOG.lines")
                last_before=0
                [ -z "$last" ] || last_before=$(grep -acF -- "$last" "$LOG")
            fi
            press "$key"
            sleep 0.05
        done
        # The power button last: the machine is to end itself, stopping its
        # services one by one - not to be ended 0.6 s after the press because
        # the last line typed had run before it (thermal64-test, j95-flaky-2:
        # ended on a busy host between two services). 60 s at most.
        if [ "${KEYS##* }" = "!system_powerdown" ]; then
            ticks=600
            while [ $ticks -gt 0 ] && kill -0 $qemu 2>/dev/null; do
                sleep 0.1
                ticks=$((ticks - 1))
            done
        fi
        # Wait until the last line typed has run. One typed to a program
        # (debug-test's `x 0 1`) never has a "ran" of its own: if the
        # shell has run any line since that Enter - the program's own,
        # ended - the machine answers, and is sent no report's keys and
        # NMI (the NMI's "CPU EXCEPTION" failed a debug64-test whose
        # every step had passed: night-b8, 2026-12-13).
        # (Given again while QEMU was kept waiting by a busy host:
        # `starved`.)
        starve_mark
        until has_run 100 || ! starved 10; do :; done
        if ! has_run 1 && [ "$(grep -c '\[shell\] ran' "$LOG")" -le "$ran_before" ]; then
            echo "qemu-boot: the last line typed did not run (each CPU's registers: $LOG.cpus)" >&2
            cpus_now
        fi
    elif [ -z "$KEYS" ] && grep -q "\[kernel\] idle" "$LOG" && grep -q "framebuffer: .*handed to init" "$LOG"; then
        # Nothing to type: the screen is taken once the shell is up and
        # the terminal has drawn its first lines. "[kernel] idle" comes
        # before init's services start, and the screenshot taken 0.3 s
        # after it, as it was, showed the terminal empty whenever the
        # services were slower than that: la57-64-test's BIOS boot (TCG,
        # QEMU's "max" CPU) on 2026-12-07, twice in a row - the shell's
        # "ready" 35 lines after the idle, 5 pixels of text on the screen.
        # The shell's line is written before the terminal draws, so the
        # screen is then looked at until it has text (check-screen.py's
        # own test of it), for up to 6 s; the last picture is the one
        # check-boot.sh judges.
        wait_for "\[shell\] ready" 300 || echo "qemu-boot: no \"[shell] ready\" after the kernel's idle" >&2
        tries=30
        while [ $tries -gt 0 ] && kill -0 $qemu 2>/dev/null; do
            echo "screendump $LOG.ppm" | nc -U -N "$MONITOR" > /dev/null
            sleep 0.2
            python3 -I "$(dirname "$0")/check-screen.py" "$LOG.ppm" > /dev/null 2>&1 && break
            tries=$((tries - 1))
        done
    fi
    sleep 0.3   # let the rest of a fault report reach the log
    # A picture of the screen, for check-boot.sh to look at - while
    # there is a machine to take it of (a poweroff ends QEMU).
    if kill -0 $qemu 2>/dev/null; then
        echo "screendump $LOG.ppm" | nc -U -N "$MONITOR" > /dev/null
    fi
    sleep 0.3
else
    if kill -0 $qemu 2>/dev/null; then
        if [ -s "$LOG" ]; then
            echo "qemu-boot: nothing new on the serial line for ${LIMIT}s, and no end - killed" >&2
        else
            echo "qemu-boot: not a byte on the serial line in ${FIRMWARE_SECONDS:-90}s (firmware or loader) - killed" >&2
        fi
        # What was on the screen: the BIOS loader reports only there.
        echo "screendump $LOG.hang.ppm" | nc -U -N "$MONITOR" > /dev/null
        # And where each CPU is: a boot that stopped between two lines of
        # its self-tests left nothing else to go by (packages64-test, the
        # night test of 2026-12-12).
        cpus_now
        sleep 0.3
    else
        # -no-reboot: a triple fault resets the CPU, and QEMU quits.
        # $LOG.qemu holds the CPU state at each reset (-d cpu_reset).
        echo "qemu-boot: QEMU quit before the kernel finished - a triple fault? (CPU state in $LOG.qemu)" >&2
    fi
fi

kill $qemu 2>/dev/null
wait $qemu 2>/dev/null
rm -f "$MONITOR" "$QMP"
exit 0
