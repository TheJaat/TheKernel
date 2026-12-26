//! The first instructions of the kernel on SPARC64 (K173), the trap
//! table, the register windows' spill and fill, and the TLB miss handler.
//!
//! QEMU's sun4u loads the raw image (`-kernel`, the ELF file made flat by
//! the Makefile) at physical 0x404000, and OpenBIOS jumps to it at its
//! own virtual address for it, 0x40004000, at trap level 0, privileged,
//! in context 0, with the client interface's address in %o4. The image
//! is linked at the image's window, KERNEL_WINDOW + 0x404000 = 0x80404000
//! (linker-sparc64.ld), so the first instructions run where they are
//! not linked - branches and `call` only, which are relative - and:
//!
//!   1. turn interrupts off (OpenBIOS leaves PSTATE.IE set);
//!   2. load locked 4 MiB TTEs, data and instruction, for the whole
//!      image at its window (`kernel64::sparc64::tte::locked`): the trap
//!      table and the miss handler run from them, so they can never
//!      miss, and until the kernel's trap table is in (`arch::init_cpu`)
//!      the rest of the image cannot miss either - OpenBIOS's handler
//!      would not know it;
//!   3. jump to the window;
//!   4. zero `.bss`; spill OpenBIOS's register windows to its stacks
//!      (`flushw`, while its trap table still takes the spills), so that
//!      nothing ever returns or spills into them later;
//!   5. call `kernel_main(client interface)` on the boot stack.
//!
//! # The TLB, and who fills it
//!
//! The sun4u MMU walks nothing: a TLB miss is a trap (fast instruction
//! or data access MMU miss), taken with the MMU globals, and the handler
//! below writes the TTE through the TLB's data-in register - with the
//! missing address and context the MMU put in its tag access register.
//! It answers, in order (`kernel64::sparc64::window_of`, the same rule
//! tested on the host):
//!
//!   - the image's window (context 0's) and the direct map (global): a
//!     4 MiB TTE made from the address alone - no tables;
//!   - before the kernel's tables, the low 2 GiB as physical memory in
//!     context 0 (the boot identity window: mm::init writes its first
//!     tables at their physical addresses, as MIPS's ERL window);
//!   - otherwise paging.rs's tree (`Format::Sparc`): the kernel's for
//!     the high half, the process's for the low, read physically
//!     (ASI_PHYS_USE_EC), so the walk itself never misses. A leaf
//!     becomes its TTE as `sparc64::tte_of_leaf` says, a big page's as
//!     `tte_of_big`.
//!
//! Anything else - nothing mapped, or a write to a page without W (the
//! fast data access protection trap) - is the general trap path's
//! (traps.rs), with the address left in `TLB_ROOTS[3]`.
//!
//! # Register windows
//!
//! Eight windows. A `save` with none free traps (spill), a `restore`
//! with none to return to traps (fill); the handlers here move one
//! window to or from the stack its %sp names, biased by 2047.
//!
//! The kernel's windows are WSTATE's 0 (spill_0_normal, fill_0_normal).
//! A program's are WSTATE's 1 (k173-5): in user mode its own (normal),
//! written to and read from its stack as if by itself (ASI 0x11, the
//! secondary context, which is always the running program's). When a
//! program traps, `trap_common` makes the windows it holds "other"
//! windows (%otherwin) before the kernel uses any; one the kernel then
//! needs is spilled (spill_1_other) into the thread's window buffer at
//! the top of its kernel stack (`kernel64::sparc64::windows`), never to
//! the program's stack: a fault there, two trap levels deep, would have
//! no way back. traps.rs writes the buffer to the program's stack
//! before the return, where a fault is an ordinary one. On the way back
//! the windows left are the program's own again.
//!
//! A program's own spill or fill can fault (its stack not filled yet,
//! or not memory at all): the miss two trap levels deep then comes to
//! `sparc_nested`, which drops the spill or fill and makes it a trap
//! from the program - traps.rs fills the page, or stops the program,
//! and the `save` or `restore` runs again.
//!
//! # Contexts
//!
//! A program runs in its own MMU context (its space's tag, mmu.rs). The
//! kernel runs in context 0: the trap entry from a program sets the
//! primary context to 0, the way back sets it to the secondary - which
//! mmu.rs keeps as the running process's - before `retry`.

use core::arch::global_asm;
use core::sync::atomic::AtomicU64;

use crate::mm::STACK_SLOT;
use kernel64::memory::addr::PAGE_SIZE;
use kernel64::sparc64::{pstate, windows, wstate, KERNEL_WINDOW, LOAD_ADDRESS, MINIMUM_FRAME, STACK_BIAS, WINDOW_PAGE};

/// The boot stack: the slot less its guard page, as on the other CPUs.
const BOOT_STACK_SIZE: u64 = STACK_SLOT - PAGE_SIZE;

/// The most locked TTEs the image may take: 8 of 4 MiB (the TLBs have 64
/// entries each).
pub const MOST_LOCKED: u64 = 8;

/// What the miss handler reads, physically: [the process's root, the
/// kernel's root, the boot identity window's end (0 once closed), the
/// last unanswered miss's tag (address | context), the trap type of the
/// last fault inside a program's spill or fill (`sparc_nested`), and
/// the TSB's physical address (k173-6; 0: no TSB, every miss walks)].
#[no_mangle]
pub static TLB_ROOTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// The top of the running thread's kernel stack (`set_kernel_stack`, at
/// every switch): where a program's trap makes its frame, below the
/// window buffer.
#[no_mangle]
pub static SPARC_KERNEL_STACK: AtomicU64 = AtomicU64::new(0);

/// How many TTEs the entry locked, for the report.
#[no_mangle]
pub static LOCKED_TTES: AtomicU64 = AtomicU64::new(0);

global_asm!(
    r#"
    ! A 64-bit absolute address into a register: `tmp` is clobbered.
    .macro SETX sym, tmp, reg
    sethi   %hh(\sym), \tmp
    or      \tmp, %hm(\sym), \tmp
    sllx    \tmp, 32, \tmp
    sethi   %lm(\sym), \reg
    or      \reg, %lo(\sym), \reg
    or      \reg, \tmp, \reg
    .endm

    .section .text.entry, "ax"
    .global _start
_start:
    ! 1. Interrupts off, the FPU on, privileged.
    wrpr    %g0, {kernel_pstate}, %pstate
    mov     %o4, %l7                        ! the client interface

    ! 2. Locked TTEs for the image: VA = window + 4 MiB * n, PA = 4 MiB * n
    ! from the 4 MiB the image starts in, as many as it takes.
    SETX    __kernel_end, %g1, %g2
    SETX    {window_start}, %g1, %g3        ! the first TTE's address
    sub     %g2, %g3, %g2
    sethi   %hi({window_page}), %g1
    sub     %g1, 1, %g1
    add     %g2, %g1, %g2
    srlx    %g2, 22, %g2                    ! how many
    cmp     %g2, {most_locked}
    bgu,pn  %xcc, .Ltoo_big
    nop
    rd      %pc, %g6                        ! for `flush`: mapped
    mov     0, %g4                          ! n
    mov     {tag_access}, %g1
1:  sllx    %g4, 22, %g5
    add     %g3, %g5, %g7                   ! VA
    SETX    {first_tte}, %o5, %o3
    add     %o3, %g5, %o3                   ! TTE
    stxa    %g7, [%g1] {dmmu}
    stxa    %o3, [%g0] {dtlb_data_in}
    membar  #Sync
    stxa    %g7, [%g1] {immu}
    stxa    %o3, [%g0] {itlb_data_in}
    flush   %g6
    add     %g4, 1, %g4
    cmp     %g4, %g2
    blu,pt  %xcc, 1b
    nop

    ! 3. To the window.
    SETX    .Lhigh, %g1, %g2
    jmpl    %g2, %g0
    nop
.Lhigh:

    ! 4. .bss, eight bytes at a time; OpenBIOS's windows to its stacks.
    SETX    __bss_start, %g1, %g2
    SETX    __bss_end, %g1, %g3
2:  cmp     %g2, %g3
    bgeu,pn %xcc, 3f
    nop
    stx     %g0, [%g2]
    ba,pt   %xcc, 2b
    add     %g2, 8, %g2
3:  SETX    LOCKED_TTES, %g1, %g6           ! (in .bss: after the zeroing)
    stx     %g4, [%g6]
    flushw
    rdpr    %ver, %g1
    and     %g1, 0x1f, %g1
    wrpr    %g1, 0, %cleanwin
    wrpr    %g0, 0, %otherwin
    wrpr    %g0, 0, %wstate
    wrpr    %g0, 0, %pil

    ! 5. The boot stack; no frame above this one.
    SETX    boot_stack_top, %g1, %sp
    sub     %sp, {bias} + {frame}, %sp
    mov     0, %fp
    mov     0, %i7
    call    kernel_main
    mov     %l7, %o0
.Ltoo_big:
    ba,pt   %xcc, .Ltoo_big
    nop

    ! ---- the trap table ---------------------------------------------------
    ! 512 entries of 32 bytes for TL 0, then 512 for TL > 0; anything not
    ! handled here goes to trap_common (traps.rs).
    .macro GENERIC count, target
    .rept \count
    ba,a,pt %xcc, \target
    .skip   28
    .endr
    .endm

    .macro CLEAN_WINDOW
    rdpr    %cleanwin, %l0
    add     %l0, 1, %l0
    wrpr    %l0, 0, %cleanwin
    clr     %l0
    clr     %l1
    clr     %l2
    clr     %l3
    clr     %l4
    clr     %l5
    clr     %l6
    clr     %l7
    clr     %o0
    clr     %o1
    clr     %o2
    clr     %o3
    clr     %o4
    clr     %o5
    clr     %o6
    clr     %o7
    retry
    .skip   128 - 20 * 4
    .endm

    .macro MISS mmu, which
    mov     {tag_access}, %g1
    ldxa    [%g1] \mmu, %g1
    ba,pt   %xcc, sparc_miss
    mov     \which, %g4
    .skip   128 - 4 * 4
    .endm

    .macro PROTECTION
    mov     {tag_access}, %g1
    ldxa    [%g1] {dmmu}, %g1
    ba,pt   %xcc, sparc_unanswered
    nop
    .skip   128 - 4 * 4
    .endm

    .macro SPILL
    stx     %l0, [%sp + {bias} + 0]
    stx     %l1, [%sp + {bias} + 8]
    stx     %l2, [%sp + {bias} + 16]
    stx     %l3, [%sp + {bias} + 24]
    stx     %l4, [%sp + {bias} + 32]
    stx     %l5, [%sp + {bias} + 40]
    stx     %l6, [%sp + {bias} + 48]
    stx     %l7, [%sp + {bias} + 56]
    stx     %i0, [%sp + {bias} + 64]
    stx     %i1, [%sp + {bias} + 72]
    stx     %i2, [%sp + {bias} + 80]
    stx     %i3, [%sp + {bias} + 88]
    stx     %i4, [%sp + {bias} + 96]
    stx     %i5, [%sp + {bias} + 104]
    stx     %i6, [%sp + {bias} + 112]
    stx     %i7, [%sp + {bias} + 120]
    saved
    retry
    .skip   128 - 18 * 4
    .endm

    ! A program's window to or from its stack, as if by the program
    ! (ASI 0x11: the secondary context, its own).
    .macro SPILL_PROGRAM
    wr      %g0, {aius}, %asi
    stxa    %l0, [%sp + {bias} + 0] %asi
    stxa    %l1, [%sp + {bias} + 8] %asi
    stxa    %l2, [%sp + {bias} + 16] %asi
    stxa    %l3, [%sp + {bias} + 24] %asi
    stxa    %l4, [%sp + {bias} + 32] %asi
    stxa    %l5, [%sp + {bias} + 40] %asi
    stxa    %l6, [%sp + {bias} + 48] %asi
    stxa    %l7, [%sp + {bias} + 56] %asi
    stxa    %i0, [%sp + {bias} + 64] %asi
    stxa    %i1, [%sp + {bias} + 72] %asi
    stxa    %i2, [%sp + {bias} + 80] %asi
    stxa    %i3, [%sp + {bias} + 88] %asi
    stxa    %i4, [%sp + {bias} + 96] %asi
    stxa    %i5, [%sp + {bias} + 104] %asi
    stxa    %i6, [%sp + {bias} + 112] %asi
    stxa    %i7, [%sp + {bias} + 120] %asi
    saved
    retry
    .skip   128 - 19 * 4
    .endm

    .macro FILL_PROGRAM
    wr      %g0, {aius}, %asi
    ldxa    [%sp + {bias} + 0] %asi, %l0
    ldxa    [%sp + {bias} + 8] %asi, %l1
    ldxa    [%sp + {bias} + 16] %asi, %l2
    ldxa    [%sp + {bias} + 24] %asi, %l3
    ldxa    [%sp + {bias} + 32] %asi, %l4
    ldxa    [%sp + {bias} + 40] %asi, %l5
    ldxa    [%sp + {bias} + 48] %asi, %l6
    ldxa    [%sp + {bias} + 56] %asi, %l7
    ldxa    [%sp + {bias} + 64] %asi, %i0
    ldxa    [%sp + {bias} + 72] %asi, %i1
    ldxa    [%sp + {bias} + 80] %asi, %i2
    ldxa    [%sp + {bias} + 88] %asi, %i3
    ldxa    [%sp + {bias} + 96] %asi, %i4
    ldxa    [%sp + {bias} + 104] %asi, %i5
    ldxa    [%sp + {bias} + 112] %asi, %i6
    ldxa    [%sp + {bias} + 120] %asi, %i7
    restored
    retry
    .skip   128 - 19 * 4
    .endm

    ! A program's window while the kernel runs: into the buffer.
    .macro SPILL_OTHER
    ba,a,pt %xcc, sparc_spill_other
    .skip   124
    .endm

    .macro FILL
    ldx     [%sp + {bias} + 0], %l0
    ldx     [%sp + {bias} + 8], %l1
    ldx     [%sp + {bias} + 16], %l2
    ldx     [%sp + {bias} + 24], %l3
    ldx     [%sp + {bias} + 32], %l4
    ldx     [%sp + {bias} + 40], %l5
    ldx     [%sp + {bias} + 48], %l6
    ldx     [%sp + {bias} + 56], %l7
    ldx     [%sp + {bias} + 64], %i0
    ldx     [%sp + {bias} + 72], %i1
    ldx     [%sp + {bias} + 80], %i2
    ldx     [%sp + {bias} + 88], %i3
    ldx     [%sp + {bias} + 96], %i4
    ldx     [%sp + {bias} + 104], %i5
    ldx     [%sp + {bias} + 112], %i6
    ldx     [%sp + {bias} + 120], %i7
    restored
    retry
    .skip   128 - 18 * 4
    .endm

    ! `target`: where the rest go - trap_common at TL 0, sparc_nested
    ! above (a fault inside a program's spill or fill is recovered).
    .macro HALF target
    GENERIC 0x24, \target          ! 0x000-0x023
    CLEAN_WINDOW                    ! 0x024-0x027
    GENERIC 0x64 - 0x28, \target   ! 0x028-0x063
    MISS    {immu}, 1               ! 0x064-0x067: instruction miss
    MISS    {dmmu}, 0               ! 0x068-0x06b: data miss
    PROTECTION                      ! 0x06c-0x06f
    GENERIC 0x80 - 0x70, \target   ! 0x070-0x07f
    SPILL                           ! 0x080-0x083: spill_0_normal
    SPILL_PROGRAM                   ! 0x084-0x087: spill_1_normal
    GENERIC 0xa4 - 0x88, \target   ! 0x088-0x0a3
    SPILL_OTHER                     ! 0x0a4-0x0a7: spill_1_other
    GENERIC 0xc0 - 0xa8, \target   ! 0x0a8-0x0bf
    FILL                            ! 0x0c0-0x0c3: fill_0_normal
    FILL_PROGRAM                    ! 0x0c4-0x0c7: fill_1_normal
    GENERIC 0xe4 - 0xc8, \target   ! 0x0c8-0x0e3
    FILL_PROGRAM                    ! 0x0e4-0x0e7: fill_1_other
    GENERIC 0x200 - 0xe8, \target  ! 0x0e8-0x1ff
    .endm

    .section .text.traps, "ax"
    .balign 32768
    .global trap_table
trap_table:
    HALF    trap_common
    HALF    sparc_nested

    ! ---- the miss handler -----------------------------------------------
    ! MMU globals: %g1 the tag access (address | context), %g4 1 for the
    ! instruction TLB, 0 for the data TLB. See the module's comment.
sparc_miss:
    srlx    %g1, 13, %g2
    sllx    %g2, 13, %g2                    ! %g2: the address
    ! The image's window: context 0, less than 2 GiB above 2 GiB.
    sllx    %g1, 51, %g7
    srlx    %g7, 51, %g7                    ! %g7: the context (13 bits)
    sethi   %hi({window}), %g5
    sub     %g2, %g5, %g6                   ! %g6: the physical address
    srlx    %g6, 31, %g3
    or      %g3, %g7, %g3                   ! 0: in the window, context 0
    brz,pt  %g3, .Lwindow
    mov     0, %g7                          ! not global: context 0's
.Lnot_image:
    ! The direct map: less than 2^46 above DIRECT_MAP (-2^47). Global.
    mov     1, %g5
    sllx    %g5, 47, %g5
    sub     %g0, %g5, %g5
    sub     %g2, %g5, %g6
    srlx    %g6, 46, %g3
    brz,pn  %g3, .Lwindow
    mov     1, %g7
    ! The roots, at TLB_ROOTS's physical address (its address less the
    ! image window's start).
    SETX    TLB_ROOTS, %g3, %g5
    sethi   %hi({window}), %g3
    sub     %g5, %g3, %g5
    brlz,pn %g2, .Lkernel_tree
    mov     1, %g7                          ! the kernel's half: global
    ! The boot identity window: context 0, below its end. Nothing else
    ! low is context 0's (window_of's Nothing).
    sllx    %g1, 51, %g7
    brnz,pn %g7, .Lprocess_tree
    add     %g5, 16, %g6
    ldxa    [%g6] {phys}, %g3               ! the identity window's end
    cmp     %g2, %g3
    blu,pn  %xcc, .Lwindow
    mov     %g2, %g6                        ! (%g7 is 0: not global)
    ba,a,pt %xcc, .Lunanswered
.Lprocess_tree:
    mov     0, %g7
    ba,pt   %xcc, .Ltsb
    mov     0, %g3                          ! the process's root: TLB_ROOTS[0]
.Lkernel_tree:
    mov     8, %g3                          ! the kernel's: TLB_ROOTS[1]
.Ltsb:
    ! The TSB first (k173-6), before the root is even read: the entry
    ! for the address's page, its tag the tag access register's
    ! (address | context) when it holds the TTE. From here %g5 is the
    ! entry's physical address (0: no TSB), for the walk's answer to be
    ! kept there (.Lfill).
    add     %g5, 40, %g6
    ldxa    [%g6] {phys}, %g6               ! the TSB, physical (0: none)
    brz,pn  %g6, .Lno_tsb
    add     %g5, %g3, %g3                   ! the root's place in TLB_ROOTS
    srlx    %g2, 13, %g5
    and     %g5, {tsb_mask}, %g5
    sllx    %g5, 4, %g5
    add     %g6, %g5, %g5                   ! the entry: (address >> 13) mod entries
    ldxa    [%g5] {phys}, %g6               ! its tag
    cmp     %g6, %g1
    bne,pn  %xcc, .Lroot
    add     %g5, 8, %g6
    ba,pt   %xcc, .Lload
    ldxa    [%g6] {phys}, %g3               ! a hit: its TTE
.Lno_tsb:
    mov     0, %g5
.Lroot:
    ldxa    [%g3] {phys}, %g3               ! the root
.Lwalk:
    brz,pn  %g3, .Lunanswered
    nop
    srlx    %g2, 43, %g6                    ! level 4: bits 47-43
    and     %g6, 0x1f, %g6
    sllx    %g6, 3, %g6
    ldxa    [%g3 + %g6] {phys}, %g3
    andcc   %g3, 1, %g0
    be,pn   %xcc, .Lunanswered
    sllx    %g3, 23, %g3                    ! the table's address: bits 40-12
    srlx    %g3, 35, %g3
    sllx    %g3, 12, %g3
    srlx    %g2, 33, %g6                    ! level 3: bits 42-33
    and     %g6, 0x3ff, %g6
    sllx    %g6, 3, %g6
    ldxa    [%g3 + %g6] {phys}, %g3
    andcc   %g3, 1, %g0
    be,pn   %xcc, .Lunanswered
    sllx    %g3, 23, %g3
    srlx    %g3, 35, %g3
    sllx    %g3, 12, %g3
    srlx    %g2, 23, %g6                    ! level 2: bits 32-23
    and     %g6, 0x3ff, %g6
    sllx    %g6, 3, %g6
    ldxa    [%g3 + %g6] {phys}, %g3
    andcc   %g3, 1, %g0
    be,pn   %xcc, .Lunanswered
    andcc   %g3, {big}, %g0
    bne,pn  %xcc, .Lbig
    sllx    %g3, 23, %g3
    srlx    %g3, 35, %g3
    sllx    %g3, 12, %g3
    srlx    %g2, 13, %g6                    ! level 1: bits 22-13
    and     %g6, 0x3ff, %g6
    sllx    %g6, 3, %g6
    ldxa    [%g3 + %g6] {phys}, %g3
    andcc   %g3, 1, %g0
    be,pn   %xcc, .Lunanswered
    ! The leaf's TTE: the address (bits 40-13), W, P, E, CV, CP; valid;
    ! global in the kernel's half.
    sllx    %g3, 23, %g6
    srlx    %g6, 36, %g6
    sllx    %g6, 13, %g6
    and     %g3, 0x3e, %g3
    or      %g3, %g6, %g3
    mov     1, %g6
    sllx    %g6, 63, %g6
    or      %g3, %g6, %g3
    or      %g3, %g7, %g3
.Lfill:
    ! The walk's answer kept in the TSB's entry, if there is a TSB: the
    ! TTE, then its tag (one CPU, interrupts off at TL 1: no one reads
    ! the entry in between).
    brz,pn  %g5, .Lload
    add     %g5, 8, %g6
    stxa    %g3, [%g6] {phys}
    stxa    %g1, [%g5] {phys}
.Lload:
    brnz,pn %g4, 4f
    nop
    stxa    %g3, [%g0] {dtlb_data_in}
    retry
4:  stxa    %g3, [%g0] {itlb_data_in}
    retry

.Lbig:
    ! A big page's leaf, its table's address bits shifted away: the
    ! 4 MiB TTE of the half the address is in (tte_of_big). %g3 holds
    ! the leaf << 23 here. %g5 is the TSB's entry: %g7 (the global bit)
    ! takes the TTE's bits as they are made.
    srlx    %g3, 23, %g3                    ! the leaf again
    and     %g3, 0x3e, %g6
    or      %g7, %g6, %g7                   ! W, P, E, CV, CP; global
    sllx    %g3, 23, %g6
    srlx    %g6, 46, %g6
    sllx    %g6, 23, %g6                    ! bits 40-23
    or      %g7, %g6, %g7
    srlx    %g2, 22, %g3
    and     %g3, 1, %g3
    sllx    %g3, 22, %g3
    or      %g7, %g3, %g7                   ! bit 22: the address's half
    mov     7, %g3
    sllx    %g3, 61, %g3                    ! valid, 4 MiB
    ba,pt   %xcc, .Lfill
    or      %g3, %g7, %g3

.Lwindow:
    ! %g6 the physical address: its 4 MiB, cacheable, privileged,
    ! writable, global as %g7 says (tte::window).
    sllx    %g6, 23, %g6
    srlx    %g6, 45, %g6
    sllx    %g6, 22, %g6
    mov     7, %g3
    sllx    %g3, 61, %g3
    or      %g3, %g6, %g3
    or      %g3, %g7, %g3
    ba,pt   %xcc, .Lload
    or      %g3, {window_flags}, %g3

    ! Not answered: the tag kept for traps.rs (TLB_ROOTS[3], physically),
    ! then the general path - by way of sparc_nested's check.
sparc_unanswered:
.Lunanswered:
    SETX    TLB_ROOTS, %g3, %g5
    sethi   %hi({window}), %g3
    sub     %g5, %g3, %g5
    add     %g5, 24, %g6
    stxa    %g1, [%g6] {phys}

    ! ---- a trap above trap level 1 ----------------------------------
    ! At TL 2, inside a program's own spill or fill (TL 1's trap, taken
    ! from user mode): that spill or fill is dropped - back to TL 1, the
    ! window the program was in - and it becomes the program's trap, to
    ! traps.rs, which fills the page or stops the program. This trap's
    ! type is kept in TLB_ROOTS[4]. Anything else: the general path,
    ! which stops the kernel (a trap inside a trap handler).
sparc_nested:
    rdpr    %tl, %g3
    cmp     %g3, 2
    bne,pt  %xcc, trap_common
    nop
    rdpr    %tt, %g4
    wrpr    %g0, 1, %tl
    rdpr    %tt, %g3
    cmp     %g3, {spill_program}
    be,pn   %xcc, 1f
    cmp     %g3, {fill_program}
    bne,pn  %xcc, 2f
    nop
1:  rdpr    %tstate, %g5
    sethi   %hi({tstate_priv}), %g3
    andcc   %g5, %g3, %g0
    bne,pn  %xcc, 2f
    nop
    SETX    TLB_ROOTS, %g3, %g6
    sethi   %hi({window}), %g3
    sub     %g6, %g3, %g6
    add     %g6, 32, %g6
    stxa    %g4, [%g6] {phys}
    and     %g5, {cwp_mask}, %g5
    wrpr    %g5, 0, %cwp
    ba,a,pt %xcc, trap_common
2:  wrpr    %g0, 2, %tl
    ba,a,pt %xcc, trap_common

    ! ---- a program's window into the buffer ---------------------------
    ! The window to spill is the current one; %g6 and %g7 are the only
    ! registers used (the alternate globals': trap_common keeps nothing
    ! in those two). The buffer is at the top of the thread's kernel
    ! stack (kernel64::sparc64::windows): a count, then the windows.
    .macro BUFFER_SPILL
    SETX    SPARC_KERNEL_STACK, %g6, %g7
    ldx     [%g7], %g7
    sub     %g7, {buffer}, %g7              ! the buffer
    ldx     [%g7], %g6                      ! how many it holds
    cmp     %g6, {slots}
    bgeu,pn %xcc, .Lbuffer_full
    mulx    %g6, {slot}, %g6
    add     %g6, 8, %g6
    add     %g7, %g6, %g6                   ! the slot
    stx     %l0, [%g6 + 0]
    stx     %l1, [%g6 + 8]
    stx     %l2, [%g6 + 16]
    stx     %l3, [%g6 + 24]
    stx     %l4, [%g6 + 32]
    stx     %l5, [%g6 + 40]
    stx     %l6, [%g6 + 48]
    stx     %l7, [%g6 + 56]
    stx     %i0, [%g6 + 64]
    stx     %i1, [%g6 + 72]
    stx     %i2, [%g6 + 80]
    stx     %i3, [%g6 + 88]
    stx     %i4, [%g6 + 96]
    stx     %i5, [%g6 + 104]
    stx     %i6, [%g6 + 112]
    stx     %i7, [%g6 + 120]
    stx     %sp, [%g6 + {slot_sp}]
    ldx     [%g7], %g6
    add     %g6, 1, %g6
    stx     %g6, [%g7]
    .endm

sparc_spill_other:
    BUFFER_SPILL
    saved
    retry
.Lbuffer_full:
    ba,pt   %xcc, .Lbuffer_full             ! never: a program has fewer windows
    nop

    ! ---- the general path (traps.rs says what it does) ----------------
trap_common:
    wrpr    %g0, {kernel} | {ag}, %pstate   ! the alternate globals, IE off
    rdpr    %tstate, %g1
    sethi   %hi({tstate_priv}), %g2
    andcc   %g1, %g2, %g0
    bne,pt  %xcc, .Lkernel_frame
    nop
    ! From a program. Context 0 for the kernel at TL 0 (the secondary
    ! stays the program's).
    mov     {primary_context}, %g2
    stxa    %g0, [%g2] {dmmu}
    SETX    trap_common, %g2, %g3
    flush   %g3
    ! A window for the frame: if none is free, the oldest of the
    ! program's (CWP + 2) into the buffer.
    rdpr    %cansave, %g2
    brnz,pt %g2, 1f
    nop
    rdpr    %cwp, %g2
    rdpr    %ver, %g4
    and     %g4, 0x1f, %g4                  ! NWINDOWS - 1
    add     %g2, 2, %g3
    cmp     %g3, %g4
    bleu,pt %xcc, 2f
    nop
    sub     %g3, %g4, %g3
    sub     %g3, 1, %g3
2:  wrpr    %g3, 0, %cwp
    BUFFER_SPILL
    saved
    wrpr    %g2, 0, %cwp
    ! The thread's kernel stack, below its window buffer.
1:  SETX    SPARC_KERNEL_STACK, %g2, %g3
    ldx     [%g3], %g3
    sub     %g3, {buffer} + {bias}, %g3
    save    %g3, -({frame} + {trap_frame}), %sp
    ! The program's windows - the one it trapped in among them now - are
    ! other windows while the kernel runs; every window clean for it.
    rdpr    %canrestore, %g2
    wrpr    %g0, 0, %canrestore
    wrpr    %g2, 0, %otherwin
    wrpr    %g0, {wstate_kernel}, %wstate
    rdpr    %ver, %g2
    and     %g2, 0x1f, %g2
    ba,pt   %xcc, .Lframe_made
    wrpr    %g2, 0, %cleanwin
.Lkernel_frame:
    save    %sp, -({frame} + {trap_frame}), %sp
.Lframe_made:
    rdpr    %tstate, %l0
    rdpr    %tpc, %l1
    rdpr    %tnpc, %l2
    rdpr    %tt, %l3
    rdpr    %tl, %l4
    rd      %y, %l5
    wrpr    %g0, {kernel}, %pstate          ! the normal globals, IE off
    wrpr    %g0, 0, %tl
    add     %sp, {bias} + {frame}, %o0
    stx     %g1, [%o0 + 8]
    stx     %g2, [%o0 + 16]
    stx     %g3, [%o0 + 24]
    stx     %g4, [%o0 + 32]
    stx     %g5, [%o0 + 40]
    stx     %g6, [%o0 + 48]
    stx     %g7, [%o0 + 56]
    stx     %i0, [%o0 + {o} + 0]
    stx     %i1, [%o0 + {o} + 8]
    stx     %i2, [%o0 + {o} + 16]
    stx     %i3, [%o0 + {o} + 24]
    stx     %i4, [%o0 + {o} + 32]
    stx     %i5, [%o0 + {o} + 40]
    stx     %i6, [%o0 + {o} + 48]
    stx     %i7, [%o0 + {o} + 56]
    stx     %l0, [%o0 + {tstate}]
    stx     %l1, [%o0 + {tpc}]
    stx     %l2, [%o0 + {tnpc}]
    stx     %l3, [%o0 + {tt}]
    stx     %l4, [%o0 + {tl}]
    stx     %l5, [%o0 + {y}]
    call    sparc_trap
    mov     %o0, %l6
    ldx     [%l6 + {tstate}], %l0
    ldx     [%l6 + {tpc}], %l1
    ldx     [%l6 + {tnpc}], %l2
    ldx     [%l6 + {y}], %l5
    wr      %l5, 0, %y
    ldx     [%l6 + 8], %g1
    ldx     [%l6 + 16], %g2
    ldx     [%l6 + 24], %g3
    ldx     [%l6 + 32], %g4
    ldx     [%l6 + 40], %g5
    ldx     [%l6 + 48], %g6
    ldx     [%l6 + 56], %g7
    ldx     [%l6 + {o} + 0], %i0
    ldx     [%l6 + {o} + 8], %i1
    ldx     [%l6 + {o} + 16], %i2
    ldx     [%l6 + {o} + 24], %i3
    ldx     [%l6 + {o} + 32], %i4
    ldx     [%l6 + {o} + 40], %i5
    ldx     [%l6 + {o} + 48], %i6
    ldx     [%l6 + {o} + 56], %i7
    wrpr    %g0, {kernel} | {ag}, %pstate   ! the alternate globals: scratch
    wrpr    %l4, 0, %tl
    wrpr    %l1, 0, %tpc
    wrpr    %l2, 0, %tnpc
    mov     %l0, %g1
    sethi   %hi({tstate_priv}), %g2
    andcc   %g1, %g2, %g0
    bne,pt  %xcc, .Lkernel_return
    nop
    ! To a program: the other windows its own again, the window it
    ! trapped in restored (filled from its stack if the buffer took it:
    ! traps.rs wrote it there), clean windows only those it has, and its
    ! context for TL 0.
    rdpr    %otherwin, %g2
    wrpr    %g2, 0, %canrestore
    wrpr    %g0, 0, %otherwin
    wrpr    %g0, {wstate_program}, %wstate
    restore
    rdpr    %canrestore, %g2
    wrpr    %g2, 0, %cleanwin
    mov     {secondary_context}, %g2
    ldxa    [%g2] {dmmu}, %g3
    mov     {primary_context}, %g2
    stxa    %g3, [%g2] {dmmu}
    SETX    trap_common, %g2, %g3
    ba,pt   %xcc, .Lretry
    flush   %g3
.Lkernel_return:
    restore
.Lretry:
    rdpr    %cwp, %g2
    andn    %g1, {cwp_mask}, %g1
    or      %g1, %g2, %g1
    wrpr    %g1, 0, %tstate
    retry

    ! ---- into a program for the first time ---------------------------
    ! sparc_enter_user(entry, stack pointer (biased), first, second,
    ! tstate, thread pointer): every window but this one to the kernel's
    ! stack, the buffer empty, the program's registers - every one zero
    ! but %o0 and %o1 (the two arguments), %sp, and %g7 (the thread
    ! pointer, the SPARC ABI's) - its window states and its context, and
    ! `retry` into it at TL 1. Never returns.
    .global sparc_enter_user
sparc_enter_user:
    wrpr    %g0, {kernel}, %pstate          ! IE off, the normal globals
    flushw
    SETX    SPARC_KERNEL_STACK, %g1, %g2
    ldx     [%g2], %g2
    sub     %g2, {buffer}, %g2
    stx     %g0, [%g2]
    wr      %g0, 0, %y
    wrpr    %g0, {kernel} | {ag}, %pstate
    mov     %o0, %g1                        ! the entry
    mov     %o4, %g2                        ! TSTATE, CWP aside
    wrpr    %g0, {kernel}, %pstate
    mov     %o5, %g7
    clr     %g1
    clr     %g2
    clr     %g3
    clr     %g4
    clr     %g5
    clr     %g6
    mov     %o1, %o6
    mov     %o2, %o0
    mov     %o3, %o1
    clr     %o2
    clr     %o3
    clr     %o4
    clr     %o5
    clr     %o7
    clr     %l0
    clr     %l1
    clr     %l2
    clr     %l3
    clr     %l4
    clr     %l5
    clr     %l6
    clr     %l7
    clr     %i0
    clr     %i1
    clr     %i2
    clr     %i3
    clr     %i4
    clr     %i5
    clr     %i6
    clr     %i7
    wrpr    %g0, {kernel} | {ag}, %pstate
    wrpr    %g0, 0, %canrestore
    wrpr    %g0, 0, %otherwin
    rdpr    %ver, %g3
    and     %g3, 0x1f, %g3
    sub     %g3, 1, %g3
    wrpr    %g3, 0, %cansave                ! NWINDOWS - 2
    wrpr    %g0, 0, %cleanwin
    wrpr    %g0, {wstate_program}, %wstate
    wrpr    %g0, 1, %tl
    wrpr    %g1, 0, %tpc
    add     %g1, 4, %g1
    wrpr    %g1, 0, %tnpc
    rdpr    %cwp, %g3
    or      %g2, %g3, %g2
    wrpr    %g2, 0, %tstate
    mov     {secondary_context}, %g2
    ldxa    [%g2] {dmmu}, %g3
    mov     {primary_context}, %g2
    stxa    %g3, [%g2] {dmmu}
    SETX    trap_common, %g2, %g3
    flush   %g3
    clr     %g1
    clr     %g2
    clr     %g3
    retry


    ! ---- the boot stack -------------------------------------------------
    .section .bss.boot_stack, "aw", @nobits
    .balign {stack_slot}
    .global __boot_stack_guard
__boot_stack_guard:
    .skip {page_size}
    .skip {stack_size}
    .global boot_stack_top
boot_stack_top:
"#,
    kernel_pstate = const pstate::KERNEL,
    window_start = const KERNEL_WINDOW + (LOAD_ADDRESS & !(WINDOW_PAGE - 1)),
    window = const KERNEL_WINDOW,
    first_tte = const kernel64::sparc64::tte::locked(LOAD_ADDRESS),
    window_page = const WINDOW_PAGE,
    most_locked = const MOST_LOCKED,
    tag_access = const kernel64::sparc64::mmu_register::TAG_ACCESS,
    dmmu = const kernel64::sparc64::asi::DMMU,
    immu = const kernel64::sparc64::asi::IMMU,
    dtlb_data_in = const kernel64::sparc64::asi::DTLB_DATA_IN,
    itlb_data_in = const kernel64::sparc64::asi::ITLB_DATA_IN,
    phys = const kernel64::sparc64::asi::PHYS_USE_EC,
    big = const kernel64::sparc64::leaf::BIG,
    tsb_mask = const kernel64::sparc64::tsb::ENTRIES - 1,
    window_flags = const kernel64::sparc64::tte::WINDOW_FLAGS,
    bias = const STACK_BIAS,
    frame = const MINIMUM_FRAME,
    page_size = const PAGE_SIZE,
    stack_slot = const STACK_SLOT,
    stack_size = const BOOT_STACK_SIZE,
    trap_frame = const super::traps::FRAME,
    kernel = const pstate::KERNEL,
    ag = const pstate::AG,
    cwp_mask = const kernel64::sparc64::tstate::CWP_MASK,
    tstate = const super::traps::TSTATE,
    tpc = const super::traps::TPC,
    tnpc = const super::traps::TNPC,
    tt = const super::traps::TT,
    tl = const super::traps::TL,
    y = const super::traps::Y,
    o = const super::traps::O,
    aius = const kernel64::sparc64::asi::AS_IF_USER_SECONDARY,
    spill_program = const kernel64::sparc64::trap::SPILL_PROGRAM,
    fill_program = const kernel64::sparc64::trap::FILL_PROGRAM,
    tstate_priv = const kernel64::sparc64::tstate::PRIV,
    buffer = const windows::SIZE,
    slots = const windows::SLOTS,
    slot = const windows::SLOT,
    slot_sp = const windows::SP,
    primary_context = const kernel64::sparc64::mmu_register::PRIMARY_CONTEXT,
    secondary_context = const kernel64::sparc64::mmu_register::SECONDARY_CONTEXT,
    wstate_kernel = const wstate::KERNEL,
    wstate_program = const wstate::PROGRAM,
);
