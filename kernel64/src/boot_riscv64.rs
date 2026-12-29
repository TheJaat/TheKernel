//! The kernel's start on RISC-V 64 (K169): `kernel_main`, called by
//! arch/riscv64/entry.rs with the device tree's physical address, the
//! hart's number, and where the image was loaded.
//!
//! The same steps as AArch64's (main.rs), as far as the port has come:
//! the tree, the console, traps, memory, the self-tests, interrupts and
//! the timer, threads, the virtio devices, the programs' checks (user
//! mode, IPC, files, kill, a disk driver). Then init, which starts the
//! serial port's driver and the shell - or, with `noinit` on the command
//! line (the checks' boots), the machine is switched off.
//!
//! RV32 (K175, k175-rv32-1) starts here too, from entry32.rs (the three
//! u64s in a0:a1, a2:a3 and a4:a5): only what it says of itself differs.

use kernel64::bootinfo::{MemoryRegion, MEMORY_RESERVED, MEMORY_USABLE};
use kernel64::devicetree::{Machine, Tree};
use kernel64::memory::addr::{phys_to_virt, PhysAddr};
#[cfg(target_arch = "riscv64")]
use kernel64::riscv64::{KERNEL_WINDOW, TEXT_OFFSET};

use crate::{arch, interrupts, logtap, mm, selftest, threads};

#[no_mangle]
extern "C" fn kernel_main(device_tree: u64, hart: u64, loaded_at: u64) -> ! {
    arch::mmu::set_load_address(loaded_at);
    arch::smp::set_boot_hart(hart);
    // The mode entry.rs's probe chose (k169-sv39-1), before any tree is
    // made: every satp and every new tree from here on in it.
    #[cfg(target_arch = "riscv64")]
    let mode = arch::mmu::take_boot_mode();

    // The tree first, and silently: it says where the console is.
    let tree = arch::device_tree(device_tree).map(Tree::new);
    let machine = match &tree {
        Some(Ok(tree)) => Machine::read(tree),
        _ => Machine::default(),
    };
    let console_from_tree = arch::init_early_console(machine.serial);

    kprintln!();
    kprintln!("Hello from TheTaaJ!");
    #[cfg(target_arch = "riscv64")]
    kprintln!("64-bit kernel on RISC-V, kernel_main at {:p}", kernel_main as *const ());
    #[cfg(target_arch = "riscv32")]
    kprintln!("32-bit kernel on RISC-V, kernel_main at {:p}", kernel_main as *const ());

    arch::init_cpu();
    kprintln!("[cpu] trap entry loaded");
    arch::breakpoint();
    kprintln!("[cpu] resumed after the breakpoint - traps round-trip");

    let cpu = arch::report();
    kprintln!(
        "[cpu] hart {hart}, in supervisor mode under {} (SBI {}.{}); vendor {:#x}, architecture {:#x}, implementation {:#x}",
        cpu.firmware,
        cpu.sbi_version.0,
        cpu.sbi_version.1,
        cpu.vendor,
        cpu.architecture,
        cpu.implementation
    );
    // RV64's mode, from the probe (k169-sv39-1); RV32 is always Sv32.
    #[cfg(target_arch = "riscv64")]
    {
        // The tree's mmu-type beside what the probe found: said, not obeyed
        // (the probe is what the hart does; a tree can be wrong).
        // (No heap yet: no format!, a word chosen from three.)
        let (tree_says, said) = match machine.riscv.mmu {
            Some(said) if said == mode => ("the tree agrees", None),
            Some(said) => ("the probe decides; the tree says", Some(said)),
            None => ("the tree names no mmu-type", None),
        };
        kprintln!(
            "[cpu] {mode:?} on ({} levels; {tree_says}{}), the kernel loaded at {loaded_at:#x} and running at {:#x}",
            mode.levels(),
            match said {
                Some(kernel64::riscv64::Mode::Sv39) => " Sv39",
                Some(kernel64::riscv64::Mode::Sv48) => " Sv48",
                None => "",
            },
            KERNEL_WINDOW + TEXT_OFFSET
        );
    }
    #[cfg(target_arch = "riscv32")]
    kprintln!("[cpu] Sv32 on (the 2/2 split), the kernel loaded and running at {loaded_at:#x}");

    kprintln!();
    match &tree {
        Some(Ok(tree)) => report_machine(device_tree, tree, &machine),
        Some(Err(error)) => kprintln!("[tree] at {device_tree:#x} the firmware left {error}"),
        None => kprintln!("[tree] no device tree: the firmware passed {device_tree:#x}"),
    }
    if !console_from_tree {
        kprintln!("[tree] no 16550 described: the console goes through the firmware");
    }
    // Page-table entries may say what memory is a device's only with
    // Svpbmt; without it those bits must stay clear.
    kernel64::paging::set_riscv_memory_kinds(machine.riscv.svpbmt);
    // Cache blocks written back for devices that do not see the caches
    // (K206), only with Zicbom.
    kernel64::riscv64::cbom::set_block(machine.riscv.cbom_block);

    // Memory, as on AArch64: the tree's ranges, reserved ones after.
    kprintln!();
    let mut regions = [MemoryRegion::new(0, 0, MEMORY_RESERVED); Machine::MEMORY_MAX + Machine::RESERVED_MAX];
    let mut count = 0;
    // Only memory the direct map holds (k169-sv39-1: RISC-V's half has
    // 128 GiB of it, kernel64::riscv64::half): the rest is left out, and
    // said.
    const DIRECT: u64 = kernel64::riscv64::half::DIRECT_MAP_SIZE;
    for range in machine.memory().iter().filter(|range| range.start.saturating_add(range.size) > DIRECT) {
        kprintln!("[memory] {:#x}..{:#x}: past the {} GiB the direct map holds - not used", range.start.max(DIRECT), range.start + range.size, DIRECT >> 30);
    }
    let usable = machine
        .memory()
        .iter()
        .filter(|range| range.start < DIRECT)
        .map(|range| MemoryRegion::new(range.start, range.size.min(DIRECT - range.start), MEMORY_USABLE));
    let reserved = machine.reserved().iter().map(|range| MemoryRegion::new(range.start, range.size, MEMORY_RESERVED));
    for region in usable.chain(reserved) {
        regions[count] = region;
        count += 1;
    }
    let mut tree_range = match &tree {
        Some(Ok(tree)) => device_tree..device_tree + u64::from(tree.header.total_size),
        _ => 0..0,
    };
    let nodes = machine.nodes;
    // The firmware's random bytes in /chosen (boot-rng-1): taken, and
    // zeroed in the tree, now - `tree` and `machine` are read no more.
    // From the tree where the firmware left it, so that a copy made
    // below has the zeroes too and the original keeps no seed.
    let mut seed = crate::take_tree_seed(device_tree);
    // The tree is read again through the direct map, below, and for good
    // (`machine` borrows its strings) - and the direct map ends at
    // 128 GiB. QEMU's `virt` puts the tree at the top of memory: with
    // 130 GiB at 0x20_FFE0_0000, where k169-sv39-1 stopped every boot
    // with "past the 128 GiB the direct map holds" (k169-sv39-2). So a
    // tree past it is copied down now, while entry.rs's low mapping
    // still reaches both its GiB and the image's.
    let device_tree = {
        let regions = &regions[..count];
        let usable = regions.iter().filter(|r| r.is_usable()).map(|r| r.base..r.base + r.length);
        let layout = mm::kernel_layout();
        let kernel = arch::mmu::kernel_physical(layout.text.start)..arch::mmu::kernel_physical(layout.data.end);
        // What mm::init keeps the frame bitmap off: the reserved ranges
        // and the image (the bitmap then keeps off the copy, `taken`).
        let occupied = || regions.iter().filter(|r| !r.is_usable()).map(|r| r.base..r.base + r.length).chain(core::iter::once(kernel.clone()));
        match kernel64::riscv64::half::tree_home(tree_range.clone(), usable, occupied, arch::mmu::early_reach()) {
            Ok(None) => device_tree,
            Ok(Some(home)) => {
                let size = tree_range.end - tree_range.start;
                // SAFETY: both ranges are mapped to themselves by the boot
                // tables (the tree's GiB and the image's, entry.rs) and
                // do not overlap (one is past 128 GiB, the other below);
                // the new one is usable memory nothing uses (tree_home
                // checked), and nothing reads the old one from here on.
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        phys_to_virt(PhysAddr::new(device_tree)).as_mut_ptr::<u8>().cast_const(),
                        phys_to_virt(PhysAddr::new(home)).as_mut_ptr::<u8>(),
                        size as usize,
                    );
                }
                kprintln!("[tree] moved from {device_tree:#x} to {home:#x}: below the {} GiB the direct map holds", DIRECT >> 30);
                tree_range = home..home + size;
                home
            }
            Err(()) => panic!("the device tree at {device_tree:#x} is past the {} GiB the direct map holds, and there is no room below for it", DIRECT >> 30),
        }
    };
    mm::init(&mm::BootMemory { regions: &regions[..count], taken: [tree_range, 0..0, 0..0, 0..0], also_mapped: [0..0, 0..0] });

    // The low mapping is gone: read the tree again, through the direct map.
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

    // Devices: what is in the virtio places the tree describes (K169,
    // rv-devices-1), as on AArch64 - `virt` has eight, on PLIC lines 1
    // to 8. Each is made ready for a driver as on the other CPUs
    // (mmio_devices): its interrupt only when its driver asks, through
    // the device's handle, set up then and off until the driver waits;
    // the PLIC claimed and completed by the kernel, and a line no driver
    // holds left masked (controller.rs, `interrupt`).
    kprintln!();
    let devices = crate::mmio_devices::find(&machine);
    let handed = crate::mmio_devices::hand_out(&devices);
    // Its network cards, for netcons::start to look at (k225-rest-1).
    crate::netcons::places(&devices);
    // The tree's other devices and what the kernel keeps of it, for
    // platform devices (platform-dev-1; RISC-V 64 only, as its rules
    // are - this function is RV32's too).
    #[cfg(target_arch = "riscv64")]
    crate::platform_devices::note_tree(&machine, tree.as_ref().and_then(|tree| tree.as_ref().ok()));
    if let Some(host) = &machine.pci {
        kprintln!();
        arch::pci::init(host);
        // The IOMMU (rv-iommu-1), its tables made, DMA still passed
        // through: devices get their domains as they are handed out
        // (`start_init`, devices::offer), and translation goes on after.
        // Its MSI page tables take the IMSIC's supervisor files where
        // the AIA will be used (as `arch::init_interrupts` chooses).
        let riscv = &machine.riscv;
        let files = match (&riscv.imsic, &riscv.aplic, riscv.ssaia) {
            (Some(imsic), Some(_), true) => Some(kernel64::riscviommu::Files::of(&imsic.files)),
            _ => None,
        };
        // On the system bus (the tree gives its registers), or a PCI
        // function (rv-iommu-2: the tree names the function, the kernel
        // keeps it and places its BAR) - or neither.
        let found = match (riscv.iommu, riscv.pci_iommu) {
            (Some(iommu), _) => crate::iommu::init_tree(Some(iommu.start), host.iommu_map(), files, None),
            (None, Some(requester)) => match pci_iommu(requester) {
                Ok((registers, own)) => crate::iommu::init_tree(Some(registers), host.iommu_map(), files, Some(own)),
                Err(why) => {
                    // Nothing to wait for: decided, unused.
                    crate::devices::iommu_decided();
                    crate::iommu::Found::Unused(why)
                }
            },
            (None, None) => crate::iommu::init_tree(None, host.iommu_map(), files, None),
        };
        let translating = matches!(found, crate::iommu::Found::Units(_));
        crate::report_iommu(found);
        // As GICv2m's line on AArch64: how far the isolation goes.
        if translating && files.is_some() {
            kprintln!("[iommu] MSIs through the IMSIC: a device reaches only its own harts' files, but there any identity (the file does not tell writers apart)");
        }
    }

    kprintln!();
    // SAFETY: once, on the only hart running, interrupts still masked.
    let threads_run = match unsafe { arch::init_interrupts(&machine) } {
        Some(found) => {
            kprintln!("[irq] {}: {} device lines, all off", arch::interrupt_controller().name(), found.lines);
            kprintln!(
                "[timer] the hart's own: counts at {} Hz, {} ticks a second, compared {}",
                found.timer_hz,
                interrupts::HZ,
                if found.sstc { "by the hart itself (Sstc)" } else { "by the firmware (SBI)" }
            );
            crate::report_irq();
            crate::start_clock(machine.riscv.rtc.and_then(arch::goldfish_seconds), "the Goldfish clock", &mut seed);
            arch::enable_interrupts();
            selftest::timer();
            // The card kept for debugging over the network (K225,
            // k225-rest-1), as on the other CPUs: after the clock (its
            // waits) and the IOMMU's tables (its DMA), before the
            // devices are handed to init.
            crate::netcons::start(machine.command_line.get());
            arch::selftest_interrupts();

            kprintln!();
            // Reclaim's recency (reclaim-recency-1): only where the hart
            // sets A itself (Svadu); else A is a fault to take, and pages
            // go in turn.
            kprintln!("{}", kernel64::memory::clock::set_recency(kernel64::memory::clock::riscv_hardware_accessed(machine.riscv.svadu, machine.riscv.svade)));
            // SAFETY: once, on the boot hart, interrupts set up.
            unsafe { arch::smp::start(&machine) };
            arch::spec::init(None);

            kprintln!();
            threads::init();
            selftest::threads();
            arch::smp::release();
            // RV32 (k175-rv32-2): the checks of several harts at once -
            // threads on all of them, wake-ups across, idle harts
            // without ticks, the last taken offline and back - as on the
            // PC and i686.
            #[cfg(target_arch = "riscv32")]
            {
                selftest::smp();
                selftest::shootdown();
            }
            selftest::wakeups();
            selftest::pressure();

            // The first programs (K169, user-riscv64-1): user mode's
            // checks, the same as every CPU's (`programs::USER_CHECK`),
            // and ctls, the C library's thread-locals.
            kprintln!();
            selftest::user();
            // IPC, files and kill, as every CPU's boot runs them; then
            // the first disk, driven by a program (rv-devices-1).
            selftest::ipc();
            selftest::files();
            selftest::kill();
            // High memory with programs in it (k175-rv32-2, k175-8's
            // check): riscv32-test's memory boots, with 2 and 3 GiB.
            // `hmem`: as many as fit; `hmem=N`: N at most.
            #[cfg(target_arch = "riscv32")]
            if let Some(word) = machine.command_line.get().and_then(|line| line.split_ascii_whitespace().find(|word| *word == "hmem" || word.starts_with("hmem="))) {
                selftest::high_memory_programs(word.strip_prefix("hmem=").and_then(|n| n.parse().ok()));
            }
            kprintln!();
            selftest::disk(handed.iter().find(|(info, _)| info.device == virtio::mmio::DEVICE_BLOCK && info.version == 1));
            true
        }
        None => {
            kprintln!("[irq] the device tree describes no PLIC with a context for this hart, or no timer rate: no interrupts, no threads");
            // No card without the clock: the boot's first lines stop
            // being kept for one.
            crate::netcons::start(None);
            false
        }
    };

    // The fault tests (`riscv64-test`'s fault boots): each must be
    // caught and reported by the trap entry, and the kernel stop there.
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
    // terminal, the file service, the shell - as on AArch64
    // (rv-devices-2). Unless the command line says `noinit`: the
    // checks' boots (riscv64-test) end here, switching the machine off,
    // so that QEMU ends by itself.
    let noinit = machine.command_line.get().is_some_and(|line| line.split_ascii_whitespace().any(|word| word == "noinit"));
    // A screen, if QEMU was given one (`-device ramfb`), as on AArch64
    // (rv-screen-1); the checks' boots have none.
    let screen = match &tree {
        Some(Ok(tree)) if threads_run && !noinit => crate::ramfb(tree),
        _ => None,
    };
    // No boot record on RISC-V yet (K78's boot disk, usb-volid-1): its
    // loader passes none. night-b11's merge: start_init, shared with
    // AArch64, took the record after RISC-V's call was written.
    if threads_run && !noinit && crate::start_init(&machine, screen, handed, None) {
        crate::idle()
    }
    kprintln!();
    if noinit {
        #[cfg(target_arch = "riscv64")]
        kprintln!("[kernel] RISC-V: the checks done; no init (the command line says noinit)");
        #[cfg(target_arch = "riscv32")]
        kprintln!("[kernel] RISC-V 32: the checks done; no init (the command line says noinit)");
    } else {
        kprintln!("[kernel] RISC-V: no programs can run on this machine");
    }
    kprintln!("[kernel] switching the machine off");
    arch::smp::system_power(false)
}

/// The IOMMU the tree names as PCI function `requester` (rv-iommu-2):
/// kept by the kernel - never handed to init - if it is one, its BAR 0
/// placed and its decoding and bus mastering on; where its registers
/// are, and which function it is. An error (and the IOMMU not used) if
/// the function is not there, is not of the IOMMU's class, or has no
/// room for its registers.
fn pci_iommu(requester: u16) -> Result<(u64, kernel64::pci::Address), &'static str> {
    let address = kernel64::pci::Address::from_requester(requester);
    let functions = arch::pci::scan(&mut arch::pci::Config);
    let device = functions.iter().find(|d| d.address == address).ok_or("the tree names a PCI function for it that is not on the bus")?;
    if !kernel64::riscviommu::is_pci_iommu(device.class, device.subclass, device.prog_if) {
        // Not an IOMMU: handed out as any other function.
        return Err("the PCI function the tree names for it is not of the IOMMU's class (08.06.00)");
    }
    match crate::devices::keep_iommu(device, kernel64::riscviommu::reg::SIZE) {
        Some(registers) => Ok((registers, address)),
        // Kept all the same: an IOMMU is no driver's.
        None => Err("its registers (BAR 0) could not be placed"),
    }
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
    kprintln!("[tree] harts       {}, with ids {:x?}", machine.cpu_count, machine.cpus());
    match machine.serial {
        Some(serial) => kprintln!(
            "[tree] serial      {} at {:#x}, {}",
            if serial.ns16550 { "16550" } else { "PL011 (not driven here)" },
            serial.registers.start,
            if serial.chosen { "named as the console" } else { "the first one found" }
        ),
        None => kprintln!("[tree] serial      none that this kernel knows"),
    }
    match &machine.riscv.plic {
        Some(plic) => kprintln!(
            "[tree] interrupts  PLIC at {:#x}, {} lines; this hart's supervisor context {:?}",
            plic.registers.start,
            plic.sources,
            plic.context(arch::smp::boot_place(machine))
        ),
        None => kprintln!("[tree] interrupts  no PLIC"),
    }
    match machine.riscv.timebase_hz {
        Some(hz) => kprintln!("[tree] timer       {hz} Hz{}", if machine.riscv.sstc { ", Sstc" } else { "" }),
        None => kprintln!("[tree] timer       rate not given"),
    }
    // Before the heap: no format! here.
    let svpbmt = if machine.riscv.svpbmt { "yes" } else { "no" };
    let test_device = if machine.riscv.test_device.is_some() { "yes" } else { "no" };
    match machine.riscv.cbom_block {
        0 => kprintln!("[tree] extensions  Svpbmt {svpbmt}; Zicbom no; test device {test_device}"),
        block => kprintln!("[tree] extensions  Svpbmt {svpbmt}; Zicbom, {block}-byte blocks; test device {test_device}"),
    }
}
