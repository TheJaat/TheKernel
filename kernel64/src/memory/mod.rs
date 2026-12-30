//! Memory: addresses, physical frames, and planning where things go.

pub mod addr;
pub mod ahead;
pub mod frame;
pub mod filepages;
pub mod layout;
pub mod numa;
pub mod clock;
pub mod paged;
pub mod ram;
pub mod reclaim_level;
pub mod user_layout;
pub mod windows;
pub mod workingset;
pub mod share;

/// How many bytes a copy from a program's memory takes, once the range
/// is known to be the program's (k249-usercopy-1, K249): `pointer..
/// pointer+length` must not wrap and must end at or below `user_end`
/// (abi::USER_END), and `length` must fit a usize. None otherwise.
///
/// Checked *before* the kernel reserves room for the copy: a length
/// taken from a system call, reserved first and checked after, asks the
/// kernel's heap for up to 2^64 bytes - and a failed allocation in the
/// kernel is a panic, so any program could stop the machine. Every call
/// that copies in caps its length today; this keeps a call that forgets
/// from being that bug.
pub fn user_copy_length(pointer: u64, length: u64, user_end: u64) -> Option<usize> {
    let end = pointer.checked_add(length)?;
    if end > user_end {
        return None;
    }
    usize::try_from(length).ok()
}

#[cfg(test)]
mod tests {
    use super::user_copy_length;

    const END: u64 = 0x0000_8000_0000_0000;

    #[test]
    fn a_copys_length_is_checked_before_room_is_taken() {
        assert_eq!(user_copy_length(0x1000, 64, END), Some(64));
        assert_eq!(user_copy_length(0x1000, 0, END), Some(0), "nothing to copy is a copy");
        assert_eq!(user_copy_length(END - 8, 8, END), Some(8), "up to the end exactly");
        assert_eq!(user_copy_length(END - 8, 9, END), None, "one byte past user memory");
        assert_eq!(user_copy_length(END, 1, END), None, "the kernel's half");
        assert_eq!(user_copy_length(0x1000, u64::MAX, END), None, "wraps: the 2^64-byte room never asked for");
        assert_eq!(user_copy_length(u64::MAX, 1, END), None, "wraps at the top");
        assert_eq!(user_copy_length(0x1000, END - 0x1000, END), Some((END - 0x1000) as usize), "all of user memory: a range, not refused here");
    }
}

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
