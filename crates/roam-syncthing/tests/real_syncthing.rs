//! Runs the transport against a real Syncthing. Ignored by default:
//!
//! ```sh
//! cargo test -p roam-syncthing --test real_syncthing -- --ignored --nocapture
//! ```
//!
//! Needs a `syncthing` binary on `PATH` (v2.x, or v1.30). It gets its own
//! temp `--home` and a random localhost port, with discovery, relays, NAT
//! traversal, upgrades and usage reporting turned off before it starts, so
//! it talks to nothing but this test. The user's Syncthing is not touched.
//!
//! The test checks what the crate was written from memory of the docs, and
//! answers two reconciler questions. It collects every finding and fails at
//! the end, so one run reports them all.

use roam_core::transport::{DeviceSpec, FolderOptions, FolderSpec, Transport};
use roam_syncthing::{Error, Syncthing};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// A well-formed device ID that is nobody's (the example from Syncthing's
/// device ID documentation).
const PEER: &str = "MFZWI3D-BONSGYC-YLTMRWG-C43ENR5-QXGZDMM-FZWI3DP-BONSGYY-LTMRWAD";

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[derive(Default)]
struct Report {
    failures: Vec<String>,
}

impl Report {
    fn check(&mut self, what: &str, ok: bool) {
        eprintln!("{} {what}", if ok { "ok  " } else { "FAIL" });
        if !ok {
            self.failures.push(what.to_string());
        }
    }

    /// An answer to an open question: printed, never a failure.
    fn note(&self, what: &str) {
        eprintln!("note {what}");
    }

    fn value<T, E: std::fmt::Display>(&mut self, what: &str, result: Result<T, E>) -> Option<T> {
        match result {
            Ok(value) => {
                self.check(what, true);
                Some(value)
            }
            Err(e) => {
                self.check(&format!("{what}: {e}"), false);
                None
            }
        }
    }
}

fn syncthing(home: &Path, args: &[&str]) -> Command {
    let mut command = Command::new("syncthing");
    command
        .args(args)
        .arg("--home")
        .arg(home)
        .env("STNOUPGRADE", "1")
        .env("STNODEFAULTFOLDER", "1")
        .env_remove("STGUIADDRESS")
        .env_remove("STGUIAPIKEY")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

/// The byte range of the `<tag …>…</tag>` block at the top level of config.xml.
fn section(xml: &str, tag: &str) -> Option<(usize, usize)> {
    let start = xml
        .find(&format!("<{tag}>"))
        .or_else(|| xml.find(&format!("<{tag} ")))?;
    let end = start + xml[start..].find(&format!("</{tag}>"))?;
    Some((start, end))
}

/// Set `<name>…</name>` in the `<gui>` or `<options>` part of config.xml.
/// `<address>` also appears in `<device>` and in `<defaults>` (after `<gui>`),
/// so the search stays inside those two blocks.
fn set_element(xml: &mut String, name: &str, value: &str) {
    let (open, close) = (format!("<{name}>"), format!("</{name}>"));
    let found = ["gui", "options"].iter().find_map(|tag| {
        let (start, end) = section(xml, tag)?;
        let at = start + xml[start..end].find(&open)?;
        let from = at + open.len();
        xml[from..end].find(&close).map(|len| (from, from + len))
    });
    match found {
        Some((from, to)) => xml.replace_range(from..to, value),
        None => {
            // Not written out: add it to <options>.
            if let Some(at) = xml.rfind("</options>") {
                xml.insert_str(at, &format!("{open}{value}{close}\n"));
            }
        }
    }
}

fn wait_for(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < limit {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    false
}

#[test]
#[ignore = "needs a syncthing binary on PATH; starts it with a temp home"]
fn against_a_real_syncthing() {
    let temp = tempfile::tempdir().unwrap();
    // macOS temp dirs sit behind a symlink; Syncthing reports real paths.
    let root = temp.path().canonicalize().unwrap();
    let home = root.join("home");
    std::fs::create_dir_all(&home).unwrap();

    // ----- a private, offline instance ------------------------------------
    let generated = syncthing(&home, &["generate"]).status();
    assert!(
        generated.as_ref().is_ok_and(|s| s.success()),
        "`syncthing generate --home …` failed ({generated:?}); is syncthing on PATH?"
    );
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let config = home.join("config.xml");
    let mut xml = std::fs::read_to_string(&config).unwrap();
    set_element(&mut xml, "address", &format!("127.0.0.1:{port}"));
    set_element(&mut xml, "listenAddress", "tcp://127.0.0.1:0");
    for off in [
        "globalAnnounceEnabled",
        "localAnnounceEnabled",
        "relaysEnabled",
        "natEnabled",
        "startBrowser",
        "crashReportingEnabled",
    ] {
        set_element(&mut xml, off, "false");
    }
    set_element(&mut xml, "urAccepted", "-1");
    set_element(&mut xml, "autoUpgradeIntervalH", "0");
    std::fs::write(&config, &xml).unwrap();

    let _daemon = Daemon(
        syncthing(&home, &["serve", "--no-browser"])
            .spawn()
            .unwrap(),
    );
    let mut report = Report::default();

    // ----- discovery, health, key -----------------------------------------
    let st = Syncthing::from_config_file(&config).expect("config.xml written by Syncthing parses");
    report.check(
        "the GUI address from config.xml is the one set",
        st.url() == format!("http://127.0.0.1:{port}"),
    );
    assert!(
        wait_for(Duration::from_secs(60), || st.health().is_ok()),
        "Syncthing did not answer /rest/noauth/health at {} within 60s",
        st.url()
    );
    report.value("ping with the key from config.xml", st.ping());
    let version = report.value("version", st.version()).unwrap_or_default();
    report.note(&format!("Syncthing version: {version}"));

    let wrong = Syncthing::new(st.url(), "not-the-key").unwrap();
    let rejected = wrong.ping();
    report.note(&format!("a wrong key gives: {rejected:?}"));
    report.check(
        "a wrong key is reported as Unauthorized",
        matches!(rejected, Err(Error::Unauthorized { .. })),
    );
    report.value("health needs no key", wrong.health());

    let me = report
        .value("device_id", st.device_id())
        .unwrap_or_default();
    report.check(
        "device ID looks like one",
        me.len() == 63 && me.matches('-').count() == 7,
    );

    // ----- devices ----------------------------------------------------------
    let peer = DeviceSpec {
        id: PEER.into(),
        name: "desktop".into(),
    };
    report.value(
        "put_device adds a device from the defaults",
        st.put_device(&peer),
    );
    report.value("put_device again is accepted", st.put_device(&peer));
    report.check(
        "devices() lists the peer and not this device",
        st.devices().ok() == Some(vec![peer.clone()]),
    );
    report.value(
        "put_device renames",
        st.put_device(&DeviceSpec {
            id: PEER.into(),
            name: "tower".into(),
        }),
    );
    report.check(
        "the rename is visible",
        st.devices()
            .ok()
            .is_some_and(|d| d.len() == 1 && d[0].name == "tower"),
    );

    // ----- folders ----------------------------------------------------------
    let dir = root.join("acme");
    let spec = FolderSpec {
        id: "roam-test".into(),
        label: dir.display().to_string(),
        path: dir.clone(),
        devices: vec![PEER.into()],
        options: FolderOptions::default(),
    };
    report.check("the folder directory does not exist yet", !dir.exists());
    // Also verifies that a device entry holding only `deviceID` is accepted.
    report.value(
        "put_folder creates a folder whose directory is missing",
        st.put_folder(&spec),
    );
    report.check(
        "folders() gives the spec back",
        st.folders().ok() == Some(vec![spec.clone()]),
    );
    let settled = wait_for(Duration::from_secs(30), || {
        st.status(&spec.id).is_ok_and(|s| s.state == "idle")
    });
    let status = st.status(&spec.id);
    report.note(&format!("status of the new folder: {status:?}"));
    report.check(
        "can_receive_into_new_dir: the new folder goes idle without an error",
        settled && st.can_receive_into_new_dir(),
    );
    report.check("Syncthing created the directory", dir.is_dir());
    report.note(&format!(
        ".stfolder marker created: {}",
        dir.join(".stfolder").exists()
    ));

    let before = st.latest_event_id().unwrap_or(0);
    report.value("put_folder with the same spec", st.put_folder(&spec));
    std::thread::sleep(Duration::from_millis(500));
    let saved_again = st
        .events(before, Duration::ZERO)
        .map(|events| {
            events
                .iter()
                .any(|e| format!("{:?}", e.kind).contains("ConfigSaved"))
        })
        .unwrap_or(true);
    report.check("an unchanged put_folder saves no config", !saved_again);

    let mut moved = spec.clone();
    moved.path = root.join("elsewhere");
    report.check(
        "put_folder refuses a new path for the same ID",
        st.put_folder(&moved).is_err(),
    );

    // ----- files ------------------------------------------------------------
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join("sub/notes.md"), "hello").unwrap();
    report.value("rescan", st.rescan(&spec.id));
    let indexed = wait_for(Duration::from_secs(30), || {
        st.file_info(&spec.id, "sub/notes.md")
            .is_ok_and(|info| info.is_some())
    });
    report.check("the file is in the index after a rescan", indexed);
    let info = st.file_info(&spec.id, "sub/notes.md");
    report.note(&format!("file_info: {info:?}"));
    if let Some(Some(info)) = report.value("file_info of an existing file", info) {
        report.check(
            "modifiedBy is this device's short ID",
            me.starts_with(&info.modified_by) && info.modified_by.len() == 7,
        );
        report.check("version is not empty", !info.version.is_empty());
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        report.check(
            "modified is a recent time",
            (now - info.modified).abs() < 3600,
        );
        report.check("not deleted", !info.deleted);
    }
    let missing = st.file_info(&spec.id, "no/such/file");
    report.note(&format!("file_info of an unknown file: {missing:?}"));
    report.check(
        "file_info of an unknown file is None",
        matches!(missing, Ok(None)),
    );
    report.note(&format!(
        "file_info in an unknown folder: {:?}",
        st.file_info("no-such-folder", "x")
    ));

    let completion = st.completion(&spec.id, PEER);
    report.note(&format!("completion for a peer never seen: {completion:?}"));
    report.value("completion", completion);

    // ----- ignores (reconciler questions) -----------------------------------
    let lines: Vec<String> = [
        "// roam: base",
        "",
        "(?d).DS_Store",
        "node_modules",
        "",
        "// user",
        "!/keep",
        "/scratch",
    ]
    .map(String::from)
    .to_vec();
    report.value("set_ignores", st.set_ignores(&spec.id, &lines));
    let read = st.ignores(&spec.id);
    report.note(&format!("ignores read back: {read:?}"));
    report.check(
        "ignores come back verbatim, comments and blank lines included",
        read.ok() == Some(lines.clone()),
    );
    report.check(
        ".stignore on disk holds the same lines",
        std::fs::read_to_string(dir.join(".stignore"))
            .is_ok_and(|text| text.lines().eq(lines.iter().map(String::as_str))),
    );

    let mut paused = spec.clone();
    paused.options.paused = true;
    report.value("put_folder pauses the folder", st.put_folder(&paused));
    let on_paused = st.set_ignores(&spec.id, &lines[..3]);
    report.note(&format!("set_ignores on a paused folder: {on_paused:?}"));
    report.note(&format!(
        "ignores on a paused folder: {:?}",
        st.ignores(&spec.id)
    ));
    report.note(&format!(
        "status of a paused folder: {:?}",
        st.status(&spec.id)
    ));
    report.value("put_folder resumes the folder", st.put_folder(&spec));

    // ----- connections, pause, pending, options -----------------------------
    let connections = st.connections();
    report.note(&format!("connections: {connections:?}"));
    report.check(
        "connections lists the peer only, offline and never seen",
        connections.is_ok_and(|c| {
            c.len() == 1 && c[0].device == PEER && !c[0].connected && c[0].last_seen.is_none()
        }),
    );
    report.value("pause_device", st.pause_device(PEER));
    report.check(
        "the peer shows as paused",
        st.connections().is_ok_and(|c| c.len() == 1 && c[0].paused),
    );
    report.value("resume_device", st.resume_device(PEER));
    report.check(
        "the peer shows as resumed",
        st.connections().is_ok_and(|c| c.len() == 1 && !c[0].paused),
    );
    report.check(
        "no pending devices",
        st.pending_devices().is_ok_and(|p| p.is_empty()),
    );
    report.check(
        "no pending folders",
        st.pending_folders().is_ok_and(|p| p.is_empty()),
    );
    report.value(
        "set_reconnect_interval",
        st.set_reconnect_interval(Duration::from_secs(10)),
    );
    report.value(
        "set_reconnect_interval again",
        st.set_reconnect_interval(Duration::from_secs(10)),
    );

    // ----- events -----------------------------------------------------------
    let all = report
        .value("events from 0", st.events(0, Duration::from_secs(1)))
        .unwrap_or_default();
    let kinds: Vec<String> = all.iter().map(|e| format!("{:?}", e.kind)).collect();
    report.note(&format!("{} events; kinds seen: {kinds:?}", all.len()));
    report.check(
        "event IDs increase",
        all.windows(2).all(|pair| pair[0].id < pair[1].id),
    );
    report.check(
        "a LocalChange for the new file arrived",
        kinds
            .iter()
            .any(|k| k.contains("LocalChange") && k.contains("notes.md")),
    );
    report.check(
        "FolderState changes arrived",
        kinds.iter().any(|k| k.contains("FolderState")),
    );
    let last = all.last().map_or(0, |e| e.id);
    let start = Instant::now();
    let latest = st.latest_event_id();
    report.note(&format!(
        "latest_event_id: {latest:?} (last ID seen {last}) in {:?}",
        start.elapsed()
    ));
    report.check(
        "limit=1 returns the newest event",
        latest.is_ok_and(|id| id >= last && id > 0),
    );
    report.check(
        "timeout=0 returns at once",
        start.elapsed() < Duration::from_secs(2),
    );
    let start = Instant::now();
    let far = st.events(last + 1_000_000, Duration::ZERO);
    report.note(&format!(
        "events for a `since` Syncthing has not reached: {far:?}"
    ));
    report.check(
        "a `since` beyond the newest ID returns an older event at once (restart signal)",
        far.is_ok_and(|events| events.len() == 1 && events[0].id <= last + 1_000_000)
            && start.elapsed() < Duration::from_secs(2),
    );

    // ----- remove -----------------------------------------------------------
    report.value("remove_folder", st.remove_folder(&spec.id));
    report.check(
        "the folder is gone from the config",
        st.folders().is_ok_and(|f| f.is_empty()),
    );
    report.check(
        "the files are still there",
        std::fs::read_to_string(dir.join("sub/notes.md")).is_ok_and(|t| t == "hello"),
    );
    report.value(
        "remove_folder of a folder already gone",
        st.remove_folder(&spec.id),
    );

    assert!(
        report.failures.is_empty(),
        "\n{} finding(s):\n- {}",
        report.failures.len(),
        report.failures.join("\n- ")
    );
}
