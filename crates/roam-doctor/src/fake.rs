//! In-memory fakes for tests: a [`Platform`] and a [`CommandRunner`].

use crate::runner::{Cmd, CommandRunner, Output, RunError};
use roam_core::Result;

type RunResult = std::result::Result<Output, RunError>;
use roam_core::platform::{Battery, Platform, PowerEvent, ServiceStatus};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Debug, Clone)]
pub struct FakePlatformState {
    pub service: ServiceStatus,
    pub idle_sleep_minutes: Option<u32>,
    pub battery: Option<Battery>,
    /// Program → whether it starts at login. Absent means unknown.
    pub login_items: BTreeMap<String, bool>,
    pub credential_store_locked: bool,
    /// `(label, exe, log)` of every `install_service` call.
    pub installs: Vec<(String, PathBuf, PathBuf)>,
    pub notifications: Vec<(String, String)>,
    /// Makes `install_service` fail with this message.
    pub install_error: Option<String>,
}

/// A platform where nothing is installed, the machine never sleeps and it
/// has no battery.
#[derive(Debug)]
pub struct FakePlatform {
    pub state: Mutex<FakePlatformState>,
}

impl Default for FakePlatform {
    fn default() -> Self {
        FakePlatform {
            state: Mutex::new(FakePlatformState {
                service: ServiceStatus {
                    installed: false,
                    running: false,
                    starts_at_login: false,
                },
                idle_sleep_minutes: Some(0),
                battery: None,
                login_items: BTreeMap::new(),
                credential_store_locked: false,
                installs: Vec::new(),
                notifications: Vec::new(),
                install_error: None,
            }),
        }
    }
}

impl FakePlatform {
    pub fn new() -> FakePlatform {
        FakePlatform::default()
    }

    /// Change the state.
    pub fn with<T>(&self, change: impl FnOnce(&mut FakePlatformState) -> T) -> T {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        change(&mut state)
    }
}

impl Platform for FakePlatform {
    fn notify(&self, title: &str, body: &str) -> Result<()> {
        self.with(|s| s.notifications.push((title.to_string(), body.to_string())));
        Ok(())
    }

    fn run_power_events(&self, _handler: Box<dyn Fn(PowerEvent) + Send>) -> Result<()> {
        Ok(())
    }

    fn battery(&self) -> Result<Option<Battery>> {
        Ok(self.with(|s| s.battery.clone()))
    }

    fn idle_sleep_minutes(&self) -> Result<Option<u32>> {
        Ok(self.with(|s| s.idle_sleep_minutes))
    }

    fn credential_store_locked(&self) -> Result<bool> {
        Ok(self.with(|s| s.credential_store_locked))
    }

    fn service_status(&self, _label: &str) -> Result<ServiceStatus> {
        Ok(self.with(|s| s.service.clone()))
    }

    fn install_service(&self, label: &str, exe: &Path, log: &Path) -> Result<()> {
        self.with(|s| {
            if let Some(message) = &s.install_error {
                return Err(roam_core::Error::Other(message.clone()));
            }
            s.installs
                .push((label.to_string(), exe.to_path_buf(), log.to_path_buf()));
            s.service = ServiceStatus {
                installed: true,
                running: true,
                starts_at_login: true,
            };
            Ok(())
        })
    }

    fn uninstall_service(&self, _label: &str) -> Result<()> {
        self.with(|s| {
            s.service = ServiceStatus {
                installed: false,
                running: false,
                starts_at_login: false,
            }
        });
        Ok(())
    }

    fn starts_at_login(&self, program: &str) -> Result<Option<bool>> {
        Ok(self.with(|s| s.login_items.get(program).copied()))
    }
}

type Handler = Box<dyn Fn(&Cmd) -> Option<RunResult> + Send + Sync>;

/// A runner that answers from handlers and records every command. A
/// command no handler answers is "not installed".
#[derive(Default)]
pub struct FakeRunner {
    handlers: Mutex<Vec<Handler>>,
    calls: Mutex<Vec<Cmd>>,
}

impl FakeRunner {
    pub fn new() -> FakeRunner {
        FakeRunner::default()
    }

    /// Add a handler. Later handlers are asked first, so a test can
    /// override an earlier answer.
    pub fn on(&self, handler: impl Fn(&Cmd) -> Option<RunResult> + Send + Sync + 'static) {
        self.handlers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Box::new(handler));
    }

    /// Answer every command whose `program arg …` line starts with
    /// `prefix`.
    pub fn on_prefix(&self, prefix: &str, code: i32, stdout: &str, stderr: &str) {
        let prefix = prefix.to_string();
        let output = Output {
            code: Some(code),
            stdout: stdout.to_string(),
            stderr: stderr.to_string(),
        };
        self.on(move |cmd| {
            let line = cmd.display();
            (line == prefix || line.starts_with(&format!("{prefix} "))).then(|| Ok(output.clone()))
        });
    }

    pub fn calls(&self) -> Vec<Cmd> {
        self.calls.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The command lines run so far.
    pub fn lines(&self) -> Vec<String> {
        self.calls().iter().map(Cmd::display).collect()
    }
}

impl CommandRunner for FakeRunner {
    fn run(&self, cmd: &Cmd) -> RunResult {
        self.calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(cmd.clone());
        let handlers = self.handlers.lock().unwrap_or_else(|e| e.into_inner());
        handlers
            .iter()
            .rev()
            .find_map(|handler| handler(cmd))
            .unwrap_or(Err(RunError::NotFound))
    }
}
