//! Small helpers shared by the modules of this crate.

use roam_core::{Error, Result};
use std::path::{Component, Path, PathBuf};

pub(crate) fn other(message: impl Into<String>) -> Error {
    Error::Other(message.into())
}

/// A tool or profile name: letters, digits, `.`, `_`, `-`; not `.` or `..`.
pub(crate) fn validate_name(kind: &str, name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name != "."
        && name != ".."
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if ok {
        Ok(())
    } else {
        Err(other(format!(
            "invalid {kind} name {name:?}: use letters, digits, '.', '_' and '-'"
        )))
    }
}

/// A path that must stay inside its base folder: relative, no `..`, not
/// empty. Returns it without `./` and trailing `/`.
pub(crate) fn clean_rel_path(what: &str, path: &str) -> Result<PathBuf> {
    let mut out = PathBuf::new();
    for component in Path::new(path).components() {
        match component {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            _ => {
                return Err(other(format!(
                    "{what} {path:?} must be a relative path without '..'"
                )));
            }
        }
    }
    if out.as_os_str().is_empty() {
        return Err(other(format!("{what} must not be empty")));
    }
    Ok(out)
}

/// Expand a leading `~` or `~/` with `home`.
pub(crate) fn expand_tilde(path: &str, home: &Path) -> PathBuf {
    if path == "~" {
        home.to_path_buf()
    } else if let Some(rest) = path.strip_prefix("~/") {
        home.join(rest)
    } else {
        PathBuf::from(path)
    }
}

/// Read a file as text. A missing file is `Ok(None)`.
pub(crate) fn read_optional(path: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::io(path, e)),
    }
}

/// Write `text` atomically unless the file already holds it. Returns whether
/// the file changed. Unchanged files are left alone so they don't re-sync.
pub(crate) fn write_if_changed(path: &Path, text: &str) -> Result<bool> {
    if read_optional(path)?.as_deref() == Some(text) {
        return Ok(false);
    }
    roam_core::config::write_atomic(path, text.as_bytes())?;
    Ok(true)
}

/// Remove a file. Returns whether it existed.
pub(crate) fn remove_file_if_exists(path: &Path) -> Result<bool> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(Error::io(path, e)),
    }
}

/// Append `text` to a file, creating it and its parent folders. Appending
/// keeps symlinks, permissions and the user's own content in place.
pub(crate) fn append(path: &Path, text: &str) -> Result<()> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| Error::io(path, e))?;
    file.write_all(text.as_bytes())
        .map_err(|e| Error::io(path, e))
}
