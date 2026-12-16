#!/usr/bin/env python3
"""browse-host.py - the web server on this host that browse64-test's
machine fetches from (browse-3).

    usage: browse-host.py PORTFILE LOG PICTURE

Listens on 127.0.0.1 (QEMU's user network gives it to the machine as
10.0.2.2), writes its port to PORTFILE, and each request it is asked,
as a line "GET TARGET" (or "POST TARGET"), to LOG; a POST's body as
"BODY ..." and a Cookie header as "COOKIE ..." after it. Each request's
connection, as "CLIENT-PORT TARGET", to LOG.peers: requests on one kept
connection share a port (K235). PICTURE is a PNG served as
/pic/tile.png. It runs until it is killed.

Connections are kept (HTTP/1.1, no "Connection: close"), but for the
answers that end by closing.

    /            a page: a sheet (/s.css), a picture, two forms, four links
    /find?q=...  the GET form's answer: what was asked for, in the title
    /login       POST: 303 to /home, with a cookie "session" of the user
    /home        whose session it is, by the cookie: the title says
    /moved       302 to /next/
    /next/       a page sent in chunks (Transfer-Encoding: chunked)
    /big         two megabytes and a byte: more than a page may be
    /slow        nothing for fifteen seconds: longer than browse waits
    /loop        302 to itself: more redirects than browse follows
    /gz          a page in gzip (Content-Encoding), if the request's
                 Accept-Encoding has gzip; the header is logged as
                 "ACCEPT-ENCODING ..." (browse-gzip-1)
    /deflate     a page in deflate (a zlib stream)
    /bomb        3 MiB of spaces in gzip, 3 KiB on the wire: more than a
                 page may be, once undone
    /br          Content-Encoding: br, which browse cannot read
"""

import gzip
import html
import sys
import zlib
import threading
import time
import urllib.parse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PORTFILE, LOG, PICTURE = sys.argv[1:4]
lock = threading.Lock()

FRONT = b"""<!doctype html>
<html><head><title>Fetched - TheTaaJ</title><link rel="stylesheet" href="s.css"></head>
<body><h1>A page from the host</h1>
<form action="/find"><input name="q" size="12"> <input type="submit" value="Find"></form>
<p><a href="/moved">moved</a> <a href="/big">big</a> <a href="/slow">slow</a> <a href="/loop">loop</a></p>
<form action="/login" method="post"><input name="user" size="8"> <input type="submit" value="Log in"></form>
<p><img src="pic/tile.png" alt="tile"></p>
</body></html>
"""


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def send(self, status, body, kind="text/html; charset=utf-8", extra=()):
        self.send_response(status)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(body)))
        for name, value in extra:
            self.send_header(name, value)
        self.end_headers()
        self.wfile.write(body)

    def heard(self, body=None):
        with lock, open(LOG, "a") as log, open(LOG + ".peers", "a") as peers:
            log.write(f"{self.command} {self.path}\n")
            if body is not None:
                log.write(f"BODY {body}\n")
            cookie = self.headers.get("Cookie")
            if cookie:
                log.write(f"COOKIE {cookie}\n")
            peers.write(f"{self.client_address[1]} {self.path}\n")
            encodings = self.headers.get("Accept-Encoding")
            if encodings and self.path in ("/gz", "/deflate"):
                log.write(f"ACCEPT-ENCODING {encodings}\n")

    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        body = self.rfile.read(length).decode("utf-8", "replace")
        self.heard(body)
        url = urllib.parse.urlsplit(self.path)
        if url.path == "/login":
            user = urllib.parse.parse_qs(body).get("user", [""])[0]
            self.send(303, b"", extra=[("Location", "/home"), ("Set-Cookie", f"session={urllib.parse.quote(user)}; Path=/; HttpOnly")])
        else:
            self.send(404, b"<!doctype html><title>Not here</title>")

    def do_GET(self):
        self.heard()
        url = urllib.parse.urlsplit(self.path)
        try:
            if url.path == "/":
                self.send(200, FRONT)
            elif url.path == "/s.css":
                self.send(200, b"h1 { color: #e03030 }\n", "text/css")
            elif url.path == "/pic/tile.png":
                with open(PICTURE, "rb") as f:
                    self.send(200, f.read(), "image/png")
            elif url.path == "/find":
                asked = urllib.parse.parse_qs(url.query).get("q", [""])[0]
                words = html.escape(asked)
                self.send(200, f"<!doctype html><title>Found: {words} - TheTaaJ</title><p>You asked for {words}.".encode())
            elif url.path == "/home":
                cookies = dict(c.strip().split("=", 1) for c in (self.headers.get("Cookie") or "").split(";") if "=" in c)
                who = html.escape(urllib.parse.unquote(cookies.get("session", "nobody")))
                self.send(200, f"<!doctype html><title>Home: {who} - TheTaaJ</title><p>Logged in as {who}.".encode())
            elif url.path == "/moved":
                self.send(302, b"", extra=[("Location", "/next/")])
            elif url.path == "/next/":
                self.send_response(200)
                self.send_header("Content-Type", "text/html")
                self.send_header("Transfer-Encoding", "chunked")
                self.end_headers()
                for piece in [b"<!doctype html><title>Next - TheTaaJ</title>", b"<p>Sent in pieces. ", b'<a href="../">Back to the front</a>.']:
                    self.wfile.write(b"%x\r\n%s\r\n" % (len(piece), piece))
                self.wfile.write(b"0\r\n\r\n")
            elif url.path == "/big":
                self.close_connection = True
                self.send(200, b"x" * ((2 << 20) + 1), "text/plain", extra=[("Connection", "close")])
            elif url.path == "/slow":
                time.sleep(15)
                self.close_connection = True
                self.send(200, b"late", extra=[("Connection", "close")])
            elif url.path == "/loop":
                self.send(302, b"", extra=[("Location", "/loop")])
            elif url.path == "/gz":
                page = b"<!doctype html><title>Gzipped - TheTaaJ</title><p>" + b"Squeezed for the wire. " * 2000
                if "gzip" in (self.headers.get("Accept-Encoding") or ""):
                    self.send(200, gzip.compress(page, mtime=0), extra=[("Content-Encoding", "gzip"), ("Vary", "Accept-Encoding")])
                else:
                    self.send(200, b"<!doctype html><title>Not gzipped - TheTaaJ</title>")
            elif url.path == "/deflate":
                page = b"<!doctype html><title>Deflated - TheTaaJ</title><p>" + b"Deflated for the wire. " * 500
                self.send(200, zlib.compress(page), extra=[("Content-Encoding", "deflate")])
            elif url.path == "/bomb":
                self.send(200, gzip.compress(b" " * (3 << 20), mtime=0), extra=[("Content-Encoding", "gzip")])
            elif url.path == "/br":
                self.send(200, b"\x0b\x02\x80hello\x03", extra=[("Content-Encoding", "br")])
            else:
                self.send(404, b"<!doctype html><title>Not here</title>")
        except (BrokenPipeError, ConnectionResetError):
            # The reader stopped reading: /big, refused as it came.
            self.close_connection = True


server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
server.daemon_threads = True
with open(PORTFILE, "w") as f:
    f.write(f"{server.server_address[1]}\n")
server.serve_forever()
