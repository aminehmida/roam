//! roam-conflicts: latest wins, nothing lost (DESIGN.md §12, §19).
//!
//! Syncthing keeps the newest version of a file changed on two machines and
//! renames the other one `*.sync-conflict-*`. This crate recognises those
//! files ([`detect`]), decides what kind of file each one is ([`classify`]),
//! resolves it ([`resolve`]) and records what it did so the user can review
//! it later ([`store`]).
//!
//! The daemon calls [`resolve::resolve`] for each conflict file; the CLI
//! uses [`store::Store`] for `roam conflicts list / diff / take / done`.

pub mod classify;
pub mod detect;
pub mod diff;
mod error;
mod fsutil;
pub mod git;
pub mod jsonl;
pub mod resolve;
pub mod store;

pub use classify::{Kind, TranscriptHint, classify};
pub use detect::{
    ConflictFile, ConflictName, is_conflict, parse_name, parse_path, scan, scan_with,
};
pub use error::{Error, Result};
pub use git::{GitRunner, SystemGit};
pub use resolve::{Action, Env, Outcome, Request, notification, resolve, resolve_all};
pub use store::{DiffOutput, How, Origin, Record, Resolution, Side, State, Store, Take};
