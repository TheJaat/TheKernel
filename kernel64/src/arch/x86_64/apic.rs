//! The APICs: the local APIC in each CPU, and the I/O APICs that collect
//! device interrupts and send them to CPUs.
//!
//! Both are memory-mapped devices: their registers are addresses, read
//! and written with volatile accesses through an uncached mapping.
//!
//!   device --IRQ line--> I/O APIC --message--> local APIC --> CPU
//!
//! The I/O APIC's redirection table says, for each input, which vector to
//! raise on which CPU, and how to read the signal (edge or level, active
//! high or low). The local APIC also has its own timer - the kernel's
//! heartbeat - and must be told "end of interrupt" (EOI) after each one
//! before it delivers another of the same or lower priority.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use kernel64::acpi::{Polarity, Trigger};
use kernel64::smp::Padded;

use super::pit;

// CPUID's intrinsics by the name of the CPU this is built for: this file
// serves i686 too (K175, k175-5b-1, by path from arch/x86), where they
// are core::arch::x86's - the same instruction.
#[cfg(target_arch = "x86")]
use core::arch::x86 as cpuid_arch;
#[cfg(target_arch = "x86_64")]
use core::arch::x86_64 as cpuid_arch;

// Local APIC register offsets.
const ID: u64 = 0x020;
const TASK_PRIORITY: u64 = 0x080;
const EOI: u64 = 0x0B0;
/// The interrupt request register's first word (eight, 0x10 apart).
const IRR: u64 = 0x200;
const SPURIOUS: u64 = 0x0F0;
const COMMAND_LOW: u64 = 0x300;
const COMMAND_HIGH: u64 = 0x310;
const LVT_TIMER: u64 = 0x320;
const LVT_PERFORMANCE: u64 = 0x340;
const LVT_ERROR: u64 = 0x370;
const TIMER_INITIAL: u64 = 0x380;
const TIMER_CURRENT: u64 = 0x390;
const TIMER_DIVIDE: u64 = 0x3E0;

const SOFTWARE_ENABLE: u32 = 1 << 8;
const MASKED: u32 = 1 << 16;
const DIVIDE_BY_16: u32 = 0b0011;
/// In the command register: the last message has not left yet.
const SENDING: u32 = 1 << 12;

/// Virtual address of the local APIC's registers. One address for all
/// CPUs: each CPU has its own local APIC, and they all answer at the
/// same place - a CPU reading it sees its own.
static LOCAL_BASE: AtomicU64 = AtomicU64::new(0);

/// The local APICs are in x2APIC mode (K7): their registers are MSRs,
/// 0x800 + the memory offset / 16, and ids are 32 bits. Chosen once, by
/// the boot CPU, for every CPU: all must be in the same mode.
static X2APIC: AtomicBool = AtomicBool::new(false);

/// IA32_APIC_BASE: bit 11 the APIC on, bit 10 x2APIC mode.
const APIC_BASE_MSR: u32 = 0x1B;
const APIC_ENABLED: u64 = 1 << 11;
const X2APIC_MODE: u64 = 1 << 10;

fn msr(register: u64) -> u32 {
    0x800 + (register >> 4) as u32
}

/// Whether this CPU has an x2APIC (CPUID 1, ECX bit 21).
pub fn x2apic_supported() -> bool {
    cpuid_arch::__cpuid(1).ecx & (1 << 21) != 0
}

/// Whether the firmware left this CPU's APIC in x2APIC mode - as it
/// must when there are ids above 254. Then it stays so: the way back to
/// xAPIC mode is through switching the APIC off.
pub fn firmware_chose_x2apic() -> bool {
    // SAFETY: IA32_APIC_BASE exists on every CPU with an APIC.
    x2apic_supported() && unsafe { super::mmu::read_msr(APIC_BASE_MSR) } & X2APIC_MODE != 0
}

/// Uses the x2APIC from now on, on this CPU and every one started after.
pub fn choose_x2apic() {
    X2APIC.store(true, Ordering::Relaxed);
    switch_this_cpu();
}

pub fn x2apic() -> bool {
    X2APIC.load(Ordering::Relaxed)
}

/// Puts this CPU's APIC in the mode chosen. xAPIC to x2APIC is one
/// write, with the APIC on (Intel SDM 3, 11.12.5).
fn switch_this_cpu() {
    if x2apic() {
        // SAFETY: x2APIC mode was chosen only where CPUID offers it, and
        // every CPU of a machine has the same APIC.
        unsafe {
            let base = super::mmu::read_msr(APIC_BASE_MSR);
            if base & X2APIC_MODE == 0 {
                super::mmu::write_msr(APIC_BASE_MSR, base | APIC_ENABLED | X2APIC_MODE);
            }
        }
    }
}

fn read(register: u64) -> u32 {
    if x2apic() {
        // SAFETY: an x2APIC register's MSR, in x2APIC mode.
        return unsafe { super::mmu::read_msr(msr(register)) } as u32;
    }
    let address = LOCAL_BASE.load(Ordering::Relaxed) + register;
    // SAFETY: init() mapped the register page uncached; register offsets
    // are fixed by the hardware.
    unsafe { (address as *const u32).read_volatile() }
}

fn write(register: u64, value: u32) {
    if x2apic() {
        // SAFETY: as for read.
        unsafe { super::mmu::write_msr(msr(register), u64::from(value)) };
        return;
    }
    let address = LOCAL_BASE.load(Ordering::Relaxed) + register;
    // SAFETY: as for read.
    unsafe { (address as *mut u32).write_volatile(value) };
}

/// Turns the local APIC on, with `spurious_vector` for the interrupts it
/// raises when it has nothing real to deliver.
///
/// # Safety
/// `base` must be an uncached mapping of the local APIC's registers.
pub unsafe fn init_local(base: u64, spurious_vector: u8) {
    LOCAL_BASE.store(base, Ordering::Relaxed);
    enable_local(spurious_vector);
}

/// Turns on the local APIC of the CPU this runs on. For every CPU after
/// the first, which finds the registers already mapped.
pub fn enable_local(spurious_vector: u8) {
    switch_this_cpu();
    write(TASK_PRIORITY, 0); // accept every priority
    write(LVT_ERROR, MASKED);
    write(LVT_TIMER, MASKED);
    write(SPURIOUS, SOFTWARE_ENABLE | u32::from(spurious_vector));
    pv_eoi_on_here();
}

/// Sends a non-maskable interrupt to the CPU whose local APIC id is
/// `apic_id`. Waits a little for it to leave this APIC, but not for
/// ever: the caller is stopping the system, and must not hang on the
/// way.
/// This CPU's performance-counter interrupt delivered as an NMI, not
/// masked (the NMI watchdog, nmi-watchdog-1). Written again in each such
/// NMI: some CPUs mask the entry when they deliver it (Intel SDM 3,
/// 20.6.3.5.8). Lock-free: an MSR or one register write - safe in an NMI.
pub fn performance_nmi() {
    // Delivery mode 100 (NMI), the mask bit (16) clear; the vector is
    // ignored for an NMI.
    write(LVT_PERFORMANCE, 0b100 << 8);
}

/// The performance-counter entry masked (nmi-watchdog-1's review: before
/// a hibernation image is restored, `watchdog::nmi_off_here`).
pub fn performance_masked() {
    write(LVT_PERFORMANCE, (0b100 << 8) | MASKED);
}

pub fn nmi(apic_id: u32) {
    if x2apic() {
        command(apic_id, kernel64::smp::nmi_message());
        return;
    }
    write(COMMAND_HIGH, kernel64::smp::destination(apic_id));
    write(COMMAND_LOW, kernel64::smp::nmi_message());
    for _ in 0..100_000 {
        if read(COMMAND_LOW) & SENDING == 0 {
            break;
        }
        core::hint::spin_loop();
    }
}

/// Sends `message` (see kernel64::smp) to the CPU whose local APIC id
/// is `apic_id`, and waits until it has left this APIC.
pub fn send(apic_id: u32, message: u32) {
    if x2apic() {
        command(apic_id, message);
        return;
    }
    // The high half first: writing the low half is what sends.
    write(COMMAND_HIGH, kernel64::smp::destination(apic_id));
    write(COMMAND_LOW, message);
    while read(COMMAND_LOW) & SENDING != 0 {
        core::hint::spin_loop();
    }
}

/// The x2APIC's command register: one MSR write sends, with the whole
/// 32-bit id; there is no "still sending" bit (SDM 3, 11.12.9).
fn command(apic_id: u32, message: u32) {
    // SAFETY: ICR's MSR, in x2APIC mode.
    unsafe { super::mmu::write_msr(msr(COMMAND_LOW), kernel64::smp::x2apic_command(apic_id, message)) };
}

pub fn local_id() -> u32 {
    if x2apic() {
        return read(ID); // all 32 bits
    }
    read(ID) >> 24
}

/// The same, or None before the registers are mapped - for a fault
/// report, which may be needed that early and must not fault itself.
pub fn local_id_if_mapped() -> Option<u32> {
    (LOCAL_BASE.load(Ordering::Relaxed) != 0 || x2apic()).then(local_id)
}

/// Ends the interrupt being handled on this CPU.
///
/// Where KVM's paravirtual end of interrupt is on (`pv_eoi_on_here`)
/// and KVM marked this interrupt as needing no write - bit 0 of this
/// CPU's word - clearing the bit is the whole end: KVM sees it at its
/// next look and ends the interrupt itself, with no VM exit. The bit is
/// tested and cleared in one instruction (`fetch_and`, a `lock and`
/// that hands back the old word), as KVM requires:
/// it may set it again for the next interrupt between any two
/// instructions. Otherwise the APIC is written, as on every PC.
pub fn end_of_interrupt() {
    if PV_EOI_ON.load(Ordering::Relaxed) && PV_EOI[super::cpu()].fetch_and(!PV_EOI_PENDING, Ordering::AcqRel) & PV_EOI_PENDING != 0 {
        return;
    }
    write(EOI, 0);
}

/// KVM's paravirtual end of interrupt (K252, sched-28): one word per
/// CPU, given to KVM by its physical address. A write of the APIC's EOI
/// register is a VM exit - about 10,400 cycles (3.6 us) on this PC's
/// nested KVM, measured in the sched-28 journal - and every interrupt
/// paid one: each tick, each device interrupt, each cross-CPU poke.
/// Each word on a cache line of its own (k252-wake-2): KVM sets a CPU's
/// as it injects, and the CPU clears it at the end - sixteen CPUs' words
/// to a line, each such write took the line from the others.
static PV_EOI: [Padded<AtomicU32>; kernel64::smp::MAX_CPUS] = [const { Padded::new(AtomicU32::new(0)) }; kernel64::smp::MAX_CPUS];
/// Bit 0 of a CPU's word: KVM injected an interrupt whose end may be
/// this bit cleared.
const PV_EOI_PENDING: u32 = 1;
/// Some CPU has given KVM its word: only then does `end_of_interrupt`
/// look at the words at all.
static PV_EOI_ON: AtomicBool = AtomicBool::new(false);

/// Whether KVM offers its paravirtual end of interrupt: asked at each
/// `pv_eoi_on_here` (a few CPUID instructions, only as a CPU starts).
fn kvm_has_pv_eoi() -> bool {
    use cpuid_arch::__cpuid;
    use kernel64::hypervisor::{self, Answer};
    let ask = |leaf| {
        let r = __cpuid(leaf); // CPUID exists on every x86_64 CPU
        Answer { eax: r.eax, ebx: r.ebx, ecx: r.ecx, edx: r.edx }
    };
    let top = ask(0x4000_0000);
    hypervisor::has_pv_eoi(ask(1).ecx, top, ask(hypervisor::KVM_FEATURES_LEAF))
}

/// Whether this kernel runs under KVM, and whether KVM says each vCPU
/// has a host CPU of its own (K252, k252-wake-1): the idle loop polls
/// before halting only with both, by default (`threads::decide_halt_poll`).
pub fn under_kvm() -> (bool, bool) {
    // CPUID by this file's alias, not core::arch::x86_64's: i686 builds
    // this file too (K175 - k252-wake-1's x86_64 name broke its build).
    use self::cpuid_arch::__cpuid;
    use kernel64::hypervisor::{self, Answer};
    let ask = |leaf| {
        let r = __cpuid(leaf); // CPUID exists on every x86_64 CPU, and every i686 one K175 runs on
        Answer { eax: r.eax, ebx: r.ebx, ecx: r.ecx, edx: r.edx }
    };
    let (ecx, top) = (ask(1).ecx, ask(0x4000_0000));
    (hypervisor::is_kvm(ecx, top), hypervisor::kvm_dedicated(ecx, top, ask(hypervisor::KVM_FEATURES_LEAF)))
}

/// Gives KVM this CPU's word, where KVM offers it: from `enable_local`,
/// so on every CPU as it starts and again after a suspend, when the
/// CPU comes back with its MSRs reset. The word is zeroed first: no
/// interrupt is in service here (the APIC was just set up, with
/// interrupts off), so no end is owed through it.
pub fn pv_eoi_on_here() {
    if !kvm_has_pv_eoi() {
        return;
    }
    let word = &PV_EOI[super::cpu()];
    word.store(0, Ordering::Release);
    let physical = super::mmu::kernel_physical(word.as_ptr() as u64);
    // SAFETY: KVM offers the MSR (the feature bit above). The word is a
    // static of the kernel's, 4-byte aligned as KVM requires, which
    // only KVM and this CPU's `end_of_interrupt` touch.
    unsafe { super::mmu::write_msr(kernel64::hypervisor::MSR_KVM_PV_EOI_EN, physical | 1) };
    if !PV_EOI_ON.swap(true, Ordering::AcqRel) {
        kprintln!("[apic] KVM's paravirtual end of interrupt: on (no VM exit to end an interrupt)");
    }
}

/// Takes this CPU's word back from KVM, before a jump into a hibernated
/// image (`hibernate::restore`): the image's pages overwrite this
/// kernel's, and KVM must not go on setting a bit in memory that is
/// then the image's. The image gives KVM its own word when it resumes:
/// hibernate's resume restarts the timer with
/// `platform::rearm_this_cpu`, whose `enable_local` ends in
/// `pv_eoi_on_here` (k245-user-1 and sched-28 merged, next-mak-1).
/// Interrupts are off, so no end is owed.
pub fn pv_eoi_off_here() {
    pv_eoi_off_this_cpu();
    // No CPU has a word now - the others gave theirs back as they were
    // parked for the restore (`suspend::stop_for_restore`, k245-smp-1):
    // `end_of_interrupt` writes the APIC until `pv_eoi_on_here` gives
    // one again.
    PV_EOI_ON.store(false, Ordering::Release);
}

/// This CPU's word taken back from KVM, the others' left as they are:
/// each CPU parked for a restore gives back its own (k245-smp-1), the
/// boot CPU last (`pv_eoi_off_here`). Interrupts off, no end owed.
pub fn pv_eoi_off_this_cpu() {
    if !PV_EOI_ON.load(Ordering::Acquire) {
        return;
    }
    // SAFETY: the MSR was written by `pv_eoi_on_here`, so KVM has it;
    // 0 turns it off.
    unsafe { super::mmu::write_msr(kernel64::hypervisor::MSR_KVM_PV_EOI_EN, 0) };
    PV_EOI[super::cpu()].store(0, Ordering::Release);
}

use kernel64::tscrate::{self, Source, Window};

/// One window measured against the PIT: its length in PIT clocks, and
/// how far the TSC and the APIC timer (bus clock / 16) counted.
///
/// # Safety
/// Interrupts disabled; uses PIT channel 2.
unsafe fn window(microseconds: u64) -> Window {
    write(TIMER_DIVIDE, DIVIDE_BY_16);
    write(LVT_TIMER, MASKED); // count, but raise nothing
    let (count, control) = pit::prepare(microseconds);
    // The start: the count loaded, the gate raised and the APIC timer
    // started, the TSC read on either side (tsc-3; `pit::prepare` says
    // why both the load and the gate are inside).
    let tsc_start = super::tsc();
    pit::begin(count, control);
    write(TIMER_INITIAL, u32::MAX);
    let started = super::tsc();
    let (tsc_end, end_gap, usual, longest) = pit::wait_timed(super::tsc);
    let remaining = read(TIMER_CURRENT);
    write(TIMER_INITIAL, 0); // stop
    Window {
        pit_clocks: tscrate::pit_clocks(count),
        // Each end taken at the middle of the time it is known to lie
        // in: the start somewhere between the two TSC reads around
        // `begin`, the end between the last two looks (tsc-3). What is
        // the same in every window cancels in `from_windows`'s
        // difference; this halves what is not.
        tsc: (tsc_end - end_gap / 2) - (tsc_start + (started - tsc_start) / 2),
        apic: u64::from(u32::MAX - remaining),
        start_gap: started - tsc_start,
        end_gap,
        usual,
        longest,
    }
}

/// One window timed by the TSC alone (K259): the APIC timer run for
/// `cycles` of a TSC whose rate is stated, with no PIT. The ratio of the
/// two counts is all `tscrate::bus_from_windows` uses; both counters run
/// on the host's clocks, so a stop in the middle changes both alike.
///
/// # Safety
/// Interrupts disabled.
unsafe fn tsc_window(cycles: u64) -> Window {
    write(TIMER_DIVIDE, DIVIDE_BY_16);
    write(LVT_TIMER, MASKED); // count, but raise nothing
    let start = super::tsc();
    write(TIMER_INITIAL, u32::MAX);
    let started = super::tsc();
    let mut last = started;
    while last - start < cycles {
        last = super::tsc();
    }
    let remaining = read(TIMER_CURRENT);
    let end = super::tsc();
    write(TIMER_INITIAL, 0); // stop
    Window {
        pit_clocks: 0,
        tsc: (last + (end - last) / 2) - (start + (started - start) / 2),
        apic: u64::from(u32::MAX - remaining),
        start_gap: started - start,
        end_gap: end - last,
        usual: 0,
        longest: 0,
    }
}

/// TSC-timed windows for a quick boot's bus clock: three of 3 ms, the
/// cleanest kept - 9 ms, where the PIT's windows take 90 ms and more.
const QUICK_US: u64 = 3_000;
const QUICK_WINDOWS: usize = 3;

/// Windows measured for `calibrate`: three short, three long, taken in
/// turn (a stretch of host load then spoils one of each, not all of
/// one). 90 ms in all - it was one window of 10 ms, too often wrong by
/// a thousand ppm and more under KVM (tsc-1; `kernel64::tscrate`).
pub const SHORT_US: u64 = 5_000;
pub const LONG_US: u64 = 25_000;
const EACH: usize = 3;
/// The most windows of each length taken, clean or not (tsc-3).
const TRIES: usize = 8;
/// And while no two clean windows of a length agree (`tscrate::
/// from_agreeing`, small-libc-clock-1), more, up to this many of each:
/// a host that delays every window a little needs a few more tries to
/// leave two alone. Up to 16 x 30 ms; a quiet host agrees in the first
/// three.
const AGREE_TRIES: usize = 16;

/// What the last calibration kept: windows taken of each length, clean
/// ones kept of each (short << 32 | long), and their spread in ppm.
static TRIED: AtomicU64 = AtomicU64::new(0);
static KEPT: AtomicU64 = AtomicU64::new(0);
static SPREAD: AtomicU64 = AtomicU64::new(0);
/// How closely the windows the PIT's rate came from agreed with another
/// of their length, in ppm (`tscrate::from_agreeing`); u64::MAX when
/// none did and the shortest of each was taken.
static AGREED: AtomicU64 = AtomicU64::new(u64::MAX);
/// Whether one of the lengths had no clean window at all (night-c2): what
/// was kept is then every window, spoilt ones too, and the PIT's rate is
/// only rough.
static ROUGH: AtomicBool = AtomicBool::new(false);

/// (windows taken of each length, clean short ones kept, clean long ones
/// kept, the spread of the kept ones' rates in ppm, whether a length had
/// no clean one, how closely the windows used agreed - None if none
/// did): for the boot log.
pub fn windows_kept() -> (u64, u64, u64, u64, bool, Option<u64>) {
    let kept = KEPT.load(Ordering::Relaxed);
    let agreed = Some(AGREED.load(Ordering::Relaxed)).filter(|&a| a != u64::MAX);
    (TRIED.load(Ordering::Relaxed), kept >> 32, kept & 0xFFFF_FFFF, SPREAD.load(Ordering::Relaxed), ROUGH.load(Ordering::Relaxed), agreed)
}

/// How fast the APIC timer and the TSC run, and where that was learnt:
/// (timer ticks per second, TSC cycles per second, source, what the PIT
/// measured when something else was believed).
///
/// `cross_check` false (a quick boot, `selftest=quick`, K259): when the
/// hypervisor or the CPU states the TSC's rate, it is believed without
/// the PIT's ~100 ms of windows beside it - the bus clock timed against
/// the TSC itself - and the PIT is not read (`windows_kept` says 0
/// taken). Nothing stated, the PIT is measured as ever: it is then the
/// only answer. Every boot with all its self-tests, as the tests boot,
/// keeps the cross-check (tsc-1).
///
/// # Safety
/// Interrupts disabled; uses PIT channel 2.
pub unsafe fn calibrate(cross_check: bool) -> (u64, u64, Source, Option<(u64, u64)>) {
    if !cross_check {
        if let Some(quick) = calibrate_stated() {
            TRIED.store(0, Ordering::Relaxed);
            KEPT.store(0, Ordering::Relaxed);
            SPREAD.store(0, Ordering::Relaxed);
            ROUGH.store(false, Ordering::Relaxed);
            AGREED.store(u64::MAX, Ordering::Relaxed);
            return quick;
        }
    }
    // Windows the vCPU was stopped in, at their start or end, are taken
    // again (tsc-3; `tscrate::Window::clean`), up to TRIES in all of
    // each length; if too few come clean, the best of what there is.
    // Then (small-libc-clock-1) until two clean ones of each length
    // agree, up to AGREE_TRIES: kept windows that were all delayed a
    // little - each clean by its gaps - gave a rate 1673 ppm off.
    let empty = Window { pit_clocks: 0, tsc: 0, apic: 0, start_gap: 0, end_gap: 0, usual: 0, longest: 0 };
    let (mut short, mut long) = ([empty; AGREE_TRIES], [empty; AGREE_TRIES]);
    let (mut kept_short, mut kept_long) = ([empty; AGREE_TRIES], [empty; AGREE_TRIES]);
    let (mut s, mut l, mut taken) = (0, 0, 0);
    loop {
        let done = if taken >= AGREE_TRIES {
            true
        } else if (s < EACH || l < EACH) && taken < TRIES || s == 0 || l == 0 {
            false
        } else {
            let short = tscrate::keep_clean(&short[..taken], &mut kept_short);
            let long = tscrate::keep_clean(&long[..taken], &mut kept_long);
            tscrate::from_agreeing(short, long).is_some()
        };
        if done {
            break;
        }
        short[taken] = window(SHORT_US);
        long[taken] = window(LONG_US);
        s += usize::from(short[taken].clean());
        l += usize::from(long[taken].clean());
        taken += 1;
    }
    let short = tscrate::keep_clean(&short[..taken], &mut kept_short);
    let long = tscrate::keep_clean(&long[..taken], &mut kept_long);
    TRIED.store(taken as u64, Ordering::Relaxed);
    ROUGH.store(s == 0 || l == 0, Ordering::Relaxed);
    KEPT.store((short.len() as u64) << 32 | long.len() as u64, Ordering::Relaxed);
    SPREAD.store(tscrate::spread_ppm(short).max(tscrate::spread_ppm(long)), Ordering::Relaxed);
    // Windows that agree if any two of each length do; else, as before,
    // the shortest of each (and the log says none agreed).
    let agreeing = tscrate::from_agreeing(short, long);
    AGREED.store(agreeing.map_or(u64::MAX, |(_, _, agreed)| agreed), Ordering::Relaxed);
    let measured = agreeing.map(|(bus, tsc, _)| (bus, tsc)).or_else(|| tscrate::from_windows(short, long));
    if let Some((bus, tsc)) = stated_frequencies() {
        return (bus, tsc, Source::Hypervisor, measured);
    }
    // KVM states no 0x4000_0010 unless QEMU is told the TSC's rate, but
    // its kvmclock page carries the rate it keeps time by (tsc-2). The
    // APIC timer's bus clock is still measured, against that rate.
    if let Some(tsc) = kvmclock_tsc() {
        if let Some(bus) = tscrate::bus_from_windows(tsc, &long) {
            return (bus, tsc, Source::KvmClock, measured);
        }
    }
    if let Some(tsc) = stated_tsc() {
        if let Some(bus) = tscrate::bus_from_windows(tsc, &long) {
            return (bus, tsc, Source::Cpuid15, measured);
        }
    }
    // The PIT's own answer; if even that failed (the windows did not
    // grow: a PIT that does not count), the longest window alone.
    let (bus, tsc) = measured.unwrap_or_else(|| {
        let w = long[0];
        let rate = |n: u64| n * tscrate::PIT_HZ / w.pit_clocks.max(1);
        (rate(w.apic), rate(w.tsc))
    });
    (bus, tsc, Source::Pit, None)
}

/// `calibrate` without the PIT (K259): the rates when something states
/// the TSC's, in the order `calibrate` believes them; None when nothing
/// does, or the TSC-timed windows did not count.
///
/// # Safety
/// Interrupts disabled.
unsafe fn calibrate_stated() -> Option<(u64, u64, Source, Option<(u64, u64)>)> {
    if let Some((bus, tsc)) = stated_frequencies() {
        return Some((bus, tsc, Source::Hypervisor, None));
    }
    let (tsc, source) = match kvmclock_tsc() {
        Some(tsc) => (tsc, Source::KvmClock),
        None => (stated_tsc()?, Source::Cpuid15),
    };
    let empty = Window { pit_clocks: 0, tsc: 0, apic: 0, start_gap: 0, end_gap: 0, usual: 0, longest: 0 };
    let mut windows = [empty; QUICK_WINDOWS];
    for window in windows.iter_mut() {
        *window = tsc_window(tsc / 1_000_000 * QUICK_US);
    }
    let bus = tscrate::bus_from_windows(tsc, &[tscrate::cleanest(&windows)?])?;
    Some((bus, tsc, source, None))
}

/// The pvclock page KVM fills for the boot CPU, while the rate is read
/// (tsc-2): KVM's own layout, `struct pvclock_vcpu_time_info`. 32 bytes,
/// aligned to 32 so that it never straddles a page.
#[repr(C, align(32))]
struct PvClock {
    version: u32,
    _pad0: u32,
    tsc_timestamp: u64,
    system_time: u64,
    tsc_to_system_mul: u32,
    tsc_shift: i8,
    flags: u8,
    _pad: [u8; 2],
}

static mut PVCLOCK: PvClock = PvClock {
    version: 0,
    _pad0: 0,
    tsc_timestamp: 0,
    system_time: 0,
    tsc_to_system_mul: 0,
    tsc_shift: 0,
    flags: 0,
    _pad: [0; 2],
};

/// Whether the last kvmclock page said the TSC is stable on every vCPU.
static KVMCLOCK_STABLE: AtomicBool = AtomicBool::new(false);

/// Whether kvmclock's page said the TSC runs alike on every vCPU (its
/// `PVCLOCK_TSC_STABLE` flag) - logged beside the rate.
pub fn kvmclock_stable() -> bool {
    KVMCLOCK_STABLE.load(Ordering::Relaxed)
}

/// The TSC's rate as KVM keeps time by it (tsc-2): registers a pvclock
/// page for this CPU (`MSR_KVM_SYSTEM_TIME_NEW`, its physical address
/// with bit 0 to enable), reads the scale once KVM has written it, and
/// lets the page go again. None where KVM does not offer kvmclock.
///
/// The clock itself stays the TSC, counted at this rate: the APIC's
/// TSC-deadline timer and every deadline are kept in TSC counts. With
/// the TSC stable (KVM's flag, logged), kvmclock is the TSC times this
/// scale, so the two keep the same time.
fn kvmclock_tsc() -> Option<u64> {
    use cpuid_arch::__cpuid;
    use kernel64::hypervisor::{self, Answer};
    let ask = |leaf| {
        let r = __cpuid(leaf); // CPUID exists on every x86_64 CPU
        Answer { eax: r.eax, ebx: r.ebx, ecx: r.ecx, edx: r.edx }
    };
    let top = ask(0x4000_0000);
    if !hypervisor::has_kvmclock(ask(1).ecx, top, ask(hypervisor::KVM_FEATURES_LEAF)) {
        return None;
    }
    let page = &raw mut PVCLOCK;
    let physical = super::mmu::kernel_physical(page as u64);
    // SAFETY: KVM offers the MSR (the feature bit above); the page is a
    // static of the kernel's, which KVM writes and nothing else touches.
    // The version is odd while KVM writes; read until it is even and
    // unchanged around the read.
    let (mul, shift, flags) = unsafe {
        super::mmu::write_msr(hypervisor::MSR_KVM_SYSTEM_TIME_NEW, physical | 1);
        let mut answer = None;
        for _ in 0..1000 {
            let before = core::ptr::read_volatile(&raw const (*page).version);
            core::sync::atomic::fence(Ordering::Acquire);
            let mul = core::ptr::read_volatile(&raw const (*page).tsc_to_system_mul);
            let shift = core::ptr::read_volatile(&raw const (*page).tsc_shift);
            let flags = core::ptr::read_volatile(&raw const (*page).flags);
            core::sync::atomic::fence(Ordering::Acquire);
            let after = core::ptr::read_volatile(&raw const (*page).version);
            if before == after && before & 1 == 0 && before != 0 {
                answer = Some((mul, shift, flags));
                break;
            }
            core::hint::spin_loop();
        }
        // Not kept: nothing reads the page after this.
        super::mmu::write_msr(hypervisor::MSR_KVM_SYSTEM_TIME_NEW, 0);
        answer?
    };
    KVMCLOCK_STABLE.store(flags & hypervisor::PVCLOCK_TSC_STABLE != 0, Ordering::Relaxed);
    hypervisor::pvclock_tsc_hz(mul, shift)
}

/// The TSC's frequency as the CPU states it: CPUID leaf 0x15, with leaf
/// 0x16's base frequency when no crystal is given
/// (`kernel64::tscrate::cpuid_15`). None on CPUs without the leaves
/// (AMD's; Intel's before Skylake) or when they are zeros.
pub fn stated_tsc() -> Option<u64> {
    use cpuid_arch::__cpuid;
    let highest = __cpuid(0).eax; // CPUID exists on every x86_64 CPU
    if highest < 0x15 {
        return None;
    }
    let leaf = __cpuid(0x15);
    let base = if highest >= 0x16 { __cpuid(0x16).eax } else { 0 };
    tscrate::cpuid_15(leaf.eax, leaf.ebx, leaf.ecx, base)
}

/// The same two numbers, when a hypervisor states them: VMware answers
/// CPUID leaf 0x4000_0010 with the TSC's frequency and the APIC timer's
/// input clock (`kernel64::hypervisor`, which decodes it). Linux reads
/// it too.
///
/// Why not just measure: under VMware the PIT is a poor ruler. Its
/// countdown, read back through port 0x61, ends early or late depending
/// on when the virtual CPU happens to run: two boots of one machine
/// measured the TSC at 3075 and at 11122 MHz. The hypervisor's number
/// is the one its virtual clocks actually run at.
pub fn stated_frequencies() -> Option<(u64, u64)> {
    use cpuid_arch::__cpuid;
    use kernel64::hypervisor::{self, Answer};
    let ask = |leaf| {
        let r = __cpuid(leaf); // CPUID exists on every x86_64 CPU
        Answer { eax: r.eax, ebx: r.ebx, ecx: r.ecx, edx: r.edx }
    };
    if !hypervisor::has_timing(ask(1).ecx, ask(0x4000_0000)) {
        return None;
    }
    let (tsc_hz, bus_hz) = hypervisor::timing(ask(hypervisor::TIMING_LEAF))?;
    // The timer counts the bus clock divided by 16 (`calibrate`,
    // `start_timer`): that is the rate its ticks are given in.
    Some((bus_hz / 16, tsc_hz))
}

/// Makes the timer one-shot, raising `vector` when a count set by
/// `set_timer` runs out. It was periodic until K24 (journal entry 128):
/// one-shot, it is set each time for the next tick or for a sleeper due
/// before it, whichever is first (platform.rs).
pub fn start_timer(vector: u8) {
    write(TIMER_DIVIDE, DIVIDE_BY_16);
    write(LVT_TIMER, u32::from(vector)); // mode bits 0: one-shot
}

/// Interrupts once, after `count` of the timer's steps (bus clock / 16),
/// instead of whenever the count set before would have run out.
pub fn set_timer(count: u32) {
    write(TIMER_INITIAL, count.max(1));
}

/// Stops the one-shot timer: an initial count of 0 (K72).
pub fn stop_timer() {
    write(TIMER_INITIAL, 0);
}

/// The timer's entry masked, whatever its mode (K256: a CPU about to
/// be switched off). `start_timer` writes it again.
pub fn mask_timer() {
    write(LVT_TIMER, MASKED);
    write(TIMER_INITIAL, 0);
}

/// This CPU's interrupt request register (IRR): the vectors accepted and
/// not yet taken, eight words of 32 (K256: what a CPU about to be
/// switched off still owes).
pub fn pending_vectors() -> [u32; 8] {
    core::array::from_fn(|i| read(IRR + 0x10 * i as u64))
}

/// One I/O APIC. Its registers sit behind a two-register window: write
/// the register number to IOREGSEL, then read or write IOWIN.
pub struct IoApic {
    base: u64,
    /// Its id (the MADT's): how the DMAR names it, for interrupt
    /// remapping (K27).
    pub id: u8,
    pub gsi_base: u32,
    pub inputs: u32,
}

/// An input routed the old way (compatibility format), as read back:
/// for interrupt remapping (K27) to give it an entry and rewrite it.
#[derive(Clone, Copy)]
pub struct Routed {
    pub input: u32,
    pub vector: u8,
    pub active_low: bool,
    pub level: bool,
    pub masked: bool,
    pub cpu: u8,
}

const IOREGSEL: u64 = 0x00;
const IOWIN: u64 = 0x10;
const IOAPICVER: u32 = 0x01;
const REDIRECTION_TABLE: u32 = 0x10;

impl IoApic {
    /// # Safety
    /// `base` must be an uncached mapping of an I/O APIC's registers.
    pub unsafe fn new(base: u64, id: u8, gsi_base: u32) -> IoApic {
        let mut io = IoApic { base, id, gsi_base, inputs: 0 };
        io.inputs = ((io.read(IOAPICVER) >> 16) & 0xFF) + 1;
        // Mask every input until a driver asks for one.
        for input in 0..io.inputs {
            io.write(REDIRECTION_TABLE + 2 * input, MASKED);
        }
        io
    }

    fn read(&self, register: u32) -> u32 {
        // SAFETY: `new`'s contract; the window protocol is two accesses.
        unsafe {
            ((self.base + IOREGSEL) as *mut u32).write_volatile(register);
            ((self.base + IOWIN) as *const u32).read_volatile()
        }
    }

    fn write(&self, register: u32, value: u32) {
        // SAFETY: as for read.
        unsafe {
            ((self.base + IOREGSEL) as *mut u32).write_volatile(register);
            ((self.base + IOWIN) as *mut u32).write_volatile(value);
        }
    }

    /// Every redirection entry (low, high), to put back after S3
    /// (suspend-1), when the IOAPIC has lost them all.
    pub fn entries(&self) -> alloc::vec::Vec<(u32, u32)> {
        (0..self.inputs).map(|i| (self.read(REDIRECTION_TABLE + 2 * i), self.read(REDIRECTION_TABLE + 2 * i + 1))).collect()
    }

    /// `entries` written back: the high half first, as `route` does.
    pub fn restore(&self, entries: &[(u32, u32)]) {
        for (i, &(low, high)) in (0u32..).zip(entries) {
            self.write(REDIRECTION_TABLE + 2 * i + 1, high);
            self.write(REDIRECTION_TABLE + 2 * i, low);
        }
    }

    pub fn handles(&self, gsi: u32) -> bool {
        (self.gsi_base..self.gsi_base + self.inputs).contains(&gsi)
    }

    /// Switches input `gsi` off (masked) or on, leaving where it goes
    /// as it is: for a level-triggered line, off from the moment it
    /// fires until its driver has dealt with the device (K15).
    pub fn set_masked(&self, gsi: u32, masked: bool) {
        let register = REDIRECTION_TABLE + 2 * (gsi - self.gsi_base);
        let low = self.read(register);
        self.write(register, if masked { low | 1 << 16 } else { low & !(1 << 16) });
    }

    /// Sends global interrupt `gsi` to `vector` on the CPU whose local
    /// APIC id is `cpu`, unmasked. With interrupt remapping on (K27):
    /// through an entry of the IOMMU's table, which names this I/O APIC
    /// as its only source; if none can be had, the input stays masked
    /// and the log says so.
    pub fn route(&self, gsi: u32, vector: u8, polarity: Polarity, trigger: Trigger, cpu: u8) {
        let input = gsi - self.gsi_base;
        if crate::iommu::remapping() {
            let routed = Routed {
                input,
                vector,
                active_low: polarity == Polarity::ActiveLow,
                level: trigger == Trigger::Level,
                masked: false,
                cpu,
            };
            match crate::iommu::io_apic_source(self.id).and_then(|source| crate::iommu::interrupt_entry(Some(self.id), source, cpu, vector, routed.level)) {
                // AMD-Vi: the entry's index is the vector, and the
                // redirection entry stays as it was - written below.
                Some(_) if !crate::iommu::rewrites_io_apics() => {}
                Some(index) => return self.write_remapped(routed, index),
                None => return kprintln!("[iommu] I/O APIC {} input {input}: no interrupt entry - left off", self.id),
            }
        }
        let mut low = u32::from(vector); // fixed delivery, physical destination
        if polarity == Polarity::ActiveLow {
            low |= 1 << 13;
        }
        if trigger == Trigger::Level {
            low |= 1 << 15;
        }
        // High half first: the entry goes live when the low half (with
        // the mask bit clear) is written.
        self.write(REDIRECTION_TABLE + 2 * input + 1, u32::from(cpu) << 24);
        self.write(REDIRECTION_TABLE + 2 * input, low);
    }

    /// Every input routed the old way: a vector set (inputs never
    /// routed hold only the mask bit, `new`'s), not yet remappable.
    pub fn routed(&self) -> Vec<Routed> {
        (0..self.inputs)
            .filter_map(|input| {
                let low = self.read(REDIRECTION_TABLE + 2 * input);
                let high = self.read(REDIRECTION_TABLE + 2 * input + 1);
                (low & 0xFF != 0 && high & 1 << 16 == 0).then_some(Routed {
                    input,
                    vector: low as u8,
                    active_low: low & 1 << 13 != 0,
                    level: low & 1 << 15 != 0,
                    masked: low & 1 << 16 != 0,
                    cpu: (high >> 24) as u8,
                })
            })
            .collect()
    }

    /// Input `input` off, whatever its format.
    pub fn mask_input(&self, input: u32) {
        let register = REDIRECTION_TABLE + 2 * input;
        self.write(register, self.read(register) | 1 << 16);
    }

    /// `routed`'s input through interrupt entry `index` (the remappable
    /// format), masked as `routed` says. High half first: it goes live
    /// with the low half.
    pub fn write_remapped(&self, routed: Routed, index: u16) {
        let (low, high) = kernel64::vtd::remapped_redirection(index, routed.vector, routed.active_low, routed.level, routed.masked);
        self.write(REDIRECTION_TABLE + 2 * routed.input, low | 1 << 16);
        self.write(REDIRECTION_TABLE + 2 * routed.input + 1, high);
        self.write(REDIRECTION_TABLE + 2 * routed.input, low);
    }
}
