#!/bin/bash
# End-to-end test. Run ONLY on a throwaway Ubuntu or Debian server, as root:
#   tests/e2e.sh PATH_TO_OWNFORGE
# It installs, adds data, damages a repository, then wipes the forge and restores it.
set -euo pipefail
own=$(realpath "$1"); D=git.test.example; W=$(mktemp -d); REPO=/srv/ownforge-e2e
[ "$(id -u)" = 0 ] && [ ! -e /etc/ownforge ] && [ ! -e "$REPO" ] || { echo "needs root on a fresh server"; exit 1; }
say() { echo "--- $*"; }
fail() { echo "FAIL: $*"; exit 1; }
grep -q " $D" /etc/hosts || echo "127.0.0.1 $D" >>/etc/hosts
CA=/var/lib/caddy/.local/share/caddy/pki/authorities/local/root.crt
api() { curl -fsS --retry 5 --retry-all-errors --cacert $CA -u "tester:$PW" -H 'Content-Type: application/json' "https://$D/api/v1/$1" "${@:2}"; }

say "a failed install can be repeated"
if "$own" install --domain $D --admin tester --admin-email t@example.com --backup-repo /proc/nope --local-certs; then fail "bad storage accepted"; fi
"$own" install --domain $D --admin tester --admin-email t@example.com --backup-repo $REPO --local-certs | sed 's/password: .*/password: (hidden)/'
if "$own" install --domain $D --admin tester --admin-email t@example.com --backup-repo $REPO; then fail "installed twice"; fi

say "use it over HTTPS and SSH"
PW="Test-$(od -An -N12 -tx1 /dev/urandom | tr -d ' ')"; cd /
runuser -u git -- env HOME=/var/lib/forgejo forgejo --config /etc/forgejo/app.ini admin user change-password --username tester --password "$PW" --must-change-password=false >/dev/null
api user/repos -d '{"name":"demo","private":true,"auto_init":true,"default_branch":"main"}' >/dev/null
api repos/tester/demo/issues -d '{"title":"keep me"}' >/dev/null
ssh-keygen -q -t ed25519 -N '' -f "$W/k"
api user/keys -d "{\"title\":\"k\",\"key\":\"$(cat "$W/k.pub")\"}" >/dev/null
export GIT_SSH_COMMAND="ssh -i $W/k -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR"
git clone -q git@$D:tester/demo.git "$W/w"; echo 'héllo' >"$W/w/f.txt"
git -C "$W/w" add .; git -C "$W/w" -c user.name=t -c user.email=t@example.com commit -qm test; git -C "$W/w" push -q
[ "$(curl -s -o /dev/null -w '%{http_code}' --cacert $CA https://$D/tester/demo)" = 404 ] || fail "private repository is visible"
ss -ltn | grep -q '127.0.0.1:3000' || fail "Forgejo listens beyond this computer"

say "a failed backup starts Forgejo again"
cp /etc/ownforge/backup-password "$W/pw"; echo wrong >/etc/ownforge/backup-password
if ownforge backup; then fail "wrong password accepted"; fi
systemctl is-active -q forgejo || fail "Forgejo stayed down"
cp "$W/pw" /etc/ownforge/backup-password

say "a damaged repository fails the check"
R=/var/lib/forgejo/repositories/tester/demo.git; cp -a $R "$W/good"
o=$(find $R/objects -type f -path '*/??/*' | head -1); chmod u+w "$o"; echo junk >"$o"
ownforge backup; if ownforge check; then fail "damage was not noticed"; fi
rm -rf $R; mv "$W/good" $R; ownforge backup; ownforge check

say "wipe the forge and restore it"
systemctl disable -q --now forgejo ownforge-backup.timer ownforge-check.timer
rm -rf /etc/ownforge /etc/forgejo /var/lib/forgejo /var/lib/ownforge /usr/local/bin/{forgejo,ownforge} /etc/caddy/Caddyfile /etc/systemd/system/{forgejo,ownforge-*}.*
"$own" restore --backup-repo $REPO --password-file "$W/pw"
[ "$(api repos/tester/demo/raw/f.txt)" = 'héllo' ] || fail "file is missing"
api repos/tester/demo/issues | grep -q 'keep me' || fail "issue is missing"
git -C "$W/w" fetch -q || fail "SSH access is missing"
ownforge backup; ownforge check; ownforge status
echo "ALL PASSED"
