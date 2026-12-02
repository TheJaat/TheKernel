//! Memory objects: physical pages as a kernel object.
//!
//! A memory object is a list of physical frames. A handle to one lets a
//! process map those frames into its address space - and two processes
//! mapping the same object see the same bytes, with no copying: what
//! one writes, the other reads. That is how large data moves between
//! processes (pixels, file contents, network packets), where copying it
//! through channel messages would cost too much.
//!
//! Lifetime: the frames are freed when the last reference goes - and a
//! mapping is a reference, not just a handle. Closing the handle of an
//! object that is still mapped leaves the mapping working; the pages go
//! once the mapping is gone too. So no process can ever be left with a
//! mapping of a page that was freed and reused for something else.
//!
//! Most objects own their frames. A device object instead names fixed
//! physical memory - the framebuffer - and frees nothing.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use alloc::sync::Arc;

use kernel64::account::Account;
use kernel64::memory::addr::{phys_to_virt, PhysAddr, PAGE_SIZE};
use kernel64::paging::Flags;

use crate::mm;

pub struct MemoryObject {
    frames: Vec<PhysAddr>,
    owned: bool,
    /// Extra page flags for every mapping - caching, for devices.
    pub cache: Flags,
    /// The account its pages are counted against, if any: its maker's
    /// (MEMORY_CREATE). They are given back when it goes.
    account: Option<Arc<Account>>,
    /// Its maker's priority (MEMORY_CREATE), for a program started from
    /// it: a child takes its parent's `nice` (K190, journal entry 130).
    maker_priority: Option<i64>,
    /// Its writable mappings, and SEALED (J58): sealed, no writable
    /// mapping can be made again. One word, so that a seal and a writable
    /// mapping cannot both pass their checks at once.
    writers: AtomicU64,
    /// Whether it can be sealed: only plain memory. A device's, or DMA
    /// memory, can be written by hardware or the kernel whatever the
    /// mappings say.
    sealable: bool,
}

/// Frames in a 2 MiB page.
pub const BIG_FRAMES: u64 = 512;

/// `writers`' bit for a sealed object.
const SEALED: u64 = 1 << 63;

impl MemoryObject {
    /// `pages` fresh, zeroed frames. None if memory runs out.
    pub fn new(pages: u64) -> Option<MemoryObject> {
        let mut object = MemoryObject {
            frames: Vec::new(),
            owned: true,
            cache: Flags::NONE,
            account: None,
            maker_priority: None,
            writers: AtomicU64::new(0),
            sealable: true,
        };
        // The list's room first, refused rather than a panic if the heap
        // has none (K85); then a program's frames, outside the kernel's
        // reserve.
        object.frames.try_reserve_exact(pages as usize).ok()?;
        // The frames taken under the allocator's lock; zeroed after it,
        // with interrupts on. The lock is an IrqLock: zeroing bigobj's
        // 1.5 GiB inside it took 1.46 s, in which this CPU took no
        // interrupt and every other CPU wanting a page waited - CPU 0
        // "had no tick for 1470 ms", and a service init pinged then
        // could not answer in its 2 s once the host was busy too
        // (K?-watchdog-under-load, TheTaaJ entry NNN). Nobody else can
        // see these frames yet. Should taking them fail part-way, the
        // object is dropped, and gives back what it had.
        mm::with_frames(|frames| {
            // 2 MiB at a time while it can (K93): 512 frames side by side,
            // which a mapping can then map as one big page.
            while pages - object.frames.len() as u64 >= BIG_FRAMES && frames.program_can_take(BIG_FRAMES as usize) {
                let Some(block) = frames.allocate_block(9) else { break };
                object.frames.extend((0..BIG_FRAMES).map(|n| PhysAddr::new(block.as_u64() + n * PAGE_SIZE)));
            }
            while (object.frames.len() as u64) < pages {
                let frame = frames.allocate_for_program()?;
                object.frames.push(frame);
            }
            Some(())
        })?;
        for &frame in &object.frames {
            // SAFETY: a fresh frame of this object's, through the direct
            // map. Zeroed: whatever the last owner left there must not leak.
            unsafe { phys_to_virt(frame).as_mut_ptr::<u8>().write_bytes(0, PAGE_SIZE as usize) };
        }
        Some(object)
    }

    /// `pages` fresh, zeroed frames side by side, and where they start -
    /// for DMA: a device that reads and writes memory itself knows only
    /// physical addresses, and a buffer must be one unbroken range of
    /// them. None if no run that long is free.
    pub fn contiguous(pages: u64) -> Option<(MemoryObject, u64)> {
        let mut frames: Vec<PhysAddr> = Vec::new();
        frames.try_reserve_exact(pages as usize).ok()?;
        let start = mm::with_frames(|frames| frames.allocate_contiguous_for_program(pages as usize))?;
        frames.extend((0..pages).map(|n| PhysAddr::new(start.as_u64() + n * PAGE_SIZE)));
        // SAFETY: fresh frames, through the direct map.
        unsafe { phys_to_virt(start).as_mut_ptr::<u8>().write_bytes(0, (pages * PAGE_SIZE) as usize) };
        let object = MemoryObject {
            frames,
            owned: true,
            cache: Flags::NONE,
            account: None,
            maker_priority: None,
            writers: AtomicU64::new(0),
            sealable: false,
        };
        Some((object, start.as_u64()))
    }

    /// Fixed physical memory - a device's - starting at `physical`.
    pub fn device(physical: u64, bytes: u64, cache: Flags) -> MemoryObject {
        let first = physical & !(PAGE_SIZE - 1);
        let end = (physical + bytes + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
        let frames = (first..end).step_by(PAGE_SIZE as usize).map(PhysAddr::new).collect();
        MemoryObject { frames, owned: false, cache, account: None, maker_priority: None, writers: AtomicU64::new(0), sealable: false }
    }

    /// Counts its pages against `account` from now on - they were
    /// charged to it already - until it is dropped.
    pub fn charged_to(&mut self, account: Arc<Account>) {
        self.account = Some(account);
    }

    /// Records its maker's priority, for a program started from it.
    pub fn made_at(&mut self, priority: i64) {
        self.maker_priority = Some(priority);
    }

    /// Its maker's priority, if a program made it.
    pub fn maker_priority(&self) -> Option<i64> {
        self.maker_priority
    }

    /// The account its pages are counted against: its maker's.
    pub fn account(&self) -> Option<&Arc<Account>> {
        self.account.as_ref()
    }

    /// Seals it (J58): no writable mapping from now on. AccessDenied while
    /// one exists; InvalidArgument if it is not plain memory.
    pub fn seal(&self) -> Result<(), abi::Error> {
        if !self.sealable {
            return Err(abi::Error::InvalidArgument);
        }
        match self.writers.compare_exchange(0, SEALED, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => Ok(()),
            Err(SEALED) => Ok(()),
            Err(_) => Err(abi::Error::AccessDenied),
        }
    }

    pub fn sealed(&self) -> bool {
        self.writers.load(Ordering::Acquire) & SEALED != 0
    }

    /// Counts a writable mapping about to be made; false if sealed. Each
    /// true is given back by `writable_unmapped`.
    pub fn writable_mapped(&self) -> bool {
        self.writers.try_update(Ordering::AcqRel, Ordering::Acquire, |n| (n & SEALED == 0).then_some(n + 1)).is_ok()
    }

    pub fn writable_unmapped(&self) {
        self.writers.fetch_sub(1, Ordering::AcqRel);
    }

    /// Whether the object's frames are its own (not a device's).
    pub fn owned(&self) -> bool {
        self.owned
    }

    /// A new object holding a copy of this one's bytes - for the kernel
    /// to read what a process prepared (a program file) without anyone
    /// changing it meanwhile, when someone else could. In fresh frames,
    /// not the kernel's heap: they go back to the frame allocator when
    /// the copy is dropped, however big it was. None if memory runs out.
    pub fn copy(&self) -> Option<MemoryObject> {
        let copy = MemoryObject::new(self.frames.len() as u64)?;
        for (&from, &to) in self.frames.iter().zip(&copy.frames) {
            // SAFETY: two frames, through the direct map: `to` is the
            // copy's own and fresh; `from` is this object's.
            unsafe {
                phys_to_virt(to)
                    .as_mut_ptr::<u8>()
                    .copy_from_nonoverlapping(phys_to_virt(from).as_ptr::<u8>(), PAGE_SIZE as usize)
            };
        }
        Some(copy)
    }

    pub fn frames(&self) -> &[PhysAddr] {
        &self.frames
    }

    pub fn size(&self) -> u64 {
        self.frames.len() as u64 * PAGE_SIZE
    }
}

/// A program file is read straight out of the object's pages.
impl kernel64::elf::Source for MemoryObject {
    fn file_size(&self) -> u64 {
        self.size()
    }

    fn read(&self, offset: u64, out: &mut [u8]) {
        let mut done = 0;
        while done < out.len() {
            let at = offset + done as u64;
            let frame = self.frames[(at / PAGE_SIZE) as usize];
            let within = (at % PAGE_SIZE) as usize;
            let n = (PAGE_SIZE as usize - within).min(out.len() - done);
            // SAFETY: a frame of this object, through the direct map;
            // `within + n` stays inside the page.
            let page = unsafe { core::slice::from_raw_parts(phys_to_virt(frame).as_ptr::<u8>(), PAGE_SIZE as usize) };
            out[done..done + n].copy_from_slice(&page[within..within + n]);
            done += n;
        }
    }
}

impl Drop for MemoryObject {
    fn drop(&mut self) {
        if let Some(account) = &self.account {
            account.uncharge(self.frames.len() as u64);
        }
        if self.owned {
            mm::with_frames(|frames| {
                for &frame in &self.frames {
                    frames.free(frame);
                }
            });
        }
    }
}
