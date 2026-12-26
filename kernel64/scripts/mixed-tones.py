#!/usr/bin/env python3
"""mixed-tones.py WAV A B [UNDERRUNS]: whether the recording's longest tone has
frequency A all through it and frequency B in a part of it (K47's audio
service: two programs' sound mixed).

The longest tone is found as wav-tones.py finds tones. It is cut in
windows of 50 ms; in each, the Goertzel power at A and at B (the
strength of one frequency, as one bin of a Fourier transform) - square
waves at 440 and 1000 Hz have no harmonics on each other. Each power
is taken as a share of the window's energy (a sine alone gives 1, a
square wave's fundamental 0.81): a frequency is in a window if its
share is at least 0.15. Passes if A is in every window, and B in 200 to
400 ms of them (one beep of 300 ms, whose
start and end fall inside windows). Prints what it found.

UNDERRUNS: how many the driver said for this sound (0 unless given). Each
is a silence inside it, of up to 100 ms here (wav-tones.py's `breaks`), which
does not end the tone, and may leave up to three windows without A - and
B's beep short of as many.

A shorter silence inside the tone - over 3 ms, not over 10, what
wav-tones.py counts as "ms silent" but not as a break - is let be too:
one window without A for each (audio-k239-k242-1, bug 10). The driver
sees none: QEMU's WAV output keeps the host's time, and a QEMU whose
threads did not run for a few milliseconds writes silence there with
every byte of the card's ring still played after it (usb-mic-1's
audio64-test, ~15 boots on the host: the mixed tone 3010 ms with "10 ms
silent", 0 underruns, 440 Hz in 59 of 60 windows - the 10 ms of
silence moved the 440 Hz wave 4.4 periods on, and in its 50 ms window
the two parts' Goertzel sums all but cancelled). A silence over 10 ms
is a break, as before: let be only for an underrun said.
"""
import math
import struct
import sys
import wave

path, a, b = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
underruns = int(sys.argv[4]) if len(sys.argv) > 4 else 0
with wave.open(path, "rb") as w:
    channels, rate, frames = w.getnchannels(), w.getframerate(), w.getnframes()
    data = w.readframes(frames)
samples = struct.unpack(f"<{len(data) // 2}h", data)[::channels]
loud, gap = 32768 // 20, rate // 10 if underruns else rate // 100
tones, start, last = [], None, None
for n, s in enumerate(samples):
    if abs(s) > loud:
        if start is None or n - last > gap:
            if start is not None:
                tones.append((start, last))
            start = n
        last = n
if start is not None:
    tones.append((start, last))
tones = [t for t in tones if t[1] - t[0] >= rate // 50]
if not tones:
    sys.exit("mixed-tones: no tone")
# The longest: the mixed one (3 s). It was the last until K237's test
# played a quieter tone after it.
first, end = max(tones, key=lambda t: t[1] - t[0])


def power(piece, frequency):
    k = 2 * math.cos(2 * math.pi * frequency / rate)
    s1 = s2 = 0.0
    for x in piece:
        s1, s2 = x + k * s1 - s2, s1
    return s1 * s1 + s2 * s2 - k * s1 * s2


# The short silences inside it (see above): runs of quiet samples longer
# than 3 ms and not longer than 10 - a square wave's own steps through
# zero are a sample or two.
short, quiet_from = 0, None
for n in range(first, end + 1):
    if abs(samples[n]) <= loud:
        if quiet_from is None:
            quiet_from = n
    elif quiet_from is not None:
        if rate * 3 // 1000 < n - quiet_from <= rate // 100:
            short += 1
        quiet_from = None

window = rate // 20
with_a = with_b = count = 0
for at in range(first, end - window, window):
    piece = samples[at:at + window]
    energy = sum(x * x for x in piece) * len(piece) / 2 or 1
    count += 1
    with_a += power(piece, a) / energy >= 0.15
    with_b += power(piece, b) / energy >= 0.15
ms_b = with_b * 50
print(f"mixed: longest tone at {1000 * first // rate} ms, {1000 * (end - first) // rate} ms long; "
      f"{a} Hz in {with_a} of {count} windows; {b} Hz in {with_b} windows ({ms_b} ms)"
      + (f"; {short} short silence(s) inside it" if short else ""))
sys.exit(0 if with_a >= count - 3 * underruns - short and with_a * 2 > count and 200 - 50 * min(underruns, 2) <= ms_b <= 400 else 1)
