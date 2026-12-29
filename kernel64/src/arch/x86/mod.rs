//! i686 (K175): the 32-bit PC - k175-5a's first slice, k175-5b-1's
//! early kernel, and k175-5b-2's programs.
//!
//! What the kernel asks of a CPU (docs/port-contract.md), as far as it
//! goes: the first instructions after a multiboot-1 loader, with
//! boot-time page tables in PAE format (entry.rs), the kernel's own GDT
//! with a TSS, its I/O permission bitmap, the thread pointer's
//! descriptor and the double fault's TSS (gdt.rs), an IDT whose kernel
//! exceptions say what happened and stop, whose program exceptions are
//! the program's, whose interrupts go to the interrupt controller, and
//! whose vector 0x80 is the system call (idt.rs, with `enter_user`),
//! the console on COM1, the kernel's own page tables (mmu.rs, built by
//! mm.rs), and the context switch with the FP state by FXSAVE and the
//! thread pointer through GS (context.rs). The kernel's half is k175-4's
//! layout (`memory::windows::W32`): 0x8000_0000 up, the image in the
//! direct map.
//!
//! The PC's drivers are x86_64's, by path, where they are nothing but
//! ports, memory-mapped registers and CPUID (k175-5b-1): COM1, PCI's
//! configuration ports, the 8259s (remapped and masked), the PIT (as a
//! ruler), the local APIC and the I/O APICs, the TSC's calibration, the
//! APIC timer one-shot, the CMOS clock - and platform.rs, which sets them
//! up from the MADT and is the first stop of every interrupt, with the
//! controller and timer `arch::irq` asks for.
//!
//! k175-7: the other CPUs (smp.rs, a 32-bit trampoline), each with its
//! own GDT and TSS (gdt.rs) and its own block, found through FS
//! (percpu.rs: `cpu` reads its number there).
//!
//! Not yet, and each one says so where it is reached: the backtrace's
//! walk (`frame_pointer` answers 0).
//!
//! Registers with a meaning of the kernel's choosing: GS holds the
//! running program's thread pointer (k175-6b's contract: a ring-3 data
//! descriptor whose base is the thread pointer, rewritten at every
//! switch); the kernel never uses it. FS holds the CPU's block in the
//! kernel (k175-7), saved, loaded and put back at every entry, as DS
//! and ES are loaded with the kernel's data segment (idt.rs).

/// The local APIC and the I/O APICs: x86_64's (CPUID by core::arch::x86
/// there, the rest registers and MSRs).
#[path = "../x86_64/apic.rs"]
mod apic;
/// The CMOS clock: x86_64's, ports only.
#[path = "../x86_64/cmos.rs"]
pub mod cmos;
pub mod context;
/// `arch::irq`'s controller and timer: x86_64's, over platform.rs.
#[path = "../x86_64/controller.rs"]
mod controller;
pub mod energy;
mod entry;
mod gdt;
mod idt;
pub mod mmu;
mod percpu;
/// PCI configuration through 0xCF8/0xCFC: x86_64's, the same ports in
/// 32-bit mode - the first of the PC's drivers shared by path.
#[path = "../x86_64/pci.rs"]
pub mod pci;
/// The 8259s, remapped and masked: x86_64's.
#[path = "../x86_64/pic.rs"]
mod pic;
/// The PIT as the TSC's ruler: x86_64's.
#[path = "../x86_64/pit.rs"]
mod pit;
/// Interrupt setup from the MADT, the one-shot APIC timer, the first
/// stop of every interrupt: x86_64's (k175-5b-1), all but S3's parking.
#[path = "../x86_64/platform.rs"]
pub mod platform;
pub mod smp;
pub mod spec;
pub mod thermal;
/// The hardware watchdog (K223): none yet - the stubs every port without
/// one shares (the PC's, x86_64's TCO and iTCO, are later). Not
/// aarch64/watchdog.rs, which these were when K175 began: k223-arm-1
/// made that AArch64's real one (its timer, GIC and pseudo-NMIs) and
/// moved the stubs to watchdog_none.rs.
#[path = "../watchdog_none.rs"]
pub mod watchdog;
/// I/O ports: x86_64's `in` and `out`, which are the same instructions
/// in 32-bit mode.
#[path = "../x86_64/port.rs"]
#[allow(dead_code)]
mod port;
/// COM1: x86_64's driver, which is nothing but I/O ports.
#[path = "../x86_64/serial.rs"]
mod serial;

pub use gdt::set_io_bitmap;
pub use entry::{multiboot_magic, multiboot_info, no_execute};

use core::arch::asm;

/// Sets up the earliest output there is: the COM1 serial port.
pub fn init_early_console() {
    serial::init();
}

pub fn console_write(text: &str) {
    serial::write_bytes(text.as_bytes());
}

pub fn console_write_bytes(bytes: &[u8]) {
    serial::write_bytes(bytes);
}

/// Whether the console could take a chunk without waiting (K22): the
/// 16550's transmit FIFO is empty - as on x86_64.
pub fn console_empty() -> bool {
    serial::transmit_empty()
}

pub fn console_room() -> bool {
    console_empty()
}

/// The transmit interrupt on or off (K22): COM1's line is routed by
/// platform.rs, as on x86_64.
pub fn console_transmit_interrupt(on: bool) {
    serial::transmit_interrupt(on);
}

/// From the transmit interrupt: x86_64's filling of the FIFO.
pub fn console_fill(mut next: impl FnMut() -> Option<u8>) -> usize {
    let mut out = [0u8; serial::FIFO_SIZE];
    let (mut n, mut taken) = (0, 0);
    while n + 2 <= serial::FIFO_SIZE {
        let Some(byte) = next() else { break };
        taken += 1;
        if byte == b'\n' {
            out[n] = b'\r';
            n += 1;
        }
        out[n] = byte;
        n += 1;
    }
    serial::fill(&out[..n]);
    taken
}

/// Replaces the loader's descriptor tables (a multiboot loader leaves a
/// GDT the kernel may not rely on, and no IDT) with the kernel's own: a
/// GDT with kernel and user segments and a TSS, and an IDT that catches
/// every CPU exception. FS the boot CPU's block from here (`cpu` reads
/// it): called before anything that may ask which CPU this is.
pub fn init_cpu() {
    // SAFETY: called once, from kernel_main, on the only CPU running,
    // with interrupts disabled (the loader leaves them so).
    unsafe {
        gdt::init();
        idt::init();
        context::enable_fpu();
    }
}

/// Raises `int3`, whose handler says where it came from and returns:
/// the one exception that round-trips in this slice.
pub fn breakpoint() {
    let before = idt::breakpoints();
    // SAFETY: int3 only raises vector 3, whose handler returns.
    unsafe { asm!("int3", options(nomem, nostack)) };
    assert_eq!(idt::breakpoints(), before + 1, "the breakpoint's handler did not run");
}

/// The frame pointer, for a backtrace (k175-7): ebp, which points at
/// the record of two 4-byte words symbols::walk reads on i686 (its
/// `WORD`) - the caller's ebp, then the address to return to.
#[inline(always)]
pub fn frame_pointer() -> u64 {
    let frame: u32;
    // SAFETY: reads a register; touches no memory.
    unsafe { asm!("mov {}, ebp", out(reg) frame, options(nomem, nostack, preserves_flags)) };
    u64::from(frame)
}

/// This CPU's number (k175-7): its block's, read through FS
/// (percpu.rs; GS is the programs' thread pointer, k175-6b's contract).
pub fn cpu() -> usize {
    percpu::index()
}

/// Waits `microseconds` by the TSC, at the rate platform.rs found - as
/// x86_64's (smp.rs's INIT and STARTUP).
pub fn delay_us(microseconds: u64) {
    let cycles = platform::tsc_hz() / 1_000_000 * microseconds;
    let start = tsc();
    while tsc().wrapping_sub(start) < cycles {
        core::hint::spin_loop();
    }
}

/// Whether this CPU accepts interrupts now (EFLAGS.IF).
pub fn interrupts_enabled() -> bool {
    let flags: u32;
    // SAFETY: reading EFLAGS has no side effects.
    unsafe { asm!("pushfd", "pop {}", out(reg) flags, options(nomem, preserves_flags)) };
    flags & (1 << 9) != 0
}

pub fn disable_interrupts() -> bool {
    let were_enabled = interrupts_enabled();
    // SAFETY: cli only changes EFLAGS.IF.
    unsafe { asm!("cli", options(nomem, nostack)) };
    were_enabled
}

pub fn restore_interrupts(were_enabled: bool) {
    if were_enabled {
        enable_interrupts();
    }
}

/// Interrupts on.
pub fn enable_interrupts() {
    // SAFETY: the IDT has an entry for every vector by the time anyone
    // calls this.
    unsafe { asm!("sti", options(nomem, nostack)) };
}

/// Enables interrupts and sleeps until one arrives (`sti` holds them
/// back for one more instruction, so none slips in before `hlt`).
pub fn wait_for_interrupt() {
    // SAFETY: as enable_interrupts; hlt only waits.
    unsafe { asm!("sti", "hlt", options(nomem, nostack)) };
}

/// The idle loop's halt: called with interrupts masked, returning with
/// them still masked - as x86_64's.
pub fn halt_masked() {
    // SAFETY: as wait_for_interrupt; cli again after the wake.
    unsafe { asm!("sti", "hlt", "cli", options(nomem, nostack)) };
}

/// The PC keeps DMA coherent with the caches: nothing to do.
pub fn dma_sync(_virt: u64, _length: u64, _to_device: bool) {}

pub fn interrupt_controller() -> &'static dyn crate::arch::irq::InterruptController {
    &controller::CONTROLLER
}

pub fn timer() -> &'static dyn crate::arch::irq::Timer {
    &controller::TIMER
}

/// The clock and its rate: the TSC, at the rate platform.rs found (the
/// PIT's measure under QEMU's TCG), as on x86_64.
pub fn clock() -> u64 {
    crate::arch::irq::Timer::now(&controller::TIMER)
}

pub fn clock_hz() -> u64 {
    crate::arch::irq::Timer::hz(&controller::TIMER)
}

pub fn timer_wake_by(at: u64) {
    crate::arch::irq::Timer::wake_by(&controller::TIMER, at);
}

pub fn timer_stop_ticks() {
    crate::arch::irq::Timer::stop_ticks(&controller::TIMER);
    crate::watchdog::quiet();
}

pub fn timer_resume_ticks() {
    crate::arch::irq::Timer::resume_ticks(&controller::TIMER);
    crate::watchdog::ticking();
}

/// The time-stamp counter (`rdtsc` is the same in 32-bit mode): the
/// clock, by the name x86_64's drivers call it.
pub fn tsc() -> u64 {
    let (low, high): (u32, u32);
    // SAFETY: rdtsc only reads the counter into edx:eax.
    unsafe { asm!("rdtsc", out("eax") low, out("edx") high, options(nomem, nostack, preserves_flags)) };
    u64::from(high) << 32 | u64::from(low)
}

/// How long until this CPU's timer interrupts, in microseconds
/// (`platform::time_to_timer_us`).
pub fn time_to_timer_us() -> u64 {
    platform::time_to_timer_us()
}

/// CPU `cpu` going offline or back (K256): one CPU, nothing to move.
pub fn cpu_leaving(_cpu: usize) {}

pub fn cpu_back(_cpu: usize) {}

/// No CPU is switched off when offline here (K256), as on LoongArch.
/// `cpu` asked as x86_64's and AArch64's (k256-offline-1's signature).
pub fn can_power_off(_cpu: usize) -> bool {
    false
}

pub fn cpu_quiet() {}

pub fn cpu_unquiet() {}

pub fn power_off() -> kernel64::psci::Refusal {
    kernel64::psci::Refusal::NotSupported
}

pub fn wait_until_off(_cpu: usize) -> Result<kernel64::psci::Power, kernel64::psci::Refusal> {
    Err(kernel64::psci::Refusal::NotSupported)
}

pub fn power_on(_cpu: usize) -> Result<(), kernel64::psci::Refusal> {
    Err(kernel64::psci::Refusal::NotSupported)
}

/// Which of RDSEED and RDRAND this CPU has (CPUID leaf 1's ECX bit 30,
/// leaf 7's EBX bit 18 where leaf 7 exists - qemu32's highest is 4).
fn random_instructions() -> (bool, bool) {
    use core::arch::x86::{__cpuid, __cpuid_count};
    // Leaves 0 and 1 exist on every CPU with PAE; leaf 7 is asked only
    // when leaf 0 says it exists.
    let (highest, leaf1) = (__cpuid(0).eax, __cpuid(1));
    let rdseed = highest >= 7 && __cpuid_count(7, 0).ebx & (1 << 18) != 0;
    (rdseed, leaf1.ecx & (1 << 30) != 0)
}

/// One 32-bit word from RDSEED (or RDRAND without it), ten tries.
fn random_word(rdseed: bool) -> Option<u32> {
    for _ in 0..10 {
        let (value, ok): (u32, u8);
        if rdseed {
            // SAFETY: the CPU said it has RDSEED; it writes the register and CF.
            unsafe { asm!("rdseed {0}", "setc {1}", out(reg) value, out(reg_byte) ok, options(nomem, nostack)) };
        } else {
            // SAFETY: as above, for RDRAND.
            unsafe { asm!("rdrand {0}", "setc {1}", out(reg) value, out(reg_byte) ok, options(nomem, nostack)) };
        }
        if ok != 0 {
            return Some(value);
        }
    }
    None
}

/// RDSEED or RDRAND, as x86_64's - two 32-bit draws for the u64 (the
/// 32-bit forms of the instructions). None on a CPU with neither
/// (qemu32): the generator is seeded from what else it has.
pub fn hardware_random() -> Option<u64> {
    let (rdseed, rdrand) = random_instructions();
    if !rdseed && !rdrand {
        return None;
    }
    Some(u64::from(random_word(rdseed)?) << 32 | u64::from(random_word(rdseed)?))
}

/// The name of the instruction `hardware_random` uses, for the log.
pub fn hardware_random_name() -> &'static str {
    match random_instructions() {
        (true, _) => "RDSEED",
        (false, true) => "RDRAND",
        _ => "none",
    }
}

/// Programs (k175-5b-2): `int 0x80` with the argument block (abi's
/// 32-bit convention, idt.rs), entered by `enter_user`.
pub mod syscall {
    /// How far below the top of its stack a program's stack pointer
    /// starts (k175-6b's convention): as if `_start` had been called with
    /// two u64 arguments - the return address at esp, the two at esp + 4
    /// and esp + 12 - so that esp + 4 is 16-byte aligned, as the i386
    /// psABI has a function's entry. libc's `ENTRY_GAP` is the same.
    pub const ENTRY_STACK_GAP: u64 = 20;

    pub fn set_kernel_stack(top: u64) {
        super::gdt::set_kernel_stack(top);
    }

    /// Drops to ring 3 at `entry` (idt.rs's `enter_user`).
    ///
    /// # Safety
    /// The current address space must map `entry` and the stack for
    /// programs, and `set_kernel_stack` must name this thread's kernel
    /// stack.
    pub unsafe fn enter_user(entry: u64, stack: u64, first: u64, second: u64, step: bool) -> ! {
        // SAFETY: the caller's promise.
        unsafe { super::idt::enter_user(entry, stack, first, second, step) }
    }
}

/// Stops the other CPUs (smp.rs: an NMI each).
pub fn stop_other_cpus() {
    disable_interrupts();
    smp::stop_others();
}

/// Stops this CPU for good.
pub fn halt_forever() -> ! {
    loop {
        // SAFETY: cli and hlt touch no memory; this CPU simply stops.
        unsafe { asm!("cli", "hlt", options(nomem, nostack)) };
    }
}

/// A line for a PCI pin wired to `gsi` (K14): platform.rs's, as on
/// x86_64.
pub fn wire_pci(gsi: u32, level: bool, active_low: bool) -> Option<&'static crate::interrupts::InterruptLine> {
    platform::wire_gsi(gsi, level, active_low)
}

/// The checks of interrupts and switches (k175-5b-1), as LoongArch's
/// and RISC-V's: a switch keeps every register it must; masked means
/// masked, and unmasked the ticks owed are counted at once.
pub fn selftest_interrupts() {
    use crate::interrupts::{ticks, timer_interrupts};

    let stack = crate::mm::allocate_stack().expect("no stack for the switch test");
    let were_enabled = disable_interrupts();
    // SAFETY: interrupts are off; the stack is this test's alone.
    let changed = unsafe { context::round_trip(stack.top()) };
    restore_interrupts(were_enabled);
    drop(stack);
    assert!(changed == 0, "{changed} of 4 registers were changed by a switch to another stack and back");
    kprintln!("[selftest] context switch: there and back with a known value in each of 4 registers, none changed");

    disable_interrupts();
    let (before, interrupts_before, start) = (ticks(), timer_interrupts(), tsc());
    let hz = clock_hz().max(1);
    while (tsc() - start) * 1000 / hz < 35 {
        core::hint::spin_loop();
    }
    let during = timer_interrupts() - interrupts_before;
    enable_interrupts();
    let mut spins = 0u32;
    while timer_interrupts() == interrupts_before + during && spins < 10_000_000 {
        core::hint::spin_loop();
        spins += 1;
    }
    let came = timer_interrupts() - interrupts_before;
    let after = ticks() - before;
    assert!(during == 0, "{during} timer interrupts arrived while interrupts were masked");
    assert!(came >= 1, "no timer interrupt came within ten million spins of unmasking");
    assert!(after >= 3, "after 35 ms masked only {after} ticks were counted, not the 3 that passed");
    kprintln!("[selftest] interrupts masked for 35 ms: no tick arrived; unmasked: {after} counted at once");
}
