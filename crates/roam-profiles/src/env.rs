//! The environment a directory's profiles need (DESIGN.md §9): what
//! `roam env`, `roam run`, `roam exec` and the shell hook set.

use crate::adapter::{Registry, Vars, expand};
use crate::git;
use crate::resolve::{Layout, Overrides, Resolved, Source, resolve_all};
use roam_core::{Context, ContextKind, Result};
use std::collections::BTreeMap;
use std::path::Path;

/// Set for every process roam starts, so read-only git commands such as
/// `git status` stop rewriting `.git/index` in synced repos (§10).
pub const GIT_OPTIONAL_LOCKS: (&str, &str) = ("GIT_OPTIONAL_LOCKS", "0");

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvEntry {
    pub name: String,
    pub value: String,
    /// The tool the variable belongs to; `roam` for roam's own.
    pub tool: String,
}

/// The variables to set, in a stable order, and what could not be rendered.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Environment {
    pub entries: Vec<EnvEntry>,
    /// Problems worth showing in `roam env` and `roam doctor`: a declared
    /// tool without an adapter, a variable without a value.
    pub warnings: Vec<String>,
}

impl Environment {
    /// Name → value.
    pub fn vars(&self) -> BTreeMap<String, String> {
        self.entries
            .iter()
            .map(|entry| (entry.name.clone(), entry.value.clone()))
            .collect()
    }

    /// For processes roam starts (`run`, `exec`, agent hooks): adds
    /// `GIT_OPTIONAL_LOCKS=0`. The shell hook doesn't use this.
    pub fn for_child(mut self) -> Environment {
        self.set(GIT_OPTIONAL_LOCKS.0, GIT_OPTIONAL_LOCKS.1, "roam");
        self
    }

    /// Without the variables of one tool. An agent's project settings don't
    /// carry the agent's own profile variable.
    pub fn without_tool(mut self, tool: &str) -> Environment {
        self.entries.retain(|entry| entry.tool != tool);
        self
    }

    fn set(&mut self, name: &str, value: &str, tool: &str) {
        if let Some(existing) = self.entries.iter_mut().find(|entry| entry.name == name) {
            if existing.tool != tool {
                self.warnings.push(format!(
                    "{name} is set by both {} and {tool}; using {tool}",
                    existing.tool
                ));
            }
            existing.value = value.to_string();
            existing.tool = tool.to_string();
        } else {
            self.entries.push(EnvEntry {
                name: name.to_string(),
                value: value.to_string(),
                tool: tool.to_string(),
            });
        }
    }
}

/// Render the environment for resolved profiles.
///
/// `ctx_fallback` is the value of `{ctx}` for profiles that don't come from
/// a context (overrides): the nearest context, or the directory itself.
pub fn environment(
    resolved: &[Resolved],
    registry: &Registry,
    machine: Option<&str>,
    ctx_fallback: &Path,
) -> Environment {
    let mut env = Environment::default();
    for item in resolved {
        let adapter = registry.get(&item.tool);
        if adapter.is_none() && (item.home.is_some() || item.source == Source::Override) {
            env.warnings.push(format!(
                "{}: no adapter, so its profile can't be applied (roam adapter new {})",
                item.tool, item.tool
            ));
        }
        if item.tool == git::TOOL && item.source == Source::Override {
            // includeIf can't be steered per process; the environment can.
            match &item.home {
                Some(home) => {
                    for (name, value) in git::override_env(&git::identity_file(home)) {
                        env.set(&name, &value, git::TOOL);
                    }
                }
                None => env.warnings.push(
                    "git=default: an override can't undo a context's git identity".to_string(),
                ),
            }
        }
        let (Some(adapter), Some(home)) = (adapter, &item.home) else {
            continue;
        };
        let vars = Vars {
            home,
            ctx: item.context.as_deref().unwrap_or(ctx_fallback),
            machine,
        };
        for (name, template) in &adapter.env {
            match expand(template, &vars) {
                Ok(value) => env.set(name, &value, &item.tool),
                Err(e) => env.warnings.push(format!("{} {name}: {e}", item.tool)),
            }
        }
    }
    env
}

/// Resolve every tool for a chain and render the environment.
pub fn environment_for_chain(
    dir: &Path,
    chain: &[Context],
    registry: &Registry,
    overrides: &Overrides,
    layout: &Layout,
    machine: Option<&str>,
) -> Result<Environment> {
    let resolved = resolve_all(chain, registry, overrides, layout)?;
    let ctx_fallback = chain
        .iter()
        .find(|ctx| ctx.kind != ContextKind::Root)
        .map(|ctx| ctx.root.as_path())
        .unwrap_or(dir);
    let mut env = environment(&resolved, registry, machine, ctx_fallback);
    for problem in &registry.problems {
        env.warnings
            .push(format!("{}: {}", problem.path.display(), problem.message));
    }
    Ok(env)
}

/// The environment for a directory, reading contexts, adapters and the
/// machine name from disk through `layout`. `dir` must be absolute.
pub fn environment_for_dir(
    dir: &Path,
    overrides: &Overrides,
    layout: &Layout,
) -> Result<Environment> {
    let chain = layout.chain(dir)?;
    let registry = Registry::load(layout)?;
    let machine = layout.machine_name()?;
    environment_for_chain(
        dir,
        &chain,
        &registry,
        overrides,
        layout,
        machine.as_deref(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::{Adapter, AdapterSource};
    use crate::resolve::tests::{ctx, decl, sample_chain};

    fn render(chain: &[Context], overrides: &str) -> Environment {
        environment_for_chain(
            Path::new("/h/src/acme/api"),
            chain,
            &Registry::built_in(),
            &Overrides::parse(overrides).unwrap(),
            &Layout::under(Path::new("/h")),
            Some("laptop"),
        )
        .unwrap()
    }

    #[test]
    fn renders_the_declared_profiles_only() {
        let mut chain = sample_chain();
        chain[1].config.tools.insert("aws".into(), decl(None, None));
        chain[1].config.tools.insert("git".into(), decl(None, None));
        let env = render(&chain, "");
        let vars = env.vars();
        let expected: BTreeMap<String, String> = [
            ("AWS_CONFIG_FILE", "/h/src/acme/.roam/aws/config"),
            (
                "AWS_SHARED_CREDENTIALS_FILE",
                "/h/src/acme/.roam/aws/credentials",
            ),
            ("CLAUDE_CONFIG_DIR", "/h/src/acme/.roam/claude"),
            ("CODEX_HOME", "/h/.roam/profiles/codex/shared"),
            ("GH_CONFIG_DIR", "/h/.roam/profiles/gh/oss"),
            ("GLAB_CONFIG_DIR", "/h/src/acme/.config/glab"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        // git is wired through includeIf: no variable.
        assert_eq!(vars, expected);
        assert!(env.warnings.is_empty(), "{:?}", env.warnings);

        let child = env.clone().for_child().vars();
        assert_eq!(child["GIT_OPTIONAL_LOCKS"], "0");
        assert_eq!(child.len(), expected.len() + 1);
        assert!(
            !env.without_tool("claude")
                .vars()
                .contains_key("CLAUDE_CONFIG_DIR")
        );
    }

    #[test]
    fn overrides_and_defaults() {
        let chain = sample_chain();
        let env = render(&chain, "claude=default,glab=personal,git=me,npm=x");
        let vars = env.vars();
        assert!(!vars.contains_key("CLAUDE_CONFIG_DIR"));
        assert_eq!(vars["GLAB_CONFIG_DIR"], "/h/.roam/profiles/glab/personal");
        assert_eq!(vars["GIT_CONFIG_COUNT"], "1");
        assert_eq!(vars["GIT_CONFIG_KEY_0"], "include.path");
        assert_eq!(
            vars["GIT_CONFIG_VALUE_0"],
            "/h/.roam/profiles/git/me/config"
        );
        assert!(
            env.warnings
                .iter()
                .any(|w| w.starts_with("npm: no adapter"))
        );

        let env = render(&chain, "git=default");
        assert!(env.warnings.iter().any(|w| w.contains("git=default")));
        // Outside every context: nothing at all.
        assert!(render(&[], "").entries.is_empty());
    }

    #[test]
    fn ctx_and_machine_variables() {
        let mut registry = Registry::built_in();
        registry.insert(
            Adapter {
                name: "foo".into(),
                env: [
                    ("FOO_HOME".to_string(), "{home}".to_string()),
                    (
                        "FOO_LOG".to_string(),
                        "{ctx}/logs/{machine}.log".to_string(),
                    ),
                ]
                .into(),
                ..Adapter::default()
            },
            AdapterSource::BuiltIn,
        );
        let chain = [ctx(
            "/h/c",
            roam_core::ContextKind::Workspace,
            &[("foo", decl(None, None))],
        )];
        let layout = Layout::under(Path::new("/h"));
        let none = Overrides::default();
        let env = environment_for_chain(
            Path::new("/h/c/d"),
            &chain,
            &registry,
            &none,
            &layout,
            Some("lt"),
        )
        .unwrap();
        assert_eq!(env.vars()["FOO_LOG"], "/h/c/logs/lt.log");
        // Without a machine name the variable is skipped, with a warning.
        let env =
            environment_for_chain(Path::new("/h/c/d"), &chain, &registry, &none, &layout, None)
                .unwrap();
        assert_eq!(env.vars().len(), 1);
        assert_eq!(env.warnings.len(), 1);
        // An override has no source context: {ctx} is the nearest context.
        let overrides = Overrides::parse("foo=p").unwrap();
        let env = environment_for_chain(
            Path::new("/h/c/d"),
            &chain,
            &registry,
            &overrides,
            &layout,
            Some("lt"),
        )
        .unwrap();
        assert_eq!(env.vars()["FOO_LOG"], "/h/c/logs/lt.log");
        assert_eq!(env.vars()["FOO_HOME"], "/h/.roam/profiles/foo/p");
    }
}
