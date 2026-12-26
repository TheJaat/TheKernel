//! A gdb stub (TheTaaJ K198): gdb's remote serial protocol, so that gdb
//! on another machine can debug the kernel through a serial line - on a
//! real PC, where there is no QEMU to give it one.
//!
//! The protocol only, on bytes, registers and a `Target` that reads and
//! writes memory: the serial port, where the kernel stops and when are
//! the kernel's (arch/x86_64/gdb.rs, arch/aarch64/gdb.rs).
//!
//! Two CPUs' registers (`Machine`): x86-64's (`Registers`) and, since
//! k225-rest-1, AArch64's (`Aarch64Registers`: x0-x30, sp, pc, cpsr, as
//! gdb's `org.gnu.gdb.aarch64.core`, which it is told in a target
//! description, `qXfer:features:read`). Each has its own breakpoint
//! instruction: `int3`, one byte; `brk #0`, four.
//!
//! A packet is `$` data `#` and two hex digits, the data's sum modulo
//! 256; the other side answers `+` (or `-`, to have it sent again). The
//! commands this answers:
//!
//! | Command | What |
//! |---|---|
//! | `?` | why it stopped: `S05` (a trap) |
//! | `g`, `G` | read, write every register (x86-64: 16 general, rip, eflags, cs ss ds es fs gs; AArch64: x0-x30, sp, pc, cpsr) |
//! | `p n`, `P n=v` | read, write register n |
//! | `m a,n`, `M a,n:data` | read, write memory (`E14` where there is none) |
//! | `Z0,a,k`, `z0,a,k` | set, remove a software breakpoint (`int3`, `brk #0`) |
//! | `c`, `s` | continue, step one instruction |
//! | `D`, `k` | detach: breakpoints removed, the kernel goes on |
//! | `qSupported`, `qAttached`, `qC`, `qfThreadInfo`, `qsThreadInfo`, `H...` | what gdb asks first |
//! | `qOffsets` | how far the loader moved the kernel from its linked addresses (K135) |
//! | `qXfer:features:read:target.xml` | the registers' description (AArch64's only) |
//!
//! Anything else gets the empty answer: "not supported", which gdb
//! knows how to live without.

use alloc::vec::Vec;

/// How far the loader moved the kernel's addresses from where they are
/// linked (K135; set once at boot, before gdb can attach). gdb reads the
/// symbols from the linked file, so it asks (`qOffsets`) and adds this
/// to them. Until the loader chooses a move it is 0, and gdb's answer is
/// what it assumed.
pub static IMAGE_SLIDE: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// The registers, as gdb's x86-64 layout has them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Registers {
    /// rax, rbx, rcx, rdx, rsi, rdi, rbp, rsp, r8 to r15.
    pub general: [u64; 16],
    pub rip: u64,
    pub eflags: u32,
    /// cs, ss, ds, es, fs, gs.
    pub segments: [u32; 6],
}

/// The bytes `g` sends: 16 x 8, 8, 4, 6 x 4.
pub const REGISTER_BYTES: usize = 16 * 8 + 8 + 4 + 6 * 4;

/// A CPU's registers as gdb's `g` packet lays them out, and what else
/// the stub needs to know of the CPU.
pub trait Machine: Sized + Copy {
    /// The bytes of a software breakpoint, written over the code.
    const BREAKPOINT: &'static [u8];
    /// The target description gdb is given (`qXfer:features:read`), if
    /// it needs one to know the layout; None: gdb's default for the CPU.
    const TARGET_XML: Option<&'static str>;
    /// Every register, little-endian, in gdb's order.
    fn to_bytes(self) -> Vec<u8>;
    /// The same back; None if too short.
    fn from_bytes(bytes: &[u8]) -> Option<Self>;
    /// Register `n`: where it is in `to_bytes`, and how long.
    fn place(n: u64) -> Option<(usize, usize)>;
    /// What a breakpoint's address must be a multiple of: an
    /// instruction's alignment (k225-rest-2).
    const BREAKPOINT_ALIGN: u64;
    /// Whether `bytes` (as many as `BREAKPOINT` has) are a trap
    /// instruction of any kind: whoever's it is, it is still there.
    fn is_trap(bytes: &[u8]) -> bool;
    /// Whether the kernel can make `new` its registers, from `self`:
    /// the stub never says OK to a write that is then not made
    /// (k225-rest-2) - a register the stop's frame cannot carry back
    /// must stay as it is.
    fn accepts(&self, new: &Self) -> bool;
}

impl Machine for Registers {
    const BREAKPOINT: &'static [u8] = &[0xcc];
    const TARGET_XML: Option<&'static str> = None;

    fn to_bytes(self) -> Vec<u8> {
        Registers::to_bytes(self)
    }

    fn from_bytes(bytes: &[u8]) -> Option<Registers> {
        Registers::from_bytes(bytes)
    }

    fn place(n: u64) -> Option<(usize, usize)> {
        match n {
            0..=16 => Some((n as usize * 8, 8)),
            17 => Some((136, 4)),
            18..=23 => Some((140 + (n as usize - 18) * 4, 4)),
            _ => None,
        }
    }

    const BREAKPOINT_ALIGN: u64 = 1;

    fn is_trap(bytes: &[u8]) -> bool {
        bytes.first() == Some(&0xcc)
    }

    /// The segments are not written back (a kernel stop's are the
    /// kernel's own); rsp and the rest are.
    ///
    /// Of eflags only the arithmetic flags, TF and RF (k225-rest-2's
    /// second review): IF, IOPL, DF, AC and the rest are the kernel's
    /// state where it stopped, not gdb's to change under it.
    fn accepts(&self, new: &Registers) -> bool {
        new.segments == self.segments && (new.eflags ^ self.eflags) & !X86_EFLAGS_GDB == 0
    }
}

/// AArch64's registers, as gdb's `org.gnu.gdb.aarch64.core` has them
/// (k225-rest-1): x0 to x30, sp, pc, cpsr - registers 0 to 33.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Aarch64Registers {
    pub x: [u64; 31],
    pub sp: u64,
    pub pc: u64,
    pub cpsr: u32,
}

/// The bytes AArch64's `g` sends: 31 x 8, 8, 8, 4.
pub const AARCH64_REGISTER_BYTES: usize = 31 * 8 + 8 + 8 + 4;

/// `brk #0`, little-endian: what gdb's own AArch64 breakpoints are.
pub const AARCH64_BRK: [u8; 4] = 0xd420_0000u32.to_le_bytes();

/// The core registers only: gdb then asks for no others (no V or FP
/// registers, which the kernel's exception frame does not keep).
const AARCH64_XML: &str = concat!(
    "<?xml version=\"1.0\"?><!DOCTYPE target SYSTEM \"gdb-target.dtd\">",
    "<target version=\"1.0\"><architecture>aarch64</architecture>",
    "<feature name=\"org.gnu.gdb.aarch64.core\">",
    "<reg name=\"x0\" bitsize=\"64\"/><reg name=\"x1\" bitsize=\"64\"/><reg name=\"x2\" bitsize=\"64\"/><reg name=\"x3\" bitsize=\"64\"/>",
    "<reg name=\"x4\" bitsize=\"64\"/><reg name=\"x5\" bitsize=\"64\"/><reg name=\"x6\" bitsize=\"64\"/><reg name=\"x7\" bitsize=\"64\"/>",
    "<reg name=\"x8\" bitsize=\"64\"/><reg name=\"x9\" bitsize=\"64\"/><reg name=\"x10\" bitsize=\"64\"/><reg name=\"x11\" bitsize=\"64\"/>",
    "<reg name=\"x12\" bitsize=\"64\"/><reg name=\"x13\" bitsize=\"64\"/><reg name=\"x14\" bitsize=\"64\"/><reg name=\"x15\" bitsize=\"64\"/>",
    "<reg name=\"x16\" bitsize=\"64\"/><reg name=\"x17\" bitsize=\"64\"/><reg name=\"x18\" bitsize=\"64\"/><reg name=\"x19\" bitsize=\"64\"/>",
    "<reg name=\"x20\" bitsize=\"64\"/><reg name=\"x21\" bitsize=\"64\"/><reg name=\"x22\" bitsize=\"64\"/><reg name=\"x23\" bitsize=\"64\"/>",
    "<reg name=\"x24\" bitsize=\"64\"/><reg name=\"x25\" bitsize=\"64\"/><reg name=\"x26\" bitsize=\"64\"/><reg name=\"x27\" bitsize=\"64\"/>",
    "<reg name=\"x28\" bitsize=\"64\"/><reg name=\"x29\" bitsize=\"64\"/><reg name=\"x30\" bitsize=\"64\"/>",
    "<reg name=\"sp\" bitsize=\"64\" type=\"data_ptr\"/><reg name=\"pc\" bitsize=\"64\" type=\"code_ptr\"/>",
    "<reg name=\"cpsr\" bitsize=\"32\"/>",
    "</feature></target>"
);

impl Machine for Aarch64Registers {
    const BREAKPOINT: &'static [u8] = &AARCH64_BRK;
    const TARGET_XML: Option<&'static str> = Some(AARCH64_XML);

    fn to_bytes(self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(AARCH64_REGISTER_BYTES);
        for value in self.x {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        bytes.extend_from_slice(&self.sp.to_le_bytes());
        bytes.extend_from_slice(&self.pc.to_le_bytes());
        bytes.extend_from_slice(&self.cpsr.to_le_bytes());
        bytes
    }

    fn from_bytes(bytes: &[u8]) -> Option<Aarch64Registers> {
        if bytes.len() < AARCH64_REGISTER_BYTES {
            return None;
        }
        let u64_at = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap_or([0; 8]));
        let mut registers = Aarch64Registers::default();
        for n in 0..31 {
            registers.x[n] = u64_at(n * 8);
        }
        registers.sp = u64_at(248);
        registers.pc = u64_at(256);
        registers.cpsr = u32::from_le_bytes(bytes[264..268].try_into().unwrap_or([0; 4]));
        Some(registers)
    }

    fn place(n: u64) -> Option<(usize, usize)> {
        match n {
            0..=32 => Some((n as usize * 8, 8)),
            33 => Some((264, 4)),
            _ => None,
        }
    }

    const BREAKPOINT_ALIGN: u64 = 4;

    /// Any `brk #imm16`: 0xd4200000 with the number in bits 5 to 20.
    fn is_trap(bytes: &[u8]) -> bool {
        let Ok(word) = <[u8; 4]>::try_from(bytes) else { return false };
        u32::from_le_bytes(word) & 0xffe0_001f == 0xd420_0000
    }

    /// sp is not written back - the stop's frame is on the stack it
    /// names, and is popped by its size - and of cpsr only the condition
    /// flags are: the rest is the level, the masks and the stack choice.
    fn accepts(&self, new: &Aarch64Registers) -> bool {
        new.sp == self.sp && (new.cpsr ^ self.cpsr) & !AARCH64_CPSR_FLAGS == 0
    }
}

/// What of eflags gdb may change: CF, PF, AF, ZF, SF, OF, the trap
/// flag and the resume flag.
pub const X86_EFLAGS_GDB: u32 = 1 | 1 << 2 | 1 << 4 | 1 << 6 | 1 << 7 | 1 << 11 | TRAP_FLAG | 1 << 16;

/// Whether an x86 page-table leaf maps write-back memory (k225-rest-2's
/// second review): its PAT index - PWT (bit 3), PCD (bit 4) and PAT
/// (bit 7 in a 4 KiB entry, bit 12 in a 2 MiB or 1 GiB one) - chooses a
/// byte of IA32_PAT, `pat`, and only type 6 (WB) is memory the stub may
/// read through. Not PCD and PWT alone: the firmware or the kernel may
/// have set any type in any of the eight.
pub fn x86_write_back(entry: u64, huge: bool, pat: u64) -> bool {
    let high = if huge { entry >> 12 & 1 } else { entry >> 7 & 1 };
    let index = (entry >> 3 & 1) | (entry >> 4 & 1) << 1 | high << 2;
    (pat >> (8 * index)) & 0x7 == 6
}

/// cpsr's condition flags, N Z C V: all of it gdb may change.
pub const AARCH64_CPSR_FLAGS: u32 = 0xF000_0000;

/// The comment of the `brk` the stub itself stops at (the boot's wait,
/// a panic's stop; k225-rest-2): `brk #0x4744`, "GD". gdb's breakpoints
/// are `brk #0` at addresses the stub knows; a `brk` of any other number
/// is someone else's and is not gdb's to see.
pub const AARCH64_STUB_COMMENT: u16 = 0x4744;

impl Registers {
    fn to_bytes(self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(REGISTER_BYTES);
        for value in self.general {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        bytes.extend_from_slice(&self.rip.to_le_bytes());
        bytes.extend_from_slice(&self.eflags.to_le_bytes());
        for value in self.segments {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        bytes
    }

    fn from_bytes(bytes: &[u8]) -> Option<Registers> {
        if bytes.len() < REGISTER_BYTES {
            return None;
        }
        let u64_at = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap_or([0; 8]));
        let u32_at = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap_or([0; 4]));
        let mut registers = Registers::default();
        for n in 0..16 {
            registers.general[n] = u64_at(n * 8);
        }
        registers.rip = u64_at(128);
        registers.eflags = u32_at(136);
        for n in 0..6 {
            registers.segments[n] = u32_at(140 + n * 4);
        }
        Some(registers)
    }
}

/// The memory the stub reads and writes: the kernel's, through its page
/// tables, so that an address with nothing there is an error and not a
/// fault in the middle of the stub.
pub trait Target {
    /// Fills `out` from `address`; false if any of it is not mapped.
    fn read(&mut self, address: u64, out: &mut [u8]) -> bool;
    /// Writes `data` at `address` - read-only code too (a breakpoint);
    /// false if any of it is not mapped.
    fn write(&mut self, address: u64, data: &[u8]) -> bool;
}

/// The answer to `qOffsets`: the move, for code, data and .bss alike
/// (the whole image moves as one).
fn offsets(slide: u64) -> Vec<u8> {
    alloc::format!("Text={slide:x};Data={slide:x};Bss={slide:x}").into_bytes()
}

/// A piece of `document` for `qXfer:...:read:annex:OFFSET,LENGTH`: `m`
/// and the bytes if more follow, `l` and the bytes if they are the last
/// (or none are left); `E14` if the offset and length are not numbers.
fn xfer(document: &[u8], range: &[u8]) -> Vec<u8> {
    let Some((offset, length)) = address_and_length(range) else { return b"E14".to_vec() };
    let start = usize::try_from(offset).unwrap_or(usize::MAX).min(document.len());
    let end = start.saturating_add(length).min(document.len());
    let mut out = Vec::with_capacity(end - start + 1);
    out.push(if end < document.len() { b'm' } else { b'l' });
    // `$`, `#`, `}` and `*` would need escaping in a binary answer; the
    // descriptions here have none of them.
    out.extend_from_slice(&document[start..end]);
    out
}

/// What the kernel does after a packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Wait for the next packet.
    Stay,
    /// Go on running.
    Continue,
    /// Run one instruction (the trap flag), then stop again.
    Step,
    /// gdb is gone: breakpoints removed, go on running.
    Detach,
}

/// The most breakpoints at once.
pub const BREAKPOINTS_MAX: usize = 32;
/// The trap flag in eflags: one instruction, then a debug exception.
pub const TRAP_FLAG: u32 = 1 << 8;

/// The stub's state across stops: its breakpoints and what they hid.
#[derive(Default)]
pub struct Stub {
    /// Each breakpoint's address, and the bytes it hid (as many as the
    /// CPU's breakpoint instruction has).
    breakpoints: Vec<(u64, Vec<u8>)>,
}

fn hex_digit(digit: u8) -> Option<u8> {
    match digit {
        b'0'..=b'9' => Some(digit - b'0'),
        b'a'..=b'f' => Some(digit - b'a' + 10),
        b'A'..=b'F' => Some(digit - b'A' + 10),
        _ => None,
    }
}

/// Hex text as bytes; None if it is not.
pub fn from_hex(text: &[u8]) -> Option<Vec<u8>> {
    if text.len() % 2 != 0 {
        return None;
    }
    text.chunks(2).map(|pair| Some(hex_digit(pair[0])? << 4 | hex_digit(pair[1])?)).collect()
}

/// Bytes as hex text.
pub fn to_hex(bytes: &[u8]) -> Vec<u8> {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    bytes.iter().flat_map(|&b| [DIGITS[usize::from(b >> 4)], DIGITS[usize::from(b & 15)]]).collect()
}

fn number(text: &[u8]) -> Option<u64> {
    if text.is_empty() || text.len() > 16 {
        return None;
    }
    text.iter().try_fold(0u64, |n, &d| Some(n << 4 | u64::from(hex_digit(d)?)))
}

/// `a,n` as two numbers.
fn address_and_length(text: &[u8]) -> Option<(u64, usize)> {
    let comma = text.iter().position(|&b| b == b',')?;
    Some((number(&text[..comma])?, usize::try_from(number(&text[comma + 1..])?).ok()?))
}

/// A packet's frame: `$` data `#` checksum.
pub fn frame(data: &[u8]) -> Vec<u8> {
    let sum = data.iter().fold(0u8, |s, &b| s.wrapping_add(b));
    let mut out = Vec::with_capacity(data.len() + 4);
    out.push(b'$');
    out.extend_from_slice(data);
    out.push(b'#');
    out.extend_from_slice(&to_hex(&[sum]));
    out
}

/// What came in on the line.
#[derive(Debug, PartialEq, Eq)]
pub enum Incoming {
    /// A packet whose checksum was right (answer `+`).
    Packet(Vec<u8>),
    /// One whose checksum was wrong (answer `-`).
    Damaged,
    /// gdb's Ctrl+C.
    Interrupt,
}

/// The longest packet gdb is told it may send (`qSupported`'s
/// `PacketSize`, in hex there): `$`, the data, `#` and the checksum.
pub const PACKET_SIZE: usize = 0x1000;

/// Gathers bytes into packets.
#[derive(Default)]
pub struct Receiver {
    /// At most PACKET_SIZE bytes (k225-rest-2): the line is anyone's
    /// who can send a datagram to the port, and the kernel's heap is not
    /// theirs to fill.
    data: Vec<u8>,
    state: u8, // 0: between packets, 1: in one, 2 and 3: the checksum's digits
    sum: u8,
    /// The packet ran past PACKET_SIZE: it is answered as damaged.
    too_long: bool,
}

impl Receiver {
    /// A byte from the line; a packet when one is whole.
    pub fn feed(&mut self, byte: u8) -> Option<Incoming> {
        match self.state {
            0 => match byte {
                b'$' => {
                    self.data.clear();
                    self.too_long = false;
                    self.state = 1;
                    None
                }
                0x03 => Some(Incoming::Interrupt),
                _ => None, // + and - from gdb, and noise
            },
            1 => {
                if byte == b'#' {
                    self.state = 2;
                } else if self.data.len() < PACKET_SIZE {
                    self.data.push(byte);
                } else {
                    self.too_long = true;
                }
                None
            }
            2 => {
                self.sum = hex_digit(byte).unwrap_or(0xff) << 4;
                self.state = 3;
                None
            }
            _ => {
                self.state = 0;
                let sum = self.sum | hex_digit(byte).unwrap_or(0x0f);
                let real = self.data.iter().fold(0u8, |s, &b| s.wrapping_add(b));
                Some(if sum == real && !self.too_long {
                    Incoming::Packet(core::mem::take(&mut self.data))
                } else {
                    self.data.clear();
                    Incoming::Damaged
                })
            }
        }
    }
}

impl Stub {
    /// Answers `packet`, the kernel stopped with `registers`: the answer
    /// to send (framed by the caller), and what to do then.
    pub fn handle<R: Machine>(&mut self, packet: &[u8], registers: &mut R, target: &mut impl Target) -> (Vec<u8>, Action) {
        let ok = || b"OK".to_vec();
        let error = || b"E14".to_vec();
        let (command, rest) = packet.split_first().map_or((0, &[][..]), |(c, r)| (*c, r));
        match command {
            b'?' => (b"S05".to_vec(), Action::Stay),
            b'g' => (to_hex(&registers.to_bytes()), Action::Stay),
            b'G' => match from_hex(rest).and_then(|b| R::from_bytes(&b)).filter(|new| registers.accepts(new)) {
                Some(new) => {
                    *registers = new;
                    (ok(), Action::Stay)
                }
                None => (error(), Action::Stay),
            },
            b'p' => {
                let bytes = registers.to_bytes();
                match number(rest).and_then(R::place) {
                    Some((at, size)) => (to_hex(&bytes[at..at + size]), Action::Stay),
                    None => (error(), Action::Stay),
                }
            }
            // One register written: its bytes put in place, the rest as
            // they were.
            b'P' => {
                let equals = rest.iter().position(|&b| b == b'=');
                let parsed = equals.and_then(|e| Some((number(&rest[..e]).and_then(R::place)?, from_hex(&rest[e + 1..])?)));
                match parsed {
                    Some(((at, size), value)) if value.len() == size => {
                        let mut bytes = registers.to_bytes();
                        bytes[at..at + size].copy_from_slice(&value);
                        match R::from_bytes(&bytes).filter(|new| registers.accepts(new)) {
                            Some(new) => {
                                *registers = new;
                                (ok(), Action::Stay)
                            }
                            None => (error(), Action::Stay),
                        }
                    }
                    _ => (error(), Action::Stay),
                }
            }
            b'm' => match address_and_length(rest).filter(|&(_, n)| n <= 4096) {
                Some((address, length)) => {
                    let mut bytes = alloc::vec![0u8; length];
                    // A breakpoint is shown as what it hid, as gdb expects.
                    if target.read(address, &mut bytes) {
                        for (at, original) in &self.breakpoints {
                            for (n, &byte) in original.iter().enumerate() {
                                let Some(place) = at.checked_add(n as u64) else { continue };
                                if let Some(offset) = place.checked_sub(address).filter(|&o| o < length as u64) {
                                    bytes[offset as usize] = byte;
                                }
                            }
                        }
                        (to_hex(&bytes), Action::Stay)
                    } else {
                        (error(), Action::Stay)
                    }
                }
                None => (error(), Action::Stay),
            },
            b'M' => {
                let colon = rest.iter().position(|&b| b == b':');
                let parsed = colon.and_then(|c| Some((address_and_length(&rest[..c])?, from_hex(&rest[c + 1..])?)));
                match parsed {
                    Some(((address, length), data)) if data.len() == length && target.write(address, &data) => (ok(), Action::Stay),
                    _ => (error(), Action::Stay),
                }
            }
            b'Z' | b'z' if rest.first() == Some(&b'0') => {
                let address = rest.get(2..).and_then(|r| address_and_length(r)).map(|(a, _)| a);
                let Some(address) = address else { return (error(), Action::Stay) };
                let answer = if command == b'Z' { self.insert::<R>(address, target) } else { self.remove(address, target) };
                (if answer { ok() } else { error() }, Action::Stay)
            }
            b'c' => (Vec::new(), Action::Continue),
            b's' => (Vec::new(), Action::Step),
            b'D' | b'k' => {
                self.remove_all(target);
                (ok(), Action::Detach)
            }
            b'H' | b'T' => (ok(), Action::Stay),
            b'q' if rest.starts_with(b"Supported") => {
                let mut features = alloc::format!("PacketSize={PACKET_SIZE:x}");
                if R::TARGET_XML.is_some() {
                    features.push_str(";qXfer:features:read+");
                }
                (features.into_bytes(), Action::Stay)
            }
            b'q' if rest == b"Attached" => (b"1".to_vec(), Action::Stay),
            b'q' if rest == b"C" => (b"QC1".to_vec(), Action::Stay),
            b'q' if rest == b"fThreadInfo" => (b"m1".to_vec(), Action::Stay),
            b'q' if rest == b"sThreadInfo" => (b"l".to_vec(), Action::Stay),
            b'q' if rest == b"Offsets" => (offsets(IMAGE_SLIDE.load(core::sync::atomic::Ordering::Relaxed)), Action::Stay),
            b'q' if rest.starts_with(b"Xfer:features:read:target.xml:") => match R::TARGET_XML {
                Some(xml) => (xfer(xml.as_bytes(), &rest[b"Xfer:features:read:target.xml:".len()..]), Action::Stay),
                None => (Vec::new(), Action::Stay),
            },
            _ => (Vec::new(), Action::Stay),
        }
    }

    fn insert<R: Machine>(&mut self, address: u64, target: &mut impl Target) -> bool {
        // An instruction's own address only (k225-rest-2): a `brk` at
        // an odd address would never be executed as one, and would be
        // written over two instructions' halves.
        if address % R::BREAKPOINT_ALIGN != 0 {
            return false;
        }
        if self.breakpoints.iter().any(|(a, _)| *a == address) {
            return true;
        }
        let instruction = R::BREAKPOINT;
        let mut original = alloc::vec![0u8; instruction.len()];
        if self.breakpoints.len() == BREAKPOINTS_MAX || !target.read(address, &mut original) || !target.write(address, instruction) {
            return false;
        }
        self.breakpoints.push((address, original));
        true
    }

    fn remove(&mut self, address: u64, target: &mut impl Target) -> bool {
        match self.breakpoints.iter().position(|(a, _)| *a == address) {
            Some(at) => {
                let (address, original) = self.breakpoints.remove(at);
                target.write(address, &original)
            }
            None => true,
        }
    }

    fn remove_all(&mut self, target: &mut impl Target) {
        for (address, original) in self.breakpoints.drain(..) {
            let _ = target.write(address, &original);
        }
    }

    /// Whether one of the stub's breakpoints is at `address`: on
    /// AArch64 a stop at one stays there (the saved pc is the `brk`'s
    /// own), and a stop at any other `brk` goes past it.
    pub fn is_breakpoint(&self, address: u64) -> bool {
        self.breakpoints.iter().any(|(a, _)| *a == address)
    }

    /// The kernel stopped at an `int3` with the instruction pointer just
    /// past it: if it is one of the stub's, the pointer goes back to it -
    /// where gdb expects the breakpoint to be.
    pub fn stopped_at_breakpoint(&self, registers: &mut Registers) {
        if let Some(at) = registers.rip.checked_sub(1).filter(|&at| self.is_breakpoint(at)) {
            registers.rip = at;
        }
    }

    /// The kernel took a trap instruction at `at` while gdb is attached
    /// (k225-rest-2): what to do with it. `there`: the bytes at `at` now
    /// (None if they cannot be read); `own`: a trap the stub stops at
    /// whoever's it is (the boot's wait, a panic's; on x86 every `int3`);
    /// `stepping`: this CPU was running a step gdb asked for.
    ///
    /// Called with the stub's lock held, so gdb changes nothing meanwhile.
    /// Another CPU may have taken a breakpoint while gdb, stopped on this
    /// one, removed it: by the time it gets here the instruction is back,
    /// and it must run - not be skipped.
    pub fn trap<R: Machine>(&self, at: u64, there: Option<&[u8]>, own: bool, stepping: bool) -> Stop {
        if self.is_breakpoint(at) {
            return Stop::Here;
        }
        match there {
            // Gone: gdb took it away. A step is reported where it is
            // (the step's instruction has not run); else it runs again.
            Some(bytes) if !R::is_trap(bytes) => {
                if stepping {
                    Stop::Here
                } else {
                    Stop::Again
                }
            }
            _ if own || stepping => Stop::Past,
            _ => Stop::Deliver,
        }
    }
}

/// What the kernel does with a trap gdb may want (`Stub::trap`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    /// One of gdb's breakpoints: stopped, at it.
    Here,
    /// A trap the stub stops at: stopped, and gone on from past it.
    Past,
    /// gdb removed the breakpoint meanwhile: no stop, and the
    /// instruction now there runs (from `at` again).
    Again,
    /// Not gdb's: the kernel's usual way with a trap, as if no gdb.
    Deliver,
}

/// AArch64's PAR_EL1 after an `at s1e1r` (k225-rest-2): the physical
/// page the address is in, if the translation worked and the memory is
/// Normal memory - None for a fault (F, bit 0) and for any Device memory
/// (ATTR, bits 56 to 63, with its high half 0), whose registers a read
/// may change and a cached access through the direct map may hang on.
/// PA is bits 12 to 51 (48 to 51 with 52-bit addresses, FEAT_LPA).
pub fn aarch64_par(par: u64) -> Option<u64> {
    if par & 1 != 0 || (par >> 60) == 0 {
        return None;
    }
    Some(par & 0x000f_ffff_ffff_f000)
}

/// What the firmware said of its `SecureBoot` variable, for a kernel
/// built with the gdb stub (k225-rest-2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SecureBoot {
    /// The kernel could not ask: no runtime services it can call (a
    /// BIOS boot - or a UEFI one whose loader did not hand them over,
    /// or whose tables could not be made).
    NoFirmware,
    /// The firmware has no such variable: it has no Secure Boot.
    NotFound,
    /// The variable's bytes: its first, and how many there were.
    Value(u8, usize),
    /// The firmware would not say.
    Failed,
}

/// UEFI's "SecureBoot", NUL-ended UTF-16: 1 when the firmware enforces
/// Secure Boot.
pub const SECURE_BOOT_NAME: [u16; 11] = {
    let text = *b"SecureBoot\0";
    let mut name = [0u16; 11];
    let mut n = 0;
    while n < 11 {
        name[n] = text[n] as u16;
        n += 1;
    }
    name
};

/// EFI_GLOBAL_VARIABLE, 8be4df61-93ca-11d2-aa0d-00e098032b8c, as UEFI
/// lays a GUID out: the first three fields little-endian.
pub const EFI_GLOBAL_VARIABLE: [u8; 16] = [0x61, 0xdf, 0xe4, 0x8b, 0xca, 0x93, 0xd2, 0x11, 0xaa, 0x0d, 0x00, 0xe0, 0x98, 0x03, 0x2b, 0x8c];

/// Whether a gdb-stub kernel may wait for gdb (k225-rest-2): not on a
/// machine that enforces Secure Boot. Such a machine runs only kernels
/// it trusts; a stub that lets anyone on the network write the kernel's
/// memory makes any kernel untrustworthy, signed or not. Not knowing is
/// a no as well, except where there is no Secure Boot to know of.
///
/// `uefi`: the boot was UEFI's (or the kernel cannot tell it was not).
/// Then not being able to ask is a no (k225-rest-2's second review):
/// an older signed loader that hands over no runtime services must not
/// open the stub on a Secure Boot machine. Only a BIOS boot, a firmware
/// without the variable, or a read of 0 is a yes.
pub fn stub_allowed(secure_boot: SecureBoot, uefi: bool) -> bool {
    match secure_boot {
        SecureBoot::NoFirmware => !uefi,
        SecureBoot::NotFound => true,
        SecureBoot::Value(value, size) => size == 1 && value == 0,
        SecureBoot::Failed => false,
    }
}

#[cfg(test)]
mod tests;
