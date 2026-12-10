//! roam-doctor: `roam doctor` as a library (DESIGN.md §15, §8, §14).
//!
//! - [`checks`]: what a machine checks on itself ([`Doctor::run_local`]),
//!   stored in its state file ([`Doctor::run_and_save`]) so the other
//!   machines can show it.
//! - [`table`]: one table for all machines, from the state files, as
//!   structured rows ([`Table`], serializable) and as aligned text
//!   ([`Table::render`]).
//! - [`fix`]: `--fix` for this machine ([`Doctor::fix`]), plus the exact
//!   commands for the user and for the other machines.
//! - [`keys`]: the stable names of the checks.
//! - [`secrets`]: the plain-text secret scan.
//! - [`runner`]: the command runner checks go through.
//! - `fake`: a fake platform and runner (tests, or the `fake` feature).
//!
//! Everything outside the file system goes through a trait:
//! [`CommandRunner`], `roam_core::platform::Platform` and
//! `roam_core::transport::Transport`. Nothing here reads `HOME`, prints or
//! panics.

pub mod checks;
#[cfg(any(test, feature = "fake"))]
pub mod fake;
pub mod fix;
pub mod keys;
pub mod runner;
pub mod secrets;
pub mod table;
mod util;

#[cfg(test)]
mod tests;

pub use checks::{Doctor, FIX_COMMAND, LocalReport, Options, SLEEP_FIX, TransportProbe};
pub use fix::{FixFailure, FixReport, Step, remote_steps, steps_for};
pub use runner::{Cmd, CommandRunner, Output, RunError, SystemRunner};
pub use table::{Cell, Column, ColumnStatus, Mark, RenderOptions, Row, Section, Table, TableInput};

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Core(#[from] roam_core::Error),
    #[error(transparent)]
    Reconcile(#[from] roam_reconcile::Error),
}
