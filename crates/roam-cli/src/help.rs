//! `roam <command> -h` and `roam help <command>`: a page per command that
//! says what it does, why you'd use it, what each option means and how it
//! looks in use. Commands without a page show their usage lines from the
//! main help.

/// The page of `command`, if it has one.
pub fn page(command: &str) -> Option<&'static str> {
    PAGES
        .iter()
        .find(|(names, _)| names.split('|').any(|n| n == command))
        .map(|(_, text)| *text)
}

/// Every command with a page, for the tests.
#[cfg(test)]
pub fn commands() -> impl Iterator<Item = &'static str> {
    PAGES.iter().flat_map(|(names, _)| names.split('|'))
}

const PAGES: &[(&str, &str)] = &[
    (
        "setup",
        "\
roam setup [--yes] [--name N]

Set up this machine: find Syncthing, give the machine a name, add it and
its Syncthing peers to roam, install the background service, offer the
Claude Code hooks, and print the line for your shell's rc file.

Run it once per machine, after pairing the machines in Syncthing.

Options
  --name N    this machine's name (default: asked, or its Syncthing name)
  --yes, -y   take every default without asking

Examples
  roam setup
  roam setup --name laptop --yes
",
    ),
    (
        "init",
        "\
roam init

Make the current folder a context: a folder roam knows, with its own
tools and logins (roam use) and, once shared, synced to your other
machines (roam share). It starts on this machine only.

It writes .roam/roam.toml and keeps .roam/ out of git (.git/info/exclude),
so nothing roam writes is committed.

Examples
  cd ~/src/acme && roam init
  roam use gh            then give it its own GitHub login
  roam share mini        and sync it with the mini
",
    ),
    (
        "adopt",
        "\
roam adopt <dir> [--yes]

Turn a folder you already set up by hand into a context: roam reads its
mise or direnv environment (GH_CONFIG_DIR=…, AWS_CONFIG_FILE=…), git
includeIf rules and symlinks, and declares the same tools, so they keep
working the same way.

It never edits or removes your old wiring: it lists the lines that are now
redundant, for you to delete when you're happy. A folder Syncthing already
syncs on its own is reported and left alone.

Options
  --yes, -y   adopt without asking

Examples
  roam adopt ~/src/acme
  roam adopt . --yes
",
    ),
    (
        "use",
        "\
roam use <tool> [--inherit FILE…] [--home PATH] [--profile NAME]

Give this folder its own login and settings for a tool (gh, aws, claude,
codex, git, glab, kubectl, argocd, helm, …). In here the tool uses them
instead of your usual config; everywhere else nothing changes.

So a work folder can use your work GitHub, AWS or Claude account and a
personal one yours, with no switching by hand. Settings sync to your other
machines; logins (tokens) never do: run roam login <tool> once on each.

Options
  --inherit FILE…   share these files with your usual config, so only the
                    login differs: same aliases, own account
  --home PATH       keep the settings at PATH inside this folder instead of
                    .roam/<tool>, e.g. a .config/gh you already have
  --profile NAME    use a shared profile, ~/.roam/profiles/<tool>/NAME, so
                    several folders share one login (not with --home)

Examples
  roam use gh                          own GitHub login here
  roam use gh --inherit config.yml     own login, your usual gh settings
  roam use claude                      own Claude account and sessions
  roam use aws --home .config/aws      keep the existing .config/aws
  roam use gh --profile oss            the \"oss\" login, shared by folders

Known tools: roam adapter ls. Another tool: roam adapter new <tool> first.
Undo: roam unuse <tool>. Saved in .roam/roam.toml under [tools]; in ~ it
sets the defaults for every folder.
",
    ),
    (
        "unuse",
        "\
roam unuse <tool>

Stop giving this folder its own profile for a tool: the tool goes back to
the profile of the folder around it, or your usual config.

The profile's folder stays where it is, with any login in it, so roam use
<tool> brings it back. An empty one that roam made is removed.

Example
  roam unuse gh
",
    ),
    (
        "login",
        "\
roam login <tool> [--yes] [args…]

Log in to a tool with this folder's profile: runs the tool's own login
(gh auth login, claude auth login, aws configure, …) pointed at it.
Arguments after the tool go to its login, such as the server to log in
to; put -- before them if one is -y or --yes. roam saves them in the
folder's roam.toml, so next time, on any machine, roam login <tool> alone
is enough.

Logins never sync between machines, so run it once on each machine for
each folder with its own profile. roam doctor shows where one is missing.
Over SSH on a Mac the keychain is locked: roam offers to unlock it first.

Options
  --yes, -y   unlock the keychain without asking

Examples
  roam login gh
  roam login aws
  roam login argocd argocd.example.com --sso --grpc-web
",
    ),
    (
        "run",
        "\
roam run [--as TOOL=PROFILE…] <tool> [args…]

Run a tool with this folder's profiles, whatever your shell has set. The
shell hook already does this in an interactive shell; run is for scripts,
other programs and one-off overrides.

Options (only before the tool: what follows is the tool's)
  --as TOOL=PROFILE   use another profile for this run: default (your
                      usual config) or a shared profile's name; repeatable

Examples
  roam run gh pr list
  roam run --as gh=default gh auth status     your usual login, here
  roam run --as glab=personal glab mr list
",
    ),
    (
        "exec",
        "\
roam exec -- <command> [args…]

Run any command with this folder's profiles in its environment: every
tool it starts (gh, aws, git, …) uses this folder's logins.

Examples
  roam exec -- make deploy
  roam exec -- sh -c 'gh auth status && aws sts get-caller-identity'
",
    ),
    (
        "share",
        "\
roam share <machine>

Sync this folder with another machine as well. roam on each machine sets
up the sync; the first copy can take a while for a large folder (roam
status shows it).

Rebuildable folders (node_modules, .venv, .terraform, …) don't sync:
each machine rebuilds them. To keep anything else out: roam exclude.

Examples
  roam share mini
  roam status            follow the first sync
",
    ),
    (
        "unshare",
        "\
roam unshare <machine>

Stop syncing this folder with a machine. Nothing is deleted: the machine
keeps its copy as it is, it just stops changing.

Example
  roam unshare mini
",
    ),
    (
        "exclude",
        "\
roam exclude <path>

Keep a path in this folder on each machine: it stops syncing, and each
machine keeps its own copy. For big or machine-specific things: a vendor
folder you can rebuild, a nested repo you clone separately, scratch files.

Examples
  roam exclude scratch
  roam exclude backend/vendor
",
    ),
    (
        "status",
        "\
roam status

In a synced folder: the folder, where it is and who it is shared with,
then whether each machine has the same files or what is on its way.
Elsewhere: a table of every folder on every machine.

  acme  ~/src/acme · shared with mini
    ✓ in sync with mini

What the lines mean
  ✓ in sync with mini            nothing pending either way
  ⇣ 3 files from mini            still arriving here
  ⇡ 3 files to mini              mini still needs them from here
  ⟳ checking for changes         Syncthing is scanning; nothing known yet
  ✓ mini handed off at 18:02     mini is off, and sent everything first
  ⚠ mini disconnected …          mini is off without a handoff: it may
                                 have newer work; open it first
  ✗ … Syncthing stopped …        syncing stopped, with the reason
",
    ),
    (
        "which",
        "\
roam which <tool>

Which login and settings a tool uses in this folder, and why: roam looks
at this folder, then each folder around it, nearest first; the first that
gives the tool a profile wins, else the tool uses your usual config.

Example
  $ roam which gh
  gh → acme's profile (~/src/acme/.roam/gh)
    api   - no gh profile
    acme  ✓ sets its own   ← used
    ~     your usual config
",
    ),
    (
        "log",
        "\
roam log [-n N]

What roam did on this machine, newest first, under day headings: hand-
offs, conflicts it settled, machines coming and going, git waits. Quick
restarts and reconnects are folded into one line; the file keeps them all
(~/.roam/local/events.jsonl).

Options
  -n N   how many events to read (default 20)

Example
  roam log -n 100
",
    ),
    (
        "ls",
        "\
roam ls

Every context on this machine: its path, the machines it is on, the tools
with a profile of their own there, and what stays on each machine. The
first row, ~ (defaults), is what applies outside any context.

Columns
  on                     the machines it syncs with; \"with acme\" for a
                         context inside another
  own profiles           tools with their own login here; gh (oss) is the
                         shared oss profile
  kept on each machine   paths excluded from sync (roam exclude)
",
    ),
    (
        "env",
        "\
roam env [--export]

The environment variables roam sets in this folder, one per tool with a
profile here (GH_CONFIG_DIR=…). The shell hook sets them as you cd; this
shows them, or prints them for a script.

Options
  --export   as export lines for sh: eval \"$(roam env --export)\"
",
    ),
    (
        "handoff",
        "\
roam handoff [--timeout SECONDS]

Send everything now and wait until the other machines confirm they have
it: run it before closing the lid or switching machines, and you can pick
up on the other one exactly where you left off. roam does the same on its
own when the machine goes to sleep.

Options
  --timeout SECONDS   how long to wait for the others (default 20)

Example
  roam handoff && pmset sleepnow
",
    ),
    (
        "resume",
        "\
roam resume [id] [--agent AGENT] [-n N]

Pick up an agent session (Claude Code, Codex) started on any of your
machines: lists the recent ones with where and when, or resumes the one
you name, in its folder.

Options
  id              a session's id, or the start of it
  --agent AGENT   only this agent's sessions (claude, codex)
  -n N            how many to list (default 15)

Examples
  roam resume
  roam resume 3c66d6c4
",
    ),
    (
        "conflicts",
        "\
roam conflicts [--all]
roam conflicts diff <n>
roam conflicts done <n>
roam conflicts take <n> --saved|--current|--mine|--theirs

A conflict: a file changed on two machines before they synced. roam keeps
the newer version in place and saves the other in ~/.roam/conflicts, so
nothing is lost; this is where you check it was the right one.

Commands
  (none)     the open conflicts; --all adds the settled ones
  diff <n>   what differs between the two versions
  done <n>   the version in place is right: close it
  take <n>   keep the saved version (--saved) or the one in place
             (--current), or say it by whose it is (--mine, --theirs)

Example
  roam conflicts diff 3 && roam conflicts done 3
",
    ),
    (
        "doctor",
        "\
roam doctor [--fix] [--json]

A health table of every machine: Syncthing, the service, the shell hook,
sleep settings, each folder's logins and tool versions. Each problem comes
with the command that fixes it, on the machine it is on.

Options
  --fix    repair this machine (service, ignore files, git include, mise
           tools) and print the commands for the others. It never logs
           in, touches secrets or edits your shell config
  --json   the same, for scripts
",
    ),
];

#[cfg(test)]
mod tests {
    use super::*;

    /// Every page starts with its usage, says what the command does, and
    /// shows it in use; options it lists are explained.
    #[test]
    fn every_page_has_a_usage_line_and_an_example() {
        for (names, text) in PAGES {
            let first = names.split('|').next().unwrap();
            assert!(
                text.starts_with(&format!("roam {first}")),
                "{first}: {text}"
            );
            let explained = ["Example", "What the lines mean", "Options", "Columns"]
                .iter()
                .any(|h| text.contains(h));
            assert!(explained, "{first}: no example or options");
            assert!(
                text.lines().all(|l| l.chars().count() <= 76),
                "{first}: a line over 76 columns"
            );
        }
        assert!(page("use").unwrap().contains("--inherit FILE…"));
        assert_eq!(page("nope"), None);
    }
}
