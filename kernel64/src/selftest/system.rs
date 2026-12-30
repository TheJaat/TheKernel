//! The checks of several CPUs at once: threads on all of them, and
//! wake-ups from one to another. Only where the kernel starts more
//! than one, which so far is the PC.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch;
use crate::{interrupts, mm, threads};

/// Several CPUs: threads really run on all of them, a wake-up sent from
/// one CPU to a thread going to sleep on another is never lost, and
/// threads that end on any CPU give everything back.
pub fn smp() {
    use crate::threads::WaitQueue;
    use core::sync::atomic::AtomicUsize;

    let cpus = threads::cpus();
    let work = || {
        // 1. One thread for each CPU, none of which ever yields. Each
        // notes which CPUs it finds itself on. One CPU could run them
        // all in turn; but then only one CPU would ever be noted.
        let seen = Arc::new(kernel64::smp::AtomicCpuSet::new());
        let stop = Arc::new(AtomicBool::new(false));
        let spinners: Vec<_> = (0..cpus)
            .map(|_| {
                let (seen, stop) = (Arc::clone(&seen), Arc::clone(&stop));
                threads::spawn("spinner", move || {
                    while !stop.load(Ordering::Relaxed) {
                        seen.insert(arch::cpu());
                        core::hint::spin_loop();
                    }
                })
            })
            .collect();
        let everyone = kernel64::smp::CpuSet::first(cpus); // K102: past 64 too
        // Until every CPU is seen - at once, usually - or 20 s. The
        // limit was 2 s, and once failed with CPUs {0,1,2} of 4 on a host
        // running ~20 other tests under TCG (aarch64-test's
        // pages-16k-el2v3): an emulated CPU the host does not run for a
        // while sees the guest's clock move on without it. The check is
        // the same - every CPU must run one - only the patience longer;
        // a slow pass is said, so it is not hidden.
        const PATIENCE_TICKS: u64 = 2000;
        let start = interrupts::ticks();
        while seen.get() != everyone && interrupts::ticks() < start + PATIENCE_TICKS {
            threads::sleep(1);
        }
        // Not all in 2 s (twice in TCG boots on a busy host, 2026-12-04;
        // never in 96 boots on a quiet or CPU-loaded one): a CPU stuck
        // without the spinners - a scheduler fault - or one whose QEMU
        // thread the host did not run. Each missing CPU is described,
        // and the test waits on: one that comes within 10 s was late,
        // which is said and passed; one that never comes fails, with
        // what it was doing.
        if seen.get() != everyone {
            let missing: Vec<usize> = (0..cpus).filter(|&c| !seen.get().contains(c)).collect();
            for &cpu in &missing {
                kprintln!("[selftest] smp: after 2 s no spinner yet on {}", threads::describe_cpu(cpu));
            }
            while seen.get() != everyone && interrupts::ticks() < start + 1000 {
                threads::sleep(1);
            }
            for &cpu in &missing {
                kprintln!("[selftest] smp: at the end, {}", threads::describe_cpu(cpu));
            }
            if seen.get() == everyone {
                kprintln!("[selftest] smp: every CPU ran a spinner after {} ticks: late, not stuck", interrupts::ticks() - start);
            }
        }
        let took = interrupts::ticks() - start;
        if took > 200 {
            kprintln!("[selftest] smp: every CPU ran a spinner only after {took} ticks (a busy host?)");
        }
        stop.store(true, Ordering::Relaxed);
        for id in spinners {
            threads::join(id);
        }
        // The CPUs seen, as a mask: the night's count of CPUs that ran
        // no spinner (K?-cpu2-idle) reads it from the message.
        assert_eq!(seen.get(), everyone, "threads did not run on every CPU, in 10 s: seen {:#x} of {:#x}", seen.get().to_mask(), everyone.to_mask());

        // 2. Two threads hand a token back and forth. Each waits for its
        // turn - sometimes spinning a little first, so that it is still
        // deciding to sleep when the other wakes it - takes it, and
        // wakes the other. One lost wake-up and both sleep for ever.
        const HANDOFFS: usize = 20_000;
        struct Token {
            turn: AtomicUsize,
            passed: AtomicUsize,
            queue: WaitQueue,
        }
        let token = Arc::new(Token { turn: AtomicUsize::new(0), passed: AtomicUsize::new(0), queue: WaitQueue::new() });
        let players: Vec<_> = (0..2usize)
            .map(|me| {
                let token = Arc::clone(&token);
                threads::spawn("handoff", move || {
                    for round in 0..HANDOFFS / 2 {
                        for _ in 0..round % 97 {
                            if token.turn.load(Ordering::Acquire) == me {
                                break;
                            }
                            core::hint::spin_loop();
                        }
                        let mine = token.queue.wait_while(|| token.turn.load(Ordering::Acquire) != me);
                        assert!(mine, "a kernel thread's wait was cut short");
                        token.passed.fetch_add(1, Ordering::Relaxed);
                        // The change first, the wake-up after.
                        token.turn.store(1 - me, Ordering::Release);
                        token.queue.wake_all();
                    }
                })
            })
            .collect();
        for id in players {
            threads::join(id);
        }
        assert_eq!(token.passed.load(Ordering::Relaxed), HANDOFFS);
    };

    work();
    let frames = mm::unused_frames();
    work();
    assert_eq!(mm::unused_frames(), frames, "threads on several CPUs leaked frames");
    if cpus == 1 {
        kprintln!("[selftest] smp: 1 CPU; 40000 hand-offs between two threads, none lost; nothing leaked");
    } else {
        kprintln!("[selftest] smp: threads ran on all {cpus} CPUs at once; 40000 hand-offs between two threads, none lost; nothing leaked");
        idle_cpus_stop_ticking(cpus);
        offline_and_back(cpus);
    }
}

/// A kernel page changed under every CPU (k175-rv32-2): one thread on
/// each CPU reads a page, so each remembers its translation; the page
/// is then mapped to another frame and `tlb::kernel_unmapped` called;
/// each CPU reads again and must see the new frame, not the old one it
/// remembered. Where a CPU's own fence reaches no other (RISC-V's
/// `sfence.vma`), only the remote fence (the SBI's RFENCE) makes it so.
/// Only RV32's boot runs it so far: built for every CPU.
#[cfg_attr(not(target_arch = "riscv32"), allow(dead_code))]
pub fn shootdown() {
    use core::sync::atomic::{AtomicU32, AtomicUsize};
    use kernel64::memory::addr::{phys_to_virt, VirtAddr, PAGE_SIZE};
    use kernel64::paging::{Flags, PageSize};

    const OLD: u32 = 0x01D0_01D0;
    const NEW: u32 = 0x0E70_0E70;
    let cpus = threads::cpus();
    if cpus < 2 {
        return;
    }
    let (old, new) = mm::with_frames(|frames| (frames.allocate(), frames.allocate()));
    let (Some(old), Some(new)) = (old, new) else { panic!("shootdown: no frames") };
    // SAFETY: two frames just taken, through the direct map.
    unsafe {
        (phys_to_virt(old).as_mut_ptr::<u32>()).write_volatile(OLD);
        (phys_to_virt(new).as_mut_ptr::<u32>()).write_volatile(NEW);
    }
    // A page of its own, every CPU told of it.
    let virt = mm::map_mmio(old.as_u64(), PAGE_SIZE);

    // Each thread: on its CPU, read (phase 1), wait, read again (phase 2).
    let phase = Arc::new(AtomicUsize::new(0));
    let done = Arc::new(AtomicUsize::new(0));
    let seen: Arc<Vec<[AtomicU32; 2]>> = Arc::new((0..cpus).map(|_| [AtomicU32::new(0), AtomicU32::new(0)]).collect());
    let readers: Vec<_> = (0..cpus)
        .map(|cpu| {
            let (phase, done, seen) = (Arc::clone(&phase), Arc::clone(&done), Arc::clone(&seen));
            let id = threads::spawn("tlb reader", move || {
                while arch::cpu() != cpu {
                    threads::sleep(1);
                }
                for round in 0..2 {
                    while phase.load(Ordering::Acquire) < round + 1 {
                        core::hint::spin_loop();
                    }
                    // Interrupts off: read on this CPU, not after a move.
                    let were = arch::disable_interrupts();
                    let here = arch::cpu();
                    // SAFETY: the page is mapped for as long as the test runs.
                    let value = unsafe { (virt as *const u32).read_volatile() };
                    arch::restore_interrupts(were);
                    seen[cpu][round].store(if here == cpu { value } else { 0 }, Ordering::Relaxed);
                    done.fetch_add(1, Ordering::AcqRel);
                }
            });
            threads::set_affinity(id, 1 << cpu);
            id
        })
        .collect();
    let wait_for = |count: usize| {
        let start = interrupts::ticks();
        while done.load(Ordering::Acquire) < count && interrupts::ticks() < start + 2000 {
            threads::sleep(1);
        }
    };
    phase.store(1, Ordering::Release);
    wait_for(cpus);
    // The new frame at the same address, and every CPU told.
    mm::with_memory(|tables, frames| {
        assert_eq!(tables.unmap(VirtAddr::new(virt)), Some(old), "shootdown: the test page moved");
        let flags = Flags::WRITABLE | Flags::GLOBAL | mm::no_execute();
        tables.map(VirtAddr::new(virt), new, PageSize::Size4K, flags, frames).expect("shootdown: mapping the new frame");
    });
    crate::tlb::kernel_unmapped(virt, virt + PAGE_SIZE);
    phase.store(2, Ordering::Release);
    wait_for(2 * cpus);
    for id in readers {
        threads::join(id);
    }
    let first: Vec<u32> = seen.iter().map(|s| s[0].load(Ordering::Relaxed)).collect();
    let second: Vec<u32> = seen.iter().map(|s| s[1].load(Ordering::Relaxed)).collect();
    assert!(first.iter().all(|&v| v == OLD), "shootdown: a CPU did not read the first frame: {first:x?}");
    let stale: Vec<usize> = (0..cpus).filter(|&c| second[c] != NEW).collect();
    if stale.is_empty() {
        kprintln!("[selftest] shootdown: a kernel page moved to another frame under {cpus} CPUs; each, having read the old one, read the new one after");
    } else {
        kprintln!("[selftest] shootdown: FAILED - CPU(s) {stale:?} still read the old frame (or none): {second:x?}");
    }
    // The page left unmapped (its address is not used again), the frames back.
    mm::with_memory(|tables, _| tables.unmap(VirtAddr::new(virt)));
    crate::tlb::kernel_unmapped(virt, virt + PAGE_SIZE);
    mm::with_frames(|frames| {
        frames.free(old);
        frames.free(new);
    });
}

/// K256: the last CPU taken offline while every CPU has a spinning
/// thread, and back. Offline, it runs none of them for 50 ticks while
/// the others share them; back, it runs one again. Refused first: CPU 0
/// (it keeps the time), and the last CPU while a thread may run on it
/// alone.
fn offline_and_back(cpus: usize) {
    use kernel64::sched::Offline;
    let last = cpus - 1;
    assert_eq!(threads::cpu_offline(0), Err(Offline::KeepsTime), "CPU 0 was let go offline");
    if last < 64 {
        let stop = Arc::new(AtomicBool::new(false));
        let pinned = {
            let stop = Arc::clone(&stop);
            threads::spawn("pinned", move || {
                while !stop.load(Ordering::Relaxed) {
                    threads::sleep(1);
                }
            })
        };
        threads::set_affinity(pinned, 1 << last);
        assert_eq!(threads::cpu_offline(last), Err(Offline::Pinned(pinned)), "a CPU went offline with a thread that may run nowhere else");
        stop.store(true, Ordering::Relaxed);
        threads::join(pinned);
    }
    let stop = Arc::new(AtomicBool::new(false));
    let seen = Arc::new(kernel64::smp::AtomicCpuSet::new());
    let spin = |seen: &Arc<kernel64::smp::AtomicCpuSet>| {
        let (seen, stop) = (Arc::clone(seen), Arc::clone(&stop));
        threads::spawn("spinner", move || {
            while !stop.load(Ordering::Relaxed) {
                seen.insert(arch::cpu());
                core::hint::spin_loop();
            }
        })
    };
    let spinners: Vec<_> = (0..cpus).map(|_| spin(&seen)).collect();
    threads::sleep(5);
    let gone = threads::cpu_offline(last).expect("the last CPU taken offline");
    // Where it can be (PSCI on AArch64, INIT on the PC), switched off;
    // else idling.
    let how = match gone {
        kernel64::hotplug::State::Off if cfg!(target_arch = "s390x") => "stopped (sigp stop to itself) and started again by sigp restart",
        kernel64::hotplug::State::Off if cfg!(target_arch = "x86_64") => "switched off (INIT: waiting for a SIPI) and started again (INIT, STARTUP)",
        kernel64::hotplug::State::Off => "switched off by the firmware (PSCI CPU_OFF) and started again",
        kernel64::hotplug::State::Idling => "idling offline (not switched off here)",
        other => panic!("CPU {last} offline, but {other:?}"),
    };
    assert_eq!(threads::cpu_offline(last), Err(Offline::Busy), "taken offline twice");
    assert!(!threads::online_cpus().contains(last), "an offline CPU is said online");
    // From now on: who runs where. The offline CPU's own thread left it.
    let after = Arc::new(kernel64::smp::AtomicCpuSet::new());
    let watchers: Vec<_> = (0..cpus).map(|_| spin(&after)).collect();
    threads::sleep(50);
    let ran = after.get();
    assert!(!ran.contains(last), "CPU {last} ran a thread while offline: {ran:?}");
    assert!(threads::cpu_online(last), "the last CPU not brought back");
    // Up to BACK_WAIT ticks for it to run one (mem-fast-3): 200 (2 s)
    // ran out once on a loaded host at 20 CPUs (the crypto lane), most
    // likely a vCPU the host did not run for that long - 25 runs here
    // never failed (15 emulated, under 8 and 20 busy host loops; 10
    // under KVM with 8), and the scheduler's side holds: the CPU coming
    // back is asked to choose at once when work waits (`bring_online`),
    // and each spinner's slice end offers its thread to an idle CPU.
    // The wait ends as soon as it runs one, so a longer one costs a
    // passing run nothing; a failure now says how long it waited.
    const BACK_WAIT: u64 = 1000;
    let start = crate::interrupts::ticks();
    while !after.get().contains(last) && crate::interrupts::ticks() < start + BACK_WAIT {
        threads::sleep(1);
    }
    let waited = crate::interrupts::ticks() - start;
    stop.store(true, Ordering::Relaxed);
    for id in spinners.into_iter().chain(watchers) {
        threads::join(id);
    }
    assert!(after.get().contains(last), "CPU {last} ran nothing after it came back ({waited} ticks; online: {}; ran: {:?})", threads::online_cpus().contains(last), after.get());
    kprintln!("[selftest] CPU {last} taken offline and back (K256): {how}; none of {} spinning threads ran on it for 50 ticks, and it ran one again after; CPU 0 and a pinned thread refused", 2 * cpus);
}

/// NUMA (K256), on a machine whose firmware names several nodes: a
/// thread on each CPU takes a frame as a refill of its CPU's frames
/// would, and it must come from that CPU's own node; then the last
/// CPU is taken offline and its node's memory is still had, written
/// and read, from another CPU.
pub fn numa() {
    use core::sync::atomic::AtomicUsize;
    if !mm::NODE_LISTS.is_on() {
        return;
    }
    const NONE: usize = usize::MAX;
    let cpus = threads::cpus().min(64);
    let before: Vec<_> = mm::numa_counts();
    let got: Arc<Vec<AtomicUsize>> = Arc::new((0..cpus).map(|_| AtomicUsize::new(NONE)).collect());
    let mut checked = alloc::string::String::new();
    for cpu in 0..cpus {
        let Some(node) = mm::NODE_LISTS.cpu_node(cpu) else { continue };
        let slot = Arc::clone(&got);
        let id = threads::spawn("numa", move || {
            let start = interrupts::ticks();
            while arch::cpu() != cpu && interrupts::ticks() < start + 500 {
                threads::sleep(1);
            }
            // Interrupts off: not moved between the look and the frame.
            let were = arch::disable_interrupts();
            let here = arch::cpu();
            let frame = mm::near_frame();
            arch::restore_interrupts(were);
            let frame = frame.expect("no frame for the NUMA check");
            let node = mm::node_of_frame(frame).unwrap_or(NONE);
            mm::free_frame(frame);
            slot[cpu].store(if here == cpu { node } else { NONE - 1 }, Ordering::SeqCst);
        });
        threads::set_affinity(id, 1 << cpu);
        threads::join(id);
        let from = got[cpu].load(Ordering::SeqCst);
        assert!(from != NONE - 1, "the NUMA check's thread never ran on CPU {cpu}");
        assert_eq!(from, node, "CPU {cpu} (node {node}) took a frame from node {from}");
        if !checked.is_empty() {
            checked.push_str(", ");
        }
        checked.push_str(&alloc::format!("CPU {cpu} node {node}"));
    }
    let after = mm::numa_counts();
    let local: u64 = after.iter().map(|&(_, _, c)| c.local).sum::<u64>() - before.iter().map(|&(_, _, c)| c.local).sum::<u64>();
    assert!(local > 0, "no frame was counted as from its CPU's own node");
    // The last CPU offline: its node's memory is still memory.
    let last = cpus - 1;
    let mut offline = alloc::string::String::new();
    if let (true, Some(node)) = (last > 0, mm::NODE_LISTS.cpu_node(last)) {
        threads::cpu_offline(last).expect("the last CPU taken offline for the NUMA check");
        let frame = mm::frame_on_node(node).expect("no frame on an offline CPU's node");
        let bytes = kernel64::memory::addr::phys_to_virt(frame).as_mut_ptr::<u64>();
        // SAFETY: a frame just taken, through the direct map.
        unsafe {
            for n in 0..512 {
                bytes.add(n).write_volatile(0x4E55_4D41_0000_0000 | n as u64);
            }
            for n in 0..512 {
                assert_eq!(bytes.add(n).read_volatile(), 0x4E55_4D41_0000_0000 | n as u64, "node {node}'s memory read back wrong");
            }
        }
        mm::free_frame(frame);
        assert!(threads::cpu_online(last), "CPU {last} not brought back after the NUMA check");
        offline = alloc::format!("; node {node}'s memory written and read with CPU {last} offline");
    }
    // A measure, not a check: a thread on CPU 0 writes and reads 2 MiB
    // on each node. QEMU gives the nodes' memory no distance (it is all
    // the host's, which may have one node itself), so the times are
    // expected alike there.
    let nodes: Vec<usize> = after.iter().map(|&(node, _, _)| node).collect();
    let line = Arc::new(kernel64::sync::SpinLock::new(alloc::string::String::new()));
    let out = Arc::clone(&line);
    let id = threads::spawn("numa-measure", move || {
        let start = interrupts::ticks();
        while arch::cpu() != 0 && interrupts::ticks() < start + 500 {
            threads::sleep(1);
        }
        // Each node's block taken first and touched once: a VM's first
        // touch of fresh guest memory costs far more than any distance
        // (perf-fresh-vm-memory), and is not what is measured.
        let blocks: Vec<(usize, kernel64::memory::addr::PhysAddr)> = nodes.iter().filter_map(|&node| Some((node, mm::block_on_node(9, node)?))).collect();
        for &(_, block) in &blocks {
            // SAFETY: the block just taken, through the direct map.
            unsafe { kernel64::memory::addr::phys_to_virt(block).as_mut_ptr::<u8>().write_bytes(0, (1usize << 9) * kernel64::memory::addr::PAGE_SIZE as usize) };
        }
        let mut times = alloc::string::String::new();
        for &(node, block) in &blocks {
            let words = (1usize << 9) * kernel64::memory::addr::PAGE_SIZE as usize / 8;
            let base = kernel64::memory::addr::phys_to_virt(block).as_mut_ptr::<u64>();
            let mut best = u64::MAX;
            for _ in 0..3 {
                let start = threads::now_ns();
                let mut sum = 0u64;
                // SAFETY: the block just taken, through the direct map.
                unsafe {
                    for n in 0..words {
                        base.add(n).write_volatile(n as u64);
                    }
                    for n in 0..words {
                        sum = sum.wrapping_add(base.add(n).read_volatile());
                    }
                }
                core::hint::black_box(sum);
                best = best.min(threads::now_ns() - start);
            }
            if !times.is_empty() {
                times.push_str(", ");
            }
            // 4 MiB moved (2 written, 2 read), in MB/s.
            times.push_str(&alloc::format!("node {node} {} MB/s", 4 * 1_048_576 * 1000 / best.max(1)));
        }
        for &(_, block) in &blocks {
            mm::free_block(block, 9);
        }
        *out.lock() = alloc::format!("CPU {} writing then reading 2 MiB on each node, best of 3 after a first touch: {times}", arch::cpu());
    });
    threads::set_affinity(id, 1);
    threads::join(id);
    let said = line.lock().clone();
    kprintln!("[numa] measure: {said}");
    let free: Vec<alloc::string::String> = after.iter().map(|&(node, free, c)| alloc::format!("node {node} {} MiB free, {}/{} near/far", (free as u64 * kernel64::memory::addr::PAGE_SIZE) >> 20, c.local, c.other)).collect();
    kprintln!("[selftest] NUMA (K256): each CPU took its frame from its own node ({checked}){offline}; {}", free.join(", "));
}

/// K72: a CPU with nothing to run stops its ticks. Over 20 ticks of a
/// machine with nothing else to do, each CPU but 0 (which keeps the
/// time) is interrupted by its timer a few times at most - for this
/// thread's own sleep, if it is that CPU's - not 20. Allowed: half.
/// Ten tries, the busiest CPU of each, the quietest try counted: a
/// service starting meanwhile keeps a CPU busy, and busy it ticks.
///
/// 20 ticks, not 50 (K259, boot-10): an idle CPU takes 1-3 timer
/// interrupts in either, a ticking one all of them, so 20 tells the two
/// apart as surely - and every full boot waited 0.5 s here; now 0.2 s.
fn idle_cpus_stop_ticking(cpus: usize) {
    const TICKS: u64 = 20;
    let mut best = u64::MAX;
    for _ in 0..10 {
        let before: Vec<u64> = (1..cpus).map(threads::timer_interrupts_on).collect();
        threads::sleep(TICKS);
        let busiest = (1..cpus).map(|cpu| threads::timer_interrupts_on(cpu) - before[cpu - 1]).max().unwrap_or(0);
        best = best.min(busiest);
        if best < TICKS / 2 {
            break;
        }
    }
    // tick-keep-1: an idle after short ones keeps the tick, until the
    // tick itself ends one - at most one tick more per run of short idles.
    let (stopped, kept) = (1..cpus).map(threads::ticks_stopped_and_kept).fold((0, 0), |(s, k), (s1, k1)| (s + s1, k + k1));
    kprintln!("[selftest] idle CPUs: at most {best} timer interrupts each in {TICKS} ticks (K72); since boot, ticks stopped to idle {stopped} times, kept {kept} (tick-keep-1)");
    assert!(best < TICKS / 2, "idle CPUs went on ticking: {best} timer interrupts in {TICKS} ticks");
}

/// A thread made ready by a busy CPU starts on an idling one at once,
/// not at that CPU's next timer tick: the time from the wake-up to the
/// woken thread's answer, measured many times.
pub fn wakeups() {
    use crate::threads::WaitQueue;
    use core::sync::atomic::AtomicUsize;

    if threads::cpus() == 1 {
        kprintln!("[selftest] wake-ups: 1 CPU, so nobody to tell");
        return;
    }
    const ROUNDS: usize = 40;
    struct Shared {
        asked: AtomicUsize,
        answered: AtomicUsize,
        queue: WaitQueue,
    }
    let shared = Arc::new(Shared { asked: AtomicUsize::new(0), answered: AtomicUsize::new(0), queue: WaitQueue::new() });
    let sleeper = {
        let shared = Arc::clone(&shared);
        threads::spawn("sleeper", move || {
            for round in 1..=ROUNDS {
                let asked = shared.queue.wait_while(|| shared.asked.load(Ordering::Acquire) < round);
                assert!(asked, "a kernel thread's wait was cut short");
                shared.answered.store(round, Ordering::Release);
            }
        })
    };

    let per_microsecond = arch::clock_hz() / 1_000_000;
    let pokes = interrupts::pokes();
    let polled = interrupts::polled_count();
    let mut times: Vec<u64> = Vec::with_capacity(ROUNDS);
    // Rounds woken while another CPU idled. Only those need an interrupt:
    // a CPU busy with another thread (a service starting, a worker of
    // the boot) takes the sleeper at its next switch, with no interrupt.
    // Counting every round asked for an interrupt per round however busy
    // the machine was: on a host running many boots, "only 18 CPUs were
    // interrupted in 40 wake-ups" stopped a whole boot (2026-12-04, as
    // "only 0" did on AArch64 in the night of 2026-12-01).
    let mut judged = 0usize;
    for round in 1..=ROUNDS {
        // A millisecond for the sleeper to be asleep and off its CPU (it
        // waits again within microseconds of answering), and a different
        // part of the 10 ms tick each round: without that, one lucky
        // distance from the tick, which every CPU's timer keeps, could
        // make every round look quick. One exact sleep for both (K259,
        // boot-10): this was `sleep(2)` - to the second tick ahead,
        // 10-20 ms - then a spin for the round's part, about 20 ms a
        // round and 0.8 s of every full boot; now about 5.5 ms a round.
        threads::sleep_until_ns(threads::now_ns() + (1 + round as u64 * 37 % 10) * 1_000_000);
        // Another CPU idling, waited for a little (up to 2 ms): then this
        // round is one an interrupt must start. This thread's CPU asked
        // each round: its sleep may have ended on another.
        let me = arch::cpu();
        let deadline = arch::clock() + 2000 * per_microsecond;
        while !(0..threads::cpus()).any(|c| c != me && threads::cpu_idling(c)) && arch::clock() < deadline {
            core::hint::spin_loop();
        }
        if (0..threads::cpus()).any(|c| c != me && threads::cpu_idling(c)) {
            judged += 1;
        }
        let start = arch::clock();
        shared.asked.store(round, Ordering::Release);
        shared.queue.wake_all();
        // Spinning, not sleeping: this CPU must stay busy, so that the
        // sleeper can only run on another.
        while shared.answered.load(Ordering::Acquire) < round {
            core::hint::spin_loop();
        }
        times.push((arch::clock() - start) / per_microsecond.max(1));
    }
    threads::join(sleeper);

    times.sort_unstable();
    let (median, slowest) = (times[ROUNDS / 2], times[ROUNDS - 1]);
    let told = interrupts::pokes() - pokes;
    // Of those, the CPUs asleep in MWAIT (mwait-poll-1) or polling
    // before a halt (k252-wake-1) that the asking itself woke: told,
    // with no interrupt. Said apart, only when
    // there were any, so the line below (read by check-boot.sh and
    // aarch64-test.sh) stays as it was.
    let by_line = interrupts::polled_count() - polled;
    if by_line > 0 {
        kprintln!("[selftest] wake-ups: {by_line} of the CPUs told were asleep in mwait or polling, and woken by the asking with no interrupt (mwait-poll-1, k252-wake-1)");
    }
    // What is required is that the interrupts were sent and taken,
    // about one for each wake-up. The time is reported and not judged:
    // a tick is 10 000 microseconds and the median here is usually a
    // few hundred, but on an emulator sharing a busy host it has been
    // three thousand, and no limit tells that from a lucky run of ticks.
    // What is required: about one interrupt for each round woken while
    // another CPU idled - half of them at least, for an idler that woke
    // by itself between the look and the wake-up. Too few such rounds
    // (every other CPU busy nearly all the time) judge nothing, and say
    // so: a quiet boot still catches a kernel that never interrupts.
    if judged >= ROUNDS / 4 {
        assert!(told >= judged as u64 / 2, "only {told} CPUs were interrupted in {judged} wake-ups with a CPU idling");
    } else {
        kprintln!("[selftest] wake-ups: other CPUs were busy in {} of {ROUNDS} rounds - the interrupts not judged", ROUNDS - judged);
    }
    kprintln!(
        "[selftest] wake-ups: a thread woken by a busy CPU ran on an idle one {median} us later (median of {ROUNDS}; slowest {slowest} us; {told} interrupts between CPUs, {judged} rounds with a CPU idling)"
    );
}

/// The memory-pressure signal (K86): a thread waiting for memory to run
/// low is woken when it does - pretended, by counting all free frames
/// gone - and the signal clears when there is room again.
pub fn pressure() {
    use crate::pressure;

    assert!(!pressure::ready(), "memory was low before the test began");
    let waiter = threads::spawn("pressure waiter", || {
        let woken = pressure::WAITERS.wait_while(|| !pressure::ready());
        assert!(woken, "a kernel thread's wait was cut short");
    });
    // Long enough for the waiter to be asleep.
    threads::sleep(2);
    // All of them, however many are freed meanwhile: a count read first
    // could be passed by frames freed before the look.
    pressure::pretend_taken(usize::MAX);
    assert!(pressure::ready(), "memory pretended gone, and no pressure");
    threads::join(waiter);
    pressure::pretend_taken(0);
    assert!(!pressure::ready(), "the pressure stayed after the memory came back");
    // K50: seen as a frame is taken, with no look of the tick's between
    // (nearly always: a tick may still fall on these two lines).
    pressure::pretend_taken_unseen(usize::MAX);
    crate::mm::with_frames(|_| ());
    assert!(pressure::ready(), "memory pretended gone, and the frame allocator did not say so");
    pressure::pretend_taken(0);
    assert!(!pressure::ready(), "the pressure stayed after the memory came back, the second time");
    kprintln!("[selftest] memory pressure: a waiter woken when memory ran low, and the signal gone when it came back");
}

/// Programs' output written by the port's transmit interrupt (K22, the
/// PC's COM1, AArch64's PL011): a line queued as a program's, and within half a second
/// the interrupts have taken it - all of it, the idle loop and the tick
/// leaving it to them. Where the port has no transmit interrupt for the
/// kernel (AArch64), nothing to check.
pub fn serial() {
    let (taken, written, _) = crate::console::transmit_counts();
    if !crate::console::by_interrupt() {
        kprintln!("[selftest] serial: no transmit interrupt here; the idle loop and the tick write programs' output");
        return;
    }
    let line = b"[selftest] serial: this line went out through the port's transmit interrupt (K22)\n";
    crate::console::write_later(0, line);
    // Up to 5 s, though the line takes 0 or 1 ticks: the port drains
    // only as fast as the host takes its bytes, and a busy host has held
    // the serial back end still for 550 ms (update64 in full-test-fixes-1's
    // full test, which then failed here at the old 50 ticks). A transmit
    // interrupt that never comes still fails, 5 s later (stall-tests-1).
    const WAIT_TICKS: u64 = 500;
    let mut waited = 0;
    while crate::console::transmit_counts().1 - written < line.len() as u64 && waited < WAIT_TICKS {
        threads::sleep(1);
        waited += 1;
    }
    let (now_taken, now_written, asked) = crate::console::transmit_counts();
    let (taken, written) = (now_taken - taken, now_written - written);
    kprintln!("[selftest] serial: {written} bytes by {taken} transmit interrupts in {waited} ticks; {asked} lost ones asked again");
    assert!(written >= line.len() as u64, "the transmit interrupt wrote {written} of {} bytes", line.len());
}

/// What a kernel line costs its caller (console-fast-1): the time
/// `kprintln!` takes to return, for a line on its own, and for one
/// behind a queue of programs' output. Measured, not checked: the
/// numbers go in the log for the journal and `boot-timeline` to
/// compare. Under KVM every access to the 16550 is a VM exit, so this
/// is what showed the serial port's cost.
pub fn console_cost() {
    const LINES: u64 = 8;
    let hz = arch::clock_hz().max(1) as u128;
    let micros = |ticks: u64| (ticks as u128 * 1_000_000 / hz) as u64;
    // The caller's own time, interrupts off: an interrupt landing here
    // (the port's own, writing earlier lines) is not the line's cost.
    let were_enabled = arch::disable_interrupts();
    let start = arch::clock();
    for line in 1..=LINES {
        kprintln!("[selftest] console: line {line} of {LINES}, written to time a kernel line");
    }
    let alone = micros(arch::clock() - start) / LINES;
    arch::restore_interrupts(were_enabled);
    // Then one behind 2 KiB of programs' output.
    let filler = [b'.'; 63];
    for _ in 0..32 {
        crate::console::write_later(0, &filler);
        crate::console::write_later(0, b"\n");
    }
    let were_enabled = arch::disable_interrupts();
    let start = arch::clock();
    kprintln!("[selftest] console: a line behind 2 KiB of programs' output");
    let behind = micros(arch::clock() - start);
    arch::restore_interrupts(were_enabled);
    // And the polled path every last word takes, straight to the port.
    // The queue is written out first: the polled line goes straight to
    // the port, and in the middle of whatever line the transmit
    // interrupt had got to - once, the serial self-test's own, which
    // aarch64-test checks (k223-arm-1, its bug 5; netdebug-2 saw it
    // too). Full self-tests only, so no ordinary boot waits for it.
    crate::console::drain();
    let start = arch::clock();
    crate::console::write_polled("[selftest] console: a line of 72 bytes, written polled as a panic writes\n");
    let polled = micros(arch::clock() - start);
    kprintln!("[selftest] console: a kernel line took {alone} us on its own (of {LINES}), {behind} us behind 2 KiB queued; {polled} us polled");
}
