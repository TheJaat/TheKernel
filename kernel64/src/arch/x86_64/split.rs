//! Separate tables for user mode (K94): on a CPU that leaks kernel
//! memory to programs (Meltdown), a program runs with page tables that
//! map almost none of the kernel.
//!
//! The leak: such a CPU reads a kernel page a program asks for before it
//! checks that the program may not, and the read leaves its trace in the
//! cache. Every page the program's tables map can be read that way,
//! whatever its flags say. So while a program runs, its tables must not
//! map the kernel - except what the CPU itself needs to come back into
//! the kernel, and the few pages the way in and out touches:
//!
//!   - the entry code (`.text.user_entry`: syscall.rs, idt.rs);
//!   - the IDT, and each CPU's GDT and TSS;
//!   - each CPU's block (percpu.rs), which holds the entry stack an
//!     interrupt from user mode arrives on, and CR3's two values;
//!   - each CPU's double-fault and NMI stack.
//!
//! Those are this module's "kernel part": page tables with only them, at
//! their usual addresses. Each process has a second top-level table
//! (paging.rs, `add_shadow`): its own lower half, and the kernel part's
//! upper half. The way in loads the process's full tables (CR3) before it
//! touches anything else of the kernel; the way out loads the second
//! table last.
//!
//! The kernel's own pages are global (they stay in the TLB across a CR3
//! load), which would keep them reachable from user mode: global pages
//! are switched off (CR4.PGE) when this is on. With PCIDs (K71) the
//! kernel's entries are kept under the process's tag, and the user-mode
//! table's under the tag with bit 11 set.
//!
//! On when the CPU says it leaks (spec.rs: an Intel CPU without RDCL_NO),
//! or always with the `separate-tables` feature - for testing on a CPU
//! that does not leak.

use core::ops::Range;
use core::sync::atomic::{AtomicBool, Ordering};

use kernel64::memory::addr::{PhysAddr, VirtAddr, PAGE_SIZE};
use kernel64::paging::{Flags, PageSize, PageTables};

use crate::irqlock::IrqLock;
use crate::mm;

use super::percpu;

static ON: AtomicBool = AtomicBool::new(false);

/// The kernel part of every process's user-mode table.
static KERNEL_PART: IrqLock<Option<PageTables>> = IrqLock::new(None);

extern "C" {
    static __user_entry_start: u8;
    static __user_entry_end: u8;
}

/// Separate tables are on.
pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// Maps `range` of the kernel's own addresses into the kernel part, at
/// the same addresses, to the same frames.
fn expose(range: Range<u64>, flags: Flags) {
    let mut part = KERNEL_PART.lock();
    let part = part.as_mut().expect("the kernel part is made first");
    mm::with_memory(|kernel, frames| {
        let mut page = range.start & !(PAGE_SIZE - 1);
        while page < range.end {
            let translation = kernel.translate(VirtAddr::new(page)).expect("exposing a page the kernel does not map");
            let frame = PhysAddr::new(translation.physical.as_u64() & !(PAGE_SIZE - 1));
            part.map(VirtAddr::new(page), frame, PageSize::Size4K, flags, frames).expect("no frame for the kernel part");
            page += PAGE_SIZE;
        }
    });
}

/// Decides, and on the boot CPU makes the kernel part. After the heap,
/// before the other CPUs start and before any process exists.
///
/// # Safety
/// Once, on the boot CPU, with its tables (gdt.rs, percpu.rs) loaded.
pub unsafe fn init() {
    let leaks = super::spec::found().meltdown;
    let forced = cfg!(feature = "separate-tables");
    if !leaks && !forced {
        kprintln!("[memory] separate tables for programs: not needed (the CPU does not leak kernel memory)");
        return;
    }
    // SAFETY: the direct map reaches every frame.
    let part = mm::with_frames(|frames| unsafe { PageTables::new(frames, mm::DIRECT_MAP) }).expect("no frame for the kernel part");
    *KERNEL_PART.lock() = Some(part);
    ON.store(true, Ordering::Relaxed);
    // The entry code: read and run.
    // Linker symbols: only their addresses are taken.
    let code = (&raw const __user_entry_start) as u64..(&raw const __user_entry_end) as u64;
    expose(code, Flags::NONE);
    expose(super::idt::idt_range(), mm::no_execute());
    kprintln!(
        "[memory] separate tables for programs (K94): {}",
        if leaks { "this CPU leaks kernel memory (Meltdown)" } else { "forced on (`separate-tables`)" }
    );
}

/// Sets up the CPU this runs on, if separate tables are on: its block,
/// tables and double-fault stack in the kernel part, its TSS's stack for
/// entries from user mode the block's entry stack, and no global pages.
///
/// # Safety
/// On each CPU, after `init` on the boot CPU and after this CPU's block
/// is installed; interrupts off.
pub unsafe fn init_cpu(double_fault_stack: Range<u64>) {
    if !on() {
        return;
    }
    let block = percpu::current();
    let data = Flags::WRITABLE | mm::no_execute();
    expose(block as u64..block as u64 + size_of::<percpu::PerCpu>() as u64, data);
    // SAFETY: this CPU's block and tables, installed.
    unsafe {
        expose(super::gdt::tables_range((*block).tables), data);
        expose(double_fault_stack, data);
        (*block).split = 1;
        super::gdt::set_kernel_stack(block as u64 + percpu::ENTRY_STACK_TOP as u64);
        // No global pages: the kernel's would outlive a CR3 load.
        let cr4: u64;
        core::arch::asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
        core::arch::asm!("mov cr4, {}", in(reg) cr4 & !(1 << 7), options(nostack, preserves_flags));
    }
}

/// The same for a CPU switched off and started again (K256): its pages
/// are in the kernel part already, its block says so and its TSS holds
/// its entry stack (memory INIT does not touch); only CR4's global-page
/// bit, which INIT and `set_control` gave back, is cleared again.
///
/// # Safety
/// On that CPU, interrupts off, its tables loaded.
pub unsafe fn init_cpu_again() {
    if !on() {
        return;
    }
    // SAFETY: the caller's promise; as in `init_cpu`.
    unsafe {
        let block = percpu::current();
        super::gdt::set_kernel_stack(block as u64 + percpu::ENTRY_STACK_TOP as u64);
        let cr4: u64;
        core::arch::asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
        core::arch::asm!("mov cr4, {}", in(reg) cr4 & !(1 << 7), options(nostack, preserves_flags));
    }
}

/// The boot CPU's double-fault stack.
pub fn boot_double_fault_stack() -> Range<u64> {
    super::gdt::boot_double_fault_stack()
}

/// Gives a new process's tables their user-mode root, if separate tables
/// are on: its physical address, or 0.
/// Lock order: the kernel part, then the frames.
pub fn add_user_root(tables: &mut PageTables) -> Result<u64, ()> {
    if !on() {
        return Ok(0);
    }
    let part = KERNEL_PART.lock();
    let part = part.as_ref().expect("on, so made");
    if mm::with_frames(|frames| tables.add_shadow(part, frames)) {
        Ok(tables.shadow().map_or(0, |root| root.as_u64()))
    } else {
        Err(())
    }
}
