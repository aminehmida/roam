//! The stub for systems roam does not support (neither macOS nor Linux).

use roam_core::Result;
use roam_core::platform::{Battery, Platform, PowerEvent, ServiceStatus};
use std::path::Path;

/// Answers "unknown" to questions and fails what would change the system.
#[derive(Debug, Clone, Copy, Default)]
pub struct Unsupported;

fn unsupported<T>(what: &str) -> Result<T> {
    Err(crate::other(format!(
        "{what} is not supported on {} yet",
        std::env::consts::OS
    )))
}

impl Platform for Unsupported {
    fn notify(&self, _title: &str, _body: &str) -> Result<()> {
        unsupported("notifications")
    }

    fn run_power_events(&self, _handler: Box<dyn Fn(PowerEvent) + Send>) -> Result<()> {
        unsupported("sleep and wake events")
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

    fn service_status(&self, _label: &str) -> Result<ServiceStatus> {
        Ok(ServiceStatus {
            installed: false,
            running: false,
            starts_at_login: false,
        })
    }

    fn install_service(&self, _label: &str, _exe: &Path, _log: &Path) -> Result<()> {
        unsupported("the background service")
    }

    fn uninstall_service(&self, _label: &str) -> Result<()> {
        unsupported("the background service")
    }

    fn starts_at_login(&self, _program: &str) -> Result<Option<bool>> {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_unknown_and_refuses_changes() {
        let p = Unsupported;
        assert_eq!(p.battery().unwrap(), None);
        assert_eq!(p.idle_sleep_minutes().unwrap(), None);
        assert_eq!(p.starts_at_login("syncthing").unwrap(), None);
        assert!(!p.credential_store_locked().unwrap());
        assert!(!p.service_status("dev.roam.daemon").unwrap().installed);
        assert!(p.uninstall_service("dev.roam.daemon").is_err());
        assert!(p.run_power_events(Box::new(|_| {})).is_err());
    }
}
