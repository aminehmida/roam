//! The daemon's transport: Syncthing, found lazily.
//!
//! The daemon starts at login, often before Syncthing, and must keep
//! running while Syncthing restarts or moves its API key. So every call
//! (re)discovers Syncthing when there is no connection yet, and any
//! transport error drops the connection so the next call discovers it
//! again (the config is re-read: a new key or port is picked up).

use roam_core::transport::{
    Completion, Connection, DeviceSpec, Event, FileInfo, FolderSpec, FolderStatus, Transport,
};
use roam_core::{Error, Result};
use roam_syncthing::Syncthing;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// §10: a short reconnect interval, so peers find each other quickly after
/// a wake or a network change.
pub const RECONNECT_INTERVAL: Duration = Duration::from_secs(15);

type Discover = dyn Fn() -> std::result::Result<Syncthing, roam_syncthing::Error> + Send + Sync;

pub struct LazySyncthing {
    discover: Box<Discover>,
    current: Mutex<Option<Arc<Syncthing>>>,
    /// Whether the reconnect interval was set on the current connection.
    tuned: Mutex<bool>,
}

impl LazySyncthing {
    /// Discovery from the process environment (`ROAM_SYNCTHING_*`, then
    /// Syncthing's `config.xml`).
    pub fn from_env() -> LazySyncthing {
        LazySyncthing::with(Box::new(Syncthing::discover))
    }

    pub fn with(discover: Box<Discover>) -> LazySyncthing {
        LazySyncthing {
            discover,
            current: Mutex::new(None),
            tuned: Mutex::new(false),
        }
    }

    fn get(&self) -> Result<Arc<Syncthing>> {
        let mut current = self.current.lock().unwrap_or_else(|e| e.into_inner());
        let syncthing = match current.as_ref() {
            Some(syncthing) => Arc::clone(syncthing),
            None => {
                let found =
                    Arc::new((self.discover)().map_err(|e| Error::Transport(e.to_string()))?);
                *current = Some(Arc::clone(&found));
                *self.tuned.lock().unwrap_or_else(|e| e.into_inner()) = false;
                found
            }
        };
        drop(current);
        let mut tuned = self.tuned.lock().unwrap_or_else(|e| e.into_inner());
        if !*tuned && syncthing.set_reconnect_interval(RECONNECT_INTERVAL).is_ok() {
            *tuned = true;
        }
        Ok(syncthing)
    }

    fn call<T>(&self, f: impl FnOnce(&Syncthing) -> Result<T>) -> Result<T> {
        let syncthing = self.get()?;
        let result = f(&syncthing);
        if let Err(Error::Transport(_)) = &result {
            *self.current.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
        result
    }
}

impl Transport for LazySyncthing {
    fn device_id(&self) -> Result<String> {
        self.call(|s| s.device_id())
    }
    fn version(&self) -> Result<Option<String>> {
        self.call(Transport::version)
    }
    fn folders(&self) -> Result<Vec<FolderSpec>> {
        self.call(|s| s.folders())
    }
    fn put_folder(&self, folder: &FolderSpec) -> Result<()> {
        self.call(|s| s.put_folder(folder))
    }
    fn remove_folder(&self, id: &str) -> Result<()> {
        self.call(|s| s.remove_folder(id))
    }
    fn devices(&self) -> Result<Vec<DeviceSpec>> {
        self.call(|s| s.devices())
    }
    fn put_device(&self, device: &DeviceSpec) -> Result<()> {
        self.call(|s| s.put_device(device))
    }
    fn pause_device(&self, id: &str) -> Result<()> {
        self.call(|s| s.pause_device(id))
    }
    fn resume_device(&self, id: &str) -> Result<()> {
        self.call(|s| s.resume_device(id))
    }
    fn connections(&self) -> Result<Vec<Connection>> {
        self.call(|s| s.connections())
    }
    fn ignores(&self, folder: &str) -> Result<Vec<String>> {
        self.call(|s| s.ignores(folder))
    }
    fn set_ignores(&self, folder: &str, lines: &[String]) -> Result<()> {
        self.call(|s| s.set_ignores(folder, lines))
    }
    fn status(&self, folder: &str) -> Result<FolderStatus> {
        self.call(|s| s.status(folder))
    }
    fn completion(&self, folder: &str, device: &str) -> Result<Completion> {
        self.call(|s| s.completion(folder, device))
    }
    fn file_info(&self, folder: &str, path: &str) -> Result<Option<FileInfo>> {
        self.call(|s| s.file_info(folder, path))
    }
    fn rescan(&self, folder: &str) -> Result<()> {
        self.call(|s| s.rescan(folder))
    }
    fn events(&self, since: u64, timeout: Duration) -> Result<Vec<Event>> {
        match self.get() {
            Ok(syncthing) => {
                let result = syncthing.events(since, timeout);
                if let Err(Error::Transport(_)) = &result {
                    *self.current.lock().unwrap_or_else(|e| e.into_inner()) = None;
                }
                result
            }
            Err(e) => {
                // Nothing to long-poll: wait a little so the event loop does
                // not spin while Syncthing is away.
                std::thread::sleep(timeout.min(Duration::from_secs(2)));
                Err(e)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn down_at_start_then_rediscovers_each_call() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&attempts);
        let lazy = LazySyncthing::with(Box::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            Err(roam_syncthing::Error::Invalid("not installed".into()))
        }));
        let error = lazy.folders().unwrap_err();
        assert!(error.to_string().contains("not installed"), "{error}");
        assert!(lazy.device_id().is_err());
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_failing_connection_is_dropped() {
        // Nothing listens on this port: discovery succeeds, calls fail.
        let attempts = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&attempts);
        let lazy = LazySyncthing::with(Box::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            Syncthing::new("http://127.0.0.1:9", "key")
        }));
        assert!(lazy.folders().is_err());
        assert!(lazy.folders().is_err());
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
    }
}
