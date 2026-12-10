//! `Syncthing`: the `Transport` implementation and the extras around it.

use crate::client::{Client, Method, encode};
use crate::discovery::{self, Os};
use crate::error::{Error, Result};
use crate::time::parse_rfc3339;
use roam_core::transport::{
    Completion, Connection, DeviceSpec, Event, EventKind, FileInfo, FolderOptions, FolderSpec,
    FolderStatus, Transport,
};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

/// The event types `events` subscribes to. Syncthing's default subscription
/// leaves out `LocalChangeDetected` and `RemoteChangeDetected`, so the list
/// is explicit. Types roam does not interpret arrive as `EventKind::Other`.
/// Chatty types (`ItemStarted`, `DownloadProgress`, index updates) are left
/// out on purpose.
pub const EVENT_TYPES: &[&str] = &[
    "DeviceConnected",
    "DeviceDisconnected",
    "ItemFinished",
    "LocalChangeDetected",
    "RemoteChangeDetected",
    "FolderCompletion",
    "StateChanged",
    "FolderSummary",
    "FolderErrors",
    "FolderPaused",
    "FolderResumed",
    "DevicePaused",
    "DeviceResumed",
    "ConfigSaved",
    "PendingDevicesChanged",
    "PendingFoldersChanged",
    "StartupComplete",
];

/// A device that tried to connect but is not in the config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingDevice {
    pub id: String,
    /// The name the device gives itself.
    pub name: String,
    pub address: String,
}

/// A folder a peer offers that this machine does not have (or does not
/// share with that peer).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingFolder {
    pub id: String,
    pub label: String,
    /// Device ID of the peer offering it.
    pub offered_by: String,
}

/// What `/rest/system/status` says about this instance. It can't change
/// while Syncthing runs, so it is fetched once.
#[derive(Debug, Clone)]
struct Me {
    id: String,
    /// What `~` means in Syncthing's folder paths.
    tilde: String,
}

/// A running Syncthing, reached over its REST API.
pub struct Syncthing {
    http: Client,
    me: Mutex<Option<Me>>,
}

impl std::fmt::Debug for Syncthing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The API key stays out of logs.
        f.debug_struct("Syncthing")
            .field("url", &self.http.base)
            .finish_non_exhaustive()
    }
}

impl Syncthing {
    /// Attach to the Syncthing at `url` (for example
    /// `http://127.0.0.1:8384`) with its API key. Makes no request.
    pub fn new(url: &str, api_key: &str) -> Result<Syncthing> {
        let url = url.trim().trim_end_matches('/');
        if url.starts_with("https://") {
            return Err(discovery::https_unsupported());
        }
        let valid = url
            .strip_prefix("http://")
            .is_some_and(|host| !host.is_empty() && !host.contains(['/', '?', '#', ' ']));
        if !valid {
            return Err(Error::Invalid(format!(
                "Syncthing URL must look like http://127.0.0.1:8384, got {url:?}"
            )));
        }
        let api_key = api_key.trim();
        if api_key.is_empty() || api_key.contains(['\r', '\n']) {
            return Err(Error::Invalid(
                "the Syncthing API key is empty or malformed".into(),
            ));
        }
        Ok(Syncthing {
            http: Client::new(url.to_string(), api_key.to_string()),
            me: Mutex::new(None),
        })
    }

    /// Attach to this machine's Syncthing: read the GUI address and API
    /// key from its `config.xml`. `ROAM_SYNCTHING_CONFIG`,
    /// `ROAM_SYNCTHING_URL` and `ROAM_SYNCTHING_API_KEY` override the
    /// search (see [`discovery`]). Makes no request.
    pub fn discover() -> Result<Syncthing> {
        Self::discover_with(Os::current(), &|name| std::env::var_os(name))
    }

    /// `discover` with an explicit environment, for tests and callers that
    /// must not read the process environment.
    pub fn discover_with(
        os: Os,
        env: &dyn Fn(&str) -> Option<std::ffi::OsString>,
    ) -> Result<Syncthing> {
        let endpoint = discovery::discover_with(os, env)?;
        Self::new(&endpoint.url, &endpoint.api_key)
    }

    /// Attach using one specific `config.xml`.
    pub fn from_config_file(path: &Path) -> Result<Syncthing> {
        let gui = discovery::read_config(path)?;
        let config_err = |message: &str| Error::Config {
            path: path.to_path_buf(),
            message: message.to_string(),
        };
        if !gui.enabled {
            return Err(config_err(
                "the Syncthing GUI and REST API are disabled (<gui enabled=\"false\">)",
            ));
        }
        if gui.api_key.is_empty() {
            return Err(config_err("no <apikey> in the <gui> element"));
        }
        Self::new(&discovery::base_url(&gui)?, &gui.api_key)
    }

    /// The REST base URL in use.
    pub fn url(&self) -> &str {
        &self.http.base
    }

    // ----- extras outside the trait --------------------------------------

    /// Is something answering as Syncthing at the address? Needs no valid
    /// key (`/rest/noauth/health`).
    pub fn health(&self) -> Result<()> {
        let path = "/rest/noauth/health";
        let answer = self.http.get(path, &[])?;
        match answer.get("status").and_then(Value::as_str) {
            Some("OK") => Ok(()),
            _ => Err(Error::protocol(
                path,
                format!("expected status OK, got {answer}"),
            )),
        }
    }

    /// Is Syncthing running, and does it accept the API key?
    pub fn ping(&self) -> Result<()> {
        let path = "/rest/system/ping";
        let answer = self.http.get(path, &[])?;
        match answer.get("ping").and_then(Value::as_str) {
            Some("pong") => Ok(()),
            _ => Err(Error::protocol(
                path,
                format!("expected pong, got {answer}"),
            )),
        }
    }

    /// Syncthing's version, such as `v2.0.10`.
    pub fn version(&self) -> Result<String> {
        let path = "/rest/system/version";
        let answer = self.http.get(path, &[])?;
        answer
            .get("version")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| Error::protocol(path, "no version field"))
    }

    /// Devices that tried to connect and are not in the config, by ID.
    pub fn pending_devices(&self) -> Result<Vec<PendingDevice>> {
        let path = "/rest/cluster/pending/devices";
        let answer = self.http.get(path, &[])?;
        let devices = object(path, &answer)?;
        Ok(devices
            .iter()
            .map(|(id, info)| PendingDevice {
                id: id.clone(),
                name: text(info, "name"),
                address: text(info, "address"),
            })
            .collect())
    }

    /// Folders offered by peers, one entry per folder and offering peer.
    pub fn pending_folders(&self) -> Result<Vec<PendingFolder>> {
        let path = "/rest/cluster/pending/folders";
        let answer = self.http.get(path, &[])?;
        let mut out = Vec::new();
        for (id, info) in object(path, &answer)? {
            let Some(offers) = info.get("offeredBy").and_then(Value::as_object) else {
                continue;
            };
            for (device, offer) in offers {
                out.push(PendingFolder {
                    id: id.clone(),
                    label: text(offer, "label"),
                    offered_by: device.clone(),
                });
            }
        }
        Ok(out)
    }

    /// Set how often Syncthing retries disconnected peers
    /// (`options.reconnectionIntervalS`; Syncthing's default is 60 s).
    /// Whole seconds, at least one. Writes only if the value differs.
    pub fn set_reconnect_interval(&self, interval: Duration) -> Result<()> {
        let path = "/rest/config/options";
        let seconds = interval.as_secs().max(1);
        let options = self.http.get(path, &[])?;
        if options.get("reconnectionIntervalS").and_then(Value::as_u64) == Some(seconds) {
            return Ok(());
        }
        let patch = json!({ "reconnectionIntervalS": seconds });
        self.http
            .write(Method::Patch, path, &[], Some(&patch), false)?;
        Ok(())
    }

    /// The ID of the newest event in roam's subscription, 0 if there is
    /// none yet. `events` uses the same call to notice a restarted
    /// Syncthing.
    ///
    /// Relies on `limit=1` returning the newest buffered event and on
    /// `timeout=0` returning at once (checked against Syncthing 2.1.6).
    pub fn latest_event_id(&self) -> Result<u64> {
        Ok(self.newest_event()?.map_or(0, |event| event.id))
    }

    fn newest_event(&self) -> Result<Option<Event>> {
        let path = "/rest/events";
        let types = EVENT_TYPES.join(",");
        let query = [
            ("events", types.as_str()),
            ("since", "0"),
            ("limit", "1"),
            ("timeout", "0"),
        ];
        let answer = self.http.get(path, &query)?;
        Ok(array(path, &answer)?
            .iter()
            .filter_map(event)
            .max_by_key(|event| event.id))
    }

    // ----- helpers -------------------------------------------------------

    fn me(&self) -> Result<Me> {
        if let Ok(cached) = self.me.lock()
            && let Some(me) = cached.as_ref()
        {
            return Ok(me.clone());
        }
        let path = "/rest/system/status";
        let status = self.http.get(path, &[])?;
        let id = text(&status, "myID");
        if id.is_empty() {
            return Err(Error::protocol(path, "no myID field"));
        }
        let me = Me {
            id,
            tilde: text(&status, "tilde"),
        };
        if let Ok(mut cached) = self.me.lock() {
            *cached = Some(me.clone());
        }
        Ok(me)
    }

    /// The template Syncthing uses for new folders or devices, so entries
    /// roam adds get the user's defaults. `kind` is `folder` or `device`.
    fn defaults(&self, kind: &str) -> Result<Value> {
        let template = self
            .http
            .get_opt(&format!("/rest/config/defaults/{kind}"), &[])?;
        Ok(template
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({})))
    }

    fn set_paused(&self, device: &str, paused: bool) -> Result<()> {
        let path = if paused {
            "/rest/system/pause"
        } else {
            "/rest/system/resume"
        };
        self.http
            .write(Method::Post, path, &[("device", device)], None, false)?;
        Ok(())
    }
}

/// How long a rescan request waits for Syncthing's answer.
pub(crate) const SCAN_START: Duration = Duration::from_secs(1);

impl Syncthing {
    /// `POST /rest/db/scan`. Syncthing answers only when the scan is over,
    /// which took 53 s for a large folder on a real machine, past every
    /// caller's budget (`roam status`, the handoff before sleep). A refused
    /// request (unknown folder) is answered at once; a scan still running
    /// after [`SCAN_START`] has started, and callers wait for the folder to
    /// be idle themselves.
    fn start_scan(&self, query: &[(&str, &str)]) -> roam_core::Result<()> {
        let path = "/rest/db/scan";
        match self.http.send(Method::Post, path, query, None, SCAN_START) {
            Err(Error::Timeout { .. }) => Ok(()),
            Err(e) => Err(e.into()),
            Ok(reply) if (200..300).contains(&reply.status) => Ok(()),
            Ok(reply) => Err(Client::api_error(Method::Post, path, &reply).into()),
        }
    }
}

impl Transport for Syncthing {
    fn device_id(&self) -> roam_core::Result<String> {
        Ok(self.me()?.id)
    }

    fn version(&self) -> roam_core::Result<Option<String>> {
        Ok(Some(Syncthing::version(self)?))
    }

    fn folders(&self) -> roam_core::Result<Vec<FolderSpec>> {
        let me = self.me()?;
        let path = "/rest/config/folders";
        let answer = self.http.get(path, &[])?;
        Ok(array(path, &answer)?
            .iter()
            .map(|folder| folder_spec(folder, &me))
            .collect())
    }

    /// Read-modify-write: fields roam does not manage keep their values,
    /// and nothing is written when the folder already matches (a config
    /// write restarts the folder). A new folder starts from Syncthing's
    /// folder defaults.
    ///
    /// A different path for an existing folder ID is an error: roam does
    /// not move folders.
    ///
    /// `trashcan_days: None` turns trash-can versioning off but leaves
    /// another versioning type the user chose alone. `oldest_first: false`
    /// only changes the pull order if it was `oldestFirst`.
    fn put_folder(&self, folder: &FolderSpec) -> roam_core::Result<()> {
        if folder.id.is_empty() {
            return Err(Error::Invalid("folder ID is empty".into()).into());
        }
        let me = self.me()?;
        let path = format!("/rest/config/folders/{}", encode(&folder.id));
        let existing = self.http.get_opt(&path, &[])?;
        let mut config = match &existing {
            Some(current) => current.clone(),
            None => self.defaults("folder")?,
        };
        apply_folder(&mut config, folder, &me, existing.is_none())?;
        match existing {
            Some(current) if current == config => {}
            Some(_) => {
                self.http
                    .write(Method::Put, &path, &[], Some(&config), false)?;
            }
            None => {
                self.http.write(
                    Method::Post,
                    "/rest/config/folders",
                    &[],
                    Some(&config),
                    false,
                )?;
            }
        }
        Ok(())
    }

    /// Removes the config entry only. Syncthing leaves the files, the
    /// `.stfolder` marker and `.stignore` in place. A folder that is
    /// already gone is not an error.
    fn remove_folder(&self, id: &str) -> roam_core::Result<()> {
        let path = format!("/rest/config/folders/{}", encode(id));
        self.http.write(Method::Delete, &path, &[], None, true)?;
        Ok(())
    }

    /// The configured peers. This device is left out, as in
    /// `FolderSpec::devices`.
    fn devices(&self) -> roam_core::Result<Vec<DeviceSpec>> {
        let me = self.me()?;
        let path = "/rest/config/devices";
        let answer = self.http.get(path, &[])?;
        Ok(array(path, &answer)?
            .iter()
            .map(|device| DeviceSpec {
                id: text(device, "deviceID"),
                name: text(device, "name"),
            })
            .filter(|device| !same_device(&device.id, &me.id))
            .collect())
    }

    /// Adds the device, or renames it if the name differs. Every other
    /// field of an existing device is left alone.
    fn put_device(&self, device: &DeviceSpec) -> roam_core::Result<()> {
        if device.id.is_empty() {
            return Err(Error::Invalid("device ID is empty".into()).into());
        }
        let path = format!("/rest/config/devices/{}", encode(&device.id));
        match self.http.get_opt(&path, &[])? {
            Some(current) if text(&current, "name") == device.name => {}
            Some(_) => {
                let patch = json!({ "name": device.name });
                self.http
                    .write(Method::Patch, &path, &[], Some(&patch), false)?;
            }
            None => {
                let mut config = self.defaults("device")?;
                if let Some(fields) = config.as_object_mut() {
                    fields.insert("deviceID".into(), json!(device.id));
                    fields.insert("name".into(), json!(device.name));
                    fields
                        .entry("addresses")
                        .or_insert_with(|| json!(["dynamic"]));
                }
                self.http.write(
                    Method::Post,
                    "/rest/config/devices",
                    &[],
                    Some(&config),
                    false,
                )?;
            }
        }
        Ok(())
    }

    fn pause_device(&self, id: &str) -> roam_core::Result<()> {
        Ok(self.set_paused(id, true)?)
    }

    /// Resuming makes Syncthing dial the device at once, which is how roam
    /// reconnects after wake (§11).
    fn resume_device(&self, id: &str) -> roam_core::Result<()> {
        Ok(self.set_paused(id, false)?)
    }

    /// One entry per configured peer, this device left out. `last_seen`
    /// comes from `/rest/stats/device`.
    fn connections(&self) -> roam_core::Result<Vec<Connection>> {
        let me = self.me()?;
        let path = "/rest/system/connections";
        let answer = self.http.get(path, &[])?;
        let connections = answer
            .get("connections")
            .and_then(Value::as_object)
            .ok_or_else(|| Error::protocol(path, "no connections object"))?;
        // Absent on a Syncthing without the endpoint; then nothing is known.
        let stats = self
            .http
            .get_opt("/rest/stats/device", &[])?
            .unwrap_or(Value::Null);
        Ok(connections
            .iter()
            .filter(|(device, _)| !same_device(device, &me.id))
            .map(|(device, state)| Connection {
                device: device.clone(),
                connected: flag(state, "connected"),
                paused: flag(state, "paused"),
                // A device never seen has Go's zero time or the epoch.
                last_seen: stats
                    .get(device)
                    .and_then(|s| s.get("lastSeen"))
                    .and_then(Value::as_str)
                    .and_then(parse_rfc3339)
                    .filter(|seconds| *seconds > 0),
                last_disconnect: None,
            })
            .collect())
    }

    fn ignores(&self, folder: &str) -> roam_core::Result<Vec<String>> {
        let answer = self.http.get("/rest/db/ignores", &[("folder", folder)])?;
        // `ignore` is null when there is no .stignore.
        Ok(answer
            .get("ignore")
            .and_then(Value::as_array)
            .map(|lines| {
                lines
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default())
    }

    /// Writes `.stignore` through Syncthing, which reloads it and rescans.
    fn set_ignores(&self, folder: &str, lines: &[String]) -> roam_core::Result<()> {
        let body = json!({ "ignore": lines });
        self.http.write(
            Method::Post,
            "/rest/db/ignores",
            &[("folder", folder)],
            Some(&body),
            false,
        )?;
        Ok(())
    }

    fn status(&self, folder: &str) -> roam_core::Result<FolderStatus> {
        let answer = self.http.get("/rest/db/status", &[("folder", folder)])?;
        let need_items = match answer.get("needTotalItems").and_then(Value::as_u64) {
            Some(total) => total,
            None => [
                "needFiles",
                "needDirectories",
                "needSymlinks",
                "needDeletes",
            ]
            .iter()
            .map(|field| count(&answer, field))
            .sum(),
        };
        Ok(FolderStatus {
            need_items,
            need_bytes: count(&answer, "needBytes"),
            state: text(&answer, "state"),
            errors: count(&answer, "errors").max(count(&answer, "pullErrors")),
            error: Some(text(&answer, "error")).filter(|e| !e.is_empty()),
        })
    }

    /// `need_items` counts deletions the peer has not applied yet too
    /// (`needItems + needDeletes`), so 0 means the peer has everything.
    fn completion(&self, folder: &str, device: &str) -> roam_core::Result<Completion> {
        let query = [("folder", folder), ("device", device)];
        let answer = self.http.get("/rest/db/completion", &query)?;
        Ok(Completion {
            percent: answer
                .get("completion")
                .and_then(Value::as_f64)
                .unwrap_or(0.0),
            need_items: count(&answer, "needItems") + count(&answer, "needDeletes"),
            need_bytes: count(&answer, "needBytes"),
        })
    }

    /// The cluster's newest version of the file (Syncthing's "global"
    /// record), which can be ahead of what is on disk here. `None` if
    /// Syncthing has never seen the path.
    fn file_info(&self, folder: &str, path: &str) -> roam_core::Result<Option<FileInfo>> {
        let endpoint = "/rest/db/file";
        let query = [("folder", folder), ("file", path)];
        let Some(answer) = self.http.get_opt(endpoint, &query)? else {
            return Ok(None);
        };
        let record = match answer.get("global") {
            Some(global) if global.is_object() => global,
            _ => match answer.get("local") {
                Some(local) if local.is_object() => local,
                _ => return Ok(None),
            },
        };
        let version: Vec<&str> = record
            .get("version")
            .and_then(Value::as_array)
            .map(|counters| counters.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        if version.is_empty() {
            // An empty record: the file is not in the index.
            return Ok(None);
        }
        let modified = record
            .get("modified")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let modified = parse_rfc3339(modified)
            .ok_or_else(|| Error::protocol(endpoint, format!("bad modified time {modified:?}")))?;
        Ok(Some(FileInfo {
            modified_by: text(record, "modifiedBy"),
            version: version.join(","),
            modified,
            deleted: flag(record, "deleted"),
        }))
    }

    fn rescan(&self, folder: &str) -> roam_core::Result<()> {
        self.start_scan(&[("folder", folder)])
    }

    /// `POST /rest/db/scan?folder=…&sub=…`. A leading `/` is dropped; an
    /// empty `sub` rescans the whole folder.
    fn rescan_sub(&self, folder: &str, sub: &str) -> roam_core::Result<()> {
        let sub = sub.trim_start_matches('/');
        if sub.is_empty() {
            return self.rescan(folder);
        }
        self.start_scan(&[("folder", folder), ("sub", sub)])
    }

    /// Long-polls `/rest/events` for the types in [`EVENT_TYPES`]. The
    /// timeout is rounded up to whole seconds.
    ///
    /// Event IDs restart from 1 when Syncthing restarts, and Syncthing
    /// then stays silent for a `since` it has not reached yet. So after an
    /// empty poll this asks for the newest event; if its ID is below
    /// `since`, that event is returned, which tells the caller to start
    /// again from 0 as the trait asks.
    fn events(&self, since: u64, timeout: Duration) -> roam_core::Result<Vec<Event>> {
        let path = "/rest/events";
        let seconds = timeout.as_secs() + u64::from(timeout.subsec_nanos() > 0);
        let (types, from, wait) = (
            EVENT_TYPES.join(","),
            since.to_string(),
            seconds.to_string(),
        );
        let query = [
            ("events", types.as_str()),
            ("since", from.as_str()),
            ("timeout", wait.as_str()),
        ];
        // Leave Syncthing time to answer its own timeout with `[]`.
        let http_timeout = Duration::from_secs(seconds + 15);
        let answer = self.http.get_with_timeout(path, &query, http_timeout)?;
        let events: Vec<Event> = array(path, &answer)?.iter().filter_map(event).collect();
        if events.is_empty() && since > 0 {
            let newest = self.newest_event()?;
            if newest.as_ref().is_some_and(|e| e.id < since) {
                return Ok(newest.into_iter().collect());
            }
        }
        Ok(events)
    }
}

// ----- JSON mapping -------------------------------------------------------

fn text(value: &Value, field: &str) -> String {
    value
        .get(field)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn flag(value: &Value, field: &str) -> bool {
    value.get(field).and_then(Value::as_bool).unwrap_or(false)
}

fn count(value: &Value, field: &str) -> u64 {
    value.get(field).and_then(Value::as_u64).unwrap_or(0)
}

fn array<'a>(path: &str, value: &'a Value) -> Result<&'a Vec<Value>> {
    value
        .as_array()
        .ok_or_else(|| Error::protocol(path, "expected a JSON array"))
}

fn object<'a>(path: &str, value: &'a Value) -> Result<&'a Map<String, Value>> {
    value
        .as_object()
        .ok_or_else(|| Error::protocol(path, "expected a JSON object"))
}

fn same_device(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// Syncthing stores folder paths as typed, often with a leading `~`.
fn expand_tilde(path: &str, tilde: &str) -> PathBuf {
    if !tilde.is_empty() {
        if path == "~" {
            return PathBuf::from(tilde);
        }
        if let Some(rest) = path.strip_prefix("~/") {
            return Path::new(tilde).join(rest);
        }
    }
    PathBuf::from(path)
}

fn folder_spec(folder: &Value, me: &Me) -> FolderSpec {
    let versioning = folder.get("versioning");
    let trashcan_days = versioning
        .filter(|v| text(v, "type") == "trashcan")
        .map(|v| {
            // Params are strings. 0 means "keep forever".
            v.pointer("/params/cleanoutDays")
                .and_then(|days| {
                    days.as_str()
                        .and_then(|s| s.trim().parse().ok())
                        .or(days.as_u64())
                })
                .and_then(|days| u32::try_from(days).ok())
                .unwrap_or(0)
        });
    FolderSpec {
        id: text(folder, "id"),
        label: text(folder, "label"),
        path: expand_tilde(&text(folder, "path"), &me.tilde),
        devices: folder
            .get("devices")
            .and_then(Value::as_array)
            .map(|devices| {
                devices
                    .iter()
                    .map(|device| text(device, "deviceID"))
                    .filter(|id| !id.is_empty() && !same_device(id, &me.id))
                    .collect()
            })
            .unwrap_or_default(),
        options: FolderOptions {
            trashcan_days,
            oldest_first: text(folder, "order") == "oldestFirst",
            watch: flag(folder, "fsWatcherEnabled"),
            // Syncthing's default when the field is missing.
            watch_delay_secs: folder
                .get("fsWatcherDelayS")
                .and_then(Value::as_f64)
                .filter(|s| s.is_finite() && *s >= 0.0)
                .map_or(10, |s| s.round().min(f64::from(u32::MAX)) as u32),
            paused: flag(folder, "paused"),
        },
    }
}

/// Lay `spec` over a folder config, touching only what roam manages: id,
/// label, path, the device list, trash-can versioning, pull order, the
/// watcher and its delay, and the paused flag.
fn apply_folder(config: &mut Value, spec: &FolderSpec, me: &Me, is_new: bool) -> Result<()> {
    let path = spec.path.to_str().ok_or_else(|| {
        Error::Invalid(format!(
            "folder path is not valid UTF-8: {}",
            spec.path.display()
        ))
    })?;
    let Some(fields) = config.as_object_mut() else {
        return Err(Error::protocol(
            "/rest/config/folders",
            "folder config is not a JSON object",
        ));
    };
    fields.insert("id".into(), json!(spec.id));
    fields.insert("label".into(), json!(spec.label));
    // An existing folder keeps its path as written (often `~/x`). roam
    // never moves a folder: a different path for the same ID is refused.
    match fields.get("path").and_then(Value::as_str) {
        Some(current) if !is_new => {
            let current = expand_tilde(current, &me.tilde);
            if current != spec.path {
                return Err(Error::Invalid(format!(
                    "Syncthing folder {} is at {}, not {}; roam does not move a folder. \
                     Remove it from Syncthing first if the new path is right",
                    spec.id,
                    current.display(),
                    spec.path.display()
                )));
            }
        }
        _ => {
            fields.insert("path".into(), json!(path));
        }
    }

    // Devices: this one plus the peers. Entries that stay keep their other
    // fields (introducedBy, encryptionPassword) and their order.
    let mut wanted: Vec<&str> = vec![&me.id];
    for device in &spec.devices {
        if !wanted.iter().any(|w| same_device(w, device)) {
            wanted.push(device);
        }
    }
    let current = fields
        .get("devices")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let listed = |entries: &[Value], id: &str| {
        entries.iter().any(|e| {
            same_device(
                e.get("deviceID")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
                id,
            )
        })
    };
    let mut devices: Vec<Value> = Vec::new();
    for entry in current {
        let id = text(&entry, "deviceID");
        if wanted.iter().any(|w| same_device(w, &id)) && !listed(&devices, &id) {
            devices.push(entry);
        }
    }
    for id in wanted {
        if !listed(&devices, id) {
            devices.push(json!({ "deviceID": id }));
        }
    }
    fields.insert("devices".into(), Value::Array(devices));

    // Versioning: only the type and cleanoutDays; cleanupIntervalS, fsPath
    // and fsType stay.
    let mut versioning = match fields.remove("versioning") {
        Some(Value::Object(current)) => current,
        _ => Map::new(),
    };
    let is_trashcan = versioning.get("type").and_then(Value::as_str) == Some("trashcan");
    match spec.options.trashcan_days {
        Some(days) => {
            let mut params = match versioning.remove("params") {
                Some(Value::Object(params)) if is_trashcan => params,
                _ => Map::new(),
            };
            params.insert("cleanoutDays".into(), json!(days.to_string()));
            versioning.insert("type".into(), json!("trashcan"));
            versioning.insert("params".into(), Value::Object(params));
        }
        None if is_trashcan => {
            versioning.insert("type".into(), json!(""));
            versioning.insert("params".into(), json!({}));
        }
        None => {}
    }
    fields.insert("versioning".into(), Value::Object(versioning));

    let order = fields.get("order").and_then(Value::as_str);
    if spec.options.oldest_first {
        fields.insert("order".into(), json!("oldestFirst"));
    } else if order.is_none() || order == Some("oldestFirst") {
        fields.insert("order".into(), json!("random"));
    }
    fields.insert("fsWatcherEnabled".into(), json!(spec.options.watch));
    fields.insert(
        "fsWatcherDelayS".into(),
        json!(spec.options.watch_delay_secs),
    );
    fields.insert("paused".into(), json!(spec.options.paused));
    Ok(())
}

fn event(raw: &Value) -> Option<Event> {
    let id = raw.get("id").and_then(Value::as_u64)?;
    let kind = raw.get("type").and_then(Value::as_str)?;
    let null = Value::Null;
    let data = raw.get("data").unwrap_or(&null);
    let kind = match kind {
        "DeviceConnected" => EventKind::DeviceConnected {
            device: text(data, "id"),
        },
        "DeviceDisconnected" => EventKind::DeviceDisconnected {
            device: text(data, "id"),
        },
        "ItemFinished" => EventKind::ItemFinished {
            folder: text(data, "folder"),
            path: text(data, "item"),
            error: data
                .get("error")
                .and_then(Value::as_str)
                .filter(|e| !e.is_empty())
                .map(str::to_string),
        },
        "LocalChangeDetected" => EventKind::LocalChange {
            folder: text(data, "folder"),
            path: text(data, "path"),
        },
        "FolderCompletion" => EventKind::FolderCompletion {
            folder: text(data, "folder"),
            device: text(data, "device"),
            percent: data
                .get("completion")
                .and_then(Value::as_f64)
                .unwrap_or(0.0),
        },
        "StateChanged" => EventKind::FolderState {
            folder: text(data, "folder"),
            from: text(data, "from"),
            to: text(data, "to"),
        },
        other => EventKind::Other(other.to_string()),
    };
    Some(Event { id, kind })
}
