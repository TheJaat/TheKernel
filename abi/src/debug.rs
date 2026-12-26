//! The debugger's call, `call::PROCESS_DEBUG` (TheTaaJ K142):
//! `process_debug(process, op, a, b, c)` on a process handle with
//! `rights::DEBUG`, which only whoever started the process holds.
//!
//! A process is stopped thread by thread: each of its threads stops on
//! its next way back to the program - from a system call, an interrupt,
//! a fault - and waits there until it is let go. A thread waiting in a
//! system call (asleep, receiving) is stopped where it waits, its call
//! not cut short (`reason::IN_CALL`, K262: on x86_64 and AArch64;
//! elsewhere it stops when the call returns). While a thread is
//! stopped, its registers are what it will go back to: read and changed
//! as a `signal::Context`.
//!
//! A breakpoint is an instruction the debugger writes into the
//! program's code (`BREAKPOINT_X86_64`, `BREAKPOINT_AARCH64`, `BREAKPOINT_RISCV64`) with
//! `WRITE`: a process's code is its own copy, so no other process is
//! touched. The thread that reaches one stops, and the whole process
//! with it; `WAIT` says where. To go on past it, the debugger puts the
//! original bytes back and sets the stopped thread's pc to the
//! breakpoint's address (on x86_64 the CPU reports the address after
//! the `int3`).

/// The operations: `op`, and what `a`, `b` and `c` are.
pub mod op {
    /// Stop the process: every thread at its next return to the program.
    pub const STOP: u64 = 1;
    /// Let every stopped thread go on (with its registers as last set).
    pub const CONTINUE: u64 = 2;
    /// Wait up to `a` ticks for a stopped thread: returns its id, and
    /// writes `Stop` (3 words) at `b`. `TimedOut` if none stopped by
    /// then. The id is the thread's own (THREAD_CREATE's answer, the
    /// kernel's thread id): the same at every stop of that thread, for
    /// as long as it lives, and never given to another thread.
    pub const WAIT: u64 = 3;
    /// Read `c` bytes of the process's memory at address `a` into the
    /// caller's at `b`. Only memory the process has (pages it touched).
    pub const READ: u64 = 4;
    /// Write `c` bytes from the caller's memory at `b` into the
    /// process's at `a` - its code too: how a breakpoint is set.
    pub const WRITE: u64 = 5;
    /// The registers of stopped thread `a` (its id, as `WAIT` said), as a
    /// `signal::Context`, at `b` (`signal::CONTEXT_SIZE` bytes).
    pub const GET_REGISTERS: u64 = 6;
    /// Sets stopped thread `a`'s registers from the `signal::Context`
    /// at `b`: they are what it goes back to. InvalidArgument for a
    /// thread stopped in a system call (`reason::IN_CALL`): the call's
    /// answer is still to be written into them.
    pub const SET_REGISTERS: u64 = 7;
    /// The process's threads (debug-server-1's request): up to `c` of
    /// their ids written at `b`, as u64s; returns how many it has (which
    /// may be more than `c`). Stopped or running, each id the one `WAIT`
    /// gives for it.
    pub const THREADS: u64 = 8;
    /// Lets stopped thread `a` go on for one instruction, by the CPU's
    /// own single-stepping (x86's trap flag, AArch64's MDSCR_EL1.SS);
    /// it stops again after it (`reason::STEP`), and the process's
    /// other threads stay stopped meanwhile. A system call counts as
    /// one instruction: the stop comes after it returns. For a thread
    /// stopped in one (`reason::IN_CALL`), when it returns: just after
    /// the call, before any signal that came meanwhile is delivered (its
    /// handler runs once the thread is let go). For any other thread, a
    /// signal delivered meanwhile: the stop comes at its handler's first
    /// instruction. `UnknownCall` where the CPU has no single-step the
    /// kernel uses (RISC-V, so far).
    pub const STEP: u64 = 9;
    /// Hardware breakpoint or watchpoint slot `a`: at address `b` (0
    /// clears the slot), of kind and length `c` (`hw`). For every thread
    /// of the process. `InvalidArgument` for an address that is not the
    /// program's, not aligned to the length, or a kind and length the
    /// CPU cannot watch; `UnknownCall` where there are none (RISC-V, so far).
    pub const HW_SET: u64 = 10;
    /// How many slots: breakpoints (execute) in the low 32 bits,
    /// watchpoints in the high 32. On x86-64 both are DR0-DR3, shared:
    /// slot `a` of HW_SET is the same register whatever its kind.
    /// On AArch64 they are separate: HW_SET's breakpoint slots are 0 to
    /// n-1, its watchpoint slots `hw::WATCH_SLOTS` + 0 to m-1.
    pub const HW_SLOTS: u64 = 11;
    /// The process's images' load biases (aslr-c-1): up to `c` written
    /// at `b`, as u64s - image 0 the program, then its libraries in the
    /// order they were loaded; returns how many it has (which may be
    /// more than `c`). A bias is what was added to every address the
    /// image was linked at: 0 for a program linked where it runs, and
    /// different at every start for a position-independent one (K25).
    /// What a debugger answers `qOffsets` with.
    pub const IMAGES: u64 = 12;
    /// Memory for the debugger in the process (k262-4): `a` bytes
    /// (rounded up to whole pages, at most `ALLOCATE_MAX`), zeroed, with
    /// the access in `b` (`access`: READ, WRITE and EXECUTE, any of them;
    /// none is InvalidArgument; a page that may be written or run may be
    /// read too, as the CPUs map it); returns where. Every page is there at
    /// once - no page of it is filled later - and counted against the
    /// process's memory limit (OutOfMemory past it). What lldb's
    /// expressions are compiled into and run from, and keep their
    /// results in (gdb's remote protocol `_M`). The only memory a
    /// program may both write and run, and only its debugger can make
    /// it: the debugger, who may already write anything into its code
    /// (`WRITE`), gives it no power it did not have.
    pub const ALLOCATE: u64 = 13;
    /// Gives back memory `ALLOCATE` made, by the address it returned
    /// (`_m`). InvalidArgument for any other address - memory the
    /// program itself made or was given too - and for one given back
    /// already.
    pub const FREE: u64 = 14;
}

/// ALLOCATE's access (`b`).
pub mod access {
    pub const READ: u64 = 1;
    pub const WRITE: u64 = 2;
    pub const EXECUTE: u64 = 4;
    /// Every bit ALLOCATE knows.
    pub const ALL: u64 = READ | WRITE | EXECUTE;
}

/// The most one ALLOCATE gives: 64 MiB (lldb asks a page or a few at a
/// time).
pub const ALLOCATE_MAX: u64 = 64 << 20;

/// How many pages of `page` bytes an ALLOCATE of `size` bytes with
/// `access` takes; None if it is refused (InvalidArgument): no bytes,
/// more than ALLOCATE_MAX, no access, or a bit `access` does not know.
pub const fn allocate_pages(size: u64, access: u64, page: u64) -> Option<u64> {
    if size == 0 || size > ALLOCATE_MAX || access == 0 || access & !access::ALL != 0 || page == 0 {
        return None;
    }
    Some(size.div_ceil(page))
}

/// HW_SET's kind and length (`c`): the kind in bits 0-1, the length in
/// bytes in bits 8-15.
pub mod hw {
    /// An instruction fetched there (length 1 on x86-64, 4 on AArch64 -
    /// or 0, meaning the CPU's).
    pub const EXECUTE: u64 = 0;
    /// A write there.
    pub const WRITE: u64 = 1;
    /// A read or a write there.
    pub const READ_WRITE: u64 = 3;
    /// Where the length is.
    pub const LENGTH_SHIFT: u64 = 8;
    /// On AArch64, HW_SET's first watchpoint slot.
    pub const WATCH_SLOTS: u64 = 16;

    pub const fn kind_and_length(kind: u64, length: u64) -> u64 {
        kind | length << LENGTH_SHIFT
    }
}

/// Why a thread stopped.
pub mod reason {
    /// The debugger asked (`op::STOP`).
    pub const ASKED: u64 = 1;
    /// It reached a breakpoint: `Stop::address` is the breakpoint's.
    pub const BREAKPOINT: u64 = 2;
    /// It went one instruction on (`op::STEP`): `Stop::address` is its
    /// pc now.
    pub const STEP: u64 = 3;
    /// It was started stopped (`SPAWN_STOPPED`): the process's first
    /// thread, before its first instruction; `Stop::address` is the
    /// program's entry. Its registers are those it starts with; of a
    /// change to them, only the pc, the stack pointer and the first two
    /// argument registers count (what a program's start is given).
    pub const ENTRY: u64 = 4;
    /// A hardware breakpoint or watchpoint (`op::HW_SET`): the slot in
    /// bits 8-15 (`reason & 0xff == HARDWARE`). `Stop::address`: the
    /// breakpoint's, or the watched address the program touched. A
    /// watchpoint stops the thread after the access on x86-64, before
    /// it on AArch64 (the instruction runs when the thread goes on).
    pub const HARDWARE: u64 = 5;
    /// Added to ASKED (K262): the thread waits inside a system call -
    /// asleep, receiving - and was stopped there, its call going on. Its
    /// registers are those it made the call with: the pc just after the
    /// `syscall` or `svc`, the call's number and arguments where it put
    /// them; read-only (SET_REGISTERS refuses), as the call's answer is
    /// still to come. CONTINUE leaves it waiting; STEP lets the call
    /// finish and stops it just after. If the call ends while the
    /// process is still stopped, the thread stops there (reason ASKED,
    /// no IN_CALL) and `WAIT` tells it again, whether or not this one
    /// was told: its registers are now the call's answer, and writable.
    pub const IN_CALL: u64 = 1 << 16;
}

/// `int3`.
pub const BREAKPOINT_X86_64: [u8; 1] = [0xcc];
/// `brk #0`.
pub const BREAKPOINT_AARCH64: [u8; 4] = 0xd420_0000u32.to_le_bytes();
/// RISC-V's (K169): `c.ebreak`, two bytes - every RISC-V TheTaaJ runs
/// on has the C extension (programs are built for rv64gc), and two
/// bytes never cover more than the instruction they replace, where the
/// four of `ebreak` would cover half of the next one after a compressed
/// instruction. The kernel reports the `ebreak`'s own address, as on
/// AArch64.
pub const BREAKPOINT_RISCV64: [u8; 2] = 0x9002u16.to_le_bytes();

/// What `op::WAIT` writes: why a thread stopped, and where.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Stop {
    pub reason: u64,
    /// Where it stopped: a breakpoint's address; else the pc.
    pub address: u64,
    /// The process's id, which the debugger may not otherwise know.
    pub pid: u64,
}

impl Stop {
    pub const WORDS: usize = 3;

    pub fn to_words(&self) -> [u64; Self::WORDS] {
        [self.reason, self.address, self.pid]
    }

    pub fn from_words(words: [u64; Self::WORDS]) -> Stop {
        Stop { reason: words[0], address: words[1], pid: words[2] }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_allocate_takes() {
        assert_eq!(allocate_pages(8, access::ALL, 4096), Some(1), "lldb's first: may it JIT");
        assert_eq!(allocate_pages(4096, access::READ | access::EXECUTE, 4096), Some(1));
        assert_eq!(allocate_pages(4097, access::READ | access::WRITE, 4096), Some(2));
        assert_eq!(allocate_pages(ALLOCATE_MAX, access::WRITE, 4096), Some(ALLOCATE_MAX / 4096));
        assert_eq!(allocate_pages(ALLOCATE_MAX + 1, access::READ, 4096), None, "too much");
        assert_eq!(allocate_pages(0, access::READ, 4096), None, "nothing");
        assert_eq!(allocate_pages(16, 0, 4096), None, "no access");
        assert_eq!(allocate_pages(16, access::ALL | 8, 4096), None, "an unknown bit");
        assert_eq!(allocate_pages(16, access::EXECUTE, 4096), Some(1), "any one bit alone");
        assert_eq!(allocate_pages(16, access::READ, 0), None);
    }

    #[test]
    fn a_stop_survives_its_words() {
        let stop = Stop { reason: reason::BREAKPOINT, address: 0x401234, pid: 48 };
        assert_eq!(Stop::from_words(stop.to_words()), stop);
        assert_eq!(BREAKPOINT_AARCH64, [0x00, 0x00, 0x20, 0xd4]);
        assert_eq!(BREAKPOINT_RISCV64, [0x02, 0x90]);
        assert_ne!(super::super::rights::ALL & super::super::rights::DEBUG, 0);
    }
}
