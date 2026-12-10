//! Does another program (the transport, Syncthing) start at login?
//! DESIGN.md §15: "the transport runs and starts at login".
//!
//! The usual ways on macOS:
//! - a launchd agent: Homebrew's `homebrew.mxcl.<program>` or one the user
//!   wrote, in a LaunchAgents folder;
//! - an app (`Syncthing.app`) registered as a login item. Only the old kind
//!   of login item can be listed (through System Events); items registered
//!   with `SMAppService` cannot be read without root. Some apps keep their
//!   own switch in their defaults (Syncthing.app: `StartAtLogin` under
//!   `com.github.xor-gate.syncthing-macosx`), which is read first. An
//!   installed app with no such switch that is not in the list gives
//!   "unknown", not "no".

use crate::notify::OSASCRIPT;
use crate::plist::Value;
use crate::runner::Cmd;
use std::path::{Path, PathBuf};

/// A launchd job file as far as this module needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Agent {
    pub label: String,
    /// `Program` and every element of `ProgramArguments`.
    pub words: Vec<String>,
    /// `RunAtLoad` or `KeepAlive`: launchd starts it when the user logs in.
    pub starts_at_load: bool,
    /// The plist's own `Disabled` key.
    pub disabled: bool,
}

impl Agent {
    /// From a parsed plist; `file_stem` is the label when the file has none.
    pub fn from_plist(plist: &Value, file_stem: &str) -> Agent {
        let mut words = Vec::new();
        if let Some(program) = plist.get("Program").and_then(Value::as_str) {
            words.push(program.to_string());
        }
        if let Some(args) = plist.get("ProgramArguments").and_then(Value::as_array) {
            words.extend(args.iter().filter_map(Value::as_str).map(str::to_string));
        }
        let flag = |key: &str| match plist.get(key) {
            Some(Value::Bool(on)) => *on,
            // `KeepAlive` may be a dict of conditions.
            Some(Value::Dict(_)) => true,
            _ => false,
        };
        Agent {
            label: plist
                .get("Label")
                .and_then(Value::as_str)
                .unwrap_or(file_stem)
                .to_string(),
            words,
            starts_at_load: flag("RunAtLoad") || flag("KeepAlive"),
            disabled: plist.get("Disabled").and_then(Value::as_bool) == Some(true),
        }
    }

    /// Whether this job is `program`'s: by label (`syncthing`,
    /// `homebrew.mxcl.syncthing`, `net.syncthing.syncthing`) or because it
    /// runs an executable of that name. Case does not matter.
    pub fn runs(&self, program: &str) -> bool {
        let program = program.to_lowercase();
        let label = self.label.to_lowercase();
        label == program
            || label.rsplit('.').next() == Some(program.as_str())
            || self.words.iter().any(|word| {
                Path::new(word)
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().to_lowercase() == program)
            })
    }
}

/// `<Program>.app` in one of `app_dirs`, whatever the case.
pub fn find_app(app_dirs: &[PathBuf], program: &str) -> Option<PathBuf> {
    let wanted = format!("{}.app", program.to_lowercase());
    app_dirs.iter().find_map(|dir| {
        std::fs::read_dir(dir).ok()?.flatten().find_map(|entry| {
            (entry.file_name().to_string_lossy().to_lowercase() == wanted).then(|| entry.path())
        })
    })
}

const DEFAULTS: &str = "/usr/bin/defaults";

/// The keys apps use in their own defaults for "open at login".
pub const APP_LOGIN_KEYS: [&str; 2] = ["StartAtLogin", "LaunchAtLogin"];

/// The bundle identifier in `<app>/Contents/Info.plist` (XML plists only).
pub fn bundle_id(app: &Path) -> Option<String> {
    let text = std::fs::read_to_string(app.join("Contents/Info.plist")).ok()?;
    let id = crate::plist::parse(&text)?
        .get("CFBundleIdentifier")?
        .as_str()?
        .trim()
        .to_string();
    (!id.is_empty()).then_some(id)
}

/// Reads one key of an app's defaults: `defaults read <bundle id> <key>`.
pub fn app_default_cmd(bundle_id: &str, key: &str) -> Cmd {
    Cmd::new(DEFAULTS, ["read", bundle_id, key])
}

/// `defaults read` prints a boolean as `1` or `0`.
pub fn parse_default_bool(stdout: &str) -> Option<bool> {
    match stdout.trim() {
        "1" | "true" | "YES" => Some(true),
        "0" | "false" | "NO" => Some(false),
        _ => None,
    }
}

/// Asks System Events for the names of the login items. macOS may ask the
/// user once to allow this; the script gives up after a few seconds.
pub fn login_items_cmd() -> Cmd {
    Cmd::new(
        OSASCRIPT,
        [
            "-e",
            "with timeout of 5 seconds",
            "-e",
            "tell application \"System Events\" to get the name of every login item",
            "-e",
            "end timeout",
        ],
    )
}

/// `Syncthing, Docker, Rectangle` → the names.
pub fn parse_login_items(stdout: &str) -> Vec<String> {
    stdout
        .trim()
        .split(", ")
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect()
}

/// Whether `items` (from [`parse_login_items`]) names `program`.
pub fn is_login_item(items: &[String], program: &str) -> bool {
    let program = program.to_lowercase();
    items.iter().any(|item| item.to_lowercase() == program)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plist;

    #[test]
    fn app_defaults() {
        let tmp = tempfile::tempdir().unwrap();
        let app = tmp.path().join("Syncthing.app");
        assert_eq!(bundle_id(&app), None);
        std::fs::create_dir_all(app.join("Contents")).unwrap();
        std::fs::write(
            app.join("Contents/Info.plist"),
            "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict>\
             <key>CFBundleIdentifier</key><string>com.github.xor-gate.syncthing-macosx</string>\
             </dict></plist>",
        )
        .unwrap();
        assert_eq!(
            bundle_id(&app).as_deref(),
            Some("com.github.xor-gate.syncthing-macosx")
        );
        assert_eq!(
            app_default_cmd("a.b", "StartAtLogin").display(),
            "/usr/bin/defaults read a.b StartAtLogin"
        );
        assert_eq!(parse_default_bool("1\n"), Some(true));
        assert_eq!(parse_default_bool("0\n"), Some(false));
        assert_eq!(parse_default_bool(""), None);
        assert_eq!(parse_default_bool("{ x = 1; }"), None);
    }

    fn agent(xml_body: &str, stem: &str) -> Agent {
        let xml = format!("<plist version=\"1.0\"><dict>{xml_body}</dict></plist>");
        Agent::from_plist(&plist::parse(&xml).unwrap(), stem)
    }

    #[test]
    fn homebrew_service() {
        let a = Agent::from_plist(
            &plist::parse(plist::tests::HOMEBREW_SYNCTHING).unwrap(),
            "homebrew.mxcl.syncthing",
        );
        assert_eq!(a.label, "homebrew.mxcl.syncthing");
        assert!(a.starts_at_load && !a.disabled);
        assert!(a.runs("syncthing"));
        assert!(a.runs("Syncthing"));
        assert!(a.runs("homebrew.mxcl.syncthing"));
        assert!(!a.runs("sync"));
        assert!(!a.runs("mise"));
    }

    #[test]
    fn user_agents() {
        // Found by executable, through `env`, label taken from the file.
        let a = agent(
            "<key>ProgramArguments</key><array><string>/usr/bin/env</string>\
             <string>/usr/local/bin/Syncthing</string><string>serve</string></array>\
             <key>KeepAlive</key><true/>",
            "me.sync",
        );
        assert_eq!(a.label, "me.sync");
        assert!(a.runs("syncthing") && a.starts_at_load);

        let a = agent(
            "<key>Label</key><string>me.sync</string>\
             <key>Program</key><string>/usr/local/bin/syncthing</string>\
             <key>RunAtLoad</key><false/><key>Disabled</key><true/>",
            "x",
        );
        assert!(a.runs("syncthing") && !a.starts_at_load && a.disabled);

        // An argument that merely mentions the name does not count.
        let a = agent(
            "<key>Label</key><string>me.backup</string>\
             <key>ProgramArguments</key><array><string>/bin/sh</string>\
             <string>/Users/me/syncthing-data/backup.sh</string></array>",
            "x",
        );
        assert!(!a.runs("syncthing"));
    }

    #[test]
    fn login_items() {
        let items = parse_login_items("Syncthing, Docker, Rectangle\n");
        assert_eq!(items, ["Syncthing", "Docker", "Rectangle"]);
        assert!(is_login_item(&items, "syncthing"));
        assert!(!is_login_item(&items, "sync"));
        assert!(parse_login_items("\n").is_empty());
    }

    #[test]
    fn finds_apps() {
        let tmp = tempfile::tempdir().unwrap();
        let apps = tmp.path().join("Applications");
        std::fs::create_dir_all(apps.join("Syncthing.app")).unwrap();
        let dirs = [tmp.path().join("missing"), apps.clone()];
        assert_eq!(
            find_app(&dirs, "syncthing"),
            Some(apps.join("Syncthing.app"))
        );
        assert_eq!(find_app(&dirs, "docker"), None);
    }
}
