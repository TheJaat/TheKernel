//! I/O ports: x86's second address space, reached only with the `in`
//! and `out` instructions. Older devices - the serial port, the PIC,
//! the PIT, the PS/2 controller - live here instead of in memory.
//!
//! This is exactly the part other architectures do not have. AArch64
//! and RISC-V reach every device through memory, which is why drivers
//! will go through an abstraction rather than calling these directly.

use core::arch::asm;

/// Writes a byte to an I/O port.
///
/// # Safety
/// Writing to a port can do anything the device on it does - including
/// reset the machine. The caller must know what lives at `port`.
pub unsafe fn outb(port: u16, value: u8) {
    asm!("out dx, al", in("dx") port, in("al") value, options(nomem, nostack, preserves_flags));
}

/// Reads a byte from an I/O port.
///
/// # Safety
/// As for `outb`: reading can have side effects (it often acknowledges
/// something).
pub unsafe fn inb(port: u16) -> u8 {
    let value: u8;
    asm!("in al, dx", out("al") value, in("dx") port, options(nomem, nostack, preserves_flags));
    value
}

/// Writes 32 bits to an I/O port.
///
/// # Safety
/// As for `outb`.
pub unsafe fn outl(port: u16, value: u32) {
    asm!("out dx, eax", in("dx") port, in("eax") value, options(nomem, nostack, preserves_flags));
}

/// Reads 32 bits from an I/O port.
///
/// # Safety
/// As for `inb`.
pub unsafe fn inl(port: u16) -> u32 {
    let value: u32;
    asm!("in eax, dx", out("eax") value, in("dx") port, options(nomem, nostack, preserves_flags));
    value
}

/// Writes 16 bits to an I/O port (ACPI's PM1 control, suspend-1).
///
/// # Safety
/// As for `outb`.
pub unsafe fn outw(port: u16, value: u16) {
    asm!("out dx, ax", in("dx") port, in("ax") value, options(nomem, nostack, preserves_flags));
}

/// Reads 16 bits from an I/O port.
///
/// # Safety
/// As for `inb`.
pub unsafe fn inw(port: u16) -> u16 {
    let value: u16;
    asm!("in ax, dx", out("ax") value, in("dx") port, options(nomem, nostack, preserves_flags));
    value
}
