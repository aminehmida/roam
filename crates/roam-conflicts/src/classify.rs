//! What kind of file a conflict is about (DESIGN.md §12 table).

use crate::git::GitPath;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// What the tool adapter knows about a path: whether it is an agent
/// transcript and how that agent's transcripts merge (§16.1 `merge`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TranscriptHint {
    /// JSONL where every entry has `uuid` and `parentUuid` (Claude Code).
    Tree,
    /// Append-only JSONL without a tree (Codex rollouts).
    Linear,
    /// Not a transcript.
    #[default]
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Union of both versions.
    TreeTranscript,
    /// Newest wins, other set aside.
    LinearTranscript,
    /// `.git/refs/heads/**`: other commit kept under `refs/roam/conflicts`.
    GitRef,
    /// Per-machine git files such as `.git/index`, `FETCH_HEAD`,
    /// `COMMIT_EDITMSG`, `logs/**`, `*.lock`: older copy dropped. See
    /// `GitPath::is_bookkeeping` for the full list.
    GitBookkeeping,
    /// Newest wins, other set aside.
    Other,
}

/// Classify the *original* path, relative to the sync root. Anything inside
/// a `.git` folder is classified by git's layout and the hint is ignored.
pub fn classify(rel_original: &Path, hint: TranscriptHint) -> Kind {
    if let Some(git) = GitPath::parse(rel_original) {
        return if git.branch().is_some() {
            Kind::GitRef
        } else if git.is_bookkeeping() {
            Kind::GitBookkeeping
        } else {
            Kind::Other
        };
    }
    match hint {
        TranscriptHint::Tree => Kind::TreeTranscript,
        TranscriptHint::Linear => Kind::LinearTranscript,
        TranscriptHint::None => Kind::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_the_design_table() {
        let c = |p: &str, h| classify(Path::new(p), h);
        use TranscriptHint as H;
        assert_eq!(
            c(".roam/claude/projects/-x/049921b8.jsonl", H::Tree),
            Kind::TreeTranscript
        );
        assert_eq!(
            c(".roam/codex/sessions/2026/12/03/rollout-1.jsonl", H::Linear),
            Kind::LinearTranscript
        );
        assert_eq!(c("NOTES.md", H::None), Kind::Other);
        assert_eq!(c("api/.git/refs/heads/main", H::None), Kind::GitRef);
        assert_eq!(c("api/.git/refs/heads/feature/x", H::Tree), Kind::GitRef);
        assert_eq!(c(".git/worktrees/wt/refs/heads/x", H::None), Kind::GitRef);
        for p in [
            ".git/index",
            ".git/FETCH_HEAD",
            ".git/ORIG_HEAD",
            ".git/logs/HEAD",
            ".git/logs/refs/heads/main",
            ".git/refs/remotes/origin/main",
            ".git/worktrees/wt/index",
            ".git/modules/vendor/lib/index",
            "a/b/.git/modules/x/modules/y/FETCH_HEAD",
        ] {
            assert_eq!(c(p, H::None), Kind::GitBookkeeping, "{p}");
        }
        for p in [
            ".git/packed-refs",
            ".git/HEAD",
            ".git/config",
            ".git/refs/tags/v1",
            ".git/refs/stash",
            "src/index",
            "refs/heads/main",
        ] {
            assert_eq!(c(p, H::None), Kind::Other, "{p}");
        }
    }
}
