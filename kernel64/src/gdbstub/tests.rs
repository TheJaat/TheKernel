use super::*;
use std::collections::BTreeMap;
use std::vec;

/// Memory as a map of bytes; only the addresses in it are mapped.
struct Memory(BTreeMap<u64, u8>);

impl Target for Memory {
    fn read(&mut self, address: u64, out: &mut [u8]) -> bool {
        for (n, byte) in out.iter_mut().enumerate() {
            match self.0.get(&(address + n as u64)) {
                Some(b) => *byte = *b,
                None => return false,
            }
        }
        true
    }
    fn write(&mut self, address: u64, data: &[u8]) -> bool {
        if (0..data.len() as u64).any(|n| !self.0.contains_key(&(address + n))) {
            return false;
        }
        for (n, b) in data.iter().enumerate() {
            self.0.insert(address + n as u64, *b);
        }
        true
    }
}

fn memory() -> Memory {
    Memory((0x1000..0x1010).map(|a| (a, a as u8)).collect())
}

fn ask(stub: &mut Stub, registers: &mut Registers, target: &mut Memory, packet: &str) -> (String, Action) {
    let (answer, action) = stub.handle(packet.as_bytes(), registers, target);
    (String::from_utf8(answer).unwrap(), action)
}

#[test]
fn packets_are_framed_and_received_with_their_checksums() {
    assert_eq!(frame(b"OK"), b"$OK#9a");
    let mut receiver = Receiver::default();
    let mut got = vec![];
    for &byte in b"+$qSupported:x#e9$g#67$g#00\x03" {
        if let Some(incoming) = receiver.feed(byte) {
            got.push(incoming);
        }
    }
    let sum: u8 = b"qSupported:x".iter().fold(0u8, |s, &b| s.wrapping_add(b));
    assert_eq!(sum, 0xe9);
    assert_eq!(got, [Incoming::Packet(b"qSupported:x".to_vec()), Incoming::Packet(b"g".to_vec()), Incoming::Damaged, Incoming::Interrupt]);
}

#[test]
fn registers_go_out_and_come_back_in_gdbs_layout() {
    let (mut stub, mut target) = (Stub::default(), memory());
    let mut registers = Registers { general: [0; 16], rip: 0xffff_ffff_8010_0000, eflags: 0x246, segments: [8, 16, 0, 0, 0, 0] };
    registers.general[7] = 0x1234; // rsp
    let (g, _) = ask(&mut stub, &mut registers, &mut target, "g");
    assert_eq!(g.len(), REGISTER_BYTES * 2);
    assert_eq!(&g[7 * 16..8 * 16], "3412000000000000");
    assert_eq!(ask(&mut stub, &mut registers, &mut target, "p10").0, "00001080ffffffff"); // register 16: rip
    assert_eq!(ask(&mut stub, &mut registers, &mut target, "p11").0, "46020000"); // 17: eflags
    assert_eq!(ask(&mut stub, &mut registers, &mut target, "p12").0, "08000000"); // 18: cs
    assert_eq!(ask(&mut stub, &mut registers, &mut target, "p99").0, "E14");
    // Written back changed: rax = 7.
    let changed = format!("0700000000000000{}", &g[16..]);
    assert_eq!(ask(&mut stub, &mut registers, &mut target, &format!("G{changed}")).0, "OK");
    assert_eq!(registers.general[0], 7);
    assert_eq!(registers.rip, 0xffff_ffff_8010_0000);
    assert_eq!(ask(&mut stub, &mut registers, &mut target, "G00").0, "E14");
}

#[test]
fn memory_is_read_and_written_and_nothing_there_is_an_error() {
    let (mut stub, mut registers, mut target) = (Stub::default(), Registers::default(), memory());
    assert_eq!(ask(&mut stub, &mut registers, &mut target, "m1000,4").0, "00010203");
    assert_eq!(ask(&mut stub, &mut registers, &mut target, "m100e,4").0, "E14"); // runs off the end
    assert_eq!(ask(&mut stub, &mut registers, &mut target, "M1002,2:abcd").0, "OK");
    assert_eq!(ask(&mut stub, &mut registers, &mut target, "m1001,3").0, "01abcd");
    assert_eq!(ask(&mut stub, &mut registers, &mut target, "M1002,2:ab").0, "E14"); // fewer bytes than said
    assert_eq!(ask(&mut stub, &mut registers, &mut target, "M2000,1:00").0, "E14");
    assert_eq!(ask(&mut stub, &mut registers, &mut target, "mzz,1").0, "E14");
}

#[test]
fn a_breakpoint_hides_under_its_original_byte_and_comes_out_on_detach() {
    let (mut stub, mut registers, mut target) = (Stub::default(), Registers::default(), memory());
    assert_eq!(ask(&mut stub, &mut registers, &mut target, "Z0,1004,1").0, "OK");
    assert_eq!(target.0[&0x1004], 0xcc);
    assert_eq!(ask(&mut stub, &mut registers, &mut target, "m1004,1").0, "04", "gdb sees what it hid");
    assert_eq!(ask(&mut stub, &mut registers, &mut target, "Z0,1004,1").0, "OK", "twice is once");
    assert_eq!(ask(&mut stub, &mut registers, &mut target, "Z0,3000,1").0, "E14");
    // Stopped there: the pointer is past the int3; back on it.
    registers.rip = 0x1005;
    stub.stopped_at_breakpoint(&mut registers);
    assert_eq!(registers.rip, 0x1004);
    registers.rip = 0x1009;
    stub.stopped_at_breakpoint(&mut registers);
    assert_eq!(registers.rip, 0x1009, "not one of ours: left alone");
    assert_eq!(ask(&mut stub, &mut registers, &mut target, "z0,1004,1").0, "OK");
    assert_eq!(target.0[&0x1004], 0x04);
    assert_eq!(ask(&mut stub, &mut registers, &mut target, "Z0,1008,1").0, "OK");
    assert_eq!(ask(&mut stub, &mut registers, &mut target, "D"), ("OK".into(), Action::Detach));
    assert_eq!(target.0[&0x1008], 0x08);
}

#[test]
fn what_gdb_asks_first_is_answered_and_the_rest_is_not_supported() {
    let (mut stub, mut registers, mut target) = (Stub::default(), Registers::default(), memory());
    for (packet, answer, action) in [
        ("qSupported:multiprocess+", "PacketSize=1000", Action::Stay),
        ("?", "S05", Action::Stay),
        ("Hg0", "OK", Action::Stay),
        ("qAttached", "1", Action::Stay),
        ("qC", "QC1", Action::Stay),
        ("qfThreadInfo", "m1", Action::Stay),
        ("qsThreadInfo", "l", Action::Stay),
        ("qOffsets", "Text=0;Data=0;Bss=0", Action::Stay),
        ("vMustReplyEmpty", "", Action::Stay),
        ("Z1,1000,1", "", Action::Stay),
        ("c", "", Action::Continue),
        ("s", "", Action::Step),
        ("k", "OK", Action::Detach),
        ("", "", Action::Stay),
    ] {
        assert_eq!(ask(&mut stub, &mut registers, &mut target, packet), (answer.into(), action), "{packet}");
    }
    assert_eq!(from_hex(b"0"), None);
    assert_eq!(to_hex(&[0xab, 0x01]), b"ab01");
}

#[test]
fn the_kernels_move_is_given_to_gdb_for_all_of_it() {
    // K135: a kernel moved 1 GiB up - gdb adds it to every linked symbol.
    assert_eq!(offsets(0x4000_0000), b"Text=40000000;Data=40000000;Bss=40000000");
    assert_eq!(offsets(2 << 20), b"Text=200000;Data=200000;Bss=200000");
}
