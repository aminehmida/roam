//! What the agent hooks and the status line ask the daemon. The CLI
//! implements [`DaemonLink`] over the daemon's socket; tests use fakes.
//!
//! Implementations must be quick to fail: a hook runs before every prompt,
//! so a missing socket or a daemon that doesn't answer within a fraction of
//! a second is a [`LinkError`], and the hook then lets the user through.

use std::path::{Path, PathBuf};

/// The daemon could not be asked (not running, timed out, bad reply).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("roam daemon: {0}")]
pub struct LinkError(pub String);

/// An agent session open on this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRef {
    /// The adapter name (`claude`).
    pub agent: String,
    pub session_id: String,
    /// The transcript file, when the agent says where it is.
    pub transcript: Option<PathBuf>,
    pub cwd: PathBuf,
}

/// Whether a session loaded here is still the newest version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionCheck {
    /// Nobody else wrote the transcript since it was loaded here.
    Current,
    /// Another machine continued it after it was loaded here.
    Continued {
        machine: String,
        /// Seconds since the Unix epoch.
        at: i64,
    },
}

/// A peer that went away without a handoff and may have newer work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StalePeer {
    pub machine: String,
    /// When it was last seen, seconds since the Unix epoch.
    pub since: i64,
}

/// The sync state of the folder a directory belongs to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Freshness {
    /// False when the directory is not in a synced folder: nothing to show.
    pub synced: bool,
    /// Files this machine still has to receive.
    pub receiving: u64,
    /// Files a peer still has to receive from this machine.
    pub sending: u64,
    /// The peer that may have newer work, if any.
    pub stale: Option<StalePeer>,
    /// Unresolved conflicts in the folder.
    pub conflicts: u64,
    /// The daemon's one-line description (§11), shown at session start:
    /// `⇅ acme in sync with desktop (1 min ago)`. May be empty.
    pub line: String,
}

/// The answer to "install the missing mise tools here".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MiseInstall {
    /// Nothing is missing (or the folder has no mise config).
    UpToDate,
    /// The daemon started installing this many tools.
    Installing(u32),
}

pub trait DaemonLink {
    /// Tell the daemon a session is open here, so it can watch the
    /// transcript for writes from other machines.
    fn register_session(&self, session: &SessionRef) -> Result<(), LinkError>;
    /// Has the session moved on to another machine since it was registered?
    fn check_session(&self, session: &SessionRef) -> Result<SessionCheck, LinkError>;
    /// The sync state of the folder `dir` is in.
    fn freshness(&self, dir: &Path) -> Result<Freshness, LinkError>;
    /// Ask for the missing mise tools of `dir` to be installed. Returns at
    /// once; the install runs in the daemon.
    fn request_mise_install(&self, dir: &Path) -> Result<MiseInstall, LinkError>;
}
