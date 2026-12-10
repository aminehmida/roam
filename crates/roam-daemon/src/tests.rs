//! The loops, driven through fakes: an in-memory transport, a fake
//! platform, a clock that only moves when told to and a runner that
//! starts nothing.

use crate::api::{
    ErrorCode, Level, MiseInstall, PeerSync, Request, Response, RootKind, SessionState, StalePeer,
};
use crate::client::{Client, ClientError};
use crate::clock::Clock;
use crate::runner::{RunOutput, Runner};
use crate::{Daemon, Exit, Options};
use roam_core::config::{self, ContextConfig, ControlConfig, MachineEntry, ToolDecl};
use roam_core::platform::{Battery, Platform, PowerEvent, ServiceStatus, SleepAck};
use roam_core::transport::{
    Completion, Connection, DeviceSpec, Event, EventKind, FileInfo, FolderSpec, FolderStatus,
    Transport, folder_id,
};
use roam_core::{Layout, paths};
use roam_reconcile::fake::FakeTransport;
use roam_reconcile::freshness::hhmm_utc;
use roam_reconcile::registry;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const LAPTOP: &str = "MFZWI3D-AAAAAAA-AAAAAAA";
const DESKTOP: &str = "P56IOI7-BBBBBBB-BBBBBBB";

// ------------------------------------------------------------------ fakes

struct FakeClock(AtomicI64);

impl FakeClock {
    /// Starts at the real time, so file modification times compare.
    fn new() -> FakeClock {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        FakeClock(AtomicI64::new(now as i64))
    }

    fn advance(&self, secs: i64) {
        self.0.fetch_add(secs * 1000, Ordering::SeqCst);
    }
}

impl Clock for FakeClock {
    fn now(&self) -> i64 {
        self.0.load(Ordering::SeqCst) / 1000
    }

    fn sleep(&self, duration: Duration) {
        self.0
            .fetch_add(duration.as_millis() as i64, Ordering::SeqCst);
    }
}

#[derive(Default)]
struct FakePlatform {
    notes: Mutex<Vec<(String, String)>>,
    battery: Mutex<Option<Battery>>,
}

impl FakePlatform {
    fn notes(&self) -> Vec<String> {
        self.notes
            .lock()
            .unwrap()
            .iter()
            .map(|(_, body)| body.clone())
            .collect()
    }

    fn set_battery(&self, percent: u8, on_ac: bool) {
        *self.battery.lock().unwrap() = Some(Battery { percent, on_ac });
    }
}

impl Platform for FakePlatform {
    fn notify(&self, title: &str, body: &str) -> roam_core::Result<()> {
        self.notes
            .lock()
            .unwrap()
            .push((title.to_string(), body.to_string()));
        Ok(())
    }

    fn run_power_events(&self, _handler: Box<dyn Fn(PowerEvent) + Send>) -> roam_core::Result<()> {
        Ok(())
    }

    fn battery(&self) -> roam_core::Result<Option<Battery>> {
        Ok(self.battery.lock().unwrap().clone())
    }

    fn idle_sleep_minutes(&self) -> roam_core::Result<Option<u32>> {
        Ok(None)
    }

    fn credential_store_locked(&self) -> roam_core::Result<bool> {
        Ok(false)
    }

    fn service_status(&self, _label: &str) -> roam_core::Result<ServiceStatus> {
        Ok(ServiceStatus {
            installed: false,
            running: false,
            starts_at_login: false,
        })
    }

    fn install_service(&self, _label: &str, _exe: &Path, _log: &Path) -> roam_core::Result<()> {
        Ok(())
    }

    fn uninstall_service(&self, _label: &str) -> roam_core::Result<()> {
        Ok(())
    }

    fn starts_at_login(&self, _program: &str) -> roam_core::Result<Option<bool>> {
        Ok(None)
    }
}

/// Records what it was asked to run and answers like the real tools.
#[derive(Default)]
struct FakeRunner {
    calls: Mutex<Vec<(Option<PathBuf>, String)>>,
    /// What `git` answers: `None`, not installed.
    git: Mutex<Option<bool>>,
    /// `syncthing` is not on `PATH` (Syncthing.app).
    no_syncthing: std::sync::atomic::AtomicBool,
    /// Commits absent from every repository, for `rev-list --ignore-missing`
    /// and `cat-file -e`.
    absent: Mutex<Vec<String>>,
}

impl FakeRunner {
    fn set_git(&self, ok: Option<bool>) {
        *self.git.lock().unwrap() = ok;
    }

    fn git_calls(&self) -> Vec<String> {
        self.calls()
            .into_iter()
            .map(|(_, line)| line)
            .filter(|line| line.starts_with("git "))
            .collect()
    }

    fn calls(&self) -> Vec<(Option<PathBuf>, String)> {
        self.calls.lock().unwrap().clone()
    }
}

impl Runner for FakeRunner {
    fn run(
        &self,
        cwd: Option<&Path>,
        program: &str,
        args: &[&str],
        _timeout: Duration,
    ) -> std::io::Result<RunOutput> {
        let line = format!("{program} {}", args.join(" "));
        self.calls
            .lock()
            .unwrap()
            .push((cwd.map(Path::to_path_buf), line));
        let ok = |stdout: &str, stderr: &str| {
            Ok(RunOutput {
                success: true,
                stdout: stdout.to_string(),
                stderr: stderr.to_string(),
            })
        };
        if program == "git" && self.git.lock().unwrap().is_some() {
            let absent = self.absent.lock().unwrap().clone();
            if args.contains(&"--ignore-missing") {
                let shas = args
                    .iter()
                    .skip_while(|a| **a != "--ignore-missing")
                    .skip(1);
                let present: Vec<&str> = shas
                    .filter(|s| !absent.iter().any(|a| a == *s))
                    .copied()
                    .collect();
                return ok(&format!("{}\n", present.join("\n")), "");
            }
            if args.contains(&"cat-file") {
                let sha = args.last().copied().unwrap_or_default();
                return Ok(RunOutput {
                    success: !absent.iter().any(|a| a == sha),
                    stdout: String::new(),
                    stderr: String::new(),
                });
            }
        }
        if program == "git" {
            return match *self.git.lock().unwrap() {
                Some(success) => Ok(RunOutput {
                    success,
                    stdout: String::new(),
                    stderr: if success {
                        ""
                    } else {
                        "fatal: missing blob object"
                    }
                    .to_string(),
                }),
                None => Err(std::io::Error::from(std::io::ErrorKind::NotFound)),
            };
        }
        match (program, args.first().copied()) {
            ("claude", Some("--version")) => ok("2.1.335 (Claude Code)\n", ""),
            ("mise", Some("--version")) => ok("2026.11.3 macos-arm64 (2026-11-20)\n", ""),
            ("syncthing", Some("--version"))
                if !self.no_syncthing.load(std::sync::atomic::Ordering::Relaxed) =>
            {
                ok("syncthing v2.1.7 \"Hafnium Hornet\"\n", "")
            }
            ("mise", Some("trust")) => ok("", ""),
            ("mise", Some("install")) => ok("", "mise node@24.1.0 ✓ installed\n"),
            _ => Err(std::io::Error::from(std::io::ErrorKind::NotFound)),
        }
    }
}

struct FakeGit;

impl roam_conflicts::GitRunner for FakeGit {
    fn run(&self, _cwd: &Path, _args: &[&str]) -> std::io::Result<bool> {
        Ok(true)
    }
}

/// The fake transport, with an event stream a test can replace to play a
/// transport that restarted.
struct Scripted {
    fake: Arc<FakeTransport>,
    events: Mutex<Option<Vec<Event>>>,
    /// `rescan_sub` calls: `folder sub`.
    subs: Mutex<Vec<String>>,
}

impl Transport for Scripted {
    fn version(&self) -> roam_core::Result<Option<String>> {
        Ok(Some("v2.1.6".to_string()))
    }
    fn rescan_sub(&self, folder: &str, sub: &str) -> roam_core::Result<()> {
        self.subs.lock().unwrap().push(format!("{folder} {sub}"));
        Ok(())
    }
    fn device_id(&self) -> roam_core::Result<String> {
        self.fake.device_id()
    }
    fn can_receive_into_new_dir(&self) -> bool {
        self.fake.can_receive_into_new_dir()
    }
    fn folders(&self) -> roam_core::Result<Vec<FolderSpec>> {
        self.fake.folders()
    }
    fn put_folder(&self, folder: &FolderSpec) -> roam_core::Result<()> {
        self.fake.put_folder(folder)
    }
    fn remove_folder(&self, id: &str) -> roam_core::Result<()> {
        self.fake.remove_folder(id)
    }
    fn devices(&self) -> roam_core::Result<Vec<DeviceSpec>> {
        self.fake.devices()
    }
    fn put_device(&self, device: &DeviceSpec) -> roam_core::Result<()> {
        self.fake.put_device(device)
    }
    fn pause_device(&self, id: &str) -> roam_core::Result<()> {
        self.fake.pause_device(id)
    }
    fn resume_device(&self, id: &str) -> roam_core::Result<()> {
        self.fake.resume_device(id)
    }
    fn connections(&self) -> roam_core::Result<Vec<Connection>> {
        self.fake.connections()
    }
    fn ignores(&self, folder: &str) -> roam_core::Result<Vec<String>> {
        self.fake.ignores(folder)
    }
    fn set_ignores(&self, folder: &str, lines: &[String]) -> roam_core::Result<()> {
        self.fake.set_ignores(folder, lines)
    }
    fn status(&self, folder: &str) -> roam_core::Result<FolderStatus> {
        self.fake.status(folder)
    }
    fn completion(&self, folder: &str, device: &str) -> roam_core::Result<Completion> {
        self.fake.completion(folder, device)
    }
    fn file_info(&self, folder: &str, path: &str) -> roam_core::Result<Option<FileInfo>> {
        self.fake.file_info(folder, path)
    }
    fn rescan(&self, folder: &str) -> roam_core::Result<()> {
        self.fake.rescan(folder)
    }
    fn events(&self, since: u64, timeout: Duration) -> roam_core::Result<Vec<Event>> {
        match self.events.lock().unwrap().clone() {
            Some(events) => Ok(events),
            None => self.fake.events(since, timeout),
        }
    }
}

// ------------------------------------------------------------------ world

/// A laptop that shares `~/src/acme` (with its own claude profile) with a
/// connected desktop.
struct World {
    _tmp: tempfile::TempDir,
    layout: Layout,
    fake: Arc<FakeTransport>,
    scripted: Arc<Scripted>,
    platform: Arc<FakePlatform>,
    clock: Arc<FakeClock>,
    runner: Arc<FakeRunner>,
    dead: Arc<Mutex<BTreeSet<u32>>>,
    daemon: Daemon,
    acme: PathBuf,
    acme_id: String,
}

type Dead = Arc<Mutex<BTreeSet<u32>>>;

fn options(clock: &Arc<FakeClock>, runner: &Arc<FakeRunner>, dead: &Dead) -> Options {
    let dead = Arc::clone(dead);
    Options {
        clock: clock.clone(),
        runner: runner.clone(),
        git: Arc::new(FakeGit),
        pid_alive: Arc::new(move |pid| !dead.lock().unwrap().contains(&pid)),
        time_format: Arc::new(hhmm_utc),
        handoff_poll: Duration::from_secs(1),
        tick_interval: Duration::from_millis(20),
        handle_signals: false,
        ..Options::default()
    }
}

fn world() -> World {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().canonicalize().unwrap();
    let layout = Layout::under(&home);
    layout.set_machine_name("laptop").unwrap();
    let mut control = ControlConfig::default();
    for (name, id) in [("laptop", LAPTOP), ("desktop", DESKTOP)] {
        control.machines.insert(
            name.to_string(),
            MachineEntry {
                syncthing: id.to_string(),
            },
        );
    }
    layout.save_control(&control).unwrap();

    let acme = home.join("src/acme");
    let mut context = ContextConfig {
        machines: vec!["laptop".to_string(), "desktop".to_string()],
        ..ContextConfig::default()
    };
    context
        .tools
        .insert("claude".to_string(), ToolDecl::default());
    config::save(&paths::context_config(&acme), &context).unwrap();
    registry::register(&layout, "laptop", &acme).unwrap();

    let fake = Arc::new(FakeTransport::new(LAPTOP));
    fake.set_connected(DESKTOP, true);
    let scripted = Arc::new(Scripted {
        fake: Arc::clone(&fake),
        events: Mutex::new(None),
        subs: Mutex::new(Vec::new()),
    });
    let platform = Arc::new(FakePlatform::default());
    let clock = Arc::new(FakeClock::new());
    let runner = Arc::new(FakeRunner::default());
    let dead = Arc::new(Mutex::new(BTreeSet::new()));
    let daemon = Daemon::new(
        &layout,
        scripted.clone(),
        platform.clone(),
        options(&clock, &runner, &dead),
    )
    .unwrap();
    World {
        _tmp: tmp,
        acme_id: folder_id(&acme),
        layout,
        fake,
        scripted,
        platform,
        clock,
        runner,
        dead,
        daemon,
        acme,
    }
}

impl World {
    fn write(&self, rel: &str, text: &str) -> PathBuf {
        let path = self.acme.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    }

    fn log(&self) -> Vec<String> {
        let entries = self.daemon.inner.log.tail(100).unwrap();
        entries
            .iter()
            .map(|e| format!("{}: {}", e.kind, e.text))
            .collect()
    }

    fn logged(&self, text: &str) -> bool {
        self.log().iter().any(|line| line.contains(text))
    }

    fn arrived(&self, rel: &str) {
        self.daemon.handle_event(&EventKind::ItemFinished {
            folder: self.acme_id.clone(),
            path: rel.to_string(),
            error: None,
        });
    }

    fn changed_here(&self, rel: &str) {
        self.daemon.handle_event(&EventKind::LocalChange {
            folder: self.acme_id.clone(),
            path: rel.to_string(),
        });
    }

    fn pending_conflicts(&self) -> usize {
        roam_conflicts::Store::at(self.layout.conflicts_dir())
            .pending()
            .unwrap()
            .len()
    }
}

// ------------------------------------------------------------------ tests

#[test]
fn first_tick_reconciles_and_writes_the_state_file() {
    let w = world();
    w.daemon.tick();

    // The control folder and the sync root are shared with the desktop.
    let folder = w.fake.folder(&w.acme_id).unwrap();
    assert_eq!(folder.devices, [DESKTOP]);
    assert!(w.fake.folder(&folder_id(&w.layout.control_dir)).is_some());
    // Only what the claude adapter lists leaves the profile.
    let ignores = w.fake.ignores(&w.acme_id).unwrap();
    assert!(
        ignores.contains(&"!/.roam/claude/projects".to_string()),
        "{ignores:#?}"
    );
    assert!(ignores.contains(&"/.roam/claude/.credentials.json".to_string()));
    assert!(w.logged("reconcile: "));

    let state = w.layout.load_machine_state("laptop").unwrap().unwrap();
    let peer = &state.folders[&w.acme_id].peers["desktop"];
    assert_eq!((peer.need_items, peer.percent), (0, 100.0));
    assert_eq!(state.folders[&w.acme_id].path, w.acme.display().to_string());
    assert_eq!(state.versions["claude"], "2.1.335");
    assert_eq!(state.versions["syncthing"], "2.1.7");
    assert_eq!(state.versions["roam"], env!("CARGO_PKG_VERSION"));
    assert!(!state.versions.contains_key("codex"), "not installed");
    assert!(state.checks["transport"].ok);

    let status = w.daemon.status(Some(&w.acme.join("api/src")));
    assert_eq!(status.roots.len(), 1);
    let root = &status.roots[0];
    assert_eq!(
        (root.name.as_str(), root.kind),
        ("acme", RootKind::SyncRoot)
    );
    assert_eq!(root.peers[0].machine, "desktop");
    assert_eq!(root.peers[0].state, PeerSync::InSync { last_handoff: None });
    assert_eq!(root.peers[0].line, "✓ in sync with desktop");
    assert!(status.transport.ok && status.reconcile_error.is_none());
    // Without a directory: every folder, the control folder included.
    assert_eq!(w.daemon.status(None).roots.len(), 2);

    let fresh = w.daemon.freshness_summary(Some(&w.acme));
    assert_eq!((fresh.level, fresh.short.as_str()), (Level::Ok, "⇅ ✓"));
    assert_eq!(fresh.folder.as_deref(), Some("acme"));
    let outside = w
        .daemon
        .freshness_summary(Some(Path::new("/somewhere/else")));
    assert_eq!((outside.level, outside.line.as_str()), (Level::None, ""));

    // Nothing changed: no second reconcile, no second write.
    w.fake.clear_calls();
    w.clock.advance(30);
    w.daemon.tick();
    assert!(w.fake.calls().is_empty(), "{:?}", w.fake.calls());
    let again = w.layout.load_machine_state("laptop").unwrap().unwrap();
    assert_eq!(again.updated, state.updated);
    // The heartbeat still writes it.
    w.clock.advance(600);
    w.daemon.tick();
    let beat = w.layout.load_machine_state("laptop").unwrap().unwrap();
    assert!(beat.updated > state.updated);
}

#[test]
fn freshness_follows_the_transport() {
    let w = world();
    w.daemon.tick();
    let refresh = |w: &World| {
        w.clock.advance(11);
        w.daemon.tick();
        w.daemon.freshness_summary(Some(&w.acme))
    };

    w.fake.set_peer_need(&w.acme_id, DESKTOP, 14);
    let sending = refresh(&w);
    assert_eq!(
        (sending.level, sending.short.as_str()),
        (Level::Syncing, "⇡ 14")
    );
    assert_eq!(sending.line, "⇡ 14 files to desktop");

    w.fake.set_local_need(&w.acme_id, 32);
    let receiving = refresh(&w);
    assert_eq!(receiving.short, "⇣ 32");
    assert_eq!(receiving.receiving, 32);

    // The desktop drops off without a handoff; `last_seen` is what the
    // daemon noted when it saw the disconnect.
    w.fake.set_local_need(&w.acme_id, 0);
    w.fake.set_connected(DESKTOP, false);
    let gone = refresh(&w);
    assert_eq!(gone.level, Level::Warn);
    assert_eq!(gone.short, "⚠ desktop now");
    let seen = w.clock.now();
    assert_eq!(
        gone.stale,
        Some(StalePeer {
            machine: "desktop".to_string(),
            at: Some(seen),
        })
    );
    assert!(gone.line.contains("without a handoff"), "{}", gone.line);
    w.clock.advance(3 * 86_400);
    assert_eq!(w.daemon.freshness_summary(None).short, "⚠ desktop 3d");

    // Its state file arrives with a clean handoff.
    let at = w.clock.now();
    let state = roam_core::state::MachineState {
        machine: "desktop".to_string(),
        updated: at,
        handoff: Some(roam_core::state::Handoff {
            at,
            peers: vec!["laptop".to_string()],
            reason: "sleep".to_string(),
        }),
        ..Default::default()
    };
    w.layout.save_machine_state(&state).unwrap();
    let clean = refresh(&w);
    assert_eq!((clean.level, clean.short.as_str()), (Level::Ok, "⇅ ✓"));
    assert_eq!(clean.stale, None);
    assert_eq!(
        clean.line,
        format!("✓ desktop handed off at {}", hhmm_utc(at))
    );

    // Back after the handoff: in sync, and the handoff still tells how it
    // last went away.
    w.clock.advance(600);
    w.fake.set_peer_need(&w.acme_id, DESKTOP, 0);
    w.fake.set_connected(DESKTOP, true);
    let back = refresh(&w);
    let note = format!(
        "✓ in sync with desktop (it handed off cleanly at {})",
        hhmm_utc(at)
    );
    assert_eq!(back.line, note);
    // It drops off again without a handoff, then comes back: that old
    // handoff no longer covers the last time it went away.
    w.clock.advance(600);
    w.fake.set_connected(DESKTOP, false);
    assert!(refresh(&w).line.contains("without a handoff"));
    w.clock.advance(600);
    w.fake.set_connected(DESKTOP, true);
    assert_eq!(refresh(&w).line, "✓ in sync with desktop");

    // The disconnect is kept in the state file, so a restarted daemon (an
    // upgrade, a reboot) knows it too.
    assert!(w.daemon.write_state(true));
    let restarted = Daemon::new(
        &w.layout,
        w.scripted.clone(),
        w.platform.clone(),
        options(&w.clock, &w.runner, &w.dead),
    )
    .unwrap();
    restarted.tick();
    assert_eq!(
        restarted.freshness_summary(Some(&w.acme)).line,
        "✓ in sync with desktop"
    );
}

#[test]
fn transport_down_is_reported_and_retried() {
    let w = world();
    let methods = [
        "device_id",
        "devices",
        "folders",
        "connections",
        "status",
        "events",
    ];
    for method in methods {
        w.fake.fail_on(method, "connection refused");
    }
    w.daemon.tick();
    assert!(w.daemon.poll_events(Duration::ZERO).is_err());

    let status = w.daemon.status(None);
    assert!(!status.transport.ok);
    assert_eq!(
        status.transport.error.as_deref(),
        Some("transport: connection refused")
    );
    // The folders are known all the same: the desired state needs no transport.
    assert_eq!(status.roots.len(), 2);
    let fresh = w.daemon.freshness_summary(Some(&w.acme));
    assert_eq!(
        (fresh.level, fresh.short.as_str()),
        (Level::Down, "⚠ sync down")
    );
    let state = w.layout.load_machine_state("laptop").unwrap().unwrap();
    assert!(!state.checks["transport"].ok);
    assert_eq!(
        w.log().iter().filter(|l| l.contains("unreachable")).count(),
        1
    );

    // Still down: it backs off instead of hammering.
    w.daemon.tick();
    assert!(w.fake.folder(&w.acme_id).is_none());

    w.fake.fail_clear();
    w.clock.advance(5);
    w.daemon.tick();
    w.clock.advance(5);
    w.daemon.tick();
    assert!(w.fake.folder(&w.acme_id).is_some());
    assert!(w.daemon.status(None).transport.ok);
    assert!(w.logged("transport: reachable again"));
    assert_eq!(w.daemon.freshness_summary(Some(&w.acme)).level, Level::Ok);
    let state = w.layout.load_machine_state("laptop").unwrap().unwrap();
    assert!(state.checks["transport"].ok);
}

#[test]
fn events_skip_the_backlog_and_restart_from_zero() {
    let w = world();
    w.daemon.tick();
    // Before the daemon started: not replayed.
    w.fake.push_event(EventKind::DeviceDisconnected {
        device: DESKTOP.to_string(),
    });
    assert_eq!(w.daemon.poll_events(Duration::ZERO).unwrap(), 0);
    assert!(!w.logged("peer: desktop disconnected"));
    assert_eq!(w.daemon.state().cursor, 1);

    w.fake.push_event(EventKind::DeviceConnected {
        device: DESKTOP.to_string(),
    });
    w.fake
        .push_event(EventKind::Other("ConfigSaved".to_string()));
    assert_eq!(w.daemon.poll_events(Duration::ZERO).unwrap(), 2);
    // The desktop was connected all along: one more connection is no news.
    w.daemon.tick();
    assert!(!w.logged("peer: desktop"));
    assert_eq!(w.daemon.state().cursor, 3);
    assert_eq!(w.daemon.poll_events(Duration::ZERO).unwrap(), 0);

    // The transport restarted: its IDs start again below the cursor.
    let restarted = vec![
        Event {
            id: 1,
            kind: EventKind::DeviceDisconnected {
                device: DESKTOP.to_string(),
            },
        },
        Event {
            id: 2,
            kind: EventKind::Other("x".to_string()),
        },
    ];
    *w.scripted.events.lock().unwrap() = Some(restarted);
    assert_eq!(w.daemon.poll_events(Duration::ZERO).unwrap(), 0);
    {
        let st = w.daemon.state();
        assert_eq!(st.cursor, 0);
        assert!(st.needs_reconcile && st.scan_wanted);
    }
    assert!(w.logged("transport: restarted"));
    assert_eq!(w.daemon.poll_events(Duration::ZERO).unwrap(), 2);
    assert_eq!(w.daemon.state().cursor, 2);
}

#[test]
fn config_changes_trigger_a_reconcile() {
    let w = world();
    w.daemon.tick();
    assert!(!w.daemon.state().needs_reconcile);

    // Arriving through sync: a context file, the registry, the control config.
    w.arrived("api/.roam/roam.toml");
    assert!(w.daemon.state().needs_reconcile);
    w.daemon.tick();
    assert!(!w.daemon.state().needs_reconcile);
    w.arrived("api/src/main.rs");
    assert!(!w.daemon.state().needs_reconcile);
    w.daemon.handle_event(&EventKind::ItemFinished {
        folder: folder_id(&w.layout.control_dir),
        path: "contexts/roam-1/desktop.toml".to_string(),
        error: None,
    });
    assert!(w.daemon.state().needs_reconcile);
    w.daemon.tick();

    // A local edit: the context now lives on this machine only.
    let file = paths::context_config(&w.acme);
    let mut context: ContextConfig = config::load(&file).unwrap().unwrap();
    context.machines = vec!["laptop".to_string()];
    config::save(&file, &context).unwrap();
    // Later than the registry entry, whatever second this runs in.
    let later = std::time::SystemTime::now() + Duration::from_secs(10);
    std::fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(later)
        .unwrap();
    w.fake.clear_calls();
    w.daemon.tick();
    assert!(
        w.fake.calls().is_empty(),
        "checked every watch_interval only"
    );
    w.clock.advance(3);
    w.daemon.tick();
    assert!(
        w.fake
            .calls()
            .contains(&format!("remove_folder {}", w.acme_id))
    );
    assert!(w.fake.folder(&w.acme_id).is_none());
    assert!(w.acme.join(".roam/roam.toml").is_file(), "files stay");
    assert!(w.logged("stop syncing"));

    let status = w.daemon.status(Some(&w.acme));
    assert_eq!(status.roots.len(), 1);
    assert_eq!(status.roots[0].kind, RootKind::LocalOnly);
    assert_eq!(w.daemon.freshness_summary(Some(&w.acme)).level, Level::None);

    // On request, with the plan as the answer.
    context.machines.push("desktop".to_string());
    config::save(&file, &context).unwrap();
    let later = std::time::SystemTime::now() + Duration::from_secs(20);
    std::fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(later)
        .unwrap();
    let Ok(Response::Reconcile(plan)) = w.daemon.handle(Request::Reconcile) else {
        panic!("not a plan");
    };
    assert!(plan.applied && plan.error.is_none());
    assert!(
        plan.actions.iter().any(|a| a.starts_with("share ")),
        "{:?}",
        plan.actions
    );
    assert!(w.fake.folder(&w.acme_id).is_some());
}

#[test]
fn a_bad_config_is_reported_and_does_not_stop_the_daemon() {
    let w = world();
    std::fs::write(w.layout.control_config(), "[machines]\nlaptop = 3\n").unwrap();
    w.daemon.tick();
    let status = w.daemon.status(None);
    assert!(status.reconcile_error.unwrap().contains("invalid TOML"));
    assert!(w.logged("reconcile: failed"));
    let Ok(Response::Reconcile(plan)) = w.daemon.handle(Request::Reconcile) else {
        panic!("not a plan");
    };
    assert!(!plan.applied && plan.error.is_some());
}

const CONFLICT: &str = "NOTES.sync-conflict-20261203-101500-P56IOI7.md";

#[test]
fn a_conflict_made_here_is_resolved_at_once() {
    let w = world();
    w.daemon.tick();
    w.write("NOTES.md", "the desktop's newer text\n");
    let conflict = w.write(CONFLICT, "what was written here\n");
    w.changed_here(CONFLICT);

    assert!(!conflict.exists());
    assert_eq!(
        std::fs::read_to_string(w.acme.join("NOTES.md")).unwrap(),
        "the desktop's newer text\n"
    );
    assert_eq!(w.pending_conflicts(), 1);
    let notes = w.platform.notes();
    assert_eq!(notes.len(), 1);
    assert!(
        notes[0].starts_with("1 conflict: acme/NOTES.md"),
        "{}",
        notes[0]
    );
    assert!(w.logged("conflict: acme/NOTES.md"));

    let status = w.daemon.status(Some(&w.acme));
    assert_eq!((status.conflicts, status.roots[0].conflicts), (1, 1));
    let fresh = w.daemon.freshness_summary(Some(&w.acme));
    assert_eq!(
        (fresh.level, fresh.short.as_str()),
        (Level::Warn, "⚠ 1 conflict")
    );
    assert!(fresh.line.ends_with("⚠ 1 conflict"), "{}", fresh.line);
    w.clock.advance(6);
    w.daemon.tick();
    let state = w.layout.load_machine_state("laptop").unwrap().unwrap();
    assert_eq!(state.folders[&w.acme_id].conflicts, 1);
}

#[test]
fn a_conflict_from_a_peer_is_left_to_that_peer() {
    let w = world();
    w.daemon.tick();
    w.write("NOTES.md", "newer\n");
    let conflict = w.write(CONFLICT, "older\n");
    w.arrived(CONFLICT);
    w.daemon.tick();
    assert!(conflict.exists());

    // Copies no longer sync, so this one is a leftover from before: the
    // desktop's own resolution cannot remove it here. Ten minutes later
    // it is resolved here, with the desktop online or not.
    w.clock.advance(599);
    w.daemon.tick();
    assert!(conflict.exists());
    w.clock.advance(2);
    w.daemon.tick();
    assert!(!conflict.exists());
    assert_eq!(w.pending_conflicts(), 1);

    // One the peer resolved is forgotten when its deletion arrives.
    let other = w.write("TODO.sync-conflict-20261203-101500-P56IOI7.md", "x\n");
    w.arrived("TODO.sync-conflict-20261203-101500-P56IOI7.md");
    assert_eq!(w.daemon.state().peer_conflicts.len(), 1);
    std::fs::remove_file(other).unwrap();
    w.daemon.tick();
    assert!(w.daemon.state().peer_conflicts.is_empty());
}

#[test]
fn the_start_scan_resolves_what_was_made_here() {
    let w = world();
    w.write("NOTES.md", "newer\n");
    // The desktop won: the copy was made here, where the older text was.
    let made_here = w.write(CONFLICT, "older\n");
    // This laptop won: the copy was made on the desktop and synced here.
    w.write("TODO.md", "newer\n");
    let made_there = w.write("TODO.sync-conflict-20261203-101500-MFZWI3D.md", "older\n");
    // Rebuildable folders are not searched.
    let ignored = w.write(
        "node_modules/a.sync-conflict-20261203-101500-P56IOI7.js",
        "x",
    );

    w.daemon.tick();
    assert!(!made_here.exists());
    assert!(made_there.exists() && ignored.exists());
    assert_eq!(w.pending_conflicts(), 1);
    assert_eq!(w.daemon.state().peer_conflicts.len(), 1);

    // Wake scans again, and finds what appeared while asleep.
    w.write("b.txt", "newer\n");
    let asleep = w.write("b.sync-conflict-20261203-111500-P56IOI7.txt", "older\n");
    w.daemon.on_power(PowerEvent::DidWake);
    assert!(!asleep.exists());
    assert_eq!(w.pending_conflicts(), 2);
}

#[test]
fn a_transcript_merge_waits_for_a_quiet_session() {
    let w = world();
    w.daemon.tick();
    let dir = ".roam/claude/projects/-Users-me-src-acme";
    let line = |uuid: &str, parent: &str, at: &str| {
        format!(
            "{{\"uuid\":\"{uuid}\",\"parentUuid\":{parent},\"type\":\"user\",\"timestamp\":\"2026-12-03T{at}:00Z\"}}\n"
        )
    };
    let root = line("a", "null", "19:00");
    let session = w.write(
        &format!("{dir}/049921b8-1c1f-4a9e-9a53-0d9d6a2b7c11.jsonl"),
        &format!("{root}{}", line("b", "\"a\"", "19:40")),
    );
    let name = "049921b8-1c1f-4a9e-9a53-0d9d6a2b7c11.sync-conflict-20261203-194012-P56IOI7.jsonl";
    let conflict = w.write(
        &format!("{dir}/{name}"),
        &format!("{root}{}", line("c", "\"a\"", "19:30")),
    );

    // A window on this machine has the session open.
    let id = "049921b8-1c1f-4a9e-9a53-0d9d6a2b7c11";
    w.daemon.session_watch("claude", id, &session, 4242, false);
    assert_eq!(w.daemon.session_check(id), SessionState::Fresh);

    // The session file was written this second: an agent may be appending.
    w.changed_here(&format!("{dir}/{name}"));
    assert!(conflict.exists());
    assert_eq!(w.daemon.state().deferred.len(), 1);
    w.daemon.tick();
    assert!(conflict.exists());

    w.clock.advance(6);
    w.daemon.tick();
    assert!(!conflict.exists());
    assert!(w.daemon.state().deferred.is_empty());
    let merged = std::fs::read_to_string(session).unwrap();
    assert_eq!(merged.lines().count(), 3, "{merged}");
    assert!(merged.contains("\"uuid\":\"c\""));
    assert!(w.logged("conflict: claude 049921b8"), "{:?}", w.log());
    // A merge loses nothing, so nobody is disturbed.
    assert!(w.platform.notes().is_empty());
    assert_eq!(w.pending_conflicts(), 0);
    // But the open window lacks the other machine's turns (found on real
    // machines, where the merge ran on the mini): its next prompt is held.
    match w.daemon.session_check(id) {
        SessionState::Stale { machine, .. } => assert_eq!(machine, "desktop"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_mise_config_that_arrives_is_trusted_and_installed() {
    let w = world();
    w.daemon.tick();
    let before = w.runner.calls().len();
    let config = w.write("api/mise.toml", "[tools]\nnode = \"24\"\n");
    std::fs::write(w.acme.join("api/Cargo.toml"), "").unwrap();

    w.changed_here("api/mise.toml"); // a local edit is the user's business
    w.arrived("api/Cargo.toml");
    assert_eq!(w.daemon.run_mise_queue(), 0);
    w.arrived("api/mise.toml");
    w.arrived("api/mise.toml");
    assert_eq!(w.daemon.run_mise_queue(), 1);

    let calls = &w.runner.calls()[before..];
    let api = Some(w.acme.join("api"));
    assert_eq!(
        calls,
        [
            (api.clone(), format!("mise trust {}", config.display())),
            (api, "mise install".to_string()),
        ]
    );
    assert!(
        w.logged("mise: installed node 24.1.0 in acme"),
        "{:?}",
        w.log()
    );

    // Outside a declared context nothing is trusted: the control folder.
    w.daemon.handle_event(&EventKind::ItemFinished {
        folder: folder_id(&w.layout.control_dir),
        path: "mise.toml".to_string(),
        error: None,
    });
    // Arrived and deleted again before its turn.
    w.arrived("gone/mise.toml");
    assert_eq!(w.daemon.run_mise_queue(), 0);
}

#[test]
fn sleep_hands_off_then_lets_the_machine_sleep() {
    let w = world();
    w.daemon.tick();
    let slept = Arc::new(AtomicBool::new(false));
    let ack = |slept: &Arc<AtomicBool>| {
        let slept = Arc::clone(slept);
        PowerEvent::WillSleep(SleepAck::new(move || slept.store(true, Ordering::SeqCst)))
    };

    // The desktop needs 14 files and has them three polls later.
    w.fake
        .queue_peer_need(&w.acme_id, DESKTOP, &[14, 14, 14, 14, 0]);
    w.fake.clear_calls();
    w.daemon.on_power(ack(&slept));
    assert!(slept.load(Ordering::SeqCst));
    assert!(w.fake.calls().contains(&format!("rescan {}", w.acme_id)));
    assert!(w.logged("sleep: 14 files → desktop ✓ 3s"), "{:?}", w.log());
    let state = w.layout.load_machine_state("laptop").unwrap().unwrap();
    let handoff = state.handoff.unwrap();
    assert_eq!(
        (handoff.peers, handoff.reason.as_str()),
        (vec!["desktop".to_string()], "sleep")
    );
    let first = handoff.at;

    // Not in time: the budget is kept, the old record stays, sleep goes on.
    w.clock.advance(100);
    w.fake.set_peer_need(&w.acme_id, DESKTOP, 9);
    slept.store(false, Ordering::SeqCst);
    let started = w.clock.now();
    w.daemon.on_power(ack(&slept));
    assert!(slept.load(Ordering::SeqCst));
    assert_eq!(w.clock.now() - started, 20);
    assert!(
        w.logged("sleep: 9 files → desktop still needs 9 ✗ after 20s"),
        "{:?}",
        w.log()
    );
    let state = w.layout.load_machine_state("laptop").unwrap().unwrap();
    assert_eq!(state.handoff.unwrap().at, first);

    // Transport down: nothing to wait for, and sleep is never held up.
    w.fake.fail_on("connections", "connection refused");
    slept.store(false, Ordering::SeqCst);
    w.daemon.on_power(ack(&slept));
    assert!(slept.load(Ordering::SeqCst));
    w.fake.fail_clear();

    // `roam handoff` is the same thing on request.
    w.fake.set_peer_need(&w.acme_id, DESKTOP, 0);
    let Ok(Response::Handoff(summary)) = w.daemon.handle(Request::Handoff { timeout_secs: 5 })
    else {
        panic!("not a handoff");
    };
    assert!(summary.clean && !summary.nobody);
    assert_eq!(summary.peers, ["desktop"]);
    assert!(w.logged("handoff: 0 files → desktop ✓ 0s"));
    let state = w.layout.load_machine_state("laptop").unwrap().unwrap();
    assert_eq!(state.handoff.unwrap().reason, "manual");
}

#[test]
fn wake_reconnects_peers_at_once() {
    let w = world();
    w.daemon.tick();
    w.fake.set_connected(DESKTOP, false);
    w.fake.clear_calls();
    w.daemon.on_power(PowerEvent::DidWake);
    let calls = w.fake.calls();
    let pause = calls
        .iter()
        .position(|c| *c == format!("pause_device {DESKTOP}"));
    let resume = calls
        .iter()
        .position(|c| *c == format!("resume_device {DESKTOP}"));
    assert!(pause.is_some() && pause < resume, "{calls:?}");
    assert!(w.logged("wake: reconnecting desktop"));

    // A connected peer is not interrupted.
    w.fake.set_connected(DESKTOP, true);
    w.fake.clear_calls();
    w.daemon.on_power(PowerEvent::DidWake);
    assert!(!w.fake.calls().iter().any(|c| c.starts_with("pause_device")));
}

#[test]
fn low_battery_warns_once_per_discharge() {
    let w = world();
    w.daemon.tick();
    let later = |w: &World| {
        w.clock.advance(61);
        w.daemon.tick();
        w.platform.notes().len()
    };
    // Low, and everything already reached the desktop: nothing to say.
    w.platform.set_battery(8, false);
    assert_eq!(later(&w), 0);

    w.fake.set_peer_need(&w.acme_id, DESKTOP, 14);
    assert_eq!(later(&w), 1);
    assert_eq!(
        w.platform.notes()[0],
        "Battery at 8%: 14 files not on desktop yet."
    );
    w.platform.set_battery(6, false);
    assert_eq!(later(&w), 1, "once per discharge");

    w.platform.set_battery(7, true);
    assert_eq!(later(&w), 1);
    w.platform.set_battery(30, false);
    assert_eq!(later(&w), 1, "above the threshold");
    w.platform.set_battery(9, false);
    assert_eq!(later(&w), 2);
    assert!(w.logged("battery: 9%: 14 files not on desktop yet"));
}

#[test]
fn a_session_continued_elsewhere_is_stale() {
    let w = world();
    w.daemon.tick();
    let id = "6f1c2a9e-1c1f-4a9e-9a53-0d9d6a2b7c11";
    let rel = format!(".roam/claude/projects/-Users-me-src-acme/{id}.jsonl");
    let transcript = w.acme.join(&rel);
    let info = |by: &str, version: &str, modified: i64| FileInfo {
        modified_by: by.to_string(),
        version: version.to_string(),
        modified,
        deleted: false,
    };
    w.fake
        .set_file_info(&w.acme_id, &rel, info("MFZWI3D", "v1", 100));

    assert_eq!(w.daemon.session_check(id), SessionState::Unknown);
    assert!(
        w.daemon
            .session_watch("claude", id, &transcript, 4242, false)
            .tracked
    );
    assert_eq!(w.daemon.session_check(id), SessionState::Fresh);
    // The agent itself appends: a new version, written by this device.
    w.fake
        .set_file_info(&w.acme_id, &rel, info("MFZWI3D", "v2", 200));
    assert_eq!(w.daemon.session_check(id), SessionState::Fresh);

    let at = 19 * 3600 + 40 * 60;
    w.fake
        .set_file_info(&w.acme_id, &rel, info("P56IOI7", "v3", at));
    let stale = SessionState::Stale {
        machine: "desktop".to_string(),
        at,
        message: "continued on desktop at 19:40. Exit, then: roam resume 6f1c2a9e".to_string(),
    };
    assert_eq!(w.daemon.session_check(id), stale);
    // It stays stale whatever is written afterwards.
    w.fake
        .set_file_info(&w.acme_id, &rel, info("MFZWI3D", "v4", at + 5));
    assert_eq!(w.daemon.session_check(id), stale);
    // Found on real machines: the window wrote to the file (Claude Code's
    // recap) after the other machine's version arrived and before the next
    // prompt. The arrival alone marks it.
    let id2 = "7a2b3c4d-0000-4000-8000-000000000000";
    let rel2 = format!(".roam/claude/projects/-Users-me-src-acme/{id2}.jsonl");
    w.fake
        .set_file_info(&w.acme_id, &rel2, info("MFZWI3D", "v1", 100));
    w.daemon
        .session_watch("claude", id2, &w.acme.join(&rel2), 4242, false);
    w.fake
        .set_file_info(&w.acme_id, &rel2, info("P56IOI7", "v2", at));
    w.arrived(&rel2);
    w.fake
        .set_file_info(&w.acme_id, &rel2, info("MFZWI3D", "v3", at + 60));
    assert!(matches!(
        w.daemon.session_check(id2),
        SessionState::Stale { ref machine, .. } if machine == "desktop"
    ));
    assert!(
        w.platform.notes().is_empty(),
        "Claude Code is told by its hook"
    );
    // `/resume` of the open session in the same window fires SessionStart
    // again without reading the transcript: still stale.
    w.daemon
        .session_watch("claude", id, &w.acme.join(&rel), 4242, false);
    assert_eq!(w.daemon.session_check(id), stale);
    // Exit and resume: a new process has read the transcript as it is now.
    w.daemon
        .session_watch("claude", id, &w.acme.join(&rel), 4343, false);
    assert_eq!(w.daemon.session_check(id), SessionState::Fresh);
    w.daemon
        .session_watch("claude", id, &w.acme.join(&rel), 4242, false);

    // An agent without hooks gets a notification when the file arrives.
    let other = "0aa1b2c3-0000-4000-8000-000000000000";
    let other_rel = format!(".roam/claude/projects/-Users-me-src-acme/{other}.jsonl");
    w.fake
        .set_file_info(&w.acme_id, &other_rel, info("MFZWI3D", "v1", 100));
    w.daemon
        .session_watch("codex", other, &w.acme.join(&other_rel), 4243, true);
    w.arrived(&other_rel);
    assert!(w.platform.notes().is_empty(), "nothing changed yet");
    w.fake
        .set_file_info(&w.acme_id, &other_rel, info("P56IOI7", "v2", at));
    w.arrived(&other_rel);
    w.arrived(&other_rel);
    let notes = w.platform.notes();
    assert_eq!(notes.len(), 1);
    assert_eq!(
        notes[0],
        "✋ codex: continued on desktop at 19:40. Exit, then: roam resume 0aa1b2c3"
    );
    assert!(w.logged("session: codex 0aa1b2c3 continued on desktop"));

    // Not in a synced folder: accepted, never stale.
    let loose = Path::new("/tmp/elsewhere/x.jsonl");
    assert!(
        !w.daemon
            .session_watch("claude", "loose", loose, 4242, false)
            .tracked
    );
    assert_eq!(w.daemon.session_check("loose"), SessionState::Fresh);

    // The agent exited: its sessions are forgotten.
    w.dead.lock().unwrap().insert(4242);
    w.daemon.tick();
    assert_eq!(w.daemon.session_check(id), SessionState::Unknown);
    assert_eq!(w.daemon.session_check("loose"), SessionState::Unknown);
    assert_eq!(
        w.daemon.session_check(other),
        SessionState::Stale {
            machine: "desktop".to_string(),
            at,
            message: "continued on desktop at 19:40. Exit, then: roam resume 0aa1b2c3".to_string(),
        }
    );
}

#[test]
fn ls_lists_every_context() {
    let w = world();
    // A nested repo, and a context that only the desktop has.
    let api = w.acme.join("api");
    std::fs::create_dir_all(api.join(".git")).unwrap();
    let mut nested = ContextConfig::default();
    nested.tools.insert(
        "gh".to_string(),
        ToolDecl {
            profile: Some("oss".to_string()),
            ..ToolDecl::default()
        },
    );
    config::save(&paths::context_config(&api), &nested).unwrap();
    registry::register(&w.layout, "laptop", &api).unwrap();

    let Ok(Response::Ls(contexts)) = w.daemon.handle(Request::Ls) else {
        panic!("not a list");
    };
    let names: Vec<&str> = contexts.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["~", "acme", "api"]);
    assert_eq!(contexts[0].machines, ["desktop", "laptop"]);
    let acme = &contexts[1];
    assert_eq!(acme.kind.as_deref(), Some("workspace"));
    assert_eq!(acme.machines, ["laptop", "desktop"]);
    assert_eq!(
        acme.tools[0].home.as_deref(),
        Some(w.acme.join(".roam/claude").as_path())
    );
    let api_info = &contexts[2];
    assert_eq!(api_info.kind.as_deref(), Some("repo"));
    assert_eq!(api_info.sync_root.as_deref(), Some(w.acme.as_path()));
    assert_eq!(api_info.tools[0].profile.as_deref(), Some("oss"));
    assert_eq!(
        api_info.tools[0].home,
        Some(w.layout.named_profile("gh", "oss"))
    );
}

#[test]
fn the_wire_format_is_stable() {
    let request = crate::api::RequestEnvelope {
        v: 1,
        request: Request::Freshness {
            dir: Some(PathBuf::from("/x")),
        },
    };
    assert_eq!(
        serde_json::to_string(&request).unwrap(),
        r#"{"v":1,"request":{"type":"freshness","dir":"/x"}}"#
    );
    let parsed: crate::api::RequestEnvelope =
        serde_json::from_str(r#"{"v":1,"request":{"type":"status"}}"#).unwrap();
    assert_eq!(
        parsed.request,
        Request::Status {
            dir: None,
            fresh: false
        }
    );
    let reply = crate::api::ResponseEnvelope {
        v: 1,
        ok: Some(Response::Session(SessionState::Fresh)),
        error: None,
    };
    assert_eq!(
        serde_json::to_string(&reply).unwrap(),
        r#"{"v":1,"ok":{"type":"session","data":{"state":"fresh"}}}"#
    );
}

// ----------------------------------------------------------------- socket

fn connect(layout: &Layout) -> Client {
    for _ in 0..500 {
        if let Ok(client) = Client::connect(layout) {
            return client;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("the daemon did not start");
}

fn raw(layout: &Layout, line: &str) -> crate::api::ResponseEnvelope {
    use std::io::{BufRead, BufReader, Write};
    let mut stream = std::os::unix::net::UnixStream::connect(layout.socket()).unwrap();
    stream.write_all(line.as_bytes()).unwrap();
    stream.write_all(b"\n").unwrap();
    let mut answer = String::new();
    BufReader::new(stream).read_line(&mut answer).unwrap();
    serde_json::from_str(&answer).unwrap()
}

#[test]
fn socket_round_trip() {
    use std::os::unix::fs::PermissionsExt;
    let w = world();
    assert!(matches!(
        Client::connect(&w.layout),
        Err(ClientError::NotRunning)
    ));
    assert!(!crate::client::is_running(&w.layout));

    let server = {
        let daemon = w.daemon.clone();
        std::thread::spawn(move || daemon.serve())
    };
    let mut client = connect(&w.layout);
    let pong = client.ping().unwrap();
    assert_eq!((pong.machine.as_str(), pong.protocol), ("laptop", 1));
    assert_eq!(pong.pid, std::process::id());
    assert!(crate::client::is_running(&w.layout));

    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&w.layout.socket()), 0o600);
    assert_eq!(mode(&w.layout.local_dir()), 0o700);

    // The loops run: wait for the first reconcile.
    let mut synced = false;
    for _ in 0..500 {
        let fresh = client.freshness(Some(&w.acme)).unwrap();
        if fresh.level == Level::Ok {
            synced = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(synced);
    let status = client.status(Some(&w.acme)).unwrap();
    assert_eq!(status.roots[0].peers[0].machine, "desktop");
    assert_eq!(client.ls().unwrap().len(), 2);
    assert!(
        client
            .log(10)
            .unwrap()
            .iter()
            .any(|e| e.kind == "daemon" && e.text == "started")
    );
    assert!(client.reconcile().unwrap().applied);
    assert!(client.handoff(Duration::from_secs(1)).unwrap().clean);
    assert_eq!(client.session_check("nope").unwrap(), SessionState::Unknown);

    // The shell hook's request is answered from memory.
    let started = std::time::Instant::now();
    for _ in 0..200 {
        client.freshness(Some(&w.acme)).unwrap();
    }
    let each = started.elapsed() / 200;
    assert!(each < Duration::from_millis(5), "{each:?} per request");

    // Bad lines get an error, not a closed door.
    let old = raw(&w.layout, r#"{"v":99,"request":{"type":"ping"}}"#);
    assert_eq!(old.error.unwrap().code, ErrorCode::UnsupportedVersion);
    assert_eq!(
        raw(&w.layout, "hello").error.unwrap().code,
        ErrorCode::BadRequest
    );
    let unknown = raw(&w.layout, r#"{"v":1,"request":{"type":"dance"}}"#);
    assert_eq!(unknown.error.unwrap().code, ErrorCode::BadRequest);

    // A second daemon sees the first and steps aside.
    let second = Daemon::new(
        &w.layout,
        w.scripted.clone(),
        w.platform.clone(),
        options(&w.clock, &w.runner, &w.dead),
    )
    .unwrap();
    assert_eq!(second.serve().unwrap(), Exit::AlreadyRunning);
    assert!(client.ping().is_ok());

    client.shutdown().unwrap();
    assert_eq!(server.join().unwrap().unwrap(), Exit::Shutdown);
    assert!(!w.layout.socket().exists());
    assert!(matches!(
        Client::connect(&w.layout),
        Err(ClientError::NotRunning)
    ));
    assert!(w.logged("daemon: stopped"));
}

#[test]
fn a_stale_socket_file_is_replaced() {
    let w = world();
    // What a daemon that was killed leaves behind.
    drop(std::os::unix::net::UnixListener::bind(w.layout.socket()).unwrap());
    assert!(w.layout.socket().exists());
    assert!(matches!(
        Client::connect(&w.layout),
        Err(ClientError::NotRunning)
    ));

    let server = {
        let daemon = w.daemon.clone();
        std::thread::spawn(move || daemon.serve())
    };
    let mut client = connect(&w.layout);
    assert_eq!(client.ping().unwrap().machine, "laptop");
    // Shutting down from inside, as a signal does.
    w.daemon.shutdown();
    assert_eq!(server.join().unwrap().unwrap(), Exit::Shutdown);
    assert!(!w.layout.socket().exists());
}

#[test]
fn a_machine_without_a_name_cannot_run_a_daemon() {
    let tmp = tempfile::tempdir().unwrap();
    let layout = Layout::under(tmp.path());
    let result = crate::run(
        &layout,
        Arc::new(FakeTransport::new(LAPTOP)),
        Arc::new(FakePlatform::default()),
        Options::default(),
    );
    assert!(matches!(
        result,
        Err(crate::Error::Core(roam_core::Error::MachineNameUnset))
    ));
}

#[test]
fn profile_rules_follow_the_adapter() {
    use crate::profiles::{allow_rules, profile_set, transcript};
    use roam_profiles::Registry;
    let w = world();
    let adapters = Registry::built_in();
    let claude = adapters.get("claude");
    let rules = allow_rules(claude, true, false);
    let at = |rule: &str| {
        rules
            .iter()
            .position(|r| r == rule)
            .unwrap_or_else(|| panic!("{rule}"))
    };
    // Denials come first: the first match wins.
    assert!(at("!*.lock") < at("settings.json"));
    assert!(at("!.credentials.json") < at("projects/"));
    assert!(allow_rules(claude, true, true).contains(&".credentials.json".to_string()));
    assert!(allow_rules(claude, false, false).is_empty());
    assert!(allow_rules(None, true, false).is_empty());

    let set = profile_set(&w.layout, &adapters);
    assert_eq!(set.profiles.len(), 1);
    assert_eq!(set.profiles[0].home, w.acme.join(".roam/claude"));
    assert!(set.default_profiles.is_empty() && set.warnings.is_empty());

    let home = w.acme.join(".roam/claude");
    let found = transcript(&set.owned, &home.join("projects/-x/049921b8.jsonl")).unwrap();
    assert_eq!(
        (found.tool.as_str(), found.id.as_str()),
        ("claude", "049921b8")
    );
    assert_eq!(transcript(&set.owned, &home.join("settings.json")), None);
    assert_eq!(transcript(&set.owned, &w.acme.join("NOTES.md")), None);
}

#[test]
fn contexts_are_wired_at_start_and_when_they_arrive() {
    let w = world();
    let mise_file = w.acme.join(roam_profiles::mise::CONFIG_REL);
    let settings = w.acme.join(".claude/settings.local.json");
    w.daemon.tick();
    let mise_text = std::fs::read_to_string(&mise_file).unwrap();
    assert!(mise_text.contains("CLAUDE_CONFIG_DIR"), "{mise_text}");
    // Claude's own variable is not for its settings: nothing else to set.
    assert!(!settings.exists());
    assert!(w.logged("wire: acme: mise"), "{:?}", w.log());
    // Nothing declares git: the user's git config is left alone.
    let user_gitconfig = w.layout.home.join(".gitconfig");
    assert!(!user_gitconfig.exists());

    // Once wired, a tick does nothing more.
    let lines = w.log().len();
    w.clock.advance(1);
    w.daemon.tick();
    assert_eq!(w.log().len(), lines);

    // A nested repo with its own git identity arrives from the desktop.
    let api = w.acme.join("api");
    std::fs::create_dir_all(api.join(".git")).unwrap();
    let mut nested = ContextConfig::default();
    nested.tools.insert("git".to_string(), ToolDecl::default());
    nested.tools.insert("gh".to_string(), ToolDecl::default());
    config::save(&paths::context_config(&api), &nested).unwrap();
    w.arrived("api/.roam/roam.toml");
    w.daemon.tick();

    let managed = std::fs::read_to_string(w.layout.managed_gitconfig()).unwrap();
    assert!(
        managed.contains(&format!("gitdir:{}/", api.display())),
        "{managed}"
    );
    assert!(managed.contains(".roam/git/config"));
    let user = std::fs::read_to_string(&user_gitconfig).unwrap();
    assert!(user.contains(&w.layout.managed_gitconfig().display().to_string()));
    let api_mise = std::fs::read_to_string(api.join(roam_profiles::mise::CONFIG_REL)).unwrap();
    assert!(api_mise.contains("GH_CONFIG_DIR"), "{api_mise}");
    let api_settings = std::fs::read_to_string(api.join(".claude/settings.local.json")).unwrap();
    assert!(api_settings.contains("GH_CONFIG_DIR") && api_settings.contains("GIT_OPTIONAL_LOCKS"));
    assert!(w.logged("wire: api: mise, claude settings"));
    assert!(w.logged("wire: git: identities for api"));
    assert!(w.logged("~/.gitconfig now includes"));

    // Logins are never run.
    assert!(
        w.runner
            .calls()
            .iter()
            .all(|(_, c)| !c.contains("auth") && !c.contains("login")),
        "{:?}",
        w.runner.calls()
    );
    // A local edit is the CLI's business.
    w.changed_here("api/.roam/roam.toml");
    assert!(w.daemon.state().wire_pending.is_empty());
}

#[test]
fn mise_install_on_request() {
    let w = world();
    let api = w.acme.join("api");
    std::fs::create_dir_all(&api).unwrap();
    assert_eq!(
        w.daemon.mise_install(Path::new("/elsewhere"), false),
        MiseInstall::NotInContext
    );
    assert_eq!(w.daemon.mise_install(&api, false), MiseInstall::NoConfig);

    let config = w.write("api/mise.toml", "[tools]\nnode = \"24\"\n");
    let parent = w.write(".mise.toml", "[tools]\n");
    let Ok(Response::MiseInstall(state)) = w.daemon.handle(Request::MiseInstall {
        dir: api.clone(),
        background: false,
    }) else {
        panic!("not a mise answer");
    };
    assert_eq!(
        state,
        MiseInstall::Installed {
            tools: vec!["node 24.1.0".to_string()]
        }
    );
    let calls: Vec<String> = w.runner.calls().into_iter().map(|(_, c)| c).collect();
    assert_eq!(
        calls,
        [
            format!("mise trust {}", config.display()),
            format!("mise trust {}", parent.display()),
            "mise install".to_string(),
        ]
    );
    assert!(w.logged("mise: installed node 24.1.0 in acme"));

    // Another install is running: queued behind it.
    let busy = w.daemon.inner.mise_lock.lock().unwrap();
    assert_eq!(w.daemon.mise_install(&api, false), MiseInstall::InProgress);
    drop(busy);
    assert_eq!(w.daemon.mise_install(&api, true), MiseInstall::Queued);
    assert_eq!(w.daemon.run_mise_queue(), 1, "the same job is queued once");
}

#[test]
fn file_info_names_the_machine() {
    let w = world();
    w.daemon.tick();
    let rel = ".roam/claude/projects/-x/6f1c.jsonl";
    let path = w.acme.join(rel);
    let ask = |path: &Path| match w.daemon.handle(Request::FileInfo {
        path: path.to_path_buf(),
    }) {
        Ok(Response::FileInfo(report)) => Ok(report),
        Ok(other) => panic!("{other:?}"),
        Err(e) => Err(e),
    };

    let outside = ask(Path::new("/elsewhere/x")).unwrap();
    assert!(!outside.synced && outside.info.is_none());
    let unknown = ask(&path).unwrap();
    assert_eq!((unknown.synced, unknown.info), (true, None));
    assert_eq!(unknown.folder.as_deref(), Some(w.acme_id.as_str()));

    w.fake.set_file_info(
        &w.acme_id,
        rel,
        FileInfo {
            modified_by: "P56IOI7".to_string(),
            version: "v3".to_string(),
            modified: 1_000,
            deleted: false,
        },
    );
    let info = ask(&path).unwrap().info.unwrap();
    assert_eq!(info.machine.as_deref(), Some("desktop"));
    assert!(!info.this_machine);
    assert_eq!(
        (info.device.as_str(), info.version.as_str(), info.modified),
        ("P56IOI7", "v3", 1_000)
    );

    w.fake.fail_on("file_info", "connection refused");
    assert_eq!(ask(&path).unwrap_err().code, ErrorCode::TransportDown);
}

#[test]
fn the_new_requests_on_the_wire() {
    let parse = |line: &str| {
        serde_json::from_str::<crate::api::RequestEnvelope>(line)
            .unwrap()
            .request
    };
    assert_eq!(
        parse(r#"{"v":1,"request":{"type":"mise_install","dir":"/x"}}"#),
        Request::MiseInstall {
            dir: PathBuf::from("/x"),
            background: false
        }
    );
    assert_eq!(
        parse(r#"{"v":1,"request":{"type":"file_info","path":"/x/y"}}"#),
        Request::FileInfo {
            path: PathBuf::from("/x/y")
        }
    );
    let reply = Response::MiseInstall(MiseInstall::Installed {
        tools: vec!["node 24.1.0".to_string()],
    });
    assert_eq!(
        serde_json::to_string(&reply).unwrap(),
        r#"{"type":"mise_install","data":{"state":"installed","tools":["node 24.1.0"]}}"#
    );
}

// ------------------------------------------------------- e2e regressions

/// BUG-6: an idle machine leaves its state file alone, even though the
/// transport's `last_seen` of a connected peer moves on every read and
/// the control folder's completion flips while files come and go.
#[test]
fn an_idle_machine_does_not_rewrite_its_state_file() {
    let w = world();
    w.daemon.tick();
    w.clock.advance(6);
    w.daemon.tick();
    let path = w.layout.machine_state_file("laptop");
    let first = std::fs::read(&path).unwrap();
    let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
    let control = folder_id(&w.layout.control_dir);
    let connected_at = w.daemon.state().last_seen[DESKTOP];

    for i in 0..30 {
        w.clock.advance(11);
        w.fake.set_last_seen(DESKTOP, Some(w.clock.now()));
        w.fake.set_peer_need(&control, DESKTOP, i % 2);
        w.fake.set_local_need(&control, (i + 1) % 2);
        assert!(w.daemon.refresh());
        assert!(!w.daemon.write_state(false), "write {i}");
        w.daemon.tick();
    }
    assert_eq!(std::fs::read(&path).unwrap(), first);
    assert_eq!(
        std::fs::metadata(&path).unwrap().modified().unwrap(),
        modified
    );
    let state = w.layout.load_machine_state("laptop").unwrap().unwrap();
    assert!(!state.folders.contains_key(&control));
    let peer = &state.folders[&w.acme_id].peers["desktop"];
    assert_eq!(peer.last_seen, Some(connected_at), "when it connected");

    // A real change is still written.
    w.fake.set_peer_need(&w.acme_id, DESKTOP, 3);
    w.clock.advance(11);
    w.daemon.tick();
    let state = w.layout.load_machine_state("laptop").unwrap().unwrap();
    assert_eq!(state.folders[&w.acme_id].peers["desktop"].need_items, 3);
}

/// Found on real machines: Syncthing.app keeps its binary inside the app,
/// so the version comes from the transport itself.
#[test]
fn the_transport_version_when_its_binary_is_not_on_path() {
    let w = world();
    w.runner
        .no_syncthing
        .store(true, std::sync::atomic::Ordering::Relaxed);
    w.daemon.tick();
    let state = w.layout.load_machine_state("laptop").unwrap().unwrap();
    assert_eq!(state.versions["syncthing"], "2.1.6");
}

/// Found on real machines: a state file written while the control folder
/// restarted (its ignores had just been set) was missed by Syncthing's
/// watcher and stayed unsent. Every write asks for a scan of that file.
#[test]
fn a_written_state_file_is_rescanned() {
    let w = world();
    let rescan = format!("{} machines/laptop.json", folder_id(&w.layout.control_dir));
    let count = || {
        w.scripted
            .subs
            .lock()
            .unwrap()
            .iter()
            .filter(|s| **s == rescan)
            .count()
    };
    assert!(w.daemon.write_state(true));
    assert_eq!(count(), 1);
    assert!(!w.daemon.write_state(false), "nothing changed");
    assert_eq!(count(), 1, "no write, no scan");
}

/// Syncthing v2 opens several connections per device: connect and
/// disconnect are logged once per change of the device's overall state.
#[test]
fn peer_transitions_are_logged_once() {
    let w = world();
    w.daemon.tick();
    let peer_lines = |w: &World| {
        w.log()
            .into_iter()
            .filter(|l| l.starts_with("peer: "))
            .collect::<Vec<_>>()
    };
    for _ in 0..3 {
        w.daemon.handle_event(&EventKind::DeviceConnected {
            device: DESKTOP.to_string(),
        });
    }
    // One connection of several closes; the device stays connected.
    w.daemon.handle_event(&EventKind::DeviceDisconnected {
        device: DESKTOP.to_string(),
    });
    w.clock.advance(2);
    w.daemon.tick();
    assert!(peer_lines(&w).is_empty());

    w.fake.set_connected(DESKTOP, false);
    w.daemon.handle_event(&EventKind::DeviceDisconnected {
        device: DESKTOP.to_string(),
    });
    w.clock.advance(2);
    w.daemon.tick();
    w.fake.set_connected(DESKTOP, true);
    for _ in 0..3 {
        w.daemon.handle_event(&EventKind::DeviceConnected {
            device: DESKTOP.to_string(),
        });
        w.clock.advance(2);
        w.daemon.tick();
    }
    // Newest first.
    assert_eq!(
        peer_lines(&w),
        ["peer: desktop connected", "peer: desktop disconnected"]
    );
}

/// BUG-2: the handoff record reaches the peers before the handoff is
/// called clean, and a record that cannot be delivered is reported.
#[test]
fn a_clean_handoff_includes_delivering_its_record() {
    let w = world();
    w.daemon.tick();
    let control = folder_id(&w.layout.control_dir);
    // Completion is read for the snapshot, by the data wait and by the
    // refresh after it; then the desktop needs the new state file for two
    // polls.
    w.fake
        .queue_peer_need(&control, DESKTOP, &[0, 0, 0, 1, 1, 0]);
    w.fake.clear_calls();
    let summary = w.daemon.handoff("manual", Duration::from_secs(20)).unwrap();
    assert!(summary.clean && summary.record_delivered);
    assert_eq!(summary.waited_secs, 2);
    // The record was on disk before the control folder was rescanned for
    // the second wait.
    let calls = w.fake.calls();
    let rescans: Vec<usize> = calls
        .iter()
        .enumerate()
        .filter(|(_, c)| **c == format!("rescan {control}"))
        .map(|(i, _)| i)
        .collect();
    assert_eq!(rescans.len(), 2, "{calls:?}");
    let state = w.layout.load_machine_state("laptop").unwrap().unwrap();
    assert_eq!(state.handoff.unwrap().peers, ["desktop"]);

    // The files reach the desktop, its copy of the record does not.
    w.fake.queue_peer_need(&control, DESKTOP, &[0, 0, 1]);
    let slept = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&slept);
    let started = w.clock.now();
    w.daemon
        .on_power(PowerEvent::WillSleep(SleepAck::new(move || {
            flag.store(true, Ordering::SeqCst)
        })));
    assert!(slept.load(Ordering::SeqCst));
    assert!(w.clock.now() - started <= 20, "within the sleep budget");
    assert!(
        w.logged("sleep: 0 files → desktop ✓, handoff record not delivered ✗ after 20s"),
        "{:?}",
        w.log()
    );
    w.fake.queue_peer_need(&control, DESKTOP, &[0, 0, 1]);
    let Ok(Response::Handoff(summary)) = w.daemon.handle(Request::Handoff { timeout_secs: 3 })
    else {
        panic!("not a handoff");
    };
    assert!(!summary.clean && !summary.record_delivered && !summary.nobody);
    assert_eq!(summary.peers, ["desktop"]);
}

/// BUG-3: a stale Syncthing temp file named by an event is removed once
/// it is ten minutes old and its folder is at rest; nothing else is.
#[test]
fn stale_syncthing_temp_files_are_removed() {
    let w = world();
    w.daemon.tick();
    let object = ".git/objects/ab/cdef0123";
    let temp = w.write(".git/objects/ab/.syncthing.cdef0123.tmp", "partial");
    let unrelated = w.write(".git/objects/cd/.syncthing.9999.tmp", "partial");
    let age = |path: &Path, secs: u64| {
        let at = std::time::SystemTime::now() - Duration::from_secs(secs);
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(at)
            .unwrap();
    };
    // Both machines fetched the object: the pull failed here.
    w.daemon.handle_event(&EventKind::ItemFinished {
        folder: w.acme_id.clone(),
        path: object.to_string(),
        error: Some("file modified but not rescanned".to_string()),
    });
    assert_eq!(w.daemon.state().temp_candidates.len(), 1);

    w.clock.advance(61);
    w.daemon.tick();
    assert!(temp.exists(), "younger than ten minutes");

    age(&temp, 700);
    age(&unrelated, 700);
    w.fake.set_local_need(&w.acme_id, 2);
    w.clock.advance(61);
    w.daemon.tick();
    assert!(temp.exists(), "the folder is still pulling");

    w.fake.set_local_need(&w.acme_id, 0);
    w.clock.advance(61);
    w.daemon.tick();
    assert!(!temp.exists());
    assert!(unrelated.exists(), "never named by an event");
    assert!(w.daemon.state().temp_candidates.is_empty());
    assert!(w.logged("cleanup: removed 1 stale Syncthing temp file in acme"));

    // An event for a path without a temp file notes nothing.
    w.changed_here("NOTES.md");
    assert!(w.daemon.state().temp_candidates.is_empty());
}

/// Right after start, with the transport still coming up, Status says the
/// state is unknown instead of looking unshared.
#[test]
fn status_is_unknown_until_the_transport_answers() {
    let w = world();
    let early = w.daemon.status(None);
    assert!(!early.known);

    for method in ["device_id", "devices", "folders", "connections", "status"] {
        w.fake.fail_on(method, "connection refused");
    }
    w.daemon.tick();
    let down = w.daemon.status(Some(&w.acme));
    assert!(!down.known);
    assert_eq!(down.roots.len(), 1);
    let root = &down.roots[0];
    assert!(!root.known && root.peers.is_empty());
    assert_eq!(root.machines, ["desktop"]);

    w.fake.fail_clear();
    w.clock.advance(5);
    w.daemon.tick();
    w.clock.advance(5);
    w.daemon.tick();
    let up = w.daemon.status(Some(&w.acme));
    assert!(up.known && up.roots[0].known);
    assert_eq!(up.roots[0].peers.len(), 1);
}

/// BUG-5: a folder still pulling reads as receiving, even when its count
/// of needed files already reached zero.
#[test]
fn a_folder_still_pulling_is_receiving() {
    let w = world();
    w.daemon.tick();
    w.fake.set_status(
        &w.acme_id,
        FolderStatus {
            need_items: 0,
            need_bytes: 0,
            state: "syncing".to_string(),
            errors: 0,
            error: None,
        },
    );
    w.clock.advance(11);
    w.daemon.tick();
    let fresh = w.daemon.freshness_summary(Some(&w.acme));
    assert_eq!((fresh.level, fresh.short.as_str()), (Level::Syncing, "⇣ 1"));
    let status = w.daemon.status(Some(&w.acme));
    assert_eq!(
        status.roots[0].peers[0].state,
        PeerSync::Receiving { files: 1 }
    );

    w.fake.set_local_need(&w.acme_id, 0);
    w.clock.advance(11);
    w.daemon.tick();
    assert_eq!(w.daemon.freshness_summary(Some(&w.acme)).level, Level::Ok);
}

/// Found on a real machine: a scan of a large folder takes 20 s, and while
/// it ran `roam status` said "⇣ 1 file from mini" with nothing pending.
/// A folder that is only scanning is "checking", neither receiving nor in
/// sync.
#[test]
fn a_folder_still_scanning_is_checking() {
    let w = world();
    w.daemon.tick();
    w.fake.set_status(
        &w.acme_id,
        FolderStatus {
            need_items: 0,
            need_bytes: 0,
            state: "scanning".to_string(),
            errors: 0,
            error: None,
        },
    );
    w.clock.advance(11);
    w.daemon.tick();
    let fresh = w.daemon.freshness_summary(Some(&w.acme));
    assert_eq!((fresh.level, fresh.short.as_str()), (Level::Syncing, "⇅ ⟳"));
    assert_eq!(fresh.receiving, 0);
    let status = w.daemon.status(Some(&w.acme));
    let peer = &status.roots[0].peers[0];
    assert_eq!(peer.state, PeerSync::Checking);
    assert_eq!(peer.line, "⟳ checking for changes with desktop");

    w.fake.set_local_need(&w.acme_id, 0);
    w.clock.advance(11);
    w.daemon.tick();
    assert_eq!(w.daemon.freshness_summary(Some(&w.acme)).level, Level::Ok);
}

// ------------------------------------------------- copies without events

/// BUG-7: conflict copies are kept out of sync, so Syncthing names them
/// in no event. The pull of the original finds them.
#[test]
fn a_copy_without_an_event_is_found_by_its_originals_pull() {
    let w = world();
    w.daemon.tick();
    let before = w.pending_conflicts();
    w.write("notes/NOTES.md", "the desktop's newer text\n");
    let copy = w.write(
        "notes/NOTES.sync-conflict-20261203-101500-P56IOI7.md",
        "what was written here\n",
    );
    // A copy of another file in the same folder: not this pull's business.
    let other = w.write("notes/TODO.sync-conflict-20261203-101500-P56IOI7.md", "x\n");
    w.arrived("notes/NOTES.md");
    assert!(!copy.exists());
    assert!(other.exists());
    assert_eq!(w.pending_conflicts(), before + 1);
    assert!(w.logged("conflict: acme/notes/NOTES.md"), "{:?}", w.log());

    // The winner is a deletion: the original is gone, the copy is found
    // by name all the same and saved.
    let lost = w.write(
        "notes/old.sync-conflict-20261203-101500-P56IOI7.md",
        "edit\n",
    );
    w.arrived("notes/old.md");
    assert!(!lost.exists());
    assert_eq!(w.pending_conflicts(), before + 2);
}

#[test]
fn recently_pulled_directories_are_swept_again() {
    let w = world();
    w.daemon.tick();
    w.write("notes/NOTES.md", "x\n");
    w.arrived("notes/NOTES.md");
    w.clock.advance(1);
    w.daemon.tick(); // the first sweep: nothing yet

    // A copy that shows up after the pull, with no event of its own.
    let late = w.write("notes/TODO.sync-conflict-20261203-101500-P56IOI7.md", "x\n");
    w.clock.advance(60);
    w.daemon.tick();
    assert!(late.exists(), "the sweep runs every five minutes");
    w.clock.advance(300);
    w.daemon.tick();
    assert!(!late.exists());

    // An hour after the last pull the directory is no longer looked at.
    w.clock.advance(3700);
    w.daemon.tick();
    let unseen = w.write("notes/b.sync-conflict-20261203-101500-P56IOI7.md", "x\n");
    w.clock.advance(301);
    w.daemon.tick();
    assert!(unseen.exists());
    assert!(w.daemon.state().pulled_dirs.is_empty());
    // The wake scan is the safety net.
    w.daemon.on_power(PowerEvent::DidWake);
    assert!(!unseen.exists());
}

#[test]
fn a_folder_conflict_is_reported_once_and_left_in_place() {
    let w = world();
    w.daemon.tick();
    w.write("data/a.txt", "newer\n");
    let copy = w.write(
        "data.sync-conflict-20261203-101500-P56IOI7/a.txt",
        "older\n",
    );
    w.arrived("data");
    w.arrived("data");
    assert!(copy.exists());
    let line = "conflict: folder conflict: acme/data kept, the other version is in \
                acme/data.sync-conflict-20261203-101500-P56IOI7; merge by hand";
    assert_eq!(
        w.log().iter().filter(|l| *l == line).count(),
        1,
        "{:?}",
        w.log()
    );
    assert_eq!(w.platform.notes().len(), 1);

    // A copy inside a pulled directory is found too.
    let inner = w.write(
        "data/a.sync-conflict-20261203-101500-P56IOI7.txt",
        "older\n",
    );
    w.arrived("data");
    assert!(!inner.exists());
}

/// BUG-5: a pull event newer than the cached snapshot, or a folder that
/// is not idle, is never "in sync"; Status reads the transport first.
#[test]
fn a_pull_after_the_snapshot_is_not_in_sync() {
    let w = world();
    w.daemon.tick();
    assert_eq!(w.daemon.freshness_summary(Some(&w.acme)).level, Level::Ok);

    w.arrived(".git/refs/heads/main");
    let fresh = w.daemon.freshness_summary(Some(&w.acme));
    assert_eq!((fresh.level, fresh.short.as_str()), (Level::Syncing, "⇣ 1"));
    // Status reads the transport again first: it is idle and has it all.
    let status = w.daemon.status(Some(&w.acme));
    assert_eq!(
        status.roots[0].peers[0].state,
        PeerSync::InSync { last_handoff: None }
    );
    assert_eq!(w.daemon.freshness_summary(Some(&w.acme)).level, Level::Ok);

    // Scanning, or any state but idle, is not in sync either.
    w.fake.set_status(
        &w.acme_id,
        FolderStatus {
            need_items: 0,
            need_bytes: 0,
            state: "scanning".to_string(),
            errors: 0,
            error: None,
        },
    );
    w.clock.advance(2);
    let status = w.daemon.status(Some(&w.acme));
    assert_ne!(
        status.roots[0].peers[0].state,
        PeerSync::InSync { last_handoff: None }
    );
}

// ---------------------------------------------------- git refs (BUG-8)

const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

/// Rescans of the acme repository's `.git` alone; no whole-folder rescan.
fn rescans(w: &World) -> usize {
    let whole = format!("rescan {}", w.acme_id);
    assert!(!w.fake.calls().contains(&whole), "whole folder rescanned");
    let call = format!("{} .git", w.acme_id);
    w.scripted
        .subs
        .lock()
        .unwrap()
        .iter()
        .filter(|c| **c == call)
        .count()
}

/// Sender: a failed pull into `.git`, or a ref changed here, asks for a
/// prompt rescan of the folder, at most every 30 s per repository.
#[test]
fn a_failed_pull_into_git_asks_for_a_rescan() {
    let w = world();
    w.daemon.tick();
    w.fake.clear_calls();
    let failed = |path: &str| {
        w.daemon.handle_event(&EventKind::ItemFinished {
            folder: w.acme_id.clone(),
            path: path.to_string(),
            error: Some("file modified but not rescanned".to_string()),
        })
    };
    // Seven paths fail at once: one rescan, a second later.
    for path in [
        ".git/refs/heads/main",
        ".git/index",
        ".git/logs/HEAD",
        "NOTES.md",
    ] {
        failed(path);
    }
    w.daemon.tick();
    assert_eq!(rescans(&w), 0);
    w.clock.advance(1);
    w.daemon.tick();
    assert_eq!(rescans(&w), 1);
    assert!(
        w.logged("git: rescan for new commits in acme"),
        "{:?}",
        w.log()
    );

    // Rate-limited: the next one waits for the 30 s to pass.
    failed(".git/refs/heads/main");
    w.clock.advance(5);
    w.daemon.tick();
    assert_eq!(rescans(&w), 1);
    w.clock.advance(25);
    w.daemon.tick();
    assert_eq!(rescans(&w), 2);

    // A ref committed here asks too; other local changes do not.
    w.clock.advance(31);
    w.changed_here("NOTES.md");
    w.changed_here(".git/objects/ab/cdef");
    w.clock.advance(1);
    w.daemon.tick();
    assert_eq!(rescans(&w), 2);
    w.changed_here(".git/refs/heads/main");
    w.clock.advance(1);
    w.daemon.tick();
    assert_eq!(rescans(&w), 3);
}

/// Receiver: a branch ref that arrives keeps the folder receiving until
/// git finds every object of its commit.
#[test]
fn a_ref_is_not_in_sync_before_its_commit_arrived() {
    let w = world();
    w.daemon.tick();
    w.runner.set_git(Some(false));
    w.write(".git/refs/heads/main", &format!("{SHA_A}\n"));
    w.arrived(".git/refs/heads/main");

    // At once, before any check: never "in sync".
    let fresh = w.daemon.freshness_summary(Some(&w.acme));
    assert_eq!(fresh.level, Level::Syncing);
    assert!(fresh.receiving >= 1);
    w.clock.advance(2);
    w.daemon.tick();
    let git_dir = w.acme.join(".git");
    assert_eq!(
        w.runner.git_calls(),
        [format!(
            "git --git-dir {} rev-list --objects --quiet {SHA_A} --not \
             --exclude=refs/heads/main --glob=refs/*",
            git_dir.display()
        )]
    );
    let status = w.daemon.status(Some(&w.acme));
    let root = &status.roots[0];
    assert!(matches!(root.peers[0].state, PeerSync::Receiving { .. }));
    assert_eq!(root.git_waiting.len(), 1);
    assert_eq!(root.git_waiting[0].refs, ["main"]);
    assert!(!root.git_waiting[0].given_up);
    assert_eq!(
        w.daemon.freshness_summary(Some(&w.acme)).level,
        Level::Syncing
    );

    // Checked again on the short timer, and on each arrival in that .git.
    w.clock.advance(3);
    w.daemon.tick();
    assert_eq!(w.runner.git_calls().len(), 2);
    w.runner.set_git(Some(true));
    w.arrived(".git/objects/ab/cdef");
    w.daemon.tick();
    assert_eq!(w.runner.git_calls().len(), 3);
    w.clock.advance(2);
    w.daemon.tick();
    assert_eq!(w.daemon.freshness_summary(Some(&w.acme)).level, Level::Ok);
    assert!(
        w.daemon.status(Some(&w.acme)).roots[0]
            .git_waiting
            .is_empty()
    );

    // The same value again is already verified; the repo was not touched.
    w.arrived(".git/refs/heads/main");
    assert!(w.daemon.state().git_waiting.is_empty());
    assert_eq!(
        std::fs::read_to_string(git_dir.join("refs/heads/main")).unwrap(),
        format!("{SHA_A}\n")
    );
}

/// Found on a real machine: one remote ref of a whole repository that
/// arrived at once pointed at a commit that was never there, and the
/// warning named all 230 refs. It names the refs whose commit is absent.
#[test]
fn a_warning_names_only_the_refs_whose_commit_is_absent() {
    let w = world();
    w.daemon.tick();
    w.runner.set_git(Some(false));
    *w.runner.absent.lock().unwrap() = vec![SHA_B.to_string()];
    w.write(".git/HEAD", "ref: refs/heads/main\n");
    w.write(
        ".git/packed-refs",
        &format!("{SHA_A} refs/heads/main\n{SHA_B} refs/remotes/origin/broken\n"),
    );
    w.arrived(".git/packed-refs");
    w.daemon.tick();
    w.clock.advance(181);
    w.daemon.tick();
    w.clock.advance(2);
    w.daemon.tick();
    assert!(
        w.logged("git: acme: remotes/origin/broken (bbbbbbb) still missing objects after 3 min"),
        "{:?}",
        w.log()
    );
    let root = &w.daemon.status(Some(&w.acme)).roots[0];
    assert_eq!(root.git_waiting[0].refs, ["remotes/origin/broken"]);
    assert!(root.git_waiting[0].given_up);
}

/// After three minutes the wait becomes a warning: no longer receiving
/// (an agent start does not block), not in sync either.
#[test]
fn a_commit_that_never_arrives_becomes_a_warning() {
    let w = world();
    w.daemon.tick();
    w.runner.set_git(Some(false));
    w.write(".git/HEAD", "ref: refs/heads/main\n");
    w.write(".git/packed-refs", &format!("{SHA_A} refs/heads/main\n"));
    w.arrived(".git/HEAD");
    w.daemon.tick();
    w.clock.advance(181);
    w.daemon.tick();
    w.clock.advance(2);
    w.daemon.tick();
    assert!(
        w.logged("git: acme: main (aaaaaaa) still missing objects after 3 min"),
        "{:?}",
        w.log()
    );
    assert_eq!(w.platform.notes().len(), 1);
    let fresh = w.daemon.freshness_summary(Some(&w.acme));
    assert_eq!(
        (fresh.level, fresh.short.as_str()),
        (Level::Warn, "⚠ git incomplete")
    );
    assert_eq!(fresh.receiving, 0);
    assert!(fresh.line.contains("⚠ acme missing objects of new commits"));
    assert!(w.daemon.status(Some(&w.acme)).roots[0].git_waiting[0].given_up);

    // Still looked at, every minute: the objects turn up.
    w.runner.set_git(Some(true));
    w.clock.advance(60);
    w.daemon.tick();
    assert!(w.logged("git: acme: the missing commits arrived"));
    assert_eq!(w.daemon.freshness_summary(Some(&w.acme)).level, Level::Ok);

    // Without git nothing can be verified: said once, never blocking.
    w.runner.set_git(None);
    w.write(".git/refs/heads/main", &format!("{SHA_B}\n"));
    w.arrived(".git/refs/heads/main");
    w.daemon.tick();
    assert!(w.daemon.state().git_waiting.is_empty());
    assert!(w.logged("git: git cannot be run: new commits are not verified"));
}

/// A `packed-refs` full of branches the daemon never saw is checked for
/// the commit objects only; once known, a changed branch is walked.
#[test]
fn packed_refs_without_history_are_checked_lightly() {
    let w = world();
    w.daemon.tick();
    w.runner.set_git(Some(true));
    let packed: String = (0..12)
        .map(|i| format!("{SHA_A} refs/heads/b{i}\n"))
        .collect();
    w.write(".git/packed-refs", &packed);
    w.arrived(".git/packed-refs");
    w.daemon.tick();
    let calls = w.runner.git_calls();
    assert_eq!(calls.len(), 1);
    assert!(
        calls[0].ends_with(&format!("rev-list --no-walk --quiet {SHA_A}")),
        "{calls:?}"
    );

    let packed = packed.replacen(
        &format!("{SHA_A} refs/heads/b3"),
        &format!("{SHA_B} refs/heads/b3"),
        1,
    );
    w.write(".git/packed-refs", &packed);
    w.arrived(".git/packed-refs");
    w.daemon.tick();
    let calls = w.runner.git_calls();
    assert_eq!(calls.len(), 2);
    assert!(
        calls[1].ends_with(&format!(
            "rev-list --objects --quiet {SHA_B} --not --exclude=refs/heads/b3 --glob=refs/*"
        )),
        "{calls:?}"
    );
}

/// Found on real machines: right after an edit (Wi-Fi already off),
/// `roam status` said "in sync": Syncthing's watcher had not scanned yet.
/// A fresh status rescans the folder and waits for the scan first.
#[test]
fn a_fresh_status_rescans_first() {
    let w = world();
    w.daemon.tick();
    let in_sync = |report: &crate::api::StatusReport| {
        report.roots[0]
            .peers
            .iter()
            .all(|p| matches!(p.state, PeerSync::InSync { .. }))
    };
    assert!(in_sync(&w.daemon.status(Some(&w.acme))));
    // The edit: the transport only counts it once it has scanned.
    w.fake.set_peer_need(&w.acme_id, DESKTOP, 2);
    w.clock.advance(1);
    let fresh = w.daemon.status_fresh(Some(&w.acme));
    assert!(w.fake.calls().contains(&format!("rescan {}", w.acme_id)));
    assert!(!in_sync(&fresh), "{:?}", fresh.roots[0].peers);
    // After a local change the transport is busy for a moment, with one
    // item "needed": the answer waits until it is idle.
    w.fake.set_peer_need(&w.acme_id, DESKTOP, 0);
    w.fake.queue_status(
        &w.acme_id,
        &[
            ("scanning", 1),
            ("sync-waiting", 1),
            ("sync-waiting", 1),
            ("idle", 0),
        ],
    );
    let fresh = w.daemon.status_fresh(Some(&w.acme));
    assert!(in_sync(&fresh), "{:?}", fresh.roots[0]);
    // Outside any folder: no rescan.
    let before = w.fake.calls().len();
    w.daemon.status_fresh(None);
    assert_eq!(w.fake.calls().len(), before);
}

/// Found on a real machine: a folder whose full scan takes 20 s read
/// "checking" in every `roam status`, because the fresh status's own rescan
/// was still running when it answered. Idle before it, the folder keeps
/// that answer; a scan that was already running still reads "checking".
#[test]
fn a_fresh_status_is_not_checking_its_own_scan() {
    let w = world();
    w.daemon.tick();
    let mut queue = vec![("idle", 0)];
    queue.extend(std::iter::repeat_n(("scanning", 0), 100));
    w.fake.queue_status(&w.acme_id, &queue);
    let fresh = w.daemon.status_fresh(Some(&w.acme));
    let peer = &fresh.roots[0].peers[0];
    assert!(matches!(peer.state, PeerSync::InSync { .. }), "{peer:?}");

    // The next one, while that scan still runs: no second rescan, and the
    // scan is still not news.
    let rescans = |w: &World| {
        w.fake
            .calls()
            .iter()
            .filter(|c| c.starts_with("rescan"))
            .count()
    };
    let before = rescans(&w);
    w.clock.advance(20);
    let fresh = w.daemon.status_fresh(Some(&w.acme));
    assert!(matches!(
        fresh.roots[0].peers[0].state,
        PeerSync::InSync { .. }
    ));
    assert_eq!(rescans(&w), before);
    // A later refresh while it runs (found on a real machine: reading the
    // transport mid-scan takes over a second, so the next read refreshed).
    w.clock.advance(5);
    let later = w.daemon.status(Some(&w.acme));
    assert!(matches!(
        later.roots[0].peers[0].state,
        PeerSync::InSync { .. }
    ));

    // A scan roam did not start reads "checking".
    w.clock.advance(200);
    w.fake.queue_status(&w.acme_id, &[("scanning", 0)]);
    let fresh = w.daemon.status_fresh(Some(&w.acme));
    assert_eq!(fresh.roots[0].peers[0].state, PeerSync::Checking);
}

/// Found on a real machine: a folder whose scan outlasts the handoff's
/// timeout made `roam handoff` say "no other machine is online" while the
/// peer was connected. It names the folder still scanning instead.
#[test]
fn a_handoff_names_a_folder_still_scanning() {
    let w = world();
    w.daemon.tick();
    w.fake.set_status(
        &w.acme_id,
        FolderStatus {
            need_items: 0,
            need_bytes: 0,
            state: "scanning".to_string(),
            errors: 0,
            error: None,
        },
    );
    let summary = w.daemon.handoff("manual", Duration::from_secs(20)).unwrap();
    assert!(!summary.nobody && !summary.clean, "{summary:?}");
    assert_eq!(summary.scanning, ["acme"]);
}

/// Found on real machines: an edit made just before `roam handoff` (still
/// in the file watcher's delay) went out, but the log said "0 files".
#[test]
fn a_handoff_counts_what_its_rescan_found() {
    let w = world();
    w.daemon.tick();
    // Nothing pending in the snapshot before; the rescan finds 2 files.
    w.fake.queue_peer_need(&w.acme_id, DESKTOP, &[0, 2, 0]);
    let summary = w.daemon.handoff("manual", Duration::from_secs(20)).unwrap();
    assert!(summary.clean, "{summary:?}");
    let sent: Vec<(&str, u64)> = summary
        .sent
        .iter()
        .map(|s| (s.machine.as_str(), s.files))
        .collect();
    assert_eq!(sent, [("desktop", 2)]);
    assert!(w.logged("2 files → desktop ✓"), "{:?}", w.log());
}

/// The state file written with a handoff record shows what the handoff
/// verified, never an older cached snapshot that still had files to send.
#[test]
fn the_handoff_record_is_written_with_fresh_peer_values() {
    let w = world();
    let written_need = |w: &World| {
        let state = w.layout.load_machine_state("laptop").unwrap().unwrap();
        let need = state.folders[&w.acme_id].peers["desktop"].need_items;
        (state.handoff.map(|h| h.peers), need)
    };
    for sleep in [false, true] {
        // The cache says the desktop still needs 3 files...
        w.fake.set_peer_need(&w.acme_id, DESKTOP, 3);
        w.clock.advance(11);
        w.daemon.tick();
        assert_eq!(w.daemon.state().snapshot.as_ref().unwrap().folders.len(), 2);
        // ...they arrive, and the handoff starts before any refresh.
        w.fake.queue_peer_need(&w.acme_id, DESKTOP, &[3, 0]);
        if sleep {
            w.daemon
                .on_power(PowerEvent::WillSleep(SleepAck::new(|| {})));
        } else {
            let summary = w.daemon.handoff("manual", Duration::from_secs(20)).unwrap();
            assert!(summary.clean, "{summary:?}");
            assert_eq!(summary.sent.len(), 1);
        }
        assert_eq!(
            written_need(&w),
            (Some(vec!["desktop".to_string()]), 0),
            "sleep: {sleep}"
        );
    }
}

/// Found on real machines: after `roam adopt`, the user removed the old
/// Syncthing folder that kept the context out; roam went on skipping it.
#[test]
fn a_context_kept_out_by_a_foreign_folder_is_planned_again_when_it_goes() {
    let w = world();
    let foreign = FolderSpec {
        id: "5zuyb-rh2nq".to_string(),
        label: "acme".to_string(),
        path: w.acme.clone(),
        devices: vec![DESKTOP.to_string()],
        options: Default::default(),
    };
    w.fake.put_folder(&foreign).unwrap();
    w.daemon.poll_events(Duration::ZERO).unwrap(); // primes the cursor
    w.daemon.tick();
    let skipped = |w: &World| {
        w.daemon
            .state()
            .folders
            .iter()
            .find(|f| f.spec.id == w.acme_id)
            .and_then(|f| f.skipped.clone())
    };
    assert!(skipped(&w).is_some_and(|why| why.contains("5zuyb-rh2nq")));
    assert!(w.fake.folder(&w.acme_id).is_none());

    w.fake.remove_folder("5zuyb-rh2nq").unwrap();
    w.fake
        .push_event(EventKind::Other("ConfigSaved".to_string()));
    w.daemon.poll_events(Duration::ZERO).unwrap();
    w.daemon.tick();
    assert_eq!(skipped(&w), None);
    assert!(w.fake.folder(&w.acme_id).is_some(), "roam shares it now");
}
