//! `roam daemon`: what the background service runs, in the foreground.
//! Where roam has no service (anything but macOS), the user runs it under
//! their own supervisor; without power events it still syncs, it just
//! can't hand off before sleep.

use crate::args::Args;
use crate::transport::LazySyncthing;
use crate::util::{self, Result, fail};
use roam_core::platform::Platform;
use roam_core::transport::Transport;
use roam_daemon::{Exit, Options};
use std::sync::Arc;

/// The platform every command uses (decision 2): launchd on macOS,
/// `roam_platform::current()` elsewhere.
pub fn platform(layout: &roam_core::Layout) -> Box<dyn Platform> {
    crate::os::platform(layout)
}

pub fn daemon(args: Args) -> Result {
    args.finish()?;
    let layout = util::layout()?;
    let transport: Arc<dyn Transport> = Arc::new(LazySyncthing::from_env());
    let platform: Arc<dyn Platform> = Arc::from(platform(&layout));
    match roam_daemon::run(&layout, transport, platform, Options::default())? {
        Exit::Shutdown => Ok(()),
        Exit::AlreadyRunning => Err(fail("the roam daemon is already running")),
    }
}
