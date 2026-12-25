//! The other harts (K169's step 8): the parts of starting and reaching
//! them that are only arithmetic and agreement, kept here so that they
//! are tested on the host. The kernel's half, which calls the firmware
//! and runs on the harts, is arch/riscv64/smp.rs.
//!
//! A RISC-V kernel does not start its CPUs itself. The firmware below
//! it (the SBI) does, when asked: HSM's HART_START takes a hart's id, a
//! physical address and one number, and the hart begins there in
//! supervisor mode, MMU off, with its id in a0 and the number in a1.
//! Other harts are reached the same way: a software interrupt
//! (`send_ipi`) or a fence done for the kernel on each of them (the
//! RFENCE extension), naming the harts as a mask and a base - which
//! is all this file has to compute.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};

/// What an SBI call can answer besides success (the SBI specification,
/// "standard SBI errors"). The firmware returns them as negative
/// numbers in a0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Failed,
    NotSupported,
    InvalidParameter,
    Denied,
    InvalidAddress,
    AlreadyAvailable,
    AlreadyStarted,
    AlreadyStopped,
    Other(i64),
}

/// An SBI call's error code as a result: 0 is success.
pub fn result(error: i64) -> Result<(), Error> {
    Err(match error {
        0 => return Ok(()),
        -1 => Error::Failed,
        -2 => Error::NotSupported,
        -3 => Error::InvalidParameter,
        -4 => Error::Denied,
        -5 => Error::InvalidAddress,
        -6 => Error::AlreadyAvailable,
        -7 => Error::AlreadyStarted,
        -8 => Error::AlreadyStopped,
        other => Error::Other(other),
    })
}

/// Where a hart is, as HSM's HART_GET_STATUS says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Started,
    Stopped,
    StartPending,
    StopPending,
    Suspended,
    SuspendPending,
    ResumePending,
    Unknown(u64),
}

impl State {
    pub fn from_status(value: u64) -> State {
        match value {
            0 => State::Started,
            1 => State::Stopped,
            2 => State::StartPending,
            3 => State::StopPending,
            4 => State::Suspended,
            5 => State::SuspendPending,
            6 => State::ResumePending,
            other => State::Unknown(other),
        }
    }

    /// Whether HART_START may be asked for this hart: only a stopped
    /// one can be started (any other answers ALREADY_AVAILABLE or
    /// INVALID_PARAM). A hart the firmware left running is not the
    /// kernel's to start - it may be in the firmware's own loop, or
    /// another kernel's.
    pub fn startable(self) -> bool {
        self == State::Stopped
    }
}

/// Which harts to start, and which entry of the tree's list the boot
/// hart is.
#[derive(Debug, PartialEq, Eq)]
pub struct Plan {
    /// The boot hart's place in the tree's list (`Machine::cpus`), if it
    /// is listed: the PLIC's contexts are given by that place.
    pub boot: Option<usize>,
    /// The harts to start, in the tree's order: (place in the list, id).
    pub start: Vec<(usize, u64)>,
    /// Harts that could have been started but are over the limit.
    pub left_asleep: usize,
}

/// Decides which harts to start: every one the tree lists that is not
/// the boot hart, each once, up to `max` CPUs in all.
///
/// The boot hart is known by the id the firmware gave it (a0 at the
/// kernel's first instruction), not by being listed first: OpenSBI
/// picks its boot hart by lottery, and on a machine with several any of
/// them may win.
pub fn plan(listed: &[u64], boot: u64, max: usize) -> Plan {
    let mut start: Vec<(usize, u64)> = Vec::new();
    let mut left_asleep = 0;
    let boot_place = listed.iter().position(|&hart| hart == boot);
    for (place, &hart) in listed.iter().enumerate() {
        if hart == boot || start.iter().any(|&(_, seen)| seen == hart) {
            continue;
        }
        if start.len() + 1 < max.max(1) {
            start.push((place, hart));
        } else {
            left_asleep += 1;
        }
    }
    Plan { boot: boot_place, start, left_asleep }
}

/// Names `harts` - any order, repeats allowed - in the SBI's form: a
/// mask and a base, bit n of the mask meaning hart `base + n`. Calls
/// `each(mask, base)` once per window of ids that holds any of them,
/// from the lowest id up, so a machine whose ids are spread out needs
/// one call per window, and one whose ids are 0 to 63 needs one.
///
/// A window is as wide as the SBI's `unsigned long`: 64 ids on RV64, 32
/// on RV32 (K175, k175-rv32-2), where a wider mask would be cut to its
/// low half by the register and the harts above lost.
///
/// (A base of all ones means "every hart" to the SBI; that form is not
/// used, since the kernel never means the hart it runs on as well.)
pub fn windows(harts: &[u64], each: impl FnMut(u64, u64)) {
    windows_of(harts, usize::BITS as u64, each)
}

/// `windows` with windows of `bits` ids (1 to 64): the host tests give
/// RV32's 32 here.
pub fn windows_of(harts: &[u64], bits: u64, mut each: impl FnMut(u64, u64)) {
    let mut from = 0u64;
    loop {
        let Some(base) = harts.iter().copied().filter(|&hart| hart >= from).min() else {
            return;
        };
        let mut mask = 0u64;
        for &hart in harts {
            if hart >= base && hart - base < bits {
                mask |= 1 << (hart - base);
            }
        }
        each(mask, base);
        match base.checked_add(bits) {
            Some(next) => from = next,
            None => return,
        }
    }
}

/// The agreement between the boot hart and the one it starts: who
/// gives up on whom. The started hart moves it from STARTING to ARRIVED
/// as its first act, before it touches anything shared, and to AWAKE
/// once set up; the boot hart, tired of waiting, moves it to ABANDONED.
/// Each move is a compare-and-exchange, so exactly one side wins: a
/// hart that comes too late sees ABANDONED and does nothing, and a
/// boot hart that gives up in the very moment the hart answered sees
/// the answer and counts it. (AArch64's smp.rs keeps the same states
/// inline.)
pub struct Handshake(AtomicUsize);

impl Handshake {
    pub const STARTING: usize = 0;
    pub const ARRIVED: usize = 1;
    pub const AWAKE: usize = 2;
    pub const ABANDONED: usize = 3;

    pub const fn new() -> Handshake {
        Handshake(AtomicUsize::new(Handshake::STARTING))
    }

    /// The boot hart, before asking for the next hart: everything it
    /// wrote for that hart is seen by it with this (Release).
    pub fn begin(&self) {
        self.0.store(Handshake::STARTING, Ordering::Release);
    }

    pub fn get(&self) -> usize {
        self.0.load(Ordering::Acquire)
    }

    /// The started hart's first act. False: it was given up on, and
    /// must stop where it is.
    pub fn arrive(&self) -> bool {
        self.0.compare_exchange(Handshake::STARTING, Handshake::ARRIVED, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }

    /// The started hart, set up. False: given up on while it set
    /// itself up.
    pub fn awake(&self) -> bool {
        self.0.compare_exchange(Handshake::ARRIVED, Handshake::AWAKE, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }

    /// The boot hart, done waiting for the hart to leave `from`: true if
    /// it did leave it (it answered, perhaps just now), false if it is
    /// now abandoned.
    pub fn moved_on(&self, from: usize) -> bool {
        self.0.compare_exchange(from, Handshake::ABANDONED, Ordering::AcqRel, Ordering::Acquire).is_err()
    }
}

impl Default for Handshake {
    fn default() -> Handshake {
        Handshake::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn errors() {
        assert_eq!(result(0), Ok(()));
        assert_eq!(result(-2), Err(Error::NotSupported));
        assert_eq!(result(-3), Err(Error::InvalidParameter));
        assert_eq!(result(-6), Err(Error::AlreadyAvailable));
        assert_eq!(result(-8), Err(Error::AlreadyStopped));
        assert_eq!(result(-42), Err(Error::Other(-42)));
    }

    #[test]
    fn states() {
        assert_eq!(State::from_status(0), State::Started);
        assert_eq!(State::from_status(1), State::Stopped);
        assert_eq!(State::from_status(2), State::StartPending);
        assert_eq!(State::from_status(6), State::ResumePending);
        assert_eq!(State::from_status(7), State::Unknown(7));
        assert!(State::Stopped.startable());
        for value in [0, 2, 3, 4, 5, 6, 9] {
            assert!(!State::from_status(value).startable(), "{value}");
        }
    }

    #[test]
    fn the_boot_hart_wherever_it_is_listed() {
        // QEMU's virt with -smp 4, OpenSBI's lottery won by hart 2.
        let plan = plan(&[0, 1, 2, 3], 2, 256);
        assert_eq!(plan.boot, Some(2));
        assert_eq!(plan.start, vec![(0, 0), (1, 1), (3, 3)]);
        assert_eq!(plan.left_asleep, 0);
        // Ids with holes, listed out of order, one twice.
        let plan = super::plan(&[8, 3, 0x20, 3], 0x20, 256);
        assert_eq!(plan.boot, Some(2));
        assert_eq!(plan.start, vec![(0, 8), (1, 3)]);
        // A boot hart the tree does not list: the others still start,
        // but there is no place to take its PLIC context from.
        let plan = super::plan(&[0, 1], 5, 256);
        assert_eq!(plan.boot, None);
        assert_eq!(plan.start, vec![(0, 0), (1, 1)]);
    }

    #[test]
    fn the_limit() {
        let plan = plan(&[0, 1, 2, 3, 4], 0, 3);
        assert_eq!(plan.start, vec![(1, 1), (2, 2)]);
        assert_eq!(plan.left_asleep, 2);
        // A limit of 1 (or 0): the boot hart alone.
        assert_eq!(super::plan(&[0, 1], 0, 1).start, vec![]);
        assert_eq!(super::plan(&[0, 1], 0, 0).left_asleep, 1);
    }

    fn all(harts: &[u64]) -> Vec<(u64, u64)> {
        let mut out = Vec::new();
        windows(harts, |mask, base| out.push((mask, base)));
        out
    }

    #[test]
    fn hart_masks() {
        assert_eq!(all(&[]), vec![]);
        assert_eq!(all(&[1, 3]), vec![(0b101, 1)]);
        assert_eq!(all(&[3, 1, 3]), vec![(0b101, 1)]);
        // 64 apart: two windows.
        assert_eq!(all(&[0, 63, 64]), vec![(1 | 1 << 63, 0), (1, 64)]);
        assert_eq!(all(&[200, 5, 68]), vec![(1 | 1 << 63, 5), (1, 200)]);
        assert_eq!(all(&[5, 69]), vec![(1, 5), (1, 69)]);
        // At the top of the range: no overflow, no endless loop.
        assert_eq!(all(&[u64::MAX, u64::MAX - 63]), vec![(1 | 1 << 63, u64::MAX - 63)]);
        assert_eq!(all(&[u64::MAX]), vec![(1, u64::MAX)]);
        // Every hart named exactly once, for any set.
        let harts: Vec<u64> = (0..300).filter(|n| n % 7 == 0 || n % 11 == 3).collect();
        let mut named = Vec::new();
        for (mask, base) in all(&harts) {
            for bit in 0..64 {
                if mask & 1 << bit != 0 {
                    named.push(base + bit);
                }
            }
        }
        assert_eq!(named, harts);
    }

    fn all_of(harts: &[u64], bits: u64) -> Vec<(u64, u64)> {
        let mut out = Vec::new();
        windows_of(harts, bits, |mask, base| out.push((mask, base)));
        out
    }

    #[test]
    fn hart_masks_of_32_bits() {
        // RV32 (k175-rv32-2): an SBI mask is 32 bits, so ids 32 apart are
        // two windows, and no mask has a bit above 31.
        assert_eq!(all_of(&[1, 3], 32), vec![(0b101, 1)]);
        assert_eq!(all_of(&[0, 31, 32], 32), vec![(1 | 1 << 31, 0), (1, 32)]);
        assert_eq!(all_of(&[0, 63], 32), vec![(1, 0), (1, 63)]);
        assert_eq!(all_of(&[u64::MAX, u64::MAX - 31], 32), vec![(1 | 1 << 31, u64::MAX - 31)]);
        let harts: Vec<u64> = (0..300).filter(|n| n % 5 == 0 || n % 13 == 4).collect();
        let mut named = Vec::new();
        for (mask, base) in all_of(&harts, 32) {
            assert_eq!(mask >> 32, 0, "a mask wider than RV32's register");
            for bit in 0..32 {
                if mask & 1 << bit != 0 {
                    named.push(base + bit);
                }
            }
        }
        assert_eq!(named, harts);
        // 64 is `windows` on the host.
        assert_eq!(all_of(&[0, 63, 64], 64), all(&[0, 63, 64]));
    }

    #[test]
    fn a_handshake_has_one_winner() {
        // Answered in time.
        let shake = Handshake::new();
        assert!(shake.arrive());
        assert!(shake.moved_on(Handshake::STARTING));
        assert!(shake.awake());
        assert!(shake.moved_on(Handshake::ARRIVED));
        assert_eq!(shake.get(), Handshake::AWAKE);
        // Given up on before it came: it must not go on.
        shake.begin();
        assert!(!shake.moved_on(Handshake::STARTING));
        assert!(!shake.arrive());
        assert_eq!(shake.get(), Handshake::ABANDONED);
        // Given up on while setting itself up.
        shake.begin();
        assert!(shake.arrive());
        assert!(!shake.moved_on(Handshake::ARRIVED));
        assert!(!shake.awake());
    }

    #[test]
    fn a_handshake_raced_from_two_threads() {
        // The hart and the boot hart racing, many times: whoever wins,
        // both agree - the hart went on exactly when the boot hart
        // counted it.
        extern crate std;
        use std::sync::Arc;
        for _ in 0..2000 {
            let shake = Arc::new(Handshake::new());
            let hart = {
                let shake = shake.clone();
                std::thread::spawn(move || shake.arrive() && shake.awake())
            };
            let counted = shake.moved_on(Handshake::STARTING) && shake.moved_on(Handshake::ARRIVED);
            let went_on = hart.join().unwrap();
            assert_eq!(counted, went_on);
        }
    }
}
