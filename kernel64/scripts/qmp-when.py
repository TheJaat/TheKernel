#!/usr/bin/env python3
"""qmp-when.py - once LOG has a line matching PATTERN, send COMMAND (a
QMP command with no arguments, such as system_powerdown) to the QEMU
whose QMP socket is SOCKET (platform-dev-1: QEMU virt's power button,
pin 3 of its PL061, pressed once the driver waits on its pins).

    usage: qmp-when.py LOG PATTERN SOCKET COMMAND [SECONDS]

Gives up quietly after SECONDS (default 60): the test that started it
then fails on the line the press should have brought.
"""

import json
import re
import socket
import sys
import time


def main():
    if len(sys.argv) not in (5, 6):
        print(__doc__.strip().splitlines()[-4], file=sys.stderr)
        return 2
    log, pattern, path, command = sys.argv[1:5]
    limit = time.monotonic() + (float(sys.argv[5]) if len(sys.argv) == 6 else 60.0)
    wanted = re.compile(pattern.encode())
    while time.monotonic() < limit:
        try:
            with open(log, "rb") as f:
                if any(wanted.search(line) for line in f):
                    break
        except FileNotFoundError:
            pass
        time.sleep(0.2)
    else:
        return 1
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
        s.settimeout(10)
        s.connect(path)
        reader = s.makefile("rb")
        reader.readline()  # the greeting
        for request in ({"execute": "qmp_capabilities"}, {"execute": command}):
            s.sendall(json.dumps(request).encode() + b"\n")
            while True:
                answer = json.loads(reader.readline())
                if "return" in answer or "error" in answer:
                    break
            if "error" in answer:
                print(f"qmp-when: {command}: {answer['error']}", file=sys.stderr)
                return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
