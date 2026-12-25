//! What the machine is (K227), for the `machine_info` call: the CPU as
//! it describes itself (CPUID on a PC, MIDR_EL1 on AArch64), the machine
//! as its firmware describes it (SMBIOS on a PC, the device tree's root
//! on AArch64), and the PCI functions with the program driving each.
//!
//! The text's format and keys are `abi::machine`'s. What is known at
//! boot - the firmware's tables, the loader - is put into words once
//! (`set_firmware`, `set_tree`, `set_loader`); the rest is asked each
//! time, as it changes (the CPUs running, the drivers).
//!
//! Only looks: the firmware's table is read through the direct map,
//! checked page by page (`mm::DirectMap`), and never written.

use alloc::string::String;
use core::fmt::Write;

use kernel64::sync::SpinLock;

/// What boot found, already as `key=value` lines.
static AT_BOOT: SpinLock<String> = SpinLock::new(String::new());

fn add(line: core::fmt::Arguments) {
    let mut text = AT_BOOT.lock();
    let _ = text.write_fmt(line);
    text.push('\n');
}

/// A value from firmware: on one line, and nothing that could be read
/// as another key.
fn clean(value: &str) -> String {
    value.chars().map(|c| if c.is_control() { ' ' } else { c }).collect::<String>().trim().into()
}

/// The loader's name, from the boot info (a PC; AArch64 has none to give).
#[cfg_attr(target_arch = "aarch64", allow(dead_code))]
pub fn set_loader(name: &str) {
    add(format_args!("loader={}", clean(name)));
}

/// The device tree's root: its model (and, if given, what it is
/// compatible with).
#[cfg_attr(target_arch = "x86_64", allow(dead_code))]
pub fn set_tree(model: Option<&str>, compatible: Option<&str>) {
    if let Some(model) = model {
        add(format_args!("machine.model={}", clean(model)));
    }
    if let Some(compatible) = compatible {
        add(format_args!("machine.compatible={}", clean(compatible)));
    }
}

/// The firmware's SMBIOS table, if there is one: from the entry point
/// at `entry` (the loader's, from UEFI), or found in a PC's BIOS area.
/// Says on the log what it found.
#[cfg(target_arch = "x86_64")]
pub fn set_firmware(entry: Option<u64>) {
    use kernel64::acpi::PhysicalMemory;
    use kernel64::smbios;

    let memory = crate::mm::DirectMap;
    let table = match entry {
        Some(address) => {
            let mut bytes = [0u8; 32];
            memory.read(address, &mut bytes).then(|| smbios::entry_point(&bytes)).flatten()
        }
        None => {
            // A PC's BIOS leaves it on a 16-byte boundary in its last
            // 64 KiB below 1 MiB.
            let mut area = alloc::vec![0u8; 0x10000];
            memory.read(0xF0000, &mut area).then(|| smbios::find_in(&area)).flatten()
        }
    };
    let Some(table) = table else {
        kprintln!("[machine] no SMBIOS table: the firmware does not say what the machine is");
        return;
    };
    let mut bytes = alloc::vec![0u8; table.length as usize];
    if !memory.read(table.address, &mut bytes) {
        kprintln!("[machine] SMBIOS {}.{}: its table at {:#x} is not in the direct map", table.major, table.minor, table.address);
        return;
    }
    let found = smbios::parse(&bytes, table.major, table.minor);
    add(format_args!("smbios={}", found.version));
    for (key, value) in [
        ("machine.maker", &found.maker),
        ("machine.product", &found.product),
        ("board.vendor", &found.board_vendor),
        ("board.name", &found.board_name),
        ("firmware.vendor", &found.firmware_vendor),
        ("firmware.version", &found.firmware_version),
        ("firmware.date", &found.firmware_date),
        ("cpu.socket_name", &found.processor),
    ] {
        if !value.is_empty() {
            add(format_args!("{key}={}", clean(value)));
        }
    }
    if found.max_mhz != 0 {
        add(format_args!("cpu.max_mhz={}", found.max_mhz));
    }
    kprintln!(
        "[machine] SMBIOS {}: {} {}; firmware {} {} ({})",
        found.version, found.maker, found.product, found.firmware_vendor, found.firmware_version, found.firmware_date
    );
}

/// The whole text: what boot found, the CPU, the PCI functions.
pub fn text() -> String {
    let mut text = String::new();
    let arch = if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else if cfg!(any(target_arch = "riscv64", target_arch = "riscv32")) {
        "riscv64"
    } else if cfg!(target_arch = "loongarch64") {
        "loongarch64"
    } else if cfg!(target_arch = "mips64") {
        "mips64el"
    } else if cfg!(target_arch = "sparc64") {
        "sparc64"
    } else if cfg!(target_arch = "s390x") {
        "s390x"
    } else if cfg!(target_arch = "powerpc64") {
        "ppc64le"
    } else if cfg!(target_arch = "arm") {
        "armv7"
    } else {
        "x86_64"
    };
    let _ = writeln!(text, "arch={arch}");
    text.push_str(&AT_BOOT.lock());
    let _ = writeln!(text, "cpu.count={}", crate::threads::cpus());
    cpu(&mut text);
    crate::devices::describe(&mut text);
    text
}

/// The x86 CPU, from CPUID: the vendor and brand strings, family,
/// model and stepping as Intel and AMD both count them, threads per
/// core, and the caches.
#[cfg(target_arch = "x86_64")]
fn cpu(text: &mut String) {
    use core::arch::x86_64::{__cpuid, __cpuid_count};

    let leaf0 = __cpuid(0);
    let mut vendor = [0u8; 12];
    vendor[..4].copy_from_slice(&leaf0.ebx.to_le_bytes());
    vendor[4..8].copy_from_slice(&leaf0.edx.to_le_bytes());
    vendor[8..].copy_from_slice(&leaf0.ecx.to_le_bytes());
    let vendor = core::str::from_utf8(&vendor).unwrap_or("?");
    let _ = writeln!(text, "cpu.vendor={}", clean(vendor));
    let extended = __cpuid(0x8000_0000).eax;
    if extended >= 0x8000_0004 {
        let mut brand = [0u8; 48];
        for (n, leaf) in (0x8000_0002u32..=0x8000_0004).enumerate() {
            let r = __cpuid(leaf);
            for (i, word) in [r.eax, r.ebx, r.ecx, r.edx].iter().enumerate() {
                brand[n * 16 + i * 4..n * 16 + i * 4 + 4].copy_from_slice(&word.to_le_bytes());
            }
        }
        let end = brand.iter().position(|&b| b == 0).unwrap_or(brand.len());
        let brand = clean(core::str::from_utf8(&brand[..end]).unwrap_or(""));
        if !brand.is_empty() {
            let _ = writeln!(text, "cpu.brand={brand}");
        }
    }
    let signature = __cpuid(1).eax;
    let (base_family, base_model) = ((signature >> 8) & 0xF, (signature >> 4) & 0xF);
    let family = if base_family == 0xF { base_family + ((signature >> 20) & 0xFF) } else { base_family };
    let model = if base_family == 0x6 || base_family == 0xF { base_model | ((signature >> 12) & 0xF0) } else { base_model };
    let _ = writeln!(text, "cpu.family={family}\ncpu.model={model}\ncpu.stepping={}", signature & 0xF);
    // Threads per core: leaf 0xB's first level is the SMT one.
    let per_core = if leaf0.eax >= 0xB {
        let level = __cpuid_count(0xB, 0);
        if (level.ecx >> 8) & 0xFF == 1 { (level.ebx & 0xFFFF).max(1) } else { 1 }
    } else {
        1
    };
    let _ = writeln!(text, "cpu.threads_per_core={per_core}");
    // The caches: Intel's leaf 4, AMD's 0x8000001D (the same layout);
    // or AMD's older 0x80000005/6, which give only L1 data and L2.
    let leaf = if vendor == "GenuineIntel" && leaf0.eax >= 4 {
        Some(4)
    } else if extended >= 0x8000_001D && __cpuid(0x8000_0001).ecx & (1 << 22) != 0 {
        Some(0x8000_001D)
    } else {
        None
    };
    match leaf {
        Some(leaf) => {
            for index in 0..16 {
                let r = __cpuid_count(leaf, index);
                let kind = r.eax & 0x1F;
                if kind == 0 {
                    break;
                }
                let level = (r.eax >> 5) & 0x7;
                let bytes = u64::from((r.ebx >> 22) + 1) * u64::from(((r.ebx >> 12) & 0x3FF) + 1) * u64::from((r.ebx & 0xFFF) + 1) * u64::from(r.ecx + 1);
                let what = match kind {
                    1 => " data",
                    2 => " code",
                    _ => "",
                };
                let _ = writeln!(text, "cache=L{level}{what} {}", size(bytes));
            }
        }
        None if extended >= 0x8000_0006 => {
            let l1 = __cpuid(0x8000_0005);
            let l2 = __cpuid(0x8000_0006);
            if l1.ecx >> 24 != 0 {
                let _ = writeln!(text, "cache=L1 data {} KiB", l1.ecx >> 24);
            }
            if l1.edx >> 24 != 0 {
                let _ = writeln!(text, "cache=L1 code {} KiB", l1.edx >> 24);
            }
            if l2.ecx >> 16 != 0 {
                let _ = writeln!(text, "cache=L2 {} KiB", l2.ecx >> 16);
            }
            if (l2.edx >> 18) != 0 {
                let _ = writeln!(text, "cache=L3 {} KiB", (l2.edx >> 18) * 512);
            }
        }
        None => {}
    }
}

#[cfg(target_arch = "x86_64")]
fn size(bytes: u64) -> String {
    const KIB: u64 = 1024;
    if bytes >= KIB * KIB && bytes % (KIB * KIB) == 0 {
        alloc::format!("{} MiB", bytes / (KIB * KIB))
    } else {
        alloc::format!("{} KiB", bytes / KIB)
    }
}

/// RISC-V, LoongArch, MIPS64 and i686: nothing said of the CPU yet beyond `arch`
/// and the count (RISC-V's ID registers are machine mode's; LoongArch's
/// CPUCFG is for the port's next step; i686's CPUID is k175-5b-2's).
/// (s390x the same, K172; PowerPC64, K171.)
#[cfg(any(target_arch = "riscv64", target_arch = "riscv32", target_arch = "loongarch64", target_arch = "mips64", target_arch = "sparc64", target_arch = "x86", target_arch = "arm", target_arch = "s390x", target_arch = "powerpc64"))]
fn cpu(_text: &mut String) {}

/// The AArch64 CPU, from MIDR_EL1: who made it and which part.
#[cfg(target_arch = "aarch64")]
fn cpu(text: &mut String) {
    let midr: u64;
    // SAFETY: reading an identification register has no effect.
    unsafe { core::arch::asm!("mrs {}, midr_el1", out(reg) midr, options(nomem, nostack, preserves_flags)) };
    let (implementer, part, variant, revision) = ((midr >> 24) & 0xFF, (midr >> 4) & 0xFFF, (midr >> 20) & 0xF, midr & 0xF);
    let maker = match implementer {
        0x41 => "Arm",
        0x42 => "Broadcom",
        0x43 => "Cavium",
        0x48 => "HiSilicon",
        0x4E => "NVIDIA",
        0x51 => "Qualcomm",
        0x61 => "Apple",
        0xC0 => "Ampere",
        _ => "",
    };
    let name = match (implementer, part) {
        (0x41, 0xD03) => "Cortex-A53",
        (0x41, 0xD04) => "Cortex-A35",
        (0x41, 0xD05) => "Cortex-A55",
        (0x41, 0xD07) => "Cortex-A57",
        (0x41, 0xD08) => "Cortex-A72",
        (0x41, 0xD09) => "Cortex-A73",
        (0x41, 0xD0A) => "Cortex-A75",
        (0x41, 0xD0B) => "Cortex-A76",
        (0x41, 0xD0C) => "Neoverse N1",
        (0x41, 0xD0D) => "Cortex-A77",
        (0x41, 0xD40) => "Neoverse V1",
        (0x41, 0xD41) => "Cortex-A78",
        (0x41, 0xD49) => "Neoverse N2",
        _ => "",
    };
    let _ = writeln!(text, "cpu.midr={midr:#x}");
    if !maker.is_empty() {
        let _ = writeln!(text, "cpu.implementer={maker}");
    }
    if name.is_empty() {
        let _ = writeln!(text, "cpu.part={part:#x}");
    } else {
        let _ = writeln!(text, "cpu.part={name}");
    }
    let _ = writeln!(text, "cpu.revision=r{variant}p{revision}");
}
