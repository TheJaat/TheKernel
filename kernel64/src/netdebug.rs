//! Debugging over the network (TheTaaJ K225): the kernel's log, and the
//! gdb stub's packets, as UDP datagrams on a network card the kernel
//! keeps for itself - for a PC with no serial port, as Windows' KDNET,
//! Linux's netconsole and kgdboe do.
//!
//! This is the protocol half, on bytes, host-tested: the boot option,
//! the frames (Ethernet, IPv4, UDP, ARP), the host's address found by
//! ARP, the log kept meanwhile, and gdb's datagrams told from the rest.
//! Which card, its rings and when the kernel calls this are the kernel's
//! (`netcons.rs`). Nothing here allocates once the link is made: the log
//! is sent from places that hold locks, interrupt handlers and a stopping
//! kernel included, where the heap may not be taken.
//!
//! The boot option: `netdebug=OURS,HOST[:PORT]` - this machine's IPv4
//! address, and the host's that listens (port 6666 if none is given),
//! on the same network: there is no router here, the host's MAC is
//! asked for by ARP. The log goes from port 6666 to HOST:PORT, a
//! datagram for each piece; gdb's packets come to port 6667 and the
//! answers go back to whoever sent them, from the host's address only.
//! `tools/netdebug.py` on the host prints the log and gives gdb a TCP
//! port (`target remote :PORT`) that it carries over UDP.
//!
//! gdb's session (k225-rest-2's second review): `netdebug=...,token=HEX`
//! (8 to 32 bytes, as 16 to 64 hex digits) names a secret; then only a
//! datagram whose payload starts `taaj-gdb-token:HEX\n` with it starts a
//! session, and only datagrams from that one's MAC are gdb's after it
//! (from the host's address, as every gdb datagram must be). Without a
//! token the first gdb datagram's MAC is the session's for good. The
//! kernel wants a token for gdb unless it runs in a virtual machine
//! (`netcons.rs`).

use alloc::boxed::Box;

pub mod early;

/// The log's source port, and the host's port if the option names none.
pub const LOG_PORT: u16 = 6666;
/// Where gdb's datagrams come in.
pub const GDB_PORT: u16 = 6667;
/// The most log bytes in one datagram: under Ethernet's 1500 with room.
pub const PAYLOAD_MAX: usize = 1400;
/// Ethernet, IPv4 and UDP headers.
pub const HEADERS: usize = 14 + 20 + 8;
/// The biggest frame built here.
pub const FRAME_MAX: usize = HEADERS + PAYLOAD_MAX;
/// Log kept while the host's MAC is not known yet: the start of the
/// boot, before the host has answered. The oldest goes first.
pub const BACKLOG: usize = 32 * 1024;
/// How often the host is asked again, in the caller's ticks (100 a
/// second), while it has not answered.
pub const ASK_EVERY: u64 = 50;

/// Whether gdb may be waited for over the network (k225-rest-2's second
/// review): with a token (`token=HEX`), or in a virtual machine - a test
/// one, whose network is the host's alone. A real machine's network may
/// be anyone's, and without a token the first datagram's sender is gdb.
pub fn gdb_over_network_allowed(token: bool, virtual_machine: bool) -> bool {
    token || virtual_machine
}

/// Whether a card may be given rings in ordinary cached memory
/// (k225-rest-2): its bus or place sees the CPUs' caches. `coherent` and
/// `noncoherent`: the device tree's "dma-coherent" and "dma-noncoherent"
/// for it (its own or a node's above); `by_default`: what the CPU's
/// devices are when neither is said - not on AArch64 (Linux's arm64
/// default), yes on RISC-V (its own default, QEMU's `virt` writes
/// neither) and on a PC.
pub fn sees_caches(by_default: bool, coherent: bool, noncoherent: bool) -> bool {
    coherent || (by_default && !noncoherent)
}

const ETHERNET_IPV4: u16 = 0x0800;
const ETHERNET_ARP: u16 = 0x0806;
const PROTOCOL_UDP: u8 = 17;
const BROADCAST: [u8; 6] = [0xff; 6];

/// `netdebug=`'s addresses, and gdb's token if one is given.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options {
    pub ours: [u8; 4],
    pub host: [u8; 4],
    pub port: u16,
    pub token: Option<Token>,
}

/// gdb's secret, `token=HEX`: its bytes, how many are used.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Token {
    bytes: [u8; TOKEN_MAX],
    length: usize,
}

/// Never printed: a boot log is not a place for it.
impl core::fmt::Debug for Token {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "Token({} bytes)", self.length)
    }
}

/// A token's fewest and most bytes.
pub const TOKEN_MIN: usize = 8;
pub const TOKEN_MAX: usize = 32;
/// What a session's first datagram starts with, before the token's hex
/// digits and a newline.
pub const TOKEN_PREFIX: &[u8] = b"taaj-gdb-token:";

impl Token {
    /// From hex digits: None unless an even 16 to 64 of them.
    pub fn from_hex(text: &[u8]) -> Option<Token> {
        if text.len() % 2 != 0 || !(2 * TOKEN_MIN..=2 * TOKEN_MAX).contains(&text.len()) {
            return None;
        }
        let mut bytes = [0u8; TOKEN_MAX];
        for (n, pair) in text.chunks_exact(2).enumerate() {
            let digit = |d: u8| (d as char).to_digit(16).map(|v| v as u8);
            bytes[n] = digit(pair[0])? << 4 | digit(pair[1])?;
        }
        Some(Token { bytes, length: text.len() / 2 })
    }

    /// Whether `other` is this token, in time that does not depend on
    /// where they first differ.
    fn same(&self, other: &Token) -> bool {
        let mut differ = (self.length ^ other.length) as u8;
        for n in 0..TOKEN_MAX {
            differ |= self.bytes[n] ^ other.bytes[n];
        }
        differ == 0
    }
}

/// The command line's `netdebug=` word: None without one; Err with one
/// that cannot be read, said in the boot log.
pub fn options(line: &str) -> Option<Result<Options, &'static str>> {
    let value = line.split_ascii_whitespace().find_map(|word| word.strip_prefix("netdebug="))?;
    Some(parse(value))
}

fn parse(value: &str) -> Result<Options, &'static str> {
    let (value, token) = match value.split_once(",token=") {
        Some((value, hex)) => (value, Some(Token::from_hex(hex.as_bytes()).ok_or("netdebug: token= is not 16 to 64 hex digits, an even number")?)),
        None => (value, None),
    };
    let (ours, rest) = value.split_once(',').ok_or("netdebug=OURS,HOST[:PORT][,token=HEX]: no comma")?;
    let (host, port) = match rest.split_once(':') {
        Some((host, port)) => (host, port.parse::<u16>().ok().filter(|&port| port != 0).ok_or("netdebug: the port is not 1-65535")?),
        None => (rest, LOG_PORT),
    };
    let ours = ipv4(ours).ok_or("netdebug: this machine's address is not a.b.c.d")?;
    let host = ipv4(host).ok_or("netdebug: the host's address is not a.b.c.d")?;
    if ours == host || ours == [0; 4] || host == [0; 4] || host == [255; 4] {
        return Err("netdebug: the two addresses must differ, and neither be 0.0.0.0 nor the host 255.255.255.255");
    }
    Ok(Options { ours, host, port, token })
}

fn ipv4(text: &str) -> Option<[u8; 4]> {
    let mut address = [0u8; 4];
    let mut parts = text.split('.');
    for byte in &mut address {
        let part = parts.next()?;
        // Plain decimal: "010" is not taken for anything.
        if part.is_empty() || part.len() > 3 || (part.len() > 1 && part.starts_with('0')) {
            return None;
        }
        *byte = part.parse().ok()?;
    }
    parts.next().is_none().then_some(address)
}

/// The Internet checksum of `bytes`, added to `sum` (not yet folded).
fn add(mut sum: u32, bytes: &[u8]) -> u32 {
    let mut pairs = bytes.chunks_exact(2);
    for pair in &mut pairs {
        sum += u32::from(u16::from_be_bytes([pair[0], pair[1]]));
    }
    if let [last] = pairs.remainder() {
        sum += u32::from(*last) << 8;
    }
    sum
}

fn finish(mut sum: u32) -> u16 {
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

/// One link to the host: this machine's addresses, the host's MAC once
/// known, and the log kept until then.
pub struct Link {
    options: Options,
    mac: [u8; 6],
    host_mac: Option<[u8; 6]>,
    /// The host asked for its MAC last at this tick.
    asked: Option<u64>,
    /// IPv4's identification, one a datagram.
    id: u16,
    /// BACKLOG bytes, on the heap: never on a kernel stack.
    backlog: Box<[u8]>,
    /// Where the kept log starts in `backlog`, and how long it is.
    kept_at: usize,
    kept: usize,
    /// The boot's first lines (`early`), said before the card was up:
    /// sent first once the host is known, before the backlog.
    late: Option<Box<early::Boot>>,
    /// Where gdb's last datagram came from: (MAC, port). Its MAC is the
    /// session's: no other's datagrams are gdb's.
    gdb_peer: Option<([u8; 6], u16)>,
    /// Log bytes lost: the backlog full, or the card's ring.
    pub dropped: u64,
    /// Datagrams of log sent.
    pub sent: u64,
}

impl Link {
    pub fn new(options: Options, mac: [u8; 6]) -> Link {
        Link {
            options,
            mac,
            host_mac: None,
            asked: None,
            id: 0,
            backlog: alloc::vec![0; BACKLOG].into_boxed_slice(),
            kept_at: 0,
            kept: 0,
            late: None,
            gdb_peer: None,
            dropped: 0,
            sent: 0,
        }
    }

    /// The boot's first lines, closed, to go before everything else:
    /// given before the host is known (the kernel does so as it makes
    /// the link), they are sent when it answers, ahead of the backlog.
    pub fn late(&mut self, early: Box<early::Boot>) {
        if !early.is_empty() {
            self.late = Some(early);
        }
    }

    pub fn options(&self) -> Options {
        self.options
    }

    /// The host's MAC, once it has answered.
    pub fn host_mac(&self) -> Option<[u8; 6]> {
        self.host_mac
    }

    /// Log bytes: sent now, a datagram for each PAYLOAD_MAX, if the
    /// host's MAC is known; kept otherwise, and the host asked for it
    /// (at most every ASK_EVERY ticks). `send` gives a frame to the card:
    /// false if it had no room, and that piece is counted lost.
    pub fn log(&mut self, bytes: &[u8], now: u64, send: &mut impl FnMut(&[u8]) -> bool) {
        match self.host_mac {
            Some(_) => self.send_log(bytes, send),
            None => {
                self.keep(bytes);
                self.ask(now, send);
            }
        }
    }

    /// The host asked for, if it is time: also called while idle, so a
    /// boot that logs nothing more still finds its host.
    pub fn ask(&mut self, now: u64, send: &mut impl FnMut(&[u8]) -> bool) {
        if self.host_mac.is_some() || self.asked.is_some_and(|at| now.wrapping_sub(at) < ASK_EVERY) {
            return;
        }
        let mut frame = [0u8; 42];
        arp(&mut frame, 1, self.mac, self.options.ours, [0; 6], self.options.host, BROADCAST);
        if send(&frame) {
            self.asked = Some(now);
        }
    }

    fn keep(&mut self, mut bytes: &[u8]) {
        // More than the whole backlog: only its end can be kept.
        if bytes.len() > BACKLOG {
            self.dropped += (bytes.len() - BACKLOG) as u64;
            bytes = &bytes[bytes.len() - BACKLOG..];
        }
        let over = (self.kept + bytes.len()).saturating_sub(BACKLOG);
        if over > 0 {
            self.dropped += over as u64;
            self.kept_at = (self.kept_at + over) % BACKLOG;
            self.kept -= over;
        }
        for &byte in bytes {
            self.backlog[(self.kept_at + self.kept) % BACKLOG] = byte;
            self.kept += 1;
        }
    }

    fn send_log(&mut self, bytes: &[u8], send: &mut impl FnMut(&[u8]) -> bool) {
        let (Some(host_mac), options) = (self.host_mac, self.options) else { return };
        for piece in bytes.chunks(PAYLOAD_MAX) {
            let mut frame = [0u8; FRAME_MAX];
            let id = self.next_id();
            let length = udp(&mut frame, self.mac, host_mac, options.ours, options.host, LOG_PORT, options.port, id, piece);
            if send(&frame[..length]) {
                self.sent += 1;
            } else {
                self.dropped += piece.len() as u64;
            }
        }
    }

    fn next_id(&mut self) -> u16 {
        self.id = self.id.wrapping_add(1);
        self.id
    }

    /// A frame the card received: an ARP question for this machine
    /// answered, the host's answer learnt (and the kept log sent at
    /// once, oldest first), and a datagram for gdb - from the host's
    /// address, to GDB_PORT - given back. Anything else is not ours.
    pub fn received<'f>(&mut self, frame: &'f [u8], send: &mut impl FnMut(&[u8]) -> bool) -> Option<&'f [u8]> {
        if frame.len() < 14 || (frame[0..6] != self.mac && frame[0..6] != BROADCAST) {
            return None;
        }
        match u16::from_be_bytes([frame[12], frame[13]]) {
            ETHERNET_ARP => {
                self.arp_received(&frame[14..], send);
                None
            }
            ETHERNET_IPV4 => {
                let from: [u8; 6] = frame[6..12].try_into().unwrap_or_default();
                self.ipv4_received(from, &frame[14..])
            }
            _ => None,
        }
    }

    fn arp_received(&mut self, packet: &[u8], send: &mut impl FnMut(&[u8]) -> bool) {
        // Ethernet and IPv4 only: htype 1, ptype 0x0800, 6 and 4.
        if packet.len() < 28 || packet[0..6] != [0, 1, 8, 0, 6, 4] {
            return;
        }
        let operation = u16::from_be_bytes([packet[6], packet[7]]);
        let sender_mac: [u8; 6] = packet[8..14].try_into().unwrap_or_default();
        let sender_ip: [u8; 4] = packet[14..18].try_into().unwrap_or_default();
        let target_ip: [u8; 4] = packet[24..28].try_into().unwrap_or_default();
        if sender_ip == self.options.host && (operation == 2 || target_ip == self.options.ours) {
            // The host, answering or asking: either way its MAC.
            let first = self.host_mac.is_none();
            self.host_mac = Some(sender_mac);
            if first {
                self.flush(send);
            }
        }
        if operation == 1 && target_ip == self.options.ours {
            let mut frame = [0u8; 42];
            arp(&mut frame, 2, self.mac, self.options.ours, sender_mac, sender_ip, sender_mac);
            send(&frame);
        }
    }

    /// The kept log, sent now that the host is known: the boot's first
    /// lines (taken, so sent once), then the backlog, oldest first.
    fn flush(&mut self, send: &mut impl FnMut(&[u8]) -> bool) {
        if let Some(late) = self.late.take() {
            // Datagrams filled to PAYLOAD_MAX, as the backlog's are.
            let mut piece = [0u8; PAYLOAD_MAX];
            let mut n = 0;
            late.render(&mut |mut bytes: &[u8]| {
                while !bytes.is_empty() {
                    let take = (PAYLOAD_MAX - n).min(bytes.len());
                    piece[n..n + take].copy_from_slice(&bytes[..take]);
                    n += take;
                    bytes = &bytes[take..];
                    if n == PAYLOAD_MAX {
                        self.send_log(&piece, send);
                        n = 0;
                    }
                }
            });
            if n > 0 {
                self.send_log(&piece[..n], send);
            }
        }
        while self.kept > 0 {
            let mut piece = [0u8; PAYLOAD_MAX];
            let n = self.kept.min(PAYLOAD_MAX);
            for (at, byte) in piece[..n].iter_mut().enumerate() {
                *byte = self.backlog[(self.kept_at + at) % BACKLOG];
            }
            self.kept_at = (self.kept_at + n) % BACKLOG;
            self.kept -= n;
            self.send_log(&piece[..n], send);
        }
    }

    fn ipv4_received<'f>(&mut self, from: [u8; 6], packet: &'f [u8]) -> Option<&'f [u8]> {
        if packet.len() < 20 || packet[0] >> 4 != 4 {
            return None;
        }
        let header = usize::from(packet[0] & 0xf) * 4;
        let total = usize::from(u16::from_be_bytes([packet[2], packet[3]]));
        // Not a piece of a bigger datagram: no flags but DF, offset 0.
        let fragment = u16::from_be_bytes([packet[6], packet[7]]) & 0xbfff;
        if header < 20 || total < header + 8 || total > packet.len() || fragment != 0 || packet[9] != PROTOCOL_UDP {
            return None;
        }
        if packet[12..16] != self.options.host || packet[16..20] != self.options.ours || finish(add(0, &packet[..header])) != 0 {
            return None;
        }
        let datagram = &packet[header..total];
        let (source, target) = (u16::from_be_bytes([datagram[0], datagram[1]]), u16::from_be_bytes([datagram[2], datagram[3]]));
        let length = usize::from(u16::from_be_bytes([datagram[4], datagram[5]]));
        if target != GDB_PORT || length < 8 || length > datagram.len() {
            return None;
        }
        // Its checksum, if it has one (0: none, which IPv4 allows).
        if u16::from_be_bytes([datagram[6], datagram[7]]) != 0 {
            let pseudo = add(add(add(0, &packet[12..20]), &[0, PROTOCOL_UDP]), &(length as u16).to_be_bytes());
            if finish(add(pseudo, &datagram[..length])) != 0 {
                return None;
            }
        }
        let payload = &datagram[8..length];
        // The session (module docs): a token's datagram starts one, from
        // its sender's MAC; after that only that MAC's are gdb's.
        let payload = match (self.options.token, payload.strip_prefix(TOKEN_PREFIX)) {
            (Some(token), Some(rest)) => {
                let end = rest.iter().position(|&b| b == b'\n')?;
                if !Token::from_hex(&rest[..end]).is_some_and(|given| token.same(&given)) {
                    return None;
                }
                &rest[end + 1..]
            }
            (Some(_), None) => {
                self.gdb_peer.filter(|&(mac, _)| mac == from)?;
                payload
            }
            (None, _) => {
                if self.gdb_peer.is_some_and(|(mac, _)| mac != from) {
                    return None;
                }
                payload
            }
        };
        // Answered to the frame's own sender: no ARP needed first. (The
        // host's MAC is not learnt from it: only ARP says it, and the log
        // keeps waiting for that.)
        self.gdb_peer = Some((from, source));
        Some(payload)
    }

    /// gdb's answer, to whoever sent its last datagram; false if gdb has
    /// sent nothing yet, or the card had no room.
    pub fn gdb_send(&mut self, data: &[u8], send: &mut impl FnMut(&[u8]) -> bool) -> bool {
        let Some((mac, port)) = self.gdb_peer else { return false };
        let options = self.options;
        data.chunks(PAYLOAD_MAX).all(|piece| {
            let mut frame = [0u8; FRAME_MAX];
            let id = self.next_id();
            let length = udp(&mut frame, self.mac, mac, options.ours, options.host, GDB_PORT, port, id, piece);
            send(&frame[..length])
        })
    }
}

/// An ARP packet in an Ethernet frame (42 bytes; the card pads to 60).
fn arp(frame: &mut [u8; 42], operation: u16, mac: [u8; 6], ip: [u8; 4], target_mac: [u8; 6], target_ip: [u8; 4], to: [u8; 6]) {
    frame[0..6].copy_from_slice(&to);
    frame[6..12].copy_from_slice(&mac);
    frame[12..14].copy_from_slice(&ETHERNET_ARP.to_be_bytes());
    frame[14..20].copy_from_slice(&[0, 1, 8, 0, 6, 4]);
    frame[20..22].copy_from_slice(&operation.to_be_bytes());
    frame[22..28].copy_from_slice(&mac);
    frame[28..32].copy_from_slice(&ip);
    frame[32..38].copy_from_slice(&target_mac);
    frame[38..42].copy_from_slice(&target_ip);
}

/// A UDP datagram in IPv4 in Ethernet, written into `frame`: its length.
#[allow(clippy::too_many_arguments)]
fn udp(frame: &mut [u8; FRAME_MAX], from_mac: [u8; 6], to_mac: [u8; 6], from: [u8; 4], to: [u8; 4], source: u16, target: u16, id: u16, payload: &[u8]) -> usize {
    let payload = &payload[..payload.len().min(PAYLOAD_MAX)];
    let udp_length = 8 + payload.len();
    let total = 20 + udp_length;
    frame[0..6].copy_from_slice(&to_mac);
    frame[6..12].copy_from_slice(&from_mac);
    frame[12..14].copy_from_slice(&ETHERNET_IPV4.to_be_bytes());
    let ip = &mut frame[14..34];
    ip.copy_from_slice(&[0x45, 0, 0, 0, 0, 0, 0x40, 0, 64, PROTOCOL_UDP, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    ip[2..4].copy_from_slice(&(total as u16).to_be_bytes());
    ip[4..6].copy_from_slice(&id.to_be_bytes());
    ip[12..16].copy_from_slice(&from);
    ip[16..20].copy_from_slice(&to);
    let checksum = finish(add(0, ip));
    ip[10..12].copy_from_slice(&checksum.to_be_bytes());
    let header = &mut frame[34..42];
    header[0..2].copy_from_slice(&source.to_be_bytes());
    header[2..4].copy_from_slice(&target.to_be_bytes());
    header[4..6].copy_from_slice(&(udp_length as u16).to_be_bytes());
    header[6..8].copy_from_slice(&[0, 0]);
    frame[42..42 + payload.len()].copy_from_slice(payload);
    let pseudo = add(add(add(add(0, &from), &to), &[0, PROTOCOL_UDP]), &(udp_length as u16).to_be_bytes());
    // 0 means "no checksum": a sum of 0 is sent as all ones (RFC 768).
    let checksum = match finish(add(pseudo, &frame[34..42 + payload.len()])) {
        0 => 0xffff,
        sum => sum,
    };
    frame[40..42].copy_from_slice(&checksum.to_be_bytes());
    HEADERS + payload.len()
}

#[cfg(test)]
mod tests;
