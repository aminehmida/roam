//! The desired state: the devices and folders this machine should have
//! (DESIGN.md §10).

use crate::error::{Error, Result};
use crate::ignores::{IgnoreKind, IgnoreSpec, ProfileIgnore, rel_path};
use crate::registry;
use roam_core::transport::{DeviceSpec, FolderOptions, FolderSpec, folder_id};
use roam_core::{ControlConfig, Layout};
use std::collections::BTreeSet;
use std::path::PathBuf;

/// A profile and what may sync from it. The profiles crate produces these.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileRules {
    /// The tool name, as in `[tools]` and `[defaults]`.
    pub tool: String,
    /// Absolute path of the profile folder.
    pub home: PathBuf,
    /// Allow rules relative to `home`; see
    /// [`ProfileIgnore::rules`](crate::ignores::ProfileIgnore::rules).
    /// Empty means nothing syncs (`sync = false`).
    pub allow: Vec<String>,
}

/// A sync root: the outermost registered context of a tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncRoot {
    pub path: PathBuf,
    /// Machines it lives on. Empty means it is not synced.
    pub machines: Vec<String>,
    /// Paths relative to `path` that stay on each machine: the context's
    /// `exclude` list and those of the contexts nested in it.
    pub exclude: Vec<String>,
}

/// Everything the desired state is computed from.
#[derive(Debug, Clone, PartialEq)]
pub struct Inputs {
    pub layout: Layout,
    /// This machine's name.
    pub machine: String,
    pub control: ControlConfig,
    pub roots: Vec<SyncRoot>,
    /// Profiles inside sync roots and named profiles inside the control
    /// folder. Profiles elsewhere are ignored.
    pub profiles: Vec<ProfileRules>,
    /// Default profiles in `$HOME`. Only those whose tool has
    /// `sync = true` in `[defaults]` become folders.
    pub default_profiles: Vec<ProfileRules>,
    /// Problems found while loading, for `roam doctor`.
    pub warnings: Vec<String>,
}

impl Inputs {
    /// Read the control config, this machine's name and the registry.
    pub fn load(
        layout: &Layout,
        profiles: Vec<ProfileRules>,
        default_profiles: Vec<ProfileRules>,
    ) -> Result<Inputs> {
        let mut warnings = Vec::new();
        let roots = discover(layout, &mut warnings)?;
        Ok(Inputs {
            layout: layout.clone(),
            machine: layout.require_machine_name()?,
            control: layout.load_control()?,
            roots,
            profiles,
            default_profiles,
            warnings,
        })
    }
}

/// The sync roots known to the registry, with the excludes of the contexts
/// nested in them. A registered context is a sync root when no other
/// registered context contains it, which matches
/// `roam_core::context::sync_root`.
pub fn discover(layout: &Layout, warnings: &mut Vec<String>) -> Result<Vec<SyncRoot>> {
    let known = registry::known(layout, warnings)?;
    let mut roots: Vec<SyncRoot> = Vec::new();
    // Entries are sorted by path, so a root comes before what it contains.
    for item in &known {
        let path = &item.entry.path;
        let excludes = item.local.iter().flat_map(|c| c.exclude.iter());
        match roots.iter_mut().find(|r| path.starts_with(&r.path)) {
            Some(root) => {
                let Some(rel) = rel_path(&root.path, path) else {
                    continue;
                };
                root.exclude
                    .extend(excludes.map(|e| format!("{rel}/{}", e.trim_matches('/'))));
            }
            None => roots.push(SyncRoot {
                path: path.clone(),
                machines: item.machines().to_vec(),
                exclude: excludes.cloned().collect(),
            }),
        }
    }
    Ok(roots)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderKind {
    Control,
    SyncRoot,
    DefaultProfile,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DesiredFolder {
    pub kind: FolderKind,
    pub spec: FolderSpec,
    pub ignores: IgnoreSpec,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Desired {
    /// Every other machine of the control config.
    pub devices: Vec<DeviceSpec>,
    /// The control folder first, then sync roots, then default profiles.
    pub folders: Vec<DesiredFolder>,
    pub warnings: Vec<String>,
}

/// Parse `[sync] versioning`: `trashcan:14d`, `trashcan:2w`, or `off`.
/// Returns the days to keep replaced files.
pub fn parse_versioning(text: &str) -> Result<Option<u32>> {
    let bad = || Error::InvalidVersioning(text.to_string());
    let text_lower = text.trim().to_ascii_lowercase();
    if matches!(text_lower.as_str(), "off" | "none") {
        return Ok(None);
    }
    let age = text_lower.strip_prefix("trashcan:").ok_or_else(bad)?;
    let (number, scale) = match age.as_bytes().last() {
        Some(b'd') => (&age[..age.len() - 1], 1),
        Some(b'w') => (&age[..age.len() - 1], 7),
        _ => return Err(bad()),
    };
    let days = number
        .parse::<u32>()
        .ok()
        .and_then(|n| n.checked_mul(scale))
        .filter(|n| *n > 0)
        .ok_or_else(bad)?;
    Ok(Some(days))
}

fn profile_ignores(root: &std::path::Path, profiles: &[ProfileRules]) -> Vec<ProfileIgnore> {
    profiles
        .iter()
        .filter_map(|p| {
            let rel = rel_path(root, &p.home)?;
            // A profile that is the whole folder is a default profile, not
            // a profile inside this one.
            (!rel.is_empty()).then(|| ProfileIgnore {
                rel,
                rules: p.allow.clone(),
            })
        })
        .collect()
}

/// Compute the desired state. Pure: it reads nothing.
///
/// A folder is desired only when it has at least one other machine to sync
/// with; a folder shared with nobody would cost scans and do nothing.
pub fn desired(inputs: &Inputs) -> Result<Desired> {
    let me = &inputs.machine;
    let control = &inputs.control;
    let Some(own) = control.machines.get(me) else {
        // Refuse rather than conclude "no folder is desired" and unshare
        // everything.
        return Err(Error::UnknownMachine {
            machine: me.clone(),
            known: control
                .machines
                .keys()
                .cloned()
                .collect::<Vec<_>>()
                .join(", "),
        });
    };
    let mut warnings = inputs.warnings.clone();
    let options = FolderOptions {
        trashcan_days: parse_versioning(&control.sync.versioning)?,
        ..FolderOptions::default()
    };

    let peers: Vec<(&String, &String)> = control
        .machines
        .iter()
        .filter(|(name, entry)| *name != me && entry.syncthing != own.syncthing)
        .map(|(name, entry)| (name, &entry.syncthing))
        .collect();
    let devices = peers
        .iter()
        .map(|(name, id)| DeviceSpec {
            id: (*id).clone(),
            name: (*name).clone(),
        })
        .collect();
    let all_peer_ids: Vec<String> = sorted(peers.iter().map(|(_, id)| (*id).clone()));

    let folder = |path: &std::path::Path, devices: Vec<String>| FolderSpec {
        id: folder_id(path),
        label: path.display().to_string(),
        path: path.to_path_buf(),
        devices,
        options: options.clone(),
    };
    let mut folders = Vec::new();

    let control_dir = &inputs.layout.control_dir;
    if !all_peer_ids.is_empty() {
        folders.push(DesiredFolder {
            kind: FolderKind::Control,
            spec: folder(control_dir, all_peer_ids.clone()),
            ignores: IgnoreSpec {
                kind: IgnoreKind::Control,
                excludes: Vec::new(),
                profiles: profile_ignores(control_dir, &inputs.profiles),
            },
        });
    }

    for root in &inputs.roots {
        if !root.machines.iter().any(|m| m == me) {
            continue;
        }
        let mut ids = Vec::new();
        for machine in root.machines.iter().filter(|m| *m != me) {
            match control.machines.get(machine) {
                Some(entry) if entry.syncthing != own.syncthing => {
                    ids.push(entry.syncthing.clone())
                }
                Some(_) => {}
                // Not an error: the machine may have been added on another
                // machine and the control config is still on its way.
                None => warnings.push(format!(
                    "{}: machine {machine:?} is not in the control config; not sharing with it",
                    root.path.display()
                )),
            }
        }
        if ids.is_empty() {
            continue;
        }
        folders.push(DesiredFolder {
            kind: FolderKind::SyncRoot,
            spec: folder(&root.path, sorted(ids.into_iter())),
            ignores: IgnoreSpec {
                kind: IgnoreKind::SyncRoot,
                excludes: root.exclude.clone(),
                profiles: profile_ignores(&root.path, &inputs.profiles),
            },
        });
    }

    for profile in &inputs.default_profiles {
        let enabled = control
            .defaults
            .get(&profile.tool)
            .is_some_and(|decl| decl.sync == Some(true));
        if !enabled || all_peer_ids.is_empty() {
            continue;
        }
        // Two transport folders must not overlap.
        if let Some(other) = folders.iter().find(|f| {
            f.spec.path.starts_with(&profile.home) || profile.home.starts_with(&f.spec.path)
        }) {
            warnings.push(format!(
                "{}: the default {} profile overlaps the synced folder {}; not syncing it separately",
                profile.home.display(),
                profile.tool,
                other.spec.path.display()
            ));
            continue;
        }
        folders.push(DesiredFolder {
            kind: FolderKind::DefaultProfile,
            spec: folder(&profile.home, all_peer_ids.clone()),
            ignores: IgnoreSpec {
                kind: IgnoreKind::DefaultProfile,
                excludes: Vec::new(),
                profiles: vec![ProfileIgnore {
                    rel: String::new(),
                    rules: profile.allow.clone(),
                }],
            },
        });
    }

    Ok(Desired {
        devices,
        folders,
        warnings,
    })
}

fn sorted(items: impl Iterator<Item = String>) -> Vec<String> {
    items.collect::<BTreeSet<_>>().into_iter().collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::registry::tests::{layout, make_context};
    use roam_core::{MachineEntry, ToolDecl};
    use std::path::Path;

    pub(crate) fn control(machines: &[(&str, &str)]) -> ControlConfig {
        let mut control = ControlConfig::default();
        for (name, id) in machines {
            control.machines.insert(
                name.to_string(),
                MachineEntry {
                    syncthing: id.to_string(),
                },
            );
        }
        control
    }

    fn inputs(home: &Path, machine: &str) -> Inputs {
        Inputs {
            layout: Layout::new(home, home.join(".roam")),
            machine: machine.to_string(),
            control: control(&[("laptop", "L"), ("desktop", "D"), ("mini", "M")]),
            roots: Vec::new(),
            profiles: Vec::new(),
            default_profiles: Vec::new(),
            warnings: Vec::new(),
        }
    }

    fn root(path: &Path, machines: &[&str]) -> SyncRoot {
        SyncRoot {
            path: path.to_path_buf(),
            machines: machines.iter().map(|m| m.to_string()).collect(),
            exclude: vec!["scratch".into()],
        }
    }

    #[test]
    fn versioning() {
        assert_eq!(parse_versioning("trashcan:14d").unwrap(), Some(14));
        assert_eq!(parse_versioning(" Trashcan:2w ").unwrap(), Some(14));
        assert_eq!(parse_versioning("off").unwrap(), None);
        for bad in [
            "",
            "trashcan",
            "trashcan:",
            "trashcan:d",
            "trashcan:0d",
            "trashcan:14",
            "simple:3",
            "trashcan:-1d",
        ] {
            assert!(
                matches!(parse_versioning(bad), Err(Error::InvalidVersioning(_))),
                "{bad}"
            );
        }
    }

    #[test]
    fn folders_for_this_machine() {
        let home = Path::new("/home/me");
        let mut i = inputs(home, "laptop");
        i.control.sync.versioning = "trashcan:30d".into();
        i.control.defaults.insert(
            "claude".into(),
            ToolDecl {
                sync: Some(true),
                ..ToolDecl::default()
            },
        );
        i.control.defaults.insert("gh".into(), ToolDecl::default());
        i.roots = vec![
            root(&home.join("src/acme"), &["desktop", "laptop", "ghost"]),
            root(&home.join("src/client-b"), &["laptop"]),
            root(&home.join("src/elsewhere"), &["desktop", "mini"]),
            root(&home.join("src/private"), &[]),
        ];
        i.profiles = vec![
            ProfileRules {
                tool: "glab".into(),
                home: home.join("src/acme/.roam/glab"),
                allow: vec!["aliases.yml".into()],
            },
            ProfileRules {
                tool: "gh".into(),
                home: home.join(".roam/profiles/gh/oss"),
                allow: vec!["config.yml".into()],
            },
        ];
        i.default_profiles = vec![
            ProfileRules {
                tool: "claude".into(),
                home: home.join(".claude"),
                allow: vec!["settings.json".into()],
            },
            ProfileRules {
                tool: "gh".into(),
                home: home.join(".config/gh"),
                allow: vec!["config.yml".into()],
            },
        ];

        let d = desired(&i).unwrap();
        let names: Vec<_> = d
            .devices
            .iter()
            .map(|d| (d.name.as_str(), d.id.as_str()))
            .collect();
        assert_eq!(names, [("desktop", "D"), ("mini", "M")]);

        let kinds: Vec<_> = d.folders.iter().map(|f| f.kind).collect();
        assert_eq!(
            kinds,
            [
                FolderKind::Control,
                FolderKind::SyncRoot,
                FolderKind::DefaultProfile
            ]
        );

        let ctl = &d.folders[0];
        assert_eq!(ctl.spec.path, home.join(".roam"));
        assert_eq!(ctl.spec.devices, ["D", "M"]);
        assert_eq!(ctl.ignores.profiles[0].rel, "profiles/gh/oss");

        let acme = &d.folders[1];
        assert_eq!(acme.spec.id, folder_id(&home.join("src/acme")));
        assert_eq!(acme.spec.label, "/home/me/src/acme");
        assert_eq!(acme.spec.devices, ["D"]);
        assert_eq!(acme.spec.options.trashcan_days, Some(30));
        assert!(
            acme.spec.options.oldest_first && acme.spec.options.watch && !acme.spec.options.paused
        );
        assert_eq!(acme.ignores.excludes, ["scratch"]);
        assert_eq!(acme.ignores.profiles.len(), 1);
        assert_eq!(acme.ignores.profiles[0].rel, ".roam/glab");

        let claude = &d.folders[2];
        assert_eq!(claude.spec.path, home.join(".claude"));
        assert_eq!(claude.spec.devices, ["D", "M"]);
        assert_eq!(claude.ignores.profiles[0].rel, "");

        assert_eq!(d.warnings.len(), 1);
        assert!(d.warnings[0].contains("ghost"));
    }

    #[test]
    fn refuses_when_this_machine_is_unknown_and_skips_lonely_folders() {
        let home = Path::new("/home/me");
        assert!(matches!(
            desired(&inputs(home, "stranger")),
            Err(Error::UnknownMachine { .. })
        ));
        let mut alone = inputs(home, "laptop");
        alone.control = control(&[("laptop", "L")]);
        alone.roots = vec![root(&home.join("src/acme"), &["laptop"])];
        let d = desired(&alone).unwrap();
        assert!(d.folders.is_empty() && d.devices.is_empty());
        let mut bad = inputs(home, "laptop");
        bad.control.sync.versioning = "weekly".into();
        assert!(matches!(desired(&bad), Err(Error::InvalidVersioning(_))));
    }

    #[test]
    fn overlapping_default_profile_is_not_a_second_folder() {
        let home = Path::new("/home/me");
        let mut i = inputs(home, "laptop");
        i.control.defaults.insert(
            "claude".into(),
            ToolDecl {
                sync: Some(true),
                ..ToolDecl::default()
            },
        );
        i.roots = vec![root(&home.join("src"), &["laptop", "desktop"])];
        i.default_profiles = vec![ProfileRules {
            tool: "claude".into(),
            home: home.join("src/claude-home"),
            allow: vec![],
        }];
        let d = desired(&i).unwrap();
        assert_eq!(d.folders.len(), 2);
        assert!(d.warnings[0].contains("overlaps"));
    }

    #[test]
    fn discover_finds_roots_and_nested_excludes() {
        let tmp = tempfile::tempdir().unwrap();
        let l = layout(tmp.path());
        l.set_machine_name("desktop").unwrap();
        let acme = l.home.join("src/acme");
        let api = acme.join("api");
        let tool = l.home.join("src/mytool");
        make_context(&acme, &["laptop", "desktop"], &["scratch"], 1000);
        make_context(&api, &["laptop"], &["tmp/", "big"], 1000);
        make_context(&tool, &["laptop"], &[], 1000);
        for ctx in [&acme, &api, &tool] {
            registry::register(&l, "laptop", ctx).unwrap();
        }
        // A context this machine has never received: only the registry
        // knows it.
        let remote = l.home.join("src/remote");
        make_context(&remote, &["laptop", "desktop"], &["x"], 1000);
        registry::register(&l, "laptop", &remote).unwrap();
        std::fs::remove_dir_all(&remote).unwrap();
        // A broken context file falls back to the registry, with a warning.
        std::fs::write(roam_core::paths::context_config(&tool), "machines = 3").unwrap();

        let i = Inputs::load(&l, vec![], vec![]).unwrap();
        assert_eq!(i.machine, "desktop");
        assert_eq!(i.warnings.len(), 1);
        let paths: Vec<_> = i.roots.iter().map(|r| r.path.clone()).collect();
        assert_eq!(paths, [acme.clone(), tool, remote]);
        assert_eq!(i.roots[0].exclude, ["scratch", "api/tmp", "api/big"]);
        assert_eq!(i.roots[1].machines, ["laptop"]);
        assert_eq!(i.roots[2].machines, ["laptop", "desktop"]);
        assert!(i.roots[2].exclude.is_empty());
    }
}
