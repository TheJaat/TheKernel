#!/bin/sh
# mail-test.sh - email on TheTaaJ (K236): `mail` lists and reads eve's
# INBOX over IMAP and sends a message over SMTP, both TLS from the first
# byte, to servers on this host (mail-host.py, with the tls crate's test
# chain for taaj.test; the machine trusts its root). The message sent
# to eve comes back in her INBOX and is read again; the host checks it
# with Python's own email parser.
#
#   usage: mail-test.sh IMAGE DISK LOG
#
# DISK is a test disk with the programs installed (make-test-disk):
# `mail` among them, with its manifest.

set -u
IMAGE=$1
DISK=$2
LOG=$3
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../../.." && pwd)
TFSTOOL=${TFSTOOL:-$ROOT/tools/tfstool-rs/target/release/tfstool}
CERTS="$ROOT/tls/tests/certs"
WORK="$LOG.work"

fail() {
    echo "FAIL: $1 (log: $LOG)"
    [ -n "${server:-}" ] && kill -TERM "$server" 2>/dev/null
    exit 1
}

keys() {
    python3 -I "$HERE/key-names.py" "$1" || fail "no keys for: $1"
}

rm -rf "$WORK"
mkdir -p "$WORK"

# ---- the servers ----
cat "$CERTS/leaf.pem" "$CERTS/intermediate.pem" > "$WORK/chain.pem"
printf 'Hello Eve,\nthis came from TheTaaJ: 10 \342\202\254, sch\303\266n.\n.a line with a dot first\n' > "$WORK/text"
: > "$LOG.host"
python3 -I "$HERE/mail-host.py" "$WORK/smtp-port" "$WORK/imap-port" "$LOG.host" "$WORK/chain.pem" "$CERTS/leaf.key.pem" "$WORK/text" &
server=$!
ticks=0
until { [ -s "$WORK/smtp-port" ] && [ -s "$WORK/imap-port" ]; } || [ $ticks -ge 50 ]; do
    sleep 0.1
    ticks=$((ticks + 1))
done
[ -s "$WORK/smtp-port" ] && [ -s "$WORK/imap-port" ] || fail "the mail servers (mail-host.py) did not start"
read -r smtp_port < "$WORK/smtp-port"
read -r imap_port < "$WORK/imap-port"

# ---- the disk: the settings, the password, the names, the trust ----
printf '# mail64-test: this host, as the machine sees it\n10.0.2.2 taaj.test\n' > "$WORK/hosts"
cat > "$WORK/mail.conf" <<EOF
# mail64-test's settings
address eve@taaj.test
user eve
password-file /etc/mailpass
smtp taaj.test:$smtp_port
imap taaj.test:$imap_port
EOF
printf 'secret\n' > "$WORK/mailpass"
put() {
    "$TFSTOOL" rm "$DISK" "$1" > /dev/null 2>&1
    "$TFSTOOL" put "$DISK" "$1" "$2" > /dev/null || fail "cannot put $1 on the disk"
}
"$TFSTOOL" mkdir "$DISK" etc > /dev/null 2>&1
"$TFSTOOL" mkdir "$DISK" etc/tls > /dev/null 2>&1
put etc/hosts "$WORK/hosts"
put etc/tls/root.der "$CERTS/root.der"
put etc/mail.conf "$WORK/mail.conf"
put etc/mailpass "$WORK/mailpass"
put etc/mail-text "$WORK/text"

steps="$(keys 'mail list') ret ~~"
steps="$steps $(keys 'mail read 2') ret ~~"
steps="$steps $(keys 'mail send -s Greetings eve@taaj.test < /etc/mail-text') ret ~~"
steps="$steps $(keys 'mail list') ret ~~"
steps="$steps $(keys 'mail read 3') ret ~~"
steps="$steps $(keys 'mail read 99') ret ~~"
steps="$steps $(keys 'echo mail done') ret ~"

echo "Booting x86_64 on QEMU's own network, mail to and from this host (log: $LOG)..."
DISK="$DISK" KEYS="$steps" QEMU_ARGS="-netdev user,id=n0 -device virtio-net-pci,netdev=n0" \
    "$HERE/qemu-boot.sh" "$IMAGE" "$LOG" 240
kill -TERM "$server" 2>/dev/null
wait "$server" 2>/dev/null

echo "  the host was asked:"
sed 's/^/    /' "$LOG.host"

said() { grep -aEq "$1" "$LOG" || fail "$2"; }
host() { grep -Eq "$1" "$LOG.host" || fail "$2"; }
! grep -aq "KERNEL PANIC\|CPU EXCEPTION" "$LOG" || fail "the kernel stopped"
! grep -q "^CHECK bad" "$LOG.host" || fail "the host found the message sent wrong: $(grep '^CHECK bad' "$LOG.host" | head -3)"
said '^mail: 2 message\(s\) in INBOX' "mail list did not list the two messages"
said '^  +1  Bob <bob@taaj.test> +Grüße aus Köln' "the first message's sender or encoded subject was not shown"
said '^N +2  zed@taaj.test +Two parts' "the second message was not shown as new"
said '^Subject: Two parts' "mail read 2 did not show the headers"
said '^The plain part: 日本語 ✓' "mail read 2 did not find the multipart's plain text"
host '^SMTP AUTH eve ok' "SMTP's AUTH PLAIN did not log in"
host '^SMTP DATA [0-9]+ bytes from MAIL FROM:<eve@taaj.test> to eve@taaj.test' "the message was not sent"
host "^CHECK ok: subject 'Greetings', from eve@taaj.test, to eve@taaj.test" "the host did not read the message as sent"
said '^mail: sent to eve@taaj.test' "mail send did not say it was sent"
said '^mail: 3 message\(s\) in INBOX' "the message sent did not come back"
said '^Subject: Greetings' "mail read 3 did not show the message sent"
said '^this came from TheTaaJ: 10 €, schön\.' "mail read 3 did not show the text as written"
said '^\.a line with a dot first' "a line starting with a dot was not sent as written"
said '^mail: the server refused: no message with UID 99' "mail read 99 did not say there is no such message"
host '^IMAP LOGIN "eve" \(password\)' "IMAP did not log in"
host '^IMAP UID STORE 2 \+FLAGS.SILENT \(\\\\Seen\)' "reading did not mark the message seen"
said '^mail done' "the shell did not go on"
grep -a '^mail: ' "$LOG" | head -8
echo "mail64-test: listed, read, sent and read back over TLS"
