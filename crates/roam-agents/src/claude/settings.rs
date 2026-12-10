//! roam's entries in a Claude Code settings file (per profile:
//! `<profile home>/settings.json`), and the retention setting.
//!
//! The schema relied on (Claude Code 2.1.335):
//!
//! ```json
//! {
//!   "hooks": {
//!     "SessionStart": [
//!       { "matcher": "…", "hooks": [ { "type": "command", "command": "…", "timeout": 20 } ] }
//!     ]
//!   },
//!   "statusLine": { "type": "command", "command": "…" },
//!   "cleanupPeriodDays": 30
//! }
//! ```
//!
//! A matcher group without `matcher` fires on every occurrence of the
//! event. roam adds its own group and only ever touches handlers whose
//! command is `<…/roam> agent-hook claude <event>`, so the user's hooks,
//! their order and every other key stay as they were.

use crate::error::{Error, Result};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

/// `(hook event, roam event argument, timeout in seconds)`.
///
/// Session start may wait for files to arrive; the prompt check must be
/// quick. Both timeouts only bound a hook that hangs: Claude Code cancels
/// it and carries on.
pub const HOOKS: &[(&str, &str, u64)] = &[
    ("SessionStart", "session-start", 20),
    ("UserPromptSubmit", "user-prompt-submit", 5),
];

/// Claude Code's default for `cleanupPeriodDays`.
pub const DEFAULT_CLEANUP_PERIOD_DAYS: u64 = 30;

/// Who owns the settings file's `statusLine`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatusLine {
    /// None is set.
    Absent,
    /// roam's.
    Roam,
    /// The user's own; roam leaves it alone.
    UserOwned {
        /// Their command, when it is a command status line.
        command: Option<String>,
    },
}

impl StatusLine {
    /// How to show roam's state in a status line the user owns.
    pub fn chain_hint(&self, roam: &str) -> Option<String> {
        match self {
            StatusLine::UserOwned { .. } => Some(format!(
                "your status line is kept. To add roam's state to it, pass the same stdin JSON \
                 to `{} statusline` from your script and print its output, for example: \
                 input=$(cat); …; printf '%s' \"$input\" | {} statusline",
                quote(roam),
                quote(roam)
            )),
            _ => None,
        }
    }
}

/// What a settings file holds of roam's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// The hook events (`SessionStart`, …) that have roam's handler.
    pub installed: Vec<String>,
    pub status_line: StatusLine,
    /// `disableAllHooks` is true: the hooks are there but will not run.
    pub hooks_disabled: bool,
}

impl Status {
    /// Every hook in [`HOOKS`] is installed.
    pub fn complete(&self) -> bool {
        HOOKS
            .iter()
            .all(|(event, _, _)| self.installed.iter().any(|e| e == event))
    }
}

/// The result of [`install`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallReport {
    /// Whether the file was written.
    pub changed: bool,
    pub status: Status,
}

/// Add roam's hooks to `settings`, and its status line when the user has
/// none. `roam` is how to call roam from the hook: `roam`, or an absolute
/// path when it may not be on Claude Code's `PATH`. Idempotent; a missing
/// file is created. A handler from an earlier install is updated in place.
pub fn install(settings: &Path, roam: &str) -> Result<InstallReport> {
    let (target, original) = read(settings)?;
    let mut root = original.clone();
    apply_install(&mut root, roam).map_err(|message| Error::Settings {
        path: settings.to_path_buf(),
        message,
    })?;
    let changed = root != original;
    if changed {
        write(&target, &root)?;
    }
    Ok(InstallReport {
        changed,
        status: status_of(&root),
    })
}

/// Remove roam's hooks and status line from `settings`. Returns whether the
/// file changed. Everything of the user's stays.
pub fn remove(settings: &Path) -> Result<bool> {
    if !settings.exists() {
        return Ok(false);
    }
    let (target, original) = read(settings)?;
    let mut root = original.clone();
    apply_remove(&mut root);
    let changed = root != original;
    if changed {
        write(&target, &root)?;
    }
    Ok(changed)
}

/// What `settings` holds of roam's. A missing file holds nothing.
pub fn status(settings: &Path) -> Result<Status> {
    Ok(status_of(&read(settings)?.1))
}

/// How long a profile keeps transcripts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retention {
    /// Days before Claude Code deletes a transcript.
    pub days: u64,
    /// False when the settings file doesn't set it and the default applies.
    pub explicit: bool,
}

impl Retention {
    /// `30 days (default)` / `90 days`, for `roam doctor`.
    pub fn display(&self) -> String {
        let unit = if self.days == 1 { "day" } else { "days" };
        let note = if self.explicit { "" } else { " (default)" };
        format!("{} {unit}{note}", self.days)
    }
}

/// `cleanupPeriodDays` of a profile's settings file. A missing file or key
/// is the default, 30 days; a value Claude Code would reject is an error.
/// Deletions sync, so the shortest retention among machines wins.
pub fn retention(settings: &Path) -> Result<Retention> {
    let (_, root) = read(settings)?;
    match root.get("cleanupPeriodDays") {
        None | Some(Value::Null) => Ok(Retention {
            days: DEFAULT_CLEANUP_PERIOD_DAYS,
            explicit: false,
        }),
        Some(value) => match value.as_u64().filter(|days| *days >= 1) {
            Some(days) => Ok(Retention {
                days,
                explicit: true,
            }),
            None => Err(Error::Settings {
                path: settings.to_path_buf(),
                message: format!("cleanupPeriodDays: expected a whole number of days, got {value}"),
            }),
        },
    }
}

// ------------------------------------------------------------ pure editing

/// The command of roam's handler for an event argument.
pub fn hook_command(roam: &str, event: &str) -> String {
    format!("{} agent-hook claude {event}", quote(roam))
}

/// The command of roam's status line.
pub fn statusline_command(roam: &str) -> String {
    format!("{} statusline", quote(roam))
}

/// [`install`] on parsed settings. `Err` when a key roam needs has a shape
/// it will not rewrite.
pub fn apply_install(root: &mut Value, roam: &str) -> std::result::Result<(), String> {
    let root = root
        .as_object_mut()
        .ok_or("the settings file is not a JSON object")?;
    let hooks = root.entry("hooks").or_insert_with(|| json!({}));
    let hooks = hooks
        .as_object_mut()
        .ok_or("\"hooks\" is not an object; fix it, then run this again")?;
    for (event, argument, timeout) in HOOKS {
        let wanted = json!({
            "type": "command",
            "command": hook_command(roam, argument),
            "timeout": timeout,
        });
        let groups = hooks.entry(*event).or_insert_with(|| json!([]));
        let groups = groups.as_array_mut().ok_or_else(|| {
            format!("\"hooks.{event}\" is not an array; fix it, then run this again")
        })?;
        let mut found = false;
        let mut dropped = false;
        for group in groups.iter_mut() {
            let Some(handlers) = group.get_mut("hooks").and_then(Value::as_array_mut) else {
                continue;
            };
            // One handler per event: update the first, drop repeats.
            handlers.retain_mut(|handler| {
                if !is_roam_hook(handler, argument) {
                    return true;
                }
                if found {
                    dropped = true;
                    return false;
                }
                found = true;
                *handler = wanted.clone();
                true
            });
        }
        if dropped {
            groups.retain(|group| !is_emptied_group(group));
        }
        if !found {
            groups.push(json!({ "hooks": [wanted] }));
        }
    }
    match status_line_of(root) {
        StatusLine::Absent | StatusLine::Roam => {
            root.insert(
                "statusLine".to_string(),
                json!({ "type": "command", "command": statusline_command(roam) }),
            );
        }
        StatusLine::UserOwned { .. } => {}
    }
    Ok(())
}

/// [`remove`] on parsed settings.
pub fn apply_remove(root: &mut Value) {
    let Some(root) = root.as_object_mut() else {
        return;
    };
    if let Some(hooks) = root.get_mut("hooks").and_then(Value::as_object_mut) {
        for (event, argument, _) in HOOKS {
            let Some(groups) = hooks.get_mut(*event).and_then(Value::as_array_mut) else {
                continue;
            };
            let mut removed = false;
            for group in groups.iter_mut() {
                if let Some(handlers) = group.get_mut("hooks").and_then(Value::as_array_mut) {
                    let before = handlers.len();
                    handlers.retain(|handler| !is_roam_hook(handler, argument));
                    removed |= handlers.len() != before;
                }
            }
            if removed {
                groups.retain(|group| !is_emptied_group(group));
                if groups.is_empty() {
                    hooks.shift_remove(*event);
                }
            }
        }
        if hooks.is_empty() {
            root.shift_remove("hooks");
        }
    }
    if status_line_of(root) == StatusLine::Roam {
        root.shift_remove("statusLine");
    }
}

/// A group left with no handlers and nothing but `hooks`/`matcher`: one
/// roam emptied. The user's own empty groups have the same shape and do
/// nothing, so dropping them changes no behavior.
fn is_emptied_group(group: &Value) -> bool {
    group
        .get("hooks")
        .and_then(Value::as_array)
        .is_some_and(Vec::is_empty)
}

fn status_of(root: &Value) -> Status {
    let empty = Map::new();
    let root = root.as_object().unwrap_or(&empty);
    let installed = HOOKS
        .iter()
        .filter(|(event, argument, _)| {
            root.get("hooks")
                .and_then(|hooks| hooks.get(*event))
                .and_then(Value::as_array)
                .is_some_and(|groups| {
                    groups
                        .iter()
                        .filter_map(|group| group.get("hooks").and_then(Value::as_array))
                        .flatten()
                        .any(|handler| is_roam_hook(handler, argument))
                })
        })
        .map(|(event, _, _)| event.to_string())
        .collect();
    Status {
        installed,
        status_line: status_line_of(root),
        hooks_disabled: root.get("disableAllHooks") == Some(&Value::Bool(true)),
    }
}

fn status_line_of(root: &Map<String, Value>) -> StatusLine {
    match root.get("statusLine") {
        None | Some(Value::Null) => StatusLine::Absent,
        Some(line) => {
            let command = line.get("command").and_then(Value::as_str);
            if command.is_some_and(|command| is_roam_command(command, "statusline")) {
                StatusLine::Roam
            } else {
                StatusLine::UserOwned {
                    command: command.map(str::to_string),
                }
            }
        }
    }
}

fn is_roam_hook(handler: &Value, argument: &str) -> bool {
    handler
        .get("command")
        .and_then(Value::as_str)
        .is_some_and(|command| is_roam_command(command, &format!("agent-hook claude {argument}")))
}

/// Is `command` exactly `<roam> <arguments>`, where `<roam>` is `roam` or a
/// path to it, quoted or not? A user's wrapper script is not roam's.
fn is_roam_command(command: &str, arguments: &str) -> bool {
    let Some(program) = command
        .trim()
        .strip_suffix(arguments)
        .and_then(|rest| rest.strip_suffix(' '))
    else {
        return false;
    };
    let program = program.trim();
    let program = program
        .strip_prefix('\'')
        .and_then(|p| p.strip_suffix('\''))
        .unwrap_or(program);
    !program.contains(['|', ';', '&', '$', '`'])
        && Path::new(program)
            .file_name()
            .is_some_and(|name| name == "roam")
}

/// Quote a program path for the shell Claude Code runs commands in.
fn quote(program: &str) -> String {
    let plain = !program.is_empty()
        && program
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '+' | '~'));
    if plain {
        program.to_string()
    } else {
        format!("'{}'", program.replace('\'', "'\\''"))
    }
}

// --------------------------------------------------------------- file I/O

/// The file to write (a link's target, so an inherited settings file stays
/// a link) and its content. A missing or empty file is `{}`.
fn read(settings: &Path) -> Result<(PathBuf, Value)> {
    let target = std::fs::canonicalize(settings).unwrap_or_else(|_| settings.to_path_buf());
    let text = match std::fs::read_to_string(&target) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(Error::io(settings, e)),
    };
    if text.trim().is_empty() {
        return Ok((target, json!({})));
    }
    let root: Value = serde_json::from_str(&text).map_err(|e| Error::Settings {
        path: settings.to_path_buf(),
        message: format!("invalid JSON: {e}"),
    })?;
    if !root.is_object() {
        return Err(Error::Settings {
            path: settings.to_path_buf(),
            message: "the settings file is not a JSON object".to_string(),
        });
    }
    Ok((target, root))
}

fn write(target: &Path, root: &Value) -> Result<()> {
    let mut text = serde_json::to_string_pretty(root).map_err(|e| Error::Settings {
        path: target.to_path_buf(),
        message: e.to_string(),
    })?;
    text.push('\n');
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(target)
            .ok()
            .map(|m| m.permissions().mode() & 0o777)
    };
    #[cfg(not(unix))]
    let mode = None;
    roam_core::config::write_atomic_mode(target, text.as_bytes(), mode)?;
    Ok(())
}
