//! roam-agents: the agent-CLI side of roam. See DESIGN.md §13, §9 "Agent
//! CLIs", §16.1 (`sessions` table) and §17 (claude, codex).
//!
//! - [`profiles`]: every agent profile known on this machine.
//! - [`index`]: the session index (`roam resume` without an id).
//! - [`resume`]: an id, prefix or list position → a launch plan.
//! - [`link`]: [`DaemonLink`], what the hooks ask the daemon.
//! - [`claude`]: Claude Code hook installation, hook handlers, the status
//!   line and the retention setting.
//!
//! Everything takes a [`roam_core::Layout`] or explicit paths; nothing reads
//! `HOME`, prints, or panics. The CLI execs plans and writes hook output.

pub mod claude;
pub mod error;
pub mod index;
pub mod link;
pub mod profiles;
pub mod resume;
mod transcript;

pub use error::{Error, Result};
pub use index::{Index, ListOptions, Session, list_sessions};
pub use link::{
    DaemonLink, Freshness, LinkError, MiseInstall, SessionCheck, SessionRef, StalePeer,
};
pub use profiles::{Profile, ProfileKind, discover, known_context_roots};
pub use resume::{LaunchPlan, plan, select};
