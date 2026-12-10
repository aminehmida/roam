//! `.git/info/exclude` for `roam init` in a repo (DESIGN.md §8): `.roam/`
//! and the files roam generates are never committed, and `.gitignore` isn't
//! touched.

use crate::util::{append, read_optional};
use roam_core::Result;
use std::path::{Path, PathBuf};

/// What roam excludes in a repo context: its folder, its mise config file
/// and the Claude Code local settings it writes the environment into.
pub const DEFAULT_PATTERNS: &[&str] = &[
    ".roam/",
    crate::mise::CONFIG_REL,
    crate::claude::SETTINGS_REL,
];

/// The `info/exclude` file of the repository at `repo_root`, or `None` when
/// that folder is not the top of a git work tree. Handles linked work trees
/// and submodules, where `.git` is a file pointing elsewhere.
pub fn exclude_file(repo_root: &Path) -> Result<Option<PathBuf>> {
    let dot_git = repo_root.join(".git");
    let git_dir = if dot_git.is_dir() {
        dot_git
    } else {
        let Some(text) = read_optional(&dot_git).unwrap_or(None) else {
            return Ok(None);
        };
        let Some(target) = text.lines().find_map(|line| line.strip_prefix("gitdir:")) else {
            return Ok(None);
        };
        repo_root.join(target.trim())
    };
    // A linked work tree keeps info/exclude in the main repository.
    let common = match read_optional(&git_dir.join("commondir"))? {
        Some(text) => git_dir.join(text.trim()),
        None => git_dir,
    };
    Ok(Some(common.join("info").join("exclude")))
}

/// Add `patterns` to the repository's `info/exclude` unless they are there
/// already. Returns the patterns that were added; empty when `repo_root` is
/// not a repository or nothing was missing. Existing lines are never
/// changed.
pub fn ensure_excluded(repo_root: &Path, patterns: &[&str]) -> Result<Vec<String>> {
    let Some(file) = exclude_file(repo_root)? else {
        return Ok(Vec::new());
    };
    let existing = read_optional(&file)?.unwrap_or_default();
    let present: Vec<&str> = existing.lines().map(normalize).collect();
    let mut missing: Vec<String> = Vec::new();
    for pattern in patterns {
        if !present.contains(&normalize(pattern)) && !missing.iter().any(|m| m == pattern) {
            missing.push(pattern.to_string());
        }
    }
    if missing.is_empty() {
        return Ok(missing);
    }
    let mut block = String::new();
    if !existing.is_empty() && !existing.ends_with('\n') {
        block.push('\n');
    }
    for pattern in &missing {
        block.push_str(pattern);
        block.push('\n');
    }
    append(&file, &block)?;
    Ok(missing)
}

/// `.roam`, `/.roam` and `.roam/` exclude the same folder for our purpose.
fn normalize(line: &str) -> &str {
    line.trim().trim_start_matches('/').trim_end_matches('/')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_missing_patterns_once() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path();
        assert!(
            ensure_excluded(repo, DEFAULT_PATTERNS).unwrap().is_empty(),
            "not a repo"
        );
        std::fs::create_dir_all(repo.join(".git/info")).unwrap();
        std::fs::write(repo.join(".git/info/exclude"), "# comment\n/.roam\n*.log").unwrap();

        let added = ensure_excluded(repo, DEFAULT_PATTERNS).unwrap();
        assert_eq!(
            added,
            [
                ".config/mise/conf.d/roam.toml",
                ".claude/settings.local.json"
            ]
        );
        assert!(ensure_excluded(repo, DEFAULT_PATTERNS).unwrap().is_empty());
        assert_eq!(
            std::fs::read_to_string(repo.join(".git/info/exclude")).unwrap(),
            "# comment\n/.roam\n*.log\n.config/mise/conf.d/roam.toml\n.claude/settings.local.json\n"
        );
    }

    #[test]
    fn creates_the_file_and_follows_worktrees() {
        let tmp = tempfile::tempdir().unwrap();
        let main = tmp.path().join("main");
        std::fs::create_dir_all(main.join(".git/worktrees/wt")).unwrap();
        assert_eq!(ensure_excluded(&main, &[".roam/"]).unwrap(), [".roam/"]);
        assert_eq!(
            std::fs::read_to_string(main.join(".git/info/exclude")).unwrap(),
            ".roam/\n"
        );

        // A linked work tree: .git is a file, and commondir points back.
        let wt = tmp.path().join("wt");
        std::fs::create_dir_all(&wt).unwrap();
        let wt_git = main.join(".git/worktrees/wt");
        std::fs::write(wt.join(".git"), format!("gitdir: {}\n", wt_git.display())).unwrap();
        std::fs::write(wt_git.join("commondir"), "../..\n").unwrap();
        assert_eq!(
            exclude_file(&wt).unwrap().unwrap().canonicalize().unwrap(),
            main.join(".git/info/exclude").canonicalize().unwrap()
        );
        assert!(ensure_excluded(&wt, &[".roam/"]).unwrap().is_empty());
    }
}
