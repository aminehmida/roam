//! Context discovery (DESIGN.md §5).
//!
//! A context is a folder with `.roam/roam.toml`. Contexts nest, and `$HOME`
//! is the root context: its tool declarations are the `[defaults]` table of
//! the control config.

use crate::config::{self, ContextConfig, ControlConfig};
use crate::error::Result;
use crate::paths;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextKind {
    /// `$HOME`.
    Root,
    /// A single git repository.
    Repo,
    /// A folder of repos plus loose files.
    Workspace,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Context {
    /// Absolute path of the context folder.
    pub root: PathBuf,
    pub kind: ContextKind,
    pub config: ContextConfig,
}

impl Context {
    /// Short display name: the folder name, or `~` for the root context.
    pub fn name(&self) -> String {
        match self.kind {
            ContextKind::Root => "~".to_string(),
            _ => self
                .root
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| self.root.display().to_string()),
        }
    }

    /// Load the context rooted exactly at `root`, if it is one.
    pub fn load(root: &Path) -> Result<Option<Context>> {
        let Some(config) = config::load::<ContextConfig>(&paths::context_config(root))? else {
            return Ok(None);
        };
        let kind = if root.join(".git").exists() {
            ContextKind::Repo
        } else {
            ContextKind::Workspace
        };
        Ok(Some(Context {
            root: root.to_path_buf(),
            kind,
            config,
        }))
    }
}

/// The chain of contexts at or above `dir`, nearest first, ending with the
/// root context when `dir` is under `$HOME`. `dir` must be absolute.
///
/// The root context is built from the control config's `[defaults]`; a
/// `~/.roam/roam.toml` is the control file, never a context file.
pub fn chain(dir: &Path) -> Result<Vec<Context>> {
    let home = paths::home()?;
    let mut out = Vec::new();
    let mut under_home = false;
    for ancestor in dir.ancestors() {
        if ancestor == home {
            under_home = true;
            break;
        }
        if let Some(ctx) = Context::load(ancestor)? {
            out.push(ctx);
        }
    }
    if under_home {
        out.push(root_context(&home)?);
    }
    Ok(out)
}

/// The root context (`$HOME`), from the control config.
pub fn root_context(home: &Path) -> Result<Context> {
    let control: ControlConfig = config::load(&paths::control_config()?)?.unwrap_or_default();
    Ok(Context {
        root: home.to_path_buf(),
        kind: ContextKind::Root,
        config: ContextConfig {
            machines: control.machines.keys().cloned().collect(),
            exclude: Vec::new(),
            tools: control.defaults,
        },
    })
}

/// The sync root of `dir`: the outermost non-root context at or above it.
/// It is one transport folder; nested contexts travel with it.
pub fn sync_root(dir: &Path) -> Result<Option<Context>> {
    Ok(chain(dir)?
        .into_iter()
        .rfind(|c| c.kind != ContextKind::Root))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ToolDecl;

    // One test: it sets process-wide environment variables.
    #[test]
    fn chain_and_sync_root() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        // SAFETY: the only test in this crate that touches the environment.
        unsafe {
            std::env::set_var("HOME", &home);
            std::env::remove_var("ROAM_HOME");
        }
        let mut control = ControlConfig::default();
        control.defaults.insert("gh".into(), ToolDecl::default());
        config::save(&paths::control_config().unwrap(), &control).unwrap();

        let acme = home.join("src/acme");
        let api = acme.join("api");
        std::fs::create_dir_all(api.join(".git")).unwrap();
        std::fs::create_dir_all(api.join("src")).unwrap();
        config::save(&paths::context_config(&acme), &ContextConfig::default()).unwrap();
        config::save(&paths::context_config(&api), &ContextConfig::default()).unwrap();

        let chain = chain(&api.join("src")).unwrap();
        let kinds: Vec<_> = chain.iter().map(|c| c.kind).collect();
        assert_eq!(
            kinds,
            [ContextKind::Repo, ContextKind::Workspace, ContextKind::Root]
        );
        assert_eq!(chain[0].name(), "api");
        assert!(chain[2].config.tools.contains_key("gh"));
        assert_eq!(sync_root(&api).unwrap().unwrap().root, acme);
        assert_eq!(sync_root(&home.join("src")).unwrap(), None);
    }
}
