#!/usr/bin/env python3
"""dhcp-wire.py PORTS VERDICT LOG - a DHCP server with short leases on
the other end of the cable, for the lease's whole life (TheTaaJ
dhcp-renew-1).

QEMU's own network gives a lease of a day: nobody would see it renewed.
This one is the network's router, 10.0.2.2, and its DHCP server, written
without a line of the system's own code (as wire-ip.py): QEMU hands
every frame the machine sends to a UDP port here, and every datagram
sent back is a frame its card receives.

What it does, and checks:

  - DISCOVER, OFFER, REQUEST, ACK: 10.0.2.15/24 for 30 s, no T1 or T2
    said - the client's own must be half and seven eighths of it.
  - RENEWING, three times: each a REQUEST from 10.0.2.15 (ciaddr), to
    10.0.2.2 alone (its IP and card address), naming neither address nor
    server (RFC 2131 4.3.2), about half the lease after the last ACK;
    each answered with a lease a second longer (31, 32, 33 s), so the
    machine's log says each apart.
  - Then silence: the next renewal at T1 is not answered, and no other
    REQUEST goes to the server alone (RFC 2131's minute between them is
    longer than what is left until T2). REBINDING: the same REQUEST to
    everyone, at about seven eighths; not answered. At the lease's end the machine must
    drop the address and DISCOVER again, from 0.0.0.0.
  - That DISCOVER gets another address, 10.0.2.16, for an hour with T1
    and T2 said (1800 s, 3150 s): the machine takes it.

Times are the host's, the machine's timers its own: each is allowed a
few seconds either way (a boot under TCG, on a busy host).

"Who has 10.0.2.2?" is answered, as a router does; IPv6 is passed over.
PORTS and VERDICT are as wire.py's: the two UDP ports are written to
the first, and on SIGTERM one line - "dhcp-wire: ok ..." or
"dhcp-wire: FAIL ..." - to the second. LOG is not read: the machine's
own lines are the test script's to check.
"""
import signal
import socket
import struct
import sys
import time

ME, ME_MAC = bytes([10, 0, 2, 2]), bytes.fromhex("52550a000202")
FIRST, SECOND = bytes([10, 0, 2, 15]), bytes([10, 0, 2, 16])
EVERYONE_MAC, EVERYONE = b"\xff" * 6, b"\xff" * 4
ARP, IPV4 = b"\x08\x06", b"\x08\x00"
UDP = 17
COOKIE = bytes([99, 130, 83, 99])
DISCOVER, OFFER, REQUEST, ACK = 1, 2, 3, 5
LEASE = 30
RENEWALS = 3
# How far the machine's times may be from the ones asked for, in
# seconds: its clock and this host's, and a boot's pauses under TCG.
SLACK = 4.0


def checksum(data):
    if len(data) % 2:
        data += b"\0"
    total = sum(struct.unpack(f"!{len(data) // 2}H", data))
    while total >> 16:
        total = (total & 0xFFFF) + (total >> 16)
    return ~total & 0xFFFF


def udp_packet(source, destination, data, source_port=67, destination_port=68):
    length = 8 + len(data)
    pseudo = source + destination + struct.pack("!BBH", 0, UDP, length)
    check = checksum(pseudo + struct.pack("!HHHH", source_port, destination_port, length, 0) + data) or 0xFFFF
    segment = struct.pack("!HHHH", source_port, destination_port, length, check) + data
    header = struct.pack("!BBHHHBBH4s4s", 0x45, 0, 20 + len(segment), 0x4242, 0, 64, UDP, 0, source, destination)
    return header[:10] + struct.pack("!H", checksum(header)) + header[12:] + segment


def options_of(data):
    """A DHCP message's options, as {code: bytes}, or None if they are
    not well formed."""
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


class Wire:
    def __init__(self, ports_file):
        self.ours = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.ours.bind(("127.0.0.1", 0))
        probe = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        probe.bind(("127.0.0.1", 0))
        self.theirs = ("127.0.0.1", probe.getsockname()[1])
        probe.close()
        with open(ports_file, "w") as file:
            file.write(f"{self.ours.getsockname()[1]} {self.theirs[1]}\n")
        self.ours.settimeout(0.2)
        self.card = None
        self.wrong = []
        self.stop = False

    def fault(self, what):
        if what not in self.wrong:
            self.wrong.append(what)

    def send(self, to, kind, payload):
        frame = to + ME_MAC + kind + payload
        self.ours.sendto(frame + bytes(max(0, 60 - len(frame))), self.theirs)

    def dhcp(self):
        """The next DHCP message from the machine, as (when, IP
        destination, frame destination, BOOTP bytes, options) - ARP for
        this router answered, everything else passed over on the way.
        None if told to stop."""
        while not self.stop:
            try:
                frame = self.ours.recv(4096)
            except (socket.timeout, InterruptedError):
                continue
            to, source, kind, payload = frame[:6], frame[6:12], frame[12:14], frame[14:]
            if self.card is None:
                self.card = source
            if kind == ARP and len(payload) >= 28:
                operation = struct.unpack("!H", payload[6:8])[0]
                if operation == 1 and payload[24:28] == ME:
                    self.send(source, ARP, struct.pack("!HHBBH", 1, 0x0800, 6, 4, 2) + ME_MAC + ME + payload[8:14] + payload[14:18])
                continue
            if kind != IPV4 or len(payload) < 28 or payload[9] != UDP:
                continue
            total = struct.unpack("!H", payload[2:4])[0]
            inner = payload[20:total]
            if inner[2:4] != b"\x00\x43" or inner[0:2] != b"\x00\x44":
                continue
            pseudo = payload[12:16] + payload[16:20] + struct.pack("!BBH", 0, UDP, len(inner))
            if checksum(pseudo + inner) != 0:
                self.fault("a DHCP message with a wrong UDP checksum")
                continue
            data = inner[8:]
            options = options_of(data)
            if len(data) < 240 or data[0] != 1 or data[236:240] != COOKIE or options is None or 53 not in options:
                self.fault("a DHCP message that is not one")
                continue
            return time.time(), payload[16:20], to, payload[12:16], data, options
        return None

    def answer(self, request, kind, address, options, unicast):
        """A reply of `kind` to `request`, giving `address`: to everyone,
        or to `address` itself (an answer in RENEWING)."""
        out = bytearray(240)
        out[0], out[1], out[2] = 2, 1, 6
        out[4:8] = request[4:8]
        out[10:12] = request[10:12]
        out[12:16] = request[12:16]
        out[16:20] = address
        out[20:24] = ME
        out[28:44] = request[28:44]
        out[236:240] = COOKIE
        body = bytes(out) + bytes([53, 1, kind, 54, 4]) + ME
        for code, value in options:
            body += bytes([code, len(value)]) + value
        body += b"\xff"
        to_ip, to_mac = (address, self.card) if unicast else (EVERYONE, EVERYONE_MAC)
        self.send(to_mac, IPV4, udp_packet(ME, to_ip, body))


def lease_options(seconds, t1=None, t2=None):
    said = [(1, bytes([255, 255, 255, 0])), (3, ME), (51, struct.pack("!I", seconds))]
    if t1 is not None:
        said += [(58, struct.pack("!I", t1)), (59, struct.pack("!I", t2))]
    return said


def main():
    ports_file, verdict_file = sys.argv[1:3]
    wire = Wire(ports_file)
    signal.signal(signal.SIGTERM, lambda *_: setattr(wire, "stop", True))
    done = []
    seen = []

    def check(passed, what):
        (done.append if passed else wire.fault)(what)

    def near(seconds, wanted):
        return wanted - SLACK <= seconds <= wanted + SLACK

    # The first lease: DISCOVER, then the REQUEST taking it. The boot's
    # exchange sends DISCOVER again, and its REQUEST every 500 ms, until
    # answered: on a loaded host an answer can be late, so each repeat is
    # answered as the first (the second review of dhcp-renew-1).
    offered = acked = False
    last = None
    while not wire.stop and not acked:
        asked = wire.dhcp()
        if asked is None:
            break
        when, to_ip, to_mac, source, data, options = asked
        if options[53] == bytes([DISCOVER]):
            if not offered:
                check(to_ip == EVERYONE and source == bytes(4) and data[12:16] == bytes(4), "the first DISCOVER is to everyone, from 0.0.0.0")
                check(all(code in options.get(55, b"") for code in (51, 58, 59)), "the DISCOVER asks for the lease time, T1 and T2")
                offered = True
            wire.answer(data, OFFER, FIRST, lease_options(LEASE), False)
        elif offered and options[53] == bytes([REQUEST]):
            check(options.get(50) == FIRST and options.get(54) == ME, "the REQUEST takes the offer: option 50 and 54")
            wire.answer(data, ACK, FIRST, lease_options(LEASE), False)
            last, acked = when, True
    if acked:
        # RENEWING at T1, RENEWALS times, each lease a second longer.
        n = 0
        while n < RENEWALS:
            asked = wire.dhcp()
            if asked is None:
                break
            when, to_ip, to_mac, source, data, options = asked
            if n == 0 and options[53] == bytes([REQUEST]) and options.get(50) == FIRST and options.get(54) == ME:
                # The boot's REQUEST again, sent before our ACK reached
                # it: answered again; its lease counts from the first.
                wire.answer(data, ACK, FIRST, lease_options(LEASE), False)
                continue
            lease = LEASE + n
            gap = when - last
            seen.append(f"renewal {n + 1} {gap:.1f} s after the REQUEST")
            check(options[53] == bytes([REQUEST]), f"renewal {n + 1} is a REQUEST")
            check(to_ip == ME and to_mac == ME_MAC, f"renewal {n + 1} goes to the server alone (its IP and card address)")
            check(source == FIRST and data[12:16] == FIRST, f"renewal {n + 1} comes from 10.0.2.15, in ciaddr")
            check(50 not in options and 54 not in options, f"renewal {n + 1} names neither address nor server")
            check(near(gap, lease / 2), f"renewal {n + 1} at T1, half of {lease} s ({gap:.1f} s)")
            wire.answer(data, ACK, FIRST, lease_options(lease + 1), True)
            last = when
            n += 1
        # Silence now: a REQUEST to everyone at T2, then DISCOVER at the
        # end - RENEWING sends no more before T2, the lease being short
        # (RFC 2131's minute between them).
        final = LEASE + RENEWALS
        rebound = renewing = None
        while not wire.stop:
            asked = wire.dhcp()
            if asked is None:
                break
            when, to_ip, to_mac, source, data, options = asked
            gap = when - last
            if options[53] == bytes([REQUEST]) and to_ip == EVERYONE:
                if rebound is None:
                    rebound = gap
                    seen.append(f"rebinding {gap:.1f} s after the REQUEST")
                    check(source == FIRST and data[12:16] == FIRST and 50 not in options and 54 not in options, "REBINDING's REQUEST is from 10.0.2.15, naming neither address nor server")
                    check(near(gap, final * 7 / 8), f"REBINDING at T2, seven eighths of {final} s ({gap:.1f} s)")
                continue
            if options[53] == bytes([REQUEST]):
                # RENEWING once, at T1, not answered; a second before T2
                # would be against RFC 2131's minute.
                if renewing is None and rebound is None:
                    renewing = gap
                    seen.append(f"renewing unanswered {gap:.1f} s after the REQUEST")
                    check(to_ip == ME and to_mac == ME_MAC and data[12:16] == FIRST, "the unanswered renewal goes to the server alone, from 10.0.2.15")
                    check(near(gap, final / 2), f"the unanswered renewal at T1, half of {final} s ({gap:.1f} s)")
                else:
                    check(False, f"a second REQUEST to the server alone, {gap:.1f} s after the REQUEST")
                continue
            if options[53] == bytes([DISCOVER]):
                seen.append(f"DISCOVER {gap:.1f} s after the REQUEST")
                check(renewing is not None and rebound is not None, "RENEWING and REBINDING came before the lease's end")
                check(source == bytes(4) and data[12:16] == bytes(4), "after the lease's end, DISCOVER from 0.0.0.0: the address is no longer used")
                check(near(gap, final), f"the lease dropped at its end, {final} s ({gap:.1f} s)")
                # Another address, for an hour, T1 and T2 said.
                wire.answer(data, OFFER, SECOND, lease_options(3600, 1800, 3150), False)
                asked = wire.dhcp()
                if asked is not None:
                    when, to_ip, to_mac, source, data, options = asked
                    check(options[53] == bytes([REQUEST]) and options.get(50) == SECOND, "the new offer is taken")
                    wire.answer(data, ACK, SECOND, lease_options(3600, 1800, 3150), False)
                    done.append("END")
                break
    # Whatever the machine still asks: passed over until told to stop
    # (no DHCP message is expected for half an hour).
    while not wire.stop:
        asked = wire.dhcp()
        if asked is not None:
            wire.fault(f"a DHCP message after the last lease: type {asked[5][53].hex()}")

    finished = "END" in done
    counted = f"{len(done) - finished} checks; " + "; ".join(seen)
    if not finished and not wire.wrong:
        wire.fault("stopped before the lease's whole life was seen")
    with open(verdict_file, "w") as file:
        if wire.wrong:
            file.write(f"dhcp-wire: FAIL: {'; '.join(wire.wrong)} ({counted})\n")
        else:
            file.write(f"dhcp-wire: ok: {counted}\n")
    return 1 if wire.wrong else 0


if __name__ == "__main__":
    sys.exit(main())
