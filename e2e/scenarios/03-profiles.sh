# Scenario 3: profiles. `roam use glab|gh|git|claude` on laptop; on desktop
# the portable files arrive and the secrets do not; `which` and `env`
# resolve the same profiles there without `roam init`; the git identity
# applies inside the context (includeIf) and not outside.

two_machines
share_acme

say "declare profiles on laptop"
for tool in glab gh git claude; do
  on laptop "cd ~/src/acme && roam use $tool"
  if [ "$RC" -eq 0 ] && printf '%s' "$OUT" | grep -q "$tool in acme now uses its own profile: ~/src/acme/.roam/$tool"; then
    pass "use $tool → acme's profile (.roam/$tool)"
  else
    fail "use $tool → acme's profile (.roam/$tool)" "$OUT"
  fi
done
on_ok laptop '
  set -e
  cd ~/src/acme/.roam
  echo "co: mr checkout"                   > glab/aliases.yml   # portable
  echo "token: glpat-SYNTHETIC"            > glab/config.yml    # secret
  echo "git_protocol: ssh"                 > gh/config.yml      # portable
  echo "github.com: {oauth_token: gho_SYNTHETIC}" > gh/hosts.yml # secret
  echo "{\"claudeAiOauth\":\"SYNTHETIC\"}" > claude/.credentials.json  # secret
  mkdir -p claude/skills/demo && echo "# demo skill" > claude/skills/demo/SKILL.md
  echo "# acme instructions" > claude/CLAUDE.md
  git config -f git/config user.name  "Acme Dev"
  git config -f git/config user.email "dev@acme.example"'

say "portable files arrive on desktop, secrets do not"
check_wait "glab aliases.yml arrives" 60 desktop 'grep -q "mr checkout" ~/src/acme/.roam/glab/aliases.yml'
check_wait "gh config.yml arrives" 60 desktop 'grep -q git_protocol ~/src/acme/.roam/gh/config.yml'
check_wait "claude settings.json, CLAUDE.md and skills arrive" 60 desktop \
  'test -f ~/src/acme/.roam/claude/settings.json && test -f ~/src/acme/.roam/claude/CLAUDE.md && test -f ~/src/acme/.roam/claude/skills/demo/SKILL.md'
check_wait "git identity file arrives" 60 desktop 'grep -q "dev@acme.example" ~/src/acme/.roam/git/config'
check_wait "laptop in sync after the profile files" 60 laptop "$(in_sync_script '~/src/acme')"
check "glab config.yml (secret) does not arrive" desktop '! test -e ~/src/acme/.roam/glab/config.yml'
check "gh hosts.yml (secret) does not arrive" desktop '! test -e ~/src/acme/.roam/gh/hosts.yml'
check "claude .credentials.json (secret) does not arrive" desktop '! test -e ~/src/acme/.roam/claude/.credentials.json'
check "secrets stay on laptop" laptop \
  'test -f ~/src/acme/.roam/glab/config.yml && test -f ~/src/acme/.roam/gh/hosts.yml && test -f ~/src/acme/.roam/claude/.credentials.json'

say "desktop resolves the same profiles without roam init"
on desktop 'cd ~/src/acme/api && roam which glab'
check_out "desktop: which glab → acme" "glab → acme's profile \(~/src/acme/\.roam/glab\)"
on desktop 'cd ~/src/acme/api && roam which gh'
check_out "desktop: which gh → acme" "gh → acme's profile"
on desktop 'cd ~/src/acme/api && roam env'
check_out "desktop: env sets GLAB_CONFIG_DIR" 'GLAB_CONFIG_DIR=~/src/acme/.roam/glab'
check_out "desktop: env sets GH_CONFIG_DIR" 'GH_CONFIG_DIR=~/src/acme/.roam/gh'
check_out "desktop: env sets CLAUDE_CONFIG_DIR" 'CLAUDE_CONFIG_DIR=~/src/acme/.roam/claude'
on laptop 'cd ~/src/acme/api && roam env'; laptop_env=$OUT
on desktop 'cd ~/src/acme/api && roam env'
if [ "$OUT" = "$laptop_env" ]; then pass "env identical on both machines"; else
  fail "env identical on both machines" "laptop:
$laptop_env
desktop:
$OUT"; fi
on desktop 'cd ~ && roam which glab'
check_out "desktop: outside the context glab → default" 'glab → your usual config'
on desktop 'cd ~/src/acme && roam exec -- sh -c "echo GLAB=\$GLAB_CONFIG_DIR GIT_OPTIONAL_LOCKS=\$GIT_OPTIONAL_LOCKS"'
check_out "desktop: roam exec gets the profile env" 'GLAB=/home/dev/src/acme/.roam/glab'
check_out "desktop: roam exec sets GIT_OPTIONAL_LOCKS=0" 'GIT_OPTIONAL_LOCKS=0'

say "git identity on desktop: inside the context, not outside"
check_wait "desktop: ~/.gitconfig includes roam's managed config" 60 desktop \
  'grep -q "/home/dev/.roam/local/gitconfig" ~/.gitconfig'
check_wait "desktop: managed config has acme's includeIf" 60 desktop \
  'grep -q "includeIf \"gitdir:/home/dev/src/acme/\"" ~/.roam/local/gitconfig'
check "desktop: identity applies in acme/api" desktop \
  'test "$(git -C ~/src/acme/api config user.email)" = dev@acme.example'
check "desktop: a commit in acme/api is authored as Acme Dev" desktop \
  'cd ~/src/acme/api && echo x >> main.rs && git commit -qam "from desktop" && git log -1 --format=%an%%%ae | grep -qx "Acme Dev%dev@acme.example"'
check "desktop: identity does not apply outside" desktop \
  'mkdir -p ~/other && git -C ~/other init -q && test -z "$(git -C ~/other config user.email)"'

say "claude hooks in the profile"
check "desktop: claude settings.json carries roam's hooks" desktop \
  'jq -e ".hooks.UserPromptSubmit and .hooks.SessionStart and .statusLine" ~/src/acme/.roam/claude/settings.json'

check "no daemon exited on laptop" laptop '! test -s ~/.e2e/daemon-exits'
check "no daemon exited on desktop" desktop '! test -s ~/.e2e/daemon-exits'
