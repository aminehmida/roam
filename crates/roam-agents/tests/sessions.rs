//! The session index and `roam resume`, on synthetic transcripts in a
//! temporary home.

use roam_agents::profiles::ProfileKind;
use roam_agents::{
    Error, ListOptions, Session, discover, known_context_roots, list_sessions, plan, select,
};
use roam_core::{ContextConfig, Layout, ToolDecl, config, paths};
use roam_profiles::Registry;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

const CLAUDE_A: &str = "6f1c0a2b-0000-4000-8000-000000000001";
const CLAUDE_B: &str = "6f1c9999-0000-4000-8000-000000000002";
const CLAUDE_C: &str = "0badcafe-0000-4000-8000-000000000003";
const CODEX_A: &str = "0a1b2c3d-1111-4222-8333-444455556666";

struct World {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    layout: Layout,
    registry: Registry,
    acme: PathBuf,
}

fn write(path: &Path, lines: &[serde_json::Value], mtime: u64) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut text = String::new();
    for line in lines {
        text.push_str(&line.to_string());
        text.push('\n');
    }
    std::fs::write(path, text).unwrap();
    set_mtime(path, mtime);
}

fn set_mtime(path: &Path, secs: u64) {
    let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(UNIX_EPOCH + Duration::from_secs(secs))
        .unwrap();
}

fn slug(dir: &Path) -> String {
    dir.to_str()
        .unwrap()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

fn claude_lines(cwd: &Path, prompt: &str, title: Option<&str>) -> Vec<serde_json::Value> {
    let mut lines = vec![
        json!({"type": "mode", "mode": "normal", "sessionId": "x"}),
        json!({"type": "session-owner", "accountUuid": "acct-synthetic", "sessionId": "x"}),
        json!({"parentUuid": null, "type": "user", "cwd": cwd, "sessionId": "x",
               "message": {"role": "user", "content": prompt}}),
        json!({"parentUuid": "u1", "type": "assistant", "cwd": cwd,
               "message": {"role": "assistant", "content": [{"type": "text", "text": "ok"}]}}),
    ];
    if let Some(title) = title {
        lines.push(json!({"type": "ai-title", "aiTitle": title, "sessionId": "x"}));
    }
    lines
}

fn world() -> World {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().canonicalize().unwrap();
    let layout = Layout::under(&home);
    layout.set_machine_name("laptop").unwrap();
    let registry = Registry::load(&layout).unwrap();

    // A workspace with its own Claude profile, registered like `roam init`.
    let acme = home.join("src/acme");
    let api = acme.join("api");
    std::fs::create_dir_all(&api).unwrap();
    let mut ctx = ContextConfig::default();
    ctx.tools.insert("claude".into(), ToolDecl::default());
    ctx.tools.insert("glab".into(), ToolDecl::default());
    config::save(&paths::context_config(&acme), &ctx).unwrap();
    roam_reconcile::registry::register(&layout, "laptop", &acme).unwrap();

    // acme profile: one session in acme/api.
    write(
        &acme
            .join(".roam/claude/projects")
            .join(slug(&api))
            .join(format!("{CLAUDE_A}.jsonl")),
        &claude_lines(&api, "please fix it", Some("fix rate limiter")),
        3_000,
    );
    // A leftover from a sync conflict is not a session.
    write(
        &acme
            .join(".roam/claude/projects")
            .join(slug(&api))
            .join(format!(
                "{CLAUDE_A}.sync-conflict-20260101-000000-ABCDEFG.jsonl"
            )),
        &claude_lines(&api, "conflict copy", None),
        9_000,
    );
    // Default profile: a session in a folder that only exists elsewhere.
    let gone = home.join("src/only-on-desktop");
    write(
        &home
            .join(".claude/projects")
            .join(slug(&gone))
            .join(format!("{CLAUDE_B}.jsonl")),
        &claude_lines(&gone, "first line of the prompt\nsecond line", None),
        2_000,
    );
    // Default profile: a session in the home folder.
    write(
        &home
            .join(".claude/projects")
            .join(slug(&home))
            .join(format!("{CLAUDE_C}.jsonl")),
        &claude_lines(&home, "notes", Some("home notes")),
        500,
    );
    // Codex, default profile.
    let infra = acme.join("infra");
    std::fs::create_dir_all(&infra).unwrap();
    write(
        &home.join(format!(
            ".codex/sessions/2026/01/02/rollout-2026-01-02T03-04-05-{CODEX_A}.jsonl"
        )),
        &[
            json!({"type": "session_meta", "payload": {"id": CODEX_A, "cwd": infra}}),
            json!({"type": "event_msg", "payload": {"type": "user_message", "message": "plan review"}}),
        ],
        1_000,
    );
    World {
        _tmp: tmp,
        home,
        layout,
        registry,
        acme,
    }
}

fn list(w: &World) -> Vec<Session> {
    let roots = known_context_roots(&w.layout).unwrap();
    let mut warnings = Vec::new();
    let profiles = discover(&w.layout, &w.registry, &roots, &mut warnings).unwrap();
    assert!(warnings.is_empty(), "{warnings:?}");
    let index = list_sessions(
        &w.layout,
        &w.registry,
        &profiles,
        &ListOptions::default(),
        &|path| {
            path.to_str()
                .unwrap()
                .contains("acme")
                .then(|| "desktop".to_string())
        },
    )
    .unwrap();
    assert!(index.warnings.is_empty(), "{:?}", index.warnings);
    index.sessions
}

#[test]
fn lists_every_profile_newest_first() {
    let w = world();
    // A named profile, empty.
    std::fs::create_dir_all(w.layout.named_profile("claude", "oss")).unwrap();
    let roots = known_context_roots(&w.layout).unwrap();
    assert_eq!(roots, std::slice::from_ref(&w.acme));
    let mut warnings = Vec::new();
    let profiles = discover(&w.layout, &w.registry, &roots, &mut warnings).unwrap();
    let labels: Vec<String> = profiles
        .iter()
        .map(|p| format!("{} {}", p.tool, p.label()))
        .collect();
    assert_eq!(
        labels,
        [
            "claude default",
            "codex default",
            "claude acme",
            "claude oss"
        ]
    );

    let sessions = list(&w);
    let ids: Vec<&str> = sessions.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, [CLAUDE_A, CLAUDE_B, CODEX_A, CLAUDE_C]);

    let a = &sessions[0];
    assert_eq!(a.agent, "claude");
    assert_eq!(a.profile.label(), "acme");
    assert_eq!(a.profile.context(), Some(w.acme.as_path()));
    assert_eq!(a.cwd.as_deref(), Some(w.acme.join("api").as_path()));
    assert_eq!(a.title.as_deref(), Some("fix rate limiter"));
    assert_eq!(a.last_activity, 3_000);
    assert_eq!(a.machine.as_deref(), Some("desktop"));
    assert_eq!(a.account.as_deref(), Some("acct-synthetic"));
    assert_eq!(a.short_id(), "6f1c0a2b");

    let b = &sessions[1];
    assert_eq!(b.profile.kind, ProfileKind::Default);
    assert_eq!(b.title.as_deref(), Some("first line of the prompt"));
    assert_eq!(b.machine, None);

    let codex = &sessions[2];
    assert_eq!(
        (codex.agent.as_str(), codex.title.as_deref()),
        ("codex", Some("plan review"))
    );
    assert_eq!(codex.cwd.as_deref(), Some(w.acme.join("infra").as_path()));

    // Options: one agent, the newest N.
    let options = ListOptions {
        limit: Some(1),
        agent: Some("codex".into()),
    };
    let only = list_sessions(&w.layout, &w.registry, &profiles, &options, &|_| None).unwrap();
    assert_eq!(only.sessions.len(), 1);
    assert_eq!(only.sessions[0].id, CODEX_A);
}

#[test]
fn unchanged_transcripts_come_from_the_cache() {
    let w = world();
    list(&w);
    let cache = roam_agents::index::cache_path(&w.layout);
    assert!(cache.starts_with(w.layout.local_dir()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&cache).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    // Prove the second listing does not open the transcripts: change what
    // the cache says and see it come back.
    let text = std::fs::read_to_string(&cache).unwrap();
    assert!(text.contains("fix rate limiter"));
    std::fs::write(&cache, text.replace("fix rate limiter", "from the cache")).unwrap();
    let sessions = list(&w);
    assert_eq!(sessions[0].title.as_deref(), Some("from the cache"));

    // A transcript that changed (size and mtime) is read again.
    let path = sessions[0].path.clone();
    let mut lines = claude_lines(
        &w.acme.join("api"),
        "please fix it",
        Some("fix rate limiter"),
    );
    lines.push(json!({"type": "custom-title", "customTitle": "limiter work"}));
    write(&path, &lines, 4_000);
    let sessions = list(&w);
    assert_eq!(sessions[0].title.as_deref(), Some("limiter work"));
    assert_eq!(sessions[0].last_activity, 4_000);

    // A deleted transcript leaves the index and the cache.
    std::fs::remove_file(&path).unwrap();
    assert!(list(&w).iter().all(|s| s.id != CLAUDE_A));
    assert!(!std::fs::read_to_string(&cache).unwrap().contains(CLAUDE_A));

    // A broken cache is only a slower listing.
    std::fs::write(&cache, "{ not json").unwrap();
    assert_eq!(list(&w).len(), 3);
}

#[test]
fn a_large_transcript_is_read_at_both_ends_only() {
    let w = world();
    let api = w.acme.join("api");
    let path = w
        .acme
        .join(".roam/claude/projects")
        .join(slug(&api))
        .join("11111111-2222-4333-8444-555555555555.jsonl");
    let mut lines = claude_lines(&api, "start", Some("early title"));
    // 400 KiB in the middle, with a title that must never be seen.
    lines.push(json!({"type": "ai-title", "aiTitle": "middle title"}));
    for i in 0..200 {
        lines.push(json!({"type": "assistant", "n": i, "message": {"content": "x".repeat(2_000)}}));
    }
    lines.push(json!({"type": "ai-title", "aiTitle": "middle title"}));
    for i in 0..40 {
        lines.push(json!({"type": "assistant", "n": i, "message": {"content": "y".repeat(2_000)}}));
    }
    lines.push(json!({"type": "ai-title", "aiTitle": "late title"}));
    write(&path, &lines, 8_000);
    assert!(std::fs::metadata(&path).unwrap().len() > 400 * 1024);
    let sessions = list(&w);
    assert_eq!(sessions[0].title.as_deref(), Some("late title"));
    assert_eq!(sessions[0].cwd.as_deref(), Some(api.as_path()));
}

#[test]
fn select_by_id_prefix_or_position() {
    let w = world();
    let sessions = list(&w);
    assert_eq!(select(&sessions, CODEX_A).unwrap().id, CODEX_A);
    assert_eq!(select(&sessions, "6f1c0").unwrap().id, CLAUDE_A);
    assert_eq!(select(&sessions, "0BAD").unwrap().id, CLAUDE_C);
    assert_eq!(select(&sessions, "2").unwrap().id, CLAUDE_B);
    // `0` is no position, but it is a prefix of two ids.
    assert!(matches!(
        select(&sessions, "0"),
        Err(Error::AmbiguousSession { .. })
    ));
    let err = select(&sessions, "6f1c").unwrap_err();
    let text = err.to_string();
    assert!(
        text.contains("matches 2 sessions") && text.contains(CLAUDE_A) && text.contains(CLAUDE_B),
        "{text}"
    );
    assert!(matches!(
        select(&sessions, "ffff"),
        Err(Error::NoSuchSession(_))
    ));
    assert!(matches!(
        select(&sessions, "9"),
        Err(Error::NoSuchSession(_))
    ));
    assert!(matches!(
        select(&sessions, " "),
        Err(Error::NoSuchSession(_))
    ));
}

#[test]
fn the_plan_uses_the_profile_that_owns_the_session() {
    let w = world();
    let sessions = list(&w);

    // acme's session: acme's Claude profile, and acme's other tools.
    let plan_a = plan(select(&sessions, "6f1c0").unwrap(), &w.layout, &w.registry).unwrap();
    assert_eq!(plan_a.program, "claude");
    assert_eq!(plan_a.args, ["--resume", CLAUDE_A]);
    assert_eq!(plan_a.cwd, w.acme.join("api"));
    assert_eq!(
        plan_a.env["CLAUDE_CONFIG_DIR"],
        w.acme.join(".roam/claude").to_str().unwrap()
    );
    assert_eq!(
        plan_a.env["GLAB_CONFIG_DIR"],
        w.acme.join(".roam/glab").to_str().unwrap()
    );
    assert_eq!(plan_a.env["GIT_OPTIONAL_LOCKS"], "0");
    assert!(plan_a.unset.is_empty());
    assert_eq!(
        plan_a.display(),
        format!("claude --resume {CLAUDE_A} (profile: acme)")
    );
    assert!(plan_a.warnings.is_empty(), "{:?}", plan_a.warnings);

    // A default-profile session: nothing set for the agent, and a value
    // inherited from the shell must go.
    let plan_c = plan(select(&sessions, CLAUDE_C).unwrap(), &w.layout, &w.registry).unwrap();
    assert_eq!(plan_c.cwd, w.home);
    assert!(!plan_c.env.contains_key("CLAUDE_CONFIG_DIR"));
    assert_eq!(plan_c.unset, ["CLAUDE_CONFIG_DIR"]);
    assert_eq!(plan_c.profile, "default");

    // Codex ran with the default profile inside acme, where codex has no
    // profile: default codex, acme's glab.
    let plan_x = plan(select(&sessions, CODEX_A).unwrap(), &w.layout, &w.registry).unwrap();
    assert_eq!(
        (plan_x.program.as_str(), plan_x.args.as_slice()),
        ("codex", &["resume".to_string(), CODEX_A.to_string()][..])
    );
    assert_eq!(plan_x.unset, ["CODEX_HOME"]);
    // Claude in that folder is acme's, as `roam run` would set it.
    assert!(plan_x.env.contains_key("CLAUDE_CONFIG_DIR"));
    assert!(plan_x.env.contains_key("GLAB_CONFIG_DIR"));

    // A default-profile Claude session inside acme keeps the default
    // account even though the folder now has its own profile.
    let api = w.acme.join("api");
    let stray = "22222222-2222-4333-8444-555555555555";
    write(
        &w.home
            .join(".claude/projects")
            .join(slug(&api))
            .join(format!("{stray}.jsonl")),
        &claude_lines(&api, "before roam", None),
        100,
    );
    let sessions = list(&w);
    let plan_s = plan(select(&sessions, stray).unwrap(), &w.layout, &w.registry).unwrap();
    assert!(!plan_s.env.contains_key("CLAUDE_CONFIG_DIR"));
    assert_eq!(plan_s.unset, ["CLAUDE_CONFIG_DIR"]);
    assert!(plan_s.env.contains_key("GLAB_CONFIG_DIR"));
}

#[test]
fn a_missing_directory_is_reported() {
    let w = world();
    let mut sessions = list(&w);
    let b = sessions.iter_mut().find(|s| s.id == CLAUDE_B).unwrap();
    b.machine = Some("desktop".into());
    let err = plan(b, &w.layout, &w.registry).unwrap_err();
    assert!(matches!(err, Error::DirectoryMissing { .. }));
    let text = err.to_string();
    assert!(
        text.contains("only-on-desktop")
            && text.contains("does not exist on this machine")
            && text.contains("(last written on desktop)"),
        "{text}"
    );

    b.cwd = None;
    assert!(matches!(
        plan(b, &w.layout, &w.registry),
        Err(Error::DirectoryUnknown { .. })
    ));
}
