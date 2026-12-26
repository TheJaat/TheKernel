//! The time each PCI function spent in each D-state (K247,
//! small-power-1): what `energy` says of the devices' power. A driver
//! changes its device's D-state through abi::device::POWER (K83,
//! devpower-1); the kernel notes each change here, with when, and
//! ENERGY_INFO's devices part says the totals. Only functions whose
//! state was ever changed are kept - at most `abi::energy::DEVICES_MAX`
//! of them: one more is not counted (and counted as not kept), so the
//! table never grows. Host-tested; `devices.rs` keeps the one table.

use abi::energy::{DEVICES_HEADER, DEVICES_MAX, DEVICES_VERSION, DEVICE_WORDS};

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
    /// Functions changed once the table was full: not counted.
    not_kept: usize,
}

impl Times {
    pub const fn new() -> Times {
        Times { functions: [Function { address: 0, state: 0, since: 0, left_d0: 0, ns: [0; 3] }; DEVICES_MAX], count: 0, not_kept: 0 }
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
                self.not_kept = self.not_kept.saturating_add(1);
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

    /// ENERGY_INFO's devices part at `now` ns: DEVICES_HEADER words
    /// (DEVICES_VERSION, the functions kept and not kept together, those
    /// reported), then DEVICE_WORDS a function - its address, its state
    /// now, how many times it left D0, and the microseconds in D1, D2
    /// and D3hot, the current stay's time so far counted.
    pub fn words(&self, now: u64) -> alloc::vec::Vec<u64> {
        let mut words = alloc::vec::Vec::with_capacity(DEVICES_HEADER + DEVICE_WORDS * self.count);
        words.extend([DEVICES_VERSION, (self.count + self.not_kept) as u64, self.count as u64]);
        for f in &self.functions[..self.count] {
            let mut ns = f.ns;
            if f.state > 0 {
                let n = usize::from(f.state) - 1;
                ns[n] = ns[n].saturating_add(now.saturating_sub(f.since));
            }
            words.extend([u64::from(f.address), u64::from(f.state), f.left_d0, ns[0] / 1000, ns[1] / 1000, ns[2] / 1000]);
        }
        words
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
        let w = t.words(11_000_000_000);
        assert_eq!(&w[..3], &[DEVICES_VERSION, 2, 2]);
        // 2.5 s ended + 1 s so far in D3hot; it left D0 twice.
        assert_eq!(&w[3..9], &[0x20, 3, 2, 0, 0, 3_500_000]);
        assert_eq!(&w[9..15], &[0x28, 2, 1, 250_000, 8_750_000, 0]);
        // Read again later: only the current stays grow.
        assert_eq!(t.words(12_000_000_000)[8], 4_500_000);
    }

    #[test]
    fn a_full_table_counts_no_more_and_says_so() {
        let mut t = Times::new();
        for n in 0..DEVICES_MAX as u16 + 2 {
            t.changed(n, 0, 3, 0);
        }
        let w = t.words(1_000);
        assert_eq!(&w[..3], &[DEVICES_VERSION, DEVICES_MAX as u64 + 2, DEVICES_MAX as u64]);
        assert_eq!(w.len(), DEVICES_HEADER + DEVICE_WORDS * DEVICES_MAX);
        // A state past D3 is D3; the time never runs backwards.
        let mut t = Times::new();
        t.changed(1, 0, 7, 50);
        assert_eq!(&t.words(10)[3..9], &[1, 3, 1, 0, 0, 0]);
    }
}
