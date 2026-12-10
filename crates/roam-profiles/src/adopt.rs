//! `roam adopt <dir>` (DESIGN.md §18, Appendix A "Adopt an existing
//! setup"): find the wiring someone made by hand for a folder and turn it
//! into a roam context without moving anything.
//!
//! [`plan`] only reads. It looks for:
//! - environment variables that an adapter knows, set by the folder's mise
//!   config files, its `.envrc` (plain `export` lines only; nothing is ever
//!   executed) or its `.claude/settings.local.json`, pointing inside the
//!   folder;
//! - `includeIf "gitdir:<dir>/"` rules in the user's git config that point
//!   at an identity file inside the folder;
//! - symlinks from a found profile into the tool's default profile, which
//!   become `inherit`;
//! - transport folders that already sync the path, for `machines`.
//!
//! [`apply`] writes `.roam/roam.toml` with the `home` option, so profiles
//! stay where they are and logins stay valid, then wires the context. The
//! user's own files are left as they are: the lines roam makes redundant
//! are reported, not deleted. Adopting `$HOME` fills `[defaults]` instead.

use crate::adapter::{Adapter, Registry, template_vars};
use crate::git::{self, GitInclude};
use crate::util::{expand_tilde, other, read_optional};
use crate::wiring::{WireOptions, WireReport, wire_context};
use crate::{claude, gitexclude, mise};
use roam_core::transport::FolderSpec;
use roam_core::{Context, ContextConfig, ContextKind, Layout, Result, ToolDecl, config, paths};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// mise config files of a folder, most specific first. roam's own
/// `conf.d/roam.toml` is recognised by its marker and skipped.
const MISE_FILES: &[&str] = &[
    "mise.local.toml",
    "mise.toml",
    ".mise.local.toml",
    ".mise.toml",
    "mise/config.toml",
    ".mise/config.toml",
    ".config/mise.toml",
    ".config/mise/config.toml",
];
const MISE_CONF_D: &str = ".config/mise/conf.d";

/// Where a piece of hand wiring was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvidenceKind {
    /// `[env]` of a mise config file.
    Mise,
    /// An `export` line of `.envrc`.
    Direnv,
    /// `"env"` of `.claude/settings.local.json`.
    ClaudeSettings,
    /// An `includeIf "gitdir:…"` rule of the user's git config.
    GitIncludeIf,
    /// `$HOME` only: the tool's default profile exists.
    DefaultProfile,
}

impl EvidenceKind {
    /// The short label printed next to a found tool: `(mise)`.
    pub fn label(self) -> &'static str {
        match self {
            EvidenceKind::Mise => "mise",
            EvidenceKind::Direnv => "direnv",
            EvidenceKind::ClaudeSettings => "claude settings",
            EvidenceKind::GitIncludeIf => "includeIf",
            EvidenceKind::DefaultProfile => "default profile",
        }
    }
}

/// One line of hand wiring.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evidence {
    pub kind: EvidenceKind,
    pub file: PathBuf,
    /// 1-based line, when it could be located.
    pub line: Option<usize>,
    /// What was found: `GLAB_CONFIG_DIR`, or the `includeIf` header.
    pub text: String,
}

/// A tool whose profile was found.
#[derive(Debug, Clone, PartialEq)]
pub struct FoundTool {
    pub tool: String,
    /// The profile folder, absolute. It stays where it is.
    pub home: PathBuf,
    /// Every place that pointed at it, strongest first.
    pub evidence: Vec<Evidence>,
    /// What [`apply`] writes for the tool: `home` relative to the folder
    /// (unset when it already is `.roam/<tool>`, or the default profile for
    /// `$HOME`), `inherit` from existing symlinks, `sync` for a default
    /// profile the transport already syncs.
    pub decl: ToolDecl,
}

/// A file [`apply`] writes or edits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlannedWrite {
    /// `<dir>/.roam/roam.toml`, or the control config for `$HOME`.
    Config(PathBuf),
    /// roam's own mise config file in the folder.
    MiseConfig(PathBuf),
    /// `.claude/settings.local.json`: roam's variables are merged in.
    ClaudeSettings(PathBuf),
    /// `.git/info/exclude`: roam's paths are appended.
    GitExclude(PathBuf),
    /// The git config file roam generates.
    ManagedGitConfig(PathBuf),
    /// The user's git config: one `[include]` of the managed file is
    /// appended if missing.
    GitInclude(PathBuf),
}

/// Hand wiring that roam's own wiring replaces. It keeps working; the user
/// may delete it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Redundant {
    pub tool: String,
    pub evidence: Evidence,
    /// Why it is no longer needed.
    pub reason: String,
}

/// What `roam adopt` found and will do. Nothing has been written yet.
#[derive(Debug, Clone, PartialEq)]
pub struct AdoptPlan {
    pub dir: PathBuf,
    /// `dir` is `$HOME`: the plan fills `[defaults]`.
    pub is_root: bool,
    /// `dir` already has a `.roam/roam.toml`. Its declarations are kept.
    pub already_context: bool,
    /// Tools to declare, by name. Tools the context already declares are
    /// not listed.
    pub tools: Vec<FoundTool>,
    /// `machines` for the context: this machine first, then the machines
    /// the transport already shares the path with. Empty for `$HOME`.
    pub machines: Vec<String>,
    /// The transport folder that already syncs exactly this path.
    pub existing_folder: Option<String>,
    /// Device IDs that folder is shared with that are not in `[machines]`.
    pub unknown_devices: Vec<String>,
    /// Files [`apply`] writes or edits.
    pub writes: Vec<PlannedWrite>,
    /// Hand wiring that becomes redundant.
    pub redundant: Vec<Redundant>,
    /// Things found but not adopted, and why.
    pub notes: Vec<String>,
}

impl AdoptPlan {
    /// Nothing to adopt and nothing to create.
    pub fn is_empty(&self) -> bool {
        self.tools.is_empty() && (self.already_context || self.is_root)
    }

    /// The summary the CLI prints before asking, as in Appendix A:
    ///
    /// ```text
    /// found  claude → .config/claude    (mise)
    ///        git    → .config/git       (includeIf)
    ///        sync   → laptop, desktop
    /// ```
    pub fn summary(&self) -> Vec<String> {
        let mut rows: Vec<(String, String, String)> = self
            .tools
            .iter()
            .map(|tool| {
                let shown = match tool.home.strip_prefix(&self.dir) {
                    Ok(rel) if !rel.as_os_str().is_empty() => rel.display().to_string(),
                    _ => tool.home.display().to_string(),
                };
                let mut labels: Vec<&str> = Vec::new();
                for evidence in &tool.evidence {
                    if !labels.contains(&evidence.kind.label()) {
                        labels.push(evidence.kind.label());
                    }
                }
                let mut source = format!("({})", labels.join(", "));
                if !tool.decl.inherit.is_empty() {
                    source.push_str(&format!(" inherits {}", tool.decl.inherit.join(", ")));
                }
                if tool.decl.sync == Some(true) {
                    source.push_str(" synced");
                }
                (tool.tool.clone(), shown, source)
            })
            .collect();
        if !self.is_root {
            let machines = if self.machines.is_empty() {
                "this machine only".to_string()
            } else {
                self.machines.join(", ")
            };
            rows.push(("sync".to_string(), machines, String::new()));
        }
        let name_width = rows.iter().map(|r| r.0.chars().count()).max().unwrap_or(0);
        let path_width = rows.iter().map(|r| r.1.chars().count()).max().unwrap_or(0);
        rows.iter()
            .enumerate()
            .map(|(index, (name, path, source))| {
                let lead = if index == 0 { "found" } else { "     " };
                format!("{lead}  {name:<name_width$} → {path:<path_width$}   {source}")
                    .trim_end()
                    .to_string()
            })
            .collect()
    }
}

/// A variable set by hand, with its value made absolute.
struct Candidate {
    name: String,
    value: String,
    evidence: Evidence,
}

/// Look at `dir` and describe what adopting it would do. Reads only.
///
/// - `user_gitconfig`: the user's git config (`~/.gitconfig`).
/// - `folders`: the transport's existing folders (`Transport::folders`).
/// - Machine names come from the control config and `layout.machine_name`.
pub fn plan(
    dir: &Path,
    user_gitconfig: &Path,
    folders: &[FolderSpec],
    registry: &Registry,
    layout: &Layout,
) -> Result<AdoptPlan> {
    if !dir.is_absolute() {
        return Err(other(format!("{}: not an absolute path", dir.display())));
    }
    if !dir.is_dir() {
        return Err(other(format!("{}: not a folder", dir.display())));
    }
    let is_root = dir == layout.home;
    let control = layout.load_control()?;
    let existing: Option<BTreeMap<String, ToolDecl>> = if is_root {
        Some(control.defaults.clone())
    } else {
        config::load::<ContextConfig>(&paths::context_config(dir))?.map(|c| c.tools)
    };
    let already_context = !is_root && existing.is_some();
    let declared = existing.unwrap_or_default();
    let existing_machines = if already_context {
        config::load::<ContextConfig>(&paths::context_config(dir))?
            .map(|c| c.machines)
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    let mut notes = Vec::new();
    let candidates = env_candidates(dir, layout, &mut notes)?;
    let mut tools: Vec<FoundTool> = Vec::new();
    let mut redundant = Vec::new();

    for (adapter, _) in registry.iter() {
        if adapter.name == git::TOOL {
            continue;
        }
        let Some(mut found) = match_adapter(adapter, &candidates, dir, is_root, layout, &mut notes)
        else {
            continue;
        };
        if declared.contains_key(&adapter.name) {
            notes.push(format!(
                "{}: already declared here; left as it is",
                adapter.name
            ));
            continue;
        }
        if let Some(default_home) = adapter.default_home(&layout.home)
            && default_home != found.home
        {
            found.decl.inherit = inherited_links(&found.home, &default_home);
        }
        for evidence in &found.evidence {
            let reason = match evidence.kind {
                EvidenceKind::Mise | EvidenceKind::Direnv => {
                    "roam's shell hook and its own mise file set it"
                }
                EvidenceKind::ClaudeSettings if adapter.name == claude::TOOL => {
                    "`roam run claude` sets it; roam doesn't manage this line"
                }
                // Other variables in the settings file become roam's.
                _ => continue,
            };
            redundant.push(Redundant {
                tool: adapter.name.clone(),
                evidence: evidence.clone(),
                reason: reason.to_string(),
            });
        }
        tools.push(found);
    }

    if !is_root && let Some(found) = git_identity(dir, user_gitconfig, layout, &mut notes)? {
        if declared.contains_key(git::TOOL) {
            notes.push("git: already declared here; left as it is".to_string());
        } else {
            for evidence in &found.evidence {
                redundant.push(Redundant {
                    tool: git::TOOL.to_string(),
                    evidence: evidence.clone(),
                    reason: "roam's managed git config has the same rule".to_string(),
                });
            }
            tools.push(found);
        }
    }

    if is_root {
        default_profiles(registry, layout, folders, &declared, &mut tools);
    }
    tools.sort_by(|a, b| a.tool.cmp(&b.tool));

    // Machines.
    let mut machines = existing_machines;
    let mut existing_folder = None;
    let mut unknown_devices = Vec::new();
    if !is_root {
        if machines.is_empty()
            && let Some(name) = layout.machine_name()?
        {
            machines.push(name);
        }
        if let Some(folder) = folders.iter().find(|f| same_path(&f.path, dir)) {
            existing_folder = Some(folder.id.clone());
            for device in &folder.devices {
                match control
                    .machines
                    .iter()
                    .find(|(_, entry)| &entry.syncthing == device)
                {
                    Some((name, _)) if !machines.contains(name) => machines.push(name.clone()),
                    Some(_) => {}
                    None => unknown_devices.push(device.clone()),
                }
            }
            if !unknown_devices.is_empty() {
                notes.push(format!(
                    "the folder is also shared with {} device(s) roam doesn't know as machines",
                    unknown_devices.len()
                ));
            }
        } else if let Some(parent) = folders
            .iter()
            .find(|f| dir.starts_with(&f.path) && !same_path(&f.path, dir))
        {
            notes.push(format!(
                "already synced as part of {}; adopt that folder to choose machines",
                parent.path.display()
            ));
        }
    }

    // What apply writes.
    let mut writes = Vec::new();
    if is_root {
        if !tools.is_empty() {
            writes.push(PlannedWrite::Config(layout.control_config()));
        }
    } else {
        writes.push(PlannedWrite::Config(paths::context_config(dir)));
        let sets_env = |tool: &FoundTool| {
            registry
                .get(&tool.tool)
                .is_some_and(|adapter| !adapter.env.is_empty())
        };
        if tools.iter().any(sets_env) {
            writes.push(PlannedWrite::MiseConfig(mise::config_path(dir)));
        }
        if tools.iter().any(|t| sets_env(t) && t.tool != claude::TOOL) {
            writes.push(PlannedWrite::ClaudeSettings(claude::settings_path(dir)));
        }
        if let Some(exclude) = gitexclude::exclude_file(dir)? {
            writes.push(PlannedWrite::GitExclude(exclude));
        }
        if tools.iter().any(|t| t.tool == git::TOOL) {
            writes.push(PlannedWrite::ManagedGitConfig(layout.managed_gitconfig()));
            writes.push(PlannedWrite::GitInclude(user_gitconfig.to_path_buf()));
        }
    }

    Ok(AdoptPlan {
        dir: dir.to_path_buf(),
        is_root,
        already_context,
        tools,
        machines,
        existing_folder,
        unknown_devices,
        writes,
        redundant,
        notes,
    })
}

fn same_path(a: &Path, b: &Path) -> bool {
    a == b
        || match (a.canonicalize(), b.canonicalize()) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        }
}

// ------------------------------------------------------------ environment

/// Every string variable the folder's mise files, `.envrc` and Claude
/// settings set, strongest source first.
fn env_candidates(dir: &Path, layout: &Layout, notes: &mut Vec<String>) -> Result<Vec<Candidate>> {
    let mut out = Vec::new();
    let mut mise_files: Vec<PathBuf> = MISE_FILES.iter().map(|rel| dir.join(rel)).collect();
    if let Ok(entries) = std::fs::read_dir(dir.join(MISE_CONF_D)) {
        let mut extra: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|e| e.path()))
            .filter(|path| path.extension().is_some_and(|ext| ext == "toml"))
            .collect();
        extra.sort();
        mise_files.extend(extra);
    }
    for file in mise_files {
        let Some(text) = read_optional(&file)? else {
            continue;
        };
        if text.starts_with(mise::MARKER) {
            continue;
        }
        let table: toml::Table = match toml::from_str(&text) {
            Ok(table) => table,
            Err(e) => {
                notes.push(format!(
                    "{}: not read: {}",
                    file.display(),
                    first_line(&e.to_string())
                ));
                continue;
            }
        };
        let Some(env) = table.get("env").and_then(|v| v.as_table()) else {
            continue;
        };
        for (name, value) in env {
            let Some(raw) = value.as_str() else { continue };
            match expand_mise_value(raw, dir, &layout.home) {
                Some(value) => out.push(Candidate {
                    name: name.clone(),
                    value,
                    evidence: Evidence {
                        kind: EvidenceKind::Mise,
                        line: line_of_key(&text, name),
                        file: file.clone(),
                        text: name.clone(),
                    },
                }),
                None => notes.push(format!(
                    "{}: {name} uses a template roam can't read; not adopted",
                    file.display()
                )),
            }
        }
    }

    let envrc = dir.join(".envrc");
    if let Some(text) = read_optional(&envrc)? {
        for (index, line) in text.lines().enumerate() {
            let Some((name, raw)) = parse_export(line) else {
                continue;
            };
            match expand_shell_value(&raw, dir, &layout.home) {
                Some(value) => out.push(Candidate {
                    name: name.clone(),
                    value,
                    evidence: Evidence {
                        kind: EvidenceKind::Direnv,
                        file: envrc.clone(),
                        line: Some(index + 1),
                        text: name,
                    },
                }),
                None => notes.push(format!(
                    "{}:{}: {name} needs the shell to evaluate; not adopted",
                    envrc.display(),
                    index + 1
                )),
            }
        }
    }

    let settings = claude::settings_path(dir);
    if let Some(text) = read_optional(&settings)? {
        match serde_json::from_str::<serde_json::Value>(&text) {
            Ok(json) => {
                if let Some(env) = json.get("env").and_then(|v| v.as_object()) {
                    for (name, value) in env {
                        let Some(value) = value.as_str() else {
                            continue;
                        };
                        out.push(Candidate {
                            name: name.clone(),
                            value: expand_tilde(value, &layout.home).display().to_string(),
                            evidence: Evidence {
                                kind: EvidenceKind::ClaudeSettings,
                                line: line_of_key(&text, name),
                                file: settings.clone(),
                                text: name.clone(),
                            },
                        });
                    }
                }
            }
            Err(e) => notes.push(format!("{}: not read: {e}", settings.display())),
        }
    }
    Ok(out)
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or("")
}

/// The 1-based line that sets `key`, best effort.
fn line_of_key(text: &str, key: &str) -> Option<usize> {
    let is_key = |line: &str| {
        let line = line.trim_start().trim_start_matches('"');
        line.strip_prefix(key).is_some_and(|rest| {
            let rest = rest.trim_start_matches('"').trim_start();
            rest.starts_with('=') || rest.starts_with(':')
        })
    };
    text.lines()
        .position(is_key)
        .or_else(|| text.lines().position(|line| line.contains(key)))
        .map(|index| index + 1)
}

/// A mise `[env]` value as a plain string: `{{config_root}}` is the folder,
/// `{{env.HOME}}` and a leading `~/` are home. Any other template is not
/// evaluated: `None`.
fn expand_mise_value(raw: &str, dir: &Path, home: &Path) -> Option<String> {
    let mut out = String::new();
    let mut rest = raw;
    while let Some(start) = rest.find("{{") {
        let end = rest[start..].find("}}")? + start;
        out.push_str(&rest[..start]);
        match rest[start + 2..end].trim() {
            "config_root" => out.push_str(&dir.display().to_string()),
            "env.HOME" => out.push_str(&home.display().to_string()),
            _ => return None,
        }
        rest = &rest[end + 2..];
    }
    out.push_str(rest);
    if out.contains("{%") || out.contains("{#") {
        return None;
    }
    Some(expand_tilde(&out, home).display().to_string())
}

/// `export NAME=value` → `(NAME, raw value with quoting kept)`. Other lines
/// (functions, `source_up`, `PATH_add`, …) are not roam's business.
fn parse_export(line: &str) -> Option<(String, String)> {
    let rest = line.trim().strip_prefix("export")?;
    if !rest.starts_with([' ', '\t']) {
        return None;
    }
    let (name, value) = rest.trim().split_once('=')?;
    let valid = !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    valid.then(|| (name.to_string(), value.to_string()))
}

/// The value of a simple shell assignment, without running anything.
/// Handles one quoted or bare word and `$PWD`, `$HOME`, `$(pwd)`, `~/`.
/// `None` when it would take a shell to know the value.
fn expand_shell_value(raw: &str, dir: &Path, home: &Path) -> Option<String> {
    let raw = raw.trim();
    // One quoted or bare word; only a comment may follow it.
    let (body, after, literal) = match raw.chars().next() {
        Some(quote @ ('\'' | '"')) => {
            let inner = &raw[1..];
            let end = inner.find(quote)?;
            (&inner[..end], &inner[end + 1..], quote == '\'')
        }
        _ => {
            let end = raw.find([' ', '\t']).unwrap_or(raw.len());
            (&raw[..end], &raw[end..], false)
        }
    };
    let after = after.trim_start();
    if !after.is_empty() && !after.starts_with('#') {
        return None;
    }
    if body.contains(['\'', '"', '\\']) {
        return None;
    }
    let mut value = body.to_string();
    if !literal {
        let dir = dir.display().to_string();
        let home_text = home.display().to_string();
        for (pattern, replacement) in [
            ("${PWD}", &dir),
            ("$(pwd)", &dir),
            ("$PWD", &dir),
            ("${HOME}", &home_text),
            ("$HOME", &home_text),
        ] {
            value = value.replace(pattern, replacement);
        }
        if value.contains(['$', '`']) {
            return None;
        }
        if raw.starts_with('~') {
            value = expand_tilde(&value, home).display().to_string();
        }
    }
    (!value.is_empty()).then_some(value)
}

/// The profile folder a value implies for an adapter variable: the
/// template must be `{home}` plus a fixed suffix.
fn home_from_value(template: &str, value: &str) -> Option<PathBuf> {
    let suffix = template.strip_prefix("{home}")?;
    if !template_vars(suffix).is_empty() {
        return None;
    }
    let home = value.strip_suffix(suffix)?;
    let home = home.trim_end_matches('/');
    (!home.is_empty()).then(|| PathBuf::from(home))
}

/// Find an adapter's profile among the hand-set variables.
fn match_adapter(
    adapter: &Adapter,
    candidates: &[Candidate],
    dir: &Path,
    is_root: bool,
    layout: &Layout,
    notes: &mut Vec<String>,
) -> Option<FoundTool> {
    let mut found: Option<FoundTool> = None;
    for candidate in candidates {
        let Some(template) = adapter.env.get(&candidate.name) else {
            continue;
        };
        let Some(home) = home_from_value(template, &candidate.value) else {
            continue;
        };
        let Ok(rel) = home.strip_prefix(dir) else {
            notes.push(format!(
                "{}: {} points outside this folder ({}); not adopted",
                adapter.name,
                candidate.name,
                home.display()
            ));
            continue;
        };
        if rel.as_os_str().is_empty() {
            notes.push(format!(
                "{}: {} points at the folder itself; not adopted",
                adapter.name, candidate.name
            ));
            continue;
        }
        match &mut found {
            Some(tool) if tool.home == home => tool.evidence.push(candidate.evidence.clone()),
            Some(tool) => notes.push(format!(
                "{}: {} in {} points at {}, but {} wins",
                adapter.name,
                candidate.name,
                candidate.evidence.file.display(),
                home.display(),
                tool.home.display()
            )),
            None => {
                let is_default_layout = if is_root {
                    adapter.default_home(&layout.home).as_deref() == Some(home.as_path())
                } else {
                    rel == Path::new(paths::ROAM_DIR).join(&adapter.name)
                };
                found = Some(FoundTool {
                    tool: adapter.name.clone(),
                    decl: ToolDecl {
                        home: (!is_default_layout).then(|| rel.display().to_string()),
                        ..ToolDecl::default()
                    },
                    home,
                    evidence: vec![candidate.evidence.clone()],
                });
            }
        }
    }
    found
}

/// Top-level entries of a profile that are symlinks to the same name in
/// the default profile.
fn inherited_links(profile_home: &Path, default_home: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(profile_home) else {
        return Vec::new();
    };
    let mut out: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let name = entry.file_name();
            let target = std::fs::read_link(entry.path()).ok()?;
            let target = if target.is_absolute() {
                target
            } else {
                profile_home.join(target)
            };
            let wanted = default_home.join(&name);
            same_path(&target, &wanted).then(|| name.to_string_lossy().into_owned())
        })
        .collect();
    out.sort();
    out
}

// -------------------------------------------------------------------- git

/// One `includeIf` section of a git config file.
struct IncludeIf {
    condition: String,
    header: String,
    header_line: usize,
    /// `path` values with their 1-based lines.
    paths: Vec<(String, usize)>,
}

fn include_ifs(text: &str) -> Vec<IncludeIf> {
    let mut out: Vec<IncludeIf> = Vec::new();
    let mut current: Option<IncludeIf> = None;
    for (index, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.starts_with('[') {
            out.extend(current.take());
            let lower = line.to_ascii_lowercase();
            if lower
                .trim_start_matches('[')
                .trim_start()
                .starts_with("includeif")
                && let (Some(open), Some(close)) = (line.find('"'), line.rfind('"'))
                && open < close
            {
                current = Some(IncludeIf {
                    condition: git::unquote_value(&line[open..=close]),
                    header: line.to_string(),
                    header_line: index + 1,
                    paths: Vec::new(),
                });
            }
            continue;
        }
        if let Some(section) = &mut current
            && let Some((key, value)) = line.split_once('=')
            && key.trim().eq_ignore_ascii_case("path")
        {
            section.paths.push((git::unquote_value(value), index + 1));
        }
    }
    out.extend(current);
    out
}

/// The folder a `gitdir:` condition names, when it names exactly one.
fn gitdir_folder(condition: &str, home: &Path) -> Option<PathBuf> {
    let pattern = condition
        .strip_prefix("gitdir:")
        .or_else(|| condition.strip_prefix("gitdir/i:"))?;
    let pattern = pattern.strip_suffix("/**").unwrap_or(pattern);
    let pattern = pattern.trim_end_matches('/');
    if pattern.contains(['*', '?', '[']) {
        return None;
    }
    let path = expand_tilde(pattern, home);
    path.is_absolute().then_some(path)
}

/// A hand-written `includeIf "gitdir:<dir>/"` whose identity file is
/// `<something inside dir>/config`.
fn git_identity(
    dir: &Path,
    user_gitconfig: &Path,
    layout: &Layout,
    notes: &mut Vec<String>,
) -> Result<Option<FoundTool>> {
    let Some(text) = read_optional(user_gitconfig)? else {
        return Ok(None);
    };
    let base = user_gitconfig.parent().unwrap_or(Path::new("/"));
    let mut found: Option<FoundTool> = None;
    for section in include_ifs(&text) {
        let Some(folder) = gitdir_folder(&section.condition, &layout.home) else {
            continue;
        };
        if !same_path(&folder, dir) {
            continue;
        }
        for (raw, line) in &section.paths {
            let expanded = expand_tilde(raw, &layout.home);
            let identity = if expanded.is_absolute() {
                expanded
            } else {
                base.join(expanded)
            };
            let home = identity.parent().filter(|_| {
                identity
                    .file_name()
                    .is_some_and(|name| name == git::IDENTITY_FILE)
            });
            let rel = home.and_then(|home| home.strip_prefix(dir).ok());
            let (Some(home), Some(rel)) = (home, rel.filter(|r| !r.as_os_str().is_empty())) else {
                notes.push(format!(
                    "git: {}:{line} includes {}; roam only adopts an identity file named `{}` in a folder inside {}",
                    user_gitconfig.display(),
                    identity.display(),
                    git::IDENTITY_FILE,
                    dir.display()
                ));
                continue;
            };
            let evidence = Evidence {
                kind: EvidenceKind::GitIncludeIf,
                file: user_gitconfig.to_path_buf(),
                line: Some(section.header_line),
                text: section.header.clone(),
            };
            match &mut found {
                Some(tool) if tool.home == home => tool.evidence.push(evidence),
                Some(_) => notes.push(format!(
                    "git: {}:{line} is a second identity for this folder; not adopted",
                    user_gitconfig.display()
                )),
                None => {
                    let is_default = rel == Path::new(paths::ROAM_DIR).join(git::TOOL);
                    found = Some(FoundTool {
                        tool: git::TOOL.to_string(),
                        home: home.to_path_buf(),
                        evidence: vec![evidence],
                        decl: ToolDecl {
                            home: (!is_default).then(|| rel.display().to_string()),
                            ..ToolDecl::default()
                        },
                    });
                }
            }
        }
    }
    Ok(found)
}

// ------------------------------------------------------------------ $HOME

/// For `$HOME`: default profiles that exist and that the transport already
/// syncs become `[defaults]` entries with `sync = true`.
fn default_profiles(
    registry: &Registry,
    layout: &Layout,
    folders: &[FolderSpec],
    declared: &BTreeMap<String, ToolDecl>,
    tools: &mut Vec<FoundTool>,
) {
    for (adapter, _) in registry.iter() {
        if declared.contains_key(&adapter.name) || tools.iter().any(|t| t.tool == adapter.name) {
            continue;
        }
        let Some(default_home) = adapter.default_home(&layout.home) else {
            continue;
        };
        let Some(folder) = folders.iter().find(|f| same_path(&f.path, &default_home)) else {
            continue;
        };
        tools.push(FoundTool {
            tool: adapter.name.clone(),
            evidence: vec![Evidence {
                kind: EvidenceKind::DefaultProfile,
                file: default_home.clone(),
                line: None,
                text: format!("synced as transport folder {}", folder.id),
            }],
            home: default_home,
            decl: ToolDecl {
                sync: Some(true),
                ..ToolDecl::default()
            },
        });
    }
}

// ------------------------------------------------------------------ apply

/// How [`apply`] wires git. Without it, the git identity is declared but
/// the managed git config is left for the caller (`git::write_gitconfig`).
#[derive(Debug, Clone, Copy)]
pub struct GitWiring<'a> {
    /// The user's git config, to append the one `[include]` to.
    pub user_gitconfig: &'a Path,
    /// Every other context on this machine: the managed file holds the
    /// rules of all contexts, so apply needs them to rewrite it.
    pub other_contexts: &'a [Context],
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ApplyOptions<'a> {
    /// Which per-context files to write.
    pub wire: WireOptions,
    pub git: Option<GitWiring<'a>>,
}

/// What [`apply`] did.
#[derive(Debug, Clone, PartialEq)]
pub struct AdoptReport {
    /// The config file written: the context's, or the control config.
    pub config: PathBuf,
    /// Tools added to it.
    pub declared: Vec<String>,
    /// The context's wiring; `None` for `$HOME`.
    pub wire: Option<WireReport>,
    /// Lines added to `.git/info/exclude`.
    pub excluded: Vec<String>,
    /// Whether the managed git config changed.
    pub gitconfig_changed: bool,
    /// Whether the `[include]` was appended to the user's git config.
    pub git_include_added: bool,
    /// Hand wiring that is now redundant. Nothing was deleted.
    pub redundant: Vec<Redundant>,
}

/// Carry out a plan.
///
/// - Writes the declarations with `home`, so no profile moves. A tool that
///   got declared since the plan was made keeps its declaration.
/// - For a context: sets `machines` if the context has none, adds roam's
///   paths to `.git/info/exclude`, writes roam's mise file, merges the
///   environment into `.claude/settings.local.json` and, with
///   [`ApplyOptions::git`], rewrites the managed git config and makes sure
///   the user's git config includes it.
/// - For `$HOME`: adds the tools to `[defaults]` and nothing else.
///
/// The user's mise files, `.envrc` and hand-written `includeIf` rules are
/// not touched; see [`AdoptReport::redundant`].
pub fn apply(
    plan: &AdoptPlan,
    registry: &Registry,
    layout: &Layout,
    options: &ApplyOptions,
) -> Result<AdoptReport> {
    let mut declared = Vec::new();
    if plan.is_root {
        let mut control = layout.load_control()?;
        for tool in &plan.tools {
            if !control.defaults.contains_key(&tool.tool) {
                control
                    .defaults
                    .insert(tool.tool.clone(), tool.decl.clone());
                declared.push(tool.tool.clone());
            }
        }
        if !declared.is_empty() {
            layout.save_control(&control)?;
        }
        return Ok(AdoptReport {
            config: layout.control_config(),
            declared,
            wire: None,
            excluded: Vec::new(),
            gitconfig_changed: false,
            git_include_added: false,
            redundant: plan.redundant.clone(),
        });
    }

    let config_path = paths::context_config(&plan.dir);
    let before = config::load::<ContextConfig>(&config_path)?;
    let mut cfg = before.clone().unwrap_or_default();
    if cfg.machines.is_empty() {
        cfg.machines = plan.machines.clone();
    }
    for tool in &plan.tools {
        if !cfg.tools.contains_key(&tool.tool) {
            cfg.tools.insert(tool.tool.clone(), tool.decl.clone());
            declared.push(tool.tool.clone());
        }
    }
    if before.as_ref() != Some(&cfg) {
        config::save(&config_path, &cfg)?;
    }

    let excluded = gitexclude::ensure_excluded(&plan.dir, gitexclude::DEFAULT_PATTERNS)?;
    let chain = layout.chain(&plan.dir)?;
    let machine = layout.machine_name()?;
    let wire = wire_context(&chain, registry, layout, machine.as_deref(), options.wire)?;

    let mut gitconfig_changed = false;
    let mut git_include_added = false;
    if let Some(git_wiring) = &options.git {
        let mut contexts: Vec<Context> = git_wiring
            .other_contexts
            .iter()
            .filter(|ctx| ctx.root != plan.dir && ctx.kind != ContextKind::Root)
            .cloned()
            .collect();
        contexts.extend(chain.first().cloned());
        let includes: Vec<GitInclude> = git::includes(&contexts, layout)?;
        let managed = layout.managed_gitconfig();
        if !includes.is_empty() || managed.exists() {
            gitconfig_changed = git::write_gitconfig(&managed, &includes)?;
        }
        if !includes.is_empty() {
            git_include_added = git::ensure_include(git_wiring.user_gitconfig, &managed)?;
        }
    }

    Ok(AdoptReport {
        config: config_path,
        declared,
        wire: Some(wire),
        excluded,
        gitconfig_changed,
        git_include_added,
        redundant: plan.redundant.clone(),
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use roam_core::transport::FolderOptions;
    use roam_core::{ControlConfig, MachineEntry};

    struct Fixture {
        _tmp: tempfile::TempDir,
        layout: Layout,
        home: PathBuf,
        acme: PathBuf,
        gitconfig: PathBuf,
        registry: Registry,
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn folder(id: &str, path: &Path, devices: &[&str]) -> FolderSpec {
        FolderSpec {
            id: id.to_string(),
            label: path.display().to_string(),
            path: path.to_path_buf(),
            devices: devices.iter().map(|d| d.to_string()).collect(),
            options: FolderOptions::default(),
        }
    }

    /// The Appendix A workspace: profiles in `.config/<tool>`, wired by
    /// mise, direnv, Claude settings and an includeIf rule.
    fn fixture() -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let layout = Layout::under(&home);
        layout.set_machine_name("laptop").unwrap();
        let mut control = ControlConfig::default();
        for (name, id) in [("laptop", "LAPTOP-ID"), ("desktop", "DESKTOP-ID")] {
            control.machines.insert(
                name.into(),
                MachineEntry {
                    syncthing: id.into(),
                },
            );
        }
        layout.save_control(&control).unwrap();

        let acme = home.join("src/acme");
        for tool in ["claude", "glab", "aws", "git", "gh"] {
            std::fs::create_dir_all(acme.join(".config").join(tool)).unwrap();
        }
        write(
            &acme.join("mise.toml"),
            "[tools]\nnode = \"24\"\n\n[env]\nCLAUDE_CONFIG_DIR = \"{{config_root}}/.config/claude\"\n\
             GLAB_CONFIG_DIR = \"{{ config_root }}/.config/glab\"\n\
             AWS_CONFIG_FILE = \"{{config_root}}/.config/aws/config\"\n\
             AWS_SHARED_CREDENTIALS_FILE = \"{{config_root}}/.config/aws/credentials\"\n\
             CODEX_HOME = \"{{ exec(command='pwd') }}/.codex\"\n\
             UNRELATED = \"x\"\n_.path = [\"bin\"]\n",
        );
        write(
            &acme.join(".envrc"),
            "source_up\nexport GH_CONFIG_DIR=\"$PWD/.config/gh\" # login\n\
             export GLAB_CONFIG_DIR=$(pwd)/.config/glab\n\
             export CODEX_HOME=$(git rev-parse --show-toplevel)/.codex\nPATH_add bin\n",
        );
        write(
            &claude::settings_path(&acme),
            &format!(
                "{{\n  \"permissions\": {{}},\n  \"env\": {{\n    \"GLAB_CONFIG_DIR\": \"{}\",\n    \"CLAUDE_CONFIG_DIR\": \"{}\"\n  }}\n}}\n",
                acme.join(".config/glab").display(),
                acme.join(".config/claude").display()
            ),
        );
        write(
            &acme.join(".config/git/config"),
            "[user]\n\temail = me@acme.example\n",
        );
        let gitconfig = home.join(".gitconfig");
        write(
            &gitconfig,
            "[user]\n\temail = me@home.example\n[includeIf \"gitdir:~/src/acme/\"]\n\tpath = ~/src/acme/.config/git/config\n\
             [includeIf \"gitdir:~/src/other/\"]\n\tpath = ~/src/other/id\n",
        );
        // gh shares its settings with the default profile.
        write(&home.join(".config/gh/config.yml"), "editor: vim\n");
        std::os::unix::fs::symlink(
            home.join(".config/gh/config.yml"),
            acme.join(".config/gh/config.yml"),
        )
        .unwrap();
        write(&acme.join(".config/gh/hosts.yml"), "token\n");

        Fixture {
            layout,
            acme,
            gitconfig,
            registry: Registry::built_in(),
            home,
            _tmp: tmp,
        }
    }

    fn snapshot(paths: &[&Path]) -> Vec<String> {
        paths
            .iter()
            .map(|p| std::fs::read_to_string(p).unwrap())
            .collect()
    }

    #[test]
    fn plans_the_appendix_workspace() {
        let f = fixture();
        let folders = [
            folder("old-acme", &f.acme, &["DESKTOP-ID", "PHONE-ID"]),
            folder("x", &f.home.join("src/other"), &["DESKTOP-ID"]),
        ];
        let plan = plan(&f.acme, &f.gitconfig, &folders, &f.registry, &f.layout).unwrap();
        assert!(!plan.is_root && !plan.already_context);

        let homes: Vec<(&str, Option<&str>)> = plan
            .tools
            .iter()
            .map(|t| (t.tool.as_str(), t.decl.home.as_deref()))
            .collect();
        assert_eq!(
            homes,
            [
                ("aws", Some(".config/aws")),
                ("claude", Some(".config/claude")),
                ("gh", Some(".config/gh")),
                ("git", Some(".config/git")),
                ("glab", Some(".config/glab")),
            ]
        );
        let tool = |name: &str| plan.tools.iter().find(|t| t.tool == name).unwrap();
        assert_eq!(tool("gh").decl.inherit, ["config.yml"]);
        assert_eq!(tool("gh").evidence[0].kind, EvidenceKind::Direnv);
        assert_eq!(tool("gh").evidence[0].line, Some(2));
        assert_eq!(tool("aws").evidence.len(), 2);
        let glab: Vec<EvidenceKind> = tool("glab").evidence.iter().map(|e| e.kind).collect();
        assert_eq!(
            glab,
            [
                EvidenceKind::Mise,
                EvidenceKind::Direnv,
                EvidenceKind::ClaudeSettings
            ]
        );
        assert_eq!(tool("glab").evidence[0].line, Some(6));
        assert_eq!(tool("git").evidence[0].line, Some(3));

        assert_eq!(plan.machines, ["laptop", "desktop"]);
        assert_eq!(plan.existing_folder.as_deref(), Some("old-acme"));
        assert_eq!(plan.unknown_devices, ["PHONE-ID"]);
        // codex needed a shell or a template: reported, not adopted.
        assert_eq!(
            plan.notes
                .iter()
                .filter(|n| n.contains("CODEX_HOME"))
                .count(),
            2
        );

        assert_eq!(
            plan.summary(),
            [
                "found  aws    → .config/aws       (mise)",
                "       claude → .config/claude    (mise, claude settings)",
                "       gh     → .config/gh        (direnv) inherits config.yml",
                "       git    → .config/git       (includeIf)",
                "       glab   → .config/glab      (mise, direnv, claude settings)",
                "       sync   → laptop, desktop",
            ]
        );
        // Redundant: every mise and direnv line, the includeIf rule and
        // Claude's own variable in its settings; not glab's settings line,
        // which roam takes over.
        let redundant: Vec<(&str, EvidenceKind)> = plan
            .redundant
            .iter()
            .map(|r| (r.tool.as_str(), r.evidence.kind))
            .collect();
        assert_eq!(
            redundant,
            [
                ("aws", EvidenceKind::Mise),
                ("aws", EvidenceKind::Mise),
                ("claude", EvidenceKind::Mise),
                ("claude", EvidenceKind::ClaudeSettings),
                ("gh", EvidenceKind::Direnv),
                ("glab", EvidenceKind::Mise),
                ("glab", EvidenceKind::Direnv),
                ("git", EvidenceKind::GitIncludeIf),
            ]
        );
        assert_eq!(
            plan.writes,
            [
                PlannedWrite::Config(f.acme.join(".roam/roam.toml")),
                PlannedWrite::MiseConfig(mise::config_path(&f.acme)),
                PlannedWrite::ClaudeSettings(claude::settings_path(&f.acme)),
                PlannedWrite::ManagedGitConfig(f.layout.managed_gitconfig()),
                PlannedWrite::GitInclude(f.gitconfig.clone()),
            ]
        );
        // Planning wrote nothing.
        assert!(!f.acme.join(".roam").exists());
    }

    #[test]
    fn apply_declares_with_home_and_leaves_hand_wiring_alone() {
        let f = fixture();
        std::fs::create_dir_all(f.acme.join(".git")).unwrap();
        let folders = [folder("old-acme", &f.acme, &["DESKTOP-ID"])];
        let plan = plan(&f.acme, &f.gitconfig, &folders, &f.registry, &f.layout).unwrap();
        let mise_toml = f.acme.join("mise.toml");
        let envrc = f.acme.join(".envrc");
        let before = snapshot(&[&mise_toml, &envrc]);
        let gitconfig_before = std::fs::read_to_string(&f.gitconfig).unwrap();

        let options = ApplyOptions {
            wire: WireOptions::default(),
            git: Some(GitWiring {
                user_gitconfig: &f.gitconfig,
                other_contexts: &[],
            }),
        };
        let report = apply(&plan, &f.registry, &f.layout, &options).unwrap();
        assert_eq!(report.declared, ["aws", "claude", "gh", "git", "glab"]);
        assert_eq!(report.redundant.len(), 8);
        assert!(report.gitconfig_changed && report.git_include_added);
        assert_eq!(report.excluded.len(), 3);

        let cfg: ContextConfig = config::load(&report.config).unwrap().unwrap();
        assert_eq!(cfg.machines, ["laptop", "desktop"]);
        assert_eq!(cfg.tools["claude"].home.as_deref(), Some(".config/claude"));
        assert_eq!(cfg.tools["gh"].inherit, ["config.yml"]);

        // Profiles did not move, and nothing new was created for them.
        assert_eq!(
            std::fs::read_to_string(f.acme.join(".config/gh/hosts.yml")).unwrap(),
            "token\n"
        );
        for tool in ["claude", "glab", "aws", "gh", "git"] {
            assert!(!f.acme.join(".roam").join(tool).exists());
        }
        // The user's files: untouched, or only appended to.
        assert_eq!(snapshot(&[&mise_toml, &envrc]), before);
        let gitconfig = std::fs::read_to_string(&f.gitconfig).unwrap();
        assert!(gitconfig.starts_with(&gitconfig_before));
        assert!(gitconfig.contains("includeIf \"gitdir:~/src/acme/\""));

        // roam's wiring carries the same profiles.
        let wire = report.wire.unwrap();
        let vars = wire.env.vars();
        assert_eq!(
            vars["GH_CONFIG_DIR"],
            f.acme.join(".config/gh").display().to_string()
        );
        assert_eq!(
            vars["AWS_CONFIG_FILE"],
            f.acme.join(".config/aws/config").display().to_string()
        );
        assert!(mise::config_path(&f.acme).exists());
        let settings: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(claude::settings_path(&f.acme)).unwrap())
                .unwrap();
        assert_eq!(
            settings["env"]["GH_CONFIG_DIR"],
            vars["GH_CONFIG_DIR"].as_str()
        );
        assert_eq!(
            settings["env"]["CLAUDE_CONFIG_DIR"],
            vars["CLAUDE_CONFIG_DIR"].as_str()
        );
        assert!(settings.get("permissions").is_some());
        let managed = std::fs::read_to_string(f.layout.managed_gitconfig()).unwrap();
        assert!(managed.contains(&format!("gitdir:{}/", f.acme.display())));
        assert!(managed.contains(&f.acme.join(".config/git/config").display().to_string()));

        // Adopting again finds nothing new and changes nothing.
        let again = super::plan(&f.acme, &f.gitconfig, &folders, &f.registry, &f.layout).unwrap();
        assert!(again.already_context && again.tools.is_empty() && again.is_empty());
        let report = apply(&again, &f.registry, &f.layout, &options).unwrap();
        assert!(report.declared.is_empty());
        assert!(!report.gitconfig_changed && !report.git_include_added);
        assert_eq!(
            config::load::<ContextConfig>(&report.config)
                .unwrap()
                .unwrap(),
            cfg
        );
    }

    #[test]
    fn a_plain_folder_becomes_an_empty_context_on_this_machine() {
        let f = fixture();
        let dir = f.home.join("src/client-b");
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        // Wiring that must not be adopted.
        write(
            &dir.join(".envrc"),
            &format!(
                "export GH_CONFIG_DIR={}\nexport GLAB_CONFIG_DIR=\"$PWD\"\nexport CODEX_HOME='$PWD/.codex'\n",
                f.home.join(".config/gh").display()
            ),
        );
        write(
            &f.gitconfig,
            &format!(
                "[includeIf \"gitdir:{0}/\"]\n\tpath = {0}/identity\n[includeIf \"gitdir:{0}/sub/\"]\n\tpath = {0}/sub/config\n",
                dir.display()
            ),
        );
        let folders = [folder("src", &f.home.join("src"), &["DESKTOP-ID"])];
        let plan = plan(&dir, &f.gitconfig, &folders, &f.registry, &f.layout).unwrap();
        assert!(plan.tools.is_empty() && !plan.is_empty());
        assert_eq!(plan.machines, ["laptop"]);
        assert_eq!(plan.existing_folder, None);
        let has = |needle: &str| plan.notes.iter().any(|n| n.contains(needle));
        assert!(has("points outside this folder"), "{:?}", plan.notes);
        assert!(has("points at the folder itself"));
        assert!(has("identity file named `config`"));
        assert!(has("already synced as part of"));
        assert_eq!(plan.summary(), ["found  sync → laptop"]);

        let report = apply(&plan, &f.registry, &f.layout, &ApplyOptions::default()).unwrap();
        let cfg: ContextConfig = config::load(&report.config).unwrap().unwrap();
        assert_eq!(cfg.machines, ["laptop"]);
        assert!(cfg.tools.is_empty());
        assert!(!mise::config_path(&dir).exists());
        assert!(!claude::settings_path(&dir).exists());

        assert!(
            super::plan(
                Path::new("relative"),
                &f.gitconfig,
                &[],
                &f.registry,
                &f.layout
            )
            .is_err()
        );
        assert!(super::plan(&dir.join("nope"), &f.gitconfig, &[], &f.registry, &f.layout).is_err());
    }

    #[test]
    fn existing_declarations_win() {
        let f = fixture();
        let mut cfg = ContextConfig {
            machines: vec!["desktop".into()],
            ..ContextConfig::default()
        };
        cfg.tools.insert("glab".into(), ToolDecl::default());
        config::save(&paths::context_config(&f.acme), &cfg).unwrap();
        let plan = plan(&f.acme, &f.gitconfig, &[], &f.registry, &f.layout).unwrap();
        assert!(plan.already_context);
        assert!(plan.tools.iter().all(|t| t.tool != "glab"));
        assert!(plan.redundant.iter().all(|r| r.tool != "glab"));
        assert_eq!(plan.machines, ["desktop"]);
        let report = apply(&plan, &f.registry, &f.layout, &ApplyOptions::default()).unwrap();
        let saved: ContextConfig = config::load(&report.config).unwrap().unwrap();
        assert_eq!(saved.tools["glab"], ToolDecl::default());
        assert_eq!(saved.machines, ["desktop"]);
        assert!(!report.gitconfig_changed, "git wiring is opt-in");
        assert!(!f.layout.managed_gitconfig().exists());
    }

    #[test]
    fn adopting_home_fills_defaults() {
        let f = fixture();
        std::fs::create_dir_all(f.home.join(".claude")).unwrap();
        std::fs::create_dir_all(f.home.join(".codex")).unwrap();
        std::fs::create_dir_all(f.home.join(".config/glab-work")).unwrap();
        write(
            &f.home.join(".config/mise/config.toml"),
            "[env]\nGLAB_CONFIG_DIR = \"~/.config/glab-work\"\nGH_CONFIG_DIR = \"{{env.HOME}}/.config/gh\"\n",
        );
        let folders = [folder("claude", &f.home.join(".claude"), &["DESKTOP-ID"])];
        let plan = plan(&f.home, &f.gitconfig, &folders, &f.registry, &f.layout).unwrap();
        assert!(plan.is_root && plan.machines.is_empty());
        let decls: Vec<(&str, &ToolDecl)> = plan
            .tools
            .iter()
            .map(|t| (t.tool.as_str(), &t.decl))
            .collect();
        assert_eq!(decls.len(), 3);
        // The default profile, already synced by the transport.
        assert_eq!(decls[0].0, "claude");
        assert_eq!(decls[0].1.sync, Some(true));
        // Pointed at the default location: declared with nothing set.
        assert_eq!((decls[1].0, decls[1].1), ("gh", &ToolDecl::default()));
        // Pointed somewhere else under $HOME: `home`.
        assert_eq!(decls[2].1.home.as_deref(), Some(".config/glab-work"));
        assert_eq!(
            plan.writes,
            [PlannedWrite::Config(f.layout.control_config())]
        );
        let first = &plan.summary()[0];
        assert!(first.starts_with("found  claude → .claude "), "{first}");
        assert!(first.ends_with("(default profile) synced"));

        let report = apply(&plan, &f.registry, &f.layout, &ApplyOptions::default()).unwrap();
        assert_eq!(report.declared, ["claude", "gh", "glab"]);
        assert!(report.wire.is_none());
        let control = f.layout.load_control().unwrap();
        assert_eq!(control.defaults["claude"].sync, Some(true));
        assert_eq!(
            control.machines.len(),
            2,
            "the rest of the control config is kept"
        );
        // No context file and no wiring files in $HOME.
        assert!(!mise::config_path(&f.home).exists());
        assert!(!claude::settings_path(&f.home).exists());
        let again = super::plan(&f.home, &f.gitconfig, &folders, &f.registry, &f.layout).unwrap();
        assert!(again.is_empty());
    }

    #[test]
    fn value_parsers() {
        let dir = Path::new("/d");
        let home = Path::new("/h");
        let shell = |raw: &str| expand_shell_value(raw, dir, home);
        assert_eq!(shell("\"${PWD}/x\"").as_deref(), Some("/d/x"));
        assert_eq!(shell("~/x  # c").as_deref(), Some("/h/x"));
        assert_eq!(shell("'$PWD/x'").as_deref(), Some("$PWD/x"));
        assert_eq!(shell("$HOME/a b"), None);
        assert_eq!(shell("\"$(cat f)\""), None);
        assert_eq!(shell("`pwd`/x"), None);
        assert_eq!(parse_export("  export A=b"), Some(("A".into(), "b".into())));
        assert_eq!(parse_export("exported A=b"), None);
        assert_eq!(parse_export("A=b"), None);
        assert_eq!(parse_export("export 1A=b"), None);
        assert_eq!(
            expand_mise_value("{{config_root}}/x", dir, home).as_deref(),
            Some("/d/x")
        );
        assert_eq!(expand_mise_value("{{ cwd }}/x", dir, home), None);
        assert_eq!(expand_mise_value("{% if a %}x{% endif %}", dir, home), None);
        assert_eq!(
            home_from_value("{home}/config", "/d/aws/config"),
            Some("/d/aws".into())
        );
        assert_eq!(home_from_value("{home}/config", "/d/aws/other"), None);
        assert_eq!(home_from_value("{ctx}/x", "/d/x"), None);
        assert_eq!(gitdir_folder("gitdir/i:~/a/**", home), Some("/h/a".into()));
        assert_eq!(gitdir_folder("gitdir:~/a/*/", home), None);
        assert_eq!(gitdir_folder("onbranch:main", home), None);
    }
}
