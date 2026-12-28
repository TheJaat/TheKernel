//! The other CPUs: asking the firmware to start them, and what each
//! does when it wakes.
//!
//! The PC's kernel starts its CPUs by hand (arch/x86_64/smp.rs). Here
//! the firmware does it, when asked: PSCI's CPU_ON takes a CPU's name,
//! an address and a number, and the CPU begins at that address with
//! the number in x0 (`kernel64::psci`). What the device tree
//! contributes is the list of CPUs and the instruction to ask with.
//!
//! A started CPU arrives as the boot CPU once did - MMU off, at a
//! physical address - at `secondary_start` (entry.rs), which adopts
//! the kernel's page tables and calls `secondary_main` here, on a
//! stack of its own. One CPU is started at a time, and the boot CPU
//! waits for each: so one `Start` is enough for all of them.
//!
//! After that the two machines are the same. The scheduler was written
//! for several CPUs and knows them by number; what it needs from this
//! file is `poke` - interrupt a CPU that sits halted - and each CPU
//! running its own timer.

use alloc::string::String;
use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};

use kernel64::devicetree::{FirmwareCall, Machine};
use kernel64::gic::{SOFTWARE_DUMP, SOFTWARE_RESCHEDULE, SOFTWARE_STOP};
use kernel64::psci;
use kernel64::smp::MAX_CPUS;
use kernel64::sync::SpinLock;

use super::{gic, mmu, timer, vectors};
use crate::mm;

/// Each CPU's `MPIDR_EL1`, by the kernel's number for it.
static MPIDRS: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
/// CPU `cpu`'s `MPIDR_EL1`, if the kernel started it (K79: where a
/// GICv3 sends a shared interrupt).
pub fn mpidr_of(cpu: usize) -> Option<u64> {
    (cpu < started()).then(|| MPIDRS[cpu].load(Ordering::Relaxed))
}

/// Each CPU's tier, by the kernel's number for it (K255,
/// `topology::Tier` as a number): prime, mid or little, by the device
/// tree's capacities or else ACPI's GICC efficiency classes. Set by
/// `start`, which has the tree; told to the scheduler by `release`,
/// after `threads::init`, which is when the scheduler is there to tell.
static TIERS: [AtomicU8; MAX_CPUS] = [const { AtomicU8::new(0) }; MAX_CPUS];
/// Where the tiers came from, for `kinds`' line.
static TIERS_FROM: SpinLock<&'static str> = SpinLock::new("");

/// The CPUs ACPI's MADT lists (K255): each usable GICC entry's MPIDR and
/// efficiency class as a rank (`topology::gicc_ranks`). Given by
/// `main.rs` before `start`, from QEMU's fw_cfg or the firmware; used
/// only when the device tree gives no capacities.
static GICC: SpinLock<Option<(alloc::vec::Vec<u64>, alloc::vec::Vec<Option<u32>>)>> = SpinLock::new(None);

/// Gives `start` ACPI's MADT (the whole table) for the CPUs' tiers, and
/// says what it found: how many GICC entries, and their classes.
pub fn set_acpi_madt(madt: &[u8], from: &str) {
    let entries = kernel64::topology::gicc_entries(madt);
    let (listed, ranks) = kernel64::topology::gicc_ranks(&entries);
    let mut classes: alloc::vec::Vec<u32> = ranks.iter().flatten().copied().collect();
    classes.sort_unstable();
    classes.dedup();
    kprintln!(
        "[smp] ACPI's MADT ({from}): {} GICC entries, {} usable, efficiency classes {classes:?}",
        entries.len(),
        listed.len()
    );
    *GICC.lock() = Some((listed, ranks));
}

/// How many CPUs the kernel started, the boot CPU among them.
pub fn started() -> usize {
    OTHERS.load(Ordering::Acquire) + 1
}

/// Each started CPU's stack top: where it begins again when it is
/// switched on after a CPU_OFF (K256) - its idle thread's stack, which
/// nothing else uses while it is off.
static STACK_TOPS: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
/// Set once a CPU has been through its first start: a start after it is
/// a CPU coming back (K256), which counts nothing and waits for no one.
static UP_BEFORE: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];
/// Set by a CPU started again once it is set up and about to idle.
static BACK: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];
/// What `start` found, kept for starting a CPU again: the instruction
/// to ask the firmware with (0 none, 1 hvc, 2 smc), where a started CPU
/// begins, and what it reads there (physical addresses).
static CALL: AtomicU8 = AtomicU8::new(0);
static ENTRY: AtomicU64 = AtomicU64::new(0);
static PREPARED: AtomicU64 = AtomicU64::new(0);
/// One CPU started at a time: `START` and `STATE` are for one.
static STARTING_ONE: SpinLock<()> = SpinLock::new(());

fn firmware_call() -> Option<FirmwareCall> {
    match CALL.load(Ordering::Relaxed) {
        1 => Some(FirmwareCall::Hvc),
        2 => Some(FirmwareCall::Smc),
        _ => None,
    }
}

/// How many CPUs besides the boot CPU woke.
static OTHERS: AtomicUsize = AtomicUsize::new(0);
/// Set by `release`: the scheduler is ready for them.
static RELEASED: AtomicBool = AtomicBool::new(false);
/// How many of them have started their timers and begun to idle.
static IDLING: AtomicUsize = AtomicUsize::new(0);

/// What the boot CPU prepares for the CPU being started. Read by
/// `secondary_start` before it has a stack or an MMU, by each field's
/// place - eight bytes each, in this order - so the order is part of
/// that code. (`AtomicU64` is laid out exactly as a `u64`; it is used
/// only so that a `static` can be written without `unsafe`.)
#[repr(C)]
struct Start {
    /// The kernel's page tables (`TTBR1_EL1`).
    tables: AtomicU64,
    /// `TCR_EL1` as the boot CPU has it, but with the low half on.
    translation: AtomicU64,
    /// `SCTLR_EL1`: MMU on, and every protection the boot CPU runs with.
    control: AtomicU64,
    /// `MAIR_EL1`: what the kinds of memory in the tables mean.
    memory_kinds: AtomicU64,
    /// `CPACR_EL1` and `CNTKCTL_EL1`: what programs may use.
    features: AtomicU64,
    counter_access: AtomicU64,
    /// The top of the CPU's own stack.
    stack_top: AtomicU64,
    /// The kernel's number for the CPU.
    index: AtomicU64,
}

static START: Start = Start {
    tables: AtomicU64::new(0),
    translation: AtomicU64::new(0),
    control: AtomicU64::new(0),
    memory_kinds: AtomicU64::new(0),
    features: AtomicU64::new(0),
    counter_access: AtomicU64::new(0),
    stack_top: AtomicU64::new(0),
    index: AtomicU64::new(0),
};

const STARTING: usize = 0;
const AWAKE: usize = 1;
const ABANDONED: usize = 2;
const ARRIVED: usize = 3;
const REFUSED: usize = 4;
/// Where the CPU being started has got to: STARTING until it says
/// ARRIVED (its first act, before it touches anything shared) or the
/// boot CPU, tired of waiting, says ABANDONED; then ARRIVED until it
/// says AWAKE, set up, or REFUSED, not fit to run (K94, `split::refused`:
/// it halts), or the boot CPU says ABANDONED. Whoever changes it first
/// wins, so a CPU that comes too late does nothing at all.
static STATE: AtomicUsize = AtomicUsize::new(STARTING);

/// How long a CPU is given to arrive, and again to set itself up. On
/// real hardware it takes milliseconds; an emulator short of host CPUs
/// can take much longer, and a busy host can stop a virtual CPU for a
/// second or more (the night test saw 1.2 s). One that comes late is
/// lost, with every CPU after it (see `start`), so the wait is long:
/// only a dead CPU costs it, once.
const START_TIMEOUT_US: u64 = 5_000_000;

extern "C" {
    /// entry.rs. Never called: its address is given to the firmware.
    fn secondary_start();
}

pub(super) fn own_mpidr() -> u64 {
    let value: u64;
    // SAFETY: reading this CPU's name changes nothing.
    unsafe { asm!("mrs {}, mpidr_el1", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value
}

/// Waits `us` microseconds, by the CPU's counter - which runs whether
/// or not interrupts do.
pub fn delay_us(us: u64) {
    let start = timer::counter();
    let steps = u128::from(us) * u128::from(timer::frequency()) / 1_000_000;
    while u128::from(timer::counter().wrapping_sub(start)) < steps {
        core::hint::spin_loop();
    }
}

/// One call to the firmware: function `function`, three arguments,
/// one answer - by the instruction the device tree named.
///
/// # Safety
/// `function` must be a PSCI function and the arguments what it takes:
/// the firmware does what it is asked.
pub(super) unsafe fn firmware(call: FirmwareCall, function: u64, first: u64, second: u64, third: u64) -> u64 {
    let answer: u64;
    // SAFETY: the caller's promise. The calling convention lets the
    // firmware change x0 to x17 and no more, which is no more than a
    // C function may ("clobber_abi").
    unsafe {
        match call {
            FirmwareCall::Hvc => asm!(
                "hvc #0",
                inout("x0") function => answer, inout("x1") first => _, inout("x2") second => _, inout("x3") third => _,
                clobber_abi("C"), options(nostack),
            ),
            FirmwareCall::Smc => asm!(
                "smc #0",
                inout("x0") function => answer, inout("x1") first => _, inout("x2") second => _, inout("x3") third => _,
                clobber_abi("C"), options(nostack),
            ),
        }
    }
    answer
}

/// Whether the firmware implements PSCI function `function`: asked by
/// PSCI_FEATURES, which PSCI 1.0 brought (no before it).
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

/// PSCI's SYSTEM_OFF or SYSTEM_RESET. Returns only if the firmware
/// refused; its answer.
pub fn system_power(call: FirmwareCall, reset: bool) -> u64 {
    let function = if reset { psci::SYSTEM_RESET } else { psci::SYSTEM_OFF };
    // SAFETY: a PSCI function that takes no arguments.
    unsafe { firmware(call, function, 0, 0, 0) }
}

/// Starts every other CPU the device tree lists, one after another,
/// and reports. Returns once each has either said it is awake or been
/// given up on.
///
/// # Safety
/// Once, on the boot CPU, after the interrupt controller and the timer
/// are set up and before any process exists.
pub unsafe fn start(machine: &Machine) {
    let boot = own_mpidr();
    MPIDRS[0].store(boot, Ordering::Relaxed);
    let plan = psci::plan(machine.cpus(), boot, MAX_CPUS);
    // The tree's list itself stops at a limit; the tree's count does not.
    let left_asleep = plan.left_asleep + machine.cpu_count.saturating_sub(machine.cpus().len());
    if left_asleep > 0 {
        kprintln!("[smp] {left_asleep} more CPU(s) than the {MAX_CPUS} this kernel uses: left asleep");
    }
    if plan.start.is_empty() {
        kprintln!("[smp] 1 CPU: no others to start");
        return;
    }
    let Some(call) = machine.firmware_call else {
        kprintln!(
            "[smp] {} more CPU(s) listed, but the device tree names no firmware (PSCI) to start them: staying with 1 CPU",
            plan.start.len()
        );
        return;
    };
    let by = match call {
        FirmwareCall::Hvc => "hvc",
        FirmwareCall::Smc => "smc",
    };
    // SAFETY: PSCI_VERSION takes no arguments and changes nothing.
    let Some((major, minor)) = psci::version(unsafe { firmware(call, psci::VERSION, 0, 0, 0) }) else {
        kprintln!("[smp] the firmware does not answer as PSCI (asked by {by}): staying with 1 CPU");
        return;
    };

    // Where a started CPU begins, and what it is handed: both as
    // physical addresses, and both where the low mapping it borrows
    // can reach - they are in the kernel's image.
    let entry = mmu::kernel_physical(secondary_start as *const () as u64);
    let prepared = mmu::kernel_physical(&raw const START as u64);
    assert!(
        mmu::early_reach().contains(&entry) && mmu::early_reach().contains(&prepared),
        "the kernel image runs over the end of the one GiB a starting CPU can see"
    );
    CALL.store(if call == FirmwareCall::Hvc { 1 } else { 2 }, Ordering::Relaxed);
    ENTRY.store(entry, Ordering::Relaxed);
    PREPARED.store(prepared, Ordering::Relaxed);
    let (tables, translation, control, memory_kinds, features, counter_access): (u64, u64, u64, u64, u64, u64);
    // SAFETY: reading six registers of this CPU; nothing changes.
    unsafe {
        asm!(
            "mrs {0}, ttbr1_el1", "mrs {1}, tcr_el1", "mrs {2}, sctlr_el1",
            "mrs {3}, mair_el1", "mrs {4}, cpacr_el1", "mrs {5}, cntkctl_el1",
            out(reg) tables, out(reg) translation, out(reg) control,
            out(reg) memory_kinds, out(reg) features, out(reg) counter_access,
            options(nomem, nostack, preserves_flags),
        );
    }
    // The tree only: the ASID is TTBR1's (TCR_EL1.A1, K94), and a CPU
    // starts under ASID 0, as the boot CPU did, whichever ASID this one
    // has now.
    START.tables.store(tables & 0x0000_FFFF_FFFF_FFFF, Ordering::Relaxed);
    // The boot CPU has its low half off (bit 7) unless a program is
    // running; the starting CPU needs it, for a moment.
    START.translation.store(translation & !(1 << 7), Ordering::Relaxed);
    START.control.store(control, Ordering::Relaxed);
    START.memory_kinds.store(memory_kinds, Ordering::Relaxed);
    START.features.store(features, Ordering::Relaxed);
    START.counter_access.store(counter_access, Ordering::Relaxed);

    // The kernel's numbers of the CPUs that woke, in order: CPU n is
    // the nth to answer, so the numbers have no holes even if a CPU
    // the tree lists stays silent.
    let mut awake = 1;
    let mut others = String::new();
    for (n, &name) in plan.start.iter().enumerate() {
        // From its own NUMA node (K256), where the tree says one.
        let node = node_of_mpidr(machine, name);
        let Some(stack) = mm::allocate_stack_on(node) else {
            kprintln!("[smp] no memory for CPU {awake}'s stack: not started");
            continue;
        };
        START.stack_top.store(stack.top(), Ordering::Relaxed);
        START.index.store(awake as u64, Ordering::Relaxed);
        STACK_TOPS[awake].store(stack.top(), Ordering::Relaxed);
        MPIDRS[awake].store(name, Ordering::Relaxed);
        // Release: the new CPU, reading this, also reads everything above.
        STATE.store(STARTING, Ordering::Release);
        clean_start();

        // SAFETY: CPU_ON with the name of a CPU the tree lists, the
        // address of code written to be started at, and the address
        // of what that code reads.
        match psci::cpu_on_result(unsafe { firmware(call, psci::CPU_ON, name, entry, prepared) }) {
            Ok(()) => {}
            Err(refusal) => {
                kprintln!("[smp] the firmware would not start the CPU named {name:#x}: {refusal:?}");
                continue; // the stack goes back: nobody is on it
            }
        }
        let answered = wait_for(STARTING) && wait_for(ARRIVED);
        // Awake or only slow, the CPU has its stack for as long as the
        // machine is on.
        core::mem::forget(stack);
        if answered && STATE.load(Ordering::Acquire) == REFUSED {
            // It halted on its own, having read all of START it reads:
            // the next CPU may be started, with the number it did not
            // take.
            say_refused(name);
        } else if answered {
            if !others.is_empty() {
                others.push_str(", ");
            }
            others.push_str(&alloc::format!("{awake}"));
            awake += 1;
        } else {
            kprintln!("[smp] the CPU named {name:#x} was started and did not answer: left out");
            // It may still come, late, reading START. Were START and
            // STATE made ready for the next CPU, it would take that
            // CPU's stack and number, and two CPUs would run on one
            // stack. So no other CPU is started.
            let left = plan.start.len() - 1 - n;
            if left > 0 {
                kprintln!("[smp] {left} more CPU(s) not started: what they start with may still be in use");
            }
            break;
        }
    }
    OTHERS.store(awake - 1, Ordering::Release);
    if awake == 1 {
        kprintln!("[smp] no other CPU answered: staying with 1 CPU");
        return;
    }
    kprintln!("[smp] {awake} CPUs awake: CPU {others} started by the firmware (PSCI {major}.{minor}, asked by {by})");
    // Each woken CPU's tier (K255): matched by MPIDR, since CPU n is
    // the nth to answer, not the firmware's nth. The device tree's
    // capacities first; without them, ACPI's GICC efficiency classes.
    let names: alloc::vec::Vec<u64> = MPIDRS[..awake].iter().map(|mpidr| mpidr.load(Ordering::Relaxed)).collect();
    let by_tree = kernel64::topology::tiers_of_started(machine.cpus(), machine.capacities(), &names).map(|tiers| (tiers, "the device tree's capacity-dmips-mhz"));
    let by_acpi = || {
        let gicc = GICC.lock();
        let (listed, ranks) = gicc.as_ref()?;
        kernel64::topology::tiers_of_started(listed, ranks, &names).map(|tiers| (tiers, "ACPI's GICC efficiency classes"))
    };
    if let Some((tiers, from)) = by_tree.or_else(by_acpi) {
        for (cpu, tier) in tiers.into_iter().enumerate() {
            TIERS[cpu].store(tier as u8, Ordering::Relaxed);
        }
        *TIERS_FROM.lock() = from;
    }
    count_together(awake);
}

/// What the boot CPU says of a CPU that refused itself (K94): it may
/// leak kernel memory (Meltdown) while the kernel's tables are not kept
/// from programs - decided on the boot CPU, which does not - or cannot
/// run with them kept apart (a ThunderX with erratum 27456). Linux
/// leaves such a CPU out when it comes late, and so does TheTaaJ.
fn say_refused(name: u64) {
    let midr = REFUSED_MIDR.load(Ordering::Acquire);
    let why = if super::split::decided() {
        "it cannot run with the kernel's tables kept from programs (a ThunderX with erratum 27456), and they are"
    } else {
        "it may leak kernel memory (Meltdown), and the boot CPU does not, so the kernel's tables are not kept from programs"
    };
    kprintln!("[smp] the CPU named {name:#x} (MIDR {midr:#010x}) left out (K94): {why}");
}

/// The MIDR_EL1 of the CPU that last refused itself, for the boot CPU's
/// line: the refusing CPU writes nothing else that is shared.
static REFUSED_MIDR: AtomicU64 = AtomicU64::new(0);

/// Waits, up to START_TIMEOUT_US, for the CPU being started to leave
/// state `from`; then gives up on it if it has not. True if it moved
/// on - it arrived, or is awake - false if it is now ABANDONED.
fn wait_for(from: usize) -> bool {
    let mut waited = 0;
    while STATE.load(Ordering::Acquire) == from && waited < START_TIMEOUT_US {
        delay_us(50);
        waited += 50;
    }
    // Giving up is a compare-and-exchange: it fails if the CPU
    // answered in this very moment, and then it did answer.
    STATE.compare_exchange(from, ABANDONED, Ordering::AcqRel, Ordering::Acquire).is_err()
}

/// Which CPUs share a core (K256), from each one's `MPIDR_EL1`: told to
/// the scheduler only if the register says there are hardware threads.
fn topology(cpus: usize) {
    use kernel64::topology::mpidr_core;
    let named: alloc::vec::Vec<(u64, bool)> = (0..cpus).map(|cpu| mpidr_core(MPIDRS[cpu].load(Ordering::Relaxed))).collect();
    if !named.iter().any(|&(_, threads)| threads) {
        return;
    }
    let mut cores = alloc::vec::Vec::new();
    for (cpu, &(core, _)) in named.iter().enumerate() {
        let index = cores.iter().position(|&known| known == core).unwrap_or_else(|| {
            cores.push(core);
            cores.len() - 1
        });
        crate::threads::set_core(cpu, index);
    }
    kprintln!("[smp] topology: {cpus} CPUs on {} cores (MPIDR_EL1's MT bit); an idle core is chosen before an idle sibling", cores.len());
}

/// The CPUs' tiers on a big.LITTLE machine (K255), told to the
/// scheduler as x86 tells it CPUID 0x1A's kinds: a woken thread goes to
/// an idle core of its tier first. Only when more than one tier is
/// among the CPUs that started - if every big core failed to start,
/// there is no choice to make and nothing is said.
fn kinds(cpus: usize) {
    use kernel64::topology::Tier;
    let tiers: alloc::vec::Vec<Tier> = TIERS[..cpus].iter().map(|tier| Tier::from_u8(tier.load(Ordering::Relaxed))).collect();
    let count = |wanted: Tier| tiers.iter().filter(|&&tier| tier == wanted).count();
    let (prime, mid, little) = (count(Tier::Prime), count(Tier::Mid), count(Tier::Little));
    if [prime, mid, little].iter().filter(|&&n| n > 0).count() < 2 {
        return;
    }
    for (cpu, &tier) in tiers.iter().enumerate() {
        crate::threads::set_tier(cpu, tier);
    }
    let from = *TIERS_FROM.lock();
    if mid == 0 {
        kprintln!("[smp] hybrid CPU: {prime} performance and {little} efficiency cores ({from}); background threads go to efficiency cores first, the rest to performance cores");
    } else {
        kprintln!("[smp] hybrid CPU: {prime} prime, {mid} mid and {little} little cores ({from}); background threads go to little cores first, the rest to prime cores, then mid ones");
    }
}

/// Lets the started CPUs into the scheduler: gives it an idle thread
/// for each, and tells them. Returns when every one has its timer
/// running. Before this they wait; after it, any thread may run on any
/// of them.
///
/// The NUMA node of the CPU the tree names `mpidr` (K256): its node's
/// `numa-node-id`.
fn node_of_mpidr(machine: &Machine, mpidr: u64) -> Option<usize> {
    // The affinity fields only: a CPU's own register has bit 31 (RES1)
    // and the MT and U bits beside them; the tree's `reg` has neither.
    const AFFINITY: u64 = 0xFF_00FF_FFFF;
    let place = machine.cpus().iter().position(|&listed| listed & AFFINITY == mpidr & AFFINITY)?;
    machine.cpu_nodes().get(place).copied().flatten().map(|node| node as usize)
}

/// The distances the tree's map gave (`numa_memory`), for the
/// scheduler's lists once the CPUs are known (`numa`).
static DISTANCES: SpinLock<Option<kernel64::topology::Slit>> = SpinLock::new(None);

/// Where memory is, by NUMA node (K256), from the device tree: each
/// memory node's `numa-node-id`, and the `numa-distance-map-v1` node's
/// `distance-matrix` - Linux's binding, what QEMU's `-numa` writes.
/// Told to the frame allocator and the frame lists before the other
/// CPUs start, so that their stacks come from their nodes. Nothing
/// unless memory is on two nodes or more.
pub fn numa_memory(machine: &Machine, tree: Option<&kernel64::devicetree::Tree>) {
    use alloc::vec::Vec;
    let ranges: Vec<(u64, u64, u32)> = machine
        .memory()
        .iter()
        .zip(machine.memory_nodes())
        .filter_map(|(range, node)| Some((range.start, range.start.saturating_add(range.size), (*node)?)))
        .collect();
    let mut nodes: Vec<u32> = ranges.iter().map(|&(_, _, node)| node).chain(machine.cpu_nodes().iter().filter_map(|&node| node)).collect();
    nodes.sort_unstable();
    nodes.dedup();
    if nodes.len() < 2 || ranges.is_empty() {
        return;
    }
    let triples: Option<Vec<(u32, u32, u32)>> = tree.and_then(|tree| tree.compatible("numa-distance-map-v1")).map(|map| {
        let mut cells = map.numbers("distance-matrix");
        let mut triples = Vec::new();
        while let (Some(from), Some(to), Some(distance)) = (cells.next(), cells.next(), cells.next()) {
            triples.push((from, to, distance));
        }
        triples
    });
    let slit = triples.as_deref().and_then(kernel64::topology::Slit::from_tree);
    if triples.is_some() && slit.is_none() {
        kprintln!("[numa] the device tree's distance map refused (a node past 63, or distances the binding forbids)");
    }
    mm::numa_tell_memory(&ranges, &nodes, slit.as_ref(), "device tree", "distance map");
    if let Some(node) = node_of_mpidr(machine, own_mpidr()) {
        mm::NODE_LISTS.set_cpu(0, node as u32);
    }
    *DISTANCES.lock() = slit;
}

/// Each started CPU's NUMA node (K256), from the tree, told to the
/// scheduler (a woken thread prefers its node, then the nearest by
/// the distance map) and to the frame lists. After `release`.
pub fn numa(machine: &Machine) {
    use alloc::vec::Vec;
    if !mm::NODE_LISTS.is_on() {
        return;
    }
    let cpus = OTHERS.load(Ordering::Acquire) + 1;
    let mut cpu_nodes = Vec::new();
    for cpu in 0..cpus {
        let mpidr = MPIDRS[cpu].load(Ordering::Relaxed);
        if let Some(node) = node_of_mpidr(machine, mpidr) {
            crate::threads::set_node(cpu, node);
            mm::NODE_LISTS.set_cpu(cpu, node as u32);
            cpu_nodes.push(node as u32);
        }
    }
    mm::numa_tell_cpus(cpus);
    cpu_nodes.sort_unstable();
    cpu_nodes.dedup();
    // As x86-64's SLIT (slit-1): lists only with three CPU nodes or more.
    if cpu_nodes.len() >= 3 {
        if let Some(slit) = DISTANCES.lock().as_ref() {
            for &node in &cpu_nodes {
                let nearer: Vec<usize> = slit.nearest_first(node, &cpu_nodes).into_iter().map(|n| n as usize).collect();
                crate::threads::set_nearer(node as usize, &nearer);
            }
            kprintln!("[smp] NUMA: distance map of {0}x{0} distances used; a woken thread tries the nearest other nodes first", slit.localities());
        }
    }
}

/// Called once by the boot CPU, after `threads::init`.
pub fn release() {
    let others = OTHERS.load(Ordering::Acquire);
    if others == 0 {
        return;
    }
    crate::threads::add_cpus(others);
    topology(others + 1);
    kinds(others + 1);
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

/// Interrupts the CPUs in `cpus` (by the kernel's numbers)
/// so that they look at the scheduler's queue. Returns at once.
pub fn poke(cpus: kernel64::smp::CpuSet) {
    // `enumerate` gives each element with its position: the CPU's
    // number, and the name the hardware knows it by.
    for (cpu, mpidr) in MPIDRS.iter().enumerate() {
        if cpus.contains(cpu) {
            gic::send(cpu, mpidr.load(Ordering::Relaxed), SOFTWARE_RESCHEDULE);
        }
    }
}

/// The state dump (K222): the other CPUs asked by a pseudo-NMI
/// (k223-arm-1) - the "dump" software interrupt, at a priority the
/// kernel's "interrupts off" lets through - so one stuck with its
/// interrupts off still answers, as x86's NMI does. Without pseudo-NMIs
/// (a GICv2, `pseudo_nmi=0`) they are not asked, and the dump says so.
///
/// Not a CPU switched off (K256, k223-arm-2): it cannot answer, and the
/// request would stay pending in its redistributor until it came back
/// (`wake_v3` clears it there, for one sent as it was going off).
pub fn nmi_others_for_dump() -> bool {
    if !super::pnmi::on() {
        return false;
    }
    let this = super::cpu();
    let running = OTHERS.load(Ordering::Acquire) + 1;
    let asked = crate::threads::to_ask(kernel64::smp::CpuSet::first(running), this);
    for (cpu, mpidr) in MPIDRS.iter().enumerate().take(running) {
        if asked.contains(cpu) {
            gic::send(cpu, mpidr.load(Ordering::Relaxed), SOFTWARE_DUMP);
        }
    }
    true
}

/// The software interrupts this CPU takes from the others: enabled at
/// each start (a CPU switched off loses them). The dump's only with
/// pseudo-NMIs, the only way it is sent.
pub fn enable_software_interrupts() {
    gic::enable(SOFTWARE_RESCHEDULE);
    gic::enable(SOFTWARE_STOP);
    if super::pnmi::on() {
        gic::enable(SOFTWARE_DUMP);
    }
}

/// Tells every other CPU to stop, for good. Does not wait for them.
/// (The line was above nmi_others_for_dump since watchdog-1; put back
/// at night-b17's merge.)
pub fn stop_others() {
    let this = super::cpu();
    let running = OTHERS.load(Ordering::Acquire) + 1;
    for (cpu, mpidr) in MPIDRS.iter().enumerate().take(running) {
        if cpu != this {
            gic::send(cpu, mpidr.load(Ordering::Relaxed), SOFTWARE_STOP);
        }
    }
}

/// The first Rust a started CPU runs: called by `secondary_start`, on
/// this CPU's own stack, with the kernel's tables, at a high address.
/// Interrupts are off. `index` is the kernel's number for this CPU,
/// which `super::cpu()` already returns.
#[no_mangle]
extern "C" fn secondary_main(index: u64) -> ! {
    // First, before anything shared is touched (the console, the
    // interrupt controller, memory): is this CPU still wanted? One the
    // boot CPU gave up on stops here, silently - by `halt_unready`, not
    // `halt_forever`: with pseudo-NMIs on, that one masks by ICC_PMR_EL1,
    // which this CPU may not be able to reach yet (k223-arm-2).
    if STATE.compare_exchange(STARTING, ARRIVED, Ordering::AcqRel, Ordering::Acquire).is_err() {
        super::halt_unready();
    }
    // Wanted: the GIC's system registers on, before anything here can
    // mask interrupts by priority - a panic's console lock, a fault's
    // report, `halt_forever` (k223-arm-2: on a real GICv3 an access to
    // ICC_PMR_EL1 before SRE is set is UNDEFINED; QEMU's and KVM's CPUs
    // have SRE set from the start). A CPU switched on again (K256)
    // comes this way too, its registers reset by the firmware.
    super::pnmi::system_registers_here();
    // Then, still touching nothing shared: may this CPU run with the
    // kernel's tables as the boot CPU decided them (K94, k94-a64-2)?
    // On a big.LITTLE part (an SDM845's silver cores safe, its gold
    // ones not) the boot CPU may have decided for a core unlike this
    // one. Asked again when it is brought back (K256): this is that
    // path too. The boot CPU says why; this one halts, as one too late.
    if let Some(midr) = super::split::refused() {
        REFUSED_MIDR.store(midr, Ordering::Relaxed);
        // Release: the boot CPU, seeing REFUSED, sees the MIDR too.
        // (If it was given up on meanwhile, this fails, and the boot
        // CPU has already said it did not answer.)
        let _ = STATE.compare_exchange(ARRIVED, REFUSED, Ordering::AcqRel, Ordering::Acquire);
        // k223-arm-2's halt for a CPU that is not the kernel's: its
        // vectors are not set yet (stack-night-1, where the two met).
        super::halt_unready();
    }
    // SAFETY: this CPU is being set up for the first time, with
    // interrupts off; the low half was needed only to get here.
    unsafe {
        // From here a fault on this CPU is a message, as on the first.
        vectors::init();
        // The debugger's registers unlocked, and off (K262).
        super::debugregs::init_this_cpu();
        // Its features into what programs are shown (K181). The CPUs
        // start before the first program; one brought back later
        // (K256) is the same CPU, with the same features.
        super::id_registers::note_this_cpu();
        // PAN, as on the boot CPU (K84).
        let _ = super::mmu::enable_pan();
        mmu::low_half_off();
        gic::init_here(index as usize);
    }
    // The access flag set by this CPU too, or reclaim's recency off for
    // all (reclaim-recency-1): it took the boot CPU's TCR_EL1.HA, which
    // a core without FEAT_HAFDBS (a big.LITTLE part's other kind) does
    // not have. Its HA cleared, and every page in turn from now on.
    // SAFETY: this CPU, interrupts off, before it runs any thread.
    let hardware_access_flag = unsafe { super::mmu::hardware_access_flag_here() };
    let again = if UP_BEFORE[index as usize].load(Ordering::Acquire) { " again (K256)" } else { "" };
    kprintln!("[smp] CPU {} awake{again}: named {:#x}, stack below {:#x}", super::cpu(), psci::name(own_mpidr()), START.stack_top.load(Ordering::Relaxed));
    if !hardware_access_flag && kernel64::memory::clock::recency() {
        kprintln!("[smp] CPU {} does not set the access flag itself: {}", super::cpu(), kernel64::memory::clock::set_recency(false));
    }
    // Release: the boot CPU, seeing this, also sees everything above.
    if STATE.compare_exchange(ARRIVED, AWAKE, Ordering::AcqRel, Ordering::Acquire).is_err() {
        // The boot CPU gave up waiting while this one set itself up,
        // and has gone on without it.
        kprintln!("[smp] ...too late: the boot CPU had stopped waiting. Halted.");
        super::halt_forever();
    }

    let index = index as usize;
    if UP_BEFORE[index].load(Ordering::Acquire) {
        come_back(index);
    }
    UP_BEFORE[index].store(true, Ordering::Release);

    count();
    while !RELEASED.load(Ordering::Acquire) {
        core::hint::spin_loop();
    }
    // SAFETY: once, here, interrupts off, the controller's part for
    // this CPU set up above.
    unsafe { timer::start_here() };
    // The interrupts other CPUs send this one.
    enable_software_interrupts();
    IDLING.fetch_add(1, Ordering::Release);
    // Interrupts are still off; the idle loop turns them on as it
    // waits, and the first timer tick may already bring a thread.
    crate::threads::run_idle()
}

// ---- switched off and on again (K256) --------------------------------------

/// Cleans `START` out of this CPU's cache to where a CPU with its MMU
/// off reads it (the point of coherency): such a CPU does not look in
/// the caches. Emulators have none to clean; a real machine may.
fn clean_start() {
    let start = &raw const START as u64;
    let end = start + core::mem::size_of::<Start>() as u64;
    // The smallest cache line there is: cleaning a line twice is harmless.
    let mut line = start & !63;
    while line < end {
        // SAFETY: cleans (writes back) a line of the kernel's own data; changes nothing.
        unsafe { asm!("dc civac, {}", in(reg) line, options(nostack, preserves_flags)) };
        line += 64;
    }
    // SAFETY: a barrier.
    unsafe { asm!("dsb sy", options(nostack, preserves_flags)) };
}

/// Whether CPUs can be switched off here: a firmware to ask.
pub fn can_power_off() -> bool {
    firmware_call().is_some()
}

/// PSCI's CPU_OFF for the CPU that calls it, interrupts masked, its
/// timer and its side of the controller off. Returns only if the
/// firmware refused: why.
pub fn power_off() -> psci::Refusal {
    let Some(call) = firmware_call() else { return psci::Refusal::NotSupported };
    // SAFETY: CPU_OFF takes no arguments; this CPU runs nothing anyone
    // needs (the caller's promise), and starts again, if ever, at
    // `secondary_start` with its stack from the top.
    psci::cpu_off_refusal(unsafe { firmware(call, psci::CPU_OFF, 0, 0, 0) })
}

/// Waits, up to a second, for the firmware to say that CPU `cpu` is off
/// (AFFINITY_INFO): its CPU_OFF has finished. What it said last.
pub fn wait_until_off(cpu: usize) -> Result<psci::Power, psci::Refusal> {
    let Some(call) = firmware_call() else { return Err(psci::Refusal::NotSupported) };
    let name = MPIDRS[cpu].load(Ordering::Relaxed);
    let mut waited = 0;
    loop {
        // SAFETY: AFFINITY_INFO asks; it changes nothing.
        let power = psci::affinity_info(unsafe { firmware(call, psci::AFFINITY_INFO, name, 0, 0) });
        if power != Ok(psci::Power::On) || waited >= 1_000_000 {
            return power;
        }
        delay_us(100);
        waited += 100;
    }
}

/// Switches CPU `cpu`, which switched itself off, on again: CPU_ON with
/// its stack and number, then the whole start of a CPU again (its side
/// of the controller, its timer, its software interrupts). Returns once
/// it is about to idle, or why it is not.
pub fn power_on(cpu: usize) -> Result<(), psci::Refusal> {
    let call = firmware_call().ok_or(psci::Refusal::NotSupported)?;
    let _one = STARTING_ONE.lock();
    let name = MPIDRS[cpu].load(Ordering::Relaxed);
    START.stack_top.store(STACK_TOPS[cpu].load(Ordering::Relaxed), Ordering::Relaxed);
    START.index.store(cpu as u64, Ordering::Relaxed);
    BACK[cpu].store(false, Ordering::Relaxed);
    STATE.store(STARTING, Ordering::Release);
    clean_start();
    let (entry, prepared) = (ENTRY.load(Ordering::Relaxed), PREPARED.load(Ordering::Relaxed));
    let mut tries = 0;
    loop {
        // SAFETY: as at `start`: a CPU the kernel started once, the
        // same code, what it reads made ready above.
        match psci::on_again(unsafe { firmware(call, psci::CPU_ON, name, entry, prepared) }) {
            psci::OnAgain::Starting | psci::OnAgain::Pending => break,
            // Its CPU_OFF is still under way: once it is off, again.
            psci::OnAgain::NotOffYet if tries < 3 => {
                tries += 1;
                let _ = wait_until_off(cpu);
            }
            psci::OnAgain::NotOffYet => return Err(psci::Refusal::AlreadyOn),
            psci::OnAgain::Refused(why) => return Err(why),
        }
    }
    if !(wait_for(STARTING) && wait_for(ARRIVED)) {
        // Late, it halts where it is (`secondary_main`): not started.
        return Err(psci::Refusal::InternalFailure);
    }
    if STATE.load(Ordering::Acquire) == REFUSED {
        // The same CPU as before cannot have changed its mind; but
        // should the firmware have put another core behind the name,
        // it is checked as at the first start (K94).
        say_refused(name);
        return Err(psci::Refusal::Denied);
    }
    let mut waited = 0;
    while !BACK[cpu].load(Ordering::Acquire) && waited < START_TIMEOUT_US {
        delay_us(50);
        waited += 50;
    }
    if BACK[cpu].load(Ordering::Acquire) { Ok(()) } else { Err(psci::Refusal::InternalFailure) }
}

/// A CPU switched on again, set up by `secondary_main` as at its first
/// start: it counts nothing and waits for no one, but sets up its timer
/// and the software interrupts again (switched off, it lost them), and
/// is its idle thread again, from the top of the same stack.
fn come_back(cpu: usize) -> ! {
    super::spec::cpu_started_again(cpu);
    // SAFETY: as at the first start: interrupts off, the controller's
    // part for this CPU set up again by `init_here`.
    unsafe { timer::start_here() };
    enable_software_interrupts();
    BACK[cpu].store(true, Ordering::Release);
    crate::threads::run_idle()
}

// ---- proof that they run at the same time --------------------------------
// The same proof as on the PC (arch/x86_64/smp.rs), by the same means.

/// How many times each CPU adds one.
const ROUNDS: u64 = 100_000;

static GO: AtomicBool = AtomicBool::new(false);
static FINISHED: AtomicUsize = AtomicUsize::new(0);
/// A number that only the holder of the lock may change.
static LOCKED: SpinLock<u64> = SpinLock::new(0);
/// The same number with nothing guarding it. An AtomicU64 only so that
/// Rust allows sharing it at all; it is used as a plain variable would
/// be - read, add one, write back, as three separate steps.
static UNLOCKED: AtomicU64 = AtomicU64::new(0);

/// What every CPU does: add one, ROUNDS times, to both numbers.
fn count() {
    while !GO.load(Ordering::Acquire) {
        core::hint::spin_loop();
    }
    for _ in 0..ROUNDS {
        *LOCKED.lock() += 1;
        // Between the read and the write another CPU may do both: its
        // addition is then written over, and lost.
        let seen = UNLOCKED.load(Ordering::Relaxed);
        UNLOCKED.store(seen + 1, Ordering::Relaxed);
    }
    FINISHED.fetch_add(1, Ordering::Release);
}

/// Has all `cpus` CPUs count at once, and says what came of it. With a
/// lock every addition must be there; that is the test.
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
