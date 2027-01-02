//! Inter-process communication: channels as kernel objects, and the
//! system calls on them.
//!
//! The rules (the channel's state, the handle table's checks) are in the
//! library - `kernel64::channel` and `kernel64::cap` - tested on the
//! host. This adds what only the kernel can: locks, waiting for a
//! message, user memory, and getting the lifetimes right.
//!
//! Lifetimes: a channel end lives as long as some handle - in a table or
//! in a message in flight - refers to it. When the last one goes, the
//! end closes, its peer is told, and the messages waiting in its inbox
//! are destroyed - with any handles they carry, which may close further
//! channels, and so on.
//!
//! Lock order, always: a process's handle table, then a channel's state,
//! then a process's page tables. Never the other way round.
//!
//! Cycles (K66, TheTaaJ ipc-1). Channels could keep each other alive in
//! a cycle - end A in B's inbox, B in A's - once their owners closed
//! every handle, and nothing could free them. Now a send that would
//! close a cycle is refused (InvalidArgument, as sending an end through
//! its own channel always was): before an end travels, the channels its
//! own channel holds ends of are followed, and theirs, and if the
//! channel it is sent on is among them, it does not go. Chains - an end
//! in an inbox, that channel's end in another - are allowed, and as deep
//! as anyone likes. The search and the send are one step under NESTING,
//! taken only for a message that carries channel ends, so two sends
//! cannot each pass it and close a cycle between them.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ops::Range;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use abi::{rights, Error};
use kernel64::account::{self, Account};
use kernel64::cap::{Handle, Rights};
use kernel64::channel::{peer, Bytes, Channel, Message};
use kernel64::portwhat::{Event, Tell};

use crate::interrupts::LineHold;
use crate::memory_object::MemoryObject;
use crate::irqlock::IrqLock;
use crate::{arch, process};
use crate::threads::{Placement, WaitQueue};

/// Something a handle can refer to.
#[derive(Clone)]
pub enum Object {
    Channel(Arc<ChannelEnd>),
    /// A device's interrupt line: lets its holder wait for it.
    Interrupt(Arc<LineHold>),
    /// A range of I/O ports its holder may enable for itself.
    IoPorts(Range<u32>),
    /// Physical pages that can be mapped, and shared.
    Memory(Arc<MemoryObject>),
    /// A swap object's handle without READ: its pager's (swapd's), made
    /// by HANDLE_DUPLICATE (swap-restart-1). It answers the object's
    /// asks (MEMORY_SUPPLY, its losses and give-backs) and tells its
    /// size, while the object lives, but does not keep it alive: with no
    /// READ it can never show the pages, so they are of use only to the
    /// handles that can - the program's own and its mappings - and go
    /// with them. Held strongly, a program's memory outlived it for as
    /// long as swapd took to read that the program had ended - and swapd,
    /// one thread, could be waiting on the file service, which was
    /// waiting for that very memory: memd ended the program and nothing
    /// came back (aarch64-swap-test in r5-full-1: swapcheck ended with
    /// 142 MiB, then "no program to end" for five seconds, and the file
    /// service ended for want of memory).
    PagerMemory(alloc::sync::Weak<MemoryObject>),
    /// The authority to start programs. Only init has one.
    Launcher,
    /// The authority to say an image was linked by imaged (shlib-8,
    /// MEMORY_MARK_LINKED), which PROCESS_MAP_IMAGE asks of what it maps.
    /// Offered to init ("linker"), which gives it to imaged only.
    Linker,
    /// The authority to make code at run time (jit-1): MEMORY_PROTECT's
    /// READ_EXECUTE asks for it. Offered to init ("jit"), which serves it
    /// only to programs whose manifest says `uses jit`.
    Jit,
    /// The authority to make clean paged objects (clean-pager-1):
    /// MEMORY_PAGED's CLEAN asks for it. Offered to init ("clean-pages"),
    /// which grants it to the file services alone (fs, mnt, packages):
    /// a clean object's pages are counted against nobody, and its pager
    /// is waited on by whoever starts or maps a program from it.
    CleanPages,
    /// The CPUs' power policy's levers (K157, k157-cpu-power-1):
    /// call::CPU_POWER asks for it - the idle limit, each CPU's speed
    /// floor, ceiling and EPP. Offered to init ("cpu-power"), which
    /// serves it to the cpupower service alone.
    CpuPower,
    /// The authority to ask for platform devices (abi::device::PLATFORM,
    /// platform-dev-1): offered to init ("platform"), which gives a copy
    /// to power alone and keeps its own for the device table's `dt`
    /// rows. Asked through call::DEVICE; nothing else of it.
    Platform,
    /// A process: lets its holder wait for it to end. A process holding
    /// a handle to itself would be a cycle - but a process's handles
    /// are all closed the moment it ends, which breaks it.
    Process(Arc<process::Process>),
    /// Memory running low (K86): ready while free frames are under
    /// the swap level (`pressure::low`). Anyone may have one.
    Pressure,
    /// The memory manager's (MEMORY_MANAGER, K86). Held, never read: a
    /// manager is there for as long as this is.
    #[allow(dead_code)]
    MemoryManager(Arc<crate::pressure::Manager>),
    /// The right to look at the whole system: memory, processes.
    System,
    /// A port (K?-port): one wait for many channels.
    Port(Arc<Port>),
    /// The right to ask the firmware to switch the machine off or reset
    /// it (AArch64's PSCI; power.rs). Only init is given one. (A PC
    /// has none: its power is ACPI's ports.)
    #[cfg_attr(target_arch = "x86_64", allow(dead_code))]
    Power,
    /// A device the kernel found, which its holder may ask for the
    /// device's BARs, interrupt and DMA memory (device.rs, K75).
    Device(Arc<crate::device::Device>),
    /// A device's permission to do DMA (K77): bus mastering is on while
    /// one of these is open, anywhere (device.rs). Held, never read:
    /// what it does is done when the last is dropped.
    #[allow(dead_code)]
    BusMaster(Arc<crate::device::BusMaster>),
    /// Memory of a program's that a device may reach (K80, device.rs):
    /// mapped for it in the IOMMU while this is open. Held, never read.
    #[allow(dead_code)]
    DmaMapping(Arc<crate::device::DmaMapping>),
    /// Writes to one range of one PCI function's configuration space,
    /// and its reads (prt-2, K14; device.rs): what power is given to set
    /// the firmware's interrupt links. Nothing else of the device.
    ConfigWindow(Arc<crate::device::ConfigWindow>),
    /// A scheduling context (K97): a priority and a budget, which a
    /// thread may take on (SCHED_CONTEXT_BIND).
    SchedContext(Arc<kernel64::policy::SchedContext>),
    /// A group of processes sharing one fair share (K100, sched-18):
    /// groups are made in it (SCHED_GROUP_CREATE), and a program started
    /// with it goes in it (abi::startup::GROUP).
    SchedGroup(Arc<kernel64::sched::Group>),
    /// An exec's ticket (J57): a process's handle to itself, made only by
    /// itself (no-argument PROCESS_PREPARE), which it sends to init with
    /// its exec request; init's PREPARE takes nothing else. It can wait
    /// for, kill or debug nothing. It keeps the whole record alive while
    /// it is held.
    #[allow(dead_code)]
    ExecTicket(Arc<process::Process>),
    /// A process's next self, ready for PROCESS_EXEC (J57). Held, until
    /// the exec takes it; dropped, the exec is given up.
    Prepared(Arc<process::Prepared>),
    /// A process's lifeline (map-limit-1, K300, PROCESS_LIFELINE): the
    /// process is ended when this is dropped - closed, its holder ended,
    /// or buried unread in a message. Held, never read.
    #[allow(dead_code)]
    Lifeline(Arc<process::Lifeline>),
}

/// A handle in flight: the object and the rights it travels with.
type Capability = (Object, Rights);

/// A receiver waiting at an end (K62): where its message goes, for a
/// sender to copy it straight there.
struct Waiting {
    process: Arc<process::Process>,
    buffer: u64,
    capacity: u64,
    /// A sender is copying into it now.
    busy: bool,
    /// The length copied: the receive is done.
    delivered: Option<u64>,
    /// The priority the copied message carries (K65): a call's request
    /// lends it to the receiver, as a queued one does when taken.
    priority: Option<i8>,
    /// And its sender's scheduling context (K98).
    client: Option<Arc<kernel64::policy::SchedContext>>,
    /// How many handles a message may bring (K251): the receiver's
    /// buffer for their numbers holds this many (at most CARRIED_MAX).
    handle_capacity: u8,
    /// The numbers of the handles a message sent straight here brought
    /// (K251, step 2): already in the receiver's table, put there by the
    /// sender as the message went, for the receiver to write to its
    /// buffer. Boxed: a channel's state holds two `Waiting`s, and a
    /// channel must stay a small block of the kernel's heap.
    installed: Option<alloc::boxed::Box<Installed>>,
    /// It waits in channel_call_regs or channel_reply_receive_regs (K251,
    /// register messages): its message goes into `words`, never into its
    /// memory (`buffer` is 0, `capacity` regs::MAX, no handles).
    into_regs: bool,
    /// The message was delivered into `words`, not into `buffer` (K251):
    /// sent from registers, or read from its sender's memory for a
    /// receiver in registers. A receiver in memory writes it to its
    /// buffer itself, as it wakes - in its own address space, with no
    /// second process's pages locked.
    inline: bool,
    words: [u64; abi::regs::WORDS],
}

/// The handles of a message sent straight to a waiting receiver (K251):
/// their numbers in the receiver's table.
struct Installed {
    numbers: [Handle; CARRIED_MAX],
    count: usize,
}

/// A channel - its `Shared`, behind an `Arc` - is one of the kernel
/// heap's small blocks, 512 bytes at most (heap's magazines, K200): one
/// is made and freed for every answer channel of init's shape. At 536
/// bytes (k251-1's first `Waiting`, its handles not boxed) every
/// channel_create went to the slower allocator: a round trip in init's
/// shape took about 600 ns longer.
const _: () = assert!(core::mem::size_of::<Shared>() + 2 * core::mem::size_of::<usize>() <= 512);

/// A channel's state: its messages, and who waits at each end with a
/// buffer (K62). Behaves as the channel itself otherwise.
struct State {
    channel: Channel<Capability>,
    waiting: [Option<Waiting>; 2],
}

impl core::ops::Deref for State {
    type Target = Channel<Capability>;
    fn deref(&self) -> &Channel<Capability> {
        &self.channel
    }
}

impl core::ops::DerefMut for State {
    fn deref_mut(&mut self) -> &mut Channel<Capability> {
        &mut self.channel
    }
}

struct Shared {
    state: IrqLock<State>,
    /// readable[n]: threads waiting for a message at end n.
    readable: [WaitQueue; 2],
    /// writable[n]: threads waiting for room to send from end n (K64) -
    /// woken when the other end takes a message, or closes.
    writable: [WaitQueue; 2],
    /// Channel ends in messages waiting in either inbox (K66): the cycle
    /// search passes a channel holding none without locking it. Raised
    /// only under NESTING; lowered when they are taken or destroyed.
    carried: AtomicUsize,
    /// Whose it is (K103): the account of the program that made it,
    /// given back its count when the channel goes. None for the kernel's.
    account: Option<Arc<Account>>,
    /// The ports told when an end becomes ready (K?-port). Taken after
    /// the channel's state is let go. No port's lock is taken while it
    /// is held, and no port dropped: `Port::drop` takes it (deadlock-1,
    /// see `tell_ports`).
    watches: IrqLock<Vec<Watch>>,
}

/// A port's binding, as the channel keeps it.
struct Watch {
    port: alloc::sync::Weak<Port>,
    end: usize,
    what: u64,
    key: u64,
}

impl Shared {
    /// A message at `end` (the kernel's own): who waits, and the ports.
    fn readable_now(&self, end: usize) {
        self.readable_lending(end, None);
    }

    /// `end`'s peer closed: who waits to receive there woken, the ports
    /// told - a QUIET_END binding's key queued without waking anyone
    /// (speed-read-1, `kernel64::portwhat`).
    fn readable_closed(&self, end: usize) {
        self.readable[end].wake_all_lending(None);
        self.tell_ports_of(end, Event::PeerClosed, Placement::Plain);
    }

    /// `readable_now`, whoever waits to receive at `end` lent `priority`
    /// (K65): a call's request.
    fn readable_lending(&self, end: usize, priority: Option<i8>) {
        self.readable[end].wake_all_lending(priority);
        self.tell_ports(end, abi::wait::READY);
    }

    /// The wake-up a sent message makes, and the ports told.
    fn readable_after_send(&self, end: usize, priority: Option<i8>, answering: bool) {
        // A thread waiting at the end itself is the one the message is
        // for, woken onto this CPU if any is; the ports' waiters are
        // then woken plain, as before - one sync wake-up a call.
        // Asked once a send: interrupts off and on to read it.
        let program = priority.is_none() && !answering && crate::threads::sends_from_program();
        let at_end = self.wake_readers(end, priority, answering, program);
        let placement = if at_end { Placement::Plain } else { self.placement(priority, answering, program) };
        self.tell_ports_placed(end, abi::wait::READY, placement);
    }

    /// Where a sent message's wake-up puts the thread it wakes
    /// (ipc-direct-1): on this CPU for a call's request (`priority`, its
    /// caller waits for the answer now) and for an answer (`answering`,
    /// K199) - as `wake_readers` puts a thread waiting at the end, now a
    /// port's waiter too (a server waiting on a port for many channels:
    /// fs, every service of `serve`'s shape); and for a pipe's write
    /// or any other plain send a program makes, as Linux wakes
    /// a pipe's or a unix socket's reader (WF_SYNC: the writer most
    /// likely reads next - a reply on another channel, ipcbench's round
    /// trip - and this CPU then runs the reader, with no wake-up across
    /// CPUs: 8-17 us each under KVM, fs-pages-1). A sender that goes on
    /// working holds its reader HOLD_NS at most (`kernel64::synchold`),
    /// and backs off (`WaitQueue::wake_all_placed`). Plain for a send
    /// made by a kernel thread or an interrupt handler
    /// (`threads::sends_from_program`).
    fn placement(&self, priority: Option<i8>, answering: bool, program: bool) -> Placement {
        if priority.is_some() {
            Placement::WakerWaits
        } else if answering {
            Placement::WakerWaitsSoon
        } else if program {
            Placement::Stream
        } else {
            Placement::Plain
        }
    }

    /// The wake-up a sent message makes of whoever waits to receive at
    /// `end`: lending for a call's request (`priority`); as an answer if
    /// the sender serves a call and lends nothing (K199) - most likely
    /// the answer its caller waits for, woken onto this CPU
    /// (`WaitQueue::wake_all_answering`); the reader of a program's plain
    /// send - a pipe's write, a message - onto this CPU too, held as an
    /// answer's caller (`placement`); else plain. True if anybody waited
    /// there.
    fn wake_readers(&self, end: usize, priority: Option<i8>, answering: bool, program: bool) -> bool {
        if priority.is_none() && answering {
            self.readable[end].wake_all_answering()
        } else if program {
            self.readable[end].wake_all_placed(Placement::Stream)
        } else {
            self.readable[end].wake_all_lending(priority)
        }
    }

    /// Room to send from `end`, or its peer gone (K64).
    fn writable_now(&self, end: usize) {
        self.writable[end].wake_all();
        self.tell_ports(end, abi::wait::WRITABLE);
    }

    fn tell_ports(&self, end: usize, what: u64) {
        self.tell_ports_placed(end, what, Placement::Plain);
    }

    /// `tell_ports`, each port's first waiter woken as `placement` says
    /// (ipc-direct-1). READY: a message (a peer's close is
    /// `readable_closed`'s); WRITABLE: room, or the peer closed.
    fn tell_ports_placed(&self, end: usize, what: u64, placement: Placement) {
        let event = if what == abi::wait::WRITABLE { Event::Room } else { Event::Message };
        self.tell_ports_of(end, event, placement);
    }

    /// The ports bound at `end` told of `event`, each as its binding's
    /// `what` says (`portwhat::tell`).
    fn tell_ports_of(&self, end: usize, event: Event, placement: Placement) {
        // The ports to tell are gathered under `watches` and told after
        // it is let go (deadlock-1). A watch holds its port weakly, so
        // telling one takes a strong reference for the while; if the
        // port's holder closes it meanwhile, that reference is the last,
        // and dropping it runs `Port::drop` - which takes the `watches`
        // of every channel the port is bound to, this one among them.
        // Dropped under this lock, that was the same spinlock twice on
        // one CPU with interrupts off: the CPU stopped for good, and
        // every CPU that touched the channel after it (aarch64-keys-test
        // hung with three CPUs on one channel's `watches`; portrace-test
        // hangs at once without this). With a port bound to two
        // channels it could be a cycle as well: telling A dropping a
        // port bound to B while telling B drops one bound to A. So no
        // port is posted to or dropped while a channel's `watches` is
        // held. The Vec is made only when a port is to be told.
        let ports: Vec<(Arc<Port>, u64, Tell)> = {
            let mut watches = self.watches.lock();
            if watches.is_empty() {
                return;
            }
            // Ports gone since: their bindings with them. (Dropping a
            // Weak frees at most the memory, never runs `Port::drop`.)
            watches.retain(|watch| watch.port.strong_count() > 0);
            watches
                .iter()
                .filter(|w| w.end == end)
                .map(|w| (w, kernel64::portwhat::tell(w.what, event)))
                .filter(|(_, tell)| *tell != Tell::No)
                .filter_map(|(w, tell)| w.port.upgrade().map(|port| (port, w.key, tell)))
                .collect()
        };
        for (port, key, tell) in ports {
            match tell {
                Tell::Quiet => port.post_quiet(key),
                _ => port.post(key, placement),
            }
        }
    }
}

pub struct ChannelEnd {
    shared: Arc<Shared>,
    end: usize,
}

/// Channels in existence, for leak checks.
static LIVE: AtomicUsize = AtomicUsize::new(0);

pub fn live_channels() -> usize {
    LIVE.load(Ordering::Relaxed)
}

impl Drop for Shared {
    fn drop(&mut self) {
        LIVE.fetch_sub(1, Ordering::Relaxed);
        if let Some(account) = &self.account {
            account.uncharge_object(account::Object::Channels, 1);
        }
    }
}

/// A new channel: its two ends. The kernel's own, counted against no one.
pub fn channel() -> (Object, Object) {
    channel_for(None)
}

/// The kernel's channel to init at boot: room for every message it
/// sends there - the framebuffer, the command line, each PCI function,
/// power, the log, tracing - however many the machine has. They are all
/// sent before init (or keeper) runs, so a send that found the queue
/// full would be a device lost for good: VMware's 32 PCI Express root
/// ports filled CHANNEL_QUEUE_MAX (32), and its disk, network card, USB
/// controller, power button, log and tracing never reached init. The
/// kernel sends a known set, once; a program's channels keep the limit.
pub fn boot_channel() -> (Object, Object) {
    channel_with(None, usize::MAX, false)
}

/// A new channel counted against `account` while it lives (K103).
fn channel_for(account: Option<Arc<Account>>) -> (Object, Object) {
    channel_with(account, abi::CHANNEL_QUEUE_MAX, false)
}

/// A new channel whose ends each hold up to `room` messages - and, a
/// `stream`'s, abi::stream::CAPACITY bytes (pipe-capacity-1).
fn channel_with(account: Option<Arc<Account>>, room: usize, stream: bool) -> (Object, Object) {
    LIVE.fetch_add(1, Ordering::Relaxed);
    let channel = if stream { Channel::new_stream(room) } else { Channel::new(room) };
    let shared = Arc::new(Shared {
        state: IrqLock::new(State { channel, waiting: [None, None] }),
        readable: [WaitQueue::new(), WaitQueue::new()],
        writable: [WaitQueue::new(), WaitQueue::new()],
        carried: AtomicUsize::new(0),
        account,
        watches: IrqLock::new(Vec::new()),
    });
    let end = |n| Object::Channel(Arc::new(ChannelEnd { shared: Arc::clone(&shared), end: n }));
    (end(0), end(1))
}

impl Object {
    fn channel(&self) -> Result<&Arc<ChannelEnd>, Error> {
        match self {
            Object::Channel(end) => Ok(end),
            _ => Err(Error::WrongType),
        }
    }
}

impl ChannelEnd {
    fn same_channel(&self, other: &Object) -> bool {
        other.channel().is_ok_and(|end| Arc::ptr_eq(&self.shared, &end.shared))
    }
}

/// Taken for the whole of a send that carries channel ends (K66): the
/// cycle search, and the send. After the handle table's lock, before any
/// channel's.
static NESTING: IrqLock<()> = IrqLock::new(());

/// Whether a channel holding an end of `from` would be in a cycle with
/// `to`: whether `to` is `from`, or among the channels whose ends `from`
/// holds, and theirs (K66). Under NESTING: nothing else can add an end to
/// any inbox meanwhile. Each channel's lock is taken alone, in turn.
fn reaches(from: &Arc<Shared>, to: &Arc<Shared>) -> bool {
    let mut seen = alloc::collections::BTreeSet::new();
    let mut next = alloc::vec![Arc::clone(from)];
    while let Some(channel) = next.pop() {
        if Arc::ptr_eq(&channel, to) {
            return true;
        }
        if channel.carried.load(Ordering::Relaxed) == 0 || !seen.insert(Arc::as_ptr(&channel) as usize) {
            continue;
        }
        let state = channel.state.lock();
        // Ends in its inboxes. (A message sent straight to a receiver
        // (K251) has its handles in the receiver's table at once: never
        // anywhere in between.)
        for (object, _) in state.queued().flat_map(|message| message.handles.iter()) {
            if let Object::Channel(end) = object {
                next.push(Arc::clone(&end.shared));
            }
        }
    }
    false
}

/// How many channel ends are among `handles`.
fn ends_in(handles: &[Capability]) -> usize {
    handles.iter().filter(|(object, _)| matches!(object, Object::Channel(_))).count()
}

impl Drop for ChannelEnd {
    fn drop(&mut self) {
        // Its receiver's place too (K62): nobody will receive here now.
        let (unread, waiting) = {
            let mut state = self.shared.state.lock();
            (state.close(self.end), state.waiting[self.end].take())
        };
        drop(waiting);
        let ends: usize = unread.iter().map(|m| ends_in(&m.handles)).sum();
        self.shared.carried.fetch_sub(ends, Ordering::Relaxed);
        self.shared.readable_closed(peer(self.end));
        // A send to a closed end fails at once: no longer a wait.
        self.shared.writable_now(peer(self.end));
        bury(unread);
    }
}

/// Messages waiting to be destroyed.
static GRAVEYARD: IrqLock<Vec<Message<Capability>>> = IrqLock::new(Vec::new());
static DRAINING: AtomicBool = AtomicBool::new(false);

/// Destroys messages - iteratively, not recursively.
///
/// Destroying a message drops its handles; dropping the last handle to a
/// channel end destroys *its* inbox, and so on. Done by plain recursion,
/// a chain of channels nested in each other's inboxes - which a process
/// can build as deep as it likes while holding a single handle - would
/// recurse once per link and overflow the kernel stack. So the messages
/// go into a graveyard, and only the outermost call empties it: inner
/// drops just add to the pile. The stack stays a few frames deep however
/// long the chain.
fn bury(messages: impl IntoIterator<Item = Message<Capability>>) {
    GRAVEYARD.lock().extend(messages);
    loop {
        if DRAINING.swap(true, Ordering::Acquire) {
            return; // someone further out is draining; they will get these
        }
        loop {
            let next = GRAVEYARD.lock().pop();
            match next {
                Some(message) => {
                    let_go_of_debugging(&message.handles);
                    drop(message); // may bury more
                }
                None => break,
            }
        }
        DRAINING.store(false, Ordering::Release);
        // Something buried between the last pop and the store above saw
        // DRAINING still set and left it to us.
        if GRAVEYARD.lock().is_empty() {
            return;
        }
    }
}

/// A buried message's handles are dropped, not closed: `close`'s hook
/// for a process handle with DEBUG (`debug::closed`) is never reached,
/// and the process's end (`debug::ended`) sees only its own table. So a
/// child started stopped whose handle was in an unread answer (init's,
/// to whoever asked for it) stayed stopped before its first instruction
/// for ever, held by nobody (TheJat-WSL, mails 328, 329: fixed in libc's
/// `ask_init` by libc-drain-1 and in `taaj::start` by start-drain-1, for
/// those two callers only). Here for every message buried: the handle
/// lets go of the debugging as a close would (debug-buried-1). Called
/// after the graveyard's lock is let go, as the message's own drop is:
/// what `debug::detach` takes - the process's debug lock, the
/// debuggers' wait queue, the log - are leaves, held by nothing that
/// drops a channel end. (The one bury under a channel's lock, a refused
/// `kernel_send`, carries the kernel's own objects: never a process.)
/// No recursion: a channel end in the message, buried in turn, goes on
/// the graveyard's pile, and is looked at when popped. Every other kind of
/// object does all of its letting go in its `Drop`; DEBUG is the only
/// right a close has a hook for.
fn let_go_of_debugging(handles: &[Capability]) {
    for (object, rights) in handles {
        if let Object::Process(target) = object {
            if rights.contains(Rights(rights::DEBUG)) {
                crate::debug::buried(target);
            }
        }
    }
}

/// The current process, which every call below needs.
fn me() -> Result<Arc<process::Process>, Error> {
    process::current().ok_or(Error::InvalidHandle)
}

/// `N` u64s from user memory, read straight onto the stack: a call's
/// request with no allocation (K251).
fn words_from_user<const N: usize>(pointer: u64) -> Result<[u64; N], Error> {
    let mut words = [0u64; N];
    // SAFETY: `words` is this frame's, N * 8 bytes the kernel may write,
    // for the whole call.
    unsafe { process::copy_from_user_to(pointer, words.as_mut_ptr().cast::<u8>(), N * 8)? };
    // In the CPU's own order, as every word of a program's memory the
    // kernel reads or writes (the program has a plain `[u64; N]`): the
    // same bytes on the little-endian CPUs, and right on s390x (K172).
    Ok(words)
}

/// The smallest message with handles sent straight to a waiting
/// receiver (K251, `send_carrying`); a smaller one is queued. Measured
/// (`ipcbench`, init's shape, KVM; k251-1's journal): straight to it, a
/// 16-byte request with its answer end took about 350 ns longer than
/// queued, a 4 KiB one 16% less and a 16 KiB one 35% less - the copy
/// and the allocation saved grow with the bytes, the extra checks and
/// locks do not.
const DIRECT_CARRYING_MIN: u64 = 4096;

/// Most handles in one message, as a length.
const CARRIED_MAX: usize = abi::MESSAGE_HANDLES_MAX as usize;

/// A message's `count` handle numbers from user memory, on the stack
/// (K251): no Vec for them. `count` at most MESSAGE_HANDLES_MAX.
fn handle_numbers(pointer: u64, count: u64) -> Result<[Handle; CARRIED_MAX], Error> {
    let mut numbers = [0 as Handle; CARRIED_MAX];
    let count = usize::try_from(count).ok().filter(|&count| count <= CARRIED_MAX).ok_or(Error::InvalidArgument)?;
    if count > 0 {
        // SAFETY: as in `words_from_user`: count * 8 bytes of `numbers`.
        unsafe { process::copy_from_user_to(pointer, numbers.as_mut_ptr().cast::<u8>(), count * 8)? };
    }
    // In the CPU's own order (`words_from_user`).
    Ok(numbers)
}

/// The channels whose ends are among `numbers`, as `table` has them:
/// what a message carrying them would make reachable (K66).
fn travelling<'a>(table: &'a kernel64::cap::CapTable<Object>, numbers: &'a [Handle]) -> impl Iterator<Item = &'a Arc<Shared>> + 'a {
    numbers.iter().filter_map(|&h| match table.get(h, Rights(0)) {
        Ok(Object::Channel(other)) => Some(&other.shared),
        _ => None,
    })
}

fn handles_from_user(pointer: u64, count: u64) -> Result<Vec<Handle>, Error> {
    let bytes = process::copy_from_user(pointer, count * 8)?;
    Ok(bytes.as_chunks::<8>().0.iter().map(|b| u64::from_ne_bytes(*b)).collect())
}

fn handles_to_bytes(handles: &[Handle]) -> Vec<u8> {
    handles.iter().flat_map(|h| h.to_ne_bytes()).collect()
}

/// channel_create(out, flags): `flags` 0, or abi::channel_flags::STREAM
/// for a byte stream (pipe-capacity-1, channel.rs): a pipe's, its room
/// in bytes and its small messages joined. Any other bit: refused.
pub fn create(out: u64, flags: u64) -> Result<u64, Error> {
    if flags & !abi::channel_flags::KNOWN != 0 {
        return Err(Error::InvalidArgument);
    }
    let stream = flags & abi::channel_flags::STREAM != 0;
    let process = me()?;
    process::check_writable_waiting(out, 16)?;
    let handles = {
        let mut table = process.handles.lock();
        if table.room() < 2 {
            return Err(Error::TooManyHandles);
        }
        // Counted against its maker (K103): refused at the limit.
        if !process.account.charge_object(account::Object::Channels, 1) {
            return Err(Error::OutOfMemory);
        }
        let (a, b) = channel_with(Some(Arc::clone(&process.account)), abi::CHANNEL_QUEUE_MAX, stream);
        [table.insert(a, Rights::ALL)?, table.insert(b, Rights::ALL)?]
    };
    process::copy_to_user(out, &handles_to_bytes(&handles))?;
    Ok(0)
}

pub fn send(handle: Handle, data: u64, length: u64, handles: u64, count: u64) -> Result<u64, Error> {
    send_lending(handle, data, length, handles, count, None, None, false).map(|_| 0)
}

/// A channel end looked up once for a whole call (K251): the caller's
/// process, and the end its handle names, its rights checked.
type Known<'a> = Option<(&'a Arc<process::Process>, &'a Arc<ChannelEnd>)>;

/// A message's wake-up of its receiver, not made yet (K251, the direct
/// switch): `channel_call`'s request and `channel_reply_receive`'s answer
/// leave it to their own wait that follows in the same system call,
/// which makes it as it waits (`threads::wake_and_wait`) - and, when the
/// receiver may run on this CPU, switches straight to it. Only a message
/// that went straight into a waiting receiver (K62, K251's step 2) is
/// deferred, and only by those two calls: a plain send wakes at once.
/// The ports are told at once, as ever.
///
/// Made when dropped, if nothing took it: no way out of a call - an error
/// on the way to its wait, a wait with a deadline - loses it.
struct Deferred<'a> {
    shared: &'a Shared,
    end: usize,
    priority: Option<i8>,
    answering: bool,
    pending: bool,
}

impl Deferred<'_> {
    /// The wake-up made with the wait for a message at `queue`, while
    /// `empty` (as `wait_while`): false if the wait was cut short.
    /// `between`: as `wake_and_wait`'s.
    fn wake_and_wait(mut self, queue: &crate::threads::WaitQueue, between: impl FnOnce(), empty: impl FnMut() -> bool) -> bool {
        self.pending = false;
        crate::threads::wake_and_wait(&self.shared.readable[self.end], self.priority, self.answering, queue, between, empty)
    }
}

impl Drop for Deferred<'_> {
    fn drop(&mut self) {
        if self.pending {
            let program = self.priority.is_none() && !self.answering && crate::threads::sends_from_program();
            self.shared.wake_readers(self.end, self.priority, self.answering, program);
            crate::tracing::point(abi::trace::kind::IPC, abi::trace::ipc::WOKEN);
        }
    }
}

/// `send`, the message carrying `priority` to lend whoever takes it
/// (K65): a call's request carries its caller's.
///
/// `known`: the end, looked up already by `call` - the one copy is then
/// made with no second look at the handle table.
///
/// `defer` (with `known` only): a message that goes straight to a waiting
/// receiver leaves its wake-up to the caller's own wait, returned (K251).
#[allow(clippy::too_many_arguments)]
fn send_lending<'k>(
    handle: Handle,
    data: u64,
    length: u64,
    handles: u64,
    count: u64,
    priority: Option<i8>,
    known: Known<'k>,
    defer: bool,
) -> Result<Option<Deferred<'k>>, Error> {
    if length > abi::MESSAGE_MAX || count > abi::MESSAGE_HANDLES_MAX {
        return Err(Error::InvalidArgument);
    }
    // Read before any lock, as `call` reads its priority (K199).
    let answering = crate::threads::answering();
    // A request that lends its priority charges its server's time to
    // the caller's budget, if it runs on one (K98).
    let client = priority.and_then(|_| crate::threads::current_context());
    // Its handles' numbers read once, onto the stack (K251).
    let numbers = handle_numbers(handles, count)?;
    let numbers = &numbers[..count as usize];
    // One copy (K62): a message to a receiver already waiting with room
    // goes straight from this process's memory into its buffer - no
    // queue, no kernel buffer between. With handles too, from 4 KiB up
    // (K251, DIRECT_CARRYING_MIN): they are moved to the receiver's place
    // for it to install. Anything else, or if the copy cannot be made,
    // is queued as before - and anything refused is refused there, the
    // same whichever way.
    if numbers.is_empty() || length >= DIRECT_CARRYING_MIN {
        // Borrowed when known: no reference counted up and down again.
        let looked_up;
        let end = match known {
            Some((_, end)) => Some(end),
            None => {
                looked_up = me().ok().and_then(|me| me.handles.lock().get(handle, Rights(rights::SEND)).ok()?.channel().ok().cloned());
                looked_up.as_ref()
            }
        };
        let defer = defer && known.is_some();
        let sent = end.and_then(|end| match numbers.is_empty() {
            true => send_direct(end, data, length, priority, client.clone(), answering, defer),
            false => send_carrying(end, numbers, data, length, priority, client.clone(), answering, defer),
        });
        if let Some(sent) = sent {
            // Deferred only with `known`: its end is the one sent on.
            return Ok(match (sent?, known) {
                (true, Some((_, end))) => Some(Deferred { shared: &end.shared, end: peer(end.end), priority, answering, pending: true }),
                _ => None,
            });
        }
    }
    // Copy everything in first: user memory is read once, so the process
    // cannot change it while the kernel is looking.
    // Wiped when freed, on every path (channel::Bytes).
    let data = process::copy_message_from_user(data, length)?;

    let process = me()?;
    let mut table = process.handles.lock();
    let end = Arc::clone(table.get(handle, Rights(rights::SEND))?.channel()?);
    // Its bytes counted against the sender while they wait (K103): a
    // program cannot fill the kernel's heap with messages nobody reads.
    // A message's handles are counted where they came from.
    let charge = account::Charge::take(&process.account, account::Object::MessageBytes, length).ok_or(Error::OutOfMemory)?;
    // A channel end may not travel where it would close a cycle (K66).
    let nesting = travelling(&table, numbers).next().is_some().then(|| NESTING.lock());
    if travelling(&table, numbers).any(|other| reaches(other, &end.shared)) {
        return Err(Error::InvalidArgument);
    }
    let mut state = end.shared.state.lock();
    // Every check before anything moves: after this point nothing fails.
    // A message with handles has a place of its own; one without may
    // join the last on a stream channel (pipe-capacity-1), which only
    // the send itself can say - and it moves nothing if it refuses.
    if !numbers.is_empty() {
        state.can_queue(end.end, data.len())?;
    }
    let moved = table.remove_all(numbers, Rights(rights::TRANSFER), |o| !end.same_channel(o))?;
    end.shared.carried.fetch_add(ends_in(&moved), Ordering::Relaxed);
    if let Err((error, refused)) = state.send(end.end, Message { data, handles: moved, charge: Some(charge), priority, client }) {
        assert!(refused.handles.is_empty(), "can_queue said yes");
        drop(state);
        drop(nesting);
        drop(table);
        drop(refused);
        return Err(error);
    }
    drop(state);
    drop(nesting);
    drop(table);
    crate::tracing::point(abi::trace::kind::IPC, abi::trace::ipc::QUEUED);
    crate::tracing::point(abi::trace::kind::SEND, length);
    end.shared.readable_after_send(peer(end.end), priority, answering);
    crate::tracing::point(abi::trace::kind::IPC, abi::trace::ipc::WOKEN);
    Ok(None)
}

/// `send`'s one copy (K62): Some(result) if the message went straight
/// to a waiting receiver (or the end refused it), None to queue it.
/// A call's request lends its `priority` here too (K65): to the receiver,
/// as its wake-up comes, and again as it takes the copy.
/// With `defer`, the receiver is not woken: Some(Ok(true)) says that its
/// wake-up is the caller's to make (K251, `Deferred`).
fn send_direct(
    end: &Arc<ChannelEnd>,
    data: u64,
    length: u64,
    priority: Option<i8>,
    client: Option<Arc<kernel64::policy::SchedContext>>,
    answering: bool,
    defer: bool,
) -> Option<Result<bool, Error>> {
    let to = peer(end.end);
    // The receiver, claimed: nobody else copies into it meanwhile.
    let (receiver, buffer, into_regs) = {
        let mut state = end.shared.state.lock();
        if state.can_send(end.end).is_err() || state.peek(to) != Ok(None) {
            return None;
        }
        let waiting = state.waiting[to].as_mut().filter(|w| !w.busy && w.delivered.is_none() && length <= w.capacity)?;
        waiting.busy = true;
        (Arc::clone(&waiting.process), waiting.buffer, waiting.into_regs)
    };
    // A receiver in registers (K251): the bytes read from this process's
    // own memory onto the stack, for its registers - no second process's
    // pages. (`length` is at most its capacity, regs::MAX.)
    let mut words = [0u64; abi::regs::WORDS];
    let copied = if into_regs {
        let mut bytes = [0u8; abi::regs::MAX as usize];
        let length = (length as usize).min(bytes.len());
        // SAFETY: `bytes` is this frame's, and `length` at most its size.
        unsafe { process::copy_from_user_to(data, bytes.as_mut_ptr(), length) }.map(|()| words = abi::regs::pack(&bytes[..length]))
    } else {
        process::copy_between(&receiver, buffer, data, length)
    };
    if copied.is_ok() {
        crate::tracing::point(abi::trace::kind::IPC, abi::trace::ipc::COPIED);
    }
    {
        let mut state = end.shared.state.lock();
        if let Some(waiting) = state.waiting[to].as_mut() {
            waiting.busy = false;
            if copied.is_ok() {
                waiting.delivered = Some(length);
                waiting.priority = priority;
                waiting.client = client;
                waiting.inline = into_regs;
                waiting.words = words;
            }
        }
    }
    copied.ok()?;
    crate::tracing::point(abi::trace::kind::SEND, length);
    Some(Ok(woken_after_send(end, to, priority, answering, defer)))
}

/// A message delivered straight to the receiver at `to` (K62, K251):
/// its wake-up made now - or, with `defer`, left to the caller (true),
/// only the ports told.
fn woken_after_send(end: &ChannelEnd, to: usize, priority: Option<i8>, answering: bool, defer: bool) -> bool {
    if defer {
        end.shared.tell_ports(to, abi::wait::READY);
        return true;
    }
    end.shared.readable_after_send(to, priority, answering);
    crate::tracing::point(abi::trace::kind::IPC, abi::trace::ipc::WOKEN);
    false
}

/// `send_direct` for a message with handles (K251, step 2): its bytes
/// copied once, straight into a waiting receiver's buffer, and its
/// handles moved from the sender's table into the receiver's, under both
/// tables' locks, as the message goes. Some(Ok) if it went, None to
/// queue it: the queued path makes every check again and gives any
/// refusal, so a refusal is the same whichever way. `defer`: as
/// `send_direct`'s.
///
/// Every check is made before the copy - the handles' rights, the
/// cycle check (K66), the charge (K103), the receiver's room - and made
/// again, under the same locks as a queued send in the same order (the
/// handle tables, NESTING, the channel), as the handles move. Nothing
/// moved can come back: once the receiver is told, its message and its
/// handles are its own. So its handles are never anywhere but in a table
/// or an inbox, where `reaches` sees them.
///
/// No lock is held during the copy: it may have to tell every CPU to
/// forget a page, and a CPU spinning on NESTING with its interrupts off
/// would never answer. What changed meanwhile (another thread of the
/// sender closed a handle, or of the receiver filled its table; another
/// send made the cycle; the receiver began to end) queues the message
/// after its bytes were copied: the receiver's buffer then holds bytes
/// it was not given, as after any receive that returned none.
#[allow(clippy::too_many_arguments)]
fn send_carrying(
    end: &Arc<ChannelEnd>,
    numbers: &[Handle],
    data: u64,
    length: u64,
    priority: Option<i8>,
    client: Option<Arc<kernel64::policy::SchedContext>>,
    answering: bool,
    defer: bool,
) -> Option<Result<bool, Error>> {
    let to = peer(end.end);
    let process = me().ok()?;
    let may_move = |o: &Object| !end.same_channel(o);
    // Before the copy: the handles' rights, and the cycle check (K66).
    {
        let table = process.handles.lock();
        table.check_all(numbers, Rights(rights::TRANSFER), may_move).ok()?;
        let nesting = travelling(&table, numbers).next().is_some().then(|| NESTING.lock());
        if travelling(&table, numbers).any(|other| reaches(other, &end.shared)) {
            return None;
        }
        drop(nesting);
    }
    // Counted against the sender as a queued message's (K103), refused
    // at the limit by the queued path; let go once delivered.
    let charge = account::Charge::take(&process.account, account::Object::MessageBytes, length)?;
    // The receiver, claimed: nobody else copies into it meanwhile, and
    // it waits until the message is settled, one way or the other.
    let (receiver, buffer) = {
        let mut state = end.shared.state.lock();
        if state.can_send(end.end).is_err() || state.peek(to) != Ok(None) {
            return None;
        }
        let waiting = state.waiting[to]
            .as_mut()
            .filter(|w| !w.busy && w.delivered.is_none() && length <= w.capacity && numbers.len() <= w.handle_capacity as usize)?;
        // A thread of this same process: queued at once. Its bytes
        // `copy_between` would copy (ipc-fast-2), but the handles would
        // move within one table, which the two tables' locks below
        // (the sender's, then the receiver's tried) cannot take twice.
        if Arc::ptr_eq(&waiting.process, &process) {
            return None;
        }
        waiting.busy = true;
        (Arc::clone(&waiting.process), waiting.buffer)
    };
    let unclaim = || {
        if let Some(waiting) = end.shared.state.lock().waiting[to].as_mut() {
            waiting.busy = false;
        }
        None
    };
    // Room in its table, before the copy too.
    if receiver.handles.lock().room() < numbers.len() {
        return unclaim();
    }
    if process::copy_between(&receiver, buffer, data, length).is_err() {
        return unclaim();
    }
    crate::tracing::point(abi::trace::kind::IPC, abi::trace::ipc::COPIED);
    // Both tables: the sender's, then the receiver's. Taken only if free:
    // a thread holding the receiver's table may be after this one's (its
    // own send this way), so this one lets go of its own and tries again.
    let mut tries = 0;
    let (mut table, mut theirs) = loop {
        let table = process.handles.lock();
        if let Some(theirs) = receiver.handles.try_lock() {
            break (table, theirs);
        }
        drop(table);
        tries += 1;
        if tries == RECEIVER_TABLE_TRIES {
            return unclaim();
        }
        core::hint::spin_loop();
    };
    let nesting = travelling(&table, numbers).next().is_some().then(|| NESTING.lock());
    let cycle = travelling(&table, numbers).any(|other| reaches(other, &end.shared));
    let mut state = end.shared.state.lock();
    let delivered = 'commit: {
        // Gone if its end closed meanwhile: the queued path says PeerClosed.
        let Some(waiting) = state.waiting[to].as_mut() else { break 'commit false };
        waiting.busy = false;
        // A receiver beginning to end: its table is closed, or about to
        // be (`Process::close_all_handles`, after the flag): nothing put
        // in it.
        if cycle || theirs.room() < numbers.len() || receiver.must_stop() {
            break 'commit false;
        }
        let Ok(moved) = table.remove_all(numbers, Rights(rights::TRANSFER), may_move) else { break 'commit false };
        let mut installed = Installed { numbers: [0; CARRIED_MAX], count: moved.len() };
        for (n, (object, rights)) in moved.into_iter().enumerate() {
            installed.numbers[n] = theirs.insert(object, rights).expect("room checked");
        }
        waiting.delivered = Some(length);
        waiting.priority = priority;
        waiting.client = client;
        waiting.installed = Some(alloc::boxed::Box::new(installed));
        true
    };
    // Let go in the order taken backwards, whichever way it went.
    drop(state);
    drop(nesting);
    drop(theirs);
    drop(table);
    if !delivered {
        return None;
    }
    drop(charge);
    crate::tracing::point(abi::trace::kind::SEND, length);
    Some(Ok(woken_after_send(end, to, priority, answering, defer)))
}

/// How often `send_carrying` tries for the receiver's table before it
/// queues the message instead.
const RECEIVER_TABLE_TRIES: u32 = 64;

pub fn receive(handle: Handle, buffer: u64, capacity: u64, handles: u64, handle_capacity: u64) -> Result<u64, Error> {
    receive_until(handle, buffer, capacity, handles, handle_capacity, None)
}

/// call::CHANNEL_CALL (K61): a send, then a receive at the same end.
pub fn call(handle: Handle, request: u64) -> Result<u64, Error> {
    let words = words_from_user::<{ abi::CALL_REQUEST_WORDS }>(request)?;
    // Looked up once, for the send and the receive both (K251): its
    // rights checked for both here. (A handle closed meanwhile by
    // another thread does not stop the call - as it does not stop a
    // receive already waiting on it.)
    let process = me()?;
    let end = Arc::clone(process.handles.lock().get(handle, Rights(rights::SEND | rights::RECEIVE))?.channel()?);
    crate::tracing::point(abi::trace::kind::IPC, abi::trace::ipc::LOOKED_UP);
    // The request carries the caller's priority (K65, K98's first step):
    // the server works at it until it takes its next message. Only a
    // call's: its caller waits for the answer, so the server is working
    // for it. A plain send may be anything - a driver's news to a
    // program that then computes for an hour - and lends nothing. Read
    // here, before any lock is taken: the scheduler has locks of its own.
    let priority = crate::threads::running_priority();
    // The server's wake-up made with this thread's wait for the answer
    // (K251): straight to it, where it may run here.
    let deferred = send_lending(handle, words[0], words[1], words[2], words[3], priority, Some((&process, &end)), true)?;
    let deadline = (words[8] != abi::wait::FOREVER).then_some(words[8]);
    // The answer is not a new request: whatever this thread was lent for
    // the one it is serving (a server calling another) it keeps.
    receive_serving(handle, words[4], words[5], words[6], words[7], deadline, false, Some((&process, &end)), deferred, None)
}

/// call::CHANNEL_CALL_REPLY (call-reply-1): a send on `handle`, then a
/// receive at `reply` - `call` for a channel several callers share,
/// each with an answer channel of its own. The word after channel_call's
/// nine says whether the request went: 1 written before the send, 0 put
/// back if the send fails.
pub fn call_reply(handle: Handle, request: u64, reply: Handle) -> Result<u64, Error> {
    let words = words_from_user::<{ abi::CALL_REPLY_REQUEST_WORDS }>(request)?;
    let sent_at = request + abi::CALL_REQUEST_WORDS as u64 * 8;
    // Both looked up, and their rights checked, before anything is sent:
    // a reply end that cannot receive must not leave a request behind
    // that nobody waits for.
    let process = me()?;
    let (end, answers) = {
        let table = process.handles.lock();
        let end = Arc::clone(table.get(handle, Rights(rights::SEND))?.channel()?);
        let answers = Arc::clone(table.get(reply, Rights(rights::RECEIVE))?.channel()?);
        (end, answers)
    };
    // "Sent" written before the send, and 0 put back only if it fails:
    // nothing is written after a send that worked. A word that cannot be
    // written fails the call here, before anything moves; one that
    // cannot be put back (the program unmapped it meanwhile) still says
    // sent - its handles leaked, never closed by a caller that thinks
    // they are still its own, when they may name new ones by then.
    process::copy_to_user(sent_at, &1u64.to_ne_bytes())?;
    crate::tracing::point(abi::trace::kind::IPC, abi::trace::ipc::LOOKED_UP);
    // A call's request lends its priority (K65), and so its server is
    // woken onto this CPU (K192), as `call`'s is.
    let priority = crate::threads::running_priority();
    if let Err(error) = send_lending(handle, words[0], words[1], words[2], words[3], priority, Some((&process, &end)), false) {
        let _ = process::copy_to_user(sent_at, &0u64.to_ne_bytes());
        return Err(error);
    }
    let deadline = (words[8] != abi::wait::FOREVER).then_some(words[8]);
    receive_serving(reply, words[4], words[5], words[6], words[7], deadline, false, Some((&process, &answers)), None, None)
}

/// call::CHANNEL_REPLY_RECEIVE (K251): a server's answer sent on
/// `reply_end` (0: none), then its wait for the next request at
/// `handle` - its send and its receive in one call, as seL4's ReplyRecv.
/// Both handles looked up under one lock of the table; the answer sent
/// first, as a send would, and a receive end that fails its lookup then
/// fails the call after the answer went, as a receive after a send
/// would. A send that fails writes 0 in the request's tenth word and
/// waits for nothing.
pub fn reply_receive(handle: Handle, request: u64, reply_end: Handle) -> Result<u64, Error> {
    let words = words_from_user::<{ abi::CALL_REQUEST_WORDS }>(request)?;
    let sent_at = request + abi::CALL_REQUEST_WORDS as u64 * 8;
    let process = me()?;
    let (answer_to, receive_at) = {
        let table = process.handles.lock();
        let channel = |h: Handle, needed: u32| table.get(h, Rights(needed)).and_then(Object::channel).cloned();
        ((reply_end != 0).then(|| channel(reply_end, rights::SEND)), channel(handle, rights::RECEIVE))
    };
    let refused = |error: Error| {
        let _ = process::copy_to_user(sent_at, &0u64.to_ne_bytes());
        Err(error)
    };
    let answer_to = match answer_to {
        Some(Ok(end)) => Some(end),
        Some(Err(error)) => return refused(error),
        None => None,
    };
    // A plain send: it lends nothing, and as the answer of a thread
    // serving a call it wakes its caller onto this CPU (K199) - made with
    // the wait for the next request (K251), straight to the caller where
    // it may run here.
    let deferred = match &answer_to {
        Some(end) => match send_lending(reply_end, words[0], words[1], words[2], words[3], None, Some((&process, end)), true) {
            Ok(deferred) => deferred,
            Err(error) => return refused(error),
        },
        None => None,
    };
    // A receive end refused: the answer's wake-up made as `deferred` goes.
    let end = receive_at?;
    let deadline = (words[8] != abi::wait::FOREVER).then_some(words[8]);
    // The next request: served at its sender's priority (K65), as a
    // receive's.
    receive_serving(handle, words[4], words[5], words[6], words[7], deadline, true, Some((&process, &end)), deferred, None)
}

/// call::CHANNEL_CALL_REGS (K251, register messages): `call` with its
/// request in `args[1..6]` - its length, then its bytes in four words
/// (abi::regs) - and its answer written back there, for the CPU's code
/// to return in the same registers. `args[1]` says whether the request
/// went (regs::SENT), as channel_call_reply's word does: an error after
/// it is the wait's. No memory of the program's read or written.
pub fn call_regs(args: &mut [u64; 6]) -> Result<u64, Error> {
    let (handle, length) = (args[0], args[1]);
    let request = [args[2], args[3], args[4], args[5]];
    args[1] = abi::regs::NOT_SENT;
    if length > abi::regs::MAX {
        return Err(Error::InvalidArgument);
    }
    // As `call`: looked up once, SEND and RECEIVE checked.
    let process = me()?;
    let end = Arc::clone(process.handles.lock().get(handle, Rights(rights::SEND | rights::RECEIVE))?.channel()?);
    crate::tracing::point(abi::trace::kind::IPC, abi::trace::ipc::LOOKED_UP);
    // The caller's priority lent (K65), read before any lock.
    let priority = crate::threads::running_priority();
    let deferred = send_regs(&process, &end, length, &request, priority)?;
    args[1] = abi::regs::SENT;
    let mut answer = [0u64; abi::regs::WORDS];
    let got = receive_serving(handle, 0, 0, 0, 0, None, false, Some((&process, &end)), deferred, Some(&mut answer))?;
    args[2..6].copy_from_slice(&answer);
    Ok(got)
}

/// call::CHANNEL_REPLY_RECEIVE_REGS (K251, register messages):
/// `reply_receive` with the answer sent on the same end the next request
/// is taken from (`serve_calls`'s shape: channel_call's server), both in
/// registers - `args` as `call_regs`'s. A length of regs::NO_ANSWER
/// sends none. An answer refused: regs::NOT_SENT, its error, no wait.
pub fn reply_receive_regs(args: &mut [u64; 6]) -> Result<u64, Error> {
    let (handle, length) = (args[0], args[1]);
    let answer = [args[2], args[3], args[4], args[5]];
    let answering = length != abi::regs::NO_ANSWER;
    args[1] = abi::regs::NOT_SENT;
    if answering && length > abi::regs::MAX {
        return Err(Error::InvalidArgument);
    }
    let process = me()?;
    let needed = if answering { rights::SEND | rights::RECEIVE } else { rights::RECEIVE };
    let end = Arc::clone(process.handles.lock().get(handle, Rights(needed))?.channel()?);
    // A plain send, as reply_receive's answer: it lends nothing, and wakes
    // its caller with this thread's wait (K199, the direct switch).
    let deferred = if answering { send_regs(&process, &end, length, &answer, None)? } else { None };
    args[1] = abi::regs::SENT;
    let mut request = [0u64; abi::regs::WORDS];
    // The next request, served at its sender's priority (K65).
    let got = receive_serving(handle, 0, 0, 0, 0, None, true, Some((&process, &end)), deferred, Some(&mut request))?;
    args[2..6].copy_from_slice(&request);
    Ok(got)
}

/// A message of `length` bytes in `words` sent on `end` (K251, register
/// messages): straight into a receiver waiting at the other end - into
/// its `words`, under the channel's lock, with no copy of anyone's memory
/// - or else queued as `send_lending` queues a message with no handles,
/// its bytes charged to the sender (K103). Its wake-up, when it went
/// straight there, left to the caller's own wait (`Deferred`), as `call`'s
/// and `reply_receive`'s; the ports told at once. Every refusal is the
/// queued path's: a closed peer, a full inbox, the account's limit.
fn send_regs<'k>(process: &Arc<process::Process>, end: &'k Arc<ChannelEnd>, length: u64, words: &[u64; abi::regs::WORDS], priority: Option<i8>) -> Result<Option<Deferred<'k>>, Error> {
    let answering = crate::threads::answering();
    let client = priority.and_then(|_| crate::threads::current_context());
    let to = peer(end.end);
    // Nothing past the message travels: the receiver sees only its bytes.
    let mut bytes = [0u8; abi::regs::MAX as usize];
    let length_bytes = abi::regs::unpack(words, length, &mut bytes);
    {
        let mut state = end.shared.state.lock();
        state.can_send(end.end)?;
        // Straight in, if nothing is queued before it (order) and its
        // receiver waits with room, nobody copying into it.
        if state.peek(to) == Ok(None) {
            if let Some(waiting) = state.waiting[to].as_mut().filter(|w| !w.busy && w.delivered.is_none() && length <= w.capacity) {
                waiting.words = abi::regs::pack(&bytes[..length_bytes]);
                waiting.inline = true;
                waiting.delivered = Some(length);
                waiting.priority = priority;
                waiting.client = client;
                drop(state);
                crate::tracing::point(abi::trace::kind::IPC, abi::trace::ipc::COPIED);
                crate::tracing::point(abi::trace::kind::SEND, length);
                end.shared.tell_ports(to, abi::wait::READY);
                return Ok(Some(Deferred { shared: &end.shared, end: to, priority, answering, pending: true }));
            }
        }
    }
    // Queued: its bytes in the kernel's heap until taken, counted against
    // the sender while they wait (K103).
    let charge = account::Charge::take(&process.account, account::Object::MessageBytes, length).ok_or(Error::OutOfMemory)?;
    // A `Bytes` (keyd-lock-1): wiped when it is let go of, as every
    // queued message's bytes are.
    let mut data = Bytes::reserved(length_bytes).ok_or(Error::OutOfMemory)?;
    data.push(&bytes[..length_bytes]);
    {
        let mut state = end.shared.state.lock();
        if let Err((error, message)) = state.send(end.end, Message { data, handles: Vec::new(), charge: Some(charge), priority, client }) {
            drop(state);
            drop(message);
            return Err(error);
        }
    }
    crate::tracing::point(abi::trace::kind::IPC, abi::trace::ipc::QUEUED);
    crate::tracing::point(abi::trace::kind::SEND, length);
    end.shared.readable_after_send(to, priority, answering);
    crate::tracing::point(abi::trace::kind::IPC, abi::trace::ipc::WOKEN);
    Ok(None)
}

/// A message delivered into a receiver's `words` that its buffer could
/// not take (K251): put back first in its inbox, as though it had stayed
/// queued - the next receive gets it, lending as it would have - and
/// charged to the receiver, whose buffer it was. Dropped if its account
/// is at its limit or the kernel is out of memory: the receiver has
/// already been told why it got nothing.
fn put_back(process: &Arc<process::Process>, end: &ChannelEnd, bytes: &[u8], priority: Option<i8>, client: Option<Arc<kernel64::policy::SchedContext>>) {
    let Some(charge) = account::Charge::take(&process.account, account::Object::MessageBytes, bytes.len() as u64) else { return };
    // Wiped when let go of, as every message's bytes (keyd-lock-1).
    let Some(mut data) = Bytes::reserved(bytes.len()) else { return };
    data.push(bytes);
    let refused = end.shared.state.lock().put_back(end.end, Message { data, handles: Vec::new(), charge: Some(charge), priority, client });
    drop(refused);
}

/// A receive that gives up with TimedOut at tick `deadline`, if any.
fn receive_until(handle: Handle, buffer: u64, capacity: u64, handles: u64, handle_capacity: u64, deadline: Option<u64>) -> Result<u64, Error> {
    receive_serving(handle, buffer, capacity, handles, handle_capacity, deadline, true, None, None, None)
}

/// The receive; `serving`: the message taken is the next one this thread
/// serves (K65) - false for a call's answer.
/// `known`: the end, looked up already by `call` (K251).
/// `deferred`: a message's wake-up this thread's send left to its wait
/// (K251, the direct switch), made with the first wait.
#[allow(clippy::too_many_arguments)]
fn receive_serving(
    handle: Handle,
    buffer: u64,
    capacity: u64,
    handles: u64,
    handle_capacity: u64,
    deadline: Option<u64>,
    serving: bool,
    known: Known,
    mut deferred: Option<Deferred>,
    mut regs: Option<&mut [u64; abi::regs::WORDS]>,
) -> Result<u64, Error> {
    // Into registers (K251): no buffer, no handles, regs::MAX bytes.
    let (buffer, capacity, handles, handle_capacity) = if regs.is_some() { (0, abi::regs::MAX, 0, 0) } else { (buffer, capacity, handles, handle_capacity) };
    let looked_up;
    let (process, end) = match known {
        Some(known) => known,
        None => {
            let process = me()?;
            let end = Arc::clone(process.handles.lock().get(handle, Rights(rights::RECEIVE))?.channel()?);
            looked_up = (process, end);
            (&looked_up.0, &looked_up.1)
        }
    };
    'receive: loop {
        // Nothing here yet: say where a message may go (K62), so that a
        // sender can copy it straight into the buffer - if nobody else
        // waits at this end already.
        // A message with handles comes straight here only into a buffer
        // as big as one may be (DIRECT_CARRYING_MIN), and only with a
        // buffer for their numbers that can be written now (K251): one
        // that cannot gets its messages queued, and the queued path's
        // refusal (BadAddress, a wait for a page) as before.
        let handle_capacity_here = if handle_capacity > 0 && capacity >= DIRECT_CARRYING_MIN {
            let count = handle_capacity.min(CARRIED_MAX as u64);
            if matches!(process::writable_now(handles, count * 8), Ok(true)) { count as u8 } else { 0 }
        } else {
            0
        };
        let mine = {
            let mut state = end.shared.state.lock();
            let free = matches!(state.peek(end.end), Ok(None)) && state.waiting[end.end].is_none();
            if free {
                state.waiting[end.end] = Some(Waiting {
                    process: Arc::clone(process),
                    buffer,
                    capacity,
                    busy: false,
                    delivered: None,
                    priority: None,
                    client: None,
                    handle_capacity: handle_capacity_here,
                    installed: None,
                    into_regs: regs.is_some(),
                    inline: false,
                    words: [0; abi::regs::WORDS],
                });
            }
            free
        };
        // Wait for a message (or a closed peer: peek's error), or one
        // copied in.
        let empty = || {
            let state = end.shared.state.lock();
            matches!(state.peek(end.end), Ok(None)) && !state.waiting[end.end].as_ref().is_some_and(|w| w.delivered.is_some())
        };
        // Nothing to take: done with the last message, and with any
        // priority lent for it (K65). Not before a message that is
        // already here: a thread woken by a call's request, lent its
        // priority, then asking for it (after OBJECT_WAIT, say) would
        // otherwise drop the loan and could lose its CPU before taking
        // the message that brings the loan back.
        //
        // In the queue first, then the loan given back, if there is still
        // nothing here, under the channel's lock: a message put here
        // before keeps the loan, and one put here after finds this thread
        // in the queue and lends again. Given back before joining, as it
        // was, a server that lost its CPU in between to busier, more
        // important threads was in no queue for the next call to lend to:
        // it never ran again, and its caller waited for ever (threadcheck
        // under emulation, TheTaaJ's lend-race-1).
        let queue = &end.shared.readable[end.end];
        let joined = serving && empty() && crate::threads::served();
        if joined {
            queue.join();
        }
        // The loan given back - after a deferred wake-up (K251), with
        // interrupts off (`wake_and_wait`'s `between`): given back with
        // its caller still asleep, a server could lose its CPU to anything
        // between the two priorities, and keep its caller waiting with it.
        let ready_to_wait = || {
            if joined {
                let state = end.shared.state.lock();
                if matches!(state.peek(end.end), Ok(None)) && !state.waiting[end.end].as_ref().is_some_and(|w| w.delivered.is_some()) {
                    crate::threads::give_back();
                }
            }
            crate::tracing::point(abi::trace::kind::IPC, abi::trace::ipc::WAITING);
        };
        // What this waits on, for the dump (cmake-hang-1): `end` is held
        // for the whole call, longer than the note.
        let _noted = {
            use kernel64::waitnote::{Call, Kind, Note};
            let mut note = Note::new(if serving { Call::Receive } else { Call::Answer });
            note.add(noted_end(Kind::Channel, handle, end));
            crate::threads::note_wait(note)
        };
        let waited = match (deadline, deferred.take()) {
            (None, Some(deferred)) => {
                let between = || {
                    crate::tracing::point(abi::trace::kind::IPC, abi::trace::ipc::WOKEN);
                    ready_to_wait();
                };
                if deferred.wake_and_wait(queue, between, &empty) {
                    Ok(())
                } else {
                    Err(Error::Interrupted)
                }
            }
            (None, None) => {
                ready_to_wait();
                if queue.wait_while(&empty) {
                    Ok(())
                } else {
                    Err(Error::Interrupted)
                }
            }
            // A wait with a deadline: the wake-up made first, as before.
            (Some(_), deferred) => {
                drop(deferred);
                ready_to_wait();
                match wait_until(&[queue], deadline, &empty) {
                    crate::threads::Waited::Done => Ok(()),
                    crate::threads::Waited::Interrupted => Err(Error::Interrupted),
                    crate::threads::Waited::TimedOut => Err(Error::TimedOut),
                }
            }
        };
        if joined {
            queue.leave(); // a wait that found something at once never left it
        }
        if mine {
            // Ours taken back - with its message if one was copied in. A
            // copy under way is let finish: its message must not be lost.
            loop {
                let mut state = end.shared.state.lock();
                match state.waiting[end.end].as_ref() {
                    Some(w) if w.busy => {
                        drop(state);
                        // A pause first: a yield with nobody else to run
                        // returns at once (ipc-direct-1), and the lock is
                        // the copier's to take.
                        core::hint::spin_loop();
                        crate::threads::yield_now();
                    }
                    Some(w) if w.delivered.is_some() => {
                        let Some(Waiting { delivered, priority: sender, client, installed, inline, words, .. }) = state.waiting[end.end].take() else { unreachable!("just seen") };
                        drop(state);
                        let length = delivered.unwrap_or(0);
                        // A message delivered into words (K251): into the
                        // registers, or written to the buffer here, in this
                        // process's own memory. A buffer that cannot take
                        // it even after a wait for its page gives the
                        // error, and the message is put back first in the
                        // inbox for the next receive - as a queued one
                        // stays - charged to this receiver.
                        if inline {
                            if let Some(out) = regs.as_deref_mut() {
                                *out = words;
                            } else {
                                let mut bytes = [0u8; abi::regs::MAX as usize];
                                let n = abi::regs::unpack(&words, length, &mut bytes);
                                let written = process::copy_to_user(buffer, &bytes[..n]).or_else(|_| {
                                    process::check_writable_waiting(buffer, n as u64)?;
                                    process::copy_to_user(buffer, &bytes[..n])
                                });
                                if let Err(error) = written {
                                    put_back(process, end, &bytes[..n], sender, client);
                                    return Err(error);
                                }
                            }
                        }
                        // Served at its sender's priority, as a queued
                        // message is (K65) - with no lock held.
                        if serving {
                            crate::threads::serve_at(sender, client);
                        }
                        end.shared.writable_now(peer(end.end));
                        // Handles a sender put in this process's table
                        // with the message (K251): their numbers, as a
                        // queued receive writes them last.
                        let count = installed.as_ref().map_or(0, |installed| installed.count);
                        if let Some(installed) = installed {
                            let mut bytes = [0u8; CARRIED_MAX * 8];
                            for (n, number) in installed.numbers[..count].iter().enumerate() {
                                bytes[n * 8..n * 8 + 8].copy_from_slice(&number.to_ne_bytes());
                            }
                            // Written last, as a queued receive does. A page
                            // that needs waiting for (a frame, its pager)
                            // is waited for, with no lock held, and the
                            // numbers written again. If they still cannot be
                            // (the program made its buffer unwritable while
                            // it waited), the handles are closed, as the
                            // program would close them: it never learns
                            // their numbers. By number - a slot reused
                            // meanwhile has another generation, and is not
                            // closed.
                            let numbers = &bytes[..count * 8];
                            let written = process::copy_to_user(handles, numbers).or_else(|_| {
                                process::check_writable_waiting(handles, numbers.len() as u64)?;
                                process::copy_to_user(handles, numbers)
                            });
                            if let Err(error) = written {
                                for &number in &installed.numbers[..count] {
                                    let _ = close(number);
                                }
                                return Err(error);
                            }
                        }
                        crate::tracing::point(abi::trace::kind::RECEIVE, length);
                        return Ok(length | (count as u64) << 32);
                    }
                    _ => {
                        state.waiting[end.end] = None;
                        break;
                    }
                }
            }
        }
        waited?;

        let mut table = process.handles.lock();
        let mut state = end.shared.state.lock();
        // Someone else holding this end may have taken it meanwhile (and
        // the loan its wake-up came with is given back above).
        // A stream's data message longer than the buffer: as much of it
        // as fits (pipe-capacity-1, Channel::receive_up_to).
        let up_to = capacity.min(abi::MESSAGE_MAX) as usize;
        let Some((length, count)) = state.peek_up_to(end.end, up_to)? else { continue 'receive };
        if length as u64 > capacity || count as u64 > handle_capacity {
            return Err(Error::BufferTooSmall);
        }
        // Never a wait here, with these locks held (interrupts off): a
        // page that needs one - no frame left on the machine (K86), or
        // its pager asked (K88) - is waited for with the locks let go,
        // and the message looked at again. Nothing is taken until then.
        // (Into registers, K251: no memory to wait for.)
        if regs.is_none() && (!process::writable_now(buffer, length as u64)? || !process::writable_now(handles, count as u64 * 8)?) {
            drop(state);
            drop(table);
            process::check_writable_waiting(buffer, length as u64)?;
            process::check_writable_waiting(handles, count as u64 * 8)?;
            continue 'receive;
        }
        if table.room() < count {
            return Err(Error::TooManyHandles);
        }
        // Nothing can fail now: take the message, install its handles.
        let message = state.receive_up_to(end.end, up_to).expect("peeked");
        // Room for one more, if there is (`Channel::can_send`, as
        // `Waitable::Writable` asks): only then is anyone woken who
        // waits to send to this end (K64). A part of a stream's message
        // taken (pipe-capacity-1) leaves the rest queued, and rarely
        // makes a message's room: a writer woken by each read of a byte
        // was scheduled on another CPU, found no room (its wait looks at
        // `Waitable::ready` again, in the kernel) and slept again - one
        // wake-up and trip through the scheduler for each byte read, its
        // look taking the channel's lock from the reader. clib's 1 MB
        // record read a byte at a time took 115 s of its alarm's 120 so
        // on AArch64 with 2 CPUs (stack-night-3's S: aarch64-keys,
        // -imaged, -tcc); 86 s without the wake-ups.
        let room = !matches!(state.can_send(peer(end.end)), Err(Error::QueueFull));
        drop(state);
        let (sender, client) = (message.priority, message.client);
        end.shared.carried.fetch_sub(ends_in(&message.handles), Ordering::Relaxed);
        if room {
            end.shared.writable_now(peer(end.end));
        }
        // Their numbers on the stack (K251): no Vec.
        let mut numbers = [0u8; CARRIED_MAX * 8];
        for (n, (object, rights)) in message.handles.into_iter().enumerate() {
            let number = table.insert(object, rights).expect("room checked");
            numbers[n * 8..n * 8 + 8].copy_from_slice(&number.to_ne_bytes());
        }
        drop(table);
        // Served at its sender's priority, if that is more important
        // than this thread's own (K65) - with no lock held.
        if serving {
            crate::threads::serve_at(sender, client);
        }
        if let Some(out) = regs {
            *out = abi::regs::pack(&message.data);
            crate::tracing::point(abi::trace::kind::RECEIVE, length as u64);
            return Ok(length as u64);
        }
        // Taken: copied now, whatever it takes. A page of a file's shared
        // object (j79-shared-1) its pager took back since the look above
        // is brought in again and the copy tried again - the message is
        // not lost for a copy that only had to wait (the second review).
        // Only an address that is no writable memory at all fails.
        copy_to_user_waiting(buffer, &message.data)?;
        copy_to_user_waiting(handles, &numbers[..count * 8])?;
        crate::tracing::point(abi::trace::kind::RECEIVE, length as u64);
        return Ok(length as u64 | (count as u64) << 32);
    }
}

/// `process::copy_to_user`, again after each wait for the pages
/// (`check_writable_waiting`) while that wait succeeds: for a copy whose
/// source can no longer be put back. Each round needs another to have
/// taken a page back meanwhile; an address that is not writable memory
/// fails the wait, and so the copy. Bounded all the same (COPY_ROUNDS),
/// so that no kernel loop rests on a pager's good behaviour.
fn copy_to_user_waiting(pointer: u64, bytes: &[u8]) -> Result<(), Error> {
    let mut rounds = 0;
    loop {
        match process::copy_to_user(pointer, bytes) {
            Ok(()) => return Ok(()),
            Err(error) if rounds >= COPY_ROUNDS => return Err(error),
            Err(error) => {
                rounds += 1;
                process::check_writable_waiting(pointer, bytes.len() as u64).map_err(|_| error)?;
            }
        }
    }
}

/// `copy_to_user_waiting`'s most rounds: each is already up to
/// `user_pages`' own tries, each a pager's take in between.
const COPY_ROUNDS: u32 = 64;

pub fn close(handle: Handle) -> Result<u64, Error> {
    let process = me()?;
    let (object, rights) = process.handles.lock().remove(handle)?;
    // A debugger letting go of what it debugs (debug.rs): detached once
    // it holds no handle with DEBUG to it.
    if let Object::Process(target) = &object {
        if rights.contains(Rights(rights::DEBUG)) {
            crate::debug::closed(target, &process);
        }
    }
    drop(object); // outside the table's lock: closing may wake and bury
    Ok(0)
}

pub fn duplicate(handle: Handle, rights: u64) -> Result<u64, Error> {
    let rights = u32::try_from(rights).ok().filter(|r| r & !abi::rights::KNOWN == 0).ok_or(Error::InvalidArgument)?;
    me()?.handles.lock().duplicate_as(handle, Rights(rights), held_as)
}

/// What a copy of a handle to `object` with `rights` holds (HANDLE_DUPLICATE):
/// the object, but for a swap object without READ - its pager's handle,
/// which holds it weakly (`Object::PagerMemory`, swap-restart-1). Only
/// swap objects: what else is handed on without READ (a buffer to fill,
/// say) may be read by the kernel or a device through it, and is not
/// changed.
fn held_as(object: &Object, rights: Rights) -> Object {
    match object {
        // A clean object's too (J29 part 2): the file service supplies
        // its pages through such a handle, which does not keep it alive.
        Object::Memory(memory) if !rights.contains(Rights(rights::READ)) && memory.pager().is_some_and(|paged| paged.swap || paged.clean) => {
            Object::PagerMemory(Arc::downgrade(memory))
        }
        other => other.clone(),
    }
}

/// The memory object a handle's object is, for the calls a pager makes
/// on it - a Memory, or a pager's handle while its object lives
/// (PeerClosed once it has gone: its program and every mapping with it).
fn pager_side(object: &Object) -> Result<Arc<MemoryObject>, Error> {
    match object {
        Object::Memory(object) => Ok(Arc::clone(object)),
        Object::PagerMemory(object) => object.upgrade().ok_or(Error::PeerClosed),
        _ => Err(Error::WrongType),
    }
}

/// The paged object behind `handle` for its pager's calls
/// (MEMORY_SUPPLY): WRITE needed, and for a FILE object (j79-shared-1)
/// `rights::PAGER` too - which only the handle MEMORY_PAGED returned has,
/// and whatever copies of it its maker made with it. A program given a
/// handle to map a file's shared object (with READ, maybe WRITE, never
/// PAGER) cannot answer its pages, lose them for other programs' touches,
/// or write or take them: AccessDenied.
fn pager_of(handle: Handle) -> Result<Arc<MemoryObject>, Error> {
    let process = me()?;
    let handles = process.handles.lock();
    let object = pager_side(handles.get(handle, Rights(rights::WRITE))?)?;
    if object.pager().is_some_and(|paged| paged.file) && handles.get(handle, Rights(rights::PAGER)).is_err() {
        return Err(Error::AccessDenied);
    }
    Ok(object)
}

pub fn interrupt_wait(handle: Handle) -> Result<u64, Error> {
    let hold = match process::current().ok_or(Error::InvalidHandle)?.handles.lock().get(handle, Rights(rights::RECEIVE))? {
        Object::Interrupt(hold) => Arc::clone(hold),
        _ => return Err(Error::WrongType),
    };
    hold.wait().ok_or(Error::Interrupted)
}

pub fn ioports_enable(handle: Handle) -> Result<u64, Error> {
    let process = me()?;
    let ports = match process.handles.lock().get(handle, Rights(0))? {
        Object::IoPorts(ports) => ports.clone(),
        _ => return Err(Error::WrongType),
    };
    let mut map = process.io_ports.lock();
    if !map.allow(ports.clone()) {
        return Err(Error::InvalidArgument);
    }
    process.granted_io_ports();
    // This process is running: load the change now, not at the next switch.
    arch::set_io_bitmap(&map);
    drop(map);
    // Where ports are memory (AArch64, K207), the pages of these mapped:
    // the answer is where port 0 would be, for the program's `port`
    // functions. On a PC, 0: the bitmap is all - the 32-bit PC's too
    // (K175, k175-5b-2: its TSS's bitmap, arch/x86/gdt.rs).
    if cfg!(any(target_arch = "x86_64", target_arch = "x86")) {
        Ok(0)
    } else {
        process::map_ports(ports)
    }
}

/// Starts one of the programs built into the kernel image, giving it
/// startup handles taken from the caller.
pub fn spawn(launcher: Handle, name: u64, name_length: u64, pairs: u64, count: u64, argument: u64) -> Result<u64, Error> {
    spawn_from(launcher, None, name, name_length, pairs, count, argument, None)
}

/// Starts a program from an ELF file in the memory object `image`. The
/// rest of the arguments are in user memory, at `request`.
pub fn spawn_image(launcher: Handle, image: Handle, request: u64) -> Result<u64, Error> {
    let words = handles_from_user(request, abi::SPAWN_REQUEST_WORDS as u64)?;
    spawn_from(launcher, Some(image), words[0], words[1], words[2], words[3], words[4], None)
}

/// PROCESS_PREPARE (J57). With no launcher, image or request: a ticket -
/// a handle to the caller's own process, with no right but TRANSFER,
/// which it sends with its exec request to init, so that init can name
/// it here. Otherwise init's half: as PROCESS_SPAWN_IMAGE (or
/// PROCESS_SPAWN, for an image of 0), the request one word longer - the
/// handle of the process to prepare for (a ticket) - and the program
/// loaded as that process's next self: its pid, its account. Returns a
/// handle to the Prepared, for init to send back; only that process can
/// exec it (PROCESS_EXEC).
pub fn prepare(launcher: Handle, image: Handle, request: u64) -> Result<u64, Error> {
    let process = me()?;
    if launcher == 0 && image == 0 && request == 0 {
        // Its own record, kept alive while the ticket is held (by init,
        // until it prepares): that is all a ticket holds.
        let ticket = Object::ExecTicket(Arc::clone(&process));
        return process.handles.lock().insert(ticket, Rights(rights::TRANSFER | rights::DUPLICATE));
    }
    let words = handles_from_user(request, abi::EXEC_REQUEST_WORDS as u64)?;
    // Only a ticket (Track A's review): a process handle - a parent's to
    // its child - would let anyone who holds one make init prepare in
    // that process's name, charging its account.
    let requester = {
        let table = process.handles.lock();
        let held = match table.get(words[abi::SPAWN_REQUEST_WORDS], Rights(0))? {
            Object::ExecTicket(requester) => kernel64::exec::Held::Ticket(Arc::clone(requester)),
            Object::Process(requester) => kernel64::exec::Held::Process(Arc::clone(requester)),
            _ => kernel64::exec::Held::Other,
        };
        kernel64::exec::ticket(held)?
    };
    // Running, and not already being moved: an exec that ends it, or an
    // end, has its own way.
    if !requester.running() {
        return Err(Error::InvalidArgument);
    }
    let image = (image != 0).then_some(image);
    spawn_from(launcher, image, words[0], words[1], words[2], words[3], words[4], Some(requester))
}

fn spawn_from(
    launcher: Handle,
    image: Option<Handle>,
    name: u64,
    name_length: u64,
    pairs: u64,
    count: u64,
    argument: u64,
    // J57: the process this is the next self of (PROCESS_PREPARE), or
    // None for a new process.
    exec_for: Option<Arc<process::Process>>,
) -> Result<u64, Error> {
    // Started stopped, for its starter to debug (debug.rs, `entry`).
    let stopped = count & abi::SPAWN_STOPPED != 0;
    // A system process (K45), never stopped by job control: only a
    // system process may start one (checked below, once the caller is).
    let system = count & abi::SPAWN_SYSTEM != 0;
    let count = count & !(abi::SPAWN_STOPPED | abi::SPAWN_SYSTEM);
    if name_length > abi::PROGRAM_NAME_MAX || count > abi::SPAWN_HANDLES_MAX {
        return Err(Error::InvalidArgument);
    }
    let name = process::copy_from_user(name, name_length)?;
    let pairs: Vec<(Handle, Rights)> = handles_from_user(pairs, count * 2)?
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u32::try_from(pair[1]).map(|rights| (pair[0], Rights(rights))))
        .collect::<Result<_, _>>()
        .map_err(|_| Error::InvalidArgument)?;
    let process = me()?;
    if system && !process.is_system() {
        return Err(Error::AccessDenied);
    }

    // 1. Every check, before anything changes.
    {
        let table = process.handles.lock();
        if !matches!(table.get(launcher, Rights(0))?, Object::Launcher) {
            return Err(Error::WrongType);
        }
        for &(handle, wanted) in &pairs {
            let held = table.rights(handle)?;
            if !held.contains(Rights(rights::TRANSFER)) || !held.contains(wanted) {
                return Err(Error::AccessDenied);
            }
        }
        if table.room() + pairs.len() < 1 {
            return Err(Error::TooManyHandles);
        }
    }
    // The group it goes in (K100, sched-18): the one handed over with
    // it, or beside its starter.
    let group = match argument & abi::startup::GROUP != 0 {
        true => {
            let &(handle, _) = pairs.last().ok_or(Error::InvalidArgument)?;
            match process.handles.lock().get(handle, Rights(0))? {
                Object::SchedGroup(group) => kernel64::sched::Group::within(group),
                _ => return Err(Error::WrongType),
            }
        }
        false => process.sched_group().sibling(),
    };
    // Counted against its starter while it runs (K103): refused at the
    // limit, before anything is loaded.
    // An exec's next self is no new process: nothing counted (J57).
    let started = match exec_for {
        Some(_) => None,
        None => Some(account::Charge::take(&process.account, account::Object::Processes, 1).ok_or(Error::OutOfMemory)?),
    };
    // The limit after an exec (J57, "the one rule"): the smaller of the
    // file maker's (below) and the requester's now - which holds any
    // limit put on it from outside.
    let mut exec_limit = exec_for.as_ref().map(|requester| requester.account.limit());
    let name = core::str::from_utf8(&name).ok().filter(|name| !name.is_empty());
    // The file: built in, or in the caller's memory object.
    //
    // A program from the disk is read where it is, out of the object's
    // pages, when nobody but the caller can change them: no mapping of
    // the object and no other handle to it, anywhere. Each of those
    // holds a reference, so the object's count is then exactly two -
    // the caller's handle and the `Arc` taken here - and the caller is
    // in this call, unable to make another. Otherwise it is copied
    // first, into fresh frames, so that what is checked is what runs.
    // Either way nothing goes through the kernel's heap, which never
    // gives memory back: a 40 MB program would leave it 40 MB bigger.
    // The priority of whoever made the program file's object, if a
    // program did (below).
    let mut inherited = None;
    // With no frame left for it, the load is tried again as frames are
    // freed, while a memory manager chooses whom to end (K86's rest) -
    // as a program's own touch waits. Nothing is held meanwhile: no lock,
    // and nothing loaded (a failed load gives back what it took).
    let image = match image {
        None => None,
        Some(image) => {
            let object = match process.handles.lock().get(image, Rights(rights::READ))? {
                Object::Memory(object) => Arc::clone(object),
                _ => return Err(Error::WrongType),
            };
            // A paged object only if clean (J29 part 2), or an alias of
            // one: sealed, its pages read as they are touched.
            if !object.owned() || (object.pager().is_some() && !object.is_clean()) || object.size() > abi::PROGRAM_IMAGE_MAX {
                return Err(Error::InvalidArgument);
            }
            let program = name.ok_or(Error::InvalidArgument)?;
            // The limit of whoever made the file's object: the program
            // that asked for this one (process::load_limited says why).
            let limit = object.account().map(|account| account.limit());
            if let (Some(exec), Some(limit)) = (exec_limit.as_mut(), limit) {
                *exec = (*exec).min(limit);
            }
            inherited = object.maker_priority();
            Some((object, program, limit))
        }
    };
    let built_in = match image {
        None => Some(name.and_then(crate::programs::find).ok_or(Error::NotFound)?),
        Some(_) => None,
    };
    let loaded = crate::pressure::retry_for_memory(
        || match (&image, built_in) {
            (None, Some((program, file))) => match &exec_for {
                Some(requester) => process::load_limited_as(program, file, None, requester),
                None => process::load(program, file),
            },
            (Some((object, program, limit)), _) => {
                let (program, limit) = (*program, *limit);
                // Sealed, nobody can change it (J58), and its read-only
                // pages are shared (J29). Otherwise held only here and by
                // the caller, whose threads wait in this call, it is read
                // as it is; held anywhere else, it is copied first. (The
                // count is 2 with `image` holding the Arc, as before.)
                match &exec_for {
                    Some(requester) if object.sealed() => process::load_sealed_as(program, object, limit, requester),
                    Some(requester) if Arc::strong_count(object) == 2 => process::load_limited_as(program, &**object, limit, requester),
                    Some(requester) => {
                        let copy = object.copy().ok_or(process::LoadError::OutOfMemory)?;
                        process::load_limited_as(program, &copy, limit, requester)
                    }
                    None if object.sealed() => process::load_sealed(program, object, limit),
                    None if Arc::strong_count(object) == 2 => process::load_limited(program, &**object, limit),
                    None => {
                        let copy = object.copy().ok_or(process::LoadError::OutOfMemory)?;
                        process::load_limited(program, &copy, limit)
                    }
                }
            }
            (None, None) => unreachable!("a built-in program was found above"),
        },
        |error| matches!(error, process::LoadError::OutOfMemory),
    );

    // 2. Loading can still fail - a bad file, out of memory - so it comes
    //    before the handles move. The table is not locked meanwhile: only
    //    this process's own thread changes it, and it is here.
    let loaded = loaded.map_err(|error| match error {
        process::LoadError::Elf(_) => Error::NotExecutable,
        // A paged program file's page that could not be read (J29 part
        // 2): its pager's answer, or the wait cut short.
        process::LoadError::Unread(error) => error,
        process::LoadError::OutOfMemory => Error::OutOfMemory,
        process::LoadError::OverLimit => {
            kprintln!(
                "[process] {} {:?}: the program is bigger than the memory limit ({} MiB)",
                process.pid,
                process.name,
                (process.account.limit() * kernel64::memory::addr::PAGE_SIZE) >> 20
            );
            Error::OutOfMemory
        }
    })?;

    // The child holds its count in its starter's account until it ends.
    // (An exec's next self takes the requester's at the exec, j57-4.)
    *loaded.started_by.lock() = started;
    loaded.set_sched_group(group);
    if system {
        loaded.mark_system();
    }

    // A child takes the priority of the one who asked for it - its
    // `nice` (K190, journal entry 130) - the way it takes its memory
    // limit: from whoever made the program file's object, not from init,
    // which loads every program. Never above the child's own ceiling (0):
    // a program at nice 10 starts its children at 10, but the shell, whom
    // init puts at -5, does not start everything at -5.
    if let Some(priority) = inherited {
        loaded.set_sched_priority(priority.clamp(loaded.sched_ceiling(), abi::sched::LOWEST));
    }

    // 3. Nothing fails from here on.
    let mut table = process.handles.lock();
    let handles: Vec<Handle> = pairs.iter().map(|&(h, _)| h).collect();
    let moved = table.remove_all(&handles, Rights(rights::TRANSFER), |_| true)?;
    let mut given: Vec<(Object, Rights)> = moved.into_iter().zip(&pairs).map(|((object, _), &(_, wanted))| (object, wanted)).collect();
    // The group it is put in (startup::GROUP, the last handle) is kept
    // without WRITE (k100-weight-1): a program is never handed the power
    // to weigh up the group it runs in against its fellows, whatever
    // its starter asked for.
    if argument & abi::startup::GROUP != 0 {
        if let Some((_, held)) = given.last_mut() {
            *held = Rights(held.0 & !rights::WRITE);
        }
    }
    // J57: made ready, parked, and handed to init to send back. TRANSFER
    // only: init passes it on; only the requester can use it. An exec is
    // never started stopped: its stopping is the debugger's at the old
    // self's (debug::detach, called by exec).
    if let (Some(requester), Some(limit)) = (exec_for, exec_limit) {
        let prepared = process::prepare(loaded, &requester, given, argument, limit);
        kprintln!("[process] {} {:?}: an exec prepared ({:?})", requester.pid, requester.name, prepared.process().name);
        return table.insert(Object::Prepared(Arc::new(prepared)), Rights(rights::TRANSFER));
    }
    if stopped {
        crate::debug::stop_at_entry(&loaded, loaded.entry());
    }
    process::start(&loaded, given, argument);
    // The handle lets its holder wait for the process, end it, and debug
    // it (K142); and pass it on (the shell's `run` relies on it), so that
    // whoever asked for the program can do all three; and copy it - init
    // keeps a copy of each service's with keeper (K147), for an init
    // started again to adopt the service.
    table.insert(Object::Process(Arc::clone(&loaded)), Rights(rights::DUPLICATE | rights::TRANSFER | rights::KILL | rights::DEBUG))
}

/// PROCESS_EXEC (J57): the caller becomes the prepared process; does not
/// return on success. The handle is taken whatever happens, once it is
/// a Prepared (j57-5: so libc never closes a handle number after the
/// call, which another thread could have been given meanwhile): if the
/// exec is refused (AccessDenied: not this process's) or cannot begin
/// (Interrupted), the prepared record is given up. Not a Prepared:
/// WrongType, the handle left alone.
pub fn exec(prepared: Handle, blocked: u64, kept: u64) -> Result<u64, Error> {
    let process = me()?;
    let held = {
        let mut table = process.handles.lock();
        if !matches!(table.get(prepared, Rights(0))?, Object::Prepared(_)) {
            return Err(Error::WrongType);
        }
        match table.remove(prepared)? {
            (Object::Prepared(held), _) => held,
            _ => unreachable!("checked above, under the same lock"),
        }
    };
    if !held.is_for(&process.now()) {
        drop(process);
        drop(held); // given up, outside every lock
        return Err(Error::AccessDenied);
    }
    drop(process);
    Err(process::exec(held, blocked, kept))
}

/// SCHED_SET's and SCHED_GET's target process: this one (`id` 0), or
/// the one `id` names - with KILL for setting, as whoever started it
/// holds: who may end a process may as well say when it runs.
fn sched_process(id: Handle, setting: bool) -> Result<Arc<process::Process>, Error> {
    if id == 0 {
        return me();
    }
    let needed = if setting { Rights(rights::KILL) } else { Rights(0) };
    match me()?.handles.lock().get(id, needed)? {
        Object::Process(target) => Ok(Arc::clone(target)),
        _ => Err(Error::WrongType),
    }
}

/// SCHED_SET/SCHED_GET's target thread: the calling one (`id` 0) or one
/// of this process's own.
/// THREAD_INTERRUPT (J59): thread `id` of this process stops its wait -
/// now if it waits (woken, it finds itself asked and gives up), else at
/// its next. Only this process's threads: one program cannot cut short
/// another's.
pub fn thread_interrupt(id: u64) -> Result<u64, Error> {
    let process = me()?;
    if !process.thread_ids().contains(&id) {
        return Err(Error::NotFound);
    }
    // Asked first, then woken: a wait that has begun finds the request
    // when it wakes; one about to begin finds it before it sleeps
    // (threads.rs, rule 2: it announces itself, then looks).
    process.ask_interrupt(id);
    crate::threads::wake(id);
    Ok(0)
}

fn sched_thread(id: u64) -> Result<kernel64::sched::ThreadId, Error> {
    if id == 0 {
        return Ok(crate::threads::current());
    }
    if me()?.thread_ids().contains(&id) { Ok(id) } else { Err(Error::NotFound) }
}

/// The CPUs there are and online (K256), one bit each, of the first 64:
/// an affinity naming none of them is refused, and one read back names
/// only these.
fn cpus_there() -> u64 {
    crate::threads::online_cpus().iter().take_while(|&cpu| cpu < 64).fold(0, |mask, cpu| mask | 1 << cpu)
}

/// An affinity limited to the CPUs there are; InvalidArgument if it
/// names none of them.
fn sched_affinity(value: u64) -> Result<u64, Error> {
    let there = cpus_there();
    if value & there == 0 { Err(Error::InvalidArgument) } else { Ok(value & there) }
}

/// SCHED_SET (journal entry 124): a thread's or a process's priority or
/// CPUs, or a process's ceiling. Nothing more important than the
/// caller's own ceiling can be given, to anyone: a program cannot start
/// a child and make it more important than itself is allowed to be.
pub fn sched_set(target: u64, id: u64, what: u64, value: u64) -> Result<u64, Error> {
    use abi::sched;
    let ceiling = me()?.sched_ceiling();
    let priority = |value: u64| {
        let priority = sched::priority(value);
        // abi's rule, which libc's posix_spawn asks before it starts a
        // child (spawn-sched-1): one rule, in one place.
        if sched::within_ceiling(priority, ceiling) { Ok(priority) } else { Err(Error::AccessDenied) }
    };
    match (target, what) {
        (sched::THREAD, sched::PRIORITY) => {
            let (thread, priority) = (sched_thread(id)?, priority(value)?);
            crate::threads::set_priority(thread, priority);
        }
        (sched::THREAD, sched::AFFINITY) => {
            let (thread, affinity) = (sched_thread(id)?, sched_affinity(value)?);
            crate::threads::set_affinity(thread, affinity);
        }
        (sched::PROCESS, sched::PRIORITY) => {
            let (process, priority) = (sched_process(id, true)?, priority(value)?);
            process.set_sched_priority(priority);
            for thread in process.thread_ids() {
                crate::threads::set_priority(thread, priority);
            }
        }
        (sched::PROCESS, sched::AFFINITY) => {
            let (process, affinity) = (sched_process(id, true)?, sched_affinity(value)?);
            process.set_sched_affinity(affinity);
            for thread in process.thread_ids() {
                crate::threads::set_affinity(thread, affinity);
            }
        }
        (sched::PROCESS, sched::CEILING) => {
            let (process, ceiling) = (sched_process(id, true)?, priority(value)?);
            process.set_sched_ceiling(ceiling);
        }
        // SCHED_FIFO or SCHED_RR (K253, k45-k253-1): 1 or 0, nothing else.
        // No ceiling to it: it orders a thread only among the threads of
        // its own priority, which the ceiling already let it have.
        (sched::THREAD, sched::FIFO) if value <= 1 => {
            crate::threads::set_fifo(sched_thread(id)?, value == 1);
        }
        (sched::PROCESS, sched::FIFO) if value <= 1 => {
            let process = sched_process(id, true)?;
            process.set_sched_fifo(value == 1);
            for thread in process.thread_ids() {
                crate::threads::set_fifo(thread, value == 1);
            }
        }
        _ => return Err(Error::InvalidArgument),
    }
    Ok(0)
}

/// call::JOB_TERMINAL (K45's SIGTTOU, k45-k253-1, k45-2): a job's word
/// at its terminal (abi::job_terminal), kept on its group of processes.
/// SET, SIGNAL and APART on a group handle with KILL - the shell's own copy of
/// its job's group: the copies its programs are handed are made without
/// KILL, so none of them can bring its job to the front or signal its
/// job. GET on SELF or a process held with KILL (the words around it,
/// together), or on a group (its own). CHECK on SELF: SIGTTOU sent as
/// `kernel64::job::terminal_check` says, and its answer.
pub fn job_terminal(handle: u64, op: u64, value: u64) -> Result<u64, Error> {
    use abi::job_terminal::{APART, CHECK, GET, SET, SIGNAL};
    let me = me()?;
    let own = handle == abi::signal::SELF;
    let group = |handle: u64, wanted: u32| -> Result<Arc<kernel64::sched::Group>, Error> {
        match me.handles.lock().get(handle as Handle, Rights(wanted))? {
            Object::SchedGroup(group) => Ok(Arc::clone(group)),
            _ => Err(Error::WrongType),
        }
    };
    match op {
        SET if !own && value & !abi::job_terminal::ALL == 0 => {
            process::job_terminal_set(&me, &group(handle, rights::KILL)?, value);
            Ok(0)
        }
        // How many it reached (k45-tty-1's review); signal 0 counts only.
        // Not into a group made apart inside it (APART), but SIGCONT, SIGKILL.
        SIGNAL if !own && value <= abi::signal::MAX => Ok(process::signal_job(&*group(handle, rights::KILL)?, abi::signal::Info::user(value, me.pid))),
        // A process group of its own (round2-fixes-1): its maker's, KILL.
        APART if !own && value == 0 => {
            group(handle, rights::KILL)?.set_apart();
            Ok(0)
        }
        GET if own => Ok(me.job_terminal()),
        GET => {
            let object = me.handles.lock().get(handle as Handle, Rights(0))?.clone();
            match object {
                Object::SchedGroup(group) => Ok(group.terminal.word()),
                Object::Process(_) => Ok(signal_target(&me, handle as Handle)?.job_terminal()),
                _ => Err(Error::WrongType),
            }
        }
        CHECK if own => process::job_terminal_check(&me, value),
        _ => Err(Error::InvalidArgument),
    }
}

/// call::SCHED_AFFINITY (K258): a thread's or a process's CPUs as a
/// program's buffer of bits, past the first 64. The buffer is read once,
/// through the usual copy, and only as much of it as the kernel has CPUs
/// for (abi::sched::AFFINITY_BYTES): a longer one's other bits name CPUs
/// there cannot be, ignored as those not there now are.
pub fn sched_affinity_call(target: u64, id: u64, op: u64, buffer: u64, length: u64) -> Result<u64, Error> {
    use abi::sched;
    use kernel64::smp::{affinity_from_program, CpuSet, SET_BYTES};
    // On 32 bits (K175) the kernel has 32 CPUs at most, a program's
    // buffer room for 256: the set is read from its first SET_BYTES, and
    // written with zeros past them (CpuSet's bytes).
    #[cfg(target_pointer_width = "64")]
    const _: () = assert!(SET_BYTES as u64 == sched::AFFINITY_BYTES);
    #[cfg(target_pointer_width = "32")]
    const _: () = assert!((SET_BYTES as u64) < sched::AFFINITY_BYTES);
    // A length, not an index: nothing is looked up by it (K278).
    let used = length.min(sched::AFFINITY_BYTES) as usize;
    let cpus = crate::threads::cpus();
    match op {
        sched::AFFINITY_SET => {
            let bytes = process::copy_from_user(buffer, used as u64)?;
            let affinity = affinity_from_program(&bytes, cpus)?;
            match target {
                sched::THREAD => {
                    crate::threads::set_affinity_set(sched_thread(id)?, affinity);
                }
                sched::PROCESS => {
                    let process = sched_process(id, true)?;
                    process.set_sched_affinity_set(affinity);
                    for thread in process.thread_ids() {
                        crate::threads::set_affinity_set(thread, affinity);
                    }
                }
                _ => return Err(Error::InvalidArgument),
            }
        }
        sched::AFFINITY_GET => {
            let affinity: CpuSet = match target {
                sched::THREAD => crate::threads::affinity_set(sched_thread(id)?).ok_or(Error::NotFound)?,
                sched::PROCESS => sched_process(id, false)?.sched_affinity_set(),
                _ => return Err(Error::InvalidArgument),
            };
            // "Any CPU" is kept as every bit; a program sees real ones,
            // all of them or none: a short buffer is refused, not cut.
            let mut bytes = alloc::vec![0u8; used];
            kernel64::smp::affinity_to_program(&affinity, cpus, &mut bytes)?;
            process::copy_to_user(buffer, &bytes)?;
        }
        _ => return Err(Error::InvalidArgument),
    }
    Ok(used as u64)
}

/// The longest period a scheduling context may have: ten seconds. (A
/// longer one would let a thread run its whole budget and then stop for
/// as long - nothing a period is for.)
const LONGEST_PERIOD: u64 = 10_000_000_000;

/// call::SCHED_CONTEXT_CREATE (K97): a scheduling context of `level`'s
/// priority, `capacity` nanoseconds in each `period` - for whoever may
/// give that priority (its ceiling, as SCHED_SET). It may then hand
/// the context to others, as any handle; a program can make none more
/// important than it could already run at, so a context only ever
/// limits, never raises (whoever has a better ceiling makes those). A
/// capacity of the whole period is no limit: a priority alone.
pub fn sched_context_create(level: u64, capacity: u64, period: u64) -> Result<u64, Error> {
    let process = me()?;
    let priority = abi::sched::priority(level);
    if priority < process.sched_ceiling() {
        return Err(Error::AccessDenied);
    }
    if level > abi::sched::level(abi::sched::LOWEST) || period == 0 || period > LONGEST_PERIOD || capacity == 0 || capacity > period {
        return Err(Error::InvalidArgument);
    }
    let context = kernel64::policy::SchedContext::new(priority as i8, capacity, period, crate::threads::now_ns());
    let handle = process.handles.lock().insert(Object::SchedContext(Arc::new(context)), Rights(rights::TRANSFER))?;
    Ok(handle as u64)
}

/// call::SCHED_GROUP_CREATE (K100, sched-18): a group of processes,
/// inside the group `parent` names, or (0) beside the caller in its own
/// group. A group gives no more CPU than its parent's share: making one
/// only splits what its maker could already have, so it needs no right
/// but holding the parent.
///
/// WRITE (k100-weight-1: setting its weight, SCHED_GROUP_WEIGHT) only
/// with a parent named: weighing the new group up takes only from its
/// fellows in a group its maker holds, whose share the maker could
/// already split as it liked (by starting more programs in it). Made
/// beside its maker (`parent` 0), in a group the maker does not hold,
/// it gets no WRITE: a weight there would take from the maker's fellows.
pub fn sched_group_create(parent: Handle) -> Result<u64, Error> {
    let process = me()?;
    let (group, weighable) = if parent == 0 {
        (process.sched_group().sibling(), 0)
    } else {
        match process.handles.lock().get(parent, Rights(0))? {
            Object::SchedGroup(parent) => (kernel64::sched::Group::within(parent), rights::WRITE),
            _ => return Err(Error::WrongType),
        }
    };
    // KILL (k45-2): its maker's authority over the group's processes -
    // JOB_TERMINAL's SET and SIGNAL, the shell's for its jobs. The copy
    // a program is started in is made without it (the shell's, as each
    // `duplicate` may drop rights), or holds a group around that program
    // and its own children only (taaj's and libc's start: a group made
    // for that one start).
    let handle = process.handles.lock().insert(Object::SchedGroup(group), Rights(rights::DUPLICATE | rights::TRANSFER | rights::KILL | weighable))?;
    Ok(handle as u64)
}

/// call::SCHED_GROUP_WEIGHT (K100, k100-weight-1): the weight of the
/// group `group` names - set (WRITE on the handle) or, with `weight` 0,
/// read. Returns the weight it had.
pub fn sched_group_weight(group: Handle, weight: u64) -> Result<u64, Error> {
    if weight > abi::sched::WEIGHT_MAX {
        return Err(Error::InvalidArgument);
    }
    let process = me()?;
    let table = process.handles.lock();
    let Object::SchedGroup(found) = table.get(group, Rights(0))? else { return Err(Error::WrongType) };
    if weight == 0 {
        return Ok(found.weight());
    }
    // The type first, then the right: a handle that is no group is
    // WrongType, a group's without WRITE AccessDenied.
    if !table.rights(group)?.contains(Rights(rights::WRITE)) {
        return Err(Error::AccessDenied);
    }
    Ok(found.set_weight(weight))
}

/// call::SCHED_CONTEXT_BIND (K97): the calling thread takes on the
/// context `handle` names - its priority and its budget - or, with
/// `leave` set, leaves the one it has and gets back its own priority.
pub fn sched_context_bind(handle: Handle, leave: u64) -> Result<u64, Error> {
    if leave != 0 {
        crate::threads::bind_context(None);
        return Ok(0);
    }
    let context = match me()?.handles.lock().get(handle, Rights(0))? {
        Object::SchedContext(context) => Arc::clone(context),
        _ => return Err(Error::WrongType),
    };
    crate::threads::bind_context(Some(context));
    Ok(0)
}

/// SCHED_GET: what SCHED_SET sets, and the calling thread's number.
pub fn sched_get(target: u64, id: u64, what: u64) -> Result<u64, Error> {
    use abi::sched;
    match (target, what) {
        (sched::THREAD, sched::THREAD_ID) if id == 0 => Ok(crate::threads::current()),
        (sched::THREAD, sched::PRIORITY | sched::AFFINITY) => {
            let (priority, affinity) = crate::threads::scheduling(sched_thread(id)?).ok_or(Error::NotFound)?;
            // An affinity is read as the CPUs there are: "any CPU" is
            // kept as every bit, but a program sees only real ones.
            Ok(if what == sched::PRIORITY { sched::level(priority) } else { affinity & cpus_there() })
        }
        (sched::PROCESS, sched::PRIORITY) => Ok(sched::level(sched_process(id, false)?.sched_priority())),
        (sched::PROCESS, sched::AFFINITY) => Ok(sched_process(id, false)?.sched_affinity() & cpus_there()),
        (sched::PROCESS, sched::CEILING) => Ok(sched::level(sched_process(id, false)?.sched_ceiling())),
        (sched::THREAD, sched::FIFO) => Ok(u64::from(crate::threads::fifo(sched_thread(id)?).ok_or(Error::NotFound)?)),
        (sched::PROCESS, sched::FIFO) => Ok(u64::from(sched_process(id, false)?.sched_fifo())),
        _ => Err(Error::InvalidArgument),
    }
}

/// Asks for a process to be ended.
pub fn kill(handle: Handle) -> Result<u64, Error> {
    let target = match me()?.handles.lock().get(handle, Rights(rights::KILL))? {
        Object::Process(target) => Arc::clone(target),
        _ => return Err(Error::WrongType),
    };
    process::kill(&target);
    Ok(0)
}

/// PROCESS_LIFELINE (map-limit-1, K300): a lifeline of the process
/// `handle` names, which needs KILL - whoever can end it may tie its
/// life to a handle, and gains nothing else. TRANSFER only, never
/// DUPLICATE: one holder, whose closing (or end) ends the process.
pub fn lifeline(handle: Handle) -> Result<u64, Error> {
    let me = me()?;
    let mut handles = me.handles.lock();
    let target = match handles.get(handle, Rights(rights::KILL))? {
        Object::Process(target) => Arc::clone(target),
        _ => return Err(Error::WrongType),
    };
    // Room first: a lifeline refused by `insert` would be dropped there,
    // under this lock, and end the process - made only where it is kept.
    if handles.room() == 0 {
        return Err(Error::TooManyHandles);
    }
    handles.insert(Object::Lifeline(Arc::new(process::Lifeline::new(target))), Rights(rights::TRANSFER))
}

/// clock(PROCESS_CPU_OF, process) (J122): the CPU time of the process
/// `handle` names - any handle to it, as for waiting. Its record now
/// (an exec's next self, which took the time used before over), up to
/// its threads' last switch or tick; all of it once it has ended.
pub fn process_cpu(handle: Handle) -> Result<u64, Error> {
    let target = match me()?.handles.lock().get(handle, Rights(0))? {
        Object::Process(target) => Arc::clone(target),
        _ => return Err(Error::WrongType),
    };
    Ok(target.now().cpu_ns())
}

/// signal_send: `signal` to the process `handle` names (with the KILL
/// right), or to this one.
pub fn signal(handle: Handle, signal: u64) -> Result<u64, Error> {
    if !(1..=abi::signal::MAX).contains(&signal) {
        return Err(Error::InvalidArgument);
    }
    let me = me()?;
    let target = signal_target(&me, handle)?;
    process::send_signal(&target, abi::signal::Info::user(signal, me.pid))?;
    Ok(0)
}

/// The process a signal's handle names: this one (signal::SELF), or
/// one a handle with KILL names.
fn signal_target(me: &Arc<process::Process>, handle: Handle) -> Result<Arc<process::Process>, Error> {
    if handle == abi::signal::SELF {
        return Ok(Arc::clone(me));
    }
    match me.handles.lock().get(handle, Rights(rights::KILL))? {
        Object::Process(target) => Ok(Arc::clone(target)),
        _ => Err(Error::WrongType),
    }
}

/// SIGNAL_QUEUE (sigqueue-1): a signal with the `abi::signal::Info` at
/// `info`. To another process the kernel says who sent it - the
/// sender's pid and uid, never the info's - and only a code a program
/// may choose goes (`abi::signal::may_send`): a program cannot pass its
/// signal off as the kernel's, a child's news, kill's or one of the
/// target's own threads'. To itself, the info goes as it is: the
/// library hands a signal on between its threads with the info it came
/// with, and a program can deceive only itself.
pub fn signal_queue(handle: Handle, info: u64) -> Result<u64, Error> {
    let bytes = process::copy_from_user(info, abi::signal::INFO_SIZE as u64)?;
    let mut info = abi::signal::Info::from_bytes(&bytes).ok_or(Error::InvalidArgument)?;
    if !(1..=abi::signal::MAX).contains(&u64::from(info.signal)) {
        return Err(Error::InvalidArgument);
    }
    let me = me()?;
    let target = signal_target(&me, handle)?;
    if !Arc::ptr_eq(&target, &me) {
        if !abi::signal::may_send(info.code) {
            return Err(Error::AccessDenied);
        }
        info.pid = me.pid as u32;
        info.uid = 0;
        info.status = 0;
    }
    process::send_signal(&target, info)?;
    Ok(0)
}

/// PROCESS_NOTIFY: `signal` to the caller when the process `handle`
/// names ends. Any right to the handle will do: whoever may wait for a
/// process may as well be told it ended. `id` is the number the news
/// says it is of (0: the process's pid) - the watcher's own name for
/// it, which tells it nothing it did not choose.
pub fn notify(handle: Handle, signal: u64, id: u64) -> Result<u64, Error> {
    if !(1..=abi::signal::MAX).contains(&signal) || id > i32::MAX as u64 {
        return Err(Error::InvalidArgument);
    }
    let me = me()?;
    let target = match me.handles.lock().get(handle, Rights(0))? {
        Object::Process(target) => Arc::clone(target),
        _ => return Err(Error::WrongType),
    };
    process::notify_on_end(&target, &me, signal, id);
    Ok(0)
}

/// PROCESS_WAIT_EVENTS (K45): `wait`, also told of a stop or a continue
/// (abi::wait_events), each once. Writes the event and its value at
/// `out`.
pub fn wait_events(handles: u64, count: u64, out: u64, options: u64) -> Result<u64, Error> {
    use abi::wait_events::{ALL, OPTIONS, OUT_WORDS};
    use kernel64::job::Told;
    if count == 0 || count > abi::SPAWN_HANDLES_MAX || options & !ALL != 0 {
        return Err(Error::InvalidArgument);
    }
    let handles = handles_from_user(handles, count)?;
    process::check_writable_waiting(out, 8 * OUT_WORDS as u64)?;
    let process = me()?;
    let watched = watched_processes(&process, &handles)?;
    let asked = options & OPTIONS;
    loop {
        // An end first, as `wait`; else the first news still there; else
        // TimedOut at once with NOHANG (a shell's SIGCHLD handler), or a
        // wait - and a look again (a waiter beside this one may have
        // taken the news that woke it).
        match kernel64::job::look(watched.len(), options, |n| watched[n].exit_code(), |n, asked| watched[n].take_job_news(asked)) {
            Told::Event(index, words) => {
                let mut bytes = [0u8; 8 * OUT_WORDS];
                for (slot, word) in bytes.as_chunks_mut::<8>().0.iter_mut().zip(words) {
                    slot.copy_from_slice(&word.to_ne_bytes());
                }
                process::copy_to_user(out, &bytes)?;
                return Ok(index as u64);
            }
            Told::Nothing => return Err(Error::TimedOut),
            Told::Wait => {
                let quiet = || watched.iter().all(|p| p.exit_code().is_none() && !p.has_job_news(asked));
                let _noted = note_processes(kernel64::waitnote::Call::ProcessEvents, kernel64::waitnote::Kind::Job, &handles, &watched);
                if !process::EXITS.wait_while(quiet) {
                    return Err(Error::Interrupted);
                }
            }
        }
    }
}

/// A process wait's note, for the dump (cmake-hang-1): the processes
/// `watched` (named by `handles`), held by the caller past the guard.
fn note_processes(call: kernel64::waitnote::Call, kind: kernel64::waitnote::Kind, handles: &[Handle], watched: &[Arc<process::Process>]) -> crate::threads::Noted {
    let mut note = kernel64::waitnote::Note::new(call);
    for (&handle, p) in handles.iter().zip(watched) {
        note.add(kernel64::waitnote::Item { kind, handle: handle as u32, end: 0, object: Arc::as_ptr(p) as usize });
    }
    crate::threads::note_wait(note)
}

/// The processes `handles` name, in `process`'s table.
fn watched_processes(process: &process::Process, handles: &[Handle]) -> Result<Vec<Arc<process::Process>>, Error> {
    let table = process.handles.lock();
    handles
        .iter()
        .map(|&h| match table.get(h, Rights(0))? {
            Object::Process(p) => Ok(Arc::clone(p)),
            _ => Err(Error::WrongType),
        })
        .collect()
}

/// Waits for any of several processes to end.
pub fn wait(handles: u64, count: u64, code: u64) -> Result<u64, Error> {
    if count == 0 || count > abi::SPAWN_HANDLES_MAX {
        return Err(Error::InvalidArgument);
    }
    let handles = handles_from_user(handles, count)?;
    process::check_writable_waiting(code, 8)?;
    let process = me()?;
    let watched: Vec<Arc<process::Process>> = {
        let table = process.handles.lock();
        handles
            .iter()
            .map(|&h| match table.get(h, Rights(0))? {
                Object::Process(p) => Ok(Arc::clone(p)),
                _ => Err(Error::WrongType),
            })
            .collect::<Result<_, _>>()?
    };
    let noted = note_processes(kernel64::waitnote::Call::ProcessEnd, kernel64::waitnote::Kind::Process, &handles, &watched);
    if !process::EXITS.wait_while(|| watched.iter().all(|p| p.exit_code().is_none())) {
        return Err(Error::Interrupted);
    }
    drop(noted);
    let (index, exit_code) = watched
        .iter()
        .enumerate()
        .find_map(|(n, p)| p.exit_code().map(|c| (n, c)))
        .expect("one has ended");
    process::copy_to_user(code, &exit_code.to_ne_bytes())?;
    Ok(index as u64)
}

/// How many more messages a channel end the kernel holds may send now
/// (`Channel::room`): 0 for anything not a channel, or one whose peer is
/// closed (swap-stall-1: reclaim looks before it unmaps a page whose
/// STORE the channel would refuse; reclaim-recency-1: and leaves room for
/// FILLs). A look only: the queue may fill before the send.
pub fn kernel_room(end: &Object) -> usize {
    end.channel().map_or(0, |end| end.shared.state.lock().room(end.end))
}

/// Whether the other end of a channel end the kernel holds is closed -
/// a pager gone, say (k88-restart-1). True for anything not a channel.
pub fn kernel_peer_closed(end: &Object) -> bool {
    end.channel().map_or(true, |end| !end.shared.state.lock().is_open(peer(end.end)))
}

/// Where a wait at a channel end the kernel holds is woken when the
/// other end closes (k88-restart-1: a toucher waiting for its pager's
/// answer): the end's readers' queue, which the close wakes
/// (`ChannelEnd::drop`). The kernel never receives at such an end, so
/// nothing else wakes it but a message the other end sends, which a
/// waiter's condition passes over. None for anything not a channel.
pub fn kernel_closed_queue(end: &Object) -> Option<&WaitQueue> {
    end.channel().ok().map(|end| &end.shared.readable[end.end])
}

/// Sends a message from the kernel itself, on a channel end it holds.
pub fn kernel_send(end: &Object, data: &[u8], handles: Vec<Capability>) -> Result<(), Error> {
    let end = end.channel()?;
    // The kernel's own messages carry only ends it has just made, which
    // can be in no cycle; they are counted all the same (K66).
    let ends = ends_in(&handles);
    let nesting = (ends > 0).then(|| NESTING.lock());
    end.shared.state.lock().send(end.end, Message { data: data.to_vec().into(), handles, charge: None, priority: None, client: None }).map_err(|(error, rejected)| {
        bury([rejected]);
        error
    })?;
    end.shared.carried.fetch_add(ends, Ordering::Relaxed);
    drop(nesting);
    end.shared.readable_now(peer(end.end));
    Ok(())
}

pub fn memory_create(size: u64) -> Result<u64, Error> {
    if size == 0 || size > abi::MEMORY_MAX {
        return Err(Error::InvalidArgument);
    }
    let process = me()?;
    if process.handles.lock().room() == 0 {
        return Err(Error::TooManyHandles);
    }
    // Counted against its maker for as long as it lives, wherever its
    // handles go: the object gives the pages back when it is dropped.
    let pages = size.div_ceil(kernel64::memory::addr::PAGE_SIZE);
    if !process.account.charge(pages) {
        return Err(Error::OutOfMemory);
    }
    let Some(mut object) = MemoryObject::new(pages) else {
        process.account.uncharge(pages);
        return Err(Error::OutOfMemory);
    };
    object.charged_to(Arc::clone(&process.account));
    object.made_at(process.sched_priority());
    let handle = process.handles.lock().insert(Object::Memory(Arc::new(object)), Rights::ALL);
    handle
}

/// MEMORY_PAGED (K88): a paged object, its pager asked through `channel`.
///
/// CLEAN only with `right`, the kernel's clean-pages handle
/// (clean-pager-1): AccessDenied without it, whatever `right` is
/// instead. Other kinds never look at `right`.
pub fn memory_paged(size: u64, channel: Handle, key: u64, flags: u64, right: Handle) -> Result<u64, Error> {
    let known = abi::pager::SWAP | abi::pager::ZERO | abi::pager::CLEAN | abi::pager::FILE;
    // ZERO only with SWAP (K208): a clean object's pages are its pager's.
    // CLEAN alone (J29 part 2). FILE with SWAP alone (j79-shared-1).
    let clean = flags & abi::pager::CLEAN != 0;
    let file = flags & abi::pager::FILE != 0;
    if size == 0
        || size > abi::MEMORY_MAX
        || flags & !known != 0
        || (flags & abi::pager::ZERO != 0 && flags & abi::pager::SWAP == 0)
        || (clean && flags != abi::pager::CLEAN)
        || (file && flags != abi::pager::FILE | abi::pager::SWAP)
    {
        return Err(Error::InvalidArgument);
    }
    let process = me()?;
    // A clean object's maker is a file service (clean-pager-1): holding
    // the clean-pages handle is the authority, as the jit handle is.
    let holds = clean && matches!(process.handles.lock().get(right, Rights(0)), Ok(Object::CleanPages));
    if abi::pager::clean_refused(flags, holds) {
        return Err(Error::AccessDenied);
    }
    let pager = match process.handles.lock().get(channel, Rights(rights::SEND))? {
        end @ Object::Channel(_) => end.clone(),
        _ => return Err(Error::WrongType),
    };
    if process.handles.lock().room() == 0 {
        return Err(Error::TooManyHandles);
    }
    let pages = size.div_ceil(kernel64::memory::addr::PAGE_SIZE);
    let swap = flags & abi::pager::SWAP != 0;
    // Its lists' kernel memory (the fourth review): charged to its maker
    // before they are made, so that no program fills the kernel's heap
    // with paged objects - however big, none costs it nothing.
    let lists = crate::memory_object::Paged::lists_cost(pages, file, swap);
    if !process.account.charge(lists) {
        return Err(Error::OutOfMemory);
    }
    let Some(mut object) = MemoryObject::paged(pages, pager, key, swap, flags & abi::pager::ZERO != 0, clean, file) else {
        process.account.uncharge(lists);
        return Err(Error::OutOfMemory);
    };
    object.lists_charged_to(Arc::clone(&process.account));
    // Its pages are counted against its maker as they arrive - but a
    // clean object's against nobody (J29 part 2): sealed, every page is
    // as its pager gave it, and reclaim gives those back first (K89),
    // whoever maps them; they are the file service's cache of a file,
    // not its memory.
    if !clean {
        object.charged_to(Arc::clone(&process.account));
    }
    object.made_at(process.sched_priority());
    let object = Arc::new(object);
    crate::reclaim::paged_made(&object);
    // A FILE object's pager right (j79-shared-1) on this handle alone.
    let rights = if file { Rights(abi::rights::ALL | abi::rights::PAGER) } else { Rights::ALL };
    let handle = process.handles.lock().insert(Object::Memory(object), rights);
    handle
}

/// A page read ahead (abi::pager::GIVE_BACK_AHEAD) is not taken unless
/// its program keeps this much of its own limit free after it: a
/// sixteenth, and at least AHEAD_ROOM_LEAST pages.
const AHEAD_ROOM_PART: u64 = 16;
const AHEAD_ROOM_LEAST: u64 = 64;

/// MEMORY_SUPPLY (K88): the pager's answer, a page from its memory - or,
/// with an op in the fourth word's top byte, a FILE object's pager's
/// other work (j79-shared-1): `supply_write`, `supply_take_dirty`,
/// `supply_evict`, `Paged::grow`.
pub fn memory_supply(handle: Handle, offset: u64, page: u64, given_back: u64, length: u64) -> Result<u64, Error> {
    let object = pager_of(handle)?;
    let paged = object.pager().ok_or(Error::InvalidArgument)?;
    match given_back >> abi::pager::SUPPLY_OP_SHIFT {
        0 => {}
        abi::pager::SUPPLY_WRITE if paged.file => return supply_write(paged, offset, page, length),
        abi::pager::SUPPLY_TAKE_DIRTY if paged.file => return supply_take_dirty(&object, offset, page),
        abi::pager::SUPPLY_EVICT if paged.file => return supply_evict(&object, offset),
        abi::pager::SUPPLY_GROW if paged.file => return paged.grow(offset.div_ceil(kernel64::memory::addr::PAGE_SIZE)).map(|()| 0),
        abi::pager::SUPPLY_RUN => return supply_run(&object, offset, page, length),
        abi::pager::SUPPLY_THERE => {
            let size = kernel64::memory::addr::PAGE_SIZE;
            if !offset.is_multiple_of(size) || offset / size >= paged.pages() {
                return Err(Error::InvalidArgument);
            }
            return Ok(u64::from(paged.there(offset / size)));
        }
        _ => return Err(Error::InvalidArgument),
    }
    let size = kernel64::memory::addr::PAGE_SIZE;
    if offset % size != 0 {
        return Err(Error::InvalidArgument);
    }
    // No page: the pager cannot have it (K294) - its toucher is ended
    // and told, not left waiting. (Before K294 a 0 was InvalidArgument,
    // as any unreadable address: a pager may try it and fall back.)
    if page == 0 {
        paged.lose(offset / size)?;
        return Ok(0);
    }
    let bytes = process::copy_from_user(page, size)?;
    // A page read ahead (swap-readahead-1, abi::pager::GIVE_BACK_AHEAD):
    // a guess, taken only into a spare frame - never room made for it.
    let ahead = given_back & abi::pager::GIVE_BACK_AHEAD != 0;
    let given_back = given_back & !abi::pager::GIVE_BACK_AHEAD;
    if ahead && given_back == 0 {
        return Err(Error::InvalidArgument);
    }
    // Nor into the last of its program's own memory (the review of
    // swap-readahead-1): there it would leave the program's next touch
    // refused, and the program ended, for pages nobody asked for.
    let near_limit = |account: &Arc<Account>| {
        let limit = account.limit();
        account.used().saturating_add((limit / AHEAD_ROOM_PART).max(AHEAD_ROOM_LEAST)) > limit
    };
    if ahead && (crate::reclaim::short() || object.account().is_some_and(near_limit)) {
        return Ok(abi::pager::NOT_NOW);
    }
    // Room first, if memory is short: pages of other paged objects
    // given back (K89), so that this one has a frame.
    if !ahead {
        crate::reclaim::make_room();
    }
    // A page given back unasked (K288, abi::pager::give_back_word): the
    // fourth word is the pager's count of the page's STOREs, plus one.
    // 0 Taken, 1 Stale. A pager older than K288 passes 0: an answer.
    if given_back != 0 {
        let stores = u16::try_from(given_back - 1).map_err(|_| Error::InvalidArgument)?;
        return match paged.give_back(offset / size, &bytes, object.account(), stores)? {
            crate::memory_object::GiveBack::Taken => {
                // The pager keeps nothing now: its pages are not sent to
                // it for a second (`Paged::held_until`, swap-limits-1).
                // Not for a page read ahead: a guess must not keep the
                // object's other pages from reclaim.
                if !ahead {
                    paged.hold(crate::interrupts::ticks() + abi::TICKS_PER_SECOND);
                }
                Ok(0)
            }
            crate::memory_object::GiveBack::Stale => Ok(1),
        };
    }
    // Whether it was placed (j79-shared-1): 0 as before, or
    // `pager::NOT_PLACED` - there already, or on its way in or out - so a
    // pager counting its pages there counts only placed ones.
    match paged.supply(offset / size, &bytes, object.account())? {
        true => Ok(0),
        false => Ok(abi::pager::NOT_PLACED),
    }
}

/// MEMORY_SUPPLY's SUPPLY_RUN (mem-fast-3): `length` bytes, whole pages
/// and at most `abi::pager::RUN_PAGES_MAX` of them, from `buffer` given
/// as the pages from `offset` on - one call and one `make_room` for a
/// pager's whole read-ahead, where a page a call cost 5 to 7 us
/// (fs-bulk-1). Answers `abi::pager::run_encode`. Copied in a page at a
/// time, as a single answer is (the review): one copy of the whole run
/// asked the kernel's heap for up to RUN_PAGES_MAX pages at once, and a
/// refusal then - likeliest when memory is short, when pages are asked
/// for - left the asked page Asked, its toucher waiting for an answer
/// that would not come.
fn supply_run(object: &Arc<MemoryObject>, offset: u64, buffer: u64, length: u64) -> Result<u64, Error> {
    let paged = object.pager().ok_or(Error::InvalidArgument)?;
    let size = kernel64::memory::addr::PAGE_SIZE;
    if !offset.is_multiple_of(size) || length == 0 || !length.is_multiple_of(size) || length / size > abi::pager::RUN_PAGES_MAX {
        return Err(Error::InvalidArgument);
    }
    crate::reclaim::make_room();
    // `buffer + n * size` cannot overflow: the run stops at the first
    // page whose copy fails, and page n - 1 copied ends at or below
    // USER_END (`user_copy_length`).
    let (handled, placed) = paged.supply_run(offset / size, length / size, |n| process::copy_from_user(buffer + n * size, size), object.account())?;
    Ok(abi::pager::run_encode(handled, placed))
}

/// MEMORY_SUPPLY's SUPPLY_WRITE (j79-shared-1): the pager of a FILE
/// object writes `length` bytes from `buffer` at `offset`, within one
/// page, in place if the page is there (`Paged::write_in_place`), its
/// dirty mark left alone. The answer: abi::pager::IN_PLACE_* in the low
/// byte, the page's STORE count from bit IN_PLACE_STORES_SHIFT.
fn supply_write(paged: &crate::memory_object::Paged, offset: u64, buffer: u64, length: u64) -> Result<u64, Error> {
    let size = kernel64::memory::addr::PAGE_SIZE;
    let within = offset % size;
    if length == 0 || length > size - within || offset / size >= paged.pages() {
        return Err(Error::InvalidArgument);
    }
    let bytes = process::copy_from_user(buffer, length)?;
    let (found, stores) = paged.write_in_place(offset / size, within as usize, &bytes);
    Ok(found.code() | (u64::from(stores) << abi::pager::IN_PLACE_STORES_SHIFT))
}

/// MEMORY_SUPPLY's SUPPLY_TAKE_DIRTY (j79-shared-1): the first dirty page
/// of a FILE object at or after `offset` (a page's start) taken, its
/// bytes copied to `buffer` (a page) - `process::take_dirty`. The buffer
/// is checked writable first, waiting for its pages, so a bad one fails
/// before a page is taken; taken, a copy that still fails puts the mark
/// back, so nothing is lost.
fn supply_take_dirty(object: &Arc<MemoryObject>, offset: u64, buffer: u64) -> Result<u64, Error> {
    let size = kernel64::memory::addr::PAGE_SIZE;
    let paged = object.pager().ok_or(Error::InvalidArgument)?;
    if !offset.is_multiple_of(size) || offset / size > paged.pages() {
        return Err(Error::InvalidArgument);
    }
    process::check_writable_waiting(buffer, size)?;
    let mut failed = false;
    let (what, n, sent) = process::take_dirty(object, offset / size, |bytes| {
        failed = process::copy_to_user(buffer, bytes).is_err();
        !failed
    });
    if failed {
        return Err(Error::BadAddress);
    }
    Ok(abi::pager::take_encode(what, n, sent))
}

/// MEMORY_SUPPLY's SUPPLY_EVICT (j79-shared-1, the second review): the
/// pager of a FILE object drops the clean page at `offset` itself
/// (`process::drop_clean`) - the file service making room for other
/// pages rather than ending anyone's touch. Answers `pager::EVICTED`, or
/// `pager::NOT_EVICTED` for a page dirty, not there or moving.
fn supply_evict(object: &Arc<MemoryObject>, offset: u64) -> Result<u64, Error> {
    let size = kernel64::memory::addr::PAGE_SIZE;
    let paged = object.pager().ok_or(Error::InvalidArgument)?;
    if !offset.is_multiple_of(size) || offset / size >= paged.pages() {
        return Err(Error::InvalidArgument);
    }
    Ok(if process::drop_clean(object, offset / size) { abi::pager::EVICTED } else { abi::pager::NOT_EVICTED })
}

/// MEMORY_ATTACH (k88-restart-1): a new pager for a paged object whose
/// pager is gone, asked through `channel` (an end the caller made, kept
/// by the object as MEMORY_PAGED's) with `key` in each message - or, with
/// `channel` 0, word that none will come.
pub fn memory_attach(handle: Handle, channel: Handle, key: u64) -> Result<u64, Error> {
    let process = me()?;
    let (object, pager) = {
        let handles = process.handles.lock();
        let object = pager_side(handles.get(handle, Rights(rights::WRITE))?)?;
        let pager = match channel {
            0 => None,
            channel => match handles.get(channel, Rights(rights::SEND))? {
                end @ Object::Channel(_) => Some(end.clone()),
                _ => return Err(Error::WrongType),
            },
        };
        (object, pager)
    };
    let paged = object.pager().ok_or(Error::InvalidArgument)?;
    paged.attach(pager, key)?;
    Ok(0)
}

pub fn memory_map(handle: Handle, mode: u64) -> Result<u64, Error> {
    let (writable, private) = match mode {
        abi::memory_map::READ_ONLY | abi::memory_map::RESIDENT | abi::memory_map::TRUSTED_PAGER => (false, false),
        abi::memory_map::WRITABLE => (true, false),
        abi::memory_map::PRIVATE => (false, true),
        _ => return Err(Error::InvalidArgument),
    };
    let needed = if writable { rights::READ | rights::WRITE } else { rights::READ };
    let object = match me()?.handles.lock().get(handle, Rights(needed))? {
        Object::Memory(object) => Arc::clone(object),
        _ => return Err(Error::WrongType),
    };
    // An alias of a clean paged object (J29 part 2) maps that object:
    // its pages, and its record of where it is mapped, are that one's -
    // what an eviction takes them out of.
    let clean = MemoryObject::clean_of(&object);
    // TRUSTED_PAGER (clean-pager-1): a pager may give the pages only if
    // it is a clean object's - a file service's, the only makers of one -
    // so no touch of the mapping waits on whoever handed the object over.
    if mode == abi::memory_map::TRUSTED_PAGER && abi::memory_map::trusted_pager_refused(object.pager().is_some(), clean.is_some(), object.is_mixed()) {
        return Err(Error::WrongType);
    }
    let object = clean.unwrap_or(object);
    // RESIDENT (k261-rest-1): nothing a pager gives, so no touch of the
    // mapping waits on another program.
    if mode == abi::memory_map::RESIDENT && abi::memory_map::resident_refused(object.pager().is_some(), object.is_mixed()) {
        return Err(Error::WrongType);
    }
    // A mixed object (j29-paged-2) is only ever a program's image: its
    // pages are its pieces', which no one mapping covers.
    if object.is_mixed() {
        return Err(Error::InvalidArgument);
    }
    process::map_memory(&object, writable, private)
}

/// call::MEMORY_COMPOSE (spawn-5): a sealed object made of pages of
/// sealed others (MemoryObject::composed).
pub fn memory_compose(pieces: u64, count: u64) -> Result<u64, Error> {
    if count == 0 || count > MemoryObject::PIECES_MAX as u64 {
        return Err(Error::InvalidArgument);
    }
    let bytes = process::copy_from_user(pieces, count * 24)?;
    let process = me()?;
    let mut list = Vec::new();
    list.try_reserve_exact(count as usize).map_err(|_| Error::OutOfMemory)?;
    let mut held = Vec::new();
    held.try_reserve_exact(count as usize).map_err(|_| Error::OutOfMemory)?;
    {
        let handles = process.handles.lock();
        for piece in bytes.as_chunks::<24>().0 {
            let word = |at: usize| u64::from_ne_bytes(piece[at..at + 8].try_into().unwrap_or([0; 8]));
            // READ on every source: the caller composes only what it
            // could map and read itself.
            let object = match handles.get(word(0), Rights(rights::READ))? {
                Object::Memory(object) => Arc::clone(object),
                _ => return Err(Error::WrongType),
            };
            held.push(handles.rights(word(0))?);
            list.push((object, word(8), word(16)));
        }
    }
    // No right a source handle lacked, and never WRITE (Rights::composed).
    let rights = Rights::composed(held).ok_or(Error::AccessDenied)?;
    if process.handles.lock().room() == 0 {
        return Err(Error::TooManyHandles);
    }
    let mut object = MemoryObject::composed(&list)?;
    // A program started from it gets its maker's limit, as from any
    // object it made (process::load_limited).
    object.limited_by(Arc::clone(&process.account));
    object.made_at(process.sched_priority());
    let handle = process.handles.lock().insert(Object::Memory(Arc::new(object)), rights);
    handle
}

/// call::MEMORY_SEAL (J58): a memory object read-only for good.
///
/// One sealed already is answered Ok through any handle to it, WRITE or
/// not: sealing it again changes nothing, so asks for no right. A shared
/// image's holder has no WRITE (taaj::images hands out READ copies,
/// images-1), and the signature check seals what it is about to hash -
/// refused, every kept program was "not signed" and started without its
/// names (full-1220's boot64). An object not yet sealed still needs
/// WRITE: sealing it takes its writers' right away.
pub fn memory_seal(handle: Handle) -> Result<u64, Error> {
    if let Ok(Object::Memory(object)) = me()?.handles.lock().get(handle, Rights(0)) {
        if object.sealed() {
            return Ok(0);
        }
    }
    let object = match me()?.handles.lock().get(handle, Rights(rights::WRITE))? {
        Object::Memory(object) => Arc::clone(object),
        _ => return Err(Error::WrongType),
    };
    object.seal().map(|()| 0)
}

/// Offers init the linker handle (shlib-8): a message "linker" with it.
/// init passes it to imaged and keeps no other copy.
pub fn offer_linker(to_init: &Object) {
    let rights = Rights(rights::DUPLICATE | rights::TRANSFER);
    if let Err(error) = kernel_send(to_init, b"linker", alloc::vec![(Object::Linker, rights)]) {
        kprintln!("[kernel] could not hand the linker handle to init: {error:?}");
    }
}

/// Offers init the jit handle (jit-1): a message "jit" with it. init
/// serves it under that name; the shell gives it to the programs whose
/// manifest says `uses jit`.
pub fn offer_jit(to_init: &Object) {
    let rights = Rights(rights::DUPLICATE | rights::TRANSFER);
    if let Err(error) = kernel_send(to_init, b"jit", alloc::vec![(Object::Jit, rights)]) {
        kprintln!("[kernel] could not hand the jit handle to init: {error:?}");
    }
}

/// Offers init the clean-pages handle (clean-pager-1): a message
/// "clean-pages" with it. init grants it to the file services alone.
pub fn offer_clean_pages(to_init: &Object) {
    let rights = Rights(rights::DUPLICATE | rights::TRANSFER);
    if let Err(error) = kernel_send(to_init, b"clean-pages", alloc::vec![(Object::CleanPages, rights)]) {
        kprintln!("[kernel] could not hand the clean-pages handle to init: {error:?}");
    }
}

/// Offers init the cpu-power handle (K157, k157-cpu-power-1): a message
/// "cpu-power" with it. init serves it under that name, and only
/// cpupower.service is granted it (servicefile's test).
pub fn offer_cpu_power(to_init: &Object) {
    let rights = Rights(rights::DUPLICATE | rights::TRANSFER);
    if let Err(error) = kernel_send(to_init, b"cpu-power", alloc::vec![(Object::CpuPower, rights)]) {
        kprintln!("[kernel] could not hand the cpu-power handle to init: {error:?}");
    }
}

/// call::CPU_POWER (K157, k157-cpu-power-1): the power policy's levers,
/// on the cpu-power handle alone - WrongType for any other (the system
/// handle with POWER too: the power service keeps the firmware's tables
/// and the thermal cap, not the policy). abi::cpu_power says the ops.
pub fn cpu_power(handle: Handle, op: u64, cpu: u64, value: u64, out: u64) -> Result<u64, Error> {
    use abi::cpu_power as cp;
    use kernel64::cpupower::LIMITS;
    if !matches!(me()?.handles.lock().get(handle, Rights(0))?, Object::CpuPower) {
        return Err(Error::WrongType);
    }
    let cpus = crate::threads::cpus();
    let one = |cpu: u64| -> Result<Option<usize>, Error> {
        match cpu {
            cp::ALL_CPUS => Ok(None),
            n if n < cpus as u64 => Ok(Some(n as usize)),
            _ => Err(Error::InvalidArgument),
        }
    };
    match op {
        cp::GET => {
            let n = one(cpu)?.ok_or(Error::InvalidArgument)?;
            let speed = LIMITS.speed(n);
            let (perf_states, fastest, slowest) = match kernel64::perf::TABLE.try_read() {
                Some((entries, count, _)) if count > 0 => (count as u64, u64::from(entries[0].mhz), u64::from(entries[count.min(entries.len()) - 1].mhz)),
                _ => (0, 0, 0),
            };
            let idle_states = kernel64::idle::TABLE.try_read().map_or(0, |(_, count)| count as u64);
            let (halts, halt_ns) = crate::threads::halts_on(n);
            let mut words = [0u64; cp::WORDS];
            words[cp::W_PROFILE] = crate::energies::profile();
            words[cp::W_IDLE_LIMIT] = u64::from(LIMITS.idle_limit_us());
            words[cp::W_IDLE_STATES] = idle_states;
            words[cp::W_HWP] = u64::from(crate::energies::hwp());
            words[cp::W_PERF_STATES] = perf_states;
            words[cp::W_FASTEST_MHZ] = fastest;
            words[cp::W_SLOWEST_MHZ] = slowest;
            words[cp::W_CAP] = u64::from(crate::energies::cap());
            words[cp::W_MIN] = u64::from(speed.min);
            words[cp::W_MAX] = u64::from(speed.max);
            words[cp::W_EPP] = speed.epp.map_or(0, |e| cp::EPP_GIVEN | u64::from(e));
            words[cp::W_HALTS] = halts;
            words[cp::W_HALT_NS] = halt_ns;
            words[cp::W_CPUS] = cpus as u64;
            process::copy_to_user(out, &words_to_bytes(&words))?;
            Ok(cp::WORDS as u64)
        }
        cp::IDLE_LIMIT => {
            if cpu != cp::ALL_CPUS || !LIMITS.set_idle_limit(value) {
                return Err(Error::InvalidArgument);
            }
            Ok(0)
        }
        cp::SPEED => {
            let speed = kernel64::cpupower::parse_speed(value).ok_or(Error::InvalidArgument)?;
            let which = one(cpu)?;
            if LIMITS.set_speed(which, speed).map_err(|()| Error::InvalidArgument)? {
                // Every CPU writes its HWP request again at its next tick;
                // the governor reads the rows at each window by itself.
                crate::energies::apply_all();
            }
            Ok(0)
        }
        _ => Err(Error::InvalidArgument),
    }
}

/// Whether `handle` is the current process's jit handle (jit-1). No
/// right is asked: holding it is the authority.
pub fn holds_jit(handle: u64) -> bool {
    let Ok(process) = me() else { return false };
    let table = process.handles.lock();
    matches!(table.get(handle, Rights(0)), Ok(Object::Jit))
}

/// call::MEMORY_MARK_LINKED (shlib-8): `image`, a sealed memory object,
/// marked as one imaged linked - by the holder of the linker handle.
pub fn memory_mark_linked(linker: Handle, image: Handle) -> Result<u64, Error> {
    let process = me()?;
    let table = process.handles.lock();
    if !matches!(table.get(linker, Rights(0))?, Object::Linker) {
        return Err(Error::WrongType);
    }
    let object = match table.get(image, Rights(rights::READ))? {
        Object::Memory(object) => Arc::clone(object),
        _ => return Err(Error::WrongType),
    };
    drop(table);
    object.mark_linked().map(|()| 0)
}

/// call::PROCESS_IMAGE (shlib-8): a handle to the caller's own image
/// number `index`, READ and TRANSFER only.
pub fn process_image(index: u64) -> Result<u64, Error> {
    let process = me()?;
    let object = process::image_object(&process, index).ok_or(Error::NotFound)?;
    let handle = process.handles.lock().insert(Object::Memory(object), Rights(rights::READ | rights::TRANSFER))?;
    Ok(handle as u64)
}

/// call::PROCESS_MAP_IMAGE (shlib-8): maps the late image `image` into
/// the caller; its load bias. Only an image imaged linked (the mark
/// MEMORY_MARK_LINKED sets): a sealed object made any other way is
/// AccessDenied - this is the one door code comes into a running
/// process by, and it opens only for what imaged took from the signed
/// libraries.
pub fn process_map_image(image: Handle) -> Result<u64, Error> {
    let process = me()?;
    let object = match process.handles.lock().get(image, Rights(rights::READ))? {
        Object::Memory(object) => Arc::clone(object),
        _ => return Err(Error::WrongType),
    };
    if !abi::may_map_late(object.sealed(), object.linked(), object.is_mixed()) {
        return Err(Error::AccessDenied);
    }
    process::map_image(&process, &object)
}

/// How big a memory object is. No right needed: whoever holds the
/// handle could find out by mapping it.
/// DMA_SYNC (K164): `length` bytes at `offset` of a memory object made
/// to agree between the caches and memory, a page at a time through
/// the direct map (`arch::dma_sync`).
pub fn dma_sync(handle: Handle, offset: u64, length: u64, direction: u64) -> Result<u64, Error> {
    let to_device = match direction {
        abi::dma::TO_DEVICE => true,
        abi::dma::FROM_DEVICE => false,
        _ => return Err(Error::InvalidArgument),
    };
    let object = match me()?.handles.lock().get(handle, Rights(rights::READ))? {
        Object::Memory(object) => Arc::clone(object),
        _ => return Err(Error::WrongType),
    };
    if object.pager().is_some() || object.is_mixed() {
        return Err(Error::InvalidArgument); // not DMA memory
    }
    let end = offset.checked_add(length).filter(|&end| end <= object.size()).ok_or(Error::InvalidArgument)?;
    let page = kernel64::memory::addr::PAGE_SIZE;
    let mut at = offset;
    while at < end {
        let chunk = (page - at % page).min(end - at);
        let frame = object.frames()[(at / page) as usize];
        let virt = kernel64::memory::addr::phys_to_virt(frame).as_u64() + at % page;
        crate::arch::dma_sync(virt, chunk, to_device);
        at += chunk;
    }
    DMA_SYNCS.fetch_add(1, Ordering::Relaxed);
    Ok(0)
}

/// DMA_SYNCs done, for the boot's report (K164).
pub static DMA_SYNCS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Whether `handle` is the system log's ring (K280: CONSOLE_HANDOVER's
/// right) - the memory the kernel gave init as "log", or a copy. Any
/// rights: holding it is the point.
pub fn is_log_ring(handle: Handle) -> Result<bool, Error> {
    match me()?.handles.lock().get(handle, Rights(0))? {
        Object::Memory(object) => Ok(crate::logtap::is_ring(object)),
        _ => Ok(false),
    }
}

pub fn memory_size(handle: Handle) -> Result<u64, Error> {
    // A pager's handle too (swapd's check of a piece, K208).
    let object = pager_side(me()?.handles.lock().get(handle, Rights(0))?)?;
    Ok(object.size())
}

/// MEMORY_INFO (webkit-1): the object's kind and size in one word
/// (`abi::memory_info`). A pager's handle too, as MEMORY_SIZE.
pub fn memory_info(handle: Handle) -> Result<u64, Error> {
    let object = pager_side(me()?.handles.lock().get(handle, Rights(0))?)?;
    // Every object is whole pages (MEMORY_CREATE and MEMORY_PAGED round
    // up; a device's is its frames): a word that cannot be made is a bug.
    let word = abi::memory_info::word(object.kind(), object.size());
    debug_assert!(word.is_some(), "an object of {} bytes", object.size());
    word.ok_or(Error::InvalidArgument)
}

/// MEMORY_SAME_ACCOUNT (K290, swap-limits-1): whether both objects'
/// pages are counted against one account - one process's. Only the
/// answer leaves the kernel, never the account itself. WRITE needed on
/// both handles (`account::SAME_ACCOUNT_NEEDS`, mail 492): a token
/// stripped of its rights does not say where it came from.
pub fn memory_same_account(a: Handle, b: Handle) -> Result<u64, Error> {
    let (a, b) = {
        let process = me()?;
        let handles = process.handles.lock();
        let (a, b) = account::same_account_objects(&handles, a, b)?;
        (pager_side(a)?, pager_side(b)?)
    };
    Ok(u64::from(account::same_account(a.account(), b.account())))
}

/// The memory object behind `handle` for MEMORY_READ or MEMORY_WRITE
/// (memrw-1), with `needed` rights, `offset..offset+length` checked to
/// lie in it: plain memory only - a paged object's pages may be absent
/// and a device's are not RAM to copy through the direct map
/// (WrongType, as for a handle that is no memory: the caller maps it
/// instead).
fn copy_object(handle: Handle, needed: u32, offset: u64, length: u64) -> Result<Arc<MemoryObject>, Error> {
    let object = memory_object(handle, needed)?;
    // Nor a mixed object (j29-paged-2): it has no frames of its own.
    if object.pager().is_some() || object.is_mixed() {
        return Err(Error::WrongType);
    }
    plain_in_range(object, offset, length)
}

/// The memory object behind `handle`, with `needed` rights; WrongType
/// for a handle to anything else.
fn memory_object(handle: Handle, needed: u32) -> Result<Arc<MemoryObject>, Error> {
    match me()?.handles.lock().get(handle, Rights(needed))? {
        Object::Memory(object) => Ok(Arc::clone(object)),
        _ => Err(Error::WrongType),
    }
}

/// `object`, plain memory with neither pager nor pieces, if its frames
/// are its own RAM (WrongType for a device's) and `offset..offset +
/// length` lies in it, at most MEMORY_COPY_MAX bytes.
fn plain_in_range(object: Arc<MemoryObject>, offset: u64, length: u64) -> Result<Arc<MemoryObject>, Error> {
    if !object.owned() || object.cache != kernel64::paging::Flags::NONE {
        return Err(Error::WrongType);
    }
    in_range(object, offset, length)
}

/// `object` if `offset..offset + length` lies in it, at most
/// MEMORY_COPY_MAX bytes and not none: InvalidArgument otherwise.
fn in_range(object: Arc<MemoryObject>, offset: u64, length: u64) -> Result<Arc<MemoryObject>, Error> {
    let end = offset.checked_add(length).ok_or(Error::InvalidArgument)?;
    if length == 0 || length > abi::MEMORY_COPY_MAX || end > object.size() {
        return Err(Error::InvalidArgument);
    }
    Ok(object)
}

/// MEMORY_READ through a pager (a marked mixed object; with a deadline,
/// a clean object or an alias, loader-safe-1, or a file's shared object,
/// fs-pages-2): page by page through
/// `read_paged_until` (a page not there asked of its pager and waited
/// for, with no lock held, until `deadline` if there is one; a plain
/// page from its frame) into a page of the kernel's, then to the caller
/// - the whole buffer checked first, as for plain memory. A page its
/// pager cannot give (K294) is BadAddress here, never the end of the
/// caller, as a touch of it in a mapping would be.
fn read_paged_to_user(object: &MemoryObject, offset: u64, pointer: u64, length: u64, deadline: Option<u64>) -> Result<u64, Error> {
    process::check_writable_waiting(pointer, length)?;
    let mut page = alloc::vec![0u8; kernel64::memory::addr::PAGE_SIZE as usize];
    let mut done = 0u64;
    while done < length {
        let at = offset + done;
        let within = at % kernel64::memory::addr::PAGE_SIZE;
        let n = (kernel64::memory::addr::PAGE_SIZE - within).min(length - done) as usize;
        object.read_paged_until(at, &mut page[..n], deadline)?;
        process::copy_to_user(pointer + done, &page[..n])?;
        done += n as u64;
    }
    Ok(0)
}

/// call::MEMORY_READ (memrw-1): `length` bytes of the object from
/// `offset`, into the caller's memory at `pointer` - read through the
/// direct map, no mapping made in the caller's tables (so none to take
/// away, and no TLB to flush), and no kernel buffer: each page of the
/// object copied straight to the caller. The whole buffer is checked
/// (and its untouched pages filled, waiting for memory if need be)
/// first, so a bad buffer fails the call before any byte moves; only a
/// thread of the caller unmapping it meanwhile can leave it half done.
///
/// `deadline` (loader-safe-1), 0 for none: nanoseconds of the monotonic
/// clock by which every wait on a pager ends (`abi::call::MEMORY_READ`,
/// `abi::memory_read::source`).
pub fn memory_read(handle: Handle, offset: u64, pointer: u64, length: u64, deadline: u64) -> Result<u64, Error> {
    let deadline = (deadline != 0).then_some(deadline);
    let object = memory_object(handle, rights::READ)?;
    let source = abi::memory_read::source(object.pager().is_some(), object.is_clean(), object.is_file(), object.is_mixed(), object.linked(), deadline.is_some())?;
    let object = match source {
        abi::memory_read::Source::Mixed | abi::memory_read::Source::Clean => {
            let object = in_range(object, offset, length)?;
            return read_paged_to_user(&object, offset, pointer, length, deadline);
        }
        abi::memory_read::Source::Plain => plain_in_range(object, offset, length)?,
    };
    process::check_writable_waiting(pointer, length)?;
    let mut into = pointer;
    for (page, within, n) in abi::object_pieces(offset, length, kernel64::memory::addr::PAGE_SIZE) {
        let source = kernel64::memory::addr::phys_to_virt(object.frames()[page]).as_ptr::<u8>();
        // SAFETY: a frame of the object, which `object` holds for the
        // call; `within + n` stays inside the page (`object_pieces`).
        process::copy_to_user(into, unsafe { core::slice::from_raw_parts(source.add(within), n) })?;
        into += n as u64;
    }
    Ok(0)
}

/// call::MEMORY_WRITE (memrw-1): the caller's `length` bytes at `pointer`
/// into the object at `offset`, page by page, with no kernel buffer -
/// the whole buffer checked first, as in `memory_read`. Counted as a writer while it copies (`writable_mapped`): refused if
/// sealed, and a seal tried meanwhile is refused, as with a writable
/// mapping (J58).
pub fn memory_write(handle: Handle, offset: u64, pointer: u64, length: u64) -> Result<u64, Error> {
    let object = copy_object(handle, rights::WRITE, offset, length)?;
    process::check_readable(pointer, length)?;
    if !object.writable_mapped() {
        return Err(Error::AccessDenied);
    }
    let mut from = pointer;
    let mut copied = Ok(());
    for (page, within, n) in abi::object_pieces(offset, length, kernel64::memory::addr::PAGE_SIZE) {
        let target = kernel64::memory::addr::phys_to_virt(object.frames()[page]).as_mut_ptr::<u8>();
        // SAFETY: a frame of plain memory the object owns (`copy_object`)
        // and holds for the call, written through the direct map;
        // `within + n` stays inside it.
        copied = unsafe { process::copy_from_user_to(from, target.add(within), n) };
        if copied.is_err() {
            break;
        }
        from += n as u64;
    }
    object.writable_unmapped();
    copied.map(|()| 0)
}

/// Something `object_wait` can wait for.
enum Waitable {
    Channel(Arc<ChannelEnd>),
    /// Room to send from this end (K64).
    Writable(Arc<ChannelEnd>),
    Process(Arc<process::Process>),
    /// A process's end, or a stop or continue not yet told (K45,
    /// abi::wait::JOB): the shell waits for its jobs, its keys and its
    /// channels in one wait, and must see a job stop there too. Only
    /// looked at: process_wait_events takes the news.
    Job(Arc<process::Process>),
    Interrupt(Arc<LineHold>),
    Pressure,
    /// A program waiting for memory (K86's manager).
    Starved,
    /// A key waiting to be handed out (K?-port).
    Port(Arc<Port>),
}

impl Waitable {
    fn ready(&self) -> bool {
        match self {
            // Ready if a receive would not wait: a message, or a closed peer.
            Waitable::Channel(end) => !matches!(end.shared.state.lock().peek(end.end), Ok(None)),
            // Ready if a send would not wait: room, or a closed peer.
            Waitable::Writable(end) => !matches!(end.shared.state.lock().can_send(end.end), Err(Error::QueueFull)),
            Waitable::Process(p) => p.exit_code().is_some(),
            Waitable::Job(p) => p.exit_code().is_some() || p.has_job_news(abi::wait_events::OPTIONS),
            Waitable::Interrupt(line) => line.is_pending(),
            Waitable::Pressure => crate::pressure::ready(),
            Waitable::Starved => crate::pressure::starved(),
            Waitable::Port(port) => port.has_pending(),
        }
    }

    fn queue(&self) -> &crate::threads::WaitQueue {
        match self {
            Waitable::Channel(end) => &end.shared.readable[end.end],
            Waitable::Writable(end) => &end.shared.writable[end.end],
            // A stop wakes EXITS too (stop_job), as an end does.
            Waitable::Process(_) | Waitable::Job(_) => &process::EXITS,
            Waitable::Interrupt(line) => line.waiters(),
            Waitable::Pressure => &crate::pressure::WAITERS,
            Waitable::Starved => &crate::pressure::MANAGERS_WAITING,
            Waitable::Port(port) => &port.waiters,
        }
    }
}

/// Waits until any of the handles is ready; returns its index.
pub fn object_wait(handles: u64, count: u64) -> Result<u64, Error> {
    object_wait_until(handles, count, None)
}

/// The same, giving up with TimedOut at tick `deadline`, if there is one.
pub fn object_wait_until(handles: u64, count: u64, deadline: Option<u64>) -> Result<u64, Error> {
    if count == 0 || count > abi::WAIT_HANDLES_MAX {
        return Err(Error::InvalidArgument);
    }
    let entries: Vec<(Handle, u64)> = handles_from_user(handles, count)?.into_iter().map(|h| (h, abi::wait::READY)).collect();
    wait_for(&entries, deadline.map(crate::threads::tick_ns))
}

/// call::OBJECT_WAIT_FOR (K64): (handle, what) pairs, each what one of
/// `abi::wait`'s.
pub fn object_wait_for(entries: u64, count: u64, deadline: u64) -> Result<u64, Error> {
    if count == 0 || count > abi::WAIT_HANDLES_MAX {
        return Err(Error::InvalidArgument);
    }
    let words = handles_from_user(entries, count * 2)?;
    let entries: Vec<(Handle, u64)> = words.as_chunks::<2>().0.iter().map(|&[h, what]| (h, what)).collect();
    wait_for(&entries, (deadline != abi::wait::FOREVER).then(|| crate::threads::tick_ns(deadline)))
}

/// call::OBJECT_WAIT_FOR_NS (K191): `object_wait_for`, the deadline in
/// nanoseconds of the monotonic clock (0: none) - what `poll` waits
/// with, so that a 2 ms timeout is 2 ms, not the next tick.
pub fn object_wait_for_ns(entries: u64, count: u64, deadline: u64) -> Result<u64, Error> {
    let entries = wait_entries(entries, count)?;
    wait_for(&entries, (deadline != 0).then_some(deadline))
}

/// A wait's `count` entries at `entries`: (handle, what to wait for).
fn wait_entries(entries: u64, count: u64) -> Result<Vec<(Handle, u64)>, Error> {
    if count == 0 || count > abi::WAIT_HANDLES_MAX {
        return Err(Error::InvalidArgument);
    }
    let words = handles_from_user(entries, count * 2)?;
    Ok(words.as_chunks::<2>().0.iter().map(|&[h, what]| (h, what)).collect())
}

/// call::OBJECT_WAIT_UNLESS (wait-unless-1): `object_wait_for_ns`,
/// unless the u32 the request names no longer holds what it expects -
/// read once, here, before any waiting (abi::call::OBJECT_WAIT_UNLESS
/// says why once is exact). The entries are read first, so that a bad
/// pointer there is refused whatever the word holds.
///
/// No entries at all is a wait for a signal or the deadline only:
/// ppoll with no descriptors (TheJat-WSL's mail 288). A caught signal
/// wakes each of its process's threads itself (`decide_signal`), queue
/// or none, and the wait ends Interrupted. OBJECT_WAIT_FOR_NS still
/// refuses 0, as it always has.
pub fn object_wait_unless(entries: u64, count: u64, request: u64) -> Result<u64, Error> {
    use abi::wait_unless::{DEADLINE, EXPECTED, WORD, WORDS};
    let entries = if count == 0 { Vec::new() } else { wait_entries(entries, count)? };
    let words = words_from_user::<WORDS>(request)?;
    let (word, expected) = (words[WORD], words[EXPECTED]);
    if !word.is_multiple_of(4) || expected > u64::from(u32::MAX) {
        return Err(Error::InvalidArgument);
    }
    let bytes = process::copy_from_user(word, 4)?;
    // In the CPU's own order: the program wrote it as a plain u32.
    let now = u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    if u64::from(now) != expected {
        return Err(Error::Changed);
    }
    let deadline = words[DEADLINE];
    let note = kernel64::waitnote::Note::new(kernel64::waitnote::Call::WaitUnless).at(word, expected);
    wait_for_noted(&entries, (deadline != 0).then_some(deadline), note)
}

impl Waitable {
    /// For the wait's note (cmake-hang-1, kernel64::waitnote): what it
    /// waits for, by `handle`, and the object's address - valid while the
    /// `Waitable` (its `Arc`) lives.
    fn noted(&self, handle: Handle) -> kernel64::waitnote::Item {
        use kernel64::waitnote::{Item, Kind};
        let handle = handle as u32;
        match self {
            Waitable::Channel(end) => Item { kind: Kind::Channel, handle, end: end.end as u8, object: Arc::as_ptr(&end.shared) as usize },
            Waitable::Writable(end) => Item { kind: Kind::Writable, handle, end: end.end as u8, object: Arc::as_ptr(&end.shared) as usize },
            Waitable::Process(p) => Item { kind: Kind::Process, handle, end: 0, object: Arc::as_ptr(p) as usize },
            Waitable::Job(p) => Item { kind: Kind::Job, handle, end: 0, object: Arc::as_ptr(p) as usize },
            Waitable::Interrupt(line) => Item { kind: Kind::Interrupt, handle, end: 0, object: Arc::as_ptr(line) as usize },
            Waitable::Pressure => Item { kind: Kind::Pressure, handle, end: 0, object: 0 },
            Waitable::Starved => Item { kind: Kind::Starved, handle, end: 0, object: 0 },
            Waitable::Port(port) => Item { kind: Kind::Port, handle, end: 0, object: Arc::as_ptr(port) as usize },
        }
    }
}

/// A channel end's item for a wait's note (cmake-hang-1).
fn noted_end(kind: kernel64::waitnote::Kind, handle: Handle, end: &ChannelEnd) -> kernel64::waitnote::Item {
    kernel64::waitnote::Item { kind, handle: handle as u32, end: end.end as u8, object: Arc::as_ptr(&end.shared) as usize }
}

/// The state dump's look at what a waiting thread's note names
/// (cmake-hang-1): each channel's queues and ends, each process's end.
/// Called by `threads::report_all` inside the note's hazard
/// (`Slot::read`), where every address in the note is alive. Never waits:
/// a lock that is held is reported so (`Look::Busy`), not waited for.
pub fn look_wait(note: &kernel64::waitnote::Note) -> kernel64::waitnote::Described {
    use kernel64::waitnote::{ChannelLook, Described, Kind, Look, ITEMS};
    let mut looks = [Look::Busy; ITEMS];
    for (look, item) in looks.iter_mut().zip(note.kept()) {
        *look = match item.kind {
            Kind::Channel | Kind::Writable => {
                // SAFETY: the waiting call holds this channel's `Arc` for
                // as long as the note is set, and the hazard holds the
                // note (kernel64::waitnote).
                let shared = unsafe { &*(item.object as *const Shared) };
                let end = usize::from(item.end) & 1;
                match shared.state.try_lock() {
                    Some(state) => Look::Channel(ChannelLook {
                        stream: state.is_stream(),
                        open_here: state.is_open(end),
                        open_peer: state.is_open(peer(end)),
                        messages_here: state.waiting_at(end),
                        bytes_here: if state.is_stream() { state.queued_bytes(end) } else { 0 },
                        messages_peer: state.waiting_at(peer(end)),
                        receiver: state.waiting[end].is_some(),
                        delivered: state.waiting[end].as_ref().is_some_and(|w| w.delivered.is_some()),
                        holders: None,
                    }),
                    None => Look::Busy,
                }
            }
            Kind::Process | Kind::Job => {
                // SAFETY: as above, the process's `Arc`.
                let process = unsafe { &*(item.object as *const process::Process) };
                Look::Process { pid: process.pid, ended: process::ended_now(process) }
            }
            Kind::Pressure => Look::Ready(crate::pressure::ready()),
            Kind::Starved => Look::Ready(crate::pressure::starved()),
            Kind::Port => {
                // SAFETY: as above, the port's `Arc`.
                let port = unsafe { &*(item.object as *const Port) };
                port.state.try_lock().map_or(Look::Busy, |state| Look::Ready(state.has_pending()))
            }
            // An interrupt line's look may re-arm it: not from the dump.
            Kind::Interrupt => Look::NotLooked,
        };
    }
    Described { note: *note, looks }
}

/// Who holds the other end of each channel a note waits on (cmake-hang-1):
/// every process's handle table searched for an end of the same channel,
/// the other one - by address only, the channel itself never read (this
/// runs after the hazard is let go). A pipe whose writer is a child that
/// ended, still held somewhere, shows here as a holder that is not the
/// child. Tables whose lock is held are skipped; the list's, and none is
/// looked for.
pub fn find_holders(mut described: kernel64::waitnote::Described) -> kernel64::waitnote::Described {
    use kernel64::waitnote::{Look, HOLDERS};
    for (look, item) in described.looks.iter_mut().zip(described.note.kept()) {
        let Look::Channel(channel) = look else { continue };
        if !channel.open_peer {
            continue;
        }
        let (object, other) = (item.object, peer(usize::from(item.end) & 1));
        let mut pids = [0u64; HOLDERS];
        let mut found = 0usize;
        let looked = process::each_table_now(|p, table| {
            let Some(table) = table else { return };
            let holds = table.any(|o, _| matches!(o, Object::Channel(e) if Arc::as_ptr(&e.shared) as usize == object && e.end == other));
            if holds {
                if let Some(slot) = pids.get_mut(found) {
                    *slot = p.pid;
                }
                found += 1;
            }
        });
        channel.holders = looked.then_some((pids, found));
    }
    described
}

/// The waits' one body; `deadline` in nanoseconds of the clock.
fn wait_for(entries: &[(Handle, u64)], deadline: Option<u64>) -> Result<u64, Error> {
    wait_for_noted(entries, deadline, kernel64::waitnote::Note::new(kernel64::waitnote::Call::Wait))
}

/// `wait_for`, its note for the dump begun by the caller (the call, and
/// OBJECT_WAIT_UNLESS's word); the items are added here.
fn wait_for_noted(entries: &[(Handle, u64)], deadline: Option<u64>, mut note: kernel64::waitnote::Note) -> Result<u64, Error> {
    let process = me()?;
    let waitables: Vec<Waitable> = {
        let table = process.handles.lock();
        entries
            .iter()
            .map(|&(h, what)| match (table.get(h, Rights(0))?, what) {
                (Object::Channel(end), abi::wait::READY) => {
                    table.get(h, Rights(rights::RECEIVE))?;
                    Ok(Waitable::Channel(Arc::clone(end)))
                }
                (Object::Channel(end), abi::wait::WRITABLE) => {
                    table.get(h, Rights(rights::SEND))?;
                    Ok(Waitable::Writable(Arc::clone(end)))
                }
                (Object::Process(p), abi::wait::READY) => Ok(Waitable::Process(Arc::clone(p))),
                (Object::Process(p), abi::wait::JOB) => Ok(Waitable::Job(Arc::clone(p))),
                (Object::Interrupt(line), abi::wait::READY) => {
                    table.get(h, Rights(rights::RECEIVE))?;
                    Ok(Waitable::Interrupt(Arc::clone(line)))
                }
                (Object::Pressure, abi::wait::READY) => Ok(Waitable::Pressure),
                (Object::MemoryManager(_), abi::wait::READY) => Ok(Waitable::Starved),
                (Object::Port(port), abi::wait::READY) => {
                    table.get(h, Rights(rights::RECEIVE))?;
                    Ok(Waitable::Port(Arc::clone(port)))
                }
                (_, abi::wait::READY | abi::wait::WRITABLE | abi::wait::JOB) => Err(Error::WrongType),
                _ => Err(Error::InvalidArgument),
            })
            .collect::<Result<_, _>>()?
    };
    let queues: Vec<&crate::threads::WaitQueue> = waitables.iter().map(Waitable::queue).collect();
    // What this waits on, for the dump (cmake-hang-1); dropped before
    // `waitables`, which hold what it names.
    for (waitable, &(handle, _)) in waitables.iter().zip(entries) {
        note.add(waitable.noted(handle));
    }
    let _noted = crate::threads::note_wait(note);
    match wait_until_ns(&queues, deadline, || !waitables.iter().any(Waitable::ready)) {
        crate::threads::Waited::Done => {}
        crate::threads::Waited::Interrupted => return Err(Error::Interrupted),
        crate::threads::Waited::TimedOut => return Err(Error::TimedOut),
    }
    Ok(waitables.iter().position(Waitable::ready).unwrap_or(0) as u64)
}

/// call::MEMORY_PRESSURE (K86): a pressure handle, for any program.
pub fn memory_pressure() -> Result<u64, Error> {
    let handle = me()?.handles.lock().insert(Object::Pressure, Rights(rights::TRANSFER))?;
    Ok(handle as u64)
}

/// call::MEMORY_MANAGER (K86): a manager's handle, for who may end
/// programs: the system handle with KILL. It stays the caller's own.
pub fn memory_manager(system: Handle) -> Result<u64, Error> {
    let me = me()?;
    let mut handles = me.handles.lock();
    match handles.get(system, Rights(rights::KILL))? {
        Object::System => {}
        _ => return Err(Error::WrongType),
    }
    let manager = Arc::new(crate::pressure::Manager::new(me.pid));
    Ok(handles.insert(Object::MemoryManager(manager), Rights(rights::KILL))? as u64)
}

fn require_manager(handle: Handle) -> Result<(), Error> {
    match me()?.handles.lock().get(handle, Rights(rights::KILL))? {
        Object::MemoryManager(_) => Ok(()),
        _ => Err(Error::WrongType),
    }
}

/// call::MEMORY_HOLDERS (K86): who has what. A process that has ended is
/// there until its pages are back: a manager that saw it gone at its exit
/// code looked again too soon, and ended the next one for nothing.
pub fn memory_holders(manager: Handle, out: u64, capacity: u64) -> Result<u64, Error> {
    require_manager(manager)?;
    if capacity > 256 {
        return Err(Error::InvalidArgument);
    }
    let all = process::all();
    let running = || all.iter().filter(|p| p.exit_code().is_none() || p.has_pages());
    let mut words = Vec::new();
    for p in running().take(capacity as usize) {
        let mut name = [0u8; 16];
        let n = p.name.len().min(16);
        name[..n].copy_from_slice(&p.name.as_bytes()[..n]);
        let holder = abi::memory_manager::Holder {
            pid: p.pid,
            name,
            memory: p.account.used() * kernel64::memory::addr::PAGE_SIZE,
            system: p.is_system(),
            waiting: p.waiting_for_memory.load(core::sync::atomic::Ordering::Acquire),
        };
        words.extend_from_slice(&holder.to_words());
    }
    process::copy_to_user(out, &words_to_bytes(&words))?;
    Ok(running().count() as u64)
}

/// call::MEMORY_STOP (K86): process `pid` ended for its memory. Only
/// while a program waits for some.
pub fn memory_stop(manager: Handle, pid: u64) -> Result<u64, Error> {
    require_manager(manager)?;
    if !crate::pressure::starved() {
        return Err(Error::NotFound);
    }
    let target = process::all().into_iter().find(|p| p.pid == pid && p.exit_code().is_none()).ok_or(Error::NotFound)?;
    if process::kill_for_memory(&target) { Ok(0) } else { Err(Error::AccessDenied) }
}

pub fn require_power(handle: Handle) -> Result<(), Error> {
    match me()?.handles.lock().get(handle, Rights(0))? {
        Object::Power => Ok(()),
        _ => Err(Error::WrongType),
    }
}

/// CLOCK_SET (K156): the time of day, by whoever holds the system with
/// WRITE - set, or moved by an offset (ADJUST, slewed when small,
/// ntp-slew-1); written to the real-time clock too, and read back.
pub fn clock_set(system: Handle, value: u64, how: u64) -> Result<u64, Error> {
    if how != abi::clock::SET && how != abi::clock::ADJUST {
        return Err(Error::InvalidArgument);
    }
    match me()?.handles.lock().get(system, Rights(abi::rights::WRITE))? {
        Object::System => {}
        _ => return Err(Error::WrongType),
    }
    let was = crate::clock::realtime();
    let (nanoseconds, answer) = if how == abi::clock::ADJUST {
        let offset = value as i64;
        let target = was.saturating_add_signed(offset);
        match crate::clock::adjust_realtime(offset) {
            // Slewed: the clock reaches `target` over the slew; said
            // here, and the real-time clock written with it now (its
            // whole seconds cannot tell the difference).
            kernel64::slew::How::Slew => {
                kprintln!(
                    "[clock] slewing {} us by process {} (in {} s, never going back)",
                    offset / 1000,
                    crate::process::current().map_or(0, |p| p.pid),
                    kernel64::slew::duration_ns(offset) / 1_000_000_000
                );
                (target, abi::clock::SLEWED)
            }
            kernel64::slew::How::Step => (target, abi::clock::STEPPED),
        }
    } else {
        crate::clock::set_realtime(value);
        (value, abi::clock::STEPPED)
    };
    let seconds = nanoseconds / 1_000_000_000;
    #[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
    let (rtc, name) = (crate::arch::cmos::set(seconds), "the CMOS clock");
    #[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
    let (rtc, name) = (crate::arch::pl031_set(seconds), "the PL031");
    // RISC-V (K169): the Goldfish clock is read at boot, not set yet.
    // LoongArch (K170): its `virt`'s clock (LS7A's RTC) is not read yet.
    // (i686, K175: the PC's CMOS clock, as x86_64's - k175-5b-1.)
    // s390x (K172): the TOD clock is the machine's; not set yet.
    #[cfg(any(target_arch = "riscv64", target_arch = "riscv32", target_arch = "loongarch64", target_arch = "mips64", target_arch = "sparc64", target_arch = "s390x", target_arch = "powerpc64"))]
    let (rtc, name) = (None::<u64>, "no real-time clock that the kernel sets");
    let moved = nanoseconds as i128 - was as i128;
    kprintln!(
        "[clock] set to {} UTC by process {} ({} ms from what it said); {} now says {}",
        kernel64::rtc::Date::from_unix_seconds(seconds),
        crate::process::current().map_or(0, |p| p.pid),
        moved / 1_000_000,
        name,
        rtc.map_or(alloc::string::String::from("nothing"), |seconds| alloc::format!("{} UTC", kernel64::rtc::Date::from_unix_seconds(seconds)))
    );
    Ok(answer)
}

/// KERNEL_DUMP (K222): every CPU's and thread's state to the log -
/// for whoever holds an interrupt line, a device's driver: the
/// keyboard's, on Ctrl+Alt+SysRq. Anyone else could fill the log.
pub fn kernel_dump(interrupt: Handle) -> Result<u64, Error> {
    match me()?.handles.lock().get(interrupt, Rights(0))? {
        Object::Interrupt(_) => {}
        _ => return Err(Error::WrongType),
    }
    crate::dump::dump()?;
    Ok(0)
}

/// CPU_STATE (K256, sched-26): a CPU's state for anyone with a system
/// handle; taking it offline or bringing it back only with POWER on it,
/// which rights::ALL leaves out (so no copy made "with every right" has
/// it). Every request is checked whole first (`hotplug::Cpus::check_*`,
/// host-tested), and refused with nothing changed.
pub fn cpu_state(system: Handle, op: u64, cpu: u64) -> Result<u64, Error> {
    use abi::cpu_state::{GET, OFF, ON};
    use kernel64::hotplug::Refused;
    let refused = |why: Refused| {
        kprintln!("[smp] CPU {cpu}: refused for {} ({why:?})", crate::process::current().map_or(0, |p| p.pid));
        match why {
            Refused::MidChange(_) | Refused::Already => Error::Changed,
            Refused::NoSuchCpu | Refused::KeepsTime | Refused::LastOnline => Error::InvalidArgument,
        }
    };
    match op {
        GET => {
            require_system(system)?;
            let cpu = usize::try_from(cpu).ok().filter(|&cpu| cpu < crate::threads::cpus()).ok_or(Error::InvalidArgument)?;
            Ok(crate::threads::cpu_state(cpu) as u64)
        }
        OFF => {
            require_system_power(system)?; // sched.md Optional: idle-states-1's check, the same
            let cpu = crate::threads::check_offline(cpu).map_err(refused)?;
            match crate::threads::cpu_offline(cpu) {
                Ok(state) => Ok(state as u64),
                Err(why) => {
                    kprintln!("[smp] CPU {cpu}: not taken offline ({why:?})");
                    Err(if why == kernel64::sched::Offline::Busy { Error::Changed } else { Error::InvalidArgument })
                }
            }
        }
        ON => {
            require_system_power(system)?; // sched.md Optional: idle-states-1's check, the same
            let cpu = crate::threads::check_online(cpu).map_err(refused)?;
            if crate::threads::cpu_online(cpu) { Ok(abi::cpu_state::ONLINE) } else { Err(Error::Changed) }
        }
        _ => Err(Error::InvalidArgument),
    }
}

fn require_system(handle: Handle) -> Result<(), Error> {
    match me()?.handles.lock().get(handle, Rights(0))? {
        Object::System => Ok(()),
        _ => Err(Error::WrongType),
    }
}

fn words_to_bytes(words: &[u64]) -> Vec<u8> {
    words.iter().flat_map(|w| w.to_ne_bytes()).collect()
}

pub fn system_info(system: Handle, out: u64) -> Result<u64, Error> {
    require_system(system)?;
    let frames_free = crate::mm::with_memory(|_, f| f.free_frames()) as u64;
    // Never fewer than are free: memory the map did not call usable, given
    // back after the start, would make "used" wrap round.
    let frames_total = crate::mm::memory_frames().max(frames_free);
    let (heap_used, heap_total) = crate::mm::heap_usage();
    let info = abi::SystemInfo {
        ticks: crate::interrupts::ticks(),
        ticks_per_second: crate::interrupts::HZ,
        frames_total,
        frames_free,
        heap_used: heap_used as u64,
        heap_total: heap_total as u64,
        processes: process::all().len() as u64,
        threads: crate::threads::count() as u64,
        channels: live_channels() as u64,
        cpus: crate::threads::cpus() as u64,
        busy_ticks: crate::threads::busy_ticks(),
    };
    // The longer reply (K282 step 2) if the reader asks for it in the
    // first word of `out`, with the room it has; old readers zero it.
    let asked = process::copy_from_user(out, 8)?;
    let first = u64::from_ne_bytes(asked[..8].try_into().unwrap_or([0; 8]));
    let mut words = info.to_words().to_vec();
    // With IRQ_SOURCES_ASK (irq-time-3), the same and then the time by
    // kind, summed over every CPU there is - not only those the room
    // reported. The reader sized its room for abi's NAMES
    // (`words_with_irq_sources`), and the kernel writes exactly those
    // kinds (`irqtime`'s const assert ties Source::COUNT to NAMES), so
    // the reply fits the room. A new kind therefore needs a new ask word
    // (or a room field): the kernel cannot know a smaller room.
    let sources = first & abi::SystemInfo::IRQ_ASK_MASK == abi::SystemInfo::IRQ_SOURCES_ASK;
    let ask = sources || first & abi::SystemInfo::IRQ_ASK_MASK == abi::SystemInfo::IRQ_ASK;
    if ask {
        let there = crate::threads::cpus().min(kernel64::smp::MAX_CPUS);
        let reported = there.min((first & 0xFFFF_FFFF) as usize);
        words.extend([abi::SystemInfo::IRQ_VERSION, there as u64, reported as u64]);
        words.extend((0..reported).map(crate::interrupts::irq_ns));
        if sources {
            let kinds = kernel64::irqtime::Source::ALL.map(|source| (0..there).map(|cpu| crate::interrupts::irq_ns_by_source(cpu, source)).fold(0u64, u64::saturating_add));
            words.push(kinds.len() as u64);
            words.extend(kinds);
        }
    }
    process::copy_to_user(out, &words_to_bytes(&words))?;
    Ok(if ask { words.len() as u64 } else { 0 })
}

/// call::MACHINE_INFO (K227): what the machine is, as text
/// (`machine.rs`); written only if it fits, its length returned either
/// way.
pub fn machine_info(system: Handle, out: u64, capacity: u64) -> Result<u64, Error> {
    require_system(system)?;
    let text = crate::machine::text();
    if text.len() as u64 <= capacity {
        process::copy_to_user(out, text.as_bytes())?;
    }
    Ok(text.len() as u64)
}

/// ENERGY_INFO (K247, K246): what `energies` keeps; the profile set
/// first unless `profile` is abi::energy::KEEP.
pub fn energy_info(system: Handle, out: u64, profile: u64) -> Result<u64, Error> {
    require_system(system)?;
    // The speed cap (energy-cap-1) is thermal protection, not a
    // preference: only the power service's handle (rights::POWER) sets
    // it - `top` and `ps`, which may set a profile, may not lift a cap
    // that holds a hot CPU down.
    if profile & !abi::energy::CAP_MASK == abi::energy::CAP_SET {
        require_system_power(system)?;
    }
    if profile != abi::energy::KEEP && !crate::energies::set_profile(profile) {
        return Err(Error::InvalidArgument);
    }
    // The longer reply (idle-stats-1) if the reader asks for it in the
    // first word of `out`, with the room it has; old readers zero it.
    let asked = process::copy_from_user(out, 8)?;
    let first = u64::from_ne_bytes(asked[..8].try_into().unwrap_or([0; 8]));
    let mut words = crate::energies::info().to_vec();
    if first & abi::energy::IDLE_ASK_MASK == abi::energy::IDLE_ASK {
        let room = ((first & abi::energy::ROOM_MASK) as usize).min(kernel64::smp::MAX_CPUS);
        words.extend(idle_stats(room));
        // The speeds' and the devices' parts (K247, small-power-1),
        // sized by the same room: the reader made space for them
        // (abi::energy::words_with_more).
        if first & abi::energy::MORE != 0 {
            let now = crate::threads::now_ns();
            let table = kernel64::perf::TABLE.try_read().map(|(entries, count, _)| (entries, count));
            words.extend(kernel64::perf::speeds_words(table, crate::threads::cpus(), room, |cpu| kernel64::perf::RESIDENCY.read(cpu, now)));
            words.extend(crate::devices::d_state_words());
        }
    }
    process::copy_to_user(out, &words_to_bytes(&words))?;
    Ok(words.len() as u64)
}

/// The idle states' counters (idle-stats-1, Track A's idle-loop-1): the
/// table in force, and each CPU's.
fn idle_stats(room: usize) -> Vec<u64> {
    #[cfg(target_arch = "x86_64")]
    let tsc_hz = crate::arch::platform::tsc_hz();
    #[cfg(not(target_arch = "x86_64"))]
    let tsc_hz = 0;
    kernel64::idle::stats_words(kernel64::idle::TABLE.try_read(), crate::threads::cpus(), room, tsc_hz, crate::threads::idle_states_on)
}

/// The system handle with DEBUG: HIBERNATE_SNAPSHOT and _RESTORE read
/// and replace all of memory, keys included - not a right the handle
/// every `uses system` program gets has (init keeps it for
/// "system.debug").
fn require_system_debug(system: Handle) -> Result<(), Error> {
    match me()?.handles.lock().get(system, Rights(abi::rights::DEBUG))? {
        Object::System => Ok(()),
        _ => Err(Error::WrongType),
    }
}

/// HIBERNATE_SNAPSHOT (K245): every used frame from 1 MiB up copied,
/// with interrupts off on the boot CPU and every other CPU parked
/// (k245-smp-1), into a new memory
/// object (kernel64::hibernate's layout), handed to the caller - or, when a later boot
/// restores it, abi::hibernate::RESUMED (power-4). Not
/// charged to it: it is the system's, asked on the system handle (with DEBUG), and
/// given back when its handle is closed.
pub fn hibernate_snapshot(system: Handle) -> Result<u64, Error> {
    require_system_debug(system)?;
    #[cfg(target_arch = "x86_64")]
    return hibernate::on_boot_cpu(hibernate::snapshot);
    #[cfg(not(target_arch = "x86_64"))]
    Err(Error::UnknownCall)
}

/// The system handle with POWER (K157): the power hardware - which idle
/// states the CPUs may enter. Only init's "system.power", the power
/// service's (rights::POWER is not in rights::ALL).
fn require_system_power(system: Handle) -> Result<(), Error> {
    match me()?.handles.lock().get(system, Rights(abi::rights::POWER))? {
        Object::System => Ok(()),
        _ => Err(Error::WrongType),
    }
}

/// IDLE_STATES (K157, idle-states-1): the power service's table of idle
/// states, checked against this CPU's CPUID (kernel64::idle, host-tested)
/// and published whole for the idle loop, or refused whole, said in the
/// log either way. One table for every CPU (abi::idle::ALL_CPUS) for now.
pub fn idle_states(system: Handle, cpu: u64, table: u64, count: u64) -> Result<u64, Error> {
    require_system_power(system)?;
    if cpu != abi::idle::ALL_CPUS || count > abi::idle::ENTRIES_MAX as u64 {
        return Err(Error::InvalidArgument);
    }
    #[cfg(target_arch = "x86_64")]
    {
        let bytes = if count == 0 { Vec::new() } else { process::copy_from_user(table, count * abi::idle::ENTRY_BYTES as u64)? };
        let features = crate::arch::energy::idle_features();
        let checked = kernel64::idle::parse(&bytes).and_then(|(entries, n)| kernel64::idle::check(&entries[..n], &features).map(|()| (entries, n)));
        match checked {
            Ok((entries, n)) => {
                kernel64::idle::TABLE.publish(&entries[..n]);
                kprintln!("[idle] every CPU: {}", kernel64::idle::describe(&entries[..n]));
                Ok(n as u64)
            }
            Err(why) => {
                kprintln!("[idle] a table refused: {why}");
                Err(Error::InvalidArgument)
            }
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (table, count);
        Err(Error::UnknownCall)
    }
}

/// PERF_STATES (K157, pss-2): the power service's table of speeds,
/// checked against this CPU (kernel64::perf, host-tested) and published
/// whole for the scheduler, or refused whole, said in the log either
/// way. Where the CPU chooses its own speed (HWP), the table is not
/// used: `limit`'s ratio becomes HWP's maximum on every CPU.
pub fn perf_states(system: Handle, domain: u64, table: u64, count: u64, limit: u64) -> Result<u64, Error> {
    require_system_power(system)?;
    if !matches!(domain, abi::perf::ALL_CPUS | abi::perf::SHARED) || count > abi::perf::ENTRIES_MAX as u64 {
        return Err(Error::InvalidArgument);
    }
    #[cfg(target_arch = "x86_64")]
    {
        use kernel64::perf;
        let bytes = if count == 0 { Vec::new() } else { process::copy_from_user(table, count * abi::perf::ENTRY_BYTES as u64)? };
        let features = crate::arch::energy::perf_features(crate::energies::hwp());
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        let (entries, n) = perf::parse(&bytes).map_err(|why| {
            kprintln!("[perf] a table refused: {why}");
            Error::InvalidArgument
        })?;
        let entries = &entries[..n];
        if let Err(why) = perf::check(entries, limit, &features) {
            kprintln!("[perf] a table refused: {why}");
            return Err(if why == perf::Refusal::NotThisCpu { Error::NotFound } else { Error::InvalidArgument });
        }
        if features.hwp {
            // The CPU ignores IA32_PERF_CTL: only the limit is kept.
            let ratio = entries.get(limit).map_or(0, |e| e.ratio() as u8);
            crate::energies::set_hwp_max(ratio);
            kprintln!("[perf] the CPU chooses its own speed (HWP): the table not used, its fastest allowed ({} MHz) made HWP's maximum", entries.get(limit).map_or(0, |e| e.mhz));
            return Ok(abi::perf::HWP | u64::from(ratio));
        }
        // SHARED (m7-power-1): set before the table, so no CPU chooses
        // from the new table on its own.
        let shared = domain == abi::perf::SHARED;
        perf::GOVERNOR.set_shared(shared);
        perf::TABLE.publish(entries, limit);
        perf::RESIDENCY.clear(crate::threads::now_ns());
        kprintln!("[perf] every CPU: {}{}", perf::describe(entries, limit, &features), if shared { " - one speed for all (the firmware coordinates by software)" } else { "" });
        Ok(n as u64)
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (table, count, limit, domain);
        Err(Error::UnknownCall)
    }
}

/// THROTTLE_STATES (K157, tstates-apply-1): the power service's table of
/// throttling states, checked against this CPU (kernel64::throttle,
/// host-tested); `limit`'s control value written to
/// IA32_CLOCK_MODULATION by every CPU at its next tick, or the table
/// refused whole - said in the log either way, and a change of the
/// state in force said once.
pub fn throttle_states(system: Handle, table: u64, count: u64, limit: u64) -> Result<u64, Error> {
    require_system_power(system)?;
    if count > abi::throttle::ENTRIES_MAX as u64 {
        return Err(Error::InvalidArgument);
    }
    #[cfg(target_arch = "x86_64")]
    {
        use kernel64::throttle;
        let bytes = if count == 0 { Vec::new() } else { process::copy_from_user(table, count * abi::throttle::ENTRY_BYTES as u64)? };
        let (entries, n) = throttle::parse(&bytes).map_err(|why| {
            kprintln!("[throttle] a table refused: {why}");
            Error::InvalidArgument
        })?;
        let entries = &entries[..n];
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        let features = crate::arch::energy::throttle_features();
        if let Err(why) = throttle::check(entries, limit, &features) {
            kprintln!("[throttle] a table refused: {why}");
            return Err(if why == throttle::Refusal::NotThisCpu { Error::NotFound } else { Error::InvalidArgument });
        }
        let control = entries.get(limit).map_or(0, |e| e.control);
        let was = throttle::APPLIED.value();
        if n == 0 && was.is_none() {
            // Never modulated by this kernel: left as the firmware set it.
            return Ok(0);
        }
        throttle::APPLIED.set(control);
        if was != Some(control) {
            if n == 0 {
                kprintln!("[throttle] no table: every CPU at the full clock");
            } else {
                kprintln!("[throttle] every CPU: {}", throttle::describe(entries, limit));
            }
        }
        Ok(n as u64)
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (table, limit);
        Err(Error::UnknownCall)
    }
}

/// HIBERNATE_RESTORE (K245's resume): replaces this boot's memory with
/// the image in `memory` and goes on in it. Returns only if it refused.
pub fn hibernate_restore(system: Handle, memory: Handle) -> Result<u64, Error> {
    require_system_debug(system)?;
    #[cfg(target_arch = "x86_64")]
    return hibernate::on_boot_cpu(|| hibernate::restore(memory));
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = memory;
        Err(Error::UnknownCall)
    }
}

/// Hibernation's two system calls, x86 only (the only snapshots).
#[cfg(target_arch = "x86_64")]
mod hibernate {
    use alloc::sync::Arc;
    use alloc::vec::Vec;

    use kernel64::hibernate::{self as layout, Resume, FIRST_FRAME, HEADER_WORDS};
    use kernel64::memory::addr::{phys_to_virt, physical_offset, PhysAddr, PAGE_SIZE};
    use kernel64::memory::frame::FrameAllocator;

    use super::{me, Error, Handle, MemoryObject, Object, Rights};
    use crate::arch;

    /// What `copy` returns when more became used than the slack allowed.
    const NO_ROOM: u64 = u64::MAX;
    /// Tries at the generator's lock at a resume when a parked CPU did
    /// not come back (keyd-lock-1's fifth review): `pause` and a try
    /// each - tens of milliseconds on hardware, longer under emulation -
    /// then the samples go to the pool instead.
    const LATE_STIR_TRIES: u32 = 1_000_000;

    /// Runs `f` on the boot CPU (k245-smp-1), as S3's SUSPEND does: the
    /// image goes on as the CPU its snapshot was made on, so that must be
    /// the one a restoring boot runs its restore on - the boot CPU in
    /// both, the one the firmware starts and the kernel numbers 0, with
    /// the same local APIC id (the header's `apic_ids`). This thread
    /// moves there for the call, and back to its CPUs after - after a
    /// resume too: its affinity is on its stack, in the image.
    pub fn on_boot_cpu(f: impl FnOnce() -> Result<u64, Error>) -> Result<u64, Error> {
        let me = crate::threads::current();
        let affinity = crate::threads::scheduling(me).map_or(kernel64::sched::ANY_CPU, |(_, a)| a);
        crate::threads::set_affinity(me, 1);
        for _ in 0..100 {
            if arch::cpu() == 0 {
                break;
            }
            crate::threads::yield_now();
        }
        let result = if arch::cpu() == 0 {
            f()
        } else {
            kprintln!("[hibernate] this thread did not get to the boot CPU: nothing done");
            Err(Error::TimedOut)
        };
        crate::threads::set_affinity(me, affinity);
        result
    }

    /// The CPUs this boot runs, as `Resume` holds them: how many, and
    /// their local APIC ids in the kernel's order, hashed.
    fn cpus_now() -> (u64, u64) {
        let cpus = crate::threads::cpus();
        let ids = (0..cpus).map(|cpu| arch::smp::apic_id_of(cpu).unwrap_or(u32::MAX));
        (cpus as u64, layout::apic_ids_hash(ids))
    }

    /// What the copy inside `arch::hibernate::save` works from: it is
    /// called through the assembly, so with one pointer.
    struct Copy<'a> {
        frames: &'a FrameAllocator,
        own: &'a [u64],
        pages: &'a [PhysAddr],
        total: u64,
        count_most: u64,
        index: u64,
    }

    /// The copy: every used frame from FIRST_FRAME up but the
    /// snapshot's own, into the snapshot's pages; their numbers into
    /// its index. Its count, or NO_ROOM.
    extern "C" fn copy(argument: *mut u8) -> u64 {
        // SAFETY: `snapshot`'s `Copy`, alive across `save`.
        let c = unsafe { &*argument.cast::<Copy>() };
        let page = |n: u64| phys_to_virt(c.pages[n as usize]).as_mut_ptr::<u8>();
        let mut count = 0u64;
        for n in FIRST_FRAME..c.total {
            let at = PhysAddr::new(n * PAGE_SIZE);
            if c.frames.is_free(at) || c.own[n as usize / 64] & (1 << (n % 64)) != 0 {
                continue;
            }
            if count >= c.count_most || c.index + count >= c.pages.len() as u64 {
                return NO_ROOM;
            }
            // SAFETY: a used frame of RAM, through the direct map, read
            // only; the destination is the snapshot's own frame, which
            // nothing else can see yet.
            unsafe {
                core::ptr::copy_nonoverlapping(phys_to_virt(at).as_ptr::<u8>(), page(c.index + count), PAGE_SIZE as usize);
                let word = (HEADER_WORDS as u64 + count) * 8;
                page(word / PAGE_SIZE).add((word % PAGE_SIZE) as usize).cast::<u64>().write_unaligned(n);
            }
            count += 1;
        }
        count
    }

    pub fn snapshot() -> Result<u64, Error> {
        // Refused, before anything is copied, while an IOMMU unit
        // translates or remaps (k221-rest-2's ninth and tenth reviews):
        // answered with its own value, which the program tells apart.
        // (`park_for_snapshot` checks too, as its own guard.)
        if arch::suspend::iommu_on() {
            kprintln!("[hibernate] no snapshot: an IOMMU unit translates or remaps interrupts, and its state is not put back after a restore yet");
            return Ok(abi::hibernate::REFUSED_FOR_IOMMU);
        }
        let process = me()?;
        if process.handles.lock().room() == 0 {
            return Err(Error::TooManyHandles);
        }
        let (total, free) = crate::mm::with_frames(|f| (f.total_frames() as u64, f.free_frames() as u64));
        let pages = layout::pages_for(total - free, PAGE_SIZE, 1024);
        let object = MemoryObject::new(pages).ok_or(Error::OutOfMemory)?;
        // The snapshot's own frames, by number: not copied.
        let mut own = alloc::vec![0u64; (total as usize).div_ceil(64)];
        for frame in object.frames() {
            let n = frame.as_u64() / PAGE_SIZE;
            if let Some(word) = own.get_mut(n as usize / 64) {
                *word |= 1 << (n % 64);
            }
        }
        let count_most = pages - layout::index_pages(pages, PAGE_SIZE);
        let index = layout::index_pages(count_most, PAGE_SIZE);
        let (entry, _) = arch::hibernate::resume_entry();
        let text = arch::hibernate::text();
        let text_hash = layout::fnv(text);
        let clock_ns = crate::clock::monotonic();
        let (cpus, apic_ids) = cpus_now();
        // The copy: nothing else runs while it is made - not the timer,
        // not a device's interrupt, not another CPU, each parked first
        // (k245-smp-1): it saved its state, in memory and so in the
        // copy, and halted with interrupts off, holding no IrqLock. One
        // that does not stop in time (its interrupts off, waiting for
        // this one, whose are off too) fails the snapshot, never hangs
        // it. Inside the frames' lock (`is_free` is read throughout), so
        // the image has it held - and when it is resumed, `save` returns
        // RESUMED inside it, and leaving this closure lets it go as now.
        let were_enabled = arch::disable_interrupts();
        // SAFETY: on the boot CPU (`on_boot_cpu`), interrupts off;
        // `unpark_after_snapshot` follows on every path below.
        let parked = match unsafe { arch::suspend::park_for_snapshot() } {
            Ok(parked) => parked,
            Err(why) => {
                arch::restore_interrupts(were_enabled);
                kprintln!("[hibernate] no snapshot: {why}");
                return Err(Error::TimedOut);
            }
        };
        let copied = crate::mm::with_frames(|f| {
            let mut work = Copy { frames: f, own: &own, pages: object.frames(), total, count_most, index };
            // SAFETY: interrupts off, the other CPUs parked; `copy`
            // switches nothing and returns.
            unsafe { arch::hibernate::save(copy, (&raw mut work).cast()) }
        });
        if copied == arch::hibernate::RESUMED {
            // A later boot restored this image, and the kernel goes on
            // from here: its clock from where it stopped (the counter
            // under it is the new boot's), interrupts as they were.
            crate::clock::resume_at(clock_ns);
            // The random numbers stirred again (keyd-lock-1's third
            // review): the image's generator is the one that went on
            // after the snapshot in the boot that made it. Under its lock
            // (fourth review): here, before the parked CPUs go on, if it
            // is free - else after, as the one that held it lets it go.
            let early = crate::random::resumed(crate::random::Resume::Now);
            // Each CPU's NMI watchdog counter set again at its next tick:
            // the restoring boot stopped its own before the copy, or had
            // none, while this image's NMI_ARMED says what the saving boot
            // had (nmi-watchdog-1's review).
            arch::watchdog::nmi_forget();
            // The timer started again from now, as after S3: its next
            // tick was remembered as a count of the old boot's TSC, and
            // the APIC holds what the restoring boot last set - so the
            // timer could be set for nothing, or for seconds on, and
            // every sleeper (fs's included) stood still with the tick
            // count stopped at the snapshot's (hibernate-user64,
            // k245-user-1).
            arch::platform::rearm_this_cpu();
            // The CPUs the snapshot parked, started again by INIT-SIPI as
            // after S3 (k245-smp-1): the restoring boot left each in
            // INIT's wait (`suspend::stop_for_restore`), and each goes on
            // from its own saved state, in the thread it was parked in.
            // SAFETY: the boot CPU, interrupts off, the frames' lock let
            // go when the closure above returned.
            let back = unsafe { arch::suspend::unpark_after_snapshot(&parked) };
            arch::restore_interrupts(were_enabled);
            // Should be unreachable (`random::resumed`): no CPU is parked
            // holding an IrqLock. Waiting for the lock only when every
            // parked CPU came back; else a bounded number of tries, then
            // the pool (fifth review).
            let said = match early {
                crate::random::Resumed::Busy if back as u64 + 1 >= cpus => crate::random::resumed(crate::random::Resume::Wait),
                crate::random::Resumed::Busy => crate::random::resumed(crate::random::Resume::Tries(LATE_STIR_TRIES)),
                done => done,
            };
            let late = matches!(early, crate::random::Resumed::Busy);
            kprintln!("[hibernate] resumed: the snapshot made at {} ms of uptime goes on", clock_ns / 1_000_000);
            match said {
                crate::random::Resumed::Stirred(from_cpu) if !late => kprintln!("[hibernate] resumed: random numbers stirred again ({from_cpu} from the CPU)"),
                crate::random::Resumed::Stirred(from_cpu) => kprintln!("[hibernate] resumed: random numbers stirred again ({from_cpu} from the CPU), after the other CPUs went on: the generator was busy at the snapshot"),
                crate::random::Resumed::Pool(from_cpu) => kprintln!("[hibernate] resumed: WARNING: the generator's lock stayed taken and a CPU did not come back: the new samples went to the pool, stirred in at the next request ({from_cpu} from the CPU)"),
                crate::random::Resumed::Busy => {}
            }
            if cpus > 1 {
                kprintln!("[hibernate] resumed: {back} of {} other CPUs started again", cpus - 1);
            }
            drop(object);
            return Ok(abi::hibernate::RESUMED);
        }
        // SAFETY: as for the resume above.
        let back = unsafe { arch::suspend::unpark_after_snapshot(&parked) };
        arch::restore_interrupts(were_enabled);
        if cpus > 1 {
            kprintln!("[hibernate] snapshot: {back} of {} other CPUs parked for the copy and started again", cpus - 1);
        }
        if copied == NO_ROOM {
            return Err(Error::OutOfMemory);
        }
        let count = copied;
        let resume = Resume {
            entry,
            entry_physical: arch::mmu::kernel_physical(entry),
            cr3: arch::hibernate::saved_cr3(),
            text_hash,
            text_bytes: text.len() as u64,
            clock_ns,
            cpus,
            apic_ids,
            cpu_needs: arch::hibernate::cpu_uses(),
        };
        // The header: the index as laid out (room for `count_most`
        // numbers), which may be more than `count` needs.
        let words = layout::header(total, count, index, PAGE_SIZE, &resume);
        let first = phys_to_virt(object.frames()[0]).as_mut_ptr::<u64>();
        for (i, w) in words.iter().enumerate() {
            // SAFETY: the object's first page, its own.
            unsafe { first.add(i).write(*w) };
        }
        let handle = process.handles.lock().insert(Object::Memory(Arc::new(object)), Rights::ALL);
        handle
    }

    /// The restore's frames: taken from the allocator, none of them one
    /// an image page goes to.
    struct Safe {
        frames: Vec<PhysAddr>,
        used: usize,
    }

    impl Safe {
        fn take(&mut self) -> Option<PhysAddr> {
            let frame = *self.frames.get(self.used)?;
            self.used += 1;
            Some(frame)
        }

        /// A page taken and zeroed.
        fn zeroed(&mut self) -> Option<PhysAddr> {
            let frame = self.take()?;
            // SAFETY: a frame just allocated for this, through the
            // direct map.
            unsafe { core::ptr::write_bytes(phys_to_virt(frame).as_mut_ptr::<u8>(), 0, PAGE_SIZE as usize) };
            Some(frame)
        }
    }

    const PRESENT_WRITABLE: u64 = 0b11;
    const LARGE: u64 = 1 << 7;
    const ADDRESS: u64 = 0x000f_ffff_ffff_f000;
    const LARGE_PAGE: u64 = 2 << 20;

    /// `table`'s entry `index`: the next table down, made if missing;
    /// None if it is a large page (two mappings that collide).
    fn down(table: PhysAddr, index: u64, safe: &mut Safe) -> Option<PhysAddr> {
        let entry = phys_to_virt(table).as_mut_ptr::<u64>();
        // SAFETY: a table of the restore's own, one of its 512 entries.
        unsafe {
            let e = entry.add(index as usize).read();
            if e & 1 == 0 {
                let next = safe.zeroed()?;
                entry.add(index as usize).write(next.as_u64() | PRESENT_WRITABLE);
                Some(next)
            } else if e & LARGE != 0 {
                None
            } else {
                Some(PhysAddr::new(e & ADDRESS))
            }
        }
    }

    /// Maps `virt` to `phys` in the tree at `root`: a 2 MiB page if
    /// `large`, else 4 KiB; executable (no NX bit), supervisor only.
    /// None if it collides with a mapping already there.
    fn map(root: PhysAddr, virt: u64, phys: u64, large: bool, safe: &mut Safe) -> Option<()> {
        let at = |shift: u32| (virt >> shift) & 511;
        let pdpt = down(root, at(39), safe)?;
        let pd = down(pdpt, at(30), safe)?;
        let (table, index, entry) = if large {
            (pd, at(21), phys | PRESENT_WRITABLE | LARGE)
        } else {
            (down(pd, at(21), safe)?, at(12), phys | PRESENT_WRITABLE)
        };
        let slot = phys_to_virt(table).as_mut_ptr::<u64>();
        // SAFETY: as in `down`.
        unsafe {
            if slot.add(index as usize).read() & 1 != 0 {
                return None;
            }
            slot.add(index as usize).write(entry);
        }
        Some(())
    }

    /// The image's word `w` (header, then index), from its pages.
    fn word(pages: &[PhysAddr], w: u64) -> u64 {
        let at = w * 8;
        // SAFETY: inside the object's pages (the caller checks the page
        // exists through `get`), through the direct map.
        pages.get((at / PAGE_SIZE) as usize).map_or(0, |p| unsafe {
            phys_to_virt(*p).as_ptr::<u8>().add((at % PAGE_SIZE) as usize).cast::<u64>().read_unaligned()
        })
    }

    pub fn restore(memory: Handle) -> Result<u64, Error> {
        // As `snapshot`: the units would go on walking this boot's
        // tables, which the image overwrites (`stop_for_restore` checks
        // too, as its own guard). This boot goes on.
        if arch::suspend::iommu_on() {
            kprintln!("[hibernate] not restored: an IOMMU unit translates or remaps interrupts here, and the image would overwrite its tables - this boot goes on");
            return Ok(abi::hibernate::REFUSED_FOR_IOMMU);
        }
        let object = match me()?.handles.lock().get(memory, Rights(abi::rights::READ))? {
            Object::Memory(object) => Arc::clone(object),
            _ => return Err(Error::WrongType),
        };
        let pages = object.frames();
        let words: Vec<u64> = (0..HEADER_WORDS as u64).map(|w| word(pages, w)).collect();
        let header = layout::read_header(&words, pages.len() as u64).ok_or(Error::InvalidArgument)?;
        let total = crate::mm::with_frames(|f| f.total_frames() as u64);
        let (entry, entry_code) = arch::hibernate::resume_entry();
        let text = arch::hibernate::text();
        // Only an image of this kernel, on a machine with this memory.
        // Its `hibernate_resume` where this kernel's is, give or take
        // the loader's virtual move (K135, k135-kaslr-3): each boot may
        // run the kernel at another 2 MiB step, so the image's address
        // and this boot's need only be the same place in the image -
        // the text is checked byte for byte below (none of it is
        // relocated: only data holds addresses).
        let moved = header.resume.entry.wrapping_sub(entry);
        let same_place = moved.is_multiple_of(2 << 20) && header.resume.entry >= crate::mm::KERNEL_WINDOW;
        let same_kernel = same_place && header.resume.text_bytes == text.len() as u64 && header.resume.text_hash == layout::fnv(text);
        if header.page != PAGE_SIZE || header.frames != total || !same_kernel {
            kprintln!("[hibernate] not restored: the image is of another kernel, or of a machine with other memory");
            return Err(Error::InvalidArgument);
        }
        let (cpus, apic_ids) = cpus_now();
        if header.resume.cpus != cpus || header.resume.apic_ids != apic_ids {
            let plural = if header.resume.cpus == 1 { "" } else { "s" };
            kprintln!("[hibernate] not restored: the image was made with {} CPU{plural}, this boot runs {cpus} (or as many, numbered otherwise)", header.resume.cpus);
            return Err(Error::InvalidArgument);
        }
        // Its kernel's CR4 bits are put back at the resume (K252):
        // FSGSBASE and PCIDE, each only on a CPU that has it - setting
        // one this CPU lacks would fault past the point of no return.
        let lacking = layout::lacking(header.resume.cpu_needs, arch::hibernate::cpu_offers());
        if lacking != 0 {
            let fsgsbase = if lacking & layout::cpu::FSGSBASE != 0 { " FSGSBASE" } else { "" };
            let pcid = if lacking & layout::cpu::PCID != 0 { " PCIDs" } else { "" };
            kprintln!("[hibernate] not restored: the image's kernel used{fsgsbase}{pcid}, which this CPU does not have - this boot goes on");
            return Err(Error::InvalidArgument);
        }
        let count = header.count;
        let numbers: Vec<u64> = (0..count).map(|k| word(pages, HEADER_WORDS as u64 + k)).collect();
        if !layout::index_valid(&numbers, total) {
            return Err(Error::InvalidArgument);
        }
        // The code jumped to, as the image has it: this kernel's own.
        let at = header.resume.entry_physical;
        let k = numbers.binary_search(&(at / PAGE_SIZE)).map_err(|_| Error::InvalidArgument)?;
        let offset = (at % PAGE_SIZE) as usize;
        let n = entry_code.len().min(PAGE_SIZE as usize - offset);
        // SAFETY: inside the image's page k, through the direct map.
        let there = unsafe { core::slice::from_raw_parts(phys_to_virt(pages[(header.index + k as u64) as usize]).as_ptr::<u8>().add(offset), n) };
        if there != &entry_code[..n] {
            return Err(Error::InvalidArgument);
        }

        // Frames to work in that no image page goes to: copies of the
        // object's pages that lie in frames the image goes to, the list,
        // the trampoline, its tables. A page of the object in any other
        // frame is copied from where it is (fs-cache-2): nothing is
        // written there. A copy of every page took as many free frames
        // again as the image - twice the image in all, beside this boot's
        // own memory - and a 92 MiB image did not resume at 256 MiB.
        let taken = layout::destinations(&numbers, total);
        let copies = &pages[header.index as usize..(header.index + count) as usize];
        let aside = copies.iter().filter(|frame| layout::is_destination(&taken, frame.as_u64() / PAGE_SIZE)).count() as u64;
        let list_pages = layout::list_pages(count, PAGE_SIZE);
        let gigabytes = (total * PAGE_SIZE).div_ceil(1 << 30);
        let tables = 1 + 2 + gigabytes + 3 + 2;
        let needed = (aside + list_pages + 1 + tables) as usize;
        // Both reserved before the frames' lock is taken: the heap may
        // need frames itself.
        let mut safe = Safe { frames: Vec::with_capacity(needed), used: 0 };
        let mut passed: Vec<PhysAddr> = Vec::with_capacity(count as usize + 1);
        crate::mm::with_frames(|f| {
            while safe.frames.len() < needed && passed.len() < passed.capacity() {
                let Some(frame) = f.allocate() else { break };
                if layout::is_destination(&taken, frame.as_u64() / PAGE_SIZE) {
                    passed.push(frame);
                } else {
                    safe.frames.push(frame);
                }
            }
        });
        let give_back = |safe: &Safe, passed: &[PhysAddr]| {
            crate::mm::with_frames(|f| safe.frames.iter().chain(passed).for_each(|&frame| f.free(frame)));
        };
        // The image kernel's way back in, at its own address (where its
        // own tables, loaded there, map its code): not this boot's, when
        // the loader moved the two boots' kernels differently (K135).
        let entry = header.resume.entry;
        let built = build(&header, pages, &numbers, &taken, &mut safe, entry, entry_code.len() as u64);
        let Some((pairs, list, trampoline, root)) = built else {
            give_back(&safe, &passed);
            return Err(Error::OutOfMemory);
        };

        // The endpoints, found now: the scan allocates, and from the
        // park on below nothing should need more than an IrqLock.
        let mut config = arch::pci::Config;
        let endpoints: Vec<_> = kernel64::pci::scan(&mut config).into_iter().filter(|d| d.header_type & 0x7f == 0).map(|d| d.address).collect();
        let were_enabled = arch::disable_interrupts();
        // The other CPUs out of the way first (k245-smp-1): parked, then
        // in INIT's wait, where nothing of theirs runs or reads memory
        // while the image is copied over this kernel - and from where the
        // image's kernel starts them again by INIT-SIPI. One that does not
        // stop in time refuses the restore with everything still running
        // here: interrupts on again, the frames given back, the image
        // left for another try.
        // SAFETY: on the boot CPU (`on_boot_cpu`), interrupts off, and
        // after Ok nothing below but the restore.
        if let Err(why) = unsafe { arch::suspend::stop_for_restore() } {
            arch::restore_interrupts(were_enabled);
            give_back(&safe, &passed);
            kprintln!("[hibernate] not restored: {why}");
            return Err(Error::TimedOut);
        }
        // No device may write memory from here: the image's drivers
        // will find their devices stopped, not writing into memory
        // that is now someone else's (power-4's journal: restarting
        // them is the next step).
        for address in endpoints {
            crate::devices::bus_master(address, false);
        }
        // Only now, with no other CPU running and no device writing, the
        // image's pages that lie in frames it goes to are copied aside
        // (hibernate-sim-1): the trampoline reads the others where they
        // are, at the jump, and both are read with nothing able to write
        // the image in between. (The park and the devices' stop are not
        // moved before `build`: once stopped, the other CPUs are in
        // INIT's wait and cannot be given back, so a `build` that ran out
        // of frames there could not refuse the restore and go on.)
        for pair in &pairs {
            let Some(aside) = pair.aside else { continue };
            // SAFETY: two distinct frames (`from` is no image page's
            // destination, `aside` is one), through the direct map.
            unsafe { core::ptr::copy_nonoverlapping(phys_to_virt(PhysAddr::new(aside)).as_ptr::<u8>(), phys_to_virt(PhysAddr::new(pair.from)).as_mut_ptr::<u8>(), PAGE_SIZE as usize) };
        }
        kprintln!("[hibernate] {aside} of the image's pages were in frames it goes to, and were copied aside; the other {} are read where they are", count - aside);
        kprintln!("[hibernate] restoring {count} pages: this boot ends here");
        // Sent before this boot goes, as at a power-off: what is still
        // queued sits in memory the image overwrites. It came out only
        // while the port's interrupt emptied the queue faster than the
        // next lines ran (hibernate64-test, serial-share-1). Polled, so
        // with interrupts off as here.
        crate::console::drain();
        // KVM must not write this kernel's paravirtual EOI word once
        // the image's pages are over it: this CPU's word, the others'
        // given back as they were parked (`stop_for_restore`).
        arch::pv_eoi_off_here();
        // Nor may the NMI watchdog's counter raise an NMI from here: the
        // restore's tables map neither this kernel's IDT nor its handler,
        // so an NMI during the copy would fault into a triple fault and
        // reset the machine, the hibernated session lost (nmi-watchdog-1's
        // review). The resumed kernel sets its own counter again
        // (`nmi_forget` in `snapshot`). The other CPUs stopped theirs as
        // they were parked.
        arch::watchdog::nmi_off_here(arch::cpu());
        // SAFETY: `enter` switches to the restore's tables (which map
        // its own page as now) and jumps to the trampoline's code,
        // copied into a frame of its own and mapped executable there;
        // everything it touches is in frames no image page goes to. It
        // does not return.
        unsafe {
            let enter: extern "C" fn(u64, u64, u64, u64, u64, u64) -> ! = core::mem::transmute(arch::hibernate::enter());
            enter(phys_to_virt(list).as_u64(), physical_offset(), header.resume.cr3, entry, root.as_u64(), phys_to_virt(trampoline).as_u64())
        }
    }

    /// Safe frames for the pages that lie in frames the image goes to
    /// (`taken`) - copied there by `restore` once nothing else runs; the
    /// others stay where they are, the list's sources as they are - the
    /// list of where each goes, the trampoline's code and its tables:
    /// (the pairs, the list's first page, the trampoline's, the tables'
    /// root). None if out of frames, or the mappings collide.
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn build(header: &layout::Header, pages: &[PhysAddr], numbers: &[u64], taken: &[u64], safe: &mut Safe, entry: u64, entry_bytes: u64) -> Option<(Vec<layout::Pair>, PhysAddr, PhysAddr, PhysAddr)> {
        // Which pages are copied aside and where each is read from
        // (`layout::restore_pairs`, host-tested on random layouts:
        // hibernate-sim-1).
        let pairs = layout::restore_pairs(numbers, |k| pages[header.index as usize + k].as_u64(), taken, PAGE_SIZE, || safe.take().map(|f| f.as_u64()))?;
        let list: Vec<PhysAddr> = (0..layout::list_pages(numbers.len() as u64, PAGE_SIZE)).map(|_| safe.zeroed()).collect::<Option<_>>()?;
        for (p, &page) in list.iter().enumerate() {
            let next = list.get(p + 1).map_or(0, |n| n.as_u64());
            let words = layout::list_page_words(&pairs, p, next, PAGE_SIZE);
            // SAFETY: a list page of the restore's own; 2 + 2 * per words
            // at most (per = PAGE / 16 - 1), within the page.
            unsafe { core::ptr::copy_nonoverlapping(words.as_ptr(), phys_to_virt(page).as_mut_ptr::<u64>(), words.len()) };
        }
        let code = arch::hibernate::trampoline();
        let trampoline = safe.zeroed()?;
        // SAFETY: the trampoline's few dozen bytes into its own page.
        unsafe { core::ptr::copy_nonoverlapping(code.as_ptr(), phys_to_virt(trampoline).as_mut_ptr::<u8>(), code.len()) };
        // The tables: this boot's direct map (where the trampoline, the
        // list and the copies are reached) and the image kernel's
        // `hibernate_resume` at its own address.
        let root = safe.zeroed()?;
        let end = (header.frames * PAGE_SIZE).div_ceil(LARGE_PAGE) * LARGE_PAGE;
        let mut at = 0;
        while at < end {
            map(root, physical_offset() + at, at, true, safe)?;
            at += LARGE_PAGE;
        }
        // The stub that switches to these tables: this kernel's own page.
        let enter = arch::hibernate::enter();
        map(root, enter, arch::mmu::kernel_physical(enter), false, safe)?;
        let first = entry & !(PAGE_SIZE - 1);
        let last = (entry + entry_bytes - 1) & !(PAGE_SIZE - 1);
        let physical = header.resume.entry_physical & !(PAGE_SIZE - 1);
        let mut page = first;
        while page <= last {
            map(root, page, physical + (page - first), false, safe)?;
            page += PAGE_SIZE;
        }
        Some((pairs, list[0], trampoline, root))
    }
}

/// THERMAL_INFO (K243): the temperatures `thermals` keeps.
pub fn thermal_info(system: Handle, out: u64, capacity: u64) -> Result<u64, Error> {
    require_system(system)?;
    if capacity > abi::thermal::CPUS_MAX as u64 {
        return Err(Error::InvalidArgument);
    }
    let mut header = [0u64; abi::thermal::HEADER_WORDS];
    let mut cpus = alloc::vec![0u64; capacity as usize];
    let count = crate::thermals::info(&mut header, &mut cpus);
    let mut words = header.to_vec();
    words.extend_from_slice(&cpus);
    process::copy_to_user(out, &words_to_bytes(&words))?;
    Ok(count as u64)
}

pub fn process_list(system: Handle, out: u64, capacity: u64) -> Result<u64, Error> {
    require_system(system)?;
    if capacity > 256 {
        return Err(Error::InvalidArgument);
    }
    let all = process::all();
    let mut words = Vec::new();
    for p in all.iter().take(capacity as usize) {
        let mut name = [0u8; 16];
        let n = p.name.len().min(16);
        name[..n].copy_from_slice(&p.name.as_bytes()[..n]);
        // Memory, threads and handles too, for `top` (K141).
        let entry = abi::ProcessEntry {
            pid: p.pid,
            name,
            exit_code: p.exit_code(),
            cpu_ns: p.cpu_ns(),
            memory: p.account.used() * kernel64::memory::addr::PAGE_SIZE,
            threads: p.thread_count() as u64,
            handles: p.handles.lock().len() as u64,
            wakeups: p.wakeups(),
            // Which group it is in (K100): a number to show, never the
            // group itself - a group is reached only by a handle to it.
            group: p.sched_group().outer_id(),
        };
        words.extend_from_slice(&entry.to_words());
    }
    process::copy_to_user(out, &words_to_bytes(&words))?;
    Ok(all.len() as u64)
}

// ---- ports (K?-port, TheTaaJ ipc-2) ----------------------------------------
//
// One wait for any number of channels. `object_wait` joins the wait queue
// of every handle it is given, and checks each: its cost grows with them,
// and it takes at most WAIT_HANDLES_MAX. A port is one queue. Each channel
// end bound to it keeps a note (`Watch`) and, when it becomes ready,
// queues the binding's key at the port; a wait takes keys from the queue.
// What a wait costs grows with the keys that are ready, not with those
// bound.
//
// A key, once handed out, sleeps until it is bound again (one-shot): with
// several threads waiting on one port, one channel is served by one of
// them at a time, and a key cannot be handed out twice for one message.
// A key handed out is checked first: a queued key whose channel is no
// longer ready (its message taken meanwhile) is passed over, and stays
// armed.

pub struct Port {
    state: IrqLock<PortState>,
    waiters: WaitQueue,
    /// Whose it is: counted as a channel (K103).
    account: Option<Arc<Account>>,
}

/// The keys: bound, armed, queued (`kernel64::portkeys`, whose claim
/// keeps a hand-out one - reply-match-1).
type PortState = kernel64::portkeys::Keys<Binding>;

struct Binding {
    end: alloc::sync::Weak<ChannelEnd>,
    what: u64,
    /// The handle the binder named the end by (K251, k251-port-1): what
    /// port_reply_receive takes the key's message through - if that
    /// handle still names this end, with RECEIVE, in the table of the
    /// process that waits. A number only: it holds nothing.
    handle: Handle,
}

impl Port {
    /// `key`'s channel is ready: queued, if armed and not queued yet;
    /// the port's first waiter woken as `placement` says (ipc-direct-1).
    fn post(&self, key: u64, placement: Placement) {
        if self.state.lock().post(key) {
            self.waiters.wake_all_placed(placement);
        }
    }

    /// `post`, nobody woken (QUIET_END's close, speed-read-1): the key
    /// waits in the queue for the waiter's next wait - which finds it
    /// there at once, `has_pending` - or for a post that wakes.
    fn post_quiet(&self, key: u64) {
        self.state.lock().post(key);
    }

    fn has_pending(&self) -> bool {
        self.state.lock().has_pending()
    }

    /// `key` armed again, bound as it was (K251, port_reply_receive's
    /// REARM): what port_bind of the same key to the same end, for the
    /// same `what`, through the same handle, does - the end's note of the
    /// port is there already, as that bind would leave it - and queued
    /// now if ready. Only for a binder: the handle the key was bound with
    /// must still name that end in `process`'s table, with the right
    /// port_bind wants of it (RECEIVE for READY, SEND for WRITABLE) - so a
    /// process the port was handed to, or one that has closed its handle
    /// while the end lives on elsewhere, cannot keep a key it could not
    /// bind armed (and so learn of that end's messages). NotFound for a
    /// key not bound or bound since to another end; an end closed
    /// everywhere: the binding goes, as `take` lets it go, and NotFound;
    /// the handle's own refusal if it no longer names that end so.
    fn rearm(&self, key: u64, process: &process::Process) -> Result<(), Error> {
        let (weak, what, handle) = {
            let state = self.state.lock();
            let binding = state.get(key).ok_or(Error::NotFound)?;
            (binding.end.clone(), binding.what, binding.handle)
        };
        let end = weak.upgrade();
        let needed = kernel64::portwhat::right_for(what).unwrap_or(rights::RECEIVE);
        let held = || process.handles.lock().get(handle, Rights(needed)).and_then(Object::channel).map(Arc::as_ptr);
        match kernel64::portreply::rearm(end.as_ref().map(Arc::as_ptr), held) {
            kernel64::portreply::Rearm::Arm => {}
            kernel64::portreply::Rearm::Refused(error) => return Err(error),
            kernel64::portreply::Rearm::Gone => {
                let mut state = self.state.lock();
                if state.get(key).is_some_and(|binding| binding.end.ptr_eq(&weak)) {
                    state.remove(key);
                }
                return Err(Error::NotFound);
            }
        }
        let Some(end) = end else { return Err(Error::NotFound) };
        self.arm_bound(key, end, what)
    }

    /// `key` armed, and queued if its end is ready - only if it is still
    /// bound to `end` for `what`: a port_bind meanwhile (to another end,
    /// or another `what`) armed it itself. NotFound otherwise.
    fn arm_bound(&self, key: u64, end: Arc<ChannelEnd>, what: u64) -> Result<(), Error> {
        let still = |binding: &Binding| core::ptr::eq(binding.end.as_ptr(), Arc::as_ptr(&end)) && binding.what == what;
        if !self.state.lock().arm(key, still) {
            return Err(Error::NotFound);
        }
        let ready = if what == abi::wait::WRITABLE { Waitable::Writable(end) } else { Waitable::Channel(end) }.ready();
        if ready {
            self.post(key, Placement::Plain);
        }
        Ok(())
    }

    /// The end `key` is bound READY (or QUIET_END, a READY that wakes
    /// nobody for a close) to and the handle it was bound with, if it is
    /// (port_reply_receive's take).
    fn bound_ready(&self, key: u64) -> Option<(Arc<ChannelEnd>, Handle)> {
        let state = self.state.lock();
        let binding = state.get(key).filter(|binding| kernel64::portwhat::as_ready(binding.what))?;
        Some((binding.end.upgrade()?, binding.handle))
    }

    /// `handout` of `key` given back: its waiter could not be told of it
    /// (the words for it not writable after all). Armed again, and
    /// queued if its end is ready - only if that hand-out is still the
    /// key's last and it was not armed since (`portkeys::Keys::give_back`):
    /// otherwise the key would stay disarmed with nobody holding it, until
    /// bound again (tick-window-2).
    fn give_back(&self, key: u64, handout: kernel64::portkeys::Handout) {
        let (weak, what) = {
            let mut state = self.state.lock();
            if !state.give_back(key, handout) {
                return;
            }
            let Some(binding) = state.get(key) else { return };
            (binding.end.clone(), binding.what)
        };
        // Closed by its holder meanwhile: the binding goes - if it is
        // still that one - as `take` lets one go. Left, it would wait for
        // a post that a closed end never makes (second review).
        let Some(end) = weak.upgrade() else {
            let mut state = self.state.lock();
            if state.get(key).is_some_and(|binding| binding.end.ptr_eq(&weak)) {
                state.remove(key);
            }
            return;
        };
        let ready = if what == abi::wait::WRITABLE { Waitable::Writable(end) } else { Waitable::Channel(end) }.ready();
        if ready {
            self.post(key, Placement::Plain);
        }
    }

    /// Up to `capacity` keys whose channels are ready now, each disarmed,
    /// with its hand-out (for `give_back`).
    fn take(&self, capacity: usize) -> Vec<(u64, kernel64::portkeys::Handout)> {
        let mut taken = Vec::new();
        loop {
            // A key at a time: its channel is asked without the port's
            // lock, which the channel's watches take after their own.
            let (key, end, what) = {
                let mut state = self.state.lock();
                if taken.len() == capacity {
                    break;
                }
                let Some(key) = state.pop() else { break };
                let Some(binding) = state.get(key) else { continue };
                (key, binding.end.clone(), binding.what)
            };
            let Some(end) = end.upgrade() else {
                // Closed by its holder: the binding goes - if it is still
                // that one.
                let mut state = self.state.lock();
                if state.get(key).is_some_and(|binding| binding.end.ptr_eq(&end)) {
                    state.remove(key);
                }
                continue;
            };
            let at = Arc::as_ptr(&end);
            let ready = if what == abi::wait::WRITABLE { Waitable::Writable(end) } else { Waitable::Channel(end) }.ready();
            if !ready {
                continue; // still armed: the next message queues it again
            }
            // Handed out only if no other waiter claimed it since the pop
            // (a post meanwhile queued it again) and it is still bound
            // so: one key, one waiter (reply-match-1).
            let still = |binding: &Binding| core::ptr::eq(binding.end.as_ptr(), at) && binding.what == what;
            if let Some(handout) = self.state.lock().claim(key, still) {
                taken.push((key, handout));
            }
        }
        taken
    }
}

impl Drop for Port {
    fn drop(&mut self) {
        // The channels' notes of it: gone at their next telling, or now.
        let bindings: Vec<Binding> = self.state.lock().take_all().collect();
        for binding in bindings {
            if let Some(end) = binding.end.upgrade() {
                end.shared.watches.lock().retain(|watch| watch.port.strong_count() > 0);
            }
        }
        LIVE.fetch_sub(1, Ordering::Relaxed);
        if let Some(account) = &self.account {
            account.uncharge_object(account::Object::Channels, 1);
        }
    }
}

fn port_of(handle: Handle, right: u32) -> Result<Arc<Port>, Error> {
    match me()?.handles.lock().get(handle, Rights(right))? {
        Object::Port(port) => Ok(Arc::clone(port)),
        _ => Err(Error::WrongType),
    }
}

/// call::PORT_CREATE.
pub fn port_create() -> Result<u64, Error> {
    let process = me()?;
    let mut table = process.handles.lock();
    if table.room() < 1 {
        return Err(Error::TooManyHandles);
    }
    if !process.account.charge_object(account::Object::Channels, 1) {
        return Err(Error::OutOfMemory);
    }
    LIVE.fetch_add(1, Ordering::Relaxed);
    let port = Arc::new(Port {
        state: IrqLock::new(PortState::new()),
        waiters: WaitQueue::new(),
        account: Some(Arc::clone(&process.account)),
    });
    let rights = Rights(rights::SEND | rights::RECEIVE | rights::DUPLICATE | rights::TRANSFER);
    Ok(table.insert(Object::Port(port), rights)? as u64)
}

/// call::PORT_BIND.
pub fn port_bind(port: Handle, handle: Handle, key: u64, what: u64) -> Result<u64, Error> {
    let port = port_of(port, rights::SEND)?;
    if what == abi::port::UNBIND {
        let old = port.state.lock().remove(key);
        if let Some(end) = old.and_then(|binding| binding.end.upgrade()) {
            let me = Arc::as_ptr(&port);
            end.shared.watches.lock().retain(|w| !(w.key == key && core::ptr::eq(w.port.as_ptr(), me)));
        }
        return Ok(0);
    }
    let Some(needed) = kernel64::portwhat::right_for(what) else {
        return Err(Error::InvalidArgument);
    };
    let end = match me()?.handles.lock().get(handle, Rights(needed))? {
        Object::Channel(end) => Arc::clone(end),
        _ => return Err(Error::WrongType),
    };
    let me_port = Arc::as_ptr(&port);
    // The port's record: new, or the old one re-armed (and maybe moved to
    // another end, or another `what`).
    let old_end = {
        let mut state = port.state.lock();
        if !state.contains(key) && state.len() >= abi::port::BINDINGS_MAX {
            return Err(Error::TooManyHandles);
        }
        let old = state.bind(key, Binding { end: Arc::downgrade(&end), what, handle });
        old.and_then(|binding| binding.end.upgrade())
    };
    // The channels' notes: one per (port, key), on the end's channel only.
    let mine = |w: &Watch| w.key == key && core::ptr::eq(w.port.as_ptr(), me_port);
    if let Some(old_end) = old_end {
        old_end.shared.watches.lock().retain(|w| !mine(w));
    }
    {
        let mut watches = end.shared.watches.lock();
        watches.retain(|w| !mine(w));
        watches.push(Watch { port: Arc::downgrade(&port), end: end.end, what, key });
    }
    // Ready already: queued now, as a message arriving would.
    let ready = if what == abi::wait::WRITABLE { Waitable::Writable(Arc::clone(&end)) } else { Waitable::Channel(Arc::clone(&end)) }.ready();
    if ready {
        port.post(key, Placement::Plain);
    }
    Ok(0)
}

/// A wait until `deadline` (ns of `threads::now_ns`), that first asks
/// whether it need wait at all (portwait-1, `kernel64::waits`): what it
/// waits for there already, or its deadline gone, it answers at once as
/// `threads::wait_any_until_ns` would have - without joining the queues,
/// marking the thread asleep and setting this CPU's timer for a time
/// already past (about 18 us a wait under KVM).
pub(crate) fn wait_until_ns(queues: &[&crate::threads::WaitQueue], deadline: Option<u64>, mut nothing_yet: impl FnMut() -> bool) -> crate::threads::Waited {
    use crate::threads::Waited;
    use kernel64::waits::{before_waiting, Before};
    match before_waiting(nothing_yet(), deadline, crate::threads::now_ns(), interrupted_now) {
        Before::Ready => Waited::Done,
        Before::Interrupted => Waited::Interrupted,
        Before::TimedOut => Waited::TimedOut,
        Before::Wait => crate::threads::wait_any_until_ns(queues, deadline, nothing_yet),
    }
}

/// `wait_until_ns`, the deadline a tick.
pub(crate) fn wait_until(queues: &[&crate::threads::WaitQueue], deadline: Option<u64>, nothing_yet: impl FnMut() -> bool) -> crate::threads::Waited {
    wait_until_ns(queues, deadline.map(crate::threads::tick_ns), nothing_yet)
}

/// Whether a wait of the running thread's would end Interrupted: the
/// test the waiting path makes (`threads::interrupted`, the scheduler's)
/// - its process killed, a caught signal waiting, or the thread asked to
/// stop its wait (THREAD_INTERRUPT), which is taken, as a wait takes it.
pub(crate) fn interrupted_now() -> bool {
    let Some(process) = process::current() else { return false };
    process.kill_requested() || process::signal_waiting() || process.take_interrupt(crate::threads::current())
}

/// call::PORT_REPLY_RECEIVE (K251, k251-port-1): `reply_receive` for a
/// server that waits on a port - the answer sent, a key armed again, the
/// wait for one key, and that key's message taken, each step what the
/// call it stands for does (channel_send, port_bind, port_wait,
/// channel_receive with no wait), by the same code, and the rights each
/// needs looked at as each would. The take goes through the handle the
/// key was bound with, looked up in this process's table now and
/// required to be the same end with RECEIVE: a binding outlives its
/// handle (it lasts while the end is open anywhere), and a port can be
/// handed to another process, so the binding alone would let a waiter
/// read an end it no longer holds, or never did. The arming is held to
/// the same rule (`Port::rearm`).
///
/// Nothing a wait hands out is lost to a bad request: the request's words
/// are checked writable (waited for, as port_wait checks its keys) before
/// anything moves; the key and "key only" are written before the take,
/// and "taken" before the message is - a message is never taken that the
/// program is not told of.
pub fn port_reply_receive(port: Handle, request: u64, reply_end: Handle) -> Result<u64, Error> {
    use abi::port_request as word;
    const BYTES: u64 = abi::PORT_REPLY_RECEIVE_REQUEST_WORDS as u64 * 8;
    let words = words_from_user::<{ abi::PORT_REPLY_RECEIVE_REQUEST_WORDS }>(request)?;
    let at = |index: usize| request + index as u64 * 8;
    let flags = words[word::FLAGS];
    if !kernel64::portreply::flags_known(flags) {
        return Err(Error::InvalidArgument);
    }
    process::check_writable_waiting(request, BYTES)?;
    let process = me()?;
    // Every handle looked up before anything moves, as reply_receive
    // looks up both of its own first.
    let (answer_to, waits_on) = {
        let table = process.handles.lock();
        let answer_to = (reply_end != 0).then(|| table.get(reply_end, Rights(rights::SEND)).and_then(Object::channel).cloned());
        let needed = rights::RECEIVE | if flags & word::REARM != 0 { rights::SEND } else { 0 };
        let waits_on = match table.get(port, Rights(needed)) {
            Ok(Object::Port(found)) => Ok(Arc::clone(found)),
            Ok(_) => Err(Error::WrongType),
            Err(error) => Err(error),
        };
        (answer_to, waits_on)
    };
    let refused = |error: Error| {
        if reply_end != 0 {
            let _ = process::copy_to_user(at(word::SENT), &0u64.to_ne_bytes());
        }
        Err(error)
    };
    let answer_to = match answer_to {
        Some(Ok(end)) => Some(end),
        Some(Err(error)) => return refused(error),
        None => None,
    };
    let waits_on = match waits_on {
        Ok(found) => found,
        Err(error) => return refused(error),
    };
    // The answer: a plain send, its wake-up made now (the wait that
    // follows is on the port, not on a channel `wake_and_wait` could
    // hand this CPU over in), as channel_send's.
    if let Some(end) = &answer_to {
        let [data, length, handles, count] = [0, 1, 2, 3].map(|n| words[word::ANSWER + n]);
        if let Err(error) = send_lending(reply_end, data, length, handles, count, None, Some((&process, end)), false) {
            return refused(error);
        }
    }
    if flags & word::REARM != 0 {
        waits_on.rearm(words[word::KEY], &process)?;
    }
    // The wait: port_wait's, for one key.
    let deadline = (words[word::DEADLINE] != abi::wait::FOREVER).then_some(words[word::DEADLINE]);
    let (key, handout) = loop {
        if let Some(&taken) = waits_on.take(1).first() {
            break taken;
        }
        let _noted = note_port(0, &waits_on);
        match wait_until(&[&waits_on.waiters], deadline, || !waits_on.has_pending()) {
            crate::threads::Waited::Done => {}
            crate::threads::Waited::Interrupted => return Err(Error::Interrupted),
            crate::threads::Waited::TimedOut => return Err(Error::TimedOut),
        }
    };
    // A word that cannot be written after all (unmapped by another
    // thread since the check) fails the call, and the key goes back,
    // armed as it was: nobody was told of it (tick-window-2).
    let told = |index: usize, bytes: &[u8]| {
        process::copy_to_user(at(index), bytes).inspect_err(|_| waits_on.give_back(key, handout))
    };
    // The key and "key only", together (KEY and FLAGS are neighbours).
    let mut out = [0u8; 16];
    out[..8].copy_from_slice(&key.to_ne_bytes());
    out[8..].copy_from_slice(&word::KEY_ONLY.to_ne_bytes());
    told(word::KEY, &out)?;
    // The take: only through the handle the key was bound with, if it is
    // still that end here, with RECEIVE.
    let Some((bound, handle)) = waits_on.bound_ready(key) else { return Ok(0) };
    let held = |handle: Handle| process.handles.lock().get(handle, Rights(rights::RECEIVE)).and_then(Object::channel).ok().map(Arc::as_ptr);
    if kernel64::portreply::take_through(Some((Arc::as_ptr(&bound), handle)), held).is_none() {
        return Ok(0);
    }
    // `bound` is that end, alive: the table's handle named it just now.
    let end = Arc::clone(&bound);
    // "Taken" first: once the message is out of the channel nothing may
    // fail between it and the program's knowing.
    told(word::FLAGS, &word::TAKEN.to_ne_bytes())?;
    let [buffer, capacity, handles, handle_capacity] = [0, 1, 2, 3].map(|n| words[word::RECEIVE + n]);
    // No wait: the deadline is now. Whatever stops the take - nothing
    // there after all, a closed peer, a buffer too small, too little room
    // for its handles - leaves the message where it is (`receive_serving`
    // takes nothing that it cannot hand over), for the program's own
    // receive to meet and say why; the call says the key alone.
    match kernel64::portreply::after_take(receive_serving(handle, buffer, capacity, handles, handle_capacity, Some(crate::interrupts::ticks()), true, Some((&process, &end)), None, None)) {
        kernel64::portreply::AfterTake::Taken(received) => Ok(received),
        // Asked to stop waiting (THREAD_INTERRUPT, taken by the receive's
        // test: the message went to another thread meanwhile): said, as
        // a wait says it - and the key armed again as it was before the
        // wait took it, so that what the program never heard of is not
        // lost with it.
        kernel64::portreply::AfterTake::Interrupted => {
            waits_on.give_back(key, handout);
            Err(Error::Interrupted)
        }
        kernel64::portreply::AfterTake::KeyOnly => {
            told(word::FLAGS, &word::KEY_ONLY.to_ne_bytes())?;
            Ok(0)
        }
    }
}

/// A port wait's note, for the dump (cmake-hang-1): `port`, held by the
/// caller past the guard; `handle` 0 when the caller did not name it.
fn note_port(handle: Handle, port: &Arc<Port>) -> crate::threads::Noted {
    let mut note = kernel64::waitnote::Note::new(kernel64::waitnote::Call::PortWait);
    note.add(kernel64::waitnote::Item { kind: kernel64::waitnote::Kind::Port, handle: handle as u32, end: 0, object: Arc::as_ptr(port) as usize });
    crate::threads::note_wait(note)
}

/// call::PORT_WAIT.
pub fn port_wait(port: Handle, keys: u64, capacity: u64, deadline: u64) -> Result<u64, Error> {
    let handle = port;
    if capacity == 0 || capacity > abi::port::BINDINGS_MAX as u64 {
        return Err(Error::InvalidArgument);
    }
    process::check_writable_waiting(keys, capacity * 8)?;
    let port = port_of(port, rights::RECEIVE)?;
    let deadline = (deadline != abi::wait::FOREVER).then_some(deadline);
    loop {
        let taken = port.take(capacity as usize);
        if !taken.is_empty() {
            let bytes: Vec<u8> = taken.iter().flat_map(|(key, _)| key.to_ne_bytes()).collect();
            // Not writable after all (unmapped by another thread since
            // the check): the call fails and every key goes back, armed
            // as it was - nobody was told of them (tick-window-2).
            if let Err(error) = process::copy_to_user(keys, &bytes) {
                for &(key, handout) in &taken {
                    port.give_back(key, handout);
                }
                return Err(error);
            }
            return Ok(taken.len() as u64);
        }
        let _noted = note_port(handle, &port);
        match wait_until(&[&port.waiters], deadline, || !port.has_pending()) {
            crate::threads::Waited::Done => {}
            crate::threads::Waited::Interrupted => return Err(Error::Interrupted),
            crate::threads::Waited::TimedOut => return Err(Error::TimedOut),
        }
    }
}
