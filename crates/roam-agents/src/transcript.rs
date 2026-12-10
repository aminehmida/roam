//! Reading as little of a transcript as possible: a bounded head and tail,
//! and from those only the working directory, a title and the owning
//! account. Tolerates lines cut by the window and files still being
//! written.
//!
//! Shapes read (one JSON object per line):
//! - Claude Code: conversation entries carry a top-level `cwd`; metadata
//!   lines are `{"type":"custom-title","customTitle":…}`,
//!   `{"type":"ai-title","aiTitle":…}`, `{"type":"summary","summary":…}`,
//!   `{"type":"last-prompt","lastPrompt":…}` and
//!   `{"type":"session-owner","accountUuid":…}`.
//! - Codex rollouts: `{"type":"session_meta","payload":{"cwd":…}}`, then
//!   `event_msg`/`response_item` lines with the user's messages.

use serde_json::Value;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Bytes read from the start of a transcript.
pub(crate) const HEAD_BYTES: u64 = 64 * 1024;
/// Bytes read from the end of a transcript.
pub(crate) const TAIL_BYTES: u64 = 64 * 1024;
/// Longest title kept, in characters.
const TITLE_CHARS: usize = 80;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Meta {
    pub cwd: Option<PathBuf>,
    pub title: Option<String>,
    /// The account that owns the session, when the transcript records it.
    pub account: Option<String>,
}

/// Read the head and tail of `path` (`size` bytes long) and extract [`Meta`].
/// `slug` is the name of the folder the file is in: for Claude Code it is
/// the slug of the directory the session must be resumed from.
pub(crate) fn read_meta(path: &Path, size: u64, slug: Option<&str>) -> std::io::Result<Meta> {
    let mut file = std::fs::File::open(path)?;
    if size <= HEAD_BYTES + TAIL_BYTES {
        let mut all = Vec::new();
        file.by_ref()
            .take(HEAD_BYTES + TAIL_BYTES)
            .read_to_end(&mut all)?;
        return Ok(scan(&all, &[], slug));
    }
    let mut head = Vec::new();
    file.by_ref().take(HEAD_BYTES).read_to_end(&mut head)?;
    file.seek(SeekFrom::Start(size - TAIL_BYTES))?;
    let mut tail = Vec::new();
    file.take(TAIL_BYTES).read_to_end(&mut tail)?;
    Ok(scan(&head, &tail, slug))
}

/// Claude Code's folder name for a working directory: every character that
/// is not an ASCII letter or digit becomes `-`.
pub(crate) fn claude_slug(dir: &str) -> String {
    dir.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

#[derive(Default)]
struct Scan {
    /// Working directories from whole lines, in file order.
    cwds: Vec<String>,
    /// Working directories fished out of cut lines.
    partial_cwds: Vec<String>,
    custom_title: Option<String>,
    ai_title: Option<String>,
    summary: Option<String>,
    first_prompt: Option<String>,
    last_prompt: Option<String>,
    account: Option<String>,
}

/// Extract [`Meta`] from the first bytes and the last bytes of a transcript.
/// `tail` is empty when `head` is the whole file. The last line of `head`
/// and the first line of `tail` may be cut anywhere.
pub(crate) fn scan(head: &[u8], tail: &[u8], slug: Option<&str>) -> Meta {
    let mut scan = Scan::default();
    for window in [head, tail] {
        let text = String::from_utf8_lossy(window);
        for line in text.split('\n') {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            match serde_json::from_str::<Value>(line) {
                Ok(Value::Object(entry)) => scan.entry(&entry),
                // Cut by the window, or half-written: only look for the
                // directory, which a whole line may not have given.
                _ => {
                    if let Some(cwd) = string_field(line, "cwd") {
                        scan.partial_cwds.push(cwd);
                    }
                }
            }
        }
    }
    let candidates = || scan.cwds.iter().chain(scan.partial_cwds.iter());
    let cwd = slug
        .and_then(|slug| candidates().find(|cwd| claude_slug(cwd) == slug))
        .or_else(|| candidates().next())
        .map(PathBuf::from);
    let title = [
        &scan.custom_title,
        &scan.ai_title,
        &scan.summary,
        &scan.first_prompt,
        &scan.last_prompt,
    ]
    .into_iter()
    .find_map(|title| title.as_deref().and_then(clean_title));
    Meta {
        cwd,
        title,
        account: scan.account,
    }
}

impl Scan {
    fn entry(&mut self, entry: &serde_json::Map<String, Value>) {
        let text = |value: Option<&Value>| value.and_then(Value::as_str).map(str::to_string);
        let kind = entry.get("type").and_then(Value::as_str).unwrap_or("");
        let payload = entry.get("payload").and_then(Value::as_object);

        let cwd = text(entry.get("cwd")).or_else(|| text(payload.and_then(|p| p.get("cwd"))));
        if let Some(cwd) = cwd.filter(|cwd| !cwd.is_empty()) {
            self.cwds.push(cwd);
        }

        match kind {
            // The newest of each wins: the tail is scanned after the head.
            "custom-title" => {
                self.custom_title = text(entry.get("customTitle")).or(self.custom_title.take())
            }
            "ai-title" => self.ai_title = text(entry.get("aiTitle")).or(self.ai_title.take()),
            "summary" => self.summary = text(entry.get("summary")).or(self.summary.take()),
            "last-prompt" => {
                self.last_prompt = text(entry.get("lastPrompt")).or(self.last_prompt.take())
            }
            "session-owner" => {
                self.account = text(entry.get("accountUuid")).or(self.account.take())
            }
            // Claude Code: a prompt the user typed.
            "user" => {
                let meta = |key: &str| entry.get(key).and_then(Value::as_bool).unwrap_or(false);
                if self.first_prompt.is_none() && !meta("isMeta") && !meta("isSidechain") {
                    self.first_prompt = entry
                        .get("message")
                        .and_then(|message| message.get("content"))
                        .and_then(prompt_text);
                }
            }
            // Codex: `event_msg` carries the prompt as typed.
            "event_msg" => {
                let is_user = payload
                    .and_then(|p| p.get("type"))
                    .and_then(Value::as_str)
                    .is_some_and(|t| t == "user_message");
                if is_user && self.first_prompt.is_none() {
                    self.first_prompt =
                        payload.and_then(|p| p.get("message")).and_then(prompt_text);
                }
            }
            "response_item" | "message" => {
                let item = if kind == "message" {
                    Some(entry)
                } else {
                    payload
                };
                let is_user = item
                    .and_then(|i| i.get("role"))
                    .and_then(Value::as_str)
                    .is_some_and(|role| role == "user");
                if is_user && self.first_prompt.is_none() {
                    self.first_prompt = item.and_then(|i| i.get("content")).and_then(prompt_text);
                }
            }
            _ => {}
        }
    }
}

/// The text a user typed: a string, or the first text block of an array.
/// Wrapped content (`<command-name>…`, `<environment_context>…`) and tool
/// results are not prompts.
fn prompt_text(content: &Value) -> Option<String> {
    let usable = |text: &str| {
        let text = text.trim();
        (!text.is_empty() && !text.starts_with('<')).then(|| text.to_string())
    };
    match content {
        Value::String(text) => usable(text),
        Value::Array(blocks) => blocks.iter().find_map(|block| {
            let kind = block.get("type").and_then(Value::as_str)?;
            if kind != "text" && kind != "input_text" {
                return None;
            }
            usable(block.get("text").and_then(Value::as_str)?)
        }),
        _ => None,
    }
}

/// One line, single spaces, at most [`TITLE_CHARS`] characters.
fn clean_title(raw: &str) -> Option<String> {
    let line = raw.lines().map(str::trim).find(|line| !line.is_empty())?;
    let words: Vec<&str> = line.split_whitespace().collect();
    let joined = words.join(" ");
    if joined.chars().count() <= TITLE_CHARS {
        return Some(joined);
    }
    let mut cut: String = joined.chars().take(TITLE_CHARS - 1).collect();
    cut.push('…');
    Some(cut)
}

/// The value of the first `"name":"…"` in a piece of JSON text that may be
/// cut at either end.
fn string_field(text: &str, name: &str) -> Option<String> {
    let needle = format!("\"{name}\":");
    let mut rest = text;
    while let Some(at) = rest.find(&needle) {
        let after = rest[at + needle.len()..].trim_start();
        if after.starts_with('"')
            && let Some(Ok(value)) = serde_json::Deserializer::from_str(after)
                .into_iter::<String>()
                .next()
            && !value.is_empty()
        {
            return Some(value);
        }
        rest = &rest[at + needle.len()..];
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(items: &[Value]) -> Vec<u8> {
        let mut out = String::new();
        for item in items {
            out.push_str(&item.to_string());
            out.push('\n');
        }
        out.into_bytes()
    }

    #[test]
    fn claude_shape_prefers_custom_then_ai_title() {
        let head = lines(&[
            serde_json::json!({"type": "mode", "mode": "normal", "sessionId": "s"}),
            serde_json::json!({"type": "session-owner", "accountUuid": "acct-1", "sessionId": "s"}),
            serde_json::json!({"type": "user", "isMeta": true, "cwd": "/w/acme/api",
                "message": {"role": "user", "content": "<local-command-caveat>x</local-command-caveat>"}}),
            serde_json::json!({"type": "user", "cwd": "/w/acme/api",
                "message": {"role": "user", "content": "fix   the rate\nlimiter"}}),
            serde_json::json!({"type": "ai-title", "aiTitle": "Old title", "sessionId": "s"}),
        ]);
        let tail = lines(&[
            serde_json::json!({"type": "ai-title", "aiTitle": "Fix rate limiter", "sessionId": "s"}),
            serde_json::json!({"type": "last-prompt", "lastPrompt": "thanks", "sessionId": "s"}),
        ]);
        let meta = scan(&head, &tail, Some("-w-acme-api"));
        assert_eq!(meta.cwd.as_deref(), Some(Path::new("/w/acme/api")));
        assert_eq!(meta.title.as_deref(), Some("Fix rate limiter"));
        assert_eq!(meta.account.as_deref(), Some("acct-1"));

        let mut with_custom = tail.clone();
        with_custom.extend(lines(&[
            serde_json::json!({"type": "custom-title", "customTitle": "limiter"}),
        ]));
        assert_eq!(
            scan(&head, &with_custom, None).title.as_deref(),
            Some("limiter")
        );

        // No title lines: the first real prompt, on one line.
        let bare = lines(&[serde_json::json!({"type": "user", "cwd": "/w",
            "message": {"content": [{"type": "tool_result", "content": "x"}, {"type": "text", "text": "fix   the rate\nlimiter"}]}})]);
        assert_eq!(
            scan(&bare, &[], None).title.as_deref(),
            Some("fix the rate")
        );
    }

    #[test]
    fn the_directory_that_matches_the_slug_wins() {
        let head = lines(&[
            serde_json::json!({"type": "user", "cwd": "/w/acme/api/sub", "message": {"content": "a"}}),
            serde_json::json!({"type": "assistant", "cwd": "/w/acme/api"}),
        ]);
        assert_eq!(
            scan(&head, &[], Some("-w-acme-api")).cwd.unwrap(),
            Path::new("/w/acme/api")
        );
        assert_eq!(
            scan(&head, &[], Some("-elsewhere")).cwd.unwrap(),
            Path::new("/w/acme/api/sub")
        );
        assert_eq!(
            claude_slug("/Users/me/My Code/a.b_c"),
            "-Users-me-My-Code-a-b-c"
        );
    }

    #[test]
    fn cut_lines_are_tolerated() {
        // The head ends inside an entry whose `cwd` comes before the cut.
        let whole = serde_json::json!({"parentUuid": null, "cwd": "/w/x y", "type": "user",
            "message": {"content": "p".repeat(500)}})
        .to_string();
        let head = &whole.as_bytes()[..60];
        // The tail starts inside a line, then has a whole one, then a
        // half-written one.
        let mut tail = b"ted text\"}}\n".to_vec();
        tail.extend(lines(&[
            serde_json::json!({"type": "ai-title", "aiTitle": "T"}),
        ]));
        tail.extend(b"{\"type\":\"custom-title\",\"customTi");
        let meta = scan(head, &tail, None);
        assert_eq!(meta.cwd.unwrap(), Path::new("/w/x y"));
        assert_eq!(meta.title.as_deref(), Some("T"));
        // Garbage and invalid UTF-8 give nothing, without failing.
        assert_eq!(scan(&[0xff, 0xfe, b'\n', b'{'], &[], None), Meta::default());
    }

    #[test]
    fn codex_shape() {
        let head = lines(&[
            serde_json::json!({"timestamp": "2026-01-02T03:04:05Z", "type": "session_meta",
                "payload": {"id": "u", "cwd": "/w/infra", "cli_version": "1.0"}}),
            serde_json::json!({"type": "response_item", "payload": {"type": "message", "role": "user",
                "content": [{"type": "input_text", "text": "<environment_context>…</environment_context>"}]}}),
            serde_json::json!({"type": "event_msg", "payload": {"type": "user_message", "message": "plan review"}}),
        ]);
        let meta = scan(&head, &[], Some("02"));
        assert_eq!(meta.cwd.unwrap(), Path::new("/w/infra"));
        assert_eq!(meta.title.as_deref(), Some("plan review"));
    }

    #[test]
    fn long_titles_are_cut() {
        let head = lines(&[serde_json::json!({"type": "summary", "summary": "é".repeat(200)})]);
        let title = scan(&head, &[], None).title.unwrap();
        assert_eq!(title.chars().count(), TITLE_CHARS);
        assert!(title.ends_with('…'));
    }
}
