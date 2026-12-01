#!/usr/bin/env python3
"""netbench-host.py PORT_FILE - the other side of netbench (TheTaaJ K53),
through QEMU's own network: the machine connects to 10.0.2.2:PORT, QEMU
to 127.0.0.1:PORT here.

Three TCP ports of this host are chosen and written to PORT_FILE, as
"SINK SOURCE CLOSE":

  SINK    takes everything sent to it until the end, then says how many
          bytes (8, little-endian) and closes
  SOURCE  reads how many bytes it is asked for (8, little-endian), sends
          that many, and closes
  CLOSE   accepts a connection and closes it at once

Each connection in a thread of its own. Until SIGTERM.
"""
import signal
import socket
import struct
import sys
import threading

CHUNK = bytes(64 << 10)


def read_exactly(conn, n):
    data = b""
    while len(data) < n:
        part = conn.recv(n - len(data))
        if not part:
            return None
        data += part
    return data


def sink(conn):
    total = 0
    while True:
        part = conn.recv(1 << 16)
        if not part:
            break
        total += len(part)
    conn.sendall(struct.pack("<Q", total))


def source(conn):
    asked = read_exactly(conn, 8)
    if asked is None:
        return
    left = struct.unpack("<Q", asked)[0]
    while left > 0:
        n = min(left, len(CHUNK))
        conn.sendall(CHUNK[:n])
        left -= n


def close(_conn):
    pass


def serve(listener, handler):
    while True:
        try:
            conn, _ = listener.accept()
        except OSError:
            return

        def run(conn=conn):
            try:
                handler(conn)
            except OSError:
                pass
            finally:
                conn.close()

        threading.Thread(target=run, daemon=True).start()


def main():
    listeners = []
    for handler in (sink, source, close):
        listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        listener.bind(("127.0.0.1", 0))
        listener.listen(64)
        listeners.append(listener)
        threading.Thread(target=serve, args=(listener, handler), daemon=True).start()
    stop = threading.Event()
    signal.signal(signal.SIGTERM, lambda *_: stop.set())
    with open(sys.argv[1], "w") as f:
        f.write(" ".join(str(l.getsockname()[1]) for l in listeners) + "\n")
    while not stop.wait(0.5):
        pass


if __name__ == "__main__":
    main()
