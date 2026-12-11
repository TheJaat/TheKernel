#!/bin/sh
# chooser-media-test.sh - `player` and `video` with no FILE
# (chooser-media-1, K279): they have no files of their own and ask the
# file chooser for what to play; each is given that one file, open only
# to read. A PC with QEMU's Intel HD Audio card (player and video need a
# card; what it plays is written to $LOG.wav and not measured here -
# audio-test.sh and video-test.sh measure the sound of `player FILE` and
# `video FILE`).
#
#   1. `player`: the chooser's window (choice 1); "tone.wav" typed, Enter
#      - player plays it to the end; Alt+F4 closes it.
#   2. `video`: choice 2; "test-clip.avi", Enter - the film plays to the
#      end in a window of its own size, through the handle the chooser
#      gave (the AVI reader reads its index at the end first, then each
#      chunk: reads at any offset); Alt+F4 closes it.
#   3. `video` again (choice 3), Escape in the chooser: video ends by
#      itself, having nothing to play.
#
#   usage: chooser-media-test.sh IMAGE DISK LOG
#
# DISK is a test disk with `player`, `video` and test-clip.avi on it.

set -u
IMAGE=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

[ -f "$DISK" ] || fail "no test disk at $DISK"
"$TFSTOOL" get "$DISK" test-clip.avi > /dev/null 2>&1 || fail "test-clip.avi is not on the disk"
# The WAV file: audio-test.sh's - 250 ms of 735 Hz, 22050 Hz mono.
python3 -I - "$LOG.tone.wav" <<'PY' || fail "cannot make the WAV file"
import struct, sys
rate, frames = 22050, 22050 // 4
data = b"".join(struct.pack("<h", 8192 if (n // 15) % 2 == 0 else -8192) for n in range(frames))
fmt = struct.pack("<HHIIHH", 1, 1, rate, rate * 2, 2, 16)
chunks = b"fmt " + struct.pack("<I", len(fmt)) + fmt + b"data" + struct.pack("<I", len(data)) + data
open(sys.argv[1], "wb").write(b"RIFF" + struct.pack("<I", 4 + len(chunks)) + b"WAVE" + chunks)
PY
"$TFSTOOL" rm "$DISK" tone.wav > /dev/null 2>&1
"$TFSTOOL" put "$DISK" tone.wav "$LOG.tone.wav" > /dev/null || fail "cannot put the WAV file on the disk"
rm -f "$LOG.wav"

# 1. A sound, through the chooser.
steps="$(keys 'player &') ret see:[chooser],choice,1,for,window $(keys 'tone.wav') ret see~~:[player],tone.wav:,played,to,the,end alt-f4 see:[player],closed,by"
# 2. A film, through the chooser.
steps="$steps $(keys 'video &') ret see:[chooser],choice,2,for,window $(keys 'test-clip.avi') ret see~~:[video],test-clip.avi:,played,to,the,end alt-f4 see:[video],closed,by"
# 3. Cancelled: video ends.
steps="$steps $(keys 'video &') ret see:[chooser],choice,3,for,window esc see:[video],the,chooser:,cancelled"
steps="$steps $(keys 'echo == end ==') ret ~"

echo "Booting x86_64 with an Intel HD Audio card, to play a sound and a film picked in the chooser (log: $LOG)..."
SOUND="-audiodev wav,id=snd0,path=$LOG.wav -device intel-hda -device hda-output,audiodev=snd0"
KEYS="$steps" DISK="$DISK" QEMU_ARGS="$SOUND" SMP=2 "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 90

tr -d '\r' < "$LOG" > "$LOG.text"
logged() { # logged PATTERN WHY
    grep -aEq "$1" "$LOG.text" || fail "$2"
}
grep -aq '^== end ==$' "$LOG.text" || fail "the steps did not all run"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.text" && fail "the kernel stopped"
logged '\[player\] asked for a sound' "player did not ask the chooser"
logged '\[chooser\] choice 1 for window [0-9]+: open "Play a sound"' "the chooser did not open for player"
logged '\[chooser\] choice 1: picked /tone\.wav' "the chooser did not give tone.wav"
logged '\[player\] tone\.wav: 250 ms at 22050 Hz, 1 channel\(s\)' "player did not read the WAV file it was given"
logged '\[player\] tone\.wav: played to the end, 250 ms' "player did not play it to the end"
logged '\[video\] asked for a film' "video did not ask the chooser"
logged '\[chooser\] choice 2: picked /test-clip\.avi' "the chooser did not give test-clip.avi"
logged '\[video\] test-clip\.avi: 160x120, 10\.0 frames a second, sound 22050 Hz 1 channel\(s\)' \
    "video did not read the clip's headers through the handle it was given"
line=$(grep -aoE '\[video\] test-clip\.avi: played to the end: [0-9]+ frames shown, [0-9]+ passed over' "$LOG.text" | head -n 1)
[ -n "$line" ] || fail "video did not play the clip to the end"
shown=$(echo "$line" | sed -E 's/.*: ([0-9]+) frames shown, ([0-9]+) passed over/\1/')
passed=$(echo "$line" | sed -E 's/.*: ([0-9]+) frames shown, ([0-9]+) passed over/\2/')
[ "$shown" -ge 1 ] && [ $((shown + passed)) -eq 30 ] || fail "video did not go through the clip's 30 frames ($line)"
logged '\[chooser\] choice 3: cancelled' "Escape did not cancel the third request"
logged '\[video\] the chooser: cancelled' "video was not told it was cancelled"
echo "player and video: a sound and a film played from the chooser's files; a cancel ended video"
