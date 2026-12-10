//! `roam share`, `roam unshare` and `roam exclude` (DESIGN.md §10).
//!
//! Each edits a context's `roam.toml` and nothing else on disk; every
//! machine's reconciler then applies the change. None of them deletes or
//! moves a file: unsharing and excluding only stop syncing (§19).

use crate::error::{Error, Result};
use crate::ignores::rel_path;
use crate::registry;
use crate::util::normalize;
use roam_core::{Context, Layout, config, paths};
use std::path::Path;

/// The sync root of `dir`: `machines` only means something there, because
/// nested contexts travel with it.
fn sync_root(layout: &Layout, dir: &Path) -> Result<Context> {
    layout
        .contexts_above(dir)?
        .pop()
        .ok_or_else(|| Error::NotInContext(dir.to_path_buf()))
}

fn save(layout: &Layout, me: &str, ctx: &Context) -> Result<()> {
    config::save(&paths::context_config(&ctx.root), &ctx.config)?;
    // Machines that do not have the folder yet learn it from the registry.
    registry::register(layout, me, &ctx.root)?;
    Ok(())
}

/// Make the sync root of `dir` also live on `machine`. Returns `false` if
/// it already did.
///
/// An empty `machines` list means "this machine only", so sharing first
/// adds this machine.
pub fn share(layout: &Layout, dir: &Path, machine: &str) -> Result<bool> {
    let control = layout.load_control()?;
    if !control.machines.contains_key(machine) {
        return Err(Error::UnknownMachine {
            machine: machine.to_string(),
            known: control
                .machines
                .keys()
                .cloned()
                .collect::<Vec<_>>()
                .join(", "),
        });
    }
    let me = layout.require_machine_name()?;
    let mut ctx = sync_root(layout, dir)?;
    let before = ctx.config.machines.clone();
    for name in [me.as_str(), machine] {
        if !ctx.config.machines.iter().any(|m| m == name) {
            ctx.config.machines.push(name.to_string());
        }
    }
    let changed = ctx.config.machines != before;
    if changed {
        save(layout, &me, &ctx)?;
    } else {
        // Heal a registry entry that is missing or stale.
        registry::register(layout, &me, &ctx.root)?;
    }
    Ok(changed)
}

/// Stop syncing the sync root of `dir` with `machine`, which keeps its
/// copy. Returns `false` if it was not shared with it.
pub fn unshare(layout: &Layout, dir: &Path, machine: &str) -> Result<bool> {
    let me = layout.require_machine_name()?;
    let mut ctx = sync_root(layout, dir)?;
    if !ctx.config.machines.iter().any(|m| m == machine) {
        let control = layout.load_control()?;
        if !control.machines.contains_key(machine) {
            return Err(Error::UnknownMachine {
                machine: machine.to_string(),
                known: control
                    .machines
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", "),
            });
        }
        return Ok(false);
    }
    ctx.config.machines.retain(|m| m != machine);
    save(layout, &me, &ctx)?;
    Ok(true)
}

/// Keep `path` on each machine: add it to the `exclude` list of the
/// nearest context at or above `dir`. `path` is absolute or relative to
/// `dir`, and need not exist. Returns `false` if it was already excluded.
pub fn exclude(layout: &Layout, dir: &Path, path: &Path) -> Result<bool> {
    let mut ctx = layout
        .contexts_above(dir)?
        .into_iter()
        .next()
        .ok_or_else(|| Error::NotInContext(dir.to_path_buf()))?;
    let target = normalize(&dir.join(path));
    let rel = match rel_path(&ctx.root, &target) {
        Some(rel) if !rel.is_empty() => rel,
        _ => {
            return Err(Error::PathOutsideContext {
                path: target,
                context: ctx.root,
            });
        }
    };
    if rel == paths::ROAM_DIR || rel.starts_with(&format!("{}/", paths::ROAM_DIR)) {
        return Err(Error::Invalid(format!(
            "{}: the context's own {} folder cannot be excluded",
            target.display(),
            paths::ROAM_DIR
        )));
    }
    let covered = ctx.config.exclude.iter().any(|e| {
        let e = e.trim_matches('/');
        rel == e || rel.starts_with(&format!("{e}/"))
    });
    if covered {
        return Ok(false);
    }
    ctx.config.exclude.push(rel);
    config::save(&paths::context_config(&ctx.root), &ctx.config)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desired::tests::control;
    use crate::registry::tests::{layout, make_context};
    use std::path::PathBuf;

    fn setup(tmp: &Path) -> (Layout, PathBuf, PathBuf) {
        let l = layout(tmp);
        l.set_machine_name("laptop").unwrap();
        config::save(
            &l.control_config(),
            &control(&[("laptop", "L"), ("desktop", "D")]),
        )
        .unwrap();
        let acme = l.home.join("src/acme");
        let api = acme.join("api");
        make_context(&acme, &[], &[], 1000);
        make_context(&api, &[], &[], 1000);
        std::fs::create_dir_all(api.join("src")).unwrap();
        (l, acme, api)
    }

    fn machines(root: &Path) -> Vec<String> {
        Context::load(root).unwrap().unwrap().config.machines
    }

    #[test]
    fn share_and_unshare_edit_the_sync_root() {
        let tmp = tempfile::tempdir().unwrap();
        let (l, acme, api) = setup(tmp.path());

        assert!(matches!(
            share(&l, &acme, "phone"),
            Err(Error::UnknownMachine { machine, known }) if machine == "phone" && known == "desktop, laptop"
        ));
        assert!(matches!(
            share(&l, &l.home.join("src"), "desktop"),
            Err(Error::NotInContext(_))
        ));

        // From a nested folder: the workspace is what gets shared.
        assert!(share(&l, &api.join("src"), "desktop").unwrap());
        assert_eq!(machines(&acme), ["laptop", "desktop"]);
        assert!(machines(&api).is_empty());
        assert!(!share(&l, &acme, "desktop").unwrap());
        let entry = registry::lookup(&l, &acme).unwrap().unwrap();
        assert_eq!(entry.machines, ["laptop", "desktop"]);

        assert!(unshare(&l, &api, "desktop").unwrap());
        assert!(!unshare(&l, &acme, "desktop").unwrap());
        assert!(matches!(
            unshare(&l, &acme, "phone"),
            Err(Error::UnknownMachine { .. })
        ));
        assert_eq!(machines(&acme), ["laptop"]);
        let after = registry::lookup(&l, &acme).unwrap().unwrap();
        assert_eq!(after.machines, ["laptop"]);
        assert!(after.updated > entry.updated);
    }

    #[test]
    fn share_needs_a_machine_name() {
        let tmp = tempfile::tempdir().unwrap();
        let (l, acme, _) = setup(tmp.path());
        std::fs::remove_file(l.machine_file()).unwrap();
        assert!(matches!(
            share(&l, &acme, "desktop"),
            Err(Error::Core(roam_core::Error::MachineNameUnset))
        ));
    }

    #[test]
    fn exclude_validates_the_path() {
        let tmp = tempfile::tempdir().unwrap();
        let (l, acme, api) = setup(tmp.path());
        let excludes = |root: &Path| Context::load(root).unwrap().unwrap().config.exclude;

        assert!(exclude(&l, &acme, Path::new("scratch")).unwrap());
        assert!(!exclude(&l, &acme, Path::new("./scratch/")).unwrap());
        assert!(!exclude(&l, &acme, &acme.join("scratch/deep")).unwrap());
        // Relative to where the command runs, stored relative to the
        // nearest context.
        assert!(exclude(&l, &api.join("src"), Path::new("../tmp/x")).unwrap());
        assert_eq!(excludes(&acme), ["scratch"]);
        assert_eq!(excludes(&api), ["tmp/x"]);

        for outside in ["..", "../../other", ".", "/etc"] {
            assert!(
                matches!(
                    exclude(&l, &acme, Path::new(outside)),
                    Err(Error::PathOutsideContext { .. })
                ),
                "{outside}"
            );
        }
        assert!(matches!(
            exclude(&l, &acme, Path::new(".roam/glab")),
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            exclude(&l, &l.home, Path::new("x")),
            Err(Error::NotInContext(_))
        ));
        // Nothing was created or deleted.
        assert!(!acme.join("scratch").exists());
    }
}
