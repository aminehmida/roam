//! Ignore file generation (DESIGN.md §10, §19).
//!
//! Syncthing semantics this relies on:
//!
//! - **The first matching line wins**, so the order of the sections below
//!   is the precedence.
//! - `!pattern` *includes* (un-ignores) what it matches.
//! - `/pattern` matches from the folder root only; a pattern without a
//!   leading slash matches at any depth.
//! - A pattern that matches a directory also matches everything in it.
//! - `(?d)` lets Syncthing delete the ignored item when it is the only
//!   thing keeping a directory, deleted on a peer, from being removed.
//!   roam puts it only on rebuildable junk, never on user data.
//! - A nested `!` rule makes Syncthing walk into ignored directories, so an
//!   allowlist inside an ignored profile folder works. Only directories
//!   ignored *before* the first `!` rule are skipped, so everything that is
//!   ignored outright comes first. Found on a real machine: with the
//!   rebuildable list after the `!` rules, a scan walked 16 000 files in
//!   `.terraform` folders and took 53 s.
//!
//! # Sections, in order
//!
//! 1. **Never synced**: `.DS_Store`, roam's temp files, Syncthing's
//!    conflict copies, and in the control folder `local/` and
//!    `conflicts/`. Nothing can override these.
//! 2. **Excluded paths**: the context's `exclude` list and those of nested
//!    contexts. No `(?d)`: an excluded folder is user data that stays put.
//! 3. **Rebuildable**: `node_modules`, `.venv`, … with `(?d)`. A `!name`
//!    line in the user section turns one off: roam then leaves it out here
//!    (first match wins, and this section comes first).
//! 4. **Profiles**: for each profile, its allow rules, then the profile
//!    folder itself. Only listed files sync (§8); credentials are whatever
//!    is not listed. This comes before the user section so a user pattern
//!    cannot start syncing a secret by accident; `sync_secrets` is the way
//!    to do that on purpose.
//! 5. **Context folders**: in a sync root, `.roam/roam.toml` syncs and the
//!    rest of every `.roam/` does not, unless a profile rule above allowed
//!    it. So a tool whose profile was not passed in fails closed.
//! 6. **User section**: between the two marker lines, kept verbatim. If an
//!    existing ignore file has no markers, all of it becomes the user
//!    section, so adopting a folder loses no pattern.
//!
//! # `target`
//!
//! A bare `target` is not in the template: it is Cargo's and Maven's build
//! folder, but also a plausible name for real data, and an ignore rule
//! that is wrong loses work silently while one that is missing only costs
//! disk and bandwidth. The template ignores `target/debug` and
//! `target/release` instead, which is where nearly all of Cargo's output
//! lives and is not a name anyone gives to sources. Add `target` in the
//! user section, or `roam exclude target`, to drop the rest.

use std::path::Path;

/// First line of a file roam generated.
pub const HEADER: &str =
    "// roam: generated. Edit only between the roam:user markers; roam rewrites the rest.";
pub const USER_BEGIN: &str = "// roam:user-begin (your patterns go below; roam keeps them)";
pub const USER_END: &str = "// roam:user-end";
const USER_BEGIN_KEY: &str = "// roam:user-begin";
const USER_END_KEY: &str = "// roam:user-end";

/// Rebuildable or machine-local folders, ignored at any depth.
pub const REBUILDABLE: &[&str] = &[
    "node_modules",
    ".terraform",
    ".venv",
    "__pycache__",
    ".mypy_cache",
    ".pytest_cache",
    ".ruff_cache",
    ".tox",
    ".direnv",
    ".gradle",
    ".dart_tool",
    // SwiftPM's build output (422 MB in one Claude worktree on a real
    // machine). Git refuses ref names that start with a dot, so this can't
    // match inside `.git/refs`.
    ".build",
    "target/debug",
    "target/release",
];

/// Syncthing's conflict copies, files and directories alike. Syncthing
/// names them `<base>.sync-conflict-<date>-<time>-<device><ext>`, and a
/// dotfile has an empty base (`.sync-conflict-….bashrc`); `*` also matches
/// nothing, so this one unrooted pattern covers every depth and both
/// forms. A pattern that matches a directory covers what is inside it.
///
/// They stay on the machine where Syncthing created them (DESIGN.md §7.1,
/// §19): its daemon resolves them there. Synced, the daemon would move one
/// away while a peer is still pulling it, and the peer would keep a
/// partial `.syncthing.*.tmp` for a day. No `(?d)`: a conflict copy not
/// yet resolved must never be deleted along with its directory.
pub const CONFLICT_COPIES: &str = "*.sync-conflict-*";

/// Never synced, in every folder.
/// roam's temp files are `.*.roam-tmp-*` (`roam_core::config::write_atomic`)
/// and `*.roam-swap` (roam-conflicts).
const NEVER: &[&str] = &[
    "(?d).DS_Store",
    "(?d).*.roam-tmp-*",
    "(?d)*.roam-swap",
    CONFLICT_COPIES,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IgnoreKind {
    /// A sync root: a context and everything nested in it.
    SyncRoot,
    /// The control folder, `~/.roam`.
    Control,
    /// A default profile in `$HOME`: the folder *is* the profile.
    DefaultProfile,
}

/// A profile inside a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileIgnore {
    /// Profile folder relative to the folder root, `/`-separated. Empty
    /// when the profile is the folder root.
    pub rel: String,
    /// Patterns relative to the profile folder, in order. A plain rule
    /// allows (`settings.json`, `sessions/`, `projects/**/*.jsonl`); a rule
    /// starting with `!` denies, to carve an exception out of a later
    /// allow (`!skills/cache`). Glob characters are patterns, not literals.
    pub rules: Vec<String>,
}

/// Everything roam contributes to one folder's ignore file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IgnoreSpec {
    pub kind: IgnoreKind,
    /// Literal paths relative to the folder root.
    pub excludes: Vec<String>,
    pub profiles: Vec<ProfileIgnore>,
}

/// Escape glob characters so a literal path matches only itself.
pub fn escape(literal: &str) -> String {
    let mut out = String::with_capacity(literal.len());
    for c in literal.chars() {
        if matches!(c, '\\' | '*' | '?' | '[' | ']' | '{' | '}') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// A path relative to `root` as a `/`-separated string, or `None` if it is
/// not inside `root`. The root itself gives an empty string.
pub fn rel_path(root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    let parts: Vec<_> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    Some(parts.join("/"))
}

/// The lines between the user markers of an existing ignore file. Without
/// markers, every line is the user's.
pub fn user_section(current: &[String]) -> Vec<String> {
    let begin = current
        .iter()
        .position(|l| l.trim_start().starts_with(USER_BEGIN_KEY));
    match begin {
        Some(begin) => current[begin + 1..]
            .iter()
            .take_while(|l| !l.trim_start().starts_with(USER_END_KEY))
            .cloned()
            .collect(),
        // A file roam generated never lacks the markers, so this is a file
        // the user (or another tool) wrote.
        None => current.to_vec(),
    }
}

fn profile_lines(profile: &ProfileIgnore, out: &mut Vec<String>) {
    let base = if profile.rel.is_empty() {
        String::new()
    } else {
        format!("/{}", escape(profile.rel.trim_matches('/')))
    };
    for rule in &profile.rules {
        let rule = rule.trim();
        let (deny, pattern) = match rule.strip_prefix('!') {
            Some(rest) => (true, rest),
            None => (false, rule),
        };
        let pattern = pattern.trim_matches('/');
        if pattern.is_empty() {
            continue;
        }
        let sign = if deny { "" } else { "!" };
        out.push(format!("{sign}{base}/{pattern}"));
    }
    // Then everything else in the profile stays on the machine.
    if base.is_empty() {
        out.push("*".to_string());
        return;
    }
    let syncs_something = profile.rules.iter().any(|r| !r.trim().starts_with('!'));
    if syncs_something {
        // The contents, not the folder: Syncthing gives an ignored folder
        // that has files let back in a new version at every full scan
        // (seen with 2.1.x), so each scan sent the peers "1 item" and the
        // folder never read as in sync for long. The folder itself syncs.
        out.push(format!("{base}/*"));
        out.push(format!("!{base}"));
    } else {
        out.push(base);
    }
}

/// The full ignore file for a folder: roam's sections around the user
/// section found in `current`. Rendering its own output again gives the
/// same lines.
pub fn render_ignores(spec: &IgnoreSpec, current: &[String]) -> Vec<String> {
    let mut out = vec![HEADER.to_string()];

    out.push("// never synced".to_string());
    out.extend(NEVER.iter().map(|l| l.to_string()));
    if spec.kind == IgnoreKind::Control {
        out.push("/local".to_string());
        out.push("/conflicts".to_string());
    }

    let mut excludes: Vec<&str> = spec
        .excludes
        .iter()
        .map(|e| e.trim_matches('/'))
        .filter(|e| !e.is_empty())
        .collect();
    excludes.sort_unstable();
    excludes.dedup();
    if !excludes.is_empty() {
        out.push("// excluded: stays on each machine".to_string());
        out.extend(excludes.iter().map(|e| format!("/{}", escape(e))));
    }

    let user = user_section(current);
    let whole_folder = spec.profiles.iter().any(|p| p.rel.is_empty());
    // Pointless after a profile that already ignores the rest of the folder.
    if !whole_folder {
        let turned_off = |name: &str| {
            user.iter()
                .any(|l| l.trim().strip_prefix('!').map(str::trim) == Some(name))
        };
        out.push("// rebuildable: `!name` in your section turns one off".to_string());
        out.extend(
            REBUILDABLE
                .iter()
                .filter(|l| !turned_off(l))
                .map(|l| format!("(?d){l}")),
        );
    }

    if !spec.profiles.is_empty() || spec.kind == IgnoreKind::Control {
        out.push("// profiles: only listed files sync".to_string());
    }
    // Deepest first: a profile nested in another must match before it.
    let mut profiles: Vec<&ProfileIgnore> = spec.profiles.iter().collect();
    profiles.sort_by(|a, b| {
        let depth = |p: &ProfileIgnore| p.rel.split('/').filter(|s| !s.is_empty()).count();
        depth(b).cmp(&depth(a)).then_with(|| a.rel.cmp(&b.rel))
    });
    for profile in profiles {
        profile_lines(profile, &mut out);
    }
    if spec.kind == IgnoreKind::Control {
        // Named profiles that were not passed in stay on the machine. The
        // folders above a profile that syncs something are kept, not
        // ignored, for the reason given in `profile_lines`.
        let mut kept: Vec<String> = Vec::new();
        for profile in &spec.profiles {
            if !profile.rules.iter().any(|r| !r.trim().starts_with('!')) {
                continue;
            }
            let rel = profile.rel.trim_matches('/');
            let mut parts: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
            parts.pop();
            while parts.len() > 1 {
                kept.push(parts.join("/"));
                parts.pop();
            }
        }
        kept.sort_by(|a, b| {
            b.matches('/')
                .count()
                .cmp(&a.matches('/').count())
                .then(a.cmp(b))
        });
        kept.dedup();
        for dir in &kept {
            out.push(format!("/{}/*", escape(dir)));
            out.push(format!("!/{}", escape(dir)));
        }
        if spec
            .profiles
            .iter()
            .any(|p| p.rules.iter().any(|r| !r.trim().starts_with('!')))
        {
            out.push("/profiles/*".to_string());
            out.push("!/profiles".to_string());
        } else {
            out.push("/profiles".to_string());
        }
    }
    if spec.kind == IgnoreKind::SyncRoot {
        out.push("// context files".to_string());
        out.push("!.roam/roam.toml".to_string());
        // `.roam/*`, not `.roam`: see `profile_lines`.
        out.push(".roam/*".to_string());
    }

    out.push(USER_BEGIN.to_string());
    out.extend(user);
    out.push(USER_END.to_string());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &[&str]) -> Vec<String> {
        text.iter().map(|l| l.to_string()).collect()
    }

    fn pos(out: &[String], line: &str) -> usize {
        out.iter()
            .position(|l| l == line)
            .unwrap_or_else(|| panic!("missing line {line:?} in {out:#?}"))
    }

    fn sync_root() -> IgnoreSpec {
        IgnoreSpec {
            kind: IgnoreKind::SyncRoot,
            excludes: lines(&["scratch", "api/tmp [old]", "scratch/"]),
            profiles: vec![
                ProfileIgnore {
                    rel: ".roam/glab".into(),
                    rules: lines(&["aliases.yml"]),
                },
                ProfileIgnore {
                    rel: "api/.roam/claude".into(),
                    rules: lines(&["!projects/cache", "projects/", "settings.json"]),
                },
            ],
        }
    }

    #[test]
    fn sections_are_in_precedence_order() {
        let out = render_ignores(&sync_root(), &[]);
        assert_eq!(out[0], HEADER);
        let never = pos(&out, "(?d).DS_Store");
        assert!(pos(&out, "(?d).*.roam-tmp-*") < pos(&out, "/scratch"));
        assert!(pos(&out, "(?d)*.roam-swap") < pos(&out, "/scratch"));
        // Conflict copies: first section, never deletable.
        assert!(pos(&out, CONFLICT_COPIES) < pos(&out, "/scratch"));
        assert!(
            !out.iter()
                .any(|l| l.contains("sync-conflict") && l != CONFLICT_COPIES)
        );
        let exclude = pos(&out, "/scratch");
        let allow = pos(&out, "!/.roam/glab/aliases.yml");
        let deny = pos(&out, "/.roam/glab/*");
        // The profile folder itself syncs, only its contents are filtered.
        assert_eq!(pos(&out, "!/.roam/glab"), deny + 1);
        assert!(!out.contains(&"/.roam/glab".to_string()));
        let ctx_allow = pos(&out, "!.roam/roam.toml");
        let ctx_deny = pos(&out, ".roam/*");
        assert!(!out.contains(&".roam".to_string()));
        let begin = pos(&out, USER_BEGIN);
        let end = pos(&out, USER_END);
        let rebuildable = pos(&out, "(?d)node_modules");
        assert!(rebuildable < pos(&out, "(?d).build"));
        assert!(never < exclude && exclude < allow && allow < deny);
        assert!(deny < ctx_allow && ctx_allow < ctx_deny && ctx_deny < begin);
        assert_eq!(end, begin + 1);
        // Everything ignored outright comes before the first `!` rule, so
        // Syncthing skips those folders instead of walking them.
        let first_include = out.iter().position(|l| l.starts_with('!')).unwrap();
        assert!(exclude < rebuildable && rebuildable < first_include);
        assert!(pos(&out, "(?d).build") < first_include);
        // Excludes: escaped, deduplicated, and never deletable.
        assert_eq!(out.iter().filter(|l| *l == "/scratch").count(), 1);
        pos(&out, r"/api/tmp \[old\]");
        assert!(
            !out.iter()
                .any(|l| l.contains("(?d)") && l.contains("scratch"))
        );
        // A deny rule comes out as a plain ignore, before the allow.
        let carve = pos(&out, "/api/.roam/claude/projects/cache");
        assert!(carve < pos(&out, "!/api/.roam/claude/projects"));
        assert!(pos(&out, "!/api/.roam/claude/settings.json") < pos(&out, "/api/.roam/claude/*"));
        // `target` itself is not ignored, only Cargo's output folders.
        assert!(!out.iter().any(|l| l.ends_with(")target")));
        pos(&out, "(?d)target/debug");
        assert!(!out.iter().any(|l| l.is_empty()));
    }

    #[test]
    fn user_section_survives_and_rendering_is_stable() {
        let spec = sync_root();
        let mut current = render_ignores(&spec, &[]);
        let begin = pos(&current, USER_BEGIN);
        current.insert(begin + 1, "!node_modules".into());
        current.insert(begin + 2, "// my note".into());
        current.insert(begin + 3, "*.log".into());
        // Edits outside the markers are roam's to overwrite.
        current.insert(1, "/sneaky".into());

        let out = render_ignores(&spec, &current);
        let begin = pos(&out, USER_BEGIN);
        assert_eq!(
            &out[begin + 1..begin + 4],
            ["!node_modules", "// my note", "*.log"]
        );
        assert_eq!(out[begin + 4], USER_END);
        assert!(!out.contains(&"/sneaky".to_string()));
        // `!node_modules` turns the default off: the line is left out.
        assert!(!out.contains(&"(?d)node_modules".to_string()));
        pos(&out, "(?d).venv");
        assert_eq!(render_ignores(&spec, &out), out);
    }

    #[test]
    fn a_file_without_markers_becomes_the_user_section() {
        let old = lines(&["// mine", "*.bak", "/big"]);
        let out = render_ignores(&sync_root(), &old);
        let begin = pos(&out, USER_BEGIN);
        assert_eq!(&out[begin + 1..begin + 4], &old[..]);
        assert_eq!(render_ignores(&sync_root(), &out), out);
        // A begin marker without an end keeps everything after it.
        let cut = lines(&[USER_BEGIN, "a", "b"]);
        assert_eq!(user_section(&cut), ["a", "b"]);
    }

    #[test]
    fn control_folder_never_syncs_local_or_conflicts() {
        let spec = IgnoreSpec {
            kind: IgnoreKind::Control,
            excludes: vec![],
            profiles: vec![ProfileIgnore {
                rel: "profiles/gh/oss".into(),
                rules: lines(&["config.yml"]),
            }],
        };
        let out = render_ignores(&spec, &lines(&["!/local", "!/conflicts"]));
        let begin = pos(&out, USER_BEGIN);
        assert!(pos(&out, "/local") < begin && pos(&out, "/conflicts") < begin);
        assert!(pos(&out, "!/profiles/gh/oss/config.yml") < pos(&out, "/profiles/gh/oss/*"));
        // Every folder down to a profile that syncs something is kept (an
        // ignored folder with files let back in changes at every scan).
        let order = [
            "/profiles/gh/oss/*",
            "!/profiles/gh/oss",
            "/profiles/gh/*",
            "!/profiles/gh",
            "/profiles/*",
            "!/profiles",
        ];
        let at: Vec<usize> = order.iter().map(|l| pos(&out, l)).collect();
        assert!(at.windows(2).all(|w| w[0] < w[1]), "{out:#?}");
        assert!(pos(&out, "!/profiles") < begin);
        assert!(!out.contains(&"/profiles".to_string()));
        // The control folder is not a context: no `.roam` rules.
        assert!(!out.contains(&".roam".to_string()));
    }

    #[test]
    fn default_profile_ignores_everything_not_listed() {
        let spec = IgnoreSpec {
            kind: IgnoreKind::DefaultProfile,
            excludes: vec![],
            profiles: vec![ProfileIgnore {
                rel: String::new(),
                rules: lines(&["settings.json", "/projects/", ""]),
            }],
        };
        let out = render_ignores(&spec, &[]);
        let star = pos(&out, "*");
        assert!(pos(&out, "(?d).DS_Store") < pos(&out, "!/settings.json"));
        assert!(pos(&out, "!/settings.json") < star && pos(&out, "!/projects") < star);
        assert!(star < pos(&out, USER_BEGIN));
        assert!(!out.iter().any(|l| l.contains("node_modules")));
    }

    /// Syncthing's matching for an unrooted pattern without `/`: a path is
    /// ignored when one of its components matches, `*` standing for any
    /// run of characters (empty included) within a component.
    fn unrooted_match(pattern: &str, path: &str) -> bool {
        fn glob(p: &[u8], s: &[u8]) -> bool {
            match p.split_first() {
                None => s.is_empty(),
                Some((b'*', rest)) => (0..=s.len()).any(|i| glob(rest, &s[i..])),
                Some((c, rest)) => s.first() == Some(c) && glob(rest, &s[1..]),
            }
        }
        path.split('/')
            .any(|part| glob(pattern.as_bytes(), part.as_bytes()))
    }

    #[test]
    fn conflict_copies_never_sync_and_cannot_be_turned_back_on() {
        for kind in [
            IgnoreKind::SyncRoot,
            IgnoreKind::Control,
            IgnoreKind::DefaultProfile,
        ] {
            let spec = IgnoreSpec {
                kind,
                excludes: vec![],
                profiles: vec![ProfileIgnore {
                    rel: if kind == IgnoreKind::DefaultProfile {
                        String::new()
                    } else {
                        ".roam/claude".into()
                    },
                    rules: lines(&["projects/"]),
                }],
            };
            let out = render_ignores(&spec, &lines(&["!*.sync-conflict-*"]));
            let rule = pos(&out, CONFLICT_COPIES);
            // Before every allow rule and the user's own `!` line: the
            // first match wins.
            let first_allow = out.iter().position(|l| l.starts_with('!')).unwrap();
            assert!(rule < first_allow, "{kind:?}");
            assert!(rule < pos(&out, USER_BEGIN));
        }
        for ignored in [
            "notes.sync-conflict-20261204-101010-ABCDEFG.md",
            "api/.git/refs/heads/main.sync-conflict-20261204-101010-ABCDEFG",
            ".roam/claude/projects/p/s.sync-conflict-20261204-101010-ABCDEFG.jsonl",
            ".sync-conflict-20261204-101010-ABCDEFG.bashrc",
            "src.sync-conflict-20261204-101010-ABCDEFG",
            "src.sync-conflict-20261204-101010-ABCDEFG/deep/a.rs",
        ] {
            assert!(unrooted_match(CONFLICT_COPIES, ignored), "{ignored}");
        }
        for kept in [
            "notes.md",
            "sync-conflict-notes.md",
            "docs/sync-conflicts.md",
        ] {
            assert!(!unrooted_match(CONFLICT_COPIES, kept), "{kept}");
        }
    }

    #[test]
    fn rel_path_and_escape() {
        let root = Path::new("/h/src/acme");
        assert_eq!(rel_path(root, Path::new("/h/src/acme/a/b")).unwrap(), "a/b");
        assert_eq!(rel_path(root, root).unwrap(), "");
        assert_eq!(rel_path(root, Path::new("/h/src/other")), None);
        assert_eq!(escape(r"a*b?[c]{d}\e"), r"a\*b\?\[c\]\{d\}\\e");
    }
}
