//! The boot's first lines: kept in order, a gap said and never hidden,
//! nothing twice.

use super::*;
use std::string::String;
use std::vec::Vec;

fn rendered<const H: usize, const T: usize>(early: &Early<H, T>) -> String {
    let mut out = Vec::new();
    early.render(&mut |bytes| out.extend_from_slice(bytes));
    String::from_utf8(out).unwrap()
}

/// The text with each line's MARK taken off, checking every line has it.
fn unmarked(text: &str) -> String {
    let mut out = String::new();
    for line in text.split_inclusive('\n') {
        out.push_str(line.strip_prefix("[late] ").unwrap_or_else(|| panic!("a line without the mark: {line:?}")));
    }
    out
}

fn lines(count: usize) -> Vec<String> {
    (0..count).map(|n| format!("[boot] line {n:04}\n")).collect()
}

#[test]
fn what_fits_comes_back_whole_in_order_each_line_marked() {
    let mut early: Early<64, 64> = Early::new();
    assert!(early.is_empty());
    // Pieces as the console gives them: parts of lines, empty lines.
    let pieces = ["\n", "Hello from ", "TheTaaJ!\n", "[cpu] GDT", " loaded\n", "\n", "[mem] 512 MiB\n", "[acpi] two CPUs\n", "[pci] 00:1f.2 AHCI\n", "half a li"];
    for piece in pieces {
        assert!(early.keep(piece.as_bytes()));
    }
    let said: String = pieces.concat();
    assert!(said.len() > 64, "the test goes past the head into the tail");
    let text = rendered(&early);
    assert_eq!(unmarked(&text), said);
    assert!(text.starts_with("[late] \n[late] Hello from TheTaaJ!\n[late] [cpu] GDT loaded\n"));
    // The unfinished line: marked once, not ended - what is said next ends it.
    assert!(text.ends_with("[late] half a li"));
    assert_eq!(text.matches("[late] ").count(), 8);
}

#[test]
fn a_full_ring_loses_the_middle_and_says_how_much() {
    let mut early: Early<100, 120> = Early::new();
    let all = lines(40); // 17 bytes each: 680 bytes
    for line in &all {
        early.keep(line.as_bytes());
    }
    let text = rendered(&early);
    let got: Vec<&str> = text.lines().map(|line| line.strip_prefix("[late] ").expect("every line marked")).collect();
    // The head: its whole lines (100 bytes hold 5 whole lines, and 15
    // bytes of the sixth, which the gap cuts).
    let head: Vec<&str> = all[..5].iter().map(|l| l.trim_end()).collect();
    assert_eq!(&got[..5], &head[..]);
    // Then the gap, said, with exactly the bytes not sent.
    let gap = got[5];
    let lost: u64 = gap.strip_prefix("[netdebug] ").and_then(|g| g.split(' ').next()).and_then(|n| n.parse().ok()).expect(gap);
    assert!(gap.contains("bytes of the boot's first lines lost here"), "{gap}");
    // The tail: the newest whole lines, in order, to the end.
    let tail: Vec<&str> = got[6..].to_vec();
    assert!(!tail.is_empty());
    let first = all.iter().position(|l| l.trim_end() == tail[0]).unwrap();
    let wanted: Vec<&str> = all[first..].iter().map(|l| l.trim_end()).collect();
    assert_eq!(tail, wanted, "the tail is the last lines, whole and in order");
    // Every byte said is sent or counted lost, none twice.
    let sent: usize = all[..5].iter().chain(&all[first..]).map(|l| l.len()).sum();
    assert_eq!(sent as u64 + lost, 680);
    let mut seen = std::collections::HashSet::new();
    for line in got.iter().filter(|l| l.starts_with("[boot]")) {
        assert!(seen.insert(*line), "{line} sent twice");
    }
    // The ring's 120 bytes hold 7 lines and a cut one.
    assert_eq!(tail.len(), 7);
}

#[test]
fn a_piece_bigger_than_the_ring_keeps_its_end() {
    let mut early: Early<8, 16> = Early::new();
    early.keep(b"first\nab");
    early.keep(b"0123456789\nABCDEFGHIJKLMNOPQRSTUVWXYZ\nlast\n");
    let text = rendered(&early);
    // Head "first\nab": "ab" cut. The ring keeps the last 16 bytes,
    // "QRSTUVWXYZ\nlast\n", cut to its whole line "last\n".
    assert_eq!(text, "[late] first\n[late] [netdebug] 40 bytes of the boot's first lines lost here: more than the kernel keeps before the card is up\n[late] last\n");
    // 6 sent from the head, 40 lost, 5 sent from the ring: the 51 said.
    assert_eq!(6 + 40 + 5, 8 + 43);
}

#[test]
fn a_ring_with_no_whole_line_after_the_gap_sends_none_of_it() {
    let mut early: Early<4, 4> = Early::new();
    early.keep(b"ab\ncdefghijk");
    assert_eq!(rendered(&early), "[late] ab\n[late] [netdebug] 9 bytes of the boot's first lines lost here: more than the kernel keeps before the card is up\n");
}

#[test]
fn the_ring_wraps_and_stays_in_order() {
    // Many small pieces, so the ring's start goes round many times.
    let mut early: Early<0, 50> = Early::new();
    let all = lines(30);
    for line in &all {
        for byte in line.as_bytes().chunks(3) {
            early.keep(byte);
        }
    }
    let text = unmarked(&rendered(&early).lines().skip(1).map(|l| format!("{l}\n")).collect::<String>());
    let want: String = all[all.len() - 2..].concat();
    assert_eq!(text, want);
}

#[test]
fn closed_it_takes_nothing() {
    let mut early: Early<16, 16> = Early::new();
    assert!(early.keep(b"before\n"));
    early.close();
    assert!(early.is_closed());
    assert!(!early.keep(b"after\n"));
    assert_eq!(rendered(&early), "[late] before\n");
}

#[test]
fn the_kernels_sizes_hold_a_boot() {
    // A boot's start, about 5 KiB, with no gap.
    let mut early = Box::new(Boot::new());
    let all = lines(400);
    for line in &all {
        early.keep(line.as_bytes());
    }
    assert_eq!(unmarked(&rendered(&*early)), all.concat());
}
