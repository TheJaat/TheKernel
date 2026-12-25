//! The SCLP (service-call logical processor): the machine's console and
//! its description, as kernel64::s390x::sclp lays out the requests.
//!
//! A request is a control block (an SCCB) in the first 2 GiB of real
//! memory, named by `servc` with a command. The SCLP answers in the
//! block's response code, then raises a service-signal external
//! interruption. This kernel waits for the response code instead (the
//! service-signal subclass stays masked in control register 0): QEMU
//! answers before `servc` completes (hw/s390x/sclp.c), and a real SCLP
//! writes the code when done, which the loop below sees.
//!
//! The console is the VT220 one (event type 0x1A): QEMU's
//! `s390-ccw-virtio` gives it to the first serial device
//! (hw/s390x/s390-virtio-ccw.c, `sclpconsole`), so `-nographic` or
//! `-serial stdio` shows it. One block, in `.bss`: the console's callers
//! are serialized by console.rs's lock; the boot's two requests come
//! before any second CPU.

use core::arch::asm;
use core::sync::atomic::{AtomicBool, Ordering};

use kernel64::s390x::sclp;

#[repr(C, align(4096))]
struct Block([u8; sclp::SCCB_MAX]);

static mut BLOCK: Block = Block([0; sclp::SCCB_MAX]);

/// Whether the VT220 console said it takes events.
static CONSOLE: AtomicBool = AtomicBool::new(false);

/// The block's real address: below 2 GiB, as the image is.
fn block_physical() -> u64 {
    super::mmu::kernel_physical(&raw const BLOCK as u64)
}

/// Sends `command` with the block, and waits for the answer. The
/// response code, or None if the SCLP took no request (`servc`'s
/// condition code 3, or busy for too long).
fn call(command: u32) -> Option<u16> {
    let address = block_physical();
    for _ in 0..1_000_000 {
        let cc: u64;
        // SAFETY: the block is ours, in real memory below 2 GiB, aligned;
        // `servc` reads and writes only it. It is privileged: the kernel
        // runs in the supervisor state.
        unsafe {
            asm!(
                ".insn rre, 0xb2200000, {command}, {address}",
                "ipm {cc}",
                "srlg {cc}, {cc}, 28",
                command = in(reg) u64::from(command),
                address = in(reg) address,
                cc = out(reg) cc,
                options(nostack),
            )
        };
        match cc & 3 {
            0 => {
                // Accepted: wait for the response code.
                for _ in 0..100_000_000u64 {
                    // SAFETY: the block, read as the SCLP writes it.
                    let code = unsafe { (&raw const BLOCK.0[sclp::RESPONSE]).cast::<u16>().read_volatile() };
                    if code != 0 {
                        return Some(code);
                    }
                    core::hint::spin_loop();
                }
                return None;
            }
            2 => core::hint::spin_loop(), // busy: again
            _ => return None,
        }
    }
    None
}

#[allow(static_mut_refs)]
fn block() -> &'static mut [u8; sclp::SCCB_MAX] {
    // SAFETY: the callers are serialized (see the top of this file).
    unsafe { &mut BLOCK.0 }
}

/// Tells the SCLP the kernel sends and receives VT220 events. True if
/// it says it takes them.
pub fn init() -> bool {
    let vt220 = sclp::mask_bit(sclp::EVENT_VT220);
    sclp::event_mask(block(), vt220, vt220);
    let taken = call(sclp::WRITE_EVENT_MASK) == Some(sclp::NORMAL_COMPLETION) && sclp::event_mask_answer(block()).1 & vt220 != 0;
    CONSOLE.store(taken, Ordering::Relaxed);
    taken
}

/// Writes `bytes` to the VT220 console, each '\n' as "\r\n".
pub fn write(bytes: &[u8]) {
    if !CONSOLE.load(Ordering::Relaxed) {
        return;
    }
    let mut line = [0u8; 256];
    let mut used = 0;
    for &byte in bytes {
        if byte == b'\n' {
            line[used] = b'\r';
            used += 1;
        }
        line[used] = byte;
        used += 1;
        if used >= line.len() - 1 {
            send(&line[..used]);
            used = 0;
        }
    }
    if used > 0 {
        send(&line[..used]);
    }
}

fn send(mut text: &[u8]) {
    while !text.is_empty() {
        let (_, taken) = sclp::vt220_write(block(), text);
        if call(sclp::WRITE_EVENT_DATA) != Some(sclp::NORMAL_COMPLETION) {
            return;
        }
        text = &text[taken..];
    }
}

/// What read-SCP-info says: the memory's size and the CPUs.
pub fn info() -> Option<sclp::Info> {
    for command in [sclp::READ_SCP_INFO_FORCED, sclp::READ_SCP_INFO] {
        sclp::read_info(block());
        if call(command).is_some() {
            if let Some(info) = sclp::info(block()) {
                return Some(info);
            }
        }
    }
    None
}
