//! The hypervisor's calls (PAPR's hcalls): `sc 1` with the call's number
//! in r3 and its arguments in r4 to r9; the answer in r3, what it gives
//! back in r4 to r6. The hypervisor keeps r1, r2, r13 and r14-r31, and
//! CR's fields 2 to 4 (PAPR 14.5.3); everything else is said clobbered.

use core::arch::asm;

use kernel64::ppc64::{hcall, term_words};

/// Calls `number` with up to six arguments; its answer and three words.
pub fn call(number: u64, args: [u64; 6]) -> (i64, [u64; 3]) {
    let (result, a, b, c): (i64, u64, u64, u64);
    // SAFETY: a hypervisor call changes no memory of the kernel's but
    // what the call's arguments name, which the callers own.
    unsafe {
        asm!(
            "sc 1",
            inlateout("r3") number => result,
            inlateout("r4") args[0] => a,
            inlateout("r5") args[1] => b,
            inlateout("r6") args[2] => c,
            inlateout("r7") args[3] => _,
            inlateout("r8") args[4] => _,
            inlateout("r9") args[5] => _,
            out("r0") _, out("r10") _, out("r11") _, out("r12") _,
            out("ctr") _, out("xer") _,
            out("cr0") _, out("cr1") _, out("cr5") _, out("cr6") _, out("cr7") _,
            options(nostack),
        )
    };
    (result, [a, b, c])
}

/// Writes `bytes` to the vty `terminal`, 16 at a time, waiting while the
/// hypervisor says it is busy (a bounded while).
pub fn put_terminal(terminal: u64, bytes: &[u8]) {
    for chunk in bytes.chunks(16) {
        let (first, second) = term_words(chunk);
        for _ in 0..1_000_000 {
            let (result, _) = call(hcall::PUT_TERM_CHAR, [terminal, chunk.len() as u64, first, second, 0, 0]);
            if result != hcall::BUSY {
                break;
            }
        }
    }
}

/// H_SET_MODE: one of the partition's modes (`resource`), to `value`.
pub fn set_mode(value: u64, resource: u64) -> i64 {
    call(hcall::SET_MODE, [value, resource, 0, 0, 0, 0]).0
}
