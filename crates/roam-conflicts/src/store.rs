//! The record store behind `roam conflicts` (list / diff / take / done).
//!
//! It lives in `roam_core::paths::conflicts_dir()`: `index.json` plus the
//! saved copies under `<date>/<sync root name>/<path>`. The folder never
//! syncs, directories are 0700 and files 0600 (§19).

use crate::classify::Kind;
use crate::diff;
use crate::error::{Error, Result, io};
use crate::fsutil;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::path::{Path, PathBuf};

const INDEX: &str = "index.json";
const LOCK: &str = "index.lock";

/// Whose version a copy is, seen from this machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    /// Written on this machine.
    Mine,
    /// Written on another machine.
    Theirs,
    #[default]
    Unknown,
}

/// Where one of the two copies came from.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Origin {
    pub side: Side,
    /// roam machine name, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    /// Transport device short ID, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
}

/// What the resolver did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Resolution {
    /// The newest version stayed in place; the other one was saved.
    NewestKept,
    /// The newest change was a deletion; the surviving copy was saved.
    DeletionKept,
    /// Both versions were merged into the file. `added` lines came from
    /// the other copy.
    Merged { added: usize },
    /// The newest commit stayed on the branch; the other one is kept
    /// under `ref_name`. With `branch_deleted`, the newest change was the
    /// branch's deletion.
    RefKept {
        ref_name: String,
        #[serde(default)]
        branch_deleted: bool,
    },
}

/// How a record was closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum How {
    /// By the resolver, with nothing left to decide (a merge).
    Auto,
    Mine,
    Theirs,
    Saved,
    Current,
    /// `roam conflicts done` after a manual edit.
    Manual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// Waiting for the user to look at it.
    Open,
    Resolved(How),
}

/// Which copy `take` puts in place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Take {
    /// `--mine`: the version written on this machine.
    Mine,
    /// `--theirs`: the version written elsewhere.
    Theirs,
    /// The saved copy, whoever wrote it.
    Saved,
    /// The copy already in place.
    Current,
}

/// One conflict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    /// The number shown by `roam conflicts`. Never reused or renumbered.
    pub id: u64,
    pub kind: Kind,
    pub sync_root: PathBuf,
    /// The original's path relative to the sync root.
    pub path: String,
    /// Short name for lists and notifications: `acme/NOTES.md`.
    pub display: String,
    /// The copy in place (the original path, or the branch ref file).
    pub current: PathBuf,
    /// The Syncthing conflict file this record was made from. It is gone
    /// once resolved; it identifies the record so a repeat is a no-op.
    pub conflict_file: PathBuf,
    /// The other copy: a file in the store, or the kept ref's file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved: Option<PathBuf>,
    pub resolution: Resolution,
    pub current_from: Origin,
    pub saved_from: Origin,
    /// `YYYYMMDD-HHMMSS` from the conflict file's name.
    pub conflict_stamp: String,
    /// Seconds since the Unix epoch.
    pub detected_at: i64,
    pub state: State,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<i64>,
}

impl Record {
    pub fn is_open(&self) -> bool {
        self.state == State::Open
    }

    /// What happened, for the list and the notification:
    /// `desktop's newer kept, yours saved`.
    pub fn summary(&self) -> String {
        let owner = |o: &Origin| match (o.side, &o.machine) {
            (Side::Mine, _) => Some("your".to_string()),
            (_, Some(machine)) => Some(format!("{machine}'s")),
            _ => None,
        };
        let owner_s =
            |o: &Origin| owner(o).map(|s| if s == "your" { "yours".to_string() } else { s });
        match &self.resolution {
            Resolution::NewestKept => {
                match (owner(&self.current_from), owner_s(&self.saved_from)) {
                    (Some(kept), Some(saved)) => format!("{kept} newer kept, {saved} saved"),
                    (Some(kept), None) => format!("{kept} newer kept, the other saved"),
                    (None, Some(saved)) => format!("newer kept, {saved} saved"),
                    (None, None) => "newer kept, the other saved".to_string(),
                }
            }
            Resolution::DeletionKept => {
                let saved = owner(&self.saved_from).unwrap_or("the".to_string());
                match (self.current_from.side, &self.current_from.machine) {
                    (Side::Mine, _) => format!("deleted here, {saved} copy saved"),
                    (_, Some(machine)) => format!("deleted on {machine}, {saved} copy saved"),
                    _ => format!("deleted, {saved} copy saved"),
                }
            }
            Resolution::Merged { .. } if self.saved.is_some() => {
                "merged, differing copy saved".to_string()
            }
            Resolution::Merged { .. } => "merged ✓".to_string(),
            Resolution::RefKept {
                ref_name,
                branch_deleted,
            } => {
                let winner = match (
                    self.current_from.side,
                    &self.current_from.machine,
                    branch_deleted,
                ) {
                    (Side::Mine, _, false) => "yours won".to_string(),
                    (_, Some(machine), false) => format!("{machine} won"),
                    (_, _, false) => "newer won".to_string(),
                    (Side::Mine, _, true) => "branch deleted here".to_string(),
                    (_, Some(machine), true) => format!("branch deleted on {machine}"),
                    (_, _, true) => "branch deleted".to_string(),
                };
                let kept = owner_s(&self.saved_from).unwrap_or_else(|| "the other".to_string());
                let short = ref_name.strip_prefix("refs/").unwrap_or(ref_name);
                format!("{winner}, {kept} kept as {short}")
            }
        }
    }
}

/// What `diff` shows: from the saved copy to the copy in place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffOutput {
    Identical,
    /// Unified diff, `---` the saved copy, `+++` the copy in place.
    Text(String),
    /// At least one side is not text: sizes in bytes (`None`: missing).
    Binary {
        saved_size: Option<u64>,
        current_size: Option<u64>,
    },
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Index {
    version: u32,
    next_id: u64,
    records: Vec<Record>,
}

/// The store. Cheap to create; every call reads the index afresh, and
/// changes are made under a file lock, so the daemon and the CLI can use
/// it at the same time.
#[derive(Debug, Clone)]
pub struct Store {
    dir: PathBuf,
}

pub(crate) fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

impl Store {
    /// The store in `roam_core::paths::conflicts_dir()`.
    pub fn open_default() -> Result<Store> {
        Ok(Store::at(roam_core::paths::conflicts_dir()?))
    }

    /// A store in another folder (tests).
    pub fn at(dir: impl Into<PathBuf>) -> Store {
        Store { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn index_path(&self) -> PathBuf {
        self.dir.join(INDEX)
    }

    fn load(&self) -> Result<Index> {
        let path = self.index_path();
        match fsutil::read_opt(&path)? {
            None => Ok(Index {
                version: 1,
                next_id: 1,
                records: Vec::new(),
            }),
            Some(bytes) => serde_json::from_slice(&bytes).map_err(|e| {
                Error::Core(roam_core::Error::Json {
                    path,
                    message: e.to_string(),
                })
            }),
        }
    }

    fn save(&self, index: &Index) -> Result<()> {
        let path = self.index_path();
        let bytes = serde_json::to_vec_pretty(index).map_err(|e| {
            Error::Core(roam_core::Error::Json {
                path: path.clone(),
                message: e.to_string(),
            })
        })?;
        fsutil::write_atomic(&path, &bytes, 0o600)
    }

    /// Run `change` on the index under the store's lock and save it.
    fn update<T>(&self, change: impl FnOnce(&mut Index) -> Result<T>) -> Result<T> {
        fsutil::create_private_dirs(&self.dir, &self.dir)?;
        let lock_path = self.dir.join(LOCK);
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .map_err(|e| io(&lock_path, e))?;
        File::lock(&lock).map_err(|e| io(&lock_path, e))?;
        let mut index = self.load()?;
        let out = change(&mut index)?;
        self.save(&index)?;
        Ok(out) // The lock is released when `lock` closes.
    }

    /// Every record, oldest first.
    pub fn list(&self) -> Result<Vec<Record>> {
        Ok(self.load()?.records)
    }

    /// Records still waiting for the user.
    pub fn pending(&self) -> Result<Vec<Record>> {
        Ok(self.list()?.into_iter().filter(Record::is_open).collect())
    }

    pub fn get(&self, id: u64) -> Result<Record> {
        self.list()?
            .into_iter()
            .find(|r| r.id == id)
            .ok_or(Error::NoSuchRecord(id))
    }

    /// The record made from this conflict file, if any.
    pub fn find(&self, conflict_file: &Path) -> Result<Option<Record>> {
        Ok(self
            .list()?
            .into_iter()
            .find(|r| r.conflict_file == conflict_file))
    }

    /// Add `record`, or replace the one made from the same conflict file,
    /// keeping its number. `record.id` is ignored. Returns the stored one.
    pub(crate) fn upsert(&self, mut record: Record) -> Result<Record> {
        self.update(|index| {
            match index
                .records
                .iter_mut()
                .find(|r| r.conflict_file == record.conflict_file)
            {
                Some(existing) => {
                    record.id = existing.id;
                    record.detected_at = existing.detected_at;
                    *existing = record.clone();
                }
                None => {
                    record.id = index.next_id.max(1);
                    index.next_id = record.id + 1;
                    index.records.push(record.clone());
                }
            }
            Ok(record)
        })
    }

    /// Where the saved copy of a conflict file goes:
    /// `<store>/<YYYY-MM-DD>/<sync root name>/<conflict file's path in the
    /// root>`. The folders are created, private.
    pub(crate) fn saved_path(
        &self,
        iso_date: &str,
        root_name: &str,
        rel_conflict: &Path,
    ) -> Result<PathBuf> {
        let path = self.dir.join(iso_date).join(root_name).join(rel_conflict);
        fsutil::create_private_dirs(&self.dir, path.parent().unwrap_or(&self.dir))?;
        Ok(path)
    }

    /// `roam conflicts diff <id>`: from the saved copy to the copy in place.
    pub fn diff(&self, id: u64) -> Result<DiffOutput> {
        let record = self.get(id)?;
        let saved_path = record
            .saved
            .as_ref()
            .ok_or_else(|| Error::NoSavedCopy(id, record.summary()))?;
        let saved = fsutil::read_opt(saved_path)?;
        let current = fsutil::read_opt(&record.current)?;
        if saved == current {
            return Ok(DiffOutput::Identical);
        }
        let text = |b: &Option<Vec<u8>>| b.as_deref().is_none_or(diff::is_text);
        if !text(&saved) || !text(&current) {
            return Ok(DiffOutput::Binary {
                saved_size: saved.map(|b| b.len() as u64),
                current_size: current.map(|b| b.len() as u64),
            });
        }
        let label = |what: &str, o: &Origin, missing: bool| {
            let who = match (o.side, &o.machine) {
                (Side::Mine, _) => ", yours".to_string(),
                (_, Some(machine)) => format!(", {machine}'s"),
                _ => String::new(),
            };
            let gone = if missing { ", missing" } else { "" };
            format!("{} ({what}{who}{gone})", record.display)
        };
        let as_str = |b: &Option<Vec<u8>>| {
            String::from_utf8_lossy(b.as_deref().unwrap_or_default()).into_owned()
        };
        Ok(DiffOutput::Text(diff::unified(
            &label("saved", &record.saved_from, saved.is_none()),
            &as_str(&saved),
            &label("current", &record.current_from, current.is_none()),
            &as_str(&current),
            3,
        )))
    }

    /// `roam conflicts take <id> --mine|--theirs`: put the chosen version
    /// in place and keep the other one as the saved copy.
    ///
    /// When the chosen version is the saved copy, the two files are
    /// exchanged crash-safely (see `fsutil::swap_files`); if the file in
    /// place was deleted, the saved copy is restored and kept. When the
    /// chosen version is already in place nothing moves. Either way the
    /// record is closed. Repeating a `take` is a no-op.
    pub fn take(&self, id: u64, which: Take) -> Result<Record> {
        self.update(|index| {
            let record = index
                .records
                .iter_mut()
                .find(|r| r.id == id)
                .ok_or(Error::NoSuchRecord(id))?;
            let (saved_side, current_side) = (record.saved_from.side, record.current_from.side);
            let want_saved = match which {
                Take::Saved => true,
                Take::Current => false,
                Take::Mine | Take::Theirs => {
                    let (wanted, unwanted) = match which {
                        Take::Mine => (Side::Mine, Side::Theirs),
                        _ => (Side::Theirs, Side::Mine),
                    };
                    if saved_side == wanted
                        || (saved_side == Side::Unknown && current_side == unwanted)
                    {
                        true
                    } else if current_side == wanted
                        || (current_side == Side::Unknown && saved_side == unwanted)
                    {
                        false
                    } else {
                        return Err(Error::UnknownSide(id));
                    }
                }
            };
            if want_saved {
                let saved = record
                    .saved
                    .clone()
                    .ok_or_else(|| Error::NoSavedCopy(id, record.summary()))?;
                if !fsutil::exists(&saved) {
                    return Err(Error::Missing(saved));
                }
                if fsutil::exists(&record.current) {
                    fsutil::swap_files(&record.current, &saved)?;
                    std::mem::swap(&mut record.current_from, &mut record.saved_from);
                } else {
                    // The newest change was a deletion: restore, keep the copy.
                    let mode = fsutil::mode_of(&saved).unwrap_or(0o600);
                    fsutil::copy_atomic(&saved, &record.current, mode)?;
                    record.current_from = record.saved_from.clone();
                    match &mut record.resolution {
                        Resolution::RefKept { branch_deleted, .. } => *branch_deleted = false,
                        other => *other = Resolution::NewestKept,
                    }
                }
            }
            let how = match which {
                Take::Mine => How::Mine,
                Take::Theirs => How::Theirs,
                Take::Saved => How::Saved,
                Take::Current => How::Current,
            };
            record.state = State::Resolved(how);
            record.resolved_at = Some(now());
            Ok(record.clone())
        })
    }

    /// `roam conflicts done <id>`: the user settled it by hand. The saved
    /// copy stays where it is.
    pub fn done(&self, id: u64) -> Result<Record> {
        self.update(|index| {
            let record = index
                .records
                .iter_mut()
                .find(|r| r.id == id)
                .ok_or(Error::NoSuchRecord(id))?;
            record.state = State::Resolved(How::Manual);
            record.resolved_at = Some(now());
            Ok(record.clone())
        })
    }

    /// Forget closed records resolved before `before` (seconds since the
    /// epoch). With `delete_saved`, their copies inside the store are
    /// deleted too; kept git refs are never touched. Numbers are not
    /// reused. Returns how many records were removed.
    pub fn prune(&self, before: i64, delete_saved: bool) -> Result<usize> {
        let dir = self.dir.clone();
        self.update(|index| {
            let mut removed = 0;
            let mut keep = Vec::with_capacity(index.records.len());
            for record in index.records.drain(..) {
                let old = !record.is_open() && record.resolved_at.is_some_and(|at| at < before);
                let in_store = record.saved.as_ref().filter(|p| p.starts_with(&dir));
                if !old || (in_store.is_some() && !delete_saved) {
                    keep.push(record);
                    continue;
                }
                if let Some(saved) = in_store {
                    fsutil::remove(saved)?;
                }
                removed += 1;
            }
            index.records = keep;
            Ok(removed)
        })
    }
}
