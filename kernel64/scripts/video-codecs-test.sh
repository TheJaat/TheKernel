#!/bin/sh
# video-codecs-test.sh - films on TheTaaJ (K236, k236-video-1 and -2):
# vplay, FFmpeg 9.1's own decoders (ports/ffmpeg), decodes films the
# host made, frame for frame as the host does, and plays them with their
# sound, the sound's clock the master.
#
# The films are made here, at test time, by the host's FFmpeg with x264
# and libvpx (tools/host-ffmpeg.sh; FFMPEG names another), from its
# testsrc2 pattern - nothing is downloaded or committed:
#   h264-high.mp4  640x360, 25 frames a second, 2 s: H.264 High profile
#                  (CABAC, 8x8 transforms, B-frames, 3 references), MP4
#   vp9.webm       640x360, 25 frames a second, 2 s: VP9 profile 0, WebM
#   h264-main.mkv  320x180, 1 s: H.264 Main profile with CAVLC, Matroska
#   speed.mp4, speed.webm   the first two's settings, 10 s, for the speed
#   screen.webm    640x360, 4 s of one colour, (40, 120, 220), VP9: shown
#                  in vplay's window, and found on QEMU's screen
# and with sound (k236-video-2), each a sine tone of its own:
#   sound-aac.mp4     640x360 H.264 High, 6 s, AAC 48 kHz stereo, 440 Hz
#   sound-opus.webm   320x180 VP9, 3 s, Opus 48 kHz stereo, 660 Hz
#   sound-vorbis.mkv  320x180 H.264 Main, 3 s, Vorbis 44.1 kHz stereo, 880 Hz
#   test-clip.avi     tools/make-test-avi.py's: 160x120 Motion JPEG (4:4:4,
#                     full range), 3 s, PCM 22050 Hz mono, 440 Hz - what
#                     `video` plays (video64-test), played by vplay too
#   seek.webm         320x180 VP9, 30 s, a keyframe a second, Opus, 550 Hz,
#                     and seek.srt beside it (k236-video-3): three cues
#   pause.mp4         320x180 H.264 Main, 4 s, AAC 48 kHz stereo, 1000 Hz
#                     (k236-video-3)
#   sound-heaac.mp4   320x180 H.264 Main, 1.2 s, HE-AAC v2 (SBR and PS)
#                     44.1 kHz stereo (K238, small-audio-1): FFmpeg's
#                     own AAC decoder does SBR and PS. No encoder here
#                     makes HE-AAC, so aac/testdata/he/ps.aac (fdk-aac's,
#                     m8-small-1's) is muxed as it is - its MP4 config
#                     says AAC-LC at 22.05 kHz, the SBR and PS found in
#                     the stream (implicit signalling, as most files)
# The host's FFmpeg says each film's frames' MD5s (`-f framemd5`, its own
# decoders; and for VP9 libvpx's decoder too, which must agree), and
# how fast it decodes the speed films with as many threads as the
# machine has CPUs (2).
#
# On TheTaaJ `vplay -c FILE` decodes each film and prints each frame's
# MD5, which must be the host's, frame for frame, and as many; `vplay
# -c -q` decodes the speed films and says how fast. The sound films'
# sound is decoded too: as many samples as the host's FFmpeg gives, and
# the same MD5 of them - or, for the floating-point decoders (AAC, Opus,
# Vorbis) when the guest's CPU takes other SIMD paths than the host's,
# the same peak within 2 and loudness (rms) within 0.5%.
#
# On x86_64, with QEMU's Intel HD Audio card writing what it plays to
# LOG.wav: `vplay h264-high.mp4` plays it in a window on the desktop, to
# the end, every frame shown or passed over by its time; `vplay
# screen.webm` plays while QEMU's screen is taken: its colour must be
# there, a 640x360 rectangle of it (within 12 a channel: the encoder's
# loss and YUV's rounding both ways). Then the four sound films play
# with their sound: each to its end, every frame shown or passed over,
# its sound all sent, the frames shown within 40 ms of the sound's clock
# (on average and at most), and the sound ending within 40 ms of the
# frames' time: the card's own drain, against the last frame's time,
# less the 60 ms the driver's drain waits for the codec's buffer. An
# underrun is said, not failed (the card's and the host's load). The
# recording must have each film's tone for most of its length
# (wav-tones.py). seek.webm plays, Right goes on ten
# seconds (to the keyframe at or before: between 1 s before and the
# target), Left back, space pauses and plays again, Escape stops; its
# subtitles (seek.srt, found by the film's name) are shown at their
# times, the first and, after Right, the one at ten seconds, and the
# progress bar shows after the key (k236-video-3).
#
# Pausing keeps the sound (k236-video-3): pause.mp4 is paused once its
# sound's clock is measured, and played again: the sound the audio
# service had queued and dropped is put back (said: "the sound kept:
# K ms"), nothing seeks, the first frame after it is the one after the
# paused time and within 40 ms of the clock, and the film plays to its
# end with every sample sent once (the film's count), in step as the
# others, and the recording holds its 1000 Hz for its 4 s, no more and
# no less (within 150 ms).
#
#   usage: video-codecs-test.sh ARCH IMAGE DISK LOG VPLAY
#
#   ARCH   x86_64 or aarch64 (no window: the check alone)
#   IMAGE  the ISO (x86_64) or the kernel image (aarch64)
#   DISK   the disk to make
#   VPLAY  the program (make vplay64 / vplay-aarch64)

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
VPLAY=$5
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}

fail() {
    echo "FAIL: $1 (log: $LOG$([ "$ARCH" = x86_64 ] && echo ", $LOG.wav, $LOG.tones"))"
    exit 1
}
keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}
said() {
    grep -aEq "$1" "$LOG.text" || fail "$2"
}

[ -x "$VPLAY" ] || fail "no $VPLAY: make vplay64 (or vplay-aarch64) first"
FFMPEG=$("$ROOT/tools/host-ffmpeg.sh") || fail "no FFmpeg on the host to make the films with"
WORK=$(cd "$(dirname "$LOG")" && pwd)/$(basename "$LOG").work
rm -rf "$WORK"
mkdir -p "$WORK"

# The films. -bitexact: no encoder's name in them, the same bytes from
# the same FFmpeg; one thread each for x264 and libvpx, for the same
# reason.
make_film() { # make_film NAME SECONDS SIZE CODEC-OPTIONS...
    film=$1 seconds=$2 size=$3
    shift 3
    "$FFMPEG" -nostdin -hide_banner -loglevel error -f lavfi -i "testsrc2=size=$size:rate=25:duration=$seconds" \
        -pix_fmt yuv420p -threads 1 "$@" -fflags +bitexact -flags:v +bitexact -y "$WORK/$film" \
        || fail "the host's FFmpeg could not make $film"
}
H264_HIGH="-c:v libx264 -profile:v high -preset medium -bf 3 -refs 3 -g 25 -x264-params threads=1"
VP9="-c:v libvpx-vp9 -profile:v 0 -b:v 600k -deadline good -cpu-used 4 -g 25 -row-mt 0"
# shellcheck disable=SC2086 # the options are words
{
    make_film h264-high.mp4 2 640x360 $H264_HIGH
    make_film vp9.webm 2 640x360 $VP9
    make_film h264-main.mkv 1 320x180 -c:v libx264 -profile:v main -coder 0 -bf 2 -g 25 -x264-params threads=1
    make_film speed.mp4 10 640x360 $H264_HIGH
    make_film speed.webm 10 640x360 $VP9
}
"$FFMPEG" -nostdin -hide_banner -loglevel error -f lavfi -i "color=c=0x2878dc:size=640x360:rate=25:duration=4" \
    -pix_fmt yuv420p -threads 1 $VP9 -fflags +bitexact -flags:v +bitexact -y "$WORK/screen.webm" \
    || fail "the host's FFmpeg could not make screen.webm"
# With sound: testsrc2 and a sine tone, FFmpeg's own AAC, Opus and
# Vorbis encoders (the last two its "experimental" ones: -strict -2).
sound_film() { # sound_film NAME SECONDS SIZE HZ RATE VIDEO-AND-SOUND-OPTIONS...
    film=$1 seconds=$2 size=$3 hz=$4 rate=$5
    shift 5
    "$FFMPEG" -nostdin -hide_banner -loglevel error -f lavfi -i "testsrc2=size=$size:rate=25:duration=$seconds" \
        -f lavfi -i "sine=frequency=$hz:sample_rate=$rate:duration=$seconds" \
        -pix_fmt yuv420p -threads 1 "$@" -ac 2 -fflags +bitexact -flags:v +bitexact -flags:a +bitexact -y "$WORK/$film" \
        || fail "the host's FFmpeg could not make $film"
}
# shellcheck disable=SC2086 # the options are words
{
    sound_film sound-aac.mp4 6 640x360 440 48000 $H264_HIGH -c:a aac -b:a 128k
    sound_film sound-opus.webm 3 320x180 660 48000 $VP9 -c:a opus -strict -2 -b:a 96k
    sound_film sound-vorbis.mkv 3 320x180 880 44100 -c:v libx264 -profile:v main -g 25 -x264-params threads=1 -c:a vorbis -strict -2
    sound_film seek.webm 30 320x180 550 48000 $VP9 -c:a opus -strict -2 -b:a 64k
    sound_film pause.mp4 4 320x180 1000 48000 -c:v libx264 -profile:v main -g 25 -x264-params threads=1 -c:a aac -b:a 128k
}
# seek.webm's subtitles: SubRip, CR LF, a tag, two lines in one cue.
printf '1\r\n00:00:00,000 --> 00:00:03,000\r\nFirst words\r\n\r\n2\r\n00:00:09,500 --> 00:00:13,000\r\n<i>After the seek</i>\r\nsecond line\r\n\r\n3\r\n00:00:20,000 --> 00:00:22,000\r\nNot reached\r\n' \
    > "$WORK/seek.srt"
"$FFMPEG" -nostdin -hide_banner -loglevel error -i "$WORK/pause.mp4" -map 0:a:0 -f s16le - > "$WORK/pause.mp4.pcm" \
    || fail "the host's FFmpeg could not decode pause.mp4's sound"
host_md5_count=$("$FFMPEG" -nostdin -hide_banner -loglevel error -i "$WORK/pause.mp4" -map 0:v:0 -fps_mode passthrough -f framemd5 - | grep -vc '^#')
python3 -I "$ROOT/tools/make-test-avi.py" "$WORK/test-clip.avi" > /dev/null || fail "tools/make-test-avi.py could not make test-clip.avi"
"$FFMPEG" -nostdin -hide_banner -loglevel error -f lavfi -i "testsrc2=size=320x180:rate=25:duration=2" -i "$ROOT/aac/testdata/he/ps.aac" \
    -map 0:v:0 -map 1:a:0 -pix_fmt yuv420p -threads 1 -c:v libx264 -profile:v main -g 25 -x264-params threads=1 -c:a copy -shortest \
    -fflags +bitexact -flags:v +bitexact -y "$WORK/sound-heaac.mp4" || fail "the host's FFmpeg could not make sound-heaac.mp4"
SOUND_FILMS="sound-aac.mp4 sound-opus.webm sound-vorbis.mkv test-clip.avi sound-heaac.mp4"

# The host's frames: MD5 by MD5, in decoding order (passthrough: no
# frame dropped or doubled to keep a rate).
host_md5() { # host_md5 FILM OUT [DECODER]
    film=$1 out=$2
    shift 2
    "$FFMPEG" -nostdin -hide_banner -loglevel error "$@" -i "$WORK/$film" -map 0:v:0 -fps_mode passthrough -f framemd5 - \
        | grep -v '^#' | sed -E 's/.*, *([0-9a-f]{32})$/\1/' > "$out" || fail "the host's FFmpeg could not decode $film"
    [ -s "$out" ] || fail "the host's FFmpeg decoded no frame of $film"
}
host_md5 h264-high.mp4 "$WORK/h264-high.mp4.want"
host_md5 vp9.webm "$WORK/vp9.webm.want"
host_md5 h264-main.mkv "$WORK/h264-main.mkv.want"
host_md5 vp9.webm "$WORK/vp9.webm.libvpx" -c:v libvpx-vp9
for film in $SOUND_FILMS; do
    host_md5 "$film" "$WORK/$film.want"
    # The host's sound, 16-bit as decoded: samples, MD5, peak, rms.
    "$FFMPEG" -nostdin -hide_banner -loglevel error -i "$WORK/$film" -map 0:a:0 -f s16le - > "$WORK/$film.pcm" \
        || fail "the host's FFmpeg could not decode $film's sound"
done
cmp -s "$WORK/vp9.webm.want" "$WORK/vp9.webm.libvpx" || fail "the host's FFmpeg and libvpx do not decode vp9.webm alike"
# The host's speed, 2 threads as the machine has 2 CPUs: frames over
# the real time -benchmark gives.
host_speed() { # host_speed FILM
    "$FFMPEG" -nostdin -hide_banner -benchmark -threads 2 -i "$WORK/$1" -map 0:v:0 -fps_mode passthrough -f null - 2>&1 \
        | python3 -I -c '
import re, sys
text = sys.stdin.read()
frames = int(re.findall(r"frame= *(\d+)", text)[-1])
rtime = float(re.search(r"rtime=([0-9.]+)s", text).group(1))
print(f"{frames} frames in {rtime * 1000:.0f} ms: {frames / rtime:.1f} frames a second")
' || echo "(not measured)"
}

put() {
    "$TFSTOOL" put "$DISK" "$1" "$2" > /dev/null || fail "cannot put $1 on the disk"
}
rm -f "$DISK"
"$TFSTOOL" mkfs "$DISK" 8192 > /dev/null && truncate -s 32M "$DISK" || fail "cannot make the disk"
"$TFSTOOL" mkdir "$DISK" bin > /dev/null || fail "cannot make /bin on the disk"
put bin/vplay "$VPLAY"
for film in h264-high.mp4 vp9.webm h264-main.mkv speed.mp4 speed.webm screen.webm $SOUND_FILMS seek.webm seek.srt pause.mp4; do
    put "$film" "$WORK/$film"
done

steps="$(keys 'vplay -c h264-high.mp4') ret ~~"
steps="$steps $(keys 'vplay -c vp9.webm') ret ~~"
steps="$steps $(keys 'vplay -c h264-main.mkv') ret ~~"
steps="$steps $(keys 'vplay -c -q speed.mp4') ret ~~"
steps="$steps $(keys 'vplay -c -q speed.webm') ret ~~"
for film in $SOUND_FILMS; do
    steps="$steps $(keys "vplay -c $film") ret ~~"
done
if [ "$ARCH" = x86_64 ]; then
    # `== end ==` first: the film's window, once open, takes the keys.
    steps="$steps $(keys 'echo == end ==') ret ~ $(keys 'vplay h264-high.mp4 &') ret see~~:h264-high.mp4:,played,to,the,end"
    # The screen taken twice once the first frame is shown, while
    # screen.webm plays its 4 s.
    steps="$steps $(keys 'vplay screen.webm &') ret see~~:screen.webm:,the,first,frame,shown"
    steps="$steps !screendump,$LOG.ppm !info,status !info,status !screendump,$LOG.2.ppm see~~:screen.webm:,played,to,the,end"
    # The sound films, one after another, each to its end.
    for film in $SOUND_FILMS; do
        steps="$steps $(keys "vplay $film &") ret see~~:$film:,played,to,the,end"
    done
    # Seeking: Right once the sound's clock is measured, Left once the
    # frame after it is shown; a pause; Escape.
    steps="$steps $(keys 'vplay seek.webm &') ret see~~:seek.webm:,the,sound's,clock right"
    steps="$steps next~~:seek.webm:,the,first,frame,after,the,seek left"
    steps="$steps next~~:seek.webm:,the,first,frame,after,the,seek spc next:seek.webm:,paused spc"
    steps="$steps next:seek.webm:,playing,again see:seek.webm:,the,first,frame,shown esc see:seek.webm:,stopped ~"
    # Pausing with the sound kept: paused once the clock is measured.
    steps="$steps $(keys 'vplay pause.mp4 &') ret see~~:pause.mp4:,the,sound's,clock spc next:pause.mp4:,paused,at"
    steps="$steps spc next:pause.mp4:,playing,again see~~:pause.mp4:,played,to,the,end ~"
else
    steps="$steps $(keys 'echo == end ==') ret ~"
fi

echo "Booting $ARCH to decode H.264 and VP9 films with vplay (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$steps" SLOTS=2 QEMU_ARGS="-smp 2 -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 300
else
    rm -f "$LOG.wav" "$LOG.tones"
    SOUND="-audiodev wav,id=snd0,path=$LOG.wav -device intel-hda -device hda-output,audiodev=snd0"
    DISK="$DISK" SMP=2 KEYS="$steps" QEMU_ARGS="$SOUND" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 300
fi

sed -e 's/\x1b\[[0-9;]*m//g' -e 's/\r$//' "$LOG" > "$LOG.text"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.text" && fail "the kernel stopped"
said '^== end ==$' "the steps did not all run"
said '\[vplay\] h264-high\.mp4: 640x360, h264 \(High\), 25\.00 frames a second, mov' "vplay did not read h264-high.mp4's stream as H.264 High at 640x360"
said '\[vplay\] vp9\.webm: 640x360, vp9 \(Profile 0\), 25\.00 frames a second, matroska' "vplay did not read vp9.webm's stream as VP9 profile 0"
said '\[vplay\] h264-main\.mkv: 320x180, h264 \(Main\), 25\.00 frames a second, matroska' "vplay did not read h264-main.mkv's stream as H.264 Main"
grep -a '\[vplay\].*broken packet' "$LOG.text" && fail "vplay found broken packets"

# Every frame's MD5, the host's, in order, and as many.
for film in h264-high.mp4 vp9.webm h264-main.mkv; do
    grep -aoE "\[vplay\] $film: frame [0-9]+ md5 [0-9a-f]{32}" "$LOG.text" | sed -E 's/.* md5 //' > "$WORK/$film.got"
    got=$(wc -l < "$WORK/$film.got")
    want=$(wc -l < "$WORK/$film.want")
    [ "$got" -eq "$want" ] || fail "vplay decoded $got frames of $film, the host $want"
    cmp -s "$WORK/$film.got" "$WORK/$film.want" || {
        frame=$(paste -d' ' "$WORK/$film.got" "$WORK/$film.want" | awk '$1 != $2 { print NR - 1; exit }')
        fail "frame $frame of $film is not the host's (all: $WORK/$film.got, $WORK/$film.want)"
    }
    echo "video-codecs: $film: all $got frames as the host's FFmpeg decodes them$([ "$film" = vp9.webm ] && echo ' (and libvpx)')"
done
# The sound films: their frames as above, and their sound as the host's.
for film in $SOUND_FILMS; do
    grep -aoE "\[vplay\] $film: frame [0-9]+ md5 [0-9a-f]{32}" "$LOG.text" | sed -E 's/.* md5 //' > "$WORK/$film.got"
    cmp -s "$WORK/$film.got" "$WORK/$film.want" \
        || fail "vplay's frames of $film are not the host's ($(wc -l < "$WORK/$film.got") of $(wc -l < "$WORK/$film.want"); $WORK/$film.got, $WORK/$film.want)"
    line=$(grep -aoE "\[vplay\] $film: sound decoded: [0-9]+ samples, md5 [0-9a-f]{32}, peak [0-9]+, rms [0-9.]+" "$LOG.text" | head -1)
    [ -n "$line" ] || fail "vplay did not decode $film's sound"
    verdict=$(python3 -I - "$WORK/$film.pcm" "$line" "$(case $film in *.avi) echo 1 ;; *) echo 2 ;; esac)" <<'PY'
import hashlib, re, struct, sys
data = open(sys.argv[1], "rb").read()
channels = int(sys.argv[3])
m = re.search(r"sound decoded: (\d+) samples, md5 ([0-9a-f]{32}), peak (\d+), rms ([0-9.]+)", sys.argv[2])
samples, md5, peak, rms = int(m.group(1)), m.group(2), int(m.group(3)), float(m.group(4))
values = struct.unpack("<%dh" % (len(data) // 2), data)
want_samples = len(values) // channels
want_peak = max(abs(v) for v in values)
want_rms = (sum(v * v for v in values) / len(values)) ** 0.5
if samples != want_samples:
    print(f"FAIL {samples} samples, the host {want_samples}")
elif md5 == hashlib.md5(data).hexdigest():
    print(f"{samples} samples, every one the host's")
elif abs(peak - want_peak) <= 2 and abs(rms - want_rms) <= want_rms * 0.005:
    print(f"{samples} samples as the host's; peak {peak} (host {want_peak}), rms {rms:.1f} (host {want_rms:.1f})")
else:
    print(f"FAIL peak {peak} rms {rms:.1f}, the host's {want_peak} and {want_rms:.1f}")
PY
)
    case $verdict in FAIL*|"") fail "$film's sound is not the host's: ${verdict#FAIL }" ;; esac
    echo "video-codecs: $film: all $(wc -l < "$WORK/$film.got") frames as the host's; its sound $verdict"
done
for film in speed.mp4 speed.webm; do
    line=$(grep -aoE "\[vplay\] $film: [0-9]+ frames, md5 of all [0-9a-f]{32}, decoded in [0-9]+ ms: [0-9.]+ frames a second" "$LOG.text" | head -1)
    [ -n "$line" ] || fail "vplay did not decode $film to its end"
    echo "$line" | grep -q ": 250 frames," || fail "vplay decoded $film's frames but not 250 of them ($line)"
    # The whole film's MD5: the host's frames' bytes, in order.
    want=$("$FFMPEG" -nostdin -hide_banner -loglevel error -i "$WORK/$film" -map 0:v:0 -fps_mode passthrough -f rawvideo - | md5sum | cut -d' ' -f1)
    echo "$line" | grep -q "md5 of all $want," || fail "vplay's frames of $film are not the host's (host $want; $line)"
    echo "video-codecs: $film on TheTaaJ ($ARCH, 2 CPUs): ${line#*: 250 frames, md5 of all * }; the host: $(host_speed "$film")"
done

if [ "$ARCH" = x86_64 ]; then
    said '\[vplay\] h264-high\.mp4: a window of 640x360' "vplay did not open its window"
    said '\[display\] window [0-9]+ "h264-high\.mp4" opened, 640x360' "the display did not open vplay's window at 640x360"
    line=$(grep -aoE '\[vplay\] h264-high\.mp4: played to the end: [0-9]+ frames shown, [0-9]+ passed over' "$LOG.text" | head -1)
    [ -n "$line" ] || fail "vplay did not play h264-high.mp4 to the end"
    shown=$(echo "$line" | sed -E 's/.*: ([0-9]+) frames shown, ([0-9]+) passed over/\1/')
    passed=$(echo "$line" | sed -E 's/.*: ([0-9]+) frames shown, ([0-9]+) passed over/\2/')
    [ "$shown" -ge 1 ] || fail "vplay showed none of the frames ($line)"
    [ $((shown + passed)) -eq 50 ] || fail "vplay went through $((shown + passed)) frames, not the film's 50 ($line)"
    echo "video-codecs: h264-high.mp4 played in a window: $shown frames shown, $passed passed over"
    said '\[vplay\] screen\.webm: played to the end: [0-9]+ frames shown' "vplay did not play screen.webm to the end"
    found=
    for screen in "$LOG.ppm" "$LOG.2.ppm"; do
        [ -s "$screen" ] || continue
        found=$(python3 -I - "$screen" <<'PY'
import sys
data = open(sys.argv[1], "rb").read()
# P6, width height, 255, then RGB.
fields, at = [], 0
while len(fields) < 4:
    while data[at:at + 1].isspace():
        at += 1
    if data[at:at + 1] == b"#":
        at = data.index(b"\n", at)
        continue
    end = at
    while not data[end:end + 1].isspace():
        end += 1
    fields.append(data[at:end])
    at = end
at += 1
assert fields[0] == b"P6" and fields[3] == b"255", fields
width, height = int(fields[1]), int(fields[2])
want = (40, 120, 220)
left, top, right, bottom, count = width, height, -1, -1, 0
for y in range(height):
    row = data[at + y * width * 3:at + (y + 1) * width * 3]
    for x in range(width):
        r, g, b = row[3 * x], row[3 * x + 1], row[3 * x + 2]
        if abs(r - want[0]) <= 12 and abs(g - want[1]) <= 12 and abs(b - want[2]) <= 12:
            count += 1
            left, right = min(left, x), max(right, x)
            top, bottom = min(top, y), max(bottom, y)
w, h = right - left + 1, bottom - top + 1
if count >= 640 * 360 * 98 // 100 and 636 <= w <= 644 and 356 <= h <= 364:
    print(f"{count} pixels of the film's colour, {w}x{h} at ({left}, {top})")
PY
)
        [ -n "$found" ] && break
    done
    [ -n "$found" ] || fail "screen.webm's colour is not on the screen as a 640x360 rectangle ($LOG.ppm, $LOG.2.ppm)"
    echo "video-codecs: screen.webm on QEMU's screen: $found"

    # The sound films played with their sound, in step.
    grep -aE '\[vplay\].*(no sound card|would not start|refused the sound)' "$LOG.text" && fail "vplay played without sound"
    for film in $SOUND_FILMS; do
        frames=$(wc -l < "$WORK/$film.want")
        said "\[vplay\] $film: sound: " "vplay found no sound in $film"
        # HE-AAC: the rate and channels SBR and PS make, not the config's:
        # said at the start, or once its first frame is decoded (vplay's
        # "as decoded" line, small-audio-1).
        [ "$film" = sound-heaac.mp4 ] && said '\[vplay\] sound-heaac\.mp4: sound: (aac, )?44100 Hz, 2 channel' "vplay did not take sound-heaac.mp4's sound as 44.1 kHz stereo (SBR and PS)"
        said "\[vplay\] $film: the sound's clock: [0-9.]+ ms ahead of the ear" "vplay's sound clock was not measured for $film"
        line=$(grep -aoE "\[vplay\] $film: played to the end: [0-9]+ frames shown, [0-9]+ passed over" "$LOG.text" | head -1)
        [ -n "$line" ] || fail "vplay did not play $film to the end"
        shown=$(echo "$line" | sed -E 's/.*: ([0-9]+) frames shown, ([0-9]+) passed over/\1/')
        passed=$(echo "$line" | sed -E 's/.*: ([0-9]+) frames shown, ([0-9]+) passed over/\2/')
        [ $((shown + passed)) -eq "$frames" ] || fail "vplay went through $((shown + passed)) frames of $film, not its $frames ($line)"
        [ "$shown" -ge $((frames / 2)) ] || fail "vplay showed fewer than half of $film's frames ($line)"
        samples=$(($(wc -c < "$WORK/$film.pcm") / 2 / $(case $film in *.avi) echo 1 ;; *) echo 2 ;; esac)))
        played=$(grep -aoE "\[vplay\] $film: sound played: [0-9]+ samples \([0-9]+ ms\) at [0-9]+ Hz, [a-z]+ underrun" "$LOG.text" | head -1)
        [ -n "$played" ] || fail "vplay did not say that $film's sound was played"
        echo "$played" | grep -q "played: $samples samples" || fail "vplay sent other than $film's $samples samples ($played)"
        # An underrun is the card's (K239's driver and mixer) and this
        # host's load, not the film's: said, not failed.
        echo "$played" | grep -q ", no underrun" || echo "video-codecs: $film: the card ran dry (an underrun) while it played"
        step=$(grep -aoE "\[vplay\] $film: in step with the sound: .*" "$LOG.text" | head -1)
        [ -n "$step" ] || fail "vplay did not measure $film against its sound"
        echo "$step" | python3 -I -c '
import re, sys
m = re.search(r"([0-9.]+) ms from it on average, ([0-9.]+) ms at most \((\d+) frames\); the sound ended (-?[0-9.]+) ms", sys.stdin.read())
average, most, ended = float(m.group(1)), float(m.group(2)), float(m.group(4))
# The drain is answered once the codec'"'"'s buffer has played out after
# the ring (user/src/bin/audio.rs: CODEC_BUFFER, 8192 bytes - 43 ms of
# 16-bit stereo at 48 kHz, waited as 6 ticks, 60 ms): the sound ended
# within 40 ms of the frames'"'"' time if the drain came within 40 ms of
# that wait.
sys.exit(0 if average < 40 and most < 40 and -40 < ended < 40 + 60 else 1)
' || fail "$film did not keep in step with its sound within 40 ms ($step)"
        echo "video-codecs: $film played with its sound: $shown frames shown, $passed passed over; ${step#*in step with the sound: }"
    done
    # The recording: each film's tone, for most of its length.
    [ -s "$LOG.wav" ] || fail "QEMU wrote no sound"
    python3 -I "$HERE/wav-tones.py" "$LOG.wav" > "$LOG.tones" 2>&1 || fail "the recording could not be read"
    python3 -I - "$LOG.tones" <<'PY' || fail "the recording does not have every film's tone for most of its length (see $LOG.tones)"
import re, sys
tones = [tuple(map(int, m)) for m in re.findall(r"tone at \d+ ms: (\d+) ms, (\d+) Hz", open(sys.argv[1]).read())]
# 440 Hz: sound-aac.mp4's 6 s and test-clip.avi's 3 s; 660, 880: 3 s each;
# 1000 Hz: pause.mp4's 4 s, paused once (checked closer below).
want = {440: 7200, 660: 2400, 880: 2400, 1000: 3200}
heard = {hz: sum(ms for ms, h in tones if abs(h - hz) <= hz * 0.05) for hz in want}
print("heard:", ", ".join(f"{hz} Hz {heard[hz]} ms" for hz in want))
sys.exit(0 if all(heard[hz] >= want[hz] for hz in want) else 1)
PY
    echo "video-codecs: the recording: $(python3 -I - "$LOG.tones" <<'PY'
import re, sys
tones = [tuple(map(int, m)) for m in re.findall(r"tone at \d+ ms: (\d+) ms, (\d+) Hz", open(sys.argv[1]).read())]
print(", ".join(f"{hz} Hz for {sum(ms for ms, h in tones if abs(h - hz) <= hz * 0.05)} ms" for hz in (440, 660, 880, 1000)))
PY
)"

    # Seeking, pausing, stopping.
    to=$(grep -aoE '\[vplay\] seek\.webm: to [0-9]+ ms' "$LOG.text" | sed -E 's/.* to ([0-9]+) ms/\1/')
    at=$(grep -aoE '\[vplay\] seek\.webm: the first frame after the seek: [0-9]+ ms' "$LOG.text" | sed -E 's/.*: ([0-9]+) ms/\1/')
    [ "$(echo "$to" | wc -w)" -eq 2 ] && [ "$(echo "$at" | wc -w)" -eq 2 ] || fail "vplay did not go on and back in seek.webm (to: $to; at: $at)"
    set -- $to
    right=$1 left=$2
    set -- $at
    right_at=$1 left_at=$2
    [ "$right" -ge 10000 ] && [ "$right" -le 13000 ] || fail "Right went to $right ms, not ten seconds on"
    [ "$right_at" -le "$right" ] && [ "$right_at" -gt $((right - 1000)) ] || fail "Right's first frame was at $right_at ms, not the keyframe at or before $right"
    [ "$left" -ge $((right_at - 10000 - 200)) ] && [ "$left" -le $((right_at - 10000 + 3000)) ] || fail "Left went to $left ms, not ten seconds back from $right_at"
    [ "$left_at" -le "$left" ] && [ "$left_at" -gt $((left - 1000)) ] || fail "Left's first frame was at $left_at ms, not the keyframe at or before $left"
    said '\[vplay\] seek\.webm: paused at [0-9]+ ms' "vplay did not pause seek.webm"
    said '\[vplay\] seek\.webm: playing again' "vplay did not play seek.webm again"
    said '\[vplay\] seek\.webm: stopped: ' "Escape did not stop seek.webm"
    echo "video-codecs: seek.webm: Right to $right ms (from the keyframe at $right_at ms), Left to $left ms (from $left_at ms), paused, played again, stopped"

    # Its subtitles and the bar (k236-video-3).
    said '\[vplay\] seek\.webm: subtitles: 3 cue\(s\) from seek\.srt' "vplay did not read seek.srt's 3 cues"
    said '\[vplay\] seek\.webm: subtitle 1 shown at [0-9]+ ms: First words$' "vplay did not show seek.srt's first cue"
    line=$(grep -aoE '\[vplay\] seek\.webm: subtitle 2 shown at [0-9]+ ms: .*' "$LOG.text" | head -1)
    shown_at=$(echo "$line" | sed -E 's/.* at ([0-9]+) ms: .*/\1/')
    [ -n "$line" ] && [ "$shown_at" -ge 9500 ] && [ "$shown_at" -lt 13000 ] || fail "vplay did not show seek.srt's second cue in its time after Right ($line)"
    echo "$line" | grep -q ': After the seek$' || fail "the second cue's tags were not left out ($line)"
    grep -aq '\[vplay\] seek\.webm: subtitle 3 shown' "$LOG.text" && fail "vplay showed a cue whose time never came"
    said '\[vplay\] seek\.webm: the bar shown at 0:1[0-3] of 0:30 \([0-9]+ of [0-9]+ pixels\)' "the bar did not show ten seconds in after Right"
    echo "video-codecs: seek.webm: subtitles 1 and 2 shown at their times (2 at $shown_at ms, after Right), the bar after the key"

    # Pausing with the sound kept.
    frames=$host_md5_count
    line=$(grep -aoE '\[vplay\] pause\.mp4: paused at [0-9]+ ms \(the sound kept: [0-9]+ ms queued' "$LOG.text" | head -1)
    [ -n "$line" ] || fail "pausing pause.mp4 did not keep its sound"
    paused=$(echo "$line" | sed -E 's/.*paused at ([0-9]+) ms.*/\1/')
    kept=$(echo "$line" | sed -E 's/.*kept: ([0-9]+) ms.*/\1/')
    [ "$kept" -ge 100 ] || fail "pause.mp4's pause kept only $kept ms of sound: the service's queue is about 400 ms"
    said "\[vplay\] pause\.mp4: playing again from $paused ms" "pause.mp4 did not play again from where it paused"
    grep -aE '\[vplay\] pause\.mp4: (the first frame after the seek|to [0-9]+ ms|cannot go)' "$LOG.text" && fail "pause.mp4 sought on playing again"
    line=$(grep -aoE '\[vplay\] pause\.mp4: the first frame after the pause: [0-9]+ ms, -?[0-9.]+ ms from the clock' "$LOG.text" | head -1)
    [ -n "$line" ] || fail "vplay did not say pause.mp4's first frame after the pause"
    echo "$line" | python3 -I -c '
import re, sys
paused = float(sys.argv[1])
m = re.search(r"pause: (\d+) ms, (-?[0-9.]+) ms from", sys.stdin.read())
pts, late = float(m.group(1)), float(m.group(2))
sys.exit(0 if paused - 40 <= pts <= paused + 80 and abs(late) < 40 else 1)
' "$paused" || fail "pause.mp4's first frame after the pause is not the next one, in step ($line; paused at $paused ms)"
    line=$(grep -aoE '\[vplay\] pause\.mp4: played to the end: [0-9]+ frames shown, [0-9]+ passed over' "$LOG.text" | head -1)
    [ -n "$line" ] || fail "vplay did not play pause.mp4 to the end after the pause"
    shown=$(echo "$line" | sed -E 's/.*: ([0-9]+) frames shown, ([0-9]+) passed over/\1/')
    passed=$(echo "$line" | sed -E 's/.*: ([0-9]+) frames shown, ([0-9]+) passed over/\2/')
    [ $((shown + passed)) -eq "$frames" ] || fail "vplay went through $((shown + passed)) frames of pause.mp4, not its $frames ($line)"
    samples=$(($(wc -c < "$WORK/pause.mp4.pcm") / 4))
    played=$(grep -aoE '\[vplay\] pause\.mp4: sound played: [0-9]+ samples' "$LOG.text" | head -1)
    echo "$played" | grep -q "played: $samples samples" || fail "pause.mp4's sound was not sent once each: $played, the film $samples"
    step=$(grep -aoE '\[vplay\] pause\.mp4: in step with the sound: .*' "$LOG.text" | head -1)
    echo "$step" | python3 -I -c '
import re, sys
m = re.search(r"([0-9.]+) ms from it on average, ([0-9.]+) ms at most \((\d+) frames\); the sound ended (-?[0-9.]+) ms", sys.stdin.read())
sys.exit(0 if m and float(m.group(1)) < 40 and float(m.group(2)) < 40 and -40 < float(m.group(4)) < 40 + 60 else 1)
' || fail "pause.mp4 did not keep in step with its sound after the pause ($step)"
    # Cut where the pitch changes (wav-tones.py's `apart`): QEMU records
    # only while a stream runs, so seek.webm's last sound, stopped by
    # Escape, and pause.mp4's first can join into one run of mixed pitch.
    python3 -I "$HERE/wav-tones.py" "$LOG.wav" apart > "$LOG.tones-apart" 2>&1 || fail "the recording could not be read"
    heard=$(python3 -I - "$LOG.tones-apart" <<'PY'
import re, sys
tones = [tuple(map(int, m)) for m in re.findall(r"tone at \d+ ms: (\d+) ms, (\d+) Hz", open(sys.argv[1]).read())]
print(sum(ms for ms, hz in tones if abs(hz - 1000) <= 50))
PY
)
    [ "$heard" -ge 3850 ] && [ "$heard" -le 4150 ] || fail "the recording has pause.mp4's 1000 Hz for $heard ms, not its 4 s: sound lost or played twice across the pause"
    echo "video-codecs: pause.mp4: paused at $paused ms, $kept ms of queued sound kept and played first, no seek; $shown frames shown, $passed passed over; $samples samples sent once; 1000 Hz for $heard ms; ${step#*in step with the sound: }"
fi
exit 0
