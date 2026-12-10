//! Claude Code integration: settings editing, hook handlers, status line.

use roam_agents::claude::hooks::{self, HookEnv, HookOutput};
use roam_agents::claude::settings::{self, StatusLine};
use roam_agents::claude::statusline;
use roam_agents::{
    DaemonLink, Freshness, LinkError, MiseInstall, SessionCheck, SessionRef, StalePeer,
};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::path::Path;
use std::time::Duration;

// ---------------------------------------------------------------- settings

fn read(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn user_settings() -> Value {
    json!({
        "model": "opus",
        "hooks": {
            "PreToolUse": [
                { "matcher": "Bash", "hooks": [ { "type": "command", "command": "~/bin/check.sh" } ] }
            ],
            "SessionStart": [
                { "matcher": "startup", "hooks": [ { "type": "command", "command": "echo roam agent-hook claude session-start-not" } ] }
            ]
        },
        "cleanupPeriodDays": 90,
        "permissions": { "allow": ["Bash(ls:*)"] }
    })
}

#[test]
fn install_is_idempotent_and_remove_restores_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("profile/settings.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let original = user_settings();
    std::fs::write(&path, serde_json::to_string_pretty(&original).unwrap()).unwrap();

    let report = settings::install(&path, "roam").unwrap();
    assert!(report.changed);
    assert!(report.status.complete());
    assert_eq!(report.status.status_line, StatusLine::Roam);
    assert!(!report.status.hooks_disabled);

    let installed = read(&path);
    // The user's keys keep their order; roam's status line goes last.
    let keys: Vec<&String> = installed.as_object().unwrap().keys().collect();
    assert_eq!(
        keys,
        [
            "model",
            "hooks",
            "cleanupPeriodDays",
            "permissions",
            "statusLine"
        ]
    );
    // The user's hooks are untouched; roam's group is appended.
    assert_eq!(
        installed["hooks"]["PreToolUse"],
        original["hooks"]["PreToolUse"]
    );
    let start = installed["hooks"]["SessionStart"].as_array().unwrap();
    assert_eq!(start.len(), 2);
    assert_eq!(start[0], original["hooks"]["SessionStart"][0]);
    assert_eq!(
        start[1],
        json!({ "hooks": [ { "type": "command", "command": "roam agent-hook claude session-start", "timeout": 20 } ] })
    );
    assert_eq!(
        installed["hooks"]["UserPromptSubmit"],
        json!([ { "hooks": [ { "type": "command", "command": "roam agent-hook claude user-prompt-submit", "timeout": 5 } ] } ])
    );
    assert_eq!(
        installed["statusLine"],
        json!({ "type": "command", "command": "roam statusline" })
    );

    // Again: nothing changes, the file is not rewritten.
    let before = std::fs::read(&path).unwrap();
    assert!(!settings::install(&path, "roam").unwrap().changed);
    assert_eq!(std::fs::read(&path).unwrap(), before);

    // A new path to roam updates the handlers in place.
    let report = settings::install(&path, "/opt/my tools/roam").unwrap();
    assert!(report.changed && report.status.complete());
    let moved = read(&path);
    assert_eq!(moved["hooks"]["SessionStart"].as_array().unwrap().len(), 2);
    assert_eq!(
        moved["hooks"]["SessionStart"][1]["hooks"][0]["command"],
        "'/opt/my tools/roam' agent-hook claude session-start"
    );
    assert_eq!(
        moved["statusLine"]["command"],
        "'/opt/my tools/roam' statusline"
    );

    assert_eq!(
        settings::status(&path).unwrap().installed,
        ["SessionStart", "UserPromptSubmit"]
    );
    assert!(settings::remove(&path).unwrap());
    assert_eq!(read(&path), original);
    assert!(!settings::remove(&path).unwrap());
    assert!(settings::status(&path).unwrap().installed.is_empty());
}

#[test]
fn a_missing_file_is_created_and_removed_back_to_empty() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("new/settings.json");
    assert!(!settings::remove(&path).unwrap());
    assert!(!path.exists());
    assert!(settings::install(&path, "roam").unwrap().changed);
    assert!(std::fs::read_to_string(&path).unwrap().ends_with("}\n"));
    assert!(settings::remove(&path).unwrap());
    assert_eq!(read(&path), json!({}));
}

#[test]
fn the_users_status_line_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    let theirs = json!({ "type": "command", "command": "~/.claude/statusline.sh", "padding": 2 });
    std::fs::write(
        &path,
        json!({ "statusLine": theirs, "disableAllHooks": true }).to_string(),
    )
    .unwrap();

    let report = settings::install(&path, "roam").unwrap();
    assert!(report.status.hooks_disabled);
    let StatusLine::UserOwned { command } = &report.status.status_line else {
        panic!("{:?}", report.status.status_line);
    };
    assert_eq!(command.as_deref(), Some("~/.claude/statusline.sh"));
    let hint = report.status.status_line.chain_hint("roam").unwrap();
    assert!(hint.contains("roam statusline"), "{hint}");
    assert_eq!(StatusLine::Roam.chain_hint("roam"), None);
    assert_eq!(read(&path)["statusLine"], theirs);

    settings::remove(&path).unwrap();
    assert_eq!(
        read(&path),
        json!({ "statusLine": theirs, "disableAllHooks": true })
    );

    // A script that calls roam is still the user's.
    std::fs::write(
        &path,
        json!({ "statusLine": { "type": "command", "command": "git branch | roam statusline" } })
            .to_string(),
    )
    .unwrap();
    assert!(matches!(
        settings::status(&path).unwrap().status_line,
        StatusLine::UserOwned { .. }
    ));
}

#[test]
fn a_users_handler_in_the_same_group_survives() {
    let mut root = json!({ "hooks": { "UserPromptSubmit": [ { "hooks": [
        { "type": "command", "command": "/usr/local/bin/roam agent-hook claude user-prompt-submit", "timeout": 1 },
        { "type": "command", "command": "~/bin/log-prompt" },
        { "type": "command", "command": "roam agent-hook claude user-prompt-submit" }
    ] } ] } });
    settings::apply_install(&mut root, "roam").unwrap();
    assert_eq!(
        root["hooks"]["UserPromptSubmit"],
        json!([ { "hooks": [
            { "type": "command", "command": "roam agent-hook claude user-prompt-submit", "timeout": 5 },
            { "type": "command", "command": "~/bin/log-prompt" }
        ] } ])
    );
    settings::apply_remove(&mut root);
    assert_eq!(
        root,
        json!({ "hooks": { "UserPromptSubmit": [ { "hooks": [ { "type": "command", "command": "~/bin/log-prompt" } ] } ] } })
    );
}

#[test]
fn shapes_roam_does_not_understand_are_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    for bad in [
        "[1, 2]",
        "{ \"hooks\": [] }",
        "{ \"hooks\": { \"SessionStart\": {} } }",
        "{ nope",
    ] {
        std::fs::write(&path, bad).unwrap();
        let err = settings::install(&path, "roam").unwrap_err().to_string();
        assert!(err.contains("settings.json"), "{err}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), bad);
    }
}

#[cfg(unix)]
#[test]
fn a_linked_settings_file_stays_a_link_and_keeps_its_mode() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("default/settings.json");
    std::fs::create_dir_all(real.parent().unwrap()).unwrap();
    std::fs::write(&real, "{}").unwrap();
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
    let link = dir.path().join("settings.json");
    std::os::unix::fs::symlink(&real, &link).unwrap();

    settings::install(&link, "roam").unwrap();
    assert!(
        std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(settings::status(&real).unwrap().complete());
    assert_eq!(
        std::fs::metadata(&real).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn retention() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    let default = settings::retention(&path).unwrap();
    assert_eq!((default.days, default.explicit), (30, false));
    assert_eq!(default.display(), "30 days (default)");
    std::fs::write(&path, "{ \"cleanupPeriodDays\": 90 }").unwrap();
    let set = settings::retention(&path).unwrap();
    assert_eq!(
        (set.days, set.explicit, set.display().as_str()),
        (90, true, "90 days")
    );
    std::fs::write(&path, "{ \"cleanupPeriodDays\": 1 }").unwrap();
    assert_eq!(settings::retention(&path).unwrap().display(), "1 day");
    for bad in ["\"30\"", "0", "2.5", "-1"] {
        std::fs::write(&path, format!("{{ \"cleanupPeriodDays\": {bad} }}")).unwrap();
        assert!(settings::retention(&path).is_err(), "{bad}");
    }
}

// ------------------------------------------------------------------ hooks

/// A daemon that answers from a script.
#[derive(Default)]
struct FakeLink {
    down: bool,
    /// Successive answers to `freshness`; the last one repeats.
    freshness: RefCell<Vec<Freshness>>,
    check: Option<SessionCheck>,
    mise: Option<MiseInstall>,
    registered: RefCell<Vec<SessionRef>>,
    calls: Cell<u32>,
}

impl FakeLink {
    fn answer<T>(&self, value: Option<T>) -> Result<T, LinkError> {
        self.calls.set(self.calls.get() + 1);
        match value {
            Some(value) if !self.down => Ok(value),
            _ => Err(LinkError("not running".into())),
        }
    }
}

impl DaemonLink for FakeLink {
    fn register_session(&self, session: &SessionRef) -> Result<(), LinkError> {
        self.answer(Some(()))?;
        self.registered.borrow_mut().push(session.clone());
        Ok(())
    }
    fn check_session(&self, _: &SessionRef) -> Result<SessionCheck, LinkError> {
        self.answer(self.check.clone())
    }
    fn freshness(&self, _: &Path) -> Result<Freshness, LinkError> {
        let mut answers = self.freshness.borrow_mut();
        let next = if answers.len() > 1 {
            Some(answers.remove(0))
        } else {
            answers.first().cloned()
        };
        self.answer(next)
    }
    fn request_mise_install(&self, _: &Path) -> Result<MiseInstall, LinkError> {
        self.answer(self.mise)
    }
}

const SESSION: &str = "6f1c0a2b-0000-4000-8000-000000000001";

fn stdin(event: &str) -> String {
    json!({
        "session_id": SESSION,
        "transcript_path": "/w/.roam/claude/projects/-w-acme/6f1c0a2b-0000-4000-8000-000000000001.jsonl",
        "cwd": "/w/acme",
        "hook_event_name": event,
        "source": "resume",
        "prompt": "continue",
        "permission_mode": "default",
        "some_future_field": { "x": 1 }
    })
    .to_string()
}

/// Runs a handler and returns its output with the total time slept.
fn run(event: &str, input: &str, link: &FakeLink) -> (HookOutput, Duration) {
    let slept = Cell::new(Duration::ZERO);
    let out = hooks::handle(
        event,
        input,
        link,
        &HookEnv {
            time: &|at| format!("{:02}:{:02}", at / 3600 % 24, at / 60 % 60),
            sleep: &|d| slept.set(slept.get() + d),
            max_wait: Duration::from_secs(2),
            poll: Duration::from_millis(500),
        },
    );
    (out, slept.get())
}

fn synced() -> Freshness {
    Freshness {
        synced: true,
        ..Freshness::default()
    }
}

fn parsed(out: &HookOutput) -> Value {
    assert_eq!(out.exit_code, 0);
    serde_json::from_str(&out.stdout).unwrap()
}

#[test]
fn a_continued_session_blocks_the_prompt() {
    let link = FakeLink {
        check: Some(SessionCheck::Continued {
            machine: "desktop".into(),
            at: 19 * 3600 + 40 * 60,
        }),
        ..FakeLink::default()
    };
    let (out, _) = run("user-prompt-submit", &stdin("UserPromptSubmit"), &link);
    assert_eq!(
        parsed(&out),
        json!({ "decision": "block", "reason": "✋ continued on desktop at 19:40. Exit, then: roam resume 6f1c0a2b" })
    );

    let link = FakeLink {
        check: Some(SessionCheck::Current),
        ..FakeLink::default()
    };
    assert_eq!(
        run("user-prompt-submit", &stdin("UserPromptSubmit"), &link).0,
        HookOutput::pass()
    );
}

#[test]
fn hooks_fail_open_when_the_daemon_is_down() {
    let link = FakeLink {
        down: true,
        ..FakeLink::default()
    };
    let (out, slept) = run("user-prompt-submit", &stdin("UserPromptSubmit"), &link);
    assert_eq!((out, slept), (HookOutput::pass(), Duration::ZERO));
    assert_eq!(link.calls.get(), 1);

    // Session start says so once, asks nothing else and never waits.
    let link = FakeLink {
        down: true,
        ..FakeLink::default()
    };
    let (out, slept) = run("session-start", &stdin("SessionStart"), &link);
    let value = parsed(&out);
    assert!(
        value["systemMessage"]
            .as_str()
            .unwrap()
            .contains("daemon is not running")
    );
    assert!(value.get("decision").is_none() && value.get("continue").is_none());
    assert_eq!((slept, link.calls.get()), (Duration::ZERO, 1));

    // Nothing usable on stdin, or an event roam does not know: pass.
    let link = FakeLink::default();
    for input in [
        "",
        "not json",
        "[]",
        "{}",
        "{\"session_id\": \"\", \"cwd\": \"/w\"}",
    ] {
        assert_eq!(
            run("user-prompt-submit", input, &link).0,
            HookOutput::pass()
        );
        assert_eq!(run("session-start", input, &link).0, HookOutput::pass());
    }
    assert_eq!(run("stop", &stdin("Stop"), &link).0, HookOutput::pass());
    assert_eq!(link.calls.get(), 0);
}

#[test]
fn session_start_registers_and_shows_the_folder_state() {
    let line = "⇅ acme in sync with desktop (1 min ago)";
    let link = FakeLink {
        freshness: RefCell::new(vec![Freshness {
            line: line.into(),
            ..synced()
        }]),
        mise: Some(MiseInstall::UpToDate),
        ..FakeLink::default()
    };
    let (out, slept) = run("session-start", &stdin("SessionStart"), &link);
    assert_eq!(parsed(&out), json!({ "systemMessage": line }));
    assert_eq!(slept, Duration::ZERO);
    let registered = link.registered.borrow();
    assert_eq!(registered.len(), 1);
    assert_eq!(
        (
            registered[0].agent.as_str(),
            registered[0].session_id.as_str()
        ),
        ("claude", SESSION)
    );
    assert_eq!(registered[0].cwd, Path::new("/w/acme"));
    assert!(
        registered[0]
            .transcript
            .as_ref()
            .unwrap()
            .ends_with(format!("{SESSION}.jsonl"))
    );

    // A folder that is not synced and has nothing to install: silence.
    let link = FakeLink {
        freshness: RefCell::new(vec![Freshness::default()]),
        mise: Some(MiseInstall::UpToDate),
        ..FakeLink::default()
    };
    assert_eq!(
        run("session-start", &stdin("SessionStart"), &link).0,
        HookOutput::pass()
    );
}

#[test]
fn session_start_waits_while_files_arrive() {
    // Two polls later everything is here.
    let link = FakeLink {
        freshness: RefCell::new(vec![
            Freshness {
                receiving: 32,
                ..synced()
            },
            Freshness {
                receiving: 5,
                ..synced()
            },
            Freshness {
                line: "✓ in sync with desktop".into(),
                ..synced()
            },
        ]),
        mise: Some(MiseInstall::Installing(2)),
        ..FakeLink::default()
    };
    let (out, slept) = run("session-start", &stdin("SessionStart"), &link);
    assert_eq!(slept, Duration::from_secs(1));
    let value = parsed(&out);
    assert_eq!(
        value["systemMessage"],
        "✓ in sync with desktop\n⇣ mise: installing 2 tools"
    );
    assert_eq!(value["hookSpecificOutput"]["hookEventName"], "SessionStart");
    assert!(
        value["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains("mise")
    );

    // Still arriving after the longest wait: carry on, and warn both the
    // user and Claude that the folder is behind and a peer is stale.
    let link = FakeLink {
        freshness: RefCell::new(vec![Freshness {
            receiving: 12,
            stale: Some(StalePeer {
                machine: "desktop".into(),
                since: 18 * 3600 + 2 * 60,
            }),
            conflicts: 1,
            line: "⇣ 12 files from desktop".into(),
            ..synced()
        }]),
        ..FakeLink::default()
    };
    let (out, slept) = run("session-start", &stdin("SessionStart"), &link);
    assert_eq!(slept, Duration::from_secs(2));
    let value = parsed(&out);
    assert_eq!(
        value["systemMessage"],
        "⇣ 12 files still arriving: this folder may be behind\n\
         ⚠ desktop disconnected at 18:02 without a handoff. It may have newer work.\n\
         ⚠ 1 conflict: roam conflicts"
    );
    let context = value["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(
        context.contains("still arriving") && context.contains("\"desktop\" went offline"),
        "{context}"
    );
    assert!(value.get("decision").is_none());
}

// ------------------------------------------------------------ status line

#[test]
fn status_line_from_claude_stdin() {
    let input = json!({
        "cwd": "/w/old-name",
        "session_id": SESSION,
        "model": { "id": "m", "display_name": "M" },
        "workspace": { "current_dir": "/w/acme", "project_dir": "/w" },
        "version": "2.1.335"
    })
    .to_string();
    assert_eq!(statusline::directory(&input).unwrap(), Path::new("/w/acme"));
    assert_eq!(
        statusline::directory("{\"cwd\": \"/w\"}").unwrap(),
        Path::new("/w")
    );

    let link = FakeLink {
        freshness: RefCell::new(vec![Freshness {
            receiving: 12,
            ..synced()
        }]),
        ..FakeLink::default()
    };
    assert_eq!(statusline::statusline(&input, &link, 0), "⇣ 12");
    let link = FakeLink {
        down: true,
        ..FakeLink::default()
    };
    assert_eq!(statusline::statusline(&input, &link, 0), "⚠ roam off");
    assert_eq!(statusline::statusline("garbage", &link, 0), "");
    assert_eq!(link.calls.get(), 1);
}
