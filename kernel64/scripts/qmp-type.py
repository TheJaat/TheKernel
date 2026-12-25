#!/usr/bin/env python3
"""qmp-type.py LOG SOCKET SCREEN TOKEN... - types on a machine's virtio
keyboard and moves its pointers, through QEMU's QMP socket.

For the AArch64 screen test. The machine's keyboard is a virtio input
device, so keys go in as QEMU's own key events (the monitor's
`sendkey`, run through QMP) - the same names the PC's boot test types:
"shift-h i spc ret". The other tokens:

  ~    wait until the shell has run the line just entered - ten
       seconds at most; "~~" up to ninety
  !COMMAND,ARG,...
       a monitor command, its commas standing for spaces
  @use,NAME
       make the pointing device whose name (in the monitor's
       `info mice`) has NAME in it the one buttons go to
  @rel,DX,DY
       move the relative pointer (the mouse)
  @abs,X,Y
       put the absolute pointer (the tablet) at X, Y - from 0 to 32767
       across the screen, as QEMU counts
  @btn,BUTTON
       press and let go BUTTON (left, right or middle)
  @press,BUTTON and @release,BUTTON
       only press it, or only let it go - a drag is a press, moves,
       and a release
  @at,X,Y
       put the tablet's pointer on pixel (X, Y) of a 1024x768 screen:
       the position in 0..32767 that the display turns into that pixel
  @touch,SLOT,ID,X,Y[/SLOT,ID,X,Y...]
       fingers down on pixels (X, Y) of the 1024x768 screen, each in
       its slot with its tracking id - all in one frame (touch-2: the
       multitouch device's `mtt` events, Linux's protocol B)
  @move,SLOT,ID,X,Y[/...]
       fingers already down, moved to (X, Y) - in one frame
  @lift,SLOT,ID[/SLOT,ID...]
       fingers lifted, in one frame
  @wait,MS
       wait MS milliseconds (a finger held down)
  see:TEXT
       wait (ten seconds at most) until TEXT is in the log, its commas
       standing for spaces
  see~~:TEXT
       the same, up to ninety seconds: for something that takes a while
  next:TEXT
       wait (ten seconds at most) until TEXT is in the log *after* the
       last key, button or pointer move was sent. `see:` is satisfied by
       TEXT anywhere in the log, so for text that an earlier step also
       printed ("[counter] has the focus", "focus: window 1") it does not
       wait at all, and the next keys raced the change they were meant to
       follow (focus-check-1)

Why QMP and not the monitor alone: the monitor's `mouse_move` moves
only relative pointers, so a tablet cannot be moved with it; QMP's
`input-send-event` sends absolute events too.

That command cannot be told which device to send to: its `device`
names a display the device is bound to, and these are bound to none
(QEMU 8.2 refuses that, or - with the default consoles - aborts). So
QEMU picks the device by the event: a relative move only the mouse
takes, an absolute one only the tablet. A button either takes - and
it goes to the device `mouse_set` made current, hence "@use". It
matters: a tablet's button report says where the tablet is, and the
pointer goes there.

At the end, the screen is saved to SCREEN (a binary PPM). Then it waits
until the shell has run every line typed.
"""
import json
import os
import re
import socket
import sys
import time

import typed_line

RAN = b"[shell] ran"


def count(log, what):
    try:
        return open(log, "rb").read().count(what)
    except OSError:
        return 0


def size(log):
    try:
        return os.path.getsize(log)
    except OSError:
        return 0


def count_after(log, what, offset):
    try:
        with open(log, "rb") as f:
            f.seek(offset)
            return f.read().count(what)
    except OSError:
        return 0


def wait_until(condition, seconds):
    deadline = time.time() + seconds
    while time.time() < deadline:
        if condition():
            return True
        time.sleep(0.1)
    return False


class Qmp:
    """One QMP connection: QEMU greets, is told to start taking
    commands, then answers each command with a line of JSON (events it
    sends unasked, in between, are skipped)."""

    def __init__(self, path):
        self.socket = socket.socket(socket.AF_UNIX)
        self.socket.connect(path)
        self.lines = self.socket.makefile("rb")
        json.loads(self.lines.readline())          # the greeting
        self.run("qmp_capabilities")

    def run(self, command, **arguments):
        message = {"execute": command}
        if arguments:
            message["arguments"] = arguments
        self.socket.sendall(json.dumps(message).encode() + b"\n")
        while True:
            answer = json.loads(self.lines.readline())
            if "return" in answer:
                return answer["return"]
            if "error" in answer:
                sys.exit(f"qmp-type: {command}: {answer['error'].get('desc')}")

    def monitor(self, line):
        said = self.run("human-monitor-command", **{"command-line": line})
        if said.strip():
            sys.exit(f"qmp-type: the monitor said, to '{line}': {said.strip()}")

    def events(self, events):
        self.run("input-send-event", events=events)

    def press(self, name):
        """Types one key, by the monitor's name ("shift-h"): its downs
        and ups in one event batch, queued together. `sendkey` sent the
        up from a timer 100 ms after the down, and a busy host ran it
        more than the repeat delay late: a key typed came out repeated
        (K?-repeat-under-load, journal entry 250)."""
        keys = name.split("-")
        event = lambda key, down: {"type": "key", "data": {"down": down, "key": {"type": "qcode", "data": key}}}
        self.events([event(key, True) for key in keys] + [event(key, False) for key in reversed(keys)])

    def use(self, name):
        # "* Mouse #2: QEMU Virtio Tablet (absolute)", one line a device.
        listing = self.run("human-monitor-command", **{"command-line": "info mice"})
        found = re.findall(r"Mouse #(\d+): (.*)", listing)
        index = [number for number, what in found if name in what]
        if len(index) != 1:
            sys.exit(f"qmp-type: no one pointing device named '{name}' in: {found}")
        self.monitor(f"mouse_set {index[0]}")


def pointer(qmp, token):
    what, *values = token[1:].split(",")
    if what == "use" and len(values) == 1:
        qmp.use(values[0])
    elif what in ("rel", "abs") and len(values) == 2:
        x, y = int(values[0]), int(values[1])
        qmp.events([
            {"type": what, "data": {"axis": "x", "value": x}},
            {"type": what, "data": {"axis": "y", "value": y}},
        ])
    elif what == "btn" and len(values) == 1:
        for down in (True, False):
            qmp.events([{"type": "btn", "data": {"down": down, "button": values[0]}}])
            time.sleep(0.1)
    elif what in ("press", "release") and len(values) == 1:
        qmp.events([{"type": "btn", "data": {"down": what == "press", "button": values[0]}}])
    elif what == "at" and len(values) == 2:
        x, y = absolute(int(values[0]), SCREEN[0]), absolute(int(values[1]), SCREEN[1])
        qmp.events([
            {"type": "abs", "data": {"axis": "x", "value": x}},
            {"type": "abs", "data": {"axis": "y", "value": y}},
        ])
    elif what in ("touch", "move", "lift"):
        # One input-send-event: QEMU ends it with one SYN_REPORT, so the
        # fingers in it are one frame. A finger's begin or update gives
        # its slot and tracking id; its "data" events, its place (QEMU
        # wants an axis and a value in every event, used or not).
        kind = {"touch": "begin", "move": "update", "lift": "end"}[what]
        events = []
        for finger in ",".join(values).split("/"):
            numbers = [int(n) for n in finger.split(",")]
            if len(numbers) != (2 if what == "lift" else 4):
                sys.exit(f"qmp-type: '{token}' is not a touch token")
            slot = numbers[0]
            # A lift is tracking id -1, as Linux's protocol B has it: QEMU
            # hands the number on as it is, whatever the event's type (its
            # own screens send -1 too). With the finger's own id it stayed
            # down for ever, and the tap became a long press (night-b19).
            ident = -1 if what == "lift" else numbers[1]
            mtt = lambda kind, axis, value: {"type": "mtt", "data": {"type": kind, "slot": slot, "tracking-id": ident, "axis": axis, "value": value}}
            events.append(mtt(kind, "x", 0))
            if what != "lift":
                events.append(mtt("data", "x", absolute(numbers[2], SCREEN[0])))
                events.append(mtt("data", "y", absolute(numbers[3], SCREEN[1])))
        qmp.events(events)
    elif what == "wait" and len(values) == 1:
        time.sleep(int(values[0]) / 1000)
    else:
        sys.exit(f"qmp-type: '{token}' is not a pointer token")


# The screen the "@at" positions are on.
SCREEN = (1024, 768)
ABSOLUTE_MAX = 32767


def absolute(pixel, size):
    """The smallest tablet position the display maps to `pixel`: it
    computes position * (size - 1) // ABSOLUTE_MAX."""
    position = -(-pixel * ABSOLUTE_MAX // (size - 1))
    assert position * (size - 1) // ABSOLUTE_MAX == pixel, (pixel, size)
    return position


def main():
    log, path, screen, tokens = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4:]
    qmp = Qmp(path)
    # Counted at the last Enter, not when a wait begins: the line may have
    # run already, and "every line so far" is never reached once a line has
    # gone to a program that reads it (journal entry 109).
    ran_before = 0
    # For each Enter, what the shell logs once it has run that line.
    expected = list(typed_line.lines(tokens))
    entered = 0
    last = None
    last_before = 0

    def has_run(seconds):
        # The line just entered has run: its own "[shell] ran" line if its
        # text is known, else one "ran" more than at its Enter.
        if last is not None:
            return wait_until(lambda: count(log, last) > last_before, seconds)
        return wait_until(lambda: count(log, RAN) > ran_before, seconds)

    # Where the log ended when the last key (or pointer event) was sent:
    # `next:` looks only after it.
    mark = size(log)
    for token in tokens:
        if token in ("~", "~~"):
            has_run(90 if token == "~~" else 10)
        elif token.startswith("next:"):
            want = token[5:].replace(",", " ").encode()
            if not wait_until(lambda: count_after(log, want, mark) > 0, 10):
                print(f"qmp-type: never saw {want.decode()!r} after the last key", file=sys.stderr)
                # Said, but before that key or pointer event was sent: the
                # wait came too late, not the program (gui64-stall-1).
                if count(log, want) > count_after(log, want, mark):
                    print(f"qmp-type: {want.decode()!r} was in the log before the last key (at byte {mark}): the step waits after the wrong key", file=sys.stderr)
        elif token.startswith(("see:", "see~~:")):
            long = token.startswith("see~~:")
            want = token[6 if long else 4:].replace(",", " ").encode()
            if not wait_until(lambda: count(log, want) > 0, 90 if long else 10):
                print(f"qmp-type: never saw {want.decode()!r}", file=sys.stderr)
        elif token.startswith("!"):
            qmp.monitor(token[1:].replace(",", " "))
            time.sleep(0.2)
            # A key held on purpose: its up waits in QEMU's queue behind
            # the hold, and `press` does not queue - wait the hold out.
            parts = token[1:].split(",")
            if parts[0] == "sendkey" and len(parts) == 3:
                time.sleep(int(parts[2]) / 1000)
        elif token.startswith("@"):
            mark = size(log)
            pointer(qmp, token)
            # The device's interrupt, the driver, the display: give the
            # arrow time to be drawn where the event put it.
            time.sleep(0.2)
        else:
            if token == "ret":
                ran_before = count(log, RAN)
                last = expected[entered]
                entered += 1
                last_before = count(log, last) if last is not None else 0
            mark = size(log)
            qmp.press(token)
            time.sleep(0.05)
    if not has_run(10):
        print("qmp-type: the last line typed did not run", file=sys.stderr)
    time.sleep(0.3)
    qmp.monitor(f"screendump {screen}")
    time.sleep(0.3)


if __name__ == "__main__":
    main()
