#!/usr/bin/env python3
"""dns-host.py PORT_FILE - a name server on this host, for the machine's
getaddrinfo (TheTaaJ K31), through QEMU's own network: the machine sends
to 10.0.2.2:PORT, QEMU passes it to 127.0.0.1:PORT here.

A UDP port of this host is chosen and written to PORT_FILE. Then each
question for an A record is answered:

  taaj.test          10.0.2.99 and 10.0.2.98
  alias.taaj.test    an alias (CNAME) of taaj.test, and its addresses
  empty.taaj.test    the name is there, with no address
  anything else      no such name (NXDOMAIN)

Until SIGTERM.
"""
import signal
import socket
import struct
import sys

ZONE = {
    b"taaj.test": [bytes([10, 0, 2, 99]), bytes([10, 0, 2, 98])],
    b"empty.taaj.test": [],
}
ALIASES = {b"alias.taaj.test": b"taaj.test"}


def labels(name):
    return b"".join(bytes([len(part)]) + part for part in name.split(b".")) + b"\0"


def answer(query):
    ident, _flags, questions = struct.unpack("!HHH", query[:6])
    if questions != 1:
        return None
    at, parts = 12, []
    while query[at]:
        parts.append(query[at + 1:at + 1 + query[at]])
        at += 1 + query[at]
    name = b".".join(parts).lower()
    question = query[12:at + 5]
    records = []
    target = ALIASES.get(name)
    if target is not None:
        records.append(b"\xc0\x0c" + struct.pack("!HHIH", 5, 1, 300, len(labels(target))) + labels(target))
        owner = labels(target)
    else:
        target, owner = name, b"\xc0\x0c"
    if target not in ZONE:
        return struct.pack("!HHHHHH", ident, 0x8183, 1, 0, 0, 0) + question
    for address in ZONE[target]:
        records.append(owner + struct.pack("!HHIH", 1, 1, 300, 4) + address)
    return struct.pack("!HHHHHH", ident, 0x8180, 1, len(records), 0, 0) + question + b"".join(records)


def main():
    port_file = sys.argv[1]
    server = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    server.bind(("127.0.0.1", 0))
    server.settimeout(0.5)
    stop = []
    signal.signal(signal.SIGTERM, lambda *_: stop.append(True))
    with open(port_file, "w") as f:
        f.write(f"{server.getsockname()[1]}\n")
    while not stop:
        try:
            query, sender = server.recvfrom(512)
        except (socket.timeout, InterruptedError):
            continue
        try:
            reply = answer(query)
        except (IndexError, struct.error):
            reply = None
        if reply is not None:
            server.sendto(reply, sender)


if __name__ == "__main__":
    main()
