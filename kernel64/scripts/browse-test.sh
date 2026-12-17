#!/bin/sh
# browse-test.sh - the browser on the web (browse-3): pages fetched by
# `browse` over QEMU's own network from servers on this host.
#
#   usage: browse-test.sh IMAGE DISK LOG SITE
#
# DISK has browse; this script adds /etc/hosts (taaj.test is 10.0.2.2,
# this host as the machine sees it), /etc/tls/root.der and rsa-root.der
# (the tls crate's test roots, which the machine then trusts), and
# p521.der, a certificate the crate cannot read: left out, and the
# others trusted all the same (https-roots-1). Three servers:
#
#   browse-host.py      HTTP: a page with a sheet, a picture (SITE's
#                       look/tile.png), two forms and four links; a
#                       redirect, a chunked page, a body too big, an
#                       answer too slow, a redirect to itself; a login
#                       by POST that answers 303 with a cookie, and a
#                       page that says whose cookie came back (K235).
#                       It keeps connections: the page, its sheet and
#                       its picture come over one.
#   openssl s_server    HTTPS (-WWW): a page, its Ed25519 chain checked
#                       up to root.der, for the name taaj.test
#   openssl s_server    the same with an RSA chain, as most of the public
#                       web's are, up to rsa-root.der (https-roots-1)
#
# Typed in the machine's terminal:
#
#   browse http://10.0.2.2:PORT/     the page, its sheet and picture
#     Tab, "taaj os", Enter          the form sent by GET: /find?q=taaj+os
#     Backspace                      back to the page
#     Tab x3, Enter                  /moved: 302 to /next/, in chunks
#     Backspace, Tab x4, Enter       /big: refused, larger than a page
#     Tab, Enter                     /slow: given up after ten seconds
#     Tab, Enter                     /loop: given up after five redirects
#     Tab, "me", Enter               the login sent by POST: 303 to /home,
#                                    which the cookie set says is me's
#     q
#   browse https://taaj.test:PORT/index.html     over TLS 1.3
#     q
#   browse https://taaj.test:RSA_PORT/index.html     the RSA chain
#     q
#   browse http://10.0.2.2:PORT/gz, /deflate, /bomb, /br   compressed
#     bodies (browse-gzip-1): two pages undone (q); a bomb refused and
#     an encoding it cannot read said (browse ends by itself: no q)

set -u
IMAGE=$1
DISK=$2
LOG=$3
SITE=$4
HERE=$(dirname "$0")
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
CERTS="$ROOT/tls/tests/certs"

fail() {
    echo "FAIL: $1 (log: $LOG)"
    exit 1
}

said() {
    grep -aEq "$1" "$LOG" || fail "$2"
}

# keys TEXT: the QEMU key names that type it (key-names.py).
keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

free_port() {
    python3 -I -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])'
}

# The names and the trusted root, on the machine's disk.
printf '# browse64-test: this host, as the machine sees it\n10.0.2.2 taaj.test\n' > "$LOG.hosts"
"$TFSTOOL" mkdir "$DISK" etc > /dev/null 2>&1
"$TFSTOOL" mkdir "$DISK" etc/tls > /dev/null 2>&1
"$TFSTOOL" put "$DISK" etc/hosts "$LOG.hosts" > /dev/null || fail "cannot put /etc/hosts on the disk"
"$TFSTOOL" put "$DISK" etc/tls/root.der "$CERTS/root.der" > /dev/null || fail "cannot put /etc/tls/root.der on the disk"
"$TFSTOOL" put "$DISK" etc/tls/rsa-root.der "$CERTS/rsa-root.der" > /dev/null || fail "cannot put /etc/tls/rsa-root.der on the disk"
"$TFSTOOL" put "$DISK" etc/tls/p521.der "$CERTS/ec-p521.der" > /dev/null || fail "cannot put /etc/tls/p521.der on the disk"

rm -f "$LOG.ports" "$LOG.host" "$LOG.host.peers" "$LOG.tls" "$LOG.rsa" "$LOG"
: > "$LOG.host"
"$HERE/browse-host.py" "$LOG.ports" "$LOG.host" "$SITE/look/tile.png" &
peer=$!
ticks=0
until [ -s "$LOG.ports" ] || [ $ticks -ge 50 ]; do
    sleep 0.1
    ticks=$((ticks + 1))
done
[ -s "$LOG.ports" ] || { kill $peer 2>/dev/null; fail "the web server (browse-host.py) did not start"; }
read -r port < "$LOG.ports"

# HTTPS: OpenSSL's server giving files from a directory of one page.
WWW="$LOG.www"
rm -rf "$WWW"
mkdir -p "$WWW"
printf '<!doctype html><title>Secure - TheTaaJ</title><p>Over TLS 1.3.\n' > "$WWW/index.html"
tls_port=$(free_port)
# Its log by an absolute name: it runs in the page's directory (-WWW
# serves files from there), and LOG may be relative (the first run's
# s_server never started: its log could not be opened from there).
TLS_LOG=$(cd "$(dirname "$LOG")" && pwd)/$(basename "$LOG").tls
(cd "$WWW" && exec openssl s_server -quiet -WWW -tls1_3 -accept "$tls_port" -cert "$CERTS/leaf.pem" -key "$CERTS/leaf.key.pem" -cert_chain "$CERTS/intermediate.pem" < /dev/null > "$TLS_LOG" 2>&1) &
tlsd=$!
rsa_port=$(free_port)
RSA_LOG=$(cd "$(dirname "$LOG")" && pwd)/$(basename "$LOG").rsa
(cd "$WWW" && exec openssl s_server -quiet -WWW -tls1_3 -accept "$rsa_port" -cert "$CERTS/rsa-leaf.pem" -key "$CERTS/rsa-leaf.key.pem" -cert_chain "$CERTS/rsa-intermediate.pem" < /dev/null > "$RSA_LOG" 2>&1) &
rsad=$!

front="http://10.0.2.2:$port/"
KEYS="see:[shell],ready $(keys "browse $front") ret see:Fetched,-,TheTaaJ \
tab see:field,1: $(keys 'taaj os') ret see:Found:,taaj,os \
backspace see:back,to \
tab tab tab see:link,1: ret see:Next,-,TheTaaJ \
backspace see:back,to \
tab tab tab tab see:link,2: ret see:cannot,read \
tab see:link,3: ret see:no,answer,in \
tab see:link,4: ret see:more,than,5,redirects \
tab see:field,3: $(keys me) ret see:Home:,me \
q see:[browse],quit \
$(keys "browse https://taaj.test:$tls_port/index.html") ret next:Secure,-,TheTaaJ q next:[browse],quit \
$(keys "browse https://taaj.test:$rsa_port/index.html") ret next:Secure,-,TheTaaJ q next:[browse],quit \
$(keys "browse http://10.0.2.2:$port/gz") ret see:Gzipped,-,TheTaaJ q next:[browse],quit \
$(keys "browse http://10.0.2.2:$port/deflate") ret see:Deflated,-,TheTaaJ q next:[browse],quit \
$(keys "browse http://10.0.2.2:$port/bomb") ret next:/bomb: ~ \
$(keys "browse http://10.0.2.2:$port/br") ret next:/br: ~"

echo "Booting x86_64 on QEMU's own network, browsing this host's servers (log: $LOG)..."
DISK="$DISK" SMP=1 KEYS="$KEYS" QEMU_ARGS="-netdev user,id=n0 -device virtio-net-pci,netdev=n0" \
    "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 120
kill -TERM $peer $tlsd $rsad 2>/dev/null
wait $peer $tlsd $rsad 2>/dev/null

echo "  the host was asked:"
sed 's/^/    /' "$LOG.host"
grep -ao '\[browse\] .*' "$LOG" | grep -av '^\[browse\] window' | sed 's/^/  /'

said "\\[browse\\] window [0-9]+ open, 640x480; from the web: 1 name\\(s\\) in /etc/hosts, 2 certificate\\(s\\) trusted, 1 left out" "browse did not read /etc/hosts and /etc/tls (two roots trusted, the P-521 one left out)"
said "\\[browse\\] fetched http://10\\.0\\.2\\.2:$port/: 200, [0-9]+ bytes of text/html" "browse did not fetch the front page"
said "\\[browse\\] fetched http://10\\.0\\.2\\.2:$port/s\\.css: 200" "browse did not fetch the page's style sheet"
said "\\[browse\\] picture http://10\\.0\\.2\\.2:$port/pic/tile\\.png: 64x32" "browse did not fetch and decode the page's picture (joined with the page's address)"
said "\\[browse\\] http://10\\.0\\.2\\.2:$port/: 1 style sheet\\(s\\) linked, [0-9]+ CSS rules in all, 1 picture\\(s\\)" "browse did not use the fetched sheet and picture"
said "\\[browse\\] http://10\\.0\\.2\\.2:$port/: \"Fetched - TheTaaJ\"" "browse did not lay out the fetched page"
said "\\[browse\\] connections so far: 1 made, 2 requests on a kept one; 0 cookies held" "the page, its sheet and its picture did not come over one kept connection (K235)"
[ "$(head -3 "$LOG.host.peers" | cut -d' ' -f1 | sort -u | wc -l)" -eq 1 ] || fail "the host saw the page, its sheet and its picture on more than one connection"
said "\\[browse\\] form 1 sent: http://10\\.0\\.2\\.2:$port/find\\?q=taaj\\+os" "the form was not sent by GET with what was typed"
grep -qx 'GET /find?q=taaj+os' "$LOG.host" || fail "the host was not asked /find?q=taaj+os"
said "\\[browse\\] http://10\\.0\\.2\\.2:$port/find\\?q=taaj\\+os: \"Found: taaj os - TheTaaJ\"" "browse did not show the form's answer"
said "\\[browse\\] http://10\\.0\\.2\\.2:$port/moved redirects \\(302\\) to http://10\\.0\\.2\\.2:$port/next/" "browse did not follow the redirect"
said "\\[browse\\] http://10\\.0\\.2\\.2:$port/next/: \"Next - TheTaaJ\"" "browse did not read the chunked page it was redirected to"
said "\\[browse\\] cannot read http://10\\.0\\.2\\.2:$port/big: larger than this reader takes" "browse did not refuse the page over its size limit"
said "\\[browse\\] cannot read http://10\\.0\\.2\\.2:$port/slow: no answer in 10 seconds" "browse did not give up on the slow server after ten seconds"
said "\\[browse\\] cannot read http://10\\.0\\.2\\.2:$port/loop: more than 5 redirects" "browse did not stop following redirects after five"
[ "$(grep -c '^GET /loop$' "$LOG.host")" -eq 6 ] || fail "the redirect to itself was not asked exactly six times (the first and five redirects)"
said "\\[browse\\] fetched https://taaj\\.test:$tls_port/index\\.html: 200" "browse did not fetch the page over HTTPS (s_server: $LOG.tls)"
said "\\[browse\\] https://taaj\\.test:$tls_port/index\\.html: \"Secure - TheTaaJ\"" "browse did not show the page fetched over HTTPS"
said "\\[browse\\] fetched https://taaj\\.test:$rsa_port/index\\.html: 200" "browse did not fetch the page over HTTPS with an RSA chain (s_server: $LOG.rsa)"
said "\\[browse\\] https://taaj\\.test:$rsa_port/index\\.html: \"Secure - TheTaaJ\"" "browse did not show the page fetched with an RSA chain"
grep -qx 'ACCEPT-ENCODING gzip, deflate' "$LOG.host" || fail "browse did not ask for gzip and deflate"
said "\\[browse\\] http://10\\.0\\.2\\.2:$port/gz: \"Gzipped - TheTaaJ\", 46[0-9]{3} bytes" "browse did not undo the gzip page (46 kB of text from a few hundred bytes)"
said "\\[browse\\] http://10\\.0\\.2\\.2:$port/deflate: \"Deflated - TheTaaJ\"" "browse did not undo the deflate page"
said "\\[browse\\] cannot read http://10\\.0\\.2\\.2:$port/bomb: larger than this reader takes" "browse did not refuse 3 MiB undone from 3 KiB"
said "\\[browse\\] cannot read http://10\\.0\\.2\\.2:$port/br: sent in an encoding browse cannot read \\(br\\)" "browse did not say it cannot read br"
said "\\[browse\\] form 2 sent by POST: http://10\\.0\\.2\\.2:$port/login, 7 bytes" "the login form was not sent by POST (K235)"
grep -qx 'POST /login' "$LOG.host" || fail "the host was not sent POST /login"
grep -qx 'BODY user=me' "$LOG.host" || fail "the POST's body was not user=me"
said "\\[browse\\] http://10\\.0\\.2\\.2:$port/login redirects \\(303\\) to http://10\\.0\\.2\\.2:$port/home" "browse did not follow the POST's 303"
grep -A1 -x 'GET /home' "$LOG.host" | grep -qx 'COOKIE session=me' || fail "the cookie the 303 set did not come back with GET /home"
said "\\[browse\\] http://10\\.0\\.2\\.2:$port/home: \"Home: me - TheTaaJ\"" "browse did not show the page of the session its cookie named"
grep -a 'has not answered for' "$LOG" && fail "a service stopped answering during the test"
exit 0
