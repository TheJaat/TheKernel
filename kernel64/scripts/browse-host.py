#!/usr/bin/env python3
"""browse-host.py - the web server on this host that browse64-test's
machine fetches from (browse-3).

    usage: browse-host.py PORTFILE LOG PICTURE

Listens on 127.0.0.1 (QEMU's user network gives it to the machine as
10.0.2.2), writes its port to PORTFILE, and each request it is asked,
as a line "GET TARGET", to LOG. PICTURE is a PNG served as /pic/tile.png.
It runs until it is killed.

    /            a page: a sheet (/s.css), a picture, a form, four links
    /find?q=...  the form's answer: what was asked for, in the title
    /moved       302 to /next/
    /next/       a page sent in chunks (Transfer-Encoding: chunked)
    /big         two megabytes and a byte: more than a page may be
    /slow        nothing for fifteen seconds: longer than browse waits
    /loop        302 to itself: more redirects than browse follows
"""

import html
import sys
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
        self.send_header("Connection", "close")
        for name, value in extra:
            self.send_header(name, value)
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        with lock, open(LOG, "a") as log:
            log.write(f"GET {self.path}\n")
        url = urllib.parse.urlsplit(self.path)
        self.close_connection = True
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
            elif url.path == "/moved":
                self.send(302, b"", extra=[("Location", "/next/")])
            elif url.path == "/next/":
                self.send_response(200)
                self.send_header("Content-Type", "text/html")
                self.send_header("Transfer-Encoding", "chunked")
                self.send_header("Connection", "close")
                self.end_headers()
                for piece in [b"<!doctype html><title>Next - TheTaaJ</title>", b"<p>Sent in pieces. ", b'<a href="../">Back to the front</a>.']:
                    self.wfile.write(b"%x\r\n%s\r\n" % (len(piece), piece))
                self.wfile.write(b"0\r\n\r\n")
            elif url.path == "/big":
                self.send(200, b"x" * ((2 << 20) + 1), "text/plain")
            elif url.path == "/slow":
                time.sleep(15)
                self.send(200, b"late")
            elif url.path == "/loop":
                self.send(302, b"", extra=[("Location", "/loop")])
            else:
                self.send(404, b"<!doctype html><title>Not here</title>")
        except (BrokenPipeError, ConnectionResetError):
            # The reader stopped reading: /big, refused as it came.
            pass


server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
server.daemon_threads = True
with open(PORTFILE, "w") as f:
    f.write(f"{server.server_address[1]}\n")
server.serve_forever()
