//! The device tree: how a machine without ACPI describes itself.
//!
//! On a PC the firmware leaves ACPI tables in memory, and the kernel
//! reads from them how many CPUs there are and where the interrupt
//! controllers sit. On most AArch64 and RISC-V machines the loader
//! instead hands the kernel one block of bytes, the "flattened device
//! tree" (often "DTB", for device tree blob): a tree of named nodes -
//! `/memory`, `/cpus/cpu@0`, a serial port - each with properties.
//!
//! # The format
//!
//! ```text
//!   header            ten numbers: sizes, and where the parts are
//!   reserved memory   pairs (address, size), ended by (0, 0)
//!   structure         the tree, as a stream of tokens
//!   strings           the property names, each ended by a zero byte
//! ```
//!
//! The structure is the tree written out in the order you would read
//! it aloud: BEGIN a node (its name follows), its PROPerties (each a
//! length, the place of its name in the strings part, and that many
//! bytes), its child nodes in the same form, END. Every token starts
//! on a multiple of four bytes.
//!
//! A property's value is only bytes. What they mean is a matter of
//! convention per property: text, a list of texts, or 32-bit numbers
//! ("cells"). The one that takes care is `reg`, a device's addresses:
//! how many cells make an address and how many a size is said by the
//! *parent* node, in `#address-cells` and `#size-cells`.
//!
//! Every number in a device tree is big-endian - most significant byte
//! first - whatever the CPU is. Hence `from_be_bytes` throughout.
//!
//! # What this reader promises
//!
//! It allocates nothing: the kernel reads the tree before it has a
//! heap. Everything it returns is a slice of the blob. And it never
//! trusts the blob: a length that runs off the end, a name with no
//! end, a tree that never closes - each is "nothing more here", not a
//! panic. The loader is not an attacker, but the address in x0 may be
//! wrong, and a kernel that crashes reading its own description says
//! nothing useful.

/// The first four bytes of every device tree.
pub const MAGIC: u32 = 0xD00D_FEED;

/// The header is ten 32-bit numbers.
pub const HEADER_SIZE: usize = 40;

/// The oldest layout this reader understands. Version 17 is what every
/// tool has written since 2005; `last_compatible` says how old a reader
/// may be and still understand the blob.
pub const VERSION: u32 = 17;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    /// The whole blob, header included.
    pub total_size: u32,
    /// Where the tree itself is, from the start of the blob.
    pub structure_offset: u32,
    pub structure_size: u32,
    /// Where the property names are kept.
    pub strings_offset: u32,
    pub strings_size: u32,
    /// Where the list of memory the kernel must leave alone is.
    pub reserved_offset: u32,
    pub version: u32,
    pub last_compatible: u32,
    /// The number of the CPU the loader started the kernel on.
    pub boot_cpu: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// The first four bytes are not `MAGIC`: this is not a device tree.
    NotADeviceTree { found: u32 },
    /// Written for a reader newer than this one.
    TooNew { last_compatible: u32 },
    /// A part lies outside the blob, or the blob is smaller than its
    /// own header.
    Inconsistent,
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Error::NotADeviceTree { found } => {
                write!(f, "not a device tree: it begins {found:#010x}, not {MAGIC:#010x}")
            }
            Error::TooNew { last_compatible } => {
                write!(f, "a device tree for readers of version {last_compatible} or later; this one is {VERSION}")
            }
            Error::Inconsistent => write!(f, "a device tree whose parts lie outside it"),
        }
    }
}

impl Header {
    /// Reads and checks a header. Nothing beyond these forty bytes is
    /// looked at; the checks are only that the numbers agree with each
    /// other.
    pub fn parse(bytes: &[u8; HEADER_SIZE]) -> Result<Header, Error> {
        // The `n`th 32-bit number of the header.
        let word = |n: usize| u32::from_be_bytes([bytes[4 * n], bytes[4 * n + 1], bytes[4 * n + 2], bytes[4 * n + 3]]);

        if word(0) != MAGIC {
            return Err(Error::NotADeviceTree { found: word(0) });
        }
        let header = Header {
            total_size: word(1),
            structure_offset: word(2),
            strings_offset: word(3),
            reserved_offset: word(4),
            version: word(5),
            last_compatible: word(6),
            boot_cpu: word(7),
            strings_size: word(8),
            structure_size: word(9),
        };
        if header.last_compatible > VERSION {
            return Err(Error::TooNew { last_compatible: header.last_compatible });
        }
        // u64, so that an offset plus a size near 4 GiB cannot wrap
        // round and look small.
        let total = u64::from(header.total_size);
        let inside = |offset: u32, size: u32| {
            u64::from(offset) >= HEADER_SIZE as u64 && u64::from(offset) + u64::from(size) <= total
        };
        if !inside(header.structure_offset, header.structure_size)
            || !inside(header.strings_offset, header.strings_size)
            || !inside(header.reserved_offset, 16)
        {
            return Err(Error::Inconsistent);
        }
        Ok(header)
    }
}


// The tokens of the structure part.
const BEGIN_NODE: u32 = 1;
const END_NODE: u32 = 2;
const PROPERTY: u32 = 3;
const NOTHING: u32 = 4;

/// Nodes deeper than this are not visited. Real trees are five or six
/// deep; the limit is what lets the reader keep, without a heap, the
/// cell sizes of every ancestor of the node it is at.
pub const DEPTH_MAX: usize = 16;

/// The 32-bit big-endian number at `offset`, if it is inside `bytes`.
fn number(bytes: &[u8], offset: usize) -> Option<u32> {
    let four = bytes.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_be_bytes([four[0], four[1], four[2], four[3]]))
}

/// The text that starts at `offset` and ends before the next zero byte.
fn text_at(bytes: &[u8], offset: usize) -> Option<&str> {
    let rest = bytes.get(offset..)?;
    let end = rest.iter().position(|&byte| byte == 0)?;
    core::str::from_utf8(&rest[..end]).ok()
}

/// Reads `cells` 32-bit numbers from the front of `value` as one
/// number, and returns it with what is left. Two cells make a 64-bit
/// number; a third or fourth (PCI uses three) would not fit, so only
/// the last two are kept.
fn take_cells(value: &[u8], cells: u32) -> Option<(u64, &[u8])> {
    let length = cells as usize * 4;
    let (front, rest) = (value.get(..length)?, value.get(length..)?);
    let mut result: u64 = 0;
    // `as_chunks` cuts a slice into arrays of a fixed length (and a
    // remainder, empty here: `length` is a multiple of four).
    for &cell in front.as_chunks::<4>().0 {
        result = result << 32 | u64::from(u32::from_be_bytes(cell));
    }
    Some((result, rest))
}

/// One step through the structure part.
enum Token<'a> {
    Begin(&'a str),
    End,
    Property(&'a str, &'a [u8]),
}

/// A device tree, checked as far as its header and held as its parts.
#[derive(Clone, Copy)]
pub struct Tree<'a> {
    pub header: Header,
    reserved: &'a [u8],
    structure: &'a [u8],
    strings: &'a [u8],
}

impl<'a> Tree<'a> {
    /// Takes a blob - at least `total_size` bytes of it - and checks
    /// its header. The tree itself is checked as it is walked.
    pub fn new(blob: &'a [u8]) -> Result<Tree<'a>, Error> {
        let first: &[u8; HEADER_SIZE] =
            blob.get(..HEADER_SIZE).and_then(|bytes| bytes.try_into().ok()).ok_or(Error::Inconsistent)?;
        let header = Header::parse(first)?;
        let blob = blob.get(..header.total_size as usize).ok_or(Error::Inconsistent)?;
        // `Header::parse` checked that each part lies inside total_size.
        let part = |offset: u32, size: u32| &blob[offset as usize..offset as usize + size as usize];
        Ok(Tree {
            header,
            reserved: &blob[header.reserved_offset as usize..],
            structure: part(header.structure_offset, header.structure_size),
            strings: part(header.strings_offset, header.strings_size),
        })
    }

    /// The next token at `*offset`, moving it past; None at the end of
    /// the tree or at anything that is not a token.
    fn token(&self, offset: &mut usize) -> Option<Token<'a>> {
        loop {
            let kind = number(self.structure, *offset)?;
            *offset += 4;
            match kind {
                BEGIN_NODE => {
                    let name = text_at(self.structure, *offset)?;
                    // The name, its zero byte, then up to a multiple of four.
                    *offset = (*offset + name.len() + 1).checked_next_multiple_of(4)?;
                    return Some(Token::Begin(name));
                }
                END_NODE => return Some(Token::End),
                PROPERTY => {
                    let length = number(self.structure, *offset)? as usize;
                    let name = text_at(self.strings, number(self.structure, *offset + 4)? as usize)?;
                    let start = *offset + 8;
                    let value = self.structure.get(start..start.checked_add(length)?)?;
                    *offset = (start + length).checked_next_multiple_of(4)?;
                    return Some(Token::Property(name, value));
                }
                NOTHING => {}
                // END (9), or rubbish: either way there is no more.
                _ => return None,
            }
        }
    }

    /// Memory the kernel must not use, as (address, size) pairs.
    pub fn reserved(&self) -> impl Iterator<Item = Range> + 'a {
        self.reserved
            .as_chunks::<16>()
            .0
            .iter()
            .map(|pair| {
                let (start, rest) = take_cells(pair, 2).unwrap_or((0, &[]));
                let (size, _) = take_cells(rest, 2).unwrap_or((0, &[]));
                Range { start, size }
            })
            .take_while(|range| range.start != 0 || range.size != 0)
    }

    /// Every node, parents before children, in the order of the blob.
    pub fn nodes(&self) -> Nodes<'a> {
        Nodes { tree: *self, offset: 0, depth: 0, cells: [(2, 1, true); DEPTH_MAX + 1], skipping: 0 }
    }

    /// The root node, "/".
    pub fn root(&self) -> Option<Node<'a>> {
        self.nodes().next()
    }

    /// The node at a path like `/cpus/cpu@0`. A step may leave out the
    /// `@address` part of a name if only one child has that name.
    ///
    /// A path that does not begin with `/` is an *alias*: a short name
    /// that the node `/aliases` gives the full path for.
    pub fn find(&self, path: &str) -> Option<Node<'a>> {
        if !path.starts_with('/') {
            let full = self.find("/aliases")?.text(path)?;
            // An alias that names another alias would loop for ever.
            return if full.starts_with('/') { self.find(full) } else { None };
        }
        let mut node = self.root()?;
        for step in path.split('/').filter(|step| !step.is_empty()) {
            node = node.children().find(|child| child.name == step || child.base_name() == step)?;
        }
        Some(node)
    }

    /// The first node that says it is, or works like, `device`.
    pub fn compatible(&self, device: &str) -> Option<Node<'a>> {
        self.nodes().find(|node| node.is_compatible(device))
    }

    /// The node with this *phandle*: a number a node is given so that
    /// others can point at it ("my clock is node 0x8000").
    pub fn by_phandle(&self, phandle: u32) -> Option<Node<'a>> {
        self.nodes().find(|node| node.number("phandle") == Some(phandle))
    }

    /// Whether `target`'s DMA sees the CPUs' caches, as the tree says
    /// it (dt-coherent-1, K206's rest): the nearest of the node itself
    /// and the nodes above it that says "dma-coherent" (true) or
    /// "dma-noncoherent" (false) - the devicetree specification lets a
    /// bus say it once for all its children, and Linux reads it so
    /// (`of_dma_is_coherent`: up from the device, "dma-coherent" looked
    /// for first). None if no node on the way says either: the caller
    /// picks the architecture's default. (QEMU's `virt` says it on the
    /// root as well as on each device: a test that wants a device not
    /// coherent must take both away - aarch64-test, aarch64-pci-test.sh
    /// and net-test.sh do.)
    ///
    /// One walk from the root to `target`, keeping for each depth what
    /// the nearest node above said: nodes come in order, each after its
    /// parent, so `said[depth - 1]` is always its own parent's answer.
    /// A node deeper than DEPTH_MAX is not met by the walk; its own
    /// properties are all there is to go by.
    pub fn dma_coherent(&self, target: &Node<'a>) -> Option<bool> {
        let mut said: [Option<bool>; DEPTH_MAX + 1] = [None; DEPTH_MAX + 1];
        for node in self.nodes() {
            let above = node.depth.checked_sub(1).and_then(|parent| said.get(parent).copied().flatten());
            let here = node.own_dma_coherent().or(above);
            if let Some(slot) = said.get_mut(node.depth) {
                *slot = here;
            }
            if node.offset == target.offset {
                return here;
            }
        }
        target.own_dma_coherent()
    }
}

/// Some memory, or a device's registers: where, and how much.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Range {
    pub start: u64,
    pub size: u64,
}

/// One node of the tree.
#[derive(Clone, Copy)]
pub struct Node<'a> {
    tree: Tree<'a>,
    /// As written: `memory@40000000`. The root's name is empty.
    pub name: &'a str,
    /// How many nodes are above this one; 0 for the root.
    pub depth: usize,
    /// Where in the structure this node's properties begin.
    offset: usize,
    /// How this node's own `reg` is to be read: its parent's
    /// `#address-cells` and `#size-cells`.
    address_cells: u32,
    size_cells: u32,
    /// Whether an address in `reg` is one the CPU can use as it
    /// stands. A bus can number its devices its own way and say, in
    /// `ranges`, how its numbers turn into its parent's; an empty
    /// `ranges` means "the same". This is true if every bus above the
    /// node says "the same". (Turning the numbers is not done yet.)
    pub direct: bool,
}

impl<'a> Node<'a> {
    /// What this node says of its own DMA, alone: Some(true) for
    /// "dma-coherent", Some(false) for "dma-noncoherent", None for
    /// neither - Tree::dma_coherent asks the nodes above. Both written:
    /// "dma-coherent" wins, as Linux looks for it first.
    fn own_dma_coherent(&self) -> Option<bool> {
        if self.property("dma-coherent").is_some() {
            Some(true)
        } else if self.property("dma-noncoherent").is_some() {
            Some(false)
        } else {
            None
        }
    }

    /// The name without its `@address` part: `memory`.
    pub fn base_name(&self) -> &'a str {
        self.name.split('@').next().unwrap_or(self.name)
    }

    /// This node's properties, in the order written.
    pub fn properties(&self) -> impl Iterator<Item = (&'a str, &'a [u8])> + 'a {
        let tree = self.tree;
        let mut offset = self.offset;
        // Properties come before child nodes: the first token that is
        // not a property ends them.
        core::iter::from_fn(move || match tree.token(&mut offset)? {
            Token::Property(name, value) => Some((name, value)),
            _ => None,
        })
    }

    /// The bytes of one property.
    pub fn property(&self, name: &str) -> Option<&'a [u8]> {
        self.properties().find(|&(found, _)| found == name).map(|(_, value)| value)
    }

    /// A property that is one 32-bit number.
    pub fn number(&self, name: &str) -> Option<u32> {
        match self.property(name)? {
            value if value.len() == 4 => number(value, 0),
            _ => None,
        }
    }

    /// A property that is a list of 32-bit numbers.
    pub fn numbers(&self, name: &str) -> impl Iterator<Item = u32> + 'a {
        self.property(name)
            .unwrap_or(&[])
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&cell| u32::from_be_bytes(cell))
    }

    /// A property that is text - or the first, if it is a list of texts.
    pub fn text(&self, name: &str) -> Option<&'a str> {
        self.texts(name).next()
    }

    /// A property that is a list of texts, each ended by a zero byte.
    pub fn texts(&self, name: &str) -> impl Iterator<Item = &'a str> + 'a {
        // Text ends with a zero byte: a value without one (an empty
        // property, or numbers) holds no texts at all. The zero is
        // taken off first, or splitting at zeroes would find an empty
        // text after the last one.
        let value = self.property(name).and_then(|value| value.strip_suffix(&[0]));
        value.into_iter().flat_map(|value| value.split(|&byte| byte == 0)).filter_map(|text| core::str::from_utf8(text).ok())
    }

    /// Whether the node is to be used. A node can be in the tree and
    /// say that it is not: a board's tree often lists every device the
    /// chip has, with those not wired up marked "disabled".
    pub fn enabled(&self) -> bool {
        matches!(self.text("status"), None | Some("okay") | Some("ok"))
    }

    /// Whether the node's `compatible` list names `device`. The list
    /// runs from the exact part to more general ones it can be driven
    /// as: "arm,pl011" then "arm,primecell".
    pub fn is_compatible(&self, device: &str) -> bool {
        self.texts("compatible").any(|name| name == device)
    }

    /// The node's addresses: (address, size) pairs from `reg`, read
    /// with the parent's cell counts.
    pub fn reg(&self) -> impl Iterator<Item = Range> + 'a {
        let (address_cells, size_cells) = (self.address_cells, self.size_cells);
        let mut rest = self.property("reg").unwrap_or(&[]);
        core::iter::from_fn(move || {
            if rest.is_empty() {
                return None;
            }
            let (start, after) = take_cells(rest, address_cells)?;
            let (size, after) = take_cells(after, size_cells)?;
            rest = after;
            Some(Range { start, size })
        })
    }

    /// The nodes directly inside this one.
    pub fn children(&self) -> impl Iterator<Item = Node<'a>> + 'a {
        let depth = self.depth + 1;
        // A walk of everything, begun at this node's first token with
        // this node as the context: it yields this node's descendants
        // and stops when the node closes.
        let mut cells = [(2, 1, true); DEPTH_MAX + 1];
        if depth <= DEPTH_MAX {
            cells[depth] = self.own_cells();
        }
        let walk = Nodes { tree: self.tree, offset: self.offset, depth, cells, skipping: 0 };
        walk.take_while(move |node| node.depth >= depth).filter(move |node| node.depth == depth)
    }

    /// What this node says of its children's `reg`: `#address-cells`
    /// (2 if it does not say), `#size-cells` (1), and whether their
    /// addresses are the CPU's own.
    fn own_cells(&self) -> (u32, u32, bool) {
        let ranges_are_empty = self.property("ranges").is_some_and(|ranges| ranges.is_empty());
        // The root has no bus above it: its children's addresses are
        // the CPU's whatever it says.
        let direct = self.direct && (self.depth == 0 || ranges_are_empty);
        (self.number("#address-cells").unwrap_or(2), self.number("#size-cells").unwrap_or(1), direct)
    }
}

/// The walk behind `Tree::nodes`.
pub struct Nodes<'a> {
    tree: Tree<'a>,
    offset: usize,
    /// The depth the next node met will have.
    depth: usize,
    /// For each depth: how nodes at that depth read their `reg`, as
    /// their parent said (address cells, size cells, direct).
    cells: [(u32, u32, bool); DEPTH_MAX + 1],
    /// How many levels below `DEPTH_MAX` the walk is, visiting nothing.
    skipping: usize,
}

impl<'a> Iterator for Nodes<'a> {
    type Item = Node<'a>;

    fn next(&mut self) -> Option<Node<'a>> {
        loop {
            match self.tree.token(&mut self.offset)? {
                Token::Property(..) => {}
                Token::End => {
                    if self.skipping > 0 {
                        self.skipping -= 1;
                    } else {
                        // The node the walk began in has closed.
                        self.depth = self.depth.checked_sub(1)?;
                    }
                }
                Token::Begin(_) if self.depth > DEPTH_MAX || self.skipping > 0 => self.skipping += 1,
                Token::Begin(name) => {
                    let (address_cells, size_cells, direct) = self.cells[self.depth];
                    let node =
                        Node { tree: self.tree, name, depth: self.depth, offset: self.offset, address_cells, size_cells, direct };
                    self.depth += 1;
                    if self.depth <= DEPTH_MAX {
                        self.cells[self.depth] = node.own_cells();
                    }
                    return Some(node);
                }
            }
        }
    }
}

/// What the kernel wants to know about the machine before it can do
/// anything else, gathered from the tree in one pass. Fixed-size, like
/// everything here: it is read before there is a heap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Machine<'a> {
    /// The board's name for itself.
    pub model: Option<&'a str>,
    /// Where memory is. `memory_count` may exceed the array: the rest
    /// were found and not kept.
    pub memory: [Range; Machine::MEMORY_MAX],
    pub memory_count: usize,
    /// Each kept memory range's `numa-node-id` (K256), by its place in
    /// `memory`: None where the node does not say (Linux's binding,
    /// `numa.txt`).
    pub memory_nodes: [Option<u32>; Machine::MEMORY_MAX],
    /// Memory that is there but is not the kernel's to use: the
    /// blob's own reserved list, and what the `/reserved-memory` node
    /// gives an address to. Counted past the array like `memory`.
    pub reserved: [Range; Machine::RESERVED_MAX],
    pub reserved_count: usize,
    /// Each CPU's identifier (what its `MPIDR_EL1` register reads).
    pub cpus: CpuIds,
    pub cpu_count: usize,
    /// Each CPU's `capacity-dmips-mhz` (K255), by its place in `cpus`:
    /// how much work it does per MHz, relative to the others - the big
    /// cores of a big.LITTLE machine give the largest number. None
    /// where the CPU's node does not say (Linux's binding,
    /// `cpu/cpu-capacity.txt`; read by `topology::efficiency_by_capacity`).
    pub capacities: CpuCapacities,
    /// Each kept CPU's `numa-node-id` (K256), by its place in `cpus`;
    /// None where its node does not say. (The capacities' array type:
    /// an Option<u32> for each CPU.)
    pub cpu_nodes: CpuCapacities,
    pub serial: Option<Serial>,
    pub interrupt_controller: Option<InterruptController>,
    /// The interrupt numbers of the CPU's four timers, in the tree's
    /// order: secure, physical, virtual, hypervisor.
    pub timer_interrupts: [Option<u32>; 4],
    /// How to ask the firmware to start a CPU or switch the machine
    /// off (the "PSCI" calls).
    pub firmware_call: Option<FirmwareCall>,
    /// The places a virtio device may be. Counted past the array like
    /// `memory`.
    pub virtio: [DeviceSlot; Machine::VIRTIO_MAX],
    pub virtio_count: usize,
    /// The real-time clock's registers, if the machine has a PL031
    /// ("arm,pl031"): its first register counts seconds since 1970.
    pub rtc: Option<Range>,
    /// A PCI Express bus reached through ECAM (K167), if the tree has
    /// one: "pci-host-ecam-generic", QEMU's `virt` and many boards.
    pub pci: Option<PciHost>,
    /// The GICv2m frame that turns a device's message (MSI) into a
    /// shared interrupt (K167), if there is one.
    pub msi_frame: Option<Range>,
    /// GICv3's Interrupt Translation Service (K207), if there is one:
    /// it turns a device's message into an LPI, as the v2m frame does
    /// for GICv2. QEMU's `virt` with `gic-version=3` has one.
    pub its: Option<Range>,
    /// ARM's IOMMU, an SMMUv3 ("arm,smmu-v3", K221), if there is one:
    /// QEMU's `virt` with `iommu=smmuv3` puts one before its PCI bus.
    pub smmu: Option<Range>,
    /// ARM's SBSA generic watchdog ("arm,sbsa-gwdt", K223): its control
    /// frame, then its refresh frame - the binding's order, as Linux's
    /// `sbsa_gwdt` reads them. QEMU's `sbsa-ref` has one; `virt` has not.
    pub sbsa_watchdog: Option<(Range, Range)>,
    pub nodes: usize,
    pub deepest: usize,
    /// What only a RISC-V machine's tree says (K169): its timer's rate,
    /// its interrupt controller (a PLIC), its CPUs' extensions.
    pub riscv: Riscv,
    /// What only a LoongArch machine's tree says (K170, k170-loong-1):
    /// the controller its devices' lines come in through.
    pub loongarch: LoongArch,
    /// The command line (`/chosen`, `bootargs`): what the loader's menu
    /// chose (K133), or QEMU's `-append`. Copied, not borrowed: init is
    /// told it after the tree's memory may be another's.
    pub command_line: CommandLine,
}

/// A command line, up to `abi::COMMAND_LINE_MAX` bytes of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandLine {
    bytes: [u8; abi::COMMAND_LINE_MAX],
    length: usize,
}

impl Default for CommandLine {
    fn default() -> CommandLine {
        CommandLine { bytes: [0; abi::COMMAND_LINE_MAX], length: 0 }
    }
}

impl CommandLine {
    /// `text`, cut to what fits - at a character's edge.
    pub fn new(text: &str) -> CommandLine {
        let mut length = text.len().min(abi::COMMAND_LINE_MAX);
        while !text.is_char_boundary(length) {
            length -= 1;
        }
        let mut line = CommandLine::default();
        line.bytes[..length].copy_from_slice(&text.as_bytes()[..length]);
        line.length = length;
        line
    }

    /// The line; None if there is none, or it is empty.
    pub fn get(&self) -> Option<&str> {
        core::str::from_utf8(&self.bytes[..self.length]).ok().filter(|line| !line.is_empty())
    }
}

/// The CPU identifiers the tree lists, as many as the kernel can run
/// (`smp::MAX_CPUS`). An array of its own type only because `Default`
/// is not there for arrays longer than 32.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuIds(pub [u64; Machine::CPUS_MAX]);

impl Default for CpuIds {
    fn default() -> CpuIds {
        CpuIds([0; Machine::CPUS_MAX])
    }
}

/// The CPUs' capacities, by place in `CpuIds` - an array of its own type
/// for the same reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuCapacities(pub [Option<u32>; Machine::CPUS_MAX]);

impl Default for CpuCapacities {
    fn default() -> CpuCapacities {
        CpuCapacities([None; Machine::CPUS_MAX])
    }
}

/// A place where a virtio device may be found ("virtio,mmio"): a few
/// registers in memory, and an interrupt. The tree only says the place
/// exists; whether a device is in it, and which kind, the registers
/// themselves say (the `virtio` crate).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DeviceSlot {
    pub registers: Range,
    /// Its interrupt, in the interrupt controller's own numbering.
    pub interrupt: Option<u32>,
    /// How the interrupt is signalled: by a change of the line (an
    /// "edge") or by the line being held (a "level").
    pub edge: bool,
    /// Whether its DMA sees the CPUs' caches ("dma-coherent", K164;
    /// unsaid, the architecture's default - `Machine::read`).
    pub coherent: bool,
    /// Whether the tree says it does not ("dma-noncoherent", its own or
    /// above; k225-rest-2): neither said is the CPU's default, which on
    /// RISC-V is coherent.
    pub noncoherent: bool,
}

/// One entry of an `interrupts` property as Arm's interrupt controller
/// defines it - three numbers: the kind (1 = private to each CPU, 0 =
/// shared), a number within that kind, and flags. Returns the
/// controller's own number for it - private interrupts are 16 to 31,
/// shared ones follow from 32 - and whether it is edge-triggered
/// (flags 1 and 2; 4 and 8 are levels).
///
/// None for a number the controller cannot have: it numbers interrupts
/// below 1020, so a private one must be under 16 and a shared one under
/// 988. Unchecked, `number + 32` for a number near 2^32 wrapped round
/// in the kernel's build to a small, wrong interrupt - silently (K196,
/// found by `ci`'s fuzzing, entry 162; journal entry 260).
pub fn gic_interrupt(kind: u32, number: u32, flags: u32) -> Option<(u32, bool)> {
    let (base, count) = if kind == 1 { (16, 16) } else { (32, 1020 - 32) };
    (number < count).then(|| (number + base, flags & 0b11 != 0))
}

/// A device node's interrupt, as `gic_interrupt` gives it: three cells
/// under a GIC; one under a RISC-V PLIC, whose lines are counted from 1
/// and, on the machines this kernel knows, raised as levels; two under
/// a RISC-V APLIC (rv-aia-1) - the source, from 1, and its kind as
/// Linux numbers them (1 and 2 edges, 4 and 8 levels).
fn node_interrupt(node: &Node<'_>) -> Option<(u32, bool)> {
    let mut numbers = node.numbers("interrupts");
    match (numbers.next(), numbers.next(), numbers.next()) {
        (Some(kind), Some(number), Some(flags)) => gic_interrupt(kind, number, flags),
        (Some(line), Some(flags), None) if line != 0 => Some((line, flags & 0b11 != 0)),
        (Some(line), None, None) if line != 0 => Some((line, false)),
        _ => None,
    }
}

/// A 16550-compatible serial port, by any of the names trees give one.
fn is_ns16550(node: &Node<'_>) -> bool {
    ["ns16550a", "ns16550", "ns16450", "snps,dw-apb-uart"].iter().any(|name| node.is_compatible(name))
}

/// A serial port: a PL011, or a 16550.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Serial {
    pub registers: Range,
    /// The clock it divides down to make the baud rate.
    pub clock_hz: Option<u32>,
    /// Whether the tree named it as the console (`/chosen`,
    /// `stdout-path`), or it was just the first one found.
    pub chosen: bool,
    /// Its interrupt, in the interrupt controller's own numbering, and
    /// whether it is signalled by an edge (else by a level) - as for a
    /// `DeviceSlot`. None if the tree does not give one.
    pub interrupt: Option<(u32, bool)>,
    /// A 16550-compatible port ("ns16550a", RISC-V's `virt`), not a
    /// PL011.
    pub ns16550: bool,
}

/// A PCI Express host bridge (K167): its configuration space, a MiB a
/// bus (ECAM), and the windows of the CPU's addresses its devices'
/// registers may be put in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PciHost {
    pub ecam: Range,
    pub first_bus: u8,
    pub last_bus: u8,
    pub windows: [PciWindow; PciHost::WINDOWS_MAX],
    pub window_count: usize,
    /// Whether its devices' memory accesses see the CPUs' caches
    /// ("dma-coherent"; unsaid, the architecture's default -
    /// `Machine::read`): if not, a driver must clean and invalidate
    /// them around DMA (K164).
    pub coherent: bool,
    /// Whether the tree says they do not ("dma-noncoherent";
    /// k225-rest-2): neither said is the CPU's default.
    pub noncoherent: bool,
    /// `msi-map`: which ID the ITS is told a device's messages come
    /// from, by its requester ID (bus, device, function). Each entry is
    /// (first requester ID, first device ID, how many). With none, the
    /// two are the same (the binding's default, and QEMU's map).
    pub msi_map: [(u32, u32, u32); PciHost::MSI_MAP_MAX],
    pub msi_map_count: usize,
    /// `iommu-map`: the stream ID the SMMU is told a device's DMA comes
    /// from, by requester ID - the same shape as `msi_map` (K221). With
    /// none, but an IOMMU, the two are the same.
    pub iommu_map: [(u32, u32, u32); PciHost::MSI_MAP_MAX],
    pub iommu_map_count: usize,
}

impl PciHost {
    pub const WINDOWS_MAX: usize = 4;
    pub const MSI_MAP_MAX: usize = 4;

    /// The device ID the ITS knows a device by, whose requester ID is
    /// `requester`. None if the tree has a map and it is not in it: the
    /// device's messages go nowhere, so it must not be given any.
    pub fn device_id(&self, requester: u16) -> Option<u32> {
        let map = &self.msi_map[..self.msi_map_count.min(PciHost::MSI_MAP_MAX)];
        if map.is_empty() {
            return Some(u32::from(requester));
        }
        let requester = u32::from(requester);
        map.iter()
            .find(|&&(first, _, count)| requester >= first && requester - first < count)
            .map(|&(first, device, _)| device + (requester - first))
    }

    /// The windows kept.
    pub fn windows(&self) -> &[PciWindow] {
        &self.windows[..self.window_count.min(PciHost::WINDOWS_MAX)]
    }

    /// The msi-map entries kept.
    pub fn msi_map(&self) -> &[(u32, u32, u32)] {
        &self.msi_map[..self.msi_map_count.min(PciHost::MSI_MAP_MAX)]
    }

    /// The iommu-map entries kept.
    pub fn iommu_map(&self) -> &[(u32, u32, u32)] {
        &self.iommu_map[..self.iommu_map_count.min(PciHost::MSI_MAP_MAX)]
    }
}

/// One window of a host bridge's `ranges`: addresses `pci..pci + size`
/// on the bus are the CPU's `cpu..cpu + size`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PciWindow {
    pub space: PciSpace,
    pub prefetchable: bool,
    pub pci: u64,
    pub cpu: u64,
    pub size: u64,
}

/// What a window holds: the bus's port numbers, or memory below or
/// above 4 GiB.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PciSpace {
    #[default]
    Io,
    Memory32,
    Memory64,
}

/// Arm's "generic interrupt controller".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InterruptController {
    /// 2 or 3. They are set up differently.
    pub version: u8,
    /// The part shared by all CPUs.
    pub distributor: Range,
    /// The per-CPU part: in version 2 the "CPU interface", in version
    /// 3 the "redistributors".
    pub per_cpu: Range,
}

/// What a LoongArch machine's tree says that no other's does (K170).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LoongArch {
    /// The bridge chip's interrupt controller ("loongson,pch-pic-1.0",
    /// Loongson's 7A and QEMU `virt`'s): up to 64 device lines (its ID
    /// register says; `virt` has 32), each sent on as a vector of the
    /// CPU's EIOINTC (which is reached through the IOCSRs, not a range
    /// of the tree). The devices' `interrupts` are its line numbers.
    pub pch_pic: Option<PchPic>,
}

/// A PCH-PIC: its registers, and the first EIOINTC vector its lines
/// are sent as (`loongson,pic-base-vec`; line n is that plus n).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PchPic {
    pub registers: Range,
    pub base_vector: u32,
}

/// What a RISC-V machine's tree says that no other's does (K169).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Riscv {
    /// How fast the `time` counter counts (`/cpus`, `timebase-frequency`):
    /// 10 MHz on QEMU's `virt`.
    pub timebase_hz: Option<u64>,
    /// The platform-level interrupt controller ("riscv,plic0").
    pub plic: Option<Plic>,
    /// The first CPU has Sstc: its own timer compare register
    /// (`stimecmp`), so the timer is set without asking the firmware.
    pub sstc: bool,
    /// The first CPU has Svpbmt: page-table entries say what kind of
    /// memory a page is (a device's, not cached). Without it those bits
    /// must be zero, and the platform decides by address.
    pub svpbmt: bool,
    /// The first CPU has Zicbom - cache-block cleaning and flushing
    /// (`cbo.clean`, `cbo.flush`), how a driver's memory is made to
    /// agree with a device that does not see the caches (K206) - and
    /// the tree gives its block size (`riscv,cbom-block-size`, a power
    /// of two): that size in bytes; 0 without either.
    pub cbom_block: u32,
    /// The first CPU has Svadu (the hart sets A and D itself) and Svade
    /// (it faults instead): with Svadu alone, reclaim reads A
    /// (`memory::clock::riscv_hardware_accessed`, reclaim-recency-1).
    pub svadu: bool,
    pub svade: bool,
    /// The first CPU has Ssaia: the supervisor's CSRs for the AIA
    /// (`siselect`, `sireg`, `stopei`), without which an IMSIC cannot be
    /// driven (rv-aia-1).
    pub ssaia: bool,
    /// The first CPU's `mmu-type`, as the deepest paging mode the kernel
    /// would use (`riscv,sv57` counts as Sv48): for the boot's log and as
    /// a cross-check of entry.rs's probe, which decides (k169-sv39-1).
    pub mmu: Option<crate::riscv64::Mode>,
    /// SiFive's test device ("sifive,test0"), QEMU `virt`'s way to switch
    /// the machine off or reset it when the firmware's is not used.
    pub test_device: Option<Range>,
    /// The Goldfish real-time clock ("google,goldfish-rtc"): nanoseconds
    /// since 1970 in two 32-bit registers.
    pub rtc: Option<Range>,
    /// The AIA (rv-aia-1), where the machine has one instead of a PLIC:
    /// the supervisor-level IMSIC, and the APLIC that sends to it.
    pub imsic: Option<Imsic>,
    pub aplic: Option<Aplic>,
    /// RISC-V's IOMMU on the system bus ("riscv,iommu", rv-iommu-1):
    /// QEMU's `virt,iommu-sys=on` puts one before its PCI bus, which
    /// names it in its `iommu-map`.
    pub iommu: Option<Range>,
    /// RISC-V's IOMMU as a PCI function ("riscv,pci-iommu", rv-iommu-2):
    /// QEMU's `-device riscv-iommu-pci` names it with a child of the PCI
    /// host, whose `reg` is the function's own address (bus, device and
    /// function in bits 23-8 of its first cell, as every PCI node's) -
    /// its requester ID. Its registers are its BAR 0, which the kernel
    /// places itself; the host's `iommu-map` leaves its own ID out.
    pub pci_iommu: Option<u16>,
}

/// A RISC-V IMSIC at supervisor level (`riscv,imsics` whose
/// `interrupts-extended` raise cause 9): a file per hart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Imsic {
    pub files: crate::riscv64::aia::Files,
    /// How many identities each file has (`riscv,num-ids`), from 1.
    pub ids: u32,
    /// Each CPU's file, by the CPU's place in `Machine::cpus`: the index
    /// of its pair in `interrupts-extended`. `NO_FILE` where none.
    pub per_cpu: [u16; Machine::CPUS_MAX],
    /// Its phandle, which the APLIC and PCI's `msi-parent` name.
    pub phandle: u32,
}

impl Imsic {
    pub const NO_FILE: u16 = u16::MAX;

    /// The file of the CPU at `index` in `Machine::cpus`.
    pub fn file(&self, index: usize) -> Option<u32> {
        self.per_cpu.get(index).filter(|&&file| file != Imsic::NO_FILE).map(|&file| u32::from(file))
    }
}

/// A RISC-V APLIC that delivers to the supervisor IMSIC (its
/// `msi-parent`): the domain the kernel owns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Aplic {
    pub registers: Range,
    /// `riscv,num-sources`: sources 1 to this.
    pub sources: u32,
}

/// A RISC-V platform-level interrupt controller: one register block
/// for every device line and every "context" - a CPU in one privilege
/// mode - that may take them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Plic {
    pub registers: Range,
    /// How many device lines it has (`riscv,ndev`); line 0 is no line.
    pub sources: u32,
    /// Each CPU's supervisor-mode context, by the CPU's place in
    /// `Machine::cpus`: the index of its pair in `interrupts-extended`
    /// whose cause is 9 (a supervisor external interrupt). `NO_CONTEXT`
    /// where the tree gives none.
    pub contexts: [u16; Machine::CPUS_MAX],
}

impl Plic {
    pub const NO_CONTEXT: u16 = u16::MAX;

    /// The supervisor context of the CPU at `index` in `Machine::cpus`.
    pub fn context(&self, index: usize) -> Option<u32> {
        self.contexts.get(index).filter(|&&context| context != Plic::NO_CONTEXT).map(|&context| u32::from(context))
    }
}

/// The instruction that reaches the firmware: `hvc` calls exception
/// level 2, `smc` level 3.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirmwareCall {
    Hvc,
    Smc,
}

impl<'a> Machine<'a> {
    pub const MEMORY_MAX: usize = 8;
    pub const RESERVED_MAX: usize = 16;
    /// As many as the kernel runs: when this was 16 and `MAX_CPUS` was
    /// raised to 256 (K74), a 20-CPU machine still ran 16 and said
    /// "4 more than the 256" (`aarch64-test`'s smp20 boot).
    pub const CPUS_MAX: usize = crate::smp::MAX_CPUS;
    pub const VIRTIO_MAX: usize = 32;

    pub fn read(tree: &Tree<'a>) -> Machine<'a> {
        let mut machine = Machine { model: tree.root().and_then(|root| root.text("model")), ..Machine::default() };
        // RISC-V: each CPU's own interrupt controller (its phandle, and
        // the CPU's place in `cpus`), and the PLIC's node, read after
        // the pass - the CPUs may come after it.
        let mut cpu_intcs = [(0u32, 0usize); Machine::CPUS_MAX];
        let mut cpu_intc_count = 0;
        let mut plic_node = None;
        let mut imsic_nodes: [Option<Node<'a>>; 4] = [None, None, None, None];
        let mut imsic_count = 0;
        let mut aplic_nodes: [Option<Node<'a>>; 4] = [None, None, None, None];
        let mut aplic_count = 0;
        // A device whose tree says nothing of its DMA and the caches
        // (no "dma-coherent" or "dma-noncoherent" on it or a bus above
        // it): on RISC-V it sees the caches - the devicetree
        // specification's "dma-noncoherent" exists for that architecture's
        // boards that do not, and Linux takes RISC-V's devices as coherent
        // unless told (ARCH_DMA_DEFAULT_COHERENT); QEMU's `virt` says it
        // on its PCI bridge only, not on the virtio devices. Elsewhere
        // (AArch64) not coherent, the safe default (k206-1).
        let default_coherent = tree.nodes().any(|node| node.text("device_type") == Some("cpu") && node.is_compatible("riscv"));

        for node in tree.nodes() {
            machine.nodes += 1;
            machine.deepest = machine.deepest.max(node.depth);
            if !node.enabled() {
                continue;
            }
            match node.text("device_type") {
                Some("memory") if node.direct => {
                    for range in node.reg().filter(|range| range.size > 0) {
                        if let Some(slot) = machine.memory.get_mut(machine.memory_count) {
                            *slot = range;
                            machine.memory_nodes[machine.memory_count] = node.number("numa-node-id");
                        }
                        machine.memory_count += 1;
                    }
                }
                Some("cpu") => {
                    if let Some(id) = node.reg().next() {
                        if let Some(slot) = machine.cpus.0.get_mut(machine.cpu_count) {
                            *slot = id.start;
                            machine.capacities.0[machine.cpu_count] = node.number("capacity-dmips-mhz");
                            machine.cpu_nodes.0[machine.cpu_count] = node.number("numa-node-id");
                        }
                        machine.cpu_count += 1;
                    }
                }
                _ => {}
            }

            if machine.interrupt_controller.is_none() && node.direct {
                let version = if node.is_compatible("arm,gic-v3") {
                    Some(3)
                } else if ["arm,cortex-a15-gic", "arm,gic-400", "arm,cortex-a9-gic"].iter().any(|name| node.is_compatible(name)) {
                    Some(2)
                } else {
                    None
                };
                let mut reg = node.reg();
                if let (Some(version), Some(distributor), Some(per_cpu)) = (version, reg.next(), reg.next()) {
                    machine.interrupt_controller = Some(InterruptController { version, distributor, per_cpu });
                }
            }

            // ARMv7-A's generic timer (k175-armv7-1) is the same four
            // interrupts under its own name.
            if node.is_compatible("arm,armv8-timer") || node.is_compatible("arm,armv7-timer") {
                let mut numbers = node.numbers("interrupts");
                for slot in &mut machine.timer_interrupts {
                    let (Some(kind), Some(number), Some(flags)) = (numbers.next(), numbers.next(), numbers.next()) else {
                        break;
                    };
                    *slot = gic_interrupt(kind, number, flags).map(|(interrupt, _)| interrupt);
                }
            }

            if node.is_compatible("virtio,mmio") && node.direct {
                if let Some(registers) = node.reg().next().filter(|range| range.size > 0) {
                    let (interrupt, edge) = match node_interrupt(&node) {
                        Some((interrupt, edge)) => (Some(interrupt), edge),
                        None => (None, false),
                    };
                    if let Some(slot) = machine.virtio.get_mut(machine.virtio_count) {
                        // As the tree says it, the node or a bus above it
                        // (dt-coherent-1); not said: the architecture's
                        // default (`default_coherent`, k206-1). And
                        // whether it said "dma-noncoherent" (k225-rest-2).
                        let said = tree.dma_coherent(&node);
                        *slot = DeviceSlot { registers, interrupt, edge, coherent: said.unwrap_or(default_coherent), noncoherent: said == Some(false) };
                    }
                    machine.virtio_count += 1;
                }
            }

            if node.is_compatible("pci-host-ecam-generic") && machine.pci.is_none() {
                machine.pci = Machine::pci_host(tree, &node, default_coherent);
            }

            if node.is_compatible("arm,gic-v2m-frame") && machine.msi_frame.is_none() {
                machine.msi_frame = node.reg().next().filter(|range| range.size > 0);
            }

            if node.is_compatible("arm,smmu-v3") && machine.smmu.is_none() {
                machine.smmu = node.reg().next().filter(|range| range.size > 0);
            }

            if node.is_compatible("riscv,iommu") && machine.riscv.iommu.is_none() {
                machine.riscv.iommu = node.reg().next().filter(|range| range.size > 0);
            }

            if node.is_compatible("riscv,pci-iommu") && machine.riscv.pci_iommu.is_none() {
                machine.riscv.pci_iommu = node.numbers("reg").next().map(|high| (high >> 8) as u16);
            }

            if node.is_compatible("arm,gic-v3-its") && machine.its.is_none() {
                machine.its = node.reg().next().filter(|range| range.size > 0);
            }

            if node.is_compatible("arm,sbsa-gwdt") && node.direct && machine.sbsa_watchdog.is_none() {
                let mut frames = node.reg().filter(|range| range.size > 0);
                if let (Some(control), Some(refresh)) = (frames.next(), frames.next()) {
                    machine.sbsa_watchdog = Some((control, refresh));
                }
            }

            if node.is_compatible("arm,pl031") && node.direct && machine.rtc.is_none() {
                machine.rtc = node.reg().next().filter(|range| range.size > 0);
            }

            // RISC-V (K169). A CPU's own interrupt controller, a child of
            // its node: which CPU a PLIC context belongs to is said by
            // pointing at it.
            if node.is_compatible("riscv,cpu-intc") {
                if let (Some(phandle), Some(index)) = (node.number("phandle"), machine.cpu_count.checked_sub(1)) {
                    if let Some(slot) = cpu_intcs.get_mut(cpu_intc_count) {
                        *slot = (phandle, index);
                        cpu_intc_count += 1;
                    }
                }
            }
            if node.text("device_type") == Some("cpu") && node.is_compatible("riscv") && machine.cpu_count == 1 {
                let has = |extension: &str| {
                    node.texts("riscv,isa-extensions").any(|name| name == extension)
                        || node.text("riscv,isa").is_some_and(|isa| isa.split('_').skip(1).any(|name| name == extension))
                };
                machine.riscv.sstc = has("sstc");
                machine.riscv.svpbmt = has("svpbmt");
                // The block size is the CPU node's (or `cpus`', which
                // some trees use for all of them): a CPU said to have
                // Zicbom without a usable size cannot use it.
                let block = node.number("riscv,cbom-block-size").or_else(|| tree.find("/cpus").and_then(|cpus| cpus.number("riscv,cbom-block-size")));
                machine.riscv.cbom_block = if has("zicbom") { crate::riscv64::cbom::block_size(block).unwrap_or(0) } else { 0 };
                machine.riscv.ssaia = has("ssaia");
                machine.riscv.svadu = has("svadu");
                machine.riscv.svade = has("svade");
                machine.riscv.mmu = node.text("mmu-type").and_then(|name| crate::riscv64::Mode::from_mmu_type(name.as_bytes()));
            }
            if node.name == "cpus" || node.name.starts_with("cpus@") {
                if let Some(hz) = node.number("timebase-frequency") {
                    machine.riscv.timebase_hz = Some(u64::from(hz));
                }
            }
            if (node.is_compatible("riscv,plic0") || node.is_compatible("sifive,plic-1.0.0")) && node.direct && plic_node.is_none() {
                plic_node = Some(node);
            }
            // The AIA (rv-aia-1): IMSICs and APLICs, at both privilege
            // levels; which are the supervisor's is decided after the
            // pass, when every CPU's controller is known.
            if node.is_compatible("riscv,imsics") && node.direct {
                if let Some(slot) = imsic_nodes.get_mut(imsic_count) {
                    *slot = Some(node);
                    imsic_count += 1;
                }
            }
            if node.is_compatible("riscv,aplic") && node.direct {
                if let Some(slot) = aplic_nodes.get_mut(aplic_count) {
                    *slot = Some(node);
                    aplic_count += 1;
                }
            }
            if node.is_compatible("sifive,test0") && node.direct && machine.riscv.test_device.is_none() {
                machine.riscv.test_device = node.reg().next().filter(|range| range.size > 0);
            }
            if node.is_compatible("google,goldfish-rtc") && node.direct && machine.riscv.rtc.is_none() {
                machine.riscv.rtc = node.reg().next().filter(|range| range.size > 0);
            }
            if node.is_compatible("loongson,pch-pic-1.0") && node.direct && machine.loongarch.pch_pic.is_none() {
                machine.loongarch.pch_pic = node
                    .reg()
                    .next()
                    .filter(|range| range.size > 0)
                    .map(|registers| PchPic { registers, base_vector: node.number("loongson,pic-base-vec").unwrap_or(0) });
            }

            if node.is_compatible("arm,psci") || node.is_compatible("arm,psci-0.2") || node.is_compatible("arm,psci-1.0") {
                machine.firmware_call = match node.text("method") {
                    Some("hvc") => Some(FirmwareCall::Hvc),
                    Some("smc") => Some(FirmwareCall::Smc),
                    _ => None,
                };
            }
        }

        // Reserved memory is described twice over. The blob has a
        // list of its own, outside the tree (the old way); and the
        // tree may have a `/reserved-memory` node whose children each
        // say what one range is for (the new way). A child with no
        // `reg` asks for memory to be found for it, which is not a
        // range to stay out of. A disabled child reserves nothing.
        let listed = tree.reserved();
        let described = tree
            .find("/reserved-memory")
            .into_iter()
            .flat_map(|node| node.children())
            .filter(|child| child.enabled() && child.direct)
            .flat_map(|child| child.reg());
        for range in listed.chain(described).filter(|range| range.size > 0) {
            if let Some(slot) = machine.reserved.get_mut(machine.reserved_count) {
                *slot = range;
            }
            machine.reserved_count += 1;
        }

        // The PLIC's contexts: `interrupts-extended` is a list of pairs,
        // (a CPU's interrupt controller, the cause it raises there), one
        // per context, in the PLIC's order. Cause 9 is a supervisor
        // external interrupt: the kernel's own context on that CPU.
        if let Some(node) = plic_node {
            if let (Some(registers), Some(sources)) = (node.reg().next(), node.number("riscv,ndev")) {
                let mut plic = Plic { registers, sources, contexts: [Plic::NO_CONTEXT; Machine::CPUS_MAX] };
                let mut cells = node.numbers("interrupts-extended");
                let mut context = 0u16;
                while let (Some(phandle), Some(cause)) = (cells.next(), cells.next()) {
                    const SUPERVISOR_EXTERNAL: u32 = 9;
                    let cpu = cpu_intcs[..cpu_intc_count].iter().find(|(intc, _)| *intc == phandle).map(|&(_, index)| index);
                    if let (SUPERVISOR_EXTERNAL, Some(cpu)) = (cause, cpu) {
                        if let Some(slot) = plic.contexts.get_mut(cpu) {
                            *slot = context;
                        }
                    }
                    context = context.saturating_add(1);
                }
                machine.riscv.plic = Some(plic);
            }
        }

        // The supervisor's IMSIC: the one whose files raise cause 9 (a
        // supervisor external interrupt), each file a CPU's by its
        // controller's phandle. Then the APLIC that sends to it.
        for node in imsic_nodes.iter().flatten() {
            let (Some(registers), Some(ids), Some(phandle)) = (node.reg().next(), node.number("riscv,num-ids"), node.number("phandle")) else {
                continue;
            };
            let mut per_cpu = [Imsic::NO_FILE; Machine::CPUS_MAX];
            let mut cells = node.numbers("interrupts-extended");
            let (mut index, mut supervisor) = (0u16, false);
            while let (Some(intc), Some(cause)) = (cells.next(), cells.next()) {
                const SUPERVISOR_EXTERNAL: u32 = 9;
                supervisor |= cause == SUPERVISOR_EXTERNAL;
                let cpu = cpu_intcs[..cpu_intc_count].iter().find(|(handle, _)| *handle == intc).map(|&(_, place)| place);
                if let (SUPERVISOR_EXTERNAL, Some(slot)) = (cause, cpu.and_then(|cpu| per_cpu.get_mut(cpu))) {
                    *slot = index;
                }
                index = index.saturating_add(1);
            }
            if !supervisor {
                continue; // the machine level's: the firmware's
            }
            let files = crate::riscv64::aia::Files {
                base: registers.start,
                guest_bits: node.number("riscv,guest-index-bits").unwrap_or(0),
                hart_bits: node.number("riscv,hart-index-bits").unwrap_or(crate::riscv64::aia::Files::default_hart_bits(u32::from(index))),
                group_bits: node.number("riscv,group-index-bits").unwrap_or(0),
                group_shift: node.number("riscv,group-index-shift").unwrap_or(24),
            };
            let ids = ids.min(crate::riscv64::aia::imsic::IDS_MAX);
            machine.riscv.imsic = Some(Imsic { files, ids, per_cpu, phandle });
            break;
        }
        if let Some(imsic) = machine.riscv.imsic {
            machine.riscv.aplic = aplic_nodes.iter().flatten().find(|node| node.number("msi-parent") == Some(imsic.phandle)).and_then(|node| {
                let sources = node.number("riscv,num-sources")?.min(crate::riscv64::aia::aplic::SOURCES_MAX);
                Some(Aplic { registers: node.reg().next()?, sources })
            });
        }

        machine.serial = Machine::find_serial(tree);
        if let Some(line) = tree.find("/chosen").and_then(|chosen| chosen.text("bootargs")) {
            machine.command_line = CommandLine::new(line);
        }
        machine
    }

    /// A host bridge's ECAM, buses and windows. Its `ranges` are three
    /// cells of bus address (the first says which space), the parent's
    /// cells of CPU address, and its own of size. `default_coherent`:
    /// what a bridge is whose tree says nothing of the caches.
    fn pci_host(tree: &Tree<'a>, node: &Node<'a>, default_coherent: bool) -> Option<PciHost> {
        let ecam = node.reg().next().filter(|range| range.size >= 1 << 20)?;
        let mut buses = node.numbers("bus-range");
        let (first_bus, last_bus) = match (buses.next(), buses.next()) {
            (Some(first), Some(last)) if first <= last && last <= 255 => (first as u8, last as u8),
            _ => (0, 255),
        };
        // No more buses than the ECAM has room for.
        let room = (ecam.size >> 20).min(256) as u32;
        let last_bus = last_bus.min((u32::from(first_bus) + room - 1).min(255) as u8);
        let parent_cells = tree.root().and_then(|root| root.number("#address-cells")).unwrap_or(2) as usize;
        let size_cells = node.number("#size-cells").unwrap_or(2) as usize;
        // The bridge's own word, or a bus above it (dt-coherent-1).
        let said = tree.dma_coherent(node);
        let mut host = PciHost { ecam, first_bus, last_bus, coherent: said.unwrap_or(default_coherent), noncoherent: said == Some(false), ..PciHost::default() };
        let wide = |part: &[u32]| part.iter().fold(0u64, |value, &cell| value << 32 | u64::from(cell));
        let mut cells = node.numbers("ranges");
        let mut buffer = [0u32; 12];
        let entry = buffer.get_mut(..3 + parent_cells + size_cells)?;
        'entries: loop {
            for slot in entry.iter_mut() {
                match cells.next() {
                    Some(cell) => *slot = cell,
                    None => break 'entries,
                }
            }
            let space = match (entry[0] >> 24) & 3 {
                1 => PciSpace::Io,
                2 => PciSpace::Memory32,
                3 => PciSpace::Memory64,
                _ => continue, // configuration space: ECAM's
            };
            let window = PciWindow {
                space,
                prefetchable: entry[0] & (1 << 30) != 0,
                pci: wide(&entry[1..3]),
                cpu: wide(&entry[3..3 + parent_cells]),
                size: wide(&entry[3 + parent_cells..]),
            };
            if let Some(slot) = host.windows.get_mut(host.window_count) {
                *slot = window;
                host.window_count += 1;
            }
        }
        // msi-map: <requester-base msi-controller device-base length>,
        // each entry four cells (the controller's #msi-cells is 1 for
        // an ITS: its device ID). One ITS here, so the controller cell
        // is not looked at.
        let mut cells = node.numbers("msi-map");
        while let (Some(first), Some(_controller), Some(device), Some(count)) = (cells.next(), cells.next(), cells.next(), cells.next()) {
            if let Some(slot) = host.msi_map.get_mut(host.msi_map_count) {
                *slot = (first, device, count);
                host.msi_map_count += 1;
            }
        }
        // iommu-map: the same four cells (an SMMUv3's #iommu-cells is 1,
        // its stream ID; RISC-V's IOMMU's too, its device ID); one IOMMU
        // here, so its cell is not looked at.
        let mut cells = node.numbers("iommu-map");
        while let (Some(first), Some(_smmu), Some(stream), Some(count)) = (cells.next(), cells.next(), cells.next(), cells.next()) {
            if let Some(slot) = host.iommu_map.get_mut(host.iommu_map_count) {
                *slot = (first, stream, count);
                host.iommu_map_count += 1;
            }
        }
        Some(host)
    }

    /// The console the tree names, if it is a PL011; else the first
    /// PL011 there is.
    fn find_serial(tree: &Tree<'a>) -> Option<Serial> {
        let usable = |node: &Node<'a>| (node.is_compatible("arm,pl011") || is_ns16550(node)) && node.direct && node.enabled();
        let named = tree
            .find("/chosen")
            .and_then(|chosen| chosen.text("stdout-path"))
            // "path:115200n8": after the colon are line settings.
            .and_then(|path| tree.find(path.split(':').next().unwrap_or(path)))
            .filter(usable);
        let chosen = named.is_some();
        let node = named.or_else(|| tree.nodes().find(usable))?;
        let registers = node.reg().next()?;
        // `clocks` is a list of pointers to clock nodes; the first is
        // the one the baud rate comes from.
        let ns16550 = is_ns16550(&node);
        // A PL011's `clocks` is a list of pointers to clock nodes; the
        // first is the one the baud rate comes from. A 16550 says its
        // clock itself.
        let clock_hz = if ns16550 {
            node.number("clock-frequency")
        } else {
            node.numbers("clocks").next().and_then(|phandle| tree.by_phandle(phandle)).and_then(|clock| clock.number("clock-frequency"))
        };
        let interrupt = node_interrupt(&node);
        Some(Serial { registers, clock_hz, chosen, interrupt, ns16550 })
    }

    /// The memory ranges kept.
    pub fn memory(&self) -> &[Range] {
        &self.memory[..self.memory_count.min(Machine::MEMORY_MAX)]
    }

    /// The reserved ranges kept.
    pub fn reserved(&self) -> &[Range] {
        &self.reserved[..self.reserved_count.min(Machine::RESERVED_MAX)]
    }

    /// The CPU identifiers kept.
    pub fn virtio(&self) -> &[DeviceSlot] {
        &self.virtio[..self.virtio_count.min(Machine::VIRTIO_MAX)]
    }

    pub fn cpus(&self) -> &[u64] {
        &self.cpus.0[..self.cpu_count.min(Machine::CPUS_MAX)]
    }

    /// Each kept CPU's `capacity-dmips-mhz`, in the order of `cpus()`.
    pub fn capacities(&self) -> &[Option<u32>] {
        &self.capacities.0[..self.cpu_count.min(Machine::CPUS_MAX)]
    }

    /// Each kept CPU's `numa-node-id` (K256), in the order of `cpus()`.
    pub fn cpu_nodes(&self) -> &[Option<u32>] {
        &self.cpu_nodes.0[..self.cpu_count.min(Machine::CPUS_MAX)]
    }

    /// Each kept memory range's `numa-node-id` (K256), in the order of
    /// `memory()`.
    pub fn memory_nodes(&self) -> &[Option<u32>] {
        &self.memory_nodes[..self.memory_count.min(Machine::MEMORY_MAX)]
    }
}

/// A device-tree node that is not virtio's, with registers
/// (platform-dev-1): what the kernel sends init as a "dtnode", and what
/// abi::device::PLATFORM grants by its number - the range and the line
/// are this reading of the tree, never the asker's word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlatformNode {
    /// Its `compatible` bytes as the tree holds them, whole strings
    /// only, up to abi::DT_COMPATIBLE_MAX.
    pub compatible: [u8; abi::DT_COMPATIBLE_MAX],
    pub compatible_len: usize,
    /// Its first `reg` range (a second, as a flash's second bank, is
    /// not offered).
    pub registers: Range,
    /// Its first interrupt: the controller's number, whether an edge,
    /// whether active low (or falling). None if it names none, or names
    /// one of another interrupt parent than the machine's controller (a
    /// GPIO controller's pin: not a line the kernel wires).
    pub interrupt: Option<(u32, bool, bool)>,
    /// A device the kernel drives itself or an interrupt controller's
    /// part, by its compatible names (`KERNELS_COMPATIBLE`): listed, never
    /// granted.
    pub kernels: bool,
}

impl PlatformNode {
    pub fn compatible(&self) -> &[u8] {
        &self.compatible[..self.compatible_len]
    }

    /// Its most particular name, for the log.
    pub fn name(&self) -> &str {
        self.compatible().split(|&b| b == 0).next().and_then(|name| core::str::from_utf8(name).ok()).unwrap_or("?")
    }
}

/// What the kernel drives itself, or is an interrupt controller's or an
/// IOMMU's, or a bus's: never a platform device's. The range checks
/// (`platform_check`) catch the same through the machine's own record;
/// these names catch them in the list init is sent, before it asks.
pub const KERNELS_COMPATIBLE: &[&str] = &[
    "arm,pl011",
    "ns16550a",
    "ns16550",
    "ns16450",
    "snps,dw-apb-uart",
    "arm,pl031",
    "google,goldfish-rtc",
    "qemu,fw-cfg-mmio",
    "sifive,test0",
    "arm,cortex-a15-gic",
    "arm,gic-400",
    "arm,gic-v3",
    "arm,gic-v2m-frame",
    "arm,gic-v3-its",
    "arm,smmu-v3",
    "riscv,iommu",
    "riscv,plic0",
    "sifive,plic-1.0.0",
    "riscv,imsics",
    "riscv,aplic",
    "riscv,clint0",
    "sifive,clint0",
    "loongson,pch-pic-1.0",
    "loongson,pch-msi-1.0",
    "loongson,ls2k2000-eiointc",
    "loongson,ls2k0500-eiointc",
    "loongson,cpu-interrupt-controller",
    "pci-host-ecam-generic",
    "arm,armv8-timer",
    "arm,armv7-timer",
    "syscon",
];

/// A node's first interrupt with its polarity (platform-dev-1): as
/// `node_interrupt`, and whether it is active low or a falling edge -
/// a GIC's and an APLIC's flags 2 and 8 (Linux's IRQ_TYPE_EDGE_FALLING,
/// IRQ_TYPE_LEVEL_LOW). A PLIC's single cell is a level, high.
fn node_line(node: &Node<'_>) -> Option<(u32, bool, bool)> {
    let (number, edge) = node_interrupt(node)?;
    let mut numbers = node.numbers("interrupts");
    let flags = match (numbers.next(), numbers.next(), numbers.next()) {
        (Some(_), Some(_), Some(flags)) => flags,
        (Some(_), Some(flags), None) => flags,
        _ => 0,
    };
    Some((number, edge, flags & (2 | 8) != 0))
}

impl<'a> Tree<'a> {
    /// Every enabled node with a `compatible` and a `reg` the CPU can
    /// use as it stands, that is not virtio's ("virtio,mmio": the `mmio`
    /// messages) nor memory, in the tree's order (platform-dev-1).
    pub fn platform_nodes(&self) -> impl Iterator<Item = PlatformNode> + 'a {
        // The machine's interrupt parent, from the root: a node naming
        // another (a GPIO controller's pins, as gpio-keys does) has no
        // line this kernel wires.
        let parent = self.root().and_then(|root| root.number("interrupt-parent"));
        self.nodes().filter_map(move |node| {
            if node.depth == 0 || !node.direct || !node.enabled() || node.base_name() == "memory" {
                return None;
            }
            let compatible = node.property("compatible")?;
            if node.is_compatible("virtio,mmio") {
                return None;
            }
            let registers = node.reg().next().filter(|range| range.size > 0)?;
            // Whole strings that fit: a cut one could name another device.
            let mut kept = [0u8; abi::DT_COMPATIBLE_MAX];
            let mut len = 0;
            for name in compatible.split_inclusive(|&b| b == 0) {
                if len + name.len() > kept.len() || name.last() != Some(&0) {
                    break;
                }
                kept[len..len + name.len()].copy_from_slice(name);
                len += name.len();
            }
            let own_parent = node.number("interrupt-parent");
            let interrupt = match (own_parent, parent) {
                (Some(own), Some(machine)) if own != machine => None,
                (Some(_), None) => None,
                _ => node_line(&node),
            };
            let kernels = KERNELS_COMPATIBLE.iter().any(|name| node.is_compatible(name));
            Some(PlatformNode { compatible: kept, compatible_len: len, registers, interrupt, kernels })
        })
    }
}

#[cfg(test)]
/// Crate-visible for its `Builder`: bootseed.rs's tests make trees too.
pub(crate) mod tests {
    use super::*;

    /// A header as a loader would write it: ten big-endian numbers.
    fn header(words: [u32; 10]) -> [u8; HEADER_SIZE] {
        let mut bytes = [0u8; HEADER_SIZE];
        for (n, word) in words.iter().enumerate() {
            bytes[4 * n..4 * n + 4].copy_from_slice(&word.to_be_bytes());
        }
        bytes
    }

    /// What QEMU's virt machine really hands over (sizes rounded).
    const GOOD: [u32; 10] = [MAGIC, 0x10_0000, 0x38, 0x1C00, 0x28, 17, 16, 0, 0x300, 0x1BC8];

    #[test]
    fn a_good_header_is_read() {
        let parsed = Header::parse(&header(GOOD)).expect("a good header");
        assert_eq!(parsed.total_size, 0x10_0000);
        assert_eq!(parsed.structure_offset, 0x38);
        assert_eq!(parsed.structure_size, 0x1BC8);
        assert_eq!(parsed.strings_offset, 0x1C00);
        assert_eq!(parsed.strings_size, 0x300);
        assert_eq!(parsed.reserved_offset, 0x28);
        assert_eq!(parsed.version, 17);
        assert_eq!(parsed.last_compatible, 16);
        assert_eq!(parsed.boot_cpu, 0);
    }

    #[test]
    fn the_magic_is_big_endian() {
        let bytes = header(GOOD);
        assert_eq!(&bytes[..4], &[0xD0, 0x0D, 0xFE, 0xED]);
        // The same four bytes read the little-endian way are refused.
        let mut swapped = bytes;
        swapped[..4].reverse();
        assert_eq!(Header::parse(&swapped), Err(Error::NotADeviceTree { found: 0xEDFE_0DD0 }));
    }

    #[test]
    fn zeroes_are_not_a_device_tree() {
        assert_eq!(Header::parse(&[0; HEADER_SIZE]), Err(Error::NotADeviceTree { found: 0 }));
    }

    #[test]
    fn a_tree_for_a_newer_reader_is_refused() {
        let mut words = GOOD;
        words[5] = 19;
        words[6] = 18;
        assert_eq!(Header::parse(&header(words)), Err(Error::TooNew { last_compatible: 18 }));
        // Newer, but says a version 17 reader will do: accepted.
        words[6] = 17;
        assert!(Header::parse(&header(words)).is_ok());
    }

    #[test]
    fn parts_outside_the_blob_are_refused() {
        // The blob ends where the strings begin: they lie outside it.
        let mut words = GOOD;
        words[1] = 0x1C00;
        assert_eq!(Header::parse(&header(words)), Err(Error::Inconsistent));
        // The strings begin inside the header.
        let mut words = GOOD;
        words[3] = 8;
        assert_eq!(Header::parse(&header(words)), Err(Error::Inconsistent));
        // An offset and size that would wrap round in 32 bits.
        let mut words = GOOD;
        words[2] = 0xFFFF_FFF0;
        words[9] = 0x20;
        assert_eq!(Header::parse(&header(words)), Err(Error::Inconsistent));
        // A blob smaller than its header.
        let mut words = GOOD;
        words[1] = 16;
        assert_eq!(Header::parse(&header(words)), Err(Error::Inconsistent));
    }

    // ---- the tree -------------------------------------------------------

    /// Builds a device tree blob, for the tests: nodes are opened and
    /// closed in the order a tree is written.
    pub(crate) struct Builder {
        structure: Vec<u8>,
        strings: Vec<u8>,
        /// The blob's reserved list: (start, size) pairs.
        reserved: Vec<(u64, u64)>,
    }

    impl Builder {
        pub(crate) fn new() -> Builder {
            Builder { structure: Vec::new(), strings: Vec::new(), reserved: Vec::new() }
        }

        fn pad(&mut self) {
            while !self.structure.len().is_multiple_of(4) {
                self.structure.push(0);
            }
        }

        pub(crate) fn begin(mut self, name: &str) -> Builder {
            self.structure.extend(BEGIN_NODE.to_be_bytes());
            self.structure.extend(name.as_bytes());
            self.structure.push(0);
            self.pad();
            self
        }

        pub(crate) fn end(mut self) -> Builder {
            self.structure.extend(END_NODE.to_be_bytes());
            self
        }

        pub(crate) fn bytes(mut self, name: &str, value: &[u8]) -> Builder {
            let name_offset = self.strings.len() as u32;
            self.strings.extend(name.as_bytes());
            self.strings.push(0);
            self.structure.extend(PROPERTY.to_be_bytes());
            self.structure.extend((value.len() as u32).to_be_bytes());
            self.structure.extend(name_offset.to_be_bytes());
            self.structure.extend(value);
            self.pad();
            self
        }

        fn cells(self, name: &str, cells: &[u32]) -> Builder {
            let value: Vec<u8> = cells.iter().flat_map(|cell| cell.to_be_bytes()).collect();
            self.bytes(name, &value)
        }

        fn text(self, name: &str, texts: &[&str]) -> Builder {
            let value: Vec<u8> = texts.iter().flat_map(|text| text.bytes().chain([0])).collect();
            self.bytes(name, &value)
        }

        fn reserve(mut self, start: u64, size: u64) -> Builder {
            self.reserved.push((start, size));
            self
        }

        fn nothing(mut self) -> Builder {
            self.structure.extend(NOTHING.to_be_bytes());
            self
        }

        /// The finished blob: header, the reserved list (which ends
        /// with a pair of zeroes), the structure (with its END token),
        /// the strings.
        pub(crate) fn blob(mut self) -> Vec<u8> {
            self.structure.extend(9u32.to_be_bytes());
            let reserved_offset = HEADER_SIZE as u32;
            let structure_offset = reserved_offset + 16 * (self.reserved.len() as u32 + 1);
            let strings_offset = structure_offset + self.structure.len() as u32;
            let total = strings_offset + self.strings.len() as u32;
            let words = [
                MAGIC,
                total,
                structure_offset,
                strings_offset,
                reserved_offset,
                17,
                16,
                0,
                self.strings.len() as u32,
                self.structure.len() as u32,
            ];
            let mut blob: Vec<u8> = header(words).to_vec();
            for (start, size) in &self.reserved {
                blob.extend(start.to_be_bytes());
                blob.extend(size.to_be_bytes());
            }
            blob.extend([0u8; 16]);
            blob.extend(&self.structure);
            blob.extend(&self.strings);
            blob
        }
    }

    /// A small machine: two cells per address and size at the top, a
    /// bus that keeps the CPU's addresses, and one that does not.
    fn small() -> Vec<u8> {
        Builder::new()
            .begin("")
            .text("model", &["a test board"])
            .cells("#address-cells", &[2])
            .cells("#size-cells", &[2])
            .begin("aliases")
            .text("console", &["/soc/serial@1000"])
            .text("loop", &["loop"])
            .end()
            .begin("chosen")
            .text("stdout-path", &["console:115200n8"])
            .end()
            .begin("memory@80000000")
            .text("device_type", &["memory"])
            .cells("reg", &[0, 0x8000_0000, 0, 0x1000_0000, 1, 0, 0, 0x4000_0000])
            .end()
            .nothing()
            .begin("clock")
            .cells("phandle", &[7])
            .cells("clock-frequency", &[48_000_000])
            .end()
            .begin("soc")
            .cells("#address-cells", &[1])
            .cells("#size-cells", &[1])
            .bytes("ranges", &[])
            .begin("serial@1000")
            .text("compatible", &["arm,pl011", "arm,primecell"])
            .cells("reg", &[0x1000, 0x100])
            .cells("clocks", &[7, 7])
            .cells("interrupts", &[0, 5, 1])
            .end()
            .begin("serial@2000")
            .text("compatible", &["arm,pl011"])
            .text("status", &["disabled"])
            .cells("reg", &[0x2000, 0x100])
            .end()
            .begin("pl031@9000")
            .text("compatible", &["arm,pl031", "arm,primecell"])
            .cells("reg", &[0x9000, 0x1000])
            .end()
            .end()
            .begin("far-bus")
            .cells("#address-cells", &[1])
            .cells("#size-cells", &[1])
            .cells("ranges", &[0, 0xF, 0, 0x1000])
            .begin("serial@0")
            .text("compatible", &["arm,pl011"])
            .cells("reg", &[0, 0x100])
            .end()
            .end()
            .begin("cpus")
            .cells("#address-cells", &[1])
            .cells("#size-cells", &[0])
            .begin("cpu@0")
            .text("device_type", &["cpu"])
            .cells("reg", &[0])
            .end()
            .begin("cpu@101")
            .text("device_type", &["cpu"])
            .cells("reg", &[0x101])
            .end()
            .end()
            .end()
            .blob()
    }

    /// QEMU virt's own devices, as its tree has them (platform-dev-1):
    /// the PL061 is offered with its line, the PL031 and PL011 are the
    /// kernel's, a virtio place and gpio-keys (no reg) are not listed,
    /// a disabled node neither, a node under a GPIO controller has no
    /// line, a too-long compatible keeps its whole strings.
    #[test]
    fn the_platform_nodes_are_listed_with_their_lines() {
        let long = ["a,first-name-that-is-quite-long-indeed-0123456789", "b,second-name-that-does-not-fit-anymore-012345"];
        let blob = Builder::new()
            .begin("")
            .cells("#address-cells", &[2])
            .cells("#size-cells", &[2])
            .cells("interrupt-parent", &[0x8002])
            .begin("memory@40000000")
            .text("device_type", &["memory"])
            .text("compatible", &["memory"])
            .cells("reg", &[0, 0x4000_0000, 0, 0x1000_0000])
            .end()
            .begin("pl011@9000000")
            .text("compatible", &["arm,pl011", "arm,primecell"])
            .cells("reg", &[0, 0x900_0000, 0, 0x1000])
            .cells("interrupts", &[0, 1, 4])
            .end()
            .begin("pl031@9010000")
            .text("compatible", &["arm,pl031", "arm,primecell"])
            .cells("reg", &[0, 0x901_0000, 0, 0x1000])
            .cells("interrupts", &[0, 2, 4])
            .end()
            .begin("pl061@9030000")
            .cells("phandle", &[0x8004])
            .text("compatible", &["arm,pl061", "arm,primecell"])
            .cells("reg", &[0, 0x903_0000, 0, 0x1000])
            .cells("interrupts", &[0, 7, 4])
            .end()
            .begin("gpio-keys")
            .text("compatible", &["gpio-keys"])
            .end()
            .begin("low@a000000")
            .text("compatible", &["test,low"])
            .cells("reg", &[0, 0xA00_0000, 0, 0x200])
            .cells("interrupts", &[0, 9, 8])
            .end()
            .begin("pinned@b000000")
            .text("compatible", &["test,pinned"])
            .cells("reg", &[0, 0xB00_0000, 0, 0x1000])
            .cells("interrupt-parent", &[0x8004])
            .cells("interrupts", &[3, 1])
            .end()
            .begin("off@c000000")
            .text("compatible", &["test,off"])
            .text("status", &["disabled"])
            .cells("reg", &[0, 0xC00_0000, 0, 0x1000])
            .end()
            .begin("long@d000000")
            .text("compatible", &long)
            .cells("reg", &[0, 0xD00_0000, 0, 0x1000])
            .end()
            .begin("virtio_mmio@a003e00")
            .text("compatible", &["virtio,mmio"])
            .cells("reg", &[0, 0xA00_3E00, 0, 0x200])
            .cells("interrupts", &[0, 47, 1])
            .end()
            .end()
            .blob();
        let tree = Tree::new(&blob).unwrap();
        let nodes: Vec<PlatformNode> = tree.platform_nodes().collect();
        let seen: Vec<(&str, u64, Option<(u32, bool, bool)>, bool)> = nodes.iter().map(|n| (n.name(), n.registers.start, n.interrupt, n.kernels)).collect();
        assert_eq!(
            seen,
            [
                ("arm,pl011", 0x900_0000, Some((33, false, false)), true),
                ("arm,pl031", 0x901_0000, Some((34, false, false)), true),
                ("arm,pl061", 0x903_0000, Some((39, false, false)), false),
                ("test,low", 0xA00_0000, Some((41, false, true)), false),
                ("test,pinned", 0xB00_0000, None, false),
                ("a,first-name-that-is-quite-long-indeed-0123456789", 0xD00_0000, None, false),
            ]
        );
        assert_eq!(nodes[2].compatible(), b"arm,pl061\0arm,primecell\0");
        assert_eq!(nodes[5].compatible(), alloc::format!("{}\0", long[0]).as_bytes(), "whole strings that fit, no cut one");
    }

    #[test]
    fn nodes_come_in_order_with_their_depth() {
        let blob = small();
        let tree = Tree::new(&blob).unwrap();
        let seen: Vec<(usize, &str)> = tree.nodes().map(|node| (node.depth, node.name)).collect();
        assert_eq!(
            seen,
            [
                (0, ""),
                (1, "aliases"),
                (1, "chosen"),
                (1, "memory@80000000"),
                (1, "clock"),
                (1, "soc"),
                (2, "serial@1000"),
                (2, "serial@2000"),
                (2, "pl031@9000"),
                (1, "far-bus"),
                (2, "serial@0"),
                (1, "cpus"),
                (2, "cpu@0"),
                (2, "cpu@101"),
            ]
        );
    }

    /// /chosen as TheTaaJBoot's AArch64 loader writes it (K78): the boot
    /// disk's 18 bytes after the other properties, padded to 20 - read
    /// back as the kernel reads them, through the tree.
    #[test]
    fn the_boot_disk_in_chosen_is_read_back() {
        let mut value = [0u8; abi::BOOT_DISK_SIZE];
        value[0] = abi::BOOT_DISK_MBR;
        value[1] = 4;
        value[2..6].copy_from_slice(&[0x78, 0x56, 0x34, 0x12]);
        let blob = Builder::new()
            .begin("")
            .begin("chosen")
            .text("bootargs", &["recovery"])
            .bytes("taaj,efi-runtime", &[0; 8])
            .bytes("taaj,boot-disk", &value)
            .bytes("taaj,boot-volume", &[0x5A; 16])
            .text("after", &["it"])
            .end()
            .end()
            .blob();
        let tree = Tree::new(&blob).unwrap();
        let chosen = tree.find("/chosen").unwrap();
        let bytes = chosen.property("taaj,boot-disk").expect("the property");
        assert_eq!(bytes.len(), abi::BOOT_DISK_SIZE, "its length, not its padding");
        let disk = crate::bootinfo::BootDisk::from_bytes(bytes).expect("a boot disk");
        assert_eq!(alloc::format!("{disk}"), "MBR signature 0x12345678");
        assert_eq!(chosen.text("after"), Some("it"), "the padding read past");
        // Its volume id (usb-volid-1), a property of its own: 16 bytes.
        let volume = chosen.property("taaj,boot-volume").expect("the volume's property");
        assert_eq!(crate::bootinfo::volume_from_property(volume), Some([0x5A; 16]));
        assert_eq!(crate::bootinfo::volume_from_property(&[0x5A; 15]), None, "not 16 bytes");
        assert_eq!(crate::bootinfo::volume_from_property(&[0; 16]), None, "zeroes");
        // No property (an older loader, a CD): none.
        let none = Builder::new().begin("").begin("chosen").end().end().blob();
        let tree = Tree::new(&none).unwrap();
        assert_eq!(tree.find("/chosen").unwrap().property("taaj,boot-disk"), None);
    }

    #[test]
    fn properties_are_read_as_what_they_are() {
        let blob = small();
        let tree = Tree::new(&blob).unwrap();
        let root = tree.root().unwrap();
        assert_eq!(root.text("model"), Some("a test board"));
        assert_eq!(root.number("#address-cells"), Some(2));
        assert_eq!(root.number("model"), None, "twelve bytes are not one number");
        assert_eq!(root.property("nothing"), None);
        let names: Vec<&str> = root.properties().map(|(name, _)| name).collect();
        assert_eq!(names, ["model", "#address-cells", "#size-cells"]);

        let serial = tree.find("/soc/serial@1000").unwrap();
        assert_eq!(serial.texts("compatible").collect::<Vec<_>>(), ["arm,pl011", "arm,primecell"]);
        assert!(serial.is_compatible("arm,primecell"));
        assert!(!serial.is_compatible("arm,pl01"));
        assert_eq!(serial.numbers("clocks").collect::<Vec<_>>(), [7, 7]);
        assert_eq!(serial.base_name(), "serial");
        // An empty property is there, and is no text.
        let soc = tree.find("/soc").unwrap();
        assert_eq!(soc.property("ranges"), Some(&[][..]));
        assert_eq!(soc.text("ranges"), None);
    }

    #[test]
    fn reg_is_read_with_the_parents_cell_counts() {
        let blob = small();
        let tree = Tree::new(&blob).unwrap();
        // Two cells each: the second range starts above 4 GiB.
        let memory: Vec<Range> = tree.find("/memory").unwrap().reg().collect();
        assert_eq!(
            memory,
            [Range { start: 0x8000_0000, size: 0x1000_0000 }, Range { start: 0x1_0000_0000, size: 0x4000_0000 }]
        );
        // One cell each, as /soc says.
        let serial: Vec<Range> = tree.find("/soc/serial@1000").unwrap().reg().collect();
        assert_eq!(serial, [Range { start: 0x1000, size: 0x100 }]);
        // One cell and none: a CPU has a number, not a size.
        let cpu: Vec<Range> = tree.find("/cpus/cpu@101").unwrap().reg().collect();
        assert_eq!(cpu, [Range { start: 0x101, size: 0 }]);
    }

    #[test]
    fn a_node_that_does_not_say_gets_the_defaults() {
        // No #address-cells anywhere: 2 and 1.
        let blob = Builder::new().begin("").begin("thing@0").cells("reg", &[1, 2, 3]).end().end().blob();
        let tree = Tree::new(&blob).unwrap();
        let thing: Vec<Range> = tree.find("/thing").unwrap().reg().collect();
        assert_eq!(thing, [Range { start: 0x1_0000_0002, size: 3 }]);
        // A reg that is not a whole number of entries gives the whole ones.
        let blob = Builder::new().begin("").begin("thing").cells("reg", &[1, 2, 3, 4]).end().end().blob();
        assert_eq!(Tree::new(&blob).unwrap().find("/thing").unwrap().reg().count(), 1);
    }

    /// dt-coherent-1: "dma-coherent" and "dma-noncoherent" as the
    /// specification reads them - the node's own, else the nearest bus
    /// above it that says one; none on the way: None.
    #[test]
    fn dma_coherence_is_the_nearest_node_that_says_it() {
        let blob = Builder::new()
            .begin("")
            .begin("soc")
            .bytes("dma-coherent", &[])
            .begin("own@1")
            .bytes("dma-coherent", &[])
            .end()
            .begin("child@2")
            .end()
            .begin("bus@3")
            .begin("grandchild@4")
            .end()
            .end()
            .begin("quiet@5")
            .bytes("dma-noncoherent", &[])
            .begin("under@6")
            .end()
            .begin("says@7")
            .bytes("dma-coherent", &[])
            .end()
            .end()
            .end()
            .begin("plain")
            .begin("alone@8")
            .end()
            .begin("off@9")
            .bytes("dma-noncoherent", &[])
            .end()
            .end()
            .end()
            .blob();
        let tree = Tree::new(&blob).unwrap();
        let said = |name: &str| tree.dma_coherent(&tree.nodes().find(|node| node.name == name).unwrap());
        assert_eq!(said("own@1"), Some(true), "its own");
        assert_eq!(said("child@2"), Some(true), "its parent's");
        assert_eq!(said("grandchild@4"), Some(true), "two levels up");
        assert_eq!(said("under@6"), Some(false), "a nearer bus's dma-noncoherent beats a coherent one further up");
        assert_eq!(said("says@7"), Some(true), "its own beats its parent's");
        assert_eq!(said("alone@8"), None, "nothing on the way: the architecture's default");
        assert_eq!(said("off@9"), Some(false));
        assert_eq!(said("plain"), None, "a sibling's word is not inherited");
        assert_eq!(said(""), None);
    }

    /// dt-coherent-1: as QEMU's `virt` writes it - "dma-coherent" on
    /// the root - a virtio device and the PCI bridge that do not say it
    /// themselves are coherent; with the root's taken away as well (the
    /// tests' non-coherent trees), not.
    #[test]
    fn the_roots_dma_coherent_covers_the_devices() {
        let tree_with = |root_says: Option<bool>| {
            let mut builder = Builder::new().begin("").cells("#address-cells", &[2]).cells("#size-cells", &[2]);
            match root_says {
                Some(true) => builder = builder.bytes("dma-coherent", &[]),
                Some(false) => builder = builder.bytes("dma-noncoherent", &[]),
                None => {}
            }
            builder
                .begin("virtio_mmio@a000000")
                .text("compatible", &["virtio,mmio"])
                .cells("reg", &[0, 0xA00_0000, 0, 0x200])
                .end()
                .begin("pcie@10000000")
                .text("compatible", &["pci-host-ecam-generic"])
                .cells("#address-cells", &[3])
                .cells("#size-cells", &[2])
                .cells("reg", &[0, 0x3000_0000, 0, 0x100_0000])
                .end()
                .end()
                .blob()
        };
        for root_says in [Some(true), None, Some(false)] {
            let blob = tree_with(root_says);
            let machine = Machine::read(&Tree::new(&blob).unwrap());
            assert_eq!(machine.virtio()[0].coherent, root_says == Some(true));
            assert_eq!(machine.pci.unwrap().coherent, root_says == Some(true));
            // k225-rest-2: "dma-noncoherent" said, not merely nothing -
            // RISC-V's devices are coherent unless it is.
            assert_eq!(machine.virtio()[0].noncoherent, root_says == Some(false));
            assert_eq!(machine.pci.unwrap().noncoherent, root_says == Some(false));
        }
    }

    #[test]
    fn children_are_only_the_next_level() {
        let blob = small();
        let tree = Tree::new(&blob).unwrap();
        let top: Vec<&str> = tree.root().unwrap().children().map(|node| node.name).collect();
        assert_eq!(top, ["aliases", "chosen", "memory@80000000", "clock", "soc", "far-bus", "cpus"]);
        let cpus: Vec<&str> = tree.find("/cpus").unwrap().children().map(|node| node.name).collect();
        assert_eq!(cpus, ["cpu@0", "cpu@101"]);
        assert_eq!(tree.find("/chosen").unwrap().children().count(), 0);
        // A child found through `children` reads its reg as one found by the walk does.
        let through_children = tree.find("/soc").unwrap().children().next().unwrap();
        assert_eq!(through_children.reg().next(), Some(Range { start: 0x1000, size: 0x100 }));
        assert_eq!(through_children.depth, 2);
    }

    #[test]
    fn paths_and_aliases() {
        let blob = small();
        let tree = Tree::new(&blob).unwrap();
        assert_eq!(tree.find("/").unwrap().name, "");
        assert_eq!(tree.find("/cpus/cpu@0").unwrap().name, "cpu@0");
        assert_eq!(tree.find("/memory").unwrap().name, "memory@80000000");
        // Two children are called "serial": the first is taken.
        assert_eq!(tree.find("/soc/serial").unwrap().name, "serial@1000");
        assert!(tree.find("/soc/serial@3000").is_none());
        assert!(tree.find("/cpus/cpu@0/deeper").is_none());
        assert_eq!(tree.find("console").unwrap().name, "serial@1000");
        assert!(tree.find("nobody").is_none());
        assert!(tree.find("loop").is_none(), "an alias for an alias is refused, not followed for ever");
        assert_eq!(tree.by_phandle(7).unwrap().name, "clock");
        assert!(tree.by_phandle(8).is_none());
        assert_eq!(tree.compatible("arm,primecell").unwrap().name, "serial@1000");
    }

    #[test]
    fn a_bus_that_renumbers_makes_its_devices_not_direct() {
        let blob = small();
        let tree = Tree::new(&blob).unwrap();
        assert!(tree.find("/memory").unwrap().direct);
        assert!(tree.find("/soc/serial@1000").unwrap().direct, "empty ranges: the same addresses");
        assert!(!tree.find("/far-bus/serial@0").unwrap().direct);
        // No `ranges` at all means the children cannot be reached from above.
        let blob = Builder::new().begin("").begin("bus").begin("thing").end().end().end().blob();
        assert!(!Tree::new(&blob).unwrap().find("/bus/thing").unwrap().direct);
    }

    #[test]
    fn every_cpu_of_a_big_machine_is_kept() {
        let mut builder = Builder::new().begin("").begin("cpus").cells("#address-cells", &[1]).cells("#size-cells", &[0]);
        for n in 0..20u32 {
            builder = builder.begin(&format!("cpu@{n:x}")).text("device_type", &["cpu"]).cells("reg", &[n]).end();
        }
        let blob = builder.end().end().blob();
        let machine = Machine::read(&Tree::new(&blob).unwrap());
        assert_eq!(machine.cpu_count, 20);
        assert_eq!(machine.cpus(), (0..20).collect::<Vec<u64>>(), "all twenty, not the first sixteen");
    }

    #[test]
    fn numa_nodes_and_the_distance_map_are_read() {
        // As QEMU's `-numa` writes them (K256): memory nodes and CPUs
        // with `numa-node-id`, and a distance map; one CPU and one
        // memory node without.
        let mut builder = Builder::new().begin("").cells("#address-cells", &[2]).cells("#size-cells", &[2]);
        for node in (0..3u32).rev() {
            builder = builder
                .begin(&format!("memory@{:x}", 0x4000_0000 + node * 0x1000_0000))
                .cells("numa-node-id", &[node])
                .cells("reg", &[0, 0x4000_0000 + node * 0x1000_0000, 0, 0x1000_0000])
                .text("device_type", &["memory"])
                .end();
        }
        builder = builder.begin("memory@80000000").cells("reg", &[0, 0x8000_0000, 0, 0x1000]).text("device_type", &["memory"]).end();
        builder = builder.begin("cpus").cells("#address-cells", &[1]).cells("#size-cells", &[0]);
        for id in 0..4u32 {
            builder = builder.begin(&format!("cpu@{id:x}")).text("device_type", &["cpu"]).cells("reg", &[id]);
            if id < 3 {
                builder = builder.cells("numa-node-id", &[2 - id]);
            }
            builder = builder.end();
        }
        builder = builder.end();
        builder = builder.begin("distance-map").text("compatible", &["numa-distance-map-v1"]).cells("distance-matrix", &[0, 1, 20, 0, 2, 30, 1, 2, 20]).end();
        let blob = builder.end().blob();
        let tree = Tree::new(&blob).unwrap();
        let machine = Machine::read(&tree);
        assert_eq!(machine.memory().iter().map(|r| r.start).collect::<Vec<_>>(), [0x6000_0000, 0x5000_0000, 0x4000_0000, 0x8000_0000]);
        assert_eq!(machine.memory_nodes(), [Some(2), Some(1), Some(0), None]);
        assert_eq!(machine.cpu_nodes(), [Some(2), Some(1), Some(0), None]);
        let map = tree.compatible("numa-distance-map-v1").unwrap();
        let cells: Vec<u32> = map.numbers("distance-matrix").collect();
        assert_eq!(cells.len(), 9);
        let triples: Vec<(u32, u32, u32)> = cells.chunks(3).map(|c| (c[0], c[1], c[2])).collect();
        let slit = crate::topology::Slit::from_tree(&triples).unwrap();
        assert_eq!(slit.nearest_first(0, &[0, 1, 2]), alloc::vec![1, 2]);
        assert_eq!(slit.distance(2, 0), Some(30));
    }

    /// A tree of CPUs with these MPIDRs and `capacity-dmips-mhz` values
    /// (None: the property left out), read as the kernel reads it.
    fn cpus_with_capacities(cpus: &[(u32, Option<u32>)]) -> (Vec<u64>, Vec<Option<u32>>) {
        let mut builder = Builder::new().begin("").begin("cpus").cells("#address-cells", &[1]).cells("#size-cells", &[0]);
        for &(id, capacity) in cpus {
            builder = builder.begin(&format!("cpu@{id:x}")).text("device_type", &["cpu"]).cells("reg", &[id]);
            if let Some(capacity) = capacity {
                builder = builder.cells("capacity-dmips-mhz", &[capacity]);
            }
            builder = builder.end();
        }
        let blob = builder.end().end().blob();
        let machine = Machine::read(&Tree::new(&blob).unwrap());
        (machine.cpus().to_vec(), machine.capacities().to_vec())
    }

    #[test]
    fn a_big_little_tree_names_its_efficiency_cores() {
        use crate::topology::{big_capacity, efficiency_by_capacity};
        // 4+4 as a phone's SoC lists them: four little cores (Aff1 = 0,
        // 446) before four big ones (Aff1 = 1, 1024).
        let tree: Vec<(u32, Option<u32>)> = (0..4).map(|n| (n, Some(446))).chain((0..4).map(|n| (0x100 + n, Some(1024)))).collect();
        let (listed, capacities) = cpus_with_capacities(&tree);
        assert_eq!(capacities, [Some(446), Some(446), Some(446), Some(446), Some(1024), Some(1024), Some(1024), Some(1024)]);
        assert_eq!(big_capacity(&capacities), Some(1024));
        // Booted on a big core (its MPIDR with bit 31 set, as the
        // register reads), the others numbered in the order they
        // answered: the kinds follow the CPUs, not the tree's order.
        let started = [0x8000_0101, 0x0, 0x100, 0x1, 0x2, 0x3, 0x102, 0x103];
        assert_eq!(
            efficiency_by_capacity(&listed, &capacities, &started),
            Some(alloc::vec![false, true, false, true, true, true, false, false])
        );
        // A started CPU the tree does not name: a performance core.
        assert_eq!(efficiency_by_capacity(&listed, &capacities, &[0x100, 0x7]), Some(alloc::vec![false, false]));
    }

    /// K255's third tier: a phone's 1 + 3 + 4 (prime 1024, mid 870,
    /// little 380) gives every started CPU its tier.
    #[test]
    fn a_tree_of_three_capacities_gives_three_tiers() {
        use crate::topology::{tiers_of_started, Tier::*};
        let tree = [(0, Some(380)), (1, Some(380)), (2, Some(380)), (3, Some(380)), (0x100, Some(870)), (0x101, Some(870)), (0x102, Some(870)), (0x200, Some(1024))];
        let (listed, capacities) = cpus_with_capacities(&tree);
        let started = [0x8000_0000, 0x200, 0x100, 0x1, 0x101, 0x2, 0x102, 0x3];
        assert_eq!(tiers_of_started(&listed, &capacities, &started), Some(alloc::vec![Little, Prime, Mid, Little, Mid, Little, Mid, Little]));
    }

    #[test]
    fn equal_missing_or_single_capacities_say_nothing_of_kinds() {
        use crate::topology::efficiency_by_capacity;
        let kinds = |tree: &[(u32, Option<u32>)]| {
            let (listed, capacities) = cpus_with_capacities(tree);
            efficiency_by_capacity(&listed, &capacities, &listed)
        };
        // Uniform: every CPU 1024.
        assert_eq!(kinds(&[(0, Some(1024)), (1, Some(1024)), (2, Some(1024)), (3, Some(1024))]), None);
        // One CPU leaves it out: all treated as equal, as Linux does.
        assert_eq!(kinds(&[(0, Some(446)), (1, Some(446)), (0x100, Some(1024)), (0x101, None)]), None);
        // None at all (QEMU's virt).
        assert_eq!(kinds(&[(0, None), (1, None)]), None);
        // A single CPU, and none.
        assert_eq!(kinds(&[(0, Some(578))]), None);
        assert_eq!(kinds(&[]), None);
    }

    #[test]
    fn the_command_line_is_chosen_s_bootargs() {
        let line = |chosen: Option<&str>| {
            let mut builder = Builder::new().begin("").begin("chosen").text("stdout-path", &["/pl011"]);
            if let Some(text) = chosen {
                builder = builder.text("bootargs", &[text]);
            }
            let blob = builder.end().end().blob();
            Machine::read(&Tree::new(&blob).unwrap()).command_line
        };
        assert_eq!(line(Some("recovery debug")).get(), Some("recovery debug"));
        assert_eq!(line(None).get(), None);
        assert_eq!(line(Some("")).get(), None, "an empty one is none");
        // Cut to what init reads, at a character's edge.
        let long = "\u{e9}".repeat(100);
        let cut = line(Some(&long));
        assert_eq!(cut.get().map(str::len), Some(126));
        assert_eq!(small_machine_line(), None, "the small tree has no bootargs");
    }

    fn small_machine_line() -> Option<&'static str> {
        let blob = small();
        let machine = Machine::read(&Tree::new(&blob).unwrap());
        machine.command_line.get().map(|_| "some")
    }

    #[test]
    fn the_machine_is_read_from_the_small_tree() {
        let blob = small();
        let machine = Machine::read(&Tree::new(&blob).unwrap());
        assert_eq!(machine.model, Some("a test board"));
        assert_eq!(machine.memory().len(), 2);
        assert_eq!(machine.memory()[1], Range { start: 0x1_0000_0000, size: 0x4000_0000 });
        assert_eq!(machine.cpus(), [0, 0x101]);
        // Named by /chosen through an alias, with line settings after it;
        // its clock found through a phandle.
        assert_eq!(
            machine.serial,
            Some(Serial { registers: Range { start: 0x1000, size: 0x100 }, clock_hz: Some(48_000_000), chosen: true, interrupt: Some((37, true)), ns16550: false })
        );
        assert_eq!(machine.interrupt_controller, None);
        assert_eq!(machine.firmware_call, None);
        assert_eq!(machine.rtc, Some(Range { start: 0x9000, size: 0x1000 }));
        assert_eq!(machine.nodes, 14);
        assert_eq!(machine.deepest, 2);
    }

    #[test]
    fn reserved_memory_is_gathered_from_both_places() {
        let blob = Builder::new()
            .reserve(0x8000_0000, 0x1_0000)
            .reserve(0x9000_0000, 0) // an empty one reserves nothing
            .begin("")
            .cells("#address-cells", &[2])
            .cells("#size-cells", &[2])
            .begin("reserved-memory")
            .cells("#address-cells", &[2])
            .cells("#size-cells", &[2])
            .bytes("ranges", &[])
            .begin("firmware@88000000")
            .cells("reg", &[0, 0x8800_0000, 0, 0x20_0000])
            .bytes("no-map", &[])
            .end()
            // Wants 64 MiB found for it, anywhere: no address, so
            // nothing to stay out of.
            .begin("pool")
            .cells("size", &[0, 0x400_0000])
            .end()
            .begin("unused@a0000000")
            .text("status", &["disabled"])
            .cells("reg", &[0, 0xA000_0000, 0, 0x1000])
            .end()
            .begin("two@b0000000")
            .cells("reg", &[0, 0xB000_0000, 0, 0x1000, 1, 0, 0, 0x2000])
            .end()
            .end()
            // Not under /reserved-memory: an ordinary device.
            .begin("device@c0000000")
            .cells("reg", &[0, 0xC000_0000, 0, 0x1000])
            .end()
            .end()
            .blob();
        let machine = Machine::read(&Tree::new(&blob).unwrap());
        assert_eq!(
            machine.reserved(),
            [
                Range { start: 0x8000_0000, size: 0x1_0000 },
                Range { start: 0x8800_0000, size: 0x20_0000 },
                Range { start: 0xB000_0000, size: 0x1000 },
                Range { start: 0x1_0000_0000, size: 0x2000 },
            ]
        );
    }

    #[test]
    fn more_reserved_ranges_than_there_is_room_for_are_counted() {
        let mut builder = Builder::new();
        for n in 0..20u64 {
            builder = builder.reserve(n << 20, 0x1000);
        }
        let blob = builder.begin("").end().blob();
        let machine = Machine::read(&Tree::new(&blob).unwrap());
        assert_eq!(machine.reserved_count, 20);
        assert_eq!(machine.reserved().len(), Machine::RESERVED_MAX);
        assert_eq!(machine.reserved()[15], Range { start: 15 << 20, size: 0x1000 });
    }

    #[test]
    fn a_serial_port_nobody_named_is_still_found() {
        // The only usable one is behind nothing: the disabled one and
        // the one on the renumbering bus are passed over.
        let blob = Builder::new()
            .begin("")
            .begin("bus")
            .cells("#address-cells", &[1])
            .cells("ranges", &[0, 1, 2])
            .begin("serial@0")
            .text("compatible", &["arm,pl011"])
            .cells("reg", &[0, 0x100])
            .end()
            .end()
            .begin("serial@9000")
            .text("compatible", &["arm,pl011"])
            .cells("reg", &[0, 0x9000, 0x1000])
            .end()
            .end()
            .blob();
        let machine = Machine::read(&Tree::new(&blob).unwrap());
        assert_eq!(
            machine.serial,
            Some(Serial { registers: Range { start: 0x9000, size: 0x1000 }, clock_hz: None, chosen: false, interrupt: None, ns16550: false })
        );
    }

    #[test]
    fn what_is_disabled_is_not_used() {
        let blob = Builder::new()
            .begin("")
            .begin("serial@1000")
            .text("compatible", &["arm,pl011"])
            .text("status", &["disabled"])
            .cells("reg", &[0, 0x1000, 0x100])
            .end()
            .begin("serial@2000")
            .text("compatible", &["arm,pl011"])
            .text("status", &["okay"])
            .cells("reg", &[0, 0x2000, 0x100])
            .end()
            .begin("memory@0")
            .text("device_type", &["memory"])
            .text("status", &["disabled"])
            .cells("reg", &[0, 0, 0x1000])
            .end()
            .begin("cpus")
            .cells("#address-cells", &[1])
            .cells("#size-cells", &[0])
            .begin("cpu@0")
            .text("device_type", &["cpu"])
            .cells("reg", &[0])
            .end()
            .begin("cpu@1")
            .text("device_type", &["cpu"])
            .text("status", &["fail"])
            .cells("reg", &[1])
            .end()
            .end()
            .end()
            .blob();
        let tree = Tree::new(&blob).unwrap();
        assert!(!tree.find("/serial@1000").unwrap().enabled());
        assert!(tree.find("/serial@2000").unwrap().enabled());
        let machine = Machine::read(&tree);
        assert_eq!(machine.serial.unwrap().registers.start, 0x2000, "the first serial port is disabled");
        assert_eq!(machine.memory_count, 0);
        assert_eq!(machine.cpus(), [0]);
    }

    #[test]
    fn qemus_pci_express_bus_and_its_msi_frame() {
        let machine = Machine::read(&Tree::new(VIRT).unwrap());
        let pci = machine.pci.expect("a PCIe host bridge");
        assert_eq!(pci.ecam, Range { start: 0x40_1000_0000, size: 0x1000_0000 });
        assert_eq!((pci.first_bus, pci.last_bus), (0, 255));
        assert!(pci.coherent);
        assert_eq!(
            pci.windows(),
            [
                PciWindow { space: PciSpace::Io, prefetchable: false, pci: 0, cpu: 0x3eff_0000, size: 0x1_0000 },
                PciWindow { space: PciSpace::Memory32, prefetchable: false, pci: 0x1000_0000, cpu: 0x1000_0000, size: 0x2eff_0000 },
                PciWindow { space: PciSpace::Memory64, prefetchable: false, pci: 0x80_0000_0000, cpu: 0x80_0000_0000, size: 0x80_0000_0000 },
            ]
        );
        assert_eq!(machine.msi_frame, Some(Range { start: 0x802_0000, size: 0x1000 }));
        // GICv3's machine has an ITS instead: no v2m frame.
        let big = Machine::read(&Tree::new(VIRT_BIG).unwrap());
        assert_eq!(big.msi_frame, None);
        assert_eq!(big.its, Some(Range { start: 0x808_0000, size: 0x2_0000 }));
        assert_eq!(machine.its, None);
        // Its PCI bus maps requester IDs to the ITS's device IDs one
        // to one: msi-map = <0 &its 0 0x10000>.
        let pci = big.pci.expect("a PCIe host bridge");
        assert_eq!(pci.msi_map(), [(0, 0, 0x1_0000)]);
        assert_eq!(pci.device_id(0x0300), Some(0x0300));
        // A map that leaves some out, and one that moves them.
        let mut host = PciHost::default();
        assert_eq!(host.device_id(0x0108), Some(0x0108), "no map: the same");
        host.msi_map[0] = (0x0100, 0x2000, 0x100);
        host.msi_map_count = 1;
        assert_eq!(host.device_id(0x0108), Some(0x2008));
        assert_eq!(host.device_id(0x0008), None, "outside the map: no messages");
    }

    #[test]
    fn a_small_ecam_limits_the_buses() {
        let blob = Builder::new()
            .begin("")
            .cells("#address-cells", &[2])
            .cells("#size-cells", &[2])
            .begin("pcie")
            .text("compatible", &["pci-host-ecam-generic"])
            .cells("#address-cells", &[3])
            .cells("#size-cells", &[2])
            .cells("reg", &[0, 0x3000_0000, 0, 0x40_0000])
            .cells("bus-range", &[2, 0xff])
            .cells("ranges", &[0x4200_0000, 0, 0x2000_0000, 0, 0x2000_0000, 0, 0x100_0000, 0, 0, 0, 0, 0, 0, 0])
            .end()
            .end()
            .blob();
        let pci = Machine::read(&Tree::new(&blob).unwrap()).pci.unwrap();
        assert_eq!((pci.first_bus, pci.last_bus), (2, 5), "4 MiB of ECAM: four buses");
        assert!(!pci.coherent);
        assert_eq!(pci.windows(), [PciWindow { space: PciSpace::Memory32, prefetchable: true, pci: 0x2000_0000, cpu: 0x2000_0000, size: 0x100_0000 }]);
    }

    #[test]
    fn an_address_of_three_cells_keeps_its_last_two() {
        // A PCI bus: three cells of address, two of size.
        let blob = Builder::new()
            .begin("")
            .begin("pci")
            .cells("#address-cells", &[3])
            .cells("#size-cells", &[2])
            .bytes("ranges", &[])
            .begin("device")
            .cells("reg", &[0xAAAA, 0x1, 0x2, 0x0, 0x10])
            .end()
            .end()
            .end()
            .blob();
        let device = Tree::new(&blob).unwrap().find("/pci/device").unwrap();
        assert_eq!(device.reg().collect::<Vec<_>>(), [Range { start: 0x1_0000_0002, size: 0x10 }]);
    }

    #[test]
    fn more_memory_ranges_than_there_is_room_for_are_counted() {
        let mut builder = Builder::new().begin("");
        for n in 0..10u32 {
            builder = builder.begin("memory").text("device_type", &["memory"]).cells("reg", &[0, n << 20, 0x1000]).end();
        }
        let blob = builder.end().blob();
        let machine = Machine::read(&Tree::new(&blob).unwrap());
        assert_eq!(machine.memory_count, 10);
        assert_eq!(machine.memory().len(), 8);
    }

    #[test]
    fn nodes_deeper_than_the_limit_are_passed_over() {
        let mut builder = Builder::new().begin("");
        for _ in 0..DEPTH_MAX + 4 {
            builder = builder.begin("down");
        }
        for _ in 0..DEPTH_MAX + 4 {
            builder = builder.end();
        }
        let blob = builder.begin("after").end().end().blob();
        let tree = Tree::new(&blob).unwrap();
        let names: Vec<(usize, &str)> = tree.nodes().map(|node| (node.depth, node.name)).collect();
        assert_eq!(names.len(), 1 + DEPTH_MAX + 1, "the root, sixteen levels, and the node after");
        assert_eq!(names.last(), Some(&(1, "after")));
        assert_eq!(tree.root().unwrap().children().count(), 2);
    }

    /// QEMU 8.2's `virt` machine as `make run-aarch64` starts it (one
    /// Cortex-A72, 512 MiB), cut down to the bytes in use.
    const VIRT: &[u8] = include_bytes!("testdata/qemu-virt.dtb");
    /// The same machine with four CPUs, 2 GiB, a version 3 interrupt
    /// controller, and exception level 2.
    const VIRT_BIG: &[u8] = include_bytes!("testdata/qemu-virt-4cpu-gicv3-el2.dtb");
    /// QEMU 10.2's `virt,iommu=smmuv3` (dumpdtb), K221.
    const VIRT_SMMU: &[u8] = include_bytes!("testdata/qemu-virt-smmuv3.dtb");

    /// QEMU 10.2's RISC-V `virt,aia=aplic-imsic,iommu-sys=on` with four
    /// harts (dumpdtb), rv-iommu-1.
    const VIRT_RISCV_IOMMU: &[u8] = include_bytes!("testdata/qemu-virt-riscv-iommu.dtb");

    /// The same machine with `-device riscv-iommu-pci` instead (dumpdtb),
    /// rv-iommu-2.
    const VIRT_RISCV_IOMMU_PCI: &[u8] = include_bytes!("testdata/qemu-virt-riscv-iommu-pci.dtb");

    #[test]
    fn qemus_risc_v_iommu_as_a_pci_function_is_found_and_left_out_of_its_own_map() {
        let machine = Machine::read(&Tree::new(VIRT_RISCV_IOMMU_PCI).unwrap());
        // 00:01.0, QEMU's first free slot.
        assert_eq!(machine.riscv.pci_iommu, Some(0x08));
        assert_eq!(machine.riscv.iommu, None);
        // Every ID but its own, in two entries.
        let pci = machine.pci.expect("a PCIe host bridge");
        assert_eq!(pci.iommu_map(), [(0, 0, 8), (9, 9, 0xFFF7)]);
        assert_eq!(crate::riscviommu::device_id(pci.iommu_map(), 0x08), None);
        assert_eq!(crate::riscviommu::device_id(pci.iommu_map(), 0x10), Some(0x10));
        assert_eq!(Machine::read(&Tree::new(VIRT_RISCV_IOMMU).unwrap()).riscv.pci_iommu, None);
    }

    #[test]
    fn qemus_risc_v_iommu_and_its_iommu_map_are_found() {
        let machine = Machine::read(&Tree::new(VIRT_RISCV_IOMMU).unwrap());
        assert_eq!(machine.riscv.iommu, Some(Range { start: 0x301_0000, size: 0x1000 }));
        // An entry of no IDs first, as QEMU writes it, then all of them.
        let pci = machine.pci.expect("a PCIe host bridge");
        assert_eq!(pci.iommu_map(), [(0, 0, 0), (0, 0, 0xFFFF)]);
        let imsic = machine.riscv.imsic.expect("the supervisor IMSIC");
        assert_eq!(imsic.files.base, 0x2800_0000);
        assert_eq!(crate::riscviommu::Files::of(&imsic.files), crate::riscviommu::Files { pattern: 0x2_8000, mask: 0b11 });
        assert_eq!(Machine::read(&Tree::new(VIRT_SMMU).unwrap()).riscv.iommu, None);
    }

    /// ARM's SBSA generic watchdog (K223, k223-arm-1): as sbsa-ref places
    /// it (control frame 0x5001_1000, refresh frame 0x5001_0000), the
    /// control frame first as the binding has it. One with a single frame
    /// is not one, and a disabled one is not used.
    #[test]
    fn the_sbsa_watchdogs_two_frames_are_found_in_the_bindings_order() {
        let tree = |status: &str, frames: &[u32]| {
            Builder::new()
                .begin("")
                .cells("#address-cells", &[1])
                .cells("#size-cells", &[1])
                .begin("watchdog@50011000")
                .text("compatible", &["arm,sbsa-gwdt"])
                .text("status", &[status])
                .cells("reg", frames)
                .end()
                .end()
                .blob()
        };
        let blob = tree("okay", &[0x5001_1000, 0x1000, 0x5001_0000, 0x1000]);
        let machine = Machine::read(&Tree::new(&blob).unwrap());
        assert_eq!(
            machine.sbsa_watchdog,
            Some((Range { start: 0x5001_1000, size: 0x1000 }, Range { start: 0x5001_0000, size: 0x1000 }))
        );
        let blob = tree("okay", &[0x5001_1000, 0x1000]);
        assert_eq!(Machine::read(&Tree::new(&blob).unwrap()).sbsa_watchdog, None, "one frame");
        let blob = tree("disabled", &[0x5001_1000, 0x1000, 0x5001_0000, 0x1000]);
        assert_eq!(Machine::read(&Tree::new(&blob).unwrap()).sbsa_watchdog, None, "disabled");
        // QEMU's virt has none.
        assert_eq!(Machine::read(&Tree::new(VIRT).unwrap()).sbsa_watchdog, None);
    }

    #[test]
    fn qemus_smmu_and_its_iommu_map_are_found() {
        let machine = Machine::read(&Tree::new(VIRT_SMMU).unwrap());
        assert_eq!(machine.smmu, Some(Range { start: 0x905_0000, size: 0x2_0000 }));
        let pci = machine.pci.expect("a PCIe host bridge");
        assert_eq!(pci.iommu_map(), [(0, 0, 0x1_0000)]);
        // Without an SMMU, no map.
        let plain = Machine::read(&Tree::new(VIRT_BIG).unwrap());
        assert_eq!(plain.smmu, None);
        assert_eq!(plain.pci.unwrap().iommu_map(), []);
    }

    /// QEMU's `virt` with a Cortex-A15 (k175-armv7-1: dumpdtb, then dtc
    /// to drop the 1 MiB of padding): the generic timer under ARMv7's
    /// name, the GICv2, PSCI by hvc.
    const VIRT_ARMV7: &[u8] = include_bytes!("testdata/qemu-virt-armv7.dtb");

    #[test]
    fn qemus_armv7_machine_is_read() {
        let machine = Machine::read(&Tree::new(VIRT_ARMV7).unwrap());
        assert_eq!(machine.memory(), [Range { start: 0x4000_0000, size: 0x1000_0000 }]);
        assert_eq!(machine.timer_interrupts, [Some(29), Some(30), Some(27), Some(26)], "arm,armv7-timer");
        assert_eq!(machine.interrupt_controller.map(|gic| gic.version), Some(2));
        assert_eq!(machine.firmware_call, Some(FirmwareCall::Hvc));
        assert_eq!(machine.serial.map(|serial| serial.registers.start), Some(0x900_0000));
    }

    #[test]
    fn qemus_machine_is_read() {
        let tree = Tree::new(VIRT).unwrap();
        assert_eq!(tree.reserved().count(), 0);
        let machine = Machine::read(&tree);
        assert_eq!(machine.model, Some("linux,dummy-virt"));
        assert_eq!(machine.memory(), [Range { start: 0x4000_0000, size: 0x2000_0000 }]);
        assert_eq!(machine.cpus(), [0]);
        assert_eq!(
            machine.serial,
            Some(Serial {
                registers: Range { start: 0x900_0000, size: 0x1000 },
                clock_hz: Some(24_000_000),
                chosen: true,
                // "Shared, number 1, level, high": the controller's 33.
                interrupt: Some((33, false)),
                ns16550: false,
            })
        );
        assert_eq!(
            machine.interrupt_controller,
            Some(InterruptController {
                version: 2,
                distributor: Range { start: 0x800_0000, size: 0x1_0000 },
                per_cpu: Range { start: 0x801_0000, size: 0x1_0000 },
            })
        );
        assert_eq!(machine.timer_interrupts, [Some(29), Some(30), Some(27), Some(26)]);
        assert_eq!(machine.firmware_call, Some(FirmwareCall::Hvc));
        // The real-time clock, a PL031.
        assert_eq!(machine.rtc, Some(Range { start: 0x901_0000, size: 0x1000 }));
        assert!(machine.nodes > 40, "{} nodes", machine.nodes);
        // Thirty-two places for virtio devices, 512 bytes each, with
        // the shared interrupts 16 to 47 - numbers 48 to 79.
        let slots = machine.virtio();
        assert_eq!(slots.len(), 32);
        let mut starts: Vec<u64> = slots.iter().map(|slot| slot.registers.start).collect();
        starts.sort_unstable();
        assert_eq!(starts[0], 0xA00_0000);
        assert_eq!(starts[31], 0xA00_3E00);
        for slot in slots {
            assert_eq!(slot.registers.size, 0x200);
            assert!(slot.coherent, "QEMU's virtio devices see the caches (K164)");
            let n = (slot.registers.start - 0xA00_0000) / 0x200;
            assert_eq!(slot.interrupt, Some(48 + n as u32), "slot {n}");
            assert!(slot.edge, "slot {n}");
        }
    }

    #[test]
    fn interrupt_numbers_are_the_controllers_own() {
        assert_eq!(gic_interrupt(1, 11, 0xF08), Some((27, false))); // the virtual timer: private, level
        assert_eq!(gic_interrupt(0, 16, 1), Some((48, true))); // the first virtio slot: shared, rising edge
        assert_eq!(gic_interrupt(0, 1, 4), Some((33, false))); // the serial port: shared, level
    }

    /// K196: numbers the controller cannot have are refused, not
    /// wrapped round - the fuzzer's `interrupts = <0 0xffffffff 4>` gave
    /// interrupt 31.
    #[test]
    fn interrupt_numbers_out_of_the_controllers_range_are_refused() {
        assert_eq!(gic_interrupt(0, 0xffff_ffff, 4), None);
        assert_eq!(gic_interrupt(0, 988, 4), None);
        assert_eq!(gic_interrupt(0, 987, 4), Some((1019, false)));
        assert_eq!(gic_interrupt(1, 16, 4), None);
        assert_eq!(gic_interrupt(1, 15, 4), Some((31, false)));
    }

    #[test]
    fn device_slots_are_found_with_or_without_an_interrupt() {
        let blob = Builder::new()
            .begin("")
            .cells("#address-cells", &[2])
            .cells("#size-cells", &[2])
            .begin("virtio_mmio@a000000")
            .text("compatible", &["virtio,mmio"])
            .cells("reg", &[0, 0xA00_0000, 0, 0x200])
            .cells("interrupts", &[0, 16, 4])
            .end()
            .begin("virtio_mmio@a000200")
            .text("compatible", &["virtio,mmio"])
            .cells("reg", &[0, 0xA00_0200, 0, 0x200])
            .end()
            .begin("virtio_mmio@a000400")
            .text("compatible", &["virtio,mmio"])
            .text("status", &["disabled"])
            .cells("reg", &[0, 0xA00_0400, 0, 0x200])
            .end()
            .begin("virtio_mmio@a000600")
            .text("compatible", &["virtio,mmio"])
            .end()
            .end()
            .blob();
        let machine = Machine::read(&Tree::new(&blob).unwrap());
        assert_eq!(
            machine.virtio(),
            [
                DeviceSlot { registers: Range { start: 0xA00_0000, size: 0x200 }, interrupt: Some(48), edge: false, coherent: false, noncoherent: false },
                DeviceSlot { registers: Range { start: 0xA00_0200, size: 0x200 }, interrupt: None, edge: false, coherent: false, noncoherent: false },
            ]
        );
    }

    #[test]
    fn qemus_bigger_machine_is_read() {
        let machine = Machine::read(&Tree::new(VIRT_BIG).unwrap());
        assert_eq!(machine.memory(), [Range { start: 0x4000_0000, size: 0x8000_0000 }]);
        assert_eq!(machine.cpus(), [0, 1, 2, 3]);
        let controller = machine.interrupt_controller.unwrap();
        assert_eq!(controller.version, 3);
        assert_eq!(controller.per_cpu, Range { start: 0x80A_0000, size: 0xF6_0000 });
        assert_eq!(machine.firmware_call, Some(FirmwareCall::Smc));
        assert_eq!(machine.serial.unwrap().registers.start, 0x900_0000);
    }

    #[test]
    #[cfg_attr(miri, ignore = "no unsafe in this module: Miri checks nothing the test does not (K187)")]
    fn a_damaged_tree_is_never_a_panic() {
        // Cut short at every length: the header may refuse it, or the
        // walk may end early - either is fine; panicking is not.
        for length in 0..VIRT.len() {
            if let Ok(tree) = Tree::new(&VIRT[..length]) {
                let _ = Machine::read(&tree);
            }
        }
        // The right length, with bytes changed: a few thousand different
        // ways, from a fixed seed so that a failure can be repeated.
        let mut seed: u32 = 0x1234_5678;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for _ in 0..4000 {
            let mut blob = VIRT.to_vec();
            for _ in 0..1 + next() % 4 {
                // Past the header's first numbers, or nearly every
                // change would only be refused at the door.
                let at = 8 + next() as usize % (blob.len() - 8);
                blob[at] = next() as u8;
            }
            if let Ok(tree) = Tree::new(&blob) {
                let machine = Machine::read(&tree);
                assert!(machine.nodes <= blob.len(), "more nodes than bytes");
                for node in tree.nodes() {
                    let _ = node.reg().count();
                    let _ = node.children().count();
                }
                let _ = tree.find("/cpus/cpu@0");
            }
        }
    }

    #[test]
    fn errors_say_what_was_found() {
        let text = format!("{}", Error::NotADeviceTree { found: 0x1234 });
        assert_eq!(text, "not a device tree: it begins 0x00001234, not 0xd00dfeed");
    }

    /// A LoongArch machine as QEMU's `virt` describes one (K170,
    /// k170-loong-1): the 16550 at 0x1fe001e0 on the PCH-PIC's line 2, a
    /// level (Linux's IRQ_TYPE_LEVEL_HIGH, 4), the PCH-PIC with its
    /// vector base, and no other controller the kernel reads from the
    /// tree. A second PCH-PIC is not taken (the first wins), and a
    /// PCH-PIC with no registers is none.
    #[test]
    fn a_loongarch_machine() {
        let tree = |second_base: u32, size: u32| {
            Builder::new()
                .begin("")
                .cells("#address-cells", &[2])
                .cells("#size-cells", &[2])
                .begin("chosen")
                .text("stdout-path", &["/serial@1fe001e0"])
                .end()
                .begin("platic@10000000")
                .text("compatible", &["loongson,pch-pic-1.0"])
                .cells("reg", &[0, 0x1000_0000, 0, size])
                .cells("interrupt-controller", &[])
                .cells("#interrupt-cells", &[2])
                .cells("loongson,pic-base-vec", &[0])
                .end()
                .begin("platic@20000000")
                .text("compatible", &["loongson,pch-pic-1.0"])
                .cells("reg", &[0, 0x2000_0000, 0, 0x400])
                .cells("loongson,pic-base-vec", &[second_base])
                .end()
                .begin("serial@1fe001e0")
                .text("compatible", &["ns16550a"])
                .cells("reg", &[0, 0x1fe0_01e0, 0, 0x100])
                .cells("clock-frequency", &[100_000_000])
                .cells("interrupts", &[2, 4])
                .end()
                .end()
                .blob()
        };
        let blob = tree(64, 0x400);
        let machine = Machine::read(&Tree::new(&blob).unwrap());
        assert_eq!(machine.loongarch.pch_pic, Some(PchPic { registers: Range { start: 0x1000_0000, size: 0x400 }, base_vector: 0 }));
        let serial = machine.serial.unwrap();
        assert_eq!((serial.registers.start, serial.interrupt, serial.chosen, serial.ns16550), (0x1fe0_01e0, Some((2, false)), true, true));
        // The first PCH-PIC has no registers: it is none, and the second,
        // with a base of its own, is taken instead.
        let blob = tree(64, 0);
        let machine = Machine::read(&Tree::new(&blob).unwrap());
        assert_eq!(machine.loongarch.pch_pic, Some(PchPic { registers: Range { start: 0x2000_0000, size: 0x400 }, base_vector: 64 }));
        assert!(KERNELS_COMPATIBLE.contains(&"loongson,pch-pic-1.0"), "the controller is the kernel's, never a platform device");
    }

    /// A RISC-V machine as QEMU's `virt` describes one (K169): two CPUs,
    /// each with its own interrupt controller; a PLIC whose contexts
    /// alternate machine and supervisor mode; a 16550 with one interrupt
    /// cell.
    #[test]
    fn a_risc_v_machine() {
        let blob = Builder::new()
            .begin("")
            .begin("chosen")
            .text("stdout-path", &["/soc/serial@10000000"])
            .end()
            .begin("cpus")
            .cells("#address-cells", &[1])
            .cells("#size-cells", &[0])
            .cells("timebase-frequency", &[10_000_000])
            .begin("cpu@0")
            .text("device_type", &["cpu"])
            .text("compatible", &["riscv"])
            .text("riscv,isa-extensions", &["i", "m", "a", "sstc", "svadu", "zicsr"])
            .text("mmu-type", &["riscv,sv39"])
            .cells("reg", &[0])
            .begin("interrupt-controller")
            .text("compatible", &["riscv,cpu-intc"])
            .cells("phandle", &[3])
            .end()
            .end()
            .begin("cpu@1")
            .text("device_type", &["cpu"])
            .text("compatible", &["riscv"])
            .cells("reg", &[1])
            .begin("interrupt-controller")
            .text("compatible", &["riscv,cpu-intc"])
            .cells("phandle", &[1])
            .end()
            .end()
            .end()
            .begin("soc")
            .cells("#address-cells", &[2])
            .cells("#size-cells", &[2])
            .text("ranges", &[])
            .begin("serial@10000000")
            .text("compatible", &["ns16550a"])
            .cells("reg", &[0, 0x1000_0000, 0, 0x100])
            .cells("clock-frequency", &[3_686_400])
            .cells("interrupts", &[10])
            .end()
            .begin("plic@c000000")
            .text("compatible", &["sifive,plic-1.0.0", "riscv,plic0"])
            .cells("reg", &[0, 0xc00_0000, 0, 0x60_0000])
            .cells("riscv,ndev", &[95])
            .cells("interrupts-extended", &[1, 11, 1, 9, 3, 11, 3, 9])
            .end()
            .begin("test@100000")
            .text("compatible", &["sifive,test1", "sifive,test0", "syscon"])
            .cells("reg", &[0, 0x10_0000, 0, 0x1000])
            .end()
            .end()
            .end()
            .blob();
        let machine = Machine::read(&Tree::new(&blob).unwrap());
        assert_eq!(machine.cpus(), [0, 1]);
        assert_eq!(machine.riscv.timebase_hz, Some(10_000_000));
        assert!(machine.riscv.sstc && !machine.riscv.svpbmt);
        assert!(machine.riscv.svadu && !machine.riscv.svade, "Svadu, not Svade (reclaim-recency-1)");
        assert_eq!(machine.riscv.mmu, Some(crate::riscv64::Mode::Sv39), "cpu@0's mmu-type (k169-sv39-1)");
        let plic = machine.riscv.plic.unwrap();
        assert_eq!((plic.registers.start, plic.sources), (0xc00_0000, 95));
        // CPU 0's intc is phandle 3: its supervisor context is the
        // fourth pair; CPU 1's (phandle 1) the second.
        assert_eq!((plic.context(0), plic.context(1), plic.context(2)), (Some(3), Some(1), None));
        assert_eq!(machine.riscv.test_device.map(|range| range.start), Some(0x10_0000));
        assert_eq!(
            machine.serial,
            Some(Serial {
                registers: Range { start: 0x1000_0000, size: 0x100 },
                clock_hz: Some(3_686_400),
                chosen: true,
                interrupt: Some((10, false)),
                ns16550: true,
            })
        );
    }

    /// k206-1: a RISC-V tree as QEMU's `virt` writes it - "dma-coherent"
    /// on the PCI bridge, nothing on the virtio devices or the root.
    /// RISC-V's devices are coherent unless the tree says
    /// "dma-noncoherent"; and the CPU's Zicbom with its block size.
    fn risc_v_tree(cpu: impl Fn(Builder) -> Builder, cpus: impl Fn(Builder) -> Builder, bridge: &str, virtio: Option<&str>) -> Vec<u8> {
        let builder = Builder::new().begin("").cells("#address-cells", &[2]).cells("#size-cells", &[2]).begin("cpus");
        let builder = cpus(builder.cells("#address-cells", &[1]).cells("#size-cells", &[0]).cells("timebase-frequency", &[10_000_000]));
        let builder = builder.begin("cpu@0").text("device_type", &["cpu"]).text("compatible", &["riscv"]).cells("reg", &[0]);
        let mut builder = cpu(builder).end().end().begin("soc").cells("#address-cells", &[2]).cells("#size-cells", &[2]).text("ranges", &[]);
        builder = builder.begin("virtio_mmio@10001000").text("compatible", &["virtio,mmio"]).cells("reg", &[0, 0x1000_1000, 0, 0x1000]);
        if let Some(property) = virtio {
            builder = builder.bytes(property, &[]);
        }
        builder = builder.end().end().begin("pci@30000000").text("compatible", &["pci-host-ecam-generic"]);
        builder = builder.cells("#address-cells", &[3]).cells("#size-cells", &[2]).cells("reg", &[0, 0x3000_0000, 0, 0x1000_0000]);
        if !bridge.is_empty() {
            builder = builder.bytes(bridge, &[]);
        }
        builder.end().end().blob()
    }

    #[test]
    fn risc_v_devices_see_the_caches_unless_the_tree_says_not() {
        let none = |builder: Builder| builder;
        let machine_of = |bridge: &str, virtio: Option<&str>| {
            let blob = risc_v_tree(none, none, bridge, virtio);
            let machine = Machine::read(&Tree::new(&blob).unwrap());
            (machine.virtio()[0].coherent, machine.pci.unwrap().coherent)
        };
        assert_eq!(machine_of("dma-coherent", None), (true, true), "QEMU's virt: the virtio device says nothing");
        assert_eq!(machine_of("", None), (true, true), "nothing said anywhere: RISC-V's default");
        assert_eq!(machine_of("dma-noncoherent", Some("dma-noncoherent")), (false, false), "the board says not (riscv64-pci-test's NONCOHERENT tree)");
        assert_eq!(machine_of("dma-coherent", Some("dma-noncoherent")), (false, true));
        // The same tree without a RISC-V CPU: AArch64's default, not coherent.
        let blob = Builder::new()
            .begin("")
            .cells("#address-cells", &[2])
            .cells("#size-cells", &[2])
            .begin("virtio_mmio@10001000")
            .text("compatible", &["virtio,mmio"])
            .cells("reg", &[0, 0x1000_1000, 0, 0x1000])
            .end()
            .end()
            .blob();
        assert!(!Machine::read(&Tree::new(&blob).unwrap()).virtio()[0].coherent);
    }

    #[test]
    fn zicbom_is_used_only_with_a_block_size_the_tree_gives() {
        let none = |builder: Builder| builder;
        let block = |cpu: &dyn Fn(Builder) -> Builder, cpus: &dyn Fn(Builder) -> Builder| {
            let blob = risc_v_tree(cpu, cpus, "dma-coherent", None);
            Machine::read(&Tree::new(&blob).unwrap()).riscv.cbom_block
        };
        let extensions = |builder: Builder| builder.text("riscv,isa-extensions", &["i", "m", "a", "zicbom", "zicsr"]);
        assert_eq!(block(&|b| extensions(b).cells("riscv,cbom-block-size", &[64]), &none), 64, "QEMU's virt");
        assert_eq!(block(&extensions, &|b| b.cells("riscv,cbom-block-size", &[128])), 128, "the size on `cpus`, for all");
        assert_eq!(block(&extensions, &none), 0, "Zicbom without a size");
        assert_eq!(block(&|b| extensions(b).cells("riscv,cbom-block-size", &[48]), &none), 0, "a size that is not a power of two");
        assert_eq!(block(&|b| b.cells("riscv,cbom-block-size", &[64]), &none), 0, "a size without Zicbom");
        assert_eq!(block(&|b| b.text("riscv,isa", &["rv64imac_zicbom_zicsr"]).cells("riscv,cbom-block-size", &[64]), &none), 64, "the older riscv,isa string");
        assert_eq!(block(&|b| b.text("riscv,isa", &["rv64imac_zicboz"]).cells("riscv,cbom-block-size", &[64]), &none), 0, "Zicboz is not Zicbom");
    }

    /// The same machine with `aia=aplic-imsic` (rv-aia-1): no PLIC; an
    /// IMSIC and an APLIC for each privilege level, the machine level's
    /// first, as QEMU lists them; the serial port's interrupt in two
    /// cells (source, kind). Only the supervisor's are the kernel's.
    #[test]
    fn a_risc_v_machine_with_the_aia() {
        let blob = Builder::new()
            .begin("")
            .begin("cpus")
            .cells("#address-cells", &[1])
            .cells("#size-cells", &[0])
            .cells("timebase-frequency", &[10_000_000])
            .begin("cpu@0")
            .text("device_type", &["cpu"])
            .text("compatible", &["riscv"])
            .text("riscv,isa-extensions", &["i", "m", "a", "ssaia", "zicsr"])
            .cells("reg", &[0])
            .begin("interrupt-controller")
            .text("compatible", &["riscv,cpu-intc"])
            .cells("phandle", &[2])
            .end()
            .end()
            .begin("cpu@1")
            .text("device_type", &["cpu"])
            .text("compatible", &["riscv"])
            .cells("reg", &[1])
            .begin("interrupt-controller")
            .text("compatible", &["riscv,cpu-intc"])
            .cells("phandle", &[1])
            .end()
            .end()
            .end()
            .begin("soc")
            .cells("#address-cells", &[2])
            .cells("#size-cells", &[2])
            .text("ranges", &[])
            .begin("serial@10000000")
            .text("compatible", &["ns16550a"])
            .cells("reg", &[0, 0x1000_0000, 0, 0x100])
            .cells("interrupts", &[10, 4])
            .end()
            .begin("imsics@24000000")
            .text("compatible", &["qemu,imsics", "riscv,imsics"])
            .cells("reg", &[0, 0x2400_0000, 0, 0x2000])
            .cells("riscv,num-ids", &[255])
            .cells("interrupts-extended", &[1, 11, 2, 11])
            .cells("phandle", &[8])
            .end()
            .begin("imsics@28000000")
            .text("compatible", &["qemu,imsics", "riscv,imsics"])
            .cells("reg", &[0, 0x2800_0000, 0, 0x2000])
            .cells("riscv,num-ids", &[255])
            .cells("interrupts-extended", &[1, 9, 2, 9])
            .cells("phandle", &[9])
            .end()
            .begin("aplic@c000000")
            .text("compatible", &["riscv,aplic"])
            .cells("reg", &[0, 0xc00_0000, 0, 0x8000])
            .cells("riscv,num-sources", &[96])
            .cells("msi-parent", &[8])
            .end()
            .begin("aplic@d000000")
            .text("compatible", &["riscv,aplic"])
            .cells("reg", &[0, 0xd00_0000, 0, 0x8000])
            .cells("riscv,num-sources", &[96])
            .cells("msi-parent", &[9])
            .end()
            .end()
            .end()
            .blob();
        let machine = Machine::read(&Tree::new(&blob).unwrap());
        assert_eq!(machine.riscv.plic, None);
        assert!(machine.riscv.ssaia);
        let imsic = machine.riscv.imsic.unwrap();
        assert_eq!((imsic.files.base, imsic.ids, imsic.phandle), (0x2800_0000, 255, 9));
        // CPU 0's controller is phandle 2, listed second: file 1;
        // CPU 1's (phandle 1) file 0.
        assert_eq!((imsic.file(0), imsic.file(1), imsic.file(2)), (Some(1), Some(0), None));
        assert_eq!(imsic.files.address(1), 0x2800_1000);
        let aplic = machine.riscv.aplic.unwrap();
        assert_eq!((aplic.registers.start, aplic.sources), (0xd00_0000, 96));
        // Two cells: source 10, a level (4).
        assert_eq!(machine.serial.unwrap().interrupt, Some((10, false)));
    }
}
