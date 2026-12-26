#!/bin/sh
# git-http-test.sh - Git on TheTaaJ cloning, pushing and fetching over
# HTTP and HTTPS (K260): `git-remote-http`, TheTaaJ's own remote
# helper, carrying git's protocol to the host's `git http-backend`
# over QEMU's own network.
#
#   usage: git-http-test.sh IMAGE DISK LOG GIT HELPERS SH
#
#   IMAGE    the ISO
#   DISK     the disk to make and boot with
#   GIT      tools/build-git.sh's git for x86_64
#   HELPERS  the directory with git-remote-http and git-remote-https
#            (and rm)
#   SH       TheTaaJ's sh, as /bin/sh: git runs a credential helper
#            through it
#
# On the host: a bare repository, origin.git, with one commit and a
# tag, served by git-http-host.py twice - over HTTP, and over HTTPS
# with the tls crate's test chain for the name taaj.test (the machine
# trusts its root: /etc/tls/root.der; /etc/hosts says taaj.test is
# 10.0.2.2). Its post-receive hook makes a commit of the host's on the
# branch "host" after each push, for the machine to fetch.
#
# On TheTaaJ (/g/run, sourced by the shell):
#   git clone http://10.0.2.2:PORT/origin.git /work     version 2
#   a commit, git push origin main                       a pack
#   git push origin main:side, then :side                create, delete
#   git fetch origin                                     the host's commit
#   git ls-remote origin
#   git clone https://taaj.test:PORT/origin.git /secure  over TLS 1.3
#   Logging in (git-login-1): the HTTPS server keeps /private/ for the
#   login me, password se@cret (GIT_HTTP_LOGIN):
#   git clone https://me:se%40cret@taaj.test:PORT/private/origin.git
#                                         the address's login, after a 401
#   git -c credential.helper="store --file=/g/creds" clone ...
#                                         git credential fill's, and
#                                         approved
#   /g/wrong: the address with another password: "did not take the
#   login", and the server saw it refused
#   /g/nologin: no login and no helper: "asks to log in", git
#   credential not let prompt (GIT_TERMINAL_PROMPT=0, the helper's own)
#   The certificate (k261-rest-1), each a script of its own:
#   /g/badname: https://wrong.taaj.test:PORT/ - the same server, its
#   certificate not for that name: refused, no request made under it
#   /g/badca: -c http.sslCAInfo=/g/other.pem - another CA alone trusted
#   (the file in place of /etc/tls): refused, "signed by no one trusted"
#   /g/noverify: -c http.sslVerify=false - refused before connecting
#   /g/userca: http.https://me@taaj.test:PORT/.sslCAInfo=/g/other.pem
#   and a clone of https://me@taaj.test:PORT/ - git's settings asked for
#   with the address's user (never a password), so the setting for that
#   user matches: refused, "signed by no one trusted"
#   /g/pemca: -c http.sslCAInfo=/g/root.pem, with /etc/tls/root.der
#   taken away first - cloned: the roots from the file
#
# Then the host's git checks origin.git: whole (fsck --strict), main is
# the machine's commit on top of the host's, "side" is gone.

set -u
IMAGE=$1
DISK=$2
LOG=$3
GIT=$4
HELPERS=$5
SH=$6
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
CERTS="$ROOT/tls/tests/certs"

fail() {
    echo "FAIL: $1 (log: $LOG)"
    [ -n "${http:-}" ] && kill $http $https 2>/dev/null
    exit 1
}

said() {
    grep -aEq "$1" "$LOG" || fail "$2"
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

command -v git > /dev/null || fail "the host has no git to serve and check the repository with"
WORK=$(cd "$(dirname "$LOG")" && pwd)/$(basename "$LOG").work
rm -rf "$WORK" "$LOG"
mkdir -p "$WORK/srv" "$WORK/g" "$WORK/seed"

# ---- the host's repository ----
GITH="git -c user.name=Host -c user.email=host@thetaaj.invalid -c init.defaultBranch=main"
$GITH init -q --bare "$WORK/srv/origin.git" || fail "cannot make origin.git"
git -C "$WORK/srv/origin.git" config http.receivepack true
$GITH init -q "$WORK/seed"
printf 'A repository on the host.\n' > "$WORK/seed/README.txt"
$GITH -C "$WORK/seed" add README.txt
$GITH -C "$WORK/seed" commit -q -m "From the host"
$GITH -C "$WORK/seed" tag -a -m "The host's tag" v0
$GITH -C "$WORK/seed" push -q "$WORK/srv/origin.git" main v0 || fail "cannot seed origin.git"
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

# ---- the servers ----
cat "$CERTS/leaf.pem" "$CERTS/intermediate.pem" > "$WORK/chain.pem"
: > "$LOG.host"
: > "$LOG.host-tls"
"$HERE/git-http-host.py" "$WORK/srv" "$WORK/port" "$LOG.host" &
http=$!
GIT_HTTP_LOGIN='me:se@cret' "$HERE/git-http-host.py" "$WORK/srv" "$WORK/tls-port" "$LOG.host-tls" "$WORK/chain.pem" "$CERTS/leaf.key.pem" &
https=$!
ticks=0
until { [ -s "$WORK/port" ] && [ -s "$WORK/tls-port" ]; } || [ $ticks -ge 50 ]; do
    sleep 0.1
    ticks=$((ticks + 1))
done
[ -s "$WORK/port" ] && [ -s "$WORK/tls-port" ] || fail "the git servers (git-http-host.py) did not start"
read -r port < "$WORK/port"
read -r tls_port < "$WORK/tls-port"

# ---- the machine's script and disk ----
cat > "$WORK/g/run" <<EOF
# Git over HTTP on TheTaaJ (K260).
git clone -q http://10.0.2.2:$port/origin.git /work
echo step: cloned
cd /work
git config user.name "TheTaaJ Test"
git config user.email test@thetaaj.invalid
git config color.ui false
git config maintenance.auto false
git --no-pager log --format=%s
echo A line from TheTaaJ. >> README.txt
git commit -q -a -m "Pushed from TheTaaJ"
git push -q origin main
echo step: pushed
git push -q origin main:refs/heads/side
git push -q origin :refs/heads/side
echo step: side made and deleted
git fetch -q origin
git --no-pager log --format=%s -1 origin/host
git ls-remote origin
echo step: fetched
git clone -q https://taaj.test:$tls_port/origin.git /secure
cd /secure
git --no-pager log --format=%s -1
git clone -q https://me:se%40cret@taaj.test:$tls_port/private/origin.git /withurl
echo step: logged in by the address
git -c credential.helper="store --file=/g/creds" clone -q https://taaj.test:$tls_port/private/origin.git /withhelper
cd /withhelper
git --no-pager log --format=%s -1
echo step: logged in by the helper
echo git http script: all done
EOF
printf 'git clone -q https://me:wrong@taaj.test:%s/private/origin.git /wrong\n' "$tls_port" > "$WORK/g/wrong"
printf 'git clone -q https://taaj.test:%s/private/origin.git /nologin\n' "$tls_port" > "$WORK/g/nologin"
printf 'git clone -q https://wrong.taaj.test:%s/origin.git /badname\n' "$tls_port" > "$WORK/g/badname"
printf 'git -c http.sslCAInfo=/g/other.pem clone -q https://taaj.test:%s/origin.git /badca\n' "$tls_port" > "$WORK/g/badca"
printf 'git -c http.https://me@taaj.test:%s/.sslCAInfo=/g/other.pem clone -q https://me@taaj.test:%s/origin.git /userca\n' "$tls_port" "$tls_port" > "$WORK/g/userca"
printf 'git -c http.sslVerify=false clone -q https://taaj.test:%s/origin.git /noverify\n' "$tls_port" > "$WORK/g/noverify"
# The clone's commit said with a mark only a clone that worked prints.
printf 'rm /etc/tls/root.der\ngit -c http.sslCAInfo=/g/root.pem clone -q https://taaj.test:%s/origin.git /pemca\ncd /pemca\ngit --no-pager log --format=pemca:%%s -1\ncd /\n' "$tls_port" > "$WORK/g/pemca"
# git-credential-store's file: the login, the URL way (its @ encoded).
printf 'https://me:se%%40cret@taaj.test:%s\n' "$tls_port" > "$WORK/g/creds"
printf '# githttp64-test: this host, as the machine sees it\n10.0.2.2 taaj.test wrong.taaj.test\n' > "$WORK/hosts"

put() {
    "$TFSTOOL" put "$DISK" "$1" "$2" > /dev/null || fail "cannot put $1 on the disk"
}
directory() {
    "$TFSTOOL" mkdir "$DISK" "$1" > /dev/null 2>&1 || true
}
rm -f "$DISK"
# 32 MiB: git (4 MB), the helpers, two clones, room to write.
"$TFSTOOL" mkfs "$DISK" 8192 > /dev/null && truncate -s 32M "$DISK" || fail "cannot make the disk"
directory bin
put bin/git "$GIT"
put bin/git-remote-http "$HELPERS/git-remote-http"
put bin/git-remote-https "$HELPERS/git-remote-https"
# rm, for /g/pemca to take /etc/tls's root away (k261-rest-1).
put bin/rm "$HELPERS/rm"
put bin/sh "$SH"
directory g
put g/run "$WORK/g/run"
put g/wrong "$WORK/g/wrong"
put g/nologin "$WORK/g/nologin"
put g/creds "$WORK/g/creds"
for script in badname badca userca noverify pemca; do put g/$script "$WORK/g/$script"; done
put g/other.pem "$CERTS/other-root.pem"
put g/root.pem "$CERTS/root.pem"
directory etc
directory etc/tls
put etc/hosts "$WORK/hosts"
put etc/tls/root.der "$CERTS/root.der"

steps="$(keys 'time source /g/run') ret see~~:step:,cloned see~~:step:,pushed see~~:side,made see~~:step:,fetched see~~:all,done ~"
steps="$steps $(keys 'source /g/wrong') ret ~~ $(keys 'source /g/nologin') ret ~~"
steps="$steps $(keys 'source /g/badname') ret ~~ $(keys 'source /g/badca') ret ~~ $(keys 'source /g/userca') ret ~~ $(keys 'source /g/noverify') ret ~~ $(keys 'source /g/pemca') ret ~~"
steps="$steps $(keys 'echo done') ret ~"

echo "Booting x86_64 on QEMU's own network, git cloning from and pushing to this host (log: $LOG)..."
DISK="$DISK" SMP=2 KEYS="$steps" QEMU_ARGS="-netdev user,id=n0 -device virtio-net-pci,netdev=n0" \
    "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 240
kill -TERM $http $https 2>/dev/null
wait $http $https 2>/dev/null

echo "  the host was asked (HTTP):"
sed 's/^/    /' "$LOG.host"
echo "  and over HTTPS:"
sed 's/^/    /' "$LOG.host-tls"

said '\[shell\] line: "time source /g/run"' "the keys did not reach the shell"
grep -aE 'fatal:|error:' "$LOG" | sed 's/^/  /'
said '^step: cloned' "the script did not get past the clone"
said '^From the host' "the clone over HTTP has not the host's commit"
grep -q "^GET /origin.git/info/refs?service=git-upload-pack 200 version=2" "$LOG.host" || fail "the helper did not ask for protocol version 2"
grep -q "^POST /origin.git/git-upload-pack 200 version=2" "$LOG.host" || fail "the helper did not POST git's fetch requests"
said '^step: pushed' "the script did not get past the push"
[ "$(grep -c '^POST /origin.git/git-receive-pack 200' "$LOG.host")" -eq 3 ] || fail "not three pushes reached the server (main, side made, side deleted)"
said '^Made by the host after the push' "git fetch did not bring the host's new commit"
said "^[0-9a-f]{40}	refs/heads/host" "git ls-remote did not list the host's branch"
said '^step: fetched' "the script did not get past the fetch"
grep -q "^POST /origin.git/git-upload-pack 200 version=2" "$LOG.host-tls" || fail "nothing was fetched over HTTPS"
said '^git http script: all done' "the script did not get to its end (the clone over HTTPS?)"
[ "$(grep -ac '^Pushed from TheTaaJ' "$LOG")" -ge 1 ] || fail "the clone over HTTPS has not the commit the machine pushed"
grep -a "source: /g/run: stopped" "$LOG" && fail "the script stopped part way: a git command failed"
# Logging in (git-login-1).
grep -q "^GET /private/origin.git/info/refs?service=git-upload-pack 401 login" "$LOG.host-tls" || fail "the private repository was not first asked for without a login"
said '^step: logged in by the address' "the clone with the address's login did not work"
said '^step: logged in by the helper' "the clone with git's credential helper did not work"
[ "$(grep -c '^POST /private/origin.git/git-upload-pack 200 version=2' "$LOG.host-tls")" -ge 2 ] || fail "not both logged-in clones fetched from the private repository"
grep -q "^GET /private/origin.git/info/refs?service=git-upload-pack 401 wrong login" "$LOG.host-tls" || fail "the wrong password was not sent and refused"
said 'the server did not take the login for me \(HTTP 401\)' "the wrong password was not said to be refused"
said 'the server asks to log in \(HTTP 401\), and git credential fill gave none: .*terminal prompts disabled' "a clone with no login and no helper did not say it must log in (and why git gave none)"
grep -a 'se@cret' "$LOG" && fail "the password was shown"
# The certificate (k261-rest-1).
said 'fatal: https://wrong.taaj.test:[0-9]+/origin.git: .*TLS refused: a certificate that is not good, or not for this name' "a certificate for another name was not refused, and said"
grep -q " host=wrong.taaj.test" "$LOG.host-tls" && fail "a request was made under wrong.taaj.test, whose certificate was refused"
said 'TLS refused: a certificate signed by no one trusted' "with another CA alone in http.sslCAInfo, the server's certificate was not refused, and said"
sed -n '/line: "source \/g\/userca"/,/ran "source \/g\/userca"/p' "$LOG" | grep -aq 'TLS refused: a certificate signed by no one trusted' \
    || fail "with another CA in http.<address with its user>.sslCAInfo, the server's certificate was not refused (git's settings not asked for with the user)"
said "http.sslVerify is false: git on TheTaaJ always checks the server's certificate" "http.sslVerify false was not refused, and said"
said '^pemca:[A-Za-z]' "the clone trusting the root from http.sslCAInfo's PEM file alone did not work"
grep -a 'has not answered for' "$LOG" && fail "a service stopped answering during the test"

# ---- on the host: what the machine pushed ----
CHECK="git -C $WORK/srv/origin.git"
$CHECK fsck --strict --no-progress > "$WORK/fsck.out" 2>&1 || fail "the host's git fsck --strict found origin.git broken (see $WORK/fsck.out)"
[ "$($CHECK log --format=%s main | tr '\n' '|')" = "Pushed from TheTaaJ|From the host|" ] || fail "origin.git's main is not the machine's commit on the host's"
[ "$($CHECK log -1 --format='%an <%ae>' main)" = "TheTaaJ Test <test@thetaaj.invalid>" ] || fail "the pushed commit's author is not right"
printf 'A repository on the host.\nA line from TheTaaJ.\n' > "$WORK/README.want"
$CHECK show main:README.txt | cmp -s - "$WORK/README.want" || fail "README.txt as pushed is not what the machine wrote"
$CHECK rev-parse -q --verify refs/heads/side > /dev/null && fail "the branch side was not deleted"
echo "git on TheTaaJ cloned over HTTP (protocol v2) and HTTPS, pushed a commit, made and deleted a branch, and fetched the host's commit: the host's git finds origin.git whole"
echo "git logged in to a private repository with the address's login and with a credential helper; a wrong password and none were refused, and said"
echo "git refused a certificate for another name, one from a CA it was not told to trust (http.sslCAInfo, also for the address with its user), and http.sslVerify false; it trusted the root from http.sslCAInfo's file alone"
exit 0
