//! The kernel's start on i686 (K175, k175-5a): `kernel_main`, called by
//! arch/x86/entry.rs with what the multiboot loader left in eax and ebx,
//! paging on (the boot tables: the first GiB at 0 and at 0x8000_0000).
//!
//! As far as this first slice goes: the console, the CPU's tables (GDT,
//! TSS, IDT) and a breakpoint's round trip, what paging the entry turned
//! on, and what the loader says about memory - read, reported, and
//! checked against k175-4's low memory. Then the machine is switched
//! off. The memory manager (the kernel's own PAE tables, the frame
//! allocator, the heap), interrupts, the timer, threads, the other CPUs
//! and programs are k175-5b's: none of them is started here.

use core::arch::asm;
use core::ops::Range;

use kernel64::i686::multiboot::{self, Info};
use kernel64::i686::{early, KERNEL_LINK, KERNEL_WINDOW, LOAD_ADDRESS};
use kernel64::memory::windows::W32;

use crate::arch;

const MIB: u64 = 1 << 20;

#[no_mangle]
pub extern "C" fn kernel_main(magic: u32, info: u32) -> ! {
    arch::init_early_console();

    kprintln!();
    kprintln!("Hello from TheTaaJ!");
    kprintln!("32-bit kernel on i686, kernel_main at {:p}", kernel_main as *const ());

    // From here on, a CPU fault is a message rather than a reset.
    arch::init_cpu();
    kprintln!("[cpu] GDT, TSS and IDT loaded");
    arch::breakpoint();
    kprintln!("[cpu] resumed after the breakpoint - exceptions round-trip");

    report_paging();

    kprintln!();
    if magic != multiboot::BOOTLOADER_MAGIC || magic != arch::multiboot_magic() || info != arch::multiboot_info() {
        kprintln!("[boot] not a multiboot loader: eax was {magic:#x} (not {:#x}), ebx {info:#x}", multiboot::BOOTLOADER_MAGIC);
    } else {
        report_loader(info);
    }

    kprintln!();
    kprintln!("[kernel] i686: k175-5a's checks done; the memory manager, interrupts, threads and programs are k175-5b's");
    kprintln!("[kernel] switching the machine off");
    power_off()
}

/// What `_start` turned on, read back from the CPU.
fn report_paging() {
    let (cr0, cr3, cr4): (u32, u32, u32);
    // SAFETY: reading control registers has no side effects.
    unsafe {
        asm!("mov {}, cr0", out(reg) cr0, options(nomem, nostack, preserves_flags));
        asm!("mov {}, cr3", out(reg) cr3, options(nomem, nostack, preserves_flags));
        asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
    }
    assert!(cr4 & early::CR4_PAE != 0, "PAE is off: CR4 {cr4:#x}");
    assert!(cr0 & (early::CR0_PG | early::CR0_WP) == early::CR0_PG | early::CR0_WP, "paging or write protection is off: CR0 {cr0:#x}");
    kprintln!(
        "[paging] PAE on, root at {cr3:#x}: the first {} MiB at 0 and at {KERNEL_WINDOW:#x}, in 2 MiB pages; NX {}",
        early::REACH / MIB,
        if arch::no_execute() { "on (EFER.NXE)" } else { "off: the CPU has none" }
    );
    kprintln!("[paging] loaded at {LOAD_ADDRESS:#x}, running at {KERNEL_LINK:#x}");
}

/// The bytes at physical `range`, through the boot tables' window - if
/// all of them are in it.
fn physical(range: Range<u64>) -> Option<&'static [u8]> {
    if range.start > range.end || range.end > early::REACH {
        return None;
    }
    // SAFETY: inside what the boot tables map at the window; the loader's
    // structures there are only read, and nothing writes them while the
    // kernel runs (no allocator yet).
    Some(unsafe { core::slice::from_raw_parts((KERNEL_WINDOW + range.start) as *const u8, (range.end - range.start) as usize) })
}

/// A NUL-ended string of the loader's, at most 256 bytes of it.
fn string(address: u32) -> &'static str {
    let address = u64::from(address);
    let Some(bytes) = physical(address..(address + 256).min(early::REACH)) else {
        return "(out of reach)";
    };
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    core::str::from_utf8(&bytes[..end]).unwrap_or("(not UTF-8)")
}

fn report_loader(address: u32) {
    let start = u64::from(address);
    let Some(bytes) = physical(start..start + multiboot::info::SIZE as u64) else {
        kprintln!("[boot] the loader's information at {address:#x} is out of the boot tables' reach");
        return;
    };
    let info = Info::parse(bytes.try_into().expect("the information's size"));
    let name = info.loader_name.map_or("(unnamed)", string);
    kprintln!("[boot] multiboot loader {name:?}, information at {address:#x} (flags {:#x})", info.flags);
    if let Some(line) = info.command_line {
        kprintln!("[boot] command line {:?}", string(line));
    }
    if let Some((lower, upper)) = info.memory {
        kprintln!("[boot] memory: {lower} KiB below 1 MiB, {} MiB above", upper / 1024);
    }
    let Some((map, length)) = info.map else {
        kprintln!("[boot] no memory map: the loader gave only the two sizes");
        return;
    };
    let Some(map) = physical(u64::from(map)..u64::from(map) + u64::from(length)) else {
        kprintln!("[boot] the memory map at {map:#x} is out of the boot tables' reach");
        return;
    };
    let (mut usable, mut kept) = (0u64, 0u64);
    for region in multiboot::regions(map) {
        let range = region.base..region.base.saturating_add(region.length);
        kprintln!(
            "[boot]   {:#012x} - {:#012x}  {}",
            range.start,
            range.end,
            if region.usable() { "usable" } else { "reserved" }
        );
        if region.usable() {
            usable += region.length;
            kept += W32.low_part(range).map_or(0, |low| low.end - low.start);
        }
    }
    let low = W32.low_memory.unwrap_or(0);
    kprintln!(
        "[boot] {} MiB usable; {} MiB of it in low memory (below {} MiB, k175-4), {} MiB above it, left out",
        usable / MIB,
        kept / MIB,
        low / MIB,
        (usable - kept) / MIB
    );
}

/// QEMU's ACPI power-off: SLP_EN with sleep type 0 (S5 in QEMU's DSDT)
/// in PM1a's control register at 0x604, as QEMU's FADT names it (both
/// its PCs, with SeaBIOS; kernel64::acpi's FADT test has the same
/// value). The kernel reads no FADT yet (k175-5b's ACPI): elsewhere this
/// does nothing and the CPU stops.
fn power_off() -> ! {
    // SAFETY: on QEMU's PCs the PM1a control register; on another
    // machine an unused port. Nothing runs after it.
    unsafe { asm!("out dx, ax", in("dx") 0x604u16, in("ax") 0x2000u16, options(nomem, nostack)) };
    // The machine goes off a little after the write, not at it: QEMU
    // carried on long enough to print half of the line below. So a
    // while (some tens of milliseconds) before it is called a failure.
    for _ in 0..50_000_000u32 {
        core::hint::spin_loop();
    }
    kprintln!("[power] the machine could not be switched off: the CPU stops here");
    arch::halt_forever()
}
