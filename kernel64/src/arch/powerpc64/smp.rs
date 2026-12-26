//! The other CPUs (k171-3): started by RTAS's `start-cpu`, then poked by
//! XICS IPIs.
//!
//! A CPU of the partition the firmware did not start waits stopped (its
//! state, RTAS's `query-cpu-stopped-state`, 0). The boot CPU, for each
//! one the firmware listed under /cpus (kernel64::ppc64::smp::to_start):
//!
//!   1. takes a stack for it, gives its PID - process table entry
//!      1 + n, quadrant 0's on that CPU - the empty tree (mmu.rs), and
//!      puts the stack's top where its first instructions read it
//!      (`START_STACK`);
//!   2. asks RTAS to start it (`start-cpu`: its id, the real address of
//!      entry.rs's `secondary_start`, the kernel's number for it in r3);
//!   3. waits for it to say it arrived.
//!
//! The started CPU begins in real mode, big-endian: FIXUP_ENDIAN makes it
//! little-endian, it sets PIDR to its own PID and goes to the kernel's
//! address with translation on - the partition's radix tree and process
//! table are already registered, LPCR (radix, AIL, the interrupts' byte
//! order) set by the hypervisor for every CPU - on its own stack, the
//! kernel's TOC in r2, and calls `secondary_main`: its area in SPRG0
//! (traps.rs: the vectors find the CPU's number and the thread's kernel
//! stack there), every XICS priority let in (H_CPPR is the calling CPU's
//! own), the count-together proof, the remap check, and once released
//! its decrementer and the idle loop.
//!
//! A poke is an IPI: H_IPI with the target CPU's interrupt server and
//! the most favoured priority. The target takes it as external
//! interrupt source 2, clears it (H_IPI back to 0xFF) and looks at the
//! scheduler's queue. No IPI is needed to forget a translation: `tlbie`
//! reaches every CPU of the partition (mmu.rs), which `remap_seen`
//! checks.
//!
//! The vty's source (vty.rs) and PCI's stay the boot CPU's server.
//!
//! The machine is switched off (or reset) through RTAS: the run-time
//! services the firmware instantiated in the kernel's buffer
//! (firmware.rs), called in real mode, big-endian (entry.rs's
//! `rtas_call`), with a block of big-endian cells - the token, how many
//! inputs and outputs, the inputs, room for the outputs.

use alloc::string::String;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use kernel64::memory::addr::{phys_to_virt, VirtAddr};
use kernel64::paging::{Flags, PageSize};
use kernel64::ppc64::smp::{start_inputs, state, to_start};
use kernel64::ppc64::{hcall, rtas_power_off, KERNEL_BASE};
use kernel64::smp::{CpuSet, MAX_CPUS};
use kernel64::sync::SpinLock;

use super::rtas::{self, Token};
use super::{firmware, hv, mmu, timer};
use crate::mm;

static STOPPING: AtomicBool = AtomicBool::new(false);
/// Each CPU's interrupt server (XICS), by the kernel's number for it.
static SERVERS: [AtomicU32; MAX_CPUS] = [const { AtomicU32::new(0) }; MAX_CPUS];
/// How many CPUs besides the boot CPU woke.
static OTHERS: AtomicUsize = AtomicUsize::new(0);
/// The kernel's number of the CPU being started, once it has arrived.
static ARRIVED: AtomicUsize = AtomicUsize::new(0);
/// What ARRIVED holds once the boot CPU has given up on the CPU it
/// started (`start`).
const GAVE_UP: usize = usize::MAX;
/// Set by `release`: the scheduler is ready for them.
static RELEASED: AtomicBool = AtomicBool::new(false);
/// How many of them have started their decrementers and begun to idle.
static IDLING: AtomicUsize = AtomicUsize::new(0);
/// How many of them found their decrementer never came due.
static NOT_DUE: AtomicUsize = AtomicUsize::new(0);

/// The started CPU's stack top, read by its first instructions
/// (entry.rs's `secondary_start`, with translation on). One CPU is
/// started at a time, so one word serves them all.
pub static START_STACK: AtomicU64 = AtomicU64::new(0);

/// How long a CPU is given to arrive: long, since a busy host can stop
/// a virtual CPU for a second or more (RISC-V's reasoning).
const START_TIMEOUT_US: u64 = 5_000_000;

pub(super) fn delay_us(us: u64) {
    let start = timer::counter();
    let steps = u128::from(us) * u128::from(timer::frequency()) / 1_000_000;
    while u128::from(timer::counter().wrapping_sub(start)) < steps {
        core::hint::spin_loop();
    }
}

/// CPU `cpu`'s interrupt server: where its IPIs are sent.
pub fn server(cpu: usize) -> u64 {
    if cpu == 0 {
        u64::from(firmware::said().server)
    } else {
        u64::from(SERVERS[cpu].load(Ordering::Relaxed))
    }
}

/// How many CPUs run: the boot CPU and those started.
pub fn running() -> usize {
    OTHERS.load(Ordering::Acquire) + 1
}

/// Starts the other CPUs the firmware listed, one after another, and
/// reports. Returns once each has either arrived or been given up on.
///
/// # Safety
/// Once, on the boot CPU, after its timer is set up and before any
/// process exists.
pub unsafe fn start(cpus: u16) {
    let said = firmware::said();
    let listed = usize::from(cpus).min(firmware::CPUS_NAMED);
    if usize::from(cpus) > firmware::CPUS_NAMED {
        kprintln!("[smp] {} CPU(s) past the {} the kernel reads: left stopped", usize::from(cpus) - firmware::CPUS_NAMED, firmware::CPUS_NAMED);
    }
    if listed <= 1 {
        return;
    }
    if rtas::token(Token::StartCpu) == 0 {
        kprintln!("[smp] RTAS offers no start-cpu: {} more CPU(s) left stopped", listed - 1);
        return;
    }
    let entry = mmu::kernel_physical(super::entry::secondary_start_address());
    let boot = said.cpu_ids[0];

    let mut awake = 1;
    let mut others = String::new();
    for (_, at, id) in to_start(&said.cpu_ids[..listed], boot, MAX_CPUS - 1) {
        let cpu = awake;
        // A CPU already running (or stopping) is not one to start.
        let mut stopped = [0u32; 2];
        if let Some(0) = rtas::call(Token::QueryCpuStoppedState, &[id], &mut stopped) {
            if stopped[1] != state::STOPPED {
                kprintln!("[smp] CPU id {id} is not stopped (state {}): not started", stopped[1]);
                continue;
            }
        }
        let Some(inputs) = start_inputs(id, entry, cpu as u64) else {
            kprintln!("[smp] the secondary entry at {entry:#x} is not one start-cpu takes");
            break;
        };
        let Some(stack) = mm::allocate_stack() else {
            kprintln!("[smp] no memory for CPU {cpu}'s stack: not started");
            break;
        };
        SERVERS[cpu].store(said.cpu_servers[at], Ordering::Relaxed);
        mmu::prepare_cpu(cpu);
        START_STACK.store(stack.top(), Ordering::Release);
        ARRIVED.store(0, Ordering::Release);
        let mut status = [0u32; 1];
        let started = rtas::call(Token::StartCpu, &inputs, &mut status);
        // An error may still have started it (the second review of
        // ports-64-jit-1): whatever start-cpu answered, the CPU may be
        // on this stack, with this number - so the stack is kept, and an
        // error is a timeout at once.
        let mut waited = 0;
        while started == Some(0) && ARRIVED.load(Ordering::Acquire) != cpu && waited < START_TIMEOUT_US {
            delay_us(50);
            waited += 50;
        }
        // Arrived or only slow, the CPU has its stack for as long as the
        // machine is on.
        core::mem::forget(stack);
        // Given up on - unless it arrived in the last moment: one word
        // decides (k171-3's review, RISC-V's handshake). A CPU that comes
        // after this finds GAVE_UP and halts, never counted, never in the
        // scheduler, its PID never used.
        if ARRIVED.compare_exchange(0, GAVE_UP, Ordering::AcqRel, Ordering::Acquire).is_ok() {
            if started == Some(0) {
                kprintln!("[smp] CPU id {id} was started and did not answer: left out");
            } else {
                kprintln!("[smp] RTAS's start-cpu for CPU id {id} answered {started:?}: not started, and no more");
            }
            // It may still come, late, as CPU `cpu`: so no other is
            // started - its number and the ARRIVED word stay its own
            // (RISC-V's reasoning, smp.rs there).
            break;
        }
        if !others.is_empty() {
            others.push_str(", ");
        }
        others.push_str(&alloc::format!("{cpu} (id {id}, server {})", said.cpu_servers[at]));
        awake += 1;
    }
    OTHERS.store(awake - 1, Ordering::Release);
    if awake == 1 {
        kprintln!("[smp] no other CPU answered: staying with 1 CPU");
        return;
    }
    kprintln!("[smp] {awake} CPUs awake: CPU {others} started by RTAS's start-cpu, each with its own stack and PID");
    count_together(awake);
    remap_seen(awake);
}

/// Lets the started CPUs into the scheduler: an idle thread for each,
/// and the word to go. Returns when every one has its decrementer
/// running.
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
    let not_due = NOT_DUE.load(Ordering::Acquire);
    if idling != others {
        kprintln!("[smp] FAILED - only {idling} of {others} started CPUs joined the scheduler");
    } else if not_due != 0 {
        kprintln!("[smp] FAILED - {not_due} of {others} started CPUs found their decrementer never came due");
    } else {
        kprintln!("[smp] {} CPUs run threads: each has its own decrementer (its first tick came due) and idle thread, and all take from one queue", others + 1);
    }
}

/// An IPI to each CPU in `cpus` but this one, so that it looks at the
/// scheduler's queue. Returns at once.
pub fn poke(cpus: CpuSet) {
    let running = running();
    if running == 1 {
        return;
    }
    let this = super::cpu();
    for cpu in (0..running).filter(|&cpu| cpu != this && cpus.contains(cpu)) {
        hv::call(hcall::IPI, [server(cpu), hcall::XICS_SEND, 0, 0, 0, 0]);
    }
}

/// An IPI arrived and was ended (mod.rs's `external`): a poke, or,
/// after `stop_others`, the word to halt.
pub fn ipi_arrived() {
    if stopping() {
        super::halt_forever();
    }
    crate::interrupts::poked();
}

/// The first Rust a started CPU runs: on its own stack, with the
/// kernel's tree, at the kernel's address, interrupts off. `cpu` is the
/// kernel's number for it (r3 from start-cpu).
pub extern "C" fn secondary_main(cpu: u64) -> ! {
    let cpu = cpu as usize;
    // SAFETY: once, on this CPU, before any interrupt can come (MSR[EE]
    // is clear until the idle loop).
    unsafe { super::traps::init(cpu) };
    // This CPU's XICS presentation: every priority let in.
    hv::call(hcall::CPPR, [hcall::XICS_ALL, 0, 0, 0, 0, 0]);
    timer::quiet();
    let pid: u64;
    // SAFETY: reads PIDR.
    unsafe { core::arch::asm!("mfspr {}, 48", out(reg) pid, options(nomem, nostack, preserves_flags)) };
    // Arrived in time, or too late (the boot CPU gave up and wrote
    // GAVE_UP): then it halts here, before anything shared is touched
    // (k171-3's review: it joined the count, the remap and the scheduler
    // with no idle thread, and a PID outside the shootdowns').
    if ARRIVED.compare_exchange(0, cpu, Ordering::AcqRel, Ordering::Acquire).is_err() {
        kprintln!("[smp] CPU {cpu}: too late - the boot CPU had stopped waiting. Halted.");
        super::halt_forever();
    }
    kprintln!("[smp] CPU {cpu} awake: server {}, PID {pid}, translation on", server(cpu));

    count();
    remap_read();
    while !RELEASED.load(Ordering::Acquire) {
        core::hint::spin_loop();
    }
    // SAFETY: once, here, interrupts off.
    unsafe { timer::start_here() };
    // Its first tick is one tick off: due within a few (a busy host).
    if !timer::comes_due(20) {
        NOT_DUE.fetch_add(1, Ordering::Release);
    }
    IDLING.fetch_add(1, Ordering::Release);
    crate::threads::run_idle()
}

/// The state dump (K222): no NMI here, as on AArch64.
pub fn nmi_others_for_dump() -> bool {
    false
}

/// The other CPUs halt: an IPI to each, with `STOPPING` set.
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

// ---- a remap another CPU sees ------------------------------------------
//
// One kernel address, mapped to a first page: every started CPU reads
// it, and so remembers the translation. The boot CPU maps it to a
// second page - unmap, `flush` (tlbie, no IPI), map - and every started
// CPU reads it again: each must see the second page's word. A `tlbie`
// that reached only the boot CPU would leave the others reading the
// first page.

/// 2 MiB above mmu.rs's own test page: nothing else uses it.
const REMAP_PAGE: u64 = KERNEL_BASE | 0xD000_0040_0000;
const FIRST_WORD: u64 = 0x0066_6972_7374;
const SECOND_WORD: u64 = 0x7365_636F_6E64;
/// 1: read the first page; 2: read again. 0: not yet.
static REMAP_PHASE: AtomicU64 = AtomicU64::new(0);
/// How many started CPUs read the first word in phase 1, and the second
/// in phase 2; how many reads in all.
static FIRST_SEEN: AtomicUsize = AtomicUsize::new(0);
static SECOND_SEEN: AtomicUsize = AtomicUsize::new(0);
static REMAP_READS: AtomicUsize = AtomicUsize::new(0);

/// A started CPU's half: two reads, when told.
fn remap_read() {
    for phase in 1..=2 {
        while REMAP_PHASE.load(Ordering::Acquire) < phase {
            core::hint::spin_loop();
        }
        // SAFETY: the page is mapped in each phase until every CPU has
        // read (the boot CPU waits for `REMAP_READS`).
        let word = unsafe { (REMAP_PAGE as *const u64).read_volatile() };
        match (phase, word) {
            (1, FIRST_WORD) => FIRST_SEEN.fetch_add(1, Ordering::Relaxed),
            (2, SECOND_WORD) => SECOND_SEEN.fetch_add(1, Ordering::Relaxed),
            _ => 0,
        };
        REMAP_READS.fetch_add(1, Ordering::Release);
    }
}

fn wait_reads(wanted: usize) -> bool {
    let mut waited = 0;
    while REMAP_READS.load(Ordering::Acquire) < wanted && waited < START_TIMEOUT_US {
        delay_us(50);
        waited += 50;
    }
    REMAP_READS.load(Ordering::Acquire) >= wanted
}

/// The boot CPU's half.
fn remap_seen(cpus: usize) {
    let others = cpus - 1;
    let page = VirtAddr::new(REMAP_PAGE);
    let flags = Flags::GLOBAL | Flags::NO_EXECUTE;
    let (first, second) = mm::with_memory(|tables, frames| {
        let first = frames.allocate().expect("no free frame");
        let second = frames.allocate().expect("no free frame");
        // SAFETY: both frames are fresh, written through the direct map.
        unsafe {
            phys_to_virt(first).as_mut_ptr::<u64>().write_volatile(FIRST_WORD);
            phys_to_virt(second).as_mut_ptr::<u64>().write_volatile(SECOND_WORD);
        }
        tables.map(page, first, PageSize::Size4K, flags, frames).expect("mapping the remap check's page");
        mmu::commit_mappings();
        (first, second)
    });
    REMAP_PHASE.store(1, Ordering::Release);
    let read_first = wait_reads(others);
    mm::with_memory(|tables, frames| {
        assert_eq!(tables.unmap(page), Some(first));
        mmu::flush(REMAP_PAGE);
        tables.map(page, second, PageSize::Size4K, flags, frames).expect("mapping the remap check's page");
        mmu::commit_mappings();
    });
    REMAP_PHASE.store(2, Ordering::Release);
    let read_second = wait_reads(2 * others);
    let (saw_first, saw_second) = (FIRST_SEEN.load(Ordering::Relaxed), SECOND_SEEN.load(Ordering::Relaxed));
    if !(read_first && read_second) {
        // A CPU that has not read yet may still: the page stays.
        kprintln!("[smp] remap: FAILED - {} of {} reads came", REMAP_READS.load(Ordering::Acquire), 2 * others);
        return;
    }
    mm::with_memory(|tables, frames| {
        assert_eq!(tables.unmap(page), Some(second));
        mmu::flush(REMAP_PAGE);
        frames.free(first);
        frames.free(second);
    });
    if saw_first == others && saw_second == others {
        kprintln!("[smp] remap: {others} other CPU(s) read {REMAP_PAGE:#x} from the page at {:#x}, then - after tlbie on CPU 0 alone, no IPI - from the one at {:#x}", first.as_u64(), second.as_u64());
    } else {
        kprintln!("[smp] remap: FAILED - of {others} other CPU(s), {saw_first} read the first page, then {saw_second} the second (a remembered translation not forgotten)");
    }
}

/// Switches the machine off (RTAS's power-off) or resets it (its
/// system-reboot), the other CPUs told to halt first. A machine whose
/// firmware offers neither stops this CPU.
pub fn system_power(reset: bool) -> ! {
    super::disable_interrupts();
    if running() > 1 {
        stop_others();
    }
    let said = super::firmware::said();
    let token = if reset { said.reboot } else { said.power_off };
    if said.rtas_entry != 0 && token != 0 {
        // RTAS is not reentrant (k171-3's review): the run-time calls'
        // lock is taken, so no other CPU is inside a call or can begin
        // one - a CPU in a call finishes it, interrupts off, before the
        // halt IPI reaches it. Waited for a while; a lock held for ever
        // (this CPU panicked inside a call) is gone round, as nothing
        // else can be done.
        let quiet = super::rtas::quiet();
        if quiet.is_none() {
            kprintln!("[power] RTAS stayed busy: called anyway");
        }
        let place = &raw mut RTAS_PLACE;
        // SAFETY: the only use of this place, interrupts off, with no
        // other CPU in RTAS (`quiet`'s lock, held until the call); RTAS
        // reads and writes only the block and its stack, both in the
        // image.
        unsafe {
            let args = rtas_power_off(token);
            (&mut (*place).args)[..args.len()].copy_from_slice(&args);
            let block = (&raw const (*place).args) as u64 - KERNEL_BASE;
            let stack = ((&raw const (*place).stack) as u64 + 4096 - 112) - KERNEL_BASE;
            super::entry::rtas_call(block, said.rtas_entry, said.rtas_base, stack);
        }
    }
    kprintln!("[power] the machine could not be {}: the CPU stops here", if reset { "reset" } else { "switched off" });
    super::halt_forever()
}

/// RTAS's arguments and its stack: in the image, which real mode reaches
/// at its physical address.
#[repr(C, align(16))]
struct RtasPlace {
    args: [u32; 8],
    stack: [u8; 4096],
}
static mut RTAS_PLACE: RtasPlace = RtasPlace { args: [0; 8], stack: [0; 4096] };
