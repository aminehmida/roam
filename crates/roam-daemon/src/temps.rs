//! Syncthing temp files (`.syncthing.<name>.tmp`) that a failed or
//! superseded pull leaves behind. Syncthing keeps them for a day so a
//! retry can reuse them; in a git repository that both machines fetch
//! into, they pile up. The daemon removes them, cheaply and safely:
//!
//! - only temp files named by a transport event (an item that finished
//!   with an error, or a local change to the same path): never a walk;
//! - only inside sync roots;
//! - only once the file is `TEMP_MIN_AGE` old, and only while the folder
//!   has nothing in progress (idle, nothing needed), so a pull that is
//!   still writing it is never touched.

use crate::daemon::{Daemon, dir_name};
use roam_reconcile::FolderKind;
use std::path::{Path, PathBuf};

/// A temp file younger than this is left alone.
pub(crate) const TEMP_MIN_AGE: i64 = 600;
/// Syncthing removes them itself after a day: stop watching by then.
const TEMP_FORGET: i64 = 25 * 3600;
/// How often candidates are looked at.
const TEMP_CHECK_EVERY: i64 = 60;
/// Bound on the candidates kept in memory.
const TEMP_MAX: usize = 10_000;

/// The temp file Syncthing pulls `path` into.
pub(crate) fn temp_path(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?;
    if name.starts_with(".syncthing.") {
        return None;
    }
    Some(path.with_file_name(format!(".syncthing.{name}.tmp")))
}

fn is_temp_name(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with(".syncthing.") && n.ends_with(".tmp") && n.len() > 15)
}

fn mtime(path: &Path) -> Option<i64> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let at = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    i64::try_from(at.as_secs()).ok()
}

impl Daemon {
    /// An item of `folder` failed or changed: note its temp file, if one
    /// is there. One `stat`, nothing more.
    pub(crate) fn temp_candidate(&self, folder: &str, rel: &str) {
        let root = {
            let st = self.state();
            match st.folders.iter().find(|f| f.spec.id == folder) {
                Some(f) if f.kind == FolderKind::SyncRoot => f.spec.path.clone(),
                _ => return,
            }
        };
        let rel = rel.trim_matches('/');
        if rel.is_empty() || rel.split('/').any(|part| part == ".." || part == ".") {
            return;
        }
        let Some(temp) = temp_path(&root.join(rel)) else {
            return;
        };
        if mtime(&temp).is_none() {
            return;
        }
        let now = self.now();
        let mut st = self.state();
        if st.temp_candidates.len() < TEMP_MAX {
            st.temp_candidates
                .entry(temp)
                .or_insert_with(|| (folder.to_string(), now));
        }
    }

    /// Remove the noted temp files that are old enough, in folders with
    /// nothing in progress. Runs at most once a minute.
    pub(crate) fn clean_temps(&self, now: i64) {
        let candidates: Vec<(PathBuf, String, i64)> = {
            let mut st = self.state();
            if st.temp_candidates.is_empty()
                || st
                    .last_temp_check
                    .is_some_and(|at| now - at < TEMP_CHECK_EVERY)
            {
                return;
            }
            st.last_temp_check = Some(now);
            st.temp_candidates
                .iter()
                .map(|(path, (folder, seen))| (path.clone(), folder.clone(), *seen))
                .collect()
        };
        let mut removed: Vec<(String, PathBuf)> = Vec::new();
        let mut forget = Vec::new();
        for (path, folder, seen) in candidates {
            let root = {
                let st = self.state();
                st.folders
                    .iter()
                    .find(|f| f.spec.id == folder && f.kind == FolderKind::SyncRoot)
                    .map(|f| f.spec.path.clone())
            };
            let Some(root) = root.filter(|r| path.starts_with(r) && is_temp_name(&path)) else {
                forget.push(path);
                continue;
            };
            let Some(modified) = mtime(&path) else {
                forget.push(path); // Gone, or replaced by something else.
                continue;
            };
            if now - seen > TEMP_FORGET {
                forget.push(path);
                continue;
            }
            if now - modified < TEMP_MIN_AGE {
                continue;
            }
            // Asked now, not from the cache: the folder must be at rest.
            let Ok(status) = self.inner.transport.status(&folder) else {
                continue;
            };
            if status.need_items > 0 || status.state != "idle" {
                continue;
            }
            if std::fs::remove_file(&path).is_ok() {
                removed.push((dir_name(&root), path.clone()));
            }
            forget.push(path);
        }
        {
            let mut st = self.state();
            for path in &forget {
                st.temp_candidates.remove(path);
            }
        }
        let mut by_root: std::collections::BTreeMap<String, usize> = Default::default();
        for (root, _) in &removed {
            *by_root.entry(root.clone()).or_insert(0) += 1;
        }
        for (root, count) in by_root {
            let noun = if count == 1 { "file" } else { "files" };
            self.log(
                "cleanup",
                format!("removed {count} stale Syncthing temp {noun} in {root}"),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_temp_files() {
        assert_eq!(
            temp_path(Path::new("/r/.git/objects/ab/cdef")).unwrap(),
            Path::new("/r/.git/objects/ab/.syncthing.cdef.tmp")
        );
        assert_eq!(temp_path(Path::new("/r/.syncthing.x.tmp")), None);
        assert!(is_temp_name(Path::new("/r/.syncthing.cdef.tmp")));
        assert!(!is_temp_name(Path::new("/r/cdef.tmp")));
        assert!(!is_temp_name(Path::new("/r/.syncthing..tmp")));
    }
}
