#!/bin/sh
# volumekept-test.sh ISO DISK LOG - the volume kept across boots (K237,
# volume-kept-1): `volume` writes settingsd's `audio.volume`, and
# `volumed` reads it at the start, watches it, and puts it on the audio
# service (the mixer).
#
#   boot 1: nothing kept - the mixer's 100; `volume 30` and `volume mute`
#           kept; a value that is not a volume left alone; one set with
#           `setting set` put on the mixer by volumed; `volume mute`;
#   boot 2: the same disk: volumed puts 45%, muted on the mixer, and
#           `volume` says so;
#   boot 3: the volume keys (volume-keys-1): Up, Down twice, Mute.
set -u
ISO=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)

fail() {
    echo "FAIL: $1 (logs: $LOG.1, $LOG.2, $LOG.3)"
    exit 1
}
text() { tr -d '\r\f' < "$1"; }
has() { text "$1" | grep -aEq "$2" || fail "$3"; }
keys() { python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"; }

[ -f "$DISK" ] || fail "no test disk at $DISK"
# A sound card for the mixer, heard nowhere: the volume is what is tested.
SOUND="-audiodev none,id=snd0 -device intel-hda -device hda-output,audiodev=snd0"

echo "Booting with nothing kept, then the volume set four ways (log: $LOG.1)..."
STEPS="$(keys 'volume') ret see:volume:,100% ~ $(keys 'volume 30') ret see:audio.volume=30 ~ $(keys 'volume mute') ret see:audio.volume=30,muted ~ \
$(keys 'setting set audio.volume loud') ret see:is,not,a,volume ~ $(keys 'setting set audio.volume 45') ret see:the,volume,is,45% ~ \
$(keys 'volume') ret see:volume:,45% ~ $(keys 'volume mute') ret see:audio.volume=45,muted ~ $(keys 'poweroff') ret"
DISK=$DISK KEYS="$STEPS" QEMU_ARGS="$SOUND" "$HERE/qemu-boot.sh" "$ISO" "$LOG.1" 180 > /dev/null 2> "$LOG.1.err"
has "$LOG.1" '^volume: 100%$' "the volume before anything was kept was not the mixer's 100"
has "$LOG.1" '^\[settings\] audio\.volume=30$' "volume 30 was not kept in settingsd"
has "$LOG.1" '^\[settings\] audio\.volume=30 muted$' "volume mute was not kept in settingsd"
has "$LOG.1" '^\[volumed\] "audio\.volume=loud" is not a volume \(LEVEL or LEVEL muted\): left as it is$' "a kept value that is no volume was not refused"
has "$LOG.1" '^\[volumed\] the volume is 45% \(kept\)$' "volumed did not put a changed audio.volume on the mixer"
has "$LOG.1" '^volume: 45%$' "the mixer did not have the volume volumed put on it"
has "$LOG.1" '^\[settings\] audio\.volume=45 muted$' "the last volume mute was not kept"
text "$LOG.1" | grep -aq '^volume: not kept' && fail "volume said it could not keep the volume"

echo "Booting again with the same disk: the volume lasts (log: $LOG.2)..."
STEPS="see~~:the,volume,is,45% ~ $(keys 'volume') ret see:volume:,45% ~ $(keys 'poweroff') ret"
DISK=$DISK KEYS="$STEPS" QEMU_ARGS="$SOUND" "$HERE/qemu-boot.sh" "$ISO" "$LOG.2" 180 > /dev/null 2> "$LOG.2.err"
has "$LOG.2" '^\[volumed\] the volume is 45%, muted \(kept\)$' "the volume kept in boot 1 was not put on the mixer at this start"
has "$LOG.2" '^volume: 45%, muted$' "the mixer did not have the kept volume"

# The volume keys (K237, volume-keys-1): a PS/2 keyboard's, through QEMU's
# own names for them. From 45%, muted: Up unmutes and steps to 50, Down
# twice to 40, Mute mutes again - each written by the display to
# audio.volume and put on the mixer by volumed.
echo "Booting a third time: the volume keys (log: $LOG.3)..."
STEPS="see~~:the,volume,is,45% ~ volumeup see:the,volume,is,50% ~ volumedown see:the,volume,is,45% ~ volumedown see:the,volume,is,40% ~ audiomute see:the,volume,is,40%,,muted ~ $(keys 'volume') ret see:volume:,40% ~ $(keys 'poweroff') ret"
DISK=$DISK KEYS="$STEPS" QEMU_ARGS="$SOUND" "$HERE/qemu-boot.sh" "$ISO" "$LOG.3" 180 > /dev/null 2> "$LOG.3.err"
has "$LOG.3" '^\[display\] volume key: 50%$' "Volume Up did not unmute and step to 50%"
has "$LOG.3" '^\[volumed\] the volume is 50% \(kept\)$' "the volume Volume Up set was not put on the mixer"
has "$LOG.3" '^\[display\] volume key: 40%$' "Volume Down twice did not step to 40%"
has "$LOG.3" '^\[display\] volume key: 40%, muted$' "Mute did not mute"
has "$LOG.3" '^\[volumed\] the volume is 40%, muted \(kept\)$' "the muted volume was not put on the mixer"
has "$LOG.3" '^volume: 40%, muted$' "the mixer did not have the volume the keys set"
text "$LOG.3" | grep -aq 'volume key:.*not set' && fail "the display could not set the volume"

for log in "$LOG.1" "$LOG.2" "$LOG.3"; do
    text "$log" | grep -aEq 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' && fail "the kernel stopped"
done

echo "volumekept-test: the volume kept in settingsd, read untrusted, watched, put on the mixer across a boot, and changed by the volume keys"
