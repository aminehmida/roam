# shellcheck shell=bash
# The harness: run commands on machines, wait on conditions, assert.
# Sourced by run.sh. Works with macOS's bash 3.2 (no associative arrays).
#
# Results go to $SCENARIO_DIR/results, one line each:
#   PASS name | FAIL name | XFAIL name | XPASS name
# Every command run on a machine, with its output and exit code, goes to
# $SCENARIO_DIR/driver.log.

E2E_DIR=${E2E_DIR:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)}
KNOWN_FAILURES_FILE="$E2E_DIR/known-failures.txt"

log() { printf '%s %s\n' "$(date +%H:%M:%S)" "$*" >>"$SCENARIO_DIR/driver.log"; }
say() { printf '  %s\n' "$*"; log "== $*"; }

# on <machine> <script>: run a bash script as `dev` in ~ on a machine.
# Sets OUT (stdout+stderr) and RC. Never fails by itself.
OUT=""
RC=0
on() {
  local machine=$1; shift
  local script=$*
  local tmp="$SCENARIO_DIR/.out"
  docker exec -u dev -w /home/dev -e SHELL=/bin/bash -e TERM=dumb \
    "roam-e2e-$machine" bash -c "$script" >"$tmp" 2>&1 </dev/null
  RC=$?
  OUT=$(cat "$tmp")
  {
    printf -- '--- [%s] $ %s\n' "$machine" "$script"
    [ -n "$OUT" ] && printf '%s\n' "$OUT"
    printf -- '--- exit %s\n' "$RC"
  } >>"$SCENARIO_DIR/driver.log"
  return 0
}

# on_ok <machine> <script>: like `on`, and a non-zero exit aborts the
# scenario (a harness step that must work).
on_ok() {
  on "$@"
  if [ "$RC" -ne 0 ]; then
    fail_abort "step failed on $1 (exit $RC): $2" "$OUT"
  fi
}

# Known failures: "<scenario>/<check> | why" lines in known-failures.txt.
known_failure() {
  local id="$SCENARIO/$1"
  [ -f "$KNOWN_FAILURES_FILE" ] || return 1
  grep -v '^[[:space:]]*#' "$KNOWN_FAILURES_FILE" | cut -d'|' -f1 \
    | sed 's/[[:space:]]*$//' | grep -qxF "$id"
}

record() { echo "$1 $2" >>"$SCENARIO_DIR/results"; }

# pass <name>: a passing check; XPASS when it is listed as a known failure.
pass() { pass_or_xpass "$1"; }
_pass() { record PASS "$1"; printf '    \033[32mok\033[0m    %s\n' "$1"; log "PASS $1"; }

# fail <name> [detail]: record a failure (or an expected one) and go on.
fail() {
  local name=$1 detail=${2:-}
  if known_failure "$name"; then
    record XFAIL "$name"
    printf '    \033[33mxfail\033[0m %s\n' "$name"
  else
    record FAIL "$name"
    printf '    \033[31mFAIL\033[0m  %s\n' "$name"
  fi
  log "FAIL $name"
  if [ -n "$detail" ]; then
    printf '%s\n' "$detail" | sed 's/^/          | /' | head -n 25
    printf '%s\n' "$detail" | sed 's/^/  | /' >>"$SCENARIO_DIR/driver.log"
  fi
}

pass_or_xpass() {
  if known_failure "$1"; then
    record XPASS "$1"
    printf '    \033[35mXPASS\033[0m %s (listed as a known failure: remove it)\n' "$1"
    log "XPASS $1"
  else
    _pass "$1"
  fi
}

# fail_abort <name> [detail]: record and stop this scenario.
fail_abort() {
  fail "$@"
  exit 3
}

# check <name> <machine> <script>: the script's exit status is the verdict.
check() {
  local name=$1 machine=$2 script=$3
  on "$machine" "$script"
  if [ "$RC" -eq 0 ]; then pass_or_xpass "$name"; return 0; fi
  fail "$name" "$OUT"
  return 1
}

# require: like check, but a failure stops the scenario.
require() {
  check "$@" || exit 3
}

# check_out <name> <grep -E pattern> : on the last OUT.
check_out() {
  if printf '%s\n' "$OUT" | grep -qE -- "$2"; then pass_or_xpass "$1"; return 0; fi
  fail "$1" "expected /$2/ in:
$OUT"
  return 1
}

check_not_out() {
  if printf '%s\n' "$OUT" | grep -qE -- "$2"; then
    fail "$1" "did not expect /$2/ in:
$OUT"
    return 1
  fi
  pass_or_xpass "$1"
}

# wait_for <timeout-s> <machine> <script>: poll until the script exits 0.
# Returns 1 on timeout, with OUT holding the last attempt's output.
wait_for() {
  local timeout=$1 machine=$2 script=$3
  local start now
  start=$(date +%s)
  # The poll runs inside the container so it costs one docker exec.
  on "$machine" "
    end=\$((\$(date +%s) + $timeout))
    while true; do
      out=\$( { $script ; } 2>&1 ) && { printf '%s\n' \"\$out\"; exit 0; }
      [ \$(date +%s) -ge \$end ] && { printf '%s\n' \"\$out\"; exit 1; }
      sleep 0.5
    done"
  now=$(date +%s)
  log "waited $((now - start))s (limit ${timeout}s) on $machine: rc=$RC"
  [ "$RC" -eq 0 ]
}

# check_wait <name> <timeout> <machine> <script>
check_wait() {
  local name=$1
  if wait_for "$2" "$3" "$4"; then pass_or_xpass "$name"; return 0; fi
  fail "$name" "timed out after ${2}s; last output:
$OUT"
  return 1
}

require_wait() {
  check_wait "$@" || exit 3
}
