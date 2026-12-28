//! The kernel's start on i686 (K175): `kernel_main`, called by
//! arch/x86/entry.rs with what the multiboot loader left in eax and ebx,
//! paging on (the boot tables: the first GiB at 0 and at 0x8000_0000).
//!
//! k175-5a: the console, the CPU's tables (GDT, TSS, IDT) and a
//! breakpoint's round trip, what paging the entry turned on, and what the
//! loader says about memory. k175-5b-1, the same early kernel the PC
//! runs up to its scheduler, as LoongArch's boot does it: the memory
//! manager from the multiboot map (the kernel's own PAE tables, the
//! frame allocator over low memory, the heap) and its self-tests; ACPI's
//! tables found where the BIOS leaves them; the 8259s masked, the local
//! APIC and I/O APIC set up from the MADT, the TSC timed by the PIT, the
//! APIC timer ticking; the clock; threads, the idle loop halting.
//! k175-5b-2: programs - the checks every machine runs (user mode, ctls
//! for the C library's thread-locals, IPC, files, kill), then keeper and
//! init, with COM1 as the terminal (`start_init`): the services and the
//! shell. With `noinit` on the command line the machine is switched off
//! after the checks instead, through the FADT's PM1 registers; with
//! `stay`, the boot thread ends and the idle thread keeps the CPU.
//! k175-7: the PCI functions handed to init (`devices::offer`, as on
//! x86_64: the disk, the network card), and the power service's ACPI
//! controls (`power::offer`); the other CPUs (arch/x86/smp.rs: a 32-bit
//! trampoline through a page below 1 MiB, kept out of the allocator
//! here), and the checks of several CPUs (`selftest::smp`).

use core::arch::asm;
use core::cell::RefCell;
use core::ops::Range;
use core::sync::atomic::{AtomicU32, Ordering};

use kernel64::acpi::{self, Acpi, Fadt, PhysicalMemory};
use kernel64::bootinfo::{MemoryRegion, MEMORY_BAD, MEMORY_RESERVED};
use kernel64::i686::multiboot::{self, Info};
use kernel64::i686::{early, power, KERNEL_LINK, KERNEL_WINDOW, LOAD_ADDRESS};
use kernel64::memory::windows::W32;

use crate::{arch, clock, interrupts, logtap, mm, selftest, threads};

const MIB: u64 = 1 << 20;
/// The most map entries kept (QEMU gives 6 or 7, a real PC some dozens).
const MAP_MAX: usize = 64;
/// The command line's bytes kept, NUL and all.
const LINE_MAX: usize = 256;

/// What the loader said, copied out of its structures before the memory
/// manager may hand their frames out.
struct Loader {
    regions: [MemoryRegion; MAP_MAX],
    count: usize,
    /// The loader's structures, kept out of the allocator: the
    /// information, the map, the command line.
    taken: [Range<u64>; 3],
    line: [u8; LINE_MAX],
}

impl Loader {
    fn command_line(&self) -> &str {
        let end = self.line.iter().position(|&b| b == 0).unwrap_or(LINE_MAX);
        core::str::from_utf8(&self.line[..end]).unwrap_or("")
    }
}

#[no_mangle]
pub extern "C" fn kernel_main(magic: u32, info: u32) -> ! {
    arch::init_early_console();
    // From here on, a CPU fault is a message rather than a reset - and
    // FS is the boot CPU's block (k175-7), which the console's locks may
    // ask for, so before the first line.
    arch::init_cpu();

    kprintln!();
    kprintln!("Hello from TheTaaJ!");
    kprintln!("32-bit kernel on i686, kernel_main at {:p}", kernel_main as *const ());
    kprintln!("[cpu] GDT, TSS and IDT loaded");
    arch::breakpoint();
    kprintln!("[cpu] resumed after the breakpoint - exceptions round-trip");

    report_paging();

    kprintln!();
    if magic != multiboot::BOOTLOADER_MAGIC || magic != arch::multiboot_magic() || info != arch::multiboot_info() {
        kprintln!("[boot] not a multiboot loader: eax was {magic:#x} (not {:#x}), ebx {info:#x}", multiboot::BOOTLOADER_MAGIC);
        kprintln!("[boot] no memory map to start the memory manager from: switching off");
        power_off()
    }
    let Some(loader) = read_loader(info) else {
        kprintln!("[boot] no usable memory map: switching off");
        power_off()
    };

    // Memory: the kernel's own tables, the frames of low memory, the
    // heap. The first MiB kept out whole, as on x86_64 (k175-7): the
    // real-mode interrupt table and the BIOS's data (whose word at 0x40E
    // says where the EBDA is: the RSDP is looked for there after), and
    // the page the other CPUs start in, picked first - not page 0, not
    // the loader's structures.
    kprintln!();
    let [a, b, c] = loader.taken.clone();
    let regions = &loader.regions[..loader.count];
    mm::pick_low_page(regions, &[0..0x1000, a.clone(), b.clone(), c.clone()]);
    mm::init(&mm::BootMemory { regions, taken: [0..MIB, a, b, c], also_mapped: [0..0, 0..0] });

    logtap::start();
    selftest::run();
    arch::mmu::selftest();

    // ACPI: where the BIOS left the RSDP; the MADT for the interrupt
    // controllers, the FADT for switching off.
    kprintln!();
    let firmware = Firmware::new();
    let rsdp = find_rsdp();
    match rsdp {
        Some(address) => kprintln!("[acpi] RSDP at {address:#x}"),
        None => kprintln!("[acpi] no RSDP in the EBDA or the BIOS's area"),
    }
    let madt = crate::read_madt(&firmware, rsdp.unwrap_or(0));
    let cpus = madt.processors.iter().filter(|p| p.enabled).count();
    kprintln!("[acpi] {cpus} CPU(s), APIC ids {:?}", madt.processors.iter().filter(|p| p.enabled).map(|p| p.apic_id).collect::<alloc::vec::Vec<_>>());
    read_fadt(&firmware, rsdp);

    // Interrupts: the PICs off, the APICs from the MADT, the timer.
    // SAFETY: once, on the boot CPU, interrupts still disabled, memory up.
    let platform = unsafe { arch::platform::init(&madt, interrupts::HZ) };
    crate::report_platform(&platform);
    crate::start_clock(arch::cmos::seconds(), "the CMOS clock", &mut kernel64::bootseed::Seed::new());
    arch::enable_interrupts();
    selftest::timer();
    arch::selftest_interrupts();

    // Reclaim's recency (reclaim-recency-1): x86 sets A itself.
    kprintln!("{}", kernel64::memory::clock::set_recency(true));
    // The other CPUs (k175-7), one after another.
    kprintln!();
    // SAFETY: once, on the boot CPU, after platform::init; no process yet.
    unsafe { arch::smp::start(&madt) };
    arch::spec::init(None);

    // Threads: this code becomes thread 1, "boot"; thread 0 idles.
    kprintln!();
    threads::init();
    selftest::threads();
    arch::smp::release();
    selftest::smp();
    selftest::wakeups();
    idle_a_second();
    // i686-test's panic boot (k175-7): the panic path with every CPU
    // running - the others stopped by their NMI, the backtrace walked
    // through ebp's 4-byte records.
    if loader.command_line().split(' ').any(|word| word == "panic") {
        panic_on_purpose();
    }

    // The first programs (k175-5b-2): user mode's checks, the same as
    // every CPU's (`programs::USER_CHECK`); IPC, files and kill, as
    // RISC-V's boot runs them.
    kprintln!();
    selftest::user();
    selftest::ipc();
    selftest::files();
    selftest::kill();
    // High memory with programs in it (k175-8): i686-test's memory
    // boots, with 3 and 8 GiB.
    // `hmem`: as many as fit; `hmem=N`: N at most.
    if let Some(word) = loader.command_line().split(' ').find(|word| *word == "hmem" || word.starts_with("hmem=")) {
        selftest::high_memory_programs(word.strip_prefix("hmem=").and_then(|n| n.parse().ok()));
    }

    kprintln!();
    let words = || loader.command_line().split(' ');
    if words().any(|word| word == "noinit") {
        kprintln!("[kernel] i686: the checks done; no init (the command line says noinit)");
        kprintln!("[kernel] switching the machine off");
        power_off()
    }
    if words().any(|word| word == "stay") {
        kprintln!("[kernel] i686: the checks done; `stay`: the boot thread ends, the idle thread keeps the CPU");
        kprintln!("[kernel] boot done; running: {}", threads::names().join(", "));
        threads::exit()
    }
    // The system (k175-5b-2): keeper and init, as on every machine.
    if !start_init(loader.command_line(), &firmware, rsdp.unwrap_or(0)) {
        kprintln!("[kernel] switching the machine off");
        power_off()
    }
    kprintln!("[kernel] boot done; running: {}", threads::names().join(", "));
    threads::exit()
}

/// The first process (k175-5b-2): keeper, which starts init, with init's
/// handles as on AArch64 and RISC-V - the terminal is the serial port,
/// COM1 (a multiboot loader gives no screen):
///   1  the launcher
///   2  COM1's interrupt line (ISA IRQ 4, the driver's: the kernel
///      writes its log polling, platform.rs)
///   3  COM1's eight ports, 0x3F8-0x3FF
///   4  the channel of devices: the command line, then every PCI
///      function (k175-7: `devices::offer`, as on x86_64 - the disk,
///      the network card, the display), the power service's ACPI
///      controls (`power::offer`, the FADT's ports and the AML), the
///      log, the trace rings, the linker handle and the jit handle
///   5  the system handle
/// False, and a line saying why, if IRQ 4 has no line.
fn start_init(command_line: &str, firmware: &Firmware, rsdp: u64) -> bool {
    use alloc::sync::Arc;
    use alloc::vec;

    use kernel64::cap::Rights;

    use crate::ipc::{self, Object};
    use crate::{alarms, process, programs, tracing, watchdog};

    let Some(line) = arch::platform::wire_isa(4) else {
        kprintln!("[kernel] COM1's IRQ 4 has no line: no terminal, and so no init");
        return false;
    };
    kprintln!("[kernel] COM1 at port 0x3f8, ISA IRQ 4: handed to init, for a driver");
    let (from_kernel, to_init) = ipc::boot_channel();
    if !command_line.is_empty() {
        let mut message = b"cmdline".to_vec();
        message.extend_from_slice(command_line.as_bytes());
        if let Err(error) = ipc::kernel_send(&to_init, &message, vec![]) {
            kprintln!("[kernel] the command line could not be handed to init: {error:?}");
        }
    }
    // Every PCI function (k175-7), as on x86_64: init picks the
    // drivers. No IOMMU on i686, so `enable` only opens the gate for
    // bus mastering. DMA memory is the frame allocator's low memory
    // (below 1.25 GiB; high memory is programs' pages only, k175-8), so
    // every device can reach it.
    // No boot screen's framebuffer to keep bus mastering on for
    // (k221-rest-2's second argument): the multiboot-1 kernel asks for
    // none, and i686 has no screen driver yet.
    crate::devices::offer(&to_init, None);
    if crate::iommu::enable() {
        kprintln!("[iommu] translation on: each device reaches only the memory given to it");
    }
    crate::power::offer(&to_init, rsdp, firmware);
    logtap::offer(&to_init);
    tracing::offer(&to_init);
    ipc::offer_linker(&to_init);
    // The jit handle (jit-1), as on every other machine: init serves it
    // to the programs whose manifest says `uses jit`.
    ipc::offer_jit(&to_init);
    // The clean-pages handle (clean-pager-1): the file services' alone.
    ipc::offer_clean_pages(&to_init);
    drop(to_init); // what was sent stays readable; the kernel keeps nothing

    let handles = vec![
        (Object::Launcher, Rights(abi::rights::DUPLICATE | abi::rights::TRANSFER)),
        (Object::Interrupt(line.hold().expect("a new line has room for a holder")), Rights::ALL),
        (Object::IoPorts(0x3F8..0x400), Rights::ALL),
        (from_kernel, Rights(abi::rights::RECEIVE)),
        (Object::System, Rights(abi::rights::ALL | abi::rights::POWER)),
    ];
    alarms::start();
    watchdog::start();
    let (keeper, _) = process::spawn_system("keeper", programs::KEEPER, handles).expect("starting keeper");
    process::set_essential(&keeper);
    let _ = Arc::clone(&keeper);
    true
}

/// A panic, asked for on the command line: a function of its own, so the
/// backtrace has a caller to name above it (kernel_main).
#[inline(never)]
fn panic_on_purpose() -> ! {
    kprintln!("[kernel] i686: a panic on purpose (the command line says panic)");
    panic!("on purpose, as the command line asked")
}

/// What `_start` turned on, read back from the CPU.
fn report_paging() {
    let (cr0, cr3, cr4): (u32, u32, u32);
    // SAFETY: reading control registers has no side effects.
    unsafe {
        asm!("mov {}, cr0", out(reg) cr0, options(nomem, nostack, preserves_flags));
        asm!("mov {}, cr3", out(reg) cr3, options(nomem, nostack, preserves_flags));
        asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
    }
    assert!(cr4 & early::CR4_PAE != 0, "PAE is off: CR4 {cr4:#x}");
    assert!(cr0 & (early::CR0_PG | early::CR0_WP) == early::CR0_PG | early::CR0_WP, "paging or write protection is off: CR0 {cr0:#x}");
    kprintln!(
        "[paging] PAE on, root at {cr3:#x}: the first {} MiB at 0 and at {KERNEL_WINDOW:#x}, in 2 MiB pages; NX {}",
        early::REACH / MIB,
        if arch::no_execute() { "on (EFER.NXE)" } else { "off: the CPU has none" }
    );
    kprintln!("[paging] loaded at {LOAD_ADDRESS:#x}, running at {KERNEL_LINK:#x}");
}

/// The bytes at physical `range`, through the boot tables' window - if
/// all of them are in it. Only before `mm::init`.
fn physical(range: Range<u64>) -> Option<&'static [u8]> {
    if range.start > range.end || range.end > early::REACH {
        return None;
    }
    // SAFETY: inside what the boot tables map at the window; the loader's
    // structures there are only read, and nothing writes them before the
    // memory manager starts (whose allocator then keeps them).
    Some(unsafe { core::slice::from_raw_parts((KERNEL_WINDOW + range.start) as *const u8, (range.end - range.start) as usize) })
}

/// A NUL-ended string of the loader's: its bytes up to the NUL, at most
/// `LINE_MAX - 1` of them.
fn string_bytes(address: u32) -> &'static [u8] {
    let address = u64::from(address);
    let Some(bytes) = physical(address..(address + LINE_MAX as u64 - 1).min(early::REACH)) else {
        return b"(out of reach)";
    };
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    &bytes[..end]
}

fn string(address: u32) -> &'static str {
    core::str::from_utf8(string_bytes(address)).unwrap_or("(not UTF-8)")
}

/// The loader's information, reported and copied: the memory map as
/// `MemoryRegion`s (multiboot's types are bootinfo's: 1 usable, 2
/// reserved, 3 ACPI's to reclaim, 4 ACPI's to keep, 5 bad; anything
/// else reserved), and the command line. None without a map.
fn read_loader(address: u32) -> Option<Loader> {
    let start = u64::from(address);
    let Some(bytes) = physical(start..start + multiboot::info::SIZE as u64) else {
        kprintln!("[boot] the loader's information at {address:#x} is out of the boot tables' reach");
        return None;
    };
    let info = Info::parse(bytes.try_into().expect("the information's size"));
    let name = info.loader_name.map_or("(unnamed)", string);
    kprintln!("[boot] multiboot loader {name:?}, information at {address:#x} (flags {:#x})", info.flags);
    let mut loader = Loader {
        regions: [MemoryRegion::new(0, 0, MEMORY_RESERVED); MAP_MAX],
        count: 0,
        taken: [start..start + multiboot::info::SIZE as u64, 0..0, 0..0],
        line: [0; LINE_MAX],
    };
    if let Some(line) = info.command_line {
        let bytes = string_bytes(line);
        loader.line[..bytes.len()].copy_from_slice(bytes);
        loader.taken[2] = u64::from(line)..u64::from(line) + bytes.len() as u64 + 1;
        kprintln!("[boot] command line {:?}", loader.command_line());
    }
    if let Some((lower, upper)) = info.memory {
        kprintln!("[boot] memory: {lower} KiB below 1 MiB, {} MiB above", upper / 1024);
    }
    let Some((map, length)) = info.map else {
        kprintln!("[boot] no memory map: the loader gave only the two sizes");
        return None;
    };
    let map_range = u64::from(map)..u64::from(map) + u64::from(length);
    let Some(bytes) = physical(map_range.clone()) else {
        kprintln!("[boot] the memory map at {map:#x} is out of the boot tables' reach");
        return None;
    };
    loader.taken[1] = map_range;
    let (mut usable, mut kept) = (0u64, 0u64);
    for region in multiboot::regions(bytes) {
        let range = region.base..region.base.saturating_add(region.length);
        kprintln!(
            "[boot]   {:#012x} - {:#012x}  {}",
            range.start,
            range.end,
            if region.usable() { "usable" } else { "reserved" }
        );
        if region.usable() {
            usable += region.length;
            kept += W32.low_part(range).map_or(0, |low| low.end - low.start);
        }
        if loader.count == MAP_MAX {
            kprintln!("[boot] more than {MAP_MAX} map entries: the rest left out");
            break;
        }
        let kind = if (1..=MEMORY_BAD).contains(&region.kind) { region.kind } else { MEMORY_RESERVED };
        loader.regions[loader.count] = MemoryRegion::new(region.base, region.length, kind);
        loader.count += 1;
    }
    let low = W32.low_memory.unwrap_or(0);
    kprintln!(
        "[boot] {} MiB usable; {} MiB of it in low memory (below {} MiB, k175-4), {} MiB above it, high memory (k175-8)",
        usable / MIB,
        kept / MIB,
        low / MIB,
        (usable - kept) / MIB
    );
    Some(loader)
}

/// Physical memory as the ACPI code reads it on i686: the direct map
/// where it reaches, and above low memory (the firmware's tables under
/// 4 GiB on a machine with more than 1.25 GiB: `-m 3G` puts them at
/// 0xBFFE_0000) through mappings of their own in the MMIO window, 64 KiB
/// at a time, kept for the next read. Device-like (uncached) mappings of
/// memory nothing else maps: slower, and only read at boot.
struct Firmware {
    /// (physical chunk, its virtual address), in the order mapped.
    chunks: RefCell<[(u64, u64); Firmware::CHUNKS]>,
    used: core::cell::Cell<usize>,
}

impl Firmware {
    const CHUNK: u64 = 64 * 1024;
    const CHUNKS: usize = 16;

    fn new() -> Firmware {
        Firmware { chunks: RefCell::new([(0, 0); Firmware::CHUNKS]), used: core::cell::Cell::new(0) }
    }

    /// The virtual address of physical `chunk` (a multiple of CHUNK),
    /// mapped now if it was not; None when all the mappings are used.
    fn chunk(&self, chunk: u64) -> Option<u64> {
        let used = self.used.get();
        let mut chunks = self.chunks.borrow_mut();
        if let Some(&(_, virt)) = chunks[..used].iter().find(|&&(physical, _)| physical == chunk) {
            return Some(virt);
        }
        if used == Firmware::CHUNKS {
            return None;
        }
        let virt = mm::map_mmio(chunk, Firmware::CHUNK);
        chunks[used] = (chunk, virt);
        self.used.set(used + 1);
        Some(virt)
    }
}

impl PhysicalMemory for Firmware {
    fn read(&self, address: u64, buffer: &mut [u8]) -> bool {
        if mm::DirectMap.read(address, buffer) {
            return true;
        }
        // Below 4 GiB only: where a 32-bit PC's firmware keeps them.
        let Some(end) = address.checked_add(buffer.len() as u64) else { return false };
        if end > 1 << 32 {
            return false;
        }
        let mut at = address;
        while at < end {
            let chunk = at & !(Firmware::CHUNK - 1);
            let Some(virt) = self.chunk(chunk) else { return false };
            let stop = end.min(chunk + Firmware::CHUNK);
            let into = &mut buffer[(at - address) as usize..(stop - address) as usize];
            // SAFETY: mapped just now or before, CHUNK bytes from `virt`;
            // the buffer is ours.
            unsafe { core::ptr::copy_nonoverlapping((virt + (at - chunk)) as *const u8, into.as_mut_ptr(), into.len()) };
            at = stop;
        }
        true
    }
}

/// The RSDP where a PC's BIOS leaves it (a multiboot-1 loader does not
/// pass it): the EBDA's first KiB, then 0xE0000-0xFFFFF. Both in the
/// first 2 MiB, which the direct map holds.
fn find_rsdp() -> Option<u64> {
    let memory = mm::DirectMap;
    let mut word = [0u8; 2];
    if memory.read(acpi::EBDA_SEGMENT_AT, &mut word) {
        let ebda = u64::from(u16::from_le_bytes(word)) << 4;
        let mut area = [0u8; acpi::EBDA_SEARCHED as usize];
        if ebda != 0 && memory.read(ebda, &mut area) {
            if let Some(found) = acpi::find_rsdp(&area, ebda) {
                return Some(found);
            }
        }
    }
    let mut area = alloc::vec![0u8; (acpi::BIOS_AREA.end - acpi::BIOS_AREA.start) as usize];
    memory.read(acpi::BIOS_AREA.start, &mut area).then(|| acpi::find_rsdp(&area, acpi::BIOS_AREA.start)).flatten()
}

/// The FADT's PM1 control registers, for `power_off`: 0 until read (and
/// if there is none).
static PM1_CONTROL: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];

fn read_fadt(memory: &Firmware, rsdp: Option<u64>) {
    let found = Acpi::new(memory, rsdp.unwrap_or(0)).and_then(|acpi| acpi.find(memory, b"FACP")).and_then(|table| Fadt::parse(&table));
    match found {
        Ok(fadt) => {
            PM1_CONTROL[0].store(u32::from(fadt.pm1a_control), Ordering::Relaxed);
            PM1_CONTROL[1].store(u32::from(fadt.pm1b_control), Ordering::Relaxed);
            kprintln!(
                "[acpi] FADT: PM1a control {:#x}{}, SCI on IRQ {} - switching off by S5 there",
                fadt.pm1a_control,
                if fadt.pm1b_control != 0 { alloc::format!(", PM1b {:#x}", fadt.pm1b_control) } else { alloc::string::String::new() },
                fadt.sci
            );
        }
        Err(error) => kprintln!("[acpi] no usable FADT ({error}): switching off by QEMU's port {:#x}", power::QEMU_PM1A_CONTROL),
    }
}

/// The boot thread asleep for a second: the idle thread has the CPU and
/// halts until each tick. Ticks counted busy against those passed.
fn idle_a_second() {
    let (ticks, busy, at) = (interrupts::ticks(), threads::busy_ticks(), clock::monotonic());
    threads::sleep(interrupts::HZ);
    let (ticks, busy, ms) = (interrupts::ticks() - ticks, threads::busy_ticks() - busy, (clock::monotonic() - at) / 1_000_000);
    // Asleep from inside a tick, woken at the hundredth tick after it:
    // a tick's worth short at most.
    assert!(ms + 1000 / interrupts::HZ >= 1000, "the boot thread slept {ms} ms of the 1000 asked");
    kprintln!("[threads] the boot thread slept {ms} ms: the idle thread halted through {ticks} ticks, {busy} of them busy");
}

/// ACPI's S5 (`kernel64::i686::power`): PM1a's control register and
/// PM1b's as the FADT names them, else QEMU's 0x604; SLP_TYP 0 (QEMU's
/// \_S5) with SLP_EN, the register's other bits kept. On a machine where
/// neither does anything, the CPU stops.
fn power_off() -> ! {
    arch::disable_interrupts();
    let fadt = match PM1_CONTROL[0].load(Ordering::Relaxed) {
        0 => None,
        pm1a => Some((pm1a as u16, PM1_CONTROL[1].load(Ordering::Relaxed) as u16)),
    };
    let (ports, _) = power::ports(fadt);
    for port in ports.into_iter().filter(|&port| port != 0) {
        let now: u16;
        // SAFETY: a PM1 control register (the FADT's, or QEMU's); reading
        // it changes nothing, and writing S5 there is what this is for.
        // Nothing runs after it.
        unsafe {
            asm!("in ax, dx", in("dx") port, out("ax") now, options(nomem, nostack));
            asm!("out dx, ax", in("dx") port, in("ax") acpi::sleep_control(now, power::QEMU_S5), options(nomem, nostack));
        }
    }
    // The machine goes off a little after the write, not at it: QEMU
    // carried on long enough to print half of the line below (k175-5a).
    // So a while (some tens of milliseconds) before it is called a
    // failure.
    for _ in 0..50_000_000u32 {
        core::hint::spin_loop();
    }
    kprintln!("[power] the machine could not be switched off: the CPU stops here");
    arch::halt_forever()
}
