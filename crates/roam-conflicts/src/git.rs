//! Git-specific pieces: paths inside `.git`, the loose ref that keeps the
//! losing commit of a branch conflict, and the injectable git runner.

use crate::error::{Result, io};
use crate::fsutil;
use std::path::{Path, PathBuf};

/// A path inside a git directory, split into the git dir and the rest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitPath {
    /// The git directory: `…/.git`, `…/.git/worktrees/<name>` or
    /// `…/.git/modules/<name>`. Relative when the input was.
    pub git_dir: PathBuf,
    /// The path inside it, `/`-separated: `refs/heads/main`, `index`.
    pub inner: String,
}

/// Top-level entries of a git directory, used to find where a submodule's
/// name ends under `modules/`.
const TOP: &[&str] = &[
    "refs",
    "logs",
    "index",
    "FETCH_HEAD",
    "ORIG_HEAD",
    "HEAD",
    "packed-refs",
    "objects",
    "config",
    "info",
    "hooks",
    "modules",
    "worktrees",
    "description",
    "shallow",
    "commondir",
    "gitdir",
    "locked",
    "COMMIT_EDITMSG",
    "gc.log",
    "gc.pid",
    "gitk.cache",
    "MERGE_HEAD",
    "MERGE_MSG",
    "MERGE_MODE",
    "MERGE_RR",
    "AUTO_MERGE",
    "SQUASH_MSG",
    "TAG_EDITMSG",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    "REBASE_HEAD",
    "rebase-merge",
    "rebase-apply",
    "sequencer",
    "rr-cache",
];

fn is_top(name: &str) -> bool {
    TOP.contains(&name)
        || name.ends_with(".lock")
        || name.starts_with("BISECT_")
        || name.starts_with("sharedindex.")
}

/// Pack companions git derives from the `.pack` of the same name.
const PACK_DERIVED: &[&str] = &[".idx", ".rev", ".bitmap", ".mtimes"];

impl GitPath {
    pub fn parse(path: &Path) -> Option<GitPath> {
        let comps: Vec<&str> = path
            .components()
            .map(|c| c.as_os_str().to_str())
            .collect::<Option<_>>()?;
        let mut end = comps.iter().position(|c| *c == ".git")? + 1;
        loop {
            match comps.get(end) {
                Some(&"worktrees") if comps.len() > end + 2 => end += 2,
                Some(&"modules") => {
                    let next = (end + 2..comps.len()).find(|j| is_top(comps[*j]));
                    match next {
                        Some(j) => end = j,
                        None => break,
                    }
                }
                _ => break,
            }
        }
        if end >= comps.len() {
            return None;
        }
        Some(GitPath {
            git_dir: comps[..end].iter().collect(),
            inner: comps[end..].join("/"),
        })
    }

    /// The branch name, when this is `refs/heads/<branch>`. A name ending
    /// in `.lock` is git's lock file for the ref, never a branch (git
    /// refuses such names).
    pub fn branch(&self) -> Option<&str> {
        self.inner
            .strip_prefix("refs/heads/")
            .filter(|b| !b.is_empty() && !b.ends_with(".lock"))
    }

    /// Files each machine's git writes on its own, that git rebuilds or
    /// that hold nothing the user wrote: the older copy is simply dropped.
    ///
    /// Dropped: the index (and split-index `sharedindex.*`), `FETCH_HEAD`,
    /// `ORIG_HEAD`, reflogs, remote-tracking refs, `COMMIT_EDITMSG` (a copy
    /// of the last commit's message, rewritten by every commit), `gc.log`
    /// and `gc.pid`, every `*.lock`, `gitk.cache`, `info/refs`,
    /// `objects/info/packs`, commit-graphs, multi-pack-indexes, the
    /// `.idx`/`.rev`/`.bitmap`/`.mtimes` of a pack (only when the pack
    /// itself matches: see [`pack_of`](Self::pack_of)), and `hooks/*.sample`.
    ///
    /// Not dropped, so they become conflicts to review: the state of an
    /// operation in progress. `MERGE_HEAD`, `MERGE_MSG`, `MERGE_MODE`,
    /// `MERGE_RR`, `AUTO_MERGE`, `SQUASH_MSG`, `CHERRY_PICK_HEAD`,
    /// `REVERT_HEAD`, `REBASE_HEAD`, `BISECT_*`, `rebase-merge/`,
    /// `rebase-apply/`, `sequencer/` and `rr-cache/` record which commit is
    /// being merged or picked, the user's conflict resolutions, bisect
    /// verdicts from manual testing and the remaining rebase plan; the
    /// older copy can be the only record of half-done work. `TAG_EDITMSG`
    /// is where git leaves a tag message after a failed `git tag`,
    /// precisely so it is not lost. The same goes for real hooks, `config`,
    /// `HEAD`, `packed-refs`, `shallow`, `info/exclude` and objects.
    pub fn is_bookkeeping(&self) -> bool {
        let inner = self.inner.as_str();
        let name = inner.rsplit('/').next().unwrap_or(inner);
        matches!(
            inner,
            "index"
                | "FETCH_HEAD"
                | "ORIG_HEAD"
                | "COMMIT_EDITMSG"
                | "gc.log"
                | "gc.pid"
                | "gitk.cache"
                | "info/refs"
                | "objects/info/packs"
                | "objects/info/commit-graph"
        ) || inner.starts_with("sharedindex.")
            || inner.starts_with("logs/")
            || inner.starts_with("refs/remotes/")
            || inner.starts_with("objects/info/commit-graphs/")
            || inner.starts_with("objects/pack/multi-pack-index")
            || name.ends_with(".lock")
            || (inner.starts_with("hooks/") && name.ends_with(".sample"))
            || self.pack_of().is_some()
    }

    /// For a pack's derived file (`objects/pack/pack-<hash>.idx`, `.rev`,
    /// `.bitmap`, `.mtimes`), the inner path of its `.pack`. Dropping the
    /// older copy is safe only while that pack is the same on both
    /// machines; [`pack_is_unchanged`] checks it.
    pub fn pack_of(&self) -> Option<String> {
        let name = self.inner.strip_prefix("objects/pack/")?;
        if name.contains('/') || !name.starts_with("pack-") {
            return None;
        }
        let stem = PACK_DERIVED.iter().find_map(|ext| name.strip_suffix(ext))?;
        Some(format!("objects/pack/{stem}.pack"))
    }

    pub fn is_index(&self) -> bool {
        self.inner == "index"
    }

    /// The work tree, when the git dir is a plain `<worktree>/.git`.
    pub fn worktree(&self) -> Option<&Path> {
        if self.git_dir.file_name()? == ".git" {
            self.git_dir.parent()
        } else {
            None
        }
    }
}

/// Whether `pack` exists and no conflict copy of it differs from it, so the
/// files git derives from it can be rebuilt from the copy in place.
pub fn pack_is_unchanged(pack: &Path) -> Result<bool> {
    if !std::fs::metadata(pack).is_ok_and(|m| m.is_file()) {
        return Ok(false);
    }
    let (Some(dir), Some(name)) = (pack.parent(), pack.file_name()) else {
        return Ok(false);
    };
    let entries = std::fs::read_dir(dir).map_err(|e| io(dir, e))?;
    for entry in entries.flatten() {
        let copy = entry.path();
        let is_copy_of_pack =
            crate::detect::parse_path(&copy).is_some_and(|c| c.original.file_name() == Some(name));
        if is_copy_of_pack && !fsutil::files_equal(pack, &copy)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The object ID in a loose ref file, if that is all it holds.
pub fn parse_ref_content(bytes: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(bytes)
        .ok()?
        .trim_end_matches(['\n', '\r']);
    let hex = text
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    (hex && (text.len() == 40 || text.len() == 64)).then_some(text)
}

/// A machine name as one ref path component.
pub fn ref_component(name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    if clean.is_empty() {
        "unknown".to_string()
    } else {
        clean
    }
}

const CONFLICT_REFS: &str = "refs/roam/conflicts";

/// Keep `oid` reachable as `refs/roam/conflicts/<machine>/<branch>` by
/// writing a loose ref file. Returns the ref name used.
///
/// Idempotent: a ref under `refs/roam/conflicts` that already points at
/// `oid` for this branch is reused (whatever its machine, so two machines
/// resolving the same conflict agree). A ref of that name pointing at
/// another commit, loose or packed, is never overwritten: `-2`, `-3`, … is
/// appended to the name instead.
pub fn keep_ref(git_dir: &Path, machine: &str, branch: &str, oid: &str) -> Result<String> {
    let packed = packed_refs(git_dir);
    let points_at = |name: &str| -> Option<String> {
        match std::fs::read(git_dir.join(name)) {
            Ok(bytes) => Some(String::from_utf8_lossy(&bytes).trim().to_string()),
            Err(_) => packed
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, oid)| oid.clone()),
        }
    };
    // Already kept by another machine's roam, or by an earlier run?
    let mut machines: Vec<String> = std::fs::read_dir(git_dir.join(CONFLICT_REFS))
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|e| e.file_name().into_string().ok())
                .collect()
        })
        .unwrap_or_default();
    machines.sort();
    for existing in &machines {
        for n in 1..100 {
            let name = numbered(&format!("{CONFLICT_REFS}/{existing}/{branch}"), n);
            match points_at(&name) {
                Some(found) if found == oid => return Ok(name),
                Some(_) => continue,
                None => break,
            }
        }
    }
    let base = format!("{CONFLICT_REFS}/{}/{branch}", ref_component(machine));
    for n in 1.. {
        let name = numbered(&base, n);
        match points_at(&name) {
            Some(found) if found == oid => return Ok(name),
            Some(_) => continue,
            None => {
                fsutil::write_atomic(&git_dir.join(&name), format!("{oid}\n").as_bytes(), 0o644)?;
                return Ok(name);
            }
        }
    }
    unreachable!("the loop above only ends by returning")
}

fn numbered(base: &str, n: u32) -> String {
    if n == 1 {
        base.to_string()
    } else {
        format!("{base}-{n}")
    }
}

/// `(ref name, object id)` pairs of `packed-refs`. Empty when unreadable.
fn packed_refs(git_dir: &Path) -> Vec<(String, String)> {
    let Ok(text) = std::fs::read_to_string(git_dir.join("packed-refs")) else {
        return Vec::new();
    };
    text.lines()
        .filter(|l| !l.starts_with('#') && !l.starts_with('^'))
        .filter_map(|l| l.split_once(' '))
        .map(|(oid, name)| (name.trim().to_string(), oid.to_string()))
        .collect()
}

/// Runs git. The resolvers never start a process themselves; the daemon
/// passes [`SystemGit`] and tests pass a fake.
pub trait GitRunner {
    /// Run `git <args>` in `cwd`. `Ok(true)` when git exited with 0.
    fn run(&self, cwd: &Path, args: &[&str]) -> std::io::Result<bool>;
}

/// The `git` on `PATH`, with no terminal prompts and no output.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemGit;

impl GitRunner for SystemGit {
    fn run(&self, cwd: &Path, args: &[&str]) -> std::io::Result<bool> {
        use std::process::{Command, Stdio};
        Ok(Command::new("git")
            .current_dir(cwd)
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?
            .success())
    }
}

/// Refresh the index's cached file stats after an index conflict, so
/// `git status` does not have to re-read every file. Returns whether git
/// ran; a non-zero exit only means some files differ from the index.
pub fn refresh_index(worktree: &Path, git: &dyn GitRunner) -> Result<()> {
    git.run(worktree, &["update-index", "-q", "--refresh"])
        .map(|_| ())
        .map_err(|e| io(worktree, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "1111111111111111111111111111111111111111";
    const B: &str = "2222222222222222222222222222222222222222";
    const C: &str = "3333333333333333333333333333333333333333";

    #[test]
    fn splits_git_paths() {
        let p = |s: &str| {
            GitPath::parse(Path::new(s)).map(|g| (g.git_dir.to_str().unwrap().to_string(), g.inner))
        };
        assert_eq!(
            p("api/.git/refs/heads/feature/x"),
            Some(("api/.git".into(), "refs/heads/feature/x".into()))
        );
        assert_eq!(
            p(".git/worktrees/wt/index"),
            Some((".git/worktrees/wt".into(), "index".into()))
        );
        assert_eq!(
            p(".git/modules/vendor/lib/refs/heads/main"),
            Some((".git/modules/vendor/lib".into(), "refs/heads/main".into()))
        );
        assert_eq!(
            p(".git/modules/a/modules/b/index"),
            Some((".git/modules/a/modules/b".into(), "index".into()))
        );
        assert_eq!(p(".git"), None);
        assert_eq!(p("src/main.rs"), None);
        let g = GitPath::parse(Path::new("/r/api/.git/index")).unwrap();
        assert_eq!(g.worktree(), Some(Path::new("/r/api")));
        assert!(g.is_index() && g.is_bookkeeping());
        assert_eq!(
            GitPath::parse(Path::new(".git/worktrees/wt/index"))
                .unwrap()
                .worktree(),
            None
        );
    }

    #[test]
    fn bookkeeping_covers_every_per_machine_file() {
        let inner = |s: &str| GitPath::parse(Path::new(s)).unwrap();
        let dropped = [
            "index",
            "sharedindex.0123456789abcdef0123456789abcdef01234567",
            "FETCH_HEAD",
            "ORIG_HEAD",
            "COMMIT_EDITMSG",
            "gc.log",
            "gc.pid",
            "gitk.cache",
            "index.lock",
            "HEAD.lock",
            "config.lock",
            "packed-refs.lock",
            "shallow.lock",
            "refs/heads/main.lock",
            "refs/heads/feature/x.lock",
            "objects/info/commit-graphs/commit-graph-chain.lock",
            "logs/HEAD",
            "logs/refs/heads/main",
            "refs/remotes/origin/main",
            "info/refs",
            "objects/info/packs",
            "objects/info/commit-graph",
            "objects/info/commit-graphs/commit-graph-chain",
            "objects/info/commit-graphs/graph-0123456789abcdef0123456789abcdef01234567.graph",
            "objects/pack/multi-pack-index",
            "objects/pack/multi-pack-index-0123abcd.bitmap",
            "objects/pack/pack-0123abcd.idx",
            "objects/pack/pack-0123abcd.rev",
            "objects/pack/pack-0123abcd.bitmap",
            "objects/pack/pack-0123abcd.mtimes",
            "hooks/pre-commit.sample",
            "hooks/fsmonitor-watchman.sample",
        ];
        let kept = [
            "HEAD",
            "config",
            "description",
            "packed-refs",
            "shallow",
            "MERGE_HEAD",
            "MERGE_MSG",
            "MERGE_MODE",
            "MERGE_RR",
            "AUTO_MERGE",
            "SQUASH_MSG",
            "TAG_EDITMSG",
            "CHERRY_PICK_HEAD",
            "REVERT_HEAD",
            "REBASE_HEAD",
            "BISECT_LOG",
            "BISECT_START",
            "BISECT_TERMS",
            "BISECT_EXPECTED_REV",
            "rebase-merge/git-rebase-todo",
            "rebase-merge/message",
            "rebase-apply/0001",
            "sequencer/todo",
            "rr-cache/0123abcd/postimage",
            "hooks/pre-commit",
            "info/exclude",
            "refs/tags/v1",
            "refs/stash",
            "objects/pack/pack-0123abcd.pack",
            "objects/pack/pack-0123abcd.keep",
            "objects/ab/cdef0123456789abcdef0123456789abcdef01",
            "worktrees/wt/locked",
        ];
        // The same rules in the main git dir, a linked work tree's and a
        // (nested) submodule's.
        for git_dir in [
            ".git",
            "api/.git",
            ".git/worktrees/wt",
            ".git/modules/vendor/lib",
            ".git/modules/a/modules/b",
        ] {
            for name in dropped {
                let g = inner(&format!("{git_dir}/{name}"));
                assert_eq!(
                    (g.git_dir.to_str().unwrap(), g.inner.as_str()),
                    (git_dir, name)
                );
                assert!(g.is_bookkeeping(), "{git_dir}/{name}");
                assert_eq!(g.branch(), None, "{git_dir}/{name}");
            }
            for name in kept {
                if git_dir != ".git" && name == "worktrees/wt/locked" {
                    continue;
                }
                let g = inner(&format!("{git_dir}/{name}"));
                assert!(!g.is_bookkeeping(), "{git_dir}/{name}");
            }
        }
        assert_eq!(
            inner(".git/objects/pack/pack-0123abcd.idx")
                .pack_of()
                .as_deref(),
            Some("objects/pack/pack-0123abcd.pack")
        );
        assert_eq!(inner(".git/objects/pack/multi-pack-index").pack_of(), None);
        assert_eq!(
            inner(".git/objects/pack/pack-0123abcd.pack").pack_of(),
            None
        );
        assert_eq!(inner(".git/refs/heads/main").branch(), Some("main"));
    }

    #[test]
    fn pack_unchanged_only_when_no_differing_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(".git/objects/pack");
        std::fs::create_dir_all(&dir).unwrap();
        let pack = dir.join("pack-0123abcd.pack");
        assert!(!pack_is_unchanged(&pack).unwrap(), "missing pack");
        std::fs::write(&pack, b"PACK same").unwrap();
        std::fs::write(
            dir.join("pack-0123abcd.sync-conflict-20261203-101500-P56IOI7.idx"),
            b"idx",
        )
        .unwrap();
        std::fs::write(
            dir.join("pack-9999.sync-conflict-20261203-101500-P56IOI7.pack"),
            b"other pack",
        )
        .unwrap();
        assert!(pack_is_unchanged(&pack).unwrap());
        let copy = dir.join("pack-0123abcd.sync-conflict-20261203-101500-P56IOI7.pack");
        std::fs::write(&copy, b"PACK same").unwrap();
        assert!(pack_is_unchanged(&pack).unwrap(), "identical copy");
        std::fs::write(&copy, b"PACK different").unwrap();
        assert!(!pack_is_unchanged(&pack).unwrap(), "differing copy");
    }

    #[test]
    fn ref_content() {
        assert_eq!(parse_ref_content(format!("{A}\n").as_bytes()), Some(A));
        assert_eq!(parse_ref_content(A.as_bytes()), Some(A));
        assert_eq!(parse_ref_content(b"ref: refs/heads/main\n"), None);
        assert_eq!(parse_ref_content(b"1234\n"), None);
        assert_eq!(parse_ref_content(&[0xff, 0xfe]), None);
        assert_eq!(ref_component("my laptop/1"), "my-laptop-1");
        assert_eq!(ref_component(""), "unknown");
    }

    #[test]
    fn keeps_refs_without_overwriting() {
        let tmp = tempfile::tempdir().unwrap();
        let git = tmp.path().join(".git");
        std::fs::create_dir_all(&git).unwrap();

        let name = keep_ref(&git, "laptop", "feature/x", A).unwrap();
        assert_eq!(name, "refs/roam/conflicts/laptop/feature/x");
        assert_eq!(
            std::fs::read_to_string(git.join(&name)).unwrap(),
            format!("{A}\n")
        );
        // Same commit again: same ref, whatever the machine.
        assert_eq!(keep_ref(&git, "laptop", "feature/x", A).unwrap(), name);
        assert_eq!(keep_ref(&git, "unknown", "feature/x", A).unwrap(), name);
        // Another commit: a new name, the first one untouched.
        let second = keep_ref(&git, "laptop", "feature/x", B).unwrap();
        assert_eq!(second, "refs/roam/conflicts/laptop/feature/x-2");
        assert_eq!(
            std::fs::read_to_string(git.join(&name)).unwrap(),
            format!("{A}\n")
        );
        assert_eq!(keep_ref(&git, "laptop", "feature/x", B).unwrap(), second);

        // A packed ref (after `git gc`) is not shadowed either.
        std::fs::write(
            git.join("packed-refs"),
            format!("# pack-refs with: peeled fully-peeled sorted \n{C} refs/roam/conflicts/laptop/main\n^{A}\n"),
        )
        .unwrap();
        assert_eq!(
            keep_ref(&git, "laptop", "main", C).unwrap(),
            "refs/roam/conflicts/laptop/main"
        );
        assert!(!git.join("refs/roam/conflicts/laptop/main").exists());
        assert_eq!(
            keep_ref(&git, "laptop", "main", B).unwrap(),
            "refs/roam/conflicts/laptop/main-2"
        );
    }
}
