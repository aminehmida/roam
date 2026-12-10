# Scenario 8: git bookkeeping (DESIGN.md §2 "Git bookkeeping conflicts",
# §10, §12). Background `git status` and `git fetch` run on both machines
# in a synced repo, as IDEs and prompts do, for a while. Afterwards no
# conflict files may be visible to the user and the repo must be sound.
#
# Plain git, without GIT_OPTIONAL_LOCKS: that is what an IDE or a shell
# without roam's recommendation runs (doctor only recommends the variable).

LOOP_SECONDS=${LOOP_SECONDS:-60}

two_machines
share_acme
say "a shared remote that moves: git daemon on laptop, a pusher every 2s"
on_ok laptop 'mkdir -p ~/remotes && git clone -q --bare ~/src/acme/api ~/remotes/api.git
  git -C ~/remotes/api.git config daemon.receivepack true
  git clone -q ~/remotes/api.git ~/remote-work'
docker exec -d -u dev roam-e2e-laptop git daemon --export-all --reuseaddr \
  --base-path=/home/dev/remotes --enable=receive-pack --port=9418 \
  || fail_abort "start git daemon"
wait_for 30 desktop 'git ls-remote git://laptop/api.git >/dev/null' || fail_abort "git daemon reachable" "$OUT"
on_ok laptop 'git -C ~/src/acme/api remote add origin git://laptop/api.git && git -C ~/src/acme/api fetch -q origin'
require_wait "remote config reaches desktop" 60 desktop 'git -C ~/src/acme/api remote | grep -qx origin'
require_wait "in sync before the loops" 60 laptop "$(in_sync_script '~/src/acme')"
pusher="cd ~/remote-work; end=\$((\$(date +%s) + $LOOP_SECONDS + 5))
  while [ \$(date +%s) -lt \$end ]; do
    date +%s%N > upstream.txt; git add upstream.txt
    git -c user.name=Upstream -c user.email=up@example.invalid commit -qm tick
    git push -q origin HEAD:upstream 2>>~/.e2e/pusher.err; sleep 2
  done"
docker exec -d -u dev roam-e2e-laptop bash -c "$pusher" || fail_abort "start pusher"

say "git status and git fetch loops on both machines for ${LOOP_SECONDS}s"
loop="cd ~/src/acme/api; end=\$((\$(date +%s) + $LOOP_SECONDS)); n=0
  while [ \$(date +%s) -lt \$end ]; do
    git status --porcelain >/dev/null 2>>~/.e2e/git-loop.err
    git fetch -q origin 2>>~/.e2e/git-loop.err
    n=\$((n + 1)); sleep 1
  done; echo \$n"
docker exec -u dev roam-e2e-desktop bash -c "$loop" >"$SCENARIO_DIR/desktop-loops.txt" 2>&1 &
loop_pid=$!
on laptop "$loop"
say "laptop ran $OUT rounds"
wait $loop_pid
say "desktop ran $(cat "$SCENARIO_DIR/desktop-loops.txt") rounds"

say "after the loops"
check_wait "laptop settles in sync" 120 laptop "$(in_sync_script '~/src/acme')"
check_wait "desktop settles in sync" 120 desktop "$(in_sync_script '~/src/acme')"
for m in laptop desktop; do
  check "$m: no *.sync-conflict-* file in acme" $m \
    '! find ~/src/acme -name "*.sync-conflict-*" ! -name ".syncthing.*" | grep .'
  check "$m: no conflict waiting for review" $m 'roam conflicts | grep -q "no conflicts to review"'
  check "$m: git status is clean" $m 'test -z "$(git -C ~/src/acme/api status --porcelain)"'
  check "$m: git fsck is clean" $m 'git -C ~/src/acme/api fsck --no-progress --no-dangling'
  check "$m: git ran without errors (no corrupt index, no lock clashes)" $m '! test -s ~/.e2e/git-loop.err || { cat ~/.e2e/git-loop.err; false; }'
  on $m 'jq -r "select(.kind == \"conflict\") | .text" ~/.roam/local/events.jsonl | tail -n 500 >/tmp/c; wc -l </tmp/c; sort /tmp/c | uniq -c'
  say "$m resolved: $(printf '%s' "$OUT" | head -n1) conflicts"
  printf '%s\n' "$OUT" >"$SCENARIO_DIR/$m-conflicts-resolved.txt"
done

say "stale Syncthing temp files (BUG-3 fix: removed once 10 minutes old, folder idle)"
# Both machines fetch the same objects while Syncthing pulls them from the
# peer; the local write wins and Syncthing's temp file is left behind. The
# daemon removes such a file only when an event named it, once the file is
# at least 10 minutes old (its mtime, temps.rs:126) and the folder is idle.
# The harness does not wait 10 real minutes: it first checks that young
# temp files are left alone, then backdates their mtime by 11 minutes.
temps() { on "$1" 'find ~/src/acme/api -name ".syncthing.*.tmp" | wc -l'; printf '%s' "$OUT" | tr -d ' '; }
lap_t=$(temps laptop); desk_t=$(temps desktop)
say "temp files after the loops: laptop $lap_t, desktop $desk_t"
if [ "$lap_t" -eq 0 ] && [ "$desk_t" -eq 0 ]; then
  say "no temp files this run: the cleanup is not exercised"
else
  # Young temp files must not be removed. New ones may still appear (the
  # pusher and Syncthing are still settling), so compare names, not counts.
  for m in laptop desktop; do
    on_ok $m 'find ~/src/acme/api -name ".syncthing.*.tmp" | sort > ~/.e2e/temps-before'
  done
  on_ok laptop 'sleep 75'   # observation window, longer than one cleanup pass (60s)
  gone=""
  for m in laptop desktop; do
    on $m 'while read -r f; do test -e "$f" || echo "$f"; done < ~/.e2e/temps-before'
    [ -n "$OUT" ] && gone="$gone
$m: $OUT"
  done
  if [ -z "$gone" ]; then pass "temp files younger than 10 minutes are left alone"; else
    fail "temp files younger than 10 minutes are left alone" "removed while young:$gone"; fi
  for m in laptop desktop; do
    on_ok $m 'find ~/src/acme/api -name ".syncthing.*.tmp" -exec touch -d "11 minutes ago" {} +'
  done
  for m in laptop desktop; do
    check_wait "$m: temp files 10+ minutes old are removed" 150 $m \
      '! find ~/src/acme/api -name ".syncthing.*.tmp" | grep .'
  done
  [ "$lap_t" -gt 0 ] && check "laptop: the cleanup is logged" laptop 'roam log -n 50 | grep -q "removed .* stale Syncthing temp"'
  [ "$desk_t" -gt 0 ] && check "desktop: the cleanup is logged" desktop 'roam log -n 50 | grep -q "removed .* stale Syncthing temp"'
fi

check "no daemon exited on laptop" laptop '! test -s ~/.e2e/daemon-exits'
check "no daemon exited on desktop" desktop '! test -s ~/.e2e/daemon-exits'
