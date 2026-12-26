#!/bin/sh
# ps-leftovers-test.sh - check-boot.sh's comparison of the first and the
# last `ps` (ps-leftovers.awk), on made-up logs in the real format: each
# known difference passes alone and together with the others, and a
# leak beside them is still caught (checkboot-leftovers-1).
#
#   usage: ps-leftovers-test.sh        (run by make kernel64-test)

AWK=$(dirname "$0")/ps-leftovers.awk
# The cases run in pipelines (subshells): failures are kept in a file.
FAILED=$(mktemp)
trap 'rm -f "$FAILED"' EXIT

# One `ps` table. $1: the channels line's count; then "pid name handles"
# for each process, as boot64-test's first `ps` (refresh-live2's, 2026-12-26).
table() {
    channels=$1; shift
    echo "  PID  NAME        STATE           CPU  HANDLES"
    count=0
    for row in "$@"; do
        set -- $row
        printf '%5d  %-11s running         0.004 s %8d\n' "$1" "$2" "$3"
        count=$((count + 1))
    done
    echo "$count processes, 37 threads, $channels channels"
}

# A log's tables: $1 the channels line's count, [last: $2 the TaajFS
# fs's pid,] then the handles of fs (the TaajFS one), power, settingsd,
# logd, blk, net and the shell; any more arguments are more processes.
first() {
    c=$1; shift
    fs=$1 power=$2 settingsd=$3 logd=$4 blk=$5 net=$6 shell=$7; shift 7
    table "$c" "50 init 369" "57 blk $blk" "58 fs $fs" "59 fs 8" "63 logd $logd" "67 settingsd $settingsd" "74 shell $shell" "76 net $net" "77 power $power" "$@"
}
last() { c=$1; p=$2; shift 2; first "$c" "$@" | sed "s/^   58  fs /$(printf '%5d' "$p")  fs /"; }
WATCHED='[power] settingsd is back: power.* watched again'
# The test's own fs restart (`fs stall 6`, EXPECT_GIVEN), as logged.
RESTART='[fs] asked to stall: answering nothing for 600 ticks
[init] fs has not answered for 4 s - stopping it
[init] fs ended with code -1001 - restarting it'
# An fs that ended with no test asking: a crash.
UNASKED='[init] fs ended with code -6 - restarting it'

# expect NAME pass|leak LOG-ON-STDIN
expect() {
    out=$(awk -f "$AWK")
    verdict=$(printf '%s\n' "$out" | tail -1)
    case $verdict in
        pass) got=pass ;;
        *) got=leak ;;
    esac
    if [ "$got" = "$2" ]; then
        echo "ps-leftovers: ok: $1 ($verdict)"
    else
        echo "ps-leftovers: FAIL: $1: wanted $2, got:"; printf '%s\n' "$out" | sed 's/^/    /'
        echo "$1" >> "$FAILED"
    fi
}

# The usual: fs restarted (58 -> 423), its four images; nothing else.
{ first 184 27 17 11 5 9 16 22; echo "$RESTART"; last 184 423 31 17 11 5 9 16 22; } | expect "restarted fs's images alone" pass
# Power's late watch alone (fs not restarted, as before k212-shared-images-1).
{ first 183 27 17 11 5 9 16 22; echo "$WATCHED"; last 184 58 27 18 12 5 9 16 22; } | expect "late watch alone" pass
# The two together (TheJat-WSL's mails 501, 503: k251f2-boot64-fail).
{ first 183 27 17 11 5 9 16 22; echo "$WATCHED"; echo "$RESTART"; last 184 423 31 18 12 5 9 16 22; } | expect "late watch and restarted fs" pass
# ... and with the shell's kept images (images-1), as the watch's rule allowed.
{ first 183 27 17 11 5 9 16 22; echo "$WATCHED"; echo "$RESTART"; last 184 423 31 18 12 5 9 16 25; } | expect "late watch, restarted fs, shell's images" pass
# The two together, with no "watched again" line: not the late watch.
{ first 183 27 17 11 5 9 16 22; echo "$RESTART"; last 184 423 31 18 12 5 9 16 22; } | expect "one channel more without power's line" leak
# The two together and one more handle elsewhere (net +1).
{ first 183 27 17 11 5 9 16 22; echo "$WATCHED"; echo "$RESTART"; last 184 423 31 18 12 5 9 17 22; } | expect "late watch, restarted fs, net +1" leak
# Another process one channel more (net), no watch.
{ first 184 27 17 11 5 9 16 22; echo "$RESTART"; last 185 423 31 17 11 5 9 17 22; } | expect "net one channel more" leak
# Power two more, settingsd one (one channel more): not the watch.
{ first 183 27 17 11 5 9 16 22; echo "$WATCHED"; echo "$RESTART"; last 184 423 31 19 12 5 9 16 22; } | expect "power +2" leak
# Power one more, settingsd two (one channel more): not the watch.
{ first 183 27 17 11 5 9 16 22; echo "$WATCHED"; echo "$RESTART"; last 184 423 31 18 13 5 9 16 22; } | expect "settingsd +2" leak
# Two watches' worth (power +2, settingsd +2, two channels more).
{ first 182 27 17 11 5 9 16 22; echo "$WATCHED"; echo "$RESTART"; last 184 423 31 19 13 5 9 16 22; } | expect "power +2, settingsd +2" leak
# The pair, but fs ended unasked (a crash, not the test's step).
{ first 183 27 17 11 5 9 16 22; echo "$WATCHED"; echo "$UNASKED"; last 184 423 31 18 12 5 9 16 22; } | expect "late watch, fs restarted unasked" leak
# The test's restart, then an unasked one before the last ps.
{ first 183 27 17 11 5 9 16 22; echo "$WATCHED"; echo "$RESTART"; echo "$UNASKED"; last 184 425 31 18 12 5 9 16 22; } | expect "late watch, an asked restart then an unasked one" leak
# A new fs pid with no restart logged at all: not the test's step.
{ first 183 27 17 11 5 9 16 22; echo "$WATCHED"; last 184 423 31 18 12 5 9 16 22; } | expect "late watch, new fs pid, no restart logged" leak
# The restarted fs five more, with the watch: one handle unaccounted for.
{ first 183 27 17 11 5 9 16 22; echo "$WATCHED"; echo "$RESTART"; last 184 423 32 18 12 5 9 16 22; } | expect "late watch, restarted fs +5" leak
# The restarted fs five more and a channel (no watch).
{ first 184 27 17 11 5 9 16 22; echo "$RESTART"; last 185 423 32 17 11 5 9 16 22; } | expect "restarted fs +5, one channel more" leak
# fs four more but not restarted, with the watch: not the images.
{ first 183 27 17 11 5 9 16 22; echo "$WATCHED"; last 184 58 31 18 12 5 9 16 22; } | expect "late watch, fs +4 not restarted" leak
# A log write on its way at the last ps, with the restarted fs's images
# (logd +1, fs +2 +4, blk +2, two channels more).
{ first 184 27 17 11 5 9 16 22; echo "$RESTART"; last 186 423 33 17 11 6 11 16 22; } | expect "write on its way at the last ps, restarted fs" pass
# ... and the late watch too.
{ first 183 27 17 11 5 9 16 22; echo "$WATCHED"; echo "$RESTART"; last 186 423 33 18 12 6 11 16 22; } | expect "write on its way, late watch, restarted fs" pass
# Writes in flight at the first ps (m4-all-1: logd -1, fs -5, blk -4,
# four channels fewer), the restarted fs's images on top.
{ first 188 32 17 11 6 13 16 22; echo "$RESTART"; last 184 423 31 17 11 5 9 16 22; } | expect "writes in flight at the first ps, restarted fs" pass
# ... with the watch (three channels fewer in all).
{ first 187 32 17 11 6 13 16 22; echo "$WATCHED"; echo "$RESTART"; last 184 423 31 18 12 5 9 16 22; } | expect "writes in flight, late watch, restarted fs" pass
# Fewer at the end, but net fewer too: not the write path.
{ first 188 32 17 11 6 13 17 22; echo "$RESTART"; last 184 423 31 17 11 5 9 16 22; } | expect "fewer at the end with net" leak
# A process more at the end.
{ first 184 27 17 11 5 9 16 22; echo "$RESTART"; last 184 423 31 17 11 5 9 16 22 "99 cat 3"; } | expect "a process more" leak
# A thread more at the end.
{ first 184 27 17 11 5 9 16 22; echo "$RESTART"; last 184 423 31 17 11 5 9 16 22 | sed 's/ 37 threads/ 38 threads/'; } | expect "a thread more" leak

if [ -s "$FAILED" ]; then
    echo "ps-leftovers-test: FAILED"
    exit 1
fi
echo "ps-leftovers-test: passed"
