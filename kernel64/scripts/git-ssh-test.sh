#!/bin/sh
# git-ssh-test.sh - git over SSH, both ways (K260 with K185, git-ssh-1).
#
#   usage: git-ssh-test.sh ARCH IMAGE DISK LOG GIT USER_BIN SH
#
#   ARCH      x86_64 or aarch64
#   IMAGE     the ISO, or AArch64's kernel image
#   DISK      the disk to make and boot with
#   GIT       tools/build-git.sh's git for ARCH
#   USER_BIN  the directory with ssh and sshd for ARCH
#   SH        TheTaaJ's sh for ARCH, as /bin/sh: git runs core.sshCommand
#             through it, and sshd runs each command through it
#
# 1. TheTaaJ's git, with TheTaaJ's ssh, against an OpenSSH sshd of the
#    test's own on this host (no root), which runs this host's git
#    (/g/run, sourced by the shell):
#      git clone ssh://USER@10.0.2.2:PORT/.../origin.git /work
#      a commit, git push origin main
#      git fetch origin: the commit origin.git's post-receive hook made
#    git starts ssh through core.sshCommand (-i /g/id, known_hosts
#    /g/known_hosts), with its pack on ssh's input: ssh's input goes to
#    the command (git-ssh-1).
# 2. This host's git, with OpenSSH's ssh, against TheTaaJ's sshd
#    (`sshd -n 4`; QEMU's hostfwd from a free port here to its 2222),
#    which runs TheTaaJ's git on a bare /srv.git:
#      git push: two commits, one with 300 KB of random bytes, so the
#      pack is more than the window
#      git clone: the same commits, the same files
#      git ls-remote
#      git archive --remote: one file out of main
#    sshd runs git-receive-pack, git-upload-pack and git-upload-archive
#    as `git receive-pack` and so on (git-ssh-1).
#
# Then the host's git checks both repositories whole (fsck --strict).
# Passed over, and said so, without ssh, ssh-keygen or sshd here.
set -u
ARCH=$1
IMAGE=$2
DISK=$3
LOG=$4
GIT=$5
USER_BIN=$6
SH=$7
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
SSHD=${SSHD:-/usr/sbin/sshd}

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

for tool in git ssh ssh-keygen; do
    command -v "$tool" > /dev/null 2>&1 || { echo "git-ssh-test: no $tool on this host: skipped"; exit 0; }
done
[ -x "$SSHD" ] || { echo "git-ssh-test: no sshd here ($SSHD): skipped (SSHD=PATH names one)"; exit 0; }

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

free_port() {
    python3 -I -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])'
}

# Absolute: sshd reads a relative AuthorizedKeysFile from the home
# directory, and the machine's clone names origin.git by its path.
WORK=$(cd "$(dirname "$LOG")" && pwd)/$(basename "$LOG").d
rm -f "$LOG"
rm -rf "$WORK" && mkdir -p "$WORK/srv" "$WORK/seed" "$WORK/push" "$WORK/g" || fail "cannot make $WORK"

# The keys: each sshd's host key, and each side's user key.
for key in host guest-host guest-user tester; do
    ssh-keygen -q -t ed25519 -N '' -C "git-ssh-1 $key" -f "$WORK/$key" || fail "ssh-keygen could not make the $key key"
done
cp "$WORK/guest-user.pub" "$WORK/authorized_keys"

# ---- this host's repository, for the machine to clone ----
GITH="git -c user.name=Host -c user.email=host@thetaaj.invalid -c init.defaultBranch=main"
$GITH init -q --bare "$WORK/srv/origin.git" || fail "cannot make origin.git"
$GITH init -q "$WORK/seed"
printf 'A repository on the host.\n' > "$WORK/seed/README.txt"
$GITH -C "$WORK/seed" add README.txt
$GITH -C "$WORK/seed" commit -q -m "From the host"
$GITH -C "$WORK/seed" push -q "$WORK/srv/origin.git" main || fail "cannot seed origin.git"
cat > "$WORK/srv/origin.git/hooks/post-receive" <<'EOF'
#!/bin/sh
# After the machine's push to main: a commit of the host's on "host".
while read -r old new ref; do
    [ "$ref" = refs/heads/main ] || continue
    export GIT_AUTHOR_NAME=Host GIT_AUTHOR_EMAIL=host@thetaaj.invalid GIT_COMMITTER_NAME=Host GIT_COMMITTER_EMAIL=host@thetaaj.invalid
    commit=$(git commit-tree "$new^{tree}" -p "$new" -m "Made by the host after the push") && git update-ref refs/heads/host "$commit"
done
EOF
chmod +x "$WORK/srv/origin.git/hooks/post-receive"

# ---- this host's repository, for the machine's sshd to take ----
$GITH init -q "$WORK/push"
printf 'Pushed to TheTaaJ over SSH.\n' > "$WORK/push/README.txt"
mkdir -p "$WORK/push/docs"
printf 'A file in a directory.\n' > "$WORK/push/docs/notes.txt"
$GITH -C "$WORK/push" add README.txt docs/notes.txt
$GITH -C "$WORK/push" commit -q -m "First, from the host"
head -c 300000 /dev/urandom > "$WORK/push/random.bin"
$GITH -C "$WORK/push" add random.bin
$GITH -C "$WORK/push" commit -q -m "Second: 300 KB that do not compress"

# ---- the sshd on this host ----
servers=""
peer=""
trap '[ -n "$servers$peer" ] && kill -TERM $servers $peer 2>/dev/null' EXIT INT TERM
port=$(free_port)
cat > "$WORK/sshd_config" <<EOF
Port $port
ListenAddress 127.0.0.1
HostKey $WORK/host
AuthorizedKeysFile $WORK/authorized_keys
PidFile $WORK/sshd.pid
PasswordAuthentication no
KbdInteractiveAuthentication no
UsePAM no
StrictModes no
LogLevel VERBOSE
EOF
# Every descriptor above 2 closed, so it holds nothing of the test's
# (tls-test.sh); -D: sshd itself, whose pid the trap stops.
python3 -I -c 'import os, sys; os.closerange(3, os.sysconf("SC_OPEN_MAX")); os.execvp(sys.argv[1], sys.argv[1:])' \
    "$SSHD" -D -e -f "$WORK/sshd_config" < /dev/null > "$LOG.sshd" 2>&1 &
servers=$!
ticks=0
until python3 -I -c 'import socket, sys; socket.create_connection(("127.0.0.1", int(sys.argv[1])), 1)' "$port" 2> /dev/null; do
    ticks=$((ticks + 1))
    [ $ticks -lt 100 ] || { cat "$LOG.sshd"; fail "the host's sshd did not listen on $port"; }
    sleep 0.1
done
printf '[10.0.2.2]:%s %s\n' "$port" "$(cut -d' ' -f1,2 "$WORK/host.pub")" > "$WORK/g/known_hosts"

# ---- the machine's script and disk ----
HOST_USER=$(id -un)
SSHCMD="ssh -i /g/id -o UserKnownHostsFile=/g/known_hosts"
cat > "$WORK/g/run" <<EOF
# git over SSH from TheTaaJ (git-ssh-1).
git -c core.sshCommand="$SSHCMD" clone -q ssh://$HOST_USER@10.0.2.2:$port$WORK/srv/origin.git /work
echo step: cloned
cd /work
git config core.sshCommand "$SSHCMD"
git config user.name "TheTaaJ Test"
git config user.email test@thetaaj.invalid
git config color.ui false
git config maintenance.auto false
git --no-pager log --format=%s
echo A line from TheTaaJ, over SSH. >> README.txt
git commit -q -a -m "Pushed from TheTaaJ over SSH"
git push -q origin main
echo step: pushed
git fetch -q origin
git --no-pager log --format=%s -1 origin/host
echo step: fetched
echo git ssh script: all done
EOF

put() {
    "$TFSTOOL" put "$DISK" "$1" "$2" > /dev/null || fail "cannot put $1 on the disk"
}
directory() {
    "$TFSTOOL" mkdir "$DISK" "$1" > /dev/null 2>&1 || true
}
rm -f "$DISK"
# 32 MiB: git (4 MB), ssh, sshd, two repositories, room to write.
"$TFSTOOL" mkfs "$DISK" 8192 > /dev/null && truncate -s 32M "$DISK" || fail "cannot make the disk"
directory bin
put bin/git "$GIT"
put bin/sh "$SH"
put bin/ssh "$USER_BIN/ssh"
put bin/sshd "$USER_BIN/sshd"
directory g
put g/run "$WORK/g/run"
put g/id "$WORK/guest-user"
put g/known_hosts "$WORK/g/known_hosts"
put hostkey "$WORK/guest-host"
put authorized_keys "$WORK/tester.pub"

# ---- this host's side of part 2: once the machine's sshd listens ----
fwd=$(free_port)
printf '[127.0.0.1]:%s %s\n' "$fwd" "$(cut -d' ' -f1,2 "$WORK/guest-host.pub")" > "$WORK/known_hosts_guest"
export GIT_SSH_COMMAND="ssh -F /dev/null -i $WORK/tester -o IdentitiesOnly=yes -o BatchMode=yes -o ConnectTimeout=20 -o StrictHostKeyChecking=yes -o UserKnownHostsFile=$WORK/known_hosts_guest -o LogLevel=ERROR"
URL="ssh://tester@127.0.0.1:$fwd/srv.git"
step() {
    name=$1
    shift
    "$@" > "$WORK/$name.out" 2> "$WORK/$name.err"
    echo $? > "$WORK/$name.code"
}
(
    waited=0
    until grep -aq 'sshd: listening on port 2222' "$LOG" 2>/dev/null; do
        [ $waited -ge 720 ] && exit 1
        sleep 0.5
        waited=$((waited + 1))
    done
    step push git -C "$WORK/push" push -q "$URL" main
    step clone git clone -q "$URL" "$WORK/back"
    step lsremote git ls-remote "$URL"
    step archive git archive --remote="$URL" main README.txt
    touch "$WORK/done"
) &
peer=$!

steps="$(keys 'source /g/run') ret see~~:step:,cloned see~~:step:,pushed see~~:step:,fetched see~~:all,done ~"
steps="$steps $(keys 'git init -q --bare --initial-branch=main /srv.git') ret ~"
# The firewall (K305) lets nothing in to a port a plain "net" program
# listens on without a rule: `netfilter in accept tcp port 2222` first
# (K305 review B4). Each test has its own disk, so the kept rule is
# this test's alone.
steps="$steps $(keys 'netfilter in accept tcp port 2222') ret ~"
steps="$steps $(keys 'sshd -h /hostkey -a /authorized_keys -n 4') ret see~~:sshd:,listening see~~:sshd:,4,connections,served ~"
steps="$steps $(keys 'echo == end ==') ret ~"
NETDEV="user,id=n0,hostfwd=tcp:127.0.0.1:$fwd-:2222"
echo "Booting $ARCH: git over SSH, TheTaaJ's to this host's sshd and this host's to TheTaaJ's (log: $LOG)..."
if [ "$ARCH" = aarch64 ]; then
    KEYS="$steps" QEMU_ARGS="-drive file=$DISK,if=none,format=raw,id=d0 -device virtio-blk-device,drive=d0 -netdev $NETDEV -device virtio-net-device,netdev=n0" \
        "$HERE/aarch64-boot.sh" "$IMAGE" "$LOG" 420
else
    DISK="$DISK" SMP=2 KEYS="$steps" QEMU_ARGS="-netdev $NETDEV -device ${NIC:-virtio-net-pci},netdev=n0" \
        "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 420
fi
kill $peer 2>/dev/null
wait $peer 2>/dev/null
peer=""

said() {
    grep -aEq "$1" "$LOG" || fail "$2"
}
code() {
    [ "$(cat "$WORK/$1.code" 2>/dev/null)" = "0" ] || fail "$2 (status $(cat "$WORK/$1.code" 2>/dev/null), $(head -c 400 "$WORK/$1.err" 2>/dev/null))"
}
grep -aE 'KERNEL PANIC|CPU EXCEPTION|THE SYSTEM HAS STOPPED' "$LOG" && fail "the kernel stopped"
grep -aE 'fatal:|error:|^ssh: ' "$LOG" | sed 's/^/  /'

# Part 1: TheTaaJ's git and ssh, this host's sshd.
said '\[shell\] line: "source /g/run"' "the keys did not reach the shell"
said '^step: cloned' "the clone over SSH did not finish"
said '^From the host' "the clone has not the host's commit"
said '^step: pushed' "the push over SSH did not finish"
said '^Made by the host after the push' "git fetch over SSH did not bring the host's new commit"
said '^git ssh script: all done' "the script did not get to its end"
grep -a "source: /g/run: stopped" "$LOG" && fail "the script stopped part way: a git command failed"
grep -q "Accepted publickey for $HOST_USER" "$LOG.sshd" || fail "the host's sshd did not log the machine in by its key"
[ "$(grep -c "Accepted publickey for $HOST_USER" "$LOG.sshd")" -ge 3 ] || fail "not three logins at the host's sshd (clone, push, fetch)"
CHECK="git -C $WORK/srv/origin.git"
$CHECK fsck --strict --no-progress > "$WORK/fsck-origin.out" 2>&1 || fail "the host's git fsck --strict found origin.git broken (see $WORK/fsck-origin.out)"
[ "$($CHECK log --format=%s main | tr '\n' '|')" = "Pushed from TheTaaJ over SSH|From the host|" ] || fail "origin.git's main is not the machine's commit on the host's"
printf 'A repository on the host.\nA line from TheTaaJ, over SSH.\n' > "$WORK/README.want"
$CHECK show main:README.txt | cmp -s - "$WORK/README.want" || fail "README.txt as pushed is not what the machine wrote"

# Part 2: this host's git and ssh, TheTaaJ's sshd and git.
[ -f "$WORK/done" ] || fail "this host's git did not finish its four connections"
# sshd's lines from their start, or after the shell's prompt
# (stack-batch-1): sshd runs in the background, and on AArch64 the
# serial line is the terminal too - aarch64-sshd-test failed "sshd did
# not start" at `taaj:/> sshd: listening on port 2222; ...`.
said '(^|> )sshd: listening on port 2222; host key SHA256:' "the machine's sshd did not start"
code push "git push to TheTaaJ's sshd failed"
said "^sshd: 10\\.0\\.2\\.2: running \"git receive-pack '/srv.git'\"" "sshd did not run git-receive-pack as git receive-pack"
code clone "git clone from TheTaaJ's sshd failed"
said "^sshd: 10\\.0\\.2\\.2: running \"git upload-pack '/srv.git'\"" "sshd did not run git-upload-pack as git upload-pack"
[ "$(git -C "$WORK/back" rev-parse main)" = "$(git -C "$WORK/push" rev-parse main)" ] || fail "the clone's main is not the commit pushed"
cmp -s "$WORK/back/random.bin" "$WORK/push/random.bin" || fail "random.bin did not come back whole"
cmp -s "$WORK/back/docs/notes.txt" "$WORK/push/docs/notes.txt" || fail "docs/notes.txt did not come back whole"
git -C "$WORK/back" fsck --strict --no-progress > "$WORK/fsck-back.out" 2>&1 || fail "the host's git fsck --strict found the clone broken (see $WORK/fsck-back.out)"
code lsremote "git ls-remote at TheTaaJ's sshd failed"
grep -q "^$(git -C "$WORK/push" rev-parse main)	refs/heads/main\$" "$WORK/lsremote.out" || fail "git ls-remote did not list main at the commit pushed"
code archive "git archive --remote at TheTaaJ's sshd failed"
said "^sshd: 10\\.0\\.2\\.2: running \"git upload-archive '/srv.git'\"" "sshd did not run git-upload-archive as git upload-archive"
tar -xOf "$WORK/archive.out" README.txt | cmp -s - "$WORK/push/README.txt" || fail "git archive --remote did not give README.txt as pushed"
said '(^|> )sshd: 10\.0\.2\.2: done, status 0' "sshd did not log a command ending with status 0"
said '(^|> )sshd: 4 connections served' "the machine's sshd did not end after four connections"
said '^== end ==' "the steps did not all run"
grep -a 'has not answered for' "$LOG" && fail "a service stopped answering during the test"
echo "git-ssh: on $ARCH - TheTaaJ's git and ssh cloned, pushed and fetched at this host's OpenSSH sshd; this host's git pushed 300 KB, cloned, listed and archived at TheTaaJ's sshd and git; both repositories fsck --strict clean"
exit 0
