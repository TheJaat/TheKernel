//! The kernel's random numbers: RANDOM (getrandom in libc).
//!
//! The generator is chacha.rs's; this file is where its samples come
//! from and how programs reach it.
//!
//! **At boot** (`init`, right after the clock starts) the key is stirred
//! with:
//!   - the firmware's random bytes, if it gave any (boot-rng-1:
//!     EFI_RNG_PROTOCOL through the loaders, a device tree's
//!     `/chosen/rng-seed`; bootseed.rs);
//!   - the CPU's own random numbers, if it has an instruction for them
//!     (RDSEED or RDRAND on x86, RNDR on AArch64): 8 of them;
//!   - the date and the counter's value;
//!   - `JITTER_SAMPLES` timings of a small loop that touches memory.
//!     How many counter steps the loop takes varies from run to run -
//!     caches, the memory bus, interrupts on the host, other CPUs - and
//!     its lowest bits are what is kept.
//!
//! **Afterwards**, every timer tick adds the counter's value to a pool
//! word (one rotate and one XOR), and so does every RANDOM call. The
//! pool goes into the key at the next request (`Generator::split`).
//!
//! RANDOM never blocks: by the time a program can call it, the boot
//! samples are in. Linux blocks getrandom until it judges it has 256
//! bits of entropy; TheTaaJ does not try to judge (see the journal,
//! entry on step B, for why).

use core::sync::atomic::{AtomicU64, Ordering};

use kernel64::chacha::{self, Generator};

use crate::arch;
use crate::irqlock::IrqLock;

static GENERATOR: IrqLock<Generator> = IrqLock::new(Generator::new());
/// Samples since the last request (chacha::pool_add).
static POOL: AtomicU64 = AtomicU64::new(0);

/// How many loop timings are stirred in at boot.
const JITTER_SAMPLES: usize = 256;

/// Adds `sample` to the pool: cheap enough for an interrupt.
pub fn add(sample: u64) {
    let _ = POOL.try_update(Ordering::Relaxed, Ordering::Relaxed, |pool| Some(chacha::pool_add(pool, sample)));
}

/// Seeds the generator. Returns what went in, for the boot log.
///
/// `seed` is the firmware's random bytes (boot-rng-1, bootseed.rs), if
/// it gave any: stirred in first, then zeroed here - it is in the key
/// now and nowhere else. With none, nothing is stirred for it and the
/// generator starts exactly as it did before.
pub fn init(date: u64, seed: &mut kernel64::bootseed::Seed) -> (&'static str, usize, usize) {
    let mut generator = GENERATOR.lock();
    for word in seed.words() {
        generator.stir(word);
    }
    seed.forget();
    let mut from_cpu = 0;
    for _ in 0..8 {
        if let Some(value) = arch::hardware_random() {
            generator.stir(value);
            from_cpu += 1;
        }
    }
    generator.stir(date);
    generator.stir(arch::clock());
    // A small buffer, walked with a stride that defeats the cache's
    // neighbours, its contents changed each time so that the work
    // cannot be skipped.
    let mut buffer = [0u64; 512];
    for round in 0..JITTER_SAMPLES {
        let before = arch::clock();
        let mut index = round;
        for step in 0..64 {
            index = (index * 97 + step + 1) % buffer.len();
            buffer[index] = buffer[index].wrapping_add(before ^ step as u64);
        }
        let took = arch::clock().wrapping_sub(before);
        // The low bits vary; the time itself adds the rest of `before`.
        generator.stir(took ^ before.rotate_left(32) ^ buffer[index]);
    }
    (arch::hardware_random_name(), from_cpu, JITTER_SAMPLES)
}

/// Stirred again when a hibernation image is resumed (keyd-lock-1's
/// third review): the generator came back from the disk exactly as it
/// was at the snapshot, and would otherwise hand out what it handed out
/// after the snapshot in the boot that made the image. The CPU's random
/// numbers, the new boot's counter, and loop timings go in, under the
/// generator's own lock - never only into the 64-bit pool (fourth
/// review). Returns how many came from the CPU, for the log.
///
/// Called first with `Resume::Now` while the other CPUs are still
/// parked: the lock taken at once if it is free, and stirred before
/// anything else runs. `Busy` if a parked CPU held it at the snapshot -
/// which should not happen: CPUs are parked by an ordinary interrupt
/// vector, and the lock is an IrqLock, held only with interrupts off, so
/// no CPU is parked inside it. If it does, it is called again after they
/// are started again: `Resume::Wait` when every parked CPU came back (the
/// holder then lets it go), else `Resume::Tries` - a bounded number of
/// tries (fifth review), then into the pool (`Pool`), rather than spin
/// for ever on a lock a CPU that never came back holds. In those cases a
/// split in flight on that CPU at the snapshot, and any request on the
/// other CPUs before the lock comes here, still hand out keys from the
/// image's generator; every split after this one is from the stirred
/// generator (or, for `Pool`, from the pool stirred in at the next).
pub fn resumed(how: Resume) -> Resumed {
    let mut samples = [0u64; 8 + 2 + 64];
    let mut from_cpu = 0;
    for slot in samples.iter_mut().take(8) {
        if let Some(value) = arch::hardware_random() {
            *slot = value;
            from_cpu += 1;
        }
    }
    samples[8] = arch::clock();
    samples[9] = arch::clock().rotate_left(17);
    for slot in samples.iter_mut().skip(10) {
        let before = arch::clock();
        let mut x = before;
        for step in 0..64u64 {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(step);
        }
        *slot = arch::clock().wrapping_sub(before) ^ before.rotate_left(32) ^ x;
    }
    let locked = match how {
        Resume::Now => GENERATOR.try_lock(),
        Resume::Wait => Some(GENERATOR.lock()),
        Resume::Tries(tries) => (0..tries).find_map(|_| {
            let got = GENERATOR.try_lock();
            if got.is_none() {
                core::hint::spin_loop();
            }
            got
        }),
    };
    let said = match locked {
        Some(mut generator) => {
            for &sample in &samples {
                generator.stir(sample);
            }
            Resumed::Stirred(from_cpu)
        }
        None if matches!(how, Resume::Tries(_)) => {
            for &sample in &samples {
                add(sample);
            }
            Resumed::Pool(from_cpu)
        }
        None => Resumed::Busy,
    };
    // The samples are no secret worth more than the generator they went
    // into, but are not left on the stack either.
    for slot in samples.iter_mut() {
        // SAFETY: a valid, aligned u64 of this frame.
        unsafe { core::ptr::write_volatile(slot, 0) };
    }
    said
}

/// How `resumed` takes the generator's lock.
#[derive(Clone, Copy)]
pub enum Resume {
    /// Only if it is free now.
    Now,
    /// Waiting for it: every CPU is running, so its holder lets it go.
    Wait,
    /// Up to this many tries, then into the pool.
    Tries(u32),
}

/// What `resumed` did; each with how many samples came from the CPU.
#[derive(Clone, Copy)]
pub enum Resumed {
    Stirred(usize),
    Pool(usize),
    /// `Resume::Now` found the lock taken: nothing stirred.
    Busy,
}

/// A random number for the kernel's own use: where a program's stack
/// and memory go (K25). From the same generator as RANDOM.
pub fn number() -> u64 {
    add(arch::clock());
    let pool = POOL.swap(0, Ordering::Relaxed);
    let key = GENERATOR.lock().split(pool);
    let mut bytes = [0u8; 8];
    chacha::stream(&key, 0, &mut bytes);
    u64::from_le_bytes(bytes)
}

/// RANDOM: fills `length` bytes at `buffer`.
pub fn fill(buffer: u64, length: u64) -> Result<u64, abi::Error> {
    if length > abi::RANDOM_MAX {
        return Err(abi::Error::InvalidArgument);
    }
    add(arch::clock());
    let pool = POOL.swap(0, Ordering::Relaxed);
    let key = GENERATOR.lock().split(pool);
    // Made and copied a page at a time, with no lock held: the key is
    // this request's alone.
    let mut chunk = [0u8; 4096];
    let mut counter = 0;
    let mut done = 0;
    while done < length {
        let n = (length - done).min(chunk.len() as u64) as usize;
        counter = chacha::stream(&key, counter, &mut chunk[..n]);
        // With no lock held, a page the machine has no frame for is
        // waited for (K86's rest), as the program's own touch would.
        crate::process::copy_to_user_waiting(buffer + done, &chunk[..n])?;
        done += n as u64;
    }
    Ok(length)
}
