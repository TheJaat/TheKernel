#!/usr/bin/env python3
"""firewall-peer.py PORTS VERDICT - the other machine on the wire, for
the firewall's test (K305, firewall-test.sh).

As wire-ip.py, the other end of the machine's cable (QEMU's socket
netdev: every frame the machine sends comes to a UDP port here, every
datagram sent back is a frame its card receives), written by hand from
the standards. It is the network's router, 10.0.2.2: it answers "who
has 10.0.2.2?", and a connection to any port here but those below with
a RST, as a machine with nothing listening does.

The machine drives it: `udpsend 10.0.2.2 9000 STEP` asks for a step,
and the answer - "firewall-peer: STEP ok" or "firewall-peer: STEP FAIL
why" - comes back to udpsend once the step is done (within its two
seconds). The steps:

  closed    a SYN to 8000 (cnet serve, through plain "net", no rule),
            a datagram to 8000, a SYN to 8001 (nobody): no answer to
            any - not even a RST or "port unreachable"
  open      (after `netfilter in accept tcp port 8000` and `in reject
            tcp port 8001`) a SYN to 8000 answered SYN+ACK; one to 8001
            a RST
  flood     a connection to tcpecho (port 7) made, "before" echoed;
            then SYN_FLOOD SYNs to 8000 from made-up sources
  survive   "after" on that connection echoed still
  out       nothing the machine sent went to port 5001 (`out drop`)

On SIGTERM one line goes to VERDICT: "peer: ok STEPS" or "peer: FAIL".
"""

import os
import select
import signal
import socket
import struct
import sys
import time

ME, ME_MAC = bytes([10, 0, 2, 2]), bytes.fromhex("52550a000202")
THEM = bytes([10, 0, 2, 15])
ARP, IPV4 = b"\x08\x06", b"\x08\x00"
TCP, UDP, ICMP = 6, 17, 1
FIN, SYN, RST, PSH, ACK = 1, 2, 4, 8, 16
STEP_PORT = 9000
SYN_FLOOD = 3000


def checksum(data):
    if len(data) % 2:
        data += b"\0"
    total = sum(struct.unpack(f"!{len(data) // 2}H", data))
    while total >> 16:
        total = (total & 0xFFFF) + (total >> 16)
    return ~total & 0xFFFF


def ip_packet(source, destination, protocol, payload):
    header = struct.pack("!BBHHHBBH4s4s", 0x45, 0, 20 + len(payload), 0x4242, 0, 64, protocol, 0, source, destination)
    return header[:10] + struct.pack("!H", checksum(header)) + header[12:] + payload


def tcp_segment(source, destination, sport, dport, seq, ack, flags, data=b""):
    header = struct.pack("!HHIIBBHHH", sport, dport, seq, ack, 5 << 4, flags, 8192, 0, 0)
    pseudo = source + destination + struct.pack("!BBH", 0, TCP, len(header) + len(data))
    check = checksum(pseudo + header + data)
    return header[:16] + struct.pack("!H", check) + header[18:] + data


def udp_segment(source, destination, sport, dport, data):
    header = struct.pack("!HHHH", sport, dport, 8 + len(data), 0)
    pseudo = source + destination + struct.pack("!BBH", 0, UDP, 8 + len(data))
    check = checksum(pseudo + header + data) or 0xFFFF
    return header[:6] + struct.pack("!H", check) + data


class Peer:
    def __init__(self, ports_file):
        self.sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        # Room for the machine's answers to the flood (SYN+ACKs to made-up
        # sources, and their retries) without losing a step's datagram.
        self.sock.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 8 << 20)
        self.sock.bind(("127.0.0.1", 0))
        other = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        other.bind(("127.0.0.1", 0))
        self.their_port = other.getsockname()[1]
        other.close()
        with open(ports_file + ".new", "w") as f:
            f.write(f"{self.sock.getsockname()[1]} {self.their_port}\n")
        os.rename(ports_file + ".new", ports_file)
        self.card = None
        self.stop = False
        self.faults = []
        self.steps = []
        self.syn_ports = set()

    def send(self, kind, payload):
        if self.card is None:
            return
        frame = self.card + ME_MAC + kind + payload
        frame += b"\0" * max(0, 60 - len(frame))
        self.sock.sendto(frame, ("127.0.0.1", self.their_port))

    def send_ip(self, protocol, payload, source=ME):
        self.send(IPV4, ip_packet(source, THEM, protocol, payload))

    def read(self, seconds):
        """One frame's meaning, or None: ARP answered, a SYN to a port
        nobody has here refused, the rest handed back."""
        ready, _, _ = select.select([self.sock], [], [], max(seconds, 0))
        if not ready:
            return None
        frame, _ = self.sock.recvfrom(65536)
        if len(frame) < 14:
            return None
        self.card = self.card or frame[6:12]
        kind, payload = frame[12:14], frame[14:]
        if kind == ARP and len(payload) >= 28 and payload[6:8] == b"\x00\x01" and payload[24:28] == ME:
            self.card = frame[6:12]
            self.send(ARP, struct.pack("!HHBBH", 1, 0x0800, 6, 4, 2) + ME_MAC + ME + payload[8:14] + payload[14:18])
            return None
        if kind != IPV4 or len(payload) < 20:
            return None
        length = (payload[0] & 15) * 4
        total = struct.unpack("!H", payload[2:4])[0]
        protocol, source, destination = payload[9], payload[12:16], payload[16:20]
        inner = payload[length:total]
        if protocol == TCP and len(inner) >= 20:
            sport, dport, seq, ack, offset, flags = struct.unpack("!HHIIBB", inner[:14])
            data = inner[(offset >> 4) * 4:]
            if flags & SYN and not flags & ACK:
                self.syn_ports.add(dport)
                # Nothing listens here: refused, as a machine would.
                if destination == ME:
                    self.send_ip(TCP, tcp_segment(ME, THEM, dport, sport, 0, seq + 1, RST | ACK))
            return ("tcp", source, destination, sport, dport, seq, ack, flags, data)
        if protocol == UDP and len(inner) >= 8:
            sport, dport = struct.unpack("!HH", inner[:4])
            return ("udp", source, destination, sport, dport, inner[8:])
        if protocol == ICMP and len(inner) >= 8:
            return ("icmp", source, destination, inner[0], inner[1], inner[8:])
        return None

    def expect(self, wanted, seconds):
        deadline = time.time() + seconds
        while not self.stop:
            left = deadline - time.time()
            if left <= 0:
                return None
            seen = self.read(left)
            if seen is not None and wanted(seen):
                return seen
        return None


def main():
    ports_file, verdict_file = sys.argv[1:3]
    peer = Peer(ports_file)
    signal.signal(signal.SIGTERM, lambda *_: setattr(peer, "stop", True))
    echo = {}  # the connection to tcpecho: its numbers

    def from_them(port):
        return lambda seen: seen[0] == "tcp" and seen[1] == THEM and seen[3] == port

    def step(name):
        if name == "closed":
            peer.send_ip(TCP, tcp_segment(ME, THEM, 40000, 8000, 100, 0, SYN))
            peer.send_ip(UDP, udp_segment(ME, THEM, 40001, 8000, b"anyone?"))
            peer.send_ip(TCP, tcp_segment(ME, THEM, 40002, 8001, 100, 0, SYN))
            got = peer.expect(lambda seen: seen[0] == "icmp" or (seen[0] == "tcp" and seen[3] in (8000, 8001)), 1.0)
            return None if got is None else f"an answer came: {got[:5]}"
        if name == "open":
            peer.send_ip(TCP, tcp_segment(ME, THEM, 40010, 8000, 500, 0, SYN))
            got = peer.expect(from_them(8000), 1.0)
            if got is None or got[7] & (SYN | ACK) != SYN | ACK or got[6] != 501:
                return f"no SYN+ACK from 8000: {got and got[5:8]}"
            peer.send_ip(TCP, tcp_segment(ME, THEM, 40010, 8000, 501, 0, RST))
            peer.send_ip(TCP, tcp_segment(ME, THEM, 40011, 8001, 700, 0, SYN))
            got = peer.expect(from_them(8001), 1.0)
            if got is None or not got[7] & RST:
                return f"no RST from 8001 (in reject): {got and got[5:8]}"
            return None
        if name == "flood":
            peer.send_ip(TCP, tcp_segment(ME, THEM, 40020, 7, 1000, 0, SYN))
            got = peer.expect(from_them(7), 1.0)
            if got is None or got[7] & (SYN | ACK) != SYN | ACK:
                return "tcpecho did not answer the SYN"
            echo["theirs"] = got[5] + 1
            echo["ours"] = 1001
            peer.send_ip(TCP, tcp_segment(ME, THEM, 40020, 7, 1001, echo["theirs"], ACK | PSH, b"before\n"))
            echo["ours"] += 7
            got = peer.expect(lambda seen: from_them(7)(seen) and seen[8], 1.0)
            if got is None or got[8] != b"before\n":
                return "tcpecho did not send \"before\" back"
            echo["theirs"] += len(got[8])
            peer.send_ip(TCP, tcp_segment(ME, THEM, 40020, 7, echo["ours"], echo["theirs"], ACK))
            for n in range(SYN_FLOOD):
                source = bytes([198, 18, n >> 8, n & 255])
                peer.send(IPV4, ip_packet(source, THEM, TCP, tcp_segment(source, THEM, 1024 + n, 8000, n * 7919, 0, SYN)))
            return None
        if name == "survive":
            if not echo:
                return "no connection to tcpecho"
            peer.send_ip(TCP, tcp_segment(ME, THEM, 40020, 7, echo["ours"], echo["theirs"], ACK | PSH, b"after\n"))
            got = peer.expect(lambda seen: from_them(7)(seen) and seen[8], 1.5)
            if got is None or got[8] != b"after\n":
                return "after the flood, tcpecho did not send \"after\" back"
            peer.send_ip(TCP, tcp_segment(ME, THEM, 40020, 7, echo["ours"] + 6, echo["theirs"] + 6, RST | ACK))
            return None
        if name == "out":
            return "a SYN to port 5001 went out" if 5001 in peer.syn_ports else None
        return "no such step"

    while not peer.stop:
        seen = peer.read(0.5)
        if seen is None or seen[0] != "udp" or seen[4] != STEP_PORT:
            continue
        name = seen[5].decode(errors="replace").strip()
        why = step(name)
        if why is None:
            peer.steps.append(name)
        else:
            peer.faults.append(f"{name}: {why}")
        answer = f"firewall-peer: {name} " + ("ok" if why is None else f"FAIL {why}")
        peer.send_ip(UDP, udp_segment(ME, THEM, STEP_PORT, seen[3], answer.encode()))

    with open(verdict_file, "w") as f:
        if peer.faults:
            f.write("peer: FAIL " + "; ".join(peer.faults) + "\n")
        else:
            f.write("peer: ok " + " ".join(peer.steps) + "\n")


if __name__ == "__main__":
    main()
