#!/bin/sh
# python-suite.sh - CPython's own tests (its Lib/test, regrtest) run on
# TheTaaJ, some modules of it (K264). Not a pass-or-fail test: what each
# module's unittest counted - tests run, failures, errors, skips - is
# printed, and each module's whole output is taken off the disk into
# LOG.work/out/NAME.txt, to read. The journal (k264-1) has the counts and
# the reasons for what fails.
#
#   usage: python-suite.sh ARCH IMAGE DISK LOG ROOT TESTS...
#
#   ARCH   x86_64 or aarch64
#   IMAGE  the ISO (x86_64) or the kernel image (aarch64)
#   DISK   the disk to make and boot with
#   ROOT   tools/build-python.sh's root for ARCH: bin/python3 and
#          lib/python3.14; its tests are in ROOT/../Python-3.14.4/Lib/test
#   TESTS  the test modules: test_json test_re ... (a package's own
#          modules too: test_asyncio.test_tasks)
#   SH     (in the environment) the sh program for ARCH
#   WAITS  (in the environment) how many 90-second waits the run may
#          take (default 6: nine minutes)
#   IGNORE (in the environment) test cases left out of every module,
#          regrtest's `-i PATTERN` for each word (k264-2): a test
#          that hangs on TheTaaJ - test_threading's
#          test_main_thread_after_fork_from_dummy_thread (k264-1) - would
#          else take the module's whole time limit and its counts
#   LIMIT  (in the environment) each module's time limit in seconds
#          (default 420, seven minutes), on the disk's /r/limit
#
# Each module runs as its own `python3 -m test -v NAME` (suite.py), with
# its time limit: one that hangs is stopped, and the rest still run. The
# names go to suite.py in a file, /r/names: a program's arguments are at
# most 4 KiB here (sysconf's ARG_MAX, one start message), and 80 module
# names are more (k264-4).

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
PYROOT=$5
shift 5
TESTS="$*"
SH=${SH:?the sh program, built for $ARCH}
WAITS=${WAITS:-6}
IGNORE=${IGNORE:-}
LIMIT=${LIMIT:-420}
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
TESTDIR=$PYROOT/../Python-3.14.4/Lib/test

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

[ -n "$TESTS" ] || fail "no test modules named"
[ -x "$PYROOT/bin/python3" ] || fail "no $PYROOT/bin/python3: make python64 (or python-aarch64) first"
[ -d "$TESTDIR" ] || fail "no $TESTDIR"
case $LIMIT in ''|*[!0-9]*) fail "LIMIT is not a number of seconds: $LIMIT" ;; esac
[ "$LIMIT" -gt 30 ] || fail "LIMIT must be more than 30 seconds (regrtest's own limit is 20 less)"
WORK=$(cd "$(dirname "$LOG")" && pwd)/$(basename "$LOG").work
rm -rf "$WORK"
mkdir -p "$WORK/r" "$WORK/out"

# The test package, with its bytecode as the rest of the library's
# (unchecked-hash: the disk's times are not the host's). Some of its
# files are not Python on purpose (bad syntax, bad encodings): compileall
# says so and goes on.
cp -r "$TESTDIR" "$WORK/test" || fail "cannot copy $TESTDIR"
find "$WORK/test" -name __pycache__ -prune -exec rm -rf {} +
python3 -I -m compileall -q -j 0 --invalidation-mode unchecked-hash -d /lib/python3.14/test "$WORK/test" > "$WORK/compileall.log" 2>&1

cat > "$WORK/r/suite.py" <<'EOF'
import os, re, subprocess, sys, time

# CPython's own tests, each module run by its own regrtest
# (python3 -m test -v NAME), one after another, each as a program of
# its own with a time limit: its whole output in /r/out/NAME.txt, and
# a line here with what unittest counted.
OUT = os.environ.get("SUITE_OUT", "/r/out")
LIMIT = int(os.environ.get("SUITE_LIMIT", "420"))
if os.path.exists("/r/limit"):
    LIMIT = int(open("/r/limit").read())
os.makedirs(OUT, exist_ok=True)
# The tests' temporary files on the disk, not in /tmp: TheTaaJ's /tmp
# is in memory, 256 files and 8 MiB at most, and test_os alone makes
# more (k264-1). regrtest works in a directory there too.
TMP = os.environ.get("SUITE_TMP", "/r/tmp")
os.makedirs(TMP, exist_ok=True)
os.environ["TMPDIR"] = TMP
# Test cases left out of every module (python-suite.sh's IGNORE): one
# pattern a line in /r/ignore, each given to regrtest as -i.
IGNORED = []
if os.path.exists("/r/ignore"):
    for pattern in open("/r/ignore").read().split():
        IGNORED += ["-i", pattern]


def counts(text):
    ran = re.findall(r"^Ran (\d+) tests? in", text, re.M)
    ran = sum(int(n) for n in ran)
    said = {}
    for line in re.findall(r"^(?:OK|FAILED) \(([^)]*)\)", text, re.M):
        for part in line.split(", "):
            name, _, n = part.partition("=")
            said[name] = said.get(name, 0) + int(n)
    result = re.findall(r"^Result: (.*)$", text, re.M)
    return ran, said, result[-1] if result else "none"


# The modules: named here, or one a line in a file given as @FILE (the
# arguments a program is given are at most 4 KiB: k264-4).
NAMES = []
for word in sys.argv[1:]:
    NAMES += open(word[1:]).read().split() if word.startswith("@") else [word]

for name in NAMES:
    path = os.path.join(OUT, name + ".txt")
    start = time.monotonic()
    with open(path, "w") as out:
        try:
            done = subprocess.run([sys.executable, "-m", "test", "-v", "--timeout", str(LIMIT - 20), *IGNORED, name],
                                  stdout=out, stderr=subprocess.STDOUT, timeout=LIMIT)
            code = done.returncode
        except subprocess.TimeoutExpired:
            code = "timed out"
    took = time.monotonic() - start
    ran, said, result = counts(open(path, errors="replace").read())
    print(f"suite: {name}: ran {ran}, failures {said.get('failures', 0)}, errors {said.get('errors', 0)}, "
          f"skipped {said.get('skipped', 0)}, expected failures {said.get('expected failures', 0)}; "
          f"result {result}, exit {code}, {took:.0f} s", flush=True)
print("suite: done", flush=True)
EOF
echo "python3 /r/suite.py @/r/names" > "$WORK/r/run"
for name in $TESTS; do echo "$name"; done > "$WORK/r/names"
echo "$LIMIT" > "$WORK/r/limit"
for pattern in $IGNORE; do echo "$pattern"; done > "$WORK/r/ignore"

put() {
    "$TFSTOOL" put "$DISK" "$1" "$2" > /dev/null || fail "cannot put $1 on the disk"
}
directory() {
    "$TFSTOOL" mkdir "$DISK" "$1" > /dev/null 2>&1 || true
}
put_tree() { # put_tree FROM TO: every file under FROM, at TO on the disk
    (cd "$1" && find . -type d | sort) | while read -r d; do
        [ "$d" = . ] || directory "$2/${d#./}"
    done
    (cd "$1" && find . -type f | sort) | while read -r f; do
        put "$2/${f#./}" "$1/${f#./}" || exit 1
    done
}

# 384 MiB: Python and its library (32 MB), its tests with their bytecode
# (about 70 MB), and room for what the tests write.
BLOCKS=98304
rm -f "$DISK"
"$TFSTOOL" mkfs "$DISK" "$BLOCKS" > /dev/null && truncate -s 384M "$DISK" || fail "cannot make the disk"
put sh "$SH"
directory bin
put bin/python3 "$PYROOT/bin/python3"
directory lib
directory lib/python3.14
put_tree "$PYROOT/lib/python3.14" lib/python3.14 || fail "cannot put the standard library on the disk"
directory lib/python3.14/test
put_tree "$WORK/test" lib/python3.14/test || fail "cannot put the tests on the disk"
directory r
put r/suite.py "$WORK/r/suite.py"
put r/run "$WORK/r/run"
put r/names "$WORK/r/names"
put r/limit "$WORK/r/limit"
[ -s "$WORK/r/ignore" ] && put r/ignore "$WORK/r/ignore"

steps="$(keys 'time source /r/run') ret"
n=0
while [ $n -lt "$WAITS" ]; do steps="$steps ~~"; n=$((n + 1)); done
steps="$steps $(keys 'echo done') ret ~"

echo "Booting $ARCH to run CPython's tests: $TESTS${IGNORE:+ (left out: $IGNORE)} (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$steps" SLOTS=2 MEMORY=1G QEMU_ARGS="-smp 2 -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 600
else
    DISK="$DISK" SMP=2 MEMORY=1G KEYS="$steps" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 600
fi

for name in $TESTS; do
    "$TFSTOOL" get "$DISK" "r/out/$name.txt" > "$WORK/out/$name.txt" 2> /dev/null || rm -f "$WORK/out/$name.txt"
done
sed -e 's/\x1b\[[0-9;]*m//g' -e 's/\r$//' "$LOG" | grep -a '^suite: ' | tee "$WORK/counts"
grep -q '^suite: done' "$WORK/counts" || fail "suite.py did not get to its end (each module's output so far: $WORK/out)"
echo "CPython's tests on TheTaaJ ($ARCH): each module's output in $WORK/out"
exit 0
