//! Contexts: `init`, `adopt`, `use`, `unuse`, `share`, `unshare`,
//! `exclude`.

use super::{current_context, install_claude_hooks, local_contexts, rewire};
use crate::args::Args;
use crate::util::{self, Result, fail, short, tilde};
use roam_core::config::{self, ContextConfig};
use roam_core::{Context, ContextKind, Layout, paths};
use roam_profiles::adopt::{self, ApplyOptions, GitWiring};
use roam_profiles::inherit::LinkStatus;
use roam_profiles::resolve::{Overrides, decl_home, resolve_dir};
use roam_profiles::wiring::{UseOptions, unuse_tool as unuse, use_tool as declare};
use roam_profiles::{Registry, git, gitexclude};
use roam_reconcile::registry;
use std::path::{Path, PathBuf};

fn name_of(path: &Path, layout: &Layout) -> String {
    if path == layout.home {
        return "~".to_string();
    }
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// Folders below `dir` that are contexts already (`.roam/roam.toml`).
fn nested_contexts(dir: &Path) -> Vec<PathBuf> {
    const SKIP: &[&str] = &[
        ".git",
        ".roam",
        "node_modules",
        "target",
        ".venv",
        ".terraform",
    ];
    let mut out = Vec::new();
    let mut stack = vec![(dir.to_path_buf(), 0u32)];
    while let Some((folder, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if !kind.is_dir() {
                continue;
            }
            let name = entry.file_name();
            if SKIP.iter().any(|s| name == *s) {
                continue;
            }
            let path = entry.path();
            if paths::context_config(&path).is_file() {
                out.push(path.clone());
            }
            if depth < 5 {
                stack.push((path, depth + 1));
            }
        }
    }
    out.sort();
    out
}

/// Install Claude Code's hooks in every Claude profile a context declares.
fn claude_hooks_for(ctx_root: &Path, layout: &Layout) {
    let Ok(Some(ctx)) = Context::load(ctx_root) else {
        return;
    };
    if let Some(decl) = ctx.config.tools.get(roam_agents::claude::AGENT)
        && let Ok(Some(home)) = decl_home(&ctx.root, ctx.kind, "claude", decl, layout)
    {
        install_claude_hooks(&home.join("settings.json"), layout);
    }
}

/// `roam init`: make the current folder a context, register it (and the
/// contexts nested in it), keep `.roam/` out of git and wire it.
pub fn init(args: Args) -> Result {
    args.finish()?;
    let layout = util::layout()?;
    let dir = util::cwd()?;
    if dir == layout.home {
        return Err(fail(
            "the home folder is the root context already: run roam use <tool> here to set the defaults",
        ));
    }
    if dir.starts_with(&layout.control_dir) || layout.control_dir.starts_with(&dir) {
        return Err(fail("the control folder can't be part of a context"));
    }
    let config_path = paths::context_config(&dir);
    let existed = config_path.is_file();
    if !existed {
        config::save(&config_path, &ContextConfig::default())?;
    }
    let ctx = Context::load(&dir)?.ok_or_else(|| fail("the context file vanished"))?;
    let name = name_of(&dir, &layout);
    let kind = if ctx.kind == ContextKind::Repo {
        "repo"
    } else {
        "workspace"
    };
    if existed {
        say!("✓ {name} is already a context ({kind})");
    } else {
        say!(
            "✓ {name} is now a context ({kind}): tools can have their own login and settings here"
        );
    }

    let mut contexts = vec![dir.clone()];
    let nested = nested_contexts(&dir);
    contexts.extend(nested.iter().cloned());
    match layout.machine_name()? {
        Some(me) => {
            for root in &contexts {
                if let Err(e) = registry::register(&layout, &me, root) {
                    say!("⚠ {}: not registered: {e}", tilde(root, &layout.home));
                }
            }
            if !nested.is_empty() {
                say!(
                    "✓ {} inside registered too: {}",
                    util::plural(nested.len() as u64, "context"),
                    nested
                        .iter()
                        .map(|p| short(p, &dir, &layout.home))
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
        }
        None => say!("⚠ not registered for sync: this machine has no name yet (roam setup)"),
    }
    for root in &contexts {
        let added = gitexclude::ensure_excluded(root, gitexclude::DEFAULT_PATTERNS)?;
        if !added.is_empty() {
            let file = gitexclude::exclude_file(root)?
                .map(|f| short(&f, root, &layout.home))
                .unwrap_or_default();
            say!("  kept out of git ({file}): {}", added.join(", "));
        }
    }
    let registry = Registry::load(&layout)?;
    rewire(&layout, &registry, &dir, &contexts);
    for root in &contexts {
        claude_hooks_for(root, &layout);
    }

    match layout.sync_root(&dir)? {
        Some(root) if root.root != dir => say!(
            "✓ travels with {} ({})",
            name_of(&root.root, &layout),
            tilde(&root.root, &layout.home)
        ),
        Some(root) if root.config.machines.len() > 1 => {
            say!("✓ lives on {}", root.config.machines.join(", "));
            util::nudge_daemon(&layout);
        }
        _ => {
            say!("  on this machine only");
            let share = if layout.machine_name()?.is_some() {
                "roam share <machine> to have it on another machine too"
            } else {
                "after roam setup: roam share <machine>"
            };
            say!(
                "{}",
                crate::style::dim(&format!(
                    "next: roam use <tool>, e.g. roam use gh · {share}"
                ))
            );
        }
    }
    Ok(())
}

/// `roam adopt <dir> [--yes]`.
pub fn adopt(mut args: Args) -> Result {
    let yes = args.flag(&["--yes", "-y"]);
    let target = args.need("folder")?;
    args.finish()?;
    let layout = util::layout()?;
    let cwd = util::cwd()?;
    let dir = cwd
        .join(&target)
        .canonicalize()
        .map_err(|e| fail(format!("{target}: {e}")))?;
    let registry = Registry::load(&layout)?;
    let folders = match roam_syncthing::Syncthing::discover() {
        Ok(syncthing) => {
            use roam_core::transport::Transport;
            match syncthing.folders() {
                Ok(folders) => folders,
                Err(e) => {
                    say!("⚠ Syncthing folders not checked: {e}");
                    Vec::new()
                }
            }
        }
        Err(e) => {
            say!("⚠ Syncthing folders not checked: {e}");
            Vec::new()
        }
    };
    let user_gitconfig = layout.home.join(".gitconfig");
    let plan = adopt::plan(&dir, &user_gitconfig, &folders, &registry, &layout)?;
    let name = name_of(&dir, &layout);
    for line in plan.summary() {
        say!("{line}");
    }
    for note in &plan.notes {
        say!("⚠ {note}");
    }
    if let Some(folder) = &plan.existing_folder {
        say!(
            "⚠ the Syncthing folder {folder} already syncs this path; roam leaves it as it is and won't share the path itself while it exists"
        );
    }
    if !plan.unknown_devices.is_empty() {
        say!(
            "⚠ that folder is also shared with devices roam doesn't know: {}",
            plan.unknown_devices.join(", ")
        );
    }
    if plan.is_empty() {
        say!("nothing to adopt in {}", tilde(&dir, &layout.home));
        return Ok(());
    }
    if !util::confirm("take over this wiring?", yes) {
        say!("nothing changed");
        return Ok(());
    }
    let others = local_contexts(&layout, &[]);
    let report = adopt::apply(
        &plan,
        &registry,
        &layout,
        &ApplyOptions {
            wire: Default::default(),
            git: Some(GitWiring {
                user_gitconfig: &user_gitconfig,
                other_contexts: &others,
            }),
        },
    )?;
    if !plan.is_root
        && let Some(me) = layout.machine_name()?
    {
        registry::register(&layout, &me, &dir)?;
    }
    if plan.is_root {
        say!("✓ defaults adopted, logins unchanged");
    } else {
        say!("✓ {name} adopted, logins unchanged");
        claude_hooks_for(&dir, &layout);
    }
    if !report.excluded.is_empty() {
        say!(
            "✓ {} added to .git/info/exclude",
            report.excluded.join(", ")
        );
    }
    for item in &report.redundant {
        let place = match item.evidence.line {
            Some(line) => format!("{}:{line}", tilde(&item.evidence.file, &layout.home)),
            None => tilde(&item.evidence.file, &layout.home),
        };
        say!(
            "→ now redundant, you may remove it: {place} {} ({})",
            item.evidence.text,
            item.reason
        );
    }
    if !plan.is_root {
        util::nudge_daemon(&layout);
    }
    Ok(())
}

fn link_lines(links: &[roam_profiles::inherit::LinkOutcome], layout: &Layout) {
    for link in links {
        let target = tilde(&link.target, &layout.home);
        match &link.status {
            LinkStatus::Linked => {
                say!("  {} shared with your usual config ({target})", link.file)
            }
            LinkStatus::LinkedTargetMissing => say!(
                "  {} shared with your usual config ({target}, not there yet)",
                link.file
            ),
            LinkStatus::Conflict(why) => say!("⚠ {}: {why}; left as it is", link.file),
            // Found in the UX pass: a rerun without --inherit dropped the
            // link under a ✓.
            LinkStatus::Removed => say!(
                "⚠ {} no longer shared with your usual config (no --inherit {} this time)",
                link.file,
                link.file
            ),
            LinkStatus::AlreadyLinked | LinkStatus::NotLinked => {}
        }
    }
}

/// `roam use <tool> [--home P] [--inherit F…] [--profile N]`.
pub fn use_tool(mut args: Args) -> Result {
    let home = args.value("--home")?;
    let profile = args.value("--profile")?;
    let inherit = args.multi("--inherit")?;
    let tool = args.need("tool")?;
    args.finish()?;
    let layout = util::layout()?;
    let dir = util::cwd()?;
    let root = current_context(&layout, &dir)?;
    let registry = Registry::load(&layout)?;
    // Without an adapter roam can't point the tool at a profile: refuse,
    // rather than write a declaration that does nothing.
    if registry.get(&tool).is_none() {
        let known: Vec<&str> = registry.tools().collect();
        return Err(util::fail(unknown_tool(&tool, &known)));
    }
    let report = declare(
        &root,
        &tool,
        &UseOptions {
            home,
            inherit,
            profile,
        },
        &registry,
        &layout,
    )?;
    let name = name_of(&root, &layout);
    match &report.home {
        Some(profile_home) => {
            let now = if report.created { "now uses" } else { "uses" };
            let which = match &report.decl.profile {
                Some(profile) => format!("the shared {profile} profile"),
                None => "its own profile".to_string(),
            };
            let new = if report.created { " (new)" } else { "" };
            say!(
                "✓ {tool} in {name} {now} {which}: {}{new}",
                tilde(profile_home, &layout.home)
            );
        }
        None => say!("✓ {tool} declared in the defaults: it keeps your usual config"),
    }
    link_lines(&report.links, &layout);
    if let Some(previous) = &report.previous_home {
        say!(
            "⚠ the previous profile stays at {}; logins saved there don't follow (roam login {tool})",
            tilde(previous, &layout.home)
        );
    }
    rewire(&layout, &registry, &root, std::slice::from_ref(&root));
    if let Some(profile_home) = &report.home {
        if tool == roam_agents::claude::AGENT {
            install_claude_hooks(&profile_home.join("settings.json"), &layout);
        }
        if tool == git::TOOL {
            let identity = git::identity_file(profile_home);
            if !identity.exists() {
                let file = tilde(&identity, &layout.home);
                let file = if file.contains([' ', '\'', '"']) {
                    roam_profiles::hook::posix_quote(&identity.display().to_string())
                } else {
                    file
                };
                say!("{}", crate::style::dim("next: set who you commit as here:"));
                say!(
                    "{}",
                    crate::style::dim(&format!("  git config -f {file} user.name \"Your Name\""))
                );
                say!(
                    "{}",
                    crate::style::dim(&format!(
                        "  git config -f {file} user.email \"you@example.com\""
                    ))
                );
            }
        } else if report.created
            && registry.get(&tool).is_some_and(|a| {
                // Inheriting the login file itself shares the login.
                a.login.is_some() && !report.decl.inherit.iter().any(|f| a.secret.contains(f))
            })
        {
            say!(
                "{}",
                crate::style::dim(&format!("next: roam login {tool} (once on each machine)"))
            );
        }
    }
    Ok(())
}

/// Why `roam use <tool>` refuses a tool without an adapter, with the
/// closest known name when there is one (`gh-cli` → `gh`).
fn unknown_tool(tool: &str, known: &[&str]) -> String {
    let close = known
        .iter()
        .filter(|k| tool.contains(**k) || k.contains(tool) || distance(tool, k) <= 2)
        .min_by_key(|k| distance(tool, k));
    let mut text = format!("roam has no adapter for \"{tool}\"");
    if let Some(close) = close {
        text.push_str(&format!(". Did you mean {close}?"));
    }
    text.push_str(&format!(
        "\n  Known: {} (roam adapter ls)\n  Another tool: describe it first with roam adapter new {tool}, then roam use {tool}",
        known.join(", ")
    ));
    text
}

/// Edit distance (insertions, deletions, substitutions) between two names.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut previous = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let substitute = previous + usize::from(ca != *cb);
            previous = row[j + 1];
            row[j + 1] = substitute.min(row[j] + 1).min(row[j + 1] + 1);
        }
    }
    row[b.len()]
}

/// `roam unuse <tool>`.
pub fn unuse_tool(mut args: Args) -> Result {
    let tool = args.need("tool")?;
    args.finish()?;
    let layout = util::layout()?;
    let dir = util::cwd()?;
    let root = current_context(&layout, &dir)?;
    let registry = Registry::load(&layout)?;
    let report = unuse(&root, &tool, &registry, &layout)?;
    if !report.was_declared {
        say!(
            "{tool} has no profile of its own in {}",
            name_of(&root, &layout)
        );
        return Ok(());
    }
    link_lines(&report.links, &layout);
    let now = resolve_dir(&tool, &root, &Overrides::default(), &layout)?;
    let back_to = match &now.context {
        Some(ctx) => format!("{}'s profile", name_of(ctx, &layout)),
        None => "your usual config".to_string(),
    };
    let kept = match &report.kept_home {
        // The folder `roam use` made under `.roam/`, never used: nothing to
        // keep (`remove_dir` only removes an empty one).
        Some(home) if home.starts_with(root.join(".roam")) && std::fs::remove_dir(home).is_ok() => {
            format!(" ({} was empty: removed)", short(home, &root, &layout.home))
        }
        Some(home) => format!(
            " (its folder stays at {})",
            short(home, &root, &layout.home)
        ),
        None => String::new(),
    };
    say!(
        "✓ {tool} in {}: back to {back_to}{kept}",
        name_of(&root, &layout)
    );
    rewire(&layout, &registry, &root, std::slice::from_ref(&root));
    Ok(())
}

fn sync_root_name(layout: &Layout, dir: &Path) -> String {
    layout
        .sync_root(dir)
        .ok()
        .flatten()
        .map(|ctx| name_of(&ctx.root, layout))
        .unwrap_or_else(|| "this folder".to_string())
}

/// `roam share <machine>`.
pub fn share(mut args: Args) -> Result {
    let machine = args.need("machine")?;
    args.finish()?;
    let layout = util::layout()?;
    let dir = util::cwd()?;
    let changed = roam_reconcile::share(&layout, &dir, &machine)?;
    let name = sync_root_name(&layout, &dir);
    if changed {
        say!("✓ {name} also lives on {machine}");
        util::nudge_daemon(&layout);
    } else {
        say!("{name} already lives on {machine}");
    }
    Ok(())
}

/// `roam unshare <machine>`.
pub fn unshare(mut args: Args) -> Result {
    let machine = args.need("machine")?;
    args.finish()?;
    let layout = util::layout()?;
    let dir = util::cwd()?;
    let changed = roam_reconcile::unshare(&layout, &dir, &machine)?;
    let name = sync_root_name(&layout, &dir);
    if changed {
        say!("✓ {name} no longer syncs with {machine}; {machine} keeps its copy");
        util::nudge_daemon(&layout);
    } else {
        say!("{name} isn't shared with {machine}");
    }
    Ok(())
}

/// `roam exclude <path>`.
pub fn exclude(mut args: Args) -> Result {
    let path = args.need("path")?;
    args.finish()?;
    let layout = util::layout()?;
    let dir = util::cwd()?;
    let changed = roam_reconcile::exclude(&layout, &dir, Path::new(&path))?;
    if changed {
        say!("✓ {path} stays on each machine");
        util::nudge_daemon(&layout);
    } else {
        say!("{path} is already kept on each machine");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const KNOWN: [&str; 6] = ["aws", "claude", "codex", "gh", "git", "glab"];

    #[test]
    fn an_unknown_tool_is_refused_with_the_closest_name() {
        let text = unknown_tool("gh-cli", &KNOWN);
        assert!(
            text.starts_with("roam has no adapter for \"gh-cli\". Did you mean gh?"),
            "{text}"
        );
        assert!(text.contains("Known: aws, claude, codex, gh, git, glab (roam adapter ls)"));
        assert!(text.contains("roam adapter new gh-cli, then roam use gh-cli"));
        assert!(unknown_tool("cluade", &KNOWN).contains("Did you mean claude?"));
        assert!(unknown_tool("claude-code", &KNOWN).contains("Did you mean claude?"));
        assert!(unknown_tool("glabb", &KNOWN).contains("Did you mean glab?"));
        // Nothing close: no guess.
        assert!(!unknown_tool("non-existing-cmd", &KNOWN).contains("Did you mean"));
        assert!(!unknown_tool("kubectl", &KNOWN).contains("Did you mean"));
    }

    #[test]
    fn edit_distance() {
        assert_eq!(distance("gh", "gh"), 0);
        assert_eq!(distance("cluade", "claude"), 2);
        assert_eq!(distance("glabb", "glab"), 1);
        assert_eq!(distance("", "aws"), 3);
    }
}
