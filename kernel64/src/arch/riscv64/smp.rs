//! The other harts (K169, the port contract's step 8): asking the
//! firmware to start them, what each does when it wakes, and reaching
//! them afterwards.
//!
//! As on AArch64 (arch/aarch64/smp.rs), the firmware starts a CPU when
//! asked: the SBI's HSM extension takes a hart's id, an address and one
//! number, and the hart begins at that address in supervisor mode, MMU
//! off, with its id in a0 and the number in a1. What the device tree
//! contributes is the list of harts; which of them is this one, the
//! firmware said at the kernel's first instruction (a0, kept here by
//! `set_boot_hart`) - OpenSBI picks its boot hart by lottery, so it need
//! not be the first listed.
//!
//! A started hart arrives at `secondary_start` (entry.rs), turns the MMU
//! on with the boot tables - which still map the image both where it is
//! and where it was linked - jumps high, changes to the kernel's own
//! tables and stack (both from `START`) and calls `secondary_main` here.
//! One hart is started at a time, and the boot hart waits for each: so
//! one `START` is enough for all of them. Who gives up on whom is
//! `kernel64::riscv64::harts::Handshake`, tested on the host.
//!
//! Afterwards, what the rest of the kernel needs from this file is:
//!
//!   - `poke`: a software interrupt to a hart that sits in `wfi`, by the
//!     SBI's `send_ipi` (the IPI extension);
//!   - `stop_others`: the same interrupt, with `STOPPING` set, which the
//!     interrupt handler answers by halting;
//!   - `fence_others` and `fence_i_others`: a hart's `sfence.vma` and
//!     `fence.i` reach only that hart, so a changed mapping or written
//!     code must be fenced on the others too - the SBI's RFENCE
//!     extension does it, and returns once every hart named has.

use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use kernel64::devicetree::Machine;
use kernel64::riscv64::harts::{self, Handshake};
use kernel64::smp::{CpuSet, MAX_CPUS};
use kernel64::sync::SpinLock;

use super::{aia, mmu, plic, sbi, timer, traps};
use crate::mm;

/// The hart the firmware started the kernel on (a0 at `_start`).
static BOOT_HART: AtomicU64 = AtomicU64::new(0);
/// Each CPU's hart id, by the kernel's number for it.
static HART_IDS: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
/// Each started CPU's PLIC context, for `secondary_main`.
static CONTEXT_FOR: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
/// How many CPUs besides the boot CPU woke.
static OTHERS: AtomicUsize = AtomicUsize::new(0);
/// Set by `release`: the scheduler is ready for them.
static RELEASED: AtomicBool = AtomicBool::new(false);
/// How many of them have started their timers and begun to idle.
static IDLING: AtomicUsize = AtomicUsize::new(0);
/// Set by `stop_others`: a software interrupt now means "halt".
static STOPPING: AtomicBool = AtomicBool::new(false);

/// What the boot hart prepares for the hart being started. Read by
/// `secondary_start` (entry.rs) at each field's offset (`START_*`).
#[repr(C)]
pub(super) struct Start {
    /// `satp` for the kernel's own tables.
    tables: AtomicU64,
    /// The top of the hart's own stack.
    stack_top: AtomicU64,
    /// The kernel's number for the hart (`tp`).
    index: AtomicU64,
}

/// Where entry.rs finds `START`'s fields.
pub(super) const START_TABLES: usize = core::mem::offset_of!(Start, tables);
pub(super) const START_STACK: usize = core::mem::offset_of!(Start, stack_top);
pub(super) const START_INDEX: usize = core::mem::offset_of!(Start, index);

pub(super) static START: Start = Start { tables: AtomicU64::new(0), stack_top: AtomicU64::new(0), index: AtomicU64::new(0) };

static SHAKE: Handshake = Handshake::new();

/// How long a hart is given to arrive, and again to set itself up: as
/// AArch64's, long, since a busy host can stop a virtual CPU for a
/// second or more, and a hart that comes late is lost with every one
/// after it.
const START_TIMEOUT_US: u64 = 5_000_000;

extern "C" {
    /// entry.rs. Never called: its address is given to the firmware.
    fn secondary_start();
}

/// Kept from a0 at the kernel's first instruction.
pub fn set_boot_hart(hart: u64) {
    BOOT_HART.store(hart, Ordering::Relaxed);
    HART_IDS[0].store(hart, Ordering::Relaxed);
}

/// The boot hart's place in the tree's list of harts: the PLIC's
/// contexts are given by place. 0 if the tree does not list it (then
/// the first context is the best guess, as before there were others).
pub fn boot_place(machine: &Machine) -> usize {
    let boot = BOOT_HART.load(Ordering::Relaxed);
    machine.cpus().iter().position(|&hart| hart == boot).unwrap_or(0)
}

/// Waits `us` microseconds by the hart's counter, which runs whether or
/// not interrupts do.
fn delay_us(us: u64) {
    let start = timer::counter();
    let steps = u128::from(us) * u128::from(timer::frequency()) / 1_000_000;
    while u128::from(timer::counter().wrapping_sub(start)) < steps {
        core::hint::spin_loop();
    }
}

/// Starts every other hart the tree lists, one after another, and
/// reports. Returns once each has either said it is awake or been
/// given up on.
///
/// # Safety
/// Once, on the boot hart, after the PLIC and the timer are set up and
/// before any process exists.
pub unsafe fn start(machine: &Machine) {
    let boot = BOOT_HART.load(Ordering::Relaxed);
    let plan = harts::plan(machine.cpus(), boot, MAX_CPUS);
    let left_asleep = plan.left_asleep + machine.cpu_count.saturating_sub(machine.cpus().len());
    if left_asleep > 0 {
        kprintln!("[smp] {left_asleep} more hart(s) than the {MAX_CPUS} this kernel uses: left asleep");
    }
    if plan.boot.is_none() && !machine.cpus().is_empty() {
        kprintln!("[smp] the boot hart {boot} is not in the tree's list {:x?}: its PLIC context is a guess", machine.cpus());
    }
    if plan.start.is_empty() {
        kprintln!("[smp] 1 hart: no others to start");
        return;
    }
    // RV32 (K175, k175-rv32-1): no secondary entry yet (entry32.rs's
    // `secondary_start` only stops), so the others are left asleep.
    if cfg!(target_arch = "riscv32") {
        kprintln!("[smp] RV32: {} other hart(s) left asleep - one hart for now", plan.start.len());
        return;
    }
    // Without HSM no hart can be started; without IPI and RFENCE a
    // started one could not be poked or told of a changed mapping.
    let missing: Vec<&str> = [(sbi::HSM, "HSM"), (sbi::IPI, "IPI"), (sbi::RFENCE, "RFENCE")]
        .iter()
        .filter(|&&(extension, _)| !sbi::has(extension))
        .map(|&(_, name)| name)
        .collect();
    if !missing.is_empty() {
        kprintln!("[smp] {} more hart(s) listed, but the firmware lacks {}: staying with 1 hart", plan.start.len(), missing.join(", "));
        return;
    }
    // Each hart's way in for device interrupts: its PLIC context, or
    // its IMSIC file where the AIA is used (rv-aia-1).
    let interrupt_place = |place: usize| -> Option<u32> {
        if aia::on() {
            machine.riscv.imsic.as_ref()?.file(place)
        } else {
            machine.riscv.plic.as_ref()?.context(place)
        }
    };
    if !aia::on() && machine.riscv.plic.is_none() {
        return; // `init_interrupts` refused first; never reached
    }

    // Where a started hart begins: a physical address in the image,
    // which the boot tables map where it is.
    let entry = mmu::kernel_physical(secondary_start as *const () as u64);
    let tables: usize;
    // SAFETY: reading this hart's satp changes nothing.
    unsafe { core::arch::asm!("csrr {}, satp", out(reg) tables, options(nomem, nostack, preserves_flags)) };
    START.tables.store(tables as u64, Ordering::Relaxed);

    // The kernel's numbers of the harts that woke, in order: CPU n is
    // the nth to answer, so the numbers have no holes even if a hart
    // the tree lists stays silent.
    let mut awake = 1;
    let mut others = String::new();
    for (n, &(place, hart)) in plan.start.iter().enumerate() {
        match sbi::hart_state(hart) {
            Ok(state) if state.startable() => {}
            Ok(state) => {
                kprintln!("[smp] hart {hart} is {state:?}, not stopped: not the kernel's to start");
                continue;
            }
            Err(error) => {
                kprintln!("[smp] the firmware does not know hart {hart} ({error:?}): not started");
                continue;
            }
        }
        let Some(context) = interrupt_place(place) else {
            kprintln!("[smp] hart {hart} has no supervisor context in the PLIC, nor an IMSIC file: not started");
            continue;
        };
        // Two stacks: its own, and one for when that runs out - each
        // hart its own (traps.rs), so two overflowing at once each say
        // what happened.
        let (Some(stack), Some(overflow)) = (mm::allocate_stack(), mm::allocate_stack()) else {
            kprintln!("[smp] no memory for CPU {awake}'s stacks: not started");
            continue;
        };
        traps::OVERFLOW_TOPS[awake].store(overflow.top() as usize, Ordering::Relaxed);
        START.stack_top.store(stack.top(), Ordering::Relaxed);
        START.index.store(awake as u64, Ordering::Relaxed);
        HART_IDS[awake].store(hart, Ordering::Relaxed);
        CONTEXT_FOR[awake].store(u64::from(context), Ordering::Relaxed);
        // Release: the new hart, reading this, also reads everything above.
        SHAKE.begin();

        if let Err(error) = sbi::hart_start(hart, entry, 0) {
            kprintln!("[smp] the firmware would not start hart {hart}: {error:?}");
            traps::OVERFLOW_TOPS[awake].store(0, Ordering::Relaxed);
            continue; // the stacks go back: nobody is on them
        }
        let answered = wait_for(Handshake::STARTING) && wait_for(Handshake::ARRIVED);
        // Awake or only slow, the hart has its stack for as long as the
        // machine is on.
        core::mem::forget(stack);
        core::mem::forget(overflow);
        if answered {
            if !others.is_empty() {
                others.push_str(", ");
            }
            others.push_str(&alloc::format!("{awake} (hart {hart})"));
            awake += 1;
        } else {
            kprintln!("[smp] hart {hart} was started and did not answer: left out");
            // It may still come, late, reading START: so no other hart
            // is started, or two could run on one stack (AArch64's
            // reasoning, smp.rs there).
            let left = plan.start.len() - 1 - n;
            if left > 0 {
                kprintln!("[smp] {left} more hart(s) not started: what they start with may still be in use");
            }
            break;
        }
    }
    OTHERS.store(awake - 1, Ordering::Release);
    if awake == 1 {
        kprintln!("[smp] no other hart answered: staying with 1 hart");
        return;
    }
    kprintln!("[smp] {awake} harts awake: CPU {others} started by the firmware (the SBI's HSM)");
    count_together(awake);
}

/// Waits, up to START_TIMEOUT_US, for the hart being started to leave
/// `from`; then gives up on it if it has not. True if it moved on.
fn wait_for(from: usize) -> bool {
    let mut waited = 0;
    while SHAKE.get() == from && waited < START_TIMEOUT_US {
        delay_us(50);
        waited += 50;
    }
    SHAKE.moved_on(from)
}

/// Lets the started harts into the scheduler: an idle thread for each,
/// and the word to go. Returns when every one has its timer running.
///
/// Called once by the boot hart, after `threads::init`.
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
        kprintln!("[smp] {} harts run threads: each has its own timer and idle thread, and all take from one queue", others + 1);
    } else {
        kprintln!("[smp] FAILED - only {idling} of {others} started harts joined the scheduler");
    }
}

/// Calls `each(mask, base)`, in the SBI's form, for the running CPUs in
/// `cpus` other than this one. Nothing when no other hart runs.
fn for_others(cpus: &CpuSet, mut each: impl FnMut(u64, u64)) {
    let running = OTHERS.load(Ordering::Acquire) + 1;
    if running == 1 {
        return;
    }
    let this = super::cpu();
    let mut ids = [0u64; MAX_CPUS];
    let mut count = 0;
    for cpu in 0..running {
        if cpu != this && cpus.contains(cpu) {
            ids[count] = HART_IDS[cpu].load(Ordering::Relaxed);
            count += 1;
        }
    }
    harts::windows(&ids[..count], &mut each);
}

/// Interrupts the CPUs in `cpus` (by the kernel's numbers) so that they
/// look at the scheduler's queue. Returns at once.
pub fn poke(cpus: CpuSet) {
    for_others(&cpus, sbi::send_ipi);
}

/// The state dump (K222): no NMI here either, as on AArch64 - the
/// other harts are not asked, and the dump says so. (Added at night-b17's
/// merge of watchdog-1, which came before this port.)
pub fn nmi_others_for_dump() -> bool {
    false
}

/// Tells every other hart to stop, for good. Does not wait for them.
pub fn stop_others() {
    STOPPING.store(true, Ordering::Release);
    for_others(&CpuSet::ALL, sbi::send_ipi);
}

/// For the software interrupt: whether it means "halt".
pub fn stopping() -> bool {
    STOPPING.load(Ordering::Acquire)
}

/// `sfence.vma` for `start..start + size` (every address if `size` is
/// all ones) on every other running hart; returns once they have done
/// it. This hart's own fence is the caller's.
pub fn fence_others(start: u64, size: u64) {
    for_others(&CpuSet::ALL, |mask, base| sbi::remote_sfence_vma(mask, base, start, size));
}

/// `sfence.vma` for `size` bytes from `start` on the running harts in
/// `cpus` other than this one - under `asid` (the SBI's
/// `remote_sfence_vma_asid`), or every ASID; returns once they have
/// (rv-asid-1).
pub fn fence_on(cpus: CpuSet, start: u64, size: u64, asid: Option<u16>) {
    match asid {
        Some(asid) => for_others(&cpus, |mask, base| sbi::remote_sfence_vma_asid(mask, base, start, size, asid)),
        None => for_others(&cpus, |mask, base| sbi::remote_sfence_vma(mask, base, start, size)),
    }
}

/// The harts started, by the kernel's numbers (this one among them).
pub fn started() -> CpuSet {
    CpuSet::first(OTHERS.load(Ordering::Acquire) + 1)
}

/// `fence.i` on every other running hart; returns once they have.
pub fn fence_i_others() {
    for_others(&CpuSet::ALL, sbi::remote_fence_i);
}

/// The first Rust a started hart runs: called by `secondary_start`, on
/// this hart's own stack, with the kernel's tables, at a high address.
/// Interrupts are off. `index` is the kernel's number for this CPU,
/// which `super::cpu()` already returns.
#[no_mangle]
extern "C" fn secondary_main(index: u64) -> ! {
    // First, before anything shared is touched: is this hart still
    // wanted? One the boot hart gave up on stops here, silently.
    if !SHAKE.arrive() {
        super::halt_forever();
    }
    let cpu = index as usize;
    // SAFETY: this hart is being set up for the first time, interrupts
    // off; its PLIC context is its own.
    unsafe {
        // From here a fault on this hart is a message, as on the first.
        traps::init();
        // SUM off, as `init_cpu` makes it on the boot hart: the
        // firmware need not have left it so (its reset value is not
        // the specification's to give), and with it on, a kernel
        // pointer bug could read or write a program's pages unnoticed.
        core::arch::asm!("csrc sstatus, {}", in(reg) kernel64::riscv64::sstatus::SUM as usize, options(nomem, nostack));
        // FP off, as on the boot hart (`init_cpu`).
        super::context::set_fs(kernel64::riscv64::fp::fs::OFF);
    }
    // Its ASID bits: fewer than the boot hart's lower the machine's
    // count (rv-asid-1). Before it is released to run programs.
    let had_tags = mmu::tags_on();
    let bits = mmu::probe_asids();
    if had_tags && !mmu::tags_on() {
        kprintln!(
            "[smp] hart {} has {bits} ASID bits, fewer than the boot hart's: every switch forgets everything",
            HART_IDS[cpu].load(Ordering::Relaxed)
        );
    }
    // SAFETY: as above - this hart's own setup, interrupts off.
    unsafe {
        if aia::on() {
            aia::init_here(cpu, CONTEXT_FOR[cpu].load(Ordering::Relaxed) as u32);
        } else {
            plic::init_here(cpu, CONTEXT_FOR[cpu].load(Ordering::Relaxed) as u32);
        }
        // Pokes, and the PLIC (no line is let in on this context yet);
        // the timer's own bit is set by `timer::start_here`.
        core::arch::asm!(
            "csrs sie, {}",
            in(reg) (kernel64::riscv64::interrupt::EXTERNAL | kernel64::riscv64::interrupt::SOFTWARE) as usize,
            options(nomem, nostack),
        );
    }
    kprintln!(
        "[smp] CPU {} awake: hart {}, stack below {:#x}",
        super::cpu(),
        HART_IDS[cpu].load(Ordering::Relaxed),
        START.stack_top.load(Ordering::Relaxed)
    );
    if !SHAKE.awake() {
        kprintln!("[smp] ...too late: the boot hart had stopped waiting. Halted.");
        super::halt_forever();
    }

    count();
    while !RELEASED.load(Ordering::Acquire) {
        core::hint::spin_loop();
    }
    // SAFETY: once, here, interrupts off.
    unsafe { timer::start_here() };
    IDLING.fetch_add(1, Ordering::Release);
    // Interrupts are still off; the idle loop turns them on as it
    // waits, and the first timer tick may already bring a thread.
    crate::threads::run_idle()
}

// ---- proof that they run at the same time --------------------------------
// The same proof as on the PC and on AArch64, by the same means.

/// How many times each hart adds one.
const ROUNDS: u64 = 100_000;

static GO: AtomicBool = AtomicBool::new(false);
static FINISHED: AtomicUsize = AtomicUsize::new(0);
/// A number that only the holder of the lock may change.
static LOCKED: SpinLock<u64> = SpinLock::new(0);
/// The same number with nothing guarding it, used as a plain variable
/// would be - read, add one, write back, as separate steps.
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
        kprintln!("[smp] counting together: FAILED - only {} of {cpus} harts finished", FINISHED.load(Ordering::Acquire));
    } else if locked != expected {
        kprintln!("[smp] counting together: FAILED - {locked} of {expected} with a lock");
    } else {
        kprintln!(
            "[smp] counting together: {cpus} harts reached {locked} of {expected} with a lock; without one {unlocked}, {} lost",
            expected - unlocked.min(expected)
        );
    }
}

/// Switches the machine off (or resets it): SiFive's test device where
/// the tree has one (QEMU `virt`), else the firmware's SRST call.
pub fn system_power(reset: bool) -> ! {
    if let Some(device) = super::TEST_DEVICE.get() {
        use kernel64::riscv64::test_device::{PASS, RESET};
        // SAFETY: the test device's one register, mapped as device memory.
        unsafe { (device as *mut u32).write_volatile(if reset { RESET } else { PASS }) };
    }
    let error = super::sbi::system_reset(reset);
    kprintln!("[power] the firmware could not {} the machine (SBI error {error})", if reset { "reset" } else { "switch off" });
    super::halt_forever()
}
