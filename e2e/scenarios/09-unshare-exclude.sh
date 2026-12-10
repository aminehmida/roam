# Scenario 9: `roam exclude` and `roam unshare` stop syncing and delete
# nothing on either side (DESIGN.md §10, §19).
#
# "Does not arrive" is checked against a barrier: a file written at the same
# moment to another context (beacon) that stays shared. Once the barrier
# has arrived, the change would have arrived too if it still synced.

two_machines
share_acme
require_wait "in sync" 60 laptop "$(in_sync_script '~/src/acme')"
# The barrier: a second context, beacon, shared with desktop the whole time.
on_ok laptop 'mkdir -p ~/src/beacon && cd ~/src/beacon && roam init >/dev/null && roam share desktop >/dev/null'
require_wait "beacon arrives on desktop" 60 desktop 'test -f ~/src/beacon/.roam/roam.toml'
n_barrier=0
barrier() { # a file written to beacon on laptop now reaches desktop
  n_barrier=$((n_barrier + 1))
  on_ok laptop "echo $n_barrier > ~/src/beacon/barrier"
  wait_for 60 desktop "grep -qx $n_barrier ~/src/beacon/barrier" || fail_abort "barrier $n_barrier reaches desktop" "$OUT"
}

say "exclude a folder that already synced"
on laptop 'cd ~/src/acme && roam exclude docs'
check_out "exclude docs" 'docs stays on each machine'
check_wait "desktop's ignore file gets /docs" 60 desktop 'grep -qx "/docs" ~/src/acme/.stignore'
on_ok laptop 'echo "laptop only" > ~/src/acme/docs/new-on-laptop.md && echo edited >> ~/src/acme/docs/design.md && echo "still syncs" > ~/src/acme/root-file.md'
check_wait "a file outside docs still syncs" 60 desktop 'grep -qx "still syncs" ~/src/acme/root-file.md'
barrier
check "a new file in docs does not arrive" desktop '! test -e ~/src/acme/docs/new-on-laptop.md'
check "an edit in docs does not arrive" desktop '! grep -q edited ~/src/acme/docs/design.md'
check "desktop keeps its existing docs" desktop 'test -f ~/src/acme/docs/design.md'
check "laptop keeps its docs" laptop 'test -f ~/src/acme/docs/new-on-laptop.md && grep -q edited ~/src/acme/docs/design.md'
check_wait "laptop in sync (excluded files are not pending)" 60 laptop "$(in_sync_script '~/src/acme')"

say "unshare desktop"
on laptop 'cd ~/src/acme && roam unshare desktop'
check_out "unshare: desktop keeps its copy" 'no longer syncs with desktop; desktop keeps its copy'
check_wait "laptop's Syncthing stops sharing acme with desktop" 60 laptop \
  'dev=$(st-api get /rest/config/devices | jq -r ".[] | select(.name==\"desktop\") | .deviceID");
   ! st-api get /rest/config/folders | jq -e --arg d "$dev" ".[] | select(.path==\"$HOME/src/acme\") | .devices[] | select(.deviceID==\$d)" >/dev/null'
check_wait "desktop's Syncthing stops syncing acme" 60 desktop \
  '! st-api get /rest/config/folders | jq -e ".[] | select(.path==\"$HOME/src/acme\") | select(.paused == false)" >/dev/null'
on_ok laptop 'echo "after unshare" > ~/src/acme/after-unshare.md && echo changed >> ~/src/acme/NOTES.md'
on_ok desktop 'echo "desktop after unshare" > ~/src/acme/desk-after.md'
barrier
check "a new file on laptop does not reach desktop" desktop '! test -e ~/src/acme/after-unshare.md'
check "an edit on laptop does not reach desktop" desktop '! grep -q changed ~/src/acme/NOTES.md'
check "a new file on desktop does not reach laptop" laptop '! test -e ~/src/acme/desk-after.md'
check "desktop keeps every file it had" desktop \
  'cd ~/src/acme && test -f NOTES.md && test -f api/main.rs && test -f root-file.md && git -C api log --oneline | grep -q "add main" && test -f .roam/roam.toml'
check "laptop keeps every file" laptop \
  'cd ~/src/acme && test -f NOTES.md && test -f api/main.rs && test -f scratch/try.txt && test -f node_modules/left-pad/index.js && test -f docs/new-on-laptop.md'
check "desktop's api repo is intact" desktop 'git -C ~/src/acme/api fsck --no-progress --no-dangling && test -z "$(git -C ~/src/acme/api status --porcelain)"'
on laptop 'cd ~/src/acme && roam status'
check_out "laptop: status says this machine only" 'this machine only|not shared'
check_wait "desktop: roam ls no longer lists acme on desktop" 60 desktop \
  '! roam ls | grep -E "^acme .*desktop"'

check "no daemon exited on laptop" laptop '! test -s ~/.e2e/daemon-exits'
check "no daemon exited on desktop" desktop '! test -s ~/.e2e/daemon-exits'
