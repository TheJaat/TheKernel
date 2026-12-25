#!/bin/sh
# video-codecs-test.sh - H.264 and VP9 films on TheTaaJ (K236,
# k236-video-1): vplay, FFmpeg 9.1's own decoders (ports/ffmpeg),
# decodes films the host made, frame for frame as the host does.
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
# The host's FFmpeg says each film's frames' MD5s (`-f framemd5`, its own
# decoders; and for VP9 libvpx's decoder too, which must agree), and
# how fast it decodes the speed films with as many threads as the
# machine has CPUs (2).
#
# On TheTaaJ `vplay -c FILE` decodes each film and prints each frame's
# MD5, which must be the host's, frame for frame, and as many; `vplay
# -c -q` decodes the speed films and says how fast. On x86_64 `vplay
# h264-high.mp4` then plays it in a window on the desktop, to the end,
# every frame shown or passed over by its time; and `vplay screen.webm`
# plays while QEMU's screen is taken: its colour must be there, a
# 640x360 rectangle of it (within 12 a channel: the encoder's loss and
# YUV's rounding both ways).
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
    echo "FAIL: $1 (log: $LOG)"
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
for film in h264-high.mp4 vp9.webm h264-main.mkv speed.mp4 speed.webm screen.webm; do
    put "$film" "$WORK/$film"
done

steps="$(keys 'vplay -c h264-high.mp4') ret ~~"
steps="$steps $(keys 'vplay -c vp9.webm') ret ~~"
steps="$steps $(keys 'vplay -c h264-main.mkv') ret ~~"
steps="$steps $(keys 'vplay -c -q speed.mp4') ret ~~"
steps="$steps $(keys 'vplay -c -q speed.webm') ret ~~"
if [ "$ARCH" = x86_64 ]; then
    # `== end ==` first: the film's window, once open, takes the keys.
    steps="$steps $(keys 'echo == end ==') ret ~ $(keys 'vplay h264-high.mp4 &') ret see~~:h264-high.mp4:,played,to,the,end"
    # The screen taken twice once the first frame is shown, while
    # screen.webm plays its 4 s.
    steps="$steps $(keys 'vplay screen.webm &') ret see~~:screen.webm:,the,first,frame,shown"
    steps="$steps !screendump,$LOG.ppm !info,status !info,status !screendump,$LOG.2.ppm see~~:screen.webm:,played,to,the,end ~"
else
    steps="$steps $(keys 'echo == end ==') ret ~"
fi

echo "Booting $ARCH to decode H.264 and VP9 films with vplay (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$steps" SLOTS=2 QEMU_ARGS="-smp 2 -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 300
else
    DISK="$DISK" SMP=2 KEYS="$steps" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 180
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
fi
exit 0
