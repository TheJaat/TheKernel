#!/bin/sh
# aarch64-sound-test.sh - sound on AArch64 (K127): QEMU's `virt` with
# virtio-snd in memory (`-device virtio-sound-device`), whose sound QEMU
# writes to a WAV file. init starts `vsound` for it (no HD Audio here),
# and the audio service (`mixer`) uses it as it uses `audio` on the PC;
# `beep` plays two tones through it, and the recording is measured on
# the host (wav-tones.py): each tone at its frequency, for its time.
#
# virtio-snd has only the modern virtio interface: QEMU gives it only
# with `virtio-mmio.force-legacy=false`, which makes the disk modern too
# (blk speaks both, K81).
#
# What it does not check: recording. QEMU's `wav` audio driver has no
# input, so the device's input stream would never give anything back;
# vsound's recording is tested on the host (vsound/src/tests.rs).
#
#   usage: aarch64-sound-test.sh IMAGE DISK LOG
#
# DISK is an AArch64 test disk with `beep` on it (make-test-disk-from).
set -u
IMAGE=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)
fail() {
    echo "FAIL: $1 (logs: $LOG, $LOG.wav, $LOG.tones)"
    exit 1
}
keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}
[ -f "$DISK" ] || fail "no test disk at $DISK"
rm -f "$LOG.wav" "$LOG.tones"
# Last, after the checked tones (audio-k239-k242-1): five clicks paced
# to 5 ms, each saying how far ahead of the device it was sent - K239's
# delay on the virtio sound card.
typed="$(keys 'beep') ret ~~ $(keys 'beep 1000 300') ret ~~ $(keys 'echo == end ==') ret ~ $(keys 'soundlag click 5 5') ret see~~:soundlag:,5,click ~ $(keys 'soundlag position 2000') ret see~~:soundlag:,position: ~"
echo "Booting AArch64 with a virtio sound card, its sound written to $LOG.wav (log: $LOG)..."
SOUND="-global virtio-mmio.force-legacy=false -audiodev wav,id=snd0,path=$LOG.wav -device virtio-sound-device,audiodev=snd0"
KEYS="$typed" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0 $SOUND" \
    "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 60

tr -d '\r' < "$LOG" > "$LOG.text"
logged() { # logged PATTERN WHY
    grep -aEq "$1" "$LOG.text" || fail "$2"
}
grep -aq '^== end ==$' "$LOG.text" || fail "the steps did not all run"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.text" && fail "the kernel stopped"
# What it found: QEMU's virtio-snd has two streams (out and in) and no
# jacks by default. (vsound's lines anywhere on a line, test-robust-1:
# the keys are typed on this serial line from the shell's start, and a
# driver's line can follow the prompt or land inside a typed one.)
logged '\[vsound\] virtio sound: [0-9]+ stream\(s\), [0-9]+ jack\(s\) \([0-9]+ plugged in\); out: stream [0-9]+' \
    "vsound did not find the device's output stream"
logged '\[vsound\] playing: [0-9]+ Hz, 2 channel\(s\), (16|32)-bit' "the driver did not start a stream"
logged '^beep: 440 Hz for 500 ms, played$' "beep (440 Hz, 500 ms) did not finish"
logged '^beep: 1000 Hz for 300 ms, played$' "beep 1000 300 did not finish"
logged '\[vsound\] played [0-9]+ bytes \([0-9]+ ms\), 0 underrun\(s\), 0 message\(s\) from the device dropped$' \
    "the driver did not play everything cleanly (an underrun, or a message from the device it could not use)"
# A device that lied about its queues (virtio-used-1): QEMU's does not.
if grep -aEq '\[(vsound|blk)\] the device (gave back|broke)' "$LOG.text"; then fail "a driver said its device lied"; fi
if grep -aEq '\[vsound\] (the device would not start|started without)' "$LOG.text"; then fail "vsound did not start"; fi
[ -s "$LOG.wav" ] || fail "QEMU wrote no sound"
# `apart`: on a fast host nothing is recorded between the two.
python3 -I "$HERE/wav-tones.py" "$LOG.wav" apart > "$LOG.tones" 2>&1 || fail "the recording could not be read"
python3 -I - "$LOG.tones" <<'PY' || fail "the recording does not have the two tones (see $LOG.tones)"
import re, sys
tones = [tuple(map(int, m)) for m in re.findall(r"tone at \d+ ms: (\d+) ms, (\d+) Hz", open(sys.argv[1]).read())]
want = [(500, 440), (300, 1000)]
near = lambda got, wanted: abs(got - wanted) <= wanted * 0.05
got = [t for t in tones if any(near(t[0], w[0]) and near(t[1], w[1]) for w in want)]
if len(got) != 2 or not (near(got[0][1], 440) and near(got[1][1], 1000)):
    sys.exit(f"tones {tones}, wanted {want} in that order")
PY
grep -a "^\[vsound\]" "$LOG.text" | cut -c1-110
sed 's/^/  /' "$LOG.tones"
clicks=$(grep -aoE 'soundlag: 5 click\(s\), paced to 5 ms: .*' "$LOG.text")
[ -n "$clicks" ] || fail "soundlag click 5 5 did not end"
echo "aarch64-sound-test: K239's delay, $clicks"
# And POSITION (audio-k239-k242-1, vplay's clock): this card's count of
# a 2 s stream at 44.1 kHz never goes back, and after the drain is all
# 88200 frames written. (Against the clock it is bounded on the HD
# Audio card only, by audioextra64-test; here it is said.)
position=$(grep -aoE 'soundlag: position: [0-9]+ reading.*' "$LOG.text" | tail -n 1)
[ -n "$position" ] || fail "soundlag position did not end"
echo "$position" | grep -qE 'back 0 time\(s\); at the end (8820[01]|88199) of 88200 frame' || fail "POSITION went back, or did not count the frames played: $position"
echo "aarch64-sound-test: POSITION, $position"
echo "aarch64-sound-test: two tones played through vsound, measured in QEMU's recording"
