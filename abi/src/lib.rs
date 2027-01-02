//! The TheTaaJ system call interface: the contract between the kernel
//! and every user program.
//!
//! One crate, used by both sides, so the numbers cannot drift apart. It
//! holds only constants and plain types - no code that runs.
//!
//! The calling convention (x86_64), close to Linux's so it is familiar:
//!
//!   `syscall` instruction
//!   RAX        system call number
//!   RDI, RSI, RDX, R10, R8, R9   arguments 1-6 (R10, not RCX: the
//!              instruction itself overwrites RCX with the return address)
//!   RAX        result: >= 0 success, < 0 an `Error`, negated
//!   RCX, R11   destroyed (the CPU uses them); everything else preserved
//!
//! This is the native interface, deliberately small. The POSIX layer will
//! sit on top of it, in user space.
//!
//! Capabilities: a process reaches kernel objects only through handles -
//! small numbers naming entries in its own handle table, each with a set
//! of `rights`. A handle is meaningful only to the process holding it;
//! the same number in another process names something else, or nothing.
//! Handles are passed between processes by sending them in messages.
//!
//! A program starts with the handles its parent gave it - its startup
//! handles - and nothing else. They are numbered 1, 2, ... n, in the
//! order the parent listed them, with n in RDI. By convention handle 1
//! is the bootstrap channel, when there is one.

#![no_std]

/// System call numbers.
/// How many ticks - what `call::TICKS` counts, and `call::SLEEP`
/// waits for - make a second. A program needs it to turn ticks into
/// time (the C library's `time` and `gettimeofday`).
pub const TICKS_PER_SECOND: u64 = 100;

/// 64-bit atomics through locks, for RV32 (K175): the libcalls' work,
/// shared by the kernel and the programs.
pub mod atomic64;

/// The system log's ring, shared by the kernel and the log service
/// (TheTaaJ K136).
pub mod log;
/// Tracing's per-CPU rings, shared by the kernel and whoever holds the
/// tracing handle (TheTaaJ K139).
pub mod trace;
/// The debugger's call: its operations and why a process stopped
/// (TheTaaJ K142).
pub mod debug;
/// The kernel's symbol table: its format and lookup, shared by the
/// kernel's backtraces and the profiler (TheTaaJ K140).
pub mod symbols;
/// What the machine is: `machine_info`'s text, its keys, and how to read
/// it (TheTaaJ K227).
pub mod machine;
/// The exec that keeps the pid, as libc does it (TheTaaJ J57): the order
/// of its steps, which keeps the caller whole if any fails.
pub mod exec;
/// The kernel's clock, read by programs without a system call
/// (TheTaaJ spawn-fast-1): the page's words and the rules to write and
/// read them.
pub mod timepage;

pub mod call {
    /// exit(code) - ends the process. Never returns.
    pub const EXIT: u64 = 0;
    /// debug_write(pointer, length) - writes text to the kernel console.
    /// A stand-in until there are real I/O channels. Returns the length.
    pub const DEBUG_WRITE: u64 = 1;
    /// yield() - lets other threads run.
    pub const YIELD: u64 = 2;
    /// sleep(ticks) - sleeps for at least that many timer ticks.
    pub const SLEEP: u64 = 3;
    /// process_id() - this process's id.
    pub const PROCESS_ID: u64 = 4;
    /// ticks() - timer ticks since boot.
    pub const TICKS: u64 = 5;
    /// channel_create(out: *mut [u64; 2]) - a new channel; writes the
    /// handles of its two ends, each with all rights.
    pub const CHANNEL_CREATE: u64 = 6;
    /// channel_send(handle, data, data_length, handles, handle_count) -
    /// queues a message on the other end. Never blocks: a full queue is
    /// `QueueFull`. The handles move with the message - they leave the
    /// sender's table, all of them or (on any error) none.
    pub const CHANNEL_SEND: u64 = 7;
    /// channel_receive(handle, buffer, buffer_length, handles,
    /// handle_capacity) - takes the next message, waiting for one if
    /// needed. Returns `data_length | handle_count << 32`. A message that
    /// does not fit is left queued (`BufferTooSmall`).
    pub const CHANNEL_RECEIVE: u64 = 8;
    /// handle_close(handle).
    pub const HANDLE_CLOSE: u64 = 9;
    /// handle_duplicate(handle, rights) - a second handle to the same
    /// object, with `rights`, which must be a subset of the original's.
    /// Needs DUPLICATE. A swap object's copy without READ - its pager's -
    /// does not keep the object alive (swap-restart-1): the object goes
    /// with the last handle that can read it and its last mapping, and
    /// the pager's calls on it then fail with PeerClosed.
    pub const HANDLE_DUPLICATE: u64 = 10;
    /// interrupt_wait(handle) - waits until the interrupt has fired;
    /// returns how many times it did since the last wait. Needs RECEIVE.
    pub const INTERRUPT_WAIT: u64 = 11;
    /// ioports_enable(handle) - lets this process use the I/O ports the
    /// handle names directly, with `in` and `out`. Any other port is
    /// still a fault.
    pub const IOPORTS_ENABLE: u64 = 12;
    /// process_spawn(launcher, name, name_length, handles, count,
    /// argument) - starts the program `name`. `handles` points to `count` pairs of
    /// u64s, (handle, rights): each handle moves into the child as its
    /// startup handle, with exactly `rights` - a subset of what the
    /// parent held, so a parent can hand on less than it has. Moving
    /// needs TRANSFER on the parent's handle. `argument` reaches the
    /// child's `_start` in RSI (see `startup`). Returns a handle to the
    /// new process, which may be passed on (TRANSFER) - it only lets its
    /// holder wait for the process. All-or-nothing, like a send.
    pub const PROCESS_SPAWN: u64 = 13;
    /// process_wait(handles, count, code) - waits until any of `count`
    /// processes has ended; returns its index in the list and writes its
    /// exit code (an i64) to `code`.
    pub const PROCESS_WAIT: u64 = 14;
    /// memory_create(size) - a new memory object of `size` bytes (rounded
    /// up to whole pages), zeroed. Returns a handle with all rights.
    pub const MEMORY_CREATE: u64 = 15;
    /// memory_map(handle, mode) - maps the whole object into this
    /// process, at an address the kernel chooses; returns it. `mode`
    /// (`memory_map::...`): READ_ONLY, WRITABLE (needs WRITE), or PRIVATE:
    /// writable, each page the object's until this process writes it,
    /// then a copy of its own (K201). Needs READ. Never executable.
    pub const MEMORY_MAP: u64 = 16;
    /// memory_unmap(address) - removes the mapping that starts there.
    pub const MEMORY_UNMAP: u64 = 17;
    /// object_wait(handles, count) - waits until any of the handles is
    /// ready, and returns its index. Ready means: a channel has a message
    /// or its peer closed (a receive would not wait); a process has
    /// ended; an interrupt is pending. Nothing is consumed - the caller
    /// then receives, or reads the exit code, as usual.
    pub const OBJECT_WAIT: u64 = 18;
    /// system_info(system, out) - writes a `SystemInfo` (as u64 words).
    /// Needs a system handle: what is running is not everyone's business.
    /// With `SystemInfo::IRQ_ASK` in the first word of `out`, the longer
    /// reply (each CPU's interrupt time, K282) and the words written.
    pub const SYSTEM_INFO: u64 = 19;
    /// process_list(system, out, capacity) - writes up to `capacity`
    /// `ProcessEntry`s (as u64 words); returns how many processes exist.
    pub const PROCESS_LIST: u64 = 20;
    /// process_spawn_image(launcher, image, request) - starts a program
    /// from an ELF file held in the memory object `image` (which needs
    /// READ, and stays with the caller). `request` points at
    /// SPAWN_REQUEST_WORDS u64s: name pointer, name length, pointer to
    /// (handle, rights) pairs, their count, and the argument - the same
    /// things process_spawn takes, in memory because seven values do not
    /// fit in six registers. Returns a handle to the new process;
    /// NotExecutable if the file is not a valid program.
    pub const PROCESS_SPAWN_IMAGE: u64 = 21;
    /// process_kill(process) - asks for the process to be ended; the
    /// handle needs KILL. It returns at once: the process ends when it
    /// next would run in user mode - right away if it was waiting or
    /// sleeping, which the kill cuts short - with the exit code STOPPED.
    /// Wait for it as for any other. Killing one that has already ended
    /// does nothing.
    pub const PROCESS_KILL: u64 = 22;
    /// memory_size(handle) - the size of a memory object, in bytes. A
    /// service handed someone else's object must know how far it may
    /// go before it maps and touches it.
    pub const MEMORY_SIZE: u64 = 23;
    /// object_wait_until(handles, count, deadline) - as object_wait,
    /// but gives up with TimedOut once the tick count (TICKS) reaches
    /// `deadline`. A deadline that has passed - 0, say - asks without
    /// waiting: "is any of these ready now?"
    pub const OBJECT_WAIT_UNTIL: u64 = 24;
    /// power(handle, action) - asks the firmware to switch the machine
    /// off (power::OFF) or reset it (power::RESET), through a power
    /// handle (a kind of object only the kernel makes: on AArch64, the
    /// right to make PSCI's SYSTEM_OFF and SYSTEM_RESET calls). Returns
    /// only if the firmware refused. On a PC the same is done in user
    /// space, through ACPI's I/O ports - there is no such handle there.
    pub const POWER: u64 = 25;
    /// CPU_STATE(system, op, cpu) (K256, sched-26): a CPU's state, or a
    /// CPU taken offline or brought back. `op` is abi::cpu_state::GET -
    /// any system handle; the answer is one of abi::cpu_state's states,
    /// InvalidArgument past the last CPU (so a program counts them) - or
    /// OFF / ON, only on the system handle **with rights::POWER**
    /// (AccessDenied without it). OFF answers the state the CPU went to
    /// (OFF_STATE: switched off by the firmware; IDLING: offline but
    /// on). Refused, with nothing changed: InvalidArgument for a CPU
    /// that is not there, CPU 0 (it keeps the time), the last CPU
    /// online, or one a thread may run on alone (the kernel's log says
    /// which); Changed for a CPU part way through going or coming, or
    /// already where it was asked to go. OFF and ON wait until the CPU
    /// is there. 90.
    pub const CPU_STATE: u64 = 90;
    /// thread_create(entry, stack, argument, pointer) - a second (third,
    /// ...) thread in this process, sharing its memory and handles. It
    /// starts at `entry` with its stack pointer at `stack` (16-byte
    /// aligned, and below it the room the thread may use: the caller
    /// made it), `argument` as its first argument (RDI / x0), and its
    /// thread pointer set to `pointer` (see THREAD_POINTER). Returns the
    /// new thread's id, which the process may use only to tell its
    /// threads apart: nothing is done to a thread through it. A thread
    /// ends with THREAD_EXIT; the process ends, with all its threads,
    /// when any of them calls EXIT or breaks a rule, or when the last
    /// thread ends.
    pub const THREAD_CREATE: u64 = 26;
    /// thread_exit(clear) - ends this thread. If `clear` is not 0, it is
    /// the address of a u32, which is set to 0 and woken (as by
    /// FUTEX_WAKE, every waiter) once the thread will run no more of
    /// the program: how a joining thread learns that it ended. The last
    /// thread of a process to end ends the process, with exit code 0.
    /// Never returns.
    pub const THREAD_EXIT: u64 = 27;
    /// thread_pointer(value) - sets this thread's thread pointer: FS's
    /// base on x86_64, TPIDR_EL0 on AArch64. Thread-local variables are
    /// found through it, each thread having its own. Every thread has
    /// one, kept for it while other threads run; a new process's first
    /// thread starts with 0. Returns 0.
    pub const THREAD_POINTER: u64 = 28;
    /// futex_wait(address, expected, deadline) - sleeps while the u32 at
    /// `address` (4-byte aligned, in this process) holds `expected`:
    /// `Changed` at once if it does not, else until a FUTEX_WAKE on that
    /// address wakes this thread (0), or the tick count reaches
    /// `deadline` (`TimedOut`; 0 means no deadline). The value is read
    /// and the thread queued as one step, so a wake that follows a
    /// change of the value cannot be missed. A wake that comes without
    /// a change still wakes: the caller looks again, as with any
    /// condition variable. Only threads of the same process meet at an
    /// address.
    pub const FUTEX_WAIT: u64 = 29;
    /// futex_wake(address, count) - wakes up to `count` threads waiting
    /// at `address`, in the order they began to wait; returns how many.
    pub const FUTEX_WAKE: u64 = 30;
    /// memory_reserve(size, flags) - reserves `size` bytes (rounded
    /// up to whole pages, at most RESERVE_MAX) of this process's address
    /// space, at an address the kernel chooses; returns it. No memory is
    /// taken yet: each page gets a zeroed frame the first time it is
    /// touched - by the program, or by a system call reading or writing
    /// it - and is counted against the process's limit then (see
    /// MEMORY_LIMIT). A page past the limit, or past what the machine
    /// has, ends the process ("out of memory"). `flags` (`reserve`,
    /// webkit-1; before it 0 or 1 alone): bit 0 writable - never
    /// executable - and bits 8-15 the log2 of the alignment the start
    /// must have, 0 for the kernel's own choice; `reserve::decode` is
    /// the rule. InvalidArgument for any other bit or value, and for an
    /// alignment or size this CPU's mapping area cannot hold
    /// (`reserve::fits`). Like a mapping, it has an unmapped page on
    /// each side, and MEMORY_UNMAP gives it back, every page it took.
    pub const MEMORY_RESERVE: u64 = 31;
    /// memory_limit(bytes) - lowers this process's memory limit to
    /// `bytes` (rounded down to pages) if that is lower, and returns the
    /// limit now, in bytes; 0 only asks. A limit cannot be raised. A
    /// program started later starts with its parent's limit (or the
    /// machine's default, if that is lower). Counted: the program's
    /// loaded file and stack, reserved pages as they are touched, and
    /// memory objects it made, while they last.
    pub const MEMORY_LIMIT: u64 = 32;
    /// memory_used() - the bytes counted against this process now.
    pub const MEMORY_USED: u64 = 33;
    /// clock(which) - nanoseconds on one of the clocks in `clock`:
    /// since boot, since 1970 (the time of day), or the CPU time the
    /// calling process has used. Read from the CPU's counter, so finer
    /// than a tick; InvalidArgument for another `which`. clock(
    /// PROCESS_CPU_OF, process) - another process's, by a handle to it
    /// (J122).
    pub const CLOCK: u64 = 34;
    /// signal_setup(entry, caught, ignored, on_stack) - how this
    /// process takes signals (see `signal`): `entry` is where a caught
    /// one is delivered (0: none is), `caught` and `ignored` are masks,
    /// bit n for signal n, and so is `on_stack`: the caught signals
    /// delivered on the thread's signal stack (SIGNAL_STACK), if it has
    /// one and is not on it already - POSIX's SA_ONSTACK. A signal in neither does what it does by default:
    /// ends the process, with the exit code signal::exit_code(n), or
    /// nothing for those in signal::IGNORED_BY_DEFAULT, or stops it for
    /// those in signal::STOPPED_BY_DEFAULT (K45). SIGKILL and SIGSTOP
    /// are never caught or ignored.
    ///
    /// A thread a caught signal is delivered to is in that signal's
    /// entry until its next system call (sigqueue-2): meanwhile no other
    /// signal is delivered to it on an interrupt's or a fault's way
    /// back - only on a system call's, signal_return's included. So an
    /// entry blocks what its handler blocks before its first call (the
    /// kernel blocks nothing itself), and makes one before code that
    /// may run long; until it does, other signals wait.
    pub const SIGNAL_SETUP: u64 = 35;
    /// signal_send(process, signal) - sends `signal` (1 to 63) to the
    /// process a handle with the KILL right names, or to this one
    /// (signal::SELF). Returns at once: the process takes it the next
    /// time one of its threads heads for user mode, and a thread that
    /// waits is woken for it (its call ends Interrupted). SIGKILL is
    /// process_kill, with the exit code signal::exit_code(SIGKILL).
    /// Its `signal::Info` says SI_USER and the sender's pid; a
    /// real-time signal is queued (SIGNAL_QUEUE, sigqueue-1) - and with
    /// signal::QUEUE_MAX waiting it is not refused, as kill is not on
    /// Linux: it is queued past it, up to twice QUEUE_MAX records in
    /// all; past those it merges into one more delivery of the signal,
    /// after its records, with the first such send's info. Never lost.
    pub const SIGNAL_SEND: u64 = 36;
    /// signal_return(context) - back from a signal handler: every
    /// register as the `signal::Context` at `context` says, the flags
    /// only as far as a program may set them. Does not return.
    pub const SIGNAL_RETURN: u64 = 37;
    /// alarm(nanoseconds, interval, keep) - SIGALRM to this process that
    /// long from now, in place of any alarm it had set; 0 only cancels.
    /// Then, if `interval` is not 0, again every `interval` nanoseconds
    /// (C's setitimer; stepped from the last, so it does not drift). With
    /// `keep` 1 nothing changes - the other two are ignored - and the call
    /// only reads (getitimer). Returns the nanoseconds the earlier one had
    /// left, or 0. Each at most ALARM_MAX. Exact to the nanosecond the
    /// timer can give since K24 (journal entry 128), to the tick before.
    pub const ALARM: u64 = 38;
    /// random(buffer, length) - fills `length` bytes at `buffer` (at
    /// most RANDOM_MAX) with random bytes from the kernel's generator
    /// (ChaCha20, seeded at boot from the CPU's random instruction where
    /// there is one and from timing jitter, and mixed with the time of
    /// every timer tick since). Never blocks. Returns `length`.
    pub const RANDOM: u64 = 39;
    /// program_headers(buffer, length) - copies this program's ELF
    /// program headers (56 bytes each, as in its file) to `buffer`, as
    /// many as fit in `length` bytes; returns how many bytes they all
    /// take. What libc needs to find the thread-local storage template
    /// (PT_TLS) and to answer dl_iterate_phdr.
    pub const PROGRAM_HEADERS: u64 = 40;
    /// signal_stack(base, size) - the stack this thread's signals
    /// marked "on stack" (signal_setup) are delivered on: `size` bytes
    /// from `base`; size 0 means none. Each thread has its own.
    /// InvalidArgument for a size below SIGNAL_STACK_MIN (other than 0),
    /// BadAddress for one outside the program's memory.
    pub const SIGNAL_STACK: u64 = 41;
    /// process_notify(process, signal, id) - `signal` to this process
    /// when the process a handle names ends (at once, if it has): how a
    /// program that started a child through init learns of its end -
    /// libc asks for SIGCHLD. Any right to the handle will do. A watcher
    /// that asked for SIGCHLD is also sent it each time the process is
    /// stopped by job control and each time it is continued (K45, as
    /// POSIX's parent is), unless it said SIGNAL_NOCLDSTOP; one that
    /// asked for another signal is sent it at the end only. Each with
    /// a `signal::Info` saying what happened (`Info::child_ended`,
    /// `child_job`) and whose news it is: `id` - what the watcher calls
    /// the process, libc's number for its child (sigqueue-1) - or, for
    /// an `id` of 0, the process's pid. InvalidArgument for an `id`
    /// above 2^31 - 1 (C's pid_t).
    pub const PROCESS_NOTIFY: u64 = 42;
    /// memory_protect(start, length, access, jit) - what this process may
    /// do with the pages of `start..start+length` in its reserved memory
    /// (MEMORY_RESERVE): one of `access`'s values - nothing, read, read
    /// and write, or read and run (READ_EXECUTE, code made at run time:
    /// jit-1). Never written and run at once. READ_EXECUTE needs `jit`,
    /// the kernel's jit handle (`access::READ_EXECUTE` says who has it;
    /// AccessDenied without it); `jit` is read for nothing else. A page
    /// that became code stays code: any other access asked for it is
    /// AccessDenied, as is READ_EXECUTE for a page with no access. Pages
    /// already touched keep their bytes
    /// whatever the access: a page with no access is still the
    /// program's, only out of its reach (and of every system call's)
    /// until it is given access again. `start` and `length` whole pages,
    /// all in one reservation: InvalidArgument if not aligned,
    /// BadAddress if not reserved memory. mprotect.
    ///
    /// Frozen (webkit-1, `access::FROZEN` with NONE or READ): the pages
    /// are read-only, or out of reach, for good - see `access::FROZEN`
    /// for the rule. With the flag the call also takes whole pages of
    /// the writable segments of the program the process was started
    /// from (its `.data` and `.bss`, not its RELRO pages); without it
    /// those stay BadAddress. Any other value of `access` is
    /// InvalidArgument.
    pub const MEMORY_PROTECT: u64 = 43;
    /// memory_discard(start, length) - gives back the pages of
    /// `start..start+length` in this process's reserved memory: their
    /// frames go back to the machine and stop counting against the
    /// limit, and the address space stays reserved, each page zeroed
    /// again when next touched. madvise(MADV_DONTNEED). Whole pages, in
    /// one reservation, as for MEMORY_PROTECT.
    pub const MEMORY_DISCARD: u64 = 44;
    /// sched_set(target, id, what, value) - sets a thread's or a
    /// process's scheduling (`sched`): its priority, the CPUs it may run
    /// on, or a process's ceiling. `target` is sched::THREAD (`id` 0 for
    /// the calling thread, else a thread of the caller's own process, as
    /// THREAD_CREATE named it) or sched::PROCESS (`id` 0 for the caller's
    /// own, else a process handle with KILL: whoever started it). A
    /// priority or ceiling more important than the caller's own ceiling
    /// is AccessDenied; an affinity with no CPU there is, InvalidArgument
    /// (journal entry 124).
    pub const SCHED_SET: u64 = 45;
    /// sched_get(target, id, what) - what SCHED_SET sets, read back; and
    /// sched::THREAD_ID, the calling thread's own number.
    pub const SCHED_GET: u64 = 46;
    /// sleep_until(nanoseconds) - sleeps until the monotonic clock
    /// (clock::MONOTONIC) reads at least that: to the nanosecond the
    /// timer gives, not to the tick (K24, journal entry 128). Interrupted
    /// if a caught signal or a kill cuts it short; 0 at once if the time
    /// has passed.
    pub const SLEEP_UNTIL: u64 = 47;
    /// process_debug(process, op, a, b, c) - the debugger's call (K142):
    /// `op` is one of `debug::op`, on a process handle with DEBUG - which
    /// only whoever started it holds. See `debug`.
    pub const PROCESS_DEBUG: u64 = 48;
    /// device(handle, op, argument, out) - asks the device a handle
    /// names (a device the kernel found and handed to init: one PCI
    /// function, or one place in memory the device tree describes) for
    /// one of its resources, `op` one of `device`'s: its configuration
    /// space read, a BAR, its interrupt, DMA memory. The kernel knows no
    /// kind of device: a driver asks for what its device needs (K75,
    /// TheTaaJ entry 171; 49, since K142 merged first with 48). WrongType
    /// if the handle is not a device.
    pub const DEVICE: u64 = 49;
    /// futex_requeue(address, wake, more, to, expected) - if the u32 at
    /// `address` still holds `expected` (else `Changed`), wakes up to
    /// `wake` threads waiting there, and moves up to `more` of the rest
    /// to wait at `to` instead, without waking them; returns how many
    /// were woken plus moved (K70). For a condition variable's
    /// broadcast: one waiter woken, the others moved to the mutex, where
    /// each unlock wakes one - not all woken to fight for the mutex.
    pub const FUTEX_REQUEUE: u64 = 50;
    /// futex_wait_ns(address, expected, deadline) - futex_wait with the
    /// deadline in nanoseconds of the monotonic clock (CLOCK's), not a
    /// tick: exact to the one-shot timer, as SLEEP_UNTIL is (K191).
    /// 0 means no deadline.
    pub const FUTEX_WAIT_NS: u64 = 51;
    /// futex_wait_shared(address, expected, deadline) - futex_wait_ns
    /// for a word several programs map (K211): where the u32 at
    /// `address` is in a memory object mapped shared (not copy-on-write),
    /// waiters meet by the object and the offset in it, so a thread of
    /// another program - or of this one through another mapping of the
    /// object - wakes it with futex_wake_shared. Anywhere else the
    /// address is this process's own, as futex_wait_ns's. `deadline` in
    /// nanoseconds of the monotonic clock, 0 for none.
    pub const FUTEX_WAIT_SHARED: u64 = 70;
    /// futex_wake_shared(address, count) - futex_wake for a word met as
    /// futex_wait_shared meets it: wakes up to `count` threads waiting
    /// there with futex_wait_shared, in the order they began to; how
    /// many. Threads waiting with futex_wait are not among them.
    pub const FUTEX_WAKE_SHARED: u64 = 71;
    /// robust_list_set(head, length) - where the calling thread's list
    /// of the robust mutexes it holds is (K211, Linux's set_robust_list):
    /// `head` a robust::HEAD_BYTES-byte head in its memory, 8-byte
    /// aligned, laid out as `robust` says; `length` must be HEAD_BYTES.
    /// 0 for `head`: none.
    /// When the thread ends - exit, kill, fault - or its program is
    /// replaced by an exec, the kernel walks the list while the memory is
    /// still there: each word the thread owns is marked
    /// robust::OWNER_DIED, and one waiter woken (futex_wake_shared's
    /// meeting). Nothing in the list is trusted: see `robust`.
    pub const ROBUST_LIST_SET: u64 = 89;
    /// memory_pressure() - a handle, for OBJECT_WAIT, that is ready while
    /// memory is running low: free frames under the swap level, where
    /// the kernel starts sending pages to their pagers (three times what
    /// it keeps for itself on most machines; twice until swap-stall-1),
    /// before the calls that allocate are refused. A
    /// program with a cache gives some back. It stays ready while memory
    /// is low (K86, TheTaaJ memory-1).
    pub const MEMORY_PRESSURE: u64 = 52;
    /// object_wait_for(entries, count, deadline) - as object_wait_until,
    /// but each of the `count` entries is two u64s: a handle and what to
    /// wait for, one of `wait`'s - READY (as object_wait) or WRITABLE (a
    /// channel a send would not find full: room, or a closed peer; its
    /// handle needs SEND). `deadline` is a tick count, or wait::FOREVER.
    /// Returns the index of an entry that is ready (K64, TheTaaJ ipc-1).
    pub const OBJECT_WAIT_FOR: u64 = 53;
    /// channel_call(handle, request) - sends a request on a channel end
    /// and waits for the next message at the same end, its reply: a send
    /// and a receive in one call (K61, TheTaaJ ipc-1). The handle needs
    /// SEND and RECEIVE. `request` points at CALL_REQUEST_WORDS u64s: the
    /// request's data pointer and length, its handles' pointer and count
    /// (as channel_send's), the reply's buffer and capacity, its handles'
    /// buffer and capacity (as channel_receive's), and a deadline (a tick
    /// count, or wait::FOREVER). Returns as channel_receive. A send that
    /// fails waits for nothing; TimedOut if no reply came by the deadline
    /// (the request stays sent).
    pub const CHANNEL_CALL: u64 = 54;
    /// memory_seal(handle) - makes a memory object read-only for good
    /// (J58, TheTaaJ memory-2): from then on nobody maps it writable,
    /// whatever their handle's rights, so the kernel may share its frames
    /// as what nobody changes - a program's code. The handle needs WRITE.
    /// AccessDenied while any writable mapping of it exists, anywhere;
    /// InvalidArgument for an object that is not plain memory (a
    /// device's, or DMA memory a device may write). Sealing a sealed
    /// object does nothing.
    pub const MEMORY_SEAL: u64 = 55;
    /// port_create() -> handle - a port (K?-port, TheTaaJ ipc-2): one
    /// wait for any number of channels. The handle has SEND (bind),
    /// RECEIVE (wait), DUPLICATE and TRANSFER. Counted as a channel
    /// against the maker's limits.
    pub const PORT_CREATE: u64 = 56;
    /// port_bind(port, handle, key, what) - the channel end `handle`
    /// tells the port, under `key`, when it is ready for `what`
    /// (wait::READY: a message or a closed peer, needs RECEIVE on it;
    /// wait::WRITABLE: room to send, needs SEND). A key is handed out by
    /// port_wait once, then sleeps until bound again: binding a key again
    /// re-arms it (and may name another end or `what`). what =
    /// port::UNBIND forgets the key (`handle` unused). The binding lasts
    /// while the end is open somewhere; it holds nothing open itself.
    /// TooManyHandles past port::BINDINGS_MAX keys.
    pub const PORT_BIND: u64 = 57;
    /// port_wait(port, keys, capacity, deadline) -> count - waits until
    /// at least one bound key is ready, writes up to `capacity` of them
    /// (u64s) at `keys`, and disarms each written: the caller binds it
    /// again when it wants to hear of it again. Several threads may wait
    /// on one port; a key goes to one of them. deadline: a tick count, or
    /// wait::FOREVER; TimedOut past it.
    pub const PORT_WAIT: u64 = 58;
    /// clock_set(system, nanoseconds, how) - with `how` clock::SET (0),
    /// sets the time of day (the
    /// REALTIME clock) to `nanoseconds` since 1970, UTC, and writes it to
    /// the machine's real-time clock, which keeps it while the machine
    /// is off (K156, TheTaaJ net-4: what network time found). `system`
    /// is a handle to the system with WRITE - init's, and what it gives
    /// on; a copy with no rights (what programs get, to look) is
    /// AccessDenied. MONOTONIC does not move. With clock::ADJUST, moves
    /// it by a signed offset instead, slewing a small one so that it
    /// never goes back (ntp-slew-1); the real-time clock is written as
    /// for a set.
    pub const CLOCK_SET: u64 = 59;
    /// object_wait_for_ns(entries, count, deadline) - object_wait_for
    /// with the deadline in nanoseconds of the monotonic clock (CLOCK's),
    /// not a tick: exact to the one-shot timer, as FUTEX_WAIT_NS is
    /// (K191: `poll` and `select` to the nanosecond). 0 means no
    /// deadline.
    pub const OBJECT_WAIT_FOR_NS: u64 = 60;
    /// signals_refuse(refuse) - 1: this thread takes none of its
    /// process's signals; 0: it takes them again. For a library's own
    /// helper thread (libc's timer thread), as other systems block every
    /// signal in theirs: a program's handlers then run on the program's
    /// threads, and `raise` runs the handler on the thread that called
    /// it before it returns - not, by chance, on the helper. A fault's
    /// signal still goes to the thread that faulted.
    pub const SIGNALS_REFUSE: u64 = 61;
    /// abi_version(version) -> the kernel's version (K153): the version
    /// of the system calls (`SYSCALLS_VERSION`) a program was built
    /// against, which it states as it starts. A kernel serves its own
    /// and the older ones it still knows; a newer one is refused
    /// (InvalidArgument), and the program ends saying so.
    pub const ABI_VERSION: u64 = 62;
    /// page_size() - the size of a page on this machine, in bytes
    /// (K161): what memory objects, reservations, protections and
    /// mappings are counted in. Asked at run time: a program is not
    /// built for one page size.
    pub const PAGE_SIZE: u64 = 63;
    /// dma_sync(memory, offset, length, direction) - makes `length`
    /// bytes at `offset` of a DMA memory object agree between the CPUs'
    /// caches and memory, for a device that does not see the caches
    /// (K164, `device::COHERENT`): `dma::TO_DEVICE` before the device
    /// reads them (written back), `dma::FROM_DEVICE` around the device
    /// writing them (written back and forgotten, so the CPU reads what
    /// it wrote). Nothing to do where devices see the caches. Needs READ.
    pub const DMA_SYNC: u64 = 64;
    /// memory_paged(size, channel, key, flags) - a memory object whose
    /// pages are filled by a program, its pager (K88): a page touched
    /// while missing is asked for through `channel` (an end the caller
    /// made; the pager reads the other) with a `pager::FILL` message,
    /// and the toucher waits until the pager answers with
    /// MEMORY_SUPPLY. `key` comes back in every message, to tell the
    /// pager's objects apart. `flags`: `pager::SWAP` - its pages are
    /// written by programs, and under pressure each goes to the pager
    /// (`pager::STORE`) before it is dropped (E5); without it, pages are
    /// dropped only while nothing maps the object writable, and asked for
    /// again when next touched (K89). Returns a handle with all rights
    /// (and, for `pager::FILE`, `rights::PAGER` too). A fifth word, for
    /// `pager::CLEAN` only (clean-pager-1): the kernel's clean-pages
    /// handle - without it CLEAN is AccessDenied; other kinds ignore it
    /// (pass 0).
    pub const MEMORY_PAGED: u64 = 65;
    /// memory_supply(handle, offset, page) - the pager's answer: the
    /// page at `offset` of a paged object becomes a copy of the page at
    /// `page` in the caller's memory, and whoever waits for it runs on.
    /// Nothing if it is there already. Needs WRITE.
    /// A `page` of 0 (K294): the pager cannot have that page - the one
    /// waiting for it is ended, "a page lost", and it is asked for again
    /// at its next touch. Nothing if nobody asked for it.
    /// memory_supply(handle, offset, buffer, word, length): the fourth
    /// word's top byte (`pager::SUPPLY_OP_SHIFT`) names an op of a
    /// `pager::FILE` object's pager (j79-shared-1): `pager::SUPPLY_WRITE`
    /// (bytes written in place, the page left clean),
    /// `pager::SUPPLY_TAKE_DIRTY` (the next written page's bytes, the
    /// page clean again and write-protected everywhere),
    /// `pager::SUPPLY_EVICT` (a clean page dropped by its pager) or
    /// `pager::SUPPLY_GROW` (the object made longer). 0 there:
    /// an answer or a give-back, as before; an answer is 0 if the page
    /// was placed, `pager::NOT_PLACED` if not. A FILE object's pager
    /// calls, every one of them, need `rights::PAGER` on the handle.
    pub const MEMORY_SUPPLY: u64 = 66;
    /// memory_attach(handle, channel, key) - a new pager for a paged
    /// object whose pager is gone (K88, k88-restart-1): its pages not
    /// there are asked for through `channel` from now on (an end the
    /// caller made, as MEMORY_PAGED's), with `key` in each message, and
    /// every toucher waiting for one - asked of the old pager, never
    /// answered, or waiting since for a new one - asks again. A pager's
    /// service started again finds its objects this way: it kept their
    /// handles in its hold (K146; a pager's handle, `PagerMemory`, holds
    /// the object weakly - PeerClosed once it has gone), and the kernel
    /// knows nothing of what they were made from. `channel` 0: no pager
    /// will come - a touch of a page not there fails at once, as after
    /// `pager::ORPHAN_WAIT_NS` (the service cannot give the pages again:
    /// the file changed while it was not there, say). Needs WRITE (a
    /// pager's handle has it). AccessDenied while its pager is still
    /// there (the channel's other end open): a live pager is never
    /// replaced.
    ///
    /// While its pager is gone and no new one attached, a toucher of a
    /// page not there waits for one, up to `pager::ORPHAN_WAIT_NS` from
    /// when the kernel first found it gone; after that - or once told no
    /// pager will come - the touch fails: a program's touch is a SIGBUS
    /// (its handler runs if it catches it; else it ends, by SIGBUS), a
    /// system call's is BadAddress (EFAULT). Its pages there stay, and
    /// memory short does not drop them while it has no pager to fill
    /// them again (K89's reclaim passes such an object over).
    // 110, not 109: k45-k253-1 (MaK-WSL) took 109 for JOB_TERMINAL after
    // k100-weight-1's 108; the merge raises LAST to the higher of the two.
    pub const MEMORY_ATTACH: u64 = 110;
    /// memory_compose(pieces, count) - a new memory object made of pages
    /// of others (spawn-5): `count` pieces at `pieces`, each three u64s -
    /// a memory object's handle, its first page, how many pages - in
    /// order. Their frames, shared, not copied: every piece's object must
    /// be sealed (J58) and plain memory, and the new one is sealed too.
    /// Each handle needs READ. At most 1024 pieces. Returns a handle
    /// with only the rights every piece's handle has, and never WRITE
    /// (no handle can make a sealed object writable again). Nothing is charged: the frames are
    /// counted to whoever made the pieces, for as long as any holder of
    /// them lives. How imaged's images share libc.so's pages.
    pub const MEMORY_COMPOSE: u64 = 79;
    /// thread_interrupt(thread) - a thread of this process (its kernel
    /// number, THREAD_ID's) stops its wait: a futex wait, a sleep, a
    /// wait on handles end with Interrupted. A thread waiting for
    /// nothing yet has its next wait ended so - once, however often it
    /// was asked. What a thread library needs to cancel one thread's
    /// wait (`pthread_cancel`) or to hand it a signal (`pthread_kill`)
    /// without touching the others (J59).
    pub const THREAD_INTERRUPT: u64 = 67;
    /// SCHED_CONTEXT_CREATE(level, capacity_ns, period_ns) -> handle
    /// (K97): a scheduling context - a priority (as SCHED_SET's level,
    /// no more important than the caller's ceiling) and a budget of
    /// `capacity_ns` in every `period_ns` (at most ten seconds; a
    /// capacity of the whole period is none). Threads that take it on
    /// run at its priority, and wait, once its budget is spent, for the
    /// next period. A handle like any other: it may be sent.
    pub const SCHED_CONTEXT_CREATE: u64 = 68;
    /// SCHED_CONTEXT_BIND(context, leave) (K97): the calling thread
    /// takes the context on (`leave` 0), or leaves the one it has and
    /// gets back its own priority (`leave` 1). While a thread on a
    /// context is served by another (a call that lends its priority,
    /// K65), the server's time is charged to that budget (K98).
    pub const SCHED_CONTEXT_BIND: u64 = 69;
    /// SCHED_GROUP_CREATE(parent) -> handle (K100, sched-18): a group of
    /// processes that share one fair share between them, as a process's
    /// threads share one. Made inside `parent`, a group handle - so only
    /// whoever holds a group makes groups in it; with `parent` 0, beside
    /// the caller's own process, in the group the caller is in (at the
    /// top, for a process in none: init). A child is put in a group by
    /// handing it over at its start (`startup::GROUP`); a group's place
    /// never changes. Number 87 (claimed in the mailbox, 156).
    pub const SCHED_GROUP_CREATE: u64 = 87;
    /// SCHED_AFFINITY(target, id, op, buffer, length) -> bytes (K258): a
    /// thread's or a process's CPUs (`target` and `id` as SCHED_SET's),
    /// as a buffer of bits - bit n of byte i is CPU 8i + n - so that CPUs
    /// past the first 64 can be named. `op` is sched::AFFINITY_GET or
    /// AFFINITY_SET. Only the first sched::AFFINITY_BYTES of `length` are
    /// used (the kernel's CPUs, at most); the count used is returned.
    /// Setting, bits for CPUs that are not there are ignored, and a set
    /// with none that is is refused (InvalidArgument); getting, the bits
    /// for CPUs not there are 0, and a buffer too short for one of the
    /// CPUs in the set is refused (InvalidArgument), never cut short. SCHED_SET's and SCHED_GET's AFFINITY,
    /// a u64 of CPUs 0-63, means the same as ever.
    pub const SCHED_AFFINITY: u64 = 88;
    /// machine_info(system, out, capacity) -> length - what the machine
    /// is (K227): its CPU, its firmware's description of it (SMBIOS on a
    /// PC, the device tree on AArch64), the loader, and every PCI
    /// function with the program driving it - as `key=value` lines of
    /// text (`machine`: the keys, and how to read them). Writes the
    /// text at `out` if it fits in `capacity` bytes, and returns its
    /// length either way: a length over `capacity` means nothing was
    /// written - ask again with that much room. `system`: a handle to
    /// the system, any rights (this only looks). A new call, not a
    /// longer SystemInfo: a program built for SYSTEM_INFO's 11 words
    /// gets 11 words, whatever kernel it runs on.
    pub const MACHINE_INFO: u64 = 74;
    /// process_prepare(launcher, image, request) - J57, exec that keeps
    /// the pid. Two uses:
    /// - All three 0: the caller's ticket, a handle (TRANSFER, DUPLICATE)
    ///   that names it to init. Only this makes one.
    /// - init's: builds the asker's next self from `image` (a program
    ///   file's memory object, as PROCESS_SPAWN_IMAGE takes; 0 for a
    ///   built-in) and `request`, EXEC_REQUEST_WORDS u64s - a spawn's,
    ///   then the ticket. A new record with the asker's pid and account,
    ///   everything it needs allocated (main thread, stack, handle table,
    ///   the startup handles, which leave the caller), so that
    ///   PROCESS_EXEC cannot fail. Returns a handle to the prepared
    ///   process (TRANSFER), which only the asker can exec. WrongType if
    ///   the ticket is not one (a process handle is not).
    pub const PROCESS_PREPARE: u64 = 85;
    /// process_exec(prepared, blocked, kept) - J57: the caller becomes the
    /// prepared process: same pid, its other threads ended, all its
    /// handles closed at once (close-on-exec is this: what the new
    /// program gets was handed down as copies), `blocked`, the signal
    /// mask, given to the new program (startup::EXEC) and held by the
    /// kernel from the swap: those signals, pending or sent, stay pending
    /// until the program says where its signals go; others pending are
    /// decided by their default (an end, or dropped). A signal is never
    /// delivered to an entry of 0: with none, its default. `kept`: the
    /// signals the program's library itself kept pending (blocked when
    /// they came), carried over and decided as the kernel's own. Does not return
    /// on success. The handle is taken whatever happens once it is a
    /// Prepared: AccessDenied (not the caller's) or Interrupted (the
    /// process ending, or another exec first) give the prepared record
    /// up. WrongType for any other handle, which stays. (82-84 are Track
    /// A's, shlib-8.)
    pub const PROCESS_EXEC: u64 = 86;
    /// process_wait_events(handles, count, out, options) -> index (K45):
    /// process_wait, also told when a process is stopped by a signal
    /// (job control: SIGSTOP, or SIGTSTP, SIGTTIN, SIGTTOU not caught)
    /// or continued (SIGCONT) - as `options` asks
    /// (`wait_events::STOPPED`, `CONTINUED`; 0 is process_wait). Writes
    /// `wait_events::OUT_WORDS` u64s at `out`: the event (ENDED,
    /// STOPPED, CONTINUED), then the exit code, the stopping signal, or
    /// 0. Each stop and each continue is told once, to one waiter. A
    /// process stopped and continued before anyone looked tells only
    /// that it continued. With `wait_events::NOHANG`, nothing to tell
    /// returns TimedOut at once. Number 91 (claimed in the mailbox).
    pub const PROCESS_WAIT_EVENTS: u64 = 91;
    /// MEMORY_MANAGER(system) (K86, memory-manager-1): a manager's
    /// handle, for whoever holds the system handle with KILL. While any
    /// is held, a program that touches memory when the machine has none
    /// left waits (abi::memory_manager::WAIT_TICKS at most) instead of
    /// being ended. The handle is ready (OBJECT_WAIT) while one waits.
    pub const MEMORY_MANAGER: u64 = 92;
    /// MEMORY_HOLDERS(manager, out, capacity): the running processes, a
    /// `memory_manager::Holder` each (as u64 words), `capacity` at most
    /// (at most 256); returns how many there are.
    pub const MEMORY_HOLDERS: u64 = 93;
    /// MEMORY_STOP(manager, pid): ends that process, for the others to
    /// have its memory - only while a program waits for some (else
    /// NotFound): the handle is no right to end programs otherwise.
    pub const MEMORY_STOP: u64 = 94;
    /// memory_read(object, offset, buffer, length) - `length` bytes of a
    /// memory object from `offset` copied into the caller's `buffer`,
    /// with no mapping made (memrw-1, as Zircon's vmo_read): a service
    /// that takes a client's memory for one request - a disk driver's
    /// write - copies what it needs, not the whole object mapped and
    /// unmapped with every page flushed. Needs READ. Plain memory only:
    /// a paged object (K88) or a device's answers WrongType, and the
    /// caller maps it instead - except a mixed object imaged composed
    /// and marked (a linked image of a big library's file pages,
    /// j29-paged-2), which cannot be mapped: read page by page, each
    /// file page asked of its pager (k261-rest-1); a mixed object not
    /// marked is AccessDenied (`may_read_mixed`). At most `MEMORY_COPY_MAX` bytes a call;
    /// past the object's end, or a bad buffer, InvalidArgument / BadAddress.
    ///
    /// Its fifth word (loader-safe-1; 0 until then, and 0 is still all
    /// of the above): a deadline, in nanoseconds of the monotonic clock
    /// (CLOCK MONOTONIC). With one, a clean paged object or an alias of
    /// one - a file service's (clean-pager-1) - is read too, and a file's
    /// shared object (`pager::FILE`, fs-pages-2: libc's read()), and every
    /// wait for a page a pager gives, a marked mixed object's as well,
    /// ends by the deadline: TimedOut if a page has not come by then;
    /// BadAddress if its pager says it cannot be had (K294: a bad
    /// block, a crafted disk) or is gone and no new one came; never a
    /// fault, and no lock held while it waits (`memory_read::source`).
    /// So a reader - imaged, copying what a program start hands it -
    /// is never ended by a lost page, nor held past its deadline by a
    /// disk that stopped answering. Any other paged object is still
    /// WrongType: its pager may be the asker. A page is asked of its
    /// pager only with a tick or more left before the deadline
    /// (`memory_read::may_ask`).
    ///
    /// On an error part way (a page lost, the deadline come), the pages
    /// before it are in the buffer and the rest of it is as it was: the
    /// caller learns nothing of how far it got, and throws the buffer
    /// away (imaged does).
    pub const MEMORY_READ: u64 = 95;
    /// memory_write(object, offset, buffer, length) - the other way: the
    /// caller's `buffer` copied into the object at `offset`. Needs WRITE,
    /// and the object not sealed (J58): counted as a writer while it
    /// copies, so a seal meanwhile is refused as with a writable mapping.
    pub const MEMORY_WRITE: u64 = 96;
    /// channel_call_reply(channel, request, reply_end) - channel_call
    /// with the reply waited for at another end (K212's call-reply-1):
    /// sends a request on `channel` (SEND), then waits for the next
    /// message at `reply_end` (RECEIVE). For a server many clients
    /// share one channel to, each request carrying the far end of a
    /// channel of the caller's own for the answer (init's start
    /// requests). `request` points at CALL_REPLY_REQUEST_WORDS u64s:
    /// channel_call's nine, then one the kernel writes - 1 if the
    /// request was sent (its handles moved with it), else 0: written 1
    /// before the send and 0 put back if it fails, so that a word the
    /// program unmapped meanwhile can only err on "sent". Both
    /// handles are checked before anything is sent. As channel_call, a
    /// send that fails waits for nothing, and a request sent stays sent
    /// whatever the wait does (TimedOut, Interrupted, the peer closed):
    /// a caller that sees an error with the word 1 must not send again
    /// - it may receive at `reply_end` to wait on. The request lends
    /// the caller's priority, and the receiver waiting is woken onto
    /// this CPU (K192), as the answer is woken back (K199).
    pub const CHANNEL_CALL_REPLY: u64 = 97;
    /// signal_nocldstop(on) - with `on` 1, this process is no longer sent
    /// SIGCHLD when a process it watches with SIGCHLD (PROCESS_NOTIFY)
    /// stops or continues, only when it ends: POSIX's SA_NOCLDSTOP on
    /// SIGCHLD, which libc's sigaction passes on. With `on` 0, it is
    /// again (the default). An exec puts the default back, as it does
    /// SIGCHLD's handler. InvalidArgument for another `on`.
    pub const SIGNAL_NOCLDSTOP: u64 = 98;
    /// console_handover(ring, op, at) (K280, vconsole-2): the console
    /// - the lines the kernel and programs write, which go on the serial
    /// line - handed to the log service, which writes them to a virtio
    /// console: a batch of lines a VM exit, where COM1 costs one a byte.
    /// `ring` is a handle to the system log's ring, the memory the
    /// kernel gave init as "log" (or a copy): holding it is the right.
    /// AccessDenied for any other handle. `op` (abi::console_handover):
    ///   TAKE: from now on those lines go only into the ring, not on the
    ///     serial line. Returns once the serial line has written all it
    ///     had (timed out after ten seconds, the rest written polled):
    ///     the ring place where it stopped. The caller writes the ring's
    ///     records of kinds log::kind::KERNEL and PROGRAM from that place
    ///     on (log::Reader::starting_at): nothing twice, nothing out of
    ///     order. Taken already: the place last said CARRIED.
    ///   CARRIED: everything up to ring place `at` is written out (said
    ///     after each batch, `at` from log::Reader::place). Also the
    ///     heartbeat: with the ring past the place last said and no
    ///     CARRIED for a second, the kernel takes the console back - the
    ///     ring from that place written on the serial line, then
    ///     everything as before. Changed if it was taken back: TAKE
    ///     again. InvalidArgument for a place behind the last one said
    ///     or past the ring's end.
    /// A stop (panic, fatal fault), a deliberate halt, reset or power
    /// off takes it back too, first writing on the serial line what was
    /// not said CARRIED - so a machine's last lines are always there.
    pub const CONSOLE_HANDOVER: u64 = 99;
    /// cpu_features(which) -> word (hwcap-1): the CPU's features, as
    /// Linux's auxiliary vector gives them - `cpu_features::HWCAP` for
    /// AT_HWCAP, `cpu_features::HWCAP2` for AT_HWCAP2, in Linux's bit
    /// layout for this architecture, so that libc's `getauxval` and code
    /// written for Linux read them as they are. The same on every CPU:
    /// what all of them have, and what the kernel lets programs use
    /// (AArch64: from the ID registers as a program's `mrs` reads them,
    /// K181; no SVE, no pointer authentication). Any other `which`:
    /// InvalidArgument. No handle: what the CPU can do is no secret, as
    /// the page size is not.
    pub const CPU_FEATURES: u64 = 100;
    /// object_wait_unless(entries, count, request) (wait-unless-1, for
    /// ppoll and pselect): OBJECT_WAIT_FOR_NS, unless a word has moved.
    /// `request` points at `wait_unless::WORDS` u64s: the deadline
    /// (nanoseconds of the monotonic clock, 0 for none), the address of a
    /// u32 (4-aligned), and the value it is expected to hold. The u32 is
    /// read once, as the call begins, after the entries are read: if it
    /// does not hold the value, Changed at once, whatever is ready. Else
    /// exactly OBJECT_WAIT_FOR_NS - but a `count` of 0 is allowed here:
    /// a wait for a signal or the deadline only (ppoll with no
    /// descriptors), which ends Interrupted or TimedOut.
    ///
    /// One read is exact for what it is for: a thread's own count of the
    /// signal handlers it has run, which moves only while the thread is
    /// in user mode - its handlers run on its way back there. A handler
    /// run after libc looked and before this call is seen as the word
    /// moved; one during the wait ends it with Interrupted, as any wait.
    /// So ppoll's and pselect's promise - a signal let in by their mask
    /// is never waited through - holds (TheJat-WSL's mail 283).
    pub const OBJECT_WAIT_UNLESS: u64 = 101;
    /// channel_reply_receive(handle, request, reply_end) - a server's
    /// answer and its wait for the next request in one call (K251, as
    /// seL4's ReplyRecv): sends on `reply_end` (SEND), then waits for the
    /// next message at `handle` (RECEIVE), as channel_send and then
    /// channel_receive would. A `reply_end` of 0 sends nothing: only the
    /// receive. `request` points at REPLY_RECEIVE_REQUEST_WORDS u64s:
    /// channel_call's nine - the answer's data and handles, the buffer
    /// for the next request and its handles, a deadline (a tick count,
    /// or wait::FOREVER) - then one the program sets to 1 and the kernel
    /// writes 0 to if the answer was not sent (its handles then still
    /// the program's). Nothing is written when it was: a word the
    /// program unmapped can only err on "sent". With a `reply_end` of 0
    /// the word means nothing: there is no answer, and the kernel neither
    /// reads nor writes it. A send that fails waits for nothing and
    /// returns its error. Returns as channel_receive.
    /// The answer wakes its caller onto this CPU (K199) and the request
    /// taken lends its sender's priority (K65), as a send and a receive.
    pub const CHANNEL_REPLY_RECEIVE: u64 = 102;
    /// signal_queue(process, info) (sigqueue-1, M4) - SIGNAL_SEND with
    /// a `signal::Info` (at `info`, `signal::INFO_SIZE` bytes): its
    /// signal, its code and its value go with it, and the handler is
    /// given them (`signal::Info` says where). To another process
    /// (a handle with the KILL right) only a code a program may choose
    /// - below 0 and not SI_TKILL (`signal::may_send`; Linux's
    /// rt_sigqueueinfo refuses the others too): AccessDenied for the
    /// rest. Who sent it is the kernel's to say: `pid` and `uid` are
    /// the sender's, `status` 0, whatever the info says. To this
    /// process (signal::SELF) the info goes as it is - a program may
    /// tell itself anything, as on Linux: libc hands a signal on
    /// between its threads with the info it came with. A real-time
    /// signal (signal::RTMIN..=RTMAX) is queued, each send its own
    /// delivery; QueueFull past signal::QUEUE_MAX waiting (Linux's
    /// EAGAIN) for a code below 0 - one of 0 or more, given to this
    /// process, is queued past it as SIGNAL_SEND's is. Otherwise as
    /// SIGNAL_SEND.
    pub const SIGNAL_QUEUE: u64 = 103;
    /// signal_hold(mask) (sigqueue-1) - the signals the kernel keeps
    /// pending, not delivered, until a later call lets them go: libc's
    /// real-time signals that every thread of the program blocks, so
    /// that they wait in the kernel's queue - each with its info, counted
    /// against signal::QUEUE_MAX - rather than be taken and merged. Only
    /// signal::REALTIME's bits; InvalidArgument for any other. Taken
    /// with SIGNAL_TAKE, or delivered once the mask lets them go.
    pub const SIGNAL_HOLD: u64 = 104;
    /// signal_take(set, info, wait, expected, deadline) (sigqueue-1,
    /// for sigwaitinfo and sigtimedwait) - the
    /// lowest-numbered signal of `set` pending and held (SIGNAL_HOLD),
    /// taken - its handler not run - with its `signal::Info` written at
    /// `info`; returns its number, or 0 if none is. With `wait` not 0
    /// (the address of a u32, 4-aligned) and none pending, it then waits
    /// as FUTEX_WAIT_NS(wait, expected, deadline) does - libc's word
    /// that moves when it keeps a signal pending itself - and returns
    /// what that wait returns; the wait also ends, Interrupted, as soon
    /// as a signal of `set` is held pending, so the caller takes again.
    pub const SIGNAL_TAKE: u64 = 105;
    /// THROTTLE_STATES(system, table, count, limit) (K157,
    /// tstates-apply-1): the CPUs' throttling states (T-states: on-demand
    /// clock modulation), on the system handle **with POWER** (the power
    /// service's, from the firmware's `_TSS`). `table` is `count` (at
    /// most abi::throttle::ENTRIES_MAX) entries of
    /// abi::throttle::ENTRY_BYTES, the full clock first; `limit` (the
    /// firmware's `_TPC`) is the state every CPU runs at, an index into
    /// it - its control value written to IA32_CLOCK_MODULATION by each
    /// CPU at its next tick. The kernel checks every entry against the
    /// CPU (Intel's clock modulation, CPUID leaf 1 EDX bit 22; no
    /// hypervisor; each control value a duty cycle the CPU takes, and
    /// within half a step of the share the entry says) and takes the
    /// whole table or none: InvalidArgument for a table it refuses,
    /// NotFound on a CPU it cannot modulate. Returns the entries taken.
    /// `count` 0: no table, every CPU back at the full clock (if a table
    /// was ever taken; otherwise the MSR is left as the firmware set
    /// it). x86 only (UnknownCall elsewhere). 106.
    pub const THROTTLE_STATES: u64 = 106;
    /// port_reply_receive(port, request, reply_end) - a server's answer,
    /// and its wait on a port (K251, k251-port-1): channel_reply_receive
    /// for a server that waits on many channels at once. In order, as
    /// these calls would one after another: the answer sent on
    /// `reply_end` (SEND; 0: none) as channel_send; the key the request
    /// names armed again (`port_request::REARM`; the port's SEND), as
    /// port_bind of that key once more to the same end would; the wait
    /// on `port` (RECEIVE) for one ready key, as port_wait with room for
    /// one; then, if the key was bound READY and the handle it was bound
    /// with is still that same end in this process, with RECEIVE, its
    /// message taken into the request's buffers as a channel_receive
    /// with no wait would take it. `request` points at
    /// PORT_REPLY_RECEIVE_REQUEST_WORDS u64s (`port_request` says each).
    /// A send that fails writes 0 in the "sent" word and returns its
    /// error, as channel_reply_receive's; an arming refused (no such
    /// key: NotFound) returns its error after the answer went. Returns
    /// as channel_receive when the message was taken (`port_request::
    /// TAKEN` in the request's status word), else 0 with the key alone
    /// (`port_request::KEY`): what the program then does is what it did
    /// after port_wait - a receive of its own, which says why there was
    /// no message to take (a closed peer, a buffer too small, another
    /// thread was first). The answer wakes its caller as a send's does;
    /// the message taken lends its sender's priority (K65), as a
    /// receive's. Only through the handle the key was bound with, still
    /// naming that end in this process (RECEIVE to take, the right
    /// port_bind wanted to arm again); otherwise the key alone, or the
    /// arming refused. Interrupted after the take's own test: the key
    /// armed again, nothing taken. (107: 106 is THROTTLE_STATES, on
    /// tstates-apply-1, K157.)
    pub const PORT_REPLY_RECEIVE: u64 = 107;
    /// SCHED_GROUP_WEIGHT(group, weight) -> the weight it had (K100,
    /// k100-weight-1): a group's weight, as Linux's cgroup `cpu.weight`:
    /// the groups in one parent share its share in proportion to their
    /// weights, sched::WEIGHT_DEFAULT (100) each unless set.
    /// `weight` sched::WEIGHT_MIN to WEIGHT_MAX sets it, and needs WRITE
    /// on the group's handle; 0 only reads it (no right needed).
    /// InvalidArgument past WEIGHT_MAX, WrongType for a handle that is
    /// not a group. WRITE is given only to the maker of a group inside a
    /// group it holds (SCHED_GROUP_CREATE with a parent): it only shares
    /// out a share it already holds the handle of. Never to a group
    /// made beside its maker, nor to one handed over at a start
    /// (startup::GROUP): a program cannot weigh itself up against its
    /// fellows. 108: after 106 (THROTTLE_STATES) and 107
    /// (PORT_REPLY_RECEIVE); 109 is JOB_TERMINAL.
    pub const SCHED_GROUP_WEIGHT: u64 = 108;
    /// memory_same_account(a, b) (K290, swap-limits-1) - 1 if the pages
    /// of the memory objects behind both handles are counted against one
    /// account, 0 if not (or if either is counted against none). A
    /// process's account is its own (an exec keeps it; a child started
    /// gets a new one), so this says whether one process made both:
    /// swapd's budget per process, which a program opening several
    /// sessions must not escape. Only "the same or not" is said, never
    /// anything that names an account, so nothing of the kernel's memory
    /// or of other programs is shown. A pager's handle too (as
    /// MEMORY_SIZE). WRITE needed on both (AccessDenied without): a
    /// handle stripped of its rights, passed on as a token, must not say
    /// where it came from; a pager holds WRITE, which MEMORY_SUPPLY
    /// needs (TheJat-WSL's review, mail 492). PeerClosed for a pager's
    /// handle whose object has gone. (115: 108 to 114 are
    /// taken on branches not yet merged - 108 k100-weight-1, 109
    /// k45-k253-1, 110 k88-restart-1, 111 k251-rings-1, 112 and 113
    /// k251-regs-1, 114 held for TheJat-WSL's j79 lane (mail 480). In
    /// the night stack stack-night-1: 108, 109, 112 and 113 are in
    /// (k251-regs-1 came with ports-64-jit-1); 110, 111 and 114 not.)
    pub const MEMORY_SAME_ACCOUNT: u64 = 115;
    /// channel_call_regs(handle, length, w0, w1, w2, w3) - channel_call
    /// with its request and its answer in registers (K251, register
    /// messages; k251-regs-1): no memory of the program's read or
    /// written. The request is `length` bytes (at most regs::MAX), the
    /// first in the low byte of w0, as regs::pack puts them; no handles,
    /// no deadline. Sent on `handle` (SEND and RECEIVE, as channel_call),
    /// then the answer waited for at the same end. Returns the answer's
    /// length, its bytes in the registers w0 to w3 came in (regs::unpack),
    /// and in `length`'s register regs::SENT or regs::NOT_SENT: whether
    /// the request went (an error after it went is the wait's; the answer
    /// still comes, for a receive). An answer longer than regs::MAX, or
    /// carrying handles, is left at the end with BufferTooSmall, for a
    /// channel_receive to take. Every other rule is channel_call's: the
    /// request lends the caller's priority (K65) and the server is
    /// switched to straight (K251's direct switch); a request a receiver
    /// already waits for goes straight to it, in its registers or into its
    /// buffer, with nothing queued; else it is queued, charged to the
    /// caller (K103), as any message. A signal: Interrupted. The registers
    /// (`regs` says which, per CPU) are only written back by a kernel whose
    /// CPU's code returns them: elsewhere UnknownCall, nothing done.
    /// (112: 108 to 111 are taken on unmerged branches - k100-weight-1's
    /// SCHED_GROUP_WEIGHT, k45-k253-1's JOB_TERMINAL, k88-restart-1's
    /// MEMORY_ATTACH, and one kept for jit-1.)
    pub const CHANNEL_CALL_REGS: u64 = 112;
    /// channel_reply_receive_regs(handle, length, w0, w1, w2, w3) - a
    /// server's answer in registers and its wait for the next request in
    /// registers, in one call (K251, register messages; k251-regs-1): the
    /// answer of `length` bytes (w0-w3, as channel_call_regs's request)
    /// sent on `handle` (SEND) - a `length` of regs::NO_ANSWER sends none
    /// (a server's first wait) - then the next message at the same end
    /// waited for (RECEIVE), as channel_reply_receive with `reply_end` the
    /// same end: the shape of a server answering channel_call. Returns as
    /// channel_call_regs: the request's length, its bytes in w0-w3,
    /// regs::SENT in `length`'s register if the answer went or there was
    /// none, regs::NOT_SENT if it was refused (its error returned, nothing
    /// waited for). A request longer than regs::MAX or with handles: left
    /// at the end, BufferTooSmall, for a channel_receive. The answer wakes
    /// its caller as channel_reply_receive's does (K199, the direct
    /// switch); the request taken lends its sender's priority (K65).
    pub const CHANNEL_REPLY_RECEIVE_REGS: u64 = 113;
    /// THERMAL_INFO(system, out, capacity) (K243): the CPU's
    /// temperature - abi::thermal's HEADER_WORDS words, then each CPU's
    /// reading, `capacity` of them at most (at most 256) - on the
    /// system handle. Returns how many CPUs there are. 72: 70 and 71
    /// are taken by `sched-7`'s futex calls, not yet merged.
    pub const THERMAL_INFO: u64 = 72;
    /// ENERGY_INFO(system, out, profile) (K247, K246): what the CPU's
    /// energy counters came to and the power profile - abi::energy's
    /// WORDS words at `out` - on the system handle; the profile set
    /// first to `profile` (abi::energy::PROFILE_*) unless it is
    /// abi::energy::KEEP. The profile is a preference (the CPU's speed
    /// policy, where the CPU takes one), not a danger: the system's
    /// handle, as given to `top` and `ps`, may set it. 75: 73 and 74
    /// are taken on other branches (the mailbox's ids).
    pub const ENERGY_INFO: u64 = 75;
    /// KERNEL_DUMP(interrupt) (K222): every CPU's state and backtrace,
    /// and every thread's state, printed to the serial line and the
    /// log - for the holder of an interrupt line's handle (a device's
    /// driver: the keyboard's, on Ctrl+Alt+SysRq). QueueFull while
    /// another dump is being taken. 73: 70 and 71 are `sched-7`'s, 72
    /// `power-1`'s. (Put here at night-b17's merge - devices.md J: the
    /// merge left it inside `thermal`.)
    pub const KERNEL_DUMP: u64 = 73;
    /// HIBERNATE_SNAPSHOT(system) (K245): on the system handle **with
    /// DEBUG** (init's "system.debug"; the "system" others get has not):
    /// a consistent copy of every used
    /// frame of memory, made with interrupts off, as a new memory object
    /// (its layout: kernel64::hibernate) - for `hibernate`. Made on the
    /// boot CPU, every other CPU parked for it (k245-smp-1): TimedOut
    /// if one did not stop within a second (all run on, nothing made).
    /// On x86 only (UnknownCall on AArch64), and with as much memory
    /// free as is used (OutOfMemory). Ok(hibernate::REFUSED_FOR_IOMMU),
    /// not a handle, while an IOMMU unit translates or remaps interrupts
    /// (k221-rest-2): nothing made. 76: claimed in the mailbox with
    /// this branch.
    pub const HIBERNATE_SNAPSHOT: u64 = 76;
    /// HIBERNATE_RESTORE(system, memory) (K245's resume, power-4): on the
    /// system handle with DEBUG, the image of a snapshot (laid out as
    /// HIBERNATE_SNAPSHOT's object, by `hibernate resume`) replaces all
    /// of memory, and the kernel and every program in it go on from the
    /// snapshot - its HIBERNATE_SNAPSHOT returning hibernate::RESUMED.
    /// Returns only if refused: InvalidArgument for an image of another
    /// kernel (its text's hash), of a machine with other memory, or made
    /// with other CPUs than this boot runs (their count and APIC ids,
    /// k245-smp-1); TimedOut if this boot's other CPUs did not all stop
    /// for it; OutOfMemory without room to work;
    /// Ok(hibernate::REFUSED_FOR_IOMMU) while an IOMMU unit translates or
    /// remaps interrupts here (k221-rest-2: the image would overwrite its
    /// tables; this boot goes on). x86 only (UnknownCall elsewhere). 77:
    /// claimed in the mailbox with power-4.
    pub const HIBERNATE_RESTORE: u64 = 77;
    /// SUSPEND(system, types) (K18, suspend-1): on the system handle,
    /// suspends the machine to RAM - ACPI S3, with `types` the `\_S3`
    /// package's two sleep types (PM1a's in bits 0-7, PM1b's in 8-15),
    /// which the power service reads from the DSDT. Returns, after the
    /// wake, abi::hibernate::RESUMED with the seconds slept in
    /// `out` (u64), or an error and nothing done: NotFound without a
    /// FACS, InvalidArgument if the machine did not go to sleep - or
    /// another CPU did not stop for it (suspend-2) - and nothing was
    /// lost. x86
    /// only (UnknownCall elsewhere). 78: claimed with suspend-1.
    pub const SUSPEND: u64 = 78;
    /// IDLE_STATES(system, cpu, table, count) (K157, idle-states-1): the
    /// idle states the CPUs may enter, on the system handle **with
    /// POWER** (the power service's, from the firmware's `_CST`).
    /// `table` is `count` (at most abi::idle::ENTRIES_MAX) entries of
    /// abi::idle::ENTRY_BYTES; `cpu` is abi::idle::ALL_CPUS (one table
    /// for every CPU; per-CPU tables are a later step). The kernel checks
    /// every entry against what the CPU says it can do, and takes the
    /// whole table or none of it: the entries taken, or InvalidArgument.
    /// `count` 0: halt only, as before any table. x86 only (UnknownCall
    /// elsewhere). 80 (79 is shlib-3's MEMORY_COMPOSE).
    pub const IDLE_STATES: u64 = 80;
    /// PERF_STATES(system, domain, table, count, limit) (K157, pss-2):
    /// the CPUs' speeds (P-states), on the system handle **with POWER**
    /// (the power service's, from the firmware's `_PSS`). `table` is
    /// `count` (at most abi::perf::ENTRIES_MAX) entries of
    /// abi::perf::ENTRY_BYTES, fastest first; `limit` (the firmware's
    /// `_PPC`) is the fastest entry allowed, an index into it; `domain`
    /// is abi::perf::ALL_CPUS (each CPU its own speed), or
    /// abi::perf::SHARED (m7-power-1: every CPU at the fastest any CPU
    /// wants - the firmware's `_PSD` coordinates by software); per-domain
    /// tables are a later step.
    /// The kernel checks every entry against the CPU (Intel's EIST, no
    /// hypervisor, each ratio inside MSR_PLATFORM_INFO's range) and
    /// takes the whole table or none: InvalidArgument for a table it
    /// refuses, NotFound on a CPU it cannot change the speed of.
    /// Returns the entries taken - or, where the CPU chooses its own
    /// speed (HWP), abi::perf::HWP | the ratio: the table not used,
    /// `limit`'s ratio made HWP's maximum. `count` 0: no table, the
    /// speed left as the firmware set it (and HWP's maximum its own).
    /// x86 only (UnknownCall elsewhere). 81.
    pub const PERF_STATES: u64 = 81;
    /// process_image(index) - a handle to the process's own image
    /// number `index` (shlib-8, `image`): 0 is the one it was started
    /// from, then the late ones in the order PROCESS_MAP_IMAGE mapped
    /// them. READ and TRANSFER only: for imaged to link a library
    /// against (its symbols), never to write. NotFound past the last,
    /// and for a program with no sealed file of its own (one built into
    /// the kernel, or read from a file that was not sealed).
    pub const PROCESS_IMAGE: u64 = 82;
    /// process_map_image(image) - maps a late image into the calling
    /// process (shlib-8: dlopen) and returns its load bias. Only an
    /// image imaged linked (MEMORY_MARK_LINKED): a sealed object anyone
    /// else made is AccessDenied, so code still comes only from where
    /// imaged takes it. The same loader as a start: no segment both
    /// writable and executable; RELATIVE relocations and "the base of
    /// image k" ones (`image::R_TAAJ_IMAGE_BASE`, k below the process's
    /// image count), each 8 aligned bytes inside a writable segment of
    /// this image - all checked before anything is mapped; RELRO made
    /// read-only; a free place in the mapping area. All or nothing: a
    /// failure leaves nothing mapped. At most `image::IMAGES_MAX` images
    /// a process (TooManyHandles past it). A late image is never
    /// unmapped (MEMORY_UNMAP refuses it): dlclose unloads nothing.
    pub const PROCESS_MAP_IMAGE: u64 = 83;
    /// memory_mark_linked(linker, image) - marks the memory object
    /// `image` as one imaged linked (shlib-8), so that PROCESS_MAP_IMAGE
    /// may map it. `linker` is the kernel's linker handle, which only
    /// imaged is given (init passes on what the kernel offers it, as
    /// "linker"). The object must be sealed and plain memory, or mixed
    /// (k261-rest-1: an image imaged composed of a library's file pages,
    /// sealed from birth - marked, MEMORY_READ reads it; it is never
    /// mapped late, `may_map_late`): what was marked can never change.
    /// Marking twice is not an error.
    pub const MEMORY_MARK_LINKED: u64 = 84;

    /// The highest call number there is - raised with each new call
    /// (the numbers above are not in order). What a program that must
    /// reach every call is checked against: `fuzz` draws numbers past
    /// it. abi's own test fails while a call above it exists, so it
    /// cannot go stale (TheJat-WSL's review of fuzz-stops-1, mail 250:
    /// fuzz's check named the newest call, 97, and could not see one
    /// added after it).
    /// (MEMORY_SAME_ACCOUNT, 115, swap-limits-1: the highest; 109 is
    /// JOB_TERMINAL, 108 SCHED_GROUP_WEIGHT, 112 and 113 K251's register
    /// calls; 110, 111 and 114 free in this stack.)
    /// (CPU_POWER, 116, k157-cpu-power-1.)
    /// (TIME_PAGE, 117, spawn-fast-1.)
    /// (MEMORY_INFO, 118, webkit-1.)
    /// (PROCESS_LIFELINE, 119, map-limit-1: the highest now. map-limit-1
    /// left LAST at TIME_PAGE, which this file's own test refuses;
    /// raised when mak-hand-1 put it with webkit-1.)
    pub const LAST: u64 = PROCESS_LIFELINE;
    /// cpu_power(handle, op, cpu, value, out) (K157, k157-cpu-power-1):
    /// the CPUs' power policy's levers - the longest idle-state exit
    /// latency an idle CPU may take, and each CPU's speed floor, ceiling
    /// and energy-performance preference. Only on the kernel's
    /// cpu-power handle (offered to init as "cpu-power", which only the
    /// cpupower service is granted): WrongType for any other handle,
    /// the system handle with POWER included. abi::cpu_power says the
    /// ops. The thermal cap (the power service's) stays a ceiling over
    /// all of it. 116: 110, 111 and 114 are held on branches not yet
    /// merged.
    pub const CPU_POWER: u64 = 116;
    /// time_page() -> handle (spawn-fast-1): a handle to the time page
    /// (abi::timepage), READ only - mapped read-only, a program reads the
    /// kernel's clock there without a system call. The same page for
    /// every program, holding only what CLOCK tells anyone. NotFound if
    /// the kernel has none (no memory for it at boot): CLOCK then. 117.
    pub const TIME_PAGE: u64 = 117;
    /// memory_info(handle) -> word (webkit-1): what a memory object is,
    /// and its size - for a program handed someone else's object, before
    /// it maps and touches it. A touch of a paged object's page waits on
    /// its pager, which may be the very program that handed it over, and
    /// may never answer or answer "lost" (MEMORY_SUPPLY's page 0, which
    /// ends the toucher). Only `memory_info::PLAIN` memory can never make
    /// a touch wait on another program. The word is the size in bytes
    /// with the kind in its low bits (`memory_info::kind`,
    /// `memory_info::size`): every object is whole pages, and no page is
    /// smaller than PAGE_SIZE_MIN. Needs no right, as MEMORY_SIZE does
    /// not; a pager's own handle to its object is answered too (PeerClosed
    /// once the object is gone). WrongType for a handle to anything else.
    /// MEMORY_SIZE stays as it is. 118.
    pub const MEMORY_INFO: u64 = 118;
    /// process_lifeline(process) -> handle (map-limit-1, K300): a
    /// lifeline of the process `process` names, which needs KILL - the
    /// process is ended (as PROCESS_KILL ends it) when the lifeline is
    /// closed: by its holder, or with the rest of its holder's handles
    /// when the holder ends, crashed or killed; or dropped unread in a
    /// message. A program that starts a helper it does not trust - a
    /// renderer of untrusted files - holds its lifeline, and the helper
    /// cannot outlive it (Linux's PR_SET_PDEATHSIG, a job object closed
    /// with KILL_ON_JOB_CLOSE). TRANSFER only: one holder at a time, and
    /// no copy to keep the process alive elsewhere; handed on, the new
    /// holder's end ends it. Opt-in: a process without one is not
    /// changed. Nothing else is done with it. 119: 118 is webkit-1's
    /// MEMORY_INFO (both in mak-hand-1).
    pub const PROCESS_LIFELINE: u64 = 119;
    /// job_terminal(handle, op, value) (K45, k45-k253-1, k45-2): a job's
    /// place at its terminal, which its shell keeps on the job's group of
    /// processes - `job_terminal`'s module says each op. SET and SIGNAL
    /// on a group handle (call::SCHED_GROUP_CREATE's) with KILL: the
    /// shell's own copy of its job's group, never the copies its
    /// programs are handed (made without KILL), so a program does not
    /// bring itself to the front; GET on SELF, a process or a group;
    /// CHECK on SELF only, before the program writes to its terminal or
    /// changes its settings: SIGTTOU as POSIX's terminal driver sends it.
    /// 109: after 108, SCHED_GROUP_WEIGHT (k100-weight-1).
    pub const JOB_TERMINAL: u64 = 109;
}

/// call::JOB_TERMINAL (K45's SIGTTOU, k45-k253-1; on groups since
/// k45-2). TheTaaJ has no process groups and no terminal driver that
/// knows a foreground group (k45-ttin-1's decision: the job is the
/// group, and the shell, which started its programs, is the one who
/// knows which job is in front). The job is the kernel's group of
/// processes the shell makes for each line (K100's SCHED_GROUP_CREATE):
/// every program of the line starts in it, and every program one of
/// them starts - a pipeline's, a script's, `make`'s compilers - in a
/// group inside it. So the shell writes the job's group a word, once:
/// BACKGROUND while the job is not in front, TOSTOP while `stty tostop`
/// is on - and it holds for every member, now and later. The program's
/// own library asks (CHECK) before it writes to the terminal or changes
/// its settings, and the kernel sends SIGTTOU as POSIX's driver would,
/// to the whole job: for a write only with TOSTOP, for a change of
/// settings always - unless the program ignores SIGTTOU, or blocks it
/// (libc says that, as it keeps the mask; the kernel's own hold too),
/// when the write or the change goes ahead and nothing is sent. A job
/// whose shell has ended is orphaned: nobody could continue it, so
/// instead of stopping it the call answers ORPHANED (POSIX's EIO).
///
/// Groups inside groups (a shell started by a shell's job, its own jobs
/// inside): a member is behind if any group with a word around it says
/// so, and its write stops if any of them says BACKGROUND with TOSTOP -
/// so no program escapes its job by making a group of its own, and an
/// inner shell's background job is behind even while the outer job is
/// in front, as on Unix.
pub mod job_terminal {
    /// The ops.
    pub const SET: u64 = 0;
    pub const GET: u64 = 1;
    pub const CHECK: u64 = 2;
    /// SIGNAL (k45-2): `value`, a signal, sent to every process of the
    /// group - its programs, and the programs they started (POSIX's
    /// killpg): the shell's `fg` and `bg` continue a stopped grandchild
    /// with it, whom it holds no handle to. The answer (k45-tty-1's
    /// review): how many processes of the group had not ended, each sent
    /// it; `value` 0 sends nothing and only counts them (kill's signal
    /// 0) - libc keeps a process group while it has any.
    pub const SIGNAL: u64 = 3;
    /// APART (round2-fixes-1): the group, held with KILL (its maker's
    /// handle), is a process group of its own - POSIX's setpgid to a new
    /// group: SIGNAL to a group around it does not reach its processes,
    /// so a job's Ctrl+C, Ctrl+\ and Ctrl+Z are not theirs. `debug`
    /// starts its debuggee so, as a Unix debugger starts its inferior in
    /// a group of its own. SIGCONT and SIGKILL still reach them (the
    /// shell's `fg`, `bg` and `kill`): a stop the kernel sent the whole
    /// job - SIGTTOU, apart groups too, so no program escapes its job's
    /// terminal word - must be undone by the job's continue, or ended by
    /// its kill. Signal 0's count does not count them. `value` 0; once
    /// apart, for good.
    pub const APART: u64 = 4;
    /// The word's bits.
    pub const BACKGROUND: u64 = 1;
    pub const TOSTOP: u64 = 2;
    pub const ALL: u64 = BACKGROUND | TOSTOP;
    /// CHECK's `value`: what the program is about to do.
    pub const OUTPUT: u64 = 0;
    pub const SETTINGS: u64 = 1;
    /// CHECK's answers.
    /// Go ahead: in front, or a write with TOSTOP off, or SIGTTOU ignored
    /// or held.
    pub const GO: u64 = 0;
    /// It was stopped by SIGTTOU and has been continued since: ask
    /// again (POSIX's write is tried again, and stops again while the
    /// job is still behind).
    pub const STOPPED: u64 = 1;
    /// SIGTTOU was sent and is caught by a handler: the handler runs on
    /// the way back. Nothing stopped.
    pub const CAUGHT: u64 = 2;
    /// The job is behind and its shell has ended (k45-2): nobody could
    /// continue it, so nothing is sent and the write or the change fails
    /// - POSIX's EIO for an orphaned process group.
    pub const ORPHANED: u64 = 3;

    /// Whether a program whose word is `word` must be sent SIGTTOU for
    /// `what` (OUTPUT or SETTINGS): POSIX's rule - a background job's
    /// write only under `tostop`, its change of the terminal's settings
    /// always. None for a `what` that is neither.
    pub fn must_stop(word: u64, what: u64) -> Option<bool> {
        let behind = word & BACKGROUND != 0;
        match what {
            OUTPUT => Some(behind && word & TOSTOP != 0),
            SETTINGS => Some(behind),
            _ => None,
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn posix_rule_for_sigttou() {
            assert_eq!(must_stop(0, OUTPUT), Some(false), "in front: writes");
            assert_eq!(must_stop(TOSTOP, OUTPUT), Some(false), "in front with tostop: writes");
            assert_eq!(must_stop(BACKGROUND, OUTPUT), Some(false), "behind, tostop off: writes (POSIX's default)");
            assert_eq!(must_stop(BACKGROUND | TOSTOP, OUTPUT), Some(true), "behind with tostop: stopped");
            assert_eq!(must_stop(BACKGROUND, SETTINGS), Some(true), "behind: a change of settings stops, tostop or not");
            assert_eq!(must_stop(TOSTOP, SETTINGS), Some(false), "in front: changes them");
            assert_eq!(must_stop(BACKGROUND, 7), None);
        }

        #[test]
        fn the_answers_are_apart() {
            let answers = [GO, STOPPED, CAUGHT, ORPHANED];
            let ops = [SET, GET, CHECK, SIGNAL];
            for list in [answers, ops] {
                for (i, a) in list.iter().enumerate() {
                    assert!(list[i + 1..].iter().all(|b| b != a), "{list:?}: two the same");
                }
            }
        }
    }
}

/// OBJECT_WAIT_UNLESS's request (wait-unless-1): its words, in order.
pub mod wait_unless {
    /// Nanoseconds of the monotonic clock; 0: no deadline.
    pub const DEADLINE: usize = 0;
    /// The u32's address, a multiple of 4.
    pub const WORD: usize = 1;
    /// What it is expected to hold: below 2^32.
    pub const EXPECTED: usize = 2;
    pub const WORDS: usize = 3;
}

/// CPU_FEATURES' words (hwcap-1): the auxiliary vector's two.
pub mod cpu_features {
    /// AT_HWCAP's word.
    pub const HWCAP: u64 = 0;
    /// AT_HWCAP2's word.
    pub const HWCAP2: u64 = 1;
}

/// `call::LAST` is the highest call number: read from this file's own
/// `call` module, every `pub const ...: u64 = N;` in it.
#[cfg(test)]
mod last_call_test {
    #[test]
    fn last_is_the_highest_call_number() {
        let source = include_str!("lib.rs");
        let start = source.find("\npub mod call {").expect("the call module");
        let body = &source[start..];
        let body = &body[..body.find("\n}\n").expect("the call module's end")];
        // no_std: std asked for by name, as the other tests do.
        extern crate std;
        let mut numbers = std::vec::Vec::new();
        for line in body.lines() {
            let line = line.trim();
            if let Some(rest) = line.strip_prefix("pub const ") {
                if let Some((_, value)) = rest.split_once(": u64 = ") {
                    if let Ok(n) = value.trim_end_matches(';').parse::<u64>() {
                        numbers.push(n);
                    }
                }
            }
        }
        assert!(numbers.len() > 90, "only {} calls read: the parse is wrong", numbers.len());
        let highest = numbers.iter().copied().max().unwrap();
        assert_eq!(super::call::LAST, highest, "a call numbered {highest} exists: raise call::LAST to it");
    }

    /// k100-weight-1: no two calls share a number - SCHED_GROUP_WEIGHT
    /// took 108 beside two branches' 106 and 107, so this catches a
    /// merge that numbers two alike - and a group's weight
    /// range is Linux's cpu.weight's, its default inside it, and its
    /// widest fits the 32 bits above a group's count in the kernel.
    #[test]
    fn calls_have_numbers_of_their_own_and_weights_their_range() {
        let source = include_str!("lib.rs");
        let start = source.find("\npub mod call {").expect("the call module");
        let body = &source[start..];
        let body = &body[..body.find("\n}\n").expect("the call module's end")];
        extern crate std;
        let mut seen = std::collections::BTreeMap::new();
        for line in body.lines() {
            let Some(rest) = line.trim().strip_prefix("pub const ") else { continue };
            let Some((name, value)) = rest.split_once(": u64 = ") else { continue };
            if let Ok(n) = value.trim_end_matches(';').parse::<u64>() {
                if let Some(other) = seen.insert(n, name) {
                    panic!("calls {other} and {name} are both {n}");
                }
            }
        }
        assert_eq!(seen.get(&108), Some(&"SCHED_GROUP_WEIGHT"));
        use super::sched::{WEIGHT_DEFAULT, WEIGHT_MAX, WEIGHT_MIN};
        assert_eq!((WEIGHT_MIN, WEIGHT_DEFAULT, WEIGHT_MAX), (1, 100, 10000));
        const { assert!(WEIGHT_MAX < 1 << 31) };
    }
}

/// CONSOLE_HANDOVER's operations (K280).
pub mod console_handover {
    pub const TAKE: u64 = 0;
    pub const CARRIED: u64 = 1;
    /// No CARRIED for this many ticks, with the ring past the place last
    /// said: the kernel takes the console back (a second).
    pub const SILENCE_TICKS: u64 = 100;
}

/// IDLE_STATES' table (K157, idle-states-1): an entry per state, 16
/// bytes, little-endian - kind (u32), the mwait hint (u32, 0 for a
/// halt), the worst exit latency in microseconds (u32), the least time
/// in the state worth entering it for (u32, at least the latency). In
/// the order of depth: latencies never decreasing. No state entered by
/// reading a port: the firmware's System I/O states are the power
/// service's to drop, and there is no kind for them.
pub mod idle {
    pub const ALL_CPUS: u64 = u64::MAX;
    pub const ENTRIES_MAX: usize = 4;
    pub const ENTRY_BYTES: usize = 16;
    pub const KIND_HALT: u32 = 1;
    pub const KIND_MWAIT: u32 = 2;
    /// The longest exit latency taken: 10 ms. A state slower than that
    /// is no idle state for an interactive system.
    pub const LATENCY_MAX_US: u32 = 10_000;
}

/// PERF_STATES' table (K157, pss-2): an entry per speed, 16 bytes,
/// little-endian - the frequency in MHz (u32), the value written to
/// IA32_PERF_CTL for it (u32; the ratio in bits 15:8), the worst
/// transition latency in microseconds (u32), the power in milliwatts
/// (u32, 0 if not known). Fastest first, frequencies strictly falling.
/// No speed set through a port: the firmware's System I/O `_PCT` is the
/// power service's to refuse, and there is no field for it.
pub mod perf {
    pub const ALL_CPUS: u64 = u64::MAX;
    /// PERF_STATES' `domain` for one speed shared by every CPU (K157's
    /// `_PSD`, m7-power-1): each CPU's governor still chooses, and every
    /// CPU runs at the fastest choice - what a software-coordinated
    /// domain (SW_ALL, SW_ANY) needs, for any grouping of the CPUs.
    pub const SHARED: u64 = u64::MAX - 1;
    pub const ENTRIES_MAX: usize = 16;
    pub const ENTRY_BYTES: usize = 16;
    /// The longest transition latency taken: 10 ms.
    pub const LATENCY_MAX_US: u32 = 10_000;
    /// PERF_STATES' answer where the CPU chooses its own speed: this
    /// bit, and the ratio made HWP's maximum in the low byte.
    pub const HWP: u64 = 1 << 32;
}

/// CPU_POWER's ops and words (K157, k157-cpu-power-1): the policy's
/// levers, on the cpu-power handle only.
pub mod cpu_power {
    /// `cpu` for every CPU.
    pub const ALL_CPUS: u64 = u64::MAX;
    /// GET(cpu, out): WORDS words about `cpu` (below) written to `out`.
    pub const GET: u64 = 0;
    /// IDLE_LIMIT(ALL_CPUS, us): the longest exit latency an idle CPU
    /// may take, 0..=abi::idle::LATENCY_MAX_US microseconds - 0 halts
    /// only. Every CPU, at its next idle. InvalidArgument past it, or
    /// for one CPU (one limit for all, as the table is).
    pub const IDLE_LIMIT: u64 = 1;
    /// SPEED(cpu or ALL_CPUS, value): bits 7:0 the lowest speed and
    /// 15:8 the highest, in percent of the CPU's fastest (0..=100 and
    /// 1..=100, lowest at most highest); bit 24 set: bits 23:16 are the
    /// EPP (HWP's energy-performance preference, 0 fastest .. 255
    /// most frugal), clear: the profile's. Any other bit set, or a
    /// value out of range: InvalidArgument. Taken by the CPU at its
    /// next tick (HWP) or its governor's next window (P-states).
    pub const SPEED: u64 = 2;
    pub const EPP_GIVEN: u64 = 1 << 24;
    /// The value SPEED takes for `min`..=`max` percent and `epp` (None:
    /// the profile's).
    pub const fn speed(min: u8, max: u8, epp: Option<u8>) -> u64 {
        let epp = match epp {
            Some(e) => EPP_GIVEN | (e as u64) << 16,
            None => 0,
        };
        min as u64 | (max as u64) << 8 | epp
    }
    /// The idle limit's default, before any SPEED or IDLE_LIMIT: 200 us
    /// (idle-loop-1's constant).
    pub const IDLE_LIMIT_DEFAULT_US: u64 = 200;
    /// GET's words: the profile in force (abi::energy::PROFILE_*), the
    /// idle limit (us), the states in the idle table, whether the CPU
    /// chooses its own speed (HWP: 1), the P-state table's entries and
    /// its fastest and slowest MHz (0s without one), the thermal cap
    /// (percent, 100 none), this CPU's lowest and highest speed in
    /// percent and its EPP word (EPP_GIVEN | epp, or 0: the profile's),
    /// how many times this CPU halted and the nanoseconds it spent
    /// halted (the halt and the interrupt that ended it), and the CPUs.
    pub const WORDS: usize = 14;
    pub const W_PROFILE: usize = 0;
    pub const W_IDLE_LIMIT: usize = 1;
    pub const W_IDLE_STATES: usize = 2;
    pub const W_HWP: usize = 3;
    pub const W_PERF_STATES: usize = 4;
    pub const W_FASTEST_MHZ: usize = 5;
    pub const W_SLOWEST_MHZ: usize = 6;
    pub const W_CAP: usize = 7;
    pub const W_MIN: usize = 8;
    pub const W_MAX: usize = 9;
    pub const W_EPP: usize = 10;
    pub const W_HALTS: usize = 11;
    pub const W_HALT_NS: usize = 12;
    pub const W_CPUS: usize = 13;
}

/// THROTTLE_STATES' table (K157, tstates-apply-1): an entry per state,
/// 16 bytes, little-endian - the share of the clock in percent (u32,
/// 1-100), the value written to IA32_CLOCK_MODULATION for it (u32: bit
/// 4 enables modulation, the duty cycle in bits 3:1 in eighths, or 3:0
/// in sixteenths with the extended duty cycle), the worst transition
/// latency in microseconds (u32), the power in milliwatts (u32, 0 if
/// not known). The full clock (100, 0) first, shares strictly falling.
/// No state set through a port: a `_PTC` in System I/O, or none (the
/// processor block's P_CNT), is the power service's to refuse.
pub mod throttle {
    pub const ENTRIES_MAX: usize = 16;
    pub const ENTRY_BYTES: usize = 16;
    /// The longest transition latency taken: 10 ms.
    pub const LATENCY_MAX_US: u32 = 10_000;
    /// IA32_CLOCK_MODULATION's enable bit.
    pub const CONTROL_ENABLE: u32 = 1 << 4;
}

/// ENERGY_INFO's answer (K247): words. The source (SOURCE_*), why there
/// is none (ABSENT_*, 0 if there is), the package's and the cores'
/// energy since boot in microjoules, the last second's power of each in
/// milliwatts, the profile, whether the CPU takes a speed preference
/// (HWP: 1), the flags, and the CPU's speed cap in percent
/// (energy-cap-1).
pub mod energy {
    /// The words: source, why none, package and cores microjoules,
    /// package and cores milliwatts, the profile in force, HWP,
    /// `FLAG_*` (thermal-1), and CAP_PERCENT (energy-cap-1) - added at
    /// the end, so a reader of the first nine reads as before; the
    /// longer reply's idle counters follow all WORDS.
    pub const WORDS: usize = 10;
    /// Where the cap is (energy-cap-1, agreed with TheJat-WSL, mail
    /// 299): the fastest the CPU may run, in percent of its fastest
    /// speed, 1..=100 - 100 is no cap. Set by the `power` service from
    /// passive cooling (ACPI's passive formula) and the firmware's
    /// T-state limit (`_TPC`); the kernel holds every CPU's P-state (or
    /// HWP's maximum) at or under it.
    pub const CAP_PERCENT: usize = 9;
    /// ENERGY_INFO's `profile` that sets the cap: `CAP_SET | percent`,
    /// the percent in the low byte - 0 taken as 100 (no cap), over 100
    /// as 100. Any other bit set: InvalidArgument. Only with the
    /// system handle's rights::POWER (the power service's): AccessDenied
    /// otherwise.
    pub const CAP_SET: u64 = 0x100;
    pub const CAP_MASK: u64 = 0xFF;
    /// The cap `CAP_SET | v` asks for: 1..=100.
    pub const fn cap_percent(v: u64) -> u64 {
        let v = v & CAP_MASK;
        if v == 0 || v > 100 { 100 } else { v }
    }
    pub const SOURCE_NONE: u64 = 0;
    /// Intel's RAPL MSRs.
    pub const SOURCE_INTEL: u64 = 1;
    /// AMD's.
    pub const SOURCE_AMD: u64 = 2;
    pub const ABSENT_VIRTUAL_MACHINE: u64 = 1;
    pub const ABSENT_NOT_THIS_CPU: u64 = 2;
    pub const ABSENT_NOT_X86: u64 = 3;
    /// The power profiles (K246).
    pub const PROFILE_SAVER: u64 = 0;
    pub const PROFILE_BALANCED: u64 = 1;
    pub const PROFILE_PERFORMANCE: u64 = 2;
    /// ENERGY_INFO's `profile` that sets none.
    pub const KEEP: u64 = u64::MAX;
    /// ENERGY_INFO's `profile` (thermal-1, battery-1, K246): follow the
    /// power source - the saver on battery, balanced on mains or not
    /// known. `profile auto`.
    pub const PROFILE_AUTO: u64 = 3;
    /// ENERGY_INFO's `profile` from the `power` service, not a profile:
    /// the power source it reads from ACPI (the AC adapter's `_PSR`).
    pub const SOURCE_MAINS: u64 = 0x10;
    pub const SOURCE_BATTERY: u64 = 0x11;
    /// ... and passive cooling (a thermal zone over `_PSV`): the saver
    /// held, whatever is chosen, until `NORMAL`.
    pub const THERMAL_SLOW: u64 = 0x20;
    pub const THERMAL_NORMAL: u64 = 0x21;
    /// The last word's bits.
    pub const FLAG_AUTO: u64 = 1 << 0;
    pub const FLAG_ON_BATTERY: u64 = 1 << 1;
    pub const FLAG_SOURCE_KNOWN: u64 = 1 << 2;
    pub const FLAG_SLOWED: u64 = 1 << 3;

    /// The longer reply (idle-stats-1, K157): a reader that puts
    /// `IDLE_ASK | cpus` in the first word of `out` - room for `cpus`
    /// CPUs' counters - gets, after the WORDS words, the idle states'
    /// counters: IDLE_HEADER words (IDLE_VERSION, the CPUs there are,
    /// the CPUs reported, the states in force, then for each of
    /// abi::idle::ENTRIES_MAX states its kind, mwait hint and exit
    /// latency in microseconds) and IDLE_PER_CPU words a CPU (for each
    /// state: how often it was entered, and the microseconds spent in it
    /// - an mwait state's only: a halt's sleep ends inside its interrupt
    /// and is not timed). ENERGY_INFO then returns how many words it
    /// wrote. A reader that does not ask (the first word anything else:
    /// `taaj::energy_info` zeroes it) gets the WORDS words, as before.
    pub const IDLE_ASK: u64 = 0x4944_4C45_0000_0000; // "IDLE"
    pub const IDLE_ASK_MASK: u64 = 0xFFFF_FFFF_0000_0000;
    pub const IDLE_VERSION: u64 = 1;
    pub const IDLE_HEADER: usize = 4 + 3 * super::idle::ENTRIES_MAX;
    pub const IDLE_PER_CPU: usize = 2 * super::idle::ENTRIES_MAX;
    /// The words of a longer reply with room for `cpus` CPUs.
    pub const fn words_with_idle(cpus: usize) -> usize {
        WORDS + IDLE_HEADER + IDLE_PER_CPU * cpus
    }

    /// The longest reply (K247, small-power-1): `IDLE_ASK | MORE | cpus`
    /// gets, after the idle part, the speeds' part and the devices'
    /// part. A kernel before it reads MORE as room for more CPUs than
    /// it has (the room is capped at its CPUs) and stops after the idle
    /// part: the reader tells by the words returned.
    pub const MORE: u64 = 1 << 31;
    /// The room for CPUs in the ask word, MORE left out.
    pub const ROOM_MASK: u64 = 0x7FFF_FFFF;
    /// The speeds' part: SPEEDS_HEADER words (SPEEDS_VERSION, the
    /// entries of the P-state table in force - 0 for none taken: no
    /// EIST, HWP, a virtual machine, AArch64 - the CPUs reported, then
    /// for each of abi::perf::ENTRIES_MAX entries its MHz and the
    /// firmware's milliwatts, 0 not known), then SPEEDS_PER_CPU words a
    /// CPU: how many times its speed was changed, then the microseconds
    /// it ran at each entry since the table was handed over (the
    /// current one's time so far counted; while the kernel chose no
    /// speed, nothing is counted).
    pub const SPEEDS_VERSION: u64 = 1;
    pub const SPEEDS_HEADER: usize = 3 + 2 * super::perf::ENTRIES_MAX;
    pub const SPEEDS_PER_CPU: usize = 1 + super::perf::ENTRIES_MAX;
    /// The devices' part: DEVICES_HEADER words (DEVICES_VERSION, the PCI
    /// functions whose D-state a driver ever changed - each counted once,
    /// at most 2 * DEVICES_MAX, with DEVICES_MORE set when there were
    /// more - those reported, at most DEVICES_MAX), then DEVICE_WORDS a function: its address
    /// (bus << 8 | device << 3 | function), the D-state it is in now
    /// (0-3), how many times it left D0, and the microseconds in D1, D2
    /// and D3hot (the current stay's time so far counted).
    pub const DEVICES_VERSION: u64 = 1;
    pub const DEVICES_HEADER: usize = 3;
    pub const DEVICE_WORDS: usize = 6;
    pub const DEVICES_MAX: usize = 32;
    /// In the devices' part's second word: more functions changed than
    /// the count says (the kernel notes 2 * DEVICES_MAX at most).
    pub const DEVICES_MORE: u64 = 1 << 63;
    /// The words of the longest reply with room for `cpus` CPUs.
    pub const fn words_with_more(cpus: usize) -> usize {
        words_with_idle(cpus) + SPEEDS_HEADER + SPEEDS_PER_CPU * cpus + DEVICES_HEADER + DEVICE_WORDS * DEVICES_MAX
    }
}

/// THERMAL_INFO's answer (K243): words, temperatures in °C, 0 for "no
/// reading". The header: the sensor (SENSOR_*), TjMax (where the CPU
/// starts slowing itself), the package's reading, and where the kernel
/// warns; then one reading a CPU.
pub mod thermal {
    pub const HEADER_WORDS: usize = 4;
    /// No sensor the kernel can read: an emulator, KVM, an AMD CPU
    /// before family 10h, AArch64.
    pub const SENSOR_NONE: u64 = 0;
    /// Intel's digital thermal sensors (IA32_THERM_STATUS).
    pub const SENSOR_INTEL: u64 = 1;
    /// AMD's (m7-power-1, K243): the package's temperature only (Tctl
    /// less the brand's offset, the header's third word), no per-core
    /// readings; the second word is AMD's limit for the family (95 °C
    /// on Zen), not a TjMax register's.
    pub const SENSOR_AMD: u64 = 2;
    /// A board's sensor read through SCMI (k243-sensors-1, K243 on ARM):
    /// the device tree's first zone with an SCMI temperature sensor, as
    /// the package's reading (the third word; 0 not read yet), no
    /// per-core readings; the second word is that zone's lowest hot or
    /// critical trip in °C (0: it gives none), the fourth where the
    /// warnings start.
    pub const SENSOR_SCMI: u64 = 3;
    pub const CPUS_MAX: usize = 256;
}

/// CPU_STATE's operations and answers (K256, sched-26).
pub mod cpu_state {
    pub const GET: u64 = 0;
    pub const OFF: u64 = 1;
    pub const ON: u64 = 2;
    /// The states GET answers (the kernel's `hotplug::State`).
    pub const ONLINE: u64 = 0;
    pub const LEAVING: u64 = 1;
    pub const POWERING_OFF: u64 = 2;
    /// Switched off by the firmware (PSCI CPU_OFF).
    pub const OFF_STATE: u64 = 3;
    /// Offline, but on: idling, ticks stopped.
    pub const IDLING: u64 = 4;
    pub const COMING: u64 = 5;
}

/// Images in a process (shlib-8): the start image and the late ones,
/// libraries loaded later (dlopen).
pub mod image {
    /// The most images one process has: its start image and 31 late
    /// ones. The kernel keeps each one's load bias, for "the base of
    /// image k" relocations.
    pub const IMAGES_MAX: usize = 32;
    /// A late image's relocation, TheTaaJ's own (the same number on
    /// every machine): 8 bytes become the load bias of the process's
    /// image k - k in the relocation's symbol field - plus the addend.
    /// How a library loaded later points into the program, or into an
    /// earlier library, without imaged knowing where either was placed.
    /// The value is "TaJ" and 1, far past any machine's own types.
    pub const R_TAAJ_IMAGE_BASE: u32 = 0x5461_4A01;
}

/// A pager's messages (K88, E5): a kind byte, the object's key (u64)
/// and the page's offset (u64), little-endian; a STORE then has the
/// page's bytes, a FORGET its pages' counts (K291).
///
/// Kinds are added, never changed: a pager skips a kind it does not
/// know (swapd always has), so a newer kernel's messages never trouble
/// an older pager - it only misses what they tell it.
pub mod pager {
    /// A page is wanted: answer with MEMORY_SUPPLY.
    pub const FILL: u8 = 1;
    /// A page is about to be dropped: keep its bytes, which follow, for
    /// when it is asked for again. Only for SWAP objects.
    pub const STORE: u8 = 2;
    /// MEMORY_PAGED's flag: a swap object.
    pub const SWAP: u64 = 1;
    /// MEMORY_PAGED's flag, with SWAP only (K208): a page never sent to
    /// the pager in a STORE is zero-filled by the kernel at its first
    /// touch, counted against the object's maker - no FILL is sent for
    /// it. MEMORY_DISCARD of a writable mapping of one drops its pages,
    /// zero again at their next touch. A heap made of swap.
    pub const ZERO: u64 = 2;
    /// Pages of a SWAP object dropped by MEMORY_DISCARD (K291): the
    /// pager may forget its copies of them. The header's offset is the
    /// first page's; then, for each page in order, two bytes (u16,
    /// little-endian): the number of STOREs of that page the kernel had
    /// sent when it was discarded, wrapping at 2^16 - the count
    /// `give_back_word` speaks of. A pager that has read exactly that
    /// many STOREs of the page holds only bytes from before the discard,
    /// and drops them; one that has read more holds a later STORE's
    /// bytes - the page written again after the discard, and sent before
    /// this message - and keeps them. Never more than FORGET_PAGES_MAX
    /// pages, so a FORGET is never bigger than a STORE of a 4 KiB page:
    /// every pager reads it whole. Sent only for a run of pages one of
    /// which had ever been sent in a STORE; never waited for - a full
    /// channel drops it, and the copies are forgotten when the pager's
    /// object goes (swapd: when its session ends).
    pub const FORGET: u8 = 3;
    /// The most pages one FORGET names: two bytes each, 4096 bytes.
    pub const FORGET_PAGES_MAX: usize = 2048;
    /// MEMORY_PAGED's flag, alone (J29 part 2): a clean object - a file's
    /// bytes as they were when it was made, which its pager gives again
    /// whenever a page is asked for (the file service keeps the version
    /// it was made from). Sealed from the start (J58): no writable
    /// mapping of it is ever made, so every page is as its pager gave it,
    /// and a program may be started from it, its read-only pages read in
    /// only when first touched. Its pages are counted against nobody:
    /// reclaim (K89) can always give them back, and the pager fill them
    /// again. Never with SWAP or ZERO.
    ///
    /// A right (clean-pager-1): MEMORY_PAGED's fifth word must be the
    /// kernel's clean-pages handle, which init grants to the file
    /// services alone (fs, mnt, packages). Without it CLEAN is
    /// AccessDenied (`clean_refused`): a clean object's pages are counted
    /// against nobody, and a program may be started from one - its pager
    /// is waited on by the kernel's loader and by imaged, so it must be a
    /// service the system trusts, never a program that would not answer.
    pub const CLEAN: u64 = 4;

    /// Whether MEMORY_PAGED refuses `flags` for want of the clean-pages
    /// right (clean-pager-1): CLEAN asked by a caller that did not hand
    /// over the kernel's clean-pages handle. Every other kind of paged
    /// object asks for no right.
    pub fn clean_refused(flags: u64, holds_right: bool) -> bool {
        flags & CLEAN != 0 && !holds_right
    }
    /// MEMORY_PAGED's flag, with SWAP alone (j79-shared-1, J79): a
    /// file's shared object, kept by the file service. The kernel tracks
    /// which pages were written: a page is mapped read-only until a
    /// mapping writes it, and that first write marks it dirty and maps
    /// it writable. Its pager writes only dirty pages to the file
    /// (MEMORY_SUPPLY's `SUPPLY_TAKE_DIRTY`), so a page that was never
    /// written - stale against the file - is never written back. A clean
    /// page is dropped under pressure with a `DROP` (no bytes), a dirty
    /// one sent in a STORE. Every pager call on it needs `rights::PAGER`,
    /// which only the handle MEMORY_PAGED returns has: a handle given to
    /// a program that maps the file never does.
    pub const FILE: u64 = 8;
    /// A `FILE` object's clean page dropped (no bytes follow): counted
    /// with the STOREs (the page's count, and the object's). 4, not the 3
    /// j79-shared-1 gave it: k291-2's FORGET has 3 (stack-night-2 merged
    /// both; a pager must tell every message on its channel apart).
    pub const DROP: u8 = 4;
    /// MEMORY_SUPPLY's fourth word: where its op is (the top byte).
    pub const SUPPLY_OP_SHIFT: u32 = 56;
    /// MEMORY_SUPPLY's op (j79-shared-1): `length` (the fifth word)
    /// bytes from `buffer` written at `offset` of a FILE object, in one
    /// page, in place if the page is there - the page's dirty mark left
    /// as it was: a write() put into what every mapping shows. Answers
    /// `IN_PLACE_*` in the low byte and the page's STORE count (STOREs
    /// and DROPs sent, wrapping at 2^16) from `IN_PLACE_STORES_SHIFT`.
    pub const SUPPLY_WRITE: u64 = 1;
    /// MEMORY_SUPPLY's op (j79-shared-1): the first dirty page of a FILE
    /// object at or after `offset`: its dirty mark cleared, the page taken
    /// out of every mapping (every CPU told) so that the next write
    /// faults and marks it again, and only then its bytes copied to
    /// `buffer` (a page) - nothing written before the copy is missed,
    /// nothing after it is unmarked. Answers `TAKEN`, `NONE` or `MOVING`
    /// in the low byte, the page's number from `TAKE_PAGE_SHIFT` (24
    /// bits), and the object's count of STOREs and DROPs sent so far
    /// from `TAKE_SENT_SHIFT`, its low 31 bits (`TAKE_SENT_MASK`: the
    /// answer's top bit stays clear, never an error): a pager that counts
    /// those it read, compared under the same mask, knows whether one is
    /// still on its way.
    pub const SUPPLY_TAKE_DIRTY: u64 = 2;
    /// MEMORY_SUPPLY's op (j79-shared-1, the second review): the clean
    /// page at `offset` of a FILE object dropped by its pager itself -
    /// the file service making room among its pages rather than ending
    /// anyone's touch. Taken out of every mapping, its frame freed; no
    /// STORE or DROP is sent (the pager counts it). Answers `EVICTED`, or
    /// `NOT_EVICTED` for a page that is dirty (written back first), not
    /// there, or on its way out or in.
    pub const SUPPLY_EVICT: u64 = 3;
    /// SUPPLY_EVICT's answers: the page dropped;
    pub const EVICTED: u64 = 0;
    /// the page left as it was.
    pub const NOT_EVICTED: u64 = 1;
    /// MEMORY_SUPPLY's op (j79-shared-1, the third review): a FILE object
    /// made `offset` bytes long (whole pages, at most `MEMORY_MAX`) by its
    /// pager - one object per file, grown to its longest mapping. Never
    /// shorter: a smaller `offset` changes nothing. The mappings made
    /// before keep their lengths and every page they map; a mapping made
    /// after maps the whole object. Answers 0; OutOfMemory if the kernel
    /// has no room for the longer lists.
    pub const SUPPLY_GROW: u64 = 4;
    /// MEMORY_SUPPLY's answer to a page (op 0, no give-back) that was not
    /// placed - there already, or on its way in or out (j79-shared-1):
    /// 0 is placed. A kernel before it answers 0 to both, so a pager that
    /// counts placed pages counts as before.
    pub const NOT_PLACED: u64 = 1;
    /// MEMORY_SUPPLY's op (mem-fast-3): a run of pages given at once -
    /// `length` (the fifth word) bytes from `buffer`, whole pages and at
    /// most RUN_PAGES_MAX, as the pages from `offset` on, each placed as
    /// an answer (op 0) would place it, their waiters woken once. Any
    /// paged object's pager. Stops at the first page refused (no memory:
    /// the rest when asked); answers `run_encode(handled, placed)` - the
    /// pages handled before it, placed or there already, and how many of
    /// them were placed - or the refusal itself if it was the first page.
    /// A kernel before it answers InvalidArgument: the pager gives the
    /// pages one at a time then.
    pub const SUPPLY_RUN: u64 = 5;
    /// SUPPLY_RUN's most pages in one call.
    pub const RUN_PAGES_MAX: u64 = 64;
    /// MEMORY_SUPPLY's op (mem-fast-3): whether the page at `offset` has a
    /// frame - there, or on its way in or out: answers 1, or 0. A pager
    /// asked for a page it gave in a run a moment ago (the toucher reached
    /// it while the run was being read) need not read it again; one that
    /// is not there (dropped since) is read as any.
    pub const SUPPLY_THERE: u64 = 6;
    /// SUPPLY_RUN's answer: pages handled in the low 32 bits, placed above.
    pub fn run_encode(handled: u64, placed: u64) -> u64 {
        (handled & 0xFFFF_FFFF) | ((placed & 0x7FFF_FFFF) << 32)
    }
    /// SUPPLY_RUN's answer read back: (handled, placed).
    pub fn run_decode(answer: u64) -> (u64, u64) {
        (answer & 0xFFFF_FFFF, (answer >> 32) & 0x7FFF_FFFF)
    }
    /// MEMORY_SUPPLY's word for op `op`.
    pub fn supply_word(op: u64) -> u64 {
        op << SUPPLY_OP_SHIFT
    }
    /// SUPPLY_WRITE's answers, the low byte: the bytes written in place;
    pub const IN_PLACE_DONE: u64 = 0;
    /// the page not there - nothing done;
    pub const IN_PLACE_NOT_THERE: u64 = 1;
    /// the page on its way out or in - nothing done, ask again.
    pub const IN_PLACE_MOVING: u64 = 2;
    /// Where SUPPLY_WRITE's answer has the page's STORE count.
    pub const IN_PLACE_STORES_SHIFT: u32 = 16;
    /// SUPPLY_TAKE_DIRTY's answers, the low byte: a page taken;
    pub const TAKEN: u64 = 0;
    /// no dirty page at or after `offset`;
    pub const NONE: u64 = 1;
    /// a dirty page on its way out (its STORE being made) or in: ask
    /// again from it once that STORE is read.
    pub const MOVING: u64 = 2;
    /// Where SUPPLY_TAKE_DIRTY's answer has the page's number (24 bits).
    pub const TAKE_PAGE_SHIFT: u32 = 8;
    /// Where SUPPLY_TAKE_DIRTY's answer has the object's count of STOREs
    /// and DROPs sent.
    pub const TAKE_SENT_SHIFT: u32 = 32;
    /// The bits of that count the answer carries: it wraps at 2^31.
    pub const TAKE_SENT_MASK: u32 = 0x7FFF_FFFF;
    /// (what, page, sent) of a SUPPLY_TAKE_DIRTY answer.
    pub fn take_decode(answer: u64) -> (u64, u64, u32) {
        (answer & 0xFF, (answer >> TAKE_PAGE_SHIFT) & 0xFF_FFFF, (answer >> TAKE_SENT_SHIFT) as u32 & TAKE_SENT_MASK)
    }
    /// The answer for (what, page, sent).
    pub fn take_encode(what: u64, page: u64, sent: u32) -> u64 {
        (what & 0xFF) | ((page & 0xFF_FFFF) << TAKE_PAGE_SHIFT) | (u64::from(sent & TAKE_SENT_MASK) << TAKE_SENT_SHIFT)
    }

    #[cfg(test)]
    mod take_tests {
        use super::*;

        #[test]
        fn a_take_answer_round_trips_and_is_never_an_error() {
            for (what, page, sent) in [(TAKEN, 0, 0), (NONE, 0, 7), (MOVING, 0xFF_FFFF, u32::MAX), (TAKEN, 1 << 20, 1 << 31)] {
                let answer = take_encode(what, page, sent);
                assert!((answer as i64) >= 0, "{answer:#x} would read as an error");
                assert_eq!(crate::decode(answer), Ok(answer));
                assert_eq!(take_decode(answer), (what, page, sent & TAKE_SENT_MASK));
            }
            // The count wraps at 2^31 on both sides.
            assert_eq!(take_decode(take_encode(TAKEN, 3, TAKE_SENT_MASK.wrapping_add(1))).2, 0);
        }
    }

    #[cfg(test)]
    mod run_tests {
        use super::*;

        /// mem-fast-3: SUPPLY_RUN's answer, (handled, placed), never an
        /// error, whatever the counts.
        #[test]
        fn a_run_answer_round_trips_and_is_never_an_error() {
            for (handled, placed) in [(0, 0), (1, 1), (RUN_PAGES_MAX, 3), (RUN_PAGES_MAX, RUN_PAGES_MAX), (u64::from(u32::MAX), 0x7FFF_FFFF)] {
                let answer = run_encode(handled, placed);
                assert!((answer as i64) >= 0, "{answer:#x} would read as an error");
                assert_eq!(crate::decode(answer), Ok(answer));
                assert_eq!(run_decode(answer), (handled, placed));
            }
        }
    }
    /// A message's bytes before a STORE's page.
    pub const HEADER: usize = 17;
    /// How long a toucher of a paged object whose pager is gone waits
    /// for a new one to be attached (MEMORY_ATTACH, k88-restart-1),
    /// counted from when the kernel first found the pager gone: 20 s -
    /// room for a service init starts again (the file service mounting
    /// its disk and taking back its hold on a slow machine), and no hang
    /// when none comes. In nanoseconds.
    pub const ORPHAN_WAIT_NS: u64 = 20_000_000_000;
    /// MEMORY_SUPPLY's fourth word, for a page a SWAP object's pager
    /// gives back unasked (K288: it cannot keep it - the disk full):
    /// the number of STOREs of that page the pager has read, wrapping
    /// at 2^16, plus one. The kernel takes the bytes only if no later
    /// STORE of the page was sent and the page is not there - they are
    /// then its latest - and answers 0; else 1, and nothing changes (the
    /// later STORE's bytes are on their way, or the page is there).
    /// OutOfMemory: not taken (the maker's limit, no frame) - kept by
    /// the pager. 0 in the fourth word: an answer to a FILL, as before.
    pub fn give_back_word(stores: u16) -> u64 {
        u64::from(stores) + 1
    }
    /// `give_back_word`'s flag for a page read ahead (swap-readahead-1):
    /// a neighbour of a page asked for, read with it in one go, nobody
    /// waiting for it yet. Taken as a give-back is - only if no later
    /// STORE was sent and the page is not there - but only into a frame
    /// spare: while memory is short (under the swap level) it is not
    /// taken and the answer is `NOT_NOW`, so that a guess never has a
    /// page of anyone sent out to make room for it - nor while its
    /// program is near its own limit, where it would leave the
    /// program's next touch refused. Nor are the object's
    /// pages kept from reclaim for a second after it, as after a page
    /// given back because the pager could not keep it. A kernel before
    /// it answers InvalidArgument: the pager reads no more ahead.
    pub const GIVE_BACK_AHEAD: u64 = 1 << 32;
    /// A give-back's answer with `GIVE_BACK_AHEAD`: memory short, not
    /// taken; nothing changed.
    pub const NOT_NOW: u64 = 2;

    /// (kind, key, offset) of a message, if it is one.
    pub fn decode(message: &[u8]) -> Option<(u8, u64, u64)> {
        let header = message.get(..HEADER)?;
        let word = |at: usize| u64::from_le_bytes(header[at..at + 8].try_into().unwrap_or([0; 8]));
        Some((header[0], word(1), word(9)))
    }

    /// A FORGET's (key, first page's offset, the pages' STORE counts in
    /// order), if `message` is one: at least one page, at most
    /// FORGET_PAGES_MAX, two bytes each.
    pub fn forgotten(message: &[u8]) -> Option<(u64, u64, impl Iterator<Item = u16> + '_)> {
        let (kind, key, offset) = decode(message)?;
        let counts = &message[HEADER..];
        if kind != FORGET || counts.is_empty() || counts.len() % 2 != 0 || counts.len() / 2 > FORGET_PAGES_MAX {
            return None;
        }
        Some((key, offset, counts.chunks_exact(2).map(|count| u16::from_le_bytes([count[0], count[1]]))))
    }

    /// A message's header.
    pub fn encode(kind: u8, key: u64, offset: u64) -> [u8; HEADER] {
        let mut out = [0u8; HEADER];
        out[0] = kind;
        out[1..9].copy_from_slice(&key.to_le_bytes());
        out[9..17].copy_from_slice(&offset.to_le_bytes());
        out
    }
}

/// DMA_SYNC's directions (K164).
pub mod dma {
    pub const TO_DEVICE: u64 = 0;
    pub const FROM_DEVICE: u64 = 1;
}

/// The version of the system calls this crate describes (K153), which
/// every program states as it starts (call::ABI_VERSION). Raised when a
/// call changes in a way an older program would not understand; the
/// kernel then keeps serving the older versions it knows.
pub const SYSCALLS_VERSION: u64 = 1;

/// PORT_BIND's words (K?-port).
/// MEMORY_MAP's modes.
pub mod memory_map {
    /// The object's pages, read-only.
    pub const READ_ONLY: u64 = 0;
    /// The object's pages, written by this process for everyone who
    /// maps them. Needs WRITE; refused for a sealed object.
    pub const WRITABLE: u64 = 1;
    /// Copy-on-write (K201): read from the object's pages until written;
    /// a page written becomes this process's own, a copy, and the
    /// object never changes. Plain memory only; sealed objects too.
    pub const PRIVATE: u64 = 2;
    /// READ_ONLY, but only for pages already in memory (k261-rest-1):
    /// WrongType for an object any page of which a pager gives - a paged
    /// object, an alias of one, a mixed object - so that a touch of the
    /// mapping never waits on another program. For imaged, mapping the
    /// images an asker hands it (`resident_refused`).
    pub const RESIDENT: u64 = 3;
    /// READ_ONLY, but a pager may give the pages only if it is a clean
    /// object's (clean-pager-1): WrongType for any other paged object (a
    /// swap object, a file's shared one) and for a mixed object
    /// (`trusted_pager_refused`). A clean object is made only by a holder
    /// of the clean-pages right - the file services - so a touch of the
    /// mapping waits at most on one of them, never on the program that
    /// handed the object over. For imaged's Prepare and LoadFile: a big
    /// program's file is an alias of the file service's clean object.
    pub const TRUSTED_PAGER: u64 = 4;

    /// Whether RESIDENT refuses an object: one with a pager (or an alias
    /// of a clean paged object), or a mixed one.
    pub fn resident_refused(paged: bool, mixed: bool) -> bool {
        paged || mixed
    }

    /// Whether TRUSTED_PAGER refuses an object: a paged one whose pager
    /// is not a clean object's (an alias of a clean object is clean), or
    /// a mixed one.
    pub fn trusted_pager_refused(paged: bool, clean: bool, mixed: bool) -> bool {
        mixed || (paged && !clean)
    }
}

/// MEMORY_INFO's answer (webkit-1): an object's kind and size in one
/// word.
pub mod memory_info {
    /// Plain memory: RAM frames, made by MEMORY_CREATE (or composed of
    /// sealed plain memory, whose frames are its parts'). A touch never
    /// waits on another program. The only kind a program may map from
    /// someone it does not trust. Not sealed for that: the sender may
    /// still write it while the receiver reads, so a receiver copies
    /// before it checks.
    pub const PLAIN: u64 = 1;
    /// A paged object (MEMORY_PAGED), or an alias of a clean one: its
    /// pages come from a pager, which may be any program.
    pub const PAGED: u64 = 2;
    /// A mixed object (imaged's images): some pages a clean pager's.
    pub const MIXED: u64 = 3;
    /// A device's memory: not RAM, and not the kernel's to free.
    pub const DEVICE: u64 = 4;
    /// DMA memory: RAM a device may write whatever the mappings say, so
    /// it cannot be sealed. Also the GPU's screens and the kernel's own
    /// contiguous pages (the time page).
    pub const DMA: u64 = 5;

    /// The bits of the word that hold the kind: below the smallest page,
    /// which every size is a multiple of.
    pub const KIND_MASK: u64 = crate::PAGE_SIZE_MIN - 1;

    /// The kind of an object that is `paged` (or an alias of a paged
    /// object), `mixed`, whose frames are its own (`owned`, not a
    /// device's), and `sealable` (plain memory: the kernel seals nothing
    /// else). A pager comes first: an alias is owned and sealable, and
    /// still waits on its pager.
    pub fn kind_of(paged: bool, mixed: bool, owned: bool, sealable: bool) -> u64 {
        if mixed {
            MIXED
        } else if paged {
            PAGED
        } else if !owned {
            DEVICE
        } else if !sealable {
            DMA
        } else {
            PLAIN
        }
    }

    /// MEMORY_INFO's word for an object of `kind` and `size` bytes. None
    /// for a size that is not whole small pages, or a kind that does not
    /// fit: never sent.
    pub fn word(kind: u64, size: u64) -> Option<u64> {
        (size & KIND_MASK == 0 && kind != 0 && kind <= KIND_MASK).then_some(size | kind)
    }

    /// The kind in MEMORY_INFO's word.
    pub fn kind(word: u64) -> u64 {
        word & KIND_MASK
    }

    /// The size, in bytes, in MEMORY_INFO's word.
    pub fn size(word: u64) -> u64 {
        word & !KIND_MASK
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn kinds() {
            // MEMORY_CREATE's object, and a composed one.
            assert_eq!(kind_of(false, false, true, true), PLAIN);
            // MEMORY_PAGED's, and an alias of a clean one (owned and
            // sealable, but its pages are a pager's).
            assert_eq!(kind_of(true, false, true, false), PAGED);
            assert_eq!(kind_of(true, false, true, true), PAGED);
            assert_eq!(kind_of(true, false, false, false), PAGED);
            // A mixed object is never PAGED or PLAIN.
            assert_eq!(kind_of(false, true, true, true), MIXED);
            assert_eq!(kind_of(true, true, true, false), MIXED);
            assert_eq!(kind_of(false, false, false, false), DEVICE);
            assert_eq!(kind_of(false, false, false, true), DEVICE);
            assert_eq!(kind_of(false, false, true, false), DMA);
            // PLAIN only when nothing else holds.
            for bits in 0..16u8 {
                let (p, m, o, s) = (bits & 1 != 0, bits & 2 != 0, bits & 4 != 0, bits & 8 != 0);
                assert_eq!(kind_of(p, m, o, s) == PLAIN, !p && !m && o && s, "{bits:04b}");
            }
        }

        #[test]
        fn words() {
            for kind in [PLAIN, PAGED, MIXED, DEVICE, DMA] {
                for size in [4096u64, 8192, 64 << 10, 4 << 30] {
                    let w = word(kind, size).unwrap();
                    assert_eq!((super::kind(w), super::size(w)), (kind, size));
                }
            }
            // Every kind fits the mask, and differs.
            let all = [PLAIN, PAGED, MIXED, DEVICE, DMA];
            assert!(all.iter().all(|&k| k != 0 && k <= KIND_MASK));
            assert!(all.iter().enumerate().all(|(i, a)| all[i + 1..].iter().all(|b| a != b)));
            assert_eq!(word(PLAIN, 4097), None);
            assert_eq!(word(PLAIN, 100), None);
            assert_eq!(word(0, 4096), None);
            assert_eq!(word(KIND_MASK + 1, 4096), None);
            assert_eq!(KIND_MASK, 0xFFF);
        }
    }
}

/// MEMORY_READ's choice of how to read an object (loader-safe-1).
pub mod memory_read {
    use crate::Error;

    /// How MEMORY_READ reads an object it reads.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Source {
        /// Plain memory, frame by frame (memrw-1; a device's is still
        /// refused, by the kernel, as not RAM to copy).
        Plain,
        /// A clean paged object or an alias of one, or a file's shared
        /// object (fs-pages-2), page by page through its pager, with the
        /// caller's deadline.
        Clean,
        /// A mixed object imaged composed and marked (k261-rest-1): its
        /// file pages through their pagers, its own from its frames.
        Mixed,
    }

    /// How MEMORY_READ reads an object that is `paged` (or an alias of a
    /// paged object), `clean` (its pager a clean object's: a file
    /// service's), a file's shared object (`file`, `pager::FILE`),
    /// `mixed`, and marked `linked` by imaged - with a deadline (`timed`)
    /// or not. A mixed object only if marked (AccessDenied otherwise,
    /// `may_read_mixed`); a paged one only with a deadline and only if
    /// clean or a file's (WrongType otherwise: without a deadline, the
    /// caller maps it as before; another pager - a swap object's - may be
    /// the asker's own, and is never waited on).
    ///
    /// A file's shared object (fs-pages-2): libc's read() copies from
    /// the one its file service handed it, as a touch of a mapping of it
    /// would - but a page its pager cannot give, or not by the deadline,
    /// is an error the caller answers by asking the service, never the
    /// end of the caller. Its pager is the reader's file service, which a
    /// read request waits on too; the deadline bounds the wait whoever
    /// made the object.
    pub fn source(paged: bool, clean: bool, file: bool, mixed: bool, linked: bool, timed: bool) -> Result<Source, Error> {
        if mixed {
            return if crate::may_read_mixed(linked) { Ok(Source::Mixed) } else { Err(Error::AccessDenied) };
        }
        match (paged, (clean || file) && timed) {
            (false, _) => Ok(Source::Plain),
            (true, true) => Ok(Source::Clean),
            (true, false) => Err(Error::WrongType),
        }
    }

    /// The least time left before a reader's deadline for a page not
    /// there to be asked of its pager: a tick (loader-safe-1's review).
    /// So every ask a reader with a deadline makes costs it a tick of its
    /// own waiting, or the page - as a touch of a mapping waits for its
    /// page - and a reader whose deadline has passed asks nothing: it
    /// cannot sweep a file, filling the pager's channel with asks it
    /// never waits for.
    pub const ASK_LEAST_NS: u64 = 10_000_000;

    /// Whether a page not there is asked for at `now` by a reader whose
    /// deadline is `deadline` (nanoseconds of the monotonic clock).
    pub fn may_ask(now: u64, deadline: u64) -> bool {
        deadline.saturating_sub(now) >= ASK_LEAST_NS
    }
}

/// Whether PROCESS_MAP_IMAGE maps an object (shlib-8): sealed, marked by
/// imaged, and plain memory - a mixed image imaged marked (k261-rest-1)
/// is for MEMORY_READ, never mapped late.
pub fn may_map_late(sealed: bool, linked: bool, mixed: bool) -> bool {
    sealed && linked && !mixed
}

/// Whether MEMORY_READ reads a mixed object (k261-rest-1): only one
/// imaged composed and marked (MEMORY_MARK_LINKED) - its file pages are
/// a signed library's, from packages - never one another program made,
/// whose pager could keep the reader waiting.
pub fn may_read_mixed(linked: bool) -> bool {
    linked
}

pub mod port {
    /// `what`: forget the key. Shares its numbers with `wait`'s kinds
    /// (READY 0, WRITABLE 1, JOB 3, QUIET_END 4): a new kind must not
    /// be 2.
    pub const UNBIND: u64 = 2;
    /// Keys one port may have.
    pub const BINDINGS_MAX: usize = 4096;
}

/// What an entry of object_wait_for waits for (K64).
pub mod wait {
    /// What object_wait waits for: a message, an end, an interrupt.
    pub const READY: u64 = 0;
    /// A channel that a send would not find full.
    pub const WRITABLE: u64 = 1;
    /// A process (K45, job control): its end, as READY, or a stop or a
    /// continue not yet told - which `process_wait_events` with
    /// `wait_events::OPTIONS` then tells. Reading it takes nothing: the
    /// stop stays to be told, so a wait for READY and JOB on one
    /// process sees the same. For a shell waiting for its jobs, its
    /// keys and its channels at once (k45-shell-1). 3, not 2: port_bind
    /// takes its `what` from these kinds, and 2 there is
    /// `port::UNBIND`.
    pub const JOB: u64 = 3;
    /// port_bind only (speed-read-1): a channel, as READY - its key queued
    /// for a message there or its peer's close - but the close queues it
    /// without waking the port's waiters: taken at the waiter's next wait
    /// that wakes for anything else, finds keys queued already, or ends
    /// at its deadline. For a server that need not run at once to let go
    /// of what a client closed (fs: a file opened only to read), so a
    /// client's close is no switch to it and back. (A close made while
    /// the key is handed out - its waiter serving it - is found by the
    /// waiter's next bind, which queues the key at once, as READY's.)
    /// object_wait refuses it (InvalidArgument), as a kernel from before
    /// refuses it to port_bind: then READY.
    pub const QUIET_END: u64 = 4;
    /// No deadline.
    pub const FOREVER: u64 = u64::MAX;
}

/// SCHED_SET's and SCHED_GET's words (journal entry 124). Priorities run
/// from HIGHEST (-20, the most important) to LOWEST (19), DEFAULT 0, as
/// `nice` counts; in the calls they travel as levels, 0 to 39 (`level`,
/// `priority`), so that no value looks like an error.
/// Robust mutexes between programs (K211): call::ROBUST_LIST_SET's
/// list - Linux's, but with each entry naming its mutex's word rather
/// than lying inside the mutex, so that `pthread_mutex_t` keeps its size.
///
/// The head, HEAD_BYTES at the address the call is given, two u64s:
/// - the first entry's address, or the head's own for an empty list;
/// - "pending": the word of a lock being taken or let go at this moment,
///   not yet on the list or not yet off it (Linux's list_op_pending; 0
///   for none).
///
/// Each entry, 8-byte aligned, two u64s: the next entry's address (the
/// last one's is the head's), and its mutex's u32 word's (4-byte
/// aligned).
///
/// A word: the owner (`owner_of` its thread's number, the kernel's
/// SCHED_GET THREAD_ID) in OWNER's bits, WAITING if someone may sleep on
/// it, and OWNER_DIED once its owner ended holding it. The kernel marks
/// a word only if its owner is the thread that ended - (word & WAITING)
/// | OWNER_DIED, nobody owning it - and wakes one waiter if WAITING was
/// set. It walks at most LIMIT entries and stops at an entry met twice
/// and at the first one it cannot read.
pub mod robust {
    pub const HEAD_BYTES: u64 = 16;
    /// The most entries the kernel walks (Linux's ROBUST_LIST_LIMIT).
    pub const LIMIT: usize = 2048;
    pub const OWNER: u32 = (1 << 28) - 1;
    pub const WAITING: u32 = 1 << 31;
    pub const OWNER_DIED: u32 = 1 << 30;

    /// The owner a word holds for thread `thread`: its number, which
    /// fits OWNER's bits unless 2^28 threads were made since the start -
    /// then its low bits (never 0, which is "nobody"), as a number is
    /// reused on Linux. The kernel and the C library both use this.
    pub const fn owner_of(thread: u64) -> u32 {
        let owner = (thread & OWNER as u64) as u32;
        if owner == 0 { OWNER } else { owner }
    }
}

pub mod sched {
    /// How many ticks a thread runs before another of its priority gets a
    /// turn (the kernel's `sched::SLICE` is this), and the same in
    /// nanoseconds: what libc's `sched_rr_get_interval` reports (K253) -
    /// threads of one real-time priority take turns at its end, as fair
    /// ones do.
    pub const SLICE_TICKS: u64 = 2;
    pub const SLICE_NS: u64 = SLICE_TICKS * (1_000_000_000 / super::TICKS_PER_SECOND);
    /// Targets.
    pub const THREAD: u64 = 0;
    pub const PROCESS: u64 = 1;
    /// What is set or read.
    pub const PRIORITY: u64 = 0;
    /// One bit per CPU the thread (or each of the process's threads) may
    /// run on.
    pub const AFFINITY: u64 = 1;
    /// A process's ceiling: the most important priority it may give
    /// itself, its threads or a process it started. The first process's
    /// (keeper's, K147) is HIGHEST, and keeper gives init the same; every
    /// other process's is DEFAULT until whoever started it changes it -
    /// never above their own.
    pub const CEILING: u64 = 2;
    /// SCHED_GET only, target THREAD, id 0: the calling thread's number.
    pub const THREAD_ID: u64 = 3;
    /// Whether a real-time thread runs first-in first-out (1) or round
    /// robin (0, the default) among the threads of its priority (K253,
    /// k45-k253-1): SCHED_FIFO's thread keeps its CPU at the end of a
    /// slice when only its equals wait, SCHED_RR's gives it to the one
    /// that waited longest. Set for a thread, or a process (every thread
    /// of it and those it makes), by whoever may set its priority; no
    /// ceiling to it - it orders a thread only among its equals. Nothing
    /// to a thread outside the real-time class. Read back as set.
    pub const FIFO: u64 = 4;

    /// call::SCHED_AFFINITY's `op` (K258).
    pub const AFFINITY_GET: u64 = 0;
    pub const AFFINITY_SET: u64 = 1;
    /// The most bytes call::SCHED_AFFINITY reads or writes: one bit for
    /// each CPU the kernel can have (256).
    pub const AFFINITY_BYTES: u64 = 32;

    /// A group's weight (call::SCHED_GROUP_WEIGHT, K100): Linux's cgroup
    /// `cpu.weight`'s default and range. Two groups of weight 200 and 100
    /// in one parent get two thirds and one third of its share.
    pub const WEIGHT_DEFAULT: u64 = 100;
    pub const WEIGHT_MIN: u64 = 1;
    pub const WEIGHT_MAX: u64 = 10000;

    pub const HIGHEST: i64 = -20;
    pub const LOWEST: i64 = 19;
    pub const DEFAULT: i64 = 0;
    /// The priority of the services on the way from a key to the screen
    /// (init's `priority interactive`). The kernel keeps it only to know
    /// such a thread when it chooses one: the CPU's speed is raised at
    /// once for it (K157's P-states, `perf::governor`).
    pub const INTERACTIVE: i64 = -5;

    /// A priority as it travels in the calls.
    pub fn level(priority: i64) -> u64 {
        (priority.clamp(HIGHEST, LOWEST) - HIGHEST) as u64
    }

    /// A level back to its priority.
    pub fn priority(level: u64) -> i64 {
        level.min((LOWEST - HIGHEST) as u64) as i64 + HIGHEST
    }

    /// POSIX's real-time priorities (SCHED_FIFO and SCHED_RR, K253):
    /// 1 the least important, 99 the most, as on Linux, so a program
    /// that asks for a Linux number gets the nearest real-time priority
    /// here rather than EINVAL.
    pub const REALTIME_MIN: i64 = 1;
    pub const REALTIME_MAX: i64 = 99;
    /// The real-time class: priorities -20 to -1 (the kernel's sched.rs).
    pub const REALTIME_LEAST: i64 = -1;

    /// A POSIX real-time priority as the kernel's: 1 is -1, 99 is -20,
    /// evenly between. None outside 1..=99.
    pub fn realtime(posix: i64) -> Option<i64> {
        if !(REALTIME_MIN..=REALTIME_MAX).contains(&posix) {
            return None;
        }
        let steps = REALTIME_LEAST - HIGHEST; // 19
        Some(REALTIME_LEAST - (posix - REALTIME_MIN) * steps / (REALTIME_MAX - REALTIME_MIN))
    }

    /// The kernel's real-time priority as POSIX's: the least POSIX
    /// number that `realtime` takes to it, so the two agree both ways
    /// for the kernel's twenty. None for a priority outside the class.
    pub fn posix(priority: i64) -> Option<i64> {
        if !(HIGHEST..=REALTIME_LEAST).contains(&priority) {
            return None;
        }
        let steps = REALTIME_LEAST - HIGHEST;
        let range = REALTIME_MAX - REALTIME_MIN;
        Some(REALTIME_MIN + ((REALTIME_LEAST - priority) * range + steps - 1) / steps)
    }

    /// POSIX's policies, sched.h's numbers (Linux's): libc's sched.rs and
    /// spawn.rs work out kernel priorities from them here, so that the
    /// host tests below cover the same code the calls run.
    pub const SCHED_OTHER: i32 = 0;
    pub const SCHED_FIFO: i32 = 1;
    pub const SCHED_RR: i32 = 2;

    /// The kernel's priority for POSIX's `policy` and `sched_priority`
    /// (`posix`), for a thread or process at `current` now; None if they
    /// are no use together (EINVAL). SCHED_FIFO and SCHED_RR are the
    /// real-time class (`realtime`, 1..99). SCHED_OTHER takes 0 only: it
    /// keeps a fair priority as it is (a `nice`), and brings a real-time
    /// one back to DEFAULT.
    pub fn for_policy(policy: i32, posix: i64, current: i64) -> Option<i64> {
        match policy {
            SCHED_OTHER if posix == 0 => Some(if current <= REALTIME_LEAST { DEFAULT } else { current }),
            SCHED_FIFO | SCHED_RR => realtime(posix),
            _ => None,
        }
    }

    /// The policy a kernel priority and FIFO flag read back as: the
    /// real-time class is SCHED_FIFO with the flag (no turns among
    /// equals), SCHED_RR without it (they take turns each slice, K253);
    /// the rest SCHED_OTHER, whatever the flag. So what
    /// sched_setscheduler set is what sched_getscheduler says
    /// (k45-k253-1; until then SCHED_FIFO read back as SCHED_RR).
    pub fn policy_of(priority: i64, fifo: bool) -> i32 {
        match posix(priority) {
            Some(_) if fifo => SCHED_FIFO,
            Some(_) => SCHED_RR,
            None => SCHED_OTHER,
        }
    }

    /// The FIFO flag `policy` gives (SCHED_SET of FIFO): set for
    /// SCHED_FIFO only.
    pub fn fifo_of(policy: i32) -> bool {
        policy == SCHED_FIFO
    }

    /// Sets a policy's two kernel words through `set` (SCHED_SET's
    /// `what` and `value`) so that a failure leaves the policy as it was
    /// (k45-2; TheJat-WSL's review, mail 449): the priority first - the
    /// one a ceiling refuses, refused before anything changed - then the
    /// FIFO flag; and if the flag is refused, the priority it had (`was`,
    /// a level) put back. Not one step for a program watching between
    /// the two calls: it may see the new priority with the old flag - the
    /// flag only orders a thread among its equals, so for one slice at
    /// most. libc's sched_setscheduler and sched_setparam.
    pub fn set_policy_words<E>(was: u64, level: u64, fifo: bool, mut set: impl FnMut(u64, u64) -> Result<(), E>) -> Result<(), E> {
        set(PRIORITY, level)?;
        if let Err(error) = set(FIFO, u64::from(fifo)) {
            let _ = set(PRIORITY, was);
            return Err(error);
        }
        Ok(())
    }

    /// What a started program is given before its first instruction:
    /// a priority, and the FIFO flag with it.
    #[derive(Debug, PartialEq, Eq, Clone, Copy)]
    pub struct Given {
        pub priority: i64,
        pub fifo: bool,
    }

    /// Whether a process whose ceiling is `ceiling` may give `priority`
    /// (to itself, its threads or a process it started): the kernel's
    /// SCHED_SET rule, which libc's posix_spawn asks before it starts
    /// anything (EPERM then costs no child).
    pub fn within_ceiling(priority: i64, ceiling: i64) -> bool {
        priority >= ceiling
    }

    /// The priority (and FIFO flag) a program posix_spawn starts must
    /// be given before its first instruction, from the attributes'
    /// flags (POSIX_SPAWN_SETSCHEDULER `scheduler`,
    /// POSIX_SPAWN_SETSCHEDPARAM `param`), its policy and
    /// `sched_priority` (`posix`), and the caller's own priority and
    /// flag (`caller`, `caller_fifo`: its process's). POSIX:
    /// SETSCHEDULER gives the attributes' policy and priority;
    /// SETSCHEDPARAM alone the attributes' priority in the caller's
    /// policy; neither flag, the caller's policy and priority - the
    /// child inherits them. A new process starts at DEFAULT (the
    /// kernel's `Process`), so that is `current` for SETSCHEDULER - and
    /// Ok(None) when the answer is DEFAULT too: nothing to give, the
    /// start as without the flags. Err(InvalidArgument) for a policy or
    /// priority that is no use (posix_spawn's EINVAL).
    ///
    /// Neither flag (k45-k253-1): a fair caller's priority, its nice,
    /// the kernel gives the child already (it takes the priority of
    /// whoever made its image, K190 - libc does, at its priority now),
    /// so Ok(None) - no stopped start for it. A real-time caller's the
    /// kernel does not: it clamps the inherited priority to the child's
    /// ceiling, DEFAULT, so that the shell, which init runs at -5, does
    /// not start everything in real time (its programs are not started
    /// by posix_spawn). A C program that is in real time and starts one
    /// is another matter: POSIX's child inherits, so it is given the
    /// caller's priority and FIFO flag - within the caller's ceiling,
    /// as any priority it gives (libc asks it, `spawn_level`).
    ///
    /// SETSCHEDPARAM alone from a SCHED_OTHER caller (spawn-sched-2):
    /// the child keeps the caller's nice, as on Linux - glibc's child
    /// calls sched_setparam(0, param), which for SCHED_OTHER takes
    /// sched_priority 0 only and leaves the nice it inherited from its
    /// parent as it is. So the caller's priority is `current` there,
    /// and a niced caller's child is given that nice (`for_policy`'s
    /// "keeps a nice"); a real-time caller's priority is not a nice and
    /// `for_policy` ignores it for the real-time policies.
    pub fn spawned(scheduler: bool, param: bool, policy: i32, posix: i64, caller: i64, caller_fifo: bool) -> Result<Option<Given>, super::Error> {
        if !scheduler && !param {
            let realtime = self::posix(caller).is_some();
            return Ok(realtime.then_some(Given { priority: caller, fifo: caller_fifo }));
        }
        let (policy, current) = if scheduler { (policy, DEFAULT) } else { (policy_of(caller, caller_fifo), caller) };
        let priority = for_policy(policy, posix, current).ok_or(super::Error::InvalidArgument)?;
        // The flag only where it means something: in the real-time class.
        let fifo = fifo_of(policy) && self::posix(priority).is_some();
        Ok((priority != DEFAULT || fifo).then_some(Given { priority, fifo }))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn policies_give_their_priorities() {
            assert_eq!(for_policy(SCHED_OTHER, 0, 10), Some(10), "SCHED_OTHER keeps a nice");
            assert_eq!(for_policy(SCHED_OTHER, 0, -5), Some(DEFAULT), "and brings real time back to the default");
            assert_eq!(for_policy(SCHED_OTHER, 1, 0), None, "SCHED_OTHER takes 0 only");
            assert_eq!(for_policy(SCHED_RR, 99, 0), Some(HIGHEST));
            assert_eq!(for_policy(SCHED_FIFO, 1, 0), Some(REALTIME_LEAST));
            assert_eq!(for_policy(SCHED_FIFO, 0, 0), None);
            assert_eq!(for_policy(SCHED_RR, 100, 0), None);
            assert_eq!(for_policy(3, 0, 0), None, "SCHED_BATCH and the rest are unknown here");
            assert_eq!(policy_of(-1, false), SCHED_RR);
            assert_eq!(policy_of(0, false), SCHED_OTHER);
            assert_eq!(policy_of(LOWEST, false), SCHED_OTHER);
            // k45-k253-1: SCHED_FIFO reads back as itself.
            assert_eq!(policy_of(-1, true), SCHED_FIFO, "SCHED_FIFO reads back as set");
            assert_eq!(policy_of(HIGHEST, true), SCHED_FIFO);
            assert_eq!(policy_of(0, true), SCHED_OTHER, "the flag means nothing outside real time");
            assert!(fifo_of(SCHED_FIFO) && !fifo_of(SCHED_RR) && !fifo_of(SCHED_OTHER));
        }

        fn given(priority: i64) -> Option<Given> {
            Some(Given { priority, fifo: false })
        }

        #[test]
        fn posix_spawn_scheduling_attributes() {
            // SETSCHEDULER: the attributes' policy and priority.
            assert_eq!(spawned(true, false, SCHED_RR, 50, DEFAULT, false), Ok(realtime(50).and_then(given)));
            assert_eq!(spawned(true, true, SCHED_FIFO, 1, DEFAULT, false), Ok(Some(Given { priority: REALTIME_LEAST, fifo: true })));
            // SCHED_OTHER 0 is what a new process has anyway: no stop.
            assert_eq!(spawned(true, false, SCHED_OTHER, 0, -10, true), Ok(None));
            // From a real-time caller too: SETSCHEDULER is the attributes' policy, not the caller's.
            assert_eq!(spawned(true, true, SCHED_OTHER, 0, HIGHEST, false), Ok(None));
            assert_eq!(spawned(true, false, SCHED_OTHER, 5, DEFAULT, false), Err(crate::Error::InvalidArgument));
            assert_eq!(spawned(true, false, 9, 0, DEFAULT, false), Err(crate::Error::InvalidArgument));
            assert_eq!(spawned(true, false, SCHED_RR, 0, DEFAULT, false), Err(crate::Error::InvalidArgument));
            // SETSCHEDPARAM alone: the caller's policy, the attributes' priority
            // (the attributes' policy is not looked at).
            assert_eq!(spawned(false, true, SCHED_RR, 0, DEFAULT, false), Ok(None), "a SCHED_OTHER caller: 0 is right");
            assert_eq!(spawned(false, true, SCHED_RR, 50, 10, false), Err(crate::Error::InvalidArgument), "and 50 is not");
            assert_eq!(spawned(false, true, SCHED_OTHER, 50, -3, false), Ok(realtime(50).and_then(given)), "a real-time caller: 50 is");
            assert_eq!(spawned(false, true, SCHED_OTHER, 0, -3, false), Err(crate::Error::InvalidArgument), "and 0 is not");
            // k45-k253-1: a SCHED_FIFO caller's policy is SCHED_FIFO.
            assert_eq!(
                spawned(false, true, SCHED_RR, 50, -3, true),
                Ok(Some(Given { priority: realtime(50).unwrap(), fifo: true })),
                "SETSCHEDPARAM alone from a SCHED_FIFO caller: SCHED_FIFO"
            );
            // spawn-sched-2: SETSCHEDPARAM 0 alone from a niced SCHED_OTHER
            // caller keeps its nice, as Linux's sched_setparam in the child;
            // a non-zero priority stays EINVAL. SETSCHEDULER is unchanged:
            // the attributes' SCHED_OTHER 0 is the default, and the kernel
            // gives the child its starter's nice (K190), as Linux keeps it.
            assert_eq!(spawned(false, true, SCHED_OTHER, 0, 5, false), Ok(given(5)), "a niced caller's child keeps nice 5");
            assert_eq!(spawned(false, true, SCHED_RR, 0, LOWEST, false), Ok(given(LOWEST)), "the attributes' policy is not looked at");
            assert_eq!(spawned(false, true, SCHED_OTHER, 1, 5, false), Err(crate::Error::InvalidArgument), "SCHED_OTHER takes 0 only");
            assert_eq!(spawned(true, true, SCHED_OTHER, 0, 5, false), Ok(None), "SETSCHEDULER: the attributes' SCHED_OTHER 0");
        }

        #[test]
        fn a_refused_policy_changes_nothing() {
            // k45-2 (mail 449's nit): set_policy's two words, failure-atomic.
            let run = |refuse: u64| {
                let mut words = [7u64, 0u64]; // PRIORITY's level, FIFO
                let mut calls = 0;
                let result = set_policy_words(7, 3, true, |what, value| {
                    calls += 1;
                    if what == refuse && calls <= 2 {
                        return Err(what);
                    }
                    words[if what == PRIORITY { 0 } else { 1 }] = value;
                    Ok(())
                });
                (result, words)
            };
            assert_eq!(run(99), (Ok(()), [3, 1]), "both set");
            assert_eq!(run(PRIORITY), (Err(PRIORITY), [7, 0]), "the priority refused: nothing changed, the flag not tried");
            assert_eq!(run(FIFO), (Err(FIFO), [7, 0]), "the flag refused: the priority put back");
        }

        #[test]
        fn a_started_program_inherits_its_starters_policy() {
            // k45-k253-1: neither flag, whatever the attributes hold - the
            // caller's policy and priority (POSIX's inheritance).
            assert_eq!(spawned(false, false, 77, 500, -10, false), Ok(given(-10)), "a SCHED_RR caller's child is SCHED_RR at its priority");
            assert_eq!(
                spawned(false, false, SCHED_OTHER, 0, REALTIME_LEAST, true),
                Ok(Some(Given { priority: REALTIME_LEAST, fifo: true })),
                "a SCHED_FIFO caller's child is SCHED_FIFO"
            );
            assert_eq!(spawned(false, false, SCHED_RR, 50, HIGHEST, true), Ok(Some(Given { priority: HIGHEST, fifo: true })));
            // A fair caller's priority the kernel gives already (K190):
            // nothing to give, no stopped start.
            assert_eq!(spawned(false, false, SCHED_FIFO, 50, DEFAULT, false), Ok(None));
            assert_eq!(spawned(false, false, SCHED_FIFO, 50, 7, false), Ok(None), "a niced caller: the kernel's inheritance");
            assert_eq!(spawned(false, false, SCHED_FIFO, 50, LOWEST, true), Ok(None), "the flag outside real time is nothing to give");
        }

        #[test]
        fn the_ceiling_rule() {
            assert!(within_ceiling(DEFAULT, DEFAULT));
            assert!(within_ceiling(LOWEST, DEFAULT));
            assert!(!within_ceiling(REALTIME_LEAST, DEFAULT), "real time above the default ceiling");
            assert!(within_ceiling(HIGHEST, HIGHEST));
        }

        #[test]
        fn posix_realtime_priorities_map_onto_the_class() {
            assert_eq!(realtime(REALTIME_MIN), Some(REALTIME_LEAST), "1 is the least real-time priority");
            assert_eq!(realtime(REALTIME_MAX), Some(HIGHEST), "99 the most");
            assert_eq!(realtime(0), None);
            assert_eq!(realtime(100), None);
            for posix in REALTIME_MIN..REALTIME_MAX {
                let (this, next) = (realtime(posix).unwrap(), realtime(posix + 1).unwrap());
                assert!((HIGHEST..=REALTIME_LEAST).contains(&this), "{posix} stays in the class");
                assert!(next <= this, "a bigger POSIX number is never less important");
            }
        }

        #[test]
        fn each_kernel_priority_reads_back_as_a_number_that_sets_it() {
            for priority in HIGHEST..=REALTIME_LEAST {
                let posix = posix(priority).unwrap();
                assert_eq!(realtime(posix), Some(priority), "{priority} read back as {posix}");
                assert!(posix == REALTIME_MIN || realtime(posix - 1) != Some(priority), "the least such number");
            }
            assert_eq!(posix(0), None, "the fair class is not real-time");
            assert_eq!(posix(LOWEST), None);
        }
    }
}

/// MEMORY_PROTECT's `access`.
pub mod access {
    /// No access: any touch faults (SIGSEGV), and system calls refuse
    /// the memory (BadAddress).
    pub const NONE: u64 = 0;
    /// Read only: a write faults.
    pub const READ: u64 = 1;
    /// Read and write.
    pub const READ_WRITE: u64 = 2;
    /// Read and run, never written (jit-1, the user's option A for code
    /// made at run time - a JIT's: LLVM's for llvmpipe and lavapipe, a
    /// browser's JavaScript). Only with the jit handle, which the kernel
    /// offers init ("jit") and init serves only to programs whose
    /// manifest says `uses jit`; libc finds it by that name. Only for
    /// reserved memory - never a memory object, a file's mapping, a late
    /// image - and only from read or read and write: a writable page is
    /// made read-only on every CPU first, then code, its instruction
    /// cache made right (AArch64, RISC-V, LoongArch). One way: the page
    /// never becomes writable, read-only or out of reach again - only
    /// unmapping the reservation ends it. A page not yet touched when it
    /// is made code is zeros, and stays out of the CPU's reach for
    /// running (a fetch there faults): only what the program wrote
    /// before is code.
    pub const READ_EXECUTE: u64 = 3;
    /// Frozen (webkit-1): added to NONE or READ - and to nothing else -
    /// it makes the pages out of reach, or read-only, for good: what
    /// Linux and Darwin do to JavaScriptCore's configuration once it is
    /// set up (WTF's `permanentlyFreezePages`). One way, as code is: a
    /// frozen page may afterwards only be frozen again with the same
    /// access or less (READ|FROZEN to NONE|FROZEN); anything else asked
    /// for it - the same access without FROZEN, READ_WRITE, READ for a
    /// page frozen out of reach, READ_EXECUTE with or without the jit
    /// handle - is AccessDenied, and so is freezing a page that is
    /// code. A reservation holding a frozen page cannot be unmapped or
    /// have its pages discarded (MEMORY_UNMAP, MEMORY_DISCARD:
    /// AccessDenied): its address space is never handed out again while
    /// the process lives. Pages already touched keep their bytes. A
    /// program's writable image pages may be frozen too (MEMORY_PROTECT
    /// says which), at most `FROZEN_IMAGE_MAX` ranges of them
    /// (OutOfMemory past it; ranges side by side with the same access
    /// count as one). A debugger (debug's WRITE) may still write a
    /// frozen page's bytes, as it writes code: the page's access does
    /// not change.
    pub const FROZEN: u64 = 1 << 8;
    /// The most separate frozen ranges of a program's image.
    pub const FROZEN_IMAGE_MAX: usize = 16;

    /// Whether `access` is one MEMORY_PROTECT takes: one of the four, or
    /// NONE or READ with FROZEN.
    pub const fn valid(access: u64) -> bool {
        matches!(access, NONE | READ | READ_WRITE | READ_EXECUTE) || access == NONE | FROZEN || access == READ | FROZEN
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn frozen_goes_only_with_none_or_read() {
            for access in [NONE, READ, READ_WRITE, READ_EXECUTE, FROZEN, READ | FROZEN] {
                assert!(valid(access), "{access:#x}");
            }
            for access in [4, READ_WRITE | FROZEN, READ_EXECUTE | FROZEN, FROZEN << 1, FROZEN | 4, 1 << 63, u64::MAX] {
                assert!(!valid(access), "{access:#x}");
            }
            assert_eq!(FROZEN, 0x100, "the bit agreed with the other lane (mailbox 713)");
        }
    }
}

/// MEMORY_RESERVE's `flags` (webkit-1): bit 0 writable, bits 8-15 the
/// log2 of the alignment (`ALIGN_SHIFT`), 0 there for the kernel's own
/// choice - a page, or 2 MiB for a reservation of 64 MiB or more (big
/// pages). An alignment asked for is at least that choice: a smaller
/// one still gets it. Every other bit is InvalidArgument, as is an
/// alignment below a page of 4 KiB (log2 12) or above 64 GiB (log2
/// 36). Before webkit-1 the argument was `writable`, 0 or 1: those two
/// values mean what they meant, and an older kernel refuses the rest.
pub mod reserve {
    /// Readable and writable; without it, read-only.
    pub const WRITABLE: u64 = 1;
    /// Where the alignment's log2 starts.
    pub const ALIGN_SHIFT: u32 = 8;
    /// The alignment's bits.
    pub const ALIGN_MASK: u64 = 0xFF << ALIGN_SHIFT;
    /// The smallest alignment that may be asked for, as a log2: 4 KiB.
    pub const ALIGN_LOG2_MIN: u32 = 12;
    /// The largest, as a log2: 64 GiB, RESERVE_MAX - WebKit's Gigacage,
    /// one 64 GiB reservation on a 64 GiB boundary.
    pub const ALIGN_LOG2_MAX: u32 = 36;

    /// What `flags` asks for.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Reserve {
        pub writable: bool,
        /// The alignment in bytes, a power of two; 0 for the kernel's
        /// own choice.
        pub align: u64,
    }

    /// `flags` read strictly: None for a bit outside the two fields, or
    /// an alignment out of range.
    pub const fn decode(flags: u64) -> Option<Reserve> {
        if flags & !(WRITABLE | ALIGN_MASK) != 0 {
            return None;
        }
        let log2 = ((flags & ALIGN_MASK) >> ALIGN_SHIFT) as u32;
        let align = if log2 == 0 {
            0
        } else if log2 >= ALIGN_LOG2_MIN && log2 <= ALIGN_LOG2_MAX {
            1u64 << log2
        } else {
            return None;
        };
        Some(Reserve { writable: flags & WRITABLE != 0, align })
    }

    /// The flags for `writable` memory aligned to `align` bytes (0: the
    /// kernel's choice); None for an alignment that is not a power of
    /// two from 4 KiB to 64 GiB.
    pub const fn encode(writable: bool, align: u64) -> Option<u64> {
        let log2 = if align == 0 {
            0
        } else if align.is_power_of_two() && align.trailing_zeros() >= ALIGN_LOG2_MIN && align.trailing_zeros() <= ALIGN_LOG2_MAX {
            align.trailing_zeros() as u64
        } else {
            return None;
        };
        Some(log2 << ALIGN_SHIFT | if writable { WRITABLE } else { 0 })
    }

    /// Whether a reservation of `size` bytes on a multiple of `align`
    /// can lie in `area` at all, with a page of `page` bytes (a power of
    /// two) after it left unmapped, as the kernel places one - size
    /// rounded up to pages, nothing wrapping. False for a size of 0 or
    /// an alignment that is not a power of two. Used by the kernel for
    /// its own mapping area: an alignment or size the CPU's cannot hold
    /// is InvalidArgument, not OutOfMemory.
    pub const fn fits(area: &core::ops::Range<u64>, size: u64, align: u64, page: u64) -> bool {
        if size == 0 || !align.is_power_of_two() || !page.is_power_of_two() {
            return false;
        }
        let Some(rounded) = size.checked_add(page - 1) else { return false };
        let rounded = rounded & !(page - 1);
        let Some(start) = area.start.checked_add(align - 1) else { return false };
        let start = start & !(align - 1);
        let Some(end) = start.checked_add(rounded) else { return false };
        let Some(guarded) = end.checked_add(page) else { return false };
        guarded <= area.end
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::layout::{SV39, W32, W64};
        use crate::RESERVE_MAX;

        const GIB: u64 = 1 << 30;

        #[test]
        fn the_old_values_mean_what_they_meant() {
            assert_eq!(decode(0), Some(Reserve { writable: false, align: 0 }));
            assert_eq!(decode(1), Some(Reserve { writable: true, align: 0 }));
        }

        #[test]
        fn every_alignment_from_4_kib_to_64_gib_goes_both_ways() {
            for log2 in ALIGN_LOG2_MIN..=ALIGN_LOG2_MAX {
                for writable in [false, true] {
                    let flags = encode(writable, 1 << log2).unwrap();
                    assert_eq!(flags, (log2 as u64) << 8 | writable as u64);
                    assert_eq!(decode(flags), Some(Reserve { writable, align: 1 << log2 }), "{log2}");
                }
            }
            assert_eq!(encode(true, 0), Some(1));
            assert_eq!(encode(false, 64 * GIB), Some(36 << 8));
        }

        #[test]
        fn anything_else_is_refused() {
            // Bits outside the fields, one at a time.
            for bit in (1..8).chain(16..64) {
                assert_eq!(decode(1 << bit), None, "bit {bit}");
                assert_eq!(decode(1 << bit | 1 | 12 << 8), None, "bit {bit} with a valid alignment");
            }
            // Alignments out of range: 1 to 11, 37 to 255.
            for log2 in (1..ALIGN_LOG2_MIN as u64).chain(ALIGN_LOG2_MAX as u64 + 1..=255) {
                assert_eq!(decode(log2 << 8), None, "log2 {log2}");
                assert_eq!(decode(log2 << 8 | 1), None, "log2 {log2}, writable");
            }
            assert_eq!(decode(u64::MAX), None);
            for align in [1, 2, 2048, 4095, 4097, 3 << 12, 128 * GIB, 1 << 63, u64::MAX] {
                assert_eq!(encode(true, align), None, "{align:#x}");
            }
        }

        /// The Gigacage's reservation (64 GiB on 64 GiB) fits the PC's
        /// and AArch64's 96 TiB; the 32-bit layouts hold neither that
        /// size nor that alignment - refused, not wrapped. RISC-V 64's
        /// 160 GiB area (64 GiB to 224 GiB) holds one such reservation.
        #[test]
        fn what_each_layout_holds() {
            let page = 4096;
            assert!(fits(&W64.mapping_area, RESERVE_MAX, 64 * GIB, page));
            assert!(fits(&W64.mapping_area, RESERVE_MAX, 64 * GIB, 64 << 10), "with 64 KiB pages too");
            assert!(fits(&SV39.mapping_area, RESERVE_MAX, 64 * GIB, page));
            assert!(!fits(&SV39.mapping_area, RESERVE_MAX, 256 * GIB, page), "past its end");
            assert!(!fits(&SV39.mapping_area, 200 * GIB, page, page), "more than it has");
            assert!(!fits(&W32.mapping_area, page, 64 * GIB, page), "32 bits: the alignment is past the end");
            assert!(!fits(&W32.mapping_area, 4 * GIB, page, page), "32 bits: the size");
            assert!(!fits(&W32.mapping_area, RESERVE_MAX, 0, page));
            assert!(fits(&W32.mapping_area, 256 << 20, 256 << 20, page), "a 256 MiB boundary inside 0x4000_0000..0x7000_0000");
            assert!(!fits(&W32.mapping_area, 768 << 20, page, page), "all of it, with no room for the guard");
            assert!(fits(&W32.mapping_area, (768 << 20) - page, page, page), "all of it but the guard");
        }

        #[test]
        fn nothing_wraps() {
            let top = u64::MAX - 0xFFF..u64::MAX;
            assert!(!fits(&top, 4096, 4096, 4096));
            assert!(!fits(&(0..u64::MAX), u64::MAX, 4096, 4096), "size rounded past the end");
            assert!(!fits(&(0..u64::MAX), u64::MAX - 4096, 4096, 4096), "the guard past the end");
            assert!(!fits(&(1..1 << 62), 4096, 1 << 63, 4096), "the aligned start past the end");
            assert!(!fits(&(u64::MAX - 100..u64::MAX), 4096, 4096, 4096), "rounding the start up wraps");
            assert!(!fits(&(0..u64::MAX), 0, 4096, 4096), "nothing");
            assert!(!fits(&(0..u64::MAX), 4096, 3, 4096));
        }
    }
}

/// The most RANDOM gives in one call.
pub const RANDOM_MAX: u64 = 1 << 20;

/// The smallest signal stack: room for the context the kernel pushes
/// and libc's floating-point save, with a little to run C in (POSIX's
/// MINSIGSTKSZ is 2048 on Linux x86_64; TheTaaJ's AArch64 save is
/// bigger).
pub const SIGNAL_STACK_MIN: u64 = 4096;

/// A program's main stack (the kernel's elf.rs and process.rs; libc's
/// pthread_getattr_np reads it from here): it ends just below `TOP`, and
/// is `DEFAULT` bytes, or what the program's PT_GNU_STACK header asks
/// for - at least `MIN` and at most `MAX`, rounded up to whole pages:
/// `size` rounds to the smallest page; the kernel and libc then round
/// that up to the machine's page (k161-pagesize-2).
///
/// `TOP` and `MAX` are per address width (K175, k175-4), as `USER_END`
/// is: a program built for a 32-bit CPU reads the 32-bit ones.
pub mod stack {
    /// `user_space::NATIVE.stack_top`: 128 TiB less 64 KiB on the PC,
    /// AArch64 and LoongArch; 256 GiB less 64 KiB on RISC-V 64
    /// (k169-sv39-1).
    #[cfg(target_pointer_width = "64")]
    pub const TOP: u64 = crate::user_space::NATIVE.stack_top;
    /// 32 bits: 64 KiB below `USER_END` (0x8000_0000).
    #[cfg(target_pointer_width = "32")]
    pub const TOP: u64 = 0x7FFF_0000;
    /// The least stack a program gets when it asks for one: 64 KiB.
    pub const MIN: u64 = 64 << 10;
    /// The stack a program gets when it does not ask: 8 MiB, as on Linux.
    pub const DEFAULT: u64 = 8 << 20;
    /// The most stack a program may ask for: 1 GiB - of address space;
    /// only the pages it touches take memory.
    #[cfg(target_pointer_width = "64")]
    pub const MAX: u64 = 1 << 30;
    /// 32 bits: 128 MiB, so that the lowest stack - `TOP` lowered by
    /// all of `SHIFT_MAX`, then `MAX` deep - still ends above
    /// `MAPPING_AREA` (a test below says so).
    #[cfg(target_pointer_width = "32")]
    pub const MAX: u64 = 128 << 20;
    /// How far below `TOP` ASLR (K25, the kernel's process.rs) may move
    /// a new process's stack: 64 MiB, on every width.
    pub const SHIFT_MAX: u64 = 64 << 20;

    /// The stack a program whose PT_GNU_STACK header says `wanted`
    /// bytes (0: no header, or no size) gets; None above MAX.
    pub const fn size(wanted: u64) -> Option<u64> {
        if wanted > MAX {
            None
        } else if wanted == 0 {
            Some(DEFAULT)
        } else {
            let pages = (wanted + 4095) & !4095;
            Some(if pages > MIN { pages } else { MIN })
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_stack_a_program_gets() {
            assert_eq!(size(0), Some(DEFAULT), "not asked: the default");
            assert_eq!(size(100), Some(MIN), "a little: at least MIN");
            assert_eq!(size(MIN + 1), Some(MIN + 4096), "whole pages");
            assert_eq!(size(MAX), Some(MAX));
            assert_eq!(size(MAX + 1), None, "too much");
            assert!(TOP % 4096 == 0 && TOP - MAX > 0);
        }

        #[test]
        fn the_stack_stays_above_the_mapping_area() {
            for (top, max, mappings) in [
                (0x0000_7FFF_FFFF_0000u64, 1u64 << 30, crate::layout::W64.mapping_area),
                (0x7FFF_0000, 128 << 20, crate::layout::W32.mapping_area),
            ] {
                // The lowest stack, with its guard page under it.
                let lowest = top - SHIFT_MAX - max - 4096;
                assert!(lowest >= mappings.end, "{top:#x}: a stack down to {lowest:#x} reaches the mapping area's end {:#x}", mappings.end);
            }
            assert_eq!(TOP, crate::layout::NATIVE.stack_top);
            assert_eq!(MAX, crate::layout::NATIVE.stack_max);
        }
    }
}

/// The longest alarm: a year.
pub const ALARM_MAX: u64 = 366 * 24 * 3600 * 1_000_000_000;

/// Signals: the kernel interrupting a program, as on Unix. The numbers
/// are Linux's (libc's signal.h has them all).
///
/// The kernel knows little of what a program does with one: only the
/// two masks and the entry signal_setup gave it. A caught signal is
/// delivered at `entry` - the program's own code, libc's trampoline -
/// on the stack the program was using, below what it had there: the
/// kernel writes a `Context` (the registers as they were) and starts
/// `entry(signal, context)` with the stack pointer at the context, and
/// the signal's `Info` - who sent it and why - right above the context
/// (sigqueue-1). When the handler is done, signal_return(context) puts everything
/// back. Floating-point registers are the trampoline's to save: the
/// kernel never touches them on the way.
pub mod signal {
    pub const SIGHUP: u64 = 1;
    pub const SIGINT: u64 = 2;
    pub const SIGQUIT: u64 = 3;
    pub const SIGILL: u64 = 4;
    pub const SIGTRAP: u64 = 5;
    pub const SIGABRT: u64 = 6;
    pub const SIGBUS: u64 = 7;
    pub const SIGFPE: u64 = 8;
    pub const SIGKILL: u64 = 9;
    pub const SIGUSR1: u64 = 10;
    pub const SIGSEGV: u64 = 11;
    pub const SIGUSR2: u64 = 12;
    pub const SIGPIPE: u64 = 13;
    pub const SIGALRM: u64 = 14;
    pub const SIGTERM: u64 = 15;
    pub const SIGCHLD: u64 = 17;
    pub const SIGCONT: u64 = 18;
    pub const SIGSTOP: u64 = 19;
    /// The terminal's stop key (Ctrl+Z), and a background job's read
    /// from or write to the terminal (K45).
    pub const SIGTSTP: u64 = 20;
    pub const SIGTTIN: u64 = 21;
    pub const SIGTTOU: u64 = 22;
    pub const SIGURG: u64 = 23;
    pub const SIGWINCH: u64 = 28;
    /// The highest signal number: a mask is 64 bits, and bit 0 is none.
    pub const MAX: u64 = 63;

    pub const fn bit(signal: u64) -> u64 {
        1 << signal
    }

    /// Signals that do nothing unless caught (POSIX's "ignore" default).
    /// SIGCONT is here too: what it does - continue a stopped process -
    /// it does whether caught, ignored or not (K45).
    pub const IGNORED_BY_DEFAULT: u64 = bit(SIGCHLD) | bit(SIGCONT) | bit(SIGURG) | bit(SIGWINCH);

    /// Signals whose default stops the process (K45, job control): its
    /// threads held at their way back to the program until SIGCONT.
    /// SIGSTOP is never caught or ignored, as SIGKILL; the other three
    /// may be. A system process (SPAWN_SYSTEM) is never stopped.
    pub const STOPPED_BY_DEFAULT: u64 = bit(SIGSTOP) | bit(SIGTSTP) | bit(SIGTTIN) | bit(SIGTTOU);

    /// Never caught, ignored, held or blocked: SIGKILL and SIGSTOP (and
    /// bit 0, which is no signal).
    pub const UNBLOCKABLE: u64 = bit(SIGKILL) | bit(SIGSTOP) | 1;

    /// The exit codes of processes signals ended: SIGNALLED - n for
    /// signal n, below the kernel's other codes (KILLED, STOPPED). Not
    /// 128 + n, the number a Unix shell shows: a program may exit with
    /// 130 itself, and whoever waits must be able to tell the two apart
    /// (waitpid's WIFSIGNALED).
    pub const SIGNALLED: i64 = -1100;

    pub const fn exit_code(signal: u64) -> i64 {
        SIGNALLED - signal as i64
    }

    /// The signal that ended a process with exit code `code`, if one did.
    pub const fn of_exit_code(code: i64) -> Option<u64> {
        if code < SIGNALLED && code >= SIGNALLED - MAX as i64 {
            Some((SIGNALLED - code) as u64)
        } else {
            None
        }
    }

    /// A signal's name, as C's <signal.h> spells it.
    pub fn name(signal: u64) -> &'static str {
        const NAMES: [&str; 32] = [
            "", "SIGHUP", "SIGINT", "SIGQUIT", "SIGILL", "SIGTRAP", "SIGABRT", "SIGBUS", "SIGFPE", "SIGKILL", "SIGUSR1",
            "SIGSEGV", "SIGUSR2", "SIGPIPE", "SIGALRM", "SIGTERM", "SIGSTKFLT", "SIGCHLD", "SIGCONT", "SIGSTOP", "SIGTSTP",
            "SIGTTIN", "SIGTTOU", "SIGURG", "SIGXCPU", "SIGXFSZ", "SIGVTALRM", "SIGPROF", "SIGWINCH", "SIGIO", "SIGPWR",
            "SIGSYS",
        ];
        NAMES.get(signal as usize).copied().filter(|name| !name.is_empty()).unwrap_or("a real-time signal")
    }

    /// signal_send's handle for "this process".
    pub const SELF: u64 = u64::MAX;

    /// The registers of the code a signal interrupted, as the kernel
    /// saves them on its stack. `registers` holds, on x86_64: rax, rbx,
    /// rcx, rdx, rsi, rdi, rbp, r8 to r15 (16); on AArch64: x0 to x30;
    /// on RISC-V: x1 to x31 (x2, the stack pointer, also in `sp`).
    /// `flags` is RFLAGS or SPSR; 0 on RISC-V, which has none a program
    /// may set. On s390x r0 to r15, and the PSW's mask in `flags`. The
    /// bytes are in the CPU's order (k172-4): the kernel writes them,
    /// libc's C reads them as a C structure - on a big-endian CPU,
    /// little-endian bytes would be every word swapped.
    #[repr(C)]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct Context {
        pub registers: [u64; 31],
        pub sp: u64,
        pub pc: u64,
        pub flags: u64,
        /// The signal, for the handler's information.
        pub signal: u64,
        /// Keeps the size a multiple of 16: the stack stays aligned.
        pub reserved: u64,
    }

    impl Context {
        pub const fn zeroed() -> Context {
            Context { registers: [0; 31], sp: 0, pc: 0, flags: 0, signal: 0, reserved: 0 }
        }

        pub fn to_bytes(&self) -> [u8; CONTEXT_SIZE] {
            let mut bytes = [0u8; CONTEXT_SIZE];
            let rest = [self.sp, self.pc, self.flags, self.signal, self.reserved];
            let words = self.registers.iter().chain(&rest);
            for (slot, word) in bytes.chunks_exact_mut(8).zip(words) {
                slot.copy_from_slice(&word.to_ne_bytes());
            }
            bytes
        }

        pub fn from_bytes(bytes: &[u8]) -> Option<Context> {
            if bytes.len() != CONTEXT_SIZE {
                return None;
            }
            let mut words = bytes.chunks_exact(8).map(|w| u64::from_ne_bytes(w.try_into().unwrap_or([0; 8])));
            let mut context = Context::zeroed();
            for register in &mut context.registers {
                *register = words.next()?;
            }
            context.sp = words.next()?;
            context.pc = words.next()?;
            context.flags = words.next()?;
            context.signal = words.next()?;
            context.reserved = words.next()?;
            Some(context)
        }
    }

    pub const CONTEXT_SIZE: usize = 36 * 8;
    const _: () = assert!(core::mem::size_of::<Context>() == CONTEXT_SIZE && CONTEXT_SIZE % 16 == 0);
    // The same place for every field on 32 bits as on 64 (K175): checked
    // by every build, so building abi for i686, whose u64 is aligned to
    // 4, proves it (`make check-i686`). Only the size and the places are
    // the ABI; the alignment differs (4 on i686) and the kernel puts the
    // context at a 16-byte boundary anyway.
    const _: () = {
        use core::mem::offset_of;
        assert!(offset_of!(Context, registers) == 0);
        assert!(offset_of!(Context, sp) == 31 * 8);
        assert!(offset_of!(Context, pc) == 32 * 8);
        assert!(offset_of!(Context, flags) == 33 * 8);
        assert!(offset_of!(Context, signal) == 34 * 8);
        assert!(offset_of!(Context, reserved) == 35 * 8);
    };

    /// How far below the interrupted stack pointer the context goes:
    /// x86_64's "red zone", 128 bytes a function may use below its stack
    /// pointer without moving it, is left alone.
    pub const STACK_SKIP: u64 = 128;

    /// The real-time signals (sigqueue-1): Linux's numbers from 34, as
    /// glibc and musl give SIGRTMIN, up to MAX - 63 here, Linux's 64 being
    /// past a 64-bit mask whose bit 0 is no signal. Each send of one is
    /// queued, its own delivery with its own info, the lowest number
    /// first; a standard signal sent again while pending is one, its
    /// first info kept. Their default ends the program.
    pub const RTMIN: u64 = 34;
    pub const RTMAX: u64 = MAX;
    /// Their bits.
    pub const REALTIME: u64 = !((1 << RTMIN) - 1);

    pub const fn is_realtime(signal: u64) -> bool {
        signal >= RTMIN && signal <= RTMAX
    }

    /// The most real-time signals one process may have waiting, queued
    /// (Linux's RLIMIT_SIGPENDING; POSIX asks for at least 32): a send
    /// past it fails with QueueFull, EAGAIN to C - unless its code is 0
    /// or more (kill's SI_USER, the kernel's own): those are never
    /// refused (SIGNAL_SEND).
    pub const QUEUE_MAX: usize = 64;

    /// Who sent a signal and why: what a handler installed with
    /// SA_SIGINFO, and sigwaitinfo, are told (C's siginfo_t, which libc
    /// fills from it). The kernel writes one at every delivery, right
    /// above the `Context` - at `context + CONTEXT_SIZE` - and SIGNAL_TAKE
    /// writes one where it is asked to. `pid` and `uid` are the
    /// sender's, filled by the kernel for a signal from another process
    /// (SIGNAL_QUEUE): a sender cannot choose them. 0 for the kernel's
    /// own. `uid` is 0 while processes have no users of their own.
    /// In the CPU's byte order, as the `Context` below it (k172-4): libc's
    /// C reads both as C structures.
    #[repr(C)]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct Info {
        pub signal: u32,
        /// One of the `code` values: SI_USER, SI_QUEUE, ..., CLD_EXITED, ...
        pub code: i32,
        pub pid: u32,
        pub uid: u32,
        /// SIGCHLD's: the exit code (CLD_EXITED, its low 8 bits), or the
        /// signal that ended, stopped or continued the child.
        pub status: i64,
        /// sigqueue's value (C's union sigval): 0 for a signal sent
        /// without one.
        pub value: u64,
    }

    pub const INFO_SIZE: usize = 32;
    const _: () = assert!(core::mem::size_of::<Info>() == INFO_SIZE && INFO_SIZE % 16 == 0);
    // As Context's (K175). `status` follows four 4-byte fields, so it is
    // at 16 whether an i64 is aligned to 8 or, on i686, to 4; a field
    // added before it that is not a multiple of 8 would move it on one
    // and not the other, and stop this build.
    const _: () = {
        use core::mem::offset_of;
        assert!(offset_of!(Info, signal) == 0);
        assert!(offset_of!(Info, code) == 4);
        assert!(offset_of!(Info, pid) == 8);
        assert!(offset_of!(Info, uid) == 12);
        assert!(offset_of!(Info, status) == 16);
        assert!(offset_of!(Info, value) == 24);
    };

    /// si_code's values, Linux's numbers.
    pub mod code {
        /// Sent by kill or SIGNAL_SEND.
        pub const SI_USER: i32 = 0;
        /// Sent by the kernel itself: an alarm, the terminal's keys, a
        /// fault.
        pub const SI_KERNEL: i32 = 0x80;
        /// Sent by sigqueue, with a value.
        pub const SI_QUEUE: i32 = -1;
        /// A timer's (timer_create).
        pub const SI_TIMER: i32 = -2;
        /// Sent to one thread (pthread_kill, raise).
        pub const SI_TKILL: i32 = -6;
        /// SIGCHLD's: the child exited, a signal ended it (dumped: never
        /// said - nothing is dumped), it was stopped, or continued.
        pub const CLD_EXITED: i32 = 1;
        pub const CLD_KILLED: i32 = 2;
        pub const CLD_DUMPED: i32 = 3;
        pub const CLD_STOPPED: i32 = 5;
        pub const CLD_CONTINUED: i32 = 6;
    }

    /// Whether a program may send another process a signal with `code`
    /// (SIGNAL_QUEUE): only those below 0, and not SI_TKILL - the
    /// codes 0 and above say the kernel or kill sent it, SI_TKILL that
    /// a thread of the process itself did. Linux's rule.
    pub const fn may_send(code: i32) -> bool {
        code < 0 && code != code::SI_TKILL
    }

    impl Info {
        pub const fn none() -> Info {
            Info { signal: 0, code: 0, pid: 0, uid: 0, status: 0, value: 0 }
        }

        /// `signal` from the kernel itself (SI_KERNEL).
        pub const fn kernel(signal: u64) -> Info {
            Info { signal: signal as u32, code: code::SI_KERNEL, pid: 0, uid: 0, status: 0, value: 0 }
        }

        /// `signal` sent by process `pid` with kill (SI_USER).
        pub const fn user(signal: u64, pid: u64) -> Info {
            Info { signal: signal as u32, code: code::SI_USER, pid: pid as u32, uid: 0, status: 0, value: 0 }
        }

        /// SIGCHLD (or the signal a watcher asked for) for child `pid`,
        /// which ended with exit code `exit`: CLD_KILLED with the signal
        /// for one a signal ended - or the one Unix would have ended it
        /// by, as libc's waitpid says: SIGSEGV for a fault the kernel
        /// killed it for, SIGKILL for process_kill, SIGPIPE for no
        /// reader - else CLD_EXITED with the code's low 8 bits.
        pub const fn child_ended(signal: u64, pid: u64, exit: i64) -> Info {
            let killed_by = match exit {
                crate::KILLED => SIGSEGV,
                crate::STOPPED => SIGKILL,
                crate::NO_READER => SIGPIPE,
                _ => match of_exit_code(exit) {
                    Some(signal) => signal,
                    None => 0,
                },
            };
            let (code, status) = if killed_by != 0 { (code::CLD_KILLED, killed_by as i64) } else { (code::CLD_EXITED, exit & 0xff) };
            Info { signal: signal as u32, code, pid: pid as u32, uid: 0, status, value: 0 }
        }

        /// SIGCHLD for child `pid`, stopped by `by` (CLD_STOPPED) or, with
        /// `by` SIGCONT, continued (CLD_CONTINUED).
        pub const fn child_job(pid: u64, by: u64) -> Info {
            let code = if by == SIGCONT { code::CLD_CONTINUED } else { code::CLD_STOPPED };
            Info { signal: SIGCHLD as u32, code, pid: pid as u32, uid: 0, status: by as i64, value: 0 }
        }

        pub fn to_bytes(&self) -> [u8; INFO_SIZE] {
            let mut bytes = [0u8; INFO_SIZE];
            bytes[0..4].copy_from_slice(&self.signal.to_ne_bytes());
            bytes[4..8].copy_from_slice(&self.code.to_ne_bytes());
            bytes[8..12].copy_from_slice(&self.pid.to_ne_bytes());
            bytes[12..16].copy_from_slice(&self.uid.to_ne_bytes());
            bytes[16..24].copy_from_slice(&self.status.to_ne_bytes());
            bytes[24..32].copy_from_slice(&self.value.to_ne_bytes());
            bytes
        }

        pub fn from_bytes(bytes: &[u8]) -> Option<Info> {
            if bytes.len() != INFO_SIZE {
                return None;
            }
            let word = |at: usize| u64::from_ne_bytes(bytes[at..at + 8].try_into().unwrap_or([0; 8]));
            let half = |at: usize| u32::from_ne_bytes(bytes[at..at + 4].try_into().unwrap_or([0; 4]));
            Some(Info { signal: half(0), code: half(4) as i32, pid: half(8), uid: half(12), status: word(16) as i64, value: word(24) })
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn an_info_goes_through_bytes_and_back() {
            let info = Info { signal: 40, code: code::SI_QUEUE, pid: 7, uid: 0, status: -3, value: 0x1234_5678_9abc };
            assert_eq!(Info::from_bytes(&info.to_bytes()), Some(info));
            assert_eq!(Info::from_bytes(&info.to_bytes()[1..]), None);
            // C's view (libc's signal.c reads these offsets).
            assert_eq!(&info.to_bytes()[4..8], &(-1i32).to_le_bytes());
            assert_eq!(&info.to_bytes()[24..32], &0x1234_5678_9abcu64.to_le_bytes());
        }

        #[test]
        fn codes_a_program_may_send() {
            assert!(may_send(code::SI_QUEUE));
            assert!(may_send(code::SI_TIMER));
            assert!(!may_send(code::SI_USER), "kill's code is the kernel's to give");
            assert!(!may_send(code::SI_TKILL), "a thread of the target's own");
            assert!(!may_send(code::SI_KERNEL));
            assert!(!may_send(code::CLD_EXITED));
        }

        #[test]
        fn a_childs_news() {
            let exited = Info::child_ended(SIGCHLD, 9, 300);
            assert_eq!((exited.code, exited.status, exited.pid), (code::CLD_EXITED, 300 & 0xff, 9));
            let killed = Info::child_ended(SIGCHLD, 9, exit_code(SIGTERM));
            assert_eq!((killed.code, killed.status), (code::CLD_KILLED, SIGTERM as i64));
            assert_eq!(Info::child_ended(SIGCHLD, 9, crate::KILLED).status, SIGSEGV as i64);
            assert_eq!(Info::child_ended(SIGCHLD, 9, crate::STOPPED).status, SIGKILL as i64);
            assert_eq!(Info::child_ended(SIGCHLD, 9, crate::NO_READER).status, SIGPIPE as i64);
            assert_eq!(Info::child_job(9, SIGTSTP).code, code::CLD_STOPPED);
            assert_eq!(Info::child_job(9, SIGCONT).code, code::CLD_CONTINUED);
        }

        #[test]
        fn the_real_time_range() {
            assert!(!is_realtime(33) && is_realtime(RTMIN) && is_realtime(RTMAX) && !is_realtime(MAX + 1));
            assert_eq!(REALTIME, (RTMIN..=RTMAX).fold(0, |mask, signal| mask | bit(signal)));
            assert_eq!(REALTIME & UNBLOCKABLE, 0);
        }

        #[test]
        fn a_context_goes_through_bytes_and_back() {
            let mut context = Context::zeroed();
            for (n, register) in context.registers.iter_mut().enumerate() {
                *register = 0x1111 * n as u64;
            }
            context.sp = 0x7fff_0000;
            context.pc = 0x40_1234;
            context.flags = 0x246;
            context.signal = SIGINT;
            let bytes = context.to_bytes();
            assert_eq!(Context::from_bytes(&bytes), Some(context));
            assert_eq!(Context::from_bytes(&bytes[1..]), None);
            // The layout C sees: sp right after the 31 registers, then pc.
            assert_eq!(&bytes[31 * 8..32 * 8], &0x7fff_0000u64.to_le_bytes());
            assert_eq!(&bytes[32 * 8..33 * 8], &0x40_1234u64.to_le_bytes());
        }

        /// K175: the structures as they lie in memory are their encodings,
        /// byte for byte - so a 32-bit program, whose layouts the build's
        /// offset assertions pin to these, reads what the kernel wrote.
        #[test]
        fn the_memory_image_is_the_encoding() {
            extern crate std;
            let mut context = Context::zeroed();
            for (n, register) in context.registers.iter_mut().enumerate() {
                *register = 0x0101_0101_0101_0101 * (n as u64 + 1);
            }
            (context.sp, context.pc, context.flags, context.signal, context.reserved) = (32, 33, 34, 35, 36);
            // SAFETY: Context is repr(C), all u64s: no padding to read.
            let image = unsafe { core::slice::from_raw_parts((&raw const context).cast::<u8>(), CONTEXT_SIZE) };
            assert_eq!(image, &context.to_bytes()[..]);

            let info = Info { signal: 17, code: -6, pid: 0x0102_0304, uid: 5, status: -1, value: 0x1122_3344_5566_7788 };
            // SAFETY: Info is repr(C) with no padding (the offsets above).
            let image = unsafe { core::slice::from_raw_parts((&raw const info).cast::<u8>(), INFO_SIZE) };
            let mut expected = std::vec::Vec::new();
            for field in [&17u32.to_le_bytes()[..], &(-6i32).to_le_bytes(), &0x0102_0304u32.to_le_bytes(), &5u32.to_le_bytes(), &(-1i64).to_le_bytes(), &0x1122_3344_5566_7788u64.to_le_bytes()] {
                expected.extend_from_slice(field);
            }
            assert_eq!(image, &expected[..]);
        }

        #[test]
        fn defaults() {
            assert_eq!(exit_code(SIGINT), -1102);
            assert_eq!(of_exit_code(exit_code(SIGINT)), Some(SIGINT));
            assert_eq!(of_exit_code(exit_code(MAX)), Some(MAX));
            assert_eq!(of_exit_code(130), None, "a program's own exit(130)");
            assert_eq!(of_exit_code(crate::STOPPED), None);
            assert_eq!(of_exit_code(SIGNALLED), None);
            assert_eq!(name(SIGSEGV), "SIGSEGV");
            assert_ne!(IGNORED_BY_DEFAULT & bit(SIGCHLD), 0);
            assert_eq!(IGNORED_BY_DEFAULT & (bit(SIGINT) | bit(SIGKILL) | bit(SIGSEGV)), 0);
            // K45: the stop signals stop, and nothing both stops and is
            // ignored; their names are C's.
            assert_eq!(IGNORED_BY_DEFAULT & STOPPED_BY_DEFAULT, 0);
            assert_eq!(STOPPED_BY_DEFAULT & (bit(SIGKILL) | bit(SIGCONT)), 0);
            assert_eq!([SIGTSTP, SIGTTIN, SIGTTOU].map(name), ["SIGTSTP", "SIGTTIN", "SIGTTOU"]);
            assert_eq!(UNBLOCKABLE & STOPPED_BY_DEFAULT, bit(SIGSTOP));
        }
    }
}

/// The clocks the CLOCK call reads.
pub mod clock {
    /// Since the system started; never set, never goes back.
    pub const MONOTONIC: u64 = 0;
    /// Since 1 January 1970, UTC: the machine's real-time clock at boot
    /// plus the time since. A machine without one reads boot as 1970.
    pub const REALTIME: u64 = 1;
    /// The CPU time the calling process has used, all its threads
    /// together: the time they were on a CPU, user mode and system calls
    /// alike (journal entry 114). Counted when a thread leaves a CPU and
    /// at every tick, and read with the part now running added, so it is
    /// as fine as the other clocks. It is read from the CPU's counter, so
    /// a moment in which a host stops a virtual CPU counts to the thread
    /// that was on it.
    pub const PROCESS_CPU: u64 = 2;
    /// The CPU time of the process the call's second word names, a
    /// handle to it (J122): what clock::PROCESS_CPU would say in it, up
    /// to its threads' last switch or tick - all it ever used once it
    /// has ended (an exec's next self's included). Any handle to the
    /// process will do, as for waiting: whoever may wait for a process
    /// may know what it used. A parent reads it for a child it has
    /// waited for, before it lets the handle go: `times`' tms_cutime,
    /// getrusage's RUSAGE_CHILDREN, wait4's usage. WrongType for a
    /// handle that is no process.
    pub const PROCESS_CPU_OF: u64 = 3;

    /// CLOCK_SET's third word (ntp-slew-1): the time of day set to the
    /// second word, nanoseconds since 1970 - a jump (K156's, and what a
    /// 0 there always meant).
    pub const SET: u64 = 0;
    /// The time of day moved by the second word, an i64's bits in
    /// nanoseconds: slewed - taken in at 500 ppm, never going back - if
    /// it is at most 128 ms, else stepped. Answers SLEWED or STEPPED.
    pub const ADJUST: u64 = 1;
    pub const STEPPED: u64 = 0;
    pub const SLEWED: u64 = 1;
}

/// The most threads one process may have at once (THREAD_CREATE says
/// `OutOfMemory` past it). Each has a kernel stack of 60 KiB, which
/// stays the kernel's once made (kernel64's mm.rs says why): a bound on
/// what one program can take that way.
pub const THREADS_MAX: usize = 64;

/// The u64s process_spawn_image's request holds.
pub const SPAWN_REQUEST_WORDS: usize = 5;
/// PROCESS_PREPARE's request (J57): SPAWN_REQUEST_WORDS, then the handle
/// of the process to prepare for (its ticket).
pub const EXEC_REQUEST_WORDS: usize = SPAWN_REQUEST_WORDS + 1;
/// The largest program file process_spawn_image accepts: 512 MiB. The
/// file is read where it lies, in the memory object (copied first only
/// if someone else could change it), so the limit is a guard against a
/// nonsense size, not a measure of the kernel's own memory - the new
/// program's memory limit (MEMORY_LIMIT) is that. LLVM's tools are tens
/// of megabytes; rustc, LLVM linked in, about 200.
pub const PROGRAM_IMAGE_MAX: u64 = 512 << 20;

/// What a program learns from its parent besides its handles: the
/// argument of process_spawn, in RSI. Each flag says one more startup
/// handle is present; they come in the order of the flags' bits.
pub mod startup {
    /// Standard output: a channel to send what the program prints on,
    /// as `stream` messages. Whoever started the program decides what
    /// is at the other end - the screen, a file being written, another
    /// program - and the program prints the same way whichever it is.
    pub const STDOUT: u64 = 1 << 0;
    /// A channel holding the program's command line, in two messages.
    /// First its arguments, each followed by a zero byte (see
    /// `arguments`) - perhaps none, an empty message. Then the program
    /// itself, the same way: two words, the name it was started by (C's
    /// argv[0]: "ls", "tools/given") and its file, as a path from the
    /// root ("/ls", "/tools/given"), or nothing for a program built into
    /// the kernel image - what Linux tells a program in /proc/self/exe,
    /// so that it can find what it brings with it (clang its headers).
    /// The second message may be missing: a program started by anything
    /// but init has only the first.
    pub const ARGUMENTS: u64 = 1 << 1;
    /// The program's channel to the registry: where it asks, by name,
    /// for the services it was given - "files", say. Which names exist
    /// on it, and what each means, whoever started the program decided
    /// (the `registry` crate). A program with no services gets none.
    pub const SERVICES: u64 = 1 << 2;
    /// A channel holding one message: the directory the program was
    /// started in, as a path from the root - what its relative paths
    /// start from. Absent means the root. It is a name and nothing
    /// more: it lets the program reach no file it could not reach
    /// without it.
    pub const DIRECTORY: u64 = 1 << 3;
    /// Standard input: a channel to receive `stream` messages from.
    /// When the other end is closed and everything sent has been read,
    /// the input has ended. Absent means there is no input at all.
    pub const STDIN: u64 = 1 << 4;
    /// Standard error: a channel to send on, as standard output is -
    /// for what the program has to say that is not its result: that a
    /// file is not there, how it should have been called. It is a
    /// second output so that it can go somewhere else: when the result
    /// is sent to a file or to another program, the complaint still
    /// reaches whoever is watching. It is the screen unless
    /// ERROR_ELSEWHERE says otherwise.
    pub const STDERR: u64 = 1 << 5;
    /// Not a handle: standard input is the keyboard - a person, typing.
    /// The program gets a channel for its input as always (STDIN), but
    /// nothing is sent down it until the program asks: before it
    /// waits for input, it sends a `stream::WANT` back up the same
    /// channel, and whoever stands at the other end - the shell - then
    /// lets the next line typed go to it. So what is typed belongs to
    /// whoever is reading at the time, and a program that never reads
    /// takes nothing. Without this flag an input is a file or another
    /// program, which need no asking.
    pub const KEYBOARD: u64 = 1 << 6;
    /// Not a handle either: standard output is the screen. A program need not
    /// care, and should not; the runtime does two things differently
    /// for a screen. It copies what is printed to the kernel's debug
    /// log, so the serial line shows what the screen shows. And it
    /// gives up on a screen that takes nothing for a second, where on
    /// any other output it waits: text for a file must not be dropped.
    pub const SCREEN: u64 = 1 << 7;
    /// A channel holding the program's descriptors beyond 0, 1 and 2,
    /// one message each (`super::descriptors`): what a C program left
    /// open when it started this one - a file, a pipe's end - as Unix
    /// hands a child every descriptor not marked close-on-exec. Only
    /// C programs read it (libc); and only libc sends one.
    ///
    /// Bit 8, past the two flags that bring no handle: its handle comes
    /// last, after standard error's.
    pub const DESCRIPTORS: u64 = 1 << 8;
    /// A channel to imaged's "build-code" (k261-cargo-2, the second
    /// review's design): the one way a program loads an unsigned library
    /// (a Rust proc-macro, `dlopen` of a file in target/). Only init hands
    /// it, and only to the signed, dynamic /bin/rustc started on the
    /// channel `carried.build-code` means (`init::CARRY_CODE`) - never
    /// through the registry, so no namespace holds it and no program can
    /// hand it on: it comes with SEND alone, without DUPLICATE or
    /// TRANSFER. Its handle comes after DESCRIPTORS' (and before GROUP's,
    /// which is always last).
    pub const CODE: u64 = 1 << 12;
    /// The flags that each stand for one startup handle: the ones
    /// below the two that do not, DESCRIPTORS and CODE. (GROUP brings one
    /// too, always the last: see there.)
    pub const HANDLES: u64 = (KEYBOARD - 1) | DESCRIPTORS | CODE;
    /// No handle: the new program may write the kernel's log
    /// (call::DEBUG_WRITE, K111) - if its starter may, and asks for it
    /// here. The kernel's first process may; every other only so.
    pub const LOG: u64 = 1 << 9;
    /// A group of processes (call::SCHED_GROUP_CREATE, K100): the new
    /// program is put in it, and keeps the handle - to make groups of
    /// its own in it, for its children. Without it, a program goes
    /// beside whoever started it, in that one's group: no program leaves
    /// its group by starting another. Its handle is the last one handed
    /// over, whatever the other flags: not one of HANDLES, so a service
    /// whose grants are plain handles (no flags) finds them where they
    /// always were, and the group after them.
    pub const GROUP: u64 = 1 << 10;
    /// No handle: standard error (STDERR) is not the screen but a file
    /// or another program - the shell's `2> FILE`, or `2>&1` with the
    /// output so sent (J82, j82-shell-1). The runtime then writes it as
    /// it writes any output that is not the screen: it waits for room
    /// and never drops what is written (a file must not have holes), it
    /// does not copy it to the kernel's log, and it is not a terminal.
    /// Without the flag standard error is the screen, as it always was.
    pub const ERROR_ELSEWHERE: u64 = 1 << 11;
    /// The program was started by an exec (J57, PROCESS_EXEC): it took
    /// the place of the program before, with the same pid. Two words of
    /// that program's are at the top of its stack, `EXEC_WORDS` bytes
    /// below the page boundary above the stack pointer it starts with
    /// (which is that address minus the entry gap: 8 on x86-64, 16 on
    /// AArch64): the signal mask it had (PROCESS_EXEC's `blocked`), then
    /// the signals it ignored, which the kernel keeps ignored. The kernel
    /// itself holds the masked signals pending from the swap (POSIX:
    /// blocked signals stay pending across an exec) until the program's
    /// first SIGNAL_SETUP with an entry; the words are for the program's
    /// library to know its state. A high bit, clear of the others'
    /// (claimed in the mailbox, entry 154).
    pub const EXEC: u64 = 1 << 20;
    /// The bytes the kernel keeps at the top of an exec'd program's stack
    /// for those two words and two spare: 32, a multiple of 16.
    pub const EXEC_WORDS: u64 = 32;

    /// Not a flag: bits 32 to 39 say where a program's channel to the
    /// registry is when it was given one among handles of its own order,
    /// as a service is (its file's grants), not as SERVICES: 1 + its
    /// startup handle's number, 0 for none (k286-2). For its heap's
    /// "swap" (K208): `taaj::services()` still reads SERVICES alone, so
    /// what a service's own code finds there is unchanged. The kernel
    /// does not read it.
    pub const NAMES_AT_SHIFT: u32 = 32;
    pub const NAMES_AT_MASK: u64 = 0xff << NAMES_AT_SHIFT;

    /// The argument's NAMES_AT field for startup handle `handle`; 0 (none)
    /// if it is past what the field holds.
    pub const fn names_at(handle: u64) -> u64 {
        if handle < 255 {
            (handle + 1) << NAMES_AT_SHIFT
        } else {
            0
        }
    }

    /// The startup handle the NAMES_AT field of `flags` names, if any.
    pub const fn names_handle(flags: u64) -> Option<u64> {
        match (flags & NAMES_AT_MASK) >> NAMES_AT_SHIFT {
            0 => None,
            at => Some(at - 1),
        }
    }

    /// Which of the startup handles flag `flag` stands for (counting
    /// from 0), given the flags a program was started with - if it has
    /// that one at all. Handles come in the order of their flags' bits,
    /// and only the flags in HANDLES bring one.
    pub fn index(flags: u64, flag: u64) -> Option<u64> {
        (flags & flag != 0 && flag & HANDLES != 0).then(|| u64::from((flags & HANDLES & (flag - 1)).count_ones()))
    }
}

/// A program's descriptors beyond 0, 1 and 2, as its parent hands them
/// down (startup::DESCRIPTORS): one message per descriptor, on a
/// channel the parent fills and closes before the child starts.
///
///   [descriptor] [FILE] [flags, 4 bytes] [offset, 8 bytes] [path]
///                             + one handle: the file's own channel
///   [descriptor] [READ]       + one handle: a stream to read from
///   [descriptor] [WRITE]      + one handle: a stream to write to
///   [0]          [MOUNT] [path] + one handle: a directory, mounted
///   [0]          [MASK] [mask, 2 bytes]   no handle: the file mode mask
///   [descriptor] [PAIR] [flags]          + one handle: a socket pair's end
///   [descriptor] [SHM] [0] [mode, 4 bytes] + one handle: a memory object
///   [0]          [BATCH] [count] [length, 2 bytes, each] [entries]
///                             + one handle for each entry, in order
///
/// A PAIR is one end of a socket pair (webkit-1, design webkit.md §10):
/// its channel, with SEND, RECEIVE, DUPLICATE and TRANSFER; `flags` are
/// PAIR_*'s. An SHM is a shared memory object (shm_open(SHM_ANON),
/// memfd_create, or a named one, received as one with no name): the
/// object, with READ, DUPLICATE and TRANSFER, and WRITE only if the
/// descriptor writes; `mode` is what fstat says of it, 0o7777 at most.
/// A receiver refuses a PAIR or SHM handle without DUPLICATE (libc's
/// passing.rs keeps a copy with exactly the rights listed above). Its
/// size, id and whether it writes are not said: a receiver asks the
/// object (memory_info, a duplicate with WRITE), since a sender's word
/// for any of them could not be trusted. The byte after SHM is flags,
/// none yet: 0.
///
/// A BATCH carries up to SET_MAX entries in one message, each bringing
/// one handle - for a parent that hands down more descriptors than the
/// channel's queue holds messages (CHANNEL_QUEUE_MAX). Its entries are
/// any kind but MASK (no handle) and BATCH; they are laid out as
/// stream::RIGHTS lays out a message's (`Set`). A library from before it
/// cannot receive one (its room is for one handle) and stops there.
///
/// Decoding is strict: a flag bit not defined, a mode past 0o7777, a
/// length that is not the kind's, and the entry is none.
///
/// A MASK is not a descriptor either: the parent's umask (J122), which
/// a child starts with as POSIX says - sent only when it is not 022,
/// what a program that is told none starts with. A child's library
/// from before it drops the entry, as any kind it does not know.
///
/// A MOUNT is not a descriptor: it is one of the parent's mounts (J62,
/// a namespace per process: `taaj::files::Files::mounted`), handed down
/// with the descriptors because the same library reads both - a
/// directory's channel, seen at `path` in the child's namespace too.
///
/// A file is its channel to the file service (J60), which stays that
/// file through renames and removals; with it come where the parent had
/// got to and how it was opened, and the child's place moves on its own
/// from there. `path` is the name it was opened by, kept for what still
/// goes by name (fchdir). A pipe's end, or another stream, is a
/// channel: the handle itself goes down. Numbers are little-endian;
/// `flags` are open's (Linux's values); `path` is from the root.
pub mod descriptors {
    pub const FILE: u8 = 1;
    pub const READ: u8 = 2;
    pub const WRITE: u8 = 3;
    pub const MOUNT: u8 = 4;
    pub const MASK: u8 = 5;
    pub const PAIR: u8 = 6;
    pub const SHM: u8 = 7;
    pub const BATCH: u8 = 8;

    /// A PAIR's flags: its records are SOCK_SEQPACKET's (else it is a
    /// SOCK_STREAM pair's end) ...
    pub const PAIR_SEQPACKET: u8 = 1;
    /// ... it does not wait (O_NONBLOCK, a snapshot: from then on each
    /// program's own) ...
    pub const PAIR_NONBLOCK: u8 = 2;
    /// ... and it was shut for writing (shutdown(SHUT_WR)) where it
    /// came from: it sends nothing more.
    pub const PAIR_SHUT_WRITE: u8 = 4;
    /// Every flag a PAIR may carry; any other bit makes the entry bad.
    pub const PAIR_FLAGS: u8 = PAIR_SEQPACKET | PAIR_NONBLOCK | PAIR_SHUT_WRITE;

    /// The largest mode an SHM carries: the permission bits with
    /// set-user-ID, set-group-ID and sticky.
    pub const SHM_MODE_MAX: u32 = 0o7777;

    /// The most entries one message carries (a BATCH, a stream::RIGHTS
    /// record): one handle each, and a message has at most
    /// MESSAGE_HANDLES_MAX.
    pub const SET_MAX: usize = super::MESSAGE_HANDLES_MAX as usize;

    /// One descriptor, as a message says it.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Entry<'a> {
        /// An open file: its channel to the file service travels with
        /// the message (J60); the name it was opened by, where it had
        /// got to and its open flags are in it.
        File { descriptor: u8, flags: i32, offset: u64, path: &'a str },
        /// A stream end; its handle travels with the message.
        Read { descriptor: u8 },
        Write { descriptor: u8 },
        /// A directory mounted at `path` (from the root) in the
        /// parent's namespace; its channel travels with the message.
        Mount { path: &'a str },
        /// The parent's file mode mask (umask, J122): the permission
        /// bits, 0o777 at most. No handle comes with it.
        Mask { mask: u16 },
        /// A socket pair's end; its channel travels with the message.
        /// `flags` are PAIR_*'s, none other.
        Pair { descriptor: u8, flags: u8 },
        /// A shared memory object with no name; the object travels with
        /// the message. `mode` is SHM_MODE_MAX at most.
        Shm { descriptor: u8, mode: u32 },
    }

    impl<'a> Entry<'a> {
        /// The message, in `out`: its length, or None if it does not
        /// fit.
        pub fn encode(&self, out: &mut [u8]) -> Option<usize> {
            match *self {
                Entry::File { descriptor, flags, offset, path } => {
                    let length = 2 + 4 + 8 + path.len();
                    if length > out.len() {
                        return None;
                    }
                    out[0] = descriptor;
                    out[1] = FILE;
                    out[2..6].copy_from_slice(&flags.to_le_bytes());
                    out[6..14].copy_from_slice(&offset.to_le_bytes());
                    out[14..length].copy_from_slice(path.as_bytes());
                    Some(length)
                }
                Entry::Mount { path } => {
                    let length = 2 + path.len();
                    if length > out.len() {
                        return None;
                    }
                    out[0] = 0;
                    out[1] = MOUNT;
                    out[2..length].copy_from_slice(path.as_bytes());
                    Some(length)
                }
                Entry::Mask { mask } => {
                    if out.len() < 4 {
                        return None;
                    }
                    out[0] = 0;
                    out[1] = MASK;
                    out[2..4].copy_from_slice(&mask.to_le_bytes());
                    Some(4)
                }
                Entry::Read { descriptor } | Entry::Write { descriptor } => {
                    if out.len() < 2 {
                        return None;
                    }
                    out[0] = descriptor;
                    out[1] = if matches!(self, Entry::Read { .. }) { READ } else { WRITE };
                    Some(2)
                }
                // Nothing that would not decode is made: no flag but
                // PAIR_FLAGS', no mode past SHM_MODE_MAX.
                Entry::Pair { descriptor, flags } => {
                    if out.len() < 3 || flags & !PAIR_FLAGS != 0 {
                        return None;
                    }
                    out[..3].copy_from_slice(&[descriptor, PAIR, flags]);
                    Some(3)
                }
                Entry::Shm { descriptor, mode } => {
                    if out.len() < 7 || mode > SHM_MODE_MAX {
                        return None;
                    }
                    out[..3].copy_from_slice(&[descriptor, SHM, 0]);
                    out[3..7].copy_from_slice(&mode.to_le_bytes());
                    Some(7)
                }
            }
        }

        /// The same entry for descriptor `descriptor` (MOUNT and MASK,
        /// for none, stay as they are).
        pub fn with_descriptor(self, descriptor: u8) -> Entry<'a> {
            match self {
                Entry::File { flags, offset, path, .. } => Entry::File { descriptor, flags, offset, path },
                Entry::Read { .. } => Entry::Read { descriptor },
                Entry::Write { .. } => Entry::Write { descriptor },
                Entry::Pair { flags, .. } => Entry::Pair { descriptor, flags },
                Entry::Shm { mode, .. } => Entry::Shm { descriptor, mode },
                other @ (Entry::Mount { .. } | Entry::Mask { .. }) => other,
            }
        }

        /// Whether it would decode as itself once encoded: a FILE's or
        /// MOUNT's path from the root, no PAIR flag but PAIR_FLAGS', no SHM
        /// mode past SHM_MODE_MAX, no MASK past 0o777. A sender drops one
        /// that is not - the receiver would - before planning its messages.
        pub fn is_sound(&self) -> bool {
            match *self {
                Entry::File { path, .. } | Entry::Mount { path } => path.starts_with('/'),
                Entry::Mask { mask } => mask <= 0o777,
                Entry::Pair { flags, .. } => flags & !PAIR_FLAGS == 0,
                Entry::Shm { mode, .. } => mode <= SHM_MODE_MAX,
                Entry::Read { .. } | Entry::Write { .. } => true,
            }
        }

        /// How many bytes `encode` makes of it.
        pub fn encoded_len(&self) -> usize {
            match *self {
                Entry::File { path, .. } => 2 + 4 + 8 + path.len(),
                Entry::Mount { path } => 2 + path.len(),
                Entry::Mask { .. } => 4,
                Entry::Read { .. } | Entry::Write { .. } => 2,
                Entry::Pair { .. } => 3,
                Entry::Shm { .. } => 7,
            }
        }

        /// The entry a message says, or None if it says none - and
        /// whether it should have brought a handle (READ, WRITE).
        pub fn decode(message: &'a [u8]) -> Option<Entry<'a>> {
            let (&[descriptor, kind], rest) = message.split_first_chunk::<2>()?;
            match kind {
                FILE => {
                    let (flags, rest) = rest.split_first_chunk::<4>()?;
                    let (offset, path) = rest.split_first_chunk::<8>()?;
                    let path = core::str::from_utf8(path).ok().filter(|path| path.starts_with('/'))?;
                    Some(Entry::File { descriptor, flags: i32::from_le_bytes(*flags), offset: u64::from_le_bytes(*offset), path })
                }
                READ if rest.is_empty() => Some(Entry::Read { descriptor }),
                WRITE if rest.is_empty() => Some(Entry::Write { descriptor }),
                MOUNT if descriptor == 0 => {
                    let path = core::str::from_utf8(rest).ok().filter(|path| path.starts_with('/'))?;
                    Some(Entry::Mount { path })
                }
                MASK if descriptor == 0 => {
                    let mask = u16::from_le_bytes(*<&[u8; 2]>::try_from(rest).ok()?);
                    (mask <= 0o777).then_some(Entry::Mask { mask })
                }
                PAIR => match *rest {
                    [flags] if flags & !PAIR_FLAGS == 0 => Some(Entry::Pair { descriptor, flags }),
                    _ => None,
                },
                SHM => match *rest {
                    [0, a, b, c, d] => {
                        let mode = u32::from_le_bytes([a, b, c, d]);
                        (mode <= SHM_MODE_MAX).then_some(Entry::Shm { descriptor, mode })
                    }
                    _ => None,
                },
                _ => None,
            }
        }

        pub fn descriptor(&self) -> u8 {
            match *self {
                Entry::File { descriptor, .. }
                | Entry::Read { descriptor }
                | Entry::Write { descriptor }
                | Entry::Pair { descriptor, .. }
                | Entry::Shm { descriptor, .. } => descriptor,
                // Not a descriptor: 0, which no entry handed down is ever
                // for. (In a stream::RIGHTS record the byte means
                // nothing: 0 when sent, and ignored - read as 0 - when
                // received.)
                Entry::Mount { .. } | Entry::Mask { .. } => 0,
            }
        }

        /// Whether a handle comes with it: every kind but a MASK has one
        /// (a file its channel, since J60; a mount its directory's).
        pub fn has_handle(&self) -> bool {
            !matches!(self, Entry::Mask { .. })
        }
    }

    /// Entries that come in one message, each with one handle, the
    /// handles in the entries' order - after a head of the message's
    /// own (BATCH's two bytes, stream::RIGHTS's one):
    ///
    ///   [count] [length, 2 bytes, each] [entries] [rest]
    ///
    /// `count` is 1 to SET_MAX and is the number of handles the message
    /// brought; the lengths (little-endian) add up to no more than the
    /// message has. Whatever follows the entries is the rest: a RIGHTS
    /// record's data (a BATCH has none). That is all `decode` checks:
    /// each entry is read on its own (`entries`, each through
    /// `Entry::decode`), so that one that is bad can be dropped and the
    /// others kept.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct Set<'a> {
        count: usize,
        lengths: &'a [[u8; 2]],
        entries: &'a [u8],
        rest: &'a [u8],
    }

    impl<'a> Set<'a> {
        /// The set in `body` (the message after its head), which brought
        /// `handles` handles; None if the count or the lengths are not
        /// sound - then there is no telling where an entry, or the rest,
        /// starts.
        pub fn decode(body: &'a [u8], handles: usize) -> Option<Set<'a>> {
            let (&count, body) = body.split_first()?;
            let count = usize::from(count);
            if count == 0 || count > SET_MAX || count != handles {
                return None;
            }
            let (lengths, body) = body.split_at_checked(2 * count)?;
            let lengths = lengths.as_chunks::<2>().0;
            let total = lengths.iter().map(|&length| usize::from(u16::from_le_bytes(length))).sum::<usize>();
            let (entries, rest) = body.split_at_checked(total)?;
            Some(Set { count, lengths, entries, rest })
        }

        /// How many entries (and handles) it has: 1 to SET_MAX.
        pub fn len(&self) -> usize {
            self.count
        }

        /// Never: a set has one entry at least.
        pub fn is_empty(&self) -> bool {
            self.count == 0
        }

        /// The bytes of each entry, in order: `len()` of them.
        pub fn entries(&self) -> impl Iterator<Item = &'a [u8]> + 'a {
            let mut entries = self.entries;
            self.lengths.iter().map(move |&length| {
                // `decode` checked that the lengths fit.
                let (entry, after) = entries.split_at(usize::from(u16::from_le_bytes(length)));
                entries = after;
                entry
            })
        }

        /// What follows the entries.
        pub fn rest(&self) -> &'a [u8] {
            self.rest
        }

        /// How many bytes a set of `entries` with `rest` bytes after it
        /// takes, head not counted.
        pub fn length(entries: &[Entry<'_>], rest: usize) -> usize {
            1 + 2 * entries.len() + entries.iter().map(Entry::encoded_len).sum::<usize>() + rest
        }

        /// `head`, then the set of `entries`, then `rest`, in `out`: the
        /// message's length. None if it does not fit `out` or a message
        /// (MESSAGE_MAX), if there are none
        /// or more than SET_MAX entries, or if one is not `allowed` or
        /// would not decode as itself. A caller that must tell "too
        /// long" from the rest (EMSGSIZE, a batch planned by bytes)
        /// checks `length` against MESSAGE_MAX first; after that None is
        /// its own mistake.
        pub fn encode(head: &[u8], entries: &[Entry<'_>], allowed: fn(&Entry<'_>) -> bool, rest: &[u8], out: &mut [u8]) -> Option<usize> {
            let count = entries.len();
            // A length field is 2 bytes: an entry longer is not made.
            if count == 0 || count > SET_MAX || !entries.iter().all(|entry| allowed(entry) && entry.encoded_len() <= usize::from(u16::MAX)) {
                return None;
            }
            let length = head.len() + Self::length(entries, rest.len());
            if length > super::MESSAGE_MAX as usize {
                return None;
            }
            let out = out.get_mut(..length)?;
            out[..head.len()].copy_from_slice(head);
            out[head.len()] = count as u8;
            let mut at = head.len() + 1 + 2 * count;
            for (i, entry) in entries.iter().enumerate() {
                let n = entry.encode(&mut out[at..])?;
                // Only what reads back as itself: a FILE or MOUNT path
                // not from the root would arrive as a bad entry.
                if Entry::decode(&out[at..at + n]).as_ref() != Some(entry) {
                    return None;
                }
                let field = head.len() + 1 + 2 * i;
                out[field..field + 2].copy_from_slice(&(n as u16).to_le_bytes());
                at += n;
            }
            out[at..].copy_from_slice(rest);
            Some(length)
        }
    }

    /// How entries go down a descriptor channel that holds `room`
    /// messages before its reader starts (CHANNEL_QUEUE_MAX, less any
    /// sent first - a MASK): the first `singles` one message each, as a
    /// library from before BATCH reads them, then the rest in batches, in
    /// order (a mount over an earlier one depends on it). Singles go first
    /// and batches only for what does not fit, so an old child loses only
    /// the overflow. Each batch holds up to SET_MAX entries and fits a
    /// message.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Plan {
        /// How many entries go alone, from the first.
        pub singles: usize,
        /// Where each batch ends (exclusive), in order; `batches` of them.
        ends: [usize; super::CHANNEL_QUEUE_MAX],
        batches: usize,
    }

    impl Plan {
        /// The plan for `entries` in `room` messages; None if they cannot
        /// fit, or one that must go in a batch may not (`Batch::allows`).
        pub fn new(entries: &[Entry<'_>], room: usize) -> Option<Plan> {
            let room = room.min(super::CHANNEL_QUEUE_MAX);
            // The most singles that leave room for the rest in batches,
            // each batch packed as full as it goes (for runs in order,
            // the fewest batches).
            (0..=entries.len().min(room)).rev().find_map(|singles| {
                let mut plan = Plan { singles, ends: [0; super::CHANNEL_QUEUE_MAX], batches: 0 };
                let mut start = singles;
                while start < entries.len() {
                    if singles + plan.batches >= room {
                        return None;
                    }
                    let mut end = start;
                    while end < entries.len() && end - start < SET_MAX && Batch::length(&entries[start..=end]) <= super::MESSAGE_MAX as usize {
                        end += 1;
                    }
                    if end == start || !entries[start..end].iter().all(Batch::allows) {
                        return None;
                    }
                    plan.ends[plan.batches] = end;
                    plan.batches += 1;
                    start = end;
                }
                Some(plan)
            })
        }

        /// The entries of each batch, in order, as ranges of the list.
        pub fn batches(&self) -> impl Iterator<Item = core::ops::Range<usize>> + '_ {
            let starts = core::iter::once(self.singles).chain(self.ends[..self.batches].iter().copied());
            starts.zip(self.ends[..self.batches].iter().copied()).map(|(start, end)| start..end)
        }

        /// How many messages it takes.
        pub fn messages(&self) -> usize {
            self.singles + self.batches
        }
    }

    /// A BATCH message: `[0] [BATCH]`, then a `Set` with nothing after
    /// it. Its sender is the trusted parent, so every kind with a handle
    /// may come in it - MOUNT too.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct Batch<'a>(Set<'a>);

    impl<'a> Batch<'a> {
        /// The head of a BATCH message.
        pub const HEAD: [u8; 2] = [0, BATCH];

        /// Whether an entry may come in a batch: any with a handle.
        pub fn allows(entry: &Entry<'_>) -> bool {
            entry.has_handle()
        }

        /// The batch `message` is, having brought `handles` handles; None
        /// if it is not one, or its set is not sound, or bytes follow
        /// the entries.
        pub fn decode(message: &'a [u8], handles: usize) -> Option<Batch<'a>> {
            let set = Set::decode(message.strip_prefix(&Self::HEAD)?, handles)?;
            set.rest().is_empty().then_some(Batch(set))
        }

        /// The batch of `entries`, in `out`: its length. None if it does
        /// not fit, or `Set::encode` refuses it (a caller planning by
        /// bytes checks `length` first).
        pub fn encode(entries: &[Entry<'_>], out: &mut [u8]) -> Option<usize> {
            Set::encode(&Self::HEAD, entries, Self::allows, &[], out)
        }

        /// How many bytes a batch of `entries` takes.
        pub fn length(entries: &[Entry<'_>]) -> usize {
            Self::HEAD.len() + Set::length(entries, 0)
        }

        /// How many entries (and handles) it has.
        pub fn len(&self) -> usize {
            self.0.len()
        }

        /// Never: a batch has one entry at least.
        pub fn is_empty(&self) -> bool {
            self.0.is_empty()
        }

        /// Each entry, in order with its handle: None for one that does
        /// not decode or may not come in a batch.
        pub fn entries(&self) -> impl Iterator<Item = Option<Entry<'a>>> + 'a {
            self.0.entries().map(|bytes| Entry::decode(bytes).filter(Self::allows))
        }
    }
}

/// A stream: bytes in order, in messages, on a channel. What standard
/// output and standard input carry.
///
///   [DATA] [bytes]
///
/// A message may hold any number of bytes up to DATA_MAX, and where one
/// message ends means nothing - a reader must not expect a line, or a
/// whole anything, per message. The end of the stream is the sender
/// closing its end. A message that does not start with DATA is not
/// part of the stream: the display, which takes text as a stream, has
/// other messages of its own.
///
/// A SOCK_SEQPACKET socket pair's end carries RIGHTS records too:
/// data with descriptors (`RIGHTS`, `Rights`).
///
/// One message goes the other way, from the reader to the sender, and
/// only when the sender is a keyboard (`startup::KEYBOARD`):
///
///   [WANT]
///
/// "I am about to wait for input." A file is sent whether or not it is
/// asked for; a person's typing is not, because it may be meant for
/// someone else - the shell, if the program is not reading.
pub mod stream {
    /// The same byte as display::TEXT: text for the screen is a stream.
    pub const DATA: u8 = super::display::TEXT;

    /// On a SOCK_SEQPACKET pair's end (webkit-1, design webkit.md §10):
    /// a record with descriptors, as sendmsg's SCM_RIGHTS sends them:
    ///
    ///   [RIGHTS] [count] [length, 2 bytes, each] [entries] [data]
    ///
    /// That is a `descriptors::Set` of 1 to SET_MAX entries, each bringing
    /// one handle in order, then the record's data. Only kinds that bring
    /// one handle and are a descriptor come in one: FILE, READ, WRITE,
    /// PAIR, SHM (never MOUNT, MASK or BATCH). A FILE decodes here, but
    /// that is no permission: libc refuses one from a peer (its channel
    /// and path are the sender's word, §10).
    /// An entry's descriptor byte means nothing here. Not the same byte
    /// as DATA, as libc's pair shutdown (0x53), as WANT, UNWANT,
    /// UNWANTED or GIVE_BACK.
    pub const RIGHTS: u8 = 0x52;

    /// A RIGHTS record, its head checked (`descriptors::Set::decode`);
    /// each entry read on its own.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct Rights<'a>(super::descriptors::Set<'a>);

    impl<'a> Rights<'a> {
        /// Whether an entry may come in a RIGHTS record.
        pub fn allows(entry: &super::descriptors::Entry<'_>) -> bool {
            use super::descriptors::Entry;
            matches!(entry, Entry::File { .. } | Entry::Read { .. } | Entry::Write { .. } | Entry::Pair { .. } | Entry::Shm { .. })
        }

        /// The record `message` is, having brought `handles` handles;
        /// None if it is not one or its head is not sound (count,
        /// lengths) - then where its data starts is not known.
        pub fn decode(message: &'a [u8], handles: usize) -> Option<Rights<'a>> {
            let (&RIGHTS, body) = message.split_first()? else { return None };
            super::descriptors::Set::decode(body, handles).map(Rights)
        }

        /// The record of `entries` and `data`, in `out`: its length.
        /// None if it does not fit, there are none or more than SET_MAX
        /// entries, or one may not come (`allows`) - or says a descriptor
        /// number other than 0: the sender's numbers are its own, not
        /// the peer's to learn. As `Set::encode`, a caller checks
        /// `length` against MESSAGE_MAX first.
        pub fn encode(entries: &[super::descriptors::Entry<'_>], data: &[u8], out: &mut [u8]) -> Option<usize> {
            super::descriptors::Set::encode(&[RIGHTS], entries, |entry| Self::allows(entry) && entry.descriptor() == 0, data, out)
        }

        /// How many bytes a record of `entries` and `data` bytes takes.
        pub fn length(entries: &[super::descriptors::Entry<'_>], data: usize) -> usize {
            1 + super::descriptors::Set::length(entries, data)
        }

        /// How many entries (and handles) it has.
        pub fn len(&self) -> usize {
            self.0.len()
        }

        /// Never: a record has one entry at least.
        pub fn is_empty(&self) -> bool {
            self.0.is_empty()
        }

        /// Each entry, in order with its handle: None for one that does
        /// not decode or may not come (`allows`). Its descriptor byte,
        /// the peer's to write, is ignored: every entry says 0.
        pub fn entries(&self) -> impl Iterator<Item = Option<super::descriptors::Entry<'a>>> + 'a {
            self.0.entries().map(|bytes| super::descriptors::Entry::decode(bytes).filter(Self::allows).map(|entry| entry.with_descriptor(0)))
        }

        /// The record's data.
        pub fn data(&self) -> &'a [u8] {
            self.0.rest()
        }
    }

    /// Most bytes in one message.
    pub const DATA_MAX: usize = super::MESSAGE_MAX as usize - 1;
    /// The bytes of data a stream channel (channel_flags::STREAM: a
    /// pipe's) holds at an end before a send is QueueFull: Linux's pipe's
    /// 64 KiB (pipe-capacity-1). A plain channel counts messages instead
    /// (CHANNEL_QUEUE_MAX), and so does a stream channel as well.
    pub const CAPACITY: usize = 64 << 10;
    /// From the reader: it is waiting for input.
    pub const WANT: u8 = 0x57;
    /// From the reader (k45-tty-1's review): it no longer waits - a WANT
    /// sent ahead (libc keeps one asked in a raw mode timed by VMIN and
    /// VTIME, so that keys typed are there when it looks) taken back, on
    /// a change of the mode or an exec. What was sent before it came
    /// stays sent; what is typed after it is kept for whoever asks next.
    /// Always answered with UNWANTED (k45-tty-1's second review): until
    /// then the reader counts its WANT as still asked, and asks no more.
    pub const UNWANT: u8 = 0x55;
    /// To the reader, on its input (k45-tty-1's second review):
    /// `[UNWANTED, ANSWER]` the answer to its UNWANT, `[UNWANTED, BG]`
    /// the shell's own taking back at `bg` - either after every DATA
    /// already sent for the WANT. A reader that still wants input asks
    /// again (WANT) - after the answer, if an UNWANT of its own is on its
    /// way - and one in the background is stopped by SIGTTIN then, as
    /// POSIX's read is (input's `asking` has the rules, tested).
    pub const UNWANTED: u8 = 0x75;
    /// UNWANTED's second byte: the answer to the reader's UNWANT.
    pub const UNWANTED_ANSWER: u8 = 1;
    /// UNWANTED's second byte: the shell's own, at `bg`.
    pub const UNWANTED_BG: u8 = 0;
    /// From the reader, before an exec (k45-tty-1's second review):
    /// GIVE_BACK, then bytes the shell sent it and nothing read, in order
    /// over as many messages as it takes, then GIVE_BACK alone to end
    /// them. The shell keeps them for this same input's next WANT (the
    /// program after the exec: the same pid, the same job) - never for
    /// its own prompt or another job, and dropped when the job ends - and
    /// only if they are the end of what it sent this input itself
    /// (k45-tty-1's third review: else any program could type for the
    /// shell, as Unix's TIOCSTI). At most GIVE_BACK_MAX bytes.
    pub const GIVE_BACK: u8 = 0x47;
    /// The most bytes one give-back holds (and the shell remembers of
    /// what it sent an input, to check one against).
    pub const GIVE_BACK_MAX: usize = 4096;

    /// On a shell's keys, from its terminal (K119): start a program, as
    /// the panel's menu asked - LAUNCH, then the program's name (letters,
    /// digits, '-', at most LAUNCH_NAME_MAX). Not typed: a key's bytes
    /// never begin with a zero byte followed by "launch".
    pub const LAUNCH: &[u8] = b"\0launch\0";
    pub const LAUNCH_NAME_MAX: usize = 32;

    /// A LAUNCH whose name starts with '+' (ui-polish-1): the program
    /// is a console one, to be started in a new terminal of its own -
    /// as `terminal --run NAME` typed. '+' is never in a name, so a
    /// LAUNCH is one or the other.
    pub const LAUNCH_IN_TERMINAL: u8 = b'+';

    /// The program a LAUNCH message names for a new terminal (its name
    /// after LAUNCH_IN_TERMINAL); None if it is not one.
    pub fn launched_in_terminal(message: &[u8]) -> Option<&str> {
        let name = message.strip_prefix(LAUNCH)?.strip_prefix(&[LAUNCH_IN_TERMINAL])?;
        let ok = !name.is_empty() && name.len() <= LAUNCH_NAME_MAX && name.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-');
        ok.then(|| core::str::from_utf8(name).ok()).flatten()
    }

    /// A LAUNCH whose name starts with '!' (desktop-basics-1): the
    /// desktop's own - one of DESKTOP_COMMANDS after it. The menu's power
    /// group: "poweroff", "reboot" or "suspend", which the shell does as
    /// if that command were typed (the same path to init, the same
    /// rights: the shell's); and "wallpaper", the kept wallpaper's setting
    /// changed, which the shell starts `wallpaper` for, as at boot. '!' is
    /// never in a program's name, so a LAUNCH is one or the other.
    pub const LAUNCH_DESKTOP: u8 = b'!';

    /// The words a LAUNCH_DESKTOP may carry.
    pub const DESKTOP_COMMANDS: [&str; 4] = ["poweroff", "reboot", "suspend", "wallpaper"];

    /// The word a LAUNCH message carries for the desktop (after
    /// LAUNCH_DESKTOP, one of DESKTOP_COMMANDS); None if it is not one.
    pub fn desktop_asked(message: &[u8]) -> Option<&'static str> {
        let word = message.strip_prefix(LAUNCH)?.strip_prefix(&[LAUNCH_DESKTOP])?;
        DESKTOP_COMMANDS.into_iter().find(|command| command.as_bytes() == word)
    }

    /// A LAUNCH whose name is an absolute path (desktop-basics-1): a
    /// menu entry or desktop icon that opens a folder or a file - the
    /// samples' folder - which the shell opens as a path Ctrl+clicked
    /// in the terminal is (OPEN: its program chosen by what the path is,
    /// the path an argument of its own, never a command line). The
    /// path keeps OPEN's rule, and fits the terminal's 64-byte LAUNCH:
    /// at most LAUNCH_PATH_MAX bytes.
    pub const LAUNCH_PATH_MAX: usize = 56;

    /// The path a LAUNCH message names (its name, when it starts with
    /// '/'); None if it is not one.
    pub fn launched_path(message: &[u8]) -> Option<&str> {
        let path = message.strip_prefix(LAUNCH)?;
        if path.len() > LAUNCH_PATH_MAX {
            return None;
        }
        let ok = path.len() > 1 && path[0] == b'/' && path.iter().all(|&b| b.is_ascii_graphic() && b != b'\'' && b != b'"' && b != b'\\');
        ok.then(|| core::str::from_utf8(path).ok()).flatten()
    }

    /// The program a LAUNCH message names; None if it is not one.
    pub fn launched(message: &[u8]) -> Option<&str> {
        let name = message.strip_prefix(LAUNCH)?;
        let ok = !name.is_empty() && name.len() <= LAUNCH_NAME_MAX && name.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-');
        ok.then(|| core::str::from_utf8(name).ok()).flatten()
    }

    /// On a shell's keys, from its terminal (K274): open a file, as a
    /// Ctrl+click on a path asked - OPEN, then the path: absolute, at
    /// most OPEN_PATH_MAX bytes, of the characters a path the terminal
    /// recognises is made of (no blank, no quote, no control). The
    /// shell chooses the program by what the path is. Not typed, as
    /// LAUNCH.
    pub const OPEN: &[u8] = b"\0open\0";
    pub const OPEN_PATH_MAX: usize = 200;

    /// On a shell's keys, from its terminal (K271): start another shell
    /// for a new tab or pane, and send its screen's receiving end and
    /// its keys' sending end back on this shell's screen, in a
    /// `display::PANE`. Not typed, as LAUNCH.
    /// PANE may carry a directory after it (term-18): the one the new
    /// shell starts in - a kept layout's pane where its shell was. As
    /// `pane_asked` takes it.
    pub const PANE: &[u8] = b"\0pane\0";

    /// The longest directory PANE and display::DIRECTORY carry (term-18).
    pub const DIRECTORY_MAX: usize = 240;

    /// A directory as PANE and display::DIRECTORY carry it (term-18):
    /// absolute, at most DIRECTORY_MAX bytes, UTF-8 with no control
    /// character. None if not.
    pub fn directory_of(bytes: &[u8]) -> Option<&str> {
        let text = core::str::from_utf8(bytes).ok()?;
        let ok = text.starts_with('/') && text.len() <= DIRECTORY_MAX && !text.chars().any(char::is_control);
        ok.then_some(text)
    }

    /// A PANE message read (term-18): None if it is not one; Some(None)
    /// for one with no directory, or with one `directory_of` refuses -
    /// the shell starts the new one where it is itself, as before.
    pub fn pane_asked(message: &[u8]) -> Option<Option<&str>> {
        let directory = message.strip_prefix(PANE)?;
        Some(if directory.is_empty() { None } else { directory_of(directory) })
    }

    /// On a shell's keys, from its terminal (term-20): the directory a
    /// kept layout's first pane was in. That pane's shell was started
    /// before the terminal read its settings, so it is told after: it
    /// goes there if it has run no line yet, and otherwise stays where
    /// it is. Not typed, as LAUNCH; the directory as `directory_of`
    /// takes it.
    pub const START_IN: &[u8] = b"\0start-in\0";

    /// A START_IN message's directory: None if the message is not one,
    /// or its directory is not one `directory_of` takes.
    pub fn start_in(message: &[u8]) -> Option<&str> {
        directory_of(message.strip_prefix(START_IN)?)
    }

    #[cfg(test)]
    mod directory_tests {
        use super::*;

        #[test]
        fn a_pane_carries_a_directory_only_if_it_is_a_clean_absolute_path() {
            assert_eq!(pane_asked(b"\0pane\0"), Some(None));
            assert_eq!(pane_asked(b"\0pane\0/home/a b"), Some(Some("/home/a b")));
            assert_eq!(pane_asked(b"\0pane\0relative"), Some(None));
            assert_eq!(pane_asked(b"\0pane\0/x\ny"), Some(None));
            // term-20: the first pane's directory, told after its start.
            assert_eq!(start_in(b"\0start-in\0/etc"), Some("/etc"));
            assert_eq!(start_in(b"\0start-in\0etc"), None);
            assert_eq!(start_in(b"\0start-in\0"), None);
            assert_eq!(start_in(b"\0pane\0/etc"), None);
            assert_eq!(pane_asked(b"\0pane\0/x\x1b[2J"), Some(None));
            assert_eq!(pane_asked(b"\0pane\0/x\xc2\x85"), Some(None), "a C1 control");
            assert_eq!(pane_asked(b"\0pane\0/\xff"), Some(None), "not UTF-8");
            assert_eq!(pane_asked(b"\0open\0/x"), None);
            let long = [b'a'; DIRECTORY_MAX];
            let mut path = alloc_free_path(&long);
            assert_eq!(directory_of(&path[..DIRECTORY_MAX]).map(str::len), Some(DIRECTORY_MAX));
            path[DIRECTORY_MAX] = b'a';
            assert_eq!(directory_of(&path[..DIRECTORY_MAX + 1]), None);
            assert_eq!(directory_of("/σοφία".as_bytes()), Some("/σοφία"));
        }

        fn alloc_free_path(rest: &[u8]) -> [u8; DIRECTORY_MAX + 1] {
            let mut path = [0u8; DIRECTORY_MAX + 1];
            path[0] = b'/';
            path[1..DIRECTORY_MAX].copy_from_slice(&rest[..DIRECTORY_MAX - 1]);
            path
        }
    }

    /// The path an OPEN message names; None if it is not one.
    pub fn opened(message: &[u8]) -> Option<&str> {
        let path = message.strip_prefix(OPEN)?;
        let ok = path.len() > 1 && path.len() <= OPEN_PATH_MAX && path[0] == b'/' && path.iter().all(|&b| b.is_ascii_graphic() && b != b'\'' && b != b'"' && b != b'\\');
        ok.then(|| core::str::from_utf8(path).ok()).flatten()
    }

    /// On a shell's keys, from its terminal in a raw mode (J85): LITERAL,
    /// then one key - Ctrl+C or Ctrl+D, and since k45-tty-1 Ctrl+\ and
    /// Ctrl+Z - that is a key for the program reading, not what it would
    /// be alone: one of the words below (SIGINT for "\x03", the end of
    /// the input for "\x04", ...). The shell, which
    /// hands the keys on, takes the mark off (`as_typed`). Not typed: a
    /// key's bytes never begin with a zero byte followed by "key".
    pub const LITERAL: &[u8] = b"\0key\0";

    /// The shell's words on its keys (K45, k45-tty-1): each sent alone by
    /// the terminal for whichever key `display::MODE`'s characters say -
    /// SIGINT, SIGQUIT and SIGTSTP for the foreground job, and the end of
    /// the input. A key with one of these bytes that is not the job's
    /// (in a raw mode, or with the job's key changed) comes LITERAL.
    pub const INTERRUPT: u8 = 0x03;
    pub const QUIT: u8 = 0x1c;
    pub const SUSPEND: u8 = 0x1a;
    pub const END: u8 = 0x04;
    /// Whether `byte` alone would be taken for one of the words.
    pub fn is_word(byte: u8) -> bool {
        matches!(byte, INTERRUPT | QUIT | SUSPEND | END)
    }

    /// On a shell's keys, from its terminal (K185, winch-1): the
    /// terminal's size changed - RESIZED, then the new columns and rows,
    /// each a u16 LE (as display::size_answer gives them), 1 at least.
    /// The terminal answers SIZE with the new size from then on; the
    /// shell sends SIGWINCH to its foreground job, whose programs ask
    /// SIZE again (TIOCGWINSZ), and at its prompt draws its line again
    /// if the new width needs it. Sent by `term` when a pane's cells
    /// change (its window resized, a split, zoom) and by an SSH session's
    /// pty on a window-change. Not typed, as LAUNCH.
    ///
    /// Never passed on to a program as keys: the shell hands keys on as
    /// DATA messages (`stream`), and a program's reader of a keyboard -
    /// taaj::Input, libc's - skips any message that does not start with
    /// DATA, so even one that reached it raw would be read as nothing.
    pub const RESIZED: &[u8] = b"\0resized\0";
    /// A RESIZED message's length.
    pub const RESIZED_LEN: usize = RESIZED.len() + 4;

    /// The RESIZED message for a terminal of `columns` by `rows`.
    pub fn resized_message(columns: u16, rows: u16) -> [u8; RESIZED_LEN] {
        let mut message = [0u8; RESIZED_LEN];
        message[..RESIZED.len()].copy_from_slice(RESIZED);
        message[RESIZED.len()..RESIZED.len() + 2].copy_from_slice(&columns.to_le_bytes());
        message[RESIZED.len() + 2..].copy_from_slice(&rows.to_le_bytes());
        message
    }

    /// From a program to its shell, on its keyboard input (k45-tty-1's
    /// review; on the input since its second review, so that the shell
    /// knows whose it is): the program set the mode and the characters -
    /// MODE_TOLD, then the long MODE message (`display::mode_message`) it
    /// sent its terminal. The shell keeps it with that program's job, and
    /// tells the terminal again when `fg` brings the job back after
    /// Ctrl+Z: a POSIX job-control shell's tcsetattr at a resume - the
    /// terminal was put back to the shell's own mode meanwhile.
    pub const MODE_TOLD: &[u8] = b"\0mode\0";
    /// A MODE_TOLD message's length.
    pub const MODE_TOLD_LEN: usize = MODE_TOLD.len() + super::display::MODE_LONG;

    /// The MODE_TOLD message for `mode`, a long MODE message.
    pub fn mode_told_message(mode: &[u8; super::display::MODE_LONG]) -> [u8; MODE_TOLD_LEN] {
        let mut message = [0u8; MODE_TOLD_LEN];
        message[..MODE_TOLD.len()].copy_from_slice(MODE_TOLD);
        message[MODE_TOLD.len()..].copy_from_slice(mode);
        message
    }

    /// The long MODE message a MODE_TOLD message carries; None if it is
    /// not one.
    pub fn mode_told(message: &[u8]) -> Option<[u8; super::display::MODE_LONG]> {
        let mode: [u8; super::display::MODE_LONG] = message.strip_prefix(MODE_TOLD)?.try_into().ok()?;
        super::display::mode_of_message(&mode)?;
        Some(mode)
    }

    /// The columns and rows a RESIZED message gives; None if it is not
    /// one - another length, or a 0.
    pub fn resized(message: &[u8]) -> Option<(u16, u16)> {
        match *message.strip_prefix(RESIZED)? {
            [c0, c1, r0, r1] => {
                let size = (u16::from_le_bytes([c0, c1]), u16::from_le_bytes([r0, r1]));
                (size.0 > 0 && size.1 > 0).then_some(size)
            }
            _ => None,
        }
    }

    #[cfg(test)]
    mod resized_tests {
        use super::*;

        #[test]
        fn a_resized_message_is_read_back_only_whole() {
            let message = resized_message(132, 43);
            assert_eq!(&message[..], b"\0resized\0\x84\0\x2b\0");
            assert_eq!(resized(&message), Some((132, 43)));
            assert_eq!(resized(&resized_message(u16::MAX, 1)), Some((u16::MAX, 1)));
            // Cut short, one byte more, a 0, another mark, typed text.
            for cut in 0..RESIZED_LEN {
                assert_eq!(resized(&message[..cut]), None, "{cut} bytes");
            }
            assert_eq!(resized(&[&message[..], b"x"].concat()), None);
            assert_eq!(resized(&resized_message(0, 24)), None);
            assert_eq!(resized(&resized_message(80, 0)), None);
            assert_eq!(resized(b"\0launch\0\x84\0\x2b\0"), None);
            assert_eq!(resized(b"resized\x84\0\x2b\0"), None);
            // Not any other mark either.
            assert!(launched(&message).is_none() && opened(&message).is_none() && pane_asked(&message).is_none() && start_in(&message).is_none());
            assert_eq!(as_typed(&message), &message[..]);
            // Not DATA: a stream's reader takes it for no part of it.
            assert_ne!(message[0], DATA);
        }
    }

    /// A piece of keys as the program reading is to have it: a LITERAL
    /// key's mark taken off, anything else as it is.
    pub fn as_typed(piece: &[u8]) -> &[u8] {
        match piece.strip_prefix(LITERAL) {
            Some(key) if key.len() == 1 => key,
            _ => piece,
        }
    }
}

/// How a program's arguments travel: each one followed by a zero byte.
///
/// The shell has already decided where one argument ends and the next
/// begins (quotes, spaces); this keeps that decision on the way to the
/// program. A zero byte after each - not between them - so that no
/// arguments (nothing) and one empty argument (a single zero) differ.
/// It is what C calls a string, and how Unix lays out `argv`: the one
/// byte that cannot be typed is the one that separates.
pub mod arguments {
    /// Lays `words` out in `out`; the length, or None if they do not
    /// fit or one of them has a zero byte in it.
    pub fn encode<'a>(words: impl Iterator<Item = &'a str>, out: &mut [u8]) -> Option<usize> {
        let mut at = 0;
        for word in words {
            let end = at + word.len();
            if end >= out.len() || word.as_bytes().contains(&0) {
                return None;
            }
            out[at..end].copy_from_slice(word.as_bytes());
            out[end] = 0;
            at = end + 1;
        }
        Some(at)
    }

    /// The arguments in `bytes`, in order. Bytes after the last zero -
    /// an argument that was cut off - are not one.
    pub fn decode(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
        let mut rest = bytes;
        core::iter::from_fn(move || {
            let end = rest.iter().position(|&byte| byte == 0)?;
            let (word, tail) = rest.split_at(end);
            rest = &tail[1..];
            Some(word)
        })
    }
}

/// Requests to init, from the shell: "start this program".
///
///   [kind] [flags] [name length] [name]
///   [directory length] [directory] [file length] [file] [arguments]
///
/// `kind` is BUILT_IN (a program in the kernel image, by name) or IMAGE
/// (the first handle is a memory object holding the program's file).
/// `flags` are startup flags, STDOUT, SERVICES, STDIN and STDERR: for each one
/// set, one more handle follows, in that order - the caller's own
/// handles, which it hands down to the new program. SCREEN may be set
/// with STDOUT, and brings no handle. init adds nothing of its own, so a
/// program can get no more than whoever asked for it holds.
/// `directory` is where the program is started: the caller's current
/// directory, as a path from the root ("" is the root). init passes it
/// on as it does the arguments, and does not look at it.
/// `file` is the program's file, as a path from the root ("/ls"), for
/// an IMAGE; for a program built in it is "". init tells the program
/// its name and its file (startup::ARGUMENTS), and looks at neither.
///
/// The reply: "ok" and a handle to the new process, or "error: ...".
/// It goes back on the channel the request came on - unless `kind` has
/// REPLY in it: then the last handle is a channel of the asker's own,
/// and the reply goes there. The shell is the one asker on its channel;
/// programs that start programs share theirs, and each asks with a new
/// channel, so that one never reads another's reply.
/// The machine's settings (K150), on "settings" (to read and watch) and
/// "settings.change" (to change too). A request is one byte, then text,
/// with a channel for the answer first among its handles. A setting is
/// a name (letters, digits, '.', '-', '_') and a value (text without a
/// line break). The answer is one byte - OK, NO_SUCH or REFUSED - and
/// text: GET's value; LIST's `name=value` lines (names beginning with
/// the text asked). WATCH comes with a second channel, on which CHANGED
/// and `name=value` arrive each time a setting beginning with the text
/// asked changes. abi::PING is answered OK, for the watchdog.
pub mod settings {
    pub const GET: u8 = 2;
    /// SET's text: `name=value`. Only on "settings.change".
    pub const SET: u8 = 3;
    pub const LIST: u8 = 4;
    pub const WATCH: u8 = 5;
    pub const CHANGED: u8 = 6;
    pub const OK: u8 = 0;
    pub const NO_SUCH: u8 = 1;
    pub const REFUSED: u8 = 2;
    pub const NAME_MAX: usize = 64;
    pub const VALUE_MAX: usize = 256;
}

/// The audit log (K113): what was done with power - a program started
/// with powers, a service stopped or started, the machine switched off,
/// names granted, a publisher's key trusted or no longer (publishers-1).
/// RECORD (on "audit.in", which only init, the registry and the packages
/// service hold) is one byte and a line of text, unanswered. READ (on
/// "audit", which only the `audit` program is given) is one byte and a
/// record's number, 8 bytes little-endian, with a channel for the answer:
/// OK and the records from that number on, each `NUMBER TICKS TEXT`, a
/// line each, as many as fit. abi::PING is answered OK, for the watchdog.
pub mod audit {
    pub const RECORD: u8 = 2;
    pub const READ: u8 = 3;
    pub const OK: u8 = 0;
    pub const REFUSED: u8 = 2;
    pub const LINE_MAX: usize = 200;
}

/// keeper (K147): the first process, which starts init and starts it
/// again when it ends. init keeps with it, by name, every handle a new
/// init must find again - its channels, the services' processes - on a
/// channel to keeper that is init's last startup handle. A request is
/// one byte, the name's length in one byte, and the name; KEEP adds
/// bytes to keep (DATA_MAX at most - a DMA buffer's physical address,
/// say) and comes with the handles to keep, replacing whatever was kept
/// under that name. TAKE is answered on the same channel: OK, the bytes
/// kept, and copies of the handles - or NONE. An init that finds
/// STARTED kept knows an init ran before it: it takes what was kept,
/// and adopts the services still running.
///
/// The same protocol is a service's "hold" channel to init (K146): a
/// service leaves its clients' channels there - an open file's, say -
/// and takes them back when it is started again. LIST answers OK and the
/// names kept that begin with the name asked (one per line); FORGET lets
/// go of what is kept under a name.
pub mod keeper {
    pub const KEEP: u8 = 1;
    pub const TAKE: u8 = 2;
    pub const LIST: u8 = 3;
    pub const FORGET: u8 = 4;
    /// init is alive (init-hang-1): no name, and four bytes (u32,
    /// little-endian) - the ticks within which it will say so again, or 0
    /// for "not again" (it is switching the machine off). Not answered.
    /// An init silent for longer is hung: keeper ends it and starts the
    /// next. (Of keeper's own channel only, not of a service's hold.)
    pub const ALIVE: u8 = 5;
    pub const OK: u8 = 0;
    pub const NONE: u8 = 1;
    /// A service's hold only (K146): init could not ask keeper - the
    /// answer is neither what is kept nor NONE, which a service must not
    /// take for "nothing kept" (TheTaaJ j115-rest-1). Sent, not left
    /// unanswered: a service that pairs each answer with its oldest
    /// request (the registry) would pair every later one wrongly.
    pub const FAILED: u8 = 2;

    /// What a TAKE's answer, starting with `status` (None: an empty
    /// one), says: Some(true) - what is kept follows; Some(false) -
    /// nothing is kept under the name; None - not known (FAILED, or
    /// anything else): never to be taken for "nothing kept".
    pub fn taken(status: Option<u8>) -> Option<bool> {
        match status {
            Some(OK) => Some(true),
            Some(NONE) => Some(false),
            _ => None,
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn only_none_says_nothing_is_kept() {
            assert_eq!(taken(Some(OK)), Some(true));
            assert_eq!(taken(Some(NONE)), Some(false));
            assert_eq!(taken(Some(FAILED)), None, "init could not ask keeper: not known");
            assert_eq!(taken(None), None, "an empty answer");
            assert_eq!(taken(Some(200)), None, "a status from a later protocol");
            assert!(OK != NONE && NONE != FAILED && OK != FAILED);
        }
    }
    /// The longest name a handle is kept under.
    pub const NAME_MAX: usize = 64;
    /// The most bytes kept with a name. (2 KiB since registry-hold-1: a
    /// program's namespace is kept, its names and what each means.)
    pub const DATA_MAX: usize = 2048;
    /// Kept, with no handles, by the first init.
    pub const STARTED: &str = "init.started";
}

pub mod init {
    /// The services init supervises, asked about and changed on the
    /// channel "init.services" (K144): a request is one byte, then a
    /// service's name for all but LIST, with a channel for the answer.
    /// The answer is one byte - OK, NO_SUCH or REFUSED - then text: for
    /// LIST and STATUS a line per service, `NAME STATE` and what else is
    /// known (STATE: running, stopped, given-up, absent); else why not.
    /// The registry gives the channel to whom init.conf and the shell
    /// say: the shell gives it to the `service` program only.
    pub mod services {
        pub const LIST: u8 = 1;
        pub const STATUS: u8 = 2;
        /// Stopped, and left stopped - not restarted - until START.
        pub const STOP: u8 = 3;
        pub const START: u8 = 4;
        /// Stopped and started again at once: its restarts forgotten.
        pub const RESTART: u8 = 5;
        /// init itself ("init" only) answers, then never again
        /// (init-hang-1): a hang, for tests and for faults put in, as
        /// the drivers' and the file service's "stall" are.
        pub const STALL: u8 = 6;
        /// Its process ended at once, as if it had crashed
        /// (service-kill-1): init starts it again, and counts it.
        pub const KILL: u8 = 7;
        /// A `start when-asked` service kept on at boot (sshd-boot-1):
        /// init lists it in /etc/init/enabled, then starts it now if it
        /// is not running. Any other service is REFUSED.
        pub const ENABLE: u8 = 8;
        /// Taken out of /etc/init/enabled - not started at boot - and
        /// stopped now if it runs (sshd-boot-1).
        pub const DISABLE: u8 = 9;

        pub const OK: u8 = 0;
        pub const NO_SUCH: u8 = 1;
        pub const REFUSED: u8 = 2;
    }

    pub const BUILT_IN: u8 = 1;
    pub const IMAGE: u8 = 2;
    /// Added to `kind`: reply on the last handle (see above). Every asker
    /// should: without it the answer goes back on the request channel, whose
    /// other end every program given "init" shares. The shell did without
    /// until night-c1: a program it had started read beside it, and one
    /// answer left over made the shell wait for the wrong process from
    /// then on.
    pub const REPLY: u8 = 0x80;
    /// Added to `kind`: `arguments` carries the new program's
    /// environment too - `NAME=value` words, each ending in a zero byte,
    /// as the arguments do - laid out by `pack`. init sends it to the
    /// program after its command line (startup::ARGUMENTS).
    pub const ENVIRONMENT: u8 = 0x40;
    /// Added to `kind`: one more handle, after the flags' and before the
    /// reply's - a channel holding the new program's descriptors beyond
    /// 0, 1 and 2 (`super::descriptors`), which init hands down as
    /// startup::DESCRIPTORS.
    pub const DESCRIPTORS: u8 = 0x20;
    /// Added to `kind`: the program may write the kernel's log (K111,
    /// startup::LOG) - init passes on what it may.
    pub const LOG: u8 = 0x10;
    // A group of processes to start the program in (K100) is not a
    // `kind` bit but `flags`' startup::GROUP: see `Run`. Every bit of
    // `kind` is spoken for - the two kinds, and 0x04 to 0x80 - and 0x08
    // is the debugger's (start it stopped, K262).
    /// Added to `kind` (J57): not a new program but the asker's next
    /// self, prepared for its exec (PROCESS_PREPARE) and sent back for
    /// PROCESS_EXEC. One more handle, last before the reply's: the
    /// asker's ticket (its own, from PROCESS_PREPARE with no arguments).
    /// The kinds, BUILT_IN and IMAGE, keep the bits below 0x04.
    pub const EXEC: u8 = 0x04;
    /// Added to `kind`: start it stopped before its first instruction
    /// (SPAWN_STOPPED), for the asker to debug - the process handle init
    /// sends back carries DEBUG, so the asker is the one who can let it
    /// go (debug::op::CONTINUE, or by closing the handle). For TheJat-
    /// WSL's debugserver (K262). Never with EXEC: an exec is not started
    /// stopped.
    pub const STOPPED: u8 = 0x08;

    /// In `flags`, not a startup flag: a shell asks, for the line typed at
    /// it. init's log says "started NAME for the shell" then, and "for a
    /// program" without it; nothing else depends on it, and init takes it
    /// off before the program starts. (The shell was known by having no
    /// REPLY until night-c1: its answers now come on a channel of its own
    /// too, see REPLY.)
    pub const SHELL: u16 = 1 << 15;

    /// In `flags`, not a startup flag (k261-cargo-2, the second review's
    /// design): the program is the system's rustc, and is to be handed
    /// build-code (startup::CODE) if init finds it may. init hands it
    /// only if all four hold, checked by init itself on the very memory
    /// object it starts:
    ///   - the request came on `carried.build-code`'s channel (init's
    ///     "carry.requests", registry service `build-code.carry`): the
    ///     asker holds that name - only the shell and what it gives the
    ///     name to (cargo, by its manifest) can send there;
    ///   - this flag is set;
    ///   - the object, a program's file (never a prepared image), is
    ///     /bin/rustc as /bin/signed lists it, by the keys trusted at
    ///     the root;
    ///   - it is linked against shared libraries (a static rustc could
    ///     not load a library anyway).
    /// init then has imaged prepare that object and starts the image.
    /// If any fails, the program is started all the same, without
    /// build-code, and init's log says which failed. init takes the flag
    /// off before the program starts.
    pub const CARRY_CODE: u16 = 1 << 14;

    /// In `flags`, not a startup flag (map-limit-1, K300): the program is
    /// to end with its asker. init makes its lifeline (PROCESS_LIFELINE)
    /// before it answers, and sends it after the process's handle: "ok"
    /// with two handles. Only with a reply channel of the asker's own
    /// (REPLY) - the lifeline goes back there and nowhere else - and
    /// never with EXEC, which starts no new program. If the asker is
    /// gone before it reads the answer, the lifeline is buried with it,
    /// unread, and the program ended: there is no moment in which it
    /// runs untied. init takes the flag off before the program starts.
    pub const ENDS_WITH_ASKER: u16 = 1 << 13;

    /// The rights of the process handle init answers a start with when it
    /// handed build-code (k261-cargo-2's third review): KILL - to wait
    /// for it, end it, signal it and set when it runs, all a parent does
    /// - and TRANSFER, without which init could not send it (a message's
    /// handles need it, and keep their rights). Not DEBUG, with which the
    /// asker could change rustc's memory and registers while it holds
    /// build-code; not DUPLICATE. Handed on, it is that handle still: a
    /// program it is handed to can wait for rustc and end it, no more.
    pub const CODE_PROCESS_RIGHTS: u32 = crate::rights::KILL | crate::rights::TRANSFER;

    /// init's answer to a start asking for build-code on
    /// `carried.build-code`'s channel when it cannot check one more now
    /// (k261-cargo-2's third review: every thread it checks starts on is
    /// taken, or it is shutting down): sent on the asker's reply channel
    /// with the request's handles, all but that channel, back in their
    /// order - nothing started, nothing kept. The asker may ask again.
    pub const BUSY: &[u8] = b"error: busy";

    /// `arguments` and `environment` as one Run's `arguments`, for a
    /// `kind` with ENVIRONMENT: the arguments' length in two bytes
    /// (little-endian), the arguments, the environment. Its length, or
    /// None if it does not fit in `out`.
    pub fn pack(arguments: &[u8], environment: &[u8], out: &mut [u8]) -> Option<usize> {
        let length = 2 + arguments.len() + environment.len();
        let said = u16::try_from(arguments.len()).ok()?;
        if length > out.len() {
            return None;
        }
        out[..2].copy_from_slice(&said.to_le_bytes());
        out[2..2 + arguments.len()].copy_from_slice(arguments);
        out[2 + arguments.len()..length].copy_from_slice(environment);
        Some(length)
    }

    /// A start request, as sent to init:
    ///
    ///   [kind] [flags, 2 bytes, little-endian] [name length] [name]
    ///   [directory length] [directory] [file length] [file] [arguments]
    ///
    /// `kind` is BUILT_IN or IMAGE, with the request's own bits above
    /// them. `flags` are startup flags (`super::startup`): the startup
    /// handles that come with it (bits 0 to 7, init checks them against
    /// the handles), and startup::GROUP (bit 10): a group of processes
    /// (K100, SchedGroup) to start the program in - one more handle,
    /// after the descriptors' and before the reply's, the shell's job's.
    /// Without GROUP, init starts the program in a group of its own
    /// among the sessions'. Two bytes since GROUP moved here from
    /// `kind`, which has no bit left for it: the startup flags' bits 8
    /// to 15 are where any later request bit of this sort goes: SHELL
    /// (bit 15), CARRY_CODE (bit 14) and ENDS_WITH_ASKER (bit 13) are
    /// three, never startup flags.
    /// startup::CODE (bit 12) is never asked for: init alone hands it.
    pub struct Run<'a> {
        pub kind: u8,
        pub flags: u16,
        pub name: &'a str,
        pub directory: &'a str,
        pub file: &'a str,
        pub arguments: &'a [u8],
    }

    impl<'a> Run<'a> {
        /// The kind without REPLY, ENVIRONMENT, DESCRIPTORS, LOG, EXEC and STOPPED:
        /// BUILT_IN or IMAGE.
        pub fn what(&self) -> u8 {
            self.kind & !(REPLY | ENVIRONMENT | DESCRIPTORS | LOG | EXEC | STOPPED)
        }

        /// Whether a shell asks (SHELL in `flags`): for init's log only.
        pub fn for_shell(&self) -> bool {
            self.flags & SHELL != 0
        }

        /// Whether build-code is asked for (CARRY_CODE in `flags`).
        pub fn carries_code(&self) -> bool {
            self.flags & CARRY_CODE != 0
        }

        /// Whether the program is to end with its asker (ENDS_WITH_ASKER
        /// in `flags`, K300): its lifeline sent back with it.
        pub fn ends_with_asker(&self) -> bool {
            self.flags & ENDS_WITH_ASKER != 0
        }

        /// Whether it is to start stopped, for the asker to debug (STOPPED).
        pub fn stopped(&self) -> bool {
            self.kind & STOPPED != 0
        }

        /// Whether it is an exec's preparing, with a ticket (EXEC).
        pub fn is_exec(&self) -> bool {
            self.kind & EXEC != 0
        }

        /// Whether a group of processes comes with it (startup::GROUP in
        /// `flags`).
        pub fn has_group(&self) -> bool {
            u64::from(self.flags) & super::startup::GROUP != 0
        }

        /// Whether the program is to write the kernel's log too (LOG).
        pub fn may_log(&self) -> bool {
            self.kind & LOG != 0
        }

        /// Whether a channel of descriptors comes with it (DESCRIPTORS).
        pub fn has_descriptors(&self) -> bool {
            self.kind & DESCRIPTORS != 0
        }

        /// The arguments and the environment (none, without
        /// ENVIRONMENT in `kind`).
        pub fn parts(&self) -> (&'a [u8], &'a [u8]) {
            if self.kind & ENVIRONMENT == 0 {
                return (self.arguments, &[]);
            }
            let Some((said, rest)) = self.arguments.split_first_chunk::<2>() else { return (&[], &[]) };
            rest.split_at_checked(usize::from(u16::from_le_bytes(*said))).unwrap_or((&[], &[]))
        }

        /// Whether the reply goes on a channel of the asker's own, the
        /// last handle.
        pub fn replies_apart(&self) -> bool {
            self.kind & REPLY != 0
        }

        /// Lays the request out in `out`; its length, or None if it
        /// does not fit.
        pub fn encode(&self, out: &mut [u8]) -> Option<usize> {
            let length = 3 + 3 + self.name.len() + self.directory.len() + self.file.len() + self.arguments.len();
            if length > out.len() {
                return None;
            }
            out[0] = self.kind;
            out[1..3].copy_from_slice(&self.flags.to_le_bytes());
            let mut at = 3;
            // Each string after a byte saying how long it is.
            for text in [self.name, self.directory, self.file] {
                out[at] = u8::try_from(text.len()).ok()?;
                out[at + 1..at + 1 + text.len()].copy_from_slice(text.as_bytes());
                at += 1 + text.len();
            }
            out[at..length].copy_from_slice(self.arguments);
            Some(length)
        }

        pub fn decode(message: &'a [u8]) -> Option<Run<'a>> {
            let (&[kind, low, high], mut rest) = message.split_first_chunk::<3>()?;
            let flags = u16::from_le_bytes([low, high]);
            let mut text = || -> Option<&'a str> {
                let (&length, after) = rest.split_first()?;
                let (text, after) = after.split_at_checked(length as usize)?;
                rest = after;
                core::str::from_utf8(text).ok()
            };
            let name = text().filter(|name| !name.is_empty())?;
            let directory = text()?;
            let file = text()?;
            let arguments = rest;
            // With an environment, the arguments' length must be right.
            if kind & ENVIRONMENT != 0 {
                let (said, rest) = arguments.split_first_chunk::<2>()?;
                rest.split_at_checked(usize::from(u16::from_le_bytes(*said)))?;
            }
            // Every flag `what` takes off (EXEC too, j57-6: without it an
            // exec's request was no request at all, and init refused it).
            matches!(kind & !(REPLY | ENVIRONMENT | DESCRIPTORS | LOG | EXEC | STOPPED), BUILT_IN | IMAGE).then_some(Run { kind, flags, name, directory, file, arguments })
        }
    }
}

/// What a handle permits. A right, once removed, cannot be added back:
/// duplicates and transfers keep or narrow rights, never widen them.
pub mod rights {
    /// Send on a channel.
    pub const SEND: u32 = 1 << 0;
    /// Receive from a channel.
    pub const RECEIVE: u32 = 1 << 1;
    /// Make another handle to the object.
    pub const DUPLICATE: u32 = 1 << 2;
    /// Send the handle to another process.
    pub const TRANSFER: u32 = 1 << 3;
    /// Map a memory object for reading.
    pub const READ: u32 = 1 << 4;
    /// Map a memory object for writing.
    pub const WRITE: u32 = 1 << 5;
    /// End a process. Whoever started it holds this; a copy of the
    /// handle made without it can only wait.
    pub const KILL: u32 = 1 << 6;
    /// Debug a process: stop it, read and write its memory and its
    /// registers, set breakpoints (K142, `call::PROCESS_DEBUG`). Whoever
    /// started it holds this, as KILL; a copy made without it cannot.
    pub const DEBUG: u32 = 1 << 7;
    pub const ALL: u32 = SEND | RECEIVE | DUPLICATE | TRANSFER | READ | WRITE | KILL | DEBUG;
    /// The machine's power hardware, on the system handle: what idle
    /// states the CPUs may enter (`call::IDLE_STATES`, K157). **Not in
    /// ALL**: a copy made "with every right" does not get it - only
    /// init's own copy for "system.power", which only the power service
    /// is granted.
    pub const POWER: u32 = 1 << 8;
    /// A `pager::FILE` object's pager (j79-shared-1): MEMORY_SUPPLY on
    /// it, every op. **Not in ALL**: only the handle MEMORY_PAGED returns
    /// for such an object has it, and a copy keeps it only if asked
    /// for - so a program given a handle to map the file (without it)
    /// can never answer, lose, read or write the object's pages as its
    /// pager. Meaningless on any other object.
    pub const PAGER: u32 = 1 << 9;
    /// Every right there is: what a duplicate may ask for.
    pub const KNOWN: u32 = ALL | POWER | PAGER;
}

/// Most bytes in one message: 16 KiB (K63, TheTaaJ ipc-3; 1 KiB before).
/// A file read, a stream's piece, a pipe's write go in one message of up
/// to this. Not more: a channel's queue of CHANNEL_QUEUE_MAX full
/// messages is then 512 KiB, an eighth of what a program may have queued
/// in all; and programs keep buffers of this size, often on the stack.
pub const MESSAGE_MAX: u64 = 16 << 10;
/// What MESSAGE_MAX was before K63: the protocols that keep their
/// pieces to it (a NIC's frame pieces, a datagram) say so with this.
pub const MESSAGE_SMALL: u64 = 1024;
/// The u64s channel_call's request is made of (K61).
pub const CALL_REQUEST_WORDS: usize = 9;
/// The u64s channel_call_reply's request is made of: channel_call's,
/// and the word the kernel writes to say whether it was sent.
pub const CALL_REPLY_REQUEST_WORDS: usize = CALL_REQUEST_WORDS + 1;
/// The u64s channel_reply_receive's request is made of (K251):
/// channel_call's, and the word the kernel writes 0 to if the answer was
/// not sent.
pub const REPLY_RECEIVE_REQUEST_WORDS: usize = CALL_REQUEST_WORDS + 1;
/// Register messages (K251, k251-regs-1): channel_call_regs and
/// channel_reply_receive_regs carry a message of at most MAX bytes in
/// WORDS registers, both ways, with no memory read or written. The
/// registers are the system call's arguments 2 to 6 (argument 1 is the
/// handle) - written back by the kernel on the way out:
///
/// ```text
///              length   w0    w1    w2    w3     (in and out)
///   x86_64     RSI      RDX   R10   R8    R9
///   AArch64    x1       x2    x3    x4    x5
///   RISC-V 64  a1       a2    a3    a4    a5
///   LoongArch  a1       a2    a3    a4    a5
///   PowerPC64  r4       r5    r6    r7    r8     (ports-64-jit-1)
///   s390x      r3       r4    r5    r6    r7
///   MIPS64     a1 (r5)  a2    a3    a4    a5 (r9)
///   SPARC64    %o1      %o2   %o3   %o4   %o5
///   i686, ARMv7, RV32: the argument block's words 1 to 5 (abi::Arguments)
/// ```
///
/// A 32-bit CPU takes its six arguments as a block of u64s in memory
/// (abi::Arguments): there the "registers" are the block's words, and
/// the kernel writes words 1 to 5 back into it on the way out
/// (`BLOCK_OUT`, `block_out`; ports-32-jit-1) - the whole message, 8
/// bytes a word, as on the 64-bit CPUs. The block must be writable: a
/// block the kernel cannot write is BadAddress, before anything is sent.
///
/// Byte i of a message is byte i % 8 (the lowest first) of word i / 8:
/// the same bytes a little-endian CPU has in memory, so a message sent in
/// registers and received into a buffer (or the other way) is the same
/// message.
pub mod regs {
    /// Registers of message.
    pub const WORDS: usize = 4;
    /// The longest message in them, in bytes.
    pub const MAX: u64 = WORDS as u64 * 8;
    /// channel_reply_receive_regs's length for no answer: only the wait.
    pub const NO_ANSWER: u64 = u64::MAX;
    /// In the length's register on the way out: the message went (or,
    /// for channel_reply_receive_regs, there was none to send).
    pub const SENT: u64 = 1;
    /// In the length's register on the way out: it did not; its error is
    /// the call's, and nothing was waited for.
    pub const NOT_SENT: u64 = 0;

    /// Where a 32-bit CPU's answer goes (ports-32-jit-1): the argument
    /// block's words 1 to 5 (the length's, then w0 to w3), bytes 8 to 48
    /// of the block.
    pub const BLOCK_OUT: core::ops::Range<usize> = 1..6;

    /// The bytes the kernel writes at the argument block's byte
    /// `BLOCK_OUT.start * 8` on a 32-bit CPU: `args`' words 1 to 5,
    /// little-endian (the block's byte order: every 32-bit CPU here is
    /// little-endian).
    pub fn block_out(args: &[u64; super::ARGUMENTS]) -> [u8; 40] {
        let mut bytes = [0u8; 40];
        for (chunk, word) in bytes.chunks_exact_mut(8).zip(&args[BLOCK_OUT]) {
            chunk.copy_from_slice(&word.to_le_bytes());
        }
        bytes
    }

    /// `bytes` (at most MAX of them; any more are not taken) as the
    /// registers carry them; the bytes past the message are 0.
    pub fn pack(bytes: &[u8]) -> [u64; WORDS] {
        let mut words = [0u64; WORDS];
        for (i, &byte) in bytes.iter().take(MAX as usize).enumerate() {
            words[i / 8] |= u64::from(byte) << (8 * (i % 8));
        }
        words
    }

    /// The first `length` bytes the registers carry, into `out`; how
    /// many were written (`length`, at most MAX and `out`'s length).
    pub fn unpack(words: &[u64; WORDS], length: u64, out: &mut [u8]) -> usize {
        let n = (length.min(MAX) as usize).min(out.len());
        for (i, byte) in out[..n].iter_mut().enumerate() {
            *byte = (words[i / 8] >> (8 * (i % 8))) as u8;
        }
        n
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn bytes_go_in_as_a_little_endian_cpu_has_them_in_memory() {
            let bytes: [u8; 32] = core::array::from_fn(|i| i as u8 + 1);
            let words = pack(&bytes);
            for (n, word) in words.iter().enumerate() {
                assert_eq!(word.to_le_bytes(), bytes[n * 8..n * 8 + 8]);
            }
            assert_eq!(pack(&[0xab]), [0xab, 0, 0, 0]);
            assert_eq!(pack(&[1, 2, 3, 4, 5, 6, 7, 8, 9]), [0x0807_0605_0403_0201, 9, 0, 0]);
        }

        #[test]
        fn a_message_comes_out_as_it_went_in_and_no_further() {
            for length in 0..=MAX as usize {
                let bytes: [u8; 32] = core::array::from_fn(|i| (i * 7 + 3) as u8);
                let words = pack(&bytes[..length]);
                // Nothing past the message.
                let mut all = [0u8; 32];
                unpack(&words, MAX, &mut all);
                assert_eq!(&all[..length], &bytes[..length]);
                assert!(all[length..].iter().all(|&b| b == 0), "length {length}");
                let mut out = [0xeeu8; 40];
                assert_eq!(unpack(&words, length as u64, &mut out), length);
                assert_eq!(&out[..length], &bytes[..length]);
                assert!(out[length..].iter().all(|&b| b == 0xee), "written past {length}");
            }
            // Never more than MAX, nor than `out` holds.
            let mut short = [0u8; 3];
            assert_eq!(unpack(&[u64::MAX; WORDS], 100, &mut short), 3);
            let mut long = [0u8; 64];
            assert_eq!(unpack(&[u64::MAX; WORDS], 100, &mut long), 32);
            assert_eq!(pack(&[0xff; 40]), [u64::MAX; WORDS]);
        }

        #[test]
        fn a_32_bit_block_gets_words_1_to_5_back_where_they_came_from() {
            let args: [u64; crate::ARGUMENTS] = core::array::from_fn(|i| 0x1111_1111_1111_1111 * (i as u64 + 1));
            let out = block_out(&args);
            // The block as a program has it: six words; the kernel's
            // bytes over words 1 to 5 leave word 0 (the handle) alone.
            let mut block = [0u8; crate::ARGUMENTS * 8];
            block[BLOCK_OUT.start * 8..BLOCK_OUT.end * 8].copy_from_slice(&out);
            for n in 0..crate::ARGUMENTS {
                let word = u64::from_le_bytes(block[n * 8..n * 8 + 8].try_into().unwrap());
                assert_eq!(word, if n == 0 { 0 } else { args[n] }, "word {n}");
            }
            // A message comes back as it went in, through the block.
            let message: [u8; 32] = core::array::from_fn(|i| (i * 11 + 5) as u8);
            let words = pack(&message);
            let out = block_out(&[9, SENT, words[0], words[1], words[2], words[3]]);
            assert_eq!(u64::from_le_bytes(out[..8].try_into().unwrap()), SENT);
            assert_eq!(&out[8..], &message[..]);
        }
    }
}
/// The u64s port_reply_receive's request is made of (K251,
/// k251-port-1): `port_request` names them.
pub const PORT_REPLY_RECEIVE_REQUEST_WORDS: usize = 12;
/// port_reply_receive's request, word by word.
pub mod port_request {
    /// The answer: its data, length, handles' numbers and count, as
    /// channel_call's request's first four.
    pub const ANSWER: usize = 0;
    /// The buffer for the next request, its capacity, and where its
    /// handles' numbers go and how many may, as channel_call's next four.
    pub const RECEIVE: usize = 4;
    /// The port wait's deadline: a tick count, or wait::FOREVER.
    pub const DEADLINE: usize = 8;
    /// 1 from the program; 0 from the kernel if the answer was not sent
    /// (its handles still the program's). As channel_reply_receive's.
    pub const SENT: usize = 9;
    /// In: the key to arm again, with REARM in FLAGS. Out: the key the
    /// wait handed out.
    pub const KEY: usize = 10;
    /// In: REARM or 0. Out: TAKEN or KEY_ONLY.
    pub const FLAGS: usize = 11;
    /// In FLAGS: arm the key in KEY again before the wait.
    pub const REARM: u64 = 1;
    /// Out in FLAGS: the key's message was taken into the buffers; the
    /// call returned as channel_receive does.
    pub const TAKEN: u64 = 0;
    /// Out in FLAGS: the key alone, nothing taken; the call returned 0.
    pub const KEY_ONLY: u64 = 1;
}
/// Most handles in one message.
pub const MESSAGE_HANDLES_MAX: u64 = 8;
/// Messages waiting at one channel end before sends fail with QueueFull.
pub const CHANNEL_QUEUE_MAX: usize = 32;

/// channel_create's second argument (pipe-capacity-1): 0 for a channel
/// of messages, as every channel was before.
pub mod channel_flags {
    /// A byte stream (abi::stream): a pipe's. Its room at each end is
    /// stream::CAPACITY bytes of data as well as CHANNEL_QUEUE_MAX
    /// messages, and a send without handles whose first byte (the
    /// stream's tag) is the last waiting message's, and whose bytes fit
    /// in that message (MESSAGE_MAX), is appended to it rather than
    /// queued in a place of its own: a program writing a byte at a time
    /// fills 64 KiB, not 32 messages of a byte. Its bytes go whole into
    /// one message, so a send of up to stream::DATA_MAX bytes (PIPE_BUF)
    /// is never split, nor mixed with another sender's. A send is
    /// accepted while its bytes fit; WRITABLE is room for a whole
    /// message (DATA_MAX bytes, and a place), so a writer told there is
    /// room is never refused. Messages with handles, or another first
    /// byte, keep their own place, as on any channel. A receive into a
    /// buffer smaller than a data message (and room for its tag and a
    /// byte) takes its tag and as many bytes as fit, the rest left first
    /// for the next receive - by any reader, as a pipe's read is - where
    /// a plain channel refuses it (BufferTooSmall).
    pub const STREAM: u64 = 1;
    /// Every flag there is.
    pub const KNOWN: u64 = STREAM;
}

/// The longest command line the kernel hands init, in bytes (as the
/// "cmdline" message, K132/K133): what the UEFI loader's menu allows.
pub const COMMAND_LINE_MAX: usize = 127;

/// The disk booted from, as the kernel hands it to init ("bootdisk") and
/// init lends it to usbstorage (K78): its kind (`BOOT_DISK_MBR`, the MBR's
/// disk signature, or `BOOT_DISK_GPT`, GPT's disk GUID; 0 none), how
/// many of the 16 bytes after are the identity (4 or 16), and they.
pub const BOOT_DISK_SIZE: usize = 18;
pub const BOOT_DISK_MBR: u8 = 1;
pub const BOOT_DISK_GPT: u8 = 2;
/// After those 18 bytes (usb-volid-1): the boot disk's TaajFS volume id
/// - a length byte (16; 0, or a record that stops before it: none) and
/// the 16 bytes. A kernel of before sends 18 bytes, an init of before
/// keeps 18: either way the id is simply not there.
pub const BOOT_VOLUME_AT: usize = BOOT_DISK_SIZE;
pub const BOOT_VOLUME_SIZE: usize = 16;
pub const BOOT_RECORD_SIZE: usize = BOOT_VOLUME_AT + 1 + BOOT_VOLUME_SIZE;
/// Most startup handles a process may be given, and most processes one
/// process_wait may watch. Was 8, which the display reached (its screen,
/// messages, pings, keys, windows, the terminal's link, the window
/// manager's two channels) before it could be given a crash record and
/// a hold for its windows (K204). Raising it takes nothing from a
/// program built for 8: it passes at most that.
pub const SPAWN_HANDLES_MAX: u64 = 16;
/// In process_spawn's handle count (and process_spawn_image's): start
/// the program stopped, for its starter to debug (debug::reason::ENTRY)
/// - its first thread waits before its first instruction until the
/// starter's handle lets it go (debug::op::CONTINUE). A kernel without
/// it refuses the count, as above SPAWN_HANDLES_MAX.
pub const SPAWN_STOPPED: u64 = 1 << 63;
/// In process_spawn's handle count (and process_spawn_image's): a
/// system process (K45) - never stopped by job control. SIGSTOP, and
/// SIGTSTP, SIGTTIN, SIGTTOU not caught, do nothing to it, as if
/// ignored. Only a system process may start one (AccessDenied
/// otherwise): the kernel marks keeper (and so init, which keeper
/// starts with it), and init marks every service it starts.
pub const SPAWN_SYSTEM: u64 = 1 << 62;

/// process_wait_events' options and what it writes (K45).
pub mod wait_events {
    /// Options: also told of a stop, of a continue.
    pub const STOPPED: u64 = 1 << 0;
    pub const CONTINUED: u64 = 1 << 1;
    pub const OPTIONS: u64 = STOPPED | CONTINUED;
    /// Option: never wait (POSIX's WNOHANG, for a shell's SIGCHLD
    /// handler): with nothing to tell - no end, no news asked for - the
    /// call returns TimedOut at once, as OBJECT_WAIT_UNTIL with a
    /// deadline already past. 4: the value TheJat-WSL's libc asked for
    /// (mailbox 32).
    pub const NOHANG: u64 = 1 << 2;
    /// Every option the call takes.
    pub const ALL: u64 = OPTIONS | NOHANG;
    /// The events, the first word written.
    pub const ENDED: u64 = 0;
    pub const STOPPED_EVENT: u64 = 1;
    pub const CONTINUED_EVENT: u64 = 2;
    /// Words written at `out`: the event, then its value.
    pub const OUT_WORDS: usize = 2;

    /// One event, as the words at `out` say it.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Event {
        /// Ended, with this exit code.
        Ended(i64),
        /// Stopped by this signal.
        Stopped(u64),
        Continued,
    }

    impl Event {
        pub fn to_words(self) -> [u64; OUT_WORDS] {
            match self {
                Event::Ended(code) => [ENDED, code as u64],
                Event::Stopped(signal) => [STOPPED_EVENT, signal],
                Event::Continued => [CONTINUED_EVENT, 0],
            }
        }

        /// None for an event no kernel writes.
        pub fn from_words(words: [u64; OUT_WORDS]) -> Option<Event> {
            match words[0] {
                ENDED => Some(Event::Ended(words[1] as i64)),
                STOPPED_EVENT => Some(Event::Stopped(words[1])),
                CONTINUED_EVENT => Some(Event::Continued),
                _ => None,
            }
        }
    }
}
/// Most handles one object_wait may watch. More than a process can be
/// started with: init watches every service, and an answer from each;
/// and a file service watches every file its clients have open (J60).
/// A wait joins the wait queue of each handle, so it costs in
/// proportion: a port (PORT_CREATE) - one queue for many channels - is
/// the way past that.
pub const WAIT_HANDLES_MAX: u64 = 256;
/// Longest program name.
pub const PROGRAM_NAME_MAX: u64 = 64;

/// Largest memory object: 4 GiB (K93, TheTaaJ memory-4; 512 MiB before,
/// as big as a program file may be). A model's weights are 1 to 3 GiB.
/// What a process may take in all is its memory limit (MEMORY_LIMIT);
/// this only bounds one call.
pub const MEMORY_MAX: u64 = 4 << 30;

/// The most bytes one MEMORY_READ or MEMORY_WRITE copies (memrw-1): a
/// disk request's largest (128 KiB, `block::SECTORS_MAX` sectors). The
/// copy is made with the caller's page tables held, so it is bounded.
pub const MEMORY_COPY_MAX: u64 = 128 * 1024;
// A disk request's data must fit in one copy, or block_service's
// MEMORY_READ of it would be refused (memrw-1).
const _: () = assert!(block::SECTORS_MAX as u64 * block::SECTOR as u64 <= MEMORY_COPY_MAX);

/// The pieces of a copy of `length` bytes from `offset` of an object made
/// of pages of `page` bytes (memrw-1): (page index, offset in that page,
/// bytes), in order - each piece within one page. Pure, for the kernel's
/// MEMORY_READ and MEMORY_WRITE and their host tests.
pub fn object_pieces(offset: u64, length: u64, page: u64) -> impl Iterator<Item = (usize, usize, usize)> {
    let end = offset.saturating_add(length);
    let mut at = offset;
    core::iter::from_fn(move || {
        if at >= end || page == 0 {
            return None;
        }
        let within = at % page;
        let n = (page - within).min(end - at);
        let piece = ((at / page) as usize, within as usize, n as usize);
        at += n;
        Some(piece)
    })
}

#[cfg(test)]
mod object_pieces_tests {
    use super::object_pieces;

    /// The pieces in a fixed array (abi has no allocator), and how many.
    fn pieces(offset: u64, length: u64) -> ([(usize, usize, usize); 4], usize) {
        let mut out = [(0, 0, 0); 4];
        let mut n = 0;
        for piece in object_pieces(offset, length, 4096) {
            out[n] = piece;
            n += 1;
        }
        (out, n)
    }

    #[test]
    fn a_copy_is_cut_at_every_page_edge() {
        assert_eq!(pieces(0, 4096), ([(0, 0, 4096), (0, 0, 0), (0, 0, 0), (0, 0, 0)], 1));
        assert_eq!(pieces(4000, 5000), ([(0, 4000, 96), (1, 0, 4096), (2, 0, 808), (0, 0, 0)], 3));
        assert_eq!(pieces(8192, 1).0[0], (2, 0, 1));
        assert_eq!(pieces(10, 0).1, 0, "nothing to copy");
        assert_eq!(object_pieces(u64::MAX - 1, 5, 4096).map(|p| p.2).sum::<usize>(), 1, "no wrap past the end");
    }
}
/// The most one MEMORY_RESERVE may ask for: 64 GiB of address space.
/// Reserving takes no memory, so this can be far more than the machine
/// has; it only stops a nonsense size.
pub const RESERVE_MAX: u64 = 64 << 30;
/// The smallest page of any CPU TheTaaJ runs on: for what must fit in
/// one page when a program is built. The page size itself is asked at
/// run time (`call::PAGE_SIZE`, K161): it may be bigger (AArch64's 16
/// and 64 KiB pages).
pub const PAGE_SIZE_MIN: u64 = 4096;
/// The largest page of any CPU TheTaaJ runs on: AArch64's 64 KiB
/// granule (K161, K205). What is laid out so that no two things share a
/// page of any size (imaged's libraries) is this far apart.
pub const PAGE_SIZE_MAX: u64 = 64 << 10;

/// The page size a program takes from `call::PAGE_SIZE`'s raw answer
/// (K161): the kernel's, if it is one a page can be - a power of two
/// from PAGE_SIZE_MIN to PAGE_SIZE_MAX; PAGE_SIZE_MIN for a kernel older
/// than the call (UnknownCall) or any other answer. The one place a
/// program's runtime reads it (`taaj::page_size`), so that libc's
/// sysconf, getpagesize and AT_PAGESZ and every rounding to a page
/// agree, and none is ever 0 or not a power of two (a mask of `size -
/// 1` would then be wrong).
pub fn page_size_from(raw: u64) -> u64 {
    match decode(raw) {
        Ok(size) if size.is_power_of_two() && (PAGE_SIZE_MIN..=PAGE_SIZE_MAX).contains(&size) => size,
        _ => PAGE_SIZE_MIN,
    }
}

#[cfg(test)]
mod page_size_tests {
    use super::{encode, page_size_from, Error, PAGE_SIZE_MAX, PAGE_SIZE_MIN};

    /// Each page size a kernel may run with is taken as it is; an older
    /// kernel, an error or a size no page can be is PAGE_SIZE_MIN.
    #[test]
    fn the_kernels_answer_or_the_smallest() {
        for size in [4096, 16 << 10, 64 << 10] {
            assert_eq!(page_size_from(encode(Ok(size))), size, "{size}");
        }
        assert_eq!(PAGE_SIZE_MAX, 64 << 10);
        assert_eq!(page_size_from(encode(Err(Error::UnknownCall))), PAGE_SIZE_MIN, "a kernel without the call");
        assert_eq!(page_size_from(encode(Err(Error::InvalidArgument))), PAGE_SIZE_MIN);
        for nonsense in [0, 1, 2048, 4097, 12 << 10, 128 << 10, 1 << 40, i64::MAX as u64] {
            assert_eq!(page_size_from(encode(Ok(nonsense))), PAGE_SIZE_MIN, "{nonsense}");
        }
    }
}

/// Most handles one process may hold.
pub const HANDLES_MAX: usize = 1024;

/// Most records of its memory one process may hold in the kernel
/// (map-limit-1): its regions - every mapping of a memory object, every
/// reservation (MEMORY_RESERVE, a thread's stack, a heap's arena), every
/// late image - and the ranges MEMORY_PROTECT keeps apart in its
/// reservations. Each is a record in the kernel's heap; with no bound, a
/// program holding one memory object mapped it until the heap, or the
/// machine's memory in page tables, was gone. Past it MEMORY_MAP,
/// MEMORY_RESERVE, PROCESS_MAP_IMAGE and a MEMORY_PROTECT that would
/// split a range more are refused with OutOfMemory, as Linux's mmap and
/// mprotect give ENOMEM past vm.max_map_count (65530). The busiest
/// programs measured held far fewer (the journal entry's table).
pub const MAPPINGS_MAX: usize = 65536;

/// Why a system call failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i64)]
pub enum Error {
    /// No system call has that number.
    UnknownCall = 1,
    /// An argument is out of range.
    InvalidArgument = 2,
    /// A pointer argument points at memory the process cannot access.
    BadAddress = 3,
    /// Not a handle in this process's table (never was, or closed).
    InvalidHandle = 4,
    /// The handle lacks a right the call needs.
    AccessDenied = 5,
    /// The other end of the channel is closed.
    PeerClosed = 6,
    /// The other end has too many unread messages.
    QueueFull = 7,
    /// The waiting message is larger than the buffers given.
    BufferTooSmall = 8,
    /// The handle table is full.
    TooManyHandles = 9,
    /// The handle is to the wrong kind of object for this call.
    WrongType = 10,
    /// No such program.
    NotFound = 11,
    /// Not enough memory.
    OutOfMemory = 12,
    /// The file is not a program this system can run.
    NotExecutable = 13,
    /// A wait was cut short because the process is being ended. The
    /// process never sees it: it ends before the call returns.
    Interrupted = 14,
    /// The deadline came before what was waited for.
    TimedOut = 15,
    /// futex_wait: the value at the address was not the one expected.
    Changed = 16,
}

impl Error {
    pub fn from_code(code: i64) -> Option<Error> {
        match code {
            1 => Some(Error::UnknownCall),
            2 => Some(Error::InvalidArgument),
            3 => Some(Error::BadAddress),
            4 => Some(Error::InvalidHandle),
            5 => Some(Error::AccessDenied),
            6 => Some(Error::PeerClosed),
            7 => Some(Error::QueueFull),
            8 => Some(Error::BufferTooSmall),
            9 => Some(Error::TooManyHandles),
            10 => Some(Error::WrongType),
            11 => Some(Error::NotFound),
            12 => Some(Error::OutOfMemory),
            13 => Some(Error::NotExecutable),
            14 => Some(Error::Interrupted),
            15 => Some(Error::TimedOut),
            16 => Some(Error::Changed),
            _ => None,
        }
    }
}

/// Hibernation (K245).
pub mod hibernate {
    /// What HIBERNATE_SNAPSHOT returns in the program that asked for the
    /// snapshot when a later boot restores it: no handle is this big.
    pub const RESUMED: u64 = 1 << 62;
    /// What HIBERNATE_SNAPSHOT and HIBERNATE_RESTORE return when an
    /// IOMMU unit translates or remaps interrupts (k221-rest-2): the
    /// kernel cannot put the units back after a restore yet, so it makes
    /// no image and restores none. Its own value, not an error another
    /// refusal shares, so the program can say why (and drop an image
    /// that will not be resumed). No handle is this big.
    pub const REFUSED_FOR_IOMMU: u64 = 1 << 61;
}

/// Packs a result into RAX.
pub fn encode(result: Result<u64, Error>) -> u64 {
    match result {
        Ok(value) => value,
        Err(error) => (-(error as i64)) as u64,
    }
}

/// How many arguments a system call has, after its number.
pub const ARGUMENTS: usize = 6;

/// A system call's arguments as a block in memory: how a 32-bit CPU
/// passes them (K175), having too few registers for six u64s and a
/// number. The number goes in one register, the block's address in
/// another, and the answer - the same u64 as on a 64-bit CPU - comes
/// back in a pair:
///
/// ```text
///              instruction   number   the block's address   answer
///   i686       int 0x80      eax      ebx                   edx:eax
///   ARMv7      svc #0        r7       r0                    r1:r0
///   RV32       ecall         a7       a0                    a1:a0
/// ```
///
/// The kernel copies the block in and calls the same dispatch as the
/// 64-bit CPUs, which take the six in registers. One ABI for both
/// widths: every argument is a u64 either way, a pointer zero-extended.
pub type Arguments = [u64; ARGUMENTS];
const _: () = assert!(core::mem::size_of::<Arguments>() == 48);

/// Unpacks RAX (on a 32-bit CPU, the register pair as one u64).
pub fn decode(raw: u64) -> Result<u64, Error> {
    let signed = raw as i64;
    if signed < 0 {
        Err(Error::from_code(-signed).unwrap_or(Error::InvalidArgument))
    } else {
        Ok(raw)
    }
}

/// Most bytes one debug_write may carry.
pub const DEBUG_WRITE_MAX: u64 = 4096;

/// The highest user address + 1: the lower half of the address space -
/// `user_space::WIDE`'s on x86-64, AArch64 and LoongArch, and
/// `user_space::SV39`'s on RISC-V 64 (k169-sv39-1). On a 32-bit CPU
/// (K175's 2 GiB / 2 GiB split) 2 GiB: programs below 0x8000_0000, the
/// kernel above. (stack-night-1: k169-sv39-2's per-CPU half and
/// k175-4's per-width layout, both.)
#[cfg(target_pointer_width = "64")]
pub const USER_END: u64 = user_space::NATIVE.end;
#[cfg(target_pointer_width = "32")]
pub const USER_END: u64 = 0x8000_0000;

/// Where memory objects are mapped and reserved memory is put (the
/// kernel's process.rs): far from the program and from the stack. Per
/// address width, as `USER_END`.
pub const MAPPING_AREA: core::ops::Range<u64> = layout::NATIVE.mapping_area;
/// Where position-independent programs go (K25, the kernel's
/// process.rs): below the mapping area, far from a fixed program's
/// 4 MiB. Per address width, as `USER_END`.
pub const PROGRAM_AREA: core::ops::Range<u64> = layout::NATIVE.program_area;

/// A program's address space, per address width (K175, k175-4): the
/// values `USER_END`, `stack::TOP`, `stack::MAX`, `MAPPING_AREA` and
/// `PROGRAM_AREA` are this width's. Both widths' are here, whatever the
/// CPU built for, so a host test checks the 32-bit one too.
///
/// ```text
///                 64 bits                          32 bits
///   lowest        0x1_0000 (the kernel's elf.rs)   0x1_0000
///   fixed program from 4 MiB                       from 4 MiB
///   programs      0x1_0000_0000..0x101_0000_0000   0x0040_0000..0x3FF0_0000
///   mappings      0x1000_0000_0000..0x7000_0000_0000  0x4000_0000..0x7000_0000
///   stack top     0x7FFF_FFFF_0000 (1 GiB at most) 0x7FFF_0000 (128 MiB at most)
///   user end      0x8000_0000_0000                 0x8000_0000
/// ```
/// The shape of a program's half of the address space, per CPU (K169,
/// k169-sv39-1). Both are here, whatever the build is for, so that the
/// host's tests check the RISC-V numbers too.
pub mod user_space {
    /// Where a program's half ends and where its main stack ends.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Shape {
        /// The highest user address + 1.
        pub end: u64,
        /// The main stack ends just below this (`stack::TOP`).
        pub stack_top: u64,
    }

    /// 47 bits, 128 TiB: the lower half of four-level tables - x86-64's,
    /// AArch64's (TTBR0, 48-bit), LoongArch's.
    pub const WIDE: Shape = Shape { end: 0x0000_8000_0000_0000, stack_top: 0x0000_7FFF_FFFF_0000 };

    /// 38 bits, 256 GiB: the lower half of Sv39, the one paging mode
    /// every RV64 hart with an MMU has. The user's choice (2026-12-24,
    /// k169-2's journal, option (a)): one layout for every RISC-V 64
    /// machine, so a program sees the same addresses whether the kernel
    /// found Sv39 or Sv48 at boot. Under Sv48 the root's entry 0 alone
    /// holds it; boards whose cores lack Sv48 (SiFive's U74, T-Head's
    /// C906 and C910) run the same programs unchanged.
    pub const SV39: Shape = Shape { end: 0x0000_0040_0000_0000, stack_top: 0x0000_003F_FFFF_0000 };

    /// The shape of the CPU this is built for.
    pub const NATIVE: Shape = if cfg!(target_arch = "riscv64") { SV39 } else { WIDE };

    // Checked in every build, for whatever CPU (the host's tests run on a
    // PC only): RISC-V 64 has the 256 GiB half, every other CPU the
    // numbers it had before k169-sv39-1.
    // 64-bit builds only (a 32-bit CPU's half is `layout::W32`'s, K175).
    #[cfg(target_pointer_width = "64")]
    const _: () = assert!(if cfg!(target_arch = "riscv64") {
        crate::USER_END == 0x0000_0040_0000_0000 && crate::stack::TOP == 0x0000_003F_FFFF_0000
    } else {
        crate::USER_END == 0x0000_8000_0000_0000 && crate::stack::TOP == 0x0000_7FFF_FFFF_0000
    });

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_wide_shape_is_what_it_always_was() {
            // x86-64, AArch64 and LoongArch must not move (k169-sv39-1
            // changes RISC-V only): the numbers before it, written out.
            assert_eq!(WIDE.end, 0x0000_8000_0000_0000);
            assert_eq!(WIDE.stack_top, 0x0000_7FFF_FFFF_0000);
            if !cfg!(target_arch = "riscv64") {
                assert_eq!(crate::USER_END, 0x0000_8000_0000_0000);
                assert_eq!(crate::stack::TOP, 0x0000_7FFF_FFFF_0000);
            }
        }

        #[test]
        fn every_riscv_user_address_fits_sv39s_lower_half() {
            // Sv39: bits 63-39 copy bit 38; the lower half is bit 38 clear.
            assert_eq!(SV39.end, 1 << 38);
            assert!(SV39.stack_top < SV39.end && (SV39.end - 1) >> 38 == 0);
        }

        #[test]
        fn each_stack_ends_one_unmapped_page_group_below_the_end() {
            // 64 KiB below the end, as on the PC: room for the largest
            // page size (AArch64's 64 KiB, K205) between the stack and
            // the end.
            for shape in [WIDE, SV39] {
                assert_eq!(shape.end - shape.stack_top, 64 << 10, "{shape:?}");
                assert_eq!(shape.stack_top % (64 << 10), 0, "{shape:?}");
                assert!(shape.stack_top - super::super::stack::MAX > 0, "{shape:?}");
            }
        }
    }
}

pub mod layout {
    use core::ops::Range;

    pub struct UserLayout {
        pub user_end: u64,
        pub stack_top: u64,
        pub stack_max: u64,
        pub mapping_area: Range<u64>,
        pub program_area: Range<u64>,
    }

    pub const W64: UserLayout = UserLayout {
        user_end: 0x0000_8000_0000_0000,
        stack_top: 0x0000_7FFF_FFFF_0000,
        stack_max: 1 << 30,
        mapping_area: 0x0000_1000_0000_0000..0x0000_7000_0000_0000,
        program_area: 0x1_0000_0000..0x101_0000_0000,
    };

    /// The 2 GiB of a 32-bit program. Position-independent programs
    /// from 4 MiB to just under 1 GiB, with a 1 MiB gap under the
    /// mapping area: the kernel places a program below
    /// `MAPPING_AREA.start` less a page, so the area must end below
    /// that, or a program put at its very top would not load.
    pub const W32: UserLayout = UserLayout {
        user_end: 0x8000_0000,
        stack_top: 0x7FFF_0000,
        stack_max: 128 << 20,
        mapping_area: 0x4000_0000..0x7000_0000,
        program_area: 0x0040_0000..0x3FF0_0000,
    };

    /// RISC-V 64's 256 GiB half (k169-sv39-1, `user_space::SV39`): the
    /// areas of the kernel's `memory::user_layout::SV39`, said here
    /// once more for programs (stack-night-1, where k175-4's layout met
    /// k169-sv39-2's; process.rs checks the two agree).
    pub const SV39: UserLayout = UserLayout {
        user_end: super::user_space::SV39.end,
        stack_top: super::user_space::SV39.stack_top,
        stack_max: 1 << 30,
        mapping_area: 0x10_0000_0000..0x38_0000_0000,
        program_area: 0x1_0000_0000..0x9_0000_0000,
    };

    #[cfg(target_pointer_width = "64")]
    pub const NATIVE: UserLayout = if cfg!(target_arch = "riscv64") { SV39 } else { W64 };
    #[cfg(target_pointer_width = "32")]
    pub const NATIVE: UserLayout = W32;

    /// What both layouts must be; checked at every build (so a 32-bit
    /// build checks the 32-bit one) and by the host tests.
    pub const fn sound(l: &UserLayout, top: u64) -> bool {
        const LOWEST: u64 = 0x1_0000; // the kernel's elf::LOWEST_ADDRESS
        const GAP: u64 = 1 << 20; // more than the biggest page (64 KiB)
        LOWEST < l.program_area.start
            && l.program_area.start < l.program_area.end
            && l.program_area.end + GAP <= l.mapping_area.start
            && l.mapping_area.start < l.mapping_area.end
            && l.mapping_area.end + super::stack::SHIFT_MAX + l.stack_max + 4096 <= l.stack_top
            && l.stack_top < l.user_end
            && l.user_end <= top
            && l.stack_top % 65536 == 0
            && l.program_area.start % (2 << 20) == 0
            && l.mapping_area.start % (2 << 20) == 0
            && l.mapping_area.end % (2 << 20) == 0
    }

    const _: () = assert!(sound(&W64, 0x0000_8000_0000_0000));
    const _: () = assert!(sound(&W32, 0x8000_0000));
    const _: () = assert!(sound(&SV39, super::user_space::SV39.end));
    const _: () = assert!(NATIVE.user_end == super::USER_END && NATIVE.stack_top == super::stack::TOP);
    const _: () = assert!(NATIVE.stack_max == super::stack::MAX);

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_64_bit_layout_is_as_it_was() {
            // The values before k175-4, written out again.
            assert_eq!(W64.user_end, 0x0000_8000_0000_0000);
            assert_eq!(W64.stack_top, 0x0000_7FFF_FFFF_0000);
            assert_eq!(W64.stack_max, 1 << 30);
            assert_eq!(W64.mapping_area, 0x0000_1000_0000_0000..0x0000_7000_0000_0000);
            assert_eq!(W64.program_area, 0x1_0000_0000..0x101_0000_0000);
            assert_eq!(super::super::USER_END, W64.user_end, "the host is 64-bit");
            assert_eq!(super::super::MAPPING_AREA, W64.mapping_area);
            assert_eq!(super::super::PROGRAM_AREA, W64.program_area);
        }

        #[test]
        fn the_32_bit_layout_fits_below_2_gib() {
            assert_eq!(W32.user_end, 0x8000_0000);
            for a in [&W32.program_area, &W32.mapping_area] {
                assert!(a.end <= W32.stack_top && a.end <= u64::from(u32::MAX), "{a:#x?}");
            }
            assert!(W32.program_area.end <= W32.mapping_area.start - 4096);
            // A program as big as the kernel's elf::MEMORY_MAX (1 GiB)
            // does not fit: the area is 1019 MiB.
            assert_eq!(W32.program_area.end - W32.program_area.start, 1019 << 20);
            assert!(sound(&W32, 0x8000_0000) && sound(&W64, 0x0000_8000_0000_0000));
        }

        #[test]
        fn soundness_catches_overlaps() {
            let bad = |f: fn(&mut UserLayout)| {
                let mut l = UserLayout { mapping_area: W32.mapping_area.clone(), program_area: W32.program_area.clone(), ..W32 };
                f(&mut l);
                !sound(&l, 0x8000_0000)
            };
            assert!(bad(|l| l.program_area.end = l.mapping_area.start), "no gap under the mappings");
            assert!(bad(|l| l.mapping_area.end = 0x7400_0000), "mappings into the stack");
            assert!(bad(|l| l.stack_max = 256 << 20), "a stack into the mappings");
            assert!(bad(|l| l.user_end = 0x8000_1000), "past the kernel's half");
            assert!(bad(|l| l.stack_top = 0x7FFF_8000), "the top not 64 KiB aligned");
            assert!(bad(|l| l.program_area.start = 0x1_0000), "programs at the lowest address");
            assert!(bad(|l| l.stack_top = l.user_end), "the stack top at the end");
        }

        #[test]
        fn the_riscv_layout_is_sound_and_the_kernel_s() {
            // stack-night-1: abi's SV39 layout and the kernel's user_layout::SV39 must agree.
            assert!(sound(&SV39, 1 << 38));
            assert_eq!(SV39.user_end, 1 << 38);
            assert_eq!((SV39.program_area.start, SV39.program_area.end), (0x1_0000_0000, 0x9_0000_0000));
            assert_eq!((SV39.mapping_area.start, SV39.mapping_area.end), (0x10_0000_0000, 0x38_0000_0000));
        }
    }
}

/// Exit code the kernel records for a process it killed for a fault.
pub const KILLED: i64 = -1000;
/// Exit code of a process ended by process_kill.
pub const STOPPED: i64 = -1001;
/// Exit code of a program that ended itself because nobody was reading
/// its standard output any more: the other end of the stream was
/// closed. Not the kernel's doing - the program's runtime exits with
/// this when a write finds no reader - but agreed here, so that whoever
/// started the program can tell it from a failure. In `yes | given`
/// this is how `yes` ends.
pub const NO_READER: i64 = -1002;

/// The display service's messages: the first byte says which.
pub mod display {
    /// Followed by a FramebufferInfo: what to draw on. Sent by init to
    /// each display it starts, before anything else - and to each
    /// terminal (`term`, K115), which works out its window's size and
    /// cells from the screen's (`gui::terminal`).
    pub const INFO: u8 = 1;
    /// Followed by terminal bytes to show. Since K115 the display only
    /// passes them on, in order, to the terminal (`term`), which draws
    /// them in its window.
    pub const TEXT: u8 = 2;
    /// Followed by a number of ticks (u64 LE, at most STALL_MAX): a
    /// test - the display does nothing for that long, as if stuck.
    pub const STALL: u8 = 3;
    /// The size of the memory init keeps for the terminal's text, so
    /// that it outlives any one terminal process (`term`, K115; the
    /// display's own text before it): 2 MiB - since K43 each of the
    /// grid's 320 x 120 cells is a whole character, four bytes (150 KiB),
    /// and since K117 its table of marks is kept beside them, 4096
    /// entries of 16 bytes (64 KiB). Since K269 each cell has its look
    /// (colours, style: 150 KiB more) and the main screen is kept aside
    /// while a full-screen program has the alternate one (300 KiB); and
    /// since K270 the lines scrolled off the top are kept too, 768 KiB of
    /// history - about 1.4 MiB in all, rounded up.
    pub const KEPT_SIZE: u64 = 2 * 1024 * 1024;
    /// Followed by a `Pointer`: what a mouse or a tablet did. Sent by
    /// the drivers of pointing devices (kbd for the PC's PS/2 mouse,
    /// hid for virtio ones), on a send-only copy of this channel.
    pub const POINTER: u8 = 4;
    /// Nothing follows. The desktop benchmark (K114): the display times
    /// one composition of the whole screen, and a window dragged a pixel
    /// at a time, and prints what they cost. Sent by the shell
    /// (`display bench`).
    pub const BENCH: u8 = 5;
    /// After BENCH, the one byte that asks instead for the composition
    /// benchmark (k229-measure-1, `display bench compose`): the whole
    /// screen, a line, a scroll and a drag, each frame timed, with the
    /// windows solid and translucent - the software baseline K229's GPU
    /// steps are compared with. BENCH alone is unchanged.
    pub const BENCH_COMPOSE: u8 = 1;
    /// After BENCH (k229-blend-2): windows' memory no longer kept as
    /// the GPU's textures (`display bench textures off`) - every such
    /// window let go and composed on the CPU again - or every window's
    /// kept so (`on`; by default only translucent windows are, until
    /// the first of these). For the tests and the measurements that
    /// compare the two pictures and costs; a display without a GPU that
    /// composes takes them and changes nothing.
    pub const BENCH_TEXTURES_OFF: u8 = 2;
    pub const BENCH_TEXTURES_ON: u8 = 3;
    /// Followed by a count (u32 LE, at most KEYS_MAX): the desktop
    /// benchmark's key to screen - the display times each of the next
    /// that many keys from its arrival to the screen showing the
    /// terminal's echo of it, and prints the median and the worst. Sent
    /// by the shell (`display keys N`).
    pub const KEYS: u8 = 6;
    /// The most keys one KEYS measures.
    pub const KEYS_MAX: u32 = 200;
    /// Followed by a key code (u16 LE, Linux's numbering: 42 left Shift,
    /// 29 left Control, 30 A) and 1 if it went down, 0 if up: every key
    /// pressed or released, Shift and Control alone included - besides
    /// the bytes the same key makes for a terminal (K42). Sent by the
    /// keyboard drivers (kbd, hid, usb) on their copy of this channel.
    pub const KEY: u8 = 7;
    pub const KEY_SIZE: usize = 4;

    /// A KEY message.
    pub fn key_message(code: u16, down: bool) -> [u8; KEY_SIZE] {
        let code = code.to_le_bytes();
        [KEY, code[0], code[1], u8::from(down)]
    }

    /// KEY's last byte in `keys_up_message` (K285): not a key, but "a
    /// keyboard's driver has just started - every key a driver said was
    /// down is up". The display then lets go of each key it holds down,
    /// as if each had come up: told to the window that heard its down,
    /// its repeat stopped. A driver that ends (a crash, a kill) never
    /// says its keys' ups; without this the display repeated the last
    /// one for good after a restart (suspend64's "zJJJJ...") and took the
    /// key's next press for one more repeat. The code bytes are 0.
    ///
    /// In this four-byte form the display cannot tell which driver a key
    /// came from, so it lets go of every driver's keys; the drivers send
    /// the five-byte forms (`key_from_message`, `keys_up_from_message`),
    /// and a restart lets go of its own driver's keys only. A display
    /// older than this passes the message over (its last byte is not 0
    /// or 1).
    pub const KEYS_UP: u8 = 2;

    /// The KEYS_UP message: sent by each keyboard driver once, as it
    /// starts, before any key of its own.
    pub fn keys_up_message() -> [u8; KEY_SIZE] {
        [KEY, 0, 0, KEYS_UP]
    }

    /// KEY with its driver (K285, small-display-1): the four bytes of
    /// `key_message` or `keys_up_message`, then the driver's number (a
    /// KEY_FROM_* below). The display keeps each driver's keys apart, so
    /// a driver that starts again lets go of its own keys only - a USB
    /// keyboard's restart no longer lets go of a key held on the PS/2
    /// one. The four-byte forms stay what they were (driver 0, unknown):
    /// a KEYS_UP without a driver lets go of every driver's keys. The
    /// display and the drivers ship together in one system image: a
    /// display older than this drops every five-byte KEY (its match
    /// takes four bytes only), so the drivers that send it need this
    /// display (idl/display.idl's Key says the same).
    pub const KEY_FROM_SIZE: usize = 5;
    /// The drivers' numbers: kbd (PS/2), hid (virtio input), usbhid,
    /// btd (Bluetooth). One process each, however many keyboards it
    /// drives - a restart is the process's.
    pub const KEY_FROM_PS2: u8 = 1;
    pub const KEY_FROM_VIRTIO: u8 = 2;
    pub const KEY_FROM_USB: u8 = 3;
    pub const KEY_FROM_BLUETOOTH: u8 = 4;
    /// How many drivers' numbers there are, 0 (unknown) included: a
    /// KEY whose fifth byte is this or more is not one.
    pub const KEY_SOURCES: usize = 5;

    /// A KEY message with its driver's number.
    pub fn key_from_message(code: u16, down: bool, source: u8) -> [u8; KEY_FROM_SIZE] {
        let [kind, low, high, down] = key_message(code, down);
        [kind, low, high, down, source]
    }

    /// The KEYS_UP message with its driver's number: that driver's keys
    /// let go, no other's.
    pub fn keys_up_from_message(source: u8) -> [u8; KEY_FROM_SIZE] {
        [KEY, 0, 0, KEYS_UP, source]
    }

    /// Followed by a keyboard layout's name (ASCII, 1 to LAYOUT_NAME_MAX
    /// bytes, "us" or "dvorak"): the characters keys make from now on
    /// (K116). The display turns every keyboard's keys into characters
    /// itself, so the layout is chosen there, while running. Sent by the
    /// shell (`display layout NAME`), which checks the name first.
    pub const LAYOUT: u8 = 8;
    pub const LAYOUT_NAME_MAX: usize = 16;

    /// Nothing follows. A test (K115): the display passes it on to the
    /// terminal (`term`), which crashes on it - to show that the screen
    /// and the other windows stay, and that init starts a new terminal
    /// with the text as it was. Sent by the shell (`display crash
    /// terminal`).
    pub const CRASH_TERMINAL: u8 = 9;

    /// Nothing follows, and one handle comes with it: the sending end of
    /// a channel for the answer (K44). The terminal says how big it is -
    /// SIZE, then its columns and rows (u16 LE each), `size_answer` - as
    /// a Unix terminal answers TIOCGWINSZ. Sent by whoever has the
    /// screen (the shell's `stty size`, a C program's `ioctl`) to the
    /// terminal: `term` where there is a screen, the serial port's driver
    /// where there is not.
    pub const SIZE: u8 = 10;
    pub const SIZE_ANSWER: usize = 5;

    /// A terminal's answer to SIZE.
    pub fn size_answer(columns: u16, rows: u16) -> [u8; SIZE_ANSWER] {
        let (c, r) = (columns.to_le_bytes(), rows.to_le_bytes());
        [SIZE, c[0], c[1], r[0], r[1]]
    }

    /// Followed by a number of ticks (u64 LE, at most STALL_MAX): a test
    /// (K?-lost-key) - the display reads none of its messages for that
    /// long, keys included, but answers init's pings, so it is not
    /// replaced. The keyboards' drivers find its queue full, and must
    /// hold the keys typed meanwhile, not drop them. Sent by the shell
    /// (`display deaf SECONDS`).
    pub const DEAF: u8 = 11;

    /// Followed by one byte of mode flags (K?-line-discipline): how the
    /// terminal treats the keys typed - termios's `c_lflag`, its part
    /// that is here. Sent by whoever has the screen to the terminal
    /// (`term`, or the serial port's driver): the shell's `stty raw`, a C
    /// program's `tcsetattr` (J85). The shell sends MODE_DEFAULT again
    /// after a job in the foreground has ended, as a Unix shell puts the
    /// terminal back after a program that left it raw.
    ///
    ///   MODE_CANONICAL  the terminal edits the line (Backspace, Ctrl+D)
    ///                   and sends it whole at Enter - ICANON; without
    ///                   it each key is sent as it comes
    ///   MODE_ECHO       the terminal shows what is typed - ECHO
    ///   MODE_SIGNALS    Ctrl+C is not a key: the line is dropped, and
    ///                   Ctrl+C sent alone, which the shell turns into
    ///                   SIGINT for the job in the foreground - ISIG
    ///   MODE_PASTE      a paste comes between ESC [ 200 ~ and ESC [ 201 ~
    ///                   (term-16), so the reader knows it from typing -
    ///                   xterm's DECSET 2004, asked without writing it to
    ///                   the screen (a serial console would show it).
    ///                   Not part of MODE_DEFAULT; outside the canonical
    ///                   mode only; ignored where there is no paste.
    pub const MODE: u8 = 12;
    pub const MODE_CANONICAL: u8 = 1;
    pub const MODE_ECHO: u8 = 2;
    pub const MODE_SIGNALS: u8 = 4;
    pub const MODE_PASTE: u8 = 8;
    /// A terminal's mode when it starts: all three, as a Unix terminal's.
    pub const MODE_DEFAULT: u8 = MODE_CANONICAL | MODE_ECHO | MODE_SIGNALS;

    /// MODE's long form (K45, k45-tty-1): the mode byte, then termios's
    /// special characters (`c_cc`) - CHARS bytes, in the order of the
    /// CHAR_* indices: the keys that interrupt, quit and suspend (with
    /// MODE_SIGNALS), that erase a character, the line and a word, and
    /// that end the input (with MODE_CANONICAL), then VMIN and VTIME.
    /// A C program's tcsetattr sends it. A character DISABLED
    /// (`_POSIX_VDISABLE`) is no key's: that job is off. The short form,
    /// `[MODE, mode]` alone, is the mode with CHARS_DEFAULT - what the
    /// shell sends to put the terminal back after a job, so a program
    /// that changed its keys and ended leaves them as they were.
    ///
    /// The terminal turns a signal key into the shell's word for it -
    /// "\x03" SIGINT, "\x1c" SIGQUIT, "\x1a" SIGTSTP, each sent alone
    /// (`stream::INTERRUPT`, `QUIT`, `SUSPEND`) - whatever key it is,
    /// and an end-of-input key into "\x04" (`stream::END`). VMIN and
    /// VTIME are kept by the terminal but timed by the reader (libc's
    /// read): the terminal sends each key as it comes in a raw mode, and
    /// only the reader knows when its read began.
    pub const CHARS: usize = 9;
    pub const CHAR_INTR: usize = 0;
    pub const CHAR_QUIT: usize = 1;
    pub const CHAR_ERASE: usize = 2;
    pub const CHAR_KILL: usize = 3;
    pub const CHAR_EOF: usize = 4;
    pub const CHAR_SUSP: usize = 5;
    pub const CHAR_WERASE: usize = 6;
    pub const CHAR_MIN: usize = 7;
    pub const CHAR_TIME: usize = 8;
    /// A special character that is off (POSIX's `_POSIX_VDISABLE`,
    /// '\0' in TheTaaJ's termios.h): no key is it.
    pub const DISABLED: u8 = 0;
    /// The characters a terminal starts with, as Linux's: Ctrl+C, Ctrl+\,
    /// DEL, Ctrl+U, Ctrl+D, Ctrl+Z, Ctrl+W; VMIN 1, VTIME 0.
    pub const CHARS_DEFAULT: [u8; CHARS] = [0x03, 0x1c, 0x7f, 0x15, 0x04, 0x1a, 0x17, 1, 0];
    /// The long form's size.
    pub const MODE_LONG: usize = 2 + CHARS;

    /// MODE's long form: `mode` and `chars`.
    pub fn mode_message(mode: u8, chars: &[u8; CHARS]) -> [u8; MODE_LONG] {
        let mut message = [0u8; MODE_LONG];
        message[0] = MODE;
        message[1] = mode;
        message[2..].copy_from_slice(chars);
        message
    }

    /// Whether a reader in `mode` with `chars` times its reads (VMIN,
    /// VTIME), and by what: None in the canonical mode, and for VMIN 1
    /// with VTIME 0 - a read as always, a key when one comes.
    pub fn timed_read(mode: u8, chars: &[u8; CHARS]) -> Option<(u8, u8)> {
        let (min, time) = (chars[CHAR_MIN], chars[CHAR_TIME]);
        (mode & MODE_CANONICAL == 0 && (min, time) != (1, 0)).then_some((min, time))
    }

    /// The mode and the characters a MODE message says - the short form's
    /// characters CHARS_DEFAULT; None if it is not a MODE message of
    /// either size.
    pub fn mode_of_message(message: &[u8]) -> Option<(u8, [u8; CHARS])> {
        match message {
            [MODE, mode] => Some((*mode, CHARS_DEFAULT)),
            [MODE, mode, chars @ ..] if chars.len() == CHARS => {
                let mut kept = [0u8; CHARS];
                kept.copy_from_slice(chars);
                Some((*mode, kept))
            }
            _ => None,
        }
    }

    /// Nothing follows (K?-line-discipline): the reader of the keys waits
    /// for the next piece - a line, or in a raw mode a key. Until it
    /// says so the terminal keeps what is typed, unseen, and edits and
    /// shows it only then: a command shows up where the shell takes it,
    /// not in the middle of the output of the one before. Ctrl+C is not
    /// kept. Sent by the shell to its screen when it waits for a line, or
    /// for a program that asked for input (abi::stream::WANT). Saying it
    /// twice is saying it once; a terminal starts as if it had been said.
    pub const READ: u8 = 13;

    /// Nothing follows. A test (K?-window-manager): the display passes it
    /// on to the window manager (`wm`), which crashes on it - to show that
    /// the screen, the windows and the keys stay, and that init starts a
    /// new manager which finds the windows where they were. Sent by the
    /// shell (`display crash wm`), along the terminal's link.
    pub const CRASH_WM: u8 = 14;

    /// One byte follows: the pointer's acceleration (K46), 0 (off: a
    /// mouse's every count a pixel) to ACCEL_MAX. A tablet is never
    /// accelerated. Sent by the shell (`display accel LEVEL`), along the
    /// terminal's link; the tests that click at exact pixels after a
    /// mouse's moves set 0 first.
    pub const ACCEL: u8 = 15;
    pub const ACCEL_MAX: u8 = 3;

    /// One byte follows, 1 or 0 (K127): high contrast on or off - the
    /// frames, the panel and the menu in black, white and yellow. From
    /// the shell (`display contrast on|off`), along the terminal's link.
    pub const CONTRAST: u8 = 16;

    /// One byte follows, 1 to 3 (K127): the magnifier - the desktop round
    /// the pointer that many times bigger, 1 for none (`display zoom N`).
    pub const ZOOM: u8 = 17;

    /// One byte follows, 1 or 0 (K127): the screen reader on or off -
    /// the focus, the menus, the system's screen and the windows' new
    /// text said aloud (`display reader on|off`, or Ctrl+Alt+S).
    pub const READER: u8 = 18;

    /// Nothing follows. A test (K204): the display ends at once, as a
    /// crash would end it, and init starts it again - to show that the
    /// programs' windows are kept in its hold and come back where they
    /// were, their programs never knowing. Sent by the shell (`display
    /// crash`), along the terminal's link.
    pub const CRASH: u8 = 19;

    /// One byte follows, 0 or 1 (K231): the dark theme or the light one
    /// - the frames, the panel, the menu and the desktop, and every
    /// window's program told (`gui::protocol::Event::Light`). High
    /// contrast, when on, wins over both. 20 is power-1's BLANK.
    pub const THEME: u8 = 21;

    /// To a terminal, from one of its shells (K271): a new pane's shell,
    /// asked for by `stream::PANE` - two handles, the channel its screen
    /// comes on (the receiving end) and the one its keys go to (the
    /// sending end). Nothing else follows.
    pub const PANE: u8 = 22;

    /// One byte follows, 1 to 4 (K232): the desktop on that many of a
    /// virtio GPU's outputs, side by side - those the host has enabled
    /// at their own size, the others (a monitor it reports as not
    /// connected, as Linux's `xrandr --output ... --auto` does) at
    /// 1024x768. Ctrl+Alt+P switches between one and two. 23: 22 is
    /// `PANE`, Track B's term-3, which took it first (the mailbox).
    pub const MONITORS: u8 = 23;

    /// One byte follows, 1 or 0 (K231): reduce motion - the windows'
    /// animations (opening, minimising, restoring) off, or on again.
    /// High contrast turns them off too, whatever this says. For people
    /// whom movement on the screen makes unwell, and for slow machines.
    /// From a window's setting (`search`'s "reduce motion on").
    pub const REDUCE_MOTION: u8 = 24;

    /// To a terminal, from its shell (term-18): the shell's directory,
    /// as `stream::directory_of` takes it - told at a prompt when it
    /// changed, so the terminal can keep each pane's for the next start.
    /// What follows is the path; nothing else - or nothing at all: the
    /// shell's is not one that can be told (too long, a control
    /// character), and the terminal forgets the one it had. 25: 24 is Track F's
    /// REDUCE_MOTION (desktop-18), claimed first (the mailbox).
    pub const DIRECTORY: u8 = 25;

    /// From a touchscreen's driver (K232): the fingers on the screen now,
    /// `Touch`. (25 is term-18's DIRECTORY.)
    pub const TOUCH: u8 = 26;

    /// From the file chooser (K279), and only on the channel the display
    /// made for one choice - never on this one, where anyone who may
    /// send could claim to be the chooser: the user's choice -
    /// `gui::chooser::Chosen` (a status, the name), with the file picked
    /// as one handle, open to read or to write. The display passes it to
    /// the window that asked.
    pub const CHOSEN: u8 = 27;

    /// One byte follows, minutes (0 never, at most 240): how long
    /// without a key or the pointer before the screen goes off (K244).
    /// A request of the display protocol (`Blank`, `display blank N`)
    /// and a window's Setting (the window protocol's `kind`). 20, not
    /// 19: 19 is `desktop-3`'s CRASH (agreed in the mailbox, MaK-WSL 10).
    pub const BLANK: u8 = 20;

    /// One byte follows, 1 or 0 (K127, access-keys-1): sticky keys on or
    /// off - a modifier pressed and let go alone held for the next key,
    /// twice locked (`input::access`). Off by default. From the shell
    /// (`display sticky on|off`), a window's Setting (`search`), or the
    /// keyboard itself: Shift pressed five times.
    pub const STICKY_KEYS: u8 = 28;

    /// One byte follows (K127, access-keys-1): slow keys - a key counts
    /// only once held that many ticks of 10 ms (30, 300 ms, is X's
    /// default); 0 off, the default. From the shell (`display slowkeys
    /// on|off|MS`), a window's Setting, or the right Shift held 8 s.
    pub const SLOW_KEYS: u8 = 29;

    /// One byte follows (K127, bounce-mouse-keys-1): bounce keys - a key pressed
    /// again within that many ticks of 10 ms of its own release is
    /// ignored, press and release (30, 300 ms, is X's default); 0 off,
    /// the default. From the shell (`display bouncekeys on|off|MS`) or a
    /// window's Setting (`search`).
    pub const BOUNCE_KEYS: u8 = 30;

    /// One byte follows, 1 or 0 (K127, bounce-mouse-keys-1): mouse keys on or
    /// off - the numeric keypad moves the pointer and presses its buttons
    /// (`input::mousekeys`, X's acceleration). Off by default. From the
    /// shell (`display mousekeys on|off`), a window's Setting, or the
    /// keyboard itself: Shift+Alt+NumLock.
    pub const MOUSE_KEYS: u8 = 31;

    /// Two bytes follow (K232, desktop-k232-1): an output (0 to 3, the
    /// GPU's scanout order; 0 the one monitor of any other screen) and
    /// its scale - 1 to 3 chosen by hand, or 0, automatic: the one its
    /// size calls for (`gui::screen::scale`). The desktop is laid out
    /// again, each window drawing at its monitor's new scale if its
    /// program can. From the shell: `display scale N|auto [OUTPUT]`.
    /// 32: every number below is taken on every branch (checked
    /// 2026-12-25).
    pub const SCALE: u8 = 32;
    /// One byte follows, 0, 1 or 2 (K231, m8-small-1): text in grey, or
    /// for an LCD with RGB or BGR stripes (`gui::subpixel`) - the
    /// display's own and every window's program told
    /// (`gui::protocol::Event::Subpixel`); kept by settingsd as
    /// `desktop.text`. From the settings window, or the shell (`display
    /// text grey|rgb|bgr`).
    pub const SUBPIXEL: u8 = 33; // 32 is SCALE (MaK-WSL's desktop-k232-1, stacked earlier)

    /// One byte follows, 0 to 4 (K127, m8-small-1): mouse keys' speed,
    /// slowest to fastest (`input::mousekeys::SPEEDS`; 2, the default, is
    /// X's acceleration) - how soon the pointer is at full speed and how
    /// fast that is. Kept by settingsd in `desktop.access`. From the
    /// settings window or the shell (`display mousekeys speed N`).
    pub const MOUSE_KEYS_SPEED: u8 = 34;

    /// Three bytes follow, red, green and blue (look-1): the accent colour
    /// - the focused window's title bar and edge, the start button, and
    /// every window's focus ring and selection, its program told
    /// (`gui::protocol::Event::Accent`); kept by settingsd as
    /// `desktop.accent` (`gui::accent`). Any colour: the display works out
    /// text that reads on it. High contrast, when on, wins. From the
    /// settings window's Appearance page, `search` or the shell (`display
    /// accent blue|#rrggbb`). 36: 35 is login-screen-1's FORGET
    /// (provisional, checked at merge).
    pub const ACCENT: u8 = 36;

    /// One byte follows, 1 on or 0 off (look-1): transparency - the
    /// panel and the start menu frosted glass (what lies under them
    /// blurred, their colour over it at the least opacity that keeps
    /// their text AA), and windows' own opacity (`OPACITY`) shown; off,
    /// all of them solid. High contrast turns it off whatever it says.
    /// Kept by settingsd as `desktop.transparency` (`gui::blur`). From
    /// Settings' Appearance page or the shell (`display transparency
    /// on|off`).
    pub const TRANSPARENCY: u8 = 38;

    /// Two bytes follow (look-1's theme packs): the windows' corners'
    /// radius, 0 to 8 (`look::RADIUS_MAX`), and the shadows' strength,
    /// 0 none to 3 (2 as before, `compose::shadow_of`). Kept by
    /// settingsd as `desktop.shape` (`look::SHAPE_SETTING`). From the
    /// shell (`display shape CORNERS SHADOW`) or a pack (`setting pack
    /// load`, which writes the setting).
    pub const SHAPE: u8 = 37;

    /// Three bytes follow (look-2, `docs/design/look.md` §6): the
    /// cursor's theme (0 thetaaj, 1 dark), its size (1 to 4) and the
    /// icons' theme (0 thetaaj, 1 mono) - 255 in any leaves that part as
    /// it is (`gui::cursor::LEAVE`). Kept by settingsd as
    /// `desktop.themes`. From the shell (`display cursor THEME [SIZE]`,
    /// `display icons THEME`). 39: provisional, the next free on
    /// 2027-01-01 in TheKernel's branches as last fetched (checked at
    /// merge).
    pub const THEMES: u8 = 39;

    /// The columns and rows in an answer to SIZE; None if it is not one.
    pub fn size_of_answer(answer: &[u8]) -> Option<(u16, u16)> {
        match *answer {
            [SIZE, c0, c1, r0, r1] => Some((u16::from_le_bytes([c0, c1]), u16::from_le_bytes([r0, r1]))),
            _ => None,
        }
    }

    /// A LAYOUT message and its length; None for a name that is empty,
    /// too long, or not ASCII.
    pub fn layout_message(name: &[u8]) -> Option<([u8; 1 + LAYOUT_NAME_MAX], usize)> {
        if name.is_empty() || name.len() > LAYOUT_NAME_MAX || !name.is_ascii() {
            return None;
        }
        let mut message = [0u8; 1 + LAYOUT_NAME_MAX];
        message[0] = LAYOUT;
        message[1..1 + name.len()].copy_from_slice(name);
        Some((message, 1 + name.len()))
    }

    /// A pointer's report: moved by (x, y) pixels (`absolute` false,
    /// right and down positive), or is at (x, y), each 0..=ABSOLUTE_MAX
    /// across the screen (`absolute` true); and the buttons held, a bit
    /// each (1 left, 2 right, 4 middle).
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub struct Pointer {
        pub absolute: bool,
        pub x: i32,
        pub y: i32,
        pub buttons: u8,
        /// The scroll wheel's clicks, positive away from the user (K46).
        pub wheel: i8,
    }

    /// The range of an absolute position on each axis.
    pub const ABSOLUTE_MAX: i32 = 0x7FFF;

    /// A finger on a touchscreen: the driver's number for it, the same
    /// from when it touches until it lifts (a virtio slot, a HID contact
    /// id - only told apart, never counted on to be small or in order),
    /// and where it is, 0..=ABSOLUTE_MAX across the screen as an
    /// absolute pointer's position is.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
    pub struct Contact {
        pub id: u8,
        pub x: u16,
        pub y: u16,
    }

    /// TOUCH (K232): every finger touching the screen now, as one frame -
    /// a finger that was in the last frame and is not in this one has
    /// lifted; no finger at all is the last frame of a touch. One form
    /// for every touchscreen's driver (virtio's multitouch, USB HID's
    /// digitizers), sent when anything changed; what the fingers mean
    /// (a tap, a drag, two-finger scrolling, a long press) is the
    /// display's, decided in one place (`gui::gesture`), so the drivers
    /// only say where fingers are.
    ///
    /// A touchscreen's driver sends these and no POINTER messages: the
    /// display moves the pointer itself, from the gestures.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
    pub struct Touch {
        pub contacts: [Contact; TOUCH_MAX],
        pub count: u8,
    }

    /// The most fingers a frame carries: Windows asks touchscreens for
    /// five; QEMU's multitouch device has ten slots. Fingers past these
    /// are left out by the driver.
    pub const TOUCH_MAX: usize = 10;

    impl Touch {
        /// TOUCH, then five bytes a finger: its number, x and y (u16 LE).
        pub const SIZE_MAX: usize = 1 + TOUCH_MAX * 5;

        /// The fingers, in the order the driver gave them.
        pub fn contacts(&self) -> &[Contact] {
            &self.contacts[..usize::from(self.count).min(TOUCH_MAX)]
        }

        /// Adds a finger; false if the frame is full (it is left out).
        /// A position past ABSOLUTE_MAX is put on the edge.
        pub fn push(&mut self, id: u8, x: i32, y: i32) -> bool {
            let n = usize::from(self.count);
            if n >= TOUCH_MAX {
                return false;
            }
            let at = |v: i32| v.clamp(0, ABSOLUTE_MAX) as u16;
            self.contacts[n] = Contact { id, x: at(x), y: at(y) };
            self.count += 1;
            true
        }

        /// The message and its length.
        pub fn to_message(&self) -> ([u8; Touch::SIZE_MAX], usize) {
            let mut message = [0u8; Touch::SIZE_MAX];
            message[0] = TOUCH;
            let mut n = 1;
            for contact in self.contacts() {
                message[n] = contact.id;
                message[n + 1..n + 3].copy_from_slice(&contact.x.to_le_bytes());
                message[n + 3..n + 5].copy_from_slice(&contact.y.to_le_bytes());
                n += 5;
            }
            (message, n)
        }

        /// None unless `message` is a whole TOUCH message: whole fingers,
        /// at most TOUCH_MAX, each inside the range, no number twice (a
        /// driver's mistake the gestures could not make sense of).
        pub fn from_message(message: &[u8]) -> Option<Touch> {
            let (&kind, rest) = message.split_first()?;
            if kind != TOUCH || rest.len() % 5 != 0 || rest.len() / 5 > TOUCH_MAX {
                return None;
            }
            let mut touch = Touch::default();
            for finger in rest.chunks_exact(5) {
                let x = u16::from_le_bytes([finger[1], finger[2]]);
                let y = u16::from_le_bytes([finger[3], finger[4]]);
                if i32::from(x) > ABSOLUTE_MAX || i32::from(y) > ABSOLUTE_MAX || touch.contacts().iter().any(|c| c.id == finger[0]) {
                    return None;
                }
                touch.push(finger[0], i32::from(x), i32::from(y));
            }
            Some(touch)
        }
    }

    impl Pointer {
        /// The whole message: POINTER, then whether absolute (0 or 1),
        /// x and y (i32 LE), the buttons, the wheel (i8, K46).
        pub const SIZE: usize = 1 + 1 + 4 + 4 + 1 + 1;

        pub fn to_message(&self) -> [u8; Pointer::SIZE] {
            let mut message = [0u8; Pointer::SIZE];
            message[0] = POINTER;
            message[1] = u8::from(self.absolute);
            message[2..6].copy_from_slice(&self.x.to_le_bytes());
            message[6..10].copy_from_slice(&self.y.to_le_bytes());
            message[10] = self.buttons;
            message[11] = self.wheel as u8;
            message
        }

        /// None unless `message` is a whole POINTER message, absolute
        /// positions inside their range.
        pub fn from_message(message: &[u8]) -> Option<Pointer> {
            let message: &[u8; Pointer::SIZE] = message.try_into().ok()?;
            if message[0] != POINTER || message[1] > 1 {
                return None;
            }
            let x = i32::from_le_bytes([message[2], message[3], message[4], message[5]]);
            let y = i32::from_le_bytes([message[6], message[7], message[8], message[9]]);
            let absolute = message[1] == 1;
            if absolute && !((0..=ABSOLUTE_MAX).contains(&x) && (0..=ABSOLUTE_MAX).contains(&y)) {
                return None;
            }
            Some(Pointer { absolute, x, y, buttons: message[10], wheel: message[11] as i8 })
        }
    }
}

/// A ping: the one message a service's ping channel carries - this
/// byte, and one handle, a channel to answer on. The answer is one
/// byte. For services with no requests to answer otherwise (the
/// display, the keyboard driver), so that init can tell a service that
/// is running from one that only exists.
pub const PING: u8 = 1;

/// The longest a service can be asked to play dead (the STALL test
/// requests): 30 seconds of 100 Hz ticks.
pub const STALL_MAX: u64 = 3000;

/// The screen, as the kernel describes it to init: a linear framebuffer
/// of `pitch` bytes per line, each pixel `bpp` bits with its red, green
/// and blue channels at the given bit positions. Sent as bytes, in a
/// message, with a handle to the framebuffer's memory object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FramebufferInfo {
    pub width: u32,
    pub height: u32,
    pub pitch: u32,
    pub bpp: u8,
    pub red_size: u8,
    pub red_shift: u8,
    pub green_size: u8,
    pub green_shift: u8,
    pub blue_size: u8,
    pub blue_shift: u8,
}

impl FramebufferInfo {
    pub const SIZE: usize = 19;

    pub fn to_bytes(&self) -> [u8; Self::SIZE] {
        let mut b = [0; Self::SIZE];
        b[0..4].copy_from_slice(&self.width.to_le_bytes());
        b[4..8].copy_from_slice(&self.height.to_le_bytes());
        b[8..12].copy_from_slice(&self.pitch.to_le_bytes());
        b[12..].copy_from_slice(&[
            self.bpp,
            self.red_size,
            self.red_shift,
            self.green_size,
            self.green_shift,
            self.blue_size,
            self.blue_shift,
        ]);
        b
    }

    pub fn from_bytes(b: &[u8]) -> Option<FramebufferInfo> {
        if b.len() != Self::SIZE {
            return None;
        }
        let u32_at = |o: usize| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
        Some(FramebufferInfo {
            width: u32_at(0),
            height: u32_at(4),
            pitch: u32_at(8),
            bpp: b[12],
            red_size: b[13],
            red_shift: b[14],
            green_size: b[15],
            green_shift: b[16],
            blue_size: b[17],
            blue_shift: b[18],
        })
    }
}

/// The kernel's state, for `system_info`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SystemInfo {
    pub ticks: u64,
    pub ticks_per_second: u64,
    pub frames_total: u64,
    pub frames_free: u64,
    pub heap_used: u64,
    pub heap_total: u64,
    pub processes: u64,
    pub threads: u64,
    pub channels: u64,
    /// How many CPUs run programs.
    pub cpus: u64,
    /// Ticks in which a CPU was running something other than its idle
    /// thread, added up over all the CPUs. `ticks` is time on the
    /// clock; this is work done. On one CPU it can grow no faster than
    /// `ticks`; on four, up to four times as fast.
    pub busy_ticks: u64,
}

impl SystemInfo {
    pub const WORDS: usize = 11;

    pub fn to_words(&self) -> [u64; Self::WORDS] {
        [
            self.ticks,
            self.ticks_per_second,
            self.frames_total,
            self.frames_free,
            self.heap_used,
            self.heap_total,
            self.processes,
            self.threads,
            self.channels,
            self.cpus,
            self.busy_ticks,
        ]
    }

    pub fn from_words(w: [u64; Self::WORDS]) -> SystemInfo {
        SystemInfo {
            ticks: w[0],
            ticks_per_second: w[1],
            frames_total: w[2],
            frames_free: w[3],
            heap_used: w[4],
            heap_total: w[5],
            processes: w[6],
            threads: w[7],
            channels: w[8],
            cpus: w[9],
            busy_ticks: w[10],
        }
    }

    /// The longer reply (K282 step 2, the ask word agreed with
    /// TheJat-WSL, mail 250 - as ENERGY_INFO's `energy::IDLE_ASK`): a
    /// reader that puts `IRQ_ASK | cpus` in the first word of `out` -
    /// room for `cpus` CPUs - gets, after the WORDS words, IRQ_HEADER
    /// words (IRQ_VERSION, the CPUs there are, the CPUs reported) and
    /// then each reported CPU's time in interrupt handlers since the
    /// boot, in nanoseconds: the time `irq-time-1` keeps out of every
    /// thread's CPU time. SYSTEM_INFO then returns how many words it
    /// wrote. A reader that does not ask (`taaj::system_info` zeroes
    /// the word) gets the WORDS words and 0, as before - and so does a
    /// reader that asks of a kernel without it: 0 words said.
    pub const IRQ_ASK: u64 = 0x4952_5154_0000_0000; // "IRQT"
    pub const IRQ_ASK_MASK: u64 = 0xFFFF_FFFF_0000_0000;
    pub const IRQ_VERSION: u64 = 1;
    pub const IRQ_HEADER: usize = 3;
    /// The words of a longer reply with room for `cpus` CPUs.
    pub const fn words_with_irq(cpus: usize) -> usize {
        Self::WORDS + Self::IRQ_HEADER + cpus
    }

    /// The longer reply read back: `words` as written, `said` what
    /// SYSTEM_INFO returned. The CPUs there are, and each reported CPU's
    /// interrupt nanoseconds - fewer than there are if the room was
    /// short. None from a kernel without it, or a version not known.
    pub fn irq_from_words(words: &[u64], said: u64) -> Option<(u64, &[u64])> {
        let said = usize::try_from(said).ok()?.min(words.len());
        let header = words.get(Self::WORDS..Self::WORDS + Self::IRQ_HEADER)?;
        if said < Self::WORDS + Self::IRQ_HEADER || header[0] != Self::IRQ_VERSION {
            return None;
        }
        let reported = usize::try_from(header[2]).ok()?;
        let start = Self::WORDS + Self::IRQ_HEADER;
        let per_cpu = words.get(start..start.checked_add(reported)?.min(said))?;
        Some((header[1], per_cpu))
    }

    /// The longer reply with the time by kind too (irq-time-3, K282 step
    /// 3; proposed in mail 383, agreed by TheJat-WSL in mail 289): a
    /// reader that puts `IRQ_SOURCES_ASK | cpus` in the first word gets
    /// `IRQ_ASK`'s reply unchanged, then one word - the kinds there are
    /// - and then each kind's nanoseconds in interrupt handlers since the
    /// boot, summed over every CPU, in `irq_source::NAMES`' order. A
    /// second ask word rather than `IRQ_VERSION` 2: a new version would
    /// make `irq_from_words` refuse every reply until each reader knew
    /// both. `IRQ_ASK`'s readers are untouched.
    pub const IRQ_SOURCES_ASK: u64 = 0x4952_5153_0000_0000; // "IRQS"
    /// The words of a reply with the time by kind, room for `cpus` CPUs
    /// and every kind this reader knows.
    pub const fn words_with_irq_sources(cpus: usize) -> usize {
        Self::words_with_irq(cpus) + 1 + irq_source::NAMES.len()
    }

    /// The time by kind read back: `words` as written, `said` what
    /// SYSTEM_INFO returned. None from a kernel without it (nothing said
    /// after the CPUs, or an `IRQ_ASK` reply); a kernel with more kinds
    /// than there is room for gives as many as fit, and no more than
    /// were written are read.
    pub fn irq_sources_from_words(words: &[u64], said: u64) -> Option<&[u64]> {
        let said = usize::try_from(said).ok()?.min(words.len());
        let (_, per_cpu) = Self::irq_from_words(words, said as u64)?;
        let at = Self::WORDS + Self::IRQ_HEADER + per_cpu.len();
        if said <= at {
            return None;
        }
        let kinds = usize::try_from(words[at]).ok()?;
        words.get(at + 1..(at + 1).checked_add(kinds)?.min(said))
    }
}

/// The kinds of interrupt whose time is kept apart (irq-time-3), in the
/// order SYSTEM_INFO's `IRQ_SOURCES_ASK` reply gives them. The kernel's
/// `irqtime::Source::name` reads its names here, so the two lists can't
/// drift apart. **Never add a kind under `IRQ_SOURCES_ASK`:** a reader
/// sized its room for this list (`words_with_irq_sources`) and the
/// kernel, which cannot know the room, writes every kind it has - a
/// longer list would write past an older reader's room. A new kind needs
/// a new ask word (or a room field in the ask), with the new kinds at
/// the end so the reading side's "as many as fit" still holds.
pub mod irq_source {
    pub const NAMES: [&str; 7] = ["timer", "serial", "keyboard", "device", "reschedule", "tlb", "other"];
}

#[cfg(test)]
mod irq_reply_test {
    use super::SystemInfo;

    #[test]
    fn the_longer_reply_reads_back_and_an_old_kernel_s_does_not() {
        extern crate std;
        let mut words = std::vec![0u64; SystemInfo::words_with_irq(4)];
        // A kernel without it: the 11 words, 0 said.
        assert_eq!(SystemInfo::irq_from_words(&words, 0), None);
        // Two CPUs there, both reported.
        words[11..16].copy_from_slice(&[SystemInfo::IRQ_VERSION, 2, 2, 1_500, 70]);
        assert_eq!(SystemInfo::irq_from_words(&words, 16), Some((2, &[1_500u64, 70][..])));
        // Eight there, room for four: four reported, and the reader can
        // tell it was cut.
        words[11..13].copy_from_slice(&[SystemInfo::IRQ_VERSION, 8]);
        words[13] = 4;
        words[14..18].copy_from_slice(&[1, 2, 3, 4]);
        assert_eq!(SystemInfo::irq_from_words(&words, 18), Some((8, &[1u64, 2, 3, 4][..])));
        // A version not known, or a count past what was written.
        words[11] = 2;
        assert_eq!(SystemInfo::irq_from_words(&words, 18), None);
        words[11] = SystemInfo::IRQ_VERSION;
        words[13] = 9;
        assert_eq!(SystemInfo::irq_from_words(&words, 18).map(|(_, c)| c.len()), Some(4));
        // The ask word is not anything taaj::system_info leaves there.
        assert_ne!(SystemInfo::IRQ_ASK & SystemInfo::IRQ_ASK_MASK, 0);
    }

    #[test]
    fn the_time_by_kind_reads_back_after_the_cpus_and_not_from_an_irq_ask_reply() {
        extern crate std;
        use super::irq_source::NAMES;
        assert_ne!(SystemInfo::IRQ_SOURCES_ASK & SystemInfo::IRQ_ASK_MASK, SystemInfo::IRQ_ASK);
        assert_eq!(SystemInfo::IRQ_SOURCES_ASK & !SystemInfo::IRQ_ASK_MASK, 0);
        let mut words = std::vec![0u64; SystemInfo::words_with_irq_sources(2)];
        assert_eq!(words.len(), 11 + 3 + 2 + 1 + NAMES.len());
        // An IRQ_ASK reply (two CPUs, nothing after): its CPUs as
        // before, no kinds.
        words[11..16].copy_from_slice(&[SystemInfo::IRQ_VERSION, 2, 2, 1_500, 70]);
        assert_eq!(SystemInfo::irq_sources_from_words(&words, 16), None);
        assert_eq!(SystemInfo::irq_from_words(&words, 16), Some((2, &[1_500u64, 70][..])));
        // A kernel without either: nothing.
        assert_eq!(SystemInfo::irq_sources_from_words(&words, 0), None);
        // The kinds read back after the CPUs.
        words[16] = 3;
        words[17..20].copy_from_slice(&[1_000, 20, 5]);
        assert_eq!(SystemInfo::irq_sources_from_words(&words, 20), Some(&[1_000u64, 20, 5][..]));
        assert_eq!(SystemInfo::irq_from_words(&words, 20), Some((2, &[1_500u64, 70][..])));
        // More kinds than this reader has room for: as many as fit.
        words[16] = 99;
        let all = 17 + NAMES.len();
        assert_eq!(SystemInfo::irq_sources_from_words(&words, all as u64).map(<[u64]>::len), Some(NAMES.len()));
        // Cut short: no more than written.
        words[16] = NAMES.len() as u64;
        assert_eq!(SystemInfo::irq_sources_from_words(&words, 19).map(<[u64]>::len), Some(2));
        // Only the count written, no kind: none.
        assert_eq!(SystemInfo::irq_sources_from_words(&words, 17), Some(&[][..]));
    }
}

/// What the memory manager is told (MEMORY_MANAGER, K86).
pub mod memory_manager {
    /// How long a program waits for memory before it is ended after all.
    pub const WAIT_TICKS: u64 = 500;

    /// One running process (MEMORY_HOLDERS).
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct Holder {
        pub pid: u64,
        /// The name, padded with zeros.
        pub name: [u8; 16],
        /// The memory charged to it, in bytes (as ProcessEntry's).
        pub memory: u64,
        /// Whether it is a system process (SPAWN_SYSTEM): keeper, init, a
        /// service. init starts the shell's programs too, without it.
        pub system: bool,
        /// Its threads that wait for memory now.
        pub waiting: u64,
    }

    impl Holder {
        pub const WORDS: usize = 6;

        pub fn to_words(&self) -> [u64; Self::WORDS] {
            let name = |half: usize| u64::from_le_bytes(core::array::from_fn(|n| self.name[half * 8 + n]));
            [self.pid, name(0), name(1), self.memory, u64::from(self.system), self.waiting]
        }

        pub fn from_words(w: [u64; Self::WORDS]) -> Holder {
            let mut name = [0; 16];
            name[..8].copy_from_slice(&w[1].to_le_bytes());
            name[8..].copy_from_slice(&w[2].to_le_bytes());
            Holder { pid: w[0], name, memory: w[3], system: w[4] != 0, waiting: w[5] }
        }

        pub fn name(&self) -> &str {
            let end = self.name.iter().position(|&b| b == 0).unwrap_or(16);
            core::str::from_utf8(&self.name[..end]).unwrap_or("?")
        }
    }
}

/// One process, for `process_list`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ProcessEntry {
    pub pid: u64,
    /// The name, padded with zeros.
    pub name: [u8; 16],
    /// None while it runs.
    pub exit_code: Option<i64>,
    /// The CPU time its threads have used, in nanoseconds (as
    /// clock::PROCESS_CPU); for an ended process, all it ever used.
    pub cpu_ns: u64,
    /// The memory charged to it, in bytes: its program's pages, its
    /// stack, what it reserved and touched, the memory objects it made
    /// (its account, TheTaaJ K141).
    pub memory: u64,
    /// Its threads that have not ended.
    pub threads: u64,
    /// The handles it holds.
    pub handles: u64,
    /// How many times its threads waited and were woken (K247: each
    /// wake-up costs power - a CPU brought out of its idle state -
    /// beyond its CPU time).
    pub wakeups: u64,
    /// The scheduling group it is in (K100, k100-proc-group-1): the
    /// number of the group its own share sits in - the job, or the
    /// group its starter handed it (`startup::GROUP`) - so that the
    /// processes sharing one share show the same number. 0: in none,
    /// at the top among the sessions. A number to show only: a group is
    /// reached through a handle, never through this. Added as the last
    /// word (WORDS 9 -> 10), as `wakeups` was: every program that asks
    /// for the list is built with the kernel.
    pub group: u64,
}

impl ProcessEntry {
    pub const WORDS: usize = 10;
    const RUNNING: u64 = i64::MIN as u64;

    pub fn to_words(&self) -> [u64; Self::WORDS] {
        let name = |half: usize| u64::from_le_bytes(self.name[half * 8..half * 8 + 8].try_into().unwrap());
        [self.pid, name(0), name(1), self.exit_code.map_or(Self::RUNNING, |c| c as u64), self.cpu_ns, self.memory, self.threads, self.handles, self.wakeups, self.group]
    }

    pub fn from_words(w: [u64; Self::WORDS]) -> ProcessEntry {
        let mut name = [0; 16];
        name[..8].copy_from_slice(&w[1].to_le_bytes());
        name[8..].copy_from_slice(&w[2].to_le_bytes());
        ProcessEntry {
            pid: w[0],
            name,
            exit_code: (w[3] != Self::RUNNING).then_some(w[3] as i64),
            cpu_ns: w[4],
            memory: w[5],
            threads: w[6],
            handles: w[7],
            wakeups: w[8],
            group: w[9],
        }
    }

    pub fn name(&self) -> &str {
        let end = self.name.iter().position(|&b| b == 0).unwrap_or(16);
        core::str::from_utf8(&self.name[..end]).unwrap_or("?")
    }
}

/// A PCI device the kernel set up for a driver, as described to init:
/// sent as b"pci" and these bytes, with handles to its resources -
/// its registers (I/O ports, or the memory they are in), DMA memory
/// and, if `msix` or `msi`, its interrupt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PciDeviceInfo {
    pub bus: u8,
    pub device: u8,
    pub function: u8,
    pub vendor_id: u16,
    pub device_id: u16,
    /// The I/O port BAR: first port, and how many. Zero for a device
    /// whose registers are in memory.
    pub io_base: u16,
    pub io_size: u16,
    /// Physically contiguous memory for the device to read and write:
    /// where it is (what the device must be told) and how big.
    pub dma_physical: u64,
    pub dma_size: u64,
    /// MSI-X is on, with message 0 going to the interrupt handle.
    pub msix: bool,
    /// What kind of device, by the PCI standard's numbering: class,
    /// subclass, programming interface (01.06.01 is an AHCI controller).
    pub class: u8,
    pub subclass: u8,
    pub interface: u8,
    /// For a device whose registers are in memory: the memory BAR's
    /// physical address and size. The registers handle (the first) is
    /// then a memory object of it, mapped uncached. Zero otherwise.
    pub registers: u64,
    pub registers_size: u64,
    /// MSI (the older, simpler kind: one message, in configuration
    /// space) is on, going to the interrupt handle.
    pub msi: bool,
}

impl PciDeviceInfo {
    pub const SIZE: usize = 48;

    /// Whether the registers handle is memory (not I/O ports).
    pub const fn registers_in_memory(&self) -> bool {
        self.registers_size != 0
    }

    pub fn to_bytes(&self) -> [u8; Self::SIZE] {
        let mut b = [0; Self::SIZE];
        b[0..3].copy_from_slice(&[self.bus, self.device, self.function]);
        b[3..5].copy_from_slice(&self.vendor_id.to_le_bytes());
        b[5..7].copy_from_slice(&self.device_id.to_le_bytes());
        b[7..9].copy_from_slice(&self.io_base.to_le_bytes());
        b[9..11].copy_from_slice(&self.io_size.to_le_bytes());
        b[11..19].copy_from_slice(&self.dma_physical.to_le_bytes());
        b[19..27].copy_from_slice(&self.dma_size.to_le_bytes());
        b[27] = u8::from(self.msix);
        b[28..31].copy_from_slice(&[self.class, self.subclass, self.interface]);
        b[31..39].copy_from_slice(&self.registers.to_le_bytes());
        b[39..47].copy_from_slice(&self.registers_size.to_le_bytes());
        b[47] = u8::from(self.msi);
        b
    }

    pub fn from_bytes(b: &[u8]) -> Option<PciDeviceInfo> {
        if b.len() != Self::SIZE {
            return None;
        }
        let u16_at = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
        let u64_at = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap_or([0; 8]));
        Some(PciDeviceInfo {
            bus: b[0],
            device: b[1],
            function: b[2],
            vendor_id: u16_at(3),
            device_id: u16_at(5),
            io_base: u16_at(7),
            io_size: u16_at(9),
            dma_physical: u64_at(11),
            dma_size: u64_at(19),
            msix: b[27] != 0,
            class: b[28],
            subclass: b[29],
            interface: b[30],
            registers: u64_at(31),
            registers_size: u64_at(39),
            msi: b[47] != 0,
        })
    }
}

/// What a device handle (call::DEVICE) can be asked (K75, TheTaaJ
/// entry 171). The kernel hands every PCI function and every virtio
/// place it finds to init, the same way: a description and this one
/// handle. Which driver gets it is init's business, and what the
/// device needs - which BAR, which kind of interrupt, how much DMA
/// memory - the driver's and init's: no kind of device is known to the
/// kernel, and a new driver needs no change to it.
pub mod device {
    /// Reads its configuration space (PCI only): `argument` is the
    /// offset, plus the width (1, 2 or 4 bytes, aligned to it) shifted
    /// left by 16. The value. Reading changes nothing a driver can use
    /// against anyone else, so any of its first 256 bytes may be read
    /// (the PC's configuration ports reach no further);
    /// writing is not offered - the BARs, the command register and the
    /// interrupt structures are the kernel's.
    pub const CONFIG_READ: u64 = 1;
    /// BAR `argument` (0 to 5; for a place in memory, 0 is its
    /// registers): a handle to it - I/O ports, or a memory object of it,
    /// mapped uncached - and a `Bar` at `out`. The first BAR asked for
    /// turns the device's decoding on (its DMA only BUS_MASTER does). A
    /// memory BAR holding MSI-X structures stops short of the first, whole pages
    /// only: an interrupt message is a memory write, and whoever could
    /// write the table could make the device write anywhere - unless
    /// the device's interrupt is MSI (asked for first), and MSI-X then
    /// stays off for good, its table inert. InvalidArgument for a BAR
    /// that is not there.
    pub const BAR: u64 = 2;
    /// Its interrupt, of the kind `argument` says (MSIX, MSI; WIRED
    /// for a place in memory, the line the device tree names): a
    /// handle to wait for it. A device has one kind of interrupt for
    /// good: asked again - a restarted driver - the same one, if of the
    /// same kind; NotFound if of another, as if the device had none of
    /// that kind (as it has not, from then on), and if it has none of
    /// that kind.
    ///
    /// With MSI-X, a device has several (K79): `interrupt(MSIX, n)`
    /// asks for its table's entry n, each a line of its own, raised on
    /// a CPU of its own where there are several (entry n on CPU n, round
    /// the CPUs) - an NVMe controller's queue n, a network card's ring
    /// n. NotFound past the device's table, or when the kernel has no
    /// line left. Entry 0 is `interrupt(MSIX, 0)`, which is `MSIX`.
    pub const INTERRUPT: u64 = 3;
    /// `argument` pages of physically contiguous memory for the device
    /// to read and write: a memory object, and its physical address (a
    /// u64) at `out`. At most DMA_PAGES_MAX pages at once, and
    /// DMA_DEVICE_PAGES_MAX for one device in all.
    /// Whoever asks keeps it: init does, so that a restarted driver
    /// gets the same memory, and memory the device may still write is
    /// never freed (journal entry 66).
    pub const DMA: u64 = 4;
    /// The device may do DMA while the handle this returns, or a copy of
    /// it, is open (K77, TheTaaJ entry 172): bus mastering is switched on
    /// with the first, and off when the last closes - its driver ended,
    /// whatever the way - so that a device whose driver died writes no
    /// more memory until a new driver asks again. The driver resets its
    /// device first thing, as it does. A place in memory (virtio-mmio)
    /// has no such switch: there the handle changes nothing.
    pub const BUS_MASTER: u64 = 5;
    /// Whether the device's DMA sees the CPUs' caches (K164): 1 if so -
    /// every PC's, and an AArch64 device the device tree calls
    /// "dma-coherent" - or 0, when its driver must call `dma_sync`
    /// around each transfer. Nothing at `out`.
    pub const COHERENT: u64 = 6;
    /// Memory of the driver's own - the memory object `argument`, plain
    /// memory (not a pager's, not a device's) - for the device to read
    /// and write if the handle holds WRITE (and the object is not
    /// sealed), or only to read if it holds just READ (K221: data a
    /// client lent read-only, for a disk to write out; then bit 0 of the
    /// address given back is set - the address itself is page-aligned)
    /// (K80): a handle
    /// to the mapping, and the address the device knows it by, at
    /// `out`. In: the u64 at `out` is how many bits of address the
    /// device can make (32 for a 32-bit device; 0 for 64), and the
    /// address is below that. The pages are the device's, one unbroken
    /// run in its addresses however scattered they are in memory, until
    /// the handle closes: then the device reaches them no more, and the
    /// object can be sealed again.
    ///
    /// Only through an IOMMU (K27), which confines the device to what is
    /// mapped: NotFound without one - a driver then copies through the
    /// device's DMA memory, as before. NotFound too for a device that
    /// does not see the CPUs' caches (`COHERENT` 0, k206-1): the
    /// driver's memory is cached, and only the device's DMA memory is
    /// mapped uncached for it.
    pub const DMA_MAP: u64 = 7;
    /// `argument` pages for a display controller's screens (K232): one
    /// memory object made of runs of contiguous pages, each at most
    /// DMA_PAGES_MAX - the CPU maps it as one, as one framebuffer; the
    /// GPU takes it as a list of pieces (virtio-gpu's
    /// RESOURCE_ATTACH_BACKING has one entry a run). At `out`, room for
    /// `1 + 2 * PIECES_MAX` u64s: how many runs, then each run's physical
    /// address and pages. Only a display controller (PCI class 3): a
    /// screen is the one buffer a device needs that is bigger than
    /// DMA_PAGES_MAX - one 1024x768 screen is 3 MiB - and at most
    /// SCREENS_PAGES_MAX in all, besides its DMA. Kept by whoever asks,
    /// as DMA is. NotFound for any other device.
    pub const DMA_PIECES: u64 = 8;
    /// The device's power state (K83, devpower-1): `argument` is the
    /// D-state, D0 (on) or D3HOT (off, still answering its
    /// configuration; D1/D2 where it has them) - for a driver whose
    /// device is idle. Its state before. Returns once the device may be
    /// used again: back in D0, a device the change reset has its BARs,
    /// command register and MSI as before - the driver sets up the rest
    /// of it, as after its own reset. A device left asleep is woken when
    /// a driver next asks for a BAR. NotFound without PCI power
    /// management; InvalidArgument for a state it does not have. 9:
    /// claimed as 8 with devpower-1, but 8 is desktop-6's DMA_PIECES,
    /// claimed first (docs/merge-plans/devices.md, N).
    pub const POWER: u64 = 9;
    pub const D0: u64 = 0;
    pub const D3HOT: u64 = 3;
    /// Where the device's wired interrupt arrives (K14, PCI only): the
    /// firmware's routing (`_PRT`), worked out by the power service from
    /// the ACPI tables and told here, so that the kernel - which reads no
    /// AML - can wire the pin. `argument` is `route(gsi, level,
    /// active_low)`. Once: AccessDenied after that, and after the device
    /// was given an interrupt of any kind. Then `INTERRUPT`'s WIRED is
    /// that line, shared with any other device the board wires to it.
    /// InvalidArgument for a device not on PCI, or a GSI no interrupt
    /// controller has. 10: 8 is `DMA_PIECES` (desktop-6, claimed first)
    /// and 9 `POWER` (devpower-1) - docs/merge-plans/devices.md, N.
    pub const ROUTE: u64 = 10;
    /// K14: where this PCI function's pin `argument` (1-4, INTA#-INTD#)
    /// arrives on a root bus - through every PCI-to-PCI bridge above it,
    /// each rotating it by the slot below (the bridge specification's
    /// swizzle) - for asking the firmware's `_PRT` (power's `Route`),
    /// which describes root buses only. The answer: `at_root(bus, slot,
    /// pin, bridges)`; for a function on a root bus, its own. InvalidArgument
    /// for a pin out of range, a device not on PCI, or bridges that loop.
    /// 11, after ROUTE (devices.md, N).
    pub const PIN_AT_ROOT: u64 = 11;
    /// K14's bridges: the PCI-to-PCI bridges above this PCI function,
    /// from the root bus down, for power's `RoutePath` - a bridge with a
    /// `_PRT` of its own (a PC's root port, often) routes its slots'
    /// pins itself, and the swizzle stops there; only power, which reads
    /// the firmware, knows which. The answer: `path(bus, bridges)`, each
    /// bridge `device << 3 | function` on the bus above it; none for a
    /// function on a root bus. InvalidArgument for a device not on PCI,
    /// bridges that loop, or more than `PATH_BRIDGES_MAX` of them (then
    /// PIN_AT_ROOT and power's `Route`, the swizzle all the way up, as
    /// before). `argument` is not used. 12, after PIN_AT_ROOT.
    pub const PCI_PATH: u64 = 12;
    /// Most bridges PCI_PATH says: what fits its answer beside the bus
    /// and the count. A PC has a root port, and a switch's two ports
    /// under it at most, as a rule.
    pub const PATH_BRIDGES_MAX: usize = 6;
    /// K14 (prt-2): a window on this PCI function's configuration space,
    /// `[start, start + length)` (`window`): a new handle, of a kind of
    /// its own, on which only CONFIG_READ and CONFIG_WRITE may be asked -
    /// no BAR, no interrupt, no DMA. For power, which runs the firmware's
    /// AML: setting an interrupt link writes a chipset's own registers
    /// (an Intel LPC bridge's PIRQ routing, 0x60-0x6B). init makes it from
    /// the device handle it holds, for the range a service file names,
    /// and gives power the window alone. AccessDenied for a range over
    /// the standard header (below 0x40: the command register, the BARs, a
    /// bridge's buses) or over a capability the kernel keeps (power
    /// management, MSI, MSI-X, PCI Express) or cannot size; InvalidArgument
    /// for an empty range, one past 256 bytes, or a device not on PCI.
    /// The kernel says each window made, and each write. 13, after
    /// PCI_PATH.
    pub const CONFIG_WINDOW: u64 = 13;
    /// K14 (prt-2): writes configuration space through a window
    /// (CONFIG_WINDOW): `argument` is `config_write(offset, width, value)`,
    /// the width 1, 2 or 4 and the offset aligned to it, the whole write
    /// inside the window. Done as an access of that width, so a
    /// register's neighbours are not written. AccessDenied outside the
    /// window, and on a device handle: a device's own handle writes no
    /// configuration space (its driver's registers are its BARs). 14.
    pub const CONFIG_WRITE: u64 = 14;
    /// Intel's built-in graphics only (k217-kms-1): its IGD OpRegion -
    /// the memory through which the firmware tells the graphics driver
    /// its outputs (the VBT, at 0x400) and asks it for the backlight -
    /// as a memory object: the whole pages holding the
    /// `OPREGION_SIZE` bytes at the physical address the firmware wrote
    /// in the function's ASLS register (configuration 0xFC), mapped
    /// cached (it is firmware memory, not registers). The driver reads
    /// ASLS itself (CONFIG_READ) for where in the first page the region
    /// starts. Only if every byte of those pages is memory the
    /// firmware's map does not call usable - so an ASLS pointing into
    /// RAM gives nobody the kernel's or another program's pages.
    /// NotFound for a device that is not an Intel display controller
    /// (vendor 0x8086, class 3) or whose ASLS is 0 or all ones;
    /// AccessDenied for a region overlapping usable memory. `argument`
    /// and `out` are not used. 19, not 15: TheJat-WSL's k172-3 (s390x)
    /// took 15-18 for CHANNEL_START, CHANNEL_STATUS, CHANNEL_NOTIFY and
    /// CONSOLE_READ first, so both stack without a clash (mail 565).
    pub const OPREGION: u64 = 19;
    /// The IGD OpRegion's size: 8 KiB (its header's own size field and
    /// the ACPI tables' `OperationRegion` say so on every machine).
    pub const OPREGION_SIZE: u64 = 0x2000;

    /// A subchannel's (s390x, K172 k172-3: a device on the channel
    /// subsystem, described to init as an MmioDeviceInfo of version
    /// `MmioDeviceInfo::VERSION_CHANNEL`): one channel command, started.
    /// `argument` is a memory object of the caller's - plain, its own -
    /// and `out` is `channel_start(command, flags, count, offset)`: the
    /// command's data is `count` bytes at `offset` in that object, which
    /// the kernel finds the frames of and holds until the command ends.
    /// The kernel builds the command word itself (format 1) and starts
    /// it: the driver never names a physical address to the channel, and
    /// the only flag it may set is SLI (`CHANNEL_SLI`). The handle needs
    /// WRITE for a command that stores into memory (read, sense), READ
    /// for the others. One command at a time: QueueFull while one is
    /// running; NotFound for a subchannel that is gone. 15.
    pub const CHANNEL_START: u64 = 15;
    /// The last started command's ending status, once it has ended (its
    /// interrupt fires the device's line): `channel_status(device,
    /// subchannel, residual)` - the device status, the subchannel status
    /// and the count left over. NotFound if none has ended since the last
    /// ask (or none was started). 16.
    pub const CHANNEL_STATUS: u64 = 16;
    /// virtio-ccw's notification (DIAG 0x500, function 3): "queue
    /// `argument` has new buffers", for this subchannel and no other. The
    /// hypervisor's answer (a cookie). 17.
    pub const CHANNEL_NOTIFY: u64 = 17;
    /// The console's input (s390x, k172-3: the SCLP's VT220 console, on
    /// the handle init is given for its terminal): up to `argument` bytes
    /// typed, at most 256, copied to `out`, in the order typed. How many
    /// (0: none waiting; its line fires when some come). 18.
    pub const CONSOLE_READ: u64 = 18;
    /// CHANNEL_START's one flag a driver may give: suppress the
    /// incorrect-length indication.
    pub const CHANNEL_SLI: u8 = 0x20;

    /// CHANNEL_START's `out`: the command, its flags, how many bytes, and
    /// where in the memory object.
    pub const fn channel_start(command: u8, flags: u8, count: u16, offset: u32) -> u64 {
        (command as u64) << 56 | (flags as u64) << 48 | (count as u64) << 32 | offset as u64
    }

    /// CHANNEL_START's `out` read back: (command, flags, count, offset).
    pub const fn channel_start_of(word: u64) -> (u8, u8, u16, u32) {
        ((word >> 56) as u8, (word >> 48) as u8, (word >> 32) as u16, word as u32)
    }

    /// CHANNEL_STATUS's answer.
    pub const fn channel_status(device: u8, subchannel: u8, residual: u16) -> u64 {
        (device as u64) << 24 | (subchannel as u64) << 16 | residual as u64
    }

    /// CHANNEL_STATUS's answer read back: (device status, subchannel
    /// status, residual count).
    pub const fn channel_status_of(answer: u64) -> (u8, u8, u16) {
        ((answer >> 24) as u8, (answer >> 16) as u8, answer as u16)
    }

    /// Whether CHANNEL_STATUS's answer is a command done cleanly: channel
    /// end and device end, no unit check or exception, nothing wrong in
    /// the subchannel.
    pub const fn channel_ok(answer: u64) -> bool {
        let (device, subchannel, _) = channel_status_of(answer);
        device & 0x0C == 0x0C && device & 0x03 == 0 && subchannel == 0
    }

    /// A platform device (platform-dev-1, K220/K76; MaK-WSL's 589): a
    /// device the firmware names but no bus can be asked about - an
    /// AMD laptop's GPIO and I2C controllers, which only the AML
    /// describes, or a device-tree board's own devices (a PL061). Asked
    /// only of a **platform handle** (`Object::Platform`, offered to init
    /// as "platform"; init gives a copy to power alone, and keeps its own
    /// for the device table's `dt` rows), never of a device handle: a
    /// driver gets only the device that results, never the ask.
    ///
    /// `argument`:
    /// - on a machine with a device tree, the node's number from its
    ///   "dtnode" message (`DtNodeInfo::node`): the kernel takes the
    ///   range and the interrupt from its own reading of the tree, so the
    ///   asker names a node, never an address. `PLATFORM_ACPI` there is
    ///   AccessDenied.
    /// - on a PC, `PLATFORM_ACPI`, and `out` holds a `PlatformAsk`: the
    ///   range and the interrupt power read from the AML's `_CRS`. A node
    ///   number there is NotFound (a PC sends no "dtnode").
    ///
    /// Refused with AccessDenied (each said in the log):
    /// - a range not page-aligned (power rounds a controller's range out
    ///   to whole pages before asking; its driver adds the offset);
    /// - any page the firmware's map calls usable memory (or ACPI's
    ///   reclaimable and NVS memory, which the kernel maps as memory),
    ///   and the kernel's own pages;
    /// - a page overlapping a PCI BAR, another platform grant, the TPM's
    ///   page, an Intel display's OpRegion, the interrupt controllers'
    ///   own frames (LAPIC, I/O APIC; GIC, ITS, v2m; PLIC, APLIC,
    ///   IMSIC), or a device the kernel drives itself (its serial port,
    ///   clock, fw_cfg, IOMMU, a PCI host's windows);
    /// - on a PC, any page outside 0xFEC00000 to 4 GiB (where its
    ///   firmware-only devices are), an ACPI table's, the memory the SRAT
    ///   names, any the loader's map covers and does not call reserved
    ///   (persistent, unaccepted, soft-reserved, the firmware's own), a
    ///   CRB TPM's buffers; and every ask if the loader's map is cut short
    ///   or too old to say those kinds, or a table the kernel reads for
    ///   these could not be read (the third review of platform-dev-1);
    /// - after PLATFORM_SEAL, anything not granted before it;
    /// - an interrupt another holder has (a line already routed, a PCI
    ///   function's route, another grant's, a virtio place's), or one
    ///   of the kernel's: the timer's, the IPIs', the GIC's maintenance
    ///   and every private line (0-31 on a GIC); the PC's ISA 0, 1, 4,
    ///   12 and 2;
    /// InvalidArgument for a malformed ask (no size, wrapping, more than
    /// PLATFORM_SIZE_MAX, an interrupt no controller has).
    ///
    /// Asked again with the same node, or the very same range and
    /// interrupt: the same device (a restarted init or power). The answer
    /// is a device handle shaped like a PCI one's: BAR 0 its registers
    /// (mapped uncached, whole pages; `Bar::base` the first page),
    /// INTERRUPT(WIRED, 0) its line with the trigger and polarity asked
    /// (through the same wiring as ROUTE's, on the PC), COHERENT 1. No
    /// DMA, DMA_MAP, DMA_PIECES or BUS_MASTER (NotFound): a platform
    /// device has no PCI requester ID, so no IOMMU domain could confine
    /// it - K221's journal lists the drivers that never DMA, and these
    /// are among them. 20: main ends at 14, TheJat-WSL's k172 took 15-18
    /// and MaK-WSL's k217 OPREGION 19 (mail 589).
    pub const PLATFORM: u64 = 20;
    /// PLATFORM's argument on a PC: the ask is a `PlatformAsk` at `out`.
    pub const PLATFORM_ACPI: u64 = u64::MAX;
    /// PLATFORM's argument to seal (platform-dev-1's third review): from
    /// then on, for every holder of a platform handle, no new device is
    /// granted - a node or range not granted before is AccessDenied -
    /// while one asked again exactly as granted is still the same device
    /// (a restarted power's). Answers 0 and no handle; sealing again
    /// changes nothing. init seals once the boot is done; there is no
    /// unsealing.
    pub const PLATFORM_SEAL: u64 = u64::MAX - 1;
    /// The largest platform range: 16 MiB. A GPIO or I2C controller has
    /// a page or a few; anything bigger is not a controller's registers.
    pub const PLATFORM_SIZE_MAX: u64 = 16 << 20;

    /// Whether an IOMMU confines the device now (ddk-1, for the packaged
    /// drivers' manager, which starts a third party's driver only for a
    /// device it confines): bit `CONFINED_DMA` - a unit that translates
    /// claims it and it has a domain of its own, so its DMA reaches only
    /// what was given to it (its DMA memory, DMA_MAP's mappings) - never
    /// for a device the firmware reserves memory for (an RMRR); bit
    /// `CONFINED_INTERRUPTS` - the machine's
    /// interrupt messages are remapped and the hardware said so (VT-d's
    /// GSTS.IRES), so it cannot raise another device's vector or the
    /// kernel's. Both only for a device alone in its IOMMU group (ddk-2,
    /// docs/design/ddk.md "Isolation behind bridges"): on the root bus
    /// with a single function, as in ddk-1, or behind PCI Express root
    /// ports and switches whose every downstream-facing port has ACS SV,
    /// RR, CR and UF on (and every other function on the path's buses is
    /// such a port), no bridge to conventional PCI on the way, and no
    /// other function beside it unless each has ACS RR and CR on and none
    /// is a bridge or another program's (driven, mastering, or with DMA
    /// memory or an RMRR). A
    /// device the IOMMU translates but that is not alone: bits 0-1 are
    /// 0, bits 8-15 say why (`CONFINED_WHY_*`, `confined_why`) and bits
    /// 16-31 name the function at fault by its requester ID
    /// (`confined_at`). 0 where the kernel cannot say or the IOMMU does
    /// not translate it (no unit, one that
    /// does not translate, a device not on PCI, AMD-Vi's unconfirmed
    /// remapping, every CPU but the PC's for the interrupts). Changes
    /// nothing; `argument` and `out` are not used. 21, after PLATFORM.
    pub const CONFINED: u64 = 21;
    pub const CONFINED_DMA: u64 = 1;
    pub const CONFINED_INTERRUPTS: u64 = 2;
    /// Why a device is not alone (CONFINED's bits 8-15; kernel64::acs::Why).
    pub const CONFINED_WHY_NOT_ON_ROOT: u64 = 1;
    pub const CONFINED_WHY_CONVENTIONAL_BRIDGE: u64 = 2;
    pub const CONFINED_WHY_NO_ACS: u64 = 3;
    pub const CONFINED_WHY_ACS_OFF: u64 = 4;
    pub const CONFINED_WHY_SHARED: u64 = 5;
    pub const CONFINED_WHY_PHANTOM: u64 = 6;
    pub const CONFINED_WHY_NO_EXTENDED: u64 = 7;
    pub const CONFINED_WHY_NOT_EXPRESS: u64 = 8;
    pub const CONFINED_WHY_NOT_ENDPOINT: u64 = 9;
    pub const CONFINED_WHY_VIRTUAL_FUNCTIONS: u64 = 10;

    /// CONFINED's answer for a device not alone: `why`, and the function
    /// at fault's requester ID.
    pub const fn confined_not_alone(why: u64, at: u16) -> u64 {
        (why & 0xFF) << 8 | (at as u64) << 16
    }

    /// Why CONFINED's device is not alone (a `CONFINED_WHY_*`), or 0.
    pub const fn confined_why(bits: u64) -> u64 {
        (bits >> 8) & 0xFF
    }

    /// The requester ID (bus << 8 | device << 3 | function) of the
    /// function CONFINED's answer blames.
    pub const fn confined_at(bits: u64) -> u16 {
        (bits >> 16) as u16
    }

    /// A `CONFINED_WHY_*` in words, for a log line.
    pub const fn confined_words(why: u64) -> &'static str {
        match why {
            CONFINED_WHY_NOT_ON_ROOT => "its bridges do not lead to the root complex",
            CONFINED_WHY_CONVENTIONAL_BRIDGE => "behind a bridge to conventional PCI",
            CONFINED_WHY_NO_ACS => "a port or function on its way without the ACS it needs",
            CONFINED_WHY_ACS_OFF => "a port whose ACS is not on",
            CONFINED_WHY_SHARED => "it shares its IOMMU group with another function",
            CONFINED_WHY_PHANTOM => "phantom functions are on",
            CONFINED_WHY_NO_EXTENDED => "its extended configuration space (ACS) cannot be read",
            CONFINED_WHY_NOT_EXPRESS => "behind a PCI Express port but not PCI Express",
            CONFINED_WHY_NOT_ENDPOINT => "it is not an endpoint (a bridge's or a port's registers)",
            CONFINED_WHY_VIRTUAL_FUNCTIONS => "SR-IOV's virtual functions are on",
            _ => "not alone in its IOMMU group",
        }
    }

    /// Lowers the device's DMA budget (DMA_DEVICE_PAGES_MAX) to
    /// `argument` pages - never raises it - for every holder of it, for
    /// good (ddk-1): the packaged drivers' manager asks its driver's DMA
    /// memory, then limits the device to it, so the driver cannot pin
    /// more of its own. Memory already given is not taken back. Needs
    /// the handle's DUPLICATE right (the manager's copy has it, its
    /// driver's not). 22.
    pub const DMA_LIMIT: u64 = 22;

    /// PLATFORM's ask on a PC: the registers, whole pages, and the
    /// interrupt (`route(gsi, level, active_low)`, or `NO_ROUTE`).
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct PlatformAsk {
        pub start: u64,
        pub size: u64,
        pub route: u64,
    }

    /// A `PlatformAsk` without an interrupt: its driver polls.
    pub const NO_ROUTE: u64 = u64::MAX;

    impl PlatformAsk {
        pub const SIZE: usize = 24;

        pub fn to_bytes(&self) -> [u8; Self::SIZE] {
            let mut b = [0; Self::SIZE];
            b[0..8].copy_from_slice(&self.start.to_le_bytes());
            b[8..16].copy_from_slice(&self.size.to_le_bytes());
            b[16..24].copy_from_slice(&self.route.to_le_bytes());
            b
        }

        pub fn from_bytes(b: &[u8]) -> Option<PlatformAsk> {
            if b.len() != Self::SIZE {
                return None;
            }
            let u64_at = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap_or([0; 8]));
            Some(PlatformAsk { start: u64_at(0), size: u64_at(8), route: u64_at(16) })
        }

        /// The interrupt asked for: (gsi, level, active_low), None for
        /// none, Err for bits `route_of` does not read.
        pub fn interrupt(&self) -> Result<Option<(u32, bool, bool)>, ()> {
            match self.route {
                NO_ROUTE => Ok(None),
                route => route_of(route).map(Some).ok_or(()),
            }
        }
    }

    /// The kinds of interrupt.
    pub const MSIX: u64 = 1;
    pub const MSI: u64 = 2;
    pub const WIRED: u64 = 3;

    /// Most DMA pages asked for at once: 2 MiB, physically contiguous.
    pub const DMA_PAGES_MAX: u64 = 512;
    /// Most DMA pages for one device in all: 8 MiB. An AHCI controller
    /// with several disks has memory for each (ahci-ports-3): the system
    /// disk's 257 pages and up to three more times as many. (It was
    /// DMA_PAGES_MAX: the first further disk's was refused.)
    pub const DMA_DEVICE_PAGES_MAX: u64 = 4 * DMA_PAGES_MAX;
    /// The most runs DMA_PIECES makes: room for runs shorter than
    /// DMA_PAGES_MAX when memory has no long one free.
    pub const PIECES_MAX: usize = 64;
    /// The most DMA_PIECES pages for one display controller: 32 MiB -
    /// two 2560x1600 screens, or a 2560x1440 one beside a 1024x768.
    pub const SCREENS_PAGES_MAX: u64 = 16 * DMA_PAGES_MAX;

    /// INTERRUPT's argument: the kind, and which of its entries (K79;
    /// only MSI-X has more than entry 0).
    pub const fn interrupt(kind: u64, index: u64) -> u64 {
        kind | index << 16
    }

    /// ROUTE's argument: global system interrupt `gsi`, level-triggered
    /// or edge, active low or high.
    pub const fn route(gsi: u32, level: bool, active_low: bool) -> u64 {
        gsi as u64 | (level as u64) << 32 | (active_low as u64) << 33
    }

    /// ROUTE's argument read back: (gsi, level, active_low), or None for
    /// bits beyond them.
    pub const fn route_of(argument: u64) -> Option<(u32, bool, bool)> {
        if argument >> 34 != 0 {
            return None;
        }
        Some((argument as u32, argument >> 32 & 1 == 1, argument >> 33 & 1 == 1))
    }

    /// PIN_AT_ROOT's answer: the root bus, the slot there, the pin (1-4)
    /// there, and how many bridges were crossed.
    pub const fn at_root(bus: u8, slot: u8, pin: u8, bridges: u8) -> u64 {
        bus as u64 | (slot as u64) << 8 | (pin as u64) << 16 | (bridges as u64) << 24
    }

    /// PIN_AT_ROOT's answer read back: (bus, slot, pin, bridges), or None
    /// for a slot past 31, a pin not 1-4, or bits beyond them.
    pub const fn at_root_of(answer: u64) -> Option<(u8, u8, u8, u8)> {
        let (slot, pin) = ((answer >> 8) as u8, (answer >> 16) as u8);
        if answer >> 32 != 0 || slot > 31 || pin < 1 || pin > 4 {
            return None;
        }
        Some((answer as u8, slot, pin, (answer >> 24) as u8))
    }

    /// PCI_PATH's answer: the root bus, the count, and each bridge's
    /// `device << 3 | function` from the root down, a byte each from bit
    /// 16. None for more than PATH_BRIDGES_MAX bridges.
    pub fn path(bus: u8, bridges: &[u8]) -> Option<u64> {
        if bridges.len() > PATH_BRIDGES_MAX {
            return None;
        }
        let mut answer = bus as u64 | (bridges.len() as u64) << 8;
        for (k, &bridge) in bridges.iter().enumerate() {
            answer |= (bridge as u64) << (16 + 8 * k);
        }
        Some(answer)
    }

    /// PCI_PATH's answer read back: the root bus, the bridges' bytes
    /// (the first `count` of the array), and `count`. None for a count
    /// past PATH_BRIDGES_MAX or bits beyond the bridges it counts.
    pub fn path_of(answer: u64) -> Option<(u8, [u8; PATH_BRIDGES_MAX], usize)> {
        let count = (answer >> 8) as u8 as usize;
        // Six bridges fill the word: a shift by 64 is no shift in Rust
        // (and a panic in a debug build), so checked, nothing beyond.
        if count > PATH_BRIDGES_MAX || answer.checked_shr(16 + 8 * count as u32).unwrap_or(0) != 0 {
            return None;
        }
        let mut bridges = [0u8; PATH_BRIDGES_MAX];
        for (k, bridge) in bridges.iter_mut().enumerate().take(count) {
            *bridge = (answer >> (16 + 8 * k)) as u8;
        }
        Some((answer as u8, bridges, count))
    }

    /// CONFIG_READ's argument.
    pub const fn config(offset: u64, width: u64) -> u64 {
        offset | width << 16
    }

    /// CONFIG_WINDOW's argument: the first offset, and how many bytes.
    pub const fn window(start: u16, length: u16) -> u64 {
        start as u64 | (length as u64) << 16
    }

    /// CONFIG_WINDOW's argument read back: `[start, end)`, end up to
    /// 0x10000 (checked against 256 by the kernel). None for bits past
    /// the length.
    pub const fn window_of(argument: u64) -> Option<(u16, u32)> {
        if argument >> 32 != 0 {
            return None;
        }
        let start = argument as u16;
        Some((start, start as u32 + (argument >> 16) as u16 as u32))
    }

    /// CONFIG_WRITE's argument: the offset, the width (1, 2 or 4) and the
    /// value, in the low 16 bits, the next 8 and the high 32.
    pub const fn config_write(offset: u16, width: u8, value: u32) -> u64 {
        offset as u64 | (width as u64) << 16 | (value as u64) << 32
    }

    /// CONFIG_WRITE's argument read back: the offset, the width and the
    /// value. None for a width not 1, 2 or 4, an offset not aligned to
    /// it, a value wider than it, or bits 24-31 set.
    pub const fn config_write_of(argument: u64) -> Option<(u16, u8, u32)> {
        let (offset, width, value) = (argument as u16, (argument >> 16) as u8, (argument >> 32) as u32);
        let fits = match width {
            1 => value <= 0xFF,
            2 => value <= 0xFFFF,
            4 => true,
            _ => false,
        };
        if !fits || offset % width as u16 != 0 || (argument >> 24) as u8 != 0 {
            return None;
        }
        Some((offset, width, value))
    }

    /// A BAR, as BAR describes it.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct Bar {
        /// Its first port, or its physical address.
        pub base: u64,
        /// How many ports, or bytes - for memory, what the handle
        /// covers (short of any MSI-X structure).
        pub size: u64,
        /// I/O ports, not memory.
        pub io: bool,
    }

    impl Bar {
        pub const SIZE: usize = 17;

        pub fn to_bytes(&self) -> [u8; Self::SIZE] {
            let mut b = [0; Self::SIZE];
            b[0..8].copy_from_slice(&self.base.to_le_bytes());
            b[8..16].copy_from_slice(&self.size.to_le_bytes());
            b[16] = u8::from(self.io);
            b
        }

        pub fn from_bytes(b: &[u8]) -> Option<Bar> {
            if b.len() != Self::SIZE {
                return None;
            }
            let u64_at = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap_or([0; 8]));
            Some(Bar { base: u64_at(0), size: u64_at(8), io: b[16] != 0 })
        }
    }
}

/// Switching the machine off and resetting it.
///
/// The kernel describes the machine's way to `power` (the program) as a
/// "power" message to init: these bytes, a `PowerInfo`, and handles.
/// init asks `power` with one byte on a channel only init holds:
/// OFF or RESET. `power` answers only if it could not - with why.
///
/// The shell (anyone holding init's request channel) asks init with
/// ASK_OFF or ASK_RESET; init stops the services first, so that nothing
/// is half-written on the disk, then asks `power`.
pub mod power {
    /// Switch the machine off (ACPI's sleep state S5; PSCI SYSTEM_OFF).
    pub const OFF: u8 = 1;
    /// Reset it (ACPI's reset register, or port 0xCF9; PSCI
    /// SYSTEM_RESET).
    pub const RESET: u8 = 2;
    /// To init, on its request channel: "switch the machine off".
    pub const ASK_OFF: &[u8] = b"power off";
    /// To init: "reset the machine".
    pub const ASK_RESET: &[u8] = b"reboot";
    /// From power to init, unasked: the power button was pressed (K15).
    /// init switches the machine off, as for ASK_OFF.
    pub const BUTTON: u8 = 3;
    /// power to init, unasked (lid-1, suspend-1): the lid asks for the
    /// machine to be hibernated - init runs `hibernate image`.
    pub const HIBERNATE: u8 = 4;
    /// power to init, unasked (suspend-1): the machine is back from S3,
    /// where every device lost its state - init restarts every driver
    /// (and what uses them), as after a resume (power-5).
    pub const WOKE: u8 = 5;
    /// The shell's `suspend`, on init's power channel: passed to power.
    pub const ASK_SUSPEND: &[u8] = b"suspend";
    /// init to power (battery-2): the batteries' state, answered
    /// BATTERIES (protocols::power::Batteries).
    pub const BATTERY: u8 = 6;
    /// power to init, the answer to BATTERY, passed to the shell.
    pub const BATTERIES: u8 = 7;
    /// The shell's `battery`, on init's power channel.
    pub const ASK_BATTERY: &[u8] = b"battery";
    /// An installer, on init's power channel (installer-gui-1), with one
    /// handle: its end of a channel it keeps open while it writes a disk
    /// and never sends on. init refuses ASK_OFF and ASK_RESET (answered
    /// "error: an installation is running ...") until that channel's
    /// other end is closed - the installation ended, or the installer.
    /// A later one takes the place of the one before. Not answered.
    pub const ASK_INSTALLING: &[u8] = b"installing";
    /// A program on "power.watch" (K159), passed on by init to power
    /// as it is: one handle, the channel power tells EVENTs on, from now
    /// until it is closed. power first tells the state as it is (one
    /// EVENT for each lid, the source and the batteries), then each
    /// change.
    pub const WATCH: u8 = 8;
    /// power to a watcher (protocols::power::Event): `kind` (EVENT_*),
    /// `value`, and a line to show.
    pub const EVENT: u8 = 9;
    /// EVENT's kinds. The power button was pressed (value 0).
    pub const EVENT_BUTTON: u8 = 1;
    /// A lid: value 1 open, 0 closed.
    pub const EVENT_LID: u8 = 2;
    /// The power source: value 1 mains, 2 the battery (as Batteries'
    /// `source`).
    pub const EVENT_SOURCE: u8 = 3;
    /// The batteries' charge, all of them together: value the percent.
    /// Told when it moves to another step of 5, and at the low and
    /// critical levels (BATTERY_LOW, BATTERY_CRITICAL) at once.
    pub const EVENT_BATTERY: u8 = 4;
    /// The machine is about to suspend (value 0) - S3, asked or by the
    /// lid; told before the devices are put to sleep.
    pub const EVENT_SUSPENDING: u8 = 5;
    /// Back from suspend (value 1), or a suspend that did not happen
    /// (value 0, the text says why).
    pub const EVENT_WOKE: u8 = 6;
    /// A thermal zone at a trip point: value the tenths of a degree
    /// Celsius; the text names the zone and the trip.
    pub const EVENT_THERMAL: u8 = 7;
    /// Whether the batteries charge (power-watch-1): value 1 charging,
    /// 0 not - on the battery, or on the mains and full or held below
    /// full (a charge limit). Told with the state where a battery's
    /// charge is known, then when it changes; the source (EVENT_SOURCE)
    /// says whether the mains are there.
    pub const EVENT_CHARGING: u8 = 8;
    /// The levels EVENT_BATTERY is told at as soon as they are reached,
    /// on battery: a desktop warns at the first, and should save at the
    /// second.
    pub const BATTERY_LOW: u8 = 10;
    pub const BATTERY_CRITICAL: u8 = 5;
    /// A watcher to power, on its watch channel (K158, suspend-3): wait
    /// for my READY before each suspend. Sent once.
    pub const HOLD: u8 = 10;
    /// A watcher that holds, to power, after EVENT_SUSPENDING: done, it
    /// may sleep now.
    pub const READY: u8 = 11;
    /// How long power waits for every holder's READY in all, then
    /// suspends anyway: a stuck program delays a suspend, never stops it.
    pub const SUSPEND_WAIT_MS: u32 = 2000;
    /// To power (K14), number 12 (4 is HIBERNATE's, 10 and 11 HOLD's and
    /// READY's: docs/merge-plans/devices.md, B): "where does this PCI pin's interrupt arrive?" -
    /// ROUTE, then the bus, the device (slot) and the pin (0-3 for
    /// INTA#-INTD#), 4 bytes. The answer: 8 bytes, `device::route(gsi,
    /// level, active_low)` little-endian, as the firmware's `_PRT` says;
    /// or nothing (0 bytes) where it says nothing - no ACPI, no `_PRT`
    /// for that bus, no entry for the pin. Whoever holds the device's
    /// handle then tells the kernel (`device::ROUTE`). 12: 4 to 11 are
    /// the power stack's (HIBERNATE 4 ... READY 11), TheJat-WSL's yes
    /// (docs/merge-plans/devices.md, N).
    pub const ROUTE: u8 = 12;
    /// To power (K14's bridges), number 13: ROUTE with the bridges above
    /// the pin's device known - the root bus, each bridge's `device << 3
    /// | function` from the root down (device::PCI_PATH's, a length byte
    /// first), the slot behind the last, the pin (0-3): power's
    /// `RoutePath` (idl/power.idl). Answered as ROUTE is. A bridge with a
    /// `_PRT` of its own says where its slots' pins go, as on many PCs'
    /// root ports; with none on the way, exactly ROUTE's answer after
    /// device::PIN_AT_ROOT.
    pub const ROUTE_PATH: u8 = 13;
    /// To power, number 14 (i2c-hid-1, K220): "which HID-over-I2C
    /// devices does the firmware describe?" - I2C_HID alone, with one
    /// handle: the channel the answer goes on (power closes it after).
    /// Sent on "power.watch", which init passes on as it passes WATCH.
    /// The answer: `devices::i2c_hid::encode`'s bytes - each touchpad's
    /// controller (PCI device and function), address, speed, HID
    /// descriptor register, GPIO pin and the controller's SCL counts; a
    /// count of 0 where there are none (or no ACPI).
    pub const I2C_HID: u8 = 14;
    /// To power, number 15 (sysinfo-thermal-1, K243): "what do the
    /// ACPI thermal zones say?" - THERMAL alone, with one handle, the
    /// channel the answer goes on (power closes it after). Sent on
    /// "power.watch", passed on by init as I2C_HID is. power reads each
    /// zone's `_TMP`, `_CRT`, `_HOT` and `_PSV` when asked (no poll for
    /// it); the answer is `devices::acpi_thermal::encode_zones`'s bytes
    /// (protocols::power::ThermalZones), a count of 0 where there are
    /// none (or no ACPI). For `sysinfo`.
    pub const THERMAL: u8 = 15;
    /// To power, number 18 (desktop-basics-1): "can this machine
    /// suspend?" - CAN_SUSPEND alone, with one handle, the channel the
    /// answer goes on (power closes it after). Sent on "power.watch",
    /// passed on by init as THERMAL is. The answer: one byte, 1 if S3 is
    /// there (the DSDT's \_S3 and the kernel's FACS), else 0 - 0 too
    /// where power has no firmware (no ACPI). For the menu's Sleep.
    pub const CAN_SUSPEND: u8 = 18;
    /// To power, number 16 (m7-power-1, K247): "what does each power
    /// item save?" - SAVINGS alone, with one handle, the channel the
    /// answer goes on (power closes it after). Sent on "power.watch",
    /// passed on by init as THERMAL is. The answer: lines of text
    /// (protocols::power::SavingsLines, `devices::savings`'s), worked
    /// out when asked. For `energy`.
    pub const SAVINGS: u8 = 16;
    /// To power, number 17 (platform-dev-1): "which controllers only the
    /// AML describes were you granted?" - PLATFORM_DEVICES and the
    /// asker's byte (idl/power.idl's PlatformDevices), with one handle,
    /// the answer's channel. Sent on the gpio driver's "platform.gpio" or
    /// i2chid's "platform.i2c", channels to init their service files alone
    /// are granted; init writes the asker and passes it on. Never on
    /// "power.watch", which any program may hold (the review of
    /// platform-dev-1): each driver is told its own controllers only.
    /// The answer: a message per controller power asked the kernel for
    /// and was given (device::PLATFORM) - `devices::acpi_pins::Granted`'s
    /// bytes in idl/power.idl's PlatformDevice - each with a copy of its
    /// device handle; then the channel is closed. For the gpio driver
    /// (GPIO controllers) and i2chid (AMD's I2C controllers). 17: 15 and
    /// 16 are m7-power-1's THERMAL and SAVINGS.
    pub const PLATFORM_DEVICES: u8 = 17;

    /// PowerInfo::kind: ACPI, through I/O ports. The handles: the DSDT
    /// (read-only memory, `dsdt` into its first page), then I/O ports -
    /// PM1a's control register, then PM1b's if `pm1b_control` is not 0,
    /// then the SMI command port if `smi_command` is not 0, then the
    /// reset port. If `sci` is not 0 (K15): then PM1a's event registers,
    /// PM1b's if `pm1b_event` is not 0, and last the SCI's interrupt
    /// line.
    pub const ACPI: u8 = 1;
    /// PowerInfo::kind: PSCI firmware calls. One handle: the power
    /// handle (call::POWER).
    pub const PSCI: u8 = 2;
    /// PowerInfo::kind: RISC-V's - the machine's switch or the SBI's
    /// SRST call, made by the kernel. One handle: the power handle
    /// (call::POWER), as PSCI's.
    pub const SBI: u8 = 3;
}

/// How this machine is switched off and reset, as the kernel found it
/// (sent to init as b"power" and these bytes; see `power`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PowerInfo {
    /// power::ACPI or power::PSCI.
    pub kind: u8,
    /// Where the DSDT is (physical) and how long: ACPI's table of AML,
    /// in which `\_S5` says what to write to switch off.
    pub dsdt: u64,
    pub dsdt_length: u32,
    /// The PM1 control registers' ports (PM1b: 0 if there is none),
    /// and how many bytes wide each is.
    pub pm1a_control: u16,
    pub pm1b_control: u16,
    pub pm1_control_length: u8,
    /// The port that switches the chipset into ACPI mode, and the value
    /// that does (0: the machine is always in ACPI mode).
    pub smi_command: u16,
    pub acpi_enable: u8,
    /// The port a reset is written to, and the value.
    pub reset_port: u16,
    pub reset_value: u8,
    /// Whether the reset port is the one the FADT names (true), or
    /// 0xCF9, the PC's reset control register, because it names none.
    pub reset_from_fadt: bool,
    /// The PM1 event registers' ports (status, then enable, each half
    /// the length; 0: none) and their whole length (K15). With them
    /// comes the SCI, ACPI's interrupt: `sci` is its ISA number (0: not
    /// handed on), and its line is the last handle.
    pub pm1a_event: u16,
    pub pm1b_event: u16,
    pub pm1_event_length: u8,
    pub sci: u16,
    /// How many SSDTs come (thermal-1). The first handle is one memory
    /// object holding the firmware's AML: the DSDT (`dsdt_length` bytes)
    /// from its first byte, then the SSDTs, one after another (each
    /// table's length in its header) - one handle however many (gpe-1:
    /// the DSDT joined them): a message carries at most
    /// MESSAGE_HANDLES_MAX (8), and a laptop has 5 to 15 SSDTs. At most
    /// `SSDTS_MAX`. `dsdt` is the DSDT's address, for the log.
    pub ssdts: u8,
    /// The embedded controller's data and command ports (ec-1): two
    /// one-port handles after the reset port when `ec_data` is not 0.
    /// From the ECDT, or the PC's 0x62/0x66 when a table names a
    /// PNP0C09 device (`power` checks them against its `_CRS`).
    pub ec_data: u16,
    pub ec_command: u16,
    /// The general-purpose event blocks (gpe-1), with the SCI: ports
    /// (0: none), lengths in bytes (status, then enable, a half each),
    /// GPE1's first event number. In `port_ranges`.
    pub gpe0_block: u16,
    pub gpe0_length: u8,
    pub gpe1_block: u16,
    pub gpe1_length: u8,
    pub gpe1_base: u8,
}

impl PowerInfo {
    pub const SIZE: usize = 44;
    pub const SSDTS_MAX: usize = 64;

    /// The I/O ports the handles carry, as `(first, end)` ranges (end
    /// not included), in order, and how many: PM1a control; PM1b
    /// control, the SMI command port, if there are; reset; the EC's
    /// data and command ports (ec-1) if there are; with the SCI, the
    /// event blocks and the GPE blocks (gpe-1). Ranges that touch or overlap are one range, one
    /// handle: a message carries at most MESSAGE_HANDLES_MAX (8), and
    /// a laptop's PM1a event and control blocks are side by side
    /// (0x1800 and 0x1804 on Intel's, 0x600 and 0x604 on QEMU's) - with
    /// them merged, its DSDT, SSDTs, ports, EC and SCI fit in 8.
    pub fn port_ranges(&self) -> ([(u32, u32); 10], usize) {
        let mut all = [(0u32, 0u32); 10];
        let mut n = 0;
        let mut add = |port: u16, length: u8| {
            if n < all.len() {
                all[n] = (u32::from(port), u32::from(port) + u32::from(length.max(1)));
                n += 1;
            }
        };
        add(self.pm1a_control, self.pm1_control_length);
        if self.pm1b_control != 0 {
            add(self.pm1b_control, self.pm1_control_length);
        }
        if self.smi_command != 0 {
            add(self.smi_command, 1);
        }
        add(self.reset_port, 1);
        if self.ec_data != 0 {
            add(self.ec_data, 1);
            add(self.ec_command, 1);
        }
        if self.sci != 0 {
            add(self.pm1a_event, self.pm1_event_length);
            if self.pm1b_event != 0 {
                add(self.pm1b_event, self.pm1_event_length);
            }
            if self.gpe0_block != 0 {
                add(self.gpe0_block, self.gpe0_length);
            }
            if self.gpe1_block != 0 {
                add(self.gpe1_block, self.gpe1_length);
            }
        }
        let ranges = &mut all[..n];
        ranges.sort_unstable();
        let mut merged = [(0u32, 0u32); 10];
        let mut m = 0;
        for &(first, end) in ranges.iter() {
            if m > 0 && first <= merged[m - 1].1 {
                merged[m - 1].1 = merged[m - 1].1.max(end);
            } else {
                merged[m] = (first, end);
                m += 1;
            }
        }
        (merged, m)
    }

    pub fn to_bytes(&self) -> [u8; Self::SIZE] {
        let mut b = [0; Self::SIZE];
        b[0] = self.kind;
        b[1..9].copy_from_slice(&self.dsdt.to_le_bytes());
        b[9..13].copy_from_slice(&self.dsdt_length.to_le_bytes());
        b[13..15].copy_from_slice(&self.pm1a_control.to_le_bytes());
        b[15..17].copy_from_slice(&self.pm1b_control.to_le_bytes());
        b[17] = self.pm1_control_length;
        b[18..20].copy_from_slice(&self.smi_command.to_le_bytes());
        b[20] = self.acpi_enable;
        b[21..23].copy_from_slice(&self.reset_port.to_le_bytes());
        b[23] = self.reset_value;
        b[24] = u8::from(self.reset_from_fadt);
        b[25..27].copy_from_slice(&self.pm1a_event.to_le_bytes());
        b[27..29].copy_from_slice(&self.pm1b_event.to_le_bytes());
        b[29] = self.pm1_event_length;
        b[30..32].copy_from_slice(&self.sci.to_le_bytes());
        b[32] = self.ssdts;
        b[33..35].copy_from_slice(&self.ec_data.to_le_bytes());
        b[35..37].copy_from_slice(&self.ec_command.to_le_bytes());
        b[37..39].copy_from_slice(&self.gpe0_block.to_le_bytes());
        b[39] = self.gpe0_length;
        b[40..42].copy_from_slice(&self.gpe1_block.to_le_bytes());
        b[42] = self.gpe1_length;
        b[43] = self.gpe1_base;
        b
    }

    pub fn from_bytes(b: &[u8]) -> Option<PowerInfo> {
        if b.len() != Self::SIZE {
            return None;
        }
        let u16_at = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
        Some(PowerInfo {
            kind: b[0],
            dsdt: u64::from_le_bytes(b[1..9].try_into().unwrap_or([0; 8])),
            dsdt_length: u32::from_le_bytes(b[9..13].try_into().unwrap_or([0; 4])),
            pm1a_control: u16_at(13),
            pm1b_control: u16_at(15),
            pm1_control_length: b[17],
            smi_command: u16_at(18),
            acpi_enable: b[20],
            reset_port: u16_at(21),
            reset_value: b[23],
            reset_from_fadt: b[24] != 0,
            pm1a_event: u16_at(25),
            pm1b_event: u16_at(27),
            pm1_event_length: b[29],
            sci: u16_at(30),
            ssdts: b[32],
            ec_data: u16_at(33),
            ec_command: u16_at(35),
            gpe0_block: u16_at(37),
            gpe0_length: b[39],
            gpe1_block: u16_at(40),
            gpe1_length: b[42],
            gpe1_base: b[43],
        })
    }

    /// How many handles come with it.
    pub fn handles(&self) -> usize {
        match self.kind {
            // The tables' one object; the port ranges (`port_ranges`:
            // merged where they touch); with the SCI, its line, last.
            power::ACPI => 1 + self.port_ranges().1 + usize::from(self.sci != 0),
            _ => 1,
        }
    }
}

/// A device at a fixed place in memory (virtio-mmio) that the kernel
/// set up for a driver: these bytes, with handles to its resources -
/// the memory its registers are in, DMA memory and, if `interrupt`,
/// its interrupt.
///
/// One device-tree node that is not virtio's (platform-dev-1): what the
/// kernel sends init as a "dtnode" message, this then the node's
/// `compatible` bytes as the tree holds them (NUL-ended strings, the
/// most particular first; whole strings only, at most
/// DT_COMPATIBLE_MAX). No handle comes with it: init asks the platform
/// handle (abi::device::PLATFORM) for node `node`, if a `dt` row of the
/// device table names it. A message kind of its own, not a wider "mmio":
/// old inits keep reading "mmio" unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DtNodeInfo {
    /// Its number, for PLATFORM: its place among the nodes sent.
    pub node: u32,
    /// DT_* flags.
    pub flags: u32,
    /// Its interrupt, in the controller's numbering (a GIC's INTID, a
    /// PLIC's source), if DT_INTERRUPT.
    pub interrupt: u32,
    /// Its first `reg` range, as the tree says it (not rounded).
    pub registers: u64,
    pub registers_size: u64,
}

/// The node names an interrupt.
pub const DT_INTERRUPT: u32 = 1;
/// ... signalled by an edge (else a level).
pub const DT_EDGE: u32 = 2;
/// ... active low, or a falling edge (else high, or rising).
pub const DT_ACTIVE_LOW: u32 = 4;
/// The kernel drives it itself, or its range or line is one PLATFORM
/// refuses (its serial port, its clock, an interrupt controller's
/// frame): listed, never granted.
pub const DT_KERNELS: u32 = 8;
/// The most `compatible` bytes a "dtnode" carries: what fits init's
/// message buffer (8 + COMMAND_LINE_MAX) after "dtnode" and the header.
pub const DT_COMPATIBLE_MAX: usize = 96;

impl DtNodeInfo {
    pub const SIZE: usize = 28;

    pub fn to_bytes(&self) -> [u8; Self::SIZE] {
        let mut b = [0; Self::SIZE];
        b[0..4].copy_from_slice(&self.node.to_le_bytes());
        b[4..8].copy_from_slice(&self.flags.to_le_bytes());
        b[8..12].copy_from_slice(&self.interrupt.to_le_bytes());
        b[12..20].copy_from_slice(&self.registers.to_le_bytes());
        b[20..28].copy_from_slice(&self.registers_size.to_le_bytes());
        b
    }

    /// The description and the compatible bytes after it; None if
    /// shorter than the header or the compatible part is longer than
    /// DT_COMPATIBLE_MAX.
    pub fn from_bytes(b: &[u8]) -> Option<(DtNodeInfo, &[u8])> {
        if b.len() < Self::SIZE || b.len() - Self::SIZE > DT_COMPATIBLE_MAX {
            return None;
        }
        let u32_at = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap_or([0; 4]));
        let u64_at = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap_or([0; 8]));
        let info = DtNodeInfo { node: u32_at(0), flags: u32_at(4), interrupt: u32_at(8), registers: u64_at(12), registers_size: u64_at(20) };
        Some((info, &b[Self::SIZE..]))
    }
}

const _: () = assert!(6 + DtNodeInfo::SIZE + DT_COMPATIBLE_MAX <= 8 + COMMAND_LINE_MAX);

/// A different length from `PciDeviceInfo`, on purpose: a driver that
/// can be given either tells them apart by that alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MmioDeviceInfo {
    /// What kind of device (virtio's numbering: 2 is a block device).
    pub device: u32,
    /// Which register interface: 1 legacy, 2 modern.
    pub version: u32,
    /// Where the registers are in physical memory, and how many bytes.
    /// The registers handle maps whole pages, so in the mapping they
    /// begin `offset_in_page(page_size)` bytes in.
    pub registers: u64,
    pub registers_size: u32,
    /// As in `PciDeviceInfo`.
    pub dma_physical: u64,
    pub dma_size: u64,
    /// There is an interrupt handle. The driver must tell the device it
    /// has seen each interrupt before it waits for the next.
    pub interrupt: bool,
}

impl MmioDeviceInfo {
    pub const SIZE: usize = 37;

    /// `version` for a virtio device on s390x's channel subsystem
    /// (virtio-ccw, K172 k172-3): no registers - `registers` is its
    /// subchannel's id, `registers_size` its device number - and it is
    /// driven through its device handle's CHANNEL_ calls (abi::device).
    /// `interrupt`: its I/O interruptions, as a line.
    pub const VERSION_CHANNEL: u32 = 0x3832;

    /// Where the registers begin in a mapping of the registers handle:
    /// the kernel maps the machine's page they are in, so the offset is
    /// in that page - `page_size` is the program's `taaj::page_size()`.
    /// It was `% 4096`: with 16 KiB pages QEMU's virt places at
    /// 0xa003e00 are 0x3e00 into their page, not 0xe00, and blk read
    /// another place's registers (k161-pagesize-2). A `page_size` that
    /// is no power of two is the smallest page's (`page_size_from`'s rule).
    pub const fn offset_in_page(&self, page_size: u64) -> usize {
        let page = if page_size.is_power_of_two() { page_size } else { PAGE_SIZE_MIN };
        (self.registers & (page - 1)) as usize
    }

    pub fn to_bytes(&self) -> [u8; Self::SIZE] {
        let mut b = [0; Self::SIZE];
        b[0..4].copy_from_slice(&self.device.to_le_bytes());
        b[4..8].copy_from_slice(&self.version.to_le_bytes());
        b[8..16].copy_from_slice(&self.registers.to_le_bytes());
        b[16..20].copy_from_slice(&self.registers_size.to_le_bytes());
        b[20..28].copy_from_slice(&self.dma_physical.to_le_bytes());
        b[28..36].copy_from_slice(&self.dma_size.to_le_bytes());
        b[36] = u8::from(self.interrupt);
        b
    }

    pub fn from_bytes(b: &[u8]) -> Option<MmioDeviceInfo> {
        if b.len() != Self::SIZE {
            return None;
        }
        let u32_at = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap_or([0; 4]));
        let u64_at = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap_or([0; 8]));
        Some(MmioDeviceInfo {
            device: u32_at(0),
            version: u32_at(4),
            registers: u64_at(8),
            registers_size: u32_at(16),
            dma_physical: u64_at(20),
            dma_size: u64_at(28),
            interrupt: b[36] != 0,
        })
    }
}

/// Packaged drivers (ddk-1, docs/design/ddk.md): a third party's driver,
/// shipped in a signed package, started by the packaged drivers' manager
/// (`drivers`) for a device no built-in driver takes. Three channels:
///
/// - **control**, the manager's to the driver: the driver's standard
///   input. The first message is `START` (below); then `PING`s, each
///   answered with a `PONG` on the same channel. The manager ending
///   closes it: the driver ends too (the `taaj-ddk` library sees to it).
/// - **requests**, the clients' to the driver: a message whose first
///   byte is its op, with one handle, the channel to reply on; the reply
///   is one message there, its first byte a status. Ops below
///   `DRIVER_OPS` are the DDK's (`INFO`); a driver's own start there.
/// - **the manager's own**: `drivers` in the registry for clients
///   (`OPEN`), `drivers.admin` for the shell (`LIST`, `KILL`, ...).
///
/// 0.x: nothing here is promised yet (the DDK is unstable); `VERSION`
/// is in every START, and a driver refuses another major.
pub mod ddk {
    /// The DDK's version (the protocol's, the START message's).
    pub const VERSION_MAJOR: u8 = 0;
    pub const VERSION_MINOR: u8 = 1;

    /// Control: the first and only message on a driver's standard input,
    /// with four handles - its device, its DMA memory, its requests' end,
    /// and its end of the control channel the pings come on (standard
    /// input is given with RECEIVE only, and cannot carry the answer).
    pub const START: u8 = 1;
    /// Control: "are you there?", on START's control channel - answered
    /// with PONG on the same channel.
    pub const PING: u8 = 2;
    pub const PONG: u8 = 3;

    /// Requests: the DDK's own - answered by the library: OK, then the
    /// DDK's version, VERSION_MAJOR and VERSION_MINOR (two bytes).
    pub const INFO: u8 = 0;
    /// The first op a driver may use for its own requests.
    pub const DRIVER_OPS: u8 = 0x10;

    /// Replies' first byte.
    pub const OK: u8 = 0;
    pub const UNSUPPORTED: u8 = 1;
    pub const BAD_REQUEST: u8 = 2;
    pub const BUSY: u8 = 3;
    /// The device did not answer within the driver's timeout.
    pub const DEVICE_HUNG: u8 = 4;
    /// The device broke its specification (a used entry naming a buffer
    /// it was not given, a length past the buffer, an index too far
    /// ahead): the driver resets it.
    pub const DEVICE_LIED: u8 = 5;
    /// The device reads as all ones: taken out, or dead.
    pub const DEVICE_GONE: u8 = 6;

    /// The harness's lies (`drivers.admin`'s LIES; the START's `lies`):
    /// what the library tells the driver in the device's place. None on
    /// any real run.
    pub const LIES_NONE: u8 = 0;
    /// After each interrupt, the used ring's newest entry names a
    /// descriptor the driver never gave.
    pub const LIES_INDEX: u8 = 1;
    /// ... its length past what the buffer holds.
    pub const LIES_LENGTH: u8 = 2;
    /// ... the used index moved more than a ring ahead.
    pub const LIES_JUMP: u8 = 3;
    /// Every wait of the interrupt returns at once, with nothing done.
    pub const LIES_STORM: u8 = 4;
    /// Every register read is all ones, writes go nowhere: a device
    /// taken out of its slot.
    pub const LIES_GONE: u8 = 5;
    pub const LIES_MAX: u8 = LIES_GONE;

    /// A lie's name, as the harness and the log say it.
    pub const fn lie_name(lie: u8) -> &'static str {
        match lie {
            LIES_NONE => "none",
            LIES_INDEX => "index",
            LIES_LENGTH => "length",
            LIES_JUMP => "jump",
            LIES_STORM => "storm",
            LIES_GONE => "gone",
            _ => "?",
        }
    }

    /// A lie by its name.
    pub fn lie_named(name: &str) -> Option<u8> {
        (LIES_NONE..=LIES_MAX).find(|&lie| lie_name(lie) == name)
    }

    /// The longest driver name: as an app's (a-z, 0-9, '-').
    pub const NAME_MAX: usize = 32;
    /// A driver's timeout, in seconds: at least 1, at most 10.
    pub const TIMEOUT_MAX: u8 = 10;
    /// The harness's request: at most this many bytes.
    pub const TEST_MAX: usize = 64;

    /// The START message: what a driver is told of its device, after the
    /// START byte.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct Start {
        pub major: u8,
        pub minor: u8,
        /// `LIES_*`: LIES_NONE but under the harness.
        pub lies: u8,
        /// Seconds: the longest a request may take when the device answers.
        pub timeout: u8,
        pub name: [u8; NAME_MAX],
        pub name_len: u8,
        /// The device: where it is, what it is, and its DMA memory's
        /// physical address and size (`dma_physical`, `dma_size`).
        pub info: super::PciDeviceInfo,
    }

    impl Start {
        pub const SIZE: usize = 1 + 5 + NAME_MAX + super::PciDeviceInfo::SIZE;

        pub fn new(name: &str, timeout: u8, lies: u8, info: super::PciDeviceInfo) -> Option<Start> {
            if name.is_empty() || name.len() > NAME_MAX {
                return None;
            }
            let mut bytes = [0u8; NAME_MAX];
            bytes[..name.len()].copy_from_slice(name.as_bytes());
            Some(Start { major: VERSION_MAJOR, minor: VERSION_MINOR, lies, timeout, name: bytes, name_len: name.len() as u8, info })
        }

        pub fn name(&self) -> &str {
            core::str::from_utf8(&self.name[..usize::from(self.name_len).min(NAME_MAX)]).unwrap_or("?")
        }

        pub fn to_bytes(&self) -> [u8; Self::SIZE] {
            let mut b = [0u8; Self::SIZE];
            b[0] = START;
            b[1..6].copy_from_slice(&[self.major, self.minor, self.lies, self.timeout, self.name_len]);
            b[6..6 + NAME_MAX].copy_from_slice(&self.name);
            b[6 + NAME_MAX..].copy_from_slice(&self.info.to_bytes());
            b
        }

        /// None for anything that is not a whole START: another length,
        /// another first byte, a name too long or not UTF-8, a lie or a
        /// timeout out of range.
        pub fn from_bytes(b: &[u8]) -> Option<Start> {
            if b.len() != Self::SIZE || b[0] != START {
                return None;
            }
            let (major, minor, lies, timeout, name_len) = (b[1], b[2], b[3], b[4], b[5]);
            if usize::from(name_len) > NAME_MAX || name_len == 0 || lies > LIES_MAX || timeout == 0 || timeout > TIMEOUT_MAX {
                return None;
            }
            let mut name = [0u8; NAME_MAX];
            name.copy_from_slice(&b[6..6 + NAME_MAX]);
            core::str::from_utf8(&name[..usize::from(name_len)]).ok()?;
            let info = super::PciDeviceInfo::from_bytes(&b[6 + NAME_MAX..])?;
            Some(Start { major, minor, lies, timeout, name, name_len, info })
        }
    }

    /// The clients' channel (`drivers`): OPEN, then the driver's name. The
    /// answer: [OK] [timeout] [test's length] [test's bytes], with one
    /// handle, a send-only end of the driver's requests; or [NOT_FOUND].
    pub const OPEN: u8 = 1;
    pub const NOT_FOUND: u8 = 7;
    /// `drivers.admin`: LIST (the answer: one line a driver, text);
    /// KILL, RESTART, ESCAPE then a name; LIES then the lie, then a name.
    /// Each answered [OK] or [NOT_FOUND], then text saying what was done.
    pub const LIST: u8 = 1;
    pub const KILL: u8 = 2;
    pub const RESTART: u8 = 3;
    pub const LIES: u8 = 4;
    pub const ESCAPE: u8 = 5;

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_start_reads_back_and_a_bad_one_does_not() {
            let info = crate::PciDeviceInfo { bus: 0, device: 5, function: 0, vendor_id: 0x1af4, device_id: 0x1044, dma_physical: 0x1234_5000, dma_size: 4 * 4096, class: 0, subclass: 0xff, ..Default::default() };
            let start = Start::new("vrng", 1, LIES_INDEX, info).unwrap();
            let bytes = start.to_bytes();
            let back = Start::from_bytes(&bytes).unwrap();
            assert_eq!(back, start);
            assert_eq!(back.name(), "vrng");
            assert_eq!(back.info.dma_physical, 0x1234_5000);
            assert!(Start::from_bytes(&bytes[1..]).is_none());
            for (at, value) in [(0, PING), (3, LIES_MAX + 1), (4, 0), (4, TIMEOUT_MAX + 1), (5, 0), (5, NAME_MAX as u8 + 1), (6, 0xff)] {
                let mut bad = bytes;
                bad[at] = value;
                assert!(Start::from_bytes(&bad).is_none(), "byte {at} = {value}");
            }
            assert!(Start::new("", 1, 0, info).is_none());
            assert!(Start::new(&"x".repeat(NAME_MAX + 1), 1, 0, info).is_none());
        }

        #[test]
        fn every_lie_has_a_name_that_reads_back() {
            for lie in LIES_NONE..=LIES_MAX {
                assert_eq!(lie_named(lie_name(lie)), Some(lie));
            }
            assert_eq!(lie_named("?"), None);
        }
    }
}

/// The block service's protocol: a disk as numbered 512-byte sectors.
///
/// A request: [op] [sector: u64 LE] [data: one sector, for WRITE]
/// A reply:   [status] [payload]
///
/// As with files, each request carries one handle - the end of a fresh
/// channel to send the reply on.
pub mod block {
    pub const SECTOR: usize = 512;

    /// Payload: the number of sectors (u64 LE), then 1 if read-only,
    /// then how many requests the driver takes at once (K10): 1 for a
    /// driver that answers one before it looks at the next. A client
    /// reading only the first two still works.
    ///
    /// Several at once (K10): a client may send up to that many
    /// requests before the first is answered, and the answers come in
    /// whatever order the disk finishes them - each on its own reply
    /// channel, which is how the client tells them apart. Two rules
    /// keep that safe:
    ///   - requests in flight together are not ordered against each
    ///     other: a client that writes a sector and then reads or
    ///     writes it again waits for the first answer before sending
    ///     the second (the disk may do them the other way round);
    ///   - FLUSH and SHUT_DOWN are answered only when every write
    ///     answered or received before them is done and on the medium.
    /// More than the depth may be sent: the rest wait in the channel.
    pub const INFO: u8 = 1;
    /// INFO's answer, after the status byte: sectors, read-only, depth;
    /// and since the protocol's version 3 (J117), whether the disk takes
    /// DISCARD (1 or 0), its granularity in sectors (at least 1), and
    /// the most sectors one DISCARD names (u32 LE each); and since
    /// version 4 (j115-commit-2), whether it takes WRITE_MANY_FUA (1 or
    /// 0). A client that reads only the first fields still works; one
    /// that wants the later fields checks the answer's length.
    pub const INFO_SIZE: usize = INFO_SIZE_V3 + 1;
    /// The answer's length in version 3: no WRITE_MANY_FUA field.
    pub const INFO_SIZE_V3: usize = 8 + 1 + 1 + 1 + 4 + 4;
    /// The answer's length before version 3: no discard fields.
    pub const INFO_SIZE_V2: usize = 8 + 1 + 1;
    /// Payload: the sector. One sector, carried in the messages: the
    /// reply holds it (READ), or the request does (WRITE).
    pub const READ: u8 = 2;
    pub const WRITE: u8 = 3;
    /// Payload: the first sector (u64 LE) and how many (u32 LE, 1 to
    /// SECTORS_MAX). The data does not travel in messages: the request
    /// carries a second handle, after the reply channel - a memory
    /// object, whose first `count` sectors' worth of bytes the driver
    /// fills (READ_MANY; the handle needs READ and WRITE) or writes to
    /// the disk (WRITE_MANY; READ). The driver maps it for the one
    /// request and keeps nothing: any client, any buffer, any time.
    pub const READ_MANY: u8 = 4;
    pub const WRITE_MANY: u8 = 5;
    /// Most sectors one READ_MANY or WRITE_MANY moves: 128 KiB. (It was
    /// 16 KiB; a program of 80 MB took 20,000 requests to load - journal
    /// entry 080.)
    pub const SECTORS_MAX: u32 = 256;
    pub const MANY_REQUEST_SIZE: usize = 1 + 8 + 4;
    /// Payload: a number of ticks (u64 LE, at most STALL_MAX). A test:
    /// answered, and then the driver does nothing for that long.
    pub const STALL: u8 = 6;
    /// No payload (the request is the one byte). Answered once every
    /// write answered before it is on the medium - not only in the
    /// disk's cache, where a power cut loses it. A disk answers a write
    /// as soon as it has the data; without this, "written" says nothing
    /// about surviving. Only on the channel that may write.
    pub const FLUSH: u8 = 7;
    /// Payload: a count of writes, N (u64 LE, 1 to CRASH_MAX). A test
    /// (K82): answered, and then the driver dies in the middle of the
    /// Nth WRITE or WRITE_MANY it is asked for from now - after writing
    /// the first half of a WRITE_MANY's sectors, before answering - as a
    /// driver killed mid-I/O would. On either channel, as STALL: the
    /// shell, which may only read the disk, asks; the writes counted are
    /// fs's.
    pub const CRASH: u8 = 8;
    pub const CRASH_MAX: u64 = 1_000_000;

    /// Payload: a sector (u64 LE). The same test as CRASH, at a place,
    /// not a count: the driver dies in the next WRITE or WRITE_MANY that
    /// covers this sector, whoever's it is (K?-kill-points, TheTaaJ entry
    /// 174). Since logd writes the system log to the disk in the
    /// background (entry 163), the Nth write from now is anyone's; the
    /// two superblock slots (sectors 0 and 8), which TaajFS's commits
    /// write in turn, are where a test can count on dying.
    pub const CRASH_AT: u8 = 9;
    /// No payload. The machine is about to be switched off (K8): FLUSH,
    /// then whatever the disk wants told before its power goes - NVMe's
    /// shutdown notification, ATA's STANDBY IMMEDIATE (heads parked,
    /// cache written). Answered when done; a request after it may wake
    /// the disk again. Only on the channel that may write; init sends it.
    pub const SHUT_DOWN: u8 = 10;
    /// Payload: the first sector (u64 LE) and how many (u32 LE, 1 to
    /// INFO's discard maximum) - as READ_MANY's, without the memory
    /// object (J117: TRIM). The sectors are no longer needed: the disk
    /// may throw them away (an SSD erases them ahead of time, and keeps
    /// its speed). Answered OK when taken - reads of them may then
    /// return anything, old data or zeros - or UNSUPPORTED by a disk
    /// whose INFO says it takes none. It never waits for the medium: a
    /// discard is a hint, and FLUSH says nothing about it. Ordered like
    /// a write: a client does not discard sectors with a write to them
    /// in flight, nor write them before the discard is answered. Only
    /// on the channel that may write.
    pub const DISCARD: u8 = 11;
    /// Payload: a number of ticks (1 to STALL_MAX) in the low 32 bits,
    /// from the Nth write on (bits 32 to 62, 0 for now: `fail_request`),
    /// with FAIL_WRITES added for the writes alone. A test (disk-gone-1):
    /// answered, and then for that long every READ, WRITE, FLUSH and
    /// DISCARD (only the last three) is answered IO_ERROR and not done,
    /// as by a disk that fails for a moment - or, its writes alone, by a
    /// worn-out SSD. On either channel, as STALL.
    pub const FAIL: u8 = 12;
    pub const FAIL_WRITES: u64 = 1 << 63;
    /// As WRITE_MANY - the same payload and memory object - but answered
    /// only once its sectors are on the medium, not in the disk's cache
    /// (j115-commit-2): the disk's Force Unit Access (NVMe's FUA bit;
    /// what a FLUSH after the write would give, for this write alone,
    /// without the second request). It says nothing about any other
    /// write: one answered before it and not flushed may still be lost.
    /// Only where INFO says the disk takes it - UNSUPPORTED elsewhere.
    /// Only on the channel that may write. In flight with others as a
    /// WRITE_MANY is; the crash and fail tests count it as a write.
    pub const WRITE_MANY_FUA: u8 = 13;
    /// No payload (the request is the one byte). Since the protocol's
    /// version 5 (installer-gui-1): what the disk says it is, for the
    /// installer to show a person which disk is which, and to tell apart
    /// two disks of one model by their serial numbers. The answer, after
    /// the status byte: the model's length (u8, at most IDENTITY_TEXT_MAX)
    /// and its bytes; the serial number's length and bytes; the disk's
    /// own logical block size in bytes (u32 LE: 512, or 4096 for a 4Kn
    /// disk the driver serves as 512-byte sectors). The texts are the
    /// disk's, trimmed of padding, printable ASCII or left empty: a
    /// client still treats them as untrusted. UNSUPPORTED from a driver
    /// that knows nothing of its disk (virtio's blk); BAD_REQUEST from one
    /// older than version 5. On either channel: it never touches the disk.
    pub const IDENTITY: u8 = 14;
    /// The longest model or serial number IDENTITY carries.
    pub const IDENTITY_TEXT_MAX: usize = 40;
    /// IDENTITY's longest answer: the status, two texts, the block size.
    pub const IDENTITY_SIZE_MAX: usize = 1 + 2 * (1 + IDENTITY_TEXT_MAX) + 4;

    /// IDENTITY's answer (after the status byte) read: (model, serial,
    /// logical block size) - None if it is not one. Anything after the
    /// block size is a later version's addition, passed over.
    pub fn identity_parse(payload: &[u8]) -> Option<(&[u8], &[u8], u32)> {
        let (&model_length, rest) = payload.split_first()?;
        let model_length = usize::from(model_length);
        if model_length > IDENTITY_TEXT_MAX || rest.len() < model_length {
            return None;
        }
        let (model, rest) = rest.split_at(model_length);
        let (&serial_length, rest) = rest.split_first()?;
        let serial_length = usize::from(serial_length);
        // Bytes after the block size are a later version's, passed over.
        if serial_length > IDENTITY_TEXT_MAX || rest.len() < serial_length + 4 {
            return None;
        }
        let (serial, size) = rest.split_at(serial_length);
        Some((model, serial, u32::from_le_bytes(size[..4].try_into().ok()?)))
    }

    /// IDENTITY's answer written into `out` (at least IDENTITY_SIZE_MAX),
    /// status first: its length. Texts longer than IDENTITY_TEXT_MAX are
    /// cut, and any that is not printable ASCII sent empty.
    pub fn identity_answer(out: &mut [u8], model: &[u8], serial: &[u8], logical: u32) -> usize {
        let text = |t: &[u8]| -> usize { if t.iter().all(|b| (0x20..0x7F).contains(b)) { t.len().min(IDENTITY_TEXT_MAX) } else { 0 } };
        let (m, s) = (text(model), text(serial));
        out[0] = OK;
        out[1] = m as u8;
        out[2..2 + m].copy_from_slice(&model[..m]);
        out[2 + m] = s as u8;
        out[3 + m..3 + m + s].copy_from_slice(&serial[..s]);
        out[3 + m + s..7 + m + s].copy_from_slice(&logical.to_le_bytes());
        7 + m + s
    }

    #[cfg(test)]
    mod identity_tests {
        use super::*;

        #[test]
        fn an_identity_answer_reads_back_and_a_bad_one_does_not() {
            let mut out = [0u8; IDENTITY_SIZE_MAX];
            let n = identity_answer(&mut out, b"QEMU NVMe Ctrl", b"taaj0009", 512);
            assert_eq!(out[0], OK);
            assert_eq!(identity_parse(&out[1..n]), Some((&b"QEMU NVMe Ctrl"[..], &b"taaj0009"[..], 512)));
            // Too long: cut; not text: empty.
            let long = [b'x'; 60];
            let n = identity_answer(&mut out, &long, b"\x01bad", 4096);
            assert_eq!(n, IDENTITY_SIZE_MAX - IDENTITY_TEXT_MAX);
            assert_eq!(identity_parse(&out[1..n]), Some((&long[..IDENTITY_TEXT_MAX], &b""[..], 4096)));
            // Short, long, lengths past the end: refused, never a panic.
            for bad in [&[][..], &[3, b'a'], &[41], &[0, 0, 1, 2, 3], &[0, 41, 0, 0, 0, 0]] {
                assert_eq!(identity_parse(bad), None, "{bad:?}");
            }
            // A later version's longer answer: its first part read.
            assert_eq!(identity_parse(&[0, 0, 0, 2, 0, 0, 9, 9]), Some((&b""[..], &b""[..], 512)));
            for length in 0..80usize {
                let bytes: [u8; 80] = core::array::from_fn(|i| (i * 7 + length) as u8);
                let _ = identity_parse(&bytes[..length]);
            }
        }
    }
    pub const DISCARD_REQUEST_SIZE: usize = 1 + 8 + 4;

    /// A DISCARD request.
    pub fn discard_request(first: u64, count: u32) -> [u8; DISCARD_REQUEST_SIZE] {
        let mut request = [0u8; DISCARD_REQUEST_SIZE];
        request[0] = DISCARD;
        request[1..9].copy_from_slice(&first.to_le_bytes());
        request[9..].copy_from_slice(&count.to_le_bytes());
        request
    }

    /// The first sector and the count a DISCARD request names.
    pub fn discard_range(request: &[u8]) -> Option<(u64, u32)> {
        let request: &[u8; DISCARD_REQUEST_SIZE] = request.try_into().ok()?;
        if request[0] != DISCARD {
            return None;
        }
        Some((u64::from_le_bytes(request[1..9].try_into().ok()?), u32::from_le_bytes(request[9..].try_into().ok()?)))
    }

    /// A CRASH_AT request.
    pub fn crash_at_request(sector: u64) -> [u8; REQUEST_SIZE] {
        let mut request = [0u8; REQUEST_SIZE];
        request[0] = CRASH_AT;
        request[1..].copy_from_slice(&sector.to_le_bytes());
        request
    }

    /// A FAIL request: for `ticks`, from write `from` on (0: at once).
    pub fn fail_request(ticks: u64, from: u32, only_writes: bool) -> [u8; REQUEST_SIZE] {
        let mut request = [0u8; REQUEST_SIZE];
        request[0] = FAIL;
        let payload = (ticks & 0xFFFF_FFFF) | (u64::from(from & 0x7FFF_FFFF) << 32) | if only_writes { FAIL_WRITES } else { 0 };
        request[1..].copy_from_slice(&payload.to_le_bytes());
        request
    }

    /// A FAIL request's ticks, the write it starts at, and whether only
    /// writes fail; None if it is not one, or its time is not within the
    /// limits.
    pub fn fail_ticks(request: &[u8]) -> Option<(u64, u32, bool)> {
        let request: &[u8; REQUEST_SIZE] = request.try_into().ok()?;
        let payload = u64::from_le_bytes(request[1..].try_into().ok()?);
        let ticks = payload & 0xFFFF_FFFF;
        let from = ((payload >> 32) & 0x7FFF_FFFF) as u32;
        (request[0] == FAIL && (1..=super::STALL_MAX).contains(&ticks)).then_some((ticks, from, payload & FAIL_WRITES != 0))
    }

    /// Whether a FAIL in force is for this request.
    pub fn fails(op: Option<u8>, only_writes: bool) -> bool {
        match op {
            Some(WRITE | WRITE_MANY | WRITE_MANY_FUA | FLUSH | DISCARD) => true,
            Some(READ | READ_MANY) => !only_writes,
            _ => false,
        }
    }

    /// The sector a CRASH_AT request names; None if it is not one.
    pub fn crash_at_sector(request: &[u8]) -> Option<u64> {
        let request: &[u8; REQUEST_SIZE] = request.try_into().ok()?;
        (request[0] == CRASH_AT).then(|| u64::from_le_bytes(request[1..].try_into().unwrap_or([0; 8])))
    }

    /// A CRASH request: none for a count of 0 or past CRASH_MAX.
    pub fn crash_request(writes: u64) -> Option<[u8; REQUEST_SIZE]> {
        if !(1..=CRASH_MAX).contains(&writes) {
            return None;
        }
        let mut request = [0u8; REQUEST_SIZE];
        request[0] = CRASH;
        request[1..].copy_from_slice(&writes.to_le_bytes());
        Some(request)
    }

    /// The count a CRASH request carries, if it is one.
    pub fn crash_count(request: &[u8]) -> Option<u64> {
        let request: &[u8; REQUEST_SIZE] = request.try_into().ok()?;
        if request[0] != CRASH {
            return None;
        }
        let writes = u64::from_le_bytes(request[1..].try_into().ok()?);
        (1..=CRASH_MAX).contains(&writes).then_some(writes)
    }

    pub const OK: u8 = 0;
    /// The disk reported an error.
    pub const IO_ERROR: u8 = 1;
    /// No such sector.
    pub const OUT_OF_RANGE: u8 = 2;
    pub const READ_ONLY: u8 = 3;
    pub const BAD_REQUEST: u8 = 4;
    /// Nothing in the drive: a driver for removable disks (USB sticks)
    /// with none plugged in.
    pub const NO_MEDIUM: u8 = 5;
    /// The disk does not do what was asked: DISCARD, where INFO says it
    /// takes none (J117).
    pub const UNSUPPORTED: u8 = 6;

    pub const REQUEST_SIZE: usize = 1 + 8;

    /// Not part of the protocol: the exit code of the driver's test
    /// (`blkcheck`) when the disk it was given is not the one made for
    /// it - so that whoever started it knows the disk was left alone.
    pub const NOT_THE_TEST_DISK: i64 = 77;

    pub fn describe(status: u8) -> &'static str {
        match status {
            OK => "ok",
            IO_ERROR => "the disk reported an error",
            OUT_OF_RANGE => "no such sector",
            READ_ONLY => "the disk is read-only",
            NO_MEDIUM => "nothing in the drive",
            UNSUPPORTED => "the disk does not do that",
            _ => "the disk service did not understand",
        }
    }
}

/// The network card service's protocol: whole Ethernet frames, in and
/// out. Nothing here knows what is in a frame beyond its first six
/// bytes (who it is for): that is the business of whoever uses the
/// card.
///
/// A frame is up to 1514 bytes (FRAME_MAX: two addresses, a type, and
/// 1500 bytes of payload; the checksum at the end is the card's) and a
/// message carries 1024. So a frame travels in pieces, each a message:
/// zero or more `PART`s and then one `LAST`, each `[op] [bytes]`. Both
/// directions use the same two messages; `split` cuts a frame up and
/// `Assembler` puts one together.
///
/// Requests to the driver, on its request channel:
///
///   INFO, STATS, STALL   as with the disk: one handle, the end of a
///                        fresh channel, and the reply `[status]
///                        [payload]` comes back on it
///   LISTEN               one handle: a channel the driver is to send
///                        frames it receives on, from now on. Followed
///                        by up to four frame types (u16 each, most
///                        significant byte first, as in a frame): only
///                        frames of those types. With none: every
///                        frame nobody else asked for by type. Whoever
///                        listened for the same before listens no
///                        longer (`Listeners` has the rule). No reply
///   PART, LAST           a frame to send. No handle and no reply: a
///                        network may lose a frame anyway, and a reply
///                        per frame would double the cost of each. What
///                        was refused is counted (STATS)
///   DROP                 forget the PARTs sent so far: for a sender
///                        that could not finish a frame (the queue was
///                        full for its LAST), before it begins another
///
/// One sender at a time: pieces of two frames on one channel would be
/// put together as one.
///
/// A frame the listener has no room for is dropped, and counted: the
/// driver never waits for a client.
pub mod nic {
    /// The longest frame, without its checksum.
    pub const FRAME_MAX: usize = 1514;
    /// The shortest that says anything: two addresses and a type.
    pub const FRAME_MIN: usize = 14;
    /// The shortest a card may put on the wire, again without the
    /// checksum; the driver pads a shorter one with zeroes.
    pub const WIRE_MIN: usize = 60;
    /// An address on an Ethernet: six bytes.
    pub const ADDRESS: usize = 6;
    pub const BROADCAST: [u8; ADDRESS] = [0xFF; ADDRESS];

    /// Reply payload: the card's address (6 bytes), then 1 if the link
    /// is up, then what the card does itself (OFFLOAD_ bits, K58).
    pub const INFO: u8 = 1;
    pub const INFO_SIZE: usize = ADDRESS + 2;
    /// The card fills in a frame's TCP or UDP checksum, as a HINT says
    /// (K58). Without it, the driver does, in software.
    pub const OFFLOAD_CHECKSUM: u8 = 1;
    /// The card checks the checksums of what it receives, and the
    /// driver says CHECKED before a frame whose checksums were right.
    pub const OFFLOAD_CHECKED: u8 = 2;
    /// The card cuts a TCP segment longer than a frame into frames of
    /// a HINT's `segment` bytes of data (TSO).
    pub const OFFLOAD_SEGMENT: u8 = 4;
    /// With OFFLOAD_SEGMENT (K228 step 2): a segment to cut up sent
    /// through the rings (LISTEN_RING) may be SEGMENTED_LARGE bytes long,
    /// not only SEGMENTED_MAX. Through messages it stays SEGMENTED_MAX.
    pub const OFFLOAD_SEGMENT_LARGE: u8 = 8;
    /// The card may hand over a TCP segment longer than a frame, joined
    /// from many as they came in (K228 step 3: virtio's GUEST_TSO4, the
    /// host's GRO) - up to JOINED_MAX bytes, and only
    /// to a listener on the rings: through messages a frame stays
    /// FRAME_MAX, and a joined one is dropped there.
    pub const OFFLOAD_JOINED: u8 = 16;
    /// Bytes of a frame, with more to come.
    pub const PART: u8 = 2;
    /// The last bytes of a frame - or all of it.
    pub const LAST: u8 = 3;
    pub const LISTEN: u8 = 4;
    /// Reply payload: the counters, each u64 LE, in `Stats`' order.
    pub const STATS: u8 = 5;
    /// Payload: a number of ticks (u64 LE, at most STALL_MAX). A test:
    /// answered, and then the driver does nothing for that long.
    pub const STALL: u8 = 6;
    /// The pieces so far are of a frame that will not be finished.
    pub const DROP: u8 = 7;
    /// Payload: a count of frames, N (u64 LE, 1 to CRASH_MAX). A test
    /// (K82): answered, and then the driver dies in the middle of the
    /// Nth frame it is given to send from now - the frame whole, not
    /// yet on the wire - as a driver killed mid-I/O would.
    pub const CRASH: u8 = 8;
    pub const CRASH_MAX: u64 = 1_000_000;

    /// Before the pieces of a frame to send (K58): `[HINT, Hint's
    /// bytes]` - its checksum is the card's to finish, and perhaps the
    /// segment the card's to cut up. For that frame only.
    pub const HINT: u8 = 9;
    /// The last bytes of a frame received, as LAST, from the driver -
    /// and the card checked its IP and TCP or UDP checksums, and they
    /// were right (K58). In place of LAST, not a message of its own: a
    /// listener's queue would hold a third fewer frames.
    pub const CHECKED: u8 = 10;

    /// What a HINT says of the frame after it (K58).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Hint {
        /// Where the checksummed bytes begin (the TCP or UDP header),
        /// from the frame's start; the checksum field holds the
        /// pseudo-header's sum, not inverted.
        pub checksum_start: u16,
        /// Where the checksum goes, from `checksum_start`.
        pub checksum_offset: u16,
        /// For a TCP segment longer than a frame: the data in each frame
        /// the card cuts it into (TSO). 0: one frame, as it is.
        pub segment: u16,
    }

    impl Hint {
        pub const SIZE: usize = 6;

        pub fn to_message(&self) -> [u8; 1 + Hint::SIZE] {
            let [a, b] = self.checksum_start.to_le_bytes();
            let [c, d] = self.checksum_offset.to_le_bytes();
            let [e, f] = self.segment.to_le_bytes();
            [HINT, a, b, c, d, e, f]
        }

        pub fn from_message(message: &[u8]) -> Option<Hint> {
            let &[HINT, a, b, c, d, e, f] = message else { return None };
            Some(Hint { checksum_start: u16::from_le_bytes([a, b]), checksum_offset: u16::from_le_bytes([c, d]), segment: u16::from_le_bytes([e, f]) })
        }

        /// The checksum finished in software, as a card would: the
        /// ones'-complement sum of the frame from `checksum_start` on
        /// (the pseudo-header's sum already in the field), inverted, in
        /// its place. False if the hint does not fit the frame.
        pub fn finish(&self, frame: &mut [u8]) -> bool {
            let (start, at) = (usize::from(self.checksum_start), usize::from(self.checksum_start) + usize::from(self.checksum_offset));
            if start > frame.len() || at + 2 > frame.len() {
                return false;
            }
            let mut sum = 0u32;
            for pair in frame[start..].chunks(2) {
                sum += u32::from(u16::from_be_bytes([pair[0], *pair.get(1).unwrap_or(&0)]));
            }
            while sum > 0xFFFF {
                sum = (sum & 0xFFFF) + (sum >> 16);
            }
            let mut done = !(sum as u16);
            // UDP's 0 means "no checksum": a sum of 0 is sent as all ones.
            if done == 0 {
                done = 0xFFFF;
            }
            frame[at..at + 2].copy_from_slice(&done.to_be_bytes());
            true
        }
    }
    /// The longest frame a HINT with a segment may come with: a TCP
    /// segment of up to 16 KiB of data and its headers (K58's TSO).
    pub const SEGMENTED_MAX: usize = 16 * 1024 + FRAME_MAX - 1460;
    /// The longest frame a HINT with a segment may come with through the
    /// rings, to a card that says OFFLOAD_SEGMENT_LARGE (K228 step 2):
    /// 64 KiB less one, headers and all: under Linux's GSO limit (65536),
    /// and inside IPv4's 65535-byte packet.
    pub const SEGMENTED_LARGE: usize = 64 * 1024 - 1;
    /// The longest frame a card that says OFFLOAD_JOINED hands over: an
    /// IPv4 packet's most (65535) and the Ethernet header. A listener on
    /// the rings reads into this much room, or skips what is longer.
    pub const JOINED_MAX: usize = FRAME_MAX - 1500 + 65535;

    /// Frames through shared rings (K54), in place of messages: `[
    /// LISTEN_RING, types as LISTEN's]` with two handles, the channel
    /// for doorbells and a memory object of RING_MEMORY bytes, zeroed.
    /// Not answered, as LISTEN: the client asks INFO after it, and the
    /// driver has set the RING_TAKEN word by then if it took the rings
    /// (one that did not - an older driver - closed both handles, and
    /// the client listens with messages instead). From then on the
    /// listener's frames are records in the ring at RING_IN (the driver
    /// writes, the client reads), and the client's frames to send are
    /// records in the ring at RING_OUT (the other way) - the `ring`
    /// crate's layout, RING_CAPACITY bytes of data each.
    pub const LISTEN_RING: u8 = 11;
    /// A doorbell, from the driver on the listener's channel: frames
    /// are in its ring. Sent only when the client said it sleeps.
    pub const RING_READY: u8 = 12;
    /// A doorbell, from a client on the driver's channel: frames to
    /// send are in its ring. Sent only when the driver said it sleeps.
    pub const RING_SEND: u8 = 13;
    /// Each ring's data, unless the client asks for RING_CAPACITY_LARGE:
    /// 256 KiB, some 170 whole frames or 3 segments the card joined.
    pub const RING_CAPACITY: usize = 256 * 1024;
    /// Each ring's data when the client asks for it (net-fast-2): 1 MiB,
    /// some 690 whole frames or 15 segments. With the program's stream
    /// rings grown, 256 KiB became what held the network service's
    /// receiving back on a tap (TCP in about 2.0 against 2.7 GB/s,
    /// net-fast-2's journal). Asked by RING_CAPACITY_LARGE in the u32 at
    /// RING_CAPACITY_AT, written before the driver has the memory (0, or
    /// nothing written, asks RING_CAPACITY); the memory then laid out by
    /// `ring_out(capacity)` and the functions after it. A driver that
    /// laid its rings out so sets RING_TAKEN_LARGE in place of
    /// RING_TAKEN; one that did not (an older driver: RING_TAKEN, at
    /// RING_CAPACITY) is not to be used with that memory - the client
    /// closes it and listens again at RING_CAPACITY (frames that driver
    /// took in meanwhile are lost, as at any listen). Any other value
    /// there: the driver closes the memory and the channel, as a memory
    /// too small. The network service asks for it; a test's listener
    /// need not - a set is RING_MEMORY_LARGE plus a further ring of
    /// each kind a shard, some 4 MiB a card with one shard.
    pub const RING_CAPACITY_LARGE: usize = 1024 * 1024;

    /// Payload: card addresses of groups, ADDRESS bytes each (K36):
    /// frames to these are taken from now on, as well as the card's own
    /// and everyone's, in place of the groups before. IPv6's Neighbour
    /// Discovery speaks to groups. Answered OK, or BAD_REQUEST for more
    /// than GROUPS_MAX or an address that is not a group's.
    pub const GROUPS: u8 = 14;
    pub const GROUPS_MAX: usize = 16;

    /// Whether `address` is a group's: its first bit set, and not
    /// everyone's.
    pub fn is_group(address: &[u8; ADDRESS]) -> bool {
        address[0] & 1 != 0 && *address != BROADCAST
    }
    /// The positions and the sleeper's flag before a ring's data
    /// (`ring::HEADER`).
    pub const RING_HEADER: usize = 192;
    /// Where the driver says it took the rings: RING_TAKEN, a u32.
    pub const RING_TAKEN_AT: usize = 0;
    pub const RING_TAKEN: u32 = 0x4B35_3421;
    /// RING_TAKEN's place, when the rings were laid out at
    /// RING_CAPACITY_LARGE.
    pub const RING_TAKEN_LARGE: u32 = 0x4B35_3422;
    /// Where the client asks for RING_CAPACITY_LARGE: a u32.
    pub const RING_CAPACITY_AT: usize = 60;
    /// The ring of frames received, then the ring of frames to send.
    pub const RING_IN: usize = 64;
    pub const RING_OUT: usize = ring_out(RING_CAPACITY);
    pub const RING_MEMORY: usize = ring_memory(RING_CAPACITY);
    pub const RING_MEMORY_LARGE: usize = ring_memory(RING_CAPACITY_LARGE);
    /// RING_OUT, for rings of `capacity` bytes of data.
    pub const fn ring_out(capacity: usize) -> usize {
        RING_IN + RING_HEADER + capacity
    }
    /// RING_MEMORY, for rings of `capacity` bytes of data.
    pub const fn ring_memory(capacity: usize) -> usize {
        ring_out(capacity) + RING_HEADER + capacity
    }
    /// RING_SEND_SIZE, for rings of `capacity` bytes of data.
    pub const fn ring_size(capacity: usize) -> usize {
        RING_HEADER + capacity
    }
    /// `ring_send_at`, for rings of `capacity` bytes of data.
    pub const fn ring_send_at_of(capacity: usize, k: usize) -> usize {
        ring_memory(capacity) + k * ring_size(capacity)
    }
    /// `ring_receive_at`, for rings of `capacity` bytes of data.
    pub const fn ring_receive_at_of(capacity: usize, sends: usize, j: usize) -> usize {
        ring_send_at_of(capacity, sends) + j * ring_size(capacity)
    }
    /// Further rings of frames to send (K203 step 5), one for each of a
    /// client's threads that sends, so that they never share one: a
    /// LISTEN_RING memory of RING_MEMORY + k * RING_SEND_SIZE bytes
    /// asks for k more (RING_SENDS_MAX at most), the k-th at
    /// `ring_send_at(k)` - written by the client, as RING_OUT. The
    /// frames of the k-th go out on the card's queue pair k (modulo its
    /// pairs, K228 step 4); those of RING_OUT on the pair the driver
    /// picks. The driver puts how many it took in the u32 at
    /// RING_SENDS_AT before it sets RING_TAKEN; a driver that takes
    /// none (an older one) leaves it 0, and the client sends through
    /// RING_OUT alone.
    pub const RING_SENDS_AT: usize = 4;
    pub const RING_SENDS_MAX: usize = 4;
    pub const RING_SEND_SIZE: usize = ring_size(RING_CAPACITY);
    /// Where the `k`-th further ring of frames to send is (from 0).
    pub const fn ring_send_at(k: usize) -> usize {
        ring_send_at_of(RING_CAPACITY, k)
    }
    /// Further rings of frames received (K228, k228-rest-1), one for each
    /// of a client's threads that receives - net's shard threads, a
    /// thread a card queue pair: `[LISTEN_RING, types]` with handles
    /// (channel, memory, bell 0, ..., bell r-1) asks for r of them
    /// (RING_RECEIVES_MAX at most), each bell a channel for that ring's
    /// doorbells alone (RING_READY), so that the driver wakes only the
    /// thread whose ring it wrote. The memory holds them after the
    /// further rings to send - RING_MEMORY + (k + r) * RING_SEND_SIZE
    /// bytes for k of those and r of these - the j-th at
    /// `ring_receive_at(k, j)`, written by the driver as RING_IN. A TCP
    /// segment (`is_tcp_segment`) that the card received on its queue
    /// pair p goes to receive ring p mod r; every other frame to RING_IN,
    /// as before. The driver puts how many it took in the u32 at
    /// RING_RECEIVES_AT before it sets RING_TAKEN. A driver older than
    /// this refuses a LISTEN_RING with more than two handles (it closes
    /// them, and RING_TAKEN stays 0): the client then listens with no
    /// further receive rings.
    pub const RING_RECEIVES_AT: usize = 8;
    pub const RING_RECEIVES_MAX: usize = 4;
    /// Where the `j`-th further ring of frames received is (from 0), in
    /// a memory with `sends` further rings to send.
    pub const fn ring_receive_at(sends: usize, j: usize) -> usize {
        ring_receive_at_of(RING_CAPACITY, sends, j)
    }
    /// Steering (K228: RSS, virtio's VIRTIO_NET_F_RSS), asked by the
    /// client before it sends LISTEN_RING: over how many of its receive
    /// rings (a u32 at RING_STEER_AT: 0 or 1 asks none), by the
    /// RSS_KEY-byte key at RING_KEY_AT. A card that can has its frames
    /// hashed (Toeplitz, under that key: source address, destination
    /// address, source port, destination port), and the hash's low
    /// bits an entry of an RSS_TABLE-entry table whose entry i sends to
    /// queue pair `toeplitz::entry(i, steer)` (the `net` crate's: the
    /// client chooses its threads by the same) - so a connection's
    /// frames all come in on one pair, to one ring. The driver writes 1
    /// in the u32 at RING_STEERED_AT, before RING_TAKEN, if the card does
    /// so now; 0, and frames come in on whatever pair the card chooses.
    pub const RING_STEER_AT: usize = 12;
    pub const RING_KEY_AT: usize = 16;
    pub const RSS_KEY: usize = 40;
    pub const RING_STEERED_AT: usize = RING_KEY_AT + RSS_KEY;
    pub const RSS_TABLE: usize = 128;

    /// Whether `frame` is a TCP segment whole (K228: what goes to a
    /// further receive ring): IPv4 whose protocol is TCP and that is not
    /// a fragment, or IPv6 whose first next header is TCP. Anything else
    /// - ARP, ICMP, UDP, a fragment, an IPv6 extension header, a VLAN's
    /// tag - is not.
    pub fn is_tcp_segment(frame: &[u8]) -> bool {
        match frame_type(frame) {
            Some(0x0800) => match frame.get(14..34) {
                Some(ip) => ip[0] >> 4 == 4 && ip[0] & 0xF >= 5 && ip[9] == 6 && u16::from_be_bytes([ip[6], ip[7]]) & 0x3FFF == 0,
                None => false,
            },
            Some(0x86DD) => frame.get(14..54).is_some_and(|ip| ip[0] >> 4 == 6 && ip[6] == 6),
            _ => false,
        }
    }
    /// A frame received's tag: the card checked its checksums and found
    /// them right (as CHECKED).
    pub const RING_CHECKED: u32 = 1;
    /// A frame to send's tag: a HINT's Hint::SIZE bytes come before it.
    pub const RING_HINTED: u32 = 2;

    /// A CRASH request: none for a count of 0 or past CRASH_MAX.
    pub fn crash_request(frames: u64) -> Option<[u8; 9]> {
        if !(1..=CRASH_MAX).contains(&frames) {
            return None;
        }
        let mut request = [0u8; 9];
        request[0] = CRASH;
        request[1..].copy_from_slice(&frames.to_le_bytes());
        Some(request)
    }

    /// The count a CRASH request carries, if it is one.
    pub fn crash_count(request: &[u8]) -> Option<u64> {
        let request: &[u8; 9] = request.try_into().ok()?;
        if request[0] != CRASH {
            return None;
        }
        let frames = u64::from_le_bytes(request[1..].try_into().ok()?);
        (1..=CRASH_MAX).contains(&frames).then_some(frames)
    }

    pub const OK: u8 = 0;
    pub const BAD_REQUEST: u8 = 1;

    /// Most bytes of a frame in one message: kept to MESSAGE_SMALL's,
    /// though a message may now carry a whole frame - that is the
    /// network lane's K54, with its tests at these boundaries.
    pub const PIECE_MAX: usize = super::MESSAGE_SMALL as usize - 1;

    /// What the driver has counted since it started.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct Stats {
        /// Frames the card handed over.
        pub received: u64,
        /// Of those: passed on to the listener.
        pub delivered: u64,
        /// Addressed to another card, and not to everyone.
        pub not_ours: u64,
        /// Nobody was listening, or the listener had no room.
        pub dropped: u64,
        /// Frames given to the card to send.
        pub sent: u64,
        /// Frames a client asked to send that were not: too short, too
        /// long, or the card had no room.
        pub refused: u64,
    }

    impl Stats {
        pub const SIZE: usize = 6 * 8;

        pub fn to_bytes(&self) -> [u8; Stats::SIZE] {
            let mut bytes = [0u8; Stats::SIZE];
            let fields = [self.received, self.delivered, self.not_ours, self.dropped, self.sent, self.refused];
            for (chunk, field) in bytes.as_chunks_mut::<8>().0.iter_mut().zip(fields) {
                *chunk = field.to_le_bytes();
            }
            bytes
        }

        pub fn from_bytes(bytes: &[u8]) -> Option<Stats> {
            if bytes.len() != Stats::SIZE {
                return None;
            }
            let mut fields = bytes.as_chunks::<8>().0.iter().map(|&chunk| u64::from_le_bytes(chunk));
            let mut next = || fields.next().unwrap_or(0);
            Some(Stats { received: next(), delivered: next(), not_ours: next(), dropped: next(), sent: next(), refused: next() })
        }
    }

    /// Is a frame that begins `frame` for the card whose address is
    /// `ours`? For it alone, or for everyone. (Not: for a group. No
    /// one here has joined one yet.)
    pub fn for_us(frame: &[u8], ours: &[u8; ADDRESS]) -> bool {
        frame.get(..ADDRESS).is_some_and(|to| to == ours || to == BROADCAST)
    }

    /// `frame` as the messages it travels in: (op, bytes) pairs, the
    /// last one LAST. An empty frame is one empty LAST.
    pub fn split(frame: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
        split_by(frame, PIECE_MAX)
    }

    /// As `split`, in pieces of `most` bytes: a segment for the card to
    /// cut up (K58) goes in pieces as big as a message, two for the
    /// longest - in PIECE_MAX it would be seventeen, half a channel's
    /// queue.
    pub fn split_by(frame: &[u8], most: usize) -> impl Iterator<Item = (u8, &[u8])> {
        let most = most.max(1);
        let pieces = frame.len().div_ceil(most).max(1);
        (0..pieces).map(move |n| {
            let piece = &frame[n * most..frame.len().min((n + 1) * most)];
            (if n + 1 == pieces { LAST } else { PART }, piece)
        })
    }

    /// Puts a frame together from its messages - and its HINT or
    /// CHECKED, if one came before it (K58).
    pub struct Assembler {
        frame: [u8; SEGMENTED_MAX],
        length: usize,
        /// The frame so far is longer than a frame may be: what is left
        /// of it is thrown away, up to and with its LAST.
        too_long: bool,
        /// The HINT for the frame being put together, and the one for
        /// the frame last made whole.
        hint: Option<Hint>,
        last_hint: Option<Hint>,
        /// Whether the frame last made whole ended with CHECKED.
        checked: bool,
        last_checked: bool,
    }

    /// What one message did.
    #[derive(Debug, PartialEq, Eq)]
    pub enum Fed<'a> {
        /// A piece; the frame is not whole yet.
        More,
        /// The frame, whole.
        Frame(&'a [u8]),
        /// The frame this message ended was longer than FRAME_MAX.
        TooLong,
        /// Not a PART, a LAST, a DROP, a HINT or a CHECKED.
        NotAFrame,
    }

    impl Assembler {
        pub const fn new() -> Assembler {
            Assembler { frame: [0; SEGMENTED_MAX], length: 0, too_long: false, hint: None, last_hint: None, checked: false, last_checked: false }
        }

        /// The HINT that came with the frame last made whole (K58).
        pub fn hint(&self) -> Option<Hint> {
            self.last_hint
        }

        /// Whether a CHECKED came with the frame last made whole (K58).
        pub fn checked(&self) -> bool {
            self.last_checked
        }

        /// One message, as it was received (the op first).
        pub fn feed(&mut self, message: &[u8]) -> Fed<'_> {
            self.feed_with(message).0
        }

        /// As `feed`, and with a frame made whole, its HINT and whether
        /// it was CHECKED (K58).
        pub fn feed_with(&mut self, message: &[u8]) -> (Fed<'_>, Option<Hint>, bool) {
            let fed = self.take(message);
            let (hint, checked) = (self.last_hint, self.last_checked);
            let fed = match fed {
                Taken::More => Fed::More,
                Taken::Frame(length) => Fed::Frame(&self.frame[..length]),
                Taken::TooLong => Fed::TooLong,
                Taken::NotAFrame => Fed::NotAFrame,
            };
            (fed, hint, checked)
        }

        fn take(&mut self, message: &[u8]) -> Taken {
            type Fed = Taken;
            let Some((&op, piece)) = message.split_first() else { return Fed::NotAFrame };
            if op == DROP {
                self.length = 0;
                self.too_long = false;
                self.hint = None;
                self.checked = false;
                return Fed::More;
            }
            // Before a frame's first piece only.
            if op == HINT && self.length == 0 {
                return match Hint::from_message(message) {
                    Some(hint) => {
                        self.hint = Some(hint);
                        Fed::More
                    }
                    None => Fed::NotAFrame,
                };
            }
            if op == CHECKED {
                self.checked = true;
            }
            if op != PART && op != LAST && op != CHECKED {
                return Fed::NotAFrame;
            }
            // A frame may be longer than FRAME_MAX only if the card is
            // to cut it up.
            let most = if self.hint.is_some_and(|hint| hint.segment != 0) { SEGMENTED_MAX } else { FRAME_MAX };
            match self.frame[..most].get_mut(self.length..self.length + piece.len()) {
                Some(room) if !self.too_long => {
                    room.copy_from_slice(piece);
                    self.length += piece.len();
                }
                _ => self.too_long = true,
            }
            if op == PART {
                return Fed::More;
            }
            // LAST, or CHECKED: the frame is whole.
            let (length, too_long) = (self.length, self.too_long);
            self.length = 0;
            self.too_long = false;
            self.last_hint = self.hint.take();
            self.last_checked = core::mem::take(&mut self.checked);
            if too_long {
                Fed::TooLong
            } else {
                Fed::Frame(length)
            }
        }
    }

    /// `Fed`, with a length for the frame: what `take` found.
    enum Taken {
        More,
        Frame(usize),
        TooLong,
        NotAFrame,
    }

    impl Default for Assembler {
        fn default() -> Self {
            Self::new()
        }
    }

    /// Most frame types one LISTEN may name, and most listeners the
    /// driver keeps at once.
    pub const LISTEN_TYPES_MAX: usize = 4;
    pub const LISTENERS_MAX: usize = 4;

    /// The type of a frame: bytes 12 and 13, which say what its payload
    /// is (0x0800: an IPv4 packet).
    pub fn frame_type(frame: &[u8]) -> Option<u16> {
        Some(u16::from_be_bytes([*frame.get(12)?, *frame.get(13)?]))
    }

    /// The types a LISTEN names: what follows its first byte. None if
    /// that is not a list of at most LISTEN_TYPES_MAX types.
    pub fn listen_types(payload: &[u8]) -> Option<([u16; LISTEN_TYPES_MAX], usize)> {
        if !payload.len().is_multiple_of(2) || payload.len() > 2 * LISTEN_TYPES_MAX {
            return None;
        }
        let mut types = [0u16; LISTEN_TYPES_MAX];
        for (kind, bytes) in types.iter_mut().zip(payload.as_chunks::<2>().0) {
            *kind = u16::from_be_bytes(*bytes);
        }
        Some((types, payload.len() / 2))
    }

    /// One listener: who (for the driver, a channel), and for what.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct Listener<H> {
        pub who: H,
        types: [u16; LISTEN_TYPES_MAX],
        /// How many of `types` count. None: every frame no one else
        /// asked for by type.
        count: usize,
        /// It was sent the first piece of a frame and not the last: it
        /// must be told to forget it (DROP) before the next.
        pub torn: bool,
    }

    impl<H> Listener<H> {
        fn wants(&self, kind: u16) -> bool {
            self.types[..self.count].contains(&kind)
        }
    }

    /// Who gets which frames. A frame goes to the listener that named
    /// its type; if none did, to the one that named none.
    ///
    /// A new listener takes over what it asks for: a type it names is
    /// taken from whoever had it, and a listener left with nothing -
    /// or an older one that also named no types - is closed. So a
    /// program that starts again simply asks again, and one that
    /// listens for a type of its own disturbs nobody.
    pub struct Listeners<H: Copy, const N: usize> {
        slots: [Option<Listener<H>>; N],
    }

    impl<H: Copy, const N: usize> Listeners<H, N> {
        pub fn new() -> Self {
            Listeners { slots: [None; N] }
        }

        /// Adds a listener for `types` (at most LISTEN_TYPES_MAX are
        /// looked at). `closed` is called for every listener this
        /// ends, and for `who` itself if there is no room - false is
        /// returned then.
        pub fn add(&mut self, who: H, types: &[u16], mut closed: impl FnMut(H)) -> bool {
            let count = types.len().min(LISTEN_TYPES_MAX);
            let mut mine = [0u16; LISTEN_TYPES_MAX];
            mine[..count].copy_from_slice(&types[..count]);
            for slot in &mut self.slots {
                let Some(old) = slot else { continue };
                let ended = if old.count == 0 {
                    count == 0
                } else {
                    // Keep the types the new one did not name.
                    let mut kept = 0;
                    for n in 0..old.count {
                        if !mine[..count].contains(&old.types[n]) {
                            old.types[kept] = old.types[n];
                            kept += 1;
                        }
                    }
                    old.count = kept;
                    kept == 0
                };
                if ended {
                    closed(old.who);
                    *slot = None;
                }
            }
            match self.slots.iter_mut().find(|slot| slot.is_none()) {
                Some(slot) => {
                    *slot = Some(Listener { who, types: mine, count, torn: false });
                    true
                }
                None => {
                    closed(who);
                    false
                }
            }
        }

        /// The listener a frame of type `kind` goes to, if any.
        pub fn find(&mut self, kind: u16) -> Option<&mut Listener<H>> {
            let by_type = self.slots.iter().position(|slot| slot.as_ref().is_some_and(|listener| listener.wants(kind)));
            let found = by_type.or_else(|| self.slots.iter().position(|slot| slot.as_ref().is_some_and(|listener| listener.count == 0)))?;
            self.slots[found].as_mut()
        }

        /// Forgets the listener `who` (it has gone). True if it was one.
        pub fn remove(&mut self, who: H) -> bool
        where
            H: PartialEq,
        {
            let mut found = false;
            for slot in &mut self.slots {
                if slot.as_ref().is_some_and(|listener| listener.who == who) {
                    *slot = None;
                    found = true;
                }
            }
            found
        }

        pub fn count(&self) -> usize {
            self.slots.iter().flatten().count()
        }
    }

    impl<H: Copy, const N: usize> Default for Listeners<H, N> {
        fn default() -> Self {
            Self::new()
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_tcp_segment_whole_and_nothing_else() {
            let mut v4 = [0u8; 60];
            v4[12..14].copy_from_slice(&[0x08, 0x00]);
            v4[14] = 0x45;
            v4[23] = 6;
            assert!(is_tcp_segment(&v4));
            let mut udp = v4;
            udp[23] = 17;
            assert!(!is_tcp_segment(&udp), "UDP");
            let mut first = v4;
            first[20] = 0x20; // more fragments
            assert!(!is_tcp_segment(&first), "the first fragment");
            let mut later = v4;
            later[21] = 1; // an offset
            assert!(!is_tcp_segment(&later), "a later fragment");
            let mut df = v4;
            df[20] = 0x40; // don't fragment: whole
            assert!(is_tcp_segment(&df));
            let mut short = v4;
            short[14] = 0x44;
            assert!(!is_tcp_segment(&short), "a header shorter than 20");
            assert!(!is_tcp_segment(&v4[..33]), "cut short");
            let mut v6 = [0u8; 74];
            v6[12..14].copy_from_slice(&[0x86, 0xDD]);
            v6[14] = 0x60;
            v6[20] = 6;
            assert!(is_tcp_segment(&v6));
            let mut hop = v6;
            hop[20] = 0; // a hop-by-hop header first
            assert!(!is_tcp_segment(&hop));
            let mut arp = v4;
            arp[12..14].copy_from_slice(&[0x08, 0x06]);
            assert!(!is_tcp_segment(&arp));
            assert!(RING_STEERED_AT + 4 <= RING_IN && RING_RECEIVES_AT + 4 <= RING_STEER_AT && RING_STEER_AT + 4 <= RING_KEY_AT);
            assert_eq!(ring_receive_at(2, 1), RING_MEMORY + 3 * RING_SEND_SIZE);
            assert!(RING_STEERED_AT + 4 <= RING_CAPACITY_AT && RING_CAPACITY_AT + 4 <= RING_IN && RING_CAPACITY_AT % 4 == 0);
            assert_eq!(ring_receive_at_of(RING_CAPACITY_LARGE, 1, 1), RING_MEMORY_LARGE + 2 * (RING_HEADER + RING_CAPACITY_LARGE));
            assert_eq!(ring_receive_at_of(RING_CAPACITY, 2, 1), ring_receive_at(2, 1));
            assert!(RING_TAKEN_LARGE != RING_TAKEN && RING_MEMORY_LARGE % 64 == 0 && ring_size(RING_CAPACITY_LARGE) % 64 == 0);
        }

        #[test]
        fn a_group_is_neither_one_card_nor_everyone() {
            assert!(is_group(&[0x33, 0x33, 0xFF, 0x12, 0x34, 0x56]));
            assert!(is_group(&[0x01, 0x00, 0x5E, 0, 0, 1]));
            assert!(!is_group(&BROADCAST), "everyone's is taken anyway");
            assert!(!is_group(&[0x52, 0x54, 0, 0x12, 0x34, 0x56]), "one card's");
        }
        extern crate std;
        use std::vec::Vec;

        #[test]
        fn a_frame_goes_to_whoever_named_its_type() {
            let mut listeners = Listeners::<u32, 4>::new();
            let mut closed = Vec::new();
            assert!(listeners.find(0x0800).is_none());
            assert!(listeners.add(1, &[], |who| closed.push(who)));
            assert_eq!(listeners.find(0x0800).map(|l| l.who), Some(1), "no types named: everything");
            assert!(listeners.add(2, &[0x0800, 0x0806], |who| closed.push(who)));
            assert_eq!(listeners.find(0x0800).map(|l| l.who), Some(2));
            assert_eq!(listeners.find(0x0806).map(|l| l.who), Some(2));
            assert_eq!(listeners.find(0x88B5).map(|l| l.who), Some(1), "what nobody named");
            assert!(closed.is_empty());

            // A type taken over: the old listener keeps its other one.
            assert!(listeners.add(3, &[0x0806], |who| closed.push(who)));
            assert_eq!(listeners.find(0x0806).map(|l| l.who), Some(3));
            assert_eq!(listeners.find(0x0800).map(|l| l.who), Some(2));
            assert!(closed.is_empty());
            // And then its last: it is closed.
            assert!(listeners.add(4, &[0x0800], |who| closed.push(who)));
            assert_eq!(closed, [2]);
            assert_eq!(listeners.find(0x0800).map(|l| l.who), Some(4));
            // A second listener for everything else replaces the first,
            // and nobody who named a type.
            assert!(listeners.add(5, &[], |who| closed.push(who)));
            assert_eq!(closed, [2, 1]);
            assert_eq!(listeners.find(0x1234).map(|l| l.who), Some(5));
            assert_eq!(listeners.find(0x0806).map(|l| l.who), Some(3));
            assert_eq!(listeners.count(), 3);
        }

        #[test]
        fn listeners_come_and_go() {
            let mut listeners = Listeners::<u32, 2>::new();
            let mut closed = Vec::new();
            assert!(listeners.add(1, &[1], |who| closed.push(who)));
            assert!(listeners.add(2, &[2], |who| closed.push(who)));
            // No room: the newcomer is the one turned away.
            assert!(!listeners.add(3, &[3], |who| closed.push(who)));
            assert_eq!(closed, [3]);
            assert_eq!(listeners.find(3).map(|l| l.who), None);
            // Unless it takes someone's place.
            assert!(listeners.add(4, &[2], |who| closed.push(who)));
            assert_eq!(closed, [3, 2]);
            assert!(listeners.remove(1));
            assert!(!listeners.remove(1));
            assert_eq!(listeners.find(1).map(|l| l.who), None);
            assert_eq!(listeners.count(), 1);
            // What a listener is told is remembered with it.
            listeners.find(2).unwrap().torn = true;
            assert!(listeners.find(2).unwrap().torn);
            // More types than can be named: the first four count.
            assert!(listeners.add(9, &[10, 11, 12, 13, 14], |who| closed.push(who)));
            assert_eq!(listeners.find(13).map(|l| l.who), Some(9));
            assert_eq!(listeners.find(14).map(|l| l.who), None);
        }

        #[test]
        fn the_types_of_a_listen_and_of_a_frame() {
            assert_eq!(listen_types(&[]), Some(([0; 4], 0)));
            assert_eq!(listen_types(&[0x08, 0x00, 0x08, 0x06]), Some(([0x0800, 0x0806, 0, 0], 2)));
            assert_eq!(listen_types(&[1, 2, 3, 4, 5, 6, 7, 8]).map(|(_, count)| count), Some(4));
            assert_eq!(listen_types(&[0x08]), None);
            assert_eq!(listen_types(&[0; 10]), None);
            let mut frame = [0u8; 14];
            frame[12..].copy_from_slice(&[0x88, 0xB5]);
            assert_eq!(frame_type(&frame), Some(0x88B5));
            assert_eq!(frame_type(&frame[..13]), None);
        }

        fn pattern(length: usize) -> Vec<u8> {
            (0..length).map(|i| (i * 7 + (i >> 8)) as u8).collect()
        }

        /// A frame through `split` and back through an `Assembler`.
        fn round_trip(assembler: &mut Assembler, frame: &[u8]) -> Vec<u8> {
            let mut messages: Vec<Vec<u8>> = Vec::new();
            for (op, piece) in split(frame) {
                let mut message = std::vec![op];
                message.extend_from_slice(piece);
                assert!(message.len() <= crate::MESSAGE_MAX as usize);
                messages.push(message);
            }
            let (last, parts) = messages.split_last().unwrap();
            for part in parts {
                assert_eq!(assembler.feed(part), Fed::More);
            }
            match assembler.feed(last) {
                Fed::Frame(whole) => whole.to_vec(),
                other => panic!("{other:?}"),
            }
        }

        #[test]
        fn a_frame_of_any_length_survives_being_cut_into_messages() {
            let mut assembler = Assembler::new();
            // Around every place a cut falls, and both ends.
            for length in [0, 1, FRAME_MIN, 60, PIECE_MAX - 1, PIECE_MAX, PIECE_MAX + 1, 1500, FRAME_MAX - 1, FRAME_MAX] {
                let frame = pattern(length);
                assert_eq!(round_trip(&mut assembler, &frame), frame, "{length} bytes");
            }
        }

        #[test]
        fn a_hint_or_checked_goes_with_the_next_frame_only() {
            let mut assembler = Assembler::new();
            let hint = Hint { checksum_start: 34, checksum_offset: 16, segment: 1460 };
            assert_eq!(Hint::from_message(&hint.to_message()), Some(hint));
            assert_eq!(Hint::from_message(&[HINT, 1, 2]), None);
            // A segment longer than a frame: only with a hint that says so.
            let long = pattern(8000);
            assert_eq!(assembler.feed(&hint.to_message()), Fed::More);
            assert_eq!(round_trip(&mut assembler, &long), long);
            assert_eq!(assembler.hint(), Some(hint));
            assert!(!assembler.checked());
            let frame = pattern(100);
            assert_eq!(round_trip(&mut assembler, &frame), frame);
            assert_eq!(assembler.hint(), None, "for that frame only");
            assert!(matches!(assembler.feed(&[PART, 1]), Fed::More));
            let mut tail = std::vec![LAST];
            tail.extend_from_slice(&long[..FRAME_MAX]);
            assert_eq!(assembler.feed(&tail), Fed::TooLong, "longer than a frame, with no hint");
            // CHECKED ends a frame as LAST does, and says so of it alone.
            assert_eq!(assembler.feed(&[PART, 1, 2]), Fed::More);
            assert_eq!(assembler.feed(&[CHECKED, 3]), Fed::Frame(&[1, 2, 3]));
            assert!(assembler.checked());
            assert_eq!(round_trip(&mut assembler, &frame), frame);
            assert!(!assembler.checked());
            // A hint only before a frame's first piece.
            assert_eq!(assembler.feed(&[PART, 1]), Fed::More);
            assert_eq!(assembler.feed(&hint.to_message()), Fed::NotAFrame);
            assert_eq!(assembler.feed(&[DROP]), Fed::More);
        }

        #[test]
        fn a_checksum_finished_as_a_card_would() {
            // A UDP header (ports 1 and 2, length 10) and two bytes, the
            // field holding a pseudo-header sum of 0x1234.
            let mut frame = std::vec![0u8; 14];
            frame[4..].copy_from_slice(&[0, 1, 0, 2, 0, 10, 0x12, 0x34, 0xAB, 0xCD]);
            let hint = Hint { checksum_start: 4, checksum_offset: 6, segment: 0 };
            assert!(hint.finish(&mut frame));
            // The sum over what was summed, the result in it, is all ones.
            let mut sum = 0u32;
            for pair in frame[4..].chunks(2) {
                sum += u32::from(u16::from_be_bytes([pair[0], pair[1]]));
            }
            let field = u16::from_be_bytes([frame[10], frame[11]]);
            let rest = sum - u32::from(field) + 0x1234;
            let mut folded = rest;
            while folded > 0xFFFF {
                folded = (folded & 0xFFFF) + (folded >> 16);
            }
            assert_eq!(field, !(folded as u16));
            assert!(!Hint { checksum_start: 13, checksum_offset: 6, segment: 0 }.finish(&mut frame), "past the end");
        }

        #[test]
        fn how_many_messages_a_frame_takes() {
            let count = |length: usize| split(&pattern(length)).count();
            assert_eq!(count(0), 1);
            assert_eq!(count(PIECE_MAX), 1);
            assert_eq!(count(PIECE_MAX + 1), 2);
            assert_eq!(count(FRAME_MAX), 2);
            // Only the last is LAST.
            let ops: Vec<u8> = split(&pattern(FRAME_MAX)).map(|(op, _)| op).collect();
            assert_eq!(ops, [PART, LAST]);
        }

        #[test]
        fn a_frame_too_long_is_refused_whole_and_the_next_one_is_not() {
            let mut assembler = Assembler::new();
            let mut part = std::vec![PART];
            part.extend_from_slice(&pattern(PIECE_MAX));
            assert_eq!(assembler.feed(&part), Fed::More);
            assert_eq!(assembler.feed(&part), Fed::More); // 2046 bytes by now
            assert_eq!(assembler.feed(&[LAST, 1, 2, 3]), Fed::TooLong);
            // Nothing of it is left over.
            assert_eq!(assembler.feed(&[LAST, 9, 8]), Fed::Frame(&[9, 8]));
        }

        #[test]
        fn one_byte_over_is_too_long() {
            let mut assembler = Assembler::new();
            let frame = pattern(FRAME_MAX + 1);
            let mut result = None;
            for (op, piece) in split(&frame) {
                let mut message = std::vec![op];
                message.extend_from_slice(piece);
                result = Some(matches!(assembler.feed(&message), Fed::TooLong));
            }
            assert_eq!(result, Some(true));
        }

        #[test]
        fn what_is_not_a_piece_of_a_frame_changes_nothing() {
            let mut assembler = Assembler::new();
            assert_eq!(assembler.feed(&[PART, 1, 2]), Fed::More);
            assert_eq!(assembler.feed(&[]), Fed::NotAFrame);
            assert_eq!(assembler.feed(&[INFO]), Fed::NotAFrame);
            assert_eq!(assembler.feed(&[LAST, 3]), Fed::Frame(&[1, 2, 3]));
        }

        #[test]
        fn pieces_of_a_frame_given_up_are_forgotten() {
            let mut assembler = Assembler::new();
            assert_eq!(assembler.feed(&[PART, 0xEE, 0xEE]), Fed::More);
            assert_eq!(assembler.feed(&[DROP]), Fed::More);
            assert_eq!(assembler.feed(&[LAST, 1]), Fed::Frame(&[1]));
            // Also after too much: the next frame starts clean.
            let mut part = std::vec![PART];
            part.extend_from_slice(&pattern(PIECE_MAX));
            assembler.feed(&part);
            assembler.feed(&part);
            assert_eq!(assembler.feed(&[DROP]), Fed::More);
            assert_eq!(assembler.feed(&[LAST, 2]), Fed::Frame(&[2]));
        }

        #[test]
        fn who_a_frame_is_for() {
            let ours = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
            let mut frame = pattern(FRAME_MIN);
            frame[..6].copy_from_slice(&ours);
            assert!(for_us(&frame, &ours));
            frame[..6].copy_from_slice(&BROADCAST);
            assert!(for_us(&frame, &ours));
            frame[..6].copy_from_slice(&[0x52, 0x54, 0x00, 0x12, 0x34, 0x57]);
            assert!(!for_us(&frame, &ours));
            // A group address (the lowest bit of the first byte).
            frame[..6].copy_from_slice(&[0x01, 0x00, 0x5E, 0, 0, 1]);
            assert!(!for_us(&frame, &ours));
            // Too short to say.
            assert!(!for_us(&ours[..5], &ours));
        }

        #[test]
        fn the_counters_survive_the_trip_through_bytes() {
            let stats = Stats { received: 1 << 40, delivered: 2, not_ours: 3, dropped: 4, sent: 5, refused: 6 };
            assert_eq!(Stats::from_bytes(&stats.to_bytes()), Some(stats));
            assert_eq!(Stats::from_bytes(&stats.to_bytes()[1..]), None);
        }
    }
}

/// The network service's protocol: what a program asks of the machine's
/// network stack (`user/src/bin/net.rs`), which owns the card.
///
/// Requests, each with the end of a fresh channel for the reply
/// `[status] [payload]`:
///
///   INFO      who this machine is on its network, and what the stack
///             has counted (`Info`)
///   PING      `Ping`: send an echo request, and answer when its reply
///             comes - or when the wait is over (TIMED_OUT), or when
///             nobody on the wire has the address (UNREACHABLE)
///   UDP_BIND  a port (u16 LE; 0: any free one), and a second handle:
///             one end of a channel that from now on *is* the socket.
///             Reply payload: the port (u16 LE)
///
/// A socket is a channel, both ways: each message one datagram,
/// `[address: 4 bytes] [port: u16 LE] [data]`. Sent by the program,
/// the address and port are where it goes; sent by the service, where
/// it came from. Closing the channel closes the socket and frees the
/// port - also when a program ends without saying so.
///
/// No reply for a datagram: a network promises nothing about one, and
/// neither does this. A datagram a program has no room for is dropped
/// and counted.
/// Sound out (TheTaaJ K47): what a program says to the `audio` driver,
/// which it finds by the name "audio". Each request carries, as its
/// one handle, the channel its answer goes back on: a status byte
/// (OK, or one of the errors below), then the payload said.
///
/// Samples are 16-bit signed, little-endian, the channels interleaved.
/// One program at a time: a START ends whatever was playing.
pub mod audio {
    /// Reply payload: the card's description, as text.
    pub const INFO: u8 = 1;
    /// Payload: the rate in Hz (u32 LE), then the channels (1 byte: 1
    /// or 2 for a driver; 1 to 8 for the audio service). The sound is
    /// silent until samples come. A sixth byte asks for samples of 24
    /// or 32 bits (K242). Ten bytes (audio-k239-k242-1): the sixth
    /// byte, then the channels' layout - a u32 LE of `SPEAKER_*` bits,
    /// one a channel, in the bits' order (WAVE_FORMAT_EXTENSIBLE's
    /// channel mask); 0 is the default for the count (`default_layout`).
    /// Without it the layout is that default - an old program's stereo
    /// is stereo. A driver given a layout it cannot play (or from
    /// before it: ten bytes) says UNSUPPORTED or BAD_REQUEST; the audio
    /// service asks a card for its most channels that way and folds
    /// every stream to them.
    pub const START: u8 = 2;
    /// Payload: samples. Answered once they are all in the card's ring
    /// - at most a fraction of a second ahead of what is being heard,
    /// which is how a program keeps pace with the sound. A driver's
    /// answer (K239) is `[status, ahead u32 LE]` - the bytes fed and
    /// not yet played - and (audio-k239-k242-1) a u32 LE more, its
    /// underruns since START: the audio service's POSITION.
    pub const SAMPLES: u8 = 3;
    /// Answered once everything sent has been played; then the sound
    /// stops.
    pub const DRAIN: u8 = 4;
    /// Stops at once.
    pub const STOP: u8 = 5;
    /// Recording (K48), payload as START's: from the card's input - a
    /// microphone or a line in - from now on. What was recorded and not
    /// taken before is dropped. A sixth byte, as START's, asks for 24
    /// or 32 bits (sound-7), each sample in four bytes at their top -
    /// UNSUPPORTED if the card's input does not take it (ask for 16).
    /// A seventh byte (K242, k242-voice-1) holds flags: `RECORD_ECHO`.
    /// Five or six bytes mean no flags, as before; a flag the driver
    /// does not know, or a driver from before them, is BAD_REQUEST.
    pub const RECORD: u8 = 6;
    /// RECORD's seventh byte: what the card plays is taken out of what
    /// it records - the echo of the speakers in the microphone
    /// (`hda::echo`). Only the `audio` driver (HD Audio) does it.
    pub const RECORD_ECHO: u8 = 1;
    /// Reply payload: what has been recorded since the last TAKE, as
    /// much as a message holds - nothing, if nothing new has come. A
    /// program takes at least once every third of a second (the ring),
    /// or the oldest is lost.
    pub const TAKE: u8 = 7;
    /// Recording stopped. Reply payload: the bytes recorded and the
    /// bytes lost (taken too late), u64 LE each.
    pub const RECORD_STOP: u8 = 8;
    /// A stream of the program's own (K47's audio service, `mixer`):
    /// sent with two handles - where to answer, and one end of a
    /// channel. The requests above then go on that channel, and its
    /// sound is mixed with every other program's. Closing it ends its
    /// sound. (The driver itself does not take it: BAD_REQUEST.)
    pub const OPEN: u8 = 9;
    /// The volume (K237), the audio service's (the driver itself does
    /// not take it: BAD_REQUEST): `[VOLUME, which, level, muted]` -
    /// `which` VOLUME_ALL (the sum of every program's sound) or
    /// VOLUME_STREAM (this session's own), `level` 0 to 100 (more is
    /// 100), `muted` 0 or 1. Kept until changed, or the service ends.
    pub const VOLUME: u8 = 10;
    /// Reply payload: `[level, muted]` of the whole sound, then of this
    /// session's own - four bytes.
    pub const VOLUME_GET: u8 = 11;
    pub const VOLUME_ALL: u8 = 0;
    pub const VOLUME_STREAM: u8 = 1;
    /// The delay from a sample's arrival to its being heard (K239,
    /// k239-lead-1): reply payload a `Latency`, `Latency::BYTES` long -
    /// of the sound playing now, else of the last one. Answered by the
    /// driver; the audio service passes it on. (Drivers from before it:
    /// BAD_REQUEST.) Said by the `soundlag` command.
    pub const LATENCY: u8 = 12;
    /// Is there a device to play on now (K240, k240-switch-1)? Asked by
    /// the audio service, about once a second, of a card whose device
    /// comes and goes: a USB speaker's `usbaudio`, a Bluetooth headset's
    /// "bluetooth.audio". Reply payload: one byte, 1 if there is, 0 if
    /// not. A driver from before it answers BAD_REQUEST, which the
    /// service takes as "there" - its START then says if it is not.
    pub const PRESENT: u8 = 13;
    /// The audio service's cards (K240, k240-switch-1; the service's
    /// alone, a driver answers BAD_REQUEST): reply payload a `Cards` -
    /// every card it was given, whether each is there, which one the
    /// sound goes to, and the choice (`CHOOSE`).
    pub const CARDS: u8 = 14;
    /// The card the sound goes to (K240, k240-switch-1; the service's
    /// alone): `[CHOOSE, follow, NAME...]` - NAME a card's name
    /// (`card_name_ok`), or none for automatic (the first card there,
    /// in the order init gave them: the built-in ones first). `follow`
    /// 1: a card plugged in later takes the sound over; 0, it does not
    /// unless it is the one chosen. What is playing moves to the card at
    /// once, with a gap of a few milliseconds; a chosen card that is not
    /// there is still chosen, and takes the sound once it comes. The
    /// choice is kept by `volumed` from settingsd's `audio.output`
    /// (`KEPT_OUTPUT`), not by the service.
    pub const CHOOSE: u8 = 15;
    /// The audio service's (audio-k239-k242-1, K239): `[PACE, ms]` -
    /// this session's queue held to `ms` (1 to 255; 0 is the default,
    /// `QUEUE_MOST` of the service, 400 ms). Its SAMPLES is then
    /// answered only once the queue is under `ms`: when the service
    /// has taken the sound out to mix it - at the card's pace. A
    /// program that wants its sound heard soon (a game's, a synth's, a
    /// key's click) writes a little, waits for the answer and writes
    /// the next: the answer is its cue, as a frame callback is a
    /// window's. Too short a queue for the program's own wake is
    /// silence where it was late. A driver answers BAD_REQUEST.
    pub const PACE: u8 = 16;
    /// The audio service's (audio-k239-k242-1, K239): reply payload a
    /// u32 LE - how many of the service's frames (48 kHz) are ahead of
    /// the next one this session sends: its queue, the block the card
    /// has not yet taken, and what of the card's ring was ahead of where
    /// the controller said it was reading at the service's last answer,
    /// less the time since. A sample sent now is heard about that long
    /// from now - and the controller's FIFO and the codec after it: a
    /// few samples on a PC, QEMU's own buffer under QEMU, the same for
    /// every sample of a stream. `snd_pcm_delay`'s answer. A driver
    /// answers BAD_REQUEST.
    pub const DELAY: u8 = 17;
    /// The audio service's (audio-k239-k242-1, for vplay's clock - TheJat-WSL's
    /// mail 464): reply payload a `Position` - how many of this
    /// session's frames, at its own START rate, have been played at the
    /// card since its START, and the gaps it heard. Reckoned from the
    /// card's own position (HD Audio's DMA position, the USB speaker's
    /// packets, virtio-sound's buffers given back - what each driver's
    /// SAMPLES answer says is still ahead of the card), the time since
    /// that answer added: so as exact as the card's reporting, to the
    /// block of the service in flight. It stands still while the card
    /// plays the session's silence (its queue ran dry, or the card's
    /// did), so the frames it says are heard ones; it never goes back.
    /// A driver answers BAD_REQUEST.
    pub const POSITION: u8 = 18;

    /// Speaker positions (audio-k239-k242-1, K242's surround): START's
    /// layout bits - WAVE_FORMAT_EXTENSIBLE's `dwChannelMask` (Microsoft's
    /// SPEAKER_FRONT_LEFT and the rest), the same numbers as
    /// `hda::mix::speaker`.
    pub const SPEAKER_FL: u32 = 0x1;
    pub const SPEAKER_FR: u32 = 0x2;
    pub const SPEAKER_FC: u32 = 0x4;
    pub const SPEAKER_LFE: u32 = 0x8;
    pub const SPEAKER_BL: u32 = 0x10;
    pub const SPEAKER_BR: u32 = 0x20;
    pub const SPEAKER_FLC: u32 = 0x40;
    pub const SPEAKER_FRC: u32 = 0x80;
    pub const SPEAKER_BC: u32 = 0x100;
    pub const SPEAKER_SL: u32 = 0x200;
    pub const SPEAKER_SR: u32 = 0x400;
    /// Every position START takes: the eleven above.
    pub const SPEAKERS_KNOWN: u32 = 0x7FF;
    /// 5.1 and 7.1, as WAVE and FLAC order them.
    pub const LAYOUT_51: u32 = SPEAKER_FL | SPEAKER_FR | SPEAKER_FC | SPEAKER_LFE | SPEAKER_BL | SPEAKER_BR;
    pub const LAYOUT_71: u32 = LAYOUT_51 | SPEAKER_SL | SPEAKER_SR;

    /// The layout a START of `channels` without one means: the WAVE and
    /// FLAC orders (mono is FC; 2 FL FR; 3 FL FR FC; 4 FL FR BL BR; 5
    /// FL FR FC BL BR; 6 5.1; 7 FL FR FC LFE BC SL SR; 8 7.1). None
    /// outside 1 to 8.
    pub const fn default_layout(channels: u8) -> Option<u32> {
        Some(match channels {
            1 => SPEAKER_FC,
            2 => SPEAKER_FL | SPEAKER_FR,
            3 => SPEAKER_FL | SPEAKER_FR | SPEAKER_FC,
            4 => SPEAKER_FL | SPEAKER_FR | SPEAKER_BL | SPEAKER_BR,
            5 => SPEAKER_FL | SPEAKER_FR | SPEAKER_FC | SPEAKER_BL | SPEAKER_BR,
            6 => LAYOUT_51,
            7 => SPEAKER_FL | SPEAKER_FR | SPEAKER_FC | SPEAKER_LFE | SPEAKER_BC | SPEAKER_SL | SPEAKER_SR,
            8 => LAYOUT_71,
            _ => return None,
        })
    }

    /// Whether `mask` is a layout for `channels` START takes: 0 (the
    /// default), or known positions, one bit a channel, 1 to 8.
    pub const fn layout_ok(channels: u8, mask: u32) -> bool {
        channels >= 1 && channels <= 8 && (mask == 0 || (mask & !SPEAKERS_KNOWN == 0 && mask.count_ones() == channels as u32))
    }

    /// What init sends on the audio service's cards channel (K240,
    /// k240-switch-1), one message a card: `[kind, NAME...]` and one
    /// handle, the card's requests (abi::audio, a driver's). `kind`
    /// CARD_BUILT_IN (a PCI or memory-mapped card: there while the
    /// machine is) or CARD_REMOVABLE (asked PRESENT).
    pub const CARD_BUILT_IN: u8 = 0;
    pub const CARD_REMOVABLE: u8 = 1;

    /// A card's flags in a `Cards`: there now; the sound goes to it;
    /// it can come and go.
    pub const CARD_PRESENT: u8 = 1;
    pub const CARD_PLAYING: u8 = 2;
    pub const CARD_IS_REMOVABLE: u8 = 4;
    /// The longest card name, and the most cards a `Cards` holds.
    pub const CARD_NAME_MAX: usize = 24;
    pub const CARDS_MAX: usize = 8;

    /// A card's name as the service, the setting and `sound` take it:
    /// 1 to CARD_NAME_MAX bytes of a-z, 0-9, '.', '-' and '_', and not
    /// "auto" (the setting's word for no choice).
    pub fn card_name_ok(name: &[u8]) -> bool {
        (1..=CARD_NAME_MAX).contains(&name.len())
            && name != b"auto"
            && name.iter().all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'_'))
    }

    /// CARDS's answer, read: `[follow, n, CHOSEN (n bytes)]` and then a
    /// card at a time `[flags, n, NAME (n bytes)]` - at most CARDS_MAX,
    /// to the end of the payload. CHOSEN empty: automatic.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Cards<'a> {
        pub follow: bool,
        pub chosen: &'a str,
        entries: &'a [u8],
    }

    impl<'a> Cards<'a> {
        /// Read untrusted (the service is another program): the flag 0
        /// or 1, CHOSEN empty or a card name, every card a card name
        /// with only the three flags, at most one playing, at most
        /// CARDS_MAX, and nothing left over.
        pub fn decode(bytes: &'a [u8]) -> Option<Cards<'a>> {
            let (&follow, rest) = bytes.split_first()?;
            let (&n, rest) = rest.split_first()?;
            if follow > 1 || rest.len() < usize::from(n) {
                return None;
            }
            let (chosen, entries) = rest.split_at(usize::from(n));
            if !chosen.is_empty() && !card_name_ok(chosen) {
                return None;
            }
            let cards = Cards { follow: follow == 1, chosen: core::str::from_utf8(chosen).ok()?, entries };
            let (mut count, mut playing, mut at) = (0, 0, 0);
            while at < entries.len() {
                let (flags, name, next) = Cards::entry(entries, at)?;
                if flags & !(CARD_PRESENT | CARD_PLAYING | CARD_IS_REMOVABLE) != 0 || !card_name_ok(name.as_bytes()) {
                    return None;
                }
                count += 1;
                playing += usize::from(flags & CARD_PLAYING != 0);
                at = next;
            }
            (count <= CARDS_MAX && playing <= 1).then_some(cards)
        }

        /// The card at `at`: its flags, its name, and where the next is.
        fn entry(entries: &'a [u8], at: usize) -> Option<(u8, &'a str, usize)> {
            let flags = *entries.get(at)?;
            let n = usize::from(*entries.get(at + 1)?);
            let name = entries.get(at + 2..at + 2 + n)?;
            Some((flags, core::str::from_utf8(name).ok()?, at + 2 + n))
        }

        /// The cards, in the service's order: (flags, name).
        pub fn iter(&self) -> impl Iterator<Item = (u8, &'a str)> + 'a {
            let entries = self.entries;
            let mut at = 0;
            core::iter::from_fn(move || {
                let (flags, name, next) = Cards::entry(entries, at)?;
                at = next;
                Some((flags, name))
            })
        }

        /// Writes the start of an answer (`follow`, `chosen`) into
        /// `out`; its length, or None if it does not fit or `chosen` is
        /// not empty nor a name.
        pub fn encode_head(follow: bool, chosen: &str, out: &mut [u8]) -> Option<usize> {
            if !chosen.is_empty() && !card_name_ok(chosen.as_bytes()) {
                return None;
            }
            let length = 2 + chosen.len();
            let out = out.get_mut(..length)?;
            out[0] = u8::from(follow);
            out[1] = chosen.len() as u8;
            out[2..].copy_from_slice(chosen.as_bytes());
            Some(length)
        }

        /// Writes one card into `out`; its length, or None.
        pub fn encode_card(flags: u8, name: &str, out: &mut [u8]) -> Option<usize> {
            if !card_name_ok(name.as_bytes()) {
                return None;
            }
            let length = 2 + name.len();
            let out = out.get_mut(..length)?;
            out[0] = flags;
            out[1] = name.len() as u8;
            out[2..].copy_from_slice(name.as_bytes());
            Some(length)
        }
    }

    /// The setting the card the sound goes to is kept in (K240,
    /// k240-switch-1): settingsd's `audio.output` - `auto` or a card's
    /// name, and ` follow` after it if a card plugged in later takes the
    /// sound over. Written by `sound`, read and watched by `volumed`,
    /// which puts it on the audio service (CHOOSE).
    pub const KEPT_OUTPUT: &str = "audio.output";

    /// `audio.output`'s value read: `(card, follow)`, the card None for
    /// `auto`. Read untrusted, as `parse_kept_volume`: a name
    /// (`card_name_ok`) or `auto`, alone or with ` follow` after one
    /// space, nothing else.
    pub fn parse_kept_output(text: &str) -> Option<(Option<&str>, bool)> {
        let (card, follow) = match text.split_once(' ') {
            Some((card, "follow")) => (card, true),
            Some(_) => return None,
            None => (text, false),
        };
        match card {
            "auto" => Some((None, follow)),
            _ if card_name_ok(card.as_bytes()) => Some((Some(card), follow)),
            _ => None,
        }
    }

    /// The value written for `(card, follow)`: `parse_kept_output` reads
    /// it back. None if the card is not a name.
    pub fn kept_output<'a>(card: Option<&str>, follow: bool, out: &'a mut [u8; CARD_NAME_MAX + 7]) -> Option<&'a str> {
        let card = card.unwrap_or("auto");
        if card != "auto" && !card_name_ok(card.as_bytes()) {
            return None;
        }
        let mut n = card.len();
        out[..n].copy_from_slice(card.as_bytes());
        if follow {
            out[n..n + 7].copy_from_slice(b" follow");
            n += 7;
        }
        core::str::from_utf8(&out[..n]).ok()
    }

    #[cfg(test)]
    mod cards_tests {
        use super::*;

        fn answer(follow: bool, chosen: &str, cards: &[(u8, &str)], out: &mut [u8; 512]) -> usize {
            let mut n = Cards::encode_head(follow, chosen, out).unwrap();
            for &(flags, name) in cards {
                n += Cards::encode_card(flags, name, &mut out[n..]).unwrap();
            }
            n
        }

        #[test]
        fn cards_are_read_back_as_written() {
            let mut out = [0u8; 512];
            let list = [(CARD_PRESENT | CARD_PLAYING, "hda"), (CARD_IS_REMOVABLE, "usbaudio"), (CARD_PRESENT | CARD_IS_REMOVABLE, "bluetooth.audio")];
            let n = answer(true, "usbaudio", &list, &mut out);
            let cards = Cards::decode(&out[..n]).unwrap();
            assert!(cards.follow);
            assert_eq!(cards.chosen, "usbaudio");
            assert!(cards.iter().eq(list.iter().copied()));
            assert_eq!(&out[..6], &[1, 8, b'u', b's', b'b', b'a']);
            let n = answer(false, "", &[], &mut out);
            let none = Cards::decode(&out[..n]).unwrap();
            assert_eq!((none.follow, none.chosen, none.iter().count()), (false, "", 0));
        }

        #[test]
        fn what_is_not_cards_is_refused() {
            let mut out = [0u8; 512];
            let n = answer(false, "hda", &[(CARD_PRESENT | CARD_PLAYING, "hda"), (CARD_PRESENT, "usbaudio")], &mut out);
            let good = &out[..n];
            assert!(Cards::decode(good).is_some());
            assert_eq!(Cards::decode(&[]), None, "empty");
            assert_eq!(Cards::decode(&good[..1]), None, "no chosen length");
            assert_eq!(Cards::decode(&good[..n - 1]), None, "a name cut short");
            let mut bad = good.to_vec();
            bad[0] = 2;
            assert_eq!(Cards::decode(&bad), None, "follow is 0 or 1");
            let mut bad = good.to_vec();
            bad[5] = 0x10;
            assert_eq!(Cards::decode(&bad), None, "an unknown flag");
            let mut bad = good.to_vec();
            bad[5] |= CARD_PLAYING;
            bad[10] |= CARD_PLAYING;
            assert_eq!(Cards::decode(&bad), None, "two playing");
            let mut bad = good.to_vec();
            bad[2] = b'H';
            assert_eq!(Cards::decode(&bad), None, "a chosen that is not a name");
            let mut bad = good.to_vec();
            bad[7] = b' ';
            assert_eq!(Cards::decode(&bad), None, "a card that is not a name");
            let nine: [(u8, &str); 9] = [(0, "a"), (0, "b"), (0, "c"), (0, "d"), (0, "e"), (0, "f"), (0, "g"), (0, "h"), (0, "i")];
            let n = answer(false, "", &nine, &mut out);
            assert_eq!(Cards::decode(&out[..n]), None, "more than CARDS_MAX");
            let n = answer(false, "", &nine[..8], &mut out);
            assert!(Cards::decode(&out[..n]).is_some(), "CARDS_MAX");
            assert_eq!(Cards::encode_head(false, "auto", &mut out), None);
            assert_eq!(Cards::encode_card(0, "", &mut out), None);
            assert_eq!(Cards::encode_card(0, "hda", &mut out[..4]), None, "no room");
        }

        #[test]
        fn card_names() {
            for good in ["hda", "usbaudio", "bluetooth.audio", "virtio-sound", "a", "x_1", "abcdefghijklmnopqrstuvwx"] {
                assert!(card_name_ok(good.as_bytes()), "{good}");
            }
            for bad in ["", "auto", "HDA", "usb audio", "a/b", "abcdefghijklmnopqrstuvwxy", "é"] {
                assert!(!card_name_ok(bad.as_bytes()), "{bad}");
            }
        }

        #[test]
        fn a_kept_output_is_read_back_as_written() {
            let mut out = [0u8; CARD_NAME_MAX + 7];
            for card in [None, Some("hda"), Some("bluetooth.audio"), Some("abcdefghijklmnopqrstuvwx")] {
                for follow in [false, true] {
                    let text = kept_output(card, follow, &mut out).unwrap();
                    assert_eq!(parse_kept_output(text), Some((card, follow)), "{text}");
                }
            }
            assert_eq!(kept_output(None, true, &mut out), Some("auto follow"));
            assert_eq!(kept_output(Some("usbaudio"), false, &mut out), Some("usbaudio"));
            assert_eq!(kept_output(Some("Bad"), false, &mut out), None);
        }

        #[test]
        fn anything_else_is_not_an_output() {
            for text in ["", " ", "auto ", " auto", "hda  follow", "hda Follow", "hda follow x", "HDA", "a b", "auto auto"] {
                assert_eq!(parse_kept_output(text), None, "{text:?}");
            }
            assert_eq!(parse_kept_output("auto"), Some((None, false)));
            assert_eq!(parse_kept_output("hda follow"), Some((Some("hda"), true)));
        }
    }
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Latency {
        /// A sound is playing now: the numbers are of it; else of the
        /// last one (all zero if there was none).
        pub playing: bool,
        /// How far ahead of the card the driver keeps the sound now.
        pub lead: u32,
        /// The longest that lead was in the sound (it grows after an
        /// underrun, and steps back after steady playing).
        pub lead_most: u32,
        /// Underruns in the sound: the card caught up with what was fed.
        pub underruns: u32,
        /// How far ahead of the card the sound was as each piece of it
        /// was taken: the least, the most and the average, and of how
        /// many pieces (`ahead_count`, 0: none measured).
        pub ahead_least: u32,
        pub ahead_most: u32,
        pub ahead_average: u32,
        pub ahead_count: u32,
    }

    /// POSITION's answer (audio-k239-k242-1).
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Position {
        /// The session's frames played at the card since its START, in
        /// its own rate's frames (the service's 48 kHz ones scaled: its
        /// resampler keeps the two in step, frame 0 to frame 0).
        pub played: u64,
        /// The times its queue ran dry while it played: the program
        /// fell behind, and the card played silence for it.
        pub gaps: u32,
        /// The card's underruns since the session's START: the driver
        /// fell behind the card (each a gap of a few milliseconds for
        /// every session). Drivers from before it do not say: 0.
        pub card_underruns: u32,
    }

    impl Position {
        pub const BYTES: usize = 16;

        pub fn encode(&self) -> [u8; Position::BYTES] {
            let mut out = [0u8; Position::BYTES];
            out[..8].copy_from_slice(&self.played.to_le_bytes());
            out[8..12].copy_from_slice(&self.gaps.to_le_bytes());
            out[12..].copy_from_slice(&self.card_underruns.to_le_bytes());
            out
        }

        /// Exactly `BYTES`, else None.
        pub fn decode(bytes: &[u8]) -> Option<Position> {
            if bytes.len() != Position::BYTES {
                return None;
            }
            let word = |at: usize| u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
            let mut played = [0u8; 8];
            played.copy_from_slice(&bytes[..8]);
            Some(Position { played: u64::from_le_bytes(played), gaps: word(8), card_underruns: word(12) })
        }
    }

    impl Latency {
        pub const BYTES: usize = 29;

        pub fn encode(&self) -> [u8; Latency::BYTES] {
            let mut out = [0u8; Latency::BYTES];
            out[0] = u8::from(self.playing);
            let words = [self.lead, self.lead_most, self.underruns, self.ahead_least, self.ahead_most, self.ahead_average, self.ahead_count];
            for (n, word) in words.iter().enumerate() {
                out[1 + 4 * n..5 + 4 * n].copy_from_slice(&word.to_le_bytes());
            }
            out
        }

        /// Read untrusted (the answer is the driver's): exactly
        /// `BYTES`, the first 0 or 1, the least not past the average nor
        /// the average past the most when any were measured, all zero
        /// when none were, and the lead not past its longest.
        pub fn decode(bytes: &[u8]) -> Option<Latency> {
            if bytes.len() != Latency::BYTES || bytes[0] > 1 {
                return None;
            }
            let word = |n: usize| u32::from_le_bytes([bytes[1 + 4 * n], bytes[2 + 4 * n], bytes[3 + 4 * n], bytes[4 + 4 * n]]);
            let l = Latency {
                playing: bytes[0] == 1,
                lead: word(0),
                lead_most: word(1),
                underruns: word(2),
                ahead_least: word(3),
                ahead_most: word(4),
                ahead_average: word(5),
                ahead_count: word(6),
            };
            let measured = if l.ahead_count == 0 {
                l.ahead_least == 0 && l.ahead_most == 0 && l.ahead_average == 0
            } else {
                l.ahead_least <= l.ahead_average && l.ahead_average <= l.ahead_most
            };
            (measured && l.lead <= l.lead_most).then_some(l)
        }
    }

    #[cfg(test)]
    mod latency_tests {
        use super::Latency;

        fn some() -> Latency {
            Latency { playing: true, lead: 10_000, lead_most: 30_000, underruns: 2, ahead_least: 4_000, ahead_most: 11_000, ahead_average: 8_000, ahead_count: 97 }
        }

        #[test]
        fn a_latency_is_read_back_as_written() {
            for l in [some(), Latency::default(), Latency { playing: false, ..some() }, Latency { lead: u32::MAX, lead_most: u32::MAX, ..some() }] {
                let bytes = l.encode();
                assert_eq!(Latency::decode(&bytes), Some(l));
            }
            let bytes = some().encode();
            assert_eq!(bytes[0], 1);
            assert_eq!(&bytes[1..5], &10_000u32.to_le_bytes());
            assert_eq!(&bytes[25..29], &97u32.to_le_bytes());
        }

        #[test]
        fn what_is_not_a_latency_is_refused() {
            let bytes = some().encode();
            assert_eq!(Latency::decode(&bytes[..28]), None, "short");
            let mut long = [0u8; 30];
            long[..29].copy_from_slice(&bytes);
            assert_eq!(Latency::decode(&long), None, "long");
            let mut flag = bytes;
            flag[0] = 2;
            assert_eq!(Latency::decode(&flag), None, "playing is 0 or 1");
            for bad in [
                Latency { lead: 30_001, ..some() },
                Latency { ahead_least: 8_001, ..some() },
                Latency { ahead_average: 11_001, ..some() },
                Latency { ahead_count: 0, ..some() },
                Latency { ahead_count: 0, ahead_least: 0, ahead_average: 0, ..some() },
            ] {
                assert_eq!(Latency::decode(&bad.encode()), None, "{bad:?}");
            }
            let none = Latency { ahead_count: 0, ahead_least: 0, ahead_average: 0, ahead_most: 0, ..some() };
            assert_eq!(Latency::decode(&none.encode()), Some(none), "nothing measured");
        }
    }

    #[cfg(test)]
    mod position_tests {
        use super::*;

        /// audio-k239-k242-1: POSITION's answer round-trips, little
        /// endian, 16 bytes exactly.
        #[test]
        fn a_position_is_sixteen_bytes() {
            let p = Position { played: 0x0102_0304_0506_0708, gaps: 3, card_underruns: 0xA0B0_C0D0 };
            let bytes = p.encode();
            assert_eq!(&bytes[..8], &0x0102_0304_0506_0708u64.to_le_bytes());
            assert_eq!(&bytes[8..12], &3u32.to_le_bytes());
            assert_eq!(&bytes[12..], &0xA0B0_C0D0u32.to_le_bytes());
            assert_eq!(Position::decode(&bytes), Some(p));
            assert_eq!(Position::decode(&bytes[..15]), None);
            let mut long = [0u8; 17];
            long[..16].copy_from_slice(&bytes);
            assert_eq!(Position::decode(&long), None);
            assert_ne!(POSITION, DELAY);
            assert_ne!(POSITION, PACE);
        }
    }

    #[cfg(test)]
    mod layout_tests {
        use super::*;

        /// audio-k239-k242-1: the default layouts are the WAVE/FLAC
        /// orders, one bit a channel; a layout is taken only with known
        /// bits, one a channel.
        #[test]
        fn layouts_are_wave_channel_masks() {
            for channels in 1..=8u8 {
                let mask = default_layout(channels).unwrap();
                assert_eq!(mask.count_ones(), u32::from(channels));
                assert!(layout_ok(channels, mask) && layout_ok(channels, 0));
            }
            assert_eq!(default_layout(6), Some(0x3F));
            assert_eq!(default_layout(8), Some(0x63F));
            assert_eq!(default_layout(7), Some(0x70F));
            assert_eq!((default_layout(0), default_layout(9)), (None, None));
            assert!(!layout_ok(2, SPEAKER_FL), "one bit for two channels");
            assert!(!layout_ok(2, SPEAKER_FL | SPEAKER_FR | SPEAKER_FC));
            assert!(!layout_ok(1, 0x800), "a top speaker: not known");
            assert!(!layout_ok(0, 0) && !layout_ok(9, 0));
            assert!(layout_ok(2, SPEAKER_SL | SPEAKER_SR));
            assert_ne!(PACE, DELAY);
            assert!(![INFO, START, SAMPLES, DRAIN, STOP, RECORD, TAKE, RECORD_STOP, OPEN, VOLUME, VOLUME_GET, LATENCY, PRESENT, CARDS, CHOOSE].contains(&PACE));
            assert!(![INFO, START, SAMPLES, DRAIN, STOP, RECORD, TAKE, RECORD_STOP, OPEN, VOLUME, VOLUME_GET, LATENCY, PRESENT, CARDS, CHOOSE].contains(&DELAY));
        }
    }

    /// The setting the whole sound's volume is kept in (K237,
    /// volume-kept-1): settingsd's `audio.volume`, `LEVEL` or `LEVEL
    /// muted`. Written by the `volume` command (and the volume keys),
    /// read and watched by `volumed`, which puts it on the mixer.
    pub const KEPT_VOLUME: &str = "audio.volume";

    /// `audio.volume`'s value read: `(level, muted)`, or None if it is
    /// not one. Read untrusted - the file is anyone's who may change
    /// settings: a level of 0 to 100 in digits, alone or with ` muted`
    /// after one space, nothing else.
    pub fn parse_kept_volume(text: &str) -> Option<(u8, bool)> {
        let (level, muted) = match text.split_once(' ') {
            Some((level, "muted")) => (level, true),
            Some(_) => return None,
            None => (text, false),
        };
        if level.is_empty() || level.len() > 3 || !level.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let level: u8 = level.parse().ok()?;
        (level <= 100).then_some((level, muted))
    }

    /// The value written for `(level, muted)`: `parse_kept_volume` reads
    /// it back. At most 10 bytes ("100 muted").
    pub fn kept_volume(level: u8, muted: bool, out: &mut [u8; 10]) -> &str {
        let level = level.min(100);
        let mut n = 0;
        if level >= 100 {
            out[n] = b'1';
            n += 1;
        }
        if level >= 10 {
            out[n] = b'0' + level / 10 % 10;
            n += 1;
        }
        out[n] = b'0' + level % 10;
        n += 1;
        if muted {
            out[n..n + 6].copy_from_slice(b" muted");
            n += 6;
        }
        core::str::from_utf8(&out[..n]).unwrap_or("100")
    }

    #[cfg(test)]
    mod kept_volume_tests {
        use super::{kept_volume, parse_kept_volume};

        #[test]
        fn a_kept_volume_is_read_back_as_written() {
            let mut out = [0; 10];
            for level in 0..=100 {
                for muted in [false, true] {
                    assert_eq!(parse_kept_volume(kept_volume(level, muted, &mut out)), Some((level, muted)));
                }
            }
            assert_eq!(kept_volume(7, false, &mut out), "7");
            assert_eq!(kept_volume(100, true, &mut out), "100 muted");
        }

        #[test]
        fn anything_else_is_not_a_volume() {
            for text in ["", " ", "muted", "101", "1000", "-1", "+5", "70 ", " 70", "70  muted", "70 Muted", "70 mute", "7O", "70 muted x", "0x10"] {
                assert_eq!(parse_kept_volume(text), None, "{text:?}");
            }
            assert_eq!(parse_kept_volume("0"), Some((0, false)));
            assert_eq!(parse_kept_volume("070"), Some((70, false)));
            assert_eq!(parse_kept_volume("100 muted"), Some((100, true)));
        }
    }

    pub const OK: u8 = 0;
    /// A rate or a number of channels the card cannot play.
    pub const UNSUPPORTED: u8 = 1;
    /// Samples, or a DRAIN, with no START before them.
    pub const NOT_STARTED: u8 = 2;
    /// The card did not do what it was told.
    pub const DEVICE: u8 = 3;
    pub const BAD_REQUEST: u8 = 4;
    /// The card has no way in (RECORD, TAKE), or was not recording.
    pub const NO_INPUT: u8 = 5;
    /// OPEN: as many programs play at once as there can be.
    pub const BUSY: u8 = 6;
}

pub mod net {
    pub const INFO: u8 = 1;
    pub const PING: u8 = 2;
    pub const UDP_BIND: u8 = 3;
    /// `[TCP_CONNECT, address (4 bytes), port (2, low byte first)]`
    /// with two handles: where to answer, and one end of a channel -
    /// the connection, if it is made (see "streams" below). The answer
    /// comes when it is made, or cannot be: `[OK, port here (2)]`.
    pub const TCP_CONNECT: u8 = 4;
    /// `[TCP_LISTEN, port (2)]` with two handles: where to answer, and
    /// one end of a channel - the listener. Answer: `[OK, port (2)]`.
    /// On the listener's channel the program says `[LISTENER_ACCEPT]`
    /// for each connection it is ready to take, and each connection
    /// made to the port arrives as a message: who it is with
    /// (`[address, port]`) and a handle - one end of the connection's
    /// own channel. Closing the listener's channel ends the listening.
    pub const TCP_LISTEN: u8 = 5;
    /// On a listener's channel, from the program: "one more".
    pub const LISTENER_ACCEPT: u8 = 1;
    /// `[FILTER_SET, rules...]` (K56), each rule FilterRule::SIZE bytes:
    /// the packet filter's rules from now on, in place of the old. Only
    /// on "net.admin"'s channel. Answer: `[OK]`, NOT_ALLOWED, or
    /// NO_ROOM (more than FILTER_RULES_MAX).
    pub const FILTER_SET: u8 = 6;
    /// `[FILTER_GET]`: the rules. Answer: `[OK, rules...]`.
    pub const FILTER_GET: u8 = 7;
    /// `[TIME_SYNC, address (4), port (2)]` (K156), on "net.admin"'s
    /// channel: the service asks the time server there (SNTP) and sets
    /// the clock. Answer, when it has: `[OK, the time now (8: ns since
    /// 1970), how far the clock moved (8: i64 ns), the server's stratum
    /// (1)]`; or TIMED_OUT (no answer in two tries), NOT_ALLOWED (not
    /// net.admin's channel, or the service was not given the clock),
    /// NO_ROOM (another is being asked), IN_USE (a program has NTP's
    /// port, 123, which the question goes from).
    pub const TIME_SYNC: u8 = 8;
    /// `[LOSS_SET, percent]`, net.admin's (K35's test): that many frames
    /// in a hundred dropped on purpose from now on, each way; at most
    /// LOSS_MAX. Answer: `[OK]`.
    pub const LOSS_SET: u8 = 9;
    pub const LOSS_MAX: u8 = 50;
    pub const TIME_SYNC_REPLY: usize = 1 + 8 + 8 + 1;
    pub const FILTER_RULES_MAX: usize = 16;
    /// Ports below this are for programs given "net.admin" only (K56):
    /// a program with "net" may bind or listen on those from here up.
    pub const PORTS_FOR_ALL: u16 = 1024;

    /// A rule of the packet filter (K56): packets from `address`/`prefix`
    /// (prefix 0: from anywhere), of `protocol` (0 any, 1 ICMP, 6 TCP,
    /// 17 UDP), to `port` here (0: any) are dropped.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct FilterRule {
        pub address: [u8; 4],
        pub prefix: u8,
        pub protocol: u8,
        pub port: u16,
    }

    impl FilterRule {
        pub const SIZE: usize = 8;

        pub fn to_bytes(&self) -> [u8; FilterRule::SIZE] {
            let [a, b, c, d] = self.address;
            let [low, high] = self.port.to_le_bytes();
            [a, b, c, d, self.prefix, self.protocol, low, high]
        }

        pub fn from_bytes(bytes: &[u8]) -> Option<FilterRule> {
            let bytes: &[u8; FilterRule::SIZE] = bytes.try_into().ok()?;
            (bytes[4] <= 32).then(|| FilterRule {
                address: [bytes[0], bytes[1], bytes[2], bytes[3]],
                prefix: bytes[4],
                protocol: bytes[5],
                port: u16::from_le_bytes([bytes[6], bytes[7]]),
            })
        }
    }

    pub const OK: u8 = 0;
    pub const BAD_REQUEST: u8 = 1;
    /// A ping: no answer came in the time given.
    pub const TIMED_OUT: u8 = 2;
    /// Nobody on the wire has the address (or the gateway's).
    pub const UNREACHABLE: u8 = 3;
    /// Another program has that port.
    pub const IN_USE: u8 = 4;
    /// No more sockets, or pings, at once.
    pub const NO_ROOM: u8 = 5;
    /// More data than a packet carries.
    pub const TOO_BIG: u8 = 6;
    /// The address is nowhere a packet can be sent.
    pub const NO_ROUTE: u8 = 7;
    /// The machine answered: nothing is listening on that port.
    pub const REFUSED: u8 = 8;
    /// The other side cut the connection off, or forgot it.
    pub const RESET: u8 = 9;
    /// Only a program given "net.admin" may do that (K56): a port below
    /// PORTS_FOR_ALL, or the filter's rules.
    pub const NOT_ALLOWED: u8 = 10;
    /// No route is set for that network and prefix (K209).
    pub const NO_SUCH_ROUTE: u8 = 11;
    /// A connection's address at this end is no longer this machine's
    /// (dhcp-renew-1): its lease ended, or was renewed with another
    /// address. C's ECONNABORTED.
    pub const ADDRESS_GONE: u8 = 12;

    pub fn describe(status: u8) -> &'static str {
        match status {
            OK => "ok",
            TIMED_OUT => "no answer",
            UNREACHABLE => "nobody on this network has that address",
            IN_USE => "another program has that port",
            NO_ROOM => "the network service has no room for more",
            TOO_BIG => "more than one packet carries",
            NO_ROUTE => "that address is not on this network, and there is no way out of it",
            REFUSED => "nothing is listening on that port there",
            RESET => "the other side cut the connection off",
            NOT_ALLOWED => "only a program given net.admin may do that (a port below 1024, the filter, or the routes)",
            NO_SUCH_ROUTE => "no route is set for that network",
            ADDRESS_GONE => "this machine's address changed: the connection was on the old one",
            _ => "the network service did not understand",
        }
    }

    /// The first bytes of a socket's message: an address and a port.
    pub const DATAGRAM_HEADER: usize = 6;
    /// The most data in one datagram here: what a message carries.
    /// A frame carries 1472 bytes; more goes in pieces, and is put
    /// together again on arrival (IP fragments, TheTaaJ K34). A datagram
    /// that arrives with more than this is dropped and counted.
    pub const DATAGRAM_MAX: usize = super::MESSAGE_MAX as usize - DATAGRAM_HEADER;

    /// On a socket's channel, to its program (K34): a datagram it sent
    /// could not be delivered - an ICMP error came back. The message is
    /// "from" 255.255.255.255 port 0, which no datagram is (the service
    /// drops packets from there), then the status - REFUSED (nothing
    /// there has the port) or UNREACHABLE - and where the datagram was
    /// going (address, port):
    /// `[255, 255, 255, 255, 0, 0, status, address (4), port (2)]`.
    pub const DATAGRAM_ERROR_FROM: [u8; DATAGRAM_HEADER] = [255, 255, 255, 255, 0, 0];
    pub const DATAGRAM_ERROR_SIZE: usize = DATAGRAM_HEADER + 1 + 6;

    pub fn datagram_error_encode(status: u8, address: [u8; 4], port: u16) -> [u8; DATAGRAM_ERROR_SIZE] {
        let mut message = [0u8; DATAGRAM_ERROR_SIZE];
        message[..DATAGRAM_HEADER].copy_from_slice(&DATAGRAM_ERROR_FROM);
        message[DATAGRAM_HEADER] = status;
        message[DATAGRAM_HEADER + 1..DATAGRAM_HEADER + 5].copy_from_slice(&address);
        message[DATAGRAM_HEADER + 5..].copy_from_slice(&port.to_le_bytes());
        message
    }

    /// A socket's message that is an error, not a datagram: the status,
    /// and where the datagram was going.
    pub fn datagram_error_decode(message: &[u8]) -> Option<(u8, [u8; 4], u16)> {
        if message.len() != DATAGRAM_ERROR_SIZE || message[..DATAGRAM_HEADER] != DATAGRAM_ERROR_FROM {
            return None;
        }
        let at = DATAGRAM_HEADER + 1;
        Some((message[DATAGRAM_HEADER], [message[at], message[at + 1], message[at + 2], message[at + 3]], u16::from_le_bytes([message[at + 4], message[at + 5]])))
    }

    /// Writes a socket's message into `out`; its length. None if the
    /// data is more than DATAGRAM_MAX or `out` too small.
    pub fn datagram_encode(out: &mut [u8], address: [u8; 4], port: u16, data: &[u8]) -> Option<usize> {
        let length = DATAGRAM_HEADER + data.len();
        if data.len() > DATAGRAM_MAX || out.len() < length {
            return None;
        }
        out[..4].copy_from_slice(&address);
        out[4..6].copy_from_slice(&port.to_le_bytes());
        out[6..length].copy_from_slice(data);
        Some(length)
    }

    /// A socket's message: the address, the port, the data.
    pub fn datagram_decode(message: &[u8]) -> Option<([u8; 4], u16, &[u8])> {
        let (header, data) = message.split_at_checked(DATAGRAM_HEADER)?;
        Some(([header[0], header[1], header[2], header[3]], u16::from_le_bytes([header[4], header[5]]), data))
    }

    // Streams: what travels on a TCP connection's channel, in both
    // directions. The first byte of each message says what it is.

    /// `[STREAM_DATA, bytes...]`: the next bytes of the stream. From a
    /// program: to be sent. To a program: what arrived.
    pub const STREAM_DATA: u8 = 1;
    /// `[STREAM_END]`: no more will come this way. From a program: it
    /// has no more to send (the other direction stays open). To a
    /// program: the other side has no more to send.
    pub const STREAM_END: u8 = 2;
    /// `[STREAM_FAILED, status]`, to a program only, and the last
    /// message there will be: the connection ended, and not by both
    /// sides saying so.
    pub const STREAM_FAILED: u8 = 3;
    /// The most bytes in one STREAM_DATA message.
    pub const STREAM_DATA_MAX: usize = super::MESSAGE_MAX as usize - 1;

    // A stream's rings (K210): the bytes both ways through memory the
    // service and the program map, instead of messages - the `ring`
    // crate's records, with only a doorbell on the channel when the
    // other side has said it waits.
    //
    // The service makes the memory, and sends it before anything else
    // on the channel - before the answer to TCP_CONNECT, before handing
    // an accepted connection's channel to its listener. Until the
    // program answers, nothing arrives for it; afterwards, if it took
    // the rings, every byte both ways and the end of each way go through
    // them, and the channel carries only the doorbells, STREAM_FAILED,
    // the grown rings, and its closing.
    //
    // Grown rings (net-fast-2): a connection whose program answered
    // the rings with 2, and that has moved
    // STREAM_GROW_AFTER bytes through its first rings is given bigger
    // ones, as Linux grows a busy connection's buffers (its receive
    // buffer's auto-tuning) - a connection that moves little keeps the
    // small ones. The service sends `[STREAM_RINGS]` again, with memory
    // of STREAM_GROWN_MEMORY bytes, zeroed; then writes a record tagged
    // STREAM_RECORD_MOVED, with no bytes, as the last in the ring of
    // what arrived, and writes what arrives next in the grown one. The
    // program, reading MOVED, takes the grown rings (from the message
    // before it, which is on the channel already), writes MOVED as the
    // last record in the ring of what is to be sent, and writes on in
    // the grown one; the service reads the old ring to its MOVED, then
    // the grown. No answer: the program's MOVED says it. Each side
    // checks the other: a MOVED without grown rings sent, a second
    // grown memory, memory too small - the connection cut off.

    /// `[STREAM_RINGS]` with one handle, to a program, first on the
    /// channel: memory of STREAM_RING_MEMORY bytes, zeroed. `[STREAM_
    /// RINGS, taken]` from the program, its first message: 1, it mapped
    /// them and uses them; 2, the same, and it follows grown rings
    /// (net-fast-2: only such a program is given them - one built
    /// before them would read on in the first ring for ever); 0,
    /// messages (STREAM_DATA, STREAM_END) instead.
    pub const STREAM_RINGS: u8 = 4;
    /// `[STREAM_READY]`, both ways: records in the ring the receiver
    /// reads, sent only when it said it sleeps.
    pub const STREAM_READY: u8 = 5;
    /// `[STREAM_ROOM]`, both ways: room in the ring the receiver writes,
    /// sent only when it said it waits for some.
    pub const STREAM_ROOM: u8 = 6;
    /// Each ring's data, a power of two.
    pub const STREAM_RING_CAPACITY: usize = 128 * 1024;
    /// A ring's positions and flags, before its data (`ring::HEADER`).
    pub const STREAM_RING_HEADER: usize = 192;
    /// Where the ring of what arrived is: the service writes it.
    pub const STREAM_RING_IN: usize = 0;
    /// Where the ring of what is to be sent is: the program writes it.
    pub const STREAM_RING_OUT: usize = STREAM_RING_IN + STREAM_RING_HEADER + STREAM_RING_CAPACITY;
    pub const STREAM_RING_MEMORY: usize = STREAM_RING_OUT + STREAM_RING_HEADER + STREAM_RING_CAPACITY;
    /// Bytes through a connection's first rings, both ways together,
    /// after which the service grows them (net-fast-2).
    pub const STREAM_GROW_AFTER: u64 = 1024 * 1024;
    /// The grown rings' data: what arrived, and what is to be sent,
    /// powers of two. Measured on a tap with offloads (net-fast-2's
    /// journal): TCP in 1.9 GB/s with 128 KiB, 2.4 with 256, 3.4 with
    /// 512 - the ring must hold what arrives while the program is being
    /// woken; TCP out 2.0 GB/s with 256 KiB, 2.5 with 512.
    pub const STREAM_GROWN_IN_CAPACITY: usize = 512 * 1024;
    pub const STREAM_GROWN_OUT_CAPACITY: usize = 512 * 1024;
    /// The grown rings' places in their memory, as the first ones'.
    pub const STREAM_GROWN_IN: usize = 0;
    pub const STREAM_GROWN_OUT: usize = STREAM_GROWN_IN + STREAM_RING_HEADER + STREAM_GROWN_IN_CAPACITY;
    pub const STREAM_GROWN_MEMORY: usize = STREAM_GROWN_OUT + STREAM_RING_HEADER + STREAM_GROWN_OUT_CAPACITY;
    /// A record's tag: the next bytes of the stream, at most
    /// STREAM_RECORD_MAX of them.
    pub const STREAM_RECORD_DATA: u32 = 0;
    /// A record's tag, with no bytes: no more will come this way.
    pub const STREAM_RECORD_END: u32 = 1;
    /// A record's tag, with no bytes: the last in this ring; what
    /// follows is in the grown rings (net-fast-2, above).
    pub const STREAM_RECORD_MOVED: u32 = 2;
    pub const STREAM_RECORD_MAX: usize = 32 * 1024;

    /// How long a program should be prepared to wait for the answer to
    /// TCP_CONNECT, in ticks: the SYN is sent five times over 31
    /// seconds before the service gives up.
    pub const CONNECT_WAIT: u64 = 3500;

    pub fn connect_encode(to: [u8; 4], port: u16) -> [u8; 7] {
        let [low, high] = port.to_le_bytes();
        [TCP_CONNECT, to[0], to[1], to[2], to[3], low, high]
    }

    /// None if `request` is not a TCP_CONNECT, or names port 0.
    pub fn connect_decode(request: &[u8]) -> Option<([u8; 4], u16)> {
        match *request {
            [TCP_CONNECT, a, b, c, d, low, high] if (low, high) != (0, 0) => Some(([a, b, c, d], u16::from_le_bytes([low, high]))),
            _ => None,
        }
    }

    // IPv6 (K36). An address is its sixteen bytes in order. A socket,
    // a connection or a listener asked for by these requests speaks
    // IPv6's addresses, and IPv4's too, as "::ffff:a.b.c.d" (bytes 10
    // and 11 0xFF, the IPv4 address in the last four): one program can
    // talk to machines of either kind.

    /// `[PING6, to (16), sequence (2), length (2), wait (4)]`: as PING.
    /// Answer: `[OK, from (16), hop limit]`.
    pub const PING6: u8 = 10;
    /// `[UDP_BIND6, port (2)]`: as UDP_BIND; the socket's messages are
    /// `datagram6_encode`'s.
    pub const UDP_BIND6: u8 = 11;
    /// `[TCP_CONNECT6, address (16), port (2)]`: as TCP_CONNECT.
    pub const TCP_CONNECT6: u8 = 12;
    /// `[TCP_LISTEN6, port (2)]`: as TCP_LISTEN; connections arrive on
    /// the listener's channel as `[address (16), port (2)]` and a handle.
    pub const TCP_LISTEN6: u8 = 13;
    /// `[INFO6]`: IPv6's side of INFO. Answer: `[OK, router (16), name
    /// server (16), then each address: address (16), prefix (1), state
    /// (1: ADDRESS_*)]`; a router or name server of all zeros is none.
    pub const INFO6: u8 = 14;
    /// `[RESTART]`, net.admin's (K59's test): the service answers
    /// `[OK]` and ends, and init starts it again - as if it had crashed.
    /// Its sockets and listeners are taken back by the new one; its
    /// connections end, each program told the network went away.
    pub const RESTART: u8 = 15;
    /// `[CRASH]`, net.admin's (K148's test): the service dies serving
    /// it, unanswered; after the second time it answers `[BAD_REQUEST]`.
    pub const CRASH: u8 = 23;
    /// `[HOSTS, name...]` (hosts-1): the addresses `/etc/hosts` gives
    /// the name (at most HOSTS_NAME_MAX bytes), as the service reads it -
    /// for programs given the network and not the files. Answer: `[OK,
    /// then each address: 16 bytes]`, an IPv4 one as ::ffff:a.b.c.d; none
    /// if the file does not name it, or there is no file. `localhost`
    /// with no line of its own is the program's to know.
    pub const HOSTS: u8 = 16;
    pub const HOSTS_NAME_MAX: usize = 255;
    pub const HOSTS_ADDRESSES_MAX: usize = 16;
    /// `[HOSTS_NAME, address (16)]` (dns6-1): the name `/etc/hosts`
    /// gives the address (an IPv4 one as ::ffff:a.b.c.d) - the first name
    /// on the first line with it - as the service reads the file. Answer:
    /// `[OK, name...]`; no name if no line has it. A reverse lookup asks
    /// this first, then a name server (PTR).
    pub const HOSTS_NAME: u8 = 17;
    /// `[INTERFACES]` (K209): each interface. Answer: `[OK, then each
    /// interface: Interface::SIZE bytes]`, in the stack's order (the
    /// first card first).
    pub const INTERFACES: u8 = 18;
    /// `[ROUTES]` (K209): the routing table, in the order a lookup
    /// prefers its lines. Answer: `[OK, then each line: Route::SIZE
    /// bytes]`.
    pub const ROUTES: u8 = 19;
    /// `[ROUTE_ADD, network (4), prefix (1), via (4), interface (1)]`,
    /// net.admin's (K209): a route set, in place of one for the same
    /// network and prefix. Answer: `[OK]`, NOT_ALLOWED, BAD_REQUEST (no
    /// such interface, bits past the prefix, a router that is not a
    /// neighbour on that interface's network), or NO_ROOM.
    pub const ROUTE_ADD: u8 = 20;
    /// `[ROUTE_REMOVE, network (4), prefix (1)]`, net.admin's (K209).
    /// Answer: `[OK]`, NOT_ALLOWED or NO_SUCH_ROUTE.
    pub const ROUTE_REMOVE: u8 = 21;
    /// `[GATEWAY_SET, interface (1), gateway (4)]`, net.admin's (K209):
    /// the interface's router, the default by way of it; 0.0.0.0 none.
    /// An admin's choice, kept over each new lease's;
    /// GATEWAY_FROM_DHCP lets it go, for the lease's again. Answer:
    /// `[OK]`, NOT_ALLOWED or BAD_REQUEST.
    pub const GATEWAY_SET: u8 = 22;
    /// GATEWAY_SET's gateway for "the lease's again".
    pub const GATEWAY_FROM_DHCP: [u8; 4] = [255; 4];

    // An interface's address by hand (settings-net-1, the Settings app's
    // Network page and `route address`): the network service's
    // `net::addressing` holds each interface's, and a trial's timer.

    /// `[ADDRESS_SET, interface (1), mode (1: ADDRESSING_*), address (4),
    /// prefix (1), router (4), name server (4), trial (2: seconds, low
    /// byte first)]`, net.admin's: interface `interface`'s IPv4 from now
    /// on - set by hand (ADDRESSING_MANUAL; the router and name server
    /// 0.0.0.0 for none), or DHCP's again (ADDRESSING_DHCP; the rest
    /// ignored, DHCP asked). With `trial` 1 to TRIAL_MAX_SECONDS, what
    /// was there before is put back by the service itself when the
    /// trial ends, unless ADDRESS_CONFIRM keeps it first; 0: for good.
    /// Answer: `[OK]`, NOT_ALLOWED, BAD_REQUEST (no such interface, a
    /// setting no machine can have - `net::addressing::Manual::check` -
    /// a trial too long), or IN_USE (a trial is running on it).
    pub const ADDRESS_SET: u8 = 32;
    /// `[ADDRESS_CONFIRM, interface (1), keep (1)]`, net.admin's: the
    /// trial on the interface kept (1) or undone now (0). Answer:
    /// `[OK]`, NOT_ALLOWED, BAD_REQUEST, or TIMED_OUT - no trial is
    /// running: it ran out and was undone (or there never was one).
    pub const ADDRESS_CONFIRM: u8 = 33;
    /// `[ADDRESSING]`: how each interface has its address. Answer: `[OK,
    /// then each interface: Addressing::SIZE bytes]`, in INTERFACES'
    /// order.
    pub const ADDRESSING: u8 = 34;
    pub const ADDRESSING_DHCP: u8 = 0;
    pub const ADDRESSING_MANUAL: u8 = 1;
    /// What an interface's card is, in ADDRESSING's answer: one found at
    /// start ("nic", "nic.2"), a USB adapter, the Wi-Fi station, the
    /// WireGuard tunnel (wireguard-1's "nic.wg"; CARD_TUNNEL added when
    /// settings-net-1 and wireguard-1 were put together, mak-hand-1: the
    /// tunnel was said as CARD_WIFI).
    pub const CARD_FIXED: u8 = 0;
    pub const CARD_USB: u8 = 1;
    pub const CARD_WIFI: u8 = 2;
    pub const CARD_TUNNEL: u8 = 3;
    /// The longest trial: five minutes (`net::addressing`'s).
    pub const TRIAL_MAX_SECONDS: u16 = 300;
    /// ADDRESS_SET's request, whole.
    pub const ADDRESS_SET_SIZE: usize = 18;

    // Connections with fewer hops (net-fast-4). A connection used to
    // cost the program a request to the service's control thread, which
    // ordered the shard's thread to make it; then the rings, sent on the
    // connection's channel, and the program's answer to them - each a
    // message, and on one CPU a switch. Now, as Linux makes a connect a
    // single call and SO_REUSEPORT gives each listening thread its own
    // queue: the program asks a shard's thread straight (TCP_CONNECTOR),
    // the rings come in the answer, taken for granted as a STREAM_RINGS
    // answered 2 would; an accepted connection's rings come with it, and
    // a listener is asked for several connections at once. A service
    // before these answers BAD_REQUEST to TCP_CONNECTOR, and a program
    // keeps to the requests above; one before them is served as it was.

    /// `[TCP_CONNECT_RINGED, address (4), port (2)]`: as TCP_CONNECT,
    /// answered `[OK, port here (2)]` with one handle - the connection's
    /// rings, memory of STREAM_RING_MEMORY bytes, zeroed, which the
    /// program maps and uses, and follows grown rings from (as having
    /// answered `[STREAM_RINGS, 2]`); nothing is sent for them on the
    /// channel, and no answer to them is waited for. With no handle (no
    /// memory for rings), the stream is in messages, as one that
    /// answered 0.
    pub const TCP_CONNECT_RINGED: u8 = 24;
    /// `[TCP_CONNECT6_RINGED, address (16), port (2)]`: as
    /// TCP_CONNECT_RINGED, to an address of either kind.
    pub const TCP_CONNECT6_RINGED: u8 = 25;
    /// `[TCP_LISTEN_RINGED, port (2)]`: as TCP_LISTEN, but on its
    /// channel the program says `[LISTENER_ACCEPT, count]` for `count`
    /// more connections at once (1 to ACCEPT_AHEAD_MAX; the service
    /// holds at most ACCEPT_AHEAD_MAX asked for), and each comes with two
    /// handles: its channel, then its rings (as TCP_CONNECT_RINGED's
    /// answer) - or one, the channel, in messages.
    pub const TCP_LISTEN_RINGED: u8 = 26;
    /// `[TCP_LISTEN6_RINGED, port (2)]`: as TCP_LISTEN_RINGED, the
    /// connections as TCP_LISTEN6's.
    pub const TCP_LISTEN6_RINGED: u8 = 27;
    /// `[TCP_CONNECTOR]`: answered `[OK]` with one handle - a channel to
    /// one of the service's shards' threads, on which TCP_CONNECT_RINGED
    /// and TCP_CONNECT6_RINGED go straight to it (with the same handles,
    /// answered the same way), the control thread not in between. The
    /// program keeps it for every connection it makes.
    pub const TCP_CONNECTOR: u8 = 28;
    /// The most connections a ringed listener is asked for at once.
    pub const ACCEPT_AHEAD_MAX: u8 = 16;

    /// TCP_CONNECT_RINGED's request, or TCP_CONNECT6_RINGED's for an
    /// address of 16 bytes: the request and its length.
    pub fn connect_ringed_encode(to: &[u8], port: u16) -> Option<([u8; 19], usize)> {
        let mut request = [0u8; 19];
        let [low, high] = port.to_le_bytes();
        let op = match to.len() {
            4 => TCP_CONNECT_RINGED,
            16 => TCP_CONNECT6_RINGED,
            _ => return None,
        };
        request[0] = op;
        request[1..1 + to.len()].copy_from_slice(to);
        request[1 + to.len()..3 + to.len()].copy_from_slice(&[low, high]);
        Some((request, 3 + to.len()))
    }

    /// The address (4 or 16 bytes, in a 16 with its length) and port of
    /// a TCP_CONNECT_RINGED or TCP_CONNECT6_RINGED; None for anything
    /// else, or port 0.
    pub fn connect_ringed_decode(request: &[u8]) -> Option<([u8; 16], usize, u16)> {
        let length = match request.first() {
            Some(&TCP_CONNECT_RINGED) => 4,
            Some(&TCP_CONNECT6_RINGED) => 16,
            _ => return None,
        };
        if request.len() != 3 + length {
            return None;
        }
        let port = u16::from_le_bytes([request[1 + length], request[2 + length]]);
        let mut to = [0u8; 16];
        to[..length].copy_from_slice(&request[1..1 + length]);
        (port != 0).then_some((to, length, port))
    }

    /// The stateful firewall (K305, docs/design/firewall.md; its rules'
    /// and flows' bytes are `net::firewall`'s `Rule::to_bytes` and
    /// `FlowView::to_bytes`). 35-39 are left for the branches in flight.
    ///
    /// `[FIREWALL_SET, policy (1), rules...]`, net.admin's: the rules and
    /// policy from now on, each rule FIREWALL_RULE_SIZE bytes, at most
    /// FIREWALL_RULES_MAX. The policy byte: the listener policy (0
    /// closed, 1 admin, 2 all), bit 7 set to log the policy's drops.
    /// Answer: `[OK]`, NOT_ALLOWED, NO_ROOM (too many rules) or
    /// BAD_REQUEST (a rule that does not check: a limit on a drop, ports
    /// without tcp or udp, bits past a prefix, a range backwards).
    pub const FIREWALL_SET: u8 = 40;
    /// `[FIREWALL_GET]`: the rules in force. Answer: `[OK, policy (1),
    /// count (1), the rules (FIREWALL_RULE_SIZE each), each rule's
    /// count of packets it decided (u64 LE each)]`.
    pub const FIREWALL_GET: u8 = 41;
    /// `[FIREWALL_STATUS]`: the firewall's counts. Answer: `[OK, then
    /// FIREWALL_COUNTS u64 LE]`: flows made in, made out; dropped by the
    /// policy, by a rule, as invalid, by a rule's limit, for want of
    /// room; rejects answered; flows evicted; flows now; of them opening.
    pub const FIREWALL_STATUS: u8 = 42;
    /// `[FIREWALL_FLOWS, from (u32 LE)]`, net.admin's: the flows from
    /// place `from` of the table. Answer: `[OK, next (u32 LE, 0: no more),
    /// the flows (FIREWALL_FLOW_SIZE each)]`, as many as fit; NOT_ALLOWED
    /// on "net" (everyone's connections are not every program's to see).
    pub const FIREWALL_FLOWS: u8 = 43;
    /// `[KEEP_READY]`, net.admin's (net-keep-1): whether the service has
    /// read /etc/network, the interfaces kept across a boot. Answer:
    /// `[OK]`; `[TIMED_OUT]` while it has not (it tries once more then,
    /// briefly); `[UNREACHABLE]` if it gave up (the file service not
    /// answering for two minutes: read again only when the network
    /// service starts again); NOT_ALLOWED on "net". A program keeping
    /// an interface's setting asks first: before the file is read, the
    /// service's view is not yet the file's.
    pub const KEEP_READY: u8 = 44;
    pub const FIREWALL_RULE_SIZE: usize = 56;
    pub const FIREWALL_RULES_MAX: usize = 64;
    pub const FIREWALL_FLOW_SIZE: usize = 56;
    pub const FIREWALL_COUNTS: usize = 11;
    /// How many flows one FIREWALL_FLOWS answer carries at most.
    pub const FIREWALL_FLOWS_AT_ONCE: usize = 256;
    /// `[MDNS_BIND]`, with `[answer, socket]`, on "net.mdns" only
    /// (mdns-1, docs/design/mdns.md): the Multicast DNS socket - UDP
    /// port 5353, the groups 224.0.0.251 and ff02::fb taken on every
    /// interface while it is bound. One at a time (IN_USE); NOT_ALLOWED
    /// on any other channel. Answer: `[OK]`. Its messages, both ways,
    /// are MdnsDatagram (`mdns_datagram_encode`): what came in says the
    /// interface, whether it came to the group, its TTL (or hop limit)
    /// and who sent it; what goes out says the interface and where to,
    /// and goes with TTL 255 (RFC 6762 11) - to the group it names, or
    /// to one machine. (24 to 29 are other branches' - net-fast-4/5; 32 to 34 settings-net-1's; 40 to 43 firewall-1's, 44 net-keep-1's, 35 to 39 left by firewall-1 for branches in flight: a further request takes 45 or above - mak-hand-1.)
    pub const MDNS_BIND: u8 = 30;
    /// MdnsDatagram's header: interface (1), flags (1: MDNS_GROUP),
    /// hops (1), address (16: an IPv4 one as ::ffff:a.b.c.d), port (2).
    pub const MDNS_HEADER: usize = 21;
    /// An MdnsDatagram came to the group (not to this machine alone).
    pub const MDNS_GROUP: u8 = 1;
    /// The longest mDNS message carried (RFC 6762 17: 9000 bytes).
    pub const MDNS_DATA_MAX: usize = 9000;

    /// One Multicast DNS datagram on the socket's channel.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct MdnsDatagram<'a> {
        pub interface: u8,
        pub group: bool,
        pub hops: u8,
        pub address: [u8; 16],
        pub port: u16,
        pub data: &'a [u8],
    }

    pub fn mdns_datagram_encode(out: &mut [u8], datagram: &MdnsDatagram) -> Option<usize> {
        let length = MDNS_HEADER + datagram.data.len();
        if datagram.data.len() > MDNS_DATA_MAX || out.len() < length {
            return None;
        }
        out[0] = datagram.interface;
        out[1] = if datagram.group { MDNS_GROUP } else { 0 };
        out[2] = datagram.hops;
        out[3..19].copy_from_slice(&datagram.address);
        out[19..21].copy_from_slice(&datagram.port.to_le_bytes());
        out[21..length].copy_from_slice(datagram.data);
        Some(length)
    }

    /// None if shorter than its header, longer than MDNS_DATA_MAX, or
    /// with flags this does not know.
    pub fn mdns_datagram_decode(message: &[u8]) -> Option<MdnsDatagram<'_>> {
        let (header, data) = message.split_at_checked(MDNS_HEADER)?;
        if data.len() > MDNS_DATA_MAX || header[1] & !MDNS_GROUP != 0 {
            return None;
        }
        Some(MdnsDatagram { interface: header[0], group: header[1] & MDNS_GROUP != 0, hops: header[2], address: address16(&header[3..]), port: u16::from_le_bytes([header[19], header[20]]), data })
    }
    /// Where a route came from, in ROUTES' answer (K209): an interface's
    /// own network, a lease's router, or an admin's (kept over leases).
    pub const ORIGIN_LINK: u8 = 0;
    pub const ORIGIN_DHCP: u8 = 1;
    pub const ORIGIN_ADMIN: u8 = 2;
    /// A route's kind, in ROUTES' answer.
    pub const ROUTE_DEFAULT: u8 = 0;
    pub const ROUTE_NETWORK: u8 = 1;
    pub const ROUTE_SET: u8 = 2;
    /// The most lines ROUTES answers: the routes set, and a network and
    /// a default for each interface.
    pub const ROUTES_LINES_MAX: usize = 16 + 2 * 4;
    pub const INTERFACES_MAX: usize = 4;

    /// One interface, in INTERFACES' answer (K209).
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Interface {
        pub mac: [u8; 6],
        pub address: [u8; 4],
        pub prefix: u8,
        pub gateway: [u8; 4],
        pub mtu: u16,
        pub up: bool,
        pub frames_in: u64,
        pub frames_out: u64,
    }

    impl Interface {
        pub const SIZE: usize = 34;

        pub fn to_bytes(&self) -> [u8; Self::SIZE] {
            let mut out = [0u8; Self::SIZE];
            out[0..6].copy_from_slice(&self.mac);
            out[6..10].copy_from_slice(&self.address);
            out[10] = self.prefix;
            out[11..15].copy_from_slice(&self.gateway);
            out[15..17].copy_from_slice(&self.mtu.to_le_bytes());
            out[17] = u8::from(self.up);
            out[18..26].copy_from_slice(&self.frames_in.to_le_bytes());
            out[26..34].copy_from_slice(&self.frames_out.to_le_bytes());
            out
        }

        pub fn from_bytes(bytes: &[u8]) -> Option<Interface> {
            if bytes.len() != Self::SIZE || bytes[10] > 32 || bytes[17] > 1 {
                return None;
            }
            let word = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap_or([0; 8]));
            Some(Interface {
                mac: bytes[0..6].try_into().ok()?,
                address: bytes[6..10].try_into().ok()?,
                prefix: bytes[10],
                gateway: bytes[11..15].try_into().ok()?,
                mtu: u16::from_le_bytes([bytes[15], bytes[16]]),
                up: bytes[17] == 1,
                frames_in: word(18),
                frames_out: word(26),
            })
        }
    }

    /// One line of the routing table, in ROUTES' answer (K209).
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Route {
        pub network: [u8; 4],
        pub prefix: u8,
        /// The router; all zeros: straight to the machine.
        pub via: [u8; 4],
        pub interface: u8,
        /// ROUTE_DEFAULT, ROUTE_NETWORK or ROUTE_SET.
        pub kind: u8,
        /// ORIGIN_LINK, ORIGIN_DHCP or ORIGIN_ADMIN.
        pub origin: u8,
    }

    impl Route {
        pub const SIZE: usize = 12;

        pub fn to_bytes(&self) -> [u8; Self::SIZE] {
            let mut out = [0u8; Self::SIZE];
            out[0..4].copy_from_slice(&self.network);
            out[4] = self.prefix;
            out[5..9].copy_from_slice(&self.via);
            out[9] = self.interface;
            out[10] = self.kind;
            out[11] = self.origin;
            out
        }

        pub fn from_bytes(bytes: &[u8]) -> Option<Route> {
            if bytes.len() != Self::SIZE || bytes[4] > 32 || bytes[10] > ROUTE_SET || bytes[11] > ORIGIN_ADMIN {
                return None;
            }
            Some(Route { network: bytes[0..4].try_into().ok()?, prefix: bytes[4], via: bytes[5..9].try_into().ok()?, interface: bytes[9], kind: bytes[10], origin: bytes[11] })
        }
    }
    /// One interface, in ADDRESSING's answer (settings-net-1).
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Addressing {
        /// ADDRESSING_DHCP or ADDRESSING_MANUAL.
        pub mode: u8,
        /// CARD_FIXED, CARD_USB, CARD_WIFI or CARD_TUNNEL.
        pub card: u8,
        /// Seconds left of a trial (ADDRESS_SET), 0 for none.
        pub trial_left: u16,
        /// Its name server: the one set by hand, or its lease's; all
        /// zeros for none.
        pub name_server: [u8; 4],
        /// Its last lease's server and length in seconds (DHCP's only;
        /// all zeros for none).
        pub lease_server: [u8; 4],
        pub lease_seconds: u32,
    }

    impl Addressing {
        pub const SIZE: usize = 16;

        pub fn to_bytes(&self) -> [u8; Self::SIZE] {
            let mut out = [0u8; Self::SIZE];
            out[0] = self.mode;
            out[1] = self.card;
            out[2..4].copy_from_slice(&self.trial_left.to_le_bytes());
            out[4..8].copy_from_slice(&self.name_server);
            out[8..12].copy_from_slice(&self.lease_server);
            out[12..16].copy_from_slice(&self.lease_seconds.to_le_bytes());
            out
        }

        pub fn from_bytes(bytes: &[u8]) -> Option<Addressing> {
            if bytes.len() != Self::SIZE || bytes[0] > ADDRESSING_MANUAL || bytes[1] > CARD_TUNNEL {
                return None;
            }
            Some(Addressing {
                mode: bytes[0],
                card: bytes[1],
                trial_left: u16::from_le_bytes([bytes[2], bytes[3]]),
                name_server: bytes[4..8].try_into().ok()?,
                lease_server: bytes[8..12].try_into().ok()?,
                lease_seconds: u32::from_le_bytes(bytes[12..16].try_into().ok()?),
            })
        }
    }
    /// An address's state, in INFO6's answer.
    pub const ADDRESS_TENTATIVE: u8 = 0;
    pub const ADDRESS_PREFERRED: u8 = 1;
    pub const ADDRESS_DUPLICATE: u8 = 2;
    pub const INFO6_ADDRESS: usize = 18;
    pub const INFO6_ADDRESSES_MAX: usize = 8;
    /// A ping's answer, after the status: who (16) and the hop limit.
    pub const PING6_REPLY_SIZE: usize = 17;
    /// An IPv6 socket's message: the address (16), the port (2), the
    /// data.
    pub const DATAGRAM6_HEADER: usize = 18;
    pub const DATAGRAM6_MAX: usize = super::MESSAGE_MAX as usize - DATAGRAM6_HEADER;
    /// An IPv6 socket's error message: from ffff:...:ffff port 0 - no
    /// machine's address - then the status and where the datagram was
    /// going.
    pub const DATAGRAM6_ERROR_FROM: [u8; DATAGRAM6_HEADER] = [255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 0, 0];
    pub const DATAGRAM6_ERROR_SIZE: usize = DATAGRAM6_HEADER + 1 + 18;

    /// The sixteen bytes an IPv4 address is in an IPv6 socket's message.
    pub fn ipv4_mapped(v4: [u8; 4]) -> [u8; 16] {
        let mut v6 = [0u8; 16];
        v6[10] = 0xFF;
        v6[11] = 0xFF;
        v6[12..].copy_from_slice(&v4);
        v6
    }

    fn address16(bytes: &[u8]) -> [u8; 16] {
        let mut address = [0u8; 16];
        address.copy_from_slice(&bytes[..16]);
        address
    }

    pub fn datagram6_encode(out: &mut [u8], address: [u8; 16], port: u16, data: &[u8]) -> Option<usize> {
        let length = DATAGRAM6_HEADER + data.len();
        if data.len() > DATAGRAM6_MAX || out.len() < length {
            return None;
        }
        out[..16].copy_from_slice(&address);
        out[16..18].copy_from_slice(&port.to_le_bytes());
        out[18..length].copy_from_slice(data);
        Some(length)
    }

    pub fn datagram6_decode(message: &[u8]) -> Option<([u8; 16], u16, &[u8])> {
        let (header, data) = message.split_at_checked(DATAGRAM6_HEADER)?;
        Some((address16(header), u16::from_le_bytes([header[16], header[17]]), data))
    }

    pub fn datagram6_error_encode(status: u8, address: [u8; 16], port: u16) -> [u8; DATAGRAM6_ERROR_SIZE] {
        let mut message = [0u8; DATAGRAM6_ERROR_SIZE];
        message[..DATAGRAM6_HEADER].copy_from_slice(&DATAGRAM6_ERROR_FROM);
        message[DATAGRAM6_HEADER] = status;
        message[DATAGRAM6_HEADER + 1..DATAGRAM6_HEADER + 17].copy_from_slice(&address);
        message[DATAGRAM6_HEADER + 17..].copy_from_slice(&port.to_le_bytes());
        message
    }

    pub fn datagram6_error_decode(message: &[u8]) -> Option<(u8, [u8; 16], u16)> {
        if message.len() != DATAGRAM6_ERROR_SIZE || message[..DATAGRAM6_HEADER] != DATAGRAM6_ERROR_FROM {
            return None;
        }
        let at = DATAGRAM6_HEADER + 1;
        Some((message[DATAGRAM6_HEADER], address16(&message[at..]), u16::from_le_bytes([message[at + 16], message[at + 17]])))
    }

    pub fn connect6_encode(to: [u8; 16], port: u16) -> [u8; 19] {
        let mut request = [0u8; 19];
        request[0] = TCP_CONNECT6;
        request[1..17].copy_from_slice(&to);
        request[17..].copy_from_slice(&port.to_le_bytes());
        request
    }

    /// None if `request` is not a TCP_CONNECT6, or names port 0.
    pub fn connect6_decode(request: &[u8]) -> Option<([u8; 16], u16)> {
        let request: &[u8; 19] = request.try_into().ok()?;
        let port = u16::from_le_bytes([request[17], request[18]]);
        (request[0] == TCP_CONNECT6 && port != 0).then(|| (address16(&request[1..]), port))
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct Ping6 {
        pub to: [u8; 16],
        pub sequence: u16,
        pub length: u16,
        pub wait: u32,
    }

    impl Ping6 {
        pub const SIZE: usize = 1 + 16 + 2 + 2 + 4;

        pub fn to_bytes(&self) -> [u8; Ping6::SIZE] {
            let mut bytes = [0u8; Ping6::SIZE];
            bytes[0] = PING6;
            bytes[1..17].copy_from_slice(&self.to);
            bytes[17..19].copy_from_slice(&self.sequence.to_le_bytes());
            bytes[19..21].copy_from_slice(&self.length.to_le_bytes());
            bytes[21..25].copy_from_slice(&self.wait.to_le_bytes());
            bytes
        }

        /// As Ping::from_bytes.
        pub fn from_bytes(request: &[u8]) -> Option<Ping6> {
            let bytes: &[u8; Ping6::SIZE] = request.try_into().ok()?;
            let ping = Ping6 {
                to: address16(&bytes[1..]),
                sequence: u16::from_le_bytes([bytes[17], bytes[18]]),
                length: u16::from_le_bytes([bytes[19], bytes[20]]),
                wait: u32::from_le_bytes([bytes[21], bytes[22], bytes[23], bytes[24]]),
            };
            (bytes[0] == PING6 && ping.length <= PING_DATA_MAX && (1..=PING_WAIT_MAX).contains(&ping.wait)).then_some(ping)
        }
    }

    /// INFO6's answer, after the status.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct Info6 {
        pub router: [u8; 16],
        pub dns: [u8; 16],
        /// (address, prefix, ADDRESS_* state), `count` of them.
        pub addresses: [([u8; 16], u8, u8); INFO6_ADDRESSES_MAX],
        pub count: usize,
    }

    impl Info6 {
        /// Its bytes into `out`: their length.
        pub fn write(&self, out: &mut [u8]) -> usize {
            out[..16].copy_from_slice(&self.router);
            out[16..32].copy_from_slice(&self.dns);
            let mut at = 32;
            for (address, prefix, state) in &self.addresses[..self.count.min(INFO6_ADDRESSES_MAX)] {
                out[at..at + 16].copy_from_slice(address);
                out[at + 16] = *prefix;
                out[at + 17] = *state;
                at += INFO6_ADDRESS;
            }
            at
        }

        pub fn read(bytes: &[u8]) -> Option<Info6> {
            let (fixed, rest) = bytes.split_at_checked(32)?;
            if rest.len() % INFO6_ADDRESS != 0 || rest.len() / INFO6_ADDRESS > INFO6_ADDRESSES_MAX {
                return None;
            }
            let mut info = Info6 { router: address16(fixed), dns: address16(&fixed[16..]), ..Info6::default() };
            for (n, one) in rest.chunks_exact(INFO6_ADDRESS).enumerate() {
                info.addresses[n] = (address16(one), one[16], one[17]);
            }
            info.count = rest.len() / INFO6_ADDRESS;
            Some(info)
        }
    }

    /// The most data a ping carries, and the longest it waits (ticks).
    pub const PING_DATA_MAX: u16 = 1472;
    pub const PING_WAIT_MAX: u32 = 3000;
    /// A PING's reply payload: who answered (4 bytes) and the "time to
    /// live" its packet arrived with.
    pub const PING_REPLY_SIZE: usize = 5;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct Ping {
        pub to: [u8; 4],
        /// A number of the asker's choosing, sent and expected back.
        pub sequence: u16,
        /// How many bytes of data to send along.
        pub length: u16,
        /// How long to wait for the answer, in ticks.
        pub wait: u32,
    }

    impl Ping {
        pub const SIZE: usize = 1 + 4 + 2 + 2 + 4;

        pub fn to_bytes(&self) -> [u8; Ping::SIZE] {
            let mut bytes = [0u8; Ping::SIZE];
            bytes[0] = PING;
            bytes[1..5].copy_from_slice(&self.to);
            bytes[5..7].copy_from_slice(&self.sequence.to_le_bytes());
            bytes[7..9].copy_from_slice(&self.length.to_le_bytes());
            bytes[9..13].copy_from_slice(&self.wait.to_le_bytes());
            bytes
        }

        /// None if `request` is not a PING, or asks for more than
        /// PING_DATA_MAX bytes or PING_WAIT_MAX ticks, or for no wait.
        pub fn from_bytes(request: &[u8]) -> Option<Ping> {
            let bytes: &[u8; Ping::SIZE] = request.try_into().ok()?;
            let ping = Ping {
                to: [bytes[1], bytes[2], bytes[3], bytes[4]],
                sequence: u16::from_le_bytes([bytes[5], bytes[6]]),
                length: u16::from_le_bytes([bytes[7], bytes[8]]),
                wait: u32::from_le_bytes([bytes[9], bytes[10], bytes[11], bytes[12]]),
            };
            (bytes[0] == PING && ping.length <= PING_DATA_MAX && (1..=PING_WAIT_MAX).contains(&ping.wait)).then_some(ping)
        }
    }

    /// Who this machine is, and what its network stack has counted.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct Info {
        pub mac: [u8; 6],
        pub address: [u8; 4],
        /// How many leading bits of the address name the network.
        pub prefix: u8,
        pub gateway: [u8; 4],
        pub counters: [u64; COUNTERS],
        /// The name server DHCP named (K30); 0.0.0.0 if none.
        pub dns: [u8; 4],
    }

    /// `Info::counters`, in this order.
    pub const COUNTERS: usize = 18;
    pub const FRAMES_IN: usize = 0;
    pub const FRAMES_OUT: usize = 1;
    /// "Who has this address?" answered.
    pub const ARP_ANSWERED: usize = 2;
    /// Pings answered.
    pub const ECHOES_ANSWERED: usize = 3;
    pub const DATAGRAMS_IN: usize = 4;
    /// Malformed, or a wrong checksum.
    pub const BAD: usize = 5;
    pub const NOT_FOR_US: usize = 6;
    /// Fragments, and protocols not spoken.
    pub const UNSUPPORTED: usize = 7;
    /// Not sent: nobody had the address, or too many were waiting.
    pub const UNDELIVERED: usize = 8;
    /// Datagrams for a port no program has.
    pub const NO_SUCH_PORT: usize = 9;
    /// Datagrams a program had no room for, or that were too long for
    /// a message.
    pub const NOT_TAKEN: usize = 10;
    /// TCP segments that arrived whole.
    pub const SEGMENTS_IN: usize = 11;
    /// TCP segments sent a second time.
    pub const SEGMENTS_AGAIN: usize = 12;
    /// TCP segments answered "no such connection here".
    pub const SEGMENTS_REFUSED: usize = 13;
    /// Packets put together from pieces (K34).
    pub const REASSEMBLED: usize = 14;
    /// Packets whose pieces were dropped: never all came, overlapped,
    /// or too long (K34).
    pub const PIECES_DROPPED: usize = 15;
    /// ICMP errors about what was sent from here, believed (K34).
    pub const ICMP_ERRORS: usize = 16;
    /// Packets the filter dropped (K56).
    pub const FILTERED: usize = 17;

    impl Info {
        pub const SIZE: usize = 6 + 4 + 1 + 4 + COUNTERS * 8 + 4;

        pub fn to_bytes(&self) -> [u8; Info::SIZE] {
            let mut bytes = [0u8; Info::SIZE];
            bytes[..6].copy_from_slice(&self.mac);
            bytes[6..10].copy_from_slice(&self.address);
            bytes[10] = self.prefix;
            bytes[11..15].copy_from_slice(&self.gateway);
            for (chunk, counter) in bytes[15..].as_chunks_mut::<8>().0.iter_mut().zip(self.counters) {
                *chunk = counter.to_le_bytes();
            }
            bytes[15 + COUNTERS * 8..].copy_from_slice(&self.dns);
            bytes
        }

        pub fn from_bytes(bytes: &[u8]) -> Option<Info> {
            let bytes: &[u8; Info::SIZE] = bytes.try_into().ok()?;
            let mut info = Info { prefix: bytes[10], ..Info::default() };
            info.mac.copy_from_slice(&bytes[..6]);
            info.address.copy_from_slice(&bytes[6..10]);
            info.gateway.copy_from_slice(&bytes[11..15]);
            for (counter, chunk) in info.counters.iter_mut().zip(bytes[15..15 + COUNTERS * 8].as_chunks::<8>().0) {
                *counter = u64::from_le_bytes(*chunk);
            }
            info.dns.copy_from_slice(&bytes[15 + COUNTERS * 8..]);
            Some(info)
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn mdns_datagrams_there_and_back() {
            let datagram = MdnsDatagram { interface: 1, group: true, hops: 255, address: ipv4_mapped([224, 0, 0, 251]), port: 5353, data: b"question" };
            let mut out = [0u8; MDNS_HEADER + MDNS_DATA_MAX];
            let n = mdns_datagram_encode(&mut out, &datagram).unwrap();
            assert_eq!(n, MDNS_HEADER + 8);
            assert_eq!(&out[..3], &[1, MDNS_GROUP, 255]);
            assert_eq!(mdns_datagram_decode(&out[..n]), Some(datagram));
            let alone = MdnsDatagram { group: false, data: &[], ..datagram };
            let n = mdns_datagram_encode(&mut out, &alone).unwrap();
            assert_eq!(mdns_datagram_decode(&out[..n]), Some(alone));
            // Too short; flags not known; more than MDNS_DATA_MAX; no room.
            assert_eq!(mdns_datagram_decode(&out[..MDNS_HEADER - 1]), None);
            out[1] = 2;
            assert_eq!(mdns_datagram_decode(&out[..n]), None);
            let big = [0u8; MDNS_DATA_MAX + 1];
            assert_eq!(mdns_datagram_encode(&mut [0u8; 20000], &MdnsDatagram { data: &big, ..datagram }), None);
            assert_eq!(mdns_datagram_decode(&[0u8; MDNS_HEADER + MDNS_DATA_MAX + 1]), None);
            assert_eq!(mdns_datagram_encode(&mut [0u8; MDNS_HEADER + 7], &datagram), None);
            // It fits a message, and its number is no other request's.
            assert!(MDNS_HEADER + MDNS_DATA_MAX <= crate::MESSAGE_MAX as usize);
            assert!(![INFO, PING, UDP_BIND, TCP_CONNECT, TCP_LISTEN, UDP_BIND6, CRASH, GATEWAY_SET].contains(&MDNS_BIND));
        }

        #[test]
        fn ipv6_requests_and_messages_there_and_back() {
            let far = [0xfe, 0xc0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2];
            // Connect.
            let request = connect6_encode(far, 8080);
            assert_eq!((request[0], &request[1..17], &request[17..]), (TCP_CONNECT6, &far[..], &[0x90, 0x1F][..]));
            assert_eq!(connect6_decode(&request), Some((far, 8080)));
            assert_eq!(connect6_decode(&request[..18]), None);
            assert_eq!(connect6_decode(&connect6_encode(far, 0)), None, "there is no port 0");
            assert_eq!(connect6_decode(&connect_encode([10, 0, 2, 2], 80)), None, "an IPv4 request is not one");
            // Ping6: as Ping's limits.
            let ping = Ping6 { to: far, sequence: 3, length: PING_DATA_MAX, wait: PING_WAIT_MAX };
            assert_eq!(Ping6::from_bytes(&ping.to_bytes()), Some(ping));
            for wrong in [Ping6 { length: PING_DATA_MAX + 1, ..ping }, Ping6 { wait: 0, ..ping }, Ping6 { wait: PING_WAIT_MAX + 1, ..ping }] {
                assert_eq!(Ping6::from_bytes(&wrong.to_bytes()), None, "{wrong:?}");
            }
            assert_eq!(Ping6::from_bytes(&ping.to_bytes()[..Ping6::SIZE - 1]), None);
            let mut not = ping.to_bytes();
            not[0] = PING;
            assert_eq!(Ping6::from_bytes(&not), None);
            // A datagram, and one too long; an error, and what is not one.
            let mut out = [0u8; 64];
            let n = datagram6_encode(&mut out, far, 53, b"name").unwrap();
            assert_eq!(datagram6_decode(&out[..n]), Some((far, 53, &b"name"[..])));
            assert_eq!(datagram6_decode(&out[..DATAGRAM6_HEADER - 1]), None);
            assert_eq!(datagram6_encode(&mut out, far, 53, &[0; 64]), None, "more than `out` holds");
            assert_eq!(datagram6_encode(&mut [0u8; 70000], far, 53, &[0; DATAGRAM6_MAX + 1]), None, "more than a message carries");
            let error = datagram6_error_encode(REFUSED, far, 53);
            assert_eq!(datagram6_error_decode(&error), Some((REFUSED, far, 53)));
            assert_eq!(datagram6_error_decode(&out[..n]), None, "a datagram is not an error");
            assert_eq!(datagram6_error_decode(&error[..DATAGRAM6_ERROR_SIZE - 1]), None);
            // An IPv4 address, as an IPv6 socket has it.
            assert_eq!(ipv4_mapped([10, 0, 2, 2])[10..], [0xFF, 0xFF, 10, 0, 2, 2]);
            // Info6: written and read; the wrong lengths are not one.
            let mut info = Info6 { router: far, dns: far, ..Info6::default() };
            for n in 0..INFO6_ADDRESSES_MAX {
                info.addresses[n] = (far, 64, ADDRESS_PREFERRED);
            }
            info.count = INFO6_ADDRESSES_MAX;
            let mut bytes = [0u8; 32 + INFO6_ADDRESSES_MAX * INFO6_ADDRESS + 1];
            let length = info.write(&mut bytes);
            assert_eq!(length, 32 + INFO6_ADDRESSES_MAX * INFO6_ADDRESS);
            assert_eq!(Info6::read(&bytes[..length]), Some(info));
            assert_eq!(Info6::read(&bytes[..31]), None);
            assert_eq!(Info6::read(&bytes[..length - 1]), None, "a part of an address");
            assert_eq!(Info6::read(&bytes[..length + 1]), None, "more than INFO6_ADDRESSES_MAX");
            assert_eq!(Info6::read(&bytes[..32]).map(|info| info.count), Some(0));
        }

        #[test]
        fn a_connect_request_there_and_back() {
            let request = connect_encode([10, 0, 2, 2], 8080);
            assert_eq!(request, [TCP_CONNECT, 10, 0, 2, 2, 0x90, 0x1F]);
            assert_eq!(connect_decode(&request), Some(([10, 0, 2, 2], 8080)));
            assert_eq!(connect_decode(&request[..6]), None);
            assert_eq!(connect_decode(&[TCP_CONNECT, 10, 0, 2, 2, 0x90, 0x1F, 0]), None);
            // net-fast-4's: both kinds of address, port 0 and wrong lengths refused.
            let (request, length) = connect_ringed_encode(&[10, 0, 2, 2], 8080).unwrap();
            assert_eq!(&request[..length], &[TCP_CONNECT_RINGED, 10, 0, 2, 2, 0x90, 0x1F]);
            assert_eq!(connect_ringed_decode(&request[..length]), Some(([10, 0, 2, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], 4, 8080)));
            let six = [0xFEu8, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
            let (request, length) = connect_ringed_encode(&six, 22).unwrap();
            assert_eq!((request[0], length), (TCP_CONNECT6_RINGED, 19));
            assert_eq!(connect_ringed_decode(&request[..length]), Some((six, 16, 22)));
            assert_eq!(connect_ringed_decode(&request[..length - 1]), None);
            assert_eq!(connect_ringed_decode(&[TCP_CONNECT_RINGED, 10, 0, 2, 2, 0, 0]), None);
            assert_eq!(connect_ringed_decode(&[TCP_CONNECT, 10, 0, 2, 2, 0x90, 0x1F]), None);
            assert_eq!(connect_ringed_encode(&[1, 2, 3], 1), None);
            assert_eq!(connect_decode(&[TCP_LISTEN, 10, 0, 2, 2, 0x90, 0x1F]), None);
            assert_eq!(connect_decode(&connect_encode([10, 0, 2, 2], 0)), None, "there is no port 0");
            // A stream's message is a whole message: one byte of kind,
            // the rest data.
            assert_eq!(STREAM_DATA_MAX, crate::MESSAGE_MAX as usize - 1);
            // A stream's rings: each ring 64-aligned, the longest record
            // well inside half a ring.
            assert!(STREAM_RING_CAPACITY.is_power_of_two());
            assert_eq!(STREAM_RING_OUT % 64, 0);
            assert!(STREAM_RECORD_MAX + 8 <= STREAM_RING_CAPACITY / 2);
            // Every status has words of its own.
            let words: [&str; 10] = core::array::from_fn(|status| describe(status as u8));
            for (n, text) in words.iter().enumerate() {
                assert!(!words[..n].contains(text), "{text}");
            }
        }

        #[test]
        fn a_datagram_message_there_and_back() {
            let mut message = [0u8; super::super::MESSAGE_MAX as usize];
            let length = datagram_encode(&mut message, [10, 0, 2, 2], 5000, b"hello").unwrap();
            assert_eq!(&message[..length], [10, 0, 2, 2, 0x88, 0x13, b'h', b'e', b'l', b'l', b'o']);
            assert_eq!(datagram_decode(&message[..length]), Some(([10, 0, 2, 2], 5000, &b"hello"[..])));
            assert_eq!(datagram_decode(&message[..6]), Some(([10, 0, 2, 2], 5000, &b""[..])));
            assert_eq!(datagram_decode(&message[..5]), None);
            // The most, and one more.
            assert_eq!(datagram_encode(&mut message, [0; 4], 1, &[7; DATAGRAM_MAX]), Some(super::super::MESSAGE_MAX as usize));
            assert_eq!(datagram_encode(&mut message, [0; 4], 1, &[7; DATAGRAM_MAX + 1]), None);
            assert_eq!(datagram_encode(&mut [0u8; 8], [0; 4], 1, b"abc"), None);
            // However much room there is: a message carries no more.
            assert_eq!(datagram_encode(&mut [0u8; 32768], [0; 4], 1, &[7; DATAGRAM_MAX + 1]), None);
            // An error (K34): not a datagram, and a datagram is not one.
            let error = datagram_error_encode(REFUSED, [10, 0, 2, 2], 53);
            assert_eq!(datagram_error_decode(&error), Some((REFUSED, [10, 0, 2, 2], 53)));
            assert_eq!(datagram_error_decode(&message[..length]), None);
            let seven = datagram_encode(&mut message, [10, 0, 2, 2], 53, &[0; 7]).unwrap();
            assert_eq!(datagram_error_decode(&message[..seven]), None);
        }

        #[test]
        fn a_filter_rule_there_and_back() {
            let rule = FilterRule { address: [10, 0, 2, 0], prefix: 24, protocol: 17, port: 53 };
            assert_eq!(rule.to_bytes(), [10, 0, 2, 0, 24, 17, 53, 0]);
            assert_eq!(FilterRule::from_bytes(&rule.to_bytes()), Some(rule));
            assert_eq!(FilterRule::from_bytes(&[0, 0, 0, 0, 33, 0, 0, 0]), None, "a prefix past 32");
            assert_eq!(FilterRule::from_bytes(&[0; 7]), None);
        }

        #[test]
        fn a_ping_request_there_and_back() {
            let ping = Ping { to: [10, 0, 2, 2], sequence: 0x0102, length: 56, wait: 100 };
            let bytes = ping.to_bytes();
            assert_eq!(bytes, [PING, 10, 0, 2, 2, 2, 1, 56, 0, 100, 0, 0, 0]);
            assert_eq!(Ping::from_bytes(&bytes), Some(ping));
            assert_eq!(Ping::from_bytes(&bytes[..12]), None);
            let mut wrong = bytes;
            wrong[0] = INFO;
            assert_eq!(Ping::from_bytes(&wrong), None);
            for refused in [
                Ping { length: PING_DATA_MAX + 1, ..ping },
                Ping { wait: 0, ..ping },
                Ping { wait: PING_WAIT_MAX + 1, ..ping },
            ] {
                assert_eq!(Ping::from_bytes(&refused.to_bytes()), None, "{refused:?}");
            }
            assert!(Ping::from_bytes(&Ping { length: PING_DATA_MAX, wait: PING_WAIT_MAX, ..ping }.to_bytes()).is_some());
        }

        #[test]
        fn info_there_and_back() {
            let mut info = Info { mac: [1, 2, 3, 4, 5, 6], address: [10, 0, 2, 15], prefix: 24, gateway: [10, 0, 2, 2], counters: [0; COUNTERS], dns: [10, 0, 2, 3] };
            for (n, counter) in info.counters.iter_mut().enumerate() {
                *counter = 1000 + n as u64;
            }
            let bytes = info.to_bytes();
            assert_eq!(Info::from_bytes(&bytes), Some(info));
            assert_eq!(Info::from_bytes(&bytes[1..]), None);
            assert_eq!(bytes[15 + 8 * NOT_TAKEN..][..2], 1010u16.to_le_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_maps_and_mixed_reads_k261_rest_1() {
        // Late: sealed, marked, never mixed.
        assert!(may_map_late(true, true, false));
        assert!(!may_map_late(true, true, true));
        assert!(!may_map_late(false, true, false));
        assert!(!may_map_late(true, false, false));
        // A mixed object read only if imaged marked it.
        assert!(may_read_mixed(true));
        assert!(!may_read_mixed(false));
        // RESIDENT: nothing a pager gives.
        assert!(!memory_map::resident_refused(false, false));
        assert!(memory_map::resident_refused(true, false));
        assert!(memory_map::resident_refused(false, true));
    }

    /// clean-pager-1: CLEAN only with the clean-pages right; nothing
    /// else asks for it. TRUSTED_PAGER maps plain memory and clean
    /// objects, never another pager's object nor a mixed one.
    #[test]
    fn clean_is_a_right_clean_pager_1() {
        use super::pager::{clean_refused, CLEAN, FILE, SWAP, ZERO};
        assert!(clean_refused(CLEAN, false), "a process without the right is refused CLEAN");
        assert!(!clean_refused(CLEAN, true));
        for flags in [0, SWAP, SWAP | ZERO, SWAP | FILE] {
            assert!(!clean_refused(flags, false), "{flags:#x} asks for no right");
            assert!(!clean_refused(flags, true));
        }
        // Not a valid mix, but still CLEAN: refused for the right as well.
        assert!(clean_refused(CLEAN | SWAP, false));
        use super::memory_map::trusted_pager_refused;
        assert!(!trusted_pager_refused(false, false, false), "plain memory");
        assert!(!trusted_pager_refused(true, true, false), "a clean object, or an alias of one");
        assert!(trusted_pager_refused(true, false, false), "a swap or file object: the asker's pager");
        assert!(trusted_pager_refused(false, false, true), "a mixed object");
        assert!(trusted_pager_refused(true, true, true));
    }

    /// loader-safe-1: MEMORY_READ reads plain memory as before, with or
    /// without a deadline; a clean object (or an alias) only with one;
    /// never another pager's object; a mixed one only if imaged marked
    /// it, deadline or not.
    #[test]
    fn memory_read_source_loader_safe_1() {
        use super::memory_read::{source, Source};
        use super::Error;
        for timed in [false, true] {
            assert_eq!(source(false, false, false, false, false, timed), Ok(Source::Plain), "plain memory");
            assert_eq!(source(false, false, false, false, true, timed), Ok(Source::Plain), "a marked plain image");
            assert_eq!(source(true, false, false, false, false, timed), Err(Error::WrongType), "a swap or file object: maybe the asker's pager");
            assert_eq!(source(false, false, false, true, true, timed), Ok(Source::Mixed), "a mixed image imaged marked");
            assert_eq!(source(false, false, false, true, false, timed), Err(Error::AccessDenied), "a mixed object nobody marked");
            assert_eq!(source(true, true, false, true, false, timed), Err(Error::AccessDenied));
        }
        assert_eq!(source(true, true, false, false, false, true), Ok(Source::Clean), "a file service's clean object, with a deadline");
        assert_eq!(source(true, true, false, false, false, false), Err(Error::WrongType), "without one, as before memrw-1's rule");
        assert_eq!(source(true, true, false, false, true, true), Ok(Source::Clean));
        // fs-pages-2: a file's shared object, with a deadline only.
        assert_eq!(source(true, false, true, false, false, true), Ok(Source::Clean), "a file's shared object, with a deadline");
        assert_eq!(source(true, false, true, false, false, false), Err(Error::WrongType), "a file's shared object without one");
        assert_eq!(source(true, false, true, true, false, true), Err(Error::AccessDenied), "mixed wins");
    }

    /// loader-safe-1's review: a page is asked for only with a tick or
    /// more left before the reader's deadline.
    #[test]
    fn a_page_is_asked_for_only_with_a_tick_left() {
        use super::memory_read::{may_ask, ASK_LEAST_NS};
        assert!(may_ask(100, 100 + ASK_LEAST_NS));
        assert!(may_ask(0, u64::MAX));
        assert!(!may_ask(100, 100 + ASK_LEAST_NS - 1));
        assert!(!may_ask(100, 100), "the deadline now");
        assert!(!may_ask(200, 100), "the deadline gone");
    }

    /// NAMES_AT (k286-2): a startup handle's number in, the same out;
    /// none for 0 and for one past the field; clear of every flag.
    #[test]
    fn names_at_round_trips_clear_of_the_flags() {
        use super::startup::{names_at, names_handle, EXEC, GROUP, HANDLES, LOG, NAMES_AT_MASK, SCREEN};
        for handle in [0, 1, 7, 254] {
            assert_eq!(names_handle(names_at(handle) | GROUP | EXEC | LOG), Some(handle));
        }
        assert_eq!(names_at(255), 0, "past the field: none");
        assert_eq!(names_handle(GROUP | EXEC | HANDLES | SCREEN), None);
        assert_eq!(NAMES_AT_MASK & (GROUP | EXEC | HANDLES | LOG | SCREEN), 0);
    }

    #[test]
    fn a_forget_round_trips_and_a_wrong_one_is_none() {
        // no_std: std asked for by name, as the other tests do.
        extern crate std;
        use crate::pager::{encode, forgotten, FORGET, FORGET_PAGES_MAX, HEADER, STORE};
        let mut message = [0u8; HEADER + 2 * FORGET_PAGES_MAX + 2];
        message[..HEADER].copy_from_slice(&encode(FORGET, 0x1122_3344_5566_7788, 0x5000));
        for (i, count) in message[HEADER..].chunks_exact_mut(2).enumerate() {
            count.copy_from_slice(&((i as u16).wrapping_mul(257)).to_le_bytes());
        }
        let (key, offset, counts) = forgotten(&message[..HEADER + 6]).unwrap();
        assert_eq!((key, offset), (0x1122_3344_5566_7788, 0x5000));
        assert_eq!(counts.collect::<std::vec::Vec<u16>>(), [0, 257, 514]);
        // The most pages, and no more: as big as a 4 KiB page's STORE.
        assert_eq!(forgotten(&message[..HEADER + 2 * FORGET_PAGES_MAX]).unwrap().2.count(), FORGET_PAGES_MAX);
        assert_eq!(HEADER + 2 * FORGET_PAGES_MAX, HEADER + 4096);
        assert!(forgotten(&message).is_none(), "one page too many");
        assert!(forgotten(&message[..HEADER]).is_none(), "no page");
        assert!(forgotten(&message[..HEADER + 3]).is_none(), "half a count");
        assert!(forgotten(&message[..HEADER - 1]).is_none(), "no header");
        message[0] = STORE;
        assert!(forgotten(&message[..HEADER + 2]).is_none(), "another kind");
        // An older pager's decode still reads the header, and skips the kind.
        assert_eq!(crate::pager::decode(&message[..HEADER + 2]).map(|m| m.0), Some(STORE));
    }

    #[test]
    fn a_pci_route_round_trips() {
        use crate::device::{at_root, at_root_of, route, route_of};
        assert_eq!(route_of(route(16, true, false)), Some((16, true, false)));
        assert_eq!(route_of(route(23, false, true)), Some((23, false, true)));
        assert_eq!(route_of(1 << 40), None);
        // PIN_AT_ROOT's answer (K14's swizzle).
        assert_eq!(at_root_of(at_root(0, 3, 2, 1)), Some((0, 3, 2, 1)));
        assert_eq!(at_root_of(at_root(0xFF, 31, 4, 8)), Some((0xFF, 31, 4, 8)));
        assert_eq!(at_root_of(at_root(0, 32, 1, 0)), None, "slot 32");
        assert_eq!(at_root_of(at_root(0, 1, 0, 0)), None, "pin 0");
        assert_eq!(at_root_of(at_root(0, 1, 5, 0)), None, "pin 5");
        assert_eq!(at_root_of(1 << 32), None);
        // PCI_PATH's answer (K14's bridges).
        use crate::device::{path, path_of, PATH_BRIDGES_MAX};
        assert_eq!(path_of(path(0, &[]).unwrap()), Some((0, [0; PATH_BRIDGES_MAX], 0)));
        assert_eq!(path_of(path(2, &[0x1C << 3, 2 << 3 | 1]).unwrap()), Some((2, [0xE0, 0x11, 0, 0, 0, 0], 2)));
        let six = [0xFF, 1, 2, 3, 4, 0xF8];
        assert_eq!(path_of(path(0x80, &six).unwrap()), Some((0x80, six, 6)), "six bridges fill the word");
        assert_eq!(path(0, &[1; 7]), None, "seven");
        assert_eq!(path_of(7 << 8), None, "a count past six");
        assert_eq!(path_of(1 << 8 | 1 << 24), None, "a byte beyond the one counted");
        // CONFIG_WINDOW's and CONFIG_WRITE's arguments (prt-2).
        use crate::device::{config_write, config_write_of, window, window_of};
        assert_eq!(window_of(window(0x60, 12)), Some((0x60, 0x6C)));
        assert_eq!(window_of(window(0xFFFF, 0xFFFF)), Some((0xFFFF, 0x1FFFE)), "no overflow: the kernel refuses it");
        assert_eq!(window_of(1 << 32), None);
        assert_eq!(config_write_of(config_write(0x61, 1, 0x0B)), Some((0x61, 1, 0x0B)));
        assert_eq!(config_write_of(config_write(0x62, 2, 0xBEEF)), Some((0x62, 2, 0xBEEF)));
        assert_eq!(config_write_of(config_write(0x64, 4, 0xDEAD_BEEF)), Some((0x64, 4, 0xDEAD_BEEF)));
        assert_eq!(config_write_of(config_write(0x61, 2, 1)), None, "a half-word off its edge");
        assert_eq!(config_write_of(config_write(0x62, 4, 1)), None, "a word off its edge");
        assert_eq!(config_write_of(config_write(0x60, 1, 0x100)), None, "a value wider than a byte");
        assert_eq!(config_write_of(config_write(0x60, 3, 0)), None, "width 3");
        assert_eq!(config_write_of(config_write(0x60, 1, 0) | 1 << 24), None, "bits 24-31");
    }

    #[test]
    fn a_platform_ask_and_a_device_tree_node_go_and_come_back() {
        use crate::device::{route, PlatformAsk, NO_ROUTE, PLATFORM};
        use crate::{DtNodeInfo, DT_COMPATIBLE_MAX, DT_INTERRUPT};
        assert_eq!(PLATFORM, 20, "15-18 are k172's, 19 OPREGION's (mail 589)");
        let ask = PlatformAsk { start: 0xFED8_1000, size: 0x1000, route: route(7, true, true) };
        assert_eq!(PlatformAsk::from_bytes(&ask.to_bytes()), Some(ask));
        assert_eq!(ask.interrupt(), Ok(Some((7, true, true))));
        assert_eq!(PlatformAsk { route: NO_ROUTE, ..ask }.interrupt(), Ok(None));
        assert_eq!(PlatformAsk { route: 1 << 40, ..ask }.interrupt(), Err(()), "bits route_of does not read");
        assert_eq!(PlatformAsk::from_bytes(&[0; 23]), None);
        let node = DtNodeInfo { node: 3, flags: DT_INTERRUPT, interrupt: 39, registers: 0x903_0000, registers_size: 0x1000 };
        let mut bytes = node.to_bytes().to_vec();
        bytes.extend_from_slice(b"arm,pl061\0arm,primecell\0");
        assert_eq!(DtNodeInfo::from_bytes(&bytes), Some((node, &b"arm,pl061\0arm,primecell\0"[..])));
        assert_eq!(DtNodeInfo::from_bytes(&bytes[..27]), None, "short of the header");
        let mut long = node.to_bytes().to_vec();
        long.extend_from_slice(&[b'a'; DT_COMPATIBLE_MAX + 1]);
        assert_eq!(DtNodeInfo::from_bytes(&long), None, "more compatible bytes than init's buffer holds");
    }

    #[test]
    fn a_fail_request_says_how_long_from_when_and_what() {
        use super::block::*;
        assert_eq!(fail_ticks(&fail_request(300, 0, false)), Some((300, 0, false)));
        assert_eq!(fail_ticks(&fail_request(1, 57, true)), Some((1, 57, true)));
        assert_eq!(fail_ticks(&fail_request(super::STALL_MAX, 0x7FFF_FFFF, true)), Some((super::STALL_MAX, 0x7FFF_FFFF, true)));
        assert_eq!(fail_ticks(&fail_request(0, 5, false)), None, "no time");
        assert_eq!(fail_ticks(&fail_request(super::STALL_MAX + 1, 0, false)), None, "too long");
        assert_eq!(crash_count(&fail_request(300, 0, false)), None, "not a CRASH");
        assert!(fails(Some(READ), false) && !fails(Some(READ), true) && fails(Some(WRITE_MANY), true) && fails(Some(FLUSH), true));
        assert!(!fails(Some(INFO), false) && !fails(Some(SHUT_DOWN), false));
    }

    #[test]
    fn a_crash_at_request_names_its_sector() {
        use super::block::{crash_at_request, crash_at_sector, crash_count, crash_request};
        for sector in [0, 8, 4608, u64::MAX] {
            assert_eq!(crash_at_sector(&crash_at_request(sector)), Some(sector));
            assert_eq!(crash_count(&crash_at_request(sector)), None, "not a CRASH");
        }
        assert_eq!(crash_at_sector(&crash_request(3).unwrap()), None, "a CRASH is not a CRASH_AT");
        assert_eq!(crash_at_sector(&[super::block::CRASH_AT]), None, "too short");
    }

    #[test]
    fn a_device_bar_survives_its_bytes() {
        use super::device::{config, Bar};
        for bar in [Bar::default(), Bar { base: 0xc000, size: 0x40, io: true }, Bar { base: 0xfebf_0000, size: 0x2000, io: false }] {
            assert_eq!(Bar::from_bytes(&bar.to_bytes()), Some(bar));
        }
        assert_eq!(Bar::from_bytes(&[0; Bar::SIZE - 1]), None, "a short one is no BAR");
        assert_eq!(config(0x34, 1), 0x1_0034, "the offset low, the width above");
        assert_eq!(config(0x100, 4) >> 16, 4);
    }

    #[test]
    fn a_priority_survives_its_level() {
        for priority in super::sched::HIGHEST..=super::sched::LOWEST {
            assert_eq!(super::sched::priority(super::sched::level(priority)), priority);
        }
        assert_eq!(super::sched::level(-100), 0, "clamped to HIGHEST");
        assert_eq!(super::sched::priority(1000), super::sched::LOWEST, "clamped to LOWEST");
    }

    #[test]
    fn a_process_entry_survives_its_words() {
        let mut name = [0u8; 16];
        name[..7].copy_from_slice(b"cprimes");
        for exit_code in [None, Some(0), Some(-1), Some(i64::MAX)] {
            let entry = super::ProcessEntry { pid: 42, name, exit_code, cpu_ns: 1_234_567_890, memory: 3 << 20, threads: 4, handles: 9, wakeups: 77, group: 31 };
            assert_eq!(super::ProcessEntry::from_words(entry.to_words()), entry);
            // The group is the last word, after wakeups (added last).
            assert_eq!(entry.to_words()[9], 31);
        }
        assert_eq!(super::ProcessEntry::default().name(), "");
    }

    /// k261-cargo-2's third review: the process handle of a program
    /// given build-code lets its asker wait and end it, nothing more -
    /// and init send it (TRANSFER).
    #[test]
    fn a_process_given_build_code_cannot_be_debugged() {
        use crate::rights::{KILL, TRANSFER};
        assert_eq!(crate::init::CODE_PROCESS_RIGHTS, KILL | TRANSFER, "no DEBUG, no DUPLICATE: a copy can only narrow");
        assert!(crate::init::BUSY.starts_with(b"error: "), "an error to an asker that does not retry");
    }

    #[test]
    fn startup_handles_are_found_past_the_flags_that_bring_none() {
        use super::startup::*;
        // stdout, stdin, keyboard, screen, descriptors: the descriptors'
        // handle is the third (after stdout's and stdin's), whatever
        // KEYBOARD and SCREEN say.
        let flags = STDOUT | STDIN | KEYBOARD | SCREEN | DESCRIPTORS;
        assert_eq!(index(flags, STDOUT), Some(0));
        assert_eq!(index(flags, STDIN), Some(1));
        assert_eq!(index(flags, DESCRIPTORS), Some(2));
        assert_eq!(index(flags, STDERR), None);
        assert_eq!(index(flags, KEYBOARD), None); // not a handle
        let all = HANDLES | KEYBOARD | SCREEN;
        assert_eq!(index(all, DESCRIPTORS), Some(6));
        // build-code's (k261-cargo-2): after the descriptors', and GROUP
        // still brings none of HANDLES' - its handle stays the last.
        assert_eq!(index(all, CODE), Some(7));
        assert_eq!(index(STDOUT | SERVICES | CODE | GROUP, CODE), Some(2));
        assert_eq!(index(STDOUT | SERVICES, CODE), None);
        assert_eq!(GROUP & HANDLES, 0);
    }

    #[test]
    fn descriptors_travel_and_come_back() {
        use super::descriptors::*;
        let mut out = [0u8; 64];
        let file = Entry::File { descriptor: 3, flags: 0o2101, offset: 1 << 40, path: "/docs/log" };
        let n = file.encode(&mut out).unwrap();
        assert_eq!(Entry::decode(&out[..n]), Some(file.clone()));
        assert!(file.has_handle(), "its channel travels with it");
        for entry in [Entry::Read { descriptor: 7 }, Entry::Write { descriptor: 31 }] {
            let n = entry.encode(&mut out).unwrap();
            assert_eq!(n, 2);
            assert_eq!(Entry::decode(&out[..n]), Some(entry.clone()));
            assert!(entry.has_handle());
        }
        // Too small; a path not from the root; a kind there is not; a
        // READ with bytes after it; a message cut short.
        assert_eq!(file.encode(&mut [0u8; 10]), None);
        let mut bad = out;
        let n = Entry::File { descriptor: 3, flags: 0, offset: 0, path: "docs" }.encode(&mut bad).unwrap();
        assert_eq!(Entry::decode(&bad[..n]), None);
        assert_eq!(Entry::decode(&[3, 9]), None);
        assert_eq!(Entry::decode(&[3, READ, 0]), None);
        assert_eq!(Entry::decode(&[3, FILE, 0, 0]), None);
    }

    /// J122: the umask goes down with the descriptors - no handle, for
    /// no descriptor, the permission bits only.
    #[test]
    fn a_mask_goes_with_the_descriptors() {
        use super::descriptors::*;
        let mask = Entry::Mask { mask: 0o077 };
        let mut out = [0u8; 8];
        let n = mask.encode(&mut out).unwrap();
        assert_eq!(&out[..n], b"\0\x05\x3f\0");
        assert_eq!(Entry::decode(&out[..n]), Some(mask.clone()));
        assert!(!mask.has_handle(), "nothing travels with it");
        assert_eq!(mask.descriptor(), 0);
        assert_eq!(Entry::decode(&[0, MASK, 0xff, 0x01]), Some(Entry::Mask { mask: 0o777 }));
        assert_eq!(Entry::decode(&[0, MASK, 0, 0x02]), None, "past the permission bits");
        assert_eq!(Entry::decode(&[3, MASK, 0x3f, 0]), None, "for no descriptor");
        assert_eq!(Entry::decode(&[0, MASK, 0x3f]), None, "cut short");
        assert_eq!(Entry::decode(&[0, MASK, 0x3f, 0, 0]), None, "too long");
        assert_eq!(mask.encode(&mut [0u8; 3]), None);
    }

    #[test]
    fn a_mount_goes_with_the_descriptors() {
        use super::descriptors::*;
        let mount = Entry::Mount { path: "/data" };
        let mut out = [0u8; 16];
        let n = mount.encode(&mut out).unwrap();
        assert_eq!(&out[..n], b"\0\x04/data");
        assert_eq!(Entry::decode(&out[..n]), Some(mount.clone()));
        assert!(mount.has_handle());
        assert_eq!(mount.descriptor(), 0, "for no descriptor");
        assert_eq!(Entry::decode(b"\x03\x04/data"), None, "a mount is for no descriptor");
        assert_eq!(Entry::decode(b"\0\x04data"), None, "a path from the root");
        assert_eq!(mount.encode(&mut [0u8; 6]), None);
        let root = Entry::Mount { path: "/" };
        let n = root.encode(&mut out).unwrap();
        assert_eq!(Entry::decode(&out[..n]), Some(root), "the root itself can be mounted over");
    }

    /// webkit-1 (design webkit.md §10): a socket pair's end and a shared
    /// memory object travel, each decoded strictly.
    #[test]
    fn a_pair_end_and_a_memory_object_travel() {
        use super::descriptors::*;
        let mut out = [0u8; 16];
        for flags in 0..=PAIR_FLAGS {
            let pair = Entry::Pair { descriptor: 4, flags };
            let n = pair.encode(&mut out).unwrap();
            assert_eq!(&out[..n], &[4, PAIR, flags]);
            assert_eq!(n, pair.encoded_len());
            assert_eq!(Entry::decode(&out[..n]), Some(pair.clone()));
            assert!(pair.has_handle());
            assert_eq!(pair.descriptor(), 4);
        }
        assert_eq!(PAIR_FLAGS, 7);
        for bad in [8u8, 0x10, 0x80, 0xff] {
            assert_eq!(Entry::decode(&[4, PAIR, bad]), None, "flag bits not defined: {bad:#x}");
            assert_eq!(Entry::Pair { descriptor: 4, flags: bad }.encode(&mut out), None, "nor made");
        }
        assert_eq!(Entry::decode(&[4, PAIR]), None, "no flags");
        assert_eq!(Entry::decode(&[4, PAIR, 1, 0]), None, "too long");
        assert_eq!(Entry::Pair { descriptor: 4, flags: 1 }.encode(&mut [0u8; 2]), None);

        let shm = Entry::Shm { descriptor: 9, mode: 0o600 };
        let n = shm.encode(&mut out).unwrap();
        assert_eq!(&out[..n], &[9, SHM, 0, 0x80, 0x01, 0, 0]);
        assert_eq!(n, shm.encoded_len());
        assert_eq!(Entry::decode(&out[..n]), Some(shm.clone()));
        assert!(shm.has_handle());
        assert_eq!(shm.descriptor(), 9);
        let top = Entry::Shm { descriptor: 9, mode: SHM_MODE_MAX };
        let n = top.encode(&mut out).unwrap();
        assert_eq!(Entry::decode(&out[..n]), Some(top));
        assert_eq!(Entry::decode(&[9, SHM, 0, 0x00, 0x10, 0, 0]), None, "a mode past 0o7777");
        assert_eq!(Entry::decode(&[9, SHM, 0, 0, 0, 0, 0x80]), None, "a mode's high byte");
        assert_eq!(Entry::Shm { descriptor: 9, mode: 0o10000 }.encode(&mut out), None, "nor made");
        assert_eq!(Entry::decode(&[9, SHM, 1, 0x80, 0x01, 0, 0]), None, "a flag, none defined");
        assert_eq!(Entry::decode(&[9, SHM, 0x80, 0x80, 0x01, 0, 0]), None);
        assert_eq!(Entry::decode(&[9, SHM, 0, 0x80, 0x01, 0]), None, "cut short");
        assert_eq!(Entry::decode(&[9, SHM, 0, 0x80, 0x01, 0, 0, 0]), None, "too long");
        assert_eq!(shm.encode(&mut [0u8; 6]), None);
        // The kinds' numbers are the ABI.
        assert_eq!((FILE, READ, WRITE, MOUNT, MASK, PAIR, SHM, BATCH), (1, 2, 3, 4, 5, 6, 7, 8));
        // A batch is never an entry of its own.
        assert_eq!(Entry::decode(&[0, BATCH, 1, 2, 0, 3, READ]), None);
        // encoded_len agrees with encode for the kinds before.
        let mut big = [0u8; 64];
        for entry in [
            Entry::File { descriptor: 3, flags: 2, offset: 5, path: "/a/b" },
            Entry::Read { descriptor: 3 },
            Entry::Write { descriptor: 3 },
            Entry::Mount { path: "/m" },
            Entry::Mask { mask: 0o22 },
        ] {
            assert_eq!(entry.encode(&mut big), Some(entry.encoded_len()), "{entry:?}");
        }
    }

    /// webkit-1: more descriptors than the channel's queue holds go down
    /// in batches of up to 8, any kind with a handle - MOUNT too, from
    /// the trusted parent - each decoded on its own.
    #[test]
    fn a_batch_carries_up_to_eight_entries() {
        extern crate std;
        use std::vec::Vec;
        use super::descriptors::*;
        let entries = [
            Entry::Mount { path: "/data" },
            Entry::File { descriptor: 3, flags: 0o2, offset: 7, path: "/x" },
            Entry::Read { descriptor: 4 },
            Entry::Write { descriptor: 5 },
            Entry::Pair { descriptor: 6, flags: PAIR_SEQPACKET },
            Entry::Shm { descriptor: 7, mode: 0o644 },
        ];
        let mut out = [0u8; 256];
        let n = Batch::encode(&entries, &mut out).unwrap();
        assert_eq!(n, Batch::length(&entries));
        assert_eq!(&out[..3], &[0, BATCH, 6]);
        assert_eq!(&out[3..5], &7u16.to_le_bytes(), "the mount's length first");
        let batch = Batch::decode(&out[..n], 6).unwrap();
        assert_eq!(batch.len(), 6);
        assert!(!batch.is_empty());
        let back: Vec<Option<Entry>> = batch.entries().collect();
        assert_eq!(back.as_slice(), entries.iter().cloned().map(Some).collect::<Vec<Option<Entry>>>().as_slice());
        // The count must be the handles that came.
        assert_eq!(Batch::decode(&out[..n], 5), None);
        assert_eq!(Batch::decode(&out[..n], 7), None);
        // Bytes after the entries, a batch has none.
        let mut longer = out;
        assert_eq!(Batch::decode(&longer[..n + 1], 6), None);
        // A length past the message.
        longer[3] = 8;
        assert_eq!(Batch::decode(&longer[..n], 6), None);
        // Not a batch: for a descriptor, or another kind.
        let mut other = out;
        other[0] = 3;
        assert_eq!(Batch::decode(&other[..n], 6), None);
        other[0] = 0;
        other[1] = READ;
        assert_eq!(Batch::decode(&other[..n], 6), None);
        // A MASK brings no handle: never in a batch.
        assert_eq!(Batch::encode(&[Entry::Mask { mask: 0o77 }], &mut out), None);
        // Up to 8, and one at least.
        let reads: [Entry; 9] = core::array::from_fn(|i| Entry::Read { descriptor: 3 + i as u8 });
        let n = Batch::encode(&reads[..8], &mut out).unwrap();
        assert_eq!(Batch::decode(&out[..n], 8).map(|batch| batch.len()), Some(8));
        assert_eq!(Batch::encode(&reads, &mut out), None, "9");
        assert_eq!(Batch::encode(&[], &mut out), None, "none");
        assert_eq!(Batch::decode(&[0, BATCH, 0], 0), None, "a count of 0");
        assert_eq!(Batch::decode(&[0, BATCH, 9], 9), None, "a count past 8");
        // Too small to hold it.
        assert_eq!(Batch::encode(&reads[..2], &mut out[..10]), None);
        assert_eq!(Batch::encode(&reads[..2], &mut out[..11]), Some(11));
        // A sound set whose one entry is bad: that entry alone is none.
        let mut bad = [0u8; 16];
        let n = Batch::encode(&reads[..2], &mut bad).unwrap();
        bad[n - 1] = 0x7f; // the second's kind
        let batch = Batch::decode(&bad[..n], 2).unwrap();
        let back: Vec<Option<Entry>> = batch.entries().collect();
        assert_eq!(back.as_slice(), &[Some(Entry::Read { descriptor: 3 }), None]);
        // A MOUNT not from the root is not made; nor an entry longer than
        // a length field holds.
        assert_eq!(Batch::encode(&[Entry::Mount { path: "rel" }], &mut out), None);
        let long = [b'/'; 70_000];
        let path = core::str::from_utf8(&long).unwrap();
        let mut huge = std::vec![0u8; 80_000];
        assert_eq!(Batch::encode(&[Entry::Mount { path }], &mut huge), None);
        assert_eq!(Batch::encode(&[Entry::Mount { path: &path[..60_000] }], &mut huge), None, "past a message");
        // A message's worth exactly, and one byte more.
        let fits = crate::MESSAGE_MAX as usize - Batch::length(&[Entry::Mount { path: "" }]);
        let at_most = Entry::Mount { path: &path[..fits] };
        assert_eq!(Batch::encode(&[at_most], &mut huge), Some(crate::MESSAGE_MAX as usize));
        assert_eq!(Batch::encode(&[Entry::Mount { path: &path[..fits + 1] }], &mut huge), None);
        // A MASK placed in a batch by hand is dropped too.
        let crafted = [0, BATCH, 2, 2, 0, 4, 0, 3, READ, 0, MASK, 0x3f, 0];
        let batch = Batch::decode(&crafted, 2).unwrap();
        let back: Vec<Option<Entry>> = batch.entries().collect();
        assert_eq!(back.as_slice(), &[Some(Entry::Read { descriptor: 3 }), None]);
    }

    /// webkit-1: what a peer sends is any bytes - no decode panics, and
    /// whatever decodes encodes back to the same bytes.
    #[test]
    fn any_bytes_decode_without_panic_and_round_trip() {
        extern crate std;
        use std::vec::Vec;
        use super::descriptors::*;
        use super::stream::{Rights, RIGHTS};
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut message = [0u8; 64];
        let mut out = [0u8; 128];
        for round in 0..200_000 {
            let length = (next() % 48) as usize;
            for byte in &mut message[..length] {
                // Small numbers mostly: counts, lengths and kinds that mean something.
                *byte = if next() % 4 == 0 { next() as u8 } else { (next() % 10) as u8 };
            }
            if length > 0 && round % 3 == 0 {
                message[0] = RIGHTS;
            }
            if length > 1 && round % 3 == 1 {
                message[..2].copy_from_slice(&Batch::HEAD);
            }
            let bytes = &message[..length];
            if let Some(entry) = Entry::decode(bytes) {
                assert_eq!(entry.encode(&mut out), Some(length), "{bytes:?}");
                assert_eq!(&out[..length], bytes);
            }
            let handles = (next() % 10) as usize;
            if let Some(batch) = Batch::decode(bytes, handles) {
                let entries: Vec<Option<Entry>> = batch.entries().collect();
                assert_eq!(entries.len(), handles);
                if let Some(all) = entries.into_iter().collect::<Option<Vec<Entry>>>() {
                    assert_eq!(Batch::encode(&all, &mut out), Some(length), "{bytes:?}");
                    assert_eq!(&out[..length], bytes);
                }
            }
            if let Some(record) = Rights::decode(bytes, handles) {
                let entries: Vec<Option<Entry>> = record.entries().collect();
                assert_eq!(entries.len(), handles);
                assert!(entries.iter().flatten().all(|entry| entry.descriptor() == 0));
                if let Some(all) = entries.into_iter().collect::<Option<Vec<Entry>>>() {
                    let n = Rights::encode(&all, record.data(), &mut out).unwrap();
                    let again = Rights::decode(&out[..n], handles).unwrap();
                    assert_eq!(again.data(), record.data());
                    assert_eq!(again.entries().collect::<Option<Vec<Entry>>>().as_deref(), Some(all.as_slice()));
                }
            }
        }
    }

    /// webkit-1: a parent's descriptors planned into the channel's 32
    /// messages - alone while they fit, the overflow in batches, in order.
    #[test]
    fn descriptors_are_planned_alone_first_then_in_batches() {
        extern crate std;
        use std::vec::Vec;
        use super::descriptors::*;
        let reads: Vec<Entry> = (0..=255u8).map(|d| Entry::Read { descriptor: d }).collect();
        // All alone when they fit.
        let plan = Plan::new(&reads[..32], 32).unwrap();
        assert_eq!((plan.singles, plan.batches().count(), plan.messages()), (32, 0, 32));
        let plan = Plan::new(&reads[..5], 31).unwrap();
        assert_eq!((plan.singles, plan.messages()), (5, 5));
        assert_eq!(Plan::new(&[], 32).map(|plan| plan.messages()), Some(0));
        // 33: 31 alone, the last two in a batch.
        let plan = Plan::new(&reads[..33], 32).unwrap();
        assert_eq!(plan.singles, 31);
        assert_eq!(plan.batches().collect::<Vec<_>>(), [31..33]);
        // 40: 31 - 1 = 30 alone, then 8 and 2.
        let plan = Plan::new(&reads[..40], 32).unwrap();
        assert_eq!(plan.singles, 30);
        assert_eq!(plan.batches().collect::<Vec<_>>(), [30..38, 38..40]);
        assert_eq!(plan.messages(), 32);
        // 256, OPEN_MAX: every message a full batch.
        let plan = Plan::new(&reads, 32).unwrap();
        assert_eq!(plan.singles, 0);
        assert_eq!(plan.batches().count(), 32);
        assert!(plan.batches().all(|batch| batch.len() == 8));
        assert_eq!(plan.batches().last(), Some(248..256));
        // One more cannot fit; nor 256 with a MASK sent first.
        let more: Vec<Entry> = reads.iter().cloned().chain([Entry::Write { descriptor: 0 }]).collect();
        assert_eq!(Plan::new(&more, 32), None);
        assert_eq!(Plan::new(&reads, 31), None);
        // Never more messages than a channel holds, whatever room is said.
        assert_eq!(Plan::new(&reads, 100), Plan::new(&reads, 32));
        assert_eq!(Plan::new(&reads[..40], 100).map(|plan| plan.messages()), Some(32));
        assert_eq!(Plan::new(&reads[..248], 31).map(|plan| plan.messages()), Some(31));
        // The batches cover every entry once, in order, whatever the count.
        for n in 0..=256 {
            for room in [1usize, 2, 31, 32] {
                if let Some(plan) = Plan::new(&reads[..n], room) {
                    assert!(plan.messages() <= room);
                    let mut next = plan.singles;
                    for batch in plan.batches() {
                        assert_eq!(batch.start, next);
                        assert!(!batch.is_empty() && batch.len() <= SET_MAX);
                        next = batch.end;
                    }
                    assert_eq!(next, n);
                    // As many alone as can be.
                    if plan.singles < n.min(room) {
                        let one_more = plan.singles + 1;
                        let rest = n - one_more;
                        assert!(one_more + rest.div_ceil(SET_MAX) > room, "n {n} room {room}");
                    }
                } else {
                    assert!(n > room * SET_MAX || room == 0, "n {n} room {room}");
                }
            }
        }
        // Batches by bytes too: long paths fill a message before 8.
        let long = [b'/'; 5000];
        let path = core::str::from_utf8(&long).unwrap();
        let files: Vec<Entry> = (0..40u8).map(|d| Entry::File { descriptor: d, flags: 0, offset: 0, path }).collect();
        let plan = Plan::new(&files, 32).unwrap();
        for batch in plan.batches() {
            assert!(Batch::length(&files[batch.clone()]) <= crate::MESSAGE_MAX as usize);
            assert!(batch.len() <= 3, "three of 5 KB fit 16 KiB, four do not");
            let mut out = std::vec![0u8; crate::MESSAGE_MAX as usize];
            assert!(Batch::encode(&files[batch], &mut out).is_some());
        }
        // Mounts may be batched, a MASK never.
        let mut mixed: Vec<Entry> = reads[..40].to_vec();
        mixed[35] = Entry::Mount { path: "/m" };
        assert!(Plan::new(&mixed, 32).is_some());
        mixed[35] = Entry::Mask { mask: 0 };
        assert_eq!(Plan::new(&mixed, 32), None);
        mixed[0] = Entry::Mask { mask: 0 };
        mixed[35] = Entry::Read { descriptor: 1 };
        assert_eq!(Plan::new(&mixed, 32).map(|plan| plan.singles), Some(30), "alone, it goes as it is");
    }

    /// webkit-1: SCM_RIGHTS on a SOCK_SEQPACKET pair - one record, its
    /// descriptors and its data; the head checked as a whole, each entry
    /// on its own; never MOUNT, MASK or a batch from a peer.
    #[test]
    fn a_rights_record_carries_descriptors_and_data() {
        extern crate std;
        use std::vec::Vec;
        use super::descriptors::*;
        use super::stream::{Rights, DATA, GIVE_BACK, RIGHTS, UNWANT, UNWANTED, WANT};
        assert!(![DATA, WANT, UNWANT, UNWANTED, GIVE_BACK, 0x53].contains(&RIGHTS));
        let entries = [Entry::Pair { descriptor: 0, flags: PAIR_SEQPACKET | PAIR_NONBLOCK }, Entry::Shm { descriptor: 0, mode: 0o600 }];
        let mut out = [0u8; 64];
        let n = Rights::encode(&entries, b"hello", &mut out).unwrap();
        assert_eq!(n, Rights::length(&entries, 5));
        assert_eq!(&out[..6], &[RIGHTS, 2, 3, 0, 7, 0]);
        assert_eq!(&out[n - 5..n], b"hello");
        let record = Rights::decode(&out[..n], 2).unwrap();
        assert_eq!(record.len(), 2);
        assert_eq!(record.data(), b"hello");
        let back: Vec<Option<Entry>> = record.entries().collect();
        assert_eq!(back.as_slice(), &[Some(entries[0].clone()), Some(entries[1].clone())]);
        // No data at all is a record too.
        let n0 = Rights::encode(&entries[..1], b"", &mut out).unwrap();
        assert_eq!(Rights::decode(&out[..n0], 1).map(|r| r.data().len()), Some(0));
        // The head: count against the handles, lengths against the message.
        let n = Rights::encode(&entries, b"hello", &mut out).unwrap();
        assert_eq!(Rights::decode(&out[..n], 1), None);
        assert_eq!(Rights::decode(&out[..n], 3), None);
        assert_eq!(Rights::decode(&out[..n], 0), None);
        let mut overrun = out;
        overrun[4] = 0xff;
        overrun[5] = 0xff;
        assert_eq!(Rights::decode(&overrun[..n], 2), None, "a length past the message");
        assert_eq!(Rights::decode(&out[..4], 2), None, "lengths cut short");
        assert_eq!(Rights::decode(&[RIGHTS], 0), None, "no count");
        assert_eq!(Rights::decode(&[RIGHTS, 0], 0), None, "a count of 0");
        assert_eq!(Rights::decode(&[RIGHTS, 9], 9), None);
        // Nine whole entries, the handles to match: still too many.
        let mut nine_read = std::vec![RIGHTS, 9];
        nine_read.extend([2, 0].repeat(9));
        nine_read.extend([3, READ].repeat(9));
        assert_eq!(Rights::decode(&nine_read, 9), None, "9 entries");
        nine_read[1] = 8;
        nine_read.drain(18..20);
        assert_eq!(Rights::decode(&nine_read, 8).map(|r| (r.len(), r.data().len())), Some((8, 2)), "8 of them, and data");
        assert_eq!(Rights::decode(&[DATA, 1, 2, 0, 3, READ], 1), None, "not a RIGHTS record");
        assert_eq!(Rights::decode(&[], 0), None);
        // The lengths may take the whole message: no data.
        assert_eq!(Rights::decode(&[RIGHTS, 1, 2, 0, 3, READ], 1).map(|r| r.data().len()), Some(0));
        // Kinds a peer may send: FILE, READ, WRITE, PAIR, SHM.
        let ok = [
            Entry::File { descriptor: 0, flags: 0, offset: 0, path: "/f" },
            Entry::Read { descriptor: 0 },
            Entry::Write { descriptor: 0 },
            Entry::Pair { descriptor: 0, flags: 0 },
            Entry::Shm { descriptor: 0, mode: 0 },
        ];
        let n = Rights::encode(&ok, b"", &mut out).unwrap();
        let back: Vec<Option<Entry>> = Rights::decode(&out[..n], 5).unwrap().entries().collect();
        assert!(back.iter().all(Option::is_some));
        // Never a MOUNT or a MASK: refused to make, and dropped (that
        // entry alone) when crafted.
        assert_eq!(Rights::encode(&[Entry::Mount { path: "/" }], b"", &mut out), None);
        assert_eq!(Rights::encode(&[Entry::Mask { mask: 0 }], b"", &mut out), None);
        assert_eq!(Rights::encode(&[], b"x", &mut out), None);
        let nine: [Entry; 9] = core::array::from_fn(|_| Entry::Read { descriptor: 0 });
        assert_eq!(Rights::encode(&nine, b"", &mut out), None);
        let crafted = [RIGHTS, 3, 3, 0, 2, 0, 4, 0, 0, MOUNT, b'/', 3, READ, 0, MASK, 0, 0, b'z'];
        let record = Rights::decode(&crafted, 3).unwrap();
        let back: Vec<Option<Entry>> = record.entries().collect();
        assert_eq!(back.as_slice(), &[None, Some(Entry::Read { descriptor: 0 }), None], "the peer's descriptor byte ignored");
        assert_eq!(record.data(), b"z");
        // A length of 0: an empty entry, which is bad; the rest is data.
        let back: Vec<Option<Entry>> = Rights::decode(&[RIGHTS, 1, 0, 0, 9, 9], 1).unwrap().entries().collect();
        assert_eq!(back.as_slice(), &[None]);
        assert_eq!(Rights::decode(&[RIGHTS, 1, 0, 0, 9, 9], 1).unwrap().data(), &[9, 9]);
        // What would not decode as itself is not made: a flag not
        // defined, a path not from the root.
        assert_eq!(Rights::encode(&[Entry::Pair { descriptor: 0, flags: 8 }], b"", &mut out), None);
        assert_eq!(Rights::encode(&[Entry::File { descriptor: 0, flags: 0, offset: 0, path: "" }], b"", &mut out), None);
        assert_eq!(Rights::encode(&[Entry::File { descriptor: 0, flags: 0, offset: 0, path: "rel" }], b"", &mut out), None);
        // The sender's descriptor numbers are not sent.
        assert_eq!(Rights::encode(&[Entry::Read { descriptor: 3 }], b"", &mut out), None);
        // is_sound says what decodes as itself.
        for (entry, sound) in [
            (Entry::File { descriptor: 3, flags: 0, offset: 0, path: "/f" }, true),
            (Entry::File { descriptor: 3, flags: 0, offset: 0, path: "chooser:f" }, false),
            (Entry::Mount { path: "/m" }, true),
            (Entry::Mount { path: "m" }, false),
            (Entry::Mask { mask: 0o777 }, true),
            (Entry::Mask { mask: 0o1000 }, false),
            (Entry::Pair { descriptor: 3, flags: PAIR_FLAGS }, true),
            (Entry::Pair { descriptor: 3, flags: 8 }, false),
            (Entry::Shm { descriptor: 3, mode: SHM_MODE_MAX }, true),
            (Entry::Shm { descriptor: 3, mode: SHM_MODE_MAX + 1 }, false),
            (Entry::Read { descriptor: 3 }, true),
        ] {
            assert_eq!(entry.is_sound(), sound, "{entry:?}");
            let mut room = [0u8; 32];
            let back = entry.encode(&mut room).and_then(|n| Entry::decode(&room[..n]));
            assert_eq!(back.as_ref() == Some(&entry), sound, "is_sound agrees with a round trip: {entry:?}");
        }
        // with_descriptor: every kind keeps the rest of itself.
        for entry in ok.iter().cloned() {
            let moved = entry.clone().with_descriptor(5);
            assert_eq!(moved.descriptor(), 5);
            assert_eq!(moved.with_descriptor(0), entry);
        }
        assert_eq!(Entry::Mount { path: "/" }.with_descriptor(5), Entry::Mount { path: "/" });
        assert_eq!(Entry::Mask { mask: 1 }.with_descriptor(5), Entry::Mask { mask: 1 });
        // A batch inside a record is not an entry.
        let crafted = [RIGHTS, 1, 7, 0, 0, BATCH, 1, 2, 0, 3, READ];
        let back: Vec<Option<Entry>> = Rights::decode(&crafted, 1).unwrap().entries().collect();
        assert_eq!(back.as_slice(), &[None]);
        // An entry longer than a length field holds is not made.
        let long = [b'/'; 70_000];
        let path = core::str::from_utf8(&long).unwrap();
        let mut huge = std::vec![0u8; 80_000];
        assert_eq!(Rights::encode(&[Entry::File { descriptor: 0, flags: 0, offset: 0, path }], b"", &mut huge), None);
    }

    /// K100: a run request may carry a group of processes - still an
    /// image or a built-in program, its group startup::GROUP in `flags`;
    /// and startup's GROUP moves no other startup handle.
    #[test]
    fn a_run_with_a_group_is_still_a_program() {
        use super::init::*;
        let run = Run { kind: BUILT_IN | LOG, flags: super::startup::GROUP as u16, name: "hello", directory: "", file: "", arguments: b"" };
        let mut out = [0u8; 64];
        let n = run.encode(&mut out).unwrap();
        let back = Run::decode(&out[..n]).unwrap();
        assert_eq!(back.what(), BUILT_IN);
        assert!(back.has_group() && back.may_log() && !back.has_descriptors());
        use super::startup;
        let all = startup::HANDLES | startup::GROUP;
        assert_eq!(startup::index(all, startup::DESCRIPTORS), Some(6));
        assert_eq!(startup::index(all, startup::GROUP), None, "GROUP's handle is the last, not by index");
    }

    /// K100 with every other request bit: a group (startup::GROUP, in
    /// `flags`) and each set of `kind`'s request bits decode to the same
    /// request - the group seen only by `has_group`, the bits only by
    /// theirs, the kind the same. And a group uses no bit of `kind`:
    /// 0x04 and 0x08 are J57's EXEC and K262's STOPPED, on their own
    /// branches. Merged with them, they go in `BITS` and their checks
    /// below (docs/merge-plans/sched.md says how).
    #[test]
    fn a_group_and_every_request_bit_decode_together() {
        use super::init::*;
        use super::startup;
        const BITS: [u8; 4] = [REPLY, ENVIRONMENT, DESCRIPTORS, LOG];
        let mut message = [0u8; 64];
        for what in [BUILT_IN, IMAGE] {
            for set in 0..1u32 << BITS.len() {
                let bits = (0..BITS.len()).filter(|n| set & 1 << n != 0).fold(0, |all, n| all | BITS[n]);
                for group in [false, true] {
                    for handles in [0, startup::STDOUT | startup::STDIN, startup::KEYBOARD - 1] {
                        let flags = (handles | if group { startup::GROUP } else { 0 }) as u16;
                        // An environment needs its arguments' length: none.
                        let arguments: &[u8] = if bits & ENVIRONMENT != 0 { b"\0\0" } else { b"" };
                        let run = Run { kind: what | bits, flags, name: "hello", directory: "", file: "", arguments };
                        let n = run.encode(&mut message).unwrap();
                        assert_eq!(message[0] & 0x0C, 0, "a group takes no bit of kind");
                        let back = Run::decode(&message[..n]).unwrap_or_else(|| panic!("kind {:#x} flags {flags:#x}", what | bits));
                        assert_eq!((back.kind, back.flags, back.what()), (what | bits, flags, what));
                        assert_eq!(back.has_group(), group);
                        assert_eq!(back.replies_apart(), bits & REPLY != 0);
                        assert_eq!(back.has_descriptors(), bits & DESCRIPTORS != 0);
                        assert_eq!(back.may_log(), bits & LOG != 0);
                        assert_eq!(u64::from(back.flags) & startup::HANDLES, handles, "the handles' bits as sent");
                    }
                }
            }
        }
    }

    #[test]
    fn a_stopped_run_is_still_what_it_starts_and_says_so() {
        use super::init::*;
        // STOPPED is a bit no other kind uses, and changes nothing else.
        for other in [BUILT_IN, IMAGE, REPLY, ENVIRONMENT, DESCRIPTORS, LOG] {
            assert_eq!(STOPPED & other, 0);
        }
        let run = Run { kind: IMAGE | REPLY | STOPPED, flags: 0, name: "debugee", directory: "", file: "/debugee", arguments: b"" };
        let mut out = [0u8; 64];
        let n = run.encode(&mut out).unwrap();
        let back = Run::decode(&out[..n]).unwrap();
        assert_eq!(back.what(), IMAGE);
        assert!(back.stopped() && back.replies_apart() && !back.may_log());
        let built_in = Run { kind: BUILT_IN | STOPPED, file: "", ..run };
        let n = built_in.encode(&mut out).unwrap();
        assert_eq!(Run::decode(&out[..n]).unwrap().what(), BUILT_IN);
        let plain = Run { kind: IMAGE, ..run };
        let n = plain.encode(&mut out).unwrap();
        assert!(!Run::decode(&out[..n]).unwrap().stopped());
        // STOPPED alone is no kind.
        let none = Run { kind: STOPPED, ..run };
        let n = none.encode(&mut out).unwrap();
        assert!(Run::decode(&out[..n]).is_none());
        // And the kernel's bit is one no handle count reaches.
        assert!(crate::SPAWN_STOPPED > crate::SPAWN_HANDLES_MAX);
        assert_eq!(crate::SPAWN_STOPPED & crate::SPAWN_HANDLES_MAX, 0);
    }

    /// K45: the system bit is past every handle count and apart from the
    /// debugger's; the wait's options and events are distinct.
    /// port_bind takes its `what` from `wait`'s kinds and `port::UNBIND`:
    /// each must be its own (k45-shell-1 first gave JOB UNBIND's 2).
    #[test]
    fn wait_kinds_and_unbind_are_each_their_own() {
        let kinds = [crate::wait::READY, crate::wait::WRITABLE, crate::wait::JOB, crate::port::UNBIND];
        for (n, a) in kinds.iter().enumerate() {
            for b in &kinds[n + 1..] {
                assert_ne!(a, b);
            }
        }
    }

    #[test]
    fn job_controls_bits_are_their_own() {
        use crate::wait_events::*;
        assert!(crate::SPAWN_SYSTEM > crate::SPAWN_HANDLES_MAX);
        assert_eq!(crate::SPAWN_SYSTEM & (crate::SPAWN_STOPPED | crate::SPAWN_HANDLES_MAX), 0);
        assert_eq!(STOPPED & CONTINUED, 0);
        assert_eq!(OPTIONS, STOPPED | CONTINUED);
        assert_eq!(NOHANG, 4);
        assert_eq!(NOHANG & OPTIONS, 0);
        assert_eq!(ALL, STOPPED | CONTINUED | NOHANG);
        let events = [ENDED, STOPPED_EVENT, CONTINUED_EVENT];
        assert!(events.iter().enumerate().all(|(n, e)| !events[n + 1..].contains(e)));
        assert_eq!(OUT_WORDS, 2);
        // Through the words and back: a negative exit code too.
        for event in [Event::Ended(-1119), Event::Ended(0), Event::Stopped(crate::signal::SIGTSTP), Event::Continued] {
            assert_eq!(Event::from_words(event.to_words()), Some(event));
        }
        assert_eq!(Event::from_words([7, 0]), None);
    }

    #[test]
    fn a_run_with_descriptors_is_still_an_image() {
        use super::init::*;
        let run = Run { kind: IMAGE | REPLY | DESCRIPTORS, flags: 0, name: "cat", directory: "", file: "/cat", arguments: b"" };
        let mut out = [0u8; 64];
        let n = run.encode(&mut out).unwrap();
        let back = Run::decode(&out[..n]).unwrap();
        assert_eq!(back.what(), IMAGE);
        assert!(back.has_descriptors() && back.replies_apart());
        let plain = Run { kind: IMAGE, ..run };
        let n = plain.encode(&mut out).unwrap();
        assert!(!Run::decode(&out[..n]).unwrap().has_descriptors());
    }

    /// An exec's request (J57) is a run request with EXEC added: what
    /// libc's spawn sends for an exec (BUILT_IN or IMAGE, REPLY,
    /// DESCRIPTORS, ENVIRONMENT as for a spawn) must decode, as what it
    /// is, its ticket's flag kept. j57-6: decode did not take EXEC off,
    /// so every exec's request came back None - found by the test night's
    /// trial merge (Track A's GROUP, Track D's STOPPED: each decode takes
    /// its own off).
    #[test]
    fn an_exec_request_decodes_as_what_it_is() {
        use super::init::*;
        for what in [BUILT_IN, IMAGE] {
            for extra in [0, REPLY, DESCRIPTORS, REPLY | DESCRIPTORS | LOG] {
                let run = Run { kind: what | EXEC | extra, flags: 0, name: "sh", directory: "/", file: "/bin/sh", arguments: b"" };
                let mut out = [0u8; 64];
                let n = run.encode(&mut out).unwrap();
                let back = Run::decode(&out[..n]).expect("an exec's request decodes");
                assert_eq!(back.what(), what);
                assert!(back.is_exec());
                assert_eq!(back.has_descriptors(), extra & DESCRIPTORS != 0);
            }
        }
        // A kind that is neither, with EXEC, is still refused.
        let bad = Run { kind: EXEC | 3, flags: 0, name: "sh", directory: "", file: "", arguments: b"" };
        let mut out = [0u8; 64];
        let n = bad.encode(&mut out).unwrap();
        assert!(Run::decode(&out[..n]).is_none());
    }


    /// ENDS_WITH_ASKER (map-limit-1, K300): a bit of `flags` no startup
    /// flag and no other request bit has; it decodes, alone and beside
    /// the others.
    #[test]
    fn ends_with_asker_is_a_bit_of_its_own() {
        use super::init::*;
        use super::startup;
        let taken = startup::HANDLES | startup::KEYBOARD | startup::SCREEN | startup::LOG | startup::GROUP | startup::ERROR_ELSEWHERE | startup::EXEC;
        assert_eq!(u64::from(ENDS_WITH_ASKER) & taken, 0);
        assert_eq!(ENDS_WITH_ASKER & (SHELL | CARRY_CODE), 0);
        for flags in [ENDS_WITH_ASKER, ENDS_WITH_ASKER | SHELL | CARRY_CODE | startup::GROUP as u16, SHELL] {
            let run = Run { kind: IMAGE | REPLY, flags, name: "pdfrender", directory: "", file: "/bin/pdfrender", arguments: b"" };
            let mut out = [0u8; 64];
            let n = run.encode(&mut out).unwrap();
            let back = Run::decode(&out[..n]).expect("decodes");
            assert_eq!(back.ends_with_asker(), flags & ENDS_WITH_ASKER != 0);
            assert_eq!(back.for_shell(), flags & SHELL != 0);
        }
    }

    /// SHELL (night-c1) is a bit of `flags` that no startup flag has: it
    /// decodes, and is read beside GROUP, the other bit past the first
    /// byte, each alone.
    #[test]
    fn a_shells_request_says_so_and_nothing_else() {
        use super::init::*;
        use super::startup;
        let taken = startup::HANDLES | startup::KEYBOARD | startup::SCREEN | startup::LOG | startup::GROUP | startup::EXEC;
        assert_eq!(u64::from(SHELL) & taken, 0);
        for (flags, shell, group) in [(0, false, false), (SHELL, true, false), (startup::GROUP as u16, false, true), (SHELL | startup::GROUP as u16, true, true)] {
            let run = Run { kind: IMAGE | REPLY, flags, name: "ls", directory: "", file: "/bin/ls", arguments: b"" };
            let mut out = [0u8; 64];
            let n = run.encode(&mut out).unwrap();
            let back = Run::decode(&out[..n]).expect("decodes");
            assert_eq!((back.for_shell(), back.has_group(), back.replies_apart()), (shell, group, true));
        }
    }

    /// EXEC (J57, 0x04) and STOPPED (Track D's, 0x08) side by side
    /// (debug-kernel-2-j57): each decodes, `what` takes both off, and
    /// each reads only its own bit.
    #[test]
    fn exec_and_stopped_are_two_flags_each_read_alone() {
        use super::init::*;
        assert_eq!(EXEC & STOPPED, 0);
        for (extra, exec, stopped) in [(0, false, false), (EXEC, true, false), (STOPPED, false, true), (EXEC | STOPPED, true, true)] {
            let run = Run { kind: IMAGE | REPLY | extra, flags: 0, name: "sh", directory: "/", file: "/bin/sh", arguments: b"" };
            let mut out = [0u8; 64];
            let n = run.encode(&mut out).unwrap();
            let back = Run::decode(&out[..n]).expect("decodes");
            assert_eq!(back.what(), IMAGE);
            assert_eq!(back.is_exec(), exec);
            assert_eq!(back.stopped(), stopped);
        }
    }

    #[test]
    fn a_touch_message_goes_there_and_back() {
        use crate::display::{self, Touch, ABSOLUTE_MAX, TOUCH_MAX};
        // No finger: the end of a touch, the kind byte alone.
        let (message, n) = Touch::default().to_message();
        assert_eq!(&message[..n], &[display::TOUCH]);
        assert_eq!(Touch::from_message(&message[..n]), Some(Touch::default()));
        let mut two = Touch::default();
        assert!(two.push(7, 0, ABSOLUTE_MAX));
        assert!(two.push(200, -5, ABSOLUTE_MAX + 9), "clamped to the edges");
        assert_eq!(two.contacts()[1], display::Contact { id: 200, x: 0, y: ABSOLUTE_MAX as u16 });
        let (message, n) = two.to_message();
        assert_eq!(n, 11);
        assert_eq!(&message[..6], &[display::TOUCH, 7, 0, 0, 0xFF, 0x7F]);
        assert_eq!(Touch::from_message(&message[..n]), Some(two));
        // Full: the eleventh finger is left out.
        let mut full = Touch::default();
        for id in 0..TOUCH_MAX as u8 {
            assert!(full.push(id, 1, 2));
        }
        assert!(!full.push(99, 1, 2));
        let (message, n) = full.to_message();
        assert_eq!(n, Touch::SIZE_MAX);
        assert_eq!(Touch::from_message(&message[..n]), Some(full));
        // Refused: a broken finger, too many, out of range, a number twice,
        // another kind.
        assert_eq!(Touch::from_message(&message[..n - 1]), None);
        let mut eleven = [0u8; Touch::SIZE_MAX + 5];
        eleven[..n].copy_from_slice(&message[..n]);
        eleven[n] = 50;
        assert_eq!(Touch::from_message(&eleven), None);
        assert_eq!(Touch::from_message(&[display::TOUCH, 1, 0x00, 0x80, 0, 0]), None);
        assert_eq!(Touch::from_message(&[display::TOUCH, 1, 0, 0, 0, 0, 1, 5, 0, 5, 0]), None);
        assert_eq!(Touch::from_message(&[display::POINTER, 1, 0, 0, 0, 0]), None);
        assert_eq!(Touch::from_message(&[]), None);
    }

    #[test]
    fn a_pointer_message_goes_there_and_back() {
        use crate::display::{self, Pointer, ABSOLUTE_MAX};
        for pointer in [
            Pointer { absolute: false, x: -256, y: 255, buttons: 1, wheel: 0 },
            Pointer { absolute: false, x: i32::MIN, y: i32::MAX, buttons: 0x1F, wheel: -128 },
            Pointer { absolute: true, x: 0, y: ABSOLUTE_MAX, buttons: 0, wheel: 0 },
        ] {
            let message = pointer.to_message();
            assert_eq!(message[0], display::POINTER);
            assert_eq!(Pointer::from_message(&message), Some(pointer));
        }
        let good = Pointer { absolute: true, x: 5, y: 6, buttons: 2, wheel: 0 }.to_message();
        assert_eq!(Pointer::from_message(&good[..Pointer::SIZE - 1]), None);
        let mut longer = [0u8; Pointer::SIZE + 1];
        longer[..Pointer::SIZE].copy_from_slice(&good);
        assert_eq!(Pointer::from_message(&longer), None);
        let mut wrong = good;
        wrong[0] = display::TEXT;
        assert_eq!(Pointer::from_message(&wrong), None);
        let mut wrong = good;
        wrong[1] = 2;
        assert_eq!(Pointer::from_message(&wrong), None);
        // Absolute, and off the range: refused. Relative: any number.
        let outside = Pointer { absolute: true, x: ABSOLUTE_MAX + 1, y: 0, buttons: 0, wheel: 0 }.to_message();
        assert_eq!(Pointer::from_message(&outside), None);
        let outside = Pointer { absolute: true, x: 0, y: -1, buttons: 0, wheel: 0 }.to_message();
        assert_eq!(Pointer::from_message(&outside), None);
    }

    // K42's KEY message, byte for byte as display.rs reads it (KEY, the
    // code u16 LE, 1 down / 0 up). The night run's coverage floor found
    // it untested (kernel/abi 86.6% < 87%, 2026-11-28).
    #[test]
    fn a_key_message_is_its_code_and_whether_down() {
        use crate::display::{key_message, KEY, KEY_SIZE};
        assert_eq!(key_message(42, true), [KEY, 42, 0, 1]);
        assert_eq!(key_message(29, false), [KEY, 29, 0, 0]);
        // Codes past 255 (KEY_OK is 352): the high byte second.
        assert_eq!(key_message(0x0160, true), [KEY, 0x60, 0x01, 1]);
        assert_eq!(key_message(u16::MAX, false), [KEY, 0xFF, 0xFF, 0]);
        for (code, down) in [(0u16, false), (30, true), (0x1234, true), (u16::MAX, true)] {
            let message = key_message(code, down);
            assert_eq!(message.len(), KEY_SIZE);
            assert_eq!(message[0], KEY);
            assert!(message[3] <= 1);
            assert_eq!(u16::from_le_bytes([message[1], message[2]]), code);
            assert_eq!(message[3] == 1, down);
            // Never the drivers' start (K285).
            assert_ne!(message, crate::display::keys_up_message());
        }
        // KEYS_UP: a KEY of code 0 whose last byte no key has.
        assert_eq!(crate::display::keys_up_message(), [KEY, 0, 0, crate::display::KEYS_UP]);
    }

    // K285's KEY with its driver: the four-byte form, then the driver.
    #[test]
    fn a_key_from_message_is_the_key_then_its_driver() {
        use crate::display::{key_from_message, key_message, keys_up_from_message, keys_up_message, KEY_FROM_BLUETOOTH, KEY_FROM_PS2, KEY_FROM_SIZE, KEY_FROM_USB, KEY_FROM_VIRTIO, KEY_SOURCES};
        assert_eq!(key_from_message(0x0160, true, KEY_FROM_USB), [crate::display::KEY, 0x60, 0x01, 1, 3]);
        for source in [KEY_FROM_PS2, KEY_FROM_VIRTIO, KEY_FROM_USB, KEY_FROM_BLUETOOTH] {
            assert!(source != 0 && usize::from(source) < KEY_SOURCES);
            for (code, down) in [(0u16, false), (30, true), (u16::MAX, true)] {
                let message = key_from_message(code, down, source);
                assert_eq!(message.len(), KEY_FROM_SIZE);
                assert_eq!(message[..4], key_message(code, down));
                assert_eq!(message[4], source);
            }
            assert_eq!(keys_up_from_message(source)[..4], keys_up_message());
            assert_eq!(keys_up_from_message(source)[4], source);
        }
        // Four numbers, all different.
        let all = [KEY_FROM_PS2, KEY_FROM_VIRTIO, KEY_FROM_USB, KEY_FROM_BLUETOOTH];
        for (i, a) in all.iter().enumerate() {
            assert!(!all[i + 1..].contains(a));
        }
    }

    #[test]
    fn a_layout_message_is_its_name() {
        use crate::display::{layout_message, LAYOUT, LAYOUT_NAME_MAX};
        let (message, n) = layout_message(b"dvorak").unwrap();
        assert_eq!(&message[..n], b"\x08dvorak");
        assert_eq!(message[0], LAYOUT);
        let longest = [b'x'; LAYOUT_NAME_MAX];
        assert_eq!(layout_message(&longest).unwrap().1, 1 + LAYOUT_NAME_MAX);
        assert_eq!(layout_message(&[b'x'; LAYOUT_NAME_MAX + 1]), None);
        assert_eq!(layout_message(b""), None);
        assert_eq!(layout_message("\u{e9}".as_bytes()), None);
    }

    #[test]
    fn a_size_answer_goes_there_and_back() {
        use crate::display::{size_answer, size_of_answer, SIZE};
        let answer = size_answer(81, 31);
        assert_eq!(answer, [SIZE, 81, 0, 31, 0]);
        assert_eq!(size_of_answer(&answer), Some((81, 31)));
        assert_eq!(size_of_answer(&size_answer(300, 2)), Some((300, 2)));
        assert_eq!(size_of_answer(&answer[..4]), None);
        assert_eq!(size_of_answer(&[SIZE + 1, 81, 0, 31, 0]), None);
    }

    /// k45-tty-1: MODE's long form carries the characters; the short
    /// form means the defaults; any other size is not MODE.
    #[test]
    fn a_mode_message_carries_its_characters() {
        use crate::display::{mode_message, mode_of_message, CHARS, CHARS_DEFAULT, CHAR_INTR, CHAR_TIME, MODE, MODE_DEFAULT, MODE_LONG};
        let mut chars = CHARS_DEFAULT;
        chars[CHAR_INTR] = 0x18;
        chars[CHAR_TIME] = 5;
        let message = mode_message(MODE_DEFAULT, &chars);
        assert_eq!(message.len(), MODE_LONG);
        assert_eq!(message[..2], [MODE, MODE_DEFAULT]);
        assert_eq!(mode_of_message(&message), Some((MODE_DEFAULT, chars)));
        assert_eq!(mode_of_message(&[MODE, 0]), Some((0, CHARS_DEFAULT)));
        assert_eq!(mode_of_message(&message[..MODE_LONG - 1]), None);
        let mut longer = [0u8; MODE_LONG + 1];
        longer[..MODE_LONG].copy_from_slice(&message);
        assert_eq!(mode_of_message(&longer), None, "a MODE message one byte too long");
        assert_eq!(mode_of_message(&[MODE]), None);
        let mut other = message;
        other[0] = MODE + 1;
        assert_eq!(mode_of_message(&other), None);
        assert_eq!(CHARS_DEFAULT.len(), CHARS);
        // Reads are timed outside the canonical mode, unless VMIN 1 VTIME 0.
        use crate::display::{timed_read, CHAR_MIN, MODE_CANONICAL, MODE_SIGNALS};
        assert_eq!(timed_read(MODE_DEFAULT, &chars), None);
        assert_eq!(timed_read(MODE_SIGNALS, &chars), Some((1, 5)));
        assert_eq!(timed_read(0, &CHARS_DEFAULT), None);
        let mut polled = CHARS_DEFAULT;
        polled[CHAR_MIN] = 0;
        assert_eq!(timed_read(0, &polled), Some((0, 0)));
        assert_eq!(timed_read(MODE_CANONICAL, &polled), None);
        // A terminal tells its shell the long form (MODE_TOLD), only it.
        use crate::stream::{mode_told, mode_told_message};
        assert_eq!(mode_told(&mode_told_message(&message)), Some(message));
        assert_eq!(mode_told(&mode_told_message(&message)[..MODE_LONG]), None);
        assert_eq!(mode_told(b"\0mode\0\x10\x07"), None);
        assert_eq!(mode_told(&message), None);
        // The words are what the default keys are.
        use crate::stream::{is_word, END, INTERRUPT, QUIT, SUSPEND};
        assert_eq!([CHARS_DEFAULT[0], CHARS_DEFAULT[1], CHARS_DEFAULT[5], CHARS_DEFAULT[4]], [INTERRUPT, QUIT, SUSPEND, END]);
        assert!(is_word(0x03) && is_word(0x1c) && is_word(0x1a) && is_word(0x04) && !is_word(0x18) && !is_word(b'a'));
    }

    #[test]
    fn a_crash_request_carries_its_count() {
        use crate::block::{crash_count, crash_request, CRASH, CRASH_MAX, REQUEST_SIZE, STALL};
        let request = crash_request(5).unwrap();
        assert_eq!(request[0], CRASH);
        assert_eq!(crash_count(&request), Some(5));
        assert_eq!(crash_count(&crash_request(CRASH_MAX).unwrap()), Some(CRASH_MAX));
        assert_eq!(crash_request(0), None);
        assert_eq!(crash_request(CRASH_MAX + 1), None);
        // Not a CRASH, the wrong length, or a count out of range: none.
        let mut stall = request;
        stall[0] = STALL;
        assert_eq!(crash_count(&stall), None);
        assert_eq!(crash_count(&request[..REQUEST_SIZE - 1]), None);
        let mut zero = request;
        zero[1..].copy_from_slice(&0u64.to_le_bytes());
        assert_eq!(crash_count(&zero), None);
    }

    #[test]
    fn a_nic_crash_request_carries_its_count() {
        use crate::nic::{crash_count, crash_request, CRASH, CRASH_MAX, STALL};
        let request = crash_request(300).unwrap();
        assert_eq!(request[0], CRASH);
        assert_eq!(crash_count(&request), Some(300));
        assert_eq!(crash_count(&crash_request(CRASH_MAX).unwrap()), Some(CRASH_MAX));
        assert_eq!(crash_request(0), None);
        assert_eq!(crash_request(CRASH_MAX + 1), None);
        let mut stall = request;
        stall[0] = STALL;
        assert_eq!(crash_count(&stall), None);
        assert_eq!(crash_count(&request[..8]), None);
    }

    #[test]
    fn power_info_survives_the_trip_through_bytes() {
        use crate::{power, PowerInfo};
        let info = PowerInfo {
            kind: power::ACPI,
            dsdt: 0x1_FFE0_0040,
            dsdt_length: 0x1F3A,
            pm1a_control: 0x604,
            pm1b_control: 0,
            pm1_control_length: 2,
            smi_command: 0xB2,
            acpi_enable: 0xF1,
            reset_port: 0xCF9,
            reset_value: 0x0F,
            reset_from_fadt: true,
            pm1a_event: 0x600,
            pm1b_event: 0,
            pm1_event_length: 4,
            sci: 9,
            ssdts: 3,
            ec_data: 0x62,
            ec_command: 0x66,
            gpe0_block: 0,
            gpe0_length: 0,
            gpe1_block: 0x6A0,
            gpe1_length: 4,
            gpe1_base: 0x40,
        };
        assert_eq!(PowerInfo::from_bytes(&info.to_bytes()), Some(info));
        let info = PowerInfo { gpe1_block: 0, gpe1_length: 0, gpe1_base: 0, ..info };
        assert_eq!(PowerInfo::from_bytes(&info.to_bytes()), Some(info));
        // QEMU's: PM1a events 0x600-0x603 and control 0x604-0x605 touch,
        // one range; the EC's two ports apart; GPE0 at 0x620.
        let info = PowerInfo { gpe0_block: 0x620, gpe0_length: 16, ..info };
        let (ranges, n) = info.port_ranges();
        assert_eq!(&ranges[..n], &[(0x62, 0x63), (0x66, 0x67), (0xB2, 0xB3), (0x600, 0x606), (0x620, 0x630), (0xCF9, 0xCFA)]);
        assert_eq!(info.handles(), 8, "the tables, 6 port ranges, the SCI");
        // A typical Intel laptop: PMBASE 0x1800 (PM1 events, control),
        // a PCH's GPE0 at 0x1880 (32 bytes), SMI 0xB2, reset 0xCF9, the
        // EC: the tables, PM1, GPE0, SMI, reset, EC data, EC command,
        // the SCI - 8, a message's limit, with nothing to spare.
        let laptop = PowerInfo { pm1a_event: 0x1800, pm1a_control: 0x1804, gpe0_block: 0x1880, gpe0_length: 32, ..info };
        assert_eq!(laptop.port_ranges().1, 6);
        assert_eq!(laptop.handles(), 8);
        assert!(laptop.handles() <= crate::MESSAGE_HANDLES_MAX as usize);
        assert_eq!(PowerInfo { ec_data: 0, ec_command: 0, ..laptop }.handles(), 6);
        let info = PowerInfo { ec_data: 0, ec_command: 0, gpe0_block: 0, gpe0_length: 0, ..info };
        assert_eq!(PowerInfo { ssdts: 40, ..info }.handles(), 5, "one object however many SSDTs");
        let info = PowerInfo { ssdts: 0, ..info };
        assert_eq!(info.handles(), 5, "the tables, SMI, PM1a events and control, reset, the SCI");
        let info = PowerInfo { sci: 0, ..info };
        assert_eq!(info.handles(), 4, "DSDT, PM1a, SMI, reset");
        assert_eq!(PowerInfo { pm1b_control: 0x704, smi_command: 0, ..info }.handles(), 4);
        assert_eq!(PowerInfo { kind: power::PSCI, ..PowerInfo::default() }.handles(), 1);
        assert_eq!(PowerInfo::from_bytes(&[0; PowerInfo::SIZE + 1]), None);
    }

    #[test]
    fn a_pci_device_survives_the_trip_through_bytes() {
        use super::{MmioDeviceInfo, PciDeviceInfo};
        // Every field different, and bigger than a byte where it can
        // be, so that swapped or cut-off ones would show.
        let info = PciDeviceInfo {
            bus: 1,
            device: 2,
            function: 3,
            vendor_id: 0x8086,
            device_id: 0x2922,
            io_base: 0xC040,
            io_size: 0x20,
            dma_physical: 0x1122_3344_5566_7000,
            dma_size: 0x2_1000,
            msix: true,
            class: 0x01,
            subclass: 0x06,
            interface: 0x01,
            registers: 0x0000_0012_FEBD_1000,
            registers_size: 0x1000,
            msi: true,
        };
        let bytes = info.to_bytes();
        assert_eq!(PciDeviceInfo::from_bytes(&bytes), Some(info));
        assert!(info.registers_in_memory());
        assert!(!PciDeviceInfo { registers_size: 0, ..info }.registers_in_memory());
        for flags in [(false, false), (true, false), (false, true)] {
            let one = PciDeviceInfo { msix: flags.0, msi: flags.1, ..info };
            assert_eq!(PciDeviceInfo::from_bytes(&one.to_bytes()), Some(one));
        }
        assert_eq!(PciDeviceInfo::from_bytes(&bytes[..47]), None);
        assert_ne!(PciDeviceInfo::SIZE, MmioDeviceInfo::SIZE, "drivers tell them apart by length");
    }

    #[test]
    fn a_memory_mapped_device_survives_the_trip_through_bytes() {
        use super::{MmioDeviceInfo, PciDeviceInfo};
        // Every field different, and bigger than a byte where it can
        // be, so that swapped or cut-off ones would show.
        let info = MmioDeviceInfo {
            device: 0x0102_0304,
            version: 0x0506_0708,
            registers: 0x1122_3344_0a00_3e00,
            registers_size: 0x200,
            dma_physical: 0x5566_7788_99aa_b000,
            dma_size: 0x1_0000,
            interrupt: true,
        };
        let bytes = info.to_bytes();
        assert_eq!(MmioDeviceInfo::from_bytes(&bytes), Some(info));
        assert_eq!(info.offset_in_page(4096), 0xe00);
        // In the machine's page: 16 and 64 KiB (k161-pagesize-2).
        assert_eq!(info.offset_in_page(16384), 0x3e00);
        assert_eq!(info.offset_in_page(65536), 0x3e00);
        let high = MmioDeviceInfo { registers: 0x0a01_7200, ..info };
        assert_eq!(high.offset_in_page(4096), 0x200);
        assert_eq!(high.offset_in_page(16384), 0x3200);
        assert_eq!(high.offset_in_page(65536), 0x7200);
        assert_eq!(high.offset_in_page(0), 0x200);
        assert_eq!(high.offset_in_page(12288), 0x200);
        // A wrong length is no description at all - and a PCI one is a
        // wrong length, which is how a driver tells the two apart.
        assert_eq!(MmioDeviceInfo::from_bytes(&bytes[..36]), None);
        assert_eq!(MmioDeviceInfo::from_bytes(&[0; PciDeviceInfo::SIZE]), None);
        assert_eq!(PciDeviceInfo::from_bytes(&bytes), None);
        let off = MmioDeviceInfo { interrupt: false, ..info };
        assert_eq!(MmioDeviceInfo::from_bytes(&off.to_bytes()), Some(off));
    }

    #[test]
    fn system_info_survives_the_trip_through_words() {
        // Every field different, so that two swapped ones would show.
        use super::SystemInfo;
        let info = SystemInfo {
            ticks: 1,
            ticks_per_second: 2,
            frames_total: 3,
            frames_free: 4,
            heap_used: 5,
            heap_total: 6,
            processes: 7,
            threads: 8,
            channels: 9,
            cpus: 10,
            busy_ticks: 11,
        };
        let words = info.to_words();
        assert_eq!(words, [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]);
        assert_eq!(SystemInfo::from_words(words), info);
    }

    use super::init::{Run, BUILT_IN, IMAGE, REPLY};

    #[test]
    fn a_launch_names_a_program_and_typing_is_not_one() {
        assert_eq!(super::stream::launched(b"\0launch\0terminal"), Some("terminal"));
        assert_eq!(super::stream::launched(b"\0launch\0my-app2"), Some("my-app2"));
        assert_eq!(super::stream::launched(b"terminal\n"), None, "a typed line");
        assert_eq!(super::stream::launched(b"\0launch\0"), None, "no name");
        assert_eq!(super::stream::launched(b"\0launch\0rm -rf"), None, "a name is one word");
        assert_eq!(super::stream::launched(b"\0launch\0a/b"), None);
        let long = [super::stream::LAUNCH, &[b'a'; super::stream::LAUNCH_NAME_MAX + 1][..]].concat();
        assert_eq!(super::stream::launched(&long), None);
    }

    #[test]
    fn a_launch_in_a_terminal_is_one_and_never_a_plain_launch() {
        assert_eq!(super::stream::launched_in_terminal(b"\0launch\0+wordgrinder"), Some("wordgrinder"));
        assert_eq!(super::stream::launched(b"\0launch\0+wordgrinder"), None, "not a plain launch");
        assert_eq!(super::stream::launched_in_terminal(b"\0launch\0wordgrinder"), None, "a plain launch");
        assert_eq!(super::stream::launched_in_terminal(b"\0launch\0+"), None, "no name");
        assert_eq!(super::stream::launched_in_terminal(b"\0launch\0++sc"), None);
        assert_eq!(super::stream::launched_in_terminal(b"\0launch\0+sc; rm"), None, "one word");
        let long = [super::stream::LAUNCH, b"+", &[b'a'; super::stream::LAUNCH_NAME_MAX + 1][..]].concat();
        assert_eq!(super::stream::launched_in_terminal(&long), None);
    }

    #[test]
    fn a_desktop_launch_names_one_of_its_words() {
        assert_eq!(super::stream::desktop_asked(b"\0launch\0!poweroff"), Some("poweroff"));
        assert_eq!(super::stream::desktop_asked(b"\0launch\0!reboot"), Some("reboot"));
        assert_eq!(super::stream::desktop_asked(b"\0launch\0!suspend"), Some("suspend"));
        assert_eq!(super::stream::desktop_asked(b"\0launch\0!wallpaper"), Some("wallpaper"));
        assert_eq!(super::stream::desktop_asked(b"\0launch\0!ls"), None, "no other command");
        assert_eq!(super::stream::desktop_asked(b"\0launch\0!poweroff "), None);
        assert_eq!(super::stream::desktop_asked(b"\0launch\0!wallpaper /x.png"), None, "no argument");
        assert_eq!(super::stream::desktop_asked(b"\0launch\0poweroff"), None, "a plain launch");
        assert_eq!(super::stream::desktop_asked(b"!poweroff\n"), None, "typed");
        // Neither a plain launch, nor one in a terminal, nor a path.
        assert_eq!(super::stream::launched(b"\0launch\0!poweroff"), None);
        assert_eq!(super::stream::launched_in_terminal(b"\0launch\0!poweroff"), None);
        assert_eq!(super::stream::launched_path(b"\0launch\0!poweroff"), None);
    }

    #[test]
    fn a_path_launch_is_an_absolute_path_that_fits_the_terminals_message() {
        assert_eq!(super::stream::launched_path(b"\0launch\0/Samples"), Some("/Samples"));
        assert_eq!(super::stream::launched_path(b"\0launch\0/Samples/Pictures/lake.png"), Some("/Samples/Pictures/lake.png"));
        assert_eq!(super::stream::launched_path(b"\0launch\0/"), None, "the root alone");
        assert_eq!(super::stream::launched_path(b"\0launch\0Samples"), None, "a program's name");
        assert_eq!(super::stream::launched_path(b"\0launch\0/a b"), None, "a blank");
        assert_eq!(super::stream::launched_path(b"\0launch\0/a'b"), None, "a quote");
        assert_eq!(super::stream::launched_path(b"\0open\0/Samples"), None, "an OPEN, not a LAUNCH");
        assert_eq!(super::stream::launched(b"\0launch\0/Samples"), None, "not a program");
        let fits = [super::stream::LAUNCH, b"/", &[b'a'; super::stream::LAUNCH_PATH_MAX - 1][..]].concat();
        assert!(super::stream::launched_path(&fits).is_some() && fits.len() <= 64);
        let long = [super::stream::LAUNCH, b"/", &[b'a'; super::stream::LAUNCH_PATH_MAX][..]].concat();
        assert_eq!(super::stream::launched_path(&long), None);
    }

    #[test]
    fn an_open_names_a_path_and_nothing_else() {
        assert_eq!(super::stream::opened(b"\0open\0/bin/ls"), Some("/bin/ls"));
        assert_eq!(super::stream::opened(b"\0open\0/a/(b)-c.png"), Some("/a/(b)-c.png"));
        assert_eq!(super::stream::opened(b"/bin/ls\n"), None, "a typed line");
        assert_eq!(super::stream::opened(b"\0open\0/"), None, "the root alone");
        assert_eq!(super::stream::opened(b"\0open\0bin/ls"), None, "not absolute");
        assert_eq!(super::stream::opened(b"\0open\0/a b"), None, "a blank");
        assert_eq!(super::stream::opened(b"\0open\0/a'b"), None, "a quote");
        assert_eq!(super::stream::opened(b"\0open\0/a\nrm"), None);
        let long = [super::stream::OPEN, b"/", &[b'a'; super::stream::OPEN_PATH_MAX][..]].concat();
        assert_eq!(super::stream::opened(&long), None);
    }

    #[test]
    fn arguments_round_trip() {
        let mut out = [0u8; 32];
        // The crate is no_std; its tests run on the host, where std
        // exists but has to be asked for by name.
        extern crate std;
        use std::vec::Vec;
        let decode = |bytes: &[u8]| -> Vec<Vec<u8>> { super::arguments::decode(bytes).map(<[u8]>::to_vec).collect() };
        let words = ["notes", "two  words", ""];
        let length = super::arguments::encode(words.into_iter(), &mut out).unwrap();
        assert_eq!(&out[..length], b"notes\0two  words\0\0");
        assert_eq!(decode(&out[..length]), [&b"notes"[..], b"two  words", b""]);
        // None, and one that is empty, are not the same.
        assert_eq!(super::arguments::encode([].into_iter(), &mut out), Some(0));
        assert!(decode(b"").is_empty());
        assert_eq!(super::arguments::encode([""].into_iter(), &mut out), Some(1));
        assert_eq!(decode(b"\0"), [b""]);
        // What does not fit, or cannot be told apart afterwards.
        assert_eq!(super::arguments::encode(["abc"].into_iter(), &mut [0u8; 3]), None);
        assert_eq!(super::arguments::encode(["abc"].into_iter(), &mut [0u8; 4]), Some(4));
        assert_eq!(super::arguments::encode(["a\0b"].into_iter(), &mut out), None);
        // A message cut short loses its last, unfinished argument.
        assert_eq!(decode(b"one\0tw"), [b"one"]);
    }

    #[test]
    fn a_run_request_round_trips() {
        let run = Run { kind: IMAGE, flags: 5, name: "cat", directory: "", file: "/cat", arguments: b"notes welcome" };
        let mut message = [0u8; 64];
        let length = run.encode(&mut message).unwrap();
        // The header (3), the texts' lengths (3), "cat", "/cat", the rest.
        assert_eq!(length, 3 + 3 + 3 + 4 + 13);
        let back = Run::decode(&message[..length]).unwrap();
        assert_eq!((back.kind, back.flags, back.name, back.arguments), (IMAGE, 5, "cat", &b"notes welcome"[..]));
        assert_eq!((back.directory, back.file), ("", "/cat"));
        // No arguments is not the same as no request.
        let length = Run { kind: BUILT_IN, flags: 0, name: "hello", directory: "", file: "", arguments: b"" }
            .encode(&mut message)
            .unwrap();
        let back = Run::decode(&message[..length]).unwrap();
        assert_eq!((back.name, back.file, back.arguments.len()), ("hello", "", 0));
    }

    #[test]
    fn a_run_request_may_carry_an_environment() {
        use super::init::{pack, Run, ENVIRONMENT, IMAGE, REPLY};
        let mut packed = [0u8; 64];
        let length = pack(b"x.c\0-o\0x\0", b"CC=tcc\0MAKEFLAGS=-s\0", &mut packed).unwrap();
        let run = Run { kind: IMAGE | REPLY | ENVIRONMENT, flags: 0, name: "make", directory: "", file: "/make", arguments: &packed[..length] };
        let mut message = [0u8; 128];
        let n = run.encode(&mut message).unwrap();
        let back = Run::decode(&message[..n]).unwrap();
        assert_eq!(back.what(), IMAGE);
        assert!(back.replies_apart());
        assert_eq!(back.parts(), (&b"x.c\0-o\0x\0"[..], &b"CC=tcc\0MAKEFLAGS=-s\0"[..]));
        // Without ENVIRONMENT, all of it is arguments, as before.
        let plain = Run { kind: IMAGE, flags: 0, name: "ls", directory: "", file: "/ls", arguments: b"a\0" };
        assert_eq!(plain.parts(), (&b"a\0"[..], &b""[..]));
        // A length that says more than there is: not a request.
        let bad = Run { kind: IMAGE | ENVIRONMENT, flags: 0, name: "ls", directory: "", file: "/ls", arguments: b"\x09\0ab" };
        let n = bad.encode(&mut message).unwrap();
        assert!(Run::decode(&message[..n]).is_none());
        assert!(pack(&[0; 40], b"", &mut [0u8; 16]).is_none(), "too big for the message");
    }

    #[test]
    fn a_run_request_may_ask_for_its_reply_apart() {
        let run = Run { kind: IMAGE | REPLY, flags: 0, name: "ld.lld", directory: "", file: "/ld.lld", arguments: b"" };
        let mut message = [0u8; 64];
        let length = run.encode(&mut message).unwrap();
        let back = Run::decode(&message[..length]).unwrap();
        assert_eq!((back.what(), back.replies_apart(), back.name), (IMAGE, true, "ld.lld"));
        let run = Run { kind: BUILT_IN, flags: 0, name: "hello", directory: "", file: "", arguments: b"" };
        let length = run.encode(&mut message).unwrap();
        let back = Run::decode(&message[..length]).unwrap();
        assert_eq!((back.what(), back.replies_apart()), (BUILT_IN, false));
        // REPLY alone is no kind.
        assert!(Run::decode(b"\x80\x00\x00\x03cat\x00\x00").is_none());
    }

    #[test]
    fn a_run_request_carries_the_directory() {
        let run = Run { kind: IMAGE, flags: 5, name: "cat", directory: "docs/notes", file: "/cat", arguments: b"today" };
        let mut message = [0u8; 64];
        let length = run.encode(&mut message).unwrap();
        assert_eq!(length, 3 + 3 + 3 + 10 + 4 + 5);
        let back = Run::decode(&message[..length]).unwrap();
        assert_eq!((back.name, back.directory, back.file, back.arguments), ("cat", "docs/notes", "/cat", &b"today"[..]));
        // A directory and no arguments: the two are not confused.
        let run = Run { kind: IMAGE, flags: 0, name: "ls", directory: "docs", file: "/ls", arguments: b"" };
        let length = run.encode(&mut message).unwrap();
        let back = Run::decode(&message[..length]).unwrap();
        assert_eq!((back.directory, back.file, back.arguments.len()), ("docs", "/ls", 0));
        // Longer than its length byte can say.
        let long = "d".repeat(256);
        let run = Run { kind: IMAGE, flags: 0, name: "ls", directory: &long, file: "", arguments: b"" };
        assert_eq!(run.encode(&mut [0u8; 512]), None);
        let run = Run { kind: IMAGE, flags: 0, name: "ls", directory: "", file: &long, arguments: b"" };
        assert_eq!(run.encode(&mut [0u8; 512]), None);
        // The file is where a path starting "tools/" leads, not a name
        // to be taken apart again: kept whole, as long as it fits.
        let run = Run { kind: IMAGE, flags: 0, name: "tools/given", directory: "docs", file: "/docs/tools/given", arguments: b"a\0" };
        let length = run.encode(&mut message).unwrap();
        let back = Run::decode(&message[..length]).unwrap();
        assert_eq!((back.name, back.file, back.arguments), ("tools/given", "/docs/tools/given", &b"a\0"[..]));
    }

    #[test]
    fn a_run_request_that_does_not_fit_is_refused() {
        let run = Run { kind: IMAGE, flags: 0, name: "cat", directory: "", file: "", arguments: b"notes" };
        assert_eq!(run.encode(&mut [0u8; 13]), None);
        assert_eq!(run.encode(&mut [0u8; 14]), Some(14));
        let long = "n".repeat(256);
        let run = Run { kind: IMAGE, flags: 0, name: &long, directory: "", file: "", arguments: b"" };
        assert_eq!(run.encode(&mut [0u8; 512]), None);
        // A request cut off before its file is no request.
        let mut message = [0u8; 64];
        let run = Run { kind: IMAGE, flags: 0, name: "cat", directory: "d", file: "/d/cat", arguments: b"" };
        let length = run.encode(&mut message).unwrap();
        assert!(Run::decode(&message[..length - 1]).is_none());
        assert!(Run::decode(&message[..3 + 4 + 2]).is_none());
    }

    #[test]
    fn bad_run_requests_decode_to_nothing() {
        // Whatever arrives on the channel: never a panic, never a
        // request with a name that is not there.
        for bad in [
            &b""[..],
            b"\x01\x00",                // cut short
            b"\x01\x00\x00\x00",        // no name
            b"\x01\x00\x03cat\x00\x00",  // the old two-byte header: "c" read as a name's length
            b"\x01\x00\x00\x05cat",         // the name claims more than there is
            b"\x01\x00\x00\x03cat",         // no directory length (the request before directories)
            b"\x01\x00\x00\x03cat\x04doc",  // the directory claims more than there is
            b"\x01\x00\x00\x03cat\x02\xff\xfe", // a directory that is not text
            b"\x01\x00\x00\x03cat\x00",     // no file length (the request before files)
            b"\x01\x00\x00\x03cat\x00\x04/ca", // the file claims more than there is
            b"\x01\x00\x00\x03cat\x00\x02\xff\xfe", // a file that is not text
            b"\x03\x00\x00\x03cat",         // no such kind
            b"\x01\x00\x00\x02\xff\xfe",    // a name that is not text
            b"run hello",               // the old, text request
        ] {
            assert!(Run::decode(bad).is_none(), "{bad:?}");
        }
        assert!(Run::decode(b"\x01\x00\x00\x03cat\x00\x00").is_some());
    }

    /// blk-discard-1's request, and every status it can be answered with.
    #[test]
    fn a_discard_says_its_sectors_and_nothing_else_is_one() {
        use super::block::*;
        let request = discard_request(0x1_2345_6789, 4096);
        assert_eq!(discard_range(&request), Some((0x1_2345_6789, 4096)));
        assert_eq!(discard_range(&request[..DISCARD_REQUEST_SIZE - 1]), None, "cut short");
        let mut other = request;
        other[0] = CRASH;
        assert_eq!(discard_range(&other), None, "another request of that length");
        let said = [OK, IO_ERROR, OUT_OF_RANGE, READ_ONLY, BAD_REQUEST, NO_MEDIUM, UNSUPPORTED].map(describe);
        for (n, text) in said.iter().enumerate() {
            assert!(!said[..n].contains(text), "two statuses say {text:?}");
        }
    }

    #[test]
    fn the_screens_description_comes_back_as_it_was_sent() {
        use crate::FramebufferInfo;
        let info = FramebufferInfo {
            width: 1024,
            height: 768,
            pitch: 4096,
            bpp: 32,
            red_size: 8,
            red_shift: 16,
            green_size: 7,
            green_shift: 9,
            blue_size: 6,
            blue_shift: 1,
        };
        let bytes = info.to_bytes();
        let back = FramebufferInfo::from_bytes(&bytes).unwrap();
        assert_eq!(back.to_bytes(), bytes);
        assert_eq!((back.width, back.height, back.pitch, back.bpp), (1024, 768, 4096, 32));
        assert_eq!((back.red_size, back.red_shift, back.green_size, back.green_shift, back.blue_size, back.blue_shift), (8, 16, 7, 9, 6, 1));
        assert!(FramebufferInfo::from_bytes(&bytes[1..]).is_none());
    }
}
