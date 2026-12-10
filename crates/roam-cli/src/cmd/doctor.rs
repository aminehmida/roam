//! `roam doctor [--fix] [--json]`.
//!
//! Where roam has no background service (anything but macOS for now), the
//! service and Syncthing-at-login rows say "not supported on this OS"
//! instead of failing, and `--fix` doesn't report the service install it
//! can't do.

use crate::args::Args;
use crate::os;
use crate::util::{self, Result, fail, now};
use roam_core::Layout;
use roam_core::state::Check;
use roam_doctor::{Cmd, CommandRunner, Output, RunError};
use roam_doctor::{Doctor, Options, RenderOptions, SystemRunner, Table, TransportProbe};
use roam_doctor::{FixReport, LocalReport, keys};
use std::io::IsTerminal;

/// Runs the checks' commands with the `PATH` the service gets, so that a
/// doctor run over SSH (where `PATH` is often `/usr/bin:/bin:…`) finds the
/// same mise, git and agent CLIs as the daemon does.
struct WithPath {
    path: String,
}

impl WithPath {
    fn new(layout: &Layout) -> WithPath {
        let current = std::env::var("PATH").ok();
        WithPath {
            path: os::service_path(current.as_deref(), &layout.home, &|dir| dir.is_dir()),
        }
    }

    fn with_path(&self, cmd: &Cmd) -> Cmd {
        let mut cmd = cmd.clone();
        cmd.env
            .entry("PATH".to_string())
            .or_insert_with(|| self.path.clone());
        cmd
    }
}

impl CommandRunner for WithPath {
    fn run(&self, cmd: &Cmd) -> std::result::Result<Output, RunError> {
        SystemRunner.run(&self.with_path(cmd))
    }
}

pub fn doctor(mut args: Args) -> Result {
    let fix = args.flag(&["--fix"]);
    let json = args.flag(&["--json"]);
    args.finish()?;
    let layout = util::layout()?;
    let platform = super::daemon::platform(&layout);
    let runner = WithPath::new(&layout);
    let syncthing = roam_syncthing::Syncthing::discover();
    let probe = match &syncthing {
        Ok(s) => match s.ping() {
            Ok(()) => TransportProbe::Reachable {
                transport: s,
                version: s.version().ok(),
            },
            Err(e) => TransportProbe::Unreachable {
                reason: e.to_string(),
            },
        },
        Err(e) => TransportProbe::Unreachable {
            reason: e.to_string(),
        },
    };
    let registry = roam_profiles::Registry::load(&layout)?;
    // The same profile rules the daemon passes to the reconciler.
    let set = roam_daemon::profiles::profile_set(&layout, &registry);
    let mut options = Options::new(&layout, now());
    let shell = std::env::var("SHELL").unwrap_or_default();
    options.shell_rc = match shell.rsplit('/').next() {
        Some("zsh") => Some(layout.home.join(".zshrc")),
        Some("bash") => Some(layout.home.join(".bashrc")),
        Some("fish") => Some(layout.home.join(".config/fish/config.fish")),
        _ => None,
    };
    options.shell_env = Some(std::env::vars().collect());
    options.vscode_user_settings = Some(os::vscode_user_settings(&layout.home, os::MACOS));
    options.transport_start_hint =
        os::syncthing_start_hint(os::MACOS, os::syncthing_app(&layout.home)).to_string();
    options.roam_exe = util::roam_exe();
    options.profiles = set.profiles;
    options.default_profiles = set.default_profiles;
    let stale = options.stale_after_secs;
    let doctor = Doctor::new(&layout, platform.as_ref(), &runner, probe, options);

    // Where roam has no service, its rows say so instead of failing.
    let service = os::service_supported(&layout);
    let fixed = if fix {
        let mut fixed = doctor.fix()?;
        if !service {
            without_service(&mut fixed, &layout.home);
            save(&layout, &fixed.report)?;
        }
        Some(fixed)
    } else if service {
        doctor.run_and_save()?;
        None
    } else {
        let mut report = doctor.run_local()?;
        mark_unsupported(&mut report);
        save(&layout, &report)?;
        None
    };
    let table = Table::load(&layout, "syncthing", now(), stale)?;
    if json {
        let value = serde_json::json!({ "table": table, "fix": fixed });
        say!(
            "{}",
            serde_json::to_string_pretty(&value).map_err(|e| fail(e.to_string()))?
        );
    } else {
        if let Some(report) = &fixed {
            for done in &report.done {
                say!("✓ {done}");
            }
            for failed in &report.failed {
                say!("✗ {}: {}", failed.what, failed.error);
            }
        }
        print!(
            "{}",
            table.render(&RenderOptions {
                color: std::io::stdout().is_terminal(),
                emoji: crate::glyphs::enabled(),
            })
        );
        if let Some(report) = &fixed {
            for step in &report.manual {
                say!("→ run: {}  ({})", step.command, step.reason);
            }
            for step in &report.remote {
                say!("→ on {}: {}  ({})", step.machine, step.command, step.reason);
            }
        }
    }
    if table.problems() > 0 {
        Err(fail(""))
    } else {
        Ok(())
    }
}

/// The rows of what this system can't do: passing, saying so, no fix.
fn mark_unsupported(report: &mut LocalReport) {
    for key in [keys::SERVICE, keys::TRANSPORT_LOGIN] {
        report.checks.insert(
            key.to_string(),
            Check {
                ok: true,
                detail: os::NOT_SUPPORTED.to_string(),
                fix: None,
                unknown: false,
            },
        );
    }
}

/// `--fix` where there is no service: the failed install is not a failure
/// to report, and the steps left are worked out again without it.
fn without_service(fixed: &mut FixReport, home: &std::path::Path) {
    fixed.failed.retain(|f| !f.what.contains("roam service"));
    mark_unsupported(&mut fixed.report);
    fixed.manual = roam_doctor::steps_for(
        &fixed.report.machine,
        &fixed.report.checks,
        &fixed.report.logins,
        home,
        false,
    );
}

/// What `Doctor::run_and_save` stores: this machine's state file with the
/// report's results, the rest of the state kept.
fn save(layout: &Layout, report: &LocalReport) -> Result {
    let mut state = layout
        .load_machine_state(&report.machine)
        .ok()
        .flatten()
        .unwrap_or_default();
    report.apply_to(&mut state);
    layout.save_machine_state(&state)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_run_with_the_service_path_unless_they_set_one() {
        let runner = WithPath {
            path: "/opt/homebrew/bin:/usr/bin".to_string(),
        };
        let mut cmd = Cmd {
            program: "mise".to_string(),
            args: vec!["--version".to_string()],
            env: Default::default(),
            cwd: None,
            timeout: std::time::Duration::from_secs(1),
        };
        assert_eq!(
            runner.with_path(&cmd).env["PATH"],
            "/opt/homebrew/bin:/usr/bin"
        );
        cmd.env.insert("PATH".to_string(), "/mine".to_string());
        assert_eq!(runner.with_path(&cmd).env["PATH"], "/mine");
    }
    use roam_doctor::{FIX_COMMAND, FixFailure};

    fn failing(fix: Option<&str>) -> Check {
        Check {
            ok: false,
            detail: "not installed".to_string(),
            fix: fix.map(str::to_string),
            unknown: false,
        }
    }

    /// BUG-1: the service and login rows are "not supported", not failures.
    #[test]
    fn unsupported_rows_pass_with_a_note() {
        let mut report = LocalReport {
            machine: "box".to_string(),
            ..Default::default()
        };
        report
            .checks
            .insert(keys::SERVICE.to_string(), failing(Some(FIX_COMMAND)));
        report.checks.insert(
            keys::TRANSPORT_LOGIN.to_string(),
            Check {
                ok: true,
                detail: "login start unknown".to_string(),
                fix: None,
                unknown: false,
            },
        );
        report
            .checks
            .insert(keys::SHELL_HOOK.to_string(), failing(Some("x")));
        mark_unsupported(&mut report);
        for key in [keys::SERVICE, keys::TRANSPORT_LOGIN] {
            let check = &report.checks[key];
            assert!(check.ok && check.fix.is_none(), "{key}");
            assert_eq!(check.detail, os::NOT_SUPPORTED);
        }
        assert!(!report.checks[keys::SHELL_HOOK].ok, "other rows untouched");
    }

    #[test]
    fn fix_without_service_drops_the_install_failure() {
        let mut report = LocalReport {
            machine: "box".to_string(),
            ..Default::default()
        };
        report
            .checks
            .insert(keys::SERVICE.to_string(), failing(Some(FIX_COMMAND)));
        report.checks.insert(
            keys::SHELL_HOOK.to_string(),
            failing(Some("eval \"$(roam hook zsh)\"")),
        );
        let mut fixed = FixReport {
            done: vec!["wrote ignore files".to_string()],
            failed: vec![
                FixFailure {
                    what: "install the roam service".to_string(),
                    error: "the background service is not supported on linux yet".to_string(),
                },
                FixFailure {
                    what: "write ignore files".to_string(),
                    error: "boom".to_string(),
                },
            ],
            manual: Vec::new(),
            remote: Vec::new(),
            report,
        };
        without_service(&mut fixed, std::path::Path::new("/home/me"));
        assert_eq!(fixed.failed.len(), 1);
        assert_eq!(fixed.failed[0].what, "write ignore files");
        assert!(fixed.report.checks[keys::SERVICE].ok);
        assert_eq!(fixed.manual.len(), 1, "{:?}", fixed.manual);
        assert!(fixed.manual[0].command.contains("roam hook zsh"));
    }

    #[test]
    fn save_keeps_the_rest_of_the_state() {
        let tmp = tempfile::tempdir().unwrap();
        let layout = Layout::new(tmp.path(), tmp.path().join(".roam"));
        let mut report = LocalReport {
            machine: "box".to_string(),
            at: 42,
            ..Default::default()
        };
        mark_unsupported(&mut report);
        save(&layout, &report).unwrap();
        let state = layout.load_machine_state("box").unwrap().unwrap();
        assert_eq!(state.updated, 42);
        assert_eq!(state.checks[keys::SERVICE].detail, os::NOT_SUPPORTED);
    }
}
