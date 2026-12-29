//! The time page (spawn-fast-1, abi::timepage): the clock's line, in one
//! page every program may map read-only and read without a system call.
//!
//! One page of the kernel's, made at boot (`init`) and kept for ever, the
//! same for every program. The kernel writes it whenever the line moves
//! (`publish`, from clock.rs: the clock's start, the rate refined, a
//! resume from hibernation, the time of day set or slewed); a program
//! asks for a handle once (call::TIME_PAGE), READ only, and maps it
//! read-only. With no page - none made, or no memory for one - the call
//! is NotFound and the program asks CLOCK, as before.
//!
//! Safe to hand to anyone: it holds only what CLOCK says to anyone
//! (abi::timepage's table), no handle and no address; the handle has
//! READ alone (and DUPLICATE, so a program may hand it on), so nothing
//! ever maps it writable; and it is the kernel's to write only through
//! its own address (the direct map).

use alloc::sync::Arc;
use core::sync::atomic::{AtomicPtr, Ordering};

use abi::timepage::{counter, Page};
use kernel64::memory::addr::{phys_to_virt, PhysAddr};

use crate::irqlock::IrqLock;
use crate::memory_object::MemoryObject;

/// How a program reads the counter under the clock: the TSC on x86-64,
/// which the clock is (arch/x86_64's controller, `now`) and which this
/// kernel leaves readable in user mode (CR4.TSD clear). Elsewhere none
/// yet: AArch64's virtual counter and RISC-V's time CSR would need the
/// kernel to let programs read them (CNTKCTL_EL1, scounteren) and a
/// reading in abi::timepage - programs there ask CLOCK.
#[cfg(target_arch = "x86_64")]
const COUNTER: u64 = counter::X86_TSC;
#[cfg(not(target_arch = "x86_64"))]
const COUNTER: u64 = counter::NONE;

/// The page, through the direct map; null until `init`.
static PAGE: AtomicPtr<Page> = AtomicPtr::new(core::ptr::null_mut());
/// The memory object it is, one reference of it held for ever (an
/// `Arc::into_raw`); null until `init`.
static OBJECT: AtomicPtr<MemoryObject> = AtomicPtr::new(core::ptr::null_mut());
/// One writer at a time (abi::timepage's write rule), with interrupts
/// off: a resume writes with them off already.
static WRITING: IrqLock<()> = IrqLock::new(());

/// Makes the page and writes the clock's line into it. Once, at boot,
/// before the first program; nothing (programs ask CLOCK) if there is no
/// memory for it.
pub fn init() {
    if !OBJECT.load(Ordering::Acquire).is_null() {
        return;
    }
    let Some((object, physical)) = MemoryObject::contiguous(1) else {
        kprintln!("[clock] no memory for the time page: programs ask the kernel the time");
        return;
    };
    // SAFETY: a fresh frame of the kernel's, zeroed, page aligned, through
    // the direct map: a `Page` of zeros (SEQ even, COUNTER NONE) is
    // valid, and its words are atomics, read by programs as they change.
    let page = phys_to_virt(PhysAddr::new(physical)).as_mut_ptr::<Page>();
    OBJECT.store(Arc::into_raw(Arc::new(object)).cast_mut(), Ordering::Release);
    PAGE.store(page, Ordering::Release);
    publish();
}

/// Writes the clock's line as it is now. Called after every change of
/// it (clock.rs); nothing before `init`. The line is read under the
/// writers' lock, so the last change's publish writes the last line.
pub fn publish() {
    let page = PAGE.load(Ordering::Acquire);
    if page.is_null() {
        return;
    }
    let _writing = WRITING.lock();
    let line = crate::clock::page_line(COUNTER);
    // SAFETY: the page `init` made, never freed (OBJECT's reference).
    unsafe { (*page).write(&line) };
}

/// call::TIME_PAGE: a handle to the page for the caller, READ (and
/// DUPLICATE) only. NotFound with no page.
pub fn handle() -> Result<u64, abi::Error> {
    let object = OBJECT.load(Ordering::Acquire);
    if object.is_null() {
        return Err(abi::Error::NotFound);
    }
    // SAFETY: the `Arc::into_raw` `init` stored, whose reference is never
    // given back: the count can be raised and a new `Arc` taken.
    let object = unsafe {
        Arc::increment_strong_count(object);
        Arc::from_raw(object)
    };
    let process = crate::process::current().ok_or(abi::Error::NotFound)?;
    let rights = kernel64::cap::Rights(abi::rights::READ | abi::rights::DUPLICATE);
    let handle = process.handles.lock().insert(crate::ipc::Object::Memory(object), rights);
    handle
}
