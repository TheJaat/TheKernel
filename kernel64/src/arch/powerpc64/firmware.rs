//! What the firmware says, asked once at boot through its client
//! interface (IEEE 1275, as SLOF implements it), then forgotten: the
//! firmware is told to stop (`quiesce`) before the kernel takes the
//! machine, and is never called again. Only RTAS stays - the run-time
//! services, put by the firmware in a buffer of the kernel's
//! (`instantiate-rtas`) - for switching the machine off (smp.rs).
//!
//! Asked, in order: the console's terminal number (/chosen's stdout),
//! the memory (every node of type "memory"), the CPUs and the
//! timebase's rate (/cpus), the command line (/chosen's bootargs), RTAS
//! and its tokens; and the client-architecture call (`cas`,
//! kernel64::ppc64::architecture_vector), which turns the radix MMU on
//! for this partition.
//!
//! A client interface call is a block of 32-bit big-endian cells - the
//! service's name, how many arguments, how many answers, the arguments,
//! room for the answers - whose physical address goes to the firmware
//! (entry.rs's `of_call`). Every address in one is physical: the image's
//! is its linked address less the quadrant (the direct map), and the
//! boot stack is in the image.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicU64, Ordering};

use kernel64::ppc64::{architecture_vector, cell, phb, tce, CAS_VECTOR_SIZE, KERNEL_BASE};

use super::entry::of_call;

/// The most memory ranges kept.
pub const MEMORY_RANGES: usize = 8;

/// The most CPUs named (k171-2: their ids and interrupt servers).
pub const CPUS_NAMED: usize = 16;

/// The most windows of the PCI host bridge kept.
pub const PHB_RANGES: usize = 4;

/// The first PCI host bridge (k171-2): its number for RTAS (the BUID,
/// its `reg`), its buses, its windows, and its DMA window's TCE table.
#[derive(Clone, Copy)]
pub struct Bridge {
    pub buid: u64,
    pub buses: (u8, u8),
    pub ranges: [Option<phb::Range>; PHB_RANGES],
    pub dma: Option<tce::Window>,
}

/// RTAS's buffer: room for what QEMU's needs (0x82c bytes) many times
/// over, page-aligned.
const RTAS_ROOM: usize = 16 * 1024;

/// What the firmware said.
#[derive(Clone, Copy)]
pub struct Firmware {
    pub memory: [(u64, u64); MEMORY_RANGES],
    pub memory_count: usize,
    pub timebase_hz: u64,
    pub cpus: u16,
    /// The boot CPU's interrupt server number (XICS).
    pub server: u32,
    /// The console's vty, its terminal number for H_PUT_TERM_CHAR.
    pub terminal: u64,
    pub command_line: [u8; abi::COMMAND_LINE_MAX],
    pub command_line_length: usize,
    /// RTAS's entry, its base, and two tokens (0: not offered).
    pub rtas_entry: u64,
    pub rtas_base: u64,
    pub rtas_size: u64,
    pub power_off: u32,
    pub reboot: u32,
    /// What `ibm,client-architecture-support` answered (0: done).
    pub cas: i64,
    /// The processor version register.
    pub pvr: u32,
    /// The vty's interrupt source (XICS), from its `interrupts` (0: none).
    pub terminal_interrupt: u32,
    /// RTAS's tokens for the calls k171-2 makes (0: not offered).
    pub read_pci_config: u32,
    pub write_pci_config: u32,
    pub set_xive: u32,
    pub int_on: u32,
    pub start_cpu: u32,
    pub query_cpu_stopped: u32,
    pub get_time_of_day: u32,
    /// (k171-3) a PCI function's messages.
    pub change_msi: u32,
    pub query_interrupt_source: u32,
    /// Each CPU's id (`reg`, what start-cpu takes) and interrupt server,
    /// in the order the firmware lists them; the first is the boot CPU's.
    pub cpu_ids: [u32; CPUS_NAMED],
    pub cpu_servers: [u32; CPUS_NAMED],
    /// The first PCI host bridge, if there is one.
    pub bridge: Option<Bridge>,
}

impl Firmware {
    const EMPTY: Firmware = Firmware {
        memory: [(0, 0); MEMORY_RANGES],
        memory_count: 0,
        timebase_hz: 0,
        cpus: 0,
        server: 0,
        terminal: 0,
        command_line: [0; abi::COMMAND_LINE_MAX],
        command_line_length: 0,
        rtas_entry: 0,
        rtas_base: 0,
        rtas_size: 0,
        power_off: 0,
        reboot: 0,
        cas: -1,
        pvr: 0,
        terminal_interrupt: 0,
        read_pci_config: 0,
        write_pci_config: 0,
        set_xive: 0,
        int_on: 0,
        start_cpu: 0,
        query_cpu_stopped: 0,
        get_time_of_day: 0,
        change_msi: 0,
        query_interrupt_source: 0,
        cpu_ids: [0; CPUS_NAMED],
        cpu_servers: [0; CPUS_NAMED],
        bridge: None,
    };

    pub fn command_line(&self) -> Option<&str> {
        core::str::from_utf8(&self.command_line[..self.command_line_length]).ok().filter(|line| !line.is_empty())
    }
}

/// Written once, by `gather` on the boot CPU before anything else runs;
/// read only after.
struct Said(UnsafeCell<Firmware>);
// SAFETY: written before any other thread or CPU exists, read-only after.
unsafe impl Sync for Said {}
static SAID: Said = Said(UnsafeCell::new(Firmware::EMPTY));

pub fn said() -> &'static Firmware {
    // SAFETY: read-only once `gather` is done, which it is before
    // anything calls this but `gather` itself.
    unsafe { &*SAID.0.get() }
}

/// The client interface's entry, while there is one.
static ENTRY: AtomicU64 = AtomicU64::new(0);

/// Big-endian cells and their room, page-aligned so that the block never
/// straddles anything; the boot CPU's alone.
#[repr(C, align(64))]
struct Cells(UnsafeCell<[u32; 16]>);
// SAFETY: used by the boot CPU alone, before anything else runs.
unsafe impl Sync for Cells {}
static CELLS: Cells = Cells(UnsafeCell::new([0; 16]));

#[repr(C, align(8))]
struct Vector([u8; CAS_VECTOR_SIZE]);
static VECTOR: Vector = Vector(architecture_vector());

#[repr(C, align(4096))]
struct RtasRoom(UnsafeCell<[u8; RTAS_ROOM]>);
// SAFETY: the firmware writes RTAS into it once; RTAS alone uses it after.
unsafe impl Sync for RtasRoom {}
static RTAS: RtasRoom = RtasRoom(UnsafeCell::new([0; RTAS_ROOM]));

/// The physical address of something in the image (or on the boot
/// stack, which is in it): the direct map's.
pub fn physical<T: ?Sized>(thing: *const T) -> u64 {
    (thing as *const u8 as u64).wrapping_sub(KERNEL_BASE)
}

/// Calls `service` (a NUL-terminated name) with `args`, its answers in
/// `answers`. False if the interface itself failed (-1).
fn call(service: &[u8], args: &[u32], answers: &mut [u32]) -> bool {
    debug_assert!(service.last() == Some(&0) && 3 + args.len() + answers.len() <= 16);
    let entry = ENTRY.load(Ordering::Relaxed);
    if entry == 0 {
        return false;
    }
    let cells = CELLS.0.get();
    // SAFETY: the boot CPU's own block, nothing else running.
    unsafe {
        let cells = &mut *cells;
        cells[0] = (physical(service.as_ptr()) as u32).to_be();
        cells[1] = (args.len() as u32).to_be();
        cells[2] = (answers.len() as u32).to_be();
        for (slot, &arg) in cells[3..].iter_mut().zip(args) {
            *slot = arg.to_be();
        }
        for slot in &mut cells[3 + args.len()..] {
            *slot = 0;
        }
    }
    // SAFETY: the firmware's own entry, with a block it reads and
    // answers into; the trampoline keeps every register the kernel's
    // code needs.
    let result = unsafe { of_call(physical(cells as *const u32), entry) };
    // SAFETY: as above, after the call.
    let cells = unsafe { &*cells };
    for (answer, &slot) in answers.iter_mut().zip(&cells[3 + args.len()..]) {
        *answer = u32::from_be(slot);
    }
    result != -1
}

fn finddevice(path: &[u8]) -> Option<u32> {
    let mut node = [0];
    (call(b"finddevice\0", &[physical(path.as_ptr()) as u32], &mut node) && node[0] != 0 && node[0] != u32::MAX).then_some(node[0])
}

/// A property's bytes into `buffer`; how many (None if it has none).
fn getprop(node: u32, name: &[u8], buffer: &mut [u8]) -> Option<usize> {
    let mut length = [0];
    let args = [node, physical(name.as_ptr()) as u32, physical(buffer.as_ptr()) as u32, buffer.len() as u32];
    let got = call(b"getprop\0", &args, &mut length) && length[0] as i32 >= 0;
    got.then(|| (length[0] as usize).min(buffer.len()))
}

fn property_u32(node: u32, name: &[u8]) -> Option<u32> {
    let mut bytes = [0u8; 4];
    getprop(node, name, &mut bytes).filter(|&n| n >= 4).and_then(|_| cell(&bytes))
}

fn walk(service: &[u8], node: u32) -> Option<u32> {
    let mut next = [0];
    (call(service, &[node], &mut next) && next[0] != 0 && next[0] != u32::MAX).then_some(next[0])
}

fn open(path: &[u8]) -> Option<u32> {
    let mut handle = [0];
    (call(b"open\0", &[physical(path.as_ptr()) as u32], &mut handle) && handle[0] != 0).then_some(handle[0])
}

fn is(node: u32, kind: &[u8]) -> bool {
    let mut bytes = [0u8; 16];
    getprop(node, b"device_type\0", &mut bytes).is_some_and(|n| bytes[..n].strip_suffix(&[0]).unwrap_or(&bytes[..n]) == kind)
}

/// Asks everything, calls `cas`, instantiates RTAS, and tells the
/// firmware to stop. Once, first thing, on the boot CPU.
///
/// # Safety
/// `entry` the client interface's entry SLOF gave in r5; nothing else
/// running; translation off.
pub unsafe fn gather(entry: u64) -> &'static Firmware {
    ENTRY.store(entry, Ordering::Relaxed);
    // SAFETY: the caller's promise: nothing else reads it yet.
    let said = unsafe { &mut *SAID.0.get() };
    let pvr: u64;
    // SAFETY: reads the processor version.
    unsafe { core::arch::asm!("mfpvr {}", out(reg) pvr, options(nomem, nostack, preserves_flags)) };
    said.pvr = pvr as u32;

    // The console: /chosen's stdout, an instance; its package's `reg`.
    if let Some(chosen) = finddevice(b"/chosen\0") {
        if let Some(stdout) = property_u32(chosen, b"stdout\0") {
            let mut package = [0];
            if call(b"instance-to-package\0", &[stdout], &mut package) && package[0] != u32::MAX {
                if let Some(reg) = property_u32(package[0], b"reg\0") {
                    said.terminal = u64::from(reg);
                }
                // Its interrupt (k171-2): the first cell of `interrupts`.
                said.terminal_interrupt = property_u32(package[0], b"interrupts\0").unwrap_or(0);
            }
        }
        if let Some(n) = getprop(chosen, b"bootargs\0", &mut said.command_line) {
            said.command_line_length = said.command_line[..n].iter().position(|&b| b == 0).unwrap_or(n);
        }
    }

    // Memory: the root's children of type "memory", their `reg` in the
    // root's cells (two and two on pseries).
    if let Some(root) = walk(b"peer\0", 0) {
        let address_cells = property_u32(root, b"#address-cells\0").unwrap_or(2) as usize;
        let size_cells = property_u32(root, b"#size-cells\0").unwrap_or(1) as usize;
        let mut node = walk(b"child\0", root);
        while let Some(this) = node {
            if is(this, b"memory") {
                let mut reg = [0u8; 128];
                let n = getprop(this, b"reg\0", &mut reg).unwrap_or(0);
                let entry = 4 * (address_cells + size_cells);
                for range in reg[..n].chunks_exact(entry) {
                    let number = |bytes: &[u8]| bytes.chunks_exact(4).fold(0u64, |value, c| value << 32 | u64::from(cell(c).unwrap_or(0)));
                    let (base, size) = (number(&range[..4 * address_cells]), number(&range[4 * address_cells..]));
                    if size != 0 && said.memory_count < MEMORY_RANGES {
                        said.memory[said.memory_count] = (base, size);
                        said.memory_count += 1;
                    }
                }
            }
            node = walk(b"peer\0", this);
        }
    }

    // The CPUs: /cpus's children of type "cpu"; the first one's timebase
    // and interrupt server.
    if let Some(cpus) = finddevice(b"/cpus\0") {
        let mut node = walk(b"child\0", cpus);
        while let Some(this) = node {
            if is(this, b"cpu") {
                let id = property_u32(this, b"reg\0").unwrap_or(0);
                let server = property_u32(this, b"ibm,ppc-interrupt-server#s\0").unwrap_or(id);
                if said.cpus == 0 {
                    said.timebase_hz = property_u32(this, b"timebase-frequency\0").map_or(0, u64::from);
                    said.server = server;
                }
                if usize::from(said.cpus) < CPUS_NAMED {
                    said.cpu_ids[usize::from(said.cpus)] = id;
                    said.cpu_servers[usize::from(said.cpus)] = server;
                }
                said.cpus += 1;
            }
            node = walk(b"peer\0", this);
        }
    }

    // The client architecture: radix, ISA 3.00, XICS (not XIVE).
    if let Some(root) = open(b"/\0") {
        let mut answers = [0u32; 2];
        let args = [physical(b"ibm,client-architecture-support\0".as_ptr()) as u32, root, physical(&raw const VECTOR) as u32];
        said.cas = if call(b"call-method\0", &args, &mut answers) { i64::from(answers[0] as i32) } else { -1 };
    }

    // RTAS, into the kernel's buffer.
    if let Some(rtas) = finddevice(b"/rtas\0") {
        let size = property_u32(rtas, b"rtas-size\0").unwrap_or(0) as usize;
        said.power_off = property_u32(rtas, b"power-off\0").unwrap_or(0);
        said.reboot = property_u32(rtas, b"system-reboot\0").unwrap_or(0);
        said.read_pci_config = property_u32(rtas, b"ibm,read-pci-config\0").unwrap_or(0);
        said.write_pci_config = property_u32(rtas, b"ibm,write-pci-config\0").unwrap_or(0);
        said.set_xive = property_u32(rtas, b"ibm,set-xive\0").unwrap_or(0);
        said.int_on = property_u32(rtas, b"ibm,int-on\0").unwrap_or(0);
        said.start_cpu = property_u32(rtas, b"start-cpu\0").unwrap_or(0);
        said.query_cpu_stopped = property_u32(rtas, b"query-cpu-stopped-state\0").unwrap_or(0);
        said.get_time_of_day = property_u32(rtas, b"get-time-of-day\0").unwrap_or(0);
        said.change_msi = property_u32(rtas, b"ibm,change-msi\0").unwrap_or(0);
        said.query_interrupt_source = property_u32(rtas, b"ibm,query-interrupt-source-number\0").unwrap_or(0);
        if size != 0 && size <= RTAS_ROOM {
            if let Some(handle) = open(b"/rtas\0") {
                let base = physical(RTAS.0.get() as *const u8);
                let mut answers = [0u32; 2];
                let args = [physical(b"instantiate-rtas\0".as_ptr()) as u32, handle, base as u32];
                if call(b"call-method\0", &args, &mut answers) && answers[0] == 0 && answers[1] != 0 {
                    said.rtas_entry = u64::from(answers[1]);
                    said.rtas_base = base;
                    said.rtas_size = size as u64;
                }
            }
        }
    }

    // The first PCI host bridge (k171-2), after `cas`: the root's first
    // child of type "pci".
    said.bridge = bridge();

    call(b"quiesce\0", &[], &mut []);
    ENTRY.store(0, Ordering::Relaxed);
    said
}

/// The first child of the root of type "pci" - spapr's host bridge -
/// and what the kernel needs of it: its BUID (`reg`), `bus-range`,
/// `ranges` (in the root's address cells) and `ibm,dma-window` (with
/// `ibm,#dma-address-cells` and `ibm,#dma-size-cells`, or the node's own
/// cell sizes if it has none).
fn bridge() -> Option<Bridge> {
    let root = walk(b"peer\0", 0)?;
    let root_cells = property_u32(root, b"#address-cells\0").unwrap_or(2) as usize;
    let mut node = walk(b"child\0", root);
    while let Some(this) = node {
        if is(this, b"pci") {
            let mut bytes = [0u8; 256];
            let n = getprop(this, b"reg\0", &mut bytes)?;
            let buid = bytes[..n.min(4 * root_cells)].chunks_exact(4).fold(0u64, |value, c| value << 32 | u64::from(cell(c).unwrap_or(0)));
            let buses = match getprop(this, b"bus-range\0", &mut bytes) {
                Some(8) => (cell(&bytes[..4]).unwrap_or(0) as u8, cell(&bytes[4..]).unwrap_or(0) as u8),
                _ => (0, 0),
            };
            let n = getprop(this, b"ranges\0", &mut bytes).unwrap_or(0);
            let (ranges, _) = phb::ranges::<PHB_RANGES>(&bytes[..n], root_cells);
            let address_cells = property_u32(this, b"ibm,#dma-address-cells\0").or_else(|| property_u32(this, b"#address-cells\0")).unwrap_or(3) as usize;
            let size_cells = property_u32(this, b"ibm,#dma-size-cells\0").or_else(|| property_u32(this, b"#size-cells\0")).unwrap_or(2) as usize;
            let n = getprop(this, b"ibm,dma-window\0", &mut bytes).unwrap_or(0);
            let dma = tce::Window::parse(&bytes[..n], address_cells, size_cells);
            return Some(Bridge { buid, buses, ranges, dma });
        }
        node = walk(b"peer\0", this);
    }
    None
}
