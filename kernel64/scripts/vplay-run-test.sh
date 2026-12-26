#!/bin/sh
# vplay-run-test.sh - the film player on the disk one runs TheTaaJ from
# (K236, k236-video-3): `make run64`'s disk - the run disk, made by the
# Makefile's run-disk exactly as for a user, only at another path -
# carries vplay wherever FFmpeg builds, signed in /bin, and plays a film
# from it with its sound.
#
# The film is made here by the host's FFmpeg (tools/host-ffmpeg.sh;
# FFMPEG names another), nothing downloaded or committed: clip.mp4,
# 320x180 H.264 Main, 25 frames a second, 2 s, AAC 48 kHz stereo, a 440
# Hz tone, put in /films on the disk.
#
# On TheTaaJ, with QEMU's Intel HD Audio card writing what it plays to
# LOG.wav: `vplay films/clip.mp4` opens its window and plays the film to
# its end with its sound - every frame shown or passed over, every
# sample sent, the frames within 40 ms of the sound's clock - and the
# recording has the tone. `video films/clip.mp4`, the small player every
# disk has, says that vplay plays it.
#
#   usage: vplay-run-test.sh IMAGE DISK LOG
#
#   IMAGE  the ISO
#   DISK   a run disk (make run-disk RUN_DISK=DISK)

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
said() {
    grep -aEq "$1" "$LOG.text" || fail "$2"
}

[ -f "$DISK" ] || fail "no run disk at $DISK"
WORK=$(cd "$(dirname "$LOG")" && pwd)/$(basename "$LOG").work
rm -rf "$WORK"
mkdir -p "$WORK"
# vplay is on the disk as the run disk was made, and signed: /bin/signed
# names each program it signs.
"$TFSTOOL" get "$DISK" bin/vplay > "$WORK/vplay" 2> /dev/null && [ -s "$WORK/vplay" ] \
    || fail "the run disk has no /bin/vplay (was FFmpeg built? make vplay64)"
"$TFSTOOL" get "$DISK" bin/signed > "$WORK/signed" 2> /dev/null || fail "the run disk has no /bin/signed"
grep -aq vplay "$WORK/signed" || fail "/bin/signed does not name vplay: it would run without its names (no window)"
"$TFSTOOL" get "$DISK" bin/video > /dev/null 2>&1 || fail "the run disk has no /bin/video, the small player"

FFMPEG=$("$ROOT/tools/host-ffmpeg.sh") || fail "no FFmpeg on the host to make the film with"
"$FFMPEG" -nostdin -hide_banner -loglevel error -f lavfi -i "testsrc2=size=320x180:rate=25:duration=2" \
    -f lavfi -i "sine=frequency=440:sample_rate=48000:duration=2" -pix_fmt yuv420p -threads 1 \
    -c:v libx264 -profile:v main -g 25 -x264-params threads=1 -c:a aac -b:a 128k -ac 2 \
    -fflags +bitexact -flags:v +bitexact -flags:a +bitexact -y "$WORK/clip.mp4" \
    || fail "the host's FFmpeg could not make clip.mp4"
frames=$("$FFMPEG" -nostdin -hide_banner -loglevel error -i "$WORK/clip.mp4" -map 0:v:0 -fps_mode passthrough -f framemd5 - | grep -vc '^#')
samples=$("$FFMPEG" -nostdin -hide_banner -loglevel error -i "$WORK/clip.mp4" -map 0:a:0 -f s16le - | wc -c)
samples=$((samples / 4))
"$TFSTOOL" rm "$DISK" films/clip.mp4 > /dev/null 2>&1
"$TFSTOOL" mkdir "$DISK" films > /dev/null 2>&1
"$TFSTOOL" put "$DISK" films/clip.mp4 "$WORK/clip.mp4" > /dev/null || fail "cannot put clip.mp4 on the disk"

# `== end ==` first: the film's window, once open, takes the keys.
typed="$(keys 'video films/clip.mp4') ret ~ $(keys 'echo == end ==') ret ~"
typed="$typed $(keys 'vplay films/clip.mp4 &') ret see~~:clip.mp4:,played,to,the,end ~"

echo "Booting x86_64 from a run disk, vplay to play a film from it (log: $LOG)..."
rm -f "$LOG.wav" "$LOG.tones"
SOUND="-audiodev wav,id=snd0,path=$LOG.wav -device intel-hda -device hda-output,audiodev=snd0"
KEYS="$typed" DISK="$DISK" SMP=2 QEMU_ARGS="$SOUND" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 120

sed -e 's/\x1b\[[0-9;]*m//g' -e 's/\r$//' "$LOG" > "$LOG.text"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.text" && fail "the kernel stopped"
said '^== end ==$' "the steps did not all run"
said 'video: (films/)?clip\.mp4: not an AVI but MP4.*vplay' "video did not point at vplay for the MP4 film"
said '\[vplay\] clip\.mp4: 320x180, h264 \(Main\), 25\.00 frames a second, mov' "vplay did not read clip.mp4 as H.264 Main at 320x180"
said '\[vplay\] clip\.mp4: sound: aac, 48000 Hz, 2 channel' "vplay did not find clip.mp4's AAC sound"
said '\[vplay\] clip\.mp4: a window of 320x180' "vplay did not open its window"
grep -aE '\[vplay\].*(no window|no sound card|would not start|refused the sound)' "$LOG.text" && fail "vplay played without its window or its sound"
line=$(grep -aoE '\[vplay\] clip\.mp4: played to the end: [0-9]+ frames shown, [0-9]+ passed over' "$LOG.text" | head -1)
[ -n "$line" ] || fail "vplay did not play clip.mp4 to the end"
shown=$(echo "$line" | sed -E 's/.*: ([0-9]+) frames shown, ([0-9]+) passed over/\1/')
passed=$(echo "$line" | sed -E 's/.*: ([0-9]+) frames shown, ([0-9]+) passed over/\2/')
[ $((shown + passed)) -eq "$frames" ] || fail "vplay went through $((shown + passed)) frames, not the film's $frames ($line)"
[ "$shown" -ge $((frames / 2)) ] || fail "vplay showed fewer than half of the frames ($line)"
played=$(grep -aoE '\[vplay\] clip\.mp4: sound played: [0-9]+ samples' "$LOG.text" | head -1)
echo "$played" | grep -q "played: $samples samples" || fail "vplay sent other than the film's $samples samples ($played)"
step=$(grep -aoE '\[vplay\] clip\.mp4: in step with the sound: .*' "$LOG.text" | head -1)
[ -n "$step" ] || fail "vplay did not measure the film against its sound"
echo "$step" | python3 -I -c '
import re, sys
m = re.search(r"([0-9.]+) ms from it on average, ([0-9.]+) ms at most", sys.stdin.read())
sys.exit(0 if float(m.group(1)) < 40 and float(m.group(2)) < 40 else 1)
' || fail "clip.mp4 did not keep in step with its sound within 40 ms ($step)"
[ -s "$LOG.wav" ] || fail "QEMU wrote no sound"
python3 -I "$HERE/wav-tones.py" "$LOG.wav" > "$LOG.tones" 2>&1 || fail "the recording could not be read"
heard=$(python3 -I - "$LOG.tones" <<'PY'
import re, sys
tones = [tuple(map(int, m)) for m in re.findall(r"tone at \d+ ms: (\d+) ms, (\d+) Hz", open(sys.argv[1]).read())]
print(sum(ms for ms, hz in tones if abs(hz - 440) <= 22))
PY
)
[ "${heard:-0}" -ge 1600 ] || fail "the recording has 440 Hz for ${heard:-0} ms, not most of the film's 2 s"
echo "vplay-run: the run disk's vplay (signed in /bin) played films/clip.mp4: $shown frames shown, $passed passed over, $samples samples; ${step#*in step with the sound: }; the recording 440 Hz for $heard ms"
exit 0
