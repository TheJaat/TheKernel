# ps-leftovers.awk - did running programs leave something behind?
#
#   tr -d '\r' < LOG | awk -f ps-leftovers.awk
#
# Reads a boot log with `ps` typed before any program is run and again
# after the last (check-boot.sh's EXPECT steps), and compares the first
# table with the last: the processes, threads and channels in all, and
# each process's handles, summed by name. Prints one line for each
# known difference it lets through ("excused: ..."), then its verdict:
# "pass", or "leak: ..." with what was left over.
#
# A leak is processes, threads or channels more (or fewer) at the end.
# Handles that are not channels are not compared - the shell keeps the
# images of programs it ran (images-1), and memory objects come and go
# - unless a difference in channels is let through: then every handle
# must be accounted for, since that is what shows the difference is
# the known one and not a leak beside it.
#
# Each known difference is recognised on its own and taken away, and
# what is left is judged as if it had never been there - so two of
# them in one boot pass, as each would alone (checkboot-leftovers-1:
# power's late watch and a restarted fs's images in the same boot
# failed, since the watch's rule wanted no other process changed).
#
# 1. Power's watch of its settings made late (full-1220-fix-2). When
#    settingsd does not answer power's watch in time at the start,
#    power keeps its defaults and asks again 2 s later; if the first
#    `ps` falls in between, the watch's channel - one end in power, one
#    in settingsd - is made after it. Taken away only as exactly that:
#    power's "watched again" line logged before the last `ps`, power
#    and settingsd one handle more each, one channel more.
#
# 2. The restarted file service's program images (k212-shared-images-1,
#    checkboot-leftovers-1). The test crashes and stalls fs between the
#    two `ps`, so the last table's fs is a new process. Every program
#    started from the disk since gets its image from fs's MAP cache, a
#    sealed copy fs keeps - a memory object, not a channel - and the
#    test starts four after fs's last restart: bin/ls, bin/write, bin/rm
#    and bin/forever (seen in a boot that said each copy kept,
#    checkboot-leftovers-1; the PC's and AArch64's steps alike). The
#    fs of the first `ps` has made none yet: no program has run. So a
#    restarted fs holds FS_RESTART_IMAGES handles more. When a table's
#    fs is gone from the last, and every fs restart logged between the
#    two `ps` came after the test asked for it ("[fs] asked to crash" or
#    "asked to stall" since the restart before; an fs that ended unasked
#    is a bug to see, not a difference to excuse), that many are taken
#    from fs's difference, and what is left of it is judged as any other
#    process's (+5 leaves one unaccounted for). It matters only where
#    every handle is counted, below: with no channel difference handles
#    are not compared, so then it is not said.
#
# What is left must then be one of:
#
#  - nothing: no channel more or fewer. (If a difference above was
#    taken away, no other handle may differ either, but the shell's.)
#
#  - a log write on its way at one `ps` and not at the other (K136,
#    K?-ps-channels): two channels, logd one handle, fs two, the disk's
#    driver two or one (one while it flushes: night-c2), the same sign;
#    nobody else's handles changed.
#
#  - writes in flight at the first `ps`, done by the last (m4-all-1):
#    channels fewer at the end, and the only handles that differ fewer
#    in logd, fs and a disk's driver (the write path), and the shell's.
#
# The same processes and threads both times, always.

BEGIN { FS_RESTART_IMAGES = 4 }

/PID  NAME +STATE +CPU +HANDLES/ { inside = 1; n++; next }
inside && /^[0-9]+ processes, [0-9]+ threads, [0-9]+ channels/ {
    sum[n] = $1 " processes, " $3 " threads"; channels[n] = $5; inside = 0; next }
inside && NF >= 6 && $1 ~ /^[0-9]+$/ && $NF ~ /^[0-9]+$/ {
    handles[n, $2] += $NF; names[$2] = 1; pid[n, $2 " " $1] = 1; pids[$2 " " $1] = $2; next }
n == 1 && !inside && /^\[power\] settingsd is back: power\.\* watched again/ { again = 1 }
# fs's restarts between the two `ps`, and whether each was asked for:
# the test crashes fs on purpose (`with files poisoned`, EXPECT_POISON:
# "[fs] asked to crash", three times) and stalls it until init stops it
# (`fs stall 6`, EXPECT_GIVEN: "[fs] asked to stall"). Not anchored: on
# AArch64 the log is the screen, and an echo may come first.
n == 1 && !inside && /\[fs\] asked to (crash|stall)/ { asked = 1 }
n == 1 && !inside && /\[init\] fs ended with code -?[0-9]+ - restarting it/ { if (asked) restarts_asked++; else restarts_unasked++; asked = 0 }

END {
    if (n < 2) { print "leak: fewer than two ps tables"; exit }
    if (sum[1] != sum[n]) { print "leak: " sum[1] " at the first ps, " sum[n] " at the last"; exit }
    d = channels[n] - channels[1]
    for (name in names) diff[name] = handles[n, name] - handles[1, name]
    watch = 0; images = ""

    if (again && diff["power"] == 1 && diff["settingsd"] == 1) {
        d -= 1; diff["power"] = 0; diff["settingsd"] = 0; watch = 1
        print "excused: one channel more - power's watch of its settings, made after the first ps (settingsd answered late)"
    }

    restarted = 0
    for (p in pids) if (pids[p] == "fs" && pid[1, p] && !pid[n, p]) restarted = 1
    if (restarted && restarts_asked > 0 && restarts_unasked == 0) {
        diff["fs"] -= FS_RESTART_IMAGES
        images = "excused: " FS_RESTART_IMAGES " handles more in the restarted fs - the program images its MAP cache keeps for the programs started since (memory objects, not channels)"
    }

    if (d == 0) {
        if (watch) {
            for (name in diff)
                if (diff[name] != 0 && name != "shell") { print "leak: " name " holds " sprintf("%+d", diff[name]) " handles beyond the known differences"; exit }
            if (images != "") print images
        }
        print "pass"; exit
    }

    if (d == 2 || d == -2) {
        s = d / 2; driver = ""; logd = 0; fs = 0; other = ""
        for (name in diff) {
            c = diff[name]
            if (c == 0) continue
            if (name == "logd" && c == s) { logd = 1; continue }
            if (name == "fs" && c == 2 * s) { fs = 1; continue }
            if (name ~ /^(blk|ahci|nvme|usb)$/ && (c == 2 * s || c == s) && driver == "") { driver = name; continue }
            other = name
        }
        if (other == "" && logd && fs && driver != "") {
            if (images != "") print images
            print "excused: the channels differ by a log write on its way at " (s > 0 ? "the last" : "the first") " ps, through logd, fs and " driver
            print "pass"; exit
        }
    }

    if (d < 0) {
        fewer = ""; other = ""
        for (name in diff) {
            c = diff[name]
            if (c == 0 || name == "shell") continue
            if (c < 0 && name ~ /^(logd|fs|blk|ahci|nvme|usb|usbstorage)$/) { fewer = fewer " " name; continue }
            other = name
        }
        if (other == "" && fewer != "") {
            if (images != "") print images
            print "excused: writes in flight at the first ps, done by the last - " (-d) " channel(s) fewer at the end, in" fewer
            print "pass"; exit
        }
    }

    print "leak: " sprintf("%+d", d) " channel(s) at the last ps beyond the known differences"
}
