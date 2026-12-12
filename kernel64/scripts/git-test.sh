#!/bin/sh
# git-test.sh - Git running on TheTaaJ (K260): it makes a repository on
# a TaajFS disk, commits to it twice, and looks at what it made; the
# host's own git then checks the repository taken off the disk - so the
# test is that git on TheTaaJ writes what any git reads.
#
#   usage: git-test.sh ARCH IMAGE DISK LOG GIT
#
#   ARCH   x86_64 or aarch64
#   IMAGE  the ISO (x86_64) or the kernel image (aarch64)
#   DISK   the disk to make and boot with
#   GIT    tools/build-git.sh's git for ARCH
#
# The disk: /bin/git; /repo with two files to commit (hello.txt and
# notes/plan.txt); /g/run, the script below, which the shell sources -
# git init, config, add, commit, status, diff, commit -a, log, cat-file,
# hash-object, ls-files, tag, fsck, each a line (the shell's echo adds a
# line to hello.txt: the test disk has no cat). Then `git cat-file -p`
# of an object that is not there: git's error, and its exit code 128.
#
# On the host: the repository is copied off the disk, and the host's
# git must find it whole (fsck --strict), show both commits with their
# messages and author, the tag, the same files and contents, the same
# object name hash-object gave on TheTaaJ, an index that agrees with
# the files (status: nothing changed), and clone it.

set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
GIT=$5
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

said() {
    grep -aEq "$1" "$LOG" || fail "$2"
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

command -v git > /dev/null || fail "the host has no git to check the repository with"
WORK=$(cd "$(dirname "$LOG")" && pwd)/$(basename "$LOG").work
rm -rf "$WORK"
mkdir -p "$WORK/g" "$WORK/repo/notes"
cat > "$WORK/g/run" <<'EOF'
# Git on TheTaaJ (K260): a repository made and committed to.
cd /repo
git init --template= --initial-branch=main
git config user.name "TheTaaJ Test"
git config user.email test@thetaaj.invalid
git config color.ui false
git config maintenance.auto false
git add hello.txt notes/plan.txt
git commit -q -m "First commit, made on TheTaaJ"
git status --short --branch
echo "A second line, from git commit -a." >> hello.txt
git status --short
git --no-pager diff
git commit -q -a -m "Second commit: hello.txt grows"
git tag -a -m "The first tag" v1
git --no-pager log --stat
git cat-file -p HEAD
git hash-object hello.txt > /g/hash
git ls-files -s
git fsck --strict
echo git script: all done
EOF
printf 'Hello from TheTaaJ.\n' > "$WORK/repo/hello.txt"
printf 'The plan:\n1. git init\n2. git commit\n' > "$WORK/repo/notes/plan.txt"
printf 'A second line, from git commit -a.\n' > "$WORK/g/more"

put() {
    "$TFSTOOL" put "$DISK" "$1" "$2" > /dev/null || fail "cannot put $1 on the disk"
}
directory() {
    "$TFSTOOL" mkdir "$DISK" "$1" > /dev/null 2>&1 || true
}

BLOCKS=6144
rm -f "$DISK"
# 24 MiB: git (4 MB), the repository, room to write.
"$TFSTOOL" mkfs "$DISK" "$BLOCKS" > /dev/null && truncate -s 24M "$DISK" || fail "cannot make the disk"
directory bin
put bin/git "$GIT"
directory g
put g/run "$WORK/g/run"
directory repo
directory repo/notes
put repo/hello.txt "$WORK/repo/hello.txt"
put repo/notes/plan.txt "$WORK/repo/notes/plan.txt"

steps="$(keys 'time source /g/run') ret ~~ ~~ ~~"
steps="$steps $(keys 'git cat-file -p 0123456789abcdef0123456789abcdef01234567') ret ~"
steps="$steps $(keys 'echo done') ret ~"

echo "Booting $ARCH to make a repository with git (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$steps" SLOTS=2 QEMU_ARGS="-smp 2 -drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 60
else
    DISK="$DISK" SMP=2 KEYS="$steps" "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 60
fi

said '\[shell\] line: "time source /g/run"' "the keys did not reach the shell"
said 'Initialized empty Git repository in /repo/\.git/' "git init did not make the repository"
said '^## main' "git status did not say the branch"
said '^ M hello\.txt' "git status did not see hello.txt changed"
said '^\+A second line, from git commit -a\.' "git diff did not show the line added"
said 'First commit, made on TheTaaJ' "git log did not show the first commit"
said '^ 2 files changed, 4 insertions\(\+\)' "git log --stat did not count the first commit's lines"
said '^author TheTaaJ Test <test@thetaaj\.invalid> [0-9]+ [+-][0-9]{4}' "git cat-file did not show the commit's author"
said '^git script: all done' "the script did not get to its end"
grep -a "source: /g/run: stopped" "$LOG" && fail "the script stopped part way: a git command failed"
said "fatal: Not a valid object name 0123456789abcdef0123456789abcdef01234567" "git did not say the object is not there"
said '^git exited with code 128' "git did not fail with code 128"
said '\[shell\] line: "echo done"' "the shell did not get its keys back"
grep -a 'has not answered for' "$LOG" && fail "a service stopped answering during the test"

# ---- on the host: the repository, read by the host's git ----

# The disk's /repo, every file and directory, into WORK/copy (tfstool
# ls: a directory's names end in /).
copy() { # copy DISK-PATH HOST-PATH
    mkdir -p "$2"
    "$TFSTOOL" ls "$DISK" "$1" | sed -n 's/^  \([^ ]*\)  .*/\1/p' | while read -r name; do
        case $name in
            */) copy "$1/${name%/}" "$2/${name%/}" || exit 1 ;;
            *) "$TFSTOOL" get "$DISK" "$1/$name" > "$2/$name" || exit 1 ;;
        esac
    done
}
copy repo "$WORK/copy" || fail "the repository cannot be read off the disk"
[ -f "$WORK/copy/.git/HEAD" ] || fail "no .git/HEAD on the disk"
CHECK="git -C $WORK/copy -c safe.directory=*"
$CHECK fsck --strict --no-progress > "$WORK/fsck.out" 2>&1 || fail "the host's git fsck --strict found the repository broken (see $WORK/fsck.out)"
[ "$($CHECK log --format=%s main | tr '\n' '|')" = "Second commit: hello.txt grows|First commit, made on TheTaaJ|" ] \
    || fail "the host's git log does not show the two commits"
[ "$($CHECK log -1 --format='%an <%ae>' main)" = "TheTaaJ Test <test@thetaaj.invalid>" ] || fail "the commits' author is not right"
[ "$($CHECK cat-file -t v1)" = tag ] && [ "$($CHECK rev-parse 'v1^{commit}')" = "$($CHECK rev-parse main)" ] \
    || fail "the tag v1 is not an annotated tag of main"
[ "$($CHECK ls-tree -r --name-only main | tr '\n' ' ')" = "hello.txt notes/plan.txt " ] || fail "the commit has not the two files"
cat "$WORK/repo/hello.txt" "$WORK/g/more" > "$WORK/hello.want"
$CHECK show main:hello.txt | cmp -s - "$WORK/hello.want" || fail "hello.txt in the commit is not what it should be"
$CHECK show main~1:notes/plan.txt | cmp -s - "$WORK/repo/notes/plan.txt" || fail "notes/plan.txt in the first commit is not what was put there"
"$TFSTOOL" get "$DISK" g/hash > "$WORK/hash" || fail "no /g/hash: hash-object wrote nothing"
[ "$(cat "$WORK/hash")" = "$(git hash-object "$WORK/hello.want")" ] || fail "git hash-object on TheTaaJ named hello.txt differently from the host's"
[ -z "$($CHECK status --porcelain)" ] || fail "the host's git status sees changes: the index does not agree with the files"
git clone -q "$WORK/copy" "$WORK/clone" 2> "$WORK/clone.out" || fail "the host's git cannot clone the repository (see $WORK/clone.out)"
cmp -s "$WORK/clone/hello.txt" "$WORK/hello.want" || fail "the clone's hello.txt is not the commit's"
echo "git on TheTaaJ ($ARCH) made a repository the host's git finds whole: fsck --strict, two commits and a tag, the same files and object names, an index that agrees, and a clone"
exit 0
