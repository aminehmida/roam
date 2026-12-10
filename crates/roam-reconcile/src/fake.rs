//! An in-memory [`Transport`] for tests (cargo feature `fake`).
//!
//! It keeps folders, devices and ignores like a real transport would, lets
//! a test script what peers report, records every changing call and can be
//! told to fail one.

use roam_core::transport::{
    Completion, Connection, DeviceSpec, Event, EventKind, FileInfo, FolderSpec, FolderStatus,
    Transport,
};
use roam_core::{Error, Result};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

#[derive(Debug, Default)]
struct State {
    device_id: String,
    folders: BTreeMap<String, FolderSpec>,
    devices: BTreeMap<String, DeviceSpec>,
    connections: BTreeMap<String, Connection>,
    ignores: BTreeMap<String, Vec<String>>,
    status: BTreeMap<String, FolderStatus>,
    /// Scripted `status` answers: each call takes the next, the last repeats.
    status_queue: BTreeMap<String, VecDeque<FolderStatus>>,
    completion: BTreeMap<(String, String), VecDeque<Completion>>,
    files: BTreeMap<(String, String), FileInfo>,
    events: Vec<Event>,
    calls: Vec<String>,
    fail: BTreeMap<String, String>,
    cannot_receive_into_new_dir: bool,
}

#[derive(Debug, Default)]
pub struct FakeTransport {
    state: Mutex<State>,
}

fn complete() -> Completion {
    Completion {
        percent: 100.0,
        need_items: 0,
        need_bytes: 0,
    }
}

fn idle() -> FolderStatus {
    FolderStatus {
        need_items: 0,
        need_bytes: 0,
        state: "idle".to_string(),
        errors: 0,
        error: None,
    }
}

impl FakeTransport {
    pub fn new(device_id: &str) -> FakeTransport {
        let fake = FakeTransport::default();
        fake.lock().device_id = device_id.to_string();
        fake
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // A test that panicked while holding the lock already failed.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Start of every trait method: fail if the test asked for it.
    fn enter(&self, method: &str) -> Result<MutexGuard<'_, State>> {
        let state = self.lock();
        match state.fail.get(method) {
            Some(message) => Err(Error::Transport(message.clone())),
            None => Ok(state),
        }
    }

    // ---- scripting ----

    /// Make a trait method fail until [`FakeTransport::fail_clear`]. `method` is its
    /// name, for example `"put_folder"`.
    pub fn fail_on(&self, method: &str, message: &str) {
        self.lock()
            .fail
            .insert(method.to_string(), message.to_string());
    }

    pub fn fail_clear(&self) {
        self.lock().fail.clear();
    }

    /// Mark a peer connected or not. Unknown peers count as disconnected.
    pub fn set_connected(&self, device: &str, connected: bool) {
        let mut state = self.lock();
        let conn = state
            .connections
            .entry(device.to_string())
            .or_insert_with(|| Connection {
                device: device.to_string(),
                connected: false,
                paused: false,
                last_seen: None,
                last_disconnect: None,
            });
        conn.connected = connected;
    }

    /// When the transport last saw a peer connected. Default: unknown.
    pub fn set_last_seen(&self, device: &str, at: Option<i64>) {
        self.set_connected(device, self.is_connected(device));
        if let Some(conn) = self.lock().connections.get_mut(device) {
            conn.last_seen = at;
        }
    }

    /// When the peer last disconnected. Default: unknown.
    pub fn set_last_disconnect(&self, device: &str, at: Option<i64>) {
        self.set_connected(device, self.is_connected(device));
        if let Some(conn) = self.lock().connections.get_mut(device) {
            conn.last_disconnect = at;
        }
    }

    fn is_connected(&self, device: &str) -> bool {
        self.lock()
            .connections
            .get(device)
            .is_some_and(|c| c.connected)
    }

    /// Whether folders can be received into a new directory. Default: yes.
    pub fn set_can_receive_into_new_dir(&self, can: bool) {
        self.lock().cannot_receive_into_new_dir = !can;
    }

    /// What this machine still needs for a folder. Default: idle, nothing.
    pub fn set_status(&self, folder: &str, status: FolderStatus) {
        self.lock().status.insert(folder.to_string(), status);
    }

    /// Script a sequence of folder states, each with `need` items: each
    /// `status` call returns the next, and the last one repeats.
    pub fn queue_status(&self, folder: &str, sequence: &[(&str, u64)]) {
        let queue = sequence
            .iter()
            .map(|(state, need)| FolderStatus {
                need_items: *need,
                state: state.to_string(),
                ..idle()
            })
            .collect();
        self.lock().status_queue.insert(folder.to_string(), queue);
    }

    /// Shorthand for [`FakeTransport::set_status`]: `need` files missing here.
    pub fn set_local_need(&self, folder: &str, need: u64) {
        self.set_status(
            folder,
            FolderStatus {
                need_items: need,
                state: if need > 0 { "syncing" } else { "idle" }.to_string(),
                ..idle()
            },
        );
    }

    /// What a peer has of a folder, from now on. Default: everything.
    pub fn set_completion(&self, folder: &str, device: &str, completion: Completion) {
        self.lock().completion.insert(
            (folder.to_string(), device.to_string()),
            VecDeque::from([completion]),
        );
    }

    /// Shorthand for [`FakeTransport::set_completion`]: the peer still needs `need`
    /// files (0 means complete).
    pub fn set_peer_need(&self, folder: &str, device: &str, need: u64) {
        self.set_completion(folder, device, needs(need));
    }

    /// Script a sequence: each `completion` call returns the next value,
    /// and the last one repeats.
    pub fn queue_peer_need(&self, folder: &str, device: &str, sequence: &[u64]) {
        self.lock().completion.insert(
            (folder.to_string(), device.to_string()),
            sequence.iter().map(|n| needs(*n)).collect(),
        );
    }

    pub fn set_file_info(&self, folder: &str, path: &str, info: FileInfo) {
        self.lock()
            .files
            .insert((folder.to_string(), path.to_string()), info);
    }

    /// Append an event; returns its ID.
    pub fn push_event(&self, kind: EventKind) -> u64 {
        let mut state = self.lock();
        let id = state.events.last().map_or(1, |e| e.id + 1);
        state.events.push(Event { id, kind });
        id
    }

    // ---- inspection ----

    /// Every changing call so far, as `method arg…`, in order.
    pub fn calls(&self) -> Vec<String> {
        self.lock().calls.clone()
    }

    pub fn clear_calls(&self) {
        self.lock().calls.clear();
    }

    pub fn folder(&self, id: &str) -> Option<FolderSpec> {
        self.lock().folders.get(id).cloned()
    }
}

fn needs(need: u64) -> Completion {
    Completion {
        percent: if need == 0 { 100.0 } else { 50.0 },
        need_items: need,
        need_bytes: need * 1024,
    }
}

fn no_folder(id: &str) -> Error {
    Error::Transport(format!("folder {id} does not exist"))
}

impl Transport for FakeTransport {
    fn device_id(&self) -> Result<String> {
        Ok(self.enter("device_id")?.device_id.clone())
    }

    fn can_receive_into_new_dir(&self) -> bool {
        !self.lock().cannot_receive_into_new_dir
    }

    fn folders(&self) -> Result<Vec<FolderSpec>> {
        Ok(self.enter("folders")?.folders.values().cloned().collect())
    }

    fn put_folder(&self, folder: &FolderSpec) -> Result<()> {
        let mut state = self.enter("put_folder")?;
        state.calls.push(format!(
            "put_folder {}{}",
            folder.id,
            if folder.options.paused { " paused" } else { "" }
        ));
        state.folders.insert(folder.id.clone(), folder.clone());
        Ok(())
    }

    fn remove_folder(&self, id: &str) -> Result<()> {
        let mut state = self.enter("remove_folder")?;
        state.calls.push(format!("remove_folder {id}"));
        state.ignores.remove(id);
        state
            .folders
            .remove(id)
            .map(|_| ())
            .ok_or_else(|| no_folder(id))
    }

    fn devices(&self) -> Result<Vec<DeviceSpec>> {
        Ok(self.enter("devices")?.devices.values().cloned().collect())
    }

    fn put_device(&self, device: &DeviceSpec) -> Result<()> {
        let mut state = self.enter("put_device")?;
        state.calls.push(format!("put_device {}", device.id));
        state.devices.insert(device.id.clone(), device.clone());
        Ok(())
    }

    fn pause_device(&self, id: &str) -> Result<()> {
        let mut state = self.enter("pause_device")?;
        state.calls.push(format!("pause_device {id}"));
        if let Some(conn) = state.connections.get_mut(id) {
            conn.paused = true;
            conn.connected = false;
        }
        Ok(())
    }

    fn resume_device(&self, id: &str) -> Result<()> {
        let mut state = self.enter("resume_device")?;
        state.calls.push(format!("resume_device {id}"));
        if let Some(conn) = state.connections.get_mut(id) {
            conn.paused = false;
        }
        Ok(())
    }

    fn connections(&self) -> Result<Vec<Connection>> {
        Ok(self
            .enter("connections")?
            .connections
            .values()
            .cloned()
            .collect())
    }

    fn ignores(&self, folder: &str) -> Result<Vec<String>> {
        let state = self.enter("ignores")?;
        if !state.folders.contains_key(folder) {
            return Err(no_folder(folder));
        }
        Ok(state.ignores.get(folder).cloned().unwrap_or_default())
    }

    fn set_ignores(&self, folder: &str, lines: &[String]) -> Result<()> {
        let mut state = self.enter("set_ignores")?;
        state.calls.push(format!("set_ignores {folder}"));
        if !state.folders.contains_key(folder) {
            return Err(no_folder(folder));
        }
        state.ignores.insert(folder.to_string(), lines.to_vec());
        Ok(())
    }

    fn status(&self, folder: &str) -> Result<FolderStatus> {
        let mut state = self.enter("status")?;
        if let Some(queue) = state.status_queue.get_mut(folder) {
            let next = if queue.len() > 1 {
                queue.pop_front()
            } else {
                queue.front().cloned()
            };
            if let Some(status) = next {
                return Ok(status);
            }
        }
        Ok(state.status.get(folder).cloned().unwrap_or_else(idle))
    }

    fn completion(&self, folder: &str, device: &str) -> Result<Completion> {
        let mut state = self.enter("completion")?;
        let key = (folder.to_string(), device.to_string());
        Ok(match state.completion.get_mut(&key) {
            Some(queue) if queue.len() > 1 => queue.pop_front().unwrap_or_else(complete),
            Some(queue) => queue.front().cloned().unwrap_or_else(complete),
            None => complete(),
        })
    }

    fn file_info(&self, folder: &str, path: &str) -> Result<Option<FileInfo>> {
        let state = self.enter("file_info")?;
        Ok(state
            .files
            .get(&(folder.to_string(), path.to_string()))
            .cloned())
    }

    fn rescan(&self, folder: &str) -> Result<()> {
        let mut state = self.enter("rescan")?;
        state.calls.push(format!("rescan {folder}"));
        Ok(())
    }

    fn events(&self, since: u64, _timeout: Duration) -> Result<Vec<Event>> {
        let state = self.enter("events")?;
        Ok(state
            .events
            .iter()
            .filter(|e| e.id > since)
            .cloned()
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripted_completion_and_failures() {
        let t = FakeTransport::new("ME");
        assert_eq!(t.device_id().unwrap(), "ME");
        assert_eq!(t.completion("f", "D").unwrap().percent, 100.0);
        t.queue_peer_need("f", "D", &[3, 1, 0]);
        let seen: Vec<u64> = (0..5)
            .map(|_| t.completion("f", "D").unwrap().need_items)
            .collect();
        assert_eq!(seen, [3, 1, 0, 0, 0]);

        assert!(t.set_ignores("f", &[]).is_err());
        t.fail_on("folders", "down");
        assert!(matches!(t.folders(), Err(Error::Transport(m)) if m == "down"));
        t.fail_clear();
        assert!(t.folders().unwrap().is_empty());

        let first = t.push_event(EventKind::Other("a".into()));
        t.push_event(EventKind::Other("b".into()));
        assert_eq!(t.events(first, Duration::ZERO).unwrap().len(), 1);
        t.set_connected("D", true);
        t.pause_device("D").unwrap();
        assert!(t.connections().unwrap()[0].paused);
    }
}
