# Scenario 4: agent sessions. A Claude session written on laptop under
# acme's profile shows up in `roam resume` on desktop, in the right folder,
# attributed to laptop; the resume launches the agent with acme's profile
# env in that folder. Codex too.

two_machines
share_acme
on_ok laptop 'cd ~/src/acme && roam use claude && roam use gh && roam use codex'
wait_for 60 desktop 'grep -q "tools.codex" ~/src/acme/.roam/roam.toml' || fail_abort "codex declaration arrives" "$OUT"

say "a Claude session and a Codex session on laptop"
on_ok laptop 'cd ~/src/acme/api && roam run claude -p "fix rate limiter"'
claude_id=$(printf '%s' "$OUT" | sed -n 's/^session //p')
on laptop 'tail -n1 ~/.e2e/agent-calls.jsonl'
check_out "laptop: roam run claude uses acme's profile" '"CLAUDE_CONFIG_DIR":"/home/dev/src/acme/.roam/claude"'
check "laptop: transcript is under the profile, keyed by the folder slug" laptop \
  "test -s ~/src/acme/.roam/claude/projects/-home-dev-src-acme-api/$claude_id.jsonl"
# Sessions are ordered by last activity in whole seconds: keep the codex
# session strictly newer, or the two tie and the order falls to the id.
sleep 2
on_ok laptop 'mkdir -p ~/src/acme/infra && cd ~/src/acme/infra && roam run codex "plan review"'
codex_id=$(printf '%s' "$OUT" | sed -n 's/^session //p')

say "both arrive on desktop"
check_wait "claude transcript arrives" 60 desktop \
  "test -s ~/src/acme/.roam/claude/projects/-home-dev-src-acme-api/$claude_id.jsonl"
check_wait "codex rollout arrives" 60 desktop \
  "find ~/src/acme/.roam/codex/sessions -name 'rollout-*-$codex_id.jsonl' | grep -q ."
check_wait "laptop in sync" 60 laptop "$(in_sync_script '~/src/acme')"

say "roam resume on desktop"
on desktop 'cd ~ && roam resume -n 10 </dev/null'
list=$OUT
check_out "resume lists the claude session in acme/api from laptop" '^[0-9]+ +claude +acme/api +fix rate limiter +laptop '
check_out "resume lists the codex session in acme/infra from laptop" 'codex +acme/infra +plan review +laptop '
# No terminal: nobody can pick, so it lists and stops (it used to resume
# entry 1 by itself).
check_not_out "resume without a terminal launches nothing" '→ '
check_out "resume without a terminal says how to pick one" 'roam resume <n> or <id> resumes one'

say "resume by short id launches the stand-in with the profile env and folder"
on desktop "cd ~ && roam resume ${claude_id:0:8} </dev/null"
check_out "resume by short id: plan" "→ claude --resume $claude_id"
on desktop 'tail -n1 ~/.e2e/agent-calls.jsonl'
check_out "resumed: argv is --resume <id>" "\"argv\":\"--resume $claude_id\""
check_out "resumed: cwd is acme/api" '"cwd":"/home/dev/src/acme/api"'
check_out "resumed: CLAUDE_CONFIG_DIR is acme's profile" '"CLAUDE_CONFIG_DIR":"/home/dev/src/acme/.roam/claude"'
check_out "resumed: GH_CONFIG_DIR is acme's profile" '"GH_CONFIG_DIR":"/home/dev/src/acme/.roam/gh"'
check_out "resumed: GIT_OPTIONAL_LOCKS=0" '"GIT_OPTIONAL_LOCKS":"0"'
check "resumed: the stand-in continued the same transcript (4 lines)" desktop \
  "test \$(wc -l < ~/src/acme/.roam/claude/projects/-home-dev-src-acme-api/$claude_id.jsonl) -eq 4"

on desktop "cd ~ && roam resume $codex_id </dev/null"
check_out "codex resume plan" "→ codex resume $codex_id"
on desktop 'tail -n1 ~/.e2e/agent-calls.jsonl'
check_out "codex resumed in acme/infra with CODEX_HOME" '"cwd":"/home/dev/src/acme/infra".*"CODEX_HOME":"/home/dev/src/acme/.roam/codex"'

say "after continuing on desktop, laptop sees desktop as the last machine"
check_wait "the continued transcript reaches laptop" 60 laptop \
  "test \$(wc -l < ~/src/acme/.roam/claude/projects/-home-dev-src-acme-api/$claude_id.jsonl) -eq 4"
on laptop 'cd ~ && roam resume -n 10 </dev/null'
check_out "laptop: resume attributes the session to desktop" 'claude +acme/api +fix rate limiter +desktop '

check "no daemon exited on laptop" laptop '! test -s ~/.e2e/daemon-exits'
check "no daemon exited on desktop" desktop '! test -s ~/.e2e/daemon-exits'
