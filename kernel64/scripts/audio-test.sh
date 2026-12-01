#!/bin/sh
# audio-test.sh - the sound card (K47): a PC with QEMU's Intel HD Audio
# controller and its output codec (`-device intel-hda -device
# hda-output`), whose sound QEMU writes to a WAV file. init starts
# `audio` for the controller; `beep` finds it by the name "audio" and
# plays two tones through it, and `play` a WAV file put on the disk
# (K48: 22.05 kHz, mono, with a LIST chunk before its samples). The
# recording is then measured on the host (wav-tones.py): each of the
# three tones there, at its frequency, for its time.
#
#   usage: audio-test.sh IMAGE DISK LOG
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
# The WAV file: 250 ms of a square wave at 735 Hz (a half period of
# exactly 15 samples at 22050 Hz), one channel, a LIST chunk between
# "fmt " and "data" - which a player must step over.
python3 -I - "$LOG.tone.wav" <<'PY' || fail "cannot make the WAV file"
import struct, sys
rate, frames = 22050, 22050 // 4
data = b"".join(struct.pack("<h", 8192 if (n // 15) % 2 == 0 else -8192) for n in range(frames))
fmt = struct.pack("<HHIIHH", 1, 1, rate, rate * 2, 2, 16)
info = b"INFOISFT" + struct.pack("<I", 7) + b"TheTaaJ" + b"\0"
chunks = b"fmt " + struct.pack("<I", len(fmt)) + fmt + b"LIST" + struct.pack("<I", len(info)) + info + b"data" + struct.pack("<I", len(data)) + data
open(sys.argv[1], "wb").write(b"RIFF" + struct.pack("<I", 4 + len(chunks)) + b"WAVE" + chunks)
PY
"$TFSTOOL" put "$DISK" tone.wav "$LOG.tone.wav" > /dev/null || fail "cannot put the WAV file on the disk"
rm -f "$LOG.wav" "$LOG.tones"
# "~~": a line that takes a while (the tone, then its draining).
typed="$(keys 'beep') ret ~~ $(keys 'beep 1000 300') ret ~~ $(keys 'play tone.wav') ret ~~ $(keys 'beep 5') ret ~ $(keys 'play welcome') ret ~ $(keys 'echo == end ==') ret ~"

echo "Booting x86_64 with an Intel HD Audio card, its sound written to $LOG.wav (log: $LOG)..."
SOUND="-audiodev wav,id=snd0,path=$LOG.wav -device intel-hda -device hda-output,audiodev=snd0"
KEYS="$typed" DISK="$DISK" QEMU_ARGS="$SOUND" SMP=2 "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 60

tr -d '\r' < "$LOG" > "$LOG.text"
logged() { # logged PATTERN WHY
    grep -aEq "$1" "$LOG.text" || fail "$2"
}
grep -aq '^== end ==$' "$LOG.text" || fail "the steps did not all run"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.text" && fail "the kernel stopped"
logged '^\[audio\] [0-9a-f:.]+ [0-9a-f]{4}:[0-9a-f]{4}: registers 0x[0-9a-f]+\+0x[0-9a-f]+ \(BAR 0\), 68 KiB DMA' \
    "audio was not given the controller's registers and 68 KiB of DMA memory"
logged '^\[audio\] Intel HD Audio 1\.0: codec 0, DAC [0-9]+ to pin [0-9]+, a ring of 64 KiB$' \
    "audio did not find the codec's way out"
logged '\[audio\] playing: 44100 Hz, 2 channel\(s\)' "the driver did not start a stream"
logged '^beep: 440 Hz for 500 ms, played$' "beep (440 Hz, 500 ms) did not finish"
logged '^beep: 1000 Hz for 300 ms, played$' "beep 1000 300 did not finish"
# 500 ms of 44.1 kHz stereo, 16 bits: 88200 bytes.
logged '^\[audio\] played 88200 bytes$' "the driver did not play all of the first tone"
logged '^play: tone\.wav: 250 ms at 22050 Hz, 1 channel\(s\), played$' "play did not play the WAV file"
logged '\[audio\] playing: 22050 Hz, 1 channel\(s\)' "the driver was not started at the file's rate"
logged '^beep: 20 to 20000 Hz, for 1 to 10000 ms$' "beep took 5 Hz"
logged '^play: welcome: not a WAV file$' "play did not refuse a text file"
grep -aE '\[audio\].*(would not|cannot|did not|not all)' "$LOG.text" && fail "the driver reported a failure"

# The recording: three tones - 440 Hz for 500 ms, 1000 Hz for 300 ms,
# the file's 735 Hz for 250 ms - each within 5% (QEMU resamples to the
# recording's rate).
[ -s "$LOG.wav" ] || fail "QEMU wrote no sound"
python3 -I "$HERE/wav-tones.py" "$LOG.wav" > "$LOG.tones" 2>&1 || fail "the recording could not be read"
python3 -I - "$LOG.tones" <<'PY' || fail "the recording does not have the three tones (see $LOG.tones)"
import re, sys
tones = [tuple(map(int, m)) for m in re.findall(r"tone at \d+ ms: (\d+) ms, (\d+) Hz", open(sys.argv[1]).read())]
want = [(500, 440), (300, 1000), (250, 735)]
near = lambda got, wanted: abs(got - wanted) <= wanted * 0.05
sys.exit(0 if len(tones) == 3 and all(near(t[0], w[0]) and near(t[1], w[1]) for t, w in zip(tones, want)) else 1)
PY
