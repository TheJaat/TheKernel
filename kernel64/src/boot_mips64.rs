//! The kernel's start on MIPS64 (K173): `kernel_main`, called by
//! arch/mips64/entry.rs with what QEMU's Malta said in a3 - the memory
//! below 256 MiB - and the YAMON environment's address (a2).
//!
//! The same steps as LoongArch's (boot_loongarch64.rs), as far as this
//! first step goes: the console, exceptions, memory, the self-tests, the
//! timer, threads, the first programs (the user checks). Then the
//! machine is switched off (Malta's reset, arch/mips64/smp.rs).

use kernel64::bootinfo::{MemoryRegion, MEMORY_USABLE};
use kernel64::devicetree::Machine;
use kernel64::mips64::{low_memory, TEXT_OFFSET};

use crate::{arch, interrupts, logtap, mm, selftest, threads};

#[no_mangle]
extern "C" fn kernel_main(memory_size: u64, environment: u64) -> ! {
    arch::mmu::set_load_address(TEXT_OFFSET);
    arch::init_early_console(None);

    kprintln!();
    kprintln!("Hello from TheTaaJ!");
    kprintln!("64-bit kernel on MIPS64, kernel_main at {:p}", kernel_main as *const ());

    arch::init_cpu();
    kprintln!("[cpu] exception vectors at EBASE, the TLB forgotten ({} entries)", arch::mmu::tlb_entries());
    arch::breakpoint();
    kprintln!("[cpu] resumed after the breakpoint - exceptions round-trip");

    let report = arch::report();
    kprintln!(
        "[cpu] CPU {}, kernel mode, no firmware; PRId {:#x}, {} TLB entries, FPU {}, UserLocal {}",
        arch::cpu(),
        report.id,
        report.tlb_entries(),
        if report.has_fpu() { "yes" } else { "no" },
        if report.has_user_local() { "yes" } else { "no (rdhwr answered by the kernel)" }
    );
    kprintln!("[cpu] the image in ckseg0 at {:#x}, physical {TEXT_OFFSET:#x}: no TLB for it", kernel64::mips64::KERNEL_WINDOW + TEXT_OFFSET);

    // Memory: what Malta's boot code said in a3, below 256 MiB. Below the
    // image are YAMON's arguments (the environment at 0x2000): kept.
    kprintln!();
    let size = low_memory(memory_size);
    kprintln!("[malta] {} MiB of memory below the I/O (a3 {memory_size:#x}), the environment at {environment:#x}", size >> 20);
    let regions = [MemoryRegion::new(0, size, MEMORY_USABLE)];
    let below_image = 0..TEXT_OFFSET;
    // SAFETY: interrupts are masked (Status.IE has been clear since the
    // first instruction) and nothing until the kernel's tables are in
    // raises an exception: mm::init writes memory and the console only.
    unsafe { arch::mmu::low_window_on() };
    mm::init(&mm::BootMemory { regions: &regions, taken: [below_image, 0..0, 0..0, 0..0], also_mapped: [0..0, 0..0] });

    logtap::start();
    selftest::run();
    arch::mmu::selftest();

    kprintln!();
    let machine = Machine::default();
    // SAFETY: once, on the only CPU running, interrupts still masked.
    match unsafe { arch::init_interrupts(&machine) } {
        Some(found) => {
            kprintln!("[irq] {}: no device lines yet", arch::interrupt_controller().name());
            kprintln!("[timer] CP0 Count, measured against the i8254: {} Hz, {} ticks a second", found.timer_hz, interrupts::HZ);
            crate::report_irq();
            arch::enable_interrupts();
            selftest::timer();
            arch::selftest_interrupts();

            kprintln!();
            // SAFETY: once, on the boot CPU, the timer set up.
            unsafe { arch::smp::start(&machine) };
            arch::spec::init(None);

            kprintln!();
            threads::init();
            selftest::threads();
            arch::smp::release();
            selftest::wakeups();

            // The port contract's step 6: programs, the user checks as
            // every CPU's (`programs::USER_CHECK`).
            kprintln!();
            selftest::user();
        }
        None => kprintln!("[irq] Count's rate could not be measured: no timer, no threads"),
    }

    kprintln!();
    kprintln!("[kernel] MIPS64: the first step's checks done");
    kprintln!("[kernel] switching the machine off");
    arch::smp::system_power(false)
}
