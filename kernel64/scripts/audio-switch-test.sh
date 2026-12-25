#!/bin/sh
# audio-switch-test.sh - two sound cards at once, and the sound moved
# between them (K240, k240-switch-1): QEMU's Intel HD Audio card and a
# USB speaker (`usb-audio` on an xHCI controller), each writing what it
# plays to a WAV file of its own. The audio service (`mixer`) is given
# both by init - "hda" built in, "usbaudio" removable, asked PRESENT
# once a second - and `sound` lists and chooses them.
#
# The steps:
#   1. The speaker is found while the machine starts; nothing is chosen
#      (auto), so `beep 880 300` plays on the HD Audio card - a card
#      plugged in does not take the sound.
#   2. `beep 440 4000 &`, and while it plays `sound use usbaudio`: the
#      tone moves to the speaker mid-way - in hda's WAV for a while, then
#      in the speaker's for the rest, the two adding up to the 4 s less
#      the switch's gap. The choice is kept (settingsd's audio.output).
#   3. `beep 1000 4000 &`, now on the speaker; while it plays `sound`
#      lists the cards, and the speaker is unplugged (QMP's device_del):
#      the tone goes back to the HD Audio card - in the speaker's WAV,
#      then in hda's.
#   4. A speaker plugged in again (device_add, a third WAV): it is the
#      chosen card, so it takes the sound - `beep 660 300` is in its WAV.
#
# Checked: the log's lines for each step (the cards given, the speaker
# there, each move and how many streams it took, `sound`'s listing, the
# kept setting) and, in the three recordings, each tone at its
# frequency (within 5%) and for its time.
#
# QEMU's usb-audio has no microphone (hw/usb/dev-audio.c: an output
# terminal only), so recording from a USB card is not booted here.
#
#   usage: audio-switch-test.sh IMAGE DISK LOG
#
# DISK is a test disk with `beep` and `sound` on it (make-test-disk).
set -u
IMAGE=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)
fail() {
    echo "FAIL: $1 (logs: $LOG, $LOG.hda.wav, $LOG.usb.wav, $LOG.usb2.wav, $LOG.tones)"
    exit 1
}
keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}
[ -f "$DISK" ] || fail "no test disk at $DISK"
rm -f "$LOG.hda.wav" "$LOG.usb.wav" "$LOG.usb2.wav" "$LOG.tones"
# A move is waited for by the mixer's line for it ("next:": said after
# the last key), a tone's end by beep's own line.
typed="see~~:[usbaudio],port see~~:[mixer],usbaudio,is,there $(keys 'sound') ret ~ $(keys 'beep 880 300') ret ~~"
typed="$typed $(keys 'beep 440 4000 &') ret ~ next:its,first,sound $(keys 'sound use usbaudio') ret ~ see~~:beep:,440,Hz,for,4000,ms"
typed="$typed $(keys 'beep 1000 4000 &') ret ~ next:its,first,sound $(keys 'sound') ret ~ !device_del,spk next:goes,to,hda see~~:beep:,1000,Hz,for,4000,ms"
typed="$typed $(keys 'sound') ret ~ $(keys 'setting get audio.output') ret ~"
typed="$typed !device_add,usb-audio+audiodev=snd2+bus=xhci.0+id=spk2 next~~:goes,to,usbaudio $(keys 'beep 660 300') ret ~~ $(keys 'echo == end ==') ret ~"
echo "Booting x86_64 with an HD Audio card and a USB speaker, each written to a WAV file (log: $LOG)..."
SOUND="-audiodev wav,id=snd0,path=$LOG.hda.wav -audiodev wav,id=snd1,path=$LOG.usb.wav -audiodev wav,id=snd2,path=$LOG.usb2.wav"
SOUND="$SOUND -device intel-hda -device hda-output,audiodev=snd0 -device qemu-xhci,id=xhci -device usb-audio,audiodev=snd1,bus=xhci.0,id=spk"
KEYS="$typed" DISK="$DISK" QEMU_ARGS="$SOUND" SMP=2 "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 90
tr -d '\r' < "$LOG" > "$LOG.text"
logged() { # logged PATTERN WHY
    grep -aEq "$1" "$LOG.text" || fail "$2"
}
grep -aq '^== end ==$' "$LOG.text" || fail "the steps did not all run"
grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG.text" && fail "the kernel stopped"
logged '\[mixer\] card 0: hda$' "init did not give the mixer the HD Audio card"
logged '\[mixer\] card 1: usbaudio \(removable\)$' "init did not give the mixer usbaudio's card"
logged '\[mixer\] the sound goes to hda \(was no card\)' "the mixer did not start on the HD Audio card"
logged '\[mixer\] usbaudio is there$' "the mixer did not see the speaker"
# Step 1: listed, the speaker there but not playing.
logged '^hda: there, playing$' "sound did not list the HD Audio card as playing"
logged '^usbaudio: there \(removable\)$' "sound did not list the speaker as there"
logged '^chosen: auto \(the first card there\); a card plugged in does not take over$' "sound did not say the choice"
logged '^beep: 880 Hz for 300 ms, played$' "beep 880 300 did not finish"
# Step 2: the move, with the tone playing.
logged '\[mixer\] the card chosen: usbaudio$' "the mixer was not told the choice"
logged '\[mixer\] the sound goes to usbaudio \(was hda\): 1 stream\(s\) moved' "the tone did not move to the speaker"
logged '^beep: 440 Hz for 4000 ms, played$' "beep 440 4000 did not finish after the move"
# Step 3: unplugged while it plays: back to the HD Audio card.
logged '^usbaudio: there, playing \(removable\)$' "sound did not list the speaker as playing"
logged '\[usbaudio\] port [0-9.]+: the speaker was unplugged' "usbaudio did not see the speaker go"
logged '\[mixer\] the sound goes to hda \(was usbaudio\): 1 stream\(s\) moved' "the tone did not move back when the speaker went"
logged '^beep: 1000 Hz for 4000 ms, played$' "beep 1000 4000 did not finish after the speaker went"
logged '^usbaudio: not there \(removable\)$' "sound did not list the speaker as gone"
logged '^chosen: usbaudio; a card plugged in does not take over$' "the choice was not kept while the speaker was gone"
grep -aEq '^(audio\.output(=| = |: )?)?usbaudio$' "$LOG.text" || fail "the choice was not kept in settingsd's audio.output"
# Step 4: plugged in again, chosen: it takes the sound.
logged '\[mixer\] the sound goes to usbaudio \(was hda\): 0 stream\(s\) moved' "the chosen speaker plugged in again did not take the sound"
logged '^beep: 660 Hz for 300 ms, played$' "beep 660 300 did not finish"
grep -aE '\[usb\].*refused' "$LOG.text" && fail "usb refused one of usbaudio's batches"
# The recordings: each WAV's tones, in 10 ms windows, by their
# frequency (as usbaudio-test.sh: QEMU's usb-audio writes nothing while
# no packets come, so its tones are found by frequency, not by gaps).
for wav in hda usb usb2; do [ -s "$LOG.$wav.wav" ] || fail "QEMU wrote no sound for $wav"; done
python3 -I - "$LOG.hda.wav" "$LOG.usb.wav" "$LOG.usb2.wav" > "$LOG.tones" 2>&1 <<'PY' || fail "the recordings do not have the tones where they should be (see $LOG.tones)"
import struct, sys, wave

def tones(path):
    with wave.open(path, "rb") as w:
        channels, rate, frames = w.getnchannels(), w.getframerate(), w.getnframes()
        data = w.readframes(frames)
    samples = struct.unpack(f"<{len(data) // 2}h", data)[::channels]
    window = rate // 100
    runs = []  # [frequency, windows, frequencies]
    for start in range(0, len(samples) - window + 1, window):
        piece = samples[start:start + window]
        if max(abs(s) for s in piece) < 32768 // 20:
            hz = 0
        else:
            changes = sum(1 for a, b in zip(piece, piece[1:]) if (a < 0) != (b < 0))
            hz = changes * rate / window / 2
        if runs and abs(runs[-1][0] - hz) <= max(80, 0.2 * hz) and (hz == 0) == (runs[-1][0] == 0):
            runs[-1][1] += 1
            runs[-1][2].append(hz)
        else:
            runs.append([hz, 1, [hz]])
    # Runs of the same tone split by a short silence (the switch) are
    # one tone each side; runs under 30 ms are the switch's edges.
    found = [(sum(r[2]) / len(r[2]), r[1] * 10) for r in runs if r[0] > 0 and r[1] >= 3]
    merged = []
    for hz, ms in found:
        if merged and abs(merged[-1][0] - hz) <= 0.05 * hz:
            merged[-1] = (merged[-1][0], merged[-1][1] + ms)
        else:
            merged.append((hz, ms))
    return merged

hda, usb, usb2 = (tones(p) for p in sys.argv[1:4])
for name, t in (("hda", hda), ("usb", usb), ("usb2", usb2)):
    print(name + ": " + ", ".join(f"{ms} ms at {hz:.0f} Hz" for hz, ms in t))
near = lambda hz, want: abs(hz - want) <= 0.05 * want
ok = True
def need(cond, why):
    global ok
    if not cond:
        print("not so: " + why)
        ok = False
# hda: 880 for 300 ms, then the first part of the 440, then the second
# part of the 1000 (after the speaker went).
need(len(hda) == 3 and near(hda[0][0], 880) and abs(hda[0][1] - 300) <= 30, "hda's first tone is 880 Hz for 300 ms")
need(len(hda) == 3 and near(hda[1][0], 440) and hda[1][1] >= 100, "hda has the 440 Hz tone's start (at least 100 ms)")
need(len(hda) == 3 and near(hda[2][0], 1000) and hda[2][1] >= 100, "hda has the 1000 Hz tone's end (at least 100 ms)")
# The speaker: the rest of the 440, then the start of the 1000.
need(len(usb) == 2 and near(usb[0][0], 440) and usb[0][1] >= 100, "the speaker has the 440 Hz tone's rest (at least 100 ms)")
need(len(usb) == 2 and near(usb[1][0], 1000) and usb[1][1] >= 100, "the speaker has the 1000 Hz tone's start (at least 100 ms)")
# Each tone whole across the two, less the switch's gap (at most 150
# ms: the old card's lead and QEMU's buffers).
if len(hda) == 3 and len(usb) == 2:
    for (a, b, hz) in ((hda[1], usb[0], 440), (usb[1], hda[2], 1000)):
        total = a[1] + b[1]
        print(f"{hz} Hz: {a[1]} + {b[1]} = {total} ms of 4000")
        need(3850 <= total <= 4030, f"the {hz} Hz tone is 4 s across the two cards, less a short gap")
need(len(usb2) == 1 and near(usb2[0][0], 660) and abs(usb2[0][1] - 300) <= 30, "the speaker plugged in again has 660 Hz for 300 ms")
sys.exit(0 if ok else 1)
PY
echo "audio-switch-test: $(tr '\n' ';' < "$LOG.tones")"
