#!/bin/sh
# schedbench-test.sh - the threads and scheduling benchmark (K67, K95;
# journal entry 116), run on 1, 2 and 4 CPUs (SCHEDBENCH_CPUS: others).
#
#   usage: schedbench-test.sh IMAGE DISK LOG SCHEDBENCH
#
# SCHEDBENCH is schedbench.c (next to this script) built for x86_64. Each
# boot runs `with programs schedbench all N`. This checks that every
# measurement ran and that every program ended cleanly - never how fast
# they were: a busy host or an emulated CPU is slower, and that is not a
# failure. The numbers go to LOG.summary, a table for the journal, and
# are printed at the end.

set -u
IMAGE=$1
DISK=$2
LOG=$3
SCHEDBENCH=$4
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}

fail() {
    echo "FAIL: $1 (log: $LOG.$cpus)"
    exit 1
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

SUMMARY="$LOG.summary"
: > "$SUMMARY"
# SCHEDBENCH_CPUS chooses other machines: "8 12" for what many CPUs
# cost (K195).
for cpus in ${SCHEDBENCH_CPUS:-1 2 4}; do
    rm -f "$DISK"
    # 16 MiB: room for images' 6 MiB program (k212-images-2).
    "$TFSTOOL" mkfs "$DISK" 4096 > /dev/null && truncate -s 16M "$DISK" || fail "cannot make the disk"
    "$TFSTOOL" mkdir "$DISK" bin > /dev/null || fail "cannot make /bin on the disk"
    "$TFSTOOL" put "$DISK" bin/schedbench "$SCHEDBENCH" > /dev/null || fail "cannot put schedbench on the disk"
    # In /bin and signed, as a real disk's programs are (K106,
    # big-disks-hib-1): the shell checks each program it starts there
    # against /bin/signed, rather than nothing on a disk with no key.
    "$HERE/sign-disk.sh" "$DISK" || fail "cannot sign the disk"

    # ~~ waits up to 90 s for the line just entered: the benchmark takes a
    # few seconds under KVM, and several times that emulated.
    steps="$(keys 'echo == bench ==') ret ~ $(keys "with programs schedbench all $cpus") ret ~~ ~~ ~~"
    steps="$steps $(keys 'echo == end ==') ret ~ $(keys 'echo done') ret ~"

    echo "Booting x86_64 with $cpus CPU(s) for the threads and scheduling benchmark (log: $LOG.$cpus)..."
    DISK="$DISK" SMP=$cpus KEYS="$steps" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG.$cpus" 40

    tr -d '\r' < "$LOG.$cpus" > "$LOG.$cpus.text"
    T="$LOG.$cpus.text"
    grep -aq '^== end ==$' "$T" || fail "the steps did not all run"
    for what in "on $cpus CPUs" "yield [0-9]+ ns each" "handoff [0-9]+ ns one way" "pipe [0-9]+ ns round trip, 99th [0-9]+ ns" "create [0-9]+ us each" \
        "spawn [0-9]+ us each" "spawn steps: find [0-9]+ us, read [0-9]+ us, call [0-9]+ us" "images: a program file rewritten in place ran its new contents" "wake median [0-9]+ us, 99% [0-9]+ us, worst [0-9]+ us" "scale 1 thread [0-9]+ ms" \
        "scale 8 threads [0-9]+ ms" "fair done" "nice done" "inherit: a child of a program at nice 7 runs at nice 7" "pinned (skipped|2 threads)" \
        "loaded wake, [0-9]+ busy at nice 0: median" "loaded wake, [0-9]+ busy at nice 10: median" "wake split(, [0-9]+ busy: same CPU median| skipped)" "realtime: FIFO and RR 1..99.*RR interval 20 ms" "done in [0-9]+ ms"; do
        grep -aEq "schedbench: $what" "$T" || fail "no \"schedbench: $what\""
    done
    [ "$(grep -acE 'schedbench: busy 2000 ms, [0-9]+ ms cpu' "$T")" -eq 8 ] || fail "not all eight busy programs (fair, nice) reported"
    grep -aEq 'schedbench: (create|spawn) failed|spawn steps: (schedbench not found|.* could not be mapped|no pipe|the child.s times did not come)' "$T" && fail "a thread or a program could not be started, or the spawn steps could not be measured"
    # images-1: a kept program image is never started once its file has
    # changed (the check says the exit statuses it saw).
    grep -aE 'schedbench: images: failed' "$T" && fail "images-1: a rewritten program file did not run its new contents (or could not be checked)"
    # k212-images-2: a program past one MAP, from the file service's image
    # in pieces, every start; rewritten in place, its new contents.
    grep -aqE 'schedbench: images: a program of [0-9]+ bytes, past one MAP, ran its new contents \(the file service.s image 3 of 3\)' "$T" ||
        fail "k212-images-2: a program past one MAP was not started from the file service's image each time, or ran stale contents: $(grep -a 'images: big' "$T" | head -1)"
    # k212-shared-images-1: a second spawner is given the file service's
    # image of a program its parent started (the test disk is TaajFS,
    # whose service keeps them) - every one of the three, all four starts;
    # and one told not to ask reads the file, then starts from its own.
    [ "$(grep -acE 'schedbench: images: a second spawner, the file service.s image: .*\(the file service.s image 4, its own kept 0\)' "$T")" -eq 3 ] || fail "k212-shared-images-1: a second spawner was not given the file service's image"
    [ "$(grep -acE 'schedbench: images: a second spawner, reading itself: .*\(the file service.s image 0, its own kept 3\)' "$T")" -eq 3 ] || fail "k212-shared-images-1: a second spawner told not to ask the file service did not read and keep the file"
    # K253: every check of the real-time calls says what failed.
    # K251's Linux comparison: two pipes between two threads.
    grep -aE 'schedbench: pipe not measured' "$T" && fail "a byte could not go there and back through two pipes"
    grep -aEq 'schedbench: realtime: .* failed' "$T" && fail "a real-time call (K253) did not do what POSIX and the ceiling say"
    # K256: a machine of hyper-threads (`QEMU_ARGS="-smp 4,sockets=1,
    # cores=2,threads=2" SCHEDBENCH_CPUS=4 SCHEDBENCH_CORES=2`): the
    # kernel must have read its cores. Not set in the usual run.
    if [ -n "${SCHEDBENCH_CORES:-}" ]; then
        grep -aEq "\[smp\] topology: $cpus CPUs on $SCHEDBENCH_CORES cores" "$T" || fail "the kernel did not find $SCHEDBENCH_CORES cores (K256)"
    fi
    # K256: NUMA nodes (`QEMU_ARGS="-object memory-backend-ram,id=m0,
    # size=256M -object memory-backend-ram,id=m1,size=256M -numa node,
    # nodeid=0,cpus=0-1,memdev=m0 -numa node,nodeid=1,cpus=2-3,memdev=m1"
    # SCHEDBENCH_CPUS=4 SCHEDBENCH_NODES=2`): the kernel read the SRAT and
    # placed every CPU on its node.
    if [ -n "${SCHEDBENCH_NODES:-}" ]; then
        grep -aEq "\[smp\] NUMA: $SCHEDBENCH_NODES nodes, $cpus of $cpus CPUs placed" "$T" || fail "the kernel did not place the CPUs on $SCHEDBENCH_NODES nodes (K256)"
    fi
    grep -aq '"schedbench" exited with code 0' "$T" || fail "schedbench did not exit with code 0"
    grep -aE '"schedbench" (killed|ended by signal)' "$T" && fail "a schedbench program was killed"
    grep -aiE 'panicked at|kernel panic|page fault in kernel' "$T" && fail "the kernel failed"

    # Priorities and affinity (K20, journal entry 124) as behaviour, with
    # generous limits: on one or two CPUs the two programs at nice 0 keep
    # them, so the two at nice 10 get under a quarter of what they get;
    # pinned to one CPU, two busy threads get at most three quarters of
    # what they get free. (On four CPUs all four busy programs run.)
    nice_section=$(sed -n '/schedbench: fair done/,/schedbench: nice done/p' "$T")
    nice0=$(echo "$nice_section" | grep -aEo 'busy 2000 ms, [0-9]+ ms cpu at nice 0' | awk '{s += $4} END {print s + 0}')
    nice10=$(echo "$nice_section" | grep -aEo 'busy 2000 ms, [0-9]+ ms cpu at nice 10' | awk '{s += $4} END {print s + 0}')
    if [ $cpus -le 2 ]; then
        [ $((nice10 * 4)) -lt "$nice0" ] || fail "at nice 10 two programs got $nice10 ms against $nice0 at nice 0: priorities did not hold"
    fi
    if [ $cpus -ge 2 ]; then
        pinned=$(grep -aEo 'pinned 2 threads to CPU 0: [0-9]+ ms cpu in 1000 ms; free: [0-9]+' "$T" | grep -Eo '[0-9]+' | sed -n 3p)
        free=$(grep -aEo 'pinned 2 threads to CPU 0: [0-9]+ ms cpu in 1000 ms; free: [0-9]+' "$T" | grep -Eo '[0-9]+' | sed -n 5p)
        [ $((pinned * 4)) -le $((free * 3)) ] || fail "pinned to CPU 0 two threads got $pinned ms, free $free ms: the affinity did not hold"
    fi

    # One column of the table: this boot's numbers.
    v() { grep -aEo "schedbench: $1" "$T" | head -1 | grep -Eo "[0-9]+(\.[0-9]+)?" | sed -n "${2:-1}p"; }
    cpu_shares=$(grep -aEo 'busy 2000 ms, [0-9]+ ms cpu' "$T" | awk '{print $4}' | tr '\n' ' ' | sed 's/ $//')
    {
        echo "cpus=$cpus"
        echo "yield_ns=$(v 'yield [0-9]+')"
        echo "gone_ns=$(v 'gone [0-9]+ ns median, 99% [0-9]+' 1)/$(v 'gone [0-9]+ ns median, 99% [0-9]+' 3)"
        echo "handoff_ns=$(v 'handoff [0-9]+')"
        echo "pipe_ns=$(v 'pipe [0-9]+ ns round trip, 99th [0-9]+' 1)/$(v 'pipe [0-9]+ ns round trip, 99th [0-9]+' 3)"
        echo "create_us=$(v 'create [0-9]+')"
        echo "spawn_us=$(v 'spawn [0-9]+')"
        # K212's step 1: the start taken apart (schedbench.c says how).
        steps=$(grep -aEo 'spawn steps: find [0-9]+ us, read [0-9]+ us, call [0-9]+ us \(init and kernel at least -?[0-9]+ us\), call to waitpid [0-9]+ us; with a pipe: call [0-9]+ us, to the child.s main [0-9]+ us, exit to waitpid [0-9]+' "$T" | head -1 | grep -Eo -- '-?[0-9]+')
        echo "spawn_steps_us=$(echo $steps | awk '{print $1 "/" $2 "/" $4 "/" $5 " - piped " $7 "/" $8}')"
        # k212-shared-images-1: a second spawner's first start - given the
        # file service's image, and reading the file itself (as before) -
        # each the median of three; and its fourth start (the file
        # service's image again / its own kept image).
        med() { grep -aEo "second spawner, $1: first start [0-9]+ us, fourth [0-9]+" "$T" | grep -Eo '[0-9]+' | sed -n "$2~2p" | sort -n | sed -n 2p; }
        echo "second_us=$(med 'the file service.s image' 1)/$(med 'reading itself' 1); fourth $(med 'the file service.s image' 2)/$(med 'reading itself' 2)"
        echo "wake_us=$(v 'wake median [0-9]+ us, 99% [0-9]+ us, worst [0-9]+' 1)/$(v 'wake median [0-9]+ us, 99% [0-9]+ us, worst [0-9]+' 3)/$(v 'wake median [0-9]+ us, 99% [0-9]+ us, worst [0-9]+' 4)"
        echo "scale1_ms=$(v 'scale 1 thread [0-9]+' 2)"
        echo "scale4=$(grep -aEo 'scale 4 threads [0-9]+ ms, [0-9]+\.[0-9]+ times' "$T" | grep -Eo '[0-9]+\.[0-9]+')"
        echo "scale8=$(grep -aEo 'scale 8 threads [0-9]+ ms, [0-9]+\.[0-9]+ times' "$T" | grep -Eo '[0-9]+\.[0-9]+')"
        echo "fair_cpu_ms=$(echo "$cpu_shares" | cut -d' ' -f1-4)"
        echo "nice_cpu_ms=$(echo "$nice_section" | grep -aEo 'busy 2000 ms, [0-9]+ ms cpu at nice [0-9]+' | awk '{printf "%s%s(%s) ", sep, $4, $9}' | sed 's/ $//')"
        echo "pinned_ms=$(grep -aEo 'pinned 2 threads to CPU 0: [0-9]+ ms cpu in 1000 ms; free: [0-9]+' "$T" | grep -Eo '[0-9]+' | awk 'NR==3{p=$1} NR==5{f=$1} END {print (p == "" ? "-" : p "/" f)}')"
        echo "loaded0=$(grep -aEo 'loaded wake, [0-9]+ busy at nice 0: median [0-9]+ us, worst [0-9]+' "$T" | grep -Eo '[0-9]+' | awk 'NR==3{m=$1} NR==4{w=$1} END {print m "/" w}')"
        # K252: a loaded wake-up to the waker's own CPU, to another, and
        # to another with nothing busy (medians, us).
        echo "split=$(grep -aEo 'wake split, [0-9]+ busy: same CPU median [0-9]+ us, worst [0-9]+ us; other CPU median [0-9]+ us, worst [0-9]+ us; other CPU, none busy: median [0-9]+' "$T" | grep -Eo '[0-9]+' | awk 'NR==2{s=$1} NR==4{o=$1} NR==6{i=$1} END {print (s == "" ? "-" : s "/" o "/" i)}')"
        echo "loaded10=$(grep -aEo 'loaded wake, [0-9]+ busy at nice 10: median [0-9]+ us, worst [0-9]+' "$T" | grep -Eo '[0-9]+' | awk 'NR==3{m=$1} NR==4{w=$1} END {print m "/" w}')"
    } >> "$SUMMARY"
done

# The table, one column per number of CPUs.
python3 -I - "$SUMMARY" "${TAAJ_ACCEL:-tcg}" <<'EOF'
import sys
runs, run = [], {}
for line in open(sys.argv[1]):
    key, _, value = line.strip().partition("=")
    if key == "cpus" and run:
        runs.append(run); run = {}
    run[key] = value
runs.append(run)
rows = [("CPUs", "cpus", ""), ("yield (a switch)", "yield_ns", " ns"),
        ("a sleep already over: median/99%", "gone_ns", " ns"), ("hand-off, one way", "handoff_ns", " ns"),
        ("thread made and joined", "create_us", " us"), ("program started and waited for", "spawn_us", " us"),
        ("... find/read/init and kernel/to waitpid - piped: to main/exit to waitpid", "spawn_steps_us", " us"),
        ("a second spawner's first start, given the file service's image/reading itself; its fourth", "second_us", " us"),
        ("wake-to-run: median/99%/worst", "wake_us", " us"), ("arithmetic, 1 thread", "scale1_ms", " ms"),
        ("... on 4 threads: speed-up", "scale4", "x"), ("... on 8 threads: speed-up", "scale8", "x"),
        ("4 busy programs, 2 s: CPU each", "fair_cpu_ms", " ms"),
        ("same, two at nice 10: CPU each (nice)", "nice_cpu_ms", " ms"),
        ("2 threads pinned to CPU 0 / free: CPU", "pinned_ms", " ms"),
        ("wake, every CPU busy at nice 0: median/worst", "loaded0", " us"),
        ("wake, every CPU busy at nice 10: median/worst", "loaded10", " us"),
        ("busy wake to the same CPU/another/another idle: median", "split", " us")]
print(f"schedbench ({sys.argv[2]}):")
print("| " + " | ".join(r[0] for r in rows[:1]) + " | " + " | ".join(f"{r['cpus']}" for r in runs) + " |")
print("|---|" + "---|" * len(runs))
for name, key, unit in rows[1:]:
    print(f"| {name} | " + " | ".join(f"{r.get(key, '?')}{unit}" for r in runs) + " |")
EOF
echo "the threads and scheduling benchmark ran on 1, 2 and 4 CPUs; every measurement printed, every program ended cleanly"
