//! The kernel's start on MIPS64 (K173): `kernel_main`, called by
//! arch/mips64/entry.rs with what QEMU's Malta said in a3 - the memory
//! below 256 MiB - and the YAMON environment's address (a2).
//!
//! The same steps as RISC-V's (boot_riscv64.rs), as far as the port has
//! come: the console, exceptions, memory, the self-tests, the timer and
//! the i8259 pair, threads, the programs' checks (user mode, IPC, files,
//! kill). Then init (k173-4), which starts the serial port's driver and
//! the shell - or, with `noinit` on the command line (`-append`, the
//! checks' boots), the machine is switched off (Malta's reset,
//! arch/mips64/smp.rs).

use kernel64::bootinfo::{MemoryRegion, MEMORY_USABLE};
use kernel64::devicetree::{CommandLine, Machine, Range, Serial};
use kernel64::mips64::{boot_pointer, low_memory, TEXT_OFFSET, UART};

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
    let mut machine = malta(environment);
    if let Some(line) = machine.command_line.get() {
        kprintln!("[malta] command line: {line}");
    }
    // SAFETY: once, on the only CPU running, interrupts still masked.
    let threads_run = match unsafe { arch::init_interrupts(&machine) } {
        Some(found) => {
            kprintln!("[irq] {}: 15 device lines, all masked", arch::interrupt_controller().name());
            kprintln!("[timer] CP0 Count, measured against the i8254: {} Hz, {} ticks a second", found.timer_hz, interrupts::HZ);
            crate::report_irq();
            arch::enable_interrupts();
            selftest::timer();
            arch::selftest_interrupts();
            // The clock (k173-7): from the PIIX4's MC146818, as the PC's
            // from its CMOS clock. Without it CLOCK_MONOTONIC and
            // CLOCK_REALTIME read 0 for ever, which no kernel check sees
            // (they count ticks) but clib's waits did, as on s390x.
            crate::start_clock(arch::cmos::seconds(), "the MC146818", &mut kernel64::bootseed::Seed::new());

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
            // IPC, files and kill, as every CPU's boot runs them.
            selftest::ipc();
            selftest::files();
            selftest::kill();
            true
        }
        None => {
            kprintln!("[irq] Count's rate could not be measured: no timer, no threads");
            false
        }
    };

    // The PCI bus (k173-5): its functions go to init as a PC's do - a
    // virtio disk among them, which blk drives polled (no pin is routed
    // through the PIIX4 yet). The description is only for start_init,
    // which offers the bus's functions when there is one.
    kprintln!();
    if arch::pci::init() {
        machine.pci = Some(kernel64::devicetree::PciHost { ecam: Range { start: kernel64::mips64::gt64120::REGISTERS, size: 0x1000 }, coherent: true, ..Default::default() });
    }

    // Then init, and what it starts - the serial port's driver for a
    // terminal, the file service on the disk if there is one, the shell
    // - as on RISC-V (k173-4).
    let noinit = machine.command_line.get().is_some_and(|line| line.split_ascii_whitespace().any(|word| word == "noinit"));
    if threads_run && !noinit && crate::start_init(&machine, None, alloc::vec::Vec::new(), None) {
        crate::idle()
    }
    kprintln!();
    if noinit {
        kprintln!("[kernel] MIPS64: the checks done; no init (the command line says noinit)");
    } else {
        kprintln!("[kernel] MIPS64: no programs can run on this machine");
    }
    kprintln!("[kernel] switching the machine off");
    arch::smp::system_power(false)
}

/// What the kernel knows of the board: no device tree on Malta, so the
/// PIIX4's first serial port as the PC has it (ISA 0x3f8, IRQ 4, the
/// i8259 pair's numbering), and the command line from the boot code's
/// argument table (argv[1], the word before `environment`).
fn malta(environment: u64) -> Machine<'static> {
    let mut machine = Machine::default();
    machine.serial = Some(Serial { registers: Range { start: UART, size: 8 }, clock_hz: Some(1_843_200), chosen: true, interrupt: Some((4, true)), ns16550: true });
    machine.cpu_count = 1;
    if let Some(line) = command_line(environment) {
        machine.command_line = CommandLine::new(line);
    }
    machine
}

/// argv[1], if the table has it where QEMU's Malta puts it: a 32-bit
/// ckseg0 pointer just before envp, to a string of at most
/// `abi::COMMAND_LINE_MAX` bytes ending in a NUL.
fn command_line(environment: u64) -> Option<&'static str> {
    let table = boot_pointer(environment as u32)?;
    // SAFETY: a word of the argument table in ckseg0's low memory, which
    // mm::init kept (below the image).
    let word = unsafe { ((table - 4) as *const u32).read_volatile() };
    let start = boot_pointer(word)?;
    // SAFETY: the string the table points to, in ckseg0's low memory;
    // read up to its NUL or the limit, no further.
    let bytes = unsafe { core::slice::from_raw_parts(start as *const u8, abi::COMMAND_LINE_MAX) };
    let length = bytes.iter().position(|&b| b == 0)?;
    core::str::from_utf8(&bytes[..length]).ok()
}
