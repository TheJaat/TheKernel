//! More than one CPU: the decisions, separate from the machine.
//!
//! A PC starts with one CPU running - the "boot CPU" - and the others
//! switched on but doing nothing, each waiting to be told where to
//! begin. Telling them is done through the local APIC, by sending two
//! kinds of message to another CPU's APIC id:
//!
//!   INIT      "reset yourself, and wait"
//!   STARTUP   "begin executing at this page" - in 16-bit real mode, so
//!             the page must be below 1 MiB, and the message has room
//!             for nothing but its number
//!
//! What is here is what can be decided without touching an APIC, and so
//! can be tested on the host: which CPUs to start and what to call them,
//! and what the two messages look like.

use alloc::vec::Vec;

use crate::acpi::Processor;

/// The most CPUs the kernel will use. Each one costs a stack and its
/// own descriptor tables; more than this are left asleep, and said so.
/// 16 until K74 (journal entry 251); sets of CPUs were one `u64` until
/// K102, which held it at 64. Now `CpuSet` is as wide as this says.
/// 32 on a 32-bit CPU (K175, k175-design-1): the kernel's 2 GiB holds
/// each CPU's temporary mappings (memory::windows) and stacks.
#[cfg(target_pointer_width = "64")]
pub const MAX_CPUS: usize = 256;
#[cfg(target_pointer_width = "32")]
pub const MAX_CPUS: usize = 32;

/// Which CPU a device's interrupt entry `entry` is raised on (K79), of
/// `cpus` started (numbered 0 up): entry n on CPU n, round the CPUs
/// there are - so a device's queues, one per entry, are taken on
/// different CPUs. The one rule for both CPUs' controllers (the PC's
/// local APICs, AArch64's GIC); none started yet, the boot CPU.
pub fn entry_cpu(entry: usize, cpus: usize) -> usize {
    entry % cpus.max(1)
}

/// A value on a cache line of its own (K252, k252-wake-2): for a CPU's
/// own counters and words kept in an array by CPU. Packed, eight or more
/// CPUs' words shared a line, and each CPU's write - at every switch,
/// tick, interrupt or system call - took the line from the others, whose
/// next look then missed in their caches (false sharing, on the way of
/// every wake-up). 64 bytes: the line of every x86_64 and AArch64 CPU
/// the kernel runs on.
#[repr(align(64))]
pub struct Padded<T>(pub T);

impl<T> Padded<T> {
    pub const fn new(value: T) -> Padded<T> {
        Padded(value)
    }
}

impl<T> core::ops::Deref for Padded<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

/// How many 64-bit words a set of MAX_CPUS CPUs takes.
const WORDS: usize = MAX_CPUS.div_ceil(64);

/// A set of CPUs, by the kernel's numbers (K102): a bit each, as wide as
/// MAX_CPUS. Was a `u64` everywhere - a thread's affinity, the CPUs to
/// interrupt, those to flush - which held the kernel to 64 CPUs.
///
/// Programs still name CPUs with a `u64` (the system calls' affinity):
/// `from_mask` takes one, all ones meaning every CPU there will ever be,
/// not just the first 64.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub struct CpuSet([u64; WORDS]);

impl CpuSet {
    pub const EMPTY: CpuSet = CpuSet([0; WORDS]);
    pub const ALL: CpuSet = CpuSet([u64::MAX; WORDS]);

    /// Just `cpu`.
    pub const fn one(cpu: usize) -> CpuSet {
        let mut words = [0; WORDS];
        words[cpu / 64] = 1 << (cpu % 64);
        CpuSet(words)
    }

    /// CPUs 0 to `count` - 1.
    pub fn first(count: usize) -> CpuSet {
        let mut set = CpuSet::EMPTY;
        for cpu in 0..count.min(MAX_CPUS) {
            set.insert(cpu);
        }
        set
    }

    /// A program's mask: bit n for CPU n, of the first 64; all ones is
    /// every CPU.
    pub const fn from_mask(mask: u64) -> CpuSet {
        if mask == u64::MAX {
            return CpuSet::ALL;
        }
        let mut words = [0; WORDS];
        words[0] = mask;
        CpuSet(words)
    }

    /// The set as a program's mask: all ones if it is every CPU, else
    /// its first 64 CPUs.
    pub fn to_mask(&self) -> u64 {
        if *self == CpuSet::ALL { u64::MAX } else { self.0[0] }
    }

    pub const fn contains(&self, cpu: usize) -> bool {
        cpu < MAX_CPUS && self.0[cpu / 64] & (1 << (cpu % 64)) != 0
    }

    pub fn insert(&mut self, cpu: usize) {
        if cpu < MAX_CPUS {
            self.0[cpu / 64] |= 1 << (cpu % 64);
        }
    }

    pub fn remove(&mut self, cpu: usize) {
        if cpu < MAX_CPUS {
            self.0[cpu / 64] &= !(1 << (cpu % 64));
        }
    }

    /// The set without `cpu`.
    pub fn without(mut self, cpu: usize) -> CpuSet {
        self.remove(cpu);
        self
    }

    pub fn is_empty(&self) -> bool {
        self.0.iter().all(|&word| word == 0)
    }

    pub fn intersection(&self, other: &CpuSet) -> CpuSet {
        let mut words = self.0;
        for (word, theirs) in words.iter_mut().zip(other.0) {
            *word &= theirs;
        }
        CpuSet(words)
    }

    /// The set without any CPU of `other`.
    pub fn difference(&self, other: &CpuSet) -> CpuSet {
        let mut words = self.0;
        for (word, theirs) in words.iter_mut().zip(other.0) {
            *word &= !theirs;
        }
        CpuSet(words)
    }

    pub fn len(&self) -> usize {
        self.0.iter().map(|word| word.count_ones() as usize).sum()
    }

    /// The CPUs in it, lowest first. Word by word, a bit at a time
    /// (`Bits`): a set of one or two CPUs is a few steps, not MAX_CPUS
    /// (sched-32 - poking and TLB shootdowns walk theirs).
    pub fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        self.0.iter().enumerate().flat_map(|(n, &word)| Bits(word).map(move |bit| n * 64 + bit))
    }
}

/// The bits set in a word, lowest first.
struct Bits(u64);

impl Iterator for Bits {
    type Item = usize;

    fn next(&mut self) -> Option<usize> {
        if self.0 == 0 {
            return None;
        }
        let bit = self.0.trailing_zeros() as usize;
        self.0 &= self.0 - 1; // the lowest bit cleared
        Some(bit)
    }
}

/// The bytes a set of MAX_CPUS CPUs takes in a program's buffer
/// (call::SCHED_AFFINITY, K258): bit n of byte i is CPU 8i + n.
pub const SET_BYTES: usize = MAX_CPUS / 8;

impl CpuSet {
    /// A program's buffer as a set: bit n of byte i is CPU 8i + n. Bits
    /// for CPUs past MAX_CPUS are ignored - there are none - so a buffer
    /// of any length means what it can (K258).
    pub fn from_bytes(bytes: &[u8]) -> CpuSet {
        let mut set = CpuSet::EMPTY;
        for (i, &byte) in bytes.iter().take(SET_BYTES).enumerate() {
            set.0[i / 8] |= u64::from(byte) << (8 * (i % 8));
        }
        set
    }

    /// The set into a program's buffer, as `from_bytes` reads one: as
    /// much of it as fits, and zeros in the rest of `out`.
    pub fn to_bytes(&self, out: &mut [u8]) {
        for (i, byte) in out.iter_mut().enumerate() {
            *byte = if i < SET_BYTES { (self.0[i / 8] >> (8 * (i % 8))) as u8 } else { 0 };
        }
    }

    /// Only the CPUs among the first `count` - those there are.
    pub fn among_first(&self, count: usize) -> CpuSet {
        self.intersection(&CpuSet::first(count))
    }
}

/// A thread's or process's CPUs into a program's buffer (K258): those
/// there are (`cpus`), zeros in the rest. InvalidArgument, and nothing
/// written, if one of them does not fit: a program would otherwise take
/// the thread for kept to fewer CPUs than it is. A buffer covering every
/// CPU in the set is enough, however short.
pub fn affinity_to_program(set: &CpuSet, cpus: usize, out: &mut [u8]) -> Result<(), abi::Error> {
    let set = set.among_first(cpus);
    if set.iter().any(|cpu| cpu / 8 >= out.len()) {
        return Err(abi::Error::InvalidArgument);
    }
    set.to_bytes(out);
    Ok(())
}

/// The CPUs a program asks a thread or process to run on (K258): its
/// buffer's set, with the CPUs that are not there (`cpus` there are)
/// left out; refused if none is left - a thread kept to no CPU would
/// never run again.
pub fn affinity_from_program(bytes: &[u8], cpus: usize) -> Result<CpuSet, abi::Error> {
    let set = CpuSet::from_bytes(bytes).among_first(cpus);
    if set.is_empty() { Err(abi::Error::InvalidArgument) } else { Ok(set) }
}

impl core::fmt::Debug for CpuSet {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        f.debug_set().entries(self.iter()).finish()
    }
}

/// A set of CPUs that several CPUs add to at once, and one takes.
pub struct AtomicCpuSet([core::sync::atomic::AtomicU64; WORDS]);

impl AtomicCpuSet {
    pub const fn new() -> AtomicCpuSet {
        AtomicCpuSet([const { core::sync::atomic::AtomicU64::new(0) }; WORDS])
    }

    pub fn insert(&self, cpu: usize) {
        if cpu < MAX_CPUS {
            self.0[cpu / 64].fetch_or(1 << (cpu % 64), core::sync::atomic::Ordering::SeqCst);
        }
    }

    pub fn remove(&self, cpu: usize) {
        if cpu < MAX_CPUS {
            self.0[cpu / 64].fetch_and(!(1 << (cpu % 64)), core::sync::atomic::Ordering::SeqCst);
        }
    }

    /// Everything in it, which is left empty.
    ///
    /// A word that reads 0 is not swapped (K252, k252-wake-2): a swap of
    /// 0 for 0 changes nothing a reader could tell from the load - an
    /// insert after the load is taken by the next `take`, as one after
    /// the swap would have been - but it is a write, and every CPU's
    /// switch takes this set (`Scheduler::take_pokes`): each such write
    /// took the line from the other CPUs, and their next switch missed.
    pub fn take(&self) -> CpuSet {
        let mut words = [0; WORDS];
        for (word, atomic) in words.iter_mut().zip(&self.0) {
            if atomic.load(core::sync::atomic::Ordering::SeqCst) != 0 {
                *word = atomic.swap(0, core::sync::atomic::Ordering::SeqCst);
            }
        }
        CpuSet(words)
    }

    /// What is in it now, left as it is.
    pub fn get(&self) -> CpuSet {
        let mut words = [0; WORDS];
        for (word, atomic) in words.iter_mut().zip(&self.0) {
            *word = atomic.load(core::sync::atomic::Ordering::SeqCst);
        }
        CpuSet(words)
    }

    pub fn contains(&self, cpu: usize) -> bool {
        cpu < MAX_CPUS && self.0[cpu / 64].load(core::sync::atomic::Ordering::SeqCst) & (1 << (cpu % 64)) != 0
    }
}

impl Default for AtomicCpuSet {
    fn default() -> AtomicCpuSet {
        AtomicCpuSet::new()
    }
}

/// One CPU the kernel will use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cpu {
    /// The kernel's own number for it: 0 is the boot CPU, the others
    /// count up in the order the firmware lists them.
    pub index: usize,
    /// The hardware's name for it: where messages to it are sent. 32
    /// bits: an x2APIC id can be above 255 (K7).
    pub apic_id: u32,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Plan {
    /// The boot CPU first, then the ones to start.
    pub cpus: Vec<Cpu>,
    /// CPUs that could have been started but are over the limit.
    pub left_asleep: usize,
}

/// Decides which CPUs to use, from the firmware's list.
///
/// The boot CPU is always first, whether or not the firmware lists it -
/// it is running, so it exists. A CPU the firmware marks as not enabled
/// is not there to start. A CPU listed twice is started once: firmware
/// tables are somebody else's code, and starting a CPU that is already
/// running would reset it under the kernel's feet.
pub fn plan(processors: &[Processor], boot_apic_id: u32, max: usize) -> Plan {
    let mut cpus = Vec::new();
    cpus.push(Cpu { index: 0, apic_id: boot_apic_id });
    let mut left_asleep = 0;
    for processor in processors {
        if !processor.enabled || cpus.iter().any(|cpu| cpu.apic_id == processor.apic_id) {
            continue;
        }
        if cpus.len() < max.max(1) {
            cpus.push(Cpu { index: cpus.len(), apic_id: processor.apic_id });
        } else {
            left_asleep += 1;
        }
    }
    Plan { cpus, left_asleep }
}

// What goes in the low half of the APIC's interrupt command register.
// Bits 8-10 are the kind of message; bit 14 ("level: assert") must be
// set for every kind but one that only CPUs of the 1990s needed.
const KIND_INIT: u32 = 0b101 << 8;
const KIND_STARTUP: u32 = 0b110 << 8;
const ASSERT: u32 = 1 << 14;

/// The INIT message.
pub const fn init_message() -> u32 {
    KIND_INIT | ASSERT
}

/// The STARTUP message that starts a CPU at physical address `page`.
/// None if a CPU cannot be started there: the message carries the page
/// *number* in eight bits, so the address must be a whole page below
/// 1 MiB. Page 0 is refused too: it holds the firmware's own tables.
pub const fn startup_message(page: u64) -> Option<u32> {
    if page == 0 || page & 0xFFF != 0 || page >= 1 << 20 {
        return None;
    }
    Some(KIND_STARTUP | ASSERT | (page >> 12) as u32)
}

const KIND_NMI: u32 = 0b100 << 8;

/// A non-maskable interrupt, to the one CPU `destination` names: the one
/// message a CPU cannot refuse, whatever it is doing - even with
/// interrupts off, spinning on a lock that will never be released.
///
/// Not "everyone but me" (the shorthand in bits 18-19), though that is
/// one message instead of one per CPU: everyone includes the CPUs this
/// kernel left asleep - more than MAX_CPUS - which the firmware parked
/// in real mode, with an interrupt table in memory the kernel has used
/// since. An NMI there is a triple fault, which resets the machine
/// before a panic has said a word (journal entry 119).
pub const fn nmi_message() -> u32 {
    KIND_NMI | ASSERT
}

/// An ordinary interrupt, raised on another CPU as `vector`: delivery
/// kind 000, "fixed". Unlike the NMI it waits until that CPU has
/// interrupts on, and its handler returns.
pub const fn interrupt_message(vector: u8) -> u32 {
    ASSERT | vector as u32
}

/// What goes in the high half of the command register: who the message
/// is for.
pub const fn destination(apic_id: u32) -> u32 {
    (apic_id & 0xFF) << 24
}

/// The same message for an x2APIC (K7): one 64-bit register, the full
/// 32-bit id in its high half - and no "still sending" bit to wait on.
pub const fn x2apic_command(apic_id: u32, message: u32) -> u64 {
    (apic_id as u64) << 32 | message as u64
}

/// The highest id an xAPIC can be sent to: 255 is "every CPU".
pub const XAPIC_MAX_ID: u32 = 254;

/// Whether the CPUs listed need the x2APIC to be reached (K7): one has
/// an id the xAPIC's 8-bit destination cannot name.
pub fn needs_x2apic(processors: &[Processor]) -> bool {
    processors.iter().any(|p| p.enabled && p.apic_id > XAPIC_MAX_ID)
}

/// Which mode the local APICs run in (x86), and why: the one choice,
/// made once by the boot CPU for every CPU (`apic_mode`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApicMode {
    /// The x2APIC: registers as MSRs. An interrupt to another CPU is one
    /// WRMSR of the command register, which KVM takes on its fast path;
    /// the xAPIC's memory-mapped command register is an APIC-access exit
    /// (sched-14, K252).
    X2apic,
    /// The xAPIC: registers in memory. `unreached` CPUs, with ids above
    /// XAPIC_MAX_ID, cannot be started.
    Xapic { unreached: bool },
}

/// What the kernel's command line asked of the local APICs' mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApicAsked {
    /// Nothing: the default.
    Nothing,
    /// `apic=x2apic` (or a kernel built with the `x2apic` feature).
    X2apic,
    /// `apic=xapic`: the way back, for a PC whose x2APIC misbehaves.
    Xapic,
}

/// Why `apic_mode` chose what it did, for the boot log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApicWhy {
    /// The CPU has no x2APIC (TCG's `qemu64`).
    NoX2apic,
    /// The firmware left the x2APIC on: the way back would be switching
    /// the APIC off.
    Firmware,
    /// A CPU's id is above XAPIC_MAX_ID (K7).
    BigId,
    /// The command line asked.
    Asked,
    /// The firmware's DMAR says not to (its X2APIC_OPT_OUT flag).
    OptOut,
    /// The default: the x2APIC wherever the CPU has one (sched-27).
    Default,
}

/// The local APICs' mode, and why (sched-14, sched-27, K252).
///
/// The x2APIC wherever the CPU has one, as Linux does: an interrupt to
/// another CPU is then one WRMSR, which KVM takes on its fast path,
/// where the xAPIC's memory-mapped command register is an APIC-access
/// exit (on WSL2 through two hypervisors). Measured in sched-27: a wake
/// onto a busy CPU of 38-43 µs became 21-22 µs, the loaded wake 17-18 µs
/// became 7-9 µs (Linux's 9-11 µs on the same QEMU).
///
/// Except, in this order: no x2APIC, the xAPIC (CPUs with big ids not
/// started); the firmware left it on or a CPU's id needs it, the x2APIC
/// whatever was asked; `apic=xapic`, the xAPIC; `apic=x2apic`, the
/// x2APIC; the DMAR's opt-out (a platform whose interrupt remapping or
/// firmware cannot take x2APIC mode - Linux honours it too), the xAPIC.
pub fn apic_mode(supported: bool, firmware_chose: bool, needs: bool, asked: ApicAsked, opt_out: bool) -> (ApicMode, ApicWhy) {
    let xapic = ApicMode::Xapic { unreached: needs };
    if !supported {
        (xapic, ApicWhy::NoX2apic)
    } else if firmware_chose {
        (ApicMode::X2apic, ApicWhy::Firmware)
    } else if needs {
        (ApicMode::X2apic, ApicWhy::BigId)
    } else if asked == ApicAsked::Xapic {
        (xapic, ApicWhy::Asked)
    } else if asked == ApicAsked::X2apic {
        (ApicMode::X2apic, ApicWhy::Asked)
    } else if opt_out {
        (xapic, ApicWhy::OptOut)
    } else {
        (ApicMode::X2apic, ApicWhy::Default)
    }
}

#[cfg(test)]
mod tests {

    /// K7: ids past 255 are planned for, and need the x2APIC; its
    /// command register takes the whole id.
    #[test]
    fn ids_past_255_need_the_x2apic() {
        let low = [Processor { apic_id: 1, enabled: true }, Processor { apic_id: 400, enabled: false }];
        assert!(!needs_x2apic(&low), "a CPU not enabled is not started");
        let high = [Processor { apic_id: 1, enabled: true }, Processor { apic_id: 300, enabled: true }];
        assert!(needs_x2apic(&high));
        let plan = plan(&high, 0, MAX_CPUS);
        assert_eq!(plan.cpus.iter().map(|c| c.apic_id).collect::<Vec<_>>(), [0, 1, 300]);
        assert_eq!(x2apic_command(300, interrupt_message(0x40)), 300 << 32 | u64::from(interrupt_message(0x40)));
        assert_eq!(destination(7), 7 << 24);
    }

    /// sched-27: the x2APIC wherever the CPU has one; the firmware's
    /// choice and big ids win over everything; `apic=xapic` over the
    /// default and the DMAR's opt-out; the opt-out over the default only.
    #[test]
    fn the_x2apic_by_default_with_the_ways_back() {
        use ApicAsked::{Nothing, X2apic as AskX2, Xapic as AskX};
        let x2 = ApicMode::X2apic;
        let x = ApicMode::Xapic { unreached: false };
        assert_eq!(apic_mode(true, false, false, Nothing, false), (x2, ApicWhy::Default), "the default");
        assert_eq!(apic_mode(true, false, false, AskX, false), (x, ApicWhy::Asked), "apic=xapic");
        assert_eq!(apic_mode(true, false, false, AskX2, false), (x2, ApicWhy::Asked), "apic=x2apic");
        assert_eq!(apic_mode(true, false, false, Nothing, true), (x, ApicWhy::OptOut), "the DMAR's opt-out");
        assert_eq!(apic_mode(true, false, false, AskX2, true), (x2, ApicWhy::Asked), "asked over the opt-out");
        assert_eq!(apic_mode(true, true, false, AskX, true), (x2, ApicWhy::Firmware), "the firmware's choice stays");
        assert_eq!(apic_mode(true, false, true, AskX, true), (x2, ApicWhy::BigId), "a big id needs it");
        for asked in [Nothing, AskX2, AskX] {
            assert_eq!(apic_mode(false, false, false, asked, false), (x, ApicWhy::NoX2apic), "none (TCG's qemu64)");
            assert_eq!(apic_mode(false, true, true, asked, true), (ApicMode::Xapic { unreached: true }, ApicWhy::NoX2apic));
        }
    }

    /// K102: sets past CPU 63 - and a program's all-ones mask is every
    /// CPU, not the first 64.
    #[test]
    fn cpu_sets_reach_past_64_and_a_programs_mask_maps_onto_them() {
        let mut set = CpuSet::EMPTY;
        assert!(set.is_empty());
        for cpu in [0, 63, 64, 130, MAX_CPUS - 1] {
            set.insert(cpu);
            assert!(set.contains(cpu));
        }
        assert_eq!(set.len(), 5);
        assert_eq!(set.iter().collect::<Vec<_>>(), [0, 63, 64, 130, MAX_CPUS - 1]);
        assert!(!set.contains(MAX_CPUS), "past the end is never in a set");
        assert_eq!(set.without(64).len(), 4);
        assert_eq!(CpuSet::one(200).iter().collect::<Vec<_>>(), [200]);
        assert_eq!(CpuSet::first(70).len(), 70);
        assert!(CpuSet::first(70).contains(69) && !CpuSet::first(70).contains(70));
        assert_eq!(CpuSet::from_mask(u64::MAX), CpuSet::ALL);
        assert!(CpuSet::from_mask(u64::MAX).contains(200), "all ones: every CPU");
        assert_eq!(CpuSet::from_mask(0b1010).iter().collect::<Vec<_>>(), [1, 3]);
        assert_eq!(CpuSet::ALL.to_mask(), u64::MAX);
        assert_eq!(CpuSet::from_mask(0b1010).to_mask(), 0b1010);
        assert_eq!(CpuSet::first(200).intersection(&CpuSet::from_mask(0b110)).iter().collect::<Vec<_>>(), [1, 2]);
        let atomic = AtomicCpuSet::new();
        atomic.insert(3);
        atomic.insert(150);
        assert!(atomic.contains(150));
        assert_eq!(atomic.get().len(), 2, "get leaves it");
        assert_eq!(atomic.take().iter().collect::<Vec<_>>(), [3, 150]);
        assert!(atomic.take().is_empty(), "taken, it is empty");
        // k252-wake-2: a take reads a word before it swaps; a word that
        // holds CPUs is still taken whole, whichever word it is.
        for cpu in [0, 63, 64, 127, 128, 255] {
            atomic.insert(cpu);
            assert_eq!(atomic.take().iter().collect::<Vec<_>>(), [cpu]);
            assert!(atomic.get().is_empty());
        }
    }

    /// k252-wake-2: a padded value starts a cache line, and the next one
    /// in an array the line after.
    #[test]
    fn padded_values_are_on_lines_of_their_own() {
        let values = [Padded::new(core::sync::atomic::AtomicU64::new(1)), Padded::new(core::sync::atomic::AtomicU64::new(2))];
        assert_eq!(core::mem::align_of::<Padded<u8>>(), 64);
        let (a, b) = ((&raw const values[0]) as usize, (&raw const values[1]) as usize);
        assert_eq!((a % 64, b - a), (0, 64));
        assert_eq!(values[1].load(core::sync::atomic::Ordering::Relaxed), 2, "read through it as the value");
    }

    use super::*;

    /// K258: a program's buffer read and written, CPU 8i + n at bit n of
    /// byte i, at any length.
    #[test]
    fn a_cpu_set_goes_to_bytes_and_back() {
        let mut set = CpuSet::EMPTY;
        for cpu in [0, 7, 8, 63, 64, 100, 255] {
            set.insert(cpu);
        }
        let mut bytes = [0xEEu8; SET_BYTES + 8];
        set.to_bytes(&mut bytes);
        assert_eq!(bytes[0], 0b1000_0001);
        assert_eq!(bytes[1], 1);
        assert_eq!(bytes[7], 0x80);
        assert_eq!(bytes[8], 1);
        assert_eq!(bytes[12], 1 << 4, "CPU 100: byte 12, bit 4");
        assert_eq!(bytes[31], 0x80);
        assert!(bytes[SET_BYTES..].iter().all(|&b| b == 0), "past the kernel's set: zeros");
        assert_eq!(CpuSet::from_bytes(&bytes), set);
        // A short buffer: what fits.
        let mut short = [0u8; 8];
        set.to_bytes(&mut short);
        assert_eq!(CpuSet::from_bytes(&short), CpuSet::from_mask(u64::from_le_bytes(short)));
        assert_eq!(CpuSet::from_bytes(&[]), CpuSet::EMPTY);
        // A long one: bits for CPUs past MAX_CPUS are ignored.
        let mut long = [0u8; SET_BYTES + 100];
        long[SET_BYTES + 3] = 0xFF;
        long[0] = 1;
        assert_eq!(CpuSet::from_bytes(&long), CpuSet::one(0));
    }

    /// K258: a get never truncates: a CPU of the set past the buffer
    /// is refused, one covering every CPU in it is enough.
    #[test]
    fn a_get_that_cannot_hold_every_cpu_is_refused() {
        let mut set = CpuSet::one(1);
        set.insert(70);
        let mut short = [0xEEu8; 8];
        assert_eq!(affinity_to_program(&set, 96, &mut short), Err(abi::Error::InvalidArgument), "CPU 70 does not fit 8 bytes");
        assert_eq!(short, [0xEE; 8], "nothing written when refused");
        // CPU 70 is byte 8: nine bytes hold it.
        let mut nine = [0xEEu8; 9];
        assert_eq!(affinity_to_program(&set, 96, &mut nine), Ok(()));
        assert_eq!(nine, [0b10, 0, 0, 0, 0, 0, 0, 0, 1 << 6]);
        // On a machine of 64 CPUs CPU 70 is not there: 8 bytes are enough.
        assert_eq!(affinity_to_program(&set, 64, &mut short), Ok(()));
        assert_eq!(short, [0b10, 0, 0, 0, 0, 0, 0, 0]);
        // "Every CPU" on 96: 12 bytes, not fewer; a longer buffer's rest is 0.
        assert_eq!(affinity_to_program(&CpuSet::ALL, 96, &mut [0u8; 11]), Err(abi::Error::InvalidArgument));
        let mut long = [0xEEu8; 40];
        assert_eq!(affinity_to_program(&CpuSet::ALL, 96, &mut long), Ok(()));
        assert!(long[..12].iter().all(|&b| b == 0xFF) && long[12..].iter().all(|&b| b == 0));
        // An empty buffer holds nothing.
        assert_eq!(affinity_to_program(&CpuSet::one(0), 4, &mut []), Err(abi::Error::InvalidArgument));
    }

    /// K258: only the CPUs there are; none of them is refused.
    #[test]
    fn a_programs_affinity_names_a_cpu_there_or_is_refused() {
        let mut bytes = [0u8; SET_BYTES];
        bytes[8] = 1; // CPU 64
        assert_eq!(affinity_from_program(&bytes, 4), Err(abi::Error::InvalidArgument), "CPU 64 on a 4-CPU machine");
        assert_eq!(affinity_from_program(&bytes, 96), Ok(CpuSet::one(64)));
        bytes[0] = 0b1001; // CPUs 0 and 3, and 64
        assert_eq!(affinity_from_program(&bytes, 2), Ok(CpuSet::one(0)), "CPU 3 and 64 are not there");
        assert_eq!(affinity_from_program(&[], 8), Err(abi::Error::InvalidArgument));
        assert_eq!(affinity_from_program(&[0xFF; SET_BYTES], MAX_CPUS), Ok(CpuSet::first(MAX_CPUS)));
        // The 64-bit call's meaning, for CPUs 0-63, is the same set.
        let mask = 0x8000_0000_0000_0005u64;
        assert_eq!(CpuSet::from_bytes(&mask.to_le_bytes()), CpuSet::from_mask(mask));
    }

    #[test]
    fn entry_n_is_raised_on_cpu_n_round_the_cpus() {
        // K79: the PC's rule, and AArch64's: four entries on four CPUs,
        // one each; on two, round them; none started, the boot CPU.
        assert_eq!((0..4).map(|n| entry_cpu(n, 4)).collect::<Vec<_>>(), [0, 1, 2, 3]);
        assert_eq!((0..4).map(|n| entry_cpu(n, 2)).collect::<Vec<_>>(), [0, 1, 0, 1]);
        assert_eq!(entry_cpu(7, 1), 0);
        assert_eq!(entry_cpu(7, 0), 0);
    }

    fn listed(ids: &[(u8, bool)]) -> Vec<Processor> {
        ids.iter().map(|&(apic_id, enabled)| Processor { apic_id: u32::from(apic_id), enabled }).collect()
    }

    fn ids(plan: &Plan) -> Vec<(usize, u8)> {
        plan.cpus.iter().map(|cpu| (cpu.index, cpu.apic_id as u8)).collect()
    }

    #[test]
    fn the_boot_cpu_is_number_0_and_the_rest_follow_in_the_firmwares_order() {
        let plan = plan(&listed(&[(0, true), (1, true), (2, true), (3, true)]), 0, MAX_CPUS);
        assert_eq!(ids(&plan), vec![(0, 0), (1, 1), (2, 2), (3, 3)]);
        assert_eq!(plan.left_asleep, 0);
    }

    #[test]
    fn the_boot_cpu_need_not_be_the_first_listed_or_have_id_0() {
        let plan = plan(&listed(&[(4, true), (6, true), (2, true)]), 6, MAX_CPUS);
        assert_eq!(ids(&plan), vec![(0, 6), (1, 4), (2, 2)]);
    }

    #[test]
    fn one_cpu_is_a_plan_of_one() {
        let plan = plan(&listed(&[(0, true)]), 0, MAX_CPUS);
        assert_eq!(ids(&plan), vec![(0, 0)]);
    }

    #[test]
    fn a_boot_cpu_the_firmware_forgot_is_still_there() {
        // No usable MADT at all: the kernel assumes a standard PC.
        let plan = plan(&[], 0, MAX_CPUS);
        assert_eq!(ids(&plan), vec![(0, 0)]);
        // Or a list without it.
        let plan = super::plan(&listed(&[(1, true)]), 0, MAX_CPUS);
        assert_eq!(ids(&plan), vec![(0, 0), (1, 1)]);
    }

    #[test]
    fn cpus_that_are_not_enabled_are_not_started() {
        let plan = plan(&listed(&[(0, true), (1, false), (2, true), (3, false)]), 0, MAX_CPUS);
        assert_eq!(ids(&plan), vec![(0, 0), (1, 2)]);
        assert_eq!(plan.left_asleep, 0, "a CPU that is not there was not left out");
    }

    #[test]
    fn a_cpu_listed_twice_is_started_once() {
        let plan = plan(&listed(&[(0, true), (1, true), (1, true), (0, true)]), 0, MAX_CPUS);
        assert_eq!(ids(&plan), vec![(0, 0), (1, 1)]);
    }

    #[test]
    fn cpus_over_the_limit_are_counted_and_left_asleep() {
        let many: Vec<(u8, bool)> = (0..40).map(|id| (id, true)).collect();
        let plan = plan(&listed(&many), 0, 16);
        assert_eq!(plan.cpus.len(), 16);
        assert_eq!(plan.left_asleep, 40 - 16);
        // Numbers have no holes.
        for (n, cpu) in plan.cpus.iter().enumerate() {
            assert_eq!(cpu.index, n);
        }
        // A limit of nothing still leaves the CPU that is running.
        let plan = super::plan(&listed(&many), 0, 0);
        assert_eq!(plan.cpus.len(), 1);
        assert_eq!(plan.left_asleep, 39);
    }

    #[test]
    fn the_messages_are_the_ones_the_manual_gives() {
        // Intel's manual, volume 3, "MP initialization": 000C4500H to
        // every other CPU, then 000C46XXH. Those have "all excluding
        // self" in bits 18-19 (the C); sent to one CPU, that is 0.
        assert_eq!(init_message(), 0x4500);
        assert_eq!(startup_message(0x8000), Some(0x4608));
        assert_eq!(startup_message(0x1000), Some(0x4601));
        assert_eq!(startup_message(0x9F000), Some(0x469F));
        assert_eq!(destination(3), 0x0300_0000);
        assert_eq!(destination(255), 0xFF00_0000);
        // Delivery mode 100 (NMI), level assert, no shorthand: to one CPU.
        assert_eq!(nmi_message(), 0x4400);
        // Delivery mode 000 (fixed): only the vector and the level.
        assert_eq!(interrupt_message(0xF0), 0x40F0);
        assert_eq!(interrupt_message(0x20), 0x4020);
    }

    #[test]
    fn a_cpu_cannot_be_started_just_anywhere() {
        assert_eq!(startup_message(0), None, "page 0 is the firmware's");
        assert_eq!(startup_message(0x8001), None, "not a whole page");
        assert_eq!(startup_message(0x10_0000), None, "1 MiB: real mode cannot reach it");
        assert_eq!(startup_message(0xFFFF_F000), None);
        assert_eq!(startup_message(0xFF000), Some(0x46FF), "the last page below 1 MiB");
    }
}
