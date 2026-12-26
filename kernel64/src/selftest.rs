//! Checks the kernel runs on itself at every boot.
//!
//! The host tests prove the algorithms; these prove the wiring - that
//! the real frame allocator, the real page tables and the real heap work
//! on the real machine. Each one asserts, so a failure is a kernel panic
//! with the exact line, and `make boot64-test` fails on it.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use kernel64::memory::addr::{phys_to_virt, PhysAddr, VirtAddr, BIG_PAGE_ORDER, BIG_PAGE_SIZE};
use kernel64::paging::{Flags, PageSize};

use crate::arch::{self, mmu};
use crate::irqlock::IrqLock;
use crate::{interrupts, mm, threads};

// LoongArch (K170) runs no thread with FP registers yet - the kernel is
// soft-float and the FPU stays off until programs (context.rs there) -
// so there is nothing for this check to keep.
#[cfg(not(target_arch = "loongarch64"))]
mod fpu;
mod system;
mod user;
pub use system::{console_cost, pressure, serial, smp, wakeups};
pub use user::{debugger, files, ipc, kill, user};
#[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
pub use user::disk;

/// `selftest=quick` on the kernel's command line (K259): a boot for use,
/// not for testing. The memory checks (`run`) and the timer's still run
/// - they are quick, and a machine whose memory or tick is wrong should
/// stop before anything else starts - but the checks that start threads,
/// programs and services of their own (threads, CPUs, wake-ups, memory
/// pressure, the serial interrupt, programs, IPC, files, kill, the first
/// disk) are left out: they check the kernel's wiring, which the tests
/// do on every change, not this machine. Off unless asked for: no test's
/// boot has the option, so every `[selftest]` line a check looks for is
/// still printed.
static QUICK: AtomicBool = AtomicBool::new(false);

/// Called for the command line's `selftest=quick`.
pub fn set_quick() {
    QUICK.store(true, Ordering::Relaxed);
}

/// Whether this boot runs every self-test (the default) or only the
/// quick ones.
pub fn full() -> bool {
    !QUICK.load(Ordering::Relaxed)
}

/// What a quick boot says instead of the checks it leaves out - not a
/// `[selftest]` line, so nothing counting those mistakes it for one.
pub fn say_skipped() {
    kprintln!("[kernel] self-tests: the quick ones only (selftest=quick) - threads, CPUs, programs, IPC, files and kill not checked this boot");
}

pub fn run() {
    frames();
    top_of_memory();
    paging();
    protections();
    heap();
    composed();
    kprintln!("[selftest] memory: all passed");
}

/// A composed object (spawn-5) is its pieces' own frames, sealed; only
/// sealed pieces are taken; and the frames stay until the last holder
/// of them - the pieces or the composed object - goes.
fn composed() {
    use crate::memory_object::MemoryObject;
    let a = Arc::new(MemoryObject::new(2).expect("two pages"));
    let b = Arc::new(MemoryObject::new(3).expect("three pages"));
    // Unsealed: refused.
    assert!(MemoryObject::composed(&[(Arc::clone(&a), 0, 1)]).is_err(), "an unsealed piece was taken");
    a.seal().expect("a sealed");
    b.seal().expect("b sealed");
    // Past the end, or empty: refused.
    assert!(MemoryObject::composed(&[(Arc::clone(&a), 1, 2)]).is_err(), "a piece past its object's end was taken");
    assert!(MemoryObject::composed(&[(Arc::clone(&a), 0, 0)]).is_err(), "an empty piece was taken");
    let whole = MemoryObject::composed(&[(Arc::clone(&a), 1, 1), (Arc::clone(&b), 0, 2)]).expect("composed");
    assert!(whole.sealed(), "a composed object is not sealed");
    assert!(!whole.writable_mapped(), "a composed object could be mapped writable");
    assert_eq!(whole.frames(), &[a.frames()[1], b.frames()[0], b.frames()[1]], "a composed object's frames are not its pieces'");
    // The pieces gone, their frames stay: the composed object holds them.
    let kept = a.frames()[1];
    drop((a, b));
    assert!(!mm::with_frames(|frames| frames.is_free(kept)), "a composed object's frame was freed under it");
    drop(whole);
    // (Free frames are not counted before and after: the kernel's heap
    // may take one for the lists meanwhile.)
    assert!(mm::with_frames(|frames| frames.is_free(kept)), "a composed object's frame was not freed with its last holder");
    kprintln!("[selftest] composed memory: its pieces' frames, sealed; only sealed pieces; freed with the last holder");
}

fn frames() {
    mm::with_memory(|_, frames| {
        let before = frames.free_frames();
        let a = frames.allocate().expect("no free frame");
        let b = frames.allocate().expect("no free frame");
        assert_ne!(a, b);
        frames.free(a);
        assert!(frames.is_free(a), "a freed frame is not free");
        frames.free(b);
        assert_eq!(frames.free_frames(), before);
        // A block for a 2 MiB page (K90): on its own boundary, and given
        // back whole.
        let blocks = frames.free_blocks();
        // (32 or 512 MiB with AArch64's bigger pages: K205.)
        let order = BIG_PAGE_ORDER as usize;
        let big = frames.allocate_block(order).expect("no free block for a big page");
        assert_eq!(big.as_u64() % BIG_PAGE_SIZE, 0, "a big page's block off its boundary");
        frames.free_block(big, order);
        assert_eq!(frames.free_blocks(), blocks, "a block given back did not join its buddies again");

        // The kernel's own memory must never be handed out: first
        // page, last page, and the page under the boot stack (not
        // mapped, but still the image's).
        let layout = mm::kernel_layout();
        for address in [layout.text.start, layout.rodata.start, layout.data.end - 1, layout.stack_guard] {
            let physical = PhysAddr::new(mmu::kernel_physical(address));
            assert!(!frames.is_free(physical), "the kernel's page at {address:#x} is free memory");
        }
    });
    kprintln!("[selftest] frames: allocate, free, a 2 MiB block and back; the kernel's own are not free");
}

/// The frame allocator hands out the lowest blocks first, so nothing
/// else at boot goes near the top of memory - where a memory map read
/// wrongly, or a direct map that stops short, would show. Take the
/// highest free frame and use it.
fn top_of_memory() {
    let frame = mm::with_frames(|frames| frames.allocate_highest()).expect("no free frame");
    let pointer = phys_to_virt(frame).as_mut_ptr::<u64>();
    // SAFETY: the frame was allocated a moment ago, so nothing else
    // uses it; that the direct map reaches it is what is being checked
    // (if not, this is a page fault with the address in it).
    unsafe {
        for word in 0..512 {
            pointer.add(word).write_volatile(0x7461_616A_0000_0000 | word as u64);
        }
        for word in 0..512 {
            assert_eq!(pointer.add(word).read_volatile(), 0x7461_616A_0000_0000 | word as u64, "word {word} of the top frame");
        }
    }
    mm::with_frames(|frames| frames.free(frame));
    kprintln!("[selftest] top of memory: the highest free frame, at {:#x}, written and read back", frame.as_u64());
}

/// An address nothing else uses.
const TEST_PAGE: u64 = 0xFFFF_D000_0000_0000;

fn paging() {
    mm::with_memory(|tables, frames| {
        let virt = VirtAddr::new(TEST_PAGE);
        let frame = frames.allocate().expect("no free frame");
        tables
            .map(virt, frame, PageSize::Size4K, Flags::WRITABLE | mm::no_execute(), frames)
            .expect("mapping the test page failed");
        mmu::commit_mappings();

        // Write through the new mapping, read through the direct map:
        // the same physical memory, seen at two virtual addresses.
        let page = virt.as_mut_ptr::<u64>();
        let alias = phys_to_virt(frame).as_ptr::<u64>();
        // SAFETY: both point at the frame just mapped, which nothing
        // else uses.
        unsafe {
            page.write_volatile(0x5441_414A_0000_0001);
            assert_eq!(alias.read_volatile(), 0x5441_414A_0000_0001);
        }
        assert_eq!(tables.translate(virt).map(|t| t.physical), Some(frame));

        assert_eq!(tables.unmap(virt), Some(frame));
        mmu::flush(TEST_PAGE);
        assert_eq!(tables.translate(virt), None);
        frames.free(frame);
    });
    kprintln!("[selftest] paging: map, alias through the direct map, unmap");
    if kernel64::paging::Format::native().levels() == 5 {
        five_level_page();
    }
}

/// Above the 48-bit kernel half: an address a four-level CPU cannot
/// even form (not canonical there), in the fifth level's first kernel
/// entry (K205).
const FIVE_LEVEL_PAGE: u64 = 0xFF00_0000_0000_0000;

fn five_level_page() {
    mm::with_memory(|tables, frames| {
        let virt = VirtAddr::new(FIVE_LEVEL_PAGE);
        let frame = frames.allocate().expect("no free frame");
        tables
            .map(virt, frame, PageSize::Size4K, Flags::WRITABLE | mm::no_execute(), frames)
            .expect("mapping the five-level test page failed");
        mmu::commit_mappings();
        let page = virt.as_mut_ptr::<u64>();
        let alias = phys_to_virt(frame).as_ptr::<u64>();
        // SAFETY: both point at the frame just mapped, which nothing else
        // uses; a CPU not walking five levels faults here, with the
        // address in the report.
        unsafe {
            page.write_volatile(0x4C41_3537_0000_0005);
            assert_eq!(alias.read_volatile(), 0x4C41_3537_0000_0005);
        }
        assert_eq!(tables.unmap(virt), Some(frame));
        mmu::flush(FIVE_LEVEL_PAGE);
        assert_eq!(tables.translate(virt), None);
        frames.free(frame);
    });
    kprintln!("[selftest] paging: five levels - a page at {FIVE_LEVEL_PAGE:#x} mapped, written, read through the direct map, unmapped");
}

/// An immutable static, so it lands in .rodata.
static READ_ONLY: u64 = 7;
/// A mutable one, in .data/.bss.
static WRITABLE: AtomicU64 = AtomicU64::new(0);

/// The kernel's own mappings have the permissions linker.ld intends.
fn protections() {
    mm::with_memory(|tables, _| {
        let flags = |address: u64| tables.translate(VirtAddr::new(address)).map(|t| t.flags);
        let nx = mm::no_execute();

        let code = flags(run as *const () as u64).expect("kernel code is unmapped");
        assert!(!code.contains(Flags::WRITABLE) && !code.contains(Flags::NO_EXECUTE), "code is {code:?}");

        let rodata = flags(&raw const READ_ONLY as u64).expect("rodata is unmapped");
        assert!(!rodata.contains(Flags::WRITABLE) && rodata.contains(nx), "rodata is {rodata:?}");

        WRITABLE.fetch_add(1, Ordering::Relaxed);
        let data = flags(&raw const WRITABLE as u64).expect("data is unmapped");
        assert!(data.contains(Flags::WRITABLE | nx), "data is {data:?}");

        assert_eq!(flags(0), None, "the null page must be unmapped");
        assert_eq!(flags(mm::kernel_layout().stack_guard), None, "the stack guard must be unmapped");
    });
    kprintln!("[selftest] protections: code RX, rodata R, data RW+NX, null and stack guard unmapped");
}

fn heap() {
    let (used_before, total_before) = mm::heap_usage();
    {
        let boxed = Box::new(42u64);
        assert_eq!(*boxed, 42);

        // 4 MiB - well past the initial 1 MiB, so the heap has to grow.
        let numbers: Vec<u64> = (0..512 * 1024).collect();
        let sum: u64 = numbers.iter().sum();
        assert_eq!(sum, 512 * 1024 * (512 * 1024 - 1) / 2);

        let mut text = String::from("Hello");
        text.push_str(", heap");
        assert_eq!(format!("{text}!"), "Hello, heap!");

        let (_, total) = mm::heap_usage();
        assert!(total > total_before, "the heap did not grow");
        kprintln!("[selftest] heap: Box, Vec, String; grew from {} KiB to {} KiB", total_before / 1024, total / 1024);
    }
    let (used_after, total_after) = mm::heap_usage();
    assert_eq!(used_after, used_before, "dropping everything did not free everything");
    // The 4 MiB gone left a free tail: given back, its frames free again
    // (K85).
    // Counted wherever they are: an idle CPU may move frames from the
    // allocator to its zeroed pool meanwhile (spawn-6).
    let free_before = mm::free_frames_anywhere();
    let pages = mm::trim_heap();
    let (_, total_trimmed) = mm::heap_usage();
    let free_after = mm::free_frames_anywhere();
    assert!(pages > 0, "the heap gave nothing back");
    assert_eq!(total_trimmed + pages * kernel64::memory::addr::PAGE_SIZE as usize, total_after, "the heap's size did not come down by what it gave back");
    assert!(free_after >= free_before + pages, "the frames given back are not free");
    // And it grows again.
    let again: Vec<u64> = (0..256 * 1024).collect();
    assert_eq!(again[256 * 1024 - 1], 256 * 1024 - 1);
    drop(again);
    kprintln!("[selftest] heap: gave back {} KiB it no longer used, and grew again", pages * 4);
}

/// The timer interrupt arrives, at the rate it was set to: ten ticks,
/// timed with a clock that does not depend on it (on a PC the TSC,
/// calibrated separately against the PIT; on AArch64 the CPU's
/// counter).
pub fn timer() {
    use kernel64::tickwindow::{ms_down, ms_up, share_over, share_within, Bracket, Ran, Rate, RateWindow, TickWindow, Wait};
    // The interrupts themselves, not the ticks: the tick count is worked
    // out from the counter (clock.rs), and measuring it with the counter
    // would measure nothing.
    let tsc_hz = arch::clock_hz().max(1);
    let expected = 10 * 1000 / interrupts::HZ;
    // Watched by spinning, not waiting: the longest gap between two
    // looks at the counter says whether the host stopped this CPU in the
    // window (tick-window-1, `kernel64::tickwindow`). A window it
    // stopped says nothing and is measured again; one it did not must
    // have the rate, or the timer is wrong - at once, not retried. A
    // loaded host can spoil many windows in a row (the night test saw
    // stops of 270 ms), so up to TIMER_TRIES; if every one was stopped,
    // the last is held to the old, generous bounds.
    const TIMER_TRIES: usize = 20;
    let limit = tsc_hz * 4 * expected / 1000;
    // First the timer seen to interrupt at all, then once more, by
    // spinning: a timer never armed fails at the first, and one that
    // stops after one interrupt at the second, where waiting (`wfi`,
    // `hlt`) would wait for ever (tick-window-2). Only the time this CPU
    // ran counts (gaps of a quarter period or more are the host's: it
    // has stopped one for 31 s), with a backstop in the counter's time
    // for a CPU that hardly runs at all. The windows are spun too.
    arch::enable_interrupts();
    for which in ["first", "second"] {
        let seen = interrupts::timer_interrupts();
        let mut ran = Ran::new(arch::clock(), tsc_hz, interrupts::HZ);
        while interrupts::timer_interrupts() == seen {
            match ran.wait(arch::clock(), limit) {
                Wait::Going => core::hint::spin_loop(),
                Wait::Ran => panic!("no {which} timer interrupt came in {} ms that this CPU ran with interrupts on", ms_down(ran.ran, tsc_hz)),
                Wait::Backstop => panic!("no {which} timer interrupt came: {}", ran.backstop_said()),
            }
        }
    }
    let (mut tries, mut stopped_windows, mut delayed_windows, mut longest_stop) = (0, 0, 0, 0);
    let (window, start, end) = loop {
        tries += 1;
        let mut start = None;
        let mut end = None;
        // The tick count read, bracketed, as the window starts and ends;
        // checked against the counter below.
        let window = {
            let mut lined_up = None::<u64>;
            RateWindow::measure(arch::clock, || {
                let n = interrupts::timer_interrupts();
                match lined_up {
                    None => lined_up = Some(n),
                    Some(first) if n != first && start.is_none() => start = Some(Bracket::read(arch::clock, interrupts::ticks)),
                    _ => {}
                }
                n
            }, 10, limit)
        };
        if window.interrupts >= 10 {
            end = Some(Bracket::read(arch::clock, interrupts::ticks));
        }
        let ms = ms_down(window.steps, tsc_hz);
        match window.judge(tsc_hz, interrupts::HZ) {
            Rate::Right => break (window, start, end),
            Rate::Wrong => panic!(
                "{} timer interrupts in {ms} ms, expected 10 in {expected}, and this CPU ran all through (longest away {} us; try {tries})",
                window.interrupts,
                window.longest_gap * 1_000_000 / tsc_hz
            ),
            // Said once, after: a line printed now would be written out
            // by the next windows' tick handlers, and spoil them too.
            // Held back (tick-window-2): one or two interrupts came late
            // with the CPU running - TCG's APIC timer is delivered by
            // QEMU's main loop - and the rest stayed on the timer's grid.
            rate @ (Rate::Stopped | Rate::Delayed) if tries < TIMER_TRIES => {
                if rate == Rate::Stopped {
                    stopped_windows += 1;
                    longest_stop = longest_stop.max(window.longest_gap);
                } else {
                    delayed_windows += 1;
                }
            }
            // The old bounds, after TIMER_TRIES windows set aside. Safe
            // only because no wrong rate is ever set aside as held back:
            // a stopped window's CPU was away (the gap rule), and the grid
            // rule (`RateWindow::delayed`) never calls a wrong rate
            // Delayed - otherwise a timer twice too slow would reach here
            // and pass at 200 ms. Raising `MOST_HELD`, or loosening the
            // grid, needs that checked again (tickwindow's tests sweep
            // wrong rates, with jitter, for it).
            rate @ (Rate::Stopped | Rate::Delayed) => {
                if rate == Rate::Stopped {
                    stopped_windows += 1;
                } else {
                    delayed_windows += 1;
                }
                let rate_ok = window.interrupts >= 10 && ms >= expected / 2 && ms <= expected * 3;
                assert!(
                    rate_ok,
                    "{} timer interrupts in {ms} ms, expected 10 in {expected}: in each of {tries} tries the host stopped this CPU ({stopped_windows}) or held an interrupt back ({delayed_windows})",
                    window.interrupts
                );
                kprintln!(
                    "[selftest] timer: in each of {tries} windows the host stopped this CPU ({stopped_windows}) or held an interrupt back ({delayed_windows}); the last held to {}-{} ms",
                    expected / 2,
                    expected * 3
                );
                break (window, start, end);
            }
        }
    };
    if stopped_windows > 0 && tries < TIMER_TRIES {
        kprintln!("[selftest] timer: {stopped_windows} windows set aside: the host stopped this CPU in them, for up to {} ms (a busy host)", ms_up(longest_stop, tsc_hz));
    }
    if delayed_windows > 0 && tries < TIMER_TRIES {
        kprintln!("[selftest] timer: {delayed_windows} windows set aside: one or two interrupts in each came late, off the timer's grid, while this CPU ran (a busy host delivering them)");
    }
    let ms = ms_down(window.steps, tsc_hz);
    // And the clock: the ticks it counted across the window, held to the
    // counter's time between the two bracketed readings - however much
    // of it the host took (rule 1 of `tickwindow`). It was "at least the
    // periods in `ms` less one", with `ms` timed from before the first
    // reading to after the second: a stop between a reading and its
    // timing could fail a true count.
    let (Some((start_ticks, start)), Some((ticks, end))) = (start, end) else {
        panic!(
            "the timer self-test's window has no tick reading at its {}: {} interrupts came after the line-up, not 10",
            if start.is_none() { "start" } else { "end" },
            window.interrupts
        );
    };
    let counted = ticks - start_ticks;
    let allowed = TickWindow::new(start, end, tsc_hz, interrupts::HZ, !crate::clock::started());
    assert!(
        allowed.holds(counted),
        "the clock counted {counted} ticks across ten interrupts, {} to {} by the counter's {}-{} ms",
        allowed.least,
        allowed.most,
        ms_down(allowed.shortest, tsc_hz),
        ms_up(allowed.longest, tsc_hz)
    );
    let (monotonic, realtime) = (crate::clock::monotonic(), crate::clock::realtime());
    assert!(realtime >= monotonic, "the time of day is before boot");
    kprintln!(
        "[selftest] timer: 10 interrupts in {ms} ms (expected {expected}); the clock says {} ms since it started, {ticks} ticks",
        monotonic / 1_000_000
    );

    // Late interrupts (J53, journal entry 128). A virtual machine whose
    // host is busy delivers timer interrupts late, two or three at once
    // as one; the tick count must keep the time all the same - it is
    // read from the counter (clock.rs), not counted from interrupts. Here
    // the lateness is made on purpose: this CPU ignores interrupts for
    // 35 ms, three ticks and a half, and then the tick count must have
    // moved on by at least three, at once - one interrupt, waiting, comes
    // then. Counting interrupts again (the mutation of entry 097, which
    // no test caught) makes it one, on x86, where a late interrupt is one
    // call of timer_tick.
    let hz = tsc_hz;
    let were_enabled = arch::disable_interrupts();
    // Both readings bracketed by the counter, and the 35 ms counted from
    // the first bracket's end (tick-window-1): a stop anywhere is in
    // the counter's time.
    let (before, start) = Bracket::read(arch::clock, interrupts::ticks);
    while (arch::clock() - start.last) * 1000 / hz < 35 {
        core::hint::spin_loop();
    }
    let interrupts_before = interrupts::timer_interrupts();
    arch::restore_interrupts(were_enabled);
    // The interrupt that waited, then the count.
    let waited = arch::clock();
    while interrupts::timer_interrupts() == interrupts_before && (arch::clock() - waited) * 1000 / hz < 20 {
        core::hint::spin_loop();
    }
    let came = interrupts::timer_interrupts() - interrupts_before;
    let (after, end) = Bracket::read(arch::clock, interrupts::ticks);
    let moved = after - before;
    // At least the 3 periods in 35 ms; more if the host stopped this
    // machine meanwhile, and then never more than the periods that
    // passed by the counter, plus one. A count running ahead of the
    // counter is a bug; a large one that keeps to it is only a busy host.
    let allowed = TickWindow::new(start, end, hz, interrupts::HZ, !crate::clock::started());
    let elapsed = ms_up(allowed.longest, hz);
    let least = allowed.least.max(3);
    assert!(moved >= least, "after 35 ms without interrupts the tick count moved on by {moved}, not the {least} ticks that passed");
    assert!(moved <= allowed.most, "the tick count moved on by {moved} in {elapsed} ms: more than the {} periods that passed", allowed.most);
    kprintln!("[selftest] late interrupts: 35 ms without any, then {came} came; the tick count moved on by {moved} (at least 3) in {elapsed} ms");

    // Interrupt time (irq-time-1): the handlers open and close their
    // CPU's clock. Five timer interrupts with this CPU busy here: their
    // handlers' time must have been counted (more than nothing), and
    // must be well under the time that passed - a handler that left its
    // clock open would make it all of it. Up to half a tick may be the
    // serial port's (`console::SHARE_NS`), so the bound is three
    // quarters. One CPU still: nothing moves this thread meanwhile.
    // Not where the clock has not started yet (LoongArch here): nothing
    // is timed then, and no thread is charged either (`threads::charge`
    // counts from the clock too).
    if !crate::clock::started() {
        kprintln!("[selftest] interrupt time: not timed - the clock has not started (irq-time-1)");
        return;
    }
    // Waited for by this CPU's own time (tick-window-1, `tickwindow::Ran`,
    // with its backstop). A stop inside a handler is counted as the
    // handler's time, and could make it most of the window; so the share
    // is judged with the time the CPU was away (gaps of a quarter period
    // or more) taken out of both sides, which no stop can fail
    // (tick-window-2, `tickwindow::share_within`). Up to IRQ_TRIES
    // windows, for one the host did not stop at all. If it stopped every
    // one: a handler slow enough to be away a quarter period at a time is
    // taken out with the host, so the share as measured is held too, and
    // fails only if it is over three quarters in every window - a stop
    // inside a handler, large enough for that, is not in IRQ_TRIES
    // windows in a row; a handler that slow, or a clock left open, is.
    const IRQ_TRIES: usize = 10;
    let irq = &interrupts::IRQ_TIME[arch::cpu()];
    let counted = |now: u64| irq.total() + irq.pending(now);
    let half_second = tsc_hz / 2;
    let ns = |steps: u64| u64::try_from(u128::from(steps) * 1_000_000_000 / u128::from(tsc_hz)).unwrap_or(u64::MAX);
    let (mut tries, mut over_every_time) = (0, true);
    let (came, spent, elapsed, every_one_stopped) = loop {
        tries += 1;
        let start = crate::clock::monotonic();
        let (before, interrupts_before) = (counted(start), interrupts::timer_interrupts());
        let mut ran = Ran::new(arch::clock(), tsc_hz, interrupts::HZ);
        let mut waited = Wait::Going;
        while interrupts::timer_interrupts() - interrupts_before < 5 && waited == Wait::Going {
            waited = ran.wait(arch::clock(), half_second);
            core::hint::spin_loop();
        }
        let now = crate::clock::monotonic();
        let (came, spent, elapsed) = (interrupts::timer_interrupts() - interrupts_before, counted(now) - before, now - start);
        assert!(waited != Wait::Backstop || came >= 5, "interrupt time: only {came} timer interrupts: {}", ran.backstop_said());
        assert!(came >= 5, "interrupt time: only {came} timer interrupts in {} ms that this CPU ran", ms_down(ran.ran, tsc_hz));
        let away = ns(ran.away);
        assert!(
            share_within(spent, elapsed, away),
            "interrupt time: {} us of {} us counted as in handlers, {} us of it with this CPU away - a clock left open",
            spent / 1000,
            elapsed / 1000,
            away / 1000
        );
        if !ran.stopped() {
            break (came, spent, elapsed, false);
        }
        over_every_time &= share_over(spent, elapsed);
        if tries == IRQ_TRIES {
            break (came, spent, elapsed, true);
        }
    };
    assert!(spent > 0, "interrupt time: {came} timer interrupts, and no time counted in their handlers");
    if every_one_stopped {
        assert!(
            !over_every_time,
            "interrupt time: the handlers took over three quarters of each of {IRQ_TRIES} windows, this CPU away a quarter period at a time in each - a handler that slow, or a clock left open"
        );
        kprintln!("[selftest] interrupt time: this CPU was away a quarter period or more in each of {IRQ_TRIES} windows - the handlers' share judged with that time out");
    }
    kprintln!("[selftest] interrupt time: {came} timer interrupts in {} us, {} us in their handlers - the CPU's, not the thread's (irq-time-1)", elapsed / 1000, spent / 1000);

    // By kind (irq-time-3): the split, read with interrupts off at both
    // ends - no handler running then, and none ending between the total
    // and the split - grows by exactly what the total grows by, to the
    // nanosecond: every piece has ended, and both count the same time.
    // Over three timer interrupts, the timer's part grows.
    let quiet = IrqLock::new(());
    let sample = || {
        let _off = quiet.lock();
        (counted(crate::clock::monotonic()), kernel64::irqtime::Source::ALL.map(|s| irq.by_source(s)))
    };
    let (total_before, split_before) = sample();
    let timer_before = interrupts::timer_interrupts();
    let mut ran = Ran::new(arch::clock(), tsc_hz, interrupts::HZ);
    let mut waited = Wait::Going;
    while interrupts::timer_interrupts() - timer_before < 3 && waited == Wait::Going {
        waited = ran.wait(arch::clock(), half_second);
        core::hint::spin_loop();
    }
    assert!(waited != Wait::Backstop, "interrupt time by kind: {} of 3 timer interrupts came: {}", interrupts::timer_interrupts() - timer_before, ran.backstop_said());
    let (total_after, split_after) = sample();
    let grew: [u64; kernel64::irqtime::Source::COUNT] = core::array::from_fn(|i| split_after[i] - split_before[i]);
    let timer = grew[kernel64::irqtime::Source::Timer as usize];
    assert!(timer > 0, "interrupt time by kind: timer interrupts came, and the timer's time did not grow");
    assert_eq!(grew.iter().sum::<u64>(), total_after - total_before, "interrupt time by kind: the split {grew:?} is not the total");
    kprintln!("[selftest] interrupt time by kind: {} ns in 3 ticks, the timer's {timer} ns - the split adds up to the total (irq-time-3)", total_after - total_before);
}

/// Threads: they take turns, a thread that never yields is still
/// interrupted, sleep sleeps, and dead threads give everything back.
pub fn threads() {
    // 1. Taking turns: two threads that yield after every step - once
    // both have started. Before that, a yield of the first may rightly
    // come back to it: the second does not exist yet, and the boot
    // thread, still in `spawn`, may give the CPU back (the order
    // "aaabbb" then, with nothing wrong; about one AArch64 boot in 100).
    // After it, a yield that keeps the CPU while the other waits (entry
    // 331's bug) gives one thread's every turn, then the other's: the
    // turn changes hands once. A working yield may still let one run a
    // few turns first - the fair scheduler's catch-up: the first spun
    // at the start while the second was made, and the second is owed
    // that time (bbbaaa, on one CPU too: m5-boot-1) - but then they
    // alternate. So TURNS each, and at least four changes of hands.
    const TURNS: usize = 20;
    let log = Arc::new(IrqLock::new(Vec::new()));
    let started = Arc::new(AtomicU64::new(0));
    let ids: Vec<_> = (*b"ab")
        .into_iter()
        .map(|tag| {
            let log = Arc::clone(&log);
            let started = Arc::clone(&started);
            threads::spawn("turns", move || {
                // Both on CPU 0 (m5-boot-1): on two CPUs the two run at
                // once, and a yield there finds nobody waiting on its CPU
                // and keeps it - no hand-over to check. What this checks
                // is a yield between two threads on one CPU (K99, entry
                // 331). A CPU no longer allowed is left at once.
                threads::set_affinity(threads::current(), 1);
                started.fetch_add(1, Ordering::SeqCst);
                while started.load(Ordering::SeqCst) < 2 || arch::cpu() != 0 {
                    threads::yield_now();
                }
                for _ in 0..TURNS {
                    log.lock().push(tag);
                    threads::yield_now();
                }
            })
        })
        .collect();
    for id in ids {
        threads::join(id);
    }
    let log = log.lock().clone();
    assert_eq!(log.iter().filter(|&&b| b == b'a').count(), TURNS);
    assert_eq!(log.iter().filter(|&&b| b == b'b').count(), TURNS);
    let changes = log.windows(2).filter(|pair| pair[0] != pair[1]).count();
    assert!(changes >= 4, "yield did not hand over the CPU: {log:?}");
    kprintln!("[selftest] threads: two yielding threads ran as {:?}", core::str::from_utf8(&log).unwrap());

    // Rule 3 of threads.rs: waking does not take a waiter out of its
    // queue. (Rule 1 is checked at every switch.)
    assert!(threads::rule_3_holds(), "rule 3 of threads.rs: a wake-up took a waiter out of its queue");

    // 2. Preemption: this thread never yields. If the timer did not take
    // the CPU from it, nothing else - including this test - would ever
    // run again; it gives up after two seconds and says so.
    let stop = Arc::new(AtomicBool::new(false));
    let spinner = {
        let stop = Arc::clone(&stop);
        threads::spawn("spinner", move || {
            // Two seconds of its own time (tick-window-1): a host that
            // stops the machine for longer is not a missing preemption.
            // With the backstop (tick-window-2): a thread that hardly
            // runs at all is said, not spun on for ever.
            let mut ran = kernel64::tickwindow::Ran::new(arch::clock(), arch::clock_hz(), interrupts::HZ);
            while !stop.load(Ordering::Relaxed) {
                match ran.wait(arch::clock(), 2 * arch::clock_hz()) {
                    kernel64::tickwindow::Wait::Going => core::hint::spin_loop(),
                    kernel64::tickwindow::Wait::Ran => panic!("the spinning thread was never preempted"),
                    kernel64::tickwindow::Wait::Backstop => panic!("the spinning thread was not let go: {}", ran.backstop_said()),
                }
            }
        })
    };
    threads::sleep(3); // only returns if the spinner is preempted
    stop.store(true, Ordering::Relaxed);
    threads::join(spinner);
    kprintln!("[selftest] threads: a thread that never yields was preempted");

    // 3. Sleeping.
    // Never shorter than asked, and not much longer: the upper bound is
    // tried up to three times. Ticks follow the CPU's counter (clock.rs),
    // so a host that stops this virtual machine for a moment - as a busy
    // host running many of them does - makes one sleep late although the
    // kernel did nothing wrong; a kernel that wakes sleepers late does it
    // every time (journal entry 105).
    let mut slept = 0;
    for _ in 0..3 {
        let start = interrupts::ticks();
        threads::sleep(5);
        slept = interrupts::ticks() - start;
        assert!(slept >= 5, "sleep(5) took only {slept} ticks");
        if slept <= 7 {
            break;
        }
    }
    assert!(slept <= 7, "sleep(5) took {slept} ticks, three times over");

    // 4. Churn: 100 threads come and go. Their stacks must be recycled -
    // no growth in slots or frames after the first round.
    //
    // All 100 wait at a gate until every one exists. Otherwise the peak
    // number alive would depend on timing - the timer can preempt the
    // spawning loop and let early threads finish - and a second round
    // that happened to peak higher would reach a stack slot never used
    // before, whose page table stays: one frame that looks like a leak.
    let churn = || {
        let gate = Arc::new(AtomicBool::new(false));
        let ids: Vec<_> = (0..100)
            .map(|n| {
                let gate = Arc::clone(&gate);
                threads::spawn("churn", move || {
                    while !gate.load(Ordering::Acquire) {
                        threads::yield_now();
                    }
                    let v: Vec<u64> = (0..n).collect();
                    assert_eq!(v.len() as u64, n);
                })
            })
            .collect();
        gate.store(true, Ordering::Release);
        for id in ids {
            threads::join(id);
        }
        threads::yield_now(); // let the last exited thread be reaped
    };
    churn();
    let frames = mm::unused_frames();
    let slots = mm::stack_slots_used();
    churn();
    assert_eq!(mm::unused_frames(), frames, "thread churn leaked frames");
    assert_eq!(mm::stack_slots_used(), slots, "thread churn leaked stack slots");
    assert_eq!(threads::count(), 2, "only boot and idle should remain");
    kprintln!("[selftest] threads: sleep(5) took {slept} ticks; 200 threads spawned and reaped, nothing leaked");

    // 5. The FP and vector registers, each thread's own (hardfloat-1).
    #[cfg(not(target_arch = "loongarch64"))]
    fpu::fpu();
}
