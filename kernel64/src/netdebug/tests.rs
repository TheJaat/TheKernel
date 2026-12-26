//! K225's protocol half, against a host that is simulated byte by byte.

use super::*;
use std::vec::Vec;
use std::string::String;
use std::format;

const MAC: [u8; 6] = [0x52, 0x54, 0, 0x12, 0x34, 0x56];
const HOST_MAC: [u8; 6] = [0x52, 0x55, 10, 0, 2, 2];
const OURS: [u8; 4] = [10, 0, 2, 15];
const HOST: [u8; 4] = [10, 0, 2, 2];

fn wanted() -> Options {
    Options { ours: OURS, host: HOST, port: 7000, token: None, insecure: false }
}

/// The nonces' secret, in the tests (the kernel draws its own).
const NONCE_SECRET: [u8; 32] = [0x11; 32];

fn new_link() -> Box<Link> {
    Box::new(Link::new(wanted(), MAC, NONCE_SECRET))
}

fn insecure_link() -> Box<Link> {
    Box::new(Link::new(Options { insecure: true, ..wanted() }, MAC, NONCE_SECRET))
}

/// What the card was given.
#[derive(Default)]
struct Wire {
    frames: Vec<Vec<u8>>,
    /// The card's room: frames it takes before it says it is full.
    room: Option<usize>,
}

impl Wire {
    fn send(&mut self) -> impl FnMut(&[u8]) -> bool + '_ {
        |frame| {
            if self.room == Some(0) {
                return false;
            }
            if let Some(room) = self.room.as_mut() {
                *room -= 1;
            }
            self.frames.push(frame.to_vec());
            true
        }
    }
}

/// The host's view of a log datagram: checked as a real stack would,
/// then its payload.
fn host_reads(frame: &[u8]) -> (u16, u16, Vec<u8>) {
    assert_eq!(&frame[0..6], &HOST_MAC, "not to the host's MAC");
    assert_eq!(&frame[6..12], &MAC);
    assert_eq!(&frame[12..14], &[8, 0]);
    let ip = &frame[14..34];
    assert_eq!(ip[0], 0x45);
    assert_eq!(finish(add(0, ip)), 0, "IPv4 header checksum wrong");
    assert_eq!(ip[9], 17);
    assert_eq!(&ip[12..16], &OURS);
    assert_eq!(&ip[16..20], &HOST);
    let total = usize::from(u16::from_be_bytes([ip[2], ip[3]]));
    assert_eq!(total, frame.len() - 14);
    let udp = &frame[34..];
    let length = usize::from(u16::from_be_bytes([udp[4], udp[5]]));
    assert_eq!(length, udp.len());
    assert_ne!(u16::from_be_bytes([udp[6], udp[7]]), 0, "no UDP checksum");
    let pseudo = add(add(add(0, &OURS), &HOST), &[0, 17]);
    let pseudo = add(pseudo, &(length as u16).to_be_bytes());
    assert_eq!(finish(add(pseudo, udp)), 0, "UDP checksum wrong");
    (u16::from_be_bytes([udp[0], udp[1]]), u16::from_be_bytes([udp[2], udp[3]]), udp[8..].to_vec())
}

fn host_arp(operation: u16, target_mac: [u8; 6], to: [u8; 6]) -> Vec<u8> {
    let mut frame = [0u8; 42];
    arp(&mut frame, operation, HOST_MAC, HOST, target_mac, OURS, to);
    let mut frame = frame.to_vec();
    frame.resize(60, 0); // as a card pads it
    frame
}

/// A datagram from the host to us.
fn host_udp(source: u16, target: u16, payload: &[u8], checksum: bool) -> Vec<u8> {
    let mut frame = [0u8; FRAME_MAX];
    let length = udp(&mut frame, HOST_MAC, MAC, HOST, OURS, source, target, 9, payload);
    if !checksum {
        frame[40..42].copy_from_slice(&[0, 0]);
    }
    frame[..length].to_vec()
}

fn learnt(link: &mut Link) {
    let mut wire = Wire::default();
    link.received(&host_arp(2, MAC, MAC), 0, &mut wire.send());
    assert_eq!(link.host_mac(), Some(HOST_MAC));
}

#[test]
fn options_read_from_the_command_line() {
    assert_eq!(options("selftest=quick"), None);
    assert_eq!(options("a netdebug=10.0.2.15,10.0.2.2:7000 b"), Some(Ok(wanted())));
    assert_eq!(options("netdebug=10.0.2.15,10.0.2.2"), Some(Ok(Options { port: LOG_PORT, ..wanted() })));
    assert_eq!(options("netdebug=10.0.2.15,10.0.2.2:7000,insecure"), Some(Ok(Options { insecure: true, ..wanted() })));
    for bad in [
        "netdebug=",
        "netdebug=10.0.2.15",
        "netdebug=10.0.2.15,10.0.2.2:0",
        "netdebug=10.0.2.15,10.0.2.2:65536",
        "netdebug=10.0.2.15,10.0.2.2:x",
        "netdebug=10.0.2,10.0.2.2",
        "netdebug=10.0.2.15.1,10.0.2.2",
        "netdebug=10.0.2.256,10.0.2.2",
        "netdebug=10.0.2.015,10.0.2.2",
        "netdebug=10.0.2.15,10.0.2.15",
        "netdebug=0.0.0.0,10.0.2.2",
        "netdebug=10.0.2.15,255.255.255.255",
        "netdebug=10.0.2.15,10.0.2.2,token=0011223344556",
        "netdebug=10.0.2.15,10.0.2.2,token=00112233445566",
        "netdebug=10.0.2.15,10.0.2.2,token=0011223344556677x8",
        // 15 bytes: under TOKEN_MIN, 16 since the fourth review (and 8, the old least).
        "netdebug=10.0.2.15,10.0.2.2,token=00112233445566778899aabbccddee",
        "netdebug=10.0.2.15,10.0.2.2,token=0011223344556677",
        "netdebug=10.0.2.15,10.0.2.2,token=",
        "netdebug=10.0.2.15,10.0.2.2,token=00112233445566778899aabbccddeeff,insecure",
        "netdebug=10.0.2.15,10.0.2.2,insecure,token=00112233445566778899aabbccddeeff",
        "netdebug=10.0.2.15,10.0.2.2,token=00112233445566778899aabbccddeeff,token=00112233445566778899aabbccddeeff",
        "netdebug=10.0.2.15,10.0.2.2,secure",
        "netdebug=10.0.2.15,10.0.2.2,",
    ] {
        assert!(matches!(options(bad), Some(Err(_))), "{bad} was taken");
    }
}

#[test]
fn the_host_is_asked_first_and_the_log_kept_until_it_answers() {
    let mut link = new_link();
    let mut wire = Wire::default();
    link.log(b"[kernel] one\n", 0, &mut wire.send());
    link.log(b"[kernel] two\n", 10, &mut wire.send());
    // One question, broadcast, for the host's address; not again before
    // ASK_EVERY ticks.
    assert_eq!(wire.frames.len(), 1);
    let question = &wire.frames[0];
    assert_eq!(&question[0..6], &BROADCAST);
    assert_eq!(&question[12..14], &[8, 6]);
    assert_eq!(&question[20..22], &[0, 1]);
    assert_eq!(&question[28..32], &OURS);
    assert_eq!(&question[38..42], &HOST);
    link.ask(ASK_EVERY - 1, &mut wire.send());
    assert_eq!(wire.frames.len(), 1);
    link.ask(ASK_EVERY, &mut wire.send());
    assert_eq!(wire.frames.len(), 2, "asked again after ASK_EVERY");

    // The answer: the kept log, oldest first, at once.
    wire.frames.clear();
    assert_eq!(link.received(&host_arp(2, MAC, MAC), 0, &mut wire.send()), None);
    let text: Vec<u8> = wire.frames.iter().flat_map(|frame| host_reads(frame).2).collect();
    assert_eq!(text, b"[kernel] one\n[kernel] two\n");
    let (source, target, _) = host_reads(&wire.frames[0]);
    assert_eq!((source, target), (LOG_PORT, 7000));
    // From now on sent as it comes, and nobody is asked.
    wire.frames.clear();
    link.log(b"three\n", 500, &mut wire.send());
    link.ask(1000, &mut wire.send());
    assert_eq!(wire.frames.len(), 1);
    assert_eq!(host_reads(&wire.frames[0]).2, b"three\n");
    assert_eq!((link.sent, link.dropped), (2, 0));
}

#[test]
fn a_full_backlog_loses_its_oldest_bytes_and_counts_them() {
    let mut link = new_link();
    let mut wire = Wire { room: Some(0), ..Wire::default() };
    let line: Vec<u8> = (0..1000u32).map(|n| b'a' + (n % 26) as u8).collect();
    for _ in 0..40 {
        link.log(&line, 0, &mut wire.send());
    }
    assert_eq!(link.dropped, 40 * 1000 - BACKLOG as u64);
    // One piece bigger than the whole backlog: only its end kept.
    let big: Vec<u8> = (0..BACKLOG as u32 + 10).map(|n| (n % 251) as u8).collect();
    link.log(&big, 0, &mut wire.send());
    assert_eq!(link.dropped, 40 * 1000 + 10);
    let mut wire = Wire::default();
    learnt_with(&mut link, &mut wire);
    let text: Vec<u8> = wire.frames.iter().flat_map(|frame| host_reads(frame).2).collect();
    assert_eq!(text, &big[10..], "the newest BACKLOG bytes, in order");
    assert!(wire.frames.iter().all(|frame| frame.len() <= FRAME_MAX));
}

fn learnt_with(link: &mut Link, wire: &mut Wire) {
    link.received(&host_arp(2, MAC, MAC), 0, &mut wire.send());
}

#[test]
fn a_long_piece_goes_in_datagrams_of_payload_max() {
    let mut link = new_link();
    learnt(&mut link);
    let mut wire = Wire::default();
    let text: Vec<u8> = (0..3000u32).map(|n| (n % 256) as u8).collect();
    link.log(&text, 0, &mut wire.send());
    let sizes: Vec<usize> = wire.frames.iter().map(|frame| host_reads(frame).2.len()).collect();
    assert_eq!(sizes, [PAYLOAD_MAX, PAYLOAD_MAX, 3000 - 2 * PAYLOAD_MAX]);
    let back: Vec<u8> = wire.frames.iter().flat_map(|frame| host_reads(frame).2).collect();
    assert_eq!(back, text);
    // Each its own IPv4 identification.
    let ids: Vec<u16> = wire.frames.iter().map(|frame| u16::from_be_bytes([frame[18], frame[19]])).collect();
    assert!(ids.windows(2).all(|pair| pair[0] != pair[1]));
}

#[test]
fn a_full_ring_loses_the_piece_not_the_kernel() {
    let mut link = new_link();
    learnt(&mut link);
    let mut wire = Wire { room: Some(1), ..Wire::default() };
    link.log(&[b'x'; 2 * PAYLOAD_MAX + 5], 0, &mut wire.send());
    assert_eq!(wire.frames.len(), 1);
    assert_eq!((link.sent, link.dropped), (1, PAYLOAD_MAX as u64 + 5));
}

#[test]
fn arp_questions_for_this_machine_are_answered_and_others_not() {
    let mut link = new_link();
    let mut wire = Wire::default();
    link.received(&host_arp(1, [0; 6], BROADCAST), 0, &mut wire.send());
    assert_eq!(wire.frames.len(), 1);
    let answer = &wire.frames[0];
    assert_eq!(&answer[0..6], &HOST_MAC);
    assert_eq!(&answer[20..22], &[0, 2]);
    assert_eq!(&answer[22..28], &MAC);
    assert_eq!(&answer[28..32], &OURS);
    assert_eq!(&answer[32..38], &HOST_MAC);
    assert_eq!(&answer[38..42], &HOST);
    // The host asking also told its own MAC.
    assert_eq!(link.host_mac(), Some(HOST_MAC));

    // For another address, or from another machine: nothing.
    let mut other = new_link();
    let mut wire = Wire::default();
    let mut question = host_arp(1, [0; 6], BROADCAST);
    question[38..42].copy_from_slice(&[10, 0, 2, 16]);
    other.received(&question, 0, &mut wire.send());
    let mut stranger = host_arp(2, MAC, MAC);
    stranger[28..32].copy_from_slice(&[10, 0, 2, 3]);
    other.received(&stranger, 0, &mut wire.send());
    assert!(wire.frames.is_empty());
    assert_eq!(other.host_mac(), None, "a stranger was taken for the host");
    // A frame for another MAC, or cut short: not looked at.
    let mut elsewhere = host_arp(2, MAC, MAC);
    elsewhere[0..6].copy_from_slice(&[2, 2, 2, 2, 2, 2]);
    other.received(&elsewhere, 0, &mut wire.send());
    other.received(&host_arp(2, MAC, MAC)[..20], 0, &mut wire.send());
    assert_eq!(other.host_mac(), None);
}

#[test]
fn gdbs_datagrams_are_told_from_the_rest_and_answered() {
    // The host's MAC not asked for yet: gdb's datagram is answered all
    // the same, to the frame's sender. (`insecure`: the datagrams as
    // they are.)
    let mut link = insecure_link();
    let mut wire = Wire::default();
    // Before gdb has said anything there is nobody to answer.
    assert!(!link.gdb_send(b"+", 0, &mut wire.send()));
    let packet = b"$qSupported#37";
    assert_eq!(link.received(&host_udp(40000, GDB_PORT, packet, true), 0, &mut wire.send()), Some(&packet[..]));
    assert_eq!(link.received(&host_udp(40000, GDB_PORT, packet, false), 0, &mut wire.send()), Some(&packet[..]), "no checksum is allowed");
    // To another port, a damaged checksum, from another address, cut:
    // not gdb's.
    assert_eq!(link.received(&host_udp(40000, LOG_PORT, packet, true), 0, &mut wire.send()), None);
    let mut damaged = host_udp(40000, GDB_PORT, packet, true);
    let last = damaged.len() - 1;
    damaged[last] ^= 1;
    assert_eq!(link.received(&damaged, 0, &mut wire.send()), None);
    let mut stranger = host_udp(40000, GDB_PORT, packet, true);
    stranger[26..30].copy_from_slice(&[10, 0, 2, 3]);
    assert_eq!(link.received(&stranger, 0, &mut wire.send()), None);
    let whole = host_udp(40000, GDB_PORT, packet, true);
    assert_eq!(link.received(&whole[..whole.len() - 3], 0, &mut wire.send()), None);
    let mut piece = host_udp(40000, GDB_PORT, packet, true);
    piece[20] = 0x20; // more fragments
    assert_eq!(link.received(&piece, 0, &mut wire.send()), None);

    // The answer goes back to gdb's port, from GDB_PORT.
    assert!(link.gdb_send(b"$OK#9a", 0, &mut wire.send()));
    let (source, target, payload) = host_reads(wire.frames.last().unwrap());
    assert_eq!((source, target, payload.as_slice()), (GDB_PORT, 40000, &b"$OK#9a"[..]));
    assert_eq!(link.host_mac(), None, "the log's host is known by ARP only");
}

#[test]
fn checksums_are_the_internets() {
    // RFC 1071's example: 0001 f203 f4f5 f6f7 sums to ddf2, sent as 220d.
    assert_eq!(finish(add(0, &[0x00, 0x01, 0xf2, 0x03, 0xf4, 0xf5, 0xf6, 0xf7])), 0x220d);
    // An odd length counts its last byte as the high one.
    assert_eq!(finish(add(0, &[0x01])), !0x0100);
}

#[test]
fn the_boots_first_lines_go_first_marked_and_once() {
    let mut link = new_link();
    let mut early = Box::new(early::Boot::new());
    early.keep(b"\nHello from TheTaaJ!\n[cpu] GDT loaded\n");
    early.close();
    link.late(early);
    let mut wire = Wire::default();
    // Said once the card was up, before the host answered: the backlog.
    link.log(b"[netdebug] kept by the kernel\n", 0, &mut wire.send());
    wire.frames.clear();
    link.received(&host_arp(2, MAC, MAC), 0, &mut wire.send());
    let text: Vec<u8> = wire.frames.iter().flat_map(|frame| host_reads(frame).2).collect();
    assert_eq!(String::from_utf8(text).unwrap(), "[late] \n[late] Hello from TheTaaJ!\n[late] [cpu] GDT loaded\n[netdebug] kept by the kernel\n");
    // The host answering again (it asks for ours, or answers a second
    // question) sends nothing again.
    wire.frames.clear();
    link.received(&host_arp(1, [0; 6], BROADCAST), 0, &mut wire.send());
    link.received(&host_arp(2, MAC, MAC), 0, &mut wire.send());
    assert!(wire.frames.iter().all(|frame| &frame[12..14] == &[8, 6]), "only ARP: the late lines were sent once");
}

#[test]
fn many_late_lines_fill_whole_datagrams() {
    let mut link = new_link();
    let mut early = Box::new(early::Boot::new());
    let mut said = String::new();
    for n in 0..300 {
        said.push_str(&format!("[boot] line {n}\n"));
    }
    early.keep(said.as_bytes());
    early.close();
    link.late(early);
    let mut wire = Wire::default();
    learnt_with(&mut link, &mut wire);
    let sizes: Vec<usize> = wire.frames.iter().map(|frame| host_reads(frame).2.len()).collect();
    assert!(sizes.len() > 2);
    assert!(sizes[..sizes.len() - 1].iter().all(|&size| size == PAYLOAD_MAX), "{sizes:?}");
    let text = String::from_utf8(wire.frames.iter().flat_map(|frame| host_reads(frame).2).collect()).unwrap();
    let back: String = text.lines().map(|line| format!("{}\n", line.strip_prefix("[late] ").unwrap())).collect();
    assert_eq!(back, said);
}

#[test]
fn an_empty_start_sends_nothing() {
    let mut link = new_link();
    let mut early = Box::new(early::Boot::new());
    early.close();
    link.late(early);
    let mut wire = Wire::default();
    learnt_with(&mut link, &mut wire);
    assert!(wire.frames.is_empty());
}

#[test]
fn rings_go_in_cached_memory_only_where_the_card_sees_the_caches() {
    // AArch64: only when the tree says so.
    assert!(!sees_caches(false, false, false), "AArch64, nothing said");
    assert!(sees_caches(false, true, false), "AArch64, dma-coherent");
    assert!(!sees_caches(false, false, true), "AArch64, dma-noncoherent");
    // RISC-V: unless the tree says otherwise.
    assert!(sees_caches(true, false, false), "RISC-V, nothing said");
    assert!(!sees_caches(true, false, true), "RISC-V, dma-noncoherent");
    assert!(sees_caches(true, true, false), "RISC-V, dma-coherent");
}

const SECRET: &[u8] = b"00112233445566778899aabbccddeeff";

fn token() -> Token {
    Token::from_hex(SECRET).unwrap()
}

fn link_with_token() -> Box<Link> {
    Box::new(Link::new(Options { token: Some(token()), ..wanted() }, MAC, NONCE_SECRET))
}

fn from_mac(mut frame: Vec<u8>, mac: [u8; 6]) -> Vec<u8> {
    frame[6..12].copy_from_slice(&mac);
    frame
}

#[test]
fn a_token_on_the_command_line_is_read_and_never_shown() {
    let read = options("netdebug=10.0.2.15,10.0.2.2:7000,token=00112233445566778899AABBCCDDEEFF").unwrap().unwrap();
    assert_eq!((read.ours, read.host, read.port, read.insecure), (OURS, HOST, 7000, false));
    assert_eq!(read.token, Some(token()));
    assert!(!format!("{read:?}").contains("0011"), "{read:?}");
    assert_eq!(options("netdebug=10.0.2.15,10.0.2.2,token=00112233445566778899aabbccddeeff").unwrap().unwrap().port, LOG_PORT);
}

/// The line the boot log prints (k225-rest-2's third review): what the
/// kernel's `command line` line and init's copy are made of.
#[test]
fn the_printed_command_line_hides_the_token() {
    let line = "recovery netdebug=10.0.2.15,10.0.2.2:7000,token=00112233445566778899aabbccddeeff aslr=off";
    let printed = format!("  command line   {}", masked(line));
    assert_eq!(printed, "  command line   recovery netdebug=10.0.2.15,10.0.2.2:7000,token=(hidden) aslr=off");
    assert!(!printed.contains("0011"));
    // Wherever it is in the word, and at the line's end; every one.
    assert_eq!(format!("{}", masked("netdebug=10.0.2.15,10.0.2.2,token=00112233445566778899")), "netdebug=10.0.2.15,10.0.2.2,token=(hidden)");
    assert_eq!(format!("{}", masked("netdebug=1.2.3.4,token=aa,5.6.7.8 token=bb\ttoken=cc")), "netdebug=1.2.3.4,token=(hidden),5.6.7.8 token=(hidden)\ttoken=(hidden)");
    // A line with none, or an empty one, as it was.
    assert_eq!(format!("{}", masked("recovery aslr=off")), "recovery aslr=off");
    assert_eq!(format!("{}", masked("token= x")), "token= x");
    // Never longer than the line for a token of 16 digits or more: init's
    // copy is cut to the same room.
    let long = format!("netdebug=10.0.2.15,10.0.2.2,token={}", "0".repeat(16));
    assert!(format!("{}", masked(&long)).len() <= long.len());
}

#[test]
fn a_line_that_may_have_been_cut_does_not_end_in_netdebug() {
    let word = "netdebug=10.0.2.15,10.0.2.2:7000,token=00112233445566778899aabbccddeeff";
    let padding = "x".repeat(abi::COMMAND_LINE_MAX - word.len() - 1);
    // 127 bytes, netdebug= last: maybe cut, refused.
    let cut = format!("{padding} {word}");
    assert_eq!(cut.len(), abi::COMMAND_LINE_MAX);
    assert!(maybe_cut(&cut));
    assert!(matches!(options(&cut), Some(Err(why)) if why.contains("cut")), "{:?}", options(&cut));
    // The same with netdebug= first: taken.
    let first = format!("{word} {padding}");
    assert!(maybe_cut(&first));
    assert_eq!(options(&first).unwrap().unwrap().token, Some(token()));
    // A byte shorter: not cut, taken where it is.
    let shorter = format!("{} {word}", &padding[1..]);
    assert!(!maybe_cut(&shorter));
    assert_eq!(options(&shorter).unwrap().unwrap().token, Some(token()));
}

/// Python's hmac and hashlib, as tools/netdebug.py computes them, for the
/// same token and nonces: the two halves agree.
#[test]
fn the_sessions_hmacs_are_the_hosts() {
    let kernel: [u8; NONCE] = core::array::from_fn(|n| n as u8);
    let host: [u8; NONCE] = core::array::from_fn(|n| 16 + n as u8);
    let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    // Both nonces in the answer (k225-rest-2's fourth review).
    assert_eq!(hex(&answer(&token(), &kernel, &host)), "50d24a81657a63bbd838a53c5545dbd48524d0ab99b2683cb0800a54ea2f9e99");
    let key = session_key(&token(), &kernel, &host);
    assert_eq!(hex(&key), "b82266edab534936404d685b2a0bf3bbd37a90689123a95014425af3e0bc87f1");
    assert_eq!(hex(&tag(&key, &kernel, FROM_HOST, 7, b"$g#67")), "fc1552fdab468ed0bb236ce9e70bd66b");
}

/// The host's half, as netdebug.py does it.
struct Host {
    nonce: [u8; NONCE],
    kernel: [u8; NONCE],
    key: [u8; 32],
    sent: u64,
    received: u64,
}

impl Host {
    fn hello(nonce: u8) -> (Host, Vec<u8>) {
        let host = Host { nonce: [nonce; NONCE], kernel: [0; NONCE], key: [0; 32], sent: 0, received: 0 };
        let message = [&[HELLO][..], &host.nonce].concat();
        (host, message)
    }

    /// The kernel's challenge read; the answer.
    fn answer(&mut self, challenge: &[u8], token: &Token) -> Vec<u8> {
        assert_eq!(challenge.len(), 1 + 2 * NONCE);
        assert_eq!(challenge[0], CHALLENGE);
        assert_eq!(&challenge[1..1 + NONCE], &self.nonce, "the host's nonce sent back");
        self.kernel.copy_from_slice(&challenge[1 + NONCE..]);
        self.key = session_key(token, &self.kernel, &self.nonce);
        [&[ANSWER][..], &self.kernel, &answer(token, &self.kernel, &self.nonce)].concat()
    }

    fn data(&mut self, payload: &[u8]) -> Vec<u8> {
        self.sent += 1;
        self.numbered(self.sent, payload)
    }

    fn numbered(&self, number: u64, payload: &[u8]) -> Vec<u8> {
        [&[DATA][..], &number.to_be_bytes(), &tag(&self.key, &self.kernel, FROM_HOST, number, payload), payload].concat()
    }

    /// The kernel's datagram checked as netdebug.py does: its payload.
    fn read(&mut self, message: &[u8]) -> Vec<u8> {
        assert_eq!(message[0], DATA);
        let number = u64::from_be_bytes(message[1..9].try_into().unwrap());
        assert!(number > self.received, "the kernel's numbers go up");
        assert_eq!(&message[9..DATA_HEADER], &tag(&self.key, &self.kernel, FROM_KERNEL, number, &message[DATA_HEADER..]), "the kernel's tag");
        self.received = number;
        message[DATA_HEADER..].to_vec()
    }
}

/// A session begun as the host begins it: hello, challenge, answer, the
/// kernel's first datagram checked.
fn session(link: &mut Link, now: u64) -> Host {
    let mut wire = Wire::default();
    let (mut host, hello) = Host::hello(0x5a);
    assert_eq!(link.received(&host_udp(40000, GDB_PORT, &hello, true), now, &mut wire.send()), None);
    let (source, target, challenge) = host_reads(wire.frames.last().unwrap());
    assert_eq!((source, target), (GDB_PORT, 40000));
    let answer = host.answer(&challenge, &token());
    wire.frames.clear();
    assert_eq!(link.received(&host_udp(40000, GDB_PORT, &answer, true), now, &mut wire.send()), None);
    assert_eq!(wire.frames.len(), 1, "the kernel's word that the session is on");
    assert_eq!(host.read(&host_reads(&wire.frames[0]).2), b"");
    assert!(link.gdb_session(now));
    host
}

#[test]
fn with_a_token_the_host_proves_it_and_every_datagram_is_tagged() {
    let mut link = link_with_token();
    let mut wire = Wire::default();
    let packet = b"$qSupported#37";
    // Before a session: plain datagrams, the old round's token line, data
    // with no session - none of them gdb's, and nobody to answer.
    assert_eq!(link.received(&host_udp(40000, GDB_PORT, packet, true), 0, &mut wire.send()), None);
    let old = [&b"taaj-gdb-token:"[..], SECRET, b"\n", packet].concat();
    assert_eq!(link.received(&host_udp(40000, GDB_PORT, &old, true), 0, &mut wire.send()), None);
    assert!(!link.gdb_send(b"+", 0, &mut wire.send()));
    assert!(!link.gdb_session(0));
    let mut host = session(&mut link, 0);
    // The session's data, both ways.
    let data = host.data(packet);
    assert_eq!(link.received(&host_udp(40000, GDB_PORT, &data, true), 1, &mut wire.send()), Some(&packet[..]));
    wire.frames.clear();
    assert!(link.gdb_send(b"$OK#9a", 1, &mut wire.send()));
    assert_eq!(host.read(&host_reads(&wire.frames[0]).2), b"$OK#9a");
    // A long answer: in pieces, each tagged, the numbers going up.
    wire.frames.clear();
    let long: Vec<u8> = (0..3000u32).map(|n| (n % 251) as u8).collect();
    assert!(link.gdb_send(&long, 1, &mut wire.send()));
    assert_eq!(wire.frames.len(), 3);
    let back: Vec<u8> = wire.frames.iter().flat_map(|frame| host.read(&host_reads(frame).2)).collect();
    assert_eq!(back, long);
    assert!(wire.frames.iter().all(|frame| frame.len() <= FRAME_MAX));
    assert_eq!(link.refused, 0);
}

#[test]
fn a_bad_tag_a_replay_and_an_old_number_are_refused() {
    let mut link = link_with_token();
    let mut wire = Wire::default();
    let mut host = session(&mut link, 0);
    let first = host.data(b"$g#67");
    assert_eq!(link.received(&host_udp(40000, GDB_PORT, &first, true), 0, &mut wire.send()), Some(&b"$g#67"[..]));
    // The same datagram again: a replay.
    assert_eq!(link.received(&host_udp(40000, GDB_PORT, &first, true), 0, &mut wire.send()), None);
    // A good tag on an older number.
    let newer = host.data(b"$m0,8#00");
    let older = host.numbered(1, b"$M0,1:00#00");
    assert_eq!(link.received(&host_udp(40000, GDB_PORT, &newer, true), 0, &mut wire.send()), Some(&b"$m0,8#00"[..]));
    assert_eq!(link.received(&host_udp(40000, GDB_PORT, &older, true), 0, &mut wire.send()), None);
    // A payload changed (a blind $M), a tag changed, a tag cut short.
    let mut changed = host.data(b"$M0,1:00#00");
    let last = changed.len() - 3;
    changed[last] ^= 1;
    assert_eq!(link.received(&host_udp(40000, GDB_PORT, &changed, true), 0, &mut wire.send()), None);
    let mut retagged = host.data(b"$c#63");
    retagged[9] ^= 0x80;
    assert_eq!(link.received(&host_udp(40000, GDB_PORT, &retagged, true), 0, &mut wire.send()), None);
    assert_eq!(link.received(&host_udp(40000, GDB_PORT, &host.data(b"")[..DATA_HEADER - 1], true), 0, &mut wire.send()), None);
    // The kernel's own datagram sent back to it: the other direction's tag.
    wire.frames.clear();
    assert!(link.gdb_send(b"$OK#9a", 0, &mut wire.send()));
    let reflected = host_reads(&wire.frames[0]).2;
    assert_eq!(link.received(&host_udp(40000, GDB_PORT, &reflected, true), 0, &mut wire.send()), None);
    // Under a key made without the token: a guess.
    let mut stranger = Host { key: [7; 32], ..host_copy(&host) };
    let forged = stranger.data(b"$c#63");
    assert_eq!(link.received(&host_udp(40000, GDB_PORT, &forged, true), 0, &mut wire.send()), None);
    assert!(link.refused >= 6, "{}", link.refused);
    // And the session goes on for the real host.
    let next = host.data(b"$?#3f");
    assert_eq!(link.received(&host_udp(40000, GDB_PORT, &next, true), 0, &mut wire.send()), Some(&b"$?#3f"[..]));
}

fn host_copy(host: &Host) -> Host {
    Host { nonce: host.nonce, kernel: host.kernel, key: host.key, sent: host.sent + 100, received: host.received }
}

#[test]
fn only_the_tokens_answer_to_this_challenge_starts_a_session() {
    let mut link = link_with_token();
    let mut wire = Wire::default();
    let (mut host, hello) = Host::hello(1);
    link.received(&host_udp(40000, GDB_PORT, &hello, true), 0, &mut wire.send());
    let challenge = host_reads(wire.frames.last().unwrap()).2;
    // The answer under another token: refused, and the challenge used up
    // with it (k225-rest-2's fourth review) - the right answer to it then
    // does not pass either; a new hello is needed.
    let wrong = host.answer(&challenge, &Token::from_hex(b"00112233445566778899aabbccddeefe").unwrap());
    assert_eq!(link.received(&host_udp(40000, GDB_PORT, &wrong, true), 0, &mut wire.send()), None);
    let late = host.answer(&challenge, &token());
    link.received(&host_udp(40000, GDB_PORT, &late, true), 0, &mut wire.send());
    assert!(!link.gdb_session(0), "a second try at one challenge");
    let (mut host, hello) = Host::hello(1);
    wire.frames.clear();
    link.received(&host_udp(40000, GDB_PORT, &hello, true), 0, &mut wire.send());
    let challenge = host_reads(wire.frames.last().unwrap()).2;
    // For another nonce; cut short: not answers to it, so not used up.
    let mut elsewhere = host.answer(&challenge, &token());
    elsewhere[1] ^= 1;
    assert_eq!(link.received(&host_udp(40000, GDB_PORT, &elsewhere, true), 0, &mut wire.send()), None);
    let right = host.answer(&challenge, &token());
    assert_eq!(link.received(&host_udp(40000, GDB_PORT, &right[..right.len() - 1], true), 0, &mut wire.send()), None);
    assert!(!link.gdb_session(0));
    // The right one: on.
    wire.frames.clear();
    link.received(&host_udp(40000, GDB_PORT, &right, true), 0, &mut wire.send());
    assert!(link.gdb_session(0));
    // The same answer again (a replay): the challenge was used up, and the
    // session's numbers go on.
    let data = host.data(b"$g#67");
    assert_eq!(link.received(&host_udp(40000, GDB_PORT, &data, true), 0, &mut wire.send()), Some(&b"$g#67"[..]));
    link.received(&host_udp(40000, GDB_PORT, &right, true), 0, &mut wire.send());
    assert_eq!(link.received(&host_udp(40000, GDB_PORT, &data, true), 0, &mut wire.send()), None, "a replayed answer began the session again");
    // Each hello gets a new nonce.
    let (_, hello) = Host::hello(1);
    wire.frames.clear();
    link.received(&host_udp(40000, GDB_PORT, &hello, true), 0, &mut wire.send());
    assert_ne!(host_reads(&wire.frames[0]).2[1 + NONCE..], challenge[1 + NONCE..]);
}

#[test]
fn another_machines_hello_does_not_end_the_session() {
    let mut link = link_with_token();
    let mut wire = Wire::default();
    let mut host = session(&mut link, 0);
    let other = [0x52, 0x54, 0, 0, 0, 1];
    let (_, hello) = Host::hello(9);
    link.received(&from_mac(host_udp(40001, GDB_PORT, &hello, true), other), 0, &mut wire.send());
    // The challenge went to the asker; gdb's answers still go to the host.
    assert_eq!(&wire.frames.last().unwrap()[0..6], &other);
    let data = host.data(b"$g#67");
    assert_eq!(link.received(&host_udp(40000, GDB_PORT, &data, true), 0, &mut wire.send()), Some(&b"$g#67"[..]));
    wire.frames.clear();
    assert!(link.gdb_send(b"$OK#9a", 0, &mut wire.send()));
    assert_eq!(&wire.frames[0][0..6], &HOST_MAC);
}

#[test]
fn a_quiet_session_ends() {
    let mut link = link_with_token();
    let mut wire = Wire::default();
    let mut host = session(&mut link, 1000);
    // An empty datagram keeps it: the host's each minute.
    let keep = host.data(b"");
    assert_eq!(link.received(&host_udp(40000, GDB_PORT, &keep, true), 1000 + SESSION_TIMEOUT, &mut wire.send()), Some(&b""[..]));
    assert!(link.gdb_send(b"+", 1000 + 2 * SESSION_TIMEOUT, &mut wire.send()), "SESSION_TIMEOUT after the last: still on");
    // A tick more: over, both ways.
    assert!(!link.gdb_send(b"+", 1001 + 2 * SESSION_TIMEOUT, &mut wire.send()));
    assert!(!link.gdb_session(1001 + 2 * SESSION_TIMEOUT));
    let late = host.data(b"$g#67");
    assert_eq!(link.received(&host_udp(40000, GDB_PORT, &late, true), 1001 + 2 * SESSION_TIMEOUT, &mut wire.send()), None);
    // A new session starts as the first did.
    let mut again = session(&mut link, 1002 + 2 * SESSION_TIMEOUT);
    let data = again.data(b"$g#67");
    assert_eq!(link.received(&host_udp(40000, GDB_PORT, &data, true), 1002 + 2 * SESSION_TIMEOUT, &mut wire.send()), Some(&b"$g#67"[..]));
}

#[test]
fn without_a_token_or_insecure_gdb_is_not_taken_from_the_network() {
    let mut link = new_link();
    let mut wire = Wire::default();
    let packet = b"$g#67";
    assert_eq!(link.received(&host_udp(40000, GDB_PORT, packet, true), 0, &mut wire.send()), None);
    let (_, hello) = Host::hello(1);
    assert_eq!(link.received(&host_udp(40000, GDB_PORT, &hello, true), 0, &mut wire.send()), None);
    assert!(wire.frames.is_empty(), "nothing answered");
    assert!(!link.gdb_send(b"+", 0, &mut wire.send()));
}

#[test]
fn insecure_takes_the_first_gdb_datagrams_mac() {
    let mut link = insecure_link();
    let mut wire = Wire::default();
    let packet = b"$g#67";
    assert_eq!(link.received(&host_udp(40000, GDB_PORT, packet, true), 0, &mut wire.send()), Some(&packet[..]));
    let other = [0x52, 0x54, 0, 0, 0, 1];
    assert_eq!(link.received(&from_mac(host_udp(40000, GDB_PORT, packet, true), other), 0, &mut wire.send()), None);
    assert_eq!(link.received(&host_udp(40002, GDB_PORT, packet, true), 0, &mut wire.send()), Some(&packet[..]));
}

#[test]
fn gdb_over_the_network_needs_a_token_or_insecure() {
    assert!(gdb_over_network_allowed(true, false));
    assert!(gdb_over_network_allowed(false, true), "said on the command line");
    assert!(!gdb_over_network_allowed(false, false), "a virtual machine is not guessed any more");
}

/// k225-rest-2's fourth review: the answer binds the host's nonce too -
/// a hello whose nonce was changed on the way gets a challenge the host
/// cannot answer for (its answer is over its own nonce).
#[test]
fn the_answer_binds_the_hosts_nonce() {
    let mut link = link_with_token();
    let mut wire = Wire::default();
    let (mut host, _) = Host::hello(1);
    // On the way, its nonce changed to another.
    let changed = [&[HELLO][..], &[2u8; NONCE]].concat();
    link.received(&host_udp(40000, GDB_PORT, &changed, true), 0, &mut wire.send());
    let mut challenge = host_reads(wire.frames.last().unwrap()).2;
    // ...and back again on the way out, so the host sees its own.
    challenge[1..1 + NONCE].copy_from_slice(&host.nonce);
    let answer = host.answer(&challenge, &token());
    link.received(&host_udp(40000, GDB_PORT, &answer, true), 0, &mut wire.send());
    assert!(!link.gdb_session(0));
    assert_eq!(link.refused, 1);
}

/// k225-rest-2's fourth review: a nonce is HMAC-SHA256(secret, counter ||
/// clock) - no lock, nothing but the link's own state.
#[test]
fn nonces_come_from_the_links_secret_a_counter_and_the_clock() {
    let mut asked = 0u8;
    let mut challenge_of = |link: &mut Link, now: u64| {
        let mut wire = Wire::default();
        // Each a new hello (the same one again gets the same challenge).
        asked += 1;
        let (_, hello) = Host::hello(asked);
        link.received(&host_udp(40000, GDB_PORT, &hello, true), now, &mut wire.send());
        host_reads(wire.frames.last().unwrap()).2[1 + NONCE..].to_vec()
    };
    let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let mut link = link_with_token();
    let first = challenge_of(&mut link, 1000);
    // Python: hmac.new(bytes([0x11] * 32), struct.pack(">QQ", 1, 1000), sha256)
    assert_eq!(hex(&first), "38d1b1a9f9366786c6e1d941bb1b079d");
    assert_ne!(challenge_of(&mut link, 1000), first, "the counter: never the same twice");
    let mut other = Box::new(Link::new(Options { token: Some(token()), ..wanted() }, MAC, [0x22; 32]));
    assert_ne!(challenge_of(&mut other, 1000), first, "another secret, another nonce");
}

/// k225-rest-2's fourth review: the epoch says when a session began or
/// ended, so the bytes kept for gdb are dropped; and gdb_session asks
/// the clock.
#[test]
fn a_session_begun_or_ended_moves_the_epoch() {
    let mut link = link_with_token();
    assert_eq!(link.epoch, 0);
    let _host = session(&mut link, 10);
    assert_eq!(link.epoch, 1);
    assert!(link.gdb_session(10 + SESSION_TIMEOUT));
    assert_eq!(link.epoch, 1);
    assert!(!link.gdb_session(11 + SESSION_TIMEOUT), "over, with no datagram to say so");
    assert_eq!(link.epoch, 2);
    assert!(!link.gdb_session(12 + SESSION_TIMEOUT));
    assert_eq!(link.epoch, 2, "once");
}

/// k225-rest-2's fifth review: the same hello again (the host's, each
/// half second, to a kernel polled seldom) gets the same challenge, and
/// the answer to it still passes; another hello gets a new one.
#[test]
fn the_same_hello_again_gets_the_same_challenge() {
    let mut link = link_with_token();
    let mut wire = Wire::default();
    let (mut host, hello) = Host::hello(3);
    link.received(&host_udp(40000, GDB_PORT, &hello, true), 0, &mut wire.send());
    let first = host_reads(wire.frames.last().unwrap()).2;
    let answer = host.answer(&first, &token());
    // Said again before the answer reached the kernel.
    link.received(&host_udp(40000, GDB_PORT, &hello, true), 50, &mut wire.send());
    assert_eq!(host_reads(wire.frames.last().unwrap()).2, first, "the same challenge again");
    link.received(&host_udp(40000, GDB_PORT, &answer, true), 60, &mut wire.send());
    assert!(link.gdb_session(60), "the answer to it still passes");
    // Another host's hello: a challenge of its own.
    let (_, other) = Host::hello(4);
    wire.frames.clear();
    link.received(&host_udp(40000, GDB_PORT, &other, true), 70, &mut wire.send());
    assert_ne!(host_reads(&wire.frames[0]).2[1 + NONCE..], first[1 + NONCE..]);
}
