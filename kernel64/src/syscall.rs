//! System calls: what a user program may ask of the kernel.
//!
//! The numbers and errors are in the `abi` crate, shared with user
//! programs. Every argument is untrusted: numbers are range-checked and
//! pointers go through `process::copy_from_user` and `copy_to_user`.

use alloc::string::String;

use abi::{call, Error};

use crate::{arch, interrupts, ipc, process, threads};

/// Longest sleep accepted, in ticks: ten minutes.
const MAX_SLEEP: u64 = 10 * 60 * interrupts::HZ;

/// Runs system call `number`; returns the value for RAX.
/// Above every call number (`abi::call`): the dispatcher's bound (K278).
/// `tools/nospec-check.py` fails the build's check if a call reaches it.
pub const CALLS_LIMIT: u64 = 128;

/// Plain dispatch, for a CPU whose code does not return the argument
/// registers (none built here: x86_64, AArch64, RISC-V and LoongArch
/// write them back, and the 32-bit CPUs their argument block -
/// `dispatch_block`; s390x and the others being ported will call it
/// until they do, and get UnknownCall for K251's register messages
/// meanwhile).
#[allow(dead_code)]
pub fn dispatch(number: u64, args: [u64; 6]) -> u64 {
    let mut args = args;
    dispatch_inner(number, &mut args, false)
}

/// `dispatch`, for a CPU whose code returns `args[1..6]` to the
/// registers they came from after a call `returns_args` names (K251,
/// register messages: abi::regs's table). The calls that answer there
/// are refused (UnknownCall) by plain `dispatch`, so a CPU whose code
/// does not yet return them never loses an answer.
pub fn dispatch_returning_args(number: u64, args: &mut [u64; 6]) -> u64 {
    dispatch_inner(number, args, true)
}

/// A 32-bit CPU's system call (i686, ARMv7, RV32: k175-1's convention):
/// `args` read from the argument block at `block` in the program's
/// memory, the answer returned for its register pair - and, after a
/// call `returns_args` names (K251's register messages), `args[1..6]`
/// written back into the block's words 1 to 5 (abi::regs::block_out),
/// the 32-bit CPUs' "registers" (ports-32-jit-1). The block is checked
/// writable first: one the kernel cannot write back to is BadAddress
/// with nothing sent or taken, so no answer is ever lost to it. (A
/// thread that unmaps the block during the call loses its own answer.)
#[cfg(target_pointer_width = "32")]
pub fn dispatch_block(number: u64, block: u64, args: &mut [u64; 6]) -> u64 {
    let out = abi::regs::BLOCK_OUT.start as u64 * 8;
    if returns_args(number) {
        if let Err(error) = crate::process::check_writable_waiting(block.wrapping_add(out), 40) {
            return abi::encode(Err(error));
        }
    }
    let answer = dispatch_returning_args(number, args);
    if returns_args(number) {
        // Waiting for its pages (ports-64-jit-1, from review): the block
        // was writable before the call, but a page of it may have been
        // taken away meanwhile (swapped, discarded) - a plain copy would
        // fail and lose a message already taken. No lock is held here.
        // Only a block the thread unmapped during its own call fails.
        let _ = crate::process::copy_to_user_waiting(block.wrapping_add(out), &abi::regs::block_out(args));
    }
    answer
}

/// Whether call `number` answers in `args[1..6]` too (K251): the CPU's
/// code writes them back to the argument registers only after these.
pub fn returns_args(number: u64) -> bool {
    matches!(number, call::CHANNEL_CALL_REGS | call::CHANNEL_REPLY_RECEIVE_REGS)
}

fn dispatch_inner(number: u64, args: &mut [u64; 6], returning_args: bool) -> u64 {
    // A system call: a signal's entry, if the thread was in one, is
    // over - the library blocks what the handler blocks before its
    // first (sigqueue-2, signals.rs's `on_return`). Before interrupts
    // are let in (spawn-fast-1): with them still off it costs no
    // disable and enable of its own.
    crate::threads::set_signal_entry(false);
    // The entry stub runs with interrupts off. A system call may take a
    // while (or sleep), so let the timer in - the thread is on its own
    // kernel stack and can be preempted like any other.
    arch::enable_interrupts();
    crate::tracing::point(abi::trace::kind::SYSCALL, number);
    // The call number picks an entry of a jump table below (the match),
    // after a bounds check the CPU may guess past (K278, Spectre v1): a
    // number far out of range would then be followed through memory
    // beyond the table. Below CALLS_LIMIT it is masked with no branch
    // (`nospec`), so even a wrong guess stays in range; above it, it is
    // made CALLS_LIMIT - a constant no program chooses - which the match
    // answers UnknownCall, as it did the number itself.
    let number = if number < CALLS_LIMIT { kernel64::nospec::index_u64(number, CALLS_LIMIT) } else { CALLS_LIMIT };
    // A call that allocates in the kernel is refused here, before it has
    // taken anything, when the kernel's reserve is half gone (K85): one
    // let through finds what it needs in the other half, so no request
    // can run the kernel itself out of memory.
    let refused = allocates(number) && !crate::mm::kernel_room();
    let result = if refused {
        Err(Error::OutOfMemory)
    } else {
        match number {
            call::EXIT => process::exit_current(args[0] as i64),
            call::DEBUG_WRITE => debug_write(args[0], args[1]),
            call::ABI_VERSION => abi_version(args[0]),
            call::YIELD => {
                threads::yield_now();
                Ok(0)
            }
            call::SLEEP if args[0] <= MAX_SLEEP => {
                if threads::sleep(args[0]) {
                    Ok(0)
                } else {
                    Err(Error::Interrupted)
                }
            }
            call::SLEEP => Err(Error::InvalidArgument),
            // Looked at, not cloned (spawn-fast-1): no write to the
            // count of the process's `Arc`, which all its threads share.
            call::PROCESS_ID => Ok(threads::with_current_process(|process| process.map_or(0, |process| process.pid))),
            call::TICKS => Ok(interrupts::ticks()),
            call::CHANNEL_CREATE => ipc::create(args[0], args[1]),
            call::CHANNEL_SEND => ipc::send(args[0], args[1], args[2], args[3], args[4]),
            call::CHANNEL_RECEIVE => ipc::receive(args[0], args[1], args[2], args[3], args[4]),
            call::HANDLE_CLOSE => ipc::close(args[0]),
            call::HANDLE_DUPLICATE => ipc::duplicate(args[0], args[1]),
            call::INTERRUPT_WAIT => ipc::interrupt_wait(args[0]),
            call::IOPORTS_ENABLE => ipc::ioports_enable(args[0]),
            call::PROCESS_SPAWN => ipc::spawn(args[0], args[1], args[2], args[3], args[4], args[5]),
            call::PROCESS_WAIT => ipc::wait(args[0], args[1], args[2]),
            call::PROCESS_WAIT_EVENTS => ipc::wait_events(args[0], args[1], args[2], args[3]),
            call::MEMORY_CREATE => ipc::memory_create(args[0]),
            call::MEMORY_MAP => ipc::memory_map(args[0], args[1]),
            call::MEMORY_UNMAP => process::unmap_memory(args[0]),
            call::PAGE_SIZE => Ok(kernel64::memory::addr::PAGE_SIZE),
            call::CPU_FEATURES => crate::hwcap::word(args[0]),
            call::DMA_SYNC => ipc::dma_sync(args[0], args[1], args[2], args[3]),
            call::MEMORY_PAGED => ipc::memory_paged(args[0], args[1], args[2], args[3], args[4]),
            call::MEMORY_SUPPLY => ipc::memory_supply(args[0], args[1], args[2], args[3], args[4]),
            call::MEMORY_ATTACH => ipc::memory_attach(args[0], args[1], args[2]),
            call::OBJECT_WAIT => ipc::object_wait(args[0], args[1]),
            call::SYSTEM_INFO => ipc::system_info(args[0], args[1]),
            call::MACHINE_INFO => ipc::machine_info(args[0], args[1], args[2]),
            call::PROCESS_LIST => ipc::process_list(args[0], args[1], args[2]),
            call::PROCESS_SPAWN_IMAGE => ipc::spawn_image(args[0], args[1], args[2]),
            call::PROCESS_PREPARE => ipc::prepare(args[0], args[1], args[2]),
            call::PROCESS_EXEC => ipc::exec(args[0], args[1], args[2]),
            call::PROCESS_KILL => ipc::kill(args[0]),
            call::PROCESS_DEBUG => crate::debug::call(args[0], args[1], args[2], args[3], args[4]),
            call::MEMORY_SIZE => ipc::memory_size(args[0]),
            call::MEMORY_INFO => ipc::memory_info(args[0]),
            call::MEMORY_SAME_ACCOUNT => ipc::memory_same_account(args[0], args[1]),
            call::OBJECT_WAIT_UNTIL => ipc::object_wait_until(args[0], args[1], Some(args[2])),
            call::POWER => crate::power::system_power(args[0], args[1]),
            call::THREAD_CREATE => process::create_thread(args[0], args[1], args[2], args[3]),
            call::THREAD_EXIT => process::exit_thread(args[0]),
            call::THREAD_POINTER if args[0] < abi::USER_END => {
                threads::set_pointer(args[0]);
                Ok(0)
            }
            call::THREAD_POINTER => Err(Error::BadAddress),
            call::FUTEX_WAIT => crate::futex::wait(args[0], args[1], crate::futex::Deadline::Tick(args[2])),
            call::FUTEX_WAIT_NS => crate::futex::wait(args[0], args[1], crate::futex::Deadline::Nanoseconds(args[2])),
            call::FUTEX_WAKE => crate::futex::wake_here(args[0], args[1]),
            call::FUTEX_WAIT_SHARED => crate::futex::wait_shared(args[0], args[1], args[2]),
            call::FUTEX_WAKE_SHARED => crate::futex::wake_shared(args[0], args[1]),
            call::ROBUST_LIST_SET => crate::futex::robust_list_set(args[0], args[1]),
            call::FUTEX_REQUEUE => crate::futex::requeue_here(args[0], args[1], args[2], args[3], args[4]),
            call::MEMORY_RESERVE => process::reserve_memory(args[0], args[1]),
            call::MEMORY_LIMIT => process::memory_limit(args[0]),
            call::MEMORY_USED => process::memory_used(),
            // Another process's CPU time names it by a handle (J122):
            // the handle table is ipc's.
            call::CLOCK if args[0] == abi::clock::PROCESS_CPU_OF => ipc::process_cpu(args[1]),
            call::CLOCK => crate::clock::read(args[0]),
            call::TIME_PAGE => crate::timepage::handle(),
            call::PROCESS_LIFELINE => ipc::lifeline(args[0]),
            call::CLOCK_SET => ipc::clock_set(args[0], args[1], args[2]),
            call::SIGNAL_SETUP => process::signal_setup(args[0], args[1], args[2], args[3]),
            call::SIGNAL_SEND => ipc::signal(args[0], args[1]),
            call::JOB_TERMINAL => ipc::job_terminal(args[0], args[1], args[2]),
            call::SIGNAL_QUEUE => ipc::signal_queue(args[0], args[1]),
            call::SIGNAL_HOLD => process::signal_hold(args[0]),
            call::SIGNAL_TAKE => process::signal_take(args[0], args[1], args[2], args[3], args[4]),
            call::ALARM => crate::alarms::set(args[0], args[1], args[2]),
            call::SLEEP_UNTIL => {
                // A time gone: done at once, with no timer set for it
                // (portwait-1). The waiting path would have taken a
                // THREAD_INTERRUPT waiting and still said the time came;
                // so is it taken here.
                if threads::now_ns() >= args[0] {
                    let _ = ipc::interrupted_now();
                    Ok(0)
                } else if threads::sleep_until_ns(args[0]) {
                    Ok(0)
                } else {
                    Err(Error::Interrupted)
                }
            }
            call::RANDOM => crate::random::fill(args[0], args[1]),
            call::CPU_STATE => ipc::cpu_state(args[0], args[1], args[2]),
            call::PROGRAM_HEADERS => process::program_headers(args[0], args[1]),
            call::SIGNAL_STACK => threads::set_signal_stack(args[0], args[1]),
            call::SIGNALS_REFUSE => threads::set_refuses_signals(args[0]),
            call::THREAD_INTERRUPT => ipc::thread_interrupt(args[0]),
            call::SCHED_CONTEXT_CREATE => ipc::sched_context_create(args[0], args[1], args[2]),
            call::SCHED_GROUP_CREATE => ipc::sched_group_create(args[0]),
            call::SCHED_GROUP_WEIGHT => ipc::sched_group_weight(args[0], args[1]),
            call::SCHED_AFFINITY => ipc::sched_affinity_call(args[0], args[1], args[2], args[3], args[4]),
            call::SCHED_CONTEXT_BIND => ipc::sched_context_bind(args[0], args[1]),
            call::THERMAL_INFO => ipc::thermal_info(args[0], args[1], args[2]),
            call::ENERGY_INFO => ipc::energy_info(args[0], args[1], args[2]),
            call::HIBERNATE_SNAPSHOT => ipc::hibernate_snapshot(args[0]),
            call::IDLE_STATES => ipc::idle_states(args[0], args[1], args[2], args[3]),
            call::PERF_STATES => ipc::perf_states(args[0], args[1], args[2], args[3], args[4]),
            call::CPU_POWER => ipc::cpu_power(args[0], args[1], args[2], args[3], args[4]),
            call::THROTTLE_STATES => ipc::throttle_states(args[0], args[1], args[2], args[3]),
            call::HIBERNATE_RESTORE => ipc::hibernate_restore(args[0], args[1]),
            call::SUSPEND => crate::power::suspend(args[0], args[1], args[2]),
            call::KERNEL_DUMP => ipc::kernel_dump(args[0]),
            call::PROCESS_NOTIFY => ipc::notify(args[0], args[1], args[2]),
            call::SIGNAL_NOCLDSTOP => process::signal_nocldstop(args[0]),
            call::MEMORY_PROTECT => process::protect_memory(args[0], args[1], args[2], args[3]),
            call::MEMORY_DISCARD => process::discard_memory(args[0], args[1]),
            call::SCHED_SET => ipc::sched_set(args[0], args[1], args[2], args[3]),
            call::SCHED_GET => ipc::sched_get(args[0], args[1], args[2]),
            call::DEVICE => crate::device::call(args[0], args[1], args[2], args[3]),
            call::MEMORY_PRESSURE => crate::ipc::memory_pressure(),
            call::MEMORY_MANAGER => ipc::memory_manager(args[0]),
            call::MEMORY_HOLDERS => ipc::memory_holders(args[0], args[1], args[2]),
            call::MEMORY_STOP => ipc::memory_stop(args[0], args[1]),
            call::MEMORY_READ => ipc::memory_read(args[0], args[1], args[2], args[3], args[4]),
            call::MEMORY_WRITE => ipc::memory_write(args[0], args[1], args[2], args[3]),
            call::OBJECT_WAIT_FOR => ipc::object_wait_for(args[0], args[1], args[2]),
            call::OBJECT_WAIT_FOR_NS => ipc::object_wait_for_ns(args[0], args[1], args[2]),
            call::OBJECT_WAIT_UNLESS => ipc::object_wait_unless(args[0], args[1], args[2]),
            call::CHANNEL_CALL => ipc::call(args[0], args[1]),
            call::CHANNEL_CALL_REPLY => ipc::call_reply(args[0], args[1], args[2]),
            call::CHANNEL_REPLY_RECEIVE => ipc::reply_receive(args[0], args[1], args[2]),
            call::PORT_REPLY_RECEIVE => ipc::port_reply_receive(args[0], args[1], args[2]),
            call::CHANNEL_CALL_REGS if returning_args => ipc::call_regs(args),
            call::CHANNEL_REPLY_RECEIVE_REGS if returning_args => ipc::reply_receive_regs(args),
            call::CONSOLE_HANDOVER => console_handover(args[0], args[1], args[2]),
            call::MEMORY_SEAL => ipc::memory_seal(args[0]),
            call::MEMORY_COMPOSE => ipc::memory_compose(args[0], args[1]),
            call::PROCESS_IMAGE => ipc::process_image(args[0]),
            call::PROCESS_MAP_IMAGE => ipc::process_map_image(args[0]),
            call::MEMORY_MARK_LINKED => ipc::memory_mark_linked(args[0], args[1]),
            call::PORT_CREATE => ipc::port_create(),
            call::PORT_BIND => ipc::port_bind(args[0], args[1], args[2], args[3]),
            call::PORT_WAIT => ipc::port_wait(args[0], args[1], args[2], args[3]),
            // Taken before dispatch, by the architecture's own code: it
            // changes every register. Here only if that code did not.
            call::SIGNAL_RETURN => Err(Error::UnknownCall),
            _ => Err(Error::UnknownCall),
        }
    };
    // The way back's work, looked at once with interrupts off and kept
    // off to user mode (spawn-fast-1, as Linux's exit_to_user_mode looks
    // at its work flags): nearly always there is none, and each of the
    // steps below took interrupts off and on again to find that out.
    // Anything asked after the look comes with an interrupt, and is
    // taken on that interrupt's way back (`threads::way_back_work`).
    arch::disable_interrupts();
    if crate::mm::trim_wanted() || crate::reclaim::due() || threads::way_back_work() {
        arch::enable_interrupts();
        // The heap's free tail given back, if a free made one (K85): here,
        // where waiting for the other CPUs is safe.
        crate::mm::trim_heap();
        // Memory short: pages of paged objects given back (K89, E5), here
        // too, where waiting for the other CPUs is safe.
        crate::reclaim::run();
        // A call that woke a thread more important than this one, here on
        // this CPU (a futex, a channel), has asked this CPU to choose again:
        // it does so now, not at the next timer tick (journal entry 124).
        threads::preempt_if_asked();
        // A thread whose scheduling context's budget is spent waits here
        // for its next period (K97).
        threads::throttle_if_spent();
        // The way back to user mode: where a process someone asked to end,
        // ends. Every call comes through here - one that was waiting when
        // the kill came has just returned Interrupted - with nothing of the
        // kernel's left on the stack to lose.
        process::stop_if_killed();
        arch::disable_interrupts();
    }
    crate::tracing::point(abi::trace::kind::SYSCALL_END, number);
    abi::encode(result)
}

/// call::ABI_VERSION (K153): the version of the system calls the
/// program was built against, noted; refused if this kernel does not
/// know it yet. The kernel's own version is the answer.
fn abi_version(version: u64) -> Result<u64, Error> {
    if version == 0 || version > abi::SYSCALLS_VERSION {
        return Err(Error::InvalidArgument);
    }
    if let Some(process) = process::current() {
        process.set_abi_version(version);
    }
    Ok(abi::SYSCALLS_VERSION)
}

fn debug_write(pointer: u64, length: u64) -> Result<u64, Error> {
    // Behind a right (K111): whoever was not given it cannot fill the
    // console or the system log. (0 bytes: the way to ask whether one
    // may.)
    if !process::current().is_some_and(|process| process.may_log()) {
        return Err(Error::AccessDenied);
    }
    if length > abi::DEBUG_WRITE_MAX {
        return Err(Error::InvalidArgument);
    }
    let bytes = process::copy_from_user(pointer, length)?;
    // Not trusted to be UTF-8 either: invalid bytes become U+FFFD. Into
    // the log's queue, not onto the serial line: the program does not
    // wait for it (console.rs).
    // The log is told who wrote it, to keep each writer's lines whole.
    let pid = process::current().map_or(0, |process| process.pid);
    crate::console::write_later(pid, String::from_utf8_lossy(&bytes).as_bytes());
    Ok(length)
}

/// CONSOLE_HANDOVER (K280): the console to the log service, or how far
/// it has carried it. The right is a handle to the system log's ring.
fn console_handover(ring: u64, op: u64, at: u64) -> Result<u64, Error> {
    if !ipc::is_log_ring(ring)? {
        return Err(Error::AccessDenied);
    }
    match op {
        abi::console_handover::TAKE => Ok(crate::console::handover_take(crate::process::current().map_or(0, |process| process.pid))),
        abi::console_handover::CARRIED => crate::console::handover_carried(at),
        _ => Err(Error::InvalidArgument),
    }
}

/// The calls that may allocate kernel memory: they make objects, queue
/// messages, add handles, build page tables or lists. The others only
/// read, wait, or give back - which must work even when memory is short,
/// so that a program can free what it holds.
fn allocates(number: u64) -> bool {
    matches!(
        number,
        call::CHANNEL_CREATE
            | call::CHANNEL_SEND
            | call::CHANNEL_CALL
            | call::CHANNEL_CALL_REPLY
            | call::CHANNEL_REPLY_RECEIVE
            | call::PORT_REPLY_RECEIVE
            | call::CHANNEL_CALL_REGS
            | call::CHANNEL_REPLY_RECEIVE_REGS
            | call::PORT_CREATE
            | call::PORT_BIND
            | call::HANDLE_DUPLICATE
            | call::PROCESS_SPAWN
            | call::PROCESS_SPAWN_IMAGE
            | call::PROCESS_PREPARE
            | call::PROCESS_MAP_IMAGE
            | call::PROCESS_IMAGE
            // A handle in the caller's table (spawn-fast-1).
            | call::TIME_PAGE
            // A lifeline and its handle (map-limit-1).
            | call::PROCESS_LIFELINE
            | call::THREAD_CREATE
            | call::MEMORY_CREATE
            // A paged object's lists and a composed object's frames are
            // the kernel's heap too (k85-half-1): left out before.
            | call::MEMORY_PAGED
            | call::MEMORY_COMPOSE
            | call::MEMORY_MAP
            | call::MEMORY_RESERVE
            // A reservation's list of protections is made anew at every
            // change (map-limit-1): the kernel's heap, left out before.
            | call::MEMORY_PROTECT
            | call::DEVICE
            | call::MEMORY_PRESSURE
            | call::MEMORY_MANAGER
            // MEMORY_HOLDERS and MEMORY_STOP make lists too, and are not
            // refused: they are how memory is had back. One caller, in
            // turn, and at most 256 processes: a few KiB.
            | call::ALARM
            | call::PROCESS_LIST
            | call::PROCESS_NOTIFY
            // Taking a CPU offline gathers its queue into a list (K256).
            | call::CPU_STATE
    )
}
