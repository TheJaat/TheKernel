#!/usr/bin/env python3
"""netdebug-early.py - the boot's first lines over the network (TheTaaJ K225,
k225-netdebug-1), checked: what the kernel said before its debugging card was
up reached the host, marked late, in order, once, before the live lines.

    usage: netdebug-early.py SERIAL HOST

SERIAL is the boot's serial log, HOST what tools/netdebug.py received (both
with carriage returns taken out). The card's own line, "[netdebug] ... kept by
the kernel", is the first line said once the card is the log's: every line
before it, from the kernel's first ("Hello from TheTaaJ!"), was kept in the
kernel's early ring and sent when the host first answered, each begun with
"[late] ".

Checked:
  1. the host's first line of the boot is "[late] Hello from TheTaaJ!";
  2. every kernel line ("[tag] ...") the serial port has before the card's line
     is among the host's late lines, in the same order;
  3. no late line came more often than the serial port has it (nothing sent
     twice), and none says the ring lost bytes ("lost here");
  4. every late line came before the card's own line, which is not late.
Prints the number of late lines; exits 1 with the reason if a check fails.
"""

import re
import sys
from collections import Counter

MARK = "[late] "
CARD = re.compile(r"^\[netdebug\] .* kept by the kernel")
KERNEL = re.compile(r"^\[[a-z0-9-]+\] ")
# The console self-test's polled line goes to the serial port alone, and may
# land inside another line there (netdebug-2's bug 1): not compared.
POLLED = "written polled as a panic writes"


def fail(why):
    print(f"FAIL: {why}")
    sys.exit(1)


def main():
    serial_path, host_path = sys.argv[1:3]
    with open(serial_path, encoding="utf-8", errors="replace") as f:
        serial = f.read().split("\n")
    with open(host_path, encoding="utf-8", errors="replace") as f:
        host = f.read().split("\n")

    first = next((n for n, line in enumerate(serial) if line == "Hello from TheTaaJ!"), None)
    card = next((n for n, line in enumerate(serial) if CARD.search(line)), None)
    if first is None or card is None or card < first:
        fail("the serial log has no 'Hello from TheTaaJ!' before the card's line")
    before = serial[first:card]

    late_at = [n for n, line in enumerate(host) if line.startswith(MARK)]
    if not late_at:
        fail(f"the host received no late line ({len(host)} lines in all)")
    late = [host[n][len(MARK):] for n in late_at]
    # 1. The host's first line the kernel's first (an empty line before it
    #    is the kernel's too).
    opening = next((line for line in host if line not in ("", MARK, MARK.rstrip())), None)
    if opening != MARK + "Hello from TheTaaJ!":
        fail(f"the host's first line is {opening!r}, not the kernel's first, marked late")

    # 2. Every kernel line before the card's, in order.
    wanted = [line for line in before if KERNEL.match(line) and POLLED not in line]
    at = 0
    for line in wanted:
        try:
            at = late.index(line, at) + 1
        except ValueError:
            missing = [w for w in wanted if w not in late]
            fail(f"{len(missing)} of {len(wanted)} kernel lines said before the card did not reach the host as late lines (or out of order), the first: {line!r}")

    # 3. Nothing twice, nothing lost.
    seen = Counter(before)
    for line, count in Counter(late).items():
        if line and count > max(1, seen[line]):
            fail(f"the late line {line!r} came {count} times, the serial port has it {seen[line]} times")
    if any("lost here" in line for line in late):
        fail("the kernel's early ring lost lines (its room is too small for this boot)")

    # 4. All before the card's line, which came live.
    card_at = next((n for n, line in enumerate(host) if CARD.search(line)), None)
    if card_at is None:
        fail("the card's own line did not reach the host live (without the mark)")
    if late_at[-1] > card_at:
        fail("a late line came after the card's own line")

    print(f"{len(late)} late lines, {len(wanted)} kernel lines of the boot's start compared")


if __name__ == "__main__":
    main()
