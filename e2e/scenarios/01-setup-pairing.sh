# Scenario 1: setup and pairing (DESIGN.md Appendix A, "Setup, once per
# machine"). The harness pairs the Syncthing devices, since `roam pair` is
# v0.2; roam setup does the rest.

say "pair laptop and desktop in Syncthing (the harness, standing in for roam pair)"
up laptop desktop
pair laptop desktop
pass "syncthing devices paired and connected"

say "roam setup on laptop"
roam_setup_through laptop
if [ "$RC" -eq 0 ]; then pass "setup --yes on laptop exits 0"; else fail "setup --yes on laptop exits 0" "$OUT"; fi
check_out "setup finds syncthing" 'Syncthing found'
check_out "setup names the machine laptop" 'this machine: laptop'
check_out "setup offers the paired peer desktop" 'peer "desktop" found'
check_out "setup says the background service is skipped on this system" 'service'
check "laptop: roam.toml lists laptop and desktop" laptop \
  'grep -qxF "[machines.laptop]" ~/.roam/roam.toml && grep -qxF "[machines.desktop]" ~/.roam/roam.toml'
check "laptop: machine name recorded" laptop 'grep -qx laptop ~/.roam/local/machine'

say "laptop's daemon (in the foreground, under the container init)"
daemon_on laptop
check_wait "laptop shares the control folder with desktop" 60 desktop \
  'st-api get /rest/cluster/pending/folders | jq -e "[.[] | .offeredBy | keys[]] | length > 0"'

say "roam setup on desktop"
roam_setup_through desktop
if [ "$RC" -eq 0 ]; then pass "setup --yes on desktop exits 0"; else fail "setup --yes on desktop exits 0" "$OUT"; fi
check_out "desktop joins laptop's control folder" 'joined laptop'
check_out "desktop names itself desktop" 'this machine: desktop'
daemon_on desktop

check_wait "control folder: same roam.toml on both machines" 60 laptop \
  'test -f ~/.roam/roam.toml && grep -qxF "[machines.desktop]" ~/.roam/roam.toml'
on desktop 'cat ~/.roam/roam.toml'; desktop_toml=$OUT
on laptop 'cat ~/.roam/roam.toml'; laptop_toml=$OUT
if [ "$desktop_toml" = "$laptop_toml" ]; then pass "roam.toml identical on both"; else
  fail "roam.toml identical on both" "laptop:
$laptop_toml
desktop:
$desktop_toml"; fi

check_wait "control folder fully in sync (syncthing completion 100 on laptop)" 60 laptop \
  'id=$(st-api get /rest/config/folders | jq -r ".[] | select(.path==\"$HOME/.roam\") | .id");
   dev=$(st-api get /rest/config/devices | jq -r ".[] | select(.name==\"desktop\") | .deviceID");
   test -n "$id" && st-api get "/rest/db/completion?folder=$id&device=$dev" | jq -e ".completion == 100"'

check_wait "machine state files of both machines on laptop" 60 laptop \
  'test -f ~/.roam/machines/laptop.json && test -f ~/.roam/machines/desktop.json'
check_wait "machine state files of both machines on desktop" 60 desktop \
  'test -f ~/.roam/machines/laptop.json && test -f ~/.roam/machines/desktop.json'

say "doctor tables"
for m in laptop desktop; do
  check_wait "$m: doctor table has a laptop and a desktop column" 60 $m \
    'roam doctor | head -n 3 | grep -E "laptop" | grep -qE "desktop"'
  on $m 'roam doctor'
  check_not_out "$m: doctor shows no ? (unknown) for the other machine's syncthing" 'syncthing.*\?$'
done

on laptop 'roam doctor'
check_not_out "laptop: doctor does not claim Syncthing doesn't start at login (unknowable on Linux)" "doesn't start at login"

say "status outside a context"
on laptop 'roam status'
check_not_out "laptop: status reports sync running" 'sync is not running'
on desktop 'roam status'
check_not_out "desktop: status reports sync running" 'sync is not running'

# The log file, not `roam log`, which folds quick reconnects for display.
on laptop 'jq -r "select(.kind == \"peer\") | .text" ~/.roam/local/events.jsonl | grep desktop | uniq -d'
if [ -z "$OUT" ]; then pass "laptop: one log line per connect/disconnect transition"; else
  on laptop 'jq -c "select(.kind == \"peer\")" ~/.roam/local/events.jsonl'
  fail "laptop: one log line per connect/disconnect transition" "$OUT"; fi

say "idle: the control folder goes quiet"
# A 60s observation window once setup has settled: nothing happens on
# either machine, so the state files should not keep changing.
check_wait "laptop settled: control folder idle and complete" 120 laptop \
  'id=$(st-api get /rest/config/folders | jq -r ".[] | select(.path==\"$HOME/.roam\") | .id");
   st-api get "/rest/db/status?folder=$id" | jq -e ".state == \"idle\" and .needFiles == 0"'
on laptop 'timeout 60 inotifywait -q -m -e close_write,moved_to --format "%T %f" --timefmt %T ~/.roam/machines 2>/dev/null | grep -v roam-tmp'
writes=$(printf '%s\n' "$OUT" | grep -c json)
printf '%s\n' "$OUT" >"$SCENARIO_DIR/idle-state-writes.txt"
say "laptop: $writes state-file writes in 60s idle"
if [ "$writes" -le 2 ]; then pass "idle: at most 2 state-file writes in 60s on laptop"; else
  fail "idle: at most 2 state-file writes in 60s on laptop" "$writes writes:
$OUT"; fi

check "no daemon exited on laptop" laptop '! test -s ~/.e2e/daemon-exits'
check "no daemon exited on desktop" desktop '! test -s ~/.e2e/daemon-exits'
