# roam end-to-end tests

roam against a real Syncthing on several "machines": Linux containers on one
Docker network, each with the same user (`dev`), home (`/home/dev`) and
layout, because v0.1 needs identical absolute paths on every machine.

Each machine runs:

- Syncthing **v2.1.7**, the official release binary, pinned by SHA-256
  (`Dockerfile`). Global discovery, relays, NAT and usage reporting are off;
  local (LAN broadcast) discovery is on, as on a home network;
- `roam`, built from this workspace in a builder stage with cargo's
  registry and target dir in BuildKit cache mounts (incremental rebuilds);
- git, jq and stand-ins for `claude` and `codex` (`machine/bin/`) that write
  transcripts in the real on-disk shape with synthetic content and log how
  they were launched. No real agent, account or token is involved;
- `machine-init` under tini: keeps Syncthing running and runs `roam daemon`
  in the foreground once `~/.e2e/daemon.enabled` exists (what launchd does
  on macOS). Every daemon exit is recorded in `~/.e2e/daemon-exits`.

On Linux there is no service and no sleep event, so the harness starts the
daemon itself and triggers handoffs with `roam handoff`. The harness pairs
Syncthing devices itself (`roam pair` is v0.2).

## Run

Needs Docker with BuildKit and `docker compose` (bash 3.2 is enough).

```sh
e2e/run.sh                     # build the image, run every scenario
e2e/run.sh 06                  # one scenario (any part of its file name)
e2e/run.sh conflicts stale     # several
e2e/run.sh --no-build 02       # skip the image build
e2e/run.sh --list              # list scenarios
e2e/run.sh --strict            # known failures fail the run too
e2e/run.sh --keep 05           # leave the machines up afterwards (debugging)
```

The exit status is 0 when every check passed or failed as a listed known
failure, 1 otherwise. Every scenario starts from fresh containers and tears
them down afterwards (also on Ctrl-C), so runs are independent and safe to
repeat. Containers, the network and anything left by an interrupted run are
removed; the image `roam-e2e-machine` and the BuildKit cache are kept.

Logs go to `e2e/logs/<run>/<scenario>/` and are kept when a scenario has a
failure, known or not:

- `driver.log`: every command run on a machine, its output and exit code,
  and how long each wait took;
- `<machine>/`: `daemon.log`, `syncthing.log`, daemon and Syncthing exits,
  `roam status`, `roam doctor`, `roam log`, `roam ls` and `roam conflicts`,
  the control files, Syncthing's folders, ignores and connections, and the
  file tree.

## A shell in a machine

```sh
e2e/run.sh --keep 02                       # run, then leave the machines up
docker exec -it -u dev roam-e2e-laptop bash
docker exec -it -u dev roam-e2e-desktop bash
st-api get /rest/system/connections        # Syncthing REST, key from config.xml
docker compose -f e2e/compose.yml --profile third down -v   # when done
```

Or start machines by hand: `docker compose -f e2e/compose.yml up -d`, then
pair and set up as `two_machines` does in `lib/machines.sh`.

## Scenarios

| | Scenario | What it proves |
|---|---|---|
| 01 | setup-pairing | `roam setup --yes` on each machine, control folder shared, both machines in roam.toml and in each other's doctor table |
| 02 | context-sync | `init` + `exclude` + `share`: files and nested repo arrive, `status` in sync both ways, node_modules and the excluded path stay, `.roam/roam.toml` travels |
| 03 | profiles | `use glab/gh/git/claude`: portable files arrive, secrets don't; `which`/`env`/`exec` on the other machine without `init`; git identity inside the context only |
| 04 | agent-sessions | a Claude and a Codex session from laptop listed by `roam resume` on desktop with folder and machine; resume launches the stand-in with the profile env and cwd |
| 05 | handoff-freshness | `handoff`, clean stop, network cut then kill with pending files, the warnings on both sides, drain on reconnect |
| 06 | conflicts | with the network cut: a plain file (newest wins, `take --mine`), a Claude transcript (union, identical bytes), a git branch (loser under `refs/roam/conflicts/`); conflict copies stay on the machine that made them; git bookkeeping copies are dropped; `status` never says in sync while a repo is missing objects; the daemons agree |
| 07 | stale-session | session-start registers an open window; continued on desktop; laptop's next prompt is blocked with "continued on desktop" |
| 08 | git-bookkeeping | 60 s of `git status` + `git fetch` (from a shared remote that moves) on both machines: no conflict files, clean status and fsck; Syncthing temp files left alone while young and removed once 10 minutes old (mtime backdated, not waited for) |
| 09 | unshare-exclude | `exclude` and `unshare` stop syncing and delete nothing on either side |
| 10 | third-machine | a third machine paired later receives the control folder, contexts, profiles and sessions; the others learn it from roam.toml |

Checks are named; a failing check is listed with its output. A check that
fails because of a roam bug is listed in `known-failures.txt` with the bug
it shows; it is reported as `xfail` and does not fail the run. A listed check
that passes is reported as `XPASS`: remove its line.

## Layout

```
e2e/
  Dockerfile, Dockerfile.dockerignore   the machine image (context: repo root)
  compose.yml                           laptop, desktop, spare (profile "third")
  run.sh                                the driver
  lib/harness.sh                        on/check/wait_for/known failures
  lib/machines.sh                       up, pair, setup, daemon, network, power, logs
  lib/fixtures.sh                       the synthetic workspace, helpers
  machine/bin/                          machine-init, st-api, claude, codex, claude-window
  scenarios/NN-*.sh                     one file per scenario
  known-failures.txt                    checks that fail because of roam bugs
```

## Timing

Most scenarios take 25 to 120 s. Scenario 05 takes several minutes:
`docker network disconnect` drops packets silently, like a laptop losing
Wi-Fi, and Syncthing notices a dead peer only at its read timeout (2.5 to 8
minutes). The harness waits on conditions with timeouts; it never sleeps a
fixed time to let something happen.

## Not covered here

macOS-only paths: the launchd service, IOKit sleep and wake (flush before
sleep, reconnect on wake), low-battery warnings, Notification Center,
Keychain checks and the SSH keychain unlock. On Linux roam's platform layer
has no implementation of these (v0.2).
