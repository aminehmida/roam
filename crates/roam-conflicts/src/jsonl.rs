//! Union merge for tree-shaped JSONL transcripts (Claude Code).
//!
//! Every entry carries its own `uuid` and its parent's (`parentUuid`), so
//! two diverged copies of a session are two branches of one tree and the
//! union of their lines is a valid transcript holding both.
//!
//! Which branch does resume show? Claude Code (checked against 2.1.335)
//! loads every line into a map by `uuid`, finds the leaves (entries nobody
//! names as parent) and resumes the user/assistant leaf with the greatest
//! `timestamp`; older versions and other readers take the last entry in
//! the file. The merge satisfies both: the side holding the newest
//! timestamp is the *base*, its order is kept, and the lines only the other
//! side has are inserted just before the base's own trailing lines, so the
//! newest branch's leaf is the last line of the file.
//!
//! A union alone would hide the older branch from a resumed session, which
//! follows one chain of parents. So when the two sides are two straight
//! branches off one shared entry, the newer branch is chained after the
//! older one: its first entry's `parentUuid` is changed to the older
//! branch's last entry, and the resumed session sees both, oldest first.
//! It is the only byte a merge changes, and it is skipped (the tree stays
//! as it is) when the older branch ends with a tool call still waiting for
//! its result, or when either branch forks, compacts or starts afresh.

use serde::Deserialize;
use std::collections::{HashMap, HashSet};

/// The result of [`merge_tree`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Merged {
    /// The merged file. Every line ends with a newline.
    pub bytes: Vec<u8>,
    /// Whether `current` held the newest entry (ties go to `current`).
    pub base_is_current: bool,
    /// Lines taken from the other side.
    pub added: usize,
    /// Entries of the other side whose `uuid` the base also has, with
    /// different content (beyond the parent link a merge chains). The
    /// base's version is kept, so the caller must keep the other file to
    /// lose nothing.
    pub shadowed: usize,
    /// Whether the newer branch was chained after the older one.
    pub chained: bool,
}

#[derive(Deserialize)]
struct Head {
    #[serde(default)]
    uuid: Option<serde_json::Value>,
    #[serde(default)]
    timestamp: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Key<'a> {
    /// An entry with an id.
    Id(String),
    /// A line without one (summaries, snapshots, lines that fail to
    /// parse): identified by its bytes.
    Raw(&'a [u8]),
}

struct Line<'a> {
    raw: &'a [u8],
    key: Key<'a>,
}

struct Side<'a> {
    lines: Vec<Line<'a>>,
    /// A last line with no newline that does not parse: a write caught
    /// halfway.
    truncated: Option<&'a [u8]>,
    /// Newest entry timestamp, in milliseconds.
    newest: Option<i64>,
}

fn parse_side(bytes: &[u8]) -> Side<'_> {
    let mut side = Side {
        lines: Vec::new(),
        truncated: None,
        newest: None,
    };
    let unterminated = !bytes.ends_with(b"\n");
    let mut seen = HashSet::new();
    let mut segments = bytes.split(|b| *b == b'\n').peekable();
    while let Some(raw) = segments.next() {
        // A byte-for-byte repeat of an earlier line says nothing new.
        if raw.trim_ascii().is_empty() || !seen.insert(raw) {
            continue;
        }
        let is_last = segments.peek().is_none();
        match serde_json::from_slice::<Head>(raw) {
            Ok(head) => {
                let key = match head.uuid.as_ref().and_then(|u| u.as_str()) {
                    Some(uuid) if !uuid.is_empty() => {
                        side.newest = side
                            .newest
                            .max(head.timestamp.as_ref().and_then(timestamp_ms));
                        Key::Id(uuid.to_string())
                    }
                    _ => Key::Raw(raw),
                };
                side.lines.push(Line { raw, key });
            }
            Err(_) if is_last && unterminated => side.truncated = Some(raw),
            Err(_) => side.lines.push(Line {
                raw,
                key: Key::Raw(raw),
            }),
        }
    }
    side
}

/// Milliseconds since the epoch from an RFC 3339 string or a number
/// (seconds or milliseconds).
fn timestamp_ms(value: &serde_json::Value) -> Option<i64> {
    if let Some(n) = value.as_f64() {
        return Some(if n.abs() < 1e11 {
            (n * 1000.0) as i64
        } else {
            n as i64
        });
    }
    let s = value.as_str()?.as_bytes();
    let num = |range: std::ops::Range<usize>| -> Option<i64> {
        let part = s.get(range)?;
        if part.is_empty() || !part.iter().all(u8::is_ascii_digit) {
            return None;
        }
        std::str::from_utf8(part).ok()?.parse().ok()
    };
    let sep = |i: usize, c: u8| s.get(i).is_some_and(|b| *b == c);
    if !(sep(4, b'-')
        && sep(7, b'-')
        && (sep(10, b'T') || sep(10, b't') || sep(10, b' '))
        && sep(13, b':')
        && sep(16, b':'))
    {
        return None;
    }
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, sec) = (num(11..13)?, num(14..16)?, num(17..19)?);
    let mut i = 19;
    let mut ms = 0;
    if sep(i, b'.') {
        i += 1;
        let start = i;
        while s.get(i).is_some_and(u8::is_ascii_digit) {
            if i - start < 3 {
                ms = ms * 10 + i64::from(s[i] - b'0');
            }
            i += 1;
        }
        for _ in (i - start)..3 {
            ms *= 10;
        }
    }
    let offset_min = match s.get(i) {
        None | Some(b'Z') | Some(b'z') => 0,
        Some(sign @ (b'+' | b'-')) => {
            let minutes = num(i + 1..i + 3)? * 60 + num(i + 4..i + 6).unwrap_or(0);
            if *sign == b'+' { minutes } else { -minutes }
        }
        Some(_) => return None,
    };
    // Days from the civil date (Howard Hinnant's algorithm).
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (if mo > 2 { mo - 3 } else { mo + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some((((days * 24 + h) * 60 + mi - offset_min) * 60 + sec) * 1000 + ms)
}

/// Merge two versions of a tree-shaped transcript.
///
/// - Union by entry id (`uuid`); lines without an id are identified by
///   their bytes. Nothing that parses is dropped, and neither is a line
///   that fails to parse.
/// - The base's lines keep their order and bytes; the other side's own
///   lines keep their relative order. Blank lines and byte-for-byte
///   repeats of an earlier line are the only things left out.
/// - A truncated last line (no newline, not valid JSON) is dropped only
///   when the other side has the complete line; otherwise it is kept as a
///   line of its own.
/// - Idempotent: merging the result with either input returns it unchanged.
pub fn merge_tree(current: &[u8], other: &[u8]) -> Merged {
    let mut cur = parse_side(current);
    let mut oth = parse_side(other);
    absorb_truncated(&mut cur, &oth);
    absorb_truncated(&mut oth, &cur);

    let base_is_current = cur.newest >= oth.newest;
    let (base, extra) = if base_is_current {
        (&cur, &oth)
    } else {
        (&oth, &cur)
    };

    let mut base_keys: HashMap<&Key, Vec<usize>> = HashMap::new();
    for (i, line) in base.lines.iter().enumerate() {
        base_keys.entry(&line.key).or_default().push(i);
    }
    let mut extra_keys: HashMap<&Key, &[u8]> = HashMap::new();
    let mut extra_only = Vec::new();
    let mut shadowed = 0;
    for line in &extra.lines {
        let is_id = matches!(line.key, Key::Id(_));
        if let Some(at) = base_keys.get(&line.key) {
            if is_id
                && !at
                    .iter()
                    .any(|i| same_but_parent(base.lines[*i].raw, line.raw))
            {
                shadowed += 1;
            }
        } else if let Some(first) = extra_keys.get(&line.key) {
            if is_id && !same_but_parent(first, line.raw) {
                shadowed += 1;
            }
            continue;
        } else {
            extra_only.push(line.raw);
        }
        extra_keys.entry(&line.key).or_insert(line.raw);
    }

    // The base's trailing run of lines the other side lacks stays last.
    let mut split = base.lines.len();
    while split > 0 && !extra_keys.contains_key(&base.lines[split - 1].key) {
        split -= 1;
    }
    if extra_only.is_empty() {
        split = base.lines.len();
    }

    let chain = chain_after(base, &extra_only, &extra_keys);
    let size = current.len() + other.len() + 2;
    let mut bytes = Vec::with_capacity(size + 64);
    let head = base.lines[..split].iter().map(|l| l.raw);
    let tail = base.lines[split..].iter().map(|l| l.raw);
    for raw in head.chain(extra_only.iter().copied()).chain(tail) {
        match &chain {
            Some((from, to)) if std::ptr::eq(*from, raw) => bytes.extend_from_slice(to),
            _ => bytes.extend_from_slice(raw),
        }
        bytes.push(b'\n');
    }
    Merged {
        bytes,
        base_is_current,
        added: extra_only.len(),
        shadowed,
        chained: chain.is_some(),
    }
}

/// What a merge reads of an entry to chain branches.
#[derive(Deserialize)]
struct Link {
    uuid: String,
    #[serde(rename = "parentUuid")]
    parent: Option<String>,
    #[serde(default, rename = "type")]
    kind: String,
    #[serde(default, rename = "isSidechain")]
    sidechain: bool,
    #[serde(default, rename = "logicalParentUuid")]
    logical_parent: Option<serde_json::Value>,
    #[serde(default)]
    message: Option<serde_json::Value>,
}

fn link(raw: &[u8]) -> Option<Link> {
    serde_json::from_slice(raw).ok()
}

/// The base's line to re-parent and its new bytes, when the other side's
/// own entries are one straight branch off an entry both sides have, the
/// base's own entries leave that entry by exactly one child, and the
/// other branch ends on a complete turn.
fn chain_after<'a>(
    base: &Side<'a>,
    extra_only: &[&[u8]],
    extra_keys: &HashMap<&Key, &[u8]>,
) -> Option<(&'a [u8], Vec<u8>)> {
    // The other branch: every entry with an id, in file order, each the
    // child of the one before; the first hangs off a shared entry.
    let mut branch = Vec::new();
    for raw in extra_only {
        let Ok(head) = serde_json::from_slice::<Head>(raw) else {
            continue;
        };
        if head
            .uuid
            .as_ref()
            .and_then(|u| u.as_str())
            .is_none_or(str::is_empty)
        {
            continue;
        }
        let entry = link(raw)?;
        if entry.sidechain || entry.logical_parent.is_some() {
            return None;
        }
        let parent = entry.parent.as_deref()?;
        if let Some(previous) = branch.last().map(|e: &Link| e.uuid.as_str()) {
            if parent != previous {
                return None;
            }
        } else if !extra_keys.contains_key(&Key::Id(parent.to_string()))
            || !base
                .lines
                .iter()
                .any(|l| l.key == Key::Id(parent.to_string()))
        {
            return None;
        }
        branch.push(entry);
    }
    let fork = branch.first()?.parent.clone()?;
    let tip = branch.last()?.uuid.clone();
    // The other branch must not end on a tool call waiting for its result.
    let last_turn = branch
        .iter()
        .rev()
        .find(|e| e.kind == "user" || e.kind == "assistant")?;
    if last_turn.kind == "assistant" && calls_a_tool(last_turn.message.as_ref()) {
        return None;
    }
    // The base's own entries that hang off the fork: exactly one.
    let mut children = base.lines.iter().filter(|l| {
        matches!(&l.key, Key::Id(_))
            && !extra_keys.contains_key(&l.key)
            && link(l.raw).is_some_and(|e| e.parent.as_deref() == Some(fork.as_str()))
    });
    let first = children.next()?;
    if children.next().is_some() || link(first.raw)?.sidechain {
        return None;
    }
    let text = std::str::from_utf8(first.raw).ok()?;
    for (old, new) in [
        (
            format!("\"parentUuid\":\"{fork}\""),
            format!("\"parentUuid\":\"{tip}\""),
        ),
        (
            format!("\"parentUuid\": \"{fork}\""),
            format!("\"parentUuid\": \"{tip}\""),
        ),
    ] {
        if text.matches(&old).count() == 1 {
            return Some((first.raw, text.replacen(&old, &new, 1).into_bytes()));
        }
    }
    None
}

fn calls_a_tool(message: Option<&serde_json::Value>) -> bool {
    message
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_array())
        .is_some_and(|blocks| {
            blocks
                .iter()
                .any(|b| b.get("type").and_then(|t| t.as_str()) == Some("tool_use"))
        })
}

/// Two versions of one entry that differ at most in the parent link a
/// merge chains.
fn same_but_parent(a: &[u8], b: &[u8]) -> bool {
    if a == b {
        return true;
    }
    let parse = |raw: &[u8]| {
        serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(raw)
            .ok()
            .map(|mut m| {
                m.remove("parentUuid");
                m
            })
    };
    matches!((parse(a), parse(b)), (Some(x), Some(y)) if x == y)
}

/// Decide what to do with `side`'s truncated last line: drop it when it is
/// the beginning of a complete line on either side, else keep it as a line.
fn absorb_truncated<'a>(side: &mut Side<'a>, other: &Side<'_>) {
    let Some(cut) = side.truncated.take() else {
        return;
    };
    let complete_elsewhere = other
        .lines
        .iter()
        .chain(side.lines.iter())
        .any(|l| l.raw.len() > cut.len() && l.raw.starts_with(cut))
        || other
            .truncated
            .is_some_and(|t| t.len() > cut.len() && t.starts_with(cut));
    if !complete_elsewhere {
        side.lines.push(Line {
            raw: cut,
            key: Key::Raw(cut),
        });
    }
}

/// Entry ids of a transcript, in file order (for tests and diagnostics).
pub fn entry_ids(bytes: &[u8]) -> Vec<String> {
    parse_side(bytes)
        .lines
        .into_iter()
        .filter_map(|l| match l.key {
            Key::Id(id) => Some(id),
            Key::Raw(_) => None,
        })
        .collect()
}

/// A set of the distinct non-empty lines (for tests and diagnostics).
pub fn line_set(bytes: &[u8]) -> HashSet<&[u8]> {
    bytes
        .split(|b| *b == b'\n')
        .filter(|l| !l.trim_ascii().is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A line shaped like Claude Code's.
    fn entry(uuid: &str, parent: Option<&str>, kind: &str, ts: &str, text: &str) -> String {
        let parent = parent.map_or("null".to_string(), |p| format!("\"{p}\""));
        format!(
            r#"{{"parentUuid":{parent},"isSidechain":false,"userType":"external","cwd":"/Users/me/src/acme","sessionId":"049921b8-1c1f-4a9e-9a53-0d9d6a2b7c11","version":"2.1.335","gitBranch":"main","type":"{kind}","message":{{"role":"{kind}","content":"{text}"}},"uuid":"{uuid}","timestamp":"{ts}"}}"#
        )
    }

    fn file(lines: &[&str]) -> Vec<u8> {
        let mut out = Vec::new();
        for l in lines {
            out.extend_from_slice(l.as_bytes());
            out.push(b'\n');
        }
        out
    }

    fn lines(bytes: &[u8]) -> Vec<&str> {
        std::str::from_utf8(bytes).unwrap().lines().collect()
    }

    #[test]
    fn timestamps() {
        let ms = |s: &str| timestamp_ms(&serde_json::Value::String(s.into()));
        assert_eq!(ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(ms("2026-12-03T19:40:12.345Z"), Some(1_796_326_812_345));
        assert_eq!(ms("2026-12-03T19:40:12.3Z"), Some(1_796_326_812_300));
        assert_eq!(ms("2026-12-03T19:40:12.345678Z"), Some(1_796_326_812_345));
        assert_eq!(ms("2026-12-03T20:40:12+01:00"), ms("2026-12-03T19:40:12Z"));
        assert_eq!(ms("2026-12-03T14:40:12-05:00"), ms("2026-12-03T19:40:12Z"));
        assert_eq!(ms("2024-02-29T00:00:00Z"), Some(1_709_164_800_000));
        assert_eq!(ms("yesterday"), None);
        assert_eq!(ms("2026-12-03"), None);
        assert_eq!(
            timestamp_ms(&serde_json::json!(1_796_326_812)),
            Some(1_796_326_812_000)
        );
        assert_eq!(
            timestamp_ms(&serde_json::json!(1_796_326_812_345i64)),
            Some(1_796_326_812_345)
        );
    }

    #[test]
    fn two_branches_newest_last() {
        let summary = r#"{"type":"summary","summary":"fix rate limiter","leafUuid":"u2"}"#;
        let u1 = entry(
            "u1",
            None,
            "user",
            "2026-12-03T18:00:00.000Z",
            "fix the limiter",
        );
        let u2 = entry(
            "u2",
            Some("u1"),
            "assistant",
            "2026-12-03T18:00:05.000Z",
            "done",
        );
        // Laptop continued at 18:30, desktop at 19:40.
        let l3 = entry(
            "l3",
            Some("u2"),
            "user",
            "2026-12-03T18:30:00.000Z",
            "laptop q",
        );
        let l4 = entry(
            "l4",
            Some("l3"),
            "assistant",
            "2026-12-03T18:30:09.000Z",
            "laptop a",
        );
        let d3 = entry(
            "d3",
            Some("u2"),
            "user",
            "2026-12-03T19:40:00.000Z",
            "desktop q",
        );
        let d4 = entry(
            "d4",
            Some("d3"),
            "assistant",
            "2026-12-03T19:40:12.000Z",
            "desktop a",
        );
        let laptop = file(&[summary, &u1, &u2, &l3, &l4]);
        let desktop = file(&[summary, &u1, &u2, &d3, &d4]);

        // The newer branch is chained after the older one: d3 follows l4.
        let d3_chained = d3.replace(r#""parentUuid":"u2""#, r#""parentUuid":"l4""#);
        let want = vec![summary, &u1, &u2, &l3, &l4, &d3_chained, &d4];
        // Whichever copy Syncthing kept in place, the result is the same.
        let m = merge_tree(&desktop, &laptop);
        assert_eq!(lines(&m.bytes), want);
        assert!(m.base_is_current);
        assert!(m.chained);
        assert_eq!((m.added, m.shadowed), (2, 0));
        let m2 = merge_tree(&laptop, &desktop);
        assert_eq!(lines(&m2.bytes), want);
        assert!(!m2.base_is_current);
        // Idempotent.
        assert_eq!(merge_tree(&m.bytes, &laptop).bytes, m.bytes);
        assert_eq!(merge_tree(&m.bytes, &desktop).bytes, m.bytes);
        assert_eq!(merge_tree(&m.bytes, &m.bytes).added, 0);
    }

    /// Found on real machines: the mini and the laptop each continued a
    /// session while apart; resumed, it only showed the laptop's turn.
    #[test]
    fn the_newer_branch_is_chained_after_the_older_one_only_when_safe() {
        let ts = |m: u32| format!("2026-12-08T12:{m:02}:00.000Z");
        let u1 = entry("u1", None, "user", &ts(0), "say ok");
        let u2 = entry("u2", Some("u1"), "assistant", &ts(0), "ok");
        let m1 = entry("m1", Some("u2"), "user", &ts(30), "mini q");
        let m2 = entry("m2", Some("m1"), "assistant", &ts(30), "mini a");
        let l1 = entry("l1", Some("u2"), "user", &ts(31), "laptop q");
        let l2 = entry("l2", Some("l1"), "assistant", &ts(31), "laptop a");
        let mini = file(&[&u1, &u2, &m1, &m2]);
        let laptop = file(&[&u1, &u2, &l1, &l2]);
        let m = merge_tree(&laptop, &mini);
        assert!(m.chained);
        assert_eq!(
            resumed_chain(&m.bytes),
            ["l2", "l1", "m2", "m1", "u2", "u1"]
        );

        let unchained = |mini: &[&str], laptop: &[&str]| {
            let m = merge_tree(&file(laptop), &file(mini));
            assert!(!m.chained);
            // Still the plain union, newest branch resumed.
            assert_eq!(resumed_chain(&m.bytes)[0], "l2");
        };
        // The older branch ends on a tool call still waiting for its result.
        let call = entry("m2", Some("m1"), "assistant", &ts(30), "x").replace(
            r#""content":"x""#,
            r#""content":[{"type":"tool_use","id":"t1","name":"Bash","input":{}}]"#,
        );
        unchained(&[&u1, &u2, &m1, &call], &[&u1, &u2, &l1, &l2]);
        // ... but a call with its result is a complete turn.
        let result = entry("m3", Some("m2"), "user", &ts(30), "x").replace(
            r#""content":"x""#,
            r#""content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]"#,
        );
        let m = merge_tree(&laptop, &file(&[&u1, &u2, &m1, &call, &result]));
        assert!(m.chained);
        // The older branch forks (a rewind on the mini).
        let m1b = entry("m1b", Some("u2"), "user", &ts(29), "mini rewound");
        unchained(&[&u1, &u2, &m1b, &m1, &m2], &[&u1, &u2, &l1, &l2]);
        // The newer side leaves the fork twice.
        let l1b = entry("l1b", Some("u2"), "user", &ts(31), "laptop rewound");
        unchained(&[&u1, &u2, &m1, &m2], &[&u1, &u2, &l1b, &l1, &l2]);
        // The older branch starts afresh (a compaction).
        let c1 = entry("c1", None, "system", &ts(30), "compacted");
        let c2 = entry("c2", Some("c1"), "user", &ts(30), "mini q");
        unchained(&[&u1, &u2, &c1, &c2], &[&u1, &u2, &l1, &l2]);
        // A subagent's sidechain.
        let side = m1.replace(r#""isSidechain":false"#, r#""isSidechain":true"#);
        unchained(&[&u1, &u2, &side, &m2], &[&u1, &u2, &l1, &l2]);
    }

    #[test]
    fn one_side_is_a_prefix_of_the_other() {
        let a = entry("a", None, "user", "2026-12-03T18:00:00Z", "q");
        let b = entry("b", Some("a"), "assistant", "2026-12-03T18:00:05Z", "a");
        let short = file(&[&a]);
        let long = file(&[&a, &b]);
        for (x, y) in [(&short, &long), (&long, &short)] {
            let m = merge_tree(x, y);
            assert_eq!(m.bytes, long);
            assert_eq!(m.shadowed, 0);
        }
        assert_eq!(merge_tree(b"", &long).bytes, long);
        assert_eq!(merge_tree(&long, b"").bytes, long);
        assert_eq!(merge_tree(b"", b"").bytes, b"");
    }

    #[test]
    fn truncated_last_line() {
        let a = entry("a", None, "user", "2026-12-03T18:00:00Z", "q");
        let b = entry("b", Some("a"), "assistant", "2026-12-03T18:00:05Z", "a");
        let c = entry("c", Some("b"), "user", "2026-12-03T18:10:00Z", "more");
        // One side caught the write of `b` halfway; the other has all of it.
        let mut cut = file(&[&a]);
        cut.extend_from_slice(&b.as_bytes()[..b.len() / 2]);
        let whole = file(&[&a, &b, &c]);
        for (x, y) in [(&cut, &whole), (&whole, &cut)] {
            let m = merge_tree(x, y);
            assert_eq!(m.bytes, whole);
            assert_eq!(m.shadowed, 0);
        }
        // Nobody has the complete line: the fragment is kept, on a line of
        // its own, and the next merge does not duplicate it.
        let other = file(&[&a, &c]);
        let m = merge_tree(&other, &cut);
        let fragment = &b[..b.len() / 2];
        assert_eq!(lines(&m.bytes), vec![a.as_str(), fragment, c.as_str()]);
        assert_eq!(merge_tree(&m.bytes, &cut).bytes, m.bytes);
        // A last line without a newline that does parse is a normal line.
        let mut no_newline = file(&[&a]);
        no_newline.extend_from_slice(b.as_bytes());
        assert_eq!(merge_tree(&no_newline, &file(&[&a])).bytes, file(&[&a, &b]));
    }

    #[test]
    fn keeps_lines_that_do_not_parse_or_have_no_id() {
        let a = entry("a", None, "user", "2026-12-03T18:00:00Z", "q");
        let b = entry("b", Some("a"), "assistant", "2026-12-03T19:00:00Z", "a");
        let snapshot = r#"{"type":"file-history-snapshot","messageId":"a","snapshot":{"trackedFileBackups":{}}}"#;
        let garbage = "{\"uuid\": \"zz\", broken";
        let x = file(&[&a, garbage, snapshot, "[1,2]", "   "]);
        let y = file(&[&a, snapshot, &b]);
        let m = merge_tree(&y, &x);
        assert_eq!(
            lines(&m.bytes),
            vec![a.as_str(), snapshot, garbage, "[1,2]", b.as_str()]
        );
        let set = line_set(&m.bytes);
        for l in line_set(&x).into_iter().chain(line_set(&y)) {
            assert!(l.trim_ascii().is_empty() || set.contains(l));
        }
    }

    #[test]
    fn same_id_different_content_is_reported() {
        let a1 = entry("a", None, "user", "2026-12-03T18:00:00Z", "one");
        let a2 = entry("a", None, "user", "2026-12-03T18:00:00Z", "two");
        let m = merge_tree(&file(&[&a1]), &file(&[&a2]));
        assert_eq!(m.bytes, file(&[&a1]));
        assert_eq!((m.added, m.shadowed), (0, 1));
    }

    #[test]
    fn timestamp_decides_the_base_not_argument_order() {
        // The copy Syncthing kept (by mtime) can hold the older branch.
        let a = entry("a", None, "user", "2026-12-03T18:00:00Z", "q");
        let old = entry("old", Some("a"), "user", "2026-12-03T18:30:00Z", "old");
        let new = entry("new", Some("a"), "user", "2026-12-03T19:40:00Z", "new");
        let m = merge_tree(&file(&[&a, &old]), &file(&[&a, &new]));
        assert_eq!(entry_ids(&m.bytes), ["a", "old", "new"]);
        assert!(!m.base_is_current);
    }

    // ---- property-style tests, with a small deterministic generator ----

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    struct Case {
        a: Vec<u8>,
        b: Vec<u8>,
        /// Every complete line of either side.
        all: Vec<String>,
        /// The id of the entry with the newest timestamp.
        newest: Option<String>,
    }

    /// Two copies of one session that share a prefix and then diverge,
    /// with id-less metadata lines, junk lines, blank lines and sometimes a
    /// truncated tail mixed in. Timestamps are unique across both sides.
    fn case(seed: u64) -> Case {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let mut clock = 0u64;
        let mut ids = 0u64;
        let mut all = Vec::new();
        let mut newest: Option<(u64, String)> = None;
        let mut make = |rng: &mut Rng, parent: &mut Option<String>, tag: &str| -> String {
            match rng.below(10) {
                0 => format!(
                    r#"{{"type":"summary","summary":"s{tag}{}","leafUuid":"x"}}"#,
                    rng.below(1000)
                ),
                1 => format!("junk {tag} {} {{not json", rng.below(1000)),
                _ => {
                    ids += 1;
                    clock += 1 + rng.below(50);
                    let id = format!("{tag}{ids:04}");
                    let ts = format!(
                        "2026-12-03T{:02}:{:02}:{:02}.{:03}Z",
                        clock / 3600 % 24,
                        clock / 60 % 60,
                        clock % 60,
                        rng.below(1000)
                    );
                    let kind = if ids.is_multiple_of(2) {
                        "assistant"
                    } else {
                        "user"
                    };
                    let line = entry(&id, parent.as_deref(), kind, &ts, "text");
                    if newest.as_ref().is_none_or(|(t, _)| clock >= *t) {
                        newest = Some((clock, id.clone()));
                    }
                    *parent = Some(id);
                    line
                }
            }
        };
        let mut shared = Vec::new();
        let mut parent = None;
        for _ in 0..rng.below(6) {
            shared.push(make(&mut rng, &mut parent, "s"));
        }
        let mut sides = Vec::new();
        for tag in ["a", "b"] {
            let mut lines = shared.clone();
            let mut parent = parent.clone();
            for _ in 0..rng.below(7) {
                lines.push(make(&mut rng, &mut parent, tag));
            }
            let mut bytes = Vec::new();
            for l in &lines {
                bytes.extend_from_slice(l.as_bytes());
                bytes.push(b'\n');
                if rng.below(8) == 0 {
                    bytes.push(b'\n');
                }
            }
            if rng.below(4) == 0 {
                bytes.extend_from_slice(format!("{{\"uuid\":\"cut-{tag}\",\"mess").as_bytes());
                all.push(format!("{{\"uuid\":\"cut-{tag}\",\"mess"));
            }
            all.extend(lines);
            sides.push(bytes);
        }
        let b = sides.pop().unwrap();
        let a = sides.pop().unwrap();
        Case {
            a,
            b,
            all,
            newest: newest.map(|(_, id)| id),
        }
    }

    /// A line without its parent link, the one thing a merge may change.
    fn unlinked(line: &[u8]) -> Vec<u8> {
        match serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(line) {
            Ok(mut m) => {
                m.remove("parentUuid");
                serde_json::to_vec(&m).unwrap()
            }
            Err(_) => line.to_vec(),
        }
    }

    fn sorted_unlinked(bytes: &[u8]) -> Vec<Vec<u8>> {
        let mut v: Vec<Vec<u8>> = bytes
            .split(|b| *b == b'\n')
            .filter(|l| !l.is_empty())
            .map(unlinked)
            .collect();
        v.sort();
        v
    }

    /// Ids on the chain of parents from the last entry with an id.
    fn resumed_chain(bytes: &[u8]) -> Vec<String> {
        let mut parent_of = HashMap::new();
        let mut last = None;
        for line in bytes.split(|b| *b == b'\n') {
            if let Ok(l) = serde_json::from_slice::<Link>(line) {
                parent_of.insert(l.uuid.clone(), l.parent);
                last = Some(l.uuid);
            }
        }
        let mut chain = Vec::new();
        while let Some(id) = last {
            last = parent_of.get(&id).cloned().flatten();
            chain.push(id);
            assert!(chain.len() <= parent_of.len(), "a cycle");
        }
        chain
    }

    fn is_subsequence(needle: &[&[u8]], hay: &[&[u8]]) -> bool {
        let mut it = hay.iter();
        needle.iter().all(|n| it.any(|h| h == n))
    }

    #[test]
    fn property_union() {
        for seed in 1..=2000u64 {
            let c = case(seed);
            let m = merge_tree(&c.a, &c.b);
            let out = sorted_unlinked(&m.bytes);

            // Nothing lost: every line of both sides is in the result, with
            // at most its parent link changed.
            let set: HashSet<&Vec<u8>> = out.iter().collect();
            for line in &c.all {
                let line_unlinked = unlinked(line.as_bytes());
                assert!(set.contains(&line_unlinked), "seed {seed}: lost {line}");
            }
            // Nothing invented and no duplicates: exactly the distinct lines.
            let mut want: Vec<Vec<u8>> = c.all.iter().map(|l| unlinked(l.as_bytes())).collect();
            want.sort();
            want.dedup();
            assert_eq!(out, want, "seed {seed}");
            // At most one line differs from the inputs, and only when chained.
            let inputs: HashSet<&[u8]> = c.all.iter().map(|l| l.as_bytes()).collect();
            let changed = m
                .bytes
                .split(|b| *b == b'\n')
                .filter(|l| !l.is_empty() && !inputs.contains(l))
                .count();
            assert_eq!(changed, usize::from(m.chained), "seed {seed}");
            // Two straight branches: the resumed chain holds every entry.
            if m.chained {
                let chain: HashSet<String> = resumed_chain(&m.bytes).into_iter().collect();
                let ids: HashSet<String> = entry_ids(&m.bytes).into_iter().collect();
                assert_eq!(chain, ids, "seed {seed}");
            }
            let ids = entry_ids(&m.bytes);
            assert_eq!(
                ids.len(),
                ids.iter().collect::<HashSet<_>>().len(),
                "seed {seed}"
            );
            assert_eq!(m.shadowed, 0, "seed {seed}");

            // Idempotent, byte for byte, against either input and itself.
            for other in [&c.a, &c.b, &m.bytes] {
                let again = merge_tree(&m.bytes, other);
                assert_eq!(again.bytes, m.bytes, "seed {seed}");
                assert_eq!(again.added, 0, "seed {seed}");
            }

            // Commutative up to order; exactly, unless the newest timestamps tie.
            let r = merge_tree(&c.b, &c.a);
            assert_eq!(sorted_unlinked(&r.bytes), out, "seed {seed}");
            if m.base_is_current != r.base_is_current {
                assert_eq!(r.bytes, m.bytes, "seed {seed}");
            }

            // Stable order: each side's lines keep their relative order.
            let flat: Vec<Vec<u8>> = m
                .bytes
                .split(|b| *b == b'\n')
                .filter(|l| !l.is_empty())
                .map(unlinked)
                .collect();
            let flat: Vec<&[u8]> = flat.iter().map(Vec::as_slice).collect();
            for side in [&c.a, &c.b] {
                let complete = &side[..side.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1)];
                let mut seen = HashSet::new();
                let own: Vec<Vec<u8>> = complete
                    .split(|b| *b == b'\n')
                    .filter(|l| !l.is_empty() && seen.insert(*l))
                    .map(unlinked)
                    .collect();
                let own: Vec<&[u8]> = own.iter().map(Vec::as_slice).collect();
                assert!(is_subsequence(&own, &flat), "seed {seed}");
            }

            // Resume shows the newest branch: its leaf is the last entry.
            if let Some(newest) = &c.newest {
                assert_eq!(ids.last(), Some(newest), "seed {seed}");
            }
            // Always newline-terminated, so appends start on a fresh line.
            assert!(m.bytes.is_empty() || m.bytes.ends_with(b"\n"));
        }
    }

    #[test]
    fn property_three_way_merges_converge() {
        // Three machines: merging in any order gives the same set of lines.
        for seed in 1..=300u64 {
            let (x, y) = (case(seed), case(seed + 10_000));
            // The third copy shares the common start and has its own ids.
            let mut third: Vec<u8> = Vec::new();
            for (la, lb) in
                x.a.split_inclusive(|b| *b == b'\n')
                    .zip(x.b.split_inclusive(|b| *b == b'\n'))
            {
                if la != lb || !la.ends_with(b"\n") {
                    break;
                }
                third.extend_from_slice(la);
            }
            let own = String::from_utf8(y.a.clone()).unwrap();
            third.extend_from_slice(
                own.replace("\"s0", "\"t0")
                    .replace("\"a0", "\"c0")
                    .as_bytes(),
            );
            let (a, b, c) = (&x.a, &x.b, &third);
            let ab_c = merge_tree(&merge_tree(a, b).bytes, c).bytes;
            let a_bc = merge_tree(a, &merge_tree(b, c).bytes).bytes;
            let cb_a = merge_tree(&merge_tree(c, b).bytes, a).bytes;
            assert_eq!(
                sorted_unlinked(&ab_c),
                sorted_unlinked(&a_bc),
                "seed {seed}"
            );
            assert_eq!(
                sorted_unlinked(&ab_c),
                sorted_unlinked(&cb_a),
                "seed {seed}"
            );
        }
    }
}
