# Scenario 2: context sync. `roam init` + `roam exclude` + `roam share` on
# laptop; the workspace and its nested repo arrive on desktop; status says
# in sync on both; ignore rules hold.

two_machines
make_acme laptop

say "make acme a context on laptop and share it with desktop"
on laptop 'cd ~/src/acme && roam init'
check_out "init: acme is a workspace context" 'acme is now a context \(workspace\)'
on laptop 'cd ~/src/acme && roam exclude scratch'
check_out "exclude scratch" 'scratch stays on each machine'
on laptop 'cd ~/src/acme && roam share desktop'
check_out "share: the daemon applies it at once" 'share /home/dev/src/acme'

say "acme arrives on desktop"
require_wait "files arrive on desktop" 120 desktop \
  'test -f ~/src/acme/NOTES.md && test -f ~/src/acme/docs/design.md && test -f ~/src/acme/api/main.rs'
check_wait "nested repo arrives with its history" 60 desktop \
  'git -C ~/src/acme/api log --oneline | grep -q "add main"'
check_wait "nested repo is clean on desktop" 60 desktop \
  'test -z "$(git -C ~/src/acme/api status --porcelain)"'
check_wait ".roam/roam.toml arrives (context file syncs)" 60 desktop \
  'grep -q "\"desktop\"" ~/src/acme/.roam/roam.toml'

say "in sync on both"
check_wait "laptop: roam status says in sync" 90 laptop "$(in_sync_script '~/src/acme')"
check_wait "desktop: roam status says in sync" 90 desktop "$(in_sync_script '~/src/acme')"

say "ignore rules"
check "node_modules does not arrive" desktop '! test -e ~/src/acme/node_modules'
check "the excluded scratch does not arrive" desktop '! test -e ~/src/acme/scratch'
check "desktop's ignore file excludes /scratch and node_modules" desktop \
  'grep -qx "/scratch" ~/src/acme/.stignore && grep -q "node_modules" ~/src/acme/.stignore'

say "the other direction, and scratch stays local"
on_ok desktop 'echo "from desktop" > ~/src/acme/docs/desk.md && mkdir -p ~/src/acme/scratch && echo mine > ~/src/acme/scratch/desk-only.txt'
check_wait "a file made on desktop arrives on laptop" 60 laptop \
  'grep -q "from desktop" ~/src/acme/docs/desk.md'
check_wait "laptop back in sync after receiving" 60 laptop "$(in_sync_script '~/src/acme')"
check "desktop's scratch stays on desktop" laptop '! test -e ~/src/acme/scratch/desk-only.txt'
check "laptop's scratch is untouched" laptop 'grep -q "local experiments" ~/src/acme/scratch/try.txt'

say "listings"
on desktop 'roam ls'
check_out "desktop: roam ls lists acme on laptop and desktop" 'acme.*laptop, desktop'
# Desktop hears that laptop has the file from laptop's next index update,
# a moment after laptop says so itself: until then it reads "sending 1".
check_wait "desktop: all-folders status has acme in sync" 30 desktop \
  'cd ~ && roam status | grep -qE "acme +✓ up to date +✓ in sync"'

check "no daemon exited on laptop" laptop '! test -s ~/.e2e/daemon-exits'
check "no daemon exited on desktop" desktop '! test -s ~/.e2e/daemon-exits'
