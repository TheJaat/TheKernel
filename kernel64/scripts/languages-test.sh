#!/bin/sh
# languages-test.sh - text in every language (K117): Chinese, Japanese,
# Korean, nine Indian scripts, Hebrew, Arabic, Thai, a combining accent
# - drawn by the terminal and by the editor, from the fonts on the disk,
# and found on the screen pixel for pixel; and the editor's cursor moved
# by clusters, read back off the disk.
#
#   usage: languages-test.sh ARCH IMAGE DISK LOG
#
# ARCH, IMAGE and DISK as for edit-test.sh; the disk has the fonts in
# /fonts (tools/put-fonts.sh) and `languages`, this directory's
# languages.txt. The steps:
#
#   cat languages            the terminal shows it: each row with text
#                            beyond ASCII drawn whole, its clusters
#                            shaped, Hebrew and Arabic right to left;
#                            the fonts loaded from /fonts as they are
#                            first needed (its log says which)
#   echo shown               after it, the screen read (term.ppm)
#   edit languages           window 2; F10 and Esc, after which it says
#                            it has drawn - the screen read (edit.ppm)
#     Down, Right twice, x   line 2 is हिन्दी क्षत्रिय: Right goes over
#                            a cluster - हि, then न्दी (two consonants
#                            joined by a virama, a vowel sign) - so the
#                            x goes after the word, not into it
#     Ctrl+S, Ctrl+Q         saved; read back off the disk
#   printf é in bold, italic, both
#                            the terminal's bold and oblique faces,
#                            loaded from /fonts when it is idle (term-14)
#   ime kana &, echo, a Japanese sentence typed (x86_64; k234-k232-rest-1)
#                            the kana method's words read at its first
#                            key, the sentence cut into phrases: 1 the
#                            first (私は), space the rest (学校に行きます)
#
# Each picture is then searched for the rows as the same code draws them
# on the host (gui/examples/rows.rs, check-rows.py): every pixel. The
# rows with the cursor on them are left out (the editor's line 1). And
# the menu, closed, must be gone from the editor's edge.

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
HERE=$(dirname "$0")
ROOT=$HERE/../../..
TFSTOOL=${TFSTOOL:-tools/tfstool-rs/target/release/tfstool}

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

said() {
    grep -aEq "$1" "$LOG" || fail "$2"
}

keys() {
    echo "$1" | sed -e 's/ /_/g' -e 's/./& /g' -e 's/_/spc/g'
}

"$TFSTOOL" put "$DISK" languages "$HERE/languages.txt" > /dev/null || fail "cannot put languages on the disk"
TERM_PPM="$LOG.term.ppm"
EDIT_PPM="$LOG.edit.ppm"
rm -f "$TERM_PPM" "$EDIT_PPM"

steps="$(keys 'cat languages') ret ~ see~~:[term],loaded,NotoSansThai-Regular.ttf $(keys 'echo shown') ret ~ !screendump,$TERM_PPM"
steps="$steps $(keys 'edit languages') ret see~~:[edit],window,2,open see~~:[edit],loaded,NotoSansThai-Regular.ttf f10 see:menu,bar,opened esc see:drawn:,no,menu !screendump,$EDIT_PPM"
steps="$steps down right right x ctrl-s see:saved,languages ctrl-q see:window,2,closed"
# term-14: é in bold, bold italic and italic - drawn at once in styles
# made from the regular face, the three faces then loaded from /fonts
# when the terminal is idle (its log says how long that took). \303\251
# is é's UTF-8; sh-1's printf makes a character of each octal byte, so
# the screen shows two Latin-1 letters for now - beyond ASCII either way,
# and so drawn by the faces.
steps="$steps $(python3 -I "$HERE/key-names.py" 'printf "\033[1m\303\251 \033[3m\303\251 \033[22m\303\251\033[0m\n"') ret see~~:bold,and,italic,faces,loaded"
steps="$steps $(keys 'echo done') ret ~"
# A Japanese sentence (k234-k232-rest-1), x86_64's boot: `ime kana &`,
# and with the kana method's words on this disk (put-fonts.sh puts them
# with the fonts) "watashihagakkouniikimasu" is cut into 私は 学校に
# 行きます: 1 commits the first phrase, space the rest converted; chuu
# alone offers 宙 駐 注 忠 中, 5 commits 中. The shell runs the line.
if [ "$ARCH" = x86_64 ]; then
    steps="$steps $(keys 'ime kana') spc shift-7 ret see:Ctrl+Space,turns,it,on $(keys 'echo') spc ctrl-spc see:[ime],on"
    steps="$steps $(keys 'watashihagakkouniikimasu') 1 see:[ime],committed,\"私は\" spc see:[ime],committed,\"学校に行きます\""
    steps="$steps $(keys 'chuu') 5 see:[ime],committed,\"中\" ctrl-spc !mouse_move,0,0 ret see:[shell],line:,\"echo,私は ~"
fi

echo "Booting $ARCH to show text in every language (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    SCREEN=1 KEYS="$steps" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0 \
-device ramfb -device virtio-keyboard-device -device virtio-tablet-device" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 120
else
    DISK="$DISK" SMP=1 KEYS="$steps" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 120
fi

# The fonts each program loaded, once each: every one on the disk, as
# the text has a word in each.
for font in NotoSansCJK NotoSansDevanagari NotoSansBengali NotoSansGurmukhi NotoSansGujarati NotoSansOriya \
    NotoSansTamil NotoSansTelugu NotoSansKannada NotoSansMalayalam NotoSansThai; do
    for who in term edit; do
        [ "$(grep -ac "\[$who\] loaded $font-Regular.ttf: [0-9]* glyphs" "$LOG")" -eq 1 ] || fail "$who did not load $font-Regular.ttf from /fonts once"
    done
done
grep -aE '\[(term|edit)\] .*(could not be read|not a font this reads)' "$LOG" && fail "a font on the disk could not be loaded"
# The terminal's bold and italic faces (term-14): each loaded once, from
# /fonts, after the text in them was drawn - and how long it took.
for face in Bold Oblique BoldOblique; do
    [ "$(grep -ac "\[term\] loaded DejaVuSansMono-$face.ttf: [0-9]* glyphs" "$LOG")" -eq 1 ] || fail "term did not load DejaVuSansMono-$face.ttf from /fonts once"
done
said '\[term\] window [0-9]+: bold and italic faces loaded in [0-9]+ ms' "the terminal did not say how long its bold and italic faces took to load (term-14)"
grep -ao '\[term\] window [0-9]*: bold and italic faces loaded in [0-9]* ms' "$LOG" | sed 's/^/  /'
said '\[edit\] opened languages: 8 lines, [0-9]+ bytes' "edit did not read languages"
said '\[edit\] saved languages: [0-9]+ bytes, 8 lines' "the editor did not save languages"
said '\[shell\] line: "echo done"' "the keys did not go back to the shell"
if [ "$ARCH" = x86_64 ]; then
    said '\[ime\] words: 88533 readings' "ime did not read the kana method's words (/fonts/ime/ipadic.imewords) at its first kana key"
    grep -aqF '[ime] committed "私は"' "$LOG" || fail "kana's 1 did not commit 私は, the first phrase of \"watashihagakkouniikimasu\" (k234-k232-rest-1)"
    grep -aqF '[ime] committed "学校に行きます"' "$LOG" || fail "kana's space did not commit 学校に行きます, the rest converted"
    grep -aqF '[ime] committed "中"' "$LOG" || fail "kana did not offer 中 fifth for \"chuu\""
    grep -aqF '[shell] line: "echo 私は学校に行きます中"' "$LOG" || fail "the shell did not get \"echo 私は学校に行きます中\" from the kana method"
fi
grep -a 'has not answered for' "$LOG" && fail "a service stopped answering during the test"

# The x after the second cluster of line 2.
sed '2s/हिन्दी/हिन्दीx/' "$HERE/languages.txt" > "$LOG.want"
"$TFSTOOL" get "$DISK" languages > "$LOG.got" || fail "languages cannot be read off the disk"
cmp -s "$LOG.want" "$LOG.got" || fail "the x did not go after the word हिन्दी: Right did not move by clusters (see $LOG.got)"

# The rows, drawn on the host as each program draws them.
GEOMETRY=$(grep -aoE '\[term\] console [0-9]+x[0-9]+, in window [0-9]+, cells [0-9]+x[0-9]+, scale [0-9]+' "$LOG" | tail -n 1)
CELLS=$(echo "$GEOMETRY" | grep -oE 'cells [0-9]+x[0-9]+' | grep -oE '[0-9]+' | paste -sd ' ')
SCALE=$(echo "$GEOMETRY" | grep -oE 'scale [0-9]+$' | grep -oE '[0-9]+')
[ -n "$CELLS" ] && [ -n "$SCALE" ] || fail "the terminal did not say its cells' size"
ROWS="$LOG.rows"
mkdir -p "$ROWS"
# shellcheck disable=SC2086
cargo run -q --release --manifest-path "$ROOT/gui/Cargo.toml" --example rows -- term "$SCALE" $CELLS "$ROOT/fonts/disk" "$HERE/languages.txt" "$ROWS/term" \
    || fail "the terminal's rows could not be drawn on the host"
cargo run -q --release --manifest-path "$ROOT/gui/Cargo.toml" --example rows -- edit "$ROOT/fonts/disk" "$HERE/languages.txt" "$ROWS/edit" \
    || fail "the editor's rows could not be drawn on the host"
[ -s "$TERM_PPM" ] && [ -s "$EDIT_PPM" ] || fail "no pictures of the screen"
python3 -I "$HERE/check-rows.py" "$TERM_PPM" terminal "$ROWS"/term.[1-7].ppm || fail "the terminal did not draw the languages as they are drawn on the host"
python3 -I "$HERE/check-rows.py" "$EDIT_PPM" editor "$ROWS"/edit.[2-7].ppm || fail "the editor did not draw the languages as they are drawn on the host"
# The File menu, opened and closed before the picture, lay over the
# text's left edge: gone from it (the edge 6 wide, from the content's
# corner - the frame's + (1, 23) - under the 20-row menu bar).
AT=$(grep -aoE '\[display\] window 2 "edit languages" opened, [0-9]+x[0-9]+ at \([0-9]+, [0-9]+\)' "$LOG" | tail -n 1 | grep -oE '\([0-9]+, [0-9]+\)' | tr -d '(),')
set -- $AT
[ $# -eq 2 ] || fail "the display did not say where the editor's window is"
python3 -I "$HERE/check-pixels.py" "$EDIT_PPM" "$(($1 + 3)),$(($2 + 23 + 20 + 16))=283044:the editor's left edge, after the menu closed" \
    || fail "the closed menu was left in the editor's edge"
exit 0
