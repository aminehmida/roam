//! roam-syncthing: the Syncthing transport in attach mode (DESIGN.md §6,
//! §10, §21).
//!
//! [`Syncthing`] implements [`roam_core::transport::Transport`] over the
//! REST API of an already running Syncthing. It targets Syncthing v2.x and
//! only uses endpoints that v1.30 has too.
//!
//! ```no_run
//! use roam_core::transport::Transport;
//! let syncthing = roam_syncthing::Syncthing::discover()?;
//! syncthing.ping()?;
//! println!("{}", syncthing.device_id()?);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! Written from the documented API, then checked against a real Syncthing
//! (2.1.6 on macOS, 2.1.7 on Linux) by `tests/real_syncthing.rs`.

mod client;
pub mod discovery;
mod error;
mod syncthing;
mod time;

#[cfg(test)]
mod fake;
#[cfg(test)]
mod tests;

pub use discovery::{Endpoint, GuiConfig, Os};
pub use error::{Error, Result};
pub use syncthing::{EVENT_TYPES, PendingDevice, PendingFolder, Syncthing};
