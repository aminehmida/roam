//! `roam doctor --fix`: repair this machine, and say exactly what to run
//! on the others (DESIGN.md §15).
//!
//! Only safe, repeatable repairs are applied. It never runs a login, never
//! touches secrets and never changes sleep settings: those come back as
//! commands for the user.

use crate::checks::{Ctx, Doctor, FIX_COMMAND, LocalReport, MiseStatus, TransportProbe};
use crate::checks::{gitconfig_includes, has_mise_config};
use crate::runner::Cmd;
use crate::util::{age, first_line, ignore_file_covers, shell_word, tilde};
use crate::{Result, keys, table};
use roam_core::platform::SERVICE_LABEL;
use roam_core::state::Check;
use roam_core::{ContextKind, Layout};
use roam_profiles::{Registry, git, gitexclude};
use roam_reconcile::{Action, Plan};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// A command for the user to run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Step {
    pub machine: String,
    /// The exact command.
    pub command: String,
    /// What it repairs.
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FixFailure {
    pub what: String,
    pub error: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FixReport {
    /// What was repaired on this machine.
    pub done: Vec<String>,
    /// Repairs that were tried and failed.
    pub failed: Vec<FixFailure>,
    /// Commands to run on this machine: what roam will not do itself.
    pub manual: Vec<Step>,
    /// Commands to run on the other machines.
    pub remote: Vec<Step>,
    /// This machine's checks after the repairs, as stored in its state
    /// file.
    pub report: LocalReport,
}

/// The commands that repair what a machine reported about itself.
/// `include_doctor_fix`: whether failures `roam doctor --fix` repairs
/// become one step (other machines) or are left out (this machine, after
/// the repairs ran).
pub fn steps_for(
    machine: &str,
    checks: &BTreeMap<String, Check>,
    logins: &BTreeMap<String, bool>,
    home: &Path,
    include_doctor_fix: bool,
) -> Vec<Step> {
    let mut steps = Vec::new();
    let describe = |key: &str, check: &Check| -> String {
        let key = keys::parse(key);
        let mut text = table::label(key.name).to_string();
        if let Some(ctx) = key.context {
            text.push_str(&format!(" ({}", tilde(Path::new(ctx), home)));
            if let Some(tool) = key.tool {
                text.push_str(&format!(", {tool}"));
            }
            text.push(')');
        }
        if !check.detail.is_empty() {
            text.push_str(&format!(": {}", check.detail));
        }
        text
    };
    let mut by_doctor: Vec<String> = Vec::new();
    for (key, check) in checks.iter().filter(|(_, c)| !c.ok) {
        match check.fix.as_deref() {
            Some(FIX_COMMAND) => by_doctor.push(describe(key, check)),
            Some(fix) => steps.push(Step {
                machine: machine.to_string(),
                command: fix.to_string(),
                reason: describe(key, check),
            }),
            None => {}
        }
    }
    if include_doctor_fix && !by_doctor.is_empty() {
        steps.insert(
            0,
            Step {
                machine: machine.to_string(),
                command: FIX_COMMAND.to_string(),
                reason: by_doctor.join("; "),
            },
        );
    }
    for (key, _) in logins.iter().filter(|(_, ok)| !**ok) {
        let Some((ctx, tool)) = keys::parse_login(key) else {
            continue;
        };
        // A recorded reason (tool not installed, timeout) means a login
        // would not help.
        if checks.contains_key(&format!("{}:{key}", keys::LOGIN)) {
            continue;
        }
        steps.push(Step {
            machine: machine.to_string(),
            command: format!("cd {} && roam login {tool}", shell_word(Path::new(ctx))),
            reason: format!("{tool} login ({})", tilde(Path::new(ctx), home)),
        });
    }
    steps
}

/// The commands for every other machine, from their state files.
pub fn remote_steps(layout: &Layout, now: i64, stale_after_secs: i64) -> Result<Vec<Step>> {
    let me = layout.machine_name()?;
    let control = layout.load_control()?;
    let mut steps = Vec::new();
    for machine in control.machines.keys().filter(|m| Some(*m) != me.as_ref()) {
        match layout.load_machine_state(machine).ok().flatten() {
            Some(state) if now - state.updated <= stale_after_secs => steps.extend(steps_for(
                machine,
                &state.checks,
                &state.logins,
                &layout.home,
                true,
            )),
            Some(state) => steps.push(Step {
                machine: machine.clone(),
                command: "roam doctor".to_string(),
                reason: format!("last reported {} ago", age(now - state.updated)),
            }),
            None => steps.push(Step {
                machine: machine.clone(),
                command: "roam doctor".to_string(),
                reason: "no state file yet".to_string(),
            }),
        }
    }
    Ok(steps)
}

struct Log {
    done: Vec<String>,
    failed: Vec<FixFailure>,
}

impl Log {
    fn fail(&mut self, what: impl Into<String>, error: impl ToString) {
        self.failed.push(FixFailure {
            what: what.into(),
            error: first_line(&error.to_string()),
        });
    }
}

impl Doctor<'_> {
    /// Apply the safe repairs to this machine, run the checks again, store
    /// them, and list the commands left for the user here and elsewhere.
    pub fn fix(&self) -> Result<FixReport> {
        let machine = self.layout.require_machine_name()?;
        let registry = Registry::load(self.layout)?;
        let mut log = Log {
            done: Vec::new(),
            failed: Vec::new(),
        };
        let mut warnings = Vec::new();
        let contexts = self.contexts(&registry, &machine, &mut warnings);

        self.fix_service(&mut log);
        self.fix_ignores(&mut log);
        self.fix_git(&contexts, &mut log);
        self.fix_mise(&contexts, &mut log);
        self.fix_git_exclude(&contexts, &mut log);

        let report = self.run_and_save()?;
        let manual = steps_for(
            &machine,
            &report.checks,
            &report.logins,
            &self.layout.home,
            false,
        );
        let remote = remote_steps(self.layout, self.options.now, self.options.stale_after_secs)?;
        Ok(FixReport {
            done: log.done,
            failed: log.failed,
            manual,
            remote,
            report,
        })
    }

    fn fix_service(&self, log: &mut Log) {
        let status = match self.platform.service_status(SERVICE_LABEL) {
            Ok(status) => status,
            Err(e) => return log.fail("check the roam service", e),
        };
        if status.installed && status.running {
            return;
        }
        let what = if status.installed {
            "restarted the roam service"
        } else {
            "installed and started the roam service"
        };
        let installed = self.platform.install_service(
            SERVICE_LABEL,
            &self.options.roam_exe,
            &self.layout.daemon_log(),
        );
        match installed {
            Ok(()) => log.done.push(what.to_string()),
            Err(e) => log.fail("install the roam service", e),
        }
    }

    /// Write the ignore files of the folders the transport already has.
    /// Sharing, updating and removing folders stays with the reconciler.
    fn fix_ignores(&self, log: &mut Log) {
        let TransportProbe::Reachable { transport, .. } = &self.transport else {
            return;
        };
        let what = "write ignore files";
        let reconciled = match roam_reconcile::reconcile(
            self.layout,
            self.options.profiles.clone(),
            self.options.default_profiles.clone(),
            *transport,
            true,
        ) {
            Ok(reconciled) => reconciled,
            Err(e) => return log.fail(what, e),
        };
        let existing: BTreeSet<String> = match transport.folders() {
            Ok(folders) => folders.into_iter().map(|f| f.id).collect(),
            Err(e) => return log.fail(what, e),
        };
        let actions: Vec<Action> = reconciled
            .plan
            .actions
            .iter()
            .filter(|a| matches!(a, Action::SetIgnores { folder, .. } if existing.contains(folder)))
            .cloned()
            .collect();
        if actions.is_empty() {
            return;
        }
        let n = actions.len();
        let plan = Plan {
            actions,
            ..Plan::default()
        };
        match roam_reconcile::apply(&plan, &reconciled.desired, *transport) {
            Ok(()) => log.done.push(format!(
                "wrote {n} ignore file{}",
                if n == 1 { "" } else { "s" }
            )),
            Err(e) => log.fail(what, e),
        }
    }

    fn fix_git(&self, contexts: &[Ctx], log: &mut Log) {
        let home = &self.layout.home;
        let all: Vec<_> = contexts.iter().map(|c| c.context.clone()).collect();
        let includes = match git::includes(&all, self.layout) {
            Ok(includes) => includes,
            Err(e) => return log.fail("update roam's git config", e),
        };
        let managed = self.layout.managed_gitconfig();
        if includes.is_empty() && !managed.exists() {
            return;
        }
        match git::write_gitconfig(&managed, &includes) {
            Ok(true) => log.done.push(format!("updated {}", tilde(&managed, home))),
            Ok(false) => {}
            Err(e) => return log.fail("update roam's git config", e),
        }
        let user = &self.options.user_gitconfig;
        let text = std::fs::read_to_string(user).unwrap_or_default();
        if includes.is_empty() || gitconfig_includes(&text, &managed, home) {
            return;
        }
        match git::ensure_include(user, &managed) {
            Ok(true) => log.done.push(format!(
                "included roam's git config from {}",
                tilde(user, home)
            )),
            Ok(false) => {}
            Err(e) => log.fail(format!("add the include to {}", tilde(user, home)), e),
        }
    }

    /// Trust the mise configs of declared contexts, and only those, then
    /// install what is missing.
    fn fix_mise(&self, contexts: &[Ctx], log: &mut Log) {
        let home = &self.layout.home;
        for ctx in contexts {
            let root = ctx.context.root.as_path();
            if ctx.context.kind == ContextKind::Root || !has_mise_config(root) {
                continue;
            }
            let name = tilde(root, home);
            let mut status = self.mise_status(root);
            if let MiseStatus::Untrusted(paths) = &status {
                let mut trusted = true;
                for path in paths {
                    let (dir, args): (&Path, Vec<String>) = if path.is_file() {
                        (root, vec!["trust".into(), path.display().to_string()])
                    } else {
                        (path.as_path(), vec!["trust".into()])
                    };
                    let cmd = Cmd {
                        program: "mise".to_string(),
                        args,
                        env: BTreeMap::new(),
                        cwd: Some(dir.to_path_buf()),
                        timeout: self.options.check_timeout,
                    };
                    match self.runner.run(&cmd) {
                        Ok(out) if out.success() => {}
                        Ok(out) => {
                            trusted = false;
                            log.fail(format!("mise trust in {name}"), out.stderr);
                        }
                        Err(e) => {
                            trusted = false;
                            log.fail(format!("mise trust in {name}"), e);
                        }
                    }
                }
                if !trusted {
                    continue;
                }
                log.done.push(format!("trusted the mise config of {name}"));
                status = self.mise_status(root);
            }
            match status {
                MiseStatus::Missing(n) => {
                    let cmd =
                        Cmd::new("mise", &["install"], self.options.install_timeout).cwd(root);
                    match self.runner.run(&cmd) {
                        Ok(out) if out.success() => log.done.push(format!(
                            "installed {n} mise tool{} in {name}",
                            if n == 1 { "" } else { "s" }
                        )),
                        Ok(out) => log.fail(format!("mise install in {name}"), out.stderr),
                        Err(e) => log.fail(format!("mise install in {name}"), e),
                    }
                }
                MiseStatus::NotInstalled => return,
                MiseStatus::Ok | MiseStatus::Untrusted(_) | MiseStatus::Error(_) => {}
            }
        }
    }

    fn fix_git_exclude(&self, contexts: &[Ctx], log: &mut Log) {
        for ctx in contexts {
            let root = ctx.context.root.as_path();
            if ctx.context.kind != ContextKind::Repo {
                continue;
            }
            let Ok(Some(file)) = gitexclude::exclude_file(root) else {
                continue;
            };
            let text = std::fs::read_to_string(&file).unwrap_or_default();
            if ignore_file_covers(&text, ".roam") {
                continue;
            }
            let name = tilde(root, &self.layout.home);
            match gitexclude::ensure_excluded(root, gitexclude::DEFAULT_PATTERNS) {
                Ok(added) if added.is_empty() => {}
                Ok(added) => log.done.push(format!(
                    "added {} to .git/info/exclude in {name}",
                    added.join(", ")
                )),
                Err(e) => log.fail(format!("edit .git/info/exclude in {name}"), e),
            }
        }
    }
}
