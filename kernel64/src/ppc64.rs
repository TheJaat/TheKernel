//! PowerPC64 (K171): the numbers the kernel's PowerPC code is built on -
//! where the image goes, the machine state register (MSR) and what an
//! interrupt's vector and status bits mean, the radix MMU's entries and
//! its process table, the hypervisor's calls (hcalls) and how their
//! words are packed, the client-architecture vector the firmware is
//! given, and the decrementer's arithmetic - as plain values, tested on
//! the host like the rest of the library (arch/powerpc64 is the code
//! that uses them).
//!
//! The names are the Power ISA's (version 3.0B, Book III) and PAPR's.
//! The machine is QEMU's `pseries`, a logical partition on a POWER9
//! (`-cpu power9`): the kernel runs in supervisor state (MSR[HV] clear)
//! under a hypervisor - QEMU itself - and asks it for what a partition
//! cannot do itself: its console, its interrupt controller (XICS), its
//! page-table base.
//!
//! # The address space: radix, and why
//!
//! POWER9 has two MMUs: the hashed page table (HPT) of every POWER
//! before it, and radix tables (ISA 3.0), a tree the CPU walks as x86's
//! and AArch64's. Under a hypervisor the HPT belongs to the hypervisor:
//! every mapping is an hcall (H_ENTER, H_REMOVE), and the kernel's own
//! tree would only be a second copy to fill it from. With radix the
//! partition keeps its own trees and the CPU walks them - which is what
//! paging.rs makes (`Format::Radix`). QEMU's pseries offers radix on
//! POWER9 (TCG and KVM), once the guest asks for it through the
//! firmware's client-architecture-support call (`cas`), and the guest
//! registers a process table (H_REGISTER_PROC_TBL). So radix.
//!
//! An effective address's top two bits are its quadrant: 0 is a
//! program's, translated by the tree its process table entry names
//! (entry PIDR), 3 the kernel's (entry 0). Each tree takes 52 bits
//! below the quadrant: four levels, 13 + 9 + 9 + 9 bits over 4 KiB
//! pages (POWER9 takes only that size of tree, "RTS = 52"):
//!
//! ```text
//!   0x0000_0000_0000_0000  quadrant 0: programs, below 2^47
//!   0xC000_0000_0000_0000  quadrant 3: the direct map of all physical
//!                          memory, the image inside it at its physical
//!                          address (4 MiB, where QEMU loads it)
//!   0xC000_C000_0000_0000  the heap, then kernel stacks and devices, at
//!                          the same low 48 bits as on x86_64 (mm.rs)
//! ```
//!
//! The image is in the direct map so that it runs before translation
//! is on: in real mode the CPU ignores an address's top four bits, so
//! the image's linked addresses are its physical ones there too.

/// Quadrant 3: the direct map, and the image inside it.
pub const KERNEL_BASE: u64 = 0xC000_0000_0000_0000;

/// Where QEMU's pseries loads `-kernel`'s ELF file (hw/ppc/spapr.c,
/// KERNEL_LOAD_ADDR): 4 MiB, above SLOF. The image is linked at
/// `KERNEL_BASE + LOAD_ADDRESS` (linker-powerpc64le.ld).
pub const LOAD_ADDRESS: u64 = 0x40_0000;

/// Where interrupts go with address translation on (LPCR[AIL] = 3,
/// asked for by H_SET_MODE): 0xC000_0000_0000_4000 plus the vector's
/// offset. With translation off they go to the offset itself, physical.
pub const RELOCATED_VECTORS: u64 = KERNEL_BASE + 0x4000;

/// The vectors' block, copied to both places: 4 KiB.
pub const VECTOR_BLOCK: u64 = 0x1000;

/// The machine state register's bits.
pub mod msr {
    /// 64-bit mode.
    pub const SF: u64 = 1 << 63;
    /// Vector (VMX) instructions allowed.
    pub const VEC: u64 = 1 << 25;
    /// VSX instructions allowed.
    pub const VSX: u64 = 1 << 23;
    /// External interrupts and the decrementer's taken.
    pub const EE: u64 = 1 << 15;
    /// Problem state: a program runs.
    pub const PR: u64 = 1 << 14;
    /// Floating point allowed.
    pub const FP: u64 = 1 << 13;
    /// Machine checks taken.
    pub const ME: u64 = 1 << 12;
    /// Single-step and branch trace.
    pub const SE: u64 = 1 << 10;
    pub const BE: u64 = 1 << 9;
    /// Instruction and data translation (the MMU on).
    pub const IR: u64 = 1 << 5;
    pub const DR: u64 = 1 << 4;
    /// The interrupt can be returned from: the state was saved.
    pub const RI: u64 = 1 << 1;
    /// Little-endian.
    pub const LE: u64 = 1 << 0;

    /// The FP, VMX and VSX units together: what a program's first use
    /// of any turns on (arch/powerpc64/context.rs keeps all three).
    pub const UNITS: u64 = FP | VEC | VSX;
    /// The kernel as it runs: 64-bit, translated, little-endian,
    /// recoverable, machine checks on - and FP, VMX and VSX off, so a
    /// stray use of one in the kernel traps rather than corrupts a
    /// program's registers.
    pub const KERNEL: u64 = SF | ME | IR | DR | RI | LE;
    /// A program as it starts: the kernel's, in problem state with
    /// interrupts on.
    pub const USER: u64 = KERNEL | PR | EE;

    /// Whether the state an interrupt saved (SRR1) was a program's.
    pub const fn from_user(srr1: u64) -> bool {
        srr1 & PR != 0
    }
}

/// The interrupt vectors (their offsets) the kernel takes.
pub mod vector {
    pub const SYSTEM_RESET: u64 = 0x100;
    pub const MACHINE_CHECK: u64 = 0x200;
    pub const DATA_STORAGE: u64 = 0x300;
    pub const DATA_SEGMENT: u64 = 0x380;
    pub const INSTRUCTION_STORAGE: u64 = 0x400;
    pub const INSTRUCTION_SEGMENT: u64 = 0x480;
    pub const EXTERNAL: u64 = 0x500;
    pub const ALIGNMENT: u64 = 0x600;
    pub const PROGRAM: u64 = 0x700;
    pub const FP_UNAVAILABLE: u64 = 0x800;
    pub const DECREMENTER: u64 = 0x900;
    pub const HV_DECREMENTER: u64 = 0x980;
    pub const DOORBELL: u64 = 0xA00;
    pub const SYSTEM_CALL: u64 = 0xC00;
    pub const TRACE: u64 = 0xD00;
    pub const PERFORMANCE: u64 = 0xF00;
    pub const VMX_UNAVAILABLE: u64 = 0xF20;
    pub const VSX_UNAVAILABLE: u64 = 0xF40;
    pub const FACILITY_UNAVAILABLE: u64 = 0xF60;

    /// A vector's name, for a report.
    pub const fn name(vector: u64) -> &'static str {
        match vector {
            SYSTEM_RESET => "system reset",
            MACHINE_CHECK => "machine check",
            DATA_STORAGE => "data storage interrupt",
            DATA_SEGMENT => "data segment interrupt",
            INSTRUCTION_STORAGE => "instruction storage interrupt",
            INSTRUCTION_SEGMENT => "instruction segment interrupt",
            EXTERNAL => "external interrupt",
            ALIGNMENT => "alignment interrupt",
            PROGRAM => "program interrupt",
            FP_UNAVAILABLE => "floating point unavailable",
            DECREMENTER => "decrementer",
            HV_DECREMENTER => "hypervisor decrementer",
            DOORBELL => "doorbell",
            SYSTEM_CALL => "system call",
            TRACE => "trace",
            PERFORMANCE => "performance monitor",
            VMX_UNAVAILABLE => "vector unavailable",
            VSX_UNAVAILABLE => "VSX unavailable",
            FACILITY_UNAVAILABLE => "facility unavailable",
            _ => "unknown interrupt",
        }
    }

    /// Whether the vector is an address the MMU did not translate for
    /// the access (a storage or segment interrupt): the page-fault path.
    pub const fn is_page_fault(vector: u64) -> bool {
        matches!(vector, DATA_STORAGE | DATA_SEGMENT | INSTRUCTION_STORAGE | INSTRUCTION_SEGMENT)
    }

    /// Whether the vector is a program's first use of FP, VMX or VSX.
    pub const fn is_unit_unavailable(vector: u64) -> bool {
        matches!(vector, FP_UNAVAILABLE | VMX_UNAVAILABLE | VSX_UNAVAILABLE)
    }

    /// The signal a program gets for an interrupt it caused (`srr1` the
    /// program interrupt's reasons).
    pub const fn signal(vector: u64, srr1: u64) -> u64 {
        match vector {
            DATA_STORAGE | DATA_SEGMENT | INSTRUCTION_STORAGE | INSTRUCTION_SEGMENT => abi::signal::SIGSEGV,
            ALIGNMENT => abi::signal::SIGBUS,
            TRACE => abi::signal::SIGTRAP,
            PROGRAM => super::program::signal(srr1),
            _ => abi::signal::SIGILL,
        }
    }
}

/// A program interrupt's reasons, in SRR1 (bits 43-46).
pub mod program {
    /// An enabled floating-point exception.
    pub const FP_ENABLED: u64 = 1 << 20;
    /// An illegal instruction.
    pub const ILLEGAL: u64 = 1 << 19;
    /// A privileged instruction in problem state.
    pub const PRIVILEGED: u64 = 1 << 18;
    /// A trap instruction (`tw`, `td`) whose condition held: the
    /// breakpoint (`tw 31,0,0`, and Rust's `core::intrinsics::abort`).
    pub const TRAP: u64 = 1 << 17;

    pub const fn signal(srr1: u64) -> u64 {
        if srr1 & TRAP != 0 {
            abi::signal::SIGTRAP
        } else if srr1 & FP_ENABLED != 0 {
            abi::signal::SIGFPE
        } else {
            abi::signal::SIGILL
        }
    }

    pub const fn name(srr1: u64) -> &'static str {
        if srr1 & TRAP != 0 {
            "trap"
        } else if srr1 & PRIVILEGED != 0 {
            "privileged instruction"
        } else if srr1 & ILLEGAL != 0 {
            "illegal instruction"
        } else if srr1 & FP_ENABLED != 0 {
            "floating-point exception"
        } else {
            "program interrupt"
        }
    }
}

/// A data storage interrupt's reasons (DSISR).
pub mod dsisr {
    /// No translation: an entry on the walk was not valid.
    pub const NOT_FOUND: u64 = 0x4000_0000;
    /// The access was not allowed: a read-only page written, a
    /// privileged page touched by a program.
    pub const PROTECTION: u64 = 0x0800_0000;
    /// The access was a store.
    pub const STORE: u64 = 0x0200_0000;
    /// The entry's R or C bit was clear and the CPU would not set it
    /// (radix: the kernel sets both in every leaf, so never).
    pub const REFERENCE_CHANGE: u64 = 0x0020_0000;

    pub const fn is_write(dsisr: u64) -> bool {
        dsisr & STORE != 0
    }
}

/// A radix tree's entries, as numbers in the CPU's order (the tables
/// hold them big-endian: paging.rs's `Format::Radix` swaps).
pub mod leaf {
    /// Valid, at every level.
    pub const VALID: u64 = 1 << 63;
    /// A leaf: a page (at the last level) or a big page (above it).
    pub const LEAF: u64 = 1 << 62;
    /// The real page number: the physical address.
    pub const ADDRESS_MASK: u64 = 0x00FF_FFFF_FFFF_F000;
    /// Software's bits, which the CPU ignores (Linux's SW1 and SW2):
    /// the frame belongs to the address space; a global (kernel) page.
    pub const OWNED: u64 = 1 << 11;
    pub const GLOBAL: u64 = 1 << 10;
    /// Referenced and changed: the kernel sets both in every leaf (C in
    /// a writable one), so the CPU never has to - POWER9 may take a
    /// storage interrupt rather than set them itself.
    pub const REFERENCED: u64 = 1 << 8;
    pub const CHANGED: u64 = 1 << 7;
    /// The kind of memory (ATT): 0 ordinary memory; non-idempotent I/O
    /// (cache-inhibited and guarded: a device); tolerant I/O
    /// (cache-inhibited, not guarded: a framebuffer).
    pub const KIND_MASK: u64 = 3 << 4;
    pub const KIND_DEVICE: u64 = 2 << 4;
    pub const KIND_TOLERANT: u64 = 3 << 4;
    /// Who may do what (EAA): privileged (the kernel only), read,
    /// read and write, execute.
    pub const PRIVILEGED: u64 = 1 << 3;
    pub const READ: u64 = 1 << 2;
    pub const READ_WRITE: u64 = 1 << 1;
    pub const EXECUTE: u64 = 1 << 0;

    /// A directory entry's next table (NLB) and its size (NLS, log2 of
    /// its entries).
    pub const NEXT_MASK: u64 = 0x0FFF_FFFF_FFFF_FF00;
    pub const NEXT_SIZE_MASK: u64 = 0x1F;

    /// A directory entry pointing at the table at `next`, of 2^`bits`
    /// entries.
    pub const fn directory(next: u64, bits: u32) -> u64 {
        VALID | (next & NEXT_MASK) | bits as u64
    }
}

/// The tree's shape: 52 bits of address, a root of 2^13 entries (64 KiB),
/// three levels of 2^9 below it over 4 KiB pages.
pub const TREE_BITS: u32 = 52;
pub const ROOT_BITS: u32 = 13;
pub const LEVEL_BITS: u32 = 9;

/// A process table entry's first word for a tree whose root is at
/// `root` (aligned to its 2^`root_bits` * 8 bytes): RTS, the tree's
/// size less 31, split in two fields (bits 1-2 and 56-58 in the ISA's
/// numbering), the root (RPDB) and its size (RPDS, log2 of its entries).
pub const fn process_entry(root: u64, root_bits: u32) -> u64 {
    let rts = (TREE_BITS - 31) as u64;
    (rts >> 3) << 61 | (rts & 7) << 5 | (root & 0x0FFF_FFFF_FFFF_FF00) | root_bits as u64
}

/// Where the walk for `address` reads at `level` (4 the root, 1 the
/// last), as the CPU indexes: the bits below the quadrant.
pub const fn index(address: u64, level: u32) -> u64 {
    let shift = 12 + LEVEL_BITS * (level - 1);
    let bits = if level == 4 { ROOT_BITS } else { LEVEL_BITS };
    (address >> shift) & ((1 << bits) - 1)
}

/// Whether `address` is one a tree translates: below 2^52 inside its
/// quadrant (bits 52-61 clear), in quadrant 0 or 3. Any other address
/// is a segment interrupt.
pub const fn translatable(address: u64) -> bool {
    let quadrant = address >> 62;
    (quadrant == 0 || quadrant == 3) && (address << 2) >> (TREE_BITS + 2) == 0
}

/// The hypervisor's calls (PAPR), by number, and what they answer.
pub mod hcall {
    pub const SUCCESS: i64 = 0;
    pub const BUSY: i64 = 1;
    /// An argument the call does not take (H_PARAMETER).
    pub const PARAMETER: i64 = -4;
    pub const GET_TERM_CHAR: u64 = 0x54;
    pub const PUT_TERM_CHAR: u64 = 0x58;
    pub const EOI: u64 = 0x64;
    pub const CPPR: u64 = 0x68;
    pub const IPI: u64 = 0x6C;
    pub const XIRR: u64 = 0x74;
    /// Waits for an interrupt, with MSR[EE] set: the idle loop's.
    pub const CEDE: u64 = 0xE0;
    pub const SET_MODE: u64 = 0x31C;
    /// A TCE table's entry (k171-2): H_PUT_TCE writes one, H_STUFF_TCE
    /// the same value into a run, H_GET_TCE reads one back.
    pub const PUT_TCE: u64 = 0x20;
    pub const GET_TCE: u64 = 0x1C;
    pub const STUFF_TCE: u64 = 0x138;
    /// A virtual I/O device's interrupt on or off (its mode: 1 on):
    /// the vty's, for the console's input (k171-2).
    pub const VIO_SIGNAL: u64 = 0x104;
    pub const VIO_SIGNAL_ON: u64 = 1;
    pub const REGISTER_PROC_TBL: u64 = 0x37C;

    /// H_SET_MODE's resources: where interrupts go with translation on
    /// (LPCR[AIL]), and their byte order (LPCR[ILE]).
    pub const MODE_ADDRESS_TRANSLATION: u64 = 3;
    pub const MODE_LITTLE_ENDIAN: u64 = 4;
    /// AIL 3: interrupts at 0xC000_0000_0000_4000 + the vector.
    pub const AIL_3: u64 = 3;

    /// H_REGISTER_PROC_TBL's flags: register (not keep) a new table, of
    /// radix trees, with the guest's tlbie allowed (GTSE).
    pub const TABLE_MODIFY: u64 = 0x10;
    pub const TABLE_REGISTER: u64 = 0x08;
    pub const TABLE_RADIX: u64 = 0x04;
    pub const TABLE_GTSE: u64 = 0x01;
    pub const TABLE_FLAGS: u64 = TABLE_MODIFY | TABLE_REGISTER | TABLE_RADIX | TABLE_GTSE;

    /// XICS: the interrupt source a CPU's IPI arrives from, and the
    /// least favoured priority (every priority let in).
    pub const XICS_IPI: u32 = 2;
    pub const XICS_ALL: u64 = 0xFF;
    /// H_IPI's MFRR for "send": the most favoured priority (0xFF clears).
    pub const XICS_SEND: u64 = 0;
}

/// Up to 16 bytes for H_PUT_TERM_CHAR: two registers, the first byte in
/// the first one's most significant.
pub fn term_words(bytes: &[u8]) -> (u64, u64) {
    let mut packed = [0u8; 16];
    let length = bytes.len().min(16);
    packed[..length].copy_from_slice(&bytes[..length]);
    let (first, second) = packed.split_at(8);
    (u64::from_be_bytes(first.try_into().unwrap_or([0; 8])), u64::from_be_bytes(second.try_into().unwrap_or([0; 8])))
}

/// What H_GET_TERM_CHAR answered (`length` bytes, at most 16, in two
/// registers as `term_words` packs them).
pub fn term_bytes(length: u64, first: u64, second: u64) -> ([u8; 16], usize) {
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&first.to_be_bytes());
    bytes[8..].copy_from_slice(&second.to_be_bytes());
    (bytes, length.min(16) as usize)
}

/// `tlbiel` (ISA 3.0's, radix): its encoding with RB and RS in the
/// registers named, RIC (what: 0 the TLB, 1 the walk cache, 2 both and
/// more), PRS (process-scoped) and R (radix).
pub const fn tlbiel(rb: u32, rs: u32, ric: u32, prs: u32, r: u32) -> u32 {
    0x7C00_0224 | rs << 21 | (ric & 3) << 18 | (prs & 1) << 17 | (r & 1) << 16 | rb << 11
}

/// `tlbie`, the same fields: the invalidation every CPU of the partition
/// sees (the guest may use it once `cas` asked for GTSE).
pub const fn tlbie(rb: u32, rs: u32, ric: u32, prs: u32, r: u32) -> u32 {
    0x7C00_0264 | rs << 21 | (ric & 3) << 18 | (prs & 1) << 17 | (r & 1) << 16 | rb << 11
}

/// `tlbiel`'s (and `tlbie`'s) RB and RS for "everything of process
/// `pid`" (IS = 1).
pub const fn tlbiel_pid(pid: u64) -> (u64, u64) {
    (1 << 10, pid << 32)
}

/// The client-architecture vector the kernel gives the firmware
/// (`ibm,client-architecture-support`, PAPR B.6.2.3; Linux's
/// `ibm_architecture_vec`): which processors it runs on - ISA 3.00's
/// logical PVR - and five option vectors, of which only two say
/// anything: vector 1's "ISA 3.00", vector 5's "radix MMU" (byte 24)
/// and "the guest's tlbie" (GTSE, byte 26). No XIVE asked for, so the
/// interrupt controller stays XICS, driven by hcalls. Every number in
/// it big-endian, as the firmware reads it.
pub const fn architecture_vector() -> [u8; CAS_VECTOR_SIZE] {
    let mut v = [0u8; CAS_VECTOR_SIZE];
    // (mask, value): ISA 3.00's processors, then the list's end - an
    // entry whose value has bits outside its mask.
    let pvrs: [u32; 4] = [0xFFFF_FFFF, 0x0F00_0005, 0xFFFF_FFFE, 0x0F00_0001];
    let mut i = 0;
    while i < 4 {
        let bytes = pvrs[i].to_be_bytes();
        let mut b = 0;
        while b < 4 {
            v[i * 4 + b] = bytes[b];
            b += 1;
        }
        i += 1;
    }
    let mut at = 16;
    v[at] = 5 - 1; // option vectors 1 to 5
    at += 1;
    // Vector 1, 3 bytes: byte 3's first bit, ISA 3.00.
    v[at] = 3 - 1;
    v[at + 3] = 0x80;
    at += 4;
    // Vectors 2 to 4, one byte each, nothing said.
    v[at] = 0;
    v[at + 2] = 0;
    v[at + 4] = 0;
    at += 6;
    // Vector 5, 26 bytes.
    v[at] = 26 - 1;
    v[at + 24] = 0x40; // byte 24: radix
    v[at + 26] = 0x40; // byte 26: GTSE
    v
}

pub const CAS_VECTOR_SIZE: usize = 16 + 1 + 4 + 6 + 27;

/// The decrementer's value for an interrupt `ticks` of the timebase
/// from now: it counts down and interrupts when its top bit becomes
/// set, so at most 2^31 - 1 (4.19 s at 512 MHz), and at least 1.
pub const fn decrementer_for(ticks: u64) -> u32 {
    if ticks == 0 {
        1
    } else if ticks > 0x7FFF_FFFF {
        0x7FFF_FFFF
    } else {
        ticks as u32
    }
}

/// A device tree's 32-bit cell, big-endian, at `bytes`' start.
pub fn cell(bytes: &[u8]) -> Option<u32> {
    Some(u32::from_be_bytes(bytes.get(..4)?.try_into().ok()?))
}

/// A `reg` of two-cell addresses and sizes (the pseries root's
/// #address-cells and #size-cells): its first range.
pub fn first_range(bytes: &[u8]) -> Option<(u64, u64)> {
    let word = |at: usize| Some(u64::from_be_bytes(bytes.get(at..at + 8)?.try_into().ok()?));
    Some((word(0)?, word(8)?))
}

/// An RTAS call's argument block (PAPR 7.2.8): the token, the number of
/// inputs and outputs, the inputs, room for the outputs - 32-bit cells,
/// big-endian. `power-off` takes two (the power-on mask, none here) and
/// gives one.
pub fn rtas_power_off(token: u32) -> [u32; 6] {
    [token.to_be(), 2u32.to_be(), 1u32.to_be(), 0, 0, 0]
}

/// The most cells an RTAS block here holds: the token, the counts, and
/// up to 13 inputs and outputs together.
pub const RTAS_CELLS: usize = 16;

/// Any RTAS call's argument block (PAPR 7.2.8), as `rtas_power_off`'s:
/// the token, how many inputs and outputs, the inputs, room for the
/// outputs, all big-endian. None if it would not fit.
pub fn rtas_block(token: u32, inputs: &[u32], outputs: usize) -> Option<[u32; RTAS_CELLS]> {
    if 3 + inputs.len() + outputs > RTAS_CELLS {
        return None;
    }
    let mut block = [0u32; RTAS_CELLS];
    block[0] = token.to_be();
    block[1] = (inputs.len() as u32).to_be();
    block[2] = (outputs as u32).to_be();
    for (slot, &input) in block[3..].iter_mut().zip(inputs) {
        *slot = input.to_be();
    }
    Some(block)
}

/// The outputs RTAS wrote into a block made by `rtas_block` with
/// `inputs` inputs: the first is the call's status.
pub fn rtas_outputs(block: &[u32; RTAS_CELLS], inputs: usize, outputs: &mut [u32]) {
    for (output, &cell) in outputs.iter_mut().zip(&block[(3 + inputs).min(RTAS_CELLS)..]) {
        *output = u32::from_be(cell);
    }
}

/// RTAS's answers (PAPR 7.2.8): 0 done, -1 a hardware error, -2 busy
/// (call again), 990x "wait 10^x ms, then call again", -3 bad arguments.
pub mod rtas {
    pub const DONE: i32 = 0;
    pub const BUSY: i32 = -2;

    /// Whether a status asks for the same call again.
    pub const fn again(status: i32) -> bool {
        status == BUSY || (status >= 9900 && status <= 9905)
    }
}

/// The partition's DMA through the host bridge's TCE table (k171-2).
///
/// On pseries a PCI device never reaches memory by its physical address:
/// its PHB translates every DMA address through a table of translation
/// control entries (TCEs), one per 4 KiB page of the PHB's DMA window,
/// which the hypervisor keeps and the partition fills by hcalls
/// (H_PUT_TCE, H_STUFF_TCE). An entry names a page and whether the
/// device may read it, write it, or both; an empty entry (0) refuses
/// both. The table is the PHB's: every function behind it shares it -
/// one partitionable endpoint (PE) per PHB, as QEMU's spapr makes it.
///
/// The kernel maps a page one to one (its DMA address is its physical
/// address), as iommu.rs does on every other machine, so a driver is told
/// the physical address whatever the bus: a page beyond the window's end
/// cannot be given to a device this way.
pub mod tce {
    /// A TCE's page: 4 KiB in the default (32-bit) window.
    pub const PAGE: u64 = 4096;
    /// The device may read the page (DMA from memory)...
    pub const READ: u64 = 1;
    /// ...and write it (DMA to memory).
    pub const WRITE: u64 = 2;

    /// The entry for `physical`'s page: its address and what the device
    /// may do there - or 0, the empty entry, if it may do nothing.
    pub const fn entry(physical: u64, read: bool, write: bool) -> u64 {
        if !read && !write {
            return 0;
        }
        (physical & !(PAGE - 1)) | if read { READ } else { 0 } | if write { WRITE } else { 0 }
    }

    /// A PHB's DMA window, from its `ibm,dma-window` property: the
    /// table's logical I/O bus number (LIOBN), and the DMA addresses the
    /// window covers.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Window {
        pub liobn: u32,
        pub base: u64,
        pub size: u64,
    }

    impl Window {
        /// The property: the LIOBN (one cell), the window's start
        /// (`address_cells`, `ibm,#dma-address-cells`) and its size
        /// (`size_cells`). None if it is not that long, or the numbers
        /// do not fit 64 bits, or the window is empty.
        pub fn parse(bytes: &[u8], address_cells: usize, size_cells: usize) -> Option<Window> {
            if address_cells == 0 || address_cells > 2 || size_cells == 0 || size_cells > 2 || bytes.len() != 4 * (1 + address_cells + size_cells) {
                return None;
            }
            // No allocation: this runs before the kernel has a heap
            // (firmware.rs, while the firmware is still asked).
            let number = |from: &[u8]| from.chunks_exact(4).fold(0u64, |value, c| value << 32 | u64::from(u32::from_be_bytes([c[0], c[1], c[2], c[3]])));
            let liobn = number(&bytes[..4]) as u32;
            let base = number(&bytes[4..4 + 4 * address_cells]);
            let size = number(&bytes[4 + 4 * address_cells..]);
            (size != 0 && base.checked_add(size).is_some()).then_some(Window { liobn, base, size })
        }

        /// Whether `pages` pages from `physical` lie inside the window
        /// one to one (as DMA addresses equal to their physical ones).
        pub fn holds(&self, physical: u64, pages: u64) -> bool {
            let Some(length) = pages.checked_mul(PAGE) else { return false };
            let Some(end) = physical.checked_add(length) else { return false };
            physical % PAGE == 0 && pages > 0 && physical >= self.base && end <= self.base + self.size
        }

        /// How many entries the table has.
        pub const fn entries(&self) -> u64 {
            self.size / PAGE
        }
    }
}

/// The spapr PCI host bridge (PHB, k171-2): its configuration space is
/// reached through RTAS (`ibm,read-pci-config`, `ibm,write-pci-config`),
/// not memory, and its windows are its `ranges` property's.
pub mod phb {
    /// The configuration address RTAS takes (PAPR 7.3.4): the register's
    /// low byte, the bus, the device and function, and the extended
    /// register number (PCI Express's offsets above 255) in bits 28-31.
    pub const fn config_address(bus: u8, device: u8, function: u8, offset: u16) -> u32 {
        ((offset as u32 & 0xF00) << 20) | (bus as u32) << 16 | ((device as u32 & 0x1F) << 3 | function as u32 & 7) << 8 | (offset as u32 & 0xFF)
    }

    /// What a window of the bridge holds: the space code of its PCI
    /// address's first cell (bits 24-25).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Space {
        Configuration,
        Io,
        Memory32,
        Memory64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Range {
        pub space: Space,
        pub prefetchable: bool,
        /// Where it starts on the bus, and in the CPU's (the root's)
        /// addresses, and how big.
        pub pci: u64,
        pub cpu: u64,
        pub size: u64,
    }

    /// The bridge's `ranges`: entries of the PCI address (three cells),
    /// the parent's address (`parent_cells`, two on pseries) and the
    /// size (two cells). Up to `N` of them; an entry that does not parse
    /// ends the list.
    pub fn ranges<const N: usize>(bytes: &[u8], parent_cells: usize) -> ([Option<Range>; N], usize) {
        let mut found = [None; N];
        let mut count = 0;
        if parent_cells == 0 || parent_cells > 2 {
            return (found, 0);
        }
        let entry = 4 * (3 + parent_cells + 2);
        for chunk in bytes.chunks_exact(entry) {
            if count == N {
                break;
            }
            let cell = |at: usize| u64::from(u32::from_be_bytes([chunk[4 * at], chunk[4 * at + 1], chunk[4 * at + 2], chunk[4 * at + 3]]));
            let high = cell(0);
            let space = match (high >> 24) & 3 {
                0 => Space::Configuration,
                1 => Space::Io,
                2 => Space::Memory32,
                _ => Space::Memory64,
            };
            let pci = cell(1) << 32 | cell(2);
            let cpu = (0..parent_cells).fold(0u64, |value, n| value << 32 | cell(3 + n));
            let size = cell(3 + parent_cells) << 32 | cell(4 + parent_cells);
            found[count] = Some(Range { space, prefetchable: high & 0x4000_0000 != 0, pci, cpu, size });
            count += 1;
        }
        (found, count)
    }
}

/// ELFv2's stack at a function's entry (K171, k171-2): what the kernel
/// keeps to when it starts a program (`_start`) and a signal's handler.
pub mod elfv2 {
    /// Below a function's stack pointer, 288 bytes are its own (the red
    /// zone, which a leaf function uses with no frame): a signal's
    /// context goes below them.
    pub const RED_ZONE: u64 = 288;
    /// A caller's frame header, back chain, CR save, LR save and the
    /// TOC's save word: the callee may store into it, so the kernel
    /// leaves one free at the stack pointer it gives - ENTRY_STACK_GAP.
    pub const FRAME_HEADER: u64 = 32;

    /// Where a signal's context and info go: below the red zone of the
    /// stack the program was on (or the top of its signal stack), 16
    /// aligned; None if the stack has no room.
    pub const fn signal_frame(top: u64, bytes: u64) -> Option<u64> {
        match top.checked_sub(RED_ZONE + bytes) {
            Some(at) => Some(at & !15),
            None => None,
        }
    }

    /// A signal handler's registers: (r1, r12) - its stack pointer a
    /// frame header below the context, and r12 the entry, which the
    /// global entry makes its TOC from.
    pub const fn handler(entry: u64, context: u64) -> (u64, u64) {
        (context - FRAME_HEADER, entry)
    }
}

/// A PCI function's messages on pseries (k171-3): the partition does
/// not write an MSI or MSI-X message itself. It asks RTAS's
/// `ibm,change-msi` for a number of them (PAPR 7.3.10.5), and the
/// hypervisor gives each an interrupt source of its own (XICS) and
/// writes the message into the function - its MSI capability or its
/// MSI-X table. `ibm,query-interrupt-source-number` then names the
/// source of message n, which `ibm,set-xive` routes to a CPU and
/// `ibm,int-on` turns on, as the vty's.
pub mod msi {
    /// `ibm,change-msi`'s functions: MSI-X (not MSI, which a function
    /// with both would get from the plain "change"), and none (remove).
    pub const FUNCTION_MSIX: u32 = 4;
    pub const FUNCTION_REMOVE: u32 = 2;
    /// The most messages asked for one function.
    pub const MOST: u16 = 16;

    /// `ibm,change-msi`'s six inputs: the function's configuration
    /// address, the bridge's BUID (high, low), what to do, how many, and
    /// the sequence number (0: the first call).
    pub fn change_inputs(config: u32, buid: u64, function: u32, wanted: u16) -> [u32; 6] {
        [config, (buid >> 32) as u32, buid as u32, function, u32::from(wanted), 0]
    }

    /// `ibm,query-interrupt-source-number`'s four inputs, for message n.
    pub fn query_inputs(config: u32, buid: u64, n: u16) -> [u32; 4] {
        [config, (buid >> 32) as u32, buid as u32, u32::from(n)]
    }

    /// What `ibm,change-msi` answered (its outputs: status, how many,
    /// the sequence number) to a request for `wanted`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Granted {
        /// All of them.
        All(u16),
        /// Fewer, and none given yet: ask again for this many (QEMU
        /// answers a request past the function's table so, and allocates
        /// nothing).
        AskFor(u16),
        /// Refused, or none.
        Nothing,
    }

    pub fn granted(outputs: &[u32], wanted: u16) -> Granted {
        match outputs {
            [0, given, ..] if *given == u32::from(wanted) && wanted > 0 => Granted::All(wanted),
            [0, given, ..] if *given > 0 && *given < u32::from(wanted) => Granted::AskFor(*given as u16),
            _ => Granted::Nothing,
        }
    }

    /// How many to ask for, of a function with `entries` in its table.
    pub fn wanted(entries: u16) -> u16 {
        entries.min(MOST)
    }

    /// The CPU MSI-X entry `index` is routed to, of `running`: the one
    /// after the boot CPU first (k171-3's review), so that with two CPUs
    /// a disk's one message is taken by a started CPU, and the boots
    /// with two check that path.
    pub fn entry_cpu(index: u16, running: usize) -> usize {
        (usize::from(index) + 1) % running.max(1)
    }
}

/// The other CPUs (k171-3): starting one through RTAS, and the PID its
/// programs run under.
///
/// A CPU of the partition the firmware did not start waits stopped
/// until RTAS's `start-cpu` (PAPR 7.3.10.2), which takes three cells:
/// the CPU's id (its node's `reg`), the real address it begins at, and
/// what it finds in r3. It begins in real mode, big-endian, 64-bit
/// (QEMU's rtas_start_cpu: MSR = SF | ME), with the partition's LPCR -
/// the radix tree and the process table already the partition's, the
/// interrupts' byte order and AIL as H_SET_MODE left them.
///
/// Every CPU has its own PID for quadrant 0: entry 1 + n of the process
/// table is CPU n's, rewritten when that CPU switches address space.
/// One shared PID would need one shared entry, which two CPUs running
/// two programs cannot both own.
pub mod smp {
    use core::ops::Range;

    /// The most CPUs with a PID: the process table's 256 entries less the
    /// kernel's (entry 0).
    pub const MOST: usize = 255;

    /// The PID - process table entry - CPU `cpu`'s programs run under.
    pub const fn user_pid(cpu: usize) -> u64 {
        1 + cpu as u64
    }

    /// The PIDs of CPUs 0 to `running - 1`: those a changed mapping of a
    /// program's must be forgotten under (each CPU's own: a program's
    /// threads on several CPUs are known to each under its PID).
    pub const fn user_pids(running: usize) -> Range<u64> {
        let running = if running == 0 { 1 } else if running > MOST { MOST } else { running };
        user_pid(0)..user_pid(running)
    }

    /// query-cpu-stopped-state's answers: the CPU's state.
    pub mod state {
        pub const STOPPED: u32 = 0;
        pub const STOPPING: u32 = 1;
        pub const RUNNING: u32 = 2;
    }

    /// `start-cpu`'s three inputs: the CPU's id, where it begins - a real
    /// address, word-aligned, which a cell holds - and its r3. None if
    /// the address or r3 does not fit a cell, or is not an instruction's.
    pub fn start_inputs(id: u32, entry: u64, r3: u64) -> Option<[u32; 3]> {
        if entry == 0 || entry % 4 != 0 || entry > u64::from(u32::MAX) || r3 > u64::from(u32::MAX) {
            return None;
        }
        Some([id, entry as u32, r3 as u32])
    }

    /// The CPUs to start, by the firmware's order of them (`ids`, each
    /// a `reg`): every one but the boot CPU, at most `most` of them, each
    /// with the kernel's number it will have (1, 2, ...) and its index in
    /// `ids`. An id seen twice is started once.
    pub fn to_start(ids: &[u32], boot: u32, most: usize) -> impl Iterator<Item = (usize, usize, u32)> + '_ {
        ids.iter()
            .enumerate()
            .filter(move |&(at, &id)| id != boot && !ids[..at].contains(&id))
            .take(most.min(MOST - 1))
            .enumerate()
            .map(|(n, (at, &id))| (n + 1, at, id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elfv2_stacks_at_entry() {
        use elfv2::*;
        // The red zone of the interrupted function is left as it was,
        // and the context is 16-aligned.
        let sp = 0x7fff_f000 - 8;
        // (sp - 288 - 1008 is 8 from a multiple of 16: it is aligned down.)
        let at = signal_frame(sp, 1008).unwrap();
        assert_eq!(at % 16, 0);
        assert_eq!(at, sp - RED_ZONE - 1008 - 8);
        assert!(at + 1008 <= sp - RED_ZONE);
        assert_eq!(signal_frame(0x7fff_f000, 0x100), Some(0x7fff_f000 - 288 - 0x100));
        assert_eq!(signal_frame(100, 1000), None);
        assert_eq!(signal_frame(RED_ZONE + 16, 16), Some(0));
        // The handler's frame header is below the context, not in it;
        // its stack pointer stays 16-aligned; r12 is the entry.
        let (r1, r12) = handler(0x1234_5678, at);
        assert_eq!(r12, 0x1234_5678);
        assert_eq!(r1 + FRAME_HEADER, at);
        assert_eq!(r1 % 16, 0);
        assert_eq!(FRAME_HEADER % 16, 0);
    }

    #[test]
    fn msi_through_rtas() {
        use msi::*;
        // QEMU's spapr PHB 0 (BUID 0x800000020000000), 00:01.0.
        let config = phb::config_address(0, 1, 0, 0);
        assert_eq!(change_inputs(config, 0x0800_0000_2000_0000, FUNCTION_MSIX, 3), [0x800, 0x0800_0000, 0x2000_0000, 4, 3, 0]);
        assert_eq!(query_inputs(config, 0x0800_0000_2000_0000, 2), [0x800, 0x0800_0000, 0x2000_0000, 2]);
        assert_eq!(granted(&[0, 3, 1], 3), Granted::All(3));
        assert_eq!(granted(&[0, 2, 1], 3), Granted::AskFor(2), "fewer than asked: none given yet");
        assert_eq!(granted(&[0, 0, 1], 3), Granted::Nothing);
        assert_eq!(granted(&[0, 4, 1], 3), Granted::Nothing, "more than asked is no answer");
        assert_eq!(granted(&[(-3i32) as u32, 3, 1], 3), Granted::Nothing, "a refusal");
        assert_eq!(granted(&[0, 0], 0), Granted::Nothing);
        assert_eq!(granted(&[0], 1), Granted::Nothing, "too short");
        // k171-3's review: entry 0 to a started CPU when there is one.
        assert_eq!((entry_cpu(0, 1), entry_cpu(5, 1)), (0, 0), "one CPU takes them all");
        assert_eq!((entry_cpu(0, 2), entry_cpu(1, 2), entry_cpu(2, 2)), (1, 0, 1));
        assert_eq!((entry_cpu(0, 4), entry_cpu(3, 4)), (1, 0));
        assert_eq!(entry_cpu(0, 0), 0, "no CPU count: the boot CPU");
        assert_eq!(wanted(3), 3);
        assert_eq!(wanted(2048), MOST);
    }

    #[test]
    fn other_cpus_and_their_pids() {
        use smp::*;
        // Each CPU its own entry; the kernel's (0) never a program's.
        assert_eq!(user_pid(0), 1);
        assert_eq!(user_pid(3), 4);
        assert_eq!(user_pids(1), 1..2);
        assert_eq!(user_pids(4), 1..5);
        assert_eq!(user_pids(0), 1..2, "the boot CPU always runs");
        assert_eq!(user_pids(1000), 1..256, "no PID past the table");
        assert!(user_pid(MOST - 1) < 256);
        // start-cpu's cells.
        assert_eq!(start_inputs(2, 0x40_1000, 2), Some([2, 0x40_1000, 2]));
        assert_eq!(start_inputs(1, 0x40_1002, 1), None, "not an instruction's address");
        assert_eq!(start_inputs(1, 0, 1), None);
        assert_eq!(start_inputs(1, 1 << 32, 1), None, "past a cell");
        assert_eq!(start_inputs(1, 0x40_0000, 1 << 32), None);
        // Which to start: all but the boot CPU, numbered from 1, in order.
        let ids = [0, 1, 2, 3];
        let started: alloc::vec::Vec<_> = to_start(&ids, 0, 16).collect();
        assert_eq!(started, [(1, 1, 1), (2, 2, 2), (3, 3, 3)]);
        // The boot CPU not first; an id twice; a cap.
        let ids = [8, 0, 16, 8, 24];
        let started: alloc::vec::Vec<_> = to_start(&ids, 16, 16).collect();
        assert_eq!(started, [(1, 0, 8), (2, 1, 0), (3, 4, 24)]);
        assert_eq!(to_start(&ids, 16, 2).count(), 2);
        assert_eq!(to_start(&ids, 16, 0).count(), 0);
        assert_eq!(to_start(&[5], 5, 16).count(), 0, "only the boot CPU");
        assert_eq!(state::RUNNING, 2);
    }

    #[test]
    fn the_layout_is_quadrant_three() {
        assert_eq!(KERNEL_BASE >> 62, 3);
        assert!(translatable(KERNEL_BASE + LOAD_ADDRESS));
        assert!(translatable(0xC000_C000_0000_0000) && translatable(0xC000_E000_3FFF_F000));
        assert!(translatable(0x0000_7FFF_FFFF_F000), "the user stack's top");
        // x86's addresses are no addresses here: bits 52-61 set.
        assert!(!translatable(0xFFFF_FFFF_8010_0000));
        assert!(!translatable(0x4000_0000_0000_0000), "quadrant 1 is the hypervisor's");
        assert!(!translatable(0x0010_0000_0000_0000), "2^52 is past the tree");
        assert_eq!(RELOCATED_VECTORS, 0xC000_0000_0000_4000);
    }

    #[test]
    fn the_msr_values() {
        assert_eq!(msr::KERNEL, 0x8000_0000_0000_1033);
        assert_eq!(msr::USER & msr::PR, msr::PR);
        assert!(msr::from_user(msr::USER) && !msr::from_user(msr::KERNEL));
        assert_eq!(msr::KERNEL & (msr::EE | msr::UNITS), 0, "the kernel starts with interrupts and the FP units off");
        assert_eq!(msr::UNITS, 0x0280_2000);
    }

    #[test]
    fn vectors_are_named_and_signalled() {
        for fault in [vector::DATA_STORAGE, vector::DATA_SEGMENT, vector::INSTRUCTION_STORAGE, vector::INSTRUCTION_SEGMENT] {
            assert!(vector::is_page_fault(fault), "{fault:#x}");
        }
        assert!(!vector::is_page_fault(vector::PROGRAM) && !vector::is_page_fault(vector::ALIGNMENT));
        assert_eq!(vector::signal(vector::DATA_STORAGE, 0), abi::signal::SIGSEGV);
        assert_eq!(vector::signal(vector::ALIGNMENT, 0), abi::signal::SIGBUS);
        assert_eq!(vector::signal(vector::PROGRAM, program::TRAP), abi::signal::SIGTRAP);
        assert_eq!(vector::signal(vector::PROGRAM, program::PRIVILEGED), abi::signal::SIGILL);
        assert_eq!(vector::signal(vector::PROGRAM, program::FP_ENABLED), abi::signal::SIGFPE);
        assert_eq!(vector::signal(vector::FACILITY_UNAVAILABLE, 0), abi::signal::SIGILL);
        assert_eq!(program::name(program::PRIVILEGED | 0x8000_0000_0000_d033), "privileged instruction");
        assert_eq!(vector::name(vector::SYSTEM_CALL), "system call");
        assert!(vector::is_unit_unavailable(vector::VSX_UNAVAILABLE) && !vector::is_unit_unavailable(vector::DECREMENTER));
        assert!(dsisr::is_write(dsisr::STORE | dsisr::PROTECTION) && !dsisr::is_write(dsisr::NOT_FOUND));
    }

    #[test]
    fn entries_as_linux_writes_them() {
        // Linux's radix PTE bits (book3s/64/radix.h, pgtable.h).
        assert_eq!(leaf::VALID, 0x8000_0000_0000_0000);
        assert_eq!(leaf::LEAF, 0x4000_0000_0000_0000);
        assert_eq!(leaf::REFERENCED | leaf::CHANGED, 0x180);
        assert_eq!(leaf::KIND_DEVICE, 0x20);
        assert_eq!(leaf::PRIVILEGED | leaf::READ | leaf::READ_WRITE | leaf::EXECUTE, 0xF);
        // A PMD pointing at a page table of 512: NLS 9.
        assert_eq!(leaf::directory(0x1234_5000, 9), 0x8000_0000_1234_5009);
        // Linux's process table entry for a 52-bit tree with a 64 KiB root.
        assert_eq!(process_entry(0x10_0000, ROOT_BITS), 0x4000_0000_0010_00ad);
    }

    #[test]
    fn the_walk_indexes_as_the_cpu() {
        assert_eq!(index(0xC000_C000_0000_0000, 4), 0x180);
        assert_eq!(index(0xC000_0000_0040_0000, 4), 0);
        assert_eq!(index(0xC000_0000_0040_0000, 2), 2);
        assert_eq!(index(0x0000_7FFF_FFFF_F000, 4), 0xFF);
        assert_eq!(index(0x000F_FF80_0000_0000, 4), 0x1FFF, "the root's 13 bits");
        assert_eq!(index(0x40_3000, 1), 3);
    }

    #[test]
    fn hcall_words_pack_big_endian() {
        assert_eq!(term_words(b"Hi"), (0x4869_0000_0000_0000, 0));
        assert_eq!(term_words(b"0123456789abcdefXYZ"), (0x3031_3233_3435_3637, 0x3839_6162_6364_6566));
        let (bytes, n) = term_bytes(3, 0x6162_6300_0000_0000, 0);
        assert_eq!(&bytes[..n], b"abc");
        assert_eq!(term_bytes(99, 0, 0).1, 16);
    }

    #[test]
    fn tlbiel_is_encoded_as_linux_does() {
        // PPC_TLBIEL(rb=3, rs=4, ric=2, prs=1, r=1): 0x7c000224 | 4<<21
        // | 2<<18 | 1<<17 | 1<<16 | 3<<11.
        assert_eq!(tlbiel(3, 4, 2, 1, 1), 0x7C8B_1A24);
        assert_eq!(tlbiel_pid(1), (0x400, 1 << 32));
        // PPC_TLBIE_5(rb=4, rs=5, ric=2, prs=1, r=1), and the page form.
        assert_eq!(tlbie(4, 5, 2, 1, 1), 0x7CAB_2264);
        assert_eq!(tlbie(4, 5, 0, 1, 1), 0x7CA3_2264);
    }

    #[test]
    fn the_architecture_vector() {
        let v = architecture_vector();
        assert_eq!(&v[..8], &[0xFF, 0xFF, 0xFF, 0xFF, 0x0F, 0x00, 0x00, 0x05]);
        assert_eq!(v[16], 4, "five vectors, less one");
        // Vector 1: length less one, then byte 3 = 0x80.
        assert_eq!(&v[17..21], &[2, 0, 0, 0x80]);
        // Vector 5 starts after three one-byte vectors.
        let five = 21 + 6;
        assert_eq!(v[five], 25);
        assert_eq!(v[five + 24], 0x40, "radix");
        assert_eq!(v[five + 26], 0x40, "GTSE");
        assert_eq!(five + 27, CAS_VECTOR_SIZE);
        // The vectors as QEMU walks them (vector_addr): each length byte
        // plus one, past the count.
        let mut at = 17;
        for _ in 0..4 {
            at += v[at] as usize + 2;
        }
        assert_eq!(at, five);
    }

    #[test]
    fn decrementer_values() {
        assert_eq!(decrementer_for(0), 1);
        assert_eq!(decrementer_for(5_120_000), 5_120_000);
        assert_eq!(decrementer_for(u64::MAX), 0x7FFF_FFFF);
        assert_eq!(decrementer_for(0x8000_0000), 0x7FFF_FFFF);
    }

    #[test]
    fn tree_cells_are_read() {
        assert_eq!(cell(&[0x1E, 0x84, 0x80, 0x00]), Some(512_000_000));
        assert_eq!(cell(&[1, 2]), None);
        let reg = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x20, 0, 0, 0];
        assert_eq!(first_range(&reg), Some((0, 512 << 20)));
        assert_eq!(first_range(&reg[..12]), None);
        assert_eq!(rtas_power_off(0x2003)[0], 0x2003u32.to_be());
        assert_eq!(rtas_power_off(0x2003)[1..3], [2u32.to_be(), 1u32.to_be()]);
    }

    #[test]
    fn hcall_numbers_are_papr_s() {
        // Linux's arch/powerpc/include/asm/hvcall.h.
        assert_eq!((hcall::GET_TERM_CHAR, hcall::PUT_TERM_CHAR), (0x54, 0x58));
        assert_eq!((hcall::PUT_TCE, hcall::GET_TCE, hcall::STUFF_TCE), (0x20, 0x1C, 0x138));
        assert_eq!(hcall::VIO_SIGNAL, 0x104);
        assert_eq!((hcall::EOI, hcall::CPPR, hcall::IPI, hcall::XIRR, hcall::CEDE), (0x64, 0x68, 0x6C, 0x74, 0xE0));
    }

    #[test]
    fn rtas_blocks_for_any_call() {
        // ibm,read-pci-config: four inputs, two outputs.
        let mut block = rtas_block(0x2010, &[0x0810, 4, 0x0800_0000, 0x2000_0000], 2).unwrap();
        assert_eq!(block[..7], [0x2010u32.to_be(), 4u32.to_be(), 2u32.to_be(), 0x0810u32.to_be(), 4u32.to_be(), 0x0800_0000u32.to_be(), 0x2000_0000u32.to_be()]);
        assert_eq!(block[7..9], [0, 0], "room for the outputs, empty");
        // What RTAS writes back: the status, then the value.
        block[7] = 0u32.to_be();
        block[8] = 0x1001_1af4u32.to_be();
        let mut out = [9u32; 2];
        rtas_outputs(&block, 4, &mut out);
        assert_eq!(out, [0, 0x1001_1af4]);
        assert!(rtas_block(1, &[0; 12], 2).is_none(), "17 cells do not fit");
        assert!(rtas_block(1, &[0; 12], 1).is_some());
        assert_eq!(rtas_block(0x2003, &[0, 0], 1).unwrap()[..6], rtas_power_off(0x2003));
        assert!(rtas::again(rtas::BUSY) && rtas::again(9900) && rtas::again(9905));
        assert!(!rtas::again(rtas::DONE) && !rtas::again(-1) && !rtas::again(9906) && !rtas::again(-3));
    }

    #[test]
    fn tce_entries_and_windows() {
        assert_eq!(tce::entry(0x4b000, true, true), 0x4b003);
        assert_eq!(tce::entry(0x4b123, true, false), 0x4b001, "the page, not the byte");
        assert_eq!(tce::entry(0x4b000, false, true), 0x4b002);
        assert_eq!(tce::entry(0x4b000, false, false), 0, "an entry that refuses both is empty");
        // QEMU's spapr PHB: LIOBN 0x80000000, a 1 GiB window at 0, two and
        // two cells (ibm,#dma-address-cells, ibm,#dma-size-cells).
        let qemu = [0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x40, 0, 0, 0];
        let window = tce::Window::parse(&qemu, 2, 2).unwrap();
        assert_eq!(window, tce::Window { liobn: 0x8000_0000, base: 0, size: 0x4000_0000 });
        assert_eq!(window.entries(), 262_144);
        assert!(tce::Window::parse(&qemu, 3, 2).is_none(), "a length that does not match the cells");
        assert!(tce::Window::parse(&qemu[..16], 2, 2).is_none());
        let empty = [0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        assert!(tce::Window::parse(&empty, 2, 2).is_none(), "an empty window");
        let high = [0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0x10, 0, 0];
        assert_eq!(tce::Window::parse(&high, 2, 1), Some(tce::Window { liobn: 1, base: 1 << 32, size: 0x10_0000 }));
        // One to one: inside, whole pages only.
        assert!(window.holds(0, 1) && window.holds(0x3FFF_F000, 1) && window.holds(0x1000_0000, 0x1000));
        assert!(!window.holds(0x3FFF_F000, 2), "past the end");
        assert!(!window.holds(0x4000_0000, 1));
        assert!(!window.holds(0x1001, 1), "not a page's start");
        assert!(!window.holds(0x1000, 0), "nothing");
        assert!(!window.holds(u64::MAX & !0xFFF, 2), "no wrapping");
        let up = tce::Window { liobn: 1, base: 1 << 32, size: 0x10_0000 };
        assert!(!up.holds(0, 1) && up.holds(1 << 32, 256) && !up.holds(1 << 32, 257));
    }

    #[test]
    fn phb_configuration_and_windows() {
        // Linux's rtas_config_addr (arch/powerpc/kernel/rtas_pci.c).
        assert_eq!(phb::config_address(0, 0, 0, 0), 0);
        assert_eq!(phb::config_address(0, 1, 0, 0x10), 0x0810);
        assert_eq!(phb::config_address(2, 31, 7, 0xFF), 0x0002_FFFF);
        assert_eq!(phb::config_address(0, 0, 0, 0x104), 0x1000_0004, "an extended register");
        assert_eq!(phb::config_address(0, 0, 1, 0xF00), 0xF000_0100);
        // QEMU's spapr PHB 0: I/O, 32-bit and 64-bit memory.
        let mut bytes = alloc::vec::Vec::new();
        for (high, pci, cpu, size) in [
            (0x0100_0000u32, 0u64, 0x2000_0000_0000u64, 0x1_0000u64),
            (0x0200_0000, 0x8000_0000, 0x2000_8000_0000, 0x8000_0000),
            (0x4300_0000, 0x2100_0000_0000, 0x2100_0000_0000, 0x100_0000_0000),
        ] {
            bytes.extend_from_slice(&high.to_be_bytes());
            bytes.extend_from_slice(&pci.to_be_bytes());
            bytes.extend_from_slice(&cpu.to_be_bytes());
            bytes.extend_from_slice(&size.to_be_bytes());
        }
        let (ranges, count) = phb::ranges::<4>(&bytes, 2);
        assert_eq!(count, 3);
        assert_eq!(ranges[0], Some(phb::Range { space: phb::Space::Io, prefetchable: false, pci: 0, cpu: 0x2000_0000_0000, size: 0x1_0000 }));
        assert_eq!(ranges[1].unwrap().space, phb::Space::Memory32);
        assert_eq!(ranges[1].unwrap().cpu, 0x2000_8000_0000);
        assert_eq!(ranges[2], Some(phb::Range { space: phb::Space::Memory64, prefetchable: true, pci: 0x2100_0000_0000, cpu: 0x2100_0000_0000, size: 0x100_0000_0000 }));
        assert_eq!(ranges[3], None);
        assert_eq!(phb::ranges::<2>(&bytes, 2).1, 2, "no more than room for");
        assert_eq!(phb::ranges::<4>(&bytes, 0).1, 0);
        assert_eq!(phb::ranges::<4>(&bytes[..20], 2).1, 0, "a part of an entry is none");
    }
}
