//! The kernel's start on LoongArch64 (K170): `kernel_main`, called by
//! arch/loongarch64/entry.rs with the UEFI system table QEMU made, the
//! CPU's id, and where the image was loaded.
//!
//! The same steps as RISC-V's (boot_riscv64.rs), as far as this first
//! step goes: the tree, the console, exceptions, memory, the
//! self-tests, the timer, threads. Then the machine is switched off (QEMU's
//! GED, arch/loongarch64/smp.rs): no programs or device interrupts yet.

use kernel64::bootinfo::{MemoryRegion, MEMORY_RESERVED, MEMORY_USABLE};
use kernel64::devicetree::{Machine, Tree};
use kernel64::loongarch64::{KERNEL_WINDOW, TEXT_OFFSET};
use kernel64::memory::addr::PhysAddr;

use crate::{arch, interrupts, logtap, mm, selftest, threads};

#[no_mangle]
extern "C" fn kernel_main(system_table: u64, cpu: u64, loaded_at: u64) -> ! {
    arch::mmu::set_load_address(loaded_at);
    arch::smp::set_boot_hart(cpu);

    // The tree first, and silently: it says where the console is.
    // Where the system table says - or, if it names none, where QEMU
    // puts the tree, if a tree is there.
    let found = arch::device_tree_address(system_table);
    let device_tree = match found {
        Ok(address) => address,
        Err(_) if arch::device_tree(arch::QEMU_DEVICE_TREE).is_some() => arch::QEMU_DEVICE_TREE,
        Err(_) => 0,
    };
    let tree = arch::device_tree(device_tree).map(Tree::new);
    let machine = match &tree {
        Some(Ok(tree)) => Machine::read(tree),
        _ => Machine::default(),
    };
    let console_from_tree = arch::init_early_console(machine.serial);

    kprintln!();
    kprintln!("Hello from TheTaaJ!");
    kprintln!("64-bit kernel on LoongArch, kernel_main at {:p}", kernel_main as *const ());

    arch::init_cpu();
    kprintln!("[cpu] exception entry loaded");
    arch::breakpoint();
    kprintln!("[cpu] resumed after the breakpoint - exceptions round-trip");

    let report = arch::report();
    kprintln!(
        "[cpu] CPU {cpu}, privilege 0, no firmware; id {:#x}, {} physical and {} virtual address bits, counter at {} Hz",
        report.id,
        report.physical_bits(),
        report.virtual_bits(),
        report.counter_hz
    );
    kprintln!(
        "[cpu] paging on, the TLB filled by the kernel's refill; loaded at {loaded_at:#x} and running at {:#x}",
        KERNEL_WINDOW + TEXT_OFFSET
    );

    kprintln!();
    match (&found, &tree) {
        (Err(error), _) if device_tree == 0 => kprintln!("[tree] the system table at {system_table:#x}: {error}"),
        (_, Some(Ok(tree))) => {
            if let Err(error) = &found {
                kprintln!("[tree] the system table at {system_table:#x}: {error} - the tree found at QEMU's address instead");
            }
            report_machine(device_tree, tree, &machine)
        }
        (_, Some(Err(error))) => kprintln!("[tree] at {device_tree:#x} QEMU left {error}"),
        (_, None) => kprintln!("[tree] no device tree at {device_tree:#x}"),
    }
    if !console_from_tree {
        kprintln!("[tree] no 16550 described: the console is QEMU's own address");
    }

    // Memory, as on RISC-V: the tree's ranges, reserved ones after.
    kprintln!();
    let mut regions = [MemoryRegion::new(0, 0, MEMORY_RESERVED); Machine::MEMORY_MAX + Machine::RESERVED_MAX];
    let mut count = 0;
    let usable = machine.memory().iter().map(|range| MemoryRegion::new(range.start, range.size, MEMORY_USABLE));
    let reserved = machine.reserved().iter().map(|range| MemoryRegion::new(range.start, range.size, MEMORY_RESERVED));
    for region in usable.chain(reserved) {
        regions[count] = region;
        count += 1;
    }
    let tree_range = match &tree {
        Some(Ok(tree)) => device_tree..device_tree + u64::from(tree.header.total_size),
        _ => 0..0,
    };
    // QEMU's boot data is below the image: the command line and the
    // system table in the first MiB (hw/loongarch/boot.c, the
    // "boot_info" blob at 0), the tree in the second (FDT_BASE, 1 MiB,
    // include/hw/loongarch/virt.h). All of it kept out of the
    // allocator, as one range - the tree's own only where it lies
    // elsewhere (a range listed twice would be mapped twice).
    let below_image = 0..loaded_at.min(TEXT_OFFSET);
    let tree_range = if below_image.start <= tree_range.start && tree_range.end <= below_image.end { 0..0 } else { tree_range };
    let nodes = machine.nodes;
    // The firmware's random bytes in /chosen (K25, K135: as boot-rng-1
    // takes them on AArch64 and RISC-V): taken, and zeroed in the tree,
    // now - `tree` and `machine` are read no more. Written through DMW0,
    // the low window, which is cached memory and writable.
    let mut seed = crate::take_tree_seed(device_tree);
    mm::init(&mm::BootMemory { regions: &regions[..count], taken: [below_image, tree_range, 0..0, 0..0], also_mapped: [0..0, 0..0] });

    // The low window is gone: read the tree again, through the direct map.
    let tree = arch::device_tree(device_tree).map(Tree::new);
    let machine = match &tree {
        Some(Ok(tree)) => Machine::read(tree),
        _ => Machine::default(),
    };
    assert_eq!(machine.nodes, nodes, "the device tree reads differently through the direct map");
    if let Some(Ok(tree)) = &tree {
        let last = device_tree + u64::from(tree.header.total_size) - 1;
        let kept = mm::with_frames(|frames| ![device_tree, last].iter().any(|&byte| frames.is_free(PhysAddr::new(byte))));
        assert!(kept, "the device tree is in memory the frame allocator will hand out");
    }
    kprintln!("[tree] read again through the direct map: the same {} nodes, in memory kept out of the allocator", machine.nodes);

    logtap::start();
    selftest::run();
    arch::mmu::selftest();

    kprintln!();
    // SAFETY: once, on the only CPU running, interrupts still masked.
    match unsafe { arch::init_interrupts(&machine) } {
        Some(found) => {
            kprintln!("[irq] {}: no device lines yet", arch::interrupt_controller().name());
            kprintln!("[timer] the constant timer: counts at {} Hz, {} ticks a second", found.timer_hz, interrupts::HZ);
            crate::report_irq();
            // The clock from the counter, and the generator seeded (K25):
            // no real-time clock is read on LoongArch yet.
            crate::start_clock(None, "a real-time clock (none read on LoongArch yet)", &mut seed);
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
        None => kprintln!("[irq] the CPU gives no counter rate: no timer, no threads"),
    }

    #[cfg(feature = "fault-page")]
    {
        kprintln!();
        kprintln!("[test] forcing a page fault...");
        let value = arch::fault_tests::page_fault();
        kprintln!("[test] FAILED: read {value:#x} from unmapped memory");
    }
    #[cfg(feature = "fault-null")]
    {
        kprintln!();
        kprintln!("[test] reading through a null pointer...");
        let value = arch::fault_tests::null_read();
        kprintln!("[test] FAILED: read {value:#x} from address 0");
    }
    #[cfg(feature = "fault-stack")]
    {
        kprintln!();
        kprintln!("[test] overflowing the boot stack...");
        let depth = arch::fault_tests::overflow_stack(0);
        kprintln!("[test] FAILED: recursion returned {depth}");
    }
    #[cfg(feature = "fault-rodata")]
    {
        kprintln!();
        kprintln!("[test] writing to read-only data...");
        arch::fault_tests::write_rodata();
        kprintln!("[test] FAILED: the fault did not happen");
    }
    #[cfg(feature = "fault-nx")]
    {
        kprintln!();
        kprintln!("[test] executing data...");
        arch::fault_tests::execute_data();
        kprintln!("[test] FAILED: the fault did not happen");
    }

    kprintln!();
    kprintln!("[kernel] LoongArch: the first step's checks done; no programs can run on this machine yet");
    kprintln!("[kernel] switching the machine off");
    arch::smp::system_power(false)
}

fn report_machine(address: u64, tree: &Tree, machine: &Machine) {
    kprintln!(
        "[tree] device tree at {address:#x}: {} bytes, version {}, {} nodes, the deepest {} down",
        tree.header.total_size,
        tree.header.version,
        machine.nodes,
        machine.deepest
    );
    if let Some(model) = machine.model {
        kprintln!("[tree] machine     {model:?}");
    }
    if let Some(line) = machine.command_line.get() {
        kprintln!("  command line   {}", kernel64::netdebug::masked(line));
    }
    for range in machine.memory() {
        kprintln!("[tree] memory      {:#x} - {:#x} ({} MiB)", range.start, range.start + range.size, range.size / (1024 * 1024));
    }
    for range in tree.reserved() {
        kprintln!("[tree] reserved    {:#x} - {:#x}", range.start, range.start + range.size);
    }
    kprintln!("[tree] CPUs        {}, with ids {:x?}", machine.cpu_count, machine.cpus());
    match machine.serial {
        Some(serial) => kprintln!(
            "[tree] serial      {} at {:#x}, {}",
            if serial.ns16550 { "16550" } else { "PL011 (not driven here)" },
            serial.registers.start,
            if serial.chosen { "named as the console" } else { "the first one found" }
        ),
        None => kprintln!("[tree] serial      none that this kernel knows"),
    }
}
