//! Shared helpers: errors, output, prompts, paths and the daemon client.

use roam_core::Layout;
use roam_daemon::client::{Client, ClientError};
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

/// A command failure: the message printed after `✗`, and the exit code.
#[derive(Debug)]
pub struct Fail {
    pub msg: String,
    pub code: i32,
}

/// Any library error becomes a failure with its own message.
impl<E: std::error::Error> From<E> for Fail {
    fn from(e: E) -> Fail {
        Fail {
            msg: e.to_string(),
            code: 1,
        }
    }
}

/// Display only: `Fail` must not implement `Error`, or the blanket `From`
/// above would overlap with `From<T> for T`.
impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.msg)
    }
}

pub type Result<T = ()> = std::result::Result<T, Fail>;

pub fn fail(msg: impl Into<String>) -> Fail {
    Fail {
        msg: msg.into(),
        code: 1,
    }
}

/// Exit code for a command used the wrong way.
pub const USAGE: i32 = 2;

pub fn usage(msg: impl Into<String>) -> Fail {
    Fail {
        msg: msg.into(),
        code: USAGE,
    }
}

/// What every command that needs the daemon says when it is not there.
pub const DAEMON_DOWN: &str = "daemon not running: roam setup, or roam daemon";

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

pub fn layout() -> Result<Layout> {
    Ok(Layout::from_env()?)
}

/// The working directory, as the OS reports it (symlinks resolved).
pub fn cwd() -> Result<PathBuf> {
    std::env::current_dir().map_err(|e| fail(format!("current directory: {e}")))
}

/// `~/src/acme` for a path under `home`.
pub fn tilde(path: &Path, home: &Path) -> String {
    match path.strip_prefix(home) {
        Ok(rel) if rel.as_os_str().is_empty() => "~".to_string(),
        Ok(rel) => format!("~/{}", rel.display()),
        Err(_) => path.display().to_string(),
    }
}

/// A path for display: relative to `base` when inside it, else `~`-form.
pub fn short(path: &Path, base: &Path, home: &Path) -> String {
    match path.strip_prefix(base) {
        Ok(rel) if !rel.as_os_str().is_empty() => rel.display().to_string(),
        _ => tilde(path, home),
    }
}

pub fn plural(n: u64, noun: &str) -> String {
    if n == 1 {
        format!("1 {noun}")
    } else {
        format!("{n} {noun}s")
    }
}

/// When `at` was, the same way everywhere: `16:53`, `yesterday 16:19`,
/// `Mon 16:19`, `26 Oct 13:32` ([`roam_daemon::when`]).
pub fn when(at: i64) -> String {
    roam_daemon::local_when(at)
}

// ------------------------------------------------------------------ prompts

/// Ask a yes/no question, default yes. `--yes` answers it. Without a
/// terminal and without `--yes`, the answer is no.
pub fn confirm(question: &str, yes: bool) -> bool {
    if yes {
        // Prompts keep a plain `?`: as ❓ they read as "unknown".
        println!("? {question} [Y/n] y");
        return true;
    }
    if !std::io::stdin().is_terminal() {
        println!("? {question} [Y/n] n (no terminal: run again with --yes)");
        return false;
    }
    print!("? {question} [Y/n] ");
    let _ = std::io::stdout().flush();
    let answer = read_line().unwrap_or_default();
    let answer = answer.trim().to_ascii_lowercase();
    answer.is_empty() || answer == "y" || answer == "yes"
}

/// Ask for a value with a default. `--yes` takes the default.
pub fn ask(question: &str, default: &str, yes: bool) -> String {
    if yes || !std::io::stdin().is_terminal() {
        println!("? {question} [{default}]: {default}");
        return default.to_string();
    }
    print!("? {question} [{default}]: ");
    let _ = std::io::stdout().flush();
    let answer = read_line().unwrap_or_default();
    let answer = answer.trim();
    if answer.is_empty() {
        default.to_string()
    } else {
        answer.to_string()
    }
}

pub fn read_line() -> Option<String> {
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line).ok()?;
    Some(line)
}

pub fn read_stdin() -> String {
    use std::io::Read;
    let mut text = String::new();
    let _ = std::io::stdin().read_to_string(&mut text);
    text
}

// ------------------------------------------------------------- the binary

/// How hooks and the service call roam: the `roam` found on `PATH` when it
/// is this binary (a stable path such as `/opt/homebrew/bin/roam`, which
/// survives upgrades), else this executable's own path.
pub fn roam_exe() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("roam"));
    let real = exe.canonicalize().unwrap_or_else(|_| exe.clone());
    if let Some(stable) = homebrew_link(&real) {
        return stable;
    }
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            let candidate = dir.join("roam");
            if candidate.is_absolute()
                && candidate
                    .canonicalize()
                    .is_ok_and(|resolved| resolved == real)
            {
                return candidate;
            }
        }
    }
    real
}

/// For a binary inside a Homebrew Cellar (`<prefix>/Cellar/roam/<version>/bin/roam`),
/// the link that survives upgrades: `<prefix>/bin/roam`, when it exists
/// and points at a roam binary.
pub fn homebrew_link(real: &Path) -> Option<PathBuf> {
    let text = real.to_str()?;
    let (prefix, rest) = text.split_once("/Cellar/")?;
    let name = real.file_name()?;
    // `rest` is `<formula>/<version>/bin/<name>`.
    if !rest.ends_with(&format!("/bin/{}", name.to_string_lossy())) {
        return None;
    }
    let link = Path::new(prefix).join("bin").join(name);
    let resolved = link.canonicalize().ok()?;
    resolved
        .to_str()
        .is_some_and(|r| r.contains("/Cellar/"))
        .then_some(link)
}

/// What the shell hook calls: plain `roam` when `PATH` finds this binary.
pub fn roam_bin_for_shell() -> String {
    let exe = roam_exe();
    let on_path = std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join("roam") == exe));
    if on_path {
        "roam".to_string()
    } else {
        exe.display().to_string()
    }
}

/// Replace this process with `program`. Only returns on failure.
pub fn exec(mut command: std::process::Command, what: &str) -> Fail {
    use std::os::unix::process::CommandExt;
    let error = command.exec();
    let code = if error.kind() == std::io::ErrorKind::NotFound {
        127
    } else {
        126
    };
    Fail {
        msg: format!("{what}: {error}"),
        code,
    }
}

// ------------------------------------------------------------- the daemon

/// A client, or the clear message when the daemon is not running.
pub fn daemon(layout: &Layout) -> Result<Client> {
    match Client::connect(layout) {
        Ok(client) => Ok(client),
        Err(ClientError::NotRunning) => Err(fail(DAEMON_DOWN)),
        Err(e) => Err(fail(format!("{e} ({DAEMON_DOWN})"))),
    }
}

/// Turn a client error into a failure, with the daemon hint when needed.
pub fn client_fail(e: ClientError) -> Fail {
    match e {
        ClientError::NotRunning => fail(DAEMON_DOWN),
        other => fail(other.to_string()),
    }
}

/// Ask a running daemon to reconcile now. Says so when there is none: the
/// change is saved and applies when the daemon runs.
pub fn nudge_daemon(layout: &Layout) {
    match Client::connect(layout) {
        Ok(mut client) => match client.reconcile() {
            Ok(summary) => {
                for action in &summary.actions {
                    say!("✓ {action}");
                }
                if let Some(error) = summary.error {
                    say!("⚠ not applied yet: {error}");
                }
            }
            Err(e) => say!("⚠ the daemon did not apply it yet: {e}"),
        },
        Err(_) => say!("⚠ {DAEMON_DOWN} (the change is saved and applies when it runs)"),
    }
}
