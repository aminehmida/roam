//! Conflict files (DESIGN.md §12): found through transport events and
//! scans, resolved with `roam-conflicts`.
//!
//! The reconciler keeps `*.sync-conflict-*` files out of sync, so a
//! conflict copy exists only on the machine where Syncthing made it, and
//! that machine resolves it. Copies that synced before that rule (they
//! arrive from a peer, or carry this device as the winner) are leftovers:
//! the peer's own resolution can no longer remove them here, so they are
//! resolved here too once they are `peer_conflict_wait` old. Resolving a
//! copy twice only saves a second copy of the losing version.
//!
//! Since the copies are ignored, Syncthing sends no event naming them.
//! It makes one next to the file at the moment it pulls the winning
//! version, so each pulled item's directory is looked at for copies of
//! that name ([`Daemon::copies_beside`]). A sweep of the directories that
//! had pulls in the last hour, every few minutes, catches the rest, and
//! the full scan at start, wake and transport recovery stays the safety
//! net.

use crate::daemon::{Daemon, Waiting, lock, machine_of, secs};
use crate::profiles::transcript;
use roam_conflicts::{Action, Env, Outcome, Request, Store, TranscriptHint};
use roam_profiles::adapter::Merge;
use roam_reconcile::ignores::REBUILDABLE;
use std::path::{Path, PathBuf};

/// How often the directories with recent pulls are looked at again.
const PULLED_SWEEP_EVERY: i64 = 300;
/// How long a directory stays on that list after its last pull.
const PULLED_KEEP: i64 = 3600;
/// Bound on that list.
const PULLED_DIRS_MAX: usize = 5_000;

/// Conflict copies in `dir` (not below it), of `original` or of any file.
fn copies_in(dir: &Path, original: Option<&str>) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = entries
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let Some(parsed) = name.to_str().and_then(roam_conflicts::parse_name) else {
                return false;
            };
            original.is_none_or(|o| parsed.original == o)
        })
        .map(|entry| entry.path())
        .collect();
    out.sort();
    out
}

impl Daemon {
    /// A conflict file was reported by the transport.
    pub(crate) fn conflict_seen(&self, root: &Path, path: &Path, from_peer: bool) {
        if from_peer {
            let now = self.now();
            self.state()
                .peer_conflicts
                .entry(path.to_path_buf())
                .or_insert_with(|| Waiting {
                    root: root.to_path_buf(),
                    first_seen: now,
                });
        } else {
            self.state().peer_conflicts.remove(path);
            self.resolve_conflicts(vec![(root.to_path_buf(), path.to_path_buf())]);
        }
    }

    /// Look for conflict files in every synced folder: at start, after
    /// wake and when the transport came back, since events were missed.
    ///
    /// A file found this way has no event to say where it was made. Its
    /// name carries the device that wrote the *winning* version, and the
    /// copy is made where the losing one was: so a file this device won
    /// was made elsewhere and is treated as arrived from a peer.
    pub fn scan_conflicts(&self) {
        let control_dir = self.inner.layout.control_dir.clone();
        let folders: Vec<PathBuf> = {
            let st = self.state();
            st.folders.iter().map(|f| f.spec.path.clone()).collect()
        };
        let skip = |dir: &Path| {
            REBUILDABLE.iter().any(|name| dir.ends_with(name))
                || dir == control_dir.join("conflicts")
                || dir == control_dir.join("local")
        };
        let mut found = Vec::new();
        for root in folders {
            if !root.is_dir() {
                continue;
            }
            let Ok(copies) = roam_conflicts::scan_with(&root, &skip) else {
                continue;
            };
            found.extend(copies.into_iter().map(|c| (root.clone(), c.path)));
        }
        self.found_copies(found);
    }

    /// Conflict copies found on disk, without an event of their own.
    ///
    /// The name carries the device that wrote the *winning* version, and
    /// the copy is made where the losing one was: a copy this device won
    /// is a leftover that synced in from a peer, and waits; the others
    /// were made here and are resolved now. A folder copy cannot be
    /// resolved file by file: it is reported once and left in place.
    pub(crate) fn found_copies(&self, found: Vec<(PathBuf, PathBuf)>) {
        if found.is_empty() {
            return;
        }
        let now = self.now();
        let own = self.state().own_device(&self.inner.machine);
        let mut mine = Vec::new();
        let mut folders = Vec::new();
        {
            let mut st = self.state();
            for (root, path) in found {
                let Some(conflict) = roam_conflicts::parse_path(&path) else {
                    continue;
                };
                if st.peer_conflicts.contains_key(&path) || st.deferred.contains_key(&path) {
                    continue;
                }
                if path.is_dir() {
                    if st.dir_conflicts.insert(path.clone()) {
                        folders.push((root, conflict));
                    }
                    continue;
                }
                let won_here = match (&conflict.name.device, &own) {
                    (Some(device), Some(own)) => own.starts_with(device.as_str()),
                    _ => false,
                };
                if won_here {
                    st.peer_conflicts.insert(
                        path,
                        Waiting {
                            root,
                            first_seen: now,
                        },
                    );
                } else {
                    mine.push((root, path));
                }
            }
        }
        for (root, conflict) in folders {
            let rel = |p: &Path| {
                let shown = p.strip_prefix(&root).unwrap_or(p);
                Path::new(&crate::daemon::dir_name(&root))
                    .join(shown)
                    .display()
                    .to_string()
            };
            let text = format!(
                "folder conflict: {} kept, the other version is in {}; merge by hand",
                rel(&conflict.original),
                rel(&conflict.path)
            );
            self.log("conflict", &text);
            let _ = self.inner.platform.notify("roam", &text);
        }
        self.resolve_conflicts(mine);
    }

    /// An item of `folder` was pulled: look in its directory for conflict
    /// copies of its name, and, for a directory, inside it. Remembers the
    /// directory for the fallback sweep.
    pub(crate) fn copies_beside(&self, folder: &str, rel: &str) {
        let rel = rel.trim_matches('/');
        if rel.is_empty() || rel.split('/').any(|p| p == ".." || p == ".") {
            return;
        }
        let root = {
            let st = self.state();
            match st.folders.iter().find(|f| f.spec.id == folder) {
                Some(f) => f.spec.path.clone(),
                None => return,
            }
        };
        let path = root.join(rel);
        let (Some(dir), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str()))
        else {
            return;
        };
        if roam_conflicts::is_conflict(&path) {
            return; // A leftover copy announced itself; see `conflict_seen`.
        }
        let now = self.now();
        {
            let mut st = self.state();
            let known = st.pulled_dirs.contains_key(dir);
            if known || st.pulled_dirs.len() < PULLED_DIRS_MAX {
                st.pulled_dirs
                    .insert(dir.to_path_buf(), (root.clone(), now));
            }
        }
        // The winner may be a deletion: the original is gone and the copy
        // holds the change that lost, so it is found by name alone.
        let mut found: Vec<(PathBuf, PathBuf)> = copies_in(dir, Some(name))
            .into_iter()
            .map(|p| (root.clone(), p))
            .collect();
        if path.is_dir() {
            found.extend(
                copies_in(&path, None)
                    .into_iter()
                    .map(|p| (root.clone(), p)),
            );
        }
        self.found_copies(found);
    }

    /// The fallback: every few minutes, look again in the directories that
    /// had a pull in the last hour. Bounded by `PULLED_DIRS_MAX`.
    pub(crate) fn sweep_pulled_dirs(&self, now: i64) {
        let dirs: Vec<(PathBuf, PathBuf)> = {
            let mut st = self.state();
            if st.pulled_dirs.is_empty()
                || st
                    .last_pulled_sweep
                    .is_some_and(|at| now - at < PULLED_SWEEP_EVERY)
            {
                return;
            }
            st.last_pulled_sweep = Some(now);
            st.pulled_dirs.retain(|_, (_, at)| now - *at <= PULLED_KEEP);
            st.pulled_dirs
                .iter()
                .map(|(dir, (root, _))| (root.clone(), dir.clone()))
                .collect()
        };
        let found = dirs
            .into_iter()
            .flat_map(|(root, dir)| {
                copies_in(&dir, None)
                    .into_iter()
                    .map(move |p| (root.clone(), p))
            })
            .collect();
        self.found_copies(found);
    }

    /// Remember that `folder` pulled something (for freshness).
    pub(crate) fn note_pull(&self, folder: &str) {
        let mut st = self.state();
        st.pull_seq += 1;
        let seq = st.pull_seq;
        st.folder_pulls.insert(folder.to_string(), seq);
        st.refresh_wanted = true;
    }

    /// Retry transcript merges that waited for a quiet session file, and
    /// take over conflict files a peer left behind.
    pub(crate) fn check_waiting_conflicts(&self, now: i64) {
        let wait = secs(self.inner.opts.peer_conflict_wait);
        let mut due: Vec<(PathBuf, PathBuf)> = Vec::new();
        {
            let mut st = self.state();
            due.extend(
                st.deferred
                    .iter()
                    .map(|(file, root)| (root.clone(), file.clone())),
            );
            let old: Vec<(PathBuf, Waiting)> = st
                .peer_conflicts
                .iter()
                .filter(|(_, waiting)| now - waiting.first_seen >= wait)
                .map(|(path, waiting)| (path.clone(), waiting.clone()))
                .collect();
            for (path, waiting) in old {
                st.peer_conflicts.remove(&path);
                due.push((waiting.root, path));
            }
        }
        // Resolved elsewhere: the deletion synced.
        let gone: Vec<PathBuf> = {
            let st = self.state();
            st.peer_conflicts
                .keys()
                .filter(|path| !path.exists())
                .cloned()
                .collect()
        };
        if !gone.is_empty() {
            let mut st = self.state();
            for path in &gone {
                st.peer_conflicts.remove(path);
            }
            st.refresh_wanted = true;
        }
        if !due.is_empty() {
            self.resolve_conflicts(due);
        }
    }

    fn recently_modified(&self, path: &Path, now: i64) -> bool {
        let Ok(modified) = std::fs::metadata(path).and_then(|m| m.modified()) else {
            return false;
        };
        let Ok(at) = modified.duration_since(std::time::UNIX_EPOCH) else {
            return false;
        };
        let at = i64::try_from(at.as_secs()).unwrap_or(i64::MAX);
        now.saturating_sub(at) < secs(self.inner.opts.transcript_quiet)
    }

    /// Resolve `(sync root, conflict file)` pairs, one at a time across the
    /// whole daemon. Outcomes go to the event log; the ones that set
    /// something of the user's aside also become one notification.
    pub(crate) fn resolve_conflicts(&self, items: Vec<(PathBuf, PathBuf)>) {
        if items.is_empty() {
            return;
        }
        let inner = &*self.inner;
        let _guard = lock(&inner.conflict_lock);
        let (control, owned) = {
            let st = self.state();
            (st.control.clone(), st.owned.clone())
        };
        let store = Store::at(inner.layout.conflicts_dir());
        let machine_of = |device: &str| machine_of(&control, device);
        let git: &dyn roam_conflicts::GitRunner = inner.opts.git.as_ref();
        let env = Env {
            store: &store,
            machine_of: &machine_of,
            git: Some(git),
        };
        let now = self.now();
        let mut outcomes: Vec<Outcome> = Vec::new();
        for (root, file) in items {
            let Some(conflict) = roam_conflicts::parse_path(&file) else {
                continue;
            };
            let found = transcript(&owned, &conflict.original);
            let hint = match &found {
                Some(t) if t.merge == Merge::JsonlTree => TranscriptHint::Tree,
                Some(_) => TranscriptHint::Linear,
                None => TranscriptHint::None,
            };
            // An agent is writing the session right now: merging under it
            // would race with its appends.
            if found.is_some() && self.recently_modified(&conflict.original, now) {
                self.state().deferred.insert(file, root);
                continue;
            }
            let label = found.map(|t| {
                let short: String = t.id.chars().take(8).collect();
                format!("{} {short}", t.tool)
            });
            let request = Request {
                conflict: &file,
                sync_root: &root,
                hint,
                local_machine: &inner.machine,
                loser_machine: None,
                label: label.as_deref(),
            };
            // Both copies went on without the other: whichever this
            // machine's open window holds, the merge has turns it lacks.
            let diverged = hint == TranscriptHint::Tree && diverged(&conflict.original, &file);
            let result = roam_conflicts::resolve(&request, &env);
            {
                let mut st = self.state();
                st.deferred.remove(&file);
                st.peer_conflicts.remove(&file);
            }
            match result {
                Ok(outcome) => {
                    if outcome.action != Action::AlreadyGone {
                        self.log("conflict", outcome.line());
                    }
                    if diverged && matches!(outcome.action, Action::Merged { .. }) {
                        let peer = self.peer_of(&control, conflict.name.device.as_deref());
                        let mut st = self.state();
                        for session in st.sessions.values_mut() {
                            if session.path == conflict.original && session.stale.is_none() {
                                session.stale = Some((peer.clone(), now));
                            }
                        }
                    }
                    outcomes.push(outcome);
                }
                // Left in place; the next scan tries again.
                Err(e) => self.log("conflict", format!("{}: not resolved: {e}", file.display())),
            }
        }
        if let Some(text) = roam_conflicts::notification(&outcomes) {
            let _ = inner.platform.notify("roam", &text);
        }
        let counts = store.pending().ok().map(|records| {
            let mut counts = std::collections::BTreeMap::new();
            for record in records {
                *counts.entry(record.sync_root).or_insert(0) += 1;
            }
            counts
        });
        let mut st = self.state();
        if let Some(counts) = counts {
            st.conflicts = counts;
        }
        st.refresh_wanted = true;
    }

    /// The other machine of a conflict, from the device Syncthing named
    /// it after (that can be this machine: then the only other one).
    fn peer_of(&self, control: &roam_core::config::ControlConfig, device: Option<&str>) -> String {
        let me = &self.inner.machine;
        if let Some(name) = device.and_then(|d| machine_of(control, d))
            && name != *me
        {
            return name;
        }
        let mut others = control.machines.keys().filter(|m| *m != me);
        match (others.next(), others.next()) {
            (Some(only), None) => only.clone(),
            _ => "another machine".to_string(),
        }
    }
}

/// Whether each of two transcripts has entries the other lacks.
fn diverged(original: &Path, conflict: &Path) -> bool {
    let ids = |p: &Path| -> Option<std::collections::HashSet<String>> {
        let bytes = std::fs::read(p).ok()?;
        Some(
            roam_conflicts::jsonl::entry_ids(&bytes)
                .into_iter()
                .collect(),
        )
    };
    match (ids(original), ids(conflict)) {
        (Some(a), Some(b)) => !a.is_subset(&b) && !b.is_subset(&a),
        _ => false,
    }
}
