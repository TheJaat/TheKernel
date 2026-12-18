//! Memory: addresses, physical frames, and planning where things go.

pub mod addr;
pub mod ahead;
pub mod frame;
pub mod layout;

/// A memory object's `writers` word (J58) after one writer goes
/// (k249-lifetime-1): the count is the word without `flags` (its SEALED
/// and LINKED bits). None if it is already 0 - one unmap more than maps
/// would otherwise borrow from the top bits and set exactly those flags
/// on an object that is still written: sealed, and "linked by imaged",
/// which PROCESS_MAP_IMAGE trusts as never changing again. Every caller
/// pairs today; this keeps a future miscount from becoming that.
pub fn fewer_writers(word: u64, flags: u64) -> Option<u64> {
    (word & !flags != 0).then(|| word - 1)
}

#[cfg(test)]
mod writers_tests {
    use super::fewer_writers;

    const SEALED: u64 = 1 << 63;
    const LINKED: u64 = 1 << 62;
    const FLAGS: u64 = SEALED | LINKED;

    #[test]
    fn one_writer_less_never_borrows_from_the_flags() {
        assert_eq!(fewer_writers(1, FLAGS), Some(0));
        assert_eq!(fewer_writers(3, FLAGS), Some(2));
        assert_eq!(fewer_writers(0, FLAGS), None, "no writer to take: 0 - 1 would set SEALED and LINKED");
        assert_eq!(fewer_writers(SEALED, FLAGS), None, "sealed, no writer");
        assert_eq!(fewer_writers(SEALED | LINKED, FLAGS), None, "sealed and linked, no writer");
        assert_eq!(fewer_writers(LINKED | 2, FLAGS), Some(LINKED | 1), "the flags kept");
    }
}
