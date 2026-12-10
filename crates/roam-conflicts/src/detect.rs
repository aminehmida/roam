//! Recognising Syncthing conflict files.
//!
//! Syncthing names a conflict copy
//! `<stem>.sync-conflict-<YYYYMMDD>-<HHMMSS>-<device7><ext>`, where `<ext>`
//! is the original's last extension (possibly empty, and the whole name for
//! a dotfile such as `.gitignore`). The copy holds the *losing* content.
//! `<device7>` is the short ID of the device that last modified the
//! *winning* version (`file.ModifiedBy` in Syncthing's `moveForConflict`),
//! and the timestamp is local time on the machine that made the copy. Old
//! Syncthing versions leave the device out.

use crate::error::{Result, io};
use std::path::{Path, PathBuf};

const MARKER: &str = ".sync-conflict-";

/// The parts of a conflict file's name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictName {
    /// File name of the original.
    pub original: String,
    /// `YYYYMMDD`.
    pub date: String,
    /// `HHMMSS`.
    pub time: String,
    /// Short ID of the device that wrote the winning version.
    pub device: Option<String>,
}

impl ConflictName {
    /// `YYYY-MM-DD`.
    pub fn iso_date(&self) -> String {
        format!(
            "{}-{}-{}",
            &self.date[..4],
            &self.date[4..6],
            &self.date[6..]
        )
    }

    /// `YYYYMMDD-HHMMSS`.
    pub fn stamp(&self) -> String {
        format!("{}-{}", self.date, self.time)
    }
}

/// A conflict file and the path it conflicts with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictFile {
    pub path: PathBuf,
    pub original: PathBuf,
    pub name: ConflictName,
}

/// Parse a file name. `None` when it is not a conflict file.
pub fn parse_name(file_name: &str) -> Option<ConflictName> {
    let at = file_name.rfind(MARKER)?;
    let stem = &file_name[..at];
    let rest = &file_name[at + MARKER.len()..];
    let bytes = rest.as_bytes();
    // YYYYMMDD-HHMMSS
    if bytes.len() < 15
        || bytes[8] != b'-'
        || !bytes[..8].iter().all(u8::is_ascii_digit)
        || !bytes[9..15].iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    let (date, time) = (&rest[..8], &rest[9..15]);
    let tail = &rest[15..];
    let is_ext = |s: &str| s.is_empty() || s.starts_with('.');
    let device_ok = |d: &[u8]| {
        d.iter()
            .all(|b| b.is_ascii_uppercase() || (b'2'..=b'7').contains(b))
    };
    let (device, ext) = match tail.as_bytes() {
        [b'-', d @ ..] if d.len() >= 7 && device_ok(&d[..7]) && is_ext(&tail[8..]) => {
            (Some(tail[1..8].to_string()), &tail[8..])
        }
        _ if is_ext(tail) => (None, tail),
        _ => return None,
    };
    let original = format!("{stem}{ext}");
    if original.is_empty() {
        return None;
    }
    Some(ConflictName {
        original,
        date: date.to_string(),
        time: time.to_string(),
        device,
    })
}

/// Parse a path. The original is the sibling with the original name.
pub fn parse_path(path: &Path) -> Option<ConflictFile> {
    let name = parse_name(path.file_name()?.to_str()?)?;
    Some(ConflictFile {
        path: path.to_path_buf(),
        original: path.with_file_name(&name.original),
        name,
    })
}

pub fn is_conflict(path: &Path) -> bool {
    parse_path(path).is_some()
}

/// Every conflict file under `root`, `.git` included, sorted by path.
/// Symlinks are not followed and Syncthing's own folders are skipped.
pub fn scan(root: &Path) -> Result<Vec<ConflictFile>> {
    scan_with(root, &|_| false)
}

/// Like [`scan`], skipping every directory for which `skip` returns true
/// (for example the folder's ignored directories such as `node_modules`).
pub fn scan_with(root: &Path, skip: &dyn Fn(&Path) -> bool) -> Result<Vec<ConflictFile>> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    let mut first = true;
    while let Some(dir) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            // Only the root must be readable; a folder that vanished or is
            // private further down is not an error.
            Err(e) if first => return Err(io(&dir, e)),
            Err(_) => continue,
        };
        first = false;
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if kind.is_dir() {
                let name = entry.file_name();
                if name == ".stversions" || name == ".stfolder" || skip(&path) {
                    continue;
                }
                stack.push(path);
            } else if kind.is_file()
                && let Some(conflict) = parse_path(&path)
            {
                found.push(conflict);
            }
        }
    }
    found.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn orig(name: &str) -> Option<String> {
        parse_name(name).map(|n| n.original)
    }

    #[test]
    fn parses_real_shapes() {
        let n = parse_name("NOTES.sync-conflict-20261203-101500-P56IOI7.md").unwrap();
        assert_eq!(n.original, "NOTES.md");
        assert_eq!(n.iso_date(), "2026-12-03");
        assert_eq!(n.stamp(), "20261203-101500");
        assert_eq!(n.device.as_deref(), Some("P56IOI7"));

        // No extension, as inside .git.
        assert_eq!(
            orig("index.sync-conflict-20261203-101500-P56IOI7").unwrap(),
            "index"
        );
        assert_eq!(
            orig("FETCH_HEAD.sync-conflict-20261203-101500-P56IOI7").unwrap(),
            "FETCH_HEAD"
        );
        assert_eq!(
            orig("packed-refs.sync-conflict-20261203-101500-P56IOI7").unwrap(),
            "packed-refs"
        );
        // Only the last extension moves to the end.
        assert_eq!(
            orig("a.tar.sync-conflict-20261203-101500-P56IOI7.gz").unwrap(),
            "a.tar.gz"
        );
        // A branch such as release-1.2 has "extension" .2.
        assert_eq!(
            orig("release-1.sync-conflict-20261203-101500-P56IOI7.2").unwrap(),
            "release-1.2"
        );
        // A dotfile is all extension.
        assert_eq!(
            orig(".sync-conflict-20261203-101500-P56IOI7.gitignore").unwrap(),
            ".gitignore"
        );
        // Old Syncthing: no device.
        let old = parse_name("a.sync-conflict-20150102-030405.txt").unwrap();
        assert_eq!((old.original.as_str(), old.device), ("a.txt", None));
        assert_eq!(orig("a.sync-conflict-20150102-030405").unwrap(), "a");
        // Claude Code transcript.
        assert_eq!(
            orig(
                "049921b8-1c1f-4a9e-9a53-0d9d6a2b7c11.sync-conflict-20261203-194012-MFZWI3D.jsonl"
            )
            .unwrap(),
            "049921b8-1c1f-4a9e-9a53-0d9d6a2b7c11.jsonl"
        );
    }

    #[test]
    fn rejects_lookalikes() {
        for name in [
            "NOTES.md",
            "a.sync-conflict-.md",
            "a.sync-conflict-2026120-101500-P56IOI7.md",
            "a.sync-conflict-20261203-1015-P56IOI7.md",
            "a.sync-conflict-20261203-101500-p56ioi7.md",
            "a.sync-conflict-20261203-101500-P56IOI.md",
            "a.sync-conflict-20261203-101500-P56IOI7x",
            "a.sync-conflict-20261203-101500x",
            ".sync-conflict-20261203-101500-P56IOI7",
            "sync-conflict-20261203-101500-P56IOI7.md",
        ] {
            assert_eq!(parse_name(name), None, "{name}");
        }
    }

    #[test]
    fn scans_a_folder_including_git() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let touch = |rel: &str| {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b"x").unwrap();
        };
        touch("NOTES.md");
        touch("NOTES.sync-conflict-20261203-101500-P56IOI7.md");
        touch("api/.git/index.sync-conflict-20261203-101500-P56IOI7");
        touch("api/.git/refs/heads/feature/x.sync-conflict-20261203-101500-P56IOI7");
        touch(".stversions/NOTES.sync-conflict-20261203-101500-P56IOI7.md");
        touch("node_modules/a.sync-conflict-20261203-101500-P56IOI7.js");
        std::fs::create_dir_all(root.join("dir.sync-conflict-20261203-101500-P56IOI7")).unwrap();

        let all = scan(root).unwrap();
        let rel: Vec<_> = all
            .iter()
            .map(|c| {
                c.path
                    .strip_prefix(root)
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .to_string()
            })
            .collect();
        assert_eq!(
            rel,
            [
                "NOTES.sync-conflict-20261203-101500-P56IOI7.md",
                "api/.git/index.sync-conflict-20261203-101500-P56IOI7",
                "api/.git/refs/heads/feature/x.sync-conflict-20261203-101500-P56IOI7",
                "node_modules/a.sync-conflict-20261203-101500-P56IOI7.js",
            ]
        );
        assert_eq!(all[0].original, root.join("NOTES.md"));
        assert_eq!(all[2].original, root.join("api/.git/refs/heads/feature/x"));

        let some = scan_with(root, &|d| d.ends_with("node_modules")).unwrap();
        assert_eq!(some.len(), 3);
        assert!(scan(&root.join("missing")).is_err());
    }
}
