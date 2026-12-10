//! The local API (DESIGN.md §6, §19): one JSON request per line, one JSON
//! response per line, over the Unix socket at `Layout::socket()`.
//!
//! ```text
//! → {"v":1,"request":{"type":"freshness","dir":"/Users/me/src/acme"}}
//! ← {"v":1,"ok":{"type":"freshness","data":{…}}}
//! ← {"v":1,"error":{"code":"bad_request","message":"…"}}
//! ```
//!
//! A connection may carry any number of requests, answered in order.

use crate::eventlog::LogEntry;
use roam_core::state::Handoff;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Bumped when a request or response changes incompatibly.
pub const PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RequestEnvelope {
    pub v: u32,
    pub request: Request,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResponseEnvelope {
    pub v: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ok: Option<Response>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ApiError>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    Ping,
    /// The sync root that contains `dir`, or every folder without it.
    Status {
        #[serde(default)]
        dir: Option<PathBuf>,
        /// Rescan the folder of `dir` first and wait briefly for the scan,
        /// so an edit the transport hasn't noticed yet doesn't read as in
        /// sync (`roam status`; hooks leave it off and stay fast).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        fresh: bool,
    },
    Ls,
    /// The newest `limit` log entries.
    Log {
        limit: usize,
    },
    /// Send everything now and wait for the connected peers, at most
    /// `timeout_secs`.
    Handoff {
        timeout_secs: u64,
    },
    /// Reconcile now.
    Reconcile,
    /// One line for the shell hook and the status line, from cached state.
    /// Without `dir`, every synced folder together.
    Freshness {
        #[serde(default)]
        dir: Option<PathBuf>,
    },
    /// An agent loaded a session: remember the transcript's version.
    SessionWatch {
        agent: String,
        session_id: String,
        /// Absolute path of the transcript file.
        transcript: PathBuf,
        /// The agent's process; the session is forgotten when it is gone.
        pid: u32,
        /// Show a notification when another machine continues the session
        /// (for agents without a hook that can block the next prompt).
        #[serde(default)]
        notify: bool,
    },
    /// Was the session continued on another machine since it was loaded?
    SessionCheck {
        session_id: String,
    },
    Shutdown,
    /// Trust the mise configs that apply to `dir` (inside a declared
    /// context only) and install missing tools, through the same queue as
    /// files that arrive. Waits for the install unless `background`.
    MiseInstall {
        dir: PathBuf,
        #[serde(default)]
        background: bool,
    },
    /// The transport's record of a file: who wrote it last, and when.
    FileInfo {
        path: PathBuf,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Response {
    Pong(Pong),
    Status(StatusReport),
    Ls(Vec<ContextInfo>),
    Log(Vec<LogEntry>),
    Handoff(HandoffSummary),
    Reconcile(PlanSummary),
    Freshness(FreshnessSummary),
    SessionWatched(SessionWatched),
    Session(SessionState),
    ShuttingDown,
    MiseInstall(MiseInstall),
    FileInfo(FileInfoReport),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiError {
    pub code: ErrorCode,
    pub message: String,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// The line was not a request this daemon understands.
    BadRequest,
    /// The client speaks another protocol version.
    UnsupportedVersion,
    /// The transport (Syncthing) cannot be reached right now.
    TransportDown,
    /// The request was understood and failed.
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pong {
    /// The daemon's crate version.
    pub version: String,
    pub protocol: u32,
    pub machine: String,
    pub pid: u32,
    /// When the daemon started, seconds since the Unix epoch.
    pub started: i64,
    pub uptime_secs: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransportHealth {
    pub ok: bool,
    /// Why it cannot be reached.
    #[serde(default)]
    pub error: Option<String>,
    /// Since when it has been in this state.
    #[serde(default)]
    pub since: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatusReport {
    pub machine: String,
    /// When the transport data was read.
    pub as_of: i64,
    pub transport: TransportHealth,
    pub roots: Vec<RootStatus>,
    /// Warnings of the last plan, for `roam status` and `roam doctor`.
    pub warnings: Vec<String>,
    /// Why the last reconcile failed, if it did (a config problem; a
    /// transport that is down is in `transport`).
    #[serde(default)]
    pub reconcile_error: Option<String>,
    #[serde(default)]
    pub last_reconcile: Option<i64>,
    /// This machine's last clean handoff.
    #[serde(default)]
    pub handoff: Option<Handoff>,
    /// Pending conflicts in the listed roots.
    pub conflicts: u64,
    /// The daemon has worked out the folders and read the transport at
    /// least once. When false (just started, transport still coming up)
    /// the sync state is unknown: an empty `roots` or `peers` then says
    /// nothing about sharing.
    #[serde(default)]
    pub known: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RootKind {
    /// The control folder.
    Control,
    SyncRoot,
    /// A default profile in `$HOME` synced on its own (`~/.claude`).
    DefaultProfile,
    /// A context that lives on this machine only.
    LocalOnly,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RootStatus {
    /// The transport folder ID; `None` for a local-only context.
    #[serde(default)]
    pub id: Option<String>,
    pub path: PathBuf,
    /// The folder name, as `roam status` shows it.
    pub name: String,
    pub kind: RootKind,
    pub peers: Vec<PeerStatus>,
    /// Files this machine still needs.
    pub need_items: u64,
    /// The transport's folder state (`idle`, `scanning`, `syncing`, …);
    /// empty when unknown.
    pub state: String,
    pub conflicts: u64,
    /// Shared with this machine, content not arrived yet.
    pub waiting_first_sync: bool,
    /// Why the reconciler left this folder alone, if it did.
    #[serde(default)]
    pub skipped: Option<String>,
    /// The other machines the folder is shared with, known even when
    /// their state is not.
    #[serde(default)]
    pub machines: Vec<String>,
    /// The transport reported on this folder; when false, `peers`,
    /// `need_items` and `state` are unknown, not empty.
    #[serde(default)]
    pub known: bool,
    /// Git repositories in this folder whose new refs name commits not
    /// fully arrived yet. While one is not `given_up`, the folder counts as
    /// receiving.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub git_waiting: Vec<GitWaitingReport>,
    /// Why the transport stopped syncing this folder, if it did. Found on
    /// a real machine: with its disk full, Syncthing stopped every folder
    /// and `roam status` only said "1 file from laptop", for ever.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped: Option<String>,
}

/// A repository waiting for the objects of new commits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitWaitingReport {
    /// The repository (the directory that holds `.git`).
    pub repo: PathBuf,
    /// The refs that arrived: `main`, `HEAD`, `tags/v1`.
    pub refs: Vec<String>,
    /// When the first of them arrived.
    pub since: i64,
    /// Still incomplete after a few minutes: a warning, no longer
    /// counted as receiving.
    pub given_up: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PeerStatus {
    pub machine: String,
    pub connected: bool,
    pub state: PeerSync,
    /// The §11 line: `✓ in sync with desktop (it handed off cleanly at 18:02)`.
    pub line: String,
    #[serde(default)]
    pub last_seen: Option<i64>,
    /// Files the peer still needs from this machine, for this folder.
    pub need_items: u64,
    /// How much of this folder the peer has, 0–100.
    pub percent: f64,
}

/// The §11 states (`roam_reconcile::Freshness`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum PeerSync {
    InSync {
        last_handoff: Option<i64>,
    },
    Receiving {
        files: u64,
    },
    Sending {
        files: u64,
    },
    /// The transport is still busy with the folder: not known in sync.
    Checking,
    OfflineClean {
        at: i64,
    },
    OfflineNoHandoff {
        at: Option<i64>,
    },
}

impl From<&roam_reconcile::Freshness> for PeerSync {
    fn from(state: &roam_reconcile::Freshness) -> PeerSync {
        use roam_reconcile::Freshness as F;
        match state {
            F::InSync { last_handoff } => PeerSync::InSync {
                last_handoff: *last_handoff,
            },
            F::Receiving { files } => PeerSync::Receiving { files: *files },
            F::Sending { files } => PeerSync::Sending { files: *files },
            F::Checking => PeerSync::Checking,
            F::PeerOfflineClean { at } => PeerSync::OfflineClean { at: *at },
            F::PeerOfflineNoHandoff { at } => PeerSync::OfflineNoHandoff { at: *at },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextInfo {
    pub path: PathBuf,
    /// `acme`, or `~` for the root context.
    pub name: String,
    /// `root`, `repo` or `workspace`; `None` when the context is not on
    /// this machine.
    #[serde(default)]
    pub kind: Option<String>,
    /// Whether its `.roam/roam.toml` is on this machine.
    pub present: bool,
    /// The sync root it travels with (itself for a sync root); `None` for
    /// the root context.
    #[serde(default)]
    pub sync_root: Option<PathBuf>,
    /// Machines it lives on. Empty means not shared.
    pub machines: Vec<String>,
    pub tools: Vec<ToolInfo>,
    pub exclude: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolInfo {
    pub tool: String,
    /// The profile folder; `None` for a default profile.
    #[serde(default)]
    pub home: Option<PathBuf>,
    /// The named profile, if the declaration uses one.
    #[serde(default)]
    pub profile: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffSummary {
    /// Every connected peer has everything; safe to close.
    pub clean: bool,
    /// No peer was connected, so nobody confirmed anything.
    pub nobody: bool,
    /// Machines that confirmed.
    pub peers: Vec<String>,
    /// Machine → files it still needed when the wait ended.
    pub pending: BTreeMap<String, u64>,
    /// What was waiting to be sent when the handoff started.
    pub sent: Vec<HandoffSent>,
    pub waited_secs: i64,
    /// The handoff record in this machine's state file reached every
    /// confirmed peer. `clean` requires it: a peer that has the files but
    /// not the record would warn "disconnected without a handoff".
    #[serde(default)]
    pub record_delivered: bool,
    /// Folders (names) still scanning when the wait ended: a peer was
    /// there, but what the scan finds could not be confirmed yet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scanning: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffSent {
    /// The folder name.
    pub folder: String,
    pub machine: String,
    pub files: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanSummary {
    /// What the reconciler did, one line each (`share /Users/me/src/acme`).
    pub actions: Vec<String>,
    pub waiting_first_sync: Vec<PathBuf>,
    /// `<path>: <reason>` for each folder left alone.
    pub skipped: Vec<String>,
    pub warnings: Vec<String>,
    /// False when it failed; `error` says why.
    pub applied: bool,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    /// `dir` is not in a synced folder: show nothing.
    None,
    /// In sync, or the peer handed off cleanly.
    Ok,
    /// Files are moving.
    Syncing,
    /// A peer may have newer work, or conflicts are pending.
    Warn,
    /// The transport cannot be reached.
    Down,
    /// The daemon has not read the transport yet.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FreshnessSummary {
    pub level: Level,
    /// The folder name, when `dir` is in one.
    #[serde(default)]
    pub folder: Option<String>,
    /// For the shell hook: `✓ in sync with desktop (it handed off cleanly at 18:02)`.
    pub line: String,
    /// For the status line: `⇅ ✓`, `⇣ 12`, `⚠ desktop 3d`, `⚠ 2 conflicts`.
    pub short: String,
    /// Files this machine still needs (an agent start waits for these).
    pub receiving: u64,
    /// Files connected peers still need.
    pub sending: u64,
    pub conflicts: u64,
    /// When the transport data was read; 0 if never.
    pub as_of: i64,
    /// The peer that may have newer work (`level` is `warn` because of
    /// it): `⚠ desktop 3d`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale: Option<StalePeer>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StalePeer {
    pub machine: String,
    /// When it was last seen connected, if known.
    #[serde(default)]
    pub at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum MiseInstall {
    /// `dir` is in no declared context: nothing is trusted there.
    NotInContext,
    /// No mise config applies to `dir`.
    NoConfig,
    /// `background`: queued, runs after the jobs before it.
    Queued,
    /// Another install runs right now; this one is queued after it.
    InProgress,
    /// Every tool was already installed.
    UpToDate,
    /// `node 24.1.0`, …
    Installed {
        tools: Vec<String>,
    },
    Failed {
        error: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileInfoReport {
    /// The path is in a folder this machine syncs.
    pub synced: bool,
    /// The folder ID, when synced.
    #[serde(default)]
    pub folder: Option<String>,
    /// `None` when the transport has no record of the file.
    #[serde(default)]
    pub info: Option<FileVersion>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileVersion {
    /// Short ID of the device that last changed it.
    pub device: String,
    /// That device's machine name, if the control config knows it.
    #[serde(default)]
    pub machine: Option<String>,
    /// It was last changed here.
    pub this_machine: bool,
    pub version: String,
    /// Seconds since the Unix epoch.
    pub modified: i64,
    pub deleted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionWatched {
    /// False when the transcript's version could not be read yet (not in a
    /// synced folder, or the transport is down); it is then taken at the
    /// first check.
    pub tracked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SessionState {
    /// Not watched (never was, or its process is gone).
    Unknown,
    Fresh,
    /// Another machine changed the transcript since it was loaded.
    Stale {
        machine: String,
        at: i64,
        /// `continued on desktop at 19:40. Exit, then: roam resume 6f1c2a9e`
        message: String,
    },
}
