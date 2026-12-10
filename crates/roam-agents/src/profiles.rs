//! Every agent profile known on this machine: the default homes, the
//! profiles contexts declare and the named profiles in `~/.roam/profiles/`.

use crate::error::{Error, Result};
use roam_core::{Context, ContextKind, Layout};
use roam_profiles::Registry;
use roam_profiles::resolve::decl_home;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Where a profile comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileKind {
    /// The tool's normal config home (`~/.claude`), or the home the root
    /// context declares.
    Default,
    /// A context's own profile (`<context>/.roam/claude`).
    Context {
        root: PathBuf,
        /// The context's display name (`acme`).
        name: String,
    },
    /// A named profile, `~/.roam/profiles/<tool>/<name>`.
    Named { name: String },
}

/// One config home of one agent CLI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    /// The adapter name (`claude`, `codex`).
    pub tool: String,
    pub home: PathBuf,
    pub kind: ProfileKind,
}

impl Profile {
    /// `default`, the context name or the profile name.
    pub fn label(&self) -> String {
        match &self.kind {
            ProfileKind::Default => "default".to_string(),
            ProfileKind::Context { name, .. } => name.clone(),
            ProfileKind::Named { name } => name.clone(),
        }
    }

    /// The context that owns the profile, for context profiles.
    pub fn context(&self) -> Option<&Path> {
        match &self.kind {
            ProfileKind::Context { root, .. } => Some(root),
            _ => None,
        }
    }
}

/// The roots of every context the registry knows (`~/.roam/contexts/`).
pub fn known_context_roots(layout: &Layout) -> Result<Vec<PathBuf>> {
    let entries = roam_reconcile::registry::entries(layout)
        .map_err(|e| Error::Other(format!("context registry: {e}")))?;
    Ok(entries.into_iter().map(|entry| entry.path).collect())
}

/// Every profile of every agent CLI (an adapter with a `sessions` table):
/// default homes first, then the profiles of `context_roots`, then named
/// profiles. A context that is not on this machine or cannot be read is
/// skipped; unreadable ones are reported in `warnings`.
pub fn discover(
    layout: &Layout,
    registry: &Registry,
    context_roots: &[PathBuf],
    warnings: &mut Vec<String>,
) -> Result<Vec<Profile>> {
    let agents: Vec<&str> = registry
        .iter()
        .filter(|(adapter, _)| adapter.sessions.is_some())
        .map(|(adapter, _)| adapter.name.as_str())
        .collect();
    let mut out: Vec<Profile> = Vec::new();
    let mut seen: BTreeSet<(String, PathBuf)> = BTreeSet::new();
    let mut push = |profile: Profile| {
        if seen.insert((profile.tool.clone(), profile.home.clone())) {
            out.push(profile);
        }
    };

    let root = layout.root_context()?;
    for tool in &agents {
        let declared = match root.config.tools.get(*tool) {
            Some(decl) => match decl_home(&root.root, ContextKind::Root, tool, decl, layout) {
                Ok(home) => home,
                Err(e) => {
                    warnings.push(e.to_string());
                    None
                }
            },
            None => None,
        };
        let home = declared.or_else(|| {
            registry
                .get(tool)
                .and_then(|adapter| adapter.default_home(&layout.home))
        });
        if let Some(home) = home {
            push(Profile {
                tool: tool.to_string(),
                home,
                kind: ProfileKind::Default,
            });
        }
    }

    for root in context_roots {
        if *root == layout.home {
            continue;
        }
        let ctx = match Context::load(root) {
            Ok(Some(ctx)) => ctx,
            Ok(None) => continue,
            Err(e) => {
                warnings.push(e.to_string());
                continue;
            }
        };
        for tool in &agents {
            let Some(decl) = ctx.config.tools.get(*tool) else {
                continue;
            };
            if decl.profile.is_some() {
                continue; // a named profile: listed below
            }
            match decl_home(&ctx.root, ctx.kind, tool, decl, layout) {
                Ok(Some(home)) => push(Profile {
                    tool: tool.to_string(),
                    home,
                    kind: ProfileKind::Context {
                        root: ctx.root.clone(),
                        name: ctx.name(),
                    },
                }),
                Ok(None) => {}
                Err(e) => warnings.push(e.to_string()),
            }
        }
    }

    for tool in &agents {
        let dir = layout.control_dir.join("profiles").join(tool);
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(Error::io(dir, e)),
        };
        let mut names: Vec<String> = entries
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.path().is_dir())
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| !name.starts_with('.'))
            .collect();
        names.sort();
        for name in names {
            push(Profile {
                tool: tool.to_string(),
                home: layout.named_profile(tool, &name),
                kind: ProfileKind::Named { name },
            });
        }
    }
    Ok(out)
}
