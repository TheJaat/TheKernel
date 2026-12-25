//! The other CPUs (k172-4): started by `sigp`, each with a prefix area
//! of its own, then poked by emergency signals.
//!
//! An s390x CPU's lowcore is the 8 KiB its prefix register names: real
//! addresses 0-8 KiB are that CPU's own (prefixing), so the kernel's
//! tables, which map virtual 0 to real 0 (mmu.rs), show each CPU its own
//! lowcore there - the entries (traps.rs) need nothing per CPU. A CPU the
//! machine has configured waits stopped. The boot CPU, for each:
//!
//!   1. takes two frames, 8 KiB aligned, for its lowcore and fills it -
//!      the boot CPU's new PSWs, the kernel's number for the CPU, its
//!      stack for a stack that has run out, and what its first
//!      instructions load (`START_*`); its restart new PSW points at
//!      `secondary_start` below, with translation off;
//!   2. resets it (`sigp` initial CPU reset), sets its prefix (`sigp` set
//!      prefix) and restarts it (`sigp` restart): it loads the restart
//!      new PSW from its own lowcore;
//!   3. waits for it to say it arrived.
//!
//! The started CPU puts the kernel's restart PSW in place of the one
//! that started it (low-address protection is off until the next step),
//! loads control register 0 and the kernel's ASCE from its lowcore,
//! jumps to the kernel's address with translation on, on its own stack,
//! and calls `s390x_secondary_main`: the same count-together proof as
//! every CPU's and, once released, its clock comparator and the idle
//! loop.
//!
//! The I/O interruptions are every CPU's (k172-5): each lets their
//! subclass in (css.rs's `io_here`) as it starts, and from a poke once
//! the channel subsystem is set up. So is the SCLP's service signal,
//! the console's input (k172-6: sclp.rs's `service_here`, once the input
//! is wanted). A poke is an emergency signal (`sigp`), an
//! external interruption on the CPU poked.
//!
//! Offline (K256, k172-5), a CPU stops itself (`sigp` stop to its own
//! address) and the CPU taking it offline waits until `sigp` sense says
//! it is stopped. Brought back, it is started as the first time - reset,
//! prefix, restart, its restart new PSW pointing at `secondary_start`
//! again - and comes back (`come_back`): no counting, no waiting for the
//! release, its timer and I/O subclass set up again, its idle thread
//! from the top of the same stack.

use alloc::string::String;
use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use kernel64::memory::addr::{phys_to_virt, PhysAddr};
use kernel64::s390x::sigp::{self, Answer};
use kernel64::s390x::{lowcore, psw, LOWCORE_SIZE};
use kernel64::smp::{CpuSet, MAX_CPUS};
use kernel64::sync::SpinLock;

use super::{mmu, timer};
use crate::mm;

static STOPPING: AtomicBool = AtomicBool::new(false);
/// Each CPU's CPU address, by the kernel's number for it.
static ADDRESSES: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
/// How many CPUs besides the boot CPU woke.
static OTHERS: AtomicUsize = AtomicUsize::new(0);
/// The kernel's number of the CPU being started, once it has arrived.
static ARRIVED: AtomicUsize = AtomicUsize::new(0);
/// Set by `release`: the scheduler is ready for them.
static RELEASED: AtomicBool = AtomicBool::new(false);
/// How many of them have started their timers and begun to idle.
static IDLING: AtomicUsize = AtomicUsize::new(0);
/// Each CPU's prefix area (its lowcore's real address), by the kernel's
/// number for it: where its start again is written (k172-5).
static PREFIXES: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
/// Whether each CPU has arrived once: a second arrival is a start again.
static STARTED: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];
/// Set by a CPU started again once it is about to idle.
static BACK: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];
/// One start again at a time (each writes one CPU's lowcore and waits).
static STARTING_ONE: SpinLock<()> = SpinLock::new(());
/// How long a stopping CPU is waited for.
const STOP_TIMEOUT_US: u64 = 1_000_000;

/// How long a CPU is given to arrive: as RISC-V's, long, since a busy
/// host can stop a virtual CPU for a second or more.
const START_TIMEOUT_US: u64 = 5_000_000;
/// The highest CPU address looked at: QEMU numbers its CPUs from 0.
const ADDRESS_MAX: u16 = 255;

extern "C" {
    /// Below. Never called: its real address is in the restart PSW.
    fn secondary_start();
}

global_asm!(
    r#"
    .section .text
    .balign 8
    .global secondary_start
    // Translation off; the lowcore at real 0 is this CPU's own. First,
    // while low-address protection is off (control register 0 as the
    // reset left it), the kernel's restart PSW in place of this one.
secondary_start:
    mvc     {restart_new}(16), {start_restart}
    lctlg   %c0, %c0, {control0}
    lctlg   %c1, %c1, {asce}
    lctlg   %c7, %c7, {asce}
    lctlg   %c13, %c13, {asce}
    ptlb
    lg      %r15, {stack}
    larl    %r1, .Lsecondary_psw
    lpswe   0(%r1)

    .balign 8
.Lsecondary_psw:
    .quad   {kernel_psw}
    .quad   .Lsecondary_high

    // At the kernel's address, translation on.
.Lsecondary_high:
    aghi    %r15, -160
    xc      0(8,%r15), 0(%r15)
    lghi    %r11, 0
    brasl   %r14, s390x_secondary_main
    // Never returns; if it did, a disabled wait.
    larl    %r1, .Lsecondary_psw
    lpswe   0(%r1)
"#,
    restart_new = const lowcore::RESTART_NEW,
    start_restart = const lowcore::START_RESTART,
    control0 = const lowcore::START_CONTROL0,
    asce = const lowcore::START_ASCE,
    stack = const lowcore::START_STACK,
    kernel_psw = const psw::KERNEL,
);

/// This CPU's address (`stap`).
fn own_address() -> u16 {
    let mut address = 0u16;
    // SAFETY: stores two bytes in `address`.
    unsafe { asm!("stap 0({})", in(reg_addr) &raw mut address, options(nostack)) };
    address
}

/// Signals CPU `address` to do `order` with `parameter`.
fn signal(address: u16, order: u64, parameter: u64) -> Answer {
    let (cc, status): (u64, u64);
    // SAFETY: the orders this file gives change only the CPU addressed:
    // a stopped one, or a running one poked.
    unsafe {
        asm!(
            "sigp %r2, {address}, 0({order})",
            "ipm {cc}",
            address = in(reg) u64::from(address),
            order = in(reg_addr) order,
            cc = out(reg) cc,
            inout("r2") 0u64 => status,
            in("r3") parameter,
            options(nostack),
        )
    };
    sigp::answer(cc >> 28, status as u32)
}

/// Signals, again while the CPU is busy with an earlier order.
fn signal_patiently(address: u16, order: u64, parameter: u64) -> Answer {
    loop {
        match signal(address, order, parameter) {
            Answer::Busy => core::hint::spin_loop(),
            answer => return answer,
        }
    }
}

fn delay_us(us: u64) {
    let start = timer::counter();
    let steps = u128::from(us) * u128::from(timer::frequency()) / 1_000_000;
    while u128::from(timer::counter().wrapping_sub(start)) < steps {
        core::hint::spin_loop();
    }
}

/// Starts the other `cpus - 1` CPUs the SCLP counted, one after another,
/// and reports. Returns once each has either arrived or been given up
/// on.
///
/// # Safety
/// Once, on the boot CPU, after its timer is set up and before any
/// process exists.
pub unsafe fn start(cpus: u16) {
    let wanted = usize::from(cpus.saturating_sub(1)).min(MAX_CPUS - 1);
    if usize::from(cpus) > MAX_CPUS {
        kprintln!("[smp] {} more CPU(s) than the {MAX_CPUS} this kernel uses: left stopped", usize::from(cpus) - MAX_CPUS);
    }
    if wanted == 0 {
        return;
    }
    let boot = own_address();
    ADDRESSES[0].store(u64::from(boot), Ordering::Relaxed);
    // The boot CPU takes pokes from here.
    super::control_set(0, kernel64::s390x::cr0::EMERGENCY_SIGNAL);
    let control = sigp::secondary_control0(super::control0());
    let asce = mmu::kernel_asce();
    let entry = mmu::kernel_physical(secondary_start as *const () as u64);

    let mut awake = 1;
    let mut others = String::new();
    for address in (0..=ADDRESS_MAX).filter(|&a| a != boot) {
        if awake > wanted {
            break;
        }
        if signal(address, sigp::SENSE, 0) == Answer::NoCpu {
            continue;
        }
        let (Some(stack), Some(overflow)) = (mm::allocate_stack(), mm::allocate_stack()) else {
            kprintln!("[smp] no memory for CPU {awake}'s stacks: not started");
            break;
        };
        let taken = mm::with_frames(|frames| frames.allocate_block(1)).map(|frame| frame.as_u64());
        let Some(prefix) = taken.filter(|&p| sigp::prefix_ok(p)) else {
            kprintln!("[smp] no 8 KiB below 2 GiB for CPU {awake}'s lowcore: not started");
            break;
        };
        // The lowcore: through the direct map, which on this CPU (prefix
        // 0) is the frames themselves.
        let area = phys_to_virt(PhysAddr::new(prefix)).as_mut_ptr::<u8>();
        // SAFETY: two frames just taken, nobody else's; the boot CPU's
        // lowcore is at virtual 0, its new PSWs in place (traps::init).
        unsafe {
            core::ptr::write_bytes(area, 0, LOWCORE_SIZE as usize);
            let new_psws = lowcore::new_psw(0);
            core::ptr::copy_nonoverlapping(new_psws as *const u8, area.add(new_psws as usize), 6 * 16);
            let put = |place: u64, value: u64| area.add(place as usize).cast::<u64>().write_volatile(value);
            put(lowcore::RESTART_NEW, psw::ADDRESSING_64);
            put(lowcore::RESTART_NEW + 8, entry);
            put(lowcore::CPU, awake as u64);
            put(lowcore::OVERFLOW_STACK, overflow.top());
            put(lowcore::START_CONTROL0, control);
            put(lowcore::START_ASCE, asce);
            put(lowcore::START_STACK, stack.top());
            core::ptr::copy_nonoverlapping(lowcore::RESTART_NEW as *const u8, area.add(lowcore::START_RESTART as usize), 16);
        }
        ADDRESSES[awake].store(u64::from(address), Ordering::Relaxed);
        PREFIXES[awake].store(prefix, Ordering::Relaxed);
        ARRIVED.store(0, Ordering::Release);

        let reset = signal_patiently(address, sigp::INITIAL_CPU_RESET, 0);
        let prefixed = signal_patiently(address, sigp::SET_PREFIX, prefix);
        let restarted = if prefixed == Answer::Done { signal_patiently(address, sigp::RESTART, 0) } else { prefixed };
        if restarted != Answer::Done {
            kprintln!("[smp] CPU address {address} would not start (reset {reset:?}, prefix {prefixed:?}, restart {restarted:?})");
            mm::with_frames(|frames| frames.free_block(PhysAddr::new(prefix), 1));
            continue; // the stacks go back: nobody is on them
        }
        let mut waited = 0;
        while ARRIVED.load(Ordering::Acquire) != awake && waited < START_TIMEOUT_US {
            delay_us(50);
            waited += 50;
        }
        // Arrived or only slow, the CPU has its stacks and lowcore for as
        // long as the machine is on.
        core::mem::forget(stack);
        core::mem::forget(overflow);
        if ARRIVED.load(Ordering::Acquire) != awake {
            kprintln!("[smp] CPU address {address} was restarted and did not answer: left out");
            // It may still come, late, as CPU `awake`: so no other is
            // started (RISC-V's reasoning, smp.rs there).
            let _ = signal(address, sigp::STOP, 0);
            break;
        }
        if !others.is_empty() {
            others.push_str(", ");
        }
        others.push_str(&alloc::format!("{awake} (address {address}, lowcore at {prefix:#x})"));
        awake += 1;
    }
    OTHERS.store(awake - 1, Ordering::Release);
    if awake == 1 {
        kprintln!("[smp] no other CPU answered: staying with 1 CPU");
        return;
    }
    kprintln!("[smp] {awake} CPUs awake: CPU {others} started by sigp, each with its own prefix area");
    count_together(awake);
}

/// Lets the started CPUs into the scheduler: an idle thread for each,
/// and the word to go. Returns when every one has its timer running.
pub fn release() {
    let others = OTHERS.load(Ordering::Acquire);
    if others == 0 {
        return;
    }
    crate::threads::add_cpus(others);
    RELEASED.store(true, Ordering::Release);
    let mut waited = 0;
    while IDLING.load(Ordering::Acquire) < others && waited < START_TIMEOUT_US {
        delay_us(50);
        waited += 50;
    }
    let idling = IDLING.load(Ordering::Acquire);
    if idling == others {
        kprintln!("[smp] {} CPUs run threads: each has its own clock comparator and idle thread, and all take from one queue", others + 1);
    } else {
        kprintln!("[smp] FAILED - only {idling} of {others} started CPUs joined the scheduler");
    }
}

/// The CPUs running: the boot CPU and those started.
#[allow(dead_code)] // as RISC-V's; nothing on s390x asks yet
pub fn started() -> CpuSet {
    CpuSet::first(OTHERS.load(Ordering::Acquire) + 1)
}

/// How many CPUs were started: the boot CPU and the others.
pub fn running() -> usize {
    OTHERS.load(Ordering::Acquire) + 1
}

/// Whether any CPU but the boot CPU runs (mmu.rs: a purge must then
/// reach them all).
pub fn others_running() -> bool {
    OTHERS.load(Ordering::Acquire) > 0
}

/// An emergency signal to each CPU in `cpus` but this one, so that it
/// looks at the scheduler's queue. Returns at once.
pub fn poke(cpus: CpuSet) {
    let running = OTHERS.load(Ordering::Acquire) + 1;
    if running == 1 {
        return;
    }
    let this = super::cpu();
    for cpu in (0..running).filter(|&cpu| cpu != this && cpus.contains(cpu)) {
        let _ = signal_patiently(ADDRESSES[cpu].load(Ordering::Relaxed) as u16, sigp::EMERGENCY_SIGNAL, 0);
    }
}

/// An emergency signal arrived (mod.rs): a poke, or, after
/// `stop_others`, the word to halt.
pub fn emergency_signal() {
    if stopping() {
        super::halt_forever();
    }
    // The I/O subclasses, if they changed since this CPU loaded them
    // (css.rs's `io_everywhere` pokes every CPU for that).
    super::css::io_here();
    // The service signal, likewise (k172-6, sclp.rs).
    super::sclp::service_here();
    crate::interrupts::poked();
}

/// The first Rust a started CPU runs: on its own stack, with the
/// kernel's tables, at the kernel's address, interrupts off.
#[no_mangle]
extern "C" fn s390x_secondary_main() -> ! {
    // Its new PSWs are the boot CPU's already, the restart PSW too
    // (`secondary_start`): `traps::init` could not write them now, under
    // low-address protection.
    let cpu = super::cpu();
    if STARTED[cpu].load(Ordering::Acquire) {
        come_back(cpu);
    }
    STARTED[cpu].store(true, Ordering::Release);
    kprintln!("[smp] CPU {cpu} awake: CPU address {}, prefix {:#x}", own_address(), prefix());
    ARRIVED.store(cpu, Ordering::Release);

    count();
    while !RELEASED.load(Ordering::Acquire) {
        core::hint::spin_loop();
    }
    // SAFETY: once, here, interrupts off.
    unsafe { timer::start_here() };
    super::css::io_here();
    super::sclp::service_here();
    IDLING.fetch_add(1, Ordering::Release);
    crate::threads::run_idle()
}

/// A CPU started again (K256), set up as at its first start: it counts
/// nothing and waits for no one, but its timer and its I/O subclass are
/// set again (the reset cleared its control registers), and it is its
/// idle thread again, from the top of the same stack.
fn come_back(cpu: usize) -> ! {
    // SAFETY: as at the first start: interrupts off, this CPU's.
    unsafe { timer::start_here() };
    super::css::io_here();
    super::sclp::service_here();
    BACK[cpu].store(true, Ordering::Release);
    crate::threads::run_idle()
}

/// Whether a CPU can be stopped and started again: wherever another was
/// started by sigp (the boot CPU, 0, never goes offline).
pub fn can_power_off() -> bool {
    OTHERS.load(Ordering::Acquire) > 0
}

/// This CPU stops itself (`sigp` stop to its own address): the CPU stops
/// as the instruction ends, interrupts masked (the caller's), and never
/// goes on - a start again begins at `secondary_start`. Returns only if
/// it did not stop within a second: why.
pub fn power_off() -> kernel64::psci::Refusal {
    let cpu = super::cpu();
    super::css::io_forget(cpu);
    super::sclp::service_forget(cpu);
    let answer = signal_patiently(own_address(), sigp::STOP, 0);
    if answer != Answer::Done {
        return kernel64::psci::Refusal::Denied;
    }
    delay_us(STOP_TIMEOUT_US);
    kernel64::psci::Refusal::InternalFailure
}

/// Waits, up to a second, for CPU `cpu` to be stopped, asking with
/// `sigp` sense: Off once it is, else On.
pub fn wait_until_off(cpu: usize) -> Result<kernel64::psci::Power, kernel64::psci::Refusal> {
    let address = ADDRESSES[cpu].load(Ordering::Relaxed) as u16;
    let mut waited = 0;
    loop {
        if sigp::stopped(signal_patiently(address, sigp::SENSE, 0)) {
            return Ok(kernel64::psci::Power::Off);
        }
        if waited >= STOP_TIMEOUT_US {
            return Ok(kernel64::psci::Power::On);
        }
        delay_us(100);
        waited += 100;
    }
}

/// Starts CPU `cpu`, which stopped itself, again: its restart new PSW
/// pointed at `secondary_start` once more (the first start had put the
/// kernel's in its place), then the first start's orders - initial CPU
/// reset, set prefix, restart. Returns once it is about to idle, or why
/// it is not.
pub fn power_on(cpu: usize) -> Result<(), kernel64::psci::Refusal> {
    use kernel64::psci::Refusal;
    if cpu == 0 || cpu > OTHERS.load(Ordering::Acquire) {
        return Err(Refusal::InvalidParameters);
    }
    let _one = STARTING_ONE.lock();
    let address = ADDRESSES[cpu].load(Ordering::Relaxed) as u16;
    if !sigp::stopped(signal_patiently(address, sigp::SENSE, 0)) {
        return Err(Refusal::AlreadyOn);
    }
    let prefix = PREFIXES[cpu].load(Ordering::Relaxed);
    let entry = mmu::kernel_physical(secondary_start as *const () as u64);
    let area = phys_to_virt(PhysAddr::new(prefix)).as_mut_ptr::<u8>();
    // SAFETY: that CPU's lowcore, which it set up once and is stopped
    // with: nobody reads it until the restart below. Its other START_*
    // words are as its first start left them.
    unsafe {
        let put = |place: u64, value: u64| area.add(place as usize).cast::<u64>().write_volatile(value);
        put(lowcore::RESTART_NEW, psw::ADDRESSING_64);
        put(lowcore::RESTART_NEW + 8, entry);
    }
    super::css::io_forget(cpu);
    super::sclp::service_forget(cpu);
    BACK[cpu].store(false, Ordering::Release);
    let reset = signal_patiently(address, sigp::INITIAL_CPU_RESET, 0);
    let prefixed = signal_patiently(address, sigp::SET_PREFIX, prefix);
    let restarted = if prefixed == Answer::Done { signal_patiently(address, sigp::RESTART, 0) } else { prefixed };
    if restarted != Answer::Done {
        kprintln!("[smp] CPU {cpu} would not start again (reset {reset:?}, prefix {prefixed:?}, restart {restarted:?})");
        return Err(Refusal::Denied);
    }
    let mut waited = 0;
    while !BACK[cpu].load(Ordering::Acquire) && waited < START_TIMEOUT_US {
        delay_us(50);
        waited += 50;
    }
    if BACK[cpu].load(Ordering::Acquire) { Ok(()) } else { Err(Refusal::InternalFailure) }
}

/// This CPU's prefix register (`stpx`).
fn prefix() -> u64 {
    let mut value = 0u32;
    // SAFETY: stores four bytes in `value`.
    unsafe { asm!("stpx 0({})", in(reg_addr) &raw mut value, options(nostack)) };
    u64::from(value)
}

/// The state dump (K222): no NMI here, as on AArch64.
pub fn nmi_others_for_dump() -> bool {
    false
}

/// The other CPUs halt: an emergency signal to each, with `STOPPING` set.
pub fn stop_others() {
    STOPPING.store(true, Ordering::Release);
    poke(CpuSet::ALL);
}

pub fn stopping() -> bool {
    STOPPING.load(Ordering::Acquire)
}

// ---- proof that they run at the same time --------------------------------
// The same proof as every CPU's, by the same means.

const ROUNDS: u64 = 100_000;

static GO: AtomicBool = AtomicBool::new(false);
static FINISHED: AtomicUsize = AtomicUsize::new(0);
static LOCKED: SpinLock<u64> = SpinLock::new(0);
static UNLOCKED: AtomicU64 = AtomicU64::new(0);

fn count() {
    while !GO.load(Ordering::Acquire) {
        core::hint::spin_loop();
    }
    for _ in 0..ROUNDS {
        *LOCKED.lock() += 1;
        let seen = UNLOCKED.load(Ordering::Relaxed);
        UNLOCKED.store(seen + 1, Ordering::Relaxed);
    }
    FINISHED.fetch_add(1, Ordering::Release);
}

fn count_together(cpus: usize) {
    GO.store(true, Ordering::Release);
    count();
    let mut waited = 0;
    while FINISHED.load(Ordering::Acquire) < cpus && waited < 5_000_000 {
        delay_us(100);
        waited += 100;
    }
    let expected = cpus as u64 * ROUNDS;
    let locked = *LOCKED.lock();
    let unlocked = UNLOCKED.load(Ordering::Relaxed);
    if FINISHED.load(Ordering::Acquire) < cpus {
        kprintln!("[smp] counting together: FAILED - only {} of {cpus} CPUs finished", FINISHED.load(Ordering::Acquire));
    } else if locked != expected {
        kprintln!("[smp] counting together: FAILED - {locked} of {expected} with a lock");
    } else {
        kprintln!(
            "[smp] counting together: {cpus} CPUs reached {locked} of {expected} with a lock; without one {unlocked}, {} lost",
            expected - unlocked.min(expected)
        );
    }
}

/// Switches the machine off - a disabled wait at the address QEMU takes
/// as "off" (kernel64::s390x::psw::POWER_OFF_ADDRESS) - or resets it
/// (`diag 0x308`, subcode 1: a normal re-IPL, hw/s390x/diag.c). A
/// machine that takes neither stops this CPU. The other CPUs are
/// stopped first (`sigp` stop): QEMU switches off only when the last
/// running CPU waits disabled.
pub fn system_power(reset: bool) -> ! {
    super::disable_interrupts();
    let this = super::cpu();
    for cpu in (0..OTHERS.load(Ordering::Acquire) + 1).filter(|&cpu| cpu != this) {
        let _ = signal_patiently(ADDRESSES[cpu].load(Ordering::Relaxed) as u16, sigp::STOP, 0);
    }
    if reset {
        // SAFETY: asks the machine to reset; returns only if it would not.
        unsafe { core::arch::asm!(".insn rs, 0x83000000, {address}, {subcode}, 0x308", address = in(reg) 0u64, subcode = in(reg) 1u64, options(nostack)) };
    } else {
        super::disabled_wait(kernel64::s390x::psw::POWER_OFF_ADDRESS);
    }
    kprintln!("[power] the machine could not be {}: the CPU stops here", if reset { "reset" } else { "switched off" });
    super::halt_forever()
}
