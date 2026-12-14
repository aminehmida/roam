//! The two config files (DESIGN.md §7): the control folder's `roam.toml`
//! and each context's `.roam/roam.toml`.

use crate::error::{Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

/// `~/.roam/roam.toml`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlConfig {
    /// Machine name → entry.
    #[serde(default)]
    pub machines: BTreeMap<String, MachineEntry>,
    /// Tool declarations of the root context (`$HOME`).
    #[serde(default)]
    pub defaults: BTreeMap<String, ToolDecl>,
    #[serde(default)]
    pub sync: SyncConfig,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MachineEntry {
    /// Syncthing device ID.
    pub syncthing: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyncConfig {
    /// For example `trashcan:14d`.
    #[serde(default = "default_versioning")]
    pub versioning: String,
}

fn default_versioning() -> String {
    "trashcan:14d".to_string()
}

impl Default for SyncConfig {
    fn default() -> Self {
        SyncConfig {
            versioning: default_versioning(),
        }
    }
}

/// `<context>/.roam/roam.toml`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextConfig {
    /// Machines this context lives on. Empty means this machine only.
    #[serde(default)]
    pub machines: Vec<String>,
    /// Paths, relative to the context, that stay on each machine.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude: Vec<String>,
    /// Tools that get their own profile in this context.
    #[serde(default)]
    pub tools: BTreeMap<String, ToolDecl>,
}

/// One tool's declaration in a context or in `[defaults]` (§7.2).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolDecl {
    /// Profile path relative to the context. Default `.roam/<tool>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<String>,
    /// Files linked from the default profile.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inherit: Vec<String>,
    /// Use the named profile `~/.roam/profiles/<tool>/<name>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// `false` stops syncing the profile's portable files. In `[defaults]`,
    /// `true` opts the default profile into sync.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync: Option<bool>,
    /// Opt in to syncing credential files.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sync_secrets: bool,
    /// Arguments `roam login <tool>` adds to the tool's login, saved by the
    /// last `roam login <tool> <args…>`: the server, for `argocd login`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub login_args: Vec<String>,
}

/// Read a TOML file. A missing file is `Ok(None)`.
pub fn load<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<Option<T>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Error::io(path, e)),
    };
    toml::from_str(&text).map(Some).map_err(|e| Error::Toml {
        path: path.to_path_buf(),
        message: e.to_string(),
    })
}

/// Write a TOML file atomically (temp file, then rename), creating parent
/// folders. Syncthing must never see a half-written config.
pub fn save<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let text = toml::to_string_pretty(value).map_err(|e| Error::Toml {
        path: path.to_path_buf(),
        message: e.to_string(),
    })?;
    write_atomic(path, text.as_bytes())
}

/// Write bytes atomically, creating parent folders.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    write_atomic_mode(path, bytes, None)
}

/// Like [`write_atomic`], with the file synced to disk before the rename
/// and, if given, Unix permission bits (for example `0o600`).
pub fn write_atomic_mode(path: &Path, bytes: &[u8], mode: Option<u32>) -> Result<()> {
    use std::io::Write;
    let parent = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    // The reconciler's ignore template never syncs `.*.roam-tmp-*`.
    // Unique per call, so two threads writing the same file do not collide.
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = parent.join(format!(".{name}.roam-tmp-{}-{n}", std::process::id()));
    let write = || -> std::io::Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        if let Some(mode) = mode {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(mode);
        }
        let mut file = options.open(&tmp)?;
        #[cfg(unix)]
        if let Some(mode) = mode {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(mode))?;
        }
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)
    };
    write().map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        Error::io(path, e)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_design_examples() {
        let control: ControlConfig = toml::from_str(
            r#"
            [machines]
            laptop  = { syncthing = "MFZWI3D" }
            desktop = { syncthing = "P56IOI7" }
            [defaults]
            claude = { sync = true }
            gh     = {}
            [sync]
            versioning = "trashcan:14d"
            "#,
        )
        .unwrap();
        assert_eq!(control.machines.len(), 2);
        assert_eq!(control.defaults["claude"].sync, Some(true));

        let ctx: ContextConfig = toml::from_str(
            r#"
            machines = ["laptop", "desktop"]
            exclude  = ["scratch"]
            [tools]
            claude = {}
            gh     = { inherit = ["config.yml"] }
            aws    = { profile = "oss" }
            "#,
        )
        .unwrap();
        assert_eq!(ctx.tools["gh"].inherit, ["config.yml"]);
        assert_eq!(ctx.tools["aws"].profile.as_deref(), Some("oss"));
    }

    #[test]
    fn save_then_load_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a/b/roam.toml");
        let mut cfg = ContextConfig::default();
        cfg.machines.push("laptop".into());
        cfg.tools.insert("gh".into(), ToolDecl::default());
        save(&path, &cfg).unwrap();
        assert_eq!(load::<ContextConfig>(&path).unwrap(), Some(cfg));
        assert_eq!(
            load::<ContextConfig>(&dir.path().join("nope")).unwrap(),
            None
        );
    }
}
