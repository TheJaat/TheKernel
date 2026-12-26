//! The kernel's start on SPARC64 (K173): `kernel_main`, called by
//! arch/sparc64/entry.rs with OpenBIOS's client interface.
//!
//! First what only the firmware can say, while its trap table is still
//! the CPU's: the memory (`/memory`'s `available`), %tick's rate (the
//! CPU's `clock-frequency`), the command line (`/chosen`'s `bootargs`,
//! QEMU's `-append`). Then the same steps as MIPS's (boot_mips64.rs), as
//! far as the port has come: the kernel's trap table, memory, the
//! self-tests, the timer, threads. Programs are k173-5's; so the machine
//! is then switched off, through OpenBIOS.

use kernel64::bootinfo::{MemoryRegion, MEMORY_USABLE};
use kernel64::devicetree::{CommandLine, Machine};
use kernel64::memory::addr::PAGE_SIZE;
use kernel64::sparc64::{available_ranges, ver, KERNEL_WINDOW, LOAD_ADDRESS};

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
    let mut machine = Machine::default();
    machine.cpu_count = 1;
    if let Some(line) = command_line {
        machine.command_line = CommandLine::new(line);
        kprintln!("[sun4u] command line: {line}");
    }
    // SAFETY: once, on the only CPU running, interrupts still masked.
    match unsafe { arch::init_interrupts(&machine) } {
        Some(found) => {
            kprintln!("[irq] {}: no device lines yet", arch::interrupt_controller().name());
            kprintln!("[timer] %tick, the CPU's clock-frequency: {} Hz, {} ticks a second", found.timer_hz, interrupts::HZ);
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
        }
        None => kprintln!("[irq] the CPU's clock-frequency is not known: no timer, no threads"),
    }

    kprintln!();
    kprintln!("[kernel] SPARC64: no programs yet (k173-5)");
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
