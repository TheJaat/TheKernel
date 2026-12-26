#!/bin/sh
# usbaudio-test.sh - a USB speaker (K240): QEMU's `usb-audio` on an xHCI
# controller, and no HD Audio card - so the audio service's card is
# usbaudio, the speakers' class driver. QEMU writes what the speaker
# was sent to a WAV file, which is measured here as audio64-test does
# the HD Audio card's.
#
# usb finds the speaker (USB Audio Class 1: its streaming setting, 48
# kHz stereo 16-bit, a 192-byte isochronous packet every millisecond),
# sets it up and hands it to usbaudio with the sound buffer. `beep`
# then plays 440 Hz for 500 ms, `beep 1000 300` 1000 Hz for 300 ms, and
# `play tone.wav` a 22.05 kHz mono file - each through the mixer
# (48 kHz stereo, 24 bits in 32: K242), made the speaker's 16 bits by
# usbaudio (its rate already) and sent in batches of five packets.
#
# Checked: the speaker named by usb and by usbaudio; each sound played
# to its last byte (the mixer's 48 kHz stereo, 24 bits in 32 - K242:
# 192000, 115200, 95992 bytes); how far ahead of the speaker the sound
# was kept (K239's measure: none above 100 ms on average); and in QEMU's recording the
# three tones, each at its frequency (within 5%) and for its time.
#
#   usage: usbaudio-test.sh IMAGE DISK LOG
#
# DISK is a test disk with `beep` on it (make-test-disk).
set -u
IMAGE=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
fail() {
    echo "FAIL: $1 (logs: $LOG, $LOG.wav, $LOG.tones)"
    exit 1
}
keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}
[ -f "$DISK" ] || fail "no test disk at $DISK"
# The WAV file: as audio-test.sh's - 250 ms of 735 Hz, 22.05 kHz mono.
python3 -I - "$LOG.tone.wav" <<'PY' || fail "cannot make the WAV file"
import struct, sys
rate, frames = 22050, 22050 // 4
data = b"".join(struct.pack("<h", 8192 if (n // 15) % 2 == 0 else -8192) for n in range(frames))
fmt = struct.pack("<HHIIHH", 1, 1, rate, rate * 2, 2, 16)
chunks = b"fmt " + struct.pack("<I", len(fmt)) + fmt + b"data" + struct.pack("<I", len(data)) + data
open(sys.argv[1], "wb").write(b"RIFF" + struct.pack("<I", 4 + len(chunks)) + b"WAVE" + chunks)
PY
"$TFSTOOL" put "$DISK" tone.wav "$LOG.tone.wav" > /dev/null || fail "cannot put the WAV file on the disk"
rm -f "$LOG.wav" "$LOG.tones"
# Last, after the checked sounds (audio-k239-k242-1): five clicks paced
# to 5 ms, each saying how far ahead of the speaker it was sent - K239's
# delay on this card (audioextra64-test measures the HD Audio card's
# against its recording).
typed="$(keys 'beep') ret ~~ $(keys 'beep 1000 300') ret ~~ $(keys 'play tone.wav') ret ~~ $(keys 'echo == end ==') ret ~ $(keys 'soundlag click 5 5') ret see~~:soundlag:,5,click ~ $(keys 'soundlag position 2000') ret see~~:soundlag:,position: ~"
echo "Booting x86_64 with a USB speaker, its sound written to $LOG.wav (log: $LOG)..."
SOUND="-audiodev wav,id=snd0,path=$LOG.wav -device qemu-xhci,id=xhci -device usb-audio,audiodev=snd0,bus=xhci.0"
KEYS="$typed" DISK="$DISK" QEMU_ARGS="$SOUND" SMP=2 "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 60
tr -d '\r' < "$LOG" > "$LOG.text"
logged() { # logged PATTERN WHY
    grep -aEq "$1" "$LOG.text" || fail "$2"
}
grep -aq '^== end ==$' "$LOG.text" || fail "the steps did not all run"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.text" && fail "the kernel stopped"
logged '\[usb\] port [0-9.]+: a speaker \(46f4:0002, [a-z]+ speed\): 2 channel\(s\), 16-bit, 48000 Hz, packets of 192 bytes every 1000 us - to usbaudio' \
    "usb did not find the speaker and hand it over"
logged '\[usbaudio\] port [0-9.]+: speaker 46f4:0002 - 2 channel\(s\), 16-bit, 48000 Hz, 1000 us packets' "usbaudio did not take the speaker"
logged '\[mixer\] 48000 Hz stereo' "the audio service did not start"
# The mixer's 32-bit stream taken (K242), and at the speaker's own
# rate: nothing to resample.
logged '\[usbaudio\] playing: 48000 Hz, 2 channel\(s\), 32-bit, made 48000 Hz, 2 channel\(s\), 16-bit' "usbaudio did not start a stream"
logged '^beep: 440 Hz for 500 ms, played$' "beep (440 Hz, 500 ms) did not finish"
logged '^beep: 1000 Hz for 300 ms, played$' "beep 1000 300 did not finish"
logged '^play: tone\.wav: 250 ms at 22050 Hz, 1 channel\(s\), played$' "play did not play the WAV file"
grep -aE '\[usb\].*refused' "$LOG.text" && fail "usb refused one of usbaudio's batches"
grep -aE '\[usbaudio\].*(given up|not used|not driven|could not)' "$LOG.text" && fail "usbaudio reported a failure"
# Each sound to its last byte, in the mixer's 48 kHz stereo, 8 bytes a
# frame: 500 ms, 300 ms, and the file's 5512 frames at 22.05 kHz made
# 11999 (ceil(5512 * 48000 / 22050)).
# The first three: the clicks' stream is a fourth.
played=$(grep -aoE '\[usbaudio\] played [0-9]+ bytes' "$LOG.text" | head -n 3 | grep -aEo '[0-9]+' | tr '\n' ' ')
[ "$played" = "192000 115200 95992 " ] || fail "usbaudio played $played bytes, not 192000 115200 95992"
leads=$(grep -aoE 'ahead of the speaker [0-9]+ to [0-9]+ ms, [0-9]+ on average; lead [0-9]+ ms, [0-9]+ underrun\(s\), [0-9]+ missed' "$LOG.text" | head -n 3)
clicks=$(grep -aoE 'soundlag: 5 click\(s\), paced to 5 ms: .*' "$LOG.text")
[ -n "$clicks" ] || fail "soundlag click 5 5 did not end"
MISSED=$(printf '%s\n' "$leads" | awk '{ printf "%s%s", sep, $17; sep = "/" }')
# No batch answered with an error: each sound's last batch is padded to
# whole packets (QEMU's usb-audio takes only packets of its nominal
# size, and said Short Packet to the last one before - sound-4).
[ "$MISSED" = "0/0/0" ] || fail "usbaudio's batches were answered with errors: $MISSED"
[ "$(printf '%s\n' "$leads" | grep -c .)" = 3 ] || fail "usbaudio did not say how far ahead of the speaker each sound was"
printf '%s\n' "$leads" | awk '{ if ($9 > 100) bad = 1 } END { exit bad }' \
    || fail "the sound was too far ahead of the speaker: $(printf '%s\n' "$leads" | awk '{ printf "%s ", $9 }')ms on average"
AHEAD=$(printf '%s\n' "$leads" | awk '{ printf "%s%s", sep, $9; sep = "/" }')
UNDERRUNS=$(printf '%s\n' "$leads" | awk '{ printf "%s%s", sep, $15; sep = "/" }')
# The recording: the three tones, one after another, each at its
# frequency and for its time (within 5%; the boundaries within 30 ms).
# QEMU's usb-audio gives its audio backend nothing while no packets
# come, so its recording has no silence between the sounds - they are
# found by their frequency, in 10 ms windows, not by the gaps between
# them as audio64-test finds the HD Audio card's.
[ -s "$LOG.wav" ] || fail "QEMU wrote no sound"
python3 -I - "$LOG.wav" > "$LOG.tones" 2>&1 <<'PY' || fail "the recording does not have the three tones (see $LOG.tones)"
import struct, sys, wave
with wave.open(sys.argv[1], "rb") as w:
    channels, rate, frames = w.getnchannels(), w.getframerate(), w.getnframes()
    data = w.readframes(frames)
samples = struct.unpack(f"<{len(data) // 2}h", data)[::channels]
window = rate // 100
runs = []  # [frequency, windows]
for start in range(0, len(samples) - window + 1, window):
    piece = samples[start:start + window]
    if max(abs(s) for s in piece) < 32768 // 20:
        hz = 0
    else:
        changes = sum(1 for a, b in zip(piece, piece[1:]) if (a < 0) != (b < 0))
        hz = changes * rate / window / 2
    if runs and abs(runs[-1][0] - hz) <= max(80, 0.2 * hz) and (hz == 0) == (runs[-1][0] == 0):
        runs[-1][1] += 1
        runs[-1][2].append(hz)
    else:
        runs.append([hz, 1, [hz]])
tones = [(sum(r[2]) / len(r[2]), r[1] * 10) for r in runs if r[0] > 0 and r[1] >= 5]
for hz, ms in tones:
    print(f"tone: {ms} ms, {hz:.0f} Hz")
want = [(440, 500), (1000, 300), (735, 250)]
ok = len(tones) == 3 and all(abs(t[0] - w[0]) <= 0.05 * w[0] and abs(t[1] - w[1]) <= 30 for t, w in zip(tones, want))
sys.exit(0 if ok else 1)
PY
echo "usbaudio-test: every sound heard; ahead of the speaker on average (ms): $AHEAD; underruns: $UNDERRUNS; batches missed: $MISSED"
echo "usbaudio-test: K239's delay, $clicks"
# And POSITION (audio-k239-k242-1, vplay's clock): this card's count of
# a 2 s stream at 44.1 kHz never goes back, and after the drain is all
# 88200 frames written. (Against the clock it is bounded on the HD
# Audio card only, by audioextra64-test; here it is said.)
position=$(grep -aoE 'soundlag: position: [0-9]+ reading.*' "$LOG.text" | tail -n 1)
[ -n "$position" ] || fail "soundlag position did not end"
echo "$position" | grep -qE 'back 0 time\(s\); at the end (8820[01]|88199) of 88200 frame' || fail "POSITION went back, or did not count the frames played: $position"
echo "usbaudio-test: POSITION, $position"
