#!/usr/bin/env python3
"""netsurf-web-host.py - the web server on this host that
netsurf-web64-test's machine fetches from (K235 step 3, k235-web-1).

    usage: netsurf-web-host.py PORTFILE LOG CERT KEY JPEG

Listens on 127.0.0.1 twice (QEMU's user network gives it to the machine
as 10.0.2.2): HTTP on one port, and HTTPS on another with CERT (PEM, the
leaf the test made for web.taaj.test) and KEY, TLS 1.3 only. Writes
"HTTP-PORT HTTPS-PORT" to PORTFILE, and to LOG one line a request,
"SCHEME METHOD TARGET HOST" (HOST: its Host header), an
"ACCEPT-ENCODING ..." line after /page.html's (and "GZIP SENT WHOLE",
its sizes on the wire and undone, when it went in gzip), and for a TLS
handshake that failed "TLS-FAILED REASON" (OpenSSL's words: the
client's alert).
It runs until it is killed. Each answer closes its connection, as the
fetcher asks.

    /start        302 to /page.html: the fetcher hands the redirect to
                  NetSurf, which follows it
    /page.html    the page: a 160 x 120 PNG and the JPEG, each its own
                  block, and two pictures that must be refused; in gzip
                  (Content-Encoding) when the request accepts it
    /pink.png     160 x 120 of #e01a7a, made here (zlib), sent with a
                  Content-Length
    /photo.jpg    JPEG (image/testdata/base444.jpg: 37 x 29), sent in
                  chunks (Transfer-Encoding: chunked)
    /broken.png   a PNG signature and then nonsense
    /huge.png     a whole, valid PNG header that says 9000 x 9000: more
                  than taaj/image.h's limit (8192 a side, 16 megapixels)
"""

import gzip
import os
import ssl
import struct
import sys
import threading
import zlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PORTFILE, LOG, CERT, KEY, JPEG = sys.argv[1:6]
PINK = (0xE0, 0x1A, 0x7A)
lock = threading.Lock()

PAGE = b"""<!DOCTYPE html>
<html>
<head>
<title>Pictures - TheTaaJ</title>
<style>
body { background: #ffffff; color: #000000; margin: 8px; }
img { display: block; }
</style>
</head>
<body>
<img src="pink.png" alt="">
<img src="photo.jpg" alt="">
<p>Two pictures above; two below that are refused.</p>
<img src="broken.png" alt="">
<img src="huge.png" alt="">
</body>
</html>
"""


def chunk(kind, data):
    body = kind + data
    return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body))


def png(width, height, rgb, rows=True):
    """An 8-bit RGB PNG of one colour; only its header if not rows."""
    header = chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
    data = b""
    if rows:
        row = b"\x00" + bytes(rgb) * width
        data = chunk(b"IDAT", zlib.compress(row * height, 9))
    return b"\x89PNG\r\n\x1a\n" + header + data + chunk(b"IEND", b"")


PINK_PNG = png(160, 120, PINK)
with open(JPEG, "rb") as f:
    PHOTO = f.read()
BROKEN = b"\x89PNG\r\n\x1a\n" + b"not a chunk at all " * 8
HUGE = png(9000, 9000, PINK, rows=False)


def log(line):
    with lock, open(LOG, "a") as f:
        f.write(line + "\n")


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def send(self, status, body, kind, extra=()):
        self.send_response(status)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Connection", "close")
        for name, value in extra:
            self.send_header(name, value)
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        scheme = "https" if isinstance(self.connection, ssl.SSLSocket) else "http"
        log(f"{scheme} GET {self.path} {self.headers.get('Host', '-')}")
        self.close_connection = True
        try:
            if self.path == "/start":
                self.send(302, b"", "text/html", [("Location", "/page.html")])
            elif self.path == "/page.html":
                encodings = self.headers.get("Accept-Encoding") or ""
                log(f"ACCEPT-ENCODING {encodings}")
                if "gzip" in encodings:
                    zipped = gzip.compress(PAGE, mtime=0)
                    log(f"GZIP {len(zipped)} {len(PAGE)}")
                    self.send(200, zipped, "text/html; charset=utf-8", [("Content-Encoding", "gzip")])
                else:
                    self.send(200, PAGE, "text/html; charset=utf-8")
            elif self.path == "/pink.png":
                self.send(200, PINK_PNG, "image/png")
            elif self.path == "/photo.jpg":
                self.send_response(200)
                self.send_header("Content-Type", "image/jpeg")
                self.send_header("Transfer-Encoding", "chunked")
                self.send_header("Connection", "close")
                self.end_headers()
                for at in range(0, len(PHOTO), 500):
                    piece = PHOTO[at:at + 500]
                    self.wfile.write(b"%x\r\n%s\r\n" % (len(piece), piece))
                self.wfile.write(b"0\r\n\r\n")
            elif self.path == "/broken.png":
                self.send(200, BROKEN, "image/png")
            elif self.path == "/huge.png":
                self.send(200, HUGE, "image/png")
            else:
                self.send(404, b"<!DOCTYPE html><title>Not here</title>", "text/html")
        except (BrokenPipeError, ConnectionResetError):
            pass


class Plain(ThreadingHTTPServer):
    daemon_threads = True


class Secure(ThreadingHTTPServer):
    """HTTPS: each connection's handshake in its own thread, a failed
    one logged with OpenSSL's reason."""
    daemon_threads = True

    def __init__(self, address, handler, context):
        super().__init__(address, handler)
        self.context = context

    def finish_request(self, request, client_address):
        try:
            request = self.context.wrap_socket(request, server_side=True)
        except (ssl.SSLError, OSError) as error:
            log(f"TLS-FAILED {getattr(error, 'reason', None) or error}")
            request.close()
            return
        try:
            super().finish_request(request, client_address)
        finally:
            try:
                request.close()
            except OSError:
                pass


context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.minimum_version = ssl.TLSVersion.TLSv1_3
context.load_cert_chain(CERT, KEY)
plain = Plain(("127.0.0.1", 0), Handler)
secure = Secure(("127.0.0.1", 0), Handler, context)
threading.Thread(target=secure.serve_forever, daemon=True).start()
with open(PORTFILE + ".part", "w") as f:
    f.write(f"{plain.server_address[1]} {secure.server_address[1]}\n")
os.replace(PORTFILE + ".part", PORTFILE)
plain.serve_forever()
