//! The other CPUs: not started yet (K170's first step runs on one).
//! QEMU's `virt` starts them parked in its boot ROM, waiting for a
//! mailbox write and an IPI (hw/loongarch/boot.c, `init_boot_rom`'s
//! slave loop) - the next step's work, with the IPI device.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use kernel64::devicetree::Machine;

static BOOT_CPU: AtomicU64 = AtomicU64::new(0);
static STOPPING: AtomicBool = AtomicBool::new(false);

/// The boot CPU's id (CSR CPUID), kept by `kernel_main`.
pub fn set_boot_hart(cpu: u64) {
    BOOT_CPU.store(cpu, Ordering::Relaxed);
}

/// The boot CPU's id (CSR CPUID): where the EIOINTC sends the devices'
/// interrupts (irqchip.rs).
pub fn boot_cpu() -> u64 {
    BOOT_CPU.load(Ordering::Relaxed)
}

/// The boot CPU's place in the tree's list of CPUs, 0 if not listed.
pub fn boot_place(machine: &Machine) -> usize {
    let boot = BOOT_CPU.load(Ordering::Relaxed);
    machine.cpus().iter().position(|&cpu| cpu == boot).unwrap_or(0)
}

/// Says how many CPUs are left asleep.
///
/// # Safety
/// None needed: it starts nothing. (`unsafe` as on the other CPUs.)
pub unsafe fn start(machine: &Machine) {
    let others = machine.cpu_count.saturating_sub(1);
    if others > 0 {
        kprintln!("[smp] {others} more CPU(s) in the tree: left asleep - LoongArch runs on one CPU so far");
    }
}

pub fn release() {}

/// The state dump (K222): no NMI here either, as on AArch64 - the
/// other CPUs are not asked, and the dump says so. (Added at night-b17's
/// merge of watchdog-1, which came before this port.)
pub fn nmi_others_for_dump() -> bool {
    false
}

pub fn stop_others() {
    STOPPING.store(true, Ordering::Release);
}

pub fn stopping() -> bool {
    STOPPING.load(Ordering::Acquire)
}

/// QEMU `virt`'s ACPI GED registers (hw/loongarch/virt.c,
/// `create_acpi_ged`: "ged regs used for reset and power down"), as its
/// device tree names them: `/poweroff` and `/reboot` are
/// `syscon-poweroff` and `syscon-reboot` on the `syscon` at 0x100e001c,
/// byte-wide - 0x34 written at offset 0 switches off, 0x42 at offset 2
/// resets (read from the tree QEMU 10.2.1 dumps, `-machine dumpdtb`).
/// The tree's own nodes are not read yet: these are QEMU's numbers.
pub const GED_REGISTERS: u64 = 0x100E_001C;
const SLEEP_CONTROL: u64 = 0;
const SLEEP_OFF: u8 = 0x34;
const RESET_REGISTER: u64 = 2;
const RESET_VALUE: u8 = 0x42;

/// Where the GED's registers are mapped: 0 until `map_power`.
static GED: AtomicU64 = AtomicU64::new(0);

/// Maps the GED's registers, for `system_power` - which may be called
/// where mapping would not be safe (a fatal fault).
pub fn map_power() {
    GED.store(crate::mm::map_mmio(GED_REGISTERS, RESET_REGISTER + 1), Ordering::Relaxed);
}

/// Switches the machine off, or resets it, through the GED. If it is not
/// mapped yet (or QEMU took no notice), the CPU stops.
pub fn system_power(reset: bool) -> ! {
    let ged = GED.load(Ordering::Relaxed);
    if ged != 0 {
        let (register, value) = if reset { (RESET_REGISTER, RESET_VALUE) } else { (SLEEP_CONTROL, SLEEP_OFF) };
        // SAFETY: the GED's byte-wide registers, mapped as device memory.
        unsafe { ((ged + register) as *mut u8).write_volatile(value) };
    }
    kprintln!("[power] the machine could not be {}: the CPU stops here", if reset { "reset" } else { "switched off" });
    super::halt_forever()
}
