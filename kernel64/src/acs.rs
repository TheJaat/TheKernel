//! Isolation behind bridges (ddk-2): PCI Express's Access Control
//! Services, and whether a function is alone in its IOMMU group.
//!
//! An IOMMU sees a device's DMA only when it reaches the root complex.
//! Below a switch, or between the functions of one device, a write aimed
//! at a neighbour's registers can be routed peer to peer and never reach
//! the unit. ACS, set on each downstream-facing port (a root port, a
//! switch's downstream port), sends such requests up instead (P2P Request
//! and Completion Redirect, Upstream Forwarding) and checks that a
//! request's requester ID belongs below the port (Source Validation). A
//! bridge to conventional PCI is worse: its devices' requests carry its
//! own ID, so the unit cannot tell them apart at all.
//!
//! The rules are Linux's (`pci_device_group`, `pci_acs_path_enabled`,
//! `pci_std_enable_acs`, REQ_ACS_FLAGS), stricter where Linux is lenient:
//! a bit missing from a capability register is not taken as hardwired
//! on. The design, with its adversarial round: docs/design/ddk.md,
//! "Isolation behind bridges (ddk-2)". Host-tested here, on synthetic
//! topologies; device.rs's CONFINED asks `alone`, devices.rs sets ACS
//! on at enumeration (`enable`).
//!
//! ACS is an extended capability (at 0x100 and up): `Extended` reaches
//! it, through the ECAM (arch::x86_64::pci maps it from ACPI's MCFG).

use alloc::vec::Vec;

use crate::pci::{self, Address, ConfigSpace};

/// Configuration space with its extended part (0x100-0xFFF), which the
/// PC's configuration ports do not reach.
pub trait Extended: ConfigSpace {
    /// The aligned 32-bit register at `offset` (0x100-0xFFC), or None if
    /// the kernel cannot reach this function's extended space.
    fn read_extended(&mut self, address: Address, offset: u16) -> Option<u32>;
    /// The aligned 16 bits at `offset` written alone; false if it
    /// cannot be reached.
    fn write_extended16(&mut self, address: Address, offset: u16, value: u16) -> bool;
}

/// ACS's extended capability id.
pub const ACS_ID: u16 = 0x000D;
/// ACS's capability and control bits (PCIe 6.0, 7.7.8): Source
/// Validation, Translation Blocking, P2P Request Redirect, P2P
/// Completion Redirect, Upstream Forwarding, P2P Egress Control, Direct
/// Translated P2P.
pub const SV: u16 = 1 << 0;
pub const TB: u16 = 1 << 1;
pub const RR: u16 = 1 << 2;
pub const CR: u16 = 1 << 3;
pub const UF: u16 = 1 << 4;
pub const EC: u16 = 1 << 5;
pub const DT: u16 = 1 << 6;
/// What every root port and switch downstream port on a function's path
/// must have, and have on (Linux's REQ_ACS_FLAGS).
pub const PORT_REQUIRED: u16 = SV | RR | CR | UF;
/// What a function of a device with several must have, and have on:
/// the ACS between its functions (PCIe 6.0, 6.12.1.2) - SV and UF are a
/// port's.
pub const FUNCTION_REQUIRED: u16 = RR | CR;
/// What `enable` switches on where the capability has it. TB too:
/// TheTaaJ never turns ATS on, so a translated request is only ever a
/// lie, dropped at the port.
pub const ENABLED: u16 = SV | TB | RR | CR | UF;

/// PCI Express's capability, and its Device/Port Type values (PCIe 6.0,
/// 7.5.3.2).
const CAPABILITY_EXPRESS: u8 = 0x10;
pub const ROOT_PORT: u8 = 0x4;
pub const UPSTREAM_PORT: u8 = 0x5;
pub const DOWNSTREAM_PORT: u8 = 0x6;
/// Device Control's Phantom Functions Enable.
const PHANTOM_ENABLE: u16 = 1 << 9;

/// Ports known to isolate their devices without standard ACS, as
/// Linux's `pci_dev_specific_acs_enabled`: (vendor, device). Empty in
/// 0.x - each entry needs its datasheet read (Intel's PCH root ports,
/// whose ACS is in their own registers, are the first candidates);
/// until then a device behind such a port is not alone.
pub const QUIRKS: [(u16, u16); 0] = [];

/// Why a function is not alone, as CONFINED says it
/// (abi::device::CONFINED_WHY_*).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Why {
    /// Its bridges do not lead to bus 0 (a host bridge the kernel does
    /// not know), loop, or run deeper than `pci::BRIDGES_MAX`.
    NotOnRoot = 1,
    /// A bridge to conventional PCI (or one that is not PCI Express)
    /// on its path: its requests may carry the bridge's ID.
    ConventionalBridge = 2,
    /// A port on its path, or a function of its device, has no ACS, or
    /// its ACS lacks a bit the rules need.
    NoAcs = 3,
    /// A port's ACS has the bits, but not all are on (or DT is).
    AcsOff = 4,
    /// It shares its group with another function: one of its device's
    /// (or its bus's) functions without ACS between them, or a bridge.
    Shared = 5,
    /// Phantom functions are on: its requests carry other IDs.
    Phantom = 6,
    /// The extended configuration space, where ACS is, cannot be read.
    NoExtended = 7,
    /// Behind a port, yet not PCI Express.
    NotExpress = 8,
    /// Not an endpoint: a bridge's header, or a port's Express type
    /// (whatever class it says).
    NotEndpoint = 9,
    /// SR-IOV's virtual functions are on: other requester IDs.
    VirtualFunctions = 10,
}

impl Why {
    /// The words `drivers` and the log say it in.
    pub fn words(self) -> &'static str {
        abi::device::confined_words(self as u64)
    }
}

/// A function that is not alone: why, and the function at fault.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotAlone {
    pub why: Why,
    pub at: Address,
}

/// An ACS capability: where, and its two registers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Acs {
    pub at: u16,
    pub capability: u16,
    pub control: u16,
}

/// The most extended capabilities followed: (4096 - 256) / 4, so a
/// list that loops cannot hang the kernel.
const EXTENDED_MAX: usize = 960;

/// Where the extended capability `id` is: Ok(None) if the list has none,
/// Err(()) if the extended space cannot be read.
pub fn extended_capability(config: &mut impl Extended, address: Address, id: u16) -> Result<Option<u16>, ()> {
    let mut at = 0x100u16;
    for _ in 0..EXTENDED_MAX {
        let header = config.read_extended(address, at).ok_or(())?;
        // No extended capabilities (0), or nothing there (all ones).
        if header == 0 || header == u32::MAX {
            return Ok(None);
        }
        if header as u16 == id {
            return Ok(Some(at));
        }
        let next = (header >> 20) as u16 & 0xFFC;
        if next < 0x100 {
            return Ok(None);
        }
        at = next;
    }
    Ok(None)
}

/// The function's ACS capability: Ok(None) if it has none, Err(()) if
/// its extended space cannot be read.
pub fn acs(config: &mut impl Extended, address: Address) -> Result<Option<Acs>, ()> {
    let Some(at) = extended_capability(config, address, ACS_ID)? else { return Ok(None) };
    let word = config.read_extended(address, at + 4).ok_or(())?;
    Ok(Some(Acs { at, capability: word as u16, control: (word >> 16) as u16 }))
}

/// The function's PCI Express capability's offset and Device/Port Type,
/// if it has one.
pub fn express(config: &mut impl ConfigSpace, address: Address) -> Option<(u8, u8)> {
    let at = pci::capabilities(config, address).into_iter().find(|&(id, _)| id == CAPABILITY_EXPRESS)?.1;
    // A capability that cannot fit in the 256 bytes (its registers run to
    // +0x3C) is not one: the offsets below would wrap, and overflow
    // panics in the kernel (the code review's S-1: an offset the device
    // chooses).
    if at > 0xFF - 0x3C {
        return None;
    }
    Some((at, (config.read16(address, at + 2) >> 4) as u8 & 0xF))
}

/// ACS switched on for the function, as Linux's `pci_std_enable_acs`:
/// every bit of `ENABLED` its capability has, and DT off; Egress Control
/// as it was. Returns its capability as it was, and its control read
/// back after the write - None if it has no ACS or its extended space
/// cannot be reached.
pub fn enable(config: &mut impl Extended, address: Address) -> Option<(Acs, u16)> {
    if broken(config, address) {
        return None;
    }
    let acs = acs(config, address).ok()??;
    let want = (acs.control | (acs.capability & ENABLED)) & !DT;
    if want != acs.control {
        config.write_extended16(address, acs.at + 6, want);
    }
    let now = (config.read_extended(address, acs.at + 4)? >> 16) as u16;
    Some((acs, now))
}

/// The bits' names, for the log: those of `bits`.
pub fn names(bits: u16) -> alloc::string::String {
    let mut text = alloc::string::String::new();
    for (bit, name) in [(SV, "SV"), (TB, "TB"), (RR, "RR"), (CR, "CR"), (UF, "UF"), (EC, "EC"), (DT, "DT")] {
        if bits & bit != 0 {
            if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(name);
        }
    }
    text
}

/// Whether the function's ACS has `required` in its capability and on
/// in its control, and DT off.
fn has(config: &mut impl Extended, address: Address, required: u16) -> Result<(), Why> {
    match acs(config, address) {
        Err(()) => Err(Why::NoExtended),
        Ok(None) => Err(Why::NoAcs),
        Ok(Some(acs)) if acs.capability & required != required => Err(Why::NoAcs),
        Ok(Some(acs)) if acs.control & required != required || acs.control & DT != 0 => Err(Why::AcsOff),
        Ok(Some(_)) => Ok(()),
    }
}

/// Every function present in slot `device` of `bus`, all eight numbers
/// probed whatever function 0's multi-function bit says (the design's
/// review, S4: a function above 0 still answers, and may take requests,
/// with the bit clear). A device that mirrors function 0 at every number
/// then looks like eight functions: not alone, which is the safe way to
/// be wrong.
fn present(config: &mut impl ConfigSpace, bus: u8, device: u8) -> Vec<Address> {
    (0..8).map(|function| Address { bus, device, function }).filter(|&a| config.read16(a, 0) != 0xFFFF).collect()
}

/// Every function present on `bus`.
fn on_bus(config: &mut impl ConfigSpace, bus: u8) -> Vec<Address> {
    (0..32).flat_map(|device| present(config, bus, device)).collect()
}

/// SR-IOV's extended capability id, and its control's VF Enable.
const SRIOV_ID: u16 = 0x0010;
const VF_ENABLE: u16 = 1 << 0;

/// Ports whose ACS capability is not laid out as PCIe says: Intel's
/// Sunrise Point PCH root ports keep its capability and control as two
/// dwords (Linux's `pci_quirk_intel_spt_pch_acs_match`) - a standard
/// 16-bit write at +6 would land in the wrong register. (vendor, first
/// device, last device): never written, and never alone behind.
/// Union Point's (200-series) are the same (the code review's S-4).
pub const BROKEN: [(u16, u16, u16); 4] = [(0x8086, 0xA110, 0xA11F), (0x8086, 0xA167, 0xA16A), (0x8086, 0xA290, 0xA29F), (0x8086, 0xA2E7, 0xA2EE)];

/// Whether the function's ids are in `BROKEN`.
fn broken(config: &mut impl ConfigSpace, address: Address) -> bool {
    let ids = config.read32(address, 0);
    let (vendor, device) = (ids as u16, (ids >> 16) as u16);
    BROKEN.iter().any(|&(v, first, last)| v == vendor && (first..=last).contains(&device))
}

/// Whether the function at `address` is alone in its IOMMU group
/// (docs/design/ddk.md, "Isolation behind bridges"): an endpoint (header
/// type 0; Express's endpoint, legacy endpoint or integrated endpoint);
/// its path to bus 0 made only of PCI Express root ports and switch
/// ports, each downstream-facing one with ACS SV, RR, CR and UF on, and
/// every other function on the path's buses a downstream port with the
/// same; its siblings - its slot's other functions on bus 0, every other
/// function on its bus behind a port - none, or each (and it) with ACS
/// RR and CR on, none a bridge, none `claimed` (driven by some program,
/// or mastering the bus: a driver that loads its device's firmware can
/// make it ignore its own ACS - the review's B2); no phantom functions
/// and no SR-IOV virtual functions on it or its siblings. `bridges` are
/// the boot scan's (`pci::bridges`). Reads the registers as they are
/// now.
pub fn alone(config: &mut impl Extended, bridges: &[Address], address: Address, claimed: &dyn Fn(Address) -> bool) -> Result<(), NotAlone> {
    let not = |why, at| NotAlone { why, at };
    let own = express(config, address);
    if config.read8(address, 0x0E) & 0x7F != 0 || own.is_some_and(|(_, kind)| !matches!(kind, 0x0 | 0x1 | 0x9)) {
        return Err(not(Why::NotEndpoint, address));
    }
    let (root, path) = pci::path_to_root(config, bridges, address).ok_or(not(Why::NotOnRoot, address))?;
    if root != 0 {
        return Err(not(Why::NotOnRoot, address));
    }
    // The path, from the function's own port up: each bridge's numbers
    // agree with the walk (the review's N3), each is a port of the right
    // kind, and nothing else on its bus could reach down past it.
    // The port types in order from the root: a root port first, then
    // upstream and downstream ports of switches in turn (the code
    // review's nit) - anything else is a topology this is not sure of.
    for (n, &bridge) in path.iter().enumerate() {
        let want = if n == 0 { ROOT_PORT } else if n % 2 == 1 { UPSTREAM_PORT } else { DOWNSTREAM_PORT };
        let kind = express(config, bridge).map(|(_, kind)| kind);
        if kind.is_some_and(|kind| matches!(kind, ROOT_PORT | UPSTREAM_PORT | DOWNSTREAM_PORT) && kind != want) {
            return Err(not(Why::NotOnRoot, bridge));
        }
    }
    let mut below = address.bus;
    for &bridge in path.iter().rev() {
        let buses = config.read32(bridge, 0x18);
        let (primary, secondary, subordinate) = (buses as u8, (buses >> 8) as u8, (buses >> 16) as u8);
        // Its own port's range is its bus alone: SV lets a device use any
        // requester ID in the range below its port (the code review's
        // nit).
        let nearest = below == address.bus;
        if primary != bridge.bus || secondary != below || subordinate < below || (nearest && subordinate != secondary) {
            return Err(not(Why::NotOnRoot, bridge));
        }
        below = bridge.bus;
        let ids = config.read32(bridge, 0);
        let quirk = QUIRKS.contains(&(ids as u16, (ids >> 16) as u16));
        if !quirk {
            match express(config, bridge) {
                Some((_, ROOT_PORT | DOWNSTREAM_PORT)) if broken(config, bridge) => return Err(not(Why::NoAcs, bridge)),
                Some((_, ROOT_PORT | DOWNSTREAM_PORT)) => has(config, bridge, PORT_REQUIRED).map_err(|why| not(why, bridge))?,
                Some((_, UPSTREAM_PORT)) => {}
                _ => return Err(not(Why::ConventionalBridge, bridge)),
            }
        }
        // Another function on the bridge's own bus - a switch's internal
        // bus, or a root port's secondary bus beside the upstream port (a
        // switch's management or DMA function) - could send a request down
        // through the bridge, which ACS on it does not stop (it acts on
        // what comes up from below): only downstream ports with full ACS,
        // whose own traffic ACS sends up (the review's B1).
        if bridge.bus != 0 {
            for other in on_bus(config, bridge.bus) {
                if other == bridge {
                    continue;
                }
                let port = matches!(express(config, other), Some((_, DOWNSTREAM_PORT))) && !broken(config, other);
                if !port || has(config, other, PORT_REQUIRED).is_err() {
                    return Err(not(Why::Shared, other));
                }
            }
        }
    }
    if !path.is_empty() && own.is_none() {
        return Err(not(Why::NotExpress, address));
    }
    // Its siblings: on bus 0 its slot's; behind a port, its bus's.
    let siblings: Vec<Address> = if path.is_empty() { present(config, address.bus, address.device) } else { on_bus(config, address.bus) }
        .into_iter()
        .filter(|&other| other != address)
        .collect();
    if !siblings.is_empty() {
        for &function in core::iter::once(&address).chain(&siblings) {
            if function != address && (config.read8(function, 0x0E) & 0x7F != 0 || claimed(function)) {
                return Err(not(Why::Shared, function));
            }
            match has(config, function, FUNCTION_REQUIRED) {
                Ok(()) => {}
                Err(Why::NoExtended) => return Err(not(Why::NoExtended, function)),
                Err(_) => return Err(not(Why::Shared, function)),
            }
        }
    }
    // Phantom functions and virtual functions: its own, and its
    // siblings' (which could take its requester ID). SR-IOV's control is
    // in the extended space: a function whose space cannot be read is a
    // single one on bus 0 (the rest were refused above without it).
    for &function in core::iter::once(&address).chain(&siblings) {
        if let Some((at, _)) = express(config, function) {
            if config.read16(function, at + 8) & PHANTOM_ENABLE != 0 {
                return Err(not(Why::Phantom, function));
            }
        }
        if let Ok(Some(at)) = extended_capability(config, function, SRIOV_ID) {
            let control = config.read_extended(function, at + 8).unwrap_or(u32::MAX) as u16;
            if control & VF_ENABLE != 0 {
                return Err(not(Why::VirtualFunctions, function));
            }
        }
    }
    Ok(())
}

/// ACPI's MCFG: its entries for PCI segment 0, as (the ECAM's base, the
/// first bus, the last bus) - the base being where bus 0 would be, as
/// the table says it (PCI Firmware 3.2, 4.1.2). An entry whose last bus
/// is below its first, or at address 0, is left out; a table not made of
/// whole entries gives none.
pub fn mcfg_segment0(table: &[u8]) -> Vec<(u64, u8, u8)> {
    let mut entries = Vec::new();
    if table.len() < 44 || (table.len() - 44) % 16 != 0 {
        return entries;
    }
    for entry in table[44..].chunks_exact(16) {
        let base = u64::from_le_bytes(entry[0..8].try_into().unwrap_or([0; 8]));
        let segment = u16::from_le_bytes([entry[8], entry[9]]);
        let (first, last) = (entry[10], entry[11]);
        if segment == 0 && base != 0 && last >= first {
            entries.push((base, first, last));
        }
    }
    entries
}

/// The physical address of the function's 4 KiB of configuration space
/// in the first of `entries` that holds its bus.
pub fn ecam_page(entries: &[(u64, u8, u8)], address: Address) -> Option<u64> {
    let &(base, _, _) = entries.iter().find(|&&(_, first, last)| (first..=last).contains(&address.bus))?;
    // The base is bus 0's place, whatever the first bus (MCFG's rule).
    base.checked_add(pci::ecam_offset(address, 0, 0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::collections::BTreeMap;

    /// A function's 4 KiB, and what of its ACS control is writable.
    struct Function {
        space: [u32; 1024],
        writable: u16,
    }

    /// A simulated bus; `extended` false: the extended space unreachable.
    struct Bus {
        functions: BTreeMap<Address, Function>,
        extended: bool,
    }

    impl ConfigSpace for Bus {
        fn read32(&mut self, address: Address, offset: u8) -> u32 {
            self.functions.get(&address).map_or(u32::MAX, |f| f.space[usize::from(offset) / 4])
        }
        fn write32(&mut self, address: Address, offset: u8, value: u32) {
            if let Some(f) = self.functions.get_mut(&address) {
                f.space[usize::from(offset) / 4] = value;
            }
        }
        fn write8(&mut self, _: Address, _: u8, _: u8) {}
        fn write16(&mut self, _: Address, _: u8, _: u16) {}
    }

    impl Extended for Bus {
        fn read_extended(&mut self, address: Address, offset: u16) -> Option<u32> {
            if !self.extended {
                return None;
            }
            Some(self.functions.get(&address).map_or(u32::MAX, |f| f.space[usize::from(offset) / 4]))
        }
        fn write_extended16(&mut self, address: Address, offset: u16, value: u16) -> bool {
            let Some(f) = self.functions.get_mut(&address) else { return self.extended };
            // Only ACS's control is modelled: its writable bits.
            let word = &mut f.space[usize::from(offset) / 4];
            let shift = (offset & 2) * 8;
            let old = (*word >> shift) as u16;
            let new = (old & !f.writable) | (value & f.writable);
            *word = *word & !(0xFFFF << shift) | u32::from(new) << shift;
            self.extended
        }
    }

    fn at(bus: u8, device: u8, function: u8) -> Address {
        Address { bus, device, function }
    }

    /// `kind`: None for a conventional function, else its Express type.
    /// A bridge numbers `buses` (secondary, subordinate).
    fn function(kind: Option<u8>, multi: bool, buses: Option<(u8, u8, u8)>) -> Function {
        let mut space = [0u32; 1024];
        space[0] = 0x1234_1AF4;
        space[3] = u32::from(if buses.is_some() { 1u8 } else { 0 } | if multi { 0x80 } else { 0 }) << 16;
        if let Some((primary, secondary, subordinate)) = buses {
            space[2] = 0x0604_0000;
            space[6] = u32::from(primary) | u32::from(secondary) << 8 | u32::from(subordinate) << 16;
        }
        if let Some(kind) = kind {
            space[1] = 1 << (16 + 4); // capabilities
            space[0x34 / 4] = 0x40;
            space[0x40 / 4] = u32::from(CAPABILITY_EXPRESS) | u32::from(u16::from(kind) << 4 | 2) << 16;
        }
        Function { space, writable: 0 }
    }

    /// An ACS capability at 0x100 (after a made-up one at 0x100 when
    /// `second`): `capability`, `control`; its control writable where
    /// the capability has bits.
    fn with_acs(mut f: Function, capability: u16, control: u16, second: bool) -> Function {
        let at = if second {
            f.space[0x100 / 4] = 0x0001 | 1 << 16 | 0x140 << 20; // AER, then ACS at 0x140
            0x140
        } else {
            0x100
        };
        f.space[at / 4] = u32::from(ACS_ID) | 1 << 16;
        f.space[at / 4 + 1] = u32::from(capability) | u32::from(control) << 16;
        f.writable = capability & 0x7F;
        f
    }

    fn bus(functions: Vec<(Address, Function)>) -> (Bus, Vec<Address>) {
        let bus = Bus { functions: functions.into_iter().collect(), extended: true };
        let bridges = bus.functions.iter().filter(|(_, f)| (f.space[3] >> 16) & 0x7F == 1).map(|(a, _)| *a).collect();
        (bus, bridges)
    }

    const ALL: u16 = SV | TB | RR | CR | UF | EC | DT;
    const ON: u16 = SV | RR | CR | UF;

    #[test]
    fn an_endpoint_on_the_root_bus_is_alone_without_any_extended_space() {
        let (mut b, bridges) = bus(alloc::vec![(at(0, 3, 0), function(None, false, None))]);
        b.extended = false;
        assert_eq!(alone(&mut b, &bridges, at(0, 3, 0), &|_| false), Ok(()));
    }

    #[test]
    fn behind_a_root_port_with_acs_on_alone_without_it_not() {
        let port = |capability, control| with_acs(function(Some(ROOT_PORT), false, Some((0, 1, 1))), capability, control, true);
        for (capability, control, want) in [
            (ALL, ON, Ok(())),
            (ALL, ON | TB, Ok(())),
            (ALL, ON | DT, Err(Why::AcsOff)),
            (ALL, ON & !UF, Err(Why::AcsOff)),
            (ALL, 0, Err(Why::AcsOff)),
            // A bit missing from the capability: not taken as hardwired
            // (stricter than Linux).
            (SV | RR | CR, SV | RR | CR, Err(Why::NoAcs)),
            (RR | CR | UF, RR | CR | UF, Err(Why::NoAcs)),
        ] {
            let (mut b, bridges) = bus(alloc::vec![(at(0, 2, 0), port(capability, control)), (at(1, 0, 0), function(Some(0), false, None))]);
            assert_eq!(alone(&mut b, &bridges, at(1, 0, 0), &|_| false), want.map_err(|why| NotAlone { why, at: at(0, 2, 0) }), "{capability:#x} {control:#x}");
        }
        // No ACS at all.
        let (mut b, bridges) = bus(alloc::vec![(at(0, 2, 0), function(Some(ROOT_PORT), false, Some((0, 1, 1)))), (at(1, 0, 0), function(Some(0), false, None))]);
        assert_eq!(alone(&mut b, &bridges, at(1, 0, 0), &|_| false), Err(NotAlone { why: Why::NoAcs, at: at(0, 2, 0) }));
        // Its extended space unreachable.
        let (mut b, bridges) = bus(alloc::vec![(at(0, 2, 0), port(ALL, ON)), (at(1, 0, 0), function(Some(0), false, None))]);
        b.extended = false;
        assert_eq!(alone(&mut b, &bridges, at(1, 0, 0), &|_| false), Err(NotAlone { why: Why::NoExtended, at: at(0, 2, 0) }));
        // Behind the port but not PCI Express.
        let (mut b, bridges) = bus(alloc::vec![(at(0, 2, 0), port(ALL, ON)), (at(1, 0, 0), function(None, false, None))]);
        assert_eq!(alone(&mut b, &bridges, at(1, 0, 0), &|_| false), Err(NotAlone { why: Why::NotExpress, at: at(1, 0, 0) }));
    }

    #[test]
    fn enable_switches_on_what_the_capability_has_and_dt_off() {
        let mut port = with_acs(function(Some(ROOT_PORT), false, Some((0, 1, 1))), ALL, DT | EC, true);
        port.writable = ALL;
        let (mut b, bridges) = bus(alloc::vec![(at(0, 2, 0), port), (at(1, 0, 0), function(Some(0), false, None))]);
        assert_eq!(alone(&mut b, &bridges, at(1, 0, 0), &|_| false).map_err(|n| n.why), Err(Why::AcsOff));
        let (before, now) = enable(&mut b, at(0, 2, 0)).expect("it has ACS");
        assert_eq!((before.at, before.control), (0x140, DT | EC));
        assert_eq!(now, SV | TB | RR | CR | UF | EC, "TB on, EC kept, DT off");
        assert_eq!(alone(&mut b, &bridges, at(1, 0, 0), &|_| false), Ok(()));
        // Only what the capability has: a port without TB or UF.
        let port = with_acs(function(Some(ROOT_PORT), false, Some((0, 1, 1))), SV | RR | CR, 0, false);
        let (mut b, _) = bus(alloc::vec![(at(0, 2, 0), port)]);
        assert_eq!(enable(&mut b, at(0, 2, 0)).map(|(_, now)| now), Some(SV | RR | CR));
        // A port that claims bits but keeps none in control: read back.
        let mut port = with_acs(function(Some(ROOT_PORT), false, Some((0, 1, 1))), ALL, 0, false);
        port.writable = 0;
        let (mut b, bridges) = bus(alloc::vec![(at(0, 2, 0), port), (at(1, 0, 0), function(Some(0), false, None))]);
        assert_eq!(enable(&mut b, at(0, 2, 0)).map(|(_, now)| now), Some(0));
        assert_eq!(alone(&mut b, &bridges, at(1, 0, 0), &|_| false).map_err(|n| n.why), Err(Why::AcsOff));
        // None without ACS, or without extended space.
        let (mut b, _) = bus(alloc::vec![(at(0, 2, 0), function(Some(ROOT_PORT), false, Some((0, 1, 1))))]);
        assert_eq!(enable(&mut b, at(0, 2, 0)), None);
        b.extended = false;
        assert_eq!(enable(&mut b, at(0, 2, 0)), None);
    }

    /// A root port on bus 0, a switch below it (upstream port on bus 1,
    /// two downstream ports on bus 2), an endpoint below each.
    fn switch(downstream: (u16, u16)) -> (Bus, Vec<Address>) {
        let (capability, control) = downstream;
        bus(alloc::vec![
            (at(0, 2, 0), with_acs(function(Some(ROOT_PORT), false, Some((0, 1, 5))), ALL, ON, false)),
            (at(1, 0, 0), function(Some(UPSTREAM_PORT), false, Some((1, 2, 5)))),
            (at(2, 0, 0), with_acs(function(Some(DOWNSTREAM_PORT), false, Some((2, 3, 3))), capability, control, false)),
            (at(2, 1, 0), with_acs(function(Some(DOWNSTREAM_PORT), false, Some((2, 4, 4))), capability, control, false)),
            (at(3, 0, 0), function(Some(0), false, None)),
            (at(4, 0, 0), function(Some(0), false, None)),
        ])
    }

    #[test]
    fn a_switch_with_acs_isolates_its_two_endpoints_without_it_not() {
        let (mut b, bridges) = switch((ALL, ON));
        assert_eq!(alone(&mut b, &bridges, at(3, 0, 0), &|_| false), Ok(()));
        assert_eq!(alone(&mut b, &bridges, at(4, 0, 0), &|_| false), Ok(()));
        let (mut b, bridges) = switch((0, 0));
        assert_eq!(alone(&mut b, &bridges, at(3, 0, 0), &|_| false), Err(NotAlone { why: Why::NoAcs, at: at(2, 0, 0) }));
        assert_eq!(alone(&mut b, &bridges, at(4, 0, 0), &|_| false), Err(NotAlone { why: Why::NoAcs, at: at(2, 1, 0) }));
        let (mut b, bridges) = switch((ALL, 0));
        assert_eq!(alone(&mut b, &bridges, at(3, 0, 0), &|_| false), Err(NotAlone { why: Why::AcsOff, at: at(2, 0, 0) }));
        // Switched on by `enable`, as the boot does for every function.
        for port in [at(2, 0, 0), at(2, 1, 0)] {
            enable(&mut b, port);
        }
        assert_eq!(alone(&mut b, &bridges, at(3, 0, 0), &|_| false), Ok(()));
    }

    #[test]
    fn a_deep_path_with_one_bad_link_is_not_alone() {
        // Root port, then three switches, each downstream port with ACS -
        // but the middle one's.
        let mut functions = alloc::vec![(at(0, 2, 0), with_acs(function(Some(ROOT_PORT), false, Some((0, 1, 7))), ALL, ON, false))];
        for level in 0..3u8 {
            let upstream = 1 + 2 * level;
            let acs = if level == 1 { (ALL, ON & !RR) } else { (ALL, ON) };
            functions.push((at(upstream, 0, 0), function(Some(UPSTREAM_PORT), false, Some((upstream, upstream + 1, 7)))));
            functions.push((at(upstream + 1, 0, 0), with_acs(function(Some(DOWNSTREAM_PORT), false, Some((upstream + 1, upstream + 2, 7))), acs.0, acs.1, false)));
        }
        functions.push((at(7, 0, 0), function(Some(0), false, None)));
        let (mut b, bridges) = bus(functions);
        assert_eq!(alone(&mut b, &bridges, at(7, 0, 0), &|_| false), Err(NotAlone { why: Why::AcsOff, at: at(4, 0, 0) }));
        enable(&mut b, at(4, 0, 0));
        assert_eq!(alone(&mut b, &bridges, at(7, 0, 0), &|_| false), Ok(()));
    }

    #[test]
    fn behind_a_bridge_to_conventional_pci_never_alone() {
        // A root port with ACS, then a PCIe-to-PCI bridge (type 7), then
        // a conventional device.
        let (mut b, bridges) = bus(alloc::vec![
            (at(0, 2, 0), with_acs(function(Some(ROOT_PORT), false, Some((0, 1, 2))), ALL, ON, false)),
            (at(1, 0, 0), function(Some(0x7), false, Some((1, 2, 2)))),
            (at(2, 1, 0), function(None, false, None)),
        ]);
        assert_eq!(alone(&mut b, &bridges, at(2, 1, 0), &|_| false), Err(NotAlone { why: Why::ConventionalBridge, at: at(1, 0, 0) }));
        // QEMU's pcie-pci-bridge straight on bus 0.
        let (mut b, bridges) = bus(alloc::vec![(at(0, 3, 0), function(Some(0x7), false, Some((0, 1, 1)))), (at(1, 2, 0), function(None, false, None))]);
        assert_eq!(alone(&mut b, &bridges, at(1, 2, 0), &|_| false), Err(NotAlone { why: Why::ConventionalBridge, at: at(0, 3, 0) }));
        // A conventional PCI-to-PCI bridge (no Express capability).
        let (mut b, bridges) = bus(alloc::vec![(at(0, 3, 0), function(None, false, Some((0, 1, 1)))), (at(1, 2, 0), function(None, false, None))]);
        assert_eq!(alone(&mut b, &bridges, at(1, 2, 0), &|_| false), Err(NotAlone { why: Why::ConventionalBridge, at: at(0, 3, 0) }));
    }

    #[test]
    fn a_multi_function_device_is_one_group_unless_each_function_has_acs() {
        let port = || with_acs(function(Some(ROOT_PORT), false, Some((0, 1, 1))), ALL, ON, false);
        let endpoint = |acs: Option<(u16, u16)>| {
            let f = function(Some(0), true, None);
            match acs {
                Some((capability, control)) => with_acs(f, capability, control, false),
                None => f,
            }
        };
        // No ACS: one group.
        let (mut b, bridges) = bus(alloc::vec![(at(0, 2, 0), port()), (at(1, 0, 0), endpoint(None)), (at(1, 0, 1), endpoint(None))]);
        assert_eq!(alone(&mut b, &bridges, at(1, 0, 0), &|_| false), Err(NotAlone { why: Why::Shared, at: at(1, 0, 0) }));
        assert_eq!(alone(&mut b, &bridges, at(1, 0, 1), &|_| false), Err(NotAlone { why: Why::Shared, at: at(1, 0, 1) }));
        // Each with RR and CR on: each alone.
        let (mut b, bridges) = bus(alloc::vec![(at(0, 2, 0), port()), (at(1, 0, 0), endpoint(Some((RR | CR, RR | CR)))), (at(1, 0, 1), endpoint(Some((RR | CR | EC, RR | CR))))]);
        assert_eq!(alone(&mut b, &bridges, at(1, 0, 0), &|_| false), Ok(()));
        assert_eq!(alone(&mut b, &bridges, at(1, 0, 1), &|_| false), Ok(()));
        // One function without: the other is not alone either.
        let (mut b, bridges) = bus(alloc::vec![(at(0, 2, 0), port()), (at(1, 0, 0), endpoint(Some((RR | CR, RR | CR)))), (at(1, 0, 1), endpoint(None))]);
        assert_eq!(alone(&mut b, &bridges, at(1, 0, 0), &|_| false), Err(NotAlone { why: Why::Shared, at: at(1, 0, 1) }));
        // Its ACS present but off, or CR missing: shared.
        let (mut b, bridges) = bus(alloc::vec![(at(0, 2, 0), port()), (at(1, 0, 0), endpoint(Some((RR | CR, 0)))), (at(1, 0, 1), endpoint(Some((RR, RR))))]);
        assert_eq!(alone(&mut b, &bridges, at(1, 0, 0), &|_| false), Err(NotAlone { why: Why::Shared, at: at(1, 0, 0) }));
        enable(&mut b, at(1, 0, 0));
        assert_eq!(alone(&mut b, &bridges, at(1, 0, 0), &|_| false), Err(NotAlone { why: Why::Shared, at: at(1, 0, 1) }));
        // ARI: another device number on a port's bus is a sibling too.
        let (mut b, bridges) = bus(alloc::vec![(at(0, 2, 0), port()), (at(1, 0, 0), function(Some(0), false, None)), (at(1, 1, 0), function(Some(0), false, None))]);
        assert_eq!(alone(&mut b, &bridges, at(1, 0, 0), &|_| false).map_err(|n| n.why), Err(Why::Shared));
        // A sibling that is a bridge: shared, whatever its ACS.
        let (mut b, bridges) = bus(alloc::vec![
            (at(0, 2, 0), port()),
            (at(1, 0, 0), endpoint(Some((RR | CR, RR | CR)))),
            (at(1, 0, 1), with_acs(function(Some(DOWNSTREAM_PORT), true, Some((1, 2, 2))), ALL, ALL & !DT, false)),
        ]);
        assert_eq!(alone(&mut b, &bridges, at(1, 0, 0), &|_| false), Err(NotAlone { why: Why::Shared, at: at(1, 0, 1) }));
    }

    #[test]
    fn a_multi_function_device_on_the_root_bus_follows_the_same_rule() {
        let endpoint = |acs: bool| {
            let f = function(Some(0x9), true, None);
            if acs {
                with_acs(f, RR | CR, RR | CR, false)
            } else {
                f
            }
        };
        let (mut b, bridges) = bus(alloc::vec![(at(0, 4, 0), endpoint(false)), (at(0, 4, 1), endpoint(false)), (at(0, 5, 0), function(None, false, None))]);
        assert_eq!(alone(&mut b, &bridges, at(0, 4, 0), &|_| false).map_err(|n| n.why), Err(Why::Shared));
        // Another slot on bus 0 is not a sibling.
        assert_eq!(alone(&mut b, &bridges, at(0, 5, 0), &|_| false), Ok(()));
        let (mut b, bridges) = bus(alloc::vec![(at(0, 4, 0), endpoint(true)), (at(0, 4, 1), endpoint(true))]);
        assert_eq!(alone(&mut b, &bridges, at(0, 4, 1), &|_| false), Ok(()));
        // ...which needs the extended space.
        b.extended = false;
        assert_eq!(alone(&mut b, &bridges, at(0, 4, 1), &|_| false), Err(NotAlone { why: Why::NoExtended, at: at(0, 4, 1) }));
    }

    #[test]
    fn phantom_functions_are_aliases() {
        let mut f = function(Some(0), false, None);
        f.space[(0x40 + 8) / 4] |= u32::from(PHANTOM_ENABLE);
        let (mut b, bridges) = bus(alloc::vec![(at(0, 3, 0), f)]);
        assert_eq!(alone(&mut b, &bridges, at(0, 3, 0), &|_| false), Err(NotAlone { why: Why::Phantom, at: at(0, 3, 0) }));
    }

    #[test]
    fn a_path_off_the_root_bus_or_looping_is_not_alone() {
        // A device on bus 5 with no bridge leading there: another host
        // bridge's root bus.
        let (mut b, bridges) = bus(alloc::vec![(at(5, 0, 0), function(Some(0), false, None))]);
        assert_eq!(alone(&mut b, &bridges, at(5, 0, 0), &|_| false).map_err(|n| n.why), Err(Why::NotOnRoot));
        // Two bridges naming each other's bus.
        let (mut b, bridges) = bus(alloc::vec![
            (at(1, 0, 0), with_acs(function(Some(DOWNSTREAM_PORT), false, Some((1, 2, 2))), ALL, ON, false)),
            (at(2, 0, 0), with_acs(function(Some(DOWNSTREAM_PORT), false, Some((2, 1, 1))), ALL, ON, false)),
            (at(2, 1, 0), function(Some(0), false, None)),
        ]);
        assert_eq!(alone(&mut b, &bridges, at(2, 1, 0), &|_| false).map_err(|n| n.why), Err(Why::NotOnRoot));
    }

    #[test]
    fn other_functions_on_the_paths_buses_must_be_ports_with_acs() {
        // An endpoint on the switch's internal bus beside its downstream
        // ports (a switch's DMA or management function): it could send
        // a request down through the target's port.
        let (mut b, bridges) = switch((ALL, ON));
        b.functions.insert(at(2, 5, 0), function(Some(0), false, None));
        assert_eq!(alone(&mut b, &bridges, at(3, 0, 0), &|_| false), Err(NotAlone { why: Why::Shared, at: at(2, 5, 0) }));
        // A second function of the upstream port, on the root port's
        // secondary bus (Switchtec's management endpoint).
        let (mut b, bridges) = switch((ALL, ON));
        b.functions.get_mut(&at(1, 0, 0)).expect("the upstream port").space[3] |= 0x80 << 16;
        b.functions.insert(at(1, 0, 1), function(Some(0), true, None));
        assert_eq!(alone(&mut b, &bridges, at(4, 0, 0), &|_| false), Err(NotAlone { why: Why::Shared, at: at(1, 0, 1) }));
        // A downstream port beside the path's without ACS on.
        let (mut b, bridges) = switch((ALL, ON));
        b.functions.get_mut(&at(2, 1, 0)).expect("the second port").space[0x104 / 4] &= 0xFFFF;
        assert_eq!(alone(&mut b, &bridges, at(3, 0, 0), &|_| false), Err(NotAlone { why: Why::Shared, at: at(2, 1, 0) }));
    }

    #[test]
    fn a_sibling_claimed_by_another_program_shares_the_group() {
        let port = with_acs(function(Some(ROOT_PORT), false, Some((0, 1, 1))), ALL, ON, false);
        let endpoint = || with_acs(function(Some(0), true, None), RR | CR, RR | CR, false);
        let (mut b, bridges) = bus(alloc::vec![(at(0, 2, 0), port), (at(1, 0, 0), endpoint()), (at(1, 0, 1), endpoint())]);
        assert_eq!(alone(&mut b, &bridges, at(1, 0, 0), &|_| false), Ok(()));
        assert_eq!(alone(&mut b, &bridges, at(1, 0, 0), &|f| f == at(1, 0, 1)), Err(NotAlone { why: Why::Shared, at: at(1, 0, 1) }));
        // Itself claimed (by its own driver) is no matter.
        assert_eq!(alone(&mut b, &bridges, at(1, 0, 0), &|f| f == at(1, 0, 0)), Ok(()));
    }

    #[test]
    fn a_function_above_0_answers_though_function_0_says_it_is_alone() {
        let (mut b, bridges) = bus(alloc::vec![(at(0, 4, 0), function(None, false, None)), (at(0, 4, 3), function(None, false, None))]);
        assert_eq!(alone(&mut b, &bridges, at(0, 4, 0), &|_| false).map_err(|n| n.why), Err(Why::Shared));
    }

    #[test]
    fn only_an_endpoint_can_be_alone() {
        // A bridge's header, whatever its class says.
        let (mut b, bridges) = bus(alloc::vec![(at(0, 3, 0), function(Some(0), false, Some((0, 1, 1))))]);
        assert_eq!(alone(&mut b, &bridges, at(0, 3, 0), &|_| false), Err(NotAlone { why: Why::NotEndpoint, at: at(0, 3, 0) }));
        // A header of type 0 but a port's Express type.
        let (mut b, bridges) = bus(alloc::vec![(at(0, 3, 0), function(Some(ROOT_PORT), false, None))]);
        assert_eq!(alone(&mut b, &bridges, at(0, 3, 0), &|_| false), Err(NotAlone { why: Why::NotEndpoint, at: at(0, 3, 0) }));
    }

    #[test]
    fn virtual_functions_on_are_other_requester_ids() {
        let mut f = function(Some(0), false, None);
        f.space[0x100 / 4] = u32::from(SRIOV_ID) | 1 << 16;
        f.space[0x108 / 4] = u32::from(VF_ENABLE);
        let (mut b, bridges) = bus(alloc::vec![(at(0, 3, 0), f)]);
        assert_eq!(alone(&mut b, &bridges, at(0, 3, 0), &|_| false), Err(NotAlone { why: Why::VirtualFunctions, at: at(0, 3, 0) }));
        b.functions.get_mut(&at(0, 3, 0)).expect("it").space[0x108 / 4] = 0;
        assert_eq!(alone(&mut b, &bridges, at(0, 3, 0), &|_| false), Ok(()));
    }

    #[test]
    fn a_bridge_whose_numbers_disagree_is_not_trusted() {
        // The root port says its primary bus is 7.
        let (mut b, bridges) = bus(alloc::vec![
            (at(0, 2, 0), with_acs(function(Some(ROOT_PORT), false, Some((7, 1, 1))), ALL, ON, false)),
            (at(1, 0, 0), function(Some(0), false, None)),
        ]);
        assert_eq!(alone(&mut b, &bridges, at(1, 0, 0), &|_| false), Err(NotAlone { why: Why::NotOnRoot, at: at(0, 2, 0) }));
    }

    #[test]
    fn ports_out_of_order_or_a_wide_nearest_port_are_not_trusted() {
        // A downstream port straight on bus 0, with ACS on.
        let (mut b, bridges) = bus(alloc::vec![
            (at(0, 2, 0), with_acs(function(Some(DOWNSTREAM_PORT), false, Some((0, 1, 1))), ALL, ON, false)),
            (at(1, 0, 0), function(Some(0), false, None)),
        ]);
        assert_eq!(alone(&mut b, &bridges, at(1, 0, 0), &|_| false), Err(NotAlone { why: Why::NotOnRoot, at: at(0, 2, 0) }));
        // The target's own root port numbering buses below it too: SV
        // would let it use their requester IDs.
        let (mut b, bridges) = bus(alloc::vec![
            (at(0, 2, 0), with_acs(function(Some(ROOT_PORT), false, Some((0, 1, 4))), ALL, ON, false)),
            (at(1, 0, 0), function(Some(0), false, None)),
        ]);
        assert_eq!(alone(&mut b, &bridges, at(1, 0, 0), &|_| false), Err(NotAlone { why: Why::NotOnRoot, at: at(0, 2, 0) }));
    }

    #[test]
    fn an_express_capability_that_cannot_fit_is_none() {
        let mut f = function(Some(0), false, None);
        f.space[0x34 / 4] = 0xFC;
        f.space[0xFC / 4] = u32::from(CAPABILITY_EXPRESS);
        let (mut b, bridges) = bus(alloc::vec![(at(0, 3, 0), f)]);
        assert_eq!(express(&mut b, at(0, 3, 0)), None);
        assert_eq!(alone(&mut b, &bridges, at(0, 3, 0), &|_| false), Ok(()));
    }

    #[test]
    fn sunrise_points_root_ports_are_never_written_nor_trusted() {
        let mut port = with_acs(function(Some(ROOT_PORT), false, Some((0, 1, 1))), ALL, ON, false);
        port.space[0] = 0xA110_8086;
        port.writable = ALL;
        let (mut b, bridges) = bus(alloc::vec![(at(0, 0x1C, 0), port), (at(1, 0, 0), function(Some(0), false, None))]);
        assert_eq!(enable(&mut b, at(0, 0x1C, 0)), None);
        assert_eq!(alone(&mut b, &bridges, at(1, 0, 0), &|_| false), Err(NotAlone { why: Why::NoAcs, at: at(0, 0x1C, 0) }));
    }

    #[test]
    fn the_reasons_are_the_abis() {
        use abi::device as op;
        for (why, code) in [
            (Why::NotOnRoot, op::CONFINED_WHY_NOT_ON_ROOT),
            (Why::ConventionalBridge, op::CONFINED_WHY_CONVENTIONAL_BRIDGE),
            (Why::NoAcs, op::CONFINED_WHY_NO_ACS),
            (Why::AcsOff, op::CONFINED_WHY_ACS_OFF),
            (Why::Shared, op::CONFINED_WHY_SHARED),
            (Why::Phantom, op::CONFINED_WHY_PHANTOM),
            (Why::NoExtended, op::CONFINED_WHY_NO_EXTENDED),
            (Why::NotExpress, op::CONFINED_WHY_NOT_EXPRESS),
            (Why::NotEndpoint, op::CONFINED_WHY_NOT_ENDPOINT),
            (Why::VirtualFunctions, op::CONFINED_WHY_VIRTUAL_FUNCTIONS),
        ] {
            assert_eq!(why as u64, code);
            let bits = op::confined_not_alone(code, at(2, 3, 1).requester());
            assert_eq!((op::confined_why(bits), pci::Address::from_requester(op::confined_at(bits))), (code, at(2, 3, 1)));
            assert_eq!(bits & (op::CONFINED_DMA | op::CONFINED_INTERRUPTS), 0);
            assert_ne!(why.words(), op::confined_words(0));
        }
    }

    #[test]
    fn a_looping_extended_list_ends() {
        let mut f = function(Some(0), false, None);
        f.space[0x100 / 4] = 0x0001 | 0x100 << 20; // points at itself
        let (mut b, _) = bus(alloc::vec![(at(0, 3, 0), f)]);
        assert_eq!(acs(&mut b, at(0, 3, 0)), Ok(None));
    }

    #[test]
    fn the_mcfg_names_segment_0s_ecam() {
        let mut table = alloc::vec![0u8; 44 + 48];
        let entry = |t: &mut Vec<u8>, n: usize, base: u64, segment: u16, first: u8, last: u8| {
            let at = 44 + 16 * n;
            t[at..at + 8].copy_from_slice(&base.to_le_bytes());
            t[at + 8..at + 10].copy_from_slice(&segment.to_le_bytes());
            t[at + 10] = first;
            t[at + 11] = last;
        };
        entry(&mut table, 0, 0xB000_0000, 0, 0, 0xFF);
        entry(&mut table, 1, 0xC000_0000, 1, 0, 0xFF);
        entry(&mut table, 2, 0xE000_0000, 0, 9, 8);
        let entries = mcfg_segment0(&table);
        assert_eq!(entries, [(0xB000_0000, 0, 0xFF)]);
        assert_eq!(ecam_page(&entries, at(1, 0, 0)), Some(0xB010_0000));
        assert_eq!(ecam_page(&entries, at(2, 3, 1)), Some(0xB020_0000 + (3 << 15) + (1 << 12)));
        assert!(mcfg_segment0(&table[..50]).is_empty());
        // The base is bus 0's, whatever the entry's first bus.
        let mut table = alloc::vec![0u8; 44 + 16];
        entry(&mut table, 0, 0xE000_0000, 0, 0x10, 0x1F);
        let entries = mcfg_segment0(&table);
        assert_eq!(ecam_page(&entries, at(0x10, 0, 0)), Some(0xE100_0000));
        assert_eq!(ecam_page(&entries, at(0x0F, 0, 0)), None);
    }
}
