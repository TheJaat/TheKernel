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
    Options { ours: OURS, host: HOST, port: 7000, token: None }
}

fn new_link() -> Box<Link> {
    Box::new(Link::new(wanted(), MAC))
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
    link.received(&host_arp(2, MAC, MAC), &mut wire.send());
    assert_eq!(link.host_mac(), Some(HOST_MAC));
}

#[test]
fn options_read_from_the_command_line() {
    assert_eq!(options("selftest=quick"), None);
    assert_eq!(options("a netdebug=10.0.2.15,10.0.2.2:7000 b"), Some(Ok(wanted())));
    assert_eq!(options("netdebug=10.0.2.15,10.0.2.2"), Some(Ok(Options { port: LOG_PORT, ..wanted() })));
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
        "netdebug=10.0.2.15,10.0.2.2,token=",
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
    assert_eq!(link.received(&host_arp(2, MAC, MAC), &mut wire.send()), None);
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
    link.received(&host_arp(2, MAC, MAC), &mut wire.send());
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
    link.received(&host_arp(1, [0; 6], BROADCAST), &mut wire.send());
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
    other.received(&question, &mut wire.send());
    let mut stranger = host_arp(2, MAC, MAC);
    stranger[28..32].copy_from_slice(&[10, 0, 2, 3]);
    other.received(&stranger, &mut wire.send());
    assert!(wire.frames.is_empty());
    assert_eq!(other.host_mac(), None, "a stranger was taken for the host");
    // A frame for another MAC, or cut short: not looked at.
    let mut elsewhere = host_arp(2, MAC, MAC);
    elsewhere[0..6].copy_from_slice(&[2, 2, 2, 2, 2, 2]);
    other.received(&elsewhere, &mut wire.send());
    other.received(&host_arp(2, MAC, MAC)[..20], &mut wire.send());
    assert_eq!(other.host_mac(), None);
}

#[test]
fn gdbs_datagrams_are_told_from_the_rest_and_answered() {
    // The host's MAC not asked for yet: gdb's datagram is answered all
    // the same, to the frame's sender.
    let mut link = new_link();
    let mut wire = Wire::default();
    // Before gdb has said anything there is nobody to answer.
    assert!(!link.gdb_send(b"+", &mut wire.send()));
    let packet = b"$qSupported#37";
    assert_eq!(link.received(&host_udp(40000, GDB_PORT, packet, true), &mut wire.send()), Some(&packet[..]));
    assert_eq!(link.received(&host_udp(40000, GDB_PORT, packet, false), &mut wire.send()), Some(&packet[..]), "no checksum is allowed");
    // To another port, a damaged checksum, from another address, cut:
    // not gdb's.
    assert_eq!(link.received(&host_udp(40000, LOG_PORT, packet, true), &mut wire.send()), None);
    let mut damaged = host_udp(40000, GDB_PORT, packet, true);
    let last = damaged.len() - 1;
    damaged[last] ^= 1;
    assert_eq!(link.received(&damaged, &mut wire.send()), None);
    let mut stranger = host_udp(40000, GDB_PORT, packet, true);
    stranger[26..30].copy_from_slice(&[10, 0, 2, 3]);
    assert_eq!(link.received(&stranger, &mut wire.send()), None);
    let whole = host_udp(40000, GDB_PORT, packet, true);
    assert_eq!(link.received(&whole[..whole.len() - 3], &mut wire.send()), None);
    let mut piece = host_udp(40000, GDB_PORT, packet, true);
    piece[20] = 0x20; // more fragments
    assert_eq!(link.received(&piece, &mut wire.send()), None);

    // The answer goes back to gdb's port, from GDB_PORT.
    assert!(link.gdb_send(b"$OK#9a", &mut wire.send()));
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
    link.received(&host_arp(2, MAC, MAC), &mut wire.send());
    let text: Vec<u8> = wire.frames.iter().flat_map(|frame| host_reads(frame).2).collect();
    assert_eq!(String::from_utf8(text).unwrap(), "[late] \n[late] Hello from TheTaaJ!\n[late] [cpu] GDT loaded\n[netdebug] kept by the kernel\n");
    // The host answering again (it asks for ours, or answers a second
    // question) sends nothing again.
    wire.frames.clear();
    link.received(&host_arp(1, [0; 6], BROADCAST), &mut wire.send());
    link.received(&host_arp(2, MAC, MAC), &mut wire.send());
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

fn link_with_token() -> Box<Link> {
    Box::new(Link::new(Options { token: Token::from_hex(SECRET), ..wanted() }, MAC))
}

fn from_mac(mut frame: Vec<u8>, mac: [u8; 6]) -> Vec<u8> {
    frame[6..12].copy_from_slice(&mac);
    frame
}

#[test]
fn a_token_on_the_command_line_is_read_and_never_shown() {
    let read = options("netdebug=10.0.2.15,10.0.2.2:7000,token=00112233445566778899AABBCCDDEEFF").unwrap().unwrap();
    assert_eq!((read.ours, read.host, read.port), (OURS, HOST, 7000));
    assert_eq!(read.token, Token::from_hex(SECRET));
    assert!(!format!("{read:?}").contains("0011"), "{read:?}");
    assert_eq!(options("netdebug=10.0.2.15,10.0.2.2,token=0011223344556677").unwrap().unwrap().port, LOG_PORT);
}

#[test]
fn with_a_token_only_its_datagram_starts_gdbs_session() {
    let mut link = link_with_token();
    let mut wire = Wire::default();
    let packet = b"$qSupported#37";
    // Nothing before the token, the wrong token, or a token cut short.
    assert_eq!(link.received(&host_udp(40000, GDB_PORT, packet, true), &mut wire.send()), None);
    let wrong = [TOKEN_PREFIX, b"00112233445566778899aabbccddeefe\n", packet].concat();
    assert_eq!(link.received(&host_udp(40000, GDB_PORT, &wrong, true), &mut wire.send()), None);
    let short = [TOKEN_PREFIX, b"0011223344556677\n", packet].concat();
    assert_eq!(link.received(&host_udp(40000, GDB_PORT, &short, true), &mut wire.send()), None);
    // The same bytes and two of zeros more: not the token.
    let longer = [TOKEN_PREFIX, SECRET, b"0000\n", packet].concat();
    assert_eq!(link.received(&host_udp(40000, GDB_PORT, &longer, true), &mut wire.send()), None);
    let unended = [TOKEN_PREFIX, SECRET].concat();
    assert_eq!(link.received(&host_udp(40000, GDB_PORT, &unended, true), &mut wire.send()), None);
    assert!(!link.gdb_send(b"+", &mut wire.send()), "nobody to answer yet");
    // The token: the session starts, its rest is gdb's.
    let first = [TOKEN_PREFIX, SECRET, b"\n", packet].concat();
    assert_eq!(link.received(&host_udp(40000, GDB_PORT, &first, true), &mut wire.send()), Some(&packet[..]));
    // Then plain datagrams from its MAC, another port too (a new gdb).
    assert_eq!(link.received(&host_udp(40001, GDB_PORT, packet, true), &mut wire.send()), Some(&packet[..]));
    // Not another MAC's, even from the host's address.
    let other = [0x52, 0x54, 0, 0, 0, 1];
    assert_eq!(link.received(&from_mac(host_udp(40000, GDB_PORT, packet, true), other), &mut wire.send()), None);
    assert!(link.gdb_send(b"$OK#9a", &mut wire.send()));
    assert_eq!(&wire.frames.last().unwrap()[0..6], &HOST_MAC, "answered to the session's MAC");
    // A MAC with the token starts its own session.
    assert_eq!(link.received(&from_mac(host_udp(40000, GDB_PORT, &first, true), other), &mut wire.send()), Some(&packet[..]));
    assert_eq!(link.received(&host_udp(40000, GDB_PORT, packet, true), &mut wire.send()), None, "the old MAC's session is over");
}

#[test]
fn without_a_token_the_first_gdb_datagrams_mac_is_the_sessions() {
    let mut link = new_link();
    let mut wire = Wire::default();
    let packet = b"$g#67";
    assert_eq!(link.received(&host_udp(40000, GDB_PORT, packet, true), &mut wire.send()), Some(&packet[..]));
    let other = [0x52, 0x54, 0, 0, 0, 1];
    assert_eq!(link.received(&from_mac(host_udp(40000, GDB_PORT, packet, true), other), &mut wire.send()), None);
    assert_eq!(link.received(&host_udp(40002, GDB_PORT, packet, true), &mut wire.send()), Some(&packet[..]));
}

#[test]
fn gdb_over_a_real_machines_network_needs_a_token() {
    assert!(gdb_over_network_allowed(true, false));
    assert!(gdb_over_network_allowed(true, true));
    assert!(gdb_over_network_allowed(false, true), "a test VM: the host's network");
    assert!(!gdb_over_network_allowed(false, false));
}
