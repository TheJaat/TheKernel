//! The architecture layer.
//!
//! The rest of the kernel calls only what is re-exported here, never an
//! arch module directly. Adding AArch64 means adding `arch/aarch64/`
//! with the same functions - and nothing outside `arch/` changes.
//!
//! What each function must do, what `arch/` may call back, what is still
//! per CPU outside it, and a checklist for a new CPU: TheTaaJ's
//! `docs/port-contract.md` (K160).

/// `context::switch`'s `skip`: the leaving thread's vector registers are
/// not saved, or the arriving thread's not loaded - for a kernel thread,
/// which never runs code that uses them (the kernel's targets have no
/// FP or SIMD instructions, outside `context`). Its frame keeps the
/// same layout; only the save or the load is left out, and the CPU
/// keeps the last program thread's registers, saved when it left.
/// A kernel thread made by `threads::spawn_fp` (the FP self-test's) is
/// not skipped: it uses them.
pub const SKIP_SAVE: u64 = 1;
pub const SKIP_LOAD: u64 = 2;

// The interrupt controller and the timer, behind one interface (K165):
// each CPU's `interrupt_controller()` and `timer()` give them.
pub mod irq;

#[cfg(target_arch = "x86_64")]
mod x86_64;

#[cfg(target_arch = "x86_64")]
pub use self::x86_64::{
    breakpoint, clock, clock_hz, cmos, can_power_off, cpu_back, cpu_leaving, cpu_quiet, cpu_unquiet, power_off, power_on, wait_until_off, debugregs, idt, hardware_random, hardware_random_name, console_write, console_write_bytes, console_empty, console_room, console_transmit_interrupt, console_fill, cpu, disable_interrupts, frame_pointer, enable_interrupts, halt_forever, init_cpu,
    init_early_console, interrupt_controller, mmu, pci, platform, context, syscall, restore_interrupts, set_io_bitmap, smp, spec, split, stop_other_cpus,
    energy, hibernate, suspend, thermal, timer, timer_resume_ticks, timer_stop_ticks, timer_wake_by, wait_for_interrupt, dma_sync, wire_pci, watchdog,
};

// The idle loop's halt (K?-cpu2-idle): a line of its own, so that
// branches adding to the list above do not meet it.
#[cfg(target_arch = "x86_64")]
pub use self::x86_64::halt_masked;
// The idle loop's deeper states (idle-loop-1, K157): x86 only; AArch64
// keeps `wfi`.
#[cfg(target_arch = "x86_64")]
pub use self::x86_64::{monitor, mwait_masked, time_to_timer_us, tsc};
// KVM's paravirtual end of interrupt, taken back and given again
// around a hibernated image's restore (sched-28).
#[cfg(target_arch = "x86_64")]
pub use self::x86_64::pv_eoi_off_here;

#[cfg(all(target_arch = "x86_64", feature = "fault-tests"))]
pub use self::x86_64::fault_tests;

#[cfg(all(target_arch = "x86_64", feature = "gdb-stub"))]
pub use self::x86_64::gdb;

// AArch64 exports only what it has so far. The list grows towards the
// one above as the port goes on; when the two are the same, nothing
// outside `arch/` will know which CPU it runs on.
#[cfg(target_arch = "aarch64")]
mod aarch64;

#[cfg(target_arch = "aarch64")]
pub use self::aarch64::{
    breakpoint, clock, clock_hz, console_write, console_write_bytes, console_empty, console_room, console_transmit_interrupt, console_fill, context, cpu, can_power_off, cpu_back, cpu_leaving, cpu_quiet, cpu_unquiet, power_off, power_on, wait_until_off, debugregs, hardware_random, hardware_random_name, device_interrupts, device_tree, wire_pci,
    disable_interrupts,
    enable_interrupts, frame_pointer, halt_forever, init_cpu, init_early_console, init_interrupts, interrupt_controller, mmu, pl031_seconds, pl031_set, report, restore_interrupts,
    selftest_interrupts, set_io_bitmap, smp, spec, stop_other_cpus, syscall, energy, thermal, timer, timer_resume_ticks, timer_stop_ticks, timer_wake_by, wait_for_interrupt, pci, dma_sync, watchdog,
};

#[cfg(target_arch = "aarch64")]
pub use self::aarch64::halt_masked;

#[cfg(all(target_arch = "aarch64", feature = "fault-tests"))]
pub use self::aarch64::fault_tests;

// The ID registers as programs see them (K181), for CPU_FEATURES too
// (hwcap-1): a line of its own, so branches adding to the list above do
// not meet it.
#[cfg(target_arch = "aarch64")]
pub use self::aarch64::id_registers;

#[cfg(any(target_arch = "riscv64", target_arch = "riscv32"))]
mod riscv64;

// RISC-V 64 (K169): as far as the port has come - every hart, user mode
// in the kernel (no programs built for it yet).
#[cfg(any(target_arch = "riscv64", target_arch = "riscv32"))]
pub use self::riscv64::{
    breakpoint, clock, clock_hz, console_write, console_write_bytes, console_empty, console_room, console_transmit_interrupt, console_fill, context, cpu, can_power_off, cpu_back, cpu_leaving, cpu_quiet, cpu_unquiet, power_off, power_on, wait_until_off, hardware_random, hardware_random_name, device_interrupts, device_tree,
    disable_interrupts, dma_sync, enable_interrupts, frame_pointer, goldfish_seconds, halt_forever, init_cpu, init_early_console, init_interrupts, interrupt_controller, mmu, pci, report, restore_interrupts,
    selftest_interrupts, set_io_bitmap, smp, spec, stop_other_cpus, syscall, energy, thermal, timer, timer_resume_ticks, timer_stop_ticks, timer_wake_by, wait_for_interrupt, wire_pci, watchdog,
};

// The idle loop's halt (K?-cpu2-idle, `sched-13`): a line of its own,
// as for the other two CPUs.
#[cfg(any(target_arch = "riscv64", target_arch = "riscv32"))]
pub use self::riscv64::halt_masked;

#[cfg(all(any(target_arch = "riscv64", target_arch = "riscv32"), feature = "fault-tests"))]
pub use self::riscv64::fault_tests;

#[cfg(target_arch = "loongarch64")]
mod loongarch64;

// LoongArch64 (K170): its first step - one CPU, the timer, threads; no
// programs or device interrupts yet. The same list as RISC-V's, but the
// Goldfish clock (none on LoongArch's `virt`).
#[cfg(target_arch = "loongarch64")]
pub use self::loongarch64::{
    breakpoint, clock, clock_hz, console_write, console_write_bytes, console_empty, console_room, console_transmit_interrupt, console_fill, context, cpu, can_power_off, cpu_back, cpu_leaving, cpu_quiet, cpu_unquiet, power_off, power_on, wait_until_off, hardware_random, hardware_random_name, device_interrupts, device_tree,
    device_tree_address, QEMU_DEVICE_TREE, disable_interrupts, dma_sync, enable_interrupts, frame_pointer, halt_forever, halt_masked, init_cpu, init_early_console, init_interrupts, interrupt_controller, mmu, pci, report, restore_interrupts,
    selftest_interrupts, set_io_bitmap, smp, spec, stop_other_cpus, syscall, energy, thermal, timer, timer_resume_ticks, timer_stop_ticks, timer_wake_by, wait_for_interrupt, wire_pci, watchdog,
};

#[cfg(all(target_arch = "loongarch64", feature = "fault-tests"))]
pub use self::loongarch64::fault_tests;

#[cfg(target_arch = "mips64")]
mod mips64;

// MIPS64 (K173): its first step - one CPU, the timer, threads; programs'
// half written. LoongArch's list, but the device tree's address (Malta
// has no tree).
#[cfg(target_arch = "mips64")]
pub use self::mips64::{
    breakpoint, clock, clock_hz, console_write, console_write_bytes, console_empty, console_room, console_transmit_interrupt, console_fill, context, cpu, can_power_off, cpu_back, cpu_leaving, cpu_quiet, cpu_unquiet, power_off, power_on, wait_until_off, hardware_random, hardware_random_name, device_interrupts, device_tree,
    disable_interrupts, dma_sync, enable_interrupts, frame_pointer, halt_forever, halt_masked, init_cpu, init_early_console, init_interrupts, interrupt_controller, mmu, pci, report, restore_interrupts,
    selftest_interrupts, set_io_bitmap, smp, spec, stop_other_cpus, syscall, energy, thermal, timer, timer_resume_ticks, timer_stop_ticks, timer_wake_by, wait_for_interrupt, wire_pci, watchdog,
};

#[cfg(all(target_arch = "mips64", feature = "fault-tests"))]
pub use self::mips64::fault_tests;
// k173-7: Malta's MC146818, for the date at boot.
#[cfg(target_arch = "mips64")]
pub use self::mips64::cmos;
// k173-8: loongson3-virt's devices (the board's choice, LEFI, the clock).
#[cfg(target_arch = "mips64")]
pub use self::mips64::loongson;

#[cfg(target_arch = "sparc64")]
mod sparc64;

// SPARC64 (K173): its first step - one CPU, the timer, threads. MIPS's
// list, and what only OpenBIOS's client interface says, asked at boot.
#[cfg(target_arch = "sparc64")]
pub use self::sparc64::{
    breakpoint, clock, clock_hz, console_write, console_write_bytes, console_empty, console_room, console_transmit_interrupt, console_fill, context, cpu, can_power_off, cpu_back, cpu_leaving, cpu_quiet, cpu_unquiet, power_off, power_on, wait_until_off, hardware_random, hardware_random_name, device_interrupts, device_tree,
    disable_interrupts, dma_sync, enable_interrupts, frame_pointer, halt_forever, halt_masked, init_cpu, init_early_console, init_interrupts, interrupt_controller, mmu, pci, report, restore_interrupts,
    selftest_interrupts, set_io_bitmap, smp, spec, stop_other_cpus, syscall, energy, thermal, timer, timer_resume_ticks, timer_stop_ticks, timer_wake_by, wait_for_interrupt, wire_pci, watchdog,
    cpu_node, find_device, firmware_set, locked_ttes, property, property_u32, rtc_seconds, set_tick_hz, trap_table_address,
};

#[cfg(all(target_arch = "sparc64", feature = "fault-tests"))]
pub use self::sparc64::fault_tests;
#[cfg(target_arch = "x86")]
mod x86;

// i686 (K175, k175-5a): its first slice - the multiboot entry, the boot
// tables, the GDT, TSS and IDT, COM1; k175-5b-1's memory, interrupts,
// timer and threads. The same list as LoongArch's but
// the device tree's (a PC has ACPI), and the multiboot loader's words;
// what is not written yet panics naming k175-5b-2 where it is reached.
#[cfg(target_arch = "x86")]
pub use self::x86::{
    breakpoint, clock, clock_hz, console_write, console_write_bytes, console_empty, console_room, console_transmit_interrupt, console_fill, context, cpu, can_power_off, cpu_back, cpu_leaving, cpu_quiet, cpu_unquiet, power_off, power_on, wait_until_off, hardware_random, hardware_random_name,
    disable_interrupts, dma_sync, enable_interrupts, frame_pointer, halt_forever, halt_masked, init_cpu, init_early_console, interrupt_controller, mmu, pci, restore_interrupts,
    set_io_bitmap, smp, spec, stop_other_cpus, syscall, energy, thermal, timer, timer_resume_ticks, timer_stop_ticks, timer_wake_by, wait_for_interrupt, wire_pci, watchdog,
    multiboot_info, multiboot_magic, no_execute,
};
#[cfg(target_arch = "arm")]
mod arm;

// ARMv7-A (K175, k175-armv7-1): one CPU, the GICv2 and the generic
// timer, programs by `svc`. AArch64's list but its debug registers, ID
// registers, PCI wiring and the PL031 setter's partners.
#[cfg(target_arch = "arm")]
pub use self::arm::{
    breakpoint, clock, clock_hz, console_write, console_write_bytes, console_empty, console_room, console_transmit_interrupt, console_fill, context, cpu, can_power_off, cpu_back, cpu_leaving, cpu_quiet, cpu_unquiet, power_off, power_on, wait_until_off, hardware_random, hardware_random_name, device_interrupts, device_tree,
    disable_interrupts, dma_sync, enable_interrupts, frame_pointer, halt_forever, halt_masked, init_cpu, init_early_console, init_interrupts, interrupt_controller, mmu, pci, pl031_seconds, pl031_set, report, restore_interrupts,
    selftest_interrupts, set_io_bitmap, smp, spec, stop_other_cpus, syscall, energy, thermal, timer, timer_resume_ticks, timer_stop_ticks, timer_wake_by, wait_for_interrupt, wire_pci, watchdog,
};

// k175-5b-1: the PC's drivers by path (platform.rs and the CMOS clock),
// the checks of interrupts and switches, and the TSC by x86_64's names.
#[cfg(target_arch = "x86")]
pub use self::x86::{cmos, platform, selftest_interrupts, time_to_timer_us, tsc};
#[cfg(target_arch = "s390x")]
mod s390x;

// s390x (K172): the console, interruptions, its own tables, the clock
// comparator, threads and programs, on one CPU; the channel subsystem's
// devices (css, k172-3). No device tree: the SCLP describes the machine
// (`machine_info`).
#[cfg(target_arch = "s390x")]
pub use self::s390x::{
    breakpoint, clock, css, sclp, clock_hz, console_write, console_write_bytes, console_empty, console_room, console_transmit_interrupt, console_fill, context, cpu, can_power_off, cpu_back, cpu_leaving, cpu_quiet, cpu_unquiet, power_off, power_on, wait_until_off, hardware_random, hardware_random_name, device_interrupts,
    disable_interrupts, dma_sync, enable_interrupts, frame_pointer, halt_forever, halt_masked, init_cpu, init_early_console, init_interrupts, interrupt_controller, machine_info, mmu, pci, report, restore_interrupts,
    selftest_interrupts, set_io_bitmap, smp, spec, stop_other_cpus, syscall, energy, thermal, timer, timer_resume_ticks, timer_stop_ticks, timer_wake_by, wait_for_interrupt, wire_pci, watchdog,
};

#[cfg(all(target_arch = "s390x", feature = "fault-tests"))]
pub use self::s390x::fault_tests;

#[cfg(target_arch = "powerpc64")]
mod powerpc64;

// PowerPC64 little-endian (K171): the console through the hypervisor,
// interrupts, radix tables, the decrementer, threads and programs, on
// one CPU; no devices. s390x's list, and what the firmware said at boot
// (`firmware`).
#[cfg(target_arch = "powerpc64")]
pub use self::powerpc64::{
    breakpoint, clock, clock_hz, console_write, console_write_bytes, console_empty, console_room, console_transmit_interrupt, console_fill, context, cpu, can_power_off, cpu_back, cpu_leaving, cpu_quiet, cpu_unquiet, power_off, power_on, wait_until_off, hardware_random, hardware_random_name, device_interrupts,
    disable_interrupts, dma_sync, enable_interrupts, firmware, frame_pointer, halt_forever, halt_masked, init_cpu, init_early_console, init_interrupts, init_results, interrupt_controller, mmu, pci, report, restore_interrupts,
    selftest_interrupts, set_io_bitmap, smp, spec, stop_other_cpus, syscall, energy, thermal, timer, timer_resume_ticks, timer_stop_ticks, timer_wake_by, wait_for_interrupt, wire_pci, watchdog, rtas, vty,
};

#[cfg(all(target_arch = "powerpc64", feature = "fault-tests"))]
pub use self::powerpc64::fault_tests;
