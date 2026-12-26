//! x86_64.

mod apic;
pub use apic::pv_eoi_off_here;
pub use apic::under_kvm;
mod controller;
pub use controller::home_of_line;
pub mod cmos;
pub mod context;
pub mod debugregs;
mod entry;
mod gdt;
pub mod idt;
pub mod percpu;
pub mod mmu;
pub mod pci;
mod pic;
mod pit;
pub mod platform;
pub mod port;
#[cfg(feature = "gdb-stub")]
pub mod gdb;
mod serial;
pub mod smp;
pub mod spec;
pub mod split;
pub mod syscall;
pub mod energy;
pub mod hibernate;
pub mod suspend;
pub mod thermal;
pub mod watchdog;

pub use gdt::set_io_bitmap;

use core::arch::asm;

/// Sets up the earliest output there is: the COM1 serial port.
pub fn init_early_console() {
    serial::init();
}

pub fn console_write(text: &str) {
    serial::write_bytes(text.as_bytes());
}

/// The same for bytes that may not be whole text - a piece of a
/// program's output, cut anywhere.
pub fn console_write_bytes(bytes: &[u8]) {
    serial::write_bytes(bytes);
}

/// Whether the console could take a chunk (console::CHUNK, twice that
/// with every "\n" a "\r\n") without waiting (K22): the 16550's
/// transmit FIFO is empty. (CHUNK's 16 bytes are 32 with every one a
/// "\n": the last ones wait a little in `write_byte`.)
pub fn console_empty() -> bool {
    serial::transmit_empty()
}

/// Whether the transmit interrupt may write (K22): the 16550's FIFO
/// empty, all of `console_fill`'s room.
pub fn console_room() -> bool {
    console_empty()
}

/// The transmit interrupt on or off. (This line was above
/// `console_room` since k82-hunt-1; put back at night-b17's merge.)
pub fn console_transmit_interrupt(on: bool) {
    serial::transmit_interrupt(on);
}

/// From the transmit interrupt: how many bytes of a program's output
/// may go now, and writes them. `next` gives the next byte, None when
/// there are no more; each "\n" is sent as "\r\n", so a FIFO of 16 takes
/// 8 to 16 of them. Returns how many were taken.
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

/// Replaces the bootloader's descriptor tables with the kernel's own:
/// a GDT with kernel and user segments, a TSS with a separate stack for
/// double faults, and an IDT that catches every CPU exception.
pub fn init_cpu() {
    // SAFETY: called once, from kernel_main, on the only CPU running,
    // with interrupts disabled - the conditions both inits require.
    unsafe {
        gdt::init();
        // Right after the GDT: loading it reset GS, and from here on
        // "this CPU's block" must be findable.
        percpu::install(percpu::boot(), gdt::boot_tables());
        idt::init();
        syscall::init();
        context::enable_fpu();
        spec::init_cpu(true);
        // Write-combining for the framebuffer (`mmu::PAT_KERNEL`): before
        // the memory manager maps anything with it.
        mmu::set_pat();
    }
}

/// The kernel's number for the CPU this runs on; 0 is the boot CPU.
///
/// Only as good as the moment it is asked: with interrupts on, the
/// thread asking may be on another CPU by the time it uses the answer.
/// This function's caller's frame pointer, for a backtrace: the frame
/// record of whoever called this (always inlined, so: of the function it
/// is written in).
#[inline(always)]
pub fn frame_pointer() -> u64 {
    let frame: u64;
    // SAFETY: reads a register; touches no memory.
    unsafe { core::arch::asm!("mov {}, rbp", out(reg) frame, options(nomem, nostack, preserves_flags)) };
    frame
}

pub fn cpu() -> usize {
    percpu::index()
}

/// Whether this CPU accepts interrupts now (RFLAGS.IF).
pub fn interrupts_enabled() -> bool {
    let flags: u64;
    // SAFETY: reading RFLAGS has no side effects.
    unsafe { asm!("pushfq", "pop {}", out(reg) flags, options(nomem, preserves_flags)) };
    flags & (1 << 9) != 0
}

/// Disables interrupts, returning whether they were enabled - to hand
/// back to `restore_interrupts`.
pub fn disable_interrupts() -> bool {
    let were_enabled = interrupts_enabled();
    // SAFETY: cli only changes RFLAGS.IF.
    unsafe { asm!("cli", options(nomem, nostack)) };
    were_enabled
}

pub fn restore_interrupts(were_enabled: bool) {
    if were_enabled {
        enable_interrupts();
    }
}

pub fn enable_interrupts() {
    // SAFETY: the IDT handles every vector by the time anyone calls this.
    unsafe { asm!("sti", options(nomem, nostack)) };
}

/// Enables interrupts and sleeps until one arrives. `sti` takes effect
/// only after the NEXT instruction, so no interrupt can slip in between
/// the two and leave `hlt` waiting for a second one.
pub fn wait_for_interrupt() {
    // SAFETY: as for enable_interrupts.
    unsafe { asm!("sti", "hlt", options(nomem, nostack)) };
}

/// The idle loop's halt (`Scheduler::idle_round`), called with
/// interrupts masked: the same `sti; hlt`, so one already pending is
/// taken in the halt, which then ends. Not `nomem`: whatever the idle
/// loop read before it stays before it.
pub fn halt_masked() {
    // SAFETY: as for enable_interrupts.
    unsafe { asm!("sti", "hlt", options(nostack)) };
}

/// Watches the cache line of `address` (`monitor`): a write to it ends
/// the next `mwait_masked` (idle-loop-1, K157). The idle loop arms it on
/// its `reschedule` word before its last look. Only on a CPU with
/// MONITOR/MWAIT - the idle-state table has an mwait entry only then
/// (`kernel64::idle::check`).
pub fn monitor(address: *const u8) {
    // SAFETY: monitor only reads `address`'s line's state; the idle loop
    // passes a word of its own scheduler record, mapped for ever.
    unsafe { asm!("monitor", in("rax") address, in("ecx") 0, in("edx") 0, options(nostack, preserves_flags)) };
}

/// Sleeps in the C-state `hint` asks for (`mwait`), interrupts masked,
/// until the watched line is written or an interrupt is pending: ECX's
/// bit 0 makes a masked interrupt end it. Interrupts stay masked - the
/// idle loop lets them in after (`IdleCpu::halt`'s AArch64-like case).
/// Not `nomem`: what the loop read before it stays before it.
pub fn mwait_masked(hint: u32) {
    // SAFETY: as `monitor`; with interrupts masked and ECX bit 0, an
    // interrupt ends the wait and is taken when they are let in.
    unsafe { asm!("mwait", in("eax") hint, in("ecx") 1, options(nostack, preserves_flags)) };
}

/// How long until this CPU's timer interrupts, in microseconds
/// (`platform::time_to_timer_us`).
pub fn time_to_timer_us() -> u64 {
    platform::time_to_timer_us()
}

/// The interrupt controller and the timer, as `arch::irq` has them
/// (K165): the local APIC; the TSC and the local APIC's timer.
/// A PC's devices see the CPUs' caches: nothing to do (K164).
pub fn dma_sync(_virt: u64, _length: u64, _to_device: bool) {}

pub fn interrupt_controller() -> &'static dyn crate::arch::irq::InterruptController {
    &controller::CONTROLLER
}

pub fn timer() -> &'static dyn crate::arch::irq::Timer {
    &controller::TIMER
}

/// The clock to measure short times with, and how many of its steps
/// make a second - by these names on every CPU: the timer's (here the
/// time-stamp counter). Not through `timer()`: they are called often.
pub fn clock() -> u64 {
    crate::arch::irq::Timer::now(&controller::TIMER)
}

pub fn clock_hz() -> u64 {
    crate::arch::irq::Timer::hz(&controller::TIMER)
}

/// Makes this CPU's timer interrupt by the time `clock()` reads `at`, if
/// it is set for later (K24). With interrupts off.
pub fn timer_wake_by(at: u64) {
    crate::arch::irq::Timer::wake_by(&controller::TIMER, at);
}

/// This CPU idles: its ticks stop (K72). With interrupts off.
pub fn timer_stop_ticks() {
    crate::arch::irq::Timer::stop_ticks(&controller::TIMER);
    // No ticks, no beats: not watched while idle (K223).
    crate::watchdog::quiet();
}

/// This CPU has work: its ticks start again (K72). With interrupts off.
pub fn timer_resume_ticks() {
    crate::arch::irq::Timer::resume_ticks(&controller::TIMER);
    // Watched again, from now (K223).
    crate::watchdog::ticking();
}

/// A random number from the CPU itself - RDSEED, else RDRAND - if it
/// has either (CPUID says), and it gives one within a few tries; None
/// otherwise. QEMU's default CPU has neither; `-cpu max` and most PCs
/// since 2012 have RDRAND.
pub fn hardware_random() -> Option<u64> {
    let (leaf1, leaf7) = (core::arch::x86_64::__cpuid(1), core::arch::x86_64::__cpuid_count(7, 0));
    let has_rdrand = leaf1.ecx & (1 << 30) != 0;
    let has_rdseed = leaf7.ebx & (1 << 18) != 0;
    for _ in 0..10 {
        let (value, ok): (u64, u8);
        if has_rdseed {
            // SAFETY: the CPU said it has RDSEED; it only writes the register and CF.
            unsafe { asm!("rdseed {0}", "setc {1}", out(reg) value, out(reg_byte) ok, options(nomem, nostack)) };
        } else if has_rdrand {
            // SAFETY: as above, for RDRAND.
            unsafe { asm!("rdrand {0}", "setc {1}", out(reg) value, out(reg_byte) ok, options(nomem, nostack)) };
        } else {
            return None;
        }
        if ok != 0 {
            return Some(value);
        }
    }
    None
}

/// The name of the instruction `hardware_random` uses, for the log.
pub fn hardware_random_name() -> &'static str {
    let (leaf1, leaf7) = (core::arch::x86_64::__cpuid(1), core::arch::x86_64::__cpuid_count(7, 0));
    if leaf7.ebx & (1 << 18) != 0 {
        "RDSEED"
    } else if leaf1.ecx & (1 << 30) != 0 {
        "RDRAND"
    } else {
        "none"
    }
}

/// The CPU's time-stamp counter: cycles since reset.
pub fn tsc() -> u64 {
    let (low, high): (u32, u32);
    // SAFETY: rdtsc only reads the counter.
    unsafe { asm!("rdtsc", out("eax") low, out("edx") high, options(nomem, nostack, preserves_flags)) };
    (u64::from(high) << 32) | u64::from(low)
}

/// Waits about `microseconds`, by watching the time-stamp counter - for
/// the few places that must wait before there is a scheduler to sleep
/// on, or with interrupts off. The CPU does nothing else meanwhile.
pub fn delay_us(microseconds: u64) {
    let cycles = platform::tsc_hz() / 1_000_000 * microseconds;
    let start = tsc();
    while tsc().wrapping_sub(start) < cycles {
        core::hint::spin_loop();
    }
}

/// Raises a breakpoint exception, which the IDT reports and resumes
/// from. Proves the whole exception path - stub, save, Rust, restore,
/// `iretq` - round-trips correctly.
pub fn breakpoint() {
    // SAFETY: int3 only raises vector 3, whose handler returns.
    unsafe { core::arch::asm!("int3", options(nomem, nostack)) };
}

/// Set once, by the CPU that is stopping the system.
static STOPPING: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Which CPU that is: its initial APIC id, from CPUID (`hardware_id`).
static STOPPER: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(u32::MAX);

/// This CPU's initial APIC id, from CPUID - not from GS, which a CPU
/// stopped where it stood may have a program's in, and not from the
/// local APIC, which may not be mapped yet.
fn hardware_id() -> u32 {
    // CPUID leaf 1 is on every x86_64 CPU and touches no memory.
    core::arch::x86_64::__cpuid(1).ebx >> 24
}

/// Whether each CPU, taken offline, may be switched off (K256): every
/// device interrupt naming it was moved (`cpu_leaving`).
static MAY_SWITCH_OFF: [core::sync::atomic::AtomicBool; kernel64::smp::MAX_CPUS] = [const { core::sync::atomic::AtomicBool::new(false) }; kernel64::smp::MAX_CPUS];

/// CPU `cpu` is going offline (K256, k256-offline-1): every device
/// interrupt naming it moved to a CPU online (controller.rs's `leaving`:
/// the IOMMU's remapping entries, or the devices' MSI and MSI-X entries,
/// each move confirmed and what it overtook delivered). If some could
/// not be, it is not switched off: it idles offline and still takes
/// them, as before - and says why.
pub fn cpu_leaving(cpu: usize) {
    use core::sync::atomic::Ordering;
    let made = controller::MESSAGES.get(cpu).map_or(0, |count| count.load(Ordering::Relaxed));
    match controller::leaving(cpu) {
        Ok(moved) => {
            MAY_SWITCH_OFF[cpu].store(smp::can_start_again(cpu), Ordering::Relaxed);
            kprintln!(
                "[smp] CPU {cpu} offline: {moved} device interrupt(s) moved to CPUs online ({}; {made} made for it)",
                if crate::iommu::remapping() { "the IOMMU's remapping entries, invalidated and drained" } else { "the devices' MSI and MSI-X entries, masked meanwhile and read back" }
            );
        }
        Err(why) => {
            MAY_SWITCH_OFF[cpu].store(false, Ordering::Relaxed);
            kprintln!("[smp] CPU {cpu} offline, but not all its device interrupts could be moved ({why}): it is not switched off, and still takes them (K256)");
        }
    }
}

/// CPU `cpu` is back (K256): the device interrupts whose home it is go
/// home. (A CPU that was switched off calls this from `power_on`, once
/// it takes interrupts again.)
pub fn cpu_back(cpu: usize) {
    match controller::back(cpu) {
        Ok(0) => {}
        Ok(moved) => kprintln!("[smp] CPU {cpu} back: {moved} device interrupt(s) home again (K256)"),
        Err(why) => kprintln!("[smp] CPU {cpu} back, but its device interrupts not all home ({why}) (K256)"),
    }
}

/// Whether CPU `cpu`, taken offline, can be switched off (K256): INIT,
/// then INIT and STARTUP again to bring it back - yes, if every device
/// interrupt naming it was moved and it was started by this kernel.
pub fn can_power_off(cpu: usize) -> bool {
    MAY_SWITCH_OFF.get(cpu).is_some_and(|may| may.load(core::sync::atomic::Ordering::Relaxed))
}

/// This CPU, about to be switched off (interrupts masked): its MSRs
/// noted, to be asked for again when it starts again (`suspend::
/// note_msrs`, as before a sleep). Its timer is masked by `power_off`.
pub fn cpu_quiet() {
    suspend::note_msrs(cpu());
}

pub fn cpu_unquiet() {}

/// Switches this CPU off (K256): what its local APIC still owes sent on
/// or answered, then halted until the INIT `wait_until_off` sends
/// (`smp::off_here`). Does not return.
pub fn power_off() -> kernel64::psci::Refusal {
    smp::off_here()
}

/// CPU `cpu` halted for good (`power_off`): sent INIT, it is off.
pub fn wait_until_off(cpu: usize) -> Result<kernel64::psci::Power, kernel64::psci::Refusal> {
    let (sent, let_go) = smp::send_init(cpu)?;
    kprintln!("[smp] CPU {cpu} switched off: INIT sent, it waits for a SIPI; of what its APIC still held, {sent} device interrupt(s) sent on, {let_go} other(s) let go (K256)");
    Ok(kernel64::psci::Power::Off)
}

/// CPU `cpu`, switched off, started again from the beginning (INIT,
/// STARTUP), and its device interrupts home.
pub fn power_on(cpu: usize) -> Result<(), kernel64::psci::Refusal> {
    let behind = smp::start_again(cpu)?;
    if behind > 0 {
        kprintln!("[smp] CPU {cpu} started again: its TSC was {behind} behind the starter's, and was set to it (K256)");
    } else {
        kprintln!("[smp] CPU {cpu} started again: INIT and STARTUP, its TSC not behind (K256)");
    }
    cpu_back(cpu);
    Ok(())
}

/// Stops every other CPU, where it stands, for good. For the CPU that
/// is about to report why the kernel cannot go on: the others must not
/// carry on meanwhile - running programs, printing over the report,
/// repainting the screen it is written on.
///
/// The others are sent a non-maskable interrupt, and halt in its
/// handler (idt.rs). If another CPU is already stopping the system,
/// this one halts instead: one report, not two through each other.
pub fn stop_other_cpus() {
    use core::sync::atomic::Ordering;
    disable_interrupts();
    if STOPPING.swap(true, Ordering::AcqRel) {
        halt_forever();
    }
    STOPPER.store(hardware_id(), Ordering::Release);
    smp::nmi_others();
    // Long enough for them to get there. Not `delay_us`: it needs the
    // clock's speed, and this may be called before that is measured.
    for _ in 0..200_000 {
        core::hint::spin_loop();
    }
}

/// Whether some CPU is stopping the system.
pub fn stopping() -> bool {
    STOPPING.load(core::sync::atomic::Ordering::Acquire)
}

/// Stops this CPU for good. `hlt` waits for an interrupt; with
/// interrupts disabled only an NMI can wake it, hence the loop.
///
/// On the CPU that is stopping the system (`stop_other_cpus`: a panic,
/// a CPU exception the kernel cannot survive, init's end), its last
/// words go into the firmware's variable first (K224,
/// `logtap::to_firmware`), for the next boot: one place, so that no way
/// of stopping misses it - under OVMF the record in memory (K188) does
/// not survive even a warm reset. Every other CPU here was stopped by
/// it and only halts. Safe as things stand then: interrupts are off,
/// the others halted, and the write waits for nothing (`efi`); written
/// once, whoever asks again (the panic's own earlier call).
pub fn halt_forever() -> ! {
    use core::sync::atomic::Ordering;
    if stopping() && STOPPER.load(Ordering::Acquire) == hardware_id() {
        crate::logtap::to_firmware();
    }
    loop {
        // SAFETY: cli and hlt touch no memory; this CPU simply stops.
        unsafe { core::arch::asm!("cli", "hlt", options(nomem, nostack)) };
    }
}

/// Deliberately faults, for checking the handlers and the page-table
/// protections. Only built with one of the `fault-*` features.
#[cfg(feature = "fault-tests")]
pub mod fault_tests {
    /// Reads an address no page table maps: a page fault.
    pub fn page_fault() -> u64 {
        // 256 GiB, in the lower half - which the kernel maps nothing in.
        let address = 0x40_0000_0000 as *const u64;
        // SAFETY: none - this is meant to fault.
        unsafe { address.read_volatile() }
    }

    /// Points the stack at unmapped memory, then raises an exception.
    /// The CPU cannot push the exception frame, so delivering *that*
    /// page fault fails too - a double fault, which only works because
    /// its handler runs on its own IST stack.
    /// `ud2`: an invalid opcode, a CPU exception (#UD, 6) the kernel
    /// does not recover from.
    #[cfg(feature = "fault-ud")]
    pub fn invalid_opcode() {
        // SAFETY: none - this is meant to fault.
        unsafe { core::arch::asm!("ud2", options(nomem, nostack)) }
    }

    pub fn double_fault() -> ! {
        // SAFETY: none - this is meant to fault, and never returns.
        unsafe { core::arch::asm!("mov rsp, 0x4000000000", "int3", options(noreturn)) }
    }

    /// An immutable static: the linker puts it in .rodata, which the
    /// kernel maps read-only.
    static READ_ONLY: u64 = 0x1234;

    /// Writes to read-only data. Without CR0.WP the kernel would be
    /// allowed to; with it, this is a protection fault.
    pub fn write_rodata() {
        let address = &raw const READ_ONLY as *mut u64;
        // SAFETY: none - this is meant to fault.
        unsafe { address.write_volatile(0xBAD) };
    }

    /// One `ret` instruction, stored as data in .data, which is mapped
    /// no-execute. `#[used]` keeps it even though nothing reads it as data.
    #[used]
    static mut DATA: [u8; 1] = [0xC3];

    /// Calls into data. Code injected into a buffer is exactly this - and
    /// NX is what stops it running.
    pub fn execute_data() {
        // black_box hides where the pointer came from. Without it, LLVM
        // sees a call to a data object, reasons about it as if it were a
        // function, and the build fails to link.
        let address = core::hint::black_box(&raw const DATA as *const ());
        // SAFETY: none - this is meant to fault.
        let function: extern "C" fn() = unsafe { core::mem::transmute(address) };
        function();
    }

    /// A page of a program's - user-accessible, executable, one `ret` in
    /// it - mapped in the lower half, where programs live, at 64 GiB.
    /// For SMEP and SMAP (K84): the kernel may neither run it nor touch
    /// it. Written through its frame in the direct map, as the kernel's
    /// copies do.
    fn user_page() -> u64 {
        use kernel64::memory::addr::{phys_to_virt, VirtAddr};
        use kernel64::paging::{Flags, PageSize};
        const AT: u64 = 0x10_0000_0000;
        crate::mm::with_memory(|tables, frames| {
            let frame = frames.allocate().expect("a frame for the user page");
            // SAFETY: a fresh frame, through the direct map.
            unsafe { phys_to_virt(frame).as_mut_ptr::<u8>().write_bytes(0xC3, 4096) };
            // Not writable: written through the direct map, and no page
            // a program may write and run is ever mapped (jit-1, W^X).
            tables.map(VirtAddr::new(AT), frame, PageSize::Size4K, Flags::PRESENT | Flags::USER, frames).expect("mapping it");
        });
        // On this CPU, with the kernel's own tables - where the page is:
        // a CPU that last ran a program has that program's in CR3, and
        // the test would find nothing there, not a protection. No
        // interrupts from here, so the thread cannot move to another.
        let _ = super::disable_interrupts();
        // SAFETY: the kernel's tables, which map all the kernel uses.
        unsafe { super::mmu::activate(crate::mm::kernel_root()) };
        AT
    }

    /// Calls into a program's page: SMEP's fault.
    pub fn execute_user() {
        let address = core::hint::black_box(user_page() as *const ());
        // SAFETY: none - this is meant to fault.
        let function: extern "C" fn() = unsafe { core::mem::transmute(address) };
        function();
    }

    /// Reads a program's page: SMAP's fault.
    pub fn read_user() -> u8 {
        let address = core::hint::black_box(user_page() as *const u8);
        // SAFETY: none - this is meant to fault.
        unsafe { address.read_volatile() }
    }

    /// Recurses until the boot stack runs into its guard page.
    #[allow(unconditional_recursion)]
    pub fn overflow_stack(depth: u64) -> u64 {
        // A big frame, kept alive by black_box, so this can neither be
        // turned into a loop nor optimised away.
        let frame = core::hint::black_box([depth; 64]);
        overflow_stack(depth + 1) + frame[7]
    }
}

/// A line for a PCI pin wired to `gsi` (K14): the I/O APIC's input,
/// shared with any other pin on it.
pub fn wire_pci(gsi: u32, level: bool, active_low: bool) -> Option<&'static crate::interrupts::InterruptLine> {
    platform::wire_gsi(gsi, level, active_low)
}
