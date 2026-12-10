//! `inherit` (DESIGN.md §8): symlinks from a context profile to files of the
//! default profile, so shared settings live in one place.
//!
//! roam never replaces something that is already there: a real file, or a
//! link to somewhere else, is reported and left alone.

use crate::util::clean_rel_path;
use roam_core::{Error, Result};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkStatus {
    /// The link was created.
    Linked,
    /// The link was created, but the default profile doesn't have the file
    /// yet. The tool will create it there when it first writes it.
    LinkedTargetMissing,
    /// The right link was already there.
    AlreadyLinked,
    /// Something else is at that path. Nothing was changed.
    Conflict(String),
    /// The link was removed.
    Removed,
    /// There was no roam link to remove. Nothing was changed.
    NotLinked,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkOutcome {
    /// The entry from `inherit`, relative to the profile.
    pub file: String,
    /// The link, inside the context profile.
    pub link: PathBuf,
    /// What it points at, inside the default profile.
    pub target: PathBuf,
    pub status: LinkStatus,
}

/// Create the links for `files` in `profile_home`, pointing into
/// `default_home`.
pub fn link(
    default_home: &Path,
    profile_home: &Path,
    files: &[String],
) -> Result<Vec<LinkOutcome>> {
    files
        .iter()
        .map(|file| {
            let rel = clean_rel_path("inherit", file)?;
            let link = profile_home.join(&rel);
            let target = default_home.join(&rel);
            let status = link_one(&link, &target)?;
            Ok(LinkOutcome {
                file: file.clone(),
                link,
                target,
                status,
            })
        })
        .collect()
}

fn link_one(link: &Path, target: &Path) -> Result<LinkStatus> {
    match std::fs::symlink_metadata(link) {
        Ok(meta) if meta.file_type().is_symlink() => {
            let current = std::fs::read_link(link).map_err(|e| Error::io(link, e))?;
            return Ok(if current == target {
                LinkStatus::AlreadyLinked
            } else {
                LinkStatus::Conflict(format!("already a link to {}", current.display()))
            });
        }
        Ok(_) => {
            return Ok(LinkStatus::Conflict(
                "a file is already there; remove it to inherit the default".to_string(),
            ));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(Error::io(link, e)),
    }
    if let Some(parent) = link.parent() {
        std::fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
    }
    symlink(target, link).map_err(|e| Error::io(link, e))?;
    Ok(if target.exists() {
        LinkStatus::Linked
    } else {
        LinkStatus::LinkedTargetMissing
    })
}

/// Remove the links for `files` from `profile_home`. Only a symlink that
/// points at the matching file of `default_home` is removed.
pub fn unlink(
    default_home: &Path,
    profile_home: &Path,
    files: &[String],
) -> Result<Vec<LinkOutcome>> {
    files
        .iter()
        .map(|file| {
            let rel = clean_rel_path("inherit", file)?;
            let link = profile_home.join(&rel);
            let target = default_home.join(&rel);
            let ours = std::fs::symlink_metadata(&link).is_ok_and(|m| m.file_type().is_symlink())
                && std::fs::read_link(&link).is_ok_and(|current| current == target);
            let status = if ours {
                std::fs::remove_file(&link).map_err(|e| Error::io(&link, e))?;
                LinkStatus::Removed
            } else {
                LinkStatus::NotLinked
            };
            Ok(LinkOutcome {
                file: file.clone(),
                link,
                target,
                status,
            })
        })
        .collect()
}

#[cfg(unix)]
fn symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(not(unix))]
fn symlink(_target: &Path, _link: &Path) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "symlinks are only supported on Unix",
    ))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn statuses(outcomes: &[LinkOutcome]) -> Vec<LinkStatus> {
        outcomes.iter().map(|o| o.status.clone()).collect()
    }

    #[test]
    fn links_and_unlinks_without_touching_real_files() {
        let tmp = tempfile::tempdir().unwrap();
        let default = tmp.path().join("default");
        let profile = tmp.path().join("ctx/.roam/gh");
        std::fs::create_dir_all(default.join("skills")).unwrap();
        std::fs::write(default.join("config.yml"), "shared").unwrap();
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(profile.join("hosts.yml"), "local login").unwrap();
        std::os::unix::fs::symlink("/somewhere/else", profile.join("other")).unwrap();

        let files: Vec<String> = [
            "config.yml",
            "skills/",
            "nested/new.yml",
            "hosts.yml",
            "other",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let out = link(&default, &profile, &files).unwrap();
        assert_eq!(
            statuses(&out)[..3],
            [
                LinkStatus::Linked,
                LinkStatus::Linked,
                LinkStatus::LinkedTargetMissing
            ]
        );
        assert!(matches!(out[3].status, LinkStatus::Conflict(_)));
        assert!(matches!(out[4].status, LinkStatus::Conflict(_)));
        assert_eq!(
            std::fs::read_to_string(profile.join("config.yml")).unwrap(),
            "shared"
        );
        assert_eq!(
            std::fs::read_link(profile.join("skills")).unwrap(),
            default.join("skills")
        );
        assert_eq!(
            std::fs::read_to_string(profile.join("hosts.yml")).unwrap(),
            "local login"
        );

        // Again: nothing new.
        let again = link(&default, &profile, &files[..3]).unwrap();
        assert!(again.iter().all(|o| o.status == LinkStatus::AlreadyLinked));

        let out = unlink(&default, &profile, &files).unwrap();
        assert_eq!(
            statuses(&out),
            [
                LinkStatus::Removed,
                LinkStatus::Removed,
                LinkStatus::Removed,
                LinkStatus::NotLinked,
                LinkStatus::NotLinked
            ]
        );
        // The default profile and the user's own files are intact.
        assert_eq!(
            std::fs::read_to_string(default.join("config.yml")).unwrap(),
            "shared"
        );
        assert!(default.join("skills").is_dir());
        assert!(profile.join("hosts.yml").exists());
        assert!(profile.join("other").symlink_metadata().is_ok());

        assert!(link(&default, &profile, &["../escape".to_string()]).is_err());
    }
}
