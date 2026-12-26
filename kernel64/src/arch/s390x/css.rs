//! The channel subsystem (K172, k172-3): s390x's devices, found and
//! handed to drivers in user mode as every other machine's are (K75).
//!
//! Each subchannel with a device is asked what is behind it (Sense ID),
//! enabled in interruption subclass 3, and given a device line. Then it
//! is described to init (an `abi::MmioDeviceInfo` of version
//! `VERSION_CHANNEL`: its subchannel's id, its device number, the virtio
//! kind its control unit's model says) with a device handle, as a
//! virtio place in memory is on AArch64 and RISC-V.
//!
//! What the handle gives (device.rs, abi::device's CHANNEL_ calls) is the
//! least that keeps the instructions the kernel's - every one of them is
//! privileged - and the policy the driver's:
//!
//!   - CHANNEL_START: one channel command, with its data in a memory
//!     object of the driver's own. The kernel builds the command word
//!     and the operation-request block itself, from the object's frames,
//!     and starts it (`ssch`). The driver never gives the channel an
//!     address: it cannot point a command at memory not its own, chain a
//!     second command it did not check, or jump (`css::check_command`).
//!   - The device's line fires on each of the subchannel's I/O
//!     interruptions. The kernel takes the status (`tsch`, which a
//!     program cannot do) in the handler; the end of a started command is
//!     kept for CHANNEL_STATUS, anything else (virtio-ccw's queue
//!     notifications) only counted.
//!   - CHANNEL_NOTIFY: virtio-ccw's notification (DIAG 0x500), for this
//!     subchannel only.
//!
//! What virtio-ccw's commands mean - revisions, features, queues,
//! indicators - is the driver's (virtio::ccw): the kernel knows one,
//! the reset it gives when a driver ends (`reset`, as the status
//! register's 0 is on virtio-mmio, virtio-reset-1).
//!
//! Every CPU takes I/O interruptions (k172-5): an I/O interruption is
//! floating - pending for the whole machine, taken by the first CPU that
//! lets its subclass in (control register 6) and its PSW's I/O bit. The
//! subclass is let in on each CPU once `find` is done (`io_here`, on the
//! others from an emergency signal, and as a CPU starts or is started
//! again). The handler is any CPU's: the table is locked, and the status
//! is taken (`tsch`) by the one CPU the interruption went to.
//!
//! What this does not protect against: virtio's queues hold physical
//! addresses the driver writes, and the device reads and writes them,
//! as on every machine without an IOMMU here (mmio_devices.rs says the
//! same).

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::arch::asm;
use core::sync::atomic::{AtomicU64, Ordering};

use abi::{Error, MmioDeviceInfo};
use kernel64::cap::Rights;
use kernel64::s390x::css::{self, SenseId, Status, IRB_SIZE, ORB_SIZE, SCHIB_SIZE};
use kernel64::s390x::cr6;
use kernel64::smp::{CpuSet, MAX_CPUS};

use crate::device::{Bus, Device};
use crate::interrupts::InterruptLine;
use crate::irqlock::IrqLock;
use crate::memory_object::MemoryObject;

/// The most subchannels looked at: QEMU numbers them from 0, one per
/// device.
const SUBCHANNELS_MAX: usize = 64;

/// The most I/O interruptions a subchannel ends a command with before
/// the kernel stops waiting, polling (`run_polled`): many more than one
/// command needs.
const POLLS_MAX: u64 = 50_000_000;

#[repr(C, align(8))]
#[derive(Clone, Copy)]
struct Word([u8; css::CCW_SIZE]);

/// Each subchannel's command word, where the channel reads it: in the
/// image, so below 2 GiB, as a format-1 ORB's address must be.
static mut WORDS: [Word; SUBCHANNELS_MAX] = [Word([0; css::CCW_SIZE]); SUBCHANNELS_MAX];

#[repr(C, align(8))]
struct SenseData([u8; 32]);

/// Sense ID's answer, during `find` (one subchannel at a time).
static mut SENSE: SenseData = SenseData([0; 32]);

#[repr(C, align(4))]
struct Block<const N: usize>([u8; N]);

/// A subchannel found, with a device.
struct Slot {
    id: u32,
    line: &'static InterruptLine,
    /// A command of a driver's under way: its memory object, held until
    /// its end is asked for (CHANNEL_STATUS) or the next command starts
    /// - never freed in the interrupt handler.
    running: bool,
    held: Option<Arc<MemoryObject>>,
    /// The kernel's own command under way (`reset`): its end is not the
    /// driver's.
    kernel: bool,
    /// The last driver command's end, not yet asked for.
    done: Option<u64>,
}

static TABLE: IrqLock<[Option<Slot>; SUBCHANNELS_MAX]> = IrqLock::new([const { None }; SUBCHANNELS_MAX]);

/// I/O interruptions taken for subchannels, and those no command's end
/// (virtio-ccw's queue notifications, mostly).
static INTERRUPTS: AtomicU64 = AtomicU64::new(0);
static UNSOLICITED: AtomicU64 = AtomicU64::new(0);

pub fn interrupts_taken() -> u64 {
    INTERRUPTS.load(Ordering::Relaxed)
}

/// The I/O interruption subclasses every CPU lets in: none until `find`
/// is done, then `css::SUBCLASS`'s (k172-5).
static IO_WANTED: AtomicU64 = AtomicU64::new(0);
/// What each CPU last loaded of them, `IO_SET` added so that a CPU that
/// has loaded none (0) is told from one that has loaded "none wanted".
static IO_LOADED: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
const IO_SET: u64 = 1;
/// I/O interruptions taken, by CPU.
static IO_BY_CPU: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

/// Lets this CPU take the I/O interruptions every CPU takes (control
/// register 6). On each CPU: as `find` ends (the boot CPU), from an
/// emergency signal (the others, then), as a CPU starts and as it is
/// started again (smp.rs). Interrupts off, or as good as: an
/// interruption handler's, or a CPU's start.
pub fn io_here() {
    let wanted = IO_WANTED.load(Ordering::Acquire);
    let cpu = super::cpu();
    if IO_LOADED[cpu].load(Ordering::Relaxed) == wanted | IO_SET {
        return;
    }
    super::control6_put(cr6::with_subclasses(super::control6(), wanted));
    IO_LOADED[cpu].store(wanted | IO_SET, Ordering::Release);
}

/// Forgets what CPU `cpu` loaded: it was stopped (K256), and its start
/// again reset its control registers.
pub fn io_forget(cpu: usize) {
    IO_LOADED[cpu].store(0, Ordering::Release);
}

/// Lets subclass `css::SUBCLASS` in on every running CPU: here, and on
/// the others by an emergency signal (`smp::poke`, whose handler calls
/// `io_here`). How many CPUs have it within a second.
fn io_everywhere() -> usize {
    IO_WANTED.store(cr6::subclass(u32::from(css::SUBCLASS)), Ordering::Release);
    io_here();
    let wanted = IO_WANTED.load(Ordering::Relaxed) | IO_SET;
    let running = super::smp::running();
    super::smp::poke(CpuSet::ALL);
    let have = || (0..running).filter(|&cpu| IO_LOADED[cpu].load(Ordering::Acquire) == wanted).count();
    let start = super::timer::counter();
    while have() < running && super::timer::milliseconds_since(start) < 1000 {
        core::hint::spin_loop();
    }
    have()
}

macro_rules! subchannel_instruction {
    ($(#[$doc:meta])* $name:ident, $opcode:literal) => {
        $(#[$doc])*
        ///
        /// # Safety
        /// `block` is the kernel's address of the instruction's block,
        /// aligned, as big as the instruction reads or stores.
        unsafe fn $name(id: u32, block: u64) -> u64 {
            let cc: u64;
            // SAFETY: the caller's promise; general register 1 is the
            // subchannel's id, as the instruction takes it.
            unsafe {
                asm!(
                    concat!(".insn s, ", $opcode, ", 0({block})"),
                    "ipm {cc}",
                    "srlg {cc}, {cc}, 28",
                    block = in(reg_addr) block,
                    cc = out(reg) cc,
                    in("r1") u64::from(id),
                    options(nostack),
                )
            };
            cc & 3
        }
    };
}

subchannel_instruction!(
    /// Store subchannel: its information block (52 bytes). 0 stored, 3
    /// no such subchannel.
    stsch, "0xb2340000"
);
subchannel_instruction!(
    /// Modify subchannel, from an information block. 0 done, 1 status
    /// pending, 2 busy, 3 not operational.
    msch, "0xb2320000"
);
subchannel_instruction!(
    /// Start subchannel, with an operation-request block. 0 started, 1
    /// status pending, 2 busy, 3 not operational.
    ssch, "0xb2330000"
);
subchannel_instruction!(
    /// Test subchannel: its interruption-response block (96 bytes),
    /// clearing the status pending. 0 stored, 1 none pending, 3 not
    /// operational.
    tsch, "0xb2350000"
);

/// A command word's real address: in the image.
fn word_address(index: usize) -> u32 {
    // SAFETY: only the address is taken.
    let virt = unsafe { (&raw const WORDS[index]) as u64 };
    super::mmu::kernel_physical(virt) as u32
}

/// Writes subchannel `index`'s command word and starts it, `parameter`
/// in the ORB. The condition code.
fn start(id: u32, index: usize, word: [u8; css::CCW_SIZE]) -> u64 {
    // SAFETY: the word is this subchannel's, and no command of it runs
    // (the caller's table says so): the channel is not reading it.
    unsafe { (&raw mut WORDS[index]).write_volatile(Word(word)) };
    let orb = Block::<ORB_SIZE>(css::orb(index as u32, word_address(index)));
    // Every store before the channel reads.
    // SAFETY: a serialization only.
    unsafe { asm!("bcr 15, 0", options(nostack, preserves_flags)) };
    // SAFETY: the ORB, on this stack, aligned, read by `ssch` only.
    unsafe { ssch(id, &raw const orb.0 as u64) }
}

/// Runs one command of the kernel's on subchannel `id` (its interruption
/// subclass masked: during `find`), waiting for its end by `tsch`. Its
/// status, or None if it did not start or end.
fn run_polled(id: u32, index: usize, word: [u8; css::CCW_SIZE]) -> Option<Status> {
    if start(id, index, word) != 0 {
        return None;
    }
    let mut irb = Block::<IRB_SIZE>([0; IRB_SIZE]);
    for _ in 0..POLLS_MAX {
        // SAFETY: the IRB on this stack, aligned, 96 bytes.
        match unsafe { tsch(id, &raw mut irb.0 as u64) } {
            0 => {
                let status = Status::read(&irb.0);
                if status.ends_start() {
                    return Some(status);
                }
            }
            1 => core::hint::spin_loop(),
            _ => return None,
        }
    }
    None
}

/// A subchannel with a device behind it, as found.
#[derive(Clone, Copy, Debug)]
pub struct Found {
    pub id: u32,
    pub device: u16,
    pub sense: SenseId,
}

/// Looks at every subchannel: each with a device is enabled (in
/// interruption subclass 3, masked until `find` is done), asked what it
/// is, and given a device line. Then subclass 3 is let in.
pub fn find() -> Vec<Found> {
    let mut found = Vec::new();
    for number in 0..SUBCHANNELS_MAX as u16 {
        let id = css::subchannel_id(number);
        let mut block = Block::<SCHIB_SIZE>([0; SCHIB_SIZE]);
        // SAFETY: the block on this stack, aligned, 52 bytes.
        if unsafe { stsch(id, &raw mut block.0 as u64) } != 0 {
            break; // past the last subchannel
        }
        let schib = css::Schib::read(&block.0);
        if !schib.has_device() {
            continue;
        }
        let index = found.len();
        css::schib_set(&mut block.0, true, css::SUBCLASS, index as u32);
        // SAFETY: as for stsch.
        let cc = unsafe { msch(id, &raw const block.0 as u64) };
        // SAFETY: as for stsch.
        let enabled = cc == 0 && unsafe { stsch(id, &raw mut block.0 as u64) } == 0 && css::Schib::read(&block.0).enabled();
        if !enabled {
            kprintln!("[css] subchannel {number:#06x} (device {:#06x}) would not be enabled (condition code {cc})", schib.device);
            continue;
        }
        // SENSE is only used here, one subchannel at a time.
        let sense_address = super::mmu::kernel_physical(&raw const SENSE as u64) as u32;
        let status = run_polled(id, index, css::ccw(css::command::SENSE_ID, css::flags::SLI, 32, sense_address));
        // SAFETY: the channel is done with it (the status says the command ended).
        let answer = unsafe { (&raw const SENSE.0).read_volatile() };
        let sense = match status.map(|status| (status, SenseId::read(&answer))) {
            Some((status, Some(sense))) if status.device & css::device_status::UNIT_CHECK == 0 => sense,
            _ => {
                kprintln!("[css] subchannel {number:#06x} (device {:#06x}): no answer to Sense ID", schib.device);
                continue;
            }
        };
        let Some((_, line)) = crate::interrupts::allocate_device_line() else {
            kprintln!("[css] subchannel {number:#06x}: no device line left");
            break;
        };
        TABLE.lock()[index] = Some(Slot { id, line, running: false, held: None, kernel: false, done: None });
        let kind = match sense.virtio() {
            Some(kind) => alloc::format!("virtio kind {kind}"),
            None => alloc::format!("control unit {:#06x} model {:#04x}", sense.unit_type, sense.unit_model),
        };
        kprintln!("[css] subchannel {number:#06x}: device 0.0.{:04x}, {kind}", schib.device);
        found.push(Found { id, device: schib.device, sense });
    }
    let cpus = io_everywhere();
    kprintln!(
        "[css] {} subchannel(s) with a device, each enabled in interruption subclass {}, let in on {cpus} of {} CPU(s)",
        found.len(),
        css::SUBCLASS,
        super::smp::running()
    );
    found
}

/// k172-5's check that the I/O interruptions are every CPU's: with this
/// CPU's interruptions masked (its PSW), a command of the kernel's is
/// started on the first subchannel found - Sense ID, which a device
/// answers at any time - and its end must be taken by another CPU,
/// within a second. Wherever another CPU runs and a subchannel was
/// found; before any driver has its device.
pub fn selftest_io_on_other_cpus(found: &[Found]) {
    let running = super::smp::running();
    let Some(first) = found.first() else { return };
    if running < 2 {
        return;
    }
    let were_enabled = super::disable_interrupts();
    let me = super::cpu();
    let before: [u64; MAX_CPUS] = core::array::from_fn(|cpu| IO_BY_CPU[cpu].load(Ordering::Relaxed));
    let started = {
        let mut table = TABLE.lock();
        let index = index_of(&table, first.id).expect("the subchannel found is in the table");
        let slot = table[index].as_mut().expect("its slot");
        assert!(!slot.running && !slot.kernel, "a command under way on subchannel {:#x} before the check", first.id);
        let sense_address = super::mmu::kernel_physical(&raw const SENSE as u64) as u32;
        let cc = start(first.id, index, css::ccw(css::command::SENSE_ID, css::flags::SLI, 32, sense_address));
        slot.kernel = cc == 0;
        cc == 0
    };
    assert!(started, "Sense ID would not start on subchannel {:#x}", first.id);
    let pending = || {
        let table = TABLE.lock();
        index_of(&table, first.id).and_then(|index| table[index].as_ref()).is_some_and(|slot| slot.kernel)
    };
    let start_time = super::timer::counter();
    while pending() && super::timer::milliseconds_since(start_time) < 1000 {
        core::hint::spin_loop();
    }
    let late = pending();
    let took: alloc::vec::Vec<usize> =
        (0..running).filter(|&cpu| IO_BY_CPU[cpu].load(Ordering::Relaxed) != before[cpu]).collect();
    super::restore_interrupts(were_enabled);
    assert!(!late, "with CPU {me}'s interruptions masked, no other CPU took subchannel {:#x}'s I/O interruption within a second", first.id);
    assert!(!took.contains(&me), "CPU {me} took an I/O interruption with its interruptions masked");
    assert!(!took.is_empty(), "the command ended, but no CPU counted its interruption");
    kprintln!(
        "[selftest] I/O interruptions on every CPU: with CPU {me}'s masked, subchannel {:#x}'s was taken by CPU {}",
        first.id,
        took[0]
    );
}

/// Every device found, as handed to init: virtio devices only (no
/// driver here knows any other), each described as a virtio place in
/// memory is, with a device handle.
pub fn hand_out(found: &[Found]) -> Vec<(MmioDeviceInfo, Arc<Device>)> {
    found
        .iter()
        .filter_map(|device| {
            let kind = device.sense.virtio()?;
            let info = MmioDeviceInfo {
                device: kind,
                version: MmioDeviceInfo::VERSION_CHANNEL,
                registers: u64::from(device.id),
                registers_size: u32::from(device.device),
                dma_physical: 0,
                dma_size: 0,
                interrupt: true,
            };
            Some((info, Arc::new(Device::new(Bus::Subchannel { id: device.id }, true))))
        })
        .collect()
}

/// Which slot is subchannel `id`'s.
fn index_of(table: &[Option<Slot>; SUBCHANNELS_MAX], id: u32) -> Option<usize> {
    table.iter().position(|slot| slot.as_ref().is_some_and(|slot| slot.id == id))
}

/// The I/O interruption for subchannel `id`: its status taken, a
/// started command's end kept, the device's line fired.
pub fn interrupt(id: u32) {
    INTERRUPTS.fetch_add(1, Ordering::Relaxed);
    IO_BY_CPU[super::cpu()].fetch_add(1, Ordering::Relaxed);
    let mut irb = Block::<IRB_SIZE>([0; IRB_SIZE]);
    // SAFETY: the IRB on this stack, aligned, 96 bytes.
    if unsafe { tsch(id, &raw mut irb.0 as u64) } != 0 {
        return; // taken already (by `run_polled`), or gone
    }
    let status = Status::read(&irb.0);
    let line = {
        let mut table = TABLE.lock();
        let Some(slot) = index_of(&table, id).and_then(|index| table[index].as_mut()) else { return };
        if status.ends_start() && slot.kernel {
            slot.kernel = false;
            return; // the kernel's reset: nothing for a driver
        }
        if status.ends_start() && slot.running {
            slot.running = false;
            slot.done = Some(status.answer());
        } else {
            UNSOLICITED.fetch_add(1, Ordering::Relaxed);
        }
        slot.line
    };
    line.fire();
}

/// abi::device::INTERRUPT: the subchannel's line.
pub fn line(id: u32, kind: u64, index: u16) -> Result<&'static InterruptLine, Error> {
    if kind != abi::device::WIRED {
        return Err(Error::InvalidArgument);
    }
    if index != 0 {
        return Err(Error::NotFound);
    }
    let table = TABLE.lock();
    let slot = index_of(&table, id).and_then(|index| table[index].as_ref()).ok_or(Error::NotFound)?;
    Ok(slot.line)
}

/// abi::device::CHANNEL_START: `word` is `channel_start(command, flags,
/// count, offset)`, its data in `memory` (which the caller holds with
/// `rights`).
pub fn channel_start(id: u32, memory: Arc<MemoryObject>, rights: Rights, word: u64) -> Result<u64, Error> {
    let (command, flag_bits, count, offset) = abi::device::channel_start_of(word);
    let stores = css::check_command(command, flag_bits, count).map_err(|_| Error::InvalidArgument)?;
    let needed = if stores { abi::rights::WRITE } else { abi::rights::READ };
    if !rights.contains(Rights(needed)) {
        return Err(Error::AccessDenied);
    }
    // Plain memory of its own, whose frames stay put while held.
    if memory.pager().is_some() || !memory.owned() {
        return Err(Error::InvalidArgument);
    }
    let frames: Vec<u64> = memory.frames().iter().map(|frame| frame.as_u64()).collect();
    let data = css::data_address(&frames, kernel64::memory::addr::PAGE_SIZE, offset, count).ok_or(Error::InvalidArgument)?;
    let word = css::ccw(command, flag_bits, count, data);

    let mut table = TABLE.lock();
    let index = index_of(&table, id).ok_or(Error::NotFound)?;
    let slot = table[index].as_mut().ok_or(Error::NotFound)?;
    if slot.running || slot.kernel {
        return Err(Error::QueueFull);
    }
    // The last command's memory, let go of now - outside the lock below.
    let old = slot.held.take();
    slot.done = None;
    let cc = start(id, index, word);
    let answer = match cc {
        0 => {
            slot.running = true;
            slot.held = Some(memory);
            Ok(0)
        }
        // Status pending (no interrupt taken for it yet) or busy: again.
        1 | 2 => Err(Error::QueueFull),
        _ => Err(Error::NotFound),
    };
    drop(table);
    drop(old);
    answer
}

/// abi::device::CHANNEL_STATUS.
pub fn channel_status(id: u32) -> Result<u64, Error> {
    let mut table = TABLE.lock();
    let index = index_of(&table, id).ok_or(Error::NotFound)?;
    let slot = table[index].as_mut().ok_or(Error::NotFound)?;
    let done = slot.done.take().ok_or(Error::NotFound)?;
    let held = slot.held.take();
    drop(table);
    drop(held);
    Ok(done)
}

/// abi::device::CHANNEL_NOTIFY: DIAG 0x500's notification, queue
/// `queue` of subchannel `id`.
pub fn channel_notify(id: u32, queue: u64) -> Result<u64, Error> {
    if queue > u64::from(u16::MAX) {
        return Err(Error::InvalidArgument);
    }
    let cookie: u64;
    // SAFETY: DIAG 0x500 (`diag %r2,%r4,0x500`): the function in r1, the
    // subchannel's id in r2, the queue in r3, the cookie in r4; the
    // answer in r2. It is privileged, and reaches the hypervisor only.
    unsafe {
        asm!(
            ".long 0x83240500",
            in("r1") css::DIAG_VIRTIO_NOTIFY,
            inout("r2") u64::from(id) => cookie,
            in("r3") queue,
            in("r4") 0u64,
            options(nostack),
        )
    };
    Ok(cookie)
}

/// The device's driver has ended (its last bus-master handle closed,
/// device.rs): the device is reset - virtio-ccw's VDEV_RESET - so that it
/// forgets its queues and reads and writes memory no more. Started
/// here; its end, in the handler, is nobody's. A driver's command still
/// running is left to end first: the reset is then not given (the next
/// driver resets the device itself).
pub fn reset(id: u32) {
    let mut table = TABLE.lock();
    let Some(index) = index_of(&table, id) else { return };
    let Some(slot) = table[index].as_mut() else { return };
    if slot.running || slot.kernel {
        return;
    }
    let old = slot.held.take();
    slot.done = None;
    // VDEV_RESET moves no data: one byte named, as a driver's own reset
    // names (virtio::ccw), the command word's own first.
    if start(id, index, css::ccw(css::command::VIRTIO_RESET, css::flags::SLI, 1, word_address(index))) == 0 {
        slot.kernel = true;
    }
    drop(table);
    drop(old);
}
