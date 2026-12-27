//! Arm's System Control and Management Interface (K243 on ARM,
//! k243-sensors-1): how an ARM machine's OS asks its system control
//! processor - the firmware on a small core beside the CPUs (Arm's SCP,
//! a TF-A or OP-TEE service) - for what only it can see: temperatures
//! (the sensor management protocol, 0x15) and the CPUs' performance
//! levels (the performance domain management protocol, 0x13). Arm's
//! specification is DEN0056 (SCMI 3.x); Linux's drivers/firmware/
//! arm_scmi reads the same messages.
//!
//! **The transport** here is the shared memory one (SMT, DEN0056 5.1)
//! rung by an SMC or HVC (the devicetree binding `arm,scmi-smc`): a page
//! both sides see, holding one message at a time, and a firmware call
//! with the channel's function id (`arm,smc-id`) that tells the platform
//! a message is there. The platform answers in the same page and marks
//! the channel free. `Mailbox` is what the transport asks of a machine -
//! the page's words, the doorbell, a pause between polls - so that the
//! protocol is tested on the host against a simulated platform (the
//! tests' `FakePlatform`), as QEMU's `virt` has no SCMI server.
//!
//! Other transports are read from the tree and said, not driven: a
//! mailbox controller's doorbell (`arm,scmi` with `mboxes`: Arm's MHU, a
//! driver of its own), OP-TEE's (`linaro,scmi-optee`), virtio's
//! (`arm,scmi-virtio`), and `arm,scmi-smc-param` (the page's address in
//! the call's arguments). ACPI describes no SCMI channel (its ARM
//! machines use PCC and CPPC instead), so only the tree is read.
//!
//! **What is asked:**
//! - the base protocol (0x10): its version, and which protocols the
//!   platform implements (BASE_DISCOVER_LIST_PROTOCOLS);
//! - the sensors (0x15): how many (PROTOCOL_ATTRIBUTES), each one's
//!   id, name, unit and scale (SENSOR_DESCRIPTION_GET, page by page as
//!   the platform returns them), and a reading (SENSOR_READING_GET,
//!   synchronous); a temperature in degrees Celsius is any unit 2
//!   sensor, its value × 10^scale;
//! - the performance domains (0x13): each one's name and whether its
//!   limits may be set (PERFORMANCE_DOMAIN_ATTRIBUTES), its current
//!   level (PERFORMANCE_LEVEL_GET), and PERFORMANCE_LIMITS_SET - what a
//!   thermal policy asks to throttle the CPUs on such a machine (K157's
//!   policy owns when; this only says how).
//!
//! Nothing here touches a machine: arch/aarch64/thermal.rs gives it the
//! page and the firmware call.

use crate::devicetree::{Node, Tree};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// The protocols (DEN0056 4.1).
pub const BASE: u8 = 0x10;
pub const PERFORMANCE: u8 = 0x13;
pub const SENSOR: u8 = 0x15;

/// Messages every protocol has.
pub const PROTOCOL_VERSION: u8 = 0x0;
pub const PROTOCOL_ATTRIBUTES: u8 = 0x1;
/// The base protocol's.
pub const BASE_DISCOVER_LIST_PROTOCOLS: u8 = 0xB;
/// The sensor protocol's.
pub const SENSOR_DESCRIPTION_GET: u8 = 0x3;
pub const SENSOR_READING_GET: u8 = 0x6;
/// The performance protocol's.
pub const PERFORMANCE_DOMAIN_ATTRIBUTES: u8 = 0x3;
pub const PERFORMANCE_LIMITS_SET: u8 = 0x5;
pub const PERFORMANCE_LEVEL_GET: u8 = 0x8;

/// The shared memory area's fields (DEN0056 5.1.2), byte offsets.
pub const SMT_STATUS: usize = 0x04;
pub const SMT_FLAGS: usize = 0x10;
pub const SMT_LENGTH: usize = 0x14;
pub const SMT_HEADER: usize = 0x18;
pub const SMT_PAYLOAD: usize = 0x1C;
/// Channel status: the platform is done with it (the agent may write),
/// and the transfer failed.
pub const STATUS_FREE: u32 = 1;
pub const STATUS_ERROR: u32 = 2;
/// The smallest area worth using: the header and 25 words of payload
/// (a sensor description page of three descriptors) - Linux's shmem
/// is 128 bytes at the least too.
pub const SMT_MIN: usize = 0x80;
/// How many times `wait` is asked before a call gives up: with
/// arch/aarch64's 10 us pause, 100 ms - a platform answers a sensor
/// reading in well under a millisecond.
pub const POLLS: u32 = 10_000;

/// The unit of a temperature sensor (DEN0056 4.7.2.5, table 21).
pub const UNIT_CELSIUS: u8 = 2;
/// The most sensors and domains kept: a SoC has tens.
pub const SENSORS_MAX: usize = 64;
pub const DOMAINS_MAX: usize = 32;

/// What went wrong with a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The platform answered with this status (`status_name`).
    Status(i32),
    /// The channel never came free: before the call (a transfer still
    /// going), or after it (no answer).
    Busy,
    NoAnswer,
    /// The platform marked the transfer failed.
    Transfer,
    /// The answer is not this call's (another message id, protocol or
    /// token), or too short for what it must hold, or longer than the
    /// area.
    WrongAnswer,
    Short,
    /// The message does not fit the area.
    TooLong,
    /// The firmware call itself was refused: SMCCC's NOT_SUPPORTED in
    /// x0 - no SCMI server behind the channel's function id. Never
    /// asked again.
    Unsupported,
}

/// SCMI's status codes (DEN0056 4.1.4).
pub fn status_name(status: i32) -> &'static str {
    match status {
        0 => "success",
        -1 => "not supported",
        -2 => "invalid parameters",
        -3 => "denied",
        -4 => "not found",
        -5 => "out of range",
        -6 => "busy",
        -7 => "communications error",
        -8 => "generic error",
        -9 => "hardware error",
        -10 => "protocol error",
        _ => "an error not in the specification",
    }
}

impl Error {
    pub fn describe(self) -> String {
        match self {
            Error::Status(s) => format!("the platform said {} ({s})", status_name(s)),
            Error::Busy => String::from("the channel was busy before the call"),
            Error::NoAnswer => String::from("the platform did not answer (the channel stayed busy)"),
            Error::Transfer => String::from("the platform marked the transfer failed"),
            Error::WrongAnswer => String::from("the answer was not this call's"),
            Error::Short => String::from("the answer was too short"),
            Error::TooLong => String::from("the message does not fit the shared memory"),
            Error::Unsupported => String::from("the firmware does not know the channel's function id (SMCCC NOT_SUPPORTED)"),
        }
    }
}

/// A message header (DEN0056 4.1.2): message id bits 7:0, type bits 9:8
/// (0, a command), protocol bits 17:10, token bits 27:18.
pub fn header(protocol: u8, message: u8, token: u16) -> u32 {
    u32::from(message) | u32::from(protocol) << 10 | u32::from(token & 0x3FF) << 18
}

/// What the shared memory transport asks of a machine.
pub trait Mailbox {
    /// The area's size in bytes.
    fn size(&self) -> usize;
    /// The 32-bit word at byte `offset` (a multiple of 4, inside it).
    fn read(&mut self, offset: usize) -> u32;
    fn write(&mut self, offset: usize, value: u32);
    /// Tells the platform a message is there (the SMC or HVC): false if
    /// the firmware answered the call itself with SMCCC's NOT_SUPPORTED.
    fn ring(&mut self) -> bool;
    /// One pause between two looks at the channel's status.
    fn pause(&mut self);
}

/// One channel to the platform, over the shared memory transport.
pub struct Channel<M: Mailbox> {
    pub mailbox: M,
    token: u16,
}

impl<M: Mailbox> Channel<M> {
    pub fn new(mailbox: M) -> Channel<M> {
        Channel { mailbox, token: 0 }
    }

    fn wait_free(&mut self) -> bool {
        for _ in 0..POLLS {
            if self.mailbox.read(SMT_STATUS) & STATUS_FREE != 0 {
                return true;
            }
            self.mailbox.pause();
        }
        false
    }

    /// Sends `message` of `protocol` with `payload` (words) and waits for
    /// the answer: its words after the status, at most `answer.len()` of
    /// them kept; returns how many the platform gave. A status other
    /// than success is `Error::Status`.
    pub fn call(&mut self, protocol: u8, message: u8, payload: &[u32], answer: &mut [u32]) -> Result<usize, Error> {
        let size = self.mailbox.size();
        if SMT_PAYLOAD + 4 * payload.len() > size {
            return Err(Error::TooLong);
        }
        if !self.wait_free() {
            return Err(Error::Busy);
        }
        self.token = (self.token + 1) & 0x3FF;
        let sent = header(protocol, message, self.token);
        // Polled: no completion interrupt asked for (flags bit 0 clear).
        self.mailbox.write(SMT_FLAGS, 0);
        self.mailbox.write(SMT_LENGTH, 4 + 4 * payload.len() as u32);
        self.mailbox.write(SMT_HEADER, sent);
        for (n, word) in payload.iter().enumerate() {
            self.mailbox.write(SMT_PAYLOAD + 4 * n, *word);
        }
        // Busy, the error bit cleared: the platform's from here.
        self.mailbox.write(SMT_STATUS, 0);
        if !self.mailbox.ring() {
            return Err(Error::Unsupported);
        }
        if !self.wait_free() {
            return Err(Error::NoAnswer);
        }
        if self.mailbox.read(SMT_STATUS) & STATUS_ERROR != 0 {
            return Err(Error::Transfer);
        }
        // The answer's header is the command's (DEN0056 4.1.2).
        if self.mailbox.read(SMT_HEADER) != sent {
            return Err(Error::WrongAnswer);
        }
        let length = self.mailbox.read(SMT_LENGTH) as usize;
        // The header and the status at the least, and inside the area.
        if length < 8 {
            return Err(Error::Short);
        }
        if SMT_HEADER + length > size {
            return Err(Error::WrongAnswer);
        }
        let status = self.mailbox.read(SMT_PAYLOAD) as i32;
        if status != 0 {
            return Err(Error::Status(status));
        }
        let words = (length - 8) / 4;
        for (n, slot) in answer.iter_mut().enumerate().take(words) {
            *slot = self.mailbox.read(SMT_PAYLOAD + 4 + 4 * n);
        }
        Ok(words)
    }

    /// `call`, needing at least `need` words back.
    fn ask(&mut self, protocol: u8, message: u8, payload: &[u32], answer: &mut [u32], need: usize) -> Result<usize, Error> {
        let got = self.call(protocol, message, payload, answer)?;
        if got < need {
            return Err(Error::Short);
        }
        Ok(got)
    }

    /// A protocol's version: (major, minor).
    pub fn version(&mut self, protocol: u8) -> Result<(u16, u16), Error> {
        let mut w = [0u32; 1];
        self.ask(protocol, PROTOCOL_VERSION, &[], &mut w, 1)?;
        Ok(((w[0] >> 16) as u16, w[0] as u16))
    }

    /// The protocols the platform implements besides the base one
    /// (BASE_DISCOVER_LIST_PROTOCOLS, asked until it has given them all:
    /// four to a word, as many as BASE's PROTOCOL_ATTRIBUTES counts).
    pub fn protocols(&mut self) -> Result<Vec<u8>, Error> {
        let mut w = [0u32; 1];
        self.ask(BASE, PROTOCOL_ATTRIBUTES, &[], &mut w, 1)?;
        let count = (w[0] & 0xFF) as usize;
        let mut found = Vec::new();
        while found.len() < count {
            let mut page = [0u32; 16];
            let got = self.ask(BASE, BASE_DISCOVER_LIST_PROTOCOLS, &[found.len() as u32], &mut page, 1)?;
            let given = page[0] as usize;
            // Nothing given while some are still to come: a platform
            // that would be asked forever. Words it counts and did not
            // send: an answer cut short.
            if given == 0 || got < 1 + given.div_ceil(4) {
                return Err(Error::Short);
            }
            // Only what `page` holds is taken (the platform may give
            // more than its 15 words of ids); the rest is asked for
            // again from there.
            let held = 4 * (got.min(page.len()) - 1);
            for n in 0..given.min(held).min(count - found.len()) {
                found.push((page[1 + n / 4] >> (8 * (n % 4))) as u8);
            }
        }
        Ok(found)
    }
}

/// The 16-byte name in words `w` (NUL-padded ASCII), as a string.
fn name_of(w: &[u32]) -> String {
    let bytes: Vec<u8> = w.iter().flat_map(|word| word.to_le_bytes()).take_while(|&b| b != 0).collect();
    bytes.iter().map(|&b| if b.is_ascii_graphic() || b == b' ' { b as char } else { '?' }).collect()
}

/// One sensor, as described.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sensor {
    pub id: u32,
    pub name: String,
    /// Its unit (UNIT_CELSIUS for a temperature) and the power of ten
    /// its readings are in (a signed 5-bit field).
    pub unit: u8,
    pub scale: i8,
}

impl Sensor {
    pub fn is_temperature(&self) -> bool {
        self.unit == UNIT_CELSIUS
    }
}

/// The sensor protocol's major version from which a descriptor may
/// carry extended attributes (DEN0056 4.7.2.5: SCMI 3.0's sensor 2.0).
const EXTENDED_FROM: u16 = 2;
/// A descriptor's words: id, attributes low and high, its name; and the
/// extended attributes' six more (power, resolution, the range's four).
const DESCRIPTOR_WORDS: usize = 7;
const EXTENDED_WORDS: usize = 6;

/// Every sensor the platform describes (SENSOR_DESCRIPTION_GET, page by
/// page), SENSORS_MAX at most, with the sensor protocol's version.
pub fn sensors<M: Mailbox>(channel: &mut Channel<M>) -> Result<((u16, u16), Vec<Sensor>), Error> {
    let version = channel.version(SENSOR)?;
    let mut w = [0u32; 1];
    channel.ask(SENSOR, PROTOCOL_ATTRIBUTES, &[], &mut w, 1)?;
    let count = ((w[0] & 0xFFFF) as usize).min(SENSORS_MAX);
    let mut found = Vec::new();
    while found.len() < count {
        let mut page = [0u32; 64];
        let got = channel.ask(SENSOR, SENSOR_DESCRIPTION_GET, &[found.len() as u32], &mut page, 1)?;
        let returned = (page[0] & 0xFFF) as usize;
        if returned == 0 {
            return Err(Error::Short);
        }
        let mut at = 1;
        for _ in 0..returned {
            if at + DESCRIPTOR_WORDS > got.min(page.len()) {
                return Err(Error::Short);
            }
            let (id, low, high) = (page[at], page[at + 1], page[at + 2]);
            let name = name_of(&page[at + 3..at + 7]);
            at += DESCRIPTOR_WORDS;
            // Bit 31 of the low attributes: extended attributes follow.
            if version.0 >= EXTENDED_FROM && low & (1 << 31) != 0 {
                at += EXTENDED_WORDS;
                if at > got.min(page.len()) {
                    return Err(Error::Short);
                }
            }
            // The scale: bits 15:11, a signed 5-bit power of ten.
            let raw = ((high >> 11) & 0x1F) as i8;
            let scale = if raw & 0x10 != 0 { raw - 0x20 } else { raw };
            if found.len() < count {
                found.push(Sensor { id, name, unit: high as u8, scale });
            }
        }
    }
    Ok((version, found))
}

/// Sensor `id`'s reading, synchronous (flags 0): the 64-bit value, in
/// its unit × 10^scale.
pub fn read_sensor<M: Mailbox>(channel: &mut Channel<M>, id: u32) -> Result<i64, Error> {
    let mut w = [0u32; 2];
    channel.ask(SENSOR, SENSOR_READING_GET, &[id, 0], &mut w, 2)?;
    Ok((u64::from(w[0]) | u64::from(w[1]) << 32) as i64)
}

/// A reading of a sensor in degrees Celsius × 10^scale, in millidegrees
/// (rounded toward minus infinity, as dtthermal's trips are compared),
/// or None if it does not fit an i32 (±2 million degrees: no sensor).
pub fn millicelsius(value: i64, scale: i8) -> Option<i32> {
    let power = i32::from(scale) + 3;
    let milli = if power >= 0 {
        10i64.checked_pow(power as u32).and_then(|p| value.checked_mul(p))?
    } else {
        // 10^-power at most 10^13 here (scale -16): fits an i64.
        value.div_euclid(10i64.pow((-power) as u32))
    };
    i32::try_from(milli).ok()
}

/// One performance domain (a cluster of CPUs that run at one level).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Domain {
    pub id: u32,
    pub name: String,
    /// Whether the OS may set its limits, and its level.
    pub limits: bool,
    pub level: bool,
    /// Its sustained level, and that level's frequency in kHz.
    pub sustained_level: u32,
    pub sustained_khz: u32,
}

/// Every performance domain, DOMAINS_MAX at most.
pub fn domains<M: Mailbox>(channel: &mut Channel<M>) -> Result<Vec<Domain>, Error> {
    let mut w = [0u32; 1];
    channel.ask(PERFORMANCE, PROTOCOL_ATTRIBUTES, &[], &mut w, 1)?;
    let count = ((w[0] & 0xFFFF) as usize).min(DOMAINS_MAX);
    let mut found = Vec::new();
    for id in 0..count as u32 {
        // Attributes, rate limit, sustained kHz, sustained level, name.
        let mut a = [0u32; 8];
        channel.ask(PERFORMANCE, PERFORMANCE_DOMAIN_ATTRIBUTES, &[id], &mut a, 8)?;
        found.push(Domain { id, name: name_of(&a[4..8]), limits: a[0] & (1 << 31) != 0, level: a[0] & (1 << 30) != 0, sustained_level: a[3], sustained_khz: a[2] });
    }
    Ok(found)
}

/// Domain `domain`'s current performance level.
pub fn level_get<M: Mailbox>(channel: &mut Channel<M>, domain: u32) -> Result<u32, Error> {
    let mut w = [0u32; 1];
    channel.ask(PERFORMANCE, PERFORMANCE_LEVEL_GET, &[domain], &mut w, 1)?;
    Ok(w[0])
}

/// Sets domain `domain`'s limits: its level kept between `min` and
/// `max` - how a thermal policy throttles the CPUs of an SCMI machine.
/// Refused (not sent) where `min` is over `max`.
pub fn limits_set<M: Mailbox>(channel: &mut Channel<M>, domain: u32, max: u32, min: u32) -> Result<(), Error> {
    if min > max {
        return Err(Error::Status(-2));
    }
    channel.call(PERFORMANCE, PERFORMANCE_LIMITS_SET, &[domain, max, min], &mut []).map(|_| ())
}

/// How a tree's SCMI node says its channel is reached.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Transport {
    /// `arm,scmi-smc`: the shared memory at `shmem` (address, size), rung
    /// by a firmware call with `function` in x0 - through the conduit
    /// PSCI uses (SMCCC's: the tree's psci `method`).
    Smc { function: u32, shmem: (u64, u64) },
    /// A transport read but not driven, and why.
    Other(&'static str),
}

/// The tree's SCMI node, as read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Described {
    pub node: String,
    pub transport: Transport,
    /// The sensor protocol's node (`protocol@15`) phandle, which a
    /// thermal zone's `thermal-sensors` names, if it has one; whether a
    /// performance protocol node (`protocol@13`) is there.
    pub sensor_phandle: Option<u32>,
    pub sensors: bool,
    pub performance: bool,
}

/// The kinds of SCMI node, by `compatible`.
const SMC: &str = "arm,scmi-smc";
const OTHERS: [(&str, &str); 4] = [
    ("arm,scmi-smc-param", "the shared memory's address passed in the call (arm,scmi-smc-param) - not driven yet"),
    ("arm,scmi", "a mailbox controller's doorbell (mboxes) - no driver for it"),
    ("linaro,scmi-optee", "through OP-TEE - not driven"),
    ("arm,scmi-virtio", "over virtio - not driven"),
];

/// The tree's SCMI node, if it has one: Ok with its transport and
/// protocols, or Err saying what is missing from an `arm,scmi-smc` node
/// (its function id, or a shared memory area of `arm,scmi-shmem` big
/// enough).
pub fn find(tree: &Tree) -> Option<Result<Described, String>> {
    let (node, transport) = match tree.compatible(SMC) {
        Some(node) if node.enabled() => {
            let transport = smc_transport(tree, &node);
            (node, transport)
        }
        _ => {
            let (node, why) = OTHERS.iter().find_map(|(compatible, why)| tree.compatible(compatible).filter(|n| n.enabled()).map(|n| (n, *why)))?;
            (node, Ok(Transport::Other(why)))
        }
    };
    let transport = match transport {
        Ok(t) => t,
        Err(why) => return Some(Err(format!("{}: {why}", node.name))),
    };
    let protocol = |id: u32| node.children().find(|c| c.enabled() && c.reg().next().is_some_and(|r| r.start == u64::from(id)));
    let sensor = protocol(u32::from(SENSOR));
    Some(Ok(Described {
        node: String::from(node.name),
        transport,
        sensor_phandle: sensor.as_ref().and_then(|s| s.number("phandle")),
        sensors: sensor.is_some(),
        performance: protocol(u32::from(PERFORMANCE)).is_some(),
    }))
}

/// The SMCCC owners an SCMI channel's function id may belong to
/// (DEN0028, table 6-4): the SiP's, the OEM's and a hypervisor's vendor
/// service. A standard service's (PSCI's, owner 4) or the Arm
/// architecture's would do something else entirely - a tree that names
/// PSCI's SYSTEM_OFF as its doorbell would switch the machine off.
const SMC_OWNERS: [(u32, &str); 3] = [(2, "SiP"), (3, "OEM"), (6, "vendor hypervisor")];

/// Whether `function` may ring an SCMI channel: a fast call (bit 31)
/// whose owner (bits 29:24) is one of SMC_OWNERS.
pub fn smc_function_ok(function: u32) -> Result<(), String> {
    let owner = (function >> 24) & 0x3F;
    if function & (1 << 31) == 0 {
        return Err(format!("its arm,smc-id {function:#x} is not an SMCCC fast call (bit 31 clear) - refused"));
    }
    if !SMC_OWNERS.iter().any(|(o, _)| *o == owner) {
        return Err(format!("its arm,smc-id {function:#x} belongs to SMCCC owner {owner}, not the SiP, an OEM or a vendor hypervisor - refused"));
    }
    Ok(())
}

fn smc_transport(tree: &Tree, node: &Node) -> Result<Transport, String> {
    let function = node.number("arm,smc-id").ok_or_else(|| String::from("no arm,smc-id"))?;
    smc_function_ok(function)?;
    let phandle = node.number("shmem").ok_or_else(|| String::from("no shmem"))?;
    let area = tree.by_phandle(phandle).ok_or_else(|| format!("its shmem (phandle {phandle:#x}) is not in the tree"))?;
    if !area.is_compatible("arm,scmi-shmem") {
        return Err(format!("its shmem {} is not arm,scmi-shmem", area.name));
    }
    let range = area.reg().next().ok_or_else(|| format!("its shmem {} has no reg", area.name))?;
    if range.size < SMT_MIN as u64 {
        return Err(format!("its shmem {} is {} bytes, under the {SMT_MIN} a message needs", area.name, range.size));
    }
    if range.start % 4 != 0 {
        return Err(format!("its shmem {} at {:#x} is not word-aligned", area.name, range.start));
    }
    Ok(Transport::Smc { function, shmem: (range.start, range.size) })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::devicetree::tests::Builder;
    use alloc::vec;

    /// A platform as a system control processor answers (DEN0056),
    /// behind a shared memory area: `ring` reads the message there and
    /// writes the answer, as the firmware's SMC handler would.
    pub(crate) struct FakePlatform {
        pub memory: Vec<u32>,
        /// Sensors: id, name, attributes high (unit and scale), reading;
        /// with extended attributes in their descriptors.
        pub sensors: Vec<(u32, &'static str, u32, i64)>,
        pub sensor_version: u32,
        pub extended: bool,
        /// Descriptors given per page at most.
        pub page: usize,
        pub domains: Vec<(&'static str, u32)>,
        pub limits: Vec<(u32, u32, u32)>,
        pub protocols: Vec<u8>,
        /// Protocol ids given per BASE_DISCOVER_LIST_PROTOCOLS at most.
        pub protocols_page: usize,
        /// The firmware refuses the call (SMCCC NOT_SUPPORTED).
        pub unsupported: bool,
        /// Misbehaviour: never answer; mark the transfer failed; answer
        /// with another token; give a page of no descriptors; answer
        /// with this length.
        pub silent: bool,
        pub failing: bool,
        pub wrong_token: bool,
        pub empty_page: bool,
        pub length: Option<u32>,
        pub rings: usize,
    }

    impl FakePlatform {
        pub(crate) fn new() -> FakePlatform {
            FakePlatform {
                memory: vec![0; 0x100 / 4],
                sensors: vec![
                    (0, "soc-thermal", 2 | (0x1D << 11), 41_250), // 41.250 °C, scale -3
                    (3, "volt-core", 5, 900),                     // volts, not a temperature
                    (7, "gpu-thermal", 2, 48),                    // 48 °C, scale 0
                ],
                sensor_version: 0x0003_0000,
                extended: true,
                page: 2,
                domains: vec![("big", 0x8000_0000), ("little", 0)],
                limits: Vec::new(),
                protocols: vec![SENSOR, PERFORMANCE, 0x14],
                protocols_page: 2,
                unsupported: false,
                silent: false,
                failing: false,
                wrong_token: false,
                empty_page: false,
                length: None,
                rings: 0,
            }
            .freed()
        }

        fn freed(mut self) -> FakePlatform {
            self.memory[SMT_STATUS / 4] = STATUS_FREE;
            self
        }

        fn answer(&mut self, words: &[u32]) {
            for (n, w) in words.iter().enumerate() {
                self.memory[SMT_PAYLOAD / 4 + n] = *w;
            }
            self.memory[SMT_LENGTH / 4] = self.length.unwrap_or(4 + 4 * words.len() as u32);
        }
    }

    fn name_words(name: &str) -> [u32; 4] {
        let mut bytes = [0u8; 16];
        bytes[..name.len()].copy_from_slice(name.as_bytes());
        core::array::from_fn(|n| u32::from_le_bytes([bytes[4 * n], bytes[4 * n + 1], bytes[4 * n + 2], bytes[4 * n + 3]]))
    }

    impl Mailbox for FakePlatform {
        fn size(&self) -> usize {
            self.memory.len() * 4
        }
        fn read(&mut self, offset: usize) -> u32 {
            self.memory[offset / 4]
        }
        fn write(&mut self, offset: usize, value: u32) {
            self.memory[offset / 4] = value;
        }
        fn pause(&mut self) {}
        fn ring(&mut self) -> bool {
            self.rings += 1;
            if self.unsupported {
                return false;
            }
            if self.silent {
                return true;
            }
            let h = self.memory[SMT_HEADER / 4];
            let (message, protocol) = ((h & 0xFF) as u8, ((h >> 10) & 0xFF) as u8);
            let arg = |n: usize, m: &Vec<u32>| m[SMT_PAYLOAD / 4 + n];
            let a0 = arg(0, &self.memory);
            let mut out: Vec<u32> = vec![0];
            match (protocol, message) {
                (BASE, PROTOCOL_VERSION) => out.push(0x0002_0000),
                (BASE, PROTOCOL_ATTRIBUTES) => out.push(self.protocols.len() as u32 | 1 << 8),
                (BASE, BASE_DISCOVER_LIST_PROTOCOLS) => {
                    // `protocols_page` at a time, packed four to a word.
                    let given: Vec<u8> = if self.empty_page { Vec::new() } else { self.protocols.iter().skip(a0 as usize).take(self.protocols_page).copied().collect() };
                    out.push(given.len() as u32);
                    out.extend(given.chunks(4).map(|c| c.iter().enumerate().fold(0u32, |w, (n, p)| w | u32::from(*p) << (8 * n))));
                    if given.is_empty() {
                        out.push(0);
                    }
                }
                (SENSOR, PROTOCOL_VERSION) => out.push(self.sensor_version),
                (SENSOR, PROTOCOL_ATTRIBUTES) => out.push(self.sensors.len() as u32),
                (SENSOR, SENSOR_DESCRIPTION_GET) => {
                    let from = a0 as usize;
                    let given: Vec<_> = if self.empty_page { Vec::new() } else { self.sensors.iter().skip(from).take(self.page).cloned().collect() };
                    let remaining = self.sensors.len().saturating_sub(from + given.len());
                    out.push(given.len() as u32 | (remaining as u32) << 16);
                    for (id, name, high, _) in given {
                        out.extend([id, if self.extended { 1 << 31 } else { 0 }, high]);
                        out.extend(name_words(name));
                        if self.extended {
                            out.extend([0; 6]);
                        }
                    }
                }
                (SENSOR, SENSOR_READING_GET) => match self.sensors.iter().find(|s| s.0 == a0) {
                    Some(s) => out.extend([s.3 as u32, (s.3 as u64 >> 32) as u32]),
                    None => out[0] = -4i32 as u32,
                },
                (PERFORMANCE, PROTOCOL_ATTRIBUTES) => out.push(self.domains.len() as u32),
                (PERFORMANCE, PERFORMANCE_DOMAIN_ATTRIBUTES) => match self.domains.get(a0 as usize) {
                    Some((name, attributes)) => {
                        out.extend([*attributes, 1000, 2_000_000, 80]);
                        out.extend(name_words(name));
                    }
                    None => out[0] = -4i32 as u32,
                },
                (PERFORMANCE, PERFORMANCE_LEVEL_GET) => out.push(60 + a0),
                (PERFORMANCE, PERFORMANCE_LIMITS_SET) => {
                    let (max, min) = (arg(1, &self.memory), arg(2, &self.memory));
                    match self.domains.get(a0 as usize) {
                        Some((_, attributes)) if attributes & (1 << 31) != 0 => self.limits.push((a0, max, min)),
                        Some(_) => out[0] = -3i32 as u32,
                        None => out[0] = -4i32 as u32,
                    }
                }
                _ => out[0] = -1i32 as u32,
            }
            self.answer(&out);
            if self.wrong_token {
                self.memory[SMT_HEADER / 4] ^= 1 << 18;
            }
            self.memory[SMT_STATUS / 4] = STATUS_FREE | if self.failing { STATUS_ERROR } else { 0 };
            true
        }
    }

    #[test]
    fn the_headers_and_the_shared_memory_are_den0056s() {
        assert_eq!(header(SENSOR, SENSOR_READING_GET, 1), 0x6 | 0x15 << 10 | 1 << 18);
        assert_eq!(header(BASE, 0, 0x400), 0x10 << 10, "the token is ten bits");
        let mut channel = Channel::new(FakePlatform::new());
        assert_eq!(channel.version(BASE), Ok((2, 0)));
        // What the agent wrote: polled, the length counting the header.
        let p = &channel.mailbox;
        assert_eq!(p.memory[SMT_FLAGS / 4], 0);
        assert_eq!(p.memory[SMT_STATUS / 4] & STATUS_FREE, STATUS_FREE);
        assert_eq!(channel.protocols(), Ok(vec![SENSOR, PERFORMANCE, 0x14]), "three protocols over two pages");
        assert_eq!(channel.mailbox.rings, 4);
    }

    #[test]
    fn a_long_protocol_list_is_taken_as_far_as_a_page_holds() {
        // 100 protocols, 92 given at a time: 23 words of ids, past the
        // 15 a page keeps. Taken 60 at a time, never read past the page.
        let mut many = FakePlatform::new();
        many.protocols = (0..100u8).map(|n| 0x20 + n).collect();
        many.protocols_page = 92;
        let mut channel = Channel::new(many);
        assert_eq!(channel.protocols(), Ok((0..100u8).map(|n| 0x20 + n).collect::<Vec<_>>()));
        assert_eq!(channel.mailbox.rings, 1 + 2, "the attributes, then two pages (60, then 40)");
        // A page that counts more than it sends is refused.
        let mut cut = FakePlatform::new();
        cut.protocols = (0..100u8).collect();
        cut.protocols_page = 92;
        cut.length = Some(4 + 4 * 10);
        assert_eq!(Channel::new(cut).protocols(), Err(Error::Short));
    }

    #[test]
    fn sensors_are_described_page_by_page_and_read() {
        let mut channel = Channel::new(FakePlatform::new());
        let (version, found) = sensors(&mut channel).unwrap();
        assert_eq!(version, (3, 0));
        assert_eq!(
            found,
            vec![
                Sensor { id: 0, name: "soc-thermal".into(), unit: 2, scale: -3 },
                Sensor { id: 3, name: "volt-core".into(), unit: 5, scale: 0 },
                Sensor { id: 7, name: "gpu-thermal".into(), unit: 2, scale: 0 },
            ]
        );
        assert!(found[0].is_temperature() && !found[1].is_temperature());
        assert_eq!(read_sensor(&mut channel, 0), Ok(41_250));
        assert_eq!(millicelsius(41_250, -3), Some(41_250));
        assert_eq!(read_sensor(&mut channel, 7).map(|v| millicelsius(v, 0)), Ok(Some(48_000)));
        assert_eq!(read_sensor(&mut channel, 9), Err(Error::Status(-4)), "no such sensor");
        // Version 1 descriptors: no extended attributes, whatever bit 31
        // says; one to a page.
        let mut old = FakePlatform::new();
        (old.sensor_version, old.extended, old.page) = (0x0001_0000, false, 1);
        let (_, found) = sensors(&mut Channel::new(old)).unwrap();
        assert_eq!(found.iter().map(|s| s.id).collect::<Vec<_>>(), [0, 3, 7]);
        // A negative reading, the full 64 bits.
        let mut cold = FakePlatform::new();
        cold.sensors[0].3 = -5_500;
        assert_eq!(read_sensor(&mut Channel::new(cold), 0), Ok(-5_500));
    }

    #[test]
    fn readings_in_millidegrees_by_their_scale() {
        assert_eq!(millicelsius(48, 0), Some(48_000));
        assert_eq!(millicelsius(485, -1), Some(48_500));
        assert_eq!(millicelsius(-55, -1), Some(-5_500));
        assert_eq!(millicelsius(48_123_456, -6), Some(48_123));
        assert_eq!(millicelsius(-1, -6), Some(-1), "floored, as the trips compare");
        assert_eq!(millicelsius(4, 1), Some(40_000));
        assert_eq!(millicelsius(i64::MAX, 0), None, "too hot for any sensor");
        assert_eq!(millicelsius(3_000_000, 0), None, "over an i32 of millidegrees");
        assert_eq!(millicelsius(1, -16), Some(0));
        assert_eq!(millicelsius(1, 15), None);
    }

    #[test]
    fn performance_domains_their_levels_and_limits() {
        let mut channel = Channel::new(FakePlatform::new());
        let found = domains(&mut channel).unwrap();
        assert_eq!(found[0], Domain { id: 0, name: "big".into(), limits: true, level: false, sustained_level: 80, sustained_khz: 2_000_000 });
        assert!(!found[1].limits);
        assert_eq!(level_get(&mut channel, 1), Ok(61));
        assert_eq!(limits_set(&mut channel, 0, 70, 20), Ok(()));
        assert_eq!(channel.mailbox.limits, [(0, 70, 20)]);
        assert_eq!(limits_set(&mut channel, 1, 70, 20), Err(Error::Status(-3)), "the platform denies it");
        let rings = channel.mailbox.rings;
        assert_eq!(limits_set(&mut channel, 0, 20, 70), Err(Error::Status(-2)), "min over max");
        assert_eq!(channel.mailbox.rings, rings, "not sent");
    }

    #[test]
    fn a_platform_that_misbehaves_is_said_never_waited_on() {
        let call = |p: FakePlatform| Channel::new(p).version(SENSOR);
        let mut silent = FakePlatform::new();
        silent.silent = true;
        assert_eq!(call(silent), Err(Error::NoAnswer));
        let mut busy = FakePlatform::new();
        busy.memory[SMT_STATUS / 4] = 0;
        assert_eq!(call(busy), Err(Error::Busy));
        let mut failing = FakePlatform::new();
        failing.failing = true;
        assert_eq!(call(failing), Err(Error::Transfer));
        let mut stranger = FakePlatform::new();
        stranger.wrong_token = true;
        assert_eq!(call(stranger), Err(Error::WrongAnswer));
        let mut short = FakePlatform::new();
        short.length = Some(4);
        assert_eq!(call(short), Err(Error::Short), "no room for the status");
        let mut long = FakePlatform::new();
        long.length = Some(0x100);
        assert_eq!(call(long), Err(Error::WrongAnswer), "longer than the area");
        let mut statusonly = FakePlatform::new();
        statusonly.length = Some(8);
        assert_eq!(call(statusonly), Err(Error::Short), "a version needs its word");
        let mut empty = FakePlatform::new();
        empty.empty_page = true;
        assert_eq!(sensors(&mut Channel::new(empty)), Err(Error::Short), "a page of nothing is not asked again forever");
        let mut empty = FakePlatform::new();
        empty.empty_page = true;
        assert_eq!(Channel::new(empty).protocols(), Err(Error::Short), "nor a list of no protocols while some are counted");
        // The firmware refuses the call: said at once, not waited on.
        let mut refused = FakePlatform::new();
        refused.unsupported = true;
        let mut channel = Channel::new(refused);
        assert_eq!(channel.version(BASE), Err(Error::Unsupported));
        assert_eq!(channel.mailbox.rings, 1);
        assert_eq!(Error::Unsupported.describe(), "the firmware does not know the channel's function id (SMCCC NOT_SUPPORTED)");
        // A message that does not fit the area is not sent.
        let mut channel = Channel::new(FakePlatform::new());
        assert_eq!(channel.call(SENSOR, 0, &[0; 60], &mut []), Err(Error::TooLong));
        assert_eq!(channel.mailbox.rings, 0);
        assert_eq!(Channel::new(FakePlatform::new()).call(0x99, 0, &[], &mut []), Err(Error::Status(-1)));
        assert_eq!(Error::Status(-1).describe(), "the platform said not supported (-1)");
        assert_eq!(status_name(-11), "an error not in the specification");
    }

    fn cells(b: Builder, name: &str, cells: &[u32]) -> Builder {
        let value: Vec<u8> = cells.iter().flat_map(|c| c.to_be_bytes()).collect();
        b.bytes(name, &value)
    }

    fn text(b: Builder, name: &str, value: &str) -> Builder {
        let mut bytes = value.as_bytes().to_vec();
        bytes.push(0);
        b.bytes(name, &bytes)
    }

    /// A tree as a Juno's or an i.MX95's has its SCMI: the firmware node
    /// with its protocols, the shared memory under a reserved area.
    pub(crate) fn scmi_tree(compatible: &str, shmem_size: u32, smc_id: Option<u32>) -> Vec<u8> {
        let b = cells(cells(Builder::new().begin(""), "#address-cells", &[2]), "#size-cells", &[2]);
        let b = cells(cells(b.begin("reserved-memory"), "#address-cells", &[2]), "#size-cells", &[2]);
        let b = cells(text(b.begin("scmi-shmem@5ff00000"), "compatible", "arm,scmi-shmem"), "reg", &[0, 0x5FF0_0000, 0, shmem_size]);
        let b = cells(b, "phandle", &[0x7010]).end().end();
        let b = b.begin("firmware");
        let b = text(b.begin("scmi"), "compatible", compatible);
        let b = match smc_id {
            Some(id) => cells(b, "arm,smc-id", &[id]),
            None => b,
        };
        let b = cells(cells(cells(b, "shmem", &[0x7010]), "#address-cells", &[1]), "#size-cells", &[0]);
        let b = cells(cells(cells(b.begin("protocol@15"), "reg", &[0x15]), "#thermal-sensor-cells", &[1]), "phandle", &[0x7011]).end();
        let b = cells(b.begin("protocol@13"), "reg", &[0x13]).end();
        b.end().end().end().blob()
    }

    #[test]
    fn the_trees_scmi_node_is_found_with_its_transport() {
        let blob = scmi_tree("arm,scmi-smc", 0x1000, Some(0x8200_0010));
        let tree = Tree::new(&blob).unwrap();
        assert_eq!(
            find(&tree),
            Some(Ok(Described { node: "scmi".into(), transport: Transport::Smc { function: 0x8200_0010, shmem: (0x5FF0_0000, 0x1000) }, sensor_phandle: Some(0x7011), sensors: true, performance: true }))
        );
        let blob = scmi_tree("arm,scmi-smc", 0x40, Some(0x8200_0010));
        assert_eq!(find(&Tree::new(&blob).unwrap()), Some(Err("scmi: its shmem scmi-shmem@5ff00000 is 64 bytes, under the 128 a message needs".into())));
        let blob = scmi_tree("arm,scmi-smc", 0x1000, None);
        assert_eq!(find(&Tree::new(&blob).unwrap()), Some(Err("scmi: no arm,smc-id".into())));
        // Only a SiP's, an OEM's or a vendor hypervisor's fast call.
        let blob = scmi_tree("arm,scmi-smc", 0x1000, Some(0x8400_0008));
        assert_eq!(find(&Tree::new(&blob).unwrap()), Some(Err("scmi: its arm,smc-id 0x84000008 belongs to SMCCC owner 4, not the SiP, an OEM or a vendor hypervisor - refused".into())), "PSCI's SYSTEM_OFF");
        let blob = scmi_tree("arm,scmi-smc", 0x1000, Some(0x0200_0010));
        assert_eq!(find(&Tree::new(&blob).unwrap()), Some(Err("scmi: its arm,smc-id 0x2000010 is not an SMCCC fast call (bit 31 clear) - refused".into())));
        for ok in [0x8200_0010u32, 0xC300_0001, 0x8600_FF00] {
            assert_eq!(smc_function_ok(ok), Ok(()), "{ok:#x}");
        }
        for bad in [0x8000_0000u32, 0x8400_0000, 0xC500_0001, 0xB000_0000, 0xBF00_0000] {
            assert!(smc_function_ok(bad).is_err(), "{bad:#x}");
        }
        let blob = scmi_tree("arm,scmi", 0x1000, None);
        let found = find(&Tree::new(&blob).unwrap()).unwrap().unwrap();
        assert_eq!(found.transport, Transport::Other("a mailbox controller's doorbell (mboxes) - no driver for it"));
        let blob = Builder::new().begin("").end().blob();
        assert_eq!(find(&Tree::new(&blob).unwrap()), None);
    }
}
