//! `roam agent-hook claude <event>`: pure functions from Claude Code's
//! stdin JSON and a [`DaemonLink`] to what the hook prints and its exit
//! code. The CLI reads stdin, calls [`handle`], writes `stdout` and exits.
//!
//! The contract relied on (Claude Code 2.1.335 hooks reference):
//! - stdin carries `session_id`, `transcript_path`, `cwd` and
//!   `hook_event_name`; SessionStart adds `source` (`startup`, `resume`,
//!   `clear`, `compact`, `fork`), UserPromptSubmit adds `prompt`.
//! - Exit 0 with one JSON object on stdout is structured output.
//!   `systemMessage` is shown to the user. For SessionStart,
//!   `hookSpecificOutput.additionalContext` is added to Claude's context
//!   (plain stdout would be too, but the user would not see it).
//! - UserPromptSubmit blocks a prompt with `{"decision":"block",
//!   "reason":…}`; the reason is shown to the user and not added to
//!   context, followed by the original prompt so it is not lost.
//! - A hook that fails, prints nothing or times out lets the action go
//!   ahead, so every problem here ends in "print nothing, exit 0".
//!
//! A hook never blocks the user because roam is unwell: when the daemon
//! cannot be asked the prompt goes through.

use crate::claude::AGENT;
use crate::index::short_id;
use crate::link::{DaemonLink, Freshness, MiseInstall, SessionCheck, SessionRef};
use serde::Deserialize;
use serde_json::json;
use std::path::PathBuf;
use std::time::Duration;

/// What the hook process prints and returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookOutput {
    /// Written to stdout as is; empty means nothing.
    pub stdout: String,
    pub exit_code: i32,
}

impl HookOutput {
    /// Nothing to say: the action goes ahead.
    pub fn pass() -> HookOutput {
        HookOutput {
            stdout: String::new(),
            exit_code: 0,
        }
    }

    fn json(value: serde_json::Value) -> HookOutput {
        HookOutput {
            stdout: format!("{value}\n"),
            exit_code: 0,
        }
    }
}

/// The parts of the hook's surroundings that are not the daemon, so tests
/// need no clock and never sleep.
pub struct HookEnv<'a> {
    /// A local `HH:MM` for a Unix time.
    pub time: &'a dyn Fn(i64) -> String,
    /// Wait this long (`std::thread::sleep` in the CLI).
    pub sleep: &'a dyn Fn(Duration),
    /// The longest session start waits for files that are still arriving.
    pub max_wait: Duration,
    /// How often it asks again while waiting.
    pub poll: Duration,
}

/// Defaults for [`HookEnv::max_wait`] and [`HookEnv::poll`]. The wait stays
/// well under the hook's timeout in the settings file.
pub const DEFAULT_MAX_WAIT: Duration = Duration::from_secs(8);
pub const DEFAULT_POLL: Duration = Duration::from_millis(500);

/// The stdin fields roam uses. Unknown fields are ignored.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct HookInput {
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub transcript_path: Option<PathBuf>,
    #[serde(default)]
    pub cwd: Option<PathBuf>,
    #[serde(default)]
    pub hook_event_name: Option<String>,
    /// SessionStart: how the session started.
    #[serde(default)]
    pub source: Option<String>,
}

impl HookInput {
    pub fn parse(stdin: &str) -> Option<HookInput> {
        serde_json::from_str(stdin).ok()
    }

    /// The session, when stdin names one and its directory.
    fn session(&self) -> Option<SessionRef> {
        Some(SessionRef {
            agent: AGENT.to_string(),
            session_id: self.session_id.clone().filter(|id| !id.is_empty())?,
            transcript: self.transcript_path.clone(),
            cwd: self.cwd.clone()?,
        })
    }
}

/// Run the handler for `event` (`session-start`, `user-prompt-submit`).
/// An unknown event or unreadable stdin passes.
pub fn handle(event: &str, stdin: &str, link: &dyn DaemonLink, env: &HookEnv) -> HookOutput {
    let Some(input) = HookInput::parse(stdin) else {
        return HookOutput::pass();
    };
    match event {
        "session-start" => session_start(&input, link, env),
        "user-prompt-submit" => user_prompt_submit(&input, link, env),
        _ => HookOutput::pass(),
    }
}

/// SessionStart: register the session with the daemon, wait briefly while
/// files are still arriving, say what state the folder is in and ask for
/// missing mise tools. Never blocks: Claude Code cannot be stopped here,
/// and should not be.
pub fn session_start(input: &HookInput, link: &dyn DaemonLink, env: &HookEnv) -> HookOutput {
    let Some(session) = input.session() else {
        return HookOutput::pass();
    };
    if link.register_session(&session).is_err() {
        // Fail open, but not silently: an outage nobody sees is how
        // machines drift apart.
        return HookOutput::json(json!({
            "systemMessage": "⚠ roam: the daemon is not running, so sync state is unknown (roam doctor)",
        }));
    }

    let mut user = Vec::new();
    let mut context = Vec::new();
    if let Ok(mut fresh) = link.freshness(&session.cwd) {
        let mut waited = Duration::ZERO;
        while fresh.synced && fresh.receiving > 0 && waited < env.max_wait && !env.poll.is_zero() {
            (env.sleep)(env.poll);
            waited += env.poll;
            match link.freshness(&session.cwd) {
                Ok(next) => fresh = next,
                Err(_) => break,
            }
        }
        describe(&fresh, env, &mut user, &mut context);
    }
    if let Ok(MiseInstall::Installing(count)) = link.request_mise_install(&session.cwd) {
        user.push(format!(
            "⇣ mise: installing {}",
            plural(count.into(), "tool")
        ));
        context.push(
            "Some tools this folder declares in its mise config are still being installed."
                .to_string(),
        );
    }

    if user.is_empty() && context.is_empty() {
        return HookOutput::pass();
    }
    let mut out = serde_json::Map::new();
    if !user.is_empty() {
        out.insert("systemMessage".to_string(), json!(user.join("\n")));
    }
    if !context.is_empty() {
        out.insert(
            "hookSpecificOutput".to_string(),
            json!({ "hookEventName": "SessionStart", "additionalContext": context.join(" ") }),
        );
    }
    HookOutput::json(serde_json::Value::Object(out))
}

/// What to tell the user (`user`) and Claude (`context`, as plain facts)
/// about the folder's state.
fn describe(fresh: &Freshness, env: &HookEnv, user: &mut Vec<String>, context: &mut Vec<String>) {
    if !fresh.synced {
        return;
    }
    let behind = fresh.receiving > 0;
    if behind {
        user.push(format!(
            "⇣ {} still arriving: this folder may be behind",
            plural(fresh.receiving, "file")
        ));
        context.push(
            "Files in this folder are still arriving from another machine, so some may be out of date."
                .to_string(),
        );
    }
    if !behind && !fresh.line.is_empty() {
        // The daemon's own line already covers a stale peer and conflicts.
        user.push(fresh.line.clone());
    } else {
        if let Some(stale) = &fresh.stale {
            user.push(format!(
                "⚠ {} disconnected at {} without a handoff. It may have newer work.",
                stale.machine,
                (env.time)(stale.since)
            ));
        }
        if fresh.conflicts > 0 {
            user.push(format!(
                "⚠ {}: roam conflicts",
                plural(fresh.conflicts, "conflict")
            ));
        }
    }
    if let Some(stale) = &fresh.stale {
        context.push(format!(
            "The machine \"{}\" went offline without handing off, so this folder may be missing its newest work.",
            stale.machine
        ));
    }
}

/// UserPromptSubmit: block the prompt when the session was continued on
/// another machine after it was loaded here.
pub fn user_prompt_submit(input: &HookInput, link: &dyn DaemonLink, env: &HookEnv) -> HookOutput {
    let Some(session) = input.session() else {
        return HookOutput::pass();
    };
    match link.check_session(&session) {
        Ok(SessionCheck::Continued { machine, at }) => HookOutput::json(json!({
            "decision": "block",
            "reason": continued_message(&machine, &(env.time)(at), &session.session_id),
        })),
        Ok(SessionCheck::Current) | Err(_) => HookOutput::pass(),
    }
}

/// `✋ continued on desktop at 19:40. Exit, then: roam resume 6f1c0a2b`.
///
/// Exiting is needed: `/resume` of the session already open in the window
/// does not read the transcript again (found on real machines).
pub fn continued_message(machine: &str, time: &str, session_id: &str) -> String {
    format!(
        "✋ continued on {machine} at {time}. Exit, then: roam resume {}",
        short_id(session_id)
    )
}

pub(crate) fn plural(count: u64, noun: &str) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}
