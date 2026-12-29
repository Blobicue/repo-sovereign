#!/bin/bash
# Stress and attack test. Run ONLY on a throwaway Ubuntu or Debian server, as root:
#   tests/stress.sh PATH_TO_REPO_SOVEREIGN [SECONDS]
# It installs, attacks the server as an outsider, as a member and over SSH, then lets six people
# push for SECONDS (default 60) while backups run one after another, and checks that nothing is lost.
set -euo pipefail
own=$(realpath "$1"); T=${2:-60}; D=git.test.example; W=$(mktemp -d); REPO=/srv/repo-sovereign-stress; L=http://127.0.0.1:3000
[ "$(id -u)" = 0 ] && [ ! -e /etc/repo-sovereign ] && [ ! -e "$REPO" ] || { echo "needs root on a fresh server"; exit 1; }
say() { echo "--- $*"; }
fail() { echo "FAIL: $*"; exit 1; }
grep -q " $D" /etc/hosts || echo "127.0.0.1 $D" >>/etc/hosts
"$own" install --domain $D --admin tester --admin-email t@example.com --backup-repo $REPO --local-certs | sed 's/password: .*/password: (hidden)/'
PW="Test-$(od -An -N12 -tx1 /dev/urandom | tr -d ' ')"; cd /
runuser -u git -- env HOME=/var/lib/forgejo forgejo --config /etc/forgejo/app.ini admin user change-password --username tester --password "$PW" --must-change-password=false >/dev/null
CA=/var/lib/caddy/.local/share/caddy/pki/authorities/local/root.crt
C=(curl -s -m 30 --cacert $CA -H 'Content-Type: application/json')
O=("${C[@]}" -u "tester:$PW"); M=("${C[@]}" -u "mallory:$PW"); H=https://$D
code() { "$@" -o /dev/null -w '%{http_code}'; }
# want CODE WHAT COMMAND...
want() { local w=$1 n=$2 g; shift 2; g=$(code "$@") || true; [[ " $w " == *" $g "* ]] || fail "$n: got $g, wanted $w"; }
want 201 "create secret" "${O[@]}" $H/api/v1/user/repos -d '{"name":"secret","private":true,"auto_init":true,"default_branch":"main"}'
want 201 "create open" "${O[@]}" $H/api/v1/user/repos -d '{"name":"open","auto_init":true,"default_branch":"main"}'
want 201 "create member" "${O[@]}" $H/api/v1/admin/users -d "{\"username\":\"mallory\",\"email\":\"m@example.com\",\"password\":\"$PW\",\"must_change_password\":false}"

say "an outsider"
[ -z "$(ss -ltnH | awk '{print $4}' | grep -vE '^(127\.|\[::1\])|:(22|80|443)$')" ] || fail "an unexpected port is open"
for p in tester/secret api/v1/repos/tester/secret tester/secret/raw/branch/main/README.md; do want 404 "$p" "${C[@]}" "$H/$p"; done
want 401 "clone" "${C[@]}" "$H/tester/secret.git/info/refs?service=git-upload-pack"
want 401 "admin" "${C[@]}" $H/api/v1/admin/users
want 403 "internal" "${C[@]}" $H/api/internal/manager/processes
want 403 "sign-up" curl -s -m 30 --cacert $CA $H/user/sign_up -d "user_name=eve&email=e@example.com&password=$PW&retype=$PW"
"${C[@]}" -D - -o /dev/null $H/ | grep -qi '^x-content-type-options: nosniff' || fail "a protection header is missing"

say "a member"
A=$H/api/v1
want 404 "read secret" "${M[@]}" $A/repos/tester/secret
want 403 "admin" "${M[@]}" $A/admin/users
want 403 "change open" "${M[@]}" -X PATCH $A/repos/tester/open -d '{"private":true}'
want 403 "add self" "${M[@]}" -X PUT $A/repos/tester/open/collaborators/mallory -d '{"permission":"admin"}'
want 201 "create mine" "${M[@]}" $A/user/repos -d '{"name":"mine","auto_init":true,"default_branch":"main"}'
want 403 "Git hook" "${M[@]}" -X PATCH $A/repos/mallory/mine/hooks/git/post-receive -d '{"content":"id"}'
for u in $L/tester/secret.git http://127.0.0.1:2019/config/ http://169.254.169.254/ "http://[::1]:3000/x.git" file:///etc/passwd /var/lib/forgejo/repositories/tester/secret.git; do
  want 422 "import $u" "${M[@]}" $A/repos/migrate -d "{\"clone_addr\":\"$u\",\"repo_name\":\"x\"}"
done

say "SSH"
ssh-keygen -q -t ed25519 -N '' -f "$W/k"
want 201 "key" "${M[@]}" $A/user/keys -d "{\"title\":\"k\",\"key\":\"$(cat "$W/k.pub")\"}"
K=(timeout 8 ssh -i "$W/k" -o IdentitiesOnly=yes -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR)
for x in id 'bash -i' "git-upload-pack 'tester/secret.git'" "git-upload-pack '../../../etc'" "git-upload-pack 'mallory/mine.git;id'"; do
  if out=$("${K[@]}" git@$D "$x" </dev/null 2>&1 | tr -d '\0'); then fail "SSH allowed: $x"; fi
  [[ "$out" != *uid=* && "$out" == *Forgejo:* ]] || fail "SSH answered '$out' to: $x"
done
"${K[@]}" -N -L 13999:127.0.0.1:2019 git@$D >/dev/null 2>&1 & sleep 2
if curl -s -m 3 -o /dev/null http://127.0.0.1:13999/config/; then fail "SSH opened a tunnel"; fi
curl -s -m 3 -o /dev/null http://127.0.0.1:2019/config/ || fail "the tunnel test proves nothing"

say "six people pushing for $T seconds, with backups all the time"
U=http://tester:$PW@127.0.0.1:3000/tester; end=$((SECONDS + T))
for r in 1 2 3 4 5 6; do want 201 "create s$r" "${O[@]}" $A/user/repos -d "{\"name\":\"s$r\",\"auto_init\":true,\"default_branch\":\"main\"}"; git clone -q "$U/s$r.git" "$W/s$r"; done
person() {
  cd "$W/s$1"; local i=0 ok=0
  while [ $SECONDS -lt $end ]; do
    i=$((i + 1)); head -c 20000 /dev/urandom | base64 >f$i; git add .; git -c user.name=t -c user.email=t@example.com commit -qm $i
    # Refused only during the moment in which a backup has Forgejo stopped.
    if git push -q 2>/dev/null; then ok=$((ok + 1)); else sleep 0.5; fi
  done
  # The last backup may still have Forgejo stopped.
  for _ in $(seq 60); do git push -q 2>/dev/null && break; sleep 1; done
  [ "$(git rev-parse HEAD)" = "$(git ls-remote -q origin main | cut -f1)" ] || return 1
  echo "    person $1: $ok of $i pushes at the first try, all arrived"
}
P=(); for r in 1 2 3 4 5 6; do person $r & P+=($!); done
n=0; while [ $SECONDS -lt $end ]; do repo-sovereign backup >"$W/b" 2>&1 || { cat "$W/b"; fail "a backup failed under load"; }; n=$((n + 1)); sleep 3; done
for p in "${P[@]}"; do wait "$p" || fail "a push was lost"; done
echo "    $n backups, all good"
[ "$(systemctl show -P NRestarts forgejo)" = 0 ] || fail "Forgejo crashed"
repo-sovereign backup; repo-sovereign check
echo "ALL PASSED"
