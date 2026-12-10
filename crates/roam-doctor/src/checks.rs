//! The checks a machine runs on itself (DESIGN.md §15). Each one produces
//! a [`Check`] under a stable key ([`crate::keys`]); the results go into
//! this machine's state file so the other machines can show them.

use crate::Result;
use crate::keys;
use crate::runner::{Cmd, CommandRunner, RunError, split_command};
use crate::secrets;
use crate::util::{first_line, ignore_file_covers, parse_version, shell_word, strip_jsonc, tilde};
use roam_core::platform::{Platform, SERVICE_LABEL};
use roam_core::state::{Check, MachineState};
use roam_core::transport::Transport;
use roam_core::{Context, ContextKind, ControlConfig, Layout};
use roam_profiles::adapter::{Vars, expand};
use roam_profiles::{Overrides, Registry, Resolved, git, gitexclude};
use roam_reconcile::{Action, ProfileRules};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// What `--fix` does on the machine it runs on.
pub const FIX_COMMAND: &str = "roam doctor --fix";
/// Never run by roam: changing sleep settings is the user's call.
pub const SLEEP_FIX: &str = "sudo pmset -a sleep 0";
/// Claude Code deletes transcripts older than this unless
/// `cleanupPeriodDays` says otherwise.
pub const CLAUDE_DEFAULT_RETENTION_DAYS: u64 = 30;

/// The transport as the caller found it. Discovery (reading Syncthing's
/// config for the API key) is the caller's job.
pub enum TransportProbe<'a> {
    Reachable {
        transport: &'a dyn Transport,
        /// The transport's version, if the caller could ask for it.
        version: Option<String>,
    },
    Unreachable {
        reason: String,
    },
}

/// Everything the doctor needs to know about its surroundings, as explicit
/// values: it never reads the process environment.
#[derive(Debug, Clone)]
pub struct Options {
    /// Seconds since the Unix epoch.
    pub now: i64,
    /// The user's shell rc file (`~/.zshrc`). `None` skips the hook check.
    pub shell_rc: Option<PathBuf>,
    /// The user's git config, `~/.gitconfig`.
    pub user_gitconfig: PathBuf,
    /// The environment of the shell doctor was started from. `None` skips
    /// the `GIT_OPTIONAL_LOCKS` check.
    pub shell_env: Option<BTreeMap<String, String>>,
    /// VS Code's user `settings.json`, if the caller knows where it is.
    pub vscode_user_settings: Option<PathBuf>,
    /// The roam executable the service runs.
    pub roam_exe: PathBuf,
    /// The transport's name: the label of its table row, the key of its
    /// version, and what `Platform::starts_at_login` is asked about.
    pub transport_name: String,
    /// The command that makes the transport start now and at login.
    pub transport_start_hint: String,
    /// Timeout of one check command (`gh auth status`, `mise ls`, …).
    pub check_timeout: Duration,
    /// Timeout of `mise install` during `--fix`.
    pub install_timeout: Duration,
    /// A state file older than this shows its machine as unknown.
    pub stale_after_secs: i64,
    /// What the reconciler needs to render ignore files: the same values
    /// the daemon passes to `roam_reconcile::reconcile`.
    pub profiles: Vec<ProfileRules>,
    pub default_profiles: Vec<ProfileRules>,
}

impl Options {
    /// Defaults for a layout: `~/.gitconfig`, `roam` on `PATH`, Syncthing.
    pub fn new(layout: &Layout, now: i64) -> Options {
        Options {
            now,
            shell_rc: None,
            user_gitconfig: layout.home.join(".gitconfig"),
            shell_env: None,
            vscode_user_settings: None,
            roam_exe: PathBuf::from("roam"),
            transport_name: "syncthing".to_string(),
            transport_start_hint: "brew services start syncthing".to_string(),
            check_timeout: Duration::from_secs(10),
            install_timeout: Duration::from_secs(600),
            stale_after_secs: 7 * 86400,
            profiles: Vec::new(),
            default_profiles: Vec::new(),
        }
    }
}

pub struct Doctor<'a> {
    pub layout: &'a Layout,
    pub platform: &'a dyn Platform,
    pub runner: &'a dyn CommandRunner,
    pub transport: TransportProbe<'a>,
    pub options: Options,
}

/// What this machine found out about itself.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct LocalReport {
    pub machine: String,
    pub at: i64,
    pub checks: BTreeMap<String, Check>,
    /// `<context path>#<tool>` → whether the login check passed.
    pub logins: BTreeMap<String, bool>,
    pub versions: BTreeMap<String, String>,
    /// Things that kept a check from running (a broken context file, …).
    pub warnings: Vec<String>,
}

impl LocalReport {
    /// Put the results into a state file's fields. The rest of the state
    /// (handoff, folders) is left alone.
    pub fn apply_to(&self, state: &mut MachineState) {
        state.machine = self.machine.clone();
        state.updated = self.at;
        state.checks = self.checks.clone();
        state.logins = self.logins.clone();
        // Merged: the daemon records versions too, with the service's PATH,
        // and a doctor run over SSH may not find every tool.
        state
            .versions
            .extend(self.versions.iter().map(|(k, v)| (k.clone(), v.clone())));
    }

    /// No failing check and no missing login.
    pub fn healthy(&self) -> bool {
        self.checks.values().all(|c| c.ok) && self.logins.values().all(|ok| *ok)
    }

    fn pass(&mut self, key: impl Into<String>, detail: impl Into<String>) {
        self.set(key, true, detail, None);
    }

    fn fail(&mut self, key: impl Into<String>, detail: impl Into<String>, fix: Option<&str>) {
        self.set(key, false, detail, fix);
    }

    fn set(
        &mut self,
        key: impl Into<String>,
        ok: bool,
        detail: impl Into<String>,
        fix: Option<&str>,
    ) {
        self.checks.insert(
            key.into(),
            Check {
                ok,
                detail: detail.into(),
                fix: fix.map(str::to_string),
                unknown: false,
            },
        );
    }

    /// A check that could not run: shown as unknown, not as a failure.
    fn unknown(&mut self, key: impl Into<String>, detail: impl Into<String>, fix: Option<&str>) {
        let key = key.into();
        self.set(key.clone(), false, detail, fix);
        if let Some(check) = self.checks.get_mut(&key) {
            check.unknown = true;
        }
    }
}

/// One context on this machine, with what its tools resolve to.
pub(crate) struct Ctx {
    pub context: Context,
    pub resolved: Vec<Resolved>,
    /// The environment roam gives processes in the context.
    pub env: BTreeMap<String, String>,
}

impl Ctx {
    fn root(&self) -> &Path {
        &self.context.root
    }

    fn is_root(&self) -> bool {
        self.context.kind == ContextKind::Root
    }
}

/// What mise says about one context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MiseStatus {
    Ok,
    /// Config files (or their folders) mise does not trust.
    Untrusted(Vec<PathBuf>),
    /// Number of tools that are not installed.
    Missing(usize),
    NotInstalled,
    Error(String),
}

/// Whether a folder has a mise config of its own.
pub(crate) fn has_mise_config(root: &Path) -> bool {
    const FILES: &[&str] = &[
        "mise.toml",
        ".mise.toml",
        "mise.local.toml",
        ".mise.local.toml",
        ".config/mise.toml",
        ".config/mise/config.toml",
        "mise/config.toml",
        ".mise/config.toml",
        ".tool-versions",
    ];
    FILES.iter().any(|file| root.join(file).is_file())
        || std::fs::read_dir(root.join(".config/mise/conf.d")).is_ok_and(|dir| {
            dir.filter_map(|e| e.ok())
                .any(|e| e.path().extension().is_some_and(|ext| ext == "toml"))
        })
}

fn read_optional(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

/// Whether a git config text includes `managed` from an `[include]`
/// section. (`roam_profiles::git` has the same test, but private.)
pub(crate) fn gitconfig_includes(text: &str, managed: &Path, home: &Path) -> bool {
    let mut in_include = false;
    for line in text.lines() {
        let line = line.trim();
        if let Some(section) = line.strip_prefix('[') {
            in_include = section
                .trim_start()
                .to_ascii_lowercase()
                .starts_with("include]");
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if !in_include || !key.trim().eq_ignore_ascii_case("path") {
            continue;
        }
        let value = git_value(value);
        let path = match value.strip_prefix("~/") {
            Some(rest) => home.join(rest),
            None => PathBuf::from(&value),
        };
        if path == managed {
            return true;
        }
    }
    false
}

/// A git config value without quotes, escapes and a trailing comment.
fn git_value(raw: &str) -> String {
    let mut out = String::new();
    let mut quoted = false;
    let mut chars = raw.trim().chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => quoted = !quoted,
            '\\' => out.extend(chars.next()),
            '#' | ';' if !quoted => break,
            _ => out.push(c),
        }
    }
    out.trim().to_string()
}

/// Whether a git identity file sets `user.name` and `user.email`.
fn git_identity(text: &str) -> (bool, bool) {
    let (mut name, mut email) = (false, false);
    let mut in_user = false;
    for line in text.lines() {
        let line = line.trim();
        if let Some(section) = line.strip_prefix('[') {
            in_user = section
                .trim_start()
                .to_ascii_lowercase()
                .starts_with("user]");
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if !in_user || git_value(value).is_empty() {
            continue;
        }
        match key.trim().to_ascii_lowercase().as_str() {
            "name" => name = true,
            "email" => email = true,
            _ => {}
        }
    }
    (name, email)
}

fn under(path: &Path, root: &Path) -> bool {
    if path.starts_with(root) {
        return true;
    }
    match (path.canonicalize(), root.canonicalize()) {
        (Ok(path), Ok(root)) => path.starts_with(root),
        _ => false,
    }
}

impl<'a> Doctor<'a> {
    pub fn new(
        layout: &'a Layout,
        platform: &'a dyn Platform,
        runner: &'a dyn CommandRunner,
        transport: TransportProbe<'a>,
        options: Options,
    ) -> Doctor<'a> {
        Doctor {
            layout,
            platform,
            runner,
            transport,
            options,
        }
    }

    /// Run every local check. Writes nothing.
    pub fn run_local(&self) -> Result<LocalReport> {
        let machine = self.layout.require_machine_name()?;
        let control = self.layout.load_control()?;
        let registry = Registry::load(self.layout)?;
        let mut report = LocalReport {
            machine: machine.clone(),
            at: self.options.now,
            ..LocalReport::default()
        };
        for problem in &registry.problems {
            report
                .warnings
                .push(format!("{}: {}", problem.path.display(), problem.message));
        }
        report
            .versions
            .insert("roam".to_string(), env!("CARGO_PKG_VERSION").to_string());

        self.check_transport(&machine, &control, &mut report);
        self.check_platform(&mut report);
        self.check_shell(&mut report);

        let contexts = self.contexts(&registry, &machine, &mut report.warnings);
        self.check_git(&contexts, &mut report);
        self.check_mise(&contexts, &mut report);
        self.check_agent_versions(&registry, &mut report);
        for ctx in &contexts {
            self.check_logins(ctx, &registry, &machine, &mut report);
            self.check_profiles(ctx, &registry, &mut report);
            if !ctx.is_root() {
                self.check_git_exclude(ctx, &mut report);
                self.check_leaks(ctx, &mut report);
                self.check_autofetch(
                    &ctx.root().join(".vscode/settings.json"),
                    keys::scoped(keys::AUTOFETCH, ctx.root(), None),
                    &mut report,
                );
            }
        }
        self.check_sync(&mut report);
        self.check_conflicts(&mut report);
        Ok(report)
    }

    /// Run every local check and store the results in this machine's state
    /// file, keeping its other fields.
    pub fn run_and_save(&self) -> Result<LocalReport> {
        let report = self.run_local()?;
        self.save(&report)?;
        Ok(report)
    }

    pub(crate) fn save(&self, report: &LocalReport) -> Result<()> {
        // A damaged state file is replaced: this machine owns it.
        let mut state = self
            .layout
            .load_machine_state(&report.machine)
            .ok()
            .flatten()
            .unwrap_or_default();
        report.apply_to(&mut state);
        self.layout.save_machine_state(&state)?;
        Ok(())
    }

    /// The contexts on this machine: the root context, then every
    /// registered context whose folder is here.
    pub(crate) fn contexts(
        &self,
        registry: &Registry,
        machine: &str,
        warnings: &mut Vec<String>,
    ) -> Vec<Ctx> {
        let mut found = Vec::new();
        match self.layout.root_context() {
            Ok(root) => found.push(root),
            Err(e) => warnings.push(e.to_string()),
        }
        match roam_reconcile::registry::entries(self.layout) {
            Ok(entries) => {
                for entry in entries {
                    match Context::load(&entry.path) {
                        Ok(Some(ctx)) => found.push(ctx),
                        Ok(None) => {}
                        Err(e) => warnings.push(e.to_string()),
                    }
                }
            }
            Err(e) => warnings.push(format!("context registry: {e}")),
        }
        let overrides = Overrides::default();
        let mut out = Vec::new();
        for context in found {
            let loaded = self.layout.chain(&context.root).and_then(|chain| {
                let resolved =
                    roam_profiles::resolve::resolve_all(&chain, registry, &overrides, self.layout)?;
                let env = roam_profiles::env::environment_for_chain(
                    &context.root,
                    &chain,
                    registry,
                    &overrides,
                    self.layout,
                    Some(machine),
                )?;
                Ok((resolved, env.for_child().vars()))
            });
            match loaded {
                Ok((resolved, env)) => out.push(Ctx {
                    context,
                    resolved,
                    env,
                }),
                Err(e) => warnings.push(format!("{}: {e}", context.root.display())),
            }
        }
        out
    }

    fn check_transport(&self, machine: &str, control: &ControlConfig, report: &mut LocalReport) {
        let name = &self.options.transport_name;
        let start = Some(self.options.transport_start_hint.as_str());
        match &self.transport {
            TransportProbe::Unreachable { reason } => {
                report.fail(
                    keys::TRANSPORT,
                    format!("not reachable: {}", first_line(reason)),
                    start,
                );
            }
            TransportProbe::Reachable { transport, version } => match transport.device_id() {
                Err(e) => {
                    let detail = format!("not reachable: {}", first_line(&e.to_string()));
                    report.fail(keys::TRANSPORT, detail, start);
                }
                Ok(device) => {
                    if let Some(version) = version {
                        let version = parse_version(version).unwrap_or_else(|| version.clone());
                        report.versions.insert(name.clone(), version);
                    }
                    match control.machines.get(machine) {
                        Some(entry) if entry.syncthing != device => report.fail(
                            keys::TRANSPORT,
                            format!("device ID differs from the one roam.toml has for {machine}"),
                            None,
                        ),
                        Some(_) => report.pass(keys::TRANSPORT, "running"),
                        None => report.fail(
                            keys::TRANSPORT,
                            format!("{machine} is not in roam.toml"),
                            Some("roam setup"),
                        ),
                    }
                }
            },
        }
    }

    /// Transport at login, idle sleep, roam's own service.
    fn check_platform(&self, report: &mut LocalReport) {
        let name = &self.options.transport_name;
        match self.platform.starts_at_login(name) {
            Ok(Some(true)) => report.pass(keys::TRANSPORT_LOGIN, "starts at login"),
            Ok(Some(false)) => report.fail(
                keys::TRANSPORT_LOGIN,
                "doesn't start at login",
                Some(&self.options.transport_start_hint),
            ),
            Ok(None) => report.pass(keys::TRANSPORT_LOGIN, "login start unknown"),
            Err(e) => report.warnings.push(format!("{name} at login: {e}")),
        }

        let has_battery = matches!(self.platform.battery(), Ok(Some(_)));
        match self.platform.idle_sleep_minutes() {
            Ok(Some(0)) => report.pass(keys::SLEEP, "never sleeps when idle"),
            // A laptop is expected to sleep: it hands off first (§11).
            Ok(Some(n)) if has_battery => {
                report.pass(keys::SLEEP, format!("sleeps after {n} min idle (laptop)"))
            }
            Ok(Some(n)) => report.fail(
                keys::SLEEP,
                format!("sleeps after {n} min idle"),
                Some(SLEEP_FIX),
            ),
            Ok(None) => report.pass(keys::SLEEP, "idle sleep unknown"),
            Err(e) => report.warnings.push(format!("idle sleep: {e}")),
        }

        match self.platform.service_status(SERVICE_LABEL) {
            Ok(status) if status.installed && status.running => {
                let detail = if status.starts_at_login {
                    "running, starts at login"
                } else {
                    "running"
                };
                report.pass(keys::SERVICE, detail);
            }
            Ok(status) if status.installed => {
                report.fail(keys::SERVICE, "installed, not running", Some(FIX_COMMAND))
            }
            Ok(_) => report.fail(keys::SERVICE, "not installed", Some(FIX_COMMAND)),
            Err(e) => report.warnings.push(format!("roam service: {e}")),
        }
    }

    /// Shell hook, `GIT_OPTIONAL_LOCKS`, the user's IDE settings.
    fn check_shell(&self, report: &mut LocalReport) {
        let home = &self.layout.home;
        let mut hooked = false;
        if let Some(rc) = &self.options.shell_rc {
            let present = read_optional(rc).is_some_and(|text| {
                text.lines()
                    .map(str::trim)
                    .any(|l| !l.starts_with('#') && l.contains("roam hook"))
            });
            hooked = present;
            if present {
                report.pass(keys::SHELL_HOOK, format!("in {}", tilde(rc, home)));
            } else {
                let name = rc.file_name().unwrap_or_default().to_string_lossy();
                let line = if name.ends_with(".fish") {
                    "roam hook fish | source".to_string()
                } else if name.contains("bash") {
                    r#"eval "$(roam hook bash)""#.to_string()
                } else {
                    r#"eval "$(roam hook zsh)""#.to_string()
                };
                let fix = format!("echo '{line}' >> {}", tilde(rc, home));
                report.fail(
                    keys::SHELL_HOOK,
                    format!("not in {}", tilde(rc, home)),
                    Some(&fix),
                );
            }
        }
        if let Some(env) = &self.options.shell_env {
            if env.get("GIT_OPTIONAL_LOCKS").map(String::as_str) == Some("0") {
                report.pass(keys::GIT_OPTIONAL_LOCKS, "set to 0");
            } else if hooked {
                report.pass(
                    keys::GIT_OPTIONAL_LOCKS,
                    "set by the shell hook in synced folders",
                );
            } else {
                let fix = match &self.options.shell_rc {
                    Some(rc) if rc.to_string_lossy().ends_with(".fish") => {
                        format!("echo 'set -gx GIT_OPTIONAL_LOCKS 0' >> {}", tilde(rc, home))
                    }
                    Some(rc) => {
                        format!("echo 'export GIT_OPTIONAL_LOCKS=0' >> {}", tilde(rc, home))
                    }
                    None => "export GIT_OPTIONAL_LOCKS=0".to_string(),
                };
                report.fail(
                    keys::GIT_OPTIONAL_LOCKS,
                    "not set: git status rewrites .git/index in synced repos",
                    Some(&fix),
                );
            }
        }
        if let Some(settings) = &self.options.vscode_user_settings {
            self.check_autofetch(settings, keys::AUTOFETCH.to_string(), report);
        }
    }

    /// VS Code `git.autofetch` in one settings file. No file, no check.
    fn check_autofetch(&self, settings: &Path, key: String, report: &mut LocalReport) {
        let Some(text) = read_optional(settings) else {
            return;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&strip_jsonc(&text)) else {
            return;
        };
        let on = match value.get("git.autofetch") {
            Some(serde_json::Value::Bool(on)) => *on,
            Some(serde_json::Value::String(mode)) => mode == "all",
            _ => false,
        };
        if on {
            report.fail(
                key,
                format!(
                    "VS Code git.autofetch is on in {}: set it to false",
                    tilde(settings, &self.layout.home)
                ),
                None,
            );
        } else {
            report.pass(key, "VS Code git.autofetch is off");
        }
    }

    /// The managed gitconfig, its include, and each identity file.
    fn check_git(&self, contexts: &[Ctx], report: &mut LocalReport) {
        let all: Vec<Context> = contexts.iter().map(|c| c.context.clone()).collect();
        let includes = match git::includes(&all, self.layout) {
            Ok(includes) => includes,
            Err(e) => {
                report.fail(keys::GIT_INCLUDE, first_line(&e.to_string()), None);
                return;
            }
        };
        let managed = self.layout.managed_gitconfig();
        let current = read_optional(&managed);
        let rendered = git::render_gitconfig(&includes);
        let up_to_date = current.as_deref() == Some(rendered.as_str());
        // Without an identity the include isn't needed (fix adds it only
        // then), and a managed file with no blocks is what the daemon writes.
        if includes.is_empty() && (current.is_none() || up_to_date) {
            report.pass(keys::GIT_INCLUDE, "no context sets a git identity");
        } else {
            let user = read_optional(&self.options.user_gitconfig).unwrap_or_default();
            let user_file = tilde(&self.options.user_gitconfig, &self.layout.home);
            if !up_to_date {
                report.fail(
                    keys::GIT_INCLUDE,
                    "the managed git config is out of date",
                    Some(FIX_COMMAND),
                );
            } else if !gitconfig_includes(&user, &managed, &self.layout.home) {
                report.fail(
                    keys::GIT_INCLUDE,
                    format!("{user_file} doesn't include roam's git config"),
                    Some(FIX_COMMAND),
                );
            } else {
                report.pass(keys::GIT_INCLUDE, format!("included from {user_file}"));
            }
        }
        for include in &includes {
            let key = keys::scoped(keys::GIT_IDENTITY, &include.context, None);
            let file = shell_word(&include.identity);
            match read_optional(&include.identity).map(|text| git_identity(&text)) {
                Some((true, true)) => report.pass(key, ""),
                Some((true, false)) => report.fail(
                    key,
                    "no user.email",
                    Some(&format!("git config -f {file} user.email <email>")),
                ),
                Some((false, _)) => report.fail(
                    key,
                    "no user.name",
                    Some(&format!("git config -f {file} user.name <name>")),
                ),
                None => report.fail(
                    key,
                    "no identity file",
                    Some(&format!("git config -f {file} user.email <email>")),
                ),
            }
        }
    }

    fn check_git_exclude(&self, ctx: &Ctx, report: &mut LocalReport) {
        if ctx.context.kind != ContextKind::Repo {
            return;
        }
        let Ok(Some(file)) = gitexclude::exclude_file(ctx.root()) else {
            return;
        };
        let key = keys::scoped(keys::GIT_EXCLUDE, ctx.root(), None);
        let text = read_optional(&file).unwrap_or_default();
        if ignore_file_covers(&text, ".roam") {
            report.pass(key, "");
        } else {
            report.fail(key, ".roam/ is not in .git/info/exclude", Some(FIX_COMMAND));
        }
    }

    pub(crate) fn mise_version(&self) -> std::result::Result<String, RunError> {
        let out = self.runner.run(&Cmd::new(
            "mise",
            &["--version"],
            self.options.check_timeout,
        ))?;
        Ok(parse_version(&out.stdout).unwrap_or_else(|| first_line(&out.stdout)))
    }

    /// Ask mise about one context: trusted, then installed.
    pub(crate) fn mise_status(&self, root: &Path) -> MiseStatus {
        let timeout = self.options.check_timeout;
        let fail = |e: RunError| match e {
            RunError::NotFound => MiseStatus::NotInstalled,
            other => MiseStatus::Error(other.to_string()),
        };
        // Prints `<path>: trusted|untrusted` for the directory and its
        // parents. Parents are the user's own business.
        let show = match self
            .runner
            .run(&Cmd::new("mise", &["trust", "--show"], timeout).cwd(root))
        {
            Ok(out) => out,
            Err(e) => return fail(e),
        };
        let untrusted: Vec<PathBuf> = show
            .stdout
            .lines()
            .filter_map(|line| line.trim().rsplit_once(": "))
            .filter(|(_, status)| *status == "untrusted")
            .map(|(path, _)| match path.strip_prefix("~/") {
                Some(rest) => self.layout.home.join(rest),
                None => PathBuf::from(path),
            })
            .filter(|path| under(path, root))
            .collect();
        if !untrusted.is_empty() {
            return MiseStatus::Untrusted(untrusted);
        }
        let ls = match self
            .runner
            .run(&Cmd::new("mise", &["ls", "--current", "--missing", "--json"], timeout).cwd(root))
        {
            Ok(out) => out,
            Err(e) => return fail(e),
        };
        if ls.stderr.contains("not trusted") {
            return MiseStatus::Untrusted(vec![root.to_path_buf()]);
        }
        if !ls.success() {
            return MiseStatus::Error(first_line(&ls.stderr));
        }
        let missing = match serde_json::from_str::<serde_json::Value>(&ls.stdout) {
            Ok(serde_json::Value::Object(tools)) => tools
                .values()
                .filter_map(|versions| versions.as_array())
                .flatten()
                .filter(|v| v.get("installed").and_then(|i| i.as_bool()) != Some(true))
                .count(),
            _ => ls.stdout.lines().filter(|l| !l.trim().is_empty()).count(),
        };
        if missing == 0 {
            MiseStatus::Ok
        } else {
            MiseStatus::Missing(missing)
        }
    }

    fn check_mise(&self, contexts: &[Ctx], report: &mut LocalReport) {
        let with_config: Vec<&Ctx> = contexts
            .iter()
            .filter(|c| !c.is_root() && has_mise_config(c.root()))
            .collect();
        match self.mise_version() {
            Ok(version) => {
                report.versions.insert("mise".to_string(), version);
                report.pass(keys::MISE, "installed");
            }
            Err(RunError::NotFound) if with_config.is_empty() => {
                report.pass(keys::MISE, "not installed (no context needs it)");
                return;
            }
            Err(RunError::NotFound) => {
                report.fail(keys::MISE, "not installed", Some("brew install mise"));
                return;
            }
            Err(e) => {
                report.fail(keys::MISE, format!("mise --version: {e}"), None);
                return;
            }
        }
        for ctx in with_config {
            let trust = keys::scoped(keys::MISE_TRUST, ctx.root(), None);
            let tools = keys::scoped(keys::MISE_TOOLS, ctx.root(), None);
            match self.mise_status(ctx.root()) {
                MiseStatus::Ok => {
                    report.pass(trust, "");
                    report.pass(tools, "");
                }
                MiseStatus::Untrusted(_) => report.fail(trust, "untrusted", Some(FIX_COMMAND)),
                MiseStatus::Missing(n) => {
                    report.pass(trust, "");
                    report.fail(tools, format!("{n} missing"), Some(FIX_COMMAND));
                }
                MiseStatus::NotInstalled => {}
                MiseStatus::Error(e) => report.fail(tools, e, None),
            }
        }
    }

    /// `<binary> --version` of every agent CLI (an adapter with sessions).
    fn check_agent_versions(&self, registry: &Registry, report: &mut LocalReport) {
        for (adapter, _) in registry.iter() {
            if adapter.sessions.is_none() {
                continue;
            }
            let cmd = Cmd::new(adapter.binary(), &["--version"], self.options.check_timeout);
            if let Ok(out) = self.runner.run(&cmd)
                && out.success()
                && let Some(version) = parse_version(&out.stdout)
            {
                report.versions.insert(adapter.name.clone(), version);
            }
        }
    }

    /// The profile folder of a tool the context declares: its own, a named
    /// one, or the tool's normal config for a root declaration.
    fn profile_home(&self, ctx: &Ctx, tool: &str, registry: &Registry) -> Option<PathBuf> {
        ctx.resolved
            .iter()
            .find(|r| r.tool == tool)
            .and_then(|r| r.home.clone())
            .or_else(|| registry.get(tool)?.default_home(&self.layout.home))
    }

    /// Run each declared tool's `check` command with the context's
    /// environment. Never runs a login.
    fn check_logins(
        &self,
        ctx: &Ctx,
        registry: &Registry,
        machine: &str,
        report: &mut LocalReport,
    ) {
        for tool in ctx.context.config.tools.keys() {
            let Some(adapter) = registry.get(tool) else {
                continue;
            };
            let Some(template) = &adapter.check else {
                continue;
            };
            let home = self
                .profile_home(ctx, tool, registry)
                .unwrap_or_else(|| self.layout.home.clone());
            let vars = Vars {
                home: &home,
                ctx: ctx.root(),
                machine: Some(machine),
            };
            let login_key = keys::login(ctx.root(), tool);
            let why_key = keys::scoped(keys::LOGIN, ctx.root(), Some(tool));
            let words = match expand(template, &vars) {
                Ok(line) => split_command(&line),
                Err(e) => {
                    report.warnings.push(format!("{tool} check: {e}"));
                    continue;
                }
            };
            let Some((program, args)) = words.split_first() else {
                continue;
            };
            let cmd = Cmd {
                program: program.clone(),
                args: args.to_vec(),
                env: ctx.env.clone(),
                cwd: Some(ctx.root().to_path_buf()),
                timeout: self.options.check_timeout,
            };
            let ok = match self.runner.run(&cmd) {
                Ok(out) if out.success() => true,
                // Over SSH the login keychain is locked, and a tool that
                // keeps its login there (Claude Code) reads as logged out.
                Ok(_) if self.platform.credential_store_locked().unwrap_or(false) => {
                    // Found on a real machine: over SSH every login read ❌
                    // and counted as a problem.
                    report.unknown(
                        why_key,
                        "can't tell over SSH: the login keychain is locked",
                        Some("security unlock-keychain, then roam doctor"),
                    );
                    false
                }
                Ok(_) => false,
                Err(RunError::NotFound) => {
                    report.fail(why_key, format!("{program} is not installed"), None);
                    false
                }
                Err(e) => {
                    report.fail(why_key, format!("`{}` {e}", cmd.display()), None);
                    false
                }
            };
            report.logins.insert(login_key, ok);
        }
    }

    /// Plain-text secrets and agent retention, per declared tool.
    fn check_profiles(&self, ctx: &Ctx, registry: &Registry, report: &mut LocalReport) {
        for tool in ctx.context.config.tools.keys() {
            let Some(adapter) = registry.get(tool) else {
                continue;
            };
            let Some(home) = self.profile_home(ctx, tool, registry) else {
                continue;
            };
            if !home.is_dir() {
                continue;
            }
            let key = keys::scoped(keys::SECRETS, ctx.root(), Some(tool));
            let findings = secrets::scan_profile(&home, adapter);
            if findings.is_empty() {
                report.pass(key, "");
            } else {
                let mut parts: Vec<String> =
                    findings.iter().take(3).map(|f| f.describe()).collect();
                if findings.len() > 3 {
                    parts.push(format!("{} more", findings.len() - 3));
                }
                report.fail(key, parts.join(", "), None);
            }

            if tool == roam_profiles::claude::TOOL {
                let days = read_optional(&home.join("settings.json"))
                    .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                    .and_then(|v| v.get("cleanupPeriodDays").and_then(|d| d.as_u64()));
                let detail = match days {
                    Some(days) => format!("{days}d"),
                    None => format!("{CLAUDE_DEFAULT_RETENTION_DAYS}d (default)"),
                };
                report.pass(
                    keys::scoped(keys::RETENTION, ctx.root(), Some(tool)),
                    detail,
                );
            }
        }
    }

    /// `.roam/` ending up in a Docker build context or an npm package.
    fn check_leaks(&self, ctx: &Ctx, report: &mut LocalReport) {
        let root = ctx.root();
        if !root.join(roam_core::paths::ROAM_DIR).is_dir() {
            return;
        }
        let has_dockerfile = std::fs::read_dir(root).is_ok_and(|dir| {
            dir.filter_map(|e| e.ok()).any(|e| {
                let name = e.file_name().to_string_lossy().to_ascii_lowercase();
                name == "dockerfile"
                    || name == "containerfile"
                    || name.starts_with("dockerfile.")
                    || name.ends_with(".dockerfile")
            })
        });
        if has_dockerfile {
            let key = keys::scoped(keys::LEAK_DOCKER, root, None);
            let ignore = root.join(".dockerignore");
            if read_optional(&ignore).is_some_and(|t| ignore_file_covers(&t, ".roam")) {
                report.pass(key, "");
            } else {
                report.fail(
                    key,
                    "a Docker build here would include .roam/",
                    Some(&format!("echo .roam/ >> {}", shell_word(&ignore))),
                );
            }
        }

        let Some(package) = read_optional(&root.join("package.json"))
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        else {
            return;
        };
        let key = keys::scoped(keys::LEAK_NPM, root, None);
        if package.get("private").and_then(|p| p.as_bool()) == Some(true) {
            report.pass(key, "private package");
            return;
        }
        let npmignore = root.join(".npmignore");
        match package.get("files").and_then(|f| f.as_array()) {
            Some(files) => {
                let includes_roam = files.iter().filter_map(|f| f.as_str()).any(|f| {
                    let f = f.trim_start_matches("./").trim_end_matches('/');
                    matches!(f, "" | "." | "*" | "**" | ".*" | ".roam") || f.starts_with(".roam/")
                });
                if includes_roam {
                    report.fail(key, "package.json `files` includes .roam/", None);
                } else {
                    report.pass(key, "");
                }
            }
            None => match read_optional(&npmignore) {
                Some(text) if ignore_file_covers(&text, ".roam") => report.pass(key, ""),
                Some(_) => report.fail(
                    key,
                    "npm publish would include .roam/",
                    Some(&format!("echo .roam/ >> {}", shell_word(&npmignore))),
                ),
                // Creating a .npmignore would make npm stop reading
                // .gitignore, so there is no command to offer.
                None => report.fail(
                    key,
                    "npm publish would include .roam/: add a `files` list to package.json",
                    None,
                ),
            },
        }
    }

    /// Ignore files and folders against the reconciler's dry run.
    fn check_sync(&self, report: &mut LocalReport) {
        let TransportProbe::Reachable { transport, .. } = &self.transport else {
            return;
        };
        let reconciled = roam_reconcile::reconcile(
            self.layout,
            self.options.profiles.clone(),
            self.options.default_profiles.clone(),
            *transport,
            true,
        );
        let reconciled = match reconciled {
            Ok(reconciled) => reconciled,
            Err(e) => {
                report.fail(keys::IGNORES, first_line(&e.to_string()), None);
                return;
            }
        };
        report.warnings.extend(reconciled.desired.warnings.clone());
        report.warnings.extend(reconciled.plan.warnings.clone());
        let (ignores, others): (Vec<&Action>, Vec<&Action>) = reconciled
            .plan
            .actions
            .iter()
            .partition(|a| matches!(a, Action::SetIgnores { .. }));
        if ignores.is_empty() {
            report.pass(keys::IGNORES, "");
        } else {
            let n = ignores.len();
            report.fail(
                keys::IGNORES,
                format!(
                    "{n} ignore file{} out of date",
                    if n == 1 { "" } else { "s" }
                ),
                Some(FIX_COMMAND),
            );
        }
        let mut pending: Vec<String> = others.iter().map(|a| a.to_string()).collect();
        pending.extend(
            reconciled
                .plan
                .skipped
                .iter()
                .map(|s| format!("{}: {}", tilde(&s.path, &self.layout.home), s.reason)),
        );
        if pending.is_empty() {
            report.pass(keys::FOLDERS, "");
        } else {
            let more = pending.len().saturating_sub(2);
            let mut detail = pending
                .iter()
                .take(2)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ");
            if more > 0 {
                detail.push_str(&format!(", {more} more"));
            }
            // The daemon's reconciler applies these; doctor only reports.
            report.fail(keys::FOLDERS, format!("pending: {detail}"), None);
        }
    }

    fn check_conflicts(&self, report: &mut LocalReport) {
        let store = roam_conflicts::Store::at(self.layout.conflicts_dir());
        match store.pending() {
            Ok(pending) if pending.is_empty() => report.pass(keys::CONFLICTS, ""),
            Ok(pending) => report.fail(
                keys::CONFLICTS,
                format!("{} pending", pending.len()),
                Some("roam conflicts"),
            ),
            Err(e) => report.warnings.push(format!("conflicts: {e}")),
        }
    }
}
