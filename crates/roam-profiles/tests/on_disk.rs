//! The conveniences that read contexts, adapters and the machine name from
//! disk through a `Layout`. No process environment is involved.

use roam_core::{ContextConfig, Layout, ToolDecl, config, paths};
use roam_profiles::resolve::{self, Overrides, Source};
use roam_profiles::{Registry, adapter, env};

#[test]
fn resolves_from_disk() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().canonicalize().unwrap();
    let layout = Layout::under(&home);
    layout.set_machine_name("laptop").unwrap();

    // A user adapter that replaces a built-in one, and a context that uses
    // it and a built-in one.
    let kubectl = adapter::user_adapter_path("kubectl", &layout).unwrap();
    std::fs::create_dir_all(kubectl.parent().unwrap()).unwrap();
    std::fs::write(
        &kubectl,
        "[tool.kubectl]\nenv = { KUBECONFIG = \"{home}/{machine}.yaml\" }\n",
    )
    .unwrap();
    let acme = home.join("src/acme");
    let mut cfg = ContextConfig::default();
    cfg.tools.insert("kubectl".into(), ToolDecl::default());
    cfg.tools.insert("gh".into(), ToolDecl::default());
    config::save(&paths::context_config(&acme), &cfg).unwrap();
    let dir = acme.join("api/src");
    std::fs::create_dir_all(&dir).unwrap();

    assert!(matches!(
        Registry::load(&layout).unwrap().source("kubectl"),
        Some(adapter::AdapterSource::User(_))
    ));

    let none = Overrides::default();
    let gh = resolve::resolve_dir("gh", &dir, &none, &layout).unwrap();
    assert_eq!(gh.home, Some(acme.join(".roam/gh")));
    assert_eq!(gh.chain_display(), "acme ✓ → default");

    let overrides = Overrides::parse("codex=work").unwrap();
    let vars = env::environment_for_dir(&dir, &overrides, &layout)
        .unwrap()
        .for_child()
        .vars();
    let shown = |p: std::path::PathBuf| p.display().to_string();
    assert_eq!(
        vars["KUBECONFIG"],
        shown(acme.join(".roam/kubectl/laptop.yaml"))
    );
    assert_eq!(vars["GH_CONFIG_DIR"], shown(acme.join(".roam/gh")));
    assert_eq!(
        vars["CODEX_HOME"],
        shown(home.join(".roam/profiles/codex/work"))
    );
    assert_eq!(vars["GIT_OPTIONAL_LOCKS"], "0");
    let codex = resolve::resolve_dir("codex", &dir, &overrides, &layout).unwrap();
    assert_eq!(codex.source, Source::Override);

    // Outside every context nothing is set.
    assert!(
        env::environment_for_dir(&home, &none, &layout)
            .unwrap()
            .entries
            .is_empty()
    );
}
