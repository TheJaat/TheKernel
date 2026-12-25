//! OpenBIOS's client interface (IEEE 1275), on SPARC64 (K173): what the
//! kernel asks the firmware - the memory's `available` ranges, the CPU's
//! `clock-frequency`, the command line (`/chosen`'s `bootargs`) - before
//! its own trap table is in, and at the very end, `power-off`.
//!
//! A call is `cif(args)`: args an array of cells - the service's name,
//! how many arguments, how many results, the arguments, room for the
//! results. Early calls (`call`) are plain function calls on the boot
//! stack, OpenBIOS's trap table still the CPU's. A late call (`interpret`)
//! puts OpenBIOS's table back for its duration and runs it on the boot
//! stack's deep end - in the image, whose TTEs are locked, so OpenBIOS's
//! own miss handler never has to find it.

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicU64, Ordering};

use kernel64::sparc64::{MINIMUM_FRAME, STACK_BIAS};

/// The client interface's entry, from %o4 at the kernel's first
/// instruction.
static CIF: AtomicU64 = AtomicU64::new(0);
/// OpenBIOS's trap table, kept when the kernel's is put in.
static FIRMWARE_TBA: AtomicU64 = AtomicU64::new(0);

pub fn set(cif: u64) {
    CIF.store(cif, Ordering::Relaxed);
}

pub fn keep_trap_table(tba: u64) {
    FIRMWARE_TBA.store(tba, Ordering::Relaxed);
}

/// A NUL-ended copy of `name`, for the firmware.
struct CString([u8; 64]);

impl CString {
    fn new(name: &str) -> CString {
        let mut bytes = [0u8; 64];
        let length = name.len().min(63);
        bytes[..length].copy_from_slice(&name.as_bytes()[..length]);
        CString(bytes)
    }
    fn cell(&self) -> u64 {
        self.0.as_ptr() as u64
    }
}

/// An early call: OpenBIOS's trap table is the CPU's.
fn call(args: &mut [u64]) {
    let cif = CIF.load(Ordering::Relaxed);
    assert!(cif != 0, "no client interface");
    // SAFETY: OpenBIOS's entry, called as its interface asks, while its
    // trap table and translations are still in.
    unsafe {
        asm!(
            "jmpl {f}, %o7",
            "nop",
            f = in(reg) cif,
            inout("o0") args.as_mut_ptr() as u64 => _,
            out("o1") _, out("o2") _, out("o3") _, out("o4") _, out("o5") _,
            out("g2") _, out("g3") _, out("g4") _, out("g5") _,
        )
    };
}

/// The package at `path`, or None.
pub fn find_device(path: &str) -> Option<u64> {
    let name = CString::new(path);
    let service = CString::new("finddevice");
    let mut args = [service.cell(), 1, 1, name.cell(), 0];
    call(&mut args);
    (args[4] != 0 && args[4] as i32 != -1).then_some(args[4])
}

/// Property `name` of `node` into `buffer`: its length, or None.
pub fn property(node: u64, name: &str, buffer: &mut [u8]) -> Option<usize> {
    let name = CString::new(name);
    let service = CString::new("getprop");
    let mut args = [service.cell(), 4, 1, node, name.cell(), buffer.as_mut_ptr() as u64, buffer.len() as u64, 0];
    call(&mut args);
    let length = args[7] as i64;
    (length >= 0).then_some(length as usize)
}

/// A 32-bit property (a cell), as most numbers in the tree are.
pub fn property_u32(node: u64, name: &str) -> Option<u32> {
    let mut cell = [0u8; 4];
    (property(node, name, &mut cell)? >= 4).then(|| u32::from_be_bytes(cell))
}

/// The first child of the root whose `device_type` is "cpu".
pub fn cpu_node() -> Option<u64> {
    let service = CString::new("child");
    let peer = CString::new("peer");
    let root = find_device("/")?;
    let mut args = [service.cell(), 1, 1, root, 0];
    call(&mut args);
    let mut node = args[4];
    while node != 0 && node as i32 != -1 {
        let mut kind = [0u8; 8];
        if property(node, "device_type", &mut kind).is_some() && kind.starts_with(b"cpu\0") {
            return Some(node);
        }
        let mut args = [peer.cell(), 1, 1, node, 0];
        call(&mut args);
        node = args[4];
    }
    None
}

global_asm!(
    r#"
    .section .text
    ! firmware_late(args, cif, tba, stack): OpenBIOS's trap table in, its
    ! call on `stack`, the kernel's table back.
    .global firmware_late
firmware_late:
    save    %sp, -{frame}, %sp
    flushw
    rdpr    %tba, %l1
    wrpr    %i2, 0, %tba
    mov     %sp, %l0
    mov     %i3, %sp
    jmpl    %i1, %o7
    mov     %i0, %o0
    mov     %l0, %sp
    wrpr    %l1, 0, %tba
    ret
    restore
"#,
    frame = const MINIMUM_FRAME,
);

extern "C" {
    fn firmware_late(args: *mut u64, cif: u64, tba: u64, stack: u64);
    static __boot_stack_guard: u8;
}

/// A Forth command for OpenBIOS (`interpret`), late: its trap table back
/// for the call, on the boot stack's deep end. Interrupts must be off.
pub fn interpret(command: &str) {
    let cif = CIF.load(Ordering::Relaxed);
    let tba = FIRMWARE_TBA.load(Ordering::Relaxed);
    if cif == 0 || tba == 0 {
        return;
    }
    let text = CString::new(command);
    let service = CString::new("interpret");
    let mut args = [service.cell(), 1, 1, text.cell(), 0];
    // The boot stack's deep end, 24 KiB above its guard page: the boot
    // thread's frames are at its top.
    let stack = (&raw const __boot_stack_guard as u64) + kernel64::memory::addr::PAGE_SIZE + 24 * 1024 - STACK_BIAS;
    // SAFETY: interrupts are off (the caller's promise); that part of
    // the boot stack is used by nothing at the end (a power-off), and is
    // in the image, whose TTEs are locked.
    unsafe { firmware_late(args.as_mut_ptr(), cif, tba, stack) };
}
