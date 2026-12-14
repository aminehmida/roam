//! `roam use` / `roam unuse` (DESIGN.md §7.2, §18) and the per-context
//! wiring files (§9).
//!
//! `use` and `unuse` edit the context's `roam.toml` through
//! `roam_core::config`. They create a profile folder when it is missing and
//! manage `inherit` links; they never move or delete a profile folder.

use crate::adapter::Registry;
use crate::env::{Environment, environment_for_chain};
use crate::inherit::{self, LinkOutcome};
use crate::resolve::{Layout, Overrides, decl_home};
use crate::util::{other, validate_name};
use crate::{claude, mise};
use roam_core::{
    Context, ContextConfig, ContextKind, ControlConfig, Error, Result, ToolDecl, config, paths,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The options of `roam use <tool> [--home P] [--inherit F…] [--profile N]`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UseOptions {
    /// Profile path relative to the context.
    pub home: Option<String>,
    /// Files to link from the default profile.
    pub inherit: Vec<String>,
    /// Use the named profile `~/.roam/profiles/<tool>/<name>`.
    pub profile: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UseReport {
    pub tool: String,
    /// The config file that was edited.
    pub config: PathBuf,
    /// The declaration now in the config.
    pub decl: ToolDecl,
    /// The profile folder. `None` in the root context without `home` or
    /// `profile`: the tool keeps its normal config.
    pub home: Option<PathBuf>,
    /// Whether the profile folder was created (it is never replaced).
    pub created: bool,
    /// The profile folder the tool used here before, when it changed. It is
    /// left in place; logins saved in it don't follow (§8, stable paths).
    pub previous_home: Option<PathBuf>,
    /// What happened to each `inherit` link, removed ones first.
    pub links: Vec<LinkOutcome>,
    /// Whether an adapter describes the tool. Without one the profile can't
    /// reach the tool.
    pub adapter_known: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UnuseReport {
    pub tool: String,
    pub config: PathBuf,
    /// Whether the context declared the tool at all.
    pub was_declared: bool,
    /// The profile folder, still on disk: roam never deletes it.
    pub kept_home: Option<PathBuf>,
    /// The `inherit` links that were removed.
    pub links: Vec<LinkOutcome>,
}

/// The tool table of a context: `[tools]` of `<context>/.roam/roam.toml`,
/// or `[defaults]` of the control config for the root context (`$HOME`).
struct ToolTable {
    path: PathBuf,
    kind: ContextKind,
    file: TableFile,
}

enum TableFile {
    Control(ControlConfig),
    Context(ContextConfig),
}

impl ToolTable {
    fn load(context_root: &Path, layout: &Layout) -> Result<ToolTable> {
        if context_root == layout.home {
            let path = layout.control_config();
            let control = layout.load_control()?;
            return Ok(ToolTable {
                path,
                kind: ContextKind::Root,
                file: TableFile::Control(control),
            });
        }
        let path = paths::context_config(context_root);
        let Some(context) = config::load::<ContextConfig>(&path)? else {
            return Err(other(format!(
                "{} is not a context yet: run `roam init` there first",
                context_root.display()
            )));
        };
        let kind = if context_root.join(".git").exists() {
            ContextKind::Repo
        } else {
            ContextKind::Workspace
        };
        Ok(ToolTable {
            path,
            kind,
            file: TableFile::Context(context),
        })
    }

    fn tools(&mut self) -> &mut BTreeMap<String, ToolDecl> {
        match &mut self.file {
            TableFile::Control(control) => &mut control.defaults,
            TableFile::Context(context) => &mut context.tools,
        }
    }

    fn save(&self) -> Result<()> {
        match &self.file {
            TableFile::Control(control) => config::save(&self.path, control),
            TableFile::Context(context) => config::save(&self.path, context),
        }
    }
}

/// Give a context its own profile for a tool.
///
/// Running it again replaces `home`, `inherit` and `profile` with the new
/// options and keeps `sync`, `sync_secrets` and `login_args`. The profile folder is
/// created if missing. When the options point the tool at a different
/// folder, the old one stays where it is and is reported.
pub fn use_tool(
    context_root: &Path,
    tool: &str,
    options: &UseOptions,
    registry: &Registry,
    layout: &Layout,
) -> Result<UseReport> {
    validate_name("tool", tool)?;
    let mut table = ToolTable::load(context_root, layout)?;
    let kind = table.kind;
    let old = table.tools().get(tool).cloned();
    let decl = ToolDecl {
        home: options.home.clone(),
        inherit: options.inherit.clone(),
        profile: options.profile.clone(),
        sync: old.as_ref().and_then(|d| d.sync),
        sync_secrets: old.as_ref().is_some_and(|d| d.sync_secrets),
        login_args: old
            .as_ref()
            .map(|d| d.login_args.clone())
            .unwrap_or_default(),
    };
    let home = decl_home(context_root, kind, tool, &decl, layout)?;
    // A hand-edited declaration may be invalid; then there is no old home.
    let old_home = old.as_ref().and_then(|d| {
        decl_home(context_root, kind, tool, d, layout)
            .ok()
            .flatten()
    });
    let adapter = registry.get(tool);
    let default_home = adapter.and_then(|a| a.default_home(&layout.home));

    if !decl.inherit.is_empty() {
        let Some(default_home) = &default_home else {
            return Err(other(format!(
                "{tool}: can't inherit: the adapter doesn't say where the default profile is (default_home)"
            )));
        };
        match &home {
            None => {
                return Err(other(format!(
                    "{tool}: the default profile can't inherit from itself; add --home or --profile"
                )));
            }
            Some(home) if home == default_home => {
                return Err(other(format!(
                    "{tool}: this profile is the default profile"
                )));
            }
            Some(_) => {}
        }
    }

    let mut links = Vec::new();
    if let (Some(old), Some(old_home), Some(default_home)) = (&old, &old_home, &default_home) {
        let stale: Vec<String> = old
            .inherit
            .iter()
            .filter(|file| home.as_ref() != Some(old_home) || !decl.inherit.contains(file))
            .cloned()
            .collect();
        links.extend(inherit::unlink(default_home, old_home, &stale)?);
    }
    let mut created = false;
    if let Some(home) = &home {
        created = !home.exists();
        std::fs::create_dir_all(home).map_err(|e| Error::io(home, e))?;
        if let Some(default_home) = &default_home {
            links.extend(inherit::link(default_home, home, &decl.inherit)?);
        }
    }

    table.tools().insert(tool.to_string(), decl.clone());
    table.save()?;
    Ok(UseReport {
        tool: tool.to_string(),
        config: table.path.clone(),
        decl,
        previous_home: old_home.filter(|old| home.as_ref() != Some(old)),
        home,
        created,
        links,
        adapter_known: adapter.is_some(),
    })
}

/// Save the arguments `roam login <tool>` adds to the tool's login, in the
/// declaration of `tool` in this context. Returns whether the file changed;
/// `Ok(false)` too when the context doesn't declare the tool.
pub fn save_login_args(
    context_root: &Path,
    tool: &str,
    args: &[String],
    layout: &Layout,
) -> Result<bool> {
    let mut table = ToolTable::load(context_root, layout)?;
    let Some(decl) = table.tools().get_mut(tool) else {
        return Ok(false);
    };
    if decl.login_args == args {
        return Ok(false);
    }
    decl.login_args = args.to_vec();
    table.save()?;
    Ok(true)
}

/// Go back to the default (or the parent context's) profile for a tool: the
/// declaration and the `inherit` links go away, the profile folder stays.
pub fn unuse_tool(
    context_root: &Path,
    tool: &str,
    registry: &Registry,
    layout: &Layout,
) -> Result<UnuseReport> {
    validate_name("tool", tool)?;
    let mut table = ToolTable::load(context_root, layout)?;
    let kind = table.kind;
    let Some(old) = table.tools().remove(tool) else {
        return Ok(UnuseReport {
            tool: tool.to_string(),
            config: table.path.clone(),
            was_declared: false,
            kept_home: None,
            links: Vec::new(),
        });
    };
    let old_home = decl_home(context_root, kind, tool, &old, layout)
        .ok()
        .flatten();
    let default_home = registry
        .get(tool)
        .and_then(|a| a.default_home(&layout.home));
    let links = match (&old_home, &default_home) {
        (Some(old_home), Some(default_home)) => {
            inherit::unlink(default_home, old_home, &old.inherit)?
        }
        _ => Vec::new(),
    };
    table.save()?;
    Ok(UnuseReport {
        tool: tool.to_string(),
        config: table.path.clone(),
        was_declared: true,
        kept_home: old_home.filter(|home| home.exists()),
        links,
    })
}

/// Which per-context files [`wire_context`] keeps up to date.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WireOptions {
    /// roam's mise config file (`mise::CONFIG_REL`).
    pub mise: bool,
    /// Claude Code's `.claude/settings.local.json`.
    pub claude: bool,
}

impl Default for WireOptions {
    fn default() -> Self {
        WireOptions {
            mise: true,
            claude: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireReport {
    /// The context's environment, as the shell hook would set it there.
    pub env: Environment,
    pub mise_changed: bool,
    pub claude_changed: bool,
}

/// Bring a context's wiring files in line with its declarations: call it
/// after `init`, `use`, `unuse` and when a context arrives through sync.
///
/// `chain` is the context chain of the context's folder, nearest first
/// (`layout.chain(context_root)`); the first entry is the
/// context to wire. Both files carry the environment resolved through the
/// whole chain, so a tool declared by a parent context is included. With
/// nothing to set, roam's entries are removed. The root context has no
/// wiring files.
///
/// The git include file covers all contexts at once: see
/// `git::write_gitconfig`.
pub fn wire_context(
    chain: &[Context],
    registry: &Registry,
    layout: &Layout,
    machine: Option<&str>,
    options: WireOptions,
) -> Result<WireReport> {
    let Some(ctx) = chain.first().filter(|ctx| ctx.kind != ContextKind::Root) else {
        return Ok(WireReport {
            env: Environment::default(),
            mise_changed: false,
            claude_changed: false,
        });
    };
    let env = environment_for_chain(
        &ctx.root,
        chain,
        registry,
        &Overrides::default(),
        layout,
        machine,
    )?;
    let mise_changed = options.mise && mise::write(&ctx.root, &env.vars())?;
    let claude_changed = options.claude
        && claude::merge_env(
            &claude::settings_path(&ctx.root),
            &claude::tracking_path(&ctx.root),
            &claude::settings_env(&env),
        )?;
    Ok(WireReport {
        env,
        mise_changed,
        claude_changed,
    })
}

/// Remove roam's wiring files from a context (for a future `roam deinit`).
pub fn unwire_context(context_root: &Path) -> Result<()> {
    mise::remove(context_root)?;
    claude::remove_env(
        &claude::settings_path(context_root),
        &claude::tracking_path(context_root),
    )?;
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::inherit::LinkStatus;

    struct Fixture {
        _tmp: tempfile::TempDir,
        layout: Layout,
        ctx: PathBuf,
        registry: Registry,
    }

    fn fixture() -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let ctx = home.join("src/acme");
        config::save(&paths::context_config(&ctx), &ContextConfig::default()).unwrap();
        std::fs::create_dir_all(home.join(".config/gh")).unwrap();
        std::fs::write(home.join(".config/gh/config.yml"), "editor: vim\n").unwrap();
        Fixture {
            layout: Layout::under(&home),
            ctx,
            registry: Registry::built_in(),
            _tmp: tmp,
        }
    }

    fn tools(ctx: &Path) -> BTreeMap<String, ToolDecl> {
        config::load::<ContextConfig>(&paths::context_config(ctx))
            .unwrap()
            .unwrap()
            .tools
    }

    #[test]
    fn use_then_unuse_keeps_the_profile_folder() {
        let f = fixture();
        let options = UseOptions {
            inherit: vec!["config.yml".into()],
            ..UseOptions::default()
        };
        let report = use_tool(&f.ctx, "gh", &options, &f.registry, &f.layout).unwrap();
        let home = f.ctx.join(".roam/gh");
        assert_eq!(report.home.as_deref(), Some(home.as_path()));
        assert!(report.created && report.adapter_known);
        assert_eq!(report.links[0].status, LinkStatus::Linked);
        assert_eq!(
            std::fs::read_to_string(home.join("config.yml")).unwrap(),
            "editor: vim\n"
        );
        assert_eq!(tools(&f.ctx)["gh"].inherit, ["config.yml"]);

        // A login the tool saved in the profile.
        std::fs::write(home.join("hosts.yml"), "token").unwrap();

        // Again without --inherit: the link goes, the folder is reused.
        let report =
            use_tool(&f.ctx, "gh", &UseOptions::default(), &f.registry, &f.layout).unwrap();
        assert!(!report.created);
        assert_eq!(report.previous_home, None);
        assert_eq!(report.links[0].status, LinkStatus::Removed);
        assert!(home.join("config.yml").symlink_metadata().is_err());

        let report = unuse_tool(&f.ctx, "gh", &f.registry, &f.layout).unwrap();
        assert!(report.was_declared);
        assert_eq!(report.kept_home.as_deref(), Some(home.as_path()));
        assert_eq!(
            std::fs::read_to_string(home.join("hosts.yml")).unwrap(),
            "token"
        );
        assert!(tools(&f.ctx).is_empty());
        assert!(
            !unuse_tool(&f.ctx, "gh", &f.registry, &f.layout)
                .unwrap()
                .was_declared
        );
        // The default profile was never modified.
        assert_eq!(
            std::fs::read_to_string(f.layout.home.join(".config/gh/config.yml")).unwrap(),
            "editor: vim\n"
        );
    }

    #[test]
    fn changing_home_or_profile_never_moves_the_old_folder() {
        let f = fixture();
        let mut cfg = ContextConfig::default();
        cfg.tools.insert(
            "gh".into(),
            ToolDecl {
                sync: Some(false),
                sync_secrets: true,
                ..ToolDecl::default()
            },
        );
        config::save(&paths::context_config(&f.ctx), &cfg).unwrap();
        let old = f.ctx.join(".roam/gh");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("hosts.yml"), "token").unwrap();

        let adopt = UseOptions {
            home: Some(".config/gh".into()),
            ..UseOptions::default()
        };
        let report = use_tool(&f.ctx, "gh", &adopt, &f.registry, &f.layout).unwrap();
        assert_eq!(report.home, Some(f.ctx.join(".config/gh")));
        assert_eq!(report.previous_home.as_deref(), Some(old.as_path()));
        assert!(old.join("hosts.yml").exists());
        // sync and sync_secrets survive.
        let decl = &tools(&f.ctx)["gh"];
        assert_eq!((decl.sync, decl.sync_secrets), (Some(false), true));

        let named = UseOptions {
            profile: Some("oss".into()),
            ..UseOptions::default()
        };
        let report = use_tool(&f.ctx, "gh", &named, &f.registry, &f.layout).unwrap();
        assert_eq!(report.home, Some(f.layout.named_profile("gh", "oss")));
        assert!(report.created && f.layout.named_profile("gh", "oss").is_dir());
        assert!(f.ctx.join(".config/gh").is_dir());
    }

    #[test]
    fn rejects_what_it_cannot_do() {
        let f = fixture();
        let opts = |home: Option<&str>, profile: Option<&str>, inherit: &[&str]| UseOptions {
            home: home.map(str::to_string),
            profile: profile.map(str::to_string),
            inherit: inherit.iter().map(|s| s.to_string()).collect(),
        };
        let err = |tool: &str, ctx: &Path, o: UseOptions| {
            use_tool(ctx, tool, &o, &f.registry, &f.layout).is_err()
        };
        assert!(
            err("gh", &f.layout.home.join("src/nope"), opts(None, None, &[])),
            "not a context"
        );
        assert!(err("gh", &f.ctx, opts(Some("a"), Some("b"), &[])));
        assert!(err("gh", &f.ctx, opts(Some("../x"), None, &[])));
        assert!(err("bad/name", &f.ctx, opts(None, None, &[])));
        assert!(
            err("git", &f.ctx, opts(None, None, &["config"])),
            "no default_home"
        );
        assert!(tools(&f.ctx).is_empty(), "nothing was saved");
        assert!(!f.ctx.join(".roam/gh").exists());

        // An unknown tool is allowed, and reported.
        let report = use_tool(
            &f.ctx,
            "mystery",
            &opts(None, None, &[]),
            &f.registry,
            &f.layout,
        )
        .unwrap();
        assert!(!report.adapter_known);
    }

    #[test]
    fn root_context_edits_defaults_in_the_control_config() {
        let f = fixture();
        let home = f.layout.home.clone();
        let mut control = ControlConfig::default();
        control.machines.insert(
            "laptop".into(),
            roam_core::MachineEntry {
                syncthing: "ABC".into(),
            },
        );
        let control_path = f.layout.control_config();
        config::save(&control_path, &control).unwrap();

        let report = use_tool(&home, "gh", &UseOptions::default(), &f.registry, &f.layout).unwrap();
        assert_eq!(report.config, control_path);
        assert_eq!((report.home.clone(), report.created), (None, false));
        let saved: ControlConfig = config::load(&control_path).unwrap().unwrap();
        assert!(saved.defaults.contains_key("gh"));
        assert_eq!(
            saved.machines.len(),
            1,
            "the rest of the control config is kept"
        );
        assert!(!home.join(".roam/gh").exists());

        assert!(
            unuse_tool(&home, "gh", &f.registry, &f.layout)
                .unwrap()
                .was_declared
        );
        let saved: ControlConfig = config::load(&control_path).unwrap().unwrap();
        assert!(saved.defaults.is_empty());
    }

    #[test]
    fn wire_context_writes_and_cleans_both_files() {
        let f = fixture();
        use_tool(
            &f.ctx,
            "glab",
            &UseOptions::default(),
            &f.registry,
            &f.layout,
        )
        .unwrap();
        use_tool(
            &f.ctx,
            "claude",
            &UseOptions::default(),
            &f.registry,
            &f.layout,
        )
        .unwrap();
        let chain = |ctx: &Path| vec![Context::load(ctx).unwrap().unwrap()];

        let report = wire_context(
            &chain(&f.ctx),
            &f.registry,
            &f.layout,
            None,
            WireOptions::default(),
        )
        .unwrap();
        assert!(report.mise_changed && report.claude_changed);
        let glab_home = f.ctx.join(".roam/glab").display().to_string();
        let mise_text = std::fs::read_to_string(mise::config_path(&f.ctx)).unwrap();
        assert!(mise_text.contains(&format!("GLAB_CONFIG_DIR = \"{glab_home}\"")));
        assert!(mise_text.contains("CLAUDE_CONFIG_DIR"));
        let settings: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(claude::settings_path(&f.ctx)).unwrap())
                .unwrap();
        assert_eq!(settings["env"]["GLAB_CONFIG_DIR"], glab_home.as_str());
        assert_eq!(settings["env"]["GIT_OPTIONAL_LOCKS"], "0");
        assert_eq!(settings["env"].get("CLAUDE_CONFIG_DIR"), None);

        let again = wire_context(
            &chain(&f.ctx),
            &f.registry,
            &f.layout,
            None,
            WireOptions::default(),
        )
        .unwrap();
        assert!(!again.mise_changed && !again.claude_changed);

        // Unuse everything: both files go away.
        unuse_tool(&f.ctx, "glab", &f.registry, &f.layout).unwrap();
        unuse_tool(&f.ctx, "claude", &f.registry, &f.layout).unwrap();
        let report = wire_context(
            &chain(&f.ctx),
            &f.registry,
            &f.layout,
            None,
            WireOptions::default(),
        )
        .unwrap();
        assert!(report.env.entries.is_empty());
        assert!(!mise::config_path(&f.ctx).exists());
        assert!(!claude::settings_path(&f.ctx).exists());
        assert!(!claude::tracking_path(&f.ctx).exists());
        unwire_context(&f.ctx).unwrap();
    }
}
