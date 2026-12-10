//! Claude Code wiring (DESIGN.md §9): the context's environment goes into
//! `<context>/.claude/settings.local.json` under `"env"`, so the shell
//! commands the agent runs get the context's profiles.
//!
//! The file is the user's too. roam keeps every other key and the key
//! order, and writes nothing roam-specific into it. What roam wrote is
//! recorded in a small tracking file, `<context>/.roam/local/claude-env.json`
//! (per machine, never synced), and only those variables are ever removed:
//! a variable the user set, or changed after roam set it, is left alone.

use crate::env::{Environment, GIT_OPTIONAL_LOCKS};
use crate::util::{other, read_optional, remove_file_if_exists, write_if_changed};
use roam_core::{Error, Result, paths};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The adapter name of Claude Code.
pub const TOOL: &str = "claude";
/// The settings file, relative to the context. Git repos need it in
/// `.git/info/exclude` (see `gitexclude`).
pub const SETTINGS_REL: &str = ".claude/settings.local.json";
/// The tracking file, relative to the context's `.roam` folder.
pub const TRACKING_REL: &str = "local/claude-env.json";

pub fn settings_path(context_root: &Path) -> PathBuf {
    context_root.join(SETTINGS_REL)
}

/// `<context>/.roam/local/claude-env.json`: the variables roam wrote into
/// the settings file, with the values it wrote. It must never sync:
/// `classes::sync_root_rules` keeps `.roam/local/` on the machine.
pub fn tracking_path(context_root: &Path) -> PathBuf {
    context_root.join(paths::ROAM_DIR).join(TRACKING_REL)
}

/// The variables to put in the settings file for an environment: every
/// tool's except Claude Code's own (the running agent already has its
/// profile, and `roam run --as claude=…` must stay in charge of it), plus
/// `GIT_OPTIONAL_LOCKS=0`. Empty when no other tool has a profile here.
pub fn settings_env(env: &Environment) -> BTreeMap<String, String> {
    let mut vars = env.clone().without_tool(TOOL).vars();
    if !vars.is_empty() {
        vars.insert(
            GIT_OPTIONAL_LOCKS.0.to_string(),
            GIT_OPTIONAL_LOCKS.1.to_string(),
        );
    }
    vars
}

/// What the tracking file says roam wrote: name → value. A missing or
/// damaged file means roam owns nothing.
fn read_tracking(tracking: &Path) -> BTreeMap<String, String> {
    read_optional(tracking)
        .ok()
        .flatten()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn write_tracking(tracking: &Path, written: &BTreeMap<String, String>) -> Result<()> {
    if written.is_empty() {
        remove_file_if_exists(tracking)?;
        return Ok(());
    }
    let mut text = serde_json::to_string_pretty(written).map_err(|e| Error::Json {
        path: tracking.to_path_buf(),
        message: e.to_string(),
    })?;
    text.push('\n');
    write_if_changed(tracking, &text)?;
    Ok(())
}

/// Make `"env"` in the settings file carry `desired`.
///
/// - Every variable in `desired` is set.
/// - A variable roam wrote earlier (per the tracking file) that is no longer
///   wanted is removed, but only if it still has the value roam wrote.
/// - Everything else in the file stays.
///
/// Returns whether the settings file changed. When that leaves `"env"`
/// empty the key is removed, and a file left with no keys at all is
/// deleted. The tracking file is updated to `desired`.
pub fn merge_env(
    settings: &Path,
    tracking: &Path,
    desired: &BTreeMap<String, String>,
) -> Result<bool> {
    let written = read_tracking(tracking);
    let existing = read_optional(settings)?;
    if existing.is_none() && desired.is_empty() {
        write_tracking(tracking, desired)?;
        return Ok(false);
    }
    let mut root: Map<String, Value> = match &existing {
        Some(text) if !text.trim().is_empty() => {
            match serde_json::from_str::<Value>(text).map_err(|e| Error::Json {
                path: settings.to_path_buf(),
                message: e.to_string(),
            })? {
                Value::Object(map) => map,
                _ => return Err(other(format!("{}: not a JSON object", settings.display()))),
            }
        }
        _ => Map::new(),
    };

    let mut env = match root.get("env") {
        Some(Value::Object(map)) => map.clone(),
        None | Some(Value::Null) => Map::new(),
        Some(_) => {
            return Err(other(format!(
                "{}: \"env\" is not an object",
                settings.display()
            )));
        }
    };
    let before = env.clone();
    env.retain(|name, value| {
        desired.contains_key(name) || written.get(name).map(String::as_str) != value.as_str()
    });
    for (name, value) in desired {
        env.insert(name.clone(), Value::String(value.clone()));
    }
    let changed = env != before;
    if changed {
        if env.is_empty() {
            root.shift_remove("env");
        } else {
            // Replacing an existing key keeps its position in the file.
            root.insert("env".to_string(), Value::Object(env));
        }
        if root.is_empty() {
            remove_file_if_exists(settings)?;
        } else {
            let mut text =
                serde_json::to_string_pretty(&Value::Object(root)).map_err(|e| Error::Json {
                    path: settings.to_path_buf(),
                    message: e.to_string(),
                })?;
            text.push('\n');
            write_if_changed(settings, &text)?;
        }
    }
    // After the settings file: if this write is lost, the next merge sets
    // the same variables again and records them.
    write_tracking(tracking, desired)?;
    Ok(changed)
}

/// Remove the variables roam wrote from the settings file.
pub fn remove_env(settings: &Path, tracking: &Path) -> Result<bool> {
    merge_env(settings, tracking, &BTreeMap::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn read(path: &Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn merges_without_clobbering_and_removes_only_what_roam_wrote() {
        let tmp = tempfile::tempdir().unwrap();
        let path = settings_path(tmp.path());
        let tracking = tracking_path(tmp.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        // The user set AWS_CONFIG_FILE themselves: a name roam's adapters
        // know, but not one roam wrote here.
        let original = r#"{
  "permissions": {
    "allow": ["Bash(ls:*)"]
  },
  "env": {
    "ZED": "1",
    "AWS_CONFIG_FILE": "/mine/aws"
  },
  "model": "opus"
}
"#;
        std::fs::write(&path, original).unwrap();

        let desired = vars(&[
            ("GLAB_CONFIG_DIR", "/c/.roam/glab"),
            ("GH_CONFIG_DIR", "/c/.roam/gh"),
            ("GIT_OPTIONAL_LOCKS", "0"),
        ]);
        assert!(merge_env(&path, &tracking, &desired).unwrap());
        assert!(!merge_env(&path, &tracking, &desired).unwrap());
        let json = read(&path);
        // Key order is kept and the user's variables stay.
        let keys: Vec<&String> = json.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["permissions", "env", "model"]);
        assert_eq!(json["env"]["AWS_CONFIG_FILE"], "/mine/aws");
        assert_eq!(json["env"]["GLAB_CONFIG_DIR"], "/c/.roam/glab");
        assert_eq!(json["permissions"]["allow"][0], "Bash(ls:*)");
        assert_eq!(read(&tracking).as_object().unwrap().len(), 3);

        // glab is unused, and the user took over GH_CONFIG_DIR by hand.
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, text.replace("/c/.roam/gh", "/mine/gh")).unwrap();
        assert!(merge_env(&path, &tracking, &vars(&[("GIT_OPTIONAL_LOCKS", "0")])).unwrap());
        let json = read(&path);
        assert_eq!(json["env"].get("GLAB_CONFIG_DIR"), None);
        assert_eq!(
            json["env"]["GH_CONFIG_DIR"], "/mine/gh",
            "the user's edit stays"
        );

        // Unuse everything: only the user's content is left.
        assert!(remove_env(&path, &tracking).unwrap());
        let json = read(&path);
        assert_eq!(
            json["env"],
            serde_json::json!({"ZED": "1", "AWS_CONFIG_FILE": "/mine/aws", "GH_CONFIG_DIR": "/mine/gh"})
        );
        assert_eq!(json["model"], "opus");
        assert!(!tracking.exists());
        assert!(!remove_env(&path, &tracking).unwrap());
    }

    #[test]
    fn creates_and_deletes_a_file_that_is_only_roams() {
        let tmp = tempfile::tempdir().unwrap();
        let path = settings_path(tmp.path());
        let tracking = tracking_path(tmp.path());
        assert!(!remove_env(&path, &tracking).unwrap());
        assert!(!path.exists() && !tracking.exists());
        assert!(merge_env(&path, &tracking, &vars(&[("CODEX_HOME", "/x")])).unwrap());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "{\n  \"env\": {\n    \"CODEX_HOME\": \"/x\"\n  }\n}\n"
        );
        assert!(remove_env(&path, &tracking).unwrap());
        assert!(!path.exists() && !tracking.exists());
    }

    #[test]
    fn without_tracking_nothing_is_removed() {
        // The settings file arrived through sync; this machine wrote nothing.
        let tmp = tempfile::tempdir().unwrap();
        let path = settings_path(tmp.path());
        let tracking = tracking_path(tmp.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text = r#"{"env": {"GH_CONFIG_DIR": "/c/.roam/gh"}}"#;
        std::fs::write(&path, text).unwrap();
        assert!(!remove_env(&path, &tracking).unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        // Wanting the same value records it without rewriting the file.
        assert!(!merge_env(&path, &tracking, &vars(&[("GH_CONFIG_DIR", "/c/.roam/gh")])).unwrap());
        assert!(remove_env(&path, &tracking).unwrap());
        assert!(!path.exists());
    }

    #[test]
    fn leaves_files_it_cannot_understand() {
        let tmp = tempfile::tempdir().unwrap();
        let tracking = tmp.path().join("tracking.json");
        let desired = vars(&[("CODEX_HOME", "/x")]);
        for bad in ["{ not json", "[1, 2]", r#"{"env": "text"}"#] {
            let path = tmp.path().join("settings.local.json");
            std::fs::write(&path, bad).unwrap();
            assert!(merge_env(&path, &tracking, &desired).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), bad);
            assert!(!tracking.exists());
        }
        // A damaged tracking file means roam owns nothing.
        let path = tmp.path().join("ok.json");
        std::fs::write(&path, r#"{"env": {"A": "1"}}"#).unwrap();
        std::fs::write(&tracking, "garbage").unwrap();
        assert!(!remove_env(&path, &tracking).unwrap());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            r#"{"env": {"A": "1"}}"#
        );
    }

    #[test]
    fn settings_env_leaves_out_claudes_own_variable() {
        use crate::env::EnvEntry;
        let entry = |name: &str, tool: &str| EnvEntry {
            name: name.into(),
            value: "/p".into(),
            tool: tool.into(),
        };
        let env = Environment {
            entries: vec![
                entry("CLAUDE_CONFIG_DIR", "claude"),
                entry("GH_CONFIG_DIR", "gh"),
            ],
            warnings: vec![],
        };
        let vars = settings_env(&env);
        assert_eq!(
            vars.keys().collect::<Vec<_>>(),
            ["GH_CONFIG_DIR", "GIT_OPTIONAL_LOCKS"]
        );
        let only_claude = Environment {
            entries: vec![entry("CLAUDE_CONFIG_DIR", "claude")],
            warnings: vec![],
        };
        assert!(settings_env(&only_claude).is_empty());
    }
}
