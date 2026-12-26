//! The TaajBoot protocol - the kernel's side of it.
//!
//! The canonical definition is `bootloader/headers/boot/taajboot.h`.
//! This mirrors it with `#[repr(C)]`, which tells Rust to lay the fields
//! out exactly as C would, in the order written. The compile-time checks
//! at the bottom make any drift between the two a build failure rather
//! than a kernel that reads the wrong field.

use core::ffi::CStr;
use core::fmt;

use crate::memory::addr::{phys_to_virt, PhysAddr};

/// The boot info's addresses are physical; this is where the kernel can
/// read them right now (identity map at first, the direct map later).
fn reach<T>(address: u64) -> *const T {
    phys_to_virt(PhysAddr::new(address)).as_ptr()
}

pub const MAGIC: u64 = 0x544F_4F42_4A41_4154; // "TAAJBOOT"
pub const VERSION: u32 = 1;

/// The boot disk's identity (`BootInfo::boot_disk`): the MBR's disk
/// signature (4 bytes) or GPT's disk GUID (16).
pub const BOOT_DISK_MBR: u32 = 1;
pub const BOOT_DISK_GPT: u32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BootDisk {
    pub kind: u8,
    pub length: u8,
    pub id: [u8; 16],
}

impl BootDisk {
    /// From its `abi::BOOT_DISK_SIZE` bytes - kind, length, the 16 bytes
    /// - as the AArch64 loader puts them in `/chosen`'s `taaj,boot-disk`
    /// (and the kernel hands them to init). None if they are not one: the
    /// wrong size, a kind and length that disagree, or all zero.
    pub fn from_bytes(bytes: &[u8]) -> Option<BootDisk> {
        let &[kind, length, ref id @ ..] = bytes else { return None };
        let id: [u8; 16] = id.try_into().ok()?;
        Self::new(u32::from(kind), u32::from(length), id)
    }

    /// One read from the TaajBoot info or the device tree, checked the
    /// same way: an MBR signature is 4 bytes, a GPT GUID 16; past them,
    /// zero; not all zero.
    fn new(kind: u32, length: u32, id: [u8; 16]) -> Option<BootDisk> {
        let length = match kind {
            BOOT_DISK_MBR if length == 4 => 4,
            BOOT_DISK_GPT if length == 16 => 16,
            _ => return None,
        };
        let used = id[..length] != [0; 16][..length];
        let rest_zero = id[length..].iter().all(|&byte| byte == 0);
        (used && rest_zero).then_some(BootDisk { kind: kind as u8, length: length as u8, id })
    }

    /// As the kernel hands it to init: kind, length, the 16 bytes.
    pub fn to_bytes(&self) -> [u8; abi::BOOT_DISK_SIZE] {
        let mut bytes = [0u8; abi::BOOT_DISK_SIZE];
        bytes[0] = self.kind;
        bytes[1] = self.length;
        bytes[2..].copy_from_slice(&self.id);
        bytes
    }
}

/// The boot record the kernel hands init ("bootdisk", `abi::BOOT_RECORD_SIZE`
/// bytes): the disk's identity (all zero: not known), then the TaajFS
/// volume id's length (16, or 0) and the id (usb-volid-1). None when
/// neither is known: nothing is sent.
pub fn boot_record(disk: Option<BootDisk>, volume: Option<[u8; 16]>) -> Option<[u8; abi::BOOT_RECORD_SIZE]> {
    if disk.is_none() && volume.is_none() {
        return None;
    }
    let mut record = [0u8; abi::BOOT_RECORD_SIZE];
    if let Some(disk) = disk {
        record[..abi::BOOT_DISK_SIZE].copy_from_slice(&disk.to_bytes());
    }
    if let Some(id) = volume {
        record[abi::BOOT_VOLUME_AT] = abi::BOOT_VOLUME_SIZE as u8;
        record[abi::BOOT_VOLUME_AT + 1..].copy_from_slice(&id);
    }
    Some(record)
}

/// A volume id as the loader gives it: 16 bytes, not all zero.
pub fn volume_id(length: u32, id: [u8; 16]) -> Option<[u8; 16]> {
    (length == 16 && id != [0; 16]).then_some(id)
}

/// AArch64's `/chosen` `taaj,boot-volume` (usb-volid-1): exactly 16
/// bytes, not all zero.
pub fn volume_from_property(bytes: &[u8]) -> Option<[u8; 16]> {
    volume_id(bytes.len() as u32, bytes.try_into().ok()?)
}

/// The volume id as `TaajFS volume 8-4-4-4-12`, as tfstool dump says it.
pub struct VolumeId(pub [u8; 16]);

impl fmt::Display for VolumeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TaajFS volume ")?;
        for (n, byte) in self.0.iter().enumerate() {
            if matches!(n, 4 | 6 | 8 | 10) {
                f.write_str("-")?;
            }
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Display for BootDisk {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if u32::from(self.kind) == BOOT_DISK_MBR { "MBR signature " } else { "GPT disk " })?;
        if u32::from(self.kind) == BOOT_DISK_MBR {
            // As fdisk shows it: the little-endian number.
            return write!(f, "0x{:08x}", u32::from_le_bytes([self.id[0], self.id[1], self.id[2], self.id[3]]));
        }
        for byte in &self.id {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

pub const BOOT_BIOS: u32 = 1;
pub const BOOT_UEFI: u32 = 2;

pub const MEMORY_USABLE: u32 = 1;
pub const MEMORY_RESERVED: u32 = 2;
pub const MEMORY_ACPI_RECLAIMABLE: u32 = 3;
pub const MEMORY_ACPI_NVS: u32 = 4;
pub const MEMORY_BAD: u32 = 5;
/// Allocated by the loader for the kernel: the boot info, the memory map,
/// the entry page tables, the kernel image. Reclaimable later.
pub const MEMORY_LOADER: u32 = 6;
/// Kinds of their own since platform-dev-1 (the loader says so with
/// MAP_KINDS): an NVDIMM's memory (E820 7, 12; EfiPersistentMemory), a
/// confidential VM's memory not yet accepted, memory set aside for a
/// purpose (EFI_MEMORY_SP, E820 0xEFFFFFFF), the firmware's own
/// (EfiReservedMemoryType). Never RAM for the kernel, never a device's.
pub const MEMORY_PERSISTENT: u32 = 7;
pub const MEMORY_UNACCEPTED: u32 = 8;
pub const MEMORY_SOFT_RESERVED: u32 = 9;
pub const MEMORY_FIRMWARE: u32 = 10;

/// `memory_map_flags`: kinds 7-10 are given (else folded into reserved);
/// the map was cut short; the runtime regions were.
pub const MAP_KINDS: u32 = 1;
pub const MAP_CUT: u32 = 2;
pub const MAP_RUNTIME_CUT: u32 = 4;

/// Why a PC's memory map cannot say where a platform device may be
/// (platform-dev-1), from `memory_map_flags`: a loader older than the
/// kinds of their own folds persistent, unaccepted and the firmware's
/// memory into "reserved", which a device may be given; a map or a list
/// of runtime regions cut short leaves out what would be a hole and
/// given. None: the map is whole and says every kind.
pub fn map_doubt(flags: Option<u32>) -> Option<&'static str> {
    let Some(flags) = flags else {
        return Some("the loader is older than platform-dev-1");
    };
    if flags & MAP_KINDS == 0 {
        Some("the memory map has no kinds of its own")
    } else if flags & MAP_CUT != 0 {
        Some("the loader's memory map was cut short")
    } else if flags & MAP_RUNTIME_CUT != 0 {
        Some("the firmware's runtime regions were cut short")
    } else {
        None
    }
}

/// The kinds of `runtime_regions` (K224): the firmware's runtime code,
/// its data, and the devices it reaches (a variable store's flash).
pub const RUNTIME_CODE: u32 = 1;
pub const RUNTIME_DATA: u32 = 2;
pub const RUNTIME_MMIO: u32 = 3;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct MemoryRegion {
    pub base: u64,
    pub length: u64,
    pub kind: u32,
    reserved: u32,
}

impl MemoryRegion {
    /// A region made by the kernel itself - on machines whose loader
    /// describes memory some other way (a device tree), so that the
    /// memory manager is given the same thing everywhere.
    pub const fn new(base: u64, length: u64, kind: u32) -> MemoryRegion {
        MemoryRegion { base, length, kind, reserved: 0 }
    }

    pub fn is_usable(&self) -> bool {
        self.kind == MEMORY_USABLE
    }

    /// Whether the region is RAM - memory, whatever it is used for now -
    /// so that no device's registers may be there (followups-1: a PCI
    /// BAR there is not believed, devices.rs `believed`): usable, the
    /// loader's (the kernel's image, the boot info), ACPI's reclaimable
    /// tables and its NVS (both RAM the firmware wrote), RAM marked bad,
    /// and a confidential VM's not yet accepted. Not "reserved" nor the
    /// firmware's own (EfiReservedMemoryType): firmware puts devices'
    /// registers there, legitimately (an ECAM, a chipset's). Nor an
    /// NVDIMM's or memory set aside for a purpose: memory behind a
    /// controller of its own, which a careful loader alone tells apart.
    pub fn is_ram(&self) -> bool {
        matches!(self.kind, MEMORY_USABLE | MEMORY_LOADER | MEMORY_ACPI_RECLAIMABLE | MEMORY_ACPI_NVS | MEMORY_BAD | MEMORY_UNACCEPTED)
    }

    pub fn kind_name(&self) -> &'static str {
        match self.kind {
            MEMORY_USABLE => "usable",
            MEMORY_RESERVED => "reserved",
            MEMORY_ACPI_RECLAIMABLE => "ACPI reclaimable",
            MEMORY_ACPI_NVS => "ACPI NVS",
            MEMORY_BAD => "bad",
            MEMORY_LOADER => "loader",
            MEMORY_PERSISTENT => "persistent",
            MEMORY_UNACCEPTED => "unaccepted",
            MEMORY_SOFT_RESERVED => "soft-reserved",
            MEMORY_FIRMWARE => "firmware's",
            _ => "unknown",
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Framebuffer {
    pub address: u64,
    pub width: u32,
    pub height: u32,
    /// Bytes per line. Often more than width * 4: lines can be padded.
    pub pitch: u32,
    pub bpp: u8,
    pub red_size: u8,
    pub red_shift: u8,
    pub green_size: u8,
    pub green_shift: u8,
    pub blue_size: u8,
    pub blue_shift: u8,
    reserved: u8,
    padding: u32,
}

/// Fields that are pointers on the C side are kept private here and
/// exposed through methods that turn them into safe Rust values - a
/// slice, a `&str`, an `Option`. Plain numbers are simply `pub`.
#[repr(C)]
pub struct BootInfo {
    magic: u64,
    version: u32,
    size: u32,

    pub kernel_physical: u64,
    pub kernel_virtual: u64,
    pub kernel_size: u64,

    pub ramdisk_address: u64,
    pub ramdisk_size: u64,

    memory_map: u64,
    memory_map_count: u32,
    pub boot_method: u32,

    pub acpi_rsdp: u64,
    pub device_tree: u64,
    command_line: u64,

    framebuffer: Framebuffer,

    loader_name: u64,
}

#[derive(Debug)]
pub enum BootInfoError {
    Null,
    Misaligned,
    BadMagic(u64),
    UnsupportedVersion(u32),
    TooSmall(u32),
}

impl fmt::Display for BootInfoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BootInfoError::Null => f.write_str("null pointer"),
            BootInfoError::Misaligned => f.write_str("not 8-byte aligned"),
            BootInfoError::BadMagic(m) => write!(f, "bad magic {m:#x}"),
            BootInfoError::UnsupportedVersion(v) => write!(f, "unsupported version {v}"),
            BootInfoError::TooSmall(s) => write!(f, "only {s} bytes, need {}", size_of::<BootInfo>()),
        }
    }
}

impl BootInfo {
    /// Checks and borrows the structure at physical `address`.
    ///
    /// The returned reference is `'static` because the loader's memory
    /// below 1 MiB is never reused - but it is only valid while the
    /// current physical offset holds. After the kernel switches to its
    /// own page tables, read it again.
    ///
    /// # Safety
    /// `address` must be reachable through the current physical offset
    /// and, if it holds the magic number, be a TaajBootInfo the loader
    /// filled in.
    pub unsafe fn from_physical(address: u64) -> Result<&'static BootInfo, BootInfoError> {
        if address == 0 {
            return Err(BootInfoError::Null);
        }
        if !address.is_multiple_of(8) {
            return Err(BootInfoError::Misaligned);
        }

        // Check the header before trusting anything after it.
        let info = &*reach::<BootInfo>(address);
        if info.magic != MAGIC {
            return Err(BootInfoError::BadMagic(info.magic));
        }
        if info.version != VERSION {
            return Err(BootInfoError::UnsupportedVersion(info.version));
        }
        if (info.size as usize) < size_of::<BootInfo>() {
            return Err(BootInfoError::TooSmall(info.size));
        }
        Ok(info)
    }

    pub fn boot_method_name(&self) -> &'static str {
        match self.boot_method {
            BOOT_BIOS => "BIOS",
            BOOT_UEFI => "UEFI",
            _ => "unknown",
        }
    }

    /// The firmware's memory map, as a slice.
    pub fn memory_map(&self) -> &'static [MemoryRegion] {
        if self.memory_map == 0 || self.memory_map_count == 0 {
            return &[];
        }
        // SAFETY: the loader wrote `memory_map_count` regions there,
        // below 1 MiB, which is never reused.
        unsafe {
            core::slice::from_raw_parts(
                reach::<MemoryRegion>(self.memory_map),
                self.memory_map_count as usize,
            )
        }
    }

    pub fn framebuffer(&self) -> Option<&Framebuffer> {
        (self.framebuffer.address != 0).then_some(&self.framebuffer)
    }

    pub fn loader_name(&self) -> &'static str {
        // SAFETY: as for memory_map - a C string the loader wrote.
        unsafe { c_string(self.loader_name) }.unwrap_or("(unnamed)")
    }

    /// SMBIOS's entry point (K227), if the loader passed one: a field
    /// after the 136 bytes every loader writes, there only when `size`
    /// says so - a kernel started by an older loader gets None, and
    /// looks for the table itself.
    pub fn smbios(&self) -> Option<u64> {
        if (self.size as usize) < size_of::<BootInfo>() + size_of::<u64>() {
            return None;
        }
        // SAFETY: `size` says the loader wrote these 8 bytes, right after
        // the structure this reference covers, in the same block.
        let address = unsafe { (self as *const BootInfo).cast::<u8>().add(size_of::<BootInfo>()).cast::<u64>().read_unaligned() };
        (address != 0).then_some(address)
    }

    /// The bytes at `offset` past the 136 every loader writes, if `size`
    /// says the loader wrote them.
    fn after<T: Copy>(&self, offset: usize) -> Option<T> {
        if (self.size as usize) < size_of::<BootInfo>() + offset + size_of::<T>() {
            return None;
        }
        // SAFETY: `size` says the loader wrote these bytes, after the
        // structure this reference covers, in the same block.
        Some(unsafe { (self as *const BootInfo).cast::<u8>().add(size_of::<BootInfo>() + offset).cast::<T>().read_unaligned() })
    }

    /// The last boot's crash record (K224, `crashvar`): where the
    /// loader put the bytes it took out of the firmware's variable
    /// (physical, in the loader's memory: copy it before that is
    /// reclaimed), and how many. None if there was none, or the loader
    /// is older.
    pub fn crash_record(&self) -> Option<(u64, usize)> {
        let address: u64 = self.after(144 - 136)?;
        let size: u32 = self.after(152 - 136)?;
        (address != 0 && size != 0).then_some((address, size as usize))
    }

    /// UEFI's runtime services table (physical), for the kernel's
    /// SetVariable (K224): None on a BIOS boot or from an older loader.
    pub fn runtime_services(&self) -> Option<u64> {
        let address: u64 = self.after(160 - 136)?;
        (address != 0).then_some(address)
    }

    /// The memory the runtime services use (physical; `kind` one of
    /// `RUNTIME_*`): what must be mapped where it is for them to run.
    /// Copy it before the loader's memory is reclaimed.
    pub fn runtime_regions(&self) -> &'static [MemoryRegion] {
        let (Some(count), Some(address)) = (self.after::<u32>(156 - 136), self.after::<u64>(168 - 136)) else {
            return &[];
        };
        if address == 0 || count == 0 {
            return &[];
        }
        // SAFETY: the loader wrote `count` regions there, in its block.
        unsafe { core::slice::from_raw_parts(reach::<MemoryRegion>(address), count as usize) }
    }

    /// The disk this system booted from, as written on it (K78): its
    /// kind (`BOOT_DISK_*`) and identity - the MBR's disk signature or
    /// GPT's disk GUID - for the USB stick driver to tell the system's
    /// stick from the others by. None from a CD, a disk without one, or
    /// an older loader.
    pub fn boot_disk(&self) -> Option<BootDisk> {
        let kind: u32 = self.after(176 - 136)?;
        let length: u32 = self.after(180 - 136)?;
        let id: [u8; 16] = self.after(184 - 136)?;
        BootDisk::new(kind, length, id)
    }

    /// The boot disk's TaajFS volume id (usb-volid-1): 16 bytes at 204,
    /// their length at 200. None from an older loader (`size` 200 or
    /// less: the fields are not there), or none found.
    pub fn boot_volume(&self) -> Option<[u8; 16]> {
        let length: u32 = self.after(200 - 136)?;
        let id: [u8; 16] = self.after(204 - 136)?;
        volume_id(length, id)
    }

    /// The firmware's random bytes (boot-rng-1): their address and
    /// length, in a buffer of the loader's own (at 224 and 232). None
    /// from an older loader (`size` 224 or less: the fields are not
    /// there), from BIOS, or from firmware with no random source. The
    /// caller copies them, then zeroes the buffer.
    pub fn rng_seed(&self) -> Option<(u64, usize)> {
        let address: u64 = self.after(224 - 136)?;
        let length: u32 = self.after(232 - 136)?;
        (address != 0 && length != 0).then_some((address, (length as usize).min(crate::bootseed::SEED_MAX)))
    }

    /// What the memory map is (platform-dev-1): MAP_KINDS, MAP_CUT,
    /// MAP_RUNTIME_CUT. None from a loader older than that.
    pub fn memory_map_flags(&self) -> Option<u32> {
        self.after(240 - 136)
    }

    pub fn command_line(&self) -> Option<&'static str> {
        // SAFETY: as above.
        unsafe { c_string(self.command_line) }.filter(|line| !line.is_empty())
    }
}

/// A NUL-terminated string at a physical address, if there is one and
/// it is valid UTF-8.
unsafe fn c_string(address: u64) -> Option<&'static str> {
    if address == 0 {
        return None;
    }
    CStr::from_ptr(reach::<core::ffi::c_char>(address)).to_str().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(kind: u8, length: u8, id: &[u8]) -> [u8; abi::BOOT_DISK_SIZE] {
        let mut b = [0u8; abi::BOOT_DISK_SIZE];
        b[0] = kind;
        b[1] = length;
        b[2..2 + id.len()].copy_from_slice(id);
        b
    }

    /// RAM, whatever it holds now, against what firmware may put
    /// devices' registers in (followups-1).
    #[test]
    fn ram_is_every_kind_of_memory_but_the_reserved_and_the_set_aside() {
        let ram = |kind| MemoryRegion::new(0, 4096, kind).is_ram();
        for kind in [MEMORY_USABLE, MEMORY_LOADER, MEMORY_ACPI_RECLAIMABLE, MEMORY_ACPI_NVS, MEMORY_BAD, MEMORY_UNACCEPTED] {
            assert!(ram(kind), "{}", MemoryRegion::new(0, 0, kind).kind_name());
        }
        for kind in [MEMORY_RESERVED, MEMORY_FIRMWARE, MEMORY_PERSISTENT, MEMORY_SOFT_RESERVED, 0, 11, u32::MAX] {
            assert!(!ram(kind), "{}", MemoryRegion::new(0, 0, kind).kind_name());
        }
    }

    #[test]
    fn the_boot_disk_property_is_read_as_the_loader_writes_it() {
        // An MBR signature: 4 bytes, little-endian as on the disk.
        let mbr = BootDisk::from_bytes(&bytes(1, 4, &[0x78, 0x56, 0x34, 0x12])).expect("an MBR signature");
        assert_eq!((mbr.kind, mbr.length, &mbr.id[..4]), (1, 4, &[0x78, 0x56, 0x34, 0x12][..]));
        assert_eq!(alloc::format!("{mbr}"), "MBR signature 0x12345678");
        // And back as the kernel hands it to init: the same bytes.
        assert_eq!(mbr.to_bytes(), bytes(1, 4, &[0x78, 0x56, 0x34, 0x12]));
        // A GPT GUID: 16 bytes.
        let gpt = BootDisk::from_bytes(&bytes(2, 16, &[0xAB; 16])).expect("a GPT GUID");
        assert_eq!(alloc::format!("{gpt}"), "GPT disk abababababababababababababababab");
        // Not one: none known, zeroes, a kind and length that disagree,
        // an unknown kind, bytes past an MBR signature, the wrong size.
        assert_eq!(BootDisk::from_bytes(&[0; abi::BOOT_DISK_SIZE]), None);
        assert_eq!(BootDisk::from_bytes(&bytes(1, 4, &[0; 4])), None);
        assert_eq!(BootDisk::from_bytes(&bytes(1, 16, &[1; 16])), None);
        assert_eq!(BootDisk::from_bytes(&bytes(2, 4, &[1; 4])), None);
        assert_eq!(BootDisk::from_bytes(&bytes(3, 4, &[1; 4])), None);
        assert_eq!(BootDisk::from_bytes(&bytes(1, 4, &[1, 2, 3, 4, 5])), None, "a byte past the signature");
        assert_eq!(BootDisk::from_bytes(&bytes(1, 4, &[1; 4])[..17]), None);
        let mut long = [1u8; 20];
        long[0] = 1;
        long[1] = 4;
        assert_eq!(BootDisk::from_bytes(&long), None);
        assert_eq!(BootDisk::from_bytes(&[]), None);
    }

    /// A TaajBoot info of `size` bytes (the loader's `Size`), with a
    /// volume id at 200/204 whether or not `size` covers it.
    fn info(size: u32) -> alloc::boxed::Box<[u64; 28]> {
        let mut words = alloc::boxed::Box::new([0u64; 28]);
        words[0] = MAGIC;
        words[1] = u64::from(VERSION) | u64::from(size) << 32;
        let bytes: &mut [u8; 224] = unsafe { &mut *(words.as_mut_ptr().cast()) };
        bytes[200..204].copy_from_slice(&16u32.to_le_bytes());
        for (n, byte) in bytes[204..220].iter_mut().enumerate() {
            *byte = 0x40 + n as u8;
        }
        words
    }

    #[test]
    fn the_volume_id_is_read_only_when_the_loader_wrote_it() {
        // A loader of now: 224 bytes, the id read.
        let new = info(224);
        // SAFETY: 224 bytes, aligned, as a loader writes them.
        let boot = unsafe { &*(new.as_ptr().cast::<BootInfo>()) };
        assert_eq!(boot.boot_volume(), Some(core::array::from_fn(|n| 0x40 + n as u8)));
        // A loader of before (usb-disk-2's 200 bytes, or older): the
        // bytes past its Size are not read, whatever is in them.
        for size in [200, 176, 136, 219] {
            let old = info(size);
            // SAFETY: as above.
            let boot = unsafe { &*(old.as_ptr().cast::<BootInfo>()) };
            assert_eq!(boot.boot_volume(), None, "Size {size}");
        }
        // Zeroes, or a length other than 16: none.
        assert_eq!(volume_id(16, [0; 16]), None);
        assert_eq!(volume_id(4, [1; 16]), None);
        assert_eq!(alloc::format!("{}", VolumeId(core::array::from_fn(|n| n as u8))), "TaajFS volume 00010203-0405-0607-0809-0a0b0c0d0e0f");
    }

    #[test]
    fn the_firmware_seed_is_read_only_when_the_loader_wrote_it() {
        // A loader of boot-rng-1: 240 bytes, an address and a length.
        let mut words = alloc::boxed::Box::new([0u64; 30]);
        words[0] = MAGIC;
        words[1] = u64::from(VERSION) | 240u64 << 32;
        words[28] = 0x1234_5000; // RngSeed, at 224
        words[29] = 32; // RngSeedLength, at 232
        // SAFETY: 240 bytes, aligned, as a loader writes them.
        let boot = unsafe { &*(words.as_ptr().cast::<BootInfo>()) };
        assert_eq!(boot.rng_seed(), Some((0x1234_5000, 32)));
        // A length past the seed's room is cut to it, not trusted.
        words[29] = 4096;
        let boot = unsafe { &*(words.as_ptr().cast::<BootInfo>()) };
        assert_eq!(boot.rng_seed(), Some((0x1234_5000, crate::bootseed::SEED_MAX)));
        // None given: 0 and 0.
        words[28] = 0;
        words[29] = 0;
        let boot = unsafe { &*(words.as_ptr().cast::<BootInfo>()) };
        assert_eq!(boot.rng_seed(), None);
        // A loader of before (224 bytes, or older), or a Size that stops
        // inside the length (235): not read, whatever is past its Size.
        words[28] = 0x1234_5000;
        words[29] = 32;
        for size in [224u64, 200, 136, 235] {
            words[1] = u64::from(VERSION) | size << 32;
            let boot = unsafe { &*(words.as_ptr().cast::<BootInfo>()) };
            assert_eq!(boot.rng_seed(), None, "Size {size}");
        }
    }

    #[test]
    fn a_pcs_map_is_trusted_only_whole_and_with_its_kinds() {
        // A loader of platform-dev-1: 248 bytes, the flags at 240.
        let mut words = alloc::boxed::Box::new([0u64; 31]);
        words[0] = MAGIC;
        words[1] = u64::from(VERSION) | 248u64 << 32;
        words[30] = u64::from(MAP_KINDS) | 0xDEAD_0000_0000; // and the padding's
        // SAFETY: 248 bytes, aligned, as a loader writes them.
        let boot = unsafe { &*(words.as_ptr().cast::<BootInfo>()) };
        assert_eq!(boot.memory_map_flags(), Some(MAP_KINDS));
        assert_eq!(map_doubt(boot.memory_map_flags()), None);
        // A loader of before (240 bytes, or older), or one stopping in the
        // flags: not read, and the map not trusted.
        for size in [240u64, 136, 243] {
            words[1] = u64::from(VERSION) | size << 32;
            let boot = unsafe { &*(words.as_ptr().cast::<BootInfo>()) };
            assert_eq!(boot.memory_map_flags(), None, "Size {size}");
            assert!(map_doubt(boot.memory_map_flags()).is_some());
        }
        // Without the kinds, or cut, or its runtime regions cut: not trusted.
        for flags in [0, MAP_KINDS | MAP_CUT, MAP_KINDS | MAP_RUNTIME_CUT, MAP_CUT] {
            assert!(map_doubt(Some(flags)).is_some(), "{flags:#x}");
        }
        assert_eq!(map_doubt(Some(MAP_KINDS | 8)), None, "a flag of later is not a doubt");
        // The new kinds are never usable.
        for kind in [MEMORY_PERSISTENT, MEMORY_UNACCEPTED, MEMORY_SOFT_RESERVED, MEMORY_FIRMWARE] {
            assert!(!MemoryRegion::new(0, 4096, kind).is_usable());
        }
    }

    #[test]
    fn the_boot_record_carries_the_disk_then_the_volume() {
        let disk = BootDisk::from_bytes(&bytes(1, 4, &[0x78, 0x56, 0x34, 0x12])).unwrap();
        let id = [0xA5; 16];
        let both = boot_record(Some(disk), Some(id)).unwrap();
        assert_eq!(&both[..abi::BOOT_DISK_SIZE], &disk.to_bytes());
        assert_eq!(both[abi::BOOT_VOLUME_AT], 16);
        assert_eq!(&both[abi::BOOT_VOLUME_AT + 1..], &id);
        // The first 18 bytes are what an init of before reads.
        assert_eq!(BootDisk::from_bytes(&both[..abi::BOOT_DISK_SIZE]), Some(disk));
        let only_disk = boot_record(Some(disk), None).unwrap();
        assert_eq!(only_disk[abi::BOOT_VOLUME_AT..], [0; 17]);
        let only_volume = boot_record(None, Some(id)).unwrap();
        assert_eq!(only_volume[..abi::BOOT_DISK_SIZE], [0; abi::BOOT_DISK_SIZE]);
        assert_eq!(boot_record(None, None), None);
    }
}

// ---- layout checks --------------------------------------------------
//
// Evaluated by the compiler. If any of these is false, the kernel does
// not build - which is exactly when you want to find out.

const _: () = {
    use core::mem::offset_of;

    assert!(size_of::<MemoryRegion>() == 24);
    assert!(size_of::<Framebuffer>() == 32);
    assert!(size_of::<BootInfo>() == 136);

    assert!(offset_of!(BootInfo, version) == 8);
    assert!(offset_of!(BootInfo, kernel_physical) == 16);
    assert!(offset_of!(BootInfo, ramdisk_address) == 40);
    assert!(offset_of!(BootInfo, memory_map) == 56);
    assert!(offset_of!(BootInfo, memory_map_count) == 64);
    assert!(offset_of!(BootInfo, boot_method) == 68);
    assert!(offset_of!(BootInfo, acpi_rsdp) == 72);
    assert!(offset_of!(BootInfo, command_line) == 88);
    assert!(offset_of!(BootInfo, framebuffer) == 96);
    assert!(offset_of!(BootInfo, loader_name) == 128);

    assert!(offset_of!(Framebuffer, pitch) == 16);
    assert!(offset_of!(Framebuffer, bpp) == 20);
    assert!(offset_of!(Framebuffer, blue_shift) == 26);
};
