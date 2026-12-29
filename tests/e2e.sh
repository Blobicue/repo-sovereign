#!/bin/bash
# End-to-end test. Run ONLY on a throwaway Ubuntu or Debian server, as root:
#   tests/e2e.sh PATH_TO_REPO_SOVEREIGN
# It imports one public repository, which needs 30 of the 60 requests an hour that GitHub allows
# without a token. GITHUB_TOKEN_FILE can name a file with one,
# and SKIP_IMPORT=1 leaves this part out.
# It installs, adds data, damages a repository, then wipes the forge and restores it.
set -euo pipefail
own=$(realpath "$1"); D=git.test.example; W=$(mktemp -d); REPO=/srv/repo-sovereign-e2e
[ "$(id -u)" = 0 ] && [ ! -e /etc/repo-sovereign ] && [ ! -e "$REPO" ] || { echo "needs root on a fresh server"; exit 1; }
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
cp /etc/repo-sovereign/backup-password "$W/pw"; echo wrong >/etc/repo-sovereign/backup-password
if repo-sovereign backup; then fail "wrong password accepted"; fi
systemctl is-active -q forgejo || fail "Forgejo stayed down"
cp "$W/pw" /etc/repo-sovereign/backup-password

say "a killed backup does not leave Forgejo off"
systemctl start --no-block repo-sovereign-backup
for i in $(seq 200); do [ -e /var/lib/repo-sovereign/stopped-for-backup ] && break; sleep .02; done
sleep .2; systemctl kill -s KILL repo-sovereign-backup || true; sleep 1
if systemctl is-active -q forgejo; then fail "the backup was not killed in time"; fi
systemctl start repo-sovereign-watch; systemctl is-active -q forgejo || fail "Forgejo stayed off"

say "alerts"
cat >"$W/rx.py" <<'PY'
import http.server, sys
class H(http.server.BaseHTTPRequestHandler):
    def log_message(s, *a): pass
    def do_POST(s):
        t = s.rfile.read(int(s.headers.get('Content-Length', 0))).decode()
        open(sys.argv[1], 'a').write(s.path + ' ' + t + '\n')
        s.send_response(200); s.send_header('Content-Length', '0'); s.end_headers()
    do_GET = do_POST
http.server.ThreadingHTTPServer(('127.0.0.1', 28350), H).serve_forever()
PY
A="$W/alerts"; python3 "$W/rx.py" "$A" & RX=$!; sleep 1
echo http://127.0.0.1:28350/alert >"$W/a"; echo http://127.0.0.1:28350/beat >"$W/h"
repo-sovereign alerts-setup --alert-url-file "$W/a" --heartbeat-url-file "$W/h"
grep -q 'this is a test' "$A" || fail "no test alert"
systemctl start repo-sovereign-watch; grep -q 'the last backup failed' "$A" || fail "no alert"
n=$(wc -l <"$A"); systemctl start repo-sovereign-watch; [ "$(wc -l <"$A")" = "$n" ] || fail "the same alert was sent twice"
systemctl start repo-sovereign-backup; systemctl start repo-sovereign-watch
grep -q 'all problems are solved' "$A" || fail "no all-clear"
tail -1 "$A" | grep -q '^/beat' || fail "no heartbeat"
kill $RX

say "upgrade"
"$own" upgrade; systemctl is-active -q forgejo || fail "Forgejo is off after the upgrade"

say "an agent account stays within its limits"
api user/repos -d '{"name":"secret","private":true,"auto_init":true,"default_branch":"main"}' >/dev/null
"$own" agent-setup --repos tester/demo >"$W/agent"
AT=$(grep -oE '^    [0-9a-f]{40}$' "$W/agent" | tr -d ' ')
as_agent() { curl -sS -o "$W/answer" -w '%{http_code}' --cacert $CA -H "Authorization: token $AT" -H 'Content-Type: application/json' -X "$1" "https://$D/api/v1/$2" "${@:3}"; }
expect() { local want=$1 got; got=$(as_agent "${@:2}"); [[ $got == $want ]] || fail "agent: ${*:2} gave $got: $(head -c 200 "$W/answer")"; }
R=repos/tester/demo
expect 201 POST $R/branches -d '{"new_branch_name":"agent/x","old_ref_name":"main"}'
expect 201 POST $R/contents/a.txt -d '{"branch":"agent/x","content":"eA==","message":"a"}'
expect 201 POST $R/pulls -d '{"head":"agent/x","base":"main","title":"a"}'
PR=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["number"])' "$W/answer"); sleep 3
expect 403 POST $R/contents/b.txt -d '{"branch":"main","content":"eA==","message":"a"}'
expect 405 POST "$R/pulls/$PR/merge" -d '{"Do":"merge"}'
expect 405 POST "$R/pulls/$PR/merge" -d '{"Do":"merge","force_merge":true}'
expect 403 DELETE $R/branches/main
expect 403 DELETE $R/branch_protections/main
expect 403 PATCH $R -d '{"private":false}'
expect 409 POST $R/forks -d '{}'
expect 40? POST user/repos -d '{"name":"mine"}'
expect 404 GET repos/tester/secret
api "$R/pulls/$PR/merge" -d '{"Do":"merge"}' >/dev/null || fail "the owner cannot merge"
git -C "$W/w" pull -q; git -C "$W/w" -c user.name=t -c user.email=t@example.com commit -q --allow-empty -m owner; git -C "$W/w" push -q || fail "the owner cannot push"
"$own" agent-remove; expect 401 GET $R

if [ -n "${SKIP_IMPORT:-}" ]; then say "SKIPPED: import from GitHub"; else
say "import from GitHub"
GH=(); if [ -n "${GITHUB_TOKEN_FILE:-}" ]; then GH=(--token-file "$GITHUB_TOKEN_FILE"); fi
"$own" import-github --from Blobicue/repo-gate-mcp --to tester "${GH[@]}" | tee "$W/import"
grep -q 'copied and checked' "$W/import" || fail "the import was not checked"
[ "$(curl -s -o /dev/null -w '%{http_code}' --cacert $CA https://$D/tester/repo-gate-mcp)" = 404 ] || fail "the import is visible"
api repos/tester/repo-gate-mcp | grep -q '"has_actions":false' || fail "Actions are on in the import"
"$own" import-github --from Blobicue/repo-gate-mcp --to tester "${GH[@]}" | grep -q 'already here' || fail "imported twice"
fi

say "a damaged repository fails the check"
R=/var/lib/forgejo/repositories/tester/demo.git; cp -a $R "$W/good"
o=$(find $R/objects -type f -path '*/??/*' | head -1); chmod u+w "$o"; echo junk >"$o"
repo-sovereign backup; if repo-sovereign check; then fail "damage was not noticed"; fi
rm -rf $R; mv "$W/good" $R; repo-sovereign backup; repo-sovereign check

say "wipe the forge and restore it"
systemctl disable -q --now forgejo repo-sovereign-backup.timer repo-sovereign-check.timer repo-sovereign-watch.timer
rm -rf /etc/repo-sovereign /etc/forgejo /var/lib/forgejo /var/lib/repo-sovereign /usr/local/bin/{forgejo,repo-sovereign} /etc/caddy/Caddyfile /etc/systemd/system/{forgejo,repo-sovereign-*}.*
"$own" restore --backup-repo $REPO --password-file "$W/pw"
[ "$(api repos/tester/demo/raw/f.txt)" = 'héllo' ] || fail "file is missing"
api repos/tester/demo/issues | grep -q 'keep me' || fail "issue is missing"
git -C "$W/w" fetch -q || fail "SSH access is missing"
repo-sovereign backup; repo-sovereign check; repo-sovereign status
echo "ALL PASSED"
