//! The other CPUs on ARMv7-A (K175; started since k175-armv7-2): PSCI's
//! CPU_ON (its 32-bit call, by `hvc` or `smc` as the tree says) starts
//! each, as on AArch64 (arch/aarch64/smp.rs, whose steps these are).
//!
//! A started CPU begins at `secondary_start` (entry.rs) in supervisor
//! mode with its MMU off, the physical address of `START` in r0. It
//! loads MAIR0, the split TTBCR, TTBR0 the boot tables (whose identity
//! of the RAM holds the code it runs) and TTBR1 the kernel's root; turns
//! the MMU on, jumps to the link address, takes its own stack, notes its
//! number in TPIDRPRW (`arch::cpu()`) and its vector table in VBAR, and
//! calls `secondary_main` here - which drops the boot tables from TTBR0,
//! switches its VFP on, sets up its side of the GIC, and waits to be let
//! into the scheduler, when its timer starts.
//!
//! One CPU is started at a time and the boot CPU waits for each, so one
//! `START` serves them all. The TLB needs no shootdown: the kernel's
//! TLB operations are the inner shareable ones (TLBIMVAAIS, TLBIALLIS,
//! TLBIASIDIS), which every CPU of the machine carries out.

use alloc::string::String;
use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};

use kernel64::armv7::smp::Start;
use kernel64::devicetree::{FirmwareCall, Machine};
use kernel64::gic::{SOFTWARE_RESCHEDULE, SOFTWARE_STOP};
use kernel64::psci;
use kernel64::smp::{CpuSet, MAX_CPUS};
use kernel64::sync::SpinLock;

use super::{gic, mmu, timer};
use crate::mm;

static STOPPING: AtomicBool = AtomicBool::new(false);
/// The tree's conduit for PSCI: 0 none, 1 hvc, 2 smc.
static CONDUIT: AtomicU8 = AtomicU8::new(0);
/// Each CPU's MPIDR, by the kernel's number for it.
static MPIDRS: [AtomicU32; MAX_CPUS] = [const { AtomicU32::new(0) }; MAX_CPUS];
/// How many CPUs besides the boot CPU woke.
static OTHERS: AtomicUsize = AtomicUsize::new(0);
/// Set by `release`: the scheduler is ready for them.
static RELEASED: AtomicBool = AtomicBool::new(false);
/// How many of them have started their timers and begun to idle.
static IDLING: AtomicUsize = AtomicUsize::new(0);

/// What the CPU being started reads, with its MMU off (`Start`'s words,
/// kernel64::armv7::smp): written by the boot CPU, cleaned to memory.
#[repr(C, align(64))]
struct Prepared([AtomicU32; 4]);
static START: Prepared = Prepared([const { AtomicU32::new(0) }; 4]);

const STARTING: usize = 0;
const AWAKE: usize = 1;
const ABANDONED: usize = 2;
const ARRIVED: usize = 3;
/// Where the CPU being started has got to: AArch64's hand-shake
/// (STARTING, ARRIVED, AWAKE; ABANDONED by a boot CPU tired of
/// waiting). Whoever changes it first wins.
static STATE: AtomicUsize = AtomicUsize::new(STARTING);
/// One CPU started at a time.
static STARTING_ONE: SpinLock<()> = SpinLock::new(());

/// As AArch64's: long, since a busy host can stop an emulated CPU for a
/// second or more, and one that comes late is lost with all after it.
const START_TIMEOUT_US: u64 = 5_000_000;

extern "C" {
    /// entry.rs. Never called: its physical address goes to CPU_ON.
    fn secondary_start();
}

/// A PSCI call (SMC Calling Convention, 32-bit: r0 the function, r1-r3
/// its arguments, the answer in r0; r0-r3 may change).
///
/// # Safety
/// `function` must be a PSCI function whose arguments these are.
pub(super) unsafe fn firmware(call: FirmwareCall, function: u64, first: u64, second: u64, third: u64) -> u64 {
    let answer: u32;
    // SAFETY: the caller's promise. SMCCC's 32-bit calls give back r4
    // to r14; r12 is taken as changed for good measure. (Not
    // clobber_abi("C"): on this soft-float kernel its VFP registers
    // cannot be named.)
    unsafe {
        match call {
            FirmwareCall::Hvc => asm!(
                ".arch_extension virt",
                "hvc #0",
                inout("r0") function as u32 => answer, inout("r1") first as u32 => _, inout("r2") second as u32 => _, inout("r3") third as u32 => _,
                lateout("r12") _, options(nostack),
            ),
            FirmwareCall::Smc => asm!(
                ".arch_extension sec",
                "smc #0",
                inout("r0") function as u32 => answer, inout("r1") first as u32 => _, inout("r2") second as u32 => _, inout("r3") third as u32 => _,
                lateout("r12") _, options(nostack),
            ),
        }
    }
    // PSCI's answers are signed 32-bit numbers: widened as such.
    answer as i32 as i64 as u64
}

pub fn conduit() -> Option<FirmwareCall> {
    match CONDUIT.load(Ordering::Relaxed) {
        1 => Some(FirmwareCall::Hvc),
        2 => Some(FirmwareCall::Smc),
        _ => None,
    }
}

/// Whether PSCI (1.0 or later) has `function`.
pub fn psci_has(call: FirmwareCall, function: u64) -> bool {
    // SAFETY: PSCI_VERSION and PSCI_FEATURES only answer.
    let version = unsafe { firmware(call, psci::VERSION, 0, 0, 0) };
    if psci::version(version).is_none_or(|(major, _)| major < 1) {
        return false;
    }
    // SAFETY: as above.
    let answer = unsafe { firmware(call, psci::FEATURES, function, 0, 0) };
    (answer as i64) >= 0
}

/// This CPU's MPIDR.
fn own_mpidr() -> u32 {
    let value: u32;
    // SAFETY: reading this CPU's name changes nothing.
    unsafe { asm!("mrc p15, 0, {}, c0, c0, 5", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value
}

/// Waits `us` microseconds by the counter, which runs whether or not
/// interrupts do.
fn delay_us(us: u64) {
    let start = timer::counter();
    let steps = u128::from(us) * u128::from(timer::frequency()) / 1_000_000;
    while u128::from(timer::counter().wrapping_sub(start)) < steps {
        core::hint::spin_loop();
    }
}

/// `START`'s line cleaned to memory (DCCMVAC, then a barrier): the CPU
/// being started reads it with its caches off.
fn clean_start() {
    let line = &raw const START as u32;
    // SAFETY: a clean by address changes no data.
    unsafe { asm!("mcr p15, 0, {}, c7, c10, 1", "dsb sy", in(reg) line, options(nostack, preserves_flags)) };
}

/// Starts every other CPU the tree lists, one after another, and
/// reports. Returns once each has said it is awake or been given up on.
///
/// # Safety
/// Once, on the boot CPU, after the GIC and the timer are set up and
/// before any process exists.
pub unsafe fn start(machine: &Machine) {
    CONDUIT.store(
        match machine.firmware_call {
            Some(FirmwareCall::Hvc) => 1,
            Some(FirmwareCall::Smc) => 2,
            None => 0,
        },
        Ordering::Relaxed,
    );
    let boot = own_mpidr();
    MPIDRS[0].store(boot, Ordering::Relaxed);
    let plan = psci::plan(machine.cpus(), u64::from(boot), MAX_CPUS);
    let left_asleep = plan.left_asleep + machine.cpu_count.saturating_sub(machine.cpus().len());
    if left_asleep > 0 {
        kprintln!("[smp] {left_asleep} more CPU(s) than the {MAX_CPUS} this kernel uses: left asleep");
    }
    if plan.start.is_empty() {
        kprintln!("[smp] 1 CPU: no others to start");
        return;
    }
    let Some(call) = conduit() else {
        kprintln!("[smp] {} more CPU(s) listed, but the device tree names no firmware (PSCI) to start them: staying with 1 CPU", plan.start.len());
        return;
    };
    let by = if call == FirmwareCall::Hvc { "hvc" } else { "smc" };
    // SAFETY: PSCI_VERSION takes no arguments and changes nothing.
    let Some((major, minor)) = psci::version(unsafe { firmware(call, psci::VERSION, 0, 0, 0) }) else {
        kprintln!("[smp] the firmware does not answer as PSCI (asked by {by}): staying with 1 CPU");
        return;
    };

    // Where a started CPU begins and what it reads: physical addresses
    // in the image, inside what the boot tables' identity maps.
    let entry = mmu::kernel_physical(secondary_start as *const () as u64);
    let prepared = mmu::kernel_physical(&raw const START as u64);
    assert!(
        mmu::early_reach().contains(&entry) && mmu::early_reach().contains(&prepared),
        "the kernel image runs past what the boot tables map"
    );
    let _one = STARTING_ONE.lock();
    let mut awake = 1;
    let mut others = String::new();
    for (n, &name) in plan.start.iter().enumerate() {
        let Some(stack) = mm::allocate_stack() else {
            kprintln!("[smp] no memory for CPU {awake}'s stack: not started");
            continue;
        };
        let Some(words) = Start::new(super::entry::boot_root(), mm::kernel_root(), stack.top(), awake) else {
            kprintln!("[smp] CPU {awake}'s start cannot be described in 32-bit words: not started");
            continue;
        };
        for (slot, word) in START.0.iter().zip([words.boot_root, words.kernel_root, words.stack_top, words.index]) {
            slot.store(word, Ordering::Relaxed);
        }
        MPIDRS[awake].store(name as u32, Ordering::Relaxed);
        // Release: the new CPU, reading this, also reads everything above.
        STATE.store(STARTING, Ordering::Release);
        clean_start();

        // SAFETY: CPU_ON with the name of a CPU the tree lists, the
        // address of code written to be started at, and the address of
        // what that code reads.
        if let Err(refusal) = psci::cpu_on_result(unsafe { firmware(call, psci::CPU_ON_32, name, entry, prepared) }) {
            kprintln!("[smp] the firmware would not start the CPU named {name:#x}: {refusal:?}");
            continue; // the stack goes back: nobody is on it
        }
        let answered = wait_for(STARTING) && wait_for(ARRIVED);
        // Awake or only slow, the CPU keeps its stack.
        core::mem::forget(stack);
        if answered {
            if !others.is_empty() {
                others.push_str(", ");
            }
            others.push_str(&alloc::format!("{awake}"));
            awake += 1;
            OTHERS.store(awake - 1, Ordering::Release);
        } else {
            kprintln!("[smp] the CPU named {name:#x} was started and did not answer: left out");
            // It may still come, late, reading START: no other is
            // started (AArch64's reasoning).
            let left = plan.start.len() - 1 - n;
            if left > 0 {
                kprintln!("[smp] {left} more CPU(s) not started: what they start with may still be in use");
            }
            break;
        }
    }
    if awake == 1 {
        kprintln!("[smp] no other CPU answered: staying with 1 CPU");
        return;
    }
    kprintln!("[smp] {awake} CPUs awake: CPU {others} started by the firmware (PSCI {major}.{minor} CPU_ON, asked by {by})");
    count_together(awake);
    tlb_check();
}

/// Waits, up to START_TIMEOUT_US, for the CPU being started to leave
/// `from`; then gives up on it if it has not. True if it moved on.
fn wait_for(from: usize) -> bool {
    let mut waited = 0;
    while STATE.load(Ordering::Acquire) == from && waited < START_TIMEOUT_US {
        delay_us(50);
        waited += 50;
    }
    STATE.compare_exchange(from, ABANDONED, Ordering::AcqRel, Ordering::Acquire).is_err()
}

/// Lets the started CPUs into the scheduler: an idle thread for each,
/// and the word to go. Returns when every one has its timer running.
///
/// Called once by the boot CPU, after `threads::init`.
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
        kprintln!("[smp] {} CPUs run threads: each has its own timer and idle thread, and all take from one queue", others + 1);
    } else {
        kprintln!("[smp] FAILED - only {idling} of {others} started CPUs joined the scheduler");
    }
}

/// How many CPUs run, the boot CPU among them.
pub fn started() -> usize {
    OTHERS.load(Ordering::Acquire) + 1
}

pub fn nmi_others_for_dump() -> bool {
    false
}

/// Tells every other CPU to stop, for good (SOFTWARE_STOP, which the
/// interrupt handler answers by halting). Does not wait for them.
pub fn stop_others() {
    STOPPING.store(true, Ordering::Release);
    gic::send_software(&CpuSet::ALL.without(super::cpu()), SOFTWARE_STOP);
}

pub fn stopping() -> bool {
    STOPPING.load(Ordering::Acquire)
}

/// The first Rust a started CPU runs: called by `secondary_start` on
/// its own stack, with the kernel's tables, at a high address, TPIDRPRW
/// already its number. Interrupts are off.
pub(super) extern "C" fn secondary_main(index: u32) -> ! {
    // First, before anything shared is touched: is this CPU still wanted?
    if STATE.compare_exchange(STARTING, ARRIVED, Ordering::AcqRel, Ordering::Acquire).is_err() {
        super::halt_forever();
    }
    let cpu = index as usize;
    // SAFETY: this CPU's first setup, interrupts off; the boot tables
    // in TTBR0 were needed only to get here.
    unsafe {
        mmu::low_half_off();
        super::context::enable_fpu();
        gic::init_here(cpu);
    }
    kprintln!("[smp] CPU {} awake: MPIDR {:#x}, stack below {:#x}", super::cpu(), own_mpidr(), START.0[2].load(Ordering::Relaxed));
    if STATE.compare_exchange(ARRIVED, AWAKE, Ordering::AcqRel, Ordering::Acquire).is_err() {
        kprintln!("[smp] ...too late: the boot CPU had stopped waiting. Halted.");
        super::halt_forever();
    }
    count();
    if cpu == 1 {
        tlb_witness();
    }
    while !RELEASED.load(Ordering::Acquire) {
        core::hint::spin_loop();
    }
    // SAFETY: once, here, interrupts off, this CPU's GIC side set up.
    unsafe { timer::start_here() };
    IDLING.fetch_add(1, Ordering::Release);
    crate::threads::run_idle()
}

// ---- the TLB, broadcast ----------------------------------------------------
// The kernel forgets a page with TLBIMVAAIS (mmu::flush), which every CPU
// carries out: so a page another CPU has in its TLB needs no shootdown
// (tlb.rs). Checked here, with CPU 1, before the scheduler: it reads a
// page; this CPU maps that address to another frame and forgets it; CPU 1
// must read the new frame. A flush of this CPU's TLB alone (TLBIMVAA)
// would leave CPU 1 the old one.

/// The address: the third page past the temporary mappings' slots
/// (selftest.rs has the first, mmu.rs's self-test the second;
/// memory::windows's TEST_PAGES_32, k175-9).
const TLB_PAGE: u64 = kernel64::memory::windows::TEST_PAGES_32 + 2 * kernel64::memory::addr::PAGE_SIZE;
/// 1: read the page; 2: read; 3: read again; 4: read.
static TLB_STEP: AtomicU32 = AtomicU32::new(0);
static TLB_SEEN: AtomicU64 = AtomicU64::new(0);

fn tlb_wait(step: u32) -> bool {
    let mut waited = 0;
    while TLB_STEP.load(Ordering::Acquire) != step && waited < START_TIMEOUT_US {
        delay_us(50);
        waited += 50;
    }
    TLB_STEP.load(Ordering::Acquire) == step
}

/// CPU 1's side: two reads of TLB_PAGE, when told.
fn tlb_witness() {
    for (asked, done) in [(1, 2), (3, 4)] {
        if !tlb_wait(asked) {
            return;
        }
        // SAFETY: the boot CPU mapped the page before it asked.
        TLB_SEEN.store(unsafe { (TLB_PAGE as *const u64).read_volatile() }, Ordering::Relaxed);
        TLB_STEP.store(done, Ordering::Release);
    }
}

/// The boot CPU's side; says what came of it.
fn tlb_check() {
    use kernel64::memory::addr::{phys_to_virt, VirtAddr};
    use kernel64::paging::PageSize;
    const FIRST: u64 = 0x0066_6972_7374;
    const SECOND: u64 = 0x7365_636F_6E64;
    let flags = mm::no_execute();
    // Two frames, both held until the end: with the first given back
    // before the second is taken, the allocator hands out the same
    // frame again, and an old TLB entry would read the new value too.
    let [a, b] = mm::with_memory(|_, frames| {
        [(FIRST, frames.allocate().expect("no free frame")), (SECOND, frames.allocate().expect("no free frame"))].map(|(value, frame)| {
            // SAFETY: a fresh frame, through the direct map.
            unsafe { phys_to_virt(frame).as_mut_ptr::<u64>().write_volatile(value) };
            frame
        })
    });
    let map = |frame| {
        mm::with_memory(|tables, frames| {
            tables.map(VirtAddr::new(TLB_PAGE), frame, PageSize::Size4K, flags, frames).expect("mapping the TLB page");
            mmu::commit_mappings();
        })
    };
    let unmap = || {
        mm::with_memory(|tables, _| {
            tables.unmap(VirtAddr::new(TLB_PAGE)).expect("the TLB page was mapped");
            mmu::flush(TLB_PAGE);
        })
    };
    map(a);
    TLB_STEP.store(1, Ordering::Release);
    let first = tlb_wait(2).then(|| TLB_SEEN.load(Ordering::Relaxed));
    unmap();
    map(b);
    TLB_STEP.store(3, Ordering::Release);
    let second = tlb_wait(4).then(|| TLB_SEEN.load(Ordering::Relaxed));
    unmap();
    mm::with_memory(|_, frames| {
        frames.free(a);
        frames.free(b);
    });
    match (first, second) {
        (Some(FIRST), Some(SECOND)) => {
            kprintln!("[smp] TLB: a page CPU 1 had read, mapped to another frame and forgotten by CPU 0 (TLBIMVAAIS): CPU 1 read the new frame")
        }
        (Some(FIRST), Some(old)) if old == FIRST => {
            kprintln!("[smp] TLB: FAILED - CPU 1 still read the old frame after CPU 0 forgot the page")
        }
        other => kprintln!("[smp] TLB: FAILED - CPU 1 read {other:x?}"),
    }
}

/// The machine off (or reset) through PSCI; if there is none, or it
/// returns, this CPU halts.
pub fn system_power(reset: bool) -> ! {
    if let Some(call) = conduit() {
        let function = if reset { psci::SYSTEM_RESET } else { psci::SYSTEM_OFF };
        // SAFETY: a PSCI function that takes no arguments.
        unsafe { firmware(call, function, 0, 0, 0) };
    }
    kprintln!("[kernel] no firmware switched the machine off: halting");
    super::halt_forever()
}

// ---- proof that they run at the same time --------------------------------
// The same proof as on the PC, AArch64 and RISC-V, by the same means.

const ROUNDS: u64 = 100_000;

static GO: AtomicBool = AtomicBool::new(false);
static FINISHED: AtomicUsize = AtomicUsize::new(0);
static LOCKED: SpinLock<u64> = SpinLock::new(0);
/// Used as a plain variable would be: read, add one, write back.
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
