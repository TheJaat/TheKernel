#!/usr/bin/env python3
"""ntp-host.py PORT_FILE - a time server on this host (SNTP, RFC 4330), for
the machine's network time (TheTaaJ K156), through QEMU's own network:
the machine asks 10.0.2.2:PORT, QEMU passes it to 127.0.0.1:PORT here.

A UDP port of this host is chosen and written to PORT_FILE. Each
question is answered as a stratum-1 server whose clock says
2030-01-02 03:04:05 UTC at the first question, and goes on from there - a
time the machine could not have had by chance. Until SIGTERM.

The clock starts at the first question, not when this starts: the test
starts this before qemu-boot.sh waits for a CPU slot, and in test64 that
wait was 21.5 minutes (stack-night-1), which put the answer outside any
window the test could check.
"""
import signal
import socket
import struct
import sys
import time

FROM_1900 = 2_208_988_800
# 2030-01-02 03:04:05 UTC, in seconds since 1970.
START = 1_893_553_445


def timestamp(seconds):
    whole = int(seconds)
    return struct.pack("!II", (whole + FROM_1900) & 0xFFFFFFFF, int((seconds - whole) * (1 << 32)))


def main():
    server = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    server.bind(("127.0.0.1", 0))
    server.settimeout(0.5)
    stop = []
    signal.signal(signal.SIGTERM, lambda *_: stop.append(True))
    began = None
    with open(sys.argv[1], "w") as f:
        f.write(f"{server.getsockname()[1]}\n")
    while not stop:
        try:
            question, sender = server.recvfrom(512)
        except (socket.timeout, InterruptedError):
            continue
        if len(question) < 48 or question[0] & 7 != 3:
            continue
        if began is None:
            began = time.monotonic()
        now = START + (time.monotonic() - began)
        # Version as asked, mode 4 (a server); stratum 1; the question's
        # transmit time as the answer's origin.
        answer = bytes([(question[0] & 0x38) | 4, 1, 6, 0xEC]) + bytes(8) + b"TAAJ"
        answer += timestamp(now) + question[40:48] + timestamp(now) + timestamp(now)
        server.sendto(answer, sender)


if __name__ == "__main__":
    main()
