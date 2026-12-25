//! ACPI's TPM2 table (tpmd-1, K182): whether the machine has a TPM 2.0,
//! and how it is reached - so that its registers can be handed to its
//! driver, `tpmd`, and nothing else.
//!
//! The table (TCG ACPI Specification, 8.3) gives, after ACPI's 36-byte
//! header: the platform class (2 bytes), 2 reserved, the address of the
//! CRB control area (8), and the start method (4), then parameters of
//! that method. Start method 6 is the FIFO interface (TIS, PTP 5.5),
//! whose registers on a PC are at 0xFED40000, 0x5000 bytes - five
//! localities of a page; the control area field is then 0, or an address
//! inside that range. 7 is the CRB interface (tpm-crb-1: Intel's PTT,
//! QEMU's tpm-crb), whose control area the PTP puts 0x40 bytes into the
//! locality's page: on a PC 0xFED40040, and that is the only control
//! area taken - the page handed out is locality 0's either way, and the
//! buffers the control area names are the driver's to check against it
//! (tpm2::crb), not this table's to say. 2 and 8 need an ACPI method
//! (`_DSM`) called to start each command, which nothing here can call
//! yet (AMD's fTPM is 2, its control area in reserved memory), and the
//! others (ARM's SMC, ...) are not driven here.
//!
//! A firmware table must not be able to give a driver another page - the
//! APIC's, the HPET's, RAM: whatever the table says, the only range ever
//! handed out is the PC's TIS range, and a table that names an address
//! outside it is refused (MaK-WSL's 302).

/// Where the PC's TPM registers are, and how many bytes: five
/// localities of a page each. A table's address is checked against the
/// whole range.
pub const TIS_BASE: u64 = 0xFED4_0000;
pub const TIS_SIZE: u64 = 0x5000;
/// What is handed out: locality 0's page alone (MaK-WSL's 305). The
/// driver uses locality 0 only; localities 1 to 3 are for dynamic
/// launch and trusted code - on real TPMs some PCRs are extended or
/// reset only from them - so a driver that never uses them cannot ask
/// for them.
pub const LOCALITY0_SIZE: u64 = 0x1000;

/// The start methods (TCG ACPI Specification, table 8).
pub const START_ACPI: u32 = 2;
pub const START_TIS: u32 = 6;
pub const START_CRB: u32 = 7;
pub const START_CRB_ACPI: u32 = 8;

/// A TPM 2.0 this kernel hands to a driver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tpm2 {
    /// The FIFO interface: its registers - locality 0's page.
    Tis { base: u64, size: u64 },
    /// The CRB interface (start method 7): locality 0's page, its
    /// control area at `control` (base + 0x40) and its buffers in it.
    Crb { base: u64, size: u64, control: u64 },
}

/// Where the PTP puts the CRB control area: 0x40 into the locality's
/// page.
pub const CRB_CONTROL: u64 = TIS_BASE + 0x40;

/// Why a table is not taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// Not a TPM2 table, or shorter than its fixed part.
    NotTpm2,
    /// A start method that needs an ACPI method called (2: ACPI, 8:
    /// CRB with ACPI start): not driven yet.
    AcpiStart(u32),
    /// CRB, its control area not where the PTP puts it on a PC.
    CrbAddress(u64),
    /// Another start method.
    StartMethod(u32),
    /// FIFO, at an address that is not the PC's TPM range.
    Address(u64),
}

impl core::fmt::Display for Refused {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Refused::NotTpm2 => write!(f, "not a TPM2 table"),
            Refused::AcpiStart(method) => write!(f, "start method {method}, which needs ACPI's _DSM to start each command (not driven yet)"),
            Refused::CrbAddress(address) => write!(f, "the CRB interface with its control area at {address:#x}, not {CRB_CONTROL:#x}: refused"),
            Refused::StartMethod(method) => write!(f, "start method {method}, not one driven here"),
            Refused::Address(address) => write!(f, "the FIFO interface at {address:#x}, outside {TIS_BASE:#x}-{:#x}: refused", TIS_BASE + TIS_SIZE - 1),
        }
    }
}

/// The TPM a TPM2 table describes (`table`: all of it, header first).
pub fn parse(table: &[u8]) -> Result<Tpm2, Refused> {
    if table.len() < 52 || &table[..4] != b"TPM2" {
        return Err(Refused::NotTpm2);
    }
    let control = u64::from_le_bytes(table[40..48].try_into().unwrap_or([0; 8]));
    let method = u32::from_le_bytes(table[48..52].try_into().unwrap_or([0; 4]));
    match method {
        START_TIS if control == 0 || (TIS_BASE..TIS_BASE + TIS_SIZE).contains(&control) => Ok(Tpm2::Tis { base: TIS_BASE, size: LOCALITY0_SIZE }),
        START_TIS => Err(Refused::Address(control)),
        START_CRB if control == CRB_CONTROL => Ok(Tpm2::Crb { base: TIS_BASE, size: LOCALITY0_SIZE, control }),
        START_CRB => Err(Refused::CrbAddress(control)),
        START_ACPI | START_CRB_ACPI => Err(Refused::AcpiStart(method)),
        other => Err(Refused::StartMethod(other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(control: u64, method: u32) -> [u8; 64] {
        let mut t = [0u8; 64];
        t[..4].copy_from_slice(b"TPM2");
        t[4..8].copy_from_slice(&64u32.to_le_bytes());
        t[40..48].copy_from_slice(&control.to_le_bytes());
        t[48..52].copy_from_slice(&method.to_le_bytes());
        t
    }

    #[test]
    fn the_fifo_interface_is_the_pcs_range_only() {
        let tis = Ok(Tpm2::Tis { base: TIS_BASE, size: LOCALITY0_SIZE });
        // QEMU's tpm-tis: control area 0.
        assert_eq!(parse(&table(0, START_TIS)), tis);
        assert_eq!(parse(&table(TIS_BASE, START_TIS)), tis);
        assert_eq!(parse(&table(TIS_BASE + 0x4FFF, START_TIS)), tis);
        // Anything else - the APIC's page, the HPET's, past the range,
        // RAM - is refused, never handed out.
        for bad in [0xFEE0_0000, 0xFED0_0000, TIS_BASE + TIS_SIZE, TIS_BASE - 1, 0x1000] {
            assert_eq!(parse(&table(bad, START_TIS)), Err(Refused::Address(bad)));
        }
    }

    fn hex(text: &str) -> alloc::vec::Vec<u8> {
        (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap()).collect()
    }

    /// QEMU 10.2's TPM2 tables, as SeaBIOS installed them (a 76-byte
    /// revision 4 table, the log area after the start method's 12 bytes):
    /// with `-device tpm-crb` (q35 and pc give the same) and with
    /// `-device tpm-tis`. Dumped from the guest's memory (tpm-crb-1).
    const QEMU_CRB: &str = "54504d324c0000000402424f434853204258504320202020010000004258504301000000000000004000d4fe0000000007000000000000000000000000000000000001000000ff0700000000";
    const QEMU_TIS: &str = "54504d324c0000000415424f43485320425850432020202001000000425850430100000000000000000000000000000006000000000000000000000000000000000001000000ff0700000000";

    #[test]
    fn qemus_tables_are_taken() {
        let crb = Ok(Tpm2::Crb { base: TIS_BASE, size: LOCALITY0_SIZE, control: 0xFED4_0040 });
        assert_eq!(parse(&hex(QEMU_CRB)), crb);
        assert_eq!(parse(&hex(QEMU_TIS)), Ok(Tpm2::Tis { base: TIS_BASE, size: LOCALITY0_SIZE }));
    }

    #[test]
    fn crb_is_taken_where_the_ptp_puts_it_only() {
        // Intel's PTT, as the PTP lays it out: start method 7, the
        // control area 0x40 into locality 0's page.
        assert_eq!(parse(&table(0xFED4_0040, START_CRB)), Ok(Tpm2::Crb { base: TIS_BASE, size: LOCALITY0_SIZE, control: CRB_CONTROL }));
        // Anywhere else - another locality's page, the page itself, RAM,
        // the APIC's - refused.
        for bad in [0, TIS_BASE, 0xFED4_1040, 0xFED4_0080, 0xFEE0_0000, 0xBFF5_A000] {
            assert_eq!(parse(&table(bad, START_CRB)), Err(Refused::CrbAddress(bad)));
        }
        // AMD's fTPM, as its table lays it out: start method 2 (ACPI),
        // the control area in memory the firmware reserved - a _DSM to
        // call, not driven yet. And CRB with ACPI start (8).
        assert_eq!(parse(&table(0xBFF5_A000, START_ACPI)), Err(Refused::AcpiStart(2)));
        assert_eq!(parse(&table(0xFED4_0040, START_CRB_ACPI)), Err(Refused::AcpiStart(8)));
    }

    #[test]
    fn other_interfaces_and_short_tables_are_refused() {
        assert_eq!(parse(&table(0, 11)), Err(Refused::StartMethod(11)));
        assert_eq!(parse(&hex(QEMU_CRB)[..51]), Err(Refused::NotTpm2));
        assert_eq!(parse(&table(0, START_TIS)[..51]), Err(Refused::NotTpm2));
        let mut other = table(0, START_TIS);
        other[..4].copy_from_slice(b"TCPA");
        assert_eq!(parse(&other), Err(Refused::NotTpm2));
    }
}
