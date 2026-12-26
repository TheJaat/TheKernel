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
//! gdb's session (k225-rest-2's third review): `netdebug=...,token=HEX`
//! (16 to 32 bytes, as 32 to 64 hex digits) names a secret the host
//! also has; the token itself never goes on the wire. The host says
//! hello with a nonce of its own; the kernel answers with a fresh nonce
//! (HMAC-SHA256 of a counter and the clock under a secret drawn from the
//! kernel's generator when the card was started: no lock taken here,
//! where the stub may have stopped a CPU that holds the generator's);
//! the host proves it has the token with HMAC-SHA256(token, the kernel's
//! nonce || the host's || "taaj-gdb"). Then every datagram, both ways, carries a
//! sequence number and the first 16 bytes of an HMAC-SHA256 over the
//! session's nonce, its direction, the number and the payload, under a
//! key made from the token and both nonces: a datagram with a bad tag, or
//! a number not above the last one taken, is dropped. Five minutes with
//! no good datagram end the session (the host sends an empty one each
//! minute to keep it). Authenticated, not encrypted: what gdb reads
//! of memory crosses the network in the clear. Without a token the kernel does not wait for gdb
//! on the network at all, unless `netdebug=...,insecure` says it may:
//! then the first gdb datagram's MAC is the session's, as before, and
//! anyone on the network who sends first is gdb. `tools/netdebug.py`
//! does the host's half.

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

/// Whether gdb may be waited for over the network (k225-rest-2's third
/// review): with a token (`token=HEX`), every datagram authenticated; or
/// when the command line says `insecure` itself. Nothing is guessed from
/// the machine: a virtual machine's network can be a real one too.
pub fn gdb_over_network_allowed(token: bool, insecure: bool) -> bool {
    token || insecure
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

/// `netdebug=`'s addresses, and gdb's token if one is given (or
/// `insecure`: gdb without one).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options {
    pub ours: [u8; 4],
    pub host: [u8; 4],
    pub port: u16,
    pub token: Option<Token>,
    pub insecure: bool,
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
/// 16 bytes at least (k225-rest-2's fourth review): 128 bits.
pub const TOKEN_MIN: usize = 16;
pub const TOKEN_MAX: usize = 32;

impl Token {
    /// From hex digits: None unless an even 32 to 64 of them.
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

    /// Zeros over this copy's bytes (best effort: the compiler may
    /// have made others).
    fn wipe(&mut self) {
        crate::sha256::wipe(&mut self.bytes);
    }

    /// The secret's bytes: the HMAC's key, never sent.
    fn secret(&self) -> &[u8] {
        &self.bytes[..self.length]
    }
}

/// gdb's session (module docs): the datagrams' first bytes.
pub const HELLO: u8 = b'H';
pub const CHALLENGE: u8 = b'C';
pub const ANSWER: u8 = b'A';
pub const DATA: u8 = b'D';
/// A nonce's bytes, each side's.
pub const NONCE: usize = 16;
/// A datagram's tag: HMAC-SHA256's first 16 bytes (128 bits).
pub const TAG: usize = 16;
/// A data datagram's header: DATA, its number (8 bytes, big-endian), its
/// tag.
pub const DATA_HEADER: usize = 1 + 8 + TAG;
/// What the host's answer is an HMAC of, after the kernel's nonce.
pub const ANSWER_LABEL: &[u8] = b"taaj-gdb";
/// What the session's key is an HMAC of, before the two nonces.
pub const KEY_LABEL: &[u8] = b"taaj-gdb-session";
/// Each direction's byte in a tag, so the kernel's datagrams cannot be
/// sent back to it as the host's.
pub const FROM_HOST: u8 = b'h';
pub const FROM_KERNEL: u8 = b'k';
/// The session ends after this many ticks (100 a second) with no good
/// datagram from the host: five minutes.
pub const SESSION_TIMEOUT: u64 = 5 * 60 * 100;

/// The host's proof that it has the token: HMAC-SHA256(token, the
/// kernel's nonce || the host's || "taaj-gdb"). Both nonces (k225-rest-2's
/// fourth review): an answer to a challenge whose host nonce was changed
/// on the way does not pass.
pub fn answer(token: &Token, kernel_nonce: &[u8; NONCE], host_nonce: &[u8; NONCE]) -> [u8; 32] {
    let mut mac = crate::sha256::Hmac::new(token.secret());
    mac.update(kernel_nonce);
    mac.update(host_nonce);
    mac.update(ANSWER_LABEL);
    mac.finish()
}

/// The session's key: HMAC-SHA256(token, "taaj-gdb-session" || the
/// kernel's nonce || the host's). The host's nonce makes it new for the
/// host too: an old session's datagrams do not pass under it.
pub fn session_key(token: &Token, kernel_nonce: &[u8; NONCE], host_nonce: &[u8; NONCE]) -> [u8; 32] {
    let mut mac = crate::sha256::Hmac::new(token.secret());
    mac.update(KEY_LABEL);
    mac.update(kernel_nonce);
    mac.update(host_nonce);
    mac.finish()
}

/// A data datagram's tag: HMAC-SHA256(key, the session's nonce ||
/// direction || number || payload), its first TAG bytes.
pub fn tag(key: &[u8; 32], nonce: &[u8; NONCE], direction: u8, number: u64, payload: &[u8]) -> [u8; TAG] {
    let mut mac = crate::sha256::Hmac::new(key);
    mac.update(nonce);
    mac.update(&[direction]);
    mac.update(&number.to_be_bytes());
    mac.update(payload);
    let whole = mac.finish();
    let mut tag = [0u8; TAG];
    tag.copy_from_slice(&whole[..TAG]);
    tag
}

/// The command line as the boot log shows it: each `token=`'s value
/// hidden (k225-rest-2's third review), for the log goes to the serial
/// port, the system log, init, and over the network in the clear.
pub fn masked(line: &str) -> Masked<'_> {
    Masked(line)
}

pub struct Masked<'a>(&'a str);

/// What a hidden value is shown as.
pub const HIDDEN: &str = "(hidden)";

impl core::fmt::Display for Masked<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let mut rest = self.0;
        while let Some(at) = rest.find("token=") {
            let (before, after) = rest.split_at(at + "token=".len());
            f.write_str(before)?;
            let end = after.find(|c: char| c == ',' || c.is_ascii_whitespace()).unwrap_or(after.len());
            if end > 0 {
                f.write_str(HIDDEN)?;
            }
            rest = &after[end..];
        }
        f.write_str(rest)
    }
}

/// Whether the line is as long as a loader passes (TheTaaJBoot's menu
/// and the device tree's copy keep 127 bytes): it may have been cut, and
/// its last words lost.
pub fn maybe_cut(line: &str) -> bool {
    line.len() >= abi::COMMAND_LINE_MAX
}

/// The command line's `netdebug=` word: None without one; Err with one
/// that cannot be read, said in the boot log - or that ends a line that
/// may have been cut (`maybe_cut`): a token cut short would still read
/// as one, and then no host's answer would ever pass.
pub fn options(line: &str) -> Option<Result<Options, &'static str>> {
    let value = line.split_ascii_whitespace().find_map(|word| word.strip_prefix("netdebug="))?;
    let last = line.rsplit(|c: char| c.is_ascii_whitespace()).next().unwrap_or("");
    if maybe_cut(line) && last.starts_with("netdebug=") {
        return Some(Err("netdebug: the command line is as long as a loader passes and netdebug= ends it: it may have been cut - put netdebug= first"));
    }
    Some(parse(value))
}

fn parse(value: &str) -> Result<Options, &'static str> {
    let mut parts = value.split(',');
    let ours = parts.next().unwrap_or("");
    let rest = parts.next().ok_or("netdebug=OURS,HOST[:PORT][,token=HEX | ,insecure]: no comma")?;
    let (mut token, mut insecure) = (None, false);
    for extra in parts {
        if let Some(hex) = extra.strip_prefix("token=") {
            if token.is_some() {
                return Err("netdebug: token= twice");
            }
            token = Some(Token::from_hex(hex.as_bytes()).ok_or("netdebug: token= is not 32 to 64 hex digits, an even number")?);
        } else if extra == "insecure" {
            insecure = true;
        } else {
            return Err("netdebug: after HOST[:PORT] only token=HEX or insecure");
        }
    }
    if token.is_some() && insecure {
        return Err("netdebug: token= and insecure together - one or the other");
    }
    let (host, port) = match rest.split_once(':') {
        Some((host, port)) => (host, port.parse::<u16>().ok().filter(|&port| port != 0).ok_or("netdebug: the port is not 1-65535")?),
        None => (rest, LOG_PORT),
    };
    let ours = ipv4(ours).ok_or("netdebug: this machine's address is not a.b.c.d")?;
    let host = ipv4(host).ok_or("netdebug: the host's address is not a.b.c.d")?;
    if ours == host || ours == [0; 4] || host == [0; 4] || host == [255; 4] {
        return Err("netdebug: the two addresses must differ, and neither be 0.0.0.0 nor the host 255.255.255.255");
    }
    Ok(Options { ours, host, port, token, insecure })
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
    /// Where gdb's last good datagram came from: (MAC, port), where its
    /// answers go. With `insecure`, its MAC is the session's: no other's
    /// datagrams are gdb's.
    gdb_peer: Option<([u8; 6], u16)>,
    /// The nonces' secret, from the kernel's generator at `new`, and
    /// their counter: a nonce is HMAC-SHA256(secret, counter || clock),
    /// made with no lock (k225-rest-2's fourth review).
    secret: [u8; 32],
    nonces: u64,
    /// Counted up each time a session begins or ends: the caller's
    /// bytes for gdb from before are then not the new session's.
    pub epoch: u64,
    /// The last hello's nonces, until its answer: one answer each.
    challenge: Option<Challenge>,
    /// gdb's session, once the host has answered (module docs).
    session: Option<Session>,
    /// gdb datagrams dropped: a bad answer or tag, an old number.
    pub refused: u64,
    /// Log bytes lost: the backlog full, or the card's ring.
    pub dropped: u64,
    /// Datagrams of log sent.
    pub sent: u64,
}

/// A hello's nonces: the kernel's, the host's.
#[derive(Clone, Copy)]
struct Challenge {
    kernel: [u8; NONCE],
    host: [u8; NONCE],
}

/// gdb's session: its key, its nonce (the kernel's), the last number
/// taken from the host and sent to it, and when the host last sent a
/// good datagram.
#[derive(Clone, Copy)]
struct Session {
    key: [u8; 32],
    nonce: [u8; NONCE],
    received: u64,
    sent: u64,
    last: u64,
}

impl Link {
    /// `secret`: 32 bytes of the kernel's generator, for the session's
    /// nonces - drawn by the caller, so that no lock is taken on the
    /// stub's way.
    pub fn new(options: Options, mac: [u8; 6], secret: [u8; 32]) -> Link {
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
            secret,
            nonces: 0,
            epoch: 0,
            challenge: None,
            session: None,
            refused: 0,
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

    /// Whether `netdebug=` gave a token, and whether it said `insecure`:
    /// without a copy of the token.
    pub fn gdb_options(&self) -> (bool, bool) {
        (self.options.token.is_some(), self.options.insecure)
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
        let Some(host_mac) = self.host_mac else { return };
        // The addresses only, not a copy of the options and their token
        // (k225-rest-2's fifth review).
        let (ours, host, port) = (self.options.ours, self.options.host, self.options.port);
        for piece in bytes.chunks(PAYLOAD_MAX) {
            let mut frame = [0u8; FRAME_MAX];
            let id = self.next_id();
            let length = udp(&mut frame, self.mac, host_mac, ours, host, LOG_PORT, port, id, piece);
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
    /// address, to GDB_PORT, and of the session (module docs) - given
    /// back. Anything else is not ours. `now`: the caller's ticks.
    pub fn received<'f>(&mut self, frame: &'f [u8], now: u64, send: &mut impl FnMut(&[u8]) -> bool) -> Option<&'f [u8]> {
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
                self.ipv4_received(from, &frame[14..], now, send)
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

    fn ipv4_received<'f>(&mut self, from: [u8; 6], packet: &'f [u8], now: u64, send: &mut impl FnMut(&[u8]) -> bool) -> Option<&'f [u8]> {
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
        if let Some(mut token) = self.options.token {
            // A copy, for `authenticated` borrows the link mutably; wiped
            // after (best effort; k225-rest-2's fifth review).
            let given = self.authenticated(&token, from, source, payload, now, send);
            token.wipe();
            return given;
        }
        match self.options.insecure {
            // `insecure`: the first gdb datagram's MAC is the session's.
            true => {
                if self.gdb_peer.is_some_and(|(mac, _)| mac != from) {
                    return None;
                }
                // Answered to the frame's own sender: no ARP needed first.
                // (The host's MAC is not learnt from it: only ARP says it,
                // and the log keeps waiting for that.)
                self.gdb_peer = Some((from, source));
                Some(payload)
            }
            // Neither: gdb is not taken from this network.
            false => None,
        }
    }

    /// A gdb datagram with a token (module docs): a hello answered with
    /// a challenge, an answer that starts the session, or the session's
    /// data - its payload given back if its number is new and its tag
    /// good.
    fn authenticated<'f>(&mut self, token: &Token, from: [u8; 6], source: u16, payload: &'f [u8], now: u64, send: &mut impl FnMut(&[u8]) -> bool) -> Option<&'f [u8]> {
        self.expire(now);
        match payload.first() {
            Some(&HELLO) if payload.len() == 1 + NONCE => {
                let host: [u8; NONCE] = payload[1..].try_into().ok()?;
                // The same hello again (the host says it each half second
                // until it is answered, and a kernel polled seldom may see
                // several): the same challenge again, so that the answer
                // to it, perhaps on its way, still passes (k225-rest-2's
                // fifth review). Another hello replaces it - not the
                // session: only a good answer does that.
                let kernel = match self.challenge {
                    Some(pending) if pending.host == host => pending.kernel,
                    _ => self.nonce(now),
                };
                self.challenge = Some(Challenge { kernel, host });
                let mut message = [0u8; 1 + 2 * NONCE];
                message[0] = CHALLENGE;
                message[1..1 + NONCE].copy_from_slice(&host);
                message[1 + NONCE..].copy_from_slice(&kernel);
                self.send_to(from, source, &message, send);
                None
            }
            Some(&ANSWER) if payload.len() == 1 + NONCE + 32 => {
                let challenge = self.challenge?;
                if !crate::sha256::same(&payload[1..1 + NONCE], &challenge.kernel) {
                    return None;
                }
                // Any answer to it uses the challenge up, a wrong one too
                // (k225-rest-2's fourth review): one try per hello.
                self.challenge = None;
                if !crate::sha256::same(&payload[1 + NONCE..], &answer(token, &challenge.kernel, &challenge.host)) {
                    self.refused += 1;
                    return None;
                }
                // A live session replaced: its key wiped first.
                if let Some(old) = self.session.as_mut() {
                    crate::sha256::wipe(&mut old.key);
                }
                self.session = Some(Session { key: session_key(token, &challenge.kernel, &challenge.host), nonce: challenge.kernel, received: 0, sent: 0, last: now });
                self.gdb_peer = Some((from, source));
                self.epoch += 1;
                // The kernel's word that it has the token too: the
                // session's first datagram, empty.
                self.send_data(&[], send);
                None
            }
            Some(&DATA) if payload.len() >= DATA_HEADER => {
                let session = self.session.as_mut()?;
                let number = u64::from_be_bytes(payload[1..9].try_into().ok()?);
                let data = &payload[DATA_HEADER..];
                if number <= session.received || !crate::sha256::same(&payload[9..DATA_HEADER], &tag(&session.key, &session.nonce, FROM_HOST, number, data)) {
                    self.refused += 1;
                    return None;
                }
                session.received = number;
                session.last = now;
                self.gdb_peer = Some((from, source));
                Some(data)
            }
            _ => None,
        }
    }

    /// The session ended if the host has sent no good datagram for
    /// SESSION_TIMEOUT ticks.
    fn expire(&mut self, now: u64) {
        if self.session.as_ref().is_some_and(|session| now.wrapping_sub(session.last) > SESSION_TIMEOUT) {
            if let Some(session) = self.session.as_mut() {
                crate::sha256::wipe(&mut session.key);
            }
            self.session = None;
            self.gdb_peer = None;
            self.epoch += 1;
        }
    }

    /// Whether gdb's session is on (with a token), or gdb has a peer
    /// (`insecure`).
    /// The session's time is checked first (`now`: the caller's ticks).
    pub fn gdb_session(&mut self, now: u64) -> bool {
        self.expire(now);
        if self.options.token.is_some() {
            self.session.is_some()
        } else {
            self.gdb_peer.is_some()
        }
    }

    /// A new nonce: HMAC-SHA256(secret, counter || now), its first
    /// NONCE bytes. Never the same twice for one secret (the counter), and
    /// nobody without the secret can foretell it; no lock taken.
    fn nonce(&mut self, now: u64) -> [u8; NONCE] {
        self.nonces += 1;
        let mut mac = crate::sha256::Hmac::new(&self.secret);
        mac.update(&self.nonces.to_be_bytes());
        mac.update(&now.to_be_bytes());
        let mut whole = mac.finish();
        let mut nonce = [0u8; NONCE];
        nonce.copy_from_slice(&whole[..NONCE]);
        crate::sha256::wipe(&mut whole);
        nonce
    }

    /// One datagram of the session's, numbered and tagged, to gdb.
    fn send_data(&mut self, data: &[u8], send: &mut impl FnMut(&[u8]) -> bool) -> bool {
        let (Some(session), Some((mac, port))) = (self.session.as_mut(), self.gdb_peer) else { return false };
        session.sent += 1;
        let mut message = [0u8; PAYLOAD_MAX];
        let data = &data[..data.len().min(PAYLOAD_MAX - DATA_HEADER)];
        message[0] = DATA;
        message[1..9].copy_from_slice(&session.sent.to_be_bytes());
        message[9..DATA_HEADER].copy_from_slice(&tag(&session.key, &session.nonce, FROM_KERNEL, session.sent, data));
        message[DATA_HEADER..DATA_HEADER + data.len()].copy_from_slice(data);
        self.send_to(mac, port, &message[..DATA_HEADER + data.len()], send)
    }

    fn send_to(&mut self, mac: [u8; 6], port: u16, payload: &[u8], send: &mut impl FnMut(&[u8]) -> bool) -> bool {
        let (ours, host) = (self.options.ours, self.options.host);
        let mut frame = [0u8; FRAME_MAX];
        let id = self.next_id();
        let length = udp(&mut frame, self.mac, mac, ours, host, GDB_PORT, port, id, payload);
        send(&frame[..length])
    }

    /// gdb's answer, to whoever sent its last good datagram - in the
    /// session's datagrams with a token; false if there is no session
    /// (or, `insecure`, gdb has sent nothing yet), or the card had no
    /// room. `now`: the caller's ticks.
    pub fn gdb_send(&mut self, data: &[u8], now: u64, send: &mut impl FnMut(&[u8]) -> bool) -> bool {
        if self.options.token.is_some() {
            self.expire(now);
            return self.session.is_some() && data.chunks(PAYLOAD_MAX - DATA_HEADER).all(|piece| self.send_data(piece, send));
        }
        if !self.options.insecure {
            return false;
        }
        let Some((mac, port)) = self.gdb_peer else { return false };
        data.chunks(PAYLOAD_MAX).all(|piece| self.send_to(mac, port, piece, send))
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
