//! The cache lines a range of bytes touches (ports-64-jit-1, from
//! review): the address of the first line - the start rounded down to
//! the line - then every line up to the end of the bytes. The end is
//! the start's plus the length, before any rounding: rounded first, an
//! unaligned start lost its last line (PowerPC64's and SPARC64's
//! `code_written` did, for a debugger's breakpoint). Each port's
//! `code_written` and MIPS64's `synci` loop walk these.

/// The line addresses `start..start + length` touches, `line` bytes
/// apart (a power of two, not 0). Nothing for no bytes; an end past the
/// address space stops at its top.
pub fn lines(start: u64, length: u64, line: u64) -> core::iter::StepBy<core::ops::Range<u64>> {
    debug_assert!(line.is_power_of_two());
    let end = start.saturating_add(length);
    let first = if length == 0 { end } else { start & !(line - 1) };
    (first..end).step_by(line as usize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;

    fn all(start: u64, length: u64, line: u64) -> Vec<u64> {
        lines(start, length, line).collect()
    }

    /// Every port's line: PowerPC64's 32, SPARC64's 8-byte flush,
    /// MIPS64's SYNCI_Step (16 to 128), AArch64's and ARMv7's CTR line
    /// (16 to 2048).
    #[test]
    fn each_ports_line_covers_the_bytes() {
        for line in [8, 16, 32, 64, 128, 2048] {
            for start in [0x1000u64, 0x1001, 0x1000 + line - 1, 0x1000 + line / 2] {
                for length in [1u64, 2, line - 1, line, line + 1, 3 * line + 5, 4096] {
                    let got = all(start, length, line);
                    // Every byte is in a line walked, and every line
                    // walked holds a byte.
                    for byte in start..start + length {
                        assert!(got.contains(&(byte & !(line - 1))), "line {line}: byte {byte:#x} of {start:#x}+{length} left out");
                    }
                    for &at in &got {
                        assert_eq!(at % line, 0);
                        assert!(at + line > start && at < start + length, "line {line}: {at:#x} outside {start:#x}+{length}");
                    }
                }
            }
        }
    }

    /// The review's case: a breakpoint's byte at the end of an unaligned
    /// chunk is in a line of its own.
    #[test]
    fn an_unaligned_start_keeps_its_last_line() {
        assert_eq!(all(0x101C, 8, 32), [0x1000, 0x1020], "PowerPC64");
        assert_eq!(all(0x1006, 4, 8), [0x1000, 0x1008], "SPARC64");
        assert_eq!(all(0x1000, 0, 32), [] as [u64; 0], "no bytes, no line");
        assert_eq!(all(u64::MAX - 3, 16, 8), [u64::MAX - 7], "the top of the address space");
    }
}
