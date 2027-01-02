//! The user programs built into the kernel image.
//!
//! Until there is a file system to load them from, programs are compiled
//! first (the `user/` crate) and their ELF files embedded here. The
//! loader treats them exactly as it would a file from disk.
//!
//! The `user/` crate is compiled once for each CPU, into a directory
//! named after the target - since hardfloat-1 the programs' hard-float
//! targets, not the kernel's own soft-float ones - and each kernel embeds
//! its own. A few programs
//! exist for one CPU only - those that drive a PC's devices through
//! I/O ports, or test something only one CPU has.

#[cfg(target_arch = "x86_64")]
macro_rules! program {
    ($name:literal) => {
        include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../user/target/x86_64-unknown-none-hardfloat/release/", $name))
    };
}

#[cfg(target_arch = "aarch64")]
macro_rules! program {
    ($name:literal) => {
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../user/target/aarch64-unknown-none/release/",
            $name
        ))
    };
}

/// RISC-V 64 (K169): every program, as on AArch64 (rv-devices-2) - from
/// the RISC-V build's own target directory (the Makefile's RV64_CARGO
/// says why), built by `kernel-riscv64` before the kernel.
#[cfg(target_arch = "riscv64")]
macro_rules! program {
    ($name:literal) => {
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../user/target/riscv64-cc/riscv64gc-unknown-none-elf/release/",
            $name
        ))
    };
}

/// MIPS64 (K173): every program, as on RISC-V (k173-4: init and the
/// services, for the shell) - from the MIPS build's own target directory
/// (the Makefile's MIPS64EL_CARGO), built by `kernel-mips64el` before
/// the kernel. But the debugger's stepee, which is not built for MIPS
/// (its _start and breakpoint are per CPU): empty, as on LoongArch.
#[cfg(target_arch = "mips64")]
macro_rules! mips_program {
    ($name:literal) => {
        include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../user/target/mips64el-cc/mips64el-unknown-none/release/", $name))
    };
}

#[cfg(target_arch = "mips64")]
macro_rules! program {
    ("stepee") => { &[] };
    ($name:literal) => { mips_program!($name) };
}

/// i686 (K175, k175-5b-2): every program, as on RISC-V - from the i686
/// build's own target directory, built by `make user-i686` (which
/// `kernel-i686` runs first) for targets/i686-unknown-none-hardfloat.json.
#[cfg(target_arch = "x86")]
macro_rules! program {
    ($name:literal) => {
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../user/target/i686-unknown-none-hardfloat/release/",
            $name
        ))
    };
}

/// s390x (K172, k172-2): every program `make user-s390x` builds (k172-1),
/// from its own target directory - but `debug` and `stepee`, which are
/// not built for s390x yet (no s390x half of the debugger, K142): empty,
/// as LoongArch's.
#[cfg(target_arch = "s390x")]
macro_rules! program {
    ("debug") => {
        &[]
    };
    ("stepee") => {
        &[]
    };
    ($name:literal) => {
        include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../user/target/s390x-cc/s390x-unknown-none/release/", $name))
    };
}

/// PowerPC64 little-endian (K171, k171-kernel-1): every program `make
/// user-ppc64le` builds (k171-1), from its own target directory - but
/// `debug` and `stepee`, not built for it (no PowerPC half of the
/// debugger, K142): empty, as s390x's.
#[cfg(target_arch = "powerpc64")]
macro_rules! program {
    ("debug") => {
        &[]
    };
    ("stepee") => {
        &[]
    };
    ($name:literal) => {
        include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../user/target/ppc64le-cc/powerpc64le-unknown-none/release/", $name))
    };
}

/// ARMv7-A (K175, k175-armv7-1): every program, from the ARMv7 build's
/// target directory, built by `make user-armv7` (which `kernel-armv7`
/// runs first) for Rust's armv7a-none-eabihf.
#[cfg(target_arch = "arm")]
macro_rules! program {
    ($name:literal) => {
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../user/target/armv7a-none-eabihf/release/",
            $name
        ))
    };
}

/// RV32 (K175, k175-rv32-1): every program, from the RV32 build's
/// target directory, built by `make user-riscv32` (which
/// `kernel-riscv32` runs first) for targets/riscv32gc-unknown-none-elf.json.
#[cfg(target_arch = "riscv32")]
macro_rules! program {
    ($name:literal) => {
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../user/target/riscv32gc-unknown-none-elf/release/",
            $name
        ))
    };
}

/// LoongArch64 (K170, k170-loong-1): every program, from the LoongArch
/// build's own target directory (the Makefile's LA64_CARGO), built by
/// `kernel-loongarch64` before the kernel for Rust's
/// loongarch64-unknown-none. But `debug` and `stepee`, which are not
/// built for LoongArch (their breakpoint and registers are per CPU, and
/// the kernel's debugger has no LoongArch half yet): empty.
#[cfg(target_arch = "loongarch64")]
macro_rules! program {
    ("debug") => {
        &[]
    };
    ("stepee") => {
        &[]
    };
    ($name:literal) => {
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../user/target/loongarch64-cc/loongarch64-unknown-none/release/",
            $name
        ))
    };
}

/// SPARC64 (K173, k173-5): every program, as on MIPS64 - from the
/// SPARC64 build's own target directory (the Makefile's SPARC64_CARGO),
/// built by `kernel-sparc64` before the kernel. But `debug` and
/// `stepee`, which are not built for SPARC64 (their breakpoint and
/// registers are per CPU): empty.
#[cfg(target_arch = "sparc64")]
macro_rules! program {
    ("debug") => {
        &[]
    };
    ("stepee") => {
        &[]
    };
    ($name:literal) => {
        include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../user/target/sparc64-cc/sparc64-unknown-none/release/", $name))
    };
}

pub static HELLO: &[u8] = program!("hello");
pub static PEEK: &[u8] = program!("peek");
pub static CLI: &[u8] = program!("cli");
pub static SPIN: &[u8] = program!("spin");
pub static ECHOD: &[u8] = program!("echod");
pub static ECHOC: &[u8] = program!("echoc");
pub static FS: &[u8] = program!("fs");
/// /dev's devices (J65).
pub static DEV: &[u8] = program!("dev");
/// /proc (J66).
pub static PROC: &[u8] = program!("proc");
/// /mnt (J67): the FAT volume on another disk.
pub static MNT: &[u8] = program!("mnt");
pub static FSCHECK: &[u8] = program!("fscheck");
pub static MEMRO: &[u8] = program!("memro");
pub static HEAPCHECK: &[u8] = program!("heapcheck");
/// High memory's check (K175, k175-8): run by i686's, (k175-9) ARMv7's
/// and (k175-rv32-2) RV32's boot with `hmem`.
#[cfg(any(target_arch = "x86", target_arch = "arm", target_arch = "riscv32"))]
pub static HMEMCHECK: &[u8] = program!("hmemcheck");
/// The debugger's CPU-level checks (K262): `stepcheck` debugs `stepee`,
/// which it starts by the launcher - so `stepee` is in `PROGRAMS`.
pub static STEPCHECK: &[u8] = program!("stepcheck");
pub static STEPEE: &[u8] = program!("stepee");
/// CVE-2018-8897's check (K262): `mov ss` with the trap flag, before a
/// `syscall` and an `int3`.
pub static HELDBACK: &[u8] = program!("heldback");
pub static FOREVER: &[u8] = program!("forever");
/// The disk driver: the same program for a disk on a PCI bus and one
/// at a place in memory.
pub static BLK: &[u8] = program!("blk");
/// The network card's driver: likewise one program for both.
pub static NIC: &[u8] = program!("nic");
/// The network service: the protocols, and who has which port.
pub static NET: &[u8] = program!("net");
/// The screen: the PC's framebuffer, or the one QEMU's AArch64 machine
/// gets with `-device ramfb`.
pub static DISPLAY: &[u8] = program!("display");
/// The terminal (K115): the text console in a window of its own, so
/// that a crash in it leaves the screen and the other windows.
pub static TERM: &[u8] = program!("term");
/// The window manager (K?-window-manager): what the pointer does to the
/// windows, decided in a program of its own; the display draws it.
pub static WM: &[u8] = program!("wm");
/// The file chooser (K279): a service of its own, so that a program is
/// given only the file the user picked in its window, never the files.
pub static CHOOSER: &[u8] = program!("chooser");

/// The system's own programs: the first process, and what it starts.
pub static INIT: &[u8] = program!("init");
/// The first process (K147): it keeps what init must find again, and
/// starts init again when it ends.
pub static KEEPER: &[u8] = program!("keeper");
/// The machine's settings (K150).
pub static SETTINGSD: &[u8] = program!("settingsd");
/// /system (J99, packagefs): the packages in use, read-only.
pub static PACKAGES: &[u8] = program!("packages");
/// The audit log (K113).
pub static AUDITD: &[u8] = program!("auditd");
/// The swap service (E5).
pub static SWAPD: &[u8] = program!("swapd");
/// The memory manager (K86): whom to end when memory is gone.
pub static MEMD: &[u8] = program!("memd");
/// Prepared images (K216): programs that name an interpreter or shared
/// libraries, prepared ahead of time for init to start.
pub static IMAGED: &[u8] = program!("imaged");
/// The keyring (K182): keys a program may use, never read.
pub static KEYD: &[u8] = program!("keyd");
/// Logging in from another machine (K185, logind-1): whose session an
/// SSH connection may start, checked again here, never in sshd.
pub static LOGIND: &[u8] = program!("logind");
/// The machine's sshd (K185 step 5, sshd-4): a service init starts when
/// an administrator asks, or at each boot once an administrator kept it
/// on (sshd-boot-1), with the network and logind's name only. A
/// user's own sshd (sshd-2's) is the same program, from the disk.
pub static SSHD: &[u8] = program!("sshd");
/// WireGuard's tunnels (wireguard-1): a service init starts when an
/// administrator asks (`service start wireguard`), or at each boot once
/// kept on - the tunnel as a card, "nic.wg", for the network service.
pub static WIREGUARD: &[u8] = program!("wireguard");
/// SMB shares as files (smb-1, K302): /mnt/smb/NAME/SHARE, mounted by
/// the `smb` command on smb.admin. Holds the network service and
/// nothing of the disk.
pub static SMBFS: &[u8] = program!("smbfs");
pub static SHELL: &[u8] = program!("shell");
pub static REGISTRY: &[u8] = program!("registry");
/// Switches the machine off and resets it, when init asks: ACPI's ports
/// on a PC, the POWER call (PSCI) on AArch64 (src/power.rs).
pub static POWER: &[u8] = program!("power");
/// Hibernation (K245), built in for one reason: init starts it with the
/// keyring's hibernation channel (`hibernate image --keyring`), and a
/// program handed that may come only from the system's read-only image,
/// never from a file a user could change. x86-64 only, as its snapshot.
#[cfg(target_arch = "x86_64")]
pub static HIBERNATE: &[u8] = program!("hibernate");
/// The system log service (K136): the kernel's log ring, kept in a file.
pub static LOGD: &[u8] = program!("logd");
/// An update's packages tried at each start, and put back by themselves
/// if the start never came up (J102): init starts it before the services.
/// Built in, so that it runs whatever the disk holds - every CPU's.
pub static PKGBOOT: &[u8] = program!("pkgboot");
/// The Software window's changes (K236, appstore-1): installs, updates
/// and removes packages for an administrator's window, on
/// "software.admin". Built in, as the packages service is, so the disk's
/// own packages never decide what changes them.
pub static SOFTWARED: &[u8] = program!("softwared");

/// Marks the kernel that came up good (K132): init starts it, with the
/// slot the loader named. Built in, so that it runs whatever the disk
/// holds; the shell runs the copy in /bin. The UEFI loader is a PC's.
#[cfg(target_arch = "x86_64")]
pub static KERNELS: &[u8] = program!("kernels");

/// PC only: they use I/O ports, a segment register, or a PC's own
/// keyboard controller.
#[cfg(target_arch = "x86_64")]
mod pc {
    pub static GS: &[u8] = program!("gs");
    pub static PORT: &[u8] = program!("port");
    pub static KBD: &[u8] = program!("kbd");
}

/// The drivers of PCI devices: on a PC, and on AArch64 machines with a
/// PCI Express bus (K167). The SATA disk driver (AHCI).
pub static AHCI: &[u8] = program!("ahci");
/// The NVMe disk driver.
pub static NVME: &[u8] = program!("nvme");
/// The SD card reader's driver (K220).
pub static SDHCI: &[u8] = program!("sdhci");
/// The Intel Ethernet card's driver.
pub static E1000: &[u8] = program!("e1000");
/// Intel's I219, the chipset's Ethernet (K5).
pub static I219: &[u8] = program!("i219");
/// Intel's igb family of gigabit cards: the 82576, and its successors
/// once each is seen working (igb-1, K308).
pub static IGB: &[u8] = program!("igb");
/// Realtek's RTL8111/8168 Ethernet card's driver (K6).
pub static RTL8168: &[u8] = program!("rtl8168");
/// The USB bus driver (an xHCI controller and its hubs), and its class
/// drivers: keyboards and mice, sticks (K78).
pub static USB: &[u8] = program!("usb");
pub static USBHID: &[u8] = program!("usbhid");
pub static USBSTORAGE: &[u8] = program!("usbstorage");
pub static USBSERIAL: &[u8] = program!("usbserial");
/// USB network adapters' driver (usbnet-1): CDC-ECM, served as a card.
pub static USBNET: &[u8] = program!("usbnet");
/// The USB Bluetooth radios' transport (K219).
pub static USBBT: &[u8] = program!("usbbt");
/// The Bluetooth host (K219): HCI over usbbt's link, no hardware of its own.
pub static BTD: &[u8] = program!("btd");
/// The Wi-Fi station (K218, k218-sim-1): with its simulated card until a
/// card's driver exists; init starts it only for the `wifisim` word.
pub static WLAN: &[u8] = program!("wlan");
/// A simulated Bluetooth radio with two LE keyboards (bt-sim-1): init
/// starts it in usbbt's place only for the `btsim` word.
pub static BTSIM: &[u8] = program!("btsim");
pub static USBAUDIO: &[u8] = program!("usbaudio");
/// A virtio GPU's driver (K123): the screen, where the firmware made
/// none.
pub static GPU: &[u8] = program!("gpu");
/// QEMU's standard VGA's driver (K217): the screen's mode, when asked.
pub static BOCHS: &[u8] = program!("bochs");
/// Intel's built-in graphics' driver, generations 9-12 (k217-kms-1): the
/// screen's mode, when asked.
pub static IGFX: &[u8] = program!("igfx");
/// A laptop's touchpad on I2C (i2c-hid-1, K220): Intel's Serial IO I2C
/// controllers and the HID-over-I2C devices the firmware puts on them.
pub static I2CHID: &[u8] = program!("i2chid");
/// The TPM's driver (tpmd-1, K182): its FIFO registers, from ACPI's
/// TPM2 - started where the kernel found one (a PC's, so far).
pub static TPMD: &[u8] = program!("tpmd");
/// The sound card's driver (K47): an HD Audio controller.
pub static AUDIO: &[u8] = program!("audio");
/// The audio service (K47): several programs' sound mixed for the
/// driver.
pub static MIXER: &[u8] = program!("mixer");
/// The volume kept across boots (K237): settingsd's audio.volume put on
/// the mixer.
pub static VOLUMED: &[u8] = program!("volumed");
/// Multicast DNS and DNS-SD (mdns-1): `.local` names and the services on
/// the link; this machine announced only with mdns.announce=yes.
pub static MDNSD: &[u8] = program!("mdnsd");
/// The CPUs' power policy (K157, k157-cpu-power-1): the idle limit and
/// the speed limits from the power profile, on the cpu-power handle.
pub static CPUPOWER: &[u8] = program!("cpupower");
/// The test device's driver (K27, K80): QEMU's edu, its DMA checked
/// through the IOMMU - VT-d or AMD-Vi on the PC, the SMMUv3 on AArch64.
pub static EDU: &[u8] = program!("edu");
/// QEMU virt's GPIO controller's driver (platform-dev-1): a device-tree
/// node granted as a platform device, its PrimeCell ID checked and its
/// pins said as they fire.
#[cfg(not(target_arch = "x86_64"))]
pub static PL061: &[u8] = program!("pl061");
/// A laptop's GPIO pin controllers (platform-dev-1, K220): the touchpad's
/// interrupt pin, on the platform devices power was granted.
#[cfg(target_arch = "x86_64")]
pub static GPIO: &[u8] = program!("gpio");
/// The packaged drivers' manager (ddk-1): a signed package's driver for
/// a device no row of the device table takes, started only where an
/// IOMMU confines the device - the PC's VT-d in 0.x.
#[cfg(target_arch = "x86_64")]
pub static DRIVERS: &[u8] = program!("drivers");
/// The virtio console's driver (K280): where logd writes the system's
/// log under a hypervisor, a batch of lines a VM exit, instead of COM1.
/// The PC's `virtio-serial-pci` and AArch64's `virtio-serial-device`.
pub static VCONSOLE: &[u8] = program!("vconsole");
#[cfg(target_arch = "x86_64")]
pub use pc::*;
/// i686 (K175): `gs`, whose i686 case has nothing to test and says so -
/// in the user check as the PC's is.
#[cfg(target_arch = "x86")]
pub static GS: &[u8] = program!("gs");

/// One memory object mapped again and again (map-limit-1): its page
/// tables are counted against it, and stop it at its limit - the
/// self-test's `mappings`. On the 64-bit ports whose boots are tested
/// on every change of the kernel (x86_64, AArch64, RISC-V).
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64"))]
pub static MAPFLOOD: &[u8] = program!("mapflood");
/// A program tied to its starter by a lifeline (map-limit-1, K300): the
/// self-test's `lifelines`, on the same three.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64"))]
pub static TETHER: &[u8] = program!("tether");

/// Code made at run time behind the jit handle (jit-1), checked by the
/// kernel's own self-test where the boots have no disk of C programs
/// for jitcheck (ports-32-jit-1: selftest's `jit`; ports-64-jit-1: the
/// 64-bit ports' too).
#[cfg(any(
    target_arch = "x86",
    target_arch = "arm",
    target_arch = "riscv32",
    target_arch = "loongarch64",
    target_arch = "powerpc64",
    target_arch = "s390x",
    target_arch = "mips64",
    target_arch = "sparc64"
))]
pub static JITRUN: &[u8] = program!("jitrun");
/// K251's register messages through the 32-bit CPUs' argument block
/// (ports-32-jit-1), and in the 64-bit ports' registers (ports-64-jit-1):
/// in their user check, where no ipcbench runs.
#[cfg(any(
    target_arch = "x86",
    target_arch = "arm",
    target_arch = "riscv32",
    target_arch = "loongarch64",
    target_arch = "powerpc64",
    target_arch = "s390x",
    target_arch = "mips64",
    target_arch = "sparc64"
))]
pub static REGSCHECK: &[u8] = program!("regscheck");

/// AArch64 and RISC-V: it checks registers by name.
#[cfg(not(target_arch = "x86_64"))]
pub static REGS: &[u8] = program!("regs");
/// RISC-V's first C program (K169): the C library's thread-locals,
/// checked by its exit code (libc/programs/ctls.c). Built by the
/// Makefile's `kernel-riscv64` into build/c-riscv64.
#[cfg(target_arch = "riscv64")]
pub static CTLS: &[u8] = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../build/c-riscv64/ctls"));
/// LoongArch64's first C program (K170, k170-loong-1): the same check,
/// its tp read and checked as RISC-V's. Built by the Makefile's
/// `cprogs-loongarch64` (which `kernel-loongarch64` runs first) into
/// build/c-loongarch64.
#[cfg(target_arch = "loongarch64")]
pub static CTLS: &[u8] = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../build/c-loongarch64/ctls"));
/// i686's first C program (k175-5b-2): the same check, of the
/// thread-locals through GS. Built by the Makefile's `ctls-i686` into
/// build/c-i686.
#[cfg(target_arch = "x86")]
pub static CTLS: &[u8] = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../build/c-i686/ctls"));
/// ARMv7's first C program (k175-armv7-2): the same check, of the
/// thread-locals through TPIDRURO (clang's `mrc p15, 0, rN, c13, c0,
/// 3`), which the switch loads (arch/arm/context.rs). Built by the
/// Makefile's `cprogs-armv7` into build/c-armv7.
#[cfg(target_arch = "arm")]
pub static CTLS: &[u8] = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../build/c-armv7/ctls"));
/// RV32's first C program (k175-rv32-2): the same check, with its tp
/// read and checked too. Built by the Makefile's `cprogs-riscv32`
/// (which `kernel-riscv32` runs first) into build/c-riscv32.
#[cfg(target_arch = "riscv32")]
pub static CTLS: &[u8] = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../build/c-riscv32/ctls"));
/// AArch64 and RISC-V, so far: the disk driver's test. (The PC's disk
/// holds the system's files, and is tested by using them.)
#[cfg(not(target_arch = "x86_64"))]
pub static BLKCHECK: &[u8] = program!("blkcheck");
/// AArch64 and RISC-V: the serial port's driver - keyboard and screen in
/// one (a PL011 or a 16550).
#[cfg(not(target_arch = "x86_64"))]
pub static SERIAL: &[u8] = program!("serial");
/// AArch64 and RISC-V, so far: the virtio keyboards' and pointers' driver.
/// (The PC's QEMU offers them only through the modern PCI interface,
/// which no driver here speaks; its PS/2 mouse is kbd's.)
#[cfg(not(target_arch = "x86_64"))]
pub static HID: &[u8] = program!("hid");
/// virtio-snd's driver (K127) - sound on a machine with no HD Audio,
/// served as `audio` serves it. Not on the PC. Built in on every other
/// CPU since night-b17's merge: AArch64's, RISC-V's and LoongArch's
/// programs share one list (K169, K170), and RISC-V's `virt` has the
/// same device.
#[cfg(not(target_arch = "x86_64"))]
pub static VSOUND: &[u8] = program!("vsound");

/// The programs the user-mode self-test runs, and how each must end:
/// with an exit code of its own, or killed for breaking a rule.
#[cfg(target_arch = "x86_64")]
pub static USER_CHECK: &[(&str, &[u8], i64)] = &[
    ("hello", HELLO, 42),
    ("peek", PEEK, abi::KILLED),
    ("cli", CLI, abi::KILLED),
    ("port", PORT, abi::KILLED),
    ("memro", MEMRO, abi::KILLED),
    ("spin", SPIN, 0),
    ("heapcheck", HEAPCHECK, 0),
    ("gs", GS, abi::KILLED),
];

#[cfg(target_arch = "aarch64")]
pub static USER_CHECK: &[(&str, &[u8], i64)] = &[
    ("hello", HELLO, 42),
    ("peek", PEEK, abi::KILLED),
    ("cli", CLI, abi::KILLED),
    ("memro", MEMRO, abi::KILLED),
    ("spin", SPIN, 0),
    ("heapcheck", HEAPCHECK, 0),
    ("regs", REGS, 0),
];

/// LoongArch64's first programs (K170, k170-loong-1): RISC-V's checks
/// - with `regs`, written for LoongArch - and, as the 64-bit ports',
/// regscheck (K251's register messages in a1-a5); ctls, the first C
/// program.
#[cfg(target_arch = "loongarch64")]
pub static USER_CHECK: &[(&str, &[u8], i64)] = &[
    ("hello", HELLO, 42),
    ("peek", PEEK, abi::KILLED),
    ("cli", CLI, abi::KILLED),
    ("memro", MEMRO, abi::KILLED),
    ("spin", SPIN, 0),
    ("heapcheck", HEAPCHECK, 0),
    ("regs", REGS, 0),
    ("ctls", CTLS, 0),
    ("regscheck", REGSCHECK, 0),
];

/// SPARC64's first programs (K173, k173-5): MIPS64's checks (with
/// regscheck, ports-64-jit-1: K251's register messages in %o1-%o5).
#[cfg(target_arch = "sparc64")]
pub static USER_CHECK: &[(&str, &[u8], i64)] = &[
    ("hello", HELLO, 42),
    ("peek", PEEK, abi::KILLED),
    ("cli", CLI, abi::KILLED),
    ("memro", MEMRO, abi::KILLED),
    ("spin", SPIN, 0),
    ("heapcheck", HEAPCHECK, 0),
    ("regs", REGS, 0),
    ("regscheck", REGSCHECK, 0),
];

/// MIPS64's first programs (K173): AArch64's checks (with regscheck,
/// ports-64-jit-1: K251's register messages in a1-a5).
#[cfg(target_arch = "mips64")]
pub static USER_CHECK: &[(&str, &[u8], i64)] = &[
    ("hello", HELLO, 42),
    ("peek", PEEK, abi::KILLED),
    ("cli", CLI, abi::KILLED),
    ("memro", MEMRO, abi::KILLED),
    ("spin", SPIN, 0),
    ("heapcheck", HEAPCHECK, 0),
    ("regs", REGS, 0),
    ("regscheck", REGSCHECK, 0),
];

/// s390x's first programs (K172, k172-2): AArch64's checks but `regs`
/// (whose registers are each CPU's own, and have no s390x half yet);
/// regscheck (ports-64-jit-1): K251's register messages in r3-r7.
#[cfg(target_arch = "s390x")]
pub static USER_CHECK: &[(&str, &[u8], i64)] = &[
    ("hello", HELLO, 42),
    ("peek", PEEK, abi::KILLED),
    ("cli", CLI, abi::KILLED),
    ("memro", MEMRO, abi::KILLED),
    ("spin", SPIN, 0),
    ("heapcheck", HEAPCHECK, 0),
    ("regscheck", REGSCHECK, 0),
];

/// PowerPC64's first programs (K171): s390x's - AArch64's checks but
/// `regs`, which has no PowerPC half yet; regscheck (ports-64-jit-1):
/// K251's register messages in r4-r8.
#[cfg(target_arch = "powerpc64")]
pub static USER_CHECK: &[(&str, &[u8], i64)] = &[
    ("hello", HELLO, 42),
    ("peek", PEEK, abi::KILLED),
    ("cli", CLI, abi::KILLED),
    ("memro", MEMRO, abi::KILLED),
    ("spin", SPIN, 0),
    ("heapcheck", HEAPCHECK, 0),
    ("regscheck", REGSCHECK, 0),
];

/// i686 (K175, k175-5b-2): AArch64's checks but `regs` (not written for
/// i686), with `gs`, whose i686 case says there is no `swapgs` to test
/// and ends with 0, and ctls (the C library's thread-locals through GS),
/// as RISC-V's.
#[cfg(target_arch = "x86")]
pub static USER_CHECK: &[(&str, &[u8], i64)] = &[
    ("hello", HELLO, 42),
    ("peek", PEEK, abi::KILLED),
    ("cli", CLI, abi::KILLED),
    ("memro", MEMRO, abi::KILLED),
    ("spin", SPIN, 0),
    ("heapcheck", HEAPCHECK, 0),
    ("gs", GS, 0),
    ("ctls", CTLS, 0),
    ("regscheck", REGSCHECK, 0),
];

/// ARMv7-A's first programs (K175, k175-armv7-1): AArch64's checks but
/// `regs` (not written for ARMv7 yet); and ctls, the first C program
/// (k175-armv7-2), as RISC-V's and i686's.
#[cfg(target_arch = "arm")]
pub static USER_CHECK: &[(&str, &[u8], i64)] = &[
    ("hello", HELLO, 42),
    ("peek", PEEK, abi::KILLED),
    ("cli", CLI, abi::KILLED),
    ("memro", MEMRO, abi::KILLED),
    ("spin", SPIN, 0),
    ("heapcheck", HEAPCHECK, 0),
    ("ctls", CTLS, 0),
    ("regscheck", REGSCHECK, 0),
];

/// RV32's first programs (K175, k175-rv32-1): AArch64's checks but
/// `regs` (not written for RV32 yet); ctls since k175-rv32-2, RV32's
/// C library being built.
#[cfg(target_arch = "riscv32")]
pub static USER_CHECK: &[(&str, &[u8], i64)] = &[
    ("hello", HELLO, 42),
    ("peek", PEEK, abi::KILLED),
    ("cli", CLI, abi::KILLED),
    ("memro", MEMRO, abi::KILLED),
    ("spin", SPIN, 0),
    ("heapcheck", HEAPCHECK, 0),
    ("ctls", CTLS, 0),
    ("regscheck", REGSCHECK, 0),
];

/// RISC-V's first programs (K169): AArch64's checks, and ctls.
#[cfg(target_arch = "riscv64")]
pub static USER_CHECK: &[(&str, &[u8], i64)] = &[
    ("hello", HELLO, 42),
    ("peek", PEEK, abi::KILLED),
    ("cli", CLI, abi::KILLED),
    ("memro", MEMRO, abi::KILLED),
    ("spin", SPIN, 0),
    ("heapcheck", HEAPCHECK, 0),
    ("regs", REGS, 0),
    ("ctls", CTLS, 0),
];


/// The programs a launcher can start, by name.
#[cfg(target_arch = "x86_64")]
static PROGRAMS: &[(&str, &[u8])] = &[
    ("kbd", KBD),
    ("shell", SHELL),
    ("display", DISPLAY),
    ("term", TERM),
    ("wm", WM),
    ("chooser", CHOOSER),
    // keeper starts it, and starts it again (K147).
    ("init", INIT),
    ("settingsd", SETTINGSD),
    ("auditd", AUDITD),
    ("swapd", SWAPD),
    ("memd", MEMD),
    ("imaged", IMAGED),
    ("keyd", KEYD),
    ("logind", LOGIND),
    ("sshd", SSHD),
    ("wireguard", WIREGUARD),
    ("smbfs", SMBFS),
    ("fs", FS),
    ("mnt", MNT),
    ("dev", DEV),
    ("proc", PROC),
    ("packages", PACKAGES),
    ("blk", BLK),
    ("ahci", AHCI),
    ("nvme", NVME),
    ("sdhci", SDHCI),
    ("e1000", E1000),
    ("i219", I219),
    ("igb", IGB),
    ("rtl8168", RTL8168),
    ("usb", USB),
    ("usbhid", USBHID),
    ("usbstorage", USBSTORAGE),
    ("usbserial", USBSERIAL),
    ("usbnet", USBNET),
    ("usbbt", USBBT),
    ("btd", BTD),
    ("wlan", WLAN),
    ("btsim", BTSIM),
    ("usbaudio", USBAUDIO),
    ("gpu", GPU),
    ("bochs", BOCHS),
    ("igfx", IGFX),
    ("i2chid", I2CHID),
    ("drivers", DRIVERS),
    ("tpmd", TPMD),
    ("audio", AUDIO),
    ("mixer", MIXER),
    ("volumed", VOLUMED),
    ("mdnsd", MDNSD),
    ("cpupower", CPUPOWER),
    ("edu", EDU),
    ("gpio", GPIO),
    ("vconsole", VCONSOLE),
    ("nic", NIC),
    ("net", NET),
    ("registry", REGISTRY),
    ("power", POWER),
    ("hibernate", HIBERNATE),
    ("logd", LOGD),
    ("pkgboot", PKGBOOT),
    ("softwared", SOFTWARED),
    ("kernels", KERNELS),
    ("echod", ECHOD),
    ("echoc", ECHOC),
    ("hello", HELLO),
    ("peek", PEEK),
    ("stepee", STEPEE),
];

/// On AArch64 and RISC-V (K169) the serial port's driver is keyboard
/// and screen in one -
/// unless the machine has a screen, and virtio devices to type with.
#[cfg(not(target_arch = "x86_64"))]
static PROGRAMS: &[(&str, &[u8])] = &[
    ("serial", SERIAL),
    ("display", DISPLAY),
    ("term", TERM),
    ("wm", WM),
    ("chooser", CHOOSER),
    ("hid", HID),
    ("shell", SHELL),
    // keeper starts it, and starts it again (K147).
    ("init", INIT),
    ("settingsd", SETTINGSD),
    ("auditd", AUDITD),
    ("swapd", SWAPD),
    ("memd", MEMD),
    ("imaged", IMAGED),
    ("keyd", KEYD),
    ("logind", LOGIND),
    ("sshd", SSHD),
    ("wireguard", WIREGUARD),
    ("smbfs", SMBFS),
    ("fs", FS),
    ("mnt", MNT),
    ("dev", DEV),
    ("proc", PROC),
    ("packages", PACKAGES),
    ("blk", BLK),
    ("ahci", AHCI),
    ("nvme", NVME),
    ("sdhci", SDHCI),
    ("e1000", E1000),
    ("i219", I219),
    ("igb", IGB),
    ("rtl8168", RTL8168),
    ("usb", USB),
    ("usbhid", USBHID),
    ("usbstorage", USBSTORAGE),
    ("usbserial", USBSERIAL),
    ("usbnet", USBNET),
    ("usbbt", USBBT),
    ("btd", BTD),
    ("wlan", WLAN),
    ("btsim", BTSIM),
    ("usbaudio", USBAUDIO),
    ("gpu", GPU),
    ("bochs", BOCHS),
    ("igfx", IGFX),
    ("i2chid", I2CHID),
    ("tpmd", TPMD),
    ("audio", AUDIO),
    ("mixer", MIXER),
    ("volumed", VOLUMED),
    ("mdnsd", MDNSD),
    ("cpupower", CPUPOWER),
    ("edu", EDU),
    ("pl061", PL061),
    ("vconsole", VCONSOLE),
    ("vsound", VSOUND),
    ("nic", NIC),
    ("net", NET),
    ("registry", REGISTRY),
    ("power", POWER),
    ("logd", LOGD),
    ("pkgboot", PKGBOOT),
    ("softwared", SOFTWARED),
    ("echod", ECHOD),
    ("echoc", ECHOC),
    ("hello", HELLO),
    ("peek", PEEK),
    ("stepee", STEPEE),
];

pub fn find(name: &str) -> Option<(&'static str, &'static [u8])> {
    PROGRAMS.iter().find(|(n, _)| *n == name).copied()
}
