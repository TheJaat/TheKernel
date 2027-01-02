#!/usr/bin/env python3
"""netkeep-wire.py PORTS EVENTS - the network on the other end of the
cable, for the interfaces kept across a boot (TheTaaJ net-keep-1,
netkeep-test.sh).

QEMU's own network answers every machine alike, and its name server is
this host's: it cannot say whether the machine asked DHCP, nor answer a
name without the Internet. This one is written without a line of the
system's own code (as dhcp-wire.py): QEMU hands every frame the machine
sends to a UDP port here, and every datagram sent back is a frame its
card receives. It is:

  - the router, 10.0.2.2: "who has 10.0.2.2?" answered, and pings;
  - the name server, 10.0.2.3 (port 53): taaj.test is 10.0.2.99, any
    other name is no such name;
  - the DHCP server: 10.0.2.15/24 for an hour, router 10.0.2.2, name
    server 10.0.2.3.

What the machine did is written to EVENTS, a line each, as it happens:

  dhcp DISCOVER|REQUEST              a DHCP message came
  ping FROM                          a ping to 10.0.2.2, from FROM
  dns NAME FROM                      a question, from FROM

PORTS is as dhcp-wire.py's: the two UDP ports, written when it is ready.
It ends at SIGTERM (or SIGINT, SIGHUP), and closes every descriptor it
was given beyond the first three - a test lock's among them, so that a
helper left behind does not hold it.
"""
import os
import signal
import socket
import struct
import sys

ROUTER, NAMES = bytes([10, 0, 2, 2]), bytes([10, 0, 2, 3])
ME_MAC = bytes.fromhex("52550a000202")
LEASED = bytes([10, 0, 2, 15])
THE_NAME, ITS_ADDRESS = "taaj.test", bytes([10, 0, 2, 99])
EVERYONE_MAC, EVERYONE = b"\xff" * 6, b"\xff" * 4
ARP, IPV4 = b"\x08\x06", b"\x08\x00"
ICMP, UDP = 1, 17
COOKIE = bytes([99, 130, 83, 99])
DISCOVER, OFFER, REQUEST, ACK = 1, 2, 3, 5


def checksum(data):
    if len(data) % 2:
        data += b"\0"
    total = sum(struct.unpack(f"!{len(data) // 2}H", data))
    while total >> 16:
        total = (total & 0xFFFF) + (total >> 16)
    return ~total & 0xFFFF


def ip_packet(protocol, source, destination, body):
    header = struct.pack("!BBHHHBBH4s4s", 0x45, 0, 20 + len(body), 0x4242, 0, 64, protocol, 0, source, destination)
    return header[:10] + struct.pack("!H", checksum(header)) + header[12:] + body


def udp_packet(source, destination, data, source_port, destination_port):
    length = 8 + len(data)
    pseudo = source + destination + struct.pack("!BBH", 0, UDP, length)
    check = checksum(pseudo + struct.pack("!HHHH", source_port, destination_port, length, 0) + data) or 0xFFFF
    return ip_packet(UDP, source, destination, struct.pack("!HHHH", source_port, destination_port, length, check) + data)


def dhcp_options(data):
    found, at = {}, 240
    while at < len(data):
        code = data[at]
        if code == 0:
            at += 1
            continue
        if code == 255:
            return found
        if at + 1 >= len(data) or at + 2 + data[at + 1] > len(data):
            return None
        found[code] = data[at + 2:at + 2 + data[at + 1]]
        at += 2 + data[at + 1]
    return None


def question(query):
    """A DNS query's name and type, or None."""
    if len(query) < 12:
        return None
    labels, at = [], 12
    while at < len(query) and query[at] != 0:
        length = query[at]
        if length > 63 or at + 1 + length > len(query):
            return None
        labels.append(query[at + 1:at + 1 + length].decode("ascii", "replace"))
        at += 1 + length
    if at + 5 > len(query):
        return None
    kind = struct.unpack("!H", query[at + 1:at + 3])[0]
    return ".".join(labels).lower(), kind, query[12:at + 5]


def answer_of(query):
    asked = question(query)
    if asked is None:
        return None
    name, kind, asked_bytes = asked
    known = name == THE_NAME
    records = b""
    if known and kind == 1:
        records = b"\xc0\x0c" + struct.pack("!HHIH", 1, 1, 60, 4) + ITS_ADDRESS
    flags = 0x8180 if known else 0x8183
    header = query[:2] + struct.pack("!HHHHH", flags, 1, 1 if records else 0, 0, 0)
    return name, header + asked_bytes + records


def main():
    ports_file, events_file = sys.argv[1:3]
    os.closerange(3, 1024)
    stop = []
    for sig in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
        signal.signal(sig, lambda *_: stop.append(1))
    ours = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    ours.bind(("127.0.0.1", 0))
    probe = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    probe.bind(("127.0.0.1", 0))
    theirs = ("127.0.0.1", probe.getsockname()[1])
    probe.close()
    ours.settimeout(0.2)
    events = open(events_file, "w", buffering=1)
    with open(ports_file, "w") as file:
        file.write(f"{ours.getsockname()[1]} {theirs[1]}\n")

    def send(to, kind, payload):
        frame = to + ME_MAC + kind + payload
        ours.sendto(frame + bytes(max(0, 60 - len(frame))), theirs)

    def dhcp_answer(request, kind, card):
        out = bytearray(240)
        out[0], out[1], out[2] = 2, 1, 6
        out[4:8] = request[4:8]
        out[10:12] = request[10:12]
        out[16:20] = LEASED
        out[20:24] = ROUTER
        out[28:44] = request[28:44]
        out[236:240] = COOKIE
        body = bytes(out) + bytes([53, 1, kind, 54, 4]) + ROUTER
        for code, value in [(1, bytes([255, 255, 255, 0])), (3, ROUTER), (6, NAMES), (51, struct.pack("!I", 3600))]:
            body += bytes([code, len(value)]) + value
        body += b"\xff"
        send(EVERYONE_MAC, IPV4, udp_packet(ROUTER, EVERYONE, body, 67, 68))

    while not stop:
        try:
            frame = ours.recv(4096)
        except (socket.timeout, InterruptedError):
            continue
        source_mac, kind, payload = frame[6:12], frame[12:14], frame[14:]
        if kind == ARP and len(payload) >= 28:
            operation = struct.unpack("!H", payload[6:8])[0]
            if operation == 1 and payload[24:28] in (ROUTER, NAMES):
                send(source_mac, ARP, struct.pack("!HHBBH", 1, 0x0800, 6, 4, 2) + ME_MAC + payload[24:28] + payload[8:14] + payload[14:18])
            continue
        if kind != IPV4 or len(payload) < 20 or payload[0] != 0x45:
            continue
        total = struct.unpack("!H", payload[2:4])[0]
        protocol, source, destination = payload[9], payload[12:16], payload[16:20]
        inner = payload[20:total]
        from_text = ".".join(str(b) for b in source)
        if protocol == ICMP and destination == ROUTER and len(inner) >= 8 and inner[0] == 8:
            events.write(f"ping {from_text}\n")
            reply = b"\x00\x00\x00\x00" + inner[4:]
            reply = reply[:2] + struct.pack("!H", checksum(reply)) + reply[4:]
            send(source_mac, IPV4, ip_packet(ICMP, ROUTER, source, reply))
            continue
        if protocol != UDP or len(inner) < 8:
            continue
        source_port, destination_port = struct.unpack("!HH", inner[:4])
        data = inner[8:]
        if destination_port == 67:
            options = dhcp_options(data)
            if len(data) < 240 or data[0] != 1 or data[236:240] != COOKIE or not options or 53 not in options:
                continue
            if options[53] == bytes([DISCOVER]):
                events.write("dhcp DISCOVER\n")
                dhcp_answer(data, OFFER, source_mac)
            elif options[53] == bytes([REQUEST]):
                events.write("dhcp REQUEST\n")
                dhcp_answer(data, ACK, source_mac)
        elif destination_port == 53 and destination == NAMES:
            answered = answer_of(data)
            if answered is not None:
                name, reply = answered
                events.write(f"dns {name} {from_text}\n")
                send(source_mac, IPV4, udp_packet(NAMES, source, reply, 53, source_port))
    events.close()
    return 0


if __name__ == "__main__":
    sys.exit(main())
