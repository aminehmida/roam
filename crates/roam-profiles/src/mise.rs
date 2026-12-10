//! mise wiring (DESIGN.md §9): roam writes its own mise config file in a
//! context, with the context's environment. It never edits the user's.
//!
//! The file is `<context>/.config/mise/conf.d/roam.toml`. mise loads every
//! `*.toml` in a project's `.config/mise/conf.d/`, so the name is roam's
//! alone: `mise.toml`, `mise.local.toml`, `.mise.toml` and
//! `.config/mise/config.toml` all stay the user's. mise gives conf.d files
//! the lowest precedence in their folder, so a variable the user sets in
//! their own mise config wins over roam's (checked with mise 2026.5.7).
//!
//! mise only reads the file once the folder is trusted (§14); trusting is
//! the daemon's job.

use crate::util::{other, read_optional, remove_file_if_exists, write_if_changed};
use roam_core::Result;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// First line of the file. roam only overwrites or removes a file that
/// starts with it.
pub const MARKER: &str = "# Managed by roam. Do not edit: roam rewrites this file.";
/// The file, relative to the context. Git repos need it in
/// `.git/info/exclude` (see `gitexclude`).
pub const CONFIG_REL: &str = ".config/mise/conf.d/roam.toml";

pub fn config_path(context_root: &Path) -> PathBuf {
    context_root.join(CONFIG_REL)
}

/// The file content for an environment.
pub fn render(env: &BTreeMap<String, String>) -> Result<String> {
    let mut table = toml::Table::new();
    for (name, value) in env {
        table.insert(name.clone(), toml::Value::String(tera_literal(value)));
    }
    let mut root = toml::Table::new();
    root.insert("env".to_string(), toml::Value::Table(table));
    let body = toml::to_string(&root).map_err(|e| other(format!("mise config: {e}")))?;
    Ok(format!(
        "{MARKER}\n# Change profiles with `roam use` and `roam unuse`; see `roam which <tool>`.\n{body}"
    ))
}

/// mise renders values as Tera templates. Keep template syntax literal.
fn tera_literal(value: &str) -> String {
    if ["{{", "{%", "{#"].iter().any(|open| value.contains(open)) {
        format!("{{% raw %}}{value}{{% endraw %}}")
    } else {
        value.to_string()
    }
}

/// Write the context's mise file, or remove it when the environment is
/// empty. Returns whether anything changed. Refuses to touch a file at that
/// path that roam didn't write.
pub fn write(context_root: &Path, env: &BTreeMap<String, String>) -> Result<bool> {
    let path = config_path(context_root);
    if env.is_empty() {
        return remove(context_root);
    }
    ensure_ours(&path)?;
    write_if_changed(&path, &render(env)?)
}

/// Remove the context's mise file, and the `conf.d` and `mise` folders if
/// that leaves them empty. `.config` itself is left alone.
pub fn remove(context_root: &Path) -> Result<bool> {
    let path = config_path(context_root);
    ensure_ours(&path)?;
    let removed = remove_file_if_exists(&path)?;
    if removed {
        // remove_dir only removes empty folders; failure means "in use".
        if let Some(conf_d) = path.parent() {
            let _ = std::fs::remove_dir(conf_d);
            if let Some(mise) = conf_d.parent() {
                let _ = std::fs::remove_dir(mise);
            }
        }
    }
    Ok(removed)
}

fn ensure_ours(path: &Path) -> Result<()> {
    match read_optional(path)? {
        Some(text) if !text.starts_with(MARKER) => Err(other(format!(
            "{}: not written by roam; move it away and run the command again",
            path.display()
        ))),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn writes_updates_and_removes_only_its_own_file() {
        let tmp = tempfile::tempdir().unwrap();
        let ctx = tmp.path();
        std::fs::create_dir_all(ctx.join(".config")).unwrap();
        std::fs::write(ctx.join("mise.toml"), "[env]\nA = \"user\"\n").unwrap();

        let vars = env(&[
            ("GLAB_CONFIG_DIR", "/c/.roam/glab"),
            ("ODD", "a \"q\" {{x}}"),
        ]);
        assert!(write(ctx, &vars).unwrap());
        assert!(!write(ctx, &vars).unwrap(), "second write is a no-op");
        let text = std::fs::read_to_string(config_path(ctx)).unwrap();
        assert!(text.starts_with(MARKER));
        let parsed: toml::Table = toml::from_str(&text).unwrap();
        assert_eq!(
            parsed["env"]["GLAB_CONFIG_DIR"].as_str(),
            Some("/c/.roam/glab")
        );
        assert_eq!(
            parsed["env"]["ODD"].as_str(),
            Some("{% raw %}a \"q\" {{x}}{% endraw %}")
        );

        // Empty environment: the file and the folders roam made go away.
        assert!(write(ctx, &BTreeMap::new()).unwrap());
        assert!(!ctx.join(".config/mise").exists());
        assert!(ctx.join(".config").exists());
        assert!(!remove(ctx).unwrap());
        // The user's file was never touched.
        assert_eq!(
            std::fs::read_to_string(ctx.join("mise.toml")).unwrap(),
            "[env]\nA = \"user\"\n"
        );
    }

    #[test]
    fn refuses_a_file_it_did_not_write() {
        let tmp = tempfile::tempdir().unwrap();
        let path = config_path(tmp.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "[env]\nMINE = \"1\"\n").unwrap();
        assert!(write(tmp.path(), &env(&[("A", "b")])).is_err());
        assert!(remove(tmp.path()).is_err());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "[env]\nMINE = \"1\"\n"
        );
    }
}
