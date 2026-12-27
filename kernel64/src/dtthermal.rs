//! The device tree's thermal zones (K243 on ARM, m7-power-1): what a
//! board's tree says of its temperatures - the devicetree binding
//! `thermal-zones` (Linux's Documentation/devicetree/bindings/thermal/
//! thermal-zones.yaml). Each child of `/thermal-zones` is a zone:
//!
//! - `thermal-sensors`: the sensor's phandle and its specifier (which
//!   of its channels) - a SoC's sensor device (Broadcom's AVS monitor
//!   on a Raspberry Pi 4, Qualcomm's TSENS, Rockchip's TSADC) or an
//!   SCMI sensor; each needs a driver of its own;
//! - `polling-delay`, `polling-delay-passive`: how often to read it, in
//!   milliseconds, while not cooling and while cooling passively;
//! - `trips`: its trip points, each a `temperature` (millidegrees, a
//!   signed cell), a `hysteresis` and a `type` - active (a fan),
//!   passive (slow the CPU), hot, critical (switch off);
//! - `cooling-maps`: which cooling device (a fan, a CPU) acts at which
//!   trip.
//!
//! The kernel reads them at boot and says them. A zone whose sensor is
//! an SCMI sensor (k243-sensors-1: `thermal-sensors` naming the SCMI
//! node's `protocol@15`, the specifier its sensor id) is read through
//! SCMI (kernel64::scmi), once a second, into THERMAL_INFO as x86's
//! sensors are; the zone's lowest hot or critical trip is the limit
//! warned near (`limit_millicelsius`). A SoC's own sensor (TSENS, TSADC,
//! Broadcom's) still needs a driver of its own, and power acting on the
//! trips (as it does on ACPI's zones) is a step to come. QEMU's `virt`
//! has no zone at all. A zone
//! that cannot be read whole is said with what is missing, never
//! guessed. Host-tested; nothing here touches a machine.

use crate::devicetree::{Node, Tree};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// The most zones and trips kept: a tree with more is broken.
pub const ZONES_MAX: usize = 32;
pub const TRIPS_MAX: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Active,
    Passive,
    Hot,
    Critical,
}

impl Kind {
    fn parse(text: &str) -> Option<Kind> {
        match text {
            "active" => Some(Kind::Active),
            "passive" => Some(Kind::Passive),
            "hot" => Some(Kind::Hot),
            "critical" => Some(Kind::Critical),
            _ => None,
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            Kind::Active => "active",
            Kind::Passive => "passive",
            Kind::Hot => "hot",
            Kind::Critical => "critical",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trip {
    pub name: String,
    pub phandle: Option<u32>,
    /// Millidegrees Celsius (a signed cell).
    pub millicelsius: i32,
    pub hysteresis: u32,
    pub kind: Kind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Zone {
    pub name: String,
    /// The sensor's node name and its first `compatible`, and the
    /// specifier's first cell (its channel), where given.
    pub sensor: Option<(String, Option<String>, Option<u32>)>,
    /// The sensor's phandle (k243-sensors-1): an SCMI sensor protocol
    /// node's is how the kernel knows the zone is read through SCMI.
    pub sensor_phandle: Option<u32>,
    pub polling_ms: Option<u32>,
    pub passive_ms: Option<u32>,
    pub trips: Vec<Trip>,
    /// Each map: the trip's name, and its cooling devices' names.
    pub maps: Vec<(String, Vec<String>)>,
    /// What could not be read, said.
    pub odd: Vec<String>,
}

/// A temperature in millidegrees, said in degrees with one decimal.
pub fn degrees(millicelsius: i32) -> String {
    let tenths = millicelsius.div_euclid(100);
    format!("{}{}.{}", if tenths < 0 { "-" } else { "" }, tenths.unsigned_abs() / 10, tenths.unsigned_abs() % 10)
}

fn name_of(node: &Node) -> String {
    String::from(node.name)
}

/// Every zone under `/thermal-zones`, in the tree's order; disabled
/// zones (`status` not okay) left out.
pub fn zones(tree: &Tree) -> Vec<Zone> {
    let Some(parent) = tree.find("/thermal-zones") else { return Vec::new() };
    parent.children().filter(|z| z.enabled()).take(ZONES_MAX).map(|z| zone(tree, &z)).collect()
}

fn zone(tree: &Tree, node: &Node) -> Zone {
    let mut odd = Vec::new();
    let sensor = {
        let cells: Vec<u32> = node.numbers("thermal-sensors").collect();
        match cells.first() {
            None => {
                odd.push(String::from("no thermal-sensors"));
                None
            }
            Some(&phandle) => match tree.by_phandle(phandle) {
                Some(s) => Some((name_of(&s), s.text("compatible").map(String::from), cells.get(1).copied())),
                None => {
                    odd.push(format!("its sensor (phandle {phandle:#x}) is not in the tree"));
                    None
                }
            },
        }
    };
    let mut trips = Vec::new();
    if let Some(list) = node.children().find(|c| c.base_name() == "trips") {
        for t in list.children().take(TRIPS_MAX) {
            let temperature = t.number("temperature");
            let kind = t.text("type").and_then(Kind::parse);
            match (temperature, kind) {
                (Some(milli), Some(kind)) => trips.push(Trip {
                    name: name_of(&t),
                    phandle: t.number("phandle"),
                    millicelsius: milli as i32,
                    hysteresis: t.number("hysteresis").unwrap_or(0),
                    kind,
                }),
                (None, _) => odd.push(format!("trip {} has no temperature", t.base_name())),
                (_, None) => odd.push(format!("trip {} has no type it knows ({})", t.base_name(), t.text("type").unwrap_or("none"))),
            }
        }
    } else {
        odd.push(String::from("no trips"));
    }
    let mut maps = Vec::new();
    if let Some(list) = node.children().find(|c| c.base_name() == "cooling-maps") {
        for m in list.children() {
            let trip = match m.number("trip") {
                Some(phandle) => match trips.iter().find(|t| t.phandle == Some(phandle)) {
                    Some(t) => t.name.clone(),
                    None => {
                        odd.push(format!("map {}'s trip is not one of the zone's", m.base_name()));
                        continue;
                    }
                },
                None => {
                    odd.push(format!("map {} has no trip", m.base_name()));
                    continue;
                }
            };
            // cooling-device: each a phandle, then that device's
            // #cooling-cells (2 where it does not say: min and max).
            let cells: Vec<u32> = m.numbers("cooling-device").collect();
            let mut devices = Vec::new();
            let mut at = 0;
            while at < cells.len() {
                let Some(device) = tree.by_phandle(cells[at]) else {
                    odd.push(format!("map {}'s cooling device (phandle {:#x}) is not in the tree", m.base_name(), cells[at]));
                    break;
                };
                devices.push(name_of(&device));
                at += 1 + device.number("#cooling-cells").unwrap_or(2) as usize;
            }
            if !devices.is_empty() {
                maps.push((trip, devices));
            }
        }
    }
    let sensor_phandle = sensor.as_ref().and_then(|_| node.numbers("thermal-sensors").next());
    Zone { name: name_of(node), sensor, sensor_phandle, polling_ms: node.number("polling-delay"), passive_ms: node.number("polling-delay-passive"), trips, maps, odd }
}

impl Zone {
    /// The temperature to warn near (k243-sensors-1): the lowest of its
    /// hot and critical trips, in millidegrees - None if it has neither.
    pub fn limit_millicelsius(&self) -> Option<i32> {
        self.trips.iter().filter(|t| matches!(t.kind, Kind::Hot | Kind::Critical)).map(|t| t.millicelsius).min()
    }

    /// The zone said on one line: "cpu-thermal: sensor thermal@7d5d2200
    /// (brcm,bcm2711-thermal), read every 1000 ms (250 ms cooling);
    /// trips 80.0 °C passive, 90.0 °C critical; cpu-alert cools with
    /// cpu@0 cpu@1".
    pub fn describe(&self) -> String {
        let mut out = format!("{}: ", self.name);
        match &self.sensor {
            Some((node, Some(compatible), channel)) => {
                out.push_str(&format!("sensor {node} ({compatible}{})", channel.map(|c| format!(", channel {c}")).unwrap_or_default()))
            }
            Some((node, None, _)) => out.push_str(&format!("sensor {node}")),
            None => out.push_str("no sensor"),
        }
        match (self.polling_ms, self.passive_ms) {
            (Some(0), _) => out.push_str(", not polled (interrupts)"),
            (Some(p), Some(q)) if q != p => out.push_str(&format!(", read every {p} ms ({q} ms cooling)")),
            (Some(p), _) => out.push_str(&format!(", read every {p} ms")),
            (None, _) => {}
        }
        if !self.trips.is_empty() {
            let trips: Vec<String> = self.trips.iter().map(|t| format!("{} °C {}", degrees(t.millicelsius), t.kind.word())).collect();
            out.push_str(&format!("; trips {}", trips.join(", ")));
        }
        for (trip, devices) in &self.maps {
            out.push_str(&format!("; {trip} cools with {}", devices.join(" ")));
        }
        if !self.odd.is_empty() {
            out.push_str(&format!(" ({})", self.odd.join("; ")));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devicetree::tests::Builder;
    use alloc::vec;

    fn cells(b: Builder, name: &str, cells: &[u32]) -> Builder {
        let value: Vec<u8> = cells.iter().flat_map(|c| c.to_be_bytes()).collect();
        b.bytes(name, &value)
    }

    fn text(b: Builder, name: &str, value: &str) -> Builder {
        let mut bytes = value.as_bytes().to_vec();
        bytes.push(0);
        b.bytes(name, &bytes)
    }

    fn trip(b: Builder, name: &str, phandle: u32, milli: i32, kind: &str) -> Builder {
        let b = cells(b.begin(name), "temperature", &[milli as u32]);
        let b = cells(b, "hysteresis", &[2000]);
        let b = cells(b, "phandle", &[phandle]);
        text(b, "type", kind).end()
    }

    /// A Raspberry Pi 4's zone, as its tree has it, and a second zone
    /// that is broken in every way the reader says.
    fn board() -> Vec<u8> {
        let b = Builder::new().begin("");
        let b = cells(text(b.begin("thermal@7d5d2200"), "compatible", "brcm,bcm2711-thermal"), "phandle", &[0x10]).end();
        let b = cells(cells(b.begin("cpu@0"), "phandle", &[0x20]), "#cooling-cells", &[2]).end();
        let b = cells(b.begin("cpu@1"), "phandle", &[0x21]).end();
        let b = cells(cells(b.begin("fan"), "phandle", &[0x30]), "#cooling-cells", &[0]).end();
        let b = b.begin("thermal-zones");
        let b = cells(cells(cells(b.begin("cpu-thermal"), "polling-delay", &[1000]), "polling-delay-passive", &[250]), "thermal-sensors", &[0x10, 0]);
        let b = b.begin("trips");
        let b = trip(b, "cpu-alert", 0x40, 80_000, "passive");
        let b = trip(b, "cpu-crit", 0x41, 90_000, "critical");
        let b = b.end();
        let b = b.begin("cooling-maps");
        let b = cells(cells(b.begin("map0"), "trip", &[0x40]), "cooling-device", &[0x20, 0xFFFF_FFFF, 0xFFFF_FFFF, 0x21, 0xFFFF_FFFF, 0xFFFF_FFFF]).end();
        let b = cells(cells(b.begin("map1"), "trip", &[0x41]), "cooling-device", &[0x30]).end();
        let b = b.end().end();
        // Broken: no sensor in the tree, a trip without a temperature,
        // one of an unknown type, a cold one, and maps that point at
        // nothing.
        let b = cells(cells(b.begin("broken"), "polling-delay", &[0]), "thermal-sensors", &[0x99]);
        let b = b.begin("trips");
        let b = text(b.begin("no-temperature"), "type", "passive").end();
        let b = cells(text(b.begin("odd-type"), "type", "lukewarm"), "temperature", &[50_000]).end();
        let b = trip(b, "frost", 0x50, -5_500, "hot");
        let b = b.end();
        let b = b.begin("cooling-maps");
        let b = cells(b.begin("lost"), "trip", &[0x77]).end();
        let b = b.begin("none").end();
        let b = cells(cells(b.begin("gone"), "trip", &[0x50]), "cooling-device", &[0x88, 0, 0]).end();
        let b = b.end().end();
        let b = text(b.begin("off"), "status", "disabled").end();
        b.end().end().blob()
    }

    #[test]
    fn a_boards_zones_are_read_and_said() {
        let blob = board();
        let tree = Tree::new(&blob).unwrap();
        let zones = zones(&tree);
        assert_eq!(zones.len(), 2, "the disabled zone left out");
        let z = &zones[0];
        assert_eq!(z.sensor, Some((String::from("thermal@7d5d2200"), Some(String::from("brcm,bcm2711-thermal")), Some(0))));
        assert_eq!((z.polling_ms, z.passive_ms), (Some(1000), Some(250)));
        assert_eq!(z.trips[1], Trip { name: "cpu-crit".into(), phandle: Some(0x41), millicelsius: 90_000, hysteresis: 2000, kind: Kind::Critical });
        assert_eq!(z.maps, vec![("cpu-alert".into(), vec![String::from("cpu@0"), "cpu@1".into()]), ("cpu-crit".into(), vec![String::from("fan")])]);
        assert!(z.odd.is_empty(), "{:?}", z.odd);
        assert_eq!(z.sensor_phandle, Some(0x10));
        assert_eq!(z.limit_millicelsius(), Some(90_000), "critical; the passive trip is no limit");
        assert_eq!(
            z.describe(),
            "cpu-thermal: sensor thermal@7d5d2200 (brcm,bcm2711-thermal, channel 0), read every 1000 ms (250 ms cooling); trips 80.0 °C passive, 90.0 °C critical; cpu-alert cools with cpu@0 cpu@1; cpu-crit cools with fan"
        );
        let broken = &zones[1];
        assert_eq!(broken.sensor_phandle, None, "a sensor not in the tree is none");
        assert_eq!(broken.limit_millicelsius(), Some(-5_500), "the hot trip");
        assert_eq!(
            broken.describe(),
            "broken: no sensor, not polled (interrupts); trips -5.5 °C hot (its sensor (phandle 0x99) is not in the tree; trip no-temperature has no temperature; trip odd-type has no type it knows (lukewarm); map lost's trip is not one of the zone's; map none has no trip; map gone's cooling device (phandle 0x88) is not in the tree)"
        );
    }

    #[test]
    fn no_zones_and_degrees() {
        let blob = Builder::new().begin("").end().blob();
        assert!(zones(&Tree::new(&blob).unwrap()).is_empty());
        assert_eq!(degrees(85_000), "85.0");
        assert_eq!(degrees(85_050), "85.0");
        assert_eq!(degrees(-5_500), "-5.5");
        assert_eq!(degrees(-50), "-0.1");
        assert_eq!(degrees(i32::MIN), "-2147483.7");
    }
}
