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
        if report.vector { "yes (not used)" } else { "no" }
    );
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
    let handed = arch::css::hand_out(&found);
    selftest::disk(handed.iter().find(|(info, _)| info.device == VIRTIO_BLOCK));

    kprintln!();
    kprintln!("[kernel] s390x: the checks done");
    kprintln!("[kernel] switching the machine off");
    arch::smp::system_power(false)
}
