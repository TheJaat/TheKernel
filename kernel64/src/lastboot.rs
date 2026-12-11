//! The last boot's crash, as the loader handed it over (K224): taken
//! from the firmware's variable by the loader, given to this kernel in
//! the boot info (PC) or the device tree's `/chosen` (AArch64), checked
//! here again (`crashvar::check`), and kept for the system log.
//!
//! Kept once, at boot, by the boot CPU, before any other runs: after
//! that it is only read.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicUsize, Ordering};

use kernel64::crashvar;

struct Kept(UnsafeCell<[u8; crashvar::MAX]>);
// SAFETY: written once by `keep`, before `SIZE` says so (Release);
// only read after `SIZE` says so (Acquire), never written again.
unsafe impl Sync for Kept {}

static BODY: Kept = Kept(UnsafeCell::new([0; crashvar::MAX]));
static SIZE: AtomicUsize = AtomicUsize::new(0);

/// Keeps the loader's `bytes`, if they are a record, and says so on the
/// console: what was found, and the text, so that the serial line shows
/// it even before anything reads the log.
pub fn keep(bytes: &[u8]) {
    match crashvar::check(bytes) {
        Err(why) => kprintln!("[crash] the loader's record of the last boot's crash is not one ({why:?}): ignored"),
        Ok(record) => {
            kprintln!(
                "[crash] the last boot (generation {}) stopped: {} bytes of its console, from the firmware's variable",
                record.generation,
                record.text.len()
            );
            for line in record.text.split(|&b| b == b'\n').filter(|line| !line.is_empty()) {
                kprintln!("[crash] | {}", core::str::from_utf8(line).unwrap_or("(not UTF-8)"));
            }
            if SIZE.load(Ordering::Acquire) == 0 {
                // SAFETY: once, at boot, before any reader (see `Kept`).
                unsafe { (&mut *BODY.0.get())[..bytes.len()].copy_from_slice(bytes) };
                SIZE.store(bytes.len(), Ordering::Release);
            }
        }
    }
}

/// The last boot's crash, if the loader handed one over: for the system
/// log (TheJat-WSL's half of K224).
#[allow(dead_code)]
pub fn record() -> Option<crashvar::Record<'static>> {
    let size = SIZE.load(Ordering::Acquire);
    if size == 0 {
        return None;
    }
    // SAFETY: written before SIZE, never again (see `Kept`).
    let body: &'static [u8] = unsafe { &(&*BODY.0.get())[..size] };
    crashvar::check(body).ok()
}
