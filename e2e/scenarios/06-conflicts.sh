# Scenario 6: conflicts (DESIGN.md §12). With the network between the two
# machines cut, the same thing changes on both; after reconnecting, the
# newest wins and nothing is lost. desktop changes first, laptop second, so
# laptop's copy is the newest and desktop's is the one set aside.

two_machines
share_acme
on_ok laptop 'cd ~/src/acme && roam use claude'
on_ok laptop 'cd ~/src/acme/api && roam run claude -p "start"'
sid=$(printf '%s' "$OUT" | sed -n 's/^session //p')
T="~/src/acme/.roam/claude/projects/-home-dev-src-acme-api/$sid.jsonl"
require_wait "transcript on desktop before the split" 60 desktop "test \$(wc -l < $T) -eq 2"
require_wait "in sync before the split" 60 laptop "$(in_sync_script '~/src/acme')"
G='git -c user.name=E2E -c user.email=e2e@example.invalid'

say "split: both machines change NOTES.md, the transcript and api's main branch"
net_cut laptop
on_ok desktop "echo 'desktop version' > ~/src/acme/NOTES.md
  cd ~/src/acme/api && roam run claude --resume $sid -p 'desktop branch' >/dev/null
  echo desk > desk.txt && git add desk.txt && $G commit -qm 'desktop work' && git rev-parse HEAD"
desk_head=$(printf '%s' "$OUT" | tail -n1)
# Strictly later on laptop (mtimes and transcript timestamps).
on_ok laptop 'sleep 2'
on_ok laptop "echo 'laptop version' > ~/src/acme/NOTES.md
  cd ~/src/acme/api && roam run claude --resume $sid -p 'laptop branch' >/dev/null
  echo lap > lap.txt && git add lap.txt && $G commit -qm 'laptop work' && git rev-parse HEAD"
lap_head=$(printf '%s' "$OUT" | tail -n1)
net_restore laptop
# BUG-5 intended behaviour: a repo can be briefly missing objects while it
# receives, but `roam status` must not say "in sync" then. Sample desktop
# from the reconnect until main is laptop's commit, fsck is clean and
# status says in sync (or 150s).
docker exec -d -u dev roam-e2e-desktop bash -c "
  out=~/.e2e/bug5-samples; : > \$out; end=\$((\$(date +%s) + 150))
  while [ \$(date +%s) -lt \$end ]; do
    head=\$(git -C ~/src/acme/api rev-parse -q --verify main)
    if git -C ~/src/acme/api fsck --no-progress --no-dangling >/dev/null 2>&1; then fsck=ok; else fsck=broken; fi
    st=\$(cd ~/src/acme && roam status 2>&1 | tr '\n' ' ')
    insync=no; echo \"\$st\" | grep -q '✓ in sync with' && ! echo \"\$st\" | grep -qE '⇣|⇡|receiving|sending|waiting|unknown' && insync=yes
    echo \"\$(date +%T.%N | cut -c1-12) main=\${head:0:8} fsck=\$fsck insync=\$insync | \$st\" >> \$out
    [ \"\$fsck\" = broken ] && [ \$insync = yes ] && echo \"VIOLATION \$st\" >> \$out
    [ \"\$head\" = $lap_head ] && [ \$fsck = ok ] && [ \$insync = yes ] && break
    sleep 0.2
  done; touch ~/.e2e/bug5-done" || fail_abort "start the BUG-5 sampler"

say "plain file: the newest wins, the other is kept"
check_wait "NOTES.md: laptop's newer version on desktop" 180 desktop 'grep -qx "laptop version" ~/src/acme/NOTES.md'
check_wait "NOTES.md: laptop keeps its version" 60 laptop 'grep -qx "laptop version" ~/src/acme/NOTES.md'
check_wait "desktop: roam conflicts lists NOTES.md" 60 desktop \
  'roam conflicts | grep -E "acme/NOTES.md +[0-9]+ [A-Z][a-z]{2} [0-9]{2}:[0-9]{2} +laptop.s newer kept, yours saved"'
check "desktop: its version is saved under ~/.roam/conflicts" desktop \
  'grep -rlx "desktop version" ~/.roam/conflicts/ | grep -q "NOTES.sync-conflict"'
# Waits: other files of the split (the transcript, .git files) can still be
# arriving, each one's copy handled a moment after it lands.
check_wait "no *.sync-conflict-* copy is left inside acme on desktop" 30 desktop \
  '! find ~/src/acme -name "*.sync-conflict-*" ! -name ".syncthing.*" | grep -q .'

say "transcript (a tree): union, no line lost, identical bytes"
check_wait "transcript has both branches on laptop" 120 laptop "grep -q 'desktop branch' $T && grep -q 'laptop branch' $T"
check_wait "transcript has both branches on desktop" 120 desktop "grep -q 'desktop branch' $T && grep -q 'laptop branch' $T"
on desktop "md5sum < $T"; desk_md5=$OUT
on laptop "md5sum < $T"; lap_md5=$OUT
if [ -n "$desk_md5" ] && [ "$desk_md5" = "$lap_md5" ]; then pass "transcript md5 equal on both"; else
  fail "transcript md5 equal on both" "laptop $lap_md5 / desktop $desk_md5"; fi
check "transcript: 6 lines (2 shared + 2 per side), every uuid once" laptop \
  "test \$(wc -l < $T) -eq 6 && test \$(jq -r .uuid $T | sort -u | wc -l) -eq 6"
check "transcript: every parentUuid is in the file (a valid tree)" laptop \
  "jq -r '.parentUuid // empty' $T | while read -r p; do grep -q \"\\\"uuid\\\":\\\"\$p\\\"\" $T || exit 1; done"
check "transcript: the newest branch (laptop's) is the last line" laptop \
  "tail -n1 $T | grep -q 'laptop branch'"
# Chained, not just a tree: resume follows the parents from the last entry
# and must see both branches (found on real machines).
check "transcript: the resumed chain holds all 6 entries (desktop's branch chained in)" laptop \
  "test \$(jq -s 'map(select(.uuid)) | (map({key: .uuid, value: .parentUuid}) | from_entries) as \$p | [last.uuid | recurse(\$p[.]; . != null)] | length' $T) -eq 6"
check_wait "the transcript merge is logged" 60 desktop "roam conflicts --all | grep -qE 'claude ${sid:0:8} +([0-9]+ [A-Z][a-z]{2} [0-9:]+ +)?merged'"

say "git branch: the newest wins, the other commit kept under refs/roam/conflicts"
check_wait "api main is laptop's commit on desktop" 120 desktop "test \"\$(git -C ~/src/acme/api rev-parse main)\" = $lap_head"
check_wait "api main is laptop's commit on laptop" 60 laptop "test \"\$(git -C ~/src/acme/api rev-parse main)\" = $lap_head"
check_wait "desktop's commit kept as refs/roam/conflicts/desktop/main (desktop)" 120 desktop \
  "test \"\$(git -C ~/src/acme/api rev-parse refs/roam/conflicts/desktop/main)\" = $desk_head"
check_wait "desktop's commit kept as refs/roam/conflicts/desktop/main (laptop)" 120 laptop \
  "test \"\$(git -C ~/src/acme/api rev-parse refs/roam/conflicts/desktop/main 2>/dev/null)\" = $desk_head"
check "desktop: roam conflicts lists the branch" desktop \
  'roam conflicts | grep -qE "acme/api branch main +([0-9]+ [A-Z][a-z]{2} [0-9:]+ +)?laptop won, yours kept as roam/conflicts/desktop/main"'
# Refs may arrive before their objects (accepted by design, BUG-5); what
# must hold instead is that status does not say "in sync" meanwhile (the
# sampler started at the reconnect, checked below) and that the repo
# converges.
check_wait "desktop: api repo consistent eventually (git fsck)" 60 desktop 'git -C ~/src/acme/api fsck --no-progress --no-dangling'
require_wait "the BUG-5 sampler finished" 160 desktop 'test -f ~/.e2e/bug5-done'
on desktop 'cat ~/.e2e/bug5-samples'; printf '%s\n' "$OUT" >"$SCENARIO_DIR/bug5-samples.txt"
say "BUG-5 sampler: $(printf '%s\n' "$OUT" | grep -c 'fsck=broken') of $(printf '%s\n' "$OUT" | grep -c 'main=') samples had missing objects; $(printf '%s\n' "$OUT" | grep -c '^VIOLATION') said in sync meanwhile; $(printf '%s\n' "$OUT" | grep -c 'waiting for git objects') showed waiting for git objects"
check_not_out "desktop: status never says in sync while objects are missing" 'VIOLATION'
check_out "desktop: the sampler saw the repo converge (main moved, fsck clean, in sync)" "main=${lap_head:0:8} fsck=ok insync=yes"
check "laptop: api repo consistent (git fsck)" laptop 'git -C ~/src/acme/api fsck --no-progress --no-dangling'
# BUG-4 fix: conflict copies of per-machine git files (COMMIT_EDITMSG,
# index, logs/) are dropped, never kept for review. Checked on the files,
# not only on the list, so it cannot pass while no conflict is handled.
check_wait "git bookkeeping conflict copies are dropped, not kept for review" 60 desktop \
  '! find ~/src/acme/api/.git ~/.roam/conflicts \( -name "COMMIT_EDITMSG.sync-conflict-*" -o -name "index.sync-conflict-*" -o -path "*/logs/*sync-conflict*" \) 2>/dev/null | grep . && ! roam conflicts | grep "/.git/"'

say "the two daemons agree"
on laptop 'roam conflicts --all'; lap_conf=$OUT
on desktop 'roam conflicts --all'; desk_conf=$OUT
if printf '%s' "$lap_conf" | grep -q 'no conflicts'; then
  pass "only the machine whose copy lost resolves (laptop has no records)"
else
  fail "only the machine whose copy lost resolves (laptop has no records)" "laptop:
$lap_conf
desktop:
$desk_conf"
fi
on laptop 'cd ~/src/acme && find . -path ./.stfolder -prune -o -path ./.stversions -prune -o -name ".syncthing.*" -prune -o -name .stignore -prune -o -path "./.roam/local" -prune -o -path "./scratch" -prune -o -path "./node_modules" -prune -o -type f -print0 | sort -z | xargs -0 md5sum'
lap_sums=$OUT
on desktop 'cd ~/src/acme && find . -path ./.stfolder -prune -o -path ./.stversions -prune -o -name ".syncthing.*" -prune -o -name .stignore -prune -o -path "./.roam/local" -prune -o -path "./scratch" -prune -o -path "./node_modules" -prune -o -type f -print0 | sort -z | xargs -0 md5sum'
desk_sums=$OUT
if [ "$lap_sums" = "$desk_sums" ]; then pass "every synced file identical on both"; else
  fail "every synced file identical on both" "$(diff <(printf '%s\n' "$lap_sums") <(printf '%s\n' "$desk_sums") | head -20)"; fi

say "take --mine restores desktop's NOTES.md"
on desktop 'roam conflicts | grep "acme/NOTES.md" | awk "{print \$1}"'
n=$OUT
on desktop "roam conflicts take $n --mine"
check_out "take --mine: your version in place" 'your version in place'
check "desktop: NOTES.md is desktop's version again" desktop 'grep -qx "desktop version" ~/src/acme/NOTES.md'
check_wait "laptop receives the restored version" 60 laptop 'grep -qx "desktop version" ~/src/acme/NOTES.md'
check "laptop's version is kept, not lost" desktop 'grep -rlx "laptop version" ~/.roam/conflicts/ | grep -q .'
on desktop 'roam conflicts'
check_not_out "NOTES.md no longer pending" 'acme/NOTES.md'

say "leftovers"
# BUG-3 fix: conflict copies are never synced; they stay on the machine
# Syncthing made them on (desktop), whose daemon moves them to
# ~/.roam/conflicts. Checked at once: nothing should ever reach laptop.
check "desktop's ignore file keeps conflict copies local (*.sync-conflict-*)" desktop \
  'grep -qxF "*.sync-conflict-*" ~/src/acme/.stignore || grep -qxF "(?d)*.sync-conflict-*" ~/src/acme/.stignore'
check "no conflict copy, nor a temp of one, ever reached laptop" laptop \
  '! find ~/src/acme -name "*sync-conflict*" | grep .'
# Temp files of real files can be left by a pull that lost to a local
# change (seen: laptop pulled desktop's .git/logs/HEAD at the reconnect,
# "file modified but not rescanned"). Intended (BUG-3 fix): the daemon
# removes them once 10 minutes old and the folder idle. Not waited for:
# their mtime is backdated, as in scenario 08.
for m in laptop desktop; do
  on $m 'find ~/src/acme -name ".syncthing.*.tmp"'
  if [ -z "$OUT" ]; then say "$m: no Syncthing temp file in acme"; continue; fi
  say "$m: $(printf '%s\n' "$OUT" | wc -l | tr -d ' ') Syncthing temp file(s) in acme; backdating them"
  on_ok $m 'find ~/src/acme -name ".syncthing.*.tmp" -exec touch -d "11 minutes ago" {} +'
  check_wait "$m: Syncthing temp files in acme removed once 10+ minutes old" 150 $m \
    '! find ~/src/acme -name ".syncthing.*.tmp" | grep .'
done
check "desktop's conflict copies went to ~/.roam/conflicts, not left in acme" desktop \
  'test -n "$(find ~/.roam/conflicts -name "*sync-conflict*" -type f)" && ! find ~/src/acme -name "*.sync-conflict-*" | grep .'
check "no daemon exited on laptop" laptop '! test -s ~/.e2e/daemon-exits'
check "no daemon exited on desktop" desktop '! test -s ~/.e2e/daemon-exits'
