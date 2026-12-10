//! From adapters and declarations to what the reconciler needs: one
//! [`ProfileRules`] per profile, plus who owns which transcript.
//!
//! `roam-profiles` renders ignore lines itself and `roam-reconcile` takes
//! allow rules; this module is the bridge between the two.

use roam_core::{Context, Layout};
use roam_profiles::adapter::{Adapter, Merge, Registry, Sessions};
use roam_profiles::resolve::decl_home;
use roam_reconcile::{ProfileRules, registry};
use std::path::{Component, Path, PathBuf};

/// A profile folder and the tool it belongs to.
#[derive(Debug, Clone, PartialEq)]
pub struct OwnedProfile {
    pub tool: String,
    pub home: PathBuf,
    /// Where the tool keeps transcripts, for agent CLIs.
    pub sessions: Option<Sessions>,
}

/// A transcript file, as its adapter describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transcript {
    pub tool: String,
    pub merge: Merge,
    /// The file name without its extension.
    pub id: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProfileSet {
    /// Profiles inside registered contexts and named profiles.
    pub profiles: Vec<ProfileRules>,
    /// Default profiles `[defaults]` opts into sync.
    pub default_profiles: Vec<ProfileRules>,
    /// Every profile above, for looking up transcripts.
    pub owned: Vec<OwnedProfile>,
    pub warnings: Vec<String>,
}

fn clean(entry: &str) -> Option<&str> {
    let entry = entry.trim();
    let safe = !entry.is_empty()
        && Path::new(entry)
            .components()
            .all(|c| matches!(c, Component::Normal(_)));
    safe.then_some(entry)
}

/// The allow rules of a profile, in the format of
/// `roam_reconcile::ignores::ProfileIgnore::rules`: cache files denied
/// first, then secrets (allowed only with `sync_secrets`), then portable
/// and state files. Empty (nothing syncs) without an adapter or with
/// `sync = false`.
pub fn allow_rules(adapter: Option<&Adapter>, sync: bool, sync_secrets: bool) -> Vec<String> {
    let Some(adapter) = adapter.filter(|_| sync) else {
        return Vec::new();
    };
    let mut rules = Vec::new();
    rules.extend(
        adapter
            .cache
            .iter()
            .filter_map(|e| clean(e))
            .map(|e| format!("!{e}")),
    );
    for entry in adapter.secret.iter().filter_map(|e| clean(e)) {
        rules.push(if sync_secrets {
            entry.to_string()
        } else {
            format!("!{entry}")
        });
    }
    rules.extend(
        adapter
            .sync
            .iter()
            .chain(&adapter.state)
            .filter_map(|e| clean(e))
            .map(str::to_string),
    );
    rules
}

fn sub_dirs(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Every profile roam knows on this machine. Never fails: what cannot be
/// read becomes a warning, and that profile does not sync.
pub fn profile_set(layout: &Layout, adapters: &Registry) -> ProfileSet {
    let mut set = ProfileSet::default();
    let add = |set: &mut ProfileSet, default: bool, tool: &str, home: PathBuf, allow| {
        if set.owned.iter().any(|o| o.home == home) {
            return;
        }
        set.owned.push(OwnedProfile {
            tool: tool.to_string(),
            home: home.clone(),
            sessions: adapters.get(tool).and_then(|a| a.sessions.clone()),
        });
        let rules = ProfileRules {
            tool: tool.to_string(),
            home,
            allow,
        };
        if default {
            set.default_profiles.push(rules);
        } else {
            set.profiles.push(rules);
        }
    };

    let entries = match registry::entries(layout) {
        Ok(entries) => entries,
        Err(e) => {
            set.warnings.push(e.to_string());
            Vec::new()
        }
    };
    for entry in entries {
        let ctx = match Context::load(&entry.path) {
            Ok(Some(ctx)) => ctx,
            // Not on this machine, or reported by the reconciler.
            Ok(None) | Err(_) => continue,
        };
        for (tool, decl) in &ctx.config.tools {
            if decl.profile.is_some() {
                continue;
            }
            match decl_home(&ctx.root, ctx.kind, tool, decl, layout) {
                Ok(Some(home)) => {
                    let allow = allow_rules(
                        adapters.get(tool),
                        decl.sync.unwrap_or(true),
                        decl.sync_secrets,
                    );
                    add(&mut set, false, tool, home, allow);
                }
                Ok(None) => {}
                Err(e) => set.warnings.push(e.to_string()),
            }
        }
    }

    // Named profiles: secrets never sync from them.
    let named = layout.control_dir.join("profiles");
    for tool in sub_dirs(&named) {
        for name in sub_dirs(&named.join(&tool)) {
            let allow = allow_rules(adapters.get(&tool), true, false);
            add(
                &mut set,
                false,
                &tool,
                layout.named_profile(&tool, &name),
                allow,
            );
        }
    }

    match layout.load_control() {
        Ok(control) => {
            for (tool, decl) in &control.defaults {
                if decl.sync != Some(true) || decl.home.is_some() || decl.profile.is_some() {
                    continue;
                }
                let Some(adapter) = adapters.get(tool) else {
                    set.warnings
                        .push(format!("[defaults] {tool}: no adapter, so nothing syncs"));
                    continue;
                };
                let Some(home) = adapter.default_home(&layout.home) else {
                    set.warnings.push(format!(
                        "[defaults] {tool}: the adapter names no default_home, so nothing syncs"
                    ));
                    continue;
                };
                let allow = allow_rules(Some(adapter), true, decl.sync_secrets);
                add(&mut set, true, tool, home, allow);
            }
        }
        Err(e) => set.warnings.push(e.to_string()),
    }
    set
}

/// The transcript at `path`, if a profile in `owned` says it is one. The
/// deepest profile that contains the path decides.
pub fn transcript(owned: &[OwnedProfile], path: &Path) -> Option<Transcript> {
    let profile = owned
        .iter()
        .filter(|o| path.starts_with(&o.home))
        .max_by_key(|o| o.home.components().count())?;
    let sessions = profile.sessions.as_ref()?;
    let rel = roam_reconcile::ignores::rel_path(&profile.home, path)?;
    if !crate::glob::matches(&sessions.path, &rel) {
        return None;
    }
    Some(Transcript {
        tool: profile.tool.clone(),
        merge: sessions.merge,
        id: path.file_stem()?.to_string_lossy().into_owned(),
    })
}
