//! `roam`: the command-line interface (DESIGN.md §18, Appendix A).
//!
//! The commands that run constantly (`hook-env`, `statusline`,
//! `agent-hook`) are dispatched first and touch nothing they don't need.

/// `println!` for people: roam's symbols as emoji where the terminal shows
/// them ([`glyphs`]). Output read by programs keeps `println!`.
macro_rules! say {
    ($($arg:tt)*) => {
        println!("{}", $crate::glyphs::pretty(&format!($($arg)*)))
    };
}

/// [`say!`] on standard error.
macro_rules! esay {
    ($($arg:tt)*) => {
        eprintln!("{}", $crate::glyphs::pretty(&format!($($arg)*)))
    };
}

mod args;
mod cmd;
mod glyphs;
mod help;
mod link;
mod os;
mod style;
mod transport;
mod util;

use args::Args;
use std::ffi::OsString;
use util::{Fail, Result, usage};

const VERSION: &str = env!("CARGO_PKG_VERSION");

const HELP: &str = "\
roam: move folders between your machines with their logins, tools and agent sessions

Usage: roam <command> [options]

Every day
  status                       this folder's sync state (every folder, outside one)
  which <tool>                 which profile a tool uses here, and why
  resume [id] [--agent A] [-n N]
                               pick up an agent session from any machine
  handoff [--timeout S]        send everything now and confirm the others have it
  conflicts [--all]            files changed on two machines: check what was kept
  conflicts diff <n>           compare the two versions
  conflicts done <n>           the version in place is right: close it
  conflicts take <n> --saved|--current
                               keep the saved version, or the one in place
  log [-n N]                   what roam did recently

Set up a folder
  init                         make this folder a context
  use <tool> [--inherit F…] [--home P] [--profile N]
                               its own login and settings for a tool
  unuse <tool>                 back to your usual config for that tool
  login <tool> [args…]         log in with this folder's profile
  share <machine>              also sync this folder with a machine
  unshare <machine>            stop syncing with a machine (it keeps its copy)
  exclude <path>               keep a path on each machine: it stops syncing
  adopt <dir> [--yes]          take over a hand-made setup (mise, direnv, includeIf, Syncthing)

Look around
  ls                           every context, its profiles and machines
  env [--export]               the variables roam sets here
  doctor [--fix] [--json]      health of every machine, and how to fix it
  run [--as tool=profile…] <tool> [args…]
                               run a tool with this folder's profiles
  exec -- <cmd> [args…]        run any command with this folder's profiles

This machine
  setup [--yes] [--name N]     Syncthing, name, background service, shell hook
  adapter new <tool>           describe another tool: ~/.roam/adapters/<tool>.toml
  adapter check [tool|file]    validate adapters
  adapter ls                   list adapters
  hook <zsh|bash|fish>         the shell hook: eval \"$(roam hook zsh)\"
  statusline                   Claude Code status line (reads its JSON on stdin)
  agent-hook <agent> <event>   agent hooks (Claude Code: session-start, user-prompt-submit)
  daemon                       run the background service in the foreground
  --version                    print the version

roam <command> -h, or roam help <command>: what it does, its options, examples
";

fn main() {
    let mut raw: Vec<OsString> = std::env::args_os().skip(1).collect();
    let command = if raw.is_empty() {
        String::new()
    } else {
        raw.remove(0).to_string_lossy().into_owned()
    };

    quiet_broken_pipe(&command);

    // Hot paths first: nothing else is set up for them.
    let code = match command.as_str() {
        "hook-env" => cmd::shell::hook_env(Args::new(raw)),
        "statusline" => cmd::agents::statusline(),
        "agent-hook" => cmd::agents::agent_hook(Args::new(raw)),
        _ => run(&command, Args::new(raw)).map(|()| 0),
    };
    match code {
        Ok(code) => std::process::exit(code),
        Err(Fail { msg, code }) => {
            if !msg.is_empty() {
                esay!("✗ {msg}");
            }
            if code == util::USAGE {
                esay!("  (roam help)");
            }
            std::process::exit(code);
        }
    }
}

/// End quietly when the reader goes away (`roam conflicts diff 3 | head`),
/// as Unix tools do: Rust ignores SIGPIPE, and the next print panicked
/// with "Broken pipe". Not the daemon: a client that hangs up must cost it
/// one failed write, not its life.
fn quiet_broken_pipe(command: &str) {
    if command != "daemon" {
        // SAFETY: first thing in `main`, before any thread exists; it only
        // sets the disposition of one signal back to the default.
        unsafe {
            libc::signal(libc::SIGPIPE, libc::SIG_DFL);
        }
    }
}

/// The usage lines of `HELP` for one command (with their continuation
/// lines), or `None` for a command it does not list.
fn command_help(command: &str) -> Option<String> {
    let mut out = String::new();
    let mut taking = false;
    for line in HELP.lines() {
        let Some(entry) = line.strip_prefix("  ") else {
            taking = false;
            continue;
        };
        if entry.starts_with(' ') {
            // A wrapped description belongs to the entry above it.
            if taking {
                // Shifted like the entry, which gains "roam ".
                out.push_str("     ");
                out.push_str(line);
                out.push('\n');
            }
            continue;
        }
        let name = entry.split_whitespace().next().unwrap_or_default();
        taking = name == command;
        if taking {
            out.push_str("  roam ");
            out.push_str(entry);
            out.push('\n');
        }
    }
    (!out.is_empty()).then(|| format!("Usage:\n{out}"))
}

/// A command's page ([`help::page`]), or its usage lines from `HELP`.
fn help_text(command: &str) -> Option<String> {
    help::page(command)
        .map(str::to_string)
        .or_else(|| command_help(command))
}

/// `-h` / `--help` after a command. For `run` and `exec` only right after
/// the command: what follows belongs to the program they start.
fn wants_help(command: &str, args: &mut Args) -> bool {
    const HELP_FLAGS: &[&str] = &["-h", "--help"];
    match command {
        "run" | "exec" => args.first_is(HELP_FLAGS),
        _ => args.flag(HELP_FLAGS),
    }
}

fn run(command: &str, mut args: Args) -> Result {
    match command {
        "" | "help" | "-h" | "--help" => {
            match args.next().and_then(|c| help_text(&c)) {
                // Through `pretty`, so legends match what the output shows.
                Some(text) => print!("{}", glyphs::pretty(&text)),
                None => print!("{}", glyphs::pretty(HELP)),
            }
            Ok(())
        }
        _ if wants_help(command, &mut args) => match help_text(command) {
            Some(text) => {
                print!("{}", glyphs::pretty(&text));
                Ok(())
            }
            None => Err(usage(format!("unknown command {command:?}"))),
        },
        "--version" | "-V" | "version" => {
            println!("roam {VERSION}");
            Ok(())
        }
        "setup" => cmd::setup::setup(args),
        "pair" | "join" | "accept" => Err(Fail {
            msg: format!(
                "roam {command} comes in v0.2. For now, pair the machines in Syncthing, \
                 then run roam setup on each"
            ),
            code: 1,
        }),
        "init" => cmd::context::init(args),
        "adopt" => cmd::context::adopt(args),
        "use" => cmd::context::use_tool(args),
        "unuse" => cmd::context::unuse_tool(args),
        "share" => cmd::context::share(args),
        "unshare" => cmd::context::unshare(args),
        "exclude" => cmd::context::exclude(args),
        "login" => cmd::shell::login(args),
        "which" => cmd::shell::which(args),
        "env" => cmd::shell::env(args),
        "run" => cmd::shell::run(args),
        "exec" => cmd::shell::exec(args),
        "hook" => cmd::shell::hook(args),
        "status" => cmd::sync::status(args),
        "ls" => cmd::sync::ls(args),
        "log" => cmd::sync::log(args),
        "handoff" => cmd::sync::handoff(args),
        "resume" => cmd::agents::resume(args),
        "conflicts" => cmd::conflicts::conflicts(args),
        "doctor" => cmd::doctor::doctor(args),
        "adapter" => cmd::adapter::adapter(args),
        "daemon" => cmd::daemon::daemon(args),
        other => Err(usage(format!("unknown command {other:?}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_command_has_its_own_help() {
        assert_eq!(
            command_help("status").unwrap(),
            "Usage:\n  roam status                       this folder's sync state (every folder, outside one)\n"
        );
        // Every form of a command, and wrapped descriptions.
        let conflicts = command_help("conflicts").unwrap();
        assert_eq!(conflicts.lines().count(), 6, "{conflicts}");
        assert!(conflicts.contains("roam conflicts take <n> --saved|--current"));
        let run = command_help("run").unwrap();
        assert!(run.contains("roam run [--as tool=profile…]"));
        let wrapped = run.lines().nth(2).unwrap();
        assert_eq!(
            wrapped.trim_start(),
            "run a tool with this folder's profiles"
        );
        assert_eq!(
            wrapped.len() - wrapped.trim_start().len(),
            command_help("unuse")
                .unwrap()
                .lines()
                .nth(1)
                .unwrap()
                .find("back to")
                .unwrap(),
            "{run}"
        );
        assert!(!run.contains("exec"));
        assert_eq!(command_help("nope"), None);
    }

    /// `-h` shows a command's page when it has one, its usage lines when
    /// not: every command with a page also has an entry in `HELP`.
    #[test]
    fn a_page_where_there_is_one() {
        let using = help_text("use").unwrap();
        assert!(using.contains("Give this folder its own login"), "{using}");
        assert!(
            help_text("statusline")
                .unwrap()
                .starts_with("Usage:\n  roam statusline")
        );
        for command in help::commands() {
            assert!(command_help(command).is_some(), "{command}: not in HELP");
        }
        assert_eq!(help_text("nope"), None);
    }

    fn args(items: &[&str]) -> Args {
        Args::new(items.iter().map(OsString::from).collect())
    }

    #[test]
    fn help_flags_after_a_command() {
        for (command, items, wanted) in [
            ("status", &["--help"][..], true),
            ("resume", &["-h"], true),
            ("conflicts", &["diff", "--help"], true),
            ("doctor", &["--fix"], false),
            // `run` and `exec` hand later arguments to the program.
            ("run", &["--help"], true),
            ("run", &["claude", "--help"], false),
            ("exec", &["--", "ls", "-h"], false),
            // Not before `--` either.
            ("status", &["--", "--help"], false),
        ] {
            assert_eq!(
                wants_help(command, &mut args(items)),
                wanted,
                "{command} {items:?}"
            );
        }
    }
}
