#!/bin/sh
# python-test.sh - Python running on TheTaaJ (K264): `python3 -c`, then
# a script that uses the language and the standard library - numbers,
# text, a dictionary, a class, an exception, a file written and read
# back, a directory listed, JSON, a regular expression, SHA-256, zlib,
# dates, threads, a subprocess - each line printed beside what the
# host's Python works out for the same script, which must be the same.
# Then a script that fails: Python's traceback, and its exit code 1.
#
#   usage: python-test.sh ARCH IMAGE DISK LOG ROOT
#
#   ARCH   x86_64 or aarch64
#   IMAGE  the ISO (x86_64) or the kernel image (aarch64)
#   DISK   the disk to make and boot with
#   ROOT   tools/build-python.sh's root for ARCH: bin/python3 and
#          lib/python3.14
#   SH     (in the environment) the sh program for ARCH: /sh, which
#          subprocess's shell=True runs, as on the system's own disk
#
# The disk: /sh, /bin/python3, /lib/python3.14 (the standard library), and
# /p with the scripts and /p/run, which the shell sources. On the host:
# the file the script wrote is taken off the disk and compared.

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
PYROOT=$5
SH=${SH:?the sh program, built for $ARCH}
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

# The log without the terminal's colours (Python colours its
# tracebacks on a terminal) or line ends' \r: what said() reads.
said() {
    sed -e 's/\x1b\[[0-9;]*m//g' -e 's/\r$//' "$LOG" | grep -aEq "$1" || fail "$2"
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

[ -x "$PYROOT/bin/python3" ] || fail "no $PYROOT/bin/python3: make python64 (or python-aarch64) first"
command -v python3 > /dev/null || fail "the host has no python3 to compare with"
WORK=$(cd "$(dirname "$LOG")" && pwd)/$(basename "$LOG").work
rm -rf "$WORK"
mkdir -p "$WORK/p"

# The script: each line it prints starts "py: ", so that the log's
# lines can be told from the shell's; the host runs the same script and
# must print the same lines. (Nothing in it may differ between the two
# machines: no times, process numbers or paths but its own.)
cat > "$WORK/p/test.py" <<'EOF'
import sys, os, json, re, hashlib, zlib, threading, datetime, collections, math, struct

here = os.path.dirname(os.path.abspath(__file__))

def say(*words):
    print("py:", *words, flush=True)

say("ints", 2 ** 100, 12345678901234567890 * 98765432109876543210 % 1000000007)
say("floats", 0.1 + 0.2, math.sqrt(2), math.pi, f"{1 / 3:.10f}", float("1e308") * 10)
say("strings", "TheTaaJ".upper(), "-".join(sorted("python")), "naïve".encode(), "€".encode("utf-16-le").hex())
words = collections.Counter("the quick brown fox jumps over the lazy dog the end".split())
say("dict", sorted(words.items())[:4], words.most_common(1))
say("comprehension", [n * n for n in range(10) if n % 3], {n: chr(65 + n) for n in range(4)})

class Shape:
    def __init__(self, sides):
        self.sides = sides
    def __repr__(self):
        return f"Shape({self.sides})"

class Square(Shape):
    def __init__(self):
        super().__init__(4)

say("class", Square(), isinstance(Square(), Shape), Square.__mro__[1].__name__)
try:
    {}["missing"]
except KeyError as error:
    say("exception", type(error).__name__, error)

# A file written, read back, appended to; and the directory listed.
name = os.path.join(here, "written.txt")
with open(name, "w") as f:
    for n in range(1, 6):
        f.write(f"line {n}: {n * 11}\n")
with open(name, "a") as f:
    f.write("the end\n")
with open(name) as f:
    lines = f.read().splitlines()
say("file", len(lines), lines[0], lines[-1], os.path.getsize(name))
os.mkdir(os.path.join(here, "made"))
with open(os.path.join(here, "made", "inner.bin"), "wb") as f:
    f.write(bytes(range(256)) * 4)
say("listdir", sorted(os.listdir(here)), sorted(os.listdir(os.path.join(here, "made"))))
say("stat", os.stat(os.path.join(here, "made", "inner.bin")).st_size, os.path.isdir(os.path.join(here, "made")))
os.rename(os.path.join(here, "made", "inner.bin"), os.path.join(here, "made", "moved.bin"))
say("rename", sorted(os.listdir(os.path.join(here, "made"))))

data = {"name": "TheTaaJ", "numbers": [1, 2.5, None, True], "nested": {"a": [{}]}}
text = json.dumps(data, sort_keys=True)
say("json", text, json.loads(text) == data)
say("re", re.findall(r"(\w+)@(\w+)\.org", "ann@python.org, bob@kernel.org"), re.sub(r"\d+", "#", "a1b22c333"))
say("sha256", hashlib.sha256(b"TheTaaJ").hexdigest())
say("md5", hashlib.md5(b"TheTaaJ").hexdigest(), hashlib.blake2b(b"x", digest_size=8).hexdigest())
packed = zlib.compress(b"TheTaaJ " * 1000)
say("zlib", len(zlib.decompress(packed)), zlib.crc32(b"TheTaaJ"))
say("struct", struct.pack("<IhQ", 1, -2, 3).hex(), struct.unpack(">d", bytes.fromhex("400921fb54442d18")))
say("datetime", datetime.date(2026, 12, 9).isoformat(), datetime.date(2026, 12, 9).strftime("%A %d %B %Y"),
    (datetime.datetime(2026, 12, 9, 18) - datetime.datetime(2000, 1, 1)).days)

# Threads: four of them add to one total under a lock.
total = 0
lock = threading.Lock()
def add(count):
    global total
    for _ in range(count):
        with lock:
            total += 1
threads = [threading.Thread(target=add, args=(2500,)) for _ in range(4)]
for thread in threads:
    thread.start()
for thread in threads:
    thread.join()
say("threads", total)

# Programs started (subprocess, by posix_spawn on TheTaaJ): this
# Python again by its path and by name, through the shell, with input
# piped to it, and one that fails.
import subprocess
child = subprocess.run([sys.executable, "-c", "print('child', 6 * 7)"], capture_output=True, text=True)
say("subprocess", repr(child.stdout), child.returncode)
child = subprocess.run(["python3", "-c", "import sys; sys.exit(3)"])
say("by name", child.returncode)
say("piped", subprocess.run([sys.executable, "-c", "import sys; print(sys.stdin.read().upper())"],
                            input="piped in", capture_output=True, text=True).stdout.strip())
say("shell", subprocess.run("echo through the shell", shell=True, capture_output=True, text=True).stdout.strip())
try:
    subprocess.run(["/p/no-such-program"])
except FileNotFoundError as error:
    say("not there", type(error).__name__, error.errno)

# multiprocessing's Pool (k264-6): its workers share the task pipe and
# take a lock before each read; libc's pipe read lost the tasks to them
# (Pool.map hung after the first task). A script of its own, which
# spawn's workers import (they do not run this one again); a time
# limit, so that a hang is a line that differs, not a boot that waits.
pool_script = os.path.join(here, "pool.py")
with open(pool_script, "w") as f:
    f.write("import multiprocessing\n"
            "def square(x):\n"
            "    return x * x\n"
            "if __name__ == '__main__':\n"
            "    multiprocessing.set_start_method('spawn')\n"
            "    for n in (2, 4):\n"
            "        with multiprocessing.Pool(n) as pool:\n"
            "            print(n, pool.apply(square, (3,)), pool.map(square, range(7)))\n")
try:
    pool = subprocess.run([sys.executable, pool_script], capture_output=True, text=True, timeout=120)
    say("pool", pool.stdout.split("\n"), pool.returncode)
except subprocess.TimeoutExpired:
    say("pool", "hung")
os.remove(pool_script)

say("sys", sys.version_info[:3], sys.maxsize == 2 ** 63 - 1, sys.byteorder)
say("done")
EOF
cat > "$WORK/p/fails.py" <<'EOF'
def inner():
    return 1 / 0
def outer():
    return inner()
outer()
EOF
cat > "$WORK/p/run" <<'EOF'
# Python on TheTaaJ (K264): the language, the standard library.
python3 -c "import sys; print('python', sys.version.split()[0], 'on', sys.platform, 'from', sys.prefix)"
python3 /p/test.py
echo python script: all done
EOF
# What the host's Python prints for the same script: the lines to find.
mkdir -p "$WORK/host"
cp "$WORK/p/test.py" "$WORK/p/fails.py" "$WORK/p/run" "$WORK/host/"
python3 -I "$WORK/host/test.py" | grep '^py: ' > "$WORK/want" || fail "the host's Python cannot run the script"
cp "$WORK/host/written.txt" "$WORK/written.want"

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

# 64 MiB: Python (8 MB), its library (24 MB, half of it bytecode), room
# to write.
BLOCKS=16384
rm -f "$DISK"
"$TFSTOOL" mkfs "$DISK" "$BLOCKS" > /dev/null && truncate -s 64M "$DISK" || fail "cannot make the disk"
put sh "$SH"
directory bin
put bin/python3 "$PYROOT/bin/python3"
directory lib
directory lib/python3.14
put_tree "$PYROOT/lib/python3.14" lib/python3.14 || fail "cannot put the standard library on the disk"
directory p
put p/run "$WORK/p/run"
put p/test.py "$WORK/p/test.py"
put p/fails.py "$WORK/p/fails.py"

steps="$(keys 'time source /p/run') ret ~~ ~~ ~~ ~~"
steps="$steps $(keys 'python3 /p/fails.py') ret ~~"
steps="$steps $(keys 'echo done') ret ~"

echo "Booting $ARCH to run Python (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$steps" SLOTS=2 QEMU_ARGS="-smp 2 -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 180
else
    DISK="$DISK" SMP=2 KEYS="$steps" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 120
fi

said '\[shell\] line: "time source /p/run"' "the keys did not reach the shell"
said '^python 3\.14\.4 on thetaaj from /' "python3 -c did not say its version, platform and prefix"
# Every line the host's Python printed, in the log (the log's lines may
# end in \r).
sed -e 's/\x1b\[[0-9;]*m//g' -e 's/\r$//' "$LOG" | grep -a '^py: ' > "$WORK/got"
missing=$(grep -vxFf "$WORK/got" "$WORK/want" | head -3)
[ -z "$missing" ] || { echo "$missing"; fail "Python on TheTaaJ did not print what the host's prints (above: the first lines missing; all: $WORK/want)"; }
said '^python script: all done' "the script did not get to its end"
grep -a "source: /p/run: stopped" "$LOG" && fail "the script stopped part way: python3 failed"
said 'ZeroDivisionError: division by zero' "a failing script did not show Python's error"
said '^  File "/p/fails\.py", line 2, in inner' "the traceback did not name the line"
said '^python3 exited with code 1' "a failing script did not exit with code 1"
said '\[shell\] line: "echo done"' "the shell did not get its keys back"
grep -a 'has not answered for' "$LOG" && fail "a service stopped answering during the test"

# On the host: the file the script wrote is the host's.
"$TFSTOOL" get "$DISK" p/written.txt > "$WORK/written.got" || fail "no /p/written.txt: the script wrote nothing"
cmp -s "$WORK/written.got" "$WORK/written.want" || fail "the file Python wrote on TheTaaJ is not what the host's wrote"
"$TFSTOOL" get "$DISK" p/made/moved.bin > "$WORK/moved.got" || fail "no /p/made/moved.bin: the rename did not happen"
[ "$(wc -c < "$WORK/moved.got")" -eq 1024 ] || fail "the file renamed is not 1024 bytes"
echo "python on TheTaaJ ($ARCH) ran: -c, a script whose $(wc -l < "$WORK/want") lines are the host's Python's, the files it wrote, and a traceback with exit code 1"
exit 0
