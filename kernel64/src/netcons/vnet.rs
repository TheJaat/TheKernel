//! A virtio network card for netdebug (K225, k225-netdebug-1): polled,
//! one receive queue and one transmit queue, as little as sending the log
//! and answering ARP needs. The queues are the `virtio` crate's, as init's
//! driver (`user/src/bin/nic.rs`) uses them, host-tested there.
//!
//! Either interface a PCI card speaks:
//! - modern (virtio 1.x): its registers in a memory BAR its capabilities
//!   name - QEMU's `virtio-net-pci` on any machine, `-non-transitional`,
//!   and the only kind on AArch64 here;
//! - legacy (virtio 0.9.5): I/O ports in BAR 0 - QEMU's transitional
//!   card with `disable-modern=on`, older hypervisors. A PC's only: other
//!   machines reach ports through a window this module does not map.
//! The modern one is taken where the card offers both.
//!
//! Or in a virtio-mmio place the device tree describes (k225-rest-1), on
//! AArch64's and RISC-V's `virt`: either of its register interfaces,
//! version 2 (modern, `virtio::modern::Mmio`) or version 1 (legacy, its
//! queues given by page number) - QEMU's default is version 1, with
//! `-global virtio-mmio.force-legacy=false` version 2.
//!
//! No features but the MAC (and VERSION_1, modern): no merged buffers, no
//! checksums, so each frame is one buffer after a fixed note (10 bytes
//! legacy, 12 modern), which is all zeroes going out. No interrupts: the
//! pin is off (devices::keep), no MSI-X is set up, and both queues ask the
//! card for none.

use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;

use kernel64::pci::{Bar, ConfigSpace, Device};
#[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
use virtio::mmio;
use virtio::modern::{self, Given, Mapped, Registers as _, Transport as _, Wanted};
use virtio::net::{self, HEADER_SIZE_MODERN, QUEUE_RECEIVE, QUEUE_TRANSMIT};
use virtio::{Buffer, Layout, Queue};

/// Each queue's room: a legacy card fixes its queue's size (QEMU's: 256
/// entries, 12 KiB of rings); a modern one is given the most that fit.
const QUEUE_AREA: usize = 16 * 1024;
/// Receive buffers: the host's ARP and gdb's packets only.
const RECEIVE_BUFFERS: usize = 8;
/// Transmit buffers: the log comes in bursts of small pieces (each a
/// datagram), and QEMU returns sent buffers from its own thread, not as
/// they are given - with 8, k225-netdebug-1's first card boots lost 10
/// to 209 bytes on a loaded host even with `give`'s 1 ms wait (said, as
/// designed, but lost).
const TRANSMIT_BUFFERS: usize = 32;
const BUFFER: usize = 2048;
const RECEIVE_AREA: usize = 2 * QUEUE_AREA;
const TRANSMIT_AREA: usize = RECEIVE_AREA + RECEIVE_BUFFERS * BUFFER;
/// The DMA memory the card needs: both queues, then the buffers.
pub const NEEDED: usize = TRANSMIT_AREA + TRANSMIT_BUFFERS * BUFFER;
/// The shortest frame on the wire, without the CRC.
const FRAME_MIN: usize = 60;
const _: () = assert!(HEADER_SIZE_MODERN + 1514 <= BUFFER);

pub fn is(device: &Device) -> bool {
    device.vendor == virtio::PCI_VENDOR && (device.device == modern::PCI_DEVICE_NETWORK || device.device == virtio::PCI_DEVICE_NETWORK)
}

/// How the card is told about new buffers.
enum Notify {
    /// The legacy card's notify port.
    #[cfg(target_arch = "x86_64")]
    Port(u16),
    /// Each queue's notify register, in the mapped BAR.
    Modern([*mut u16; 2]),
    /// A virtio-mmio place's one notify register (the queue's number
    /// written to it).
    #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
    Mmio(*mut u32),
}

pub struct Card {
    notify: Notify,
    receive: Box<Queue>,
    transmit: Box<Queue>,
    /// Which buffer each descriptor chain carries, by its head.
    received_in: Vec<u8>,
    sent_in: Vec<u8>,
    /// The transmit buffers not the card's.
    free: [bool; TRANSMIT_BUFFERS],
    memory: *mut u8,
    physical: u64,
    /// The note before each frame.
    header: usize,
    pub address: [u8; 6],
}

impl Card {
    /// The card set up: modern if it has the capabilities, else legacy
    /// (a PC's). Which, as said in the boot log.
    ///
    /// # Safety
    /// `memory` must be NEEDED bytes at `physical`, zeroed, the card's
    /// and this module's alone; `bars` the device's, as kept.
    pub unsafe fn start(device: &Device, bars: &[Option<Bar>; 6], memory: *mut u8, physical: u64) -> Result<(Card, &'static str), &'static str> {
        let address = device.address;
        match modern::structures(|at| crate::arch::pci::Config.read8(address, at)) {
            // SAFETY: the caller's promise, passed on.
            Ok(structures) => unsafe { Card::start_modern(&structures, bars, memory, physical) }.map(|card| (card, "virtio-net (modern)")),
            #[cfg(target_arch = "x86_64")]
            Err(_) if device.device == virtio::PCI_DEVICE_NETWORK => match bars[0] {
                // SAFETY: the caller's promise, passed on; the ports are
                // the card's BAR 0.
                Some(Bar::Io { base, size }) if size >= 0x20 => unsafe { Card::start_legacy(base as u16, memory, physical) }.map(|card| (card, "virtio-net (legacy)")),
                _ => Err("its BAR 0 is not its ports"),
            },
            Err(_) => Err("no modern interface (and a legacy one is a PC's only)"),
        }
    }

    /// The legacy sequence over ports (virtio 0.9.5, 2.2.1): reset, say
    /// hello, agree on features, give it the queues, say ready.
    #[cfg(target_arch = "x86_64")]
    unsafe fn start_legacy(ports: u16, memory: *mut u8, physical: u64) -> Result<Card, &'static str> {
        use crate::arch::port::{inb, inl, inw, outb, outl, outw};
        use virtio::{legacy, net::HEADER_SIZE};
        // SAFETY: (each port access below) the card's own registers, in
        // its BAR 0, which the kernel keeps; as the spec says.
        unsafe {
            outb(ports + legacy::STATUS, 0);
            outb(ports + legacy::STATUS, legacy::ACKNOWLEDGE);
            outb(ports + legacy::STATUS, legacy::ACKNOWLEDGE | legacy::DRIVER);
            let accepted = inl(ports + legacy::HOST_FEATURES) & net::FEATURE_MAC;
            outl(ports + legacy::GUEST_FEATURES, accepted);
            let queue = |index: u16, at: usize| -> Result<Box<Queue>, &'static str> {
                outw(ports + legacy::QUEUE_SELECT, index);
                let size = inw(ports + legacy::QUEUE_SIZE);
                let layout = Layout::legacy(size);
                if size == 0 || usize::from(size) > virtio::QUEUE_MAX || layout.total > QUEUE_AREA {
                    return Err("a queue is missing, or bigger than its memory");
                }
                // SAFETY: QUEUE_AREA bytes of the DMA memory, page-aligned,
                // for nothing else.
                let queue = boxed(memory.add(at), layout, false);
                outl(ports + legacy::QUEUE_PFN, ((physical + at as u64) / 4096) as u32);
                Ok(queue)
            };
            let queues = queue(QUEUE_RECEIVE, 0).and_then(|receive| Ok((receive, queue(QUEUE_TRANSMIT, QUEUE_AREA)?)));
            let (receive, transmit) = match queues {
                Ok(queues) => queues,
                Err(why) => {
                    // Failed, then reset: the receive queue's page number
                    // may already be the card's (k225-rest-2's third
                    // review); a reset forgets it.
                    outb(ports + legacy::STATUS, legacy::FAILED);
                    outb(ports + legacy::STATUS, 0);
                    return Err(why);
                }
            };
            outb(ports + legacy::STATUS, legacy::ACKNOWLEDGE | legacy::DRIVER | legacy::DRIVER_OK);
            // No MSI-X set up: the card's own configuration right after
            // the common registers.
            let config = ports + legacy::device_config(false);
            let mut address = [0u8; 6];
            if accepted & net::FEATURE_MAC != 0 {
                for (n, byte) in address.iter_mut().enumerate() {
                    *byte = inb(config + net::CONFIG_MAC as u16 + n as u16);
                }
            }
            Ok(Card::finish(Notify::Port(ports + legacy::QUEUE_NOTIFY), receive, transmit, memory, physical, HEADER_SIZE, address))
        }
    }

    /// The modern sequence (virtio 1.x, 3.1.1; `virtio::modern::start`),
    /// its structures all in one memory BAR.
    unsafe fn start_modern(structures: &modern::Structures, bars: &[Option<Bar>; 6], memory: *mut u8, physical: u64) -> Result<Card, &'static str> {
        let bar = structures.main_bar().ok_or("its structures are in more than one BAR")?;
        let (base, bar_size) = super::mapped(bars[usize::from(bar)]).ok_or("the BAR of its structures is not memory")?;
        let bar_size = bar_size as u64;
        let inside = |r: modern::Region, needed: u64| u64::from(r.offset) + u64::from(r.length) <= bar_size && u64::from(r.length) >= needed && r.offset.is_multiple_of(8);
        let device = structures.device.filter(|&r| inside(r, u64::from(net::CONFIG_MAC) + 6));
        let (true, Some(device)) = (inside(structures.common, 0x38), device) else {
            return Err("its structures are not inside its BAR");
        };
        // SAFETY: inside the mapping (just checked), 8-aligned.
        let common = unsafe { Mapped::new(base.add(structures.common.offset as usize), structures.common.length) };
        let mut pci = modern::Pci(common);
        let queues = [
            Wanted { index: QUEUE_RECEIVE, physical, room: QUEUE_AREA, vector: None },
            Wanted { index: QUEUE_TRANSMIT, physical: physical + QUEUE_AREA as u64, room: QUEUE_AREA, vector: None },
        ];
        let mut given = [Given { layout: Layout::legacy(2), notify_off: 0 }; 2];
        // Refused, it is reset too: a first queue may already be enabled.
        let accepted = modern::start(&mut pci, u64::from(net::FEATURE_MAC), &queues, &mut given).map_err(|why| {
            pci.set_status(0);
            why
        })?;
        // `modern::start` ended with DRIVER_OK: the card has its queues'
        // addresses. A refusal from here resets it first (status 0), so
        // nothing of the memory the caller frees is still the card's
        // (k225-rest-2's third review) - bus mastering going off after is
        // not the only stop.
        if given.iter().any(|given| usize::from(given.layout.size) > virtio::QUEUE_MAX) {
            pci.set_status(0);
            return Err("a queue bigger than the crate keeps track of");
        }
        // SAFETY: each in its own QUEUE_AREA of the DMA memory, zeroed.
        let (receive, transmit) = unsafe { (boxed(memory, given[0].layout, true), boxed(memory.add(QUEUE_AREA), given[1].layout, true)) };
        let mut notify = [core::ptr::null_mut(); 2];
        for (given, slot) in given.iter().zip(notify.iter_mut()) {
            let at = u64::from(given.notify_off) * u64::from(structures.notify_multiplier);
            if at + 2 > u64::from(structures.notify.length) || u64::from(structures.notify.offset) + at + 2 > bar_size {
                pci.set_status(0);
                return Err("a queue's notify register is outside the notify area");
            }
            // SAFETY: inside the BAR (just checked), 2-aligned.
            *slot = unsafe { base.add((u64::from(structures.notify.offset) + at) as usize).cast::<u16>() };
        }
        let mut address = [0u8; 6];
        if accepted & u64::from(net::FEATURE_MAC) != 0 {
            // SAFETY: inside the device structure (checked above).
            let mut config = unsafe { Mapped::new(base.add(device.offset as usize), device.length) };
            for (n, byte) in address.iter_mut().enumerate() {
                *byte = config.read8(net::CONFIG_MAC + n as u32);
            }
        }
        Ok(Card::finish(Notify::Modern(notify), receive, transmit, memory, physical, HEADER_SIZE_MODERN, address))
    }

    /// A card in a virtio-mmio place, set up through whichever register
    /// interface it has: which, as said in the boot log.
    ///
    /// # Safety
    /// `registers` must be the place's registers, mapped as device
    /// memory, `size` bytes, kept for good; `memory` NEEDED bytes at
    /// `physical`, zeroed, the card's and this module's alone.
    #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
    pub unsafe fn start_mmio(registers: *mut u8, size: u64, memory: *mut u8, physical: u64) -> Result<(Card, &'static str), &'static str> {
        let size = u32::try_from(size).unwrap_or(u32::MAX);
        if size < mmio::CONFIG + net::CONFIG_MAC + 8 {
            return Err("its place has too few registers");
        }
        // SAFETY: the caller's promise; a place starts at a multiple of
        // 512 bytes.
        let mut place = unsafe { Mapped::new(registers, size) };
        if place.read32(mmio::MAGIC) != mmio::MAGIC_VALUE || place.read32(mmio::DEVICE_ID) != mmio::DEVICE_NETWORK {
            return Err("these are not a virtio network card's registers");
        }
        // SAFETY: inside the place (its size checked above), 4-aligned.
        let notify = Notify::Mmio(unsafe { registers.add(mmio::QUEUE_NOTIFY as usize) }.cast::<u32>());
        match place.read32(mmio::VERSION) {
            2 => {
                let queues = [
                    Wanted { index: QUEUE_RECEIVE, physical, room: QUEUE_AREA, vector: None },
                    Wanted { index: QUEUE_TRANSMIT, physical: physical + QUEUE_AREA as u64, room: QUEUE_AREA, vector: None },
                ];
                let mut given = [Given { layout: Layout::legacy(2), notify_off: 0 }; 2];
                let mut transport = modern::Mmio(place);
                let accepted = modern::start(&mut transport, u64::from(net::FEATURE_MAC), &queues, &mut given).map_err(|why| {
                    transport.set_status(0);
                    why
                })?;
                // DRIVER_OK given: a refusal from here resets the card
                // first, as `start_modern`'s (no bus mastering bit stops a
                // virtio-mmio device).
                if given.iter().any(|given| usize::from(given.layout.size) > virtio::QUEUE_MAX) {
                    transport.set_status(0);
                    return Err("a queue bigger than the crate keeps track of");
                }
                // SAFETY: each in its own QUEUE_AREA of the DMA memory, zeroed.
                let (receive, transmit) = unsafe { (boxed(memory, given[0].layout, true), boxed(memory.add(QUEUE_AREA), given[1].layout, true)) };
                // SAFETY: as `place` above.
                let address = Card::mmio_mac(unsafe { Mapped::new(registers, size) }, accepted & u64::from(net::FEATURE_MAC) != 0);
                Ok((Card::finish(notify, receive, transmit, memory, physical, HEADER_SIZE_MODERN, address), "virtio-net (mmio, modern)"))
            }
            1 => {
                use virtio::{legacy, net::HEADER_SIZE};
                let status = |place: &mut Mapped, bits: u8| place.write32(mmio::STATUS, u32::from(bits));
                status(&mut place, 0);
                status(&mut place, legacy::ACKNOWLEDGE);
                status(&mut place, legacy::ACKNOWLEDGE | legacy::DRIVER);
                place.write32(mmio::HOST_FEATURES_SELECT, 0);
                let accepted = place.read32(mmio::HOST_FEATURES) & net::FEATURE_MAC;
                place.write32(mmio::GUEST_FEATURES_SELECT, 0);
                place.write32(mmio::GUEST_FEATURES, accepted);
                place.write32(mmio::GUEST_PAGE_SIZE, 4096);
                // Each queue as big as its QUEUE_AREA holds, up to the
                // card's limit; given by page number.
                let mut queue = |index: u16, at: usize| -> Result<Box<Queue>, &'static str> {
                    place.write32(mmio::QUEUE_SELECT, u32::from(index));
                    let size = mmio::queue_size(place.read32(mmio::QUEUE_SIZE_MAX), QUEUE_AREA)
                        .filter(|&size| usize::from(size) <= virtio::QUEUE_MAX)
                        .ok_or("a queue is missing, or none fits its memory")?;
                    // SAFETY: QUEUE_AREA bytes of the DMA memory,
                    // page-aligned, for nothing else.
                    let made = unsafe { boxed(memory.add(at), Layout::legacy(size), false) };
                    place.write32(mmio::QUEUE_SIZE, u32::from(size));
                    place.write32(mmio::QUEUE_ALIGN, 4096);
                    place.write32(mmio::QUEUE_PFN, ((physical + at as u64) / 4096) as u32);
                    Ok(made)
                };
                let queues = queue(QUEUE_RECEIVE, 0).and_then(|receive| Ok((receive, queue(QUEUE_TRANSMIT, QUEUE_AREA)?)));
                let (receive, transmit) = match queues {
                    Ok(queues) => queues,
                    Err(why) => {
                        // Failed, then reset: as `start_legacy`'s.
                        status(&mut place, legacy::FAILED);
                        status(&mut place, 0);
                        return Err(why);
                    }
                };
                status(&mut place, legacy::ACKNOWLEDGE | legacy::DRIVER | legacy::DRIVER_OK);
                let address = Card::mmio_mac(place, accepted != 0);
                Ok((Card::finish(notify, receive, transmit, memory, physical, HEADER_SIZE, address), "virtio-net (mmio, legacy)"))
            }
            _ => Err("a version of the register interface not known here"),
        }
    }

    /// A place's card's MAC, from its configuration (if offered).
    #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
    fn mmio_mac(mut place: Mapped, offered: bool) -> [u8; 6] {
        let mut address = [0u8; 6];
        if offered {
            for (n, byte) in address.iter_mut().enumerate() {
                *byte = place.read8(mmio::CONFIG + net::CONFIG_MAC + n as u32);
            }
        }
        address
    }

    /// Either kind, its queues made: every receive buffer offered, no
    /// interrupts asked for.
    fn finish(notify: Notify, receive: Box<Queue>, transmit: Box<Queue>, memory: *mut u8, physical: u64, header: usize, address: [u8; 6]) -> Card {
        let (r, t) = (usize::from(receive.size()), usize::from(transmit.size()));
        let mut card = Card { notify, receive, transmit, received_in: vec![0; r], sent_in: vec![0; t], free: [true; TRANSMIT_BUFFERS], memory, physical, header, address };
        card.receive.quiet(true);
        card.transmit.quiet(true);
        for buffer in 0..RECEIVE_BUFFERS {
            card.offer(buffer);
        }
        card.kick(QUEUE_RECEIVE);
        card
    }

    fn kick(&mut self, queue: u16) {
        match self.notify {
            // SAFETY: the card's notify port.
            #[cfg(target_arch = "x86_64")]
            Notify::Port(port) => unsafe { crate::arch::port::outw(port, queue) },
            // SAFETY: the queue's notify register, inside the BAR
            // (`start_modern` checked it).
            Notify::Modern(notify) => unsafe { notify[usize::from(queue) & 1].write_volatile(queue.to_le()) },
            // SAFETY: the place's notify register (`start_mmio` checked
            // the place's size).
            #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
            Notify::Mmio(notify) => unsafe { notify.write_volatile(u32::from(queue).to_le()) },
        }
    }

    /// Receive buffer `buffer` given to the card, empty.
    fn offer(&mut self, buffer: usize) {
        let offered = Buffer { physical: self.physical + (RECEIVE_AREA + buffer * BUFFER) as u64, length: BUFFER as u32, device_writes: true };
        if let Some(head) = self.receive.submit(&[offered]) {
            self.received_in[usize::from(head)] = buffer as u8;
        }
    }

    /// The transmit buffers the card has finished with, back.
    fn take_sent(&mut self) {
        while let Some((head, _)) = self.transmit.take_used() {
            if let Some(&buffer) = self.sent_in.get(usize::from(head)) {
                self.free[usize::from(buffer)] = true;
            }
        }
    }
}

/// A queue made on the heap, one at a time, in a frame of its own: a
/// `Queue` is 16 KiB (its shadow of 1024 descriptors), and two of them
/// as temporaries in `start_mmio` ran the 64 KiB boot stack out
/// (k225-rest-1's first AArch64 virtio-mmio boot: "KERNEL STACK
/// OVERFLOW: the boot stack ran out"). Every start uses it: netcons::start
/// had 18 KiB of frame with the PCI cards' queues inlined into it.
///
/// # Safety
/// As `Queue::new` and `Queue::modern`: `base` the queue's memory, for
/// nothing else, laid out as `layout`.
#[inline(never)]
unsafe fn boxed(base: *mut u8, layout: Layout, modern: bool) -> Box<Queue> {
    let mut queue = Box::<Queue>::new_uninit();
    // SAFETY: the caller's promise, passed on.
    queue.write(unsafe { if modern { Queue::modern(base, layout) } else { Queue::new(base, layout) } });
    // SAFETY: just written.
    unsafe { queue.assume_init() }
}

impl super::Wire for Card {
    fn receive(&mut self, pass: &mut dyn FnMut(&[u8])) {
        let mut offered = false;
        while let Some((head, length)) = self.receive.take_used() {
            let buffer = usize::from(self.received_in[usize::from(head)]);
            let length = (length as usize).min(BUFFER);
            if length > self.header {
                // SAFETY: a receive buffer inside the DMA memory, handed
                // back by the card, which does not touch it until it is
                // offered again (below).
                let filled = unsafe { core::slice::from_raw_parts(self.memory.add(RECEIVE_AREA + buffer * BUFFER), length) };
                pass(&filled[self.header..]);
            }
            self.offer(buffer);
            offered = true;
        }
        if offered {
            self.kick(QUEUE_RECEIVE);
        }
    }

    fn send(&mut self, frame: &[u8]) -> bool {
        self.take_sent();
        let length = self.header + frame.len().max(FRAME_MIN);
        let Some(buffer) = self.free.iter().position(|&free| free) else { return false };
        if length > BUFFER {
            return false;
        }
        // SAFETY: transmit buffer `buffer`, inside the DMA memory, not the
        // card's (free). The card reads it only after the kick below.
        unsafe {
            let at = self.memory.add(TRANSMIT_AREA + buffer * BUFFER);
            at.write_bytes(0, length);
            core::ptr::copy_nonoverlapping(frame.as_ptr(), at.add(self.header), frame.len());
        }
        let given = Buffer { physical: self.physical + (TRANSMIT_AREA + buffer * BUFFER) as u64, length: length as u32, device_writes: false };
        let Some(head) = self.transmit.submit(&[given]) else { return false };
        self.sent_in[usize::from(head)] = buffer as u8;
        self.free[buffer] = false;
        self.kick(QUEUE_TRANSMIT);
        true
    }

    fn transmit_full(&mut self) -> bool {
        self.take_sent();
        !self.free.iter().any(|&free| free)
    }
}
