//! roam-daemon: the per-user background service and its local API
//! (DESIGN.md §6, §11–§14, §19).
//!
//! - [`run`]: what `roam daemon` calls. It serves until shutdown.
//! - [`client`]: what every other command uses to talk to the daemon.
//! - [`api`]: the requests and responses.
//! - [`Daemon`]: the core. Each loop is a method that does one step, so
//!   tests drive it with fakes and no threads.
//! - [`eventlog`]: the log behind `roam log`.
//! - [`profiles`]: adapters and declarations → the reconciler's inputs.
//!
//! Everything takes a [`roam_core::Layout`]; nothing reads `HOME` or
//! `ROAM_HOME`. Nothing here prints.

pub mod api;
pub mod client;
pub mod clock;
mod conflicts;
mod daemon;
pub mod eventlog;
mod gitrefs;
mod glob;
mod mise;
pub mod profiles;
pub mod runner;
mod server;
mod temps;
#[cfg(test)]
mod tests;
mod wire;

pub use clock::{Clock, Local, SystemClock, day_heading, local_hhmm, local_when, when};
pub use daemon::{Daemon, Options};
pub use eventlog::{EventLog, LogEntry};
pub use runner::{RunOutput, Runner, SystemRunner};
pub use server::Exit;

use roam_core::Layout;
use roam_core::platform::Platform;
use roam_core::transport::Transport;
use std::path::PathBuf;
use std::sync::Arc;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Core(#[from] roam_core::Error),
    #[error(transparent)]
    Reconcile(#[from] roam_reconcile::Error),
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

impl Error {
    pub(crate) fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Error {
        Error::Io {
            path: path.into(),
            source,
        }
    }
}

/// Run the daemon until it is asked to stop (the `Shutdown` request,
/// SIGTERM or SIGINT). Returns [`Exit::AlreadyRunning`] at once when
/// another daemon serves this layout's socket.
pub fn run(
    layout: &Layout,
    transport: Arc<dyn Transport>,
    platform: Arc<dyn Platform>,
    options: Options,
) -> Result<Exit> {
    Daemon::new(layout, transport, platform, options)?.serve()
}
