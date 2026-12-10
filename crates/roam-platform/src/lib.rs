//! roam-platform: the OS side of roam (DESIGN.md §6 "Platform", §8 "SSH on
//! macOS", §11, §15, §20).
//!
//! [`MacOs`] implements [`roam_core::platform::Platform`] with launchd,
//! IOKit power notifications, `pmset`, `osascript` and `security`.
//! Everything that runs a program goes through a [`CommandRunner`], and the
//! text each program prints is parsed by pure functions, so tests never
//! call the real tools. [`Linux`] has the systemd user service and
//! `notify-send`; [`Unsupported`] is the stub for other systems.

pub mod keychain;
pub mod launchd;
pub mod linux;
pub mod login;
pub mod macos;
pub mod notifier;
pub mod notify;
pub mod plist;
pub mod pmset;
pub mod runner;
pub mod unsupported;

#[cfg(target_os = "macos")]
pub mod power;

#[cfg(any(test, feature = "fake"))]
pub mod fake;

pub use linux::Linux;
pub use macos::MacOs;
pub use runner::{Cmd, CommandRunner, Output, SystemRunner};
pub use unsupported::Unsupported;

use roam_core::Layout;
use roam_core::platform::Platform;

/// The platform implementation for the system this binary was built for.
#[cfg(target_os = "macos")]
pub fn current(layout: &Layout) -> Box<dyn Platform> {
    Box::new(MacOs::new(layout))
}

/// The platform implementation for the system this binary was built for.
#[cfg(target_os = "linux")]
pub fn current(layout: &Layout) -> Box<dyn Platform> {
    Box::new(Linux::new(layout))
}

/// The platform implementation for the system this binary was built for.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn current(_layout: &Layout) -> Box<dyn Platform> {
    Box::new(Unsupported)
}

pub(crate) fn other(message: impl Into<String>) -> roam_core::Error {
    roam_core::Error::Other(message.into())
}
