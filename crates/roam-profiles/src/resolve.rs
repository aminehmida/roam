//! Profile resolution (DESIGN.md §5): which profile a tool gets in a
//! directory, and why.
//!
//! First match wins:
//! 1. an explicit override (`roam run --as tool=profile`, `ROAM_AS`);
//! 2. the nearest context at or above the directory that declares the tool,
//!    then its parents;
//! 3. the default: the tool's normal configuration, with nothing set.

use crate::adapter::Registry;
use crate::util::{clean_rel_path, other, validate_name};
use roam_core::{Context, ContextKind, Result, ToolDecl, paths};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// The environment variable that carries overrides: `ROAM_AS="claude=default"`.
pub const OVERRIDE_VAR: &str = "ROAM_AS";
/// The override value that means "the tool's normal config".
pub const DEFAULT_PROFILE: &str = "default";

pub use roam_core::Layout;

/// What an override asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Override {
    /// `tool=default`: the tool's normal config, whatever the contexts say.
    Default,
    /// `tool=<name>`: the named profile `~/.roam/profiles/<tool>/<name>`.
    Named(String),
}

/// Explicit per-tool overrides, from `--as` and `ROAM_AS`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Overrides(pub BTreeMap<String, Override>);

impl Overrides {
    /// Parse `tool=profile` pairs separated by commas or spaces.
    pub fn parse(text: &str) -> Result<Overrides> {
        let mut out = Overrides::default();
        for pair in text.split([',', ' ', '\t', '\n']).filter(|p| !p.is_empty()) {
            let (tool, profile) = pair
                .split_once('=')
                .ok_or_else(|| other(format!("override {pair:?}: expected tool=profile")))?;
            validate_name("tool", tool)?;
            validate_name("profile", profile)?;
            let value = if profile == DEFAULT_PROFILE {
                Override::Default
            } else {
                Override::Named(profile.to_string())
            };
            out.0.insert(tool.to_string(), value);
        }
        Ok(out)
    }

    /// From `ROAM_AS`. Unset or empty means no overrides.
    pub fn from_env() -> Result<Overrides> {
        match std::env::var(OVERRIDE_VAR) {
            Ok(text) => Overrides::parse(&text),
            Err(_) => Ok(Overrides::default()),
        }
    }

    /// Add `other` on top: its entries win (`--as` over `ROAM_AS`).
    pub fn merged(mut self, other: Overrides) -> Overrides {
        self.0.extend(other.0);
        self
    }

    /// The `ROAM_AS` value that carries these overrides to a child process.
    pub fn to_env_value(&self) -> String {
        let pairs: Vec<String> = self
            .0
            .iter()
            .map(|(tool, value)| match value {
                Override::Default => format!("{tool}={DEFAULT_PROFILE}"),
                Override::Named(name) => format!("{tool}={name}"),
            })
            .collect();
        pairs.join(",")
    }
}

/// Which rule picked the profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// `--as` or `ROAM_AS`.
    Override,
    /// A context declares the tool. See [`Resolved::context`].
    Context,
    /// Nothing applies: the tool's normal config.
    Default,
}

/// One level of the context chain, for `roam which`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Level {
    /// The context's display name (`acme`, or `~` for the root context).
    pub name: String,
    pub root: PathBuf,
    pub kind: ContextKind,
    /// Whether this level sets a profile for the tool. The root context is a
    /// hit only when its declaration names a `home` or a `profile`.
    pub hit: bool,
    /// Whether this is the level the profile came from.
    pub selected: bool,
}

/// The profile of one tool in one directory.
#[derive(Debug, Clone, PartialEq)]
pub struct Resolved {
    pub tool: String,
    /// The profile folder. `None` means the tool's normal config: roam sets
    /// nothing.
    pub home: Option<PathBuf>,
    pub source: Source,
    /// The context the profile came from, when `source` is `Context`.
    pub context: Option<PathBuf>,
    /// The named profile in use, from an override or a `profile` option.
    pub profile: Option<String>,
    /// The declaration that applies: the selected context's, or the root
    /// context's `[defaults]` entry when the default applies.
    pub decl: Option<ToolDecl>,
    /// Every context at or above the directory, nearest first.
    pub chain: Vec<Level>,
}

impl Resolved {
    /// `api ✗ → acme ✓ → default`, as `roam which` prints it.
    pub fn chain_display(&self) -> String {
        let mut parts = Vec::new();
        if self.source == Source::Override {
            parts.push("override ✓".to_string());
        }
        for level in &self.chain {
            if level.kind == ContextKind::Root && !level.hit {
                continue;
            }
            parts.push(format!(
                "{} {}",
                level.name,
                if level.hit { "✓" } else { "✗" }
            ));
        }
        parts.push("default".to_string());
        parts.join(" → ")
    }
}

/// The profile folder a declaration points at. `None` for a root-context
/// declaration without `home` or `profile`: the default stays the default.
pub fn decl_home(
    context_root: &Path,
    kind: ContextKind,
    tool: &str,
    decl: &ToolDecl,
    layout: &Layout,
) -> Result<Option<PathBuf>> {
    match (&decl.profile, &decl.home) {
        (Some(_), Some(_)) => Err(other(format!(
            "{}: tool {tool}: set either `home` or `profile`, not both",
            context_root.display()
        ))),
        (Some(name), None) => {
            validate_name("profile", name)?;
            if name == DEFAULT_PROFILE {
                return Err(other(format!(
                    "{}: tool {tool}: `default` is not a profile name; remove the tool instead",
                    context_root.display()
                )));
            }
            Ok(Some(layout.named_profile(tool, name)))
        }
        (None, Some(home)) => Ok(Some(context_root.join(clean_rel_path("home", home)?))),
        (None, None) if kind == ContextKind::Root => Ok(None),
        (None, None) => Ok(Some(context_root.join(paths::ROAM_DIR).join(tool))),
    }
}

/// Resolve one tool against a context chain (nearest first, as
/// `Layout::chain` returns it).
pub fn resolve(
    tool: &str,
    chain: &[Context],
    overrides: &Overrides,
    layout: &Layout,
) -> Result<Resolved> {
    validate_name("tool", tool)?;
    let mut levels = Vec::with_capacity(chain.len());
    let mut selected: Option<(usize, PathBuf)> = None;
    for (index, ctx) in chain.iter().enumerate() {
        let home = match ctx.config.tools.get(tool) {
            Some(decl) => decl_home(&ctx.root, ctx.kind, tool, decl, layout)?,
            None => None,
        };
        if selected.is_none()
            && let Some(home) = &home
        {
            selected = Some((index, home.clone()));
        }
        levels.push(Level {
            name: ctx.name(),
            root: ctx.root.clone(),
            kind: ctx.kind,
            hit: home.is_some(),
            selected: false,
        });
    }
    let root_decl = || {
        chain
            .iter()
            .find(|ctx| ctx.kind == ContextKind::Root)
            .and_then(|ctx| ctx.config.tools.get(tool).cloned())
    };

    if let Some(value) = overrides.0.get(tool) {
        let (home, profile) = match value {
            Override::Default => (None, None),
            Override::Named(name) => (Some(layout.named_profile(tool, name)), Some(name.clone())),
        };
        return Ok(Resolved {
            tool: tool.to_string(),
            home,
            source: Source::Override,
            context: None,
            profile,
            decl: None,
            chain: levels,
        });
    }

    Ok(match selected {
        Some((index, home)) => {
            levels[index].selected = true;
            let decl = chain[index].config.tools.get(tool).cloned();
            Resolved {
                tool: tool.to_string(),
                home: Some(home),
                source: Source::Context,
                context: Some(chain[index].root.clone()),
                profile: decl.as_ref().and_then(|d| d.profile.clone()),
                decl,
                chain: levels,
            }
        }
        None => Resolved {
            tool: tool.to_string(),
            home: None,
            source: Source::Default,
            context: None,
            profile: None,
            decl: root_decl(),
            chain: levels,
        },
    })
}

/// Resolve every tool that matters in a chain: each tool with an adapter,
/// each tool a context declares and each overridden tool. Sorted by name.
pub fn resolve_all(
    chain: &[Context],
    registry: &Registry,
    overrides: &Overrides,
    layout: &Layout,
) -> Result<Vec<Resolved>> {
    let mut tools: BTreeSet<&str> = registry.tools().collect();
    for ctx in chain {
        tools.extend(ctx.config.tools.keys().map(String::as_str));
    }
    tools.extend(overrides.0.keys().map(String::as_str));
    tools
        .into_iter()
        .map(|tool| resolve(tool, chain, overrides, layout))
        .collect()
}

/// Resolve one tool for a directory, reading the context chain from disk.
/// `dir` must be absolute.
pub fn resolve_dir(
    tool: &str,
    dir: &Path,
    overrides: &Overrides,
    layout: &Layout,
) -> Result<Resolved> {
    resolve(tool, &layout.chain(dir)?, overrides, layout)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use roam_core::ContextConfig;

    pub(crate) fn decl(home: Option<&str>, profile: Option<&str>) -> ToolDecl {
        ToolDecl {
            home: home.map(str::to_string),
            profile: profile.map(str::to_string),
            ..ToolDecl::default()
        }
    }

    pub(crate) fn ctx(root: &str, kind: ContextKind, tools: &[(&str, ToolDecl)]) -> Context {
        Context {
            root: PathBuf::from(root),
            kind,
            config: ContextConfig {
                tools: tools
                    .iter()
                    .map(|(t, d)| (t.to_string(), d.clone()))
                    .collect(),
                ..ContextConfig::default()
            },
        }
    }

    /// `/h/src/acme/api` (repo) in `/h/src/acme` (workspace) in `/h` (root).
    pub(crate) fn sample_chain() -> Vec<Context> {
        vec![
            ctx(
                "/h/src/acme/api",
                ContextKind::Repo,
                &[("gh", decl(None, Some("oss")))],
            ),
            ctx(
                "/h/src/acme",
                ContextKind::Workspace,
                &[
                    ("glab", decl(Some(".config/glab"), None)),
                    ("claude", decl(None, None)),
                    ("gh", decl(None, None)),
                ],
            ),
            ctx(
                "/h",
                ContextKind::Root,
                &[
                    ("gh", decl(None, None)),
                    ("codex", decl(None, Some("shared"))),
                ],
            ),
        ]
    }

    fn layout() -> Layout {
        Layout::under(Path::new("/h"))
    }

    #[test]
    fn nearest_context_then_parents_then_default() {
        let chain = sample_chain();
        let none = Overrides::default();

        let glab = resolve("glab", &chain, &none, &layout()).unwrap();
        assert_eq!(glab.home, Some(PathBuf::from("/h/src/acme/.config/glab")));
        assert_eq!(glab.source, Source::Context);
        assert_eq!(glab.context, Some(PathBuf::from("/h/src/acme")));
        assert_eq!(glab.chain_display(), "api ✗ → acme ✓ → default");
        assert!(glab.chain[1].selected && !glab.chain[0].selected);

        let claude = resolve("claude", &chain, &none, &layout()).unwrap();
        assert_eq!(claude.home, Some(PathBuf::from("/h/src/acme/.roam/claude")));

        // The nearest declaration wins, and `profile` points into ~/.roam.
        let gh = resolve("gh", &chain, &none, &layout()).unwrap();
        assert_eq!(gh.home, Some(PathBuf::from("/h/.roam/profiles/gh/oss")));
        assert_eq!(gh.profile.as_deref(), Some("oss"));
        assert_eq!(gh.context, Some(PathBuf::from("/h/src/acme/api")));
        assert_eq!(gh.chain_display(), "api ✓ → acme ✓ → default");

        // Nothing declares aws: the default, with nothing set.
        let aws = resolve("aws", &chain, &none, &layout()).unwrap();
        assert_eq!((aws.home.clone(), aws.source), (None, Source::Default));
        assert_eq!(aws.chain_display(), "api ✗ → acme ✗ → default");
    }

    #[test]
    fn root_context_sets_nothing_unless_it_names_a_profile() {
        let chain = sample_chain();
        let none = Overrides::default();
        // `gh = {}` in [defaults]: still the default.
        let root_only = &chain[2..];
        let gh = resolve("gh", root_only, &none, &layout()).unwrap();
        assert_eq!((gh.home.clone(), gh.source), (None, Source::Default));
        assert!(gh.decl.is_some());
        assert_eq!(gh.chain_display(), "default");
        // `codex = { profile = "shared" }` in [defaults]: a real profile.
        let codex = resolve("codex", &chain, &none, &layout()).unwrap();
        assert_eq!(
            codex.home,
            Some(PathBuf::from("/h/.roam/profiles/codex/shared"))
        );
        assert_eq!(codex.source, Source::Context);
        assert_eq!(codex.chain_display(), "api ✗ → acme ✗ → ~ ✓ → default");
        // `home` in [defaults] is relative to $HOME.
        let root = [ctx(
            "/h",
            ContextKind::Root,
            &[("gh", decl(Some(".config/gh-alt"), None))],
        )];
        let gh = resolve("gh", &root, &none, &layout()).unwrap();
        assert_eq!(gh.home, Some(PathBuf::from("/h/.config/gh-alt")));
    }

    #[test]
    fn overrides_win() {
        let chain = sample_chain();
        let overrides = Overrides::parse("glab=personal, claude=default").unwrap();
        let glab = resolve("glab", &chain, &overrides, &layout()).unwrap();
        assert_eq!(
            glab.home,
            Some(PathBuf::from("/h/.roam/profiles/glab/personal"))
        );
        assert_eq!(glab.source, Source::Override);
        assert_eq!(
            glab.chain_display(),
            "override ✓ → api ✗ → acme ✓ → default"
        );
        let claude = resolve("claude", &chain, &overrides, &layout()).unwrap();
        assert_eq!((claude.home, claude.source), (None, Source::Override));
        assert_eq!(overrides.to_env_value(), "claude=default,glab=personal");

        assert!(Overrides::parse("glab").is_err());
        assert!(Overrides::parse("glab=../x").is_err());
        assert_eq!(Overrides::parse("").unwrap(), Overrides::default());
        let merged = overrides.merged(Overrides::parse("glab=default").unwrap());
        assert_eq!(merged.0["glab"], Override::Default);
    }

    #[test]
    fn rejects_bad_declarations() {
        let none = Overrides::default();
        for bad in [
            decl(Some("/abs"), None),
            decl(Some("../up"), None),
            decl(Some("x"), Some("y")),
            decl(None, Some("a/b")),
            decl(None, Some("default")),
        ] {
            let chain = [ctx("/h/c", ContextKind::Workspace, &[("gh", bad)])];
            assert!(resolve("gh", &chain, &none, &layout()).is_err());
        }
    }

    #[test]
    fn resolve_all_covers_adapters_declared_and_overridden_tools() {
        let mut chain = sample_chain();
        chain[1]
            .config
            .tools
            .insert("kubectl".into(), decl(None, None));
        let overrides = Overrides::parse("npm=work").unwrap();
        let all = resolve_all(&chain, &Registry::built_in(), &overrides, &layout()).unwrap();
        let tools: Vec<&str> = all.iter().map(|r| r.tool.as_str()).collect();
        assert_eq!(
            tools,
            [
                "aws", "claude", "codex", "gh", "git", "glab", "kubectl", "npm"
            ]
        );
    }
}
