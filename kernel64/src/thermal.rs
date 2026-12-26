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
//! northbridge's register or the SMN registers, by PCI: m7-power-1's
//! part below); QEMU's CPUs, and KVM's, have no sensor at all: there
//! the readings are absent, and said to be.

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

// ---- AMD's sensors (m7-power-1, K243) ---------------------------------
//
// AMD's CPUs keep the package's control temperature, Tctl, in the
// northbridge's "reported temperature control" register (PCI 00:18.3,
// offset 0xA4) up to family 16h, and from family 17h (Zen) behind the
// System Management Network: SMN address 0x59800 (THM_TCON_CUR_TMP),
// reached through the root complex's index/data pair at PCI 00:00.0
// offsets 0x60/0x64 - as Linux's k10temp does. Both give the
// temperature in bits 31:21, in eighths of a degree; on Zen bit 19
// (CUR_TEMP_RANGE_SEL), or bits 17:16 both set (TJ_SEL), say the range
// is -49..206 °C, so 49 is taken off. Tctl is not the die's temperature
// on some early Zen parts: AMD adds an offset (20 or 27 °C) to drive
// the fans harder, which `tctl_offset` takes off by the brand string,
// as Linux's table does.

/// PCI 00:18.3's reported temperature control register (to family 16h).
pub const AMD_NB_REPORTED_TEMP: u8 = 0xA4;
/// The root complex's SMN index and data registers (PCI 00:00.0).
pub const AMD_SMN_INDEX: u8 = 0x60;
pub const AMD_SMN_DATA: u8 = 0x64;
/// THM_TCON_CUR_TMP's SMN address (family 17h on).
pub const AMD_SMN_CUR_TMP: u32 = 0x0005_9800;
/// Family 15h models 60h-7Fh: the reported temperature behind SMN.
pub const AMD_SMN_F15_M60_TEMP: u32 = 0xD820_0CA4;
/// AMD's PCI vendor: the bridge the registers are read through must be
/// AMD's, or the writes would land in another chipset's registers (on
/// Intel's q35, 0x60 is PCIEXBAR).
pub const AMD_VENDOR: u16 = 0x1022;

/// Where an AMD CPU's temperature is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AmdSensor {
    /// PCI 00:18.3, 0xA4.
    Northbridge,
    /// Behind SMN at this address; `range` - the -49 °C range bits are
    /// meaningful (Zen, and family 15h models 60h-7Fh).
    Smn { address: u32, range: bool },
}

/// CPUID leaf 1's EAX: (family, model), the extended fields counted as
/// AMD counts them (the extended family only where the base is 0xF).
pub fn family_model(leaf1_eax: u32) -> (u32, u32) {
    let base = (leaf1_eax >> 8) & 0xF;
    let family = if base == 0xF { base + ((leaf1_eax >> 20) & 0xFF) } else { base };
    let model = ((leaf1_eax >> 4) & 0xF) | if base == 0xF { (leaf1_eax >> 12) & 0xF0 } else { 0 };
    (family, model)
}

/// The sensor of AMD family `family`, model `model`, as k10temp
/// supports them: 10h, 11h, 12h, 14h, 15h, 16h by the northbridge
/// (15h models 60h-7Fh behind SMN), 17h, 18h (Hygon's Dhyana), 19h,
/// 1Ah by SMN. None before 10h (K8's sensor is another register, and
/// errata-ridden) or a family not known yet.
pub fn amd_sensor(family: u32, model: u32) -> Option<AmdSensor> {
    match family {
        0x15 if (0x60..=0x7F).contains(&model) => Some(AmdSensor::Smn { address: AMD_SMN_F15_M60_TEMP, range: true }),
        0x10 | 0x11 | 0x12 | 0x14 | 0x15 | 0x16 => Some(AmdSensor::Northbridge),
        0x17 | 0x18 | 0x19 | 0x1A => Some(AmdSensor::Smn { address: AMD_SMN_CUR_TMP, range: true }),
        _ => None,
    }
}

/// Tctl from the register's value, in eighths of a degree Celsius
/// (signed: the -49 °C range reaches below 0).
pub fn amd_tctl_eighths(value: u32, range: bool) -> i32 {
    let eighths = (value >> 21) as i32;
    let low_range = range && (value & (1 << 19) != 0 || (value >> 16) & 3 == 3);
    if low_range {
        eighths - 49 * 8
    } else {
        eighths
    }
}

/// The offset AMD adds to Tctl on some early Zen parts (°C), by the
/// brand string's start - Linux's k10temp table. 0 for every other.
pub fn tctl_offset(family: u32, brand: &str) -> u8 {
    const TABLE: [(&str, u8); 6] = [
        ("AMD Ryzen 5 1600X", 20),
        ("AMD Ryzen 7 1700X", 20),
        ("AMD Ryzen 7 1800X", 20),
        ("AMD Ryzen 7 2700X", 10),
        ("AMD Ryzen Threadripper 19", 27),
        ("AMD Ryzen Threadripper 29", 27),
    ];
    if family != 0x17 {
        return 0;
    }
    let brand = brand.trim_start();
    TABLE.iter().find(|(start, _)| brand.starts_with(start)).map_or(0, |&(_, offset)| offset)
}

/// The die's temperature in whole degrees from an AMD register's value:
/// Tctl less the brand's offset, rounded down, never under 0 (the
/// readings are unsigned bytes; 0 is "none yet").
pub fn amd_celsius(value: u32, range: bool, offset: u8) -> u8 {
    let eighths = amd_tctl_eighths(value, range) - i32::from(offset) * 8;
    (eighths.div_euclid(8)).clamp(0, 255) as u8
}

/// The limit warned under on AMD (there is no TjMax register): 95 °C,
/// Zen's Tctl maximum; 70 °C up to family 16h (k10temp's temp1_max).
pub fn amd_limit(family: u32) -> u8 {
    if family >= 0x17 {
        95
    } else {
        70
    }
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

    /// m7-power-1 (K243): AMD's families, registers and offsets, with
    /// values worked by hand (k10temp's arithmetic).
    #[test]
    fn amd_sensors_by_family_and_their_readings() {
        // Zen 2 (family 17h model 71h: 0x00870F10), Zen 3 (19h model 21h:
        // 0x00A20F10), Phenom (10h model 4: 0x00100F42), Bulldozer's
        // Carrizo (15h model 60h: 0x00660F01), a K8 (0x00020FB1).
        assert_eq!(family_model(0x0087_0F10), (0x17, 0x71));
        assert_eq!(family_model(0x00A2_0F10), (0x19, 0x21));
        assert_eq!(family_model(0x0010_0F42), (0x10, 0x04));
        assert_eq!(family_model(0x0066_0F01), (0x15, 0x60));
        assert_eq!(family_model(0x0002_0FB1), (0xF, 0x2B));
        // Intel's family 6 counts its extended model; AMD's base 6 not.
        assert_eq!(family_model(0x0000_06A1), (6, 0xA));
        assert_eq!(amd_sensor(0x17, 0x71), Some(AmdSensor::Smn { address: AMD_SMN_CUR_TMP, range: true }));
        assert_eq!(amd_sensor(0x1A, 0), Some(AmdSensor::Smn { address: AMD_SMN_CUR_TMP, range: true }));
        assert_eq!(amd_sensor(0x10, 4), Some(AmdSensor::Northbridge));
        assert_eq!(amd_sensor(0x15, 0x30), Some(AmdSensor::Northbridge));
        assert_eq!(amd_sensor(0x15, 0x60), Some(AmdSensor::Smn { address: AMD_SMN_F15_M60_TEMP, range: true }));
        assert_eq!(amd_sensor(0x15, 0x7F), Some(AmdSensor::Smn { address: AMD_SMN_F15_M60_TEMP, range: true }), "the range's last model");
        assert_eq!(amd_sensor(0x15, 0x80), Some(AmdSensor::Northbridge));
        assert_eq!(amd_sensor(0xF, 0x2B), None, "K8: not read");
        assert_eq!(amd_sensor(0x13, 0), None);
        assert_eq!(amd_sensor(0x1B, 0), None, "a family not known yet");
        // 50.0 °C is 400 eighths: bits 31:21.
        let at = |eighths: u32| eighths << 21;
        assert_eq!(amd_tctl_eighths(at(400), true), 400);
        assert_eq!(amd_celsius(at(400), true, 0), 50);
        // Range select (bit 19): 49 off - 400 eighths is 1 °C.
        assert_eq!(amd_tctl_eighths(at(400) | 1 << 19, true), 8);
        assert_eq!(amd_celsius(at(400) | 1 << 19, true, 0), 1);
        // TJ_SEL both set: the same; one of them alone: not.
        assert_eq!(amd_tctl_eighths(at(400) | 3 << 16, true), 8);
        assert_eq!(amd_tctl_eighths(at(400) | 1 << 16, true), 400);
        // Not meaningful on the northbridge's register: kept.
        assert_eq!(amd_tctl_eighths(at(400) | 1 << 19, false), 400);
        // Below 0 in the low range: 0, never a wrapped 255.
        assert_eq!(amd_tctl_eighths(at(8) | 1 << 19, true), -384);
        assert_eq!(amd_celsius(at(8) | 1 << 19, true, 0), 0);
        // 2047 eighths (255.875) is the most: 255.
        assert_eq!(amd_celsius(0xFFE0_0000, false, 0), 255);
        // Eighths rounded down: 50.875 is 50.
        assert_eq!(amd_celsius(at(407), true, 0), 50);
        // A 1800X's Tctl of 70 is a die at 50.
        assert_eq!(tctl_offset(0x17, "AMD Ryzen 7 1800X Eight-Core Processor"), 20);
        assert_eq!(amd_celsius(at(560), true, 20), 50);
        assert_eq!(tctl_offset(0x17, "  AMD Ryzen Threadripper 1950X 16-Core Processor"), 27);
        assert_eq!(tctl_offset(0x17, "AMD Ryzen 7 3700X 8-Core Processor"), 0);
        assert_eq!(tctl_offset(0x19, "AMD Ryzen 7 1800X"), 0, "only family 17h's");
        assert_eq!((amd_limit(0x19), amd_limit(0x17), amd_limit(0x10)), (95, 95, 70));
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
