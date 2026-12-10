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
use core::sync::atomic::{AtomicU64, AtomicU8, Ordering};

use kernel64::pci::{Address, ConfigSpace};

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

/// One PCI function's header (the first 64 bytes), as before the sleep.
struct Header {
    address: Address,
    words: [u32; 16],
}

fn save_pci(config: &mut super::pci::Config) -> Vec<Header> {
    kernel64::pci::scan(config)
        .into_iter()
        .map(|d| {
            let mut words = [0u32; 16];
            for (i, w) in words.iter_mut().enumerate() {
                *w = config.read32(d.address, (i * 4) as u8);
            }
            Header { address: d.address, words }
        })
        .collect()
}

/// The headers written back: the BARs and the rest first, the command
/// register (decoding, bus mastering) last, so a device decodes only
/// once its addresses are right. The ids and status are not written.
fn restore_pci(config: &mut super::pci::Config, saved: &[Header]) {
    for h in saved {
        for i in (4..16).rev() {
            config.write32(h.address, (i * 4) as u8, h.words[i]);
        }
        config.write32(h.address, 0x0C, h.words[3]);
        config.write32(h.address, 0x04, h.words[1] & 0xFFFF);
    }
}

/// Puts the machine in S3 with PM1 control's sleep types `types` (a,
/// b), and returns once it is back: the seconds slept. Err if it did
/// not sleep (and then nothing was lost).
///
/// # Safety
/// One CPU running; called from a thread with interrupts on (they are
/// turned off here, and back on before it returns).
pub unsafe fn sleep(types: (u8, u8), pm1a: u16, pm1b: u16, facs: u64) -> Result<u64, &'static str> {
    let control = |port: u16, typ: u8| {
        // SAFETY: PM1 control, the kernel's to read.
        kernel64::acpi::sleep_control(unsafe { super::port::inw(port) }, typ)
    };
    let mut plan = Sleep { pm1a, pm1b, value_a: control(pm1a, types.0), value_b: if pm1b != 0 { control(pm1b, types.1) } else { 0 } };
    let cr0: u64;
    let cr3: u64;
    let cr4: u64;
    // SAFETY: reading control registers.
    unsafe {
        core::arch::asm!("mov {}, cr0", out(reg) cr0, options(nomem, nostack));
        core::arch::asm!("mov {}, cr3", out(reg) cr3, options(nomem, nostack));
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
    let stack = (&raw const WAKE_STACK) as u64 + WAKE_STACK_BYTES as u64;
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
    let before_seconds = super::cmos::seconds();
    let were_enabled = super::disable_interrupts();
    let before_tsc = super::tsc();
    // SAFETY: interrupts off, one CPU (the caller's word); `enter`
    // switches nothing and returns only if the sleep did not happen.
    let result = unsafe { super::hibernate::save(enter, (&raw mut plan).cast()) };
    if result != super::hibernate::RESUMED {
        kernel64::acpi::set_waking_vector(facs_bytes(), 0);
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
        super::platform::rearm_after_sleep(&routes);
    }
    restore_pci(&mut config, &headers);
    kernel64::acpi::set_waking_vector(facs_bytes(), 0);
    super::restore_interrupts(were_enabled);
    Ok(slept)
}
