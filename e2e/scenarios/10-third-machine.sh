# Scenario 10: a third machine (spare) joins later and receives everything.
# v0.1 has no `roam pair`: pair in Syncthing, then `roam setup` on each
# (README, main.rs). spare is paired with laptop only; desktop must learn
# about spare from the control folder (roam.toml).

two_machines
share_acme
on_ok laptop 'cd ~/src/acme && roam use claude && roam use gh && roam use git &&
  git config -f .roam/git/config user.email dev@acme.example &&
  echo "git_protocol: ssh" > .roam/gh/config.yml && echo "secret" > .roam/gh/hosts.yml'
on_ok laptop 'cd ~/src/acme/api && roam run claude -p "fix rate limiter"'
sid=$(printf '%s' "$OUT" | sed -n 's/^session //p')
require_wait "laptop in sync before spare joins" 60 laptop "$(in_sync_script '~/src/acme')"

say "spare starts and is paired with laptop in Syncthing"
up spare
pair laptop spare

say "laptop adds spare (roam setup again finds the new peer)"
roam_setup_through laptop
check_out "laptop: setup offers the new peer spare" 'peer "spare" found'
check_wait "laptop offers the control folder to spare" 60 spare \
  'st-api get /rest/cluster/pending/folders | jq -e "length > 0"'

say "roam setup on spare"
roam_setup_through spare
check_out "spare joins the control folder" 'joined laptop'
daemon_on spare
check_wait "spare in roam.toml on desktop too" 60 desktop 'grep -qxF "[machines.spare]" ~/.roam/roam.toml'
check_wait "desktop's Syncthing learns spare's device from roam.toml" 90 desktop \
  'st-api get /rest/config/devices | jq -e ".[] | select(.name==\"spare\")"'
check_wait "desktop connects to spare" 120 desktop "$(connected_script spare)"

say "acme is shared with spare"
on laptop 'cd ~/src/acme && roam share spare'
check_out "share spare" 'also lives on spare'
check_wait "acme arrives on spare" 120 spare 'test -f ~/src/acme/NOTES.md && test -f ~/src/acme/api/main.rs'
check_wait "the nested repo arrives intact" 60 spare \
  'git -C ~/src/acme/api log --oneline | grep -q "add main" && git -C ~/src/acme/api fsck --no-progress --no-dangling'
check_wait "the claude session arrives" 60 spare \
  "test -s ~/src/acme/.roam/claude/projects/-home-dev-src-acme-api/$sid.jsonl"
check "the gh portable file arrived, the secret did not" spare \
  'test -f ~/src/acme/.roam/gh/config.yml && ! test -e ~/src/acme/.roam/gh/hosts.yml'
check "ignored and excluded paths stay away" spare '! test -e ~/src/acme/node_modules && ! test -e ~/src/acme/scratch'
check_wait "spare: in sync with laptop and desktop" 120 spare \
  'cd ~/src/acme && s=$(roam status) && echo "$s" | grep -q "in sync with laptop" && echo "$s" | grep -q "in sync with desktop"'
check_wait "desktop shares acme with spare too" 90 desktop \
  'cd ~/src/acme && roam status | grep -q "in sync with spare"'
on spare 'cd ~/src/acme/api && roam which gh && git config user.email'
check_out "spare: gh resolves to acme" "gh → acme's profile"
check_out "spare: git identity applies" 'dev@acme.example'
on spare 'cd ~ && roam resume -n 5 </dev/null'
check_out "spare: resume lists laptop's session" 'claude +acme/api +fix rate limiter +laptop'
check_wait "doctor on laptop shows three machines" 90 laptop \
  'roam doctor | head -n1 | grep laptop | grep desktop | grep -q spare'

say "a change on desktop reaches spare (not only from laptop)"
on_ok desktop 'echo "from desktop" > ~/src/acme/desk.md'
check_wait "desktop's file arrives on spare" 60 spare 'test -f ~/src/acme/desk.md'

for m in laptop desktop spare; do
  check "no daemon exited on $m" $m '! test -s ~/.e2e/daemon-exits'
done
