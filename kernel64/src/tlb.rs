//! Making every CPU forget a translation that was taken away.
//!
//! Each CPU keeps the translations it has used in its TLB, and keeps
//! using them after the page table entry is gone, until it is told to
//! forget. While a process ran on one CPU at a time that CPU was the
//! only one to tell, and it was the one doing the unmapping. Now that a
//! program's threads run on several CPUs at once, a page one thread
//! unmaps may still be in another CPU's TLB - and if its frame were
//! freed and handed to someone else, that thread could go on reading
//! and writing someone else's memory.
//!
//! AArch64 settles it in the instruction: `tlbi vaae1is` (mmu::flush)
//! is broadcast to every CPU, and the `dsb` after it waits until all of
//! them have done it. x86 has nothing like that: `invlpg` is for this
//! CPU only. The others must be interrupted and asked - a "TLB
//! shootdown", which is what this does there:
//!
//!   1. the page table entries are taken out (under the process's locks);
//!   2. every other CPU now running the process's tables is marked, and
//!      sent TLB_VECTOR; each reloads CR3 - forgetting all it held for
//!      the process - and clears its mark;
//!   3. the sender waits until every mark is clear, and only then are
//!      the frames freed.
//!
//! Which CPUs: those whose ACTIVE_ROOT (threads.rs) is the process's.
//! One that loads the tables after step 1 reads the new entries, as a
//! reload starts with an empty TLB. A CPU that ran the process and has
//! moved on reloaded CR3 when it did.
//!
//! The sender waits with interrupts off, so it cannot be moved to
//! another CPU meanwhile, and holds no lock: a CPU waiting for a lock
//! it held, with its interrupts off, would never answer. Two CPUs may
//! be shooting at each other at once; each, while it waits, answers
//! its own mark, so neither waits for ever.

#[cfg(target_arch = "x86_64")]
mod x86 {
    use core::sync::atomic::{AtomicBool, Ordering};

    use kernel64::smp::MAX_CPUS;

    use crate::arch;

    /// Set by a CPU that wants this one to reload CR3; cleared by this
    /// one once it has.
    static PENDING: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];
    /// The same for the kernel's own (global) pages (K85): set when the
    /// kernel took pages out of its heap; the CPU then forgets all it
    /// remembered, global pages too.
    static KERNEL_PENDING: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];

    /// Every CPU now running the tables at `root` forgets what it
    /// remembered of them, this one included. Returns when they have.
    /// Called after page table entries were removed, before what they
    /// pointed at is reused.
    pub fn shootdown(root: u64) {
        let were_enabled = arch::disable_interrupts();
        let me = arch::cpu();
        // The removals must be seen before the CPUs are chosen: a CPU
        // that loads the tables after this sees them.
        core::sync::atomic::fence(Ordering::SeqCst);
        let others = crate::threads::cpus_running(root) & !(1 << me);
        for (cpu, pending) in PENDING.iter().enumerate() {
            if others & (1 << cpu) != 0 {
                pending.store(true, Ordering::SeqCst);
            }
        }
        if others != 0 {
            arch::interrupt_controller().send(others, arch::irq::CrossCpu::FlushTlb);
        }
        reload();
        while PENDING.iter().enumerate().any(|(cpu, pending)| others & (1 << cpu) != 0 && pending.load(Ordering::SeqCst)) {
            // Another CPU may be waiting on this one, with its
            // interrupts off too: answer it here.
            answer();
            core::hint::spin_loop();
        }
        arch::restore_interrupts(were_enabled);
    }

    /// Every CPU forgets what it remembered of the kernel's own pages
    /// (K85), this one included; returns when they have. Called after the
    /// kernel unmapped pages of its own, before their frames are reused.
    /// The kernel's pages are global - CR3's reload keeps them - so each
    /// CPU drops everything it remembered (`forget_all`).
    pub fn shootdown_kernel() {
        let were_enabled = arch::disable_interrupts();
        let me = arch::cpu();
        core::sync::atomic::fence(Ordering::SeqCst);
        // Before the threads start, the boot CPU is the only one.
        let cpus = crate::threads::try_cpus().unwrap_or(1);
        let all = if cpus >= 64 { u64::MAX } else { (1u64 << cpus) - 1 };
        let others = all & !(1 << me);
        for (cpu, pending) in KERNEL_PENDING.iter().enumerate() {
            if others & (1 << cpu) != 0 {
                pending.store(true, Ordering::SeqCst);
            }
        }
        if others != 0 {
            arch::interrupt_controller().send(others, arch::irq::CrossCpu::FlushTlb);
        }
        forget_all();
        while KERNEL_PENDING.iter().enumerate().any(|(cpu, pending)| others & (1 << cpu) != 0 && pending.load(Ordering::SeqCst)) {
            answer();
            core::hint::spin_loop();
        }
        arch::restore_interrupts(were_enabled);
    }

    /// TLB_VECTOR arrived, or a waiting CPU looks: if this CPU was asked,
    /// it forgets.
    pub fn answer() {
        let me = arch::cpu();
        // Cleared first, then reloaded: a request made after the clear
        // is answered by the reload, or by the next interrupt.
        if PENDING[me].swap(false, Ordering::SeqCst) {
            reload();
        }
        if KERNEL_PENDING[me].swap(false, Ordering::SeqCst) {
            forget_all();
        }
    }

    /// Everything this CPU remembered, the kernel's global pages too: CR4's
    /// global-pages bit (PGE) switched off and on again does that.
    fn forget_all() {
        const PGE: u64 = 1 << 7;
        // SAFETY: CR4 written back as it was, the bit off for a moment;
        // nothing else about the CPU changes, only what it remembered.
        unsafe {
            core::arch::asm!(
                "mov {c}, cr4",
                "mov {t}, {c}",
                "and {t}, {mask}",
                "mov cr4, {t}",
                "mov cr4, {c}",
                c = out(reg) _,
                t = out(reg) _,
                mask = in(reg) !PGE,
                options(nostack, preserves_flags)
            );
        }
    }

    fn reload() {
        // SAFETY: CR3 written with what it holds - the tables do not
        // change, only what the CPU remembered of them (all but global
        // pages, which are the kernel's) is dropped.
        unsafe {
            core::arch::asm!("mov {t}, cr3", "mov cr3, {t}", t = out(reg) _, options(nostack, preserves_flags));
        }
    }
}

#[cfg(target_arch = "x86_64")]
pub use x86::{answer, shootdown};

/// The kernel took the pages `start..end` (virtual) out of its own map
/// (K85, the heap giving back): every CPU forgets them before their
/// frames go back. x86_64: each CPU forgets everything (`shootdown_kernel`).
#[cfg(target_arch = "x86_64")]
pub fn kernel_unmapped(_start: u64, _end: u64) {
    x86::shootdown_kernel();
}

/// AArch64: the broadcast TLB instruction reaches every CPU, a page at a
/// time.
#[cfg(target_arch = "aarch64")]
pub fn kernel_unmapped(start: u64, end: u64) {
    let mut page = start;
    while page < end {
        crate::arch::mmu::flush(page);
        page += kernel64::memory::addr::PAGE_SIZE;
    }
}

/// AArch64: mmu::flush was already seen by every CPU.
#[cfg(target_arch = "aarch64")]
pub fn shootdown(_root: u64) {}
