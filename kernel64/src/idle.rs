//! The CPUs' idle states (K157, idle-states-1): the table the power
//! service hands the kernel (`call::IDLE_STATES`), checked against what
//! the CPU says it can do, and kept where the idle loop reads it without
//! a lock. ACPI stays in the power service: the kernel never sees a
//! `_CST`, only this small table - and no state entered by a port read.
//!
//! Which state an idle CPU enters, and entering it, is the idle loop's
//! (the scheduler's, written by its lane on this call): this module only
//! takes the table, refuses what the CPU cannot do, and publishes it.

use abi::idle::{ENTRIES_MAX, ENTRY_BYTES, KIND_HALT, KIND_MWAIT, LATENCY_MAX_US};
use core::sync::atomic::{fence, AtomicU64, Ordering};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    pub kind: u32,
    pub hint: u32,
    pub exit_latency_us: u32,
    pub target_residency_us: u32,
}

impl Entry {
    /// The C-state an mwait hint asks for: bits 7:4 are it, less one
    /// (0 is C1); a halt is C1.
    pub fn cstate(&self) -> u32 {
        if self.kind == KIND_MWAIT {
            ((self.hint >> 4) & 0xF) + 1
        } else {
            1
        }
    }
}

/// What the CPU says it can do, from CPUID (the same on every CPU).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Features {
    /// Leaf 1, ECX bit 3: MONITOR and MWAIT.
    pub monitor: bool,
    /// Leaf 5, EDX: per C-state (a nibble each, C0 in bits 3:0), how
    /// many mwait sub-states it has. 0 if the leaf is not there.
    pub substates: u32,
    /// Leaf 6, EAX bit 2: the local APIC timer runs in every C-state.
    pub arat: bool,
    /// Leaf 5, ECX bits 0 and 1 both (k157-cpu-power-1, the review):
    /// MWAIT's extensions are listed, and an interrupt ends MWAIT even
    /// while interrupts are masked. The idle loop's `mwait_masked`
    /// passes ECX = 1: without bit 0 that raises #GP, without bit 1 a
    /// masked CPU would sleep through its wake-up.
    pub break_on_interrupt: bool,
    /// 0x8000_0007, EDX bit 8: the TSC runs at one rate in every state.
    pub invariant_tsc: bool,
}

/// Why a table was refused: the entry (from 0), and what was wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Not a whole number of entries, or more than ENTRIES_MAX.
    Size,
    /// A kind there is none of (a port read has none, on purpose).
    Kind(usize),
    /// A halt with a hint: a mistake, so not guessed at.
    HaltHint(usize),
    /// mwait on a CPU without MONITOR/MWAIT.
    NoMonitor(usize),
    /// mwait where leaf 5 does not list breaking on a masked interrupt
    /// (ECX bits 0 and 1): the idle loop sleeps with interrupts masked.
    NoBreakOnInterrupt(usize),
    /// An mwait hint the CPU does not list (leaf 5), or past 8 bits.
    Hint(usize),
    /// Deeper than C1 where the local APIC timer stops in it (no ARAT):
    /// the CPU would sleep through its own deadline.
    NoArat(usize),
    /// Deeper than C1 where the TSC may stop or slow in it: the clock
    /// would go wrong.
    NoInvariantTsc(usize),
    /// An exit latency over LATENCY_MAX_US, or a residency shorter than
    /// the latency.
    Latency(usize),
    /// Not in the order of depth: a latency lower than the one before.
    Order(usize),
}

impl core::fmt::Display for Refusal {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        match self {
            Refusal::Size => write!(f, "not a table of at most {ENTRIES_MAX} entries"),
            Refusal::Kind(n) => write!(f, "entry {n}: no such kind (halt or mwait)"),
            Refusal::HaltHint(n) => write!(f, "entry {n}: a halt with an mwait hint"),
            Refusal::NoMonitor(n) => write!(f, "entry {n}: mwait, and this CPU has no MONITOR/MWAIT"),
            Refusal::NoBreakOnInterrupt(n) => write!(f, "entry {n}: mwait, and this CPU's MWAIT does not end on a masked interrupt (leaf 5 ECX bits 0-1)"),
            Refusal::Hint(n) => write!(f, "entry {n}: an mwait hint this CPU does not list"),
            Refusal::NoArat(n) => write!(f, "entry {n}: deeper than C1, and this CPU's APIC timer stops there (no ARAT)"),
            Refusal::NoInvariantTsc(n) => write!(f, "entry {n}: deeper than C1, and this CPU's TSC is not invariant"),
            Refusal::Latency(n) => write!(f, "entry {n}: an exit latency over {LATENCY_MAX_US} us, or a residency below it"),
            Refusal::Order(n) => write!(f, "entry {n}: shallower than the one before"),
        }
    }
}

/// The caller's bytes as entries; Size if they are not a table.
pub fn parse(bytes: &[u8]) -> Result<([Entry; ENTRIES_MAX], usize), Refusal> {
    if bytes.len() % ENTRY_BYTES != 0 || bytes.len() / ENTRY_BYTES > ENTRIES_MAX {
        return Err(Refusal::Size);
    }
    let mut entries = [Entry::default(); ENTRIES_MAX];
    for (entry, chunk) in entries.iter_mut().zip(bytes.chunks_exact(ENTRY_BYTES)) {
        let word = |n: usize| u32::from_le_bytes([chunk[4 * n], chunk[4 * n + 1], chunk[4 * n + 2], chunk[4 * n + 3]]);
        *entry = Entry { kind: word(0), hint: word(1), exit_latency_us: word(2), target_residency_us: word(3) };
    }
    Ok((entries, bytes.len() / ENTRY_BYTES))
}

/// Every entry checked against the CPU; the first refusal, if any. The
/// whole table is taken or none of it.
pub fn check(entries: &[Entry], cpu: &Features) -> Result<(), Refusal> {
    if entries.len() > ENTRIES_MAX {
        return Err(Refusal::Size);
    }
    let mut before = 0;
    for (n, e) in entries.iter().enumerate() {
        match e.kind {
            KIND_HALT if e.hint != 0 => return Err(Refusal::HaltHint(n)),
            KIND_HALT => {}
            KIND_MWAIT => {
                if !cpu.monitor {
                    return Err(Refusal::NoMonitor(n));
                }
                if !cpu.break_on_interrupt {
                    return Err(Refusal::NoBreakOnInterrupt(n));
                }
                // Leaf 5's nibble for this C-state (C0's is bits 3:0, so
                // C1's is the second), and the sub-state below it.
                let nibble = e.cstate();
                let listed = if nibble < 8 { (cpu.substates >> (4 * nibble)) & 0xF } else { 0 };
                if e.hint > 0xFF || e.hint & 0xF >= listed {
                    return Err(Refusal::Hint(n));
                }
                if e.cstate() > 1 && !cpu.arat {
                    return Err(Refusal::NoArat(n));
                }
                if e.cstate() > 1 && !cpu.invariant_tsc {
                    return Err(Refusal::NoInvariantTsc(n));
                }
            }
            _ => return Err(Refusal::Kind(n)),
        }
        if e.exit_latency_us > LATENCY_MAX_US || e.target_residency_us < e.exit_latency_us {
            return Err(Refusal::Latency(n));
        }
        if e.exit_latency_us < before {
            return Err(Refusal::Order(n));
        }
        before = e.exit_latency_us;
    }
    Ok(())
}

/// The table, published for the idle loop: a sequence count and the
/// entries' words, every one an atomic. A writer makes the count odd,
/// writes, makes it even again; a reader reads the count, the words,
/// the count again, and tries again if it changed or was odd. Never a
/// lock, never a pointer freed under a reader (Track A's condition).
/// One table for every CPU (abi::idle::ALL_CPUS) - per-CPU tables, when
/// firmware differs between CPUs, are a later step.
pub struct Published {
    sequence: AtomicU64,
    count: AtomicU64,
    /// Each entry as two words: kind | hint << 32, latency | residency << 32.
    words: [AtomicU64; 2 * ENTRIES_MAX],
}

impl Published {
    pub const fn new() -> Published {
        Published { sequence: AtomicU64::new(0), count: AtomicU64::new(0), words: [const { AtomicU64::new(0) }; 2 * ENTRIES_MAX] }
    }

    /// Replaces the table (checked before: `check`). Writers take turns
    /// on the count itself.
    pub fn publish(&self, entries: &[Entry]) {
        let entries = &entries[..entries.len().min(ENTRIES_MAX)];
        let mut seen = self.sequence.load(Ordering::Relaxed);
        loop {
            if seen % 2 == 1 {
                core::hint::spin_loop();
                seen = self.sequence.load(Ordering::Relaxed);
                continue;
            }
            match self.sequence.compare_exchange_weak(seen, seen + 1, Ordering::Acquire, Ordering::Relaxed) {
                Ok(_) => break,
                Err(now) => seen = now,
            }
        }
        // The odd count is seen before any word changes.
        fence(Ordering::Release);
        for (n, e) in entries.iter().enumerate() {
            self.words[2 * n].store(u64::from(e.kind) | u64::from(e.hint) << 32, Ordering::Relaxed);
            self.words[2 * n + 1].store(u64::from(e.exit_latency_us) | u64::from(e.target_residency_us) << 32, Ordering::Relaxed);
        }
        self.count.store(entries.len() as u64, Ordering::Relaxed);
        self.sequence.store(seen + 2, Ordering::Release);
    }

    /// The table as it is: its entries and how many. Empty: halt only.
    pub fn read(&self) -> ([Entry; ENTRIES_MAX], usize) {
        loop {
            let before = self.sequence.load(Ordering::Acquire);
            if before % 2 == 1 {
                core::hint::spin_loop();
                continue;
            }
            let count = (self.count.load(Ordering::Relaxed) as usize).min(ENTRIES_MAX);
            let mut entries = [Entry::default(); ENTRIES_MAX];
            for (n, e) in entries.iter_mut().enumerate().take(count) {
                let (a, b) = (self.words[2 * n].load(Ordering::Relaxed), self.words[2 * n + 1].load(Ordering::Relaxed));
                *e = Entry { kind: a as u32, hint: (a >> 32) as u32, exit_latency_us: b as u32, target_residency_us: (b >> 32) as u32 };
            }
            // The words are read before the count is looked at again.
            fence(Ordering::Acquire);
            if self.sequence.load(Ordering::Relaxed) == before {
                return (entries, count);
            }
        }
    }
}

impl Published {
    /// The table as it is, read once, never waiting: None if a writer is
    /// at it, before or during the read (idle-loop-1). For the idle loop,
    /// which reads it with interrupts masked: a writer preempted half way
    /// would keep a spinning reader there until it ran again - and this
    /// CPU, masked, could not take it. On None the loop halts, as with no
    /// table, and reads again at its next round.
    pub fn try_read(&self) -> Option<([Entry; ENTRIES_MAX], usize)> {
        let before = self.sequence.load(Ordering::Acquire);
        if before % 2 == 1 {
            return None;
        }
        let count = (self.count.load(Ordering::Relaxed) as usize).min(ENTRIES_MAX);
        let mut entries = [Entry::default(); ENTRIES_MAX];
        for (n, e) in entries.iter_mut().enumerate().take(count) {
            let (a, b) = (self.words[2 * n].load(Ordering::Relaxed), self.words[2 * n + 1].load(Ordering::Relaxed));
            *e = Entry { kind: a as u32, hint: (a >> 32) as u32, exit_latency_us: b as u32, target_residency_us: (b >> 32) as u32 };
        }
        fence(Ordering::Acquire);
        (self.sequence.load(Ordering::Relaxed) == before).then_some((entries, count))
    }
}

/// The longest exit latency the idle loop took (idle-loop-1): a woken
/// thread waits this long at most for its CPU to wake. Since
/// k157-cpu-power-1 the limit is the cpupower service's
/// (kernel64::cpupower::LIMITS, call::CPU_POWER), and this its default
/// (abi::cpu_power::IDLE_LIMIT_DEFAULT_US). A per-program request (as
/// Linux's PM QoS) is a later step.
pub const IDLE_LATENCY_MAX_US: u32 = abi::cpu_power::IDLE_LIMIT_DEFAULT_US as u32;

/// Which entry of a checked table (`check`: in order of depth) an idle
/// CPU enters, given `idle_us`, the time until its timer interrupts
/// (K72: its first sleeper, or its next tick; u64::MAX if neither): the
/// deepest whose target residency fits that time and whose exit latency
/// is at most `cap_us`. None: a halt, as with no table.
pub fn choose(entries: &[Entry], idle_us: u64, cap_us: u32) -> Option<usize> {
    entries.iter().rposition(|e| u64::from(e.target_residency_us) <= idle_us && e.exit_latency_us <= cap_us)
}

/// Whether an idle CPU keeps its tick through its next idle (K252,
/// tick-keep-1), from how its last idle went: `idle_ns` long, and
/// whether a timer interrupt came since it began (`timer`).
///
/// A CPU that stops its ticks to idle (K72) starts them again when it
/// is woken, and both are writes of its timer. Under KVM each is a VM
/// exit, 3-5 us on this nested host (tick-keep-1's measurement), and
/// the start lies in the wake-up's own path: in one wake-up from idle
/// in ten or more it cost more than all of the rest of the choosing
/// together. So a CPU in a run of short idles keeps its tick, which then
/// costs nothing at the wake-up: an idle shorter than a tick, and ended
/// by something else than its timer (a wake-up, a device), says it is
/// in such a run. One ended by the timer, or as long as a tick, says it
/// idles for long: its ticks stop again, as before, after at most one
/// tick too many. Linux keeps its tick for short idles the same way
/// (its idle governors' `stop_tick`).
pub fn keep_tick(idle_ns: u64, timer: bool, tick_ns: u64) -> bool {
    !timer && idle_ns < tick_ns
}

/// The longest poll before a halt (K252, k252-wake-1), in ns: Linux's
/// guest default (`guest_halt_poll_ns`, cpuidle-haltpoll). An idle
/// longer than this is long: polling for it only burns the CPU.
pub const POLL_MAX_NS: u64 = 200_000;
/// The first window, once a short idle shows a poll would have caught
/// its wake-up (Linux's `guest_halt_poll_grow_start`).
pub const POLL_GROW_START_NS: u64 = 50_000;

/// Whether idle CPUs poll before halting (K252, k252-wake-1): as asked
/// on the command line (`idlepoll=on`/`off`), else only under KVM with
/// its hint that each vCPU has a host CPU of its own (Linux's guest
/// haltpoll's rule). Without the hint the host's CPUs are shared: a
/// vCPU spinning in a poll competes with the host's other work, and
/// measured on this PC's loaded host it made the wake-ups 2 ms apart
/// slower (40-45 to 61-67 us) and gave one CPU millisecond tails, while
/// it halved the pipe between two CPUs (the k252-wake-1 journal).
pub fn halt_poll_wanted(asked: Option<bool>, kvm: bool, dedicated: bool) -> bool {
    asked.unwrap_or(kvm && dedicated)
}

/// The next poll window of an idle CPU (K252, k252-wake-1), from its
/// window `limit` and how long its last idle lasted in all, poll and
/// halt (`idle_ns`). Linux's haltpoll governor's rule
/// (`adjust_poll_limit`):
/// - a short idle (at most `POLL_MAX_NS`) the window did not cover:
///   a longer window would have caught its wake-up, so it doubles
///   (from `POLL_GROW_START_NS` when smaller), up to `POLL_MAX_NS`;
/// - a long idle: the poll was wasted, so it halves - to 0 in the end,
///   for a CPU whose idles are all long (no poll at all: the power a
///   poll costs is spent only where wake-ups come soon);
/// - an idle the window covered (the poll caught it): unchanged.
///
/// So at most `POLL_MAX_NS` of spinning per idle, and a CPU that idles
/// for long stops polling within a few idles.
pub fn next_poll_limit(limit: u64, idle_ns: u64) -> u64 {
    next_poll_limit_capped(limit, idle_ns, POLL_MAX_NS)
}

/// `next_poll_limit` with a cap of `max` ns rather than `POLL_MAX_NS`
/// (wake-fast-1: `idlepoll=US`): an idle longer than the cap is long.
/// The first window is the cap where the cap is under
/// `POLL_GROW_START_NS`.
pub fn next_poll_limit_capped(limit: u64, idle_ns: u64, max: u64) -> u64 {
    if idle_ns > max {
        limit / 2
    } else if idle_ns > limit {
        limit.saturating_mul(2).max(POLL_GROW_START_NS.min(max)).min(max)
    } else {
        limit
    }
}

impl Default for Published {
    fn default() -> Self {
        Published::new()
    }
}

/// The table every CPU's idle loop reads.
pub static TABLE: Published = Published::new();

/// ENERGY_INFO's idle part (idle-stats-1): abi::energy's IDLE_HEADER
/// words for the table in force, then IDLE_PER_CPU words for each of
/// the first `room` of `cpus` CPUs - `counters(cpu)` gives how often
/// each state was entered and the TSC's steps in it, turned into
/// microseconds at `tsc_hz` (0: unknown, the time reported as 0).
pub fn stats_words(
    table: Option<([Entry; ENTRIES_MAX], usize)>,
    cpus: usize,
    room: usize,
    tsc_hz: u64,
    counters: impl Fn(usize) -> ([u64; ENTRIES_MAX], [u64; ENTRIES_MAX]),
) -> alloc::vec::Vec<u64> {
    use abi::energy::{IDLE_HEADER, IDLE_PER_CPU, IDLE_VERSION};
    let reported = cpus.min(room);
    let (entries, count) = table.unwrap_or(([Entry::default(); ENTRIES_MAX], 0));
    let mut words = alloc::vec::Vec::with_capacity(IDLE_HEADER + IDLE_PER_CPU * reported);
    words.extend([IDLE_VERSION, cpus as u64, reported as u64, count as u64]);
    for (n, e) in entries.iter().enumerate() {
        let e = if n < count { *e } else { Entry::default() };
        words.extend([u64::from(e.kind), u64::from(e.hint), u64::from(e.exit_latency_us)]);
    }
    for cpu in 0..reported {
        let (entered, tsc) = counters(cpu);
        for n in 0..ENTRIES_MAX {
            // u128: the TSC's steps times a million overflow u64 after
            // ~5 hours at 1 GHz.
            let us = if tsc_hz == 0 { 0 } else { (u128::from(tsc[n]) * 1_000_000 / u128::from(tsc_hz)) as u64 };
            words.extend([entered[n], us]);
        }
    }
    words
}

/// One line for the kernel's log: `C1 halt; C2 mwait 0x10 (50 us)`.
pub fn describe(entries: &[Entry]) -> alloc::string::String {
    use core::fmt::Write;
    let mut line = alloc::string::String::new();
    for (n, e) in entries.iter().enumerate() {
        let _ = write!(line, "{}C{} ", if n > 0 { "; " } else { "" }, e.cstate());
        let _ = match e.kind {
            KIND_HALT => write!(line, "halt ({} us)", e.exit_latency_us),
            _ => write!(line, "mwait {:#04x} ({} us)", e.hint, e.exit_latency_us),
        };
    }
    if entries.is_empty() {
        line.push_str("halt only");
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    extern crate std;

    /// A recent Intel CPU: MONITOR, ARAT, an invariant TSC, and leaf 5
    /// listing 2 C1, 2 C2 (hint 0x1n) and 1 C3 (0x2n) sub-states.
    const INTEL: Features = Features { monitor: true, substates: 0x0000_1220, arat: true, invariant_tsc: true, break_on_interrupt: true };

    fn halt(latency: u32) -> Entry {
        Entry { kind: KIND_HALT, hint: 0, exit_latency_us: latency, target_residency_us: latency * 3 }
    }

    fn mwait(hint: u32, latency: u32) -> Entry {
        Entry { kind: KIND_MWAIT, hint, exit_latency_us: latency, target_residency_us: latency * 3 }
    }

    /// tick-keep-1: short idles ended by a wake-up keep the tick; one
    /// ended by the timer, or a tick long or longer, stops it again -
    /// and so does the start state (no idle yet: u64::MAX).
    #[test]
    fn keep_tick_only_in_a_run_of_short_idles() {
        const TICK: u64 = 10_000_000;
        assert!(keep_tick(20_000, false, TICK));
        assert!(keep_tick(TICK - 1, false, TICK));
        assert!(!keep_tick(TICK, false, TICK));
        assert!(!keep_tick(20_000, true, TICK));
        assert!(!keep_tick(u64::MAX, false, TICK));
    }

    /// k252-wake-1: asked wins; else KVM with its hint only.
    #[test]
    fn poll_by_default_only_on_dedicated_kvm_vcpus() {
        assert!(halt_poll_wanted(None, true, true));
        assert!(!halt_poll_wanted(None, true, false), "KVM sharing the host's CPUs");
        assert!(!halt_poll_wanted(None, false, false), "a real PC, TCG, another hypervisor");
        assert!(halt_poll_wanted(Some(true), false, false), "idlepoll=on anywhere");
        assert!(!halt_poll_wanted(Some(false), true, true), "idlepoll=off");
    }

    /// k252-wake-1: the window grows from nothing on short idles it did
    /// not cover, up to the cap; stays when it covered one; halves to 0
    /// on long idles.
    #[test]
    fn the_poll_window_grows_on_short_idles_and_shrinks_on_long_ones() {
        // No window, a 30 us idle: the first window.
        assert_eq!(next_poll_limit(0, 30_000), POLL_GROW_START_NS);
        // A 60 us idle the 50 us window missed: doubled.
        assert_eq!(next_poll_limit(50_000, 60_000), 100_000);
        // Capped.
        assert_eq!(next_poll_limit(150_000, 180_000), POLL_MAX_NS);
        assert_eq!(next_poll_limit(POLL_MAX_NS, POLL_MAX_NS), POLL_MAX_NS);
        // Covered: unchanged.
        assert_eq!(next_poll_limit(100_000, 20_000), 100_000);
        assert_eq!(next_poll_limit(100_000, 100_000), 100_000);
        // Long idles halve it, to nothing.
        assert_eq!(next_poll_limit(POLL_MAX_NS, POLL_MAX_NS + 1), POLL_MAX_NS / 2);
        let mut limit = POLL_MAX_NS;
        for _ in 0..20 {
            limit = next_poll_limit(limit, 2_000_000);
        }
        assert_eq!(limit, 0, "a CPU whose idles are all long stops polling");
        // And stays at nothing while they are long.
        assert_eq!(next_poll_limit(0, u64::MAX), 0);
    }

    /// wake-fast-1: `idlepoll=US` caps the window as `POLL_MAX_NS` does,
    /// its first window no bigger than the cap.
    #[test]
    fn a_smaller_cap_bounds_the_window_and_what_counts_as_short() {
        let cap = 30_000;
        assert_eq!(next_poll_limit_capped(0, 20_000, cap), cap, "the first window, capped");
        assert_eq!(next_poll_limit_capped(cap, 25_000, cap), cap, "covered");
        assert_eq!(next_poll_limit_capped(cap, cap + 1, cap), cap / 2, "longer than the cap: long");
        assert_eq!(next_poll_limit_capped(10_000, 20_000, cap), cap, "doubled, then capped");
        for (limit, idle) in [(0, 30_000), (50_000, 60_000), (150_000, 180_000), (POLL_MAX_NS, POLL_MAX_NS + 1)] {
            assert_eq!(next_poll_limit_capped(limit, idle, POLL_MAX_NS), next_poll_limit(limit, idle));
        }
    }

    fn bytes(entries: &[Entry]) -> std::vec::Vec<u8> {
        entries.iter().flat_map(|e| [e.kind, e.hint, e.exit_latency_us, e.target_residency_us]).flat_map(u32::to_le_bytes).collect()
    }

    #[test]
    fn a_read_during_a_write_returns_none() {
        let p = Published::new();
        p.publish(&[halt(1), mwait(0x10, 50)]);
        assert_eq!(p.try_read().map(|(_, n)| n), Some(2), "no writer: the table");
        // A writer at it: the count odd.
        p.sequence.fetch_add(1, Ordering::SeqCst);
        assert_eq!(p.try_read(), None, "never waits for the writer");
        p.sequence.fetch_add(1, Ordering::SeqCst);
        assert!(p.try_read().is_some());
    }

    #[test]
    fn try_read_never_sees_a_torn_table() {
        // Two tables whose entries differ in every word: a read that
        // mixed them would show an entry of each.
        let a = [halt(1), mwait(0x10, 50), mwait(0x20, 100)];
        let b = [halt(2), mwait(0x11, 60)];
        let p = std::sync::Arc::new(Published::new());
        p.publish(&a);
        let stop = std::sync::Arc::new(core::sync::atomic::AtomicBool::new(false));
        let writer = {
            let (p, stop) = (p.clone(), stop.clone());
            std::thread::spawn(move || {
                let mut n = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    p.publish(if n % 2 == 0 { &b } else { &a });
                    n += 1;
                }
            })
        };
        let (mut whole, mut none) = (0, 0);
        for _ in 0..200_000 {
            match p.try_read() {
                Some((entries, count)) => {
                    let got = &entries[..count];
                    assert!(got == a || got == b, "a torn table: {got:?}");
                    whole += 1;
                }
                None => none += 1,
            }
        }
        stop.store(true, Ordering::Relaxed);
        writer.join().unwrap();
        assert!(whole > 0, "some reads got a table ({none} did not)");
    }

    #[test]
    fn the_deepest_state_that_fits_is_chosen() {
        // C1 halt (1 us, 3 us), C2 mwait (50 us, 150 us), C3 (100 us, 300 us).
        let t = [halt(1), mwait(0x10, 50), mwait(0x20, 100)];
        assert_eq!(choose(&t, 0, IDLE_LATENCY_MAX_US), None, "a timer due now: a halt");
        assert_eq!(choose(&t, 2, IDLE_LATENCY_MAX_US), None, "shorter than C1's residency");
        assert_eq!(choose(&t, 3, IDLE_LATENCY_MAX_US), Some(0));
        assert_eq!(choose(&t, 299, IDLE_LATENCY_MAX_US), Some(1), "C3 would not pay for itself");
        assert_eq!(choose(&t, 300, IDLE_LATENCY_MAX_US), Some(2));
        assert_eq!(choose(&t, u64::MAX, IDLE_LATENCY_MAX_US), Some(2), "no timer: the deepest");
        assert_eq!(choose(&t, u64::MAX, 60), Some(1), "C3's exit is over the cap");
        assert_eq!(choose(&[], u64::MAX, IDLE_LATENCY_MAX_US), None, "no table: a halt");
        // CPU 0's ticks never stop: at most 10 ms to wait.
        assert_eq!(choose(&t, 10_000, IDLE_LATENCY_MAX_US), Some(2));
    }

    #[test]
    fn a_good_table_is_taken() {
        let table = [halt(1), mwait(0x10, 50), mwait(0x20, 100)];
        let (parsed, count) = parse(&bytes(&table)).unwrap();
        assert_eq!(&parsed[..count], &table);
        assert_eq!(check(&table, &INTEL), Ok(()));
        assert_eq!(describe(&table), "C1 halt (1 us); C2 mwait 0x10 (50 us); C3 mwait 0x20 (100 us)");
        assert_eq!(check(&[], &Features::default()), Ok(()), "empty: halt only, on any CPU");
        assert_eq!(describe(&[]), "halt only");
    }

    #[test]
    fn what_is_not_a_table() {
        assert_eq!(parse(&[0; 15]).err(), Some(Refusal::Size));
        assert_eq!(parse(&[0; 5 * ENTRY_BYTES]).err(), Some(Refusal::Size));
        assert_eq!(parse(&[]).map(|(_, n)| n), Ok(0));
    }

    #[test]
    fn what_the_cpu_cannot_do_is_refused() {
        let io = Entry { kind: 3, hint: 0x415, exit_latency_us: 100, target_residency_us: 300 };
        assert_eq!(check(&[halt(1), io], &INTEL), Err(Refusal::Kind(1)), "no kind for a port read");
        assert_eq!(check(&[Entry { hint: 1, ..halt(1) }], &INTEL), Err(Refusal::HaltHint(0)));
        let no_monitor = Features { monitor: false, ..INTEL };
        assert_eq!(check(&[halt(1), mwait(0x10, 50)], &no_monitor), Err(Refusal::NoMonitor(1)), "TCG: no MONITOR");
        assert_eq!(check(&[mwait(0x12, 50)], &INTEL), Err(Refusal::Hint(0)), "C2 has only sub-states 0 and 1");
        assert_eq!(check(&[mwait(0x30, 50)], &INTEL), Err(Refusal::Hint(0)), "no C4 listed");
        assert_eq!(check(&[mwait(0x110, 50)], &INTEL), Err(Refusal::Hint(0)), "past 8 bits");
        assert_eq!(check(&[mwait(0x01, 2)], &INTEL), Ok(()), "C1's second sub-state");
        let no_break = Features { break_on_interrupt: false, ..INTEL };
        assert_eq!(check(&[halt(1), mwait(0x00, 2)], &no_break), Err(Refusal::NoBreakOnInterrupt(1)), "MWAIT with ECX = 1 needs leaf 5 ECX bits 0-1");
        assert_eq!(check(&[halt(1)], &no_break), Ok(()), "a halt needs none");
        assert!(std::format!("{}", Refusal::NoBreakOnInterrupt(1)).contains("masked interrupt"));
        let no_arat = Features { arat: false, ..INTEL };
        assert_eq!(check(&[mwait(0x00, 2)], &no_arat), Ok(()), "C1 needs no ARAT");
        assert_eq!(check(&[mwait(0x00, 2), mwait(0x10, 50)], &no_arat), Err(Refusal::NoArat(1)));
        let no_tsc = Features { invariant_tsc: false, ..INTEL };
        assert_eq!(check(&[mwait(0x10, 50)], &no_tsc), Err(Refusal::NoInvariantTsc(0)));
        assert_eq!(check(&[mwait(0x10, LATENCY_MAX_US + 1)], &INTEL), Err(Refusal::Latency(0)));
        let short = Entry { target_residency_us: 10, ..mwait(0x10, 50) };
        assert_eq!(check(&[short], &INTEL), Err(Refusal::Latency(0)), "residency below its latency");
        assert_eq!(check(&[mwait(0x10, 50), halt(1)], &INTEL), Err(Refusal::Order(1)));
        assert_eq!(check(&[halt(1); 5], &INTEL), Err(Refusal::Size));
        assert!(std::format!("{}", Refusal::NoArat(2)).contains("no ARAT"));
    }

    #[test]
    fn the_published_table_is_read_whole() {
        let p = Published::new();
        assert_eq!(p.read().1, 0, "nothing given: halt only");
        let table = [halt(1), mwait(0x10, 50)];
        p.publish(&table);
        let (read, count) = p.read();
        assert_eq!(&read[..count], &table);
        p.publish(&[]);
        assert_eq!(p.read().1, 0, "taken back");
    }

    /// Readers on other threads never see half of one table and half of
    /// another while a writer replaces it again and again - for as long
    /// as it takes them to read many times while it writes (a loaded
    /// host may start them late: the writer keeps going until they have).
    #[test]
    fn readers_never_see_a_torn_table() {
        use std::sync::atomic::AtomicBool;
        use std::sync::Arc;
        let p = Arc::new(Published::new());
        let a = [halt(1), mwait(0x10, 50), mwait(0x20, 100)];
        let b = [mwait(0x01, 2)];
        p.publish(&a);
        let done = Arc::new(AtomicBool::new(false));
        let reads = Arc::new(AtomicU64::new(0));
        let readers: std::vec::Vec<_> = (0..3)
            .map(|_| {
                let (p, done, reads) = (p.clone(), done.clone(), reads.clone());
                std::thread::spawn(move || {
                    while !done.load(Ordering::Relaxed) {
                        let (read, count) = p.read();
                        assert!(&read[..count] == &a[..] || &read[..count] == &b[..], "a torn table: {:?}", &read[..count]);
                        reads.fetch_add(1, Ordering::Relaxed);
                    }
                })
            })
            .collect();
        let started = std::time::Instant::now();
        let mut n = 0u64;
        while (n < 20_000 || reads.load(Ordering::Relaxed) < 20_000) && started.elapsed() < std::time::Duration::from_secs(20) {
            p.publish(if n % 2 == 0 { &b } else { &a });
            n += 1;
        }
        done.store(true, Ordering::Relaxed);
        for r in readers {
            r.join().unwrap();
        }
        assert!(reads.load(Ordering::Relaxed) >= 20_000, "the readers hardly ran: {} reads", reads.load(Ordering::Relaxed));
    }

    #[test]
    fn the_idle_stats_are_laid_out_as_abi_energy_says() {
        use abi::energy::{IDLE_HEADER, IDLE_PER_CPU};
        let mwait = Entry { kind: KIND_MWAIT, hint: 0x10, exit_latency_us: 80, target_residency_us: 240 };
        let mut entries = [Entry::default(); ENTRIES_MAX];
        entries[0] = halt(1);
        entries[1] = mwait;
        // CPU n entered C1 n times and C2 10n times, 3n seconds in C2 at 2 GHz.
        let counters = |cpu: usize| {
            let n = cpu as u64;
            ([n, 10 * n, 0, 0], [0, 3 * n * 2_000_000_000, 0, 0])
        };
        let words = stats_words(Some((entries, 2)), 4, 3, 2_000_000_000, counters);
        assert_eq!(words.len(), IDLE_HEADER + 3 * IDLE_PER_CPU, "room for 3 of 4 CPUs");
        assert_eq!(&words[..4], &[abi::energy::IDLE_VERSION, 4, 3, 2]);
        assert_eq!(&words[4..10], &[u64::from(KIND_HALT), 0, 1, u64::from(KIND_MWAIT), 0x10, 80]);
        assert!(words[10..IDLE_HEADER].iter().all(|&w| w == 0), "states not in force are zeros");
        let cpu2 = &words[IDLE_HEADER + 2 * IDLE_PER_CPU..];
        assert_eq!(&cpu2[..4], &[2, 0, 20, 6_000_000]);
        // No table, an unknown TSC: the counters still, times 0.
        let words = stats_words(None, 2, 8, 0, counters);
        assert_eq!(words.len(), IDLE_HEADER + 2 * IDLE_PER_CPU);
        assert_eq!(words[3], 0);
        assert_eq!(&words[IDLE_HEADER + IDLE_PER_CPU..][..4], &[1, 0, 10, 0]);
        // Hours at a high TSC rate do not overflow.
        let long = stats_words(None, 1, 1, 4_000_000_000, |_| ([1; ENTRIES_MAX], [u64::MAX / 2; ENTRIES_MAX]));
        assert_eq!(long[IDLE_HEADER + 1], (u128::from(u64::MAX / 2) * 1_000_000 / 4_000_000_000) as u64);
    }
}
