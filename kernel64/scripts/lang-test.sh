#!/bin/sh
# lang-test.sh - the system in another language (TheTaaJ K307, i18n-1;
# docs/design/translation.md): German shown after `language de`, the
# pseudo-locale with no string left untranslated, then English again -
# each switch taken by the display at once, and by each program at its
# start.
#
#   usage: lang-test.sh ARCH IMAGE DISK LOG
#
# The disk has the locale package in use (put-locale-package): the
# catalogues at /system/share/locale/{de,en@pseudo}/LC_MESSAGES/taaj.mo.
# The steps, with the words each must show:
#
#   setting set language de     the display reads de's catalogue (its log
#                               says how many messages, none refused)
#   the menu, "datei"           the search finds Files by its German name,
#                               Dateien, and says it as shown; "files"
#                               finds it by its own
#   settings &, Enter           Settings reads the language at its start;
#                               Enter on the first button logs in English
#   Shift+Tab x4, Enter         the Sound page: its status in German
#   terminal, exit              a new shell exports LANGUAGE=de (for C)
#   setting set language en@pseudo
#                               the same in the pseudo-locale: every
#                               lookup in its catalogue (no "[intl] ...
#                               not translated" line), the texts in
#                               brackets
#   setting set language en     English: the display and Settings as
#                               before the test
#
# Pictures of the screen (the menu and Settings in German, Settings in
# the pseudo-locale) are kept beside the log, for a look.

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
HERE=$(cd "$(dirname "$0")" && pwd)

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

said() {
    grep -aEq "$1" "$LOG" || fail "$2"
}

MENU_PPM="$LOG.menu-de.ppm"
PSEUDO_PPM="$LOG.settings-pseudo.ppm"
SETTINGS_PPM="$LOG.settings-de.ppm"
rm -f "$MENU_PPM" "$PSEUDO_PPM" "$SETTINGS_PPM"

# Settings opened, its first button pressed (Enter: "asked: Pointer
# speed ..."), then Shift+Tab six times from it - round to About, then
# Network, Appearance, Wallpaper, Voice, Volume and mute - and Enter:
# the Sound page. (Six since mak-hand-1: settings-net-1's Network and
# look-1's Appearance buttons are in the rows after Sound.)
settings_steps() {
    echo "$(keys 'settings') spc shift-7 ret next:[settings],window ctrl-j next:asked:,Pointer pause $1 shift-tab shift-tab shift-tab shift-tab shift-tab shift-tab ctrl-j next:[settings],sound: alt-f4 next:[settings],closed"
}

steps="see:[shell],ready"
# German.
steps="$steps $(keys 'setting set language de') ret next:[display],language:,de"
steps="$steps ctrl-esc next:menu,opened $(keys 'datei') see:\"datei\":,Dateien !screendump,$MENU_PPM backspace backspace backspace backspace backspace $(keys 'files') see:\"files\":,Dateien esc next:menu,closed"
steps="$steps $(settings_steps "!screendump,$SETTINGS_PPM")"
steps="$steps $(keys 'terminal') ret next:another,terminal see:LANGUAGE=de $(keys 'exit') ret pause pause"
# The pseudo-locale.
steps="$steps $(keys 'setting set language en@pseudo') ret next:[display],language:,en@pseudo"
steps="$steps ctrl-esc next:menu,opened $(keys 'calc') see:\"calc\": esc next:menu,closed"
steps="$steps $(settings_steps "!screendump,$PSEUDO_PPM")"
# English again.
steps="$steps $(keys 'setting set language en') ret next:[display],language:,English"
steps="$steps ctrl-esc next:menu,opened $(keys 'fm') see:\"fm\": esc next:menu,closed"
steps="$steps $(settings_steps '')"
steps="$steps $(keys 'echo lang done') ret ~"

echo "Booting $ARCH in German, the pseudo-locale and English (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    SCREEN=1 KEYS="$steps" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0 \
-device ramfb -device virtio-keyboard-device -device virtio-tablet-device" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 240
else
    DISK="$DISK" SMP=1 KEYS="$steps" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 240
fi

! grep -aq "KERNEL PANIC\|CPU EXCEPTION" "$LOG" || { sed -n '/KERNEL PANIC\|CPU EXCEPTION/,$p' "$LOG" | head -30; fail "the kernel stopped"; }
grep -a 'has not answered for' "$LOG" && fail "a service stopped answering during the test"

# German: the catalogue read whole, by the display and by Settings.
said '\[intl\] display: de taaj\.mo, [0-9]+ messages, 0 refused' "the display did not read de's catalogue whole"
said '\[display\] language: de$' "the display did not switch to German"
said '\[display\] menu search "datei": Dateien - chosen Dateien' "the menu did not find Files by its German name, or did not show it as Dateien"
said '\[display\] menu search "files": Dateien - chosen Dateien' "the menu did not find Dateien by its own name, Files"
said '\[intl\] settings: de taaj\.mo, [0-9]+ messages, 0 refused' "Settings did not read de's catalogue"
said '\[settings\] asked: Pointer speed ' "Settings' log was not in English in German (its lines are the tests')"
said '\[settings\] sound: (Lautstärke: |Keine Lautstärke: )' "Settings' Sound page did not say its status in German"
said '\[shell\] LANGUAGE=de, from the language setting' "a new shell did not export LANGUAGE=de"

# The pseudo-locale: every string the programs looked up was in it.
said '\[intl\] display: en@pseudo taaj\.mo, [0-9]+ messages, 0 refused' "the display did not read the pseudo-locale's catalogue whole"
said '\[display\] language: en@pseudo$' "the display did not switch to the pseudo-locale"
said '\[intl\] settings: en@pseudo taaj\.mo, [0-9]+ messages, 0 refused' "Settings did not read the pseudo-locale's catalogue"
said '\[settings\] sound: \[' "Settings' Sound page did not say its status in the pseudo-locale"
said '\[display\] menu search "calc": \[' "the menu did not show Calculator in the pseudo-locale"
if grep -aq '\[intl\] [a-z]*: not translated' "$LOG"; then
    grep -a '\[intl\] [a-z]*: not translated' "$LOG" | head -20
    fail "a string was looked up that the catalogues do not have: not in tools/i18n.py's extraction, or a word computed at run time"
fi

# English again: the display and Settings as they were.
said '\[display\] language: English$' "the display did not switch back to English"
said '\[display\] menu search "fm": Files - chosen Files' "the menu did not show Files in English again"
[ "$(grep -ac '\[intl\] settings: ' "$LOG")" -eq 2 ] || fail "Settings read a catalogue in English"
LAST=$(grep -a '\[settings\] sound: ' "$LOG" | tail -n 1)
echo "$LAST" | grep -aEq '\[settings\] sound: (Volume: |No volume to set: )' || fail "Settings' Sound page was not in English again: $LAST"
said '\[shell\] ran "echo lang done"' "the keys did not go back to the shell"
[ -s "$MENU_PPM" ] && [ -s "$PSEUDO_PPM" ] && [ -s "$SETTINGS_PPM" ] || fail "no pictures of the screen"
exit 0
