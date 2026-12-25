//! The kernel's start on ARMv7-A (K175, k175-armv7-1): `kernel_main`,
//! called by arch/arm/entry.rs with what the loader left in r2.
//!
//! The same steps as RISC-V's (boot_riscv64.rs), as far as the port has
//! come: the tree, the console, exceptions, memory, the self-tests,
//! interrupts and the timer, threads, the virtio devices, the programs'
//! checks. Then init, or - with `noinit` on the command line (the
//! checks' boots) - the machine is switched off.

use kernel64::armv7::{KERNEL_LINK, QEMU_DEVICE_TREE};
use kernel64::bootinfo::{MemoryRegion, MEMORY_RESERVED, MEMORY_USABLE};
use kernel64::devicetree::{Machine, Tree, MAGIC};
use kernel64::memory::addr::PhysAddr;

use crate::{arch, interrupts, logtap, mm, selftest, threads};

/// Where the device tree is: r2 if it points at one (a Linux-style
/// loader's convention), else where QEMU puts it for an ELF file - the
/// RAM's start.
fn tree_address(r2: u32) -> u64 {
    let looks = |address: u64| {
        arch::mmu::early_reach().contains(&address)
            // SAFETY: inside the boot tables' identity mapping of the RAM.
            && unsafe { (address as *const u32).read_volatile() } == MAGIC.to_be()
    };
    if looks(u64::from(r2)) {
        u64::from(r2)
    } else {
        QEMU_DEVICE_TREE
    }
}

pub extern "C" fn kernel_main(r2: u32) -> ! {
    let device_tree = tree_address(r2);
    let tree = arch::device_tree(device_tree).map(Tree::new);
    let machine = match &tree {
        Some(Ok(tree)) => Machine::read(tree),
        _ => Machine::default(),
    };
    let console_from_tree = arch::init_early_console(machine.serial);

    kprintln!();
    kprintln!("Hello from TheTaaJ!");
    kprintln!("32-bit kernel on ARMv7-A, kernel_main at {:p}", kernel_main as *const ());

    arch::init_cpu();
    kprintln!("[cpu] vector table loaded (VBAR), VFP on");
    arch::breakpoint();
    kprintln!("[cpu] resumed after the breakpoint - exceptions round-trip");

    let cpu = arch::report();
    kprintln!(
        "[cpu] MIDR {:#010x} (implementer {:#x}, part {:#x}), started in {} mode",
        cpu.midr,
        cpu.midr >> 24,
        (cpu.midr >> 4) & 0xFFF,
        cpu.mode
    );
    kprintln!("[cpu] LPAE on (long descriptors), the kernel running at {KERNEL_LINK:#x}; r2 was {r2:#x}");

    kprintln!();
    match &tree {
        Some(Ok(tree)) => report_machine(device_tree, tree, &machine),
        Some(Err(error)) => kprintln!("[tree] at {device_tree:#x} the loader left {error}"),
        None => kprintln!("[tree] no device tree at {device_tree:#x}"),
    }
    if !console_from_tree {
        kprintln!("[tree] no PL011 with its clock described: QEMU virt's assumed");
    }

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
    let nodes = machine.nodes;
    let mut seed = crate::take_tree_seed(device_tree);
    mm::init(&mm::BootMemory { regions: &regions[..count], taken: [tree_range, 0..0, 0..0, 0..0], also_mapped: [0..0, 0..0] });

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
    let devices = crate::mmio_devices::find(&machine);
    let handed = crate::mmio_devices::hand_out(&devices);

    kprintln!();
    // SAFETY: once, on the boot CPU, interrupts still masked.
    let threads_run = match unsafe { arch::init_interrupts(&machine) } {
        Some(found) => {
            kprintln!("[irq] {}: {} interrupt numbers, the devices' all off", arch::interrupt_controller().name(), found.lines);
            kprintln!(
                "[timer] generic timer (virtual): counts at {} Hz, interrupt {}, {} ticks a second",
                found.timer_hz,
                found.timer_interrupt,
                interrupts::HZ
            );
            crate::report_irq();
            crate::start_clock(machine.rtc.and_then(arch::pl031_seconds), "the PL031", &mut seed);
            arch::enable_interrupts();
            selftest::timer();
            arch::selftest_interrupts();

            kprintln!();
            // SAFETY: once, on the boot CPU, interrupts set up.
            unsafe { arch::smp::start(&machine) };
            arch::spec::init(None);

            kprintln!();
            threads::init();
            selftest::threads();
            arch::smp::release();
            selftest::smp();
            selftest::wakeups();
            selftest::pressure();

            // The programs' checks, once there are programs built for
            // ARMv7 (an empty list is a kernel built without them).
            if crate::programs::HELLO.is_empty() {
                kprintln!("[kernel] no programs built into this kernel: their checks are not run");
                false
            } else {
                kprintln!();
                selftest::user();
                selftest::ipc();
                selftest::files();
                selftest::kill();
                // High memory with programs in it (k175-9, as i686's
                // k175-8): armv7-test's 3 GiB boot. `hmem`: as many as
                // fit; `hmem=N`: N at most.
                let hmem = machine.command_line.get().and_then(|line| line.split_ascii_whitespace().find(|word| *word == "hmem" || word.starts_with("hmem=")));
                if let Some(word) = hmem {
                    selftest::high_memory_programs(word.strip_prefix("hmem=").and_then(|n| n.parse().ok()));
                }
                kprintln!();
                selftest::disk(handed.iter().find(|(info, _)| info.device == virtio::mmio::DEVICE_BLOCK && info.version == 1));
                true
            }
        }
        None => {
            kprintln!("[irq] the device tree describes no GICv2 or no virtual timer interrupt: no interrupts, no threads");
            false
        }
    };

    let noinit = machine.command_line.get().is_some_and(|line| line.split_ascii_whitespace().any(|word| word == "noinit"));
    if threads_run && !noinit && crate::start_init(&machine, None, handed, None) {
        crate::idle()
    }
    kprintln!();
    if noinit {
        kprintln!("[kernel] ARMv7-A: the checks done; no init (the command line says noinit)");
    } else {
        kprintln!("[kernel] ARMv7-A: no programs can run on this machine");
    }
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
        kprintln!("  command line   {line}");
    }
    for range in machine.memory() {
        kprintln!("[tree] memory      {:#x} - {:#x} ({} MiB)", range.start, range.start + range.size, range.size / (1024 * 1024));
    }
    kprintln!("[tree] CPUs        {}, with ids {:x?}", machine.cpu_count, machine.cpus());
    match machine.serial {
        Some(serial) => kprintln!("[tree] serial      at {:#x}", serial.registers.start),
        None => kprintln!("[tree] serial      none that this kernel knows"),
    }
    match &machine.interrupt_controller {
        Some(gic) => kprintln!("[tree] interrupts  GICv{} at {:#x}, CPU interface at {:#x}", gic.version, gic.distributor.start, gic.per_cpu.start),
        None => kprintln!("[tree] interrupts  no GIC"),
    }
    kprintln!("[tree] timer       interrupts {:?} (secure, non-secure, virtual, hypervisor)", machine.timer_interrupts);
    match machine.firmware_call {
        Some(call) => kprintln!("[tree] firmware    PSCI by {call:?}"),
        None => kprintln!("[tree] firmware    no PSCI"),
    }
}
