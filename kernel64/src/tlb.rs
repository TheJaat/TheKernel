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
//!      sent TLB_VECTOR; each forgets the pages taken out - page by page
//!      (`invlpg`) if they are few, else all it held for the process (a
//!      reload of CR3) - and clears its mark;
//!   3. the sender waits until every mark is clear, and only then are
//!      the frames freed.
//!
//! Which CPUs: those whose ACTIVE_ROOT (threads.rs) is the process's.
//! A CPU that ran the process and has moved on may still hold its
//! entries, under its PCID (K71): the shootdown moves the process to a
//! new generation first, and such a CPU forgets the PCID's entries when
//! it next runs it (spaces.rs).
//!
//! The sender waits with interrupts off, so it cannot be moved to
//! another CPU meanwhile, and holds no lock: a CPU waiting for a lock
//! it held, with its interrupts off, would never answer. Two CPUs may
//! be shooting at each other at once; each, while it waits, answers
//! its own mark, so neither waits for ever.

// The same on i686 (k175-7), whose CPUs are started now: x86's `invlpg`
// is this CPU's alone in 32-bit mode too.
#[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
mod x86 {
    use core::ops::Range;
    use core::sync::atomic::{AtomicBool, Ordering};

    use kernel64::memory::addr::PAGE_SIZE;
    use kernel64::smp::MAX_CPUS;

    use crate::arch;
    use crate::irqlock::IrqLock;
    use crate::process::Process;

    /// Set by a CPU that wants this one to forget pages; cleared by this
    /// one once it has.
    static PENDING: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];
    /// The pages it is to forget (K71): all asked for since it last
    /// looked, as one range; empty if none.
    static PAGES: [IrqLock<Range<u64>>; MAX_CPUS] = [const { IrqLock::new(u64::MAX..0) }; MAX_CPUS];
    /// Past this many pages a CPU forgets all it holds of the tables
    /// (a reload of CR3) rather than page by page (`invlpg`).
    const PAGE_BY_PAGE: u64 = 32;
    /// The same for the kernel's own (global) pages (K85): set when the
    /// kernel took pages out of its heap; the CPU then forgets all it
    /// remembered, global pages too.
    static KERNEL_PENDING: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];

    /// Every CPU now running `process`'s tables forgets what it
    /// remembered of `pages` in them, this one included; returns when
    /// they have. A CPU that ran them before forgets them when it next
    /// runs them (K71, spaces.rs). Called after page table entries were
    /// removed or changed, before what they pointed at is reused.
    pub fn shootdown(process: &Process, pages: Range<u64>) {
        let were_enabled = arch::disable_interrupts();
        let me = arch::cpu();
        let root = process.root();
        // A new generation before the CPUs are chosen: one that starts
        // running the tables after this forgets (spaces.rs).
        process.space().moved_on();
        // The removals must be seen before the CPUs are chosen: a CPU
        // that loads the tables after this sees them.
        core::sync::atomic::fence(Ordering::SeqCst);
        let running = crate::threads::cpus_running(root);
        // None switched off (K256): it would never answer, and holds
        // nothing - it starts again with its TLB empty.
        let others = crate::threads::to_ask(running, me);
        for (cpu, pending) in PENDING.iter().enumerate() {
            if others.contains(cpu) {
                {
                    let mut asked = PAGES[cpu].lock();
                    *asked = asked.start.min(pages.start)..asked.end.max(pages.end);
                }
                pending.store(true, Ordering::SeqCst);
            }
        }
        if !others.is_empty() {
            arch::interrupt_controller().send(others, arch::irq::CrossCpu::FlushTlb);
        }
        if running.contains(me) {
            forget(pages);
        }
        // Not for a CPU that went off since it was chosen (K256): it was
        // still answering when chosen, then said it is off before
        // seeing the request - it starts again with its TLB empty.
        while PENDING.iter().enumerate().any(|(cpu, pending)| others.contains(cpu) && pending.load(Ordering::SeqCst) && crate::threads::answers(cpu)) {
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
        let others = crate::threads::to_ask(kernel64::smp::CpuSet::first(cpus), me);
        for (cpu, pending) in KERNEL_PENDING.iter().enumerate() {
            if others.contains(cpu) {
                pending.store(true, Ordering::SeqCst);
            }
        }
        if !others.is_empty() {
            arch::interrupt_controller().send(others, arch::irq::CrossCpu::FlushTlb);
        }
        forget_all();
        while KERNEL_PENDING.iter().enumerate().any(|(cpu, pending)| others.contains(cpu) && pending.load(Ordering::SeqCst) && crate::threads::answers(cpu)) {
            answer();
            core::hint::spin_loop();
        }
        arch::restore_interrupts(were_enabled);
    }

    /// TLB_VECTOR arrived, or a waiting CPU looks: if this CPU was asked,
    /// it forgets.
    pub fn answer() {
        let me = arch::cpu();
        // Cleared first, then the pages taken: a request made after the
        // clear is answered here, or by the next interrupt.
        if PENDING[me].swap(false, Ordering::SeqCst) {
            let pages = core::mem::replace(&mut *PAGES[me].lock(), u64::MAX..0);
            forget(pages);
        }
        if KERNEL_PENDING[me].swap(false, Ordering::SeqCst) {
            forget_all();
        }
    }

    /// Everything this CPU remembered, the kernel's global pages too: CR4's
    /// global-pages bit (PGE) switched off and on again does that.
    #[cfg(target_arch = "x86_64")]
    fn forget_all() {
        const PGE: u64 = 1 << 7;
        // SAFETY: CR4 written back as it was, the bit flipped for a
        // moment - any change of it forgets everything, whichever way
        // (off with separate tables, K94); nothing else about the CPU
        // changes, only what it remembered.
        unsafe {
            core::arch::asm!(
                "mov {c}, cr4",
                "mov {t}, {c}",
                "xor {t}, {mask}",
                "mov cr4, {t}",
                "mov cr4, {c}",
                c = out(reg) _,
                t = out(reg) _,
                mask = in(reg) PGE,
                options(nostack, preserves_flags)
            );
        }
        crate::arch::mmu::user_tag_stale();
    }

    /// i686 has no global pages (CR4.PGE stays off, arch/x86/mmu.rs): a
    /// reload of CR3 forgets everything.
    #[cfg(target_arch = "x86")]
    fn forget_all() {
        reload();
    }

    /// This CPU forgets `pages` of the tables it runs: page by page if
    /// they are few, else all it holds of them.
    fn forget(pages: Range<u64>) {
        let count = pages.end.saturating_sub(pages.start).div_ceil(PAGE_SIZE);
        if count == 0 {
            return;
        }
        if count > PAGE_BY_PAGE {
            reload();
        } else {
            for page in (pages.start & !(PAGE_SIZE - 1)..pages.end).step_by(PAGE_SIZE as usize) {
                crate::arch::mmu::flush(page);
            }
        }
    }

    fn reload() {
        crate::arch::mmu::user_tag_stale();
        // SAFETY: CR3 written with what it holds - the tables do not
        // change, only what the CPU remembered of them (all but global
        // pages, which are the kernel's) is dropped.
        unsafe {
            core::arch::asm!("mov {t}, cr3", "mov cr3, {t}", t = out(reg) _, options(nostack, preserves_flags));
        }
    }
}

#[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
pub use x86::{answer, shootdown};

/// The kernel took the pages `start..end` (virtual) out of its own map
/// (K85, the heap giving back): every CPU forgets them before their
/// frames go back. x86_64: each CPU forgets everything (`shootdown_kernel`);
/// i686 the same (k175-7).
#[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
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

/// AArch64: mmu::flush was already seen by every CPU, for every ASID.
#[cfg(target_arch = "aarch64")]
pub fn shootdown(_process: &crate::process::Process, _pages: core::ops::Range<u64>) {}

/// RISC-V (K169): `sfence.vma` reaches only its own hart, so the others
/// are fenced through the firmware (the SBI's RFENCE, which returns once
/// they have). Every running hart: the kernel's pages are in every
/// address space. LoongArch (K170) the same: `invtlb` is this CPU's
/// alone, and its `forget_everywhere` says how far it reaches. MIPS64
/// (K173) too: `tlbwi` is this CPU's alone.
#[cfg(any(target_arch = "riscv64", target_arch = "riscv32", target_arch = "loongarch64", target_arch = "arm", target_arch = "mips64", target_arch = "sparc64", target_arch = "s390x", target_arch = "powerpc64"))]
pub fn kernel_unmapped(start: u64, end: u64) {
    crate::arch::mmu::forget_everywhere(start, end);
}

/// RISC-V with ASIDs (rv-asid-1): the harts running the process's tables
/// forget the pages under its tag, through the firmware; those that ran
/// it before forget its tag when they next run it, by the generation
/// (spaces.rs). Without ASIDs, every other started hart, every ASID.
/// The steps and their order are kernel64::riscv64::asid::shootdown's,
/// host-tested; returns once every hart asked has answered.
#[cfg(any(target_arch = "riscv64", target_arch = "riscv32"))]
pub fn shootdown(process: &crate::process::Process, pages: core::ops::Range<u64>) {
    use crate::arch::mmu;
    use kernel64::smp::CpuSet;

    struct Kernel<'a> {
        process: &'a crate::process::Process,
        pages: core::ops::Range<u64>,
    }

    impl kernel64::riscv64::asid::Harts for Kernel<'_> {
        fn new_generation(&mut self) {
            self.process.space().moved_on();
            // The removals and the new generation before the harts are
            // read (spaces.rs's ordering).
            core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        }
        fn running(&mut self) -> CpuSet {
            crate::threads::cpus_running(self.process.root())
        }
        fn started(&mut self) -> CpuSet {
            crate::arch::smp::started()
        }
        fn off(&mut self) -> CpuSet {
            // No hart is taken offline on RISC-V yet (sched-25's states
            // are AArch64's and the PC's): none to leave out.
            CpuSet::EMPTY
        }
        fn ask(&mut self, harts: CpuSet, asid: Option<u16>) {
            mmu::forget_on(harts, self.pages.start, self.pages.end, asid);
        }
        fn forget_here(&mut self, asid: Option<u16>) {
            mmu::forget_here(self.pages.start, self.pages.end, asid);
        }
    }

    // Interrupts off: this hart is not moved while it decides which
    // harts are others.
    let were_enabled = crate::arch::disable_interrupts();
    let me = crate::arch::cpu();
    let tag = process.space().tag();
    kernel64::riscv64::asid::shootdown(mmu::tags_on(), tag, me, &mut Kernel { process, pages });
    crate::arch::restore_interrupts(were_enabled);
}

/// LoongArch (K170): no address-space tags yet - every running CPU
/// forgets the pages (its `forget_everywhere`). ARMv7-A as AArch64: its
/// flush (TLBIMVAAIS) reaches every CPU and every ASID (k175-armv7-2), so
/// the generation need not move. (i686 has the x86 shootdown, k175-7.)
#[cfg(any(target_arch = "loongarch64", target_arch = "arm"))]
pub fn shootdown(_process: &crate::process::Process, pages: core::ops::Range<u64>) {
    crate::arch::mmu::forget_everywhere(pages.start, pages.end);
}

/// MIPS64 (k173-5, k173-8): ASIDs - a switch keeps what the TLB holds
/// of a process - and since k173-8 more than one CPU on loongson3-virt.
/// RISC-V's steps (kernel64::riscv64::asid::shootdown, host-tested):
/// the process to a new generation, so a CPU that ran it before forgets
/// its ASID when it next runs it; then the CPUs running its tables now
/// are asked (smp.rs's FORGET request), and this one forgets too, all
/// under its ASID. Returns once every CPU asked has answered.
#[cfg(target_arch = "mips64")]
pub fn shootdown(process: &crate::process::Process, pages: core::ops::Range<u64>) {
    use crate::arch::mmu;
    use kernel64::smp::CpuSet;

    struct Kernel<'a> {
        process: &'a crate::process::Process,
        pages: core::ops::Range<u64>,
    }

    impl kernel64::riscv64::asid::Harts for Kernel<'_> {
        fn new_generation(&mut self) {
            self.process.space().moved_on();
            core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        }
        fn running(&mut self) -> CpuSet {
            crate::threads::cpus_running(self.process.root())
        }
        fn started(&mut self) -> CpuSet {
            crate::arch::smp::started()
        }
        fn off(&mut self) -> CpuSet {
            CpuSet::EMPTY
        }
        fn ask(&mut self, cpus: CpuSet, asid: Option<u16>) {
            mmu::forget_on(cpus, self.pages.start, self.pages.end, asid);
        }
        fn forget_here(&mut self, asid: Option<u16>) {
            mmu::forget_here(self.pages.start, self.pages.end, asid);
        }
    }

    // Interrupts off: this CPU is not moved while it decides which CPUs
    // are others (`forget_on` answers requests while it waits).
    let were_enabled = crate::arch::disable_interrupts();
    let me = crate::arch::cpu();
    let tag = process.space().tag();
    kernel64::riscv64::asid::shootdown(mmu::tags_on(), tag, me, &mut Kernel { process, pages });
    crate::arch::restore_interrupts(were_enabled);
}

/// SPARC64 (k173-5): one CPU, with contexts - a switch keeps what the
/// TLB holds of a process. Running the process's tables, this CPU
/// forgets the pages (under its context); not running them, it may
/// still hold them under the process's context, so the process moves to
/// a new generation (spaces.rs), and the switch back to it forgets the
/// whole context first. Interrupts off: with one CPU, no switch comes
/// between the look and what it decides.
#[cfg(target_arch = "sparc64")]
pub fn shootdown(process: &crate::process::Process, pages: core::ops::Range<u64>) {
    let were_enabled = crate::arch::disable_interrupts();
    if crate::threads::cpus_running(process.root()).contains(crate::arch::cpu()) {
        crate::arch::mmu::forget_everywhere(pages.start, pages.end);
    } else {
        process.space().moved_on();
    }
    crate::arch::restore_interrupts(were_enabled);
}

/// s390x (K172): this one forgets (its `forget_everywhere`). PowerPC64
/// (K171, k171-3): `forget_everywhere` is `tlbie` under every running
/// CPU's PID, which reaches every CPU and is waited for (`tlbsync;
/// ptesync`) - a shootdown without an IPI, as AArch64's `tlbi ...is`.
#[cfg(any(target_arch = "s390x", target_arch = "powerpc64"))]
pub fn shootdown(_process: &crate::process::Process, pages: core::ops::Range<u64>) {
    crate::arch::mmu::forget_everywhere(pages.start, pages.end);
}
