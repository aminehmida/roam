//! Plain-text secrets inside profiles (DESIGN.md §8, §19).
//!
//! Two things are flagged: an adapter's `secret` files that hold
//! credentials on disk (the tool fell back from the OS credential store),
//! and token-looking values in the files that sync. A finding names the
//! file, the line and the kind of secret. It never carries the value.

use roam_profiles::Adapter;
use std::path::Path;

/// Files larger than this are not scanned.
const MAX_BYTES: u64 = 1024 * 1024;
/// Limits for walking a synced folder such as `skills/`.
const MAX_DEPTH: usize = 3;
const MAX_FILES: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// Path relative to the profile folder.
    pub file: String,
    pub line: Option<usize>,
    /// What it looks like: `GitHub token`, `value of oauth_token`, …
    pub kind: String,
    /// Whether the file is in the adapter's `secret` class.
    pub secret_file: bool,
}

impl Finding {
    /// One short phrase, without the value.
    pub fn describe(&self) -> String {
        let place = match self.line {
            Some(line) => format!("{}:{line}", self.file),
            None => self.file.clone(),
        };
        if self.secret_file {
            format!("plain-text credentials in {place}")
        } else {
            format!("{} in synced file {place}", self.kind)
        }
    }
}

/// The token-looking values in a text: `(line number, kind)`, at most one
/// per line.
pub fn scan_text(text: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    for (index, line) in text.lines().enumerate() {
        if let Some(kind) = line_kind(line) {
            out.push((index + 1, kind));
        }
    }
    out
}

fn line_kind(line: &str) -> Option<String> {
    let is_word = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.');
    for word in line.split(|c: char| !is_word(c)) {
        if let Some(kind) = token_kind(word) {
            return Some(kind.to_string());
        }
    }
    keyed_secret(line)
}

fn token_kind(word: &str) -> Option<&'static str> {
    let len = word.len();
    let starts = |prefixes: &[&str]| prefixes.iter().any(|p| word.starts_with(p));
    if (starts(&["ghp_", "gho_", "ghu_", "ghs_", "ghr_"]) && len >= 30)
        || (word.starts_with("github_pat_") && len >= 30)
    {
        return Some("GitHub token");
    }
    if starts(&["glpat-", "gldt-", "glrt-"]) && len >= 20 {
        return Some("GitLab token");
    }
    if word.starts_with("sk-ant-") && len >= 20 {
        return Some("Anthropic key");
    }
    if word.starts_with("sk-") && len >= 30 {
        return Some("API key");
    }
    if starts(&["xoxb-", "xoxp-", "xoxa-", "xoxs-"]) && len >= 20 {
        return Some("Slack token");
    }
    if starts(&["AKIA", "ASIA"])
        && len == 20
        && word
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
    {
        return Some("AWS access key");
    }
    if word.starts_with("eyJ") && len >= 60 && word.matches('.').count() == 2 {
        return Some("JWT");
    }
    None
}

/// `oauth_token: abc…`, `aws_secret_access_key = …`, `"apiKey": "…"`.
fn keyed_secret(line: &str) -> Option<String> {
    let split = line.find([':', '='])?;
    let key = line[..split]
        .trim()
        .trim_start_matches("export ")
        .trim_start_matches('-')
        .trim()
        .trim_matches(['"', '\'']);
    if key.is_empty() || key.len() > 60 || key.contains(char::is_whitespace) {
        return None;
    }
    let folded: String = key
        .chars()
        .filter(|c| !matches!(c, '_' | '-' | '.'))
        .flat_map(char::to_lowercase)
        .collect();
    const NAMES: &[&str] = &[
        "token",
        "secret",
        "password",
        "passwd",
        "apikey",
        "accesskey",
        "privatekey",
    ];
    if !NAMES.iter().any(|name| folded.contains(name)) {
        return None;
    }
    let value = line[split + 1..]
        .trim()
        .trim_end_matches(',')
        .trim()
        .trim_matches(['"', '\'']);
    let looks_secret = value.len() >= 16
        && !value.contains(char::is_whitespace)
        && !value.starts_with(['$', '{', '<', '/', '~', '.'])
        && !value.contains("://")
        && value.chars().any(|c| c.is_ascii_alphabetic())
        && value.chars().any(|c| c.is_ascii_digit());
    looks_secret.then(|| format!("value of {key}"))
}

fn is_literal(entry: &str) -> bool {
    !entry.contains(['*', '?', '[', '{'])
}

/// Read a file for scanning. `None` when it is missing, not a regular
/// file, or too large. `Some(Err(()))` when it is not text.
fn read_text(path: &Path) -> Option<Result<String, ()>> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    Some(String::from_utf8(bytes).map_err(|_| ()))
}

fn scan_synced(home: &Path, rel: &str, out: &mut Vec<Finding>) {
    if let Some(Ok(text)) = read_text(&home.join(rel)) {
        for (line, kind) in scan_text(&text) {
            out.push(Finding {
                file: rel.to_string(),
                line: Some(line),
                kind,
                secret_file: false,
            });
        }
    }
}

fn walk_synced(home: &Path, rel: &str, depth: usize, budget: &mut usize, out: &mut Vec<Finding>) {
    let Ok(entries) = std::fs::read_dir(home.join(rel)) else {
        return;
    };
    let mut names: Vec<_> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    for name in names {
        if *budget == 0 {
            return;
        }
        let child = format!("{}/{name}", rel.trim_end_matches('/'));
        let Ok(meta) = std::fs::symlink_metadata(home.join(&child)) else {
            continue;
        };
        if meta.is_dir() {
            if depth < MAX_DEPTH {
                walk_synced(home, &child, depth + 1, budget, out);
            }
        } else if meta.is_file() {
            *budget -= 1;
            scan_synced(home, &child, out);
        }
    }
}

/// Scan one profile folder against its adapter.
///
/// - `secret` entries: a file that is present is flagged when it holds a
///   token-looking value or is not text; a credential folder is flagged
///   when it is not empty.
/// - `sync` entries: token-looking values are flagged. `state` entries
///   (transcripts) are not scanned.
pub fn scan_profile(home: &Path, adapter: &Adapter) -> Vec<Finding> {
    let mut out = Vec::new();
    for entry in adapter.secret.iter().filter(|e| is_literal(e)) {
        let rel = entry.trim_end_matches('/');
        let path = home.join(rel);
        let present = |line: Option<usize>| Finding {
            file: rel.to_string(),
            line,
            kind: "credentials".to_string(),
            secret_file: true,
        };
        if path.is_dir() {
            let not_empty = std::fs::read_dir(&path).is_ok_and(|mut d| d.next().is_some());
            if not_empty {
                out.push(present(None));
            }
            continue;
        }
        match read_text(&path) {
            Some(Ok(text)) => {
                if let Some((line, _)) = scan_text(&text).into_iter().next() {
                    out.push(present(Some(line)));
                }
            }
            Some(Err(())) => out.push(present(None)),
            // Missing, or too large to read: only the latter is suspicious.
            None if path.is_file() => out.push(present(None)),
            None => {}
        }
    }
    let mut budget = MAX_FILES;
    for entry in adapter.sync.iter().filter(|e| is_literal(e)) {
        let rel = entry.trim_end_matches('/');
        if home.join(rel).is_dir() {
            walk_synced(home, rel, 1, &mut budget, &mut out);
        } else {
            scan_synced(home, rel, &mut out);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use roam_profiles::Registry;

    const GH_TOKEN: &str = "gho_0123456789abcdefghijABCDEFGHIJ012345";

    #[test]
    fn recognises_tokens_and_keyed_values() {
        let kinds = |text: &str| -> Vec<String> {
            scan_text(text).into_iter().map(|(_, kind)| kind).collect()
        };
        assert_eq!(
            kinds(&format!("    oauth_token: {GH_TOKEN}")),
            ["GitHub token"]
        );
        assert_eq!(
            kinds("token = glpat-abcdefghij0123456789"),
            ["GitLab token"]
        );
        assert_eq!(
            kinds("aws_access_key_id = AKIAIOSFODNN7EXAMPLE"),
            ["AWS access key"]
        );
        assert_eq!(
            kinds("aws_secret_access_key = wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY"),
            ["value of aws_secret_access_key"]
        );
        assert_eq!(
            kinds(r#"  "apiKey": "9f8e7d6c5b4a39281706f5e4d3c2b1a0","#),
            ["value of apiKey"]
        );
        // Not secrets: counters, references, paths, empty values, prose.
        for line in [
            r#""max_tokens": 4096"#,
            "token: $GITLAB_TOKEN",
            "api_key: {{ env.KEY }}",
            "token_file: /Users/me/.config/token1234567890",
            "token:",
            "git_protocol: https",
            "the token is stored in the keychain: see docs1234567890",
        ] {
            assert_eq!(kinds(line), Vec::<String>::new(), "{line}");
        }
    }

    #[test]
    fn flags_secret_files_with_tokens_and_tokens_in_synced_files() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let registry = Registry::built_in();
        let gh = registry.get("gh").unwrap();

        // hosts.yml without a token (keyring in use) is fine.
        std::fs::write(home.join("hosts.yml"), "github.com:\n    user: me\n").unwrap();
        std::fs::write(home.join("config.yml"), "git_protocol: https\n").unwrap();
        assert_eq!(scan_profile(home, gh), []);

        std::fs::write(
            home.join("hosts.yml"),
            format!("github.com:\n    oauth_token: {GH_TOKEN}\n"),
        )
        .unwrap();
        std::fs::write(
            home.join("config.yml"),
            format!("aliases:\n    x: api -H 'Authorization: {GH_TOKEN}'\n"),
        )
        .unwrap();
        let found = scan_profile(home, gh);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].describe(), "plain-text credentials in hosts.yml:2");
        assert_eq!(
            found[1].describe(),
            "GitHub token in synced file config.yml:2"
        );
        assert!(found.iter().all(|f| !f.describe().contains(GH_TOKEN)));

        // A synced folder is walked.
        let claude = registry.get("claude").unwrap();
        std::fs::create_dir_all(home.join("skills/deploy")).unwrap();
        std::fs::write(
            home.join("skills/deploy/SKILL.md"),
            "use glpat-abcdefghij0123456789\n",
        )
        .unwrap();
        let found = scan_profile(home, claude);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].file, "skills/deploy/SKILL.md");
    }
}
