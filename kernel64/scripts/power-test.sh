#!/bin/sh
# power-test.sh - `poweroff` and `reboot`: init stops the services, in
# order, and `power` switches the machine off or resets it - through
# ACPI's ports on a PC, through PSCI on AArch64.
#
#   usage: power-test.sh x86 ISO DISK LOG
#          power-test.sh aarch64 IMAGE LOG
#
# x86: five machines, booted at once.
#   pc-off      QEMU's PC (BIOS) with a virtio disk: a file is written,
#               then `poweroff`. QEMU must end by itself (QEMU's own
#               "terminating on signal" line is what the boot script's
#               kill leaves; a machine that switched off has none), and
#               the file must be on the disk, read by the host.
#   pc-reboot   `reboot`, with QEMU told to reset rather than quit on a
#               reset (-action reboot=reset): the kernel must start a
#               second time and get as far as the shell.
#   pc-none     no ACPI tables at all (acpi=off): the kernel hands no
#               power control on, `poweroff` says it cannot, and the
#               system goes on as before.
#   q35-off, q35-reboot   the q35 (UEFI firmware), whose FADT names a
#               reset register of its own.
# aarch64: two machines, `poweroff` and `reboot`, through PSCI.
#
# DISK is a test disk (make-test-disk); OVMF, in the environment, the
# UEFI firmware.

set -u
MODE=$1
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}

fail() {
    echo "FAIL: $1"
    exit 1
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

# text LOG: the log without the serial line's \r.
text() { tr -d '\r' < "$1"; }
has() { # has LOG PATTERN WHY
    text "$1" | grep -aEq "$2" || fail "$1: $3"
}
count() { # count LOG PATTERN: how many lines match
    text "$1" | grep -acE "$2"
}
# The services stopped in the reverse of their start order (K149): the
# input drivers and the shell, the file service after them, the disk
# driver right after it (if there is one), the registry last - and then
# power's line.
stopped_in_order() { # stopped_in_order LOG DRIVER
    order=$(text "$1" | grep -aE '^\[init\] stopped [a-z]+' | sed 's/^\[init\] stopped \([a-z]*\).*/\1/' | tr '\n' ' ')
    case "$order" in
        *"shell "*"fs ${2:+$2 }"*"registry ") ;;
        *) fail "$1: the services were not stopped the shell, then fs${2:+, then $2}, the registry last: $order" ;;
    esac
    text "$1" | grep -aE '^\[init\] stopped .*(did not)' && fail "$1: a service was not stopped cleanly"
    return 0
}

if [ "$MODE" = x86 ]; then
    ISO=$2
    DISK=$3
    LOG=$4
    OVMF=${OVMF:?the UEFI firmware}
    [ -f "$DISK" ] || fail "no test disk at $DISK"
    cp "$DISK" "$DISK.off" || fail "cannot copy the disk"
    # K13: QEMU's DSDT has no \_PTS; pc-off's firmware is given one (an
    # SSDT), which power must run with 5 before it switches off.
    FAKE_SSDT=${FAKE_SSDT:?the path of tools/fake-ssdt.py}
    python3 -I "$FAKE_SSDT" "$LOG.pts.aml" --pts 1 || fail "the \\_PTS SSDT could not be made"
    echo "Booting x86_64 six times to switch it off and reset it: a PC and a q35, a PC without ACPI, and a PC whose power button is pressed (logs: $LOG.*)..."
    boot() { # boot NAME LIMIT KEYS QEMU_ARGS [DISK]
        DISK=${5:-} KEYS="$3" QEMU_ARGS="$4" SMP=2 SLOTS=2 "$HERE/qemu-boot.sh" "$ISO" "$LOG.$1" "$2" 2> "$LOG.$1.err" > /dev/null
    }
    Q35="-machine q35 -bios $OVMF"
    # stop-1: init stops the shell with SIGTERM first; its trap saves a
    # file and ends it, before SIGKILL would.
    TERM_TRAP=$(python3 -I "$HERE/key-names.py" "trap 'write termsaved on-term; exit' TERM")
    # stop-2: a background job, which the shell asks to end with SIGTERM
    # when its trap exits - before init would kill it.
    # The history file put there first, as an earlier session would
    # have left it with a mistyped line, and `history -c` before the
    # rest: the file must be gone at once (shell-17).
    boot pc-off 60 "$(keys 'write /.sh_history typed-by-mistake') ret ~ $(keys 'history -c') ret ~ $(keys 'write saved before-off') ret ~ $TERM_TRAP ret ~ $(keys 'forever sleep &') ret ~ $(keys 'poweroff') ret" "-acpitable file=$LOG.pts.aml" "$DISK.off" &
    # "/": wait for the second boot's keyboard driver - the boot script
    # would otherwise end QEMU before the machine has started again. Then
    # the second boot's shell, which the check below asks for: it says
    # ready well after kbd - once settingsd has answered the terminal
    # (term-wait-1 waits up to 5 s) and the window's opening has played.
    # Ended 0.6 s after kbd's line, as it was, a boot whose settingsd took
    # 470 ms lost the shell's line (m5-boot-1, bug 15).
    boot pc-reboot 60 "$(keys 'reboot') ret / next:[shell],ready" "-action reboot=reset" &
    boot pc-none 40 "$(keys 'poweroff') ret ~ $(keys 'echo still here') ret ~" "-machine pc,acpi=off" &
    # K15: the power button, pressed through QEMU's monitor once power
    # has armed it - the PIIX4 raises the SCI, as a PC's button would.
    # And once the shell is there: pressed before it had started, its
    # SIGTERM found no handler yet (night-b19, on a fast boot).
    boot pc-button 60 "see:power,button:,armed see:[shell],ready !system_powerdown" "" &
    # The q35's AHCI controller has no disk: its driver ends at once, five
    # times, and init gives up on it (checked below). The shell is ready
    # before that - typed at once, under load, `poweroff` came first, the
    # services were stopped, and the give-up line never came: "ahci did
    # not give up" (the second night, entry 156). So: that line first.
    GAVE_UP="see:ahci,ended,(code,5),5,times,in,30,s,-,giving,up,on,it"
    boot q35-off 90 "$GAVE_UP $(keys 'poweroff') ret" "$Q35" &
    boot q35-reboot 120 "$GAVE_UP $(keys 'reboot') ret / next:[shell],ready" "$Q35 -action reboot=reset" &
    wait

    # The kernel's part: what it found, and handed on.
    for machine in pc-off pc-reboot pc-button; do
        has "$LOG.$machine" '^\[acpi\] power: PM1a control 0x604, reset 0xcf9 <- 0x6 \(the PC.s; the FADT names none\), DSDT [0-9]+ bytes at 0x[0-9a-f]+, [0-9]+ SSDTs, SCI on IRQ 9, PM1a events 0x600, GPE0 0x[0-9a-f]+ \([0-9]+ bytes\) - handed to init$' \
            "the kernel did not hand on the PC's PM1a control, the DSDT and 0xCF9"
    done
    for machine in q35-off q35-reboot; do
        has "$LOG.$machine" '^\[acpi\] power: PM1a control 0x604, reset 0xcf9 <- 0xf, DSDT [0-9]+ bytes at 0x[0-9a-f]+, [0-9]+ SSDTs, SCI on IRQ 9, PM1a events 0x600, GPE0 0x[0-9a-f]+ \([0-9]+ bytes\) - handed to init$' \
            "the kernel did not hand on the q35's PM1a control, the DSDT and the FADT's own reset register"
    done
    for machine in pc-off pc-reboot pc-button q35-off q35-reboot; do
        has "$LOG.$machine" '^\[init\] started: .* power; supervising$' "init did not start power"
        has "$LOG.$machine" '^\[power\] the power button: armed \(PM1 events at 0x600, the SCI\)$' "power did not arm the power button"
        has "$LOG.$machine" '^\[power\] ACPI: off is sleep type 0/0 \(\\_S5\); reset is 0x[6f] into port 0xcf9; ready$' \
            "power did not read \\_S5 from the DSDT"
        text "$LOG.$machine" | grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED|\[init\] could not' && fail "$LOG.$machine: something failed"
        # K280: logd kept the console to the end - nothing taken back.
        text "$LOG.$machine" | grep -aq '\[log\] the log service carried nothing for a second' && fail "$LOG.$machine: the console was taken back from logd"
    done
    # K13: \_S5 read by the AML interpreter agrees with the byte scan
    # (a disagreement would be said); pc-off's \_PTS(5) was run.
    for machine in pc-off pc-reboot pc-button q35-off q35-reboot; do
        text "$LOG.$machine" | grep -aE '^\[power\] \\_S[35]: |_PTS\(5\) failed' && fail "$LOG.$machine: the AML's \\_S5 or \\_PTS went wrong"
    done
    has "$LOG.pc-off" '^\[power\] switching off: \\_PTS\(5\) run$' "power did not run the firmware's \\_PTS(5) before switching off"

    # The q35's own AHCI controller has no disk, only the CD: its driver
    # gives up, and fs must not wait for it for ever - init closes the
    # disk's channels, and fs goes on with files in memory.
    for machine in q35-off q35-reboot; do
        has "$LOG.$machine" '^\[init\] ahci ended \(code 5\) 5 times in 30 s - giving up on it$' "ahci did not give up on a controller with no disk"
        # After each giving-up, the next thing fs says is that it goes on
        # with no disk - however many other services' lines come between
        # (night-c1: six, and a window of three missed it). tmp and mnt
        # are the fs program too, with no disk by design: their "ready:
        # files in memory" line, said as [fs], can land in between and is
        # skipped (k83-usb-two-1's power64: tmp's ready line came first
        # after a reboot, and the check failed with fs right).
        text "$LOG.$machine" | awk '
            /^\[init\] ahci ended .* giving up on it$/ { waiting = 1; gave++; next }
            waiting && /^\[fs\] ready: files in memory, / { next }
            waiting && /^\[fs\] / { if ($0 != "[fs] no disk (no disk (or its driver stopped)): files in memory only") bad = 1; waiting = 0; went++ }
            END { exit !(gave > 0 && went == gave && !bad) }' \
            || fail "$LOG.$machine: fs did not go on without the disk driver that gave up"
    done

    # Off: the services stopped, then S5, and QEMU ended by itself.
    # K15: the button, told to init, and then as `poweroff`.
    has "$LOG.pc-button" '^\[power\] the power button was pressed - telling init$' "power did not see the button pressed"
    has "$LOG.pc-button" '^\[init\] the power button was pressed: switching off$' "init did not switch off for the button"
    for machine in pc-off pc-button q35-off; do
        has "$LOG.$machine" '^\[init\] switching off: stopping the services$' "init did not stop the services"
        stopped_in_order "$LOG.$machine" "$([ $machine = pc-off ] && echo blk)"
        [ "$(text "$LOG.$machine" | grep -av '^$' | tail -1)" = "[power] switching off: sleep type 0/0 into PM1 control (ACPI S5)" ] \
            || fail "$LOG.$machine: the last line is not power's switching off"
        grep -q "terminating on signal" "$LOG.$machine.err" && fail "$LOG.$machine: QEMU was still running - the machine did not switch off"
    done
    [ "$("$TFSTOOL" get "$DISK.off" saved 2>&1)" = "before-off" ] || fail "pc-off: the file written before poweroff is not on the disk"
    # stop-1: the shell's TERM trap ran in init's grace, and its file is there.
    has "$LOG.pc-off" '^\[init\] shell ended on SIGTERM, in [0-9]+ ms$' "pc-off: the shell did not end on init's SIGTERM (stop-1)"
    [ "$("$TFSTOOL" get "$DISK.off" termsaved 2>&1)" = "on-term" ] || fail "pc-off: the file the shell's TERM trap wrote is not on the disk (stop-1)"
    # stop-2: the trap's exit ended the first terminal's shell too, and
    # its background job was asked to end with SIGTERM - and did.
    has "$LOG.pc-off" '^\[shell\] the session ends: SIGTERM to 1 programs it started, 0 still running after [0-9]+ ms and killed' "pc-off: the shell did not pass SIGTERM on to its background job (stop-2)"
    has "$LOG.pc-off" '^\[process\] [0-9]+ .forever. ended by signal 15 \(SIGTERM\)' "pc-off: the background job did not end on SIGTERM (stop-2)"
    # stop-2: with no trap, the shell idle at its prompt catches SIGTERM
    # all the same, and ends its session itself.
    has "$LOG.pc-button" '^\[shell\] SIGTERM: the session ends$' "pc-button: the shell did not end its session on SIGTERM (stop-2)"
    has "$LOG.pc-button" '^\[init\] shell ended on SIGTERM, in [0-9]+ ms$' "pc-button: the shell did not end on init's SIGTERM (stop-2)"
    # J83: `poweroff` keeps the lines typed - the shell's history file,
    # written before init is asked - with the line before it.
    "$TFSTOOL" get "$DISK.off" .sh_history 2>/dev/null | grep -qx 'write saved before-off' \
        || fail "pc-off: the shell's history (.sh_history) does not have the line typed before poweroff"
    # shell-17: `history -c` removed the file at once - not left for
    # poweroff's save, which then wrote only the lines typed after it.
    has "$LOG.pc-off" '^history: forgotten, and the file removed$' "pc-off: history -c did not remove the history file (shell-17)"
    "$TFSTOOL" get "$DISK.off" .sh_history 2>/dev/null | grep -aq 'typed-by-mistake' \
        && fail "pc-off: the line cleared by history -c is still in .sh_history (shell-17)"
    "$TFSTOOL" get "$DISK.off" .sh_history 2>/dev/null | grep -aq '^history -c$' \
        && fail "pc-off: history -c itself was kept in .sh_history (shell-17)"
    # K8: before blk was stopped, init asked it to shut the disk down -
    # for virtio, a flush.
    has "$LOG.pc-off" '^\[init\] the disk: shut down$' "init did not have the disk shut down before stopping its driver"

    # Reset: the services stopped, the reset written, and a second boot.
    for machine in pc-reboot q35-reboot; do
        has "$LOG.$machine" '^\[init\] resetting: stopping the services$' "init did not stop the services"
        has "$LOG.$machine" '^\[power\] resetting: 0x[6f] into port 0xcf9$' "power did not reset"
        [ "$(count "$LOG.$machine" '^Hello from TheTaaJ!')" = 2 ] || fail "$LOG.$machine: the kernel did not start a second time"
        [ "$(count "$LOG.$machine" '^\[shell\] ready')" = 2 ] || fail "$LOG.$machine: the second boot did not get as far as the shell"
    done

    # No ACPI: no power control, refused, and nothing stopped.
    has "$LOG.pc-none" '^\[acpi\] power: .* - no power control$' "the kernel did not say there is no power control"
    has "$LOG.pc-none" '^error: this machine cannot be switched off or reset from here$' "poweroff was not refused"
    has "$LOG.pc-none" '^still here$' "the shell did not go on after the refusal"
    text "$LOG.pc-none" | grep -aq '^\[init\] stopped' && fail "pc-none: services were stopped although nothing could switch off"
    echo "poweroff and reboot worked on a PC and a q35: the services stopped in order (shell, fs, disk driver, registry), S5 from \\_S5 switched the machine off with the file written before it on the disk, the reset register reset it, a PC without ACPI refused, and the power button switched a PC off"
else
    IMAGE=$2
    LOG=$3
    echo "Booting AArch64 twice to switch it off and reset it, through PSCI (logs: $LOG.*)..."
    # "/" waits for a new serial driver (ten seconds at most): the boot
    # script ends QEMU as soon as the keys are typed, which would be
    # before the machine has switched off - or started again.
    KEYS="$(keys 'poweroff') ret /" SLOTS=2 QEMU_ARGS="-smp 2" "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG.off" 40 > /dev/null 2>&1 &
    KEYS="$(keys 'reboot') ret see~~:[kernel],idle" SLOTS=2 QEMU_ARGS="-smp 2 -action reboot=reset" "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG.reboot" 60 > /dev/null 2>&1 &
    wait
    for machine in off reboot; do
        has "$LOG.$machine" '^\[psci\] power: SYSTEM_OFF and SYSTEM_RESET - handed to init$' "the kernel did not hand on a power handle"
        # power's line anywhere on a line (test-robust-1): it comes as the
        # shell starts, and can land in its prompt or the keys typed
        # ("tp[power] PSCI: ...", an AArch64 http log).
        has "$LOG.$machine" '\[power\] PSCI: SYSTEM_OFF and SYSTEM_RESET; ready$' "power did not start"
        stopped_in_order "$LOG.$machine" ""
        text "$LOG.$machine" | grep -aEq 'KERNEL PANIC|CPU EXCEPTION|\[init\] could not|firmware refused' && fail "$LOG.$machine: something failed"
    done
    [ "$(text "$LOG.off" | grep -av '^$' | tail -1)" = "[psci] SYSTEM_OFF" ] || fail "$LOG.off: the last line is not the kernel's SYSTEM_OFF"
    grep -q "terminating on signal" "$LOG.off.qemu" && fail "$LOG.off: QEMU was still running - the machine did not switch off"
    has "$LOG.reboot" '^\[psci\] SYSTEM_RESET$' "the kernel did not make the SYSTEM_RESET call"
    [ "$(count "$LOG.reboot" '^\[kernel\] idle')" = 2 ] || fail "$LOG.reboot: the kernel did not start a second time"
    echo "poweroff and reboot worked on AArch64: the services stopped in order, then PSCI's SYSTEM_OFF switched the machine off and SYSTEM_RESET started it again"
fi
