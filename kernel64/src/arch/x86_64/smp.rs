//! Starting the other CPUs.
//!
//! When the kernel begins, one CPU is running it. The others are powered
//! but idle, waiting for a message through their local APICs. This file
//! sends it, and holds the code each one runs first.
//!
//! The difficulty is where a CPU starts: exactly where the boot CPU
//! started when the machine was switched on - in 16-bit real mode, as an
//! 8086 would, able to reach 1 MiB of memory, with no page tables and no
//! stack. The boot CPU had a bootloader to bring it from there to 64-bit
//! mode. The others have only the kernel, so the kernel carries a small
//! bootloader of its own for them: the *trampoline*, below.
//!
//!   boot CPU                              a CPU being started
//!   --------                              -------------------
//!   copy the trampoline to a page
//!   below 1 MiB; write into it the
//!   page tables, stack and function
//!   the new CPU is to use
//!   send INIT, wait 10 ms                 resets, waits
//!   send STARTUP(page)                    begins at page:0000, real mode
//!   wait for it to say "awake"            trampoline: real mode ->
//!                                           protected mode -> long mode
//!                                         jumps to `ap_main`, in the
//!                                           kernel, on its own stack
//!                                         loads its GDT, TSS, the IDT;
//!                                           says "awake"
//!   next CPU
//!
//! One at a time: the trampoline page holds *one* stack pointer.
//!
//! The firmware's name for these CPUs is "application processors" (AP),
//! and for the first one "bootstrap processor" (BSP); hence `ap_main`.
//!
//! What the started CPUs do afterwards: they prove they can run kernel
//! code alongside the boot CPU (`count_together`), and wait. When the
//! boot CPU has set up threads and calls `release`, each starts its own
//! timer and becomes its idle thread - from then on it runs whatever
//! the scheduler gives it (threads.rs).

use core::arch::global_asm;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicU32, AtomicUsize, Ordering};

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use kernel64::acpi::Madt;
use kernel64::memory::addr::{phys_to_virt, PhysAddr, VirtAddr, PAGE_SIZE};
use kernel64::paging::{Flags, PageSize, PageTables};
use kernel64::smp::{self, MAX_CPUS};
use kernel64::sync::SpinLock;

use super::gdt::{self, CpuTables};
use super::mmu::{self, Control};
use super::percpu::{self, PerCpu};
use super::{apic, idt, platform, syscall};
use crate::mm;

// The trampoline. It is assembled into the kernel like everything else,
// but never runs where the linker put it: it is data there, copied to
// low memory and run from the copy. So it cannot name its own labels by
// address - the linker's addresses are wrong for the copy - and works
// out where it is instead: real mode starts it with CS = page / 16, so
// CS * 16 is the address of its first byte, kept in EBX from the first
// instructions to the last. Every label is then "EBX + how far the
// label is from the start", and that distance the assembler knows.
//
// AT&T syntax (source first, destination second, `%` before registers),
// because that is the syntax in which LLVM's assembler knows 16-bit
// code best.
//
// It climbs through three modes, and each step is one bit and one jump:
//
//   real mode       16-bit. Set CR0.PE (protection enable), and jump to
//                   a 32-bit code segment: the jump is what loads CS,
//                   and CS is what says how instructions are decoded.
//   protected mode  32-bit, no paging. 64-bit mode exists only with
//                   paging, so: CR4.PAE, CR3 = the page tables, EFER.LME
//                   (long mode enable), then CR0.PG (paging). Now the
//                   CPU is in long mode but still decoding 32-bit code,
//                   at the same address - which is why the tables must
//                   map this page at its own address.
//   long mode       jump to a 64-bit code segment. Take the stack, call
//                   the kernel.
global_asm!(
    r#"
    .pushsection .rodata.ap_trampoline, "a"
    .balign 16
    .global ap_trampoline_start
    .global ap_trampoline_end
    .global ap_trampoline_cr3
    .global ap_trampoline_efer
    .global ap_trampoline_cr4
    .global ap_trampoline_stack
    .global ap_trampoline_entry
    .global ap_trampoline_argument

    .code16
ap_trampoline_start:
    cli
    cld
    xorl    %ebx, %ebx
    movw    %cs, %bx
    shll    $4, %ebx                # EBX = where this page is
    movw    %cs, %ax
    movw    %ax, %ds                # data is in the same page as code

    # The three places that need a full address, filled in now that it
    # is known: where the GDT is, and the two jumps.
    leal    (2f - ap_trampoline_start)(%ebx), %eax
    movl    %eax, (3f + 2 - ap_trampoline_start)
    leal    (6f - ap_trampoline_start)(%ebx), %eax
    movl    %eax, (4f - ap_trampoline_start)
    leal    (7f - ap_trampoline_start)(%ebx), %eax
    movl    %eax, (5f - ap_trampoline_start)

    lgdtl   (3f - ap_trampoline_start)
    movl    %cr0, %eax
    orl     $1, %eax                # PE
    movl    %eax, %cr0
    ljmpl   *(4f - ap_trampoline_start)

    .code32
6:
    movw    $0x10, %ax
    movw    %ax, %ds
    movw    %ax, %es
    movw    %ax, %ss
    # PAE, and LA57 if the boot CPU walks five levels (K205): the boot
    # CPU's bits, from ap_trampoline_cr4. Only those two: the rest of
    # CR4 is copied once in long mode (mmu::set_control).
    movl    (ap_trampoline_cr4 - ap_trampoline_start)(%ebx), %eax
    movl    %eax, %cr4
    movl    (ap_trampoline_cr3 - ap_trampoline_start)(%ebx), %eax
    movl    %eax, %cr3
    movl    $0xC0000080, %ecx       # EFER
    movl    (ap_trampoline_efer - ap_trampoline_start)(%ebx), %eax
    xorl    %edx, %edx
    wrmsr
    movl    %cr0, %eax
    orl     $0x80000000, %eax       # PG
    movl    %eax, %cr0
    ljmpl   *(5f - ap_trampoline_start)(%ebx)

    .code64
7:
    movl    %ebx, %ebx              # the top half of RBX is not promised to be 0
    movq    (ap_trampoline_stack - ap_trampoline_start)(%rbx), %rsp
    movq    (ap_trampoline_argument - ap_trampoline_start)(%rbx), %rdi
    movq    (ap_trampoline_entry - ap_trampoline_start)(%rbx), %rax
    xorl    %ebp, %ebp
    callq   *%rax
8:  cli
    hlt
    jmp     8b

    # A GDT for the climb only: flat 32-bit code and data, and 64-bit
    # code. The kernel's own replaces it within a few instructions.
    .balign 8
2:  .quad   0
    .quad   0x00CF9A000000FFFF      # 0x08: 32-bit code
    .quad   0x00CF92000000FFFF      # 0x10: data
    .quad   0x00AF9A000000FFFF      # 0x18: 64-bit code
3:  .word   31                      # what lgdt reads: size - 1, address
    .long   0
4:  .long   0                       # a far pointer: address, then segment
    .word   0x08
5:  .long   0
    .word   0x18

    # What the boot CPU fills in before each start.
    .balign 8
ap_trampoline_cr3:      .quad 0
ap_trampoline_efer:     .quad 0
ap_trampoline_cr4:      .quad 0
ap_trampoline_stack:    .quad 0
ap_trampoline_entry:    .quad 0
ap_trampoline_argument: .quad 0
ap_trampoline_end:
    .popsection
    .code64
"#,
    options(att_syntax)
);

extern "C" {
    static ap_trampoline_start: u8;
    static ap_trampoline_end: u8;
    static ap_trampoline_cr3: u8;
    static ap_trampoline_efer: u8;
    static ap_trampoline_cr4: u8;
    static ap_trampoline_stack: u8;
    static ap_trampoline_entry: u8;
    static ap_trampoline_argument: u8;
}

/// EFER.LMA: "long mode is active". The CPU sets it; it is not ours to
/// write.
const EFER_LMA: u64 = 1 << 10;

/// How long a CPU gets to arrive after being told to start, and again
/// to finish setting itself up. A working one takes microseconds; this
/// is for one that never will. It is long because a virtual CPU can
/// stand still for a second or more when its host is busy (the night
/// test saw 1.2 s), and one that comes late is lost: no other CPU is
/// started after it (see `start`). Only a dead CPU costs the wait, once.
const START_TIMEOUT_US: u64 = 5_000_000;

/// Everything a new CPU is handed. Made by the boot CPU, never freed.
struct Start {
    tables: *mut CpuTables,
    block: *mut PerCpu,
    double_fault_stack: u64,
    stack_top: u64,
    control: Control,
    /// STARTING until the new CPU says ARRIVED (its first act, before it
    /// touches anything shared) or the boot CPU, tired of waiting, says
    /// ABANDONED; then ARRIVED until the CPU, set up, says AWAKE, or the
    /// boot CPU says ABANDONED. Whoever changes it first wins, so the
    /// two always agree on whether this CPU is in use, and a CPU that
    /// comes too late does nothing at all - not even take memory.
    state: AtomicUsize,
}

const STARTING: usize = 0;
const AWAKE: usize = 1;
const ABANDONED: usize = 2;
const ARRIVED: usize = 3;

/// How many CPUs besides the boot CPU are awake.
/// Where to send a message for each CPU, by the kernel's number for
/// it: its local APIC id. Filled in as the CPUs answer.
static APIC_IDS: [AtomicU32; MAX_CPUS] = [const { AtomicU32::new(0) }; MAX_CPUS];
/// How many of APIC_IDS are filled in: the boot CPU, and every CPU that
/// has answered so far.
static ANSWERED: AtomicUsize = AtomicUsize::new(0);

/// CPU `cpu`'s local APIC id, counted round the CPUs that have
/// answered (`cpu` 5 of 4 is CPU 1): where a device's message for it
/// goes (K79). None before any has.
pub fn apic_id_of(cpu: usize) -> Option<u32> {
    let answered = ANSWERED.load(Ordering::Acquire);
    (answered > 0).then(|| APIC_IDS[kernel64::smp::entry_cpu(cpu, answered)].load(Ordering::Relaxed))
}

/// The kernel's number of the CPU a device's message for `cpu` goes to
/// (`apic_id_of`'s count round the CPUs); None before any has answered.
pub fn message_cpu(cpu: usize) -> Option<usize> {
    let answered = ANSWERED.load(Ordering::Acquire);
    (answered > 0).then(|| kernel64::smp::entry_cpu(cpu, answered))
}

/// How many CPUs this kernel started, the boot CPU among them: the
/// kernel's numbers 0 to this, less one.
pub fn started_cpus() -> usize {
    ANSWERED.load(Ordering::Acquire).max(1)
}

/// Sends a non-maskable interrupt to every CPU this kernel started but
/// this one - to stop them (`stop_other_cpus`). Only those: the CPUs it
/// left asleep are the firmware's, and an NMI is a triple fault there
/// (kernel64::smp::nmi_message). Nor one switched off (K256): it is in
/// INIT's wait for a SIPI, runs nothing, and has nothing to stop or
/// say. Nothing happens before the APIC is mapped: no other CPU runs
/// then.
pub fn nmi_others() {
    let Some(me) = apic::local_id_if_mapped() else { return };
    for (cpu, id) in APIC_IDS.iter().take(ANSWERED.load(Ordering::Acquire)).enumerate() {
        let id = id.load(Ordering::Relaxed);
        if id != me && crate::threads::cpu_state(cpu) != kernel64::hotplug::State::Off {
            apic::nmi(id);
        }
    }
}

/// The state dump (K222): an NMI to every other CPU this kernel
/// started, as `nmi_others`, for each to write down where it was. True:
/// they were asked.
pub fn nmi_others_for_dump() -> bool {
    nmi_others();
    true
}

/// This CPU's number, from its APIC's ID - for an NMI, where GS may be
/// a program's and `cpu()` cannot be used. None if not found.
pub fn cpu_by_apic() -> Option<usize> {
    let me = apic::local_id_if_mapped()?;
    APIC_IDS.iter().take(ANSWERED.load(Ordering::Acquire)).position(|id| id.load(Ordering::Relaxed) == me)
}

/// Interrupts each CPU in `cpus`, so that it chooses
/// again which thread to run. May be called with interrupts off and
/// locks held: it waits only for each message to leave this CPU's
/// APIC, never for the other CPU to take it.
pub fn poke(cpus: kernel64::smp::CpuSet) {
    let message = smp::interrupt_message(platform::RESCHEDULE_VECTOR);
    // The set's CPUs only (sched-32): it is one or two, APIC_IDS MAX_CPUS.
    for id in cpus.iter().filter_map(|cpu| APIC_IDS.get(cpu)) {
        apic::send(id.load(Ordering::Relaxed), message);
    }
}

/// Sends TLB_VECTOR to each CPU in `cpus`: each
/// forgets what it remembered of the tables it runs (tlb.rs).
pub fn send_tlb_flush(cpus: kernel64::smp::CpuSet) {
    let message = smp::interrupt_message(platform::TLB_VECTOR);
    // The set's CPUs only (sched-32): it is one or two, APIC_IDS MAX_CPUS.
    for id in cpus.iter().filter_map(|cpu| APIC_IDS.get(cpu)) {
        apic::send(id.load(Ordering::Relaxed), message);
    }
}

static OTHERS: AtomicUsize = AtomicUsize::new(0);
/// Set by `release`: the scheduler is ready for them.
static RELEASED: AtomicBool = AtomicBool::new(false);
/// How many of them have started their timers and begun to idle.
static IDLING: AtomicUsize = AtomicUsize::new(0);

/// Writes `value` into the copy of the trampoline at `page`, at the
/// field whose place in the original is `field`.
///
/// # Safety
/// `page` holds a copy of the trampoline, reached through the direct
/// map; `field` is one of its eight-byte fields.
unsafe fn set_field(page: u64, field: *const u8, value: u64) {
    let offset = field as u64 - &raw const ap_trampoline_start as u64;
    phys_to_virt(PhysAddr::new(page + offset)).as_mut_ptr::<u64>().write_unaligned(value);
}

/// The page S3's waking vector points to (suspend-1): this trampoline
/// again, which firmware enters in real mode on the way back from S3 as
/// an AP is entered at its start - the boot CPU then climbs to long
/// mode and calls `entry(argument)` on `stack`. The low page is the
/// one the APs started in (free once they have); the climb's tables are
/// made once and kept. None if there is no low page or no memory.
pub fn wake_trampoline(entry: u64, argument: u64, stack: u64) -> Option<u64> {
    static CLIMB: AtomicU64 = AtomicU64::new(0);
    let page = mm::low_page()?;
    let mut root = CLIMB.load(Ordering::Relaxed);
    if root == 0 {
        let climb = mm::with_memory(|kernel, frames| {
            // SAFETY: as in `start`: the direct map and the kernel's half.
            let mut tables = unsafe { PageTables::new_user(frames, mm::DIRECT_MAP, kernel)? };
            match tables.map(VirtAddr::new(page), PhysAddr::new(page), PageSize::Size4K, Flags::WRITABLE, frames) {
                Ok(()) => Some(tables),
                Err(_) => {
                    tables.destroy(frames);
                    None
                }
            }
        })?;
        if climb.root().as_u64() >= 1 << 32 {
            mm::with_frames(|frames| climb.destroy(frames));
            return None;
        }
        root = climb.root().as_u64();
        CLIMB.store(root, Ordering::Relaxed);
        // Kept for every later suspend: its frames are never given back.
        core::mem::forget(climb);
    }
    let trampoline = &raw const ap_trampoline_start;
    let length = &raw const ap_trampoline_end as usize - trampoline as usize;
    let control = mmu::control();
    const CR4_PAE: u64 = 1 << 5;
    const CR4_LA57: u64 = 1 << 12;
    // SAFETY: the low page is reserved for this trampoline, reached
    // through the direct map; no AP is starting (they all have).
    unsafe {
        phys_to_virt(PhysAddr::new(page)).as_mut_ptr::<u8>().copy_from_nonoverlapping(trampoline, length);
        set_field(page, &raw const ap_trampoline_cr3, root);
        set_field(page, &raw const ap_trampoline_efer, control.efer & !EFER_LMA);
        set_field(page, &raw const ap_trampoline_cr4, CR4_PAE | (control.cr4 & CR4_LA57));
        set_field(page, &raw const ap_trampoline_stack, stack);
        set_field(page, &raw const ap_trampoline_entry, entry);
        set_field(page, &raw const ap_trampoline_argument, argument);
    }
    Some(page)
}

/// Starts every CPU the firmware listed, one after another, and reports.
/// Returns once each has either said it is awake or been given up on.
///
/// # Safety
/// Once, on the boot CPU, after `platform::init` (the local APIC and
/// the TSC's speed are needed) and before any process exists.
pub unsafe fn start(madt: &Madt) {
    let plan = smp::plan(&madt.processors, apic::local_id(), MAX_CPUS);
    APIC_IDS[0].store(apic::local_id(), Ordering::Relaxed);
    ANSWERED.store(1, Ordering::Release);
    if plan.left_asleep > 0 {
        kprintln!("[smp] {} more CPU(s) than the {MAX_CPUS} this kernel uses: left asleep", plan.left_asleep);
    }
    if plan.cpus.len() == 1 {
        kprintln!("[smp] 1 CPU: no others to start");
        return;
    }

    let trampoline = &raw const ap_trampoline_start;
    let length = &raw const ap_trampoline_end as usize - trampoline as usize;
    assert!(length <= PAGE_SIZE as usize, "the trampoline has outgrown its page");
    let Some(page) = mm::low_page() else {
        kprintln!("[smp] no free page below 1 MiB to start a CPU in: staying with 1 CPU");
        return;
    };
    let startup = smp::startup_message(page).expect("mm::low_page gave a page no CPU can start in");

    // An address space for the climb: the kernel's half, as every
    // process has it, plus the trampoline's page at its own address -
    // which is in the half that belongs to programs, so it cannot go in
    // the kernel's own tables. The new CPU uses this for a few dozen
    // instructions and then moves to the kernel's.
    let climb = mm::with_memory(|kernel, frames| {
        let mut tables = PageTables::new_user(frames, mm::DIRECT_MAP, kernel)?;
        let flags = Flags::WRITABLE; // and executable: no NO_EXECUTE
        match tables.map(VirtAddr::new(page), PhysAddr::new(page), PageSize::Size4K, flags, frames) {
            Ok(()) => Some(tables),
            Err(_) => {
                tables.destroy(frames);
                None
            }
        }
    });
    let Some(climb) = climb else {
        kprintln!("[smp] no memory for the page tables to start a CPU with: staying with 1 CPU");
        return;
    };
    // In protected mode CR3 is a 32-bit register.
    if climb.root().as_u64() >= 1 << 32 {
        kprintln!("[smp] the page tables to start a CPU with are above 4 GiB: staying with 1 CPU");
        mm::with_frames(|frames| climb.destroy(frames));
        return;
    }

    let control = mmu::control();
    phys_to_virt(PhysAddr::new(page)).as_mut_ptr::<u8>().copy_from_nonoverlapping(trampoline, length);
    set_field(page, &raw const ap_trampoline_cr3, climb.root().as_u64());
    set_field(page, &raw const ap_trampoline_efer, control.efer & !EFER_LMA);
    const CR4_PAE: u64 = 1 << 5;
    const CR4_LA57: u64 = 1 << 12;
    set_field(page, &raw const ap_trampoline_cr4, CR4_PAE | (control.cr4 & CR4_LA57));
    set_field(page, &raw const ap_trampoline_entry, ap_main as *const () as u64);

    // The kernel's numbers of the CPUs that woke, in order: CPU n is
    // the nth to answer, so the numbers have no holes even if a CPU
    // the firmware listed stays silent.
    let mut awake: Vec<usize> = alloc::vec![0];
    let mut silent = 0;
    for (n, &listed) in plan.cpus[1..].iter().enumerate() {
        let cpu = smp::Cpu { index: awake.len(), apic_id: listed.apic_id };
        // Two stacks of its own, each with a guard page below it: the
        // one it runs on, and the one for a double fault.
        // From its own NUMA node (K256), where the SRAT says one.
        let node = numa_node_of_apic(listed.apic_id);
        let (Some(stack), Some(double_fault_stack)) = (mm::allocate_stack_on(node), mm::allocate_stack_on(node)) else {
            kprintln!("[smp] no memory for CPU {}'s stacks: not started", cpu.index);
            continue;
        };
        let start: &'static Start = Box::leak(Box::new(Start {
            tables: gdt::new_tables(),
            block: Box::into_raw(Box::new(PerCpu::new(cpu.index))),
            double_fault_stack: double_fault_stack.top(),
            stack_top: stack.top(),
            control,
            state: AtomicUsize::new(STARTING),
        }));
        // The CPU keeps its stacks for as long as the machine is on.
        core::mem::forget(stack);
        core::mem::forget(double_fault_stack);
        set_field(page, &raw const ap_trampoline_stack, start.stack_top);
        set_field(page, &raw const ap_trampoline_argument, start as *const Start as u64);

        // The sequence is Intel's (manual volume 3, "MP initialization
        // protocol"): INIT, 10 ms for the CPU to finish resetting, then
        // STARTUP - twice, because a CPU may miss the first; one that
        // did not miss it is already running and ignores the second.
        apic::send(cpu.apic_id, smp::init_message());
        super::delay_us(10_000);
        for _ in 0..2 {
            apic::send(cpu.apic_id, startup);
            super::delay_us(200);
        }

        if wait_for(start, STARTING) && wait_for(start, ARRIVED) {
            STARTS[cpu.index].store(start as *const Start as *mut Start, Ordering::Release);
            APIC_IDS[cpu.index].store(cpu.apic_id, Ordering::Relaxed);
            ANSWERED.store(cpu.index + 1, Ordering::Release);
            awake.push(cpu.index);
        } else {
            kprintln!("[smp] the CPU with APIC id {} did not answer: left out", cpu.apic_id);
            silent += 1;
            // It may still come, late, through the trampoline's page -
            // reading its fields. Were they rewritten for the next CPU,
            // it would take that CPU's stack and `Start`, and two CPUs
            // would run on one stack. So no other CPU is started.
            let left = plan.cpus.len() - 2 - n;
            if left > 0 {
                kprintln!("[smp] {left} more CPU(s) not started: the page they start through may still be in use");
            }
            break;
        }
    }
    OTHERS.store(awake.len() - 1, Ordering::Release);

    if silent == 0 {
        mm::with_frames(|frames| climb.destroy(frames));
    }
    // Otherwise the tables are left where they are, and the page: a CPU
    // that was only slow may still come through them.

    let mut others = String::new();
    for cpu in &awake[1..] {
        if !others.is_empty() {
            others.push_str(", ");
        }
        others.push_str(&alloc::format!("{cpu}"));
    }
    if awake.len() == 1 {
        kprintln!("[smp] no other CPU answered: staying with 1 CPU");
        return;
    }
    kprintln!("[smp] {} CPUs awake: CPU {others} started through the page at {page:#x}", awake.len());
    count_together(awake.len());
}

/// Waits, up to START_TIMEOUT_US, for `start` to leave state `from`;
/// then gives up on it if it has not. True if the CPU moved on - it
/// arrived, or is awake - false if it is now ABANDONED.
fn wait_for(start: &Start, from: usize) -> bool {
    let mut waited = 0;
    while start.state.load(Ordering::Acquire) == from && waited < START_TIMEOUT_US {
        super::delay_us(50);
        waited += 50;
    }
    // Giving up is a compare-and-exchange: it fails if the CPU
    // answered in this very moment, and then it did answer.
    start.state.compare_exchange(from, ABANDONED, Ordering::AcqRel, Ordering::Acquire).is_err()
}

/// The CPUs' cores (K256), told to the scheduler: CPUID leaf 0xB's
/// first level, when it is the SMT level, says how many low bits of an
/// x2APIC id number a core's threads - CPUs whose ids differ only there
/// share a core. (The xAPIC id the kernel keeps is the x2APIC id's low
/// byte; below 256 CPUs they are the same.) Without leaf 0xB every CPU
/// is a core of its own, as before.
fn topology(cpus: usize) {
    use core::arch::x86_64::{__cpuid, __cpuid_count};
    let shift = if __cpuid(0).eax >= 0xB {
        let level = __cpuid_count(0xB, 0);
        // ECX bits 15:8 = 1: this level is the SMT one; EBX: its CPUs.
        if level.ebx & 0xFFFF != 0 && (level.ecx >> 8) & 0xFF == 1 { level.eax & 0x1F } else { 0 }
    } else {
        0
    };
    note_kind(0);
    let kinds: alloc::vec::Vec<u8> = KINDS[..cpus.min(KINDS.len())].iter().map(|kind| kind.load(Ordering::Relaxed)).collect();
    if kinds.iter().any(|&kind| kind != 0) {
        // Told to the scheduler (K255): a woken thread goes to an idle
        // core of its kind first - a background one to an efficiency
        // core, any other to a performance one. A kind not known counts
        // as a performance core, as `performance_first` ranks it.
        for (cpu, &kind) in kinds.iter().enumerate() {
            crate::threads::set_efficiency(cpu, kind == 2);
        }
        let performance = kinds.iter().filter(|&&kind| kind == 1).count();
        kprintln!("[smp] hybrid CPU: {performance} performance and {} efficiency cores (CPUID 0x1A); background threads go to efficiency cores first, the rest to performance cores", kinds.iter().filter(|&&kind| kind == 2).count());
    }
    if shift == 0 {
        return;
    }
    let mut cores = alloc::vec::Vec::new();
    for cpu in 0..cpus {
        let Some(id) = apic_id_of(cpu) else { return };
        let core = (id >> shift) as usize;
        crate::threads::set_core(cpu, core);
        if !cores.contains(&core) {
            cores.push(core);
        }
    }
    kprintln!("[smp] topology: {cpus} CPUs on {} cores (CPUID 0xB: {} bit(s) of thread); an idle core is chosen before an idle sibling", cores.len(), shift);
}

/// Lets the started CPUs into the scheduler: gives it an idle thread
/// for each, and tells them. Returns when every one has its timer
/// running. Before this they wait; after it, any thread may run on any
/// of them.
///
/// Called once by the boot CPU, after `threads::init`.
/// The SRAT, read before the other CPUs start (`numa_memory`), for
/// their stacks and then the scheduler (`numa`). None with one node.
static SRAT: SpinLock<Option<kernel64::topology::Srat>> = SpinLock::new(None);

/// The NUMA node of the CPU with this APIC id, from the SRAT read by
/// `numa_memory`.
fn numa_node_of_apic(apic_id: u32) -> Option<usize> {
    SRAT.lock().as_ref()?.domain_of(apic_id).map(|domain| domain as usize)
}

/// Where memory is, by NUMA node (K256): ACPI's SRAT read before the
/// other CPUs start, its memory ranges told to the frame allocator,
/// which then keeps each node's free blocks apart, and the SLIT's
/// distances to the frame lists (`mm::NODE_LISTS`): a CPU takes frames
/// from its own node, then the nearest. The other CPUs' stacks come
/// from their nodes. Nothing with one node, or no SRAT.
pub fn numa_memory(rsdp: u64) {
    use kernel64::acpi::Acpi;
    let memory = mm::DirectMap;
    let Ok(table) = Acpi::new(&memory, rsdp).and_then(|acpi| acpi.find(&memory, b"SRAT")) else {
        return;
    };
    let Some(srat) = kernel64::topology::Srat::parse(&table.bytes) else {
        kprintln!("[smp] SRAT unreadable: NUMA nodes not used");
        return;
    };
    if srat.domains() < 2 {
        return;
    }
    let ranges: Vec<(u64, u64, u32)> = srat.memory.iter().map(|&(base, length, domain)| (base, base.saturating_add(length), domain)).collect();
    let slit = Acpi::new(&memory, rsdp)
        .and_then(|acpi| acpi.find(&memory, b"SLIT"))
        .ok()
        .and_then(|table| kernel64::topology::Slit::parse(&table.bytes));
    mm::numa_tell_memory(&ranges, &srat.domain_list(), slit.as_ref(), "SRAT", "SLIT");
    mm::NODE_LISTS.set_cpu(0, srat.domain_of(apic::local_id()).unwrap_or(u32::MAX));
    *SRAT.lock() = Some(srat);
}

/// Each CPU's NUMA node, from ACPI's SRAT (K256), told to the scheduler:
/// a woken thread then prefers an idle CPU on the node it last ran on,
/// where its memory is - and to the frame lists, so each CPU's frames
/// come from its node. Nothing with one node, or no SRAT.
pub fn numa(rsdp: u64) {
    let memory = mm::DirectMap;
    let Some(srat) = SRAT.lock().take() else { return };
    // The CPUs that answered (`apic_id_of` wraps around past them).
    let cpus = ANSWERED.load(Ordering::Acquire);
    let mut named = 0;
    for cpu in 0..cpus {
        if let Some(domain) = apic_id_of(cpu).and_then(|id| srat.domain_of(id)) {
            crate::threads::set_node(cpu, domain as usize);
            mm::NODE_LISTS.set_cpu(cpu, domain);
            named += 1;
        }
    }
    mm::numa_tell_cpus(cpus);
    let megabytes: alloc::vec::Vec<alloc::string::String> = srat.memory.iter().map(|&(_, length, domain)| alloc::format!("{} MiB on node {domain}", length >> 20)).collect();
    kprintln!(
        "[smp] NUMA: {} nodes, {named} of {cpus} CPUs placed ({}); a woken thread prefers its node",
        srat.domains(),
        megabytes.join(", ")
    );
    distances(&memory, rsdp, &srat);
    *SRAT.lock() = Some(srat);
}


/// The distances between the nodes, from ACPI's SLIT (slit-1), found
/// as the SRAT is: for each node, the other nodes nearest first, where
/// a woken thread looks when no CPU of its own node idles. Only with
/// three nodes or more - with two, the other node is the only choice,
/// and the order is the old one. No SLIT, or one refused
/// (`Slit::parse`), leaves the old order: own node, then any.
/// Nodes with CPUs only (slit-balance-2): a node of memory only has no
/// CPU a woken thread could go to, so it neither counts toward the three
/// nor takes a place in a list.
fn distances(memory: &mm::DirectMap, rsdp: u64, srat: &kernel64::topology::Srat) {
    use kernel64::acpi::Acpi;
    let nodes = srat.cpu_domain_list();
    if nodes.len() < 3 {
        return;
    }
    let Ok(table) = Acpi::new(memory, rsdp).and_then(|acpi| acpi.find(memory, b"SLIT")) else {
        return;
    };
    let Some(slit) = kernel64::topology::Slit::parse(&table.bytes) else {
        kprintln!("[smp] SLIT refused (size, checksum or distances): nodes other than a thread's own are tried in CPU order");
        return;
    };
    // A node's row in the SLIT is its proximity domain, which is the
    // node number the scheduler was told (`set_node` above).
    for &node in &nodes {
        let nearer: alloc::vec::Vec<usize> = slit.nearest_first(node, &nodes).into_iter().map(|n| n as usize).collect();
        crate::threads::set_nearer(node as usize, &nearer);
    }
    kprintln!("[smp] NUMA: SLIT of {0}x{0} distances used; a woken thread tries the nearest other nodes first", slit.localities());
}

pub fn release() {
    let others = OTHERS.load(Ordering::Acquire);
    if others == 0 {
        return;
    }
    crate::threads::add_cpus(others);
    topology(others + 1);
    RELEASED.store(true, Ordering::Release);
    let mut waited = 0;
    while IDLING.load(Ordering::Acquire) < others && waited < START_TIMEOUT_US {
        super::delay_us(50);
        waited += 50;
    }
    let idling = IDLING.load(Ordering::Acquire);
    if idling == others {
        kprintln!("[smp] {} CPUs run threads: each has its own timer and idle thread, and all take from one queue", others + 1);
    } else {
        kprintln!("[smp] FAILED - only {idling} of {others} started CPUs joined the scheduler");
    }
}

/// The first Rust a started CPU runs: called by the trampoline, in long
/// mode, on this CPU's own stack, in the address space made for the
/// climb. Interrupts are off and stay off.
/// Each CPU's core kind on a hybrid CPU (K255), from CPUID 0x1A, which
/// each CPU must read itself: 0 not known, 1 performance, 2 efficiency.
static KINDS: [core::sync::atomic::AtomicU8; kernel64::smp::MAX_CPUS] = [const { core::sync::atomic::AtomicU8::new(0) }; kernel64::smp::MAX_CPUS];

/// This CPU's kind, kept for `topology`: only on a hybrid CPU (CPUID 7's
/// EDX bit 15), where leaf 0x1A says it.
fn note_kind(cpu: usize) {
    use core::arch::x86_64::{__cpuid, __cpuid_count};
    use kernel64::topology::{core_kind, CoreKind};
    if __cpuid(0).eax < 0x1A || __cpuid_count(7, 0).edx & (1 << 15) == 0 {
        return;
    }
    let kind = match core_kind(__cpuid_count(0x1A, 0).eax) {
        CoreKind::Performance => 1,
        CoreKind::Efficiency => 2,
        CoreKind::Unknown => 0,
    };
    if let Some(slot) = KINDS.get(cpu) {
        slot.store(kind, Ordering::Relaxed);
    }
}

extern "C" fn ap_main(start: &'static Start) -> ! {
    // First, before anything shared is touched (the console, memory,
    // the kernel's tables): is this CPU still wanted? One the boot CPU
    // gave up on stops here, silently - it cannot even print, and
    // memory it took now would be counted missing by whoever counts.
    if start.state.compare_exchange(STARTING, ARRIVED, Ordering::AcqRel, Ordering::Acquire).is_err() {
        super::halt_forever();
    }
    // SAFETY: this CPU is being set up for the first time, with
    // interrupts off, with what the boot CPU prepared for it alone.
    unsafe {
        // The same protections as the boot CPU - write protection for
        // the kernel among them - and off the borrowed page tables.
        mmu::set_control(start.control);
        // XCR0 is each CPU's own: the parts the boot CPU's switches save
        // (CR4.OSXSAVE came with the control registers just copied).
        super::context::enable_fpu_here();
        mmu::activate(mm::kernel_root());
        gdt::load(start.tables, start.double_fault_stack);
        percpu::install(start.block, start.tables);
        // From here a fault on this CPU is a message, as on the first.
        idt::load();
        syscall::init();
        super::spec::init_cpu(false);
        // Separate tables for programs (K94), if on: this CPU's pages
        // (exposed once: started again, they are there already).
        if UP_BEFORE[(*start.block).index].load(Ordering::Acquire) {
            super::split::init_cpu_again();
        } else {
            super::split::init_cpu(start.double_fault_stack - mm::STACK_BYTES..start.double_fault_stack);
        }
    }
    note_kind(super::cpu());
    apic::enable_local(platform::SPURIOUS_VECTOR);
    if !mmu::pat_is_kernels() {
        kprintln!("[smp] CPU {}: its PAT is not the boot CPU's - the framebuffer's memory type differs here", percpu::index());
    }

    let index = percpu::index();
    let again = UP_BEFORE[index].load(Ordering::Acquire);
    kprintln!(
        "[smp] CPU {} awake{}: APIC id {}, stack below {:#x}",
        // Not from `start`: from this CPU's own block, found through GS.
        index,
        if again { " again (K256)" } else { "" },
        apic::local_id(),
        start.stack_top
    );
    // Release: the boot CPU, seeing this, also sees everything above.
    if start.state.compare_exchange(ARRIVED, AWAKE, Ordering::AcqRel, Ordering::Acquire).is_err() {
        // The boot CPU gave up waiting while this one set itself up,
        // and has gone on without it.
        kprintln!("[smp] ...too late: the boot CPU had stopped waiting. Halted.");
        super::halt_forever();
    }
    if again {
        come_back(index);
    }
    UP_BEFORE[index].store(true, Ordering::Release);

    count();
    while !RELEASED.load(Ordering::Acquire) {
        core::hint::spin_loop();
    }
    platform::start_timer_here();
    IDLING.fetch_add(1, Ordering::Release);
    // Interrupts are still off; the idle loop turns them on as it
    // halts, and the first timer tick may already bring a thread.
    crate::threads::run_idle()
}

// ---- switched off and started again (K256, k256-offline-1) ---------------
//
// A CPU taken offline is switched off by INIT: in INIT's wait for a SIPI
// it runs nothing, reads no memory and takes no interrupt, until the
// same start as at boot - INIT, then STARTUP twice - begins it again in
// the trampoline. It then runs `ap_main` as it did the first time (its
// control registers, FPU, tables, GDT and TSS, per-CPU block, IDT,
// `syscall`, speculation guard, local APIC), on the same stack, its idle
// thread's - nothing is left on it, the idle thread being what it ran -
// and goes on in `come_back` instead of counting with the others: the
// boot CPU's TSC taken if its own is behind, the MSRs set after the
// first start asked for again, its timer, its watchdog, its idle thread.
// No microcode is loaded at a start again because none is at boot.
//
// The CPU itself does its last part (`off_here`): every device interrupt
// had been moved off it before it was asked (controller.rs); what had
// reached its local APIC before the moves - pending in its IRR - is sent
// on to the CPU each interrupt goes to now, a TLB request answered; then
// it says it is halted, and halts with its interrupts off. Only then is
// it sent INIT (`send_init`), by the thread taking it offline.

/// Each CPU's `Start`, from its first start: what a start again hands it.
static STARTS: [AtomicPtr<Start>; MAX_CPUS] = [const { AtomicPtr::new(core::ptr::null_mut()) }; MAX_CPUS];
/// Set once a CPU has been through its first start: a start after it is
/// a CPU coming back, which counts nothing and waits for no release.
static UP_BEFORE: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];
/// Set by a CPU started again, set up and about to idle.
static BACK: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];
/// Set by a CPU going off once it has done its last: it only halts from
/// then on, and may be sent INIT.
static HALTED: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];
/// What the CPU going off did with its pending vectors: sent on, and let
/// go (for the log of the thread that took it offline).
static SENT_ON: [AtomicU32; MAX_CPUS] = [const { AtomicU32::new(0) }; MAX_CPUS];
static LET_GO: [AtomicU32; MAX_CPUS] = [const { AtomicU32::new(0) }; MAX_CPUS];
/// One start again at a time: the trampoline's page holds one stack.
static STARTING_ONE: SpinLock<()> = SpinLock::new(());
/// The TSC handshake of a start again: the CPU asks (its number + 1), the
/// starter answers with its counter; the CPU says how far behind it was.
static TSC_ASKED: AtomicUsize = AtomicUsize::new(0);
static TSC_NOW: AtomicU64 = AtomicU64::new(0);
static TSC_ANSWERED: AtomicUsize = AtomicUsize::new(0);
static TSC_BEHIND: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
const TSC_MSR: u32 = 0x10;

/// Whether CPU `cpu` can be started again once switched off: it was
/// started by this kernel through the trampoline (the boot CPU never
/// goes; a CPU the firmware alone started is not one).
pub fn can_start_again(cpu: usize) -> bool {
    cpu != 0 && cpu < MAX_CPUS && !STARTS[cpu].load(Ordering::Acquire).is_null()
}

/// The last a CPU going off does (K256), on itself, interrupts off,
/// already said to be off (`hotplug::Cpus::going_off`: nobody waits for
/// it from now on). Every device interrupt was moved off it before it
/// was asked; what had reached its local APIC before that is in its IRR:
/// each device line's sent on to where its interrupt goes now - the
/// same vector, to that CPU, as an interrupt from another CPU, which
/// the handler takes as the device's (a message is one event) - and a
/// TLB request answered; the rest let go (a poke, its own tick). Then
/// halted for good; the thread taking it offline sends INIT.
pub fn off_here() -> ! {
    let cpu = super::cpu();
    super::watchdog::nmi_off_here(cpu);
    apic::mask_timer();
    let online = super::controller::taking_interrupts();
    leave_one_pending(cpu, &online);
    let pending = kernel64::irqmove::pending(&apic::pending_vectors(), super::controller::home_of_vector, platform::TLB_VECTOR, &online, super::controller::apic_u8);
    let (mut sent, mut let_go) = (0, 0);
    for what in pending {
        match what {
            kernel64::irqmove::Pending::SendOn { vector, apic: to } => {
                apic::send(u32::from(to), kernel64::smp::interrupt_message(vector));
                sent += 1;
            }
            kernel64::irqmove::Pending::Answer => crate::tlb::answer(),
            kernel64::irqmove::Pending::LetGo(_) => let_go += 1,
        }
    }
    // And a TLB request made just as it went off, its vector not yet
    // here: answered too (its asker stops waiting for a CPU off anyway).
    crate::tlb::answer();
    SENT_ON[cpu].store(sent, Ordering::Relaxed);
    LET_GO[cpu].store(let_go, Ordering::Relaxed);
    HALTED[cpu].store(true, Ordering::Release);
    loop {
        // SAFETY: this CPU's own; nothing but INIT (or an NMI, which
        // returns here) moves it from here.
        unsafe { core::arch::asm!("cli", "hlt", options(nomem, nostack)) };
    }
}

/// `cpuoff=cycle` (k256-offline-1): leave a device interrupt pending.
pub static LEAVE_ONE_PENDING: AtomicBool = AtomicBool::new(false);

/// For `cpuoff=cycle`: one of this CPU's own device lines - the one
/// that fired least, a queue no one on it uses while it is off - raised
/// here by itself with its interrupts off, so that it is in its local
/// APIC's IRR when that is read, as one a device sent just before its
/// entry moved would be: `off_here` must send it on, and the CPU that
/// takes it says so (`platform::LEFT_TAKEN_ON`).
fn leave_one_pending(cpu: usize, online: &kernel64::smp::CpuSet) {
    if !LEAVE_ONE_PENDING.load(Ordering::Relaxed) {
        return;
    }
    let quietest = (0..crate::interrupts::DEVICE_LINES)
        .filter(|&n| super::controller::home_of_line(n) == Some(cpu) && kernel64::irqmove::target(cpu, online) != cpu)
        .min_by_key(|&n| platform::LINE_TAKEN[n].load(Ordering::Relaxed));
    let Some(n) = quietest else { return };
    let vector = platform::device_vector(n).0;
    platform::LEFT_TAKEN_ON.store(0, Ordering::Relaxed);
    platform::LEFT_LINE.store(n + 1, Ordering::Release);
    apic::send(APIC_IDS[cpu].load(Ordering::Relaxed), kernel64::smp::interrupt_message(vector));
    // A fixed IPI to itself: in the IRR within a few cycles.
    for _ in 0..100_000 {
        if apic::pending_vectors()[usize::from(vector / 32)] & 1 << (vector % 32) != 0 {
            break;
        }
        core::hint::spin_loop();
    }
}

/// Waits (a second at most) for CPU `cpu`, asked to switch itself off,
/// to have halted (`off_here`), then sends it INIT: from then on it is in
/// INIT's wait for a SIPI. What it sent on and let go, for the log; Err
/// if it never halted (then no INIT: it halts with interrupts off, and a
/// start again begins with INIT anyway).
pub fn send_init(cpu: usize) -> Result<(u32, u32), kernel64::psci::Refusal> {
    let start = crate::interrupts::ticks();
    while !HALTED[cpu].load(Ordering::Acquire) && crate::interrupts::ticks() < start + 100 {
        crate::threads::sleep(1);
    }
    if !HALTED[cpu].load(Ordering::Acquire) {
        return Err(kernel64::psci::Refusal::InternalFailure);
    }
    apic::send(APIC_IDS[cpu].load(Ordering::Relaxed), kernel64::smp::init_message());
    Ok((SENT_ON[cpu].load(Ordering::Relaxed), LET_GO[cpu].load(Ordering::Relaxed)))
}

/// Starts CPU `cpu`, switched off (`send_init`), again: the trampoline
/// filled in for it - its `Start`, its idle thread's stack, `ap_main` -
/// then INIT, 10 ms, STARTUP twice, as at boot; its TSC handshake
/// answered; returns once it is about to idle (`come_back`), with how
/// far its TSC was behind this CPU's (0 if not), or why not.
pub fn start_again(cpu: usize) -> Result<u64, kernel64::psci::Refusal> {
    use kernel64::psci::Refusal;
    if !can_start_again(cpu) {
        return Err(Refusal::NotSupported);
    }
    let _one = STARTING_ONE.lock();
    // SAFETY: leaked at its first start, never freed.
    let start: &'static Start = unsafe { &*STARTS[cpu].load(Ordering::Acquire) };
    let Some(page) = wake_trampoline(ap_main as *const () as u64, start as *const Start as u64, start.stack_top) else {
        return Err(Refusal::InternalFailure);
    };
    let startup = smp::startup_message(page).ok_or(Refusal::InternalFailure)?;
    let apic_id = APIC_IDS[cpu].load(Ordering::Relaxed);
    BACK[cpu].store(false, Ordering::Relaxed);
    HALTED[cpu].store(false, Ordering::Relaxed);
    TSC_BEHIND[cpu].store(0, Ordering::Relaxed);
    start.state.store(STARTING, Ordering::Release);
    apic::send(apic_id, smp::init_message());
    super::delay_us(10_000);
    for _ in 0..2 {
        apic::send(apic_id, startup);
        super::delay_us(200);
    }
    if !(wait_for(start, STARTING) && wait_for(start, ARRIVED)) {
        // Late, it halts where it arrives (`ap_main`): not started.
        return Err(Refusal::InternalFailure);
    }
    let mut waited = 0;
    while TSC_ASKED.load(Ordering::Acquire) != cpu + 1 && waited < START_TIMEOUT_US {
        super::delay_us(1);
        waited += 1;
    }
    if TSC_ASKED.load(Ordering::Acquire) == cpu + 1 {
        TSC_NOW.store(super::tsc(), Ordering::Release);
        TSC_ANSWERED.store(cpu + 1, Ordering::Release);
    }
    let mut waited = 0;
    while !BACK[cpu].load(Ordering::Acquire) && waited < START_TIMEOUT_US {
        super::delay_us(50);
        waited += 50;
    }
    if BACK[cpu].load(Ordering::Acquire) { Ok(TSC_BEHIND[cpu].load(Ordering::Relaxed)) } else { Err(Refusal::InternalFailure) }
}

/// A CPU started again, set up by `ap_main` as at its first start: the
/// rest of what its first start and the time since gave it, then its
/// idle thread, from the top of the same stack. Interrupts off.
fn come_back(cpu: usize) -> ! {
    super::spec::cpu_started_again(cpu);
    // The starter's TSC, taken only if this one is behind it: INIT
    // leaves the counter running on a real CPU (it is reset only by
    // RESET), so it is not; an emulator that reset it is, and takes it -
    // as a CPU parked for S3 does (suspend.rs).
    TSC_ASKED.store(cpu + 1, Ordering::Release);
    let mut waited = 0;
    while TSC_ANSWERED.load(Ordering::Acquire) != cpu + 1 && waited < START_TIMEOUT_US {
        super::delay_us(1);
        waited += 1;
    }
    let starter = TSC_NOW.load(Ordering::Acquire);
    let mine = super::tsc();
    if TSC_ANSWERED.load(Ordering::Acquire) == cpu + 1 && mine < starter {
        // SAFETY: this CPU's TSC, set to the starter's.
        unsafe { mmu::write_msr(TSC_MSR, starter) };
        TSC_BEHIND[cpu].store(starter - mine, Ordering::Relaxed);
    }
    // SPEC_CTRL, the HWP request, the performance control: as noted when
    // it went off (`suspend::note_msrs`, from `cpu_quiet`).
    super::suspend::mend_after_start(cpu);
    super::watchdog::nmi_forget_cpu(cpu);
    platform::start_timer_here();
    BACK[cpu].store(true, Ordering::Release);
    crate::threads::run_idle()
}

// ---- proof that they run at the same time --------------------------------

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
/// lock every addition must be there; that is the test. Without one
/// some are lost - how many differs from boot to boot - which is the
/// reason for every lock in the kernel, shown rather than argued.
fn count_together(cpus: usize) {
    GO.store(true, Ordering::Release);
    count();
    let mut waited = 0;
    while FINISHED.load(Ordering::Acquire) < cpus && waited < 5_000_000 {
        super::delay_us(100);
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
