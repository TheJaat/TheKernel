//! TheTaaJ - the 64-bit kernel.
//!
//! The bootloader puts the CPU in long mode and jumps here with a
//! TaajBootInfo. The kernel takes over the CPU tables, then memory: its
//! own page tables, a frame allocator and a heap. Threads, IPC and
//! capabilities get rebuilt on top of this, in Rust.
//!
//! Two crates share this directory:
//!   lib.rs (kernel64::)  pure logic - boot info, frames, page tables,
//!                        heap, locks - tested on the host by `cargo test`
//!   main.rs (this)       the kernel proper:
//!     arch/        the only code that knows which CPU it is on
//!     console      kprint!/kprintln!, over whatever the arch provides
//!     mm           memory management wired to the real machine
//!     selftest     checks that wiring at every boot
//!     framebuffer  drawing on the screen the bootloader set up

// No standard library: there is no OS underneath to provide one. `core`
// (types, traits, formatting) is still available - it needs nothing.
#![no_std]
// No `fn main`: nothing calls it. The entry point is `_start`, in
// arch/x86_64/entry.rs, which the linker script names.
#![no_main]
// The port to AArch64 is under way. Everything marked
// `cfg(target_arch = "x86_64")` in this file has not crossed yet; the
// mark comes off a module when AArch64 has what that module needs. On
// AArch64 that leaves parts of the shared modules unused for now, which
// is not a mistake to warn about.
#![cfg_attr(target_arch = "aarch64", allow(dead_code))]
// RISC-V 64 (K169) has come less far still: no programs yet, so more of
// the shared modules go unused there.
#![cfg_attr(any(target_arch = "riscv64", target_arch = "riscv32"), allow(dead_code, unused_imports, unused_variables))]
// LoongArch64 (K170) is at its first step: one CPU, no programs.
#![cfg_attr(target_arch = "loongarch64", allow(dead_code, unused_imports, unused_variables))]
// MIPS64 (K173) likewise; and MIPS's `asm!` is not stable yet.
#![cfg_attr(target_arch = "mips64", allow(dead_code, unused_imports, unused_variables))]
#![cfg_attr(target_arch = "mips64", feature(asm_experimental_arch))]
#![cfg_attr(target_arch = "sparc64", allow(dead_code, unused_imports, unused_variables))]
#![cfg_attr(target_arch = "sparc64", feature(asm_experimental_arch))]
// i686 (K175) is at its first slice (k175-5a): the CPU's tables and the
// console, no memory manager yet - most of the shared modules unused.
#![cfg_attr(target_arch = "x86", allow(dead_code, unused_imports, unused_variables))]
// s390x (K172) likewise: one CPU, no devices.
#![cfg_attr(target_arch = "s390x", allow(dead_code, unused_imports, unused_variables))]
// PowerPC64 (K171) likewise: one CPU, no devices.
#![cfg_attr(target_arch = "powerpc64", allow(dead_code, unused_imports, unused_variables))]
// ARMv7-A (K175, k175-armv7-1): one CPU, the checks' boots.
#![cfg_attr(target_arch = "arm", allow(dead_code, unused_imports, unused_variables))]

// Box, Vec, String and friends - backed by the heap in mm.rs.
extern crate alloc;

#[macro_use]
mod console; // first, so its macros are visible in every later module
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
mod cpuoff;

mod alarms;
mod arch;
mod clock;
// The CPU's features for programs (hwcap-1, CPU_FEATURES).
mod hwcap;
mod device;
mod devices;
mod interrupts;
mod iommu;
mod irqlock;
#[cfg(target_arch = "x86_64")]
mod lastwords;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64"))]
mod netcons;
mod lastboot;
mod efi;
mod logtap;
mod machine;
mod tracing;
mod timepage;
mod debug;
mod dump;
mod watchdog;
mod futex;
mod ipc;
mod memory_object;
mod mm;
mod power;
#[cfg(target_arch = "x86_64")]
mod tpm;
mod pressure;
mod reclaim;
mod process;
mod signals;
#[cfg(any(target_arch = "aarch64", target_arch = "riscv64", target_arch = "riscv32", target_arch = "arm"))]
mod mmio_devices;
mod platform_devices;
#[cfg(any(target_arch = "riscv64", target_arch = "riscv32"))]
mod boot_riscv64;
#[cfg(target_arch = "loongarch64")]
mod boot_loongarch64;
#[cfg(target_arch = "mips64")]
mod boot_mips64;
#[cfg(target_arch = "sparc64")]
mod boot_sparc64;
#[cfg(target_arch = "x86")]
mod boot_i686;
#[cfg(target_arch = "s390x")]
mod boot_s390x;
#[cfg(target_arch = "powerpc64")]
mod boot_powerpc64;
#[cfg(target_arch = "arm")]
mod boot_armv7;
mod programs;
mod random;
mod selftest;
mod backtrace;
mod syscall;
mod energies;
mod thermals;
mod threads;
mod spaces;
mod tlb;

#[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
use alloc::string::String;

#[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
use kernel64::acpi::{Acpi, IoApic, Madt};
#[cfg(target_arch = "x86_64")]
use kernel64::bootinfo::BootInfo;

#[cfg(target_arch = "x86_64")]
/// The first Rust code to run, called by `_start` with the physical
/// address of the TaajBootInfo (in RDI, per the C calling convention).
///
/// `-> !` means "never returns": there is nothing to return to.
extern "C" fn kernel_main(boot_info_address: u64) -> ! {
    arch::init_early_console();

    kprintln!();
    kprintln!("Hello from TheTaaJ!");
    // `{:p}` prints a pointer; the address shows the kernel really runs
    // in the higher half.
    kprintln!("64-bit kernel, kernel_main at {:p}", kernel_main as *const ());

    // From here on, a CPU fault is a message rather than a reboot.
    arch::init_cpu();
    kprintln!("[cpu] GDT, TSS and IDT loaded");
    let (how, parts, bytes) = arch::context::saved_state();
    kprintln!("[cpu] each thread's registers: {parts}, by {how} ({bytes} bytes)");
    arch::breakpoint();
    kprintln!("[cpu] resumed after the breakpoint - exceptions round-trip");

    // SAFETY: the TaajBoot protocol guarantees RDI held the structure's
    // physical address, and that the first 4 GiB are identity-mapped -
    // which the physical offset (still 0) reflects.
    let info = match unsafe { BootInfo::from_physical(boot_info_address) } {
        Ok(info) => info,
        Err(error) => panic!("boot info at {boot_info_address:#x} is unusable: {error}"),
    };
    // Where the image really is (K135): before the memory manager maps it.
    arch::mmu::set_image_place(info.kernel_physical, info.kernel_virtual);
    // The last boot's crash (K224), and the firmware's runtime services
    // for the next: kept before the loader's memory may be reused.
    if let Some((address, size)) = info.crash_record() {
        // SAFETY: the loader wrote `size` bytes there, in its own block,
        // still identity-mapped and not yet reused.
        lastboot::keep(unsafe { core::slice::from_raw_parts(address as *const u8, size.min(kernel64::crashvar::MAX + 1)) });
    }
    efi::take(info);
    // For the gdb stub's Secure Boot question: anything but a BIOS boot
    // is taken for UEFI's (k225-rest-2's second review).
    efi::set_uefi_boot(info.boot_method != kernel64::bootinfo::BOOT_BIOS);
    // Whether the loader's map can say where a platform device may be
    // (platform-dev-1): whole, and with its kinds of its own; a loader
    // older than that says neither, and no platform device is given.
    if let Some(why) = kernel64::bootinfo::map_doubt(info.memory_map_flags()) {
        platform_devices::note_cut(why);
    }
    // The firmware's random bytes (boot-rng-1): copied, then zeroed in
    // the loader's buffer - before its memory may be reused, and so that
    // once in the generator's key they are nowhere else.
    let mut seed = kernel64::bootseed::Seed::new();
    if let Some((address, length)) = info.rng_seed() {
        // SAFETY: the loader wrote `length` bytes there, in its handoff
        // block - identity-mapped, writable, not yet reused - and in a
        // buffer of their own, apart from the boot info: nothing else
        // refers to them.
        let bytes = unsafe { core::slice::from_raw_parts_mut(address as *mut u8, length) };
        seed.add(bytes);
        for byte in bytes.iter_mut() {
            // SAFETY: a byte of the slice above; volatile, so that the
            // zeroing is not left out as a write nobody reads.
            unsafe { core::ptr::write_volatile(byte, 0) };
        }
    }

    report(info);

    // Off the loader's page tables and onto the kernel's own. `info` is
    // re-read through the direct map; the old reference is gone.
    kprintln!();
    let info = start_memory(info, boot_info_address);
    // The firmware's runtime services, in tables of their own (K224).
    efi::init();
    efi::test_write();

    // The screen, mapped now for the one time the kernel will draw on
    // it: to say why it stopped. Later may be too late to map anything.
    if let Some(fb) = info.framebuffer() {
        lastwords::prepare(fb);
    }

    // The system log's ring (K136): from here on, everything written to
    // the debug log is kept for the log service, the self-tests too.
    logtap::start();
    // A kernel built for gdb (K198) waits for it here, on COM2 - or, with
    // `netdebug=` (K225), over the network once the card is up, below.
    #[cfg(all(target_arch = "x86_64", feature = "gdb-stub"))]
    if !info.command_line().is_some_and(|line| kernel64::netdebug::options(line).is_some()) {
        arch::gdb::wait_at_boot();
    }
    selftest::run();

    // Interrupts: find the controllers, set them up, switch on.
    kprintln!();
    let madt = read_madt(&mm::DirectMap, info.acpi_rsdp);
    // The DMAR's word on the x2APIC (sched-27), before the APICs' mode
    // is chosen.
    #[cfg(target_arch = "x86_64")]
    arch::platform::read_x2apic_opt_out(info.acpi_rsdp);
    let ids: alloc::vec::Vec<u32> = madt.processors.iter().filter(|p| p.enabled).map(|p| p.apic_id).collect();
    kprintln!("[acpi] {} CPU(s), APIC ids {ids:?}", ids.len());
    // SAFETY: once, on the boot CPU, interrupts still disabled.
    let platform = unsafe { arch::platform::init(&madt, interrupts::HZ) };
    report_platform(&platform);
    // The IOMMU (K27), its tables made, translation still off: devices
    // get their domains as they are handed out (`devices::offer`).
    let found = iommu::init(info.acpi_rsdp);
    let units = matches!(found, iommu::Found::Units(_));
    report_iommu(found);
    // Interrupt remapping (K27): before any device is given a message,
    // and before interrupts are on (the I/O APICs' inputs are
    // rewritten). Only VT-d's for now; an AMD-Vi unit says why not.
    if units {
        match arch::platform::remap_interrupts() {
            Ok(inputs) if iommu::remapping_confirmed() => kprintln!("[iommu] interrupt remapping on: each device raises only its own interrupts ({inputs} I/O APIC input(s) remapped)"),
            // AMD-Vi: set up, but no bit says the unit acts on it - not
            // claimed as isolation.
            Ok(inputs) => kprintln!("[iommu] interrupt tables set up; remapping not confirmed by the hardware: a device's message may still raise any interrupt ({inputs} I/O APIC input(s) given entries)"),
            Err(why) => kprintln!("[iommu] interrupt remapping not used - {why}: a device's message may raise any interrupt"),
        }
    }
    // What the machine is (K227): the loader, and the firmware's own
    // description of it, for `machine_info`.
    machine::set_loader(&alloc::format!("{} ({})", info.loader_name(), info.boot_method_name()));
    machine::set_firmware(info.smbios());
    start_clock(arch::cmos::seconds(), "the CMOS clock", &mut seed);
    arch::enable_interrupts();
    selftest::timer();
    // The card kept for debugging over the network (K225), if the command
    // line asks: after the clock (its waits) and the IOMMU's tables (its
    // DMA), before the devices are handed to init (it is not one of them).
    netcons::start(info.command_line());
    // A kernel built for gdb, asked to debug over the network: it waits
    // for gdb here, the card up (K225) - on COM2 if the card did not start.
    #[cfg(feature = "gdb-stub")]
    if info.command_line().is_some_and(|line| kernel64::netdebug::options(line).is_some()) {
        arch::gdb::wait_at_boot();
    }

    // Separate tables for programs, if this CPU leaks kernel memory
    // (K94): decided, and set up on this CPU, before the others start.
    // SAFETY: once, on the boot CPU, its tables loaded, before any other
    // CPU or process.
    unsafe {
        arch::split::init();
        arch::split::init_cpu(arch::split::boot_double_fault_stack());
    }

    // Where memory is, by NUMA node (K256): before the other CPUs
    // start, so that their stacks come from their own nodes.
    arch::smp::numa_memory(info.acpi_rsdp);

    // FSGSBASE (K252): before the other CPUs start, which copy this
    // CPU's CR4.
    // SAFETY: on the boot CPU, before the others start and before any
    // program runs.
    match (unsafe { arch::context::enable_fsgsbase(arch::context::fsgsbase_wanted()) }, arch::context::fsgsbase_wanted()) {
        (true, _) => kprintln!("[cpu] FSGSBASE on: a switch loads FS and GS bases by wrfsbase, and programs may set their own"),
        (false, true) => kprintln!("[cpu] FSGSBASE: not on this CPU; FS's base by wrmsr"),
        (false, false) => kprintln!("[cpu] FSGSBASE off (fsgsbase=off): FS's base by wrmsr"),
    }

    // Reclaim's recency (reclaim-recency-1): x86 sets A itself.
    kprintln!("{}", kernel64::memory::clock::set_recency(true));

    // The other CPUs: woken and checked. They wait until there are
    // threads for them to run.
    // SAFETY: once, on the boot CPU, after platform::init, before any
    // process exists.
    unsafe { arch::smp::start(&madt) };

    // Threads: the code running now becomes thread 1, "boot"; thread 0
    // is the idle thread.
    threads::init();
    // Before any CPU idles in the scheduler's loop (K252, k252-wake-1).
    threads::decide_halt_poll();
    // Still on one CPU: these checks are about taking turns, and turns
    // are only taken where there is one CPU to share.
    if selftest::full() {
        selftest::threads();
    }

    // Now all of them. Everything after this runs on whichever CPU is
    // free.
    arch::smp::release();
    arch::smp::numa(info.acpi_rsdp);
    arch::watchdog::find(info);
    if selftest::full() {
        selftest::smp();
        selftest::numa();
        selftest::wakeups();
        selftest::pressure();
        selftest::serial();
        selftest::console_cost();

        // User mode: programs in their own address spaces, in ring 3.
        selftest::user();

        // IPC: processes talking through channels, by capability.
        selftest::ipc();

        // Files: the file service, tested by a client in ring 3.
        selftest::files();

        // Kill: ending a program from outside, whatever it is doing.
        selftest::kill();

        // The debugger's single-step and hardware slots (K262): inside
        // the full self-tests, as it starts programs.
        selftest::debugger();
    } else {
        selftest::say_skipped();
    }

    // The TSC's rate, when only the PIT measured it: refined against the
    // CMOS clock over its next few seconds (tsc-2), by a thread of its
    // own that sleeps between the two edges it times. Started after the
    // selftests: its stack, freed when it ends, would otherwise show in
    // their counts of free frames (`selftest::files` and `kill` failed
    // so under TCG). And it stays, asleep, once done - as "alarms" does
    // (alarms.rs): ending during the boot test's programs, it made the
    // last `ps` count a thread fewer than the first, which the test
    // takes for a leak (TCG again). A 64 KiB stack, and only on machines
    // where nothing states the rate.
    if platform.source == kernel64::tscrate::Source::Pit {
        threads::spawn("tsc rate", || {
            kprintln!("{}", arch::platform::refine_tsc_rate());
            loop {
                threads::sleep(interrupts::HZ * 3600);
            }
        });
    }

    // The CPU's temperature (K243): which sensors there are.
    thermals::init();
    energies::init();

    cpuoff::start();
    start_init(info);

    // Only in a build with one of the `fault-*` features: proves each
    // protection holds and is reported. Once there is a kernel command
    // line, this can move there.
    #[cfg(feature = "fault-tests")]
    run_fault_test();

    #[cfg(feature = "big-image")]
    check_big_image();

    idle()
}

/// Starts memory management on a PC, from what the loader said.
///
/// `info` must be the boot info as read through the loader's identity
/// map, at physical `info_address`. Returns it re-read through the
/// direct map: the old reference is invalid once this returns.
#[cfg(target_arch = "x86_64")]
fn start_memory(info: &'static BootInfo, info_address: u64) -> &'static BootInfo {
    const MIB: u64 = 1 << 20;
    const GIB: u64 = 1 << 30;
    use kernel64::bootinfo::{MemoryRegion, MEMORY_RESERVED};

    let regions = info.memory_map();
    let info_range = info_address..info_address + size_of::<BootInfo>() as u64;
    let map_start = regions.as_ptr() as u64; // identity map: virtual == physical
    let map_range = map_start..map_start + size_of_val(regions) as u64;

    // The first megabyte is kept out of the allocator whole; one page
    // of it is put aside for starting the other CPUs. Not page 0 (the
    // firmware's tables), and not the two things of the loader's the
    // kernel goes on reading.
    mm::pick_low_page(regions, &[0..4096, info_range.clone(), map_range.clone()]);

    let screen = info.framebuffer().map_or(0..0, |fb| {
        let size = u64::from(fb.pitch) * u64::from(fb.height);
        fb.address..fb.address + size
    });
    // The crash record's place (K188): the loader's map, and one more
    // region over it - reserved, so the allocator never hands it out
    // (where regions overlap, the one that is not usable wins). Below
    // 4 GiB, which is all in the direct map.
    const REGIONS_MAX: usize = 256;
    let mut with_crash = [MemoryRegion::new(0, 0, MEMORY_RESERVED); REGIONS_MAX + 1];
    let usable = regions.iter().filter(|r| r.is_usable()).map(|r| r.base..r.base + r.length);
    // Clear of what is in use: below 1 MiB, the ramdisk, the boot info
    // and its map, the screen, the kernel, and what is not usable.
    let mut avoid: [core::ops::Range<u64>; REGIONS_MAX + 6] = core::array::from_fn(|_| 0..0);
    let mut avoided = 0;
    let kernel = info.kernel_physical..info.kernel_physical + info.kernel_size;
    let ramdisk = info.ramdisk_address..info.ramdisk_address + info.ramdisk_size;
    let not_usable = regions.iter().filter(|r| !r.is_usable()).map(|r| r.base..r.base + r.length);
    for range in [0..MIB, ramdisk, info_range.clone(), map_range.clone(), screen.clone(), kernel].into_iter().chain(not_usable) {
        if avoided < avoid.len() {
            avoid[avoided] = range;
            avoided += 1;
        }
    }
    let regions = match kernel64::crashrecord::place(usable, &avoid[..avoided], 4 * GIB) {
        Some(area) if regions.len() <= REGIONS_MAX => {
            with_crash[..regions.len()].copy_from_slice(regions);
            with_crash[regions.len()] = MemoryRegion::new(area.start, area.end - area.start, MEMORY_RESERVED);
            logtap::set_crash_area(area.start);
            &with_crash[..regions.len() + 1]
        }
        _ => regions,
    };
    // 1 GiB pages for the direct map where this CPU has them (K91).
    kernel64::paging::set_x86_giant_pages(arch::mmu::supports_giant_pages());
    mm::init(&mm::BootMemory {
        regions,
        taken: [
            0..MIB, // real-mode IVT, BIOS data, the loader, its page tables
            info.ramdisk_address..info.ramdisk_address + info.ramdisk_size,
            info_range,
            map_range,
        ],
        // The first 4 GiB whatever is there: firmware tables and
        // devices live between the pieces of memory.
        also_mapped: [0..4 * GIB, screen],
    });

    // SAFETY: the boot info is below 1 MiB, now reached via the direct map.
    unsafe { BootInfo::from_physical(info_address) }.expect("boot info vanished")
}

/// What the IOMMU's search found, said (K27, K221).
pub(crate) fn report_iommu(found: iommu::Found) {
    match found {
        iommu::Found::Nothing => kprintln!("[iommu] none: devices reach all of memory"),
        iommu::Found::Unused(why) => kprintln!("[iommu] not used - {why}: devices reach all of memory"),
        iommu::Found::Units(lines) => {
            for line in lines {
                kprintln!("[iommu] {line}");
            }
        }
    }
}

/// The first Rust code to run on AArch64, called by `_start`
/// (arch/aarch64/entry.rs) with what it learned on the way: the
/// physical address of the device tree, the exception level the loader
/// entered at, and the physical address the image was loaded at.
///
/// It does less than the x86_64 one above, and stops: this is how far
/// the port has come.
#[cfg(target_arch = "aarch64")]
#[no_mangle]
extern "C" fn kernel_main(device_tree: u64, entered_at: u64, loaded_at: u64, mmu_was_on: u64) -> ! {
    use kernel64::aarch64::{cpu_name, physical_bits, KERNEL_WINDOW, TEXT_OFFSET};
    use kernel64::bootinfo::{MemoryRegion, MEMORY_RESERVED, MEMORY_USABLE};
    use kernel64::devicetree::{Machine, Tree};
    use kernel64::memory::addr::PhysAddr;

    arch::mmu::set_load_address(loaded_at);

    // The device tree first, and silently: it says where the serial
    // port is, so nothing can be said until it has been read.
    let tree = arch::device_tree(device_tree).map(Tree::new);
    let machine = match &tree {
        Some(Ok(tree)) => Machine::read(tree),
        _ => Machine::default(),
    };
    let console_from_tree = arch::init_early_console(machine.serial);

    kprintln!();
    kprintln!("Hello from TheTaaJ!");
    kprintln!("64-bit kernel on AArch64, kernel_main at {:p}", kernel_main as *const ());

    // From here on, a CPU fault is a message rather than silence.
    arch::init_cpu();
    kprintln!("[cpu] exception vectors loaded");
    arch::breakpoint();
    kprintln!("[cpu] resumed after the breakpoint - exceptions round-trip");

    let cpu = arch::report();
    kprintln!(
        "[cpu] {} (id {:#x}), at exception level {}; the loader entered at level {entered_at}, with the MMU {}",
        cpu_name(cpu.cpu_id),
        cpu.cpu_id,
        cpu.level,
        if mmu_was_on == 0 { "off" } else { "on - it is to be off: the loader has a bug, which this kernel happens to survive" }
    );
    kprintln!(
        "[cpu] {} bits of physical address; MMU on, the kernel loaded at {loaded_at:#x} and running at {:#x}",
        physical_bits(cpu.physical_range),
        KERNEL_WINDOW + TEXT_OFFSET
    );

    kprintln!();
    match &tree {
        Some(Ok(tree)) => report_machine(device_tree, tree, &machine),
        Some(Err(error)) => kprintln!("[tree] at {device_tree:#x} the loader left {error}"),
        None => kprintln!("[tree] no device tree: the loader passed {device_tree:#x}"),
    }
    if !console_from_tree {
        kprintln!("[tree] no serial port with a clock described: using the one QEMU's virt machine has, as a guess");
    }

    // Memory: the tree's description, turned into the list of regions
    // the memory manager is given on every machine. Reserved ranges
    // come after the memory they lie in; where regions overlap, the
    // one that is not usable wins.
    kprintln!();
    let mut regions = [MemoryRegion::new(0, 0, MEMORY_RESERVED); Machine::MEMORY_MAX + Machine::RESERVED_MAX + 1];
    let mut count = 0;
    let usable = machine.memory().iter().map(|range| MemoryRegion::new(range.start, range.size, MEMORY_USABLE));
    let reserved = machine.reserved().iter().map(|range| MemoryRegion::new(range.start, range.size, MEMORY_RESERVED));
    for region in usable.chain(reserved) {
        regions[count] = region;
        count += 1;
    }
    // The crash record's place (K188): kept out of the allocator, and in
    // the direct map, where the kernel writes its last words.
    // Clear of what firmware keeps (the tree's reserved ranges) and of
    // the tree itself; the kernel is at the bottom of memory.
    let mut avoid: [core::ops::Range<u64>; Machine::RESERVED_MAX + 1] = core::array::from_fn(|_| 0..0);
    for (n, range) in machine.reserved().iter().enumerate().take(Machine::RESERVED_MAX) {
        avoid[n] = range.start..range.start + range.size;
    }
    avoid[Machine::RESERVED_MAX] = device_tree..device_tree + tree.as_ref().map_or(0, |t| t.as_ref().map_or(0, |t| u64::from(t.header.total_size)));
    let crash = kernel64::crashrecord::place(machine.memory().iter().map(|range| range.start..range.start + range.size), &avoid, u64::MAX);
    if let Some(area) = &crash {
        regions[count] = MemoryRegion::new(area.start, area.end - area.start, MEMORY_RESERVED);
        count += 1;
        logtap::set_crash_area(area.start);
    }
    // The tree itself is in memory the tree calls free.
    let tree_range = match &tree {
        Some(Ok(tree)) => device_tree..device_tree + u64::from(tree.header.total_size),
        _ => 0..0,
    };
    let nodes = machine.nodes;
    // The firmware's random bytes in /chosen (boot-rng-1): taken, and
    // zeroed in the tree, now - `tree` and `machine` are read no more.
    let mut seed = take_tree_seed(device_tree);
    mm::init(&mm::BootMemory {
        regions: &regions[..count],
        taken: [tree_range, 0..0, 0..0, 0..0],
        also_mapped: [crash.unwrap_or(0..0), 0..0],
    });
    // Separate tables for programs (K94, decided in `init_cpu`): the
    // trampoline's tree, as soon as there is memory to make it - the
    // vectors already lead through the trampoline, and must find the
    // kernel's tree in its data before anything comes from user mode.
    arch::split::init();

    // The low addresses are gone, and the tree was read through them:
    // `tree` and `machine` point at nothing now. Read it again, where
    // it is to be found from here on.
    let tree = arch::device_tree(device_tree).map(Tree::new);
    let machine = match &tree {
        Some(Ok(tree)) => Machine::read(tree),
        _ => Machine::default(),
    };
    assert_eq!(machine.nodes, nodes, "the device tree reads differently through the direct map");
    // And it must stay as it is: its memory is not free memory.
    if let Some(Ok(tree)) = &tree {
        let last = device_tree + u64::from(tree.header.total_size) - 1;
        let kept = mm::with_frames(|frames| ![device_tree, last].iter().any(|&byte| frames.is_free(PhysAddr::new(byte))));
        assert!(kept, "the device tree is in memory the frame allocator will hand out");
    }
    kprintln!("[tree] read again through the direct map: the same {} nodes, in memory kept out of the allocator", machine.nodes);
    // For `machine_info` (K227): the tree's own name for the machine.
    // Here, not where the tree is first read: that is before the heap,
    // and keeping the name takes memory from it.
    machine::set_tree(machine.model, None);
    // The last boot's crash (K224): the loader took it from the
    // firmware's variable and put it in /chosen.
    if let Some(bytes) = tree.as_ref().and_then(|tree| tree.as_ref().ok()).and_then(|tree| tree.find("/chosen")).and_then(|chosen| chosen.property("taaj,crash-record")) {
        lastboot::keep(bytes);
    }
    // Booted by UEFI? (k225-rest-2's third review, for the gdb stub's
    // Secure Boot question): taken for so unless this is QEMU's `virt`
    // with no marker of TheTaaJBoot's - its `-kernel` (`uefi_boot`).
    efi::set_uefi_boot(kernel64::efiruntime::booted_by_uefi(tree.as_ref().and_then(|tree| tree.as_ref().ok())));
    // The firmware's runtime services, for the next crash record (K224):
    // the loader said where in /chosen; their tables made now, after
    // `mm::init`, as on a PC.
    if let Some(bytes) = tree.as_ref().and_then(|tree| tree.as_ref().ok()).and_then(|tree| tree.find("/chosen")).and_then(|chosen| chosen.property("taaj,efi-runtime")) {
        match kernel64::efiruntime::parse(bytes) {
            Some((table, regions)) => efi::keep(table, regions),
            None => kprintln!("[efi] /chosen's taaj,efi-runtime is not one ({} bytes): the crash record will not be written", bytes.len()),
        }
    }
    // The disk booted from, as written on it (K78): the loader read it
    // and put it in /chosen; init lends it to the USB stick driver.
    let boot_disk = tree
        .as_ref()
        .and_then(|tree| tree.as_ref().ok())
        .and_then(|tree| tree.find("/chosen"))
        .and_then(|chosen| chosen.property("taaj,boot-disk"))
        .and_then(kernel64::bootinfo::BootDisk::from_bytes);
    if let Some(disk) = boot_disk {
        kprintln!("  boot disk      {disk}");
    }
    // The tree's thermal zones (m7-power-1, K243 on ARM): each said -
    // its sensor, trips and cooling devices. A zone whose sensor is the
    // tree's SCMI sensor protocol is read through SCMI (k243-sensors-1:
    // the platform asked here, the readings from a thread once threads
    // run - arch::thermal::start); other sensors have no driver yet
    // (kernel64::dtthermal's note). QEMU's virt has no zone and no SCMI.
    if let Some(Ok(tree)) = &tree {
        let zones = kernel64::dtthermal::zones(tree);
        let (said, read) = arch::thermal::probe(tree, machine.firmware_call, &zones);
        for line in &said {
            kprintln!("{line}");
        }
        if zones.is_empty() {
            kprintln!("[thermal] the device tree has no thermal zones");
        }
        for zone in &zones {
            let how = read.iter().find(|(name, _)| *name == zone.name).map_or("no driver reads its sensor yet", |(_, how)| how.as_str());
            kprintln!("[thermal] device tree zone {} - {how}", zone.describe());
        }
    }
    // Its TaajFS volume id (usb-volid-1): a property of its own, 16
    // bytes, which a kernel of before passes over.
    let boot_volume = tree
        .as_ref()
        .and_then(|tree| tree.as_ref().ok())
        .and_then(|tree| tree.find("/chosen"))
        .and_then(|chosen| chosen.property("taaj,boot-volume"))
        .and_then(kernel64::bootinfo::volume_from_property);
    if let Some(id) = boot_volume {
        kprintln!("  boot volume    {}", kernel64::bootinfo::VolumeId(id));
    }
    let boot_record = kernel64::bootinfo::boot_record(boot_disk, boot_volume);
    efi::init();
    efi::test_write();

    // The system log's ring (K136): from here on, everything written to
    // the debug log is kept for the log service, the self-tests too.
    logtap::start();
    // A kernel built for gdb (K198) waits for it here, on COM2.
    #[cfg(all(target_arch = "x86_64", feature = "gdb-stub"))]
    arch::gdb::wait_at_boot();
    selftest::run();
    arch::mmu::selftest();

    // Devices: what is in the places the tree describes. Looking
    // needs only memory; making one ready for a driver needs its
    // interrupt, and so waits for the controller.
    kprintln!();
    let devices = mmio_devices::find(&machine);
    let handed = mmio_devices::hand_out(&devices);
    // Its network cards, for netcons::start to look at (k225-rest-1).
    netcons::places(&devices);
    // The tree's other devices and what the kernel keeps of it, for
    // platform devices (platform-dev-1).
    crate::platform_devices::note_tree(&machine, tree.as_ref().and_then(|tree| tree.as_ref().ok()));
    // A PCI Express bus, if the tree has one (K167): its functions go
    // to init as a PC's do.
    if let Some(host) = &machine.pci {
        arch::pci::init(host);
        // The SMMU (K221), its tables made, translation still off:
        // devices get their domains as they are handed out. Their
        // messages are writes to the interrupt controller's doorbell -
        // through the SMMU on ARM - so that page is every device's.
        let doorbells = machine.msi_frame.iter().map(|frame| frame.start & !0xFFF).chain(machine.its.iter().map(|its| its.start + 0x1_0000)).collect();
        let found = iommu::init_tree(machine.smmu.map(|smmu| smmu.start), host.iommu_map(), doorbells);
        let translating = matches!(found, iommu::Found::Units(_));
        report_iommu(found);
        // The SMMU confines a device's DMA, but not which interrupt its
        // message raises: the v2m frame takes any SPI number from any
        // writer, and its page is mapped for every device - so a device
        // can raise any of the frame's interrupts, another driver's
        // included. The ITS looks the writer's DeviceID up: an event
        // the device was not given goes nowhere. Said once, so the log
        // shows how far the isolation goes.
        if translating && machine.msi_frame.is_some() && machine.its.is_none() {
            kprintln!("[iommu] MSIs through GICv2m: a device can raise any of the frame's interrupts, not only its own (an ITS would tell devices apart)");
        }
    }

    // Interrupts: the controller the tree describes, and the CPU's
    // own timer.
    kprintln!();
    let mut screen = None;
    // SAFETY: once, on the only CPU running, interrupts still masked.
    let threads_run = match unsafe { arch::init_interrupts(&machine) } {
        Some(interrupts) => {
            kprintln!(
                "[irq] GIC version {}: {} interrupt lines, all off but the timer's",
                interrupts.version,
                interrupts.lines
            );
            kprintln!(
                "[timer] the CPU's own: counts at {} Hz, interrupt {}, {} ticks a second",
                interrupts.timer_hz,
                interrupts.timer_interrupt,
                interrupts::HZ
            );
            report_irq();
            start_clock(machine.rtc.and_then(arch::pl031_seconds), "the PL031", &mut seed);
            arch::enable_interrupts();
            selftest::timer();
            // The card kept for debugging over the network (K225,
            // netdebug-aarch64-1), as on a PC: after the clock (its
            // waits) and the SMMU's tables (its DMA), before the PCI
            // functions are handed to init.
            netcons::start(machine.command_line.get());
            arch::selftest_interrupts();
            // A kernel built for gdb (K225, k225-rest-1): it waits for
            // gdb here, over the card just kept - there is no other wire.
            #[cfg(feature = "gdb-stub")]
            arch::gdb::wait_at_boot();

            // The other CPUs, if the machine has any: woken, shown to
            // run at the same time, and then left waiting.
            kprintln!();
            // Where memory is, by NUMA node (K256): before the other
            // CPUs start, so that their stacks come from their nodes.
            #[cfg(target_arch = "aarch64")]
            arch::smp::numa_memory(&machine, tree.as_ref().and_then(|tree| tree.as_ref().ok()));
            // ACPI's MADT, where QEMU gives one beside the device tree
            // (K255): its GICC efficiency classes, for the CPUs' tiers
            // when the tree gives no capacities.
            if let Some(Ok(tree)) = &tree {
                if let Some(blob) = fwcfg_file(tree, kernel64::fwcfg::ACPI_TABLES) {
                    if let Some(madt) = kernel64::fwcfg::acpi_table(&blob, b"APIC") {
                        arch::smp::set_acpi_madt(madt, "QEMU's fw_cfg");
                    }
                }
            }
            // Reclaim's recency (reclaim-recency-1): only if this CPU
            // sets the access flag itself, asked to here - before the
            // other CPUs start, which take this CPU's TCR_EL1.
            // SAFETY: on the boot CPU, before the others start.
            #[cfg(target_arch = "aarch64")]
            kprintln!("{}", kernel64::memory::clock::set_recency(unsafe { arch::mmu::hardware_access_flag_on() }));
            // SAFETY: once, on the boot CPU, the controller and the
            // timer set up above, before any process exists.
            unsafe { arch::smp::start(&machine) };
            // What speculation the CPU and its firmware guard against (K110).
            arch::spec::init(machine.firmware_call);

            // Threads: the code running now becomes thread 1, "boot";
            // thread 0 is the idle thread. They need the tick, so they
            // start only where there is one.
            kprintln!();
            threads::init();
            // Still on one CPU: these checks are about taking turns,
            // and turns are only taken where there is one CPU to share.
            if selftest::full() {
                selftest::threads();
            }

            // Now all of them. Everything after this runs on
            // whichever CPU is free.
            arch::smp::release();
            #[cfg(target_arch = "aarch64")]
            arch::smp::numa(&machine);
            // The zones read through SCMI (k243-sensors-1), from a thread.
            #[cfg(target_arch = "aarch64")]
            arch::thermal::start();
            if selftest::full() {
                selftest::smp();
                selftest::numa();
                selftest::wakeups();
                selftest::pressure();
                selftest::serial();
                selftest::console_cost();

                // Programs: in their own address spaces, at exception
                // level 0, asking for things with `svc`.
                selftest::user();
                selftest::ipc();
                selftest::files();
                selftest::kill();
                // The debugger's single-step and hardware slots (K262).
                selftest::debugger();

                // A device, driven by a program: the first disk. The
                // others - and this one again - go to init, every one
                // the same way (K75): it picks their drivers.
                kprintln!();
                selftest::disk(handed.iter().find(|(info, _)| info.device == virtio::mmio::DEVICE_BLOCK && info.version == 1));
            } else {
                selftest::say_skipped();
            }
            // And a screen, if the machine was given one.
            screen = match &tree {
                Some(Ok(tree)) => ramfb(tree),
                _ => None,
            };
            true
        }
        None => {
            kprintln!("[irq] the device tree describes no interrupt controller this kernel knows: no interrupts, no threads");
            // No card without the clock's interrupts: the boot's first
            // lines stop being kept for one (k225-netdebug-1).
            netcons::start(None);
            false
        }
    };

    #[cfg(feature = "fault-stack")]
    {
        kprintln!();
        kprintln!("[test] overflowing the boot stack...");
        let depth = arch::fault_tests::overflow_stack(0);
        kprintln!("[test] FAILED: recursion returned {depth}");
    }
    #[cfg(feature = "fault-thread-stack")]
    {
        kprintln!();
        kprintln!("[test] overflowing a thread's stack...");
        let id = threads::spawn("overflow", || {
            let depth = arch::fault_tests::overflow_stack(0);
            kprintln!("[test] FAILED: recursion returned {depth}");
        });
        threads::join(id);
    }
    #[cfg(feature = "fault-null")]
    {
        kprintln!();
        kprintln!("[test] reading through a null pointer...");
        let value = arch::fault_tests::null_read();
        kprintln!("[test] FAILED: read {value:#x} from address 0");
    }
    #[cfg(feature = "fault-page")]
    {
        kprintln!();
        kprintln!("[test] forcing a page fault...");
        let value = arch::fault_tests::page_fault();
        kprintln!("[test] FAILED: read {value:#x} from unmapped memory");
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

    // `cpuoff=cycle` (K79's move test, small-kernel-1): its thread,
    // before init, as the PC's.
    #[cfg(target_arch = "aarch64")]
    if threads_run {
        cpuoff::start();
    }

    // The rest is programs: init, and what init starts. They need
    // threads, and a terminal to be of any use.
    if threads_run && start_init(&machine, screen, handed, boot_record) {
        idle()
    }
    kprintln!();
    kprintln!("[kernel] no programs can run on this machine - halting");
    console::drain();
    arch::halt_forever()
}

/// Whether netcons kept the card at `registers` for debugging (K225,
/// k225-rest-1) - never handed to init. Only AArch64 and RISC-V 64 build
/// netcons among `start_init`'s CPUs; on the others (K175's ARMv7 and
/// RV32, LoongArch64, MIPS64, SPARC64) the kernel keeps no card. (k225-rest-1 called
/// netcons from `start_init` itself, which those CPUs build too.)
#[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
fn netcons_kept(registers: u64) -> bool {
    netcons::kept_place(registers)
}
#[cfg(any(target_arch = "riscv32", target_arch = "arm", target_arch = "loongarch64", target_arch = "mips64", target_arch = "sparc64"))]
fn netcons_kept(_registers: u64) -> bool {
    false
}

/// Starts `init`, the first process, on AArch64, with five startup
/// handles:
///
///   1  the launcher: the right to start programs
///   2  the serial port's interrupt line
///   3  the memory the serial port's registers are in
///   4  a channel from the kernel, carrying one message per device it
///      made ready: "mmio", an `MmioDeviceInfo`, and the device's
///      handles (a disk, a network card)
///   5  the system handle: the right to look at memory and processes
///
/// The serial port is this machine's keyboard and its screen at once,
/// so where the PC's init gets a keyboard's interrupt and ports here,
/// this one gets the port's interrupt and registers - for a driver
/// that is a program, like the disk's. The kernel goes on writing its
/// own log to the same port, and never reads from it.
///
/// False - and nothing started - if the device tree describes no
/// serial port with an interrupt.
/// The same on RISC-V (K169, rv-devices-2), whose `virt` has a 16550
/// where AArch64's has a PL011 (`serial` drives either); its screen is
/// ramfb too (rv-screen-1), and its power the SBI's. And on MIPS64
/// (k173-4): Malta's 16550 (on the i8259 pair's line 4), no screen, no
/// power handle yet; on SPARC64 (k173-5) sun4u's 16550, on the PCI
/// bridge's line 0x2B. RV32 and ARMv7-A (K175) as RISC-V 64 and AArch64.
/// LoongArch64 (k170-loong-1): `virt`'s 16550 on the PCH-PIC's line 2,
/// no screen, no power handle yet.
#[cfg(any(target_arch = "aarch64", target_arch = "riscv64", target_arch = "riscv32", target_arch = "arm", target_arch = "loongarch64", target_arch = "mips64", target_arch = "sparc64"))]
pub(crate) fn start_init(
    machine: &kernel64::devicetree::Machine,
    screen: Option<(abi::FramebufferInfo, memory_object::MemoryObject)>,
    devices: alloc::vec::Vec<(abi::MmioDeviceInfo, alloc::sync::Arc<device::Device>)>,
    boot_record: Option<[u8; abi::BOOT_RECORD_SIZE]>,
) -> bool {
    use ipc::Object;
    use kernel64::cap::Rights;
    use kernel64::paging::Flags;
    use memory_object::MemoryObject;

    let Some((serial, (interrupt, edge))) = machine.serial.and_then(|serial| Some((serial, serial.interrupt?))) else {
        kprintln!("[kernel] the device tree gives the serial port no interrupt: no terminal, and so no init");
        return false;
    };
    let Some(line) = arch::interrupt_controller().wired(interrupt, edge) else {
        kprintln!("[kernel] the serial port's interrupt {interrupt} is not one the controller has: no terminal, and so no init");
        return false;
    };
    let registers = MemoryObject::device(serial.registers.start, serial.registers.size, Flags::NO_CACHE | Flags::WRITE_THROUGH);
    kprintln!(
        "[kernel] serial port at {:#x}, interrupt {interrupt} ({}): handed to init, for a driver",
        serial.registers.start,
        if edge { "edge" } else { "level" }
    );

    let (from_kernel, to_init) = ipc::boot_channel();
    // The screen first, described as the PC's is: init cannot tell
    // which kind of machine drew it.
    if let Some((description, memory)) = screen {
        let mut message = b"framebuffer".to_vec();
        message.extend_from_slice(&description.to_bytes());
        match ipc::kernel_send(&to_init, &message, alloc::vec![(Object::Memory(alloc::sync::Arc::new(memory)), Rights::ALL)]) {
            Ok(()) => kprintln!("framebuffer: {}x{}, handed to init", description.width, description.height),
            Err(error) => kprintln!("framebuffer: could not hand it to init: {error:?}"),
        }
    }
    // Every device found, the same way (K75): init picks the drivers -
    // but the network card the kernel keeps for debugging (K225,
    // k225-rest-1), which is never a driver's.
    let devices: alloc::vec::Vec<_> = devices
        .into_iter()
        .filter(|(info, _)| {
            let kept = netcons_kept(info.registers);
            if kept {
                kprintln!("[virtio] {:#x}: kept by the kernel for debugging over the network, not handed to init", info.registers);
            }
            !kept
        })
        .collect();
    // Every device found, the same way (K75): init picks the drivers.
    let found = devices.len();
    let mut handed = 0;
    for (info, device) in devices {
        let mut message = b"mmio".to_vec();
        message.extend_from_slice(&info.to_bytes());
        match ipc::kernel_send(&to_init, &message, alloc::vec![(Object::Device(device), Rights::ALL)]) {
            Ok(()) => handed += 1,
            Err(error) => kprintln!("[virtio] {:#x}: could not hand it to init: {error:?}", info.registers),
        }
    }
    kprintln!("[virtio] {handed} of {found} devices handed to init, each with a handle to ask for its registers, interrupt and DMA memory");
    if machine.pci.is_some() {
        // The screen here is ramfb's, in memory: no function shows it.
        devices::offer(&to_init, None);
        // Every function has its domain: translation on (K221).
        if iommu::enable() {
            kprintln!("[iommu] translation on: each device reaches only the memory given to it");
        }
    }
    // The tree's other nodes and the platform handle (platform-dev-1),
    // once the BARs are known.
    platform_devices::offer(&to_init);
    // The command line (K133's menu on AArch64), as the PC's kernel
    // gives it: init reads "recovery" from it.
    if let Some(line) = machine.command_line.get() {
        let mut message = b"cmdline".to_vec();
        // A token's value hidden: init has no use for it, and passes the
        // line on (k225-rest-2's third review).
        message.extend_from_slice(alloc::format!("{}", kernel64::netdebug::masked(line)).as_bytes());
        if let Err(error) = ipc::kernel_send(&to_init, &message, alloc::vec![]) {
            kprintln!("[kernel] the command line could not be handed to init: {error:?}");
        }
    }
    // The disk booted from (K78) and its volume (usb-volid-1), as the
    // PC's kernel gives them.
    if let Some(record) = boot_record {
        let mut message = b"bootdisk".to_vec();
        message.extend_from_slice(&record);
        if let Err(error) = ipc::kernel_send(&to_init, &message, alloc::vec![]) {
            kprintln!("[kernel] the boot disk could not be handed to init: {error:?}");
        }
    }
    #[cfg(target_arch = "aarch64")]
    power::offer(&to_init, machine.firmware_call);
    #[cfg(any(target_arch = "riscv64", target_arch = "riscv32"))]
    power::offer(&to_init);
    #[cfg(target_arch = "arm")]
    power::offer(&to_init, machine.firmware_call);
    logtap::offer(&to_init);
    tracing::offer(&to_init);
    // The clock's line for programs to read (spawn-fast-1).
    timepage::init();
    ipc::offer_linker(&to_init);
    ipc::offer_jit(&to_init);
    // The clean-pages handle (clean-pager-1): the file services' alone.
    ipc::offer_clean_pages(&to_init);
    ipc::offer_cpu_power(&to_init);
    drop(to_init); // what was sent stays readable; the kernel keeps nothing

    // keeper's (K147): init's handles, which it hands each init it
    // starts - the launcher with the right to do that.
    let handles = alloc::vec![
        (Object::Launcher, Rights(abi::rights::DUPLICATE | abi::rights::TRANSFER)),
        (Object::Interrupt(line.hold().expect("a new line has room for a holder")), Rights::ALL),
        (Object::Memory(alloc::sync::Arc::new(registers)), Rights::ALL),
        (from_kernel, Rights(abi::rights::RECEIVE)),
        // With POWER (K157), which ALL leaves out: init passes it on
        // only in "system.power", the power service's.
        (Object::System, Rights(abi::rights::ALL | abi::rights::POWER)),
    ];
    alarms::start();
    // ARM's SBSA generic watchdog, if the tree has one (k223-arm-1).
    #[cfg(target_arch = "aarch64")]
    arch::watchdog::find(machine);
    // Every CPU is up and the clock runs: from now, a CPU that hangs is
    // found, and the hardware watchdog is fed (K223).
    watchdog::start();
    // The test of K223 on AArch64 (k223-arm-1, `fault-hang`): a CPU other
    // than 0 hangs at its next tick, its interrupts off - found by CPU
    // 0's beat, where it was told by the dump's pseudo-NMI; or, with
    // `fault-hang-all`, every CPU at once - found by the timer's
    // pseudo-NMI. There is no reset on `virt`: the machine stays stopped.
    #[cfg(all(target_arch = "aarch64", feature = "fault-hang"))]
    watchdog::hang_soon();
    // A system process (K45): never stopped by job control, and the
    // one that may start init as one.
    let (keeper, _) = process::spawn_system("keeper", programs::KEEPER, handles).expect("starting keeper");
    process::set_essential(&keeper);
    true
}

/// The screen's size. The PC's loader picks the same, so that both
/// machines show the same console.
#[cfg(any(target_arch = "aarch64", target_arch = "riscv64", target_arch = "riscv32"))]
const SCREEN: (u32, u32) = (1024, 768);

/// The fw_cfg file `name` (K255: "etc/acpi/tables"), read whole a byte
/// at a time through the data register; None if there is no fw_cfg
/// device, no such file, or it is larger than 1 MiB.
#[cfg(target_arch = "aarch64")]
fn fwcfg_file(tree: &kernel64::devicetree::Tree, name: &str) -> Option<alloc::vec::Vec<u8>> {
    use kernel64::fwcfg;
    let registers = tree.compatible("qemu,fw-cfg-mmio")?.reg().next()?;
    if registers.size < fwcfg::DMA_ADDRESS + 8 {
        return None;
    }
    let base = mm::map_mmio(registers.start, registers.size);
    // SAFETY: the selector register, within the mapping just made.
    let select = |selector: u16| unsafe { ((base + fwcfg::SELECTOR) as *mut u16).write_volatile(selector.to_be()) };
    // SAFETY: the data register, within the mapping.
    let byte = || unsafe { ((base + fwcfg::DATA) as *const u8).read_volatile() };
    select(fwcfg::FILE_DIR);
    let mut directory = alloc::vec::Vec::new();
    directory.extend((0..4).map(|_| byte()));
    let count = u32::from_be_bytes([directory[0], directory[1], directory[2], directory[3]]).min(1024) as usize;
    directory.extend((0..count * fwcfg::DIR_ENTRY).map(|_| byte()));
    let (selector, size) = fwcfg::find(&directory, name)?;
    if size > 1 << 20 {
        return None;
    }
    select(selector);
    Some((0..size).map(|_| byte()).collect())
}

/// A screen, if QEMU was asked for one (`-device ramfb`): memory for
/// its pixels, and QEMU told where it is (kernel64::fwcfg says how).
/// None, and a line saying why, if there is no fw_cfg device, no
/// "etc/ramfb" in it, or no memory. AArch64's and RISC-V's `virt` both
/// have the fw_cfg device (`qemu,fw-cfg-mmio`) and take `-device ramfb`.
#[cfg(any(target_arch = "aarch64", target_arch = "riscv64", target_arch = "riscv32"))]
pub(crate) fn ramfb(tree: &kernel64::devicetree::Tree) -> Option<(abi::FramebufferInfo, memory_object::MemoryObject)> {
    use core::sync::atomic::{fence, Ordering};
    use kernel64::fwcfg;
    use kernel64::memory::addr::{phys_to_virt, PhysAddr};
    use memory_object::MemoryObject;

    let registers = tree.compatible("qemu,fw-cfg-mmio")?.reg().next()?;
    if registers.size < fwcfg::DMA_ADDRESS + 8 {
        kprintln!("[screen] the fw_cfg device at {:#x} is too small to be one", registers.start);
        return None;
    }
    let base = mm::map_mmio(registers.start, registers.size);
    // The three closures reach registers of the fw_cfg device, mapped as
    // device memory just above; volatile, because each access is an
    // instruction to the device.
    // SAFETY: the selector register, within the mapping.
    let select = |selector: u16| unsafe { ((base + fwcfg::SELECTOR) as *mut u16).write_volatile(selector.to_be()) };
    // SAFETY: the data register, within the mapping.
    let byte = || unsafe { ((base + fwcfg::DATA) as *const u8).read_volatile() };
    // SAFETY: the two halves of the DMA address register, within the mapping.
    let dma = |half: u64, value: u32| unsafe { ((base + fwcfg::DMA_ADDRESS + half) as *mut u32).write_volatile(value.to_be()) };

    // The directory: a count, then an entry per file. Read whole (it is
    // a few kilobytes), with a limit on what a broken count can ask.
    select(fwcfg::FILE_DIR);
    let mut directory = alloc::vec::Vec::new();
    directory.extend((0..4).map(|_| byte()));
    let count = u32::from_be_bytes([directory[0], directory[1], directory[2], directory[3]]).min(1024) as usize;
    directory.extend((0..count * fwcfg::DIR_ENTRY).map(|_| byte()));
    let Some((selector, size)) = fwcfg::find(&directory, "etc/ramfb") else {
        kprintln!("[screen] none: QEMU has no ramfb device (fw_cfg lists {count} files)");
        return None;
    };
    if size as usize != fwcfg::RAMFB_CONFIG {
        kprintln!("[screen] etc/ramfb is {size} bytes, not the {} it should be: not used", fwcfg::RAMFB_CONFIG);
        return None;
    }

    let (width, height) = SCREEN;
    let stride = width * 4;
    let page_size = kernel64::memory::addr::PAGE_SIZE;
    let pages = (u64::from(stride) * u64::from(height)).div_ceil(page_size);
    let Some((pixels, physical)) = MemoryObject::contiguous(pages) else {
        kprintln!("[screen] no {} KiB of contiguous memory for the pixels", pages * page_size / 1024);
        return None;
    };
    // The request and the description it carries, in one page of its
    // own: QEMU reads both by their physical addresses.
    let (page, page_physical) = MemoryObject::contiguous(1)?;
    let config = fwcfg::ramfb_config(physical, width, height, stride);
    let request = fwcfg::dma_write(selector, config.len() as u32, page_physical + 64);
    let window = phys_to_virt(PhysAddr::new(page_physical)).as_mut_ptr::<u8>();
    // SAFETY: the fresh page, through the direct map, ours alone.
    unsafe {
        window.add(64).copy_from_nonoverlapping(config.as_ptr(), config.len());
        window.copy_from_nonoverlapping(request.as_ptr(), request.len());
    }
    // Everything in memory before the device is told where to look.
    fence(Ordering::SeqCst);
    dma(0, (page_physical >> 32) as u32);
    dma(4, page_physical as u32);
    fence(Ordering::SeqCst);
    // QEMU does it at once; the wait is for a device that does not.
    let done = (0..1_000_000).find_map(|_| {
        // SAFETY: the request's first field, in the page above.
        let control = u32::from_be(unsafe { (window as *const u32).read_volatile() });
        fwcfg::dma_done(control)
    });
    match done {
        Some(Ok(())) => drop(page),
        Some(Err(())) => {
            kprintln!("[screen] fw_cfg refused the ramfb description");
            return None;
        }
        None => {
            // The device may still read the request, and write its
            // answer into it, later: the page must never be reused.
            core::mem::forget(page);
            kprintln!("[screen] fw_cfg did not finish writing the ramfb description");
            return None;
        }
    }
    kprintln!("[screen] ramfb: {width}x{height}, 32 bits a pixel, {} KiB at {physical:#x}", pages * page_size / 1024);
    let description = abi::FramebufferInfo {
        width,
        height,
        pitch: stride,
        bpp: 32,
        red_size: 8,
        red_shift: 16,
        green_size: 8,
        green_shift: 8,
        blue_size: 8,
        blue_shift: 0,
    };
    Some((description, pixels))
}

/// Prints what the device tree said about the machine.
#[cfg(target_arch = "aarch64")]
fn report_machine(address: u64, tree: &kernel64::devicetree::Tree, machine: &kernel64::devicetree::Machine) {
    use kernel64::devicetree::{FirmwareCall, Machine};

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
    // As the PC's kernel says it (the boot menu's test looks for it), a
    // token's value hidden (k225-rest-2's third review).
    if let Some(line) = machine.command_line.get() {
        kprintln!("  command line   {}", kernel64::netdebug::masked(line));
        say_if_cut(line);
        options(line);
    }
    for range in machine.memory() {
        kprintln!(
            "[tree] memory      {:#x} - {:#x} ({} MiB)",
            range.start,
            range.start + range.size,
            range.size / (1024 * 1024)
        );
    }
    if machine.memory_count > Machine::MEMORY_MAX {
        kprintln!("[tree]             and {} more ranges, not kept", machine.memory_count - Machine::MEMORY_MAX);
    }
    for range in tree.reserved() {
        kprintln!("[tree] reserved    {:#x} - {:#x}", range.start, range.start + range.size);
    }
    kprintln!("[tree] cpus        {}, with ids {:x?}", machine.cpu_count, machine.cpus());
    match machine.serial {
        Some(serial) => {
            kprintln!(
                "[tree] serial      PL011 at {:#x}, {}",
                serial.registers.start,
                if serial.chosen { "named as the console" } else { "the first one found" }
            );
            match serial.clock_hz {
                Some(clock) => kprintln!("[tree]             its clock runs at {clock} Hz"),
                None => kprintln!("[tree]             its clock is not given"),
            }
        }
        None => kprintln!("[tree] serial      none that this kernel knows"),
    }
    match machine.interrupt_controller {
        Some(gic) => kprintln!(
            "[tree] interrupts  GIC version {}: shared part at {:#x}, per-CPU part at {:#x}",
            gic.version,
            gic.distributor.start,
            gic.per_cpu.start
        ),
        None => kprintln!("[tree] interrupts  no controller that this kernel knows"),
    }
    match machine.timer_interrupts {
        [Some(secure), Some(physical), Some(virtual_), Some(hypervisor)] => kprintln!(
            "[tree] timer       interrupts {secure} (secure), {physical} (physical), {virtual_} (virtual), {hypervisor} (hypervisor)"
        ),
        _ => kprintln!("[tree] timer       not described"),
    }
    match machine.firmware_call {
        Some(FirmwareCall::Hvc) => kprintln!("[tree] firmware    called with hvc"),
        Some(FirmwareCall::Smc) => kprintln!("[tree] firmware    called with smc"),
        None => kprintln!("[tree] firmware    no way to call it described"),
    }
}

/// Only in a `big-image` build: the kernel carries 1 MiB it does not
/// need (BALLAST_BYTES says why that much), which puts its end past 6 MiB - far past the 3 MiB wall the BIOS
/// loader had until K130 (it staged the whole file at 3 MiB, and the
/// segments had to fit below). If the loader read all of it to the right
/// place, every byte is what the build made. (256 KiB from entry
/// 122 until K130, to stay under that wall.)
#[cfg(all(target_arch = "x86_64", feature = "big-image"))]
fn check_big_image() {
    static BALLAST: &[u8] = &BALLAST_BYTES;
    // `black_box`: the compiler must read the bytes from memory when
    // the kernel runs, not work the answer out while compiling.
    let ballast = core::hint::black_box(BALLAST);
    let wrong = ballast
        .iter()
        .enumerate()
        .filter(|&(i, &byte)| byte != ((i as u32).wrapping_mul(2_654_435_761) >> 13) as u8)
        .count();
    let start = arch::mmu::kernel_physical(ballast.as_ptr() as u64);
    let end = start + ballast.len() as u64;
    let image_end = arch::mmu::kernel_physical(mm::kernel_layout().data.end);
    kprintln!();
    if wrong == 0 && image_end > 0x30_0000 {
        kprintln!(
            "[test] big image: the kernel ends at {image_end:#x}, above 3 MiB; {} KiB of it at {start:#x}-{end:#x} is byte for byte what was built",
            ballast.len() / 1024
        );
    } else {
        kprintln!("[test] FAILED - big image: ends at {image_end:#x}, {wrong} of {} bytes wrong", ballast.len());
    }
}

#[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
/// Reads the MADT, or - with no usable ACPI - assumes the standard PC
/// layout: one CPU, the local APIC and one I/O APIC at their
/// architectural default addresses, no overrides. Through `memory`:
/// the direct map on x86_64; on i686 also tables above low memory
/// (boot_i686.rs, k175-5b-1).
pub(crate) fn read_madt(memory: &impl kernel64::acpi::PhysicalMemory, rsdp: u64) -> Madt {
    let found = match Acpi::new(memory, rsdp) {
        Ok(acpi) => {
            let mut names = String::new();
            for signature in acpi.signatures(memory) {
                names.push_str(core::str::from_utf8(&signature).unwrap_or("????"));
                names.push(' ');
            }
            kprintln!("[acpi] revision {}, OEM {:?}, tables: {names}", acpi.revision,
                core::str::from_utf8(&acpi.oem).unwrap_or("?").trim_end());
            acpi.find(memory, b"APIC").and_then(|table| Madt::parse(&table))
        }
        Err(error) => Err(error),
    };
    found.unwrap_or_else(|error| {
        kprintln!("[acpi] no usable MADT ({error}) - assuming the standard PC layout");
        Madt {
            local_apic_address: 0xFEE0_0000,
            has_legacy_pics: true,
            io_apics: alloc::vec![IoApic { id: 0, address: 0xFEC0_0000, gsi_base: 0 }],
            ..Madt::default()
        }
    })
}

/// The firmware's random bytes in the device tree's `/chosen`
/// (boot-rng-1: `rng-seed`, `kaslr-seed`, the AArch64 UEFI loader's
/// `taaj,rng-seed`), copied into a seed for the generator, then zeroed
/// in the tree, as Linux does - so that they are in the key and nowhere
/// else (the tree's memory is kept for the life of the system).
///
/// Called while the tree is reached through the boot's low mapping
/// (writable: normal memory, as the image's), after the last read of
/// the tree made from it and before `mm::init`: the zeroing writes
/// through a pointer of its own, and every reference to the tree made
/// before is dead by then. The tree is read again afterwards, through
/// the direct map, and finds zeroes in those properties.
#[cfg(any(target_arch = "aarch64", target_arch = "riscv64", target_arch = "riscv32", target_arch = "arm", target_arch = "loongarch64"))]
pub(crate) fn take_tree_seed(device_tree: u64) -> kernel64::bootseed::Seed {
    use kernel64::memory::addr::{phys_to_virt, PhysAddr};
    let mut seed = kernel64::bootseed::Seed::new();
    let Some(blob) = arch::device_tree(device_tree) else { return seed };
    let places = match kernel64::devicetree::Tree::new(blob) {
        Ok(tree) => kernel64::bootseed::from_tree(&tree, blob, &mut seed),
        Err(_) => return seed,
    };
    // The tree and `blob` are read no more from here.
    let base = phys_to_virt(PhysAddr::new(device_tree)).as_mut_ptr::<u8>();
    for (at, length) in places.into_iter().flatten() {
        for n in at..at + length {
            // SAFETY: inside the blob (`from_tree` hands back only ranges
            // within it), which the low mapping maps writable; no live
            // reference reads these bytes (above).
            unsafe { base.add(n).write_volatile(0) };
        }
    }
    seed
}

/// Starts the kernel's clock (clock.rs) from the real-time clock's
/// reading, if there was one, and says what the date is. `seed` is the
/// firmware's random bytes (boot-rng-1), for the generator; zeroed once
/// stirred in.
fn start_clock(rtc: Option<u64>, name: &str, seed: &mut kernel64::bootseed::Seed) {
    clock::start(rtc);
    let (bytes, sources) = seed.taken();
    let (instruction, from_cpu, timings) = random::init(rtc.unwrap_or(0), seed);
    match (bytes, sources) {
        (0, _) => kprintln!("[random] no random bytes from the firmware"),
        (bytes, 1) => kprintln!("[random] {bytes} random bytes from the firmware"),
        (bytes, sources) => kprintln!("[random] {bytes} random bytes from the firmware, from {sources} sources"),
    }
    match from_cpu {
        0 => kprintln!("[random] seeded from {timings} timings (no random instruction on this CPU)"),
        n => kprintln!("[random] seeded from {n} numbers from {instruction} and {timings} timings"),
    }
    match rtc {
        Some(seconds) => {
            kprintln!("[clock] {} says {} UTC; time is counted from here at {} Hz", name, kernel64::rtc::Date::from_unix_seconds(seconds), arch::clock_hz())
        }
        None => kprintln!("[clock] no date from {name}: the time of day is the time since boot, from 1970"),
    }
}

/// The interrupt controller and the timer the kernel uses, by the names
/// `arch::irq` gives them (K165).
fn report_irq() {
    kprintln!("[irq] the interrupt controller: {}; the timer: {}", arch::interrupt_controller().name(), arch::timer().name());
}

#[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
pub(crate) fn report_platform(p: &arch::platform::Report) {
    kprintln!("[irq] local APIC id {}; legacy PICs remapped and masked", p.cpu_apic_id);
    for &(id, address, gsi_base, inputs) in &p.io_apics {
        kprintln!("[irq] I/O APIC {id} at {address:#x}: GSIs {gsi_base}-{}", gsi_base + inputs - 1);
    }
    // tsc-1: which source, and what the PIT measured beside it (in ppm
    // from the rate believed), so every boot log shows how far apart
    // they are.
    let source = match p.measured {
        Some((bus, tsc)) => alloc::format!(
            "{}; the PIT measured {} and {} Hz ({:+} ppm)",
            p.source.describe(),
            bus,
            tsc,
            kernel64::tscrate::ppm(tsc, p.tsc_hz)
        ),
        None => String::from(p.source.describe()),
    };
    // kvmclock's scale is everybody's only when KVM says the TSC is
    // stable on every vCPU (tsc-2): said, so a log shows which it was.
    let source = match p.source {
        kernel64::tscrate::Source::KvmClock if !arch::platform::kvmclock_stable() => source + " (KVM did not mark the TSC stable)",
        _ => source,
    };
    // tsc-3: how many PIT windows were taken, how many came clean (the
    // vCPU not stopped at their start or end), and how far apart the
    // kept ones were.
    // night-c2: and when a length had no clean window - a host too busy
    // to leave the vCPU alone for 5 or 25 ms, 8 times over - that the
    // PIT's figure above is rough (check-boot.sh reads the words).
    let (taken, short, long, spread, rough, agreed) = arch::platform::pit_windows();
    let rough = if rough { ", none clean: the PIT's rate is rough" } else { "" };
    // small-libc-clock-1: whether the rate came from windows another of
    // their length agreed with, and how closely (check-boot.sh reads it).
    let agreed = match agreed {
        Some(ppm) => alloc::format!(", agreeing to {ppm} ppm"),
        None => String::from(", none agreeing"),
    };
    let source = if taken == 0 {
        // K259: a quick boot believed the stated rate, the PIT not read.
        alloc::format!("{source}; the PIT not read (selftest=quick: the stated rate believed, the bus clock timed by the TSC)")
    } else {
        alloc::format!("{source}; PIT windows kept {short}+{long} of {taken}+{taken}, spread {spread} ppm{agreed}{rough}")
    };
    kprintln!(
        "[irq] APIC timer at {} Hz (bus clock {} MHz), TSC {} Hz: {source}",
        p.timer_hz,
        p.bus_hz / 1_000_000,
        p.tsc_hz
    );
    report_irq();
    match p.keyboard_gsi {
        Some(gsi) => kprintln!("[irq] PS/2 keyboard on GSI {gsi}"),
        None => kprintln!("[irq] no PS/2 keyboard"),
    }
    match p.mouse_gsi {
        Some(gsi) => kprintln!("[irq] PS/2 mouse on GSI {gsi}, sharing the keyboard's vector"),
        None => kprintln!("[irq] no PS/2 mouse"),
    }
    if let Some(gsi) = p.serial_gsi {
        kprintln!("[irq] COM1 on GSI {gsi}: programs' output written as its transmitter asks (K22)");
    }
}

/// A line as long as a loader passes may have lost its last words
/// (k225-rest-2's third review): said, so a missing option is not a
/// mystery.
fn say_if_cut(line: &str) {
    if kernel64::netdebug::maybe_cut(line) {
        kprintln!("  (the command line is {} bytes, as many as a loader passes: it may have been cut, and the words after lost)", line.len());
    }
}

/// The kernel's own options on its command line; the rest is init's.
/// Read before the first self-test and the first program.
fn options(line: &str) {
    // Interrupt remapping off (K27), to tell whether it is why an
    // interrupt does not arrive.
    #[cfg(target_arch = "x86_64")]
    if line.split_ascii_whitespace().any(|word| word == "intremap=off") {
        iommu::intremap_off();
    }
    // A CPU switched off and on under load (k256-offline-1's test).
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    if line.split_ascii_whitespace().any(|word| word == "cpuoff=cycle") {
        cpuoff::ask();
        kprintln!("  cpuoff=cycle: CPU 1 is switched off and started again three times once its devices' interrupts flow (K256)");
    }
    #[cfg(target_arch = "x86_64")]
    if line.split_ascii_whitespace().any(|word| word == "cpuoff=sleep") {
        cpuoff::ask_sleep();
        kprintln!("  cpuoff=sleep: CPU 1 is switched off before the next suspend to RAM, and started again after it (K256)");
    }
    if line.split_ascii_whitespace().any(|word| word == "aslr=off") {
        process::set_aslr(false);
        kprintln!("  ASLR off: programs where they were linked, stacks and memory where they always were");
    }
    if line.split_ascii_whitespace().any(|word| word == "crashrec=write") {
        efi::ask_test_write();
        kprintln!("  crashrec=write: a test crash record is written with SetVariable once memory is up (K224)");
    }
    // The NMI watchdog off (nmi-watchdog-1): for counters that misbehave,
    // or a profiler that wants counter 0.
    if line.split_ascii_whitespace().any(|word| word == "nmi_watchdog=0") {
        watchdog::nmi_off();
        kprintln!("  nmi_watchdog=0: no performance-counter NMI watches for a hang of every CPU at once (K223)");
    }
    // Pseudo-NMIs off (k223-arm-1): AArch64 masks interrupts by PSTATE.I
    // again, as on a GICv2 - for a GIC whose priorities misbehave. The
    // NMI watchdog, the stop and the dump then reach no CPU stuck with
    // its interrupts off.
    #[cfg(target_arch = "aarch64")]
    if line.split_ascii_whitespace().any(|word| word == "pseudo_nmi=0") {
        arch::pnmi::turn_off();
        kprintln!("  pseudo_nmi=0: interrupts masked by PSTATE.I; no NMI reaches a CPU with its interrupts off (K223)");
    }
    if line.split_ascii_whitespace().any(|word| word == "selftest=quick") {
        selftest::set_quick();
        kprintln!("  self-tests: the quick ones only (selftest=quick, K259)");
    }
    // The APICs' mode (sched-14, sched-27, K252): the x2APIC is the
    // default where the CPU has one; `apic=xapic` is the way back for a
    // PC whose x2APIC misbehaves, `apic=x2apic` overrides the DMAR's
    // opt-out. Read before the interrupts are set up.
    #[cfg(target_arch = "x86_64")]
    for word in line.split_ascii_whitespace() {
        match word {
            "apic=x2apic" => arch::platform::ask_for_apic_mode(true),
            "apic=xapic" => arch::platform::ask_for_apic_mode(false),
            // Idle CPUs' poll before the halt (K252, k252-wake-1).
            "idlepoll=on" => threads::ask_for_halt_poll(true),
            "idlepoll=off" => threads::ask_for_halt_poll(false),
            // The switch's FS and GS bases by FSGSBASE (K252, k252-rest-1).
            "fsgsbase=off" => arch::context::ask_for_fsgsbase(false),
            "fsgsbase=on" => arch::context::ask_for_fsgsbase(true),
            // PCIDs (K71), on where the CPU has them unless asked not
            // (K252, k252-rest-1).
            "pcid=off" => arch::mmu::ask_for_pcids(false),
            "pcid=on" => arch::mmu::ask_for_pcids(true),
            _ => {}
        }
    }
}

/// The end of booting: the boot thread's work is done, so it exits and
/// leaves the CPU to the threads it started - and to the idle thread.
pub(crate) fn idle() -> ! {
    kprintln!();
    kprintln!("[kernel] boot done; running: {}", threads::names().join(", "));
    kprintln!("[kernel] idle - the services take it from here");
    threads::exit()
}

#[cfg(target_arch = "x86_64")]
/// Starts `init`, the first process, and gives it everything a user
/// space needs to build itself:
///
///   1  the launcher: the right to start programs
///   2  the keyboard's interrupt line
///   3  I/O port 0x60
///   4  I/O port 0x64
///   5  a channel from the kernel, carrying one message per device it
///      found: for now, "framebuffer" - its description, and a handle to
///      its memory
///   6  the system handle: the right to look at memory and processes
///
/// From here on init decides what runs and who may touch what; the
/// kernel enforces it. The kernel itself no longer draws on the screen.
fn start_init(info: &BootInfo) {
    use ipc::Object;
    use kernel64::cap::Rights;
    use kernel64::paging::Flags;
    use memory_object::MemoryObject;

    let (devices, to_init) = ipc::boot_channel();
    if let Some(fb) = info.framebuffer() {
        let description = abi::FramebufferInfo {
            width: fb.width,
            height: fb.height,
            pitch: fb.pitch,
            bpp: fb.bpp,
            red_size: fb.red_size,
            red_shift: fb.red_shift,
            green_size: fb.green_size,
            green_shift: fb.green_shift,
            blue_size: fb.blue_size,
            blue_shift: fb.blue_shift,
        };
        // Device memory, never cached: write-combining on the PC (PAT
        // entry 1, `arch::x86_64::mmu::PAT_KERNEL`), so a screen's worth
        // of pixels goes out in bursts; AArch64's normal uncached memory.
        let size = u64::from(fb.pitch) * u64::from(fb.height);
        let memory = MemoryObject::device(fb.address, size, Flags::WRITE_THROUGH);
        let mut message = b"framebuffer".to_vec();
        message.extend_from_slice(&description.to_bytes());
        ipc::kernel_send(&to_init, &message, alloc::vec![(Object::Memory(alloc::sync::Arc::new(memory)), Rights::ALL)])
            .expect("a new channel has room");
        kprintln!("framebuffer: {}x{}, handed to init", fb.width, fb.height);
    } else {
        kprintln!("framebuffer: none");
    }
    // The command line the loader was given (K133's menu, K132's
    // "slot=a"): init reads it - "recovery", and which kernel this is,
    // to mark it good. Sent before the devices, while the channel has
    // room; cut to what init reads.
    if let Some(line) = info.command_line() {
        let mut message = b"cmdline".to_vec();
        // A token's value hidden: init has no use for it, and passes the
        // line on (k225-rest-2's third review).
        let line = alloc::format!("{}", kernel64::netdebug::masked(line));
        message.extend_from_slice(&line.as_bytes()[..line.len().min(abi::COMMAND_LINE_MAX)]);
        ipc::kernel_send(&to_init, &message, alloc::vec![]).expect("a new channel has room");
    }
    // The disk booted from, as written on it (K78): init hands it to the
    // USB stick driver, which serves the stick bearing it as the
    // system's disk - not the first stick found.
    // And its TaajFS volume id (usb-volid-1), after the disk's 18 bytes.
    if let Some(record) = kernel64::bootinfo::boot_record(info.boot_disk(), info.boot_volume()) {
        let mut message = b"bootdisk".to_vec();
        message.extend_from_slice(&record);
        ipc::kernel_send(&to_init, &message, alloc::vec![]).expect("a new channel has room");
    }
    // The ECAM, for the functions' extended configuration space (ACS,
    // ddk-2): read before the scan maps it.
    arch::pci::find_ecam(info.acpi_rsdp);
    // The devices ACPI names as the kernel's, before the BARs are sized:
    // a BAR over one is not believed (ddk-2, the design review's B3).
    platform_devices::note_pc(info.acpi_rsdp, info.framebuffer().map(|fb| fb.address..fb.address.saturating_add(u64::from(fb.pitch) * u64::from(fb.height))));
    devices::offer(&to_init, info.framebuffer().map(|fb| fb.address));
    // Every function has its domain: translation on (K27). From here a
    // device reaches its own DMA memory, as init asks for it, and what
    // its driver maps for it (K80) - nothing else.
    if iommu::enable() {
        kprintln!("[iommu] translation on: each device reaches only the memory given to it");
    }
    power::offer(&to_init, info.acpi_rsdp);
    // The TPM, if ACPI's TPM2 says one is at the PC's place (tpmd-1).
    tpm::offer(&to_init, info.acpi_rsdp);
    // The platform handle (platform-dev-1), after every fact it checks
    // against - the BARs, the TPM, the firmware's runtime regions, the
    // devices ACPI names and the console's framebuffer - is known.
    let runtime = efi::regions();
    platform_devices::note_firmware(&runtime);
    if runtime.len() >= efi::REGIONS_MAX {
        platform_devices::note_cut("the firmware's runtime regions were cut short");
    }
    platform_devices::offer(&to_init);
    logtap::offer(&to_init);
    tracing::offer(&to_init);
    // The clock's line for programs to read (spawn-fast-1).
    timepage::init();
    ipc::offer_linker(&to_init);
    ipc::offer_jit(&to_init);
    // The clean-pages handle (clean-pager-1): the file services' alone.
    ipc::offer_clean_pages(&to_init);
    ipc::offer_cpu_power(&to_init);
    drop(to_init); // what was sent stays readable; the kernel keeps nothing

    // keeper's (K147): init's handles, which it hands each init it
    // starts - the launcher with the right to do that.
    let handles = alloc::vec![
        (Object::Launcher, Rights(abi::rights::DUPLICATE | abi::rights::TRANSFER)),
        (Object::Interrupt(interrupts::KEYBOARD.hold().expect("the keyboard's line, held once")), Rights::ALL),
        (Object::IoPorts(0x60..0x61), Rights::ALL),
        (Object::IoPorts(0x64..0x65), Rights::ALL),
        (devices, Rights(abi::rights::RECEIVE)),
        // With POWER (K157), which ALL leaves out: init passes it on
        // only in "system.power", the power service's.
        (Object::System, Rights(abi::rights::ALL | abi::rights::POWER)),
    ];
    alarms::start();
    // Every CPU is up and the clock runs: from now, a CPU that hangs is
    // found, and the hardware watchdog is fed (K223).
    watchdog::start();
    // In the fault-init test, "init" is a program that says hello and
    // ends, started as the first process - to see what the kernel does
    // when that one ends.
    let (first, _) = if cfg!(feature = "fault-init") {
        process::spawn("init", programs::HELLO, handles)
    } else {
        // A system process (K45): never stopped by job control, and
        // the one that may start init as one.
        process::spawn_system("keeper", programs::KEEPER, handles)
    }
    .expect("starting the first process");
    process::set_essential(&first);
}

#[cfg(all(target_arch = "x86_64", feature = "fault-tests"))]
fn run_fault_test() {
    use arch::fault_tests as test;
    kprintln!();
    if cfg!(feature = "fault-init") {
        kprintln!("[test] init is a program that ends: the kernel must stop, and say so");
        return; // it runs once this thread lets it
    }
    if cfg!(feature = "fault-panic") {
        // The first boot panics (and resets); the next one finds the
        // crash record, and goes on as usual - init, logd, the shell.
        if logtap::found_last_boot() {
            kprintln!("[test] the boot before this one left its last words: going on as usual");
            return;
        }
        panic!("a deliberate panic, for the crash record (fault-panic)");
    }
    #[cfg(all(target_arch = "x86_64", feature = "fault-ud"))]
    {
        // A CPU exception the kernel cannot survive (K224): its last
        // words reach the firmware's variable from halt_forever, as a
        // panic's do; the next boot finds them and goes on.
        if logtap::found_last_boot() {
            kprintln!("[test] the boot before this one left its last words: going on as usual");
            return;
        }
        kprintln!("[test] an invalid opcode in the kernel...");
        arch::fault_tests::invalid_opcode();
        kprintln!("[test] FAILED: the fault did not happen");
    }
    if cfg!(feature = "fault-hang") {
        // The first boot hangs a CPU (not 0: the one that is never idle,
        // and finds it) at its next tick; the watchdog writes where each
        // CPU was and the TCO resets the machine. The next boot finds the
        // record and goes on (K223).
        if logtap::found_last_boot() {
            kprintln!("[test] the boot before this one left its last words: going on as usual");
            return;
        }
        #[cfg(feature = "fault-hang")]
        watchdog::hang_soon();
        return;
    }
    if cfg!(feature = "fault-double") {
        kprintln!("[test] forcing a double fault...");
        test::double_fault();
    }
    if cfg!(feature = "fault-rodata") {
        kprintln!("[test] writing to read-only data...");
        test::write_rodata();
    }
    if cfg!(feature = "fault-smep") {
        kprintln!("[test] running a program's page (SMEP)...");
        test::execute_user();
    }
    if cfg!(feature = "fault-smap") {
        kprintln!("[test] reading a program's page (SMAP)...");
        let value = test::read_user();
        kprintln!("[test] FAILED: read {value:#x} from a program's page");
    }
    if cfg!(feature = "fault-nx") {
        kprintln!("[test] executing data...");
        test::execute_data();
    }
    if cfg!(feature = "fault-stack") {
        kprintln!("[test] overflowing the boot stack...");
        let depth = test::overflow_stack(0);
        kprintln!("[test] FAILED: recursion returned {depth}");
    }
    if cfg!(feature = "fault-thread-stack") {
        kprintln!("[test] overflowing a thread's stack...");
        let id = threads::spawn("overflow", || {
            let depth = test::overflow_stack(0);
            kprintln!("[test] FAILED: recursion returned {depth}");
        });
        threads::join(id);
    }
    if cfg!(feature = "fault-page") {
        kprintln!("[test] forcing a page fault...");
        let value = test::page_fault();
        kprintln!("[test] FAILED: read {value:#x} from unmapped memory");
    }
    kprintln!("[test] FAILED: the fault did not happen");
}

#[cfg(target_arch = "x86_64")]
/// Prints everything the bootloader told us.
fn report(info: &BootInfo) {
    kprintln!();
    kprintln!("boot info:");
    kprintln!("  loader         {} ({})", info.loader_name(), info.boot_method_name());
    kprintln!("  kernel         {:#x} bytes at physical {:#x}, virtual {:#x}", info.kernel_size, info.kernel_physical, info.kernel_virtual);
    // (No heap yet: two lines, not one built.)
    match arch::mmu::image_moved() {
        0 => {}
        moved => kprintln!("                 moved {} MiB up from where it is linked (K135)", moved >> 20),
    }
    match arch::mmu::image_slide() {
        0 => {}
        slide => kprintln!("                 running {} MiB up from its linked addresses (K135)", slide >> 20),
    }

    match (info.ramdisk_address, info.ramdisk_size) {
        (0, _) => kprintln!("  ramdisk        none"),
        (address, size) => kprintln!("  ramdisk        {size:#x} bytes at {address:#x}"),
    }
    match info.acpi_rsdp {
        0 => kprintln!("  ACPI RSDP      not found"),
        rsdp => kprintln!("  ACPI RSDP      {rsdp:#x}"),
    }
    if info.device_tree != 0 {
        kprintln!("  device tree    {:#x}", info.device_tree);
    }
    // A token's value hidden (k225-rest-2's third review).
    if let Some(line) = info.command_line() {
        kprintln!("  command line   {}", kernel64::netdebug::masked(line));
        say_if_cut(line);
        options(line);
    }
    if let Some(disk) = info.boot_disk() {
        kprintln!("  boot disk      {disk}");
    }
    if let Some(id) = info.boot_volume() {
        kprintln!("  boot volume    {}", kernel64::bootinfo::VolumeId(id));
    }
    if let Some(fb) = info.framebuffer() {
        kprintln!(
            "  framebuffer    {}x{}, {} bpp, pitch {}, at {:#x}",
            fb.width,
            fb.height,
            fb.bpp,
            fb.pitch,
            fb.address
        );
    }

    let regions = info.memory_map();
    let mut usable: u64 = 0;
    kprintln!("  memory map     {} regions:", regions.len());
    for region in regions {
        kprintln!(
            "    {:#014x} - {:#014x}  {:>10} KiB  {}",
            region.base,
            region.base + region.length,
            region.length / 1024,
            region.kind_name()
        );
        if region.is_usable() {
            usable += region.length;
        }
    }
    kprintln!("  usable memory  {} MiB", usable / (1024 * 1024));
}

/// What happens on a bug the kernel cannot recover from: say so, loudly,
/// and stop. `PanicInfo` formats as the location plus the message.
#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    arch::stop_other_cpus();
    // SAFETY: halting right after; whoever held the console never resumes.
    unsafe { console::break_lock() };
    kprintln!();
    kprintln!("*** KERNEL PANIC: {info}");
    backtrace::report(None, None, arch::frame_pointer());
    // The last words, also into the firmware's variable (K224): kept
    // through a power cut, for the next boot's loader to hand over.
    logtap::to_firmware();
    // With gdb attached (K198): stopped for it, here, to look around.
    #[cfg(all(target_arch = "x86_64", feature = "gdb-stub"))]
    if arch::gdb::attached() {
        kprintln!("[gdb] the kernel panicked: stopped for gdb");
        // SAFETY: a breakpoint: the exception handler takes it to gdb.
        unsafe { core::arch::asm!("int3") };
    }
    #[cfg(all(target_arch = "aarch64", feature = "gdb-stub"))]
    if arch::gdb::attached() {
        kprintln!("[gdb] the kernel panicked: stopped for gdb");
        // The stub's own `brk` (k225-rest-2): gdb's to see.
        arch::gdb::stop();
    }
    // The crash-record test (K188): the machine is reset, so that the
    // next boot - in the same memory - finds these last words.
    #[cfg(all(target_arch = "x86_64", feature = "fault-panic"))]
    {
        kprintln!("[test] resetting, for the next boot to find the crash record");
        console::drain();
        // SAFETY: the PC's reset control register (0xCF9, "full reset");
        // nothing runs after it.
        unsafe { core::arch::asm!("out dx, al", in("dx") 0xCF9u16, in("al") 0x06u8, options(nomem, nostack)) };
    }
    arch::halt_forever()
}

/// For the `big-image` feature (check_big_image): megabytes of ballast
/// that cannot be compressed away or mistaken for zeroes, and that the
/// kernel can check byte by byte once it runs - byte `i` is
/// `(i * 2654435761) >> 13` in 32 bits, the rule check_big_image checks.
/// 1 MiB: the kernel itself ends past 5 MiB now, well past the 3 MiB the
/// BIOS loader used to stage the whole file at (K130), so the ballast need
/// only make it bigger - and must keep it below 8 MiB, where OVMF keeps
/// memory of its own and the UEFI loader cannot place it. It was 4 MiB,
/// then 3: K117 (text shaping, 370 KB) took the end to 0x825800, and the
/// memory lane's K71 and K92 to 0x861ad8, each past 8 MiB.
///
/// Worked out by the compiler. Until buildrs-1 the build script wrote it
/// to a file the kernel included; a build script is gone because cargo
/// hashes the builder's `rustc -vV` host line into its crate's hashes
/// (TheTaaJ's buildrs-1 journal entry). `i * 2654435761` in 32 bits is
/// kept as a running sum: a million steps of constant evaluation with no
/// call in them (not even `bytes.len()`). With `wrapping_mul` and `len`
/// (calls each step) rustc said "constant evaluation is taking a long
/// time" - an error without `allow(long_running_const_eval)`, a warning
/// with it; the bytes are the same (measured).
///
/// A `const`, not a `static`: `&BALLAST_BYTES` in BALLAST is then an
/// unnamed constant, as `include_bytes!`'s was, and the kernel the same
/// code as with the build script's file (a named static made rustc lay
/// out the crate's code otherwise: measured).
#[cfg(all(target_arch = "x86_64", feature = "big-image"))]
const BALLAST_BYTES: [u8; 1024 * 1024] = {
    let mut bytes = [0u8; 1024 * 1024];
    let mut i = 0;
    let mut product: u64 = 0; // i * 2654435761, in 32 bits
    while i < 1024 * 1024 {
        bytes[i] = (product >> 13) as u8;
        product = (product + 2_654_435_761) & 0xffff_ffff;
        i += 1;
    }
    bytes
};

// The linker scripts (.cargo/config.toml gives the linker the CPU's: -T),
// read here so that they are in the kernel's dep-info and cargo links it
// again when one changes - the build script's rerun-if-changed until
// buildrs-1. Constants nothing uses: none of their bytes are in the kernel.
#[cfg(target_arch = "x86_64")]
const _: &[u8] = include_bytes!("../linker.ld");
#[cfg(target_arch = "aarch64")]
const _: &[u8] = include_bytes!("../linker-aarch64.ld");
#[cfg(target_arch = "riscv64")]
const _: &[u8] = include_bytes!("../linker-riscv64.ld");
#[cfg(target_arch = "riscv32")]
const _: &[u8] = include_bytes!("../linker-riscv32.ld");
#[cfg(target_arch = "loongarch64")]
const _: &[u8] = include_bytes!("../linker-loongarch64.ld");
#[cfg(target_arch = "mips64")]
const _: &[u8] = include_bytes!("../linker-mips64el.ld");
#[cfg(target_arch = "sparc64")]
const _: &[u8] = include_bytes!("../linker-sparc64.ld");
#[cfg(target_arch = "x86")]
const _: &[u8] = include_bytes!("../linker-i686.ld");
#[cfg(target_arch = "s390x")]
const _: &[u8] = include_bytes!("../linker-s390x.ld");
#[cfg(target_arch = "powerpc64")]
const _: &[u8] = include_bytes!("../linker-powerpc64le.ld");
#[cfg(target_arch = "arm")]
const _: &[u8] = include_bytes!("../linker-armv7.ld");
