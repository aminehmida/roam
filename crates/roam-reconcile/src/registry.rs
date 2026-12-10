//! The context registry: which contexts exist, on any machine.
//!
//! A machine that should receive a sync root cannot read its
//! `.roam/roam.toml` before the first sync, so the registry carries what a
//! newcomer needs: the path and the `machines` list.
//!
//! # Layout
//!
//! ```text
//! ~/.roam/contexts/<folder id>/<machine>.toml
//! ```
//!
//! One file per context *and per writing machine*. The control folder syncs
//! to every machine, and two machines may register or share the same
//! context while apart. With one shared list, or one file per context, that
//! would be a sync conflict in the control folder. Here each machine writes
//! only its own files, so they never conflict (the same rule as the machine
//! state files), and readers merge the copies of an entry: the one with the
//! highest `updated` wins. Removal is a tombstone (`removed = true`), not a
//! deleted file, so it also merges.
//!
//! # Which copy of `machines` is right
//!
//! The context's own `roam.toml` is what the user edits; the registry
//! mirrors it. `updated` is the modification time of the `roam.toml` the
//! entry was made from, so on a machine that has the context:
//!
//! - `roam.toml` newer than the entry: the file wins, and [`sync`] refreshes
//!   the entry (the user edited the file by hand);
//! - otherwise the entry wins (another machine shared or unshared, and the
//!   new `roam.toml` has not arrived, or never will because this machine
//!   was unshared).
//!
//! Timestamps come from different machines, so a badly wrong clock can make
//! an older edit win. That is the usual last-writer-wins limit.

use crate::error::{Error, Result};
use crate::util::{mtime_secs, normalize};
use roam_core::config::{self, ContextConfig};
use roam_core::layout::validate_machine_name;
use roam_core::{Context, Layout, paths, transport};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// One context, as the registry knows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    /// Absolute path, the same on every machine (§4).
    pub path: PathBuf,
    /// Mirror of the context's `machines`.
    #[serde(default)]
    pub machines: Vec<String>,
    /// Version of the entry, seconds since the Unix epoch.
    pub updated: i64,
    /// Tombstone: the context was unregistered.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub removed: bool,
}

impl Entry {
    /// Order used to merge copies: the greatest wins. A tombstone beats a
    /// live copy of the same age; the rest only makes ties deterministic.
    fn rank(&self) -> (i64, bool, &[String]) {
        (self.updated, self.removed, &self.machines)
    }
}

fn entry_dir(layout: &Layout, path: &Path) -> PathBuf {
    layout.contexts_dir().join(transport::folder_id(path))
}

fn read_dir_sorted(dir: &Path) -> Result<Vec<PathBuf>> {
    let iter = match std::fs::read_dir(dir) {
        Ok(iter) => iter,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(roam_core::Error::io(dir, e).into()),
    };
    let mut out = Vec::new();
    for item in iter {
        out.push(item.map_err(|e| roam_core::Error::io(dir, e))?.path());
    }
    out.sort();
    Ok(out)
}

/// Is this a registry file roam wrote? Skips temp files and the conflict
/// copies the transport would leave if two machines shared a name.
fn is_entry_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    name.ends_with(".toml") && !name.starts_with('.') && !name.contains(".sync-conflict-")
}

/// Merge the per-machine copies in one entry folder.
fn merged_in(dir: &Path) -> Result<Option<Entry>> {
    let mut best: Option<Entry> = None;
    for file in read_dir_sorted(dir)? {
        if !is_entry_file(&file) {
            continue;
        }
        // A file that vanished between listing and reading is fine; an
        // unreadable one is an error, because a silently missing entry
        // would look like "stop syncing this folder".
        let Some(entry) = config::load::<Entry>(&file)? else {
            continue;
        };
        if best.as_ref().is_none_or(|b| entry.rank() > b.rank()) {
            best = Some(entry);
        }
    }
    Ok(best)
}

/// The merged entry for `path`, tombstones included.
pub fn lookup(layout: &Layout, path: &Path) -> Result<Option<Entry>> {
    merged_in(&entry_dir(layout, path))
}

/// Every live context, sorted by path.
pub fn entries(layout: &Layout) -> Result<Vec<Entry>> {
    let mut by_path = BTreeMap::new();
    for dir in read_dir_sorted(&layout.contexts_dir())? {
        if !dir.is_dir() {
            continue;
        }
        if let Some(entry) = merged_in(&dir)?
            && !entry.removed
        {
            by_path.insert(entry.path.clone(), entry);
        }
    }
    Ok(by_path.into_values().collect())
}

fn write(layout: &Layout, machine: &str, entry: &Entry) -> Result<()> {
    validate_machine_name(machine)?;
    let file = entry_dir(layout, &entry.path).join(format!("{machine}.toml"));
    config::save(&file, entry)?;
    Ok(())
}

fn check_registrable(layout: &Layout, root: &Path) -> Result<()> {
    let bad = |why: &str| Err(Error::Invalid(format!("{}: {why}", root.display())));
    if !root.is_absolute() || normalize(root) != root {
        return bad("a context path must be absolute and normalized");
    }
    if layout.home.starts_with(root) {
        return bad("the home folder is the root context; it cannot be a synced context");
    }
    if root.starts_with(&layout.control_dir) || layout.control_dir.starts_with(root) {
        return bad("the control folder cannot be part of a context");
    }
    Ok(())
}

/// Record the context at `root` (it must have a `.roam/roam.toml`), or
/// refresh its entry after its `machines` changed. `machine` is this
/// machine's name. Returns the entry now in force.
pub fn register(layout: &Layout, machine: &str, root: &Path) -> Result<Entry> {
    check_registrable(layout, root)?;
    let ctx = Context::load(root)?.ok_or_else(|| Error::NotAContext(root.to_path_buf()))?;
    let file_time = mtime_secs(&paths::context_config(root)).unwrap_or(0);
    let current = lookup(layout, root)?;
    let updated = match &current {
        Some(cur) if !cur.removed && cur.machines == ctx.config.machines => return Ok(cur.clone()),
        // An explicit call must win over what is there, tombstones included.
        Some(cur) => file_time.max(cur.updated.saturating_add(1)),
        None => file_time,
    };
    let entry = Entry {
        path: root.to_path_buf(),
        machines: ctx.config.machines,
        updated,
        removed: false,
    };
    write(layout, machine, &entry)?;
    Ok(entry)
}

/// Forget the context at `root` on every machine: each one stops syncing
/// it and keeps its files. Returns `false` if it was not registered.
pub fn unregister(layout: &Layout, machine: &str, root: &Path) -> Result<bool> {
    let Some(current) = lookup(layout, root)? else {
        return Ok(false);
    };
    if current.removed {
        return Ok(false);
    }
    let file_time = mtime_secs(&paths::context_config(root)).unwrap_or(0);
    let tombstone = Entry {
        updated: current.updated.max(file_time).saturating_add(1),
        removed: true,
        ..current
    };
    write(layout, machine, &tombstone)?;
    Ok(true)
}

/// A registry entry next to what this machine has on disk.
#[derive(Debug, Clone, PartialEq)]
pub struct Known {
    pub entry: Entry,
    /// The context's own config, if the context exists on this machine.
    pub local: Option<ContextConfig>,
    /// True when the local `roam.toml` is newer than the entry.
    pub local_is_newer: bool,
}

impl Known {
    /// The `machines` list in force (see the module docs).
    pub fn machines(&self) -> &[String] {
        match &self.local {
            Some(local) if self.local_is_newer => &local.machines,
            _ => &self.entry.machines,
        }
    }
}

/// Every live context with its local config. A context file that cannot be
/// parsed is reported in `warnings` and treated as absent, so one broken
/// file does not stop the other folders from reconciling.
pub fn known(layout: &Layout, warnings: &mut Vec<String>) -> Result<Vec<Known>> {
    let mut out = Vec::new();
    for entry in entries(layout)? {
        let file = paths::context_config(&entry.path);
        let local = match config::load::<ContextConfig>(&file) {
            Ok(local) => local,
            Err(e) => {
                warnings.push(format!("{e}; using the registry entry instead"));
                None
            }
        };
        let local_is_newer =
            local.is_some() && mtime_secs(&file).is_some_and(|t| t > entry.updated);
        out.push(Known {
            entry,
            local,
            local_is_newer,
        });
    }
    Ok(out)
}

/// Bring the registry and the local context files back in line. Called by
/// the reconciler before it computes the desired state (never in a dry
/// run). Returns the paths it changed something for.
///
/// - Local `roam.toml` newer, `machines` differ: refresh the entry.
/// - Entry in force and it no longer lists this machine while the local
///   file still does: rewrite the local `machines`. This machine was
///   unshared, so the corrected file will never arrive by sync, and a stale
///   list would re-share the folder the next time the file is edited.
pub fn sync(layout: &Layout, machine: &str) -> Result<Vec<PathBuf>> {
    let mut changed = Vec::new();
    let mut warnings = Vec::new();
    for item in known(layout, &mut warnings)? {
        let Some(local) = &item.local else { continue };
        if local.machines == item.entry.machines {
            continue;
        }
        let file = paths::context_config(&item.entry.path);
        if item.local_is_newer {
            let entry = Entry {
                machines: local.machines.clone(),
                updated: mtime_secs(&file).unwrap_or(item.entry.updated),
                ..item.entry.clone()
            };
            write(layout, machine, &entry)?;
            changed.push(entry.path);
        } else if !item.entry.machines.iter().any(|m| m == machine)
            && local.machines.iter().any(|m| m == machine)
        {
            let fixed = ContextConfig {
                machines: item.entry.machines.clone(),
                ..local.clone()
            };
            config::save(&file, &fixed)?;
            // Saving made the file newer than the entry; record that this
            // content is the entry's, so the file does not "win" later.
            let entry = Entry {
                updated: mtime_secs(&file)
                    .unwrap_or(item.entry.updated)
                    .max(item.entry.updated),
                ..item.entry.clone()
            };
            write(layout, machine, &entry)?;
            changed.push(entry.path);
        }
    }
    Ok(changed)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    pub(crate) fn layout(tmp: &Path) -> Layout {
        let home = tmp.canonicalize().unwrap();
        let layout = Layout::new(&home, home.join(".roam"));
        std::fs::create_dir_all(&layout.control_dir).unwrap();
        layout
    }

    /// Create a context and give its config a known modification time.
    pub(crate) fn make_context(root: &Path, machines: &[&str], exclude: &[&str], mtime: i64) {
        let cfg = ContextConfig {
            machines: machines.iter().map(|m| m.to_string()).collect(),
            exclude: exclude.iter().map(|m| m.to_string()).collect(),
            ..ContextConfig::default()
        };
        let file = paths::context_config(root);
        config::save(&file, &cfg).unwrap();
        set_mtime(&file, mtime);
    }

    pub(crate) fn set_mtime(file: &Path, secs: i64) {
        let f = std::fs::File::options().write(true).open(file).unwrap();
        f.set_modified(UNIX_EPOCH + Duration::from_secs(secs as u64))
            .unwrap();
    }

    #[test]
    fn register_lookup_unregister() {
        let tmp = tempfile::tempdir().unwrap();
        let l = layout(tmp.path());
        let acme = l.home.join("src/acme");
        assert!(matches!(
            register(&l, "laptop", &acme),
            Err(Error::NotAContext(_))
        ));
        make_context(&acme, &["laptop", "desktop"], &[], 1000);

        let entry = register(&l, "laptop", &acme).unwrap();
        assert_eq!(entry.updated, 1000);
        assert_eq!(entry.machines, ["laptop", "desktop"]);
        assert_eq!(entries(&l).unwrap(), std::slice::from_ref(&entry));
        // Registering again changes nothing.
        assert_eq!(register(&l, "desktop", &acme).unwrap(), entry);
        assert_eq!(read_dir_sorted(&entry_dir(&l, &acme)).unwrap().len(), 1);

        assert!(unregister(&l, "desktop", &acme).unwrap());
        assert!(!unregister(&l, "desktop", &acme).unwrap());
        assert!(entries(&l).unwrap().is_empty());
        assert!(lookup(&l, &acme).unwrap().unwrap().removed);

        // An explicit register beats the tombstone, even with an old file.
        let again = register(&l, "laptop", &acme).unwrap();
        assert_eq!(again.updated, 1002);
        assert_eq!(entries(&l).unwrap().len(), 1);
    }

    #[test]
    fn rejects_home_and_control_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let l = layout(tmp.path());
        for bad in [
            l.home.clone(),
            l.control_dir.join("profiles"),
            PathBuf::from("relative"),
            l.home.join("a/../b"),
        ] {
            assert!(matches!(
                register(&l, "laptop", &bad),
                Err(Error::Invalid(_))
            ));
        }
    }

    #[test]
    fn copies_from_two_machines_merge_by_age() {
        let tmp = tempfile::tempdir().unwrap();
        let l = layout(tmp.path());
        let acme = l.home.join("src/acme");
        let copy = |machine: &str, machines: &[&str], updated: i64, removed: bool| {
            let entry = Entry {
                path: acme.clone(),
                machines: machines.iter().map(|m| m.to_string()).collect(),
                updated,
                removed,
            };
            write(&l, machine, &entry).unwrap();
        };
        copy("laptop", &["laptop"], 10, false);
        copy("desktop", &["laptop", "desktop"], 20, false);
        assert_eq!(entries(&l).unwrap()[0].machines, ["laptop", "desktop"]);
        // A tombstone wins a tie; junk files are ignored.
        copy("laptop", &["laptop", "desktop"], 20, true);
        let dir = entry_dir(&l, &acme);
        std::fs::write(dir.join("laptop.sync-conflict-20260101-1.toml"), "x").unwrap();
        std::fs::write(dir.join(".laptop.toml.roam-tmp-1"), "x").unwrap();
        assert!(entries(&l).unwrap().is_empty());
        // A corrupt copy is an error, never a silently missing entry.
        std::fs::write(dir.join("other.toml"), "not toml =").unwrap();
        assert!(entries(&l).is_err());
    }

    #[test]
    fn sync_refreshes_entry_from_a_hand_edit() {
        let tmp = tempfile::tempdir().unwrap();
        let l = layout(tmp.path());
        let acme = l.home.join("src/acme");
        make_context(&acme, &["laptop"], &[], 1000);
        register(&l, "laptop", &acme).unwrap();

        make_context(&acme, &["laptop", "desktop"], &[], 2000);
        let mut warnings = Vec::new();
        let k = known(&l, &mut warnings).unwrap();
        assert_eq!(k[0].machines(), ["laptop", "desktop"]);
        assert_eq!(sync(&l, "laptop").unwrap(), std::slice::from_ref(&acme));
        let entry = lookup(&l, &acme).unwrap().unwrap();
        assert_eq!((entry.updated, entry.machines.len()), (2000, 2));
        assert!(sync(&l, "laptop").unwrap().is_empty());
    }

    #[test]
    fn sync_applies_an_unshare_to_the_stale_local_file() {
        let tmp = tempfile::tempdir().unwrap();
        let l = layout(tmp.path());
        let acme = l.home.join("src/acme");
        // This machine (desktop) still has the old file...
        make_context(&acme, &["laptop", "desktop"], &["scratch"], 1000);
        // ...and the laptop unshared it later.
        let entry = Entry {
            path: acme.clone(),
            machines: vec!["laptop".into()],
            updated: 3000,
            removed: false,
        };
        write(&l, "laptop", &entry).unwrap();

        let mut warnings = Vec::new();
        assert_eq!(known(&l, &mut warnings).unwrap()[0].machines(), ["laptop"]);
        assert_eq!(sync(&l, "desktop").unwrap(), std::slice::from_ref(&acme));
        let local = Context::load(&acme).unwrap().unwrap().config;
        assert_eq!(local.machines, ["laptop"]);
        assert_eq!(local.exclude, ["scratch"]);
        // Stable afterwards, and the folder stays unshared.
        assert!(sync(&l, "desktop").unwrap().is_empty());
        assert_eq!(known(&l, &mut warnings).unwrap()[0].machines(), ["laptop"]);
        assert!(warnings.is_empty());
    }

    #[test]
    fn a_member_keeps_its_file_while_the_new_one_is_in_flight() {
        let tmp = tempfile::tempdir().unwrap();
        let l = layout(tmp.path());
        let acme = l.home.join("src/acme");
        make_context(&acme, &["laptop", "desktop"], &[], 1000);
        let entry = Entry {
            path: acme.clone(),
            machines: vec!["laptop".into(), "desktop".into(), "mini".into()],
            updated: 3000,
            removed: false,
        };
        write(&l, "laptop", &entry).unwrap();
        // Desktop is still a member: the entry is in force, the file is
        // left for the transport to update.
        assert!(sync(&l, "desktop").unwrap().is_empty());
        let mut warnings = Vec::new();
        assert_eq!(known(&l, &mut warnings).unwrap()[0].machines().len(), 3);
        assert_eq!(
            Context::load(&acme).unwrap().unwrap().config.machines.len(),
            2
        );
    }
}
