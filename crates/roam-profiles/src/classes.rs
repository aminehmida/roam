//! File classes → Syncthing ignore rules (DESIGN.md §8, §10).
//!
//! Only the files an adapter lists leave the machine. For each profile this
//! module produces an allowlist, as ignore-file lines relative to the sync
//! root, for the reconciler to put in the folder's ignore file.
//!
//! Syncthing uses the first pattern that matches, so each block is ordered:
//! cache (ignored), secrets (ignored, or included with `sync_secrets`),
//! portable and state files (included), then everything else in the profile
//! (ignored). Blocks of different profiles don't overlap, so their order
//! doesn't matter, but they must come before any broader rule.

use crate::adapter::{Adapter, Registry};
use crate::resolve::{Layout, decl_home};
use crate::util::{clean_rel_path, other};
use roam_core::{Context, ContextKind, Result, ToolDecl, paths};
use std::path::{Path, PathBuf};

/// Escape a literal path for a Syncthing ignore pattern.
pub fn escape_pattern(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for c in path.chars() {
        if matches!(c, '\\' | '*' | '?' | '[' | ']' | '{' | '}') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// A path relative to the sync root as a rooted pattern prefix: `""` for the
/// root itself, else `/a/b`.
fn prefix(profile_rel: &Path) -> String {
    let parts: Vec<String> = profile_rel
        .components()
        .map(|c| escape_pattern(&c.as_os_str().to_string_lossy()))
        .collect();
    if parts.is_empty() {
        String::new()
    } else {
        format!("/{}", parts.join("/"))
    }
}

/// The ignore rules for one profile.
///
/// - `profile_rel`: the profile folder relative to the sync root; empty when
///   the profile folder is the sync root.
/// - `sync`: `false` keeps the whole profile on the machine.
/// - `sync_secrets`: also sync the adapter's secret files.
///
/// Without an adapter nothing is listed, so nothing syncs. Adapter entries
/// are Syncthing patterns relative to the profile (`skills/`, `*.lock`); a
/// folder entry covers everything in it.
pub fn profile_ignore_rules(
    adapter: Option<&Adapter>,
    profile_rel: &Path,
    sync: bool,
    sync_secrets: bool,
) -> Vec<String> {
    let base = prefix(profile_rel);
    let everything = if base.is_empty() {
        "/**".to_string()
    } else {
        base.clone()
    };
    let Some(adapter) = adapter.filter(|_| sync) else {
        return vec![everything];
    };
    let entry = |file: &String| {
        clean_rel_path("file", file)
            .ok()
            .map(|clean| format!("{base}/{}", clean.display()))
    };
    let mut rules = Vec::new();
    rules.extend(adapter.cache.iter().filter_map(entry));
    for pattern in adapter.secret.iter().filter_map(entry) {
        rules.push(if sync_secrets {
            format!("!{pattern}")
        } else {
            pattern
        });
    }
    for pattern in adapter.sync.iter().chain(&adapter.state).filter_map(entry) {
        rules.push(format!("!{pattern}"));
    }
    rules.push(format!("{base}/**"));
    rules
}

/// The ignore rules for the profiles a context keeps inside itself, relative
/// to `sync_root` (the context itself or one above it). Tools that use a
/// named profile are skipped: those live in the control folder, see
/// [`named_profile_ignore_rules`].
pub fn context_ignore_rules(
    sync_root: &Path,
    ctx: &Context,
    registry: &Registry,
    layout: &Layout,
) -> Result<Vec<String>> {
    let mut rules = Vec::new();
    if ctx.kind == ContextKind::Root {
        return Ok(rules);
    }
    for (tool, decl) in &ctx.config.tools {
        if decl.profile.is_some() {
            continue;
        }
        let Some(home) = decl_home(&ctx.root, ctx.kind, tool, decl, layout)? else {
            continue;
        };
        let rel = home.strip_prefix(sync_root).map_err(|_| {
            other(format!(
                "{}: profile {} is outside the sync root {}",
                tool,
                home.display(),
                sync_root.display()
            ))
        })?;
        rules.extend(profile_ignore_rules(
            registry.get(tool),
            rel,
            decl.sync.unwrap_or(true),
            decl.sync_secrets,
        ));
    }
    Ok(rules)
}

/// Rules that keep everything else in a context's `.roam` folder on the
/// machine, except `roam.toml`. Put them after the context's profile rules
/// and after any other rule that includes files under `.roam`.
pub fn roam_dir_fallback_rules(sync_root: &Path, context_root: &Path) -> Result<Vec<String>> {
    let rel = context_root.strip_prefix(sync_root).map_err(|_| {
        other(format!(
            "{} is outside the sync root {}",
            context_root.display(),
            sync_root.display()
        ))
    })?;
    let base = prefix(&rel.join(paths::ROAM_DIR));
    Ok(vec![
        format!("!{base}/{}", paths::CONFIG_FILE),
        format!("{base}/**"),
    ])
}

/// Everything roam needs in the ignore file of one sync root, for the
/// reconciler. See [`sync_root_rules`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncRootRules {
    /// One block per profile kept inside the sync root: the profile folder
    /// relative to the sync root, and its allow (`!…`) and deny lines. The
    /// order inside a block matters. Blocks are sorted deepest path first.
    pub profiles: Vec<(PathBuf, Vec<String>)>,
    /// Allow lines for the `.roam` files that must sync: each context's
    /// `roam.toml`.
    pub roam_files: Vec<String>,
    /// Deny lines that keep the rest of each context's `.roam` folder on
    /// the machine (`.roam/local/`, profiles of unknown tools, …).
    pub roam_dirs: Vec<String>,
}

impl SyncRootRules {
    /// All the lines, in the order the ignore file needs them:
    ///
    /// 1. every block of `profiles`, each kept whole and in its own order;
    /// 2. `roam_files`;
    /// 3. `roam_dirs`.
    ///
    /// Syncthing uses the first pattern that matches a path, so the
    /// reconciler must write these lines as one block at the top of the
    /// ignore file, before the base template, the context `exclude` lines
    /// and the user section. Anything that should sync from a `.roam`
    /// folder besides `roam_files` needs its own allow line between steps 2
    /// and 3. A rule placed above this block could sync a secret or hide a
    /// profile file; rules below it can't change what it decides.
    pub fn lines(&self) -> Vec<String> {
        self.profiles
            .iter()
            .flat_map(|(_, rules)| rules.iter())
            .chain(&self.roam_files)
            .chain(&self.roam_dirs)
            .cloned()
            .collect()
    }
}

/// The profile and `.roam` rules for a sync root.
///
/// `contexts` are the sync root's own context and every context nested in
/// it (any order; the root context is ignored). A context under a path that
/// one of the others lists in `exclude` is skipped: that folder stays on
/// each machine, so it gets no allow lines. A context outside `sync_root`
/// is an error.
///
/// Profiles that live elsewhere are not included: named profiles
/// ([`named_profile_ignore_rules`], for the control folder) and default
/// profiles ([`default_profile_ignore_rules`]).
pub fn sync_root_rules(
    sync_root: &Path,
    contexts: &[Context],
    registry: &Registry,
    layout: &Layout,
) -> Result<SyncRootRules> {
    let excluded: Vec<PathBuf> = contexts
        .iter()
        .flat_map(|ctx| ctx.config.exclude.iter().map(|path| ctx.root.join(path)))
        .collect();
    let mut included: Vec<&Context> = contexts
        .iter()
        .filter(|ctx| ctx.kind != ContextKind::Root)
        .filter(|ctx| !excluded.iter().any(|path| ctx.root.starts_with(path)))
        .collect();
    included.sort_by(|a, b| a.root.cmp(&b.root));
    included.dedup_by(|a, b| a.root == b.root);

    let mut out = SyncRootRules::default();
    for ctx in included {
        for (tool, decl) in &ctx.config.tools {
            if decl.profile.is_some() {
                continue;
            }
            let Some(home) = decl_home(&ctx.root, ctx.kind, tool, decl, layout)? else {
                continue;
            };
            let rel = home.strip_prefix(sync_root).map_err(|_| {
                other(format!(
                    "{tool}: profile {} is outside the sync root {}",
                    home.display(),
                    sync_root.display()
                ))
            })?;
            if out.profiles.iter().any(|(path, _)| path == rel) {
                continue;
            }
            let rules = profile_ignore_rules(
                registry.get(tool),
                rel,
                decl.sync.unwrap_or(true),
                decl.sync_secrets,
            );
            out.profiles.push((rel.to_path_buf(), rules));
        }
        let mut fallback = roam_dir_fallback_rules(sync_root, &ctx.root)?.into_iter();
        out.roam_files.extend(fallback.next());
        out.roam_dirs.extend(fallback);
    }
    // A profile nested in another profile's folder must be decided first.
    out.profiles.sort_by(|(a, _), (b, _)| {
        b.components()
            .count()
            .cmp(&a.components().count())
            .then_with(|| a.cmp(b))
    });
    Ok(out)
}

/// The ignore rules for a default profile (`~/.claude`) synced as its own
/// folder. `None` unless `[defaults]` opts the tool in with `sync = true`
/// and the declaration doesn't move the profile elsewhere.
pub fn default_profile_ignore_rules(adapter: &Adapter, decl: &ToolDecl) -> Option<Vec<String>> {
    if decl.sync != Some(true) || decl.home.is_some() || decl.profile.is_some() {
        return None;
    }
    Some(profile_ignore_rules(
        Some(adapter),
        Path::new(""),
        true,
        decl.sync_secrets,
    ))
}

/// The ignore rules for every named profile under `~/.roam/profiles`,
/// relative to the control folder. Secrets never sync from named profiles.
pub fn named_profile_ignore_rules(registry: &Registry, layout: &Layout) -> Result<Vec<String>> {
    let mut rules = Vec::new();
    let profiles = layout.control_dir.join("profiles");
    for tool in sorted_dirs(&profiles)? {
        for name in sorted_dirs(&profiles.join(&tool))? {
            let rel = Path::new("profiles").join(&tool).join(&name);
            rules.extend(profile_ignore_rules(registry.get(&tool), &rel, true, false));
        }
    }
    Ok(rules)
}

fn sorted_dirs(dir: &Path) -> Result<Vec<String>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(roam_core::Error::io(dir, e)),
    };
    let mut names: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.path().is_dir())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resolve::tests::{ctx, decl};

    #[test]
    fn glab_profile_block() {
        let registry = Registry::built_in();
        let rules =
            profile_ignore_rules(registry.get("glab"), Path::new(".roam/glab"), true, false);
        assert_eq!(
            rules,
            [
                "/.roam/glab/config.lock",
                "/.roam/glab/recover",
                "/.roam/glab/config.yml",
                "!/.roam/glab/aliases.yml",
                "/.roam/glab/**",
            ]
        );
        // sync_secrets turns the secret into an include.
        let rules = profile_ignore_rules(registry.get("glab"), Path::new(".roam/glab"), true, true);
        assert_eq!(rules[2], "!/.roam/glab/config.yml");
        // sync = false, or no adapter: the whole profile stays here.
        let off = profile_ignore_rules(registry.get("glab"), Path::new("a b/[x]"), false, true);
        assert_eq!(off, ["/a b/\\[x\\]"]);
        assert_eq!(
            profile_ignore_rules(None, Path::new(".roam/foo"), true, false),
            ["/.roam/foo"]
        );
    }

    #[test]
    fn claude_profile_syncs_sessions_but_not_credentials() {
        let registry = Registry::built_in();
        let rules = profile_ignore_rules(
            registry.get("claude"),
            Path::new("api/.roam/claude"),
            true,
            false,
        );
        let pos = |rule: &str| {
            rules
                .iter()
                .position(|r| r == rule)
                .unwrap_or_else(|| panic!("{rule}"))
        };
        assert!(pos("/api/.roam/claude/.credentials.json") < pos("!/api/.roam/claude/projects"));
        assert!(pos("/api/.roam/claude/*.lock") < pos("!/api/.roam/claude/skills"));
        assert_eq!(rules.last().unwrap(), "/api/.roam/claude/**");
        assert!(rules.contains(&"!/api/.roam/claude/file-history".to_string()));
    }

    #[test]
    fn context_rules_are_relative_to_the_sync_root() {
        let registry = Registry::built_in();
        let layout = Layout::under(Path::new("/h"));
        let mut gh = decl(None, None);
        gh.sync = Some(false);
        let api = ctx(
            "/h/acme/api",
            ContextKind::Repo,
            &[
                ("aws", decl(Some(".config/aws"), None)),
                ("gh", gh),
                ("glab", decl(None, Some("oss"))),
                ("mystery", decl(None, None)),
            ],
        );
        let rules = context_ignore_rules(Path::new("/h/acme"), &api, &registry, &layout).unwrap();
        assert_eq!(
            rules,
            [
                "/api/.config/aws/sso/cache",
                "/api/.config/aws/cli/cache",
                "/api/.config/aws/credentials",
                "!/api/.config/aws/config",
                "/api/.config/aws/**",
                "/api/.roam/gh",
                "/api/.roam/mystery",
            ]
        );
        assert!(context_ignore_rules(Path::new("/elsewhere"), &api, &registry, &layout).is_err());
        assert_eq!(
            roam_dir_fallback_rules(Path::new("/h/acme"), Path::new("/h/acme/api")).unwrap(),
            ["!/api/.roam/roam.toml", "/api/.roam/**"]
        );
        assert_eq!(
            roam_dir_fallback_rules(Path::new("/h/acme"), Path::new("/h/acme")).unwrap(),
            ["!/.roam/roam.toml", "/.roam/**"]
        );
    }

    #[test]
    fn default_and_named_profiles() {
        let registry = Registry::built_in();
        let codex = registry.get("codex").unwrap();
        assert_eq!(default_profile_ignore_rules(codex, &decl(None, None)), None);
        let mut on = decl(None, None);
        on.sync = Some(true);
        assert_eq!(
            default_profile_ignore_rules(codex, &on).unwrap(),
            [
                "/auth.json",
                "!/config.toml",
                "!/AGENTS.md",
                "!/sessions",
                "/**"
            ]
        );

        let tmp = tempfile::tempdir().unwrap();
        let layout = Layout::under(tmp.path());
        assert!(
            named_profile_ignore_rules(&registry, &layout)
                .unwrap()
                .is_empty()
        );
        std::fs::create_dir_all(layout.named_profile("gh", "oss")).unwrap();
        std::fs::create_dir_all(layout.named_profile("zzz", "p")).unwrap();
        assert_eq!(
            named_profile_ignore_rules(&registry, &layout).unwrap(),
            [
                "/profiles/gh/oss/hosts.yml",
                "!/profiles/gh/oss/config.yml",
                "/profiles/gh/oss/**",
                "/profiles/zzz/p",
            ]
        );
    }

    #[test]
    fn sync_root_rules_for_the_reconciler() {
        let registry = Registry::built_in();
        let layout = Layout::under(Path::new("/h"));
        let mut acme = ctx(
            "/h/acme",
            ContextKind::Workspace,
            &[("glab", decl(None, None)), ("gh", decl(None, Some("oss")))],
        );
        acme.config.exclude = vec!["scratch".into()];
        let api = ctx(
            "/h/acme/api",
            ContextKind::Repo,
            &[("git", decl(None, None))],
        );
        let scratch = ctx(
            "/h/acme/scratch/x",
            ContextKind::Repo,
            &[("gh", decl(None, None))],
        );
        let root = ctx("/h", ContextKind::Root, &[("gh", decl(None, None))]);
        let rules = sync_root_rules(
            Path::new("/h/acme"),
            &[scratch.clone(), api, root, acme],
            &registry,
            &layout,
        )
        .unwrap();
        let paths: Vec<&Path> = rules.profiles.iter().map(|(p, _)| p.as_path()).collect();
        assert_eq!(paths, [Path::new("api/.roam/git"), Path::new(".roam/glab")]);
        assert_eq!(
            rules.roam_files,
            ["!/.roam/roam.toml", "!/api/.roam/roam.toml"]
        );
        assert_eq!(rules.roam_dirs, ["/.roam/**", "/api/.roam/**"]);
        assert_eq!(
            rules.lines(),
            [
                "!/api/.roam/git/config",
                "/api/.roam/git/**",
                "/.roam/glab/config.lock",
                "/.roam/glab/recover",
                "/.roam/glab/config.yml",
                "!/.roam/glab/aliases.yml",
                "/.roam/glab/**",
                "!/.roam/roam.toml",
                "!/api/.roam/roam.toml",
                "/.roam/**",
                "/api/.roam/**",
            ]
        );
        assert!(sync_root_rules(Path::new("/h/acme/api"), &[scratch], &registry, &layout).is_err());
    }
}
