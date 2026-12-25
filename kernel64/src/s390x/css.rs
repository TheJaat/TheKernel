//! The channel subsystem (K172, k172-3): how s390x reaches its devices,
//! as plain values and functions, tested on the host (arch/s390x/css.rs
//! is the code that runs the instructions).
//!
//! There is no bus to map and no register to read. Each device sits
//! behind a subchannel, numbered from 0; the CPU asks about one
//! (`stsch`, a subchannel-information block), changes it (`msch`: on,
//! its interruption subclass, its parameter), starts a channel program
//! on it (`ssch`, with an operation-request block naming the first
//! channel-command word), and takes its ending status (`tsch`, an
//! interruption-response block), which the subchannel's I/O
//! interruption says is waiting. Every block is big-endian, as the CPU
//! is; these functions write and read bytes, so the host tests see the
//! same layout. The numbers are the Principles of Operation's (chapters
//! 13-16) and QEMU's (hw/s390x/css.c, include/hw/s390x/ioinst.h).

/// A subchannel's id, as the instructions take it in general register 1
/// and the I/O interruption gives it: the "one" bit, subchannel set 0,
/// channel subsystem 0, and the number.
pub const fn subchannel_id(number: u16) -> u32 {
    0x0001_0000 | number as u32
}

/// Whether `id` is a subchannel id of the shape `subchannel_id` makes
/// (the one bit set; subchannel set 0, channel subsystem 0).
pub const fn is_subchannel_id(id: u32) -> bool {
    id & 0xFFFF_0000 == 0x0001_0000
}

/// The subchannel's number, from its id.
pub const fn subchannel_number(id: u32) -> u16 {
    id as u16
}

/// The subchannel-information block, `stsch`'s and `msch`'s: the
/// path-management-control word (28 bytes), the subchannel-status word
/// (12) and 12 more.
pub const SCHIB_SIZE: usize = 52;

/// The path-management-control word's flags (word 1's first half).
pub mod pmcw {
    /// The interruption subclass, bits 2-4.
    pub const ISC_SHIFT: u32 = 11;
    pub const ISC_MASK: u16 = 7 << ISC_SHIFT;
    /// Enabled: the subchannel takes start functions and interrupts.
    pub const ENABLED: u16 = 0x0080;
    /// Multipath mode.
    pub const MULTIPATH: u16 = 0x0004;
    /// The device number is valid: a device is there.
    pub const DEVICE_VALID: u16 = 0x0001;
}

/// What `stsch` said of a subchannel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Schib {
    /// The interruption parameter (for interruptions no start asked for).
    pub parameter: u32,
    pub flags: u16,
    /// The device number (valid if `DEVICE_VALID`).
    pub device: u16,
    /// The paths installed, available and operational.
    pub installed: u8,
    pub available: u8,
    pub operational: u8,
    /// The subchannel's type: 0 is an I/O subchannel.
    pub kind: u8,
}

impl Schib {
    pub fn read(block: &[u8; SCHIB_SIZE]) -> Schib {
        Schib {
            parameter: u32::from_be_bytes([block[0], block[1], block[2], block[3]]),
            flags: u16::from_be_bytes([block[4], block[5]]),
            device: u16::from_be_bytes([block[6], block[7]]),
            installed: block[11],
            available: block[15],
            operational: block[14],
            kind: (block[25] >> 5) & 7,
        }
    }

    /// An I/O subchannel with a device behind it.
    pub fn has_device(&self) -> bool {
        self.kind == 0 && self.flags & pmcw::DEVICE_VALID != 0
    }

    pub fn enabled(&self) -> bool {
        self.flags & pmcw::ENABLED != 0
    }

    pub fn subclass(&self) -> u8 {
        ((self.flags & pmcw::ISC_MASK) >> pmcw::ISC_SHIFT) as u8
    }
}

/// Changes a block `stsch` stored into the one `msch` is to take: the
/// subchannel enabled (or not), in interruption subclass `subclass`,
/// with `parameter`; everything else as it was. Multipath mode off: a
/// virtual device has one path.
pub fn schib_set(block: &mut [u8; SCHIB_SIZE], enabled: bool, subclass: u8, parameter: u32) {
    block[0..4].copy_from_slice(&parameter.to_be_bytes());
    let mut flags = u16::from_be_bytes([block[4], block[5]]);
    flags &= !(pmcw::ISC_MASK | pmcw::ENABLED | pmcw::MULTIPATH);
    flags |= (u16::from(subclass) << pmcw::ISC_SHIFT) & pmcw::ISC_MASK;
    if enabled {
        flags |= pmcw::ENABLED;
    }
    block[4..6].copy_from_slice(&flags.to_be_bytes());
}

/// The operation-request block `ssch` takes: 32 bytes (the last 20 are
/// for the extensions, left 0).
pub const ORB_SIZE: usize = 32;

/// The ORB's control bits (word 1's first half), as QEMU names them
/// (ioinst.h, ORB_CTRL0_MASK_*).
pub mod orb {
    /// Format-1 channel-command words: 31-bit data addresses.
    pub const FORMAT_1: u16 = 0x0080;
    /// Prefetch control: QEMU's channel needs it set
    /// (pc-bios/s390-ccw/cio.c says so).
    pub const PREFETCH: u16 = 0x0040;
    /// 64-bit indirect data addresses (none used: no IDA flag is let
    /// through).
    pub const C64: u16 = 0x0002;
    /// Every path may be used.
    pub const ALL_PATHS: u8 = 0xFF;
}

/// An ORB for a channel program of format-1 words at real address
/// `program` (below 2 GiB, doubleword-aligned), with `parameter` - which
/// the ending interruption gives back.
pub fn orb(parameter: u32, program: u32) -> [u8; ORB_SIZE] {
    let mut block = [0u8; ORB_SIZE];
    block[0..4].copy_from_slice(&parameter.to_be_bytes());
    block[4..6].copy_from_slice(&(orb::FORMAT_1 | orb::PREFETCH | orb::C64).to_be_bytes());
    block[6] = orb::ALL_PATHS;
    block[8..12].copy_from_slice(&program.to_be_bytes());
    block
}

/// A format-1 channel-command word: the command, its flags, the count,
/// the data's real address (31 bits).
pub const CCW_SIZE: usize = 8;

/// A CCW's flags.
pub mod flags {
    /// Chain data, chain command: the next word continues the program.
    pub const CHAIN_DATA: u8 = 0x80;
    pub const CHAIN_COMMAND: u8 = 0x40;
    /// Suppress the incorrect-length indication.
    pub const SLI: u8 = 0x20;
    pub const SKIP: u8 = 0x10;
    /// Program-controlled interruption.
    pub const PCI: u8 = 0x08;
    /// The address is of a list of indirect data addresses.
    pub const IDA: u8 = 0x04;
    pub const SUSPEND: u8 = 0x02;
    pub const MIDA: u8 = 0x01;
}

/// Commands the kernel itself gives.
pub mod command {
    /// Sense ID: the control unit's and the device's types.
    pub const SENSE_ID: u8 = 0xE4;
    /// Transfer in channel: a jump in the channel program.
    pub const TRANSFER: u8 = 0x08;
    /// virtio-ccw's reset (QEMU hw/s390x/virtio-ccw.h, CCW_CMD_VDEV_RESET):
    /// given by the kernel when a virtio device's driver has ended, as
    /// the status register's 0 is for virtio-mmio (virtio-reset-1).
    pub const VIRTIO_RESET: u8 = 0x33;
}

pub fn ccw(command: u8, flags: u8, count: u16, data: u32) -> [u8; CCW_SIZE] {
    let mut word = [0u8; CCW_SIZE];
    word[0] = command;
    word[1] = flags;
    word[2..4].copy_from_slice(&count.to_be_bytes());
    word[4..8].copy_from_slice(&data.to_be_bytes());
    word
}

/// What is wrong with a command a driver asked for, if anything.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// 0, a transfer in channel (a jump the kernel would have to follow),
    /// or a command with no direction.
    Command,
    /// A flag other than SLI: chaining (the kernel starts one command),
    /// indirect addressing (a list of addresses it has not checked),
    /// suspend, a program-controlled interruption.
    Flags,
    /// No data: a channel command moves at least one byte here (none
    /// of virtio-ccw's moves none).
    Count,
}

/// Which way a command's data goes: true if the device stores into
/// memory (read, read backward, sense), false if it fetches from it
/// (write, control). The low bits say (PoP, "Command Code"): xx10 read,
/// xx01 write, xx11 control, 0100 sense, 1100 read backward, 1000
/// transfer in channel.
pub fn command_stores(command: u8) -> Result<bool, Refused> {
    match command & 0x0F {
        0x0 | 0x8 => Err(Refused::Command),
        0x4 | 0xC => Ok(true),
        low => match low & 3 {
            2 => Ok(true),
            1 | 3 => Ok(false),
            _ => Err(Refused::Command),
        },
    }
}

/// Checks a driver's command: (whether the device stores into memory),
/// or why not. Only SLI may be set (`abi::device::CHANNEL_SLI`).
pub fn check_command(command: u8, flag_bits: u8, count: u16) -> Result<bool, Refused> {
    let stores = command_stores(command)?;
    if flag_bits & !flags::SLI != 0 {
        return Err(Refused::Flags);
    }
    if count == 0 {
        return Err(Refused::Count);
    }
    Ok(stores)
}

/// Where `count` bytes at `offset` in an object of these frames are, as
/// one real address - or None if they leave the object, cross into a
/// frame not right after the one before, or reach above 2 GiB (a
/// format-1 word's address is 31 bits).
pub fn data_address(frames: &[u64], page: u64, offset: u32, count: u16) -> Option<u32> {
    let (offset, count) = (u64::from(offset), u64::from(count));
    let end = offset.checked_add(count)?;
    if count == 0 || end > frames.len() as u64 * page {
        return None;
    }
    let first = (offset / page) as usize;
    let last = ((end - 1) / page) as usize;
    for n in first..last {
        if frames[n + 1] != frames[n] + page {
            return None;
        }
    }
    let start = frames[first] + offset % page;
    if start + count > 1 << 31 {
        return None;
    }
    Some(start as u32)
}

/// The interruption-response block `tsch` stores: the subchannel-status
/// word (12 bytes), the extended status (20), the extended control (32)
/// and the extended measurement (32).
pub const IRB_SIZE: usize = 96;

/// The subchannel-status word's controls.
pub mod scsw {
    /// Function control (bits 17-19): which functions are under way.
    pub const START: u8 = 4;
    pub const HALT: u8 = 2;
    pub const CLEAR: u8 = 1;
    /// Status control (bits 27-31).
    pub const ALERT: u8 = 0x10;
    pub const INTERMEDIATE: u8 = 0x08;
    pub const PRIMARY: u8 = 0x04;
    pub const SECONDARY: u8 = 0x02;
    pub const PENDING: u8 = 0x01;
}

/// The device status's bits.
pub mod device_status {
    pub const ATTENTION: u8 = 0x80;
    pub const CHANNEL_END: u8 = 0x08;
    pub const DEVICE_END: u8 = 0x04;
    pub const UNIT_CHECK: u8 = 0x02;
    pub const UNIT_EXCEPTION: u8 = 0x01;
}

/// The status word of an IRB, read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status {
    /// Function control (`scsw::START`...).
    pub functions: u8,
    /// Status control (`scsw::PRIMARY`...).
    pub control: u8,
    /// Where the channel program stopped.
    pub program: u32,
    pub device: u8,
    pub subchannel: u8,
    /// The count left of the last command's.
    pub residual: u16,
}

impl Status {
    pub fn read(irb: &[u8]) -> Status {
        let word = |n: usize| u32::from_be_bytes([irb[4 * n], irb[4 * n + 1], irb[4 * n + 2], irb[4 * n + 3]]);
        let (first, second, third) = (word(0), word(1), word(2));
        Status {
            functions: ((first >> 12) & 7) as u8,
            control: (first & 0x1F) as u8,
            program: second,
            device: (third >> 24) as u8,
            subchannel: (third >> 16) as u8,
            residual: third as u16,
        }
    }

    /// The end of a start function the kernel asked for: its primary
    /// status (or an alert), not an intermediate one. Anything else
    /// pending - status no start asked for, as virtio-ccw's queue
    /// notifications are - is unsolicited.
    pub fn ends_start(&self) -> bool {
        self.functions & scsw::START != 0 && self.control & scsw::PENDING != 0 && self.control & (scsw::PRIMARY | scsw::ALERT) != 0
    }

    /// As abi::device::CHANNEL_STATUS gives it.
    pub fn answer(&self) -> u64 {
        u64::from(self.device) << 24 | u64::from(self.subchannel) << 16 | u64::from(self.residual)
    }
}

/// What Sense ID answered: the control unit's type and model, and the
/// device's. 0x3832 is virtio-ccw's control unit, its model the virtio
/// device kind (QEMU hw/s390x/virtio-ccw.c, VIRTIO_CCW_CU_TYPE).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct SenseId {
    pub unit_type: u16,
    pub unit_model: u8,
    pub device_type: u16,
    pub device_model: u8,
}

/// Sense ID's data: at least 7 bytes.
pub const SENSE_ID_SIZE: usize = 7;

/// virtio-ccw's control-unit type.
pub const VIRTIO_UNIT: u16 = 0x3832;

impl SenseId {
    /// The answer, if it is one: its first byte is 0xFF.
    pub fn read(data: &[u8]) -> Option<SenseId> {
        if data.len() < SENSE_ID_SIZE || data[0] != 0xFF {
            return None;
        }
        Some(SenseId {
            unit_type: u16::from_be_bytes([data[1], data[2]]),
            unit_model: data[3],
            device_type: u16::from_be_bytes([data[4], data[5]]),
            device_model: data[6],
        })
    }

    /// The virtio device kind, if it is a virtio device.
    pub fn virtio(&self) -> Option<u32> {
        (self.unit_type == VIRTIO_UNIT).then_some(u32::from(self.unit_model))
    }
}

/// DIAG 0x500's function for virtio-ccw's notification (Linux's
/// KVM_S390_VIRTIO_CCW_NOTIFY; QEMU hw/s390x/s390-hypercall.h).
pub const DIAG_VIRTIO_NOTIFY: u64 = 3;

/// The I/O interruption subclass the kernel puts every subchannel in.
pub const SUBCLASS: u8 = 3;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_subchannel_id_has_the_one_bit() {
        assert_eq!(subchannel_id(0), 0x0001_0000);
        assert_eq!(subchannel_id(0x1234), 0x0001_1234);
        assert!(is_subchannel_id(subchannel_id(7)));
        assert!(!is_subchannel_id(0x0000_0007), "no one bit");
        assert!(!is_subchannel_id(0x0003_0007), "subchannel set 1");
        assert_eq!(subchannel_number(subchannel_id(0xBEEF)), 0xBEEF);
    }

    /// A block as QEMU's `stsch` stores it for a virtio device at device
    /// number 0x0000 (css.c, `css_do_stsch`): one path, not enabled.
    fn qemu_schib() -> [u8; SCHIB_SIZE] {
        let mut block = [0u8; SCHIB_SIZE];
        block[4..6].copy_from_slice(&(pmcw::DEVICE_VALID).to_be_bytes());
        block[6..8].copy_from_slice(&0x0002u16.to_be_bytes());
        block[8] = 0x80; // lpm
        block[11] = 0x80; // pim
        block[14] = 0x80; // pom
        block[15] = 0x80; // pam
        block[16] = 0; // chpid 0
        block
    }

    #[test]
    fn a_schib_is_read_where_the_pmcw_has_it() {
        let schib = Schib::read(&qemu_schib());
        assert!(schib.has_device());
        assert!(!schib.enabled());
        assert_eq!(schib.device, 2);
        assert_eq!((schib.installed, schib.available, schib.operational), (0x80, 0x80, 0x80));
        let mut message = qemu_schib();
        message[25] = 1 << 5; // a message subchannel
        assert!(!Schib::read(&message).has_device(), "only an I/O subchannel is a device's");
        let mut empty = qemu_schib();
        empty[5] = 0;
        assert!(!Schib::read(&empty).has_device(), "no device number, no device");
    }

    #[test]
    fn enabling_sets_only_the_enable_bit_the_subclass_and_the_parameter() {
        let mut block = qemu_schib();
        block[5] |= pmcw::MULTIPATH as u8;
        schib_set(&mut block, true, 3, 0xCAFE_0001);
        let schib = Schib::read(&block);
        assert!(schib.enabled() && schib.has_device());
        assert_eq!(schib.subclass(), 3);
        assert_eq!(schib.parameter, 0xCAFE_0001);
        assert_eq!(schib.flags & pmcw::MULTIPATH, 0);
        // The ISC is bits 2-4 of the word: 3 is 0x18 in its first byte.
        assert_eq!(block[4], 0x18);
        assert_eq!(block[5], 0x81);
        assert_eq!(block[6..], qemu_schib()[6..], "the rest as stsch stored it");
        schib_set(&mut block, false, 7, 0);
        assert!(!Schib::read(&block).enabled());
        assert_eq!(Schib::read(&block).subclass(), 7);
    }

    #[test]
    fn an_orb_names_format_1_words_and_every_path() {
        let block = orb(0x1234_5678, 0x0010_2000);
        assert_eq!(block[..4], [0x12, 0x34, 0x56, 0x78]);
        // QEMU's ORB_CTRL0_MASK_FMT | PFCH | C64, and none of its invalid bits (0x0004).
        assert_eq!(u16::from_be_bytes([block[4], block[5]]), 0x00C2);
        assert_eq!(block[6], 0xFF);
        assert_eq!(block[7], 0, "no ORB extension, no MIDAWs");
        assert_eq!(block[8..12], [0x00, 0x10, 0x20, 0x00]);
        assert!(block[12..].iter().all(|&b| b == 0));
    }

    #[test]
    fn a_ccw_is_command_flags_count_address() {
        assert_eq!(ccw(0xE4, flags::SLI, 7, 0x0012_3458), [0xE4, 0x20, 0x00, 0x07, 0x00, 0x12, 0x34, 0x58]);
    }

    #[test]
    fn a_commands_direction_is_in_its_low_bits() {
        assert_eq!(command_stores(command::SENSE_ID), Ok(true), "sense ID: 0xE4, a sense");
        // virtio-ccw's (hw/s390x/virtio-ccw.h).
        assert_eq!(command_stores(0x12), Ok(true), "READ_FEAT");
        assert_eq!(command_stores(0x11), Ok(false), "WRITE_FEAT");
        assert_eq!(command_stores(0x22), Ok(true), "READ_CONF");
        assert_eq!(command_stores(0x13), Ok(false), "SET_VQ");
        assert_eq!(command_stores(0x31), Ok(false), "WRITE_STATUS");
        assert_eq!(command_stores(0x32), Ok(true), "READ_VQ_CONF");
        assert_eq!(command_stores(0x33), Ok(false), "VDEV_RESET: control");
        assert_eq!(command_stores(0x43), Ok(false), "SET_IND: control");
        assert_eq!(command_stores(0x72), Ok(true), "READ_STATUS");
        assert_eq!(command_stores(0x83), Ok(false), "SET_VIRTIO_REV: control");
        assert_eq!(command_stores(0x0C), Ok(true), "read backward");
        assert_eq!(command_stores(command::TRANSFER), Err(Refused::Command));
        assert_eq!(command_stores(0x18), Err(Refused::Command), "a TIC with high bits too");
        assert_eq!(command_stores(0x00), Err(Refused::Command));
    }

    #[test]
    fn a_driver_may_set_sli_and_nothing_else() {
        assert_eq!(check_command(0x22, flags::SLI, 8), Ok(true));
        assert_eq!(check_command(0x31, 0, 1), Ok(false));
        for flag in [flags::CHAIN_DATA, flags::CHAIN_COMMAND, flags::SKIP, flags::PCI, flags::IDA, flags::SUSPEND, flags::MIDA] {
            assert_eq!(check_command(0x22, flag | flags::SLI, 8), Err(Refused::Flags), "{flag:#x}");
        }
        assert_eq!(check_command(0x22, 0, 0), Err(Refused::Count));
        assert_eq!(check_command(0x08, 0, 8), Err(Refused::Command));
    }

    #[test]
    fn data_must_stay_in_the_object_and_its_frames_in_a_row() {
        const PAGE: u64 = 4096;
        let frames = [0x10_0000, 0x10_1000, 0x20_0000];
        assert_eq!(data_address(&frames, PAGE, 0x10, 8), Some(0x10_0010));
        // Across the first two frames, which are side by side.
        assert_eq!(data_address(&frames, PAGE, 0xFF8, 16), Some(0x10_0FF8));
        // Across the second and third, which are not.
        assert_eq!(data_address(&frames, PAGE, 0x1FF8, 16), None);
        // Wholly in the third.
        assert_eq!(data_address(&frames, PAGE, 0x2000, 4096), Some(0x20_0000));
        // Past the end, by one byte.
        assert_eq!(data_address(&frames, PAGE, 0x2001, 4096), None);
        assert_eq!(data_address(&frames, PAGE, 0x3000, 1), None);
        assert_eq!(data_address(&frames, PAGE, u32::MAX, u16::MAX), None);
        assert_eq!(data_address(&frames, PAGE, 0, 0), None);
        // Above 2 GiB: a format-1 word cannot name it - not even a byte
        // of it, in a frame that follows on.
        let high = [0x7FFF_F000, 0x8000_0000];
        assert_eq!(data_address(&high, PAGE, 0xFF0, 16), Some(0x7FFF_FFF0));
        assert_eq!(data_address(&high, PAGE, 0xFF1, 16), None);
        assert_eq!(data_address(&high, PAGE, 0x1000, 8), None);
        assert_eq!(data_address(&[0x8000_0000], PAGE, 0, 8), None);
        assert_eq!(data_address(&[0x1_0000_0000], PAGE, 0, 8), None);
    }

    /// An IRB as QEMU stores it for a command that ended cleanly with 3
    /// bytes not moved (css.c: `SCSW_FCTL_START_FUNC`, `SCSW_STCTL_PRIMARY
    /// | SECONDARY | STATUS_PEND`, CE|DE).
    fn ended(device: u8, subchannel: u8, residual: u16) -> [u8; IRB_SIZE] {
        let mut irb = [0u8; IRB_SIZE];
        let first: u32 = 0x0040_0000 | 0x4000 | 0x07;
        irb[0..4].copy_from_slice(&first.to_be_bytes());
        irb[4..8].copy_from_slice(&0x0010_2008u32.to_be_bytes());
        irb[8] = device;
        irb[9] = subchannel;
        irb[10..12].copy_from_slice(&residual.to_be_bytes());
        irb
    }

    #[test]
    fn an_irb_says_which_function_ended_and_how() {
        let status = Status::read(&ended(0x0C, 0, 3));
        assert_eq!(status.functions, scsw::START);
        assert_eq!(status.control, scsw::PRIMARY | scsw::SECONDARY | scsw::PENDING);
        assert_eq!(status.program, 0x0010_2008);
        assert_eq!((status.device, status.subchannel, status.residual), (0x0C, 0, 3));
        assert!(status.ends_start());
        assert_eq!(status.answer(), 0x0C00_0003);
        // A unit check: the start ended, with an alert.
        let mut irb = ended(0x0E, 0, 0);
        irb[3] = scsw::ALERT | scsw::PRIMARY | scsw::SECONDARY | scsw::PENDING;
        assert!(Status::read(&irb).ends_start());
    }

    #[test]
    fn status_no_start_asked_for_is_not_a_starts_end() {
        // virtio-ccw's queue notification (css_conditional_io_interrupt):
        // status pending (and alert), no function.
        let mut irb = [0u8; IRB_SIZE];
        irb[3] = scsw::ALERT | scsw::PENDING;
        assert!(!Status::read(&irb).ends_start());
        // An intermediate status of a start still running.
        let mut irb = ended(0, 0x80, 0);
        irb[3] = scsw::INTERMEDIATE | scsw::PENDING;
        assert!(!Status::read(&irb).ends_start());
        // Nothing pending.
        let mut irb = ended(0x0C, 0, 0);
        irb[3] = scsw::PRIMARY;
        assert!(!Status::read(&irb).ends_start());
    }

    #[test]
    fn the_answer_is_what_abi_reads_back() {
        let status = Status::read(&ended(0x0C, 0x40, 0x1234));
        assert_eq!(abi::device::channel_status_of(status.answer()), (0x0C, 0x40, 0x1234));
        assert!(!abi::device::channel_ok(status.answer()), "incorrect length");
        assert!(abi::device::channel_ok(Status::read(&ended(0x0C, 0, 0)).answer()));
        assert!(!abi::device::channel_ok(Status::read(&ended(0x0E, 0, 0)).answer()), "unit check");
        assert!(!abi::device::channel_ok(Status::read(&ended(0x08, 0, 0)).answer()), "no device end");
    }

    #[test]
    fn sense_id_names_virtio_by_its_control_unit() {
        // QEMU's virtio-blk-ccw: control unit 0x3832, model 2 (a block
        // device); device type 0, as virtio-ccw.c sets it.
        let answer = [0xFF, 0x38, 0x32, 0x02, 0x00, 0x00, 0x00, 0x40];
        let id = SenseId::read(&answer).unwrap();
        assert_eq!(id, SenseId { unit_type: 0x3832, unit_model: 2, device_type: 0, device_model: 0 });
        assert_eq!(id.virtio(), Some(2));
        let dasd = [0xFF, 0x39, 0x90, 0xE9, 0x33, 0x90, 0x0C];
        assert_eq!(SenseId::read(&dasd).unwrap().virtio(), None);
        assert_eq!(SenseId::read(&answer[..6]), None, "too short");
        assert_eq!(SenseId::read(&[0u8; 7]), None, "no 0xFF");
    }

    #[test]
    fn a_channel_start_word_round_trips() {
        let word = abi::device::channel_start(0x22, abi::device::CHANNEL_SLI, 0x1234, 0x8C00);
        assert_eq!(abi::device::channel_start_of(word), (0x22, 0x20, 0x1234, 0x8C00));
        assert_eq!(abi::device::CHANNEL_SLI, flags::SLI);
    }
}
