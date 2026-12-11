#!/usr/bin/env python3
"""dns-host.py PORT_FILE - a name server on this host, for the machine's
getaddrinfo, getnameinfo and gethostbyname (TheTaaJ K31, dns6-1), through
QEMU's own network: the machine sends to 10.0.2.2:PORT, QEMU passes it to
127.0.0.1:PORT here - over UDP, and over TCP on the same port number.

A port of this host is chosen and written to PORT_FILE. Then each
question is answered:

  taaj.test            A 10.0.2.99 and 10.0.2.98; AAAA fd00::99
  alias.taaj.test      an alias (CNAME) of taaj.test, and its addresses
  chain.taaj.test      an alias of alias.taaj.test: two CNAMEs, then them
  six.taaj.test        AAAA fd00::6 only; no A
  empty.taaj.test      the name is there, with no address
  big.taaj.test        A 10.0.3.1 to 10.0.3.40: over UDP cut short (TC,
                       no records), over TCP whole (more than 512 bytes)
  99.2.0.10.in-addr.arpa, and fd00::99's ip6.arpa name
                       PTR taaj.test
  anything else        no such name (NXDOMAIN)

It closes every descriptor it was given beyond the first three - the
test lock's among them, so that a server left behind does not hold it -
and ends at SIGTERM (or SIGINT, or SIGHUP).
"""
import ipaddress
import os
import select
import signal
import socket
import struct
import sys

A, CNAME, PTR, AAAA = 1, 5, 12, 28

ADDRESSES = {
    (b"taaj.test", A): [bytes([10, 0, 2, 99]), bytes([10, 0, 2, 98])],
    (b"taaj.test", AAAA): [ipaddress.ip_address("fd00::99").packed],
    (b"six.taaj.test", AAAA): [ipaddress.ip_address("fd00::6").packed],
    (b"big.taaj.test", A): [bytes([10, 0, 3, n]) for n in range(1, 41)],
}
NAMES = {b"taaj.test", b"six.taaj.test", b"empty.taaj.test", b"big.taaj.test"}
ALIASES = {b"alias.taaj.test": b"taaj.test", b"chain.taaj.test": b"alias.taaj.test"}


def reverse(text):
    return ipaddress.ip_address(text).reverse_pointer.encode()


POINTERS = {reverse("10.0.2.99"): b"taaj.test", reverse("fd00::99"): b"taaj.test"}


def labels(name):
    return b"".join(bytes([len(part)]) + part for part in name.split(b".")) + b"\0"


def record(owner, kind, data):
    return owner + struct.pack("!HHIH", kind, 1, 300, len(data)) + data


def answer(query, over_tcp):
    ident, _flags, questions = struct.unpack("!HHH", query[:6])
    if questions != 1:
        return None
    at, parts = 12, []
    while query[at]:
        parts.append(query[at + 1:at + 1 + query[at]])
        at += 1 + query[at]
    name = b".".join(parts).lower()
    kind = struct.unpack("!H", query[at + 1:at + 3])[0]
    question = query[12:at + 5]
    records, owner = [], b"\xc0\x0c"
    while name in ALIASES:
        target = ALIASES[name]
        records.append(record(owner, CNAME, labels(target)))
        name, owner = target, labels(target)
    if kind == PTR and name in POINTERS:
        records.append(record(owner, PTR, labels(POINTERS[name])))
    elif name in NAMES:
        records.extend(record(owner, kind, data) for data in ADDRESSES.get((name, kind), []))
    else:
        return struct.pack("!HHHHHH", ident, 0x8183, 1, 0, 0, 0) + question
    reply = struct.pack("!HHHHHH", ident, 0x8180, 1, len(records), 0, 0) + question + b"".join(records)
    if len(reply) > 512 and not over_tcp:
        # Cut short (TC): the question again, no records.
        return struct.pack("!HHHHHH", ident, 0x8380, 1, 0, 0, 0) + question
    return reply


def serve_tcp(connection):
    connection.settimeout(2)
    try:
        head = connection.recv(2)
        size = struct.unpack("!H", head)[0]
        query = b""
        while len(query) < size:
            piece = connection.recv(size - len(query))
            if not piece:
                return
            query += piece
        reply = answer(query, True)
        if reply is not None:
            connection.sendall(struct.pack("!H", len(reply)) + reply)
    except (OSError, IndexError, struct.error):
        pass
    finally:
        connection.close()


def main():
    os.closerange(3, os.sysconf("SC_OPEN_MAX"))
    port_file = sys.argv[1]
    # A port free for both UDP and TCP.
    for _ in range(50):
        udp = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        udp.bind(("127.0.0.1", 0))
        tcp = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        tcp.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        try:
            tcp.bind(("127.0.0.1", udp.getsockname()[1]))
            break
        except OSError:
            udp.close()
            tcp.close()
    else:
        sys.exit("dns-host: no port free for both UDP and TCP")
    tcp.listen(8)
    stop = []
    for sig in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
        signal.signal(sig, lambda *_: stop.append(True))
    with open(port_file, "w") as f:
        f.write(f"{udp.getsockname()[1]}\n")
    while not stop:
        try:
            ready, _, _ = select.select([udp, tcp], [], [], 0.5)
        except InterruptedError:
            continue
        if udp in ready:
            query, sender = udp.recvfrom(512)
            try:
                reply = answer(query, False)
            except (IndexError, struct.error):
                reply = None
            if reply is not None:
                udp.sendto(reply, sender)
        if tcp in ready:
            connection, _ = tcp.accept()
            serve_tcp(connection)


if __name__ == "__main__":
    main()
