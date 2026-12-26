//! Separate tables for user mode on AArch64 (K94's AArch64 half): on a
//! CPU that leaks kernel memory to programs (Meltdown - the Cortex-A75),
//! the kernel's tables are not in the CPU while a program runs.
//!
//! x86's account is in arch/x86_64/split.rs. AArch64 makes it simpler:
//! the CPU has two root registers, TTBR0 for the low half (a process's
//! own tree) and TTBR1 for the high half (the kernel's). So no process
//! needs a second tree of its own, as each does on x86. One tree, the
//! *trampoline's*, stands in for the kernel's in TTBR1 while any program
//! runs. It maps one thing, at its usual address: the trampoline's code
//! (`.text.tramp`, below), the vector table VBAR_EL1 points at and the
//! way out. No data: the way in and out read nothing but TTBR1.
//!
//! Nothing else: not the kernel's stacks, not its data, not the direct
//! map. A program's read of a kernel address finds no translation at all
//! (a translation fault, where the kernel's own tree would give a
//! permission fault), so there is nothing for the CPU to read ahead of
//! the check.
//!
//! # ASIDs: in TTBR1, so tree and ASID change in one write
//!
//! The kernel's pages are not global when this is on (mm.rs,
//! `set_no_global`): a global entry would stay in the TLB when TTBR1
//! changes, and the kernel's page would be as reachable as before. So
//! every entry - leaf or walk cache, which keeps the tables met on the
//! way down - is kept under the ASID the CPU had when it walked the tree.
//! Each process has two, from its tag (spaces.rs):
//!
//!   K = tag             its time in the kernel: TTBR1 the kernel's tree
//!   U = tag | 0x80      its time in user mode: TTBR1 the trampoline's
//!
//! so tags are 1 to 127 (`spaces::keep_back_from`). Forgetting a tag
//! forgets both (mmu.rs). Forgetting a page is `tlbi vaae1is`, every
//! ASID, as before. No TLB is emptied at any switch.
//!
//! The ASID is TTBR1's (TCR_EL1.A1 is 1, for every kernel, this on or
//! off - mmu.rs, `activate_space`). So the way in and out change the tree
//! and the ASID in one `msr ttbr1_el1`: no ASID is ever in use with
//! both trees in TTBR1, and no walk-cache entry of one tree can be found
//! under the other's ASID. (k94-a64-1 kept the ASID in TTBR0, and two
//! writes left a moment where one ASID had both trees: the kernel's
//! ASID could keep the trampoline's level-2 table and its next fetch
//! fault for ever. k94-a64-2's first fix, a third ASID for that moment,
//! still let one ASID hold two walk-cache chains for one address - an
//! Arm CPU may report that as a TLB conflict. This is Linux's way.)
//!
//! Two, not one: TTBR0, the process's tree, is the same under K and U,
//! but TTBR1 is not, and an ASID must see one TTBR1 tree only.
//!
//! The two top tables lie a page apart in the image (`ROOTS`), so the
//! write's value is TTBR1's own, a page down or up, bit 55 cleared or
//! set - as Linux's `tramp_map_kernel` does it. Nothing is read from
//! memory, and no address of the kernel's tables is stored where a
//! program's tree maps it.
//!
//! # The way in
//!
//! VBAR_EL1 points at `tramp_vectors` for good. Its eight slots for the
//! kernel's own exceptions are one branch each, to the same slot of the
//! real table (vectors.rs) - the kernel's tree is loaded then. Its eight
//! slots for a program's (64-bit and 32-bit; synchronous, IRQ, FIQ,
//! SError) park x30 in TPIDRRO_EL0 (a register the kernel's own code
//! never needs at that point; Linux parks it there too), write TTBR1
//! (the kernel's tree and K), `isb`, take x30 back, and enter the real
//! slot as if the CPU had gone there.
//!
//! # The way out
//!
//! vectors.rs's `exception_return`, going back to a program with these
//! tables on, restores every register and branches to `tramp_exit`
//! instead of running `eret` itself. That masks every interrupt (an
//! exception taken there, at EL1 with the trampoline's tree, would find
//! the kernel's vectors unmapped), parks x30, writes TTBR1 (the
//! trampoline's tree and U; `eret` synchronises it), takes x30 back,
//! clears TPIDRRO_EL0 (a program can read it: it must not see another
//! program's x30), and returns.
//!
//! # When
//!
//! As Linux decides (`kernel64::aarch64::meltdown`): unless the CPU says
//! CSV3, or is a design known not to leak. The `separate-tables` feature
//! turns it on anyway, for testing on CPUs that do not leak (every one
//! QEMU has). Never on a ThunderX with erratum 27456. Decided on the
//! boot CPU before the kernel's tables are made, since they must be made
//! without global pages.
//!
//! The other CPUs cannot be asked then: a CPU's MIDR_EL1 and ID registers
//! are read on it, and it runs only once started. The device tree does
//! not say enough either (an SDM845's eight cores are all "qcom,kryo385",
//! its gold ones leaking and its silver ones not), nor do PSCI and ACPI's
//! MADT. So each CPU checks itself as it starts (`refused`, k94-a64-2):
//! one that would leak into tables not kept apart - or that cannot run
//! with them apart - is left out, as Linux leaves out a CPU that comes
//! late, and the boot says why.

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};

use kernel64::aarch64::{meltdown, Meltdown};
use kernel64::memory::addr::{PhysAddr, VirtAddr, PAGE_SIZE};
use kernel64::paging::{Flags, Format, PageTables};

use crate::irqlock::IrqLock;
use crate::mm;

/// The bit of TTBR1 that makes a tag the user side's ASID (U): ASID bit 7
/// (bits 48-55 are the 8-bit ASID; TCR_EL1.A1 is 1, so TTBR1's is the
/// one in use).
pub const USER_ASID: u64 = 1 << 55;

/// The first tag never given to a process when this is on: the tag's
/// bits stop below U's.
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

/// The two top tables, side by side in the kernel's image: the kernel's
/// (used when this is on, mm.rs), then the trampoline's, one page
/// further. The way in and out find one from the other by that page,
/// with TTBR1 the only register they have (Linux keeps `tramp_pg_dir`
/// and `swapper_pg_dir` together for the same reason). Aligned to the
/// biggest page (K205): a table is aligned to its size. Zero, as .bss
/// is: two empty trees.
#[repr(C, align(65536))]
struct Roots([u8; 2 * PAGE_SIZE as usize]);
static mut ROOTS: Roots = Roots([0; 2 * PAGE_SIZE as usize]);

/// The physical address of the kernel's top table when this is on (the
/// first of `ROOTS`); the trampoline's is one page above.
pub fn kernel_root_frame() -> PhysAddr {
    PhysAddr::new(super::mmu::kernel_physical(&raw const ROOTS as u64))
}

global_asm!(
    r#"
    // ---- the trampoline: the only kernel code a program's TTBR1 maps ----
    // A page of its own: nothing else of the kernel shares it. It reads
    // no memory: TTBR1's value is all it needs.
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
    // program's, and must reach the real slot as it was. TTBR1 holds
    // the trampoline's tree and U; one write makes it the kernel's tree
    // and K, together (TCR_EL1.A1 is 1: the ASID is TTBR1's).
    .irp    n, 8,9,10,11,12,13,14,15
    .balign 0x80
    msr     tpidrro_el0, x30
    mrs     x30, ttbr1_el1
    sub     x30, x30, #{page}       // the kernel's top table, a page below
    bic     x30, x30, #{user_asid}  // U to K
    msr     ttbr1_el1, x30
    isb                             // K and the kernel's tree from here
    mrs     x30, tpidrro_el0
    b       exception_vectors + \n * 0x80
    .endr

    // The same for a CPU with Qualcomm's erratum 1003 (`falkor_e1003`),
    // 2 KiB on, so that VBAR's bit 11 tells `tramp_exit` which it is:
    // after the switch, K's entries are forgotten, since the CPU may
    // have tagged a walk-cache entry of U's - the trampoline's tree - as
    // K's. (Linux forgets the trampoline's 2 MiB only, by address: its
    // trampoline has a 2 MiB of its own. Here the trampoline shares its
    // 2 MiB with the kernel's code, and one register is all there is to
    // name what to forget with; so all of K.)
    .balign 0x800
    .global tramp_vectors_e1003
tramp_vectors_e1003:
    .irp    n, 0,1,2,3,4,5,6,7
    .balign 0x80
    b       exception_vectors + \n * 0x80
    .endr
    .irp    n, 8,9,10,11,12,13,14,15
    .balign 0x80
    msr     tpidrro_el0, x30
    mrs     x30, ttbr1_el1
    sub     x30, x30, #{page}
    bic     x30, x30, #{user_asid}
    msr     ttbr1_el1, x30
    isb
    tlbi    aside1, x30             // K, from bits 48-63: erratum 1003
    dsb     nsh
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
    mrs     x30, vbar_el1
    tbnz    x30, #11, 1f            // this CPU has erratum 1003
    mrs     x30, ttbr1_el1
    add     x30, x30, #{page}       // the trampoline's top table
    orr     x30, x30, #{user_asid}  // K to U
    msr     ttbr1_el1, x30
    mrs     x30, tpidrro_el0
    msr     tpidrro_el0, xzr        // a program reads it: nothing left in it
    eret                            // synchronises: TTBR1 applies from here
1:
    mrs     x30, ttbr1_el1
    add     x30, x30, #{page}
    orr     x30, x30, #{user_asid}
    msr     ttbr1_el1, x30
    isb
    // U's entries forgotten: the CPU may have tagged a walk-cache entry
    // of the kernel's tree as U's - the very thing these tables keep
    // from a program. (Linux does not do this on its way out; its
    // trampoline's 2 MiB holds nothing else. Here it is the kernel's
    // code's 2 MiB.)
    tlbi    aside1, x30
    dsb     nsh
    isb
    mrs     x30, tpidrro_el0
    msr     tpidrro_el0, xzr
    eret
    .balign {page}
    .global tramp_text_end
tramp_text_end:
"#,
    page = const PAGE_SIZE,
    user_asid = const USER_ASID,
);

extern "C" {
    static tramp_vectors: u8;
    static tramp_vectors_e1003: u8;
    static tramp_text_end: u8;
}

// The user side's ASID is bit 7 of an 8-bit ASID only while TCR_EL1.AS
// is clear (8-bit ASIDs): with 16-bit ASIDs, bit 55 would be the middle
// of the ASID, and K and U would no longer be one tag's pair. (Linux's
// USER_ASID_FLAG is bit 48, the ASID's lowest bit, which holds at either
// width; here the tag is the low bits and the flag the top one.)
const _: () = assert!(
    kernel64::aarch64::translation_control(0) & 1 << 36 == 0 && USER_ASID == 1 << (48 + 7),
    "USER_ASID is ASID bit 7 only with 8-bit ASIDs"
);

/// Where the trampoline's vectors are, for this CPU: VBAR_EL1 when this
/// is on. A CPU with Qualcomm's erratum 1003 gets the table that
/// forgets the new ASID's entries after each switch, 2 KiB on; asked on
/// each CPU (vectors.rs's `init`), so one table per CPU, as Linux applies
/// the erratum per CPU.
pub fn vectors() -> u64 {
    let (midr, _) = this_cpu();
    if kernel64::aarch64::falkor_e1003(midr) {
        &raw const tramp_vectors_e1003 as u64
    } else {
        &raw const tramp_vectors as u64
    }
}

/// Decides, from this CPU and the `separate-tables` feature. On the boot
/// CPU, first of all - before the vectors are loaded and before the
/// memory manager makes the kernel's tables.
pub fn decide() {
    let (midr, pfr0) = this_cpu();
    let found = meltdown(midr, pfr0);
    FOUND.store(found as u8, Ordering::Relaxed);
    let on = found != Meltdown::CannotSeparate && (found == Meltdown::Leaks || cfg!(feature = "separate-tables"));
    if on {
        // Two ASIDs a process (above): only tags below 128 are given.
        crate::spaces::keep_back_from(FIRST_KEPT_BACK);
    }
    DECIDED.store(on, Ordering::Relaxed);
}

/// This CPU's MIDR_EL1 if it must be left out (k94-a64-2): it may leak
/// kernel memory and the kernel's tables are not kept apart, or it
/// cannot run with them apart (`kernel64::aarch64::refuse_cpu`). Asked by
/// every CPU after the first as it starts, and again when it is brought
/// back (K256), before it touches anything shared.
pub fn refused() -> Option<u64> {
    let (midr, pfr0) = this_cpu();
    kernel64::aarch64::refuse_cpu(meltdown(midr, pfr0), decided()).then_some(midr)
}

fn this_cpu() -> (u64, u64) {
    let midr: u64;
    let pfr0: u64;
    // SAFETY: reading ID registers changes nothing.
    unsafe {
        asm!("mrs {}, midr_el1", out(reg) midr, options(nomem, nostack, preserves_flags));
        asm!("mrs {}, id_aa64pfr0_el1", out(reg) pfr0, options(nomem, nostack, preserves_flags));
    }
    (midr, pfr0)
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

/// The trampoline's code, as an address range.
fn text() -> core::ops::Range<u64> {
    &raw const tramp_vectors as u64..&raw const tramp_text_end as u64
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
    let text = text();
    // `tramp_exit` tells the tables apart by VBAR's bit 11 (the assembler
    // cannot check this itself: it lays the code out after the check).
    assert_eq!(
        (&raw const tramp_vectors as u64 & 0xFFF, &raw const tramp_vectors_e1003 as u64 - &raw const tramp_vectors as u64),
        (0, 0x800),
        "the erratum's vectors must be 2 KiB after the others, on a page"
    );
    let kernel_root = kernel_root_frame().as_u64();
    let ttbr1: u64;
    // SAFETY: reading the register this CPU's kernel tree is in.
    unsafe { asm!("mrs {}, ttbr1_el1", out(reg) ttbr1, options(nomem, nostack, preserves_flags)) };
    // The way in and out count on these: the kernel's tree is the first
    // of `ROOTS` (mm.rs made it there), and is what TTBR1 holds.
    assert_eq!(mm::kernel_root(), kernel_root, "the kernel's top table is not the first of ROOTS");
    assert_eq!(ttbr1 & 0x0000_FFFF_FFFF_FFFF, kernel_root, "TTBR1 is not the kernel's tree");
    // SAFETY: the second of `ROOTS`, zero (.bss), in no CPU's TTBR yet,
    // and only this value changes it. Every table of the tree, the root
    // too, is written at its physical address + DIRECT_MAP: the direct
    // map covers the frames and the image's memory alike.
    let mut tree = unsafe { PageTables::adopt(PhysAddr::new(kernel_root + PAGE_SIZE), mm::DIRECT_MAP, Format::native()) };
    tree.set_no_global();
    // The flags the kernel's own tree has for this page (mm.rs,
    // `map_kernel`): the same page, as the kernel sees it.
    mm::with_memory(|kernel, frames| {
        tree.mirror(kernel, text.clone(), Flags::NONE, frames).expect("mapping the trampoline's code");
    });
    // SAFETY: only orders memory: the tree's tables are written before
    // any CPU can go to a program through them.
    unsafe { asm!("dsb ish", options(nostack, preserves_flags)) };
    *TRAMPOLINE.lock() = Some(tree);
    K94_SEPARATE.store(1, Ordering::Release);
    kprintln!(
        "[memory] separate tables for programs (K94): {}; a program's TTBR1 maps the trampoline only ({:#x}, {} KiB of code, no data)",
        if found() == Meltdown::Leaks { "this CPU may leak kernel memory (Meltdown)" } else { "forced on (`separate-tables`)" },
        text.start,
        (text.end - text.start) / 1024,
    );
    selftest();
}

/// What the trampoline's tree maps: its own pages, at the kernel's
/// frames, and nothing else of the upper half - counted page by page by
/// walking the tree, and some of the kernel's places looked up.
fn selftest() {
    let text = text();
    let boxed = alloc::boxed::Box::new(0u64);
    let stack = 0u64;
    let guard = TRAMPOLINE.lock();
    let tree = guard.as_ref().expect("made");
    let pages = (text.end - text.start) / PAGE_SIZE;
    let mapped = tree.count_mapped(0xFFFF_0000_0000_0000..u64::MAX);
    assert_eq!(mapped as u64, pages, "the trampoline's tree maps more of the kernel than the trampoline");
    mm::with_memory(|kernel, _| {
        for at in [text.start, text.end - 8] {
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
