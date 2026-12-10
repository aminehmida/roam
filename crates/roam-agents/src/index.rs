//! The session index: every agent session in every profile on this machine.
//!
//! Cheap by design (DESIGN.md open question 4): a session is found by its
//! file name, and its last activity is the file's mtime. Only the first and
//! last 64 KiB of a transcript are read, for the working directory, a title
//! and the owning account, and the result is cached in
//! `~/.roam/local/sessions-index.json` by path, mtime and size, so an
//! unchanged transcript is never opened again.

use crate::error::Result;
use crate::profiles::Profile;
use crate::transcript::{self, Meta};
use roam_core::Layout;
use roam_profiles::Registry;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

const CACHE_FILE: &str = "sessions-index.json";
const CACHE_VERSION: u32 = 1;

/// One agent session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub id: String,
    /// The adapter name (`claude`, `codex`).
    pub agent: String,
    /// The profile that owns the session; [`Profile::context`] is the
    /// owning context.
    pub profile: Profile,
    /// The transcript file.
    pub path: PathBuf,
    /// Where the session ran, when the transcript says so.
    pub cwd: Option<PathBuf>,
    pub title: Option<String>,
    /// The transcript's mtime, seconds since the Unix epoch.
    pub last_activity: i64,
    pub size: u64,
    /// The machine that last wrote the transcript; `None` when unknown.
    pub machine: Option<String>,
    /// The account that owns the session, when the transcript records it
    /// (Claude Code: `accountUuid`).
    pub account: Option<String>,
}

impl Session {
    /// The first 8 characters of the id, for display.
    pub fn short_id(&self) -> &str {
        short_id(&self.id)
    }
}

/// The first 8 characters of a session id.
pub fn short_id(id: &str) -> &str {
    match id.char_indices().nth(8) {
        Some((end, _)) => &id[..end],
        None => id,
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListOptions {
    /// Keep only the newest `limit` sessions.
    pub limit: Option<usize>,
    /// Keep only this agent's sessions.
    pub agent: Option<String>,
}

/// The sessions, newest first, and what could not be read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Index {
    pub sessions: Vec<Session>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct CacheEntry {
    mtime: i64,
    mtime_nanos: u32,
    size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cwd: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    account: Option<String>,
}

#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Cache {
    version: u32,
    /// Transcript path → what was read from it.
    #[serde(default)]
    entries: BTreeMap<String, CacheEntry>,
}

/// `~/.roam/local/sessions-index.json`.
pub fn cache_path(layout: &Layout) -> PathBuf {
    layout.local_dir().join(CACHE_FILE)
}

fn load_cache(path: &Path) -> Cache {
    // A missing, unreadable or older cache is only a slower first listing.
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Cache>(&bytes).ok())
        .filter(|cache| cache.version == CACHE_VERSION)
        .unwrap_or_default()
}

/// List the sessions of `profiles` (see [`crate::profiles::discover`]),
/// newest first.
///
/// `machine_of` says which machine last wrote a transcript; the CLI backs
/// it with the daemon. It is only called for the sessions returned, so a
/// `limit` keeps it cheap.
pub fn list_sessions(
    layout: &Layout,
    registry: &Registry,
    profiles: &[Profile],
    options: &ListOptions,
    machine_of: &dyn Fn(&Path) -> Option<String>,
) -> Result<Index> {
    let cache_file = cache_path(layout);
    let old = load_cache(&cache_file);
    let mut new = Cache {
        version: CACHE_VERSION,
        entries: BTreeMap::new(),
    };
    let mut index = Index::default();

    for profile in profiles {
        let Some(sessions) = registry
            .get(&profile.tool)
            .and_then(|adapter| adapter.sessions.as_ref())
        else {
            continue;
        };
        let mut files = Vec::new();
        glob(&profile.home, &sessions.path, &mut files);
        for path in files {
            let Ok(metadata) = std::fs::metadata(&path) else {
                continue; // gone since the listing
            };
            if !metadata.is_file() {
                continue;
            }
            let Some(id) = session_id(&path, &sessions.id) else {
                continue;
            };
            let (mtime, mtime_nanos) = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map(|d| (d.as_secs() as i64, d.subsec_nanos()))
                .unwrap_or((0, 0));
            let size = metadata.len();
            let key = path.to_string_lossy().into_owned();
            let entry = match old.entries.get(&key) {
                Some(entry)
                    if entry.mtime == mtime
                        && entry.mtime_nanos == mtime_nanos
                        && entry.size == size =>
                {
                    entry.clone()
                }
                _ => {
                    let slug = path
                        .parent()
                        .and_then(Path::file_name)
                        .and_then(|name| name.to_str());
                    let meta = match transcript::read_meta(&path, size, slug) {
                        Ok(meta) => meta,
                        Err(e) => {
                            index.warnings.push(format!("{}: {e}", path.display()));
                            Meta::default()
                        }
                    };
                    CacheEntry {
                        mtime,
                        mtime_nanos,
                        size,
                        cwd: meta.cwd,
                        title: meta.title,
                        account: meta.account,
                    }
                }
            };
            index.sessions.push(Session {
                id,
                agent: profile.tool.clone(),
                profile: profile.clone(),
                path,
                cwd: entry.cwd.clone(),
                title: entry.title.clone(),
                last_activity: mtime,
                size,
                machine: None,
                account: entry.account.clone(),
            });
            new.entries.insert(key, entry);
        }
    }

    if new != old {
        // Titles are transcript content: readable by the user only.
        let written = serde_json::to_vec(&new)
            .map_err(|e| e.to_string())
            .and_then(|bytes| {
                roam_core::config::write_atomic_mode(&cache_file, &bytes, Some(0o600))
                    .map_err(|e| e.to_string())
            });
        if let Err(e) = written {
            index.warnings.push(format!("session index cache: {e}"));
        }
    }

    if let Some(agent) = &options.agent {
        index.sessions.retain(|session| session.agent == *agent);
    }
    index.sessions.sort_by(|a, b| {
        b.last_activity
            .cmp(&a.last_activity)
            .then_with(|| a.id.cmp(&b.id))
            .then_with(|| a.path.cmp(&b.path))
    });
    if let Some(limit) = options.limit {
        index.sessions.truncate(limit);
    }
    for session in &mut index.sessions {
        session.machine = machine_of(&session.path);
    }
    Ok(index)
}

/// The session id of a transcript, by the adapter's `sessions.id` rule.
fn session_id(path: &Path, rule: &str) -> Option<String> {
    let stem = path.file_stem()?.to_str()?;
    match rule {
        "uuid-in-filename" => last_uuid(stem).map(str::to_string),
        _ => Some(stem.to_string()),
    }
}

/// The last `8-4-4-4-12` hex group in `text`.
fn last_uuid(text: &str) -> Option<&str> {
    const LEN: usize = 36;
    let bytes = text.as_bytes();
    let is_uuid = |candidate: &[u8]| {
        candidate.iter().enumerate().all(|(i, byte)| match i {
            8 | 13 | 18 | 23 => *byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
    };
    (0..=bytes.len().checked_sub(LEN)?)
        .rev()
        .find(|start| is_uuid(&bytes[*start..start + LEN]))
        // All 36 bytes are ASCII, so the slice is on character boundaries.
        .map(|start| &text[start..start + LEN])
}

/// Files under `base` that match `pattern`: `/`-separated segments, `*`
/// inside a segment, and `**` for any number of folders. Sync leftovers
/// (`*.sync-conflict-*`, temporary files) are never sessions.
fn glob(base: &Path, pattern: &str, out: &mut Vec<PathBuf>) {
    let segments: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
    walk(base, &segments, 0, out);
    out.sort();
    out.dedup();
}

/// `**` stops here, far deeper than any real layout.
const MAX_DEPTH: usize = 12;

fn walk(dir: &Path, segments: &[&str], depth: usize, out: &mut Vec<PathBuf>) {
    let Some((segment, rest)) = segments.split_first() else {
        return;
    };
    if *segment == "**" {
        walk(dir, rest, depth, out);
        if depth >= MAX_DEPTH {
            return;
        }
        for (name, path, is_dir) in list(dir) {
            // Real folders only: a link could loop.
            if is_dir && !name.starts_with('.') {
                walk(&path, segments, depth + 1, out);
            }
        }
        return;
    }
    for (name, path, is_dir) in list(dir) {
        if !matches(segment, &name) {
            continue;
        }
        if rest.is_empty() {
            if !is_dir && !name.contains(".sync-conflict-") && !name.starts_with('.') {
                out.push(path);
            }
        } else if is_dir || path.is_dir() {
            walk(&path, rest, depth + 1, out);
        }
    }
}

/// `(name, path, is a real folder)` for each entry of `dir`.
fn list(dir: &Path) -> Vec<(String, PathBuf, bool)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let is_dir = entry.file_type().ok()?.is_dir();
            Some((name, entry.path(), is_dir))
        })
        .collect()
}

/// Match `name` against a segment where `*` is any run of characters.
fn matches(pattern: &str, name: &str) -> bool {
    let Some((prefix, rest)) = pattern.split_once('*') else {
        return pattern == name;
    };
    let Some(mut remaining) = name.strip_prefix(prefix) else {
        return false;
    };
    let mut parts: Vec<&str> = rest.split('*').collect();
    let suffix = parts.pop().unwrap_or("");
    for part in parts {
        match remaining.find(part) {
            Some(at) => remaining = &remaining[at + part.len()..],
            None => return false,
        }
    }
    remaining.ends_with(suffix)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segment_matching_and_ids() {
        assert!(matches("*.jsonl", "a.jsonl"));
        assert!(matches("rollout-*.jsonl", "rollout-x.jsonl"));
        assert!(!matches("rollout-*.jsonl", "rollout-x.json"));
        assert!(matches("a*b*c", "a1b2c"));
        assert!(!matches("a*b*c", "a1c"));
        assert!(matches("projects", "projects"));

        let uuid = "0a1b2c3d-1111-2222-3333-444455556666";
        let rollout = format!("/s/2026/01/02/rollout-2026-01-02T03-04-05-{uuid}.jsonl");
        assert_eq!(
            session_id(Path::new(&rollout), "uuid-in-filename").unwrap(),
            uuid
        );
        assert_eq!(
            session_id(Path::new("/p/notes.jsonl"), "uuid-in-filename"),
            None
        );
        assert_eq!(
            session_id(Path::new("/p/notes.jsonl"), "filename").unwrap(),
            "notes"
        );
        assert_eq!(short_id(uuid), "0a1b2c3d");
        assert_eq!(short_id("ab"), "ab");
    }
}
