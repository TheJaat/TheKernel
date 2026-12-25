#!/bin/sh
# python-tools-test.sh - TheTaaJ's own Python tools run on TheTaaJ (K264:
# "for the many builds and tools that need it, and TheTaaJ's own
# tools/"). The tools that need no git, cargo or QEMU - the journal's
# and the lanes' checks, the speculation check, the testing notes, the
# generators of icons, ACPI tables, a test film and an up-case table,
# the boot scripts' key names and sound checks - are put on a disk with
# the files they read (docs/, the kernel's source), and one script,
# run-tools.py, runs each as a program of its own from the tree's top
# (subprocess, cwd=), as a person runs them. It records what each
# printed, its exit code, and every file it wrote by SHA-256. The host's
# Python runs the same script on the same tree first: TheTaaJ's results
# must be the host's, byte for byte.
#
#   usage: python-tools-test.sh ARCH IMAGE DISK LOG ROOT
#
#   ARCH   x86_64 or aarch64
#   IMAGE  the ISO (x86_64) or the kernel image (aarch64)
#   DISK   the disk to make and boot with
#   ROOT   tools/build-python.sh's root for ARCH: bin/python3 and
#          lib/python3.14
#   SH     (in the environment) the sh program for ARCH: /sh, which
#          subprocess's shell=True runs
#
# The disk: /sh, /bin/python3, /lib/python3.14, and /t: the tools, the
# files they read, and run-tools.py. On the host: /t/out/results.txt is
# taken off the disk and compared.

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
T=$WORK/t
mkdir -p "$T/tools" "$T/docs" "$T/kernel/kernel64/scripts" "$T/kernel/abi/src" "$T/user/icons" || fail "cannot make $T"

# The tree: the tools and what they read, as in the repository.
for tool in journal-check lanes-check nospec-check testing-notes make-icons fake-ssdt fake-wdat prt-ssdt \
        make-test-avi upcase-table rustc-vendor-checksums boot-timeline; do
    cp "$ROOT/tools/$tool.py" "$T/tools/" || fail "no tools/$tool.py"
done
cp "$ROOT/tools/nospec-sites.txt" "$T/tools/" &&
    cp -r "$ROOT/docs/journal" "$ROOT/docs/items" "$T/docs/" &&
    cp "$ROOT/docs/who-does-what.md" "$ROOT/docs/lanes.md" "$ROOT/docs/testing-notes.md" "$T/docs/" &&
    cp -r "$ROOT/kernel/kernel64/src" "$T/kernel/kernel64/" &&
    cp "$ROOT/kernel/abi/src/lib.rs" "$T/kernel/abi/src/" &&
    for script in key-names wav-tones mixed-tones disk-pattern; do
        cp "$HERE/$script.py" "$T/kernel/kernel64/scripts/" || exit 1
    done || fail "cannot copy the tree"
# The journal's pictures are not read by any tool here.
rm -rf "$T/docs/journal/images"

cat > "$T/run-tools.py" <<'EOF'
import hashlib, json, os, re, struct, subprocess, sys, wave

# TheTaaJ's own tools, each run as the host runs it (python3 TOOL ...,
# a program of its own, from the tree's top): what it printed, its exit
# code, and each file it wrote, by SHA-256. The host runs this same
# script on the same tree; the two results must be the same, byte for
# byte. Paths are the tree's, so <tree> stands for it.
TREE = os.path.dirname(os.path.abspath(__file__))
OUT = os.path.join(TREE, "out")
results = []


def say(line):
    # The tree's path, not a name that starts as it does ("/t" in
    # "out/test.avi" on TheTaaJ, where the tree is /t).
    results.append(re.sub(re.escape(TREE) + r"(?![\w.-])", "<tree>", line))


def files(paths):
    for path in paths:
        full = os.path.join(TREE, path)
        if os.path.exists(full):
            data = open(full, "rb").read()
            say(f"   file {path}: {len(data)} bytes, sha256 {hashlib.sha256(data).hexdigest()}")
        else:
            say(f"   file {path}: missing")


def run(name, tool, *args, cwd=TREE, makes=()):
    done = subprocess.run([sys.executable, tool, *args], cwd=cwd, capture_output=True, text=True)
    say(f"== {name}: exit {done.returncode}")
    for line in done.stdout.splitlines():
        say(f"   out {line}")
    for line in done.stderr.splitlines():
        say(f"   err {line}")
    files(makes)


def fixtures():
    os.makedirs(OUT, exist_ok=True)
    # A journal with what journal-check must find: an entry with no
    # testing note, one with two titles, one of a numbered entry's name.
    bad = os.path.join(OUT, "bad", "docs", "journal")
    os.makedirs(bad, exist_ok=True)
    for name, text in [("001-old.md", "# old\n\n## Testing note\n\nx\n"),
                       ("NNN-old.md", "# again\n\n## Testing note\n\nx\n"),
                       ("NNN-two.md", "# one\n\n# two\n\n## Testing note\n"),
                       ("NNN-none.md", "# none\n\n## Tests\n")]:
        with open(os.path.join(bad, name), "w") as f:
            f.write(text)
    # A vendored crate whose file changed (rustc-vendor-checksums.py).
    crate = os.path.join(OUT, "crate")
    os.makedirs(os.path.join(crate, "src"), exist_ok=True)
    with open(os.path.join(crate, "src", "lib.rs"), "w") as f:
        f.write("pub fn taaj() -> u32 { 264 }\n")
    with open(os.path.join(crate, ".cargo-checksum.json"), "w") as f:
        json.dump({"files": {"src/lib.rs": "0" * 64}, "package": "1" * 64}, f)
    # A sound: 300 ms of 440 Hz, 100 ms quiet, 300 ms of 1000 Hz
    # (square waves, 16-bit mono at 22050 Hz), for wav-tones.py.
    rate = 22050
    samples = []
    for hz, ms in [(440, 300), (0, 100), (1000, 300)]:
        for n in range(rate * ms // 1000):
            samples.append(0 if hz == 0 else (12000 if (n * hz * 2 // rate) % 2 == 0 else -12000))
    with wave.open(os.path.join(OUT, "tones.wav"), "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(rate)
        w.writeframes(struct.pack(f"<{len(samples)}h", *samples))
    # An up-case table (upcase-table.py): ASCII and Latin-1's letters
    # one up, Greek's lower case to its upper, everything else itself.
    table = list(range(65536))
    for c in range(ord("a"), ord("z") + 1):
        table[c] = c - 32
    for c in list(range(0xE0, 0xF7)) + list(range(0xF8, 0xFF)):
        table[c] = c - 32
    for c in range(0x3B1, 0x3CA):
        if c != 0x3C2:
            table[c] = c - 32
    with open(os.path.join(OUT, "upcase.bin"), "wb") as f:
        f.write(struct.pack("<65536H", *table))


def cwd_checks():
    # subprocess's cwd= (on TheTaaJ by posix_spawn's chdir action): the
    # tools above run with it; here what it promises, beside the host's.
    docs = os.path.join(TREE, "docs")
    done = subprocess.run([sys.executable, "-c", "import os; print(os.getcwd())"], cwd=docs,
                          capture_output=True, text=True)
    say(f"== cwd: {done.stdout.strip()} exit {done.returncode}")
    done = subprocess.run([sys.executable, "-c", "print(open('lanes.md').readline().strip())"], cwd=docs,
                          capture_output=True, text=True)
    say(f"== cwd, a file there: {done.stdout.strip()}")
    done = subprocess.run([os.path.relpath(sys.executable, docs), "-c", "print('by a path from cwd')"], cwd=docs,
                          capture_output=True, text=True)
    say(f"== cwd, the program by a path from there: {done.stdout.strip()} exit {done.returncode}")
    done = subprocess.run("python3 -c 'import os; print(os.getcwd())'", shell=True, cwd=docs,
                          capture_output=True, text=True)
    say(f"== cwd, the shell: {done.stdout.strip()!r}")
    try:
        subprocess.run([sys.executable, "-c", "pass"], cwd=os.path.join(TREE, "no-such-directory"))
        say("== cwd, no such directory: started")
    except OSError as error:
        say(f"== cwd, no such directory: {type(error).__name__} {error.errno} {error.filename}")
    try:
        subprocess.run([sys.executable, "-c", "pass"], cwd=os.path.join(docs, "lanes.md"))
        say("== cwd, a file: started")
    except OSError as error:
        say(f"== cwd, a file: {type(error).__name__} {error.errno} {error.filename}")


fixtures()
cwd_checks()
run("journal-check", "tools/journal-check.py")
run("journal-check, a bad journal", "tools/journal-check.py", os.path.join(OUT, "bad"))
run("lanes-check", "tools/lanes-check.py")
run("nospec-check", "tools/nospec-check.py")
run("nospec-check --list", "tools/nospec-check.py", "--list")
run("testing-notes", "tools/testing-notes.py", makes=["docs/testing-notes.md"])
run("make-icons", "tools/make-icons.py", makes=["user/icons/folder.png", "user/icons/file.png", "user/icons/picture.png"])
run("fake-ssdt", "tools/fake-ssdt.py", "out/ssdt.aml", "--tmp", "45", "--crt", "95", "--psv", "80",
    "--battery", "1,30000,50000,7000", "--ac", "0", "--ec", "1", "--lid-closes-after", "3", "--cst", "1",
    "--pss", "1", "--tss", "1", makes=["out/ssdt.aml"])
run("fake-wdat", "tools/fake-wdat.py", "out/wdat.aml", makes=["out/wdat.aml"])
run("fake-wdat --broken", "tools/fake-wdat.py", "out/wdat-broken.aml", "--broken", makes=["out/wdat-broken.aml"])
run("prt-ssdt", "tools/prt-ssdt.py", "out/prt.aml", makes=["out/prt.aml"])
run("make-test-avi", "tools/make-test-avi.py", "out/test.avi", "--seconds", "1", makes=["out/test.avi"])
run("upcase-table", "tools/upcase-table.py", "out/upcase.bin", "out/upcase.rs", makes=["out/upcase.rs"])
run("rustc-vendor-checksums", "tools/rustc-vendor-checksums.py", "out/crate", makes=["out/crate/.cargo-checksum.json"])
run("boot-timeline --self-test", "tools/boot-timeline.py", "--self-test")
run("key-names", "kernel/kernel64/scripts/key-names.py", "python3 /t/run-tools.py; echo $? # K264!")
run("wav-tones", "kernel/kernel64/scripts/wav-tones.py", "out/tones.wav")
run("mixed-tones", "kernel/kernel64/scripts/mixed-tones.py", "out/tones.wav", "440", "1000")
run("disk-pattern make", "kernel/kernel64/scripts/disk-pattern.py", "make", "out/pattern.img", "2048", makes=["out/pattern.img"])
run("disk-pattern check", "kernel/kernel64/scripts/disk-pattern.py", "check", "out/pattern.img", "2048", "untouched")
with open(os.path.join(OUT, "results.txt"), "w") as f:
    f.write("\n".join(results) + "\n")
print(f"run-tools: {sum(r.startswith('== ') for r in results)} runs, results in out/results.txt")
EOF

# The host first, on a copy of the same tree: the results to match.
cp -r "$T" "$WORK/host" || fail "cannot copy the tree for the host"
python3 -I "$WORK/host/run-tools.py" > /dev/null || fail "the host's Python cannot run run-tools.py"
cp "$WORK/host/out/results.txt" "$WORK/want"
runs=$(grep -c '^== ' "$WORK/want")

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

# 128 MiB: Python (8 MB), its library (24 MB), the tree (17 MB), and
# what the tools write (2 MB).
BLOCKS=32768
rm -f "$DISK"
"$TFSTOOL" mkfs "$DISK" "$BLOCKS" > /dev/null && truncate -s 128M "$DISK" || fail "cannot make the disk"
put sh "$SH"
directory bin
put bin/python3 "$PYROOT/bin/python3"
directory lib
directory lib/python3.14
put_tree "$PYROOT/lib/python3.14" lib/python3.14 || fail "cannot put the standard library on the disk"
directory t
put_tree "$T" t || fail "cannot put the tree on the disk"

steps="$(keys 'time python3 /t/run-tools.py') ret ~~ ~~ ~~ ~~"
steps="$steps $(keys 'echo done') ret ~"

echo "Booting $ARCH to run TheTaaJ's tools in Python (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$steps" SLOTS=2 QEMU_ARGS="-smp 2 -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 240
else
    DISK="$DISK" SMP=2 KEYS="$steps" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 180
fi

said '\[shell\] line: "time python3 /t/run-tools.py"' "the keys did not reach the shell"
said "^run-tools: $runs runs, results in out/results.txt" "run-tools.py did not get to its end"
said '\[shell\] line: "echo done"' "the shell did not get its keys back"
grep -a 'has not answered for' "$LOG" && fail "a service stopped answering during the test"

"$TFSTOOL" get "$DISK" t/out/results.txt > "$WORK/got" || fail "no /t/out/results.txt on the disk"
if ! cmp -s "$WORK/got" "$WORK/want"; then
    diff "$WORK/want" "$WORK/got" | head -20
    fail "the tools on TheTaaJ did not do what they do on the host (above: host <, TheTaaJ >; all: $WORK/want, $WORK/got)"
fi
echo "python's tools on TheTaaJ ($ARCH): $runs runs of $(grep '^== ' "$WORK/want" | grep -vc '^== cwd') tools, and the cwd= checks, each the host's: what it printed, its exit code, the files it wrote"
exit 0
