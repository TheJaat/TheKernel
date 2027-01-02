//! The kernel's start on LoongArch64 (K170): `kernel_main`, called by
//! arch/loongarch64/entry.rs with the UEFI system table QEMU made, the
//! CPU's id, where the image was loaded, and the command line QEMU gave
//! in a1.
//!
//! The same steps as RISC-V's (boot_riscv64.rs), as far as the port has
//! come: the tree, the console, exceptions, memory, the self-tests, the
//! timer and the devices' lines (the PCH-PIC and EIOINTC), threads, and
//! the programs' checks (user mode, IPC, files, kill). Then init, which
//! starts the serial port's driver and the shell (k170-loong-1) - or,
//! with `noinit` on the command line (`-append`, the checks' boots), the
//! machine is switched off (QEMU's GED, arch/loongarch64/smp.rs).

use kernel64::bootinfo::{MemoryRegion, MEMORY_RESERVED, MEMORY_USABLE};
use kernel64::devicetree::{CommandLine, Machine, Tree};
use kernel64::loongarch64::{KERNEL_WINDOW, TEXT_OFFSET};
use kernel64::memory::addr::PhysAddr;

use crate::{arch, interrupts, logtap, mm, selftest, threads};

#[no_mangle]
extern "C" fn kernel_main(system_table: u64, cpu: u64, loaded_at: u64, command_line: u64) -> ! {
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
    let mut machine = match &tree {
        Some(Ok(tree)) => Machine::read(tree),
        _ => Machine::default(),
    };
    assert_eq!(machine.nodes, nodes, "the device tree reads differently through the direct map");
    // QEMU's `-append` (k170-loong-1): in a1, not in the tree - QEMU
    // 10.2's `virt` writes no `bootargs`. The tree's wins if it has one
    // (a firmware that writes it).
    if machine.command_line.get().is_none() {
        match qemu_command_line(command_line, loaded_at.min(TEXT_OFFSET)) {
            Some(line) => {
                kprintln!("[boot] command line (QEMU's, from a1): {}", kernel64::netdebug::masked(line));
                machine.command_line = CommandLine::new(line);
            }
            None => kprintln!("[boot] no command line (a1 is {command_line:#x})"),
        }
    }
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
    let threads_run = match unsafe { arch::init_interrupts(&machine) } {
        Some(found) => {
            match found.device_lines {
                Some(lines) => kprintln!("[irq] {}: {lines} device lines, all masked, taken on HWI1", arch::interrupt_controller().name()),
                None => kprintln!("[irq] {}: no PCH-PIC in the tree - no device lines", arch::interrupt_controller().name()),
            }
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

            // The port contract's step 6 (k170-loong-1): programs - the
            // user checks, the same as every CPU's
            // (`programs::USER_CHECK`), with regs and ctls, the C
            // library's thread-locals; then IPC, files and kill, as
            // every CPU's boot runs them.
            kprintln!();
            selftest::user();
            selftest::ipc();
            selftest::files();
            selftest::kill();
            true
        }
        None => {
            kprintln!("[irq] the CPU gives no counter rate: no timer, no threads");
            false
        }
    };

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

    // Then init, and what it starts - the serial port's driver for a
    // terminal, the shell - as on RISC-V (k170-loong-1). No devices
    // are handed over yet: QEMU's `virt` has its disks and network
    // cards on PCI, whose lines are the next step's.
    let noinit = machine.command_line.get().is_some_and(|line| line.split_ascii_whitespace().any(|word| word == "noinit"));
    if threads_run && !noinit && crate::start_init(&machine, None, alloc::vec::Vec::new(), None) {
        crate::idle()
    }
    kprintln!();
    if noinit {
        kprintln!("[kernel] LoongArch: the checks done; no init (the command line says noinit)");
    } else {
        kprintln!("[kernel] LoongArch: the checks done; init could not be started");
    }
    kprintln!("[kernel] switching the machine off");
    arch::smp::system_power(false)
}

/// The command line QEMU gave in a1, if `physical` is below the image -
/// low memory mm::init kept out of the allocator - and holds a string
/// ending in a NUL within QEMU's `COMMAND_LINE_SIZE` (512) bytes. Empty
/// is none. A longer one is cut by `CommandLine::new`, as the tree's.
///
/// QEMU 10.2 (hw/loongarch/boot.c, `init_boot_rom`) writes its boot
/// data at physical 0: the command line first, so a1 is 0 - an address,
/// not "none" - then the system table a2 names.
fn qemu_command_line(physical: u64, below: u64) -> Option<&'static str> {
    use kernel64::memory::addr::{phys_to_virt, PhysAddr};
    if physical >= below {
        return None;
    }
    const QEMU_COMMAND_LINE_SIZE: u64 = 512;
    let length = QEMU_COMMAND_LINE_SIZE.min(below - physical) as usize;
    // SAFETY: low memory below the image, kept out of the allocator and
    // mapped by the direct map; only read, up to `below`.
    let bytes = unsafe { core::slice::from_raw_parts(phys_to_virt(PhysAddr::new(physical)).as_ptr::<u8>(), length) };
    let end = bytes.iter().position(|&b| b == 0)?;
    core::str::from_utf8(&bytes[..end]).ok().filter(|line| !line.is_empty())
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
