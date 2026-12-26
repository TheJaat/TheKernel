//! Arm's interrupt controller, the "GIC" - the part of it that is
//! arithmetic.
//!
//! A device does not interrupt a CPU directly. Its wire goes to the
//! interrupt controller, which knows for each wire whether it is
//! enabled, how urgent it is and which CPU should hear of it, and
//! raises the CPU's one interrupt input. The CPU then asks the
//! controller "which?", handles it, and says "done".
//!
//! Interrupts have numbers:
//!
//! ```text
//!      0 - 15    "SGI": one CPU poking another (software generated)
//!     16 - 31    "PPI": private to each CPU - its timer is one
//!     32 - 1019  "SPI": shared - devices
//!   1020 - 1023  not interrupts: answers meaning "nothing, after all"
//! ```
//!
//! The controller has a part shared by all CPUs (the "distributor")
//! and a part per CPU. Two versions are in use and this kernel speaks
//! both:
//!
//!   - version 2: the per-CPU part is a block of registers in memory,
//!     the same address showing each CPU its own;
//!   - version 3: the per-CPU part is CPU registers (`ICC_*`), plus a
//!     "redistributor" in memory for each CPU, where its private
//!     interrupts are enabled.
//!
//! This file is where registers are and what their bits mean, so that
//! it can be tested on the host. Touching them is `arch/aarch64/gic.rs`.

/// The first number that is not an interrupt.
pub const FIRST_SPECIAL: u32 = 1020;

/// The distributor's registers (both versions), as offsets.
pub mod distributor {
    /// On and off.
    pub const CONTROL: usize = 0x000;
    /// What this controller has: bits 0-4 say how many interrupts.
    pub const TYPE: usize = 0x004;
    /// One bit per interrupt: which group (0 or 1) it belongs to.
    pub const GROUP: usize = 0x080;
    /// One bit per interrupt: writing 1 enables it.
    pub const SET_ENABLE: usize = 0x100;
    /// One bit per interrupt: writing 1 disables it.
    pub const CLEAR_ENABLE: usize = 0x180;
    /// One bit per interrupt: writing 1 takes back its pending state.
    pub const CLEAR_PENDING: usize = 0x280;
    /// One byte per interrupt: its priority. Lower is more urgent.
    pub const PRIORITY: usize = 0x400;
    /// Version 2 only - one byte per interrupt: a bit for each CPU
    /// that may be given it.
    pub const TARGETS: usize = 0x800;
    /// Two bits per interrupt: how its line says "now" (see `trigger`).
    pub const CONFIG: usize = 0xC00;
    /// Version 3 only - eight bytes per shared interrupt: the name of
    /// the CPU it goes to, in the form of `route`.
    pub const ROUTE: usize = 0x6000;

    /// Version 2 only: writing here sends a software interrupt to
    /// other CPUs (see `software_v2`).
    pub const SOFTWARE: usize = 0xF00;

    /// Version 2: forward interrupts to the CPUs.
    pub const ENABLE: u32 = 1;
    /// Version 3: forward group 1 interrupts.
    pub const ENABLE_GROUP_1: u32 = 1 << 1;
    /// Version 3: "affinity routing" - CPUs are named by their
    /// `MPIDR` rather than by a bit in a byte. Version 3's own way.
    pub const AFFINITY_ROUTING: u32 = 1 << 4;
    /// Version 3: a write to this register is still taking effect.
    pub const WRITE_PENDING: u32 = 1 << 31;
}

/// Version 2's per-CPU registers.
pub mod cpu_interface {
    pub const CONTROL: usize = 0x00;
    /// Only interrupts more urgent than this reach the CPU.
    pub const PRIORITY_MASK: usize = 0x04;
    /// Reading it is the question "which interrupt?" - and takes it.
    pub const ACKNOWLEDGE: usize = 0x0C;
    /// Writing an interrupt's number here says it has been handled.
    pub const END: usize = 0x10;

    pub const ENABLE: u32 = 1;
}

/// Version 3's per-CPU part in memory. Each CPU has two 64 KiB frames
/// side by side: one about the CPU itself, one for its SGIs and PPIs
/// (laid out like the start of a distributor).
pub mod redistributor {
    /// What this redistributor is: bit 4 says it is the last one, and
    /// bits 32-63 name its CPU.
    pub const TYPE: usize = 0x008;
    /// Whether the CPU is "asleep" to the controller.
    pub const WAKE: usize = 0x014;
    /// The second frame begins here.
    pub const PRIVATE: usize = 0x1_0000;
    /// From one CPU's frames to the next's.
    pub const STRIDE: usize = 0x2_0000;

    pub const LAST: u64 = 1 << 4;
    /// WAKE: the kernel says the CPU is asleep...
    pub const PROCESSOR_SLEEP: u32 = 1 << 1;
    /// ...and the controller agrees.
    pub const CHILDREN_ASLEEP: u32 = 1 << 2;
}

/// The priority given to every interrupt this kernel enables: in the
/// middle, so that the mask register can let it through.
pub const PRIORITY: u8 = 0xA0;
/// A priority mask that lets every priority through.
pub const ANY_PRIORITY: u32 = 0xFF;

/// Where interrupt `id`'s bit is among registers of one bit each
/// starting at `base`: the register's offset, and the bit as a mask.
pub fn bit(base: usize, id: u32) -> (usize, u32) {
    (base + (id as usize / 32) * 4, 1 << (id % 32))
}

/// Where interrupt `id` says how its line is to be read: the
/// register's offset, and the bit that means "edge".
///
/// A device asks for attention by raising a wire. The controller can
/// read the wire two ways. *Level*: the interrupt is wanted for as
/// long as the wire is up - so it must be kept from arriving again
/// until someone has made the device lower it. *Edge*: the interrupt
/// is wanted once each time the wire goes up - the controller
/// remembers that it did, and a wire left up asks for nothing more.
/// Which one a device means is in the machine's description.
pub fn trigger(id: u32) -> (usize, u32) {
    (distributor::CONFIG + (id as usize / 16) * 4, 0b10 << ((id % 16) * 2))
}

/// The value of a shared interrupt's ROUTE register that sends it to
/// the CPU whose `MPIDR_EL1` is `mpidr`: the four parts of the CPU's
/// name, where that register has them (bits 0-23 and 32-39).
pub fn route(mpidr: u64) -> u64 {
    mpidr & 0x0000_00FF_00FF_FFFF
}

/// Where interrupt `id`'s byte is among registers of one byte each
/// starting at `base`.
pub fn byte(base: usize, id: u32) -> usize {
    base + id as usize
}

/// How many interrupt numbers the distributor has, from its TYPE
/// register: 32 for each step of the low five bits, at most 1020.
pub fn lines(type_register: u32) -> u32 {
    (32 * ((type_register & 0x1F) + 1)).min(FIRST_SPECIAL)
}

/// The interrupt a read of the acknowledge register reported - or None
/// if it was one of the answers that mean "nothing": the interrupt
/// went away, or another CPU took it. `version` 2 keeps the number in
/// ten bits (the next three say which CPU sent an SGI); version 3 in
/// twenty-four.
pub fn acknowledged(value: u32, version: u8) -> Option<u32> {
    let id = if version == 2 { value & 0x3FF } else { value & 0xFF_FFFF };
    // Only the four numbers 1020-1023 are special; version 3 has real
    // interrupts above them.
    (!(FIRST_SPECIAL..FIRST_SPECIAL + 4).contains(&id)).then_some(id)
}

/// What kind of interrupt a number is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// From another CPU.
    Software,
    /// This CPU's own.
    Private,
    /// A device's.
    Shared,
    /// A device's message, through GICv3's ITS (K207).
    Lpi,
}

pub fn kind(id: u32) -> Kind {
    match id {
        0..=15 => Kind::Software,
        16..=31 => Kind::Private,
        FIRST_LPI.. => Kind::Lpi,
        _ => Kind::Shared,
    }
}

/// A CPU's name as a redistributor's TYPE register gives it, from the
/// CPU's own `MPIDR_EL1`: that register has the four parts of the name
/// in bits 0-23 and 32-39, the redistributor has them in bits 32-63.
pub fn affinity(mpidr: u64) -> u64 {
    ((mpidr >> 32) & 0xFF) << 24 | (mpidr & 0xFF_FFFF)
}

/// Whether the redistributor whose TYPE register reads `type_register`
/// is the one of the CPU whose `MPIDR_EL1` is `mpidr`.
pub fn is_redistributor_of(type_register: u64, mpidr: u64) -> bool {
    type_register >> 32 == affinity(mpidr)
}

// ---- one CPU interrupting another -----------------------------------------

/// Interrupts 0 to 15 are "software generated": no device raises
/// them, a CPU does, by writing a register, to interrupt another CPU.
/// The kernel uses three (the third only with pseudo-NMIs).
///
/// "Look at the queue": a thread was made ready that the CPU could
/// run, and it sits halted (sched.rs calls this a poke).
pub const SOFTWARE_RESCHEDULE: u32 = 0;
/// "Stop": the kernel is halting, on every CPU.
pub const SOFTWARE_STOP: u32 = 1;
/// "Dump": write down where you are (K222's state dump, the watchdog's
/// report). Sent only with pseudo-NMIs on (`pnmi`, K223): it then
/// reaches a CPU stuck with its interrupts off, as x86's NMI does.
pub const SOFTWARE_DUMP: u32 = 2;

/// The software interrupts a CPU forgets as it starts, version 3 (its
/// redistributor's CLEAR_PENDING, `wake_v3`; k223-arm-2): the dump's.
/// One sent to a CPU that was being switched off (K256) stays pending in
/// its redistributor, and would be taken as soon as it is enabled again
/// on its return - an answer to a dump long over, or to another one
/// that did not ask it. Not the stop: a CPU coming back while the
/// kernel stops must stop. Not the poke: one more look at the queue is
/// harmless, and a CPU that starts looks anyway.
pub const CLEARED_AT_START: u32 = 1 << SOFTWARE_DUMP;

/// Version 2: what to write to the distributor's SOFTWARE register to
/// send software interrupt `id` to the CPUs in `targets` - a bit for
/// each, the same bits as in a TARGETS byte.
pub fn software_v2(targets: u8, id: u32) -> u32 {
    u32::from(targets) << 16 | (id & 0xF)
}

/// Version 3: what to write to the CPU's own `ICC_SGI1R_EL1` register
/// to send software interrupt `id` to the CPU whose `MPIDR_EL1` is
/// `mpidr`. The register names a group of up to 16 CPUs by the upper
/// three parts of their name, and each one in it by a bit - so a CPU
/// whose lowest part is 16 or more cannot be named: None.
pub fn software_v3(mpidr: u64, id: u32) -> Option<u64> {
    let lowest = mpidr & 0xFF;
    if lowest >= 16 {
        return None;
    }
    let part = |shift: u32| (mpidr >> shift) & 0xFF;
    Some(part(32) << 48 | part(16) << 32 | u64::from(id & 0xF) << 24 | part(8) << 16 | 1 << lowest)
}

// ---- the timer -----------------------------------------------------------

/// How far the CPU's counter moves between two ticks, for a counter
/// running at `frequency` Hz and `hz` ticks a second. None if the
/// frequency is not known (0) or is too low for that many ticks.
pub fn tick_interval(frequency: u64, hz: u64) -> Option<u64> {
    if hz == 0 {
        return None;
    }
    match frequency / hz {
        0 => None,
        interval => Some(interval),
    }
}

/// The next time to interrupt after the one at `deadline`, when the
/// counter reads `now`: the next multiple of `interval` past
/// `deadline` that is still to come. Stepping from the deadline rather
/// than from `now` keeps ticks from drifting; skipping whole intervals
/// keeps a late kernel from being interrupted over and over to catch
/// up. Also returns how many ticks that was (at least 1).
pub fn next_deadline(deadline: u64, now: u64, interval: u64) -> (u64, u64) {
    let behind = now.saturating_sub(deadline) / interval;
    (deadline + (behind + 1) * interval, behind + 1)
}

/// A one-shot timer's interrupt, when the counter reads `now` and the
/// next tick was due at `next_tick` (K24, journal entry 128): how many
/// ticks have come (0 if this is an early interrupt, for a sleeper),
/// and when the next tick is due. The timer is set again each time, for
/// the next tick or a sleeper before it, whichever is first.
pub fn after_interrupt(next_tick: u64, now: u64, interval: u64) -> (u64, u64) {
    if now < next_tick {
        (0, next_tick)
    } else {
        let (next, passed) = next_deadline(next_tick, now, interval);
        (passed, next)
    }
}

/// Counter steps as milliseconds.
pub fn milliseconds(steps: u64, frequency: u64) -> u64 {
    if frequency == 0 {
        return 0;
    }
    (u128::from(steps) * 1000 / u128::from(frequency)) as u64
}

/// The first LPI: message-signalled interrupts, through GICv3's ITS
/// (K207). Below it are the software, private and shared interrupts.
pub const FIRST_LPI: u32 = 8192;

/// Whether `id` is an LPI.
pub fn is_lpi(id: u32) -> bool {
    id >= FIRST_LPI
}

/// The LPIs' redistributor registers (in its first frame, RD_base), and
/// the distributor's word on them.
pub mod lpi {
    /// GICR_CTLR: bit 0 lets LPIs in.
    pub const CONTROL: usize = 0x0000;
    pub const ENABLE_LPIS: u32 = 1 << 0;
    /// GICR_TYPER bit 0: the redistributor takes LPIs; bits 8-23 its
    /// processor number (an ITS without PTA names a CPU by it).
    pub const PHYSICAL_LPIS: u64 = 1 << 0;
    /// GICR_PROPBASER: the LPIs' configuration table, a byte each - its
    /// priority, and bit 0, enabled - and how many ID bits it covers.
    pub const PROPERTIES: usize = 0x0070;
    /// GICR_PENDBASER: the LPIs' pending table, a bit each, on a 64 KiB
    /// boundary.
    pub const PENDING: usize = 0x0078;
    /// The configuration byte's "enabled".
    pub const ENABLED: u8 = 1 << 0;
    /// GICD_TYPER bit 17: the controller has LPIs.
    pub const DISTRIBUTOR_HAS_LPIS: u32 = 1 << 17;
    /// The tables' memory: inner-shareable, normal write-back - the
    /// kernel's own memory, which the controller reads as the CPUs do.
    /// PROPBASER's and PENDBASER's cache field is bits 7-9; BASER's and
    /// CBASER's bits 59-61. Shareability is bits 10-11 in all.
    pub const INNER_SHAREABLE: u64 = 1 << 10;
    pub const WRITE_BACK_LOW: u64 = 0b111 << 7;
    pub const WRITE_BACK_HIGH: u64 = 0b111 << 59;
    /// How many ID bits the kernel gives LPIs: 8192 of them, 8192 to
    /// 16383 - a configuration table of 8 KiB, a pending table of 2.
    pub const ID_BITS: u32 = 14;
    /// How many LPIs that is: 8192 to 16383.
    pub const COUNT: u32 = (1 << ID_BITS) - super::FIRST_LPI;

    /// GICR_PROPBASER's value for a table at `physical`.
    pub fn properties(physical: u64) -> u64 {
        physical & 0x000F_FFFF_FFFF_F000 | INNER_SHAREABLE | WRITE_BACK_LOW | u64::from(ID_BITS - 1)
    }

    /// GICR_PENDBASER's value for a table at `physical` (64 KiB-aligned),
    /// already zeroed.
    pub fn pending(physical: u64) -> u64 {
        physical & 0x000F_FFFF_FFFF_0000 | INNER_SHAREABLE | WRITE_BACK_LOW
    }
}

/// The Interrupt Translation Service (K207): GICv3's way to turn a
/// device's message - its ID, and an event number it writes - into an
/// LPI. It is driven by commands in a queue in memory, and keeps its
/// tables there too.
pub mod its {
    /// GITS_CTLR: bit 0 on; bit 31 quiescent.
    pub const CONTROL: usize = 0x0000;
    pub const ENABLED: u32 = 1 << 0;
    /// GITS_TYPER (64 bits): what this ITS is.
    pub const TYPE: usize = 0x0008;
    /// GITS_CBASER, CWRITER, CREADR: the command queue.
    pub const COMMANDS: usize = 0x0080;
    pub const WRITE: usize = 0x0088;
    pub const READ: usize = 0x0090;
    /// GITS_BASER0-7: its tables, 8 bytes each.
    pub const TABLES: usize = 0x0100;
    /// GITS_TRANSLATER, in the second 64 KiB frame: what a device writes
    /// its event number to.
    pub const TRANSLATER: u64 = 0x1_0040;
    /// A command is 32 bytes.
    pub const COMMAND_SIZE: usize = 32;
    /// CREADR bit 0: the ITS stopped at a command it could not do.
    pub const STALLED: u64 = 1 << 0;

    /// What GITS_TYPER says.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct Type {
        /// Bytes an interrupt translation table entry takes.
        pub itt_entry: u64,
        /// Bits a device ID may have.
        pub device_bits: u32,
        /// Whether a collection names its redistributor by physical
        /// address (PTA), or by processor number.
        pub physical_target: bool,
    }

    pub fn typer(value: u64) -> Type {
        Type { itt_entry: ((value >> 4) & 0xF) + 1, device_bits: ((value >> 13) & 0x1F) as u32 + 1, physical_target: value & (1 << 19) != 0 }
    }

    /// A table register's kinds (GITS_BASER bits 56-58).
    pub const TABLE_NONE: u64 = 0;
    pub const TABLE_DEVICES: u64 = 1;
    pub const TABLE_COLLECTIONS: u64 = 4;

    /// A table register's kind, and its entries' size in bytes.
    pub fn table_kind(value: u64) -> (u64, u64) {
        ((value >> 56) & 0x7, ((value >> 48) & 0x1F) + 1)
    }

    /// GITS_BASER's value: a flat table of `pages` 4 KiB pages at
    /// `physical`, keeping the register's read-only kind and entry size.
    pub fn table(old: u64, physical: u64, pages: u64) -> u64 {
        const VALID: u64 = 1 << 63;
        let kept = old & (0x7 << 56 | 0x1F << 48);
        VALID | kept | super::lpi::WRITE_BACK_HIGH | physical & 0x0000_FFFF_FFFF_F000 | super::lpi::INNER_SHAREABLE | (pages - 1).min(0xFF)
    }

    /// GITS_CBASER's value: a queue of `pages` 4 KiB pages at `physical`.
    pub fn queue(physical: u64, pages: u64) -> u64 {
        const VALID: u64 = 1 << 63;
        VALID | super::lpi::WRITE_BACK_HIGH | physical & 0x000F_FFFF_FFFF_F000 | super::lpi::INNER_SHAREABLE | (pages - 1).min(0xFF)
    }

    /// A command: four 64-bit words.
    pub type Command = [u64; 4];

    /// MAPD: device `device`'s events are translated through the table
    /// at `itt` (256-byte aligned), for event numbers of `bits` bits.
    pub fn map_device(device: u32, itt: u64, bits: u32) -> Command {
        [0x08 | u64::from(device) << 32, u64::from(bits.max(1) - 1), 1 << 63 | itt & 0x000F_FFFF_FFFF_FF00, 0]
    }

    /// MAPC: collection `collection`'s LPIs go to the redistributor
    /// `target` names (its physical address, or its processor number <<
    /// 16, as `Type::physical_target` says).
    pub fn map_collection(collection: u16, target: u64) -> Command {
        [0x09, 0, 1 << 63 | target & 0x0007_FFFF_FFFF_0000 | u64::from(collection), 0]
    }

    /// MAPTI: device `device`'s event `event` raises LPI `lpi`, sent to
    /// collection `collection`.
    pub fn map_event(device: u32, event: u32, lpi: u32, collection: u16) -> Command {
        [0x0A | u64::from(device) << 32, u64::from(event) | u64::from(lpi) << 32, u64::from(collection), 0]
    }

    /// INV: the ITS reads LPI configuration again for `device`'s `event`.
    pub fn invalidate(device: u32, event: u32) -> Command {
        [0x0C | u64::from(device) << 32, u64::from(event), 0, 0]
    }

    /// INVALL: the ITS reads again the configuration of every LPI
    /// collection `collection` takes.
    pub fn invalidate_all(collection: u16) -> Command {
        [0x0D, 0, u64::from(collection), 0]
    }

    /// SYNC: everything before it is done, for the redistributor
    /// `target` (as `map_collection`'s).
    pub fn sync(target: u64) -> Command {
        [0x05, 0, target & 0x0007_FFFF_FFFF_0000, 0]
    }

    /// A target for `map_collection` and `sync`: the redistributor's
    /// physical address, or its processor number.
    pub fn target(physical_target: bool, redistributor: u64, processor: u64) -> u64 {
        if physical_target { redistributor } else { processor << 16 }
    }

    /// MOVI: device `device`'s event `event` goes to collection
    /// `collection` from now on (K79-its).
    pub fn move_event(device: u32, event: u32, collection: u16) -> Command {
        [0x01 | u64::from(device) << 32, u64::from(event), u64::from(collection), 0]
    }

    /// Moving an event's LPI from the redistributor `old` names to the
    /// one `new` names: MOVI, then a SYNC for each - the old one's, so
    /// that what it held of the LPI (pending, or being taken) is done
    /// with before anything else; the new one's, so that it is there
    /// before the next command.
    pub fn move_sequence(device: u32, event: u32, collection: u16, old: u64, new: u64) -> [Command; 3] {
        [move_event(device, event, collection), sync(old), sync(new)]
    }

    /// Collections the kernel keeps: one per CPU, for the first this
    /// many CPUs (the collection table is sized for them); a CPU past
    /// them takes no LPIs - its events stay on collection 0, the boot
    /// CPU's.
    pub const COLLECTIONS: usize = 16;
    const _: () = assert!(COLLECTIONS <= 32, "a bit each in a u32; a byte each in the ITS's places");

    /// The collection an event whose home is CPU `home` goes to: the
    /// home's own, if that CPU takes interrupts (`online`) and its
    /// collection is mapped; else the boot CPU's, 0.
    pub fn collection_for(home: usize, online: bool, mapped: bool) -> u16 {
        if home < COLLECTIONS && online && mapped { home as u16 } else { 0 }
    }

    /// The command queue: where the command after the one at `next`
    /// goes, in a queue of `size` bytes (it wraps).
    pub fn advance(next: usize, size: usize) -> usize {
        (next + COMMAND_SIZE) % size
    }

    /// How far the ITS has read, from GITS_CREADR, against `next` -
    /// where the last command written ends.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Progress {
        /// Read up to `next`: every command done.
        Done,
        /// Still reading.
        Waiting,
        /// Stopped at a command it could not do.
        Stalled,
    }

    pub fn progress(read: u64, next: usize) -> Progress {
        if read & STALLED != 0 {
            Progress::Stalled
        } else if read & 0xF_FFE0 == next as u64 {
            Progress::Done
        } else {
            Progress::Waiting
        }
    }
}

/// K79: where each shared interrupt goes - its home CPU (the kernel's
/// number; the boot CPU, 0, unless placed elsewhere: a device's MSI-X
/// entry n on CPU n, round the CPUs) - and which CPUs take interrupts
/// now. A line whose home is not online goes to the boot CPU, and back
/// home when it is. The bookkeeping only; the controller's registers
/// are the caller's (`route`, called for each line that must move).
pub mod homes {
    use core::sync::atomic::{AtomicU16, AtomicU64, Ordering};

    use crate::smp::MAX_CPUS;

    /// Shared interrupts' numbers are below this (the GIC's 1020).
    pub const SHARED_MAX: usize = 1020;
    const WORDS: usize = MAX_CPUS.div_ceil(64);

    pub struct Homes {
        home: [AtomicU16; SHARED_MAX],
        online: [AtomicU64; WORDS],
        /// The CPUs `before_suspend` took out, for `after_resume`.
        suspended: [AtomicU64; WORDS],
    }

    impl Default for Homes {
        fn default() -> Homes {
            Homes::new()
        }
    }

    impl Homes {
        pub const fn new() -> Homes {
            Homes { home: [const { AtomicU16::new(0) }; SHARED_MAX], online: [const { AtomicU64::new(0) }; WORDS], suspended: [const { AtomicU64::new(0) }; WORDS] }
        }

        pub fn is_online(&self, cpu: usize) -> bool {
            cpu < MAX_CPUS && self.online[cpu / 64].load(Ordering::Acquire) & 1 << (cpu % 64) != 0
        }

        fn set_online(&self, cpu: usize, on: bool) {
            if on {
                self.online[cpu / 64].fetch_or(1 << (cpu % 64), Ordering::AcqRel);
            } else {
                self.online[cpu / 64].fetch_and(!(1 << (cpu % 64)), Ordering::AcqRel);
            }
        }

        /// Where interrupt `id` goes now: its home, if online; else the
        /// boot CPU.
        pub fn now_at(&self, id: u32) -> usize {
            let home = self.home.get(id as usize).map_or(0, |home| usize::from(home.load(Ordering::Relaxed)));
            if self.is_online(home) { home } else { 0 }
        }

        /// Interrupt `id`'s home is `cpu` from now on (a number past
        /// what is kept, or a CPU past MAX_CPUS: nothing). Returns
        /// where it goes now; the caller routes it there.
        pub fn place(&self, id: u32, cpu: usize) -> usize {
            if (id as usize) < SHARED_MAX && cpu < MAX_CPUS {
                self.home[id as usize].store(cpu as u16, Ordering::Relaxed);
            }
            self.now_at(id)
        }

        /// Every line below `lines` whose home is `cpu`, to `route`.
        fn homed(&self, cpu: usize, lines: u32, route: &mut impl FnMut(u32)) {
            for id in 32..lines.min(SHARED_MAX as u32) {
                if usize::from(self.home[id as usize].load(Ordering::Relaxed)) == cpu {
                    route(id);
                }
            }
        }

        /// CPU `cpu` takes interrupts (it started, or is back): its
        /// lines home. The boot CPU's are where they are - it is every
        /// line's fallback, and never leaves - so nothing moves for it.
        pub fn back(&self, cpu: usize, lines: u32, route: &mut impl FnMut(u32)) {
            if cpu < MAX_CPUS {
                self.set_online(cpu, true);
                if cpu != 0 {
                    self.homed(cpu, lines, route);
                }
            }
        }

        /// Before CPU `cpu` stops taking interrupts (it goes offline):
        /// its lines to the boot CPU. The boot CPU never leaves.
        pub fn leaving(&self, cpu: usize, lines: u32, route: &mut impl FnMut(u32)) {
            if cpu != 0 && cpu < MAX_CPUS {
                self.set_online(cpu, false);
                self.homed(cpu, lines, route);
            }
        }

        /// Before the machine suspends: every line to the boot CPU, the
        /// CPUs that were online remembered.
        pub fn before_suspend(&self, lines: u32, route: &mut impl FnMut(u32)) {
            for word in 0..WORDS {
                let mask = self.online[word].load(Ordering::Acquire) & if word == 0 { !1 } else { !0 };
                self.suspended[word].fetch_or(mask, Ordering::AcqRel);
                for bit in 0..64 {
                    if mask & 1 << bit != 0 {
                        self.leaving(word * 64 + bit, lines, route);
                    }
                }
            }
        }

        /// After the machine resumes, its CPUs started again: their
        /// lines home.
        pub fn after_resume(&self, lines: u32, route: &mut impl FnMut(u32)) {
            for word in 0..WORDS {
                let mask = self.suspended[word].swap(0, Ordering::AcqRel);
                for bit in 0..64 {
                    if mask & 1 << bit != 0 {
                        self.back(word * 64 + bit, lines, route);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_its_queue_wraps_and_its_reading_is_read_right() {
        // A page: 128 commands of 32 bytes; the 128th's end is the start.
        let mut next = 0;
        for _ in 0..127 {
            next = its::advance(next, 4096);
        }
        assert_eq!(next, 4064);
        assert_eq!(its::advance(next, 4096), 0);
        // CREADR: bits 5-19 the offset; bit 0 stalled; the rest ignored.
        assert_eq!(its::progress(4064, 4064), its::Progress::Done);
        assert_eq!(its::progress(0xFFF0_0000 | 4064, 4064), its::Progress::Done, "bits above 19 are not the offset");
        assert_eq!(its::progress(4032, 4064), its::Progress::Waiting);
        assert_eq!(its::progress(4032 | its::STALLED, 4064), its::Progress::Stalled);
        assert_eq!(its::progress(0, 0), its::Progress::Done);
    }

    #[test]
    fn an_event_moves_by_movi_then_a_sync_for_each_redistributor() {
        // MOVI (IHI 0069, 5.3.13): DW0 the opcode 0x01 and the device ID
        // in bits 32-63; DW1 the event; DW2 the collection in bits 0-15.
        assert_eq!(its::move_event(0x0300, 2, 3), [0x0000_0300_0000_0001, 2, 3, 0]);
        let old = its::target(false, 0, 0);
        let new = its::target(false, 0, 2);
        let moves = its::move_sequence(0x0300, 2, 2, old, new);
        assert_eq!(moves[0], its::move_event(0x0300, 2, 2));
        assert_eq!(moves[1], its::sync(old), "the old redistributor's SYNC first");
        assert_eq!(moves[2], its::sync(new));
        assert_eq!(moves[2], [0x05, 0, 0x0002_0000, 0]);
        // Which collection: the home's while it is online and mapped;
        // else the boot CPU's; past the kept collections, the boot CPU's.
        assert_eq!(its::collection_for(3, true, true), 3);
        assert_eq!(its::collection_for(3, false, true), 0);
        assert_eq!(its::collection_for(3, true, false), 0);
        assert_eq!(its::collection_for(its::COLLECTIONS, true, true), 0);
    }

    #[test]
    fn lines_go_to_their_home_cpu_only_while_it_is_online() {
        use homes::Homes;
        let homes = Homes::new();
        let mut moved = std::vec::Vec::new();
        homes.back(0, 288, &mut |id| moved.push(id));
        // Placed before its CPU is online: the boot CPU, until it is.
        assert_eq!(homes.place(40, 2), 0);
        homes.back(1, 288, &mut |id| moved.push(id));
        homes.back(2, 288, &mut |id| moved.push(id));
        assert_eq!(moved, [40], "only the line whose home came online moved");
        assert_eq!(homes.now_at(40), 2);
        assert_eq!(homes.place(41, 1), 1);
        assert_eq!(homes.now_at(33), 0, "an unplaced line stays on the boot CPU");
        // CPU 2 leaves: its line to the boot CPU; CPU 1's stays.
        moved.clear();
        homes.leaving(2, 288, &mut |id| moved.push(id));
        assert_eq!((moved.as_slice(), homes.now_at(40), homes.now_at(41)), (&[40][..], 0, 1));
        // The boot CPU never leaves.
        homes.leaving(0, 288, &mut |id| moved.push(id));
        assert!(homes.is_online(0));
        homes.back(2, 288, &mut |_| {});
        // A suspend: all to the boot CPU; a resume: home again.
        moved.clear();
        homes.before_suspend(288, &mut |id| moved.push(id));
        moved.sort();
        assert_eq!(moved, [40, 41]);
        assert_eq!((homes.now_at(40), homes.now_at(41)), (0, 0));
        moved.clear();
        homes.after_resume(288, &mut |id| moved.push(id));
        moved.sort();
        assert_eq!(moved, [40, 41]);
        assert_eq!((homes.now_at(40), homes.now_at(41)), (2, 1));
        // A second resume finds nothing to bring back.
        moved.clear();
        homes.after_resume(288, &mut |id| moved.push(id));
        assert!(moved.is_empty());
        // Lines past what the controller has are never routed; numbers
        // past what is kept are not placed.
        assert_eq!(homes.place(5000, 3), 0);
        homes.leaving(1, 40, &mut |id| panic!("line {id} is past the 40 the controller has"));
    }

    #[test]
    fn an_early_interrupt_is_no_tick_and_a_late_one_counts_every_tick_passed() {
        // Ticks due every 100 steps, the next at 1000.
        assert_eq!(after_interrupt(1000, 950, 100), (0, 1000), "early: a sleeper's");
        assert_eq!(after_interrupt(1000, 1000, 100), (1, 1100), "on time");
        assert_eq!(after_interrupt(1000, 1001, 100), (1, 1100));
        assert_eq!(after_interrupt(1000, 1250, 100), (3, 1300), "late by two and a half");
    }

    #[test]
    fn a_bit_per_interrupt() {
        // The timer, 27: first register, bit 27.
        assert_eq!(bit(distributor::SET_ENABLE, 27), (0x100, 1 << 27));
        // 32 is the first of the second register; 33 its neighbour.
        assert_eq!(bit(distributor::SET_ENABLE, 32), (0x104, 1));
        assert_eq!(bit(distributor::SET_ENABLE, 33), (0x104, 2));
        // The serial port of QEMU's virt machine, 33; the last there can be.
        assert_eq!(bit(distributor::CLEAR_ENABLE, 1019), (0x180 + 31 * 4, 1 << 27));
        assert_eq!(bit(distributor::GROUP, 0), (0x080, 1));
    }

    #[test]
    fn a_byte_per_interrupt() {
        assert_eq!(byte(distributor::PRIORITY, 0), 0x400);
        assert_eq!(byte(distributor::PRIORITY, 27), 0x41B);
        assert_eq!(byte(distributor::TARGETS, 33), 0x821);
    }

    #[test]
    fn how_many_lines() {
        assert_eq!(lines(0), 32);
        // QEMU's virt machine: 288 = 32 private and software + 256 shared.
        assert_eq!(lines(8), 288);
        // Other bits of the register are about other things.
        assert_eq!(lines(0x0000_FC28), 288);
        // The field's largest value would be 1024; four are not interrupts.
        assert_eq!(lines(0x1F), 1020);
    }

    #[test]
    fn an_acknowledgement_is_an_interrupt_or_nothing() {
        assert_eq!(acknowledged(27, 2), Some(27));
        assert_eq!(acknowledged(27, 3), Some(27));
        // Version 2: an SGI from CPU 3 has the CPU above the number.
        assert_eq!(acknowledged(3 << 10 | 5, 2), Some(5));
        assert_eq!(acknowledged(1019, 2), Some(1019));
        for nothing in 1020..=1023 {
            assert_eq!(acknowledged(nothing, 2), None);
            assert_eq!(acknowledged(nothing, 3), None);
        }
        // Version 3 has numbers above 1023 (for interrupts sent as
        // messages); they are interrupts.
        assert_eq!(acknowledged(8192, 3), Some(8192));
    }

    #[test]
    fn kinds() {
        assert_eq!(kind(0), Kind::Software);
        assert_eq!(kind(15), Kind::Software);
        assert_eq!(kind(16), Kind::Private);
        assert_eq!(kind(27), Kind::Private);
        assert_eq!(kind(31), Kind::Private);
        assert_eq!(kind(32), Kind::Shared);
        assert_eq!(kind(FIRST_LPI - 1), Kind::Shared);
        assert_eq!(kind(FIRST_LPI), Kind::Lpi);
    }

    #[test]
    fn a_cpu_finds_its_redistributor() {
        // CPU 2 of a simple machine: MPIDR has bit 31 always set.
        let mpidr = 0x8000_0002;
        assert_eq!(affinity(mpidr), 2);
        assert!(is_redistributor_of(2 << 32 | 0x10, mpidr));
        assert!(!is_redistributor_of(1 << 32, mpidr));
        // A name with all four parts: 4.3.2.1.
        let mpidr = 0x04_8003_0201;
        assert_eq!(affinity(mpidr), 0x0403_0201);
        assert!(is_redistributor_of(0x0403_0201 << 32, mpidr));
        // The low half of TYPE is not part of the name.
        assert!(is_redistributor_of(0x0403_0201 << 32 | 0xFFFF_FFFF, mpidr));
    }

    #[test]
    fn a_starting_cpu_forgets_only_a_dump_request() {
        assert_eq!(CLEARED_AT_START & 1 << SOFTWARE_DUMP, 1 << SOFTWARE_DUMP);
        assert_eq!(CLEARED_AT_START & 1 << SOFTWARE_STOP, 0, "a stop must still reach a CPU that comes back");
        assert_eq!(CLEARED_AT_START & !(1 << SOFTWARE_DUMP), 0, "only the dump's");
        // Version 3's redistributor frame for SGIs and PPIs: ICPENDR0.
        assert_eq!(distributor::CLEAR_PENDING, 0x280);
    }

    #[test]
    fn one_cpu_interrupts_another() {
        // Version 2: CPUs 1 and 3, interrupt 0; CPU 0, interrupt 1.
        assert_eq!(software_v2(0b1010, SOFTWARE_RESCHEDULE), 0x000A_0000);
        assert_eq!(software_v2(1, SOFTWARE_STOP), 0x0001_0001);
        // Version 3: CPU 2 of a simple machine.
        assert_eq!(software_v3(0x8000_0002, SOFTWARE_RESCHEDULE), Some(1 << 2));
        assert_eq!(software_v3(0x8000_0002, SOFTWARE_STOP), Some(1 << 24 | 1 << 2));
        // A name with all four parts, 4.3.2.1: each in its own place.
        assert_eq!(software_v3(0x04_8003_0201, 0), Some(4 << 48 | 3 << 32 | 2 << 16 | 1 << 1));
        // The sixteenth CPU of a group can be named, the seventeenth not.
        assert_eq!(software_v3(15, 0), Some(1 << 15));
        assert_eq!(software_v3(16, 0), None);
    }

    #[test]
    fn the_interval_between_ticks() {
        // QEMU's counter: 62.5 MHz. 100 ticks a second.
        assert_eq!(tick_interval(62_500_000, 100), Some(625_000));
        // A Raspberry Pi 4's: 54 MHz.
        assert_eq!(tick_interval(54_000_000, 100), Some(540_000));
        assert_eq!(tick_interval(0, 100), None);
        assert_eq!(tick_interval(50, 100), None);
        assert_eq!(tick_interval(1000, 0), None);
    }

    #[test]
    fn the_next_deadline_does_not_drift_and_does_not_pile_up() {
        // On time: handled a little after the deadline.
        assert_eq!(next_deadline(1000, 1003, 100), (1100, 1));
        // Exactly on it.
        assert_eq!(next_deadline(1000, 1000, 100), (1100, 1));
        // Handled early (cannot happen, but must not go backwards).
        assert_eq!(next_deadline(1000, 990, 100), (1100, 1));
        // Late by three and a half intervals: three ticks were missed,
        // and the next is at the next multiple - not 350 from now.
        assert_eq!(next_deadline(1000, 1350, 100), (1400, 4));
        // Late by exactly one interval: that tick is due now, so the
        // next deadline is the one after.
        assert_eq!(next_deadline(1000, 1100, 100), (1200, 2));
    }

    #[test]
    fn counter_steps_as_time() {
        assert_eq!(milliseconds(62_500_000, 62_500_000), 1000);
        assert_eq!(milliseconds(6_250_000, 62_500_000), 100);
        assert_eq!(milliseconds(624_999, 62_500_000), 9);
        assert_eq!(milliseconds(5, 0), 0);
        // Days of uptime must not overflow on the way.
        assert_eq!(milliseconds(u64::MAX, 1000), u64::MAX);
    }

    #[test]
    fn where_an_interrupt_says_how_its_line_is_read() {
        // Sixteen interrupts to a register, two bits each, the higher
        // of the two meaning "edge".
        assert_eq!(trigger(0), (0xC00, 0b10));
        assert_eq!(trigger(15), (0xC00, 0b10 << 30));
        assert_eq!(trigger(16), (0xC04, 0b10));
        assert_eq!(trigger(79), (0xC00 + 4 * 4, 0b10 << 30)); // the last virtio place of QEMU's machine
        assert_eq!(trigger(48), (0xC0C, 0b10));
    }

    #[test]
    fn a_shared_interrupt_is_routed_by_the_cpus_name() {
        // MPIDR has other bits set (31 always; 30 on a one-CPU machine).
        assert_eq!(route(0x8000_0000), 0);
        assert_eq!(route(0x0000_0000_8000_0003), 3);
        assert_eq!(route(0x0000_0001_C000_0102), 0x0000_0001_0000_0102);
        assert_eq!(distributor::ROUTE + 8 * 79, 0x6278);
    }

    #[test]
    fn its_commands_are_encoded_as_the_specification_says() {
        // Words as GICv3's architecture lays them out (IHI 0069, 5.3).
        assert_eq!(its::map_device(0x0100, 0x4567_8900, 5), [0x0000_0100_0000_0008, 4, 0x8000_0000_4567_8900, 0]);
        assert_eq!(its::map_collection(0, 0x0808_0000), [0x09, 0, 0x8000_0000_0808_0000, 0]);
        assert_eq!(its::map_collection(3, its::target(false, 0x080A_0000, 2)), [0x09, 0, 0x8000_0000_0002_0003, 0]);
        assert_eq!(its::map_event(0x0300, 1, 8193, 0), [0x0000_0300_0000_000A, 0x0000_2001_0000_0001, 0, 0]);
        assert_eq!(its::invalidate(0x0300, 1), [0x0000_0300_0000_000C, 1, 0, 0]);
        assert_eq!(its::sync(0x0002_0000), [0x05, 0, 0x0002_0000, 0]);
        assert_eq!(its::invalidate_all(0), [0x0D, 0, 0, 0]);
        assert_eq!(lpi::COUNT, 8192);
        // An ITT address keeps only bits 8-51.
        assert_eq!(its::map_device(1, 0xFFF0_0000_1234_56FF, 1)[2], 0x8000_0000_1234_5600);
    }

    #[test]
    fn its_registers_are_read_and_made() {
        // QEMU's ITS: 8-byte ITT entries (field 7), 16 device bits (15), no PTA.
        let t = its::typer(0x0000_0000_0001_E070 | 1);
        assert_eq!(t, its::Type { itt_entry: 8, device_bits: 16, physical_target: false });
        assert!(its::typer(1 << 19).physical_target);
        // A device table register: kind 1, 8-byte entries.
        let baser = 1 << 56 | 7 << 48;
        assert_eq!(its::table_kind(baser), (its::TABLE_DEVICES, 8));
        let made = its::table(baser, 0x4000_0000, 128);
        assert_eq!(made >> 63, 1, "valid");
        assert_eq!(its::table_kind(made), (its::TABLE_DEVICES, 8), "kind and entry size kept");
        assert_eq!(made & 0xFF, 127);
        assert_eq!(made & 0x0000_FFFF_FFFF_F000, 0x4000_0000);
        assert_eq!(its::queue(0x5000_0000, 4) & 0xFF, 3);
        assert_eq!(lpi::properties(0x6000_0000) & 0x1F, 13, "14 ID bits");
        assert_eq!(lpi::pending(0x6001_2345) & 0x000F_FFFF_FFFF_0000, 0x6001_0000, "64 KiB aligned");
        assert!(is_lpi(FIRST_LPI) && !is_lpi(FIRST_LPI - 1));
    }
}
