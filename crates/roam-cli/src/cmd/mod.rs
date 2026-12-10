//! The commands, and the wiring steps several of them share.

pub mod adapter;
pub mod agents;
pub mod conflicts;
pub mod context;
pub mod daemon;
pub mod doctor;
pub mod logview;
pub mod setup;
pub mod shell;
pub mod sync;

use crate::util::{Result, tilde};
use roam_core::{Context, ContextKind, Layout};
use roam_profiles::wiring::{WireOptions, wire_context};
use roam_profiles::{Registry, git};
use std::path::{Path, PathBuf};

/// Every context this machine has: the registered ones that are present,
/// plus `extra` (a context not registered yet, for example before
/// `roam setup` named the machine).
pub fn local_contexts(layout: &Layout, extra: &[PathBuf]) -> Vec<Context> {
    let mut roots: Vec<PathBuf> = roam_reconcile::registry::entries(layout)
        .map(|entries| entries.into_iter().map(|e| e.path).collect())
        .unwrap_or_default();
    for path in extra {
        if !roots.contains(path) {
            roots.push(path.clone());
        }
    }
    roots
        .iter()
        .filter_map(|root| Context::load(root).ok().flatten())
        .collect()
}

/// Rewrite the wiring files (mise, Claude settings) of the contexts at or
/// under `under` (every context for `$HOME`), then the git include file.
/// Problems are printed as warnings: the declaration is already saved.
pub fn rewire(layout: &Layout, registry: &Registry, under: &Path, extra: &[PathBuf]) {
    let machine = layout.machine_name().ok().flatten();
    let contexts = local_contexts(layout, extra);
    for ctx in &contexts {
        if ctx.kind == ContextKind::Root || !ctx.root.starts_with(under) {
            continue;
        }
        let wired = layout.chain(&ctx.root).and_then(|chain| {
            wire_context(
                &chain,
                registry,
                layout,
                machine.as_deref(),
                WireOptions::default(),
            )
        });
        match wired {
            Ok(report) => {
                for warning in report.env.warnings {
                    say!("⚠ {warning}");
                }
            }
            Err(e) => say!(
                "⚠ {}: wiring not updated: {e}",
                tilde(&ctx.root, &layout.home)
            ),
        }
    }
    if let Err(e) = rewire_git(layout, &contexts) {
        say!("⚠ git identities not updated: {e}");
    }
}

/// The managed git config with every context's identity, included once
/// from `~/.gitconfig` when there is at least one.
pub fn rewire_git(layout: &Layout, contexts: &[Context]) -> Result<bool> {
    let includes = git::includes(contexts, layout)?;
    let managed = layout.managed_gitconfig();
    if includes.is_empty() && !managed.exists() {
        return Ok(false);
    }
    let mut changed = git::write_gitconfig(&managed, &includes)?;
    if !includes.is_empty() {
        changed |= git::ensure_include(&layout.home.join(".gitconfig"), &managed)?;
    }
    Ok(changed)
}

/// Put roam's hooks and status line into a Claude Code profile.
pub fn install_claude_hooks(settings: &Path, layout: &Layout) {
    let roam = crate::util::roam_exe().display().to_string();
    match roam_agents::claude::settings::install(settings, &roam) {
        Ok(report) => {
            if report.changed {
                say!(
                    "✓ Claude Code hooks and status line in {}",
                    tilde(settings, &layout.home)
                );
            }
            if let Some(hint) = report.status.status_line.chain_hint(&roam) {
                say!("→ {hint}");
            }
        }
        Err(e) => say!("⚠ Claude Code hooks not installed: {e}"),
    }
}

/// The context `roam use` and friends act on: the nearest context at or
/// above `dir`, or the root context when `dir` is `$HOME`.
pub fn current_context(layout: &Layout, dir: &Path) -> Result<PathBuf> {
    if dir == layout.home {
        return Ok(layout.home.clone());
    }
    match layout.contexts_above(dir)?.into_iter().next() {
        Some(ctx) => Ok(ctx.root),
        None => Err(crate::util::fail(format!(
            "{} is not inside a roam context: run roam init there first (or cd ~ to change the defaults)",
            tilde(dir, &layout.home)
        ))),
    }
}
