//! Suspend to RAM: ACPI S3 (K18, suspend-1), on one CPU.
//!
//! In S3 memory keeps its contents and everything else loses its state:
//! the CPU (it is reset), the interrupt controllers, the timers, the
//! serial port, and every device's PCI configuration (QEMU's wake is a
//! machine reset; a real board cuts their power). On the way back the
//! firmware jumps to the FACS's waking vector, in real mode. So:
//!
//! - **before:** what will be lost is read (the IOAPICs' entries, every
//!   PCI function's header, PAT, CR4 and XCR0), the waking vector set to
//!   the AP trampoline (smp.rs's `wake_trampoline`) with `s3_wake` as its
//!   entry, and the CPU's state saved by hibernation's `save` (power-4) -
//!   whose "copy" here is writing SLP_TYP and SLP_EN into PM1 control;
//! - **the wake:** the firmware runs the trampoline, which climbs to
//!   long mode and calls `s3_wake`, which puts back CR4 and XCR0 (the
//!   FPU state cannot be restored without them) and jumps to
//!   `hibernate_resume`: CR3, the GDT, IDT and TSS, the MSRs, the
//!   stack, and `save` returns RESUMED - here, in `sleep`;
//! - **after:** the TSC written back to what it was plus the time slept
//!   (the CMOS clock's seconds), so the clock and every deadline go on
//!   as they were, never backwards; COM1, the APICs, the timer, PAT and
//!   the PCI headers put back. The drivers are restarted by init (the
//!   power service asks: abi::power::WOKE), as after a resume (power-5).
//!
//! Linux does the same in arch/x86/kernel/acpi/wakeup_64.S and
//! drivers/pci (pci_save_state/pci_restore_state).

use alloc::vec::Vec;
use core::arch::global_asm;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};

use kernel64::pci::Address;

use super::mmu::read_msr;

/// CR0, CR4 and XCR0 before the sleep: `s3_wake` loads them first.
/// CR0 because the trampoline sets only PE and PG - write protection
/// (which copy-on-write relies on) and the FPU's bits are the kernel's.
#[no_mangle]
static S3_CR0: AtomicU64 = AtomicU64::new(0);
#[no_mangle]
static S3_CR4: AtomicU64 = AtomicU64::new(0);
#[no_mangle]
static S3_XCR0: AtomicU64 = AtomicU64::new(0);
#[no_mangle]
static S3_XSAVE: AtomicU8 = AtomicU8::new(0);
/// IA32_XSS before the sleep, and whether to write it back (the switch
/// saves with XSAVES, small-kernel-1): a reset clears it, and a block
/// holding a supervisor part that IA32_XSS lacks is a #GP for XRSTORS.
/// Today it is 0 (`xstate::SUPERVISOR`), as the reset leaves it; written
/// back anyway, so turning a part on needs nothing more here.
#[no_mangle]
static S3_XSS: AtomicU64 = AtomicU64::new(0);
#[no_mangle]
static S3_XSS_ON: AtomicU8 = AtomicU8::new(0);

/// The stack the trampoline calls `s3_wake` on: it switches to the
/// saved one at once (`hibernate_resume`), so a little is enough.
const WAKE_STACK_BYTES: usize = kernel64::memory::addr::PAGE_SIZE as usize;
static mut WAKE_STACK: [u128; WAKE_STACK_BYTES / 16] = [0; WAKE_STACK_BYTES / 16];

global_asm!(
    ".global s3_wake",
    "s3_wake:", // rdi: the CR3 to resume with (the trampoline's argument)
    "    mov rax, [rip + S3_CR0]",
    "    mov cr0, rax",
    "    mov rax, [rip + S3_CR4]",
    "    mov cr4, rax",
    "    cmp byte ptr [rip + S3_XSAVE], 0",
    "    je 1f",
    "    xor ecx, ecx",
    "    mov eax, [rip + S3_XCR0]",
    "    mov edx, [rip + S3_XCR0 + 4]",
    "    xsetbv",
    "    cmp byte ptr [rip + S3_XSS_ON], 0",
    "    je 1f",
    "    mov ecx, 0xDA0", // IA32_XSS
    "    mov eax, [rip + S3_XSS]",
    "    mov edx, [rip + S3_XSS + 4]",
    "    wrmsr",
    "1:  jmp hibernate_resume",
);

extern "C" {
    static s3_wake: u8;
}

/// PAT: the CPU's reset value is not the kernel's.
const PAT: u32 = 0x277;
const TSC: u32 = 0x10;

/// What `enter` needs: the ports and the values to write.
struct Sleep {
    pm1a: u16,
    pm1b: u16,
    value_a: u16,
    value_b: u16,
}

/// The "copy" `save` calls: the caches written back, then PM1b's value
/// and PM1a's - the machine stops in the write. If it is still running
/// after a moment, the sleep did not happen: 1.
extern "C" fn enter(sleep: *mut u8) -> u64 {
    // SAFETY: `sleep`'s pointer to a `Sleep`, live for the call.
    let sleep = unsafe { &*(sleep as *const Sleep) };
    // SAFETY: wbinvd and two port writes, on the one CPU, interrupts off.
    unsafe {
        core::arch::asm!("wbinvd", options(nostack));
        if sleep.pm1b != 0 {
            super::port::outw(sleep.pm1b, sleep.value_b);
        }
        super::port::outw(sleep.pm1a, sleep.value_a);
    }
    for _ in 0..100_000_000u64 {
        core::hint::spin_loop();
    }
    1
}

/// One PCI function's configuration (all 256 bytes: the header, and
/// the capabilities - MSI's address among them), as before the sleep;
/// and its power management, if it is an endpoint that has it (K83).
struct Header {
    address: Address,
    words: [u32; 64],
    pm: Option<kernel64::pci::PowerManagement>,
}

fn save_pci(config: &mut super::pci::Config) -> Vec<Header> {
    kernel64::pci::scan(config)
        .into_iter()
        .map(|d| Header {
            address: d.address,
            words: kernel64::pci::save_config(config, d.address),
            // Endpoints only: a bridge in D3hot would take the
            // functions behind it with it, before they are put there.
            pm: if d.header_type & 0x7F == 0 { kernel64::pci::power_management(config, d.address) } else { None },
        })
        .collect()
}

/// Every endpoint with power management to D3hot (devpower-1), as an
/// operating system does before S3 - the firmware may cut its power, and
/// a device asleep first stops cleanly. Interrupts off: busy-waits the
/// 10 ms once for all.
fn pci_to_sleep(config: &mut super::pci::Config, saved: &[Header]) -> usize {
    let mut asleep = 0;
    for h in saved {
        if let Some(pm) = &h.pm {
            if kernel64::pci::set_power_state(config, h.address, pm, kernel64::pci::D3HOT) {
                asleep += 1;
            }
        }
    }
    if asleep > 0 {
        super::delay_us(kernel64::pci::transition_wait_us(kernel64::pci::D0, kernel64::pci::D3HOT));
    }
    asleep
}

/// After the sleep (or when it did not happen): each endpoint back in
/// D0 (QEMU's reset put them there; a real board's may not have), the
/// 10 ms waited, then every function's configuration written back -
/// the capabilities, then the header with the command register last
/// (kernel64::pci::restore_config).
fn restore_pci(config: &mut super::pci::Config, saved: &[Header]) {
    let mut woke = false;
    for h in saved {
        if let Some(pm) = &h.pm {
            if kernel64::pci::power_state(config, h.address, pm) != kernel64::pci::D0 {
                kernel64::pci::set_power_state(config, h.address, pm, kernel64::pci::D0);
                woke = true;
            }
        }
    }
    if woke {
        super::delay_us(kernel64::pci::transition_wait_us(kernel64::pci::D3HOT, kernel64::pci::D0));
    }
    for h in saved {
        // Bus mastering as it was saved: only drivers' (`BusMaster`) and
        // the kernel's own were on by then - what the firmware left on
        // was switched off when the functions were offered.
        kernel64::pci::restore_config(config, h.address, &h.words, true);
    }
}

// ---- The other CPUs (suspend-2) ---------------------------------------
//
// Before the sleep each other CPU is sent PARK_VECTOR. In the handler
// (`park_here`, interrupts off - so it holds no IrqLock) it saves its
// state as hibernation saves the boot CPU's, into a context of its own
// (`hibernate::save_into`, with PAT, which S3 resets), says so, and
// halts with interrupts off: a known place, from which INIT moves it.
// After the wake the boot CPU starts each again by INIT-SIPI through the
// same trampoline it started through at boot, with `s3_ap_wake` as the
// entry and its context as the argument: its CR0/CR4/XCR0 (the boot
// CPU's - every CPU has the same), then `context_resume` - and
// `save_into` returns RESUMED in `park_here`, which takes the boot
// CPU's TSC (a handshake: the counters were reset), turns its APIC and
// timer on, and returns from the interrupt. The thread it interrupted
// goes on; the scheduler's per-CPU state was never touched.

const MAX_CPUS: usize = kernel64::smp::MAX_CPUS;
#[allow(clippy::declare_interior_mutable_const)]
static mut CONTEXTS: [super::hibernate::Context; MAX_CPUS] = [const { super::hibernate::Context::new() }; MAX_CPUS];
/// CPU `cpu`'s context (`cpu` < MAX_CPUS).
fn context_of(cpu: usize) -> *mut super::hibernate::Context {
    (&raw mut CONTEXTS).cast::<super::hibernate::Context>().wrapping_add(cpu.min(MAX_CPUS - 1))
}

/// How many CPUs have stopped; how many are back.
static PARKED: AtomicUsize = AtomicUsize::new(0);
/// Which have stopped, by number: those, and only those, are started
/// again (INIT to a CPU still running would reset it mid-thread).
static PARKED_SET: AtomicU64 = AtomicU64::new(0);
static BACK: AtomicUsize = AtomicUsize::new(0);
/// Sleeps (S3) the machine came back from (k256-offline-1's
/// `cpuoff=sleep` waits for one).
pub static SLEPT: AtomicUsize = AtomicUsize::new(0);
/// How many CPUs the last park passed over, switched off (K256).
static SKIPPED: AtomicUsize = AtomicUsize::new(0);
/// The TSC handshake: a CPU back from S3 asks (ASKED = its number + 1),
/// the boot CPU answers with its counter (TSC_NOW, then ANSWERED).
static ASKED: AtomicUsize = AtomicUsize::new(0);
static TSC_NOW: AtomicU64 = AtomicU64::new(0);
static ANSWERED: AtomicUsize = AtomicUsize::new(0);
/// How long each step may take before it is given up: 1 s.
const PARK_WAIT_US: u64 = 1_000_000;
/// The park is a hibernation restore's (k245-smp-1): this boot's memory
/// is about to be replaced, and each CPU, before it stops, takes back
/// from the machine what would go on writing to it or interrupt it -
/// KVM's paravirtual EOI word and the NMI watchdog's counter - as the
/// boot CPU does for itself in `hibernate::restore`.
static FOR_RESTORE: AtomicBool = AtomicBool::new(false);

global_asm!(
    ".global s3_ap_wake",
    "s3_ap_wake:", // rdi: this CPU's context (the trampoline's argument)
    "    mov rsi, rdi",
    "    mov rdi, [rsi + 8]", // its CR3
    "    mov rax, [rip + S3_CR0]",
    "    mov cr0, rax",
    "    mov rax, [rip + S3_CR4]",
    "    mov cr4, rax",
    "    cmp byte ptr [rip + S3_XSAVE], 0",
    "    je 1f",
    "    xor ecx, ecx",
    "    mov eax, [rip + S3_XCR0]",
    "    mov edx, [rip + S3_XCR0 + 4]",
    "    xsetbv",
    "    cmp byte ptr [rip + S3_XSS_ON], 0",
    "    je 1f",
    "    mov ecx, 0xDA0", // IA32_XSS
    "    mov eax, [rip + S3_XSS]",
    "    mov edx, [rip + S3_XSS + 4]",
    "    wrmsr",
    "1:  jmp context_resume",
);

extern "C" {
    static s3_ap_wake: u8;
}

/// The "copy" a parked CPU's `save_into` calls: its caches written
/// back, its stop said, and halted for good - until INIT.
extern "C" fn stop_here(_: *mut u8) -> u64 {
    // SAFETY: wbinvd, cli, hlt: this CPU's own.
    unsafe { core::arch::asm!("wbinvd", options(nostack)) };
    PARKED_SET.fetch_or(1 << super::cpu(), Ordering::AcqRel);
    PARKED.fetch_add(1, Ordering::AcqRel);
    loop {
        // SAFETY: as above; nothing but INIT moves it from here.
        unsafe { core::arch::asm!("cli", "hlt", options(nomem, nostack)) };
    }
}

// ---- The MSRs across the sleep (s3-msrs-1, K18) --------------------------
//
// S3 resets every CPU. What the wake's path puts back is spread over
// hibernation's context, the trampoline, this file and the APIC code,
// and one thing was in none of them: SPEC_CTRL, the kernel's guard
// against programs' branch guesses (spec.rs, enhanced IBRS), set once
// per CPU at its start - so after a wake the kernel ran unguarded while
// its boot line still said "kept from programs' guesses". Now each CPU
// notes `kernel64::acpi::S3_MSRS` before it sleeps, and after its wake
// puts SPEC_CTRL back as it was, asks for its HWP request again (also
// reset, and also never set again), reads the list once more and keeps
// what differs - which the boot CPU says, so a register some later
// change forgets to put back is seen in suspend64-test's log, not on a
// user's machine.

const CHECKED_MSRS: usize = kernel64::acpi::S3_MSRS.len();
#[allow(clippy::declare_interior_mutable_const)]
const NOTHING_NOTED: [AtomicU64; CHECKED_MSRS] = [const { AtomicU64::new(0) }; CHECKED_MSRS];
/// Each CPU's `S3_MSRS` before the sleep (0 for one not read).
static MSRS_BEFORE: [[AtomicU64; CHECKED_MSRS]; MAX_CPUS] = [NOTHING_NOTED; MAX_CPUS];
/// Each CPU's MSRs that differed after its wake and mending
/// (`kernel64::acpi::s3_msrs_changed`'s mask).
static MSRS_CHANGED: [AtomicU32; MAX_CPUS] = [const { AtomicU32::new(0) }; MAX_CPUS];
/// The CPUs that compared, by number (bit per CPU, the first 64).
static MSRS_COMPARED: AtomicU64 = AtomicU64::new(0);
/// The CPUs whose SPEC_CTRL the wake had changed, and that were put back.
static SPEC_CTRL_PUT_BACK: AtomicUsize = AtomicUsize::new(0);

/// This CPU's `S3_MSRS` now. SPEC_CTRL only on a CPU that has it.
fn read_checked_msrs() -> [u64; CHECKED_MSRS] {
    let spec_ctrl = super::spec::has_spec_ctrl();
    let mut values = [0; CHECKED_MSRS];
    for (i, (msr, _)) in kernel64::acpi::S3_MSRS.iter().enumerate() {
        if i != kernel64::acpi::S3_SPEC_CTRL || spec_ctrl {
            // SAFETY: architectural MSRs on x86-64, and SPEC_CTRL only
            // where CPUID says it is there.
            values[i] = unsafe { read_msr(*msr) };
        }
    }
    values
}

/// Before the sleep, on each CPU: its MSRs noted. And on a CPU about to
/// be switched off (K256, `cpu_quiet`), for `mend_after_start`.
pub(super) fn note_msrs(cpu: usize) {
    let cpu = cpu.min(MAX_CPUS - 1);
    for (slot, value) in MSRS_BEFORE[cpu].iter().zip(read_checked_msrs()) {
        slot.store(value, Ordering::Relaxed);
    }
}

/// After the wake, on each CPU, interrupts off, before it runs anything
/// else: SPEC_CTRL as it was, the HWP request asked for again, and the
/// noted MSRs compared.
fn mend_msrs(cpu: usize) {
    let cpu = cpu.min(MAX_CPUS - 1);
    let before: [u64; CHECKED_MSRS] = core::array::from_fn(|i| MSRS_BEFORE[cpu][i].load(Ordering::Relaxed));
    if super::spec::has_spec_ctrl() {
        let (msr, _) = kernel64::acpi::S3_MSRS[kernel64::acpi::S3_SPEC_CTRL];
        let was = before[kernel64::acpi::S3_SPEC_CTRL];
        // SAFETY: CPUID says SPEC_CTRL is there; the value is the one
        // this CPU had before the sleep.
        unsafe {
            if read_msr(msr) != was {
                super::mmu::write_msr(msr, was);
                SPEC_CTRL_PUT_BACK.fetch_add(1, Ordering::AcqRel);
            }
        }
    }
    crate::energies::apply_again(cpu);
    // IA32_PERF_CTL too (s3-perf-1): reset by the wake, while the
    // governor still takes its last write as in force and writes only
    // changes - so the CPU stayed at the wake's speed (the firmware's,
    // often the slowest or the fastest) until the load moved the choice.
    // Forgotten here, the next window writes the choice again; until
    // then its residency counts no entry, as for a table taken away.
    if kernel64::perf::GOVERNOR.forget(cpu) {
        kernel64::perf::RESIDENCY.switched(cpu, kernel64::perf::NONE, crate::threads::now_ns());
    }
    let changed = kernel64::acpi::s3_msrs_changed(&before, &read_checked_msrs());
    MSRS_CHANGED[cpu].store(changed, Ordering::Release);
    if cpu < 64 {
        MSRS_COMPARED.fetch_or(1 << cpu, Ordering::AcqRel);
    }
}

/// A CPU switched off and started again (K256, smp.rs's `come_back`),
/// interrupts off: what a wake mends (`mend_msrs`), against what it
/// noted as it went off - its comparison kept out of the next sleep's.
pub(super) fn mend_after_start(cpu: usize) {
    mend_msrs(cpu);
    if let Some(changed) = MSRS_CHANGED.get(cpu) {
        changed.store(0, Ordering::Release);
    }
    if cpu < 64 {
        MSRS_COMPARED.fetch_and(!(1 << cpu), Ordering::AcqRel);
    }
}

/// On the boot CPU, once every CPU is back: what the comparison found.
fn say_msrs(others: usize) {
    let put_back = SPEC_CTRL_PUT_BACK.swap(0, Ordering::AcqRel);
    if put_back > 0 {
        kprintln!("[acpi] suspend: SPEC_CTRL put back on {put_back} CPUs (the wake had reset it: the kernel's speculation guard was off)");
    }
    let compared = MSRS_COMPARED.swap(0, Ordering::AcqRel);
    let mut all = true;
    for cpu in 0..=others.min(63) {
        // One switched off (K256) was not parked, nor started again.
        if !crate::threads::answers(cpu) {
            continue;
        }
        if compared & (1 << cpu) == 0 {
            kprintln!("[acpi] suspend: CPU {cpu}'s MSRs not compared (not back)");
            all = false;
            continue;
        }
        let changed = MSRS_CHANGED[cpu].swap(0, Ordering::AcqRel);
        if changed != 0 {
            all = false;
            for name in kernel64::acpi::s3_msr_names(changed) {
                let i = kernel64::acpi::S3_MSRS.iter().position(|(_, n)| *n == name).unwrap_or(0);
                kprintln!("[acpi] suspend: CPU {cpu}'s {name} not as before the sleep: {:#x} before", MSRS_BEFORE[cpu][i].load(Ordering::Relaxed));
            }
        }
    }
    if all {
        let names = kernel64::acpi::S3_MSRS.iter().enumerate().filter(|(i, _)| *i != kernel64::acpi::S3_SPEC_CTRL || super::spec::has_spec_ctrl()).map(|(_, (_, n))| *n);
        let mut list = alloc::string::String::new();
        for (k, name) in names.enumerate() {
            if k > 0 {
                list.push_str(", ");
            }
            list.push_str(name);
        }
        kprintln!("[acpi] suspend: every CPU's MSRs as before the sleep ({list})");
    }
}

/// PARK_VECTOR's handler (platform.rs), on each CPU but the boot one.
pub fn park_here() {
    let cpu = super::cpu();
    if FOR_RESTORE.load(Ordering::Acquire) {
        // Nothing of this kernel's may be written by KVM, or an NMI be
        // raised here, once the image's pages are over it; and the
        // restore's INIT does not wait for either (k245-smp-1). Should
        // the park fail and this CPU be started again instead, its
        // return below gives both back (`rearm_this_cpu`, `nmi_forget_cpu`).
        super::apic::pv_eoi_off_this_cpu();
        super::watchdog::nmi_off_here(cpu);
    }
    note_msrs(cpu);
    // SAFETY: interrupts off (an interrupt handler); this CPU's context
    // is its own; `stop_here` does not return.
    let result = unsafe { super::hibernate::save_into(context_of(cpu), &[PAT], stop_here, core::ptr::null_mut()) };
    if result != super::hibernate::RESUMED {
        return;
    }
    // Back: the boot CPU's counter, as near as can be.
    ASKED.store(cpu + 1, Ordering::Release);
    let mut waited = 0;
    while ANSWERED.load(Ordering::Acquire) != cpu + 1 && waited < PARK_WAIT_US {
        super::delay_us(1);
        waited += 1;
    }
    // Taken only by a counter behind the boot CPU's (k245-smp-1): after
    // S3 every CPU's starts again from 0, but INIT - a hibernation's
    // park, and the restoring boot's - leaves it running, in step with
    // the boot CPU's since the power came on; taking the answer there
    // would only set this one back by the handshake's own latency. A
    // counter an emulator did reset with INIT is behind, and takes it.
    let boot_tsc = TSC_NOW.load(Ordering::Acquire);
    if ANSWERED.load(Ordering::Acquire) == cpu + 1 && super::tsc() < boot_tsc {
        // SAFETY: this CPU's TSC, set to the boot CPU's.
        unsafe { super::mmu::write_msr(TSC, boot_tsc) };
    }
    super::platform::rearm_this_cpu();
    // Its NMI watchdog set again at its next tick (k245-smp-1): S3 and
    // INIT both reset the local APIC, masking the counter's entry, while
    // NMI_ARMED still says it is set - so `nmi_arm_here` passed it over
    // for good, and this CPU went unwatched after its first park.
    super::watchdog::nmi_forget_cpu(cpu);
    // Before this CPU returns to the thread it interrupted (s3-msrs-1).
    mend_msrs(cpu);
    BACK.fetch_add(1, Ordering::AcqRel);
}

/// Waits (PARK_WAIT_US at most) until `counter` reaches `want`.
fn wait_until(counter: &AtomicUsize, want: usize) -> bool {
    let mut waited = 0;
    while counter.load(Ordering::Acquire) < want && waited < PARK_WAIT_US {
        super::delay_us(50);
        waited += 50;
    }
    counter.load(Ordering::Acquire) >= want
}

/// Starts parked CPU `cpu` again by INIT-SIPI (as `smp::start` does at
/// boot), answers its TSC handshake, and waits until it is back. On
/// the boot CPU, interrupts off.
fn unpark(cpu: usize, stack: u64) -> bool {
    let Some(apic_id) = super::smp::apic_id_of(cpu) else { return false };
    let Some(page) = super::smp::wake_trampoline(&raw const s3_ap_wake as u64, context_of(cpu) as u64, stack) else { return false };
    let Some(startup) = kernel64::smp::startup_message(page) else { return false };
    let back = BACK.load(Ordering::Acquire);
    super::apic::send(apic_id, kernel64::smp::init_message());
    super::delay_us(10_000);
    for _ in 0..2 {
        super::apic::send(apic_id, startup);
        super::delay_us(200);
    }
    let mut waited = 0;
    while ASKED.load(Ordering::Acquire) != cpu + 1 && waited < PARK_WAIT_US {
        super::delay_us(1);
        waited += 1;
    }
    if ASKED.load(Ordering::Acquire) == cpu + 1 {
        TSC_NOW.store(super::tsc(), Ordering::Release);
        ANSWERED.store(cpu + 1, Ordering::Release);
    }
    wait_until(&BACK, back + 1)
}

/// The other CPUs stopped (PARK_VECTOR), the IOAPICs' entries all sent
/// to this one first. Err if one does not stop within PARK_WAIT_US - it
/// may be waiting, its interrupts off, for this one, whose interrupts
/// are off too: then those that did stop are started again, and the
/// machine stays up.
///
/// A CPU switched off (K256) is passed over: it is in INIT's wait for a
/// SIPI already, has nothing to save, and is not started again after -
/// `unpark_others` starts only those that parked; it stays off until it
/// is brought back. One part way off or back is refused: it may be
/// halted with its interrupts off any moment.
fn park_others(others: usize, stack: u64, routes: &[Vec<(u32, u32)>]) -> Result<(), &'static str> {
    let Ok((parking, off)) = crate::threads::to_park(others) else {
        return Err("a CPU is being switched off or started again");
    };
    PARKED.store(0, Ordering::Release);
    PARKED_SET.store(0, Ordering::Release);
    super::platform::route_all_to(super::apic::local_id());
    let message = kernel64::smp::interrupt_message(super::platform::PARK_VECTOR);
    for cpu in parking.iter() {
        if let Some(id) = super::smp::apic_id_of(cpu) {
            super::apic::send(id, message);
        }
    }
    SKIPPED.store(off, Ordering::Release);
    if off > 0 {
        kprintln!("[acpi] {off} CPU(s) switched off (K256): not parked, and not woken after");
    }
    if wait_until(&PARKED, parking.len()) {
        return Ok(());
    }
    unpark_others(stack);
    super::platform::restore_routes(routes);
    Err("the other CPUs did not all stop (those that did were started again)")
}

/// Every parked CPU started again.
fn unpark_others(stack: u64) {
    let set = PARKED_SET.swap(0, Ordering::AcqRel);
    for cpu in (1..MAX_CPUS.min(64)).filter(|&c| set & (1 << c) != 0) {
        if !unpark(cpu, stack) {
            kprintln!("[acpi] suspend: CPU {cpu} did not come back");
        }
    }
}

/// CR0, CR4 and XCR0 kept for `s3_wake` and `s3_ap_wake`: every CPU
/// started again from the trampoline loads them first.
fn note_control() {
    let cr0: u64;
    let cr4: u64;
    // SAFETY: reading control registers.
    unsafe {
        core::arch::asm!("mov {}, cr0", out(reg) cr0, options(nomem, nostack));
        core::arch::asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack));
    }
    S3_CR0.store(cr0, Ordering::Relaxed);
    S3_CR4.store(cr4, Ordering::Relaxed);
    const CR4_OSXSAVE: u64 = 1 << 18;
    if cr4 & CR4_OSXSAVE != 0 {
        let (lo, hi): (u32, u32);
        // SAFETY: XGETBV 0 with OSXSAVE set.
        unsafe { core::arch::asm!("xgetbv", in("ecx") 0, out("eax") lo, out("edx") hi, options(nomem, nostack)) };
        S3_XCR0.store(u64::from(hi) << 32 | u64::from(lo), Ordering::Relaxed);
        S3_XSAVE.store(1, Ordering::Relaxed);
    }
    if super::context::uses_xsaves() {
        // SAFETY: the CPU has XSAVES (the switch uses it), so IA32_XSS.
        S3_XSS.store(unsafe { super::mmu::read_msr(0xDA0) }, Ordering::Relaxed);
        S3_XSS_ON.store(1, Ordering::Relaxed);
    }
}

/// The top of the stack the trampoline enters the kernel on.
fn wake_stack() -> u64 {
    (&raw const WAKE_STACK) as u64 + WAKE_STACK_BYTES as u64
}

// ---- Hibernation with more than one CPU (k245-smp-1, K245) --------------
//
// A snapshot is a copy of memory that nothing changes while it is made.
// With one CPU, interrupts off on it were enough; with more, the others
// are parked as for S3 (`park_others`): each saves its state into its
// context - in memory, so in the copy - and halts with interrupts off,
// holding no IrqLock. The boot CPU copies, then starts them again by
// INIT-SIPI (`unpark_others`), as after S3's wake. When a later boot
// restores the image, the image's kernel goes on from the same point:
// its PARKED_SET says which CPUs it parked, and it starts each of them
// the same way - each comes back in `park_here` and returns to the
// thread it interrupted.
//
// The boot that restores may run several CPUs too, and they must be
// out of the way before the trampoline copies the image over their
// code, stacks and page tables. Halted with `hlt` is not enough: an
// NMI or an SMI returns from the `hlt` into whatever the copy has put
// there, and any TLB miss walks tables being overwritten. So each is
// parked (FOR_RESTORE: it also hands back KVM's EOI word and stops its
// NMI counter), then sent INIT: in INIT's wait-for-SIPI state a CPU runs
// nothing, reads no memory and takes no interrupt - and the image's
// kernel moves it from there with its own INIT-SIPI. Linux puts its
// CPUs in INIT before a kexec for the same reason (2023: "x86/smp: Put
// CPUs into INIT on shutdown if possible").

/// What `park_for_snapshot` changed, for `unpark_after_snapshot`. Kept
/// on the snapshot's stack, so in the image too: its resume puts back
/// what the snapshot's boot had.
pub struct Parked {
    others: usize,
    routes: Vec<Vec<(u32, u32)>>,
}

/// The other CPUs parked for a snapshot, if there are any: Err if one
/// did not stop within PARK_WAIT_US (those that did are running again,
/// and the interrupts go where they went).
///
/// # Safety
/// On the boot CPU, interrupts off; the caller copies nothing that a
/// parked CPU must change, and calls `unpark_after_snapshot` after.
pub unsafe fn park_for_snapshot() -> Result<Parked, &'static str> {
    if super::cpu() != 0 {
        return Err("not on the boot CPU");
    }
    // As `sleep` (k221-rest-2's eighth and ninth reviews): the image
    // would wake on units the restoring kernel set up with its own
    // tables, not these.
    if iommu_on() {
        return Err("an IOMMU unit translates or remaps interrupts, and its state is not put back after a restore yet - no snapshot");
    }
    let others = crate::threads::cpus() - 1;
    if others == 0 {
        return Ok(Parked { others, routes: Vec::new() });
    }
    note_control();
    FOR_RESTORE.store(false, Ordering::Release);
    let routes = super::platform::save_for_sleep();
    park_others(others, wake_stack(), &routes)?;
    Ok(Parked { others, routes })
}

/// Every CPU `park_for_snapshot` parked started again, and the
/// interrupts sent where they went: once the copy is made, and again
/// when a later boot has restored the image. How many came back.
///
/// # Safety
/// On the boot CPU, interrupts off, the frames' lock not held (a CPU
/// started again may need it at once, and the trampoline's tables may
/// be made here).
pub unsafe fn unpark_after_snapshot(parked: &Parked) -> usize {
    if parked.others == 0 {
        return 0;
    }
    let before = BACK.load(Ordering::Acquire);
    unpark_others(wake_stack());
    super::platform::restore_routes(&parked.routes);
    BACK.load(Ordering::Acquire) - before
}

/// Before a hibernation's restore replaces this boot's memory: every
/// other CPU parked, then sent INIT, so that none runs, reads memory or
/// takes an interrupt while the image is copied over this kernel. Err,
/// with every CPU running again, if one did not stop.
///
/// # Safety
/// On the boot CPU, interrupts off, with nothing left to do but the
/// restore: after Ok no other CPU runs again in this boot.
pub unsafe fn stop_for_restore() -> Result<(), &'static str> {
    if super::cpu() != 0 {
        return Err("not on the boot CPU");
    }
    // Refused while this boot's IOMMU translates or remaps (k221-rest-2's
    // ninth review): the units would go on walking this boot's root and
    // interrupt tables, which the image overwrites, and the image's
    // kernel would find units it did not set up. This boot goes on
    // instead, the image left as it is.
    if iommu_on() {
        return Err("an IOMMU unit translates or remaps interrupts here, and the image would overwrite its tables - this boot goes on");
    }
    let others = crate::threads::cpus() - 1;
    if others == 0 {
        return Ok(());
    }
    // Should the park fail, the CPUs that did stop are started again
    // through the trampoline, which needs these as after S3.
    note_control();
    FOR_RESTORE.store(true, Ordering::Release);
    let routes = super::platform::save_for_sleep();
    let parked = park_others(others, wake_stack(), &routes);
    FOR_RESTORE.store(false, Ordering::Release);
    parked?;
    let set = PARKED_SET.load(Ordering::Acquire);
    for cpu in (1..MAX_CPUS.min(64)).filter(|&c| set & (1 << c) != 0) {
        if let Some(id) = super::smp::apic_id_of(cpu) {
            super::apic::send(id, kernel64::smp::init_message());
        }
    }
    // INIT is taken at once; the wait is the one the Intel manual asks
    // for after it, before anything else is sent - here, before the
    // copy starts writing.
    super::delay_us(10_000);
    Ok(())
}

/// Whether any IOMMU unit translates DMA or remaps interrupts: S3, a
/// snapshot and a restore are then refused (k221-rest-2's eighth and
/// ninth reviews). VT-d's interrupt remapping (IRE) is on from early in
/// the boot and stays on when `enable` fails to turn translation on.
pub fn iommu_on() -> bool {
    crate::iommu::translating_any() || crate::iommu::remapping()
}

/// Puts the machine in S3 with PM1 control's sleep types `types` (a,
/// b), and returns once it is back: the seconds slept. Err if it did
/// not sleep (and then nothing was lost).
///
/// # Safety
/// On the boot CPU (the one the firmware wakes), from a thread with
/// interrupts on (they are turned off here, and back on before it
/// returns). The other CPUs are parked and started again here.
pub unsafe fn sleep(types: (u8, u8), pm1a: u16, pm1b: u16, facs: u64) -> Result<u64, &'static str> {
    if super::cpu() != 0 {
        return Err("not on the boot CPU");
    }
    // Refused while an IOMMU translates or remaps interrupts
    // (k221-rest-2's eighth and ninth reviews): the firmware resets the
    // units on the wake, nothing puts them back yet (root tables,
    // queues, interrupt tables, translation), and the devices' bus
    // mastering, restored with their configuration, would then reach
    // all of memory, their interrupts no longer remapped.
    if iommu_on() {
        return Err("an IOMMU unit translates or remaps interrupts, and its state is not put back after a wake yet - not suspended");
    }
    let others = crate::threads::cpus() - 1;
    let control = |port: u16, typ: u8| {
        // SAFETY: PM1 control, the kernel's to read.
        kernel64::acpi::sleep_control(unsafe { super::port::inw(port) }, typ)
    };
    let mut plan = Sleep { pm1a, pm1b, value_a: control(pm1a, types.0), value_b: if pm1b != 0 { control(pm1b, types.1) } else { 0 } };
    let cr3: u64;
    // SAFETY: reading a control register.
    unsafe { core::arch::asm!("mov {}, cr3", out(reg) cr3, options(nomem, nostack)) };
    note_control();
    FOR_RESTORE.store(false, Ordering::Release);
    let stack = wake_stack();
    let Some(page) = super::smp::wake_trampoline(&raw const s3_wake as u64, cr3, stack) else {
        return Err("no page below 1 MiB, or no memory, for the waking code");
    };
    let page = u32::try_from(page).map_err(|_| "the waking page is above 4 GiB")?;
    // The FACS: firmware memory, through the direct map.
    let facs_bytes = || {
        // SAFETY: the FACS the FADT names, 64 bytes at least (its
        // length is checked by `set_waking_vector`'s signature test).
        unsafe { core::slice::from_raw_parts_mut(kernel64::memory::addr::phys_to_virt(kernel64::memory::addr::PhysAddr::new(facs)).as_mut_ptr::<u8>(), 64) }
    };
    if !kernel64::acpi::set_waking_vector(facs_bytes(), page) {
        return Err("the FADT's FACS is not a FACS");
    }

    let mut config = super::pci::Config;
    let headers = save_pci(&mut config);
    let routes = super::platform::save_for_sleep();
    // SAFETY: PAT is architectural on x86-64.
    let pat = unsafe { read_msr(PAT) };
    MSRS_COMPARED.store(0, Ordering::Release);
    note_msrs(0);
    let before_seconds = super::cmos::seconds();
    let were_enabled = super::disable_interrupts();
    if others > 0 {
        if let Err(why) = park_others(others, stack, &routes) {
            kernel64::acpi::set_waking_vector(facs_bytes(), 0);
            super::restore_interrupts(were_enabled);
            return Err(why);
        }
    }
    // The devices to D3hot (K83), now that nothing runs to use them.
    let asleep = pci_to_sleep(&mut config, &headers);
    // The watchdog held: nobody feeds it asleep, and one the firmware
    // runs may count on through the sleep (watchdog-wdat-1).
    super::watchdog::hold();
    let before_tsc = super::tsc();
    // SAFETY: interrupts off, one CPU (the caller's word); `enter`
    // switches nothing and returns only if the sleep did not happen.
    let result = unsafe { super::hibernate::save(enter, (&raw mut plan).cast()) };
    if result != super::hibernate::RESUMED {
        kernel64::acpi::set_waking_vector(facs_bytes(), 0);
        restore_pci(&mut config, &headers);
        unpark_others(stack);
        super::platform::restore_routes(&routes);
        super::watchdog::feed();
        super::restore_interrupts(were_enabled);
        return Err("the machine did not go to sleep (PM1 control was written, and it ran on)");
    }
    // Back: the serial line first, so that what follows can be said.
    super::serial::init();
    let slept = match (before_seconds, super::cmos::seconds()) {
        (Some(a), Some(b)) => b.saturating_sub(a),
        _ => 0,
    };
    // SAFETY: the one CPU; the TSC set forward, never back: the clock
    // and every deadline in TSC steps go on from where they were.
    unsafe {
        super::mmu::write_msr(TSC, before_tsc + slept * super::platform::tsc_hz());
        super::mmu::write_msr(PAT, pat);
        super::platform::rearm_after_sleep();
    }
    // SPEC_CTRL and the rest (s3-msrs-1), before anything else runs here.
    mend_msrs(0);
    // Every function's configuration written back before any other CPU
    // runs again (suspend-lines-1). A started CPU goes straight back to
    // the thread it was parked in, and user space has no freezer: a
    // driver there touched its device while its BARs did not decode -
    // vconsole, with 4 CPUs, read a status of 0 and an offer of no
    // features, and init gave up on it after five restarts, its log
    // lines lost (suspend64-test's boot 3, full-1222). Done here, with
    // the others still parked, as `pci_to_sleep` was before the sleep:
    // the same locks, the same one CPU.
    restore_pci(&mut config, &headers);
    // The other CPUs, one after another, each taking this one's TSC;
    // then the interrupts sent where they went before.
    let back_before = BACK.load(Ordering::Acquire);
    unpark_others(stack);
    let back = BACK.load(Ordering::Acquire) - back_before;
    super::platform::restore_routes(&routes);
    // The MSI-X tables, in the devices' BARs, which the configuration
    // written back does not hold (crate::devices::restore_msix).
    let entries = crate::devices::restore_msix();
    kernel64::acpi::set_waking_vector(facs_bytes(), 0);
    // The chipset's registers are placed again: its watchdog too.
    super::watchdog::arm_again();
    super::restore_interrupts(were_enabled);
    kprintln!("[acpi] suspend: {entries} MSI-X entries written again");
    if others > 0 {
        let off = SKIPPED.swap(0, Ordering::AcqRel);
        if off > 0 {
            kprintln!("[acpi] suspend: {back} of {} other CPUs parked and started again; {off} switched off, left off (K256)", others - off);
        } else {
            kprintln!("[acpi] suspend: {back} of {others} other CPUs parked and started again");
        }
    }
    kprintln!("[acpi] suspend: {asleep} PCI devices were put in D3hot, and every function's configuration written back");
    say_msrs(others);
    SLEPT.fetch_add(1, Ordering::AcqRel);
    Ok(slept)
}
