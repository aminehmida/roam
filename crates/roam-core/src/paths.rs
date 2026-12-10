//! Well-known paths. Everything goes through here so tests can redirect
//! them with `HOME` and `ROAM_HOME`.

use crate::error::{Error, Result};
use std::path::{Path, PathBuf};

/// Name of the per-context folder and of the control folder under `$HOME`.
pub const ROAM_DIR: &str = ".roam";
/// Name of the config file inside a `.roam` folder.
pub const CONFIG_FILE: &str = "roam.toml";

/// The user's home directory, which is also the root context.
pub fn home() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .ok_or(Error::NoHome)
}

/// The control folder: `$ROAM_HOME` if set, else `~/.roam`.
pub fn control_dir() -> Result<PathBuf> {
    match std::env::var_os("ROAM_HOME").filter(|h| !h.is_empty()) {
        Some(dir) => Ok(PathBuf::from(dir)),
        None => Ok(home()?.join(ROAM_DIR)),
    }
}

pub fn control_config() -> Result<PathBuf> {
    Ok(control_dir()?.join(CONFIG_FILE))
}

/// `~/.roam/adapters/`: the user's adapter files.
pub fn adapters_dir() -> Result<PathBuf> {
    Ok(control_dir()?.join("adapters"))
}

/// `~/.roam/profiles/<tool>/<name>`: a named profile.
pub fn named_profile(tool: &str, name: &str) -> Result<PathBuf> {
    Ok(control_dir()?.join("profiles").join(tool).join(name))
}

/// `~/.roam/machines/<name>.json`: a machine state file.
pub fn machine_state(machine: &str) -> Result<PathBuf> {
    Ok(control_dir()?
        .join("machines")
        .join(format!("{machine}.json")))
}

/// `~/.roam/conflicts/`: conflict copies. Never synced.
pub fn conflicts_dir() -> Result<PathBuf> {
    Ok(control_dir()?.join("conflicts"))
}

/// `~/.roam/local/`: per-machine files that never sync (this machine's
/// name, the daemon socket, generated git config).
pub fn local_dir() -> Result<PathBuf> {
    Ok(control_dir()?.join("local"))
}

/// The daemon's Unix socket.
pub fn socket() -> Result<PathBuf> {
    Ok(local_dir()?.join("daemon.sock"))
}

/// `<context>/.roam/roam.toml`.
pub fn context_config(context_root: &Path) -> PathBuf {
    context_root.join(ROAM_DIR).join(CONFIG_FILE)
}
