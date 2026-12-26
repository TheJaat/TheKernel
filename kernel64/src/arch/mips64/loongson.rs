//! QEMU's `loongson3-virt` (k173-8): the board's devices as the kernel
//! drives them - its LEFI tables, the LIOINTC (device interrupts, on
//! IP2), the IPI registers (other CPUs' interrupts on IP6, and their
//! mailboxes), the Goldfish clock, the power register.
//! kernel64::mips64::loongson has the numbers and the host tests.
//!
//! The kernel is the same image on both boards: `choose`, at the first
//! line of `kernel_main`, says which by QEMU's arguments, and the board's
//! code is picked from there (`on`).
//!
//! Every register here is reached uncached through xkphys
//! (UNCACHED_PHYSICAL): no TLB entry, from the first instruction, on
//! every CPU - and the LIOINTC and the mailboxes lie past the 512 MiB
//! ckseg1 reaches.

use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};

use kernel64::mips64::loongson::{self as board, ipi, liointc, Lefi};
use kernel64::mips64::{UNCACHED_PHYSICAL, UNCACHED_WINDOW};
use kernel64::smp::MAX_CPUS;
use kernel64::sync::SpinLock;

static ON: AtomicBool = AtomicBool::new(false);

/// Whether the kernel runs on loongson3-virt (else Malta).
pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// Decides the board from what QEMU passed the first CPU (entry.rs): a0
/// and a2. Once, first thing.
pub fn choose(a0: u64, a2: u64) -> bool {
    let loongson = board::is_board(a0, a2);
    ON.store(loongson, Ordering::Relaxed);
    loongson
}

/// A device register's address, uncached.
fn at(physical: u64) -> u64 {
    UNCACHED_PHYSICAL | physical
}

fn read32(physical: u64) -> u32 {
    // SAFETY: a device register of the board, through uncached xkphys.
    unsafe { (at(physical) as *const u32).read_volatile() }
}

fn write32(physical: u64, value: u32) {
    // SAFETY: as `read32`; the kernel is the registers' only user.
    unsafe { (at(physical) as *mut u32).write_volatile(value) };
}

/// The LEFI tables, read once at boot (`lefi`).
static LEFI: SpinLock<Option<Lefi>> = SpinLock::new(None);

/// The tables QEMU left in the boot ROM, read (through ckseg1: the ROM
/// is below 512 MiB). None if they cannot be read.
pub fn lefi() -> Option<Lefi> {
    let mut kept = LEFI.lock();
    if kept.is_none() {
        // SAFETY: the boot ROM's 64 KiB of parameters, read-only memory
        // QEMU filled; nothing writes it.
        let bytes = unsafe { core::slice::from_raw_parts((UNCACHED_WINDOW + board::BOOT_PARAMS) as *const u8, board::BOOT_PARAMS_SIZE) };
        *kept = board::parse(bytes);
    }
    *kept
}

/// argv[1], the command line (`-append`): the second 32-bit ckseg0
/// pointer of the table at a1, to a string ending in a NUL.
pub fn command_line(table: u64) -> Option<&'static str> {
    let table = kernel64::mips64::boot_pointer(table as u32)?;
    // SAFETY: the argument table QEMU wrote at 0x0FF0_0000, in the low
    // memory LEFI leaves out of the usable RAM.
    let word = unsafe { ((table + 4) as *const u32).read_volatile() };
    let start = kernel64::mips64::boot_pointer(word)?;
    // SAFETY: the string, there too; read up to its NUL or the limit.
    let bytes = unsafe { core::slice::from_raw_parts(start as *const u8, abi::COMMAND_LINE_MAX) };
    let length = bytes.iter().position(|&b| b == 0)?;
    core::str::from_utf8(&bytes[..length]).ok()
}

// ---- the clock and the power register --------------------------------------

/// The Goldfish clock now, in nanoseconds since 1970.
pub fn nanoseconds() -> u64 {
    let low = read32(board::RTC);
    let high = read32(board::RTC + 4);
    board::nanoseconds(low, high)
}

/// Whole seconds since 1970, for `start_clock`; None if the clock says 0.
pub fn seconds() -> Option<u64> {
    let now = nanoseconds();
    (now != 0).then_some(now / 1_000_000_000)
}

/// Count's rate, measured against the clock: 50 ms of it. 0 if the
/// clock does not move.
pub fn count_rate(count: impl Fn() -> u32) -> u64 {
    const SPAN: u64 = 50_000_000;
    let were_enabled = super::disable_interrupts();
    let begun = nanoseconds();
    let start = count();
    let mut counted = 0u64;
    let mut last = start;
    let mut spins = 0u64;
    let mut now = begun;
    while now.wrapping_sub(begun) < SPAN && spins < 100_000_000 {
        let value = count();
        counted += u64::from(value.wrapping_sub(last));
        last = value;
        now = nanoseconds();
        spins += 1;
    }
    super::restore_interrupts(were_enabled);
    let passed = now.wrapping_sub(begun);
    if passed < SPAN {
        return 0;
    }
    board::count_hz(counted, passed)
}

/// Switches the board off, or resets it: QEMU's power register.
pub fn power(reset: bool) {
    let value = if reset { board::POWER_RESET } else { board::POWER_OFF };
    // SAFETY: the power register, a byte.
    unsafe { (at(board::PM_CONTROL) as *mut u8).write_volatile(value) };
}

// ---- the LIOINTC -------------------------------------------------------------

/// Every input disabled, and each routed to the boot CPU's IP2 (core 0:
/// the boot CPU is the first QEMU wires). Device interrupts are taken on
/// the boot CPU only, as Malta's all are.
pub fn liointc_init() {
    write32(liointc::REGISTERS + liointc::DISABLE, u32::MAX);
    for line in 0..liointc::LINES as u64 {
        // SAFETY: the input's route byte (the LIOINTC takes bytes there).
        unsafe { (at(liointc::REGISTERS + liointc::ROUTE + line) as *mut u8).write_volatile(liointc::route(0, 0)) };
    }
}

/// Lets input `line` through (`on`) or holds it.
pub fn liointc_set(line: u32, on: bool) {
    if line < liointc::LINES {
        write32(liointc::REGISTERS + if on { liointc::ENABLE } else { liointc::DISABLE }, 1 << line);
    }
}

/// The lowest input asking, now disabled until its driver waits again
/// (`liointc_set`): the inputs are levels, held until the device is
/// answered.
pub fn liointc_next() -> Option<u32> {
    let line = liointc::next(read32(liointc::REGISTERS + liointc::core_status(0)))?;
    liointc_set(line, false);
    Some(line)
}

/// The inputs enabled now, for a report.
pub fn liointc_enabled() -> u32 {
    read32(liointc::REGISTERS + liointc::ENABLED)
}

// ---- the IPI registers ---------------------------------------------------------

/// Each CPU's EBase.CPUNum, by the kernel's number for it.
static NUMBERS: [AtomicU32; MAX_CPUS] = [const { AtomicU32::new(0) }; MAX_CPUS];
/// The CPUs the board has (LEFI), for the registers' layout.
static CPUS: AtomicU32 = AtomicU32::new(1);
/// Whose interrupt the registers raise (`ipi::Layout`): 0 by core, 1
/// QEMU's reversed order.
static LAYOUT: AtomicU8 = AtomicU8::new(0);
/// IPIs taken, for the report.
pub static TAKEN: AtomicU64 = AtomicU64::new(0);

fn layout() -> ipi::Layout {
    if LAYOUT.load(Ordering::Relaxed) == 0 { ipi::Layout::ByCore } else { ipi::Layout::Reversed }
}

/// EBase.CPUNum of this CPU.
pub fn cpunum() -> u32 {
    let ebase: u64;
    // SAFETY: reads a register.
    unsafe { asm!(".set push", ".set noat", "mfc0 {}, $15, 1", ".set pop", out(reg) ebase, options(nomem, nostack, preserves_flags)) };
    (ebase & 0x3FF) as u32
}

fn cause() -> u64 {
    let value: u64;
    // SAFETY: reads a register.
    unsafe { asm!(".set push", ".set noat", "mfc0 {}, $13", ".set pop", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value
}

/// The registers whose status interrupts the CPU with CPUNum `number`.
fn interrupt_registers(number: u32) -> u64 {
    ipi::interrupt_registers(layout(), number, CPUS.load(Ordering::Relaxed))
}

/// Finds which registers interrupt this - the boot - CPU, by trying:
/// a status bit set in each candidate, and Cause.IP6 read (pending even
/// with interrupts off). Then the layout holds for every CPU. Returns
/// the layout found, or None if neither raised IP6.
///
/// # Safety
/// Once, on the boot CPU, interrupts masked, before any other CPU is
/// started (the wrong candidate is another CPU's, which then waits in
/// the boot ROM with its interrupts off).
pub unsafe fn ipi_find_layout(cpus: u32) -> Option<ipi::Layout> {
    let number = cpunum();
    // The count is LEFI's (at most MOST_CPUS: `parse`); a boot CPU whose
    // number is not below it would make QEMU's layout's register number
    // `cpus - 1 - number` underflow (ports-64-jit-1, from review).
    if number >= cpus.max(1) {
        kprintln!("[smp] this CPU's CPUNum {number} is not among LEFI's {cpus} CPU(s): the tables are not believed");
        return None;
    }
    CPUS.store(cpus.max(1), Ordering::Relaxed);
    NUMBERS[0].store(number, Ordering::Relaxed);
    for (n, candidate) in [ipi::Layout::ByCore, ipi::Layout::Reversed].into_iter().enumerate() {
        let registers = ipi::interrupt_registers(candidate, number, cpus.max(1));
        // Clear first - a bit left from the boot ROM would raise IP6
        // whichever candidate it is - then the writes seen by the
        // controller (read back, `sync`) before Cause is read.
        write32(registers + ipi::CLEAR, ipi::ALL);
        write32(registers + ipi::ENABLE, ipi::ALL);
        write32(registers + ipi::SET, ipi::WAKE);
        let _ = read32(registers + ipi::STATUS);
        // SAFETY: a barrier only.
        unsafe { asm!("sync", options(nostack, preserves_flags)) };
        let raised = cause() & (kernel64::mips64::interrupt::IPI << 8) != 0;
        write32(registers + ipi::CLEAR, ipi::ALL);
        if raised {
            LAYOUT.store(n as u8, Ordering::Relaxed);
            return Some(candidate);
        }
        write32(registers + ipi::ENABLE, 0);
    }
    None
}

/// Notes CPU `cpu`'s EBase.CPUNum (the boot CPU's is noted by
/// `ipi_find_layout`).
pub fn set_number(cpu: usize, number: u32) {
    NUMBERS[cpu].store(number, Ordering::Relaxed);
}

pub fn number_of(cpu: usize) -> u32 {
    NUMBERS[cpu].load(Ordering::Relaxed)
}

/// This CPU's IPIs enabled, every bit; checks that a bit set in its own
/// registers raises its IP6 (as `ipi_find_layout` did for the first).
/// False if it does not.
pub fn ipi_init_here() -> bool {
    let registers = interrupt_registers(cpunum());
    write32(registers + ipi::CLEAR, ipi::ALL);
    write32(registers + ipi::ENABLE, ipi::ALL);
    write32(registers + ipi::SET, ipi::WAKE);
    let _ = read32(registers + ipi::STATUS);
    // SAFETY: a barrier only.
    unsafe { asm!("sync", options(nostack, preserves_flags)) };
    let raised = cause() & (kernel64::mips64::interrupt::IPI << 8) != 0;
    write32(registers + ipi::CLEAR, ipi::ALL);
    raised
}

/// Interrupts CPU `cpu` (the kernel's number) with `bits`.
pub fn ipi_send(cpu: usize, bits: u32) {
    write32(interrupt_registers(number_of(cpu)) + ipi::SET, bits);
}

/// What this CPU has been sent, cleared.
pub fn ipi_take() -> u32 {
    let registers = interrupt_registers(cpunum());
    let bits = read32(registers + ipi::STATUS);
    if bits != 0 {
        write32(registers + ipi::CLEAR, bits);
        TAKEN.fetch_add(1, Ordering::Relaxed);
    }
    bits
}

/// Sends the CPU with EBase.CPUNum `number`, waiting in the boot ROM, to
/// `entry` with stack `stack` and a1 = `argument`: its mailbox, the entry
/// last - a 64-bit store the ROM's `ld` sees whole (QEMU holds its lock
/// over both halves of either).
pub fn start_cpu(number: u32, entry: u64, stack: u64, argument: u64) {
    let mailbox = ipi::registers(number);
    // SAFETY: the mailbox words of a CPU that waits on them.
    unsafe {
        (at(mailbox + ipi::ARGUMENT) as *mut u64).write_volatile(argument);
        (at(mailbox + ipi::GP) as *mut u64).write_volatile(0);
        (at(mailbox + ipi::STACK) as *mut u64).write_volatile(stack);
        asm!("sync", options(nostack, preserves_flags));
        (at(mailbox + ipi::ENTRY) as *mut u64).write_volatile(entry);
    }
}
