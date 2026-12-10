//! Wiring contexts that arrive through sync (DESIGN.md §9): roam's mise
//! file, Claude Code's settings env and the git includes, so a second
//! machine works without `roam init` there. Logins are never run.

use crate::daemon::{Daemon, dir_name};
use roam_core::{Context, ContextKind};
use roam_profiles::Registry;
use roam_profiles::git;
use roam_profiles::wiring::{WireOptions, wire_context};
use roam_reconcile::registry;
use std::path::PathBuf;

impl Daemon {
    /// Wire what was asked for: every context on this machine at start
    /// and when adapters arrive, else the contexts whose `roam.toml`
    /// arrived. Then the managed git config, which covers all contexts.
    pub(crate) fn wire(&self) {
        let (all, pending) = {
            let mut st = self.state();
            if !st.wire_all && st.wire_pending.is_empty() {
                return;
            }
            let all = std::mem::take(&mut st.wire_all);
            (all, std::mem::take(&mut st.wire_pending))
        };
        let layout = &self.inner.layout;
        let adapters = Registry::load(layout).unwrap_or_else(|_| Registry::built_in());
        let registered: Vec<PathBuf> = registry::entries(layout)
            .map(|entries| entries.into_iter().map(|e| e.path).collect())
            .unwrap_or_default();
        let mut on_machine: Vec<Context> = Vec::new();
        for path in registered.iter().chain(&pending) {
            if on_machine.iter().any(|c| c.root == *path) {
                continue;
            }
            if let Ok(Some(ctx)) = Context::load(path) {
                on_machine.push(ctx);
            }
        }

        for ctx in &on_machine {
            if !(all || pending.contains(&ctx.root)) || ctx.kind == ContextKind::Root {
                continue;
            }
            let name = dir_name(&ctx.root);
            let wired = layout.chain(&ctx.root).and_then(|chain| {
                wire_context(
                    &chain,
                    &adapters,
                    layout,
                    Some(&self.inner.machine),
                    WireOptions::default(),
                )
            });
            match wired {
                Ok(report) => {
                    let mut changed = Vec::new();
                    if report.mise_changed {
                        changed.push("mise");
                    }
                    if report.claude_changed {
                        changed.push("claude settings");
                    }
                    if !changed.is_empty() {
                        self.log("wire", format!("{name}: {}", changed.join(", ")));
                    }
                }
                Err(e) => self.log("wire", format!("{name}: {e}")),
            }
        }

        let managed = layout.managed_gitconfig();
        let includes = match git::includes(&on_machine, layout) {
            Ok(includes) => includes,
            Err(e) => {
                self.log("wire", format!("git: {e}"));
                return;
            }
        };
        match git::write_gitconfig(&managed, &includes) {
            Ok(true) if !includes.is_empty() => {
                let names: Vec<String> = includes.iter().map(|i| dir_name(&i.context)).collect();
                self.log("wire", format!("git: identities for {}", names.join(", ")));
            }
            Ok(_) => {}
            Err(e) => self.log("wire", format!("git: {e}")),
        }
        // Once, and only when some context has an identity to apply.
        if !includes.is_empty() {
            match git::ensure_include(&layout.home.join(".gitconfig"), &managed) {
                Ok(true) => self.log("wire", "git: ~/.gitconfig now includes roam's identities"),
                Ok(false) => {}
                Err(e) => self.log("wire", format!("git: {e}")),
            }
        }
    }
}
