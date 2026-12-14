//! Adapters: TOML descriptions of tools (DESIGN.md §16.1, §17).
//!
//! An adapter says how a profile reaches a tool (environment variables) and
//! sorts the tool's files into classes (portable, state, secret, cache).
//! roam looks in `~/.roam/adapters/*.toml` first, then in the built-in
//! registry embedded in the binary.

use crate::util::{clean_rel_path, other, validate_name};
use roam_core::{Error, Layout, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// The built-in registry: `(file name, content)`.
const BUILT_IN: &[(&str, &str)] = &[
    ("argocd.toml", include_str!("../adapters/argocd.toml")),
    ("aws.toml", include_str!("../adapters/aws.toml")),
    ("claude.toml", include_str!("../adapters/claude.toml")),
    ("codex.toml", include_str!("../adapters/codex.toml")),
    ("gh.toml", include_str!("../adapters/gh.toml")),
    ("git.toml", include_str!("../adapters/git.toml")),
    ("glab.toml", include_str!("../adapters/glab.toml")),
    ("helm.toml", include_str!("../adapters/helm.toml")),
    ("kubectl.toml", include_str!("../adapters/kubectl.toml")),
];

/// Variables an adapter may use in `env`, `login` and `check`.
pub const VARIABLES: &[&str] = &["home", "ctx", "machine"];
/// Values roam understands for `sessions.id`.
pub const SESSION_ID_KINDS: &[&str] = &["uuid-in-filename", "filename"];

/// One `[tool.<name>]` table.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Adapter {
    /// The tool name: the key of the `[tool.<name>]` table.
    #[serde(skip)]
    pub name: String,
    /// The executable. Defaults to the tool name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary: Option<String>,
    /// Environment that points the tool at a profile.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Where the tool keeps its config when nothing is set (`~/.codex`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_home: Option<String>,
    /// Portable files: synced.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sync: Vec<String>,
    /// State files: synced, and safe when both sides changed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub state: Vec<String>,
    /// Secret files: never synced unless the context opts in.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret: Vec<String>,
    /// Cache files: never synced.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cache: Vec<String>,
    /// The tool's own login command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login: Option<String>,
    /// A command that succeeds when the profile is logged in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<String>,
    /// Present for agent CLIs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sessions: Option<Sessions>,
    /// Script plugin (§16.2). Parsed and kept; unused until v0.2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<String>,
}

/// `[tool.<name>.sessions]`: where an agent CLI keeps its transcripts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sessions {
    /// Glob of transcript files, relative to the profile.
    pub path: String,
    /// How to get the session id from a transcript (`uuid-in-filename`).
    pub id: String,
    /// Command that resumes a session; `{id}` is the session id.
    pub resume: String,
    #[serde(default)]
    pub merge: Merge,
}

/// How two versions of a transcript are reconciled (§12).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Merge {
    /// The newest wins; the other is set aside.
    #[default]
    Latest,
    /// Union of both versions of a tree-shaped JSONL transcript.
    JsonlTree,
}

impl Adapter {
    /// The executable name.
    pub fn binary(&self) -> &str {
        self.binary.as_deref().unwrap_or(&self.name)
    }

    /// The tool's normal config home, with `~` expanded.
    pub fn default_home(&self, home_dir: &Path) -> Option<PathBuf> {
        self.default_home
            .as_deref()
            .map(|path| crate::util::expand_tilde(path, home_dir))
    }

    /// One line for `roam adapter check`: `env KUBECONFIG · secret: config`.
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if !self.env.is_empty() {
            let names: Vec<&str> = self.env.keys().map(String::as_str).collect();
            parts.push(format!("env {}", names.join(", ")));
        }
        for (label, files) in [
            ("sync", &self.sync),
            ("state", &self.state),
            ("secret", &self.secret),
            ("cache", &self.cache),
        ] {
            if !files.is_empty() {
                parts.push(format!("{label}: {}", files.join(", ")));
            }
        }
        if self.sessions.is_some() {
            parts.push("sessions".to_string());
        }
        if parts.is_empty() {
            parts.push("nothing declared".to_string());
        }
        parts.join(" · ")
    }
}

#[derive(Deserialize)]
struct AdapterFile {
    #[serde(default)]
    tool: BTreeMap<String, Adapter>,
}

/// Parse the text of an adapter file: one or more `[tool.<name>]` tables.
pub fn parse(text: &str) -> std::result::Result<Vec<Adapter>, String> {
    let file: AdapterFile = toml::from_str(text).map_err(|e| e.to_string())?;
    Ok(file
        .tool
        .into_iter()
        .map(|(name, mut adapter)| {
            adapter.name = name;
            adapter
        })
        .collect())
}

/// Where an adapter came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdapterSource {
    /// A file in `~/.roam/adapters/`.
    User(PathBuf),
    BuiltIn,
}

/// An adapter file that could not be loaded. It never blocks the others.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadProblem {
    pub path: PathBuf,
    pub message: String,
}

/// Every known adapter: the user's files, then the built-ins.
#[derive(Debug, Clone, Default)]
pub struct Registry {
    adapters: BTreeMap<String, (Adapter, AdapterSource)>,
    /// User adapter files that failed to parse.
    pub problems: Vec<LoadProblem>,
}

impl Registry {
    /// Only the built-in adapters.
    pub fn built_in() -> Registry {
        let mut registry = Registry::default();
        for (file, text) in BUILT_IN {
            match parse(text) {
                Ok(adapters) => {
                    for adapter in adapters {
                        registry
                            .adapters
                            .insert(adapter.name.clone(), (adapter, AdapterSource::BuiltIn));
                    }
                }
                // Unreachable in a released binary: a test parses every file.
                Err(message) => registry.problems.push(LoadProblem {
                    path: PathBuf::from(format!("<built-in>/{file}")),
                    message,
                }),
            }
        }
        registry
    }

    /// The user's adapters in `dir`, then the built-ins. A user adapter
    /// replaces the built-in one of the same name. Files are read in name
    /// order, and the first file to define a tool wins.
    pub fn load_from(dir: &Path) -> Result<Registry> {
        let mut registry = Registry::built_in();
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(registry),
            Err(e) => return Err(Error::io(dir, e)),
        };
        let mut files: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|e| e.path()))
            .filter(|path| path.extension().is_some_and(|ext| ext == "toml"))
            .collect();
        files.sort();
        let mut seen = BTreeSet::new();
        for path in files {
            let text = match std::fs::read_to_string(&path) {
                Ok(text) => text,
                Err(e) => {
                    registry.problems.push(LoadProblem {
                        path,
                        message: e.to_string(),
                    });
                    continue;
                }
            };
            match parse(&text) {
                Ok(adapters) => {
                    for adapter in adapters {
                        if seen.insert(adapter.name.clone()) {
                            registry.adapters.insert(
                                adapter.name.clone(),
                                (adapter, AdapterSource::User(path.clone())),
                            );
                        } else {
                            registry.problems.push(LoadProblem {
                                path: path.clone(),
                                message: format!(
                                    "tool {:?} is already defined by another adapter file",
                                    adapter.name
                                ),
                            });
                        }
                    }
                }
                Err(message) => registry.problems.push(LoadProblem { path, message }),
            }
        }
        Ok(registry)
    }

    /// `~/.roam/adapters/*.toml`, then the built-ins.
    pub fn load(layout: &Layout) -> Result<Registry> {
        Registry::load_from(&layout.adapters_dir())
    }

    pub fn get(&self, tool: &str) -> Option<&Adapter> {
        self.adapters.get(tool).map(|(adapter, _)| adapter)
    }

    pub fn source(&self, tool: &str) -> Option<&AdapterSource> {
        self.adapters.get(tool).map(|(_, source)| source)
    }

    /// All adapters, by tool name (for `roam adapter ls`).
    pub fn iter(&self) -> impl Iterator<Item = (&Adapter, &AdapterSource)> {
        self.adapters
            .values()
            .map(|(adapter, source)| (adapter, source))
    }

    pub fn tools(&self) -> impl Iterator<Item = &str> {
        self.adapters.keys().map(String::as_str)
    }

    /// Every environment variable name an adapter can set.
    pub fn env_names(&self) -> BTreeSet<String> {
        self.iter()
            .flat_map(|(adapter, _)| adapter.env.keys().cloned())
            .collect()
    }

    /// Add or replace an adapter (tests, and callers that build their own).
    pub fn insert(&mut self, adapter: Adapter, source: AdapterSource) {
        self.adapters
            .insert(adapter.name.clone(), (adapter, source));
    }
}

// ---------------------------------------------------------------- variables

/// Values for the adapter variables.
#[derive(Debug, Clone, Copy)]
pub struct Vars<'a> {
    /// `{home}`: the profile path.
    pub home: &'a Path,
    /// `{ctx}`: the context path.
    pub ctx: &'a Path,
    /// `{machine}`: this machine's name, when known.
    pub machine: Option<&'a str>,
}

/// The `{name}` variables used in a template, in order.
pub fn template_vars(template: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        let after = &rest[start + 1..];
        match after.find('}') {
            Some(end) if is_var_name(&after[..end]) => {
                out.push(&after[..end]);
                rest = &after[end + 1..];
            }
            _ => rest = after,
        }
    }
    out
}

fn is_var_name(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_lowercase() || c == '_')
}

/// Replace every `{name}` with `lookup(name)`. A name `lookup` doesn't know
/// is an error. Braces that don't form a variable are kept as they are.
pub fn expand_with(template: &str, lookup: impl Fn(&str) -> Option<String>) -> Result<String> {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        let after = &rest[start + 1..];
        match after.find('}') {
            Some(end) if is_var_name(&after[..end]) => {
                let name = &after[..end];
                let value = lookup(name).ok_or_else(|| {
                    other(format!("{template:?}: no value for variable {{{name}}}"))
                })?;
                out.push_str(&rest[..start]);
                out.push_str(&value);
                rest = &after[end + 1..];
            }
            _ => {
                out.push_str(&rest[..=start]);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    Ok(out)
}

/// Expand `{home}`, `{ctx}` and `{machine}`.
pub fn expand(template: &str, vars: &Vars) -> Result<String> {
    expand_with(template, |name| match name {
        "home" => Some(vars.home.display().to_string()),
        "ctx" => Some(vars.ctx.display().to_string()),
        "machine" => vars.machine.map(str::to_string),
        _ => None,
    })
}

// --------------------------------------------------------------- validation

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    /// The adapter can't be used as written.
    Error,
    /// It works, but probably not as intended.
    Warning,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    pub severity: Severity,
    /// The tool the issue is about; empty for file-level issues.
    pub tool: String,
    pub message: String,
}

const TOOL_KEYS: &[&str] = &[
    "binary",
    "env",
    "default_home",
    "sync",
    "state",
    "secret",
    "cache",
    "login",
    "check",
    "sessions",
    "plugin",
];
const SESSION_KEYS: &[&str] = &["path", "id", "resume", "merge"];

/// Validate the text of an adapter file for `roam adapter check`: syntax,
/// unknown keys, then [`check`] on every tool in it.
pub fn check_text(text: &str) -> (Vec<Adapter>, Vec<Issue>) {
    let mut issues = Vec::new();
    let adapters = match parse(text) {
        Ok(adapters) => adapters,
        Err(message) => {
            issues.push(Issue {
                severity: Severity::Error,
                tool: String::new(),
                message,
            });
            return (Vec::new(), issues);
        }
    };
    // The typed parse ignores unknown keys so that an adapter written for a
    // newer roam still loads on an older one. Report them here instead.
    if let Ok(toml::Value::Table(root)) = toml::from_str::<toml::Value>(text) {
        for key in root.keys().filter(|key| *key != "tool") {
            issues.push(Issue {
                severity: Severity::Warning,
                tool: String::new(),
                message: format!("unknown top-level key {key:?} (expected [tool.<name>])"),
            });
        }
        if let Some(toml::Value::Table(tools)) = root.get("tool") {
            for (tool, value) in tools {
                let Some(table) = value.as_table() else {
                    continue;
                };
                let mut unknown: Vec<String> = table
                    .keys()
                    .filter(|key| !TOOL_KEYS.contains(&key.as_str()))
                    .cloned()
                    .collect();
                if let Some(sessions) = table.get("sessions").and_then(|s| s.as_table()) {
                    unknown.extend(
                        sessions
                            .keys()
                            .filter(|key| !SESSION_KEYS.contains(&key.as_str()))
                            .map(|key| format!("sessions.{key}")),
                    );
                }
                for key in unknown {
                    issues.push(Issue {
                        severity: Severity::Warning,
                        tool: tool.clone(),
                        message: format!("unknown key {key:?}"),
                    });
                }
            }
        }
    }
    if adapters.is_empty() {
        issues.push(Issue {
            severity: Severity::Error,
            tool: String::new(),
            message: "no [tool.<name>] table".to_string(),
        });
    }
    for adapter in &adapters {
        issues.extend(check(adapter));
    }
    (adapters, issues)
}

/// Validate one adapter.
pub fn check(adapter: &Adapter) -> Vec<Issue> {
    let mut issues = Vec::new();
    let mut push = |severity, message: String| {
        issues.push(Issue {
            severity,
            tool: adapter.name.clone(),
            message,
        })
    };
    use Severity::{Error as E, Warning as W};

    if let Err(e) = validate_name("tool", &adapter.name) {
        push(E, e.to_string());
    }
    if adapter
        .binary
        .as_deref()
        .is_some_and(|b| b.trim().is_empty())
    {
        push(E, "binary is empty".to_string());
    }

    for (name, value) in &adapter.env {
        let valid = name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            && !name.starts_with(|c: char| c.is_ascii_digit())
            && !name.is_empty();
        if !valid {
            push(E, format!("env: {name:?} is not a valid variable name"));
        }
        if name.starts_with("__ROAM") || name == "ROAM_AS" || name == "ROAM_HOME" {
            push(E, format!("env: {name} is reserved for roam"));
        }
        for var in template_vars(value) {
            if !VARIABLES.contains(&var) {
                push(E, format!("env {name}: unknown variable {{{var}}}"));
            }
        }
        if !template_vars(value).contains(&"home") {
            push(W, format!("env {name}: the value doesn't use {{home}}"));
        }
    }
    for (label, command) in [("login", &adapter.login), ("check", &adapter.check)] {
        let Some(command) = command else { continue };
        if command.trim().is_empty() {
            push(E, format!("{label} is empty"));
        }
        for var in template_vars(command) {
            if !VARIABLES.contains(&var) {
                push(E, format!("{label}: unknown variable {{{var}}}"));
            }
        }
    }
    if let Some(home) = &adapter.default_home
        && !(home == "~" || home.starts_with("~/") || home.starts_with('/'))
    {
        push(E, format!("default_home {home:?} must start with ~/ or /"));
    }

    let mut class_of: BTreeMap<String, &str> = BTreeMap::new();
    for (label, files) in [
        ("sync", &adapter.sync),
        ("state", &adapter.state),
        ("secret", &adapter.secret),
        ("cache", &adapter.cache),
    ] {
        for file in files {
            match clean_rel_path(label, file) {
                Ok(clean) => {
                    let key = clean.display().to_string();
                    match class_of.get(&key) {
                        Some(first) if *first != label => {
                            push(E, format!("{file:?} is listed in both {first} and {label}"))
                        }
                        Some(_) => push(W, format!("{label}: {file:?} is listed twice")),
                        None => {
                            class_of.insert(key, label);
                        }
                    }
                }
                Err(e) => push(E, e.to_string()),
            }
            if file.starts_with('!') || file.starts_with('#') || file.starts_with("//") {
                push(
                    E,
                    format!("{label}: {file:?} must not start with '!', '#' or '//'"),
                );
            }
        }
    }

    if let Some(sessions) = &adapter.sessions {
        match clean_rel_path("sessions.path", &sessions.path) {
            Ok(path) => {
                let covered = adapter.sync.iter().chain(&adapter.state).any(|entry| {
                    clean_rel_path("", entry).is_ok_and(|entry| path.starts_with(entry))
                });
                if !covered {
                    push(
                        W,
                        format!(
                            "sessions.path {:?} is not under a sync or state entry, so sessions won't sync",
                            sessions.path
                        ),
                    );
                }
            }
            Err(e) => push(E, e.to_string()),
        }
        if !SESSION_ID_KINDS.contains(&sessions.id.as_str()) {
            push(
                W,
                format!(
                    "sessions.id {:?} is not one of: {}",
                    sessions.id,
                    SESSION_ID_KINDS.join(", ")
                ),
            );
        }
        let vars = template_vars(&sessions.resume);
        if !vars.contains(&"id") {
            push(W, "sessions.resume doesn't use {id}".to_string());
        }
        for var in vars {
            if var != "id" && !VARIABLES.contains(&var) {
                push(E, format!("sessions.resume: unknown variable {{{var}}}"));
            }
        }
    }

    if adapter.plugin.is_some() {
        push(
            W,
            "plugin: script plugins are not supported yet; the key is ignored".to_string(),
        );
    }
    if adapter.env.is_empty() && adapter.plugin.is_none() && adapter.name != crate::git::TOOL {
        push(
            W,
            "no env: a profile has no way to reach this tool".to_string(),
        );
    }
    issues
}

/// The starting point `roam adapter new <tool>` writes to
/// `~/.roam/adapters/<tool>.toml`.
pub fn template(tool: &str) -> Result<String> {
    validate_name("tool", tool)?;
    let upper = tool.to_ascii_uppercase().replace(['-', '.'], "_");
    Ok(format!(
        r#"# roam adapter for {tool}. Check it with: roam adapter check {tool}
#
# Variables: {{home}} is the profile folder, {{ctx}} the context folder,
# {{machine}} this machine's name.

[tool.{tool}]
binary = "{tool}"

# How the tool finds its config. Most tools read an environment variable.
env = {{ {upper}_CONFIG_DIR = "{{home}}" }}

# Where the tool keeps its config when nothing is set.
# default_home = "~/.config/{tool}"

# Files inside the profile, by class. Anything not listed stays on the machine.
sync   = []      # portable: settings, aliases
# state  = []    # synced, and safe when two machines changed them: sessions, history
secret = []      # never synced: tokens, credential files
cache  = []      # never synced: locks, runtime files

# login = "{tool} auth login"
# check = "{tool} auth status"

# For an agent CLI, describe its sessions:
# [tool.{tool}.sessions]
# path   = "sessions/**/*.jsonl"
# id     = "uuid-in-filename"
# resume = "{tool} resume {{id}}"
# merge  = "latest"              # or "jsonl-tree"
"#
    ))
}

/// The path `roam adapter new <tool>` writes: `~/.roam/adapters/<tool>.toml`.
pub fn user_adapter_path(tool: &str, layout: &Layout) -> Result<PathBuf> {
    validate_name("tool", tool)?;
    Ok(layout.adapters_dir().join(format!("{tool}.toml")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_ins_parse_and_pass_check() {
        let registry = Registry::built_in();
        assert!(registry.problems.is_empty(), "{:?}", registry.problems);
        let tools: Vec<&str> = registry.tools().collect();
        assert_eq!(
            tools,
            [
                "argocd", "aws", "claude", "codex", "gh", "git", "glab", "helm", "kubectl"
            ]
        );
        for (_, text) in BUILT_IN {
            let (_, issues) = check_text(text);
            assert!(issues.is_empty(), "{issues:?}");
        }
        let claude = registry.get("claude").unwrap();
        assert_eq!(claude.env["CLAUDE_CONFIG_DIR"], "{home}");
        assert_eq!(claude.sessions.as_ref().unwrap().merge, Merge::JsonlTree);
        assert_eq!(
            registry
                .get("codex")
                .unwrap()
                .sessions
                .as_ref()
                .unwrap()
                .merge,
            Merge::Latest
        );
        assert_eq!(
            claude.default_home(Path::new("/home/u")),
            Some(PathBuf::from("/home/u/.claude"))
        );
        assert!(registry.env_names().contains("AWS_SHARED_CREDENTIALS_FILE"));
        assert_eq!(
            registry.get("argocd").unwrap().env["ARGOCD_CONFIG_DIR"],
            "{home}"
        );
        assert_eq!(
            registry.get("kubectl").unwrap().env["KUBECONFIG"],
            "{home}/config"
        );
        // A file that holds both settings and tokens is a secret: it never syncs.
        assert_eq!(registry.get("argocd").unwrap().sync, Vec::<String>::new());
        assert_eq!(registry.get("kubectl").unwrap().secret, ["config"]);
        assert_eq!(registry.get("helm").unwrap().default_home, None);
    }

    #[test]
    fn user_adapters_come_first_and_bad_files_do_not_block() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("gh.toml"),
            "[tool.gh]\nenv = { GH_CONFIG_DIR = \"{home}/x\" }\n[tool.k9s]\nenv = { K9S_CONFIG_DIR = \"{home}\" }\nplugin = \"roam-plugin-k\"\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("broken.toml"), "[tool.x\n").unwrap();
        std::fs::write(dir.path().join("notes.txt"), "ignored").unwrap();
        let registry = Registry::load_from(dir.path()).unwrap();
        assert_eq!(registry.get("gh").unwrap().env["GH_CONFIG_DIR"], "{home}/x");
        assert!(matches!(
            registry.source("gh"),
            Some(AdapterSource::User(_))
        ));
        assert_eq!(registry.source("glab"), Some(&AdapterSource::BuiltIn));
        assert_eq!(
            registry.get("k9s").unwrap().plugin.as_deref(),
            Some("roam-plugin-k")
        );
        assert_eq!(registry.problems.len(), 1);
        assert!(registry.problems[0].path.ends_with("broken.toml"));

        let missing = Registry::load_from(&dir.path().join("nope")).unwrap();
        assert_eq!(missing.tools().count(), 9);
    }

    #[test]
    fn expands_variables() {
        let vars = Vars {
            home: Path::new("/c/.roam/aws"),
            ctx: Path::new("/c"),
            machine: Some("laptop"),
        };
        assert_eq!(
            expand("{home}/config", &vars).unwrap(),
            "/c/.roam/aws/config"
        );
        assert_eq!(
            expand("{ctx}:{machine}:{ x }{", &vars).unwrap(),
            "/c:laptop:{ x }{"
        );
        assert!(expand("{nope}", &vars).is_err());
        let no_machine = Vars {
            machine: None,
            ..vars
        };
        assert!(expand("{machine}", &no_machine).is_err());
        assert_eq!(template_vars("a {id} {home}{"), ["id", "home"]);
    }

    #[test]
    fn check_reports_problems() {
        let (_, issues) = check_text(
            r#"
            [tool.foo]
            env = { "1BAD" = "{home}", OK = "{nope}" }
            default_home = "relative"
            sync = ["a", "../b"]
            secret = ["a"]
            colour = "red"
            [tool.foo.sessions]
            path = "s/*.jsonl"
            id = "magic"
            resume = "foo resume"
            extra = 1
            "#,
        );
        let text: Vec<String> = issues.iter().map(|i| i.message.clone()).collect();
        let has = |needle: &str| text.iter().any(|m| m.contains(needle));
        assert!(has("not a valid variable name"), "{text:?}");
        assert!(has("unknown variable {nope}"));
        assert!(has("default_home"));
        assert!(has("without '..'"));
        assert!(has("listed in both sync and secret"));
        assert!(has("unknown key \"colour\""));
        assert!(has("unknown key \"sessions.extra\""));
        assert!(has("won't sync"));
        assert!(has("sessions.id"));
        assert!(has("doesn't use {id}"));

        let (_, issues) = check_text("x = 1");
        assert!(issues.iter().any(|i| i.severity == Severity::Error));
        let (_, issues) = check_text("[tool");
        assert_eq!(issues.len(), 1);
    }

    #[test]
    fn template_is_a_valid_adapter() {
        let text = template("k9s").unwrap();
        let (adapters, issues) = check_text(&text);
        assert_eq!(adapters.len(), 1);
        assert_eq!(adapters[0].name, "k9s");
        assert!(adapters[0].env.contains_key("K9S_CONFIG_DIR"));
        assert!(issues.is_empty(), "{issues:?}");
        assert!(template("a/b").is_err());
        assert_eq!(adapters[0].summary(), "env K9S_CONFIG_DIR");
    }
}
