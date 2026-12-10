//! Git repositories inside sync roots (BUG-8): a ref must not be called
//! in sync before the commit it names has fully arrived.
//!
//! Syncthing sends files in no particular order, and a pull that fails
//! with "file modified but not rescanned" makes the sender rescan only the
//! failed paths: the ref goes out at once, the objects it points to wait
//! for the next watcher scan. Two halves:
//!
//! - **Sender.** A pull into a `.git` directory that fails, or a local
//!   change to a ref, `HEAD` or `packed-refs`, asks the transport for a
//!   prompt rescan of that repository's `.git` only, at most once per
//!   [`RESCAN_EVERY`] per repository.
//! - **Receiver.** A ref, `HEAD` or `packed-refs` that arrives from a peer
//!   puts its repository in a waiting state: the folder counts as
//!   receiving until `git rev-list --objects` finds every object of the
//!   new commits (see [`check_args`]). Re-checked on each later arrival in
//!   that `.git`, and every [`CHECK_EVERY`] otherwise. After
//!   [`GIVE_UP_AFTER`] it stops counting as receiving and becomes a
//!   warning, still re-checked every [`CHECK_SLOW`].
//!
//! Only read-only git commands run; the repository is never modified.

use crate::daemon::{Daemon, dir_name};
use roam_reconcile::FolderKind;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Minimum time between two rescans asked for the same repository.
pub(crate) const RESCAN_EVERY: i64 = 30;
/// A burst of failures (one per path) gives one rescan this much later.
const RESCAN_DELAY: i64 = 1;
/// Re-check of a waiting repository.
pub(crate) const CHECK_EVERY: i64 = 3;
/// After this long, a repository still incomplete is a warning.
pub(crate) const GIVE_UP_AFTER: i64 = 180;
/// Re-check of a repository given up on.
const CHECK_SLOW: i64 = 60;
const GIT_TIMEOUT: Duration = Duration::from_secs(30);
/// More refs than this without a known previous value (a `packed-refs`
/// that arrived before the daemon saw this repository) are checked for
/// their commit objects only, to keep the walk small.
const FULL_CHECK_MAX: usize = 8;

/// A ref that arrived and is not verified yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Tip {
    pub sha: String,
    /// Walk every object of the commit (false: the commit object only).
    pub full: bool,
}

/// A repository whose new refs may point at objects not arrived yet.
#[derive(Debug, Clone)]
pub(crate) struct GitWaiting {
    pub root: PathBuf,
    pub folder: String,
    /// Ref name (or `HEAD`) → the commit it names.
    pub tips: BTreeMap<String, Tip>,
    /// First arrival not verified since.
    pub since: i64,
    pub next_check: i64,
    pub given_up: bool,
    /// Once given up: the refs whose commit is not in the repository at
    /// all. Empty when every commit is there (deeper objects missing) or
    /// git can't tell; the report then names every waiting ref. Found on a
    /// real machine: one broken remote ref made the warning list all 230.
    pub missing: Vec<String>,
}

/// Rescans asked for one repository.
#[derive(Debug, Clone, Default)]
pub(crate) struct GitRescan {
    pub folder: String,
    pub root: PathBuf,
    pub last: Option<i64>,
    pub due: Option<i64>,
}

/// `<root>/<…>/.git/<inner>` → (the `.git` directory, `inner`).
fn split_git(root: &Path, rel: &str) -> Option<(PathBuf, String)> {
    let parts: Vec<&str> = rel.split('/').filter(|p| !p.is_empty()).collect();
    if parts.iter().any(|p| *p == ".." || *p == ".") {
        return None;
    }
    let at = parts.iter().position(|p| *p == ".git")?;
    let mut dir = root.to_path_buf();
    for part in &parts[..=at] {
        dir.push(part);
    }
    Some((dir, parts[at + 1..].join("/")))
}

/// A path inside `.git` that names commits: a ref, `HEAD`, `packed-refs`.
fn is_ref_path(inner: &str) -> bool {
    !inner.ends_with(".lock")
        && (inner == "HEAD" || inner == "packed-refs" || inner.starts_with("refs/"))
}

fn is_sha(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `<sha> <ref>` lines of a `packed-refs` file; peeled (`^`) lines and
/// comments are skipped.
pub(crate) fn parse_packed(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter(|l| !l.starts_with('#') && !l.starts_with('^'))
        .filter_map(|l| {
            let (sha, name) = l.trim().split_once(' ')?;
            (is_sha(sha) && name.starts_with("refs/")).then(|| (name.to_string(), sha.to_string()))
        })
        .collect()
}

/// What a loose ref or `HEAD` holds.
enum RefValue {
    Sha(String),
    Symbolic(String),
}

fn read_ref(path: &Path) -> Option<RefValue> {
    let text = std::fs::read_to_string(path).ok()?;
    let text = text.trim();
    if let Some(target) = text.strip_prefix("ref:") {
        return Some(RefValue::Symbolic(target.trim().to_string()));
    }
    is_sha(text).then(|| RefValue::Sha(text.to_ascii_lowercase()))
}

/// The commit `name` points at, loose first, then packed.
fn resolve(git_dir: &Path, name: &str) -> Option<String> {
    match read_ref(&git_dir.join(name)) {
        Some(RefValue::Sha(sha)) => Some(sha),
        Some(RefValue::Symbolic(_)) => None,
        None => {
            let packed = std::fs::read_to_string(git_dir.join("packed-refs")).ok()?;
            parse_packed(&packed).remove(name)
        }
    }
}

/// The arguments of the check, run with `git`. One command per check:
///
/// `rev-list --objects --quiet <new…> --not --exclude=<ref>… --glob=refs/*`
///
/// walks the objects reachable from the new commits and not from any
/// other ref, and fails (exit 128) on the first missing commit, tree or
/// blob. It is the check `git fetch` runs on what it received. The cost is
/// proportional to what the new commits add over the other refs: for a
/// commit or a fast-forward, a handful of objects, whatever the size of
/// the repository. The refs being verified are left out of the boundary
/// (they point at the very commits in question). Refs without a known
/// previous value beyond [`FULL_CHECK_MAX`] are only checked for their
/// commit object (`rev-list --no-walk`), so a `packed-refs` full of
/// branches never turns into a walk of the whole history.
pub(crate) fn check_args(git_dir: &Path, tips: &BTreeMap<String, Tip>) -> Vec<Vec<String>> {
    let base = vec![
        "--git-dir".to_string(),
        git_dir.to_string_lossy().into_owned(),
    ];
    let mut commands = Vec::new();
    let mut full: Vec<String> = tips
        .values()
        .filter(|t| t.full)
        .map(|t| t.sha.clone())
        .collect();
    full.sort();
    full.dedup();
    let mut light: Vec<String> = tips
        .values()
        .filter(|t| !t.full)
        .map(|t| t.sha.clone())
        .collect();
    light.sort();
    light.dedup();
    if !full.is_empty() {
        let mut args = base.clone();
        args.extend(["rev-list", "--objects", "--quiet"].map(String::from));
        args.extend(full);
        args.push("--not".to_string());
        args.extend(
            tips.keys()
                .filter(|name| name.starts_with("refs/"))
                .map(|name| format!("--exclude={name}")),
        );
        args.push("--glob=refs/*".to_string());
        commands.push(args);
    }
    if !light.is_empty() {
        let mut args = base;
        args.extend(["rev-list", "--no-walk", "--quiet"].map(String::from));
        args.extend(light);
        commands.push(args);
    }
    commands
}

enum Check {
    Complete,
    Incomplete,
    /// Git cannot be run here: nothing can be verified.
    NoGit,
}

impl Daemon {
    /// The sync root that holds `folder`, if it is one.
    fn sync_root(&self, folder: &str) -> Option<PathBuf> {
        let st = self.state();
        st.folders
            .iter()
            .find(|f| f.spec.id == folder && f.kind == FolderKind::SyncRoot)
            .map(|f| f.spec.path.clone())
    }

    // ---------------------------------------------------------- sender

    /// A pull into a `.git` failed (`failed`), or something changed here:
    /// ask for a rescan of the repository when it may hold new commits.
    pub(crate) fn git_sender(&self, folder: &str, rel: &str, failed: bool) {
        let Some(root) = self.sync_root(folder) else {
            return;
        };
        let Some((git_dir, inner)) = split_git(&root, rel) else {
            return;
        };
        if !(failed || is_ref_path(&inner)) {
            return;
        }
        let now = self.now();
        let mut st = self.state();
        let rescan = st.git_rescans.entry(git_dir).or_default();
        rescan.folder = folder.to_string();
        rescan.root = root;
        if rescan.due.is_none() {
            let earliest = rescan.last.map_or(now, |at| at + RESCAN_EVERY);
            rescan.due = Some(earliest.max(now + RESCAN_DELAY));
        }
    }

    /// Ask for the rescans that are due, one per folder.
    pub(crate) fn run_git_rescans(&self, now: i64) {
        // (folder, `.git` relative to the folder, repository name)
        let due: Vec<(String, String, String)> = {
            let mut st = self.state();
            let mut due = Vec::new();
            for (git_dir, rescan) in st.git_rescans.iter_mut() {
                if rescan.due.is_some_and(|due| due <= now) {
                    rescan.due = None;
                    rescan.last = Some(now);
                    let Some(sub) = roam_reconcile::ignores::rel_path(&rescan.root, git_dir) else {
                        continue;
                    };
                    due.push((rescan.folder.clone(), sub, repo_name(&rescan.root, git_dir)));
                }
            }
            // Keep the rate limit's memory short.
            st.git_rescans
                .retain(|_, r| r.due.is_some() || r.last.is_some_and(|at| now - at < RESCAN_EVERY));
            due
        };
        for (folder, sub, repo) in due {
            match self.inner.transport.rescan_sub(&folder, &sub) {
                Ok(()) => self.log("git", format!("rescan for new commits in {repo}")),
                Err(e) => self.log("git", format!("could not ask for a rescan: {e}")),
            }
        }
    }

    // -------------------------------------------------------- receiver

    /// Something arrived from a peer at `rel`: a ref puts its repository
    /// in the waiting state; anything else in a waiting `.git` brings its
    /// next check forward.
    pub(crate) fn git_arrived(&self, folder: &str, rel: &str) {
        let Some(root) = self.sync_root(folder) else {
            return;
        };
        let Some((git_dir, inner)) = split_git(&root, rel) else {
            return;
        };
        let now = self.now();
        if !is_ref_path(&inner) {
            if let Some(waiting) = self.state().git_waiting.get_mut(&git_dir) {
                waiting.next_check = now;
            }
            return;
        }
        let known = self
            .state()
            .git_verified
            .get(&git_dir)
            .cloned()
            .unwrap_or_default();
        let mut found: BTreeMap<String, Option<Tip>> = BTreeMap::new();
        let full = |sha: String| Some(Tip { sha, full: true });
        match inner.as_str() {
            "HEAD" => match read_ref(&git_dir.join("HEAD")) {
                Some(RefValue::Sha(sha)) => {
                    found.insert("HEAD".to_string(), full(sha));
                }
                Some(RefValue::Symbolic(target)) => {
                    let sha = resolve(&git_dir, &target);
                    found.insert(target, sha.and_then(full));
                }
                None => {}
            },
            "packed-refs" => {
                let packed = std::fs::read_to_string(git_dir.join("packed-refs"))
                    .map(|t| parse_packed(&t))
                    .unwrap_or_default();
                // A loose ref wins over its packed value.
                let changed: Vec<(String, String)> = packed
                    .into_iter()
                    .filter(|(name, _)| !git_dir.join(name).is_file())
                    .filter(|(name, sha)| known.get(name) != Some(sha))
                    .collect();
                let unknown = changed
                    .iter()
                    .filter(|(n, _)| !known.contains_key(n))
                    .count();
                let walk_unknown = unknown <= FULL_CHECK_MAX;
                for (name, sha) in changed {
                    let full = known.contains_key(&name) || walk_unknown;
                    found.insert(name, Some(Tip { sha, full }));
                }
            }
            name => {
                // Deleted, or symbolic: nothing to verify.
                let sha = match read_ref(&git_dir.join(name)) {
                    Some(RefValue::Sha(sha)) => Some(sha),
                    _ => None,
                };
                found.insert(name.to_string(), sha.and_then(full));
            }
        }
        let mut st = self.state();
        let waiting = st
            .git_waiting
            .entry(git_dir.clone())
            .or_insert_with(|| GitWaiting {
                root,
                folder: folder.to_string(),
                tips: BTreeMap::new(),
                since: now,
                next_check: now,
                given_up: false,
                missing: Vec::new(),
            });
        for (name, tip) in found {
            match tip {
                Some(tip) if known.get(&name) == Some(&tip.sha) => {
                    waiting.tips.remove(&name);
                }
                Some(tip) => {
                    waiting.tips.insert(name, tip);
                }
                None => {
                    waiting.tips.remove(&name);
                }
            }
        }
        waiting.next_check = now;
        if waiting.tips.is_empty() {
            st.git_waiting.remove(&git_dir);
        }
    }

    /// Verify the waiting repositories that are due. Runs from the tick.
    pub(crate) fn check_git_waiting(&self, now: i64) {
        let due: Vec<(PathBuf, GitWaiting)> = {
            let st = self.state();
            st.git_waiting
                .iter()
                .filter(|(_, w)| w.next_check <= now)
                .map(|(dir, w)| (dir.clone(), w.clone()))
                .collect()
        };
        for (git_dir, waiting) in due {
            let gone = !git_dir.is_dir();
            let result = if gone {
                Check::Complete
            } else {
                self.check_repo(&git_dir, &waiting.tips)
            };
            let name = repo_name(&waiting.root, &git_dir);
            let mut st = self.state();
            let Some(current) = st.git_waiting.get_mut(&git_dir) else {
                continue;
            };
            // A newer ref arrived during the check: check that one next.
            let same = current.tips == waiting.tips;
            let mut note: Option<String> = None;
            let mut notify = false;
            match result {
                Check::Complete if same => {
                    let given_up = current.given_up;
                    st.git_waiting.remove(&git_dir);
                    if !gone {
                        let verified = st.git_verified.entry(git_dir.clone()).or_default();
                        for (name, tip) in waiting.tips {
                            verified.insert(name, tip.sha);
                        }
                        if let Ok(text) = std::fs::read_to_string(git_dir.join("packed-refs")) {
                            for (name, sha) in parse_packed(&text) {
                                verified.entry(name).or_insert(sha);
                            }
                        }
                    }
                    if given_up {
                        note = Some(format!("{name}: the missing commits arrived"));
                    }
                }
                Check::Complete => current.next_check = now,
                Check::NoGit => {
                    st.git_waiting.remove(&git_dir);
                    if !st.git_unavailable {
                        st.git_unavailable = true;
                        note = Some("git cannot be run: new commits are not verified".into());
                    }
                }
                Check::Incomplete => {
                    let giving_up = !current.given_up && now - current.since >= GIVE_UP_AFTER;
                    if (giving_up || current.given_up) && same {
                        // Outside the lock: git runs.
                        drop(st);
                        let missing = self.missing_commits(&git_dir, &waiting.tips);
                        st = self.state();
                        let Some(again) = st.git_waiting.get_mut(&git_dir) else {
                            continue;
                        };
                        again.missing = missing;
                    }
                    let Some(current) = st.git_waiting.get_mut(&git_dir) else {
                        continue;
                    };
                    if giving_up {
                        current.given_up = true;
                        let named: Vec<&String> = if current.missing.is_empty() {
                            current.tips.keys().collect()
                        } else {
                            current.missing.iter().collect()
                        };
                        let refs: Vec<String> = named
                            .iter()
                            .map(|r| match current.tips.get(*r) {
                                Some(t) => format!("{} ({})", short_ref(r), &t.sha[..7]),
                                None => short_ref(r).to_string(),
                            })
                            .collect();
                        note = Some(format!(
                            "{name}: {} still missing objects after {} min",
                            few(&refs),
                            GIVE_UP_AFTER / 60
                        ));
                        notify = true;
                    }
                    current.next_check = now
                        + if current.given_up {
                            CHECK_SLOW
                        } else {
                            CHECK_EVERY
                        };
                }
            }
            drop(st);
            if let Some(text) = note {
                self.log("git", &text);
                if notify {
                    let _ = self.inner.platform.notify("roam", &text);
                }
            }
        }
    }

    /// The refs among `tips` whose commit object is absent. One `rev-list`
    /// lists the commits that are there; each ref it leaves out is
    /// confirmed with `cat-file -e` (an annotated tag peels to its commit,
    /// so its own ID is not printed). Empty when git can't tell.
    fn missing_commits(&self, git_dir: &Path, tips: &BTreeMap<String, Tip>) -> Vec<String> {
        const CONFIRM_MAX: usize = 50;
        let runner = &self.inner.opts.runner;
        let dir = git_dir.to_string_lossy();
        let mut shas: Vec<&str> = tips.values().map(|t| t.sha.as_str()).collect();
        shas.sort_unstable();
        shas.dedup();
        let mut args = vec![
            "--git-dir",
            &dir,
            "rev-list",
            "--no-walk",
            "--ignore-missing",
        ];
        args.extend(&shas);
        let present: std::collections::BTreeSet<String> =
            match runner.run(Some(git_dir), "git", &args, GIT_TIMEOUT) {
                Ok(out) if out.success => {
                    out.stdout.lines().map(|l| l.trim().to_string()).collect()
                }
                _ => return Vec::new(),
            };
        let candidates: Vec<(&String, &Tip)> = tips
            .iter()
            .filter(|(_, t)| !present.contains(&t.sha))
            .collect();
        if candidates.len() > CONFIRM_MAX {
            return Vec::new();
        }
        candidates
            .into_iter()
            .filter(|(_, tip)| {
                let args = ["--git-dir", &dir, "cat-file", "-e", &tip.sha];
                matches!(
                    runner.run(Some(git_dir), "git", &args, GIT_TIMEOUT),
                    Ok(out) if !out.success
                )
            })
            .map(|(name, _)| name.clone())
            .collect()
    }

    fn check_repo(&self, git_dir: &Path, tips: &BTreeMap<String, Tip>) -> Check {
        for args in check_args(git_dir, tips) {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            match self
                .inner
                .opts
                .runner
                .run(Some(git_dir), "git", &args, GIT_TIMEOUT)
            {
                Ok(out) if out.success => {}
                Ok(_) => return Check::Incomplete,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Check::NoGit,
                // Timed out: try again later.
                Err(_) => return Check::Incomplete,
            }
        }
        Check::Complete
    }
}

/// `acme/app` for `<acme>/app/.git`, `acme` for `<acme>/.git`.
pub(crate) fn repo_name(root: &Path, git_dir: &Path) -> String {
    let repo = git_dir.parent().unwrap_or(git_dir);
    match repo.strip_prefix(root) {
        Ok(rel) if !rel.as_os_str().is_empty() => {
            format!("{}/{}", dir_name(root), rel.display())
        }
        _ => dir_name(root),
    }
}

fn short_ref(name: &str) -> &str {
    name.strip_prefix("refs/heads/")
        .or_else(|| name.strip_prefix("refs/"))
        .unwrap_or(name)
}

/// The public view of a waiting repository, for `roam status`.
/// `a, b, c and 12 more`: at most five names.
pub(crate) fn few(names: &[String]) -> String {
    const SHOWN: usize = 5;
    if names.len() <= SHOWN + 1 {
        return names.join(", ");
    }
    format!(
        "{} and {} more",
        names[..SHOWN].join(", "),
        names.len() - SHOWN
    )
}

pub(crate) fn report(git_dir: &Path, waiting: &GitWaiting) -> crate::api::GitWaitingReport {
    let named: Vec<&String> = if waiting.given_up && !waiting.missing.is_empty() {
        waiting.missing.iter().collect()
    } else {
        waiting.tips.keys().collect()
    };
    crate::api::GitWaitingReport {
        repo: git_dir.parent().unwrap_or(git_dir).to_path_buf(),
        refs: named.iter().map(|r| short_ref(r).to_string()).collect(),
        since: waiting.since,
        given_up: waiting.given_up,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_repository_of_a_path() {
        let root = Path::new("/r");
        assert_eq!(
            split_git(root, "app/.git/refs/heads/main"),
            Some((PathBuf::from("/r/app/.git"), "refs/heads/main".to_string()))
        );
        assert_eq!(split_git(root, "app/src/main.rs"), None);
        assert_eq!(split_git(root, "app/.git/../x"), None);
        assert!(is_ref_path("HEAD") && is_ref_path("packed-refs"));
        assert!(is_ref_path("refs/remotes/origin/main"));
        assert!(!is_ref_path("refs/heads/main.lock") && !is_ref_path("objects/ab/cd"));
        assert!(!is_ref_path("index") && !is_ref_path("logs/HEAD"));
    }

    #[test]
    fn reads_packed_refs() {
        let a = "a".repeat(40);
        let b = "b".repeat(40);
        let text = format!(
            "# pack-refs with: peeled fully-peeled sorted\n{a} refs/heads/main\n\
             {b} refs/tags/v1\n^{a}\nnonsense\n"
        );
        let packed = parse_packed(&text);
        assert_eq!(packed.len(), 2);
        assert_eq!(packed["refs/heads/main"], a);
    }

    #[test]
    fn the_check_leaves_the_refs_in_question_out_of_the_boundary() {
        let tip = |c: char, full| Tip {
            sha: c.to_string().repeat(40),
            full,
        };
        let tips = BTreeMap::from([
            ("refs/heads/main".to_string(), tip('a', true)),
            ("HEAD".to_string(), tip('a', true)),
            ("refs/heads/old".to_string(), tip('b', false)),
        ]);
        let commands = check_args(Path::new("/r/.git"), &tips);
        let a = "a".repeat(40);
        let b = "b".repeat(40);
        assert_eq!(
            commands[0].join(" "),
            format!(
                "--git-dir /r/.git rev-list --objects --quiet {a} --not \
                 --exclude=refs/heads/main --exclude=refs/heads/old --glob=refs/*"
            )
        );
        assert_eq!(
            commands[1].join(" "),
            format!("--git-dir /r/.git rev-list --no-walk --quiet {b}")
        );
    }
}
