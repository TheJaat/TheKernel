//! The checks of programs: user mode, IPC, files, kill. The same on
//! every CPU - a program is whatever the `user/` crate was compiled
//! to, and what is asked of the kernel here is asked through the same
//! system calls.

use alloc::format;
use alloc::sync::Arc;
use alloc::vec::Vec;

use crate::{interrupts, mm, threads};

/// User mode: programs, run at once. Some follow the rules and must
/// finish with their exit codes; the others break them and must be
/// killed - without the kernel noticing anything but a log line. Then
/// everything they used must be back.
///
/// Which programs is the CPU's business (`programs::USER_CHECK`): the
/// rules a program can break are not the same on each.
pub fn user() {
    use crate::{process, programs};

    let checks = programs::USER_CHECK;
    let run_all = || {
        let started: Vec<_> = checks
            .iter()
            .map(|&(name, file, _)| (name, process::spawn(name, file, Vec::new()).unwrap_or_else(|e| panic!("loading {name}: {e:?}"))))
            .collect();
        started
            .into_iter()
            .map(|(name, (process, thread))| {
                threads::join(thread);
                (name, process.exit_code())
            })
            .collect::<Vec<_>>()
    };

    let expected: Vec<_> = checks.iter().map(|&(name, _, code)| (name, Some(code))).collect();
    assert_eq!(run_all(), expected, "user programs did not end as expected");

    // A second round must leave memory exactly as the first did: every
    // page of every process - code, data, stack, page tables - returned.
    threads::yield_now(); // let the last exited thread be reaped
    let frames = mm::unused_frames();
    let tags = crate::spaces::free_tags();
    assert_eq!(run_all(), expected);
    threads::yield_now();
    assert_eq!(mm::unused_frames(), frames, "processes leaked frames");
    assert_eq!(crate::spaces::free_tags(), tags, "processes kept their TLB tags (K71)");
    // Files that are not programs - which the disk may now hold - are
    // refused, and cost nothing: text, and a program cut in half.
    assert!(process::load("text", &[b'x'; 200][..]).is_err());
    // An eighth, not a half (K173): MIPS64's hello keeps its symbol
    // table after its segments, which end at 31 KiB of its 64 - its
    // first half is a whole program. Any cut short of the last
    // segment's end must be refused, and an eighth is short of it on
    // every CPU.
    assert!(process::load("cut", &programs::HELLO[..programs::HELLO.len() / 8]).is_err());
    assert_eq!(mm::unused_frames(), frames, "refused programs leaked frames");

    // "hello exited 42, spin and heapcheck exited 0, peek, cli and
    // memro were killed".
    let list = |wanted: &dyn Fn(i64) -> bool| {
        let names: Vec<&str> = checks.iter().filter(|c| wanted(c.2)).map(|c| c.0).collect();
        match names.split_last() {
            Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
            _ => names.concat(),
        }
    };
    kprintln!(
        "[selftest] user: hello exited 42, {} exited 0, {} were killed; {} processes, nothing leaked",
        list(&|code| code == 0),
        list(&|code| code == abi::KILLED),
        checks.len() * 2
    );
    use core::sync::atomic::Ordering::Relaxed;
    kprintln!(
        "[selftest] spaces: every TLB tag given back; {} switches kept what the TLB held, {} forgot it{}",
        crate::spaces::kept(),
        crate::spaces::forgot(),
        if crate::arch::mmu::tags_on() { "" } else { " (no PCIDs on this CPU: every switch forgets)" }
    );
    // spawn-6: how many of the page faults so far found a frame zeroed
    // ahead by an idle CPU. A measure for the night's logs, not a check:
    // a busy boot leaves its CPUs little idle time.
    if kernel64::memory::ahead::AHEAD > 0 {
        let (ready, own) = mm::zero_ahead_counts();
        kprintln!("[selftest] zeroed ahead: {ready} page faults took a frame an idle CPU had zeroed, {own} zeroed their own");
    } else {
        kprintln!("[selftest] zeroed ahead: off (built without zero-ahead)");
    }
    if crate::arch::spec::dropping() {
        kprintln!("[selftest] speculation: branch guesses dropped {} times between programs (K110)", crate::arch::spec::DROPPED.load(Relaxed));
    }
    aslr();
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64"))]
    mappings();
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64"))]
    lifelines();
    #[cfg(any(
        target_arch = "x86",
        target_arch = "arm",
        target_arch = "riscv32",
        target_arch = "loongarch64",
        target_arch = "powerpc64",
        target_arch = "s390x",
        target_arch = "mips64",
        target_arch = "sparc64"
    ))]
    jit();
}

/// Code made at run time (jit-1) on the 32-bit ports, whose boots have
/// no disk of C programs for jitcheck (ports-32-jit-1). First the
/// tables' own refusal: a program's page writable and runnable is
/// refused by `PageTables::map` in this CPU's format, before any table
/// is made for it. Then jitrun, started with the jit handle, writes
/// code into reserved memory and runs it (from read-write straight to
/// code, and from read-only) and finds code stays code; started
/// without it, every READ_EXECUTE is refused. The instruction caches
/// are made right on the way to code (`process::code_cache_steps`):
/// once per page on ARMv7 (DCCMVAU, then ICIALLUIS and BPIALLIS), once
/// per call on RV32 (`fence.i` here and the SBI's on the other harts),
/// on LoongArch64 (`ibar 0`: one CPU, k170-loong-1) and on i686
/// (nothing to do: the PC's fetches follow writes). The 64-bit ports
/// (ports-64-jit-1), whose boots run no jitcheck either: once per page
/// on PowerPC64 (dcbst, sync, icbi, isync), MIPS64
/// (synci and a hazard barrier; then each other CPU drops its
/// instruction cache on an IPI, once a call) and SPARC64 (flush every
/// 8 bytes), once per call on s390x (a
/// serialisation: no cache instruction to give). Twice, and nothing may
/// be left.
#[cfg(any(
    target_arch = "x86",
    target_arch = "arm",
    target_arch = "riscv32",
    target_arch = "loongarch64",
    target_arch = "powerpc64",
    target_arch = "s390x",
    target_arch = "mips64",
    target_arch = "sparc64"
))]
fn jit() {
    use crate::ipc::Object;
    use crate::{process, programs};
    use kernel64::cap::Rights;
    use kernel64::memory::addr::{PhysAddr, VirtAddr};
    use kernel64::paging::{Flags, Format, MapError, PageSize};

    // A program's page, writable and runnable: refused - with a frame
    // no one uses, at a program's address, in the kernel's own tables
    // (nothing is made there when the map is refused). Not on a PC CPU
    // without NX (QEMU's qemu32): no entry can say "not executable"
    // there, so every page a program may read it may also run, and
    // there is nothing to refuse (i686-test's jit boot has NX).
    let nx = mm::no_execute().contains(Flags::NO_EXECUTE);
    if nx {
        let refused = mm::with_memory(|tables, frames| {
            let virt = VirtAddr::new(0x40_0000);
            let answer = tables.map(virt, PhysAddr::new(0x10_0000), PageSize::Size4K, Flags::USER | Flags::WRITABLE, frames);
            if answer.is_ok() {
                let _ = tables.unmap(virt);
            }
            answer
        });
        assert_eq!(refused, Err(MapError::WritableAndExecutable), "W^X: a program's page writable and runnable was not refused");
    }

    let run = |with_jit: bool| {
        let handles = if with_jit { alloc::vec![(Object::Jit, Rights(abi::rights::DUPLICATE | abi::rights::TRANSFER))] } else { Vec::new() };
        let (jitrun, thread) = process::spawn("jitrun", programs::JITRUN, handles).expect("loading jitrun");
        threads::join(thread);
        assert_eq!(jitrun.exit_code(), Some(0), "jitrun failed, with the jit handle: {with_jit} (the code is the failed check's)");
    };
    let steps = process::code_cache_steps();
    #[cfg(target_arch = "mips64")]
    let (synced, here) = (
        crate::arch::smp::CODE_SYNCED.load(core::sync::atomic::Ordering::Relaxed),
        crate::arch::smp::CODE_HERE.load(core::sync::atomic::Ordering::Relaxed),
    );
    run(true);
    run(false);
    // Two pages made code: one step each on ARMv7, PowerPC64, MIPS64 and
    // SPARC64, one a call elsewhere.
    let made = process::code_cache_steps() - steps;
    assert_eq!(made, 2, "the instruction caches were not made right for each piece of code");
    // MIPS64: every other CPU's instruction cache dropped too, once a
    // call (`synci` is each CPU's own).
    #[cfg(target_arch = "mips64")]
    let others = {
        let others = crate::arch::smp::started().len() as u64 - 1;
        let synced = crate::arch::smp::CODE_SYNCED.load(core::sync::atomic::Ordering::Relaxed) - synced;
        let here = crate::arch::smp::CODE_HERE.load(core::sync::atomic::Ordering::Relaxed) - here;
        // A request each MEMORY_PROTECT to code and each program loaded
        // (jitrun twice): the asking CPU's own cache first, then each
        // other's (ports-64-jit-1, from review: the asker may not be
        // the CPU that ran the `synci`s).
        // At least these: another program loaded meanwhile (a service,
        // with init) asks too, and its answers count with them.
        let asked = if others > 0 { 4 } else { 0 };
        assert!(here >= asked, "code was made without the asking CPU's own instruction cache dropped ({here} of {asked})");
        assert!(synced >= here * others, "code was made without every other CPU's instruction cache dropped ({synced} of {})", here * others);
        others
    };
    threads::yield_now();
    let frames = mm::unused_frames();
    run(true);
    run(false);
    threads::yield_now();
    assert_eq!(mm::unused_frames(), frames, "jitrun leaked frames");
    #[cfg(not(target_arch = "mips64"))]
    let how = if cfg!(target_arch = "arm") {
        "each page's data cache cleaned (DCCMVAU) and the instruction caches dropped (ICIALLUIS)"
    } else if cfg!(target_arch = "riscv32") {
        "fence.i here and on the other harts (the SBI's)"
    } else if cfg!(target_arch = "loongarch64") {
        "ibar only (the hardware keeps the instruction cache coherent)"
    } else if cfg!(target_arch = "powerpc64") {
        "each page's data cache lines stored (dcbst) and instruction cache lines dropped on every CPU (icbi), then isync"
    } else if cfg!(target_arch = "sparc64") {
        "each page flushed a doubleword at a time (flush)"
    } else if cfg!(target_arch = "s390x") {
        "a serialisation only (z/Architecture's fetches follow stores)"
    } else {
        "no instruction-cache step (the PC's fetches follow writes)"
    };
    #[cfg(target_arch = "mips64")]
    let how = alloc::format!("each page's lines synchronised (synci) and a hazard barrier (jr.hb); {others} other CPU(s) dropped their instruction caches on an IPI");
    let tables = if nx {
        "a program's page writable and runnable refused"
    } else {
        "no NX on this CPU: no page can be kept from running, W^X not held by the tables"
    };
    kprintln!(
        "[selftest] jit: {tables} ({:?}); jitrun with the jit handle ran code written at run time, from read-write and from read-only, and it stayed code; without it every READ_EXECUTE refused; {how}; nothing leaked",
        Format::native()
    );
}

/// map-limit-1: a program with no handle at all maps one memory object
/// of its own again and again (mapflood). Each mapping's page tables
/// are the kernel's memory, taken for it: counted against it now, they
/// stop it at its limit - with OutOfMemory, the machine's memory falling
/// by no more than its account says. Then unmapped, and a page mapped
/// and unmapped 10,000 times: its account does not grow. Twice, and
/// nothing may be left.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64"))]
fn mappings() {
    use crate::{process, programs};
    let run = || {
        threads::yield_now();
        let before = mm::unused_frames();
        let (flood, thread) = process::spawn("mapflood", programs::MAPFLOOD, Vec::new()).expect("loading mapflood");
        // The most the machine lost, and the most its account said,
        // while it ran: read every time it lets this CPU go.
        let (mut lowest, mut charged) = (before, 0);
        while flood.exit_code().is_none() {
            lowest = lowest.min(mm::unused_frames());
            charged = charged.max(flood.account.used());
            threads::yield_now();
        }
        threads::join(thread);
        (flood.exit_code(), before - lowest, charged)
    };
    let (code, fell, charged) = run();
    let kib = kernel64::memory::addr::PAGE_SIZE / 1024;
    assert_eq!(code, Some(0), "mapflood's checks failed (the code is the failed check's: mapflood.rs)");
    // What the machine lost is what its account said, but for what no
    // account counts: its thread's kernel stack, its handle table, the
    // pages of the kernel's heap its records took (8 MiB is far more).
    // Before map-limit-1 it lost 147924 KiB for 16460 KiB counted.
    let slack = (8 << 20) / kernel64::memory::addr::PAGE_SIZE;
    assert!(
        fell as u64 <= charged + slack,
        "mapflood took {} KiB of the machine's memory, its account said {} KiB: page tables not counted",
        fell as u64 * kib,
        charged * kib
    );
    threads::yield_now();
    let frames = mm::unused_frames();
    let _ = run();
    threads::yield_now();
    assert_eq!(mm::unused_frames(), frames, "mapflood leaked frames");
    kprintln!("[selftest] mappings: mapflood's mappings counted and refused at its limit (OutOfMemory); the machine's free memory fell by {} KiB while it ran, its account said at most {} KiB (page tables counted); 10,000 maps and unmaps grew nothing; reads of reserved memory that made tables refused at its limit; nothing leaked", fell as u64 * kib, charged * kib);
}

/// K300 (map-limit-1): a starter's lifeline of its child ends the child
/// when the starter ends - killed, or crashed - or closes it; a child it
/// holds no lifeline of runs on. tether starts two copies of itself from
/// its own file, "tied" (a lifeline made) and "loose" (none), each of
/// which only waits; here it is killed, then crashes, then closes the
/// lifeline itself (and checks that, and the refusals, on its own).
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64"))]
fn lifelines() {
    use crate::ipc::{self, Object};
    use crate::memory_object::MemoryObject;
    use crate::{process, programs};
    use kernel64::cap::Rights;
    let page = kernel64::memory::addr::PAGE_SIZE as usize;
    // tether's own file, as a memory object it may start programs from.
    let image = MemoryObject::new(programs::TETHER.len().div_ceil(page) as u64).expect("memory for tether's file");
    for (n, &frame) in image.frames().iter().enumerate() {
        let part = &programs::TETHER[n * page..programs::TETHER.len().min((n + 1) * page)];
        // SAFETY: a frame of the new object, nobody else's yet; a page,
        // of which `part` fills at most all.
        mm::with_page(frame, |there| unsafe { core::ptr::copy_nonoverlapping(part.as_ptr(), there, part.len()) });
    }
    let image = Arc::new(image);
    // Up to 5 seconds for what a test waits for: a kill takes effect at
    // the next tick, a process's end soon after.
    let until = |done: &dyn Fn() -> bool| {
        (0..500).any(|_| {
            let now = done();
            if !now {
                threads::sleep(1);
            }
            now
        }) || done()
    };
    for mode in ["killed", "crashed", "closed"] {
        let (tx, rx) = ipc::channel();
        // Arguments are words each ended by a zero (abi::arguments).
        let word: Vec<u8> = mode.bytes().chain([0]).collect();
        ipc::kernel_send(&tx, &word, Vec::new()).expect("sending the mode");
        drop(tx);
        let loaded = process::load("tether", programs::TETHER).expect("loading tether");
        let handles = alloc::vec![
            (rx, Rights::ALL),
            (Object::Launcher, Rights(abi::rights::TRANSFER)),
            (Object::Memory(Arc::clone(&image)), Rights(abi::rights::READ | abi::rights::TRANSFER)),
        ];
        let starter = Arc::clone(&loaded);
        let thread = process::start(&loaded, handles, abi::startup::ARGUMENTS);
        drop(loaded);
        if mode == "closed" {
            threads::join(thread);
            assert_eq!(starter.exit_code(), Some(0), "tether closed: its checks failed (the code is the failed check's: tether.rs)");
            continue;
        }
        // Its two children, once both are there: "loose" is started
        // after the lifeline of "tied" is made.
        let child = |name: &str| process::all().into_iter().find(|p| p.name == name && p.pid > starter.pid);
        let mut found = None;
        let started = until(&|| child("loose").is_some() || starter.exit_code().is_some());
        if started {
            found = child("tied").zip(child("loose"));
        }
        let Some((tied, loose)) = found else {
            panic!("tether {mode}: its children were not both started (it ended with {:?})", starter.exit_code());
        };
        if mode == "killed" {
            process::kill(&starter);
        }
        threads::join(thread);
        let wanted = if mode == "killed" { abi::STOPPED } else { abi::KILLED };
        assert_eq!(starter.exit_code(), Some(wanted), "tether {mode}: not ended as asked");
        assert!(until(&|| tied.exit_code().is_some()), "tether {mode}: tied ran on after its starter ended");
        assert_eq!(tied.exit_code(), Some(abi::STOPPED), "tether {mode}: tied not ended by its lifeline");
        threads::sleep(2);
        assert_eq!(loose.exit_code(), None, "tether {mode}: loose, with no lifeline, ended with its starter");
        process::kill(&loose);
        assert!(until(&|| loose.exit_code().is_some()), "tether {mode}: loose not ended by a kill");
    }
    kprintln!(
        "[selftest] lifelines: a starter killed, and one crashed, took the child it held a lifeline of with it (K300); the child it held none of ran on; closing a lifeline ended its child; a lifeline refused without KILL, of no process, and copied"
    );
}

/// K25: one program loaded eight times gets its stack, its memory and
/// - built position-independent - its code in different places: each
/// page-aligned, the stack within 64 MiB under the top, the memory's
/// base in the first quarter of its area, the code in the 1 TiB from 4
/// GiB. Two of eight alike would be a chance of one in thousands; all
/// eight alike means nothing is random. With "aslr=off", all eight the
/// same.
fn aslr() {
    use crate::{process, programs};
    let layouts: Vec<(u64, u64, u64)> = (0..8)
        .map(|_| {
            let loaded = process::load("hello", programs::HELLO).unwrap_or_else(|e| panic!("loading hello: {e:?}"));
            let (stack, base) = loaded.layout();
            (stack, base, loaded.entry())
        })
        .collect();
    let distinct = |pick: fn(&(u64, u64, u64)) -> u64| {
        let mut values: Vec<u64> = layouts.iter().map(pick).collect();
        values.sort_unstable();
        values.dedup();
        values.len()
    };
    let (stacks, bases, entries) = (distinct(|l| l.0), distinct(|l| l.1), distinct(|l| l.2));
    if !process::aslr() {
        assert!(stacks == 1 && bases == 1 && entries == 1, "ASLR off, yet {stacks} stack tops, {bases} bases, {entries} entries");
        kprintln!("[selftest] aslr: off - one program loaded 8 times, all in one place, its code at {:#x}", layouts[0].2);
        return;
    }
    // The memory's base in the first quarter of the mapping area, the
    // code in the program area: abi's areas for this width (K175,
    // k175-4) and on 64 bits this CPU (k169-sv39-1: RISC-V's inside its
    // 256 GiB half, the PC's as they always were; process.rs checks abi's
    // agree with the kernel's user_layout). stack-night-1 joined the two.
    let quarter = (abi::MAPPING_AREA.end - abi::MAPPING_AREA.start) / 4;
    let (base_range, entry_range) = (abi::MAPPING_AREA.start..abi::MAPPING_AREA.start + quarter, abi::PROGRAM_AREA);
    // SPARC64's programs are fixed where they were linked (k173-2: lld
    // makes no SPARC PIE), so their code stays there, every time; their
    // stack and memory still move (k173-5).
    let code_moves = cfg!(not(target_arch = "sparc64"));
    for &(stack, base, entry) in &layouts {
        assert!(stack % 4096 == 0 && base % 4096 == 0, "ASLR: not page-aligned: {stack:#x}, {base:#x}");
        assert!((abi::stack::TOP - abi::stack::SHIFT_MAX..=abi::stack::TOP).contains(&stack), "ASLR: a stack top out of range: {stack:#x}");
        assert!(base_range.contains(&base), "ASLR: a memory base out of range: {base:#x}");
        assert!(!code_moves || entry_range.contains(&entry), "ASLR: code out of its range: {entry:#x}");
    }
    let code_ok = if code_moves { entries > 1 } else { entries == 1 };
    assert!(stacks > 1 && bases > 1 && code_ok, "ASLR: 8 loads, {stacks} stack tops, {bases} memory bases, {entries} code places");
    if code_moves {
        kprintln!("[selftest] aslr: one program loaded 8 times: {stacks} stack tops, {bases} memory bases, {entries} places for its code");
    } else {
        kprintln!("[selftest] aslr: one program loaded 8 times: {stacks} stack tops, {bases} memory bases; its code where it was linked, {:#x} (fixed)", layouts[0].2);
    }
}

/// IPC: a service and its client, connected by one channel the kernel
/// made. The client tests every rule of handles and channels, then asks
/// the service to crash and must survive it. Twice - and then every
/// channel and every frame must be gone.
pub fn ipc() {
    use crate::{ipc, process, programs};
    use kernel64::cap::Rights;

    let run = || {
        let (service_end, client_end) = ipc::channel();
        let (service, service_thread) =
            process::spawn("echod", programs::ECHOD, alloc::vec![(service_end, Rights::ALL)]).expect("loading echod");
        let (client, client_thread) =
            process::spawn("echoc", programs::ECHOC, alloc::vec![(client_end, Rights::ALL)]).expect("loading echoc");
        threads::join(client_thread);
        threads::join(service_thread);
        assert_eq!(client.exit_code(), Some(0), "echoc failed (the code is the line of the failed check)");
        assert_eq!(service.exit_code(), Some(abi::KILLED), "echod should have crashed");
    };

    run();
    threads::yield_now();
    let frames = mm::unused_frames();
    run();
    threads::yield_now();
    assert_eq!(mm::unused_frames(), frames, "IPC leaked frames");
    assert_eq!(ipc::live_channels(), 0, "channels leaked");
    kprintln!("[selftest] ipc: echo service and client - rights, transfer, backpressure, crash isolation; 0 channels left");
}

/// Files: the file service and a client that tests it - long files,
/// listings, refusals, careless requests. When the client is done it
/// closes its end, and the service must end cleanly. Twice, and then
/// nothing may be left: no channel (each request made one for its
/// reply), no frame (the service's heap held every file).
pub fn files() {
    use crate::{ipc, process, programs};
    use kernel64::cap::Rights;

    let run = || {
        let (service_end, client_end) = ipc::channel();
        // The second channel: requests on it may only read.
        let (service_look, client_look) = ipc::channel();
        let (service, service_thread) =
            process::spawn("fs", programs::FS, alloc::vec![(service_end, Rights::ALL), (service_look, Rights::ALL)])
                .expect("loading fs");
        let (client, client_thread) =
            process::spawn("fscheck", programs::FSCHECK, alloc::vec![(client_end, Rights::ALL), (client_look, Rights::ALL)])
                .expect("loading fscheck");
        threads::join(client_thread);
        threads::join(service_thread);
        assert_eq!(client.exit_code(), Some(0), "fscheck failed (the code is the line of the failed check)");
        assert_eq!(service.exit_code(), Some(0), "fs should end when its last client goes");
    };

    run();
    threads::yield_now();
    let frames = mm::unused_frames();
    run();
    threads::yield_now();
    assert_eq!(mm::unused_frames(), frames, "the file service leaked frames");
    assert_eq!(ipc::live_channels(), 0, "channels leaked");
    kprintln!("[selftest] files: fs and fscheck, twice - every check passed, 0 channels and no frames left");
}

/// Kill: a program that never ends, ended from outside - in each state a
/// thread can be in when the kill arrives. Computing in user mode (only
/// the timer interrupt gets it back into the kernel), making system
/// calls in a loop, asleep, waiting for a message that will never come,
/// and not yet run at all. Each must end with STOPPED, promptly; and
/// then nothing may be left: no frame, no channel (the waiting one made
/// a channel of its own, which must close with it).
/// The debugger's use of the CPU (K262): `stepcheck`, given a launcher,
/// starts `stepee` stopped and single-steps it - over a system call, a
/// page fault, into a signal's handler - stops it at a watchpoint and a
/// hardware breakpoint, refuses bad slots, detaches mid-step, and sees
/// a stopped program let go when its handle with DEBUG is buried
/// unread (debug-buried-1); its
/// exit code is a bit for each check that failed (stepcheck.rs). A
/// failure is said, as FAILED, and the boot goes on: the boot tests
/// look for the line.
pub fn debugger() {
    use crate::{ipc, process, programs};
    use kernel64::cap::Rights;

    // First the hole any program could use, debugger or not
    // (CVE-2018-8897): `mov ss` with the trap flag, before a `syscall`
    // and an `int3`. It must end with 0, the machine still up.
    #[cfg(target_arch = "x86_64")]
    let before = crate::arch::idt::held_back();
    match process::spawn("heldback", programs::HELDBACK, alloc::vec![]) {
        Ok((program, thread)) => {
            threads::join(thread);
            match program.exit_code() {
                Some(0) => {
                    #[cfg(target_arch = "x86_64")]
                    kprintln!(
                        "[selftest] held back: mov ss with the trap flag before syscall and int3 - survived; {} debug exceptions dropped in the kernel's entry (CVE-2018-8897)",
                        crate::arch::idt::held_back() - before
                    );
                }
                code => kprintln!("[selftest] held back: FAILED - heldback ended with {code:?}"),
            }
        }
        Err(e) => kprintln!("[selftest] held back: FAILED - heldback not started: {e:?}"),
    }

    let launcher = (ipc::Object::Launcher, Rights(abi::rights::TRANSFER));
    let (checker, thread) = match process::spawn("stepcheck", programs::STEPCHECK, alloc::vec![launcher]) {
        Ok(started) => started,
        Err(e) => {
            kprintln!("[selftest] debugger: FAILED - stepcheck not started: {e:?}");
            return;
        }
    };
    threads::join(thread);
    match checker.exit_code() {
        Some(0) => kprintln!(
            "[selftest] debugger: entry stop, thread ids, single steps (over a system call, a page fault, into a signal's handler), \
             a watchpoint, a hardware breakpoint, a read watch on mov ss's word, bad slots refused, detached mid-step, \
             the load bias of two starts (IMAGES), a stopped program let go when its handle with DEBUG was buried unread"
        ),
        code => kprintln!("[selftest] debugger: FAILED - stepcheck's checks {code:?} (bits: stepcheck.rs)"),
    }
}

pub fn kill() {
    use crate::{ipc, process, programs};
    const TRIES: usize = 10;
    use kernel64::cap::Rights;

    // Starts `forever MODE`: its arguments arrive as a program's do, in
    // a channel with one message.
    let start = |mode: &str| {
        let (tx, rx) = ipc::channel();
        ipc::kernel_send(&tx, mode.as_bytes(), Vec::new()).expect("sending the arguments");
        drop(tx);
        let loaded = process::load("forever", programs::FOREVER).expect("loading forever");
        let thread = process::start(&loaded, alloc::vec![(rx, Rights::ALL)], abi::startup::ARGUMENTS);
        (Arc::clone(&loaded), thread)
    };
    let run = || {
        for mode in ["spin", "yield", "sleep", "wait", "unborn"] {
            // "Promptly" is up to 3 ticks, measured up to ten times:
            // ticks follow the CPU's counter, so a host that stops this
            // virtual machine for a moment makes one kill look slow
            // (under KVM with every host CPU busy, 4 boots in 40 did);
            // a kill that really is slow is slow every time (journal
            // entry 105). Three tries were not enough under `make
            // test64`'s load, emulated: one busy stretch of the host
            // outlasted all three (K?-slow-kill: entry 153's bug 10,
            // K82's run with 12 ticks; journal entry 250). Ten tries
            // span seconds, and cost nothing when the first is prompt.
            let mut took = 0;
            for _ in 0..TRIES {
                let (process, thread) = start(mode);
                if mode != "unborn" {
                    threads::sleep(3); // long enough to get where it is going
                }
                assert_eq!(process.exit_code(), None, "forever {mode} ended by itself");
                let asked = interrupts::ticks();
                process::kill(&process);
                process::kill(&process); // asking twice is asking once
                threads::join(thread);
                took = interrupts::ticks() - asked;
                assert_eq!(process.exit_code(), Some(abi::STOPPED), "forever {mode} after the kill");
                process::kill(&process); // already ended: nothing happens
                assert_eq!(process.exit_code(), Some(abi::STOPPED));
                if took <= 3 {
                    break;
                }
            }
            assert!(took <= 3, "forever {mode} took {took} ticks to end, {TRIES} times over");
        }
    };

    run();
    threads::yield_now(); // let the last exited thread be reaped
    let frames = mm::unused_frames();
    run();
    threads::yield_now();
    assert_eq!(mm::unused_frames(), frames, "killed processes leaked frames");
    assert_eq!(ipc::live_channels(), 0, "killed processes leaked channels");
    kprintln!("[selftest] kill: spinning, yielding, sleeping, waiting and not yet started - each stopped within 3 ticks; nothing leaked");
}

/// A disk: the block driver, given a device the kernel found and made
/// ready, and a client that tests it - every kind of request, the
/// refusals, and writes read back. The driver is a program: all it has
/// of the device is three handles.
///
/// Twice, with the same handles: the second driver finds the device as
/// the first left it, and must reset it and start over - which is what
/// restarting a crashed driver will be. Then nothing may be left; and
/// the device must have interrupted, or the driver was not waiting for
/// it but asking over and over.
#[cfg(any(target_arch = "aarch64", target_arch = "riscv64", target_arch = "riscv32", target_arch = "arm", target_arch = "s390x"))]
pub fn disk(found: Option<&(abi::MmioDeviceInfo, alloc::sync::Arc<crate::device::Device>)>) {
    use crate::memory_object::MemoryObject;
    use crate::{arch, ipc, process, programs};
    use kernel64::cap::Rights;

    let Some((described, device)) = found else {
        kprintln!("[selftest] disk: no block device a driver exists for - not run");
        return;
    };
    // What init gives blk (K75): the device's handle - blk asks it for
    // the registers and the interrupt - and DMA memory, as much as
    // init's table says for blk (the `devices` crate's BLK_DMA_PAGES):
    // the queue and headers, then 128 KiB for each of the 8 requests blk
    // has in flight at most (K10) - so that blkcheck's requests sent
    // together are in flight together here too.
    // The table's pages are 4 KiB ones (its layouts are worked out when
    // built); the kernel's may be 16 or 64 KiB, so the bytes are asked
    // for in those, rounded up, as init does (`devices::in_pages_of`).
    // Taken as the kernel's own pages they were 4 or 16 times the memory,
    // contiguous (k161-pagesize-2).
    const BLK_DMA_PAGES: u64 = 9 + 8 * 32;
    const BLK_DMA_BYTES: u64 = BLK_DMA_PAGES * 4096;
    let pages = BLK_DMA_BYTES.div_ceil(kernel64::memory::addr::PAGE_SIZE);
    // The same device object init will be handed: one interrupt line.
    let device = ipc::Object::Device(alloc::sync::Arc::clone(device));
    let (dma, dma_physical) = MemoryObject::contiguous(pages).expect("contiguous memory for the disk's DMA");
    let info = abi::MmioDeviceInfo { dma_physical, dma_size: dma.size(), ..*described };
    let dma = ipc::Object::Memory(alloc::sync::Arc::new(dma));
    let run = || {
        let (to_driver, description) = ipc::channel();
        ipc::kernel_send(&to_driver, &info.to_bytes(), Vec::new()).expect("sending the description");
        let (writers, write_requests) = ipc::channel();
        let (readers, read_requests) = ipc::channel();
        // The driver's handles, in the order it expects: the device,
        // DMA memory, the description, its two request channels.
        let handles = alloc::vec![
            (device.clone(), Rights::ALL),
            (dma.clone(), Rights::ALL),
            (description, Rights::ALL),
            (write_requests, Rights::ALL),
            (read_requests, Rights::ALL),
        ];
        let (driver, driver_thread) = process::spawn("blk", programs::BLK, handles).expect("loading blk");
        let (client, client_thread) =
            process::spawn("blkcheck", programs::BLKCHECK, alloc::vec![(writers, Rights::ALL), (readers, Rights::ALL)])
                .expect("loading blkcheck");
        threads::join(client_thread);
        threads::join(driver_thread);
        drop(to_driver);
        assert_eq!(driver.exit_code(), Some(0), "blk should end when its last client goes");
        match client.exit_code() {
            Some(0) => true,
            // Not the disk the test is for - one with someone's files
            // on it. The client read its first sector and stopped.
            Some(abi::block::NOT_THE_TEST_DISK) => false,
            code => panic!("blkcheck failed: {code:?} (the code is the line of the failed check)"),
        }
    };

    let before = arch::device_interrupts();
    if !run() {
        kprintln!("[selftest] disk: blk started on it and read it; not the test's own disk, so nothing more was asked of it");
        return;
    }
    threads::yield_now();
    let frames = mm::unused_frames();
    let first = arch::device_interrupts() - before;
    assert!(run(), "the test's disk stopped being the test's disk");
    threads::yield_now();
    let second = arch::device_interrupts() - before - first;
    assert_eq!(mm::unused_frames(), frames, "the disk driver leaked frames");
    assert_eq!(ipc::live_channels(), 0, "channels leaked");
    if info.interrupt {
        // Each run makes well over a hundred requests of the device. Not
        // each is an interrupt of its own - one that finishes while the
        // line is off shares the next. Most are, on an idle host; on a
        // busy one the driver runs late, and many requests finish before
        // it unmasks the line: 9, 10 and 34 interrupts in a run under
        // `make test64`'s load, three times (K?-disk-interrupts, journal
        // entry 250) - and once 3 in a run, on a host busier still, which
        // the bound then, 5, made a panic (test-races-1). What this checks
        // is that the driver waits for the disk's interrupts: one that
        // never unmasked the line would get one at most. So 2 a run is
        // the bound: it finds that fault, and no busy host is mistaken
        // for it.
        assert!(first >= 2 && second >= 2, "the disk interrupted {first} and {second} times: the driver is not waiting for it");
    }
    kprintln!(
        "[selftest] disk: blk and blkcheck, twice on one device - every check passed; {} interrupts passed to the driver; nothing leaked",
        first + second
    );
}
