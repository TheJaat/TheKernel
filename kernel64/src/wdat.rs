//! ACPI's WDAT: a hardware watchdog described by the firmware (K223,
//! watchdog-wdat-1).
//!
//! Every chipset keeps its watchdog somewhere else. The table says where,
//! as instructions: for each action (feed it, set its count, run, stop)
//! which register to read or write, with what value and mask. One driver
//! then serves them all - AMD's, and Intel's after the ICH9 - as
//! Windows', for which firmware makes the table, and Linux' do.
//!
//! The table is the firmware's word, and a wrong one resets a healthy
//! machine or writes where it should not. So it is used only whole: an
//! instruction that is needed and does not make sense refuses the table,
//! with the reason said, and the machine runs without.
//!
//! Pure: what a register is, the caller knows (`Registers`). Host-tested.

use alloc::vec::Vec;

/// The actions used, by the table's numbers.
pub mod action {
    /// The count starts again from what SET_COUNTDOWN set.
    pub const RESET: u8 = 1;
    pub const SET_COUNTDOWN: u8 = 6;
    pub const GET_RUNNING: u8 = 8;
    pub const SET_RUNNING: u8 = 9;
    pub const SET_STOPPED: u8 = 11;
    /// That it resets the machine, and not only tells it.
    pub const GET_REBOOT: u8 = 16;
    pub const SET_REBOOT: u8 = 17;
    /// Whether it reset the machine before this boot; and that forgotten.
    pub const GET_STATUS: u8 = 32;
    pub const SET_STATUS: u8 = 33;
}
use action::*;

const USED: [u8; 9] = [RESET, SET_COUNTDOWN, GET_RUNNING, SET_RUNNING, SET_STOPPED, GET_REBOOT, SET_REBOOT, GET_STATUS, SET_STATUS];
/// Without these there is nothing to arm, feed or hold.
const NEEDED: [u8; 4] = [RESET, SET_COUNTDOWN, SET_RUNNING, SET_STOPPED];

/// After the ACPI header: the watchdog's own header, then the entries.
const HEADER: usize = 36;
const ENTRIES: usize = HEADER + 32;
const ENTRY: usize = 24;
/// Real tables have a dozen.
const ENTRIES_MAX: usize = 64;

/// The real-time clock's ports and its memory. Some firmware keeps the
/// watchdog's state there, and Linux leaves such a table alone: the index
/// port is shared with the clock's driver, which would be read wrongly
/// between the two.
const CMOS: core::ops::RangeInclusive<u64> = 0x70..=0x77;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Space {
    Memory,
    Port,
}

/// A register: where, how wide an access (1, 2 or 4 bytes), and how far
/// up in it the value stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Register {
    pub space: Space,
    pub address: u64,
    pub bytes: u8,
    pub shift: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Does {
    /// Is the register's value this one?
    ReadValue,
    WriteValue,
    /// The count the caller gives.
    WriteCountdown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Instruction {
    action: u8,
    does: Does,
    /// The register's other bits stay.
    preserve: bool,
    pub register: Register,
    value: u32,
    mask: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bad {
    /// Shorter than it says it is, or than it must be.
    Length,
    /// The firmware made it and says it is not to be used.
    Off,
    /// A period of 0 ms, or no count possible.
    Times,
    /// No instruction for this action.
    Missing(u8),
    /// This action's instruction is none a watchdog can have.
    Instruction(u8),
    /// It is kept in the real-time clock's memory.
    Cmos,
    /// This action's register is ordinary memory, or no place at all.
    Place(u8),
}

/// What reads and writes the registers. `n` is the instruction's place in
/// `Wdat::instructions`, for a caller that has each one mapped.
pub trait Registers {
    fn read(&self, n: usize, register: &Register) -> u32;
    fn write(&self, n: usize, register: &Register, value: u32);
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wdat {
    /// One count, in milliseconds.
    pub period_ms: u32,
    min: u32,
    max: u32,
    pub instructions: Vec<Instruction>,
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    bytes.get(at..at + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

impl Wdat {
    /// From the whole table, its checksum verified. `is_memory`: whether
    /// any of these `bytes` at a physical address is the machine's memory
    /// in use, which no register is.
    pub fn parse(table: &[u8], is_memory: impl Fn(u64, u64) -> bool) -> Result<Wdat, Bad> {
        if table.len() < ENTRIES {
            return Err(Bad::Length);
        }
        let count = u32_at(table, ENTRIES - 4) as usize;
        if count > ENTRIES_MAX || table.len() < ENTRIES + count * ENTRY {
            return Err(Bad::Length);
        }
        if table[60] & 1 == 0 {
            return Err(Bad::Off);
        }
        let (period_ms, max, min) = (u32_at(table, 48), u32_at(table, 52), u32_at(table, 56));
        if period_ms == 0 || max == 0 || min > max {
            return Err(Bad::Times);
        }
        let mut instructions = Vec::new();
        for entry in table[ENTRIES..].chunks_exact(ENTRY).take(count) {
            if USED.contains(&entry[0]) {
                instructions.push(instruction(entry, &is_memory)?);
            }
        }
        for needed in NEEDED {
            if !instructions.iter().any(|i| i.action == needed) {
                return Err(Bad::Missing(needed));
            }
        }
        Ok(Wdat { period_ms, min, max, instructions })
    }

    /// The pages of every system-memory register the table names, for
    /// any action, whether or not the watchdog is usable (switched off,
    /// odd times, actions missing: `parse` refuses those): what no
    /// platform device may be given (platform-dev-1's fourth review).
    /// Bad::Length only for entries that cannot be read whole.
    pub fn memory_pages(table: &[u8]) -> Result<Vec<core::ops::Range<u64>>, Bad> {
        const PAGE: u64 = 4096;
        if table.len() < ENTRIES {
            return Err(Bad::Length);
        }
        let count = u32_at(table, ENTRIES - 4) as usize;
        if count.checked_mul(ENTRY).and_then(|n| n.checked_add(ENTRIES)).is_none_or(|n| table.len() < n) {
            return Err(Bad::Length);
        }
        let mut pages = Vec::new();
        for entry in table[ENTRIES..].chunks_exact(ENTRY).take(count) {
            let address = u64::from(u32_at(entry, 8)) | u64::from(u32_at(entry, 12)) << 32;
            if entry[4] != 0 || address == 0 {
                continue;
            }
            // Its access size, or the widest (8 bytes) where it says none.
            let bytes = match entry[7] {
                1 => 1,
                2 => 2,
                3 => 4,
                _ => 8,
            };
            let end = address.checked_add(bytes).and_then(|end| end.checked_next_multiple_of(PAGE)).ok_or(Bad::Length)?;
            pages.push(address & !(PAGE - 1)..end);
        }
        Ok(pages)
    }

    /// The count that lasts `ms`, or as near as this watchdog can.
    fn count(&self, ms: u64) -> u32 {
        let count = ms.div_ceil(u64::from(self.period_ms)).min(u64::from(u32::MAX)) as u32;
        count.clamp(self.min.max(1), self.max)
    }

    /// How long it really lasts when asked for `ms`.
    pub fn lasts(&self, ms: u64) -> u64 {
        u64::from(self.count(ms)) * u64::from(self.period_ms)
    }

    /// Every instruction of `action`, in the table's order. What the last
    /// read said; None if the table has none.
    fn run(&self, registers: &impl Registers, action: u8, count: u32) -> Option<bool> {
        let mut said = None;
        for (n, i) in self.instructions.iter().enumerate().filter(|(_, i)| i.action == action) {
            let r = &i.register;
            let value = match i.does {
                Does::ReadValue => {
                    said = Some((registers.read(n, r) >> r.shift) & i.mask == i.value);
                    continue;
                }
                Does::WriteValue => i.value,
                Does::WriteCountdown => count,
            };
            let mut word = (value & i.mask) << r.shift;
            if i.preserve {
                word |= registers.read(n, r) & !(i.mask << r.shift);
            }
            registers.write(n, r, word);
            said = said.or(Some(true));
        }
        said
    }

    /// Whether it reset the machine before this boot; forgotten then.
    pub fn did_reset(&self, registers: &impl Registers) -> bool {
        let did = self.run(registers, GET_STATUS, 0) == Some(true);
        if did {
            self.run(registers, SET_STATUS, 0);
        }
        did
    }

    /// Started, to reset the machine `lasts(ms)` after its last feeding.
    /// False if it then says it does not run, or would not reset: it is
    /// stopped again.
    pub fn start(&self, registers: &impl Registers, ms: u64) -> bool {
        // The count first, and begun anew: the firmware may have left it
        // running, with little time to go.
        self.set(registers, ms);
        self.run(registers, SET_REBOOT, 0);
        self.run(registers, SET_RUNNING, 0);
        self.feed(registers);
        let no = |action| self.run(registers, action, 0) == Some(false);
        if no(GET_RUNNING) || no(GET_REBOOT) {
            self.stop(registers);
            return false;
        }
        true
    }

    /// Another time to last, from now.
    pub fn set(&self, registers: &impl Registers, ms: u64) {
        self.run(registers, SET_COUNTDOWN, self.count(ms));
        self.feed(registers);
    }

    pub fn feed(&self, registers: &impl Registers) {
        self.run(registers, RESET, 0);
    }

    pub fn stop(&self, registers: &impl Registers) {
        self.run(registers, SET_STOPPED, 0);
    }

    /// It runs on after `stop`.
    pub fn go_on(&self, registers: &impl Registers) {
        self.run(registers, SET_RUNNING, 0);
    }
}

fn instruction(entry: &[u8], is_memory: &impl Fn(u64, u64) -> bool) -> Result<Instruction, Bad> {
    let action = entry[0];
    let bad = Err(Bad::Instruction(action));
    let does = match entry[1] & 0x7F {
        0 => Does::ReadValue,
        2 => Does::WriteValue,
        3 => Does::WriteCountdown,
        _ => return bad,
    };
    let reads = matches!(action, GET_RUNNING | GET_REBOOT | GET_STATUS);
    if reads != (does == Does::ReadValue) || (action == SET_COUNTDOWN) != (does == Does::WriteCountdown) {
        return bad;
    }
    // A generic address: space, width, offset, access size, address.
    let (space, width, shift) = (entry[4], entry[5], entry[6]);
    // No access size given (it came with ACPI 3): the register's width.
    let bytes = match (entry[7], width) {
        (1, _) | (0, 1..=8) => 1,
        (2, _) | (0, 9..=16) => 2,
        (3, _) | (0, 17..=32) => 4,
        _ => return bad,
    };
    let mask = u32_at(entry, 20);
    let bits = u32::from(bytes) * 8;
    // The value's bits inside the register.
    if u32::from(shift) >= bits || mask == 0 || (u64::from(mask) << shift) >> bits != 0 {
        return bad;
    }
    let address = u64::from(u32_at(entry, 8)) | u64::from(u32_at(entry, 12)) << 32;
    let size = u64::from(bytes);
    if address == 0 || address % size != 0 || address.checked_add(size).is_none() {
        return Err(Bad::Place(action));
    }
    let space = match space {
        0 if !is_memory(address, size) => Space::Memory,
        1 if address + size <= 0x1_0000 => {
            if CMOS.contains(&address) {
                return Err(Bad::Cmos);
            }
            Space::Port
        }
        _ => return Err(Bad::Place(action)),
    };
    Ok(Instruction { action, does, preserve: entry[1] & 0x80 != 0, register: Register { space, address, bytes, shift }, value: u32_at(entry, 16), mask })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::vec;

    const READ: u8 = 0;
    const WRITE: u8 = 2;
    const COUNT: u8 = 3;
    const KEEP: u8 = 0x80;

    /// (action, instruction, space, access size, shift, address, value, mask)
    type Entry = (u8, u8, u8, u8, u8, u64, u32, u32);

    /// The ICH9's TCO, as the boot test's table has it (tools/fake-wdat.py).
    const TCO: [Entry; 10] = [
        (RESET, WRITE, 1, 2, 0, 0x660, 1, 0xFFFF),
        (SET_COUNTDOWN, COUNT | KEEP, 1, 2, 0, 0x672, 0, 0x3FF),
        (GET_RUNNING, READ, 1, 2, 11, 0x668, 0, 1),
        (SET_RUNNING, WRITE | KEEP, 1, 2, 11, 0x668, 0, 1),
        (SET_STOPPED, WRITE | KEEP, 1, 2, 11, 0x668, 1, 1),
        (GET_REBOOT, READ, 0, 3, 5, 0xFED1_F410, 0, 1),
        (SET_REBOOT, WRITE | KEEP, 0, 3, 5, 0xFED1_F410, 0, 1),
        (GET_STATUS, READ, 1, 2, 1, 0x666, 1, 1),
        (SET_STATUS, WRITE, 1, 2, 1, 0x666, 3, 3),
        // Asked for by nobody here, and nonsense: passed over.
        (19, 0x55, 9, 9, 99, 0, 0, 0),
    ];

    fn table(flags: u8, period: u32, max: u32, min: u32, entries: &[Entry]) -> Vec<u8> {
        let mut t = vec![0u8; ENTRIES];
        t[..4].copy_from_slice(b"WDAT");
        t[48..52].copy_from_slice(&period.to_le_bytes());
        t[52..56].copy_from_slice(&max.to_le_bytes());
        t[56..60].copy_from_slice(&min.to_le_bytes());
        t[60] = flags;
        t[64..68].copy_from_slice(&(entries.len() as u32).to_le_bytes());
        for &(action, does, space, access, shift, address, value, mask) in entries {
            t.extend([action, does, 0, 0, space, 0, shift, access]);
            t.extend(address.to_le_bytes());
            t.extend(value.to_le_bytes());
            t.extend(mask.to_le_bytes());
        }
        t
    }

    /// 1 MiB to 2 GiB is the machine's memory.
    fn memory(at: u64, bytes: u64) -> bool {
        at < 0x8000_0000 && at + bytes > 0x10_0000
    }

    fn tco() -> Wdat {
        Wdat::parse(&table(1, 1200, 0x3FF, 2, &TCO), memory).unwrap()
    }

    /// The fourth review: a WDAT the watchdog cannot use still says where
    /// its registers are; only one whose entries cannot be read is bad.
    #[test]
    fn every_memory_register_is_found_even_in_a_table_not_used() {
        let mut entries = TCO.to_vec();
        entries.push((19, 0x55, 0, 0, 0, 0xFED2_0FFC, 0, 0)); // no access size: 8 bytes, two pages
        let off = table(0, 1200, 0x3FF, 2, &entries);
        assert_eq!(Wdat::parse(&off, memory), Err(Bad::Off));
        assert_eq!(Wdat::memory_pages(&off), Ok(vec![0xFED1_F000..0xFED2_0000, 0xFED1_F000..0xFED2_0000, 0xFED2_0000..0xFED2_2000]));
        let missing = table(1, 0, 0, 0, &entries[5..]);
        assert!(Wdat::parse(&missing, memory).is_err());
        assert_eq!(Wdat::memory_pages(&missing).map(|p| p.len()), Ok(3));
        assert_eq!(Wdat::memory_pages(&off[..off.len() - 1]), Err(Bad::Length), "an entry cut short");
        assert_eq!(Wdat::memory_pages(&off[..ENTRIES - 1]), Err(Bad::Length));
    }

    /// With one entry of the TCO's changed.
    fn with(n: usize, change: impl Fn(&mut Entry)) -> Result<Wdat, Bad> {
        let mut entries = TCO;
        change(&mut entries[n]);
        Wdat::parse(&table(1, 1200, 0x3FF, 2, &entries), memory)
    }

    #[derive(Default)]
    struct Fake {
        words: RefCell<BTreeMap<u64, u32>>,
        writes: RefCell<Vec<(u64, u32)>>,
        /// These bits of this register do not change.
        stuck: Option<(u64, u32)>,
    }

    impl Fake {
        fn with(words: &[(u64, u32)]) -> Fake {
            Fake { words: RefCell::new(words.iter().copied().collect()), ..Fake::default() }
        }
        fn at(&self, address: u64) -> u32 {
            self.words.borrow().get(&address).copied().unwrap_or(0)
        }
    }

    impl Registers for Fake {
        fn read(&self, _: usize, r: &Register) -> u32 {
            self.at(r.address)
        }
        fn write(&self, _: usize, r: &Register, value: u32) {
            self.writes.borrow_mut().push((r.address, value));
            let keep = self.stuck.filter(|s| s.0 == r.address).map_or(0, |s| s.1);
            let now = self.at(r.address);
            self.words.borrow_mut().insert(r.address, value & !keep | now & keep);
        }
    }

    #[test]
    fn started_it_counts_and_resets_and_the_other_bits_stay() {
        // Halted, NO_REBOOT set, and other bits beside both.
        let chip = Fake::with(&[(0x668, 0x0801), (0xFED1_F410, 0x61), (0x672, 0xF004)]);
        assert!(tco().start(&chip, 24_000));
        assert_eq!(chip.at(0x672), 0xF014, "20 counts of 1.2 s; the bits above the count kept");
        assert_eq!(chip.at(0x668), 0x0001);
        assert_eq!(chip.at(0xFED1_F410), 0x41);
        // Fed after the count was set, and before it may run.
        let writes = chip.writes.borrow();
        let first = |at| writes.iter().position(|w| w.0 == at).unwrap();
        assert!(first(0x672) < first(0x660) && first(0x660) < first(0x668), "{writes:x?}");
        assert_eq!(writes.last(), Some(&(0x660, 1)), "and fed last");
    }

    #[test]
    fn one_that_does_not_run_or_would_not_reset_is_stopped() {
        for (at, bit) in [(0x668, 0x0800), (0xFED1_F410, 0x20)] {
            let chip = Fake { stuck: Some((at, bit)), ..Fake::with(&[(at, bit)]) };
            assert!(!tco().start(&chip, 24_000));
            assert_eq!(chip.at(0x668) & 0x0800, 0x0800, "halted");
        }
    }

    #[test]
    fn a_table_that_cannot_say_whether_it_runs_is_believed() {
        let entries: Vec<Entry> = TCO.into_iter().filter(|e| !matches!(e.0, GET_RUNNING | GET_REBOOT | SET_REBOOT | GET_STATUS | SET_STATUS)).collect();
        let wdat = Wdat::parse(&table(1, 1000, 100, 1, &entries), memory).unwrap();
        let chip = Fake::with(&[]);
        assert!(wdat.start(&chip, 24_000));
        assert!(!wdat.did_reset(&chip));
    }

    #[test]
    fn fed_held_and_let_go_on() {
        let chip = Fake::with(&[(0x668, 0x10)]);
        let wdat = tco();
        wdat.feed(&chip);
        assert_eq!(*chip.writes.borrow(), [(0x660, 1)], "feeding writes nothing else");
        wdat.stop(&chip);
        assert_eq!(chip.at(0x668), 0x810);
        wdat.go_on(&chip);
        assert_eq!(chip.at(0x668), 0x10);
    }

    #[test]
    fn every_instruction_of_an_action_is_run_in_order() {
        let mut entries = TCO.to_vec();
        entries.insert(0, (RESET, WRITE, 1, 2, 3, 0x664, 1, 1));
        let chip = Fake::with(&[]);
        Wdat::parse(&table(1, 1200, 0x3FF, 2, &entries), memory).unwrap().feed(&chip);
        assert_eq!(*chip.writes.borrow(), [(0x664, 8), (0x660, 1)]);
    }

    #[test]
    fn a_reset_by_it_is_told_once() {
        let chip = Fake::with(&[(0x666, 2)]);
        assert!(tco().did_reset(&chip));
        assert_eq!(*chip.writes.borrow(), [(0x666, 6)], "written back to be forgotten");
        let chip = Fake::with(&[(0x666, 4)]);
        assert!(!tco().did_reset(&chip));
        assert!(chip.writes.borrow().is_empty());
    }

    #[test]
    fn the_time_is_within_what_it_can_count() {
        let lasts = |period, max, min, ms| Wdat::parse(&table(1, period, max, min, &TCO), memory).unwrap().lasts(ms);
        assert_eq!(lasts(1200, 0x3FF, 2, 24_000), 24_000);
        assert_eq!(lasts(1000, 0x3FF, 0, 1), 1000, "never 0 counts");
        assert_eq!(lasts(1000, 0x3FF, 0, 2_400), 3000, "rounded up");
        assert_eq!(lasts(1000, 10, 4, 24_000), 10_000, "as long as it can");
        assert_eq!(lasts(1000, 10, 4, 2_000), 4000, "as short as it can");
        assert_eq!(lasts(1, u32::MAX, 0, u64::MAX), u64::from(u32::MAX));
    }

    #[test]
    fn a_table_cut_short_off_or_without_time_is_refused() {
        let whole = table(1, 1200, 0x3FF, 2, &TCO);
        for length in 0..whole.len() {
            assert_eq!(Wdat::parse(&whole[..length], memory), Err(Bad::Length), "{length} bytes");
        }
        let mut many = whole.clone();
        many[64..68].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(Wdat::parse(&many, memory), Err(Bad::Length));
        assert_eq!(Wdat::parse(&table(0x80, 1200, 0x3FF, 2, &TCO), memory), Err(Bad::Off));
        for (period, max, min) in [(0, 10, 1), (1000, 0, 0), (1000, 10, 11)] {
            assert_eq!(Wdat::parse(&table(1, period, max, min, &TCO), memory), Err(Bad::Times));
        }
    }

    #[test]
    fn what_is_needed_must_be_there() {
        for needed in NEEDED {
            let entries: Vec<Entry> = TCO.into_iter().filter(|e| e.0 != needed).collect();
            assert_eq!(Wdat::parse(&table(1, 1200, 0x3FF, 2, &entries), memory), Err(Bad::Missing(needed)));
        }
    }

    #[test]
    fn an_instruction_that_makes_no_sense_refuses_the_table() {
        assert_eq!(with(0, |e| e.1 = READ), Err(Bad::Instruction(RESET)), "feeding by reading");
        assert_eq!(with(0, |e| e.1 = COUNT), Err(Bad::Instruction(RESET)), "a count where none is given");
        assert_eq!(with(1, |e| e.1 = WRITE), Err(Bad::Instruction(SET_COUNTDOWN)), "a fixed count");
        assert_eq!(with(2, |e| e.1 = WRITE), Err(Bad::Instruction(GET_RUNNING)), "asking by writing");
        assert_eq!(with(3, |e| e.1 = 7), Err(Bad::Instruction(SET_RUNNING)));
        assert_eq!(with(0, |e| e.3 = 4), Err(Bad::Instruction(RESET)), "8 bytes wide");
        assert_eq!(with(0, |e| e.3 = 0), Err(Bad::Instruction(RESET)), "no width at all");
        assert_eq!(with(0, |e| e.7 = 0), Err(Bad::Instruction(RESET)), "no bit of it");
        assert_eq!(with(0, |e| e.4 = 1), Err(Bad::Instruction(RESET)), "bits past the register");
        assert_eq!(with(0, |e| e.4 = 200), Err(Bad::Instruction(RESET)));
    }

    #[test]
    fn only_a_place_a_register_can_be() {
        let place = |change: fn(&mut Entry)| with(6, change);
        assert_eq!(place(|e| e.5 = 0x20_0000), Err(Bad::Place(SET_REBOOT)), "the machine's memory");
        assert_eq!(place(|e| e.5 = 0xFED1_F411), Err(Bad::Place(SET_REBOOT)), "not aligned");
        assert_eq!(place(|e| e.5 = 0), Err(Bad::Place(SET_REBOOT)));
        assert_eq!(place(|e| e.5 = u64::MAX - 3), Err(Bad::Place(SET_REBOOT)), "past the end");
        assert_eq!(place(|e| e.2 = 2), Err(Bad::Place(SET_REBOOT)), "PCI configuration space");
        assert_eq!(with(0, |e| e.5 = 0x1_0000), Err(Bad::Place(RESET)), "no such port");
        assert_eq!(with(0, |e| e.5 = 0x70), Err(Bad::Cmos));
        assert_eq!(with(0, |e| e.5 = 0x76), Err(Bad::Cmos));
    }

    #[test]
    fn the_width_stands_in_for_an_access_size() {
        let mut t = table(1, 1200, 0x3FF, 2, &TCO);
        let first = ENTRIES;
        for (width, bytes) in [(16, 2), (32, 4)] {
            (t[first + 5], t[first + 7]) = (width, 0);
            assert_eq!(Wdat::parse(&t, memory).unwrap().instructions[0].register.bytes, bytes);
        }
    }
}
