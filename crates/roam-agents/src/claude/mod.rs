//! Claude Code integration (DESIGN.md §13).
//!
//! - [`settings`]: add and remove roam's hooks and status line in a Claude
//!   settings file, and read the retention setting.
//! - [`hooks`]: the `roam agent-hook claude <event>` handlers.
//! - [`statusline`]: `roam statusline`.
//!
//! Checked against the Claude Code 2.1.335 hooks, status line and settings
//! reference; the parts relied on are described in each module.

pub mod hooks;
pub mod settings;
pub mod statusline;

/// The adapter name.
pub const AGENT: &str = "claude";
