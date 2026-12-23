#!/bin/sh
# netsurf-web-test.sh - NetSurf fetches a page with a PNG and a JPEG from
# this host, over http and over https, and shows them (K235 step 3,
# k235-web-1: M8's "open a web page with images in the browser"); a
# server whose certificate is not for the name asked is refused, and
# NetSurf's error page shown instead.
#
#   usage: netsurf-web-test.sh IMAGE DISK LOG NETSURF RES
#
#   IMAGE    the ISO (x86_64; NetSurf is built for it only so far)
#   DISK     the disk to make and boot with
#   NETSURF  tools/build-netsurf.sh's program, RES its resources
#
# The certificates: made here, each run, with openssl - a test CA (P-256,
# its key never leaving this run's directory) and under it a leaf for
# web.taaj.test (P-256, ECDSA with SHA-256). The CA goes in /etc/tls on
# this test's own disk only (made new each run): never in the /etc/tls
# TheTaaJ ships (tools/put-roots.sh's).
#
# The disk: /bin/netsurf, its resources in /share/netsurf, /etc/hosts
# (web.taaj.test and wrong.taaj.test both 10.0.2.2, this host as the
# machine sees it), /etc/tls/netsurf-web-test-ca.der. The server:
# netsurf-web-host.py, HTTP and HTTPS (the leaf, TLS 1.3) - /start
# redirects to /page.html (sent in gzip), which has a 160 x 120 PNG of
# #e01a7a, the JPEG image/testdata/base444.jpg (37 x 29, sent in
# chunks) below it, and two pictures that must be refused: a broken PNG
# and one that says 9000 x 9000.
#
# Typed in the terminal, each run by name so that NetSurf has its
# manifest's names (user/manifests/netsurf.manifest: windows, net, the
# files to read), each window closed by Alt+F4 before the next:
#   1. netsurf -w 640 -h 480 http://10.0.2.2:HTTP/start
#        the redirect followed, the page and its pictures fetched; on the
#        screen the PNG solid at its size and the JPEG below it within a
#        few levels of libjpeg's pixels, and the paragraph below them
#        anti-aliased - TrueType, from the disk's /fonts (k235-fonts-2)
#        (netsurf-web-check.py pictures);
#        the broken PNG and the 9000 x 9000 one refused, said, and the
#        page drawn all the same
#   2. netsurf -w 640 -h 480 https://web.taaj.test:HTTPS/start
#        the same over TLS 1.3, the chain checked up to the test CA, for
#        web.taaj.test
#   3. netsurf -w 640 -h 480 https://wrong.taaj.test:HTTPS/start
#        the same server, its certificate not for wrong.taaj.test:
#        refused ("the server's certificate was refused: ... not for this
#        name"), the server told (its log: a TLS failure, no request),
#        NetSurf's error page shown and no picture of the page's
#        (netsurf-web-check.py refused)
set -u
IMAGE=$1
DISK=$2
LOG=$3
NETSURF=$4
RES=$5
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
PHOTO=$ROOT/image/testdata/base444
fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}
said() {
    grep -aEq "$1" "$LOG" || fail "$2"
}
heard() {
    grep -aEq "$1" "$LOG.host" || fail "$2"
}
keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}
# The first of a step's screens that passes: check MODE STEP ARGS... If
# none does, the first screen's reason is said.
check() {
    mode=$1
    step=$2
    shift 2
    : > "$LOG.$step.check"
    for screen in "$LOG.$step.ppm" "$LOG.${step}b.ppm" "$LOG.${step}c.ppm"; do
        python3 -I "$HERE/netsurf-web-check.py" "$mode" "$screen" "$@" > "$LOG.$step.this" && {
            sed 's/^/  /' "$LOG.$step.this"
            return 0
        }
        [ -s "$LOG.$step.check" ] || cp "$LOG.$step.this" "$LOG.$step.check"
    done
    fail "screen $step: $(head -1 "$LOG.$step.check")"
}
command -v openssl > /dev/null || fail "no openssl on this host: the test makes its certificates with it"

WORK=$(cd "$(dirname "$LOG")" && pwd)/$(basename "$LOG").work
rm -rf "$WORK"
mkdir -p "$WORK"

# The test CA and the leaf, valid from yesterday (the machine's clock is
# this host's) to the day after tomorrow.
FROM=$(date -u -d '-1 day' +%Y%m%d%H%M%SZ)
TO=$(date -u -d '+2 days' +%Y%m%d%H%M%SZ)
cat > "$WORK/ext.cnf" <<'EOF'
[ca]
basicConstraints = critical, CA:TRUE
keyUsage = critical, keyCertSign, cRLSign
[leaf]
basicConstraints = critical, CA:FALSE
keyUsage = critical, digitalSignature
extendedKeyUsage = serverAuth
subjectAltName = DNS:web.taaj.test
EOF
(
    cd "$WORK" &&
    openssl genpkey -algorithm ec -pkeyopt ec_paramgen_curve:P-256 -out ca.key.pem &&
    openssl req -new -key ca.key.pem -subj "/CN=netsurf-web64-test CA" -out ca.csr &&
    openssl x509 -req -in ca.csr -key ca.key.pem -sha256 -not_before "$FROM" -not_after "$TO" -extfile ext.cnf -extensions ca -out ca.pem &&
    openssl x509 -in ca.pem -outform DER -out ca.der &&
    openssl genpkey -algorithm ec -pkeyopt ec_paramgen_curve:P-256 -out leaf.key.pem &&
    openssl req -new -key leaf.key.pem -subj "/CN=web.taaj.test" -out leaf.csr &&
    openssl x509 -req -in leaf.csr -CA ca.pem -CAkey ca.key.pem -sha256 -not_before "$FROM" -not_after "$TO" \
        -set_serial "0x$(openssl rand -hex 8)" -extfile ext.cnf -extensions leaf -out leaf.pem &&
    openssl verify -CAfile ca.pem leaf.pem
) > "$WORK/openssl.log" 2>&1 || fail "openssl could not make the test certificates ($WORK/openssl.log)"

put() {
    "$TFSTOOL" put "$DISK" "$1" "$2" > /dev/null || fail "cannot put $1 on the disk"
}
directory() {
    "$TFSTOOL" mkdir "$DISK" "$1" > /dev/null 2>&1 || true
}
rm -f "$DISK" "$LOG".[123]*.ppm "$LOG".[123].check "$LOG".[123].this
# 24 MiB: NetSurf (4 MB), its resources, and /fonts (8.1 MB: put by
# tools/put-fonts.sh, as on every disk with a desktop - k235-fonts-2, so
# that the text is TrueType, DejaVu Sans, as a user's is).
"$TFSTOOL" mkfs "$DISK" 6144 > /dev/null && truncate -s 24M "$DISK" || fail "cannot make the disk"
TFSTOOL="$TFSTOOL" "$ROOT/tools/put-fonts.sh" "$DISK" > /dev/null || fail "cannot put the fonts on the disk"
directory bin
put bin/netsurf "$NETSURF"
directory share
directory share/netsurf
for file in "$RES"/*; do
    put "share/netsurf/$(basename "$file")" "$file"
done
printf '# netsurf-web64-test: this host, as the machine sees it\n10.0.2.2 web.taaj.test wrong.taaj.test\n' > "$WORK/hosts"
directory etc
directory etc/tls
put etc/hosts "$WORK/hosts"
put etc/tls/netsurf-web-test-ca.der "$WORK/ca.der"

rm -f "$LOG.ports" "$LOG.host" "$LOG"
: > "$LOG.host"
"$HERE/netsurf-web-host.py" "$LOG.ports" "$LOG.host" "$WORK/leaf.pem" "$WORK/leaf.key.pem" "$PHOTO.jpg" 2> "$LOG.host.err" &
peer=$!
ticks=0
until [ -s "$LOG.ports" ] || [ $ticks -ge 50 ]; do
    sleep 0.1
    ticks=$((ticks + 1))
done
[ -s "$LOG.ports" ] || { kill $peer 2>/dev/null; fail "the web server (netsurf-web-host.py) did not start: $(head -3 "$LOG.host.err")"; }
read -r http https < "$LOG.ports"

PLAIN="http://10.0.2.2:$http"
SECURE="https://web.taaj.test:$https"
WRONG="https://wrong.taaj.test:$https"
# A pause between screens: a monitor command waits 0.2 s after itself.
pause='!info,status !info,status'
screens() {
    echo "!screendump,$LOG.$1.ppm $pause !screendump,$LOG.${1}b.ppm $pause !screendump,$LOG.${1}c.ppm"
}
steps="see:[shell],ready $(keys "netsurf -w 640 -h 480 $PLAIN/start") ret"
steps="$steps next~~:[netsurf],a,page,loaded $(screens 1)"
steps="$steps alt-f4 next:[netsurf],the,window,closed"
steps="$steps $(keys "netsurf -w 640 -h 480 $SECURE/start") ret"
steps="$steps next~~:[netsurf],a,page,loaded $(screens 2)"
steps="$steps alt-f4 next:[netsurf],the,window,closed"
steps="$steps $(keys "netsurf -w 640 -h 480 $WRONG/start") ret"
steps="$steps next~~:certificate,was,refused next~~:[netsurf],a,page,loaded $(screens 3)"
steps="$steps alt-f4 next:[netsurf],the,window,closed $(keys 'echo done') ret ~"

echo "Booting to fetch a page of pictures in NetSurf, over http and https, from this host (log: $LOG)..."
DISK="$DISK" SMP=2 KEYS="$steps" QEMU_ARGS="-netdev user,id=n0 -device virtio-net-pci,netdev=n0" \
    "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 180
kill -TERM $peer 2>/dev/null
wait $peer 2>/dev/null

echo "  the host was asked:"
sed 's/^/    /' "$LOG.host"
grep -ao '\[netsurf\] \(fetch\|picture\|https\).*' "$LOG" | sed 's/^/  /'

# 1. http
said "\\[shell\\] line: \"netsurf -w 640 -h 480 $PLAIN/start\"" "the keys did not reach the shell"
grep -aq 'nsfb taaj: no window' "$LOG" && fail "$(grep -a 'nsfb taaj: no window' "$LOG" | head -1)"
said "\\[netsurf\\] fetched $PLAIN/start: 302, to /page.html" "NetSurf did not fetch $PLAIN/start and its redirect"
heard "^ACCEPT-ENCODING .*gzip" "the fetcher did not ask for gzip"
SIZES=$(grep -a '^GZIP ' "$LOG.host" | head -1)
[ -n "$SIZES" ] || fail "the server did not send the page in gzip"
WHOLE=${SIZES##* }
said "\\[netsurf\\] fetched $PLAIN/page.html: 200, $WHOLE bytes" "NetSurf did not fetch the page and undo its gzip ($WHOLE bytes)"
said "\\[netsurf\\] fetched $PLAIN/pink.png: 200, [0-9]+ bytes" "NetSurf did not fetch the PNG over http"
said "\\[netsurf\\] fetched $PLAIN/photo.jpg: 200, $(wc -c < "$PHOTO.jpg") bytes" "NetSurf did not fetch the chunked JPEG whole over http"
said "\\[netsurf\\] picture $PLAIN/broken.png refused: " "the broken PNG was not refused"
said "\\[netsurf\\] picture $PLAIN/huge.png refused: larger than the limit" "the 9000 x 9000 PNG was not refused for its size"
heard "^http GET /photo.jpg 10.0.2.2:$http$" "the server was not asked for the JPEG over http"
said '\[netsurf\] fonts: TrueType.*, 4 sans-serif faces from /fonts/sans, 2 serif from /fonts/serif' "NetSurf did not start its TrueType fonts with DejaVu Sans and Serif from /fonts (k235-fonts-2)"
grep -a '\[netsurf\] font .*left out' "$LOG" && fail "a font in /fonts was left out"
said '\[netsurf\] font /fonts/sans/DejaVuSans\.ttf loaded' "DejaVu Sans was not read for the page's text"
echo " http:"
check pictures 1 "$PHOTO.rgb"

# 2. https
said "\\[netsurf\\] https: 1 certificate\\(s\\) trusted, from /etc/tls" "NetSurf did not trust the test CA from /etc/tls"
said "\\[netsurf\\] fetched $SECURE/start: 302, to /page.html" "NetSurf did not fetch $SECURE/start over TLS"
said "\\[netsurf\\] fetched $SECURE/page.html: 200, $WHOLE bytes" "NetSurf did not fetch the page over TLS"
said "\\[netsurf\\] fetched $SECURE/pink.png: 200, [0-9]+ bytes" "NetSurf did not fetch the PNG over TLS"
said "\\[netsurf\\] fetched $SECURE/photo.jpg: 200, $(wc -c < "$PHOTO.jpg") bytes" "NetSurf did not fetch the JPEG over TLS"
heard "^https GET /pink.png web.taaj.test:$https$" "the server was not asked for the PNG over TLS, for web.taaj.test"
echo " https:"
check pictures 2 "$PHOTO.rgb"

# 3. the wrong name
said "\\[netsurf\\] fetch of $WRONG/start failed: the server's certificate was refused: a certificate that is not good, or not for this name" \
    "NetSurf did not refuse the certificate for wrong.taaj.test"
grep -aq "wrong.taaj.test" "$LOG.host" && fail "the server was asked for a page under the wrong name: the certificate was not checked"
heard "^TLS-FAILED " "the server was not told that its certificate was refused"
echo " the wrong name:"
check refused 3

said '\[shell\] line: "echo done"' "the shell did not get its keys back after NetSurf"
grep -aE 'netsurf.*(exited with code [1-9]|ended by signal)' "$LOG" && fail "NetSurf did not end well"
grep -a 'has not answered for' "$LOG" && fail "a service stopped answering during the test"
echo "netsurf-web-test: a PNG and a JPEG fetched and shown over http and https (the test CA trusted, gzip, chunks, a redirect), two bad pictures refused, and a certificate for another name refused"
