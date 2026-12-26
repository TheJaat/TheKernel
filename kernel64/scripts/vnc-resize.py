#!/usr/bin/env python3
"""vnc-resize.py SOCKET WIDTH HEIGHT - a monitor's size changed on the host,
as a VNC viewer's window resized does it (desktop-k232-1, monitors-test.sh).

Connects to QEMU's VNC server on the Unix socket SOCKET (`-vnc
unix:SOCKET`) and asks for the first output to be WIDTH x HEIGHT with
RFB's SetDesktopSize. QEMU passes the size to the display's device
(`dpy_set_ui_info`): a virtio GPU then reports output 0 at the new size,
the others as the host has them - none, for an output no viewer shows -
and raises VIRTIO_GPU_EVENT_DISPLAY. That is what a monitor plugged in,
changed or pulled out does on real hardware, and the one way to make
QEMU do it in a headless boot (its monitor has no command for it).

Only what the request needs: the handshake (RFB 3.8, no security), a
shared ClientInit, SetEncodings with ExtendedDesktopSize (-308, without
which a server need not take SetDesktopSize), then SetDesktopSize. No
picture is asked for, so the server sends none to read. Exits 0 once the
request is sent; QEMU applies it a moment later (its ui_info timer).
"""
import socket
import struct
import sys
import time


def read(sock, n):
    data = b""
    while len(data) < n:
        part = sock.recv(n - len(data))
        if not part:
            sys.exit(f"vnc-resize: the server closed the connection after {len(data)} of {n} bytes")
        data += part
    return data


def main():
    if len(sys.argv) != 4:
        sys.exit(__doc__.splitlines()[0])
    path, width, height = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
    sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    sock.settimeout(10)
    sock.connect(path)
    version = read(sock, 12)
    if not version.startswith(b"RFB 003."):
        sys.exit(f"vnc-resize: not an RFB server: {version!r}")
    sock.sendall(b"RFB 003.008\n")
    count = read(sock, 1)[0]
    if count == 0:
        length = struct.unpack(">I", read(sock, 4))[0]
        sys.exit("vnc-resize: refused: " + read(sock, length).decode(errors="replace"))
    types = read(sock, count)
    if 1 not in types:
        sys.exit(f"vnc-resize: the server wants a password or more (types {list(types)})")
    sock.sendall(bytes([1]))
    if struct.unpack(">I", read(sock, 4))[0] != 0:
        sys.exit("vnc-resize: the server refused the connection")
    sock.sendall(bytes([1]))  # shared: other viewers stay
    old_width, old_height = struct.unpack(">HH", read(sock, 4))
    read(sock, 16)  # its pixel format
    read(sock, struct.unpack(">I", read(sock, 4))[0])  # its name
    # SetEncodings: raw, and ExtendedDesktopSize.
    sock.sendall(struct.pack(">BBHii", 2, 0, 2, 0, -308))
    # SetDesktopSize: one screen, id 0, at 0,0.
    sock.sendall(struct.pack(">BxHHBx", 251, width, height, 1) + struct.pack(">IHHHHI", 0, 0, 0, width, height, 0))
    print(f"vnc-resize: asked for {width}x{height} (was {old_width}x{old_height})")
    # A moment for the server to read it before the connection goes.
    time.sleep(1)
    sock.close()


main()
