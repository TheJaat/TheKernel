//! `cpuoff=cycle` on the kernel's command line (k256-offline-1, for
//! `make cpuoff64-test`): a PC CPU switched off and started again three
//! times while the devices work, and what their interrupts did said.
//!
//! The test boots with the devices' MSI-X spread over the CPUs (K79:
//! entry n on CPU n), so CPU 1 is the home of some lines - virtio-net's
//! transmit, an NVMe queue - and types a load at the shell (pings, the
//! disk read and written). This thread waits until CPU 1's lines are
//! firing, then, three times: takes CPU 1 offline (its interrupts moved
//! away, then INIT), waits until its lines have fired again - on other
//! CPUs, since it is off - and brings it back (INIT, STARTUP), waiting
//! until it takes one of its lines' interrupts again and runs a thread.
//! The shell's load must end whole: every ping answered, every byte
//! read back - an interrupt lost would have stalled a queue.
//!
//! On AArch64 too (K79's move test, small-kernel-1): there CPU 1 goes off
//! by PSCI's CPU_OFF, its lines moved first - shared interrupts from the
//! v2m frame rerouted in the distributor, the ITS's LPIs moved to another
//! collection (MOVI, a SYNC for each redistributor) - and comes back by
//! CPU_ON, its lines home again. The PC's other check, a line left
//! pending on the CPU as it goes and sent on, is the PC's alone (its
//! local APIC holds what the GIC keeps in the distributor or the ITS).

use core::sync::atomic::{AtomicBool, Ordering};

use alloc::sync::Arc;

use crate::arch::platform::{DEVICE_TAKEN, LINE_TAKEN};
#[cfg(target_arch = "x86_64")]
use crate::arch::platform::{LEFT_LINE, LEFT_TAKEN_ON};
use crate::{interrupts, threads};

static ASKED: AtomicBool = AtomicBool::new(false);
#[cfg(target_arch = "x86_64")]
static SLEEP: AtomicBool = AtomicBool::new(false);

/// `cpuoff=cycle` was on the command line.
pub fn ask() {
    ASKED.store(true, Ordering::Relaxed);
}

/// `cpuoff=sleep`: CPU 1 switched off before a suspend to RAM, and
/// brought back after it - the sleep must not wake it (its park passes
/// it over, `hotplug::Cpus::to_park`), and it must start again after.
/// The PC's (AArch64 has no suspend to RAM yet).
#[cfg(target_arch = "x86_64")]
pub fn ask_sleep() {
    SLEEP.store(true, Ordering::Relaxed);
}

/// Started before init, if asked: the cycle, or the sleep's, in a
/// thread of its own.
pub fn start() {
    if ASKED.load(Ordering::Relaxed) {
        threads::spawn("cpuoff", cycle);
        return;
    }
    #[cfg(target_arch = "x86_64")]
    if SLEEP.load(Ordering::Relaxed) {
        threads::spawn("cpuoff", around_a_sleep);
    }
}

/// Whether a thread kept to `cpu` runs there within 10 s.
fn runs_on(cpu: usize) -> bool {
    let ran = Arc::new(AtomicBool::new(false));
    let id = {
        let ran = Arc::clone(&ran);
        threads::spawn("cpuoff here", move || {
            let end = interrupts::ticks() + 10 * interrupts::HZ;
            while crate::arch::cpu() != cpu && interrupts::ticks() < end {
                threads::sleep(1);
            }
            ran.store(crate::arch::cpu() == cpu, Ordering::SeqCst);
        })
    };
    threads::set_affinity(id, 1 << cpu);
    threads::join(id);
    ran.load(Ordering::SeqCst)
}

/// `cpuoff=sleep`: once the drivers have their lines, CPU 1 switched
/// off; then, after the next suspend to RAM, it must still be off, and
/// start again when brought back.
#[cfg(target_arch = "x86_64")]
fn around_a_sleep() {
    use crate::arch::suspend::SLEPT;
    use kernel64::hotplug::State;
    const CPU: usize = 1;
    if threads::cpus() <= CPU {
        kprintln!("[cpuoff] one CPU: nothing to switch off");
        return;
    }
    if !until(180, || homed(CPU).1 > 0) {
        kprintln!("[cpuoff] FAILED - no device line was made for CPU {CPU}");
        return;
    }
    threads::sleep(2 * interrupts::HZ);
    let slept = SLEPT.load(Ordering::Acquire);
    match threads::cpu_offline(CPU) {
        Ok(State::Off) => kprintln!("[cpuoff] CPU {CPU} switched off for a sleep"),
        other => return kprintln!("[cpuoff] FAILED - CPU {CPU} not switched off: {other:?}"),
    }
    if !until(300, || SLEPT.load(Ordering::Acquire) > slept) {
        kprintln!("[cpuoff] FAILED - no sleep came");
        return;
    }
    let still = threads::cpu_state(CPU);
    let back = threads::cpu_online(CPU);
    let ran = back && runs_on(CPU);
    let ok = still == State::Off && ran;
    kprintln!("[cpuoff] after the sleep: CPU {CPU} {still:?} (not woken by it); started again and ran a thread: {}", if ok { "yes" } else { "FAILED" });
}

/// The PC: the line left pending on CPU 1 as it went off - the CPU that
/// took it (not CPU 1), or Err if none did within 5 s. AArch64: nothing
/// is left pending on purpose (Ok(None)).
#[cfg(target_arch = "x86_64")]
fn left_pending() -> Result<Option<usize>, ()> {
    const CPU: usize = 1;
    let sent_on = until(5, || LEFT_TAKEN_ON.load(Ordering::Acquire) != 0);
    let sent_to = LEFT_TAKEN_ON.load(Ordering::Acquire).wrapping_sub(1);
    LEFT_LINE.store(0, Ordering::Release);
    if sent_on && sent_to != CPU { Ok(Some(sent_to)) } else { Err(()) }
}

#[cfg(not(target_arch = "x86_64"))]
fn left_pending() -> Result<Option<usize>, ()> {
    Ok(None)
}

/// The interrupts taken so far by the lines whose home is `cpu`, and how
/// many such lines there are.
fn homed(cpu: usize) -> (u64, usize) {
    (0..interrupts::DEVICE_LINES).filter(|&n| crate::arch::home_of_line(n) == Some(cpu)).fold((0, 0), |(sum, lines), n| (sum + LINE_TAKEN[n].load(Ordering::Relaxed), lines + 1))
}

/// Sleeps until `done`, or `seconds` pass: whether it was done.
fn until(seconds: u64, mut done: impl FnMut() -> bool) -> bool {
    let end = interrupts::ticks() + seconds * interrupts::HZ;
    while !done() {
        if interrupts::ticks() > end {
            return false;
        }
        threads::sleep(interrupts::HZ / 20);
    }
    true
}

fn cycle() {
    const CPU: usize = 1;
    const ROUNDS: usize = 3;
    if threads::cpus() <= CPU {
        kprintln!("[cpuoff] one CPU: nothing to switch off");
        return;
    }
    // The drivers started and the load on: CPU 1's lines firing.
    let begin = homed(CPU).0;
    if !until(180, || homed(CPU).1 > 0 && homed(CPU).0 >= begin + 3 && DEVICE_TAKEN[CPU].load(Ordering::Relaxed) > 0) {
        kprintln!("[cpuoff] FAILED - CPU {CPU}'s lines never fired ({} line(s) homed there)", homed(CPU).1);
        return;
    }
    // Each time, one of its lines left pending on it as it goes off:
    // to be sent on, not dropped (the PC's local APIC).
    #[cfg(target_arch = "x86_64")]
    crate::arch::smp::LEAVE_ONE_PENDING.store(true, Ordering::Relaxed);
    for round in 1..=ROUNDS {
        let state = match threads::cpu_offline(CPU) {
            Ok(state) => state,
            Err(why) => {
                kprintln!("[cpuoff] FAILED - CPU {CPU} not taken offline: {why:?}");
                return;
            }
        };
        let (lines_off, on_cpu_off) = (homed(CPU).0, DEVICE_TAKEN[CPU].load(Ordering::Relaxed));
        let left = left_pending();
        let fired = until(60, || homed(CPU).0 >= lines_off + 3);
        let taken_off = homed(CPU).0 - lines_off;
        let on_cpu = DEVICE_TAKEN[CPU].load(Ordering::Relaxed) - on_cpu_off;
        if !threads::cpu_online(CPU) {
            kprintln!("[cpuoff] FAILED - CPU {CPU} not brought back");
            return;
        }
        let back_at = DEVICE_TAKEN[CPU].load(Ordering::Relaxed);
        let took = until(60, || DEVICE_TAKEN[CPU].load(Ordering::Relaxed) > back_at);
        let ran = runs_on(CPU);
        let ok = state == kernel64::hotplug::State::Off && left.is_ok() && fired && on_cpu == 0 && took && ran;
        let left = match left {
            #[cfg(target_arch = "x86_64")]
            Ok(Some(cpu)) => alloc::format!("; the interrupt left pending on it taken on CPU {cpu}"),
            Ok(_) => alloc::string::String::new(),
            Err(()) => alloc::string::String::from("; the interrupt left pending on it LOST"),
        };
        kprintln!(
            "[cpuoff] round {round}: CPU {CPU} {state:?}{left}; while off its lines took {taken_off} interrupt(s), on other CPUs, {on_cpu} on it; back, it took {} and ran a thread: {}",
            if took { "its own again" } else { "none of its own" },
            if ok { "yes" } else { "FAILED" }
        );
        if !ok {
            return;
        }
        threads::sleep(interrupts::HZ / 2);
    }
    kprintln!("[cpuoff] done: CPU {CPU} switched off and started again {ROUNDS} times under load");
}
