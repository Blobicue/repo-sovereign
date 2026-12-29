#!/bin/bash
# Cuts the power of a throwaway virtual machine while someone pushes to it and writes issues. Run it on the computer
# that runs the machine. repo-sovereign must be installed there with --admin tester.
#   ON    a command that runs a shell command in the machine as root, such as "ssh -p 2222 root@127.0.0.1"
#   CUT   a command that stops the machine at once, such as killing QEMU, and starts it again
#   PW    tester's password
#   tests/power-cuts.sh [ROUNDS]
# The last push before a cut may be missing, but no issue, and nothing may be damaged, and pushing must go on.
set -euo pipefail
: "${ON:?}" "${CUT:?}" "${PW:?}"; W=$(mktemp -d)
fail() { echo "FAIL: $*"; exit 1; }
ready='for i in $(seq 120); do curl -fs -m 2 http://127.0.0.1:3000/api/healthz >/dev/null && break; sleep 0.5; done;'
$ON "$ready curl -s -o /dev/null -u tester:$PW -H 'Content-Type: application/json' http://127.0.0.1:3000/api/v1/user/repos -d '{\"name\":\"power\",\"auto_init\":true,\"default_branch\":\"main\"}'"
for n in $(seq "${1:-5}"); do
  $ON "$ready d=\$(mktemp -d); git clone -q http://tester:$PW@127.0.0.1:3000/tester/power.git \$d && cd \$d || exit 1
    i=0; while :; do i=\$((i+1)); echo \$i-\$RANDOM >f\$i; git add .; git -c user.name=t -c user.email=t@example.com commit -qm \$i; h=\$(git rev-parse HEAD); git push -q 2>/dev/null && echo push \$h; curl -fs -m 9 -o /dev/null -u tester:$PW -H 'Content-Type: application/json' http://127.0.0.1:3000/api/v1/repos/tester/power/issues -d \"{\\\"title\\\":\\\"\$h\\\"}\" && echo issue \$h; done" >"$W/confirmed" 2>/dev/null &
  sleep $((6 + n % 3)).$((RANDOM % 10)); $CUT; wait || true
  c=$(wc -l <"$W/confirmed"); [ "$c" -gt 0 ] || fail "round $n: nobody could push"
  $ON "$ready cat >/tmp/confirmed; g='runuser -u git -- git -C /var/lib/forgejo/repositories/tester/power.git'; lost=0; gone=0; sql(){ runuser -u git -- sqlite3 /var/lib/forgejo/data/forgejo.db \"\$1\"; }
    while read -r what h; do case \$what in
      push) \$g merge-base --is-ancestor \$h main 2>/dev/null || lost=\$((lost+1));;
      issue) [ \"\$(sql \"select count(*) from issue where name='\$h'\")\" = 1 ] || gone=\$((gone+1));; esac; done </tmp/confirmed
    \$g fsck --full --no-dangling >/dev/null 2>&1 && d=whole || d=DAMAGED
    db=\$(sql 'pragma integrity_check')
    echo \"\$lost \$gone \$d \$db\"" <"$W/confirmed" >"$W/result"
  read -r lost gone state db <"$W/result"; echo "round $n: $c pushes and issues confirmed, $lost pushes and $gone issues lost, repository $state, database $db"
  [ "$state $db" = "whole ok" ] && [ "$lost" -le 1 ] && [ "$gone" = 0 ] || fail "round $n"
done
echo "ALL PASSED"
