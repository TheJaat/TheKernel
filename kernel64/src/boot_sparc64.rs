//! The kernel's start on SPARC64 (K173): `kernel_main`, called by
//! arch/sparc64/entry.rs with OpenBIOS's client interface.
//!
//! First what only the firmware can say, while its trap table is still
//! the CPU's: the memory (`/memory`'s `available`), %tick's rate (the
//! CPU's `clock-frequency`), the command line (`/chosen`'s `bootargs`,
//! QEMU's `-append`). Then the same steps as MIPS's (boot_mips64.rs), as
//! far as the port has come: the kernel's trap table, memory, the
//! self-tests, the timer, threads, and since k173-5 programs - the user
//! checks, IPC, files and kill. Then the machine is switched off,
//! through OpenBIOS.

use kernel64::bootinfo::{MemoryRegion, MEMORY_USABLE};
use kernel64::devicetree::{CommandLine, Machine, Range, Serial};
use kernel64::memory::addr::PAGE_SIZE;
use kernel64::sparc64::{available_ranges, ver, KERNEL_WINDOW, LOAD_ADDRESS, UART};

use crate::{arch, interrupts, logtap, mm, selftest, threads};

/// The most memory ranges kept from the firmware.
const MOST_RANGES: usize = 8;

/// The command line, copied out of the firmware's answer.
static mut COMMAND_LINE: [u8; abi::COMMAND_LINE_MAX] = [0; abi::COMMAND_LINE_MAX];

#[no_mangle]
extern "C" fn kernel_main(cif: u64) -> ! {
    arch::firmware_set(cif);
    arch::init_early_console(None);

    kprintln!();
    kprintln!("Hello from TheTaaJ!");
    kprintln!("64-bit kernel on SPARC64, kernel_main at {:p}", kernel_main as *const ());

    // What only the firmware says, while it still can.
    let mut cells = [0u64; 2 * MOST_RANGES];
    let memory_node = arch::find_device("/memory").expect("OpenBIOS has no /memory");
    let length = {
        // SAFETY: u64s are 8 bytes each, any bit pattern is one.
        let bytes = unsafe { core::slice::from_raw_parts_mut(cells.as_mut_ptr() as *mut u8, cells.len() * 8) };
        arch::property(memory_node, "available", bytes).expect("/memory has no available")
    };
    let cells = &cells[..(length / 8).min(cells.len())];
    let tick_hz = arch::cpu_node().and_then(|node| arch::property_u32(node, "clock-frequency")).map_or(0, u64::from);
    arch::set_tick_hz(tick_hz);
    let command_line = command_line();

    arch::init_cpu();
    kprintln!("[cpu] the kernel's trap table at {:#x}, OpenBIOS's TTEs forgotten", arch::trap_table_address());
    arch::breakpoint();
    kprintln!("[cpu] resumed after `ta 1` - traps round-trip");
    let report = arch::report();
    let (locked_data, locked_instruction) = arch::mmu::locked_entries();
    kprintln!(
        "[cpu] CPU {}, privileged, OpenBIOS's client interface at {cif:#x}; VER {:#x}: maker {:#x}, part {:#x}, {} register windows, {} trap levels",
        arch::cpu(),
        report.ver,
        ver::manufacturer(report.ver),
        ver::implementation(report.ver),
        ver::windows(report.ver),
        ver::max_trap_level(report.ver)
    );
    kprintln!(
        "[cpu] the image at {:#x}, physical {LOAD_ADDRESS:#x}: {} locked 4 MiB TTEs of its own ({locked_data} data and {locked_instruction} instruction TTEs locked in all, OpenBIOS's too)",
        KERNEL_WINDOW + LOAD_ADDRESS,
        arch::locked_ttes()
    );

    // Memory: OpenBIOS's available ranges.
    kprintln!();
    let mut regions = [MemoryRegion::new(0, 0, MEMORY_USABLE); MOST_RANGES];
    let mut count = 0;
    for range in available_ranges(cells, PAGE_SIZE).take(MOST_RANGES) {
        kprintln!("[sun4u] memory {:#x}-{:#x} ({} MiB), OpenBIOS says", range.start, range.end, (range.end - range.start) >> 20);
        regions[count] = MemoryRegion::new(range.start, range.end - range.start, MEMORY_USABLE);
        count += 1;
    }
    // SAFETY: nothing else uses the low half before the kernel's tables.
    unsafe { arch::mmu::low_window_on() };
    mm::init(&mm::BootMemory { regions: &regions[..count], taken: [0..0, 0..0, 0..0, 0..0], also_mapped: [0..0, 0..0] });

    logtap::start();
    selftest::run();
    arch::mmu::selftest();

    kprintln!();
    let mut machine: Machine<'static> = Machine::default();
    machine.cpu_count = 1;
    // The 16550 on the EBus (OpenBIOS's console too), on the bridge's
    // line 0x2B (k173-5): for init's serial driver.
    machine.serial = Some(Serial {
        registers: Range { start: UART, size: 8 },
        clock_hz: Some(1_843_200),
        chosen: true,
        interrupt: Some((kernel64::sparc64::sabre::SERIAL, false)),
        ns16550: true,
    });
    if let Some(line) = command_line {
        machine.command_line = CommandLine::new(line);
        kprintln!("[sun4u] command line: {line}");
    }
    // SAFETY: once, on the only CPU running, interrupts still masked.
    let threads_run = match unsafe { arch::init_interrupts(&machine) } {
        Some(found) => {
            kprintln!("[irq] {}: every line off until its driver waits", arch::interrupt_controller().name());
            kprintln!("[timer] %tick, the CPU's clock-frequency: {} Hz, {} ticks a second", found.timer_hz, interrupts::HZ);
            crate::report_irq();
            arch::enable_interrupts();
            selftest::timer();
            arch::selftest_interrupts();
            // The clock (k173-7): from the EBus's M48T59. Without it
            // CLOCK_MONOTONIC and CLOCK_REALTIME read 0 for ever, which no
            // kernel check sees (they count ticks) but clib's waits did,
            // as on s390x.
            crate::start_clock(arch::rtc_seconds(), "the M48T59", &mut kernel64::bootseed::Seed::new());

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
            // every CPU's (`programs::USER_CHECK`), then IPC, files and
            // kill.
            kprintln!();
            selftest::user();
            selftest::ipc();
            selftest::files();
            selftest::kill();
            true
        }
        None => {
            kprintln!("[irq] the CPU's clock-frequency is not known: no timer, no threads");
            false
        }
    };

    // The cards on the bridge's bus B (k173-6): handed to init as a PC's
    // functions are - a virtio disk among them, on its slot's line. The
    // description is only for start_init, which offers the bus's
    // functions when there is one.
    kprintln!();
    if threads_run && arch::pci::init() {
        machine.pci = Some(kernel64::devicetree::PciHost { ecam: Range { start: kernel64::sparc64::sabre::CONFIG, size: 0x100_0000 }, coherent: true, ..Default::default() });
    }

    // Then init, and what it starts - the serial port's driver for a
    // terminal, the file service on the disk if there is one (else from
    // memory), the shell - as on MIPS64 (k173-5). With `noinit` on the
    // command line, the machine off.
    let noinit = machine.command_line.get().is_some_and(|line| line.split_ascii_whitespace().any(|word| word == "noinit"));
    if threads_run && !noinit && crate::start_init(&machine, None, alloc::vec::Vec::new(), None) {
        crate::idle()
    }
    kprintln!();
    if noinit {
        kprintln!("[kernel] SPARC64: the checks done; no init (the command line says noinit)");
    } else {
        kprintln!("[kernel] SPARC64: no programs can run on this machine");
    }
    kprintln!("[kernel] switching the machine off");
    arch::smp::system_power(false)
}

/// `/chosen`'s `bootargs`, if OpenBIOS has one that is not empty.
fn command_line() -> Option<&'static str> {
    let chosen = arch::find_device("/chosen")?;
    // SAFETY: written once, here, before anything reads it.
    let buffer = unsafe { &mut *(&raw mut COMMAND_LINE) };
    let length = arch::property(chosen, "bootargs", &mut buffer[..abi::COMMAND_LINE_MAX - 1])?;
    let text = &buffer[..length.min(abi::COMMAND_LINE_MAX - 1)];
    let text = &text[..text.iter().position(|&b| b == 0).unwrap_or(text.len())];
    core::str::from_utf8(text).ok().filter(|line| !line.is_empty())
}
