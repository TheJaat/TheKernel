#!/bin/sh
# speech-test.sh - the voice and the screen reader (K127): a PC with
# QEMU's Intel HD Audio card, whose sound QEMU writes to a WAV file, as
# audio-test.sh's.
#
# `say` speaks a sentence with the `speech` crate's synthesizer, through
# the mixer. Then the screen reader: `display reader on` turns it on, the
# display tells its windows (the terminal says so), and says what has
# happened - which the terminal's own text, the command's answer, cuts
# off and is said instead. The voice is the terminal's (`Event::Speak`):
# its thread (taaj::speaker) logs each utterance's length, never its
# words. `display reader off` turns it off again.
#
# The recording is then measured on the host (speech-wav.py): a voice is
# sound whose frames repeat at a period - its pitch - and the synthesizer's
# is about 115 Hz, falling over each phrase; a beep, noise or silence is
# not that. At least two utterances (`say`'s and the reader's), voiced
# for 1.5 s at least, at a median pitch of 90 to 145 Hz; together as
# long as what the card played, within a fifth, and that no shorter than
# what was said whole.
#
#   usage: speech-test.sh IMAGE DISK LOG
#
# DISK is a test disk with `say` on it (make-test-disk).

set -u
IMAGE=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)

fail() {
    echo "FAIL: $1 (logs: $LOG, $LOG.wav, $LOG.voice)"
    exit 1
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

[ -f "$DISK" ] || fail "no test disk at $DISK"
rm -f "$LOG.wav" "$LOG.voice"
# "~~" for `say`: it returns once it has been heard. After `display
# reader on`, the first utterance said whole (see~~): the reader's.
typed="$(keys 'say hello from the taaj, one two three') ret ~~ $(keys 'say') ret ~ $(keys 'setting set speech.volume 1000') ret ~ $(keys 'setting set speech.pitch fast') ret ~ $(keys 'display reader on') ret see~~:[speaker],said: $(keys 'display reader off') ret ~ see:[display],screen,reader,off $(keys 'echo == end ==') ret ~"

echo "Booting x86_64 with an Intel HD Audio card, its sound written to $LOG.wav (log: $LOG)..."
SOUND="-audiodev wav,id=snd0,path=$LOG.wav -device intel-hda -device hda-output,audiodev=snd0"
KEYS="$typed" DISK="$DISK" QEMU_ARGS="$SOUND" SMP=2 "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 60

tr -d '\r' < "$LOG" > "$LOG.text"
logged() { # logged PATTERN WHY
    grep -aEq "$1" "$LOG.text" || fail "$2"
}
grep -aq '^== end ==$' "$LOG.text" || fail "the steps did not all run"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.text" && fail "the kernel stopped"
logged '^say: [0-9]+ ms at 22050 Hz, played$' "say did not speak"
logged '^usage: say TEXT\.\.\.$' "say without words did not say how it is used"
logged '\[display\] screen reader on$' "the display did not turn the screen reader on"
logged '\[display\] screen reader told to [1-9][0-9]* windows$' "the display did not tell its windows"
logged '\[term\] window [0-9]+: screen reader on$' "the terminal was not told"
logged '\[speaker\] said: [0-9]+ ms$' "the screen reader said nothing whole"
# voice-1: the voice's settings, set before the reader's voice starts,
# read by it as it starts - a volume past its range clamped (louder, so
# the recording's measure still holds), a pitch that is no number left
# at the default (the measured pitch is still a man's).
logged '\[speaker\] speech\.volume="1000" is past its range: 100$' "the screen reader's voice did not clamp speech.volume (voice-1)"
logged '\[speaker\] speech\.pitch="fast" is not a whole number: left as it was$' "the screen reader's voice did not refuse speech.pitch=fast (voice-1)"
logged '\[display\] screen reader off$' "the display did not turn the screen reader off"
grep -aE '\[(display|term)\] the screen reader has no voice|\[speaker\] (no sound card|the sound card failed)' "$LOG.text" \
    && fail "the screen reader's voice did not reach the card"

[ -s "$LOG.wav" ] || fail "QEMU wrote no sound"
# What was said, in ms: say's, then the screen reader's.
said=$(grep -aEo '^say: [0-9]+ ms|\[speaker\] said: [0-9]+ ms' "$LOG.text" | grep -aEo '[0-9]+ ms' | grep -aEo '[0-9]+' | paste -sd+ -)
python3 -I "$HERE/speech-wav.py" "$LOG.wav" > "$LOG.voice" 2>&1 || fail "the recording could not be read"
python3 -I - "$LOG.voice" "$said" "$LOG.text" <<'PY' || fail "the recording does not hold the voice (see $LOG.voice)"
# The utterances, end to end: QEMU's wav recording holds only what the
# card played, and the speaker starts its stream for each utterance and
# stops it after, so the silences between them are not in the file - say's
# 1531 ms and the screen reader's 2653 and 1122 were one utterance of
# 5360 ms (desktop-2's night test, 2026-12-07). So: their whole length
# is compared. Not with what say and the speaker said they made, as it
# was: an utterance cut off by newer text is heard until then, and
# recorded, and nobody says how long it was (night-c1: 1.3 s of one,
# 6040 ms recorded where 4773 were said whole). With what the card
# played, as the audio driver counts it each time its stream stops,
# within a fifth (the quiet at an utterance's ends is played and not
# heard: 4320 of 4773 ms in two runs, 6040 of 6234 in that one); and the
# card must have played all that was said whole. Voiced for 1.5 s at
# least, at a man's pitch.
import re, sys
text, said = open(sys.argv[1]).read(), sum(int(n) for n in sys.argv[2].split("+"))
played, per_ms = 0, None
for line in open(sys.argv[3], errors="replace"):
    # The line goes on after the bits ("16-bit; the card reads up to ...",
    # audio-r4-1): matched up to the ";" or the line's end.
    if m := re.match(r"\[audio\] playing: (\d+) Hz, (\d+) channel\(s\)(?:, (\d+)-bit)?(?:;|$)", line):
        per_ms = int(m[1]) * int(m[2]) * (int(m[3] or 16) // 8) / 1000
    elif m := re.match(r"\[audio\] played (\d+) bytes", line):
        played += int(m[1]) / per_ms  # no "playing" before it: an error, so a failure
utterances = [int(m) for m in re.findall(r"utterance at \d+ ms: (\d+) ms", text)]
voiced, pitch = map(int, re.search(r"voiced: (\d+) ms, median pitch (\d+) Hz", text).groups())
ok = utterances and voiced >= 1500 and 90 <= pitch <= 145
ok = ok and abs(sum(utterances) - played) <= played / 5 and played >= said * 0.98
print(f"recorded {sum(utterances)} ms, played {played:.0f} ms, said whole {said} ms")
sys.exit(0 if ok else 1)
PY
