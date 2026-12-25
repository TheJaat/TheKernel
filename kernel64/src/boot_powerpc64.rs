//! The kernel's start on PowerPC64 (K171): `kernel_main`, called by
//! arch/powerpc64/entry.rs with the firmware's client interface (r5).
//!
//! The same steps as s390x's (boot_s390x.rs): what the firmware says,
//! asked first and once (arch/powerpc64/firmware.rs) - after which the
//! firmware is quiesced - then the console, interrupts, memory, the
//! self-tests, the timer, threads, the first programs. Then the machine
//! is switched off (RTAS): no devices yet.

use kernel64::bootinfo::{MemoryRegion, MEMORY_USABLE};
use kernel64::ppc64::{KERNEL_BASE, LOAD_ADDRESS};

use crate::{arch, interrupts, logtap, mm, selftest, threads};

/// What below the image is kept out of the allocator: the real-mode
/// vectors (0-4 KiB) and the relocated ones (16-20 KiB), and the rest of
/// the first 64 KiB, which the architecture gives to the interrupt
/// machinery.
const LOW_KEPT: u64 = 0x1_0000;

#[no_mangle]
extern "C" fn kernel_main(client_interface: u64) -> ! {
    // SAFETY: first thing, on the only CPU running, translation off, the
    // client interface SLOF gave.
    let said = unsafe { arch::firmware::gather(client_interface) };
    arch::mmu::set_load_address(LOAD_ADDRESS);
    arch::init_early_console(said.terminal);

    kprintln!();
    kprintln!("Hello from TheTaaJ!");
    kprintln!("64-bit kernel on PowerPC64 (little-endian), kernel_main at {:p}", kernel_main as *const ());
    kprintln!(
        "[firmware] the client interface at {client_interface:#x}: console vty {:#x}, client architecture {} (radix, XICS), RTAS {}",
        said.terminal,
        if said.cas == 0 { "agreed" } else { "refused" },
        if said.rtas_entry != 0 { "instantiated" } else { "missing" }
    );
    kprintln!("[firmware] quiesced: not called again");

    arch::init_cpu();
    let (little, relocated, table) = arch::init_results();
    kprintln!("[cpu] vectors at 0x0 and {:#x}; little-endian interrupts {little}, AIL 3 {relocated}, process table {table} (0: done)", kernel64::ppc64::RELOCATED_VECTORS);
    arch::breakpoint();
    kprintln!("[cpu] resumed after a trap - interrupts round-trip");

    let report = arch::report();
    kprintln!("[cpu] CPU {}, {} (PVR {:#010x}), supervisor state under the hypervisor", arch::cpu(), report.name(), report.pvr);
    kprintln!("[cpu] the image at {:#x}, physical {LOAD_ADDRESS:#x}: in the direct map", KERNEL_BASE + LOAD_ADDRESS);

    kprintln!();
    let total: u64 = said.memory[..said.memory_count].iter().map(|&(_, size)| size).sum();
    kprintln!("[firmware] memory {} MiB in {} range(s), {} CPU(s), timebase {} Hz", total >> 20, said.memory_count, said.cpus, said.timebase_hz);
    if let Some(line) = said.command_line() {
        kprintln!("[firmware] command line: {line}");
    }
    assert!(said.memory_count > 0, "the firmware said of no memory");

    // Memory: all the firmware gave, but the vectors' first 64 KiB and
    // the image (mm.rs keeps the image itself out).
    kprintln!();
    let mut regions = [MemoryRegion::new(0, 0, MEMORY_USABLE); arch::firmware::MEMORY_RANGES];
    for (region, &(base, size)) in regions.iter_mut().zip(&said.memory[..said.memory_count]) {
        *region = MemoryRegion::new(base, size, MEMORY_USABLE);
    }
    mm::init(&mm::BootMemory { regions: &regions[..said.memory_count], taken: [0..LOW_KEPT, 0..0, 0..0, 0..0], also_mapped: [0..0, 0..0] });

    logtap::start();
    selftest::run();
    arch::mmu::selftest();

    kprintln!();
    // SAFETY: once, on the only CPU running, interrupts still masked.
    let Some(found) = (unsafe { arch::init_interrupts(said.timebase_hz) }) else {
        kprintln!("[irq] the firmware gave no timebase rate: no timer, no threads");
        kprintln!("[kernel] switching the machine off");
        arch::smp::system_power(false)
    };
    kprintln!("[irq] {}", arch::interrupt_controller().name());
    kprintln!("[timer] the timebase: counts at {} Hz; the decrementer, {} ticks a second", found.timer_hz, interrupts::HZ);
    crate::report_irq();
    arch::enable_interrupts();
    selftest::timer();
    arch::selftest_interrupts();

    kprintln!();
    // SAFETY: once, on the boot CPU, the timer set up.
    unsafe { arch::smp::start(said.cpus) };
    arch::spec::init(None);

    kprintln!();
    threads::init();
    selftest::threads();
    arch::smp::release();
    selftest::wakeups();
    selftest::pressure();

    // The first programs: user mode's checks, the same as every CPU's
    // (`programs::USER_CHECK`); then IPC, files and kill, as every CPU's
    // boot runs them.
    kprintln!();
    selftest::user();
    selftest::ipc();
    selftest::files();
    selftest::kill();
    kprintln!(
        "[cpu] programs' FP, VMX and VSX registers: made theirs on first use {} times, kept across switches from then on",
        arch::context::first_uses()
    );

    kprintln!();
    kprintln!("[kernel] PowerPC64: the checks done; no devices on this machine yet");
    kprintln!("[kernel] switching the machine off");
    arch::smp::system_power(false)
}
