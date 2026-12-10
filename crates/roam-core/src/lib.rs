//! roam-core: the shared contract for every other crate.
//!
//! Config file types, context discovery, the `Transport` trait and the
//! machine state file. See DESIGN.md §5–§7, §10, §11.

pub mod config;
pub mod context;
pub mod error;
pub mod layout;
pub mod paths;
pub mod platform;
pub mod state;
pub mod transport;

pub use config::{ContextConfig, ControlConfig, MachineEntry, SyncConfig, ToolDecl};
pub use context::{Context, ContextKind};
pub use error::{Error, Result};
pub use layout::Layout;
