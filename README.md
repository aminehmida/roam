# roam

roam lets a folder move between your machines with everything it needs:

- the files: code, notes, git repositories;
- the CLI logins and settings that belong to that folder (GitHub, GitLab, AWS,
  git identity, …);
- the tools it needs, through [mise](https://mise.jdx.dev);
- the conversations of the coding agents used in it (Claude Code, Codex, …).

You work on one machine at a time. Close the laptop, continue on the desktop,
come back: roam makes the switch safe and tells you when a machine is behind.
There is no cloud service and no account.

`roam` is a working name. The full design is in [DESIGN.md](DESIGN.md).

## Status

**v0.1, pre-release, macOS and Linux.** It runs every day on two Macs, and
the end-to-end tests run three Linux machines with a real Syncthing. Expect
rough edges; [DESIGN.md](DESIGN.md) marks what isn't built yet.

- **macOS:** everything in v0.1: the background service (launchd), a handoff
  before the Mac sleeps, notifications, keychain checks.
- **Linux:** the background service is a systemd user unit and notifications
  go through `notify-send`. Not yet: a handoff before sleep (run
  `roam handoff` before you close the lid) and credential-store checks.
- Windows: not yet.

## Install

roam needs [Syncthing](https://syncthing.net) installed and running on every
machine. roam controls it; it doesn't replace it.

### Homebrew (macOS and Linux)

```sh
brew install aminehmida/tap/roam
brew install syncthing && brew services start syncthing   # if you don't have it
```

### Prebuilt binary

Download `roam-<version>-<target>.tar.gz` from the
[latest release](https://github.com/aminehmida/roam/releases) for your system:

| System | Target |
|---|---|
| macOS, Apple silicon | `aarch64-apple-darwin` |
| macOS, Intel | `x86_64-apple-darwin` |
| Linux, x86_64 | `x86_64-unknown-linux-musl` |
| Linux, arm64 | `aarch64-unknown-linux-musl` |

The Linux builds are static and run on any distribution. Check the archive
against its `.sha256` file and put `roam` on your `PATH`, for example:

```sh
v=0.1.1 target=aarch64-apple-darwin
curl -fsSLO "https://github.com/aminehmida/roam/releases/download/v$v/roam-$v-$target.tar.gz"
curl -fsSL "https://github.com/aminehmida/roam/releases/download/v$v/roam-$v-$target.tar.gz.sha256" | shasum -a 256 -c
tar -xzf "roam-$v-$target.tar.gz"
install -m 755 "roam-$v-$target/roam" ~/.local/bin/roam
```

Install Syncthing with your package manager on Linux
(`apt install syncthing`, `dnf install syncthing`, …) and start it:
`systemctl --user enable --now syncthing`.

### From source

Needs a recent stable Rust (edition 2024):

```sh
cargo install --locked --git https://github.com/aminehmida/roam roam-cli
```

### Then, on every machine

```sh
roam setup                                 # find Syncthing, name this machine,
                                           # install the background service
echo 'eval "$(roam hook zsh)"' >> ~/.zshrc # bash: roam hook bash, in ~/.bashrc
roam doctor                                # check everything is in place
```

On Linux the background service is a systemd user unit, so it runs while you
are logged in. To keep it running after you log out (a desktop you reach over
SSH, say): `loginctl enable-linger`. Without a systemd user session (most
containers, WSL without systemd), `roam setup` says so: run `roam daemon`
under your own supervisor.

To upgrade with Homebrew, upgrade, then restart the service so it runs the
new binary:

```sh
brew upgrade roam
launchctl kickstart -k gui/$(id -u)/dev.roam.daemon   # macOS
systemctl --user restart dev.roam.daemon              # Linux
```

## Quick start

The full walk-through is in
[DESIGN.md, Appendix A](DESIGN.md#appendix-a-a-full-session).

Make a folder a context with its own logins, and choose where it lives:

```sh
cd ~/src/mytool
roam init                          # repo: .roam/ goes to .git/info/exclude
roam use gh --inherit config.yml   # own gh login, default settings
roam use claude                    # own Claude account
roam share desktop                 # also live on the desktop
roam login gh                      # gh auth login, saved for this folder
```

Or take over an existing setup (mise or direnv variables, git `includeIf`,
Syncthing folders):

```sh
roam adopt ~/src/acme
```

Every day:

```sh
roam which glab                    # which profile applies here, and why
roam status                        # is this folder in sync with the others?
roam handoff                       # send everything now before closing the lid
roam resume                        # on the other machine: pick up an agent session
roam conflicts                     # review what "latest wins" replaced
roam doctor                        # health table across machines
```

## How it relates to Syncthing

[Syncthing](https://syncthing.net) moves the files; roam does not replace it
and has no sync engine of its own. roam:

- attaches to the Syncthing you already run and controls it over its REST API,
  using the address and API key from Syncthing's `config.xml`
  (`ROAM_SYNCTHING_URL`, `ROAM_SYNCTHING_API_KEY` and `ROAM_SYNCTHING_CONFIG`
  override them). Syncthing is never embedded;
- decides which folders are shared with which machines, and writes their
  ignore files and folder options, from its own configuration in `~/.roam/`.
  Each machine reconciles only its own Syncthing, so roam needs no SSH or
  remote access;
- reads Syncthing's completion and events to tell you when a machine is
  behind, and resolves Syncthing's `*.sync-conflict-*` files (latest wins, the
  other version is kept);
- never deletes your files: `unshare` and `exclude` only stop syncing.

Traffic goes over Syncthing's own encrypted device-to-device protocol. A
managed mode, where roam runs the `syncthing` binary itself, and pairing
commands (`pair`, `join`, `accept`) are planned for v0.2.

## Development

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# against a real Syncthing (needs `syncthing` on PATH; uses a temp home):
cargo test -p roam-syncthing --test real_syncthing -- --ignored --nocapture
```

CI runs the first three on macOS (arm64) and Linux. The end-to-end tests run
three Linux machines in Docker: `e2e/run.sh` (see [e2e/README.md](e2e/README.md)).
Pushing a `v*` tag builds the release and the Homebrew formula; see
[packaging/homebrew/README.md](packaging/homebrew/README.md).

## License

Licensed under either of [MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE),
at your option.
