//! The daemon core: cached state and the steps the loops run.
//!
//! Every loop of DESIGN.md §6 is a method here that does one step and
//! returns ([`Daemon::poll_events`], [`Daemon::tick`], [`Daemon::on_power`],
//! [`Daemon::run_mise_queue`]); `server` only wraps them in threads. Tests
//! call the steps directly with a fake transport, platform and clock.
//!
//! Locking rule: the state mutex is never held across a transport call, a
//! file read or a child process, so [`Daemon::freshness_summary`] always
//! answers from memory at once.

use crate::api::{
    ApiError, ContextInfo, ErrorCode, FileInfoReport, FileVersion, FreshnessSummary, HandoffSent,
    HandoffSummary, Level, PeerStatus, PlanSummary, Pong, Request, Response, RootKind, RootStatus,
    SessionState, SessionWatched, StalePeer, StatusReport, ToolInfo, TransportHealth,
};
use crate::clock::{Clock, SystemClock, age};
use crate::eventlog::{DEFAULT_MAX_BYTES, EventLog, LogEntry};
use crate::profiles::{OwnedProfile, profile_set};
use crate::runner::{Runner, SystemRunner, parse_version};
use roam_conflicts::GitRunner;
use roam_core::platform::{Platform, PowerEvent};
use roam_core::state::{Check, FolderState, Handoff, MachineState, PeerState};
use roam_core::transport::{EventKind, FolderSpec, Transport};
use roam_core::{Context, ContextKind, ControlConfig, Layout, paths};
use roam_profiles::Registry;
use roam_profiles::resolve::decl_home;
use roam_reconcile::desired::SyncRoot;
use roam_reconcile::freshness::Snapshot;
use roam_reconcile::{FolderKind, Freshness, Inputs, PeerFreshness, registry};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

/// How long a fresh `roam status` waits for the rescan it asked for.
pub const FRESH_WAIT: Duration = Duration::from_secs(3);
/// How long a rescan a fresh status started counts as its own.
const OWN_SCAN_SECS: i64 = 120;
const FRESH_POLL: Duration = Duration::from_millis(100);

/// Everything injectable, and the timings. `Options::default()` is what
/// `roam daemon` runs with.
#[derive(Clone)]
pub struct Options {
    pub clock: Arc<dyn Clock>,
    /// Runs `mise` and `<tool> --version`.
    pub runner: Arc<dyn Runner>,
    /// Refreshes a git index after an index conflict.
    pub git: Arc<dyn GitRunner + Send + Sync>,
    /// Whether a process still exists (sessions are forgotten when their
    /// agent is gone).
    pub pid_alive: Arc<dyn Fn(u32) -> bool + Send + Sync>,
    /// Formats a Unix time for messages; local `HH:MM` by default.
    pub time_format: Arc<dyn Fn(i64) -> String + Send + Sync>,
    /// How long sleep waits for peers (§11).
    pub handoff_budget: Duration,
    pub handoff_poll: Duration,
    /// Warn under this battery percentage when peers still need files.
    pub low_battery_percent: u8,
    pub battery_interval: Duration,
    /// A transcript merge waits until the session file has been quiet for
    /// this long.
    pub transcript_quiet: Duration,
    /// A conflict file that arrived from a peer is left to the machine
    /// that made it, unless it is still there after this long with that
    /// folder's peers offline.
    pub peer_conflict_wait: Duration,
    /// The state file is written at most this often…
    pub state_min_interval: Duration,
    /// …and at least this often, as a heartbeat.
    pub state_heartbeat: Duration,
    /// How old the cached transport data may get without an event.
    pub refresh_interval: Duration,
    /// The shortest time between two refreshes caused by events.
    pub refresh_min_interval: Duration,
    /// How often the config files are checked for local edits.
    pub watch_interval: Duration,
    pub versions_ttl: Duration,
    /// Tools whose `--version` goes into the state file.
    pub version_tools: Vec<String>,
    pub version_timeout: Duration,
    pub mise_timeout: Duration,
    /// Long-poll timeout of the event loop.
    pub events_timeout: Duration,
    pub tick_interval: Duration,
    /// Backoff after a failure: starts at `retry_min`, doubles to `retry_max`.
    pub retry_min: Duration,
    pub retry_max: Duration,
    pub log_max_bytes: u64,
    /// Shut down on SIGTERM and SIGINT. Process-wide, so tests leave it off.
    pub handle_signals: bool,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            clock: Arc::new(SystemClock),
            runner: Arc::new(SystemRunner),
            git: Arc::new(roam_conflicts::SystemGit),
            pid_alive: Arc::new(pid_alive),
            time_format: Arc::new(crate::clock::local_when),
            handoff_budget: Duration::from_secs(20),
            handoff_poll: Duration::from_millis(500),
            low_battery_percent: 10,
            battery_interval: Duration::from_secs(60),
            transcript_quiet: Duration::from_secs(5),
            peer_conflict_wait: Duration::from_secs(600),
            state_min_interval: Duration::from_secs(5),
            state_heartbeat: Duration::from_secs(600),
            refresh_interval: Duration::from_secs(10),
            refresh_min_interval: Duration::from_secs(1),
            watch_interval: Duration::from_secs(2),
            versions_ttl: Duration::from_secs(3600),
            version_tools: ["mise", "claude", "codex", "syncthing"]
                .map(String::from)
                .to_vec(),
            version_timeout: Duration::from_secs(10),
            mise_timeout: Duration::from_secs(900),
            events_timeout: Duration::from_secs(30),
            tick_interval: Duration::from_secs(1),
            retry_min: Duration::from_secs(2),
            retry_max: Duration::from_secs(60),
            log_max_bytes: DEFAULT_MAX_BYTES,
            handle_signals: true,
        }
    }
}

/// Whether process `pid` exists (`kill(pid, 0)`).
fn pid_alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    // SAFETY: signal 0 sends nothing; it only checks that the process exists.
    let result = unsafe { libc::kill(pid, 0) };
    result == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // A thread that panicked while holding the lock left plain data behind.
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn secs(duration: Duration) -> i64 {
    i64::try_from(duration.as_secs()).unwrap_or(i64::MAX)
}

pub(crate) fn files(n: u64) -> String {
    if n == 1 {
        "1 file".to_string()
    } else {
        format!("{n} files")
    }
}

fn conflicts_text(n: u64) -> String {
    if n == 1 {
        "1 conflict".to_string()
    } else {
        format!("{n} conflicts")
    }
}

pub(crate) fn dir_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// The machine a device ID belongs to. Accepts a short ID (the first seven
/// characters), as conflict file names and `modified_by` carry.
pub(crate) fn machine_of(control: &ControlConfig, device: &str) -> Option<String> {
    if device.is_empty() {
        return None;
    }
    control
        .machines
        .iter()
        .find(|(_, entry)| {
            entry.syncthing == device || (device.len() >= 7 && entry.syncthing.starts_with(device))
        })
        .map(|(name, _)| name.clone())
}

/// Set once; wakes every waiting loop.
#[derive(Default)]
pub(crate) struct Shutdown {
    flag: Mutex<bool>,
    wake: Condvar,
}

impl Shutdown {
    pub(crate) fn set(&self) {
        *lock(&self.flag) = true;
        self.wake.notify_all();
    }

    pub(crate) fn is_set(&self) -> bool {
        *lock(&self.flag)
    }

    /// Wait up to `duration`; true once shutdown was asked for.
    pub(crate) fn wait(&self, duration: Duration) -> bool {
        let guard = lock(&self.flag);
        let (guard, _) = self
            .wake
            .wait_timeout_while(guard, duration, |set| !*set)
            .unwrap_or_else(|e| e.into_inner());
        *guard
    }
}

/// A folder this machine should sync.
#[derive(Debug, Clone)]
pub(crate) struct Folder {
    pub spec: FolderSpec,
    pub kind: FolderKind,
    /// The transport has it (the last plan did not skip it).
    pub active: bool,
    pub waiting: bool,
    pub skipped: Option<String>,
}

/// A conflict file that arrived from a peer.
#[derive(Debug, Clone)]
pub(crate) struct Waiting {
    pub root: PathBuf,
    pub first_seen: i64,
}

#[derive(Debug, Clone)]
pub(crate) struct Session {
    pub agent: String,
    pub path: PathBuf,
    pub pid: u32,
    pub notify: bool,
    /// The transcript's version when the session was loaded.
    pub baseline: Option<String>,
    /// Sticky once seen: the machine that continued it, and when.
    pub stale: Option<(String, i64)>,
    pub notified: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MiseJob {
    pub configs: Vec<PathBuf>,
    pub dir: PathBuf,
    pub context: String,
}

type Signature = Vec<(PathBuf, Option<(SystemTime, u64)>)>;

#[derive(Default)]
pub(crate) struct State {
    // Event loop.
    pub cursor: u64,
    pub primed: bool,
    // Transport health.
    pub transport_error: Option<String>,
    pub transport_since: Option<i64>,
    pub own_device: Option<String>,
    // What the last reconcile computed.
    pub control: ControlConfig,
    pub folders: Vec<Folder>,
    pub roots: Vec<SyncRoot>,
    pub owned: Vec<OwnedProfile>,
    pub context_paths: Vec<PathBuf>,
    pub have_desired: bool,
    pub plan: Option<PlanSummary>,
    pub last_reconcile: Option<i64>,
    pub reconcile_error: Option<String>,
    pub needs_reconcile: bool,
    pub retry_at: Option<i64>,
    pub backoff: u64,
    watch: Option<Signature>,
    last_watch: Option<i64>,
    // Cached transport data.
    pub snapshot: Option<Snapshot>,
    /// Rescans a fresh status started on an idle folder: folder ID → when,
    /// and its status just before. While one runs, its scan is not news.
    pub own_scans: BTreeMap<String, (i64, roam_core::transport::FolderStatus)>,
    pub snapshot_at: i64,
    pub refresh_wanted: bool,
    pub next_refresh: i64,
    pub last_refresh: Option<i64>,
    pub refresh_backoff: u64,
    pub peer_states: BTreeMap<String, MachineState>,
    /// Device ID → when it last connected or disconnected.
    pub last_seen: BTreeMap<String, i64>,
    /// Device ID → when it last went from connected to disconnected, while
    /// this daemon ran.
    pub last_disconnect: BTreeMap<String, i64>,
    pub handoff: Option<Handoff>,
    /// Sync root path → pending conflicts.
    pub conflicts: BTreeMap<PathBuf, u64>,
    // Conflict files.
    pub scan_wanted: bool,
    pub peer_conflicts: BTreeMap<PathBuf, Waiting>,
    /// Syncthing temp files a failed or superseded item may have left:
    /// path → (folder ID, when it was noted).
    pub temp_candidates: BTreeMap<PathBuf, (String, i64)>,
    /// Git repositories (their `.git`) waiting for the objects of refs
    /// that arrived, the refs last verified in each, and the rescans asked
    /// for after a failed pull or a local ref change.
    pub git_waiting: BTreeMap<PathBuf, crate::gitrefs::GitWaiting>,
    pub git_verified: BTreeMap<PathBuf, BTreeMap<String, String>>,
    pub git_rescans: BTreeMap<PathBuf, crate::gitrefs::GitRescan>,
    pub git_unavailable: bool,
    pub last_temp_check: Option<i64>,
    /// Directories an item was pulled into: dir → (sync root, when). The
    /// fallback sweep looks there for conflict copies.
    pub pulled_dirs: BTreeMap<PathBuf, (PathBuf, i64)>,
    pub last_pulled_sweep: Option<i64>,
    /// Folder copies (`<dir>.sync-conflict-…/`) already reported.
    pub dir_conflicts: BTreeSet<PathBuf>,
    /// Counts pull events; a folder whose last one is newer than the
    /// snapshot is not reported in sync before the next refresh.
    pub pull_seq: u64,
    pub folder_pulls: BTreeMap<String, u64>,
    pub snapshot_seq: u64,
    /// Transcript conflicts waiting for the session to go quiet → sync root.
    pub deferred: BTreeMap<PathBuf, PathBuf>,
    pub sessions: BTreeMap<String, Session>,
    pub mise_queue: VecDeque<MiseJob>,
    /// Wire every context on this machine at the next tick.
    pub wire_all: bool,
    /// Contexts whose `roam.toml` arrived: wire them at the next tick.
    pub wire_pending: BTreeSet<PathBuf>,
    pub versions: BTreeMap<String, String>,
    pub versions_at: Option<i64>,
    pub battery_notified: bool,
    pub last_battery: Option<i64>,
    last_written: Option<MachineState>,
    last_write: Option<i64>,
}

impl State {
    pub(crate) fn want_reconcile(&mut self) {
        self.needs_reconcile = true;
        self.retry_at = None;
    }

    /// A pull event for `folder` came after the cached snapshot was read.
    pub(crate) fn pulled_since_snapshot(&self, folder: &str) -> bool {
        self.folder_pulls
            .get(folder)
            .is_some_and(|seq| *seq > self.snapshot_seq)
    }

    /// `folder` must not be called in sync whatever the transport says: a
    /// pull came after the snapshot, or a git repository in it waits for
    /// the objects of a ref that arrived.
    pub(crate) fn held(&self, folder: &str) -> bool {
        self.pulled_since_snapshot(folder)
            || self
                .git_waiting
                .values()
                .any(|w| w.folder == folder && !w.given_up)
    }

    /// Repositories of `folder` given up on: still missing objects.
    pub(crate) fn git_given_up(&self, folder: &str) -> Vec<String> {
        self.git_waiting
            .iter()
            .filter(|(_, w)| w.folder == folder && w.given_up)
            .map(|(dir, w)| crate::gitrefs::repo_name(&w.root, dir))
            .collect()
    }

    /// The deepest folder that contains `path`.
    pub(crate) fn folder_of(&self, path: &Path) -> Option<&Folder> {
        self.folders
            .iter()
            .filter(|f| path.starts_with(&f.spec.path))
            .max_by_key(|f| f.spec.path.components().count())
    }

    /// This device's ID: the transport's word, else the control config's.
    pub(crate) fn own_device(&self, machine: &str) -> Option<String> {
        self.own_device.clone().or_else(|| {
            self.control
                .machines
                .get(machine)
                .map(|e| e.syncthing.clone())
        })
    }
}

pub(crate) struct Inner {
    pub layout: Layout,
    pub transport: Arc<dyn Transport>,
    pub platform: Arc<dyn Platform>,
    pub opts: Options,
    pub machine: String,
    pub started: i64,
    pub log: EventLog,
    pub state: Mutex<State>,
    pub shutdown: Shutdown,
    reconcile_lock: Mutex<()>,
    tick_lock: Mutex<()>,
    write_lock: Mutex<()>,
    pub conflict_lock: Mutex<()>,
    pub mise_lock: Mutex<()>,
}

/// The daemon. Cheap to clone; every clone is the same daemon.
#[derive(Clone)]
pub struct Daemon {
    pub(crate) inner: Arc<Inner>,
}

fn is_transport_error(error: &roam_reconcile::Error) -> bool {
    use roam_reconcile::Error as E;
    matches!(
        error,
        E::Core(roam_core::Error::Transport(_))
            | E::Apply {
                source: roam_core::Error::Transport(_),
                ..
            }
    )
}

fn walk(dir: &Path, depth: u32, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if depth > 1 && path.is_dir() {
            walk(&path, depth - 1, out);
        }
        out.push(path);
    }
}

fn summarize(actions: &[String]) -> String {
    let mut parts: Vec<String> = actions.iter().take(3).cloned().collect();
    if actions.len() > 3 {
        parts.push(format!("and {} more", actions.len() - 3));
    }
    parts.join(", ")
}

impl Daemon {
    /// A daemon for this machine. Fails only when the machine has no name
    /// yet (`roam setup`) or `~/.roam/local` cannot be created; a transport
    /// that is down is not an error, now or later.
    pub fn new(
        layout: &Layout,
        transport: Arc<dyn Transport>,
        platform: Arc<dyn Platform>,
        options: Options,
    ) -> crate::Result<Daemon> {
        let machine = layout.require_machine_name()?;
        crate::server::private_dir(&layout.local_dir())?;
        let started = options.clock.now();
        let control = layout.load_control().unwrap_or_default();
        let mut state = State {
            needs_reconcile: true,
            scan_wanted: true,
            wire_all: true,
            ..State::default()
        };
        // Keep what the last run knew: the handoff record, and when peers
        // were last seen and last disconnected.
        if let Ok(Some(old)) = layout.load_machine_state(&machine) {
            state.handoff = old.handoff;
            for folder in old.folders.values() {
                for (peer, peer_state) in &folder.peers {
                    let device = control.machines.get(peer).map(|e| e.syncthing.clone());
                    let Some(device) = device else { continue };
                    if let Some(seen) = peer_state.last_seen {
                        let entry = state.last_seen.entry(device.clone()).or_insert(seen);
                        *entry = (*entry).max(seen);
                    }
                    if let Some(gone) = peer_state.last_disconnect {
                        let entry = state.last_disconnect.entry(device).or_insert(gone);
                        *entry = (*entry).max(gone);
                    }
                }
            }
        }
        state.control = control;
        Ok(Daemon {
            inner: Arc::new(Inner {
                layout: layout.clone(),
                transport,
                platform,
                log: EventLog::new(EventLog::path(layout), options.log_max_bytes),
                opts: options,
                machine,
                started,
                state: Mutex::new(state),
                shutdown: Shutdown::default(),
                reconcile_lock: Mutex::new(()),
                tick_lock: Mutex::new(()),
                write_lock: Mutex::new(()),
                conflict_lock: Mutex::new(()),
                mise_lock: Mutex::new(()),
            }),
        })
    }

    pub fn machine(&self) -> &str {
        &self.inner.machine
    }

    pub fn layout(&self) -> &Layout {
        &self.inner.layout
    }

    /// Ask every loop to stop; [`Daemon::serve`] then returns.
    pub fn shutdown(&self) {
        self.inner.shutdown.set();
    }

    pub fn is_shutting_down(&self) -> bool {
        self.inner.shutdown.is_set()
    }

    pub(crate) fn now(&self) -> i64 {
        self.inner.opts.clock.now()
    }

    pub(crate) fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.inner.state)
    }

    pub(crate) fn time(&self, at: i64) -> String {
        (self.inner.opts.time_format)(at)
    }

    /// Append to the event log. Best effort: a full disk must not stop
    /// the daemon.
    pub(crate) fn log(&self, kind: &str, text: impl Into<String>) {
        let _ = self.inner.log.append(&LogEntry {
            at: self.now(),
            kind: kind.to_string(),
            text: text.into(),
        });
    }

    fn next_backoff(&self, current: u64) -> u64 {
        let min = self.inner.opts.retry_min.as_secs().max(1);
        let max = self.inner.opts.retry_max.as_secs().max(min);
        if current == 0 {
            min
        } else {
            current.saturating_mul(2).min(max)
        }
    }

    // ------------------------------------------------- transport health

    pub(crate) fn transport_down(&self, message: &str) {
        let now = self.now();
        let changed = {
            let mut st = self.state();
            let changed = st.transport_error.is_none();
            if changed {
                st.transport_since = Some(now);
            }
            st.transport_error = Some(message.to_string());
            changed
        };
        if changed {
            self.log("transport", format!("unreachable: {message}"));
        }
    }

    pub(crate) fn transport_up(&self) {
        let now = self.now();
        let changed = {
            let mut st = self.state();
            let changed = st.transport_error.take().is_some();
            if changed {
                st.transport_since = Some(now);
                st.want_reconcile();
                st.refresh_wanted = true;
                st.next_refresh = 0;
                st.scan_wanted = true;
            }
            changed
        };
        if changed {
            self.log("transport", "reachable again");
        }
    }

    // ------------------------------------------------------ event loop

    /// One step of the event loop: wait up to `timeout` for transport
    /// events and handle them. Returns how many were handled.
    ///
    /// The first successful call only finds the newest event ID, so a
    /// daemon that starts does not replay the transport's backlog (the
    /// start-up scan covers what happened before). When IDs go backwards
    /// the transport restarted: the cursor returns to 0 and the next call
    /// reads its events from the beginning.
    pub fn poll_events(&self, timeout: Duration) -> roam_core::Result<usize> {
        let transport = &self.inner.transport;
        let (since, primed) = {
            let st = self.state();
            (st.cursor, st.primed)
        };
        if !primed {
            return match transport.events(0, Duration::ZERO) {
                Ok(events) => {
                    self.transport_up();
                    let mut st = self.state();
                    st.cursor = events.iter().map(|e| e.id).max().unwrap_or(0);
                    st.primed = true;
                    Ok(0)
                }
                Err(e) => {
                    self.transport_down(&e.to_string());
                    Err(e)
                }
            };
        }
        let events = match transport.events(since, timeout) {
            Ok(events) => events,
            Err(e) => {
                self.transport_down(&e.to_string());
                return Err(e);
            }
        };
        self.transport_up();
        let mut cursor = since;
        let mut handled = 0;
        for event in &events {
            if event.id <= cursor {
                {
                    let mut st = self.state();
                    st.cursor = 0;
                    st.want_reconcile();
                    st.scan_wanted = true;
                    st.refresh_wanted = true;
                }
                self.log("transport", "restarted; reading its events from the start");
                return Ok(handled);
            }
            self.handle_event(&event.kind);
            cursor = event.id;
            handled += 1;
            self.state().cursor = cursor;
        }
        Ok(handled)
    }

    /// React to one transport event.
    pub fn handle_event(&self, kind: &EventKind) {
        match kind {
            // Syncthing v2 keeps several connections per device and reports
            // each one: the device's overall state comes from the next
            // refresh, which notes and logs each transition once.
            EventKind::DeviceConnected { .. } | EventKind::DeviceDisconnected { .. } => {
                let mut st = self.state();
                st.refresh_wanted = true;
                st.next_refresh = 0;
            }
            EventKind::ItemFinished {
                folder,
                path,
                error,
            } => {
                self.note_pull(folder);
                self.temp_candidate(folder, path);
                if error.is_some() {
                    self.git_sender(folder, path, true);
                } else {
                    self.git_arrived(folder, path);
                }
                // Syncthing makes a conflict copy, which roam keeps out of
                // sync and so never hears of, as it pulls the winner.
                self.copies_beside(folder, path);
                if error.is_none() {
                    self.item_changed(folder, path, true);
                }
            }
            EventKind::LocalChange { folder, path } => {
                self.temp_candidate(folder, path);
                self.git_sender(folder, path, false);
                self.item_changed(folder, path, false);
            }
            EventKind::FolderCompletion { .. } | EventKind::FolderState { .. } => {
                self.state().refresh_wanted = true;
            }
            // The user changed Syncthing's folders (removed the one that
            // kept a context out, say): plan again, or the context stays
            // skipped until something else asks (found on real machines).
            EventKind::Other(name) if name == "ConfigSaved" => {
                let mut st = self.state();
                if st.folders.iter().any(|f| f.skipped.is_some()) {
                    st.want_reconcile();
                }
            }
            EventKind::Other(_) => {}
        }
    }

    fn item_changed(&self, folder_id: &str, rel: &str, from_peer: bool) {
        let rel = rel.trim_matches('/');
        let (root, kind) = {
            let mut st = self.state();
            st.refresh_wanted = true;
            let Some(folder) = st.folders.iter().find(|f| f.spec.id == folder_id) else {
                return;
            };
            let found = (folder.spec.path.clone(), folder.kind);
            let config = match found.1 {
                FolderKind::Control => {
                    rel == paths::CONFIG_FILE
                        || ["contexts/", "adapters/", "profiles/"]
                            .iter()
                            .any(|dir| rel.starts_with(dir))
                }
                _ => rel == ".roam/roam.toml" || rel.ends_with("/.roam/roam.toml"),
            };
            if config {
                st.want_reconcile();
                if from_peer {
                    match found.1 {
                        FolderKind::Control if rel.starts_with("adapters/") => st.wire_all = true,
                        FolderKind::Control => {}
                        _ => {
                            let file = found.0.join(rel);
                            if let Some(ctx) = file.parent().and_then(Path::parent) {
                                st.wire_pending.insert(ctx.to_path_buf());
                            }
                        }
                    }
                }
            }
            found
        };
        let path = root.join(rel);
        if roam_conflicts::is_conflict(&path) {
            self.conflict_seen(&root, &path, from_peer);
            return;
        }
        if from_peer {
            if kind == FolderKind::SyncRoot {
                self.mise_arrived(&root, rel);
            }
            self.session_file_arrived(&path);
        }
    }

    // ------------------------------------------------------------ tick

    /// One step of the housekeeping loop. Cheap when nothing is due; the
    /// first call reconciles, scans for conflicts and writes the state
    /// file. Everything is paced by the injectable clock.
    pub fn tick(&self) {
        let _guard = lock(&self.inner.tick_lock);
        let now = self.now();
        self.check_watch(now);
        let due = {
            let st = self.state();
            st.needs_reconcile && st.retry_at.is_none_or(|at| now >= at)
        };
        if due {
            self.reconcile_now();
        }
        self.wire();
        let scan = {
            let mut st = self.state();
            let scan = st.scan_wanted && st.have_desired;
            if scan {
                st.scan_wanted = false;
            }
            scan
        };
        if scan {
            self.scan_conflicts();
        }
        self.check_waiting_conflicts(now);
        self.clean_temps(now);
        self.sweep_pulled_dirs(now);
        self.run_git_rescans(now);
        self.check_git_waiting(now);
        let refresh = {
            let st = self.state();
            let min = secs(self.inner.opts.refresh_min_interval);
            now >= st.next_refresh
                || (st.refresh_wanted
                    && st.transport_error.is_none()
                    && st.last_refresh.is_none_or(|at| now - at >= min))
        };
        if refresh {
            self.refresh();
        }
        self.forget_dead_sessions();
        self.check_battery(now);
        self.refresh_versions(now);
        self.write_state(false);
    }

    fn signature(&self, contexts: &[PathBuf]) -> Signature {
        let layout = &self.inner.layout;
        let mut found = vec![layout.control_config()];
        for dir in [
            layout.contexts_dir(),
            layout.adapters_dir(),
            layout.control_dir.join("profiles"),
        ] {
            walk(&dir, 2, &mut found);
        }
        found.extend(contexts.iter().map(|path| paths::context_config(path)));
        found.sort();
        found.dedup();
        found
            .into_iter()
            .map(|path| {
                let stamp = std::fs::metadata(&path).ok().map(|meta| {
                    if meta.is_dir() {
                        // Only that it exists: a folder's time changes
                        // with every file written into it.
                        (SystemTime::UNIX_EPOCH, 0)
                    } else {
                        (
                            meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                            meta.len(),
                        )
                    }
                });
                (path, stamp)
            })
            .collect()
    }

    /// Notice local edits to the control config, the registry, adapters
    /// and context files.
    fn check_watch(&self, now: i64) {
        let contexts = {
            let st = self.state();
            let interval = secs(self.inner.opts.watch_interval);
            if st.last_watch.is_some_and(|at| now - at < interval) {
                return;
            }
            st.context_paths.clone()
        };
        let signature = self.signature(&contexts);
        let mut st = self.state();
        st.last_watch = Some(now);
        if st.watch.as_ref().is_some_and(|old| *old != signature) {
            st.want_reconcile();
        }
        st.watch = Some(signature);
    }

    // ------------------------------------------------------- reconcile

    /// Reconcile now: registry, desired state, plan, apply. Never fails:
    /// the summary says what was done or why not, and a failure is retried
    /// with backoff by [`Daemon::tick`].
    pub fn reconcile_now(&self) -> PlanSummary {
        let inner = &*self.inner;
        let _guard = lock(&inner.reconcile_lock);
        self.state().needs_reconcile = false;
        let mut warnings = Vec::new();
        let adapters = match Registry::load(&inner.layout) {
            Ok(adapters) => adapters,
            Err(e) => {
                warnings.push(format!("adapters: {e}"));
                Registry::built_in()
            }
        };
        for problem in &adapters.problems {
            warnings.push(format!("{}: {}", problem.path.display(), problem.message));
        }
        let set = profile_set(&inner.layout, &adapters);
        warnings.extend(set.warnings.iter().cloned());

        // The desired state needs no transport, so the folders are known
        // even while it is down.
        let computed = registry::sync(&inner.layout, &inner.machine)
            .and_then(|_| Inputs::load(&inner.layout, set.profiles, set.default_profiles))
            .and_then(|inputs| {
                let desired = roam_reconcile::desired(&inputs)?;
                Ok((inputs, desired))
            });
        let (inputs, desired) = match computed {
            Ok(computed) => computed,
            Err(e) => return self.reconcile_failed(e.to_string(), false, warnings),
        };
        let context_paths: Vec<PathBuf> = registry::entries(&inner.layout)
            .map(|entries| entries.into_iter().map(|e| e.path).collect())
            .unwrap_or_default();
        {
            let mut st = self.state();
            st.control = inputs.control.clone();
            st.roots = inputs.roots.clone();
            st.owned = set.owned;
            st.context_paths = context_paths.clone();
            let old = std::mem::take(&mut st.folders);
            st.folders = desired
                .folders
                .iter()
                .map(|f| Folder {
                    spec: f.spec.clone(),
                    kind: f.kind,
                    active: old.iter().any(|o| o.active && o.spec.id == f.spec.id),
                    waiting: false,
                    skipped: None,
                })
                .collect();
            st.have_desired = true;
        }

        let transport = inner.transport.as_ref();
        let plan = match roam_reconcile::plan(&desired, transport) {
            Ok(plan) => plan,
            Err(e) => {
                return self.reconcile_failed(e.to_string(), is_transport_error(&e), warnings);
            }
        };
        if let Err(e) = roam_reconcile::apply(&plan, &desired, transport) {
            return self.reconcile_failed(e.to_string(), is_transport_error(&e), warnings);
        }
        self.transport_up();
        let own_device = transport.device_id().ok();

        warnings.extend(plan.warnings.iter().cloned());
        warnings.dedup();
        let summary = PlanSummary {
            actions: plan.actions.iter().map(|a| a.to_string()).collect(),
            waiting_first_sync: plan.waiting_first_sync.clone(),
            skipped: plan
                .skipped
                .iter()
                .map(|s| format!("{}: {}", s.path.display(), s.reason))
                .collect(),
            warnings,
            applied: true,
            error: None,
        };
        let signature = self.signature(&context_paths);
        let now = self.now();
        {
            let mut st = self.state();
            for folder in &mut st.folders {
                let skipped = plan.skipped.iter().find(|s| s.id == folder.spec.id);
                folder.skipped = skipped.map(|s| s.reason.to_string());
                folder.active = skipped.is_none();
                folder.waiting = plan.waiting_first_sync.contains(&folder.spec.path);
            }
            if own_device.is_some() {
                st.own_device = own_device;
            }
            st.plan = Some(summary.clone());
            st.last_reconcile = Some(now);
            st.reconcile_error = None;
            st.retry_at = None;
            st.backoff = 0;
            st.refresh_wanted = true;
            st.next_refresh = 0;
            st.watch = Some(signature);
        }
        if !summary.actions.is_empty() {
            self.log("reconcile", summarize(&summary.actions));
        }
        summary
    }

    fn reconcile_failed(
        &self,
        message: String,
        transport: bool,
        warnings: Vec<String>,
    ) -> PlanSummary {
        if transport {
            self.transport_down(&message);
        }
        let now = self.now();
        let changed = {
            let mut st = self.state();
            st.needs_reconcile = true;
            st.backoff = self.next_backoff(st.backoff);
            st.retry_at = Some(now.saturating_add(i64::try_from(st.backoff).unwrap_or(i64::MAX)));
            let error = (!transport).then(|| message.clone());
            let changed = error.is_some() && st.reconcile_error != error;
            st.reconcile_error = error;
            changed
        };
        if changed {
            self.log("reconcile", format!("failed: {message}"));
        }
        PlanSummary {
            warnings,
            applied: false,
            error: Some(message),
            ..PlanSummary::default()
        }
    }

    // --------------------------------------------------------- refresh

    fn pending_conflicts(&self) -> Option<BTreeMap<PathBuf, u64>> {
        let store = roam_conflicts::Store::at(self.inner.layout.conflicts_dir());
        let mut counts = BTreeMap::new();
        for record in store.pending().ok()? {
            *counts.entry(record.sync_root).or_insert(0) += 1;
        }
        Some(counts)
    }

    /// Read the transport and the peers' state files into the cache.
    /// False when the transport could not be read.
    pub fn refresh(&self) -> bool {
        let inner = &*self.inner;
        let now = self.now();
        let (specs, peers): (Vec<FolderSpec>, Vec<String>) = {
            let st = self.state();
            (
                st.folders
                    .iter()
                    .filter(|f| f.active)
                    .map(|f| f.spec.clone())
                    .collect(),
                st.control
                    .machines
                    .keys()
                    .filter(|name| **name != inner.machine)
                    .cloned()
                    .collect(),
            )
        };
        let transport = inner.transport.as_ref();
        // Pull events up to here are covered by the snapshot read below.
        let seq = self.state().pull_seq;
        let snapshot = match Snapshot::take(transport, &specs) {
            Ok(snapshot) => snapshot,
            Err(e) => {
                // A folder the transport no longer has is not an outage:
                // the next reconcile puts it back.
                let down = specs.is_empty() || transport.connections().is_err();
                if down {
                    self.transport_down(&e.to_string());
                }
                let mut st = self.state();
                if !down {
                    st.want_reconcile();
                }
                st.refresh_backoff = self.next_backoff(st.refresh_backoff);
                st.last_refresh = Some(now);
                st.next_refresh =
                    now.saturating_add(i64::try_from(st.refresh_backoff).unwrap_or(i64::MAX));
                return false;
            }
        };
        self.transport_up();
        let own_device = transport.device_id().ok();
        let peer_states: BTreeMap<String, MachineState> = peers
            .into_iter()
            .filter_map(|name| {
                let state = inner.layout.load_machine_state(&name).ok()??;
                Some((name, state))
            })
            .collect();
        let conflicts = self.pending_conflicts();

        let mut st = self.state();
        let mut transitions = Vec::new();
        for connection in &snapshot.connections {
            let was = st.snapshot.as_ref().and_then(|old| {
                old.connections
                    .iter()
                    .find(|c| c.device == connection.device)
                    .map(|c| c.connected)
            });
            // Noted on a change only: bumping it on every refresh would
            // rewrite, and so sync, the state file all day.
            let changed = was != Some(connection.connected);
            if changed && (connection.connected || was == Some(true)) {
                st.last_seen.insert(connection.device.clone(), now);
            }
            if changed && was == Some(true) && !connection.connected {
                st.last_disconnect.insert(connection.device.clone(), now);
            }
            if changed
                && was.is_some()
                && let Some(name) = machine_of(&st.control, &connection.device)
            {
                transitions.push((name, connection.connected));
            }
        }
        if own_device.is_some() {
            st.own_device = own_device;
        }
        st.peer_states = peer_states;
        if let Some(conflicts) = conflicts {
            st.conflicts = conflicts;
        }
        let mut snapshot = snapshot;
        st.own_scans
            .retain(|_, (at, _)| now.saturating_sub(*at) < OWN_SCAN_SECS);
        for folder in &mut snapshot.folders {
            match folder.status.state.as_str() {
                // Still the scan a fresh status started on an idle folder:
                // the answer from before it stands (see `status_fresh`).
                "scanning" => {
                    if let Some((_, before)) = st.own_scans.get(&folder.id) {
                        folder.status = before.clone();
                    }
                }
                "idle" => {
                    st.own_scans.remove(&folder.id);
                }
                _ => {}
            }
        }
        st.snapshot = Some(snapshot);
        st.snapshot_at = now;
        st.snapshot_seq = st.snapshot_seq.max(seq);
        st.refresh_wanted = false;
        st.refresh_backoff = 0;
        st.last_refresh = Some(now);
        st.next_refresh = now.saturating_add(secs(inner.opts.refresh_interval));
        drop(st);
        for (name, connected) in transitions {
            let what = if connected {
                "connected"
            } else {
                "disconnected"
            };
            self.log("peer", format!("{name} {what}"));
        }
        true
    }

    // ------------------------------------------------------ state file

    /// When a peer was last seen. For a connected peer that is when it
    /// connected, as the daemon noted it: the transport's own value moves
    /// on every read while connected, and copying it would rewrite (and
    /// re-sync) the state file all day.
    fn last_seen(st: &State, snapshot: &Snapshot, device: &str) -> Option<i64> {
        let connection = snapshot.connections.iter().find(|c| c.device == device);
        let ours = st.last_seen.get(device).copied();
        match connection {
            Some(c) if c.connected => ours.or(c.last_seen),
            Some(c) => c.last_seen.max(ours),
            None => ours,
        }
    }

    fn build_state(&self, st: &State, now: i64) -> MachineState {
        let mut out = MachineState {
            machine: self.inner.machine.clone(),
            updated: now,
            handoff: st.handoff.clone(),
            versions: st.versions.clone(),
            ..MachineState::default()
        };
        if let Some(snapshot) = &st.snapshot {
            for sync in &snapshot.folders {
                let Some(folder) = st.folders.iter().find(|f| f.spec.id == sync.id) else {
                    continue;
                };
                // The state file lives in the control folder: recording how
                // much of that folder the peers have would change the file,
                // which changes what they need, without end.
                if folder.kind == FolderKind::Control {
                    continue;
                }
                let mut peers = BTreeMap::new();
                for device in &sync.devices {
                    let Some(name) = machine_of(&st.control, device) else {
                        continue;
                    };
                    let completion = sync.completion.get(device);
                    peers.insert(
                        name,
                        PeerState {
                            percent: completion.map_or(0.0, |c| c.percent),
                            need_items: completion.map_or(0, |c| c.need_items),
                            last_seen: Self::last_seen(st, snapshot, device),
                            last_disconnect: st.last_disconnect.get(device).copied(),
                        },
                    );
                }
                out.folders.insert(
                    sync.id.clone(),
                    FolderState {
                        path: folder.spec.path.display().to_string(),
                        peers,
                        need_items: sync.status.need_items,
                        conflicts: st.conflicts.get(&folder.spec.path).copied().unwrap_or(0),
                    },
                );
            }
        }
        out.checks.insert(
            "transport".to_string(),
            Check {
                ok: st.transport_error.is_none(),
                detail: st
                    .transport_error
                    .clone()
                    .unwrap_or_else(|| "reachable".to_string()),
                fix: None,
                unknown: false,
            },
        );
        out
    }

    /// Write this machine's state file if something changed (at most every
    /// `state_min_interval`), as a heartbeat every `state_heartbeat`, or
    /// now with `force`. `logins` and the other machines' `checks` in the
    /// file are kept. Returns whether it was written.
    pub fn write_state(&self, force: bool) -> bool {
        let inner = &*self.inner;
        // Writers (the tick and a sleep handoff) read, merge and compare
        // before saving: one at a time, or an older state could land last.
        let _guard = lock(&inner.write_lock);
        let now = self.now();
        let (mut state, last_written, last_write) = {
            let st = self.state();
            (
                self.build_state(&st, now),
                st.last_written.clone(),
                st.last_write,
            )
        };
        let since = last_write.map(|at| now - at);
        if !force && since.is_some_and(|s| s < secs(inner.opts.state_min_interval)) {
            return false;
        }
        if let Ok(Some(old)) = inner.layout.load_machine_state(&inner.machine) {
            state.logins = old.logins;
            for (name, check) in old.checks {
                state.checks.entry(name).or_insert(check);
            }
        }
        let mut compare = state.clone();
        compare.updated = 0;
        let changed = last_written.as_ref() != Some(&compare);
        let heartbeat = since.is_none_or(|s| s >= secs(inner.opts.state_heartbeat));
        if !(force || changed || heartbeat) {
            return false;
        }
        if let Err(e) = inner.layout.save_machine_state(&state) {
            if last_written.is_some() {
                self.log("daemon", format!("could not write the state file: {e}"));
            }
            return false;
        }
        {
            let mut st = self.state();
            st.last_written = Some(compare);
            st.last_write = Some(now);
        }
        // Don't wait for the transport's file watcher: it misses a write
        // made while the folder (re)starts, for example right after its
        // ignores were set, and the next full scan can be an hour away.
        // Seen on a real Mac: the first state file of a machine that had
        // just joined stayed unsent. Best effort.
        let layout = &inner.layout;
        if let Ok(file) = layout
            .machine_state_file(&inner.machine)
            .strip_prefix(&layout.control_dir)
        {
            let _ = inner.transport.rescan_sub(
                &roam_core::transport::folder_id(&layout.control_dir),
                &file.to_string_lossy(),
            );
        }
        true
    }

    // ------------------------------------------------------- freshness

    /// The §11 state of every peer for the folders `wanted` selects, from
    /// the cache.
    fn peers(&self, st: &State, wanted: &dyn Fn(&str) -> bool) -> Vec<PeerFreshness> {
        let Some(snapshot) = &st.snapshot else {
            return Vec::new();
        };
        let mut connections = snapshot.connections.clone();
        for connection in &mut connections {
            if connection.last_seen.is_none() {
                connection.last_seen = st.last_seen.get(&connection.device).copied();
            }
            if connection.last_disconnect.is_none() {
                connection.last_disconnect = st.last_disconnect.get(&connection.device).copied();
            }
        }
        let subset = Snapshot {
            connections,
            folders: snapshot
                .folders
                .iter()
                .filter(|f| wanted(&f.id))
                .cloned()
                .map(|mut f| {
                    f.status.need_items = pulling(&f.status, st.held(&f.id));
                    f
                })
                .collect(),
        };
        roam_reconcile::freshness(
            &self.inner.machine,
            &st.control,
            &subset,
            None,
            &st.peer_states,
        )
    }

    /// One line about the folder that contains `dir` (every synced folder
    /// without `dir`), for the shell hook and the status line. Answers
    /// from cached state: no transport call, no file read.
    pub fn freshness_summary(&self, dir: Option<&Path>) -> FreshnessSummary {
        let now = self.now();
        let st = self.state();
        let folders: Vec<&Folder> = match dir {
            Some(dir) => st.folder_of(dir).into_iter().collect(),
            None => st
                .folders
                .iter()
                .filter(|f| f.kind != FolderKind::Control)
                .collect(),
        };
        let mut out = FreshnessSummary {
            level: Level::None,
            folder: dir.and(folders.first().map(|f| dir_name(&f.spec.path))),
            line: String::new(),
            short: String::new(),
            receiving: 0,
            sending: 0,
            conflicts: folders
                .iter()
                .filter_map(|f| st.conflicts.get(&f.spec.path))
                .sum(),
            as_of: st.snapshot_at,
            stale: None,
        };
        if folders.is_empty() {
            return out;
        }
        if let Some(error) = &st.transport_error {
            out.level = Level::Down;
            out.line = format!("⚠ sync is not running: {error}");
            out.short = "⚠ sync down".to_string();
            return out;
        }
        let ids: BTreeSet<&str> = folders.iter().map(|f| f.spec.id.as_str()).collect();
        let peers = self.peers(&st, &|id| ids.contains(id));
        if peers.is_empty() {
            out.level = Level::Unknown;
            out.line = "… not syncing yet".to_string();
            out.short = "⇅ …".to_string();
            return out;
        }
        if let Some(snapshot) = &st.snapshot {
            out.receiving = snapshot
                .folders
                .iter()
                .filter(|f| ids.contains(f.id.as_str()))
                .map(|f| pulling(&f.status, st.held(&f.id)))
                .sum();
        }
        let mut parts: Vec<String> = peers
            .iter()
            .map(|p| p.display(&|at| self.time(at)))
            .collect();
        if out.conflicts > 0 {
            parts.push(format!("⚠ {}", conflicts_text(out.conflicts)));
        }
        let incomplete: Vec<String> = ids.iter().flat_map(|id| st.git_given_up(id)).collect();
        if !incomplete.is_empty() {
            parts.push(format!(
                "⚠ {} missing objects of new commits",
                incomplete.join(", ")
            ));
        }
        out.line = parts.join(" · ");

        let mut receiving = false;
        let mut checking = false;
        let mut stale: Option<(&str, Option<i64>)> = None;
        for peer in &peers {
            match &peer.state {
                Freshness::PeerOfflineNoHandoff { at } if stale.is_none() => {
                    stale = Some((&peer.machine, *at));
                }
                Freshness::Receiving { .. } => receiving = true,
                Freshness::Checking => checking = true,
                Freshness::Sending { files } => out.sending = out.sending.max(*files),
                _ => {}
            }
        }
        (out.level, out.short) = if let Some((machine, at)) = stale {
            out.stale = Some(StalePeer {
                machine: machine.to_string(),
                at,
            });
            let short = match at {
                Some(at) => format!("⚠ {machine} {}", age(now, at)),
                None => format!("⚠ {machine}"),
            };
            (Level::Warn, short)
        } else if out.conflicts > 0 {
            (Level::Warn, format!("⚠ {}", conflicts_text(out.conflicts)))
        } else if !incomplete.is_empty() {
            (Level::Warn, "⚠ git incomplete".to_string())
        } else if receiving {
            (Level::Syncing, format!("⇣ {}", out.receiving))
        } else if out.sending > 0 {
            (Level::Syncing, format!("⇡ {}", out.sending))
        } else if checking {
            (Level::Syncing, "⇅ ⟳".to_string())
        } else {
            (Level::Ok, "⇅ ✓".to_string())
        };
        out
    }

    // ---------------------------------------------------------- status

    /// `roam status`: the sync root that contains `dir`, or every folder.
    /// Reads the transport first when the cache is older than
    /// `refresh_min_interval`.
    /// [`Daemon::status`] after asking the transport to rescan the folder
    /// of `dir` and waiting up to [`FRESH_WAIT`] for it to be idle again. Found on a
    /// real Mac: right after an edit, Syncthing's watcher waits 10 seconds
    /// before it scans, and until then the folder read as in sync.
    pub fn status_fresh(&self, dir: Option<&Path>) -> StatusReport {
        let id = dir.and_then(|dir| self.state().folder_of(dir).map(|f| f.spec.id.clone()));
        if let Some(id) = id {
            let inner = &*self.inner;
            let transport = inner.transport.as_ref();
            // The transport only starts the scan (see `Transport::rescan`),
            // which can itself take a moment: the whole wait, both parts,
            // stays within FRESH_WAIT, under the client's timeout.
            let started = std::time::Instant::now();
            let now = self.now();
            // A folder idle before the rescan that is still scanning when
            // the wait ends is scanning because of it: the answer from
            // before stands. And while that scan runs, the next fresh
            // status neither starts another nor reads it as news. Found on
            // a real machine: a folder whose scan takes 29 s read
            // "checking" in every `roam status`, which caused it.
            let current = transport.status(&id).ok();
            let ours_running = {
                let mut st = self.state();
                st.own_scans
                    .retain(|_, (at, _)| now.saturating_sub(*at) < OWN_SCAN_SECS);
                st.own_scans.contains_key(&id)
            };
            match &current {
                Some(c) if c.state == "scanning" && ours_running => {}
                Some(c) if c.state == "idle" => {
                    if transport.rescan(&id).is_ok() {
                        self.state().own_scans.insert(id.clone(), (now, c.clone()));
                        self.wait_until_idle(&id, started);
                    }
                }
                _ => {
                    if transport.rescan(&id).is_ok() {
                        self.wait_until_idle(&id, started);
                    }
                }
            }
            // `refresh` puts the status from before in place of a scan
            // this started.
            self.refresh();
        }
        self.status(dir)
    }

    /// Poll until `id` is idle, within what is left of FRESH_WAIT.
    fn wait_until_idle(&self, id: &str, started: std::time::Instant) {
        let inner = &*self.inner;
        // Counted for tests (their clock does not move `Instant`), and
        // timed: during a scan each status call takes a moment itself, and
        // 30 of them ran past the client's timeout on a real machine.
        let polls = FRESH_WAIT.as_millis() / FRESH_POLL.as_millis();
        for _ in 0..polls {
            if started.elapsed() >= FRESH_WAIT {
                break;
            }
            match inner.transport.status(id) {
                // Not just the scan: after a local change Syncthing reports
                // one item needed while `sync-waiting` (about a second, seen
                // on 2.1.6), which would read as "1 file to receive".
                Ok(status) if status.state != "idle" => inner.opts.clock.sleep(FRESH_POLL),
                _ => break,
            }
        }
    }

    pub fn status(&self, dir: Option<&Path>) -> StatusReport {
        let now = self.now();
        let stale = {
            let st = self.state();
            let min = secs(self.inner.opts.refresh_min_interval);
            st.snapshot.is_none()
                || st.last_refresh.is_none_or(|at| now - at >= min)
                || st.pull_seq > st.snapshot_seq
        };
        if stale {
            self.refresh();
        }
        let me = &self.inner.machine;
        let (mut report, local_only) = {
            let st = self.state();
            let folders: Vec<&Folder> = match dir {
                Some(dir) => st.folder_of(dir).into_iter().collect(),
                None => st.folders.iter().collect(),
            };
            let roots: Vec<RootStatus> = folders.iter().map(|f| self.root_status(&st, f)).collect();
            let local_only: Vec<PathBuf> = st
                .roots
                .iter()
                .filter(|r| !st.folders.iter().any(|f| f.spec.path == r.path))
                .filter(|r| r.machines.is_empty() || r.machines.iter().any(|m| m == me))
                .filter(|r| match dir {
                    Some(dir) => roots.is_empty() && dir.starts_with(&r.path),
                    None => true,
                })
                .map(|r| r.path.clone())
                .collect();
            let report = StatusReport {
                machine: me.clone(),
                as_of: st.snapshot_at,
                transport: TransportHealth {
                    ok: st.transport_error.is_none(),
                    error: st.transport_error.clone(),
                    since: st.transport_since,
                },
                conflicts: roots.iter().map(|r| r.conflicts).sum(),
                roots,
                warnings: st
                    .plan
                    .as_ref()
                    .map(|p| p.warnings.clone())
                    .unwrap_or_default(),
                reconcile_error: st.reconcile_error.clone(),
                last_reconcile: st.last_reconcile,
                handoff: st.handoff.clone(),
                known: st.have_desired && st.snapshot.is_some() && st.transport_error.is_none(),
            };
            (report, local_only)
        };
        for path in local_only.into_iter().filter(|p| p.is_dir()) {
            report.roots.push(RootStatus {
                id: None,
                name: dir_name(&path),
                path,
                kind: RootKind::LocalOnly,
                peers: Vec::new(),
                need_items: 0,
                state: String::new(),
                conflicts: 0,
                waiting_first_sync: false,
                skipped: None,
                machines: Vec::new(),
                known: true,
                git_waiting: Vec::new(),
                stopped: None,
            });
        }
        report
    }

    fn root_status(&self, st: &State, folder: &Folder) -> RootStatus {
        let spec = &folder.spec;
        let sync = st
            .snapshot
            .as_ref()
            .and_then(|s| s.folders.iter().find(|f| f.id == spec.id));
        let fresh = self.peers(st, &|id| id == spec.id);
        let peers = spec
            .devices
            .iter()
            .filter_map(|device| {
                let machine = machine_of(&st.control, device)?;
                let peer = fresh.iter().find(|p| p.machine == machine)?;
                let snapshot = st.snapshot.as_ref()?;
                let completion = sync.and_then(|s| s.completion.get(device));
                Some(PeerStatus {
                    connected: snapshot
                        .connections
                        .iter()
                        .any(|c| c.device == *device && c.connected),
                    state: (&peer.state).into(),
                    line: peer.display(&|at| self.time(at)),
                    last_seen: Self::last_seen(st, snapshot, device),
                    need_items: completion.map_or(0, |c| c.need_items),
                    percent: completion.map_or(0.0, |c| c.percent),
                    machine,
                })
            })
            .collect();
        RootStatus {
            id: Some(spec.id.clone()),
            path: spec.path.clone(),
            name: dir_name(&spec.path),
            kind: match folder.kind {
                FolderKind::Control => RootKind::Control,
                FolderKind::SyncRoot => RootKind::SyncRoot,
                FolderKind::DefaultProfile => RootKind::DefaultProfile,
            },
            peers,
            need_items: sync.map_or(0, |s| s.status.need_items),
            state: sync.map(|s| s.status.state.clone()).unwrap_or_default(),
            conflicts: st.conflicts.get(&spec.path).copied().unwrap_or(0),
            waiting_first_sync: folder.waiting,
            skipped: folder.skipped.clone(),
            machines: spec
                .devices
                .iter()
                .filter_map(|d| machine_of(&st.control, d))
                .collect(),
            known: sync.is_some() && st.transport_error.is_none(),
            git_waiting: st
                .git_waiting
                .iter()
                .filter(|(_, w)| w.folder == spec.id)
                .map(|(dir, w)| crate::gitrefs::report(dir, w))
                .collect(),
            stopped: sync.and_then(|s| s.status.error.clone()),
        }
    }

    /// `roam ls`: the root context, then every registered context with its
    /// machines and tools.
    pub fn ls(&self) -> crate::Result<Vec<ContextInfo>> {
        let layout = &self.inner.layout;
        let tools = |ctx: &Context| -> Vec<ToolInfo> {
            ctx.config
                .tools
                .iter()
                .map(|(tool, decl)| ToolInfo {
                    tool: tool.clone(),
                    home: decl_home(&ctx.root, ctx.kind, tool, decl, layout)
                        .ok()
                        .flatten(),
                    profile: decl.profile.clone(),
                })
                .collect()
        };
        let root = layout.root_context()?;
        let mut out = vec![ContextInfo {
            path: root.root.clone(),
            name: root.name(),
            kind: Some("root".to_string()),
            present: true,
            sync_root: None,
            machines: root.config.machines.clone(),
            tools: tools(&root),
            exclude: Vec::new(),
        }];
        let mut warnings = Vec::new();
        let mut sync_roots: Vec<PathBuf> = Vec::new();
        // Sorted by path, so a sync root comes before what it contains.
        for known in registry::known(layout, &mut warnings)? {
            let path = known.entry.path.clone();
            let sync_root = match sync_roots.iter().find(|r| path.starts_with(r)) {
                Some(root) => root.clone(),
                None => {
                    sync_roots.push(path.clone());
                    path.clone()
                }
            };
            let ctx = known.local.as_ref().map(|config| Context {
                root: path.clone(),
                kind: if path.join(".git").exists() {
                    ContextKind::Repo
                } else {
                    ContextKind::Workspace
                },
                config: config.clone(),
            });
            out.push(ContextInfo {
                name: dir_name(&path),
                kind: ctx.as_ref().map(|c| {
                    match c.kind {
                        ContextKind::Repo => "repo",
                        _ => "workspace",
                    }
                    .to_string()
                }),
                present: ctx.is_some(),
                sync_root: Some(sync_root),
                machines: known.machines().to_vec(),
                tools: ctx.as_ref().map(&tools).unwrap_or_default(),
                exclude: ctx.map(|c| c.config.exclude).unwrap_or_default(),
                path,
            });
        }
        Ok(out)
    }

    // --------------------------------------------------------- handoff

    /// Send everything now and wait up to `timeout` for the connected
    /// peers to have it (§11). A clean handoff is recorded in the state
    /// file at once. `reason` is `sleep` or `manual`.
    pub fn handoff(&self, reason: &str, timeout: Duration) -> roam_core::Result<HandoffSummary> {
        let inner = &*self.inner;
        let (specs, control_spec, control) = {
            let st = self.state();
            let specs: Vec<FolderSpec> = st
                .folders
                .iter()
                .filter(|f| f.active)
                .map(|f| f.spec.clone())
                .collect();
            let control_spec = st
                .folders
                .iter()
                .find(|f| f.active && f.kind == FolderKind::Control)
                .map(|f| f.spec.clone());
            (specs, control_spec, st.control.clone())
        };
        let transport = inner.transport.as_ref();
        let wait = |folders: &[FolderSpec], timeout: Duration| {
            roam_reconcile::handoff(
                transport,
                &control,
                &inner.machine,
                folders,
                reason,
                timeout,
                inner.opts.handoff_poll,
                &|| inner.opts.clock.now(),
                &|duration| inner.opts.clock.sleep(duration),
            )
        };
        let fail = |e: roam_reconcile::Error| {
            let message = e.to_string();
            if is_transport_error(&e) {
                self.transport_down(&message);
            }
            self.log(log_kind(reason), format!("failed: {message}"));
            match e {
                roam_reconcile::Error::Core(core) => core,
                other => roam_core::Error::Other(other.to_string()),
            }
        };
        let started = inner.opts.clock.now();
        let before = Snapshot::take(transport, &specs).map_err(fail)?;
        let report = wait(&specs, timeout).map_err(fail)?;
        // Whatever is written next must show what the wait just verified:
        // the cached snapshot can predate the files' arrival, and a record
        // "handed off to desktop" beside "desktop needs 3 files" reads as
        // no handoff at all on the other side.
        self.snapshot_after_handoff(&specs, report.handoff.as_ref());

        // What went out: the most each connected peer needed, before the
        // wait or during it. The snapshot before misses changes that only
        // the handoff's rescan found (an edit made just before the lid
        // closed, still in the watcher's delay).
        let mut most: BTreeMap<(String, String), u64> = report.peak.clone();
        for folder in &before.folders {
            for (device, completion) in &folder.completion {
                let connected = before
                    .connections
                    .iter()
                    .any(|c| c.device == *device && c.connected);
                if let Some(machine) = machine_of(&control, device)
                    && connected
                    && completion.need_items > 0
                {
                    let files = most.entry((folder.id.clone(), machine)).or_insert(0);
                    *files = (*files).max(completion.need_items);
                }
            }
        }
        let name = |id: &String| {
            specs
                .iter()
                .find(|s| s.id == *id)
                .map_or_else(|| id.clone(), |s| dir_name(&s.path))
        };
        // roam's own folder (machine list, state files) is not one of the
        // user's: found on a real machine, `.roam: 1 file → mini` was the
        // only line of a handoff, as if it had been about `.roam`.
        let control_id = control_spec.as_ref().map(|s| s.id.clone());
        let sent: Vec<HandoffSent> = most
            .into_iter()
            .filter(|((id, _), _)| Some(id) != control_id.as_ref())
            .map(|((id, machine), files)| HandoffSent {
                folder: name(&id),
                machine,
                files,
            })
            .collect();
        let mut summary = HandoffSummary {
            clean: false,
            nobody: report.handoff.is_none()
                && report.pending.is_empty()
                && report.scanning.is_empty(),
            scanning: report.scanning.iter().map(name).collect(),
            peers: report
                .handoff
                .as_ref()
                .map(|h| h.peers.clone())
                .unwrap_or_default(),
            pending: report.pending.clone(),
            sent,
            waited_secs: report.waited_secs,
            record_delivered: false,
        };

        if let Some(handoff) = report.handoff {
            // The record goes into the state file first, and the handoff
            // is clean only once the control folder has carried that file
            // to every confirmed peer, within what is left of the budget.
            {
                let mut st = self.state();
                st.handoff = Some(handoff);
                st.refresh_wanted = true;
            }
            self.write_state(true);
            let spent = u64::try_from(inner.opts.clock.now() - started).unwrap_or(0);
            let left = timeout.saturating_sub(Duration::from_secs(spent));
            let delivered = match &control_spec {
                Some(spec) => wait(std::slice::from_ref(spec), left)
                    .map_err(fail)?
                    .handoff
                    .is_some_and(|h| summary.peers.iter().all(|p| h.peers.contains(p))),
                None => false,
            };
            summary.record_delivered = delivered;
            summary.clean = delivered;
            summary.waited_secs = inner.opts.clock.now() - started;
        } else {
            self.write_state(true);
        }
        self.log(log_kind(reason), handoff_line(&summary));
        Ok(summary)
    }

    /// Replace the cached snapshot with one read now, after a handoff's
    /// wait. If the transport cannot be read, the confirmed peers' values
    /// become the ones the wait verified: nothing left to send.
    fn snapshot_after_handoff(&self, specs: &[FolderSpec], handoff: Option<&Handoff>) {
        if self.refresh() {
            return;
        }
        let Some(handoff) = handoff else {
            return;
        };
        let now = self.now();
        let mut st = self.state();
        let devices: Vec<String> = handoff
            .peers
            .iter()
            .filter_map(|machine| st.control.machines.get(machine))
            .map(|entry| entry.syncthing.clone())
            .collect();
        let Some(snapshot) = st.snapshot.as_mut() else {
            return;
        };
        for folder in &mut snapshot.folders {
            if !specs.iter().any(|s| s.id == folder.id) {
                continue;
            }
            for device in &devices {
                if let Some(completion) = folder.completion.get_mut(device) {
                    completion.need_items = 0;
                    completion.need_bytes = 0;
                    completion.percent = 100.0;
                }
            }
        }
        st.snapshot_at = now;
    }

    // ----------------------------------------------------------- power

    /// Sleep and wake (§11). Before sleep: hand off within
    /// `handoff_budget`, record it, then let the machine sleep. After
    /// wake: reconnect peers at once, rescan for conflicts and refresh.
    pub fn on_power(&self, event: PowerEvent) {
        match event {
            PowerEvent::WillSleep(ack) => {
                let _ = self.handoff("sleep", self.inner.opts.handoff_budget);
                ack.allow();
            }
            PowerEvent::DidWake => self.wake(),
        }
    }

    fn wake(&self) {
        let transport = self.inner.transport.as_ref();
        match transport.connections() {
            Ok(connections) => {
                let control = self.state().control.clone();
                let mut names = Vec::new();
                // Pausing and resuming a peer makes the transport dial it
                // now instead of at its next retry. A connected peer is
                // left alone, and so is one the user paused.
                for connection in connections.iter().filter(|c| !c.connected && !c.paused) {
                    let bounced = transport
                        .pause_device(&connection.device)
                        .and_then(|_| transport.resume_device(&connection.device));
                    if bounced.is_ok() {
                        names.push(
                            machine_of(&control, &connection.device)
                                .unwrap_or_else(|| connection.device.clone()),
                        );
                    } else {
                        // Never leave a peer paused behind.
                        let _ = transport.resume_device(&connection.device);
                    }
                }
                self.transport_up();
                if names.is_empty() {
                    self.log("wake", "peers already connected");
                } else {
                    self.log("wake", format!("reconnecting {}", names.join(", ")));
                }
            }
            Err(e) => self.transport_down(&e.to_string()),
        }
        {
            let mut st = self.state();
            st.scan_wanted = true;
            st.refresh_wanted = true;
            st.next_refresh = 0;
            st.last_watch = None;
            st.last_battery = None;
        }
        self.tick();
    }

    // --------------------------------------------------------- battery

    /// Files that have reached no peer yet: per folder, what its most
    /// complete peer still needs. Machine → files, from the cache.
    fn unsent(st: &State) -> BTreeMap<String, u64> {
        let mut out = BTreeMap::new();
        let Some(snapshot) = &st.snapshot else {
            return out;
        };
        for folder in &snapshot.folders {
            let best = folder
                .completion
                .iter()
                .min_by_key(|(_, completion)| completion.need_items);
            if let Some((device, completion)) = best
                && completion.need_items > 0
            {
                let name = machine_of(&st.control, device).unwrap_or_else(|| device.clone());
                *out.entry(name).or_insert(0) += completion.need_items;
            }
        }
        out
    }

    /// Warn once per discharge when the battery is low and changes have
    /// not reached a peer yet (§11).
    fn check_battery(&self, now: i64) {
        {
            let mut st = self.state();
            let interval = secs(self.inner.opts.battery_interval);
            if st.last_battery.is_some_and(|at| now - at < interval) {
                return;
            }
            st.last_battery = Some(now);
        }
        let Ok(Some(battery)) = self.inner.platform.battery() else {
            return;
        };
        let low = !battery.on_ac && battery.percent < self.inner.opts.low_battery_percent;
        let unsent = {
            let mut st = self.state();
            if !low {
                st.battery_notified = false;
                return;
            }
            if st.battery_notified {
                return;
            }
            let unsent = Self::unsent(&st);
            if unsent.is_empty() {
                return;
            }
            st.battery_notified = true;
            unsent
        };
        let total: u64 = unsent.values().sum();
        let peers: Vec<&str> = unsent.keys().map(String::as_str).collect();
        let text = format!(
            "{}%: {} not on {} yet",
            battery.percent,
            files(total),
            peers.join(", ")
        );
        let _ = self
            .inner
            .platform
            .notify("roam: low battery", &format!("Battery at {text}."));
        self.log("battery", text);
    }

    // -------------------------------------------------------- versions

    /// roam's own version, then `<tool> --version` for the tools of
    /// `version_tools`, at most once per `versions_ttl`. A tool that is not
    /// installed is left out, except the transport, which is asked itself
    /// when its binary isn't on `PATH` (Syncthing.app keeps it inside).
    fn refresh_versions(&self, now: i64) {
        let opts = &self.inner.opts;
        {
            let mut st = self.state();
            if st
                .versions_at
                .is_some_and(|at| now - at < secs(opts.versions_ttl))
            {
                return;
            }
            st.versions_at = Some(now);
        }
        let mut versions = BTreeMap::new();
        versions.insert("roam".to_string(), env!("CARGO_PKG_VERSION").to_string());
        for tool in &opts.version_tools {
            let Ok(out) = opts
                .runner
                .run(None, tool, &["--version"], opts.version_timeout)
            else {
                continue;
            };
            if !out.success {
                continue;
            }
            if let Some(version) = parse_version(&out.stdout).or_else(|| parse_version(&out.stderr))
            {
                versions.insert(tool.clone(), version);
            }
        }
        if !versions.contains_key("syncthing")
            && let Ok(Some(version)) = self.inner.transport.version()
        {
            let version = parse_version(&version).unwrap_or(version);
            versions.insert("syncthing".to_string(), version);
        }
        self.state().versions = versions;
    }

    // -------------------------------------------------------- sessions

    fn locate(st: &State, path: &Path) -> Option<(String, String)> {
        let folder = st.folder_of(path)?;
        let rel = roam_reconcile::ignores::rel_path(&folder.spec.path, path)?;
        Some((folder.spec.id.clone(), rel))
    }

    /// Remember the transcript's version as the agent loaded it (§13).
    pub fn session_watch(
        &self,
        agent: &str,
        session_id: &str,
        transcript: &Path,
        pid: u32,
        notify: bool,
    ) -> SessionWatched {
        // The same process reporting the same session again (`/resume` of
        // the open session, `/compact`) has not read the transcript again:
        // keep what it loaded, or a stale window would look fresh (found on
        // real machines).
        if let Some(known) = self.state().sessions.get(session_id)
            && known.pid == pid
            && known.path == transcript
        {
            return SessionWatched {
                tracked: known.baseline.is_some(),
            };
        }
        let located = Self::locate(&self.state(), transcript);
        let baseline = located.and_then(|(folder, rel)| {
            let info = self.inner.transport.file_info(&folder, &rel).ok()??;
            Some(info.version)
        });
        let tracked = baseline.is_some();
        self.state().sessions.insert(
            session_id.to_string(),
            Session {
                agent: agent.to_string(),
                path: transcript.to_path_buf(),
                pid,
                notify,
                baseline,
                stale: None,
                notified: false,
            },
        );
        SessionWatched { tracked }
    }

    fn stale_message(&self, session_id: &str, machine: &str, at: i64) -> String {
        let short: String = session_id.chars().take(8).collect();
        format!(
            "continued on {machine} at {}. Exit, then: roam resume {short}",
            self.time(at)
        )
    }

    /// Whether another machine changed the session's transcript since it
    /// was loaded: the file's version differs and it was last modified by
    /// another device. When the transport cannot say, the answer is fresh.
    pub fn session_check(&self, session_id: &str) -> SessionState {
        let (session, located, own, control) = {
            let st = self.state();
            let Some(session) = st.sessions.get(session_id).cloned() else {
                return SessionState::Unknown;
            };
            let located = Self::locate(&st, &session.path);
            (
                session,
                located,
                st.own_device(&self.inner.machine),
                st.control.clone(),
            )
        };
        let stale = |machine: &str, at: i64| SessionState::Stale {
            machine: machine.to_string(),
            at,
            message: self.stale_message(session_id, machine, at),
        };
        if let Some((machine, at)) = &session.stale {
            return stale(machine, *at);
        }
        let Some((folder, rel)) = located else {
            return SessionState::Fresh;
        };
        let Ok(Some(info)) = self.inner.transport.file_info(&folder, &rel) else {
            return SessionState::Fresh;
        };
        let Some(baseline) = &session.baseline else {
            if let Some(s) = self.state().sessions.get_mut(session_id) {
                s.baseline = Some(info.version);
            }
            return SessionState::Fresh;
        };
        let mine =
            info.modified_by.is_empty() || own.is_none_or(|own| own.starts_with(&info.modified_by));
        if info.version == *baseline || mine {
            return SessionState::Fresh;
        }
        let machine = machine_of(&control, &info.modified_by).unwrap_or(info.modified_by);
        if let Some(s) = self.state().sessions.get_mut(session_id) {
            s.stale = Some((machine.clone(), info.modified));
        }
        stale(&machine, info.modified)
    }

    /// A file arrived from a peer: if it is the transcript of a watched
    /// session, check it now, so the session stays stale even if its own
    /// window writes to the file before the next prompt (Claude Code's
    /// recap does, found on real machines); notify those that asked.
    fn session_file_arrived(&self, path: &Path) {
        let ids: Vec<(String, String, bool)> = self
            .state()
            .sessions
            .iter()
            .filter(|(_, s)| s.path == path && s.stale.is_none())
            .map(|(id, s)| (id.clone(), s.agent.clone(), s.notify && !s.notified))
            .collect();
        for (id, agent, notify) in ids {
            let state = self.session_check(&id);
            if !notify {
                continue;
            }
            if let SessionState::Stale {
                machine, message, ..
            } = state
            {
                if let Some(s) = self.state().sessions.get_mut(&id) {
                    s.notified = true;
                }
                let _ = self
                    .inner
                    .platform
                    .notify("roam", &format!("✋ {agent}: {message}"));
                let short: String = id.chars().take(8).collect();
                self.log("session", format!("{agent} {short} continued on {machine}"));
            }
        }
    }

    /// The transport's record of `path`, with the writer's machine name.
    pub fn file_info(&self, path: &Path) -> roam_core::Result<FileInfoReport> {
        let (located, own, control) = {
            let st = self.state();
            let located = st
                .folder_of(path)
                .filter(|f| f.active)
                .and_then(|_| Self::locate(&st, path));
            (
                located,
                st.own_device(&self.inner.machine),
                st.control.clone(),
            )
        };
        let Some((folder, rel)) = located else {
            return Ok(FileInfoReport {
                synced: false,
                folder: None,
                info: None,
            });
        };
        let info = match self.inner.transport.file_info(&folder, &rel) {
            Ok(info) => info,
            Err(e) => {
                if matches!(e, roam_core::Error::Transport(_)) {
                    self.transport_down(&e.to_string());
                }
                return Err(e);
            }
        };
        let info = info.map(|info| FileVersion {
            machine: machine_of(&control, &info.modified_by),
            this_machine: !info.modified_by.is_empty()
                && own.is_some_and(|own| own.starts_with(&info.modified_by)),
            device: info.modified_by,
            version: info.version,
            modified: info.modified,
            deleted: info.deleted,
        });
        Ok(FileInfoReport {
            synced: true,
            folder: Some(folder),
            info,
        })
    }

    fn forget_dead_sessions(&self) {
        let alive = &self.inner.opts.pid_alive;
        let pids: BTreeSet<u32> = self.state().sessions.values().map(|s| s.pid).collect();
        let dead: BTreeSet<u32> = pids.into_iter().filter(|pid| !alive(*pid)).collect();
        if !dead.is_empty() {
            self.state().sessions.retain(|_, s| !dead.contains(&s.pid));
        }
    }

    // ------------------------------------------------------------- API

    /// Answer one API request.
    pub fn handle(&self, request: Request) -> Result<Response, ApiError> {
        let failed = |e: &dyn std::fmt::Display| ApiError {
            code: ErrorCode::Failed,
            message: e.to_string(),
        };
        Ok(match request {
            Request::Ping => Response::Pong(Pong {
                version: env!("CARGO_PKG_VERSION").to_string(),
                protocol: crate::api::PROTOCOL_VERSION,
                machine: self.inner.machine.clone(),
                pid: std::process::id(),
                started: self.inner.started,
                uptime_secs: u64::try_from(self.now() - self.inner.started).unwrap_or(0),
            }),
            Request::Status { dir, fresh } => Response::Status(if fresh {
                self.status_fresh(dir.as_deref())
            } else {
                self.status(dir.as_deref())
            }),
            Request::Ls => Response::Ls(self.ls().map_err(|e| failed(&e))?),
            Request::Log { limit } => Response::Log(
                self.inner
                    .log
                    .tail(limit.min(10_000))
                    .map_err(|e| failed(&e))?,
            ),
            Request::Handoff { timeout_secs } => {
                let summary = self
                    .handoff("manual", Duration::from_secs(timeout_secs))
                    .map_err(|e| ApiError {
                        code: match e {
                            roam_core::Error::Transport(_) => ErrorCode::TransportDown,
                            _ => ErrorCode::Failed,
                        },
                        message: e.to_string(),
                    })?;
                Response::Handoff(summary)
            }
            Request::Reconcile => Response::Reconcile(self.reconcile_now()),
            Request::Freshness { dir } => {
                Response::Freshness(self.freshness_summary(dir.as_deref()))
            }
            Request::SessionWatch {
                agent,
                session_id,
                transcript,
                pid,
                notify,
            } => Response::SessionWatched(self.session_watch(
                &agent,
                &session_id,
                &transcript,
                pid,
                notify,
            )),
            Request::SessionCheck { session_id } => {
                Response::Session(self.session_check(&session_id))
            }
            Request::Shutdown => {
                self.shutdown();
                Response::ShuttingDown
            }
            Request::MiseInstall { dir, background } => {
                Response::MiseInstall(self.mise_install(&dir, background))
            }
            Request::FileInfo { path } => {
                Response::FileInfo(self.file_info(&path).map_err(|e| ApiError {
                    code: match e {
                        roam_core::Error::Transport(_) => ErrorCode::TransportDown,
                        _ => ErrorCode::Failed,
                    },
                    message: e.to_string(),
                })?)
            }
        })
    }
}

/// Files this machine still needs for a folder. A folder that pulled an
/// item since the snapshot was read counts at least one even when its
/// count already reached zero: a branch ref can land before the objects it
/// points to, and "in sync" must wait until the pull is over and a fresh
/// snapshot says so; so does a folder the transport is pulling into
/// (`syncing`). A folder that is only busy (scanning, waiting) is not
/// receiving: [`roam_reconcile::Freshness::Checking`] says so.
fn pulling(status: &roam_core::transport::FolderStatus, pulled_since: bool) -> u64 {
    if pulled_since || matches!(status.state.as_str(), "syncing" | "sync-preparing") {
        status.need_items.max(1)
    } else {
        status.need_items
    }
}

/// The log kind of a handoff: `sleep`, or `handoff` when asked for.
fn log_kind(reason: &str) -> &str {
    if reason == "manual" {
        "handoff"
    } else {
        reason
    }
}

/// `14 files → desktop ✓ 3s`
fn handoff_line(summary: &HandoffSummary) -> String {
    let sent: u64 = summary.sent.iter().map(|s| s.files).sum();
    if summary.nobody {
        return "no peer connected".to_string();
    }
    if !summary.scanning.is_empty() && summary.pending.is_empty() {
        return format!(
            "{} still scanning after {}s, nothing confirmed",
            summary.scanning.join(", "),
            summary.waited_secs
        );
    }
    if summary.clean {
        return format!(
            "{} → {} ✓ {}s",
            files(sent),
            summary.peers.join(", "),
            summary.waited_secs
        );
    }
    if summary.pending.is_empty() && !summary.peers.is_empty() {
        return format!(
            "{} → {} ✓, handoff record not delivered ✗ after {}s",
            files(sent),
            summary.peers.join(", "),
            summary.waited_secs
        );
    }
    let left: Vec<String> = summary
        .pending
        .iter()
        .map(|(machine, n)| format!("{machine} still needs {n}"))
        .collect();
    format!(
        "{} → {} ✗ after {}s",
        files(sent),
        left.join(", "),
        summary.waited_secs
    )
}
