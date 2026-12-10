//! The entry point: resolve one Syncthing conflict file (§12).
//!
//! Every path through here is safe to interrupt and to repeat. The losing
//! version leaves the sync folder only after it is safe somewhere else: in
//! the merged file, under a git ref, or in the private store. A crash in
//! between leaves the conflict file in place, and the next call picks up
//! where the last one stopped and reuses the same record.

use crate::classify::{Kind, TranscriptHint, classify};
use crate::detect::{self, ConflictFile};
use crate::error::{Error, Result, io};
use crate::fsutil;
use crate::git::{self, GitPath, GitRunner};
use crate::jsonl;
use crate::store::{self, How, Origin, Record, Resolution, Side, State, Store};
use std::path::{Path, PathBuf};

/// One conflict file to resolve.
#[derive(Debug, Clone)]
pub struct Request<'a> {
    /// Absolute path of the `*.sync-conflict-*` file.
    pub conflict: &'a Path,
    /// Absolute path of the sync root it is in.
    pub sync_root: &'a Path,
    /// What the tool adapter says about the original path.
    pub hint: TranscriptHint,
    /// This machine's roam name.
    pub local_machine: &'a str,
    /// The machine that wrote the losing version, when the daemon knows.
    /// The file name only names the winner's device. Without this, a
    /// conflict won by another machine is assumed to have lost here, which
    /// holds as long as conflict copies do not sync: Syncthing makes the
    /// copy on the machine whose version lost. One won here has an unnamed
    /// loser.
    pub loser_machine: Option<&'a str>,
    /// A nicer name than the path for lists, such as `claude 049921b8`.
    pub label: Option<&'a str>,
}

/// What the resolver works with.
pub struct Env<'a> {
    pub store: &'a Store,
    /// Device short ID (as in the conflict file's name) → machine name.
    pub machine_of: &'a dyn Fn(&str) -> Option<String>,
    /// Used to refresh a git index after an index conflict. Without it,
    /// [`Outcome::index_needs_refresh`] tells the caller to do it.
    pub git: Option<&'a dyn GitRunner>,
}

/// What was done with the conflict file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Both versions merged into the original; `added` lines came from
    /// the conflict copy.
    Merged { added: usize },
    /// The newest version stays; the other was moved to the store.
    Saved,
    /// The newest commit stays on the branch; the other is kept as a ref.
    RefKept { ref_name: String },
    /// Git bookkeeping: the older copy was deleted.
    Dropped,
    /// Both copies were the same: the conflict copy was deleted.
    Identical,
    /// The conflict file no longer exists. If a record was made from it,
    /// the outcome describes that record.
    AlreadyGone,
}

/// The result of [`resolve`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub conflict_file: PathBuf,
    pub kind: Kind,
    /// `acme/NOTES.md`
    pub display: String,
    pub action: Action,
    /// `desktop's newer kept, yours saved`
    pub detail: String,
    /// The record for `roam conflicts`, when one was made.
    pub record: Option<Record>,
    /// Whether the user should hear about it: something of theirs was set
    /// aside. Merges and dropped bookkeeping are silent.
    pub notify: bool,
    /// A git directory whose index was in conflict and still needs
    /// `git update-index -q --refresh` in its work tree. `None` when no
    /// index was involved or [`Env::git`] already did it.
    pub index_needs_refresh: Option<PathBuf>,
}

impl Outcome {
    /// `acme/NOTES.md (desktop's newer kept, yours saved)`
    pub fn line(&self) -> String {
        format!("{} ({})", self.display, self.detail)
    }
}

/// One line for a notification or `roam status`:
/// `1 conflict: acme/NOTES.md (desktop's newer kept, yours saved)`.
/// Only outcomes worth telling the user about count; `None` if there are
/// none. At most three are spelled out.
pub fn notification(outcomes: &[Outcome]) -> Option<String> {
    let notable: Vec<&Outcome> = outcomes.iter().filter(|o| o.notify).collect();
    let count = notable.len();
    if count == 0 {
        return None;
    }
    let mut parts: Vec<String> = notable.iter().take(3).map(|o| o.line()).collect();
    if count > 3 {
        parts.push(format!("and {} more", count - 3));
    }
    let noun = if count == 1 { "conflict" } else { "conflicts" };
    Some(format!("{count} {noun}: {}", parts.join(", ")))
}

/// Resolve every conflict file under `sync_root`. `hint_for` gets each
/// original's absolute path. One failure does not stop the others.
pub fn resolve_all(
    sync_root: &Path,
    local_machine: &str,
    hint_for: &dyn Fn(&Path) -> TranscriptHint,
    env: &Env,
) -> Result<Vec<Result<Outcome>>> {
    Ok(detect::scan(sync_root)?
        .iter()
        .map(|conflict| {
            resolve(
                &Request {
                    conflict: &conflict.path,
                    sync_root,
                    hint: hint_for(&conflict.original),
                    local_machine,
                    loser_machine: None,
                    label: None,
                },
                env,
            )
        })
        .collect())
}

/// Shared by the resolvers below.
struct Ctx<'a> {
    req: &'a Request<'a>,
    env: &'a Env<'a>,
    conflict: ConflictFile,
    /// The original, relative to the sync root.
    rel: PathBuf,
    /// The conflict file, relative to the sync root.
    rel_conflict: PathBuf,
    root_name: String,
    kind: Kind,
    display: String,
    /// Who wrote the version in place (the winner).
    current_from: Origin,
    /// Who wrote the conflict copy (the loser).
    saved_from: Origin,
}

/// Resolve one conflict file. See the module documentation for the
/// guarantees and DESIGN.md §12 for the rules.
pub fn resolve(req: &Request, env: &Env) -> Result<Outcome> {
    let conflict = detect::parse_path(req.conflict)
        .ok_or_else(|| Error::NotAConflict(req.conflict.to_path_buf()))?;
    let outside = || Error::OutsideRoot {
        path: req.conflict.to_path_buf(),
        root: req.sync_root.to_path_buf(),
    };
    let rel_conflict = req
        .conflict
        .strip_prefix(req.sync_root)
        .map_err(|_| outside())?
        .to_path_buf();
    if !rel_conflict
        .components()
        .all(|c| matches!(c, std::path::Component::Normal(_)))
    {
        return Err(outside());
    }
    let rel = rel_conflict.with_file_name(&conflict.name.original);
    let root_name = req
        .sync_root
        .file_name()
        .map_or_else(|| "root".to_string(), |n| n.to_string_lossy().into_owned());
    let mut kind = classify(&rel, req.hint);
    let git_path = GitPath::parse(&rel);
    // A pack's index or bitmap is only rebuildable from a pack that is the
    // same on both machines; otherwise keep both copies for review.
    if let Some(pack) = git_path
        .as_ref()
        .filter(|_| kind == Kind::GitBookkeeping)
        .and_then(|g| {
            g.pack_of()
                .map(|pack| req.sync_root.join(&g.git_dir).join(pack))
        })
        && !git::pack_is_unchanged(&pack)?
    {
        kind = Kind::Other;
    }
    let display = match (
        req.label,
        git_path.as_ref().and_then(|g| g.branch().map(|b| (g, b))),
    ) {
        (Some(label), _) => label.to_string(),
        (None, Some((g, branch))) => {
            let repo = g.worktree().unwrap_or(&g.git_dir);
            let repo = if repo.as_os_str().is_empty() {
                PathBuf::from(&root_name)
            } else {
                Path::new(&root_name).join(repo)
            };
            format!("{} branch {branch}", repo.display())
        }
        (None, None) => Path::new(&root_name).join(&rel).display().to_string(),
    };
    let (current_from, saved_from) = origins(req, env, conflict.name.device.as_deref());
    let ctx = Ctx {
        req,
        env,
        conflict,
        rel,
        rel_conflict,
        root_name,
        kind,
        display,
        current_from,
        saved_from,
    };

    match std::fs::symlink_metadata(req.conflict) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return Err(Error::NotAFile(req.conflict.to_path_buf())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return ctx.already_gone(),
        Err(e) => return Err(io(req.conflict, e)),
    }

    match (ctx.kind, git_path) {
        (Kind::GitBookkeeping, Some(g)) => ctx.drop_bookkeeping(&g),
        (Kind::GitRef, Some(g)) => ctx.git_ref(&g),
        (Kind::TreeTranscript, _) => ctx.tree(),
        _ => ctx.set_aside(Resolution::NewestKept),
    }
}

/// Who wrote each copy. The device in a conflict file's name is the one
/// that wrote the *winning* version.
fn origins(req: &Request, env: &Env, device: Option<&str>) -> (Origin, Origin) {
    let side_of = |machine: &str| {
        if machine == req.local_machine {
            Side::Mine
        } else {
            Side::Theirs
        }
    };
    let winner_machine = device.and_then(|d| (env.machine_of)(d));
    let current = Origin {
        side: winner_machine.as_deref().map_or(Side::Unknown, side_of),
        machine: winner_machine,
        device: device.map(str::to_string),
    };
    let saved = match (req.loser_machine, current.side) {
        (Some(machine), _) => Origin {
            side: side_of(machine),
            machine: Some(machine.to_string()),
            device: None,
        },
        // Another machine won, so the copy that lost is assumed to be ours.
        (None, Side::Theirs) => Origin {
            side: Side::Mine,
            machine: Some(req.local_machine.to_string()),
            device: None,
        },
        (None, Side::Mine) => Origin {
            side: Side::Theirs,
            machine: None,
            device: None,
        },
        (None, Side::Unknown) => Origin::default(),
    };
    // A hint that the loser is ours settles an unknown winner too.
    let current = match (current.side, saved.side) {
        (Side::Unknown, Side::Mine) => Origin {
            side: Side::Theirs,
            ..current
        },
        _ => current,
    };
    (current, saved)
}

impl Ctx<'_> {
    fn outcome(
        &self,
        action: Action,
        detail: String,
        record: Option<Record>,
        notify: bool,
    ) -> Outcome {
        Outcome {
            conflict_file: self.req.conflict.to_path_buf(),
            kind: self.kind,
            display: self.display.clone(),
            action,
            detail,
            record,
            notify,
            index_needs_refresh: None,
        }
    }

    fn record(
        &self,
        saved: Option<PathBuf>,
        current: &Path,
        resolution: Resolution,
        state: State,
    ) -> Record {
        Record {
            id: 0,
            kind: self.kind,
            sync_root: self.req.sync_root.to_path_buf(),
            path: self.rel.display().to_string(),
            display: self.display.clone(),
            current: current.to_path_buf(),
            conflict_file: self.req.conflict.to_path_buf(),
            saved,
            resolution,
            current_from: self.current_from.clone(),
            saved_from: self.saved_from.clone(),
            conflict_stamp: self.conflict.name.stamp(),
            detected_at: store::now(),
            resolved_at: matches!(state, State::Resolved(_)).then(store::now),
            state,
        }
    }

    /// The conflict file is not there. A repeat of an earlier call, or
    /// another machine resolved it and the deletion synced.
    fn already_gone(&self) -> Result<Outcome> {
        let record = self.env.store.find(self.req.conflict)?;
        let detail = record
            .as_ref()
            .map_or_else(|| "already resolved".to_string(), Record::summary);
        let mut outcome = self.outcome(Action::AlreadyGone, detail, record, false);
        if let Some(record) = &outcome.record {
            outcome.display = record.display.clone();
            outcome.kind = record.kind;
        }
        Ok(outcome)
    }

    /// `.git/index`, `FETCH_HEAD`, `ORIG_HEAD`, `logs/**`: the conflict
    /// copy is the older one, and git rebuilds what it needs.
    fn drop_bookkeeping(&self, git_path: &GitPath) -> Result<Outcome> {
        fsutil::remove(self.req.conflict)?;
        let mut outcome = self.outcome(
            Action::Dropped,
            "older copy dropped".to_string(),
            None,
            false,
        );
        if git_path.is_index() {
            let refreshed = match (self.env.git, git_path.worktree()) {
                (Some(runner), Some(worktree)) => {
                    git::refresh_index(&self.req.sync_root.join(worktree), runner).is_ok()
                }
                _ => false,
            };
            if !refreshed {
                outcome.index_needs_refresh = Some(self.req.sync_root.join(&git_path.git_dir));
            }
        }
        Ok(outcome)
    }

    /// `.git/refs/heads/**`: the newest commit stays on the branch and the
    /// other stays reachable under `refs/roam/conflicts`.
    fn git_ref(&self, git_path: &GitPath) -> Result<Outcome> {
        let lost = std::fs::read(self.req.conflict).map_err(|e| io(self.req.conflict, e))?;
        let current = fsutil::read_opt(&self.conflict.original)?;
        let (Some(oid), Some(branch)) = (git::parse_ref_content(&lost), git_path.branch()) else {
            // Not a plain object ID (a symbolic ref, a damaged file).
            return self.set_aside(Resolution::NewestKept);
        };
        if current.as_deref().and_then(git::parse_ref_content) == Some(oid) {
            fsutil::remove(self.req.conflict)?;
            return Ok(self.outcome(
                Action::Identical,
                "same commit on both".to_string(),
                None,
                false,
            ));
        }
        let git_dir = self.req.sync_root.join(&git_path.git_dir);
        let machine = self.saved_from.machine.as_deref().unwrap_or("unknown");
        let Ok(ref_name) = git::keep_ref(&git_dir, machine, branch, oid) else {
            // The ref could not be written (a file where a folder must be,
            // a read-only repo): the store always works.
            return self.set_aside(Resolution::NewestKept);
        };
        let resolution = Resolution::RefKept {
            ref_name: ref_name.clone(),
            branch_deleted: current.is_none(),
        };
        let record = self.env.store.upsert(self.record(
            Some(git_dir.join(&ref_name)),
            &self.conflict.original,
            resolution,
            State::Open,
        ))?;
        fsutil::remove(self.req.conflict)?;
        let detail = record.summary();
        Ok(self.outcome(Action::RefKept { ref_name }, detail, Some(record), true))
    }

    /// A tree-shaped transcript: union of both versions.
    fn tree(&self) -> Result<Outcome> {
        let original = &self.conflict.original;
        let stat = |p: &Path| {
            std::fs::metadata(p)
                .ok()
                .map(|m| (m.len(), m.modified().ok()))
        };
        let mut attempt = 0;
        let merged = loop {
            let before = stat(original);
            let Some(current) = fsutil::read_opt(original)? else {
                // The newest change deleted the session: keep the copy.
                return self.set_aside(Resolution::DeletionKept);
            };
            let other = std::fs::read(self.req.conflict).map_err(|e| io(self.req.conflict, e))?;
            let merged = jsonl::merge_tree(&current, &other);
            if merged.bytes == current {
                break merged;
            }
            // The agent may be appending right now: only replace the file
            // we read. A change in between means read again.
            attempt += 1;
            if stat(original) != before && attempt < 5 {
                continue;
            }
            let mode = fsutil::mode_of(original).unwrap_or(0o600);
            fsutil::write_atomic(original, &merged.bytes, mode)?;
            break merged;
        };
        let resolution = Resolution::Merged {
            added: merged.added,
        };
        if merged.shadowed > 0 {
            // Some entry exists on both sides with different content, and
            // only one version fits in the file: keep the whole other copy.
            return self.set_aside(resolution);
        }
        let record = self.env.store.upsert(self.record(
            None,
            original,
            resolution,
            State::Resolved(How::Auto),
        ))?;
        fsutil::remove(self.req.conflict)?;
        let detail = record.summary();
        Ok(self.outcome(
            Action::Merged {
                added: merged.added,
            },
            detail,
            Some(record),
            false,
        ))
    }

    /// Everything else: the newest stays (Syncthing already did that) and
    /// the conflict copy moves to the private store.
    fn set_aside(&self, resolution: Resolution) -> Result<Outcome> {
        let original = &self.conflict.original;
        let original_exists = fsutil::exists(original);
        if original_exists
            && matches!(resolution, Resolution::NewestKept)
            && std::fs::metadata(original).is_ok_and(|m| m.is_file())
            && fsutil::files_equal(original, self.req.conflict)?
        {
            fsutil::remove(self.req.conflict)?;
            return Ok(self.outcome(
                Action::Identical,
                "both copies identical".to_string(),
                None,
                false,
            ));
        }
        let resolution = match resolution {
            Resolution::NewestKept if !original_exists => Resolution::DeletionKept,
            other => other,
        };
        let store = self.env.store;
        let dest = store.saved_path(
            &self.conflict.name.iso_date(),
            &self.root_name,
            &self.rel_conflict,
        )?;
        // Record first, then move: a crash in between leaves the conflict
        // file in place and a record that the next call completes.
        let mut record =
            store.upsert(self.record(Some(dest.clone()), original, resolution, State::Open))?;
        let moved = fsutil::move_private(self.req.conflict, &dest)?;
        if moved != dest {
            record.saved = Some(moved);
            record = store.upsert(record)?;
        }
        let action = match &record.resolution {
            Resolution::Merged { added } => Action::Merged { added: *added },
            _ => Action::Saved,
        };
        let detail = record.summary();
        Ok(self.outcome(action, detail, Some(record), true))
    }
}
