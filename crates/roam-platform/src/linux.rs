//! Linux: the background service as a systemd user unit, notifications
//! with `notify-send`. Sleep and wake events, battery and idle-sleep checks
//! and the keychain are not there yet: those answer "unknown", as on any
//! system roam doesn't know.
//!
//! A user unit runs while you are logged in; `loginctl enable-linger` keeps
//! it running after you log out. Without a systemd user session (a
//! container, WSL without systemd) [`Linux::has_user_services`] is false and
//! `roam setup` says how to run the daemon instead.

use crate::runner::{Cmd, CommandRunner, Output, SystemRunner};
use roam_core::platform::{Battery, Platform, PowerEvent, ServiceStatus};
use roam_core::{Error, Layout, Result};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub struct Linux {
    runner: Arc<dyn CommandRunner>,
    /// `~/.config/systemd/user`.
    units_dir: PathBuf,
    /// Environment the service runs with (`PATH`, `ROAM_HOME`).
    service_env: BTreeMap<String, String>,
}

impl Linux {
    pub fn new(layout: &Layout) -> Linux {
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| layout.home.join(".config"));
        let mut service_env = BTreeMap::new();
        if layout.control_dir != Layout::under(&layout.home).control_dir
            && let Some(dir) = layout.control_dir.to_str()
        {
            service_env.insert("ROAM_HOME".to_string(), dir.to_string());
        }
        Linux {
            runner: Arc::new(SystemRunner),
            units_dir: config.join("systemd/user"),
            service_env,
        }
    }

    pub fn with_runner(mut self, runner: Arc<dyn CommandRunner>) -> Linux {
        self.runner = runner;
        self
    }

    pub fn with_units_dir(mut self, dir: PathBuf) -> Linux {
        self.units_dir = dir;
        self
    }

    /// An environment variable for the service (`PATH`, for one).
    pub fn with_service_env(mut self, name: &str, value: &str) -> Linux {
        self.service_env.insert(name.to_string(), value.to_string());
        self
    }

    /// A systemd user session answers: `roam setup` can install the service.
    pub fn has_user_services(&self) -> bool {
        self.systemctl(&["is-system-running"]).is_ok_and(|out| {
            matches!(
                out.stdout.trim(),
                "running" | "degraded" | "starting" | "initializing" | "maintenance"
            )
        })
    }

    fn unit_file(&self, label: &str) -> PathBuf {
        self.units_dir.join(unit_name(label))
    }

    fn systemctl(&self, args: &[&str]) -> Result<Output> {
        let mut all = vec!["--user"];
        all.extend_from_slice(args);
        self.runner.run(&Cmd::new("systemctl", all))
    }

    fn systemctl_ok(&self, args: &[&str]) -> Result<Output> {
        let out = self.systemctl(args)?;
        if out.success() {
            Ok(out)
        } else {
            Err(Error::Other(format!(
                "systemctl --user {}: {}",
                args.join(" "),
                out.message()
            )))
        }
    }
}

/// `dev.roam.daemon` → `dev.roam.daemon.service`.
pub fn unit_name(label: &str) -> String {
    format!("{label}.service")
}

/// The user unit that runs `exe daemon`, restarted when it stops, its
/// output appended to `log`.
pub fn unit_text(exe: &Path, log: &Path, env: &BTreeMap<String, String>) -> String {
    let mut text = String::from(
        "# Written by roam setup. roam rewrites it; roam doctor --fix repairs it.\n\
         [Unit]\n\
         Description=roam: keeps folders, logins and agent sessions in step across machines\n\
         \n\
         [Service]\n",
    );
    text.push_str(&format!(
        "ExecStart={} daemon\n",
        quote(&exe.to_string_lossy())
    ));
    for (name, value) in env {
        text.push_str(&format!(
            "Environment={}\n",
            quote(&format!("{name}={value}"))
        ));
    }
    text.push_str("Restart=always\nRestartSec=5\n");
    text.push_str(&format!("StandardOutput=append:{}\n", log.display()));
    text.push_str(&format!("StandardError=append:{}\n", log.display()));
    text.push_str("\n[Install]\nWantedBy=default.target\n");
    text
}

/// systemd's quoting: double quotes, with `\` and `"` escaped, and `%`
/// doubled (it starts a specifier).
fn quote(text: &str) -> String {
    let escaped = text
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%");
    format!("\"{escaped}\"")
}

impl Platform for Linux {
    fn notify(&self, title: &str, body: &str) -> Result<()> {
        let out = self
            .runner
            .run(&Cmd::new("notify-send", ["--app-name=roam", title, body]))?;
        if out.success() {
            Ok(())
        } else {
            Err(Error::Other(format!("notify-send: {}", out.message())))
        }
    }

    fn run_power_events(&self, _handler: Box<dyn Fn(PowerEvent) + Send>) -> Result<()> {
        Err(Error::Other(
            "sleep and wake events are not supported on Linux yet".to_string(),
        ))
    }

    fn battery(&self) -> Result<Option<Battery>> {
        Ok(None)
    }

    fn idle_sleep_minutes(&self) -> Result<Option<u32>> {
        Ok(None)
    }

    fn credential_store_locked(&self) -> Result<bool> {
        Ok(false)
    }

    fn service_status(&self, label: &str) -> Result<ServiceStatus> {
        let installed = self.unit_file(label).is_file();
        let unit = unit_name(label);
        let answer = |verb: &str| {
            self.systemctl(&[verb, &unit])
                .map(|out| out.stdout.trim().to_string())
                .unwrap_or_default()
        };
        Ok(ServiceStatus {
            installed,
            running: installed && answer("is-active") == "active",
            starts_at_login: installed && answer("is-enabled") == "enabled",
        })
    }

    /// Writes the unit, then enables and (re)starts it. Safe to repeat,
    /// for example after an upgrade moved the executable.
    fn install_service(&self, label: &str, exe: &Path, log: &Path) -> Result<()> {
        if let Some(parent) = log.parent() {
            std::fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
        }
        std::fs::create_dir_all(&self.units_dir).map_err(|e| Error::io(&self.units_dir, e))?;
        let path = self.unit_file(label);
        roam_core::config::write_atomic_mode(
            &path,
            unit_text(exe, log, &self.service_env).as_bytes(),
            Some(0o644),
        )?;
        let unit = unit_name(label);
        self.systemctl_ok(&["daemon-reload"])?;
        self.systemctl_ok(&["enable", &unit])?;
        self.systemctl_ok(&["restart", &unit]).map(|_| ())
    }

    /// Stops and disables the unit and removes its file. Not an error when
    /// it was not installed.
    fn uninstall_service(&self, label: &str) -> Result<()> {
        let path = self.unit_file(label);
        if !path.exists() {
            return Ok(());
        }
        let _ = self.systemctl(&["disable", "--now", &unit_name(label)]);
        std::fs::remove_file(&path).map_err(|e| Error::io(&path, e))?;
        let _ = self.systemctl(&["daemon-reload"]);
        Ok(())
    }

    /// A user unit named after the program (`syncthing.service`), or the
    /// system template for this user (`syncthing@me.service`), enabled.
    /// `None` without a systemd answer.
    fn starts_at_login(&self, program: &str) -> Result<Option<bool>> {
        if program.is_empty() {
            return Ok(None);
        }
        let user_unit = unit_name(program);
        let Ok(out) = self.systemctl(&["is-enabled", &user_unit]) else {
            return Ok(None);
        };
        if out.stdout.trim() == "enabled" {
            return Ok(Some(true));
        }
        if let Ok(user) = std::env::var("USER") {
            let system_unit = format!("{program}@{user}.service");
            let cmd = Cmd::new("systemctl", ["is-enabled", system_unit.as_str()]);
            if self
                .runner
                .run(&cmd)
                .is_ok_and(|out| out.stdout.trim() == "enabled")
            {
                return Ok(Some(true));
            }
        }
        Ok(Some(false))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeRunner;

    fn out(code: i32, stdout: &str) -> Output {
        Output {
            code: Some(code),
            stdout: stdout.to_string(),
            stderr: String::new(),
        }
    }

    fn linux(dir: &Path, runner: Arc<FakeRunner>) -> Linux {
        let layout = Layout::new(dir.to_path_buf(), dir.join(".roam"));
        Linux::new(&layout)
            .with_runner(runner)
            .with_units_dir(dir.join("units"))
            .with_service_env("PATH", "/usr/bin:/bin")
    }

    #[test]
    fn the_unit_runs_the_daemon_and_restarts_it() {
        let env = BTreeMap::from([("PATH".to_string(), "/a b:/usr/bin".to_string())]);
        let text = unit_text(
            Path::new("/opt/roam"),
            Path::new("/h/.roam/local/daemon.log"),
            &env,
        );
        assert!(text.contains("ExecStart=\"/opt/roam\" daemon\n"), "{text}");
        assert!(
            text.contains("Environment=\"PATH=/a b:/usr/bin\"\n"),
            "{text}"
        );
        assert!(text.contains("Restart=always\n"));
        assert!(text.contains("StandardOutput=append:/h/.roam/local/daemon.log\n"));
        assert!(text.contains("WantedBy=default.target\n"));
        assert_eq!(quote("50%\"x\""), "\"50%%\\\"x\\\"\"");
    }

    #[test]
    fn install_enables_and_starts_the_unit() {
        let tmp = tempfile::tempdir().unwrap();
        let runner = Arc::new(FakeRunner::new(|cmd| {
            Ok(match cmd.args.get(1).map(String::as_str) {
                Some("is-active") => out(0, "active\n"),
                Some("is-enabled") => out(0, "enabled\n"),
                _ => out(0, ""),
            })
        }));
        let platform = linux(tmp.path(), runner.clone());
        let label = "dev.roam.daemon";
        assert!(!platform.service_status(label).unwrap().installed);
        platform
            .install_service(
                label,
                Path::new("/opt/roam"),
                &tmp.path().join("log/daemon.log"),
            )
            .unwrap();
        assert_eq!(
            runner.lines(),
            [
                "systemctl --user daemon-reload",
                "systemctl --user enable dev.roam.daemon.service",
                "systemctl --user restart dev.roam.daemon.service",
            ]
        );
        let unit =
            std::fs::read_to_string(tmp.path().join("units/dev.roam.daemon.service")).unwrap();
        assert!(
            unit.contains("Environment=\"PATH=/usr/bin:/bin\""),
            "{unit}"
        );
        let status = platform.service_status(label).unwrap();
        assert!(status.installed && status.running && status.starts_at_login);

        platform.uninstall_service(label).unwrap();
        assert!(!tmp.path().join("units/dev.roam.daemon.service").exists());
        assert!(
            runner
                .lines()
                .contains(&"systemctl --user disable --now dev.roam.daemon.service".to_string())
        );
    }

    #[test]
    fn a_failing_systemctl_is_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let runner = Arc::new(FakeRunner::new(|_| {
            Ok(Output {
                code: Some(1),
                stdout: String::new(),
                stderr: "Failed to connect to bus".to_string(),
            })
        }));
        let platform = linux(tmp.path(), runner);
        let err = platform
            .install_service(
                "dev.roam.daemon",
                Path::new("/opt/roam"),
                &tmp.path().join("log"),
            )
            .unwrap_err();
        assert!(
            err.to_string().contains("Failed to connect to bus"),
            "{err}"
        );
        assert!(!platform.has_user_services());
    }

    #[test]
    fn user_services_and_syncthing_at_login() {
        let tmp = tempfile::tempdir().unwrap();
        let runner = Arc::new(FakeRunner::new(|cmd| {
            Ok(match cmd.args.as_slice() {
                [_, verb] if verb == "is-system-running" => out(1, "degraded\n"),
                [_, verb, unit] if verb == "is-enabled" && unit == "syncthing.service" => {
                    out(0, "enabled\n")
                }
                _ => out(1, "disabled\n"),
            })
        }));
        let platform = linux(tmp.path(), runner);
        assert!(platform.has_user_services());
        assert_eq!(platform.starts_at_login("syncthing").unwrap(), Some(true));
        assert_eq!(platform.starts_at_login("other").unwrap(), Some(false));
        assert!(platform.run_power_events(Box::new(|_| {})).is_err());
    }
}
