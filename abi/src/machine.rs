//! What the machine is (K227): the text the kernel's `machine_info`
//! call answers with, and how to read it - shared by the kernel, which
//! writes it, and the programs that show it (`sysinfo`, `lsdev`, the
//! settings window's About page).
//!
//! One `key=value` line each; a key may come more than once (`cache`,
//! `pci`). Text, not a structure: a later kernel can say more without a
//! new call, and an older program skips the keys it does not know.
//!
//!   arch                     x86_64 or aarch64
//!   loader                   the loader's name, as it gave it
//!   cpu.count                CPUs running programs
//!   cpu.vendor, cpu.brand    x86: CPUID's vendor and brand strings
//!   cpu.family, cpu.model, cpu.stepping   x86: CPUID leaf 1, as Intel and AMD count them
//!   cpu.threads_per_core     x86: CPUID's topology (1 if it says none)
//!   cpu.max_mhz              x86: SMBIOS's processor (type 4), its fastest speed
//!   cpu.socket_name          x86: SMBIOS's name for the processor's socket
//!   cpu.midr, cpu.implementer, cpu.part, cpu.revision   AArch64: MIDR_EL1
//!   cache                    "L1 data 32 KiB" - one line each
//!   machine.maker, machine.product        SMBIOS's system (type 1)
//!   board.vendor, board.name              SMBIOS's baseboard (type 2):
//!                            Linux's board_vendor and board_name, the
//!                            names drivers key machine quirks by
//!   machine.model, machine.compatible     the device tree's root
//!   firmware.vendor, firmware.version, firmware.date   SMBIOS's type 0
//!   smbios                   the table's version, "3.0"
//!   pci                      "00:1f.2 8086:2922 01.06.01 ahci 14": address,
//!                            vendor:device, class.subclass.interface, the
//!                            program driving it and its id ("- 0": none)

/// What a program gives room for at first; the kernel says how much it
/// needs if that is not enough.
pub const MACHINE_INFO_MAX: usize = 8 * 1024;

/// Every value of `key` in `text`, in order.
pub fn values<'a>(text: &'a str, key: &'a str) -> impl Iterator<Item = &'a str> + 'a {
    text.lines().filter_map(move |line| line.split_once('=').filter(|(k, _)| *k == key).map(|(_, v)| v))
}

/// One PCI function, from a `pci=` line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PciFunction<'a> {
    /// "00:1f.2"
    pub address: &'a str,
    pub vendor: u16,
    pub device: u16,
    pub class: u8,
    pub subclass: u8,
    pub interface: u8,
    /// The program that drives it, and its process id; None if no
    /// program has asked for it, or the one that did has ended.
    pub driver: Option<(&'a str, u64)>,
}

/// "00:1f.2 8086:2922 01.06.01 ahci 14", or "... - 0" with no driver.
pub fn parse_pci(value: &str) -> Option<PciFunction<'_>> {
    let mut words = value.split(' ');
    let address = words.next()?;
    let (vendor, device) = words.next()?.split_once(':')?;
    let mut class = words.next()?.split('.');
    let mut byte = || u8::from_str_radix(class.next()?, 16).ok();
    let (class, subclass, interface) = (byte()?, byte()?, byte()?);
    let driver = words.next()?;
    let pid: u64 = words.next()?.parse().ok()?;
    Some(PciFunction {
        address,
        vendor: u16::from_str_radix(vendor, 16).ok()?,
        device: u16::from_str_radix(device, 16).ok()?,
        class,
        subclass,
        interface,
        driver: (driver != "-").then_some((driver, pid)),
    })
}

/// A vendor's name, for the ones a PC or QEMU commonly has.
pub fn vendor_name(vendor: u16) -> &'static str {
    match vendor {
        0x8086 => "Intel",
        0x1022 => "AMD",
        0x1002 => "AMD (ATI)",
        0x10DE => "NVIDIA",
        0x10EC => "Realtek",
        0x14E4 => "Broadcom",
        0x1AF4 => "virtio (Red Hat)",
        0x1B36 => "QEMU (Red Hat)",
        0x1234 => "QEMU",
        0x15AD => "VMware",
        0x80EE => "VirtualBox",
        0x144D => "Samsung",
        0x1B21 => "ASMedia",
        _ => "",
    }
}

/// What a PCI class says a function is.
pub fn class_name(class: u8, subclass: u8, interface: u8) -> &'static str {
    match (class, subclass, interface) {
        (0x01, 0x01, _) => "IDE disk controller",
        (0x01, 0x06, _) => "SATA disk controller (AHCI)",
        (0x01, 0x08, _) => "NVMe disk controller",
        (0x01, _, _) => "disk controller",
        (0x02, 0x00, _) => "Ethernet card",
        (0x02, 0x80, _) => "network card",
        (0x02, _, _) => "network card",
        (0x03, _, _) => "display",
        (0x04, 0x01, _) => "audio",
        (0x04, 0x03, _) => "audio (HD Audio)",
        (0x04, _, _) => "multimedia",
        (0x05, _, _) => "memory controller",
        (0x06, 0x00, _) => "host bridge",
        (0x06, 0x01, _) => "ISA bridge",
        (0x06, 0x04, _) => "PCI bridge",
        (0x06, _, _) => "bridge",
        (0x07, _, _) => "serial controller",
        (0x08, _, _) => "system device",
        (0x09, _, _) => "input controller",
        (0x0C, 0x03, 0x30) => "USB controller (xHCI)",
        (0x0C, 0x03, 0x20) => "USB controller (EHCI)",
        (0x0C, 0x03, _) => "USB controller",
        (0x0C, 0x05, _) => "SMBus",
        (0x0C, _, _) => "bus controller",
        (0x0D, _, _) => "wireless controller",
        (0xFF, _, _) => "unassigned class",
        _ => "other",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "arch=x86_64\ncache=L1 data 32 KiB\ncache=L2 1024 KiB\npci=00:00.0 8086:1237 06.00.00 - 0\npci=00:03.0 8086:100e 02.00.00 e1000 21\npci=bad\n";

    #[test]
    fn reads_the_lines() {
        assert_eq!(values(SAMPLE, "arch").next(), Some("x86_64"));
        assert_eq!(values(SAMPLE, "nothing").next(), None);
        assert_eq!(values(SAMPLE, "cache").count(), 2);
        let pci: [Option<PciFunction>; 3] = {
            let mut all = values(SAMPLE, "pci").map(parse_pci);
            [all.next().unwrap(), all.next().unwrap(), all.next().unwrap()]
        };
        let host = pci[0].unwrap();
        assert_eq!((host.address, host.vendor, host.device, host.class, host.driver), ("00:00.0", 0x8086, 0x1237, 6, None));
        let card = pci[1].unwrap();
        assert_eq!(card.driver, Some(("e1000", 21)));
        assert_eq!(class_name(card.class, card.subclass, card.interface), "Ethernet card");
        assert_eq!(vendor_name(card.vendor), "Intel");
        assert_eq!(pci[2], None);
    }

    #[test]
    fn a_line_cut_anywhere_is_refused_not_misread() {
        let line = "00:03.0 8086:100e 02.00.00 e1000 21";
        // Every cut before the process id's last digit leaves a field
        // missing or empty.
        for cut in 0..line.len() - 1 {
            assert_eq!(parse_pci(&line[..cut]).map(|f| f.driver), None, "cut at {cut}");
        }
    }
}
