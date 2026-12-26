#!/usr/bin/env python3
"""git-http-host.py - a Git server over HTTP on this host, for
githttp64-test's machine to clone from and push to (K260).

    usage: git-http-host.py ROOT PORTFILE LOG [CERT KEY]

Serves the bare repositories under ROOT with the host's own
`git http-backend` (smart HTTP, protocol versions 0 and 2, pushes
allowed: each repository has http.receivepack set), run as a CGI
program for each request. Listens on 127.0.0.1 (QEMU's user network
gives it to the machine as 10.0.2.2), writes its port to PORTFILE, and
each request as a line "METHOD PATH?QUERY STATUS [Git-Protocol] host=NAME" to
LOG. With CERT (the chain, leaf first) and KEY it speaks HTTPS (TLS
1.3). Connections are kept, as http-backend's answers allow. It runs
until it is killed.

With GIT_HTTP_LOGIN=USER:PASSWORD in its environment (git-login-1),
the same repositories are under /private/ too, for that login alone
(HTTP Basic): a request without it, or with another, is answered 401
and logged "... 401 login" or "... 401 wrong login".
"""

import base64
import os
import ssl
import subprocess
import sys
import threading
import urllib.parse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

ROOT, PORTFILE, LOG = sys.argv[1:4]
CERT, KEY = (sys.argv[4], sys.argv[5]) if len(sys.argv) > 5 else (None, None)
LOGIN = os.environ.get("GIT_HTTP_LOGIN")
lock = threading.Lock()


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def refuse(self, why):
        with lock, open(LOG, "a") as log:
            log.write(f"{self.command} {self.path} 401 {why}\n")
        body = b"Log in, please.\n"
        self.send_response(401)
        self.send_header("WWW-Authenticate", 'Basic realm="git-http-host"')
        self.send_header("Content-Type", "text/plain")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def backend(self):
        url = urllib.parse.urlsplit(self.path)
        path = url.path
        if LOGIN and path.startswith("/private/"):
            length = int(self.headers.get("Content-Length") or 0)
            given = self.headers.get("Authorization", "")
            if not given:
                self.rfile.read(length)
                return self.refuse("login")
            if given != "Basic " + base64.b64encode(LOGIN.encode()).decode():
                self.rfile.read(length)
                return self.refuse("wrong login")
            path = path[len("/private"):]
        length = int(self.headers.get("Content-Length") or 0)
        body = self.rfile.read(length) if length else b""
        env = {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "GIT_PROJECT_ROOT": ROOT,
            "GIT_HTTP_EXPORT_ALL": "1",
            "REQUEST_METHOD": self.command,
            "PATH_INFO": urllib.parse.unquote(path),
            "QUERY_STRING": url.query,
            "CONTENT_TYPE": self.headers.get("Content-Type", ""),
            "CONTENT_LENGTH": str(len(body)),
            "REMOTE_ADDR": self.client_address[0],
            "SERVER_PROTOCOL": "HTTP/1.1",
            "GATEWAY_INTERFACE": "CGI/1.1",
        }
        protocol = self.headers.get("Git-Protocol")
        if protocol:
            env["GIT_PROTOCOL"] = protocol
        done = subprocess.run(["git", "http-backend"], input=body, env=env, capture_output=True)
        head, _, out = done.stdout.partition(b"\r\n\r\n")
        if not _:
            head, _, out = done.stdout.partition(b"\n\n")
        status = 200
        headers = []
        for line in head.decode("latin-1").splitlines():
            name, _, value = line.partition(":")
            value = value.strip()
            if name.lower() == "status":
                status = int(value.split()[0])
            elif name:
                headers.append((name, value))
        with lock, open(LOG, "a") as log:
            log.write(f"{self.command} {self.path} {status}{' ' + protocol if protocol else ''} host={self.headers.get('Host', '-').rsplit(':', 1)[0]}\n")
        self.send_response(status)
        for name, value in headers:
            self.send_header(name, value)
        self.send_header("Content-Length", str(len(out)))
        self.end_headers()
        self.wfile.write(out)

    do_GET = backend
    do_POST = backend


server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
server.daemon_threads = True
if CERT:
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.minimum_version = ssl.TLSVersion.TLSv1_3
    context.load_cert_chain(CERT, KEY)
    server.socket = context.wrap_socket(server.socket, server_side=True)
with open(PORTFILE, "w") as f:
    f.write(f"{server.server_address[1]}\n")
server.serve_forever()
