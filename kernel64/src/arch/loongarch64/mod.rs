//! LoongArch64 (K170): the fourth architecture, first step.
//!
//! What the kernel asks of a CPU (docs/port-contract.md), as far as the
//! port has come: the first instructions, the TLB refill and the MMU
//! (entry.rs, mmu.rs), a console (QEMU `virt`'s 16550), exceptions
//! (traps.rs), the constant timer, context switches, threads - on one
//! CPU; switching off through QEMU's GED; programs (traps.rs, since
//! k170-loong-1) and the devices' wired lines (irqchip.rs: the PCH-PIC
//! and EIOINTC). Not yet: device messages (PCH-MSI), the other CPUs.
//! Where the shared kernel asks for those, the answers here say "not
//! yet" rather than pretend.
//!
//! The kernel runs at privilege level 0 with no firmware under it: QEMU
//! starts the kernel itself (hw/loongarch/boot.c), and nothing is left
//! running to call.
//!
//! Registers with a meaning of the kernel's choosing: `tp` holds the
//! CPU's number (`cpu`), set by entry.rs and never touched by compiled
//! code; `r21` is unused (the ABI reserves it); SAVE0 and SAVE1 are the
//! trap entry's, SAVE7 and SAVE8 and TLBRSAVE the TLB refill's.

pub mod context;
pub mod energy;
mod controller;
mod entry;
mod irqchip;
pub mod mmu;
/// PCI Express through ECAM: AArch64's code, as RISC-V uses it - the
/// generic host bridge is the same on QEMU's `virt` for all three.
/// Interrupts from PCI devices are not wired yet.
#[path = "../aarch64/pci.rs"]
pub mod pci;
pub mod smp;
pub mod spec;
pub mod thermal;
pub mod timer;
/// The hardware watchdog (K223): none yet - the stubs AArch64 had
/// until k223-arm-1 (`arch/watchdog_none.rs`). A hung CPU is still found and reported (`kernel/watchdog.rs`);
/// the machine then stays stopped. (Added at night-b17's merge of
/// watchdog-1, which came before the LoongArch port.)
#[path = "../watchdog_none.rs"]
pub mod watchdog;
mod traps;
/// QEMU `virt`'s serial port is a 16550, as RISC-V's: the same driver.
#[path = "../riscv64/uart.rs"]
mod uart;

/// What uart.rs writes through before the port is known: RISC-V's
/// firmware. There is no firmware here, so such a byte is dropped -
/// the port is set up before the first line (`init_early_console`).
mod sbi {
    pub fn putchar(_byte: u8) {}
}

use core::arch::asm;
use core::sync::atomic::{AtomicU64, Ordering};

use kernel64::loongarch64::{crmd, csr, interrupt as line};

/// QEMU `virt`'s 16550 (hw/loongarch/virt.c: `VIRT_UART_BASE`,
/// include/hw/loongarch/virt.h), for a tree that names none.
const QEMU_UART: u64 = 0x1FE0_01E0;

/// The console: the 16550 the tree names, or QEMU's where it names
/// none; mapped early. True if the tree named it.
pub fn init_early_console(serial: Option<kernel64::devicetree::Serial>) -> bool {
    let named = serial.filter(|serial| serial.ns16550);
    let physical = named.map_or(QEMU_UART, |serial| serial.registers.start);
    let registers = mmu::map_early_device(physical);
    // SAFETY: the tree says a 16550 is there (or QEMU's machine has it
    // there), mapped just now as device memory.
    unsafe { uart::init(registers) };
    named.is_some()
}

pub fn console_write(text: &str) {
    uart::write_bytes(text.as_bytes());
}

pub fn console_write_bytes(bytes: &[u8]) {
    uart::write_bytes(bytes);
}

pub fn console_empty() -> bool {
    uart::transmit_empty()
}

/// Whether the transmit interrupt may write (K22): no transmit
/// interrupt here, so as `console_empty`, as on the PC. (Added at
/// night-b17's merge of k82-hunt-1, which came before this port.)
pub fn console_room() -> bool {
    console_empty()
}

/// No transmit interrupt (K22), as on AArch64 and RISC-V.
pub fn console_transmit_interrupt(_on: bool) {}

pub fn console_fill(_next: impl FnMut() -> Option<u8>) -> usize {
    0
}

/// Points the CPU at the trap entry. The FPU starts off (EUEN 0): the
/// kernel is soft-float, and a program's first FP instruction turns it
/// on for that thread (context.rs).
pub fn init_cpu() {
    // SAFETY: once, from kernel_main, on the only CPU running.
    unsafe {
        traps::init();
        asm!("csrwr $zero, {euen}", euen = const csr::EUEN, options(nomem, nostack));
    }
}

/// Raises `break 0` with a known value in 28 registers and checks they
/// all come back: the whole exception path round-trips.
pub fn breakpoint() {
    let changed = traps::round_trip();
    assert!(changed == 0, "{changed} of 28 registers were changed by an exception that should have restored them all");
}

fn crmd() -> u64 {
    let value: u64;
    // SAFETY: reading a register.
    unsafe { asm!("csrrd {}, {crmd}", out(reg) value, crmd = const csr::CRMD, options(nomem, nostack, preserves_flags)) };
    value
}

pub fn interrupts_enabled() -> bool {
    crmd() & crmd::IE != 0
}

pub fn disable_interrupts() -> bool {
    let old: u64;
    // SAFETY: clears CRMD.IE (`csrxchg`: the masked bits from 0), and
    // returns the old CRMD.
    unsafe {
        asm!(
            // Named registers (k170-loong-1): `csrxchg` with rj = $r0 or
            // $r1 is another instruction (csrrd, csrwr), and a `reg`
            // operand may be given $ra.
            "csrxchg $t0, $t1, {crmd}",
            inout("$t0") 0u64 => old,
            in("$t1") crmd::IE,
            crmd = const csr::CRMD,
            options(nomem, nostack, preserves_flags),
        )
    };
    old & crmd::IE != 0
}

pub fn restore_interrupts(were_enabled: bool) {
    if were_enabled {
        enable_interrupts();
    }
}

pub fn enable_interrupts() {
    // SAFETY: sets CRMD.IE; the trap entry handles what then arrives.
    unsafe {
        asm!(
            // Named registers (k170-loong-1): `csrxchg` with rj = $r0 or
            // $r1 is another instruction (csrrd, csrwr), and a `reg`
            // operand may be given $ra.
            "csrxchg $t0, $t0, {crmd}",
            inout("$t0") crmd::IE => _,
            crmd = const csr::CRMD,
            options(nomem, nostack, preserves_flags),
        )
    };
}

#[inline(always)]
pub fn frame_pointer() -> u64 {
    let frame: u64;
    // SAFETY: reads a register.
    unsafe { asm!("move {}, $fp", out(reg) frame, options(nomem, nostack, preserves_flags)) };
    frame
}

/// This CPU's number: `tp` (entry.rs).
pub fn cpu() -> usize {
    let number: u64;
    // SAFETY: reads a register the kernel keeps for this.
    unsafe { asm!("move {}, $tp", out(reg) number, options(nomem, nostack, preserves_flags)) };
    number as usize
}

pub fn interrupt_controller() -> &'static dyn crate::arch::irq::InterruptController {
    &controller::CONTROLLER
}

pub fn timer() -> &'static dyn crate::arch::irq::Timer {
    &controller::TIMER
}

pub fn clock() -> u64 {
    timer::counter()
}

pub fn clock_hz() -> u64 {
    timer::frequency()
}

pub fn timer_wake_by(at: u64) {
    timer::wake_by(at);
}

/// CPU `cpu` is going offline (K256): nothing to move, as on the
/// PC - an offline CPU still takes what is routed to it and hands any
/// thread it makes ready to an online one. (Added at night-b18's merge
/// of sched-24, which came before this port; boot-arch.md W.)
pub fn cpu_leaving(_cpu: usize) {}

/// CPU `cpu` is back (K256). Nothing to move back.
pub fn cpu_back(_cpu: usize) {}

/// The PC's answers (K256): this port does not switch a CPU off when
/// it is offline - it idles, ticks stopped, and answers interrupts
/// (the SBI's HSM stop is a later step). So none of these is called.
/// (Added at night-b18's merge of sched-25, which came before this
/// port; boot-arch.md W.)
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

pub fn timer_stop_ticks() {
    timer::stop_ticks();
    // No ticks, no beats: not watched while idle (K223), as on x86 and
    // AArch64 - else an idle CPU would be found "hung".
    crate::watchdog::quiet();
}

pub fn timer_resume_ticks() {
    timer::resume_ticks();
    // Watched again, from now (K223).
    crate::watchdog::ticking();
}

/// No random numbers from the CPU: LoongArch has no such instruction.
pub fn hardware_random() -> Option<u64> {
    None
}

pub fn hardware_random_name() -> &'static str {
    "none"
}

/// No I/O ports the kernel hands out: every device is in memory.
pub fn set_io_bitmap(_ports: &kernel64::ioports::PortBitmap) {}

/// Programs: the kernel's half of the port contract's step 6 (K170,
/// `k170-1`). The entry to user mode goes through traps.rs's
/// `enter_user_frame`, as RISC-V's; nothing reaches it yet, since no
/// program is built for LoongArch and the programs list is empty here
/// (programs.rs).
pub mod syscall {
    /// As on AArch64 and RISC-V: nothing pushed, the gap only keeping
    /// the stack pointer a multiple of 16.
    pub const ENTRY_STACK_GAP: u64 = 16;

    pub fn set_kernel_stack(top: u64) {
        super::traps::set_kernel_stack(top);
    }

    /// Drops to user mode (privilege 3) at `entry`, with stack pointer
    /// `stack`, two arguments for `_start` in a0 and a1, and the
    /// thread's pointer (THREAD_CREATE's, or 0) in tp. Every other
    /// register is zero, so nothing of the kernel's leaks to the
    /// program. `step` is never asked for here: STEP answers UnknownCall
    /// on LoongArch (debug.rs).
    ///
    /// # Safety
    /// The current address space must map `entry` and the stack for
    /// programs, and `set_kernel_stack` must have named this thread's
    /// kernel stack.
    pub unsafe fn enter_user(entry: u64, stack: u64, first: u64, second: u64, step: bool) -> ! {
        debug_assert!(!step, "LoongArch cannot single-step a program");
        let top = super::traps::kernel_stack();
        assert!(top != 0, "a program started on a thread without a kernel stack of its own");
        // SAFETY: the caller's promise; `top` is the top of the stack
        // this very code runs on, which the thread never needs again.
        unsafe { super::traps::enter_user_frame(top, entry, stack, first, second, crate::threads::pointer()) }
    }
}

/// The idle loop's halt (K?-cpu2-idle): called with interrupts masked,
/// returning with them still masked. `idle` ends when an interrupt is
/// pending and let in by ECFG.LIE, whatever CRMD.IE says (the LoongArch
/// manual, `IDLE`: "until an interrupt arrives"), so one that came after
/// the loop's last look ends it at once - as `wfi` on RISC-V.
pub fn halt_masked() {
    // SAFETY: idle changes no register and writes no memory.
    unsafe { asm!("idle 0", options(nostack, preserves_flags)) };
}

/// What `init_interrupts` set up, for the kernel to say.
pub struct Interrupts {
    pub timer_hz: u64,
    /// The PCH-PIC's lines, or None if the tree names no PCH-PIC (or
    /// one whose vectors the EIOINTC has not): no device interrupts.
    pub device_lines: Option<u32>,
}

/// Caches and devices: QEMU's `virt` devices see the caches (LoongArch
/// keeps DMA coherent in hardware, as Loongson's chips do), so ordering
/// memory before the device is told is enough: `dbar 0`.
pub fn dma_sync(_virt: u64, _length: u64, _to_device: bool) {
    // SAFETY: a barrier only.
    unsafe { asm!("dbar 0", options(nostack, preserves_flags)) };
}

/// Sets up the constant timer at the rate the CPU gives, and the
/// devices' lines - the PCH-PIC the tree names and the CPU's EIOINTC
/// (irqchip.rs, k170-loong-1), each line masked until its driver waits.
/// Interrupts stay masked. None if the CPU gives no rate.
///
/// # Safety
/// Once, on the boot CPU, after `mm::init`, interrupts masked.
pub unsafe fn init_interrupts(machine: &kernel64::devicetree::Machine) -> Option<Interrupts> {
    smp::map_power();
    let hz = timer::rate_from_cpu();
    if hz == 0 {
        return None;
    }
    // SAFETY: the caller's promises are `init`'s.
    unsafe { timer::init(hz) };
    // SAFETY: as above.
    let device_lines = machine.loongarch.pch_pic.and_then(|pic| unsafe { irqchip::init(&pic, smp::boot_cpu()) });
    Some(Interrupts { timer_hz: hz, device_lines })
}

static UNEXPECTED: AtomicU64 = AtomicU64::new(0);
static DEVICE_INTERRUPTS: AtomicU64 = AtomicU64::new(0);

/// The devices' interrupts taken since boot.
pub fn device_interrupts() -> u64 {
    DEVICE_INTERRUPTS.load(Ordering::Relaxed)
}

/// The interrupts pending (ESTAT.IS) that ECFG let in: the timer's, the
/// EIOINTC's (the devices'), or one nothing asked for. Then the
/// scheduler may take the CPU (`interrupt_done`), as on the other CPUs.
fn interrupt(pending: u64) {
    // The CPU's time, not the interrupted thread's (irq-time-1): the
    // timer's if it is pending (irq-time-3), else a device's.
    crate::interrupts::handler_entered_for(if pending & line::TIMER != 0 { kernel64::irqtime::Source::Timer } else { kernel64::irqtime::Source::Other });
    crate::tracing::point(abi::trace::kind::INTERRUPT, pending);
    if pending & line::TIMER != 0 {
        timer::on_interrupt();
    }
    if pending & irqchip::LINE != 0 {
        irqchip::take_pending(|source| match source {
            // A device's: masked, then counted - its driver unmasks it
            // when it waits (`rearm`), as on RISC-V.
            Some(source) if crate::interrupts::source_fired(source) => {
                DEVICE_INTERRUPTS.fetch_add(1, Ordering::Relaxed);
            }
            Some(source) => {
                UNEXPECTED.fetch_add(1, Ordering::Relaxed);
                kprintln!("[irq] unexpected interrupt from line {source}: masked");
            }
            None => {
                UNEXPECTED.fetch_add(1, Ordering::Relaxed);
                kprintln!("[irq] an EIOINTC vector that is no PCH-PIC line: cleared");
            }
        });
    }
    let other = pending & !(line::TIMER | irqchip::LINE);
    if other != 0 {
        UNEXPECTED.fetch_add(1, Ordering::Relaxed);
        kprintln!("[irq] unexpected interrupt, lines {other:#x}");
    }
    crate::interrupts::handler_left();
    crate::interrupts::interrupt_done();
}

/// RISC-V's checks (mod.rs there): a switch keeps every register it
/// must; interrupts keep every register; masked means masked.
pub fn selftest_interrupts() {
    use crate::interrupts::ticks;
    use kernel64::tickwindow::{ms_up, Bracket, TickWindow};

    let stack = crate::mm::allocate_stack().expect("no stack for the switch test");
    let were_enabled = disable_interrupts();
    // SAFETY: interrupts are off; the stack is this test's alone.
    let changed = unsafe { context::round_trip(stack.top()) };
    restore_interrupts(were_enabled);
    drop(stack);
    assert!(changed == 0, "{changed} of 10 registers were changed by a switch to another stack and back");
    kprintln!("[selftest] context switch: there and back with a known value in each of 10 registers, none changed");

    let changed = traps::interrupted_round_trip(timer::interrupts_taken(), 5);
    assert!(changed == 0, "{changed} of 26 registers were changed by interrupts");
    kprintln!("[selftest] interrupts: 5 taken with a known value in each of 26 registers, none changed");

    let taken = timer::interrupts_taken();
    disable_interrupts();
    // The tick count read between two readings of the counter, and the
    // 35 ms counted from the second (tick-window-1, `kernel64::tickwindow`).
    // It was the ticks, then the counter: a host that stopped this CPU
    // between the two gave the ticks time the counter's span did not see
    // - "5 ticks were counted in 37 ms: more than the 4 periods that
    // passed" (aarch64-test's reserved-high boot, a loaded host).
    let (before, start) = Bracket::read(timer::counter, ticks);
    let interrupts_before = taken.load(Ordering::Relaxed);
    while timer::milliseconds_since(start.last) < 35 {
        core::hint::spin_loop();
    }
    let during = taken.load(Ordering::Relaxed) - interrupts_before;
    enable_interrupts();
    // "At once" counted in this CPU's own steps, not the clock's: the
    // interrupt is pending, so it comes within a few instructions. Five
    // milliseconds of the clock was the limit, and a busy host that
    // stopped this emulated CPU for longer failed it (K194's `make
    // test64`; K?-under-load, journal entry 250).
    let mut spins = 0u32;
    while taken.load(Ordering::Relaxed) == interrupts_before + during && spins < 1_000_000 {
        core::hint::spin_loop();
        spins += 1;
    }
    let came = taken.load(Ordering::Relaxed) - interrupts_before;
    let (counted, end) = Bracket::read(timer::counter, ticks);
    let after = counted - before;
    // The time that really passed, by the counter: 35 ms at least, more
    // if the host stopped this machine meanwhile, and then more ticks -
    // but never fewer than the periods surely between the readings, nor
    // more than those that can have been, plus one for where the start
    // fell. Outside that the count does not keep to the counter: a bug,
    // not a busy host.
    let allowed = TickWindow::new(start, end, timer::frequency(), crate::interrupts::HZ, !crate::clock::started());
    let elapsed = ms_up(allowed.longest, timer::frequency());
    assert!(during == 0, "{during} timer interrupts arrived while interrupts were masked");
    assert!(came >= 1, "no timer interrupt came within a million spins of unmasking");
    let least = allowed.least.max(3);
    assert!(after >= least, "after 35 ms masked only {after} ticks were counted, not the {least} that passed");
    assert!(after <= allowed.most, "{after} ticks were counted in {elapsed} ms: more than the {} periods that passed", allowed.most);
    kprintln!("[selftest] interrupts masked for 35 ms: no tick arrived; unmasked: {after} counted at once, {elapsed} ms after masking");

    let unexpected = UNEXPECTED.load(Ordering::Relaxed);
    assert!(unexpected == 0, "{unexpected} interrupts arrived that nothing asked for");
}

pub fn stop_other_cpus() {
    disable_interrupts();
    smp::stop_others();
}

/// Stops this CPU for good. `idle` may end for a pending interrupt even
/// when masked, hence the loop.
pub fn halt_forever() -> ! {
    disable_interrupts();
    loop {
        // SAFETY: idle touches no memory.
        unsafe { asm!("idle 0", options(nomem, nostack, preserves_flags)) };
    }
}

/// What the kernel can say about the CPU: its configuration words
/// (`cpucfg`), which name the processor and what it has.
pub struct Report {
    /// CPUCFG word 0: the processor's id (PRID).
    pub id: u64,
    /// Word 1: the architecture (bits 1-0: 2 for LA64), PALEN-1 (bits
    /// 11-4), VALEN-1 (bits 19-12).
    pub config: u64,
    pub counter_hz: u64,
}

impl Report {
    pub fn physical_bits(&self) -> u64 {
        ((self.config >> 4) & 0xFF) + 1
    }
    pub fn virtual_bits(&self) -> u64 {
        ((self.config >> 12) & 0xFF) + 1
    }
}

pub fn report() -> Report {
    let word = |n: u64| {
        let value: u64;
        // SAFETY: reading the CPU's description.
        unsafe { asm!("cpucfg {}, {}", out(reg) value, in(reg) n, options(nomem, nostack, preserves_flags)) };
        value
    };
    Report { id: word(0), config: word(1), counter_hz: timer::rate_from_cpu() }
}

/// The device tree QEMU named in the UEFI system table it made at
/// `system_table` (kernel64::loongarch64::efi): its physical address,
/// read through the boot window before the kernel's tables, the direct
/// map after.
pub fn device_tree_address(system_table: u64) -> Result<u64, &'static str> {
    use kernel64::memory::addr::{phys_to_virt, PhysAddr};
    let read = |physical: u64| {
        if physical == 0 || !physical.is_multiple_of(8) || physical >> 47 != 0 {
            return None;
        }
        // SAFETY: low memory, mapped by the boot window (or the direct
        // map); only read.
        Some(unsafe { phys_to_virt(PhysAddr::new(physical)).as_ptr::<u64>().read_volatile() })
    };
    kernel64::loongarch64::efi::device_tree(system_table, read)
}

/// Where QEMU `virt` puts the device tree (include/hw/loongarch/virt.h,
/// `FDT_BASE`): for a system table that does not name it.
pub const QEMU_DEVICE_TREE: u64 = 0x10_0000;

/// The device tree at `physical`, as RISC-V's (mod.rs there): its
/// header says how long it is.
pub fn device_tree(physical: u64) -> Option<&'static [u8]> {
    use kernel64::devicetree::{Header, HEADER_SIZE};
    use kernel64::memory::addr::{phys_to_virt, PhysAddr};

    if physical == 0 || !physical.is_multiple_of(8) || physical >> 47 != 0 {
        return None;
    }
    let address = phys_to_virt(PhysAddr::new(physical));
    // SAFETY: the header's bytes are mapped (the boot window, or the
    // direct map) and nothing writes there.
    let header = unsafe { &*address.as_ptr::<[u8; HEADER_SIZE]>() };
    let size = u64::from(Header::parse(header).ok()?.total_size);
    // SAFETY: as above, for the whole blob.
    Some(unsafe { core::slice::from_raw_parts(address.as_ptr::<u8>(), size as usize) })
}

/// Deliberate faults, for checking the trap entry's reports and the page
/// tables' protections. Only built with one of the `fault-*` features.
#[cfg(feature = "fault-tests")]
pub mod fault_tests {
    static READ_ONLY: u64 = 0x1234;

    pub fn write_rodata() {
        let address = &raw const READ_ONLY as *mut u64;
        // SAFETY: none - this is meant to fault.
        unsafe { address.write_volatile(0xBAD) };
    }

    /// `jr $ra` (0x4c000020), stored as data in .data, which is mapped
    /// with NX.
    #[used]
    static mut DATA: [u32; 1] = [0x4C00_0020];

    pub fn execute_data() {
        let address = core::hint::black_box(&raw const DATA as *const ());
        // For loongarch64-test.sh: a QEMU that never delivers this fault
        // still says which address it refused.
        kprintln!("[test] the data is at {:#x}", address as u64);
        // SAFETY: none - this is meant to fault.
        let code: extern "C" fn() = unsafe { core::mem::transmute(address) };
        code();
    }

    /// An address no table maps: 2 GiB below the kernel's window.
    pub fn page_fault() -> u64 {
        let address = 0xFFFF_FFFF_0000_0000u64 as *const u64;
        // SAFETY: none - this is meant to fault.
        unsafe { address.read_volatile() }
    }

    #[allow(unconditional_recursion)]
    pub fn overflow_stack(depth: u64) -> u64 {
        let frame = core::hint::black_box([depth; 64]);
        overflow_stack(depth + 1) + frame[7]
    }

    pub fn null_read() -> u64 {
        let address = core::hint::black_box(core::ptr::null::<u64>());
        // SAFETY: none - this is meant to fault.
        unsafe { address.read_volatile() }
    }
}

/// A line for a PCI pin wired to `gsi` (K14): not here - this port's
/// boot reads the device tree, not ACPI's routing, so no route is ever
/// told (added at night-b16's merge, as AArch64's).
pub fn wire_pci(_gsi: u32, _level: bool, _active_low: bool) -> Option<&'static crate::interrupts::InterruptLine> {
    None
}
