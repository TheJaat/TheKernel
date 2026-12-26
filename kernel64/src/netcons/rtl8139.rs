//! A Realtek RTL8139 for netdebug (K225, k225-netdebug-1): polled, its
//! registers in memory (BAR 1), as little as sending the log and
//! answering ARP needs - QEMU's `rtl8139`, and the 10/100 cards of old
//! PCs. No driver of TheTaaJ's drives one otherwise.
//!
//! The card (RTL8139C(L) datasheet, 1.6, and its programming guide):
//! - receiving, one ring of 8 KiB the card writes frames into one after
//!   another, each after a 4-byte header (status, length with the CRC),
//!   at 4-byte steps; the driver says how far it has read (CAPR, 16
//!   bytes behind, as the card wants). With WRAP set, a frame that runs
//!   past the end goes on past it, into the room after the ring, rather
//!   than to its start: so each frame is one piece of memory here;
//! - sending, four buffers, used in turn: the address in TSAD n, then
//!   the length into TSD n, which clears its OWN bit and starts it; the
//!   card sets OWN again once it has read the buffer.
//! Its DMA addresses are 32 bits: memory above 4 GiB cannot be given.

use core::sync::atomic::{fence, Ordering};

use kernel64::pci::Device;

const VENDOR: u16 = 0x10EC;
const DEVICE: u16 = 0x8139;

/// Registers: offsets into BAR 1.
const IDR0: usize = 0x00; // the MAC, six bytes
const TSD0: usize = 0x10; // u32 x 4: transmit status/length
const TSAD0: usize = 0x20; // u32 x 4: transmit buffer addresses
const RBSTART: usize = 0x30; // u32: the receive ring's address
const CR: usize = 0x37; // u8: command
const CAPR: usize = 0x38; // u16: where the driver has read to, less 16
const IMR: usize = 0x3C; // u16: interrupts wanted
const ISR: usize = 0x3E; // u16: interrupts raised (written 1 to clear)
const TCR: usize = 0x40; // u32: transmit configuration
const RCR: usize = 0x44; // u32: receive configuration
const CONFIG1: usize = 0x52; // u8: its power-on bits

const CR_RESET: u8 = 1 << 4;
const CR_RECEIVE: u8 = 1 << 3;
const CR_TRANSMIT: u8 = 1 << 2;
/// The receive ring is empty.
const CR_EMPTY: u8 = 1 << 0;

/// Frames to this MAC, multicast and broadcast; WRAP (above); a ring of
/// 8 KiB (RBLEN 0); DMA bursts unlimited.
const RCR_VALUE: u32 = (1 << 1) | (1 << 2) | (1 << 3) | (1 << 7) | (0b111 << 8);
/// DMA bursts of 1 KiB; the gap between frames the standard's.
const TCR_VALUE: u32 = (0b110 << 8) | (0b11 << 24);

const TSD_OWN: u32 = 1 << 13;
/// The receive header's status: the frame came whole.
const RX_OK: u16 = 1 << 0;

const RING: usize = 8 * 1024;
/// The ring, the 16 bytes the card may write past it, and a frame's room
/// for WRAP.
const RING_ROOM: usize = RING + 16 + 1536;
const BUFFERS: usize = 4;
const BUFFER: usize = 1536;
const TX_AT: usize = RING_ROOM.next_multiple_of(4096);
/// The DMA memory the card needs.
pub const NEEDED: usize = TX_AT + BUFFERS * BUFFER;
/// The shortest frame on the wire, without the CRC: shorter ones are
/// padded here (the card does not).
const FRAME_MIN: usize = 60;

pub fn is(device: &Device) -> bool {
    device.vendor == VENDOR && device.device == DEVICE
}

pub struct Card {
    registers: *mut u8,
    size: usize,
    memory: *mut u8,
    /// Where the next frame starts in the receive ring.
    read: usize,
    /// The next transmit buffer, and which are the card's.
    next: usize,
    given: [bool; BUFFERS],
    pub address: [u8; 6],
}

impl Card {
    fn read8(&self, register: usize) -> u8 {
        assert!(register < self.size);
        // SAFETY: inside the mapping of BAR 1 (checked), uncached.
        unsafe { self.registers.add(register).read_volatile() }
    }

    fn read32(&self, register: usize) -> u32 {
        assert!(register + 4 <= self.size);
        // SAFETY: as for `read8`; 4-aligned.
        u32::from_le(unsafe { self.registers.add(register).cast::<u32>().read_volatile() })
    }

    fn write8(&mut self, register: usize, value: u8) {
        assert!(register < self.size);
        // SAFETY: as for `read8`.
        unsafe { self.registers.add(register).write_volatile(value) }
    }

    fn write16(&mut self, register: usize, value: u16) {
        assert!(register + 2 <= self.size);
        // SAFETY: as for `read16`.
        unsafe { self.registers.add(register).cast::<u16>().write_volatile(value.to_le()) }
    }

    fn write32(&mut self, register: usize, value: u32) {
        assert!(register + 4 <= self.size);
        // SAFETY: as for `read32`.
        unsafe { self.registers.add(register).cast::<u32>().write_volatile(value.to_le()) }
    }

    /// Resets the card and starts it: receiving into the ring, sending
    /// from the four buffers, no interrupts.
    ///
    /// # Safety
    /// `registers` must map the card's BAR 1, `size` bytes; `memory` be
    /// NEEDED bytes at `physical`, zeroed, the card's and this module's
    /// alone.
    pub unsafe fn start(registers: *mut u8, size: usize, memory: *mut u8, physical: u64) -> Result<Card, &'static str> {
        if size < 0x60 {
            return Err("its BAR 1 is too small for its registers");
        }
        if physical + NEEDED as u64 > 1 << 32 {
            return Err("its DMA addresses are 32 bits, and the memory for it is above 4 GiB");
        }
        let mut card = Card { registers, size, memory, read: 0, next: 0, given: [false; BUFFERS], address: [0; 6] };
        // Out of low power, then reset: the bit clears when it is done.
        card.write8(CONFIG1, 0);
        card.write8(CR, CR_RESET);
        let until = crate::clock::monotonic() + 100_000_000;
        while card.read8(CR) & CR_RESET != 0 {
            if crate::clock::monotonic() > until {
                return Err("it did not come out of its reset");
            }
            core::hint::spin_loop();
        }
        for (n, byte) in card.address.iter_mut().enumerate() {
            // SAFETY: inside the registers (IDR0-5).
            *byte = unsafe { registers.add(IDR0 + n).read_volatile() };
        }
        card.write32(RBSTART, physical as u32);
        for n in 0..BUFFERS {
            card.write32(TSAD0 + 4 * n, (physical + (TX_AT + n * BUFFER) as u64) as u32);
        }
        card.write16(IMR, 0);
        card.write16(ISR, 0xFFFF);
        // Receiving and sending on before their configuration: the
        // datasheet's order (the configuration is not taken while off).
        card.write8(CR, CR_RECEIVE | CR_TRANSMIT);
        card.write32(RCR, RCR_VALUE);
        card.write32(TCR, TCR_VALUE);
        card.write16(CAPR, (RING as u16).wrapping_sub(16));
        Ok(card)
    }

    /// Whether transmit buffer `n` is free: never given, or read by the
    /// card (OWN set again).
    fn free(&self, n: usize) -> bool {
        !self.given[n] || self.read32(TSD0 + 4 * n) & TSD_OWN != 0
    }

    /// The receiver started again from the ring's start, after a header
    /// that made no sense (the programming guide's way out).
    fn restart_receiving(&mut self) {
        self.write8(CR, CR_TRANSMIT);
        self.read = 0;
        self.write8(CR, CR_RECEIVE | CR_TRANSMIT);
        self.write32(RCR, RCR_VALUE);
        self.write16(CAPR, (RING as u16).wrapping_sub(16));
    }
}

impl super::Wire for Card {
    fn receive(&mut self, pass: &mut dyn FnMut(&[u8])) {
        // At most a ring's worth: a card that keeps writing does not
        // keep the kernel here.
        for _ in 0..RING / 64 {
            if self.read8(CR) & CR_EMPTY != 0 {
                break;
            }
            fence(Ordering::Acquire);
            // SAFETY: inside the ring (read < RING, the header 4 bytes);
            // the card wrote it before clearing CR_EMPTY.
            let header = unsafe { self.memory.add(self.read).cast::<[u8; 4]>().read_volatile() };
            let status = u16::from_le_bytes([header[0], header[1]]);
            let length = usize::from(u16::from_le_bytes([header[2], header[3]]));
            // A length the card cannot have written (its frames are 64
            // to 1518 bytes with the CRC) or no OK: lost track.
            if status & RX_OK == 0 || !(64..=1518).contains(&length) {
                self.restart_receiving();
                return;
            }
            // SAFETY: the frame follows its header; with WRAP it lies
            // whole in RING_ROOM (read < RING, length <= 1518).
            let frame = unsafe { core::slice::from_raw_parts(self.memory.add(self.read + 4), length - 4) };
            pass(frame);
            self.read = (self.read + 4 + length).next_multiple_of(4) % RING;
            self.write16(CAPR, (self.read as u16).wrapping_sub(16));
        }
        self.write16(ISR, 0xFFFF);
    }

    fn send(&mut self, frame: &[u8]) -> bool {
        let n = self.next;
        if frame.len() > BUFFER || !self.free(n) {
            return false;
        }
        let length = frame.len().max(FRAME_MIN);
        // SAFETY: buffer n, inside the DMA memory, free (above).
        unsafe {
            let buffer = self.memory.add(TX_AT + n * BUFFER);
            core::ptr::copy_nonoverlapping(frame.as_ptr(), buffer, frame.len());
            buffer.add(frame.len()).write_bytes(0, length - frame.len());
        }
        fence(Ordering::Release);
        // The length, OWN clear: the card sends it.
        self.write32(TSD0 + 4 * n, length as u32);
        self.given[n] = true;
        self.next = (n + 1) % BUFFERS;
        true
    }

    fn transmit_full(&mut self) -> bool {
        !self.free(self.next)
    }
}
