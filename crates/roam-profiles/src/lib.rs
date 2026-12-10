//! roam-profiles: adapters, profile resolution and wiring.
//! See DESIGN.md §5 "Profile resolution", §7–§9, §16.1 and §17.
//!
//! - [`adapter`]: the adapter TOML schema, the built-in registry, lookup,
//!   validation and the `roam adapter new` template.
//! - [`adopt`]: `roam adopt`: detect a hand-made setup, plan, apply.
//! - [`classes`]: file classes as Syncthing ignore rules for the reconciler.
//! - [`resolve`]: which profile a tool gets in a directory, and why.
//! - [`env`]: the environment for `roam env`, `roam run` and `roam exec`.
//! - [`hook`]: the shell hook script and its export/unset diff.
//! - [`mise`], [`git`], [`claude`]: the wiring files roam owns or edits.
//! - [`inherit`]: links from the default profile into a context profile.
//! - [`wiring`]: `roam use`, `roam unuse` and per-context wiring.
//! - [`gitexclude`]: `.git/info/exclude` for `roam init`.
//!
//! Functions take explicit paths or a [`roam_core::Layout`] (re-exported
//! here); nothing reads `HOME` or `ROAM_HOME`. The only environment lookup
//! is `Overrides::from_env` (`ROAM_AS`). Nothing here prints or panics.

pub mod adapter;
pub mod adopt;
pub mod classes;
pub mod claude;
pub mod env;
pub mod git;
pub mod gitexclude;
pub mod hook;
pub mod inherit;
pub mod mise;
pub mod resolve;
mod util;
pub mod wiring;

pub use adapter::{Adapter, Registry};
pub use env::Environment;
pub use resolve::{Overrides, Resolved, Source};
pub use roam_core::Layout;
