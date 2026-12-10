//! The machine state file, `~/.roam/machines/<name>.json` (DESIGN.md §5,
//! §11, §15). Each machine writes only its own file, so it never conflicts.

use crate::config::write_atomic;
use crate::error::{Error, Result};
use crate::paths;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MachineState {
    pub machine: String,
    /// When this file was written, seconds since the Unix epoch.
    pub updated: i64,
    /// The last clean handoff: every peer reported it had everything.
    #[serde(default)]
    pub handoff: Option<Handoff>,
    /// Sync root folder ID → state.
    #[serde(default)]
    pub folders: BTreeMap<String, FolderState>,
    /// `<context path>#<tool>` → whether the login check passed.
    #[serde(default)]
    pub logins: BTreeMap<String, bool>,
    /// Tool name (`mise`, `claude`, `syncthing`, …) → version.
    #[serde(default)]
    pub versions: BTreeMap<String, String>,
    /// Doctor checks this machine ran on itself: check name → result.
    #[serde(default)]
    pub checks: BTreeMap<String, Check>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Handoff {
    pub at: i64,
    /// Machines that confirmed they had everything.
    pub peers: Vec<String>,
    /// `sleep`, `manual`, …
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FolderState {
    pub path: String,
    /// Peer machine name → what it still needs from this machine.
    #[serde(default)]
    pub peers: BTreeMap<String, PeerState>,
    /// Files this machine still needs.
    #[serde(default)]
    pub need_items: u64,
    #[serde(default)]
    pub conflicts: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PeerState {
    pub percent: f64,
    pub need_items: u64,
    /// When the peer was last seen connected.
    #[serde(default)]
    pub last_seen: Option<i64>,
    /// When the peer last disconnected, as this machine's daemon saw it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_disconnect: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Check {
    pub ok: bool,
    /// One line for the doctor table.
    #[serde(default)]
    pub detail: String,
    /// The command that fixes it, if any.
    #[serde(default)]
    pub fix: Option<String>,
    /// The check could not run (a locked keychain over SSH): neither
    /// passed nor failed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unknown: bool,
}

impl MachineState {
    /// From `$ROAM_HOME`/`~/.roam`. Prefer `Layout::load_machine_state`.
    pub fn load(machine: &str) -> Result<Option<MachineState>> {
        Self::load_from(&paths::machine_state(machine)?)
    }

    pub fn save(&self) -> Result<()> {
        self.save_to(&paths::machine_state(&self.machine)?)
    }

    pub fn load_from(path: &Path) -> Result<Option<MachineState>> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(Error::io(path, e)),
        };
        serde_json::from_str(&text)
            .map(Some)
            .map_err(|e| Error::Json {
                path: path.to_path_buf(),
                message: e.to_string(),
            })
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        let text = serde_json::to_vec_pretty(self).map_err(|e| Error::Json {
            path: path.to_path_buf(),
            message: e.to_string(),
        })?;
        write_atomic(path, &text)
    }
}
