#!/bin/sh
# audio-extra-test.sh - K239's delay and K242's surround and SoundFonts
# (audio-k239-k242-1), on a PC with QEMU's Intel HD Audio card, whose
# sound QEMU writes to a WAV file, as audio-test.sh's.
#
# Three steps, in one boot, told apart in the recording by their sounds:
#
# 0. `soundlag 500`: half a second of a quiet tone (under the
#    recording's threshold), so the clicks are not the first sound
#    after boot: that one has the lead of a card not measured yet (12.7
#    ms, hda::UNKNOWN_BURST_MS - bug 9), and the clicks measure the
#    card's own.
# 1. `soundlag click 20 5`: twenty clicks (2 ms of 2 kHz) in a stream of
#    silence paced to 5 ms, each with the time it was sent and how far
#    ahead of the card it was (the mixer's DELAY). Then the same
#    unpaced, `soundlag click 5 0` (the mixer's default 400 ms queue,
#    which a program that does not pace itself fills). The recording's
#    click onsets are matched to the lines: the time between two clicks
#    in the recording, less the time between them as sent and the
#    change in DELAY, is what DELAY failed to predict - its error. The
#    paced delays must be under 15 ms and their error within 3 ms; the
#    QEMU codec's own buffer is the same for every click, so it is not
#    in that error (and not in DELAY: it is after the DAC's FIFO).
# 2. `play surround.wav`: six channels (WAVE_FORMAT_EXTENSIBLE, mask
#    0x60F: FL FR FC LFE SL SR - the side pair, so the 10-byte START
#    with a layout is used), a 1 kHz tone of 400 ms in each channel in
#    turn with 200 ms of silence after. QEMU's codec is stereo, so the
#    mixer folds them by ITU-R BS.775's weights: FL to the left alone
#    at 1/(1+2x0.707) = 0.414, FR the right alone, FC to both at 0.293,
#    LFE to neither, SL the left alone at 0.293, SR the right.
#    QEMU's audio timer is set to 2.5 ms (see SOUND below).
# 3. `play -b test.sf2 a4.mid`: A4 held a second, from the test bank
#    (midi/testdata/test.sf2, the midi crate's TestBank, its instrument
#    an octave up): 880 Hz, where the synthesizer's own A4 is 440.
# 4. `soundlag position 3000`: three seconds of a quiet tone (under the
#    recording's threshold: not a burst) at 44.1 kHz, written as fast as
#    the mixer takes it, its POSITION asked at each answer - the clock
#    vplay takes (TheJat-WSL's mail 464). The frames it says were played
#    must keep to the clock: within 10 ms of a straight line from 200
#    ms into the stream (past QEMU's codec filling its own 8 KiB at the
#    start, a step once) (10 ms more for each gap or card underrun, where the count
#    rightly stands still), at 44100 Hz within 0.5%, never going back,
#    and after the drain all 132300 written.
# 5. `soundlag busy 2000 4` (small-audio-1, K239): `soundlag 2000`'s
#    quiet tone with four threads spinning at the default priority all
#    the while - twice the machine's two CPUs. The audio service and the
#    card's driver run at a real-time priority (init's AUDIO_PRIORITY),
#    which no fair thread delays: the sound must have 3 underruns at
#    most (the host's own stalls), and the spinning must have happened.
#    Not a proof of the priority alone: with AUDIO_PRIORITY made the
#    default (a boot mutant, small-audio-1) the sound kept to its lead
#    too - the fair scheduler runs a thread that wakes for a moment
#    before ones that spin - so this checks that a loaded machine keeps
#    the sound whole, whichever keeps it.
#
#   usage: audio-extra-test.sh IMAGE DISK LOG

set -u
IMAGE=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}

fail() {
    echo "FAIL: $1 (logs: $LOG, $LOG.wav, $LOG.measured)"
    exit 1
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

[ -f "$DISK" ] || fail "no test disk at $DISK"
rm -f "$LOG.wav" "$LOG.measured"

# The files: the 5.1 WAV and the MIDI file made here, the bank the
# midi crate's tests keep equal to its TestBank.
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
python3 -I - "$work" <<'PY' || fail "the test files could not be made"
import math, struct, sys
out = sys.argv[1]
rate, tone, gap = 48000, 19200, 9600   # 400 ms of tone, 200 ms after
frames = []
for channel in range(6):
    for n in range(tone):
        # 10 ms ramps at each end: no click for the onset finder.
        ramp = min(1.0, n / 480, (tone - n) / 480)
        v = int(16384 * ramp * math.sin(2 * math.pi * 1000 * n / rate))
        frames.append(struct.pack("<6h", *[v if c == channel else 0 for c in range(6)]))
    frames.extend([b"\0" * 12] * gap)
data = b"".join(frames)
fmt = struct.pack("<HHIIHHHHI", 0xFFFE, 6, rate, rate * 12, 12, 16, 22, 16, 0x60F)
fmt += struct.pack("<H", 1) + bytes([0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xAA, 0, 0x38, 0x9B, 0x71])
riff = b"WAVE" + b"fmt " + struct.pack("<I", len(fmt)) + fmt + b"data" + struct.pack("<I", len(data)) + data
open(out + "/surround.wav", "wb").write(b"RIFF" + struct.pack("<I", len(riff)) + riff)
# A4 (69) held 960 ticks: a second at 480 a quarter and 120 a minute.
track = bytes([0, 0x90, 69, 100]) + bytes([0x87, 0x40, 0x80, 69, 0]) + bytes([0, 0xFF, 0x2F, 0])
mid = b"MThd" + struct.pack(">IHHH", 6, 0, 1, 480) + b"MTrk" + struct.pack(">I", len(track)) + track
open(out + "/a4.mid", "wb").write(mid)
PY
"$TFSTOOL" put "$DISK" surround.wav "$work/surround.wav" > /dev/null || fail "surround.wav could not be put on the disk"
"$TFSTOOL" put "$DISK" a4.mid "$work/a4.mid" > /dev/null || fail "a4.mid could not be put on the disk"
"$TFSTOOL" put "$DISK" test.sf2 "$ROOT/midi/testdata/test.sf2" > /dev/null || fail "test.sf2 could not be put on the disk"

typed="see~~:[audio],idle $(keys 'soundlag 500') ret see~~:soundlag:,the,last ~ $(keys 'soundlag click 20 5') ret see~~:soundlag:,20,click ~ $(keys 'soundlag click 5 0') ret see~~:soundlag:,5,click ~ $(keys 'play surround.wav') ret see~~:play:,surround.wav: ~ $(keys 'play -b test.sf2 a4.mid') ret see~~:play:,a4.mid: ~ $(keys 'soundlag position 3000') ret see~~:soundlag:,position: ~ $(keys 'soundlag busy 2000 4') ret see~~:soundlag:,busy: ~ $(keys 'echo == end ==') ret ~"

echo "Booting x86_64 with an Intel HD Audio card, its sound written to $LOG.wav (log: $LOG)..."
# QEMU's audio timer at 2.5 ms, not its default 10: QEMU's codec reads
# the card's ring in what its backend took on that timer, all at once -
# 10 ms bursts by default, which the driver must keep a lead past (12.7
# ms; audio64-test has them). A real card's DMA reads its FIFO at a
# time; 2.5 ms is nearer that, so the clicks measure the path, not
# QEMU's timer (the driver's line says the burst it saw).
SOUND="-audiodev wav,id=snd0,path=$LOG.wav,timer-period=2500 -device intel-hda -device hda-output,audiodev=snd0"
KEYS="$typed" DISK="$DISK" QEMU_ARGS="$SOUND" SMP=2 "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 90

tr -d '\r' < "$LOG" > "$LOG.text"
logged() { # logged PATTERN WHY
    grep -aEq "$1" "$LOG.text" || fail "$2"
}
grep -aq '^== end ==$' "$LOG.text" || fail "the steps did not all run"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.text" && fail "the kernel stopped"
grep -aE '\[audio\].*(would not|cannot|did not|not all)' "$LOG.text" && fail "the driver reported a failure"
logged 'soundlag: 20 click\(s\), paced to 5 ms' "soundlag click 20 5 did not end"
logged 'soundlag: 5 click\(s\), not paced' "soundlag click 5 0 did not end"
# The 5.1 file: read with its speakers, and the mixer told them (the
# 10-byte START), folded to the card's two.
logged 'play: surround\.wav: .*48000 Hz, 6 channel' "play did not play surround.wav"
logged '\[mixer\] stream [0-9]+: 48000 Hz, 6 channel.*layout 0x60f' "the mixer was not given surround.wav's layout"
logged 'play: SoundFont test\.sf2: "TheTaaJ test bank", 2 preset\(s\), 2 region\(s\)' "play did not read the SoundFont"
logged 'play: a4\.mid: .*MIDI' "play did not play a4.mid"

[ -s "$LOG.wav" ] || fail "QEMU wrote no sound"
python3 -I - "$LOG.text" "$LOG.wav" > "$LOG.measured" 2>&1 <<'PY'
import math, re, struct, sys, wave
text, path = sys.argv[1], sys.argv[2]
w = wave.open(path)
rate, channels, width = w.getframerate(), w.getnchannels(), w.getsampwidth()
raw = w.readframes(w.getnframes())
assert channels == 2 and width == 2, (channels, width)
count = len(raw) // 4
pairs = struct.unpack("<%dh" % (2 * count), raw[:4 * count])
L, R = pairs[0::2], pairs[1::2]
print(f"recording: {count} frames at {rate} Hz ({count * 1000 // rate} ms)")

# Bursts: runs of frames above 1/16 of full scale, joined over gaps
# shorter than 20 ms.
loud = 2048
bursts, start, last = [], None, None
for n in range(count):
    if abs(L[n]) > loud or abs(R[n]) > loud:
        if start is None:
            start = n
        elif n - last > rate // 50:
            bursts.append((start, last + 1))
            start = n
        last = n
if start is not None:
    bursts.append((start, last + 1))
clicks = [b for b in bursts if b[1] - b[0] <= rate // 100]
long = [b for b in bursts if b[1] - b[0] > rate // 10]
print(f"{len(bursts)} burst(s): {len(clicks)} click(s), {len(long)} tone(s)")
ok = True

def fail(why):
    global ok
    print("FAIL:", why)
    ok = False

# 1. The clicks, matched to soundlag's lines in order.
lines = [(float(a), int(b), int(c)) for a, b, c in re.findall(r"soundlag: click \d+ at ([0-9.]+) ms: (\d+)\.(\d) ms ahead", open(text, errors="replace").read())]
sent = [(at, ms + tenth / 10) for at, ms, tenth in lines]
if len(sent) != 25 or len(clicks) != 25:
    fail(f"{len(sent)} clicks said, {len(clicks)} recorded: not the 25 sent")
else:
    for name, part in (("paced to 5 ms", slice(0, 20)), ("not paced", slice(20, 25))):
        said, heard = sent[part], [c[0] * 1000 / rate for c in clicks[part]]
        # Each click's heard time less its predicted (sent + DELAY),
        # against the first's: DELAY's error.
        base = heard[0] - (said[0][0] + said[0][1])
        errors = [h - (s + d) - base for h, (s, d) in zip(heard, said)]
        delays = [d for _, d in said]
        print(f"{name}: DELAY {min(delays):.1f} to {max(delays):.1f} ms, {sum(delays) / len(delays):.1f} on average; "
              f"its error {min(errors):+.1f} to {max(errors):+.1f} ms")
        if name.startswith("paced"):
            if max(delays) >= 15:
                fail(f"a paced click {max(delays):.1f} ms ahead of the card: not under 15")
            if max(map(abs, errors)) > 3:
                fail("DELAY's error over 3 ms")
        elif min(delays) < 300:
            fail("the unpaced clicks were not behind the default queue")

# 2. The surround tones: five of the six (the LFE is folded to neither).
def rms(xs):
    return math.sqrt(sum(x * x for x in xs) / max(1, len(xs)))
tones = [b for b in long if b[1] - b[0] < rate * 6 // 10]
if len(tones) < 5:
    fail(f"{len(tones)} surround tone(s) recorded, not 5")
else:
    want = [("FL", 0.414, 0), ("FR", 0, 0.414), ("FC", 0.293, 0.293), ("SL", 0.293, 0), ("SR", 0, 0.293)]
    full = 16384 / math.sqrt(2)
    for (a, b), (speaker, wl, wr) in zip(tones[:5], want):
        middle = slice(a + (b - a) // 4, b - (b - a) // 4)
        gl, gr = rms(L[middle]) / full, rms(R[middle]) / full
        print(f"{speaker}: left {gl:.3f}, right {gr:.3f} (ITU: {wl}, {wr})")
        for got, w in ((gl, wl), (gr, wr)):
            if abs(got - w) > max(0.03, w * 0.1):
                fail(f"{speaker}'s fold {got:.3f}, not {w}")
    # FC to SL: the LFE's 600 ms between them, silent.
    gap = (tones[3][0] - tones[2][1]) * 1000 / rate
    print(f"between FC and SL: {gap:.0f} ms (the LFE's 400 and two 200 ms rests)")
    if not 700 <= gap <= 900:
        fail("the LFE was heard, or the rests were not kept")

# 3. The MIDI note: the last long burst, 880 Hz.
if not long:
    fail("no MIDI note recorded")
else:
    a, b = long[-1]
    part = L[a + rate // 10:b - rate // 10]
    ups = [n for n in range(1, len(part)) if part[n - 1] < 0 <= part[n]]
    hz = (len(ups) - 1) * rate / (ups[-1] - ups[0]) if len(ups) > 2 else 0
    print(f"MIDI note: {(b - a) * 1000 // rate} ms at {hz:.1f} Hz (the bank's A4, an octave up: 880)")
    if abs(hz - 880) > 880 * 0.01:
        fail("the MIDI note is not the bank's 880 Hz")
sys.exit(0 if ok else 1)
PY
status=$?
cat "$LOG.measured"
[ $status -eq 0 ] || fail "the recording is not what was played (see $LOG.measured)"
echo "audio-extra: clicks, surround fold and SoundFont measured"

# 4. POSITION against the clock.
line=$(grep -aE '^soundlag: position: [0-9]+ reading' "$LOG.text" | tail -n 1)
[ -n "$line" ] || fail "soundlag position did not end"
echo "$line"
python3 -I - "$line" <<'PY' || fail "POSITION did not keep to the clock"
import re, sys
line = sys.argv[1]
m = re.search(r"over (\d+) ms: (\d+) Hz .* off the clock by ([-+][\d.]+) ms to ([-+][\d.]+) ms, back (\d+) time\(s\); at the end (\d+) of (\d+) frame\(s\) played; (\d+) gap\(s\), (\d+) card underrun", line)
if not m:
    sys.exit("soundlag position's line not read")
span, hz, low, high, back, played, written, gaps, underruns = m.groups()
spread = float(high) - float(low)
bound = 10 + 10 * (int(gaps) + int(underruns))
print(f"position: {spread:.1f} ms off a straight line over {span} ms (bound {bound}), {hz} Hz, back {back}, {played} of {written} played")
ok = spread <= bound and abs(int(hz) - 44100) <= 44100 * 0.005 and back == "0" and abs(int(played) - int(written)) <= 1 and int(written) == 132300
sys.exit(0 if ok else 1)
PY
echo "audio-extra: POSITION keeps to the clock"

# 5. A loaded machine (small-audio-1): the real-time priority keeps the
# sound whole while four threads spin.
line=$(grep -aE '^soundlag: busy: [0-9]+ thread' "$LOG.text" | tail -n 1)
[ -n "$line" ] || fail "soundlag busy did not end"
echo "$line"
threads=$(echo "$line" | sed -E 's/^soundlag: busy: ([0-9]+) thread.*/\1/')
rounds=$(echo "$line" | sed -E 's/.* spun ([0-9]+) round.*/\1/')
underruns=$(echo "$line" | sed -E 's/.*, ([0-9]+) underrun\(s\)$/\1/')
[ "$threads" = 4 ] && [ "$rounds" -gt 0 ] || fail "soundlag busy did not spin four threads ($line)"
[ "$underruns" -le 3 ] || fail "the sound ran dry $underruns times with the machine loaded: the audio service's real-time priority did not hold ($line)"
echo "audio-extra: the sound kept to its lead with four threads spinning ($underruns underrun(s))"
