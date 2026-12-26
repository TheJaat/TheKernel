//! The other CPUs, and switching the machine off or resetting it.
//!
//! Malta: one CPU (QEMU's Malta starts more only with a CPS-capable
//! core, which the Loongson cores here are not: k173-6); off or reset
//! is its FPGA's software reset (kernel64::mips64::SOFTWARE_RESET).
//!
//! loongson3-virt (k173-8): as many CPUs as `-smp` says, the boot CPU
//! started by QEMU at the kernel's entry, the others waiting in the boot
//! ROM for their IPI mailbox to name an address (Linux's
//! `loongson3_boot_secondary`). Each is sent to `secondary_start`
//! (entry.rs) with its own stack and its number, one at a time, the
//! boot CPU waiting for each (`Handshake`, RISC-V's). Afterwards:
//!
//!   - `poke`: an IPI's WAKE bit, so an idle CPU looks at the queue;
//!   - `stop_others`: its STOP bit - halt;
//!   - `forget_on`: its FORGET bit, with the pages in `REQUEST` - each
//!     CPU's TLB is its own (`tlbwi`), so a mapping taken away is
//!     forgotten on every CPU that may hold it, and the asker waits for
//!     each to answer before the frames go back;
//!   - `code_on_others` (ports-64-jit-1): its CODE bit - `synci`
//!     reaches only its own CPU's instruction cache, so after code is
//!     made at run time each other CPU drops its whole instruction cache,
//!     and the asker waits for each answer.
//!
//! The registers' order: QEMU wires each CPU's interrupt to the IPI
//! registers in the reverse of its mailboxes' (loongson.rs,
//! `ipi_find_layout`), so the boot CPU finds out which by trying.
//!
//! Power on loongson3-virt: QEMU's power register (loongson.rs).

use alloc::string::String;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use kernel64::devicetree::Machine;
use kernel64::mips64::loongson::ipi;
use kernel64::mips64::{RESET_VALUE, SOFTWARE_RESET, UNCACHED_WINDOW};
use kernel64::riscv64::harts::Handshake;
use kernel64::smp::{CpuSet, MAX_CPUS};
use kernel64::sync::SpinLock;

use super::{loongson, mmu, timer};
use crate::mm;

static STOPPING: AtomicBool = AtomicBool::new(false);
/// How many CPUs besides the boot CPU woke.
static OTHERS: AtomicUsize = AtomicUsize::new(0);
/// Set by `release`: the scheduler is ready for them.
static RELEASED: AtomicBool = AtomicBool::new(false);
/// How many of them have started their timers and begun to idle.
static IDLING: AtomicUsize = AtomicUsize::new(0);
/// Each CPU in the scheduler yet (the boot CPU from the start): before,
/// an IPI only wakes it from `wait` (`early_interrupt`).
static JOINED: [AtomicBool; MAX_CPUS] = {
    let mut joined = [const { AtomicBool::new(false) }; MAX_CPUS];
    joined[0] = AtomicBool::new(true);
    joined
};

static SHAKE: Handshake = Handshake::new();
/// The highest number of a CPU that answered so far.
static STARTED: AtomicUsize = AtomicUsize::new(0);

/// How long a CPU is given to arrive, and again to set itself up:
/// RISC-V's patience (a busy host can stop a virtual CPU for a second).
const START_TIMEOUT_US: u64 = 5_000_000;

extern "C" {
    /// entry.rs. Never called: its address goes in a mailbox.
    fn secondary_start();
}

/// The boot CPU is the first in the kernel's numbering.
pub fn boot_place(_machine: &Machine) -> usize {
    0
}

fn delay_us(us: u64) {
    let start = timer::counter();
    let steps = u128::from(us) * u128::from(timer::frequency()) / 1_000_000;
    while u128::from(timer::counter().wrapping_sub(start)) < steps {
        core::hint::spin_loop();
    }
}

/// Starts the other CPUs, one after another, and reports. Malta: none.
///
/// # Safety
/// Once, on the boot CPU, after the timer is set up and before any
/// process exists.
pub unsafe fn start(machine: &Machine) {
    if !loongson::on() {
        kprintln!("[smp] Malta has one CPU: nothing more to start");
        return;
    }
    let cpus = machine.cpu_count.max(1) as u32;
    // SAFETY: the caller's promise - the boot CPU, interrupts masked, no
    // other CPU started.
    let layout = unsafe { loongson::ipi_find_layout(cpus) };
    let Some(layout) = layout else {
        kprintln!("[smp] FAILED - no IPI register raises this CPU's IP6: staying with 1 CPU");
        return;
    };
    // SAFETY: IP6 is the IPIs', handled by `on_ipi`.
    unsafe { super::let_in(kernel64::mips64::interrupt::IPI << kernel64::mips64::status::IM_SHIFT) };
    let boot = loongson::cpunum();
    kprintln!(
        "[smp] IPIs: this CPU (CPUNum {boot} of {cpus}) is interrupted through the registers at {:#x} ({})",
        ipi::interrupt_registers(layout, boot, cpus),
        match layout {
            ipi::Layout::ByCore => "its own core's, as on a Loongson-3",
            ipi::Layout::Reversed => "QEMU's order: its CPUs made last first, the mailboxes by CPUNum",
        }
    );
    let wanted = (cpus as usize).min(MAX_CPUS).min(kernel64::mips64::loongson::CORES_PER_NODE as usize);
    if (cpus as usize) > wanted {
        kprintln!("[smp] {} CPU(s) past the first node's {wanted}: left in the boot ROM (the LIOINTC reaches node 0 only)", cpus as usize - wanted);
    }
    if wanted == 1 {
        kprintln!("[smp] 1 CPU: no others to start");
        return;
    }

    let entry = secondary_start as *const () as u64;
    let mut awake = 1;
    let mut others = String::new();
    for number in (0..wanted as u32).filter(|&n| n != boot) {
        let Some(stack) = mm::allocate_stack() else {
            kprintln!("[smp] no memory for CPU {awake}'s stack: not started");
            break;
        };
        // Its refill's roots before its first access to the stack (in
        // xkseg), and its numbers.
        mmu::prepare_cpu(awake);
        loongson::set_number(awake, number);
        SHAKE.begin();
        loongson::start_cpu(number, entry, stack.top(), awake as u64);
        let answered = wait_for(Handshake::STARTING) && wait_for(Handshake::ARRIVED);
        // Awake or only slow, it has its stack for good.
        core::mem::forget(stack);
        if answered {
            STARTED.store(awake, Ordering::Release);
            if !others.is_empty() {
                others.push_str(", ");
            }
            others.push_str(&alloc::format!("{awake} (CPUNum {number})"));
            awake += 1;
        } else {
            kprintln!("[smp] CPUNum {number} was sent its mailbox and did not answer: left out, and no more started");
            break;
        }
    }
    OTHERS.store(awake - 1, Ordering::Release);
    if awake == 1 {
        kprintln!("[smp] no other CPU answered: staying with 1 CPU");
        return;
    }
    kprintln!("[smp] {awake} CPUs awake: CPU {others} started through their IPI mailboxes");
    count_together(awake);
}

fn wait_for(from: usize) -> bool {
    let mut waited = 0;
    while SHAKE.get() == from && waited < START_TIMEOUT_US {
        delay_us(50);
        waited += 50;
    }
    SHAKE.moved_on(from)
}

/// Lets the started CPUs into the scheduler. Called once by the boot CPU,
/// after `threads::init`.
pub fn release() {
    let others = OTHERS.load(Ordering::Acquire);
    if others == 0 {
        return;
    }
    crate::threads::add_cpus(others);
    RELEASED.store(true, Ordering::Release);
    wake_waiting();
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

/// The CPUs started, by the kernel's numbers (this one among them).
pub fn started() -> CpuSet {
    CpuSet::first(OTHERS.load(Ordering::Acquire) + 1)
}

/// The running CPUs in `cpus` but this one.
fn others_in(cpus: CpuSet) -> impl Iterator<Item = usize> {
    let running = OTHERS.load(Ordering::Acquire) + 1;
    let me = super::cpu();
    (0..running).filter(move |&cpu| cpu != me && cpus.contains(cpu))
}

/// Interrupts the CPUs in `cpus` so that they look at the queue.
pub fn poke(cpus: CpuSet) {
    for cpu in others_in(cpus) {
        loongson::ipi_send(cpu, ipi::WAKE);
    }
}

/// The state dump (K222): no NMI here, as on AArch64.
pub fn nmi_others_for_dump() -> bool {
    false
}

pub fn stop_others() {
    STOPPING.store(true, Ordering::Release);
    if loongson::on() {
        for cpu in others_in(CpuSet::ALL) {
            loongson::ipi_send(cpu, ipi::STOP);
        }
    }
}

pub fn stopping() -> bool {
    STOPPING.load(Ordering::Acquire)
}

// ---- forgetting on other CPUs ---------------------------------------------

/// One request at a time: what to forget, and how many have still to
/// answer.
struct Request {
    start: AtomicU64,
    end: AtomicU64,
    /// The ASID + 1, or 0 for every ASID.
    asid: AtomicU64,
    waiting: AtomicUsize,
}

static REQUEST: Request = Request { start: AtomicU64::new(0), end: AtomicU64::new(0), asid: AtomicU64::new(0), waiting: AtomicUsize::new(0) };
static ASKING: SpinLock<()> = SpinLock::new(());
/// Requests answered, for the report.
pub static FORGOTTEN: AtomicU64 = AtomicU64::new(0);
/// CODE requests answered (ports-64-jit-1): calls that made code, times
/// the other CPUs that dropped their instruction caches.
pub static CODE_SYNCED: AtomicU64 = AtomicU64::new(0);
/// Instruction caches dropped by the asking CPU itself before a CODE
/// request (ports-64-jit-1, from review): a call that made code, when
/// other CPUs run.
pub static CODE_HERE: AtomicU64 = AtomicU64::new(0);

/// The CPUs in `cpus` but this one forget `start..end` - under `asid`,
/// or every ASID (None); returns once each has. This CPU's own part is
/// the caller's. Interrupts may be off: while it waits - for the lock
/// or for the answers - it answers what is asked of it, so two CPUs
/// asking each other at once do not wait for ever.
pub fn forget_on(cpus: CpuSet, start: u64, end: u64, asid: Option<u16>) {
    ask(ipi::FORGET, cpus, start, end, asid);
}

/// Every other CPU running drops its whole instruction cache
/// (`mmu::instruction_cache_dropped`); returns once each has. As
/// `forget_on`, it answers what is asked of it while it waits.
///
/// This CPU drops its own first, with interrupts off across it and the
/// request (ports-64-jit-1, from review): the caller's `synci`s ran
/// with interrupts on, perhaps on another CPU - a thread moved from A to
/// B after them would ask "the others" from B, and B's own stale lines
/// were never dropped.
pub fn code_on_others() {
    if !loongson::on() || others_in(CpuSet::ALL).next().is_none() {
        return; // one CPU: its own `synci`s were the caller's
    }
    let were_enabled = super::disable_interrupts();
    mmu::instruction_cache_dropped();
    CODE_HERE.fetch_add(1, Ordering::Relaxed);
    ask(ipi::CODE, CpuSet::ALL, 0, 0, None);
    super::restore_interrupts(were_enabled);
}

/// A request (`what`: FORGET or CODE) to the CPUs in `cpus` but this
/// one, answered by each before this returns.
fn ask(what: u32, cpus: CpuSet, start: u64, end: u64, asid: Option<u16>) {
    if !loongson::on() || others_in(cpus).next().is_none() {
        return;
    }
    let were_enabled = super::disable_interrupts();
    let guard = loop {
        if let Some(guard) = ASKING.try_lock() {
            break guard;
        }
        answer_pending();
        core::hint::spin_loop();
    };
    REQUEST.start.store(start, Ordering::Relaxed);
    REQUEST.end.store(end, Ordering::Relaxed);
    REQUEST.asid.store(asid.map_or(0, |tag| u64::from(tag) + 1), Ordering::Relaxed);
    REQUEST.waiting.store(others_in(cpus).count(), Ordering::Release);
    for cpu in others_in(cpus) {
        loongson::ipi_send(cpu, what);
    }
    let mut spins = 0u64;
    while REQUEST.waiting.load(Ordering::Acquire) != 0 {
        answer_pending();
        core::hint::spin_loop();
        spins += 1;
        if spins == 200_000_000 {
            kprintln!("[smp] {} CPU(s) have not answered a request (TLB or code) in a long while: still waiting", REQUEST.waiting.load(Ordering::Acquire));
        }
    }
    drop(guard);
    super::restore_interrupts(were_enabled);
}

/// While waiting with interrupts off: a FORGET or CODE asked of this
/// CPU is answered now; the other bits are set again in its own
/// register, so their interrupt comes once interrupts are on again.
fn answer_pending() {
    let bits = loongson::ipi_take();
    if bits & ipi::FORGET != 0 {
        answer_forget();
    }
    if bits & ipi::CODE != 0 {
        answer_code();
    }
    let rest = bits & !(ipi::FORGET | ipi::CODE);
    if rest != 0 {
        loongson::ipi_send(super::cpu(), rest);
    }
}

fn answer_forget() {
    let tag = REQUEST.asid.load(Ordering::Relaxed);
    mmu::forget_here(REQUEST.start.load(Ordering::Relaxed), REQUEST.end.load(Ordering::Relaxed), tag.checked_sub(1).map(|tag| tag as u16));
    FORGOTTEN.fetch_add(1, Ordering::Relaxed);
    REQUEST.waiting.fetch_sub(1, Ordering::AcqRel);
}

fn answer_code() {
    mmu::instruction_cache_dropped();
    CODE_SYNCED.fetch_add(1, Ordering::Relaxed);
    REQUEST.waiting.fetch_sub(1, Ordering::AcqRel);
}

/// Whether this CPU is in the scheduler yet.
pub fn joined() -> bool {
    JOINED[super::cpu()].load(Ordering::Acquire)
}

/// An interrupt on a CPU not in the scheduler yet (mod.rs's
/// `interrupt`): only IP6 is let in there, and an IPI then only ends its
/// `wait` (`wait_until`) - or stops it. A FORGET or CODE is answered
/// here too (ports-64-jit-1, from review): a started CPU counts among
/// the others from the moment it is started, and its asker waits, with
/// interrupts off, until it answers - before, the bit was taken and
/// dropped, and the asker waited for ever.
pub fn early_interrupt() {
    let bits = loongson::ipi_take();
    if bits & ipi::FORGET != 0 {
        answer_forget();
    }
    if bits & ipi::CODE != 0 {
        answer_code();
    }
    if bits & ipi::STOP != 0 && stopping() {
        super::halt_forever();
    }
}

/// A started CPU waits for `flag` - in `wait`, not spinning: QEMU runs
/// MIPS's CPUs one at a time (it has no MTTCG for them), and a CPU that
/// spins keeps the others from running for its whole slice (with four,
/// the boot CPU went 300 ms without a tick and the threads' preemption
/// check failed). Whoever sets the flag sends WAKE (`wake_waiting`). An
/// IPI between the look and the `wait` is not lost: the idle's window
/// moves its return past the `wait` (`skip_idle_wait`).
fn wait_until(flag: &AtomicBool) {
    while !flag.load(Ordering::Acquire) {
        super::halt_masked();
        super::disable_interrupts();
    }
}

/// Every started CPU not in the scheduler yet looks at its flags again.
fn wake_waiting() {
    for cpu in 1..=OTHERS.load(Ordering::Acquire).max(STARTED.load(Ordering::Acquire)) {
        if !JOINED[cpu].load(Ordering::Acquire) {
            loongson::ipi_send(cpu, ipi::WAKE);
        }
    }
}

/// An IPI arrived (mod.rs's `interrupt`), with what it asks.
pub fn on_ipi(bits: u32) {
    if bits & ipi::FORGET != 0 {
        answer_forget();
    }
    if bits & ipi::CODE != 0 {
        answer_code();
    }
    if bits & ipi::STOP != 0 && stopping() {
        super::halt_forever();
    }
    if bits & ipi::WAKE != 0 {
        crate::interrupts::poked();
    }
}

// ---- a started CPU -----------------------------------------------------------

/// The first Rust a started CPU runs (entry.rs's `secondary_start`), on
/// its own stack, interrupts off, its number in Context already.
#[no_mangle]
extern "C" fn secondary_main(_index: u64) -> ! {
    if !SHAKE.arrive() {
        super::halt_forever();
    }
    // Its TLB (every entry forgotten, 4 KiB pages) and hardware
    // registers, as the first CPU's.
    super::init_cpu();
    let ipi_ok = loongson::ipi_init_here();
    // A CPU no IPI reaches would never answer a request, and each asker
    // would wait for it for ever (ports-64-jit-1, from review): it halts
    // before it says it is awake, and the boot CPU leaves it out.
    if !ipi_ok {
        kprintln!("[smp] CPU {} (CPUNum {}): its IPIs do NOT raise its IP6 - halted, left out", super::cpu(), loongson::cpunum());
        super::halt_forever();
    }
    // SAFETY: IP6 is the IPIs', handled by `on_ipi`; the timer's is let
    // in by `start_here`. The LIOINTC's inputs all go to the boot CPU.
    unsafe { super::let_in(kernel64::mips64::interrupt::IPI << kernel64::mips64::status::IM_SHIFT) };
    kprintln!("[smp] CPU {} awake: CPUNum {}, its IPIs raise its IP6", super::cpu(), loongson::cpunum());
    if !SHAKE.awake() {
        kprintln!("[smp] ...too late: the boot CPU had stopped waiting. Halted.");
        super::halt_forever();
    }
    count();
    wait_until(&RELEASED);
    JOINED[super::cpu()].store(true, Ordering::Release);
    // SAFETY: once, here, interrupts off.
    unsafe { timer::start_here() };
    IDLING.fetch_add(1, Ordering::Release);
    crate::threads::run_idle()
}

// ---- proof that they run at the same time ------------------------------------
// The same proof as on the other CPUs, by the same means.

const ROUNDS: u64 = 100_000;

static GO: AtomicBool = AtomicBool::new(false);
static FINISHED: AtomicUsize = AtomicUsize::new(0);
static LOCKED: SpinLock<u64> = SpinLock::new(0);
static UNLOCKED: AtomicU64 = AtomicU64::new(0);

fn count() {
    if super::cpu() != 0 {
        wait_until(&GO);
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
    wake_waiting();
    count();
    let mut waited = 0;
    while FINISHED.load(Ordering::Acquire) < cpus && waited < 20_000_000 {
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

// ---- the TLB on every CPU -----------------------------------------------------

/// An address nothing else uses (another 2 MiB past mmu.rs's test page).
const TEST_PAGE: u64 = kernel64::mips64::KERNEL_MAPPED | 0xD000_0040_0000;

/// After `release`: a kernel page read on every CPU (each TLB then holds
/// it), taken away and mapped to another frame - `kernel_unmapped`'s
/// requests in between - and read again on every CPU: each must read the
/// new frame. Without the requests the others read the old one.
pub fn selftest_tlb() {
    use kernel64::memory::addr::{phys_to_virt, VirtAddr, PAGE_SIZE};
    use kernel64::paging::{Flags, PageSize};

    let cpus = OTHERS.load(Ordering::Acquire) + 1;
    if cpus == 1 {
        return;
    }
    const FIRST: u64 = 0x0066_6972_7374;
    const SECOND: u64 = 0x7365_636F_6E64;
    static READ: AtomicUsize = AtomicUsize::new(0);
    static AGAIN: AtomicBool = AtomicBool::new(false);
    static NEW: AtomicUsize = AtomicUsize::new(0);
    static OLD: AtomicUsize = AtomicUsize::new(0);

    let flags = Flags::GLOBAL | Flags::NO_EXECUTE;
    let (first, second) = mm::with_memory(|tables, frames| {
        let first = frames.allocate().expect("no free frame");
        let second = frames.allocate().expect("no free frame");
        // SAFETY: both frames fresh, written through the direct map.
        unsafe {
            phys_to_virt(first).as_mut_ptr::<u64>().write_volatile(FIRST);
            phys_to_virt(second).as_mut_ptr::<u64>().write_volatile(SECOND);
        }
        tables.map(VirtAddr::new(TEST_PAGE), first, PageSize::Size4K, flags, frames).expect("mapping the test page");
        (first, second)
    });
    mmu::commit_mappings();

    let readers: alloc::vec::Vec<_> = (1..cpus)
        .map(|cpu| {
            let id = crate::threads::spawn("tlb-check", move || {
                while super::cpu() != cpu {
                    crate::threads::yield_now();
                }
                // SAFETY: the test page, mapped by the boot CPU.
                let seen = unsafe { (TEST_PAGE as *const u64).read_volatile() };
                if seen == FIRST {
                    READ.fetch_add(1, Ordering::AcqRel);
                }
                while !AGAIN.load(Ordering::Acquire) {
                    crate::threads::yield_now();
                }
                if super::cpu() != cpu {
                    return;
                }
                // SAFETY: mapped again, to the second frame.
                let seen = unsafe { (TEST_PAGE as *const u64).read_volatile() };
                if seen == SECOND { &NEW } else { &OLD }.fetch_add(1, Ordering::AcqRel);
            });
            crate::threads::set_affinity_set(id, CpuSet::one(cpu));
            id
        })
        .collect();
    let mut waited = 0;
    while READ.load(Ordering::Acquire) < cpus - 1 && waited < 2000 {
        crate::threads::sleep(1);
        waited += 1;
    }
    let read = READ.load(Ordering::Acquire);
    let answered_before = FORGOTTEN.load(Ordering::Relaxed);
    mm::with_memory(|tables, _| assert_eq!(tables.unmap(VirtAddr::new(TEST_PAGE)), Some(first), "the TLB check's page"));
    crate::tlb::kernel_unmapped(TEST_PAGE, TEST_PAGE + PAGE_SIZE);
    let answered = FORGOTTEN.load(Ordering::Relaxed) - answered_before;
    mm::with_memory(|tables, frames| tables.map(VirtAddr::new(TEST_PAGE), second, PageSize::Size4K, flags, frames).expect("mapping the test page"));
    mmu::commit_mappings();
    AGAIN.store(true, Ordering::Release);
    for id in readers {
        crate::threads::join(id);
    }
    let (new, old) = (NEW.load(Ordering::Acquire), OLD.load(Ordering::Acquire));
    // The requests with no lock held: a CPU answers them from its
    // interrupt, and may be waiting for the memory's lock.
    mm::with_memory(|tables, _| assert_eq!(tables.unmap(VirtAddr::new(TEST_PAGE)), Some(second), "the TLB check's page"));
    crate::tlb::kernel_unmapped(TEST_PAGE, TEST_PAGE + PAGE_SIZE);
    mm::with_memory(|_, frames| {
        frames.free(first);
        frames.free(second);
    });
    if read == cpus - 1 && new == cpus - 1 && old == 0 {
        kprintln!("[smp] the TLB on every CPU: a page read on {} others, taken away ({answered} answered), mapped to another frame: each reads the new one", cpus - 1);
    } else {
        kprintln!("[smp] the TLB on every CPU: FAILED - {read} of {} others read the page, then {new} read the new frame and {old} the OLD one", cpus - 1);
    }
}

/// The CPUs' counts, for the end of a boot: IPIs taken, TLB requests
/// answered, instruction caches dropped for code made at run time on
/// another CPU (ports-64-jit-1), the kernel's faults on pages another
/// CPU had mapped, and
/// compares written again because Count had passed them.
pub fn report() {
    if loongson::on() {
        kprintln!(
            "[smp] {} IPIs taken, {} TLB requests answered, {} instruction caches dropped for code made on another CPU, {} kernel faults on pages another CPU mapped, {} compares written again",
            loongson::TAKEN.load(Ordering::Relaxed),
            FORGOTTEN.load(Ordering::Relaxed),
            CODE_SYNCED.load(Ordering::Relaxed),
            super::spurious_faults(),
            timer::MISSED.load(Ordering::Relaxed)
        );
    }
}

// ---- power -----------------------------------------------------------------------

/// Switches the machine off, or resets it. loongson3-virt: its power
/// register (`-no-reboot` makes a reset end QEMU too). Malta: the FPGA's
/// software reset register - which, with `-no-reboot`, ends QEMU: that is
/// "off" too, since Malta has no off QEMU honours without firmware having
/// set up the PIIX4's power management. Both registers are reached
/// without the TLB, so this works from anywhere, a fatal fault included.
/// If nothing happens, the CPU stops.
pub fn system_power(reset: bool) -> ! {
    if loongson::on() {
        crate::console::drain();
        loongson::power(reset);
        // QEMU stops the machine soon after, not at the write: a second
        // for it (by Count, if its rate is known yet).
        if timer::frequency() != 0 {
            delay_us(1_000_000);
        } else {
            for n in 0..100_000_000u64 {
                core::hint::black_box(n);
            }
        }
    } else {
        if !reset {
            kprintln!("[power] Malta cannot be switched off: resetting it instead (QEMU's -no-reboot ends there)");
            crate::console::drain();
        }
        // SAFETY: the FPGA's software reset register, a 32-bit device
        // register in the uncached window.
        unsafe { ((UNCACHED_WINDOW + SOFTWARE_RESET) as *mut u32).write_volatile(RESET_VALUE) };
    }
    kprintln!("[power] the machine could not be {}: the CPU stops here", if reset { "reset" } else { "switched off" });
    super::halt_forever()
}
