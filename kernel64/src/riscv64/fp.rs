//! A program's floating-point registers on RISC-V (f0-f31 and fcsr):
//! when the kernel saves them, restores them or clears them - decided
//! here, by `sstatus.FS`, and tested on the host. The kernel's half,
//! which moves the registers, is arch/riscv64/context.rs.
//!
//! FS is the hart's own note of the FP registers' state:
//!
//! ```text
//!   Off      FP instructions trap (illegal instruction)
//!   Initial  the registers hold their reset values (all zero)
//!   Clean    they hold what was last saved or restored
//!   Dirty    an FP instruction has changed them since
//! ```
//!
//! The hart moves Initial and Clean to Dirty itself, on the first FP
//! instruction that writes. So:
//!
//! - **A thread leaving the CPU** keeps its registers only if they are
//!   Dirty: Clean ones are what its record already holds, and Initial or
//!   Off ones are nothing (zeros, or never used).
//! - **A thread arriving** with registers kept gets them back, and FS
//!   Clean. With none kept, FS is Off. The FP registers still hold the
//!   last thread's values, but no instruction of the new one can read
//!   them.
//! - **A program's first FP instruction** then traps. The kernel zeroes
//!   every FP register and fcsr, sets FS to Initial, and runs the
//!   instruction again. That is the only way from Off to on, so a
//!   thread never sees another's values. A thread that never uses
//!   floating point costs nothing at any switch.
//! - **An illegal instruction with FS not Off** is the program's own
//!   fault: SIGILL, as for any other.

/// The values of sstatus.FS (bits 13-14).
pub mod fs {
    pub const SHIFT: u32 = 13;
    pub const MASK: u64 = 3 << SHIFT;
    pub const OFF: u64 = 0;
    pub const INITIAL: u64 = 1;
    pub const CLEAN: u64 = 2;
    pub const DIRTY: u64 = 3;

    /// FS's value in an sstatus value.
    pub const fn of(sstatus: u64) -> u64 {
        (sstatus & MASK) >> SHIFT
    }
}

/// What a thread's record holds of its FP registers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Kept {
    /// Nothing: never used, or only zeros - it starts again from zero.
    #[default]
    Nothing,
    /// Its registers, saved when it last left a CPU with them Dirty.
    Saved,
}

/// A thread leaves the CPU with FS `fs`: whether its registers must be
/// saved now, and what its record holds afterwards.
pub fn leave(fs: u64, kept: Kept) -> (bool, Kept) {
    match fs {
        fs::DIRTY => (true, Kept::Saved),
        // Unchanged since they were restored from the record. (Clean
        // with nothing kept cannot happen - only `arrive` sets Clean,
        // after a restore; were it to, nothing is the safe answer.)
        fs::CLEAN => (false, kept),
        // Zeros, or never used: nothing to keep.
        _ => (false, Kept::Nothing),
    }
}

/// A thread arrives on the CPU: whether to restore its registers, and
/// the FS it runs with.
pub fn arrive(kept: Kept) -> (bool, u64) {
    match kept {
        Kept::Saved => (true, fs::CLEAN),
        Kept::Nothing => (false, fs::OFF),
    }
}

/// A program's illegal-instruction trap with FS `fs`: true if it is its
/// first use of floating point - clear the registers, FS Initial, run
/// it again - false if the instruction is really not allowed.
pub fn first_use(fs: u64) -> bool {
    fs == fs::OFF
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;

    #[test]
    fn the_table() {
        assert_eq!(leave(fs::DIRTY, Kept::Nothing), (true, Kept::Saved));
        assert_eq!(leave(fs::DIRTY, Kept::Saved), (true, Kept::Saved));
        assert_eq!(leave(fs::CLEAN, Kept::Saved), (false, Kept::Saved));
        assert_eq!(leave(fs::INITIAL, Kept::Saved), (false, Kept::Nothing));
        assert_eq!(leave(fs::OFF, Kept::Saved), (false, Kept::Nothing));
        assert_eq!(arrive(Kept::Saved), (true, fs::CLEAN));
        assert_eq!(arrive(Kept::Nothing), (false, fs::OFF));
        assert!(first_use(fs::OFF));
        assert!(!first_use(fs::INITIAL) && !first_use(fs::CLEAN) && !first_use(fs::DIRTY));
        assert_eq!(fs::of(fs::DIRTY << fs::SHIFT | 0x122), fs::DIRTY);
    }

    /// 32 registers and fcsr.
    const REGISTERS: usize = 33;

    /// A hart as far as FP goes: its registers and FS, moved by the
    /// hardware's rules (a write makes Dirty; Off traps).
    struct Hart {
        registers: [u64; REGISTERS],
        fs: u64,
        running: Option<usize>,
    }

    struct Thread {
        record: [u64; REGISTERS],
        kept: Kept,
        /// What the thread last wrote: what it must read back.
        expect: [u64; REGISTERS],
        on: Option<usize>,
    }

    impl Hart {
        /// The trap and the kernel's answer, when FS is Off.
        fn touch(&mut self) {
            if self.fs == fs::OFF {
                assert!(first_use(self.fs));
                self.registers = [0; REGISTERS];
                self.fs = fs::INITIAL;
            }
        }
    }

    struct Random(u64);

    impl Random {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }
    }

    #[test]
    fn no_thread_sees_another_s_registers_and_none_loses_its_own() {
        // Four harts, eight threads, a million random steps: switches
        // (a thread to any hart it is not running on), FP writes and
        // reads, threads ending and new ones taking their place. Every read must give what the thread itself last
        // wrote - zero if it never wrote that register - whatever ran
        // in between, on whichever hart.
        let mut harts: Vec<Hart> = (0..4).map(|_| Hart { registers: [0xBAD; REGISTERS], fs: fs::DIRTY, running: None }).collect();
        let mut threads: Vec<Thread> = (0..8).map(|_| Thread { record: [0; REGISTERS], kept: Kept::Nothing, expect: [0; REGISTERS], on: None }).collect();
        let mut random = Random(0x9E37_79B9_7F4A_7C15);
        let (mut saves, mut restores, mut zeroings) = (0u64, 0u64, 0u64);
        for step in 0..1_000_000u64 {
            let h = random.below(harts.len());
            match random.below(6) {
                5 => {
                    // A thread ends and a new one takes its place: its
                    // record is whatever memory it got (never read
                    // before it is written), and it expects zeros.
                    let t = random.below(threads.len());
                    if threads[t].on.is_none() {
                        threads[t] = Thread { record: [0xDEAD; REGISTERS], kept: Kept::Nothing, expect: [0; REGISTERS], on: None };
                    }
                }
                0 => {
                    // A switch on hart h, to a thread not running elsewhere.
                    let t = random.below(threads.len());
                    if threads[t].on.is_some() {
                        continue;
                    }
                    let hart = &mut harts[h];
                    if let Some(old) = hart.running.take() {
                        let (save, kept) = leave(hart.fs, threads[old].kept);
                        if save {
                            threads[old].record = hart.registers;
                            saves += 1;
                        }
                        threads[old].kept = kept;
                        threads[old].on = None;
                    }
                    let (restore, fs) = arrive(threads[t].kept);
                    if restore {
                        hart.registers = threads[t].record;
                        restores += 1;
                    }
                    hart.fs = fs;
                    hart.running = Some(t);
                    threads[t].on = Some(h);
                }
                1 => {
                    let Some(t) = harts[h].running else { continue };
                    let hart = &mut harts[h];
                    if hart.fs == fs::OFF {
                        zeroings += 1;
                    }
                    hart.touch();
                    let r = random.below(REGISTERS);
                    hart.registers[r] = step;
                    hart.fs = fs::DIRTY;
                    threads[t].expect[r] = step;
                }
                _ => {
                    let Some(t) = harts[h].running else { continue };
                    let hart = &mut harts[h];
                    hart.touch();
                    let r = random.below(REGISTERS);
                    assert_eq!(hart.registers[r], threads[t].expect[r], "step {step}: thread {t} on hart {h}, register {r}");
                }
            }
        }
        // The cases all happened, many times.
        assert!(saves > 1000 && restores > 1000 && zeroings > 100, "{saves} {restores} {zeroings}");
    }
}
