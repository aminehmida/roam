//! The platform interface (DESIGN.md §6 "Platform", §20). `roam-platform`
//! implements it for macOS (launchd, IOKit, Keychain, Notification Center);
//! the daemon and doctor code against this trait so tests can use a fake.

use crate::error::Result;
use std::path::Path;

/// Called once the daemon has flushed, to let the machine sleep. Dropping
/// it without calling [`SleepAck::allow`] also lets the machine sleep.
pub struct SleepAck(Option<Box<dyn FnOnce() + Send>>);

impl SleepAck {
    pub fn new(allow: impl FnOnce() + Send + 'static) -> SleepAck {
        SleepAck(Some(Box::new(allow)))
    }

    pub fn allow(mut self) {
        if let Some(allow) = self.0.take() {
            allow();
        }
    }
}

impl Drop for SleepAck {
    fn drop(&mut self) {
        if let Some(allow) = self.0.take() {
            allow();
        }
    }
}

pub enum PowerEvent {
    /// The OS is about to sleep and waits (about 30 s at most on macOS) for
    /// the ack.
    WillSleep(SleepAck),
    DidWake,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Battery {
    /// 0–100.
    pub percent: u8,
    pub on_ac: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ServiceStatus {
    pub installed: bool,
    pub running: bool,
    pub starts_at_login: bool,
}

pub trait Platform: Send + Sync {
    /// Show a desktop notification. Best effort.
    fn notify(&self, title: &str, body: &str) -> Result<()>;

    /// Get notifications ready (macOS: install roam.app and let the OS ask
    /// for permission the first time). What to tell the user, if anything.
    fn setup_notifications(&self) -> Result<Option<String>> {
        Ok(None)
    }

    /// Deliver sleep and wake events to `handler` until the process exits.
    /// Blocks the calling thread (it runs the OS event loop).
    fn run_power_events(&self, handler: Box<dyn Fn(PowerEvent) + Send>) -> Result<()>;

    /// `None` on machines without a battery.
    fn battery(&self) -> Result<Option<Battery>>;

    /// Minutes of idle before the machine sleeps on AC power; `Some(0)`
    /// means never, `None` unknown.
    fn idle_sleep_minutes(&self) -> Result<Option<u32>>;

    /// Whether the OS credential store is locked (macOS: the login keychain
    /// in an SSH session).
    fn credential_store_locked(&self) -> Result<bool>;

    /// The background service that runs `<exe> daemon`.
    fn service_status(&self, label: &str) -> Result<ServiceStatus>;
    fn install_service(&self, label: &str, exe: &Path, log: &Path) -> Result<()>;
    fn uninstall_service(&self, label: &str) -> Result<()>;

    /// Whether another program (the transport) is set to start at login,
    /// by service label or bundle name. `None` if it cannot be told.
    fn starts_at_login(&self, program: &str) -> Result<Option<bool>>;
}

/// The label of roam's own service.
pub const SERVICE_LABEL: &str = "dev.roam.daemon";
