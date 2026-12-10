# shellcheck shell=bash
# Synthetic content for the scenarios. All of it is made up.

# make_acme <machine>: ~/src/acme, a workspace with loose files, a nested
# git repo (api) with two commits, a node_modules folder and a scratch
# folder (excluded later).
make_acme() {
  on_ok "$1" '
    set -e
    mkdir -p ~/src/acme/api ~/src/acme/node_modules/left-pad ~/src/acme/scratch ~/src/acme/docs
    cd ~/src/acme
    echo "# acme notes" > NOTES.md
    echo "design doc" > docs/design.md
    echo "module.exports = 1" > node_modules/left-pad/index.js
    echo "local experiments" > scratch/try.txt
    cd api
    git init -q -b main
    git -c user.name=Setup -c user.email=setup@example.invalid commit -q --allow-empty -m "initial"
    echo "fn main() {}" > main.rs
    git add main.rs
    git -c user.name=Setup -c user.email=setup@example.invalid commit -q -m "add main"
  '
}

# share_acme: acme is a context on laptop, excludes scratch, shared with
# desktop, and has arrived there.
share_acme() {
  make_acme laptop
  on_ok laptop 'cd ~/src/acme && roam init && roam exclude scratch && roam share desktop'
  wait_for 120 desktop 'test -f ~/src/acme/api/main.rs && test -f ~/src/acme/NOTES.md' \
    || fail_abort "acme arrives on desktop" "$OUT"
}

# in_sync_script <dir>: roam status there says in sync and nothing pending.
in_sync_script() {
  echo "cd $1 && s=\$(roam status 2>&1) && echo \"\$s\" | grep -q 'in sync' && ! echo \"\$s\" | grep -qE '⇣|⇡|waiting|⚠'"
}

# window_open <machine> <session> <dir>: an open Claude window on a session
# (see machine/bin/claude-window). Waits for its session-start hook.
window_open() {
  log "window_open $*"
  docker exec -d -u dev -w /home/dev "roam-e2e-$1" \
    bash -c "cd $3 && exec roam exec -- claude-window $2" \
    || fail_abort "start claude-window on $1"
  wait_for 30 "$1" "test -f ~/.e2e/windows/$2/out.1 && cat ~/.e2e/windows/$2/out.1" \
    || fail_abort "claude-window session-start on $1" "$OUT"
}

# window_hook <machine> <session> <event>: run one hook in the window; OUT
# is its output and HOOK_RC its exit code.
HOOK_RC=0
window_hook() {
  on_ok "$1" "ls ~/.e2e/windows/$2/ | grep -c '^code\\.'"
  local next=$((OUT + 1))
  on_ok "$1" "echo $3 > ~/.e2e/windows/$2/in"
  wait_for 30 "$1" "test -f ~/.e2e/windows/$2/out.$next" || fail_abort "hook $3 in window on $1" "$OUT"
  on "$1" "cat ~/.e2e/windows/$2/code.$next"; HOOK_RC=$OUT
  on "$1" "cat ~/.e2e/windows/$2/out.$next"
}
