#!/usr/bin/env python3
"""speech-wav.py WAV: whether a recording holds a voice, and whose.

The screen reader's voice (K127) is a formant synthesizer's: a glottal
pulse at about 115 Hz, falling over each phrase. A tone is not that,
nor noise, nor silence. So the recording (its first channel) is cut
into frames of 40 ms; a frame louder than a fiftieth of full volume is
"sounding", and its pitch is found by autocorrelation - the lag, from
70 to 300 Hz, at which the frame best matches itself, if it matches
well (voiced). Printed:

    RATE Hz, CHANNELS channel(s), MS ms
    utterance at MS ms: MS ms                (one line each)
    voiced: MS ms, median pitch HZ Hz

An utterance is a run of sounding frames, gaps under 300 ms inside it
allowed (a pause between phrases). Used by speech-test.sh on what
QEMU's `wav` audiodev recorded; it decides.
"""
import struct
import sys
import wave

with wave.open(sys.argv[1], "rb") as w:
    channels, width, rate, frames = w.getnchannels(), w.getsampwidth(), w.getframerate(), w.getnframes()
    data = w.readframes(frames)
if width != 2:
    sys.exit(f"speech-wav: {width}-byte samples, not 2")
samples = struct.unpack(f"<{len(data) // 2}h", data)[::channels]
print(f"{rate} Hz, {channels} channel(s), {1000 * len(samples) // rate} ms")

# Down to about 11 kHz, each new sample the mean of those it replaces:
# a voice's pitch and first formants are well under 5 kHz, and the
# autocorrelation is then a sixteenth of the work.
step = max(1, rate // 11025)
low = [sum(samples[n:n + step]) / step for n in range(0, len(samples) - step + 1, step)]
low_rate = rate / step

frame = int(low_rate * 0.04)
loud = 32768 / 50
shortest, longest = int(low_rate / 300), int(low_rate / 70)
sounding = []  # per frame: (sounding, pitch or None)
for start in range(0, len(low) - frame - longest, frame):
    piece = low[start:start + frame + longest]
    head = piece[:frame]
    energy = sum(x * x for x in head) / frame
    if energy ** 0.5 < loud:
        sounding.append((False, None))
        continue
    mean = sum(head) / frame
    centred = [x - mean for x in piece]
    zero = sum(x * x for x in centred[:frame]) or 1.0
    best, best_lag = 0.0, None
    for lag in range(shortest, longest + 1):
        c = sum(centred[n] * centred[n + lag] for n in range(frame))
        if c > best:
            best, best_lag = c, lag
    # Voiced: the frame matches itself a period later, well.
    voiced = best_lag is not None and best / zero > 0.5
    sounding.append((True, low_rate / best_lag if voiced else None))

frame_ms = 1000 * frame / low_rate
utterances = []
start = last = None
for n, (on, _) in enumerate(sounding):
    if on:
        if start is None or (n - last) * frame_ms > 300:
            if start is not None:
                utterances.append((start, last))
            start = n
        last = n
if start is not None:
    utterances.append((start, last))
for a, b in utterances:
    print(f"utterance at {round(a * frame_ms)} ms: {round((b - a + 1) * frame_ms)} ms")
pitches = sorted(p for _, p in sounding if p is not None)
median = pitches[len(pitches) // 2] if pitches else 0
print(f"voiced: {round(len(pitches) * frame_ms)} ms, median pitch {round(median)} Hz")
