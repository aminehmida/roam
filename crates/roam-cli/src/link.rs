//! `roam_agents::DaemonLink` over the daemon's socket, for the agent hooks
//! and the status line. Every call gives up within a second (a requested
//! mise install within a few): a hook must never hold up the agent, so any
//! problem is a `LinkError` and the hook lets the user through.

use roam_agents::link::{
    DaemonLink, Freshness, LinkError, MiseInstall, SessionCheck, SessionRef, StalePeer,
};
use roam_core::Layout;
use roam_daemon::api::{self, FreshnessSummary, Level, SessionState};
use roam_daemon::client::Client;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const CONNECT: Duration = Duration::from_millis(300);
pub const REQUEST: Duration = Duration::from_millis(800);
/// How long session start waits for a mise install it asked for.
pub const MISE_WAIT: Duration = Duration::from_secs(3);

pub struct SocketLink {
    socket: PathBuf,
}

impl SocketLink {
    pub fn new(layout: &Layout) -> SocketLink {
        SocketLink {
            socket: layout.socket(),
        }
    }

    fn client(&self) -> Result<Client, LinkError> {
        Client::connect_to(&self.socket, CONNECT).map_err(|e| LinkError(e.to_string()))
    }
}

fn link_err(e: impl std::fmt::Display) -> LinkError {
    LinkError(e.to_string())
}

/// The agent's process: the hook's parent, or the parent's parent when the
/// agent ran the hook through a shell that is about to exit.
pub fn agent_pid() -> u32 {
    let parent = std::os::unix::process::parent_id();
    match ps(parent) {
        Some((grandparent, command)) if is_shell(&command) && grandparent > 1 => grandparent,
        _ => parent,
    }
}

fn is_shell(command: &str) -> bool {
    let name = command.rsplit('/').next().unwrap_or(command);
    let name = name.trim_start_matches('-');
    matches!(name, "sh" | "bash" | "zsh" | "dash" | "fish")
}

/// `(ppid, command)` of a process, from `ps`.
fn ps(pid: u32) -> Option<(u32, String)> {
    // `/bin/ps` on macOS; some Linux systems only have `/usr/bin/ps`.
    let program = ["/bin/ps", "/usr/bin/ps"]
        .into_iter()
        .find(|p| Path::new(p).exists())
        .unwrap_or("ps");
    let out = std::process::Command::new(program)
        .args(["-o", "ppid=", "-o", "comm=", "-p", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.trim();
    let (ppid, command) = line.split_once(char::is_whitespace)?;
    Some((ppid.trim().parse().ok()?, command.trim().to_string()))
}

impl DaemonLink for SocketLink {
    fn register_session(&self, session: &SessionRef) -> Result<(), LinkError> {
        let mut client = self.client()?;
        let Some(transcript) = &session.transcript else {
            // Nothing to watch; still prove the daemon is there.
            return client
                .request_with_timeout(&roam_daemon::api::Request::Ping, REQUEST)
                .map(|_| ())
                .map_err(link_err);
        };
        let request = roam_daemon::api::Request::SessionWatch {
            agent: session.agent.clone(),
            session_id: session.session_id.clone(),
            transcript: transcript.clone(),
            pid: agent_pid(),
            notify: false,
        };
        client
            .request_with_timeout(&request, REQUEST)
            .map(|_| ())
            .map_err(link_err)
    }

    fn check_session(&self, session: &SessionRef) -> Result<SessionCheck, LinkError> {
        let mut client = self.client()?;
        let request = roam_daemon::api::Request::SessionCheck {
            session_id: session.session_id.clone(),
        };
        match client
            .request_with_timeout(&request, REQUEST)
            .map_err(link_err)?
        {
            roam_daemon::api::Response::Session(SessionState::Stale { machine, at, .. }) => {
                Ok(SessionCheck::Continued { machine, at })
            }
            roam_daemon::api::Response::Session(_) => Ok(SessionCheck::Current),
            _ => Err(LinkError("unexpected answer".into())),
        }
    }

    fn freshness(&self, dir: &Path) -> Result<Freshness, LinkError> {
        self.query(dir).map(|(_, fresh)| fresh)
    }

    /// Trust and install the mise tools of `dir` through the daemon's
    /// queue, waiting at most [`MISE_WAIT`] so the session starts with its
    /// tools in place when the install is quick. Finished means nothing is
    /// missing any more. Still running (queued, behind another install, or
    /// past the wait, where it carries on in the daemon) has no tool count
    /// to report, so the hook stays quiet rather than guess.
    fn request_mise_install(&self, dir: &Path) -> Result<MiseInstall, LinkError> {
        let mut client = self.client()?;
        match client
            .mise_install(dir, false, MISE_WAIT)
            .map_err(link_err)?
        {
            api::MiseInstall::NotInContext
            | api::MiseInstall::NoConfig
            | api::MiseInstall::UpToDate
            | api::MiseInstall::Installed { .. } => Ok(MiseInstall::UpToDate),
            api::MiseInstall::Queued | api::MiseInstall::InProgress => {
                Err(LinkError("mise install still running".into()))
            }
            api::MiseInstall::Failed { error } => Err(LinkError(error)),
        }
    }
}

impl SocketLink {
    /// The daemon's summary for `dir`, and the same as `Freshness`.
    pub fn query(&self, dir: &Path) -> Result<(FreshnessSummary, Freshness), LinkError> {
        let mut client = self.client()?;
        let request = roam_daemon::api::Request::Freshness {
            dir: Some(dir.to_path_buf()),
        };
        let summary = match client
            .request_with_timeout(&request, REQUEST)
            .map_err(link_err)?
        {
            roam_daemon::api::Response::Freshness(summary) => summary,
            _ => return Err(LinkError("unexpected answer".into())),
        };
        let fresh = freshness_of(&summary);
        Ok((summary, fresh))
    }
}

/// What the status line shows while the sync state is not known yet.
pub const UNKNOWN_SHORT: &str = "⇅ ?";
/// What the shell hook says then, after the folder name.
pub const UNKNOWN_LINE: &str =
    "sync state unknown yet (the daemon is starting or Syncthing hasn't answered)";

/// The daemon's summary as `roam_agents` reads it. `receiving` is the
/// daemon's count, which stays at one or more while a folder is still
/// pulling: the session-start hook waits on it.
pub fn freshness_of(summary: &FreshnessSummary) -> Freshness {
    Freshness {
        synced: !matches!(summary.level, Level::None),
        receiving: summary.receiving,
        sending: summary.sending,
        stale: summary.stale.as_ref().map(|peer| StalePeer {
            machine: peer.machine.clone(),
            // Unknown: the status line then shows the daemon's own text.
            since: peer.at.unwrap_or(summary.as_of),
        }),
        conflicts: summary.conflicts,
        line: summary.line.clone(),
    }
}

/// The daemon doesn't know this folder's state yet: it hasn't read the
/// transport (`Unknown`), or hasn't worked out its folders at all, so a
/// synced folder looks like none (`None` with no data read yet). Callers
/// check they are in a sync root before trusting the second case.
pub fn unknown_yet(summary: &FreshnessSummary) -> bool {
    summary.level == Level::Unknown || (summary.level == Level::None && summary.as_of == 0)
}

/// The status line for `dir`. `in_sync_root` is asked only when the
/// answer depends on it.
pub fn status_text(
    answer: Result<&FreshnessSummary, &LinkError>,
    now: i64,
    in_sync_root: impl FnOnce() -> bool,
) -> String {
    let Ok(summary) = answer else {
        return roam_agents::claude::statusline::DAEMON_DOWN.to_string();
    };
    if summary.level == Level::Unknown || (unknown_yet(summary) && in_sync_root()) {
        return UNKNOWN_SHORT.to_string();
    }
    match summary.level {
        // Sync down: the daemon's own words say so.
        Level::Down => summary.short.clone(),
        // A stale peer last seen at an unknown time: no age to compute.
        _ if summary.stale.as_ref().is_some_and(|p| p.at.is_none()) => summary.short.clone(),
        _ => roam_agents::claude::statusline::render(&freshness_of(summary), now),
    }
}

/// The shell hook's line on entering the sync root `name`, if any: the
/// state's sign first, then the folder (`✓ acme: in sync with desktop`).
/// The sign says at a glance whether all is well; a marker of its own
/// (`⇅`, as an emoji 🔁) read as a second state.
pub fn hook_line(summary: &FreshnessSummary, name: &str) -> Option<String> {
    if unknown_yet(summary) {
        return Some(format!("? {name}: {UNKNOWN_LINE}"));
    }
    if summary.level == Level::None {
        return None;
    }
    if summary.receiving > 0 && summary.level == Level::Ok {
        // Still pulling though every peer looks in sync.
        return Some(format!(
            "⇣ {name}: {} still arriving",
            crate::util::plural(summary.receiving, "file")
        ));
    }
    if summary.line.is_empty() {
        return None;
    }
    let mut line = match summary.line.split_once(' ') {
        Some((sign, rest)) if !sign.chars().any(char::is_alphanumeric) => {
            format!("{sign} {name}: {rest}")
        }
        _ => format!("{name}: {}", summary.line),
    };
    if line.contains("conflict") && !line.contains("roam conflicts") {
        line.push_str(": roam conflicts");
    }
    Some(line)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn summary(level: &str, as_of: i64, receiving: u64, line: &str) -> FreshnessSummary {
        serde_json::from_value(json!({
            "level": level, "folder": "acme", "line": line, "short": "⇅ …",
            "receiving": receiving, "sending": 0, "conflicts": 0, "as_of": as_of
        }))
        .unwrap()
    }

    #[test]
    fn status_line_unknown_yet() {
        let unknown = summary("unknown", 0, 0, "… not syncing yet");
        assert_eq!(status_text(Ok(&unknown), 100, || false), UNKNOWN_SHORT);
        // Folders not worked out yet: unknown in a sync root, blank elsewhere.
        let none = summary("none", 0, 0, "");
        assert_eq!(status_text(Ok(&none), 100, || true), UNKNOWN_SHORT);
        assert_eq!(status_text(Ok(&none), 100, || false), "");
        // Once the daemon has read the transport, `none` is just "not synced".
        let none = summary("none", 50, 0, "");
        assert_eq!(status_text(Ok(&none), 100, || panic!("not asked")), "");
        let down = LinkError("x".into());
        assert_eq!(status_text(Err(&down), 100, || true), "⚠ roam off");
    }

    #[test]
    fn receiving_while_pulling_with_a_zero_count() {
        // The daemon counts a folder still pulling as at least one file.
        let pulling = summary("syncing", 50, 1, "⇣ 1 file from desktop");
        let fresh = freshness_of(&pulling);
        assert!(
            fresh.synced && fresh.receiving == 1,
            "the session start waits on it"
        );
        assert_eq!(status_text(Ok(&pulling), 100, || true), "⇣ 1");
        // Even when every peer looks in sync.
        let ok = summary("ok", 50, 1, "✓ in sync with desktop");
        assert_eq!(
            hook_line(&ok, "acme").unwrap(),
            "⇣ acme: 1 file still arriving"
        );
        assert_eq!(status_text(Ok(&ok), 100, || true), "⇣ 1");
    }

    #[test]
    fn hook_line_states() {
        let unknown = summary("unknown", 0, 0, "… not syncing yet");
        assert!(
            hook_line(&unknown, "acme")
                .unwrap()
                .starts_with("? acme: sync state unknown yet")
        );
        let none = summary("none", 0, 0, "");
        assert!(hook_line(&none, "acme").unwrap().contains("unknown yet"));
        assert_eq!(hook_line(&summary("none", 50, 0, ""), "acme"), None);
        let ok = summary("ok", 50, 0, "✓ in sync with desktop");
        assert_eq!(
            hook_line(&ok, "acme").unwrap(),
            "✓ acme: in sync with desktop"
        );
        let conflicts = summary("ok", 50, 0, "✓ in sync with desktop · ⚠ 2 conflicts");
        assert_eq!(
            hook_line(&conflicts, "acme").unwrap(),
            "✓ acme: in sync with desktop · ⚠ 2 conflicts: roam conflicts"
        );
    }
}
