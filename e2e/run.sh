#!/bin/bash
# roam end-to-end tests. See e2e/README.md.
#
#   e2e/run.sh                 build the image, run every scenario
#   e2e/run.sh 02 context      run the scenarios whose file name matches
#   e2e/run.sh --list          list the scenarios
#
# Options:
#   --no-build   use the image as it is
#   --keep       leave the machines of the last scenario running (debugging)
#   --strict     known failures count as failures
#
# Exit status: 0 when every check passed or failed as a listed known
# failure; 1 otherwise. Logs: e2e/logs/<run>/<scenario>/ (kept on failure).
set -u
E2E_DIR=$(cd "$(dirname "$0")" && pwd)
REPO=$(cd "$E2E_DIR/.." && pwd)
. "$E2E_DIR/lib/harness.sh"
. "$E2E_DIR/lib/machines.sh"
. "$E2E_DIR/lib/fixtures.sh"

build=1 keep=0 strict=0 list=0
filters=()
for arg in "$@"; do
  case "$arg" in
    --no-build) build=0 ;;
    --keep) keep=1 ;;
    --strict) strict=1 ;;
    --list) list=1 ;;
    -h|--help) sed -n '2,15p' "$0"; exit 0 ;;
    -*) echo "unknown option $arg" >&2; exit 2 ;;
    *) filters+=("$arg") ;;
  esac
done

scenarios=()
for file in "$E2E_DIR"/scenarios/[0-9]*.sh; do
  name=$(basename "$file" .sh)
  if [ ${#filters[@]} -eq 0 ]; then
    scenarios+=("$name")
  else
    for f in "${filters[@]}"; do
      case "$name" in *"$f"*) scenarios+=("$name"); break ;; esac
    done
  fi
done
if [ $list -eq 1 ]; then printf '%s\n' "${scenarios[@]}"; exit 0; fi
if [ ${#scenarios[@]} -eq 0 ]; then echo "no scenario matches: ${filters[*]}" >&2; exit 2; fi

RUN_DIR="$E2E_DIR/logs/$(date +%Y%m%d-%H%M%S)"
mkdir -p "$RUN_DIR"
SCENARIO_DIR=$RUN_DIR
started=$(date +%s)

if [ $build -eq 1 ]; then
  echo "building roam-e2e-machine (log: $RUN_DIR/build.log)"
  if ! docker build -f "$E2E_DIR/Dockerfile" -t roam-e2e-machine:latest "$REPO" >"$RUN_DIR/build.log" 2>&1; then
    tail -n 30 "$RUN_DIR/build.log"
    echo "image build failed" >&2
    exit 1
  fi
fi

interrupted=0
trap 'interrupted=1' INT TERM
trap '[ $keep -eq 1 ] || teardown' EXIT

summary=()
total_fail=0
for SCENARIO in "${scenarios[@]}"; do
  [ $interrupted -eq 1 ] && break
  SCENARIO_DIR="$RUN_DIR/$SCENARIO"
  mkdir -p "$SCENARIO_DIR"
  : >"$SCENARIO_DIR/results"
  echo "▶ $SCENARIO"
  teardown
  s_start=$(date +%s)
  (
    set -u
    # shellcheck disable=SC1090
    . "$E2E_DIR/scenarios/$SCENARIO.sh"
  )
  code=$?
  s_time=$(( $(date +%s) - s_start ))
  if [ $code -ne 0 ] && ! grep -qE '^(FAIL|XFAIL) ' "$SCENARIO_DIR/results"; then
    record FAIL "scenario aborted (exit $code)"
  fi
  # An abort after an expected failure is expected too.
  fails=$(grep -c '^FAIL ' "$SCENARIO_DIR/results")
  xfails=$(grep -c '^XFAIL ' "$SCENARIO_DIR/results")
  xpasses=$(grep -c '^XPASS ' "$SCENARIO_DIR/results")
  passes=$(grep -c '^PASS ' "$SCENARIO_DIR/results")
  bad=$fails
  [ $strict -eq 1 ] && bad=$((fails + xfails + xpasses))
  if [ "$fails" -gt 0 ] || [ "$xfails" -gt 0 ] || [ "$xpasses" -gt 0 ]; then
    echo "  collecting logs → ${SCENARIO_DIR#$REPO/}"
    for m in laptop desktop spare; do collect "$m"; done
  fi
  if [ "$bad" -gt 0 ]; then
    verdict=FAIL
    total_fail=$((total_fail + 1))
  elif [ "$xfails" -gt 0 ]; then
    verdict="pass with known failures"
  else
    verdict=pass
  fi
  line=$(printf '%-28s %-26s %3s ok %2s FAIL %2s xfail %2s xpass  %4ss' \
    "$SCENARIO" "$verdict" "$passes" "$fails" "$xfails" "$xpasses" "$s_time")
  summary+=("$line")
  echo "  $verdict (${s_time}s)"
  if [ $keep -eq 0 ]; then
    teardown
    [ "$fails" -eq 0 ] && [ "$xfails" -eq 0 ] && [ "$xpasses" -eq 0 ] && rm -rf "$SCENARIO_DIR"
  fi
done

echo
echo "summary ($(( $(date +%s) - started ))s, logs: ${RUN_DIR#$REPO/})"
printf '  %s\n' "${summary[@]}" | tee "$RUN_DIR/summary.txt"
[ $interrupted -eq 1 ] && { echo "interrupted"; exit 130; }
[ $total_fail -eq 0 ]
