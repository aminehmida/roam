//! The only test that sets `ROAM_HOME`. It is alone in this file, so it has
//! a process of its own and cannot race another test.

use roam_conflicts::{Env, Request, Store, TranscriptHint, resolve};
use std::os::unix::fs::PermissionsExt;

#[test]
fn default_store_lives_in_the_control_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let tmp_path = tmp.path().canonicalize().unwrap();
    let control = tmp_path.join("home/.roam");
    // SAFETY: the only test in this process.
    unsafe {
        std::env::set_var("HOME", tmp_path.join("home"));
        std::env::set_var("ROAM_HOME", &control);
    }
    let store = Store::open_default().unwrap();
    assert_eq!(store.dir(), control.join("conflicts"));
    assert_eq!(store.dir(), roam_core::paths::conflicts_dir().unwrap());
    assert!(store.list().unwrap().is_empty());
    assert!(!control.exists(), "reading must not create anything");

    let root = tmp_path.join("src/acme");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("NOTES.md"), "desktop\n").unwrap();
    let conflict = root.join("NOTES.sync-conflict-20261203-101500-P56IOI7.md");
    std::fs::write(&conflict, "laptop\n").unwrap();
    let machine_of = |d: &str| (d == "P56IOI7").then(|| "desktop".to_string());
    let outcome = resolve(
        &Request {
            conflict: &conflict,
            sync_root: &root,
            hint: TranscriptHint::None,
            local_machine: "laptop",
            loser_machine: None,
            label: None,
        },
        &Env {
            store: &store,
            machine_of: &machine_of,
            git: None,
        },
    )
    .unwrap();
    let saved = outcome.record.unwrap().saved.unwrap();
    assert_eq!(
        saved,
        control.join("conflicts/2026-12-03/acme/NOTES.sync-conflict-20261203-101500-P56IOI7.md")
    );
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&control.join("conflicts")), 0o700);
    assert_eq!(mode(&control.join("conflicts/index.json")), 0o600);
    assert_eq!(mode(&saved), 0o600);
}
