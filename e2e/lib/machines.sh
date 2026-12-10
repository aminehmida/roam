# shellcheck shell=bash
# Machine lifecycle: start, pair in Syncthing, roam setup, the daemon,
# the network. Sourced by run.sh after harness.sh.

COMPOSE="docker compose -f $E2E_DIR/compose.yml"
NET=roam-e2e-net

teardown() {
  $COMPOSE --profile third down -v --remove-orphans -t 2 >/dev/null 2>&1 || true
  # Anything left by an interrupted run (renamed or detached containers).
  docker ps -aq --filter label=dev.roam.e2e=1 | xargs docker rm -f >/dev/null 2>&1 || true
  docker network rm "$NET" >/dev/null 2>&1 || true
}

# up <machine…>: start fresh containers and wait until Syncthing is ready.
up() {
  local m
  log "up $*"
  if ! $COMPOSE --profile third up -d --no-recreate "$@" >>"$SCENARIO_DIR/driver.log" 2>&1; then
    fail_abort "start machines: $*"
  fi
  for m in "$@"; do
    wait_for 60 "$m" 'test -f ~/.e2e/ready && st-api get /rest/system/status >/dev/null' \
      || fail_abort "syncthing ready on $m" "$OUT"
  done
}

device_id() {
  on_ok "$1" 'st-api get /rest/system/status | jq -r .myID'
  printf '%s' "$OUT"
}

# pair <a> <b>: what `roam pair` will do in v0.2. Each side adds the other
# as a device named after the machine, reached by name on the network.
pair() {
  local a=$1 b=$2 ida idb
  ida=$(device_id "$a")
  idb=$(device_id "$b")
  on_ok "$a" "st-api post /rest/config/devices '{\"deviceID\":\"$idb\",\"name\":\"$b\",\"addresses\":[\"tcp://$b:22000\"]}'"
  on_ok "$b" "st-api post /rest/config/devices '{\"deviceID\":\"$ida\",\"name\":\"$a\",\"addresses\":[\"tcp://$a:22000\"]}'"
  wait_connected "$a" "$b" 60 || fail_abort "syncthing: $a connects to $b" "$OUT"
}

# connected <a> <b>: does a's Syncthing see b connected right now?
connected_script() { # <peer>
  echo "id=\$(st-api get /rest/config/devices | jq -r '.[] | select(.name==\"$1\") | .deviceID');
        st-api get /rest/system/connections | jq -e --arg id \"\$id\" '.connections[\$id].connected == true' >/dev/null"
}
wait_connected() { wait_for "${3:-60}" "$1" "$(connected_script "$2")"; }
wait_disconnected() { wait_for "${3:-60}" "$1" "! { $(connected_script "$2"); }"; }

# daemon_on <machine>: what launchd does after setup. Waits for the socket.
daemon_on() {
  on_ok "$1" 'touch ~/.e2e/daemon.enabled'
  wait_for 30 "$1" 'roam status >/dev/null 2>&1 || roam status 2>&1 | grep -qv "daemon not running"' \
    || fail_abort "roam daemon answers on $1" "$OUT"
}

daemon_off() {
  on "$1" 'rm -f ~/.e2e/daemon.enabled; pkill -TERM -x roam; true'
  wait_for 15 "$1" '! pgrep -x roam >/dev/null'
}

# net_cut <machine>: take the machine off the network (the "cable" is pulled).
net_cut() {
  log "network: disconnect $1"
  docker network disconnect "$NET" "roam-e2e-$1" >>"$SCENARIO_DIR/driver.log" 2>&1 \
    || fail_abort "disconnect $1"
}
net_restore() {
  log "network: connect $1"
  docker network connect --alias "$1" "$NET" "roam-e2e-$1" >>"$SCENARIO_DIR/driver.log" 2>&1 \
    || fail_abort "reconnect $1"
}

# Machine power: off with a clean stop, or killed outright.
power_off() { log "docker stop $1"; docker stop -t 5 "roam-e2e-$1" >/dev/null; }
power_kill() { log "docker kill $1"; docker kill "roam-e2e-$1" >/dev/null; }
power_on() {
  log "docker start $1"
  docker start "roam-e2e-$1" >/dev/null || fail_abort "start $1"
  wait_for 60 "$1" 'st-api get /rest/system/status >/dev/null' || fail_abort "syncthing back on $1" "$OUT"
}

# roam_setup <machine>: `roam setup --yes --name <machine>`; OUT/RC as run.
roam_setup() {
  on "$1" "roam setup --yes --name $1"
}

# roam_setup_through <machine>: roam setup, accepting the known Linux
# failure at the service step (BUG-1: setup.rs asks launchd for the service
# status on every OS) once everything before that step is done: the
# machine is named and in roam.toml. Scenario 1 reports that failure; the
# other scenarios need setup done, not the service.
roam_setup_through() {
  roam_setup "$1"
  local setup_out=$OUT setup_rc=$RC
  if [ "$setup_rc" -ne 0 ]; then
    if printf '%s' "$setup_out" | grep -q 'launchctl'; then
      on "$1" "grep -qx $1 ~/.roam/local/machine && grep -qxF '[machines.$1]' ~/.roam/roam.toml"
      [ "$RC" -eq 0 ] || fail_abort "roam setup on $1 got as far as the service step" "$setup_out"
    else
      fail_abort "roam setup on $1" "$setup_out"
    fi
  fi
  OUT=$setup_out RC=$setup_rc
}

# two_machines: laptop and desktop paired, set up, daemons running, the
# control folder shared. The common start of most scenarios (scenario 1
# checks each step; the others only need it done).
two_machines() {
  up laptop desktop
  pair laptop desktop
  roam_setup_through laptop
  daemon_on laptop
  wait_for 60 desktop 'st-api get /rest/cluster/pending/folders | jq -e "length > 0" >/dev/null' \
    || fail_abort "laptop offers the control folder to desktop" "$OUT"
  roam_setup_through desktop
  daemon_on desktop
  wait_for 60 laptop 'grep -qxF "[machines.desktop]" ~/.roam/roam.toml' \
    || fail_abort "desktop in laptop's roam.toml" "$OUT"
}

# Collect everything useful about a machine into $SCENARIO_DIR/<machine>/.
collect() {
  local m=$1 dir="$SCENARIO_DIR/$1"
  mkdir -p "$dir"
  docker inspect -f '{{.State.Status}}' "roam-e2e-$m" >/dev/null 2>&1 || return 0
  if [ "$(docker inspect -f '{{.State.Running}}' "roam-e2e-$m")" != true ]; then
    docker start "roam-e2e-$m" >/dev/null 2>&1 || true
  fi
  local saved_out=$OUT saved_rc=$RC
  on "$m" 'cat ~/.roam/local/daemon.log 2>/dev/null'; printf '%s\n' "$OUT" >"$dir/daemon.log"
  on "$m" 'cat ~/.e2e/syncthing.log 2>/dev/null'; printf '%s\n' "$OUT" >"$dir/syncthing.log"
  on "$m" 'cat ~/.e2e/daemon-exits ~/.e2e/syncthing-exits 2>/dev/null'; printf '%s\n' "$OUT" >"$dir/exits.txt"
  on "$m" 'cd ~/src/acme 2>/dev/null; roam status; echo "--- all:"; cd ~ && roam status'; printf '%s\n' "$OUT" >"$dir/roam-status.txt"
  on "$m" 'roam doctor'; printf '%s\n' "$OUT" >"$dir/roam-doctor.txt"
  on "$m" 'roam log -n 200'; printf '%s\n' "$OUT" >"$dir/roam-log.txt"
  on "$m" 'roam ls; roam conflicts --all'; printf '%s\n' "$OUT" >"$dir/roam-ls-conflicts.txt"
  on "$m" 'for f in ~/.roam/roam.toml ~/.roam/contexts/* ~/.roam/machines/*.json ~/.gitconfig ~/.roam/local/gitconfig; do echo "=== $f"; cat "$f"; done 2>&1'
  printf '%s\n' "$OUT" >"$dir/control.txt"
  on "$m" 'st-api get /rest/config | jq "{devices: [.devices[] | {deviceID: .deviceID, name: .name, addresses: .addresses, paused: .paused}], folders: [.folders[] | {id: .id, path: .path, paused: .paused, devices: [.devices[].deviceID]}]}";
           for id in $(st-api get /rest/config/folders | jq -r ".[].id"); do
             echo "=== $id"
             st-api get "/rest/db/status?folder=$id" | jq -c "{state,needFiles,localFiles,globalFiles,errors,pullErrors}"
             st-api get "/rest/folder/errors?folder=$id" | jq -c ".errors"
             st-api get "/rest/db/need?folder=$id" | jq -c "[.progress[]?.name, .queued[]?.name, .rest[]?.name]"
             st-api get "/rest/db/ignores?folder=$id" | jq -r ".ignore[]?"
           done
           st-api get /rest/system/connections | jq -c ".connections"'
  printf '%s\n' "$OUT" >"$dir/syncthing-state.txt"
  on "$m" 'find ~ -path ~/.local -prune -o -path "*/.git/objects" -prune -o -print 2>/dev/null | sort'
  printf '%s\n' "$OUT" >"$dir/files.txt"
  OUT=$saved_out RC=$saved_rc
}
