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
//! window to or from the stack its %sp names, biased by 2047. Only the
//! kernel's windows yet (WSTATE 0, spill_0_normal, fill_0_normal).

use core::arch::global_asm;
use core::sync::atomic::AtomicU64;

use crate::mm::STACK_SLOT;
use kernel64::memory::addr::PAGE_SIZE;
use kernel64::sparc64::{pstate, KERNEL_WINDOW, LOAD_ADDRESS, MINIMUM_FRAME, STACK_BIAS, WINDOW_PAGE};

/// The boot stack: the slot less its guard page, as on the other CPUs.
const BOOT_STACK_SIZE: u64 = STACK_SLOT - PAGE_SIZE;

/// The most locked TTEs the image may take: 8 of 4 MiB (the TLBs have 64
/// entries each).
pub const MOST_LOCKED: u64 = 8;

/// What the miss handler reads, physically: [the process's root, the
/// kernel's root, the boot identity window's end (0 once closed), the
/// last unanswered miss's tag (address | context)].
#[no_mangle]
pub static TLB_ROOTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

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
    .macro GENERIC count
    .rept \count
    ba,a,pt %xcc, trap_common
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

    .macro HALF
    GENERIC 0x24                    ! 0x000-0x023
    CLEAN_WINDOW                    ! 0x024-0x027
    GENERIC 0x64 - 0x28             ! 0x028-0x063
    MISS    {immu}, 1               ! 0x064-0x067: instruction miss
    MISS    {dmmu}, 0               ! 0x068-0x06b: data miss
    PROTECTION                      ! 0x06c-0x06f
    GENERIC 0x80 - 0x70             ! 0x070-0x07f
    SPILL                           ! 0x080-0x083: spill_0_normal
    GENERIC 0xc0 - 0x84             ! 0x084-0x0bf
    FILL                            ! 0x0c0-0x0c3: fill_0_normal
    GENERIC 0x200 - 0xc4            ! 0x0c4-0x1ff
    .endm

    .section .text.traps, "ax"
    .balign 32768
    .global trap_table
trap_table:
    HALF
    HALF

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
    ! The boot identity window: context 0, below its end.
    sllx    %g1, 51, %g7
    brnz,pn %g7, .Lprocess_tree
    add     %g5, 16, %g6
    ldxa    [%g6] {phys}, %g3               ! the identity window's end
    cmp     %g2, %g3
    blu,pn  %xcc, .Lwindow
    mov     %g2, %g6                        ! (%g7 is 0: not global)
.Lprocess_tree:
    ldxa    [%g5] {phys}, %g3               ! the process's root
    ba,pt   %xcc, .Lwalk
    mov     0, %g7
.Lkernel_tree:
    add     %g5, 8, %g6
    ldxa    [%g6] {phys}, %g3               ! the kernel's root
.Lwalk:
    brz,pn  %g3, .Lunanswered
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
    ! the leaf << 23 here.
    srlx    %g3, 23, %g3                    ! the leaf again
    sllx    %g3, 23, %g6
    srlx    %g6, 46, %g6
    sllx    %g6, 23, %g6                    ! bits 40-23
    srlx    %g2, 22, %g5
    and     %g5, 1, %g5
    sllx    %g5, 22, %g5
    or      %g6, %g5, %g6
    and     %g3, 0x3e, %g3
    or      %g3, %g6, %g3
    mov     7, %g6
    sllx    %g6, 61, %g6                    ! valid, 4 MiB
    or      %g3, %g6, %g3
    ba,pt   %xcc, .Lload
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
    ! then the general path.
sparc_unanswered:
.Lunanswered:
    SETX    TLB_ROOTS, %g3, %g5
    sethi   %hi({window}), %g3
    sub     %g5, %g3, %g5
    add     %g5, 24, %g6
    stxa    %g1, [%g6] {phys}
    ba,a,pt %xcc, trap_common

    ! ---- the general path (traps.rs says what it does) ----------------
trap_common:
    save    %sp, -({frame} + {trap_frame}), %sp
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
    wrpr    %g0, {kernel} | {ag}, %pstate   ! the alternate globals: scratch
    wrpr    %l4, 0, %tl
    wrpr    %l1, 0, %tpc
    wrpr    %l2, 0, %tnpc
    mov     %l0, %g1
    restore
    rdpr    %cwp, %g2
    andn    %g1, {cwp_mask}, %g1
    or      %g1, %g2, %g1
    wrpr    %g1, 0, %tstate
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
);
