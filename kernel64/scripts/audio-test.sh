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
# K47's audio service: programs reach `mixer`, which mixes them for the
# driver. Two at once, on one line: `beep 440 3000 &` in the background, and
# while it plays `beep 1000 300`. The recording's fourth tone is 3 s long, and
# for about 300 ms of it both frequencies are in it (mixed-tones.py).
#
# K48's microphone: a second codec, QEMU's `hda-micro` (a speaker and a
# microphone), whose sound comes from QEMU's "none" audio - silence, at
# the real rate. `record` takes 500 ms of it to a file, `play` plays
# that file back, and the file is read off the disk and checked here:
# its header, its length to the byte, and that it is silence.
#
# K83's idle power: left alone 5 s, the driver puts the card in D3hot
# (if its PCI function has power management) and the first beep wakes
# it - D0, set up again - and everything after plays as before.
#
# K238's FLAC: `play tone.flac`, a file made by the reference encoder
# (flac/testdata, tools/flac-fixtures.py) - 24 bits, stereo, 300 ms of
# 612.5 Hz - decoded on TheTaaJ, and found in the recording.
#
# K237's volume: `volume 70` and the WAV file played again - its tone in
# the recording at 49% of the first time's peak (70% is 0.7 squared of
# the power, hda::mix::gain); then `volume mute` and once more -
# played, its bytes sent, but silent, so no tone in the recording.
#
# K238's Opus, last (k238-2; MaK-WSL's 299: after every other sound, so
# none moves): the media player closed (Alt+F4: its window had the keys)
# and `play tone.opus` - one second of 880 Hz made by the reference
# encoder (opus/testdata, tools/opus-tone.py), decoded on TheTaaJ, its
# pre-skip and end trimmed: 48000 samples, found in the recording.
# Then Vorbis (k238-3): `play tone.ogg`, half a second of 660 Hz at 48
# kHz from libvorbisenc (vorbis/testdata, vorbis/tools/vorbis-tone.py),
# 24000 samples. Then MP3 (k238-3): `play tone.mp3`, half a second of
# 523 Hz at 48 kHz from LAME with an ID3v2 tag first (mp3/testdata,
# mp3/tools/mp3-tone.py), 24000 samples once LAME's delay and padding
# are trimmed. Then HE-AAC v2 (K238, m8-small-1): `play tone.aac`, the
# aac crate's PS vector (aac/testdata/he/ps.aac, fdk-aac's encoder, a
# mono core with SBR and parametric stereo), played as two channels at
# twice the core's rate and said to be HE-AAC v2.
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
# The same tone in two of the other encodings play reads (K48's rest,
# the wav crate): mu-law (each sample the code whose G.711 value is
# nearest 8192) and 64-bit float (0.25), in extensible "fmt " chunks -
# heard below as loud as the 16-bit file.
python3 -I - "$LOG.tone-mu.wav" "$LOG.tone-float.wav" <<'PY' || fail "cannot make the mu-law and float WAV files"
import struct, sys
rate, frames = 22050, 22050 // 4
def mulaw(code):
    u = ~code & 0xFF
    m = (((u & 0x0F) << 3) + 0x84) << ((u & 0x70) >> 4)
    return 0x84 - m if u & 0x80 else m - 0x84
up = min(range(256), key=lambda c: abs(mulaw(c) - 8192))
down = min(range(256), key=lambda c: abs(mulaw(c) + 8192))
def wav(path, tag, bits, samples):
    guid = struct.pack("<H", tag) + bytes([0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xAA, 0, 0x38, 0x9B, 0x71])
    fmt = struct.pack("<HHIIHHHHI", 0xFFFE, 1, rate, rate * bits // 8, bits // 8, bits, 22, bits, 4) + guid
    chunks = b"fmt " + struct.pack("<I", len(fmt)) + fmt + b"data" + struct.pack("<I", len(samples)) + samples
    open(path, "wb").write(b"RIFF" + struct.pack("<I", 4 + len(chunks)) + b"WAVE" + chunks)
high = [(n // 15) % 2 == 0 for n in range(frames)]
wav(sys.argv[1], 7, 8, bytes(up if h else down for h in high))
wav(sys.argv[2], 3, 64, b"".join(struct.pack("<d", 0.25 if h else -0.25) for h in high))
PY
"$TFSTOOL" put "$DISK" tone-mu.wav "$LOG.tone-mu.wav" > /dev/null || fail "cannot put the mu-law WAV file on the disk"
"$TFSTOOL" put "$DISK" tone-float.wav "$LOG.tone-float.wav" > /dev/null || fail "cannot put the float WAV file on the disk"
"$TFSTOOL" put "$DISK" tone.flac "$ROOT/flac/testdata/tone24.flac" > /dev/null || fail "cannot put the FLAC file on the disk"
"$TFSTOOL" put "$DISK" tone.opus "$ROOT/opus/testdata/tone.opus" > /dev/null || fail "cannot put the Opus file on the disk"
"$TFSTOOL" put "$DISK" tone.ogg "$ROOT/vorbis/testdata/tone660.ogg" > /dev/null || fail "cannot put the Vorbis file on the disk"
"$TFSTOOL" put "$DISK" tone.mp3 "$ROOT/mp3/testdata/tone523.mp3" > /dev/null || fail "cannot put the MP3 file on the disk"
"$TFSTOOL" put "$DISK" tone.aac "$ROOT/aac/testdata/he/ps.aac" > /dev/null || fail "cannot put the HE-AAC file on the disk"
rm -f "$LOG.wav" "$LOG.tones"
# "~~": a line that takes a while (the tone, then its draining).
# The two beeps at once are one line, `beep 440 3000 & beep 1000 300`:
# typed as two, the second line's 14 keys - each sent through QEMU's
# monitor and waited on - took most of the 3 s, and on a busy night all
# of it; the second beep then started after the first had ended, played
# alone, and nothing was mixed ("88200 52920 44096 529200 52920 88200",
# trace-read's night test, 2026-12-06, twice).
# First the card left idle for 5 s (K83, devpower-1): its driver puts
# it in D3hot - or says it has no power management - and the first beep
# wakes it.
typed="see~~:[audio],idle $(keys 'beep') ret ~~ $(keys 'beep 1000 300') ret ~~ $(keys 'play tone.wav') ret ~~ $(keys 'beep 5') ret ~ $(keys 'play welcome') ret ~ $(keys 'beep 440 3000 & beep 1000 300') ret ~~ see~~:for,3000,ms $(keys 'record mic.wav 500') ret ~~ $(keys 'play mic.wav') ret ~~ $(keys 'record x.wav 0') ret ~ $(keys 'record deep.wav 300 22050 1 24') ret ~~ $(keys 'record -n -e quiet.wav 300') ret ~~ $(keys 'play tone.flac') ret ~~ $(keys 'volume 70') ret ~ $(keys 'play tone.wav') ret ~~ $(keys 'volume mute') ret ~ $(keys 'play tone.wav') ret ~~ $(keys 'volume') ret ~ $(keys 'volume unmute') ret ~ $(keys 'volume 100') ret ~ $(keys 'play tone-mu.wav') ret ~~ $(keys 'play tone-float.wav') ret ~~ $(keys 'echo == end ==') ret ~ $(keys 'player tone.wav &') ret see~~:played,to,the,end ~ alt-f4 see~~:[player],closed ~ $(keys 'play tone.opus') ret see~~:play:,tone.opus: ~ $(keys 'play tone.ogg') ret see~~:play:,tone.ogg: ~ $(keys 'play tone.mp3') ret see~~:play:,tone.mp3: ~ $(keys 'play tone.aac') ret see~~:play:,tone.aac: ~ $(keys 'soundlag') ret see~~:soundlag:,the,last ~"

echo "Booting x86_64 with an Intel HD Audio card, its sound written to $LOG.wav (log: $LOG)..."
SOUND="-audiodev wav,id=snd0,path=$LOG.wav -audiodev none,id=mic0 -device intel-hda -device hda-output,audiodev=snd0 -device hda-micro,audiodev=mic0"
KEYS="$typed" DISK="$DISK" QEMU_ARGS="$SOUND" SMP=2 "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 90

tr -d '\r' < "$LOG" > "$LOG.text"
logged() { # logged PATTERN WHY
    grep -aEq "$1" "$LOG.text" || fail "$2"
}
grep -aq '^== end ==$' "$LOG.text" || fail "the steps did not all run"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.text" && fail "the kernel stopped"
logged '^\[audio\] [0-9a-f:.]+ [0-9a-f]{4}:[0-9a-f]{4}: registers 0x[0-9a-f]+\+0x[0-9a-f]+ \(BAR 0\), 136 KiB DMA' \
    "audio was not given the controller's registers and 136 KiB of DMA memory"
# The codec's vendor:device id and the quirk table's name for it (K241:
# QEMU's codecs are its first entries), and the DAC's largest sample
# (K242: QEMU's take 16 bits only).
logged '^\[audio\] Intel HD Audio 1\.0: codec 0 \(1af4:00[0-9a-f]{2}, QEMU hda-output[^)]*\), DAC [0-9]+ \(16-bit\) to pin [0-9]+, a ring of 64 KiB; in: codec 1, pin [0-9]+ to ADC [0-9]+$' \
    "audio did not find the first codec's way out and the second's way in"
# The mixer asked for 32-bit samples first; the DAC takes 16 only, so
# the driver said no and was started at 16 (K242).
logged '\[audio\] playing: 48000 Hz, 2 channel\(s\), 16-bit' "the driver did not start a stream"
# Idle power (K83): asleep and woken, or said it cannot sleep.
if grep -aq '\[audio\] idle for 5 s: the card is in D3hot' "$LOG.text"; then
    logged '\[pci\] [0-9a-f:.]+: D0 -> D3, for its driver' "the kernel did not put the card in D3hot"
    logged '\[audio\] asked something: the card is in D0 again, set up anew' "the first request did not wake the card"
    logged '\[pci\] [0-9a-f:.]+: D3 -> D0, for its driver' "the kernel did not bring the card back to D0"
else
    logged '\[audio\] idle, and the card has no power state to go to' "the idle card was neither put to sleep nor said to have no power management"
fi
logged '^beep: 440 Hz for 500 ms, played$' "beep (440 Hz, 500 ms) did not finish"
logged '^beep: 1000 Hz for 300 ms, played$' "beep 1000 300 did not finish"
# What the driver played, sound by sound - the mixer's 48 kHz stereo
# (K242), 16 bits, 4 bytes a frame, to the byte: 500 ms (96000), 300 ms
# (57600), the file's 5512 frames at 22.05 kHz made 11999 (47996: the
# resampler gives ceil(N * 48000 / 22050) frames), the two beeps mixed
# - as long as the 3 s one (576000) - and the 500 ms recording played
# back (96000), the FLAC file (57600), then the WAV file twice more at
# other volumes (K237: 47996 each - a muted stream is still played,
# silent), and the same tone as mu-law and as 64-bit float (47996 each:
# both the 16-bit file's 5512 frames at 22.05 kHz), and the file again
# from the media player (K236: its window takes the keys; 47996), and
# the Opus file (k238-2: 48000 frames at 48 kHz, 192000), the Vorbis
# file and the MP3 file (k238-3: 24000 frames at 48 kHz, 96000 each),
# and last the HE-AAC v2 file (K238, m8-small-1: 26 frames of 2048 at
# 44.1 kHz, 53248, resampled to ceil(53248 * 48000 / 44100) = 57958
# frames, 231832 bytes).
# More would be silence the mixer put in.
# Anywhere in a line, not only at its start: the driver's line can come
# while the test is still typing, after the echo of what it typed
# ("000 300[audio] played 529200 bytes", the night test of 2026-12-04).
played=$(grep -aoE '\[audio\] played [0-9]+ bytes' "$LOG.text" | grep -aEo '[0-9]+' | tr '\n' ' ')
[ "$played" = "96000 57600 47996 576000 96000 57600 47996 47996 47996 47996 47996 192000 96000 96000 231832 " ] || fail "the driver played $played bytes, not 96000 57600 47996 576000 96000 57600 47996 47996 47996 47996 47996 192000 96000 96000 231832"
# K239: how far ahead of the card each sound was as it was fed. Before
# K239 it was 66 to 83 ms on average; sound-3 made the lead 20 ms,
# k239-lead-1 10, longer only after underruns (10 ms each, 100 ms at
# most - a loaded machine under TCG may need them; 5 s steady steps it
# back). All fifteen said (the media player's, the Opus, Vorbis, MP3 and HE-AAC files' too); none past 100 ms; one at 30 or less.
# Each line ends with the longest the lead was ("at most N ms").
# And `soundlag` (k239-lead-1) says LATENCY: the last sound's lead and
# underruns, as the driver keeps them.
leads=$(grep -aoE 'ahead of the card [0-9]+ to [0-9]+ ms, [0-9]+ on average; lead [0-9]+ ms, [0-9]+ underrun\(s\), at most [0-9]+ ms' "$LOG.text")
[ "$(printf '%s\n' "$leads" | grep -c .)" = 15 ] || fail "the driver did not say how far ahead of the card each sound was"
printf '%s\n' "$leads" | awk '{ if ($9 > 100) bad = 1; if ($9 <= 30) quick = 1 } END { exit !(quick && !bad) }' \
    || fail "the sound was too far ahead of the card: $(printf '%s\n' "$leads" | awk '{ printf "%s ", $9 }')ms on average"
AHEAD=$(printf '%s\n' "$leads" | awk '{ printf "%s%s", sep, $9; sep = "/" }')
logged '^play: tone\.mp3: 500 ms at 48000 Hz, 1 channel\(s\), MP3, played$' "play did not play the MP3 file (after its ID3 tag, gapless)"
logged '^play: tone\.aac: [1-9][0-9]* ms at 44100 Hz, 2 channel\(s\), HE-AAC v2, played$' "play did not play the HE-AAC v2 file (SBR and PS, K238)"
# The HE-AAC file was the last sound: soundlag says its lead (10 ms or more,
# 100 at most) and its underruns, and how far ahead of the card it was.
logged 'soundlag: the last sound: lead [0-9]+\.[0-9] ms \(at most [0-9]+\.[0-9] ms\), [0-9]+ underrun\(s\); ahead of the card [0-9]+\.[0-9] ms to [0-9]+\.[0-9] ms, [0-9]+\.[0-9] ms on average, over [0-9]+ piece\(s\)' "soundlag did not say the last sound's lead and underruns"
logged '^play: tone\.ogg: 500 ms at 48000 Hz, 1 channel\(s\), Vorbis, played$' "play did not play the Vorbis file"
logged '^play: tone\.opus: 1000 ms at 48000 Hz, 1 channel\(s\), Opus, played$' "play did not play the Opus file"
logged '^play: tone\.flac: 300 ms at 44100 Hz, 2 channel\(s\), 24-bit FLAC, played$' "play did not play the FLAC file"
logged '^play: tone\.wav: 250 ms at 22050 Hz, 1 channel\(s\), played$' "play did not play the WAV file"
logged '^play: tone-mu\.wav: 250 ms at 22050 Hz, 1 channel\(s\), mu-law, played$' "play did not play the mu-law WAV file"
logged '^play: tone-float\.wav: 250 ms at 22050 Hz, 1 channel\(s\), 64-bit float, played$' "play did not play the float WAV file"
logged '^\[mixer\] 48000 Hz stereo, 24-bit, up to 15 streams at once$' "the audio service did not start"
# The 24-bit FLAC file went to the mixer as 24 bits (K242).
logged '^\[mixer\] stream [0-9]+: 44100 Hz, 2 channel\(s\), 24-bit$' "the FLAC file was not played at 24 bits"
logged '^\[mixer\] stream [0-9]+: 22050 Hz, 1 channel\(s\)$' "the audio service did not take the file's rate"
logged '^\[mixer\] stream [0-9]+: 44100 Hz, 2 channel\(s\), with others playing$' "the second beep was not mixed with the first"
logged '^beep: 440 Hz for 3000 ms, played$' "the background beep did not finish"
# The driver plays the mixer's stream: 48 kHz stereo, whatever the
# programs' rates.
grep -aE '\[audio\] playing: ' "$LOG.text" | grep -avq '48000 Hz, 2 channel' && fail "the driver was started at another rate than the mixer's"
logged '^beep: 20 to 20000 Hz, for 1 to 10000 ms$' "beep took 5 Hz"
logged '^play: welcome: not a WAV file$' "play did not refuse a text file"
logged '\[audio\] recording: 22050 Hz, 1 channel\(s\)' "the driver did not start recording"
# sound-7: 24 bits asked for. QEMU's micro codec's ADC says 16 only
# (SUPPORTED_PCM), so the driver refuses 24 and record falls back to 16,
# says so, and records as before. (A card whose ADC takes 24 would give
# "..., 24-bit, 19845 bytes": three bytes a sample.)
logged '^record: the card records 16 bits at most - recording 16$' "record did not fall back to 16 bits on a 16-bit card"
logged '^record: deep\.wav: 300 ms at 22050 Hz, 1 channel\(s\), 13230 bytes, 0 lost$' "record did not record 300 ms after falling back to 16 bits"
# 500 ms at 22.05 kHz mono, 16 bits: 22050 bytes, none lost.
logged '^record: mic\.wav: 500 ms at 22050 Hz, 1 channel\(s\), 22050 bytes, 0 lost$' "record did not record 500 ms"
# K242 (k242-voice-1): `record -n -e` - the noise taken down after, and
# the driver asked (RECORD's seventh byte, RECORD_ECHO) to take the echo
# of what it plays out of what it records. QEMU's microphone here hears
# nothing, so this checks the request and the lines, not the sound.
logged 'record: quiet\.wav: 300 ms at 22050 Hz, 1 channel\(s\), noise taken down, echo taken out, 13230 bytes, 0 lost' "record -n -e did not record 300 ms with the echo taken out"
logged '\[audio\] recording: 22050 Hz, 1 channel\(s\), 16-bit, echo cancelled' "the driver did not take the echo canceller on for record -e"
logged '^\[audio\] recorded [0-9]+ bytes, 0 lost$' "the driver lost some of the recording"
logged '^play: mic\.wav: 500 ms at 22050 Hz, 1 channel\(s\), played$' "play did not play the recording back"
logged '^record: 1 to 60000 ms, one or two channels, 16 or 24 bits$' "record took 0 ms"
# The media player (K236): the file read, played in its window, to the end.
logged '\[player\] tone\.wav: 250 ms at 22050 Hz, 1 channel\(s\)' "player did not read the WAV file"
logged '\[player\] tone\.wav: playing from 0 ms' "player did not start playing"
logged '\[player\] tone\.wav: played to the end, 250 ms' "player did not play the file to the end"
grep -aE '\[audio\].*(would not|cannot|did not|not all)' "$LOG.text" && fail "the driver reported a failure"
logged '^volume: 70%$' "volume 70 did not set the volume"
logged '^\[mixer\] volume: 70%$' "the audio service did not take volume 70"
logged '^volume: 70%, muted$' "volume mute did not mute"
logged '^\[mixer\] volume: 70%, muted$' "the audio service did not mute"
grep -aEq '^volume: [0-9]+$' "$LOG.text" && fail "volume printed a level without its percent sign"
# The recording, off the disk: a 44-byte header for 22050 Hz mono
# 16-bit PCM and 22050 bytes; QEMU's "none" audio is silence.
"$TFSTOOL" get "$DISK" mic.wav > "$LOG.mic.wav" 2>/dev/null || fail "mic.wav is not on the disk"
python3 -I - "$LOG.mic.wav" <<'PY' || fail "mic.wav is not 500 ms of 22050 Hz mono silence"
import struct, sys
b = open(sys.argv[1], "rb").read()
riff, size, wave, fmt, fmt_size, pcm, channels, rate, per_second, frame, bits, data, length = struct.unpack("<4sI4s4sIHHIIHH4sI", b[:44])
ok = (riff, wave, fmt, data) == (b"RIFF", b"WAVE", b"fmt ", b"data") and size == len(b) - 8
ok = ok and (pcm, channels, rate, per_second, frame, bits) == (1, 1, 22050, 44100, 2, 16)
ok = ok and length == 22050 == len(b) - 44 and not any(b[44:])
sys.exit(0 if ok else 1)
PY

# The recording: three tones - 440 Hz for 500 ms, 1000 Hz for 300 ms,
# the file's 735 Hz for 250 ms - each within 5% (QEMU resamples to the
# recording's rate); then the two beeps mixed, and the file's tone again
# from the media player.
[ -s "$LOG.wav" ] || fail "QEMU wrote no sound"
#
# A busy host can keep the driver from feeding the card for longer than
# its lead: the card then plays silence, the driver puts the rest after
# it, counts an underrun and lengthens its lead (hda::Player::feed). The
# recording has that silence inside the tone, and counted as two tones it
# failed a run with every byte played (J95, round 5 of 50: 25 ms in the
# mixed beeps, 16 ms in the FLAC file, underruns said for both). So a
# silence is let be inside a tone - no more of them than the driver said
# underruns for that very sound. One it did not say is still a failure -
# unless the machine itself stood still: QEMU's WAV output keeps the
# host's time and writes silence for what the card, not run, did not
# play, with no underrun for the driver to see (full-test-fixes-1's full
# test: one silence, none said). The kernel says each such stall
# ("[clock] CPU 0 had no tick for N ms"); one unsaid silence is let be
# per stall said, in any sound (stall-tests-1).
python3 -I "$HERE/wav-tones.py" "$LOG.wav" breaks > "$LOG.tones" 2>&1 || fail "the recording could not be read"
underruns=$(printf '%s\n' "$leads" | awk '{ printf "%s ", $15 }')
stalls=$(grep -ac '^\[clock\] CPU 0 had no tick for [0-9]* ms' "$LOG.text")
python3 -I - "$LOG.tones" "$stalls" $underruns <<'PY' || fail "the recording has a silence inside a sound that the driver did not say (its underruns: $underruns; the machine's stalls: $stalls; see $LOG.tones)"
import re, sys
breaks = [int(n) for n in re.findall(r"(\d+) break\(s\)", open(sys.argv[1]).read())]
stalls = int(sys.argv[2])
said = [int(n) for n in sys.argv[3:]]
# Fifteen sounds played, thirteen heard: the recording played back (the
# fifth) and the muted file (the eighth) are silence.
heard = [said[n] for n in (0, 1, 2, 3, 5, 6, 8, 9, 10, 11, 12, 13, 14)] if len(said) == 15 else []
# As many tones as sounds is the next check's to say.
unsaid = sum(max(0, b - s) for b, s in zip(breaks, heard))
sys.exit(0 if heard and unsaid <= stalls else 1)
PY
python3 -I - "$LOG.tones" $underruns <<'PY' || fail "the recording does not have the tones, the quieter one at 70%, the mu-law and float ones, the media player's, or the Opus, Vorbis, MP3 and HE-AAC files' (see $LOG.tones)"
import re, sys
tones = [tuple(map(int, m)) for m in re.findall(r"tone at \d+ ms: (\d+) ms, (\d+) Hz", open(sys.argv[1]).read())]
want = [(500, 440), (300, 1000), (250, 735)]
peaks = [int(m) for m in re.findall(r"peak (\d+)", open(sys.argv[1]).read())]
near = lambda got, wanted: abs(got - wanted) <= wanted * 0.05
# As long as it should be, within 5%. A sound the driver said underruns
# for has silences in it: they make it longer (the rest of the sound
# comes after) or stand where QEMU's recording lost some of it, so it
# may be too long by them, not too short with them.
silent = [int(m) for m in re.findall(r"(\d+) ms silent", open(sys.argv[1]).read())]
said = [int(n) for n in sys.argv[2:]]
starved = [said[n] > 0 for n in (0, 1, 2, 3, 5, 6, 8, 9, 10, 11, 12, 13, 14)]
def long(i, wanted):
    least = tones[i][0] - (silent[i] if starved[i] else 0)
    return near(tones[i][0], wanted) or least <= wanted <= tones[i][0] or near(least, wanted)
# A fourth: the two beeps mixed, as long as the longer (its frequency,
# by sign changes, is neither's).
# A fifth: the FLAC file, 300 ms of 612 Hz, about as loud as the WAV
# file - within 15%. Both are square waves, and since K242's windowed-
# sinc resampler (and QEMU's own, 48 kHz to the recording's 44.1) a
# square wave's sampled peak - its Gibbs overshoot - depends on where
# its edges fall between samples: in three runs the WAV tone peaked at
# 10427, 10263 and 10306, the FLAC tone at 10419, 10450 and 9295. The
# linear resampler before gave them all exactly the same peak. (The
# volume's check, the sixth, compares the same file with itself, and
# stays within 5 points.)
# A sixth: the WAV file again at volume 70 - as long, the same pitch,
# and 0.49 of the first time's peak (within 5 points: QEMU's resampling
# rounds). The muted seventh is silence: no tone.
fifth = len(tones) >= 6 and long(4, 300) and near(tones[4][1], 612) and abs(peaks[4] - peaks[2]) <= peaks[2] * 15 // 100
sixth = fifth and long(5, 250) and near(tones[5][1], 735) and abs(peaks[5] / peaks[2] - 0.49) <= 0.05
# (Then `volume 100`: unmute alone goes back to 70.)
# The seventh and eighth: the tone as mu-law and as 64-bit float (K48's
# rest), as long, the same pitch, and as loud as the 16-bit file -
# within 15%, for the same Gibbs reason as the FLAC file's.
same = lambda i: long(i, 250) and near(tones[i][1], 735) and abs(peaks[i] - peaks[2]) <= peaks[2] * 15 // 100
eighth = len(tones) >= 8 and same(6) and same(7)
# The ninth: the media player's (K236), the same file once more.
ninth = len(tones) >= 9 and same(8)
# The tenth: the Opus file (k238-2), one second of 880 Hz - a sine,
# lossy: its pitch and length, not its peak.
tenth = len(tones) >= 10 and long(9, 1000) and near(tones[9][1], 880)
# The eleventh: the Vorbis file (k238-3), 500 ms of 660 Hz, lossy too.
eleventh = len(tones) >= 11 and long(10, 500) and near(tones[10][1], 660)
# The twelfth: the MP3 file (k238-3), 500 ms of 523 Hz.
twelfth = len(tones) >= 12 and long(11, 500) and near(tones[11][1], 523)
# The thirteenth, last: the HE-AAC v2 file (K238, m8-small-1), one
# second of tones, a sweep through SBR's band and a little noise - its
# length only: the sign changes that give a tone's pitch say nothing of
# a mixture.
thirteenth = len(tones) == 13 and long(12, 1000)
sys.exit(0 if sixth and eighth and ninth and tenth and eleventh and twelfth and thirteenth and all(long(i, w[0]) and near(tones[i][1], w[1]) for i, w in enumerate(want)) and long(3, 3000) else 1)
PY
# The fourth sound's underruns, as above: each a silence in the mix.
python3 -I "$HERE/mixed-tones.py" "$LOG.wav" 440 1000 "$(printf '%s' "$underruns" | awk '{ print $4 }')" >> "$LOG.tones" 2>&1 || fail "the two beeps were not mixed (see $LOG.tones)"
echo "audio-test: every sound heard; ahead of the card on average (ms): $AHEAD"
