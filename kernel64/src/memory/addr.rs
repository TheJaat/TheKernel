//! Physical and virtual addresses, as different types.
//!
//! Both are just 64-bit numbers, and in C both would be `uint64_t` - so
//! nothing stops you passing a physical address where a virtual one was
//! meant, and that bug compiles fine and corrupts memory at runtime.
//! Wrapping each in its own type (a "newtype") makes mixing them a
//! compile error, at zero runtime cost: `#[repr(transparent)]` means a
//! PhysAddr is laid out exactly like the u64 inside it.

use core::fmt;
use core::sync::atomic::{AtomicU64, Ordering};

/// A page, the kernel's unit of memory: a constant for each build (K161).
/// 4 KiB on x86_64; on AArch64 4 KiB, or 16 or 64 KiB when the kernel is
/// built with `pages-16k` or `pages-64k` (K205) - the granule its tables
/// use. Programs ask for it at run time (`call::PAGE_SIZE`), so a kernel
/// with bigger pages runs them unchanged.
#[cfg(all(target_arch = "aarch64", feature = "pages-64k"))]
pub const PAGE_SIZE: u64 = 64 * 1024;
#[cfg(all(target_arch = "aarch64", feature = "pages-16k", not(feature = "pages-64k")))]
pub const PAGE_SIZE: u64 = 16 * 1024;
/// 8 KiB on SPARC64 (K173): the sun4u MMU's smallest page.
#[cfg(target_arch = "sparc64")]
pub const PAGE_SIZE: u64 = 8192;
#[cfg(not(any(target_arch = "sparc64", all(target_arch = "aarch64", any(feature = "pages-16k", feature = "pages-64k")))))]
pub const PAGE_SIZE: u64 = 4096;
#[cfg(all(feature = "pages-16k", feature = "pages-64k"))]
compile_error!("one page size: pages-16k or pages-64k, not both");
#[cfg(all(target_os = "none", not(target_arch = "aarch64"), any(feature = "pages-16k", feature = "pages-64k")))]
compile_error!("bigger pages are AArch64's: an x86_64 page is 4 KiB");
// Within what programs take as a page (`abi::page_size_from`, K161): a
// bigger one would be read by every program as PAGE_SIZE_MIN.
const _: () = assert!(PAGE_SIZE >= abi::PAGE_SIZE_MIN && PAGE_SIZE <= abi::PAGE_SIZE_MAX && PAGE_SIZE.is_power_of_two());

/// A big page (K90, K91): what one entry of the table above the last
/// maps - a table is one page of 8-byte entries, so `PAGE_SIZE / 8`
/// pages. 2 MiB with 4 KiB pages (x86_64, and AArch64's default);
/// 32 MiB with 16 KiB, 512 MiB with 64 KiB (K205). `BIG_PAGE_ORDER` is
/// its size in the frame allocator's orders: 9, 11 or 13.
///
/// s390x (K172) is the exception: its page tables hold 256 entries, so
/// its big page - a segment entry's - is 1 MiB, order 8 (paging.rs's
/// `Format::S390x`). On RV32 (K175) a table's entries are 4 bytes
/// (Sv32): 1024 pages, 4 MiB, order 10.
#[cfg(not(any(target_arch = "s390x", target_arch = "riscv32")))]
pub const BIG_PAGE_ORDER: u32 = PAGE_SIZE.trailing_zeros() - 3;
#[cfg(target_arch = "s390x")]
pub const BIG_PAGE_ORDER: u32 = 8;
#[cfg(target_arch = "riscv32")]
pub const BIG_PAGE_ORDER: u32 = PAGE_SIZE.trailing_zeros() - 2;
pub const BIG_PAGE_FRAMES: u64 = 1 << BIG_PAGE_ORDER;
pub const BIG_PAGE_SIZE: u64 = PAGE_SIZE * BIG_PAGE_FRAMES;

/// Rounds down to a multiple of `align`, which must be a power of two.
pub const fn align_down(value: u64, align: u64) -> u64 {
    value & !(align - 1)
}

/// Rounds up to a multiple of `align`, which must be a power of two.
pub const fn align_up(value: u64, align: u64) -> u64 {
    align_down(value + (align - 1), align)
}

macro_rules! address_type {
    ($name:ident, $doc:literal) => {
        #[doc = $doc]
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
        #[repr(transparent)]
        pub struct $name(u64);

        impl $name {
            pub const fn new(address: u64) -> Self {
                Self(address)
            }
            pub const fn as_u64(self) -> u64 {
                self.0
            }
            pub const fn align_down(self, align: u64) -> Self {
                Self(align_down(self.0, align))
            }
            pub const fn align_up(self, align: u64) -> Self {
                Self(align_up(self.0, align))
            }
            pub const fn is_aligned(self, align: u64) -> bool {
                self.0 & (align - 1) == 0
            }
            /// This address plus `bytes`.
            pub const fn add(self, bytes: u64) -> Self {
                Self(self.0 + bytes)
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, concat!(stringify!($name), "({:#x})"), self.0)
            }
        }

        impl fmt::LowerHex for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::LowerHex::fmt(&self.0, f)
            }
        }
    };
}

address_type!(PhysAddr, "An address in physical memory - what the RAM chips see.");
address_type!(VirtAddr, "An address as code sees it, translated by the page tables.");

impl VirtAddr {
    pub fn as_ptr<T>(self) -> *const T {
        self.0 as *const T
    }
    pub fn as_mut_ptr<T>(self) -> *mut T {
        self.0 as *mut T
    }
}

/// Where all of physical memory appears in the virtual address space.
///
/// Zero while the bootloader's identity map is in use (physical address
/// == virtual address), then the start of the kernel's direct map. An
/// atomic only because a plain `static mut` cannot be read safely; on
/// one CPU this is never contended.
static PHYSICAL_OFFSET: AtomicU64 = AtomicU64::new(0);

pub fn set_physical_offset(offset: u64) {
    PHYSICAL_OFFSET.store(offset, Ordering::Release);
}

pub fn physical_offset() -> u64 {
    PHYSICAL_OFFSET.load(Ordering::Acquire)
}

/// The virtual address at which the kernel can reach physical `address`.
///
/// On 32 bits only low memory has one (K175, k175-8): a frame of high
/// memory is reached through `memory::windows`'s temporary mappings
/// (the kernel's `mm::with_page`), and asking here for one is a bug - an
/// address that would read some other memory - so it stops the kernel.
pub fn phys_to_virt(address: PhysAddr) -> VirtAddr {
    #[cfg(target_pointer_width = "32")]
    assert!(super::windows::NATIVE.reaches(address.as_u64()), "phys_to_virt({:#x}): high memory has no direct mapping", address.as_u64());
    VirtAddr::new(address.as_u64().wrapping_add(physical_offset()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alignment() {
        assert_eq!(align_down(0x1fff, 0x1000), 0x1000);
        assert_eq!(align_up(0x1001, 0x1000), 0x2000);
        assert_eq!(align_up(0x1000, 0x1000), 0x1000);
        assert!(PhysAddr::new(0x20_0000).is_aligned(0x20_0000));
        assert!(!PhysAddr::new(0x20_1000).is_aligned(0x20_0000));
    }

    #[test]
    fn addresses_print_as_hex() {
        assert_eq!(format!("{:?}", PhysAddr::new(0x1000)), "PhysAddr(0x1000)");
        assert_eq!(format!("{:#x}", VirtAddr::new(0xff)), "0xff");
    }
}

// KERNEL_PAGE for the linker scripts of AArch64, RISC-V 64, LoongArch64, MIPS64, i686, ARMv7-A and RV32
// (`. = ALIGN(KERNEL_PAGE)` between the image's parts, which mm.rs maps
// page by page with their own permissions): PAGE_SIZE itself, an absolute
// symbol the linker reads - one value, chosen once, by the features above.
// x86_64's linker.ld does not use it. Until buildrs-1 the build script
// chose it again from the features and passed it as --defsym; a build
// script is gone because cargo hashes the builder's `rustc -vV` host line
// into the kernel's crate hashes (TheTaaJ's buildrs-1 journal entry).
#[cfg(all(target_os = "none", any(target_arch = "aarch64", target_arch = "riscv64", target_arch = "riscv32", target_arch = "loongarch64", target_arch = "mips64", target_arch = "sparc64", target_arch = "x86", target_arch = "arm", target_arch = "s390x", target_arch = "powerpc64")))]
core::arch::global_asm!(".globl KERNEL_PAGE", ".set KERNEL_PAGE, {page}", page = const PAGE_SIZE);
