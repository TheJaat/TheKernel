#!/usr/bin/env python3
"""gdb-client.py - a scripted gdb remote-protocol client for the AArch64 stub
(TheTaaJ K225, k225-rest-1), for when the host has no gdb that knows AArch64
(gdb-multiarch). It speaks to the stub as gdb does, through
tools/netdebug.py --gdb (a TCP port) - its first line the kernel's token,
from the environment's TAAJ_GDB_TOKEN, as netdebug.py asks of a TCP client
(k225-rest-2's third review) - and checks each answer:

    TAAJ_GDB_TOKEN=HEX gdb-client.py TCP_PORT BREAK_ADDRESS [SECONDS]

  1. qSupported: the stub offers its target description, which is read in
     pieces (qXfer:features:read) and names org.gnu.gdb.aarch64.core
  2. '?': stopped (S05); 'g': 268 bytes - x0-x30, sp, pc, cpsr - with pc in
     the kernel, just past the stub's own `brk #0x4744` the boot waits at
     (read back with 'm'), and sp's memory readable; a packet longer than
     PacketSize is refused ('-'), a write of sp too (E14: the stub cannot
     carry it back; k225-rest-2)
  3. qOffsets: how far the kernel was moved; BREAK_ADDRESS (as linked) plus
     that gets a breakpoint (Z0, kind 4), which 'm' does not show; two
     bytes on, none (E14: not an instruction's address; k225-rest-2)
  4. 'c': the kernel runs on and stops there (S05, pc the breakpoint's)
  5. the breakpoint removed (z0); 'P' writes x9 (a scratch register at a
     function's first instruction) and 'p' reads it back; 's' steps one
     instruction: pc four bytes on, and cpsr's masks and step bit as they
     were at the breakpoint (k225-rest-2)
  6. 'D': detached, the kernel goes on
Each step prints a line; the first failure exits 1 with what was answered.
"""

import os
import socket
import sys
import time


class Failed(Exception):
    pass


class Remote:
    def __init__(self, port, seconds):
        self.deadline = time.time() + seconds
        while True:
            try:
                self.sock = socket.create_connection(("127.0.0.1", port), timeout=5)
                break
            except OSError:
                if time.time() > self.deadline:
                    raise Failed(f"nothing listens on TCP port {port}")
                time.sleep(0.2)
        token = os.environ.get("TAAJ_GDB_TOKEN", "")
        if not token:
            raise Failed("no TAAJ_GDB_TOKEN: netdebug.py's TCP port wants the token first")
        self.sock.sendall(f"taaj-gdb-token:{token}\n".encode())
        self.sock.settimeout(1)
        self.buffer = b""

    def byte(self):
        while not self.buffer:
            if time.time() > self.deadline:
                raise Failed("the stub went quiet")
            try:
                data = self.sock.recv(4096)
            except socket.timeout:
                continue
            if not data:
                raise Failed("the connection closed")
            self.buffer += data
        b, self.buffer = self.buffer[:1], self.buffer[1:]
        return b

    def packet(self):
        """The next packet's data (acknowledged), skipping acks."""
        while self.byte() != b"$":
            pass
        data = b""
        while True:
            b = self.byte()
            if b == b"#":
                break
            data += b
        checksum = int(self.byte() + self.byte(), 16)
        if sum(data) % 256 != checksum:
            self.sock.sendall(b"-")
            return self.packet()
        self.sock.sendall(b"+")
        return data.decode("latin-1")

    def ask(self, data, answer=True):
        """Sends `data` until the stub takes it ('+'); its answer."""
        framed = b"$" + data.encode() + b"#" + b"%02x" % (sum(data.encode()) % 256)
        while True:
            self.sock.sendall(framed)
            while True:
                b = self.byte()
                if b in (b"+", b"-"):
                    break
            if b == b"+":
                break
        return self.packet() if answer else None

    def once(self, data):
        """Sends `data` once; the stub's '+' or '-'."""
        self.sock.sendall(b"$" + data + b"#" + b"%02x" % (sum(data) % 256))
        while True:
            b = self.byte()
            if b in (b"+", b"-"):
                return b.decode()


def registers(hex_text):
    raw = bytes.fromhex(hex_text)
    if len(raw) != 268:
        raise Failed(f"'g' gave {len(raw)} bytes, not 268")
    x = [int.from_bytes(raw[8 * n:8 * n + 8], "little") for n in range(31)]
    sp = int.from_bytes(raw[248:256], "little")
    pc = int.from_bytes(raw[256:264], "little")
    cpsr = int.from_bytes(raw[264:268], "little")
    return x, sp, pc, cpsr


def main():
    port, linked = int(sys.argv[1]), int(sys.argv[2], 16)
    seconds = float(sys.argv[3]) if len(sys.argv) > 3 else 120
    remote = Remote(port, seconds)

    def check(ok, what, said):
        if not ok:
            raise Failed(f"{what} (the stub said {said!r})")

    supported = remote.ask("qSupported:multiprocess+;xmlRegisters=aarch64")
    check("qXfer:features:read+" in supported, "no target description offered", supported)
    xml = ""
    while True:
        piece = remote.ask(f"qXfer:features:read:target.xml:{len(xml):x},200")
        check(piece[:1] in ("m", "l"), "a description piece that is not m or l", piece[:20])
        xml += piece[1:]
        if piece[:1] == "l":
            break
    check("org.gnu.gdb.aarch64.core" in xml and xml.count("<reg ") == 34, "the description is not AArch64's 34 core registers", xml[:80])
    print(f"gdb-client: the target description: {len(xml)} bytes, 34 registers of org.gnu.gdb.aarch64.core")

    why = remote.ask("?")
    check(why == "S05", "the first stop is not a trap", why)
    x, sp, pc, cpsr = registers(remote.ask("g"))
    check(pc >> 48 == 0xFFFF, "pc is not in the kernel", hex(pc))
    before = remote.ask(f"m{pc - 4:x},4")
    # brk #0x4744: 0xd4200000 | 0x4744 << 5, little-endian.
    check(before == "80e828d4", "the instruction before pc is not the stub's brk #0x4744", before)
    stack = remote.ask(f"m{sp:x},10")
    check(len(stack) == 32 and stack != "E14", "the stack's memory is not readable", stack)
    print(f"gdb-client: stopped at boot: pc {pc:#x} past its brk #0x4744, sp {sp:#x}, cpsr {cpsr:#x}, x30 {x[30]:#x}; 16 bytes of the stack read")
    # k225-rest-2: what the stub must refuse.
    check(remote.once(b"m" + b"0" * 5000) == "-", "a packet longer than PacketSize was taken", "+")
    check(remote.ask(f"P1f={(sp + 16).to_bytes(8, 'little').hex()}") == "E14", "a write of sp was acknowledged", "")
    check(remote.ask("p1f") == sp.to_bytes(8, "little").hex(), "sp changed", "")
    print("gdb-client: a packet past PacketSize refused; a write of sp refused, sp as it was")

    offsets = remote.ask("qOffsets")
    check(offsets.startswith("Text="), "no offsets", offsets)
    slide = int(offsets.split(";")[0][5:], 16)
    address = linked + slide
    original = remote.ask(f"m{address:x},4")
    check(len(original) == 8 and original != "E14", "the breakpoint's place is not readable", original)
    check(remote.ask(f"Z0,{address + 2:x},4") == "E14", "a breakpoint was set half-way into an instruction", "")
    check(remote.ask(f"m{address:x},4") == original, "the refused breakpoint wrote something", "")
    check(remote.ask(f"Z0,{address:x},4") == "OK", "the breakpoint was not set", "")
    shown = remote.ask(f"m{address:x},4")
    check(shown == original, "a read shows the brk, not what it hid", shown)
    print(f"gdb-client: a breakpoint at {address:#x} (linked {linked:#x}, moved {slide:#x}); the code under it reads {original}")

    remote.ask("c", answer=False)
    stop = remote.packet()
    check(stop == "S05", "the kernel did not stop again", stop)
    x, sp, pc, cpsr = registers(remote.ask("g"))
    at_break = cpsr
    check(pc == address, f"pc is not the breakpoint's ({address:#x})", hex(pc))
    print(f"gdb-client: stopped at the breakpoint: pc {pc:#x}, sp {sp:#x}, x30 {x[30]:#x}")

    check(remote.ask(f"z0,{address:x},4") == "OK", "the breakpoint was not removed", "")
    check(remote.ask(f"m{address:x},4") == original, "the code was not put back", "")
    value = 0x1234_5678_9ABC_DEF0
    check(remote.ask(f"P9={value.to_bytes(8, 'little').hex()}") == "OK", "x9 was not written", "")
    got = remote.ask("p9")
    check(got == value.to_bytes(8, "little").hex(), "x9 did not read back as written", got)
    remote.ask("s", answer=False)
    stop = remote.packet()
    check(stop == "S05", "the step did not stop", stop)
    x, sp, pc, cpsr = registers(remote.ask("g"))
    check(pc == address + 4, f"one step did not move pc four bytes on ({address + 4:#x})", hex(pc))
    # DAIF (bits 6-9) as they were, and PSTATE.SS (bit 21) clear: the
    # step's own D and I changes undone.
    check(cpsr & 0x3C0 == at_break & 0x3C0 and not cpsr & (1 << 21), f"the step left cpsr changed (it was {at_break:#x})", hex(cpsr))
    print(f"gdb-client: x9 written and read back; one step: pc {pc:#x}, cpsr {cpsr:#x} as before")

    check(remote.ask("D") == "OK", "the stub did not detach", "")
    print("gdb-client: detached")


if __name__ == "__main__":
    try:
        main()
    except Failed as failure:
        print(f"gdb-client: FAIL: {failure}")
        sys.exit(1)
