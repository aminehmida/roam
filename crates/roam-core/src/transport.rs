//! The transport interface (DESIGN.md §6). Syncthing is the only
//! implementation (`roam-syncthing`); everything else codes against this
//! trait so tests can use an in-memory fake.
//!
//! All calls are blocking. The daemon runs them on its own threads.

use crate::error::Result;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;

/// A folder as roam wants it configured.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FolderSpec {
    /// Stable ID derived from the path (see `folder_id`).
    pub id: String,
    /// Shown to the user; roam uses the path.
    pub label: String,
    pub path: PathBuf,
    /// Device IDs of the peers it is shared with (this device excluded).
    pub devices: Vec<String>,
    pub options: FolderOptions,
}

/// Folder defaults from DESIGN.md §10.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FolderOptions {
    /// Trash-can versioning: days to keep replaced files. `Some(n)` replaces
    /// any versioning type. `None` turns trash-can versioning off and leaves
    /// another type the user chose alone.
    pub trashcan_days: Option<u32>,
    /// Send oldest files first, so git objects arrive before refs. `false`
    /// only resets the order if it was oldest-first.
    pub oldest_first: bool,
    pub watch: bool,
    /// Seconds the file watcher waits before it scans a change. Syncthing
    /// holds a removal, and so a file replaced by renaming another over it
    /// (git's refs and index, atomic saves), 6 times as long: 2 gives 2 and
    /// 12 seconds, Syncthing's default 10 gives 10 and 60.
    pub watch_delay_secs: u32,
    pub paused: bool,
}

/// roam's watcher delay ([`FolderOptions::watch_delay_secs`]).
pub const WATCH_DELAY_SECS: u32 = 2;

impl Default for FolderOptions {
    fn default() -> Self {
        FolderOptions {
            trashcan_days: Some(14),
            oldest_first: true,
            watch: true,
            watch_delay_secs: WATCH_DELAY_SECS,
            paused: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeviceSpec {
    pub id: String,
    /// The roam machine name.
    pub name: String,
}

/// A peer's connection state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Connection {
    pub device: String,
    pub connected: bool,
    pub paused: bool,
    /// When the peer was last seen connected, seconds since the Unix
    /// epoch, if the transport knows.
    #[serde(default)]
    pub last_seen: Option<i64>,
    /// When the peer last went from connected to disconnected, seconds
    /// since the Unix epoch, if known. Syncthing does not say; the daemon
    /// notes it while it runs.
    #[serde(default)]
    pub last_disconnect: Option<i64>,
}

/// How much of a folder a peer has.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Completion {
    /// 0–100.
    pub percent: f64,
    /// Files the peer still needs from us.
    pub need_items: u64,
    pub need_bytes: u64,
}

/// What this machine still needs for a folder, and its scan state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FolderStatus {
    /// Files this machine still needs from peers.
    pub need_items: u64,
    pub need_bytes: u64,
    /// Transport state such as `idle`, `scanning`, `syncing`, `error`.
    pub state: String,
    pub errors: u64,
    /// Why the transport stopped the folder, when it did (state `error`):
    /// a full disk, a missing folder marker, …
    #[serde(default)]
    pub error: Option<String>,
}

/// Per-file info used by the stale-session guard (§13).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileInfo {
    /// Short ID of the device that last changed the file.
    pub modified_by: String,
    /// Opaque version; changes whenever the file changes anywhere.
    pub version: String,
    /// Seconds since the Unix epoch.
    pub modified: i64,
    pub deleted: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    /// Monotonic ID; pass the last one seen back to `events`.
    pub id: u64,
    pub kind: EventKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum EventKind {
    DeviceConnected {
        device: String,
    },
    DeviceDisconnected {
        device: String,
    },
    /// A file finished arriving from a peer.
    ItemFinished {
        folder: String,
        path: String,
        error: Option<String>,
    },
    /// A local change was detected.
    LocalChange {
        folder: String,
        path: String,
    },
    FolderCompletion {
        folder: String,
        device: String,
        percent: f64,
    },
    FolderState {
        folder: String,
        from: String,
        to: String,
    },
    /// Anything roam does not interpret. Holds the transport's type name.
    Other(String),
}

pub trait Transport: Send + Sync {
    /// This machine's device ID.
    fn device_id(&self) -> Result<String>;

    /// Whether a folder can be added before its directory holds anything,
    /// so the first sync fills it. The reconciler then creates the empty
    /// directory for a folder shared from another machine.
    fn can_receive_into_new_dir(&self) -> bool {
        true
    }

    fn folders(&self) -> Result<Vec<FolderSpec>>;
    /// Create or update a folder. Never touches files in it.
    fn put_folder(&self, folder: &FolderSpec) -> Result<()>;
    /// Stop syncing a folder. Never deletes its files.
    fn remove_folder(&self, id: &str) -> Result<()>;

    /// Configured peers. This device is not included.
    fn devices(&self) -> Result<Vec<DeviceSpec>>;
    fn put_device(&self, device: &DeviceSpec) -> Result<()>;
    fn pause_device(&self, id: &str) -> Result<()>;
    fn resume_device(&self, id: &str) -> Result<()>;
    /// One entry per configured peer. This device is not included.
    fn connections(&self) -> Result<Vec<Connection>>;

    /// The folder's ignore patterns, one per line.
    fn ignores(&self, folder: &str) -> Result<Vec<String>>;
    fn set_ignores(&self, folder: &str, lines: &[String]) -> Result<()>;

    fn status(&self, folder: &str) -> Result<FolderStatus>;
    fn completion(&self, folder: &str, device: &str) -> Result<Completion>;
    /// `path` is relative to the folder.
    fn file_info(&self, folder: &str, path: &str) -> Result<Option<FileInfo>>;
    /// Start a rescan. It may return before the scan ends: callers that
    /// need the result wait for the folder's status to be idle.
    fn rescan(&self, folder: &str) -> Result<()>;

    /// Rescan only `sub`, a path relative to the folder. Transports that
    /// cannot do that rescan the whole folder.
    fn rescan_sub(&self, folder: &str, sub: &str) -> Result<()> {
        let _ = sub;
        self.rescan(folder)
    }

    /// The transport's own version, such as `v2.1.6`, when it can tell.
    /// The daemon records it: the binary is not always on `PATH` (it sits
    /// inside Syncthing.app).
    fn version(&self) -> Result<Option<String>> {
        Ok(None)
    }

    /// Events with an ID above `since`, waiting up to `timeout` for the
    /// first one. An empty result means the timeout passed. IDs restart
    /// when the transport restarts: a caller that sees an ID at or below
    /// `since` must start again from 0.
    fn events(&self, since: u64, timeout: Duration) -> Result<Vec<Event>>;
}

/// The folder ID for a sync root: `roam-` plus a stable hash of its
/// absolute path. The same path gives the same ID on every machine (v1
/// requires identical paths, §4).
pub fn folder_id(path: &std::path::Path) -> String {
    // FNV-1a, 64-bit: stable across Rust versions, unlike `DefaultHasher`.
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in path.as_os_str().as_encoded_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("roam-{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_id_is_stable() {
        let id = folder_id(std::path::Path::new("/Users/me/src/acme"));
        assert_eq!(id, folder_id(std::path::Path::new("/Users/me/src/acme")));
        assert_ne!(id, folder_id(std::path::Path::new("/Users/me/src/acme2")));
        assert!(id.starts_with("roam-") && id.len() == 21);
    }
}
