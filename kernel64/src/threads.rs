//! Kernel threads: the mechanism around `kernel64::sched`'s decisions.
//!
//! Each thread has its own kernel stack (with a guard page below it), a
//! saved stack pointer while it is not running, and - until it starts -
//! the closure it will run. The scheduler policy says who runs next;
//! this module makes it happen with `arch::context::switch`.
//!
//! Everything that touches the scheduler or switches runs with
//! interrupts disabled: a timer interrupt arriving halfway through a
//! switch would find the bookkeeping half-updated, and the policy's locks
//! are taken by the timer interrupt too.
//!
//! With several CPUs that is no longer enough: interrupts off stops this
//! CPU from being interrupted, not another CPU from running. The policy
//! locks for itself - a lock per CPU since K193 (journal entry 153; see
//! "Locks" in sched.rs) - and the table of threads has its own lock,
//! THREADS, which no switch takes. Four rules exist only because of the
//! other CPUs:
//!
//! 1. **A thread is loaded only after it has been saved.** A thread
//!    that gives way is queued by `pick_next` at once, before its CPU
//!    has saved its registers; another CPU may take it in that moment.
//!    So each thread has a `leaving` flag: set before `pick_next` may
//!    queue it, cleared by its CPU once the switch away from it is done
//!    (`switched`); a CPU that is to load a thread first waits while the
//!    flag is set. Without the wait, two CPUs would be on one stack.
//!    (Until K193 one lock was held across every switch instead - rule
//!    1 was "the lock is held across the switch" - and every switch on
//!    every CPU waited for it.)
//!
//! 2. **Say you will sleep, then look.** A thread that waits first
//!    marks itself blocked and only then checks what it is waiting for.
//!    The other way round, the thing could happen - on another CPU -
//!    between the check and the mark, its wake-up would find nobody
//!    blocked, and the thread would sleep for ever. In this order a
//!    wake-up that comes too early finds the mark and undoes it
//!    (sched.rs: a thread woken before it left its CPU stays).
//!
//! 3. **A waiter stays in its queue until it leaves.** Waking does not
//!    take anyone out (see `WaitQueue::wake_all` for the wake-up this
//!    lost when it did).
//!
//! 4. **A thread is gone when no CPU is on it.** An exited thread's
//!    stack is freed, and `join` returns, only after its CPU has
//!    switched away: the policy has forgotten it (`remove`) and its
//!    `leaving` flag is clear.
//!
//! Threads do not belong to CPUs. Each CPU has a queue, and takes from
//! any; a thread runs on whichever CPU takes it next.

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicU8, AtomicUsize, Ordering};

use kernel64::ioports::PortBitmap;
use kernel64::policy::SchedContext;
use kernel64::sched::{Hold, Scheduler, State, Switch, ThreadId, Waker};
use kernel64::smp::MAX_CPUS;

use crate::arch::{self, context, mmu, syscall};
use crate::process::Process;
use crate::irqlock::IrqLock;
use crate::mm::{self, KernelStack};
use crate::interrupts;

type Entry = Box<dyn FnOnce() + Send>;

struct Thread {
    name: &'static str,
    /// Saved while the thread is not running. Written by the switch.
    rsp: u64,
    /// Owned for its Drop, which unmaps and frees the stack once the
    /// thread is reaped. None for the boot thread (the boot stack).
    _stack: Option<KernelStack>,
    /// The top of that stack: where the CPU lands on a system call or an
    /// interrupt from user mode.
    stack_top: Option<u64>,
    /// The process whose address space this thread runs in; None for
    /// kernel threads, which use the kernel's.
    process: Option<Arc<Process>>,
    entry: Option<Entry>,
    /// A thread of a program: its thread pointer (FS base on x86_64,
    /// TPIDR_EL0 on AArch64), through which it finds its thread-local
    /// variables. Kept here while the thread is not running, loaded into
    /// the CPU when it is switched to (see `schedule`).
    pointer: u64,
    /// x86_64 with FSGSBASE (K252): the program's GS base, which it may
    /// set itself (`wrgsbase`); kept and loaded as `pointer` is. 0 for a
    /// new thread, and always 0 without FSGSBASE.
    #[cfg(target_arch = "x86_64")]
    user_gs: u64,
    /// A thread of a program: the stack its signals marked "on stack"
    /// are delivered on (SIGNAL_STACK) - base and size; size 0, none.
    signal_stack: (u64, u64),
    /// In a system call (K262, `set_call_frame`): where its program's
    /// registers are, as the call's way in saved them, and how to read
    /// them - for a debugger's stop that finds it waiting there.
    call: Option<CallFrame>,
    /// Its floating-point registers while it is not running, on a CPU
    /// that keeps them here rather than in the switch frame (RISC-V:
    /// arch/riscv64/context.rs; x86_64 since k254-fpu-1, a block only
    /// for a thread that `keeps_fp`, written and read only by its
    /// switches - arch/x86_64/context.rs; empty on the others).
    fp: context::FpArea,
    /// SIGNALS_REFUSE: this thread takes none of its process's signals.
    refuses_signals: bool,
    /// A signal was delivered to it, and it has made no system call
    /// since (sigqueue-2): it is still in the signal's entry, before
    /// the library has blocked what the handler blocks. No signal is
    /// delivered on an interrupt's or a fault's way back meanwhile
    /// (`signals::on_return`).
    in_signal_entry: bool,
    /// SIGNAL_TAKE's wait (sigqueue-1): the held signals that end it as
    /// they come - sigwaitinfo's set - while it waits; 0 otherwise.
    awaited_signals: u64,
    /// ROBUST_LIST_SET (K211): its list of the robust mutexes it holds,
    /// walked when it ends (futex::release_robust); 0 for none.
    robust_list: u64,
    /// The thread doing its process's exec (J57): its waits are not cut
    /// short, by the exec's stopping of the others or by a kill (which
    /// the exec carries to the new program).
    execing: bool,
    /// Serving a call (K199): it took a call's request and has not yet
    /// waited with none left (`serve_at`, `served`). Its next send is
    /// then most likely the answer its caller waits for, and its next
    /// step to wait for the next request: that send wakes the caller
    /// onto this CPU (`answering`).
    serving: bool,
    /// The scheduling context it runs on (K97), if it took one: its
    /// time is charged to its budget, and spent, it waits for the next
    /// period (`throttle_if_spent`). With the priority it had before.
    context: Option<(Arc<SchedContext>, i8)>,
    /// While it serves a call: the context of the thread it serves, if
    /// that one runs on one (K98). Its time is charged there, not to
    /// its own - the client pays for the work it asked for.
    client: Option<Arc<SchedContext>>,
    /// Rule 1: set while a CPU is switching away from this thread and has
    /// not yet saved it; a CPU that is to load it waits for it to clear.
    leaving: AtomicBool,
    /// A kernel thread that uses the vector registers after all, so the
    /// switch saves and loads them as a program thread's (`spawn_fp`).
    /// Only hardfloat-1's self-test (selftest/fpu.rs) makes one: it fills
    /// the registers in kernel threads to prove the switch keeps them.
    /// Every other kernel thread is skipped (K254, `arch::SKIP_SAVE`).
    /// Set before the thread is queued, never changed.
    own_fp: bool,
    /// What it waits on, while a program's system call waits (cmake-hang-1,
    /// kernel64::waitnote): the dump says which call, on which channel,
    /// process or futex - not only "blocked (waiting)". Written only by
    /// the thread itself (`note_wait`), read by the dump with no lock.
    note: kernel64::waitnote::Slot,
    /// Pipe writes left that wake their reader plain (ipc-direct-1,
    /// `stream_hold_allowed`): set when a reader it woke onto its CPU was
    /// still waiting there at the release - a writer that goes on working
    /// rather than reading (`stream_released`) - and counted down by each
    /// write that wakes a reader.
    stream_backoff: u8,
    /// How many such misses came one soon after another, with no hit
    /// between (a wait soon after its own hold, `note_quick_wait`): the
    /// backoff is 2^this - 1 writes (1, 3, 7 ... 255).
    stream_level: u8,
    /// When the last miss was (`now_ns`).
    stream_missed_at: u64,
    /// When it last waited while its own pipe hold was still young
    /// (`note_quick_wait`), else 0: a writer whose read follows its write,
    /// whose holds set no timer for QUICK_NS after (`kernel64::synchold`).
    /// Cleared by a miss.
    stream_quick_at: u64,
}

impl Thread {
    fn new(name: &'static str, rsp: u64, stack: Option<KernelStack>, process: Option<Arc<Process>>, entry: Option<Entry>, pointer: u64) -> Box<Thread> {
        let stack_top = stack.as_ref().map(KernelStack::top);
        // A program's thread uses the vector registers: its block (x86_64).
        let fp = context::FpArea::new(process.is_some());
        Box::new(Thread { name, rsp, _stack: stack, stack_top, process, entry, pointer, #[cfg(target_arch = "x86_64")] user_gs: 0, signal_stack: (0, 0), fp, refuses_signals: false, in_signal_entry: false, call: None, awaited_signals: 0, execing: false, robust_list: 0, serving: false, context: None, client: None, leaving: AtomicBool::new(false), own_fp: false, note: kernel64::waitnote::Slot::new(), stream_backoff: 0, stream_level: 0, stream_missed_at: 0, stream_quick_at: 0 })
    }

    /// Whether the switch saves and loads its vector registers: a
    /// program's thread, or a kernel thread made by `spawn_fp`.
    fn keeps_fp(&self) -> bool {
        self.process.is_some() || self.own_fp
    }

    /// What the policy keeps to find this record again: its address. A
    /// Box never moves what it holds, and the record is freed only once
    /// the policy has forgotten the thread (rule 4).
    fn handle(&self) -> usize {
        self as *const Thread as usize
    }
}

/// The thread record at `handle` (`Thread::handle`).
///
/// Every field but `leaving` is touched only by the CPU the thread runs
/// on, or by the CPU switching to or from it - and those take turns by
/// rule 1. The table (THREADS) owns the record; it is freed only after
/// rule 4, when no CPU can hold its handle any more.
fn at(handle: usize) -> *mut Thread {
    handle as *mut Thread
}

/// The table of threads: who exists. Taken to add a thread, to reap one,
/// and to list them - never by a switch, a tick or a wake-up.
struct Threads {
    /// Boxed so each Thread stays put: the policy keeps its address
    /// (`handle`), and the switch reads and writes it without this lock.
    table: BTreeMap<ThreadId, Box<Thread>>,
    next_id: ThreadId,
}

static THREADS: IrqLock<Option<Threads>> = IrqLock::new(None);

/// The policy: made once by `init`, never freed. It locks for itself.
static POLICY: AtomicPtr<Scheduler> = AtomicPtr::new(core::ptr::null_mut());

/// The policy, if `init` has run.
fn try_policy() -> Option<&'static Scheduler> {
    // SAFETY: set once from a leaked Box, never changed or freed after.
    unsafe { POLICY.load(Ordering::Acquire).as_ref() }
}

fn policy() -> &'static Scheduler {
    try_policy().expect("threads not initialised")
}

/// What each CPU's switches, ticks and system calls read and write of
/// their own, together on a cache line of their own (K252,
/// k252-wake-2). They were seven arrays indexed by CPU, eight or sixty-
/// four CPUs to a line: every CPU's switch, tick and system call end
/// wrote a line its neighbours' next switch then missed in their caches
/// - false sharing, on the way of every wake-up. Only `active_root` is
/// read by other CPUs (`cpus_running`).
#[repr(align(64))]
struct Hot {
    /// The record of the thread each CPU runs (its handle): what the switch,
    /// a tick and a system call find it by, with no lock and no look-up.
    /// Written only by that CPU, at a switch, with interrupts off.
    current: AtomicUsize,
    /// The thread each CPU has just switched away from: the one whose
    /// `leaving` flag the thread switched to clears (rule 1, `switched`).
    previous: AtomicUsize,
    /// The address space loaded in each CPU's CR3 now, to skip reloading
    /// the same one (a reload flushes that CPU's TLB) - and to know which
    /// CPUs to tell when a translation is taken away (tlb.rs).
    ///
    /// Each CPU remembers translations on its own. A CPU that stops running
    /// a process always loads other page tables before it is idle - its
    /// idle thread's, at least - so a CPU that runs a process again has
    /// reloaded CR3 since, and remembers nothing stale about it. While it
    /// runs the process, though, another thread of the same process on
    /// another CPU may unmap a page: then this table is how the unmapping
    /// CPU finds the others to tell (`cpus_running`). Keeping a process's
    /// tables loaded while idling ("lazy TLB") would be faster, and would
    /// mean telling idle CPUs too.
    active_root: AtomicU64,
    /// When each CPU's current thread began to be counted (clock::monotonic,
    /// in nanoseconds): set at every switch and tick. 0 until the CPU's first.
    running_since: AtomicU64,
    /// Set when something done on a CPU - a wake-up, a new priority - asked
    /// that CPU to choose again: what the end of a system call reads before
    /// it takes the lock (`preempt_if_asked`). Without it, every call took
    /// the lock once more on its way out, about 130 ns a switch on MaK-WSL;
    /// with it, only calls that need to (journal entry 124).
    asked: AtomicBool,
    /// A sync wake-up made on this CPU (K192, K199), whose thread the
    /// scheduler keeps until it is released (`sync_release`) - only a hint
    /// of when to look:
    /// - RELEASE_NOW: at the end of this system call - a call's request,
    ///   whose caller waits for the answer within the same call;
    /// - RELEASE_HELD: at the end of the first system call made HOLD_NS (`kernel64::synchold`)
    ///   or more after it, or at the next tick - an answer, sent by a server
    ///   whose next wait is most likely soon: the wait for its next request.
    ///   A server that waits runs its caller here; one that goes on working
    ///   lets it go to another CPU after HOLD_NS, and one that makes no
    ///   system call meanwhile holds it up for a slice at most - a pipe's
    ///   writer no longer than HOLD_NS: its return to its program
    ///   sets the timer for then (ipc-direct-1, `kernel64::synchold`).
    ///
    /// Until sched-30 an answer was held only to the end of the server's
    /// next system call: right when that is the wait (channel_call's
    /// shape), but a server that first closed the channel it answered on -
    /// init, any server of call_reply's shape - let its caller go to another
    /// CPU a few microseconds before it waited, and paid a wake-up across
    /// CPUs for nothing (call-reply-1's journal: 36 us a round trip on two
    /// CPUs where 15 us was possible).
    sync_woken: AtomicU8,
    /// When a RELEASE_HELD wake-up was made on each CPU (`now_ns`).
    sync_held_since: AtomicU64,
    /// The sync wake-up kept is a pipe's reader's (ipc-direct-1,
    /// `Placement::Stream`): the handle of the writer that made it, else
    /// 0. Its release finding the reader still queued, with that writer
    /// still running here, is counted against it (`stream_released`).
    sync_stream: AtomicUsize,
}

impl Hot {
    const fn new() -> Hot {
        Hot {
            current: AtomicUsize::new(0),
            previous: AtomicUsize::new(0),
            active_root: AtomicU64::new(0),
            running_since: AtomicU64::new(0),
            asked: AtomicBool::new(false),
            sync_woken: AtomicU8::new(0),
            sync_held_since: AtomicU64::new(0),
            sync_stream: AtomicUsize::new(0),
        }
    }
}

static HOT: [Hot; MAX_CPUS] = [const { Hot::new() }; MAX_CPUS];

/// The thread running here: its record. Interrupts must be off, or the
/// thread could move to another CPU between asking and using. A raw
/// pointer, used a field at a time: while it runs only this CPU touches
/// its fields, but another CPU may read its `leaving` flag at any time,
/// and a `&mut` to the whole record would claim it was not.
fn here() -> *mut Thread {
    at(HOT[arch::cpu()].current.load(Ordering::Relaxed))
}

/// Threads that have exited and are not yet reaped: `reap` looks at the
/// table only when there are some, so that a switch takes no lock.
static EXITS: AtomicUsize = AtomicUsize::new(0);

/// Wakes everyone waiting in `join` whenever any thread exits.
static EXITED: WaitQueue = WaitQueue::new();

const IDLE: ThreadId = 0;
const BOOT: ThreadId = 1;

/// Turns the code running now into thread 1, "boot", and creates thread
/// 0, the idle thread, which runs whenever nothing else is ready.
pub fn init() {
    let stack = mm::allocate_stack().expect("no stack for the idle thread");
    // SAFETY: a freshly mapped stack, nobody else's.
    let rsp = unsafe { context::initial_stack(stack.top()) };
    let idle = Thread::new("idle", rsp, Some(stack), None, Some(Box::new(idle_loop)), 0);
    let boot = Thread::new("boot", 0, None, None, None, 0);
    HOT[0].active_root.store(mm::kernel_root(), Ordering::Relaxed);
    let policy = Scheduler::with_running_handles(IDLE, idle.handle(), BOOT, boot.handle());
    HOT[0].current.store(boot.handle(), Ordering::Relaxed);

    let mut table = BTreeMap::new();
    table.insert(IDLE, idle);
    table.insert(BOOT, boot);
    *THREADS.lock() = Some(Threads { table, next_id: 2 });
    POLICY.store(Box::into_raw(Box::new(policy)), Ordering::Release);
}

/// The idle thread: sleeps until an interrupt. If the interrupt makes a
/// thread ready, the switch happens on the way out of the interrupt.
///
/// While it has the CPU it also empties the debug log's queue: writing
/// to the serial line is slow, and this is time nobody else wants. An
/// interrupt that makes a thread ready ends it at once, as above - the
/// queue is emptied a few bytes at a time, with interrupts on between.
///
/// Before it halts it looks once more for a request to choose - one a
/// CPU that went idle because another's queue was busy made itself
/// (sched.rs, `choose`), or an offer whose interrupt it collected
/// itself - with interrupts masked until the halt: `idle_round` says
/// why (K?-cpu2-idle).
fn idle_loop() {
    loop {
        // Taken offline and asked to switch itself off (K256): its
        // queue is empty and its interrupts went elsewhere already.
        // Before the idle round (sched.md F).
        if HOTPLUG.off_wanted(arch::cpu()) {
            power_off_here();
            continue;
        }
        policy().idle_round(arch::cpu(), &mut IdleHere::default());
    }
}

/// The idle loop's mechanism, on this CPU (`Scheduler::idle_round`). On
/// x86 with an idle-state table from the power service (K157,
/// `kernel64::idle`), it sleeps in the deepest state that pays for itself
/// before the CPU's timer is due (idle-loop-1); otherwise, and always on
/// AArch64, it halts as before (`sti; hlt`, `wfi`).
#[derive(Default)]
struct IdleHere {
    /// The table, read in this round's `arm`: None if there is none, if
    /// a writer was at it (`try_read`), or not on x86.
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    table: Option<([kernel64::idle::Entry; abi::idle::ENTRIES_MAX], usize)>,
    /// The watched word's address, once `arm` watched it (mwait-poll-1):
    /// watched again just before the sleep, after this CPU's own stores.
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    watch: usize,
    /// When this idle began, in ns, where idle CPUs poll before halting
    /// (k252-wake-1): for the next window's size, once the idle is over
    /// (`learn`). 0: not polling, or learnt from already.
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    idle_start: u64,
}

/// Whether idle CPUs poll before halting (K252, k252-wake-1): decided
/// once at boot (`decide_halt_poll`, `kernel64::idle::halt_poll_wanted`).
static HALT_POLL: AtomicBool = AtomicBool::new(false);
/// `idlepoll=` on the command line: 0 not given, 1 on, 2 off.
static HALT_POLL_ASKED: AtomicU8 = AtomicU8::new(0);
/// Each CPU's poll window, in ns (`kernel64::idle::next_poll_limit`):
/// only its own CPU reads and writes it.
static POLL_LIMIT_NS: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

/// `idlepoll=on` (true) or `idlepoll=off` (false) on the kernel's
/// command line (k252-wake-1): read before `decide_halt_poll`.
pub fn ask_for_halt_poll(on: bool) {
    HALT_POLL_ASKED.store(if on { 1 } else { 2 }, Ordering::Relaxed);
}

/// The longest poll before a halt, in ns (`kernel64::idle::POLL_MAX_NS`
/// unless `idlepoll=US` gave another, wake-fast-1).
static POLL_CAP_NS: AtomicU64 = AtomicU64::new(kernel64::idle::POLL_MAX_NS);

/// `idlepoll=US` on the kernel's command line (wake-fast-1): polling on,
/// each poll at most `us` microseconds, at most 1000 (0: off).
pub fn ask_for_halt_poll_capped(us: u64) {
    if us == 0 {
        ask_for_halt_poll(false);
        return;
    }
    // At most 1 ms: a longer poll per idle is a busy CPU, not a wait.
    POLL_CAP_NS.store(us.min(1000) * 1000, Ordering::Relaxed);
    ask_for_halt_poll(true);
}

/// Whether the power profile lets idle CPUs poll (wake-fast-1): not
/// under the saver, nor on battery - a poll spends power to save
/// microseconds (`energies.rs`, at every change of either).
static POLL_POWER_OK: AtomicBool = AtomicBool::new(true);

/// Said by `energies.rs` whenever the profile in force or the power
/// source changes.
pub fn set_poll_power(allowed: bool) {
    POLL_POWER_OK.store(allowed, Ordering::Relaxed);
}

/// Whether idle CPUs poll before halting (K252, k252-wake-1), decided
/// once on the boot CPU before the others idle, and said in the log.
/// x86 only: AArch64's, RISC-V's and LoongArch's idle loops halt as
/// before (`poll_window_ns` gives them no window).
pub fn decide_halt_poll() {
    #[cfg(target_arch = "x86_64")]
    {
        let (kvm, dedicated) = arch::under_kvm();
        let asked = match HALT_POLL_ASKED.load(Ordering::Relaxed) {
            1 => Some(true),
            2 => Some(false),
            _ => None,
        };
        let on = kernel64::idle::halt_poll_wanted(asked, kvm, dedicated);
        HALT_POLL.store(on, Ordering::Relaxed);
        let why = match (asked, dedicated) {
            (Some(true), _) => "idlepoll=on",
            (Some(false), _) => "idlepoll=off",
            (None, true) => "KVM says each vCPU has a CPU of its own",
            (None, false) => "KVM shares the host's CPUs; idlepoll=on to poll",
        };
        if on {
            kprintln!(
                "[sched] idle CPUs poll up to {} us before halting ({why}): one woken in the poll needs no interrupt (K252)",
                POLL_CAP_NS.load(Ordering::Relaxed) / 1000
            );
        } else if kvm || asked.is_some() {
            kprintln!("[sched] idle CPUs halt without polling ({why})");
        }
    }
}

impl kernel64::sched::IdleCpu for IdleHere {
    fn write_queued(&mut self) -> bool {
        crate::console::write_queued()
    }
    /// A frame zeroed for the next page fault on this CPU (spawn-6).
    fn work_ahead(&mut self) -> bool {
        crate::mm::zero_one_ahead()
    }
    fn disable_interrupts(&mut self) {
        arch::disable_interrupts();
    }
    fn enable_interrupts(&mut self) {
        arch::enable_interrupts();
    }
    fn stop_ticks(&mut self) {
        stop_ticks_while_idle();
    }
    /// Reads the table once, never waiting for a writer: with
    /// interrupts masked, a spin on a writer preempted half way could
    /// last until it ran again (`Published::try_read`). If it has an
    /// mwait state, watches `reschedule`.
    #[cfg(target_arch = "x86_64")]
    fn arm(&mut self, watch: &AtomicBool) {
        self.table = kernel64::idle::TABLE.try_read().filter(|&(_, count)| count > 0);
        if let Some((entries, count)) = &self.table {
            if entries[..*count].iter().any(|e| e.kind == abi::idle::KIND_MWAIT) {
                arch::monitor(watch.as_ptr().cast_const().cast());
                self.watch = watch.as_ptr() as usize;
            }
        }
    }
    /// The sleep, its start and length kept for the next idle's choice
    /// to keep the tick (tick-keep-1, `stop_ticks_while_idle`).
    fn halt(&mut self) {
        let cpu = arch::cpu();
        let start = now_ns();
        IDLE_TIMERS_AT[cpu].store(timer_interrupts_on(cpu), Ordering::Relaxed);
        let halted = self.sleep();
        let slept = now_ns().saturating_sub(start);
        IDLE_LAST_NS[cpu].store(slept, Ordering::Relaxed);
        // Every halt counted (K157, k157-cpu-power-1), with no table too:
        // how often, and for how long - the halt and the interrupt that
        // ends it, timed by this idle's own two clock reads.
        if halted && cpu < MAX_CPUS {
            HALTS[cpu].halts.fetch_add(1, Ordering::Relaxed);
            HALTS[cpu].ns.fetch_add(slept, Ordering::Relaxed);
        }
        #[cfg(target_arch = "x86_64")]
        self.learn();
    }
    fn preempt(&mut self) {
        // The idle is over without a halt (the poll, or the look before
        // the halt, found a request): its length sizes the next window.
        #[cfg(target_arch = "x86_64")]
        self.learn();
        preempt_if_needed();
    }
    /// The window, and the idle's start noted - even with no window, so
    /// that a short idle can grow one (k252-wake-1).
    #[cfg(target_arch = "x86_64")]
    fn poll_window_ns(&mut self) -> u64 {
        // One CPU: nobody else can ask it, and a poll could only end in
        // an interrupt it would have taken as fast halted.
        if !HALT_POLL.load(Ordering::Relaxed) || policy().cpu_count() < 2 {
            return 0;
        }
        // Not on battery nor under the saver profile: the window is
        // still learnt (below), so that polling resumes sized when the
        // power allows it again.
        if !POLL_POWER_OK.load(Ordering::Relaxed) {
            self.idle_start = now_ns();
            return 0;
        }
        self.idle_start = now_ns();
        POLL_LIMIT_NS[arch::cpu()].load(Ordering::Relaxed)
    }
    /// `pause` between looks: kinder to a hyper-thread beside it, and
    /// under KVM a long run of them may let the host run another vCPU
    /// (pause-loop exiting) - which is what a vCPU with nothing to do
    /// should allow. The clock read is the TSC's (kvmclock: no exit).
    #[cfg(target_arch = "x86_64")]
    fn spin(&mut self, window_ns: u64, done: &dyn Fn() -> bool) {
        let end = self.idle_start.saturating_add(window_ns);
        while !done() && now_ns() < end {
            core::hint::spin_loop();
        }
    }
}

impl IdleHere {
    /// The idle is over: its length, poll and halt together, sizes this
    /// CPU's next poll window (k252-wake-1, Linux's haltpoll rule).
    #[cfg(target_arch = "x86_64")]
    fn learn(&mut self) {
        if self.idle_start == 0 {
            return;
        }
        let idle = now_ns().saturating_sub(self.idle_start);
        self.idle_start = 0;
        let limit = &POLL_LIMIT_NS[arch::cpu()];
        limit.store(kernel64::idle::next_poll_limit_capped(limit.load(Ordering::Relaxed), idle, POLL_CAP_NS.load(Ordering::Relaxed)), Ordering::Relaxed);
    }

    /// The sleep itself: the deepest state that pays (idle-loop-1), or a
    /// halt - true for a halt (k157-cpu-power-1's counters).
    fn sleep(&mut self) -> bool {
        #[cfg(target_arch = "x86_64")]
        if let Some((entries, count)) = &self.table {
            let entries = &entries[..*count];
            // Under the policy's limit (K157, k157-cpu-power-1: the
            // cpupower service's; 200 us, idle-loop-1's, by default).
            let chosen = kernel64::idle::choose(entries, arch::time_to_timer_us(), kernel64::cpupower::LIMITS.idle_limit_us());
            if let Some(n) = chosen {
                let cpu = arch::cpu();
                IDLE_ENTERED[cpu][n].fetch_add(1, Ordering::Relaxed);
                if entries[n].kind == abi::idle::KIND_MWAIT {
                    // Said to the scheduler for the length of the sleep
                    // (K157, idle-depth-1): a thread woken meanwhile is
                    // offered to a shallower idle CPU first.
                    policy().set_idle_exit(cpu, entries[n].exit_latency_us);
                    // No interrupt needed to wake it (mwait-poll-1): said
                    // first, the line watched again after this CPU's own
                    // stores (a store to it may end the watch), then one
                    // more look - the order `needing_interrupt` relies on.
                    policy().set_polling(cpu, true);
                    if self.watch != 0 {
                        arch::monitor(self.watch as *const u8);
                    }
                    if !policy().reschedule_pending(cpu) {
                        // Timed with interrupts still masked: the sleep
                        // alone, not the interrupt that ends it.
                        let start = arch::tsc();
                        arch::mwait_masked(entries[n].hint);
                        IDLE_TSC[cpu][n].fetch_add(arch::tsc().wrapping_sub(start), Ordering::Relaxed);
                    }
                    policy().set_polling(cpu, false);
                    policy().set_idle_exit(cpu, 0);
                    return false;
                }
            }
        }
        arch::halt_masked();
        true
    }
}

/// One CPU's halts and the nanoseconds in them (K157,
/// k157-cpu-power-1), on a cache line of its own - as the governor's rows
/// (k252-wake-2): each CPU adds to its own at every idle, and neighbours
/// sharing a line would make each other's idles miss.
#[repr(align(64))]
struct HaltCount {
    halts: AtomicU64,
    ns: AtomicU64,
}

/// Every CPU's - for the cpupower service, through CPU_POWER.
static HALTS: [HaltCount; MAX_CPUS] = [const { HaltCount { halts: AtomicU64::new(0), ns: AtomicU64::new(0) } }; MAX_CPUS];

/// How many times `cpu` halted, and the nanoseconds it spent halted.
pub fn halts_on(cpu: usize) -> (u64, u64) {
    if cpu < MAX_CPUS { (HALTS[cpu].halts.load(Ordering::Relaxed), HALTS[cpu].ns.load(Ordering::Relaxed)) } else { (0, 0) }
}

/// Per CPU, per entry of the idle-state table: how often it was chosen,
/// and the TSC's steps spent in it (mwait states only: a halt's sleep
/// ends inside its interrupt). For the power service and `top`, through
/// ENERGY_INFO, in a later step (idle-loop-1).
#[cfg(target_arch = "x86_64")]
static IDLE_ENTERED: [[AtomicU64; abi::idle::ENTRIES_MAX]; MAX_CPUS] = [const { [const { AtomicU64::new(0) }; abi::idle::ENTRIES_MAX] }; MAX_CPUS];
#[cfg(target_arch = "x86_64")]
static IDLE_TSC: [[AtomicU64; abi::idle::ENTRIES_MAX]; MAX_CPUS] = [const { [const { AtomicU64::new(0) }; abi::idle::ENTRIES_MAX] }; MAX_CPUS];

/// How often `cpu` chose each idle state, and the TSC's steps it spent
/// in each (idle-loop-1); zeros on AArch64, or with no table. Read by
/// ENERGY_INFO's longer reply (idle-stats-1).
pub fn idle_states_on(cpu: usize) -> ([u64; abi::idle::ENTRIES_MAX], [u64; abi::idle::ENTRIES_MAX]) {
    #[cfg(target_arch = "x86_64")]
    if cpu < MAX_CPUS {
        return (
            core::array::from_fn(|n| IDLE_ENTERED[cpu][n].load(Ordering::Relaxed)),
            core::array::from_fn(|n| IDLE_TSC[cpu][n].load(Ordering::Relaxed)),
        );
    }
    let _ = cpu;
    ([0; abi::idle::ENTRIES_MAX], [0; abi::idle::ENTRIES_MAX])
}

/// Where each CPU is in going offline and coming back (K256).
static HOTPLUG: kernel64::hotplug::Cpus = kernel64::hotplug::Cpus::new();

/// The CPUs to interrupt and wait for, of `candidates`: not this one,
/// and none switched off (K256) - one that is off would never answer.
/// For the TLB shootdowns (tlb.rs).
pub fn to_ask(candidates: kernel64::smp::CpuSet, me: usize) -> kernel64::smp::CpuSet {
    HOTPLUG.to_ask(candidates, me)
}

/// The CPUs switched off now (K256): the state dump neither waits for
/// them nor calls them silent (k223-arm-2).
pub fn cpus_off() -> kernel64::smp::CpuSet {
    HOTPLUG.off()
}

/// The CPUs 1 to `others` a suspend or hibernation parks, and how many
/// are switched off (`hotplug::Cpus::to_park`).
pub fn to_park(others: usize) -> Result<(kernel64::smp::CpuSet, usize), kernel64::hotplug::State> {
    HOTPLUG.to_park(others)
}

/// Whether `cpu` still answers interrupts (K256): not switched off.
pub fn answers(cpu: usize) -> bool {
    HOTPLUG.state(cpu) != kernel64::hotplug::State::Off
}

/// This CPU, offline and drained, switches itself off (K256): masked,
/// its timer and its side of the interrupt controller off, said to be
/// off (from then on nobody waits for it), then the firmware's CPU_OFF.
/// That does not return; a CPU switched on again begins at its start
/// (`arch::power_on`), on this stack from the top. If the firmware
/// refuses, all is put back and the CPU idles offline, as on the PC.
fn power_off_here() {
    let cpu = arch::cpu();
    let were_enabled = arch::disable_interrupts();
    // Asked to choose since (brought back meanwhile is refused by the
    // states, but a thread offered in a race is not left behind):
    // nothing may be queued here, or running but its idle thread.
    let policy = policy();
    if !policy.is_offline(cpu) || !policy.is_idle(policy.current(cpu)) {
        // Not to be looked at again and again: it idles offline.
        HOTPLUG.refused(cpu);
        arch::restore_interrupts(were_enabled);
        return;
    }
    arch::cpu_quiet();
    if HOTPLUG.going_off(cpu).is_ok() {
        HOT[cpu].active_root.store(mm::kernel_root(), Ordering::SeqCst);
        let why = arch::power_off();
        HOTPLUG.refused(cpu);
        arch::cpu_unquiet();
        kprintln!("[smp] CPU {cpu}: the firmware would not switch it off ({why:?}): it idles offline (K256)");
    }
    arch::restore_interrupts(were_enabled);
}

/// K72: a CPU with nothing to run stops its 10 ms ticks, and sleeps
/// until an interrupt - a wake-up from another CPU, a device, or its
/// timer set for its own first sleeper. `schedule` starts the ticks
/// again (they count down the slice of whatever runs next).
///
/// Not CPU 0: it keeps the time for everyone (`interrupts::timer_tick`),
/// and its ticks also write programs' queued output.
///
/// Unless its last idle was short and not ended by its timer
/// (tick-keep-1, `kernel64::idle::keep_tick`): then the tick goes on,
/// and the wake-up that ends this idle need not start it again - a write
/// of the timer, under KVM a VM exit of 3-5 us in the wake-up's path.
/// The timer's count is compared here, not when the sleep ended: after
/// an mwait (interrupts masked) its interrupt is taken only later. A
/// tick while the CPU ran between the two idles counts too, and stops
/// the ticks - the old way, so the safe one.
fn stop_ticks_while_idle() {
    let cpu = arch::cpu();
    if cpu == 0 {
        return;
    }
    let timer = timer_interrupts_on(cpu) != IDLE_TIMERS_AT[cpu].load(Ordering::Relaxed);
    if kernel64::idle::keep_tick(IDLE_LAST_NS[cpu].load(Ordering::Relaxed), timer, TICK_NS) {
        KEPT_IDLE[cpu].fetch_add(1, Ordering::Relaxed);
        return;
    }
    let were_enabled = arch::disable_interrupts();
    arch::timer_stop_ticks();
    STOPPED_IDLE[cpu].fetch_add(1, Ordering::Relaxed);
    arm_for_sleepers(policy());
    arch::restore_interrupts(were_enabled);
}

/// Per CPU: how often it stopped its ticks to idle (K72).
static STOPPED_IDLE: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

/// Per CPU: how often it kept its tick to idle (tick-keep-1).
static KEPT_IDLE: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

/// Per CPU, of its last idle (tick-keep-1): how long it slept, in
/// nanoseconds - u64::MAX before the first, so the first stops the
/// ticks as before - and its timer interrupts' count when it began.
/// Only that CPU writes and reads its own, with interrupts masked.
static IDLE_LAST_NS: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(u64::MAX) }; MAX_CPUS];
static IDLE_TIMERS_AT: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

/// Per CPU: its timer interrupts that did something - a tick or a
/// sleeper's time. With K72 an idle CPU (not 0) has next to none.
static TIMER_INTERRUPTS: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

/// How often `cpu` stopped its ticks to idle (K72), and how often it kept
/// them (tick-keep-1).
pub fn ticks_stopped_and_kept(cpu: usize) -> (u64, u64) {
    let read = |counts: &[AtomicU64; MAX_CPUS]| counts.get(cpu).map_or(0, |n| n.load(Ordering::Relaxed));
    (read(&STOPPED_IDLE), read(&KEPT_IDLE))
}

/// Timer interrupts on `cpu` so far (K72's self-test).
pub fn timer_interrupts_on(cpu: usize) -> u64 {
    TIMER_INTERRUPTS.get(cpu).map_or(0, |n| n.load(Ordering::Relaxed))
}

/// Gives the scheduler `count` more CPUs, numbered 1 to `count`: an
/// idle thread for each, already "running" there. Called once by the
/// boot CPU, before those CPUs are let go; each then calls
/// `run_idle`.
pub fn add_cpus(count: usize) {
    let mut guard = THREADS.lock();
    let t = guard.as_mut().expect("threads not initialised");
    for cpu in 1..=count {
        let id = t.next_id;
        t.next_id += 1;
        // Like the boot thread: it runs on the stack the CPU was
        // started on, which nobody frees, and its `rsp` is filled in
        // the first time it is switched away from.
        let idle = Thread::new("idle", 0, None, None, None, 0);
        HOT[cpu].current.store(idle.handle(), Ordering::Relaxed);
        assert_eq!(policy().add_cpu_handle(id, idle.handle()), cpu);
        t.table.insert(id, idle);
    }
}

/// Tells the scheduler which core CPU `cpu` is a hardware thread of
/// (K256), read from the CPU's topology by the architecture's code.
pub fn set_core(cpu: usize, core: usize) {
    policy().set_core(cpu, core);
}

/// The placement policy's hook for power (K257): pack woken threads
/// onto cores already awake, or spread them (the default). Set by
/// `energies::set_profile`: on under the saver profile.
pub fn set_energy_saving(on: bool) {
    policy().set_energy_saving(on);
}

/// Whether two CPUs share a core (hyper-threads, K256).
pub fn cores_shared() -> bool {
    policy().cores_shared()
}

/// Tells the scheduler CPU `cpu`'s NUMA node (K256).
pub fn set_node(cpu: usize, node: usize) {
    policy().set_node(cpu, node);
}

/// Tells the scheduler the nodes nearest NUMA node `node`, nearest
/// first (from ACPI's SLIT, slit-1).
pub fn set_nearer(node: usize, nearer: &[usize]) {
    policy().set_nearer(node, nearer);
}

/// CPU `cpu` is an efficiency core of a hybrid CPU, or not (K255).
pub fn set_efficiency(cpu: usize, efficient: bool) {
    policy().set_efficiency(cpu, efficient);
}

/// CPU `cpu`'s tier: prime, mid or little (K255's third tier). Told
/// by AArch64's start (the device tree's capacities, ACPI's GICC
/// classes); x86 has two kinds only (`set_efficiency`).
#[cfg(target_arch = "aarch64")]
pub fn set_tier(cpu: usize, tier: kernel64::topology::Tier) {
    policy().set_tier(cpu, tier);
}

/// What a started CPU does for the rest of its life: it is its idle
/// thread from here on, and everything else it ever runs it reaches by
/// an interrupt switching away from this loop.
pub fn run_idle() -> ! {
    HOT[arch::cpu()].active_root.store(mm::kernel_root(), Ordering::Relaxed);
    idle_loop();
    unreachable!("the idle loop ended")
}

/// The CPUs whose CR3 holds `root` now.
pub fn cpus_running(root: u64) -> kernel64::smp::CpuSet {
    HOT.iter()
        .enumerate()
        .filter(|(_, hot)| hot.active_root.load(Ordering::SeqCst) == root)
        .fold(kernel64::smp::CpuSet::EMPTY, |mut set, (cpu, _)| {
            set.insert(cpu);
            set
        })
}

/// Counts the time since the last switch or tick to the process of the
/// thread `cpu` is running (if it is a program's), and starts counting
/// again from `now`. Called with the lock held, before the policy changes
/// what `cpu` runs: at a switch it is still the thread that leaves.
///
/// CPU time is the time a thread was on a CPU. A thread that sleeps or
/// waits is on none and is not counted; an idle thread belongs to no
/// process. Counting at each tick too keeps a thread that never leaves
/// its CPU from being counted all at once, much later (journal entry
/// 114). Time in interrupt handlers meanwhile is the CPU's, not the
/// thread's (irq-time-1, `kernel64::irqtime`): left out of its process's
/// time, its fair share's and its budget. The CPU's speed still counts
/// it: the CPU was busy. The fair share and the budget are charged a
/// slice at most per count (churn-hang-1); the process's time is all of
/// it.
fn charge(cpu: usize, now: u64) {
    if let (Some(ran), Some(policy)) = (charged(cpu, now), try_policy()) {
        policy.account(cpu, ran);
    }
}

/// `charge`, all but the fair share's virtual time: the time to give it
/// (None if none), for the caller to - `schedule_as` hands it to the
/// policy's choice, which counts it under the CPU's lock it takes to
/// choose anyway (K254, sched-34). `account` took that lock on its own
/// just before: two lock round trips on every switch, one now.
fn charged(cpu: usize, now: u64) -> Option<u64> {
    let since = HOT[cpu].running_since.swap(now, Ordering::Relaxed);
    // Taken even when nothing is charged, so that interrupts taken
    // before a CPU's first count are not charged to its first thread.
    let interrupted = crate::interrupts::IRQ_TIME[cpu].take(now);
    if since == 0 || now <= since {
        return None;
    }
    let busy = now - since;
    let ran = busy - interrupted.min(busy);
    // SAFETY: the running thread's record lives while it runs (rule 4).
    let thread = unsafe { &*here() };
    if let Some(process) = thread.process.as_ref() {
        process.add_cpu(ran);
    }
    // The CPU's load, for its speed (K157): busy time, the idle
    // thread's left out - exact at switches, and with ticks stopped.
    // (Its fair share's virtual time, K99 and K100, is the caller's to
    // give: `account` does not change whether the CPU idles.)
    if try_policy().is_some_and(|policy| !policy.idling(cpu)) {
        kernel64::perf::GOVERNOR.busy(cpu, busy);
    }
    // The budget it runs on (K97) - its client's while it serves one
    // that has one (K98).
    // At most a slice of it (churn-hang-1): more since the last count
    // is a host stop (or interrupts off that long), as for the fair
    // share (`sched::MOST_COUNTED`) - a one-second stop used up a
    // budgeted thread's budget and held it back for a period. Its
    // process's CPU time above is the whole of it, as the clock says.
    if let Some(context) = thread.client.as_ref().or(thread.context.as_ref().map(|(c, _)| c)) {
        context.charge(now, kernel64::sched::charged_at_most(ran));
    }
    Some(ran)
}

/// Chooses `cpu`'s speed (K157's P-states, kernel64::perf::governor):
/// at its tick, and when it leaves its idle thread. Nothing at all
/// unless a window is over or a boost was asked for; nothing without a
/// table (none on AArch64, under HWP or a hypervisor); nothing while
/// power writes one (`try_read` never waits). IA32_PERF_CTL is written
/// only when the entry changes. Interrupts off, on `cpu` itself.
fn choose_speed(cpu: usize, now: u64) {
    use kernel64::perf;
    // A boost the scheduler asked for, judged now: not for a thread
    // that wakes periodically (perf::governor::Recent).
    perf::GOVERNOR.take_asked(cpu, now, &perf::governor::RECENT);
    if !perf::GOVERNOR.due(cpu, now) {
        return;
    }
    // The version before the table: a table published in between is
    // seen as new at the next look, never an old one as new.
    let version = perf::TABLE.version();
    // The limit (_PPC) lowered under the speed cap (energy-cap-1:
    // passive cooling, the firmware's throttling limit) - read afresh
    // each window, so a new cap holds within one.
    // And the policy's limits for this CPU (K157, k157-cpu-power-1): its
    // ceiling with the cap; its floor cuts the table's slow end, never
    // above the capped limit (cpupower::floor_count).
    let speed = kernel64::cpupower::LIMITS.speed(cpu);
    let cap = crate::energies::cap().min(u32::from(speed.max));
    let table = perf::TABLE.try_read().map(|(entries, count, limit)| {
        let all = &entries[..count.min(entries.len())];
        let limit = perf::capped(all, limit, cap);
        (entries, kernel64::cpupower::floor_count(all, limit, u32::from(speed.min)), limit, version)
    });
    let policy = perf::Policy::from_profile(crate::energies::profile());
    match perf::GOVERNOR.decide(cpu, now, table, policy) {
        Some(perf::Change::To { index, control }) => {
            arch::energy::set_perf_ctl(control);
            perf::RESIDENCY.switched(cpu, index, now);
        }
        Some(perf::Change::Stop) => perf::RESIDENCY.switched(cpu, perf::NONE, now),
        None => {}
    }
}

/// K97: the running thread's context, if its budget is spent: it waits
/// for the period that refills it, here - on its way back to user mode,
/// where it holds nothing (`signals::on_return`, the end of a system
/// call). A thread found spent at a tick runs on until it gets here,
/// within the tick; that time is owed, and waited out too
/// (`policy::Budget`). A kill or a signal ends the wait; it is taken up
/// again on the next way back.
pub fn throttle_if_spent() {
    let were_enabled = arch::disable_interrupts();
    // SAFETY: as in `set_pointer`.
    let until = unsafe { (*here()).context.as_ref() }.and_then(|(context, _)| context.throttled_until(now_ns()));
    arch::restore_interrupts(were_enabled);
    if let Some(until) = until {
        THROTTLES.fetch_add(1, Ordering::Relaxed);
        sleep_until_ns(until);
    }
}

/// How many times a thread waited for its budget (K97): for the tests.
pub static THROTTLES: AtomicU64 = AtomicU64::new(0);

/// K97: the running thread takes `context` on (or, None, leaves the one
/// it has): it runs at the context's priority - whatever its ceiling,
/// since whoever made the context could give it - and on its budget.
/// Leaving, it gets back the priority it had before.
pub fn bind_context(context: Option<Arc<SchedContext>>) {
    let were_enabled = arch::disable_interrupts();
    // What it ran so far is charged to the context it ran on, before it
    // takes another (as `set_client`).
    charge(arch::cpu(), crate::clock::monotonic());
    // SAFETY: as in `set_pointer`.
    let thread = unsafe { &mut *here() };
    let id = current();
    let before = thread.context.as_ref().map(|(_, before)| *before);
    let own = before.or_else(|| with(|policy, _| policy.priority(id))).unwrap_or(kernel64::sched::DEFAULT);
    let (old, priority) = match context {
        Some(context) => {
            let priority = context.priority;
            (core::mem::replace(&mut thread.context, Some((context, own))), priority)
        }
        None => (thread.context.take(), own),
    };
    arch::restore_interrupts(were_enabled);
    drop(old); // its last reference, perhaps: freed with interrupts on
    set_priority(id, i64::from(priority));
}

/// The running thread's context, for a call it makes to carry (K98).
pub fn current_context() -> Option<Arc<SchedContext>> {
    let were_enabled = arch::disable_interrupts();
    // SAFETY: as in `set_pointer`.
    let context = unsafe { (*here()).context.as_ref() }.map(|(context, _)| Arc::clone(context));
    arch::restore_interrupts(were_enabled);
    context
}

/// The CPU time the current process has used: what its threads were
/// counted up to their last switch or tick, and the calling thread's time
/// since its own (clock::PROCESS_CPU). Another of its threads running on
/// another CPU right now is counted up to its last tick, 10 ms at most.
pub fn process_cpu_ns() -> Option<u64> {
    let were_enabled = arch::disable_interrupts();
    let cpu = arch::cpu();
    let now = crate::clock::monotonic();
    // SAFETY: as in `charge`.
    let answer = unsafe { (*here()).process.as_ref() }.map(|process| {
        let since = HOT[cpu].running_since.load(Ordering::Relaxed);
        let running = if since != 0 && now > since { now - since } else { 0 };
        // What the next charge leaves out (irq-time-1): the answer
        // never goes back when it comes.
        let interrupted = crate::interrupts::IRQ_TIME[cpu].pending(now);
        process.cpu_ns() + running - interrupted.min(running)
    });
    arch::restore_interrupts(were_enabled);
    answer
}


const RELEASE_NOW: u8 = 1;
const RELEASE_HELD: u8 = 2;
/// The choice for the sync wake-up kept on `cpu` (`kernel64::synchold`):
/// its kind from `HOT`'s hint, a pipe's if `sync_stream` names a writer.
/// Interrupts are off.
fn hold_step(cpu: usize, at: kernel64::synchold::At) -> kernel64::synchold::Step {
    use kernel64::synchold::{step, Kind, Step};
    let kind = match HOT[cpu].sync_woken.load(Ordering::Relaxed) {
        0 => return Step::Keep,
        RELEASE_HELD => Kind::Held,
        _ => Kind::Now,
    };
    let stream = kernel64::synchold::writer_runs(HOT[cpu].sync_stream.load(Ordering::Relaxed), HOT[cpu].current.load(Ordering::Relaxed));
    // The clock read only for a held one: none at most system calls' ends.
    let (since, now) = if kind == Kind::Held { (HOT[cpu].sync_held_since.load(Ordering::Relaxed), now_ns()) } else { (0, 0) };
    // `now` is 0 for a call's request (Kind::Now), and `quick` may then
    // read true: `step` asks it only of a held one.
    // SAFETY: the running thread's own record, interrupts off.
    let quick = kernel64::synchold::still_quick(unsafe { (*here()).stream_quick_at }, now);
    step(kind, stream, quick, since, now, at)
}

/// The running thread is about to wait (`announce`): if it made the pipe
/// hold this CPU keeps, and that hold is younger than HOLD_NS, it is a
/// writer that waits soon after a write - a ping-pong's - and its holds
/// set no timer for a while (`stream_quick_at`), and its backoff starts
/// over (`stream_level`). Interrupts are off.
fn note_quick_wait(cpu: usize) {
    let me = HOT[cpu].current.load(Ordering::Relaxed);
    let by = HOT[cpu].sync_stream.load(Ordering::Relaxed);
    let held = HOT[cpu].sync_woken.load(Ordering::Relaxed) == RELEASE_HELD;
    // The clock read only when the hold is this thread's.
    if !held || !kernel64::synchold::writer_runs(by, me) {
        return;
    }
    let now = now_ns();
    if kernel64::synchold::quick_after_wait(by, me, held, HOT[cpu].sync_held_since.load(Ordering::Relaxed), now) {
        // SAFETY: the running thread's own record, interrupts off.
        unsafe {
            (*at(me)).stream_quick_at = now;
            // A hit: its backoff's count of misses starts over, so that a
            // ping-pong's rare late round costs it one plain write, never
            // a climb to 255 from misses that are close in time but rare
            // among its writes.
            (*at(me)).stream_level = 0;
        }
    }
}

/// The timer set to interrupt by `at` (ns), if it is set for later: a
/// pipe's hold let go when due (`kernel64::synchold`). Interrupts are off.
fn arm_hold_timer(at: u64) {
    arch::timer_wake_by(crate::clock::counter_at(at));
}

/// The tick's part (K199): a sync wake-up still held on this CPU is
/// released - its waker kept running a whole slice.
fn sync_release_at_tick(policy: &Scheduler, cpu: usize) {
    if HOT[cpu].sync_woken.swap(0, Ordering::Relaxed) != 0 {
        let queued = policy.sync_release(cpu);
        stream_released(cpu, queued, true);
    }
}

/// The most pipe writes a writer's misses turn plain in a row: 2^8 - 1.
/// A writer that goes on working after a write holds its reader to its
/// next system call made 10 us later, or to the tick - up to a slice,
/// another CPU idling - and after such a miss it holds none for a while;
/// one in up to this many writes tries again, so that a writer that turns
/// to reading after all (a ping-pong, a pipeline that settles) gets the
/// hold back. Linux keeps the same kind of count of how a thread's
/// wake-ups go (`wakee_flips`).
const STREAM_LEVEL_MAX: u8 = 8;

/// Misses further apart than this start the count over (`stream_level`
/// 1): a ping-pong's rare miss - a tick or an interrupt between its write
/// and its read - costs it one plain write, not the hold for a while.
const STREAM_MISS_APART_NS: u64 = 100_000_000;

/// A sync wake-up kept on `cpu` was just released, its thread `queued`
/// still (`Scheduler::sync_release`). If it was a pipe's reader, and its
/// writer still runs here - it made the wake-up and went on working, to
/// its next system call 10 us later or to the tick (`timed`) - and the
/// reader still waited: a miss, and the writer backs off (`stream_level`).
/// Not a release made by the next sync wake-up (`release_previous_sync`):
/// a writer that writes again soon is no sign of one that goes on
/// working. A writer no longer running here left the CPU, and the reader
/// had it: its record is not touched (it may be gone). Interrupts are
/// off.
fn stream_released(cpu: usize, queued: bool, timed: bool) {
    let by = HOT[cpu].sync_stream.swap(0, Ordering::Relaxed);
    let me = HOT[cpu].current.load(Ordering::Relaxed);
    if by == 0 || !queued || !timed || by != me {
        return;
    }
    let now = now_ns();
    // SAFETY: the running thread's own record, its CPU's interrupts off
    // (`at`'s rule).
    unsafe {
        let thread = at(me);
        let level = if now.saturating_sub((*thread).stream_missed_at) > STREAM_MISS_APART_NS {
            1
        } else {
            ((*thread).stream_level + 1).min(STREAM_LEVEL_MAX)
        };
        (*thread).stream_level = level;
        (*thread).stream_backoff = ((1u16 << level) - 1) as u8;
        (*thread).stream_missed_at = now;
        // Not a writer that waits soon after all: its holds set the timer.
        (*thread).stream_quick_at = 0;
    }
}

/// Whether a plain send now is a program's, made in its system call: the
/// only sends whose reader is held for the sender (ipc-direct-1,
/// `Placement::Stream`) - the hold's bound is set at the call's end, on
/// the way back to the program (`preempt_if_asked`), which neither a
/// kernel thread nor an interrupt handler passes through. (i686's
/// handlers keep no interrupt clock, so `in_handler` is false there; no
/// handler sends on a channel - the kernel's own sends wake plain,
/// `readable_now` - so nothing depends on it today.)
pub fn sends_from_program() -> bool {
    let were_enabled = arch::disable_interrupts();
    // SAFETY: the running thread's own record, interrupts off.
    let program = !interrupts::in_handler() && unsafe { (*here()).process.is_some() };
    arch::restore_interrupts(were_enabled);
    program
}

/// Whether the running thread's pipe write may hold the reader it wakes
/// on this CPU (ipc-direct-1, `WaitQueue::wake_all_placed`): not while
/// its backoff counts down (`stream_released`); each write that wakes a
/// reader counts one.
fn stream_hold_allowed() -> bool {
    let were_enabled = arch::disable_interrupts();
    // SAFETY: the running thread's own record, interrupts off.
    let allowed = unsafe {
        let thread = here();
        let left = (*thread).stream_backoff;
        (*thread).stream_backoff = left.saturating_sub(1);
        left == 0
    };
    arch::restore_interrupts(were_enabled);
    allowed
}

/// A sync wake-up's release (RELEASE_NOW or RELEASE_HELD) set on `cpu`,
/// as `wake_all_lending` and `wake_all_answering` set theirs.
fn mark_sync(cpu: usize, release: u8) {
    if release == RELEASE_HELD {
        HOT[cpu].sync_held_since.store(now_ns(), Ordering::Relaxed);
    }
    HOT[cpu].sync_woken.store(release, Ordering::Relaxed);
}

/// The sync wake-up made before on `cpu` and not yet released, released
/// now (ipc-direct-1), before another is made: offered to another CPU if
/// its thread still waits in this CPU's queue (`Scheduler::sync_release`),
/// nothing if it has run - most often, as a pipe's reader that took its
/// byte. The policy keeps one sync wake-up a CPU (`sync_woken`), and each
/// new one replaced the last: with sync wake-ups from pipes and ports as
/// well as calls, a thread so replaced was left in this CPU's queue,
/// offered to none of the idle others, until this CPU came to it.
/// Released by the policy's record, not only by `HOT`'s hint, which
/// `preempt_if_asked` clears a moment before its own release. Interrupts
/// are off.
fn release_previous_sync(policy: &Scheduler, cpu: usize) {
    HOT[cpu].sync_woken.store(0, Ordering::Relaxed);
    let queued = policy.sync_release(cpu);
    stream_released(cpu, queued, false);
}

/// A thread held for the running one (K251) and not switched to: queued
/// as its sync wake-up would have queued it, with the same release - so
/// that a waker that does not wait after all, or finds somebody more
/// important ready, leaves things as the plain wake-up and wait did.
/// Interrupts are off.
fn release_held(policy: &Scheduler, cpu: usize, held: &Waker, release: u8) {
    if policy.release_held(held, cpu) {
        mark_sync(cpu, release);
    }
}

/// A request to choose came by interrupt (`interrupts::poked`, with
/// interrupts off): what the choice and the charge read first - this
/// CPU's record in the policy (its lock, its queue, what it publishes),
/// its own line here (`HOT`) and the running thread's record - asked of
/// the cache now, all at once, while the interrupt's end goes on
/// (k252-wake-2). On a busy machine those lines were mostly elsewhere -
/// the waker's CPU wrote the queue, other work went through this CPU's
/// caches since - and the choice waited for each miss in turn.
pub fn prefetch_for_choice() {
    let Some(policy) = try_policy() else { return };
    let cpu = arch::cpu();
    let (record, bytes) = policy.cpu_record(cpu);
    arch::prefetch_range(record, bytes);
    if let Some(hot) = HOT.get(cpu) {
        arch::prefetch((&raw const *hot).cast());
    }
    arch::prefetch_range(here().cast_const().cast(), core::mem::size_of::<Thread>());
}

/// An interrupt entered on this CPU (K252, k252-wake-1): a poll before
/// the halt is over (`Scheduler::end_poll`, which says why). x86's
/// handler calls it first; only x86 polls so.
pub fn end_poll() {
    if let Some(policy) = try_policy() {
        policy.end_poll(arch::cpu());
    }
}

/// Asks the policy something, with interrupts off - its locks are taken
/// by the timer interrupt too - and afterwards tells whoever it asked.
fn with<R>(f: impl FnOnce(&'static Scheduler, usize) -> R) -> R {
    let were_enabled = arch::disable_interrupts();
    let cpu = arch::cpu();
    let policy = policy();
    let result = f(policy, cpu);
    if policy.reschedule_pending(cpu) {
        HOT[cpu].asked.store(true, Ordering::Relaxed);
    }
    tell_idle_cpus(policy, cpu);
    arch::restore_interrupts(were_enabled);
    result
}

/// At the end of a system call: chooses again if the call asked this
/// CPU to (a more important thread made ready here). Only the hint is
/// read unless so; a request it misses - none should - is still taken
/// at the next interrupt, which checks in full (`preempt_if_needed`).
pub fn preempt_if_asked() {
    // A sync wake-up made in this call (K192) whose thread still waits
    // in this CPU's queue: offered on now, as any wake-up's. Before
    // `asked` is read: the offer may ask this CPU itself.
    let were_enabled = arch::disable_interrupts();
    let cpu = arch::cpu();
    let woken = &HOT[cpu].sync_woken;
    // A held one is let go once HOLD_NS have passed (the clock read
    // only then); a pipe's not yet due sets the timer for when it is, so
    // that a writer that now computes in its program holds its reader no
    // longer (`kernel64::synchold`). Interrupts are off from the look to
    // the swap: the timer's interrupt, which may let it go too, cannot
    // come between.
    let release = match hold_step(cpu, kernel64::synchold::At::CallEnd) {
        kernel64::synchold::Step::Keep => false,
        kernel64::synchold::Step::Release => woken.swap(0, Ordering::Relaxed) != 0,
        kernel64::synchold::Step::ArmAt(at) => {
            arm_hold_timer(at);
            false
        }
    };
    arch::restore_interrupts(were_enabled);
    if release {
        with(|policy, cpu| {
            let queued = policy.sync_release(cpu);
            stream_released(cpu, queued, true);
        });
    }
    let were_enabled = arch::disable_interrupts();
    // Read first, and swapped only when set: no locked write at the end
    // of every system call (k252-wake-2). Only this CPU sets it (`with`,
    // interrupts off), so nothing comes between the two.
    let asked = &HOT[arch::cpu()].asked;
    let asked = asked.load(Ordering::Relaxed) && asked.swap(false, Ordering::Relaxed);
    arch::restore_interrupts(were_enabled);
    if asked {
        preempt_if_needed();
    }
}

/// Interrupts the CPUs the policy has asked to choose again: idling ones
/// offered a thread, busy ones running somebody less important. Called
/// after anything that can put a thread in a queue. Several CPUs share
/// the set the policy keeps, so this one may collect a bit another set,
/// even its own: its own is left out - it is not halted, and chooses
/// when it next looks (`Hot::asked`, the end of the interrupt, or the idle
/// loop's last look before it halts, made with interrupts masked for
/// exactly this: `Scheduler::idle_round`, K?-cpu2-idle).
fn tell_idle_cpus(policy: &Scheduler, cpu: usize) {
    let cpus = policy.take_pokes().without(cpu);
    // At nearly every switch nobody is to be poked: nothing more is read
    // then (sched-32 - this was 192-320 cycles of every switch, most of
    // it reading every CPU's hotplug state).
    if cpus.is_empty() {
        return;
    }
    // A CPU switched off is not interrupted (K256): it would not hear.
    let cpus = HOTPLUG.answering(cpus);
    // Those asleep in MWAIT on the asked word woke by the asking
    // (mwait-poll-1): counted as told, not interrupted.
    let (cpus, polled) = policy.needing_interrupt(cpus);
    if polled > 0 {
        crate::interrupts::polled(polled);
    }
    if !cpus.is_empty() {
        // Each CPU interrupted, for `trace -w` (K252).
        cpus.iter().for_each(|other| crate::tracing::point(abi::trace::kind::POKE, other as u64));
        arch::interrupt_controller().send(cpus, arch::irq::CrossCpu::Reschedule);
    }
}

/// Starts `f` on a new kernel thread.
pub fn spawn(name: &'static str, f: impl FnOnce() + Send + 'static) -> ThreadId {
    spawn_in(None, name, f)
}

/// Starts `f` on a new kernel thread whose vector registers are its own:
/// saved and loaded at every switch, and the reset state at its start,
/// as a program thread's. For hardfloat-1's self-test only - the kernel
/// is built soft float, and an ordinary kernel thread's registers are
/// neither saved nor loaded (K254), so it would find whatever the last
/// thread on its CPU left in them, and lose its own at every switch.
pub fn spawn_fp(name: &'static str, f: impl FnOnce() + Send + 'static) -> ThreadId {
    spawn_thread(None, name, 0, true, f).expect("out of kernel stacks")
}

/// Starts `f` on a new thread in `process`'s address space (or the
/// kernel's, for None).
pub fn spawn_in(
    process: Option<Arc<Process>>,
    name: &'static str,
    f: impl FnOnce() + Send + 'static,
) -> ThreadId {
    try_spawn_in(process, name, 0, f).expect("out of kernel stacks")
}

/// `spawn_in`, for a thread a program asked for: None, instead of a
/// panic, when there is no kernel stack for it; and with its thread
/// pointer.
pub fn try_spawn_in(
    process: Option<Arc<Process>>,
    name: &'static str,
    pointer: u64,
    f: impl FnOnce() + Send + 'static,
) -> Option<ThreadId> {
    spawn_thread(process, name, pointer, false, f)
}

/// `try_spawn_in`, and `own_fp` for `spawn_fp`: set here, before the
/// thread is queued, so that its very first arrival loads its reset
/// registers (another CPU may run it at once).
fn spawn_thread(
    process: Option<Arc<Process>>,
    name: &'static str,
    pointer: u64,
    own_fp: bool,
    f: impl FnOnce() + Send + 'static,
) -> Option<ThreadId> {
    let stack = mm::allocate_stack()?;
    // SAFETY: a freshly mapped stack, nobody else's.
    let rsp = unsafe { context::initial_stack(stack.top()) };
    // A program's new thread gets its process's priority and CPUs.
    // And its SCHED_FIFO flag (K253, k45-k253-1): set before it is first
    // queued, so it never runs a slice as SCHED_RR.
    let (priority, fifo, affinity) = process
        .as_ref()
        .map_or((kernel64::sched::DEFAULT, false, kernel64::smp::CpuSet::ALL), |p| (p.sched_priority() as i8, p.sched_fifo(), p.sched_affinity_set()));
    let process_group = process.as_ref().map(|p| p.sched_group());
    // Counted until it is reaped, off every CPU (J57: what an exec's old
    // record waits for before its tables and tag go).
    if let Some(process) = &process {
        process.thread_made();
    }
    let mut thread = Thread::new(name, rsp, Some(stack), process, Some(Box::new(f)), pointer);
    thread.own_fp = own_fp;
    if own_fp && thread.process.is_none() {
        // A kernel thread that uses the vector registers: a block of its
        // own too, as `new` made for a program's (x86_64 keeps them in
        // the record since k254-fpu-1). Before it is queued: its first
        // arrival loads the reset state from it.
        thread.fp = context::FpArea::new(true);
    }
    let handle = thread.handle();
    let id = {
        let mut guard = THREADS.lock();
        let t = guard.as_mut().expect("threads not initialised");
        let id = t.next_id;
        t.next_id += 1;
        t.table.insert(id, thread);
        id
    };
    // In the table first: from here another CPU may run it, and reap it.
    // One of its process's group (K100): the process gets one fair
    // share, however many threads it has.
    let group = process_group;
    with(|policy, cpu| policy.add_on_fifo(id, cpu, priority, fifo, affinity, handle, group));
    Some(id)
}

/// Sets the running thread's thread pointer, in the CPU now and in its
/// record for when it runs again. With the lock held, interrupts are
/// off: the thread cannot be moved to another CPU between the two.
pub fn set_pointer(value: u64) {
    let were_enabled = arch::disable_interrupts();
    // SAFETY: the running thread's own field; only this CPU touches it.
    unsafe { (*here()).pointer = value };
    // SAFETY: only a program reads its thread pointer; the kernel uses
    // neither FS nor TPIDR_EL0.
    unsafe { context::load_thread_pointer(value) };
    arch::restore_interrupts(were_enabled);
}

/// The running thread's thread pointer, as its record has it: for a
/// CPU whose thread pointer is an ordinary register (RISC-V's `tp`),
/// which the kernel puts in a program's first frame rather than load
/// at every switch (arch/riscv64/mod.rs, `enter_user`; LoongArch's `tp`
/// the same, K170).
#[cfg(any(target_arch = "riscv64", target_arch = "riscv32", target_arch = "loongarch64", target_arch = "arm", target_arch = "mips64", target_arch = "sparc64", target_arch = "powerpc64"))]
pub fn pointer() -> u64 {
    let were_enabled = arch::disable_interrupts();
    // SAFETY: the running thread's own field; only this CPU touches it.
    let value = unsafe { (*here()).pointer };
    arch::restore_interrupts(were_enabled);
    value
}

/// SIGNAL_STACK: the running thread's signal stack, `size` bytes from
/// `base` (size 0: none).
pub fn set_signal_stack(base: u64, size: u64) -> Result<u64, abi::Error> {
    if size != 0 {
        if size < abi::SIGNAL_STACK_MIN {
            return Err(abi::Error::InvalidArgument);
        }
        if base.checked_add(size).is_none_or(|end| end > abi::USER_END) {
            return Err(abi::Error::BadAddress);
        }
    }
    let were_enabled = arch::disable_interrupts();
    // SAFETY: as in `set_pointer`.
    unsafe { (*here()).signal_stack = if size == 0 { (0, 0) } else { (base, size) } };
    arch::restore_interrupts(were_enabled);
    Ok(0)
}

/// ROBUST_LIST_SET (K211): the running thread's robust list's head (0:
/// none). The caller has checked it.
pub fn set_robust_list(head: u64) {
    let were_enabled = arch::disable_interrupts();
    // SAFETY: as in `set_pointer`.
    unsafe { (*here()).robust_list = head };
    arch::restore_interrupts(were_enabled);
}

/// The running thread's robust list's head, taken: 0 from then on, so
/// that it is walked once, however the thread ends.
pub fn take_robust_list() -> u64 {
    let were_enabled = arch::disable_interrupts();
    // SAFETY: as in `set_pointer`.
    let head = unsafe { core::mem::take(&mut (*here()).robust_list) };
    arch::restore_interrupts(were_enabled);
    head
}

/// The running thread's signal stack: (base, size), size 0 for none.
/// call::SIGNALS_REFUSE: whether the running thread takes its process's
/// signals (abi says why a thread would not).
pub fn set_refuses_signals(refuse: u64) -> Result<u64, abi::Error> {
    if refuse > 1 {
        return Err(abi::Error::InvalidArgument);
    }
    let were_enabled = arch::disable_interrupts();
    // SAFETY: as in `set_pointer`.
    unsafe { (*here()).refuses_signals = refuse == 1 };
    arch::restore_interrupts(were_enabled);
    Ok(0)
}

/// Marks the running thread as in a signal's entry (`on`: a signal was
/// just delivered to it) or out of it (it made a system call, the
/// library's first once the signal is blocked) - sigqueue-2.
pub fn set_signal_entry(on: bool) {
    let were_enabled = arch::disable_interrupts();
    // SAFETY: as in `set_pointer`.
    unsafe { (*here()).in_signal_entry = on };
    arch::restore_interrupts(were_enabled);
}

/// A thread's system call frame (K262): its address, and the function
/// that reads a `signal::Context` from it (the CPU's frame type's
/// `UserFrame::context`).
pub type CallFrame = (usize, unsafe fn(usize) -> abi::signal::Context);

/// The running thread is in a system call whose frame is `frame`, or
/// (None) no longer (debug::call_begins, call_ends).
#[cfg(not(target_arch = "x86_64"))]
pub fn set_call_frame(frame: Option<CallFrame>) {
    let were_enabled = arch::disable_interrupts();
    // SAFETY: as in `set_pointer`.
    unsafe { (*here()).call = frame };
    arch::restore_interrupts(were_enabled);
}

/// `set_call_frame` with interrupts off already (x86-64's way into and
/// out of a system call, spawn-fast-1): no disable and restore of its
/// own - about 20 of the CPU's cycles each way.
/// The caller's word that interrupts are off: on another CPU's thread
/// meanwhile (a switch), `here` would be that thread.
#[cfg(target_arch = "x86_64")]
pub fn set_call_frame_off(frame: Option<CallFrame>) {
    // SAFETY: as in `set_pointer`; interrupts are off.
    unsafe { (*here()).call = frame };
}

/// The running thread's system call frame, if it is in a call.
pub fn call_frame() -> Option<CallFrame> {
    let were_enabled = arch::disable_interrupts();
    // SAFETY: as in `set_pointer`.
    let frame = unsafe { (*here()).call };
    arch::restore_interrupts(were_enabled);
    frame
}

/// Whether the running thread is in a signal's entry (`set_signal_entry`).
pub fn in_signal_entry() -> bool {
    let were_enabled = arch::disable_interrupts();
    // SAFETY: as in `set_pointer`.
    let on = unsafe { (*here()).in_signal_entry };
    arch::restore_interrupts(were_enabled);
    on
}

/// SIGNAL_TAKE (sigqueue-1): the held signals the running thread's
/// wait now waits for (`process::signal_waiting` ends the wait when one
/// is pending); 0 when the wait is over.
pub fn set_awaited_signals(set: u64) {
    let were_enabled = arch::disable_interrupts();
    // SAFETY: as in `set_pointer`.
    unsafe { (*here()).awaited_signals = set };
    arch::restore_interrupts(were_enabled);
}

/// The held signals the running thread waits for (`set_awaited_signals`).
pub fn awaited_signals() -> u64 {
    let were_enabled = arch::disable_interrupts();
    // SAFETY: as in `set_pointer`.
    let set = unsafe { (*here()).awaited_signals };
    arch::restore_interrupts(were_enabled);
    set
}

/// Whether the running thread takes its process's signals.
/// Marks the running thread as its process's exec (J57).
pub fn set_execing() {
    let were_enabled = arch::disable_interrupts();
    // SAFETY: as in `set_pointer`.
    unsafe { (*here()).execing = true };
    arch::restore_interrupts(were_enabled);
}

/// Whether the running thread is doing its process's exec (J57).
pub fn execing() -> bool {
    let were_enabled = arch::disable_interrupts();
    // SAFETY: as in `set_pointer`.
    let execing = unsafe { (*here()).execing };
    arch::restore_interrupts(were_enabled);
    execing
}

pub fn takes_signals() -> bool {
    let were_enabled = arch::disable_interrupts();
    // SAFETY: as in `set_pointer`.
    let refuses = unsafe { (*here()).refuses_signals };
    arch::restore_interrupts(were_enabled);
    !refuses
}

pub fn signal_stack() -> (u64, u64) {
    let were_enabled = arch::disable_interrupts();
    // SAFETY: as in `set_pointer`.
    let stack = unsafe { (*here()).signal_stack };
    arch::restore_interrupts(were_enabled);
    stack
}

/// How many of `cpu`'s counts of running were over a slice, and charged
/// a slice (churn-hang-1, `sched::MOST_COUNTED`).
pub fn capped_counts(cpu: usize) -> u64 {
    try_policy().map_or(0, |policy| policy.capped(cpu))
}

/// The thread running on this CPU.
///
/// `arch::cpu()` is asked with interrupts off: a thread can be moved to
/// another CPU whenever it can be interrupted, and "this CPU" asked a
/// moment earlier may no longer be this one.
pub fn current() -> ThreadId {
    with(|policy, cpu| policy.current(cpu))
}

/// A wait of the running thread's ended in a wake-up (or a sleep's
/// time came): counted to its process, for `top`'s share of the power
/// (K247). Interrupts are off (it is called straight after `schedule`).
fn count_wakeup() {
    // SAFETY: as in `charge`: the running thread's record lives while
    // it runs.
    if let Some(process) = unsafe { (*here()).process.as_ref() } {
        process.add_wakeup();
    }
}

/// The running thread's process, borrowed for `f`, with interrupts off
/// (k252-wake-2): no clone of its `Arc`. All the process's threads, on
/// every CPU, share the count a clone adds to and its drop takes from:
/// each system call's end cloned it twice or more, and the next CPU to
/// do so missed that line. For quick looks only - `f` runs with
/// interrupts off - such as a flag on every system call's way out.
pub fn with_current_process<R>(f: impl FnOnce(Option<&Arc<Process>>) -> R) -> R {
    let were_enabled = arch::disable_interrupts();
    // SAFETY: as in `charge`: the running thread's record lives while it
    // runs, and with interrupts off it runs here until `f` is done.
    let result = f(unsafe { (*here()).process.as_ref() });
    arch::restore_interrupts(were_enabled);
    result
}

/// Whether a system call's way back to user mode has work to do on this
/// CPU (spawn-fast-1): a wake-up or a request to choose again made here
/// (`preempt_if_asked`'s two hints), a scheduling context whose budget
/// may be spent (`throttle_if_spent`), or the process asked to stop - a
/// kill, or an exec stopping its other threads (`process::stop_if_killed`).
/// One look at each, as Linux's way back looks at its thread's work
/// flags, where each of those functions took interrupts off and on again
/// for its own: nearly always nothing is asked, and the call then goes
/// back with none of them called (`syscall::dispatch_inner`).
///
/// With interrupts off, kept off by the caller until it is back in user
/// mode: whatever an interrupt asks after this look is then taken on the
/// interrupt's own way back (`signals::on_return`, the timer's
/// `preempt_if_needed`), the moment the program runs again - as for
/// anything asked after those functions' own looks, before.
pub fn way_back_work() -> bool {
    let hot = &HOT[arch::cpu()];
    if hot.sync_woken.load(Ordering::Relaxed) != 0 || hot.asked.load(Ordering::Relaxed) {
        return true;
    }
    // SAFETY: as in `charge`: the running thread's record lives while it
    // runs, and with interrupts off it runs here until this returns.
    let thread = unsafe { &*here() };
    thread.context.is_some() || thread.process.as_ref().is_some_and(|process| process.must_stop())
}

/// Whether a page fault's way back to its program has nothing to do
/// (ipc-fast-2, `signals::on_return_filled`): what `signals::on_return`
/// looks at, each looked at once with interrupts off, as a system call's
/// way back does (`way_back_work`, `quick_call`) - a debugger's wants
/// (`debug::quiet_here`), job control's stop, a scheduling context's
/// budget, a kill or an exec (`way_back_work`), a signal this thread may
/// take. Nearly always nothing: `on_return` asked each of those itself,
/// a process's `Arc` cloned and its debugging's lock taken for some -
/// 100 ns of a 640 ns fault (the ipc-fast-2 journal). Anything asked
/// after this look comes with an interrupt, whose own way back
/// (`on_return`) takes it, as for anything asked after `on_return`'s
/// looks before.
pub fn fault_way_back_quiet() -> bool {
    let were_enabled = arch::disable_interrupts();
    let quiet = crate::debug::quiet_here() && !way_back_work() && {
        // SAFETY: as in `charge`: the running thread's record lives while
        // it runs, and with interrupts off it runs here until this ends.
        let thread = unsafe { &*here() };
        thread.process.as_ref().is_some_and(|process| !process.job_stopped() && (thread.refuses_signals || !process.has_signals_pending()))
    };
    arch::restore_interrupts(were_enabled);
    quiet
}

/// A system call answered on the way in (spawn-fast-1's second round):
/// `number` if it only reads the running thread's own, never waits and
/// never allocates - PROCESS_ID, TICKS - and nothing is waiting for the
/// way back; None otherwise, and the call takes the usual way
/// (`syscall::dispatch`). x86-64's entry asks first, with interrupts
/// still off as SYSCALL left them, and they stay off to user mode.
///
/// What the usual way would have done, and why none of it is needed:
/// - the debugger's frame (K262, `debug::call_begins`): a call that
///   never waits is never found waiting in it;
/// - interrupts let in during the call: there is nothing to preempt; an
///   interrupt that comes meanwhile is taken the moment the program runs
///   again, with that interrupt's own way back (`signals::on_return`);
/// - trace points: only with tracing off (else the usual way);
/// - the way back's work (`way_back_work`, the heap's trim, reclaim) and
///   a signal for this thread: looked at here, and any one of them sends
///   the call the usual way, which does it;
/// - a debugger's step (`debug::stepping`): the usual way too.
/// The one write the usual way makes for every call - a signal's entry
/// is over (`set_signal_entry(false)`) - is made here too.
///
/// Linux keeps no such door (its getpid goes the whole way, in about 40
/// ns on bench-1's machine); TheTaaJ's whole way is longer, and these
/// two are what programs ask most.
pub fn quick_call(number: u64) -> Option<u64> {
    if number != abi::call::PROCESS_ID && number != abi::call::TICKS {
        return None;
    }
    if crate::tracing::on() || crate::debug::stepping() || crate::mm::trim_wanted() || crate::reclaim::due() || way_back_work() {
        return None;
    }
    // SAFETY: as in `charge`: the running thread's record lives while it
    // runs, and with interrupts off it runs here until this returns.
    let thread = unsafe { &mut *here() };
    let process = thread.process.as_ref()?;
    if !thread.refuses_signals && process.has_signals_pending() {
        return None;
    }
    thread.in_signal_entry = false;
    Some(if number == abi::call::PROCESS_ID { process.pid } else { crate::interrupts::ticks() })
}

/// Whether a signal may be waiting for the running thread (spawn-fast-1):
/// it takes signals (SIGNALS_REFUSE) and its process has one pending -
/// `process::take_signal`'s first two looks, at once.
pub fn signal_waiting() -> bool {
    let were_enabled = arch::disable_interrupts();
    // SAFETY: as in `charge`.
    let thread = unsafe { &*here() };
    let waiting = !thread.refuses_signals && thread.process.as_ref().is_some_and(|process| process.has_signals_pending());
    arch::restore_interrupts(were_enabled);
    waiting
}

/// The process the running thread belongs to, if any.
pub fn current_process() -> Option<Arc<Process>> {
    let were_enabled = arch::disable_interrupts();
    // SAFETY: as in `charge`.
    let process = unsafe { (*here()).process.clone() };
    arch::restore_interrupts(were_enabled);
    process
}

/// What `cpu` is doing, for a self-test that found it missing: the
/// thread it runs (by name), its timer interrupts, how often it stopped
/// its ticks to idle (K72) or kept them (tick-keep-1), and whether it has
/// been asked to choose again.
pub fn describe_cpu(cpu: usize) -> alloc::string::String {
    let policy = policy();
    let id = policy.current(cpu);
    let name = {
        let guard = THREADS.lock();
        guard.as_ref().and_then(|t| t.table.get(&id).map(|thread| thread.name)).unwrap_or("?")
    };
    let idle = if policy.is_idle(id) { " (idle)" } else { "" };
    let (stopped, kept) = ticks_stopped_and_kept(cpu);
    alloc::format!(
        "CPU {cpu}: running \"{name}\"{idle}, {} timer interrupts, ticks stopped to idle {stopped} times, kept {kept}, asked to choose again: {}",
        timer_interrupts_on(cpu),
        if policy.reschedule_pending(cpu) { "yes" } else { "no" },
    )
}

/// The names of every thread but the idle threads, in creation order.
pub fn names() -> Vec<&'static str> {
    let policy = policy();
    let guard = THREADS.lock();
    let t = guard.as_ref().expect("threads not initialised");
    t.table.iter().filter(|(&id, _)| !policy.is_idle(id)).map(|(_, thread)| thread.name).collect()
}

/// How many CPUs run threads.
/// Whether `cpu` is idling right now (the wake-up self-test).
pub fn cpu_idling(cpu: usize) -> bool {
    policy().idling(cpu)
}

pub fn cpus() -> usize {
    policy().cpu_count()
}

/// The same, or None before the threads start (the boot's self-tests).
pub fn try_cpus() -> Option<usize> {
    try_policy().map(|policy| policy.cpu_count())
}

/// Gives thread `id` a new priority (journal entry 124). A thread more
/// important than one running somewhere it may use takes that CPU: this
/// one when the call returns (syscall.rs), another by an interrupt.
pub fn set_priority(id: ThreadId, priority: i64) -> bool {
    with(|policy, cpu| policy.set_priority(id, priority as i8, cpu))
}

/// The priority the running thread runs at now - its own, or one lent
/// to it (K65) - for a message it sends to carry. None before the
/// threads start, or on an idle thread.
pub fn running_priority() -> Option<i8> {
    try_policy()?;
    with(|policy, cpu| policy.running_priority(policy.current(cpu)))
}

/// K65: the running thread takes a message sent at `sender`'s priority -
/// lent it if that is more important than its own and any loan it has
/// (sched's `lend_more`). None (a plain send's, the kernel's) changes
/// nothing: a loan for requests still waiting is kept.
pub fn serve_at(sender: Option<i8>, client: Option<Arc<SchedContext>>) {
    if let (Some(sender), Some(_)) = (sender, try_policy()) {
        with(|policy, cpu| policy.lend_more(policy.current(cpu), sender, cpu));
        set_serving(true);
        set_client(client);
    }
}

/// K98: whose budget the running thread's time is charged to while it
/// serves (`Thread::client`).
fn set_client(client: Option<Arc<SchedContext>>) {
    let were_enabled = arch::disable_interrupts();
    // The time run so far is charged now, to whom it was for: the client
    // served until here, or the thread's own context. Charged only at
    // the next tick or switch, as at first, the time since the last tick
    // went to whoever the thread ran for then - after `served`, its own,
    // and the client paid for less than it asked: anything from all to
    // nothing of a 10 ms request, depending on where the ticks fell
    // (threadcheck's "three calls ... in 149 ms", once 30 ms -
    // TheTaaJ test-day-fixes).
    charge(arch::cpu(), crate::clock::monotonic());
    // SAFETY: as in `set_pointer`.
    let old = core::mem::replace(unsafe { &mut (*here()).client }, client);
    arch::restore_interrupts(were_enabled);
    drop(old); // freed with interrupts on
}

/// K199: whether the running thread serves a call (`Thread::serving`).
pub fn answering() -> bool {
    let were_enabled = arch::disable_interrupts();
    // SAFETY: as in `set_pointer`.
    let serving = unsafe { (*here()).serving };
    arch::restore_interrupts(were_enabled);
    serving
}

fn set_serving(serving: bool) {
    let were_enabled = arch::disable_interrupts();
    // SAFETY: as in `set_pointer`.
    unsafe { (*here()).serving = serving };
    arch::restore_interrupts(were_enabled);
}

/// K65: the running thread has no request left to serve: what it served
/// is over, its time its own again. Whether it holds a loan, still to be
/// given back (`give_back`).
pub fn served() -> bool {
    if try_policy().is_none() {
        return false;
    }
    set_serving(false);
    set_client(None);
    with(|policy, cpu| policy.holds_loan(policy.current(cpu)))
}

/// K65: the running thread's loan given back. Only once it is in the
/// queue of who would lend to it again, and with nothing there to serve,
/// looked at under the lock a message is put there under (ipc.rs): from
/// here on it may lose its CPU to anyone more important than its own
/// priority, and only a lender brings it back.
pub fn give_back() {
    with(|policy, cpu| policy.lend(policy.current(cpu), None, cpu));
}

/// Makes `id` SCHED_FIFO or SCHED_RR in the real-time class (K253,
/// k45-k253-1): sched.rs's `set_fifo`.
pub fn set_fifo(id: ThreadId, fifo: bool) -> bool {
    with(|policy, cpu| policy.set_fifo(id, fifo, cpu))
}

/// Whether `id` is SCHED_FIFO; None if it is not a thread here.
pub fn fifo(id: ThreadId) -> Option<bool> {
    with(|policy, _| policy.fifo(id))
}

/// Gives thread `id` the CPUs it may run on; one on a CPU no longer
/// allowed leaves it.
pub fn set_affinity(id: ThreadId, affinity: u64) -> bool {
    with(|policy, cpu| policy.set_affinity(id, affinity, cpu))
}

/// `set_affinity` with a set, which may name CPUs past 64 (K258).
pub fn set_affinity_set(id: ThreadId, affinity: kernel64::smp::CpuSet) -> bool {
    with(|policy, cpu| policy.set_affinity_set(id, affinity, cpu))
}

/// Thread `id`'s CPUs, all of them (K258); None for an idle thread or
/// none.
pub fn affinity_set(id: ThreadId) -> Option<kernel64::smp::CpuSet> {
    with(|policy, _| policy.affinity_set(id))
}

/// The CPUs online now (K256): those threads may be given.
pub fn online_cpus() -> kernel64::smp::CpuSet {
    policy().online()
}

/// Takes `cpu` offline (K256): its threads go to the others, it runs
/// only its idle thread from then on, its interrupts go elsewhere
/// (`arch::cpu_leaving`), and then, where the firmware can, it switches
/// itself off (PSCI's CPU_OFF on AArch64); else it idles. Returns once
/// it is off or idling: which (`State::Off` or `State::Idling`) - or
/// refuses, as `Scheduler::offline` says, or `Busy` while another
/// taking offline or bringing back of it is under way. Waits, so a
/// thread's, not an interrupt handler's.
pub fn cpu_offline(cpu: usize) -> Result<kernel64::hotplug::State, kernel64::sched::Offline> {
    use kernel64::hotplug::State;
    if cpu == 0 {
        return Err(kernel64::sched::Offline::KeepsTime);
    }
    HOTPLUG.begin_offline(cpu).map_err(|_| kernel64::sched::Offline::Busy)?;
    if let Err(why) = with(|policy, me| policy.offline(cpu, me)) {
        HOTPLUG.abort_offline(cpu);
        return Err(why);
    }
    // Called on that very CPU: this thread leaves it now.
    if arch::cpu() == cpu {
        preempt_if_needed();
    }
    // Asked and interrupted (`with`): it idles at its next choice.
    let start = crate::interrupts::ticks();
    while !policy().idling(cpu) && crate::interrupts::ticks() < start + 100 {
        sleep(1);
    }
    arch::cpu_leaving(cpu);
    if !arch::can_power_off(cpu) {
        let _ = HOTPLUG.keep_idling(cpu);
        return Ok(State::Idling);
    }
    let _ = HOTPLUG.ask_power_off(cpu);
    // Woken from its idle wait to look (`idle_loop`).
    arch::interrupt_controller().send(kernel64::smp::CpuSet::one(cpu), arch::irq::CrossCpu::Reschedule);
    let start = crate::interrupts::ticks();
    while HOTPLUG.state(cpu) == State::PoweringOff && crate::interrupts::ticks() < start + 200 {
        sleep(1);
    }
    match HOTPLUG.state(cpu) {
        State::Off => match arch::wait_until_off(cpu) {
            Ok(kernel64::psci::Power::Off) => {}
            other => kprintln!("[smp] CPU {cpu} called CPU_OFF, but the firmware says {other:?} of it (K256)"),
        },
        State::PoweringOff => {
            // It never looked: idling offline, as it was.
            HOTPLUG.refused(cpu);
            kprintln!("[smp] CPU {cpu} did not switch itself off within 200 ticks: it idles offline (K256)");
        }
        _ => {}
    }
    Ok(HOTPLUG.state(cpu))
}

/// Where `cpu` is in going offline and coming back (K256).
pub fn cpu_state(cpu: usize) -> kernel64::hotplug::State {
    HOTPLUG.state(cpu)
}

/// A program's request to take `cpu` offline, checked (CPU_STATE): the
/// CPU's number, or why not.
pub fn check_offline(cpu: u64) -> Result<usize, kernel64::hotplug::Refused> {
    HOTPLUG.check_offline(cpu, cpus(), &policy().online())
}

/// The same, to bring it back.
pub fn check_online(cpu: u64) -> Result<usize, kernel64::hotplug::Refused> {
    HOTPLUG.check_online(cpu, cpus())
}

/// Brings `cpu` back (K256): switched on again if it was off (the whole
/// start of a CPU again, `arch::power_on`), its interrupts home, and
/// threads offered to it. False if it was not offline (or is CPU 0), or
/// could not be started again - then it stays off, and says why.
pub fn cpu_online(cpu: usize) -> bool {
    use kernel64::hotplug::State;
    let Ok(was) = HOTPLUG.begin_online(cpu) else { return false };
    if was == State::Off {
        // Its side of the controller is set up again as it starts, and
        // its lines come home there (`gic::init_here` calls `cpu_back`).
        if let Err(why) = arch::power_on(cpu) {
            kprintln!("[smp] CPU {cpu} could not be switched on again: {why:?} (K256)");
            HOTPLUG.end_online(cpu, false);
            return false;
        }
    } else {
        arch::cpu_back(cpu);
    }
    let back = with(|policy, _| policy.bring_online(cpu));
    HOTPLUG.end_online(cpu, true);
    back
}

/// Thread `id`'s priority and CPUs; None for an idle thread or none.
pub fn scheduling(id: ThreadId) -> Option<(i64, u64)> {
    with(|policy, _| Some((policy.priority(id)? as i64, policy.affinity(id)?)))
}

pub fn count() -> usize {
    with(|policy, _| policy.thread_count())
}

/// Gives the CPU to another thread of this one's level or a more
/// important one, if one is ready - this thread again only if none is.
/// (A fair thread does not keep it for an earlier deadline here, as it
/// would at a tick: `Scheduler::pick_next_yielding`.)
pub fn yield_now() {
    // Nothing a choice could change (ipc-direct-1, `yield_keeps_cpu`):
    // nobody waits anywhere and nothing asked this CPU - no lock, no
    // clock, no count; the thread goes on, as Linux's yield with nothing
    // else runnable. Its time is counted at its next tick or switch.
    // Threads that exited are reaped as after any choice (`schedule_as`):
    // the self-tests count frames after a yield, waiting for that.
    let were_enabled = arch::disable_interrupts();
    let keeps = try_policy().is_some_and(|policy| policy.yield_keeps_cpu(arch::cpu()));
    if keeps {
        reap();
    }
    arch::restore_interrupts(were_enabled);
    if keeps {
        return;
    }
    schedule_as(true, None);
}

/// Says that the current thread will leave the CPU into `state` at the
/// next `schedule`. Interrupts must be off, and stay off until then.
fn announce(state: State) {
    with(|policy, cpu| {
        policy.suspend_current(cpu, state);
        note_quick_wait(cpu);
    });
    if let State::Sleeping(until) = state {
        // This CPU's timer, for this sleeper if it is due before the
        // next tick (K24). Interrupts are off: callers announce so.
        arch::timer_wake_by(crate::clock::counter_at(until));
    }
}

/// Nanoseconds in a tick.
const TICK_NS: u64 = 1_000_000_000 / interrupts::HZ;

/// Now, as sleepers' deadlines are kept: nanoseconds since the clock
/// started (K24, journal entry 128) - before it starts, the ticks so far
/// in nanoseconds, which is the same scale.
pub fn now_ns() -> u64 {
    if crate::clock::started() {
        crate::clock::monotonic()
    } else {
        interrupts::ticks() * TICK_NS
    }
}

/// Tick `tick`, as a deadline in nanoseconds: the tick count reaches it
/// exactly when the clock reaches this.
pub fn tick_ns(tick: u64) -> u64 {
    tick.saturating_mul(TICK_NS)
}

/// Sets this CPU's timer for its first sleeper, if that is before the
/// next tick. After a timer interrupt, which set it for the tick.
fn arm_for_sleepers(policy: &Scheduler) {
    if let Some(until) = policy.first_wake_on(arch::cpu()) {
        arch::timer_wake_by(crate::clock::counter_at(until));
    }
}

/// Takes that back: the thread looked, and has nothing to wait for.
fn stay() {
    with(|policy, cpu| policy.resume_current(cpu));
}

/// Sleeps for at least `ticks` timer ticks.
///
/// Less, if the thread's process is killed meanwhile: the kill wakes
/// it. And not at all if it has been killed already. The order is rule
/// 2 at the top of this file: first the thread is marked as sleeping,
/// then the kill flag is read. A kill before the mark is seen here; a
/// kill after it finds a sleeping thread and wakes it. There is no
/// moment in between.
///
/// A caught signal cuts it short as a kill does (see `interrupted`).
/// Returns whether the whole time was slept.
pub fn sleep(ticks: u64) -> bool {
    sleep_until_ns(tick_ns(interrupts::ticks() + ticks))
}

/// Sleeps until the clock reads `until` nanoseconds (`now_ns`), as
/// `sleep` does: cut short by a kill or a caught signal. Returns whether
/// the time came (K24, journal entry 128).
pub fn sleep_until_ns(until: u64) -> bool {
    // A time already gone (K254, with portwait-1): done at once, with no
    // timer set for it - two exits from a KVM guest and an interrupt.
    // The waiting path would have taken a THREAD_INTERRUPT waiting
    // (`interrupted`) and still said the time came: so is it here.
    if now_ns() >= until {
        let _ = interrupted();
        return true;
    }
    // Round again after a wake-up that ends nothing (K262): a debugger's
    // STOP wakes every thread of its process, so that one asleep in a
    // system call records its stop there (`debug::park_in_call`) and
    // sleeps on - the program never sees its sleep cut short by it.
    use kernel64::incall::{after_sleep, AfterSleep};
    loop {
        let were_enabled = arch::disable_interrupts();
        announce(State::Sleeping(until));
        let cut = interrupted();
        let park = !cut && crate::debug::park_due();
        if cut || park {
            stay();
        } else {
            schedule();
            count_wakeup();
        }
        arch::restore_interrupts(were_enabled);
        match after_sleep(cut, park, now_ns() >= until) {
            AfterSleep::Return(whole) => return whole,
            AfterSleep::Park => crate::debug::park_in_call(),
            AfterSleep::Again => {}
        }
    }
}

/// Ends the current thread.
pub fn exit() -> ! {
    arch::disable_interrupts();
    announce(State::Exited);
    // Counted before the switch: the thread that reaps it looks at the
    // table only when this is not 0.
    EXITS.fetch_add(1, Ordering::SeqCst);
    // Nobody is told yet: this thread is still on its stack. The thread
    // that runs next on this CPU reaps it and wakes whoever waits.
    schedule();
    unreachable!("an exited thread was scheduled again");
}

/// Waits until thread `id` is gone: exited, off its CPU, its stack and
/// its process's reference given back.
pub fn join(id: ThreadId) {
    // Kernel threads join; they belong to no process, so nothing cuts
    // their waits short.
    let done = EXITED.wait_while(|| with(|policy, _| policy.state(id).is_some()));
    debug_assert!(done, "join was interrupted");
}

/// Whether the running thread's process has been asked to end.
fn being_killed() -> bool {
    let were_enabled = arch::disable_interrupts();
    // SAFETY: as in `charge`.
    // Or, while its process execs, any thread but the exec's own is to
    // stop (J57) - and the exec's own is not cut short, even by a kill,
    // which the exec carries to the new program.
    let killed = unsafe { !(*here()).execing && (*here()).process.as_ref().is_some_and(|p| p.must_stop()) };
    arch::restore_interrupts(were_enabled);
    killed
}

/// Whether a wait of the running thread's should end now, though what
/// it waits for has not come: its process is being killed, or has a
/// caught signal waiting (process.rs). The call gives up with
/// Interrupted, and on the way back to user mode the process ends, or
/// the signal is delivered.
pub(crate) fn interrupted() -> bool {
    // The thread doing an exec (J57) waits for its process's other
    // threads to go, and nothing cuts that short: a kill or a signal is
    // carried to the new program, and decided there.
    !execing() && (being_killed() || crate::process::signal_waiting() || interrupt_asked())
}

/// Whether the running thread was asked to stop its wait (J59,
/// THREAD_INTERRUPT); if so, taken: it ends this wait only.
fn interrupt_asked() -> bool {
    let were_enabled = arch::disable_interrupts();
    // SAFETY: as in `charge`; read with interrupts off, so this thread
    // stays where it is while its record is used.
    let asked = unsafe { (*here()).process.as_ref() }.is_some_and(|p| p.take_interrupt(current()));
    arch::restore_interrupts(were_enabled);
    asked
}

/// Makes a blocked or sleeping thread ready. By number, so the
/// scheduler looks the thread up in its directory: for a signal or a
/// kill. Wait queues wake by `Waker` instead (K194).
pub fn wake(id: ThreadId) -> bool {
    with(|policy, cpu| policy.wake(id, cpu))
}

/// The running thread's `Waker`, for a wait queue to keep.
fn current_waker() -> Waker {
    with(|policy, cpu| policy.current_waker(cpu))
}

/// Asks the policy for the next thread and switches to it, if it is a
/// different one.
fn schedule() {
    schedule_as(false, None);
}

/// `schedule`, for a thread that yields (`yielding`) or not; and for one
/// that has a thread held for it (`held`, K251's direct switch: see
/// `wake_and_wait`), with the release its wake-up would have had. True
/// if the held thread was switched to straight; if not, it was queued
/// before the choice, which may still take it.
fn schedule_as(yielding: bool, held: Option<(&Waker, u8)>) -> bool {
    let were_enabled = arch::disable_interrupts();
    // K254: from here to `CHOSEN` is the choosing of the next thread.
    crate::tracing::point(abi::trace::kind::IPC, abi::trace::ipc::SCHEDULING);
    let cpu = arch::cpu();
    // Ticks back on before choosing (K72): the thread chosen needs its
    // slice counted. Nothing if they were not stopped.
    arch::timer_resume_ticks();
    let policy = policy();
    // Count the leaving thread's time before the policy names the next.
    let now = crate::clock::monotonic();
    // Its fair share's time is counted by the choice below, under the
    // lock it takes (K254, sched-34): `ran`, given to the first choice
    // only.
    let ran = charged(cpu, now);
    let was_idling = policy.idling(cpu);
    // Rule 1: marked before `pick_next` may queue it - from that moment
    // another CPU may take it, and must wait until it is saved.
    let leaving = here();
    // SAFETY: the running thread's record, which lives while it runs
    // (rule 4); its fields are this CPU's until `switched` clears the
    // flag set here. The same holds for every `*leaving` below.
    unsafe { (*leaving).leaving.store(true, Ordering::SeqCst) };
    let choose = |policy: &Scheduler, ran: Option<u64>| policy.pick_next_charging(cpu, yielding, ran);
    // A thread held for this one (K251): switched to straight, if that is
    // the choice the policy would make; else queued, as its wake-up would
    // have queued it, before the choice that follows.
    let mut handed = false;
    let mut decision = match held {
        Some((waker, release)) => match policy.hand_over(cpu, waker, ran) {
            Some(decision) => {
                handed = true;
                Some(decision)
            }
            None => {
                release_held(policy, cpu, waker, release);
                choose(policy, ran)
            }
        },
        None => choose(policy, ran),
    };
    // Nothing chosen, yet asked to choose again: the policy passed over a
    // lower-numbered CPU's queue whose lock was busy (sched.rs, "Locks")
    // - or somebody asked meanwhile. Choose again now, with this CPU's
    // lock let go so that the other can finish, rather than keep the
    // thread here a whole slice: kept, a woken thread waited for the one
    // CPU whose queue it was in, 15 ms instead of 1-7 on four CPUs
    // (journal entry 153, bug 6). A few times, then as before.
    for _ in 0..RETRIES {
        if decision.is_some() || !policy.take_reschedule(cpu) {
            break;
        }
        decision = choose(policy, None);
    }
    // The thread that gives way here may be one an idling CPU can run.
    tell_idle_cpus(policy, cpu);
    match decision {
        // SAFETY: as above; it stays, so it is still this CPU's.
        None => unsafe { (*leaving).leaving.store(false, Ordering::Release) },
        Some((Switch { to: arriving, .. }, from, to)) => {
            debug_assert_eq!(from, leaving as usize);
            // Out of idle: the speed for the work (K157) - the boost
            // for an interactive thread, or the window that ran out
            // while the CPU slept without ticks.
            if was_idling {
                choose_speed(cpu, now);
            }
            // A program may change its own thread pointer on AArch64
            // (TPIDR_EL0 is writable at EL0): what it holds now is the
            // leaving thread's. On x86_64 too with FSGSBASE (K252:
            // `wrfsbase`); without it only `set_pointer` changes it, and
            // the record already has it (None).
            if let Some(value) = context::save_thread_pointer() {
                // SAFETY: as above: not yet saved, so still this CPU's.
                unsafe { (*leaving).pointer = value };
            }
            // And its GS base, with FSGSBASE (K252): a program's thread
            // may have set it. A kernel thread has none to keep - and
            // skipping it keeps `load_user_gs`'s record right, as only a
            // program changes the base.
            #[cfg(target_arch = "x86_64")]
            // SAFETY: as above; interrupts are off, the kernel's GS in.
            unsafe {
                if (*leaving).process.is_some() {
                    if let Some(value) = context::save_user_gs() {
                        (*leaving).user_gs = value;
                    }
                }
            }
            // Its FP registers, where the CPU keeps them in the record
            // (RISC-V; x86_64 since k254-fpu-1, by XSAVEOPT where it can:
            // only the parts changed since `fp_enter` loaded them).
            // SAFETY: as above: not yet saved, so still this CPU's.
            context::fp_leave(unsafe { &mut (*leaving).fp });
            // SAFETY: as above; only an address is taken here, written
            // by the switch before `switched` clears the flag.
            let save = unsafe { &raw mut (*leaving).rsp };
            let next = at(to);
            // The arriving thread's record asked for now (k252-wake-2):
            // it was last touched on the CPU where it waited, and the
            // reads below each waited for it in turn.
            arch::prefetch_range(next.cast_const().cast(), core::mem::size_of::<Thread>());
            // Rule 1: its last CPU may still be saving it. That CPU holds
            // no lock while it does, and waits for nobody who waits for
            // this one: it took its own next thread from a queue before
            // this one could have been queued.
            // SAFETY: the policy gave this CPU the thread; its record
            // lives (rule 4: it has not exited). Only its atomic flag is
            // read until the flag says its last CPU is done with it.
            while unsafe { (*next).leaving.load(Ordering::Acquire) } {
                core::hint::spin_loop();
            }
            // SAFETY: its last CPU is done with it (Acquire above), and
            // no other CPU touches it while it is this CPU's to run.
            let next = unsafe { &*next };
            // What the switch and its way back to the program read of its
            // process (k252-wake-2): asked for here, in by the time the
            // switch below and the end of its system call read them.
            if let Some(process) = &next.process {
                process.prefetch_for_switch();
            }
            // Its FP registers back (or none readable), kernel threads too.
            context::fp_enter(&next.fp);
            if next.process.is_some() {
                // SAFETY: as in `set_pointer`. Kernel threads leave it
                // as it is: it is only read in user mode.
                unsafe { context::load_thread_pointer(next.pointer) };
                // SAFETY: as above; interrupts off, the kernel's GS in.
                #[cfg(target_arch = "x86_64")]
                unsafe {
                    context::load_user_gs(next.user_gs)
                };
            }
            let load = next.rsp;
            // And its stack (k252-wake-2): the frame the switch pops - on
            // x86 the vector registers' block, up to a few KiB - and the
            // frames above it, which its way back to the program goes
            // through. Asked for before the address space and the rest
            // are changed, which gives them time to come in.
            {
                #[cfg(target_arch = "x86_64")]
                let frame = context::switch_frame_bytes();
                #[cfg(not(target_arch = "x86_64"))]
                let frame = 512;
                let used = next.stack_top.map_or(frame, |top| usize::try_from(top.saturating_sub(load)).unwrap_or(frame));
                arch::prefetch_range(load as *const u8, used.min(frame + STACK_PREFETCH));
            }
            // Chosen (K254): from here to `SWITCH` below is the change of
            // address space, the kernel stack and the I/O ports.
            crate::tracing::point(abi::trace::kind::CHOSEN, next.process.as_ref().map_or(0, |p| p.pid));
            // A kernel thread (no process) never runs code that uses the
            // vector registers, so its are neither saved nor loaded: the
            // CPU keeps the last program thread's, saved when it left
            // (arch::SKIP_SAVE). Most often the idle thread: a CPU that
            // idles between two program threads saves and loads one set,
            // not two (K254). Except the self-test's kernel threads that
            // do use them (`spawn_fp`, `keeps_fp`): skipped, a new one
            // found the last thread's registers, not the reset state,
            // and every boot stopped in selftest/fpu.rs (night-b2).
            // SAFETY: as above: the leaving thread is still this CPU's.
            let skip = if unsafe { (*leaving).keeps_fp() } { 0 } else { arch::SKIP_SAVE }
                | if next.keeps_fp() { 0 } else { arch::SKIP_LOAD };
            let root = next.process.as_ref().map_or_else(mm::kernel_root, |p| p.root());
            // The next thread's world: its kernel stack for entries from
            // user mode, and its address space. Both are safe to change
            // here - this code and its stack are in the kernel half,
            // mapped in every address space.
            if let Some(top) = next.stack_top {
                syscall::set_kernel_stack(top);
            }
            // The debug registers: the arriving thread's process's
            // breakpoints and watchpoints, its step - or none (K262).
            crate::debug::switching(next.process.as_ref(), arriving);
            // SeqCst: a CPU removing a mapping from these tables reads
            // this after its removal (tlb.rs); either it sees this CPU
            // here, or this CPU's walk of the tables sees the removal.
            if HOT[cpu].active_root.swap(root, Ordering::SeqCst) != root {
                // A process's tables load with its tag (K71), forgetting
                // nothing unless what this CPU holds under the tag is not
                // this process's now (spaces.rs). The kernel's own load
                // with tag 0.
                match &next.process {
                    Some(p) => {
                        let (tag, forget) = crate::spaces::enter(cpu, p.space());
                        // Another program's guesses dropped (K110).
                        arch::spec::entering(cpu, root);
                        crate::spaces::count_switch(cpu, forget || !mmu::tags_on());
                        // SAFETY: a process's tables share the kernel half.
                        unsafe { mmu::activate_space(root, tag, forget, p.user_root()) };
                    }
                    // SAFETY: the kernel's own tables.
                    None => unsafe { mmu::activate(root) },
                }
                // A different process (or none): its I/O ports. The
                // process is borrowed from the record, not cloned: a
                // clone dropped here could be the last reference, and
                // freeing a process is not something to do mid-switch.
                // A process granted no port (nearly every one) loads the
                // empty bitmap without its lock (k252-wake-2): 0.24 us of
                // a woken thread's way under KVM, mostly the miss on the
                // lock's line, which its other threads' CPUs write.
                match &next.process {
                    Some(p) if p.has_io_ports() => arch::set_io_bitmap(&p.io_ports.lock()),
                    _ => arch::set_io_bitmap(&PortBitmap::NONE),
                }
            }
            // Traced while the leaving thread is still this CPU's: its
            // process is the event's, the arriving one's is the value.
            // (`next` is the record the policy gave this CPU, as above;
            // only its process is read.)
            let arriving = (*next).process.as_ref().map_or(0, |p| p.pid);
            crate::tracing::point(abi::trace::kind::SWITCH, arriving);
            HOT[cpu].current.store(to, Ordering::Relaxed);
            HOT[cpu].previous.store(from, Ordering::Relaxed);
            // SAFETY: interrupts are off; `save` is the leaving thread's,
            // which no other CPU loads until `switched` clears its flag;
            // `load` was saved before its flag was cleared (Acquire above).
            unsafe { context::switch(save, load, skip) };
            // Running again - possibly much later, possibly on another
            // CPU, which has just switched here from some thread.
            switched();
        }
    }
    reap();
    arch::restore_interrupts(were_enabled);
    handed
}

/// How much of an arriving thread's stack above its switch frame is asked
/// for ahead (k252-wake-2): the frames its way back to the program goes
/// through - the wait, the system call, its entry's saved registers.
const STACK_PREFETCH: usize = 1024;

/// How often `schedule` chooses again at once when the policy passed over
/// a busy queue.
const RETRIES: usize = 4;

/// Rule 1's second half, first thing after every switch, on the thread
/// switched to (here, or in `thread_entry` for a new thread): the thread
/// this CPU switched away from is saved now, and may be loaded anywhere.
fn switched() {
    let previous = HOT[arch::cpu()].previous.load(Ordering::Relaxed);
    // SAFETY: the thread switched away from cannot be freed until this
    // clears its flag (rule 4: `reap` waits for it).
    let previous = unsafe { &*at(previous) };
    rule_1_holds(previous);
    previous.leaving.store(false, Ordering::Release);
}

/// Frees the stacks of exited threads, and tells whoever waits for them.
/// A thread cannot free the stack it is running on, so the next thread
/// to run does it - and only once no CPU is on that stack, which the
/// policy checks (`remove`).
fn reap() {
    if EXITS.load(Ordering::SeqCst) == 0 {
        return; // nobody to reap: no lock taken at all
    }
    let policy = policy();
    // Out of the table under its lock - so that of two CPUs reaping at
    // once, one takes each - but forgotten by the policy only after its
    // stack is freed: `join` waits for the policy to forget it, and must
    // then find the stack back. The other order let a joiner count the
    // free frames one stack short (journal entry 153, bug 9). Removable
    // is asked first and `leaving` only then (`Scheduler::reapable`): a
    // running thread's flag is clear as well, and read first it let a
    // stack be freed while its CPU was still switching away from it
    // (aa64-stack-slot-1).
    let dead: Vec<(ThreadId, Box<Thread>)> = {
        let mut guard = THREADS.lock();
        let t = guard.as_mut().expect("threads not initialised");
        let exited: Vec<ThreadId> = t
            .table
            .iter()
            .filter(|(&id, thread)| policy.reapable(id, || thread.leaving.load(Ordering::Acquire)))
            .map(|(&id, _)| id)
            .collect();
        exited.into_iter().filter_map(|id| t.table.remove(&id).map(|thread| (id, thread))).collect()
    };
    if dead.is_empty() {
        return;
    }
    let count = dead.len();
    for (id, mut thread) in dead {
        let process = thread.process.take();
        drop(thread); // outside the lock: freeing stacks takes other locks
        // Off every CPU, its stack gone: its process told (J57).
        if let Some(process) = process {
            crate::process::thread_reaped(process);
        }
        let forgotten = policy.remove(id);
        debug_assert!(forgotten, "thread {id} reaped twice");
    }
    EXITS.fetch_sub(count, Ordering::SeqCst);
    EXITED.wake_all();
}

/// Ticks in which a CPU was found running something other than its
/// idle thread, over all CPUs: the work done, as against the time
/// passed. A sample, not a measurement - a thread that ran for most of
/// a tick and slept just before its end is not counted - but over a
/// second the samples add up to the truth.
static BUSY_TICKS: AtomicU64 = AtomicU64::new(0);

pub fn busy_ticks() -> u64 {
    BUSY_TICKS.load(Ordering::Relaxed)
}

/// One tick on this CPU: was it working?
fn count_if_busy(policy: &Scheduler) {
    if !policy.is_idle(policy.current(arch::cpu())) {
        BUSY_TICKS.fetch_add(1, Ordering::Relaxed);
    }
}

/// Called by the timer interrupt of the CPU that keeps the time, at each
/// tick: sleepers due by now (`now_ns`) are woken, and the slice counted.
pub fn on_tick() {
    if let Some(policy) = try_policy() {
        let cpu = arch::cpu();
        count_if_busy(policy);
        let now = crate::clock::monotonic();
        charge(cpu, now);
        choose_speed(cpu, now);
        policy.tick(now_ns(), cpu);
        sync_release_at_tick(policy, cpu);
        // Sleepers whose time came: this CPU keeps the time for all,
        // but need not run them all.
        tell_idle_cpus(policy, cpu);
        arm_for_sleepers(policy);
    }
}

/// Called by the timer interrupt of every other CPU.
pub fn on_tick_elsewhere() {
    if let Some(policy) = try_policy() {
        let cpu = arch::cpu();
        TIMER_INTERRUPTS[cpu].fetch_add(1, Ordering::Relaxed);
        count_if_busy(policy);
        let now = crate::clock::monotonic();
        charge(cpu, now);
        choose_speed(cpu, now);
        // Any CPU's tick wakes whoever is due (K24): a sleeper's own CPU
        // may be this one, and its timer set for it.
        policy.wake_sleepers(now_ns(), cpu);
        policy.tick_slice(cpu);
        sync_release_at_tick(policy, cpu);
        tell_idle_cpus(policy, cpu);
        arm_for_sleepers(policy);
    }
}

/// An early timer interrupt, set for a sleeper due before this CPU's
/// tick (K24): wakes whoever is due, and sets the timer for the next.
///
/// Or set for a pipe's held reader (`kernel64::synchold`): let go if due
/// - offered to another CPU, its writer still computing here - or the
/// timer set again for a hold made since, if not.
pub fn on_timer_early() {
    if let Some(policy) = try_policy() {
        let cpu = arch::cpu();
        TIMER_INTERRUPTS[cpu].fetch_add(1, Ordering::Relaxed);
        policy.wake_sleepers(now_ns(), cpu);
        release_hold_if_due(policy, cpu);
        tell_idle_cpus(policy, cpu);
        arm_for_sleepers(policy);
    }
}

/// An early timer interrupt's part (`on_timer_early`): the sync wake-up
/// kept here, let go if due, its timer set again if a pipe's is not.
/// A hold its writer's wait already took finds its thread run: let go,
/// nothing offered, no miss counted. Interrupts are off.
fn release_hold_if_due(policy: &Scheduler, cpu: usize) {
    match hold_step(cpu, kernel64::synchold::At::Timer) {
        kernel64::synchold::Step::Keep => {}
        kernel64::synchold::Step::Release => {
            if HOT[cpu].sync_woken.swap(0, Ordering::Relaxed) != 0 {
                let queued = policy.sync_release(cpu);
                stream_released(cpu, queued, true);
            }
        }
        kernel64::synchold::Step::ArmAt(at) => arm_hold_timer(at),
    }
}

/// Called at the end of every interrupt: switches if a slice ran out or a
/// wakeup made a thread ready while the CPU idled. Runs on the
/// interrupted thread's stack; the interrupt returns when this thread is
/// scheduled again.
pub fn preempt_if_needed() {
    let were_enabled = arch::disable_interrupts();
    let due = try_policy().is_some_and(|policy| policy.take_reschedule(arch::cpu()));
    arch::restore_interrupts(were_enabled);
    if due {
        schedule();
    }
}

/// Where every new thread starts (from `thread_trampoline`).
pub extern "C" fn thread_entry() -> ! {
    // The `schedule` that switched here has not finished rule 1: the
    // thread it left is saved now.
    switched();
    // A thread may first be switched to from inside an interrupt, with
    // interrupts still off; a running thread has them on.
    reap();
    // SAFETY: as in `set_pointer`.
    let entry = unsafe { (*here()).entry.take() };
    arch::enable_interrupts();
    if let Some(entry) = entry {
        entry();
    }
    exit()
}

/// Threads waiting for something - a key, a message, another thread's
/// exit.
///
/// Each waiter is kept as its `Waker` - the scheduler's record of it -
/// not its number, so that `wake_all` needs no look-up in the
/// scheduler's directory, a lock every CPU's wake-ups used to share
/// (K194, journal entry 249).
/// Where a wake-up puts the first thread it wakes (ipc-direct-1,
/// `WaitQueue::wake_all_placed`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// Wherever the scheduler puts any wake-up: another CPU if one idles.
    Plain,
    /// On this CPU, which its waker leaves within this system call (a
    /// call's request: the caller waits for the answer).
    WakerWaits,
    /// On this CPU, held a few microseconds for a waker that most likely
    /// waits soon (an answer).
    WakerWaitsSoon,
    /// As WakerWaitsSoon, for the reader of a program's plain send - a
    /// pipe's write (whence the name), a message on a channel: a release
    /// that finds it still waiting is counted against its writer
    /// (`stream_released`), and a writer that goes on working holds it
    /// HOLD_NS at most (`kernel64::synchold`).
    Stream,
}

pub struct WaitQueue {
    waiters: IrqLock<VecDeque<Waker>>,
}

impl WaitQueue {
    pub const fn new() -> WaitQueue {
        WaitQueue { waiters: IrqLock::new(VecDeque::new()) }
    }

    /// Blocks the current thread for as long as `condition` holds.
    ///
    /// A wakeup cannot slip in between the check and the blocking and be
    /// lost - the classic bug of "check, then sleep": the event arrives
    /// after the check, and the sleeper never hears of it. See
    /// `wait_any_until` for how.
    ///
    /// Returns false if the wait was cut short instead (see `wait_any`).
    #[must_use = "a wait can be cut short: check before relying on the condition"]
    pub fn wait_while(&self, condition: impl FnMut() -> bool) -> bool {
        wait_any(&[self], condition)
    }

    fn add(&self, me: &Waker) {
        let mut waiters = self.waiters.lock();
        if !waiters.iter().any(|w| w.id() == me.id()) {
            waiters.push_back(me.clone());
        }
    }

    fn remove(&self, id: ThreadId) {
        self.waiters.lock().retain(|w| w.id() != id);
    }

    /// The running thread in the queue before it waits, and so lent to by
    /// `wake_all_lending` from now on (ipc.rs, K65). The wait that
    /// follows joins too (it is there once) and leaves; `leave` for one
    /// that did not wait after all.
    pub fn join(&self) {
        self.add(&current_waker());
    }

    /// The running thread out of the queue.
    pub fn leave(&self) {
        self.remove(current());
    }

    /// Wakes every waiter; each re-checks its condition.
    ///
    /// Nobody is taken out of the queue here: a waiter leaves by itself
    /// when its wait is over. This used to empty the queue, and with
    /// several CPUs that lost wake-ups. A thread that has joined the
    /// queue but not yet gone to sleep cannot be woken - it is awake -
    /// so a wake-up that came for somebody else's reason only removed
    /// it. It then looked, found its own condition unchanged, slept,
    /// and was in no queue when its own wake-up came. (Several threads
    /// wait in the same queue for different things: every `join` waits
    /// in EXITED, each for another thread.)
    ///
    /// The queue's lock is held while waking, so that a waiter cannot
    /// leave and come back between being read here and being woken.
    /// True if anybody waited (ipc.rs: whether a send's wake-up at the
    /// channel found its reader, before the ports).
    pub fn wake_all(&self) -> bool {
        let waiters = self.waiters.lock();
        if waiters.is_empty() {
            return false;
        }
        with(|policy, cpu| {
            for waker in waiters.iter() {
                policy.wake_by(waker, cpu);
            }
        });
        true
    }

    /// `wake_all`, each waiter first lent `priority` (K65): a call's
    /// request wakes the server that will answer it at the caller's
    /// priority. With priorities strict, a server less important than
    /// whatever keeps the CPUs busy would otherwise never run to take
    /// the request, and could not be lent anything when it took it.
    /// A waiter that finds the message gone - another thread of a pool
    /// took it - gives the loan back when it waits again (ipc.rs).
    pub fn wake_all_lending(&self, priority: Option<i8>) -> bool {
        let Some(priority) = priority else { return self.wake_all() };
        let waiters = self.waiters.lock();
        if waiters.is_empty() {
            return false;
        }
        with(|policy, cpu| {
            release_previous_sync(policy, cpu);
            // The first waiter is woken onto this CPU (K192): the caller
            // waits for the answer next, and this CPU then runs it. The
            // others - a pool's other threads, which will find the
            // message taken - are woken as any.
            for (n, waker) in waiters.iter().enumerate() {
                // By its record: no look-up in the directory (K251).
                policy.lend_more_by(waker, priority, cpu);
                if n == 0 && policy.wake_by_sync(waker, cpu) {
                    HOT[cpu].sync_woken.store(RELEASE_NOW, Ordering::Relaxed);
                } else {
                    policy.wake_by(waker, cpu);
                }
            }
        });
        true
    }

    /// `wake_all` for an answer (K199): sent by a thread serving a call
    /// (`answering`) to whoever waits - most likely its caller, waiting
    /// in `channel_call` for exactly this. The first waiter is woken
    /// onto this CPU, which runs it when the server waits for its next
    /// request; released later if it does not (`RELEASE_HELD`).
    pub fn wake_all_answering(&self) -> bool {
        let waiters = self.waiters.lock();
        if waiters.is_empty() {
            return false;
        }
        with(|policy, cpu| {
            release_previous_sync(policy, cpu);
            for (n, waker) in waiters.iter().enumerate() {
                if n == 0 && policy.wake_by_sync(waker, cpu) {
                    HOT[cpu].sync_held_since.store(now_ns(), Ordering::Relaxed);
                    HOT[cpu].sync_woken.store(RELEASE_HELD, Ordering::Relaxed);
                } else {
                    policy.wake_by(waker, cpu);
                }
            }
        });
        true
    }

    /// `wake_all`, the first waiter woken onto this CPU as `placement`
    /// says (ipc-direct-1), lending nothing:
    /// - `Placement::Plain`: as `wake_all`;
    /// - `Placement::WakerWaits`: released at the end of this system call
    ///   (RELEASE_NOW), as a call's request's server - the waker waits
    ///   for the answer within this call, and this CPU then runs it;
    /// - `Placement::WakerWaitsSoon`: held up to HOLD_NS
    ///   (RELEASE_HELD), as an answer's caller: Linux's sync wake-up of a
    ///   pipe's reader (WF_SYNC), the writer most likely reading next.
    ///
    /// One sync wake-up is kept on a CPU at a time: one made before and
    /// not yet released is released first (`release_previous_sync`), as
    /// every sync wake-up does now.
    ///
    /// True if anybody waited.
    pub fn wake_all_placed(&self, placement: Placement) -> bool {
        let release = match placement {
            Placement::Plain => return self.wake_all(),
            Placement::WakerWaits => RELEASE_NOW,
            Placement::WakerWaitsSoon | Placement::Stream => RELEASE_HELD,
        };
        let waiters = self.waiters.lock();
        if waiters.is_empty() {
            return false;
        }
        // A pipe's second write to the reader already held here for it
        // (write, write, read): kept as it is - released and held again,
        // it would be offered to another CPU in between.
        if placement == Placement::Stream {
            let kept = with(|policy, cpu| {
                // Only the writer that made the hold keeps it: a cheap
                // look first, before the policy's two locks.
                let mine = HOT[cpu].sync_stream.load(Ordering::Relaxed) == HOT[cpu].current.load(Ordering::Relaxed);
                if !mine || !policy.sync_keeps(&waiters[0], cpu) {
                    return false;
                }
                for waker in waiters.iter().skip(1) {
                    policy.wake_by(waker, cpu);
                }
                true
            });
            if kept {
                return true;
            }
        }
        // A pipe's writer in its backoff (`stream_hold_allowed`, counted
        // by writes that find a reader waiting): plain.
        if placement == Placement::Stream && !stream_hold_allowed() {
            with(|policy, cpu| {
                for waker in waiters.iter() {
                    policy.wake_by(waker, cpu);
                }
            });
            return true;
        }
        with(|policy, cpu| {
            release_previous_sync(policy, cpu);
            for (n, waker) in waiters.iter().enumerate() {
                // Lending nothing, the waiter may wait here only behind
                // threads no more important than itself (`sync_fits`): a
                // more important one than the waker is woken plain - it
                // asks for a CPU now, this one or an idle one.
                let strict = placement == Placement::WakerWaits;
                if n == 0 && policy.sync_fits(waker, cpu, strict) && policy.wake_by_sync(waker, cpu) {
                    mark_sync(cpu, release);
                    if placement == Placement::Stream {
                        HOT[cpu].sync_stream.store(HOT[cpu].current.load(Ordering::Relaxed), Ordering::Relaxed);
                    }
                } else {
                    policy.wake_by(waker, cpu);
                }
            }
        });
        true
    }

    /// `wake_all_lending` (lending `lend`) or `wake_all_answering` - the
    /// one `release` says - for a waker about to wait (K251): the first
    /// waiter is held for it (`Scheduler::hold_by`), to be switched to
    /// straight, if it can be; returned then. Interrupts are off, and
    /// stay off until the held thread is switched to or released.
    fn wake_all_holding(&self, lend: Option<i8>, release: u8) -> Option<Waker> {
        let waiters = self.waiters.lock();
        if waiters.is_empty() {
            return None;
        }
        with(|policy, cpu| {
            release_previous_sync(policy, cpu);
            let mut held = None;
            for (n, waker) in waiters.iter().enumerate() {
                // Lent before it is held: it runs at the loan, chosen or
                // switched to (K65).
                if let Some(priority) = lend {
                    policy.lend_more_by(waker, priority, cpu);
                }
                if n > 0 {
                    policy.wake_by(waker, cpu);
                    continue;
                }
                match policy.hold_by(waker, cpu) {
                    Hold::Held => held = Some(waker.clone()),
                    Hold::Woken => mark_sync(cpu, release),
                    Hold::NotWaiting => {}
                }
            }
            held
        })
    }

    fn holds(&self, id: ThreadId) -> bool {
        self.waiters.lock().iter().any(|w| w.id() == id)
    }
}

/// The thread `cpu` runs, in words, for the state dump (K222): its
/// name and number, and its program's. Read with no lock, as
/// `current_for_report`: the thread runs, so it is not freed under us.
/// Written out where it is printed, not into a `String` (k223-arm-2):
/// the dump is the watchdog's report too, made in an NMI on a CPU that
/// may have hung inside the allocator, holding its lock.
pub fn running_on(cpu: usize) -> Option<RunningOn> {
    let policy = try_policy()?;
    let handle = HOT.get(cpu)?.current.load(Ordering::Relaxed);
    if handle == 0 {
        return None;
    }
    let id = policy.current(cpu);
    // SAFETY: as `current_for_report`: the thread `cpu` runs now.
    let thread = unsafe { &*at(handle) };
    Some(RunningOn { id, thread })
}

/// `running_on`'s answer: printed with `{}`, allocating nothing.
pub struct RunningOn {
    id: ThreadId,
    thread: &'static Thread,
}

impl core::fmt::Display for RunningOn {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        let (id, thread) = (self.id, self.thread);
        match &thread.process {
            Some(p) => write!(f, "thread {id} \"{}\" of {} (process {})", thread.name, p.name, p.pid),
            None => write!(f, "thread {id} \"{}\" (the kernel's)", thread.name),
        }
    }
}

/// The running thread's note of what it waits on (cmake-hang-1), set
/// until the guard is dropped. Made by a system call before it waits,
/// with every object the note names held (by an `Arc`) for longer than
/// the guard: declare the guard after them, so that it is dropped first
/// and `Slot::clear` keeps them alive while a dump still reads them.
/// A wait inside a wait keeps the outer note (`Slot::set`).
pub fn note_wait(note: kernel64::waitnote::Note) -> Noted {
    let were_enabled = arch::disable_interrupts();
    let handle = HOT[arch::cpu()].current.load(Ordering::Relaxed);
    arch::restore_interrupts(were_enabled);
    if handle == 0 {
        return Noted(None);
    }
    // SAFETY: read with interrupts off, so the handle was this thread's
    // own (it cannot have moved CPU in between); a thread's record lives
    // until it is reaped, after it has ended - after this guard.
    let thread: &'static Thread = unsafe { &*at(handle) };
    // SAFETY: the running thread's own slot; the caller holds what the
    // note names for longer than the guard (above).
    if unsafe { thread.note.set(note) } { Noted(Some(thread)) } else { Noted(None) }
}

/// `note_wait`'s guard: the note taken back when dropped.
pub struct Noted(Option<&'static Thread>);

impl Drop for Noted {
    fn drop(&mut self) {
        if let Some(thread) = self.0 {
            thread.note.clear();
        }
    }
}

/// Every thread and its state, to the log, for the state dump (K222).
///
/// Nothing allocated and no lock waited for (K223, k223-arm-2's
/// leftover): the dump is also the watchdog's report, made in an NMI
/// (x86) or a pseudo-NMI (AArch64) on a CPU that may have hung inside
/// the allocator or holding the table's lock. The table is read a few
/// threads at a time into a buffer on this stack - its lock only tried,
/// so many times, and let go before printing (printing under it would
/// keep every other CPU from starting or ending a thread for as long as
/// the serial line takes) - then the next few after the last one listed.
/// Each state is the scheduler's `state_for_report`, which only tries
/// its locks too. A program's name is copied up to `NAME` bytes.
///
/// With each thread, what it waits on (cmake-hang-1): its note read
/// under the table's lock, so the record is not freed under the read,
/// and under the note's hazard, so what the note names is not either
/// (kernel64::waitnote) - `crate::ipc::look_wait` only tries locks. The
/// holders of a channel's other end are looked for after the table's
/// lock is let go: by the object's address alone, never reading the
/// object (`crate::ipc::find_holders`). Neither allocates. A batch is 4
/// threads, not the 8 it was before the notes (stack-night-3's merge):
/// a `Described` is some 450 bytes, and this may run on the NMI's
/// 16 KiB stack.
pub fn report_all() {
    const BATCH: usize = 4;
    const NAME: usize = 32;
    struct Line {
        id: ThreadId,
        name: &'static str,
        /// The program's pid and name's first bytes (how many), or none
        /// for the kernel's own threads.
        process: Option<(u64, [u8; NAME], usize)>,
        state: kernel64::sched::Reported,
        /// What it waits on, if it noted a wait (cmake-hang-1).
        note: Option<kernel64::waitnote::Described>,
    }
    let Some(policy) = try_policy() else { return };
    let mut after: Option<ThreadId> = None;
    let mut first = true;
    loop {
        let mut lines: [Option<Line>; BATCH] = core::array::from_fn(|_| None);
        let mut spins = 0u64;
        let guard = loop {
            if let Some(guard) = THREADS.try_lock() {
                break guard;
            }
            if spins > 20_000_000 {
                kprintln!("[dump] threads: the table's lock is held and was not let go - {}", if first { "not listed" } else { "the rest not listed" });
                return;
            }
            core::hint::spin_loop();
            spins += 1;
        };
        let Some(threads) = guard.as_ref() else { return };
        if first {
            kprintln!("[dump] {} threads:", threads.table.len());
            first = false;
        }
        let from = after.map_or(core::ops::Bound::Unbounded, core::ops::Bound::Excluded);
        let mut count = 0;
        for ((&id, t), slot) in threads.table.range((from, core::ops::Bound::Unbounded)).zip(lines.iter_mut()) {
            let process = t.process.as_ref().map(|p| {
                let mut name = [0u8; NAME];
                let length = prefix(&p.name, NAME);
                name[..length].copy_from_slice(&p.name.as_bytes()[..length]);
                (p.pid, name, length)
            });
            *slot = Some(Line { id, name: t.name, process, state: policy.state_for_report(id), note: t.note.read(crate::ipc::look_wait) });
            count += 1;
        }
        drop(guard);
        for line in lines.iter_mut().flatten() {
            let (id, name, state) = (line.id, line.name, line.state);
            match &line.process {
                // Whole characters only (`prefix`), so this is UTF-8.
                Some((pid, program, length)) => {
                    let program = core::str::from_utf8(&program[..*length]).unwrap_or("?");
                    kprintln!("[dump]   thread {id} \"{name}\" of {program} (process {pid}): {state}");
                }
                None => kprintln!("[dump]   thread {id} \"{name}\" (the kernel's): {state}"),
            }
            // A waiting thread's wait, on a line of its own (cmake-hang-1).
            if let Some(note) = line.note.take() {
                kprintln!("[dump]     waits {}", crate::ipc::find_holders(note));
            }
            after = Some(id);
        }
        if count < BATCH {
            return;
        }
    }
}

/// How many of `text`'s first bytes, at most `most`, end on a character's
/// boundary.
fn prefix(text: &str, most: usize) -> usize {
    let mut length = text.len().min(most);
    while !text.is_char_boundary(length) {
        length -= 1;
    }
    length
}

/// The thread running on this CPU, by name and number - for a panic's
/// report. None if the table's lock is held (by this CPU, or by one the
/// panic has stopped) or there is no table yet: a panic must not wait.
pub fn current_for_report() -> Option<(&'static str, ThreadId)> {
    let policy = try_policy()?;
    let cpu = arch::cpu();
    let handle = HOT[cpu].current.load(Ordering::Relaxed);
    if handle == 0 {
        return None;
    }
    // SAFETY: as `here`: the thread this CPU runs, read with no lock - a
    // panic must not wait.
    Some((unsafe { &*at(handle) }.name, policy.current(cpu)))
}

/// Rule 1, checked at every switch: the thread just switched away from
/// was marked as leaving, by the `schedule` that switched away from it -
/// so no other CPU loaded it in the meantime. A `schedule` that forgot
/// to mark it (the mistake rule 1 is about) fails here at the first
/// switch, every boot, instead of two CPUs on one stack once in a long
/// while (journal entry 046 broke the old rule 1 on purpose, and twelve
/// boots passed). One atomic load.
fn rule_1_holds(previous: &Thread) {
    assert!(previous.leaving.load(Ordering::Relaxed), "rule 1 of threads.rs: a thread was switched from without being marked as leaving");
}

/// Rule 3, checked where the harm is done: a wake-up that lands between
/// a waiter joining a queue and saying it waits. No test can make a
/// wake-up land in that gap on purpose - it is two neighbouring steps of
/// `wait_any_until` (journal entry 046 tried) - but what the wake-up
/// leaves behind can be checked: the waiter must still be in the queue,
/// or its own wake-up later finds it in none and it sleeps for ever.
/// Here, as `wait_any_until` does: join the queue, and before saying
/// "I am waiting", be woken. (Waking a thread that is running does
/// nothing else: the policy's `wake` answers false.) For the boot
/// self-test (selftest.rs).
pub fn rule_3_holds() -> bool {
    let queue = WaitQueue::new();
    let me = current();
    queue.add(&current_waker());
    queue.wake_all();
    let held = queue.holds(me);
    queue.remove(me);
    held
}

/// K251's direct switch: wakes whoever waits in `wake` - lent `lend`
/// (K65), as `wake_all_lending` wakes a call's request's server, or as
/// `wake_all_answering` wakes an answer's caller (`answering`, K199) -
/// and then waits in `wait` while `still_empty`, as `wait_while`. The two
/// halves of a call's round trip have this shape: the request's wake-up
/// and the wait for the answer, in channel_call; the answer's wake-up and
/// the wait for the next request, in channel_reply_receive.
///
/// When the first waiter may run on this CPU and nothing as important is
/// ready, this CPU switches straight to it as this thread waits: it is
/// made runnable but queued nowhere (`Scheduler::hold_by`), and given the
/// CPU with the rest of this thread's slice (`Scheduler::hand_over`) - no
/// queueing and taking out again, no look through the queues, one look at
/// the policy for the waiter's waker and its "I am waiting". Anything else
/// - nobody waiting, a waiter that may not run here or has not left its
/// CPU yet, something more important ready, this thread woken or
/// interrupted before it switches, the condition already over - is
/// exactly the wake-up and `wait_while` it replaces: the held thread is
/// queued as the wake-up would have queued it, with the same release of
/// the sync hold (K192, K199, sched-30).
///
/// `between`: what the waker does after the wake-up and before the wait,
/// with interrupts off (ipc.rs: its trace points, and a server's loan
/// given back, K65). A plain wake-up comes first, as before: a server
/// that gave back its loan with its caller still asleep could lose its
/// CPU to anything between the two priorities, and keep its caller
/// waiting with it.
///
/// What it keeps of `wait_while`: rule 2 (here "I am waiting" is said,
/// then the waker put in the queue, then the look - a wake-up between the
/// first two finds the thread marked and unmarks it; the look sees what
/// it was for), and its answer: false if the wait was cut short by a kill
/// or a signal (`interrupted`).
#[must_use = "a wait can be cut short: check before relying on the condition"]
pub fn wake_and_wait(
    wake: &WaitQueue,
    lend: Option<i8>,
    answering: bool,
    wait: &WaitQueue,
    between: impl FnOnce(),
    mut still_empty: impl FnMut() -> bool,
) -> bool {
    // The wake-up `ipc.rs` would have made (`readable_after_send`): a
    // lending one for a call's request, an answering one for an answer,
    // else plain - which holds nobody: only a sync wake-up's thread is
    // meant for this CPU.
    let release = if lend.is_some() {
        RELEASE_NOW
    } else if answering {
        RELEASE_HELD
    } else {
        0
    };
    // Off from the wake-up to the switch: a held thread is in no queue,
    // and must not be left so while this thread is preempted.
    let were_enabled = arch::disable_interrupts();
    let held = if release == 0 {
        wake.wake_all();
        None
    } else {
        wake.wake_all_holding(lend, release)
    };
    between();
    let Some(held) = held else {
        arch::restore_interrupts(were_enabled);
        return wait.wait_while(still_empty);
    };
    // Rule 2 (see above), with one look at the policy.
    let me = with(|policy, cpu| policy.suspend_current_waker(cpu, State::Blocked));
    wait.add(&me);
    let ended = if !still_empty() {
        Some(true)
    } else if interrupted() {
        Some(false)
    } else {
        None
    };
    // A debugger's stop (K262): not here - the held thread released, and
    // the wait below, which records the stop, then waits.
    let park = ended.is_none() && crate::debug::park_due();
    match ended {
        Some(_) => {
            stay();
            with(|policy, cpu| release_held(policy, cpu, &held, release));
        }
        None if park => {
            stay();
            with(|policy, cpu| release_held(policy, cpu, &held, release));
        }
        // If a wake-up came since the look, this returns at once, as in
        // `wait_any_until_ns`, the held thread queued.
        None => {
            schedule_as(false, Some((&held, release)));
            count_wakeup();
        }
    }
    wait.remove(me.id());
    arch::restore_interrupts(were_enabled);
    if let Some(done) = ended {
        return done;
    }
    // Woken: what `wait_any_until_ns` asks after its switch; a wake-up
    // for another reason, a kill or a signal waits as it does.
    !still_empty() || wait.wait_while(still_empty)
}

/// Blocks for as long as `condition` holds, woken by any of `queues` -
/// waiting for whichever of several things happens first.
///
/// The thread joins every queue, sleeps, and on waking leaves the queues
/// that did not fire, so none keeps a stale entry. A wakeup from a queue
/// that has nothing to do with the condition is harmless: every wait
/// here re-checks its condition before it returns.
///
/// What a waker must do, for this to be safe: change whatever the
/// condition reads FIRST, and call `wake_all` after.
///
/// Returns true once the condition no longer holds. Returns false if
/// the thread's process is being killed or has a signal waiting
/// (`interrupted`): the wait is over, though what was waited for has
/// not happened. The caller must then give up and return to the system
/// call's exit, where the process ends or takes the signal - returning
/// normally, so that everything it holds on the way (references to
/// channels, to processes) is released as usual. Ending the thread
/// right here would strand them.
#[must_use = "a wait can be cut short: check before relying on the condition"]
pub fn wait_any(queues: &[&WaitQueue], condition: impl FnMut() -> bool) -> bool {
    wait_any_until(queues, None, condition) == Waited::Done
}

/// How a wait ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Waited {
    /// The condition no longer holds: what was waited for happened.
    Done,
    /// The thread's process is being killed, or has a signal to take.
    Interrupted,
    /// The deadline came first.
    TimedOut,
}

/// `wait_any`, with a limit: gives up once the tick count reaches
/// `deadline`.
///
/// A wait with a deadline is a sleep that can be woken early. The
/// thread goes to sleep until the deadline - the scheduler wakes
/// sleepers when their tick comes - while also sitting in the queues,
/// whose wake-ups work on a sleeping thread as on a blocked one.
/// Whichever comes first, it then looks at the condition and the clock
/// again.
#[must_use = "a wait can be cut short: check before relying on the condition"]
pub fn wait_any_until(queues: &[&WaitQueue], deadline: Option<u64>, condition: impl FnMut() -> bool) -> Waited {
    wait_any_until_ns(queues, deadline.map(tick_ns), condition)
}

/// `wait_any_until`, the deadline in nanoseconds of the clock (`now_ns`)
/// rather than a tick (K24, journal entry 128).
///
/// It first asks whether it need wait at all (K254, with TheJat-WSL's
/// portwait-1; `kernel64::waits`, tested on the host): what is waited for
/// already there, or the deadline gone, it answers at once what the
/// waiting path below would have - not joining the queues, not marked
/// asleep, and no timer set for a time already past (under KVM some
/// 17 us: two exits and an interrupt). The answers keep the waiting
/// path's order: ready first; then, with the deadline gone, interrupted
/// before timed out. With time left, an interruption is the waiting
/// path's to find, as before.
pub fn wait_any_until_ns(queues: &[&WaitQueue], deadline: Option<u64>, mut condition: impl FnMut() -> bool) -> Waited {
    use kernel64::waits::{before_waiting, Before};
    match before_waiting(condition(), deadline, deadline.map_or(0, |_| now_ns()), interrupted) {
        Before::Ready => return Waited::Done,
        Before::Interrupted => return Waited::Interrupted,
        Before::TimedOut => return Waited::TimedOut,
        Before::Wait => {}
    }
    loop {
        // Interrupts off from here to the switch: this thread must not
        // be taken off its CPU by the timer while it is marked as
        // waiting, or it would not be put back.
        let were_enabled = arch::disable_interrupts();

        // Rule 2, in three steps. Where wakers will look for me:
        let me = current();
        let waker = current_waker();
        for queue in queues {
            queue.add(&waker);
        }
        // "I am waiting" - so that a wake-up from now on has an effect:
        announce(deadline.map_or(State::Blocked, State::Sleeping));
        // And only now, look. Whatever happens after this look comes
        // with a wake-up that finds the two steps above already done.
        let ended = if !condition() {
            Some(Waited::Done)
        } else if interrupted() {
            Some(Waited::Interrupted)
        } else if deadline.is_some_and(|deadline| now_ns() >= deadline) {
            Some(Waited::TimedOut)
        } else {
            None
        };
        // A debugger's stop of its process while this thread waits in a
        // system call (K262): not a reason to end the wait - the program
        // must not see its call cut short - but to record the stop here,
        // its registers those the call came in with, and wait on
        // (`debug::park_in_call`). Looked at after "I am waiting", as the
        // rest: STOP sets its flag, then wakes the process's threads.
        let park = ended.is_none() && crate::debug::park_due();

        match ended {
            Some(_) => stay(),
            None if park => stay(),
            // If a wake-up came since the look, this returns at once:
            // the thread is no longer marked, and keeps its CPU.
            None => {
                schedule();
                count_wakeup();
            }
        }
        for queue in queues {
            queue.remove(me);
        }
        arch::restore_interrupts(were_enabled);
        if let Some(how) = ended {
            return how;
        }
        if park {
            // Interrupts as they came: it takes the debug lock and may
            // allocate. Then round again, to wait.
            crate::debug::park_in_call();
            continue;
        }
        // Woken (or the switch found a wake-up already come). Going round
        // again would join the queues, mark this thread waiting, look,
        // find the wait over and unmark it: two trips through the
        // scheduler's lock for nothing - 0.8 us of a woken waiter's 1.25
        // us way back to its program under KVM (K252, return-path-1).
        // First the question asked on the way in. It answers only what
        // the waiting path would (ready; or the deadline gone); anything
        // else - a spurious wake, a kill or a signal with time left - goes
        // round, to be found under rule 2 as before.
        match before_waiting(condition(), deadline, deadline.map_or(0, |_| now_ns()), interrupted) {
            Before::Ready => return Waited::Done,
            Before::Interrupted => return Waited::Interrupted,
            Before::TimedOut => return Waited::TimedOut,
            Before::Wait => {}
        }
    }
}
