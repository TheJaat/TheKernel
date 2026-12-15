//! A gdb stub (TheTaaJ K198): gdb's remote serial protocol, so that gdb
//! on another machine can debug the kernel through a serial line - on a
//! real PC, where there is no QEMU to give it one.
//!
//! The protocol only, on bytes, registers and a `Target` that reads and
//! writes memory: the serial port, where the kernel stops and when are
//! the kernel's (arch/x86_64/gdb.rs).
//!
//! A packet is `$` data `#` and two hex digits, the data's sum modulo
//! 256; the other side answers `+` (or `-`, to have it sent again). The
//! commands this answers:
//!
//! | Command | What |
//! |---|---|
//! | `?` | why it stopped: `S05` (a trap) |
//! | `g`, `G` | read, write every register (x86-64: 16 general, rip, eflags, cs ss ds es fs gs) |
//! | `p n` | read register n |
//! | `m a,n`, `M a,n:data` | read, write memory (`E14` where there is none) |
//! | `Z0,a,k`, `z0,a,k` | set, remove a software breakpoint (`int3`) |
//! | `c`, `s` | continue, step one instruction |
//! | `D`, `k` | detach: breakpoints removed, the kernel goes on |
//! | `qSupported`, `qAttached`, `qC`, `qfThreadInfo`, `qsThreadInfo`, `H...` | what gdb asks first |
//! | `qOffsets` | how far the loader moved the kernel from its linked addresses (K135) |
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

const INT3: u8 = 0xcc;
/// The most breakpoints at once.
pub const BREAKPOINTS_MAX: usize = 32;
/// The trap flag in eflags: one instruction, then a debug exception.
pub const TRAP_FLAG: u32 = 1 << 8;

/// The stub's state across stops: its breakpoints and what they hid.
#[derive(Default)]
pub struct Stub {
    breakpoints: Vec<(u64, u8)>,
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

/// Gathers bytes into packets.
#[derive(Default)]
pub struct Receiver {
    data: Vec<u8>,
    state: u8, // 0: between packets, 1: in one, 2 and 3: the checksum's digits
    sum: u8,
}

impl Receiver {
    /// A byte from the line; a packet when one is whole.
    pub fn feed(&mut self, byte: u8) -> Option<Incoming> {
        match self.state {
            0 => match byte {
                b'$' => {
                    self.data.clear();
                    self.state = 1;
                    None
                }
                0x03 => Some(Incoming::Interrupt),
                _ => None, // + and - from gdb, and noise
            },
            1 => {
                if byte == b'#' {
                    self.state = 2;
                } else {
                    self.data.push(byte);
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
                Some(if sum == real { Incoming::Packet(core::mem::take(&mut self.data)) } else { Incoming::Damaged })
            }
        }
    }
}

impl Stub {
    /// Answers `packet`, the kernel stopped with `registers`: the answer
    /// to send (framed by the caller), and what to do then.
    pub fn handle(&mut self, packet: &[u8], registers: &mut Registers, target: &mut impl Target) -> (Vec<u8>, Action) {
        let ok = || b"OK".to_vec();
        let error = || b"E14".to_vec();
        let (command, rest) = packet.split_first().map_or((0, &[][..]), |(c, r)| (*c, r));
        match command {
            b'?' => (b"S05".to_vec(), Action::Stay),
            b'g' => (to_hex(&registers.to_bytes()), Action::Stay),
            b'G' => match from_hex(rest).and_then(|b| Registers::from_bytes(&b)) {
                Some(new) => {
                    *registers = new;
                    (ok(), Action::Stay)
                }
                None => (error(), Action::Stay),
            },
            b'p' => {
                let bytes = registers.to_bytes();
                let place = number(rest).and_then(|n| match n {
                    0..=16 => Some((n as usize * 8, 8)),
                    17 => Some((136, 4)),
                    18..=23 => Some((140 + (n as usize - 18) * 4, 4)),
                    _ => None,
                });
                match place {
                    Some((at, size)) => (to_hex(&bytes[at..at + size]), Action::Stay),
                    None => (error(), Action::Stay),
                }
            }
            b'm' => match address_and_length(rest).filter(|&(_, n)| n <= 4096) {
                Some((address, length)) => {
                    let mut bytes = alloc::vec![0u8; length];
                    // A breakpoint is shown as what it hid, as gdb expects.
                    if target.read(address, &mut bytes) {
                        for &(at, original) in &self.breakpoints {
                            if let Some(offset) = at.checked_sub(address).filter(|&o| o < length as u64) {
                                bytes[offset as usize] = original;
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
                let answer = if command == b'Z' { self.insert(address, target) } else { self.remove(address, target) };
                (if answer { ok() } else { error() }, Action::Stay)
            }
            b'c' => (Vec::new(), Action::Continue),
            b's' => (Vec::new(), Action::Step),
            b'D' | b'k' => {
                self.remove_all(target);
                (ok(), Action::Detach)
            }
            b'H' | b'T' => (ok(), Action::Stay),
            b'q' if rest.starts_with(b"Supported") => (b"PacketSize=1000".to_vec(), Action::Stay),
            b'q' if rest == b"Attached" => (b"1".to_vec(), Action::Stay),
            b'q' if rest == b"C" => (b"QC1".to_vec(), Action::Stay),
            b'q' if rest == b"fThreadInfo" => (b"m1".to_vec(), Action::Stay),
            b'q' if rest == b"sThreadInfo" => (b"l".to_vec(), Action::Stay),
            b'q' if rest == b"Offsets" => (offsets(IMAGE_SLIDE.load(core::sync::atomic::Ordering::Relaxed)), Action::Stay),
            _ => (Vec::new(), Action::Stay),
        }
    }

    fn insert(&mut self, address: u64, target: &mut impl Target) -> bool {
        if self.breakpoints.iter().any(|&(a, _)| a == address) {
            return true;
        }
        let mut original = [0u8];
        if self.breakpoints.len() == BREAKPOINTS_MAX || !target.read(address, &mut original) || !target.write(address, &[INT3]) {
            return false;
        }
        self.breakpoints.push((address, original[0]));
        true
    }

    fn remove(&mut self, address: u64, target: &mut impl Target) -> bool {
        match self.breakpoints.iter().position(|&(a, _)| a == address) {
            Some(at) => {
                let (address, original) = self.breakpoints.remove(at);
                target.write(address, &[original])
            }
            None => true,
        }
    }

    fn remove_all(&mut self, target: &mut impl Target) {
        for (address, original) in self.breakpoints.drain(..) {
            let _ = target.write(address, &[original]);
        }
    }

    /// The kernel stopped at an `int3` with the instruction pointer just
    /// past it: if it is one of the stub's, the pointer goes back to it -
    /// where gdb expects the breakpoint to be.
    pub fn stopped_at_breakpoint(&self, registers: &mut Registers) {
        if let Some(at) = registers.rip.checked_sub(1).filter(|at| self.breakpoints.iter().any(|&(a, _)| a == *at)) {
            registers.rip = at;
        }
    }
}

#[cfg(test)]
mod tests;
