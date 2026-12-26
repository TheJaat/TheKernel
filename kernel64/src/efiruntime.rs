//! `/chosen`'s `taaj,efi-runtime` (K224, AArch64): where TheTaaJBoot's
//! UEFI loader says the firmware's runtime services are, so that the
//! kernel can call SetVariable when it stops (`efi`, `crashvar`).
//!
//! The PC's loader puts the same facts in the TaajBoot info
//! (`BootInfo::runtime_services`, `runtime_regions`). An AArch64 kernel
//! reads a device tree instead, so there they are one property,
//! big-endian like every number in a tree: the runtime services table's
//! physical address, then for each region the firmware marks
//! EFI_MEMORY_RUNTIME its base, length and kind (`bootinfo::RUNTIME_*`),
//! 8 bytes each (bootloader `src/boot/uefi/aarch64.c`).

use crate::bootinfo::{MemoryRegion, RUNTIME_CODE, RUNTIME_MMIO};

/// What TheTaaJBoot's UEFI loader always writes (`aarch64.c`,
/// k225-rest-2's third review): an empty property in /chosen - or, if
/// it could not walk the firmware's tree, a node of this name at the
/// root's end.
pub const UEFI_MARKER: &str = "taaj,uefi";

/// Whether an AArch64 boot is taken for UEFI's, for the gdb stub's
/// Secure Boot question (k225-rest-2's third review): yes unless it is
/// known not to be - QEMU's `virt` (root compatible "linux,dummy-virt")
/// with no marker of TheTaaJBoot's, which is QEMU's `-kernel`. Any other
/// machine may have had UEFI firmware (an older loader, U-Boot's EFI, a
/// loader that could not add the marker): the stub then asks the
/// firmware's variable, and without runtime services to ask, does not
/// wait.
pub fn uefi_boot(dummy_virt: bool, marker: bool) -> bool {
    marker || !dummy_virt
}

/// `uefi_boot` for the tree the kernel was given (None: none could be
/// read, and nothing is known).
pub fn booted_by_uefi(tree: Option<&crate::devicetree::Tree>) -> bool {
    let Some(tree) = tree else { return true };
    let marker = tree.find("/chosen").is_some_and(|chosen| chosen.property(UEFI_MARKER).is_some()) || tree.find("/taaj,uefi").is_some();
    let dummy_virt = tree.root().is_some_and(|root| root.is_compatible("linux,dummy-virt"));
    uefi_boot(dummy_virt, marker)
}

/// The table's address and the regions, as the property has them; None
/// if it is not one: shorter than the address, not whole regions, a
/// null table, a region that wraps past the top of memory, or an
/// unknown kind - a loader that wrote nonsense is not called into.
pub fn parse(bytes: &[u8]) -> Option<(u64, impl Iterator<Item = MemoryRegion> + '_)> {
    if bytes.len() < 8 || (bytes.len() - 8) % 24 != 0 {
        return None;
    }
    let word = |at: usize| u64::from_be_bytes(bytes[at..at + 8].try_into().unwrap());
    let table = word(0);
    if table == 0 {
        return None;
    }
    let count = (bytes.len() - 8) / 24;
    for n in 0..count {
        let (base, length, kind) = (word(8 + 24 * n), word(16 + 24 * n), word(24 + 24 * n));
        if base.checked_add(length).is_none() || !(u64::from(RUNTIME_CODE)..=u64::from(RUNTIME_MMIO)).contains(&kind) {
            return None;
        }
    }
    Some((table, (0..count).map(move |n| MemoryRegion::new(word(8 + 24 * n), word(16 + 24 * n), word(24 + 24 * n) as u32))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bootinfo::RUNTIME_DATA;

    fn property(table: u64, regions: &[(u64, u64, u64)]) -> Vec<u8> {
        let mut out = table.to_be_bytes().to_vec();
        for &(base, length, kind) in regions {
            out.extend_from_slice(&base.to_be_bytes());
            out.extend_from_slice(&length.to_be_bytes());
            out.extend_from_slice(&kind.to_be_bytes());
        }
        out
    }

    #[test]
    fn reads_what_the_loader_writes() {
        // AAVMF's, as QEMU's virt machine has them: the flash, code, data.
        let bytes = property(0x13_f7a0_0018, &[(0x0400_0000, 0x0400_0000, 3), (0x13_f7b0_0000, 0x4_0000, 1), (0x13_f7a0_0000, 0x1_0000, 2)]);
        let (table, regions) = parse(&bytes).unwrap();
        assert_eq!(table, 0x13_f7a0_0018);
        let regions: Vec<_> = regions.map(|r| (r.base, r.length, r.kind)).collect();
        assert_eq!(regions, [(0x0400_0000, 0x0400_0000, RUNTIME_MMIO), (0x13_f7b0_0000, 0x4_0000, RUNTIME_CODE), (0x13_f7a0_0000, 0x1_0000, RUNTIME_DATA)]);
    }

    #[test]
    fn a_table_with_no_regions_is_still_one() {
        let bytes = property(0x4000_0000, &[]);
        let (table, mut regions) = parse(&bytes).unwrap();
        assert_eq!(table, 0x4000_0000);
        assert!(regions.next().is_none());
    }

    #[test]
    fn refuses_what_is_not_one() {
        assert!(parse(&[]).is_none(), "empty");
        assert!(parse(&[0; 7]).is_none(), "shorter than the table's address");
        assert!(parse(&property(0, &[])).is_none(), "a null table");
        let mut cut = property(0x1000, &[(0x2000, 0x1000, 1)]);
        cut.pop();
        assert!(parse(&cut).is_none(), "a region cut short");
        assert!(parse(&property(0x1000, &[(u64::MAX - 0xFFF, 0x2000, 1)])).is_none(), "a region past the top of memory");
        assert!(parse(&property(0x1000, &[(0x2000, 0x1000, 0)])).is_none(), "kind 0");
        assert!(parse(&property(0x1000, &[(0x2000, 0x1000, 4)])).is_none(), "a kind newer than this code");
    }

    /// k225-rest-2's third review: AArch64 is taken for a UEFI boot
    /// unless it is QEMU's `-kernel` - `virt` with no marker.
    #[test]
    fn only_qemus_kernel_option_is_known_not_to_be_uefi() {
        use crate::devicetree::{tests::Builder, Tree};
        let tree = |compatible: &str, chosen: &[&str], node: bool| {
            let mut builder = Builder::new().begin("").bytes("compatible", compatible.as_bytes()).begin("chosen");
            for name in chosen {
                builder = builder.bytes(name, b"");
            }
            builder = builder.end();
            if node {
                builder = builder.begin(UEFI_MARKER).end();
            }
            builder.end().blob()
        };
        let read = |blob: Vec<u8>| booted_by_uefi(Some(&Tree::new(&blob).unwrap()));
        let virt = "linux,dummy-virt\0";
        assert!(!read(tree(virt, &[], false)), "QEMU's -kernel");
        assert!(!read(tree(virt, &["bootargs", "linux,initrd-start"], false)), "-kernel with -append and -initrd");
        assert!(read(tree(virt, &[UEFI_MARKER], false)), "TheTaaJBoot under QEMU's firmware");
        assert!(read(tree(virt, &[], true)), "TheTaaJBoot, the tree not walked: the root's node");
        // Another machine: UEFI's unless known otherwise - an old loader,
        // U-Boot, whatever wrote no marker.
        assert!(read(tree("raspberrypi,4-model-b\0brcm,bcm2711\0", &[], false)));
        assert!(read(tree("radxa,rock-5b\0rockchip,rk3588\0", &["bootargs"], false)));
        assert!(booted_by_uefi(None), "no tree read: not known");
        // The truth table itself.
        assert!(!uefi_boot(true, false));
        assert!(uefi_boot(true, true));
        assert!(uefi_boot(false, false));
        assert!(uefi_boot(false, true));
    }
}
