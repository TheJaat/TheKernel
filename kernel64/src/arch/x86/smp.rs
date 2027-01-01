//! Starting the other CPUs on i686 (K175, k175-7): x86_64's way (its
//! smp.rs says it at length) with a 32-bit trampoline.
//!
//! A CPU being started begins in real mode at a page below 1 MiB
//! (`mm::low_page`, kept out of the allocator by boot_i686.rs). The
//! trampoline, copied there, climbs two steps instead of x86_64's three:
//!
//!   real mode       16-bit. A GDT of its own (flat 32-bit code and
//!                   data), CR0.PE, and a far jump to the 32-bit code
//!   protected mode  CR4.PAE, EFER.NXE if the boot CPU has it (its
//!                   tables have NX bits), CR3 = tables for the climb
//!                   (the kernel's half, as every process has it, and
//!                   this page at its own address), then CR0.PG and WP:
//!                   paging on, still running in the low page; then the
//!                   CPU's stack and a call to `ap_main`, in the kernel's
//!                   half
//!
//! `ap_main` moves to the kernel's own tables, loads the CPU's own GDT,
//! TSS and block (gdt.rs, percpu.rs: FS, not GS, is the kernel's per-CPU
//! register on i686), the shared IDT, its FP state and local APIC, says
//! it is awake and waits for `release`; then it starts its timer and
//! becomes its idle thread.
//!
//! One CPU at a time: the page holds one stack pointer. The hand-shake
//! (`kernel64::i686::smp::Start`) is x86_64's: a CPU that comes too late
//! touches nothing.

use core::arch::global_asm;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use kernel64::acpi::Madt;
use kernel64::i686::smp::{self as climb, Start as StartState, ARRIVED, STARTING};
use kernel64::memory::addr::{phys_to_virt, PhysAddr, VirtAddr, PAGE_SIZE};
use kernel64::paging::{Flags, PageSize, PageTables};
use kernel64::smp::{self, MAX_CPUS};

use super::gdt::{self, Tables};
use super::percpu::{self, PerCpu};
use super::{apic, idt, mmu, platform};
use crate::mm;

// The trampoline: data where the linker put it, run from its copy in
// the low page - so, as x86_64's, it finds where it is from CS (CS * 16
// in EBX) and names every label as EBX plus its distance from the start.
// AT&T syntax, as x86_64's: LLVM's assembler knows 16-bit code best so.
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
    movw    %ax, %ds

    # Where the GDT is, and the far jump's target, now that it is known.
    leal    (2f - ap_trampoline_start)(%ebx), %eax
    movl    %eax, (3f + 2 - ap_trampoline_start)
    leal    (6f - ap_trampoline_start)(%ebx), %eax
    movl    %eax, (4f - ap_trampoline_start)

    lgdtl   (3f - ap_trampoline_start)
    movl    %cr0, %eax
    orl     ${cr0_pe}, %eax
    movl    %eax, %cr0
    ljmpl   *(4f - ap_trampoline_start)

    .code32
6:
    movw    $0x10, %ax
    movw    %ax, %ds
    movw    %ax, %es
    movw    %ax, %ss
    movl    (ap_trampoline_cr4 - ap_trampoline_start)(%ebx), %eax
    movl    %eax, %cr4
    # EFER.NXE, if the boot CPU has it (0: EFER left as it is).
    movl    (ap_trampoline_efer - ap_trampoline_start)(%ebx), %eax
    testl   %eax, %eax
    jz      7f
    movl    ${efer}, %ecx
    xorl    %edx, %edx
    wrmsr
7:
    movl    (ap_trampoline_cr3 - ap_trampoline_start)(%ebx), %eax
    movl    %eax, %cr3
    movl    %cr0, %eax
    orl     ${cr0_paging}, %eax
    movl    %eax, %cr0
    # Paging on, still here (the climb's tables map this page at its own
    # address). The CPU's stack, the argument, and the kernel.
    movl    (ap_trampoline_stack - ap_trampoline_start)(%ebx), %esp
    movl    (ap_trampoline_argument - ap_trampoline_start)(%ebx), %eax
    movl    (ap_trampoline_entry - ap_trampoline_start)(%ebx), %ecx
    xorl    %ebp, %ebp
    pushl   %eax
    calll   *%ecx
8:  cli
    hlt
    jmp     8b

    # A GDT for the climb only: flat 32-bit code and data. The CPU's own
    # replaces it in ap_main.
    .balign 8
2:  .quad   0
    .quad   0x00CF9A000000FFFF      # 0x08: 32-bit code
    .quad   0x00CF92000000FFFF      # 0x10: data
3:  .word   23                      # what lgdt reads: size - 1, address
    .long   0
4:  .long   0                       # a far pointer: address, then segment
    .word   0x08

    # What the boot CPU fills in before each start: 32-bit words.
    .balign 4
ap_trampoline_cr3:      .long 0
ap_trampoline_efer:     .long 0
ap_trampoline_cr4:      .long 0
ap_trampoline_stack:    .long 0
ap_trampoline_entry:    .long 0
ap_trampoline_argument: .long 0
ap_trampoline_end:
    .popsection
"#,
    cr0_pe = const climb::CR0_PE,
    cr0_paging = const climb::CR0_PAGING,
    efer = const climb::EFER,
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

/// How long a CPU gets to arrive, and again to set itself up: x86_64's
/// (a virtual CPU may stand still for a second on a busy host).
const START_TIMEOUT_US: u64 = 5_000_000;

/// Everything a new CPU is handed. Made by the boot CPU, never freed.
struct Start {
    tables: *mut Tables,
    block: *mut PerCpu,
    double_fault_stack: u64,
    stack_top: u64,
    state: StartState,
}

/// Each CPU's local APIC id, by the kernel's number for it; filled in
/// as they answer.
static APIC_IDS: [AtomicU32; MAX_CPUS] = [const { AtomicU32::new(0) }; MAX_CPUS];
/// How many of APIC_IDS are filled in: the boot CPU and every CPU that
/// has answered.
static ANSWERED: AtomicUsize = AtomicUsize::new(0);
static OTHERS: AtomicUsize = AtomicUsize::new(0);
/// Set by `release`: the scheduler is ready for them.
static RELEASED: AtomicBool = AtomicBool::new(false);
/// How many of them have started their timers and begun to idle.
static IDLING: AtomicUsize = AtomicUsize::new(0);
static STOPPING: AtomicBool = AtomicBool::new(false);

/// CPU `cpu`'s local APIC id, counted round the CPUs that answered (as
/// x86_64's): where a device's message for it goes. None before any has.
pub fn apic_id_of(cpu: usize) -> Option<u32> {
    let answered = ANSWERED.load(Ordering::Acquire);
    (answered > 0).then(|| APIC_IDS[kernel64::smp::entry_cpu(cpu, answered)].load(Ordering::Relaxed))
}

/// The CPU a device's message for `cpu` goes to, counted round the CPUs
/// that answered, as `apic_id_of`; None before any has. x86_64's call,
/// for its controller.rs by path (k256-offline-1): no CPU goes offline
/// on i686, so this is x86_64's without the offline ones.
pub fn message_cpu(cpu: usize) -> Option<usize> {
    let answered = ANSWERED.load(Ordering::Acquire);
    (answered > 0).then(|| kernel64::smp::entry_cpu(cpu, answered))
}

/// How many CPUs this kernel started, the boot CPU among them (as
/// x86_64's, for controller.rs by path - k256-offline-1).
pub fn started_cpus() -> usize {
    ANSWERED.load(Ordering::Acquire).max(1)
}

/// Whether other CPUs were started.
pub fn started() -> bool {
    OTHERS.load(Ordering::Acquire) > 0
}

/// "Choose again" to each CPU in `cpus` (controller.rs, by path).
pub fn poke(cpus: kernel64::smp::CpuSet) {
    send(cpus, platform::RESCHEDULE_VECTOR);
}

/// TLB_VECTOR to each CPU in `cpus` (tlb.rs).
pub fn send_tlb_flush(cpus: kernel64::smp::CpuSet) {
    send(cpus, platform::TLB_VECTOR);
}

fn send(cpus: kernel64::smp::CpuSet, vector: u8) {
    let message = smp::interrupt_message(vector);
    for id in cpus.iter().filter_map(|cpu| APIC_IDS.get(cpu)) {
        apic::send(id.load(Ordering::Relaxed), message);
    }
}

/// An NMI to every CPU this kernel started but this one: only those -
/// the ones left asleep are the firmware's.
fn nmi_others() {
    let Some(me) = apic::local_id_if_mapped() else { return };
    for id in APIC_IDS.iter().take(ANSWERED.load(Ordering::Acquire)) {
        let id = id.load(Ordering::Relaxed);
        if id != me {
            apic::nmi(id);
        }
    }
}

/// The state dump (K222): no NMI handler that writes a CPU's state down
/// on i686 yet, so nobody is asked.
pub fn nmi_others_for_dump() -> bool {
    false
}

/// Stops the others (`stop_other_cpus`): an NMI each, which halts them
/// (idt.rs). If another CPU is already stopping the machine, this one
/// halts instead: one report, not two through each other.
pub fn stop_others() {
    if STOPPING.swap(true, Ordering::AcqRel) {
        super::halt_forever();
    }
    nmi_others();
    // Long enough for them to get there; not `delay_us`, which needs the
    // clock's speed.
    for _ in 0..200_000 {
        core::hint::spin_loop();
    }
}

pub fn stopping() -> bool {
    STOPPING.load(Ordering::Acquire)
}

/// Writes `value` into the copy of the trampoline at `page`, at the
/// word whose place in the original is `field`.
///
/// # Safety
/// `page` holds a copy of the trampoline, reached through the direct
/// map; `field` is one of its four-byte fields.
unsafe fn set_field(page: u64, field: *const u8, value: u32) {
    let offset = field as u64 - &raw const ap_trampoline_start as u64;
    // SAFETY: the caller's promise.
    unsafe { phys_to_virt(PhysAddr::new(page + offset)).as_mut_ptr::<u32>().write_unaligned(value) };
}

/// Starts every CPU the MADT lists, one after another, and reports.
/// Returns once each has said it is awake or been given up on.
///
/// # Safety
/// Once, on the boot CPU, after `platform::init` (the local APIC and
/// the TSC's speed) and before any process exists.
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

    // The climb's address space: the kernel's half, as every process
    // has it, and the trampoline's page at its own address - in the
    // programs' half, so not in the kernel's own tables.
    let climb_tables = mm::with_memory(|kernel, frames| {
        // SAFETY: a new tree over the direct map, with the kernel's half.
        let mut tables = unsafe { PageTables::new_user(frames, mm::DIRECT_MAP, kernel)? };
        match tables.map(VirtAddr::new(page), PhysAddr::new(page), PageSize::Size4K, Flags::WRITABLE, frames) {
            Ok(()) => Some(tables),
            Err(_) => {
                tables.destroy(frames);
                None
            }
        }
    });
    let Some(climb_tables) = climb_tables else {
        kprintln!("[smp] no memory for the page tables to start a CPU with: staying with 1 CPU");
        return;
    };
    // Every frame is in low memory (below 1.25 GiB): CR3's 32 bits hold
    // the root.
    let root = u32::try_from(climb_tables.root().as_u64()).expect("a PAE root above 4 GiB");

    // SAFETY: the low page is this code's alone (boot_i686.rs kept it out
    // of the allocator); no CPU runs from it yet.
    unsafe {
        phys_to_virt(PhysAddr::new(page)).as_mut_ptr::<u8>().copy_from_nonoverlapping(trampoline, length);
        set_field(page, &raw const ap_trampoline_cr3, root);
        set_field(page, &raw const ap_trampoline_efer, climb::climb_efer(super::no_execute()));
        set_field(page, &raw const ap_trampoline_cr4, climb::CR4_PAE);
        set_field(page, &raw const ap_trampoline_entry, ap_main as *const () as u32);
    }

    // CPU n is the nth to answer: no holes even if a listed CPU is silent.
    let mut awake: Vec<usize> = alloc::vec![0];
    let mut silent = 0;
    for (n, &listed) in plan.cpus[1..].iter().enumerate() {
        let cpu = smp::Cpu { index: awake.len(), apic_id: listed.apic_id };
        // Two stacks of its own, each with a guard page below it: the one
        // it runs on, and its double fault task's.
        let (Some(stack), Some(double_fault_stack)) = (mm::allocate_stack(), mm::allocate_stack()) else {
            kprintln!("[smp] no memory for CPU {}'s stacks: not started", cpu.index);
            continue;
        };
        let start: &'static Start = Box::leak(Box::new(Start {
            tables: gdt::new_tables(),
            block: Box::into_raw(Box::new(PerCpu::new(cpu.index))),
            double_fault_stack: double_fault_stack.top(),
            stack_top: stack.top(),
            state: StartState::new(),
        }));
        // The CPU keeps its stacks for as long as the machine is on.
        core::mem::forget(stack);
        core::mem::forget(double_fault_stack);
        // SAFETY: as above; the previous CPU, if any, is past the page.
        unsafe {
            set_field(page, &raw const ap_trampoline_stack, climb::entry_esp(start.stack_top as u32));
            set_field(page, &raw const ap_trampoline_argument, start as *const Start as u32);
        }

        // Intel's sequence: INIT, 10 ms, STARTUP twice.
        apic::send(cpu.apic_id, smp::init_message());
        super::delay_us(10_000);
        for _ in 0..2 {
            apic::send(cpu.apic_id, startup);
            super::delay_us(200);
        }

        if wait_for(start, STARTING) && wait_for(start, ARRIVED) {
            APIC_IDS[cpu.index].store(cpu.apic_id, Ordering::Relaxed);
            ANSWERED.store(cpu.index + 1, Ordering::Release);
            awake.push(cpu.index);
        } else {
            kprintln!("[smp] the CPU with APIC id {} did not answer: left out", cpu.apic_id);
            silent += 1;
            // It may still come, late, through the page: no other CPU is
            // started, or two could run on one stack (x86_64's reason).
            let left = plan.cpus.len() - 2 - n;
            if left > 0 {
                kprintln!("[smp] {left} more CPU(s) not started: the page they start through may still be in use");
            }
            break;
        }
    }
    OTHERS.store(awake.len() - 1, Ordering::Release);
    if silent == 0 {
        mm::with_frames(|frames| climb_tables.destroy(frames));
    } else {
        // A CPU that was only slow may still come through them.
        core::mem::forget(climb_tables);
    }
    if awake.len() == 1 {
        kprintln!("[smp] no other CPU answered: staying with 1 CPU");
        return;
    }
    let others: Vec<String> = awake[1..].iter().map(|cpu| alloc::format!("{cpu}")).collect();
    kprintln!("[smp] {} CPUs awake: CPU {} started through the page at {page:#x}", awake.len(), others.join(", "));
}

/// Waits, up to START_TIMEOUT_US, for `start` to leave `from`; gives up
/// on it if it has not. True if the CPU moved on.
fn wait_for(start: &Start, from: usize) -> bool {
    let mut waited = 0;
    while start.state.state() == from && waited < START_TIMEOUT_US {
        super::delay_us(50);
        waited += 50;
    }
    start.state.moved_on(from)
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

/// The first Rust a started CPU runs: called by the trampoline with
/// paging on, on this CPU's own stack, in the climb's address space.
/// Interrupts are off and stay off until its idle loop.
extern "C" fn ap_main(start: &'static Start) -> ! {
    // Before anything shared is touched: is this CPU still wanted?
    if !start.state.arrive() {
        super::halt_forever();
    }
    // SAFETY: this CPU is set up for the first time, interrupts off,
    // with what the boot CPU made for it alone.
    unsafe {
        mmu::activate(mm::kernel_root());
        gdt::load(start.tables, start.block, start.double_fault_stack as u32);
        // From here a fault on this CPU is a message, as on the first.
        idt::load();
        super::context::enable_fpu();
    }
    apic::enable_local(platform::SPURIOUS_VECTOR);
    kprintln!(
        "[smp] CPU {} awake: APIC id {}, stack below {:#x}; its block at {:#x}, through FS",
        // From this CPU's own block, through FS - not from `start`.
        percpu::index(),
        apic::local_id(),
        start.stack_top,
        percpu::current() as usize
    );
    if !start.state.wake() {
        kprintln!("[smp] ...too late: the boot CPU had stopped waiting. Halted.");
        super::halt_forever();
    }
    while !RELEASED.load(Ordering::Acquire) {
        core::hint::spin_loop();
    }
    platform::start_timer_here();
    IDLING.fetch_add(1, Ordering::Release);
    crate::threads::run_idle()
}
