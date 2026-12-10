//! A small glob matcher for adapter session paths
//! (`projects/*/*.jsonl`, `sessions/**/rollout-*.jsonl`).

/// Whether the `/`-separated `path` matches `pattern`. `*` and `?` stay
/// inside one path segment; a `**` segment matches any number of segments,
/// none included.
pub fn matches(pattern: &str, path: &str) -> bool {
    let pattern: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
    let path: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    segments(&pattern, &path)
}

fn segments(pattern: &[&str], path: &[&str]) -> bool {
    match pattern.split_first() {
        None => path.is_empty(),
        Some((&"**", rest)) => (0..=path.len()).any(|skip| segments(rest, &path[skip..])),
        Some((first, rest)) => match path.split_first() {
            Some((name, path_rest)) => {
                segment(first.as_bytes(), name.as_bytes()) && segments(rest, path_rest)
            }
            None => false,
        },
    }
}

fn segment(pattern: &[u8], name: &[u8]) -> bool {
    match pattern.split_first() {
        None => name.is_empty(),
        Some((b'*', rest)) => (0..=name.len()).any(|skip| segment(rest, &name[skip..])),
        Some((b'?', rest)) => !name.is_empty() && segment(rest, &name[1..]),
        Some((c, rest)) => name.first() == Some(c) && segment(rest, &name[1..]),
    }
}

#[cfg(test)]
mod tests {
    use super::matches;

    #[test]
    fn matches_session_globs() {
        assert!(matches(
            "projects/*/*.jsonl",
            "projects/-Users-me-acme/049921b8.jsonl"
        ));
        assert!(!matches("projects/*/*.jsonl", "projects/049921b8.jsonl"));
        assert!(!matches("projects/*/*.jsonl", "projects/a/b/c.jsonl"));
        assert!(!matches("projects/*/*.jsonl", "projects/a/c.json"));
        let codex = "sessions/**/rollout-*.jsonl";
        assert!(matches(codex, "sessions/2026/12/03/rollout-1.jsonl"));
        assert!(matches(codex, "sessions/rollout-1.jsonl"));
        assert!(!matches(codex, "sessions/2026/notes.jsonl"));
        assert!(matches("a?c", "abc"));
        assert!(!matches("a?c", "ac"));
    }
}
