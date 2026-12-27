//! The network card the kernel keeps for debugging (TheTaaJ K225): with
//! `netdebug=OURS,HOST[:PORT]` on the command line, one network card is
//! the kernel's own - never handed to init, so the network service uses
//! another card or none - and every piece of the log goes to the host
//! as a UDP datagram, as well as to the serial port. Polled, never an
//! interrupt: it works with interrupts off and with every service dead,
//! which is when it is wanted. Also while stopping: the last words go
//! out the same way (`last_words`).
//!
//! The cards (k225-netdebug-1 and k225-rest-1 added all but the first),
//! the first found in this order of kinds, then bus order:
//! - an Intel gigabit card of the `e1000` crate's: 82540EM, 82545EM,
//!   82543GC, and the 82574L (QEMU's `e1000e`);
//! - Intel's I219, the PCH's Ethernet (`e1000::pch`, k225-rest-1): the
//!   I219's own start - the ME's semaphore, the PHY out of ULP, the MAC
//!   from the NVM - then the 82574L's rings;
//! - Realtek's RTL8111/8168 (`rtl8168` crate, k225-rest-1), registers
//!   in BAR 2; only the revisions that crate drives;
//! - a Realtek RTL8139 (`rtl8139.rs`);
//! - a virtio network card on PCI (`vnet.rs`), modern (its registers in
//!   memory, as on QEMU's AArch64 and any machine's virtio 1.x) or
//!   legacy (I/O ports, a PC's only);
//! - a virtio network card in one of the device tree's virtio-mmio
//!   places (`vnet.rs`, k225-rest-1), on AArch64's and RISC-V's `virt`,
//!   either register interface (version 1, legacy; 2, modern).
//! The real cards first: a machine with a real card and a virtual one
//! keeps the real one for debugging and leaves the virtual one to init,
//! and the tests give QEMU an e1000 for the kernel and a virtio card for
//! init. A PCI card before a virtio-mmio one, for the same reason (the
//! tests' init has its card in a place).
//!
//! The boot's first lines (k225-netdebug-1): everything said before the
//! card is up - from the kernel's first line - is kept in `EARLY`, a
//! fixed ring needing no allocator (`kernel64::netdebug::early`), and
//! given to the link as the card starts: it goes to the host first,
//! each line marked `[late] `, before what was said later.
//!
//! The protocol is `kernel64::netdebug`'s, host-tested; this is the card,
//! the locks and when.
//!
//! The gdb stub uses it too, in a kernel built with `gdb-stub`
//! (`gdb_byte`, `gdb_send`; netdebug-2): gdb's packets come to port
//! 6667, and `tools/netdebug.py --gdb PORT` gives gdb a TCP port for them.
//!
//! On AArch64 too (netdebug-aarch64-1): the same cards on the PCI Express
//! bus the device tree describes, their BARs placed by the kernel as a
//! driver's are, and only where the bus is cache-coherent (the tree's
//! "dma-coherent"): the rings are ordinary cached memory, which a card
//! on a bus that does not snoop the caches would read stale. A
//! virtio-mmio place likewise, by its own word in the tree. Its gdb stub
//! since k225-rest-1 (arch/aarch64/gdb.rs), over the card only.
//!
//! On RISC-V too (k225-rest-1): the same, the rule the other way round
//! (k225-rest-2, `netdebug::sees_caches`) - RISC-V's devices see the
//! caches unless the tree says "dma-noncoherent", as the kernel's own
//! DMA assumes (`arch::dma_sync` is a fence), and QEMU's `virt` writes
//! neither word on its virtio places.
//!
//! A PCI card refused, or whose start failed, leaves the way open to a
//! virtio-mmio one (k225-rest-2). One whose start failed is given back
//! whole (`Claim`): to init, its pages freed.
//!
//! Not yet: a real PC's I219 or RTL8168 (neither is in QEMU), Realtek's
//! revisions that need a PHY firmware, a gdb stub on RISC-V.

mod rtl8139;
mod vnet;

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use kernel64::memory::addr::{phys_to_virt, PAGE_SIZE};
use kernel64::netdebug::early::Boot;
use kernel64::netdebug::{self, Link};
use kernel64::pci::{Bar, Device};

use crate::irqlock::IrqLock;

/// A card, as netcons uses it: frames in, frames out, polled.
trait Wire {
    /// Each frame the card has received, to `pass`, and its buffer
    /// given back to the card.
    fn receive(&mut self, pass: &mut dyn FnMut(&[u8]));
    /// A frame to send; false if the card has no room for it now.
    fn send(&mut self, frame: &[u8]) -> bool;
    /// Whether the card has no room for another frame now.
    fn transmit_full(&mut self) -> bool;
}

/// An Intel card's registers, mapped by the kernel.
struct Registers {
    base: *mut u8,
    size: usize,
}

impl e1000::Bus for Registers {
    fn read(&mut self, register: usize) -> u32 {
        assert!(register + 4 <= self.size);
        // SAFETY: inside BAR 0's mapping (checked above), uncached, a
        // 32-bit register at a multiple of four.
        u32::from_le(unsafe { self.base.add(register).cast::<u32>().read_volatile() })
    }

    fn write(&mut self, register: usize, value: u32) {
        assert!(register + 4 <= self.size);
        // SAFETY: as for `read`.
        unsafe { self.base.add(register).cast::<u32>().write_volatile(value.to_le()) }
    }

    /// No sleeping here (interrupts may be off): a short spin.
    fn pause(&mut self) {
        spin(1_000_000);
    }

    /// The counter's time, which goes on with interrupts off, in ticks
    /// of 10 ms (the crate's).
    fn ticks(&mut self) -> u64 {
        crate::clock::monotonic() / 10_000_000
    }
}

impl Wire for e1000::Card<Registers> {
    fn receive(&mut self, pass: &mut dyn FnMut(&[u8])) {
        e1000::Card::receive(self, |frame, _| {
            if let Some(frame) = frame {
                pass(frame);
            }
        });
    }

    fn send(&mut self, frame: &[u8]) -> bool {
        e1000::Card::send(self, frame)
    }

    fn transmit_full(&mut self) -> bool {
        e1000::Card::transmit_full(self)
    }
}

/// An RTL8111/8168's registers (BAR 2), mapped by the kernel; 8, 16
/// and 32 bits wide.
struct Realtek {
    base: *mut u8,
    size: usize,
}

impl Realtek {
    fn at<T>(&self, register: usize) -> *mut T {
        assert!(register + core::mem::size_of::<T>() <= self.size);
        // SAFETY: inside the BAR's mapping (checked above).
        unsafe { self.base.add(register).cast::<T>() }
    }
}

// SAFETY (each access): inside the mapping (`at` checks), uncached, at a
// multiple of its width - the crate's registers are.
impl rtl8168::Bus for Realtek {
    fn read8(&mut self, register: usize) -> u8 {
        // SAFETY: inside the mapping (`at` checks), uncached, at a multiple of its width.
        unsafe { self.at::<u8>(register).read_volatile() }
    }
    fn read16(&mut self, register: usize) -> u16 {
        // SAFETY: inside the mapping (`at` checks), uncached, at a multiple of its width.
        u16::from_le(unsafe { self.at::<u16>(register).read_volatile() })
    }
    fn read32(&mut self, register: usize) -> u32 {
        // SAFETY: inside the mapping (`at` checks), uncached, at a multiple of its width.
        u32::from_le(unsafe { self.at::<u32>(register).read_volatile() })
    }
    fn write8(&mut self, register: usize, value: u8) {
        // SAFETY: inside the mapping (`at` checks), uncached, at a multiple of its width.
        unsafe { self.at::<u8>(register).write_volatile(value) }
    }
    fn write16(&mut self, register: usize, value: u16) {
        // SAFETY: inside the mapping (`at` checks), uncached, at a multiple of its width.
        unsafe { self.at::<u16>(register).write_volatile(value.to_le()) }
    }
    fn write32(&mut self, register: usize, value: u32) {
        // SAFETY: inside the mapping (`at` checks), uncached, at a multiple of its width.
        unsafe { self.at::<u32>(register).write_volatile(value.to_le()) }
    }
    /// No sleeping here (interrupts may be off): a short spin.
    fn pause(&mut self) {
        spin(1_000_000);
    }
    /// Ticks of 10 ms, from the counter (goes on with interrupts off).
    fn ticks(&mut self) -> u64 {
        crate::clock::monotonic() / 10_000_000
    }
}

impl Wire for rtl8168::Card<Realtek> {
    fn receive(&mut self, pass: &mut dyn FnMut(&[u8])) {
        rtl8168::Card::receive(self, |frame| {
            if let Some(frame) = frame {
                pass(frame);
            }
        });
    }

    fn send(&mut self, frame: &[u8]) -> bool {
        rtl8168::Card::send(self, frame)
    }

    fn transmit_full(&mut self) -> bool {
        rtl8168::Card::transmit_full(self)
    }
}

/// Waits `nanoseconds`, spinning: no sleeping here.
fn spin(nanoseconds: u64) {
    let until = crate::clock::monotonic() + nanoseconds;
    while crate::clock::monotonic() < until {
        core::hint::spin_loop();
    }
}

/// A PCI card being started (k225-rest-2): kept from init, and the
/// pages it was given. If the start fails - this is dropped without
/// `keep` - all of it goes back: the card's bus mastering off, the
/// pages out of its IOMMU domain and freed, the card handed to init as
/// if never kept. Before, a card whose start failed stayed the kernel's,
/// its pages lost, and init's driver could not have it.
struct Claim<'a> {
    device: &'a Device,
    /// (physical address, pages) of each `dma`: each given to the IOMMU
    /// (if there is one), whether or not its mapping succeeded.
    pages: Vec<(u64, usize)>,
    kept: bool,
}

impl<'a> Claim<'a> {
    /// The card kept from init: its BARs as the CPU reaches them.
    fn new(device: &'a Device) -> (Claim<'a>, [Option<Bar>; 6]) {
        let bars = crate::devices::keep(device);
        (Claim { device, pages: Vec::new(), kept: false }, bars)
    }

    /// Memory for the card's rings and buffers: `bytes`, whole pages side
    /// by side, zeroed, reachable by the card through the IOMMU if there
    /// is one (at the same address: the card is given physical
    /// addresses). Where it is mapped here, and its physical address.
    fn dma(&mut self, bytes: usize) -> Result<(*mut u8, u64), &'static str> {
        let (base, physical, pages) = pages_for(bytes)?;
        // Through the IOMMU, if there is one: the card reaches these
        // pages and nothing else (no unit: true, untranslated). Counted
        // as given before `map_own` is asked (k225-rest-2's second
        // review): a mapping that failed part way is still taken out of
        // the card's tables by `drop`, whole, before the pages are freed.
        self.pages.push((physical, pages));
        let address = self.device.address;
        // Refused, or Stuck (its unit did not confirm): not used
        // (k221-rest-2's `Own`, as its netcons had it).
        if !crate::iommu::attach(address) || matches!(crate::iommu::map_own(address, physical, pages as u64), crate::iommu::Own::Refused | crate::iommu::Own::Stuck) {
            return Err("the IOMMU gave the card no room");
        }
        Ok((base, physical))
    }

    /// The card started: kept for good.
    fn keep(mut self) {
        self.kept = true;
    }
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        if self.kept {
            return;
        }
        // The card first: it reaches nothing from here on.
        crate::devices::release(self.device);
        for &(physical, pages) in &self.pages {
            // Its translations dropped, all of the range given to
            // `map_own` (none: nothing), and its writes drained - and
            // the pages freed only if its unit confirmed it (k221-rest-2's
            // third review: else the card may still reach them, and they
            // are never freed).
            if crate::iommu::unmap(self.device.address, physical, pages as u64) {
                free_pages(physical, pages);
            } else {
                kprintln!("[netdebug] {}: its IOMMU did not confirm the rings' unmapping - {pages} pages kept, never freed", self.device.address);
            }
        }
    }
}

/// Gives back `pages_for`'s pages.
fn free_pages(physical: u64, pages: usize) {
    crate::mm::with_frames(|frames| {
        for n in 0..pages as u64 {
            frames.free(kernel64::memory::addr::PhysAddr::new(physical + n * PAGE_SIZE));
        }
    });
}

/// `bytes` of zeroed pages side by side: where mapped, where in memory,
/// how many pages. For a virtio-mmio card as they are - `virt`'s IOMMU
/// translates PCI functions only - and for `dma` through it.
fn pages_for(bytes: usize) -> Result<(*mut u8, u64, usize), &'static str> {
    let pages = bytes.div_ceil(PAGE_SIZE as usize);
    let physical = crate::mm::with_frames(|frames| frames.allocate_contiguous(pages)).ok_or("no pages side by side for the card's rings")?;
    let base = phys_to_virt(physical).as_mut_ptr::<u8>();
    // SAFETY: just allocated, ours, `pages` pages long.
    unsafe { base.write_bytes(0, pages * PAGE_SIZE as usize) };
    Ok((base, physical.as_u64(), pages))
}

/// A memory BAR, mapped uncached: where, and how long. None too for a
/// BAR past this machine's addresses (platform-dev-1's `try_map_mmio`:
/// a BAR the kernel does not believe is never mapped).
fn mapped(bar: Option<Bar>) -> Option<(*mut u8, usize)> {
    match bar {
        Some(Bar::Memory { base, size, .. }) if base != 0 && size != 0 => Some((crate::mm::try_map_mmio(base, size)? as *mut u8, size as usize)),
        _ => None,
    }
}

/// An 82574L made ready as an I219 is by the end of `pch::start` - out
/// of reset, interrupts masked, the address from RAL0/RAH0, the link set
/// up, no multicast - then given the I219's rings (`pch::rings`): the part
/// of an I219's start QEMU can run (netdebug-i219-rings, a test kernel's).
#[cfg(feature = "netdebug-i219-rings")]
fn i219_rings(mut bus: Registers, dma: e1000::Dma) -> Result<e1000::Card<Registers>, &'static str> {
    use e1000::{reg, Bus};
    let control = bus.read(reg::CTRL);
    bus.write(reg::CTRL, control | reg::CTRL_RST);
    let deadline = bus.ticks() + e1000::RESET_WAIT;
    while bus.read(reg::CTRL) & reg::CTRL_RST != 0 {
        if bus.ticks() >= deadline {
            return Err("the card did not come out of its reset");
        }
        bus.pause();
    }
    bus.write(reg::IMC, u32::MAX);
    let _ = bus.read(reg::ICR);
    let (low, high) = (bus.read(reg::RAL0).to_le_bytes(), bus.read(reg::RAH0).to_le_bytes());
    let address = [low[0], low[1], low[2], low[3], high[0], high[1]];
    let control = bus.read(reg::CTRL);
    bus.write(reg::CTRL, (control & !(reg::CTRL_LRST | reg::CTRL_PHY_RST)) | reg::CTRL_SLU | reg::CTRL_ASDE);
    for word in 0..reg::MTA_WORDS {
        bus.write(reg::MTA + 4 * word, 0);
    }
    e1000::pch::rings(bus, dma, address)
}

/// The kinds of PCI card, in the order they are preferred (a
/// virtio-mmio card comes after them all).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Intel,
    I219,
    RealtekGigabit,
    Realtek,
    Virtio,
}

fn kind(device: &Device) -> Option<(Kind, &'static str)> {
    if let Some(model) = e1000::model(device.vendor, device.device) {
        return Some((Kind::Intel, model));
    }
    if let Some((model, _)) = e1000::pch::i219(device.vendor, device.device) {
        return Some((Kind::I219, model));
    }
    if rtl8168::is_rtl8168(device.vendor, device.device) {
        return Some((Kind::RealtekGigabit, "RTL8111/8168"));
    }
    if rtl8139::is(device) {
        return Some((Kind::Realtek, "RTL8139"));
    }
    vnet::is(device).then_some((Kind::Virtio, "virtio-net"))
}

/// The card started: the kept card, its model as said, its MAC.
fn open(device: &Device, kind: Kind, model: &'static str) -> Result<(Box<dyn Wire>, &'static str, [u8; 6]), String> {
    let (mut claim, bars) = Claim::new(device);
    let opened = open_kept(&mut claim, &bars, kind, model);
    // A test kernel's: a start that fails at its very end, the card set
    // up and its pages given (netdebug-cards64-test's failed boot).
    #[cfg(feature = "netdebug-fail-start")]
    let opened = opened.and_then(|_| Err(String::from("the start failed on purpose (netdebug-fail-start, a test kernel's)")));
    let opened = opened?;
    claim.keep();
    Ok(opened)
}

/// `open`'s part once the card is kept: on an error `claim` gives it all
/// back.
///
/// Every start's refusals come before its card's receiver and
/// transmitter are on (k225-rest-2's third review: a card with no FLR is
/// only stopped by its bus mastering going off, so it must not be left
/// running on pages `claim` frees). Read for each: `e1000::Card::start`
/// (its three refusals before RCTL_EN and TCTL_EN, its last two writes),
/// `e1000::pch::start` (the I219's PHY and reset: no ring enabled - but
/// its descriptor flush, on a ring the hardware says is hung, turns the
/// transmitter on before the MAC's reset, and a refused reset leaves it
/// so: that card is then stopped by its bus mastering going off and by
/// `pci::quiesce`'s reset through Advanced Features, which the I219 has)
/// and `pch::rings` (its one refusal first),
/// `rtl8168::Card::start` (its refusals before CMD_TX_ENABLE |
/// CMD_RX_ENABLE), `rtl8139::Card::start` (before CR_RECEIVE |
/// CR_TRANSMIT), and `vnet` (a refusal after the queues are given
/// resets the card). A start that adds a refusal after its enable must
/// stop the card itself before returning it.
fn open_kept(claim: &mut Claim, bars: &[Option<Bar>; 6], kind: Kind, model: &'static str) -> Result<(Box<dyn Wire>, &'static str, [u8; 6]), String> {
    let device = claim.device;
    match kind {
        Kind::Intel => {
            let (base, size) = mapped(bars[0]).ok_or("its registers (BAR 0) are not memory")?;
            let (memory, physical) = claim.dma(e1000::layout::NEEDED)?;
            let bus = Registers { base, size };
            // SAFETY: the pages above, which only the card and this module use.
            let dma = unsafe { e1000::Dma::new(memory, physical, e1000::layout::NEEDED) };
            // A test kernel (netdebug-cards64-test's i219-rings boot): the
            // 82574L - QEMU's nearest to an I219 - set up with the I219's
            // own rings (`e1000::pch::rings`), as an I219 is once its PCH
            // steps are done; QEMU has no I219 to take those steps on.
            #[cfg(feature = "netdebug-i219-rings")]
            if model == "82574L" {
                let card = i219_rings(bus, dma)?;
                let mac = card.address;
                return Ok((Box::new(card), "82574L (the I219's rings)", mac));
            }
            let card = e1000::Card::start(bus, dma)?;
            let mac = card.address;
            Ok((Box::new(card), model, mac))
        }
        Kind::I219 => {
            use e1000::pch;
            let (_, family) = pch::i219(device.vendor, device.device).ok_or("not an I219")?;
            // The flash's registers are the MAC's too, past its own.
            let (base, size) = mapped(bars[0]).filter(|&(_, size)| size >= pch::reg::FDATA0 + 4).ok_or("its registers (BAR 0) are not memory, or too few for the flash's")?;
            let (memory, physical) = claim.dma(e1000::layout::NEEDED)?;
            let mut bus = Registers { base, size };
            // SAFETY: the pages above, which only the card and this module use.
            let mut dma = unsafe { e1000::Dma::new(memory, physical, e1000::layout::NEEDED) };
            // The rings' hang state is a configuration word (Linux's
            // e1000_flush_desc_rings reads it the same way).
            let address = device.address;
            let hang_state = || {
                use kernel64::pci::ConfigSpace;
                crate::arch::pci::Config.read16(address, pch::mac::PCICFG_DESC_RING_STATUS as u8)
            };
            let (mac, notes) = pch::start(&mut bus, family, &mut pch::DmaRings { dma: &mut dma, hang_state }).map_err(|why| alloc::format!("{why}"))?;
            // What Linux only warns about, said the same way.
            if notes.ulp_failed || notes.ulp_slow || notes.reset_blocked {
                kprintln!(
                    "[netdebug] {address} {model}: started, though{}{}{}",
                    if notes.ulp_failed { " the PHY did not leave ULP as asked;" } else { "" },
                    if notes.ulp_slow { " the ME took over a second to finish ULP;" } else { "" },
                    if notes.reset_blocked { " the ME blocked the PHY's reset;" } else { "" }
                );
            }
            let card = pch::rings(bus, dma, mac)?;
            Ok((Box::new(card), model, mac))
        }
        Kind::RealtekGigabit => {
            // BAR 2 (BAR 0 is the same registers as ports); a card that
            // puts them elsewhere, its first memory BAR.
            let registers = bars[2].filter(|bar| matches!(bar, Bar::Memory { .. })).or_else(|| bars.iter().flatten().copied().find(|bar| matches!(bar, Bar::Memory { .. })));
            let (base, size) = mapped(registers).filter(|&(_, size)| size > rtl8168::reg::LAST).ok_or("its registers (BAR 2) are not memory")?;
            let (memory, physical) = claim.dma(rtl8168::layout::NEEDED)?;
            // SAFETY: the pages above, which only the card and this module use.
            let dma = unsafe { rtl8168::Dma::new(memory, physical, rtl8168::layout::NEEDED) };
            let card = rtl8168::Card::start(Realtek { base, size }, dma).map_err(|why| alloc::format!("{why}"))?;
            let (name, mac) = (card.name, card.address);
            Ok((Box::new(card), name, mac))
        }
        Kind::Realtek => {
            let (base, size) = mapped(bars[1]).ok_or("its registers (BAR 1) are not memory")?;
            let (memory, physical) = claim.dma(rtl8139::NEEDED)?;
            // SAFETY: the registers just mapped, and the pages above,
            // which only the card and this module use.
            let card = unsafe { rtl8139::Card::start(base, size, memory, physical)? };
            let mac = card.address;
            Ok((Box::new(card), model, mac))
        }
        Kind::Virtio => {
            let (memory, physical) = claim.dma(vnet::NEEDED)?;
            // SAFETY: the pages above, which only the card and this module use.
            let (card, which) = unsafe { vnet::Card::start(device, bars, memory, physical)? };
            let mac = card.address;
            Ok((Box::new(card), which, mac))
        }
    }
}

struct Net {
    card: Box<dyn Wire>,
    link: Link,
    /// Frames taken from the card, handled once it is free to send the
    /// answers: (bytes, length) each.
    inbox: Box<[[u8; 1536]; 4]>,
    lengths: [usize; 4],
    /// gdb's bytes, as its datagrams brought them, for the stub
    /// (`gdb_byte`): kept whichever CPU polled the card.
    gdb: Box<[u8; GDB_IN]>,
    gdb_at: usize,
    gdb_kept: usize,
    /// The link's `epoch` when `gdb` was last filled: another, and its
    /// bytes are an old session's, dropped (`work`, `gdb_byte`).
    gdb_epoch: u64,
}

/// gdb's bytes kept for the stub: more than its biggest packet.
const GDB_IN: usize = 16 * 1024;

// SAFETY: the card's registers and DMA memory are the kernel's alone,
// reached only under `NET`'s lock.
unsafe impl Send for Net {}

static NET: IrqLock<Option<Box<Net>>> = IrqLock::new(None);
static ON: AtomicBool = AtomicBool::new(false);
/// The CPU holding `NET`, plus one (0: none): the log of a fault while
/// sending is not sent from inside the send.
static HOLDER: AtomicUsize = AtomicUsize::new(0);
/// Counted up each time gdb's bytes kept were dropped for a session
/// begun or ended (k225-rest-2's fifth review): the stub then starts its
/// packet reader again (`gdb_epoch`).
static GDB_EPOCH: AtomicU64 = AtomicU64::new(0);
/// Pieces not sent because another CPU was sending for too long, or
/// this one already was.
static BUSY: AtomicU64 = AtomicU64::new(0);

/// The log until the card is up, from the kernel's first line (the
/// boot's first lines, k225-netdebug-1): in the kernel's zeroed data,
/// as no allocator exists yet when the first lines are said.
static EARLY: IrqLock<Boot> = IrqLock::new(Boot::new());
/// `EARLY` closed: the card is up (`ON` is set first), or none will be.
/// Read without the lock, so that once closed the log does not take it.
static EARLY_CLOSED: AtomicBool = AtomicBool::new(false);

/// From the command line: the card found, kept and started, if
/// `netdebug=` asks for it. After the clock and the IOMMU's tables, and
/// before devices are handed to init. Either way the boot's first lines
/// stop being kept here: given to the link, or let go.
pub fn start(line: Option<&str>) {
    let net = line.and_then(netdebug::options).and_then(|asked| match asked {
        Ok(options) => start_card(options),
        Err(why) => {
            kprintln!("[netdebug] {why} - not used");
            None
        }
    });
    let Some((mut net, kept_card)) = net else {
        EARLY.lock().close();
        EARLY_CLOSED.store(true, Ordering::Release);
        return;
    };
    // The kept lines move to the heap, to the link (64 KiB: zeroed on
    // the heap, never on this stack; before the lock, as allocating may
    // log). Under EARLY's lock the ring is emptied into it and closed,
    // and the card made the log's: a piece said meanwhile, on another
    // CPU or in an interrupt, waits for the lock, finds the ring closed
    // and goes the live way - after the kept lines, and not in both.
    let mut kept = zeroed_boot();
    let mut early = EARLY.lock();
    core::mem::swap(&mut *early, &mut *kept);
    early.close();
    kept.close();
    net.link.late(kept);
    *NET.lock() = Some(net);
    ON.store(true, Ordering::Release);
    EARLY_CLOSED.store(true, Ordering::Release);
    drop(early);
    // Said once the card is the log's: the first line the host gets
    // live, after the boot's first lines.
    let Kept { address, model, mac, options } = kept_card;
    let [a, b, c, d] = options.host;
    kprintln!(
        "[netdebug] {address} {model} kept by the kernel, {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} at {}.{}.{}.{}: the log goes to {a}.{b}.{c}.{d}:{} too (UDP)",
        mac[0],
        mac[1],
        mac[2],
        mac[3],
        mac[4],
        mac[5],
        options.ours[0],
        options.ours[1],
        options.ours[2],
        options.ours[3],
        options.port
    );
}

/// A `Boot` on the heap, all zeroes: made there, as 64 KiB on the boot
/// stack (64 KiB on a PC) would not fit.
fn zeroed_boot() -> Box<Boot> {
    let layout = core::alloc::Layout::new::<Boot>();
    // SAFETY: Boot is byte arrays, counts and a bool, for each of which
    // all zeroes is a value - the empty, open ring (`Boot::new`). The
    // pointer comes from the global allocator with Boot's layout, as
    // Box::from_raw needs; null is checked.
    unsafe {
        let memory = alloc::alloc::alloc_zeroed(layout).cast::<Boot>();
        if memory.is_null() {
            alloc::alloc::handle_alloc_error(layout);
        }
        Box::from_raw(memory)
    }
}

/// The card netdebug= asks for, started; None (and why, said) if there
/// is none it can use.
fn start_card(options: netdebug::Options) -> Option<(Box<Net>, Kept)> {
    if let Some(kept) = start_pci(options) {
        return Some(kept);
    }
    // No PCI card it could use: a virtio card in one of the tree's
    // places, if there is one (k225-rest-1) - also when the PCI card
    // was refused or did not start (k225-rest-2).
    #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
    if let Some(kept) = start_mmio(options) {
        return Some(kept);
    }
    kprintln!("[netdebug] no network card the kernel can use (Intel 82540EM, 82545EM, 82543GC, 82574L, I219; Realtek RTL8111/8168, RTL8139; virtio): the log stays on the serial port");
    None
}

/// What the CPU's devices are when the tree says neither "dma-coherent"
/// nor "dma-noncoherent" (`netdebug::sees_caches`): not on AArch64, yes
/// on RISC-V.
#[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
const COHERENT_BY_DEFAULT: bool = cfg!(target_arch = "riscv64");

/// Why a bus or place was found not to see the caches, as the tree says
/// it: on AArch64 by not saying "dma-coherent", on RISC-V by saying
/// "dma-noncoherent".
const NOT_SEEN: &str = if cfg!(target_arch = "riscv64") { "dma-noncoherent" } else { "no dma-coherent" };

/// Whether the PCI bus's cards see the CPUs' caches.
fn pci_sees_caches() -> bool {
    #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
    return netdebug::sees_caches(COHERENT_BY_DEFAULT, crate::arch::pci::coherent(), crate::arch::pci::noncoherent());
    #[cfg(not(any(target_arch = "aarch64", target_arch = "riscv64")))]
    crate::arch::pci::coherent()
}

/// The best PCI card the kernel can drive, started; None (why said) if
/// there is none or it did not start.
fn start_pci(options: netdebug::Options) -> Option<(Box<Net>, Kept)> {
    let mut config = crate::arch::pci::Config;
    let devices = crate::arch::pci::scan(&mut config);
    let (device, kind, model) = devices.iter().filter_map(|d| kind(d).map(|(kind, model)| (d, kind, model))).min_by_key(|&(_, kind, _)| kind)?;
    // The rings are cached memory (below): a card that does not see the
    // CPUs' caches would read old descriptors and write under the caches.
    if !pci_sees_caches() {
        kprintln!("[netdebug] {} {model}: the PCI bus does not see the caches ({NOT_SEEN}) - not used", device.address);
        return None;
    }
    let (card, model, mac) = match open(device, kind, model) {
        Ok(opened) => opened,
        Err(why) => {
            kprintln!("[netdebug] {} {model}: {why} - not used, given back to init", device.address);
            return None;
        }
    };
    Some(made(card, alloc::format!("{}", device.address), model, mac, options))
}

/// The link over a card just started, and what its line says.
fn made(card: Box<dyn Wire>, address: String, model: &'static str, mac: [u8; 6], options: netdebug::Options) -> (Box<Net>, Kept) {
    // The secret of gdb's nonces, from the kernel's generator now - seeded
    // by now (`start_clock` runs before the card is started) - and never
    // from the stub's way, where a stopped CPU may hold its lock
    // (k225-rest-2's fourth review).
    let mut secret = [0u8; 32];
    for piece in secret.chunks_exact_mut(8) {
        piece.copy_from_slice(&crate::random::number().to_le_bytes());
    }
    let link = Link::new(options, mac, secret);
    kernel64::sha256::wipe(&mut secret);
    let net = Box::new(Net { card, link, inbox: Box::new([[0; 1536]; 4]), lengths: [0; 4], gdb: Box::new([0; GDB_IN]), gdb_at: 0, gdb_kept: 0, gdb_epoch: 0 });
    (net, Kept { address, model, mac, options })
}

/// The virtio places the tree describes that hold a network card, as
/// `mmio_devices::find` found them (`places`): where their registers
/// are and are mapped, and whether they see the caches.
#[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
#[derive(Clone, Copy)]
struct Place {
    start: u64,
    size: u64,
    mapped: u64,
    coherent: bool,
    /// "dma-noncoherent" said (k225-rest-2).
    noncoherent: bool,
}

#[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
static PLACES: IrqLock<Vec<Place>> = IrqLock::new(Vec::new());
/// The place whose card the kernel kept (0: none): not handed to init.
#[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
static KEPT_PLACE: AtomicU64 = AtomicU64::new(0);

/// The network cards among the devices found in the tree's places, for
/// `start` to look at: before it, after `mmio_devices::find`.
#[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
pub fn places(found: &[crate::mmio_devices::Found]) {
    let mut places = PLACES.lock();
    places.clear();
    for device in found.iter().filter(|device| device.identity.device == virtio::mmio::DEVICE_NETWORK) {
        let slot = &device.slot;
        places.push(Place { start: slot.registers.start, size: slot.registers.size, mapped: device.mapped, coherent: slot.coherent, noncoherent: slot.noncoherent });
    }
}

/// Whether the device at `registers` (a virtio place's start) is the
/// card the kernel kept: never handed to init.
#[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
pub fn kept_place(registers: u64) -> bool {
    registers != 0 && KEPT_PLACE.load(Ordering::Acquire) == registers
}

/// The first virtio network card in the tree's places, started; None
/// (why said) if there is none it can use.
#[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
fn start_mmio(options: netdebug::Options) -> Option<(Box<Net>, Kept)> {
    let place = PLACES.lock().first().copied()?;
    let at = alloc::format!("{:#x}", place.start);
    // As a PCI bus's: cached rings need a card that sees the caches.
    // RISC-V's devices do unless the tree says not (see the top).
    if !netdebug::sees_caches(COHERENT_BY_DEFAULT, place.coherent, place.noncoherent) {
        kprintln!("[netdebug] {at} virtio-net: its place does not see the caches ({NOT_SEEN}) - not used");
        return None;
    }
    let (memory, physical, pages) = match pages_for(vnet::NEEDED) {
        Ok(got) => got,
        Err(why) => {
            kprintln!("[netdebug] {at} virtio-net: {why} - not used");
            return None;
        }
    };
    // SAFETY: the place's registers, mapped by mmio_devices::find for
    // good, `size` bytes; the pages just allocated, the card's and this
    // module's alone.
    match unsafe { vnet::Card::start_mmio(place.mapped as *mut u8, place.size, memory, physical) } {
        Ok((card, which)) => {
            KEPT_PLACE.store(place.start, Ordering::Release);
            let mac = card.address;
            Some(made(Box::new(card), at, which, mac, options))
        }
        Err(why) => {
            // Reset - it drops the queues it was given and does no more
            // DMA - before its pages go back (k225-rest-2). Init gets it.
            crate::mmio_devices::reset(place.mapped);
            free_pages(physical, pages);
            kprintln!("[netdebug] {at} virtio-net: {why} - not used");
            None
        }
    }
}

/// The card kept, for its line.
struct Kept {
    /// Where: a PCI function's address, or a place's.
    address: String,
    model: &'static str,
    mac: [u8; 6],
    options: netdebug::Options,
}

/// Whether the card is in use.
pub fn on() -> bool {
    ON.load(Ordering::Acquire)
}

/// Whether the stub may wait for gdb on the card: with `token=` on the
/// command line, or `insecure` said there (`gdb_over_network_allowed`;
/// k225-rest-2's third review). Said when not.
#[cfg(feature = "gdb-stub")]
pub fn gdb_allowed() -> bool {
    let (token, insecure) = NET.lock().as_ref().map_or((false, false), |net| net.link.gdb_options());
    let allowed = kernel64::netdebug::gdb_over_network_allowed(token, insecure);
    if !allowed {
        kprintln!("[gdb] netdebug= has no token=HEX (nor insecure): gdb is not waited for over the network - anyone on it could be gdb");
    } else if insecure {
        kprintln!("[gdb] netdebug=...,insecure: gdb over the network with no token - anyone on it who speaks first is gdb");
    }
    allowed
}

/// A piece of the log (console.rs, with every other copy of it). Never
/// waits for long: another CPU sending is waited for up to 1 ms, then
/// the piece is counted lost; this CPU already sending (a fault in the
/// middle, whose report comes here) loses it at once.
pub fn log(bytes: &[u8]) {
    if !on() {
        // Before the card: kept for it (the boot's first lines). The
        // ring found closed means the card came up meanwhile (ON is set
        // before the ring closes, under its lock) - or never will.
        if !EARLY_CLOSED.load(Ordering::Acquire) && EARLY.lock().keep(bytes) {
            return;
        }
        if !on() {
            return;
        }
    }
    let me = crate::arch::cpu() + 1;
    if HOLDER.load(Ordering::Acquire) == me {
        BUSY.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let until = crate::clock::monotonic() + 1_000_000;
    let mut net = loop {
        if let Some(net) = NET.try_lock() {
            break net;
        }
        if crate::clock::monotonic() > until {
            BUSY.fetch_add(1, Ordering::Relaxed);
            return;
        }
        core::hint::spin_loop();
    };
    HOLDER.store(me, Ordering::Release);
    if let Some(net) = net.as_mut() {
        work(net, Some(bytes));
    }
    HOLDER.store(0, Ordering::Release);
}

/// The stopping kernel's last words: the lock taken from whoever held
/// it - that CPU is stopped, or is this one, and will not let it go.
pub fn last_words(bytes: &[u8]) {
    if !on() {
        return;
    }
    if NET.is_locked() {
        // SAFETY: the kernel is stopping (console.rs's break_lock ran):
        // the holder will never touch the card again. Its send may be
        // half done - a descriptor written, the tail not moved - which
        // the card then never sees: one piece lost, not the machine.
        unsafe { NET.force_unlock() };
    }
    log(bytes);
}

/// Each tick on the boot CPU: answers the host's ARP questions, and
/// asks for its MAC again while it has not answered - so a quiet boot
/// still finds its host.
pub fn poll() {
    if !on() || HOLDER.load(Ordering::Acquire) != 0 {
        return;
    }
    let Some(mut net) = NET.try_lock() else { return };
    let me = crate::arch::cpu() + 1;
    HOLDER.store(me, Ordering::Release);
    let mut dropped = 0;
    if let Some(net) = net.as_mut() {
        work(net, None);
        dropped = net.link.dropped;
    }
    HOLDER.store(0, Ordering::Release);
    drop(net);
    tell_losses(dropped);
}

/// What was not sent, and so is on the serial port but not the host's:
/// said once a tick when it grew, after the lock is let go (the line is
/// itself a piece of the log, sent like any other). Without it a lost
/// piece - another CPU sending for more than 1 ms, which a vCPU taken
/// off its CPU by a loaded host does at once - could not be told from a
/// fault: m4-all-1's first test64, netdebug64-test, one line of 242 not
/// the host's and no word of why. netdebug-test.sh allows as many
/// missing lines as said here, and no more.
fn tell_losses(dropped: u64) {
    static BUSY_TOLD: AtomicU64 = AtomicU64::new(0);
    static DROPPED_TOLD: AtomicU64 = AtomicU64::new(0);
    let busy = BUSY.load(Ordering::Relaxed);
    let busy_before = BUSY_TOLD.swap(busy, Ordering::Relaxed);
    let dropped_before = DROPPED_TOLD.swap(dropped, Ordering::Relaxed);
    if busy > busy_before || dropped > dropped_before {
        kprintln!(
            "[netdebug] not sent: {busy} pieces in all while another CPU was sending, {dropped} bytes in all with the backlog or the card's ring full"
        );
    }
}

/// What the card received handled, then `bytes` sent (or kept).
fn work(net: &mut Net, bytes: Option<&[u8]>) {
    let now = crate::clock::monotonic() / 10_000_000;
    let Net { card, link, inbox, lengths, gdb, gdb_at, gdb_kept, gdb_epoch } = net;
    // Received first: the host's answer to the question this boot asked
    // is often the first frame, and the kept log goes out on it.
    loop {
        let mut count = 0;
        card.receive(&mut |frame| {
            if count < inbox.len() {
                let n = frame.len().min(1536);
                inbox[count][..n].copy_from_slice(&frame[..n]);
                lengths[count] = n;
                count += 1;
            }
        });
        if count == 0 {
            break;
        }
        for at in 0..count {
            let bytes = link.received(&inbox[at][..lengths[at]], now, &mut |frame| give(&mut **card, frame));
            // A session begun or ended: what was kept for gdb was the
            // last one's (k225-rest-2's fourth review).
            if link.epoch != *gdb_epoch {
                *gdb_epoch = link.epoch;
                *gdb_kept = 0;
                GDB_EPOCH.fetch_add(1, Ordering::AcqRel);
            }
            if let Some(bytes) = bytes {
                // For the stub; what does not fit is lost, and gdb, which
                // waits for its '+', sends the packet again.
                for &byte in bytes {
                    if *gdb_kept < GDB_IN {
                        gdb[(*gdb_at + *gdb_kept) % GDB_IN] = byte;
                        *gdb_kept += 1;
                    }
                }
            }
        }
        if count < inbox.len() {
            break;
        }
    }
    match bytes {
        Some(bytes) => link.log(bytes, now, &mut |frame| give(&mut **card, frame)),
        None => link.ask(now, &mut |frame| give(&mut **card, frame)),
    }
}

/// A frame to the card, waiting up to 1 ms for room if it has none: the
/// boot's first lines and the backlog go out at once when the host
/// answers - 50 datagrams and more - and a card with 4, 8 or 16 frames
/// of room (RTL8139, virtio here, e1000) sends them in that time at any
/// speed but the slowest. QEMU's e1000 sends a frame as it is given; its
/// virtio and real cards do not. A frame still without room is counted
/// lost by the link.
fn give(card: &mut dyn Wire, frame: &[u8]) -> bool {
    if card.transmit_full() {
        let until = crate::clock::monotonic() + 1_000_000;
        while card.transmit_full() && crate::clock::monotonic() < until {
            core::hint::spin_loop();
        }
    }
    card.send(frame)
}

/// `NET`, waited for however long another CPU holds it: for the gdb
/// stub, which has stopped this CPU and has nothing else to do. None if
/// the card is not in use, or this CPU holds it already.
#[cfg_attr(not(feature = "gdb-stub"), allow(dead_code))]
fn hold_for_gdb<R>(work: impl FnOnce(&mut Net) -> R) -> Option<R> {
    if !on() {
        return None;
    }
    let me = crate::arch::cpu() + 1;
    if HOLDER.load(Ordering::Acquire) == me {
        return None;
    }
    let mut net = loop {
        if let Some(net) = NET.try_lock() {
            break net;
        }
        core::hint::spin_loop();
    };
    HOLDER.store(me, Ordering::Release);
    let result = net.as_mut().map(|net| work(net));
    HOLDER.store(0, Ordering::Release);
    result
}

/// How many times gdb's session began or ended, as far as the bytes
/// given go: read after `gdb_byte`, a change says that byte is the first
/// of a new session, and the stub's half-read packet is the old one's.
#[cfg_attr(not(feature = "gdb-stub"), allow(dead_code))]
pub fn gdb_epoch() -> u64 {
    GDB_EPOCH.load(Ordering::Acquire)
}

/// gdb's next byte, if one has come: the card polled first. For the
/// stub (arch/x86_64/gdb.rs), interrupts off.
#[cfg_attr(not(feature = "gdb-stub"), allow(dead_code))]
pub fn gdb_byte() -> Option<u8> {
    hold_for_gdb(|net| {
        // The session over (its time run out on a send): nothing kept
        // from it is given (k225-rest-2's fourth review).
        if net.link.epoch != net.gdb_epoch {
            net.gdb_epoch = net.link.epoch;
            net.gdb_kept = 0;
            GDB_EPOCH.fetch_add(1, Ordering::AcqRel);
        }
        if net.gdb_kept == 0 {
            work(net, None);
        }
        (net.gdb_kept > 0).then(|| {
            let byte = net.gdb[net.gdb_at];
            net.gdb_at = (net.gdb_at + 1) % GDB_IN;
            net.gdb_kept -= 1;
            byte
        })
    })
    .flatten()
}

/// The stub's bytes to gdb, in one datagram (or more, if long), to
/// whoever sent gdb's last; false if nobody has yet.
#[cfg_attr(not(feature = "gdb-stub"), allow(dead_code))]
pub fn gdb_send(bytes: &[u8]) -> bool {
    hold_for_gdb(|net| {
        let Net { card, link, .. } = net;
        // The ring may be full of the log: the card sends on meanwhile.
        let mut tries = 0;
        while card.transmit_full() && tries < 10_000_000 {
            core::hint::spin_loop();
            tries += 1;
        }
        link.gdb_send(bytes, crate::clock::monotonic() / 10_000_000, &mut |frame| card.send(frame))
    })
    .unwrap_or(false)
}

/// For `[netdebug]` lines in a dump: datagrams sent, bytes lost.
#[allow(dead_code)]
pub fn counts() -> (u64, u64, u64) {
    match NET.try_lock() {
        Some(net) => net.as_ref().map_or((0, 0, 0), |net| (net.link.sent, net.link.dropped, BUSY.load(Ordering::Relaxed))),
        None => (0, 0, BUSY.load(Ordering::Relaxed)),
    }
}

