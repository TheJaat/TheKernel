//! The network card the kernel keeps for debugging (TheTaaJ K225): with
//! `netdebug=OURS,HOST[:PORT]` on the command line, the first Intel
//! gigabit card (the `e1000` crate's: 82540EM, 82545EM, 82543GC, 82574L)
//! is the kernel's own - never handed to init, so the network service
//! uses another card or none - and every piece of the log goes to the
//! host as a UDP datagram, as well as to the serial port. Polled, never
//! an interrupt: it works with interrupts off and with every service
//! dead, which is when it is wanted. Also while stopping: the last words
//! go out the same way (`last_words`).
//!
//! The protocol is `kernel64::netdebug`'s, host-tested; this is the card,
//! the locks and when.
//!
//! The gdb stub uses it too, in a kernel built with `gdb-stub`
//! (`gdb_byte`, `gdb_send`; netdebug-2): gdb's packets come to port
//! 6667, and `tools/netdebug.py --gdb PORT` gives gdb a TCP port for them.
//!
//! On AArch64 too (netdebug-aarch64-1): the same card on the PCI Express
//! bus the device tree describes, its BAR placed by the kernel as a
//! driver's is, and only where the bus is cache-coherent (the tree's
//! "dma-coherent"): the rings are ordinary cached memory, which a card
//! on a bus that does not snoop the caches would read stale. The gdb
//! stub is x86's only: AArch64 has none yet, over any wire.
//!
//! Not yet: other cards (Realtek, the I219's PCH steps, virtio).

use alloc::boxed::Box;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use kernel64::memory::addr::{phys_to_virt, PAGE_SIZE};
use kernel64::netdebug::{self, Link};

use crate::irqlock::IrqLock;

/// The card's registers, mapped by the kernel.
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
        let until = crate::clock::monotonic() + 1_000_000;
        while crate::clock::monotonic() < until {
            core::hint::spin_loop();
        }
    }

    /// The counter's time, which goes on with interrupts off, in ticks
    /// of 10 ms (the crate's).
    fn ticks(&mut self) -> u64 {
        crate::clock::monotonic() / 10_000_000
    }
}

struct Net {
    card: e1000::Card<Registers>,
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
/// Pieces not sent because another CPU was sending for too long, or
/// this one already was.
static BUSY: AtomicU64 = AtomicU64::new(0);

/// From the command line: the card found, kept and started, if
/// `netdebug=` asks for it. After the clock and the IOMMU's tables, and
/// before devices are handed to init.
pub fn start(line: Option<&str>) {
    let Some(asked) = line.and_then(netdebug::options) else { return };
    let options = match asked {
        Ok(options) => options,
        Err(why) => {
            kprintln!("[netdebug] {why} - not used");
            return;
        }
    };
    let mut config = crate::arch::pci::Config;
    let devices = crate::arch::pci::scan(&mut config);
    let Some((device, model)) = devices.iter().find_map(|d| e1000::model(d.vendor, d.device).map(|model| (d, model))) else {
        kprintln!("[netdebug] no Intel gigabit card the kernel can drive (82540EM, 82545EM, 82543GC, 82574L): the log stays on the serial port");
        return;
    };
    // The rings are cached memory (below): a card that does not see the
    // CPUs' caches would read old descriptors and write under the caches.
    #[cfg(target_arch = "aarch64")]
    if !crate::arch::pci::coherent() {
        kprintln!("[netdebug] {} {model}: the PCI bus does not see the caches (no dma-coherent) - not used", device.address);
        return;
    }
    let Some((registers, size)) = crate::devices::keep(device) else {
        kprintln!("[netdebug] {} {model}: its registers (BAR 0) are not memory - not used", device.address);
        return;
    };
    let pages = e1000::layout::NEEDED.div_ceil(PAGE_SIZE as usize);
    let Some(physical) = crate::mm::with_frames(|frames| frames.allocate_contiguous(pages)) else {
        kprintln!("[netdebug] no {pages} pages side by side for the card's rings - not used");
        return;
    };
    let base = phys_to_virt(physical).as_mut_ptr::<u8>();
    // SAFETY: just allocated, ours, `pages` pages long.
    unsafe { base.write_bytes(0, pages * PAGE_SIZE as usize) };
    // Through the IOMMU, if there is one: the card reaches these pages
    // and nothing else (no unit: true, untranslated).
    if !crate::iommu::attach(device.address) || !crate::iommu::map_own(device.address, physical.as_u64(), pages as u64) {
        kprintln!("[netdebug] {}: the IOMMU gave the card no room - not used", device.address);
        return;
    }
    let mapped = crate::mm::map_mmio(registers, size);
    let bus = Registers { base: mapped as *mut u8, size: size as usize };
    // SAFETY: the pages above, which only the card and this module use.
    let dma = unsafe { e1000::Dma::new(base, physical.as_u64(), e1000::layout::NEEDED) };
    let card = match e1000::Card::start(bus, dma) {
        Ok(card) => card,
        Err(why) => {
            kprintln!("[netdebug] {} {model}: {why} - not used", device.address);
            return;
        }
    };
    let mac = card.address;
    let link = Link::new(options, mac);
    *NET.lock() = Some(Box::new(Net { card, link, inbox: Box::new([[0; 1536]; 4]), lengths: [0; 4], gdb: Box::new([0; GDB_IN]), gdb_at: 0, gdb_kept: 0 }));
    ON.store(true, Ordering::Release);
    let [a, b, c, d] = options.host;
    kprintln!(
        "[netdebug] {} {model} kept by the kernel, {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} at {}.{}.{}.{}: the log goes to {a}.{b}.{c}.{d}:{} too (UDP)",
        device.address,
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

/// Whether the card is in use.
pub fn on() -> bool {
    ON.load(Ordering::Acquire)
}

/// A piece of the log (console.rs, with every other copy of it). Never
/// waits for long: another CPU sending is waited for up to 1 ms, then
/// the piece is counted lost; this CPU already sending (a fault in the
/// middle, whose report comes here) loses it at once.
pub fn log(bytes: &[u8]) {
    if !on() {
        return;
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
    let Net { card, link, inbox, lengths, gdb, gdb_at, gdb_kept } = net;
    // Received first: the host's answer to the question this boot asked
    // is often the first frame, and the kept log goes out on it.
    loop {
        let mut count = 0;
        card.receive(|frame, _| {
            if let (Some(frame), true) = (frame, count < inbox.len()) {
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
            if let Some(bytes) = link.received(&inbox[at][..lengths[at]], &mut |frame| card.send(frame)) {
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
        Some(bytes) => link.log(bytes, now, &mut |frame| card.send(frame)),
        None => link.ask(now, &mut |frame| card.send(frame)),
    }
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

/// gdb's next byte, if one has come: the card polled first. For the
/// stub (arch/x86_64/gdb.rs), interrupts off.
#[cfg_attr(not(feature = "gdb-stub"), allow(dead_code))]
pub fn gdb_byte() -> Option<u8> {
    hold_for_gdb(|net| {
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
        link.gdb_send(bytes, &mut |frame| card.send(frame))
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

