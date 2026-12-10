# Scenario 7: stale-session guard (DESIGN.md §13). A Claude window stays
# open on laptop; the session is continued on desktop; the next prompt in
# laptop's window is blocked with "continued on desktop".

two_machines
share_acme
on_ok laptop 'cd ~/src/acme && roam use claude'
on_ok laptop 'cd ~/src/acme/api && roam run claude -p "fix rate limiter"'
sid=$(printf '%s' "$OUT" | sed -n 's/^session //p')
short=${sid:0:4}
T="~/src/acme/.roam/claude/projects/-home-dev-src-acme-api/$sid.jsonl"
require_wait "transcript on desktop" 60 desktop "test \$(wc -l < $T) -eq 2"
require_wait "in sync" 60 laptop "$(in_sync_script '~/src/acme')"

say "a Claude window open on laptop: session-start registers the session"
window_open laptop "$sid" '~/src/acme/api'
on laptop "cat ~/.e2e/windows/$sid/code.1"
if [ "$OUT" = 0 ]; then pass "session-start hook exits 0"; else fail "session-start hook exits 0" "code $OUT"; fi

say "the window's own work does not trip the guard"
on_ok laptop "cd ~/src/acme/api && roam run claude --resume $sid -p 'more on laptop' >/dev/null"
window_hook laptop "$sid" user-prompt-submit
if [ "$HOOK_RC" = 0 ] && ! printf '%s' "$OUT" | grep -q '"block"'; then
  pass "laptop's own writes: the prompt goes through"
else
  fail "laptop's own writes: the prompt goes through" "exit $HOOK_RC: $OUT"
fi

say "the session continues on desktop"
on_ok desktop "cd ~/src/acme/api && roam run claude --resume $sid -p 'continued on desktop' >/dev/null"
require_wait "desktop's turn reaches laptop" 60 laptop "grep -q 'continued on desktop' $T"

say "the next prompt in laptop's window is blocked"
window_hook laptop "$sid" user-prompt-submit
hook_out=$OUT
check_out "user-prompt-submit blocks" '"decision": *"block"|^✋'
check_out "the message says where and when: continued on desktop at HH:MM" 'continued on desktop at [0-9]{2}:[0-9]{2}'
check_out "the message says how to resume" "roam resume $short"
printf '%s\n' "$hook_out" >"$SCENARIO_DIR/blocked-hook-output.txt"

say "on desktop, the same session is not blocked"
window_open desktop "$sid" '~/src/acme/api'
window_hook desktop "$sid" user-prompt-submit
if [ "$HOOK_RC" = 0 ] && ! printf '%s' "$OUT" | grep -q '"block"'; then
  pass "desktop: the prompt goes through"
else
  fail "desktop: the prompt goes through" "exit $HOOK_RC: $OUT"
fi

on laptop "echo exit > ~/.e2e/windows/$sid/in"
on desktop "echo exit > ~/.e2e/windows/$sid/in"
check "no daemon exited on laptop" laptop '! test -s ~/.e2e/daemon-exits'
check "no daemon exited on desktop" desktop '! test -s ~/.e2e/daemon-exits'
