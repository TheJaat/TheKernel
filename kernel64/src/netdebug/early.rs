//! The boot's first lines, for the host (K225, k225-netdebug-1).
//!
//! netdebug's card is started well into the boot: after the memory
//! manager, the clock and the IOMMU's tables, and on AArch64 after the
//! interrupt controller. Everything the kernel said before that - its
//! first line, the loader's word on the machine, the memory map, the
//! self-tests - was only on the serial port, which is exactly what a
//! machine debugged over the network does not have. So the log is kept
//! here from the first line on, in memory that needs no allocator (a
//! static, in the kernel's zeroed data), and handed to the link when the
//! card is up, which sends it first, before anything said later, each
//! line marked `[late] ` so a reader can tell it was not sent as it was
//! said.
//!
//! The room is fixed. The start of the boot is the part nothing else
//! has (the log service's ring, K136, begins after the memory manager),
//! and the lines just before the card are the ones nearest what follows,
//! so both ends are kept: the first HEAD bytes as they came, and then a
//! ring of the last TAIL bytes. When the ring has gone round, the bytes
//! between are lost, and said in their place by one marked line with
//! their count - never silently. Lines on either side of the gap are
//! kept whole or not at all (a cut line's bytes are counted lost), so no
//! line is ever sent twice or as a fragment glued to another.
//!
//! Once closed (the card up, or no card asked for) it takes nothing more:
//! from then on the log goes to the link as it comes, and nothing is in
//! both.

use core::fmt::{self, Write};

/// What starts each line sent late.
pub const MARK: &[u8] = b"[late] ";

/// The boot's sizes: the head kept as it came, and the ring of the
/// latest bytes after it. A PC's kernel says about 5 KiB before the
/// card is up with the quick self-tests, AArch64's about 4 KiB; the full
/// self-tests say more. 64 KiB in all, in the kernel's zeroed data.
pub const HEAD: usize = 16 * 1024;
pub const TAIL: usize = 48 * 1024;

/// The kernel's ring.
pub type Boot = Early<HEAD, TAIL>;

/// The log said before the card was up.
pub struct Early<const H: usize, const T: usize> {
    head: [u8; H],
    head_len: usize,
    /// A ring: `tail_len` bytes from `tail_at`.
    tail: [u8; T],
    tail_at: usize,
    tail_len: usize,
    /// Bytes the ring wrote over: lost between the head and the tail.
    lost: u64,
    closed: bool,
}

impl<const H: usize, const T: usize> Default for Early<H, T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const H: usize, const T: usize> Early<H, T> {
    /// Empty and open; all zeroes, so a static of it costs no image
    /// space.
    pub const fn new() -> Self {
        Early { head: [0; H], head_len: 0, tail: [0; T], tail_at: 0, tail_len: 0, lost: 0, closed: false }
    }

    /// A piece of the log kept; false once closed (the caller sends it
    /// the live way, or not at all).
    pub fn keep(&mut self, mut bytes: &[u8]) -> bool {
        if self.closed {
            return false;
        }
        let n = (H - self.head_len).min(bytes.len());
        self.head[self.head_len..self.head_len + n].copy_from_slice(&bytes[..n]);
        self.head_len += n;
        bytes = &bytes[n..];
        if T == 0 {
            self.lost += bytes.len() as u64;
            return true;
        }
        // More than the ring holds: only the piece's end can stay.
        if bytes.len() > T {
            let over = bytes.len() - T;
            self.lost += (self.tail_len + over) as u64;
            self.tail_at = 0;
            self.tail_len = 0;
            bytes = &bytes[over..];
        }
        // The oldest bytes go to make room.
        let over = (self.tail_len + bytes.len()).saturating_sub(T);
        if over > 0 {
            self.lost += over as u64;
            self.tail_at = (self.tail_at + over) % T;
            self.tail_len -= over;
        }
        let mut end = (self.tail_at + self.tail_len) % T;
        while !bytes.is_empty() {
            let n = (T - end).min(bytes.len());
            self.tail[end..end + n].copy_from_slice(&bytes[..n]);
            self.tail_len += n;
            end = (end + n) % T;
            bytes = &bytes[n..];
        }
        true
    }

    /// Takes nothing more from now on.
    pub fn close(&mut self) {
        self.closed = true;
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// Whether anything was kept.
    pub fn is_empty(&self) -> bool {
        self.head_len == 0 && self.tail_len == 0
    }

    /// The tail's bytes in order, as at most two slices.
    fn tail(&self) -> (&[u8], &[u8]) {
        let first = (T - self.tail_at).min(self.tail_len);
        (&self.tail[self.tail_at..self.tail_at + first], &self.tail[..self.tail_len - first])
    }

    /// What is kept, as the host is to have it, a piece at a time: every
    /// line begun with MARK; if bytes were lost, the whole lines before
    /// the gap, one marked line saying how many bytes were lost, and the
    /// whole lines after it. The last line may be unfinished, as the log
    /// was when the ring was closed: what is said next ends it.
    pub fn render(&self, out: &mut dyn FnMut(&[u8])) {
        let mut marker = Marker { out, line_start: true };
        let (one, two) = self.tail();
        if self.lost == 0 {
            marker.put(&self.head[..self.head_len]);
            marker.put(one);
            marker.put(two);
            return;
        }
        // Up to the head's last whole line; the rest is cut by the gap.
        let head = &self.head[..self.head_len];
        let whole = head.iter().rposition(|&b| b == b'\n').map_or(0, |at| at + 1);
        // From the tail's first whole line: skip up to its first '\n'.
        let skip = one.iter().chain(two).position(|&b| b == b'\n').map_or(self.tail_len, |at| at + 1);
        let lost = self.lost + (head.len() - whole) as u64 + skip as u64;
        marker.put(&head[..whole]);
        let mut line = Line::default();
        let _ = write!(line, "[netdebug] {lost} bytes of the boot's first lines lost here: more than the kernel keeps before the card is up\n");
        marker.put(line.as_bytes());
        if skip < one.len() {
            marker.put(&one[skip..]);
            marker.put(two);
        } else {
            marker.put(&two[skip - one.len()..]);
        }
    }
}

/// Writes MARK before each line.
struct Marker<'a> {
    out: &'a mut dyn FnMut(&[u8]),
    line_start: bool,
}

impl Marker<'_> {
    fn put(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            if self.line_start {
                (self.out)(MARK);
                self.line_start = false;
            }
            let n = bytes.iter().position(|&b| b == b'\n').map_or(bytes.len(), |at| at + 1);
            (self.out)(&bytes[..n]);
            self.line_start = bytes[n - 1] == b'\n';
            bytes = &bytes[n..];
        }
    }
}

/// One short line, formatted without the heap.
struct Line {
    bytes: [u8; 128],
    len: usize,
}

impl Default for Line {
    fn default() -> Self {
        Line { bytes: [0; 128], len: 0 }
    }
}

impl Line {
    fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

impl Write for Line {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let n = text.len().min(self.bytes.len() - self.len);
        self.bytes[self.len..self.len + n].copy_from_slice(&text.as_bytes()[..n]);
        self.len += n;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
