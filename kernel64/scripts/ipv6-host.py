#!/usr/bin/env python3
"""ipv6-host.py PORTS VERDICT - this host, as the machine sees it over
IPv6 through QEMU's own network (K36).

QEMU's "user" network is a router for IPv6 as well: it advertises
fec0::/64, and fec0::2 is this host - what the machine sends there
reaches this host's ::1. Two ports of ::1 are written to PORTS:

  TCP   every byte a connection sends is sent back, until it is done;
        then this side is done too
  UDP   every datagram is sent back to where it came from

On SIGTERM one line is written to VERDICT: "host6: ok: N connections,
B bytes, D datagrams", or "host6: FAIL ..." if nothing came.
"""
import signal
import socket
import sys
import threading


def main():
    ports_file, verdict_file = sys.argv[1:3]
    listener = socket.socket(socket.AF_INET6, socket.SOCK_STREAM)
    listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    listener.bind(("::1", 0))
    listener.listen(8)
    listener.settimeout(0.1)
    datagrams = socket.socket(socket.AF_INET6, socket.SOCK_DGRAM)
    datagrams.bind(("::1", 0))
    datagrams.settimeout(0.1)
    with open(ports_file, "w") as file:
        file.write(f"{listener.getsockname()[1]} {datagrams.getsockname()[1]}\n")

    stop = threading.Event()
    signal.signal(signal.SIGTERM, lambda *_: stop.set())
    counted = {"connections": 0, "bytes": 0, "datagrams": 0}
    lock = threading.Lock()

    def echo(connection):
        with connection:
            connection.settimeout(30)
            try:
                while True:
                    data = connection.recv(65536)
                    if not data:
                        break
                    connection.sendall(data)
                    with lock:
                        counted["bytes"] += len(data)
                connection.shutdown(socket.SHUT_WR)
            except OSError:
                pass

    def udp():
        while not stop.is_set():
            try:
                data, peer = datagrams.recvfrom(65536)
            except (socket.timeout, InterruptedError):
                continue
            datagrams.sendto(data, peer)
            with lock:
                counted["datagrams"] += 1

    threading.Thread(target=udp, daemon=True).start()
    while not stop.is_set():
        try:
            connection, _ = listener.accept()
        except (socket.timeout, InterruptedError):
            continue
        with lock:
            counted["connections"] += 1
        threading.Thread(target=echo, args=(connection,), daemon=True).start()

    said = f"{counted['connections']} connections, {counted['bytes']} bytes, {counted['datagrams']} datagrams"
    with open(verdict_file, "w") as file:
        if counted["connections"] and counted["datagrams"]:
            file.write(f"host6: ok: {said}\n")
        else:
            file.write(f"host6: FAIL: nothing came over IPv6 ({said})\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
