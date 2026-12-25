//! Malta's real-time clock (k173-7): the PIIX4's MC146818, the PC's
//! "CMOS" chip, at ISA ports 0x70 (the register's number) and 0x71 (its
//! value) - here through Malta's ISA window, uncached. Read once at boot
//! for the date (rtc.rs turns it into seconds), as the PC's
//! (arch/x86_64/cmos.rs): an update is waited out, and the registers are
//! read until two reads in a row agree.

use kernel64::mips64::{ISA_IO, UNCACHED_WINDOW};
use kernel64::rtc::CmosRegisters;

const SELECT: u64 = 0x70;
const DATA: u64 = 0x71;
const STATUS_A: u8 = 0x0A;
const STATUS_B: u8 = 0x0B;
/// Status A: the chip is about to update its registers.
const UPDATING: u8 = 0x80;

fn read(register: u8) -> u8 {
    let port = |at: u64| (UNCACHED_WINDOW + ISA_IO + at) as *mut u8;
    // SAFETY: the RTC's two ports, through the ISA window; selecting a
    // register and reading it changes nothing. Called once at boot, on
    // the only CPU, before anything else uses them.
    unsafe {
        port(SELECT).write_volatile(register);
        port(DATA).read_volatile()
    }
}

fn read_all() -> CmosRegisters {
    for _ in 0..1_000_000 {
        if read(STATUS_A) & UPDATING == 0 {
            break;
        }
    }
    CmosRegisters {
        second: read(0x00),
        minute: read(0x02),
        hour: read(0x04),
        day: read(0x07),
        month: read(0x08),
        year: read(0x09),
        status_b: read(STATUS_B),
    }
}

/// Seconds since 1970 the clock says, or None if what it says is not a
/// date.
pub fn seconds() -> Option<u64> {
    let mut last = read_all();
    for _ in 0..10 {
        let now = read_all();
        if now == last {
            return now.date().unix_seconds();
        }
        last = now;
    }
    None
}
