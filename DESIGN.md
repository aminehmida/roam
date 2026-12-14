# roam: design

> **Status:** v0.1, in use on two Macs · **Name:** `roam` is a working name · **License:** MIT OR Apache-2.0 · **Updated:** 2026-12-10
>
> This document describes roam as v0.1 implements it. Parts that are designed but not built yet are marked *(not in v0.1)* or *(v0.2)*. v0.1 is tested end to end on Linux containers with a real Syncthing, and by hand on two Macs.

## 1. Summary

roam lets a folder move between your machines with everything it needs:

- the files: code, notes, git repositories;
- the CLI logins and settings that belong to that folder: GitHub, GitLab, AWS, git identity, and so on;
- the tools it needs, through mise;
- the conversations of the coding agents used in it: Claude Code, Codex, and others.

You work on one machine at a time. Close the laptop, continue on the desktop, come back: roam makes the switch safe and tells you when a machine is behind.

[Syncthing](https://syncthing.net) moves the files. roam does the rest:

- it decides which folders live on which machines;
- it gives each tool the profile that belongs to the current folder;
- it resolves conflicts without losing data;
- it shows the state of every machine.

## 2. Why

Setups that do this by hand, with a sync tool, environment variables and scripts, fail quietly:

- **Silent outages.** A sync peer stops running after a reboot. Nothing says so for weeks while both machines drift apart.
- **Agent conversations are stuck on one machine.** Agent CLIs store transcripts locally, often keyed by the folder's absolute path. Resuming elsewhere means copying files by hand.
- **Per-folder accounts are wired by hand.** Work and personal accounts for gh, glab, aws, git and agents are set through environment variables in several places: shell config, mise or direnv, agent settings, `~/.gitconfig`. This is done per machine, and one missing line means commits or API calls under the wrong identity.
- **Tool drift.** Versions and global configs differ between machines.
- **Git bookkeeping conflicts.** Syncing repos both ways produces conflicts in `.git/index`, refs and `FETCH_HEAD`, written by background `git status` and `git fetch` on each machine.
- **Conflict files pile up** (`*.sync-conflict-*`) inside repos, unnoticed.

## 3. Goals and non-goals

**Goals**

- Resume any agent conversation on any of your machines.
- Per-folder profiles for CLI tools and agents. The tool's normal config is the fallback, and any command can override the choice.
- Choose, per folder, which machines it lives on.
- Keep tools consistent across machines.
- The latest change wins, and the older version is never silently lost.
- Always know whether this machine is up to date.
- Generic: any number of machines, and any tool or agent CLI through adapters.
- No cloud service and no account.

**Non-goals for now**

- Our own sync engine. Syncthing is the transport, behind an interface so another one can be added later.
- Requiring an always-on machine. An always-on Syncthing peer helps if you have one, but roam doesn't assume one.
- Working on the same folder from two machines at once. It isn't blocked; conflicts are resolved afterwards.
- Backups. Versioning is a safety net, not a backup.
- Windows.

## 4. Assumptions

- One machine is in active use at a time.
- Any machine can be asleep, off or offline at any moment. Data only moves while two machines are awake and connected.
- v1 requires a synced folder to have the same absolute path on every machine (same username, same layout), because several agent CLIs key sessions by absolute path. Mapping between different paths is future work.
- macOS and Linux.

## 5. Concepts

| Term | Meaning |
|---|---|
| **Machine** | A computer running roam and Syncthing, with a short name such as `laptop` or `desktop`. |
| **Context** | A folder that carries its own tool profiles: a **workspace** (a folder of repos plus loose files) or a **repo** (a single git repository). Contexts nest. `$HOME` is the root context, and its profiles are the defaults. |
| **Tool** | Anything with a config home: CLI tools (gh, glab, aws, git, …) and agent CLIs (claude, codex, …). An **adapter** describes it. |
| **Profile** | A tool's config home for a context, for example `~/src/acme/.roam/glab/`. |
| **Sync root** | The outermost synced context. It is one Syncthing folder, and nested contexts travel with it. |
| **Control folder** | `~/.roam/`, synced to every machine. It holds the machine list, the defaults, shared adapters, the context registry and the machine state files. `ROAM_HOME` moves it. |
| **Machine state file** | What a machine last knew: sync completeness per peer, pending changes, whether it handed off cleanly, logins and tool versions. It drives freshness warnings and `roam doctor`. |

### Profile resolution

When a command runs in directory `D`, each tool gets its profile from the first match:

1. an explicit override: `roam run --as glab=personal …` or `ROAM_AS`;
2. the nearest context at or above `D` that declares the tool, then its parent contexts;
3. the default: the tool's normal configuration, with nothing set.

A `[defaults]` entry without `home` or `profile` (`gh = {}`) sets nothing: it only exists to opt the default profile into sync.

## 6. Architecture

One Rust binary provides the `roam` CLI and `roam daemon`, a per-user background service.

```
  shell hook · CLI · shims · agent hooks · status line
                       │  local socket (user-only)
                  roam daemon
   ┌────────────┬──────┴──────┬────────────┬──────────────┐
 Transport   Reconciler     Adapters     Providers      Platform
 Syncthing   config →       tools and    mise, shell    service, sleep/wake,
 REST API    folders,       agent CLIs   environment    notifications,
             ignores                                    credential stores
```

- **Transport.** An interface with one implementation, Syncthing, used through its REST API. Two modes:
  - *attach* (v0.1): use an existing Syncthing install. roam reads the GUI address and API key from Syncthing's `config.xml` (macOS: `~/Library/Application Support/Syncthing`; then `~/.config/syncthing`, then `~/.local/state/syncthing`). `ROAM_SYNCTHING_CONFIG`, or `ROAM_SYNCTHING_URL` with `ROAM_SYNCTHING_API_KEY`, override the search. roam never installs or starts Syncthing. A GUI on HTTPS or on a Unix socket is refused with a message saying what to change;
  - *managed* (v0.2): roam runs the official `syncthing` binary as a child process and keeps it alive.

  roam uses folders and devices, ignore files, folder options, completion per peer, the event stream, per-file info (`modifiedBy`, version), targeted rescans and pausing or resuming a device. Syncthing can't be embedded as a library, so the REST API is the only integration point ([§21](#21-language-and-distribution)). Every config write is read-modify-write: settings roam doesn't own are kept, and nothing is written when nothing changes.
- **Reconciler.** Reads the control folder and the context registry, then makes this machine's Syncthing configuration match: it creates and removes folders, adds devices, writes ignore files and sets folder options. Each machine reconciles itself, so roam never needs SSH or remote API access and works with any number of machines. Rules it keeps:
  - Every machine creates a folder itself, with the same ID, from the registry. It doesn't accept Syncthing's folder offers (the control folder at `roam setup` is the one exception).
  - It only ever removes Syncthing folders whose ID starts with `roam-`, and removing a folder never touches files.
  - A path that a folder roam didn't create already syncs is skipped and reported, never taken over.
  - A new folder is added paused, gets its ignore file, then starts, so nothing is sent before the ignores apply.
  - A folder with no other machine to sync with isn't created in Syncthing.
  - It refuses to plan when this machine has no name or isn't in `[machines]`, so it never concludes that everything should be unshared.
- **Adapters.** Descriptions of tools ([§16](#16-extending-roam)): mostly TOML, with code only where needed.
- **Providers.** Put profiles into processes: the shell hook and mise; direnv later.
- **Platform.** Installs the service and handles sleep, wake, low battery, notifications and credential-store checks. v0.1 has macOS only. On other systems every query answers "unknown" and roam still runs ([§20](#20-platforms)).
- **Local API.** A Unix socket that only the user can reach (`~/.roam/local/daemon.sock`, mode 0600, one JSON request and reply per line, versioned), used by the CLI, hooks, the status line and a future menu-bar app. The daemon answers status and freshness from a cached snapshot of Syncthing's state, refreshed every 10 seconds and on events, so hooks get an answer in milliseconds. Hooks give up after about a second and never block on the daemon.

## 7. Configuration

### 7.1 Control folder: `~/.roam/roam.toml`

```toml
[machines]
laptop  = { syncthing = "MFZWI3D-…" }
desktop = { syncthing = "P56IOI7-…" }

[defaults]                 # profiles of the root context ($HOME)
claude = { sync = true }   # sync the portable parts of ~/.claude
gh     = {}                # default gh config, stays per machine

[sync]
versioning = "trashcan:14d"
```

roam writes the machine entries as `[machines.<name>]` tables holding the full device ID. `versioning` accepts `trashcan:<N>d`, `trashcan:<N>w`, `off` or `none`. Unknown keys are an error. Commands that edit a `roam.toml` rewrite the whole file, so comments in it are lost.

`~/.roam/` also holds:

- `adapters/`: your adapter files, on all your machines;
- `profiles/`: named profiles shared by several contexts. Their secrets never sync;
- `machines/<name>.json`: the machine state files. Each machine writes only its own, on a change (a peer connecting or leaving, a handoff, a folder added) and as a heartbeat every 10 minutes, and asks Syncthing to rescan it at once (the file watcher misses a write made while the folder restarts);
- `contexts/<folder id>/<machine>.toml`: the context registry, with each context's path and machines. A new machine learns from it which folders to create before any of their files arrive. Each machine writes only its own files, the newest entry wins, and removal is a marker, so the registry never conflicts;
- `conflicts/`: conflict copies and their index, which stay on the machine;
- `local/`: per-machine files, which stay on the machine: this machine's name (`machine`), the daemon socket and log, the event log behind `roam log` (`events.jsonl`), the generated git config and the session index cache.

### 7.2 Context: `<context>/.roam/roam.toml`

A workspace on two machines:

```toml
machines = ["laptop", "desktop"]
exclude  = ["scratch"]                 # nested repo stays on each machine

[tools]
claude = {}                            # own profile in .roam/claude
glab   = {}
aws    = {}
git    = {}                            # identity in .roam/git/config
gh     = { inherit = ["config.yml"] }  # own login, default settings
# tools not listed (codex, …) use the default profile
```

A single repo on one machine:

```toml
machines = ["laptop"]

[tools]
gh = { profile = "oss" }               # named profile shared with other contexts
```

Options for each tool:

| Option | Meaning |
|---|---|
| `home` | Profile path, relative to the context and inside it. Default `.roam/<tool>`. Use it to adopt an existing layout. |
| `inherit` | Files linked from the default profile, such as shared settings or skills. |
| `profile` | Use the named profile `~/.roam/profiles/<tool>/<name>` instead of one in the folder. Can't be combined with `home`. |
| `sync` | `false` keeps the whole profile on the machine, agent sessions included. |
| `sync_secrets` | Opt in to syncing credential files between your machines. Off by default. Cache files still never sync. |
| `login_args` | Arguments `roam login <tool>` adds to the tool's login, such as the server for `argocd login`. `roam login <tool> <args…>` saves them; a bare `roam login <tool>` reuses them, on every machine the folder syncs to. |

`machines` empty or missing means this machine only; `roam init` writes an empty file. Only the outermost context's `machines` counts: a nested context travels with its sync root and can only be excluded, not placed on other machines. `roam use` has no flag for `sync` or `sync_secrets`; edit the file.

### 7.3 Overrides

```sh
roam run --as glab=personal glab mr list
ROAM_AS="claude=default" claude
ROAM_AS="claude=default,glab=personal" make deploy
```

`default` means the tool's normal config; any other name is the named profile `~/.roam/profiles/<tool>/<name>`. `--as` can be repeated and wins over `ROAM_AS`. roam passes the result on to child processes as `ROAM_AS`. `git=default` can't undo a context's git identity, because `includeIf` can't be switched off from the environment; roam warns.

## 8. Profiles, storage and secrets

- **Location.** `<context>/.roam/<tool>/` by default. It's a dedicated folder because repos often own `.config/` (cargo-nextest, mise and others use it). The `home` option keeps existing layouts.
- **Repos.** `roam init` adds `.roam/` to `.git/info/exclude`, along with the two files roam writes into a repo (`.config/mise/conf.d/roam.toml` and `.claude/settings.local.json`), so they're never committed and `.gitignore` isn't touched. `roam doctor` warns when a Docker build context or an npm publish at the context root would include `.roam/`.
- **Only listed files sync.** An adapter sorts a tool's files into four classes, each a key in the adapter file:
  - `sync` (portable): synced (settings, aliases, skills);
  - `state`: synced, and safe when both sides changed (agent sessions);
  - `secret`: never synced (tokens, credential files);
  - `cache`: never synced (locks, runtime files).

  Files the adapter doesn't list stay on the machine, and so does the whole profile of a tool that has no adapter.
- **Logins.** Credentials stay in the OS credential store wherever the tool supports it (macOS Keychain, libsecret). `roam login <tool> [args…]` runs the tool's own login with the context's profile, adding any arguments (the server, for `argocd login`) and saving them as the declaration's `login_args` for next time, so each machine logs in once per context, and `roam doctor` shows where a login is missing.
- **SSH on macOS.** The login keychain is locked in SSH sessions, and some tools then fall back to plain-text credential files inside the profile. `roam login` offers to unlock the keychain first; `run`, `exec` and the shell hook don't in v0.1. `roam doctor` flags token-looking values it finds in profiles, without printing them.
- **Stable paths.** Some tools key stored logins by the profile path; on macOS, Claude Code's keychain item name includes a hash of its config directory. Moving such a profile means logging in again, so roam never moves a profile: `roam use --home` and `roam unuse` leave the old folder where it is and say so. The one exception is an empty folder under `.roam/` that `roam use` made: `roam unuse` removes it, since it holds no login.
- **Inherit.** `inherit` symlinks selected files from the default profile, so shared settings live in one place. roam never replaces an existing file with a link.

## 9. Wiring: one declaration, every launch path

| Launch path | How the profile reaches it |
|---|---|
| Interactive shell | `eval "$(roam hook zsh)"` (bash and fish too) sets and unsets the environment when you change directory. Each prompt costs one string comparison; roam itself runs only after a directory change. Leaving a context restores the values from before, and a variable you changed yourself is left alone. Entering a sync root prints its sync state once. |
| mise users | roam writes its own mise config file in each context, `.config/mise/conf.d/roam.toml`, with the same environment. mise loads it below your own files, so your values win, and roam never edits yours. |
| git | Path-based `includeIf "gitdir:<context>/"` blocks in a file roam manages (`~/.roam/local/gitconfig`), included once from `~/.gitconfig`. This works for every process, IDEs included. The identity itself is `<context>/.roam/git/config`. |
| Agent CLIs | `roam run <agent>` sets the environment. For Claude Code, roam also writes the other tools' environment into the context's `.claude/settings.local.json`, so the agent's own shell commands get it, and installs its hooks and status line into the Claude profile's `settings.json` ([§13](#13-agent-clis)). It only removes values it wrote itself. |
| Anything else | `roam exec -- <cmd>` for IDE tasks, scripts and services. Optional shims on `PATH` are *not in v0.1*. |
| Shell history | Built-in per-context history: one file per machine, so it never conflicts, merged when you enter the context. *Not in v0.1.* |

When a context arrives on another machine through sync, that machine's daemon wires it (mise file, Claude settings, git include) without `roam init`. Logins are never run for you.

Gap: GUI apps that bundle their own CLI, such as desktop agent apps and some IDE extensions, see none of this unless they inherit a shell environment.

## 10. Sync model

- One Syncthing folder per sync root. The folder ID is derived from the absolute path (`roam-` plus 16 hex digits), so it is the same on every machine, and the label is the path. roam never moves a folder to another path.
- roam writes the ignore file for each sync root through Syncthing's API. Syncthing uses the first rule that matches, so the order matters:
  1. never synced, and not overridable: `.DS_Store`, roam's own temporary files and Syncthing's conflict copies (`*.sync-conflict-*`, see [§12](#12-conflicts-latest-wins-nothing-lost));
  2. the contexts' `exclude` lists;
  3. folders that can be rebuilt: `node_modules`, `.terraform`, `.venv`, `__pycache__`, `.mypy_cache`, `.pytest_cache`, `.ruff_cache`, `.tox`, `.direnv`, `.gradle`, `.dart_tool`, `.build` (SwiftPM), `target/debug` and `target/release`. A bare `target` isn't ignored, because it can be real data; nor is `vendor`, which is often committed (Go, vendored JavaScript): `roam exclude` it where it is rebuildable. `!node_modules` in the user section turns one off (roam then leaves that line out);
  4. the allowlist rules of every profile in the folder, then the rest of each profile folder (`/.roam/gh/*`, keeping the folder itself: Syncthing gives an ignored folder with files let back in a new version at every scan). Each context's `.roam/roam.toml` syncs and the rest of `.roam/` doesn't (`.roam/*`), so anything no adapter lists stays on the machine;
  5. a user section between two marker lines, which roam keeps as it is. An existing ignore file becomes the user section.

  Everything ignored outright comes before the first `!` rule: Syncthing skips a folder ignored before it, but walks into one ignored after it (a scan of a real folder walked 16 000 files in `.terraform` folders and took 53 s). The profile rules come before the user section, so a pattern of yours can't start syncing a secret.
- Folder defaults:
  - trash-can versioning for 14 days;
  - oldest files sent first;
  - file watching on, with a 2-second delay instead of Syncthing's 10. Syncthing holds a removal 6 times the delay to spot moves, and a file replaced by renaming another over it counts as one: git updates refs and its index that way, as do editors that save atomically. With the default, a commit took a minute to reach the other machine; with 2 seconds it takes about 15;
  - a 15-second reconnect interval. This is a global Syncthing option, which the daemon sets once.
- Git repos sync with their `.git`. Processes roam starts (`run`, `exec`, agents and their hooks) get `GIT_OPTIONAL_LOCKS=0`, so read-only commands such as `git status` stop rewriting `.git/index`. So does the shell inside a synced folder: the shell hook sets it there and gives back the shell's own value on leaving. Without the hook, `roam doctor` recommends setting it for the whole shell; it also recommends turning off IDE auto-fetch.
- **Git objects and refs.** Syncthing gives no ordering guarantee, so a branch ref can arrive before the commits it points to. The daemon covers both sides:
  - the sending machine asks Syncthing to rescan a repo's `.git` when a ref changes or a peer fails to pull from it;
  - the receiving machine keeps the folder in the "receiving" state until git can reach every object of the new ref. `roam status` shows `⇣ <repo>: waiting for git objects from <peer>`. After 3 minutes this becomes a warning that the ref points at commits that never arrived.
- **Leftover temporary files.** Syncthing keeps the temporary file of a failed pull for 24 hours, and they pile up in `.git` when both machines fetch. The daemon removes one only when a Syncthing event named it, it is at least 10 minutes old and the folder is idle.
- `share` and `unshare` edit the sync root's `machines`, even when run in a nested context, and `exclude` edits the nearest context. Each machine's reconciler applies the change. Unsharing stops syncing; it never deletes files.
- Default profiles in `$HOME` sync only for tools with `sync = true` in `[defaults]`. Each is its own Syncthing folder at the profile's path, shared with every machine.

## 11. Handoff and freshness without an always-on machine

Files only move while two machines are awake at the same time. roam makes the most of those moments and makes the rest visible.

- **Continuous.** Syncthing sends a change within seconds, so little is ever pending.
- **Sleep.** When the OS announces sleep, the daemon has 20 seconds, in two steps. First the connected peers confirm they have every file. Then the daemon writes the handoff record to its state file and waits until the control folder has delivered that file to those peers. Only then is the handoff clean: otherwise a peer could hold all the files and still warn that this machine left without a handoff. `roam handoff [--timeout S]` does the same on demand and exits non-zero unless it was clean. roam never blocks or delays sleep beyond the window macOS gives (about 30 seconds).
- **Low battery.** Below 10% on battery, roam sends one notification if changes haven't reached any peer yet.
- **Wake.** roam reconnects to peers immediately instead of waiting for the next retry, by pausing and resuming each disconnected device in Syncthing.
- **Freshness.** `roam status` shows one of these states for each peer. You also see it when you enter a sync root and when an agent starts:

| State | Example |
|---|---|
| In sync | `✓ in sync with desktop (it handed off cleanly at 18:02)` |
| Receiving | `⇣ 32 files from desktop` (an agent start waits briefly) |
| Sending | `⇡ 14 files to desktop` |
| Checking | `⟳ checking for changes with desktop` (Syncthing is scanning the folder: nothing known pending, a change not counted yet could go either way) |
| Peer offline after a clean handoff | `✓ desktop handed off at 18:02` |
| Peer offline without a handoff | `⚠ laptop disconnected at 18:02 without a handoff. It may have newer work.` |

  Rules behind the table:
  - "In sync" is never shown while Syncthing is still scanning or pulling the folder (scanning reads as "checking", pulling as "receiving"), or while a git repo waits for objects ([§10](#10-sync-model)). Syncthing's file watcher waits 2 seconds before it scans an edit (12 for a file replaced by a rename), so `roam status` in a folder first asks for a rescan and waits up to 3 seconds in all for the folder to be idle (after a local change Syncthing reports one item needed for about a second). Syncthing answers a rescan request only when the scan is over, which can take a minute in a large folder, so roam waits at most 1 second for that answer and treats a scan still running as started. The shell hook and the status line answer from the cache and can lag by that delay.
  - A peer is "offline after a clean handoff" only if its handoff record names this machine, lists nothing pending for it, and the peer wasn't seen connected more than 2 minutes after that handoff.
  - The note on "in sync" (`it handed off cleanly at 18:02`) follows the same rule: it is left out once the peer has disconnected more than 2 minutes after that handoff, because the handoff no longer describes the last time it went away. The daemon keeps when each peer last disconnected in its state file, so a restart doesn't forget it.
  - Other lines `roam status` can show: sync state unknown yet (the daemon just started), waiting for the first sync, not shared with another machine, this machine only, offline with files waiting, Syncthing not running, folder not synced and why, folder stopped by Syncthing and why (a full disk stops every folder), and the number of conflicts to review.
  - roam has no liveness check of its own. When the network drops silently, Syncthing notices only at its read timeout (2 to 8 minutes observed), and until then the peer still shows as "sending".
- **Dead battery or no network.** Nothing is lost. Pending changes leave as soon as the machine is back, and files edited on both sides meanwhile are handled as conflicts ([§12](#12-conflicts-latest-wins-nothing-lost)).

## 12. Conflicts: latest wins, nothing lost

When both sides changed a file, Syncthing keeps the newest version and renames the other one `*.sync-conflict-*`, on the machine whose version lost. The daemon on that machine handles the copy at once:

| File kind | Resolution |
|---|---|
| Agent transcript shaped as a tree (Claude Code: every JSONL entry records its own id and its parent's) | Union of both versions by entry id, with the newer branch chained after the older one (its first entry's parent becomes the older branch's last entry), so resume shows both, oldest first. That parent link is the only thing a merge changes. It is skipped, leaving a plain tree whose newest branch resume shows, when the older branch ends on a tool call still waiting for its result, or when either branch forks (a rewind), compacts or is a subagent's sidechain. Nothing is lost. A clean merge is silent. If the same entry differs on the two sides, the losing file is also saved for review. |
| Linear agent transcript | The newest wins; the other is set aside, as for "anything else". |
| Git branch ref (`refs/heads/**`) | The newest wins; the other commit is kept as `refs/roam/conflicts/<machine>/<branch>`. An existing ref is never overwritten. The work tree isn't touched, so files only the losing commit had stay as untracked files. |
| Git bookkeeping that git rewrites or rebuilds per machine: `.git/index`, `FETCH_HEAD`, `ORIG_HEAD`, `COMMIT_EDITMSG`, reflogs, `refs/remotes/**`, lock files, commit-graph and pack indexes | The older copy is dropped and the index is refreshed. No record, no notification. |
| Git state of work in progress (`MERGE_HEAD`, rebase folders, …), `HEAD`, `config`, `packed-refs`, tags, objects and packs | Treated as "anything else": the older copy can be the only record of half-done work. |
| Per-machine files such as shell history | Can't conflict by design. |
| Anything else | The newest wins; the other moves to `~/.roam/conflicts/<date>/<sync root>/<path>` (readable by the user only) and you get a notification. Two identical copies are just deduplicated. |

**Conflict copies don't sync.** Every ignore file lists `*.sync-conflict-*`, so a copy exists only on the machine where Syncthing made it, and it is resolved there. Syncing them made the peer start downloads of files that the first machine's daemon had already moved away. Syncthing sends no event for an ignored file, so the daemon looks for copies next to every file it pulls, sweeps the recently pulled directories every 5 minutes, and scans everything at start, on wake and when Syncthing comes back. If the daemon isn't running, copies wait in place.

```sh
roam conflicts                 # list the open ones; --all adds the finished ones
roam conflicts diff 1
roam conflicts take 1 --mine   # or --theirs; or edit, then: roam conflicts done 1
```

`take` also accepts `--saved` and `--current`, for conflicts where roam can't tell whose copy is whose. On a branch conflict, `take` swaps the branch with the kept ref.

Limits in v0.1:

- A conflict on a whole folder isn't resolved: roam reports it and leaves both in place to merge by hand.
- Text files aren't merged; you diff and edit.
- A transcript merge waits until the session file has been quiet for 5 seconds. An append landing exactly during the rewrite could still be lost.
- Nothing cleans up saved copies, kept refs or finished records.

## 13. Agent CLIs

- **Sessions** sync as part of the agent's profile; the adapter's allowlist includes the session folders.
- **`roam resume [id]`** lists recent sessions across agents, profiles and machines (the newest 15; `-n N` and `--agent A` change that), then relaunches the chosen one in the folder it ran in, with the profile that owns its transcript. The id can be a list number or any unique prefix; roam prints the first 8 characters. Without a terminal it takes the newest session. A session whose folder isn't on this machine can't be resumed here.
- **Session index.** roam finds sessions in the default profiles, in every registered context's profiles and in the named profiles. It reads each transcript's name, size and modification time, plus at most the first and last 64 KiB for the folder and a title. The index is cached on the machine. The machine that last wrote a session comes from Syncthing's file info.
- **Stale-session guard.** Say a session open on this machine was continued on another one after it was loaded; Syncthing's per-file `modifiedBy` and version show this. For Claude Code, the `SessionStart` hook registers the session with the daemon and the `UserPromptSubmit` hook then blocks the next prompt:

  `✋ continued on desktop at 19:40. Exit, then: roam resume 6f1c2a9e`

  A transcript merge on this machine where both copies had turns the other lacked counts too: the open window misses some of the merged turns.

  No hook can change the conversation a running Claude Code holds in memory, and `/resume` of the session already open in the window doesn't read the transcript again, so exiting is the only way. Another `SessionStart` from the same Claude process for the same session (`/resume`, `/compact`) keeps the guard as it was; only a new process (a real resume) starts it afresh.

  Agents without hooks, such as Codex, get no warning in v0.1; a notification for them is planned.
- **Session start** (Claude Code). roam waits up to 8 seconds if files are still arriving, shows the freshness line, warns if a peer left without a handoff or conflicts are waiting, and asks the daemon to install missing mise tools. It never blocks the session: if the daemon is down it says so and carries on.
- **Emoji.** Everything roam prints for people shows emoji where the terminal can: `✅` `❌` `⚠️` `📥` `📤` `🔄` `❓` `⏳` for `✓` `✗` `⚠` `⇣` `⇡` `⟳` `?` `…`, and the status line's `⇅ ✓` becomes `✅`. The plain symbols are the fallback, for `TERM=dumb`, the Linux console and a locale that isn't UTF-8. `ROAM_EMOJI=1` or `0` decides whatever else is set. roam itself, its logs and its API keep the plain symbols; the swap happens when printing, and tables count emoji as two columns. The shell hook's line leads with the state's sign (`✅ acme: in sync with desktop`), not a marker of its own, so a line carries one sign; prompts keep a plain `?`.
- **Output conventions.** Times read the same everywhere: `16:53` today, `yesterday 16:19`, `Mon 16:19` within the week, `26 Oct 13:32` this year, `26 Oct 2025` before. Paths are `~`-relative; folders go by name and machines by roam name, never by Syncthing ID. Tables have a header row and this machine's column says `(here)`. Hints for the next step are dim, and colour is used only on a terminal without `NO_COLOR`. `roam log` groups events under day headings and folds, for display only, daemon restarts, quick reconnects and git's own housekeeping conflicts; it cuts long lists to five names.
- **Status line** (Claude Code): `⇅ ✓`, `⇣ 12`, `⇡ 3`, `⇅ ⟳` while Syncthing scans, `⚠ desktop 3d`, `⚠ 2 conflicts`, `⇅ ?` while the state is unknown and `⚠ roam off` when the daemon doesn't answer. If you already have a status line, roam keeps yours and tells you how to call `roam statusline` from it.
- **Hooks.** `roam setup` offers to install the hooks and status line into `~/.claude/settings.json`; `roam init` and `roam use claude` install them into a context's Claude profile. roam only ever touches its own entries.
- **Retention.** Agents may delete old transcripts (Claude Code's `cleanupPeriodDays`, 30 days by default), and the deletions sync too. `roam doctor` shows the setting.

## 14. Tools (mise)

- **Trust.** The daemon trusts a mise config only when it arrives from a peer inside a sync root, or when an agent starts in a context. It never trusts paths outside declared contexts. `roam doctor --fix` trusts and installs for every context on this machine.
- **Install on arrival.** When a mise config arrives through sync, the daemon runs `mise install` in that directory. Agent start does the same.
- **Drift.** Each machine records its roam, Syncthing, mise and agent CLI versions, and `roam doctor` compares them.
- **Shared global tools.** Optionally, the root context carries a shared global mise config, linked into place on each machine. *Not in v0.1.*

## 15. Doctor

`roam doctor` builds one table for all machines from the state files:

```
                        laptop (here)   desktop (6m ago)
syncthing               ✓               ✓ starts at login
acme   claude login     ✓               ✓
       glab login       ✓               ✗ [1]
oss    gh login         ✓               ? [2]
tools  mise             ✓               ⇣ installing 2 [3]
claude version          2.1.335         2.1.311 ⚠ [4]

2 to fix, 2 to look at, 1 unknown
On desktop
  [1] roam login glab
  [2] security unlock-keychain, then roam doctor
  [3] roam doctor --fix
  [4] update claude to 2.1.335
```

A cell that needs a fix carries a reference; the commands follow the table, grouped by machine, each listed once. Another machine's header says how old its results are. A count line sums up what needs attention.

It checks:

- the transport runs and starts at login;
- machines that should receive changes don't fall asleep;
- logins per profile and git identity wiring;
- mise tools installed and trusted, and agent versions;
- plain-text secrets inside profiles;
- ignore files in place, pending conflicts and agent retention settings.

Also checked: the roam service, the shell hook, `GIT_OPTIONAL_LOCKS` and VS Code auto-fetch, `.git/info/exclude`, and whether a Docker build or an npm publish would include `.roam/`.

How the table is built:

- Each machine runs the checks on itself and stores the results in its own state file. `roam doctor` runs this machine's checks, then renders every machine's file. A machine's column is only as fresh as its last `roam doctor`; a state file older than 7 days shows `?`, and a machine with no file shows `(no state)`.
- A login check runs the adapter's `check` command with the context's profile. It never runs a login. When the check fails because the login keychain is locked (SSH on macOS), the result is unknown (`?`), not a failure, and it doesn't count for the exit code.
- A machine on a battery may sleep when idle; one without a battery gets a warning. The idle time is the effective one: macOS doesn't sleep while the display is on, so `displaysleep 0` means never, and otherwise the longer of `sleep` and `displaysleep` counts. roam never changes sleep settings.
- Versions come from the daemon (with the service's `PATH`; Syncthing's from its API when the binary isn't on `PATH`) and from doctor runs, merged.
- The exit code is non-zero when anything needs attention, and `--json` prints the table as data.

`--fix` repairs this machine and prints the exact command to run on the others. It installs or restarts the service, rewrites out-of-date ignore files and the git include, trusts and installs mise tools, and adds the exclude lines to repos. It never logs in, touches secrets, edits your shell config, changes sleep settings, upgrades an agent CLI or starts Syncthing: it prints the command for those.

## 16. Extending roam

### 16.1 Adapter files (no code)

A tool:

```toml
[tool.glab]
binary = "glab"
env    = { GLAB_CONFIG_DIR = "{home}" }
sync   = ["aliases.yml"]
secret = ["config.yml"]          # holds tokens when no keyring is used
cache  = ["config.lock", "recover"]
login  = "glab auth login"
check  = "glab auth status"
```

An agent CLI adds a `sessions` table:

```toml
[tool.codex]
binary       = "codex"
env          = { CODEX_HOME = "{home}" }
default_home = "~/.codex"
sync         = ["config.toml", "AGENTS.md"]
state        = ["sessions/"]
secret       = ["auth.json"]

[tool.codex.sessions]
path   = "sessions/**/rollout-*.jsonl"
id     = "uuid-in-filename"
resume = "codex resume {id}"
merge  = "latest"                # or "jsonl-tree"
```

Variables: `{home}` (the profile path), `{ctx}` (the context path), `{machine}`, and `{id}` in `resume`. Entries in `sync`, `state`, `secret` and `cache` are Syncthing patterns relative to the profile; an entry ending in `/` covers a folder.

roam looks for adapters first in `~/.roam/adapters/*.toml` (yours, synced to all your machines), then in the built-in registry. Your file replaces the built-in adapter of the same name as a whole. `roam adapter check` reports errors (a file in two classes, an unknown variable, a reserved environment name) and warnings (unknown keys, sessions outside a synced path). Contributions are PRs to the registry.

### 16.2 Script plugins (custom logic in any language) *(v0.2)*

v0.1 reads the `plugin` key and ignores it, with a warning.

For behavior a TOML file can't express, such as custom session merging, installing an agent's hooks, or a login check that needs parsing, an adapter names an executable:

```toml
[tool.foo]
plugin = "roam-plugin-foo"
```

roam sends a JSON request on stdin (`merge`, `install-hooks`, `login-check`, `list-sessions`) and reads a JSON reply on stdout. The protocol is versioned.

### 16.3 Built in (Rust)

Only the core: the Claude Code hooks, status line and transcript merge, the session index, and git wiring. Shell history is planned. The nine adapters of v0.1 are TOML files compiled into the binary.

## 17. Initial adapters

| Tool | Profile set by | Synced | Never synced | Sessions and resume |
|---|---|---|---|---|
| gh | `GH_CONFIG_DIR` | `config.yml` | `hosts.yml`, keychain token | none |
| glab | `GLAB_CONFIG_DIR` | `aliases.yml` | `config.yml`, lock files, keychain token | none |
| aws | `AWS_CONFIG_FILE`, `AWS_SHARED_CREDENTIALS_FILE` | `config` | `credentials`, caches | none |
| git | `includeIf` | identity file (`config`) | none | none |
| claude | `CLAUDE_CONFIG_DIR` | `settings.json`, `CLAUDE.md`, `skills/`, `agents/`, `commands/`, `plans/`; as state: `projects/`, `file-history/` | credentials (keychain or `.credentials.json`), runtime folders (`statsig/`, `shell-snapshots/`, `session-env/`, `ide/`, `debug/`, `telemetry/`), lock files | `projects/<cwd-slug>/*.jsonl` · `claude --resume {id}` · tree merge |
| codex | `CODEX_HOME` | `config.toml`, `AGENTS.md`; as state: `sessions/` | `auth.json` | `sessions/YYYY/MM/DD/rollout-*.jsonl` · `codex resume {id}` · newest wins |
| kubectl | `KUBECONFIG` (`{home}/config`) | none | `config` (clusters and credentials in one file) | none |
| helm | `HELM_CONFIG_HOME` | `repositories.yaml` | `registry/` (OCI logins) | none |
| argocd | `ARGOCD_CONFIG_DIR` | none | `config` (servers and tokens in one file) | none |
| gemini *(v0.2)* | none known yet (to verify) | to define | OAuth credentials | `tmp/<project-hash>/chats/` · `gemini --resume {id}` |

Known gaps: the aws variables don't move the SSO cache, so a context's aws profile shares it with the default. kubectl keeps its discovery cache in `~/.kube/cache` whatever `KUBECONFIG` says. helm's caches and plugins stay in their usual place, and helm has no `default_home`: its own differs by OS. `argocd login` and `helm registry login` need the server, so it follows the tool once: `roam login argocd <server> --sso`; roam saves it, and later a bare `roam login argocd` is enough. The Codex transcript parsing hasn't been checked against a real Codex.

Next candidates: gcloud (`CLOUDSDK_CONFIG`), Azure CLI (`AZURE_CONFIG_DIR`), npm (`NPM_CONFIG_USERCONFIG`). Harder: docker (`DOCKER_CONFIG` also moves `cli-plugins/`, so Docker Desktop's `compose` and `buildx` disappear) and terraform (`terraform login` writes to `~/.terraform.d` whatever `TF_CLI_CONFIG_FILE` says). Agents that keep sessions in a live SQLite database need an adapter mode that syncs only while the agent is closed.

## 18. CLI

| Command | Purpose |
|---|---|
| `roam setup [--yes] [--name N]` | Set up this machine: find Syncthing, name the machine, add it and its Syncthing peers to `roam.toml` (asking a name for each peer; the default comes from its Syncthing name), join a peer's control folder, install the service, offer the Claude Code hooks and print the shell hook line. A machine a peer already added keeps that name. |
| `roam pair` · `roam join <id>` · `roam accept <machine>` | Add a machine. *(v0.2. In v0.1, pair the machines in Syncthing, then run `roam setup` on each.)* |
| `roam init` | Make the current folder a context, on this machine only until shared. |
| `roam adopt <dir> [--yes]` | Import an existing setup: environment variables from mise or direnv, `includeIf` rules and symlinks. |
| `roam use <tool> [--inherit F…] [--home P] [--profile N]` · `roam unuse <tool>` | Give this context its own profile for a tool, or go back to the default. In `$HOME` it edits `[defaults]`. A tool without an adapter is refused, with the closest known name, and nothing is written: the declaration would do nothing. |
| `roam login <tool> [args…]` | Log in with this context's profile; arguments go to the tool's login. |
| `roam which <tool>` · `roam env [--export]` | Show which profile applies here and why; show the environment. |
| `roam run [--as tool=profile] <tool> …` · `roam exec -- <cmd>` | Run with this context's profiles. |
| `roam share <machine>` · `roam unshare <machine>` · `roam exclude <path>` | Choose where a folder lives. |
| `roam status` · `roam ls` · `roam log [-n N]` | This folder's sync state, or a table of all folders outside one; all contexts, their machines and profiles; recent events. |
| `roam handoff [--timeout S]` | Send everything now and confirm the other machines have it. |
| `roam resume [id] [--agent A] [-n N]` | Resume an agent session from any machine. |
| `roam conflicts [--all] [diff \| take \| done]` | Review conflicts. |
| `roam doctor [--fix] [--json]` | Health table across machines. |
| `roam adapter new \| check \| ls` | Manage adapters. |
| `roam daemon` | Run the background service in the foreground. The installed service runs this. |
| `roam hook <shell>` · `roam statusline` · `roam agent-hook <agent> <event>` | Integrations. |

`status` and `handoff` need the daemon. `ls`, `log`, `conflicts`, `which`, `env`, `run` and `exec` work without it. Failures exit 1 and usage errors exit 2. `roam help <command>` and `roam <command> --help` print that command's page (what it does and why, its options, examples), or its usage lines for the few without one; for `run` and `exec` only right after the command, since later arguments belong to the program they start.

What v0.1 leaves out:

- `roam setup` never installs or starts Syncthing, and it reports that Syncthing doesn't start at login instead of fixing it.
- `roam adopt` doesn't take over an existing Syncthing folder. It reports the folder, and roam doesn't share that path itself while the folder exists. It never edits or removes your old wiring; it lists the lines that are now redundant.
- No command stops or removes the service or removes the Claude Code hooks.

[Appendix A](#appendix-a-a-full-session) walks through a full session.

## 19. Security and privacy

- No cloud service and no account. Traffic uses Syncthing's encrypted device-to-device protocol, over a LAN or a VPN such as Tailscale.
- Credentials are never synced by default, only listed files sync, and `roam doctor` reports plain-text credentials in profiles.
- Context files and profiles stay out of git.
- Transcripts are sensitive: conflict copies stay on the machine and only the user can read them. Two things do travel: a kept git ref lives in the repo, and a merged transcript holds both branches in the synced session file. The session index cache holds titles, so it stays on the machine too.
- Only the user can reach the local API socket.
- roam never deletes user files: `unshare` and `exclude` only stop syncing.

## 20. Platforms

| | macOS (v0.1) | Linux (v0.1) |
|---|---|---|
| Service | launchd agent | systemd user unit |
| Flush before sleep | IOKit power notifications | logind delay inhibitor *(v0.2)* |
| Credential checks | Keychain | libsecret *(v0.2)* |
| Notifications | Notification Center | `notify-send` (freedesktop) |

macOS details in v0.1:

- The service is the launchd user agent `dev.roam.daemon`, which starts at login and restarts if it exits. It needs a GUI login; a headless Mac reached only over SSH isn't supported. Its `PATH` is the one of the shell that installed it, without mise's versioned install folders, plus `~/.local/bin`, `~/.cargo/bin`, Homebrew and `/usr/local/bin` where they exist, so a service installed over SSH still finds mise and the agent CLIs. `roam doctor` runs its checks with the same `PATH`.
- Notifications come from `~/Applications/roam.app` (bundle ID `dev.roam.app`), a tiny Swift app with roam's name and icon that the roam binary carries and writes there, signed ad hoc. `roam setup` installs it and opens it once, so macOS asks for permission and shows a test notification; the user turns them off or on in System Settings › Notifications › roam. When roam is upgraded, the next notification rewrites and re-signs the app; macOS keeps the permission. If the user turned roam's notifications off, roam posts nothing; if the app can't post for another reason (or a build has no Swift compiler), roam falls back to `osascript`, which files the notification under Script Editor.
- Whether Syncthing starts at login is read from launchd plists, then from the app's own switch (Syncthing.app keeps `StartAtLogin` in its defaults), then from the login items. An app with no such switch that registers itself the modern way can't be read, and doctor shows "unknown".

Linux details in v0.1:

- The service is the systemd user unit `dev.roam.daemon.service` in `~/.config/systemd/user`, enabled and started by `roam setup`, restarted if it exits, with the same `PATH` rules as on macOS. A user unit runs while you are logged in; `loginctl enable-linger` keeps it running after you log out. Without a systemd user session (most containers, WSL without systemd) setup installs nothing and says to run `roam daemon` under your own supervisor; doctor shows the service row as not supported. The end-to-end tests run this way.
- Notifications go through `notify-send`.
- Whether Syncthing starts at login: the user unit `syncthing.service` or the system unit `syncthing@<user>.service`, enabled.
- No sleep, wake or low-battery handling yet, so no handoff before sleep (run `roam handoff` before closing the lid), and no credential-store checks.

Windows comes later.

## 21. Language and distribution

### Language: Rust

- **One small, self-contained binary.** Nothing to install alongside it, and it builds for macOS and Linux (Windows later).
- **Fast startup.** The shell hook runs on every prompt, so roam must start in a few milliseconds. mise, starship and atuin are written in Rust for the same reason.
- **Direct OS integration.** On macOS it calls IOKit directly for sleep and wake events, loaded only by the daemon so the hot commands don't pay for it. launchd, the keychain and power settings go through the system's own tools (`launchctl`, `security`, `pmset`); notifications go through roam.app ([§20](#20-platforms)). Linux will use D-Bus (logind, notifications) and libsecret.
- **Suited to a long-running daemon.** Low memory use, and a strict compiler that catches mistakes early.

Alternatives considered:

| Language | Why not |
|---|---|
| Go | Otherwise a good fit, but its one special advantage, building Syncthing into the binary, isn't available (see below). Its macOS integration needs cgo, which complicates static builds and releases. |
| Python, TypeScript | Too slow to start for a hook that runs on every prompt, and they need a runtime installed. |
| Swift | Effectively macOS-only for this kind of tool. Used only for the macOS menu-bar app, which talks to the daemon over its local socket. |

### Syncthing is controlled over REST, never embedded

Syncthing is written in Go, but it can't be used as a Go library:

- The [`lib/syncthing` package documentation](https://pkg.go.dev/github.com/syncthing/syncthing@v1.30.0/lib/syncthing) says it is "not intended as a stable API at this time".
- Maintainers have said on the forum that `lib` was never intended or supported for public use, and that version numbers describe config, API and application compatibility, not Go APIs ([1](https://forum.syncthing.net/t/use-syncthing-as-a-go-module-in-a-different-go-application/22487), [2](https://forum.syncthing.net/t/syncthing-as-standalone-library/22390)).
- Syncthing v2 can't be imported as a Go module. Its `go.mod` still declares `module github.com/syncthing/syncthing` without a `/v2` suffix, so the newest importable version is v1.30.0 (June 2025), while the current release is v2.1.7 (October 2026). This was checked on 2026-12-03 and is [an open question on the forum](https://forum.syncthing.net/t/go-module-path-for-syncthing-lib-remains-at-v1-unable-to-import-v2/25532).

The REST API is the supported way to integrate, and it works the same from any language. roam uses it in both transport modes: attaching to an existing Syncthing, and running the official `syncthing` binary as a managed child process.

### Distribution

The code is a Rust workspace of ten crates: `roam-core` (the shared types and the `Transport` and `Platform` interfaces), `roam-syncthing`, `roam-reconcile`, `roam-profiles`, `roam-conflicts`, `roam-agents`, `roam-platform`, `roam-daemon`, `roam-doctor` and `roam-cli` (the `roam` binary). The Swift menu-bar app comes later. The binary is about 6 MB, uses blocking I/O with no async runtime, and the hot commands start in about 4 ms. Pushing a tag builds binaries for macOS (arm64, x86_64) and Linux, installed through a Homebrew tap or from GitHub releases. The release workflow and the formula exist but have never run.

`e2e/` holds the end-to-end tests: three Linux containers with the same user and paths, a real Syncthing, stand-in `claude` and `codex` commands, and ten scenarios covering setup, sync, profiles, sessions, handoff, conflicts, git and a third machine joining.

Releases are built by `.github/workflows/release.yml` when a `v*` tag is pushed: `roam-<version>-<target>.tar.gz` for macOS (Apple silicon, Intel) and Linux (x86_64, arm64, static musl), with checksums and the filled-in Homebrew formula. The tap [aminehmida/homebrew-tap](https://github.com/aminehmida/homebrew-tap) picks the formula up from the newest release, so `brew install aminehmida/tap/roam` works on macOS and Linux.

## 22. Prior art

- [codex-claude-transfer (cct)](https://github.com/ahmojo/codex-claude-transfer): exports Codex and Claude Code sessions to bundles you copy and import; optional LAN sync.
- [claude-code-sync](https://github.com/manusw7/claude-code-sync): push and pull of Claude Code and Codex conversations; needs the same absolute paths on every machine.
- [codex-claude-session-sync](https://github.com/Chamotrans/codex-claude-session-sync): two-way session sync, macOS only.
- [repo-sessions](https://dev.to/firish/syncing-claude-code-and-codex-sessions-across-machines-with-git-1gm8): sessions through a private git repo.
- [direnv](https://direnv.net) and [mise](https://mise.jdx.dev): per-directory environments. roam uses mise, and its shell hook works like direnv.
- [Syncthing](https://syncthing.net): the transport.

The difference: roam moves whole folders continuously, carries per-folder tool profiles, tools and agent sessions together, and handles freshness and conflicts.

## 23. Limitations

- Same absolute paths required on all machines in v1.
- Without an always-on machine, a machine that starts while the others are asleep or off can't get their newest work. roam warns about it; it can't fix it.
- Live SQLite databases aren't safe to sync while open.
- GUI apps that bundle their own CLI bypass the wiring.
- Working on two machines at once isn't prevented; conflicts are resolved afterwards.

Specific to v0.1:

- Machines are paired in Syncthing by hand. A peer that roam adds from `roam.toml` has no address, so it connects only if Syncthing's discovery is on.
- Conflict copies are resolved only while the daemon runs.
- After a branch conflict, the losing commit's new files stay in the work tree as untracked files.
- A folder shows "receiving" for about a second after every git ref arrives, and for up to 3 minutes, then a warning, if a peer went away in the middle of sending a push.
- A silently dropped network reads as "sending" for minutes.
- Codex sessions get no stale-session warning.

## 24. Roadmap

**v0.1: macOS, used daily by the author** *(built; daily use not started)*

- Attach to an existing Syncthing; control folder and reconciler.
- Contexts: workspaces and repos, nesting, defaults and overrides; `roam adopt`.
- Wiring: shell hook, mise, git `includeIf`, `run` and `exec`.
- Adapters: claude (full), codex, gh, glab, aws, git, kubectl, helm and argocd.
- Sync defaults, `status`, `log`, `handoff`, `doctor` and the conflict resolvers.
- Flush before sleep and reconnect on wake.
- Claude Code hooks: stale-session guard, status line, session start.
- Homebrew distribution.

Moved out of v0.1: per-context shell history, shims on `PATH`, the shared global mise config, taking over existing Syncthing folders in `roam adopt`, and a warning for agents without hooks.

**v0.2**

- Managed Syncthing; `pair`, `join` and `accept`.
- Linux: sleep and wake, credential checks.
- Script plugins.
- More adapters: gemini, kubectl, gcloud, docker, terraform, npm, Azure CLI.
- Clean-up of old conflict copies and kept refs; commands to remove the service and the hooks.

**Later**

- macOS menu-bar app.
- Mapping between machines with different home paths.
- Windows.
- Other transports.

## 25. Open questions

1. Final name.
2. Shims on `PATH` by default, or opt-in? v0.1 has none.
3. Should `roam` commands run inside a resumed agent keep the session's profile, or resolve again from the directory as they do now?
4. How should an agent without hooks be told that its session was continued elsewhere?

Answered by v0.1:

- Default profile folder: `.roam/<tool>`.
- Session index: file names and metadata, plus a bounded read of each transcript's first and last 64 KiB for the folder and a title ([§13](#13-agent-clis)).
- Handoff timeout: 20 seconds. Low-battery threshold: 10%.
- License: MIT OR Apache-2.0; the repository is public.
- A nested repo can only be excluded; it can't live on different machines than its workspace.

## Appendix A: a full session

`[lt]` is the laptop and `[dt]` the desktop. `~/src/acme` is a workspace (several repos), `~/src/mytool` a single repo, and `~/src/client-b` a workspace that lives on the laptop only.

### Setup, once per machine

The two machines are already paired in Syncthing.

```
[lt] $ brew install <tap>/roam
[lt] $ roam setup --name laptop
  ✓ Syncthing found (using your install)
  ✓ this machine: laptop
  ? Syncthing peer "desktop" found. Add it? [Y/n] y
  ?   name it [desktop]:
  ✓ background service on (starts at login)
  → add to ~/.zshrc:  eval "$(roam hook zsh)"

[dt] $ brew install <tap>/roam && roam setup --name desktop
  ✓ joined laptop
  ⚠ Syncthing doesn't start at login → run: brew services start syncthing
  ⚠ sleeps after 1 min idle → run: sudo pmset -a sleep 0
```

Without `--name`, the machine is named after its hostname.

### A brand-new machine *(v0.2)*

```
[lt]  $ roam pair
  → on the new machine: roam join MFZWI3D-…-QV7A2XF
[new] $ roam join MFZWI3D-…-QV7A2XF
[lt]  $ roam accept new
```

### Adopt an existing setup

```
[lt] $ roam adopt ~/src/acme
  found  claude → .config/claude   (mise)
         glab   → .config/glab     (mise)
         aws    → .config/aws      (mise)
         git    → .config/git      (includeIf)
         sync   → laptop, desktop
  ⚠ the Syncthing folder acme-x7k2 already syncs this path; roam leaves it as it is
  ? take over this wiring? [Y/n] y
  ✓ acme adopted, logins unchanged
  → now redundant, you may remove it: mise.toml:4 GLAB_CONFIG_DIR = …
[lt] $ roam adopt ~/src/client-b  # this machine only
[lt] $ roam adopt ~               # defaults: ~/.claude also on desktop
```

### Make a folder a context

```
[lt] $ cd ~/src/mytool
[lt] $ roam init            # repo: .roam/ added to .git/info/exclude
[lt] $ roam use gh --inherit config.yml   # own login, default settings
[lt] $ roam use claude      # own Claude account
[lt] $ roam unuse claude    # back to the default account
[lt] $ roam share desktop   # also live on the desktop
[lt] $ roam login gh        # gh auth login, saved for this folder
```

### Every day

```
[lt] $ cd ~/src/acme/api
[lt] $ glab mr list         # acme's GitLab login
[lt] $ roam which glab
  glab → acme's profile (~/src/acme/.config/glab)
    api   - no glab profile
    acme  ✓ sets its own   ← used
    ~     your usual config
[lt] $ claude               # acme's Claude account
  ⇅ acme in sync with desktop (1 min ago)
[lt] $ roam run --as claude=default claude   # personal account, once
[lt] $ roam exec -- make deploy   # any command (IDE, scripts)
[lt] $ roam env
  GLAB_CONFIG_DIR=~/src/acme/.config/glab
  CLAUDE_CONFIG_DIR=~/src/acme/.config/claude
  AWS_CONFIG_FILE=~/src/acme/.config/aws/config
```

### Status

```
[lt] $ roam status
  folder    laptop (here)   desktop
  acme      ✓ up to date    ⇡ sending 14 files
  mytool    ✓ up to date    ✓ in sync
  client-b  ✓ up to date    -  this machine only
[lt] $ roam log
  Today
    18:02  sleep    14 files → desktop ✓ 3s
    17:40  mise     installed node 24 in acme
```

### Leave the laptop

```
[lt] $ roam handoff         # optional, closing the lid does it too
  ⇡ acme  14 files → desktop ✓
  ✓ desktop has everything, safe to close (3s)
```

### Continue on the desktop

```
[dt] $ roam status
  acme  ~/src/acme · shared with laptop
    ✓ in sync with laptop (it handed off cleanly at 18:02)
[dt] $ roam resume
     agent   folder      title             on      last active
  1  claude  acme/api    fix rate limiter  laptop  18:01
  2  codex   acme/infra  plan review       laptop  yesterday 16:19
  roam resume <id> skips this list · --agent codex lists one agent
  ? resume which? [1]: 1
  → claude --resume 6f1c2a9e-… (profile: acme) in ~/src/acme/api
[dt] $ roam resume 6f1c     # or by id: any unique prefix
```

### Back on the laptop

```
[lt] $ roam status
  ⇣ 32 files from desktop

# typing into an old agent window left open:
  > continue
  ✋ continued on desktop at 19:40. Exit, then: roam resume 6f1c2a9e
```

### A machine dropped off (dead battery, no network)

```
[lt] $ roam status          # no network
  ⚠ offline: 14 files waiting for desktop

[dt] $ roam status
  ⚠ laptop disconnected at 18:02 without a handoff.
    It may have newer work. Open it first, or carry on.

[lt] $ roam status          # back online
  ✓ in sync with desktop
  ⚠ 1 conflict: roam conflicts
```

The notification names the file: `1 conflict: acme/NOTES.md (desktop's newer kept, yours saved)`.

### Conflicts: the newest wins, nothing is lost

```
[lt] $ roam conflicts
  1  acme/NOTES.md        desktop's kept, yours saved
  2  acme/infra branch    desktop won, yours kept as roam/conflicts/laptop/…
[lt] $ roam conflicts --all  # also the ones roam finished by itself
  3  claude 049921b8      merged ✓ (done)
[lt] $ roam conflicts diff 1
[lt] $ roam conflicts take 1 --mine   # or --theirs, or edit + done
```

### Health check across machines

```
[lt] $ roam doctor
                        laptop (here)   desktop
  syncthing             ✓               ✓
  acme   claude login   ✓               ✓
         glab login     ✓               ✗ [1]
  mytool gh login       ✓               ✗ [2]
  claude version        2.1.335         2.1.311 ⚠ [3]

  2 to fix, 1 to look at
  On desktop
    [1] roam login glab
    [2] roam login gh
    [3] update claude to 2.1.335
[lt] $ roam doctor --fix    # fixes this machine, prints commands for the others
```

### Which folders live where

```
[lt] $ roam ls              # every folder, its profiles and machines
[lt] $ cd ~/src/acme
[lt] $ roam exclude scratch # this repo stays on each machine
[lt] $ cd ~/src/mytool
[lt] $ roam unshare desktop # stop syncing, desktop keeps its copy
```

### Add a tool or agent CLI

```
[lt] $ roam adapter new kubectl   # creates ~/.roam/adapters/kubectl.toml
[lt] $ $EDITOR ~/.roam/adapters/kubectl.toml
[lt] $ roam adapter check kubectl
  ✓ kubectl: env KUBECONFIG · secret: config
[lt] $ cd ~/src/acme && roam use kubectl
```
