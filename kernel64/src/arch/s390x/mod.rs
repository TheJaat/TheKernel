//! s390x (K172): the sixth architecture, and the first big-endian one.
//!
//! What the kernel asks of a CPU (docs/port-contract.md), as far as the
//! port has come: the first instructions and the boot tables (entry.rs),
//! a console (the SCLP's VT220 console, sclp.rs), interruptions
//! (traps.rs), the MMU (mmu.rs, paging.rs's `Format::S390x`), the TOD
//! clock and the clock comparator, context switches, threads, programs
//! (the problem state, `svc 0`, their faults and signals); devices on
//! the channel subsystem (css.rs, k172-3); the other CPUs, started by
//! `sigp` with prefix areas of their own and poked by emergency signals
//! (smp.rs, k172-4); switching off through QEMU's disabled-wait
//! convention. Where the shared kernel asks for what is not done yet,
//! the answers here say "not yet" rather than pretend.
//!
//! The kernel runs in the supervisor state with translation on through
//! the home space (control register 13, the kernel's tree); a program
//! runs in the problem state through the primary space (control register
//! 1, its process's tree). The lowcore - each CPU's first 8 KiB of real
//! memory, where interruptions store and load PSWs - is mapped at
//! virtual 0 in the kernel's tree, and holds the CPU's own places
//! (kernel64::s390x::lowcore): so it is this port's per-CPU block.

pub mod context;
mod controller;
pub mod css;
pub mod energy;
mod entry;
pub mod mmu;
/// PCI Express through ECAM: AArch64's code, as LoongArch uses it. No
/// host bridge is ever named here (s390x's devices are on channels), so
/// nothing is scanned.
#[path = "../aarch64/pci.rs"]
pub mod pci;
pub mod sclp;
pub mod smp;
pub mod spec;
pub mod thermal;
pub mod timer;
mod traps;
/// The hardware watchdog (K223): none - the stubs every port without one
/// shares (`arch/watchdog_none.rs`). Not aarch64/watchdog.rs, which this
/// port took when it began: k223-arm-1 made that AArch64's real one (SBSA's
/// watchdog, pseudo-NMIs) and moved the stubs (gaps-1).
#[path = "../watchdog_none.rs"]
pub mod watchdog;

use core::arch::asm;
use core::sync::atomic::{AtomicU64, Ordering};

use kernel64::s390x::{external, lowcore, psw};

/// The console: the SCLP's VT220 console. True if the SCLP takes it.
pub fn init_early_console() -> bool {
    sclp::init()
}

pub fn console_write(text: &str) {
    sclp::write(text.as_bytes());
}

pub fn console_write_bytes(bytes: &[u8]) {
    sclp::write(bytes);
}

/// Every write waits for the SCLP's answer: always empty.
pub fn console_empty() -> bool {
    true
}

pub fn console_room() -> bool {
    console_empty()
}

/// No transmit interrupt (K22), as on AArch64 and RISC-V.
pub fn console_transmit_interrupt(_on: bool) {}

pub fn console_fill(_next: impl FnMut() -> Option<u8>) -> usize {
    0
}

/// What read-SCP-info says: the memory and the CPUs.
pub fn machine_info() -> Option<kernel64::s390x::sclp::Info> {
    sclp::info()
}

/// Sets bits in control register `n` (0 or 6).
pub fn control_set(n: u32, bits: u64) {
    let mut value = 0u64;
    // SAFETY: reads the register, sets only the bits the callers name
    // (interruption subclasses, protections, facilities they checked).
    unsafe {
        match n {
            0 => asm!(
                "stctg %c0, %c0, 0({p})",
                "og {bits}, 0({p})",
                "stg {bits}, 0({p})",
                "lctlg %c0, %c0, 0({p})",
                p = in(reg_addr) &raw mut value,
                bits = inout(reg) bits => _,
                options(nostack),
            ),
            6 => asm!(
                "stctg %c6, %c6, 0({p})",
                "og {bits}, 0({p})",
                "stg {bits}, 0({p})",
                "lctlg %c6, %c6, 0({p})",
                p = in(reg_addr) &raw mut value,
                bits = inout(reg) bits => _,
                options(nostack),
            ),
            _ => unreachable!("control register {n}"),
        }
    }
}

/// Control register 0, whole.
pub fn control0() -> u64 {
    let mut value = 0u64;
    // SAFETY: stores control register 0.
    unsafe { asm!("stctg %c0, %c0, 0({})", in(reg_addr) &raw mut value, options(nostack)) };
    value
}

/// Loads control register 0 whole: `value` must be one `control0` read,
/// with only bits the caller has checked changed.
pub fn control0_put(value: u64) {
    // SAFETY: the caller's promise: the CPU's protections, subclasses
    // and facilities as they were, but for bits it checked.
    unsafe { asm!("lctlg %c0, %c0, 0({})", in(reg_addr) &raw const value, options(nostack)) };
}

/// Control register 6, the I/O interruption subclass masks (k172-5).
pub fn control6() -> u64 {
    let mut value = 0u64;
    // SAFETY: stores control register 6.
    unsafe { asm!("stctg %c6, %c6, 0({})", in(reg_addr) &raw mut value, options(nostack)) };
    value
}

/// Loads control register 6: which I/O interruption subclasses this CPU
/// takes (k172-5: let in on every CPU, `css::io_here`).
pub fn control6_put(value: u64) {
    // SAFETY: loads control register 6 from `value`; only its subclass
    // masks mean anything to the CPU.
    unsafe { asm!("lctlg %c6, %c6, 0({})", in(reg_addr) &raw const value, options(nostack)) };
}

/// The facility list (`stfle`), read once.
static FACILITIES: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn read_facilities() {
    let mut list = [0u64; 4];
    // SAFETY: stores up to four doublewords of the list in `list`; r0
    // says how many (the count less one), and gets how many there are.
    unsafe { asm!("stfle 0({list})", list = in(reg_addr) list.as_mut_ptr(), inout("r0") 3u64 => _, options(nostack)) };
    for (slot, word) in FACILITIES.iter().zip(list) {
        slot.store(word, Ordering::Relaxed);
    }
}

pub fn has_facility(bit: usize) -> bool {
    let list: [u64; 4] = core::array::from_fn(|n| FACILITIES[n].load(Ordering::Relaxed));
    kernel64::s390x::facility(&list, bit)
}

/// The new PSWs (traps.rs), this CPU's number in its lowcore, and the
/// facility list.
pub fn init_cpu() {
    read_facilities();
    // 1 MiB pages where the machine has them (EDAT-1); QEMU's TCG has
    // not, and the kernel maps everything in pages of 4 KiB there.
    if has_facility(kernel64::s390x::facilities::EDAT) {
        control_set(0, kernel64::s390x::cr0::EDAT);
        kernel64::paging::set_s390_big_pages(true);
    }
    // The vector registers where the machine has them (k172-6): on in
    // control register 0 before the other CPUs copy it, and kept for
    // programs from the first switch.
    context::vectors_init(has_facility(kernel64::s390x::facilities::VECTOR));
    traps::lowcore_write(lowcore::CPU, 0);
    // SAFETY: once, from kernel_main, on the only CPU running, with the
    // lowcore at 0 (the boot tables) and every interruption masked.
    unsafe { traps::init() };
}

/// Raises an operation exception with a known value in 15 registers and
/// checks they all come back: the whole interruption path round-trips.
pub fn breakpoint() {
    let changed = traps::round_trip();
    assert!(changed == 0, "{changed} of 15 registers were changed by an interruption that should have restored them all");
}

pub fn interrupts_enabled() -> bool {
    traps::interrupts_enabled()
}

/// Masks I/O and external interruptions; whether they were let in.
pub fn disable_interrupts() -> bool {
    let mut old = 0u8;
    // SAFETY: clears the PSW's I/O and external bits, storing the old
    // system mask in `old`.
    unsafe { asm!("stnsm 0({}), 0xFC", in(reg_addr) &raw mut old, options(nostack)) };
    old & 0x01 != 0
}

pub fn restore_interrupts(were_enabled: bool) {
    if were_enabled {
        enable_interrupts();
    }
}

/// Lets I/O and external interruptions in.
pub fn enable_interrupts() {
    let mut old = 0u8;
    // SAFETY: sets the PSW's I/O and external bits; the entries handle
    // what then arrives.
    unsafe { asm!("stosm 0({}), 0x03", in(reg_addr) &raw mut old, options(nostack)) };
}

#[inline(always)]
pub fn frame_pointer() -> u64 {
    let frame: u64;
    // SAFETY: reads a register.
    unsafe { asm!("lgr {}, %r11", out(reg) frame, options(nomem, nostack, preserves_flags)) };
    frame
}

/// This CPU's number: its lowcore's.
pub fn cpu() -> usize {
    traps::lowcore_read(lowcore::CPU) as usize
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

/// CPU `cpu` is going offline (K256): nothing to move, as on the PC.
pub fn cpu_leaving(_cpu: usize) {}

/// CPU `cpu` is back (K256). Nothing to move back.
pub fn cpu_back(_cpu: usize) {}

/// K256 on s390x (k172-5): a CPU taken offline stops itself (`sigp`
/// stop) and is started again from the beginning by the boot CPU's
/// orders (smp.rs) - wherever another CPU was started by sigp.
pub fn can_power_off() -> bool {
    smp::can_power_off()
}

/// Nothing to quiet: the stop masks everything, and the start again
/// resets the CPU (control registers, clock comparator, pending
/// interruptions).
pub fn cpu_quiet() {}

pub fn cpu_unquiet() {}

/// This CPU stops itself. Returns only if it did not stop: why.
pub fn power_off() -> kernel64::psci::Refusal {
    smp::power_off()
}

/// Whether CPU `cpu` has stopped, by `sigp` sense.
pub fn wait_until_off(cpu: usize) -> Result<kernel64::psci::Power, kernel64::psci::Refusal> {
    smp::wait_until_off(cpu)
}

/// CPU `cpu`, stopped, started again from the beginning.
pub fn power_on(cpu: usize) -> Result<(), kernel64::psci::Refusal> {
    smp::power_on(cpu)
}

pub fn timer_stop_ticks() {
    timer::stop_ticks();
    // No ticks, no beats: not watched while idle (K223).
    crate::watchdog::quiet();
}

pub fn timer_resume_ticks() {
    timer::resume_ticks();
    crate::watchdog::ticking();
}

/// No random numbers from the CPU yet (the message-security assist's
/// TRNG is facility 134; not asked).
pub fn hardware_random() -> Option<u64> {
    None
}

pub fn hardware_random_name() -> &'static str {
    "none"
}

/// No I/O ports.
pub fn set_io_bitmap(_ports: &kernel64::ioports::PortBitmap) {}

/// Programs: the kernel's half of the port contract's step 6. The entry
/// to the problem state goes through traps.rs's `enter_user_frame`.
pub mod syscall {
    /// The register save area of the s390x ELF ABI: every function may
    /// store its caller's registers in the 160 bytes at its stack
    /// pointer (`stmg %r6, %r15, 48(%r15)`), above its own frame - so a
    /// program's `_start`, or a new thread's first function, gets them
    /// below the top of its stack, as from a caller. (16 bytes, as on
    /// AArch64, and `_start`'s first store went past the top of the
    /// stack: every program was killed by a region-second-translation
    /// exception there.) A multiple of 16.
    pub const ENTRY_STACK_GAP: u64 = 160;

    pub fn set_kernel_stack(top: u64) {
        super::traps::set_kernel_stack(top);
    }

    /// Drops to the problem state at `entry`, with stack pointer `stack`
    /// and two arguments for `_start` in r2 and r3. Every other register
    /// is zero, so nothing of the kernel's leaks to the program; the
    /// thread pointer is in a0/a1 already (the switch loads it). `step`
    /// is never asked for here: STEP answers UnknownCall on s390x.
    ///
    /// # Safety
    /// The primary space must map `entry` and the stack for programs,
    /// and `set_kernel_stack` must have named this thread's kernel
    /// stack.
    pub unsafe fn enter_user(entry: u64, stack: u64, first: u64, second: u64, step: bool) -> ! {
        debug_assert!(!step, "s390x cannot single-step a program yet");
        let top = super::traps::kernel_stack();
        assert!(top != 0, "a program started on a thread without a kernel stack of its own");
        // SAFETY: the caller's promise; `top` is the top of the stack
        // this very code runs on, which the thread never needs again.
        unsafe { super::traps::enter_user_frame(top, entry, stack, first, second) }
    }
}

/// Loads a PSW in the wait state with I/O and external interruptions
/// let in, its address the next instruction: the entry takes the wait
/// bit off the old PSW and masks the interruptions again (traps.rs), so
/// this returns masked once one has been handled. One that is pending
/// is taken at once.
pub fn halt_masked() {
    let mut new_psw = [psw::KERNEL | psw::WAIT | psw::IO | psw::EXTERNAL, 0u64];
    // SAFETY: the PSW is the kernel's own, but waiting; the address is
    // the instruction after the lpswe, so the CPU goes on there.
    unsafe {
        asm!(
            "larl {next}, 1f",
            "stg {next}, 8({psw})",
            "lpswe 0({psw})",
            "1:",
            psw = in(reg_addr) new_psw.as_mut_ptr(),
            next = out(reg) _,
            options(nostack),
        )
    };
}

/// Lets interrupts in and sleeps until one has been handled.
pub fn wait_for_interrupt() {
    halt_masked();
    enable_interrupts();
}

/// A disabled wait at `address`: the CPU stops for good (QEMU takes some
/// addresses as "switch off", `psw::POWER_OFF_ADDRESS`).
pub fn disabled_wait(address: u64) -> ! {
    let new_psw = [psw::WAIT | psw::ADDRESSING_64, address];
    // SAFETY: nothing interrupts a disabled wait; the CPU never goes on.
    unsafe { asm!("lpswe 0({})", in(reg_addr) new_psw.as_ptr(), options(noreturn, nostack)) }
}

/// What `init_interrupts` set up, for the kernel to say.
pub struct Interrupts {
    pub timer_hz: u64,
}

/// Every device's DMA sees the caches on s390x: a serialization is
/// enough to order memory before the device is told.
pub fn dma_sync(_virt: u64, _length: u64, _to_device: bool) {
    // SAFETY: a barrier only.
    unsafe { asm!("bcr 15, 0", options(nostack, preserves_flags)) };
}

/// Starts the clock comparator ticking. No device interrupts yet.
/// Interrupts stay masked.
///
/// # Safety
/// Once, on the boot CPU, after `mm::init`, interrupts masked.
pub unsafe fn init_interrupts() -> Interrupts {
    // SAFETY: the caller's promises are `init`'s.
    unsafe { timer::init() };
    Interrupts { timer_hz: timer::frequency() }
}

static UNEXPECTED: AtomicU64 = AtomicU64::new(0);

/// The subchannels' I/O interruptions taken (css.rs).
pub fn device_interrupts() -> u64 {
    css::interrupts_taken()
}

/// An external interruption, by its code: the clock comparator's, the
/// SCLP's service signal (k172-3: a request answered, or console input
/// waiting - `parameter`'s low bit), or one nothing asked for. Then the
/// scheduler may take the CPU (`interrupt_done`), as on the other CPUs.
fn external(code: u16, parameter: u32) {
    let timer = code == external::CLOCK_COMPARATOR;
    crate::interrupts::handler_entered_for(if timer { kernel64::irqtime::Source::Timer } else { kernel64::irqtime::Source::Other });
    crate::tracing::point(abi::trace::kind::INTERRUPT, u64::from(code));
    if timer {
        timer::on_interrupt();
    } else if code == external::SERVICE_SIGNAL {
        sclp::service_signal(parameter);
    } else if code == external::EMERGENCY_SIGNAL {
        smp::emergency_signal();
    } else {
        UNEXPECTED.fetch_add(1, Ordering::Relaxed);
        kprintln!("[irq] unexpected external interruption, code {code:#x}");
    }
    crate::interrupts::handler_left();
    crate::interrupts::interrupt_done();
}

/// An I/O interruption: a subchannel's (css.rs), its status taken and
/// its device's line fired. Then the scheduler may take the CPU, as
/// after an external one.
fn io(subchannel: u32, parameter: u32) {
    crate::interrupts::handler_entered_for(kernel64::irqtime::Source::Other);
    crate::tracing::point(abi::trace::kind::INTERRUPT, u64::from(subchannel));
    if kernel64::s390x::css::is_subchannel_id(subchannel) {
        css::interrupt(subchannel);
    } else {
        UNEXPECTED.fetch_add(1, Ordering::Relaxed);
        kprintln!("[irq] unexpected I/O interruption, subchannel {subchannel:#x}, parameter {parameter:#x}");
    }
    crate::interrupts::handler_left();
    crate::interrupts::interrupt_done();
}

/// RISC-V's checks (mod.rs there): a switch keeps every register it
/// must; interrupts keep every register; masked means masked.
pub fn selftest_interrupts() {
    use crate::interrupts::ticks;

    let stack = crate::mm::allocate_stack().expect("no stack for the switch test");
    let were_enabled = disable_interrupts();
    // SAFETY: interrupts are off; the stack is this test's alone.
    let changed = unsafe { context::round_trip(stack.top()) };
    restore_interrupts(were_enabled);
    drop(stack);
    assert!(changed == 0, "{changed} of 8 registers were changed by a switch to another stack and back");
    kprintln!("[selftest] context switch: there and back with a known value in each of 8 registers, none changed");

    let changed = traps::interrupted_round_trip(timer::interrupts_taken(), 5);
    assert!(changed == 0, "{changed} of 13 registers were changed by interrupts");
    kprintln!("[selftest] interrupts: 5 taken with a known value in each of 13 registers, none changed");

    let taken = timer::interrupts_taken();
    disable_interrupts();
    let (before, start) = (ticks(), timer::counter());
    let interrupts_before = taken.load(Ordering::Relaxed);
    while timer::milliseconds_since(start) < 35 {
        core::hint::spin_loop();
    }
    let during = taken.load(Ordering::Relaxed) - interrupts_before;
    enable_interrupts();
    let mut spins = 0u32;
    while taken.load(Ordering::Relaxed) == interrupts_before + during && spins < 1_000_000 {
        core::hint::spin_loop();
        spins += 1;
    }
    let came = taken.load(Ordering::Relaxed) - interrupts_before;
    let after = ticks() - before;
    assert!(during == 0, "{during} timer interrupts arrived while interrupts were masked");
    assert!(came >= 1, "no timer interrupt came within a million spins of unmasking");
    assert!(after >= 3, "after 35 ms masked only {after} ticks were counted, not the 3 that passed");
    kprintln!("[selftest] interrupts masked for 35 ms: no tick arrived; unmasked: {after} counted at once");

    let unexpected = UNEXPECTED.load(Ordering::Relaxed);
    assert!(unexpected == 0, "{unexpected} interrupts arrived that nothing asked for");
}

pub fn stop_other_cpus() {
    disable_interrupts();
    smp::stop_others();
}

/// Stops this CPU for good: a disabled wait.
pub fn halt_forever() -> ! {
    disabled_wait(0xDEAD)
}

/// What the kernel can say about the CPU: its id (`stidp`) and the
/// facilities it was found to have.
pub struct Report {
    pub id: u64,
    pub edat: bool,
    pub execute_protection: bool,
    pub vector: bool,
}

pub fn report() -> Report {
    let mut id = 0u64;
    // SAFETY: stores the CPU's id in `id`.
    unsafe { asm!("stidp 0({})", in(reg_addr) &raw mut id, options(nostack)) };
    use kernel64::s390x::facilities;
    Report {
        id,
        edat: has_facility(facilities::EDAT),
        execute_protection: has_facility(facilities::EXECUTE_PROTECTION),
        vector: has_facility(facilities::VECTOR),
    }
}

/// Deliberate faults, for checking the entries' reports and the tables'
/// protections. Only built with one of the `fault-*` features.
#[cfg(feature = "fault-tests")]
pub mod fault_tests {
    static READ_ONLY: u64 = 0x1234;

    pub fn write_rodata() {
        let address = &raw const READ_ONLY as *mut u64;
        // SAFETY: none - this is meant to fault.
        unsafe { address.write_volatile(0xBAD) };
    }

    /// `br %r14` (0x07fe), stored as data in .data, which is mapped not
    /// executable where the machine has execute protection.
    #[used]
    static mut DATA: [u16; 1] = [0x07FE];

    pub fn execute_data() {
        let address = core::hint::black_box(&raw const DATA as *const ());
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

    /// Address 0 is the lowcore on s390x, mapped: a null read does not
    /// fault here (a null write below 512 does: low-address
    /// protection). Read past the lowcore instead, where nothing is.
    pub fn null_read() -> u64 {
        let address = core::hint::black_box(kernel64::s390x::LOWCORE_SIZE as *const u64);
        // SAFETY: none - this is meant to fault.
        unsafe { address.read_volatile() }
    }
}

/// A line for a PCI pin wired to `gsi` (K14): no PCI here.
pub fn wire_pci(_gsi: u32, _level: bool, _active_low: bool) -> Option<&'static crate::interrupts::InterruptLine> {
    None
}
