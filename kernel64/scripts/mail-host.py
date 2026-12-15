#!/usr/bin/env python3
"""mail-host.py - the mail servers mail64-test's machine talks to (TheTaaJ
K236): SMTP for submission and IMAP, both TLS from the first byte (ports
chosen here, written to files), with the tls crate's test chain for
taaj.test. One user, eve (password "secret"), one INBOX - holding two
messages to begin with; a message sent to eve@taaj.test by SMTP is put
in it, so the machine reads back what it sent.

Each message received is also read here with Python's own email parser
and checked against the text the test expects (CHECK lines in the log).

  usage: mail-host.py SMTP_PORT_FILE IMAP_PORT_FILE LOG CHAIN KEY EXPECTED_TEXT

The log, a line each: "SMTP <what>", "IMAP <command as sent>", "CHECK ...".
"""

import base64
import email
import email.policy
import re
import socket
import ssl
import sys
import threading

SMTP_PORT_FILE, IMAP_PORT_FILE, LOG, CHAIN, KEY, EXPECTED = sys.argv[1:7]
USER, PASSWORD = "eve", "secret"
lock = threading.Lock()


def log(line):
    with lock, open(LOG, "a", encoding="utf-8") as f:
        f.write(line + "\n")


FIRST = (
    "From: Bob <bob@taaj.test>\r\nTo: eve@taaj.test\r\n"
    "Subject: =?utf-8?B?R3LDvMOfZSBhdXMgS8O2bG4=?=\r\n"
    "Date: Tue, 15 Dec 2026 20:00:00 +0000\r\n"
    "Content-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n"
    "Hallo Eve, sch=C3=B6ne Gr=C3=BC=C3=9Fe.\r\n"
).encode()
SECOND = (
    "From: zed@taaj.test\r\nTo: eve@taaj.test\r\nSubject: Two parts\r\n"
    "Date: Tue, 15 Dec 2026 21:00:00 +0000\r\n"
    "MIME-Version: 1.0\r\nContent-Type: multipart/alternative; boundary=\"b1\"\r\n\r\n"
    "--b1\r\nContent-Type: text/html\r\n\r\n<p>the HTML one</p>\r\n"
    "--b1\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n"
    + base64.b64encode("The plain part: 日本語 ✓\r\n".encode()).decode()
    + "\r\n--b1--\r\n"
).encode()

# The INBOX: [uid, seen, bytes].
inbox = [[1, True, FIRST], [2, False, SECOND]]
next_uid = [3]


def tls_listener(port_file):
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.minimum_version = ssl.TLSVersion.TLSv1_3
    context.load_cert_chain(CHAIN, KEY)
    server = socket.socket()
    server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    server.bind(("127.0.0.1", 0))
    server.listen(4)
    with open(port_file + ".part", "w") as f:
        f.write("%d\n" % server.getsockname()[1])
    import os

    os.rename(port_file + ".part", port_file)
    return context, server


def serve(context, server, handler, name):
    while True:
        raw, _ = server.accept()
        try:
            conn = context.wrap_socket(raw, server_side=True)
        except (ssl.SSLError, OSError) as e:
            log("%s TLS failed: %s" % (name, e))
            raw.close()
            continue
        threading.Thread(target=run, args=(handler, conn, name), daemon=True).start()


def run(handler, conn, name):
    try:
        handler(conn, conn.makefile("rb"))
    except Exception as e:  # a test server: say it and go on
        log("%s ended: %r" % (name, e))
    finally:
        try:
            conn.close()
        except OSError:
            pass


def smtp(conn, lines):
    say = lambda text: conn.sendall(text.encode() + b"\r\n")
    say("220 taaj.test ESMTP mail-host.py")
    authed, sender, rcpts = False, None, []
    while True:
        line = lines.readline()
        if not line:
            return
        command = line.decode("utf-8", "replace").rstrip("\r\n")
        verb = command.split(" ")[0].upper()
        if verb == "EHLO":
            log("SMTP " + command)
            conn.sendall(b"250-taaj.test\r\n250-SIZE 1000000\r\n250 AUTH PLAIN\r\n")
        elif verb == "AUTH":
            parts = command.split(" ")
            try:
                _, user, password = base64.b64decode(parts[2]).decode().split("\0")
            except Exception:
                user = password = None
            authed = parts[1].upper() == "PLAIN" and (user, password) == (USER, PASSWORD)
            log("SMTP AUTH %s %s" % (user, "ok" if authed else "refused"))
            say("235 2.7.0 ok" if authed else "535 5.7.8 bad credentials")
        elif verb == "MAIL":
            if not authed:
                say("530 5.7.0 log in first")
                continue
            sender = command
            log("SMTP " + command)
            say("250 ok")
        elif verb == "RCPT":
            rcpts.append(re.sub(r".*<(.*)>.*", r"\1", command))
            log("SMTP " + command)
            say("250 ok")
        elif verb == "DATA":
            say("354 end with a dot")
            data = bytearray()
            while True:
                piece = lines.readline()
                if piece in (b".\r\n", b""):
                    break
                if not piece.endswith(b"\r\n"):
                    log("CHECK bad: a DATA line without CRLF")
                data += piece[1:] if piece.startswith(b"..") else piece
            log("SMTP DATA %d bytes from %s to %s" % (len(data), sender, ",".join(rcpts)))
            check(bytes(data))
            if "eve@taaj.test" in rcpts:
                inbox.append([next_uid[0], False, bytes(data)])
                next_uid[0] += 1
            say("250 2.0.0 queued")
        elif verb == "QUIT":
            log("SMTP QUIT")
            say("221 bye")
            return
        else:
            say("502 5.5.1 not here")


def check(data):
    if any(b > 127 for b in data):
        log("CHECK bad: 8-bit bytes in the message")
    if any(len(l) > 998 for l in data.split(b"\r\n")):
        log("CHECK bad: a line longer than 998")
    message = email.message_from_bytes(data, policy=email.policy.default)
    text = message.get_content().replace("\r\n", "\n")
    with open(EXPECTED, encoding="utf-8") as f:
        expected = f.read()
    if text.rstrip("\n") == expected.rstrip("\n"):
        log("CHECK ok: subject %r, from %s, to %s, %d characters of text as written" % (str(message["Subject"]), message["From"], message["To"], len(text)))
    else:
        log("CHECK bad: the text is %r, not %r" % (text, expected))
    if not message["Message-ID"] or not message["Date"]:
        log("CHECK bad: no Message-ID or Date")


def imap(conn, lines):
    say = lambda text: conn.sendall(text.encode() + b"\r\n")
    say("* OK [CAPABILITY IMAP4rev1] mail-host.py ready")
    logged = False
    while True:
        line = lines.readline()
        if not line:
            return
        command = line.decode("utf-8", "replace").rstrip("\r\n")
        tag, _, rest = command.partition(" ")
        verb = rest.split(" ")[0].upper()
        log("IMAP " + (rest if verb != "LOGIN" else "LOGIN " + rest.split(" ")[1] + " (password)"))
        if verb == "LOGIN":
            # Each an astring: quoted, or an atom.
            word = r'(?:"((?:[^"\\]|\\.)*)"|([^ "]+))'
            m = re.match(r"LOGIN " + word + " " + word + "$", rest, re.I)
            unquote = lambda q, atom: re.sub(r"\\(.)", r"\1", q) if q is not None else atom
            logged = bool(m) and (unquote(m.group(1), m.group(2)), unquote(m.group(3), m.group(4))) == (USER, PASSWORD)
            say(tag + (" OK LOGIN done" if logged else " NO [AUTHENTICATIONFAILED] wrong"))
        elif verb == "CAPABILITY":
            say("* CAPABILITY IMAP4rev1")
            say(tag + " OK CAPABILITY done")
        elif not logged:
            say(tag + " BAD log in first")
        elif verb == "SELECT":
            say("* %d EXISTS" % len(inbox))
            say("* FLAGS (\\Seen)")
            say(tag + " OK [READ-WRITE] SELECT done")
        elif rest.upper().startswith("UID FETCH "):
            spec = rest.split(" ")[2]
            wanted = [m for m in inbox if spec == "1:*" or spec == str(m[0])]
            for n, (uid, seen, data) in enumerate(inbox, 1):
                if [uid, seen, data] not in wanted:
                    continue
                if "BODY.PEEK[HEADER.FIELDS" in rest.upper():
                    head = data.split(b"\r\n\r\n", 1)[0].split(b"\r\n")
                    keep = b"".join(h + b"\r\n" for h in head if h.split(b":")[0].lower() in (b"from", b"subject", b"date")) + b"\r\n"
                    conn.sendall(("* %d FETCH (UID %d FLAGS (%s) RFC822.SIZE %d BODY[HEADER.FIELDS (FROM SUBJECT DATE)] {%d}\r\n" % (n, uid, "\\Seen" if seen else "", len(data), len(keep))).encode() + keep + b")\r\n")
                else:
                    conn.sendall(("* %d FETCH (UID %d BODY[] {%d}\r\n" % (n, uid, len(data))).encode() + data + b")\r\n")
            say(tag + " OK FETCH done")
        elif rest.upper().startswith("UID STORE "):
            uid = int(rest.split(" ")[2])
            for m in inbox:
                if m[0] == uid:
                    m[1] = True
            say(tag + " OK STORE done")
        elif verb == "LOGOUT":
            say("* BYE logging out")
            say(tag + " OK LOGOUT done")
            return
        else:
            say(tag + " BAD not here")


smtp_tls = tls_listener(SMTP_PORT_FILE)
imap_tls = tls_listener(IMAP_PORT_FILE)
threading.Thread(target=serve, args=(*smtp_tls, smtp, "SMTP"), daemon=True).start()
serve(*imap_tls, imap, "IMAP")
