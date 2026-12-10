//! git wiring (DESIGN.md §9): path-based `includeIf "gitdir:<context>/"`
//! blocks in a file roam manages, included once from `~/.gitconfig`. It
//! works for every process, IDEs included, with no environment.

use crate::resolve::{Layout, decl_home};
use crate::util::{append, read_optional, write_if_changed};
use roam_core::{Context, ContextKind, Result};
use std::path::{Path, PathBuf};

/// The tool name whose profile is a git identity.
pub const TOOL: &str = "git";
/// The identity file inside a git profile: `.roam/git/config`.
pub const IDENTITY_FILE: &str = "config";

const HEADER: &str = "# Managed by roam. Do not edit: roam rewrites this file.\n\
                      # Each block applies a context's git identity to the repositories inside it.\n";

/// The identity file of a git profile.
pub fn identity_file(profile_home: &Path) -> PathBuf {
    profile_home.join(IDENTITY_FILE)
}

/// One `includeIf` block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitInclude {
    /// The context folder: repositories at or under it match.
    pub context: PathBuf,
    /// The file to include for them.
    pub identity: PathBuf,
}

/// The blocks for every context that declares `git`. Pass all the contexts
/// on this machine; the root context is skipped (its identity is
/// `~/.gitconfig` itself).
pub fn includes(contexts: &[Context], layout: &Layout) -> Result<Vec<GitInclude>> {
    let mut out = Vec::new();
    for ctx in contexts {
        if ctx.kind == ContextKind::Root {
            continue;
        }
        let Some(decl) = ctx.config.tools.get(TOOL) else {
            continue;
        };
        if let Some(home) = decl_home(&ctx.root, ctx.kind, TOOL, decl, layout)? {
            out.push(GitInclude {
                context: ctx.root.clone(),
                identity: identity_file(&home),
            });
        }
    }
    Ok(out)
}

/// The content of the managed file. Blocks are sorted so that a nested
/// context comes after its parent: git applies includes in order, so the
/// nearest context wins, as in profile resolution.
pub fn render_gitconfig(includes: &[GitInclude]) -> String {
    let mut sorted: Vec<&GitInclude> = includes.iter().collect();
    sorted.sort_by(|a, b| a.context.cmp(&b.context));
    sorted.dedup_by(|a, b| a.context == b.context);
    let mut out = String::from(HEADER);
    for include in sorted {
        let pattern = escape_glob(&include.context.display().to_string());
        let pattern = pattern.trim_end_matches('/');
        out.push_str(&format!(
            "\n[includeIf \"gitdir:{}/\"]\n\tpath = \"{}\"\n",
            escape_config(pattern),
            escape_config(&include.identity.display().to_string()),
        ));
    }
    out
}

/// Write the managed file (`Layout::managed_gitconfig`). Returns whether it
/// changed.
pub fn write_gitconfig(path: &Path, includes: &[GitInclude]) -> Result<bool> {
    write_if_changed(path, &render_gitconfig(includes))
}

/// Make sure the user's git config (`~/.gitconfig`; the path is passed in)
/// includes the managed file. Idempotent: returns `false` when the include
/// is already there. The block is appended, so the user's file keeps its
/// content, permissions and symlink, and context identities override the
/// global one.
pub fn ensure_include(user_gitconfig: &Path, managed: &Path) -> Result<bool> {
    let existing = read_optional(user_gitconfig)?.unwrap_or_default();
    if has_include(&existing, managed) {
        return Ok(false);
    }
    let mut block = String::new();
    if !existing.is_empty() && !existing.ends_with('\n') {
        block.push('\n');
    }
    block.push_str(&format!(
        "[include]\n\tpath = \"{}\" # roam: per-folder git identities\n",
        escape_config(&managed.display().to_string())
    ));
    append(user_gitconfig, &block)?;
    Ok(true)
}

/// Whether a git config text has `path = <managed>` in an `[include]`
/// section.
fn has_include(text: &str, managed: &Path) -> bool {
    let wanted = managed.display().to_string();
    let mut in_include = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_include = line
                .trim_start_matches('[')
                .trim_start()
                .to_ascii_lowercase()
                .starts_with("include]");
            continue;
        }
        if !in_include {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case("path") && unquote_value(value) == wanted {
            return true;
        }
    }
    false
}

/// A git config value without quotes, escapes and a trailing comment.
pub(crate) fn unquote_value(raw: &str) -> String {
    let mut out = String::new();
    let mut quoted = false;
    let mut chars = raw.trim().chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => quoted = !quoted,
            '\\' => out.extend(chars.next()),
            '#' | ';' if !quoted => break,
            _ => out.push(c),
        }
    }
    out.trim_end().to_string()
}

/// Environment that applies a git identity to one process tree, for
/// `--as git=<profile>`: git reads `GIT_CONFIG_COUNT` entries last, so the
/// include wins over the `includeIf` blocks. It replaces any
/// `GIT_CONFIG_COUNT` already in the environment.
pub fn override_env(identity: &Path) -> Vec<(String, String)> {
    vec![
        ("GIT_CONFIG_COUNT".to_string(), "1".to_string()),
        ("GIT_CONFIG_KEY_0".to_string(), "include.path".to_string()),
        (
            "GIT_CONFIG_VALUE_0".to_string(),
            identity.display().to_string(),
        ),
    ]
}

/// Escape for a double-quoted git config string.
fn escape_config(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Escape glob characters: a `gitdir:` condition is a glob pattern.
fn escape_glob(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for c in path.chars() {
        if matches!(c, '\\' | '*' | '?' | '[') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resolve::tests::{ctx, decl};
    use std::process::Command;

    #[test]
    fn includes_and_render() {
        let layout = Layout::under(Path::new("/h"));
        let contexts = [
            ctx(
                "/h/src/acme/api",
                ContextKind::Repo,
                &[("git", decl(None, Some("oss")))],
            ),
            ctx("/h", ContextKind::Root, &[("git", decl(None, Some("x")))]),
            ctx(
                "/h/src/acme",
                ContextKind::Workspace,
                &[("git", decl(None, None))],
            ),
            ctx(
                "/h/src/b \"q\"",
                ContextKind::Repo,
                &[("git", decl(Some(".config/git"), None))],
            ),
            ctx(
                "/h/src/none",
                ContextKind::Repo,
                &[("gh", decl(None, None))],
            ),
        ];
        let includes = includes(&contexts, &layout).unwrap();
        assert_eq!(includes.len(), 3);
        let text = render_gitconfig(&includes);
        let acme = text.find("gitdir:/h/src/acme/\"").unwrap();
        let api = text.find("gitdir:/h/src/acme/api/\"").unwrap();
        assert!(acme < api, "parent before child:\n{text}");
        assert!(text.contains("\tpath = \"/h/src/acme/.roam/git/config\"\n"));
        assert!(text.contains("\tpath = \"/h/.roam/profiles/git/oss/config\"\n"));
        assert!(text.contains("[includeIf \"gitdir:/h/src/b \\\"q\\\"/\"]"));
        assert!(text.contains("path = \"/h/src/b \\\"q\\\"/.config/git/config\""));
    }

    #[test]
    fn ensure_include_is_idempotent_and_keeps_the_file() {
        let tmp = tempfile::tempdir().unwrap();
        let user = tmp.path().join("gitconfig");
        let managed = tmp.path().join("roam dir/local/gitconfig");
        // Missing file: created.
        assert!(ensure_include(&user, &managed).unwrap());
        assert!(!ensure_include(&user, &managed).unwrap());

        std::fs::write(&user, "[user]\n\tname = Me\n[include]\n\tpath = ~/other").unwrap();
        assert!(ensure_include(&user, &managed).unwrap());
        assert!(!ensure_include(&user, &managed).unwrap());
        let text = std::fs::read_to_string(&user).unwrap();
        assert!(text.starts_with("[user]\n\tname = Me\n[include]\n\tpath = ~/other\n[include]\n"));
        assert_eq!(text.matches("roam dir/local/gitconfig").count(), 1);

        // An unquoted, hand-written include counts too; other sections don't.
        let plain = tmp.path().join("plain");
        std::fs::write(
            &plain,
            format!("[Include]\n  Path = {} ; mine\n", managed.display()),
        )
        .unwrap();
        assert!(!ensure_include(&plain, &managed).unwrap());
        let wrong = tmp.path().join("wrong");
        std::fs::write(&wrong, format!("[core]\n  path = {}\n", managed.display())).unwrap();
        assert!(ensure_include(&wrong, &managed).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn ensure_include_writes_through_a_symlink() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("dotfiles-gitconfig");
        std::fs::write(&real, "[user]\n\tname = Me\n").unwrap();
        let link = tmp.path().join("gitconfig");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(ensure_include(&link, Path::new("/m/gitconfig")).unwrap());
        assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
        assert!(
            std::fs::read_to_string(&real)
                .unwrap()
                .contains("/m/gitconfig")
        );
    }

    /// End to end with real git, isolated from the user's configuration.
    #[test]
    fn git_applies_the_identity_inside_the_context_only() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let layout = Layout::under(&home);
        let acme = home.join("src/acme");
        let repo = acme.join("api");
        let outside = home.join("src/other");
        let git = |dir: &Path, args: &[&str]| -> Option<String> {
            let out = Command::new("git")
                .args(args)
                .current_dir(dir)
                .env("GIT_CONFIG_GLOBAL", home.join("gitconfig"))
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("HOME", &home)
                .env_remove("GIT_DIR")
                .env_remove("GIT_CONFIG_COUNT")
                .output()
                .ok()?;
            Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
        };
        for dir in [&repo, &outside] {
            std::fs::create_dir_all(dir).unwrap();
            if git(dir, &["init", "-q"]).is_none() {
                return; // git isn't installed
            }
        }
        std::fs::write(
            home.join("gitconfig"),
            "[user]\n\temail = me@home.example\n",
        )
        .unwrap();
        let contexts = [ctx(
            acme.to_str().unwrap(),
            ContextKind::Workspace,
            &[("git", decl(None, None))],
        )];
        let includes = includes(&contexts, &layout).unwrap();
        std::fs::create_dir_all(acme.join(".roam/git")).unwrap();
        std::fs::write(&includes[0].identity, "[user]\n\temail = me@acme.example\n").unwrap();
        assert!(write_gitconfig(&layout.managed_gitconfig(), &includes).unwrap());
        assert!(!write_gitconfig(&layout.managed_gitconfig(), &includes).unwrap());
        assert!(ensure_include(&home.join("gitconfig"), &layout.managed_gitconfig()).unwrap());

        assert_eq!(
            git(&repo, &["config", "user.email"]).unwrap(),
            "me@acme.example"
        );
        assert_eq!(
            git(&outside, &["config", "user.email"]).unwrap(),
            "me@home.example"
        );
    }
}
