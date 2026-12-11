//! Tells the linker to use linker.ld.
//!
//! A build script rather than a flag in .cargo/config.toml because the
//! path has to be absolute: the linker does not run from this directory.

fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR");
    // One script per architecture: where the kernel is loaded, and
    // what a loader expects to find at its start, differ.
    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").expect("cargo sets CARGO_CFG_TARGET_ARCH");
    let script = match arch.as_str() {
        "aarch64" => "linker-aarch64.ld",
        "riscv64" => "linker-riscv64.ld",
        "loongarch64" => "linker-loongarch64.ld",
        _ => "linker.ld",
    };
    println!("cargo:rustc-link-arg-bins=-T{dir}/{script}");
    println!("cargo:rerun-if-changed={script}");
    // The page size the image's parts are aligned to (linker-aarch64.ld):
    // memory/addr.rs's PAGE_SIZE, which the features choose (K205).
    if arch == "riscv64" || arch == "loongarch64" {
        println!("cargo:rustc-link-arg-bins=--defsym=KERNEL_PAGE=0x1000");
    }
    if arch == "aarch64" {
        let page = if std::env::var_os("CARGO_FEATURE_PAGES_64K").is_some() {
            0x10000
        } else if std::env::var_os("CARGO_FEATURE_PAGES_16K").is_some() {
            0x4000
        } else {
            0x1000
        };
        println!("cargo:rustc-link-arg-bins=--defsym=KERNEL_PAGE={page:#x}");
    }

    // For the `big-image` feature: megabytes of ballast that
    // cannot be compressed away or mistaken for zeroes, and that the
    // kernel can check byte by byte once it runs. The rule for byte `i`
    // is repeated in main.rs.
    if std::env::var_os("CARGO_FEATURE_BIG_IMAGE").is_some() {
        let out = std::env::var("OUT_DIR").expect("cargo sets OUT_DIR");
        // 1 MiB: the kernel itself ends past 5 MiB now, well past the
        // 3 MiB the BIOS loader used to stage the whole file at (K130),
        // so the ballast need only make it bigger - and must keep it
        // below 8 MiB, where OVMF keeps memory of its own and the UEFI
        // loader cannot place it. It was 4 MiB, then 3: K117 (text
        // shaping, 370 KB) took the end to 0x825800, and the memory
        // lane's K71 and K92 to 0x861ad8, each past 8 MiB.
        let ballast: Vec<u8> = (0..1024 * 1024u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
        std::fs::write(format!("{out}/ballast.bin"), ballast).expect("writing the ballast");
    }
}
