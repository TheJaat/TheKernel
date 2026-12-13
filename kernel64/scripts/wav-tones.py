#!/usr/bin/env python3
"""wav-tones.py WAV: the tones in a recording, one line each.

A tone is a run of samples louder than a twentieth of full volume (in
the first channel), gaps of under 10 ms inside it allowed. For each:
its start and length in milliseconds, its frequency - from how often
the wave goes from loud on one side of zero to loud on the other, so a
square wave and a sine give the same - and its peak, the loudest sample
(K237's volume is checked by it). Used by audio-test.sh on what QEMU's
`wav` audiodev recorded.
"""
import struct
import sys
import wave

with wave.open(sys.argv[1], "rb") as w:
    channels, width, rate, frames = w.getnchannels(), w.getsampwidth(), w.getframerate(), w.getnframes()
    data = w.readframes(frames)
if width != 2:
    sys.exit(f"wav-tones: {width}-byte samples, not 2")
samples = struct.unpack(f"<{len(data) // 2}h", data)[::channels]
loud = 32768 // 20
gap = rate // 100
tones = []
start = last = None
for n, s in enumerate(samples):
    if abs(s) > loud:
        if start is None or n - last > gap:
            if start is not None:
                tones.append((start, last))
            start = n
        last = n
if start is not None:
    tones.append((start, last))
print(f"{rate} Hz, {channels} channel(s), {frames} frames")
for a, b in tones:
    if b - a < rate // 50:
        continue  # a click, not a tone
    piece = samples[a:b + 1]
    # Counted between loud samples, not next to each other: a sine's
    # steps at zero are small (752 of 32768 at 440 Hz), and asking for a
    # loud step there found 0 Hz in a film's sound (video64-test,
    # night-b8). Noise about zero is never loud, and still not counted.
    sides = [x < 0 for x in piece if abs(x) > loud]
    changes = sum(1 for x, y in zip(sides, sides[1:]) if x != y)
    seconds = (b - a + 1) / rate
    peak = max(abs(x) for x in piece)
    print(f"tone at {1000 * a // rate} ms: {round(1000 * seconds)} ms, {round(changes / 2 / seconds)} Hz, peak {peak}")
