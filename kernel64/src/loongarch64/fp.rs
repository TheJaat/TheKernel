//! A program's floating-point registers on LoongArch (f0-f31, the eight
//! condition flags fcc0-fcc7 and fcsr0): when the kernel saves them,
//! restores them or clears them - decided here, by EUEN.FPE, and tested
//! on the host. The kernel's half, which moves the registers, is
//! arch/loongarch64/context.rs (K170).
//!
//! RISC-V's FS tells the kernel whether the registers changed (Dirty).
//! LoongArch has no such note: EUEN.FPE is only on or off, and with it
//! off every FP instruction traps (FPD, "floating point disabled"). So:
//!
//! - **A thread leaving the CPU** with FPE on keeps its registers: they
//!   may have changed, and nothing says whether they did. With FPE off
//!   it has used none since it arrived, and its record is unchanged.
//! - **A thread arriving** with registers kept gets them back, with FPE
//!   on. With none kept, FPE is off: the registers still hold the last
//!   thread's values, but no instruction of the new one can read them.
//! - **A program's first FP instruction** then traps. The kernel zeroes
//!   every FP register, the flags and fcsr0, turns FPE on and runs the
//!   instruction again. That is the only way from off to on with nothing
//!   restored, so a thread never sees another's values.
//! - **An FPD trap with FPE on** cannot come from a program's use of the
//!   FPU; it is taken as the program's fault (SIGILL).
//!
//! The price of having no Dirty bit: once a thread has used floating
//! point, every switch saves and restores its registers (34 words each
//! way), whether it used them or not. A thread that never uses floating
//! point costs nothing.
//!
//! The vector units (LSX, LASX: EUEN.SXE and ASXE) stay off. Their
//! registers widen the FP ones, and keeping them is not written yet, so
//! programs are built without them; a vector instruction traps and the
//! program gets SIGILL.

/// EUEN's bits.
pub mod euen {
    /// The FPU: f0-f31, fcc0-fcc7 and fcsr0 usable.
    pub const FPE: u64 = 1 << 0;
    /// LSX, the 128-bit vectors (not used).
    pub const SXE: u64 = 1 << 1;
    /// LASX, the 256-bit vectors (not used).
    pub const ASXE: u64 = 1 << 2;

    /// Whether the FPU is on in an EUEN value.
    pub const fn fpu_on(euen: u64) -> bool {
        euen & FPE != 0
    }
}

/// What a thread's record holds: f0-f31, then fcc0-fcc7 packed one per
/// byte (fcc0 in the lowest), then fcsr0.
pub const WORDS: usize = 34;
/// Where the packed condition flags go in the record, and fcsr0.
pub const FCC_WORD: usize = 32;
pub const FCSR_WORD: usize = 33;

/// What a thread's record holds of its FP registers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Kept {
    /// Nothing: never used - it starts again from zero.
    #[default]
    Nothing,
    /// Its registers, saved when it last left a CPU with the FPU on.
    Saved,
}

/// A thread leaves the CPU with the FPU on or off: whether its
/// registers must be saved now, and what its record holds afterwards.
pub fn leave(fpu_on: bool, kept: Kept) -> (bool, Kept) {
    if fpu_on {
        (true, Kept::Saved)
    } else {
        // Untouched since it arrived: arriving with something kept
        // turns the FPU on, so this is a thread that never used it.
        (false, kept)
    }
}

/// A thread arrives on the CPU: whether to restore its registers, and
/// whether the FPU is on while it runs.
pub fn arrive(kept: Kept) -> (bool, bool) {
    match kept {
        Kept::Saved => (true, true),
        Kept::Nothing => (false, false),
    }
}

/// A program's FPD trap with the FPU `fpu_on`: true if it is its first
/// use of floating point - clear the registers, FPU on, run it again -
/// false if not (the FPU was on: not a use the kernel can answer).
pub fn first_use(fpu_on: bool) -> bool {
    !fpu_on
}

/// The eight condition flags (each 0 or 1, as `movcf2gr` gives them)
/// as the record's one word, and back.
pub fn pack_flags(flags: [u64; 8]) -> u64 {
    flags.iter().enumerate().fold(0, |word, (n, &flag)| word | (flag & 1) << (8 * n))
}

pub fn unpack_flags(word: u64) -> [u64; 8] {
    core::array::from_fn(|n| (word >> (8 * n)) & 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;

    #[test]
    fn the_table() {
        assert_eq!(leave(true, Kept::Nothing), (true, Kept::Saved));
        assert_eq!(leave(true, Kept::Saved), (true, Kept::Saved));
        assert_eq!(leave(false, Kept::Nothing), (false, Kept::Nothing));
        assert_eq!(leave(false, Kept::Saved), (false, Kept::Saved));
        assert_eq!(arrive(Kept::Saved), (true, true));
        assert_eq!(arrive(Kept::Nothing), (false, false));
        assert!(first_use(false));
        assert!(!first_use(true));
        assert!(euen::fpu_on(euen::FPE | euen::SXE));
        assert!(!euen::fpu_on(euen::SXE | euen::ASXE));
    }

    #[test]
    fn the_flags_round_trip_in_one_word() {
        let flags = [1, 0, 1, 1, 0, 0, 0, 1];
        let word = pack_flags(flags);
        assert_eq!(word, 0x0100_0000_0101_0001);
        assert_eq!(unpack_flags(word), flags);
        assert_eq!(pack_flags([0; 8]), 0);
        assert_eq!(unpack_flags(pack_flags([1; 8])), [1; 8]);
        // Only bit 0 of each flag is kept, as movgr2cf takes it.
        assert_eq!(pack_flags([3, 2, 0, 0, 0, 0, 0, 0]), 1);
    }

    /// A CPU as far as floating point goes: its registers and FPE,
    /// moved by the hardware's rules (off traps).
    struct Cpu {
        registers: [u64; WORDS],
        fpu_on: bool,
        running: Option<usize>,
    }

    struct Thread {
        record: [u64; WORDS],
        kept: Kept,
        /// What the thread last wrote: what it must read back.
        expect: [u64; WORDS],
        on: Option<usize>,
    }

    impl Cpu {
        /// The FPD trap and the kernel's answer, when the FPU is off.
        fn touch(&mut self) {
            if !self.fpu_on {
                assert!(first_use(self.fpu_on));
                self.registers = [0; WORDS];
                self.fpu_on = true;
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
        // Four CPUs, eight threads, 300 000 random steps: switches, FP
        // writes and reads, threads ending and new ones taking their
        // place. Every read must give what the thread itself last wrote
        // - zero if it never wrote that register - whatever ran in
        // between, on whichever CPU.
        let mut cpus: Vec<Cpu> = (0..4).map(|_| Cpu { registers: [0xBAD; WORDS], fpu_on: true, running: None }).collect();
        let mut threads: Vec<Thread> = (0..8).map(|_| Thread { record: [0; WORDS], kept: Kept::Nothing, expect: [0; WORDS], on: None }).collect();
        let mut random = Random(0x9E37_79B9_7F4A_7C15);
        let (mut saves, mut restores, mut zeroings) = (0u64, 0u64, 0u64);
        for step in 1..300_000u64 {
            let c = random.below(cpus.len());
            match random.below(6) {
                5 => {
                    let t = random.below(threads.len());
                    if threads[t].on.is_none() {
                        threads[t] = Thread { record: [0xDEAD; WORDS], kept: Kept::Nothing, expect: [0; WORDS], on: None };
                    }
                }
                0 => {
                    let t = random.below(threads.len());
                    if threads[t].on.is_some() {
                        continue;
                    }
                    let cpu = &mut cpus[c];
                    if let Some(old) = cpu.running.take() {
                        let (save, kept) = leave(cpu.fpu_on, threads[old].kept);
                        if save {
                            threads[old].record = cpu.registers;
                            saves += 1;
                        }
                        threads[old].kept = kept;
                        threads[old].on = None;
                    }
                    let (restore, on) = arrive(threads[t].kept);
                    if restore {
                        cpu.registers = threads[t].record;
                        restores += 1;
                    }
                    cpu.fpu_on = on;
                    cpu.running = Some(t);
                    threads[t].on = Some(c);
                }
                1 => {
                    let Some(t) = cpus[c].running else { continue };
                    let cpu = &mut cpus[c];
                    if !cpu.fpu_on {
                        zeroings += 1;
                    }
                    cpu.touch();
                    let r = random.below(WORDS);
                    cpu.registers[r] = step;
                    threads[t].expect[r] = step;
                }
                _ => {
                    let Some(t) = cpus[c].running else { continue };
                    let cpu = &mut cpus[c];
                    cpu.touch();
                    let r = random.below(WORDS);
                    assert_eq!(cpu.registers[r], threads[t].expect[r], "step {step}: thread {t} on CPU {c}, register {r}");
                }
            }
        }
        assert!(saves > 1000 && restores > 1000 && zeroings > 100, "{saves} {restores} {zeroings}");
    }
}
