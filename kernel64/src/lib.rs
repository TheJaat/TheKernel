//! The portable, testable core of the TheTaaJ kernel.
//!
//! Everything in this library is pure logic: data structures and
//! algorithms that never touch hardware directly. That is what lets it
//! compile for the host too, so `cargo test` runs it under Linux - with a
//! debugger, sanitizers and thousands of iterations - before it ever
//! runs inside the kernel.
//!
//! The kernel binary (main.rs) adds what cannot be tested this way: the
//! architecture layer, the console, and the glue that points these
//! structures at real memory.

// no_std for the kernel; the full std when compiled for host tests.
#![cfg_attr(not(test), no_std)]
// MIPS64 (K173): its `global_asm!` (memory/addr.rs) is not stable yet.
#![cfg_attr(any(target_arch = "mips64", target_arch = "sparc64"), feature(asm_experimental_arch))]

// Vec and friends. In the kernel they come from its heap (mm.rs); in
// host tests, from the host's allocator.
extern crate alloc;

pub mod aarch64;
pub mod account;
pub mod acpi;
pub mod bootinfo;
pub mod bootseed;
pub mod cachelines;
pub mod chacha;
pub mod crashrecord;
pub mod crashvar;
pub mod efiruntime;
pub mod crashreport;
pub mod cap;
pub mod channel;
pub mod devicetree;
pub mod dtthermal;
pub mod scmi;
pub mod platform_check;
pub mod display;
pub mod elf;
pub mod ends;
pub mod exec;
pub mod job;
pub mod fwcfg;
pub mod gdbstub;
pub mod gic;
pub mod hwdebug;
pub mod hotplug;
pub mod irqmove;
pub mod hypervisor;
pub mod ioports;
pub mod logmerge;
pub mod logring;
pub mod memory;
pub mod muldiv;
pub mod nospec;
pub mod paging;
pub mod pl011;
pub mod pci;
pub mod acs;
pub mod policy;
pub mod psci;
pub mod protections;
pub mod queue;
pub mod synchold;
pub mod regions;
pub mod robust;
pub mod slew;
pub mod riscv64;
pub mod riscv32;
pub mod loongarch64;
pub mod mips64;
pub mod ppc64;
pub mod sparc64;
pub mod i686;
pub mod s390x;
pub mod armv7;
pub mod rtc;
pub mod sched;
pub mod sigqueue;
pub mod smbios;
pub mod smp;
pub mod sync;
pub mod topology;
pub mod vtd;
pub mod xstate;
pub mod waits;
pub mod waitnote;
pub mod portreply;
pub mod portkeys;
pub mod portwhat;
pub mod amdvi;
pub mod iotables;
pub mod irqtime;
pub mod irqshare;
pub mod smmuv3;
pub mod riscviommu;
pub mod saylimit;
pub mod symbols;
pub mod tscrate;
pub mod tickwindow;
pub mod energy;
pub mod idle;
pub mod incall;
pub mod perf;
pub mod dtime;
pub mod cpupower;
pub mod throttle;
pub mod hibernate;
pub mod thermal;
pub mod hangs;
pub mod pnmi;
pub mod sbsawdt;
pub mod wdat;
pub mod tpm2;
pub mod netdebug;
pub mod sha256;
