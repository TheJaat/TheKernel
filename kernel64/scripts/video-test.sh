#!/bin/sh
# video-test.sh - films in a window (K236, video-1): a PC with QEMU's
# Intel HD Audio card, whose sound QEMU writes to a WAV file, as
# audio-test.sh's.
#
# The disk has `video` and test-clip.avi on it: the clip TheTaaJ's own
# tools/make-test-avi.py writes (`make test-clip`) - 3 s of 160x120
# MJPEG at 10 frames a second, each frame one colour, and 22050 Hz mono
# sound, a 440 Hz tone, with an index. Nothing is downloaded.
#
# `video test-clip.avi &` opens its window and plays it to the end. The
# log says what was read from the headers, that it played, and how many
# of the 30 frames were shown and how many passed over (late by a
# frame-time, as on a busy night under TCG): all 30 between them, at
# least one shown. The recording is then measured on the host
# (wav-tones.py): the film's 440 Hz, for most of its 3 s - in pieces if
# the mixer ran dry between chunks, so their lengths are added up.
#
# A test of its own, not a step in audio-test.sh: that test counts the
# driver's sounds to the byte and its recording's tones one by one, and
# the media player's window, opened last, takes the keys.
#
#   usage: video-test.sh IMAGE DISK LOG
#
# DISK is a test disk with `video` and test-clip.avi on it.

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
"$TFSTOOL" get "$DISK" test-clip.avi > /dev/null 2>&1 || fail "test-clip.avi is not on the disk"
rm -f "$LOG.wav" "$LOG.tones"
# `== end ==` first: the film's window, once open, takes the keys.
typed="$(keys 'echo == end ==') ret ~ $(keys 'video test-clip.avi &') ret see~~:played,to,the,end ~"

echo "Booting x86_64 with an Intel HD Audio card, its sound written to $LOG.wav (log: $LOG)..."
SOUND="-audiodev wav,id=snd0,path=$LOG.wav -device intel-hda -device hda-output,audiodev=snd0"
KEYS="$typed" DISK="$DISK" QEMU_ARGS="$SOUND" SMP=2 "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 60

tr -d '\r' < "$LOG" > "$LOG.text"
logged() { # logged PATTERN WHY
    grep -aEq "$1" "$LOG.text" || fail "$2"
}
grep -aq '^== end ==$' "$LOG.text" || fail "the steps did not all run"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.text" && fail "the kernel stopped"
logged '\[video\] test-clip\.avi: 160x120, 10\.0 frames a second, sound 22050 Hz 1 channel\(s\)' \
    "video did not read the clip's headers"
logged '\[video\] test-clip\.avi: playing from 0 ms' "video did not start playing"
grep -aEq '\[video\].*no sound card' "$LOG.text" && fail "video found no sound card"
line=$(grep -aoE '\[video\] test-clip\.avi: played to the end: [0-9]+ frames shown, [0-9]+ passed over' "$LOG.text" | head -n 1)
[ -n "$line" ] || fail "video did not play the clip to the end"
shown=$(echo "$line" | sed -E 's/.*: ([0-9]+) frames shown, ([0-9]+) passed over/\1/')
passed=$(echo "$line" | sed -E 's/.*: ([0-9]+) frames shown, ([0-9]+) passed over/\2/')
[ "$shown" -ge 1 ] || fail "video showed none of the frames ($line)"
[ $((shown + passed)) -eq 30 ] || fail "video went through $((shown + passed)) frames, not the clip's 30 ($line)"
grep -aE '\[audio\].*(would not|cannot|did not|not all)' "$LOG.text" && fail "the driver reported a failure"

# The film's sound: 440 Hz within 5%, 2.4 s of its 3 s at least.
[ -s "$LOG.wav" ] || fail "QEMU wrote no sound"
python3 -I "$HERE/wav-tones.py" "$LOG.wav" > "$LOG.tones" 2>&1 || fail "the recording could not be read"
python3 -I - "$LOG.tones" <<'PY' || fail "the recording does not have the film's 440 Hz for 2.4 s (see $LOG.tones)"
import re, sys
tones = [tuple(map(int, m)) for m in re.findall(r"tone at \d+ ms: (\d+) ms, (\d+) Hz", open(sys.argv[1]).read())]
sys.exit(0 if sum(ms for ms, hz in tones if abs(hz - 440) <= 22) >= 2400 else 1)
PY
echo "video: $shown frames shown, $passed passed over; the film's sound recorded"
