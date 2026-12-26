//! The kernel's start on PowerPC64 (K171): `kernel_main`, called by
//! arch/powerpc64/entry.rs with the firmware's client interface (r5).
//!
//! The same steps as s390x's (boot_s390x.rs): what the firmware says,
//! asked first and once (arch/powerpc64/firmware.rs) - after which the
//! firmware is quiesced - then the console, interrupts, memory, the
//! self-tests, the timer, threads, the first programs. Then (k171-2)
//! the PCI host bridge's devices and init with the shell on the vty -
//! or, with `noinit` on the command line, the machine is switched off
//! (RTAS).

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
    // The clock from RTAS's date (k171-2: before, never started, so the
    // monotonic clock and the time of day read 0 - a program timing a
    // loop by them waits for ever, as s390x's did).
    crate::start_clock(arch::rtas::unix_seconds(), "RTAS's get-time-of-day", &mut kernel64::bootseed::Seed::new());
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
    selftest::smp();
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

    // The PCI host bridge (k171-2): its windows, its configuration
    // space through RTAS, its TCE table emptied - every DMA of its
    // devices goes through it.
    kprintln!();
    match arch::pci::init() {
        Some(found) => {
            let bridge = found.bridge;
            kprintln!("[pci] host bridge BUID {:#x}, buses {}-{}: configuration through RTAS", bridge.buid, bridge.buses.0, bridge.buses.1);
            for range in bridge.ranges.iter().flatten() {
                kprintln!("[pci] window {:?}{}: bus {:#x}, CPU {:#x}, {} MiB", range.space, if range.prefetchable { " prefetchable" } else { "" }, range.pci, range.cpu, range.size >> 20);
            }
            match (bridge.dma, found.tce_cleared) {
                (Some(window), Ok(entries)) => {
                    kprintln!("[tce] DMA window: LIOBN {:#x}, {:#x}+{:#x}: {entries} entries emptied - a device reaches nothing until given memory", window.liobn, window.base, window.size);
                    arch::pci::selftest_tce();
                }
                (Some(window), Err(result)) => kprintln!("[tce] DMA window LIOBN {:#x}: H_STUFF_TCE answered {result} - devices get no DMA", window.liobn),
                (None, _) => kprintln!("[tce] the host bridge names no DMA window - devices get no DMA"),
            }
        }
        None => kprintln!("[pci] no PCI host bridge (or RTAS has no configuration calls)"),
    }

    // Then init, and what it starts - the serial driver on the vty's
    // input for a terminal, the file service, the shell - as on s390x
    // (k171-2). Unless the command line says `noinit`: the checks' boots
    // end here, switching the machine off, so that QEMU ends by itself.
    let noinit = said.command_line().is_some_and(|line| line.split_ascii_whitespace().any(|word| word == "noinit"));
    if !noinit && start_init(said.command_line()) {
        crate::idle()
    }
    kprintln!();
    if noinit {
        kprintln!("[kernel] PowerPC64: the checks done; no init (the command line says noinit)");
    } else {
        kprintln!("[kernel] PowerPC64: the checks done; init could not be started");
    }
    kprintln!("[kernel] switching the machine off");
    arch::smp::system_power(false)
}

/// Starts keeper, which starts init, with init's handles as on s390x:
///   1  the launcher
///   2  the console's input line (the vty's, arch/powerpc64/vty.rs)
///   3  the console's device handle, where a serial port's registers are
///      elsewhere: the serial driver reads the bytes typed through it
///      (abi::device::CONSOLE_READ) and writes through the kernel's log,
///      which is the same vty
///   4  the channel of devices: the PCI functions behind the host
///      bridge, each with its device handle; the command line, the log,
///      the trace rings, the linker and the jit handle
///   5  the system handle
/// False, and why said, if there is no line for the console.
fn start_init(command_line: Option<&str>) -> bool {
    use crate::ipc::{self, Object};
    use alloc::sync::Arc;
    use kernel64::cap::Rights;

    let Some((line, how)) = arch::vty::start_input() else {
        kprintln!("[kernel] no device line left for the vty's input: no terminal, and so no init");
        return false;
    };
    match how {
        arch::vty::How::Interrupt(source) => {
            kprintln!("[kernel] the hypervisor's vty: its input on XICS source {source:#x}, handed to init, for a driver")
        }
        arch::vty::How::Polled(why) => kprintln!("[kernel] the hypervisor's vty: its input polled from the tick ({why}), handed to init, for a driver"),
    }
    let console = Arc::new(crate::device::Device::new(crate::device::Bus::Console, true));

    let (from_kernel, to_init) = ipc::boot_channel();
    // The command line, as the PC's kernel gives it: init reads
    // "recovery" from it.
    if let Some(line) = command_line {
        let mut message = b"cmdline".to_vec();
        message.extend_from_slice(&line.as_bytes()[..line.len().min(abi::COMMAND_LINE_MAX)]);
        if let Err(error) = ipc::kernel_send(&to_init, &message, alloc::vec![]) {
            kprintln!("[kernel] the command line could not be handed to init: {error:?}");
        }
    }
    if arch::pci::present() {
        crate::devices::offer(&to_init);
        if crate::iommu::enable() {
            kprintln!("[iommu] translation on: each device reaches only the memory given to it");
        }
    }
    crate::logtap::offer(&to_init);
    crate::tracing::offer(&to_init);
    ipc::offer_linker(&to_init);
    // The jit handle (jit-1), as on every other machine
    // (ports-64-jit-1): init serves it to the programs whose manifest
    // says `uses jit`.
    ipc::offer_jit(&to_init);
    // The clean-pages handle (clean-pager-1): the file services' alone.
    ipc::offer_clean_pages(&to_init);
    drop(to_init); // what was sent stays readable; the kernel keeps nothing

    let handles = alloc::vec![
        (Object::Launcher, Rights(abi::rights::DUPLICATE | abi::rights::TRANSFER)),
        (Object::Interrupt(line.hold().expect("a new line has room for a holder")), Rights::ALL),
        (Object::Device(console), Rights::ALL),
        (from_kernel, Rights(abi::rights::RECEIVE)),
        (Object::System, Rights(abi::rights::ALL | abi::rights::POWER)),
    ];
    crate::alarms::start();
    crate::watchdog::start();
    let (keeper, _) = crate::process::spawn_system("keeper", crate::programs::KEEPER, handles).expect("starting keeper");
    crate::process::set_essential(&keeper);
    true
}
