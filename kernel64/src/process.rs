//! Processes: an address space, and the threads running in it - one at
//! first, more if the program asks (THREAD_CREATE).
//!
//! The lower half of the address space is the process's own; the upper
//! half is the kernel, shared by every process but inaccessible from
//! ring 3 (no USER bit). A process's frames are marked OWNED, so tearing
//! down its page tables returns every one of them.
//!
//! A process also has a handle table (cap.rs): the only way it can reach
//! any kernel object. When it ends - by exiting or being killed - every
//! handle is closed at once, so whoever was talking to it finds out.
//!
//! Its threads share all of that. A process ends when one of them calls
//! exit or breaks a rule, or when the last one ends by itself; its other
//! threads then end too, each the next time it heads for user mode, as
//! when the process is killed (`kill`).
//!
//! Memory comes two ways. A program's file is loaded whole when it
//! starts, and a memory object is mapped whole. Reserved memory - the
//! stack, and what MEMORY_RESERVE gives - is only address space at
//! first: a page gets a frame the first time it is touched (`fault_in`),
//! when the CPU finds nothing there and faults, or when a system call
//! reads or writes it (`user_pages`). So a program can have a 64 MiB
//! stack and pay for the 20 KiB it uses. Every page taken is counted
//! against the process's limit (account.rs).

use alloc::string::String;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};

use abi::Error;
use kernel64::account::{self, Account};
use kernel64::cap::{CapTable, Rights};
use kernel64::elf::{self, ElfError};
use kernel64::memory::filepages::{FilePage, FileRanges};
use kernel64::ioports::PortBitmap;
use kernel64::protections::{Access, FreezeRefused, FrozenImage, Protections};
use kernel64::regions::Regions;
use kernel64::memory::addr::{phys_to_virt, PhysAddr, VirtAddr, PAGE_SIZE};
use kernel64::paging::{Flags, PageSize, PageTables, Translation};
use kernel64::sched::ThreadId;

use crate::arch::{mmu, syscall};
use crate::irqlock::{IrqLock, IrqLockGuard};
use crate::ipc::Object;
use crate::memory_object::MemoryObject;
use crate::{mm, threads};

/// The user stack ends just below this address: 8 MiB of it, or what
/// the program asked for (elf::STACK_DEFAULT, elf::STACK_MAX) - reserved,
/// a page taken as it is touched. The page below it is never filled, so
/// overflowing the stack faults.
const USER_STACK_TOP: u64 = abi::stack::TOP;

/// Where memory objects are mapped, and reserved memory is put: far from
/// the program (which sits low, near 4 MiB) and the stack (at the very
/// top). The page below it is never a program's (`load`), so the first
/// region has an unmapped page under it like every other. Per address
/// width, from abi (K175, k175-4), and per CPU on 64 bits (k169-sv39-1):
/// 96 TiB on the PC, 160 GiB in RISC-V's 256 GiB half, 768 MiB on 32
/// bits.
const MAPPING_AREA: core::ops::Range<u64> = abi::MAPPING_AREA;

// The build's own layout checked once more where it is used: in order,
// aligned to this build's pages, inside the ABI's half - and on 64 bits
// abi's areas are the kernel's `user_layout` ones (stack-night-1, where
// k175-4's abi::layout met k169-sv39-2's user_layout).
#[cfg(target_pointer_width = "64")]
const _: () = {
    use kernel64::memory::user_layout::{NATIVE, STACK_SLIDE};
    assert!(NATIVE.is_consistent(PAGE_SIZE));
    assert!(NATIVE.space.end == abi::USER_END && NATIVE.space.stack_top == abi::stack::TOP);
    assert!(NATIVE.mapping_area.start == abi::MAPPING_AREA.start && NATIVE.mapping_area.end == abi::MAPPING_AREA.end);
    assert!(NATIVE.program_area.start == abi::PROGRAM_AREA.start && NATIVE.program_area.end == abi::PROGRAM_AREA.end);
    assert!(STACK_SLIDE == abi::stack::SHIFT_MAX);
};

/// What a region of the mapping area holds.
enum Mapping {
    /// A memory object, every page mapped when it was. The region holds
    /// a reference, so the frames outlive any handle while mapped.
    /// (Held, never read: dropping it is what frees the frames.)
    Object(#[allow(dead_code)] ObjectMapping),
    /// Reserved memory (MEMORY_RESERVE): each page filled when first
    /// touched, with a frame of the process's own; what each page
    /// allows, as MEMORY_PROTECT last said (protections.rs).
    Reserved(Protections),
    /// Being unmapped (K?-long-unmap): its pages are leaving the tables
    /// a chunk at a time, with the locks given up between chunks. The
    /// region stays recorded meanwhile, so no new mapping is given its
    /// addresses - one would have its pages taken by the walk still
    /// going - and a touch there is a fault, as after the unmap.
    Leaving,
    /// A late image (shlib-8, PROCESS_MAP_IMAGE): a library loaded after
    /// the start. Every page mapped when it was, never filled later;
    /// its code and constants the sealed object's frames, held here.
    /// Never unmapped (MEMORY_UNMAP refuses): dlclose unloads nothing.
    Image(#[allow(dead_code)] Arc<MemoryObject>),
}

/// One of a process's images (shlib-8): where it was put - its load
/// bias, what "the base of image k" relocations add - and its sealed
/// file, for PROCESS_IMAGE (None if it had none: a program built into
/// the kernel, or one read from an unsealed object).
struct Placed {
    bias: u64,
    object: Option<Arc<MemoryObject>>,
}

/// A mapping's reference to its object; a writable one is counted in
/// the object while it lives, so that the object cannot be sealed under
/// it (J58).
struct ObjectMapping {
    object: Arc<MemoryObject>,
    writable: bool,
    /// Copy-on-write (K201): its pages are the object's, read-only,
    /// until written; then the process's own (OWNED).
    private: bool,
}

impl Drop for ObjectMapping {
    fn drop(&mut self) {
        if self.writable {
            self.object.writable_unmapped();
        }
    }
}

const RUNNING: i64 = i64::MIN;

/// A process's counts its threads add to as they run (`Process::counts`).
struct Counts {
    /// The CPU time its threads have used, in nanoseconds: added to by
    /// threads.rs when one of them leaves a CPU and at every tick
    /// (clock::PROCESS_CPU, journal entry 114).
    cpu_ns: AtomicU64,
    /// Its threads' waits that ended in a wake-up (K247).
    wakeups: AtomicU64,
}

pub struct Process {
    pub pid: u64,
    pub name: String,
    /// Physical address of the PML4 - what CR3 holds while this runs.
    root: u64,
    /// Its tag for the TLB, a PCID or an ASID (K71).
    space: crate::spaces::Space,
    /// Its table for user mode, with separate tables (K94); 0 if none.
    user_root: u64,
    tables: IrqLock<Option<PageTables>>,
    exit_code: AtomicI64,
    /// Set once its end's watchers have all been sent their signals,
    /// after the code (kernel64::ends, wake-lost-1).
    told: kernel64::ends::Told,
    /// Its place in the process's line of execs (J57, kernel64::exec):
    /// the one state word for exec, exit and kill (`link.life`: the first
    /// thread to end the process wins Running to Ending, and it, and only
    /// it, does the ending), and the forward to the record that replaced
    /// it, if one did. The exit code is published before the state goes
    /// to Ended (see `end_current`).
    link: kernel64::exec::Link<Process>,
    /// The two counts its threads add to at their switches, on a line of
    /// their own (k252-wake-2): beside the fields a switch to it reads -
    /// its tables, its tag, its state - each add by one thread's CPU made
    /// the next switch to another of its threads, on another CPU, miss.
    counts: kernel64::smp::Padded<Counts>,
    /// Scheduling (journal entry 124): the priority its new threads get,
    /// the CPUs they may run on, and its ceiling - the most important
    /// priority it may give itself, its threads or a process it started.
    sched_priority: AtomicI64,
    /// Its new threads' SCHED_FIFO flag (K253, k45-k253-1).
    sched_fifo: AtomicBool,
    /// The job groups whose terminal word this process set (K45's
    /// SIGTTOU, k45-2: a shell's jobs): orphaned at its end, and those
    /// with a stopped member sent SIGHUP and SIGCONT (`orphan_jobs`).
    /// Weak: a job's group lives as long as its members, not its shell.
    terminal_groups: IrqLock<Vec<alloc::sync::Weak<kernel64::sched::Group>>>,
    /// The CPUs its new threads may run on: a set, which may name CPUs
    /// past the first 64 (K258).
    sched_affinity: IrqLock<kernel64::smp::CpuSet>,
    sched_ceiling: AtomicI64,
    /// Its threads' share of the fair class (K100): the process gets one
    /// share, however many threads it has. Set once more, before its
    /// first thread (`set_sched_group`): a group of processes it was
    /// started in (sched-18).
    sched_group: IrqLock<Arc<kernel64::sched::Group>>,
    /// Whether it may write the kernel's log (K111, call::DEBUG_WRITE):
    /// the kernel's first process may; another only if its starter may
    /// and passed it on (abi::startup::LOG).
    may_log: AtomicBool,
    /// The version of the system calls it was built against (K153), as
    /// it said at start: 1 until it says.
    abi_version: AtomicU64,
    /// Set by `kill`: the process ends when it next heads for user mode.
    kill_requested: AtomicBool,
    /// The exit code that end will have: STOPPED, or a signal's.
    kill_code: AtomicI64,
    /// Signals (abi::signal), a bit for each: those sent and caught but
    /// not yet delivered, and what signal_setup said - which are caught,
    /// which ignored, and where caught ones go.
    signals_pending: AtomicU64,
    signals_caught: AtomicU64,
    signals_ignored: AtomicU64,
    /// Signals kept pending, not delivered (J57): for a program an exec
    /// started, the old program's mask, from the swap until the program
    /// says where its signals go (signal_setup with an entry) - POSIX's
    /// blocked signals staying pending across an exec. 0 otherwise.
    signals_held: AtomicU64,
    /// Signals kept pending, not delivered (sigqueue-1, SIGNAL_HOLD):
    /// the real-time signals every thread of the program blocks, said by
    /// its library - left in the queue below, each send its own, until
    /// a thread unblocks them or sigwaitinfo takes them (SIGNAL_TAKE).
    signals_blocked: AtomicU64,
    /// The pending signals' infos (kernel64::sigqueue): who sent each
    /// and why, a real-time signal's every send. Every change to
    /// `signals_pending` is made under this lock, so that a bit and its
    /// infos change together.
    signal_infos: IrqLock<kernel64::sigqueue::Queue>,
    signal_entry: AtomicU64,
    /// Job control (K45): stopped by a signal, and what its waiters have
    /// not been told (kernel64::job).
    job: kernel64::job::Job,
    /// A system process (abi::SPAWN_SYSTEM): never stopped by job
    /// control. Set at its start, never cleared; an exec keeps it.
    system: AtomicBool,
    /// The caught signals delivered on a thread's signal stack, if it
    /// has one (SA_ONSTACK).
    signals_on_stack: AtomicU64,
    /// Whom to send what when this process ends (PROCESS_NOTIFY): how
    /// a program learns its child ended (SIGCHLD), the child having
    /// been started by init. Weak: a process that went first is
    /// skipped. None once the process is ending and has sent them all:
    /// a watcher who comes later is told at once (`notify_on_end`).
    /// Each with the signal it asked for and the number its news says
    /// (PROCESS_NOTIFY's `id`; 0: this process's pid).
    notify: IrqLock<Option<Vec<(Weak<Process>, u64, u64)>>>,
    /// SIGNAL_NOCLDSTOP (K45): not sent SIGCHLD when a child it watches
    /// stops or continues. A new record (a start, an exec) has it off.
    no_child_stops: AtomicBool,
    /// Its ELF program headers (PROGRAM_HEADERS).
    headers: Vec<u8>,
    /// Its threads that have not ended: whom a kill, or the end of the
    /// process, wakes. At most THREADS_MAX.
    threads: IrqLock<Vec<ThreadId>>,
    /// Its threads whose wait is to end now (THREAD_INTERRUPT, J59):
    /// each one's wait now, or its next if it waits for nothing yet.
    /// `interrupts_asked` says if any, so that a wait reads one word.
    interrupt_asked: IrqLock<Vec<ThreadId>>,
    interrupts_asked: AtomicUsize,
    pub handles: IrqLock<CapTable<Object>>,
    /// The I/O ports it may use directly; loaded into the TSS whenever
    /// it runs. Granted for the life of the process.
    pub io_ports: IrqLock<PortBitmap>,
    /// Whether `io_ports` allows any port: set, under its lock, by the
    /// first grant, and never cleared. A switch to a process without
    /// (nearly every one) loads the empty bitmap without taking the
    /// lock, on a line its other threads' CPUs write (k252-wake-2).
    io_ports_any: AtomicBool,
    /// Where its ports are mapped, on a machine whose ports are memory
    /// (AArch64, K207): 64 KiB, port `p` at `start + p`, only the pages
    /// of the ports it was allowed mapped. With the object, to tell the
    /// mapping from another put where it was, should it be unmapped.
    #[allow(dead_code)] // the PC's ports are not memory
    ports: IrqLock<Option<(u64, Arc<MemoryObject>)>>,
    /// Mapped memory objects and reserved memory. Taken before `tables`.
    mappings: IrqLock<Regions<Mapping>>,
    /// The stack of its first thread: reserved, filled as touched.
    stack: core::ops::Range<u64>,
    /// Its debugging (K142, debug.rs): stopped threads, breakpoints.
    pub debug: IrqLock<crate::debug::State>,
    /// Its images (shlib-8): the one it was started from first, then the
    /// late ones in the order they were mapped; at most
    /// `abi::image::IMAGES_MAX`. The first's sealed file is also whose
    /// frames its read-only pages are (J29): held while it lives, so
    /// they are not freed under it. Taken after `mappings` and `tables`.
    images: IrqLock<Vec<Placed>>,
    /// Its writable pages that are still the sealed file's (K87): copied
    /// the first time they are written. Fixed when it is loaded.
    cow: Vec<core::ops::Range<u64>>,
    /// Its .bss: no frames at the start, filled when first touched
    /// (`fill`; spawn-4), as the stack - but charged, all of it, when it
    /// was loaded, so a touch never meets the limit. Fixed then.
    zero_fill: Vec<core::ops::Range<u64>>,
    /// Its writable image pages (webkit-1): the pages of its writable
    /// segments that are not RELRO - its .data and .bss, what
    /// MEMORY_PROTECT may freeze. Sorted, neighbours joined. Fixed when
    /// it is loaded.
    data: Vec<core::ops::Range<u64>>,
    /// Which of them are frozen (webkit-1, `abi::access::FROZEN`):
    /// every path that gives one of them access - a first touch, a
    /// write's copy or upgrade, a debugger's page - asks here first.
    /// A lock of its own, taken last: under `mappings` and `tables`,
    /// never holding another. Changed under `mappings` (so a fill,
    /// which holds it, sees one state), and before the page tables
    /// are made to agree. A new record (a start, an exec) has none.
    frozen: IrqLock<FrozenImage>,
    /// Its read-only pages that are its file's, if it was started from a
    /// clean paged object (J29 part 2): mapped at their first touch
    /// (`file_fault`), read from the file only then. Fixed when it is
    /// loaded.
    file_pages: FilePages,
    /// Its private mappings of memory objects (K201) now: while none,
    /// a kernel write into the process need not look for them.
    private_mappings: AtomicUsize,
    /// The ranges its reservations' protections keep apart from their
    /// own access (MEMORY_PROTECT's record, `Protections::changed`), all
    /// together (map-limit-1): records of the kernel's heap, as its
    /// regions are, counted with them against abi::MAPPINGS_MAX
    /// (`records`). Changed only under `mappings`' lock.
    pieces: AtomicUsize,
    /// Told once that it is at abi::MAPPINGS_MAX (map-limit-1): the log
    /// says so the first time, not at every refusal.
    said_full: AtomicBool,
    /// The pages it has taken, and may (account.rs). Shared with the
    /// memory objects it made, which give theirs back when they go.
    pub account: Arc<Account>,
    /// Its threads waiting for memory now (K86).
    pub waiting_for_memory: AtomicU64,
    /// The pages of its own it has counted against `account` and not
    /// given back (J57): its file's, its stack's, reserved memory's as
    /// touched - not memory objects', which give theirs back themselves.
    /// Given back when its tables go (`Drop`): an exec's records share
    /// one account, and the old record's pages must not stay counted
    /// once they are freed - nor a prepared record's that never ran.
    own_pages: AtomicU64,
    /// Its threads not yet reaped - off every CPU, their stacks freed
    /// (J57): when an exec's old record has none, its tables and tag go.
    alive: AtomicUsize,
    /// An exec is stopping its other threads (J57): each leaves quietly
    /// at its next return towards the program, its waits cut short.
    exec_stopping: AtomicBool,
    /// The CPU time handed to the record that replaced it (J57): what it
    /// used after is handed on when it is torn down.
    cpu_handed: AtomicU64,
    /// Its count in its parent's account (K103), given back when it
    /// ends; None for what the kernel started.
    pub started_by: IrqLock<Option<account::Charge>>,
}

impl Process {
    /// Counts `pages` of its own against its account, if they fit.
    fn charge_own(&self, pages: u64) -> bool {
        let fits = self.account.charge(pages);
        if fits {
            self.own_pages.fetch_add(pages, Ordering::AcqRel);
        }
        fits
    }

    /// Gives back `pages` of its own counted earlier.
    fn uncharge_own(&self, pages: u64) {
        self.own_pages.fetch_sub(pages, Ordering::AcqRel);
        self.account.uncharge(pages);
    }

    /// Its page tables, locked (map-limit-1). Let go, whatever tables
    /// were made under the lock are counted against its account, as its
    /// own pages: given back when its tables are destroyed, which frees
    /// them (`Drop`, `reap`). Every use of the tables goes through here,
    /// so no table is made uncounted.
    fn tables(&self) -> TablesGuard<'_> {
        TablesGuard { guard: self.tables.lock(), process: self }
    }

    /// Its records in the kernel's heap that abi::MAPPINGS_MAX bounds
    /// (map-limit-1): its regions - mappings, reservations, late images,
    /// those being unmapped - and its reservations' protection ranges.
    /// `mappings` is its own, locked.
    fn records(&self, mappings: &Regions<Mapping>) -> usize {
        mappings.len() + self.pieces.load(Ordering::Relaxed)
    }

    /// Room for one more region (map-limit-1), asked before every one is
    /// made, under `mappings`' lock: OutOfMemory at abi::MAPPINGS_MAX, as
    /// Linux's mmap gives ENOMEM past vm.max_map_count; and OutOfMemory
    /// if the list would have to grow into the last quarter of the
    /// kernel's heap (`mm::with_heap_share`), which is kept for every
    /// other call - grown, not refused, a full heap panicked the kernel.
    fn room_for_region(&self, mappings: &mut Regions<Mapping>) -> Result<(), Error> {
        let records = self.records(mappings);
        if records >= abi::MAPPINGS_MAX {
            self.say_full();
            return Err(Error::OutOfMemory);
        }
        match mappings.growth() {
            None => Ok(()),
            Some(bytes) => mm::with_heap_share(bytes, || mappings.grow()).filter(|&grown| grown).map(|_| ()).ok_or(Error::OutOfMemory),
        }
    }

    /// The first refusal at abi::MAPPINGS_MAX, in the log.
    fn say_full(&self) {
        if !self.said_full.swap(true, Ordering::Relaxed) {
            kprintln!("[process] {} {:?}: a mapping refused - it holds {} regions and protection ranges, the most a program may (MAPPINGS_MAX)", self.pid, self.name, abi::MAPPINGS_MAX);
        }
    }
}

/// A process's page tables, locked (`Process::tables`, map-limit-1):
/// what they are, and when let go, the tables made meanwhile counted
/// against the process's account.
struct TablesGuard<'a> {
    guard: IrqLockGuard<'a, Option<PageTables>>,
    process: &'a Process,
}

impl core::ops::Deref for TablesGuard<'_> {
    type Target = Option<PageTables>;
    fn deref(&self) -> &Option<PageTables> {
        &self.guard
    }
}

impl core::ops::DerefMut for TablesGuard<'_> {
    fn deref_mut(&mut self) -> &mut Option<PageTables> {
        &mut self.guard
    }
}

impl Drop for TablesGuard<'_> {
    fn drop(&mut self) {
        // Still under the lock (the guard is dropped after this): a
        // teardown that takes the tables after this counts them given
        // back with the rest of `own_pages`, never before they were
        // counted.
        if let Some(tables) = self.guard.as_mut() {
            let made = tables.take_made() as u64;
            if made > 0 {
                self.process.own_pages.fetch_add(made, Ordering::AcqRel);
                self.process.account.charge_forced(made);
            }
        }
    }
}

impl kernel64::exec::Record for Process {
    fn link(&self) -> &kernel64::exec::Link<Process> {
        &self.link
    }

    fn quietly<R>(act: impl FnOnce() -> R) -> R {
        let were_enabled = crate::arch::disable_interrupts();
        let done = act();
        crate::arch::restore_interrupts(were_enabled);
        done
    }
}

#[derive(Debug)]
pub enum LoadError {
    /// Read when the error is printed (Debug), which the compiler's
    /// dead-code check does not count.
    #[allow(dead_code)]
    Elf(ElfError),
    OutOfMemory,
    /// More than the new program's memory limit.
    OverLimit,
    /// A page of a paged program file could not be read (J29 part 2):
    /// its pager said so, or is gone, or the wait was cut short.
    Unread(Error),
}

/// A program's pages that are its file's (J29 part 2), and the clean
/// paged objects they are pages of - held, so their frames stay while
/// they are mapped. One object for a program started from a clean file;
/// for a linked program's mixed image (j29-paged-2), each clean object
/// it has pieces of: its file's, its big libraries'.
struct FilePages {
    /// Let go when the program ends (`last_thread_gone`), with its
    /// mappings: the file service learns then that nobody runs from that
    /// version of the file any more. Indexed by `FileRange::object`.
    objects: IrqLock<Vec<Arc<MemoryObject>>>,
    ranges: FileRanges,
}

impl FilePages {
    /// The object, and which of its pages `address` is, if it is one of
    /// the program's file pages.
    fn find(&self, address: u64) -> Option<(Arc<MemoryObject>, FilePage)> {
        let page = self.ranges.find(address)?;
        Some((self.objects.lock().get(page.object).map(Arc::clone)?, page))
    }

    /// Which of the program's file objects `object` is, if any.
    fn which(&self, object: &Arc<MemoryObject>) -> Option<usize> {
        self.objects.lock().iter().position(|file| Arc::ptr_eq(file, object))
    }
}

/// A clean paged program file (J29 part 2), as the loader reads it: its
/// pages asked of its pager as they are read, waiting - never with a
/// lock held. The first read that fails is kept (`failed`), and the
/// load refused with it: a page that cannot be had reads as zeros.
struct PagedFile<'a> {
    object: &'a MemoryObject,
    failed: IrqLock<Option<Error>>,
}

impl elf::Source for PagedFile<'_> {
    fn file_size(&self) -> u64 {
        self.object.size()
    }

    fn read(&self, offset: u64, out: &mut [u8]) {
        if let Err(error) = self.object.read_paged(offset, out) {
            out.fill(0);
            self.failed.lock().get_or_insert(error);
        }
    }

    fn failed(&self) -> Option<Error> {
        *self.failed.lock()
    }
}

impl Process {
    pub fn root(&self) -> u64 {
        self.root
    }

    /// Its tag for the TLB (K71).
    pub fn space(&self) -> &crate::spaces::Space {
        &self.space
    }

    /// Its table for user mode (K94), or 0.
    pub fn user_root(&self) -> u64 {
        self.user_root
    }

    /// The CPU time its threads have used so far, in nanoseconds - up to
    /// each one's last switch or tick (threads::process_cpu_ns adds the
    /// part running now).
    /// For its debugger (K142): reads `bytes.len()` bytes of this
    /// process's memory at `address` into `bytes`, or writes them there
    /// (`write`) - wherever the program may reach, its code included:
    /// how a breakpoint is set. Pages it never touched are not there.
    /// Its code is its own copy (each process's pages are its own), so
    /// no other process sees a change.
    pub fn debug_memory(&self, address: u64, bytes: &mut [u8], write: bool) -> Result<(), Error> {
        let end = address.checked_add(bytes.len() as u64).ok_or(Error::BadAddress)?;
        if end > abi::USER_END {
            return Err(Error::BadAddress);
        }
        // Its file pages not in memory (J29 part 2) brought in first, with
        // no lock held: their pager may have to be asked.
        if !self.file_pages.ranges.is_empty() {
            for page in (address & !(PAGE_SIZE - 1)..end).step_by(PAGE_SIZE as usize) {
                file_fault(self, page, false);
            }
        }
        // Whatever was written, the CPUs are told on every way out - an
        // error at a later page too (ports-64-jit-1, from review: the `?`s
        // returned before the shootdown and the caches' steps, for the
        // pages already written).
        let mut copied = false;
        let mut written = false;
        let mut guard = self.tables();
        let tables = guard.as_mut().ok_or(Error::BadAddress)?;
        let mut walk = || -> Result<(), Error> {
            let mut at = address;
            while at < end {
                let chunk = ((PAGE_SIZE - at % PAGE_SIZE).min(end - at)) as usize;
                let Some(translation) = tables.translate(VirtAddr::new(at)) else {
                    // One of its file pages (J29 part 2), in memory: mapped
                    // now, and looked at again - a write then makes the
                    // program's own copy, as of any shared page.
                    if let Some(touch) = file_page_now(self, tables, at) {
                        match touch {
                            FileTouch::Mapped => continue,
                            FileTouch::NoTable => return Err(Error::OutOfMemory),
                            FileTouch::NotThere => return Err(Error::BadAddress),
                        }
                    }
                    // A page of its .bss or stack not touched yet (spawn-4):
                    // zeroes to read; a frame of its own, zeroed, to write,
                    // as its own write would get one.
                    if !(self.stack.contains(&at) || self.zero_fill.iter().any(|range| range.contains(&at))) {
                        return Err(Error::BadAddress);
                    }
                    // Frozen out of reach (webkit-1): the debugger is refused
                    // it, as any page the program cannot read.
                    if frozen_image(self, at) == Some(Access::FrozenNone) {
                        return Err(Error::BadAddress);
                    }
                    if !write {
                        let done = (at - address) as usize;
                        bytes[done..done + chunk].fill(0);
                        at += chunk as u64;
                        continue;
                    }
                    self.zeroed_page(tables, at)?;
                    continue;
                };
                if !translation.flags.contains(Flags::USER) {
                    return Err(Error::BadAddress);
                }
                let done = (at - address) as usize;
                let mut physical = translation.physical;
                // A page it may only read and does not own is shared - a sealed
                // program file's (J29), or a memory object mapped read-only. A
                // breakpoint there would change it for everyone: the program's
                // own pages get a copy of their own first; in the mapping area,
                // the write is refused.
                if write && !translation.flags.contains(Flags::OWNED) && !translation.flags.contains(Flags::WRITABLE) {
                    if at >= MAPPING_AREA.start {
                        return Err(Error::AccessDenied);
                    }
                    let mut flags = translation.flags;
                    // Its own now: K87's copy, made early - writable, unless
                    // the page is frozen (webkit-1): the debugger writes the
                    // bytes, the program still may not.
                    if self.cow.iter().any(|range| range.contains(&at)) && frozen_image(self, at).is_none() {
                        flags |= Flags::WRITABLE;
                    }
                    // The copy's frame, at the same place in the page.
                    let frame = self.own_copy(tables, at, translation.physical, flags)?;
                    physical = PhysAddr::new(frame.as_u64() + at % PAGE_SIZE);
                    copied = true;
                }
                // SAFETY: `chunk` bytes of one of the process's pages, through
                // the direct map or a temporary mapping (high memory, k175-8);
                // the tables' lock keeps it mapped.
                mm::with_page(physical, |there| unsafe {
                    if write {
                        core::ptr::copy_nonoverlapping(bytes[done..].as_ptr(), there, chunk);
                        written = true;
                        // Code written through another address than the
                        // program's (ports-64-jit-1, from review): the bytes'
                        // data cache lines to where instructions are fetched
                        // from, and the instruction caches told - AArch64's
                        // DC CVAU and IC IALLUIS, ARMv7's DCCMVAU and
                        // ICIALLUIS, PowerPC64's dcbst and icbi, MIPS64's
                        // synci (this CPU's; the others below), SPARC64's
                        // flush. Nothing on the PC; RISC-V's fence.i below.
                        #[cfg(not(any(target_arch = "riscv64", target_arch = "riscv32")))]
                        mmu::code_written(there, chunk);
                    } else {
                        core::ptr::copy_nonoverlapping(there, bytes[done..].as_mut_ptr(), chunk);
                    }
                });
                at += chunk as u64;
            }
            Ok(())
        };
        let walked = walk();
        drop(guard);
        if copied {
            // Every CPU forgets the shared frame (tlb.rs): all of the
            // process's, a debugger's rare write.
            mmu::commit_mappings();
            crate::tlb::shootdown(self, 0..u64::MAX);
        }
        // MIPS64's synci above was this CPU's own: every other CPU drops
        // its instruction cache, with no lock held (ports-64-jit-1).
        #[cfg(target_arch = "mips64")]
        if written {
            mmu::code_written_on_others();
        }
        // On RISC-V (K169) every hart's instruction fetches must be told,
        // with `fence.i` here and the SBI's on the others: a debugger's
        // breakpoint was otherwise not seen by a hart that had already
        // fetched the bytes it replaced.
        #[cfg(any(target_arch = "riscv64", target_arch = "riscv32"))]
        if written {
            mmu::code_written(core::ptr::null(), bytes.len());
        }
        walked
    }

    /// Gives the page at `at` - of the stack or .bss, never touched - a
    /// zeroed frame of its own, writable: for the debugger's write. A
    /// frozen page of .bss (webkit-1) gets it read-only - the debugger
    /// writes through the kernel, and the program still may not - and
    /// one frozen out of reach is refused, as the debugger is refused
    /// any page the program cannot read.
    fn zeroed_page(&self, tables: &mut PageTables, at: u64) -> Result<(), Error> {
        // .bss was charged at load; a stack page is charged now.
        let prepaid = self.zero_fill.iter().any(|range| range.contains(&at));
        let frozen = if prepaid { frozen_image(self, at) } else { None };
        if frozen == Some(Access::FrozenNone) {
            return Err(Error::BadAddress);
        }
        if !prepaid && !self.account.charge(1) {
            return Err(Error::OutOfMemory);
        }
        let uncharge = || {
            if !prepaid {
                self.account.uncharge(1);
            }
        };
        let Some(frame) = mm::program_frame() else {
            uncharge();
            return Err(Error::OutOfMemory);
        };
        // A fresh frame, perhaps high memory (k175-8).
        mm::zero_page(frame);
        let flags = match frozen {
            Some(_) => Flags::USER | Flags::OWNED | mm::no_execute(),
            None => Flags::USER | Flags::OWNED | Flags::WRITABLE | mm::no_execute(),
        };
        if tables.map(VirtAddr::new(at & !(PAGE_SIZE - 1)), frame, PageSize::Size4K, flags, &mut mm::LockedFrames).is_err() {
            mm::with_frames(|frames| frames.free(frame));
            uncharge();
            return Err(Error::OutOfMemory);
        }
        mmu::commit_mappings();
        Ok(())
    }

    /// Gives the page at `at` a frame of its own, a copy of the bytes of
    /// the page `shared` is in, with the same access: for the debugger's
    /// write (J29). Returns the new frame. The caller tells the CPUs.
    fn own_copy(&self, tables: &mut PageTables, at: u64, shared: PhysAddr, flags: Flags) -> Result<PhysAddr, Error> {
        if !self.charge_own(1) {
            return Err(Error::OutOfMemory);
        }
        let page = VirtAddr::new(at & !(PAGE_SIZE - 1));
        let copied = mm::with_frames(|frames| {
            let frame = frames.allocate_anywhere_for_program()?;
            // A fresh frame and the shared one, either of them perhaps
            // high memory (k175-8); nothing else refers to the fresh one.
            mm::copy_page(shared.align_down(PAGE_SIZE), frame);
            // A copy of code, written as data through the kernel's
            // mapping (ports-64-jit-1, from review): its cache lines to
            // where instructions are fetched from before it is mapped to
            // be run - the bytes the debugger writes next are only part
            // of the page.
            if !flags.contains(Flags::NO_EXECUTE) {
                mm::with_page(frame, |copy| mmu::code_written(copy, PAGE_SIZE as usize));
            }
            let shared_flags = tables.translate(page).map(|found| found.flags);
            tables.unmap(page);
            mmu::flush(page.as_u64());
            // The page's tables are there (it was mapped): this takes no
            // frame. It can still be refused - a copy both writable and
            // runnable (W^X: a sealed file's page of code inside a K87
            // range) - and then the shared page goes back as it was and
            // the copy is freed (ports-64-jit-1, from review: the refusal
            // was ignored, the frame leaked, and the debugger wrote into a
            // page nobody mapped).
            Some(match tables.map(page, frame, PageSize::Size4K, flags | Flags::OWNED, frames) {
                Ok(()) => Ok(frame),
                Err(_) => {
                    if let Some(shared_flags) = shared_flags {
                        // As it was mapped: the same tables, no frame taken.
                        let _ = tables.map(page, shared.align_down(PAGE_SIZE), PageSize::Size4K, shared_flags, frames);
                    }
                    frames.free(frame);
                    Err(Error::AccessDenied)
                }
            })
        });
        match copied {
            Some(Ok(frame)) => Ok(frame),
            Some(Err(error)) => {
                self.uncharge_own(1);
                Err(error)
            }
            None => {
                self.uncharge_own(1);
                Err(Error::OutOfMemory)
            }
        }
    }

    /// Its threads that have not ended (for `top`, K141).
    pub fn thread_count(&self) -> usize {
        self.threads.lock().len()
    }

    pub fn cpu_ns(&self) -> u64 {
        self.counts.cpu_ns.load(Ordering::Relaxed)
    }

    /// The priority its new threads get.
    pub fn sched_priority(&self) -> i64 {
        self.sched_priority.load(Ordering::Relaxed)
    }

    pub fn set_sched_priority(&self, priority: i64) {
        self.sched_priority.store(priority, Ordering::Relaxed);
    }

    /// Whether its new threads start SCHED_FIFO (K253, k45-k253-1):
    /// SCHED_SET of FIFO on the process sets it, with every thread's.
    pub fn sched_fifo(&self) -> bool {
        self.sched_fifo.load(Ordering::Relaxed)
    }

    pub fn set_sched_fifo(&self, fifo: bool) {
        self.sched_fifo.store(fifo, Ordering::Relaxed);
    }

    /// Its place at its terminal (K45's SIGTTOU): the words of the job
    /// groups around it, together (`kernel64::job::terminal_word`) -
    /// abi::job_terminal's BACKGROUND and TOSTOP bits. Kept on its
    /// groups since k45-2, so a program started by a job's program has
    /// its job's word too.
    pub fn job_terminal(&self) -> u64 {
        let levels: Vec<kernel64::job::Level> = self.sched_group().terminal_levels().into_iter().map(|(_, level)| level).collect();
        kernel64::job::terminal_word(&levels)
    }

    /// The CPUs its new threads may run on, as the 64-bit mask
    /// (SCHED_SET's): all ones for every CPU, else CPUs 0-63.
    pub fn sched_affinity(&self) -> u64 {
        self.sched_affinity.lock().to_mask()
    }

    pub fn set_sched_affinity(&self, affinity: u64) {
        *self.sched_affinity.lock() = kernel64::smp::CpuSet::from_mask(affinity);
    }

    /// The CPUs its new threads may run on, all of them (K258).
    pub fn sched_affinity_set(&self) -> kernel64::smp::CpuSet {
        *self.sched_affinity.lock()
    }

    pub fn set_sched_affinity_set(&self, affinity: kernel64::smp::CpuSet) {
        *self.sched_affinity.lock() = affinity;
    }

    /// The most important priority it may give (abi::sched::CEILING).
    /// The version of the system calls it was built against (K153).
    /// Read where a call first answers older programs the older way:
    /// there is no such call yet, version 1 being the only one.
    #[allow(dead_code)]
    pub fn abi_version(&self) -> u64 {
        self.abi_version.load(Ordering::Relaxed)
    }

    pub fn set_abi_version(&self, version: u64) {
        self.abi_version.store(version, Ordering::Relaxed);
    }

    /// Whether it may write the kernel's log (K111).
    pub fn may_log(&self) -> bool {
        self.may_log.load(Ordering::Relaxed)
    }

    /// Its fair share's group (K100).
    pub fn sched_group(&self) -> Arc<kernel64::sched::Group> {
        Arc::clone(&self.sched_group.lock())
    }

    pub fn sched_ceiling(&self) -> i64 {
        self.sched_ceiling.load(Ordering::Relaxed)
    }

    pub fn set_sched_ceiling(&self, ceiling: i64) {
        self.sched_ceiling.store(ceiling, Ordering::Relaxed);
    }

    /// Its threads that have not ended.
    pub fn thread_ids(&self) -> Vec<ThreadId> {
        self.threads.lock().clone()
    }

    /// J59: thread `id`'s wait - this one, or its next - ends with
    /// Interrupted. Asked twice before it waits, it is ended once.
    pub fn ask_interrupt(&self, id: ThreadId) {
        let mut asked = self.interrupt_asked.lock();
        if !asked.contains(&id) {
            asked.push(id);
            self.interrupts_asked.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// J59: whether thread `id`'s wait is to end now; if so, taken - the
    /// next wait is not ended for it.
    pub fn take_interrupt(&self, id: ThreadId) -> bool {
        if self.interrupts_asked.load(Ordering::SeqCst) == 0 {
            return false;
        }
        let mut asked = self.interrupt_asked.lock();
        let Some(at) = asked.iter().position(|&t| t == id) else { return false };
        asked.swap_remove(at);
        self.interrupts_asked.fetch_sub(1, Ordering::SeqCst);
        true
    }

    /// Counts a wait of one of its threads that ended in a wake-up
    /// (threads.rs): what `top` weighs beside CPU time (K247).
    /// The lines a switch to one of its threads reads, and the way back
    /// to its program after - its tables and tag, its I/O ports' flag,
    /// its counts, its kill and signal flags - asked for ahead
    /// (k252-wake-2, `arch::prefetch`). Nothing is read.
    pub fn prefetch_for_switch(&self) {
        use crate::arch::prefetch;
        prefetch((&raw const self.root).cast());
        prefetch((&raw const self.space).cast());
        prefetch((&raw const self.io_ports_any).cast());
        prefetch((&raw const self.counts).cast());
        prefetch((&raw const self.kill_requested).cast());
        prefetch((&raw const self.signals_pending).cast());
        prefetch((&raw const self.exec_stopping).cast());
    }

    /// Whether any I/O port was granted (`io_ports_any`).
    pub fn has_io_ports(&self) -> bool {
        self.io_ports_any.load(Ordering::Acquire)
    }

    /// The first grant of a port made (`io_ports_any`): with
    /// `io_ports` held, after the bitmap changed.
    pub fn granted_io_ports(&self) {
        self.io_ports_any.store(true, Ordering::Release);
    }

    pub fn add_wakeup(&self) {
        self.counts.wakeups.fetch_add(1, Ordering::Relaxed);
    }

    pub fn wakeups(&self) -> u64 {
        self.counts.wakeups.load(Ordering::Relaxed)
    }

    /// Counts `nanoseconds` more of CPU time (threads.rs, under its lock).
    pub fn add_cpu(&self, nanoseconds: u64) {
        self.counts.cpu_ns.fetch_add(nanoseconds, Ordering::Relaxed);
    }

    /// The exit code, once the process has ended (J57): the end of the
    /// record it is now, never that of a record an exec replaced - a
    /// parent waiting on its child sees the end of the program the child
    /// exec'd last.
    pub fn exit_code(self: &Arc<Process>) -> Option<i64> {
        let ended = kernel64::exec::end_seen(self)?;
        let code = ended.exit_code.load(Ordering::Acquire);
        // Never a code whose watchers are not all signalled yet: wait for
        // the end's last step (kernel64::ends, `end_current`).
        kernel64::ends::seen((code != RUNNING).then_some(code), &ended.told)
    }

    /// The record this process is now (J57): itself, or the newest record
    /// an exec put in its place. Never more than two hops (exec moves
    /// every stub on); a chain longer than `exec::HOPS_MAX` means a bug,
    /// and is said - and this record kept.
    pub fn now(self: &Arc<Process>) -> Arc<Process> {
        kernel64::exec::now(self).unwrap_or_else(|| {
            kprintln!("[process] {}: the line of execs is longer than {}: a bug", self.pid, kernel64::exec::HOPS_MAX);
            self.clone()
        })
    }

    /// Whether this record is its process, running (J57): not prepared,
    /// replaced, ending or ended.
    pub fn running(&self) -> bool {
        self.link.life.get() == kernel64::exec::RUNNING
    }

    /// Whether this record was replaced by an exec (J57): a stub, which
    /// the process list skips.
    pub fn replaced(&self) -> bool {
        self.link.life.get() == kernel64::exec::REPLACED
    }

    /// Whether it has pages of its own still: an ended process does until
    /// its last thread is off every CPU (`thread_reaped`).
    pub fn has_pages(&self) -> bool {
        self.own_pages.load(Ordering::Acquire) > 0
    }

    /// Whether someone has asked for this process to end.
    pub fn kill_requested(&self) -> bool {
        self.kill_requested.load(Ordering::Acquire)
    }

    /// Whether any signal is pending for it (`take_signal`'s first look).
    pub fn has_signals_pending(&self) -> bool {
        self.signals_pending.load(Ordering::Acquire) != 0
    }

    /// Whether job control has it stopped (K45): its threads are held at
    /// their way back (`job_checkpoint`).
    pub fn job_stopped(&self) -> bool {
        self.job.stopped()
    }

    /// Whether a thread of it (but the exec's own: threads.rs) is to stop:
    /// a kill, or an exec stopping the others (J57).
    pub fn must_stop(&self) -> bool {
        self.kill_requested() || self.exec_stopping.load(Ordering::Acquire)
    }

    /// Its signal defaults (K45): (ignored by default, stopping by
    /// default) - a system process is never stopped (`kernel64::job`).
    pub fn signal_defaults(&self) -> (u64, u64) {
        kernel64::job::defaults(self.system.load(Ordering::Acquire))
    }

    /// Whether it is a system process (abi::SPAWN_SYSTEM, K45).
    pub fn is_system(&self) -> bool {
        self.system.load(Ordering::Acquire)
    }

    /// Makes it a system process (K45): at its start only.
    pub fn mark_system(&self) {
        self.system.store(true, Ordering::Release);
    }

    /// What a waiter with `options` (abi::wait_events) is to be told of
    /// it, taken - once (K45). On the record it is now (an exec's).
    pub fn take_job_news(self: &Arc<Process>, options: u64) -> Option<kernel64::job::Event> {
        self.now().job.take(options)
    }

    /// Whether `take_job_news` would tell something.
    pub fn has_job_news(self: &Arc<Process>, options: u64) -> bool {
        options != 0 && self.now().job.has_news(options)
    }

    /// Whether a debugger may act on it (J57): running, no exec begun.
    pub fn debuggable(&self) -> bool {
        kernel64::exec::debuggable(self.link.life.get(), self.exec_stopping.load(Ordering::Acquire))
    }

    /// A thread made in it (threads.rs).
    pub fn thread_made(&self) {
        self.alive.fetch_add(1, Ordering::AcqRel);
    }
}

impl Process {
    /// Closes every handle - now, not when the last reference to the
    /// Process goes, which may be much later (a parent still holding it
    /// to read the exit code).
    fn close_all_handles(&self) {
        let objects = self.handles.lock().take_all_with_rights();
        // What it was debugging goes on without it (debug.rs); and its
        // own debugging, steps and hardware slots, ends with it.
        crate::debug::ended(self, &objects);
        crate::debug::ending(self);
        drop(objects); // outside the lock: closing channels wakes threads
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // The tables go first: they free the process's own (OWNED) frames
        // and leave mapped objects' frames alone. The mappings - the
        // references keeping those objects alive - are dropped after,
        // with the rest of the fields.
        if let Some(tables) = self.tables.lock().take() {
            mm::with_frames(|frames| tables.destroy(frames));
            // Its own pages are freed: no longer counted (J57). For a
            // process with an account of its own this changes nothing
            // anyone reads; for a record an exec replaced, or one
            // prepared and never run, the account goes on.
            self.account.uncharge(self.own_pages.swap(0, Ordering::AcqRel));
        }
    }
}

/// Where the u32 at `address` is in a memory object mapped shared - not
/// copy-on-write - into the current process: the object (a reference,
/// which keeps it and its frames while held) and the offset in it
/// (K211). An object is always mapped whole, from its start. None for
/// reserved memory, a private mapping or no mapping: a futex there is
/// the process's own.
pub fn shared_word(address: u64) -> Result<Option<(Arc<MemoryObject>, u64)>, Error> {
    let process = current().ok_or(Error::InvalidArgument)?;
    let mappings = process.mappings.lock();
    Ok(match mappings.find(address) {
        Some((range, Mapping::Object(mapping))) if !mapping.private => Some((Arc::clone(&mapping.object), address - range.start)),
        _ => None,
    })
}

/// Maps all of `object` into the current process; returns the address.
/// `private` (K201): read-only, each page copied when first written.
pub fn map_memory(object: &Arc<MemoryObject>, writable: bool, private: bool) -> Result<u64, Error> {
    let process = current().ok_or(Error::InvalidArgument)?;
    // A mixed object (j29-paged-2) is a program's image only.
    if object.is_mixed() {
        return Err(Error::InvalidArgument);
    }
    // A copy of a device's page, or of DMA memory, would not be the
    // device's: plain memory only. Checked before the writer is counted
    // (k249-lifetime-1): a refusal after it returned with the count
    // taken and no mapping to give it back - the object unsealable for
    // good. Unreachable today (MEMORY_MAP never asks for both), and
    // nothing may return between the count and the mapping below.
    if private && !(object.owned() && object.cache == Flags::NONE) {
        return Err(Error::InvalidArgument);
    }
    // A sealed object is mapped writable by nobody (J58).
    if writable && !object.writable_mapped() {
        return Err(Error::AccessDenied);
    }
    // The mapping's page tables are all made in this call (k85-half-1):
    // 8 MiB of them for 4 GiB in pages of 4 KiB. Only from above the
    // half of the reserve the gate keeps (mm::with_share); refused, with
    // nothing taken, if they would have to come from it.
    let tables = mapping_tables(object, private);
    // And they are the process's own (map-limit-1): counted against its
    // account as they are made (`Process::tables`). So the most they may
    // take is asked of the account first, and held while they are made:
    // refused, with nothing taken, if that would pass its limit - one
    // object mapped again and again is stopped there, not when the
    // machine has nothing left. The tables made are counted when the
    // mapping's lock is let go, inside `map_object`; the hold goes after.
    if !process.account.charge(tables as u64) {
        return Err(Error::OutOfMemory);
    }
    let mapped = mm::with_share(tables, || map_object(&process, object, writable, private)).ok_or(Error::OutOfMemory);
    process.account.uncharge(tables as u64);
    mapped?
}

/// The most frames of page tables mapping `object` may take (k85-half-1,
/// `kernel64::memory::share::table_frames`): a paged object's present
/// pages, each maybe in a table of its own; a plain one's pages, but for
/// its 2 MiB windows `map_object` maps as one big page.
fn mapping_tables(object: &MemoryObject, private: bool) -> usize {
    use kernel64::memory::share::{big_windows, table_frames, SMALL};
    let pages = object.size() / PAGE_SIZE;
    // Small enough at its worst: no need to look closer.
    if table_frames(pages, pages) <= SMALL {
        return table_frames(pages, pages);
    }
    if let Some(paged) = object.pager() {
        let present = paged.with_pages(|list| list.iter().filter(|page| matches!(page, crate::memory_object::Page::Present(_))).count());
        return table_frames(pages, present as u64);
    }
    let all = object.frames();
    let plain = object.owned() && object.cache == Flags::NONE && !private;
    let big = if plain { big_windows(all) * BIG_PAGE_FRAMES as u64 } else { 0 };
    table_frames(all.len() as u64, (all.len() as u64).saturating_sub(big))
}

/// `map_memory`'s mapping, once its page tables have their share.
fn map_object(process: &Arc<Process>, object: &Arc<MemoryObject>, writable: bool, private: bool) -> Result<u64, Error> {
    let mapping = Mapping::Object(ObjectMapping { object: Arc::clone(object), writable, private });
    let mut mappings = process.mappings.lock();
    // On a 2 MiB boundary if it is that big, so its runs of 512 frames
    // can be big pages (K93).
    // Its size read once (the fourth review): a FILE object may grow on
    // another CPU meanwhile (SUPPLY_GROW), and this mapping is as long
    // as it was here - nothing past it is mapped below.
    let size = object.size();
    let align = if size >= BIG { BIG } else { PAGE_SIZE };
    process.room_for_region(&mut mappings)?;
    let start = mappings.allocate_aligned(size, align, mapping).ok_or(Error::OutOfMemory)?;

    // Never executable: shared memory is data. A page another process
    // can write must not be one this process can run (W^X across
    // processes).
    let mut flags = Flags::USER | mm::no_execute() | object.cache;
    // A private mapping's pages are the object's until written: never
    // writable here, whatever is asked - a write must fault and get its
    // copy (K201), or it would land in the object every other mapping
    // sees (Linux's Dirty COW, CVE-2016-5195, wrote a private mapping's
    // file this way). MEMORY_MAP never asks for both today; the paged
    // branch below took WRITABLE off, the plain one did not (cow-audit-1).
    if writable && !private {
        flags |= Flags::WRITABLE;
    }
    let mut tables = process.tables();
    let tables = tables.as_mut().ok_or(Error::InvalidArgument)?;
    // A paged object (K88): what is there now, under its pages' lock;
    // each other page on its first touch (`paged_fault`).
    if let Some(paged) = object.pager() {
        let flags = if private { flags.without(Flags::WRITABLE) } else { flags };
        paged.mapped_at(process, start);
        let mapped: Result<(), u64> = paged.with_pages(|pages| {
            mm::with_frames(|frames| {
                // Only this mapping's pages: the object may be longer now.
                for (n, frame, writable) in pages.premapped(size / PAGE_SIZE) {
                    let at = VirtAddr::new(start + n * PAGE_SIZE);
                    // A FILE object's clean page read-only (j79-shared-1):
                    // its first write must fault, to mark it dirty.
                    let flags = if writable { flags } else { flags.without(Flags::WRITABLE) };
                    tables.map(at, frame, PageSize::Size4K, flags, frames).map_err(|_| n)?;
                }
                Ok(())
            })
        });
        if let Err(done) = mapped {
            unmap_range(tables, start..start + (done + 1) * PAGE_SIZE);
            mappings.remove(start);
            return Err(Error::OutOfMemory);
        }
        if private {
            process.private_mappings.fetch_add(1, Ordering::Relaxed);
        }
        return Ok(start);
    }
    let all = object.frames();
    // Private: 4 KiB pages, each copied alone when written.
    let plain = object.owned() && object.cache == Flags::NONE && !private;
    let mapped = mm::with_frames(|frames| {
        let mut n = 0;
        while n < all.len() {
            let page = VirtAddr::new(start + n as u64 * PAGE_SIZE);
            // 512 frames side by side, on a 2 MiB boundary: one big page
            // (K93), so a 3 GiB object is 1536 entries, not 786432.
            let run = &all[n..all.len().min(n + BIG_PAGE_FRAMES)];
            // Plain memory only: a device's keeps its cache flags in
            // pages of 4 KiB, as ever. And only where nothing is left
            // in the window: an earlier mapping of 4 KiB pages there
            // leaves its (empty) table behind, and the window's entry
            // then is that table - the pages go into it instead. And
            // only where the tables take big pages at all: not on an
            // s390x without EDAT-1 (k172-3: `map` refuses them there,
            // and the refusal read as "out of frames").
            let big = plain
                && tables.big_pages()
                && run.len() == BIG_PAGE_FRAMES
                && page.is_aligned(BIG)
                && run[0].is_aligned(BIG)
                && run.iter().enumerate().all(|(i, f)| f.as_u64() == run[0].as_u64() + i as u64 * PAGE_SIZE)
                && tables.window_is_empty(page);
            let size = if big { PageSize::Size2M } else { PageSize::Size4K };
            if tables.map(page, run[0], size, flags, frames).is_err() {
                return Err(n); // out of frames for page tables
            }
            n += if big { BIG_PAGE_FRAMES } else { 1 };
        }
        Ok(())
    });
    if let Err(done) = mapped {
        unmap_range(tables, start..start + done as u64 * PAGE_SIZE);
        mappings.remove(start);
        return Err(Error::OutOfMemory);
    }
    if private {
        process.private_mappings.fetch_add(1, Ordering::Relaxed);
    }
    Ok(start)
}

/// Maps the pages of ports `ports` into the current process, on a
/// machine whose ports are memory (AArch64, K207): where all its ports
/// are - port `p` at the returned address + `p`. The 64 KiB for them is
/// reserved on the first call; each page is mapped as it is allowed, and
/// a port on a page not mapped faults, as an `in` of a port not allowed
/// does on a PC. Uncached: they are a device's registers.
#[allow(dead_code)] // the PC's ports are not memory
pub fn map_ports(ports: core::ops::Range<u32>) -> Result<u64, Error> {
    const ALL: u64 = 0x1_0000;
    let process = current().ok_or(Error::InvalidArgument)?;
    if ports.is_empty() || u64::from(ports.end) > ALL {
        return Err(Error::InvalidArgument);
    }
    // Every page asked for must be one the bus has.
    let first = ports.start & !(PAGE_SIZE as u32 - 1);
    let pages: Vec<(u64, u64)> = (first..ports.end)
        .step_by(PAGE_SIZE as usize)
        .map(|page| crate::arch::pci::ports_page(page).map(|physical| (u64::from(page), physical)))
        .collect::<Option<_>>()
        .ok_or(Error::NotFound)?;
    let cache = Flags::NO_CACHE | Flags::WRITE_THROUGH;
    let mut mappings = process.mappings.lock();
    let mut held = process.ports.lock();
    // Still there? Unmapped since, or never made: made now.
    let start = match held.as_ref() {
        Some((start, object)) if matches!(mappings.find(*start), Some((range, Mapping::Object(m))) if range.start == *start && Arc::ptr_eq(&m.object, object)) => *start,
        _ => {
            // The object stands for the 64 KiB; its frames are never all
            // mapped - only those of ports allowed.
            let first_port = crate::arch::pci::FIRST_PORT;
            let zero = crate::arch::pci::ports_page(first_port as u32).ok_or(Error::NotFound)? - first_port;
            let object = Arc::new(MemoryObject::device(zero, ALL, cache));
            let mapping = Mapping::Object(ObjectMapping { object: Arc::clone(&object), writable: true, private: false });
            process.room_for_region(&mut mappings)?;
            let start = mappings.allocate_aligned(ALL, ALL, mapping).ok_or(Error::OutOfMemory)?;
            *held = Some((start, object));
            start
        }
    };
    let flags = Flags::USER | Flags::WRITABLE | mm::no_execute() | cache;
    let mut tables = process.tables();
    let tables = tables.as_mut().ok_or(Error::InvalidArgument)?;
    mm::with_frames(|frames| {
        for (page, physical) in pages {
            let at = VirtAddr::new(start + page);
            if tables.translate(at).is_none() {
                tables.map(at, PhysAddr::new(physical), PageSize::Size4K, flags, frames).map_err(|_| Error::OutOfMemory)?;
            }
        }
        Ok(start)
    })
}

/// Removes the current process's mapping, or reserved memory, that
/// starts at `start`.
///
/// Its pages leave the tables first, under the locks. Then every CPU
/// that may remember them forgets (tlb.rs) - other threads of this
/// process may be running on other CPUs - and only then are frames
/// given back: an object's when its last reference goes, reserved
/// memory's here.
pub fn unmap_memory(start: u64) -> Result<u64, Error> {
    let process = current().ok_or(Error::InvalidArgument)?;
    unmap_memory_of(&process, start)
}

/// MEMORY_UNMAP's work, in `process` - the current one, or one a
/// debugger gives back memory of (op::FREE, k262-4).
fn unmap_memory_of(process: &Arc<Process>, start: u64) -> Result<u64, Error> {
    // The region is marked as leaving, not removed, and the mappings'
    // lock let go (K?-long-unmap): both locks keep interrupts off, and
    // a range all touched - 1.5 GiB is 393,216 pages - took seconds
    // under emulation in one hold. Marked, its addresses are not given
    // to a new mapping until the walk is done.
    let (range, mapping) = loop {
        let mut mappings = process.mappings.lock();
        match mappings.find_mut(start) {
            // An `mprotect` or `MADV_DONTNEED` of it under way: after it.
            Some((_, Mapping::Reserved(protections))) if protections.is_walked() => {
                drop(mappings);
                // A pause first: a yield with nobody else to run returns at
                // once (ipc-direct-1), and the lock is the other CPU's to take.
                core::hint::spin_loop();
                crate::threads::yield_now();
            }
            // A late image stays (shlib-8): dlclose unloads nothing, and
            // code other code points into must not go from under it.
            Some((range, Mapping::Image(_))) if range.start == start => return Err(Error::AccessDenied),
            // A reservation with a frozen page stays (webkit-1): unmapped,
            // its addresses could be given to a new reservation, writable,
            // and the frozen bytes' place written after all - by a program
            // that reserves until it lands there. Its end ends it.
            Some((range, Mapping::Reserved(protections))) if range.start == start && protections.any_frozen() => return Err(Error::AccessDenied),
            Some((range, value)) if range.start == start && !matches!(value, Mapping::Leaving) => {
                break (range.clone(), core::mem::replace(value, Mapping::Leaving));
            }
            _ => return Err(Error::InvalidArgument),
        }
    };
    let mut taken = Vec::new();
    // A private mapping's pages written are its own copies (K201),
    // given back like reserved memory's; the rest are the object's. Read
    // before they leave: nothing fills a page of a leaving region.
    let private = matches!(&mapping, Mapping::Object(ObjectMapping { private: true, .. }));
    if private {
        // Reads only: nothing told, nothing to forget.
        let _ = in_chunks(process, range.clone(), |tables, at, _| {
            // A table's entries in one walk (mem-fast-3), as below.
            let run_end = range.end.min(at.saturating_add(RUN * PAGE_SIZE));
            let ran = tables.rewrite_leaves(VirtAddr::new(at), VirtAddr::new(run_end), |_, frame, flags| {
                if flags.contains(Flags::OWNED) {
                    taken.push(frame);
                }
                kernel64::paging::Leaf::Keep
            });
            if let Some(next) = ran {
                return next.as_u64();
            }
            match tables.translate(VirtAddr::new(at)) {
                Some(translation) if translation.flags.contains(Flags::OWNED) => taken.push(translation.physical),
                _ => {}
            }
            at + PAGE_SIZE
        });
        process.private_mappings.fetch_sub(1, Ordering::Relaxed);
    }
    // A whole mapping: its big pages go whole (K91). Forgotten by the
    // shootdown below, on every CPU (`in_chunks`); made whatever the
    // walk found, as before.
    let mut frames = Vec::new();
    let told = in_chunks(process, range.clone(), |tables, at, forget| unmap_at(tables, at, range.end, &mut frames, forget));
    if let Mapping::Reserved(_) = &mapping {
        taken = frames;
    }
    // Nothing was mapped - memory reserved and never touched, as a big
    // mmap's tail often is - so no CPU can remember any of it (mem-fast-1):
    // no shootdown, whose new generation (`moved_on`) made every other
    // CPU running the process later drop all it held of it, and whose
    // fence and look at every CPU were most of an untouched mmap and
    // munmap's cost. `in_chunks` says whether any entry was taken out.
    if told {
        crate::tlb::shootdown(process, range.clone());
    }
    if !taken.is_empty() {
        mm::with_frames(|frames| taken.iter().for_each(|&frame| frames.free(frame)));
        process.uncharge_own(taken.len() as u64);
    }
    // Only now may the addresses be given out again. Its protection
    // ranges leave the count with it (map-limit-1), under the same lock.
    {
        let mut mappings = process.mappings.lock();
        mappings.remove(range.start);
        if let Mapping::Reserved(protections) = &mapping {
            process.pieces.fetch_sub(protections.changed(), Ordering::Relaxed);
        }
    }
    drop(mapping); // an object's last reference, maybe: frees its frames
    Ok(0)
}

/// MEMORY_RESERVE: `size` bytes of address space in the current process,
/// nothing in them yet; returns where. `flags` (`abi::reserve`): whether
/// writable, and the alignment asked for, if any (webkit-1).
pub fn reserve_memory(size: u64, flags: u64) -> Result<u64, Error> {
    let abi::reserve::Reserve { writable, align: asked } = abi::reserve::decode(flags).ok_or(Error::InvalidArgument)?;
    if size == 0 || size > abi::RESERVE_MAX {
        return Err(Error::InvalidArgument);
    }
    let process = current().ok_or(Error::InvalidArgument)?;
    let usual = if writable { Access::ReadWrite } else { Access::Read };
    // A big reservation (64 MiB or more: a heap's arena, a big mmap) on
    // a 2 MiB boundary, as map_memory's objects (K93): its touches are
    // then filled a big page at a time from its first byte. Page-aligned,
    // its first part-window was filled 4 KiB at a time and the window
    // holding a touch's end whole, 2 MiB more than touched - once
    // aslr-c-1 put C programs at random pages, the free space after them
    // was rarely on a boundary (bigmem64-test: "touching 64 MiB took
    // 67588 KiB", the full test of 2026-12-16). Not a thread's stack (8
    // MiB): aligned, its top window is wholly inside it, and the first
    // push took a whole big page - 60 threads' stacks 120 MiB, not 388
    // KiB (bigmem's stacks check, when every reservation from 2 MiB up
    // was aligned).
    let usual_align = if size >= 32 * BIG { BIG } else { PAGE_SIZE };
    // An alignment asked for (webkit-1: the Gigacage's 64 GiB) is at
    // least that - and a page, whatever the page size (AArch64's 16 and
    // 64 KiB). One the mapping area cannot hold at all - the 32-bit
    // layouts' 768 MiB, or a size and alignment past RISC-V's 160 GiB -
    // is the caller's mistake, not a full address space.
    let align = asked.max(usual_align);
    if !abi::reserve::fits(&MAPPING_AREA, size, align, PAGE_SIZE) {
        return Err(Error::InvalidArgument);
    }
    // Under the bound of regions (map-limit-1), as every region made.
    let mut mappings = process.mappings.lock();
    process.room_for_region(&mut mappings)?;
    mappings.allocate_aligned(size, align, Mapping::Reserved(Protections::new(usual))).ok_or(Error::OutOfMemory)
}

/// op::ALLOCATE (k262-4): `size` bytes for the debugger in `process`,
/// every page there now - zeroed frames of its own, counted against its
/// limit - with `access` (abi::debug::access). Recorded as reserved
/// memory, so that MEMORY_UNMAP's walk (op::FREE) and the end of the
/// process give the frames back as they give back a touched
/// reservation's; never filled by a fault, since no page of it is
/// missing. The frames are taken and zeroed before the locks, which
/// keep interrupts off.
pub fn debug_allocate(process: &Arc<Process>, size: u64, access: u64) -> Result<u64, Error> {
    use abi::debug::access::{EXECUTE, WRITE};
    let pages = abi::debug::allocate_pages(size, access, PAGE_SIZE).ok_or(Error::InvalidArgument)?;
    if !process.charge_own(pages) {
        return Err(Error::OutOfMemory);
    }
    let give_back = |frames: &[PhysAddr]| {
        mm::with_frames(|all| frames.iter().for_each(|&frame| all.free(frame)));
        process.uncharge_own(pages);
    };
    let mut frames = Vec::with_capacity(pages as usize);
    for _ in 0..pages {
        let Some(frame) = mm::program_frame() else {
            give_back(&frames);
            return Err(Error::OutOfMemory);
        };
        // SAFETY: a fresh frame, through the direct map or a temporary
        // mapping - high memory on 32 bits (k175-8: `program_frame`
        // gives it first; stack-night-1 joined k262-4 with it).
        mm::with_page(frame, |there| unsafe { there.write_bytes(0, PAGE_SIZE as usize) });
        frames.push(frame);
    }
    let mut flags = Flags::USER | Flags::OWNED;
    if access & WRITE != 0 {
        flags |= Flags::WRITABLE;
    }
    if access & EXECUTE == 0 {
        flags |= mm::no_execute();
    }
    let usual = if access & WRITE != 0 { Access::ReadWrite } else { Access::Read };
    let mut mappings = process.mappings.lock();
    let room = process.room_for_region(&mut mappings);
    let Some(start) = room.ok().and_then(|()| mappings.allocate_aligned(pages * PAGE_SIZE, PAGE_SIZE, Mapping::Reserved(Protections::new(usual)))) else {
        drop(mappings);
        give_back(&frames);
        return Err(Error::OutOfMemory);
    };
    let mut guard = process.tables();
    let mut mapped = 0;
    if let Some(tables) = guard.as_mut() {
        for (n, &frame) in frames.iter().enumerate() {
            let at = VirtAddr::new(start + n as u64 * PAGE_SIZE);
            if tables.map(at, frame, PageSize::Size4K, flags, &mut mm::LockedFrames).is_err() {
                break;
            }
            mapped += 1;
        }
        if mapped < frames.len() {
            // The page tables' own frames ran out: undone. The pages
            // were never the program's to use, so nothing remembers them.
            let _ = unmap_range(tables, start..start + mapped as u64 * PAGE_SIZE);
        }
    }
    drop(guard);
    if mapped < frames.len() {
        mappings.remove(start);
        drop(mappings);
        give_back(&frames);
        return Err(Error::OutOfMemory);
    }
    drop(mappings);
    mmu::commit_mappings();
    Ok(start)
}

/// op::FREE (k262-4): the memory op::ALLOCATE put at `start` in
/// `process`, given back as MEMORY_UNMAP gives back a reservation.
/// The caller checks that `start` is one of the debugger's.
pub fn debug_free(process: &Arc<Process>, start: u64) -> Result<u64, Error> {
    unmap_memory_of(process, start)
}

/// The flags of a touched page of reserved memory with `access`
/// (protections.rs, `Access::page_flags`).
fn reserved_flags(access: Access) -> Flags {
    access.page_flags(mm::no_execute())
}

/// The pages `start..start+length` of the current process, checked:
/// whole pages, not empty, all in one reservation.
fn reserved_range(mappings: &Regions<Mapping>, start: u64, length: u64) -> Result<core::ops::Range<u64>, Error> {
    if !start.is_multiple_of(PAGE_SIZE) || !length.is_multiple_of(PAGE_SIZE) || length == 0 {
        return Err(Error::InvalidArgument);
    }
    let end = start.checked_add(length).ok_or(Error::BadAddress)?;
    match mappings.find(start) {
        Some((range, Mapping::Reserved(_))) if end <= range.end => Ok(start..end),
        _ => Err(Error::BadAddress),
    }
}

/// MEMORY_PROTECT: gives the pages `start..start+length` of a
/// reservation the access `access`. The record changes for every page;
/// pages already touched get new flags at once, keeping their frames.
/// Then every CPU forgets the old ones (tlb.rs), since a thread on
/// another CPU may still have a page's old access cached.
///
/// Code (jit-1, READ_EXECUTE): only with `jit`, the jit handle, and as
/// the record allows (`Protections::check`: from read or read and write,
/// and never out of code again). Writable pages are made read-only
/// first and every CPU told - from then on no thread can write them -
/// then the instruction caches are made right for what was written, and
/// only then are the pages mapped to be run, and every CPU told again.
/// No page is ever writable and runnable at once, on any CPU: not even
/// through an old translation another CPU still holds. The range is
/// marked as walked through both steps, so a fault there, another
/// MEMORY_PROTECT of it or its unmapping waits for the end.
///
/// Frozen (webkit-1, `abi::access::FROZEN`): as any other access for a
/// reservation, under `Protections::check`'s one-way rule; and the
/// program's own writable image pages too (`freeze_image`).
pub fn protect_memory(start: u64, length: u64, access: u64, jit: u64) -> Result<u64, Error> {
    let access = Access::from_abi(access).ok_or(Error::InvalidArgument)?;
    if access == Access::ReadExecute && !crate::ipc::holds_jit(jit) {
        return Err(Error::AccessDenied);
    }
    let process = current().ok_or(Error::InvalidArgument)?;
    if access.is_frozen() {
        if let Some(done) = freeze_image(&process, start, length, access) {
            return done;
        }
    }
    let (range, writable) = {
        let mut mappings = begin_walk(&process, start, length)?;
        // Every big page in the range in pages of 4 KiB first (K91), before
        // anything changes: the walk below changes pages one by one.
        let split = {
            let mut tables = process.tables();
            match tables.as_mut() {
                Some(tables) => split_big(tables, &(start..start + length), true),
                None => Err(Error::InvalidArgument),
            }
        };
        let Some((_, Mapping::Reserved(protections))) = mappings.find_mut(start) else { unreachable!("checked by begin_walk") };
        if let Err(error) = split {
            protections.end_walk();
            return Err(error);
        }
        let range = start..start + length;
        // Code stays code; code only from what could be read (jit-1).
        // Frozen stays frozen, never more (webkit-1).
        if protections.check(range.clone(), access).is_err() {
            protections.end_walk();
            return Err(Error::AccessDenied);
        }
        let writable = protections.any_in(range.clone(), |was| was == Access::ReadWrite);
        // Its ranges are records of the kernel's heap (map-limit-1): a
        // change that would take the process past abi::MAPPINGS_MAX, or
        // find no room in the heap, is refused - OutOfMemory, as Linux's
        // mprotect past vm.max_map_count - and nothing changes.
        let before = protections.changed();
        let records = mappings.len() + process.pieces.load(Ordering::Relaxed);
        let room = abi::MAPPINGS_MAX.saturating_sub(records);
        let Some((_, Mapping::Reserved(protections))) = mappings.find_mut(start) else { unreachable!("checked by begin_walk") };
        // The new list from the heap's share too (k85-half-1), as the
        // regions' list grows (`room_for_region`).
        let bytes = ((before + 2) * core::mem::size_of::<(core::ops::Range<u64>, Access)>()) as u64;
        let set = mm::with_heap_share(bytes, || protections.set_within(range.clone(), access, room)).unwrap_or(Err(kernel64::protections::Full::Heap));
        if let Err(refused) = set {
            protections.end_walk();
            if refused == kernel64::protections::Full::Records {
                process.say_full();
            }
            return Err(Error::OutOfMemory);
        }
        let after = protections.changed();
        // More or fewer: never both, and never past the room.
        if after >= before {
            process.pieces.fetch_add(after - before, Ordering::Relaxed);
        } else {
            process.pieces.fetch_sub(before - after, Ordering::Relaxed);
        }
        (range, writable)
    };
    if access == Access::ReadExecute {
        // Step 1: no CPU may write them any more.
        if writable {
            retag(&process, range.clone(), Access::Read);
        }
        // Step 2: the caches, then runnable. AArch64 and ARMv7 clean
        // each page's data cache lines to where instructions are fetched
        // from, page by page below, and drop every instruction cache
        // (`ic ialluis`; ARMv7's ICIALLUIS and BPIALLIS - all CPUs);
        // PowerPC64, MIPS64 and SPARC64 work by address too, page by
        // page below (`code_page`). RISC-V's `fence.i` (RV64 and RV32),
        // here and on every other hart through the SBI, and LoongArch's
        // `ibar` need no address: once, before any page can be run. The
        // PC (x86_64, i686) keeps instruction fetches coherent with
        // writes: nothing beyond the shootdowns. So does s390x
        // (ports-64-jit-1): z/Architecture has no cache instruction at
        // all - a store into the instruction stream is seen by every
        // CPU once it serialises, and each CPU that runs the page has
        // serialised by then (the shootdown's purge, the return to the
        // program); its step is a serialisation here, `bcr 15,0`.
        #[cfg(not(any(target_arch = "aarch64", target_arch = "arm", target_arch = "powerpc64", target_arch = "mips64", target_arch = "sparc64")))]
        {
            mmu::code_written(core::ptr::null(), 0);
            CODE_CACHE_STEPS.fetch_add(1, Ordering::Relaxed);
        }
    }
    retag(&process, range, access);
    end_walk(&process, start);
    // MIPS64 (ports-64-jit-1): `synci` (each page, `code_page`) is this
    // CPU's own, so every other CPU drops its instruction cache and
    // answers before the call returns - after the walk, with no lock
    // held: a CPU spinning on the tables' lock with interrupts off (a
    // fault of another thread) would never answer.
    #[cfg(target_arch = "mips64")]
    if access == Access::ReadExecute {
        mmu::code_written_on_others();
    }
    Ok(0)
}

/// MEMORY_PROTECT with FROZEN of the program's own image (webkit-1):
/// whole pages of its writable segments (`Process::data`) made
/// read-only or out of reach for good. None if `start..start+length`
/// is not in them - the caller then takes it as a reservation's (and
/// anything else stays BadAddress there); InvalidArgument for pages not
/// whole.
///
/// The range is recorded first, under the mappings' lock - a fill holds
/// it, so none is half way - and from then on every path that gives an
/// image page access asks the record: `fill` (a first touch of .bss,
/// and the upgrade of a page present read-only, `written_at_last`),
/// `copy_on_write` (a page still the sealed file's), the debugger's
/// `zeroed_page` and `own_copy`. Then each page already there is made
/// read-only or out of reach in the tables, as the record says at that
/// moment - so two freezes at once end as the later record says - and
/// every CPU the process may be on forgets the old entries before the
/// call returns (tlb.rs). A page's frame stays what it was: the
/// program's own (OWNED), or its sealed file's (K87), which stays the
/// file's.
fn freeze_image(process: &Arc<Process>, start: u64, length: u64, access: Access) -> Option<Result<u64, Error>> {
    let end = start.checked_add(length)?;
    let inside = process.data.iter().any(|data| data.start <= start && start < data.end);
    if !inside {
        return None;
    }
    if !start.is_multiple_of(PAGE_SIZE) || !length.is_multiple_of(PAGE_SIZE) || length == 0 {
        return Some(Err(Error::InvalidArgument));
    }
    // All of it in one run of writable pages: not past .bss's end into
    // whatever lies after, nor over a RELRO page between two runs.
    if !process.data.iter().any(|data| data.start <= start && end <= data.end) {
        return Some(Err(Error::BadAddress));
    }
    let range = start..end;
    {
        let _mappings = process.mappings.lock();
        let recorded = process.frozen.lock().freeze(range.clone(), access);
        match recorded {
            Ok(()) => {}
            Err(FreezeRefused::Widening) => return Some(Err(Error::AccessDenied)),
            Err(FreezeRefused::TooMany) => return Some(Err(Error::OutOfMemory)),
        }
    }
    let told = in_chunks(process, range.clone(), |tables, at, forget| {
        if let Some(translation) = tables.translate(VirtAddr::new(at)) {
            // Asked again, with the tables' lock held: a freeze to less
            // that came between recorded its access, and it wins.
            let now = process.frozen.lock().at(at).unwrap_or(access);
            let mut flags = translation.flags.without(Flags::WRITABLE);
            if now == Access::FrozenNone {
                flags = flags.without(Flags::USER);
            }
            if flags != translation.flags {
                let frame = translation.physical.align_down(PAGE_SIZE);
                tables.unmap(VirtAddr::new(at));
                forget.page(at);
                // Its tables are there (it was mapped): this takes no
                // frame and cannot fail.
                let _ = tables.map(VirtAddr::new(at), frame, PageSize::Size4K, flags, &mut mm::LockedFrames);
                mmu::commit_mappings();
            }
        }
        at + PAGE_SIZE
    });
    if told {
        crate::tlb::shootdown(process, range);
    }
    Some(Ok(0))
}

/// Whether `address`, a page of the program's own image, is frozen, and
/// how (webkit-1): what `fill` and the others ask before they give it
/// access.
fn frozen_image(process: &Process, address: u64) -> Option<Access> {
    process.frozen.lock().at(address)
}

/// The pages of `range` already touched get the flags of `access` - a
/// chunk at a time, the locks let go between (K?-long-unmap); a fault in
/// the range waits meanwhile, as the caller marked it walked. Only the
/// pages that are there (`next_page`), and without the frame allocator's
/// lock: no frame is taken here (K?-oom-stall). Both were held for the
/// whole walk - every page of a 64 GiB `mmap(PROT_NONE)`, seconds under
/// emulation with interrupts off. Every CPU has forgotten the old flags
/// when this returns.
///
/// Made code (jit-1): each page's frame is first given to `code_page`,
/// AArch64's cache maintenance. The shared zero page (K92) - a page read
/// but never written - is never run: it stays read-only, not runnable.
fn retag(process: &Arc<Process>, range: core::ops::Range<u64>, access: Access) {
    let flags = reserved_flags(access);
    let mut changed = false;
    // Whether no page changed lost anything (mem-fast-1): then no other
    // CPU need be told (`loses_nothing`).
    let mut nothing_lost = true;
    // `changed` is set with each page told, so it is what in_chunks says.
    let _ = in_chunks(process, range.clone(), |tables, at, forget| {
        // The pages of one table of entries in one walk (mem-fast-3), at
        // most RUN of them, so that a chunk is still CHUNK pages.
        let run_end = range.end.min(at.saturating_add(RUN * PAGE_SIZE));
        let mut changed_pages = Emptied::new();
        let ran = tables.rewrite_leaves(VirtAddr::new(at), VirtAddr::new(run_end), |page, frame, old| {
            changed_pages.note(page.as_u64());
            // As below, page by page.
            let flags = if frame == mm::zero_frame() {
                flags.without(Flags::OWNED).without(Flags::WRITABLE) | mm::no_execute()
            } else {
                if access == Access::ReadExecute {
                    code_page(frame);
                }
                flags
            };
            nothing_lost &= loses_nothing(old, flags);
            changed = true;
            kernel64::paging::Leaf::Flags(flags)
        });
        // Forgotten after the entries are written, as unmap_at's.
        changed_pages.forget(forget);
        if let Some(next) = ran {
            mmu::commit_mappings();
            return next.as_u64();
        }
        // A big page there (`split_big` splits those cut by the range
        // first): as it was, page by page.
        let old = tables.translate(VirtAddr::new(at)).map(|translation| translation.flags);
        if let Some(frame) = tables.unmap(VirtAddr::new(at)) {
            // Forgotten when the chunk ends (AArch64, `Forget`) or by the
            // shootdown below (elsewhere, `in_chunks`): the same frame
            // mapped again with other access only, which needs no break
            // before the make on AArch64; until then a CPU may still use
            // the old access, as it may until any change is forgotten.
            forget.page(at);
            // The zero page (K92) stays read-only and not owned,
            // whatever the access: a write still gets its own frame. And
            // never code: nothing was written there.
            let flags = if frame == mm::zero_frame() {
                flags.without(Flags::OWNED).without(Flags::WRITABLE) | mm::no_execute()
            } else {
                if access == Access::ReadExecute {
                    code_page(frame);
                }
                flags
            };
            nothing_lost &= old.is_some_and(|old| loses_nothing(old, flags));
            // The tables for this page are there (it was mapped), so
            // mapping it again takes no frame and cannot fail.
            let _ = tables.map(VirtAddr::new(at), frame, PageSize::Size4K, flags, &mut mm::LockedFrames);
            mmu::commit_mappings();
            changed = true;
        }
        at + PAGE_SIZE
    });
    if changed && !(nothing_lost && GAINS_NEED_NO_SHOOTDOWN) {
        crate::tlb::shootdown(process, range);
    }
}

/// Whether a CPU still holding a page's old translation after a change
/// that took nothing away (`loses_nothing`) is safe
/// without being told (mem-fast-1): on the PC a page fault drops the
/// faulting address's TLB entry (Intel's SDM, 4.10.4.1; AMD the same),
/// so a write through the old read-only entry faults once, finds the
/// page writable (`fault_in_now`: Filled) and runs again through the new
/// one. Linux skips the flush for such a change on x86 too
/// (`pte_flags_need_flush`). An `mprotect` back to writable then costs
/// no shootdown. Not elsewhere: AArch64 may keep an entry that faulted,
/// and the other ports are not checked for it.
const GAINS_NEED_NO_SHOOTDOWN: bool = cfg!(any(target_arch = "x86_64", target_arch = "x86"));

/// Whether going from a page's `old` flags to `new` takes nothing away:
/// WRITABLE kept or gained (the zero page stays read-only, unchanged),
/// and the rest - runnable, the program's, its own frame - the same.
/// Less of anything, or more of anything else (runnable: a fetch's
/// fault is not tried again), needs every CPU told.
fn loses_nothing(old: Flags, new: Flags) -> bool {
    let same = |flag: Flags| old.contains(flag) == new.contains(flag);
    (!old.contains(Flags::WRITABLE) || new.contains(Flags::WRITABLE)) && same(Flags::NO_EXECUTE) && same(Flags::USER) && same(Flags::OWNED)
}

/// A page about to be run (jit-1), written as data: on AArch64 and
/// ARMv7 its data cache lines go to where instructions are fetched from
/// (DC CVAU; ARMv7's DCCMVAU) and every CPU's instruction cache forgets
/// what it held (`mmu::code_written`). Through the kernel's own mapping
/// of the frame - the direct map, or on ARMv7 a temporary one for a
/// frame of high memory (`mm::with_page`): the data cache behaves as
/// physically tagged, and the instruction caches are dropped whole.
///
/// The 64-bit ports by address too (ports-64-jit-1), each through
/// `mmu::code_written` on the kernel's mapping of the frame:
/// - PowerPC64: `dcbst` per line, `sync`, `icbi` per line, `sync`,
///   `isync`. `icbi` is performed on every CPU's instruction cache (the
///   ISA's coherence-required storage), and every other CPU enters the
///   program through `rfid`, which is context-synchronising - so this
///   CPU's steps are every CPU's.
/// - MIPS64: `synci` per line (SYNCI_Step) - the data cache line
///   written back, this CPU's instruction cache line dropped - between
///   `sync`s, then an instruction hazard barrier (`jr.hb`). `synci` is
///   only this CPU's on the cores here: the other CPUs drop their
///   instruction caches once the walk is over (`protect_memory`).
/// - SPARC64: `flush` every 8 bytes - each doubleword's instruction
///   fetches made consistent with the stores, the pipeline's too
///   (UltraSPARC's instruction cache follows stores, but the V9 manual
///   asks for the FLUSH all the same).
///
/// Elsewhere nothing per page (`protect_memory` fenced once).
fn code_page(frame: PhysAddr) {
    #[cfg(any(target_arch = "aarch64", target_arch = "arm", target_arch = "powerpc64", target_arch = "mips64", target_arch = "sparc64"))]
    {
        mm::with_page(frame, |page| mmu::code_written(page, PAGE_SIZE as usize));
        CODE_CACHE_STEPS.fetch_add(1, Ordering::Relaxed);
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "arm", target_arch = "powerpc64", target_arch = "mips64", target_arch = "sparc64")))]
    let _ = frame;
}

/// The instruction-cache steps made for code made at run time since
/// boot (ports-32-jit-1): one per page made code on AArch64, ARMv7,
/// PowerPC64, MIPS64 and SPARC64, one per MEMORY_PROTECT to code
/// elsewhere (s390x's included). selftest's `jit` check
/// counts them - a step left out is otherwise invisible under QEMU,
/// whose translated code follows writes by itself.
static CODE_CACHE_STEPS: AtomicU64 = AtomicU64::new(0);

/// CODE_CACHE_STEPS's count. Read by selftest's `jit` check on the
/// ports only (the PC and AArch64 run jitcheck from a disk instead), so
/// unused elsewhere (stack-night-1: x86_64's build warned; to be carried
/// by ports-64-jit-1).
#[cfg_attr(
    not(any(
        target_arch = "x86",
        target_arch = "arm",
        target_arch = "riscv32",
        target_arch = "loongarch64",
        target_arch = "powerpc64",
        target_arch = "s390x",
        target_arch = "mips64",
        target_arch = "sparc64"
    )),
    allow(dead_code)
)]
pub fn code_cache_steps() -> u64 {
    CODE_CACHE_STEPS.load(Ordering::Relaxed)
}

/// MEMORY_DISCARD: gives back the frames of the pages
/// `start..start+length` of a reservation, which stays: each page is
/// zeroed again when next touched. As `unmap_memory`, the pages leave
/// the tables and every CPU forgets them before the frames are freed -
/// a chunk at a time, a fault in the range waiting meanwhile.
pub fn discard_memory(start: u64, length: u64) -> Result<u64, Error> {
    let process = current().ok_or(Error::InvalidArgument)?;
    if let Some(done) = discard_paged(&process, start, length) {
        return done;
    }
    let range = {
        let mut mappings = begin_walk(&process, start, length)?;
        // Frozen pages keep their bytes (webkit-1): given back, they
        // would read as zeros - a write by another name.
        if let Some((_, Mapping::Reserved(protections))) = mappings.find_mut(start) {
            if protections.any_in(start..start + length, Access::is_frozen) {
                protections.end_walk();
                return Err(Error::AccessDenied);
            }
        }
        // A big page only partly given back is split first (K91).
        let split = {
            let mut tables = process.tables();
            match tables.as_mut() {
                Some(tables) => split_big(tables, &(start..start + length), false),
                None => Err(Error::InvalidArgument),
            }
        };
        if let Err(error) = split {
            if let Some((_, Mapping::Reserved(protections))) = mappings.find_mut(start) {
                protections.end_walk();
            }
            return Err(error);
        }
        start..start + length
    };
    let mut taken = Vec::new();
    // Whenever a page left the tables, not only when a frame came back
    // (unmap-walk-1's bug 1): the zero page (K92) is taken out but never
    // given back, so a range only read had nothing in `taken` - and the
    // other CPUs went on seeing zeros where a later write maps a frame.
    let told = in_chunks(&process, range.clone(), |tables, at, forget| unmap_at(tables, at, range.end, &mut taken, forget));
    if told {
        crate::tlb::shootdown(&process, range);
    }
    if !taken.is_empty() {
        mm::with_frames(|frames| taken.iter().for_each(|&frame| frames.free(frame)));
        process.uncharge_own(taken.len() as u64);
    }
    end_walk(&process, start);
    Ok(0)
}

/// MEMORY_DISCARD in a writable mapping of a ZERO object (K208): each
/// page there taken out of every mapping, as an eviction does, and its
/// frame freed - Fresh again, zeroed at its next touch, its copy at the
/// pager never asked for. None if the range is not in such a mapping.
fn discard_paged(process: &Arc<Process>, start: u64, length: u64) -> Option<Result<u64, Error>> {
    if !start.is_multiple_of(PAGE_SIZE) || !length.is_multiple_of(PAGE_SIZE) || length == 0 {
        return None;
    }
    let (object, at) = {
        let mappings = process.mappings.lock();
        match mappings.find(start) {
            Some((range, Mapping::Object(mapping)))
                if mapping.writable && !mapping.private && mapping.object.pager().is_some_and(|paged| paged.zero) && start.checked_add(length).is_some_and(|end| end <= range.end) =>
            {
                (Arc::clone(&mapping.object), range.start)
            }
            _ => return None,
        }
    };
    let paged = object.pager()?;
    let mut mappings = paged.mappings();
    let first = (start - at) / PAGE_SIZE;
    let mut freed = 0;
    // The pager told which pages it may forget (K291): in runs, as the
    // pages are dropped, never one message a page - and each page's
    // STORE count, read as it was dropped, keeps a FORGET that comes
    // after the page was stored again from costing those bytes
    // (`Forgets`). Sent without waiting (`Paged::forget`).
    let mut forgets = crate::memory_object::Forgets::new();
    let mut send = |first: u64, counts: &[u16]| paged.forget(first, counts);
    for n in first..first + length / PAGE_SIZE {
        // A page on its way out (Evicting: it would end Missing, its
        // stored copy asked for again) is waited out first, as a toucher
        // waits - an eviction always ends - then discarded (K291): zero
        // at its next touch. One on its way in (Asked) is not waited for:
        // its pager may be gone (the review of k291-1: a wait for ever,
        // under the heap's lock) - `begin_discard` makes it Fresh, and
        // the pager's answer, if it comes, is passed over. A wait cut
        // short (a kill, a signal) ends the discard there, Interrupted:
        // the pages before it are discarded, this one and those after
        // are not.
        // A page being filled (Filling, K92) is waited out too: its
        // filler is taking the zero page out of every mapping, and ends.
        if !paged.changed.wait_while(|| matches!(paged.page(n), crate::memory_object::Page::Evicting(_) | crate::memory_object::Page::Filling(_))) {
            if let Some(account) = object.account() {
                account.uncharge(freed);
            }
            // The pages dropped before it, told all the same.
            forgets.end_run(&mut send);
            return Some(Err(Error::Interrupted));
        }
        let frame = match paged.begin_discard(n) {
            (crate::memory_object::Discard::Frame(frame), stores) => {
                forgets.dropped(n, stores, &mut send);
                frame
            }
            (crate::memory_object::Discard::Dropped { .. }, stores) => {
                forgets.dropped(n, stores, &mut send);
                continue;
            }
            // Not dropped: not told - a page touched again since the
            // wait is its toucher's, and its STOREs the pager's to keep.
            (crate::memory_object::Discard::Passed, _) => {
                forgets.end_run(&mut send);
                continue;
            }
        };
        // A mapping made since the look above may hold the page, as for
        // an eviction (evict-race-1): looked at again.
        paged.mappings_since(&mut mappings);
        for (holder, mapped_at) in &mappings.0 {
            unmap_paged(holder, &object, *mapped_at, n, frame);
        }
        paged.end_discard(n);
        mm::with_frames(|frames| frames.free(frame));
        freed += 1;
    }
    forgets.end_run(&mut send);
    if let Some(account) = object.account() {
        account.uncharge(freed);
    }
    Some(Ok(0))
}

/// Checks `start..start+length` (`reserved_range`) and marks it as being
/// walked in its reservation's record (K?-long-unmap), waiting first for
/// any walk already under way there. Returns with the mappings' lock
/// held, for the caller's first changes; the walk itself is done
/// without it (`in_chunks`), and ended with `end_walk`.
fn begin_walk(process: &Process, start: u64, length: u64) -> Result<IrqLockGuard<'_, Regions<Mapping>>, Error> {
    loop {
        let mut mappings = process.mappings.lock();
        let range = reserved_range(&mappings, start, length)?;
        let Some((_, Mapping::Reserved(protections))) = mappings.find_mut(start) else { unreachable!("reserved_range said so") };
        if protections.begin_walk(range) {
            return Ok(mappings);
        }
        drop(mappings);
        // A pause first: a yield with nobody else to run returns at once
        // (ipc-direct-1), and the lock is the walker's to take.
        core::hint::spin_loop();
        crate::threads::yield_now();
    }
}

/// The walk `begin_walk` marked at `start` is over.
fn end_walk(process: &Process, start: u64) {
    // Still there: an unmapping waits for the walk to end.
    if let Some((_, Mapping::Reserved(protections))) = process.mappings.lock().find_mut(start) {
        protections.end_walk();
    }
}

/// MEMORY_LIMIT: lowers the current process's limit to `bytes`, if
/// lower (0 only asks); the limit now, in bytes.
pub fn memory_limit(bytes: u64) -> Result<u64, Error> {
    let process = current().ok_or(Error::InvalidArgument)?;
    let pages = if bytes == 0 { process.account.limit() } else { process.account.lower_limit(bytes / PAGE_SIZE) };
    Ok(pages * PAGE_SIZE)
}

/// MEMORY_USED: the bytes counted against the current process.
pub fn memory_used() -> Result<u64, Error> {
    Ok(current().ok_or(Error::InvalidArgument)?.account.used() * PAGE_SIZE)
}

/// What became of a page fault in user mode.
pub enum Fault {
    /// The page was reserved, and has a frame now (or had one already,
    /// filled by another thread meanwhile): run the instruction again.
    Filled,
    /// Not reserved, or not for this kind of access: the program broke
    /// a rule.
    NotOurs,
    /// Reserved, but the process is at its limit: (pages used, limit).
    OverLimit(u64, u64),
    /// Reserved, but the machine has no frame left.
    NoMemory,
    /// Its pager said the page cannot be had (K294): ended, said so.
    Lost,
    /// Its pager is gone, and no new one was attached in time - or none
    /// will come (k88-restart-1, MEMORY_ATTACH): a SIGBUS, as a touch of
    /// a file's page past its end is on Unix (`signals::bus_error`). A
    /// system call's touch fails with BadAddress.
    PagerGone,
}

/// A user-mode access to `address` (a write if `write`) found no page.
/// If the address is reserved, the page is filled now - or, with no
/// frame left and a memory manager there (K86), once there is one.
pub fn fault_in(address: u64, write: bool) -> Fault {
    crate::tracing::point(abi::trace::kind::FAULT, address);
    waiting_for_memory(|| fault_in_now(address, write))
}

/// A user-mode instruction fetch at `address` found no page: one of the
/// program's file pages (J29 part 2), its code, not read in yet - or put
/// back by memory short - is mapped now, asked of its pager first if need
/// be. Nothing else is filled for a fetch: NotOurs.
pub fn fetch_in(address: u64) -> Fault {
    crate::tracing::point(abi::trace::kind::FAULT, address);
    waiting_for_memory(|| match current() {
        Some(process) => file_fault(&process, address, false).unwrap_or(Fault::NotOurs),
        None => Fault::NotOurs,
    })
}

/// `touch` tried, and again while it finds no memory and a memory
/// manager may make some (K86).
fn waiting_for_memory(touch: impl Fn() -> Fault) -> Fault {
    match touch() {
        Fault::NoMemory => {}
        fault => return fault,
    }
    // No lock is held here. Tried again at every tick, rather than when
    // the count of free frames says so: what is free may still not be
    // what this touch needs (another CPU's own frames, two for a table).
    let Some(waiting) = crate::pressure::Waiting::begin() else { return Fault::NoMemory };
    loop {
        match waiting.a_tick() {
            crate::pressure::Waited::Tick => {}
            crate::pressure::Waited::TooLong => return Fault::NoMemory,
            // A kill or a signal, taken on the way back to the program,
            // whose instruction then runs again.
            crate::pressure::Waited::CutShort => return Fault::Filled,
        }
        match touch() {
            Fault::NoMemory => {}
            fault => return fault,
        }
    }
}

fn fault_in_now(address: u64, write: bool) -> Fault {
    let Some(process) = current() else { return Fault::NotOurs };
    if write {
        if let Some(fault) = copy_on_write(&process, address) {
            return fault;
        }
    }
    if let Some(fault) = file_fault(&process, address, write) {
        return fault;
    }
    let mut shoot = false;
    let fault = {
        let mut mappings = process.mappings.lock();
        // A paged object's page: `paged_fault`, which takes the locks
        // itself. Asked here, under the lock taken anyway (mem-fast-2):
        // a fault of reserved memory - nearly every one - took the lock
        // and looked for its mapping once more for that alone.
        let mut found_mapping = FoundMapping::at(&mappings, address);
        if found_mapping == FoundMapping::Paged {
            drop(mappings);
            if let Some(fault) = paged_fault(&process, address, write) {
                return fault;
            }
            // Unmapped meanwhile: on as for any other address.
            mappings = process.mappings.lock();
            found_mapping = FoundMapping::at(&mappings, address);
        }
        // Its pages are being changed, a chunk at a time with the locks
        // let go between (K?-long-unmap): the instruction runs again
        // once the walker has had the CPU - by then this page is
        // settled, or will be at a later try. Not NotOurs: the memory
        // is still the program's. The CPU is given up first (below, no
        // lock held), so that on one CPU the toucher does not spin its
        // whole time slice while the walker waits to run; a fault may
        // wait here, as a paged one already does (`paged_fault`).
        if matches!(found_mapping, FoundMapping::Walked(_)) {
            drop(mappings);
            crate::threads::yield_now();
            return Fault::Filled;
        }
        let mut tables = process.tables();
        let Some(tables) = tables.as_mut() else { return Fault::NotOurs };
        // The commonest fault (ipc-fast-2): a read of memory never
        // written, given the shared zero page (K92) as `fill` gives it -
        // with one walk of the tables, mapping it where no entry is,
        // where `translate` and then `map` walked them twice. The
        // mapping looked for once, here, for the same reason. An entry
        // there already (another thread's fault, or a page read before
        // and mapped since) is the old way's: `translate`, below.
        let mut seen = None;
        if !write {
            match zero_page_read(&process, tables, address, found_mapping) {
                ZeroRead::Done(fault) => return fault,
                // The entry its walk found: not walked again below.
                ZeroRead::There(translation) => seen = Some(translation),
                ZeroRead::NotTried => {}
            }
        }
        // Mapped since the fault (cow-race-1): a write's copy of a page
        // still its file's (K87, `own_copy`) takes the page's entry
        // away, flushes it and maps the copy - AArch64's break before
        // make, and the same order on every CPU - and another thread's
        // read in between finds no entry. With both locks held here the
        // copy is done: the instruction runs again. Before, a page of
        // the program's image - in no Reserved mapping - was NotOurs at
        // once, and the program was killed for reading its own data
        // (5 of 100 runs of aarch64-thread-test, 2026-12-15: `threads`,
        // "user read at 0x4420f0: not mapped").
        // A user page only: RISC-V sends every load fault here, a read of
        // the kernel's half too (`peek`) - mapped, in these same tables,
        // but never the program's; taken as Filled, it would fault for
        // ever. A write to a page mapped read-only goes on to `fill` as
        // before (the zero page's first write).
        let found = seen.or_else(|| tables.translate(VirtAddr::new(address & !(PAGE_SIZE - 1))));
        if let Some(translation) = found {
            let users = translation.flags.contains(Flags::USER);
            if users && (!write || translation.flags.contains(Flags::WRITABLE)) {
                return Fault::Filled;
            }
        }
        fill(&process, &mappings, tables, address, write, found, found_mapping, &mut shoot)
    };
    if shoot {
        let page = address & !(PAGE_SIZE - 1);
        crate::tlb::shootdown(&process, page..page + PAGE_SIZE);
    }
    fault
}

/// What a fault's address is in, among the process's mappings - looked
/// for once a fault (ipc-fast-2), where it was looked for three times.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FoundMapping {
    /// A paged object's mapping (K88): `paged_fault`.
    Paged,
    /// Reserved memory whose pages a long walk is changing now: run
    /// again once the walker has had the CPU (a fault). The access its
    /// page allows, for `user_page`, which goes on.
    Walked(Access),
    /// Reserved memory, this the access its page allows.
    Reserved(Access),
    /// Anything else, or nothing.
    Other,
}

impl FoundMapping {
    fn at(mappings: &Regions<Mapping>, address: u64) -> FoundMapping {
        match mappings.find(address) {
            Some((_, Mapping::Object(mapping))) if mapping.object.pager().is_some() => FoundMapping::Paged,
            Some((_, Mapping::Reserved(protections))) if protections.walked(address) => FoundMapping::Walked(protections.at(address)),
            Some((_, Mapping::Reserved(protections))) => FoundMapping::Reserved(protections.at(address)),
            _ => FoundMapping::Other,
        }
    }
}

/// The access a page fault's address allows, as `fill` reads it: a
/// file page of the program's is its own business (None); .bss charged
/// at load (`zero_fill`) and the stack are read-write; reserved memory
/// as its protections say. Access::None for anything else: not the
/// program's to touch.
fn fill_access(process: &Process, address: u64, found_mapping: FoundMapping) -> Option<(Access, bool)> {
    if process.file_pages.find(address).is_some() {
        return None;
    }
    let prepaid = process.zero_fill.iter().any(|range| range.contains(&address));
    // .bss frozen (webkit-1; put in mem-fast-2's fill_access by
    // mak-hand-1, so fill and ipc-fast-2's zero-page read both ask it):
    // read-only or out of reach, whether never touched, mapped to the
    // zero page, or written before it was frozen - asked before a page
    // present read-only is made writable (`written_at_last`), which
    // would otherwise undo the freeze at the next write.
    let access = if prepaid {
        frozen_image(process, address).unwrap_or(Access::ReadWrite)
    } else if process.stack.contains(&address) {
        Access::ReadWrite
    } else {
        match found_mapping {
            FoundMapping::Reserved(access) | FoundMapping::Walked(access) => access,
            _ => Access::None,
        }
    };
    Some((access, prepaid))
}

/// What `zero_page_read` did.
enum ZeroRead {
    /// The fault's answer.
    Done(Fault),
    /// An entry was there already (another thread's fault, a page read
    /// before): this, the page's translation - the usual way then.
    There(Translation),
    /// Not such a read - a file page, code, no access - or a map that
    /// failed otherwise: the usual way, which answers as before.
    NotTried,
}

/// `fault_in_now`'s read of memory never written (ipc-fast-2): the zero
/// page mapped as `fill` maps it, in one walk (`PageTables::map_or_find`).
fn zero_page_read(process: &Process, tables: &mut PageTables, address: u64, found_mapping: FoundMapping) -> ZeroRead {
    let Some((access, _)) = fill_access(process, address, found_mapping) else { return ZeroRead::NotTried };
    // Code takes a frame of its own (`fill`); no access is the usual
    // way's NotOurs.
    if access == Access::ReadExecute || !access.allows(false) {
        return ZeroRead::NotTried;
    }
    let page = address & !(PAGE_SIZE - 1);
    // The tables this read would make, refused over the account as in
    // `fill` (map-limit-1, K299): this way is taken first by every read
    // fault, so without it reads of a reservation a byte every 2 MiB
    // made a table each, never refused - the case map-limit-1's review
    // found. (mak-hand-1: ipc-fast-2 added this way, map-limit-1 the
    // check in `fill`; the independent review found the gap.)
    if let Some(fault) = tables_refused(process, tables, page) {
        return ZeroRead::Done(fault);
    }
    let zero = access.page_flags(mm::no_execute()).without(Flags::OWNED).without(Flags::WRITABLE);
    match tables.map_or_find(VirtAddr::new(page), mm::zero_frame(), zero, &mut mm::LockedFrames) {
        Ok(None) => {
            mmu::user_page_added(page);
            ZeroRead::Done(Fault::Filled)
        }
        Ok(Some(translation)) => ZeroRead::There(translation),
        Err(kernel64::paging::MapError::OutOfFrames) => ZeroRead::Done(Fault::NoMemory), // no frame left for a page table
        Err(_) => ZeroRead::NotTried,
    }
}

/// A write to a page of the program's that is still its sealed file's
/// (K87), or to a page of a private mapping still its object's (K201):
/// the page gets a copy of its own, writable. None if `address` is not
/// such a page. Takes the process's locks itself, and lets them go
/// before every CPU is told: one may be waiting for them, with its
/// interrupts off.
fn copy_on_write(process: &Process, address: u64) -> Option<Fault> {
    // The mappings' lock is held through the copy, so that the mapping
    // cannot be unmapped under it.
    let mappings = process.mappings.lock();
    let image = process.cow.iter().any(|range| range.contains(&address));
    let ours = image
        || (process.private_mappings.load(Ordering::Relaxed) > 0
            && matches!(mappings.find(address), Some((_, Mapping::Object(ObjectMapping { private: true, .. })))));
    if !ours {
        return None;
    }
    // A frozen page of .data still the sealed file's (webkit-1): never
    // copied to be written. The write is the program's fault; a system
    // call's is refused when it finds the page read-only (`user_page`).
    if image && frozen_image(process, address).is_some() {
        return Some(Fault::NotOurs);
    }
    let page = address & !(PAGE_SIZE - 1);
    let copied = {
        let mut tables = process.tables();
        let tables = tables.as_mut()?;
        let translation = tables.translate(VirtAddr::new(page))?;
        if translation.flags.contains(Flags::WRITABLE) {
            return Some(Fault::Filled); // copied already, by another thread
        }
        if translation.flags.contains(Flags::OWNED) {
            return None;
        }
        process.own_copy(tables, page, translation.physical, translation.flags | Flags::WRITABLE)
    };
    drop(mappings);
    match copied {
        Ok(_) => {
            mmu::commit_mappings();
            crate::tlb::shootdown(process, page..page + PAGE_SIZE);
            Some(Fault::Filled)
        }
        Err(_) => Some(Fault::NoMemory),
    }
}

/// Takes `frame` out of `process`'s mapping of `object` at `start`, at
/// page `n`, if the mapping is still there and maps that frame (K89):
/// a private copy (OWNED) is the process's own, and stays. Every CPU
/// forgets it before this returns.
pub fn unmap_paged(process: &Arc<Process>, object: &Arc<MemoryObject>, start: u64, n: u64, frame: PhysAddr) {
    take_out_paged(process, object, start, n, |physical, owned| physical == frame && !owned);
}

/// `unmap_paged`'s work: the entry for page `n` of `process`'s mapping of
/// `object` at `start` taken out if the mapping is still there and
/// `which` (the frame the entry names, whether it is OWNED) says so;
/// every CPU of the process told before this returns.
fn take_out_paged(process: &Arc<Process>, object: &Arc<MemoryObject>, start: u64, n: u64, which: impl Fn(PhysAddr, bool) -> bool) {
    // Wrapping: a program's file pages are noted at their base, which
    // may lie below page 0 of the file (`FileRange::base`).
    let page = start.wrapping_add(n.wrapping_mul(PAGE_SIZE));
    let taken = {
        let mappings = process.mappings.lock();
        if !maps_paged_at(process, &mappings, object, start, page) {
            return;
        }
        let mut tables = process.tables();
        let Some(tables) = tables.as_mut() else { return };
        match tables.translate(VirtAddr::new(page)) {
            Some(translation) if which(translation.physical.align_down(PAGE_SIZE), translation.flags.contains(Flags::OWNED)) => {
                tables.unmap(VirtAddr::new(page));
                mmu::flush(page);
                true
            }
            _ => false,
        }
    };
    if taken {
        crate::tlb::shootdown(process, page..page + PAGE_SIZE);
    }
}

/// Whether `page` of `process` is its mapping of `object` at `start`
/// still (`take_out_paged`, `Young::used`), with its mappings' lock held.
fn maps_paged_at(process: &Process, mappings: &Regions<Mapping>, object: &Arc<MemoryObject>, start: u64, page: u64) -> bool {
    match mappings.find(page) {
        Some((range, Mapping::Object(mapping))) => range.start == start && Arc::ptr_eq(&mapping.object, object),
        Some(_) => false,
        // Not in the mapping area: one of the program's file pages
        // (J29 part 2), if it was started from `object` and noted at
        // `start` - its tables map the page as a mapping's do.
        None => process.file_pages.which(object).is_some_and(|which| process.file_pages.ranges.holds(which, start, page)),
    }
}

/// Whether this CPU's page tables keep an accessed bit that `Young`
/// reads (`paging::Format::accessed_bit`): not ARMv7's LPAE as the kernel
/// uses it, nor the tables of the CPUs whose TLB the kernel fills.
const ACCESSED_BIT: bool = !cfg!(any(
    target_arch = "arm",
    target_arch = "loongarch64",
    target_arch = "mips64",
    target_arch = "sparc64",
    target_arch = "s390x",
    target_arch = "powerpc64"
));

/// Reclaim's looks at the accessed bits of paged objects' pages
/// (reclaim-recency-1, kernel64::memory::clock): each look clears the
/// bits it reads, and every CPU must forget those entries before a
/// later look relies on them - a CPU still holding a translation from
/// before does not set the bit again. So the entries cleared are kept
/// per process, and forgotten together when the hand passes the end of
/// the list (`forget`, reclaim.rs): one shootdown per process and turn
/// of the hand, not one per page or per reclaim (on AArch64 a single
/// wait for the broadcasts, or the process's whole tag past
/// FORGET_ONE_BY_ONE - `Forget`'s batching). Until then a page may look
/// unused for a use made through a translation a CPU still held: only
/// taken a turn early, never kept wrongly.
pub struct Young {
    /// Per process: the pages whose bit was cleared - for AArch64's
    /// broadcasts - and the range they lie in, for the shootdown. Weak:
    /// kept until the hand's next turn, it holds no process that ended
    /// meanwhile (whose entries its end made every CPU forget).
    cleared: Vec<(Weak<Process>, Forget, core::ops::Range<u64>)>,
}

impl Young {
    pub const fn new() -> Young {
        Young { cleared: Vec::new() }
    }

    /// Whether page `n` of `object`, in memory at `frame`, was used since
    /// the last look in any of `mappings` (process, start) - a page
    /// shared by several processes is used if any of them used it. Every
    /// mapping's bit is read and cleared, so the next look sees only uses
    /// after this one. A mapping that no longer maps it there (gone, or a
    /// private copy, OWNED, the process's own) says nothing; where the
    /// tables keep no accessed bit (`PageTables::take_accessed`), no page
    /// was used, and reclaim takes pages in turn as it did before.
    /// Takes each process's mappings' lock, then its tables' - the order
    /// `unmap_paged` takes them in - and no other.
    pub fn used(&mut self, mappings: &[(Arc<Process>, u64)], object: &Arc<MemoryObject>, n: u64, frame: PhysAddr) -> bool {
        // No bit to read in these CPUs' tables (`paging::Format::
        // accessed_bit`), or none the hardware sets for nothing
        // (`clock::recency`): nothing taken, not a lock either. No bit
        // is cleared then, so no access fault comes of reclaim.
        if !ACCESSED_BIT || !kernel64::memory::clock::recency() {
            return false;
        }
        let mut used = false;
        for (process, start) in mappings {
            let page = start.wrapping_add(n.wrapping_mul(PAGE_SIZE));
            let cleared = {
                let mappings = process.mappings.lock();
                if !maps_paged_at(process, &mappings, object, *start, page) {
                    continue;
                }
                let mut tables = process.tables();
                let Some(tables) = tables.as_mut() else { continue };
                match tables.translate(VirtAddr::new(page)) {
                    Some(translation) if translation.physical.align_down(PAGE_SIZE) == frame && !translation.flags.contains(Flags::OWNED) => {
                        tables.take_accessed(VirtAddr::new(page)) == Some(true)
                    }
                    _ => false,
                }
            };
            if cleared {
                used = true;
                self.note(process, page);
            }
        }
        used
    }

    /// `page` of `process` had its bit cleared: to be forgotten.
    fn note(&mut self, process: &Arc<Process>, page: u64) {
        let i = match self.cleared.iter().position(|(held, _, _)| core::ptr::eq(held.as_ptr(), Arc::as_ptr(process))) {
            Some(i) => i,
            None => {
                self.cleared.push((Arc::downgrade(process), Forget::batched(process), page..page));
                self.cleared.len() - 1
            }
        };
        let (_, forget, range) = &mut self.cleared[i];
        forget.page(page);
        *range = range.start.min(page)..range.end.max(page + PAGE_SIZE);
    }

    /// Every CPU forgets the entries whose bits were cleared since the
    /// last `forget`; returns once they have. No lock may be held.
    pub fn forget(&mut self) {
        for (process, forget, range) in self.cleared.drain(..) {
            // AArch64's broadcasts, waited for once (`Forget`'s drop);
            // then the shootdown, which is the whole of it elsewhere.
            drop(forget);
            if let Some(process) = process.upgrade() {
                crate::tlb::shootdown(&process, range);
            }
        }
    }
}

impl Drop for Young {
    fn drop(&mut self) {
        self.forget();
    }
}

/// A program's use of `address` faulted because the page's accessed bit
/// was clear - reclaim's look cleared it (reclaim-recency-1): AArch64's
/// access flag fault, or a RISC-V hart that does not set A itself. The
/// bit set, and true: the instruction runs again. False if that was not
/// the fault (no such page, the bit set already, a kernel page): the
/// caller goes on as for any fault. Only the tables' lock, as
/// `user_leaf` takes it. (x86's CPUs set the bit themselves, and the
/// other ports' tables keep none: `paging::Format::accessed_bit`.)
#[cfg(any(target_arch = "aarch64", target_arch = "riscv64", target_arch = "riscv32"))]
pub fn accessed_in(address: u64) -> bool {
    let Some(process) = current() else { return false };
    let page = address & !(PAGE_SIZE - 1);
    let marked = {
        let mut tables = process.tables();
        tables.as_mut().is_some_and(|tables| tables.mark_accessed(VirtAddr::new(page)))
    };
    if marked {
        // Seen by this CPU's walk before the instruction runs again: a
        // barrier on AArch64, this hart's fence on RISC-V.
        mmu::user_page_added(page);
    }
    marked
}

/// MEMORY_SUPPLY's SUPPLY_TAKE_DIRTY (j79-shared-1): the first dirty page
/// of the FILE object `object` at or after page `from`, taken - its mark
/// cleared and the page Evicting, under the pages' lock
/// (`Paged::begin_clean`), so touchers wait; then taken out of every
/// mapping of it, each process's CPUs told before `unmap_paged` returns,
/// so no CPU can write it any more; only then its bytes handed to
/// `deliver` (the copy to the pager's buffer) and the page Present again -
/// dirty again in the same step if `deliver` failed, so no eviction ever
/// sees it clean with its bytes nowhere else. A write before the copy is
/// in the copy; a write after it faults (no entry is left), finds the
/// page clean and marks it. The mappings are looked at after the page
/// became Evicting: one made since did not map it (it was Evicting), and
/// one made before was noted before it mapped anything (`mapped_at`).
/// Answers abi::pager's (what, page, sent): TAKEN, NONE or MOVING, the
/// page's number, and the object's count of STOREs and DROPs sent.
pub fn take_dirty(object: &Arc<MemoryObject>, from: u64, deliver: impl FnOnce(&[u8]) -> bool) -> (u64, u64, u32) {
    let Some(paged) = object.pager() else { return (abi::pager::NONE, 0, 0) };
    let (found, sent) = paged.begin_clean(from);
    match found {
        Some((n, crate::memory_object::Clean::Taken(frame))) => {
            let (mappings, _) = paged.mappings();
            for (holder, start) in &mappings {
                unmap_paged(holder, object, *start, n, frame);
            }
            // SAFETY: the page's frame, through the direct map: Evicting,
            // so neither reclaim nor anyone else frees or maps it until
            // `end_clean`, and no entry for it is left in any mapping, so
            // nothing writes it while it is read. `object` holds it.
            let bytes = unsafe { core::slice::from_raw_parts(phys_to_virt(frame).as_ptr::<u8>(), PAGE_SIZE as usize) };
            // Still Evicting while the pager's buffer is written: no lock
            // is held, and only this page's touchers wait.
            let delivered = deliver(bytes);
            paged.end_clean(n, delivered);
            (if delivered { abi::pager::TAKEN } else { abi::pager::NONE }, n, sent)
        }
        Some((n, crate::memory_object::Clean::Moving)) => (abi::pager::MOVING, n, sent),
        _ => (abi::pager::NONE, 0, sent),
    }
}

/// MEMORY_SUPPLY's SUPPLY_EVICT (j79-shared-1, the second review): page
/// `n` of the FILE object `object` dropped by its pager - the file
/// service making room - if it is there and clean (`Paged::begin_drop`):
/// taken out of every mapping (each process's CPUs told), then Missing,
/// its frame freed and its maker's count of it given back. No STORE or
/// DROP is sent: the pager asked, and counts it itself. Whether it was
/// dropped; a dirty page, one not there or moving is left as it is.
pub fn drop_clean(object: &Arc<MemoryObject>, n: u64) -> bool {
    let Some(paged) = object.pager() else { return false };
    let Some(frame) = paged.begin_drop(n) else { return false };
    let (mappings, _) = paged.mappings();
    for (holder, start) in &mappings {
        unmap_paged(holder, object, *start, n, frame);
    }
    if !paged.end_drop(n) {
        return false;
    }
    mm::with_frames(|frames| frames.free(frame));
    if let Some(account) = object.account() {
        account.uncharge(1);
    }
    true
}

/// A fill's step 2 and 3 (K92, k92-objects-1; `kernel64::memory::paged`
/// says why, in this order): page `n` of `object` is Filling, its frame
/// not shown to anyone; the shared zero page is taken out of every
/// mapping of the page - looked at now, after the page became Filling,
/// so any mapping that showed the zero page for it is among them (it was
/// noted before it mapped anything, and mapped the zero page while the
/// page was Fresh, under the pages lock) - every CPU told for each
/// (`take_out_paged`), and only then is the page Present. Without this
/// a process that read the page first would go on reading zeros where
/// another wrote, with no fault to tell it.
fn zero_page_out(object: &Arc<MemoryObject>, n: u64) {
    let Some(paged) = object.pager() else { return };
    let zero = mm::zero_frame();
    let (mappings, _) = paged.mappings();
    for (holder, start) in &mappings {
        take_out_paged(holder, object, *start, n, |physical, owned| kernel64::memory::paged::takes_out(physical, owned, zero));
    }
    paged.end_fill(n);
    ZERO_PAGE_WRITES.fetch_add(1, Ordering::Relaxed);
}

/// Reads of ZERO objects' pages never written that were shown the zero
/// page (K92, k92-objects-1), and first writes that then took it out of
/// the mappings: what the design asked a boot to count, said now and then
/// (`zero_page_said`).
static ZERO_PAGE_READS: AtomicU64 = AtomicU64::new(0);
static ZERO_PAGE_WRITES: AtomicU64 = AtomicU64::new(0);

/// On the log at the first read shown the zero page, then every 65536.
fn zero_page_said(reads: u64) {
    if reads == 1 || reads.is_multiple_of(65536) {
        kprintln!(
            "[memory] K92: {} reads of unwritten pages of memory objects shown the zero page, {} first writes after one",
            reads,
            ZERO_PAGE_WRITES.load(Ordering::Relaxed)
        );
    }
}

/// A touch of a page of a paged object's mapping (K88): mapped if the
/// page is there; if not, the pager asked (once) and the thread waits
/// for its answer. None if `address` is in no paged mapping.
/// A read of a ZERO object's page never written maps the shared zero
/// page (K92); a write that is the object's (`write`, in a writable
/// shared mapping) gives it a frame of its own (`zero_page_out`). The page
/// is mapped under the object's pages' lock, so an eviction (K89) cannot
/// take it between the look and the mapping - it waits for the lock,
/// then takes the page out of this mapping too.
fn paged_fault(process: &Arc<Process>, address: u64, write: bool) -> Option<Fault> {
    let (object, start, end, flags, writes) = {
        let mappings = process.mappings.lock();
        match mappings.find(address) {
            Some((range, Mapping::Object(mapping))) if mapping.object.pager().is_some() => {
                // A write where the mapping allows none (READ_ONLY): the
                // program broke a rule (k92-objects-1, bug 2). This said
                // Filled - the page was there - and the write faulted
                // again at once, for ever, the program never stopped.
                // A private mapping's write is allowed: its copy
                // (`copy_on_write`) comes before this.
                if write && !mapping.writable && !mapping.private {
                    return Some(Fault::NotOurs);
                }
                let mut flags = Flags::USER | mm::no_execute() | mapping.object.cache;
                if mapping.writable && !mapping.private {
                    flags |= Flags::WRITABLE;
                }
                // The object's write, which a Fresh page's zero page must
                // not answer (K92): a private mapping's is its copy's.
                (Arc::clone(&mapping.object), range.start, range.end, flags, write && mapping.writable && !mapping.private)
            }
            _ => return None,
        }
    };
    let paged = object.pager()?;
    let page = address & !(PAGE_SIZE - 1);
    let n = (page - start) / PAGE_SIZE;
    let mut asked_before = false;
    use kernel64::memory::paged::{Entry, Touch};
    loop {
        let touch = {
            let mappings = process.mappings.lock();
            // The same mapping still (another thread may have unmapped it).
            match mappings.find(address) {
                Some((range, Mapping::Object(mapping))) if range.start == start && Arc::ptr_eq(&mapping.object, &object) => {}
                _ => return Some(Fault::NotOurs),
            }
            let mut tables = process.tables();
            let tables = tables.as_mut()?;
            // The page's number comes from the faulting address, which
            // the program chose: masked (K278, in `Pages::touch`), so a
            // wrong guess of the bound does not follow an entry past the
            // end. What the entry is now decides with the page's state
            // (`kernel64::memory::paged`, host-tested).
            let zero = mm::zero_frame();
            let found = tables.translate(VirtAddr::new(page)).map(|translation| translation.physical.align_down(PAGE_SIZE));
            // A paged mapping's tables are made as its pages are touched,
            // not when it was mapped (map-limit-1): `tables_refused`.
            if found.is_none() {
                if let Some(fault) = tables_refused(process, tables, page) {
                    return Some(fault);
                }
            }
            let (touch, done) = paged.with_pages(|pages| {
                let touch = pages.touch(n, writes, Entry::of(found, zero));
                let done = match touch {
                    Touch::Map(frame) => mm::with_frames(|frames| tables.map(VirtAddr::new(page), frame, PageSize::Size4K, flags, frames)).is_ok(),
                    // A FILE object's clean page (j79-shared-1): read-only,
                    // so its first write faults and marks it.
                    Touch::MapClean(frame) => {
                        let flags = flags.without(Flags::WRITABLE);
                        mm::with_frames(|frames| tables.map(VirtAddr::new(page), frame, PageSize::Size4K, flags, frames)).is_ok()
                    }
                    // Its first write: marked dirty (under the lock, in
                    // `touch`), and the read-only entry made writable.
                    // The same frame with more rights: a CPU that still
                    // remembers it read-only faults once more and comes
                    // back here, so no other CPU is told.
                    Touch::Upgrade(frame) => {
                        tables.unmap(VirtAddr::new(page));
                        mmu::flush(page);
                        // Its tables are there: this takes no frame.
                        let _ = mm::with_frames(|frames| tables.map(VirtAddr::new(page), frame, PageSize::Size4K, flags, frames));
                        mmu::commit_mappings();
                        true
                    }
                    // Never WRITABLE, never OWNED (`flags` has no OWNED):
                    // a write faults, and nothing frees it (K92).
                    Touch::MapZero => {
                        let flags = flags.without(Flags::WRITABLE).without(Flags::OWNED);
                        mm::with_frames(|frames| tables.map(VirtAddr::new(page), zero, PageSize::Size4K, flags, frames)).is_ok()
                    }
                    // The zero page where the page is there (not met while
                    // `zero_page_out`'s order holds): replaced, every CPU
                    // told below, after the locks.
                    Touch::Replace(frame) => {
                        tables.unmap(VirtAddr::new(page));
                        mmu::flush(page);
                        // Its tables are there: this takes no frame.
                        let _ = mm::with_frames(|frames| tables.map(VirtAddr::new(page), frame, PageSize::Size4K, flags, frames));
                        mmu::commit_mappings();
                        true
                    }
                    Touch::Done | Touch::Later => true,
                };
                // A read that mapped a page there: its neighbours that are
                // there too, mapped now (mem-fast-1's fault-around).
                if done && !write && matches!(touch, Touch::Map(_) | Touch::MapClean(_)) {
                    let window = around_window(page, start, end);
                    map_around(tables, window, page, |at| {
                        // A tracked object's clean page read-only, as its touch maps it.
                        pages.around((at - start) / PAGE_SIZE).map(|(frame, clean)| (frame, if clean { flags.without(Flags::WRITABLE) } else { flags }))
                    });
                }
                (touch, done)
            });
            if !done {
                return Some(Fault::NoMemory); // no frame for a page table
            }
            // A page just mapped counts as just used (reclaim-recency-1's
            // `Young::used`): on the PC a new entry's accessed bit is
            // clear until the CPU's own touch sets it - AArch64's and
            // RISC-V's entries are made with it set - and a page brought
            // in for a system call's copy (`user_pages`) is touched by no
            // CPU first, so reclaim's next look found it unused and was
            // free to take it back before the call's own look at it
            // (stack-night-5's hibernate64-uefi-test; `user_pages` now
            // also tries a read again, which is what makes the call
            // safe - this keeps the tries few). No flush: a CPU that
            // caches the entry sets the bit itself.
            // Done too (mem-fast-1, from review): a page fault-around
            // mapped is found Done by `user_pages`' touch, and is as
            // used as one this touch mapped.
            if !matches!(touch, Touch::Later) {
                tables.mark_accessed(VirtAddr::new(page));
            }
            if matches!(touch, Touch::Map(_) | Touch::MapZero | Touch::MapClean(_)) {
                // A page where there was none: on RISC-V only this hart
                // is fenced; another that remembered it missing takes
                // one spurious fault (rv-fill-fence-1).
                mmu::user_page_added(page);
            }
            touch
        };
        // The locks let go.
        match touch {
            Touch::Map(_) | Touch::MapClean(_) | Touch::Upgrade(_) | Touch::Done => return Some(Fault::Filled),
            Touch::MapZero => {
                zero_page_said(ZERO_PAGE_READS.fetch_add(1, Ordering::Relaxed) + 1);
                return Some(Fault::Filled);
            }
            // Every CPU of the process forgets the zero page there.
            Touch::Replace(_) => {
                crate::tlb::shootdown(process, page..page + PAGE_SIZE);
                return Some(Fault::Filled);
            }
            Touch::Later => {}
        }
        // Never stored (a ZERO object's, K208): zeroed here, counted
        // against the object's maker, and mapped at the next look.
        if paged.zero && paged.page(n) == crate::memory_object::Page::Fresh {
            // Room first, if memory is short, as MEMORY_SUPPLY makes it
            // (K89): a program touching its heap makes no system call,
            // on whose way out reclaim would otherwise run - without
            // this, 160 MiB touched on a 192 MiB machine ran it out of
            // memory before a page was sent to swap. No lock is held.
            crate::reclaim::make_room();
            // Still short: the pages taken are on their way to their
            // pager, whose channel takes only so many - a tick at a time
            // for it, two seconds at most - a minute while the pager is
            // behind, below - (then the frame is taken, or memory is
            // out, as for reserved memory). Without the wait a
            // program writing its heap outran swapd's writes: memd ended
            // it with the machine out of memory, and the file service
            // swapd writes through stood still for want of any.
            //
            // Only while reclaim gets somewhere (swapd-safe-1): short
            // stays true when nothing more can be taken - every swap page
            // already out, or the want made by reserved memory or the
            // kernel - and then each first touch of every swapped heap
            // waited its two seconds (a review of the M5 stack: a
            // program touching 1 MiB, eight minutes). So it waits while
            // pages are given back, gives up after IDLE_TICKS with none,
            // and later touches do not wait at all until some are.
            //
            // But not while reclaim is only held up by its pager
            // (m5-swap-1): pages are there to take, and the pager's
            // channel is full of the last ones sent - swapd is writing
            // them through the file service, which can take longer than
            // IDLE_TICKS. Called stalled then, the toucher stopped
            // waiting and took every frame down to the kernel's reserve
            // in a few milliseconds; the file service and swapd, which
            // were to make room, had none, and memd ended the toucher -
            // swapcheck 160 on a 192 MiB machine, killed with 128 MiB in
            // swap64-test once its memory became a ZERO piece (k289-1).
            // So a pager that is behind is given HELD_UP_TICKS before
            // reclaim is called stalled; one that never reads (deaf)
            // costs that once, not at every touch.
            //
            // Not 2 s (WAIT_TICKS), as m5-swap-1 gave it (r2-test-1,
            // bug 1): the file service swapd writes through can be gone
            // for longer - killed and started again, as swap64-test's
            // swapd-keep-1 step does - and swapd, which keeps only so
            // many unwritten pages in its memory, then soon reads no
            // more of its channel until fs answers. At 2 s the stall was
            // called, swapcheck took the ~1400 frames between the
            // pressure level and the reserve within a tick, waited for
            // memory, and memd ended it with 127 MiB - the frames the
            // file service coming back needed for its work, as before
            // m5-swap-1. A pager is behind for as long as what it writes
            // through is slow, and init lets a service go unanswering
            // while memory is short for up to 60 s (K287's
            // SHORT_PATIENCE) before it calls it hung: the same here.
            const IDLE_TICKS: u32 = 10;
            const WAIT_TICKS: u32 = 200;
            const HELD_UP_TICKS: u32 = 60 * abi::TICKS_PER_SECOND as u32;
            let patience = || if crate::reclaim::held_up() { HELD_UP_TICKS } else { IDLE_TICKS };
            let most = || if crate::reclaim::held_up() { HELD_UP_TICKS } else { WAIT_TICKS };
            let mut waited = 0;
            let mut idle = 0;
            let mut limit = patience();
            let mut seen = crate::reclaim::given();
            while waited < most() && idle < limit && crate::reclaim::short() && !crate::reclaim::stalled() {
                if !crate::threads::sleep(1) {
                    return Some(Fault::Filled); // a kill or a signal first
                }
                crate::reclaim::make_room();
                waited += 1;
                limit = patience();
                let now = crate::reclaim::given();
                if now == seen {
                    idle += 1;
                } else {
                    idle = 0;
                    seen = now;
                }
            }
            if idle >= limit {
                crate::reclaim::note_stalled(seen);
            }
            match paged.fill_zero(n, object.account()) {
                // Read first somewhere (K92): the zero page out of every
                // mapping before the frame is shown, then mapped at the
                // next look.
                Ok(crate::memory_object::Fill::TakeOut) => {
                    zero_page_out(&object, n);
                    continue;
                }
                Ok(_) => continue,
                Err(crate::memory_object::ZeroRefused::OverLimit) => {
                    let account = object.account();
                    return Some(Fault::OverLimit(account.map_or(0, |a| a.used()), account.map_or(0, |a| a.limit())));
                }
                Err(_) => return Some(Fault::NoMemory),
            }
        }
        if let Some(fault) = wait_for_page(&object, paged, n, &mut asked_before) {
            return Some(fault);
        }
    }
}

/// A touch's wait for page `n` of the paged `object` that was not there
/// (`paged_fault`, `file_fault`): the pager asked for it, once, and the
/// thread waits for it to come - or for an eviction or a fill to end.
/// None when the toucher is to look again; Some(fault) when the touch
/// ends here. No lock is held.
fn wait_for_page(object: &MemoryObject, paged: &crate::memory_object::Paged, n: u64, asked_before: &mut bool) -> Option<Fault> {
    // The pager's answer refused at the maker's limit
    // (supply-limit-1): ended, as for reserved memory; the page is
    // Missing again for whoever touches it next.
    if paged.take_refusal(n, object.account()) {
        let account = object.account();
        return Some(Fault::OverLimit(account.map_or(0, |a| a.used()), account.map_or(0, |a| a.limit())));
    }
    // Its pager cannot give it back (K294): ended, and said why - not
    // left waiting for an answer that will not come.
    if paged.take_loss(n) {
        return Some(Fault::Lost);
    }
    // Asked before in this fault, and Missing again: given back for
    // want of a frame (supply). Asked again only after a tick and
    // reclaim's turn while memory is short, so that toucher and
    // pager do not trade FILLs and refusals as fast as they can. A
    // first ask never waits: that is every swap-in's.
    if *asked_before && crate::reclaim::short() {
        crate::reclaim::make_room();
        if !crate::threads::sleep(1) {
            return Some(Fault::Filled); // a kill or a signal first
        }
    }
    // Not there: the pager asked, and a wait until the page comes -
    // or an eviction ends, or the page goes missing again, when it
    // is asked for once more.
    match paged.ask(n) {
        Ok(()) => *asked_before = true,
        // Its channel full - of pages on their way to it, most often:
        // asked again in a moment, once the pager has read some.
        Err(Error::QueueFull) => {
            if !crate::threads::sleep(1) {
                return Some(Fault::Filled); // a kill or a signal first
            }
            return None;
        }
        // Its pager gone (k88-restart-1): a new one waited for, up to
        // abi::pager::ORPHAN_WAIT_NS since it was found gone; then, or
        // once told none will come, the touch fails - not a wait until
        // the program is killed, as before for a FILL never answered.
        Err(Error::PeerClosed) => {
            return match paged.wait_for_pager() {
                Ok(()) => None,
                // A kill or a signal: the instruction runs again after it.
                Err(Error::Interrupted) => Some(Fault::Filled),
                Err(_) => Some(Fault::PagerGone),
            };
        }
        Err(_) => return Some(Fault::NotOurs),
    }
    // Asked, Evicting, or Filling (K92): each ends, and wakes - and an
    // ask, also the pager's end closing (k88-restart-1), its page then
    // Missing again: asked of a new pager, or given up, at the next look.
    if !paged.wait_while_waited(n) {
        // A kill or a signal: the instruction runs again after it.
        return Some(Fault::Filled);
    }
    None
}

/// Pages a read's fault maps around the page it faulted on, where they
/// are in memory already (mem-fast-1): 16, 64 KiB with 4 KiB pages - the
/// window Linux's fault-around maps (`fault_around_bytes`). Reading a
/// file mapped (rustc's metadata, a program's code) took a fault a page
/// even where the page was there: the file service's answer to a FILL
/// brings 16 pages (READ_AHEAD; 32 since mem-fast-3, in one call), and
/// each of the others faulted on its own. Only pages already there: nothing is read, asked for or zeroed
/// for a neighbour, and nothing is charged.
const FAULT_AROUND: u64 = 16;

/// The window of FAULT_AROUND pages, aligned, that `page` is in, within
/// `start..end` (a mapping's pages).
fn around_window(page: u64, start: u64, end: u64) -> core::ops::Range<u64> {
    let span = FAULT_AROUND * PAGE_SIZE;
    let first = (page & !(span - 1)).max(start);
    let last = (page & !(span - 1)).saturating_add(span).min(end);
    first..last
}

/// Fault-around's mapping (mem-fast-1): each page of `window` but
/// `faulted` that has no entry and that `there` gives a frame and flags
/// for - mapped so, with the tables and the object's pages locked by the caller, so an
/// eviction cannot take a frame between the look and the mapping. Its
/// accessed bit is not set here: on the PC it stays clear, so a
/// neighbour nobody uses is reclaim's to take first (`Young::used`), as
/// a page Linux maps around is old where the CPU allows it; AArch64's
/// and RISC-V's entries are made with it set, and there it looks used
/// once. Stops at the first page with no table to put it
/// in: neighbours are never worth a frame.
fn map_around(tables: &mut PageTables, window: core::ops::Range<u64>, faulted: u64, mut there: impl FnMut(u64) -> Option<(PhysAddr, Flags)>) {
    let mut at = window.start;
    while at < window.end {
        if at != faulted && tables.translate(VirtAddr::new(at)).is_none() {
            if let Some((frame, flags)) = there(at) {
                if tables.map(VirtAddr::new(at), frame, PageSize::Size4K, flags, &mut NoNewTable).is_err() {
                    return;
                }
                mmu::user_page_added(at);
            }
        }
        at += PAGE_SIZE;
    }
}

/// A frame source that gives none (fault-around): an aligned window is
/// inside the one table the faulted page was just mapped in, so none is
/// needed; should one be, the neighbour is left to its own touch.
struct NoNewTable;

impl kernel64::paging::FrameSource for NoNewTable {
    fn allocate_frame(&mut self) -> Option<PhysAddr> {
        None
    }
    fn free_frame(&mut self, _frame: PhysAddr) {}
}

/// What a look at one of a program's file pages found (J29 part 2,
/// `file_page_now`).
enum FileTouch {
    /// Mapped now, or already.
    Mapped,
    /// Not in memory: the pager must be asked (`file_fault`).
    NotThere,
    /// In memory, but no frame for a page table to map it with.
    NoTable,
}

/// One of `process`'s file pages (J29 part 2) at `address`, with its
/// tables locked: mapped if its object has the page in memory - the
/// object's frame, read-only, executable if its segment is, the
/// instruction caches told first (code written by the pager, through
/// the direct map, as `map_page` tells them of a shared frame at a
/// start) - under the object's pages' lock, so an eviction cannot take
/// the frame between the look and the mapping. None if `address` is not
/// one of its file pages.
fn file_page_now(process: &Process, tables: &mut PageTables, address: u64) -> Option<FileTouch> {
    let (object, file_page) = process.file_pages.find(address)?;
    let paged = object.pager()?;
    let page = address & !(PAGE_SIZE - 1);
    if tables.translate(VirtAddr::new(page)).is_some() {
        return Some(FileTouch::Mapped);
    }
    let flags_of = |executable: bool| if executable { Flags::USER } else { Flags::USER | mm::no_execute() };
    let flags = flags_of(file_page.executable);
    use kernel64::memory::paged::{Entry, Touch};
    let touch = paged.with_pages(|pages| match pages.touch(file_page.n, false, Entry::Empty) {
        Touch::Map(frame) => {
            if file_page.executable {
                mmu::code_written(phys_to_virt(frame).as_mut_ptr::<u8>(), PAGE_SIZE as usize);
            }
            match mm::with_frames(|frames| tables.map(VirtAddr::new(page), frame, PageSize::Size4K, flags, frames)) {
                Ok(_) => {
                    // Its neighbours of the same object that are there
                    // (mem-fast-1's fault-around): a program's start reads
                    // its code and constants a page at a time, each a fault.
                    let window = around_window(page, 0, u64::MAX);
                    map_around(tables, window, page, |at| {
                        let near = process.file_pages.ranges.find(at).filter(|near| near.object == file_page.object)?;
                        let (frame, _) = pages.around(near.n)?;
                        if near.executable {
                            mmu::code_written(phys_to_virt(frame).as_mut_ptr::<u8>(), PAGE_SIZE as usize);
                        }
                        Some((frame, flags_of(near.executable)))
                    });
                    FileTouch::Mapped
                }
                Err(_) => FileTouch::NoTable,
            }
        }
        // (Entry::Empty, never a ZERO object's page: Map or Later.)
        _ => FileTouch::NotThere,
    });
    if matches!(touch, FileTouch::Mapped) {
        mmu::user_page_added(page);
    }
    Some(touch)
}

/// A touch of one of `process`'s file pages (J29 part 2): a page of a
/// read-only segment the program was started without. Mapped from its
/// clean paged object - asked of the pager first, and waited for, if
/// it is not in memory (`wait_for_page`, as a paged mapping's touch).
/// A write is the program's fault: its code and constants are never
/// written (a debugger's breakpoint makes a copy, `debug_memory`). None
/// if `address` is not one of its file pages.
fn file_fault(process: &Process, address: u64, write: bool) -> Option<Fault> {
    let (object, file_page) = process.file_pages.find(address)?;
    if write {
        return Some(Fault::NotOurs);
    }
    let paged = object.pager()?;
    let mut asked_before = false;
    loop {
        let touch = {
            // The locks in their order (mappings, tables, the object's
            // pages), as an eviction takes them (`take_out_paged`).
            let _mappings = process.mappings.lock();
            let mut tables = process.tables();
            let Some(tables) = tables.as_mut() else { return Some(Fault::NotOurs) };
            file_page_now(process, tables, address)?
        };
        match touch {
            FileTouch::Mapped => return Some(Fault::Filled),
            FileTouch::NoTable => return Some(Fault::NoMemory),
            FileTouch::NotThere => {}
        }
        if let Some(fault) = wait_for_page(&object, paged, file_page.n, &mut asked_before) {
            return Some(fault);
        }
    }
}

/// A touch that would make page tables in a process already past its
/// limit (map-limit-1): refused, as a touch of reserved memory at its
/// limit is - OverLimit, which ends a program's touch and fails a system
/// call's. Its tables are charged as made (`Process::tables`), forced,
/// so only a touch that adds to them is stopped: one into a table that
/// is there costs the process nothing, and goes on. Where a page's frame
/// is charged first (reserved memory, a copy on write), that charge
/// refuses already; this is for the pages charged to nobody here - the
/// shared zero page, and a paged object's, which its maker pays for.
fn tables_refused(process: &Process, tables: &mut PageTables, page: u64) -> Option<Fault> {
    (process.account.over() && !tables.has_leaf_table(VirtAddr::new(page))).then(|| Fault::OverLimit(process.account.used(), process.account.limit()))
}

/// Kills the current process for a page it could not have - the fault
/// handlers' answer to OverLimit, NoMemory and Lost (K294).
pub fn out_of_memory(fault: Fault) -> ! {
    match fault {
        Fault::OverLimit(used, limit) => {
            let mib = |pages: u64| (pages * PAGE_SIZE) >> 20;
            end_current(
                abi::KILLED,
                format_args!("killed: out of memory - {} MiB used, its limit is {} MiB", mib(used), mib(limit)),
            )
        }
        Fault::Lost => end_current(abi::KILLED, format_args!("killed: a page of its memory was lost - its pager could not give it back")),
        // Not caught (`signals::bus_error` delivers it when it is): ended
        // by SIGBUS, as a waiter sees it.
        Fault::PagerGone => end_current(
            abi::signal::exit_code(abi::signal::SIGBUS),
            format_args!("ended by SIGBUS: a page of a paged object it maps could not be had - its pager is gone (K88)"),
        ),
        _ => end_current(abi::KILLED, format_args!("killed: out of memory - the machine has none left")),
    }
}

/// A big page's size (K91), and its frames: 2 MiB and 512 with 4 KiB
/// pages (memory::addr, K205).
const BIG: u64 = kernel64::memory::addr::BIG_PAGE_SIZE;
const BIG_PAGE_FRAMES: usize = kernel64::memory::addr::BIG_PAGE_FRAMES as usize;
const BIG_PAGE_ORDER: usize = kernel64::memory::addr::BIG_PAGE_ORDER as usize;

/// Fills the whole 2 MiB window `address` is in with one big page, if it
/// can (K91): the window is all inside one reservation, every page of it
/// has `access`, nothing of it is mapped yet, the program's limit and the
/// machine allow 512 pages more, and a free 2 MiB block is there. False
/// if not: the fault then fills one page, as ever. Half a reservation's
/// worth of faults becomes one, and a TLB entry covers 512 pages.
fn fill_big(process: &Process, mappings: &Regions<Mapping>, tables: &mut PageTables, address: u64, access: Access, flags: Flags) -> bool {
    let window = address & !(BIG - 1);
    let Some((range, Mapping::Reserved(protections))) = mappings.find(address) else { return false };
    if window < range.start || window + BIG > range.end || protections.uniform(window..window + BIG) != Some(access) {
        return false;
    }
    if !tables.window_is_empty(VirtAddr::new(window)) || !process.charge_own(BIG / PAGE_SIZE) {
        return false;
    }
    // High memory first (k175-8), as a program's single pages.
    let block = mm::with_frames(|frames| {
        frames.allocate_high_block(BIG_PAGE_ORDER).or_else(|| {
            if frames.program_can_take(BIG_PAGE_FRAMES) { frames.allocate_block(BIG_PAGE_ORDER) } else { None }
        })
    });
    let Some(block) = block else {
        process.uncharge_own(BIG / PAGE_SIZE);
        return false;
    };
    // Zeroed, as every page a program is given - page by page, each
    // through a temporary mapping where the block is high memory.
    for page in 0..BIG_PAGE_FRAMES as u64 {
        mm::zero_page(PhysAddr::new(block.as_u64() + page * PAGE_SIZE));
    }
    if tables.map(VirtAddr::new(window), block, PageSize::Size2M, flags, &mut mm::LockedFrames).is_err() {
        mm::with_frames(|frames| frames.free_block(block, BIG_PAGE_ORDER));
        process.uncharge_own(BIG / PAGE_SIZE);
        return false;
    }
    mmu::commit_mappings();
    BIG_PAGES.fetch_add(1, Ordering::Relaxed);
    true
}

/// Big pages programs have been given, for the boot's report.
pub static BIG_PAGES: AtomicU64 = AtomicU64::new(0);

/// Splits the big pages in `range`'s windows that `range` does not
/// cover whole, or every one if `all` (K91): what is done to a part of
/// one must not be done to the rest.
fn split_big(tables: &mut PageTables, range: &core::ops::Range<u64>, all: bool) -> Result<(), Error> {
    // Only windows with something in them (`next_page`).
    let mut window = range.start & !(BIG - 1);
    while let Some(at) = next_page(tables, window, range.end) {
        window = at & !(BIG - 1);
        let whole = window >= range.start && window + BIG <= range.end;
        if all || !whole {
            tables.split(VirtAddr::new(window), &mut mm::LockedFrames).map_err(|_| Error::OutOfMemory)?;
        }
        window += BIG;
    }
    Ok(())
}

/// The first page at or after `from`, before `end`, that may be mapped
/// (`PageTables::next_present`): the walks below skip what has no
/// tables. Page by page, a 64 GiB reservation never touched cost 16M
/// walks under the process's tables lock, interrupts off - seconds
/// under emulation, CPU 0 without a tick, services stopped as hung; one
/// `mmap(PROT_NONE)` from any program could do it (K?-oom-stall). Now a
/// walk costs what is mapped in the range, not how wide it is.
fn next_page(tables: &PageTables, from: u64, end: u64) -> Option<u64> {
    tables.next_present(VirtAddr::new(from), VirtAddr::new(end)).map(|at| at.as_u64())
}

/// Takes the pages of `range` out of the tables, a big page whole where
/// one lies wholly inside; their frames, for the caller to give back
/// once every CPU has forgotten them. Big pages cut by `range` must be
/// split first (`split_big`).
fn unmap_range(tables: &mut PageTables, range: core::ops::Range<u64>) -> Vec<PhysAddr> {
    let mut taken = Vec::new();
    let mut page = range.start;
    // A mapping undone part way: a few pages, each forgotten at once.
    let mut forget = Forget::at_once();
    while let Some(at) = next_page(tables, page, range.end) {
        page = unmap_at(tables, at, range.end, &mut taken, &mut forget);
    }
    taken
}

/// `unmap_range`'s step: the page at `page` - or the big page starting
/// there, if it lies before `end` whole - out of the tables, its frames
/// added to `taken`; where to look next.
fn unmap_at(tables: &mut PageTables, page: u64, end: u64, taken: &mut Vec<PhysAddr>, forget: &mut Forget) -> u64 {
    if page % BIG == 0 && page + BIG <= end {
        if let Some(first) = tables.unmap_big(VirtAddr::new(page)) {
            // One entry: a TLB entry for any address in it is dropped by
            // forgetting this one (both architectures).
            forget.page(page);
            taken.extend((0..BIG / PAGE_SIZE).map(|n| PhysAddr::new(first.as_u64() + n * PAGE_SIZE)));
            return page + BIG;
        }
    }
    // The pages of one table of entries in one walk (mem-fast-3), at
    // most RUN of them.
    // Each page forgotten only once its entry is empty, after the run
    // (the review: `Forget::at_once`, unmap_range's, flushes at once - a
    // flush before the clear could leave a CPU a translation of a frame
    // given back).
    let run_end = end.min(page.saturating_add(RUN * PAGE_SIZE));
    let mut emptied = Emptied::new();
    let ran = tables.rewrite_leaves(VirtAddr::new(page), VirtAddr::new(run_end), |at, frame, _| {
        emptied.note(at.as_u64());
        // The zero page (K92) is nobody's to give back.
        if frame != mm::zero_frame() {
            taken.push(frame);
        }
        kernel64::paging::Leaf::Empty
    });
    emptied.forget(forget);
    if let Some(next) = ran {
        return next.as_u64();
    }
    if let Some(frame) = tables.unmap(VirtAddr::new(page)) {
        forget.page(page);
        if frame != mm::zero_frame() {
            taken.push(frame);
        }
    }
    page + PAGE_SIZE
}

/// The pages one run of `rewrite_leaves` changed (at most RUN), to be
/// forgotten after it - when their entries are written.
struct Emptied {
    pages: [u64; RUN as usize],
    count: usize,
}

impl Emptied {
    fn new() -> Emptied {
        Emptied { pages: [0; RUN as usize], count: 0 }
    }
    fn note(&mut self, page: u64) {
        self.pages[self.count] = page;
        self.count += 1;
    }
    fn forget(&self, forget: &mut Forget) {
        self.pages[..self.count].iter().for_each(|&page| forget.page(page));
    }
}

/// Pages a walk's step takes at most from one table of entries
/// (`PageTables::rewrite_leaves`, mem-fast-3): a chunk (CHUNK pages)
/// holds several steps, and the next look (`next_page`) skips what is
/// absent past it.
const RUN: u64 = 64;

/// Pages a walk handles in one hold of the tables lock (K?-long-unmap):
/// a few milliseconds under emulation, with interrupts off.
const CHUNK: usize = 512;

/// Hands each page of `range` that may be mapped (`next_page`) to
/// `each`, which does its work and says where to look next - CHUNK at
/// a time, the tables lock taken for each chunk and let go between, so
/// that this CPU takes its interrupts. Only for a range nobody else
/// changes meanwhile: a leaving region's. Stops if the tables are gone
/// (the process is ending: its teardown takes the rest).
///
/// `each` tells `Forget` the pages it took out or changed. Returns
/// whether it told any: **then the caller must `tlb::shootdown` the
/// range** before what those pages pointed at is reused or the change
/// is relied on. On AArch64 they are forgotten everywhere when each
/// chunk ends already (`Forget`'s drop); elsewhere only the shootdown
/// forgets them, on this CPU too (unmap-walk-1): until it, any CPU may
/// still use an old translation, as the others always could.
#[must_use = "pages told to Forget are forgotten only by a tlb::shootdown after the walk"]
fn in_chunks(process: &Process, range: core::ops::Range<u64>, mut each: impl FnMut(&mut PageTables, u64, &mut Forget) -> u64) -> bool {
    let mut page = range.start;
    let mut told = false;
    loop {
        let mut tables = process.tables();
        let Some(tables) = tables.as_mut() else { return told };
        // Declared after the lock: dropped - its pages forgotten - before
        // it, on every way out of this block.
        let mut forget = Forget::batched(process);
        // CHUNK pages a hold, a step's pages counted as it went (a run of
        // a table's entries, mem-fast-3, or a big page), at least one.
        let mut left = CHUNK as u64;
        while left > 0 {
            let Some(at) = next_page(tables, page, range.end) else {
                return told || forget.count > 0;
            };
            page = each(tables, at, &mut forget);
            // A step past RUN pages is a big page: one entry, counted
            // one, as every step was before (else a chunk held one).
            let pages = page.saturating_sub(at).div_ceil(PAGE_SIZE);
            left = left.saturating_sub(if pages > RUN { 1 } else { pages.max(1) });
        }
        told |= forget.count > 0;
    }
}

/// Pages one chunk forgets one by one on AArch64; past this, all the
/// process's at once. The x86 shootdown's PAGE_BY_PAGE (tlb.rs) is the
/// same choice for the same reason.
const FORGET_ONE_BY_ONE: usize = 32;

/// The pages a walk took out of the tables or changed, for every CPU to
/// forget (long-unmap-3). On AArch64 forgetting a page is a broadcast
/// (`tlbi vaae1is`, then `dsb ish`, which waits for every CPU): one per
/// page made a walk of 1.5 GiB take 10 s under emulation, against 0.2 s
/// on x86 (journal long-unmap-3). So a chunk's pages are kept and
/// forgotten together when it ends: one by one if few, else every
/// entry under the process's tag (its ASID, `tlbi aside1is` -
/// `mmu::forget_tag`), as Linux's arm64 flush_tlb_range does past
/// MAX_DVM_OPS.
///
/// Elsewhere a walk's pages are left to the shootdown its caller makes
/// after it (unmap-walk-1), which forgets them on this CPU as well as
/// the others: x86's (tlb.rs: page by page up to 32, else CR3 reloaded),
/// RISC-V's (`forget_here`), LoongArch's (`forget_everywhere`). Until
/// then each page was forgotten here at once with `invlpg` as well -
/// the same work twice, and not cheap: ~355 cycles a page under KVM,
/// 27,000 of the 32,600 an unmap of a 308 KiB READ_INTO buffer took
/// (schedbench, unmap-walk-1's journal). A walk frees no page tables
/// (`PageTables::unmap` keeps them), so no paging-structure cache needs
/// an `invlpg` before the shootdown either.
struct Forget {
    /// How this one forgets.
    how: How,
    pages: [u64; FORGET_ONE_BY_ONE],
    /// How many pages were told, kept or not.
    count: usize,
}

enum How {
    /// Each page as it is told (`unmap_range`'s few).
    AtOnce,
    /// Kept, and forgotten when the chunk ends under the process's tag
    /// (AArch64).
    Tag(u16),
    /// Left to the caller's shootdown (`in_chunks` says so).
    Shootdown,
}

impl Forget {
    /// For a chunk of `process`'s walk (`in_chunks`).
    fn batched(process: &Process) -> Forget {
        let how = if cfg!(target_arch = "aarch64") { How::Tag(process.space().tag()) } else { How::Shootdown };
        Forget { how, pages: [0; FORGET_ONE_BY_ONE], count: 0 }
    }

    /// Each page forgotten as it is told.
    fn at_once() -> Forget {
        Forget { how: How::AtOnce, pages: [0; FORGET_ONE_BY_ONE], count: 0 }
    }

    /// The entry for `page` was taken out or changed.
    fn page(&mut self, page: u64) {
        match self.how {
            How::AtOnce => mmu::flush(page),
            How::Shootdown => {}
            How::Tag(_) => {
                if let Some(slot) = self.pages.get_mut(self.count) {
                    *slot = page;
                }
            }
        }
        self.count += 1;
    }
}

impl Drop for Forget {
    fn drop(&mut self) {
        let How::Tag(tag) = self.how else { return };
        if self.count > FORGET_ONE_BY_ONE {
            mmu::forget_tag(tag);
        } else {
            // One wait for all of them (long-unmap-4).
            mmu::flush_pages(&self.pages[..self.count]);
        }
    }
}

/// `fault_in`'s work, with both locks held (mappings, then tables).
/// Sets `shoot` when a page that was mapped now maps another frame
/// (K92: the zero page, written): every CPU must forget the old one,
/// once the caller has let the locks go (tlb.rs).
/// `found`: what the tables held at `address` when the caller looked,
/// its locks held since - not looked up again (mem-fast-2).
#[allow(clippy::too_many_arguments)]
fn fill(process: &Process, mappings: &Regions<Mapping>, tables: &mut PageTables, address: u64, write: bool, found: Option<Translation>, found_mapping: FoundMapping, shoot: &mut bool) -> Fault {
    // One of its file pages (J29 part 2): mapped if in memory; never
    // written. Not there, it is NotOurs here - `user_page` tells that
    // from a bad address (`Refused::Paged`), and the CPU's fault asks
    // the pager first (`file_fault`).
    let Some((access, prepaid)) = fill_access(process, address, found_mapping) else {
        if write {
            return Fault::NotOurs;
        }
        return match file_page_now(process, tables, address) {
            Some(FileTouch::Mapped) => Fault::Filled,
            Some(FileTouch::NoTable) => Fault::NoMemory,
            _ => Fault::NotOurs,
        };
    };
    // A page with no access is never filled: the touch is a fault, and
    // a system call's buffer there is refused.
    if !access.allows(write) {
        return Fault::NotOurs;
    }
    let writable = access == Access::ReadWrite;
    // Code made at run time (jit-1): a page of a reservation made
    // read-and-run before it was ever touched is mapped runnable when
    // first touched - not with NO_EXECUTE as a data page (ports-64-jit-1,
    // from review: an instruction fetch there faulted, found the page
    // present and "filled", and faulted again for ever).
    let code = access == Access::ReadExecute;
    let page = address & !(PAGE_SIZE - 1);
    let flags = access.page_flags(mm::no_execute());
    // Two threads may touch the same new page at once: both fault, and
    // the second to get here finds it filled.
    if let Some(translation) = found {
        // A write where the page is mapped read-only though the memory
        // is writable: the zero page, or a debugger's copy of it.
        if write && writable && !translation.flags.contains(Flags::WRITABLE) {
            return written_at_last(process, tables, page, translation.physical, flags, prepaid, false, shoot);
        }
        // Code whose page is still the shared zero page, which is never
        // run (`retag`): read before it was made code, it can only fault
        // now by being run - it gets a zeroed frame of its own, runnable,
        // as a write would have given it one.
        if code && translation.physical.align_down(PAGE_SIZE) == mm::zero_frame() {
            return written_at_last(process, tables, page, translation.physical, flags, prepaid, true, shoot);
        }
        return Fault::Filled;
    }
    // A read of memory never written (K92): the shared zero page,
    // read-only, which costs no frame and is not charged. The first
    // write gives the page a frame of its own. Not code: the zero page
    // is never run, so code takes a zeroed frame of its own below.
    if !write && !code {
        // No frame charged for the page - but maybe tables made for it
        // (map-limit-1): `tables_refused`. Reads of a 64 GiB reservation
        // a byte every 2 MiB made a table each, never refused (review).
        if let Some(fault) = tables_refused(process, tables, page) {
            return fault;
        }
        let zero = flags.without(Flags::OWNED).without(Flags::WRITABLE);
        if tables.map(VirtAddr::new(page), mm::zero_frame(), PageSize::Size4K, zero, &mut mm::LockedFrames).is_err() {
            return Fault::NoMemory; // no frame left for a page table
        }
        mmu::user_page_added(page);
        return Fault::Filled;
    }
    if !code && fill_big(process, mappings, tables, address, access, flags) {
        return Fault::Filled;
    }
    // .bss was charged when the program was loaded (spawn-4).
    if !prepaid && !process.charge_own(1) {
        return Fault::OverLimit(process.account.used(), process.account.limit());
    }
    // A program's page: never one of the kernel's reserve (K85); from
    // this CPU's own frames, and zeroed - ahead, by its idle loop, if it
    // had time (spawn-6) - without the allocator's lock (K69), which only
    // a new page table takes.
    let mapped = mm::zeroed_program_frame().and_then(|frame| {
        // Zeroes written as data, about to be run: the caches as for any
        // code made at run time.
        if code {
            code_page(frame);
        }
        if tables.map(VirtAddr::new(page), frame, PageSize::Size4K, flags, &mut mm::LockedFrames).is_err() {
            mm::with_frames(|frames| frames.free(frame)); // no frame left for a page table
            return None;
        }
        Some(())
    });
    if mapped.is_none() {
        if !prepaid {
            process.uncharge_own(1);
        }
        return Fault::NoMemory;
    }
    mmu::user_page_added(page);
    Fault::Filled
}

/// A write to a page of writable memory mapped read-only (K92): the
/// shared zero page gets a zeroed frame of its own in its place, charged;
/// a frame the program already owns (a debugger's copy of the zero page)
/// is only made writable.
/// `prepaid`: the page is .bss, charged when the program was loaded.
/// `code`: the zero page is replaced for being run, not written
/// (ports-64-jit-1): the new frame's caches made right first.
#[allow(clippy::too_many_arguments)]
fn written_at_last(process: &Process, tables: &mut PageTables, page: u64, physical: PhysAddr, flags: Flags, prepaid: bool, code: bool, shoot: &mut bool) -> Fault {
    let page_address = VirtAddr::new(page);
    if physical.align_down(PAGE_SIZE) != mm::zero_frame() {
        tables.unmap(page_address);
        mmu::flush(page);
        // Its tables are there: this takes no frame and cannot fail.
        let _ = tables.map(page_address, physical.align_down(PAGE_SIZE), PageSize::Size4K, flags, &mut mm::LockedFrames);
        mmu::commit_mappings();
        return Fault::Filled;
    }
    if !prepaid && !process.charge_own(1) {
        return Fault::OverLimit(process.account.used(), process.account.limit());
    }
    // Zeroed, as the page it takes the place of (ahead, if the idle loop
    // had time: spawn-6).
    let Some(frame) = mm::zeroed_program_frame() else {
        if !prepaid {
            process.uncharge_own(1);
        }
        return Fault::NoMemory;
    };
    if code {
        code_page(frame);
    }
    tables.unmap(page_address);
    mmu::flush(page);
    let _ = tables.map(page_address, frame, PageSize::Size4K, flags, &mut mm::LockedFrames);
    mmu::commit_mappings();
    // Another CPU may still read the zero page there.
    *shoot = true;
    Fault::Filled
}

static NEXT_PID: AtomicU64 = AtomicU64::new(1);

/// Loads and starts a program: `load`, then `start`.
pub fn spawn(
    name: &str,
    file: &[u8],
    handles: Vec<(Object, Rights)>,
) -> Result<(Arc<Process>, ThreadId), LoadError> {
    let process = load(name, file)?;
    let thread = start(&process, handles, 0);
    Ok((process.process, thread))
}

/// `spawn`, of a system process (K45): the kernel's first process,
/// keeper. Marked before it starts: its first act is to start init with
/// abi::SPAWN_SYSTEM, which only a system process may ask for - marked
/// after the start (at set_essential), it could ask first and be
/// refused, and the system would not start.
pub fn spawn_system(name: &str, file: &[u8], handles: Vec<(Object, Rights)>) -> Result<(Arc<Process>, ThreadId), LoadError> {
    let process = load(name, file)?;
    process.process.mark_system();
    let thread = start(&process, handles, 0);
    Ok((process.process, thread))
}

/// A loaded program, not yet started.
pub struct Loaded {
    process: Arc<Process>,
    entry: u64,
}

impl Loaded {
    /// Where its stack ends and its memory_reserve search begins: for
    /// K25's self-test.
    pub fn layout(&self) -> (u64, u64) {
        (self.process.stack.end, self.process.mappings.lock().base())
    }

    /// Where it starts: its entry point.
    pub fn entry(&self) -> u64 {
        self.entry
    }
}

impl core::ops::Deref for Loaded {
    type Target = Arc<Process>;
    fn deref(&self) -> &Arc<Process> {
        &self.process
    }
}

/// The memory limit a program gets unless its parent's is lower, in
/// pages: account::default_limit of the machine's, worked out once.
fn default_limit() -> u64 {
    static LIMIT: AtomicU64 = AtomicU64::new(0);
    match LIMIT.load(Ordering::Relaxed) {
        0 => {
            let limit = account::default_limit(mm::boot_free_frames()).max(1);
            LIMIT.store(limit, Ordering::Relaxed);
            limit
        }
        limit => limit,
    }
}

/// Every process that still exists, for `process_list`. Weak: listing a
/// process must not keep it alive.
static ALL: IrqLock<Vec<alloc::sync::Weak<Process>>> = IrqLock::new(Vec::new());

/// The processes that exist (running, or ended but still referenced).
pub fn all() -> Vec<Arc<Process>> {
    let mut all = ALL.lock();
    all.retain(|p| p.strong_count() > 0);
    // A record an exec replaced (J57) is a stub: the process is listed
    // once, as the record it is now, with the same pid.
    // A record prepared for an exec and not yet run (J57) is not the
    // process either.
    let live: Vec<Arc<Process>> = all.iter().filter_map(|p| p.upgrade()).filter(|p| !p.replaced() && p.link.life.get() != kernel64::exec::PREPARED).collect();
    drop(all);
    // In the moment of a swap both records of a pid are Running and
    // Execing: the new one is listed (Track A's item 4: never a pid twice).
    let shown_twice = |p: &Arc<Process>| p.link.life.get() == kernel64::exec::EXECING && live.iter().any(|q| q.pid == p.pid && !Arc::ptr_eq(p, q));
    live.iter().filter(|p| !shown_twice(p)).cloned().collect()
}

/// For the state dump (cmake-hang-1): `f` of each process and its handle
/// table, as far as both can be had without waiting - false if the list
/// itself was locked (nothing looked at). A table whose lock is held is
/// passed as None. Never waits: the dump may run while any lock is held.
pub fn each_table_now(mut f: impl FnMut(&Process, Option<&CapTable<Object>>)) -> bool {
    let Some(all) = ALL.try_lock() else { return false };
    for weak in all.iter() {
        let Some(process) = weak.upgrade() else { continue };
        let table = process.handles.try_lock();
        f(&process, table.as_deref());
    }
    true
}

/// A process's own exit code, if this record has ended - read with no
/// wait, for the state dump (`exit_code` waits for the end's last step).
pub fn ended_now(process: &Process) -> Option<i64> {
    let code = process.exit_code.load(Ordering::Acquire);
    (code != RUNNING).then_some(code)
}

/// Wakes everyone in `process_wait` whenever any process ends.
pub static EXITS: threads::WaitQueue = threads::WaitQueue::new();

/// Loads the ELF executable `file` into a new address space. Nothing
/// runs yet; this is the step that can fail.
///
/// `file` may be anything - a program from the disk is whatever someone
/// put there. `elf::parse` checks all of it; a program must also lie
/// below the mapping area, so no segment can sit where the kernel will
/// later place a memory object, or on the stack.
///
/// The file is read through `elf::Source`: a slice (the programs built
/// into the kernel), or the pages of the memory object a program from
/// the disk came in, read where they are.
pub fn load(name: &str, file: &(impl elf::Source + ?Sized)) -> Result<Loaded, LoadError> {
    load_limited(name, file, None)
}

/// `load`, the new program's memory limit no more than `limit` pages.
///
/// The limit is the lowest of: the machine's default; that of the
/// process loading it; and `limit`, which spawn_image takes from the
/// program file's memory object - the limit of whoever made it. That is
/// how a program started through init (posix_spawn, the shell) gets
/// the limit of the one who asked, not init's: the asker read the file
/// into an object of its own, and cannot make one counted against
/// anyone else.
pub fn load_limited(name: &str, file: &(impl elf::Source + ?Sized), limit: Option<u64>) -> Result<Loaded, LoadError> {
    load_from(name, file, limit, None, None)
}

/// Who a program is loaded as (J57): a process of its own (None), or
/// the next self of `Some(requester)` - its pid and its account, so that
/// old and new are counted together until the exec (peak memory is
/// both) and the pid and account never change.
pub type LoadAs<'a> = Option<&'a Arc<Process>>;

/// `load_limited` for an exec (J57): the requester's next self.
pub fn load_limited_as(name: &str, file: &(impl elf::Source + ?Sized), limit: Option<u64>, requester: &Arc<Process>) -> Result<Loaded, LoadError> {
    load_from(name, file, limit, None, Some(requester))
}

/// `load_sealed` for an exec (J57).
pub fn load_sealed_as(name: &str, object: &Arc<MemoryObject>, limit: Option<u64>, requester: &Arc<Process>) -> Result<Loaded, LoadError> {
    debug_assert!(object.sealed());
    load_image(name, object, limit, Some(requester))
}

/// `load_from` a sealed object: a clean paged one (J29 part 2), or an
/// alias of one, or a mixed one (j29-paged-2), read through its pager or
/// its pieces' (`PagedFile`); any other where its pages are.
fn load_image(name: &str, object: &Arc<MemoryObject>, limit: Option<u64>, load_as: LoadAs) -> Result<Loaded, LoadError> {
    if object.pager().is_some() || object.is_mixed() {
        let file = PagedFile { object, failed: IrqLock::new(None) };
        return load_from(name, &file, limit, Some(object), load_as);
    }
    load_from(name, &**object, limit, Some(object), load_as)
}

/// `load_limited` from a sealed memory object (J29): its read-only pages
/// - code, constants - are the object's own frames, not copies. Nobody
/// can write them: the object is sealed, so no writable mapping of it
/// can exist (J58). The rest is copied, as from any file.
///
/// From a clean paged object (J29 part 2) those pages are not even read:
/// each is the object's page, mapped at its first touch (`file_fault`).
pub fn load_sealed(name: &str, object: &Arc<MemoryObject>, limit: Option<u64>) -> Result<Loaded, LoadError> {
    debug_assert!(object.sealed());
    load_image(name, object, limit, None)
}

/// Whether the file's page at `page_offset` is a whole page of an
/// object of `size` bytes: the frame `whole_page_of` would share, of a
/// paged object (J29 part 2).
fn whole_page_in(size: u64, page_offset: u64) -> bool {
    page_offset.is_multiple_of(PAGE_SIZE) && page_offset.checked_add(PAGE_SIZE).is_some_and(|end| end <= size)
}

/// What the loader does with a page of a clean paged file that is not
/// .bss (J29 part 2), decided before the page tables are made.
enum Planned {
    /// The object's page, mapped at the first touch.
    Later,
    /// A frame of the program's own, filled and charged already.
    Ready(PhysAddr),
    /// A frame of a plain sealed piece of a mixed image (j29-paged-2):
    /// shared, as a sealed program file's whole pages are (J29).
    Shared(PhysAddr),
}

/// Where a planned program's file pages come from (J29 part 2,
/// j29-paged-2): one clean paged object of `size` bytes, or a mixed
/// image's pieces.
#[derive(Clone, Copy)]
enum PlanFrom<'a> {
    Clean(u64),
    Mixed(&'a MemoryObject),
}

/// The frame of `object` that holds file offset `offset`, if a page of
/// it does: `offset` on a page boundary and the whole page inside.
fn whole_page_of(object: &MemoryObject, offset: u64) -> Option<PhysAddr> {
    if offset % PAGE_SIZE != 0 || offset + PAGE_SIZE > object.size() {
        return None;
    }
    object.frames().get((offset / PAGE_SIZE) as usize).copied()
}

fn load_from(
    name: &str,
    file: &(impl elf::Source + ?Sized),
    limit: Option<u64>,
    shared: Option<&Arc<MemoryObject>>,
    load_as: LoadAs,
) -> Result<Loaded, LoadError> {
    // Below the mapping area, and off its first page's neighbour.
    let parsed = elf::parse(file, MAPPING_AREA.start - PAGE_SIZE);
    // A paged file's page that could not be read was zeros (J29 part 2):
    // that, not what the zeros looked like, is why it failed.
    if let Some(error) = file.failed() {
        return Err(LoadError::Unread(error));
    }
    let mut image = parsed.map_err(LoadError::Elf)?;
    let linked_at = image.span().start;
    if image.movable {
        image.place(program_base(&image), MAPPING_AREA.start - PAGE_SIZE).map_err(LoadError::Elf)?;
    }
    // How far it moved: what a late image's "base of image 0" adds.
    let bias = image.span().start.wrapping_sub(linked_at);
    let mut pages = default_limit();
    if let Some(loader) = current() {
        pages = pages.min(loader.account.limit());
    }
    if let Some(limit) = limit {
        pages = pages.min(limit);
    }
    // An exec's (J57): the requester's own account, its limit as it is
    // - the smaller one (the file's maker's, or the machine's) is put on
    // it at the exec (`Prepared::limit`), since a limit only goes down.
    let account = match load_as {
        Some(requester) => Arc::clone(&requester.account),
        None => Arc::new(Account::new(pages)),
    };

    // A clean paged file (J29 part 2): each page decided now, and the
    // pages the loader writes - relocations, RELRO, a writable segment's,
    // a page only partly the file's - made and filled now, before any
    // lock is taken: reading them may wait for the pager. The rest of
    // the file's pages are left for their first touch (`file_fault`),
    // and never read unless touched.
    let mut own = 0u64;
    let clean = shared.and_then(MemoryObject::clean_of);
    // A linked program's mixed image (j29-paged-2): planned the same way,
    // its pieces' pages each from where they are.
    let from = match (&clean, shared) {
        (Some(object), _) => Some(PlanFrom::Clean(object.size())),
        (None, Some(object)) if object.is_mixed() => Some(PlanFrom::Mixed(object)),
        _ => None,
    };
    let mut file_objects: Vec<Arc<MemoryObject>> = clean.iter().cloned().collect();
    let mut file_ranges = FileRanges::new();
    let mut plan: Vec<Planned> = Vec::new();
    let give_back_plan = |plan: &[Planned]| {
        mm::with_frames(|frames| {
            for planned in plan {
                if let Planned::Ready(frame) = planned {
                    frames.free(*frame);
                }
            }
        })
    };
    if let Some(from) = from {
        let planned = plan_paged(&image, file, &account, from, &mut plan, &mut own, &mut file_ranges, &mut file_objects);
        let planned = match (planned, file.failed()) {
            (_, Some(error)) => Err(LoadError::Unread(error)),
            (planned, None) => planned,
        };
        if let Err(error) = planned {
            give_back_plan(&plan);
            account.uncharge(own);
            return Err(error);
        }
    }

    // SAFETY: frames are reached through the direct map.
    let mut tables = mm::with_memory(|kernel, frames| unsafe {
        PageTables::new_user(frames, mm::PHYSICAL_OFFSET, kernel)
    })
    .ok_or(LoadError::OutOfMemory)?;
    // Its table for user mode, if the kernel keeps its tables from
    // programs (K94, x86): 0 if not.
    let Ok(user_root) = mmu::add_user_root(&mut tables) else {
        mm::with_frames(|frames| tables.destroy(frames));
        give_back_plan(&plan);
        account.uncharge(own);
        return Err(LoadError::OutOfMemory);
    };

    // The plan's next page (a clean paged file's, J29 part 2): those
    // before it are mapped, or taken.
    let mut next_planned = 0usize;
    let mut cow: Vec<core::ops::Range<u64>> = Vec::new();
    let mut zero_fill: Vec<core::ops::Range<u64>> = Vec::new();
    let mut data: Vec<core::ops::Range<u64>> = Vec::new();
    let loaded = mm::with_frames(|frames| -> Result<(), LoadError> {
        // A page at `virt`: zeroed, then `bytes` of the file from
        // `from` written at `at` in it.
        // Or, if `shared` is given, that frame of the sealed object's.
        // And `fixes`, a movable program's relocations in it (K25),
        // written over what the file had there.
        // In the program's own byte order (K172) and width (k175-3): its
        // machine's.
        let (byte_order, class) = (image.byte_order, image.class);
        let mut map_page = |virt: u64,
                            flags: Flags,
                            at: usize,
                            from: u64,
                            bytes: usize,
                            shared: Option<PhysAddr>,
                            fixes: &[elf::Relocation],
                            ready: Option<PhysAddr>| {
            // Made already, filled and charged (J29 part 2, `plan_paged`):
            // mapped as a page made here is, OWNED.
            if let Some(frame) = ready {
                let flags = flags | Flags::USER | Flags::OWNED;
                return tables.map(VirtAddr::new(virt), frame, PageSize::Size4K, flags, frames).map_err(|_| {
                    // Not mapped, so `destroy` will not find it.
                    frames.free(frame);
                    LoadError::OutOfMemory
                });
            }
            if let Some(frame) = shared {
                if !flags.contains(Flags::NO_EXECUTE) {
                    mmu::code_written(phys_to_virt(frame).as_mut_ptr::<u8>(), PAGE_SIZE as usize);
                }
                // A writable page is shared read-only until it is written
                // (K87): then it gets a copy of its own.
                if flags.contains(Flags::WRITABLE) {
                    match cow.last_mut() {
                        Some(last) if last.end == virt => last.end += PAGE_SIZE,
                        _ => cow.push(virt..virt + PAGE_SIZE),
                    }
                }
                return tables
                    .map(VirtAddr::new(virt), frame, PageSize::Size4K, flags.without(Flags::WRITABLE) | Flags::USER, frames)
                    .map_err(|_| LoadError::OutOfMemory);
            }
            // Counted before it is taken, and remembered (J57): the
            // record's own pages, given back when its tables go - and
            // here if loading fails, since the account may be a running
            // process's (an exec's).
            if !account.charge(1) {
                return Err(LoadError::OverLimit);
            }
            own += 1;
            let frame = frames.allocate_for_program().ok_or(LoadError::OutOfMemory)?;
            let page = phys_to_virt(frame).as_mut_ptr::<u8>();
            // SAFETY: a fresh frame, reached through the direct map, and
            // nothing else refers to it yet.
            let contents = unsafe {
                page.write_bytes(0, PAGE_SIZE as usize);
                core::slice::from_raw_parts_mut(page, PAGE_SIZE as usize)
            };
            // (A page past the file's bytes - .bss, the stack - reads
            // nothing: its `from` may be past the end.)
            if bytes > 0 {
                file.read(from, &mut contents[at..at + bytes]);
            }
            // elf.rs checked each lies whole inside one page of the image:
            // a word of the program's class (8 bytes, 4 for ELF32).
            for fix in fixes {
                let at = (fix.address - virt) as usize;
                byte_order.put(class, &mut contents[at..], fix.value);
            }
            // Instructions, written as data: some CPUs must be told
            // before they will run what was written.
            if !flags.contains(Flags::NO_EXECUTE) {
                mmu::code_written(page, PAGE_SIZE as usize);
            }
            let flags = flags | Flags::USER | Flags::OWNED;
            tables.map(VirtAddr::new(virt), frame, PageSize::Size4K, flags, frames).map_err(|_| {
                // Not mapped, so `destroy` will not find it: free it here.
                frames.free(frame);
                LoadError::OutOfMemory
            })
        };

        // .bss is charged now, all of it, though filled only when touched
        // (spawn-4): a program over its limit is refused here, at load -
        // never ended later by a touch of its own .bss.
        if !image.charge_later(&account) {
            return Err(LoadError::OverLimit);
        }
        for segment in &image.segments {
            let mut flags = Flags::NONE;
            if segment.writable {
                flags |= Flags::WRITABLE;
            }
            if !segment.executable {
                flags |= mm::no_execute();
            }
            let first = segment.virtual_range.start & !(PAGE_SIZE - 1);
            for page in (first..segment.virtual_range.end).step_by(PAGE_SIZE as usize) {
                let fixes = image.relocations_in(page);
                // RELRO (shlib-5): written here, by the loader, and never
                // again - mapped read-only, so a program's GOT and its
                // constant pointers cannot be overwritten by a bug. Not
                // copy-on-write either: a file page stays the sealed
                // object's. (.bss, filled later, is never RELRO.)
                let flags = if image.read_only_after_relocation(page) { flags.without(Flags::WRITABLE) } else { flags };
                // What MEMORY_PROTECT may freeze (webkit-1): a writable
                // page, never code (W^X: no segment is both), not RELRO.
                if flags.contains(Flags::WRITABLE) && !segment.executable {
                    match data.last_mut() {
                        Some(last) if last.end == page => last.end += PAGE_SIZE,
                        Some(last) if last.end > page => {} // a page two segments share: there already
                        _ => data.push(page..page + PAGE_SIZE),
                    }
                }
                match image.page(segment, page) {
                    // .bss (spawn-4): charged above, filled later. The
                    // first touch fills it, as a stack page (`fill`): the
                    // shared zero page to read, a zeroed frame of its own
                    // when written - not charged again. Most of a
                    // program's .bss is never touched, and a start zeroed
                    // every page of it.
                    elf::Page::Zero => match zero_fill.last_mut() {
                        Some(last) if last.end == page => last.end += PAGE_SIZE,
                        _ => zero_fill.push(page..page + PAGE_SIZE),
                    },
                    // A clean paged file's page (J29 part 2), as planned:
                    // left for its first touch, or its frame made already
                    // - mapped as `map_page` maps one it made, OWNED.
                    _ if from.is_some() => {
                        let planned = plan.get(next_planned).ok_or(LoadError::OutOfMemory)?;
                        next_planned += 1;
                        match *planned {
                            Planned::Ready(frame) => map_page(page, flags, 0, 0, 0, None, &[], Some(frame))?,
                            // A mixed image's plain piece (j29-paged-2):
                            // its frame, shared, not OWNED.
                            Planned::Shared(frame) => map_page(page, flags, 0, 0, 0, Some(frame), &[], None)?,
                            Planned::Later => {}
                        }
                    }
                    // A page that is all the file's, nothing written over
                    // it, is the sealed object's own frame (J29). Not
                    // OWNED: the object frees it, not the tables - and
                    // the process holds the object (`image`) as long as
                    // it exists, so the frame cannot go while mapped. Not
                    // charged: it is counted already, to whoever made the
                    // object.
                    elf::Page::File { page_offset, at, from, bytes } => {
                        let frame = shared.and_then(|object| whole_page_of(object, page_offset));
                        map_page(page, flags, at, from, bytes, frame, fixes, None)?;
                    }
                    elf::Page::Copy { at, from, bytes } => map_page(page, flags, at, from, bytes, None, fixes, None)?,
                }
            }
        }
        Ok(())
    });
    if let Err(error) = loaded {
        mm::with_frames(|frames| tables.destroy(frames));
        // The planned frames not mapped yet (J29 part 2).
        give_back_plan(plan.get(next_planned..).unwrap_or(&[]));
        account.uncharge(own);
        return Err(error);
    }

    // ASLR (K25, journal entry 255): the stack's top lowered by up to
    // 64 MiB (16,384 places), and memory_reserve's search begins at a
    // random page of the first quarter of the mapping area (24 TiB:
    // about 6 billion places). A position-independent program's code
    // and data were placed above (`program_base`); one linked for a
    // fixed address stays there.
    let (stack_top, mappings) = randomized_layout();
    let process = Arc::new(Process {
        // An exec's next self keeps the pid (J57).
        pid: load_as.map_or_else(|| NEXT_PID.fetch_add(1, Ordering::Relaxed), |requester| requester.pid),
        name: String::from(name),
        root: tables.root().as_u64(),
        space: crate::spaces::Space::new(),
        user_root,
        tables: IrqLock::new(Some(tables)),
        exit_code: AtomicI64::new(RUNNING),
        told: kernel64::ends::Told::new(),
        // A record prepared for an exec (J57) is Prepared until the swap:
        // not listed, nothing begins on it.
        link: if load_as.is_some() { kernel64::exec::Link::prepared() } else { kernel64::exec::Link::new() },
        counts: kernel64::smp::Padded::new(Counts { cpu_ns: AtomicU64::new(0), wakeups: AtomicU64::new(0) }),
        sched_priority: AtomicI64::new(abi::sched::DEFAULT),
        sched_fifo: AtomicBool::new(false),
        terminal_groups: IrqLock::new(Vec::new()),
        sched_affinity: IrqLock::new(kernel64::smp::CpuSet::ALL),
        // The first program, the one the kernel loads itself, is init:
        // it may give any priority. Every other starts at the default,
        // and only whoever started it can change that (SCHED_SET).
        sched_ceiling: AtomicI64::new(if current().is_none() { abi::sched::HIGHEST } else { abi::sched::DEFAULT }),
        sched_group: IrqLock::new(kernel64::sched::Group::new()),
        may_log: AtomicBool::new(false),
        abi_version: AtomicU64::new(1),
        kill_requested: AtomicBool::new(false),
        kill_code: AtomicI64::new(abi::STOPPED),
        signals_pending: AtomicU64::new(0),
        signals_caught: AtomicU64::new(0),
        signals_ignored: AtomicU64::new(0),
        signals_held: AtomicU64::new(0),
        signals_blocked: AtomicU64::new(0),
        signal_infos: IrqLock::new(kernel64::sigqueue::Queue::new()),
        signal_entry: AtomicU64::new(0),
        no_child_stops: AtomicBool::new(false),
        job: kernel64::job::Job::new(),
        system: AtomicBool::new(false),
        signals_on_stack: AtomicU64::new(0),
        notify: IrqLock::new(Some(Vec::new())),
        headers: image.headers,
        threads: IrqLock::new(Vec::new()),
        interrupt_asked: IrqLock::new(Vec::new()),
        interrupts_asked: AtomicUsize::new(0),
        handles: IrqLock::new(CapTable::new(abi::HANDLES_MAX)),
        io_ports: IrqLock::new(PortBitmap::NONE),
        io_ports_any: AtomicBool::new(false),
        ports: IrqLock::new(None),
        mappings: IrqLock::new(mappings),
        stack: stack_top - image.stack..stack_top,
        account,
        waiting_for_memory: AtomicU64::new(0),
        own_pages: AtomicU64::new(own),
        alive: AtomicUsize::new(0),
        exec_stopping: AtomicBool::new(false),
        cpu_handed: AtomicU64::new(0),
        started_by: IrqLock::new(None),
        debug: IrqLock::new(crate::debug::State::default()),
        // Its file, if sealed: for its read-only pages (J29), and for
        // PROCESS_IMAGE - kept even if no page is the file's, for imaged
        // to link a late library against (shlib-8).
        images: IrqLock::new(alloc::vec![Placed { bias, object: shared.cloned() }]),
        cow,
        zero_fill,
        data,
        frozen: IrqLock::new(FrozenImage::new()),
        file_pages: FilePages { objects: IrqLock::new(if file_ranges.is_empty() { Vec::new() } else { file_objects }), ranges: file_ranges },
        private_mappings: AtomicUsize::new(0),
        pieces: AtomicUsize::new(0),
        said_full: AtomicBool::new(false),
    });
    // Noted as mapping its file's object (J29 part 2), once for each base
    // its file pages are at, before any is mapped: an eviction takes a
    // page out of its tables as out of any mapping's (`take_out_paged`).
    let files = process.file_pages.objects.lock().clone();
    for (which, base) in process.file_pages.ranges.bases() {
        if let Some(paged) = files.get(which).and_then(|object| object.pager()) {
            paged.mapped_at(&process, base);
        }
    }
    drop(files);
    ALL.lock().push(Arc::downgrade(&process));
    // MIPS64: its code pages were `synci`'d on this CPU only, and the
    // frames may have held other code before - every other CPU drops its
    // instruction cache before the program runs anywhere (ports-64-jit-1,
    // from review). No lock is held here.
    #[cfg(target_arch = "mips64")]
    mmu::code_written_on_others();
    Ok(Loaded { process, entry: image.entry })
}

/// A read-only whole page of a planned program file at `page_offset`,
/// for the page at `page` (J29 part 2, j29-paged-2): Later, noted in
/// `ranges`, if it is a clean object's page - the one file's, or a mixed
/// image's clean piece's (that object in `objects`, added if new);
/// Shared if it is a mixed image's plain piece's frame. None if it must
/// be a copy after all (no room to note it).
fn plan_file_page(from: PlanFrom, page: u64, page_offset: u64, executable: bool, ranges: &mut FileRanges, objects: &mut Vec<Arc<MemoryObject>>) -> Option<Planned> {
    match from {
        PlanFrom::Clean(_) => ranges.add_of(0, page, page_offset, executable).then_some(Planned::Later),
        PlanFrom::Mixed(image) => match image.piece_page(page_offset / PAGE_SIZE)? {
            crate::memory_object::PiecePage::Frame(frame) => Some(Planned::Shared(frame)),
            crate::memory_object::PiecePage::Clean(object, n) => {
                let which = match objects.iter().position(|have| Arc::ptr_eq(have, object)) {
                    Some(which) => which,
                    None => {
                        objects.try_reserve(1).ok()?;
                        objects.push(Arc::clone(object));
                        objects.len() - 1
                    }
                };
                ranges.add_of(which, page, n * PAGE_SIZE, executable).then_some(Planned::Later)
            }
        },
    }
}

/// A clean paged file's pages planned (J29 part 2, `load_from`), in the
/// order its loop meets them, .bss left out: a read-only page that is
/// a whole page of the file is noted in `ranges`, for its first touch;
/// every other is made now - a frame charged to `account` (counted in
/// `own`), zeroed, the file's bytes read into it (the pager asked, and
/// waited for, if they are not in memory), its relocations written,
/// and the instruction caches told if it is code. As `map_page` makes
/// a page, but before any lock is taken. On an error what was made
/// is in `plan` and `own`, for the caller to give back.
///
/// From a mixed image (j29-paged-2) a read-only whole page is its
/// piece's: a clean piece's page is noted for its first touch as a page
/// of that object (added to `objects` when first met), a plain piece's
/// frame is shared.
#[allow(clippy::too_many_arguments)]
fn plan_paged(
    image: &elf::Image,
    file: &(impl elf::Source + ?Sized),
    account: &Account,
    source: PlanFrom,
    plan: &mut Vec<Planned>,
    own: &mut u64,
    ranges: &mut FileRanges,
    objects: &mut Vec<Arc<MemoryObject>>,
) -> Result<(), LoadError> {
    let size = match source {
        PlanFrom::Clean(size) => size,
        PlanFrom::Mixed(object) => object.size(),
    };
    for segment in &image.segments {
        let first = segment.virtual_range.start & !(PAGE_SIZE - 1);
        for page in (first..segment.virtual_range.end).step_by(PAGE_SIZE as usize) {
            let writable = segment.writable && !image.read_only_after_relocation(page);
            let (at, from, bytes) = match image.page(segment, page) {
                elf::Page::Zero => continue,
                // Read-only, all the file's: the object's page, later. (A
                // writable one is copied now: a page written by the
                // program is its own from the start, rather than shared
                // until written - K87's copy-on-write is for a file in
                // memory, which this one is not.)
                elf::Page::File { page_offset, .. } if !writable && whole_page_in(size, page_offset) => {
                    plan.try_reserve(1).map_err(|_| LoadError::OutOfMemory)?;
                    if let Some(planned) = plan_file_page(source, page, page_offset, segment.executable, ranges, objects) {
                        plan.push(planned);
                        continue;
                    }
                    match image.page(segment, page) {
                        elf::Page::File { at, from, bytes, .. } | elf::Page::Copy { at, from, bytes } => (at, from, bytes),
                        elf::Page::Zero => continue,
                    }
                }
                elf::Page::File { at, from, bytes, .. } | elf::Page::Copy { at, from, bytes } => (at, from, bytes),
            };
            plan.try_reserve(1).map_err(|_| LoadError::OutOfMemory)?;
            if !account.charge(1) {
                return Err(LoadError::OverLimit);
            }
            *own += 1;
            let Some(frame) = mm::with_frames(|frames| frames.allocate_for_program()) else {
                account.uncharge(1);
                *own -= 1;
                return Err(LoadError::OutOfMemory);
            };
            plan.push(Planned::Ready(frame));
            let start = phys_to_virt(frame).as_mut_ptr::<u8>();
            // SAFETY: a fresh frame, reached through the direct map, and
            // nothing else refers to it yet.
            let contents = unsafe {
                start.write_bytes(0, PAGE_SIZE as usize);
                core::slice::from_raw_parts_mut(start, PAGE_SIZE as usize)
            };
            if bytes > 0 {
                file.read(from, &mut contents[at..at + bytes]);
            }
            for fix in image.relocations_in(page) {
                let at = (fix.address - page) as usize;
                contents[at..at + 8].copy_from_slice(&fix.value.to_le_bytes());
            }
            if segment.executable {
                mmu::code_written(start, PAGE_SIZE as usize);
            }
        }
    }
    Ok(())
}

/// `process`'s images' load biases (aslr-c-1, the debugger's IMAGES):
/// 0 its start image, then its late ones, as `image_object` numbers them.
pub fn image_biases(process: &Process) -> Vec<u64> {
    process.images.lock().iter().map(|image| image.bias).collect()
}

/// The sealed file of `process`'s image number `index` (shlib-8,
/// PROCESS_IMAGE): 0 its start image, then its late ones.
pub fn image_object(process: &Process, index: u64) -> Option<Arc<MemoryObject>> {
    let images = process.images.lock();
    images.get(usize::try_from(index).ok()?)?.object.clone()
}

/// One page of a late image, ready to map (`map_image`): where, which
/// frame, with what flags, and whether the frame is the process's own
/// (else the sealed object's, shared).
struct ReadyPage {
    at: u64,
    frame: PhysAddr,
    flags: Flags,
    own: bool,
}

/// PROCESS_MAP_IMAGE's work (shlib-8): maps the late image `object` -
/// sealed and linked by imaged, which the caller checked - into
/// `process`, and returns its load bias.
///
/// The same rules as a start (`load_from`, elf.rs), in four steps, and
/// nothing the process can see changes before the last:
///   1. every check: the file whole (`elf::parse_late`: W^X, each
///      relocation 8 aligned bytes in a writable segment of this image,
///      each "base of image k" with k below the images the process
///      has), and room for one more image;
///   2. its place taken in the mapping area (a free range, searched for
///      from the area's random start, K25) - not mapped yet;
///   3. its pages made, with no lock held (a big library is a lot of
///      copying, and an interrupt must never wait for it - the watchdog
///      lesson of entry 286): code and constants that are whole pages
///      of the file are the sealed object's frames, shared; every other
///      page is a frame of the process's own, charged to it, with the
///      relocations written in. Unlike a start, nothing is left for
///      later: no copy-on-write, no .bss filled at the first touch -
///      those lists are fixed at the start, and a late library is
///      small next to its program;
///   4. all its pages mapped at once, under the locks, and the image
///      recorded - or, if a page table cannot be had, everything made
///      given back and the place freed.
/// RELRO pages are mapped read-only: written here, never again.
pub fn map_image(process: &Arc<Process>, object: &Arc<MemoryObject>) -> Result<u64, Error> {
    // 1. Every check.
    let biases: Vec<u64> = process.images.lock().iter().map(|image| image.bias).collect();
    if biases.len() >= abi::image::IMAGES_MAX {
        return Err(Error::TooManyHandles);
    }
    let mut image = elf::parse_late(&**object, MAPPING_AREA.end, biases.len()).map_err(|_| Error::NotExecutable)?;
    let span = image.span();
    // 2. Its place.
    let start = {
        let mut mappings = process.mappings.lock();
        process.room_for_region(&mut mappings)?;
        mappings.allocate_aligned(span.end - span.start, image.align, Mapping::Image(Arc::clone(object))).ok_or(Error::OutOfMemory)?
    };
    let give_back_place = || {
        process.mappings.lock().remove(start);
    };
    if image.place(start, MAPPING_AREA.end).and_then(|()| image.resolve(&biases)).is_err() {
        give_back_place();
        return Err(Error::NotExecutable);
    }
    let bias = start.wrapping_sub(span.start);
    // 3. Its pages.
    let pages = match ready_pages(process, &image, object) {
        Ok(pages) => pages,
        Err(error) => {
            give_back_place();
            return Err(error);
        }
    };
    // MIPS64: as for a program loaded (`load_from`), with no lock held.
    #[cfg(target_arch = "mips64")]
    mmu::code_written_on_others();
    let give_back_pages = |pages: &[ReadyPage]| {
        let own: Vec<PhysAddr> = pages.iter().filter(|page| page.own).map(|page| page.frame).collect();
        mm::with_frames(|frames| own.iter().for_each(|&frame| frames.free(frame)));
        process.account.uncharge(own.len() as u64);
    };
    // 4. Mapped, and recorded: with the locks held, so no thread sees
    // half of it, and the image count cannot pass the limit between
    // the check and the record.
    let mapped = {
        let _mappings = process.mappings.lock();
        let mut tables = process.tables();
        let mut images = process.images.lock();
        match tables.as_mut() {
            // Ending: its tables are gone.
            None => Err(Error::InvalidArgument),
            Some(_) if images.len() >= abi::image::IMAGES_MAX => Err(Error::TooManyHandles),
            Some(tables) => {
                let done = mm::with_frames(|frames| {
                    pages.iter().all(|page| {
                        let flags = page.flags | Flags::USER | if page.own { Flags::OWNED } else { Flags::NONE };
                        tables.map(VirtAddr::new(page.at), page.frame, PageSize::Size4K, flags, frames).is_ok()
                    })
                });
                if done {
                    images.push(Placed { bias, object: Some(Arc::clone(object)) });
                    Ok(())
                } else {
                    // Out of frames for page tables. Nothing ran in these
                    // pages: the range was never the process's to touch.
                    unmap_range(tables, start..start + (span.end - span.start));
                    Err(Error::OutOfMemory)
                }
            }
        }
    };
    match mapped {
        Ok(()) => Ok(bias),
        Err(error) => {
            give_back_pages(&pages);
            give_back_place();
            Err(error)
        }
    }
}

/// `map_image`'s step 3: every page of the placed late image `image`,
/// made. Its own frames are charged to the process first; on failure,
/// what was made is given back.
fn ready_pages(process: &Process, image: &elf::Image, object: &Arc<MemoryObject>) -> Result<Vec<ReadyPage>, Error> {
    let mut ready: Vec<ReadyPage> = Vec::new();
    let made = (|| {
        for segment in &image.segments {
            let mut flags = Flags::NONE;
            if segment.writable {
                flags |= Flags::WRITABLE;
            }
            if !segment.executable {
                flags |= mm::no_execute();
            }
            let first = segment.virtual_range.start & !(PAGE_SIZE - 1);
            for page in (first..segment.virtual_range.end).step_by(PAGE_SIZE as usize) {
                // RELRO (shlib-5): written here, never again.
                let flags = if image.read_only_after_relocation(page) { flags.without(Flags::WRITABLE) } else { flags };
                let (at, from, bytes) = match image.page(segment, page) {
                    // Code and constants, whole pages of the file: the
                    // sealed object's own frames (J29), which nobody can
                    // write.
                    elf::Page::File { page_offset, at, from, bytes } => {
                        match whole_page_of(object, page_offset).filter(|_| !segment.writable) {
                            Some(frame) => {
                                if !flags.contains(Flags::NO_EXECUTE) {
                                    mmu::code_written(phys_to_virt(frame).as_mut_ptr::<u8>(), PAGE_SIZE as usize);
                                }
                                ready.push(ReadyPage { at: page, frame, flags, own: false });
                                continue;
                            }
                            None => (at, from, bytes),
                        }
                    }
                    elf::Page::Copy { at, from, bytes } => (at, from, bytes),
                    elf::Page::Zero => (0, 0, 0),
                };
                if !process.account.charge(1) {
                    return Err(Error::OutOfMemory);
                }
                let Some(frame) = mm::with_frames(|frames| frames.allocate_for_program()) else {
                    process.account.uncharge(1);
                    return Err(Error::OutOfMemory);
                };
                let contents = phys_to_virt(frame).as_mut_ptr::<u8>();
                // SAFETY: a fresh frame, reached through the direct map,
                // and nothing else refers to it yet.
                let contents = unsafe {
                    contents.write_bytes(0, PAGE_SIZE as usize);
                    core::slice::from_raw_parts_mut(contents, PAGE_SIZE as usize)
                };
                if bytes > 0 {
                    elf::Source::read(&**object, from, &mut contents[at..at + bytes]);
                }
                // elf.rs checked each lies whole inside one page of a
                // writable segment of this image.
                for fix in image.relocations_in(page) {
                    let at = (fix.address - page) as usize;
                    image.byte_order.put(image.class, &mut contents[at..], fix.value);
                }
                if !flags.contains(Flags::NO_EXECUTE) {
                    mmu::code_written(contents.as_mut_ptr(), PAGE_SIZE as usize);
                }
                ready.push(ReadyPage { at: page, frame, flags, own: true });
            }
        }
        Ok(())
    })();
    match made {
        Ok(()) => Ok(ready),
        Err(error) => {
            let own: Vec<PhysAddr> = ready.iter().filter(|page| page.own).map(|page| page.frame).collect();
            mm::with_frames(|frames| own.iter().for_each(|&frame| frames.free(frame)));
            process.account.uncharge(own.len() as u64);
            Err(error)
        }
    }
}

/// Where position-independent programs go (K25): below the mapping area
/// and far from a fixed program's 4 MiB - 1 TiB from 4 GiB on the PC,
/// 32 GiB on RISC-V (k169-sv39-1). Per address width, from abi (K175,
/// k175-4): on 32 bits 4 MiB to just under 1 GiB.
const PROGRAM_AREA: core::ops::Range<u64> = abi::PROGRAM_AREA;

/// ASLR (K25), on unless the kernel's command line says "aslr=off":
/// then each program is where it was linked, and its stack and memory
/// where they always were - the same addresses every run, to debug by.
static ASLR: AtomicBool = AtomicBool::new(true);

pub fn set_aslr(on: bool) {
    ASLR.store(on, Ordering::Relaxed);
}

pub fn aslr() -> bool {
    ASLR.load(Ordering::Relaxed)
}

/// Where a movable program's first page goes: a random multiple of its
/// alignment in PROGRAM_AREA - 2^28 places for one of 4 KiB pages - or,
/// with ASLR off, where it was linked (if that is in user space).
fn program_base(image: &elf::Image) -> u64 {
    let span = image.span();
    if !aslr() {
        return if span.start >= elf::LOWEST_ADDRESS { span.start } else { PROGRAM_AREA.start };
    }
    // At most elf::MEMORY_MAX, so there is room on 64 bits. The 32-bit
    // area is smaller than that (K175): a program bigger than it goes at
    // its start, and `place` refuses it there, past the area's end.
    let size = (span.end - span.start).next_multiple_of(image.align);
    let places = (PROGRAM_AREA.end - PROGRAM_AREA.start).saturating_sub(size) / image.align + 1;
    PROGRAM_AREA.start + crate::random::number() % places * image.align
}

/// Where a new process's stack ends, and its mapping area searched
/// from a random base (K25). Page-aligned, as libc's `_start` relies on
/// when it works out the top from its own frame.
fn randomized_layout() -> (u64, Regions<Mapping>) {
    const STACK_PAGES: u64 = abi::stack::SHIFT_MAX / PAGE_SIZE; // 64 MiB, whatever the page size (K205)
    let quarter = (MAPPING_AREA.end - MAPPING_AREA.start) / 4 / PAGE_SIZE;
    let (a, b) = (crate::random::number(), crate::random::number());
    let stack_top = USER_STACK_TOP - (a % STACK_PAGES) * PAGE_SIZE;
    let mut mappings = Regions::new(MAPPING_AREA);
    if !aslr() {
        return (USER_STACK_TOP, mappings);
    }
    mappings.set_base(MAPPING_AREA.start + (b % quarter) * PAGE_SIZE);
    (stack_top, mappings)
}

impl Loaded {
    /// The group its threads share (K100, sched-18): set before it
    /// starts - its threads take their group when each is made, and a
    /// group's place among groups is fixed when it is made. A process
    /// started by a process goes in the group it was handed, or beside
    /// its starter; one the kernel starts stays at the top.
    pub fn set_sched_group(&self, group: Arc<kernel64::sched::Group>) {
        // The two locks one after the other, never one inside the other:
        // create_thread takes the group's inside the threads' list's.
        assert!(self.process.threads.lock().is_empty(), "a process's group set after its first thread");
        *self.process.sched_group.lock() = group;
    }
}

/// Starts a loaded program on a new thread, with `handles` as its startup
/// handles: numbered 1..=n in this order, n passed to `_start` in RDI,
/// and `argument` in RSI.
pub fn start(loaded: &Loaded, handles: Vec<(Object, Rights)>, argument: u64) -> ThreadId {
    let process = &loaded.process;
    give_log_right(process, argument);
    let count = handles.len() as u64;
    // The system log names the program on its lines (K136).
    crate::logtap::started(process.pid, &process.name);
    {
        let mut table = process.handles.lock();
        for (n, (object, rights)) in handles.into_iter().enumerate() {
            let handle = table.insert(object, rights).expect("a fresh table has room");
            debug_assert_eq!(handle, n as u64 + 1, "startup handles are 1..=n");
        }
    }
    let entry = loaded.entry;
    // The stack pointer as `_start` expects to find it, which is the
    // calling convention's business and so each CPU's own.
    let stack = process.stack.end - syscall::ENTRY_STACK_GAP;
    // The list stays locked until the thread is in it: a thread that
    // ended before it was listed would find no thread of its process,
    // and take itself for the last.
    let mut list = process.threads.lock();
    let thread = threads::spawn_in(Some(Arc::clone(process)), "user", move || {
        // Started stopped (abi::SPAWN_STOPPED): it waits here for its
        // debugger, who may move where it starts.
        let (entry, stack, count, argument, step) = crate::debug::entry(entry, stack, count, argument);
        // SAFETY: this thread runs in `process`'s address space (the
        // switch loaded its CR3 and kernel stack), which maps both -
        // or, moved by a debugger, the program faults in user mode, and
        // is killed for it, as for any fault.
        unsafe { syscall::enter_user(entry, stack, count, argument, step) }
    });
    list.push(thread);
    thread
}

/// THREAD_CREATE: another thread in the current process, starting at
/// `entry` with its stack pointer at `stack` (less what the calling
/// convention puts there for a function just called, as for `_start`),
/// `argument` as its first argument, and thread pointer `pointer`.
pub fn create_thread(entry: u64, stack: u64, argument: u64, pointer: u64) -> Result<u64, Error> {
    if entry >= abi::USER_END || stack >= abi::USER_END || pointer >= abi::USER_END {
        return Err(Error::BadAddress);
    }
    if !stack.is_multiple_of(16) || stack < syscall::ENTRY_STACK_GAP {
        return Err(Error::InvalidArgument);
    }
    let process = current().ok_or(Error::InvalidArgument)?;
    let mut list = process.threads.lock();
    if process.must_stop() {
        return Err(Error::Interrupted); // ending, or exec'ing: no new threads
    }
    if list.len() >= abi::THREADS_MAX {
        return Err(Error::OutOfMemory);
    }
    let stack = stack - syscall::ENTRY_STACK_GAP;
    let thread = threads::try_spawn_in(Some(Arc::clone(&process)), "user", pointer, move || {
        // SAFETY: the address space is the process's own (the switch
        // loaded it). Whether `entry` and `stack` are mapped is the
        // program's business: if not, the new thread faults in user
        // mode, and the process is killed for it, as for any fault.
        unsafe { syscall::enter_user(entry, stack, argument, 0, false) }
    })
    .ok_or(Error::OutOfMemory)?;
    list.push(thread);
    Ok(thread)
}

/// THREAD_EXIT: ends the current thread - after setting the u32 at
/// `clear` to 0 and waking whoever waits there, if `clear` is not 0 -
/// and the process with it if it was the last.
pub fn exit_thread(clear: u64) -> ! {
    let Some(process) = current() else { threads::exit() };
    // Its robust mutexes first (K211), as Linux does: the memory is
    // there, and a lock it holds is no less held for `clear`.
    crate::futex::release_robust();
    if clear != 0 && write_user_word(clear, 0).is_ok() {
        crate::futex::wake(process.pid, clear, u64::MAX);
    }
    let me = threads::current();
    let last = {
        let mut list = process.threads.lock();
        list.retain(|&thread| thread != me);
        list.is_empty()
    };
    // An interrupt asked for it and never taken goes with it (J59).
    process.take_interrupt(me);
    drop(process);
    if last {
        end_current(0, format_args!("exited with code 0, as its last thread ended"));
    }
    threads::exit()
}

// ---- exec (J57) -------------------------------------------------------

/// A process's next self, prepared by PROCESS_PREPARE and waiting for
/// PROCESS_EXEC (J57): everything the exec needs, allocated now, so that
/// the exec, past its point of no return, cannot fail - the record, its
/// tables and pages, its handle table and startup handles, its place in
/// the process list, and its main thread, made and parked at a gate.
/// Only the process it was prepared for may exec it (`is_for`): tied to
/// that process's record itself, not to its pid. Dropped without an
/// exec - its handle closed, or its process gone - the thread leaves at
/// the gate, and the record goes with it, its pages given back.
pub struct Prepared {
    requester: Weak<Process>,
    process: Arc<Process>,
    thread: ThreadId,
    gate: Arc<Gate>,
    /// The memory limit after the exec (condition 3, "the one rule"): the
    /// smaller of the program file maker's and the requester's at the
    /// time - which holds any limit put on it from outside - in pages.
    pub limit: u64,
}

/// Where a prepared main thread waits (J57).
pub struct Gate {
    state: core::sync::atomic::AtomicU8,
    queue: threads::WaitQueue,
    /// The old program's signal mask and ignored signals, set by the
    /// exec before it opens the gate, for the new program's stack.
    blocked: AtomicU64,
    ignored: AtomicU64,
}

const GATE_SHUT: u8 = 0;
const GATE_OPEN: u8 = 1;
const GATE_ABANDONED: u8 = 2;

impl Gate {
    fn new() -> Gate {
        Gate {
            state: core::sync::atomic::AtomicU8::new(GATE_SHUT),
            queue: threads::WaitQueue::new(),
            blocked: AtomicU64::new(0),
            ignored: AtomicU64::new(0),
        }
    }

    /// Opens it (exec) or abandons it (no exec), once: the first says.
    fn leave(&self, how: u8) -> bool {
        let first = self.state.compare_exchange(GATE_SHUT, how, Ordering::AcqRel, Ordering::Acquire).is_ok();
        self.queue.wake_all();
        first
    }

    /// Waits until it is opened (true) or abandoned (false). A wait cut
    /// short waits again: nothing can be sent to a thread of a process
    /// that is not running yet.
    fn pass(&self) -> bool {
        loop {
            match self.state.load(Ordering::Acquire) {
                GATE_SHUT => {
                    let _ = self.queue.wait_while(|| self.state.load(Ordering::Acquire) == GATE_SHUT);
                }
                state => return state == GATE_OPEN,
            }
        }
    }
}

impl Prepared {
    /// Whether `process` is the one this was prepared for: the same
    /// record, alive.
    pub fn is_for(&self, process: &Arc<Process>) -> bool {
        core::ptr::eq(self.requester.as_ptr(), Arc::as_ptr(process))
    }

    /// The record that takes the process's place.
    pub fn process(&self) -> &Arc<Process> {
        &self.process
    }
}

impl Drop for Prepared {
    fn drop(&mut self) {
        // Not exec'd: its thread leaves at the gate. (After an exec the
        // gate is open, and this does nothing.)
        if self.gate.leave(GATE_ABANDONED) {
            kprintln!("[process] {} {:?}: a prepared exec was given up", self.process.pid, self.process.name);
        }
    }
}

/// The kernel's log (K111) for `process`, about to be started or
/// prepared: one the kernel starts may write it; one a process starts
/// (the caller, init mostly), if that one may and passed it on with
/// `argument`'s flags.
fn give_log_right(process: &Process, argument: u64) {
    let may_log = match current() {
        None => true,
        Some(starter) => starter.may_log() && argument & abi::startup::LOG != 0,
    };
    process.may_log.store(may_log, Ordering::Relaxed);
}

/// PROCESS_PREPARE's kernel half (J57): `loaded` (`load_limited_as`,
/// `load_sealed_as`) made ready to take `requester`'s place - its startup
/// handles in its table, and its main thread made and parked at a gate.
/// Nothing runs until the exec opens the gate.
pub fn prepare(loaded: Loaded, requester: &Arc<Process>, handles: Vec<(Object, Rights)>, argument: u64, limit: u64) -> Prepared {
    // An exec's next self stays in its asker's group family (K100).
    loaded.set_sched_group(requester.sched_group().sibling());
    let process = loaded.process;
    debug_assert_eq!(process.link.life.get(), kernel64::exec::PREPARED);
    // As any program started (the exec then keeps it only if the old
    // program had it too). Without this every exec'd program lost the
    // right, and what it printed was on the screen but not in the log.
    give_log_right(&process, argument);
    let count = handles.len() as u64;
    {
        let mut table = process.handles.lock();
        for (n, (object, rights)) in handles.into_iter().enumerate() {
            let handle = table.insert(object, rights).expect("a fresh table has room");
            debug_assert_eq!(handle, n as u64 + 1, "startup handles are 1..=n");
        }
    }
    let entry = loaded.entry;
    // The old program's two words (abi::startup::EXEC) at the top of the
    // stack, the stack pointer below them as for any program.
    let words = process.stack.end - abi::startup::EXEC_WORDS;
    let stack = words - syscall::ENTRY_STACK_GAP;
    let argument = argument | abi::startup::EXEC;
    let gate = Arc::new(Gate::new());
    let parked = Arc::clone(&gate);
    // The thread is the new record's for its whole life (Track A's
    // sched-16 reads a thread's process at every switch): the exec starts
    // it, it never moves the caller's.
    let mut list = process.threads.lock();
    let thread = threads::spawn_in(Some(Arc::clone(&process)), "user", move || {
        if parked.pass() {
            // A kill the exec carried over (Track A's review): taken
            // before the program's first instruction.
            stop_if_killed();
            let mut bytes = [0u8; 16];
            bytes[..8].copy_from_slice(&parked.blocked.load(Ordering::Acquire).to_ne_bytes());
            bytes[8..].copy_from_slice(&parked.ignored.load(Ordering::Acquire).to_ne_bytes());
            drop(parked);
            // Into its own stack (this thread runs in the new address
            // space); a page refused - the limit - ends it, as a program
            // that cannot get its first stack page.
            if copy_to_user(words, &bytes).is_err() {
                kill_current("no memory for its stack, after an exec");
            }
            // SAFETY: as in `start`: this thread runs in its process's
            // address space, which maps both. Not stepping: an exec's new
            // self starts with no debugger (the old one's was let go,
            // `detach_for_exec`), so never stopped or stepped at its entry.
            unsafe { syscall::enter_user(entry, stack, count, argument, false) }
        }
        // Given up: out of its record's list, and gone - not an end of
        // a process, which this never was.
        drop(parked);
        if let Some(process) = current() {
            let me = threads::current();
            process.threads.lock().retain(|&thread| thread != me);
        }
        threads::exit()
    });
    list.push(thread);
    drop(list);
    Prepared { requester: Arc::downgrade(requester), process, thread, gate, limit }
}

/// PROCESS_EXEC's kernel half (J57): the calling thread's process
/// becomes `prepared`'s record, keeping its pid. Returns only if the
/// exec cannot begin (the process ending, or exec'ing already): the
/// Prepared is then dropped - given up.
///
/// In order:
/// 1. The process as it is now must be the one the Prepared was made
///    for (Track A: its `now()`, compared by pointer), and the state
///    word Running: Execing by one compare-and-swap - an end begun
///    first wins, and this backs off.
/// 2. Its debugger detached ("replaced by exec"), its other threads
///    stopped and waited for until each is reaped, off every CPU.
/// 3. The point of no return. The old record's handles closed; what
///    carries over handed to the new one (CPU time, priority, affinity,
///    ceiling, the count in its starter's account, the log right, the
///    ignored signals); the account's limit lowered to the smaller one
///    (condition 3).
/// 4. The new record Running, then the swap (`exec::replace`). Its carry
///    moves a kill (flag and code) and the pending signals - decided
///    again by the new program's handlers, which are none: each does its
///    default (Track A) - and, on the first carry, the list of whom to
///    tell of the end, under its lock, before the forward is set.
/// 5. The gate opened, with the mask and the ignored signals for the new
///    program's stack; this thread leaves, quietly. When it is reaped,
///    the old record's tables and tag go (`thread_reaped`).
pub fn exec(prepared: Arc<Prepared>, blocked: u64, kept: u64) -> Error {
    let Some(old) = current() else { return Error::InvalidArgument };
    // 1.
    if !prepared.is_for(&old.now()) || !Arc::ptr_eq(&old.now(), &old) {
        return Error::AccessDenied;
    }
    if old.link.life.begin_exec().is_err() {
        // Ending, or another exec: this one is given up (Track A: the
        // check at prepare may have gone stale).
        return Error::Interrupted;
    }
    let new = Arc::clone(prepared.process());
    // 2.
    detach_for_exec(&old);
    threads::set_execing();
    old.exec_stopping.store(true, Ordering::Release);
    let me = threads::current();
    let others: Vec<ThreadId> = old.threads.lock().iter().copied().filter(|&t| t != me).collect();
    for &thread in &others {
        threads::wake(thread);
    }
    for thread in others {
        threads::join(thread);
    }
    // 3. Nothing fails from here on. The robust mutexes this thread
    // holds are let go first (K211), as at its end.
    crate::futex::release_robust();
    old.close_all_handles();
    let cpu = old.cpu_ns();
    old.cpu_handed.store(cpu, Ordering::Release);
    new.counts.cpu_ns.store(cpu, Ordering::Relaxed);
    // The process's, and its new main thread's, made at prepare with
    // the new record's own (threads take theirs when made).
    new.set_sched_ceiling(old.sched_ceiling());
    new.set_sched_priority(old.sched_priority());
    new.set_sched_affinity(old.sched_affinity());
    threads::set_priority(prepared.thread, old.sched_priority());
    threads::set_affinity(prepared.thread, old.sched_affinity());
    // POSIX's exec keeps the policy (k45-k253-1): SCHED_FIFO too.
    new.set_sched_fifo(old.sched_fifo());
    threads::set_fifo(prepared.thread, old.sched_fifo());
    // Still the same job at the same terminal (K45's SIGTTOU): its word
    // is its group's, and the new record's group is beside the old one,
    // inside the same job (`prepare`'s sibling). And a shell that execs
    // still has the jobs it set: they are orphaned at the new program's
    // end, not at this swap (k45-2).
    let jobs = core::mem::take(&mut *old.terminal_groups.lock());
    new.terminal_groups.lock().extend(jobs);
    *new.started_by.lock() = old.started_by.lock().take();
    // Never more than the old program had (the log right, K-may-log).
    new.may_log.store(new.may_log() && old.may_log(), Ordering::Relaxed);
    let ignored = old.signals_ignored.load(Ordering::Acquire);
    new.signals_ignored.store(ignored, Ordering::Release);
    // The old mask, held by the kernel from the swap (the coordinator's
    // rule 1: no window before the new program's library starts): those
    // signals stay pending - the carried ones and any sent meanwhile -
    // until the program says where its signals go. Never SIGKILL.
    // Never SIGKILL or SIGSTOP (K45), which nothing blocks.
    new.signals_held.store(blocked & !abi::signal::UNBLOCKABLE, Ordering::Release);
    // Still a system process (K45): an exec does not make a service
    // stoppable.
    new.system.store(old.system.load(Ordering::Acquire), Ordering::Release);
    old.account.lower_limit(prepared.limit);
    // 4.
    new.link.life.run();
    let mut list_moved = false;
    kernel64::exec::replace(&old, &new, |old, new| {
        let list_moved_now = !list_moved;
        if !list_moved {
            // Under the old list's lock, before the forward: a watcher
            // finding it gone waits for the forward (`exec::register`).
            let moved = old.notify.lock().take().unwrap_or_default();
            if let Some(list) = new.notify.lock().as_mut() {
                list.extend(moved);
            }
            list_moved = true;
        }
        if old.kill_requested() {
            if !new.kill_requested() {
                new.kill_code.store(old.kill_code.load(Ordering::Acquire), Ordering::Release);
            }
            new.kill_requested.store(true, Ordering::Release);
        }
        // The pending signals and their infos, together (sigqueue-1):
        // each real-time send carried as its own.
        let (mut pending, mut infos) = {
            let mut infos = old.signal_infos.lock();
            (old.signals_pending.swap(0, Ordering::AcqRel), core::mem::take(&mut *infos))
        };
        if list_moved_now {
            // The signals the program's library kept pending itself
            // (blocked when they came): POSIX keeps them across the exec,
            // decided here like the kernel's own. Their infos stayed with
            // the library: the kernel's stands in.
            pending |= kept & !abi::signal::UNBLOCKABLE;
        }
        while pending != 0 {
            let signal = u64::from(pending.trailing_zeros());
            pending &= pending - 1;
            loop {
                let (info, more) = infos.take(signal);
                // Full only if sends to the new record filled it
                // meanwhile: then this one is dropped, as a send would be.
                let _ = decide_signal(new, info);
                if !more {
                    break;
                }
            }
        }
    });
    crate::logtap::started(new.pid, &new.name);
    kprintln!("[process] {} {:?}: replaced by an exec of {:?}", old.pid, old.name, new.name);
    // 5.
    prepared.gate.blocked.store(blocked, Ordering::Release);
    prepared.gate.ignored.store(ignored, Ordering::Release);
    prepared.gate.leave(GATE_OPEN);
    drop(prepared);
    old.threads.lock().retain(|&thread| thread != me);
    drop(new);
    drop(old);
    threads::exit()
}

/// The debugger of a process that exec's lets go (Track A, item 8: the
/// user's decision stands - detached, told "replaced by exec"). Its
/// stopped threads go on, to be stopped by the exec; its steps and
/// hardware slots go too (Track D's `debug::detach`, which took the
/// place of j57-4's `detach_all` at the merge, debug-kernel-2-j57).
fn detach_for_exec(process: &Process) {
    if crate::debug::detach(process) {
        kprintln!("[debug] {} {:?} detached: replaced by exec", process.pid, process.name);
    }
}

/// A thread of `process` reaped (threads.rs): off every CPU, its stack
/// freed. The last of a record an exec replaced tears the record down to
/// a stub (J57, Track A's items 4 and 7): its tables and its pages, its
/// tag, its mappings - what is left is the forward and the few words a
/// waiter reads. The CPU time it used after the hand-over goes to the
/// process as it is now.
///
/// The last of a process that has ended does the same (memory-manager-1):
/// its memory goes with its last thread, not with the last handle to it.
/// Until then it went in `Drop`, and whoever held a handle - a shell, its
/// background job's - held all the memory of a program that was gone.
/// With none left for the shell itself, neither could go on.
pub fn thread_reaped(process: Arc<Process>) {
    let left = process.alive.fetch_sub(1, Ordering::AcqRel) - 1;
    let replaced = process.replaced();
    if left != 0 || !(replaced || process.link.life.get() == kernel64::exec::ENDED) {
        return;
    }
    if replaced {
        let late = process.cpu_ns().saturating_sub(process.cpu_handed.load(Ordering::Acquire));
        if late > 0 {
            process.now().add_cpu(late);
        }
    }
    if let Some(tables) = process.tables.lock().take() {
        mm::with_frames(|frames| tables.destroy(frames));
        process.account.uncharge(process.own_pages.swap(0, Ordering::AcqRel));
    }
    process.space.release();
    let mappings = core::mem::replace(&mut *process.mappings.lock(), Regions::new(MAPPING_AREA));
    drop(mappings); // outside the lock: dropping objects takes theirs
    // And its images (shlib-8's program and libraries; spawn-shlib.md D,
    // as J57-4's journal asks): a stub keeps none of their objects.
    let images = core::mem::take(&mut *process.images.lock());
    drop(images);
    // Its file's paged object (J29 part 2) too: the tables that mapped
    // its pages are gone.
    let files = core::mem::take(&mut *process.file_pages.objects.lock());
    drop(files);
    drop(process.ports.lock().take());
}

/// A signal decided by `target`'s own handlers (one record, no forward
/// followed): pending if caught, an end if it ends a program by default,
/// nothing if ignored. QueueFull for a real-time signal with a code
/// below 0 and abi::signal::QUEUE_MAX waiting already (sigqueue-1): not
/// sent. A kill's or the kernel's is never refused (sigqueue::Queue::put).
fn decide_signal(target: &Process, info: abi::signal::Info) -> Result<(), Error> {
    use abi::signal::{bit, exit_code, SIGCONT, STOPPED_BY_DEFAULT};
    let signal = u64::from(info.signal);
    let bit = bit(signal);
    if target.link.life.get() == kernel64::exec::ENDED {
        return Ok(());
    }
    // K45: SIGCONT continues a stopped process whatever its handlers say
    // (caught or ignored, it still continues), and drops the stop
    // signals waiting; a stop signal drops a SIGCONT waiting. POSIX.
    if signal == SIGCONT {
        target.drop_pending(STOPPED_BY_DEFAULT);
        continue_job(target);
    } else if STOPPED_BY_DEFAULT & bit != 0 {
        target.drop_pending(abi::signal::bit(SIGCONT));
    }
    let caught = target.signals_caught.load(Ordering::Acquire);
    let ignored = target.signals_ignored.load(Ordering::Acquire);
    let held = target.held_now();
    let (by_default, stopping) = target.signal_defaults();
    match kernel64::exec::decide(bit, caught, ignored, held, by_default, stopping) {
        kernel64::exec::Decision::Pending => {
            // The info kept and the bit set in one hold of the lock: a
            // thread taking it finds both (`take_signal`).
            {
                let mut infos = target.signal_infos.lock();
                if infos.put(info) == kernel64::sigqueue::Put::Full {
                    return Err(Error::QueueFull);
                }
                target.signals_pending.fetch_or(bit, Ordering::AcqRel);
            }
            // Pending first, then the wake-up: a thread woken looks for
            // it (threads.rs, rule 2), and one that was not waiting finds
            // it on its way back to user mode.
            for &thread in target.threads.lock().iter() {
                threads::wake(thread);
            }
        }
        kernel64::exec::Decision::End => {
            // As `kill_with` does for one record: the first code stays.
            if !target.kill_requested() {
                target.kill_code.store(exit_code(signal), Ordering::Release);
            }
            stop_other_threads(target);
        }
        kernel64::exec::Decision::Stop => stop_job(target, signal),
        kernel64::exec::Decision::Nothing => {}
    }
    Ok(())
}

impl Process {
    /// The signals the kernel keeps pending now rather than deliver: an
    /// exec's hold (J57) and the library's real-time mask (SIGNAL_HOLD).
    fn held_now(&self) -> u64 {
        self.signals_held.load(Ordering::Acquire) | self.signals_blocked.load(Ordering::Acquire)
    }

    /// Drops the signals of `mask` pending, with their infos.
    fn drop_pending(&self, mask: u64) {
        let mut infos = self.signal_infos.lock();
        let mut dropped = self.signals_pending.fetch_and(!mask, Ordering::AcqRel) & mask;
        while dropped != 0 {
            infos.forget(u64::from(dropped.trailing_zeros()));
            dropped &= dropped - 1;
        }
    }

    /// Takes one send of `signal`, pending: its info, and its bit
    /// cleared unless more of its sends wait. Under the infos' lock,
    /// which the caller holds.
    fn take_pending(&self, infos: &mut kernel64::sigqueue::Queue, signal: u64) -> abi::signal::Info {
        let (info, more) = infos.take(signal);
        if !more {
            self.signals_pending.fetch_and(!abi::signal::bit(signal), Ordering::AcqRel);
        }
        info
    }
}

/// The flags of the leaf that maps `address` in the running process's
/// tables now, if one does: for a fault on a page that is mapped
/// (RISC-V's spurious faults, rv-fill-fence-1).
#[cfg_attr(not(any(target_arch = "riscv64", target_arch = "riscv32")), allow(dead_code))]
pub fn user_leaf(address: u64) -> Option<Flags> {
    let process = current()?;
    let tables = process.tables();
    tables.as_ref()?.translate(VirtAddr::new(address)).map(|translation| translation.flags)
}

/// The process the running thread belongs to.
pub fn current() -> Option<Arc<Process>> {
    threads::current_process()
}

/// Ends the current process: records `code`, ends its other threads,
/// closes its handles, tells whoever waits for it, and ends this thread.
///
/// Only the first thread here does all that: two threads may exit, or
/// fault, at the same moment, and the process has one exit code - the
/// first. The others, and every thread the end reaches later (through
/// `stop_if_killed`), only end themselves.
fn end_current(code: i64, how: core::fmt::Arguments) -> ! {
    if let Some(process) = current() {
        // Its robust mutexes (K211) - killed, faulted or exited, every
        // thread ends here or in exit_thread, in its own address space,
        // which is torn down only when its last thread is gone.
        crate::futex::release_robust();
        let me = threads::current();
        process.threads.lock().retain(|&thread| thread != me);
        // An interrupt asked for it and never taken goes with it (J59).
        process.take_interrupt(me);
        // One word decides (J57): an exit, a kill and an exec each try to
        // move it on from Running, and one wins. An end that meets an
        // exec moving the process becomes a kill of it, which the exec
        // carries to the record that replaces this one (or, if the exec
        // backs off, ends this one); this thread ends itself either way.
        let begin = process.link.life.begin_end();
        if begin == kernel64::exec::Begin::Execing {
            kill_with(&process, code);
        }
        if begin == kernel64::exec::Begin::Won {
            kprintln!("[process] {} {:?} {how}", process.pid, process.name);
            if process.pid == ESSENTIAL.load(Ordering::Acquire) {
                stop_the_system(&process.name, how);
            }
            stop_other_threads(&process);
            // The console, if this was the log service holding it (K280):
            // the serial line's again before anything else is said.
            crate::console::holder_ended(process.pid);
            process.close_all_handles();
            // No longer counted against whoever started it (K103).
            drop(process.started_by.lock().take());
            // The end is told in one order (kernel64::ends, wake-lost-1):
            // the exit code published, then the watchers' signals sent
            // (SIGCHLD to a parent), then the end marked told; whoever
            // reads the code (`exit_code`) waits for the mark. So a
            // parent's waitid never returns before its SIGCHLD is pending
            // (journal entry 105, which sent the signals first for that),
            // and a SIGCHLD handler's waitpid(WNOHANG) always finds the
            // code (TheJat-WSL's mailbox 38: with the signals first, a
            // handler on another CPU looked in between, got 0, and its
            // child was never reaped). Interrupts are off for the three
            // steps, and nothing in them waits: the readers spinning on
            // the mark wait only for this CPU, running.
            //
            // The list is taken under its lock with the code published in
            // the same hold: a watcher that finds it gone (`notify_on_end`)
            // and signals itself at once then also finds the code. The
            // watchers are dropped after: the last reference to one would
            // free its tables, which is not for interrupts off.
            let were_enabled = crate::arch::disable_interrupts();
            let watchers = kernel64::ends::end(
                || {
                    let mut list = process.notify.lock();
                    process.exit_code.store(code, Ordering::Release);
                    process.link.life.ended();
                    let notify = list.take().unwrap_or_default();
                    drop(list);
                    notify
                        .into_iter()
                        .filter_map(|(watcher, signal, id)| watcher.upgrade().map(|w| (w, signal, id)))
                        .collect::<Vec<(Arc<Process>, u64, u64)>>()
                },
                |watchers| {
                    // Each with the child's news (sigqueue-1): its pid,
                    // CLD_EXITED or CLD_KILLED, and its status.
                    for (watcher, signal, id) in watchers {
                        let _ = send_signal(watcher, abi::signal::Info::child_ended(*signal, news_id(*id, process.pid), code));
                    }
                },
                &process.told,
            );
            crate::arch::restore_interrupts(were_enabled);
            drop(watchers);
            // Then the wake-up: a waker changes what the condition reads
            // first.
            EXITS.wake_all();
            // Its jobs, if it was a shell (K45, k45-2): orphaned.
            orphan_jobs(&process);
        }
    }
    threads::exit()
}

/// The process has ended: its other threads end too, each the next time
/// it heads for user mode - a waiting one woken to get there (see
/// `kill`).
fn stop_other_threads(process: &Process) {
    process.kill_requested.store(true, Ordering::Release);
    for &thread in process.threads.lock().iter() {
        threads::wake(thread); // if it is blocked or sleeping; else nothing
    }
}

/// The process the system cannot go on without: keeper, which starts
/// init and starts it again (K147). 0 until set.
static ESSENTIAL: AtomicU64 = AtomicU64::new(0);

/// Marks `process` as the one whose end is the system's end.
pub fn set_essential(process: &Process) {
    ESSENTIAL.store(process.pid, Ordering::Release);
}

/// init has ended, and the system ends with it - here, in one place,
/// with the reason.
///
/// Left alone, it would end anyway, and worse: init holds one end of
/// every channel between the services, so as its handles close each
/// service sees its peers vanish and exits in turn, every one of them
/// correctly - a system that switches itself off in good order and
/// leaves a frozen screen and a log of ordinary exits. Nothing can be
/// restarted, because the thing that restarts is what ended. So the
/// kernel stops while the reason is still the last thing said.
fn stop_the_system(name: &str, how: core::fmt::Arguments) -> ! {
    crate::arch::stop_other_cpus();
    // SAFETY: halting right after; whoever held the console never resumes.
    unsafe { crate::console::break_lock() };
    kprintln!();
    kprintln!("*** THE SYSTEM HAS STOPPED: {name} {how}");
    kprintln!("    {name} is what starts the rest, and starts them again when they fail.");
    kprintln!("    Without it nothing can be started again, so the kernel has");
    kprintln!("    stopped here rather than let the services fall one by one.");
    kprintln!("    Restart the machine.");
    crate::arch::halt_forever()
}

/// Ends the current process with `code`.
pub fn exit_current(code: i64) -> ! {
    end_current(code, format_args!("exited with code {code}"))
}

/// The current process broke a rule and is about to be ended: its
/// crash report (K138, kernel64::crashreport) - `what` it did, its
/// `registers`, the top of its stack and its memory - into the system
/// log, for the log service to keep.
pub fn report_current(what: &str, registers: &[(&str, u64)], stack_pointer: u64) {
    let Some(process) = current() else { return };
    let mut memory: Vec<(core::ops::Range<u64>, &str, &str)> =
        kernel64::crashreport::segments(&process.headers).into_iter().map(|(range, allows)| (range, allows, "its program")).collect();
    memory.push((process.stack.clone(), "rw-", "stack"));
    for (range, mapping) in process.mappings.lock().iter() {
        memory.push(match mapping {
            Mapping::Object(_) => (range.clone(), "r??", "memory object"),
            Mapping::Reserved(_) => (range.clone(), "r??", "reserved memory"),
            Mapping::Leaving => (range.clone(), "---", "being unmapped"),
            Mapping::Image(_) => (range.clone(), "r??", "a library loaded later"),
        });
    }
    memory.sort_by_key(|(range, _, _)| range.start);
    // The top of the stack: up to 512 bytes, as far as the stack goes.
    let length = process.stack.end.saturating_sub(stack_pointer).min(512);
    let stack = if process.stack.contains(&stack_pointer) { copy_from_user(stack_pointer, length).unwrap_or_default() } else { Vec::new() };
    let report = kernel64::crashreport::Report { what, registers, stack_pointer, stack: &stack, memory: &memory };
    crate::logtap::report(process.pid, &kernel64::crashreport::format(&report));
}

/// Ends the current process for breaking the rules.
pub fn kill_current(reason: &str) -> ! {
    end_current(abi::KILLED, format_args!("killed: {reason}"))
}

/// Asks for `target` to be ended. It returns at once; the process ends
/// itself, soon.
///
/// A process cannot simply be taken apart from outside. Its thread may
/// be in the middle of a system call - holding a lock, halfway through
/// moving a handle - and a thread stopped there would leave the kernel's
/// own data half-changed. So a kill is a request: a flag, which the
/// thread checks at the two places where it is about to return to user
/// mode and so holds nothing of the kernel's - the end of a system
/// call, and the end of an interrupt that arrived in user mode
/// (`stop_if_killed`). There it ends as if it had called exit.
///
/// A thread that is waiting - for a message, an interrupt, a time -
/// would not get there, so the kill also wakes it: the wait returns
/// early (threads::wait_any), the call gives up, and the exit path
/// finds the flag.
///
/// How long it takes: a waiting thread ends the next time it runs; one
/// computing in user mode, at the next timer tick - 10 ms at most.
pub fn kill(target: &Arc<Process>) {
    kill_with(target, abi::STOPPED);
}

/// A process's lifeline (map-limit-1, K300; PROCESS_LIFELINE): it ends
/// the process when it is dropped - closed by its holder, closed with
/// the rest of its holder's handles when the holder ends (crashed,
/// killed, or exited), or buried with a message nobody read. A starter
/// holds it for a helper it does not trust, and the helper cannot
/// outlive the starter: a compromised renderer goes with the viewer
/// that started it.
///
/// A handle whose closing is the signal, not a parent the kernel
/// watches: nothing here knows who started whom (init starts nearly
/// everything), and whoever holds the lifeline decides. Made only by a
/// holder of KILL, who could end the process anyway.
pub struct Lifeline {
    process: Arc<Process>,
}

impl Lifeline {
    pub fn new(process: Arc<Process>) -> Lifeline {
        Lifeline { process }
    }
}

impl Drop for Lifeline {
    fn drop(&mut self) {
        // Dropped where a handle is: never under a handle table's or a
        // channel's lock (ipc::close, bury, close_all_handles), so the
        // kill's wake-ups and the log take what they need. An exec's
        // next self is ended as the process (`kill` follows it).
        // Not `exit_code`, which waits for an ending process's last step:
        // this may be that ending (a process holding its own lifeline).
        if kernel64::exec::end_seen(&self.process).is_none() {
            kprintln!("[process] {} {:?}: ended - its lifeline was let go (K300)", self.process.pid, self.process.name);
        }
        kill(&self.process);
    }
}

/// MEMORY_STOP's end (K86): as `kill`, for a program broken off for its
/// memory. False for the one the system cannot go on without.
pub fn kill_for_memory(target: &Arc<Process>) -> bool {
    if target.pid == ESSENTIAL.load(Ordering::Acquire) {
        return false;
    }
    let mib = (target.account.used() * PAGE_SIZE) >> 20;
    kprintln!("[process] {} {:?} killed: out of memory - the machine has none left, and it was chosen, with {mib} MiB", target.pid, target.name);
    kill_with(target, abi::KILLED);
    true
}

/// `kill`, ending the process with `code` - unless a kill is already
/// on its way, whose code stays.
fn kill_with(target: &Arc<Process>, code: i64) {
    // Delivered (J57, Track A's review): set on the record, then the
    // forward read again, and set again on the record an exec put in its
    // place meanwhile - an exec carries the kill over (`replace`'s carry),
    // but one set on the old record after the carry would be lost.
    kernel64::exec::deliver(target, |at| {
        if at.link.life.get() == kernel64::exec::ENDED {
            return; // already ended
        }
        if !at.kill_requested() {
            at.kill_code.store(code, Ordering::Release);
        }
        // The flag first (in `stop_other_threads`): a thread woken before
        // it was set would only go back to waiting.
        stop_other_threads(at);
    });
}

/// Ends the current process if a kill was asked for. Called only where
/// the thread is about to return to user mode.
pub fn stop_if_killed() {
    // Every system call's way out comes here, and nearly always neither
    // is asked: both looked at first through a borrow, not a clone of
    // the process's `Arc`, whose count all its threads' CPUs write
    // (k252-wake-2). Either flag set, the full look below, as before.
    let asked = threads::with_current_process(|process| {
        process.is_some_and(|process| process.exec_stopping.load(Ordering::Acquire) || process.kill_requested())
    });
    if !asked {
        return;
    }
    // An exec stopping the other threads (J57): this one leaves, quietly
    // - no end of the process, whose exec goes on. Out of its record's
    // list first, which the exec waits on; the reference dropped before
    // the thread ends, as below.
    let leaving = current().filter(|process| process.exec_stopping.load(Ordering::Acquire) && !threads::execing()).map(|process| {
        // A thread an exec stops ends: its robust mutexes let go (K211).
        crate::futex::release_robust();
        let me = threads::current();
        process.threads.lock().retain(|&thread| thread != me);
        process.take_interrupt(me);
    });
    if leaving.is_some() {
        threads::exit();
    }
    // The code only - not the process: end_current never returns, so a
    // reference held across it would never be dropped, and the process
    // never freed.
    let code = current().filter(|process| process.kill_requested()).map(|process| process.kill_code.load(Ordering::Acquire));
    if let Some(code) = code {
        match code {
            abi::STOPPED => end_current(code, format_args!("stopped: killed by request")),
            _ => {
                let signal = abi::signal::of_exit_code(code).unwrap_or(0);
                end_current(code, format_args!("ended by signal {signal} ({})", abi::signal::name(signal)))
            }
        }
    }
}

// ---- signals ---------------------------------------------------------
//
// What the kernel does with a signal depends on three things the
// process told it (signal_setup): caught ones wait in `signals_pending`
// for a thread to take on its way to user mode (signals.rs delivers
// it); ignored ones are dropped as they come; any other ends the
// process, as a kill does, with the signal's exit code. A
// program that never asked - every Rust program on the taaj crate -
// has nothing caught and nothing ignored: Ctrl+C ends it.

/// signal_setup: where caught signals go, and which are caught and
/// which ignored. SIGKILL is neither, whatever the masks say.
pub fn signal_setup(entry: u64, caught: u64, ignored: u64, on_stack: u64) -> Result<u64, Error> {
    if entry >= abi::USER_END {
        return Err(Error::InvalidArgument);
    }
    let process = current().ok_or(Error::InvalidArgument)?;
    // SIGKILL and SIGSTOP (K45), and bit 0, no signal.
    let never = abi::signal::UNBLOCKABLE;
    process.signal_entry.store(entry, Ordering::Release);
    process.signals_ignored.store(ignored & !never, Ordering::Release);
    process.signals_caught.store(if entry == 0 { 0 } else { caught & !never }, Ordering::Release);
    process.signals_on_stack.store(on_stack & !never, Ordering::Release);
    // Where signals go is said: the kernel's hold of an exec's mask ends
    // (J57). The program's library keeps the mask from here - what it
    // blocks it catches, and keeps until unblocked - so what was held
    // is delivered to it now.
    if entry != 0 {
        process.signals_held.store(0, Ordering::Release);
    }
    Ok(0)
}

/// Whether the current process wants `signal` delivered on the
/// thread's signal stack.
pub fn signal_on_stack(signal: u64) -> bool {
    current().is_some_and(|process| process.signals_on_stack.load(Ordering::Acquire) & abi::signal::bit(signal) != 0)
}

/// PROCESS_NOTIFY's work: `signal` to `watcher` when `target` ends - at
/// once, if it has.
pub fn notify_on_end(target: &Arc<Process>, watcher: &Arc<Process>, signal: u64, id: u64) {
    // Under the record's lock: end_current takes the list (leaving None)
    // under it too, so either it finds this entry, or this finds the list
    // gone. Gone, it may also have been moved by an exec (J57, Track A's
    // review): then the entry goes on the record the process is now
    // (`exec::register`), and only a process that has ended tells the
    // watcher at once.
    let entry = (Arc::downgrade(watcher), signal, id);
    let put = kernel64::exec::register(target, entry, |at: &Process, entry| match at.notify.lock().as_mut() {
        Some(list) => {
            list.push(entry);
            Ok(())
        }
        None => Err(entry),
    });
    if put.is_err() {
        // Ended: the code is published before the list is taken (the
        // end's one hold), on the record the end was - the newest.
        let at = kernel64::exec::now(target).unwrap_or_else(|| Arc::clone(target));
        let code = at.exit_code.load(Ordering::Acquire);
        let _ = send_signal(watcher, abi::signal::Info::child_ended(signal, news_id(id, at.pid), code));
    }
}

/// Whose news a watcher is told it is (sigqueue-1): the number it asked
/// for (PROCESS_NOTIFY's `id`) - libc numbers its children itself - or
/// the process's pid.
fn news_id(id: u64, pid: u64) -> u64 {
    if id != 0 {
        id
    } else {
        pid
    }
}

/// PROGRAM_HEADERS: as many of the program headers as fit in `length`
/// bytes at `buffer`; how many bytes they all take.
pub fn program_headers(buffer: u64, length: u64) -> Result<u64, Error> {
    let process = current().ok_or(Error::InvalidArgument)?;
    let n = (process.headers.len() as u64).min(length) as usize;
    // Whole headers only: 56 bytes each, or ELF32's 32 on i686 (K175).
    let n = n - n % elf::NATIVE_PROGRAM_HEADER;
    if n > 0 {
        copy_to_user(buffer, &process.headers[..n])?;
    }
    Ok(process.headers.len() as u64)
}

/// Sends `info`'s signal to `target` (see above for what that does),
/// with `info` for its handler. QueueFull: a real-time signal with a
/// code below 0, which the target has abi::signal::QUEUE_MAX of waiting
/// (sigqueue-1).
pub fn send_signal(target: &Arc<Process>, info: abi::signal::Info) -> Result<(), Error> {
    use abi::signal::{exit_code, SIGKILL};
    if u64::from(info.signal) == SIGKILL {
        kill_with(target, exit_code(SIGKILL));
        return Ok(());
    }
    // Decided by each record it reaches (J57, Track A's review): an exec
    // that replaced the target meanwhile has the new program's handlers,
    // and the signal is decided again there. The last record's answer
    // is the send's.
    let mut result = Ok(());
    kernel64::exec::deliver(target, |at| result = decide_signal(at, info));
    result
}

/// JOB_TERMINAL's CHECK (K45's SIGTTOU, k45-k253-1, k45-2) for `me`,
/// about to do `what` at its terminal: SIGTTOU sent as
/// `kernel64::job::terminal_check` says - by the words of the job groups
/// around it and what the signal would do to it now (its handlers, its
/// ignored set, its defaults, the kernel's hold) - to every process of
/// the job (`signal_group`, POSIX's process group: a pipeline's other
/// programs, and the programs they started), and the answer. Stopped by
/// it, `me` is held here, in the call, and asks again once continued. A
/// record an exec replaced meanwhile decides again (`send_signal`).
pub fn job_terminal_check(me: &Arc<Process>, what: u64) -> Result<u64, Error> {
    loop {
        if let Some(answer) = job_terminal_look(me, what)? {
            return Ok(answer);
        }
    }
}

/// One look of `job_terminal_check`: the answer, or None to look again -
/// the job SIGTTOU was sent to was orphaned meanwhile.
fn job_terminal_look(me: &Arc<Process>, what: u64) -> Result<Option<u64>, Error> {
    use abi::signal::{bit, Info, SIGTTOU};
    let caught = me.signals_caught.load(Ordering::Acquire);
    let ignored = me.signals_ignored.load(Ordering::Acquire);
    let held = me.held_now();
    let (by_default, stopping) = me.signal_defaults();
    let decision = kernel64::exec::decide(bit(SIGTTOU), caught, ignored, held, by_default, stopping);
    let group = me.sched_group();
    let levels = group.terminal_levels();
    let words: Vec<kernel64::job::Level> = levels.iter().map(|&(_, level)| level).collect();
    let (answer, to) = kernel64::job::terminal_check(&words, what, decision, held & bit(SIGTTOU) != 0).ok_or(Error::InvalidArgument)?;
    let Some(job) = to.and_then(|n| group.nth_out(levels[n].0)) else {
        return Ok(Some(answer));
    };
    signal_group(&job, Info::kernel(SIGTTOU));
    // Its shell may have ended between the look above and that send
    // (k45-2, jobcheck64-test's check 12): `orphan_jobs` marks the word,
    // then continues the job if a member is stopped - a SIGTTOU sent
    // after that stopped it again, for ever, with nobody left to continue
    // it. So the word is looked at again after the send: orphaned now,
    // the job is continued here and decided again (ORPHANED, or another
    // level). The fences (here and in `orphan_jobs`): each side's write -
    // the stop, the mark - before its look at the other's.
    core::sync::atomic::fence(Ordering::SeqCst);
    if job.terminal.level().is_some_and(|level| level.orphaned) {
        signal_group(&job, Info::kernel(abi::signal::SIGCONT));
        return Ok(None);
    }
    // Stopped by its own call: held here, before the call returns. The
    // way back from a system call (sysret, not an interrupt's) holds a
    // stopped process only at its next interrupt, so it went on and
    // asked again, and again - up to a tick, each ask another SIGTTOU to
    // the job (k45-2: 18 asks seen in one stop).
    while job_checkpoint() {}
    Ok(Some(answer))
}

/// JOB_TERMINAL's SET (k45-2): `group`'s word at its terminal, set by
/// `setter` - who is then the one whose end orphans it (`orphan_jobs`).
pub fn job_terminal_set(setter: &Process, group: &Arc<kernel64::sched::Group>, word: u64) {
    group.terminal.set(word, setter.pid);
    let mut mine = setter.terminal_groups.lock();
    // The list holds each job once, and none that is gone: a shell sets
    // its jobs' words again and again, and runs for long.
    mine.retain(|held| held.strong_count() > 0);
    if !mine.iter().any(|held| core::ptr::eq(held.as_ptr(), Arc::as_ptr(group))) {
        mine.push(Arc::downgrade(group));
    }
}

/// `info`'s signal to every process of `group` - those whose group is
/// it or inside it (k45-2: a job's programs, and the programs they
/// started) - as POSIX's killpg. The list is read once: a process
/// started into the group meanwhile is not sent it, as a fork after a
/// killpg is not. Each send as `send_signal` (an exec's newest record).
/// How many processes of the group had not ended (k45-tty-1's review:
/// libc keeps a group's handle while it has any) - each sent `info`, or
/// with signal 0 only counted (POSIX's kill with signal 0). An ended
/// process still referenced is neither counted nor sent anything.
pub fn signal_group(group: &kernel64::sched::Group, info: abi::signal::Info) -> u64 {
    signal_group_reaching(group, info, true)
}

/// JOB_TERMINAL's SIGNAL (a program's: the shell's keys, `fg` and `bg`,
/// libc's killpg): `signal_group`, but a group made apart inside `group`
/// (abi::job_terminal::APART, round2-fixes-1: a debuggee) is a process
/// group of its own and is not reached - except by SIGCONT and SIGKILL
/// (`Group::job_signal_reaches_apart`): what the kernel's job-wide
/// SIGTTOU stopped there must be continued by the job's `fg` and ended
/// by its `kill`. Counted the same way.
pub fn signal_job(group: &kernel64::sched::Group, info: abi::signal::Info) -> u64 {
    signal_group_reaching(group, info, kernel64::sched::Group::job_signal_reaches_apart(u64::from(info.signal)))
}

fn signal_group_reaching(group: &kernel64::sched::Group, info: abi::signal::Info, apart_too: bool) -> u64 {
    let mut running = 0;
    for process in all().iter().filter(|process| process.sched_group().reached_by(group, apart_too) && process.exit_code.load(Ordering::Acquire) == RUNNING) {
        running += 1;
        if info.signal != 0 {
            let _ = send_signal(process, info);
        }
    }
    running
}

/// The end of `process` (K45, k45-2): every job group whose word it set
/// - a shell's jobs - is orphaned: nobody is left to bring it in front
/// or continue it, so a write or a change of settings from behind fails
/// (`terminal_check`'s ORPHANED) instead of stopping for ever. And one
/// with a member stopped is sent SIGHUP, then SIGCONT, as POSIX does to
/// a process group orphaned with a stopped member: ended by default, or
/// continued to find its terminal refused. Not for a group another
/// process has set since (`job::Terminal::orphan`).
fn orphan_jobs(process: &Process) {
    use abi::signal::{Info, SIGCONT, SIGHUP};
    let jobs: Vec<Arc<kernel64::sched::Group>> = core::mem::take(&mut *process.terminal_groups.lock()).into_iter().filter_map(|job| job.upgrade()).collect();
    let jobs: Vec<Arc<kernel64::sched::Group>> = jobs.into_iter().filter(|job| job.terminal.orphan(process.pid)).collect();
    if jobs.is_empty() {
        return;
    }
    // The marks before the look at who is stopped: a CHECK that stopped
    // a member after this look sees the mark (`job_terminal_look`'s
    // fence) and continues the job itself.
    core::sync::atomic::fence(Ordering::SeqCst);
    let all = all();
    for job in &jobs {
        let members: Vec<&Arc<Process>> = all.iter().filter(|member| member.sched_group().is_in(job)).collect();
        if members.iter().any(|member| member.job.stopped()) {
            kprintln!("[process] {} {:?}: its job of {} processes, stopped, is orphaned: SIGHUP and SIGCONT (K45)", process.pid, process.name, members.len());
            for member in &members {
                let _ = send_signal(member, Info::kernel(SIGHUP));
            }
            for member in &members {
                let _ = send_signal(member, Info::kernel(SIGCONT));
            }
        }
    }
}

// ---- job control (K45) ----------------------------------------------
//
// A stop signal not caught (SIGSTOP always) stops the process: each of
// its threads is held on its way back to the program (`job_checkpoint`,
// from signals::on_return, after the debugger's checkpoint) until
// SIGCONT. A thread waiting inside the kernel stays in its wait and is
// held when it comes back. While stopped, caught signals wait (they are
// delivered once it continues), but a kill - SIGKILL, process_kill, or a
// signal whose default ends a program - ends it at once: the hold is
// j57-4's rule, `exec::stays_stopped`, never while the process must stop.

/// Every continue, and every kill of a stopped process: what held
/// threads wait on.
static JOB: threads::WaitQueue = threads::WaitQueue::new();

/// `target` stopped by `signal` (K45): its threads are held at their
/// next way back - one computing in user mode at the next tick. Its
/// waiters are told.
fn stop_job(target: &Process, signal: u64) {
    if target.job.stop(signal) {
        kprintln!("[process] {} {:?}: stopped by {} (K45)", target.pid, target.name, abi::signal::name(signal));
        EXITS.wake_all();
        tell_watchers_of_job(target, signal);
    }
}

/// `target` continued (SIGCONT, K45): its held threads go on, and its
/// waiters are told. Nothing if it was not stopped.
fn continue_job(target: &Process) {
    if target.job.resume() {
        kprintln!("[process] {} {:?}: continued (K45)", target.pid, target.name);
        JOB.wake_all();
        EXITS.wake_all();
        tell_watchers_of_job(target, abi::signal::SIGCONT);
    }
}

/// SIGCHLD to each process watching `target` with SIGCHLD
/// (PROCESS_NOTIFY) that did not say SIGNAL_NOCLDSTOP: a stop or a
/// continue, as POSIX's parent is told (K45) - `by` the signal that
/// stopped it, or SIGCONT; its info CLD_STOPPED or CLD_CONTINUED, with
/// the child's pid and `by` (sigqueue-1). Watchers of another signal
/// hear only the end, as PROCESS_NOTIFY has always said.
///
/// After the news is in `target.job` and its waiters woken: a SIGCHLD
/// handler's `waitpid(WNOHANG | WUNTRACED)` finds it, as one finds an
/// end's code (kernel64::ends). The list is copied under its lock, as
/// the end does, and the signals sent after: sending takes the
/// watcher's own locks. A list already gone means the process is
/// ending, and its watchers are told by the end.
fn tell_watchers_of_job(target: &Process, by: u64) {
    let watchers: Vec<(Arc<Process>, u64)> = match target.notify.lock().as_ref() {
        Some(list) => list
            .iter()
            .filter(|(_, signal, _)| *signal == abi::signal::SIGCHLD)
            .filter_map(|(watcher, _, id)| watcher.upgrade().map(|watcher| (watcher, *id)))
            .collect(),
        None => return,
    };
    for (watcher, id) in &watchers {
        if !watcher.no_child_stops.load(Ordering::Acquire) {
            let _ = send_signal(watcher, abi::signal::Info::child_job(news_id(*id, target.pid), by));
        }
    }
}

/// SIGNAL_NOCLDSTOP (K45): whether this process is sent SIGCHLD for a
/// watched child's stops and continues (`tell_watchers_of_job`).
pub fn signal_nocldstop(on: u64) -> Result<u64, Error> {
    let process = current().ok_or(Error::InvalidArgument)?;
    let on = match on {
        0 => false,
        1 => true,
        _ => return Err(Error::InvalidArgument),
    };
    process.no_child_stops.store(on, Ordering::Release);
    Ok(0)
}

/// On the way back to the program, after the debugger's checkpoint: if
/// the process is stopped by job control, this thread is held here until
/// SIGCONT - or until the process must stop (a kill, an exec): then the
/// way back ends it (`stop_if_killed`). True if it was held.
///
/// Nothing is held across the wait - no lock, no IrqLock, interrupts as
/// they came: the condition reads two atomics, as the debugger's
/// checkpoint reads its state only to decide (K45's condition 3). The
/// reference to the process is an Arc, which the return path drops.
pub fn job_checkpoint() -> bool {
    let Some(process) = current() else { return false };
    let held = || kernel64::exec::stays_stopped(process.job.stopped(), process.must_stop());
    if !held() {
        return false;
    }
    loop {
        // Cut short only by a kill or THREAD_INTERRUPT: caught signals
        // wait while stopped (`signal_waiting`). Either way, looked at
        // again: a kill lets it go, an interrupt does not.
        let noted = crate::threads::note_wait(kernel64::waitnote::Note::new(kernel64::waitnote::Call::Stopped));
        let woken = JOB.wait_while(held);
        drop(noted);
        if woken || process.must_stop() {
            return true;
        }
    }
}

/// Whether the current process has a caught signal waiting: a wait it
/// is in ends early (threads.rs), so that the signal is taken. Or a
/// held one its SIGNAL_TAKE waits for (sigqueue-1): that wait ends
/// early too, and takes it.
pub fn signal_waiting() -> bool {
    let Some(process) = current() else { return false };
    let pending = process.signals_pending.load(Ordering::Acquire);
    let held = process.held_now();
    // A thread that refuses signals (SIGNALS_REFUSE) waits on: ended
    // early, it would find nothing to take, wait again and end again, a
    // loop for as long as the signal waits for another thread.
    // Held signals (J57, SIGNAL_HOLD) do not count: nothing would take
    // them - but for a SIGNAL_TAKE waiting for them.
    // Stopped (K45): caught signals wait until it continues - nor would
    // a held thread spin, cut short again and again.
    (crate::threads::takes_signals() && !process.job.stopped() && kernel64::exec::deliverable(pending, held) != 0)
        || kernel64::sigqueue::awaited(pending, held, crate::threads::awaited_signals()).is_some()
}

/// Takes the lowest-numbered signal waiting for the current process, if
/// one is: (its info, where to deliver it). Another thread may take
/// it first; each send is taken once.
pub fn take_signal() -> Option<(abi::signal::Info, u64)> {
    // Not on a thread that refuses them (SIGNALS_REFUSE): left pending
    // for the next of the process's other threads on its way back.
    // Nothing pending (nearly every return): no clone of the process's
    // `Arc` and no lock of its infos, both on lines its other threads'
    // CPUs write at their own returns (k252-wake-2). The bits change
    // only under that lock: a signal whose bit is not seen here was sent
    // after this look, as one sent after the lock was let go would have
    // been, and is taken at the next return - the sender interrupts a
    // thread running elsewhere. Both looked at in one (spawn-fast-1).
    if !threads::signal_waiting() {
        return None;
    }
    let process = current()?;
    loop {
        let entry = process.signal_entry.load(Ordering::Acquire);
        let (by_default, stopping) = process.signal_defaults();
        // Chosen and taken under the infos' lock, which every change to
        // the pending bits is made under: no other thread takes it
        // meanwhile, and its info comes with it.
        let (taken, info) = {
            let mut infos = process.signal_infos.lock();
            let pending = process.signals_pending.load(Ordering::Acquire);
            let taken = kernel64::exec::take(pending, process.held_now(), entry, by_default, stopping)?;
            let signal = match taken {
                kernel64::exec::Take::Deliver(signal) | kernel64::exec::Take::Default(signal, _) => signal,
            };
            (taken, process.take_pending(&mut infos, signal))
        };
        match taken {
            kernel64::exec::Take::Deliver(_) => return Some((info, entry)),
            // Never a jump to an entry of 0 (J57, the coordinator's
            // rule 3): with no handler entry, the signal's default,
            // now - the end (on this way back), or nothing.
            kernel64::exec::Take::Default(signal, kernel64::exec::Decision::End) => {
                kill_with(&process, abi::signal::exit_code(signal));
                drop(process);
                stop_if_killed();
                return None;
            }
            // Its default a stop (K45): stopped now; this thread is
            // held at its next way back (`job_checkpoint`).
            kernel64::exec::Take::Default(signal, kernel64::exec::Decision::Stop) => stop_job(&process, signal),
            kernel64::exec::Take::Default(..) => {}
        }
    }
}

/// SIGNAL_HOLD (sigqueue-1): the real-time signals the library says
/// every thread blocks, kept pending here. Letting some go delivers
/// those pending on the way back from this call.
pub fn signal_hold(mask: u64) -> Result<u64, Error> {
    if mask & !abi::signal::REALTIME != 0 {
        return Err(Error::InvalidArgument);
    }
    let process = current().ok_or(Error::InvalidArgument)?;
    process.signals_blocked.store(mask, Ordering::Release);
    Ok(0)
}

/// SIGNAL_TAKE (sigqueue-1): sigwaitinfo's take of a held signal of
/// `set`, its info written at `out`; 0 if none. With `wait` not 0 and
/// none there, FUTEX_WAIT_NS(wait, expected, deadline), which a held
/// signal of `set` coming ends too (`signal_waiting`).
pub fn signal_take(set: u64, out: u64, wait: u64, expected: u64, deadline: u64) -> Result<u64, Error> {
    let process = current().ok_or(Error::InvalidArgument)?;
    // Written before anything is taken: a bad pointer loses no signal.
    copy_to_user(out, &[0u8; abi::signal::INFO_SIZE])?;
    let taken = {
        let mut infos = process.signal_infos.lock();
        let pending = process.signals_pending.load(Ordering::Acquire);
        kernel64::sigqueue::awaited(pending, process.held_now(), set).map(|signal| process.take_pending(&mut infos, signal))
    };
    if let Some(info) = taken {
        // The same page as the check above: only a program unmapping it
        // meanwhile, from another thread, loses the signal.
        copy_to_user(out, &info.to_bytes())?;
        return Ok(u64::from(info.signal));
    }
    if wait == 0 {
        return Ok(0);
    }
    // The set marked before the wait looks: a signal sent after the look
    // above is pending as the wait begins (`before_waiting` asks
    // `signal_waiting`), or wakes it (decide_signal wakes every thread).
    crate::threads::set_awaited_signals(set);
    // The dump says SIGNAL_TAKE, not the futex under it (cmake-hang-1:
    // the inner note is not set while this one is).
    let noted = crate::threads::note_wait(kernel64::waitnote::Note::new(kernel64::waitnote::Call::SignalTake).at(wait, set));
    let result = crate::futex::wait(wait, expected, crate::futex::Deadline::Nanoseconds(deadline));
    drop(noted);
    crate::threads::set_awaited_signals(0);
    result.map(|_| 0)
}

/// Where a fault's signal (SIGSEGV, SIGILL, ...) goes, if the current
/// process catches it. None: the fault ends the process, as always.
pub fn fault_signal(signal: u64) -> Option<u64> {
    let process = current()?;
    let entry = process.signal_entry.load(Ordering::Acquire);
    (entry != 0 && process.signals_caught.load(Ordering::Acquire) & abi::signal::bit(signal) != 0).then_some(entry)
}

/// The physical address behind each page of `pointer..pointer+length`
/// in the current process, checked: every page mapped for user mode, and
/// writable if `write`.
///
/// The kernel never dereferences a user pointer directly. Every page of
/// the range is looked up in the process's own page tables first, and
/// must be mapped with the USER bit - so a pointer into the kernel half,
/// into unmapped memory, or wrapping around the address space is an
/// error, not a fault and not a leak. A reserved page not yet touched is
/// filled here, as the program's own access would have filled it; if it
/// cannot be (the limit), the call fails with OutOfMemory.
///
/// `work` is given the physical addresses, and runs with the process's
/// mappings and tables still locked. Another thread of the process
/// cannot unmap the memory, discard it or take its access away
/// meanwhile - each of those takes the mappings lock first - so no
/// frame is freed, and reused by someone else, while the call still
/// copies to it. (Until entry 102 the addresses were used after the
/// locks were let go: a race a program would have had to make on
/// purpose, against its own memory, but one that wrote to a frame no
/// longer its own.) `work` must be short and take no lock of its own:
/// it copies through the direct map, which never faults.
fn with_user_pages<R>(pointer: u64, length: u64, write: bool, work: impl FnOnce(&[(u64, usize)]) -> R) -> Result<R, Error> {
    user_pages(pointer, length, write, true, work).map_err(Refused::error)
}

/// Why `user_pages` did not do its work.
enum Refused {
    /// Not the program's memory, not for this access, or its own limit
    /// reached: the call fails.
    Error(Error),
    /// The machine had no frame left - not the program's limit: a memory
    /// manager may free one (K86), so a caller with no lock held may wait.
    NoFrame,
    /// A page of a paged object (K88) not in memory, found by a caller
    /// that asked not to wait for its pager (`writable_now`).
    Paged,
}

impl Refused {
    fn error(self) -> Error {
        match self {
            Refused::Error(error) => error,
            Refused::NoFrame => Error::OutOfMemory,
            // Not reached: only `writable_now` skips the pager, and it
            // answers this itself.
            Refused::Paged => Error::BadAddress,
        }
    }
}

impl From<Error> for Refused {
    fn from(error: Error) -> Refused {
        Refused::Error(error)
    }
}

/// `with_user_pages`, telling a frame the machine lacks from the rest;
/// `pager` false: a page of a paged object not in memory is refused
/// (`Refused::Paged`) rather than its pager asked, which waits.
fn user_pages<R>(pointer: u64, length: u64, write: bool, pager: bool, work: impl FnOnce(&[(u64, usize)]) -> R) -> Result<R, Refused> {
    // A write to a FILE object's page its pager took back after the fault
    // below marked it (j79-shared-1): `user_page` says Paged, and the
    // fault runs again - `work` only runs once, on success. A read the
    // same: a paged object's page brought in by `user_pages_once`'s
    // first pass may be taken back by reclaim before its look under the
    // locks - bringing in the buffer's next page can itself run reclaim
    // (stack-night-5's hibernate64-uefi-test: MEMORY_WRITE from
    // hibernate's 65 KiB buffer on its paged heap, under memory
    // pressure, failed BadAddress in two boots of three once
    // reclaim-recency-1 chose by recency; reads were never tried again).
    let mut work = Some(work);
    let mut tries = 0;
    loop {
        let result = user_pages_once(pointer, length, write, pager, &mut work);
        match result {
            Err(Refused::Paged) if pager && tries < FILE_PAGE_TRIES => {
                tries += 1;
                crate::threads::yield_now();
            }
            Err(Refused::Paged) if pager => return Err(Refused::Error(Error::BadAddress)),
            result => return result,
        }
    }
}

/// One go of `user_pages`: `work` taken and run only if every page was
/// found.
fn user_pages_once<R>(pointer: u64, length: u64, write: bool, pager: bool, work: &mut Option<impl FnOnce(&[(u64, usize)]) -> R>) -> Result<R, Refused> {
    let end = pointer.checked_add(length).ok_or(Error::BadAddress)?;
    if end > abi::USER_END {
        return Err(Refused::Error(Error::BadAddress));
    }
    let process = current().ok_or(Error::BadAddress)?;
    // Pages still the sealed file's get their own copies first (K87),
    // before the locks are taken below.
    if write && (!process.cow.is_empty() || process.private_mappings.load(Ordering::Relaxed) > 0) {
        for page in (pointer & !(PAGE_SIZE - 1)..end).step_by(PAGE_SIZE as usize) {
            if let Some(Fault::NoMemory) = copy_on_write(&process, page) {
                return Err(Refused::NoFrame);
            }
        }
    }
    // Pages of paged objects (K88) brought in first, outside the locks:
    // the pager may have to be asked, and asking waits.
    if pager && crate::reclaim::any_paged() {
        for page in (pointer & !(PAGE_SIZE - 1)..end).step_by(PAGE_SIZE as usize) {
            match paged_fault(&process, page, write) {
                Some(Fault::NoMemory) => return Err(Refused::NoFrame),
                // Its pager cannot give it back (K294): the call fails,
                // as for an address that cannot be read - here, where it
                // is known, not later by way of a page found missing.
                Some(Fault::Lost | Fault::PagerGone) => return Err(Refused::Error(Error::BadAddress)),
                // Its tables would take it further past its limit
                // (map-limit-1, `tables_refused`): the call fails as
                // `user_page`'s own OverLimit does.
                Some(Fault::OverLimit(..)) => return Err(Refused::Error(Error::OutOfMemory)),
                _ => {}
            }
        }
    }
    // The program's file pages (J29 part 2) brought in the same way: a
    // string constant sent in a message, say. Only to read - they are
    // never written.
    if pager && !write && !process.file_pages.ranges.is_empty() {
        for page in (pointer & !(PAGE_SIZE - 1)..end).step_by(PAGE_SIZE as usize) {
            match file_fault(&process, page, false) {
                Some(Fault::NoMemory) => return Err(Refused::NoFrame),
                Some(Fault::Lost | Fault::PagerGone | Fault::NotOurs | Fault::OverLimit(..)) => return Err(Refused::Error(Error::BadAddress)),
                _ => {}
            }
        }
    }
    let mut shoot = false;
    let result = user_pages_locked(&process, pointer, end, write, &mut shoot, |pieces| work.take().map(|work| work(pieces)));
    // A zero page written (K92): every CPU forgets it, after the locks.
    if shoot {
        crate::tlb::shootdown(&process, pointer..end);
    }
    // `work` runs once: taken only on a whole success.
    result.and_then(|done| done.ok_or(Refused::Error(Error::BadAddress)))
}

/// How many times `user_pages` brings a paged object's pages in again
/// when one was taken back between the fault and the look (a FILE
/// object's by its pager, j79-shared-1; any by reclaim, stack-night-5):
/// each time needs the pager or reclaim to have run in between, so
/// a few are plenty; past them the call fails (BadAddress), as before.
const FILE_PAGE_TRIES: u32 = 64;

/// `with_user_pages`' work, with the process's locks held.
fn user_pages_locked<R>(process: &Arc<Process>, pointer: u64, end: u64, write: bool, shoot: &mut bool, work: impl FnOnce(&[(u64, usize)]) -> R) -> Result<R, Refused> {
    let mappings = process.mappings.lock();
    let mut tables = process.tables();
    let tables = tables.as_mut().ok_or(Error::BadAddress)?;
    let mut pieces = Vec::new();
    let mut address = pointer;
    while address < end {
        let physical = user_page(process, &mappings, tables, address, write, shoot)?;
        let chunk = (PAGE_SIZE - address % PAGE_SIZE).min(end - address);
        pieces.push((physical, chunk as usize));
        address += chunk;
    }
    Ok(work(&pieces))
}

/// Where `process`'s byte at `address` is, physically - filled first if
/// it is reserved and not there yet - with its locks held: Err if it is
/// not the process's user memory, writable if `write`.
fn user_page(process: &Arc<Process>, mappings: &Regions<Mapping>, tables: &mut PageTables, address: u64, write: bool, shoot: &mut bool) -> Result<u64, Refused> {
    let mut needed = Flags::USER;
    if write {
        needed |= Flags::WRITABLE;
    }
    let found = tables.translate(VirtAddr::new(address));
    let translation = match found {
        // Written where the zero page is (K92): a frame of its own
        // first, as the program's own write would get.
        Some(translation) if !(write && !translation.flags.contains(Flags::WRITABLE) && translation.physical.align_down(PAGE_SIZE) == mm::zero_frame()) => translation,
        _ => match fill(process, mappings, tables, address, write, found, FoundMapping::at(mappings, address), shoot) {
            Fault::Filled => tables.translate(VirtAddr::new(address)).ok_or(Error::BadAddress)?,
            // A paged object's page not in memory, when its pager was
            // not asked first (`writable_now`).
            Fault::NotOurs if is_paged(mappings, address) => return Err(Refused::Paged),
            // One of the program's file pages not in memory (J29 part
            // 2), when its pager was not asked first; read only.
            Fault::NotOurs if !write && process.file_pages.find(address).is_some() => return Err(Refused::Paged),
            Fault::NotOurs => return Err(Refused::Error(Error::BadAddress)),
            // The call fails; the program is not ended here, in the
            // middle of a system call, whose callers may hold locks
            // and references the end would never let go.
            Fault::OverLimit(used, limit) => {
                kprintln!(
                    "[process] {} {:?}: a system call found no memory - {} MiB used, its limit is {} MiB",
                    process.pid,
                    process.name,
                    (used * PAGE_SIZE) >> 20,
                    (limit * PAGE_SIZE) >> 20
                );
                return Err(Refused::Error(Error::OutOfMemory));
            }
            Fault::NoMemory => return Err(Refused::NoFrame),
            // `fill` gives no Lost (a paged object's page is `paged_fault`'s,
            // above in `user_pages`, which fails the call for it); here
            // for the match's sake, failing the call as there.
            Fault::Lost | Fault::PagerGone => return Err(Refused::Error(Error::BadAddress)),
        },
    };
    if !translation.flags.contains(needed) {
        // A FILE object's clean page, read-only in a mapping that may
        // write it (j79-shared-1): not the caller's to write through the
        // direct map unmarked. Its fault marks it first - `user_pages`
        // brings it in so before it looks, and looks again if its pager
        // took it back meanwhile; a caller that does not wait
        // (`writable_now`, `copy_between`) is told to.
        if write && writable_file_page(mappings, address) {
            return Err(Refused::Paged);
        }
        return Err(Refused::Error(Error::BadAddress));
    }
    Ok(translation.physical.as_u64())
}

/// Whether `address` is in a writable shared mapping of a FILE object
/// (j79-shared-1), whose pages are mapped read-only until written.
fn writable_file_page(mappings: &Regions<Mapping>, address: u64) -> bool {
    matches!(mappings.find(address), Some((_, Mapping::Object(mapping))) if mapping.writable && !mapping.private && mapping.object.pager().is_some_and(|paged| paged.file))
}

/// Whether `address` is in a mapping of a paged object (K88), whose
/// pages come from its pager rather than from `fill`.
fn is_paged(mappings: &Regions<Mapping>, address: u64) -> bool {
    matches!(mappings.find(address), Some((_, Mapping::Object(mapping))) if mapping.object.pager().is_some())
}

/// The most pages `copy_between` copies across: a message's (K62).
const BETWEEN_PAGES: usize = (abi::MESSAGE_MAX as usize).div_ceil(PAGE_SIZE as usize) + 1;

/// Copies `length` bytes from the current process's memory at `from`
/// straight into `to`'s memory at `into` (K62: a message into a receiver
/// that waits for it) - one copy, page to page through the direct map,
/// with no buffer between. Both processes' pages are held while it is
/// done, taken in the order of their numbers, so that two copying the
/// other way cannot wait on each other. Two threads of one process (a
/// pipe between threads, ipc-fast-2): its locks taken once, both ranges
/// in the same tables - the message was queued, copied twice, before.
/// Err - and nothing copied - if either range is not its process's user
/// memory, or the message is longer than one.
pub fn copy_between(to: &Arc<Process>, into: u64, from: u64, length: u64) -> Result<(), Error> {
    let me = current().ok_or(Error::BadAddress)?;
    if length > abi::MESSAGE_MAX {
        return Err(Error::InvalidArgument);
    }
    let (from_end, into_end) = (from.checked_add(length).ok_or(Error::BadAddress)?, into.checked_add(length).ok_or(Error::BadAddress)?);
    if from_end > abi::USER_END || into_end > abi::USER_END {
        return Err(Error::BadAddress);
    }
    // The receiver's pages still a sealed file's get their own copies
    // first (K87), before any lock is taken.
    if !to.cow.is_empty() || to.private_mappings.load(Ordering::Relaxed) > 0 {
        for page in (into & !(PAGE_SIZE - 1)..into_end).step_by(PAGE_SIZE as usize) {
            if let Some(Fault::NoMemory) = copy_on_write(to, page) {
                return Err(Error::OutOfMemory);
            }
        }
    }
    let mut shoot = false;
    // Each range's pieces, on the stack: nothing is allocated with the
    // locks held.
    let mut sources = [(0u64, 0usize); BETWEEN_PAGES];
    let mut targets = [(0u64, 0usize); BETWEEN_PAGES];
    let pieces = |process: &Arc<Process>, mappings: &Regions<Mapping>, tables: &mut PageTables, start: u64, end: u64, write: bool, out: &mut [(u64, usize); BETWEEN_PAGES], shoot: &mut bool| -> Result<usize, Error> {
        let (mut address, mut count) = (start, 0);
        while address < end {
            let physical = user_page(process, mappings, tables, address, write, shoot).map_err(Refused::error)?;
            let chunk = (PAGE_SIZE - address % PAGE_SIZE).min(end - address);
            *out.get_mut(count).ok_or(Error::InvalidArgument)? = (physical, chunk as usize);
            count += 1;
            address += chunk;
        }
        Ok(count)
    };
    let copied = {
        let mut no_shoot = false;
        // Both ranges' pages, every lock they need held until the copy
        // below is done (`held`, `held_two`: dropped after it). Each is
        // an IrqLock, which puts back the interrupts it found as it is
        // let go: so let go in the reverse of the order taken - the
        // tuples hold them so, and a tuple drops its first field first.
        let mut held = None;
        let mut held_two = None;
        let (sources_count, targets_count) = if Arc::ptr_eq(&me, to) {
            let (mappings, mut tables) = (me.mappings.lock(), me.tables());
            let Some(tables_now) = tables.as_mut() else { return Err(Error::BadAddress) };
            let sources_count = pieces(&me, &mappings, tables_now, from, from_end, false, &mut sources, &mut no_shoot);
            let targets_count = pieces(to, &mappings, tables_now, into, into_end, true, &mut targets, &mut shoot);
            held = Some((tables, mappings));
            (sources_count, targets_count)
        } else {
            let (first, second) = if me.pid < to.pid { (&me, to) } else { (to, &me) };
            let (first_mappings, mut first_tables) = (first.mappings.lock(), first.tables());
            let (second_mappings, mut second_tables) = (second.mappings.lock(), second.tables());
            let (Some(first_now), Some(second_now)) = (first_tables.as_mut(), second_tables.as_mut()) else { return Err(Error::BadAddress) };
            let ((my_mappings, my_tables), (to_mappings, to_tables)) = if Arc::ptr_eq(first, &me) {
                ((&first_mappings, first_now), (&second_mappings, second_now))
            } else {
                ((&second_mappings, second_now), (&first_mappings, first_now))
            };
            let sources_count = pieces(&me, my_mappings, my_tables, from, from_end, false, &mut sources, &mut no_shoot);
            let targets_count = pieces(to, to_mappings, to_tables, into, into_end, true, &mut targets, &mut shoot);
            held_two = Some((second_tables, second_mappings, first_tables, first_mappings));
            (sources_count, targets_count)
        };
        let copied = match (sources_count, targets_count) {
            (Ok(sources_count), Ok(targets_count)) => {
                let (mut s, mut t, mut s_off, mut t_off) = (0, 0, 0, 0);
                while s < sources_count && t < targets_count {
                    let (s_phys, s_len) = sources[s];
                    let (t_phys, t_len) = targets[t];
                    let n = (s_len - s_off).min(t_len - t_off);
                    // The SAFETY comment is in the inner closure, on the
                    // unsafe block's own line before it: clippy's
                    // undocumented_unsafe_blocks (unsafe-check) does not
                    // see one above the outer call.
                    mm::with_page(PhysAddr::new(s_phys + s_off as u64), |source| {
                        mm::with_page(PhysAddr::new(t_phys + t_off as u64), |target| {
                            // SAFETY: both pages are user memory of their
                            // processes (checked, never the kernel's),
                            // mapped while the processes' locks are held
                            // (`held`, `held_two`); read and written through
                            // the direct map or temporary mappings (k175-8:
                            // two slots, two pointers). The same frame read
                            // and written - shared memory, or one process's
                            // two ranges overlapping - is what `copy`
                            // allows (one frame in two slots is still one
                            // frame); what overlapping ranges end up
                            // holding is the program's own race, the
                            // kernel's memory untouched either way.
                            unsafe { core::ptr::copy(source, target, n) }
                        })
                    });
                    s_off += n;
                    t_off += n;
                    if s_off == s_len {
                        s += 1;
                        s_off = 0;
                    }
                    if t_off == t_len {
                        t += 1;
                        t_off = 0;
                    }
                }
                Ok(())
            }
            (Err(error), _) | (_, Err(error)) => Err(error),
        };
        drop(held);
        drop(held_two);
        copied
    };
    // A zero page written (K92): every CPU forgets it, after the locks.
    if shoot {
        crate::tlb::shootdown(to, into..into_end);
    }
    copied
}

/// Copies `length` bytes from the current process's memory at `pointer`.
pub fn copy_from_user(pointer: u64, length: u64) -> Result<Vec<u8>, Error> {
    // The range first (k249-usercopy-1): room reserved for a length
    // straight from a call, before it is known to be the program's
    // memory, could ask the heap for 2^64 bytes - and a failed allocation
    // in the kernel panics. Then room: allocating takes the heap's lock,
    // which `work` may not. Asked with try_reserve, so a length the heap
    // cannot meet fails the call (OutOfMemory) instead of the kernel.
    let length = kernel64::memory::user_copy_length(pointer, length, abi::USER_END).ok_or(Error::BadAddress)?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(length).map_err(|_| Error::OutOfMemory)?;
    with_user_pages(pointer, length as u64, false, |pieces| {
        for &(physical, length) in pieces {
            // SAFETY: the page is mapped (checked) and stays so while
            // the locks are held; read through the direct map or a
            // temporary mapping (k175-8). The room was reserved: nothing
            // is allocated with the mapping held.
            mm::with_page(PhysAddr::new(physical), |source| bytes.extend_from_slice(unsafe { core::slice::from_raw_parts(source, length) }));
        }
    })?;
    Ok(bytes)
}

/// As `copy_from_user`, for a message's bytes (keyd-lock-1's second
/// review): copied into a `channel::Bytes` from the start, so that they
/// are wiped when freed on every path - a copy that fails half way too.
pub fn copy_message_from_user(pointer: u64, length: u64) -> Result<kernel64::channel::Bytes, Error> {
    // As copy_from_user: the range first, then room asked with
    // try_reserve (in Bytes::reserved).
    let length = kernel64::memory::user_copy_length(pointer, length, abi::USER_END).ok_or(Error::BadAddress)?;
    let mut bytes = kernel64::channel::Bytes::reserved(length).ok_or(Error::OutOfMemory)?;
    with_user_pages(pointer, length as u64, false, |pieces| {
        for &(physical, length) in pieces {
            // Through mm::with_page, as copy_from_user, not phys_to_virt:
            // on i686 a program's page may be high memory, which has no
            // direct mapping (k175-8) - phys_to_virt panicked there, in
            // the first message from such a page (i686-test's 3G and 8G
            // boots, stack-night-5). Elsewhere with_page is the direct map.
            // SAFETY: the page is mapped (checked) and stays so while
            // the locks are held; read through the direct map or a
            // temporary mapping. Inside the room reserved (the pieces add
            // up to `length`): `push` allocates nothing with the mapping
            // held.
            let pushed = mm::with_page(PhysAddr::new(physical), |source| bytes.push(unsafe { core::slice::from_raw_parts(source, length) }));
            debug_assert!(pushed);
        }
    })?;
    Ok(bytes)
}

/// `length` bytes of the current process's memory at `pointer`, copied
/// to `target` (memrw-1: MEMORY_WRITE's copy into an object's frame,
/// with no buffer in between). A memmove: the program may have the very
/// frame mapped that it is copying into.
///
/// # Safety
/// `target..target+length` must be memory the kernel may write - a
/// frame of plain memory, through the direct map - and stay so for the
/// call.
pub unsafe fn copy_from_user_to(pointer: u64, target: *mut u8, length: usize) -> Result<(), Error> {
    with_user_pages(pointer, length as u64, false, |pieces| {
        let mut offset = 0;
        for &(physical, n) in pieces {
            // SAFETY: the source page is mapped for the program (checked)
            // and stays so while the locks are held; the target is the
            // caller's promise. `copy`: the two may be the same frame.
            mm::with_page(PhysAddr::new(physical), |source| unsafe { core::ptr::copy(source, target.add(offset), n) });
            offset += n;
        }
    })
}

/// Whether the current process may have `length` bytes at `pointer`
/// read - `check_writable`'s twin, for a call that copies from the
/// program page by page (MEMORY_WRITE, memrw-1) and must not stop half
/// way on a bad buffer.
pub fn check_readable(pointer: u64, length: u64) -> Result<(), Error> {
    with_user_pages(pointer, length, false, |_| ())
}

/// Whether the current process may have `length` bytes at `pointer`
/// written - checked before a call commits to anything, so a bad buffer
/// fails the call rather than losing, say, a received message.
pub fn check_writable(pointer: u64, length: u64) -> Result<(), Error> {
    with_user_pages(pointer, length, true, |_| ())
}

/// `check_writable` for a call that holds no lock (K86's rest): with no
/// frame left on the machine and a memory manager there, it waits until
/// one is freed - as the program's own touch of the same page would -
/// rather than failing the call with OutOfMemory. Each caller is at a
/// point where the program itself could have faulted: no lock held,
/// nothing committed.
pub fn check_writable_waiting(pointer: u64, length: u64) -> Result<(), Error> {
    crate::pressure::retry_for_memory(|| user_pages(pointer, length, true, true, |_| ()), |refused| matches!(refused, Refused::NoFrame))
        .map_err(Refused::error)
}

/// `copy_to_user` for a call that holds no lock: its pages waited for
/// first (`check_writable_waiting`).
///
/// The check and the copy are two steps, each taking the locks itself:
/// a page taken away between them (swapped, discarded) fails the copy,
/// and the pages are waited for again - a few times, then the copy's
/// error (ports-64-jit-1, from review: `dispatch_block`'s write-back
/// lost a message taken already when the copy failed once).
pub fn copy_to_user_waiting(pointer: u64, bytes: &[u8]) -> Result<(), Error> {
    /// Each round needs a page to be taken away again between its two
    /// steps: a few are as good as an endless loop, without the risk.
    const ROUNDS: usize = 8;
    let mut last = Error::BadAddress;
    for _ in 0..ROUNDS {
        check_writable_waiting(pointer, bytes.len() as u64)?;
        match copy_to_user(pointer, bytes) {
            Ok(()) => return Ok(()),
            Err(error) => last = error,
        }
    }
    Err(last)
}

/// `check_writable` for a call holding IrqLocks (a channel's receive),
/// which must not sleep: Ok(false) where `check_writable` would have to
/// wait - for a frame the machine lacks, or for a pager - so that the
/// caller lets its locks go, waits through `check_writable_waiting`, and
/// looks again. (Before memory-wait-1 the receive asked the pager with
/// its locks held, interrupts off.)
pub fn writable_now(pointer: u64, length: u64) -> Result<bool, Error> {
    match user_pages(pointer, length, true, false, |_| ()) {
        Ok(()) => Ok(true),
        Err(Refused::NoFrame | Refused::Paged) => Ok(false),
        Err(Refused::Error(error)) => Err(error),
    }
}

/// Copies `bytes` into the current process's memory at `pointer`: all of
/// them, or (if any page is not writable user memory) none.
pub fn copy_to_user(pointer: u64, bytes: &[u8]) -> Result<(), Error> {
    with_user_pages(pointer, bytes.len() as u64, true, |pieces| {
        let mut offset = 0;
        for &(physical, length) in pieces {
            // SAFETY: as above, and the page is user memory - never the
            // kernel's own - so writing it cannot corrupt the kernel.
            mm::with_page(PhysAddr::new(physical), |target| unsafe { target.copy_from_nonoverlapping(bytes[offset..].as_ptr(), length) });
            offset += length;
        }
    })
}

/// `work` on the u32 of the current process's memory at `pointer`, as
/// one atomic access: a futex word, which the program's other threads
/// change with atomic instructions at the same moment. `pointer` must
/// be 4-byte aligned, so the word is all in one page; `write` asks for
/// a writable page. Run with the locks held, as every copy is
/// (`with_user_pages`), so the word is still the program's own.
fn with_user_word<R>(pointer: u64, write: bool, work: impl FnOnce(&core::sync::atomic::AtomicU32) -> R) -> Result<R, Error> {
    if !pointer.is_multiple_of(4) {
        return Err(Error::InvalidArgument);
    }
    with_user_pages(pointer, 4, write, |pieces| {
        // SAFETY: an aligned u32 of user memory, mapped for this process
        // - never the kernel's own - reached through the direct map or a
        // temporary mapping (k175-8), and kept mapped by the locks while
        // `work` runs.
        pieces.first().map(|&(physical, _)| mm::with_page(PhysAddr::new(physical), |word| work(unsafe { &*word.cast() })))
    })?
    .ok_or(Error::BadAddress)
}

/// Changes the u32 at `pointer` atomically by `change` (None: left as
/// it is), retried if another thread changed it meanwhile; the value it
/// had. A robust mutex's word, marked as its owner ends (K211).
pub fn update_user_word(pointer: u64, change: &mut dyn FnMut(u32) -> Option<u32>) -> Result<u32, Error> {
    with_user_word(pointer, true, |word| {
        let mut value = word.load(Ordering::SeqCst);
        loop {
            let Some(new) = change(value) else { return value };
            match word.compare_exchange(value, new, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => return value,
                Err(now) => value = now,
            }
        }
    })
}

/// Reads the u32 at `pointer` atomically (see `with_user_word`).
pub fn read_user_word(pointer: u64) -> Result<u32, Error> {
    with_user_word(pointer, false, |word| word.load(Ordering::SeqCst))
}

/// Writes the u32 at `pointer` atomically (see `with_user_word`).
pub fn write_user_word(pointer: u64, value: u32) -> Result<(), Error> {
    with_user_word(pointer, true, |word| word.store(value, Ordering::SeqCst))
}
