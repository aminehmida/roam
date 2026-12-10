//! Small text helpers.

use std::path::Path;

/// A path for display: `~/src/acme` when it is under `home`.
pub fn tilde(path: &Path, home: &Path) -> String {
    match path.strip_prefix(home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

/// A path as one shell word, quoted only when it needs to be.
pub fn shell_word(path: &Path) -> String {
    let text = path.display().to_string();
    let plain = !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '+' | ':'));
    if plain {
        text
    } else {
        roam_profiles::hook::posix_quote(&text)
    }
}

/// The first non-empty line, trimmed and cut to a sensible length.
pub fn first_line(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    let mut out: String = line.chars().take(120).collect();
    if line.chars().count() > 120 {
        out.push('…');
    }
    out
}

/// `45s`, `5m`, `3h`, `9d`.
pub fn age(secs: i64) -> String {
    let secs = secs.max(0);
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m", secs / 60),
        3600..86400 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86400),
    }
}

/// The first version-looking word of a `--version` output:
/// `2.1.335 (Claude Code)` → `2.1.335`, `syncthing v2.1.7 "x"` → `2.1.7`.
pub fn parse_version(text: &str) -> Option<String> {
    text.split_whitespace().find_map(|word| {
        let word = word.trim_matches(|c: char| matches!(c, '(' | ')' | ',' | ';' | '"'));
        let word = word.strip_prefix('v').unwrap_or(word);
        (word.starts_with(|c: char| c.is_ascii_digit()) && word.contains('.'))
            .then(|| word.to_string())
    })
}

/// The numeric parts of a version, for ordering: `2.1.335` → `[2, 1, 335]`.
/// `None` when it has none.
pub fn version_numbers(version: &str) -> Option<Vec<u64>> {
    let core: &str = version
        .split(|c: char| !(c.is_ascii_digit() || c == '.'))
        .next()
        .unwrap_or("");
    let parts: Vec<u64> = core
        .split('.')
        .filter(|p| !p.is_empty())
        .map(|p| p.parse().ok())
        .collect::<Option<_>>()?;
    (!parts.is_empty()).then_some(parts)
}

/// Turn JSON with comments and trailing commas (VS Code settings) into
/// plain JSON.
pub fn strip_jsonc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            match c {
                '\\' => out.extend(chars.next()),
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => {
                in_string = true;
                out.push(c);
            }
            '/' if chars.peek() == Some(&'/') => {
                for next in chars.by_ref() {
                    if next == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut previous = ' ';
                for next in chars.by_ref() {
                    if previous == '*' && next == '/' {
                        break;
                    }
                    previous = next;
                }
            }
            '}' | ']' => {
                // Drop a trailing comma before the closing bracket.
                let kept = out.trim_end().len();
                if out[..kept].ends_with(',') {
                    out.truncate(kept - 1);
                }
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

/// Whether an ignore-style file (`.dockerignore`, `.npmignore`,
/// `info/exclude`) has a line that covers `name` at the top level.
pub fn ignore_file_covers(text: &str, name: &str) -> bool {
    text.lines().any(|line| {
        let line = line.trim();
        if line.starts_with('#') || line.starts_with('!') {
            return false;
        }
        let line = line.strip_prefix("**/").unwrap_or(line);
        let line = line.strip_prefix('/').unwrap_or(line);
        let line = line.strip_suffix("/**").unwrap_or(line);
        let line = line.strip_suffix('/').unwrap_or(line);
        line == name || matches!(line, "*" | "**" | ".*")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(
            parse_version("2.1.335 (Claude Code)").as_deref(),
            Some("2.1.335")
        );
        assert_eq!(
            parse_version("codex-cli 0.50.0\n").as_deref(),
            Some("0.50.0")
        );
        assert_eq!(
            parse_version("syncthing v2.1.7 \"Hafnium\" (go1.25)").as_deref(),
            Some("2.1.7")
        );
        assert_eq!(parse_version("no version here"), None);
        assert!(version_numbers("2.1.335") > version_numbers("2.1.311"));
        assert!(version_numbers("2026.12.2") > version_numbers("2026.5.7"));
        assert_eq!(version_numbers("1.2.3-beta"), Some(vec![1, 2, 3]));
        assert_eq!(version_numbers("nightly"), None);
    }

    #[test]
    fn jsonc_becomes_json() {
        let text = r#"{
            // a comment
            "git.autofetch": true, /* inline */
            "url": "http://x//y", "list": [1, 2, ],
        }"#;
        let value: serde_json::Value = serde_json::from_str(&strip_jsonc(text)).unwrap();
        assert_eq!(value["git.autofetch"], true);
        assert_eq!(value["url"], "http://x//y");
        assert_eq!(value["list"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn ignore_lines() {
        assert!(ignore_file_covers("node_modules\n.roam/\n", ".roam"));
        assert!(ignore_file_covers("/.roam\n", ".roam"));
        assert!(ignore_file_covers("**/.roam/**\n", ".roam"));
        assert!(ignore_file_covers(".*\n", ".roam"));
        assert!(!ignore_file_covers("# .roam\n!.roam\n.roamx\n", ".roam"));
    }

    #[test]
    fn display_helpers() {
        let home = Path::new("/h");
        assert_eq!(tilde(Path::new("/h/src/acme"), home), "~/src/acme");
        assert_eq!(tilde(home, home), "~");
        assert_eq!(tilde(Path::new("/x"), home), "/x");
        assert_eq!(shell_word(Path::new("/h/a b")), "'/h/a b'");
        assert_eq!(
            (age(59), age(300), age(7200), age(9 * 86400)),
            ("59s".into(), "5m".into(), "2h".into(), "9d".into())
        );
    }
}
