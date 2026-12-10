//! Tools (DESIGN.md §14): when a mise config arrives through sync inside
//! a declared context, trust that file and install what it asks for.

use crate::api::MiseInstall;
use crate::daemon::{Daemon, MiseJob, dir_name, lock};
use roam_reconcile::ignores::REBUILDABLE;
use std::path::{Path, PathBuf};

fn is_mise_name(name: &str) -> bool {
    let name = name.strip_prefix('.').unwrap_or(name);
    name.strip_prefix("mise")
        .and_then(|rest| rest.strip_suffix(".toml"))
        .is_some_and(|middle| middle.is_empty() || middle.starts_with('.'))
}

/// If `rel` (relative to a sync root, `/`-separated) is a mise config:
/// the directory it configures, relative to the sync root. Covers
/// `mise.toml`, `mise.<env>.toml`, `.mise.toml`, `.config/mise.toml`,
/// `.config/mise/**.toml` and `.mise/config.toml`.
pub(crate) fn target(rel: &str) -> Option<String> {
    let parts: Vec<&str> = rel.split('/').filter(|p| !p.is_empty()).collect();
    let (name, dirs) = parts.split_last()?;
    if dirs.iter().any(|d| *d == ".git" || REBUILDABLE.contains(d)) {
        return None;
    }
    let toml = name.ends_with(".toml");
    let inside = dirs.windows(2).position(|pair| pair == [".config", "mise"]);
    let owner = if let Some(at) = inside {
        toml.then_some(&dirs[..at])
    } else if (dirs.last() == Some(&".config") && is_mise_name(name))
        || (dirs.last() == Some(&".mise") && *name == "config.toml")
    {
        Some(&dirs[..dirs.len() - 1])
    } else if is_mise_name(name) {
        Some(dirs)
    } else {
        None
    };
    owner.map(|dirs| dirs.join("/"))
}

/// The lines of mise's output that name an installed tool, as
/// `node 24.1.0`.
fn installed(output: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for line in output.lines().filter(|l| l.contains("installed")) {
        let tool = line
            .split_whitespace()
            .find(|word| word.contains('@') && !word.starts_with('@'));
        if let Some(tool) = tool {
            let tool = tool.replace('@', " ");
            if !found.contains(&tool) {
                found.push(tool);
            }
        }
    }
    found
}

fn last_line(text: &str) -> &str {
    text.lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty())
        .unwrap_or("")
}

/// The mise configs that configure `dir` itself (not its parents).
fn configs_in(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut look = |sub: &Path, depth: u32| {
        let mut stack = vec![(dir.join(sub), depth)];
        while let Some((at, depth)) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&at) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                if kind.is_dir() && depth > 1 {
                    stack.push((path, depth - 1));
                } else if kind.is_file()
                    && let Some(rel) = roam_reconcile::ignores::rel_path(dir, &path)
                    && target(&rel).as_deref() == Some("")
                {
                    found.push(path);
                }
            }
        }
    };
    look(Path::new(""), 1);
    look(Path::new(".config"), 1);
    look(Path::new(".config/mise"), 3);
    look(Path::new(".mise"), 1);
    found.sort();
    found.dedup();
    found
}

impl Daemon {
    /// A file arrived from a peer in the sync root `root`.
    pub(crate) fn mise_arrived(&self, root: &Path, rel: &str) {
        let Some(dir) = target(rel) else {
            return;
        };
        self.queue_mise(MiseJob {
            configs: vec![root.join(rel)],
            dir: root.join(dir),
            context: dir_name(root),
        });
    }

    fn queue_mise(&self, job: MiseJob) {
        let mut st = self.state();
        if !st.mise_queue.contains(&job) {
            st.mise_queue.push_back(job);
        }
    }

    /// Run the queued `mise trust` + `mise install` jobs, one at a time,
    /// and log each result. Returns how many ran.
    pub fn run_mise_queue(&self) -> usize {
        let _guard = lock(&self.inner.mise_lock);
        let mut ran = 0;
        loop {
            let Some(job) = self.state().mise_queue.pop_front() else {
                return ran;
            };
            // It arrived as a deletion, or is gone again.
            if !job.configs.iter().all(|c| c.is_file()) || !job.dir.is_dir() {
                continue;
            }
            ran += 1;
            self.run_mise_job(&job);
        }
    }

    /// Trust the configs that apply to `dir` and install missing tools
    /// (agent start, `roam` on demand). Only paths inside declared
    /// contexts are trusted. Waits unless `background` or another install
    /// is running, in which case the job is queued.
    pub fn mise_install(&self, dir: &Path, background: bool) -> MiseInstall {
        let contexts = match self.inner.layout.contexts_above(dir) {
            Ok(contexts) => contexts,
            Err(e) => {
                return MiseInstall::Failed {
                    error: e.to_string(),
                };
            }
        };
        // Nearest first: the last one is the outermost.
        let Some(outer) = contexts.last() else {
            return MiseInstall::NotInContext;
        };
        let configs: Vec<PathBuf> = dir
            .ancestors()
            .take_while(|d| d.starts_with(&outer.root))
            .flat_map(configs_in)
            .collect();
        if configs.is_empty() {
            return MiseInstall::NoConfig;
        }
        let job = MiseJob {
            configs,
            dir: dir.to_path_buf(),
            context: dir_name(&outer.root),
        };
        if background {
            self.queue_mise(job);
            return MiseInstall::Queued;
        }
        let _guard = match self.inner.mise_lock.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                self.queue_mise(job);
                return MiseInstall::InProgress;
            }
        };
        self.run_mise_job(&job)
    }

    /// One job: trust every config, then install in its directory. The
    /// caller holds `mise_lock`.
    fn run_mise_job(&self, job: &MiseJob) -> MiseInstall {
        let inner = &*self.inner;
        let runner = &inner.opts.runner;
        let context = &job.context;
        let failed = |error: String| {
            self.log("mise", error.clone());
            MiseInstall::Failed { error }
        };
        for config in &job.configs {
            let config = config.to_string_lossy();
            match runner.run(
                Some(&job.dir),
                "mise",
                &["trust", &config],
                inner.opts.version_timeout,
            ) {
                Ok(out) if out.success => {}
                Ok(out) => {
                    let why = last_line(&out.stderr);
                    return failed(format!("could not trust {config} in {context}: {why}"));
                }
                Err(e) => return failed(format!("could not run mise in {context}: {e}")),
            }
        }
        match runner.run(
            Some(&job.dir),
            "mise",
            &["install"],
            inner.opts.mise_timeout,
        ) {
            Ok(out) if out.success => {
                let tools = installed(&format!("{}\n{}", out.stderr, out.stdout));
                if tools.is_empty() {
                    self.log("mise", format!("tools up to date in {context}"));
                    MiseInstall::UpToDate
                } else {
                    self.log(
                        "mise",
                        format!("installed {} in {context}", tools.join(", ")),
                    );
                    MiseInstall::Installed { tools }
                }
            }
            Ok(out) => {
                let why = last_line(&out.stderr);
                failed(format!("install failed in {context}: {why}"))
            }
            Err(e) => failed(format!("install failed in {context}: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_mise_configs() {
        let t = |rel: &str| target(rel);
        assert_eq!(t("mise.toml").as_deref(), Some(""));
        assert_eq!(t("api/mise.toml").as_deref(), Some("api"));
        assert_eq!(t("api/.mise.toml").as_deref(), Some("api"));
        assert_eq!(t("api/mise.local.toml").as_deref(), Some("api"));
        assert_eq!(t("api/.config/mise.toml").as_deref(), Some("api"));
        assert_eq!(t("api/.config/mise/config.toml").as_deref(), Some("api"));
        assert_eq!(t(".config/mise/conf.d/roam.toml").as_deref(), Some(""));
        assert_eq!(t("api/.mise/config.toml").as_deref(), Some("api"));
        for no in [
            "misery.toml",
            "api/Cargo.toml",
            "api/.config/mise/README.md",
            "node_modules/x/mise.toml",
            "api/.git/mise.toml",
            "mise.toml.bak",
        ] {
            assert_eq!(t(no), None, "{no}");
        }
    }

    #[test]
    fn reads_installed_tools() {
        let out = "mise node@24.1.0 ✓ installed\nmise python@3.13.1 ✓ installed\nmise all done";
        assert_eq!(installed(out), ["node 24.1.0", "python 3.13.1"]);
        assert!(installed("mise all runtimes are installed").is_empty());
    }
}
