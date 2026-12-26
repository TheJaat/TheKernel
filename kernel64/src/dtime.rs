//! The time each PCI function spent in each D-state (K247,
//! small-power-1): what `energy` says of the devices' power. A driver
//! changes its device's D-state through abi::device::POWER (K83,
//! devpower-1); the kernel notes each change here, with when, and
//! ENERGY_INFO's devices part says the totals. Only functions whose
//! state was ever changed are kept - at most `abi::energy::DEVICES_MAX`
//! of them: one more is not timed, only its address noted (another
//! `DEVICES_MAX`, then just "more than that"), so the table never grows
//! and a function changed many times is still one function. Host-tested;
//! `devices.rs` keeps the one table.

use abi::energy::{DEVICES_HEADER, DEVICES_MAX, DEVICES_MORE, DEVICES_VERSION, DEVICE_WORDS};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Function {
    /// bus << 8 | device << 3 | function.
    address: u16,
    /// The state now, 0-3, and since when (ns).
    state: u8,
    since: u64,
    /// Times it left D0.
    left_d0: u64,
    /// Nanoseconds in D1, D2, D3hot, stays ended.
    ns: [u64; 3],
}

/// The functions' times.
pub struct Times {
    functions: [Function; DEVICES_MAX],
    count: usize,
    /// Functions changed once the table was full: their addresses, not
    /// timed - each once, however often it changes.
    not_kept: [u16; DEVICES_MAX],
    not_kept_count: usize,
    /// Still more functions than `not_kept` holds.
    more: bool,
}

impl Times {
    pub const fn new() -> Times {
        Times { functions: [Function { address: 0, state: 0, since: 0, left_d0: 0, ns: [0; 3] }; DEVICES_MAX], count: 0, not_kept: [0; DEVICES_MAX], not_kept_count: 0, more: false }
    }

    /// Function `address` went from D-state `from` to `to` (0-3) at
    /// `now` ns. A change to the state it is said to be in already
    /// counts nothing. A state past D3 is taken as D3 (the kernel sets
    /// none: D3cold is the platform's, not a register's).
    pub fn changed(&mut self, address: u16, from: u8, to: u8, now: u64) {
        let (from, to) = (from.min(3), to.min(3));
        let at = match self.functions[..self.count].iter().position(|f| f.address == address) {
            Some(at) => at,
            None if self.count < DEVICES_MAX => {
                self.functions[self.count] = Function { address, state: from, since: now, ..Function::default() };
                self.count += 1;
                self.count - 1
            }
            None => {
                if !self.not_kept[..self.not_kept_count].contains(&address) {
                    if self.not_kept_count < DEVICES_MAX {
                        self.not_kept[self.not_kept_count] = address;
                        self.not_kept_count += 1;
                    } else {
                        self.more = true;
                    }
                }
                return;
            }
        };
        let f = &mut self.functions[at];
        if f.state == to {
            return;
        }
        if f.state > 0 {
            f.ns[usize::from(f.state) - 1] = f.ns[usize::from(f.state) - 1].saturating_add(now.saturating_sub(f.since));
        }
        if f.state == 0 {
            f.left_d0 = f.left_d0.saturating_add(1);
        }
        f.state = to;
        f.since = now;
    }

    /// The most words `words` writes: room to reserve before the lock.
    pub const WORDS_MAX: usize = DEVICES_HEADER + DEVICE_WORDS * DEVICES_MAX;

    /// ENERGY_INFO's devices part at `now` ns, appended to `words`:
    /// DEVICES_HEADER words (DEVICES_VERSION, the distinct functions
    /// changed, kept and not kept together - with DEVICES_MORE set when
    /// there were more than that - those reported), then DEVICE_WORDS a
    /// function - its address, its state now, how many times it left D0,
    /// and the microseconds in D1, D2 and D3hot, the current stay's time
    /// so far counted. Never more than WORDS_MAX words: with that much
    /// room reserved it does not allocate (the kernel calls it holding a
    /// spinlock).
    pub fn words(&self, now: u64, words: &mut alloc::vec::Vec<u64>) {
        let changed = (self.count + self.not_kept_count) as u64 | if self.more { DEVICES_MORE } else { 0 };
        words.extend([DEVICES_VERSION, changed, self.count as u64]);
        for f in &self.functions[..self.count] {
            let mut ns = f.ns;
            if f.state > 0 {
                let n = usize::from(f.state) - 1;
                ns[n] = ns[n].saturating_add(now.saturating_sub(f.since));
            }
            words.extend([u64::from(f.address), u64::from(f.state), f.left_d0, ns[0] / 1000, ns[1] / 1000, ns[2] / 1000]);
        }
    }
}

impl Default for Times {
    fn default() -> Self {
        Times::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(t: &Times, now: u64) -> alloc::vec::Vec<u64> {
        let mut w = alloc::vec::Vec::with_capacity(Times::WORDS_MAX);
        let room = w.capacity();
        t.words(now, &mut w);
        assert!(w.len() <= Times::WORDS_MAX && w.capacity() == room, "words grew past the room reserved");
        w
    }

    #[test]
    fn each_functions_time_in_each_d_state() {
        let mut t = Times::new();
        // 00:04.0 to D3hot at 1 s, back at 3.5 s, to D3hot again at 10 s.
        t.changed(0x20, 0, 3, 1_000_000_000);
        t.changed(0x20, 3, 0, 3_500_000_000);
        t.changed(0x20, 0, 3, 10_000_000_000);
        // 00:05.0 to D1, then straight to D2.
        t.changed(0x28, 0, 1, 2_000_000_000);
        t.changed(0x28, 1, 2, 2_250_000_000);
        // A change to the state it is in: nothing.
        t.changed(0x28, 2, 2, 2_500_000_000);
        let w = words(&t, 11_000_000_000);
        assert_eq!(&w[..3], &[DEVICES_VERSION, 2, 2]);
        // 2.5 s ended + 1 s so far in D3hot; it left D0 twice.
        assert_eq!(&w[3..9], &[0x20, 3, 2, 0, 0, 3_500_000]);
        assert_eq!(&w[9..15], &[0x28, 2, 1, 250_000, 8_750_000, 0]);
        // Read again later: only the current stays grow.
        assert_eq!(words(&t, 12_000_000_000)[8], 4_500_000);
    }

    #[test]
    fn a_full_table_counts_no_more_and_says_so() {
        let mut t = Times::new();
        for n in 0..DEVICES_MAX as u16 + 2 {
            t.changed(n, 0, 3, 0);
        }
        let w = words(&t, 1_000);
        assert_eq!(&w[..3], &[DEVICES_VERSION, DEVICES_MAX as u64 + 2, DEVICES_MAX as u64]);
        assert_eq!(w.len(), DEVICES_HEADER + DEVICE_WORDS * DEVICES_MAX);
        // A state past D3 is D3; the time never runs backwards.
        let mut t = Times::new();
        t.changed(1, 0, 7, 50);
        assert_eq!(&words(&t, 10)[3..9], &[1, 3, 1, 0, 0, 0]);
    }

    #[test]
    fn a_function_not_kept_is_one_function_however_often_it_changes() {
        let mut t = Times::new();
        for n in 0..DEVICES_MAX as u16 {
            t.changed(n, 0, 3, 0);
        }
        // A 33rd function cycling 50 times, and a 34th once.
        for k in 0..50 {
            t.changed(0x100, (k % 2) * 3, 3 - (k % 2) * 3, u64::from(k));
        }
        t.changed(0x101, 0, 3, 60);
        t.changed(0x100, 0, 3, 70);
        assert_eq!(&words(&t, 100)[..3], &[DEVICES_VERSION, DEVICES_MAX as u64 + 2, DEVICES_MAX as u64]);
        // Past the second table: "more than that", still not counted twice.
        for n in 0..DEVICES_MAX as u16 - 2 {
            t.changed(0x200 + n, 0, 3, 80);
        }
        assert_eq!(words(&t, 100)[1], 2 * DEVICES_MAX as u64, "the table of the not kept just full");
        t.changed(0x300, 0, 3, 90);
        t.changed(0x300, 3, 0, 91);
        t.changed(0x100, 3, 0, 92);
        assert_eq!(words(&t, 100)[1], 2 * DEVICES_MAX as u64 | DEVICES_MORE);
    }
}
