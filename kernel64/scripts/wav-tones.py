#!/usr/bin/env python3
"""wav-tones.py WAV [apart] [breaks]: the tones in a recording, one line each.

A tone is a run of samples louder than a twentieth of full volume (in
the first channel), gaps of under 10 ms inside it allowed. For each:
its start and length in milliseconds, its frequency - from how often
the wave goes from loud on one side of zero to loud on the other, so a
square wave and a sine give the same - and its peak, the loudest sample
(K237's volume is checked by it). Used by audio-test.sh on what QEMU's
`wav` audiodev recorded.

With `apart`, a run is also cut where its pitch changes. QEMU records
while a stream runs, so the silence between two sounds played one after
the other may be shorter than 10 ms, or not there: 440 Hz for 500 ms and
1000 Hz for 300 ms were "787 ms, 645 Hz" (aarch64-sound-test, night-b19).
Not for sounds mixed on purpose: those have no one pitch.

With `breaks`, silences of up to 100 ms inside a tone do not end it, and
each line says how many of over 10 ms it has and how long all of over
3 ms are together ("2 break(s), 32 ms silent"); the pitch is then that
of the rest. A driver
that ran out of sound for a moment - an underrun - leaves such a silence
by design and says so in its log: audio-test.sh holds the two together.
Not for sounds less than 100 ms apart.
"""
import struct
import sys
import wave

apart_too = "apart" in sys.argv[2:]
breaks_too = "breaks" in sys.argv[2:]

with wave.open(sys.argv[1], "rb") as w:
    channels, width, rate, frames = w.getnchannels(), w.getsampwidth(), w.getframerate(), w.getnframes()
    data = w.readframes(frames)
if width != 2:
    sys.exit(f"wav-tones: {width}-byte samples, not 2")
samples = struct.unpack(f"<{len(data) // 2}h", data)[::channels]
loud = 32768 // 20
gap = rate // 100
ends = rate // 10 if breaks_too else gap
tones = []
silences = []  # (where, how long): those of over 3 ms, in samples
start = last = None
for n, s in enumerate(samples):
    if abs(s) > loud:
        if start is not None and rate * 3 // 1000 < n - last <= ends:
            silences.append((last, n - last))
        if start is None or n - last > ends:
            if start is not None:
                tones.append((start, last))
            start = n
        last = n
if start is not None:
    tones.append((start, last))


def apart(a, b):
    """The run from a to b, cut where its pitch changes: the pieces.

    The pitch at a crossing is the median length of the nine half waves
    from it; a new piece begins where that leaves the piece's own by more
    than a fifth, and stays so for nine more.
    """
    at, side = [], None
    for n in range(a, b + 1):
        if abs(samples[n]) > loud:
            if side is not None and (samples[n] < 0) != side:
                at.append(n)
            side = samples[n] < 0
    half = [y - x for x, y in zip(at, at[1:])]
    pitch = [sorted(half[i:i + 9])[4] for i in range(len(half) - 8)]
    cuts, n, own = [a], 0, pitch[0] if pitch else 0
    while n < len(pitch):
        here = pitch[n:n + 9]
        if len(here) == 9 and all(abs(p - own) * 5 > own for p in here):
            # The nine half waves from n are mostly the new pitch's: the
            # change is at the first of them that is.
            own = here[-1]
            while n < len(half) - 1 and abs(half[n] - own) * 5 > own:
                n += 1
            cuts.append(at[n])
        n += 1
    return list(zip(cuts, [c - 1 for c in cuts[1:]] + [b]))


if apart_too:
    tones = [piece for a, b in tones for piece in apart(a, b)]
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
    inside = [long for at, long in silences if a <= at <= b]
    sounding = seconds - (sum(inside) / rate if breaks_too else 0)
    peak = max(abs(x) for x in piece)
    print(f"tone at {1000 * a // rate} ms: {round(1000 * seconds)} ms, {round(changes / 2 / sounding)} Hz, peak {peak}" + (f", {sum(long > gap for long in inside)} break(s), {round(1000 * sum(inside) / rate)} ms silent" if breaks_too else ""))
