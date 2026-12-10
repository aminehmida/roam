//! Freshness and handoff (DESIGN.md §11).

use crate::error::Result;
use roam_core::ControlConfig;
use roam_core::state::{Handoff, MachineState};
use roam_core::transport::{Completion, Connection, FolderSpec, FolderStatus, Transport};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

/// A peer normally disconnects seconds after it hands off. If it was seen
/// connected later than this after its handoff, it woke up again and the
/// handoff no longer says anything.
pub const HANDOFF_GRACE_SECS: i64 = 120;

/// The states of the §11 table, for one peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Freshness {
    /// Connected, nothing pending either way. `last_handoff` is when the
    /// peer last handed off cleanly to this machine, if it ever did.
    InSync { last_handoff: Option<i64> },
    /// Connected; this machine still needs `files` files.
    Receiving { files: u64 },
    /// Connected; the peer still needs `files` files from this machine.
    Sending { files: u64 },
    /// Connected, nothing known pending, but the transport is still busy
    /// with the folder (scanning, or settling after a change): a change
    /// it has not counted yet may go either way. Found on a real machine:
    /// counted as "1 file from mini", it showed in nearly every `roam
    /// status` of a folder whose scan takes 20 s.
    Checking,
    /// Offline, and it handed everything to this machine at `at`.
    PeerOfflineClean { at: i64 },
    /// Offline without a handoff; it may have newer work. `at` is when it
    /// was last seen, if known.
    PeerOfflineNoHandoff { at: Option<i64> },
}

impl Freshness {
    /// True for the states that deserve a warning.
    pub fn is_warning(&self) -> bool {
        matches!(self, Freshness::PeerOfflineNoHandoff { .. })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerFreshness {
    /// The peer's machine name.
    pub machine: String,
    pub state: Freshness,
}

fn files(n: u64) -> String {
    if n == 1 {
        "1 file".to_string()
    } else {
        format!("{n} files")
    }
}

impl PeerFreshness {
    /// The line `roam status` shows. `time` formats a Unix time for the
    /// user, normally as local `HH:MM`.
    pub fn display(&self, time: &dyn Fn(i64) -> String) -> String {
        let peer = &self.machine;
        match &self.state {
            Freshness::InSync {
                last_handoff: Some(at),
            } => {
                format!(
                    "✓ in sync with {peer} (it handed off cleanly at {})",
                    time(*at)
                )
            }
            Freshness::InSync { last_handoff: None } => format!("✓ in sync with {peer}"),
            Freshness::Receiving { files: n } => format!("⇣ {} from {peer}", files(*n)),
            Freshness::Sending { files: n } => format!("⇡ {} to {peer}", files(*n)),
            Freshness::Checking => format!("⟳ checking for changes with {peer}"),
            Freshness::PeerOfflineClean { at } => {
                format!("✓ {peer} handed off at {}", time(*at))
            }
            Freshness::PeerOfflineNoHandoff { at: Some(at) } => format!(
                "⚠ {peer} disconnected at {} without a handoff. It may have newer work.",
                time(*at)
            ),
            Freshness::PeerOfflineNoHandoff { at: None } => {
                format!("⚠ {peer} is offline without a handoff. It may have newer work.")
            }
        }
    }
}

/// `HH:MM` in UTC, for tests and logs. The CLI passes a local-time
/// formatter to [`PeerFreshness::display`] instead.
pub fn hhmm_utc(at: i64) -> String {
    let minutes = at.div_euclid(60);
    format!(
        "{:02}:{:02}",
        minutes.div_euclid(60).rem_euclid(24),
        minutes.rem_euclid(60)
    )
}

/// One folder as the transport sees it right now.
#[derive(Debug, Clone, PartialEq)]
pub struct FolderSync {
    pub id: String,
    /// Device IDs the folder is shared with.
    pub devices: Vec<String>,
    /// What this machine still needs.
    pub status: FolderStatus,
    /// Device ID → what that peer has.
    pub completion: BTreeMap<String, Completion>,
}

/// Transport data for a set of folders: one folder for `roam status` in a
/// context, all of them for the status line.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Snapshot {
    pub connections: Vec<Connection>,
    pub folders: Vec<FolderSync>,
}

impl Snapshot {
    /// Ask the transport about `folders`.
    pub fn take(transport: &dyn Transport, folders: &[FolderSpec]) -> Result<Snapshot> {
        let connections = transport.connections()?;
        let mut out = Vec::new();
        for folder in folders {
            let mut completion = BTreeMap::new();
            for device in &folder.devices {
                completion.insert(device.clone(), transport.completion(&folder.id, device)?);
            }
            out.push(FolderSync {
                id: folder.id.clone(),
                devices: folder.devices.clone(),
                status: transport.status(&folder.id)?,
                completion,
            });
        }
        Ok(Snapshot {
            connections,
            folders: out,
        })
    }

    fn connected(&self, device: &str) -> bool {
        self.connections
            .iter()
            .any(|c| c.device == device && c.connected)
    }
}

/// The freshness of every peer that shares a folder of the snapshot, by
/// machine name. Pure.
///
/// - `me`: this machine's name; `control` maps machines to devices.
/// - `own_state`: this machine's state file, for when each peer was last
///   seen connected if the transport's `Connection::last_seen` is unknown.
/// - `peer_states`: the peers' state files, by machine name, for their
///   handoff records.
///
/// For a connected peer, receiving comes before sending: being behind is
/// what the user must know first. A file this machine needs is counted for
/// every connected peer of its folder, since the transport does not say
/// which peer will send it.
///
/// An offline peer handed off cleanly when its state file records a
/// handoff that names this machine, lists nothing still pending for this
/// machine, and it was not seen connected again later than
/// [`HANDOFF_GRACE_SECS`] after the handoff.
pub fn freshness(
    me: &str,
    control: &ControlConfig,
    snapshot: &Snapshot,
    own_state: Option<&MachineState>,
    peer_states: &BTreeMap<String, MachineState>,
) -> Vec<PeerFreshness> {
    let folder_ids: BTreeSet<&str> = snapshot.folders.iter().map(|f| f.id.as_str()).collect();
    let mut out = Vec::new();
    for (machine, entry) in &control.machines {
        if machine == me {
            continue;
        }
        let device = entry.syncthing.as_str();
        let shared: Vec<&FolderSync> = snapshot
            .folders
            .iter()
            .filter(|f| f.devices.iter().any(|d| d == device))
            .collect();
        if shared.is_empty() {
            continue;
        }
        let peer_state = peer_states.get(machine);
        let handoff_to_me = peer_state
            .and_then(|s| s.handoff.as_ref())
            .filter(|h| h.peers.iter().any(|p| p == me));

        let state = if snapshot.connected(device) {
            let receiving: u64 = shared.iter().map(|f| f.status.need_items).sum();
            let sending: u64 = shared
                .iter()
                .filter_map(|f| f.completion.get(device))
                .map(|c| c.need_items)
                .sum();
            if receiving > 0 {
                Freshness::Receiving { files: receiving }
            } else if sending > 0 {
                Freshness::Sending { files: sending }
            } else if shared.iter().any(|f| f.status.state != "idle") {
                Freshness::Checking
            } else {
                // The handoff speaks for the last time the peer went away
                // only: not once it has dropped off again without one.
                let last_disconnect = snapshot
                    .connections
                    .iter()
                    .find(|c| c.device == device)
                    .and_then(|c| c.last_disconnect);
                let covered = |h: &&Handoff| {
                    last_disconnect
                        .is_none_or(|gone| gone <= h.at.saturating_add(HANDOFF_GRACE_SECS))
                };
                Freshness::InSync {
                    last_handoff: handoff_to_me.filter(covered).map(|h| h.at),
                }
            }
        } else {
            // The transport's own record first; the daemon's notes in this
            // machine's state file when the transport has none.
            let last_seen = snapshot
                .connections
                .iter()
                .find(|c| c.device == device)
                .and_then(|c| c.last_seen)
                .or_else(|| {
                    own_state.and_then(|own| {
                        own.folders
                            .iter()
                            .filter(|(id, _)| folder_ids.contains(id.as_str()))
                            .filter_map(|(_, f)| f.peers.get(machine)?.last_seen)
                            .max()
                    })
                });
            // What the peer itself said it still had to send here.
            let pending: u64 = peer_state.map_or(0, |s| {
                s.folders
                    .iter()
                    .filter(|(id, _)| folder_ids.contains(id.as_str()))
                    .filter_map(|(_, f)| f.peers.get(me))
                    .map(|p| p.need_items)
                    .sum()
            });
            match handoff_to_me {
                Some(h)
                    if pending == 0
                        && last_seen
                            .is_none_or(|seen| seen <= h.at.saturating_add(HANDOFF_GRACE_SECS)) =>
                {
                    Freshness::PeerOfflineClean { at: h.at }
                }
                _ => Freshness::PeerOfflineNoHandoff {
                    at: last_seen.or(peer_state.map(|s| s.updated)),
                },
            }
        };
        out.push(PeerFreshness {
            machine: machine.clone(),
            state,
        });
    }
    out
}

/// What [`handoff`] found.
#[derive(Debug, Clone, PartialEq)]
pub struct HandoffReport {
    /// The record to store in this machine's state file: every connected
    /// peer has everything. `None` when the timeout passed first, or when
    /// no peer was connected, so nobody confirmed anything; keep the
    /// previous record then.
    pub handoff: Option<Handoff>,
    /// Machine name → files it still needs, for the peers that were
    /// connected and not complete at the last check.
    pub pending: BTreeMap<String, u64>,
    /// Seconds from start to the last check.
    pub waited_secs: i64,
    /// (folder ID, machine) → the most files that peer needed at any check:
    /// what the handoff sent, including changes the rescan only just found.
    pub peak: BTreeMap<(String, String), u64>,
    /// IDs of the folders still scanning when the timeout passed: a peer
    /// was there, but what the scan finds could not be confirmed yet.
    pub scanning: Vec<String>,
}

struct Check {
    confirmed: Vec<String>,
    pending: BTreeMap<String, u64>,
    /// (folder ID, machine) → files needed, connected peers only.
    needs: BTreeMap<(String, String), u64>,
    /// IDs of the folders still scanning.
    scanning: Vec<String>,
}

fn check(
    transport: &dyn Transport,
    devices: &BTreeMap<&str, &str>,
    folders: &[FolderSpec],
) -> Result<Check> {
    let connected: BTreeSet<String> = transport
        .connections()?
        .into_iter()
        .filter(|c| c.connected)
        .map(|c| c.device)
        .collect();
    let mut confirmed = BTreeSet::new();
    let mut pending = BTreeMap::new();
    let mut needs = BTreeMap::new();
    let mut scanning = Vec::new();
    for folder in folders {
        // Until the scan is over, completion does not count what the scan
        // is about to find.
        let state = transport.status(&folder.id)?.state;
        if state.starts_with("scan") {
            scanning.push(folder.id.clone());
        }
        for device in &folder.devices {
            let Some(machine) = devices.get(device.as_str()) else {
                continue;
            };
            if !connected.contains(device) {
                continue;
            }
            confirmed.insert(machine.to_string());
            let completion = transport.completion(&folder.id, device)?;
            needs.insert(
                (folder.id.clone(), machine.to_string()),
                completion.need_items,
            );
            if completion.need_items > 0 || completion.percent < 100.0 {
                *pending.entry(machine.to_string()).or_insert(0) += completion.need_items.max(1);
            }
        }
    }
    confirmed.retain(|m| !pending.contains_key(m));
    Ok(Check {
        confirmed: confirmed.into_iter().collect(),
        pending,
        needs,
        scanning,
    })
}

/// Send everything now and wait for the connected peers to have it
/// (`roam handoff`, and the daemon before sleep).
///
/// Rescans `folders`, then checks every `poll` until each connected peer
/// is complete for each folder it shares, or `timeout` has passed.
///
/// - `reason`: stored in the record (`sleep`, `manual`, …).
/// - `now`: seconds since the Unix epoch.
/// - `sleep`: waits; tests pass a function that advances their clock.
///
/// It stores nothing: the caller records `handoff` in the state file.
#[allow(clippy::too_many_arguments)]
pub fn handoff(
    transport: &dyn Transport,
    control: &ControlConfig,
    me: &str,
    folders: &[FolderSpec],
    reason: &str,
    timeout: Duration,
    poll: Duration,
    now: &dyn Fn() -> i64,
    sleep: &dyn Fn(Duration),
) -> Result<HandoffReport> {
    let devices: BTreeMap<&str, &str> = control
        .machines
        .iter()
        .filter(|(name, _)| name.as_str() != me)
        .map(|(name, entry)| (entry.syncthing.as_str(), name.as_str()))
        .collect();
    let start = now();
    let deadline = start.saturating_add(i64::try_from(timeout.as_secs()).unwrap_or(i64::MAX));
    for folder in folders {
        transport.rescan(&folder.id)?;
    }
    let mut peak: BTreeMap<(String, String), u64> = BTreeMap::new();
    loop {
        let found = check(transport, &devices, folders)?;
        for (key, need) in found.needs.iter().filter(|(_, need)| **need > 0) {
            let most = peak.entry(key.clone()).or_insert(0);
            *most = (*most).max(*need);
        }
        let at = now();
        let waited_secs = at.saturating_sub(start);
        let nobody = found.confirmed.is_empty() && found.pending.is_empty();
        if nobody {
            return Ok(HandoffReport {
                handoff: None,
                pending: found.pending,
                waited_secs,
                peak,
                scanning: Vec::new(),
            });
        }
        if found.pending.is_empty() && found.scanning.is_empty() {
            return Ok(HandoffReport {
                handoff: Some(Handoff {
                    at,
                    peers: found.confirmed,
                    reason: reason.to_string(),
                }),
                pending: BTreeMap::new(),
                waited_secs,
                peak,
                scanning: Vec::new(),
            });
        }
        if at >= deadline {
            return Ok(HandoffReport {
                handoff: None,
                pending: found.pending,
                waited_secs,
                peak,
                scanning: found.scanning,
            });
        }
        sleep(poll);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desired::tests::control;
    use crate::fake::FakeTransport;
    use roam_core::state::{FolderState, PeerState};
    use roam_core::transport::FolderOptions;
    use std::cell::Cell;
    use std::path::PathBuf;

    const T1802: i64 = 18 * 3600 + 2 * 60;

    fn folder(id: &str, devices: &[&str]) -> FolderSpec {
        FolderSpec {
            id: id.to_string(),
            label: id.to_string(),
            path: PathBuf::from("/x").join(id),
            devices: devices.iter().map(|d| d.to_string()).collect(),
            options: FolderOptions::default(),
        }
    }

    /// The desktop's view: one folder shared with the laptop.
    fn world() -> (ControlConfig, FakeTransport, Vec<FolderSpec>) {
        let control = control(&[("laptop", "L"), ("desktop", "D"), ("mini", "M")]);
        (control, FakeTransport::new("D"), vec![folder("f", &["L"])])
    }

    fn one(
        control: &ControlConfig,
        t: &FakeTransport,
        folders: &[FolderSpec],
        own: Option<&MachineState>,
        peers: &BTreeMap<String, MachineState>,
    ) -> PeerFreshness {
        let snapshot = Snapshot::take(t, folders).unwrap();
        let mut all = freshness("desktop", control, &snapshot, own, peers);
        assert_eq!(all.len(), 1, "only peers that share a folder are listed");
        all.remove(0)
    }

    fn laptop_state(
        handoff: Option<(i64, &[&str])>,
        pending_for_desktop: u64,
    ) -> BTreeMap<String, MachineState> {
        let mut state = MachineState {
            machine: "laptop".into(),
            updated: T1802 + 5,
            handoff: handoff.map(|(at, peers)| Handoff {
                at,
                peers: peers.iter().map(|p| p.to_string()).collect(),
                reason: "sleep".into(),
            }),
            ..MachineState::default()
        };
        let mut f = FolderState::default();
        f.peers.insert(
            "desktop".into(),
            PeerState {
                percent: 100.0,
                need_items: pending_for_desktop,
                last_seen: None,
                last_disconnect: None,
            },
        );
        state.folders.insert("f".into(), f);
        BTreeMap::from([("laptop".to_string(), state)])
    }

    fn seen_laptop_at(at: i64) -> MachineState {
        let mut own = MachineState {
            machine: "desktop".into(),
            ..MachineState::default()
        };
        let mut f = FolderState::default();
        f.peers.insert(
            "laptop".into(),
            PeerState {
                last_seen: Some(at),
                ..PeerState::default()
            },
        );
        own.folders.insert("f".into(), f);
        own
    }

    #[test]
    fn connected_peer_states_and_their_lines() {
        let (control, t, folders) = world();
        t.set_connected("L", true);
        let peers = laptop_state(Some((T1802, &["desktop"])), 0);

        let s = one(&control, &t, &folders, None, &peers);
        assert_eq!(
            s.state,
            Freshness::InSync {
                last_handoff: Some(T1802)
            }
        );
        assert_eq!(
            s.display(&hhmm_utc),
            "✓ in sync with laptop (it handed off cleanly at 18:02)"
        );
        let s = one(&control, &t, &folders, None, &BTreeMap::new());
        assert_eq!(s.display(&hhmm_utc), "✓ in sync with laptop");

        // Gone right after the handoff (the sleep it was for), then back:
        // still the handoff's story.
        t.set_last_disconnect("L", Some(T1802 + 10));
        let s = one(&control, &t, &folders, None, &peers);
        assert_eq!(
            s.state,
            Freshness::InSync {
                last_handoff: Some(T1802)
            }
        );
        // Dropped off again later without a handoff: that clean handoff
        // no longer describes the last time it went away.
        t.set_last_disconnect("L", Some(T1802 + HANDOFF_GRACE_SECS + 1));
        let s = one(&control, &t, &folders, None, &peers);
        assert_eq!(s.state, Freshness::InSync { last_handoff: None });
        assert_eq!(s.display(&hhmm_utc), "✓ in sync with laptop");
        t.set_last_disconnect("L", None);

        t.set_peer_need("f", "L", 14);
        let s = one(&control, &t, &folders, None, &peers);
        assert_eq!(s.state, Freshness::Sending { files: 14 });
        assert_eq!(s.display(&hhmm_utc), "⇡ 14 files to laptop");

        // Behind and ahead at once: being behind is reported.
        t.set_local_need("f", 32);
        let s = one(&control, &t, &folders, None, &peers);
        assert_eq!(s.state, Freshness::Receiving { files: 32 });
        assert_eq!(s.display(&hhmm_utc), "⇣ 32 files from laptop");
        t.set_local_need("f", 1);
        assert_eq!(
            one(&control, &t, &folders, None, &peers).display(&hhmm_utc),
            "⇣ 1 file from laptop"
        );
    }

    #[test]
    fn offline_peer_after_a_clean_handoff() {
        let (control, t, folders) = world();
        t.set_connected("L", false);
        let peers = laptop_state(Some((T1802, &["desktop"])), 0);
        let own = seen_laptop_at(T1802 + 20);
        let s = one(&control, &t, &folders, Some(&own), &peers);
        assert_eq!(s.state, Freshness::PeerOfflineClean { at: T1802 });
        assert!(!s.state.is_warning());
        assert_eq!(s.display(&hhmm_utc), "✓ laptop handed off at 18:02");
        // Never seen at all still counts: the record is all there is.
        assert_eq!(
            one(&control, &t, &folders, None, &peers).state,
            Freshness::PeerOfflineClean { at: T1802 }
        );
        // The transport's last-seen time is used before the state file's:
        // here it shows the laptop came back an hour after its handoff.
        t.set_last_seen("L", Some(T1802 + 3600));
        assert_eq!(
            one(&control, &t, &folders, Some(&own), &peers).state,
            Freshness::PeerOfflineNoHandoff {
                at: Some(T1802 + 3600)
            }
        );
        t.set_last_seen("L", Some(T1802 + 10));
        assert_eq!(
            one(&control, &t, &folders, None, &peers).state,
            Freshness::PeerOfflineClean { at: T1802 }
        );
    }

    #[test]
    fn offline_peer_without_a_handoff() {
        let (control, t, folders) = world();
        let own = seen_laptop_at(T1802);
        let warn = Freshness::PeerOfflineNoHandoff { at: Some(T1802) };

        // No state file, no record, a record for another machine, a record
        // with files still pending for us.
        for peers in [
            BTreeMap::new(),
            laptop_state(None, 0),
            laptop_state(Some((T1802 - 60, &["mini"])), 0),
            laptop_state(Some((T1802 - 60, &["desktop"])), 3),
        ] {
            let s = one(&control, &t, &folders, Some(&own), &peers);
            assert_eq!(s.state, warn);
            assert!(s.state.is_warning());
            assert_eq!(
                s.display(&hhmm_utc),
                "⚠ laptop disconnected at 18:02 without a handoff. It may have newer work."
            );
        }
        // It handed off, woke up an hour later, and dropped off.
        let peers = laptop_state(Some((T1802 - 3600, &["desktop"])), 0);
        assert_eq!(one(&control, &t, &folders, Some(&own), &peers).state, warn);
        // Without a last-seen time, fall back to its state file, then to
        // nothing.
        let s = one(&control, &t, &folders, None, &laptop_state(None, 0));
        assert_eq!(
            s.state,
            Freshness::PeerOfflineNoHandoff {
                at: Some(T1802 + 5)
            }
        );
        let s = one(&control, &t, &folders, None, &BTreeMap::new());
        assert_eq!(
            s.display(&hhmm_utc),
            "⚠ laptop is offline without a handoff. It may have newer work."
        );
    }

    /// A clock that only moves when the code sleeps.
    struct Clock {
        now: Cell<i64>,
        sleeps: Cell<u32>,
    }

    impl Clock {
        fn new() -> Clock {
            Clock {
                now: Cell::new(1_000),
                sleeps: Cell::new(0),
            }
        }
        fn run(
            &self,
            t: &FakeTransport,
            control: &ControlConfig,
            folders: &[FolderSpec],
            timeout: u64,
        ) -> HandoffReport {
            handoff(
                t,
                control,
                "desktop",
                folders,
                "manual",
                Duration::from_secs(timeout),
                Duration::from_secs(1),
                &|| self.now.get(),
                &|d| {
                    self.now.set(self.now.get() + d.as_secs() as i64);
                    self.sleeps.set(self.sleeps.get() + 1);
                },
            )
            .unwrap()
        }
    }

    #[test]
    fn handoff_waits_until_connected_peers_have_everything() {
        let (control, t, _) = world();
        let folders = vec![folder("f", &["L", "M"]), folder("g", &["L"])];
        t.set_connected("L", true);
        t.set_connected("M", false);
        t.queue_peer_need("f", "L", &[14, 6, 0]);
        // The offline peer is behind; it must not hold the handoff up.
        t.set_peer_need("f", "M", 99);

        let clock = Clock::new();
        let report = clock.run(&t, &control, &folders, 20);
        assert_eq!(
            report.handoff,
            Some(Handoff {
                at: 1_002,
                peers: vec!["laptop".into()],
                reason: "manual".into()
            })
        );
        assert!(report.pending.is_empty());
        assert_eq!((report.waited_secs, clock.sleeps.get()), (2, 2));
        assert_eq!(t.calls(), ["rescan f", "rescan g"]);
        // What was sent: the most the connected peer needed while waiting.
        assert_eq!(
            report.peak,
            BTreeMap::from([(("f".to_string(), "laptop".to_string()), 14)])
        );
    }

    #[test]
    fn handoff_gives_up_after_the_timeout() {
        let (control, t, folders) = world();
        t.set_connected("L", true);
        t.set_peer_need("f", "L", 7);
        let clock = Clock::new();
        let report = clock.run(&t, &control, &folders, 20);
        assert_eq!(report.handoff, None);
        assert_eq!(report.pending, BTreeMap::from([("laptop".to_string(), 7)]));
        assert_eq!((report.waited_secs, clock.sleeps.get()), (20, 20));
    }

    #[test]
    fn handoff_waits_for_the_scan_and_needs_a_peer() {
        let (control, t, folders) = world();
        // Nobody connected: nothing to wait for, nothing confirmed.
        let clock = Clock::new();
        let report = clock.run(&t, &control, &folders, 20);
        assert_eq!((report.handoff, clock.sleeps.get()), (None, 0));
        assert!(report.scanning.is_empty());

        // Still scanning: "complete" is not trusted yet.
        t.set_connected("L", true);
        t.set_status(
            "f",
            FolderStatus {
                need_items: 0,
                need_bytes: 0,
                state: "scanning".into(),
                errors: 0,
                error: None,
            },
        );
        let report = clock.run(&t, &control, &folders, 3);
        assert_eq!(report.handoff, None);
        assert!(report.pending.is_empty());
        assert_eq!(report.scanning, ["f"], "says why nothing was confirmed");
        t.set_local_need("f", 0);
        assert!(clock.run(&t, &control, &folders, 3).handoff.is_some());

        // A transport error is an error, not a clean handoff.
        t.fail_on("completion", "down");
        assert!(
            handoff(
                &t,
                &control,
                "desktop",
                &folders,
                "sleep",
                Duration::ZERO,
                Duration::ZERO,
                &|| 0,
                &|_| {}
            )
            .is_err()
        );
    }
}
