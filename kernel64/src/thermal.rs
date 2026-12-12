//! The CPU's temperature (K243): what x86's digital thermal sensors
//! say, decoded, and when that is worth a warning.
//!
//! An Intel CPU with a digital thermal sensor (CPUID leaf 6, EAX bit 0)
//! keeps each core's temperature in IA32_THERM_STATUS (MSR 0x19C), and
//! with package thermal management (bit 6) the whole package's in
//! IA32_PACKAGE_THERM_STATUS (0x1B1) - not in degrees, but as how far
//! below TjMax it is: the temperature at which the CPU starts slowing
//! itself (PROCHOT). TjMax is in MSR_TEMPERATURE_TARGET (0x1A2, bits
//! 23:16) on every Intel CPU since Nehalem; where it cannot be read,
//! 100 °C, the commonest value.
//!
//! The kernel's side - reading the MSRs, on each CPU, once a second -
//! is `thermals` in the kernel; this part has no machine in it, and is
//! tested on the host. AMD's CPUs keep their temperature elsewhere (the
//! SMN registers, by PCI); QEMU's CPUs, and KVM's, have no sensor at
//! all: there the readings are absent, and said to be.

/// MSR numbers.
pub const IA32_THERM_STATUS: u32 = 0x19c;
pub const IA32_PACKAGE_THERM_STATUS: u32 = 0x1b1;
pub const MSR_TEMPERATURE_TARGET: u32 = 0x1a2;

/// TjMax where MSR_TEMPERATURE_TARGET cannot be read.
pub const TJ_MAX_DEFAULT: u8 = 100;

/// A warning this far below TjMax: the CPU is about to slow itself.
pub const WARN_BELOW: u8 = 10;
/// The warning is said again only after the temperature has gone this
/// far below where it was said: a CPU at the edge must not fill the log.
pub const HYSTERESIS: u8 = 5;

/// Leaf 6's EAX: (a digital thermal sensor per core, one per package).
pub fn sensors(leaf6_eax: u32) -> (bool, bool) {
    (leaf6_eax & 1 != 0, leaf6_eax & (1 << 6) != 0)
}

/// TjMax from MSR_TEMPERATURE_TARGET's value: bits 23:16, if it is a
/// temperature a CPU could have (an emulator's 0 is not).
pub fn tj_max(target: u64) -> u8 {
    match ((target >> 16) & 0xff) as u8 {
        t @ 50..=150 => t,
        _ => TJ_MAX_DEFAULT,
    }
}

/// One status MSR (core or package) read.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Reading {
    /// Degrees Celsius.
    pub celsius: u8,
    /// The CPU says it is at its critical temperature (bit 4): it is
    /// about to switch itself off (THERMTRIP) whatever software does.
    pub critical: bool,
    /// The CPU is slowing itself now (bit 0, thermal status).
    pub throttling: bool,
}

/// A status MSR's value as a temperature: None if its reading is not
/// valid (bit 31).
pub fn reading(status: u64, tj_max: u8) -> Option<Reading> {
    if status & (1 << 31) == 0 {
        return None;
    }
    let below = ((status >> 16) & 0x7f) as u8;
    Some(Reading { celsius: tj_max.saturating_sub(below), critical: status & (1 << 4) != 0, throttling: status & 1 != 0 })
}

/// What a reading calls for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Said {
    Nothing,
    /// Within WARN_BELOW of TjMax: said once, until it cools.
    Hot,
    /// The CPU says critical: said once, until it is not.
    Critical,
    /// Cooled from a warning.
    Cooled,
}

/// The warnings of one sensor, kept from reading to reading.
#[derive(Clone, Copy, Default, Debug)]
pub struct Watch {
    hot: bool,
    critical: bool,
}

impl Watch {
    pub const fn new() -> Watch {
        Watch { hot: false, critical: false }
    }

    pub fn see(&mut self, r: Reading, tj_max: u8) -> Said {
        let warn_at = tj_max.saturating_sub(WARN_BELOW);
        if r.critical && !self.critical {
            self.critical = true;
            self.hot = true;
            return Said::Critical;
        }
        if !r.critical {
            self.critical = false;
        }
        if !self.hot && r.celsius >= warn_at {
            self.hot = true;
            return Said::Hot;
        }
        if self.hot && !self.critical && r.celsius < warn_at.saturating_sub(HYSTERESIS) {
            self.hot = false;
            return Said::Cooled;
        }
        Said::Nothing
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A status value: valid, `below` degrees under TjMax, and its bits.
    fn status(below: u64, critical: bool, throttling: bool) -> u64 {
        (1 << 31) | (below << 16) | (u64::from(critical) << 4) | u64::from(throttling)
    }

    #[test]
    fn leaf_6_says_which_sensors_there_are() {
        assert_eq!(sensors(0), (false, false), "QEMU's, KVM's: none");
        assert_eq!(sensors(4), (false, false), "ARAT alone (KVM gives it) is not a sensor");
        assert_eq!(sensors(0x77), (true, true));
        assert_eq!(sensors(1), (true, false));
    }

    #[test]
    fn tj_max_is_bits_23_to_16_or_100() {
        assert_eq!(tj_max(0x0064_0000), 100);
        assert_eq!(tj_max(0x0f5a_0000), 90, "other fields round it ignored");
        assert_eq!(tj_max(0), TJ_MAX_DEFAULT);
        assert_eq!(tj_max(0x00ff_0000), TJ_MAX_DEFAULT, "255 °C is not a TjMax");
    }

    #[test]
    fn a_reading_is_tj_max_less_its_readout() {
        assert_eq!(reading(status(45, false, false), 100), Some(Reading { celsius: 55, critical: false, throttling: false }));
        assert_eq!(reading(status(0, true, true), 95), Some(Reading { celsius: 95, critical: true, throttling: true }));
        assert_eq!(reading(45 << 16, 100), None, "not valid: bit 31 clear");
        assert_eq!(reading(status(127, false, false), 100).map(|r| r.celsius), Some(0), "never below 0");
    }

    #[test]
    fn hot_is_said_once_until_it_cools_well_below() {
        let mut w = Watch::new();
        let at = |c: u8| Reading { celsius: c, critical: false, throttling: false };
        assert_eq!(w.see(at(60), 100), Said::Nothing);
        assert_eq!(w.see(at(90), 100), Said::Hot);
        assert_eq!(w.see(at(92), 100), Said::Nothing);
        assert_eq!(w.see(at(88), 100), Said::Nothing, "just under: no flapping");
        assert_eq!(w.see(at(90), 100), Said::Nothing);
        assert_eq!(w.see(at(84), 100), Said::Cooled);
        assert_eq!(w.see(at(90), 100), Said::Hot, "hot again");
    }

    #[test]
    fn critical_is_said_once_while_it_lasts() {
        let mut w = Watch::new();
        let crit = Reading { celsius: 100, critical: true, throttling: true };
        assert_eq!(w.see(crit, 100), Said::Critical);
        assert_eq!(w.see(crit, 100), Said::Nothing);
        let hot = Reading { celsius: 96, critical: false, throttling: true };
        assert_eq!(w.see(hot, 100), Said::Nothing, "still hot: the warning stands");
        assert_eq!(w.see(crit, 100), Said::Critical, "critical again");
        assert_eq!(w.see(Reading { celsius: 50, critical: false, throttling: false }, 100), Said::Cooled);
    }
}
