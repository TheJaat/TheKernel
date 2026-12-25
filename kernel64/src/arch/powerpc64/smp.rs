//! The other CPUs: not started yet (K171's first step runs on one). On
//! pseries they wait in the firmware's hold until RTAS's start-cpu - the
//! next step's work.
//!
//! The machine is switched off (or reset) through RTAS: the run-time
//! services the firmware instantiated in the kernel's buffer
//! (firmware.rs), called in real mode, big-endian (entry.rs's
//! `rtas_call`), with a block of big-endian cells - the token, how many
//! inputs and outputs, the inputs, room for the outputs.

use core::sync::atomic::{AtomicBool, Ordering};

use kernel64::ppc64::{rtas_power_off, KERNEL_BASE};

static STOPPING: AtomicBool = AtomicBool::new(false);

/// Says how many CPUs are left in the firmware's hold.
///
/// # Safety
/// None needed: it starts nothing. (`unsafe` as on the other CPUs.)
pub unsafe fn start(cpus: u16) {
    let others = cpus.saturating_sub(1);
    if others > 0 {
        kprintln!("[smp] {others} more CPU(s) in the firmware's hold: left there - PowerPC64 runs on one CPU so far");
    }
}

pub fn release() {}

/// The state dump (K222): no NMI here, as on AArch64.
pub fn nmi_others_for_dump() -> bool {
    false
}

pub fn stop_others() {
    STOPPING.store(true, Ordering::Release);
}

pub fn stopping() -> bool {
    STOPPING.load(Ordering::Acquire)
}

/// RTAS's arguments and its stack: in the image, which real mode reaches
/// at its physical address.
#[repr(C, align(16))]
struct RtasPlace {
    args: [u32; 8],
    stack: [u8; 4096],
}
static mut RTAS_PLACE: RtasPlace = RtasPlace { args: [0; 8], stack: [0; 4096] };

/// Switches the machine off (RTAS's power-off) or resets it (its
/// system-reboot). A machine whose firmware offers neither stops this
/// CPU.
pub fn system_power(reset: bool) -> ! {
    super::disable_interrupts();
    let said = super::firmware::said();
    let token = if reset { said.reboot } else { said.power_off };
    if said.rtas_entry != 0 && token != 0 {
        let place = &raw mut RTAS_PLACE;
        // SAFETY: the only use of the place, on the only CPU running,
        // with interrupts off; RTAS reads and writes only the block and
        // its stack, both in the image.
        unsafe {
            let args = rtas_power_off(token);
            (&mut (*place).args)[..args.len()].copy_from_slice(&args);
            let block = (&raw const (*place).args) as u64 - KERNEL_BASE;
            let stack = ((&raw const (*place).stack) as u64 + 4096 - 112) - KERNEL_BASE;
            super::entry::rtas_call(block, said.rtas_entry, said.rtas_base, stack);
        }
    }
    kprintln!("[power] the machine could not be {}: the CPU stops here", if reset { "reset" } else { "switched off" });
    super::halt_forever()
}
