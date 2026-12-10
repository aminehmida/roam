//! roam-reconcile: the reconciler and the sync model (DESIGN.md §6, §10,
//! §11, §19).
//!
//! - [`registry`]: which contexts exist, shared between machines.
//! - [`desired`]: the folders this machine should have.
//! - [`ignores`]: the ignore file of each folder.
//! - [`plan`]: diff against the transport, dry run, apply.
//! - [`edit`]: `share`, `unshare`, `exclude`.
//! - [`freshness`]: the §11 states and `handoff`.
//! - `fake`: an in-memory transport (cargo feature `fake`).
//!
//! Nothing here reads `HOME` or `ROAM_HOME`: every function takes a
//! [`roam_core::Layout`], so tests never touch the environment.

pub mod desired;
pub mod edit;
pub mod error;
#[cfg(any(test, feature = "fake"))]
pub mod fake;
pub mod freshness;
pub mod ignores;
pub mod plan;
pub mod registry;
mod util;

pub use desired::{Desired, DesiredFolder, FolderKind, Inputs, ProfileRules, SyncRoot, desired};
pub use edit::{exclude, share, unshare};
pub use error::{Error, Result};
pub use freshness::{Freshness, HandoffReport, PeerFreshness, Snapshot, freshness, handoff};
pub use ignores::{IgnoreSpec, render_ignores};
pub use plan::{Action, Plan, Reconciled, SkipReason, Skipped, apply, plan, reconcile};
