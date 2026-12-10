//! Plan and apply: make the transport match the desired state
//! (DESIGN.md §6 "Reconciler").
//!
//! Guarantees:
//!
//! - Only folders roam created are ever removed: their ID starts with
//!   `roam-`. Removing a folder stops syncing; no file is deleted.
//! - Devices are added, never removed or renamed.
//! - A folder whose path is missing is never shared. If the transport can
//!   receive into a new directory (`Transport::can_receive_into_new_dir`)
//!   and the folder is new, the plan creates the empty directory and
//!   reports it as waiting for its first sync. Otherwise the folder is
//!   skipped.
//! - A new folder is added paused, gets its ignore file, and only then
//!   starts, so nothing is sent before the ignores apply. While it is
//!   paused for that, its label ends with [`SETUP_SUFFIX`].
//! - A folder paused by hand stays paused: roam leaves `paused` as it
//!   finds it. The one exception is a folder that still carries the setup
//!   label, which means an earlier apply stopped between "add paused" and
//!   "start"; the next reconcile finishes that setup.
//! - Applying a plan and planning again gives an empty plan.

use crate::desired::{Desired, DesiredFolder, FolderKind, Inputs, ProfileRules, desired};
use crate::error::{Error, Result};
use crate::ignores::render_ignores;
use crate::registry;
use roam_core::transport::{DeviceSpec, FolderSpec, Transport};
use roam_core::{Layout, paths};
use std::fmt;
use std::path::PathBuf;

/// Folder IDs with this prefix were created by roam.
pub const ROAM_ID_PREFIX: &str = "roam-";

/// End of the label of a folder roam added paused and has not started
/// yet. The mark lives in the transport, next to the pause it explains, so
/// it survives a crash and no hand-paused folder can carry it by accident.
pub const SETUP_SUFFIX: &str = " (roam: setting up)";

fn setup_label(spec: &FolderSpec) -> String {
    format!("{}{SETUP_SUFFIX}", spec.label)
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    AddDevice(DeviceSpec),
    /// Create an empty directory to receive a folder into.
    CreateDir(PathBuf),
    /// Add a folder the transport does not have.
    PutFolder(FolderSpec),
    /// Change a folder the transport has.
    UpdateFolder {
        from: FolderSpec,
        to: FolderSpec,
    },
    SetIgnores {
        folder: String,
        lines: Vec<String>,
    },
    /// Stop syncing a folder roam created. Its files stay.
    RemoveFolder {
        id: String,
        path: PathBuf,
    },
}

impl fmt::Display for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Action::AddDevice(d) => write!(f, "add device {} ({})", d.name, d.id),
            Action::CreateDir(p) => write!(f, "create {}", p.display()),
            Action::PutFolder(s) => write!(f, "share {}", s.path.display()),
            Action::UpdateFolder { to, .. } => write!(f, "update {}", to.path.display()),
            Action::SetIgnores { folder, .. } => write!(f, "write ignores for {folder}"),
            Action::RemoveFolder { path, .. } => {
                write!(f, "stop syncing {} (files stay)", path.display())
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkipReason {
    /// The path does not exist here and roam may not create it.
    PathMissing,
    /// Something that is not a directory is at the path.
    NotADirectory,
    /// A folder roam did not create already syncs this path
    /// (`roam adopt` takes it over).
    PathInUse { folder: String },
    /// The transport has this folder ID at another path.
    IdInUse { path: PathBuf },
}

impl fmt::Display for SkipReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SkipReason::PathMissing => write!(f, "the folder does not exist on this machine"),
            SkipReason::NotADirectory => write!(f, "the path is not a folder"),
            SkipReason::PathInUse { folder } => {
                write!(
                    f,
                    "already synced by the folder {folder}, which roam did not create"
                )
            }
            SkipReason::IdInUse { path } => {
                write!(f, "its folder ID is in use for {}", path.display())
            }
        }
    }
}

/// A desired folder the plan leaves alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    pub id: String,
    pub path: PathBuf,
    pub reason: SkipReason,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Plan {
    /// In the order they must run.
    pub actions: Vec<Action>,
    /// Sync roots shared with this machine whose content has not arrived
    /// yet (no `.roam/roam.toml` in them): "waiting for first sync".
    pub waiting_first_sync: Vec<PathBuf>,
    pub skipped: Vec<Skipped>,
    pub warnings: Vec<String>,
}

impl Plan {
    /// Nothing to do.
    pub fn is_empty(&self) -> bool {
        self.actions.is_empty()
    }
}

/// Same folder as far as roam cares: device order does not matter, and
/// this device is never part of the list.
fn normalized(spec: &FolderSpec, own_device: &str) -> FolderSpec {
    let mut out = spec.clone();
    out.devices.retain(|d| d != own_device);
    out.devices.sort();
    out.devices.dedup();
    out
}

/// Diff the desired state against the transport. Reads the transport and
/// checks which paths exist; changes nothing, so this is the dry run.
pub fn plan(desired: &Desired, transport: &dyn Transport) -> Result<Plan> {
    let own = transport.device_id()?;
    let known_devices = transport.devices()?;
    let current = transport.folders()?;
    let mut out = Plan {
        warnings: desired.warnings.clone(),
        ..Plan::default()
    };

    for device in &desired.devices {
        if device.id != own && !known_devices.iter().any(|d| d.id == device.id) {
            out.actions.push(Action::AddDevice(device.clone()));
        }
    }

    for folder in &desired.folders {
        plan_folder(folder, &current, &own, transport, &mut out)?;
    }

    for folder in &current {
        if folder.id.starts_with(ROAM_ID_PREFIX)
            && !desired.folders.iter().any(|f| f.spec.id == folder.id)
        {
            out.actions.push(Action::RemoveFolder {
                id: folder.id.clone(),
                path: folder.path.clone(),
            });
        }
    }
    Ok(out)
}

fn plan_folder(
    folder: &DesiredFolder,
    current: &[FolderSpec],
    own: &str,
    transport: &dyn Transport,
    out: &mut Plan,
) -> Result<()> {
    let mut want = normalized(&folder.spec, own);
    let path = &want.path.clone();
    let id = want.id.clone();
    let skip = |out: &mut Plan, reason| {
        out.skipped.push(Skipped {
            id: id.clone(),
            path: path.clone(),
            reason,
        });
    };
    let is_dir = path.is_dir();
    let occupied = !is_dir && std::fs::symlink_metadata(path).is_ok();
    let arrived = folder.kind != FolderKind::SyncRoot || paths::context_config(path).is_file();

    let Some(have) = current.iter().find(|f| f.id == want.id) else {
        if let Some(other) = current.iter().find(|f| &f.path == path) {
            skip(
                out,
                SkipReason::PathInUse {
                    folder: other.id.clone(),
                },
            );
            return Ok(());
        }
        if occupied {
            skip(out, SkipReason::NotADirectory);
            return Ok(());
        }
        if !is_dir {
            if !transport.can_receive_into_new_dir() {
                skip(out, SkipReason::PathMissing);
                return Ok(());
            }
            out.actions.push(Action::CreateDir(path.clone()));
        }
        if !arrived {
            out.waiting_first_sync.push(path.clone());
        }
        // Paused first, so nothing moves before the ignores are in place.
        let mut paused = want.clone();
        paused.options.paused = true;
        paused.label = setup_label(&want);
        out.actions.push(Action::PutFolder(paused.clone()));
        out.actions.push(Action::SetIgnores {
            folder: want.id.clone(),
            // What is already there is only known once the folder exists;
            // `apply` renders again around the user's patterns.
            lines: render_ignores(&folder.ignores, &[]),
        });
        out.actions.push(Action::UpdateFolder {
            from: paused,
            to: want,
        });
        return Ok(());
    };

    if &have.path != path {
        skip(
            out,
            SkipReason::IdInUse {
                path: have.path.clone(),
            },
        );
        return Ok(());
    }
    if !is_dir {
        // The folder was shared and its directory is gone (deleted, or a
        // disk that is not mounted). Recreating it empty would be wrong,
        // and so would any other change: leave it for the user.
        let reason = if occupied {
            SkipReason::NotADirectory
        } else {
            SkipReason::PathMissing
        };
        skip(out, reason);
        return Ok(());
    }
    if !arrived {
        out.waiting_first_sync.push(path.clone());
    }
    let lines = transport.ignores(&want.id)?;
    let wanted_lines = render_ignores(&folder.ignores, &lines);
    if wanted_lines != lines {
        out.actions.push(Action::SetIgnores {
            folder: want.id.clone(),
            lines: wanted_lines,
        });
    }
    let have = normalized(have, own);
    // Paused by hand stays paused. Paused by an apply that never finished
    // (the setup label is still there) gets started.
    if have.label != setup_label(&want) {
        want.options.paused = have.options.paused;
    }
    if have != want {
        out.actions.push(Action::UpdateFolder {
            from: have,
            to: want,
        });
    }
    Ok(())
}

/// Run a plan. Stops at the first failure; running `plan` and `apply`
/// again picks up where it stopped.
///
/// `desired` is the state the plan was made from. Ignore files are
/// rendered again here, around the patterns the transport holds at this
/// moment, so a pattern the user just added is not lost.
pub fn apply(plan: &Plan, desired: &Desired, transport: &dyn Transport) -> Result<()> {
    for action in &plan.actions {
        run(action, desired, transport).map_err(|source| Error::Apply {
            action: action.to_string(),
            source,
        })?;
    }
    Ok(())
}

fn run(action: &Action, desired: &Desired, transport: &dyn Transport) -> roam_core::Result<()> {
    match action {
        Action::AddDevice(device) => transport.put_device(device),
        Action::CreateDir(path) => {
            std::fs::create_dir_all(path).map_err(|e| roam_core::Error::io(path, e))
        }
        Action::PutFolder(spec) | Action::UpdateFolder { to: spec, .. } => {
            transport.put_folder(spec)
        }
        Action::SetIgnores { folder, lines } => {
            match desired.folders.iter().find(|f| &f.spec.id == folder) {
                Some(wanted) => {
                    let current = transport.ignores(folder)?;
                    transport.set_ignores(folder, &render_ignores(&wanted.ignores, &current))
                }
                None => transport.set_ignores(folder, lines),
            }
        }
        Action::RemoveFolder { id, .. } => {
            if !id.starts_with(ROAM_ID_PREFIX) {
                return Err(roam_core::Error::Other(format!(
                    "refusing to remove {id}: roam did not create it"
                )));
            }
            transport.remove_folder(id)
        }
    }
}

/// What a reconcile computed and, unless it was a dry run, did.
#[derive(Debug, Clone, PartialEq)]
pub struct Reconciled {
    pub desired: Desired,
    pub plan: Plan,
}

/// The whole reconciler: registry, desired state, plan, and apply unless
/// `dry_run`. A dry run writes nothing anywhere; `roam status` and
/// `roam doctor` use it.
pub fn reconcile(
    layout: &Layout,
    profiles: Vec<ProfileRules>,
    default_profiles: Vec<ProfileRules>,
    transport: &dyn Transport,
    dry_run: bool,
) -> Result<Reconciled> {
    if !dry_run {
        let machine = layout.require_machine_name()?;
        registry::sync(layout, &machine)?;
    }
    let inputs = Inputs::load(layout, profiles, default_profiles)?;
    let desired = desired(&inputs)?;
    let plan = plan(&desired, transport)?;
    if !dry_run {
        apply(&plan, &desired, transport)?;
    }
    Ok(Reconciled { desired, plan })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desired::tests::control;
    use crate::fake::FakeTransport;
    use crate::ignores::{USER_BEGIN, USER_END};
    use crate::registry::tests::{layout, make_context};
    use roam_core::config;
    use roam_core::transport::{FolderOptions, folder_id};
    use std::path::Path;

    /// A laptop with one workspace shared with the desktop.
    fn setup(tmp: &Path) -> (Layout, PathBuf, FakeTransport) {
        let l = layout(tmp);
        l.set_machine_name("laptop").unwrap();
        config::save(
            &l.control_config(),
            &control(&[("laptop", "L"), ("desktop", "D")]),
        )
        .unwrap();
        let acme = l.home.join("src/acme");
        make_context(&acme, &["laptop", "desktop"], &["scratch"], 1000);
        registry::register(&l, "laptop", &acme).unwrap();
        (l, acme, FakeTransport::new("L"))
    }

    fn go(l: &Layout, t: &FakeTransport, dry_run: bool) -> Plan {
        reconcile(l, vec![], vec![], t, dry_run).unwrap().plan
    }

    fn foreign(id: &str, path: &Path) -> FolderSpec {
        FolderSpec {
            id: id.to_string(),
            label: "mine".into(),
            path: path.to_path_buf(),
            devices: vec!["X".into()],
            options: FolderOptions::default(),
        }
    }

    #[test]
    fn first_run_applies_and_second_run_is_empty() {
        let tmp = tempfile::tempdir().unwrap();
        let (l, acme, t) = setup(tmp.path());
        let acme_id = folder_id(&acme);
        let ctl_id = folder_id(&l.control_dir);

        let dry = go(&l, &t, true);
        assert!(t.calls().is_empty(), "a dry run changes nothing");
        assert_eq!(dry.actions.len(), 7);
        assert!(
            matches!(&dry.actions[0], Action::AddDevice(d) if d.id == "D" && d.name == "desktop")
        );
        assert!(dry.skipped.is_empty() && dry.waiting_first_sync.is_empty());

        let done = go(&l, &t, false);
        assert_eq!(done, dry);
        assert_eq!(
            t.calls(),
            [
                "put_device D".to_string(),
                format!("put_folder {ctl_id} paused"),
                format!("set_ignores {ctl_id}"),
                format!("put_folder {ctl_id}"),
                format!("put_folder {acme_id} paused"),
                format!("set_ignores {acme_id}"),
                format!("put_folder {acme_id}"),
            ]
        );
        let folder = t.folder(&acme_id).unwrap();
        assert_eq!(folder.devices, ["D"]);
        assert_eq!(folder.label, acme.display().to_string());
        assert!(!folder.options.paused);
        assert!(
            t.ignores(&acme_id)
                .unwrap()
                .contains(&"/scratch".to_string())
        );
        assert!(t.ignores(&ctl_id).unwrap().contains(&"/local".to_string()));

        t.clear_calls();
        assert!(go(&l, &t, false).is_empty());
        assert!(go(&l, &t, true).is_empty());
        assert!(t.calls().is_empty());
    }

    #[test]
    fn changes_become_updates_and_user_patterns_survive() {
        let tmp = tempfile::tempdir().unwrap();
        let (l, acme, t) = setup(tmp.path());
        let acme_id = folder_id(&acme);
        go(&l, &t, false);

        // The user adds a pattern, pauses the folder by hand, and a third
        // machine joins.
        let mut lines = t.ignores(&acme_id).unwrap();
        let begin = lines.iter().position(|l| l == USER_BEGIN).unwrap();
        lines.insert(begin + 1, "*.log".into());
        t.set_ignores(&acme_id, &lines).unwrap();
        let mut paused = t.folder(&acme_id).unwrap();
        paused.options.paused = true;
        t.put_folder(&paused).unwrap();
        config::save(
            &l.control_config(),
            &control(&[("laptop", "L"), ("desktop", "D"), ("mini", "M")]),
        )
        .unwrap();
        crate::edit::share(&l, &acme, "mini").unwrap();
        crate::edit::exclude(&l, &acme, Path::new("tmp")).unwrap();
        t.clear_calls();

        let plan = go(&l, &t, false);
        let kinds: Vec<String> = plan.actions.iter().map(|a| a.to_string()).collect();
        assert_eq!(
            kinds,
            [
                "add device mini (M)".to_string(),
                format!("update {}", l.control_dir.display()),
                format!("write ignores for {acme_id}"),
                format!("update {}", acme.display()),
            ]
        );
        let folder = t.folder(&acme_id).unwrap();
        assert_eq!(folder.devices, ["D", "M"]);
        assert!(folder.options.paused, "paused by hand stays paused");
        let lines = t.ignores(&acme_id).unwrap();
        let begin = lines.iter().position(|l| l == USER_BEGIN).unwrap();
        assert_eq!(lines[begin + 1], "*.log");
        assert_eq!(lines[begin + 2], USER_END);
        assert!(lines.contains(&"/tmp".to_string()));
        assert!(go(&l, &t, false).is_empty());
    }

    /// Folders made before roam managed the watcher delay have Syncthing's
    /// 10 s (60 s for git's renames): the next reconcile sets roam's.
    #[test]
    fn the_watcher_delay_is_brought_to_roams() {
        let tmp = tempfile::tempdir().unwrap();
        let (l, acme, t) = setup(tmp.path());
        let acme_id = folder_id(&acme);
        go(&l, &t, false);
        assert_eq!(
            t.folder(&acme_id).unwrap().options.watch_delay_secs,
            roam_core::transport::WATCH_DELAY_SECS
        );
        let mut old = t.folder(&acme_id).unwrap();
        old.options.watch_delay_secs = 10;
        t.put_folder(&old).unwrap();

        let plan = go(&l, &t, false);
        let kinds: Vec<String> = plan.actions.iter().map(|a| a.to_string()).collect();
        assert_eq!(kinds, [format!("update {}", acme.display())]);
        assert_eq!(t.folder(&acme_id).unwrap().options.watch_delay_secs, 2);
    }

    #[test]
    fn removes_only_folders_roam_created() {
        let tmp = tempfile::tempdir().unwrap();
        let (l, acme, t) = setup(tmp.path());
        let acme_id = folder_id(&acme);
        let photos = l.home.join("photos");
        std::fs::create_dir_all(&photos).unwrap();
        t.put_folder(&foreign("photos-abc", &photos)).unwrap();
        go(&l, &t, false);
        std::fs::write(acme.join("notes.md"), "keep me").unwrap();

        crate::edit::unshare(&l, &acme, "desktop").unwrap();
        t.clear_calls();
        let plan = go(&l, &t, false);
        // The control folder still syncs with the desktop. Devices stay.
        assert_eq!(
            plan.actions,
            [Action::RemoveFolder {
                id: acme_id.clone(),
                path: acme.clone()
            }]
        );
        assert!(t.folder(&folder_id(&l.control_dir)).is_some());
        assert!(t.folder(&acme_id).is_none());
        assert_eq!(t.folder("photos-abc").unwrap().devices, ["X"]);
        assert_eq!(t.devices().unwrap().len(), 1);
        assert_eq!(
            std::fs::read_to_string(acme.join("notes.md")).unwrap(),
            "keep me"
        );
        assert!(go(&l, &t, false).is_empty());

        // `apply` itself refuses a hand-made plan that targets another folder.
        let evil = Plan {
            actions: vec![Action::RemoveFolder {
                id: "photos-abc".into(),
                path: photos,
            }],
            ..Plan::default()
        };
        assert!(matches!(
            apply(&evil, &Desired::default(), &t),
            Err(Error::Apply { .. })
        ));
        assert!(t.folder("photos-abc").is_some());
    }

    #[test]
    fn an_ignore_file_from_an_older_template_is_rewritten() {
        let tmp = tempfile::tempdir().unwrap();
        let (l, acme, t) = setup(tmp.path());
        let acme_id = folder_id(&acme);
        go(&l, &t, false);
        // What an earlier roam wrote: no conflict-copy rule, and a user
        // pattern that must survive the rewrite.
        let mut old = t.ignores(&acme_id).unwrap();
        old.retain(|l| l != crate::ignores::CONFLICT_COPIES);
        let begin = old.iter().position(|l| l == USER_BEGIN).unwrap();
        old.insert(begin + 1, "*.log".into());
        t.set_ignores(&acme_id, &old).unwrap();
        t.clear_calls();

        let plan = go(&l, &t, false);
        assert_eq!(plan.actions.len(), 1);
        assert!(
            matches!(&plan.actions[0], Action::SetIgnores { folder, .. } if *folder == acme_id)
        );
        let new = t.ignores(&acme_id).unwrap();
        assert!(new.contains(&crate::ignores::CONFLICT_COPIES.to_string()));
        let begin = new.iter().position(|l| l == USER_BEGIN).unwrap();
        assert_eq!(new[begin + 1], "*.log");
        assert!(go(&l, &t, false).is_empty());
    }

    /// A desktop that has the registry but not the folder yet.
    fn receiver(tmp: &Path) -> (Layout, PathBuf, FakeTransport) {
        let (l, acme, _) = setup(tmp);
        l.set_machine_name("desktop").unwrap();
        std::fs::remove_dir_all(&acme).unwrap();
        (l, acme, FakeTransport::new("D"))
    }

    #[test]
    fn missing_path_is_skipped_when_the_transport_cannot_create_it() {
        let tmp = tempfile::tempdir().unwrap();
        let (l, acme, t) = receiver(tmp.path());
        t.set_can_receive_into_new_dir(false);
        let plan = go(&l, &t, false);
        assert_eq!(
            plan.skipped,
            [Skipped {
                id: folder_id(&acme),
                path: acme.clone(),
                reason: SkipReason::PathMissing
            }]
        );
        assert!(plan.waiting_first_sync.is_empty());
        assert!(!acme.exists());
        assert!(t.folder(&folder_id(&acme)).is_none());
        // The control folder is still set up.
        assert!(t.folder(&folder_id(&l.control_dir)).is_some());
    }

    #[test]
    fn missing_path_is_created_empty_and_waits_for_first_sync() {
        let tmp = tempfile::tempdir().unwrap();
        let (l, acme, t) = receiver(tmp.path());
        let dry = go(&l, &t, true);
        assert!(!acme.exists(), "a dry run creates nothing");
        assert!(dry.actions.contains(&Action::CreateDir(acme.clone())));
        assert_eq!(dry.waiting_first_sync, std::slice::from_ref(&acme));

        go(&l, &t, false);
        assert!(acme.is_dir());
        assert_eq!(std::fs::read_dir(&acme).unwrap().count(), 0);
        assert_eq!(t.folder(&folder_id(&acme)).unwrap().devices, ["L"]);

        // Still waiting until the context file arrives, with nothing to do.
        let again = go(&l, &t, false);
        assert!(again.is_empty());
        assert_eq!(again.waiting_first_sync, std::slice::from_ref(&acme));
        make_context(&acme, &["laptop", "desktop"], &["scratch"], 1000);
        let arrived = go(&l, &t, false);
        assert!(arrived.waiting_first_sync.is_empty());
        // The excludes are known now.
        assert_eq!(arrived.actions.len(), 1);
        assert!(matches!(&arrived.actions[0], Action::SetIgnores { .. }));
    }

    #[test]
    fn a_shared_folder_whose_directory_vanished_is_left_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let (l, acme, t) = setup(tmp.path());
        go(&l, &t, false);
        std::fs::rename(&acme, l.home.join("moved")).unwrap();
        t.clear_calls();
        let plan = go(&l, &t, false);
        assert!(plan.is_empty());
        assert_eq!(plan.skipped[0].reason, SkipReason::PathMissing);
        assert!(!acme.exists());
        assert!(t.folder(&folder_id(&acme)).is_some(), "not removed either");

        std::fs::write(&acme, "a file").unwrap();
        assert_eq!(
            go(&l, &t, true).skipped[0].reason,
            SkipReason::NotADirectory
        );
    }

    #[test]
    fn a_path_another_folder_syncs_is_not_taken_over() {
        let tmp = tempfile::tempdir().unwrap();
        let (l, acme, t) = setup(tmp.path());
        t.put_folder(&foreign("acme-by-hand", &acme)).unwrap();
        let plan = go(&l, &t, false);
        assert_eq!(
            plan.skipped[0].reason,
            SkipReason::PathInUse {
                folder: "acme-by-hand".into()
            }
        );
        assert!(t.folder(&folder_id(&acme)).is_none());
        assert_eq!(t.folder("acme-by-hand").unwrap().devices, ["X"]);
    }

    #[test]
    fn an_existing_ignore_file_is_kept_when_a_folder_is_added() {
        let tmp = tempfile::tempdir().unwrap();
        let (l, acme, _) = setup(tmp.path());
        /// A transport whose new folders already have an ignore file on
        /// disk, as Syncthing does when `.stignore` exists.
        struct WithStignore(FakeTransport);
        impl Transport for WithStignore {
            fn put_folder(&self, folder: &FolderSpec) -> roam_core::Result<()> {
                let fresh = self.0.folder(&folder.id).is_none();
                self.0.put_folder(folder)?;
                if fresh {
                    self.0.set_ignores(&folder.id, &["*.bak".to_string()])?;
                }
                Ok(())
            }
            fn device_id(&self) -> roam_core::Result<String> {
                self.0.device_id()
            }
            fn folders(&self) -> roam_core::Result<Vec<FolderSpec>> {
                self.0.folders()
            }
            fn remove_folder(&self, id: &str) -> roam_core::Result<()> {
                self.0.remove_folder(id)
            }
            fn devices(&self) -> roam_core::Result<Vec<DeviceSpec>> {
                self.0.devices()
            }
            fn put_device(&self, d: &DeviceSpec) -> roam_core::Result<()> {
                self.0.put_device(d)
            }
            fn pause_device(&self, id: &str) -> roam_core::Result<()> {
                self.0.pause_device(id)
            }
            fn resume_device(&self, id: &str) -> roam_core::Result<()> {
                self.0.resume_device(id)
            }
            fn connections(&self) -> roam_core::Result<Vec<roam_core::transport::Connection>> {
                self.0.connections()
            }
            fn ignores(&self, f: &str) -> roam_core::Result<Vec<String>> {
                self.0.ignores(f)
            }
            fn set_ignores(&self, f: &str, l: &[String]) -> roam_core::Result<()> {
                self.0.set_ignores(f, l)
            }
            fn status(&self, f: &str) -> roam_core::Result<roam_core::transport::FolderStatus> {
                self.0.status(f)
            }
            fn completion(
                &self,
                f: &str,
                d: &str,
            ) -> roam_core::Result<roam_core::transport::Completion> {
                self.0.completion(f, d)
            }
            fn file_info(
                &self,
                f: &str,
                p: &str,
            ) -> roam_core::Result<Option<roam_core::transport::FileInfo>> {
                self.0.file_info(f, p)
            }
            fn rescan(&self, f: &str) -> roam_core::Result<()> {
                self.0.rescan(f)
            }
            fn events(
                &self,
                s: u64,
                t: std::time::Duration,
            ) -> roam_core::Result<Vec<roam_core::transport::Event>> {
                self.0.events(s, t)
            }
        }
        let t = WithStignore(FakeTransport::new("L"));
        reconcile(&l, vec![], vec![], &t, false).unwrap();
        let lines = t.ignores(&folder_id(&acme)).unwrap();
        let begin = lines.iter().position(|l| l == USER_BEGIN).unwrap();
        assert_eq!(lines[begin + 1], "*.bak");
        assert!(
            reconcile(&l, vec![], vec![], &t, false)
                .unwrap()
                .plan
                .is_empty()
        );
    }

    #[test]
    fn a_failure_stops_the_plan_and_the_next_run_finishes_it() {
        let tmp = tempfile::tempdir().unwrap();
        let (l, acme, t) = setup(tmp.path());
        t.fail_on("set_ignores", "boom");
        let err = reconcile(&l, vec![], vec![], &t, false).unwrap_err();
        assert!(matches!(&err, Error::Apply { action, .. } if action.starts_with("write ignores")));
        // The folder was added paused and never started without ignores.
        let ctl = t.folder(&folder_id(&l.control_dir)).unwrap();
        assert!(ctl.options.paused && ctl.label.ends_with(SETUP_SUFFIX));
        assert!(t.folder(&folder_id(&acme)).is_none());

        t.fail_clear();
        go(&l, &t, false);
        let ctl = t.folder(&folder_id(&l.control_dir)).unwrap();
        assert!(!ctl.options.paused);
        assert_eq!(ctl.label, l.control_dir.display().to_string());
        assert!(!t.folder(&folder_id(&acme)).unwrap().options.paused);
        assert!(go(&l, &t, false).is_empty());
    }

    #[test]
    fn needs_a_machine_name_and_a_known_machine() {
        let tmp = tempfile::tempdir().unwrap();
        let l = layout(tmp.path());
        let t = FakeTransport::new("L");
        assert!(matches!(
            reconcile(&l, vec![], vec![], &t, true),
            Err(Error::Core(roam_core::Error::MachineNameUnset))
        ));
        l.set_machine_name("laptop").unwrap();
        // Not in the control config: refuse instead of unsharing everything.
        t.put_folder(&foreign("roam-0000000000000000", &l.home))
            .unwrap();
        assert!(matches!(
            reconcile(&l, vec![], vec![], &t, false),
            Err(Error::UnknownMachine { .. })
        ));
        assert!(t.folder("roam-0000000000000000").is_some());
    }
}
