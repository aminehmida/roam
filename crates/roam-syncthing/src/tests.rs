use crate::discovery::{self, GuiConfig, Os, base_url, config_candidates, parse_config_xml};
use crate::fake::{Fake, Req};
use crate::{Error, PendingDevice, PendingFolder, Syncthing};
use roam_core::transport::{
    Connection, DeviceSpec, Event, EventKind, FolderOptions, FolderSpec, Transport,
};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

const KEY: &str = "test-api-key";
const ME: &str = "AAAAAAA-AAAAAAA-AAAAAAA-AAAAAAA-AAAAAAA-AAAAAAA-AAAAAAA-AAAAAAA";
const PEER1: &str = "BBBBBBB-BBBBBBB-BBBBBBB-BBBBBBB-BBBBBBB-BBBBBBB-BBBBBBB-BBBBBBB";
const PEER2: &str = "CCCCCCC-CCCCCCC-CCCCCCC-CCCCCCC-CCCCCCC-CCCCCCC-CCCCCCC-CCCCCCC";
const PEER3: &str = "DDDDDDD-DDDDDDD-DDDDDDD-DDDDDDD-DDDDDDD-DDDDDDD-DDDDDDD-DDDDDDD";

fn ok(value: Value) -> (u16, String) {
    (200, value.to_string())
}

fn not_found() -> (u16, String) {
    (404, "404 page not found\n".into())
}

fn system_status() -> (u16, String) {
    ok(json!({ "myID": ME, "tilde": "/Users/me", "uptime": 12 }))
}

/// A fake that knows `/rest/system/status` and asks `routes` for the rest.
fn fake(routes: impl Fn(&Req) -> Option<(u16, String)> + Send + 'static) -> (Fake, Syncthing) {
    let server = Fake::start(move |req| {
        if req.header("x-api-key") != KEY {
            return (403, "Forbidden\n".into());
        }
        if req.line() == "GET /rest/system/status" {
            return system_status();
        }
        routes(req).unwrap_or_else(|| (500, format!("unexpected request {}", req.line())))
    });
    let syncthing = Syncthing::new(&server.url, KEY).unwrap();
    (server, syncthing)
}

fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> + use<> {
    let pairs: Vec<(String, OsString)> = pairs
        .iter()
        .map(|(k, v)| (k.to_string(), OsString::from(v)))
        .collect();
    move |name| {
        pairs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
    }
}

fn existing_folder() -> Value {
    json!({
        "id": "roam-1",
        "label": "old label",
        "path": "~/src/acme",
        "type": "sendreceive",
        "rescanIntervalS": 3600,
        "maxConflicts": 10,
        "devices": [
            { "deviceID": ME, "introducedBy": "", "encryptionPassword": "" },
            { "deviceID": PEER1, "introducedBy": "", "encryptionPassword": "secret" },
            { "deviceID": PEER2, "introducedBy": "", "encryptionPassword": "" }
        ],
        "versioning": { "type": "", "params": {}, "cleanupIntervalS": 3600, "fsPath": "", "fsType": "basic" },
        "order": "random",
        "fsWatcherEnabled": false,
        "fsWatcherDelayS": 10,
        "paused": false
    })
}

fn spec(devices: &[&str]) -> FolderSpec {
    FolderSpec {
        id: "roam-1".into(),
        label: "/Users/me/src/acme".into(),
        path: PathBuf::from("/Users/me/src/acme"),
        devices: devices.iter().map(|d| d.to_string()).collect(),
        options: FolderOptions::default(),
    }
}

// ----- config.xml ---------------------------------------------------------

const CONFIG_XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!-- <gui><apikey>in-a-comment</apikey></gui> -->
<configuration version="51">
    <folder id="default" label="Default &gt; Folder" path="~/Sync" type="sendreceive">
        <device id="BBBBBBB" introducedBy=""></device>
        <versioning><cleanupIntervalS>3600</cleanupIntervalS></versioning>
    </folder>
    <device id="BBBBBBB" name="desktop" compression="metadata">
        <address>tcp://192.168.1.5:22000</address>
        <paused>false</paused>
    </device>
    <gui enabled="true" tls="false" sendBasicAuthPrompt="false">
        <address>127.0.0.1:8384</address>
        <metricsWithoutAuth>false</metricsWithoutAuth>
        <apikey>abc&amp;DEF&#x31;23</apikey>
        <theme>default</theme>
    </gui>
    <ldap></ldap>
    <options>
        <listenAddress>default</listenAddress>
        <unackedNotificationID/>
    </options>
</configuration>
"#;

#[test]
fn parses_the_gui_element() {
    let gui = parse_config_xml(CONFIG_XML).unwrap();
    assert_eq!(gui.address, "127.0.0.1:8384");
    assert_eq!(gui.api_key, "abc&DEF123");
    assert!(gui.enabled && !gui.tls);
    assert!(
        !format!("{gui:?}").contains("abc&DEF123"),
        "Debug must not show the key"
    );
}

#[test]
fn parses_gui_attributes_and_defaults() {
    let xml = "<configuration><gui tls='true' enabled=\"false\"><address> [::]:9000 </address>\
               <apikey><![CDATA[k<1>]]></apikey></gui></configuration>";
    let gui = parse_config_xml(xml).unwrap();
    assert_eq!(
        (gui.address.as_str(), gui.api_key.as_str()),
        ("[::]:9000", "k<1>")
    );
    assert!(gui.tls && !gui.enabled);

    let gui =
        parse_config_xml("<configuration><gui><address>:8384</address></gui></configuration>")
            .unwrap();
    assert!(gui.enabled && !gui.tls && gui.api_key.is_empty());
}

#[test]
fn rejects_xml_without_gui_or_broken() {
    assert!(
        parse_config_xml("<configuration><options/></configuration>")
            .unwrap_err()
            .contains("<gui>")
    );
    assert!(parse_config_xml("<html><gui><apikey>x</apikey></gui></html>").is_err());
    assert!(parse_config_xml("<configuration><gui></configuration>").is_err());
    assert!(parse_config_xml("<configuration><gui").is_err());
    assert!(parse_config_xml("").is_err());
}

#[test]
fn gui_address_becomes_a_local_url() {
    let url = |address: &str, tls: bool| {
        base_url(&GuiConfig {
            address: address.into(),
            api_key: "k".into(),
            tls,
            enabled: true,
        })
    };
    assert_eq!(
        url("127.0.0.1:8384", false).unwrap(),
        "http://127.0.0.1:8384"
    );
    assert_eq!(url("0.0.0.0:8080", false).unwrap(), "http://127.0.0.1:8080");
    assert_eq!(url(":8384", false).unwrap(), "http://127.0.0.1:8384");
    assert_eq!(url("[::]:8384", false).unwrap(), "http://[::1]:8384");
    assert_eq!(url("[::1]:8384", false).unwrap(), "http://[::1]:8384");
    assert_eq!(
        url("localhost:8384", false).unwrap(),
        "http://localhost:8384"
    );
    assert_eq!(
        url("http://127.0.0.1:8384/", true).unwrap(),
        "http://127.0.0.1:8384"
    );
    assert!(
        matches!(url("127.0.0.1:8384", true), Err(Error::Unsupported(m)) if m.contains("HTTPS"))
    );
    assert!(matches!(
        url("https://127.0.0.1:8384", false),
        Err(Error::Unsupported(_))
    ));
    assert!(
        matches!(url("/run/syncthing.sock", false), Err(Error::Unsupported(m)) if m.contains("Unix socket"))
    );
    assert!(matches!(url("nonsense", false), Err(Error::Invalid(_))));
    assert!(matches!(url("host:port", false), Err(Error::Invalid(_))));
}

// ----- discovery ----------------------------------------------------------

#[test]
fn candidates_follow_the_platform_layout() {
    let home = env(&[("HOME", "/h")]);
    assert_eq!(
        config_candidates(Os::MacOs, &home),
        [
            "/h/Library/Application Support/Syncthing/config.xml",
            "/h/.config/syncthing/config.xml",
            "/h/.local/state/syncthing/config.xml",
        ]
        .map(PathBuf::from)
    );
    assert_eq!(
        config_candidates(Os::Linux, &home),
        [
            "/h/.config/syncthing/config.xml",
            "/h/.local/state/syncthing/config.xml"
        ]
        .map(PathBuf::from)
    );
    let xdg = env(&[
        ("HOME", "/h"),
        ("XDG_STATE_HOME", "/state"),
        ("XDG_CONFIG_HOME", "/h/.config"),
    ]);
    assert_eq!(
        config_candidates(Os::Linux, &xdg),
        [
            "/h/.config/syncthing/config.xml",
            "/state/syncthing/config.xml",
            "/h/.local/state/syncthing/config.xml",
        ]
        .map(PathBuf::from)
    );
    assert!(config_candidates(Os::Linux, &env(&[])).is_empty());
}

#[test]
fn env_override_names_a_file_or_a_folder() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().to_str().unwrap();
    let file = dir.path().join("other.xml");
    assert_eq!(
        config_candidates(
            Os::MacOs,
            &env(&[("HOME", "/h"), (discovery::ENV_CONFIG, folder)])
        ),
        [dir.path().join("config.xml")]
    );
    assert_eq!(
        config_candidates(
            Os::Linux,
            &env(&[(discovery::ENV_CONFIG, file.to_str().unwrap())])
        ),
        [file]
    );
}

#[test]
fn discovers_the_endpoint_from_config_xml() {
    let home = tempfile::tempdir().unwrap();
    let home_str = home.path().to_str().unwrap();

    let missing = discovery::discover_with(Os::MacOs, &env(&[("HOME", home_str)])).unwrap_err();
    let message = missing.to_string();
    assert!(matches!(missing, Error::ConfigNotFound { .. }));
    assert!(
        message.contains("Library/Application Support/Syncthing/config.xml"),
        "{message}"
    );
    assert!(message.contains("ROAM_SYNCTHING_CONFIG"), "{message}");

    // Linux: the state folder is found when the legacy one is absent...
    let state = home.path().join(".local/state/syncthing");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(state.join("config.xml"), CONFIG_XML.replace("8384", "9001")).unwrap();
    let found = discovery::discover_with(Os::Linux, &env(&[("HOME", home_str)])).unwrap();
    assert_eq!(found.url, "http://127.0.0.1:9001");
    assert_eq!(found.api_key, "abc&DEF123");

    // ...and macOS prefers Application Support.
    let mac = home.path().join("Library/Application Support/Syncthing");
    std::fs::create_dir_all(&mac).unwrap();
    std::fs::write(mac.join("config.xml"), CONFIG_XML).unwrap();
    let found = discovery::discover_with(Os::MacOs, &env(&[("HOME", home_str)])).unwrap();
    assert_eq!(found.url, "http://127.0.0.1:8384");

    // The URL and key can each be overridden; both together need no file.
    let found = discovery::discover_with(
        Os::MacOs,
        &env(&[
            ("HOME", home_str),
            (discovery::ENV_URL, "http://127.0.0.1:1"),
        ]),
    )
    .unwrap();
    assert_eq!(
        (found.url.as_str(), found.api_key.as_str()),
        ("http://127.0.0.1:1", "abc&DEF123")
    );
    let found = discovery::discover_with(
        Os::Linux,
        &env(&[
            (discovery::ENV_URL, "http://127.0.0.1:2"),
            (discovery::ENV_API_KEY, "k"),
        ]),
    )
    .unwrap();
    assert_eq!(
        (found.url.as_str(), found.api_key.as_str()),
        ("http://127.0.0.1:2", "k")
    );
    assert!(!format!("{found:?}").contains("\"k\""));

    let syncthing = Syncthing::discover_with(Os::MacOs, &env(&[("HOME", home_str)])).unwrap();
    assert_eq!(syncthing.url(), "http://127.0.0.1:8384");
}

#[test]
fn unusable_configs_say_why() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.xml");
    let at = |xml: &str| -> Error {
        std::fs::write(&path, xml).unwrap();
        Syncthing::from_config_file(&path).unwrap_err()
    };
    let disabled = at(&CONFIG_XML.replace("enabled=\"true\"", "enabled=\"false\""));
    assert!(disabled.to_string().contains("disabled"), "{disabled}");
    let no_key = at("<configuration><gui><address>:8384</address></gui></configuration>");
    assert!(no_key.to_string().contains("apikey"), "{no_key}");
    let not_xml = at("hello");
    assert!(
        matches!(&not_xml, Error::Config { path: p, .. } if p == &path),
        "{not_xml}"
    );
    assert!(matches!(
        at(&CONFIG_XML.replace("tls=\"false\"", "tls=\"true\"")),
        Error::Unsupported(_)
    ));
    let unreadable = Syncthing::from_config_file(&dir.path().join("nope.xml")).unwrap_err();
    assert!(matches!(unreadable, Error::Config { .. }));

    std::fs::write(&path, CONFIG_XML).unwrap();
    assert_eq!(
        Syncthing::from_config_file(&path).unwrap().url(),
        "http://127.0.0.1:8384"
    );
}

#[test]
fn explicit_constructor_validates_its_input() {
    assert_eq!(
        Syncthing::new(" http://127.0.0.1:8384/ ", "k")
            .unwrap()
            .url(),
        "http://127.0.0.1:8384"
    );
    assert!(matches!(
        Syncthing::new("https://127.0.0.1:8384", "k"),
        Err(Error::Unsupported(_))
    ));
    assert!(matches!(
        Syncthing::new("127.0.0.1:8384", "k"),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        Syncthing::new("http://127.0.0.1:8384/rest", "k"),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        Syncthing::new("http://127.0.0.1:8384", " "),
        Err(Error::Invalid(_))
    ));
    let debug = format!(
        "{:?}",
        Syncthing::new("http://127.0.0.1:8384", "hunter2").unwrap()
    );
    assert!(
        debug.contains("8384") && !debug.contains("hunter2"),
        "{debug}"
    );
}

// ----- errors -------------------------------------------------------------

#[test]
fn says_when_syncthing_is_not_running() {
    // Take a free port, then close it again.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let syncthing = Syncthing::new(&format!("http://127.0.0.1:{port}"), KEY).unwrap();
    let error = syncthing.ping().unwrap_err();
    assert!(matches!(error, Error::NotRunning { .. }), "{error:?}");
    assert!(error.to_string().contains("not running"), "{error}");
    // Through the trait it is a transport error with the same text.
    let error = syncthing.device_id().unwrap_err();
    assert!(
        matches!(&error, roam_core::Error::Transport(m) if m.contains("not running")),
        "{error}"
    );
}

#[test]
fn says_when_the_key_is_wrong() {
    let (server, _) = fake(|_| None);
    let syncthing = Syncthing::new(&server.url, "wrong").unwrap();
    let error = syncthing.ping().unwrap_err();
    assert!(
        matches!(error, Error::Unauthorized { status: 403, .. }),
        "{error:?}"
    );
    assert!(error.to_string().contains("API key"), "{error}");
    assert!(
        !error.to_string().contains("wrong"),
        "the key is never printed"
    );
    // /rest/noauth/health would still work on a real Syncthing; here the
    // fake only checks that 401 maps the same way.
    let server = Fake::start(|_| (401, "Not Authorized\n".into()));
    let error = Syncthing::new(&server.url, KEY)
        .unwrap()
        .version()
        .unwrap_err();
    assert!(matches!(error, Error::Unauthorized { status: 401, .. }));
}

#[test]
fn passes_on_syncthings_error_text() {
    let (_server, syncthing) = fake(|req| match req.line().as_str() {
        "GET /rest/db/status" => Some((404, "folder not found\n".into())),
        "POST /rest/db/scan" => Some((500, json!({ "error": "folder is paused" }).to_string())),
        "GET /rest/system/version" => Some((200, "<html>".into())),
        _ => None,
    });
    let error = syncthing.status("nope").unwrap_err().to_string();
    assert!(
        error.contains("GET /rest/db/status")
            && error.contains("404")
            && error.contains("folder not found"),
        "{error}"
    );
    let error = syncthing.rescan("f").unwrap_err().to_string();
    assert!(error.contains("500: folder is paused"), "{error}");
    assert!(matches!(syncthing.version(), Err(Error::Protocol { .. })));
}

// ----- trait: devices and folders ------------------------------------------

#[test]
fn device_id_is_fetched_once_with_the_key() {
    let (server, syncthing) = fake(|_| None);
    assert_eq!(syncthing.device_id().unwrap(), ME);
    assert_eq!(syncthing.device_id().unwrap(), ME);
    assert_eq!(server.lines(), ["GET /rest/system/status"]);
    assert_eq!(server.requests()[0].header("x-api-key"), KEY);
}

#[test]
fn folders_map_to_specs() {
    let (_server, syncthing) = fake(|req| match req.line().as_str() {
        "GET /rest/config/folders" => Some(ok(json!([
            existing_folder(),
            {
                "id": "roam-2", "label": "/data/x", "path": "/data/x",
                "devices": [{ "deviceID": ME }],
                "versioning": { "type": "trashcan", "params": { "cleanoutDays": "7" } },
                "order": "oldestFirst", "fsWatcherEnabled": true, "paused": true
            },
            { "id": "s", "path": "~", "versioning": { "type": "staggered", "params": { "maxAge": "1" } } }
        ]))),
        _ => None,
    });
    let folders = syncthing.folders().unwrap();
    assert_eq!(
        folders[0],
        FolderSpec {
            id: "roam-1".into(),
            label: "old label".into(),
            path: "/Users/me/src/acme".into(),
            devices: vec![PEER1.into(), PEER2.into()],
            options: FolderOptions {
                trashcan_days: None,
                oldest_first: false,
                watch: false,
                watch_delay_secs: 10,
                paused: false
            },
        }
    );
    assert_eq!(folders[1].path, Path::new("/data/x"));
    assert!(folders[1].devices.is_empty());
    assert_eq!(
        folders[1].options,
        FolderOptions {
            trashcan_days: Some(7),
            oldest_first: true,
            watch: true,
            // Missing: Syncthing's default.
            watch_delay_secs: 10,
            paused: true
        }
    );
    assert_eq!(folders[2].path, Path::new("/Users/me"));
    assert_eq!(folders[2].options.trashcan_days, None);
}

#[test]
fn put_folder_creates_from_syncthings_defaults() {
    let (server, syncthing) = fake(|req| match req.line().as_str() {
        "GET /rest/config/folders/roam-1" => Some(not_found()),
        "GET /rest/config/defaults/folder" => Some(ok(json!({
            "id": "", "label": "", "path": "~", "type": "sendreceive",
            "devices": [], "rescanIntervalS": 3600, "fsWatcherEnabled": true, "fsWatcherDelayS": 10,
            "versioning": { "type": "", "params": {}, "cleanupIntervalS": 3600 },
            "order": "random", "paused": false, "maxConflicts": 10
        }))),
        "POST /rest/config/folders" => Some(ok(json!({}))),
        _ => None,
    });
    syncthing.put_folder(&spec(&[PEER1])).unwrap();
    let request = server.one("POST /rest/config/folders");
    assert_eq!(request.header("content-type"), "application/json");
    assert_eq!(
        request.json(),
        json!({
            "id": "roam-1", "label": "/Users/me/src/acme", "path": "/Users/me/src/acme",
            "type": "sendreceive",
            "devices": [{ "deviceID": ME }, { "deviceID": PEER1 }],
            "rescanIntervalS": 3600, "fsWatcherEnabled": true, "fsWatcherDelayS": 2,
            "versioning": { "type": "trashcan", "params": { "cleanoutDays": "14" }, "cleanupIntervalS": 3600 },
            "order": "oldestFirst", "paused": false, "maxConflicts": 10
        })
    );
}

#[test]
fn put_folder_works_without_a_defaults_endpoint() {
    let (server, syncthing) = fake(|req| match req.line().as_str() {
        "POST /rest/config/folders" => Some(ok(json!({}))),
        _ => Some(not_found()),
    });
    let mut wanted = spec(&[]);
    wanted.options = FolderOptions {
        trashcan_days: None,
        oldest_first: false,
        watch: false,
        watch_delay_secs: 2,
        paused: true,
    };
    syncthing.put_folder(&wanted).unwrap();
    assert_eq!(
        server.one("POST /rest/config/folders").json(),
        json!({
            "id": "roam-1", "label": "/Users/me/src/acme", "path": "/Users/me/src/acme",
            "devices": [{ "deviceID": ME }], "versioning": {},
            "order": "random", "fsWatcherEnabled": false, "fsWatcherDelayS": 2, "paused": true
        })
    );
}

#[test]
fn put_folder_preserves_what_roam_does_not_manage() {
    let (server, syncthing) = fake(|req| match req.line().as_str() {
        "GET /rest/config/folders/roam-1" => Some(ok(existing_folder())),
        "PUT /rest/config/folders/roam-1" => Some(ok(json!({}))),
        _ => None,
    });
    // PEER2 is unshared, PEER3 is new, PEER1 stays (given in lower case).
    syncthing
        .put_folder(&spec(&[&PEER1.to_lowercase(), PEER3, PEER3]))
        .unwrap();
    let mut expected = existing_folder();
    expected["label"] = json!("/Users/me/src/acme");
    expected["devices"] = json!([
        { "deviceID": ME, "introducedBy": "", "encryptionPassword": "" },
        { "deviceID": PEER1, "introducedBy": "", "encryptionPassword": "secret" },
        { "deviceID": PEER3 }
    ]);
    expected["versioning"]["type"] = json!("trashcan");
    expected["versioning"]["params"] = json!({ "cleanoutDays": "14" });
    expected["order"] = json!("oldestFirst");
    expected["fsWatcherEnabled"] = json!(true);
    expected["fsWatcherDelayS"] = json!(2);
    // The path stays "~/src/acme": it already means /Users/me/src/acme.
    assert_eq!(
        server.one("PUT /rest/config/folders/roam-1").json(),
        expected
    );
    assert!(!server.lines().iter().any(|l| l.contains("defaults")));
}

#[test]
fn put_folder_writes_nothing_when_nothing_changes() {
    let current = || {
        let mut folder = existing_folder();
        folder["label"] = json!("/Users/me/src/acme");
        folder["devices"] =
            json!([{ "deviceID": ME }, { "deviceID": PEER1, "encryptionPassword": "secret" }]);
        folder["versioning"] =
            json!({ "type": "trashcan", "params": { "cleanoutDays": "14", "x": "y" } });
        folder["order"] = json!("oldestFirst");
        folder["fsWatcherEnabled"] = json!(true);
        folder["fsWatcherDelayS"] = json!(2);
        folder
    };
    let (server, syncthing) = fake(move |req| match req.line().as_str() {
        "GET /rest/config/folders/roam-1" => Some(ok(current())),
        "PUT /rest/config/folders/roam-1" => Some(ok(json!({}))),
        _ => None,
    });
    syncthing.put_folder(&spec(&[PEER1])).unwrap();
    assert_eq!(
        server.lines(),
        ["GET /rest/system/status", "GET /rest/config/folders/roam-1"]
    );

    // A real change to the options is written.
    let mut longer = spec(&[PEER1]);
    longer.options.trashcan_days = Some(30);
    syncthing.put_folder(&longer).unwrap();
    let written = server.one("PUT /rest/config/folders/roam-1").json();
    assert_eq!(written["path"], "~/src/acme");
    assert_eq!(
        written["versioning"],
        json!({ "type": "trashcan", "params": { "cleanoutDays": "30", "x": "y" } })
    );
}

#[test]
fn put_folder_refuses_to_move_an_existing_folder() {
    let (server, syncthing) = fake(|req| match req.line().as_str() {
        "GET /rest/config/folders/roam-1" => Some(ok(existing_folder())),
        _ => None,
    });
    let mut moved = spec(&[PEER1]);
    moved.path = "/Users/me/src/acme2".into();
    let error = syncthing.put_folder(&moved).unwrap_err().to_string();
    assert!(
        error.contains("/Users/me/src/acme2") && error.contains("does not move"),
        "{error}"
    );
    assert!(
        server.lines().iter().all(|l| l.starts_with("GET ")),
        "nothing written: {:?}",
        server.lines()
    );
    // The same place with a trailing slash is not a move.
    moved.path = "/Users/me/src/acme/".into();
    assert!(
        !syncthing
            .put_folder(&moved)
            .unwrap_err()
            .to_string()
            .contains("does not move")
    );
}

#[test]
fn put_folder_options_leave_user_choices_alone() {
    let (server, syncthing) = fake(|req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/rest/config/folders/trash") => Some(ok(json!({
            "id": "trash", "path": "/t", "order": "oldestFirst",
            "versioning": { "type": "trashcan", "params": { "cleanoutDays": "14" }, "cleanupIntervalS": 60 }
        }))),
        ("GET", "/rest/config/folders/staggered") => Some(ok(json!({
            "id": "staggered", "path": "/s", "order": "alphabetic",
            "versioning": { "type": "staggered", "params": { "maxAge": "100" } }
        }))),
        ("PUT", _) => Some(ok(json!({}))),
        _ => None,
    });
    let off = |id: &str, path: &str| FolderSpec {
        id: id.into(),
        label: id.into(),
        path: path.into(),
        devices: vec![],
        options: FolderOptions {
            trashcan_days: None,
            oldest_first: false,
            watch: true,
            watch_delay_secs: 2,
            paused: false,
        },
    };
    syncthing.put_folder(&off("trash", "/t")).unwrap();
    let written = server.one("PUT /rest/config/folders/trash").json();
    assert_eq!(
        written["versioning"],
        json!({ "type": "", "params": {}, "cleanupIntervalS": 60 })
    );
    assert_eq!(written["order"], "random");

    syncthing.put_folder(&off("staggered", "/s")).unwrap();
    let written = server.one("PUT /rest/config/folders/staggered").json();
    assert_eq!(
        written["versioning"],
        json!({ "type": "staggered", "params": { "maxAge": "100" } })
    );
    assert_eq!(written["order"], "alphabetic");

    // Asking for the trash can replaces another versioning type.
    let mut on = off("staggered", "/s");
    on.options.trashcan_days = Some(0);
    on.label = "again".into();
    syncthing.put_folder(&on).unwrap();
    let last = server
        .requests()
        .into_iter()
        .rfind(|r| r.method == "PUT")
        .unwrap()
        .json();
    assert_eq!(
        last["versioning"],
        json!({ "type": "trashcan", "params": { "cleanoutDays": "0" } })
    );
}

#[test]
fn remove_folder_only_deletes_the_config_entry() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("keep.txt"), "data").unwrap();
    let (server, syncthing) = fake(|req| match req.line().as_str() {
        "DELETE /rest/config/folders/roam 1/x" => Some(ok(json!({}))),
        "DELETE /rest/config/folders/gone" => Some(not_found()),
        "DELETE /rest/config/folders/broken" => Some((500, "boom".into())),
        _ => None,
    });
    // The ID is one escaped path segment.
    syncthing.remove_folder("roam 1/x").unwrap();
    syncthing.remove_folder("gone").unwrap();
    assert!(syncthing.remove_folder("broken").is_err());
    assert_eq!(
        server.lines().len(),
        3,
        "no other request: {:?}",
        server.lines()
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("keep.txt")).unwrap(),
        "data"
    );
}

#[test]
fn devices_list_peers_only() {
    let (_server, syncthing) = fake(|req| match req.line().as_str() {
        "GET /rest/config/devices" => Some(ok(json!([
            { "deviceID": ME, "name": "laptop" },
            { "deviceID": PEER1, "name": "desktop", "paused": true }
        ]))),
        _ => None,
    });
    assert_eq!(
        syncthing.devices().unwrap(),
        [DeviceSpec {
            id: PEER1.into(),
            name: "desktop".into()
        }]
    );
}

#[test]
fn put_device_adds_renames_or_leaves() {
    let (server, syncthing) = fake(|req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", p) if p.ends_with(PEER1) => Some(ok(
            json!({ "deviceID": PEER1, "name": "desktop", "addresses": ["tcp://x"] }),
        )),
        ("GET", "/rest/config/defaults/device") => Some(ok(json!({
            "deviceID": "", "name": "", "addresses": ["dynamic"], "compression": "metadata", "autoAcceptFolders": false
        }))),
        ("GET", _) => Some(not_found()),
        ("PATCH" | "POST", _) => Some(ok(json!({}))),
        _ => None,
    });
    let device = |id: &str, name: &str| DeviceSpec {
        id: id.into(),
        name: name.into(),
    };

    syncthing.put_device(&device(PEER1, "desktop")).unwrap();
    assert_eq!(
        server.lines(),
        [format!("GET /rest/config/devices/{PEER1}")]
    );

    syncthing.put_device(&device(PEER1, "tower")).unwrap();
    let patch = server.one(&format!("PATCH /rest/config/devices/{PEER1}"));
    assert_eq!(patch.json(), json!({ "name": "tower" }));

    syncthing.put_device(&device(PEER2, "mini")).unwrap();
    assert_eq!(
        server.one("POST /rest/config/devices").json(),
        json!({
            "deviceID": PEER2, "name": "mini", "addresses": ["dynamic"],
            "compression": "metadata", "autoAcceptFolders": false
        })
    );
}

#[test]
fn pause_resume_and_connections() {
    let (server, syncthing) = fake(|req| match req.line().as_str() {
        "POST /rest/system/pause" | "POST /rest/system/resume" => Some(ok(json!({}))),
        "GET /rest/system/connections" => Some(ok(json!({
            "connections": {
                ME: { "connected": false, "paused": false },
                PEER1: { "connected": true, "paused": false, "address": "10.0.0.2:22000", "type": "tcp-client" },
                PEER2: { "connected": false, "paused": true, "address": "" }
            },
            "total": { "inBytesTotal": 1 }
        }))),
        "GET /rest/stats/device" => Some(ok(json!({
            ME: { "lastSeen": "2026-12-03T19:40:00Z" },
            PEER1: { "lastSeen": "2026-12-03T19:40:00+01:00", "lastConnectionDurationS": 12.5 },
            PEER2: { "lastSeen": "1970-01-01T00:00:00Z", "lastConnectionDurationS": 0 }
        }))),
        _ => None,
    });
    syncthing.pause_device(PEER1).unwrap();
    syncthing.resume_device(PEER1).unwrap();
    let pause = server.one("POST /rest/system/pause");
    assert_eq!((pause.q("device"), pause.body.as_str()), (PEER1, ""));
    assert_eq!(server.one("POST /rest/system/resume").q("device"), PEER1);

    let connections = syncthing.connections().unwrap();
    assert_eq!(connections.len(), 2);
    assert_eq!(
        (
            connections[0].device.as_str(),
            connections[0].connected,
            connections[0].paused
        ),
        (PEER1, true, false)
    );
    assert_eq!(
        (
            connections[1].device.as_str(),
            connections[1].connected,
            connections[1].paused
        ),
        (PEER2, false, true)
    );
    assert_eq!(connections[0].last_seen, Some(1_796_323_200));
    assert_eq!(connections[1].last_seen, None, "the epoch means never seen");

    // Without the stats endpoint the connections still come back.
    let (_server, syncthing) = fake(|req| match req.line().as_str() {
        "GET /rest/system/connections" => Some(ok(
            json!({ "connections": { PEER1: { "connected": true } } }),
        )),
        _ => Some(not_found()),
    });
    assert_eq!(
        syncthing.connections().unwrap(),
        [Connection {
            device: PEER1.into(),
            connected: true,
            paused: false,
            last_seen: None,
            last_disconnect: None,
        }]
    );
}

// ----- trait: database ------------------------------------------------------

#[test]
fn ignores_round_trip() {
    let (server, syncthing) = fake(|req| match (req.line().as_str(), req.q("folder")) {
        ("GET /rest/db/ignores", "roam-1") => Some(ok(json!({
            "ignore": ["// roam", "node_modules", "!/.roam/claude"], "expanded": ["x"]
        }))),
        ("GET /rest/db/ignores", "empty") => Some(ok(json!({ "ignore": null, "expanded": null }))),
        ("POST /rest/db/ignores", _) => Some(ok(json!({ "ignore": [], "expanded": [] }))),
        _ => None,
    });
    assert_eq!(
        syncthing.ignores("roam-1").unwrap(),
        ["// roam", "node_modules", "!/.roam/claude"]
    );
    assert!(syncthing.ignores("empty").unwrap().is_empty());

    let lines = vec!["(?d).DS_Store".to_string(), "/scratch".to_string()];
    syncthing.set_ignores("roam & co", &lines).unwrap();
    let post = server.one("POST /rest/db/ignores");
    assert_eq!(post.q("folder"), "roam & co");
    assert_eq!(
        post.json(),
        json!({ "ignore": ["(?d).DS_Store", "/scratch"] })
    );
}

#[test]
fn status_and_completion() {
    let (server, syncthing) = fake(|req| match (req.line().as_str(), req.q("folder")) {
        ("GET /rest/db/status", "new") => Some(ok(json!({
            "state": "syncing", "needTotalItems": 32, "needFiles": 30, "needDeletes": 2,
            "needBytes": 4096, "errors": 1, "pullErrors": 1, "globalFiles": 100
        }))),
        ("GET /rest/db/status", "old") => Some(ok(json!({
            "state": "idle", "needFiles": 3, "needDirectories": 1, "needSymlinks": 0, "needDeletes": 2,
            "needBytes": 10, "pullErrors": 4, "error": ""
        }))),
        ("GET /rest/db/status", "full") => Some(ok(json!({
            "state": "error", "needFiles": 1,
            "error": "insufficient space on disk for database (/st/index-v2): current 0.92 % < required 1 %"
        }))),
        ("GET /rest/db/completion", _) => Some(ok(json!({
            "completion": 95.5, "globalBytes": 1000, "needBytes": 45, "needItems": 14, "needDeletes": 3,
            "remoteState": "valid", "sequence": 9
        }))),
        _ => None,
    });
    let status = syncthing.status("new").unwrap();
    assert_eq!(
        (
            status.need_items,
            status.need_bytes,
            status.state.as_str(),
            status.errors
        ),
        (32, 4096, "syncing", 1)
    );
    let status = syncthing.status("old").unwrap();
    assert_eq!(
        (
            status.need_items,
            status.need_bytes,
            status.state.as_str(),
            status.errors
        ),
        (6, 10, "idle", 4)
    );
    assert_eq!(status.error, None);
    // Found on a real machine: a full disk stops every folder.
    let status = syncthing.status("full").unwrap();
    assert_eq!(status.state, "error");
    assert!(
        status
            .error
            .is_some_and(|e| e.starts_with("insufficient space on disk"))
    );

    let completion = syncthing.completion("roam-1", PEER1).unwrap();
    assert_eq!(
        (
            completion.percent,
            completion.need_items,
            completion.need_bytes
        ),
        (95.5, 17, 45)
    );
    let request = server.one("GET /rest/db/completion");
    assert_eq!(
        (request.q("folder"), request.q("device")),
        ("roam-1", PEER1)
    );
}

#[test]
fn file_info_reads_the_global_record() {
    let (server, syncthing) = fake(|req| match (req.line().as_str(), req.q("file")) {
        ("GET /rest/db/file", "projects/a b/é.jsonl") => Some(ok(json!({
            "availability": [{ "id": PEER1, "fromTemporary": false }],
            "global": {
                "deleted": false, "modified": "2026-12-03T19:40:00.123456789+01:00",
                "modifiedBy": "BBBBBBB", "name": "projects/a b/é.jsonl", "size": 10,
                "version": ["AAAAAAA:3", "BBBBBBB:5"], "sequence": 12
            },
            "local": {
                "deleted": false, "modified": "2026-12-03T18:00:00+01:00",
                "modifiedBy": "AAAAAAA", "version": ["AAAAAAA:3"]
            }
        }))),
        ("GET /rest/db/file", "deleted") => Some(ok(json!({
            "global": { "deleted": true, "modified": "1970-01-01T00:01:00Z", "modifiedBy": "BBBBBBB", "version": ["BBBBBBB:1"] }
        }))),
        ("GET /rest/db/file", "local-only") => Some(ok(json!({
            "local": { "modified": "1970-01-01T00:00:05Z", "modifiedBy": "AAAAAAA", "version": ["AAAAAAA:1"] }
        }))),
        ("GET /rest/db/file", "blank") => Some(ok(json!({
            "global": { "name": "", "modified": "0001-01-01T00:00:00Z", "modifiedBy": "0000000", "version": [] }
        }))),
        ("GET /rest/db/file", "bad-time") => Some(ok(json!({
            "global": { "modified": "soon", "modifiedBy": "AAAAAAA", "version": ["AAAAAAA:1"] }
        }))),
        ("GET /rest/db/file", _) => Some((404, "no such object in the index\n".into())),
        _ => None,
    });
    let info = syncthing
        .file_info("roam-1", "projects/a b/é.jsonl")
        .unwrap()
        .unwrap();
    assert_eq!(info.modified_by, "BBBBBBB");
    assert_eq!(info.version, "AAAAAAA:3,BBBBBBB:5");
    assert_eq!(info.modified, 1_796_323_200);
    assert!(!info.deleted);
    let request = &server.requests()[0];
    assert_eq!(
        (request.q("folder"), request.q("file")),
        ("roam-1", "projects/a b/é.jsonl")
    );

    let deleted = syncthing.file_info("roam-1", "deleted").unwrap().unwrap();
    assert!(deleted.deleted && deleted.modified == 60);
    assert_eq!(
        syncthing
            .file_info("roam-1", "local-only")
            .unwrap()
            .unwrap()
            .modified,
        5
    );
    assert_eq!(syncthing.file_info("roam-1", "blank").unwrap(), None);
    assert_eq!(syncthing.file_info("roam-1", "missing").unwrap(), None);
    assert!(syncthing.file_info("roam-1", "bad-time").is_err());
}

#[test]
fn rescan_posts_the_folder() {
    let (server, syncthing) =
        fake(|req| (req.line() == "POST /rest/db/scan").then(|| ok(json!({}))));
    syncthing.rescan("roam-1").unwrap();
    let request = server.one("POST /rest/db/scan");
    assert_eq!((request.q("folder"), request.body.as_str()), ("roam-1", ""));
}

/// Found on a real machine: Syncthing answers a scan request only when the
/// scan is over (53 s for a large folder), which made `roam status` time
/// out. A scan still running after `SCAN_START` counts as started.
#[test]
fn rescan_returns_once_the_scan_has_started() {
    let (_server, syncthing) = fake(|req| {
        (req.line() == "POST /rest/db/scan").then(|| {
            std::thread::sleep(crate::syncthing::SCAN_START + Duration::from_secs(1));
            ok(json!({}))
        })
    });
    let started = std::time::Instant::now();
    syncthing.rescan("roam-1").unwrap();
    let took = started.elapsed();
    assert!(took >= crate::syncthing::SCAN_START, "{took:?}");
    assert!(
        took < crate::syncthing::SCAN_START + Duration::from_secs(1),
        "{took:?}"
    );
}

#[test]
fn rescan_sub_posts_an_encoded_sub_path() {
    let (server, syncthing) =
        fake(|req| (req.line() == "POST /rest/db/scan").then(|| ok(json!({}))));
    syncthing
        .rescan_sub("roam & co", "/projects/a b/é+x?.jsonl")
        .unwrap();
    syncthing.rescan_sub("roam-1", "").unwrap();
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].q("folder"), "roam & co");
    assert_eq!(requests[0].q("sub"), "projects/a b/é+x?.jsonl");
    assert_eq!(requests[0].query.len(), 2);
    assert_eq!(requests[0].body, "");
    // An empty sub is a whole-folder rescan: no `sub` parameter at all.
    assert_eq!(
        requests[1].query,
        [("folder".to_string(), "roam-1".to_string())]
    );
}

// ----- trait: events --------------------------------------------------------

#[test]
fn events_long_poll_and_map() {
    let (server, syncthing) = fake(|req| match (req.line().as_str(), req.q("since")) {
        ("GET /rest/events", "41") => Some(ok(json!([
            { "id": 42, "globalID": 90, "time": "2026-12-03T19:40:00Z", "type": "DeviceConnected",
              "data": { "id": PEER1, "addr": "10.0.0.2:22000", "deviceName": "desktop" } },
            { "id": 43, "type": "DeviceDisconnected", "data": { "id": PEER1, "error": "EOF" } },
            { "id": 44, "type": "ItemFinished",
              "data": { "folder": "roam-1", "item": "a/b.txt", "error": null, "type": "file", "action": "update" } },
            { "id": 45, "type": "ItemFinished",
              "data": { "folder": "roam-1", "item": "c", "error": "permission denied", "type": "file", "action": "update" } },
            { "id": 46, "type": "LocalChangeDetected",
              "data": { "folder": "roam-1", "path": "notes.md", "action": "modified", "type": "file" } },
            { "id": 47, "type": "FolderCompletion",
              "data": { "folder": "roam-1", "device": PEER1, "completion": 99.5, "needItems": 1 } },
            { "id": 48, "type": "StateChanged",
              "data": { "folder": "roam-1", "from": "scanning", "to": "idle", "duration": 0.2 } },
            { "id": 49, "type": "ConfigSaved", "data": { "version": 51 } },
            { "id": 50, "type": "RemoteChangeDetected", "data": null },
            { "type": "NoId" }
        ]))),
        ("GET /rest/events", _) => Some(ok(json!([]))),
        _ => None,
    });
    let events = syncthing.events(41, Duration::from_millis(1500)).unwrap();
    let kinds: Vec<EventKind> = events.iter().map(|e| e.kind.clone()).collect();
    assert_eq!(
        events.iter().map(|e| e.id).collect::<Vec<_>>(),
        (42..=50).collect::<Vec<_>>()
    );
    assert_eq!(
        kinds,
        [
            EventKind::DeviceConnected {
                device: PEER1.into()
            },
            EventKind::DeviceDisconnected {
                device: PEER1.into()
            },
            EventKind::ItemFinished {
                folder: "roam-1".into(),
                path: "a/b.txt".into(),
                error: None
            },
            EventKind::ItemFinished {
                folder: "roam-1".into(),
                path: "c".into(),
                error: Some("permission denied".into())
            },
            EventKind::LocalChange {
                folder: "roam-1".into(),
                path: "notes.md".into()
            },
            EventKind::FolderCompletion {
                folder: "roam-1".into(),
                device: PEER1.into(),
                percent: 99.5
            },
            EventKind::FolderState {
                folder: "roam-1".into(),
                from: "scanning".into(),
                to: "idle".into()
            },
            EventKind::Other("ConfigSaved".into()),
            EventKind::Other("RemoteChangeDetected".into()),
        ]
    );
    let request = &server.requests()[0];
    assert_eq!(request.q("timeout"), "2", "rounded up to whole seconds");
    let types: Vec<&str> = request.q("events").split(',').collect();
    for needed in [
        "LocalChangeDetected",
        "ItemFinished",
        "FolderCompletion",
        "StateChanged",
        "DeviceConnected",
        "DeviceDisconnected",
    ] {
        assert!(
            types.contains(&needed),
            "{needed} missing from the subscription"
        );
    }

    // A timeout is an empty list, not an error.
    assert_eq!(
        syncthing.events(0, Duration::ZERO).unwrap(),
        Vec::<Event>::new()
    );
    assert_eq!(server.requests()[1].q("timeout"), "0");
    assert_eq!(
        server.requests().len(),
        2,
        "no restart probe when starting from 0"
    );
}

#[test]
fn events_show_a_restarted_syncthing() {
    // Syncthing restarted: its newest event is 3, the caller is at 500.
    let (server, syncthing) =
        fake(
            |req| match (req.line().as_str(), req.q("since"), req.q("limit")) {
                ("GET /rest/events", "0", "1") => Some(ok(
                    json!([{ "id": 3, "type": "StartupComplete", "data": null }]),
                )),
                ("GET /rest/events", _, _) => Some(ok(json!([]))),
                _ => None,
            },
        );
    let events = syncthing.events(500, Duration::ZERO).unwrap();
    assert_eq!(
        events,
        [Event {
            id: 3,
            kind: EventKind::Other("StartupComplete".into())
        }]
    );
    assert_eq!(server.requests().len(), 2);
    // Caught up and quiet: the newest ID is not below `since`.
    assert!(syncthing.events(3, Duration::ZERO).unwrap().is_empty());
}

#[test]
fn latest_event_id_asks_for_the_newest_event() {
    let (server, syncthing) = fake(|req| {
        (req.line() == "GET /rest/events").then(|| ok(json!([{ "id": 7, "type": "ConfigSaved" }])))
    });
    assert_eq!(syncthing.latest_event_id().unwrap(), 7);
    let request = server.one("GET /rest/events");
    assert_eq!(
        (request.q("since"), request.q("limit"), request.q("timeout")),
        ("0", "1", "0")
    );
    assert_eq!(request.q("events"), crate::EVENT_TYPES.join(","));

    let (_server, syncthing) = fake(|_| Some(ok(json!([]))));
    assert_eq!(syncthing.latest_event_id().unwrap(), 0);
}

// ----- extras ---------------------------------------------------------------

#[test]
fn ping_health_and_version() {
    let (server, syncthing) = fake(|req| match req.line().as_str() {
        "GET /rest/system/ping" => Some(ok(json!({ "ping": "pong" }))),
        "GET /rest/noauth/health" => Some(ok(json!({ "status": "OK" }))),
        "GET /rest/system/version" => Some(ok(json!({
            "arch": "arm64", "longVersion": "syncthing v2.0.10 \"Hafnium Hornet\"", "os": "darwin", "version": "v2.0.10"
        }))),
        _ => None,
    });
    syncthing.ping().unwrap();
    syncthing.health().unwrap();
    assert_eq!(syncthing.version().unwrap(), "v2.0.10");
    assert_eq!(server.lines().len(), 3);

    let (_server, syncthing) = fake(|_| Some(ok(json!({ "ping": "nope", "status": "down" }))));
    assert!(matches!(syncthing.ping(), Err(Error::Protocol { .. })));
    assert!(matches!(syncthing.health(), Err(Error::Protocol { .. })));
}

#[test]
fn pending_devices_and_folders() {
    let (_server, syncthing) = fake(|req| match req.line().as_str() {
        "GET /rest/cluster/pending/devices" => Some(ok(json!({
            PEER3: { "time": "2026-12-03T10:00:00Z", "name": "new-mac", "address": "192.168.1.9:22000" }
        }))),
        "GET /rest/cluster/pending/folders" => Some(ok(json!({
            "roam-9": { "offeredBy": {
                PEER1: { "time": "2026-12-03T10:00:00Z", "label": "/Users/me/src/x", "receiveEncrypted": false, "remoteEncrypted": false },
                PEER2: { "time": "2026-12-03T10:00:01Z", "label": "/Users/me/src/x" }
            } },
            "odd": {}
        }))),
        _ => None,
    });
    assert_eq!(
        syncthing.pending_devices().unwrap(),
        [PendingDevice {
            id: PEER3.into(),
            name: "new-mac".into(),
            address: "192.168.1.9:22000".into()
        }]
    );
    assert_eq!(
        syncthing.pending_folders().unwrap(),
        [PEER1, PEER2].map(|peer| PendingFolder {
            id: "roam-9".into(),
            label: "/Users/me/src/x".into(),
            offered_by: peer.into(),
        })
    );
}

#[test]
fn reconnect_interval_is_patched_only_when_it_differs() {
    let (server, syncthing) = fake(|req| match req.line().as_str() {
        "GET /rest/config/options" => Some(ok(
            json!({ "reconnectionIntervalS": 60, "listenAddresses": ["default"] }),
        )),
        "PATCH /rest/config/options" => Some(ok(json!({}))),
        _ => None,
    });
    syncthing
        .set_reconnect_interval(Duration::from_secs(60))
        .unwrap();
    assert_eq!(server.lines(), ["GET /rest/config/options"]);
    syncthing
        .set_reconnect_interval(Duration::from_secs(10))
        .unwrap();
    assert_eq!(
        server.one("PATCH /rest/config/options").json(),
        json!({ "reconnectionIntervalS": 10 })
    );
    syncthing
        .set_reconnect_interval(Duration::from_millis(200))
        .unwrap();
    let last = server.requests().pop().unwrap();
    assert_eq!(
        last.json(),
        json!({ "reconnectionIntervalS": 1 }),
        "never below one second"
    );
}

#[test]
fn the_transport_is_usable_as_a_trait_object() {
    let (_server, syncthing) = fake(|_| None);
    let transport: Box<dyn Transport> = Box::new(syncthing);
    assert_eq!(transport.device_id().unwrap(), ME);
}
