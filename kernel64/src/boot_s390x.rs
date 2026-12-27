//! The kernel's start on s390x (K172): `kernel_main`, called by
//! arch/s390x/entry.rs with where the image was loaded.
//!
//! The same steps as LoongArch's (boot_loongarch64.rs), as far as this
//! port goes: the console, interruptions, memory, the self-tests, the
//! timer, threads, the first programs, the channel subsystem's devices
//! (k172-3: a virtio disk driven by blk over virtio-ccw). Then the
//! machine is switched off. There is no device tree: the SCLP says how
//! much memory there is and how many CPUs.

use kernel64::bootinfo::{MemoryRegion, MEMORY_USABLE};
use kernel64::s390x::{KERNEL_WINDOW, LOWCORE_SIZE, TEXT_OFFSET};

use crate::{arch, interrupts, logtap, mm, selftest, threads};

/// virtio's number for a block device (a virtio-ccw control unit's
/// model says the kind).
const VIRTIO_BLOCK: u32 = 2;

#[no_mangle]
extern "C" fn kernel_main(loaded_at: u64) -> ! {
    arch::mmu::set_load_address(loaded_at);
    let console = arch::init_early_console();

    kprintln!();
    kprintln!("Hello from TheTaaJ!");
    kprintln!("64-bit kernel on s390x, kernel_main at {:p}", kernel_main as *const ());
    if !console {
        // Nothing reads this: the SCLP did not take the console. Said
        // for a debugger's eyes, in the log buffer.
        kprintln!("[sclp] the VT220 console was refused");
    }

    arch::init_cpu();
    kprintln!("[cpu] new PSWs loaded: every interruption to the kernel, through its home space");
    arch::breakpoint();
    kprintln!("[cpu] resumed after an operation exception - interruptions round-trip");

    let report = arch::report();
    kprintln!(
        "[cpu] CPU id {:#018x}; 1 MiB pages (EDAT-1) {}, execute protection {}, vectors {}",
        report.id,
        if report.edat { "yes" } else { "no" },
        if report.execute_protection { "yes" } else { "no" },
        if report.vector { "yes, v0-v31 on and kept at every switch" } else { "no" }
    );
    if report.vector {
        // Always or at a first use (k172-6): what each costs a switch.
        const ROUNDS: u32 = 2000;
        let ns = |units: u64| units * 1000 / (arch::clock_hz() / 1_000_000) / u64::from(ROUNDS);
        let [fp, vector, control] = arch::context::measure(ROUNDS);
        kprintln!(
            "[cpu] a switch's save and load: f0-f15 {} ns, v0-v31 {} ns; control register 0 loaded twice (a first-use scheme's) {} ns",
            ns(fp),
            ns(vector),
            ns(control)
        );
    }
    kprintln!("[cpu] translation on, loaded at {loaded_at:#x} and running at {:#x}", KERNEL_WINDOW + TEXT_OFFSET);

    kprintln!();
    let info = arch::machine_info().expect("the SCLP did not say how much memory there is");
    kprintln!("[sclp] memory {} MiB, {} CPU(s) configured", info.memory >> 20, info.cpus);

    // Memory: all of it, but below the image - the lowcore and what the
    // firmware may have left - kept out of the allocator.
    kprintln!();
    let regions = [MemoryRegion::new(0, info.memory, MEMORY_USABLE)];
    let below_image = 0..loaded_at.min(TEXT_OFFSET);
    assert!(below_image.end >= LOWCORE_SIZE, "the image overlaps the lowcore");
    mm::init(&mm::BootMemory { regions: &regions, taken: [below_image, 0..0, 0..0, 0..0], also_mapped: [0..0, 0..0] });

    logtap::start();
    selftest::run();
    arch::mmu::selftest();

    kprintln!();
    // SAFETY: once, on the only CPU running, interrupts still masked.
    let found = unsafe { arch::init_interrupts() };
    kprintln!("[irq] {}", arch::interrupt_controller().name());
    kprintln!("[timer] the TOD clock: counts at {} Hz; the clock comparator, {} ticks a second", found.timer_hz, interrupts::HZ);
    crate::report_irq();
    // The clock from the TOD clock's date, as the other CPUs' boots from
    // their real-time clocks (k172-4: never started before, so MONOTONIC
    // and REALTIME read 0 - a program timing a loop by them waited for
    // ever, clib's first). No random bytes from the firmware.
    let tod = kernel64::s390x::tod_unix_seconds(arch::clock());
    crate::start_clock(tod, "the TOD clock", &mut kernel64::bootseed::Seed::new());
    arch::enable_interrupts();
    selftest::timer();
    arch::selftest_interrupts();

    kprintln!();
    // SAFETY: once, on the boot CPU, the timer set up.
    unsafe { arch::smp::start(info.cpus) };
    arch::spec::init(None);

    kprintln!();
    threads::init();
    selftest::threads();
    arch::smp::release();
    selftest::smp();
    selftest::wakeups();
    selftest::pressure();

    // The first programs (k172-2): user mode's checks, the same as every
    // CPU's (`programs::USER_CHECK`); then IPC, files and kill, as every
    // CPU's boot runs them.
    kprintln!();
    selftest::user();
    selftest::ipc();
    selftest::files();
    selftest::kill();

    // The channel subsystem (k172-3): every subchannel with a device,
    // each handed out with a device handle - first to the disk check,
    // a driver in user mode (blk over virtio-ccw) with the device found.
    kprintln!();
    let found = arch::css::find();
    arch::css::selftest_io_on_other_cpus(&found);
    arch::sclp::selftest_service_on_other_cpus();
    let handed = arch::css::hand_out(&found);
    selftest::disk(handed.iter().find(|(info, _)| info.device == VIRTIO_BLOCK));

    // Then init, and what it starts - the serial driver on the SCLP's
    // console for a terminal, the file service, the shell - as on
    // RISC-V (k172-3). Unless the load parameter says NOINIT (QEMU's
    // `-M s390-ccw-virtio,loadparm=NOINIT`; there is no command line
    // for an ELF loaded at 1 MiB): the checks' boots end here, switching
    // the machine off, so that QEMU ends by itself.
    let noinit = info.loadparm() == b"NOINIT";
    if !noinit && start_init(handed) {
        crate::idle()
    }
    kprintln!();
    if noinit {
        kprintln!("[kernel] s390x: the checks done; no init (the load parameter says NOINIT)");
    } else {
        kprintln!("[kernel] s390x: the checks done; init could not be started");
    }
    kprintln!("[kernel] switching the machine off");
    arch::smp::system_power(false)
}

/// Starts keeper, which starts init, with init's handles as on RISC-V:
///   1  the launcher
///   2  the console's input line (the SCLP's VT220 console, k172-3)
///   3  the console's device handle, where a serial port's registers are
///      elsewhere: the serial driver reads the bytes typed through it
///      (abi::device::CONSOLE_READ) and writes through the kernel's log,
///      which is the same console
///   4  the channel of devices: each virtio device on a subchannel, as
///      `css::hand_out` describes it, with its device handle; the log,
///      the trace rings, the linker and the jit handle
///   5  the system handle
/// False, and why said, if the console takes no input.
fn start_init(devices: alloc::vec::Vec<(abi::MmioDeviceInfo, alloc::sync::Arc<crate::device::Device>)>) -> bool {
    use crate::ipc::{self, Object};
    use alloc::sync::Arc;
    use kernel64::cap::Rights;

    let Some(line) = arch::sclp::start_input() else {
        kprintln!("[kernel] the SCLP's console takes no input: no terminal, and so no init");
        return false;
    };
    let console = Arc::new(crate::device::Device::new(crate::device::Bus::Console, true));
    kprintln!("[kernel] the SCLP's VT220 console: its input handed to init, for a driver");

    let (from_kernel, to_init) = ipc::boot_channel();
    let found = devices.len();
    let mut handed = 0;
    for (info, device) in devices {
        let mut message = b"mmio".to_vec();
        message.extend_from_slice(&info.to_bytes());
        match ipc::kernel_send(&to_init, &message, alloc::vec![(Object::Device(device), Rights::ALL)]) {
            Ok(()) => handed += 1,
            Err(error) => kprintln!("[css] subchannel {:#x}: could not hand it to init: {error:?}", info.registers),
        }
    }
    kprintln!("[css] {handed} of {found} virtio devices handed to init, each with a handle to start its channel commands and ask for its line");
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
