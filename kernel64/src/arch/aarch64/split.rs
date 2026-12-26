//! Separate tables for user mode on AArch64 (K94's AArch64 half): on a
//! CPU that leaks kernel memory to programs (Meltdown - the Cortex-A75),
//! the kernel's tables are not in the CPU while a program runs.
//!
//! x86's account is in arch/x86_64/split.rs. AArch64 makes it simpler:
//! the CPU has two root registers, TTBR0 for the low half (a process's
//! own tree) and TTBR1 for the high half (the kernel's). So no process
//! needs a second tree of its own, as each does on x86. One tree, the
//! *trampoline's*, stands in for the kernel's in TTBR1 while any program
//! runs. It maps two things, at their usual addresses:
//!
//!   - the trampoline's code (`.text.tramp`, below): the vector table
//!     VBAR_EL1 points at, and the way out;
//!   - the trampoline's data (`.data.tramp`): the two TTBR1 values.
//!
//! Nothing else: not the kernel's stacks, not its data, not the direct
//! map. A program's read of a kernel address finds no translation at all
//! (a translation fault, where the kernel's own tree would give a
//! permission fault), so there is nothing for the CPU to read ahead of
//! the check.
//!
//! # The way in
//!
//! VBAR_EL1 points at `tramp_vectors` for good. Its eight slots for the
//! kernel's own exceptions are one branch each, to the same slot of the
//! real table (vectors.rs) - the kernel's tree is loaded then. Its eight
//! slots for a program's (64-bit and 32-bit; synchronous, IRQ, FIQ,
//! SError) load the kernel's tree first: with every register the
//! program's, x30 is parked in TPIDRRO_EL0 (a register the kernel's
//! own code never needs at that point; Linux parks it there too), the
//! ASID switched to the kernel's, the kernel's tree put in TTBR1, x30
//! taken back, and the real slot entered as if the CPU had gone there.
//!
//! # The way out
//!
//! vectors.rs's `exception_return`, going back to a program with these
//! tables on, restores every register and branches to `tramp_exit`
//! instead of running `eret` itself. That masks every interrupt (an
//! exception taken there, at EL1 with the trampoline's tree, would find
//! the kernel's vectors unmapped), parks x30, puts the trampoline's tree
//! in TTBR1, switches to the program's ASID, takes x30 back, clears
//! TPIDRRO_EL0 (a program can read it: it must not see another
//! program's x30) and returns.
//!
//! # ASIDs
//!
//! The kernel's pages are not global when this is on (mm.rs,
//! `set_no_global`): a global entry would stay in the TLB when TTBR1
//! changes, and the kernel's page would be as reachable as before. So
//! each entry is kept under the ASID the CPU had when it walked the
//! tree, and each process has two: its tag (spaces.rs) for its time in
//! the kernel, and the tag with bit 7 set for its time in user mode.
//! An entry of the kernel's tree is only ever made under the first, so
//! a program never finds one. Switching the tag is changing TTBR0's
//! ASID field (TCR_EL1.A1 is 0: the ASID is TTBR0's): no TLB is emptied
//! at any switch. Tags 128 to 255 are not given (`spaces::keep_back_from`).
//! Forgetting a tag forgets both halves (mmu.rs). Forgetting a page is
//! `tlbi vaae1is`, every ASID, as before.
//!
//! The order of the two register writes matters. On the way in the ASID
//! changes first, then TTBR1, with an `isb` between: for a moment the
//! kernel's ASID walks the trampoline's tree, which maps nothing the
//! kernel's does not map the same way. Done the other way round, the
//! CPU could walk the kernel's tree under the program's ASID, and leave
//! entries a program would then find. On the way out the same: TTBR1
//! first, then the ASID.
//!
//! # When
//!
//! As Linux decides (`kernel64::aarch64::meltdown`): unless the CPU says
//! CSV3, or is a design known not to leak. The `separate-tables` feature
//! turns it on anyway, for testing on CPUs that do not leak (every one
//! QEMU has). Never on a ThunderX with erratum 27456. Decided on the
//! boot CPU before the kernel's tables are made, since they must be made
//! without global pages.

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};

use kernel64::aarch64::{meltdown, Meltdown};
use kernel64::memory::addr::{VirtAddr, PAGE_SIZE};
use kernel64::paging::{Flags, PageTables};

use crate::irqlock::IrqLock;
use crate::mm;

/// The bit of TTBR0 that makes a tag the user side's ASID: ASID bit 7
/// (bits 48-55 are the 8-bit ASID).
pub const USER_ASID: u64 = 1 << 55;

/// The first tag never given to a process when this is on.
const FIRST_KEPT_BACK: u16 = 128;

/// Decided: separate tables (set before the kernel's tables are made).
static DECIDED: AtomicBool = AtomicBool::new(false);
/// What the CPU was found to be (`Meltdown` as a number), for the report.
static FOUND: AtomicU8 = AtomicU8::new(0);

/// Read by `exception_return` (vectors.rs): nonzero once the
/// trampoline's tree is made, and from then on every return to a
/// program goes through `tramp_exit`. Set once, before any program.
#[no_mangle]
pub static K94_SEPARATE: AtomicU64 = AtomicU64::new(0);

/// The trampoline's tree, kept for the selftest.
static TRAMPOLINE: IrqLock<Option<PageTables>> = IrqLock::new(None);

global_asm!(
    r#"
    // ---- the trampoline: the only kernel code a program's TTBR1 maps ----
    // Pages of its own: nothing else of the kernel shares them.
    .section .text.tramp, "ax"
    .balign {page}
    .global tramp_vectors
tramp_vectors:
    // The kernel's own exceptions: the kernel's tree is in TTBR1.
    .irp    n, 0,1,2,3,4,5,6,7
    .balign 0x80
    b       exception_vectors + \n * 0x80
    .endr

    // A program's: the kernel's tree first. Every register is the
    // program's, and must reach the real slot as it was.
    .irp    n, 8,9,10,11,12,13,14,15
    .balign 0x80
    msr     tpidrro_el0, x30
    mrs     x30, ttbr0_el1
    bic     x30, x30, #{user_asid}  // the kernel's ASID first...
    msr     ttbr0_el1, x30
    isb
    adrp    x30, tramp_kernel_root
    ldr     x30, [x30, :lo12:tramp_kernel_root]
    msr     ttbr1_el1, x30          // ...then the kernel's tree
    isb
    mrs     x30, tpidrro_el0
    b       exception_vectors + \n * 0x80
    .endr

    // Reached from `exception_return` with every register the
    // program's, ELR and SPSR set, and the kernel's stack pointer back
    // at the top of the thread's stack.
    .balign 0x80
    .global tramp_exit
tramp_exit:
    msr     daifset, #0xf           // nothing taken with the kernel unmapped
    msr     tpidrro_el0, x30
    adrp    x30, tramp_user_root
    ldr     x30, [x30, :lo12:tramp_user_root]
    msr     ttbr1_el1, x30          // the trampoline's tree first...
    isb
    mrs     x30, ttbr0_el1
    orr     x30, x30, #{user_asid}  // ...then the program's ASID
    msr     ttbr0_el1, x30
    mrs     x30, tpidrro_el0
    msr     tpidrro_el0, xzr        // a program reads it: nothing left in it
    eret                            // synchronises: TTBR0 applies from here
    .balign {page}
    .global tramp_text_end
tramp_text_end:

    // ---- what the trampoline reads: a page of its own ----
    .section .data.tramp, "aw"
    .balign {page}
    .global tramp_kernel_root
tramp_kernel_root:
    .quad   0                       // TTBR1 in the kernel
tramp_user_root:
    .quad   0                       // TTBR1 in user mode
    .balign {page}
    .global tramp_data_end
tramp_data_end:
"#,
    page = const PAGE_SIZE,
    user_asid = const USER_ASID,
);

extern "C" {
    static tramp_vectors: u8;
    static tramp_text_end: u8;
    static mut tramp_kernel_root: u64;
    static tramp_data_end: u8;
}

/// Where the trampoline's vectors are: VBAR_EL1 when this is on.
pub fn vectors() -> u64 {
    &raw const tramp_vectors as u64
}

/// Decides, from this CPU and the `separate-tables` feature. On the boot
/// CPU, first of all - before the vectors are loaded and before the
/// memory manager makes the kernel's tables.
pub fn decide() {
    let midr: u64;
    let pfr0: u64;
    // SAFETY: reading ID registers changes nothing.
    unsafe {
        asm!("mrs {}, midr_el1", out(reg) midr, options(nomem, nostack, preserves_flags));
        asm!("mrs {}, id_aa64pfr0_el1", out(reg) pfr0, options(nomem, nostack, preserves_flags));
    }
    let found = meltdown(midr, pfr0);
    FOUND.store(found as u8, Ordering::Relaxed);
    let on = found != Meltdown::CannotSeparate && (found == Meltdown::Leaks || cfg!(feature = "separate-tables"));
    if on {
        // Two ASIDs a process (above): only tags below 128 are given.
        crate::spaces::keep_back_from(FIRST_KEPT_BACK);
    }
    DECIDED.store(on, Ordering::Relaxed);
}

/// Separate tables were decided on (`decide`).
pub fn decided() -> bool {
    DECIDED.load(Ordering::Relaxed)
}

fn found() -> Meltdown {
    match FOUND.load(Ordering::Relaxed) {
        x if x == Meltdown::SafeBySaying as u8 => Meltdown::SafeBySaying,
        x if x == Meltdown::SafeByDesign as u8 => Meltdown::SafeByDesign,
        x if x == Meltdown::Leaks as u8 => Meltdown::Leaks,
        _ => Meltdown::CannotSeparate,
    }
}

/// The trampoline's code and data, as address ranges.
fn ranges() -> [core::ops::Range<u64>; 2] {
    [
        &raw const tramp_vectors as u64..&raw const tramp_text_end as u64,
        &raw const tramp_kernel_root as u64..&raw const tramp_data_end as u64,
    ]
}

/// Makes the trampoline's tree and turns the way out through it on. On
/// the boot CPU, after the memory manager, before any program.
pub fn init() {
    if !decided() {
        let why = match found() {
            Meltdown::SafeBySaying => "not needed (the CPU says CSV3)",
            Meltdown::SafeByDesign => "not needed (a design known not to leak kernel memory)",
            Meltdown::CannotSeparate => "not possible (a ThunderX with erratum 27456)",
            Meltdown::Leaks => "off",
        };
        kprintln!("[memory] separate tables for programs (K94): {why}");
        return;
    }
    let [text, data] = ranges();
    // SAFETY: the direct map reaches every frame.
    let mut tree = mm::with_frames(|frames| unsafe { PageTables::new(frames, mm::DIRECT_MAP) }).expect("no frame for the trampoline's tables");
    tree.set_no_global();
    // The flags the kernel's own tree has for these pages (mm.rs,
    // `map_kernel`): the trampoline's tree is walked under the kernel's
    // ASID too, for a moment on each way in and out, and two entries of
    // one ASID for one address must agree.
    mm::with_memory(|kernel, frames| {
        tree.mirror(kernel, text.clone(), Flags::NONE, frames).expect("mapping the trampoline's code");
        tree.mirror(kernel, data.clone(), Flags::WRITABLE | mm::no_execute(), frames).expect("mapping the trampoline's data");
    });
    let kernel_root: u64;
    // SAFETY: reading the register this CPU's kernel tree is in.
    unsafe { asm!("mrs {}, ttbr1_el1", out(reg) kernel_root, options(nomem, nostack, preserves_flags)) };
    assert_eq!(kernel_root, mm::kernel_root(), "TTBR1 is not the kernel's tree");
    // SAFETY: the trampoline's data, in .data, read only by the
    // trampoline - and no program has run yet, so no CPU is in it.
    unsafe {
        let words = &raw mut tramp_kernel_root;
        words.write_volatile(kernel_root);
        words.add(1).write_volatile(tree.root().as_u64());
        // The tree's tables and the two words are written before any CPU
        // can go to a program through them.
        asm!("dsb ish", options(nostack, preserves_flags));
    }
    *TRAMPOLINE.lock() = Some(tree);
    K94_SEPARATE.store(1, Ordering::Release);
    kprintln!(
        "[memory] separate tables for programs (K94): {}; a program's TTBR1 maps the trampoline only ({:#x}, {} KiB code, {} KiB data)",
        if found() == Meltdown::Leaks { "this CPU may leak kernel memory (Meltdown)" } else { "forced on (`separate-tables`)" },
        text.start,
        (text.end - text.start) / 1024,
        (data.end - data.start) / 1024,
    );
    selftest();
}

/// What the trampoline's tree maps: its own pages, at the kernel's
/// frames, and nothing else of the upper half - counted page by page by
/// walking the tree, and some of the kernel's places looked up.
fn selftest() {
    let [text, data] = ranges();
    let boxed = alloc::boxed::Box::new(0u64);
    let stack = 0u64;
    let guard = TRAMPOLINE.lock();
    let tree = guard.as_ref().expect("made");
    let pages = ((text.end - text.start) + (data.end - data.start)) / PAGE_SIZE;
    let mapped = tree.count_mapped(0xFFFF_0000_0000_0000..u64::MAX);
    assert_eq!(mapped as u64, pages, "the trampoline's tree maps more of the kernel than the trampoline");
    mm::with_memory(|kernel, _| {
        for at in [text.start, text.end - 8, data.start] {
            let here = tree.translate(VirtAddr::new(at)).map(|found| found.physical);
            assert_eq!(here, kernel.translate(VirtAddr::new(at)).map(|found| found.physical), "the trampoline at {at:#x} is not the kernel's");
        }
    });
    let elsewhere = [
        selftest as *const () as u64,
        &raw const K94_SEPARATE as u64,
        &raw const *boxed as u64,
        &raw const stack as u64,
        mm::DIRECT_MAP + crate::arch::mmu::kernel_physical(text.start),
        kernel64::aarch64::DEVICE_WINDOW,
        0xFFFF_FFFF_8010_0000, // what the peek program reads
    ];
    for at in elsewhere {
        assert!(tree.translate(VirtAddr::new(at)).is_none(), "the trampoline's tree maps {at:#x}");
    }
    kprintln!(
        "[selftest] separate tables: the trampoline's tree maps {mapped} pages, all the trampoline's; the kernel's code, data, heap, stack, direct map and devices not at all"
    );
}
