//! `roam log`'s layout: entries under day headings, routine noise folded,
//! internal names replaced. The log file keeps every event as it was
//! written; only the display folds.
//!
//! Found on a real machine: daemon restarts and peer flaps were most of
//! the lines, every line had only `HH:MM` though the log spans weeks, and
//! some lines named Syncthing folder IDs or listed hundreds of git refs.

use roam_daemon::eventlog::LogEntry;
use roam_daemon::{Local, day_heading};
use std::collections::BTreeMap;

/// A restart is a `stopped` then a `started` this close together.
const RESTART_SECS: i64 = 120;
/// A peer back this soon after it disconnected is one line.
const FLAP_SECS: i64 = 300;
/// Lists longer than this are cut: `a, b, c, d, e and 40 more`.
const LIST_MAX: usize = 5;

/// What to show in place of internal names.
#[derive(Debug, Default)]
pub struct Names {
    /// Syncthing folder ID → folder name.
    pub folders: BTreeMap<String, String>,
    /// The home directory, written `~`.
    pub home: String,
}

/// One line before layout.
struct Row {
    at: i64,
    kind: String,
    text: String,
}

/// The lines of `roam log` for `entries`, newest first. `local` gives an
/// entry's local date and time; `now` is today.
pub fn log_lines(
    entries: &[LogEntry],
    now: Local,
    local: &dyn Fn(i64) -> Local,
    names: &Names,
) -> Vec<String> {
    let rows = fold(entries, local);
    let width = rows
        .iter()
        .map(|r| r.kind.chars().count())
        .max()
        .unwrap_or(0);
    let mut out = Vec::new();
    let mut day = String::new();
    for row in rows {
        let at = local(row.at);
        let heading = day_heading(now, at);
        if heading != day {
            if !out.is_empty() {
                out.push(String::new());
            }
            out.push(capitalised(&heading));
            day = heading;
        }
        out.push(format!(
            "  {:02}:{:02}  {:<width$}  {}",
            at.hour,
            at.minute,
            row.kind,
            clean(&row.text, names)
        ));
    }
    out
}

fn capitalised(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// Restart pairs, consecutive restarts, peer flaps and a repository's git
/// housekeeping conflicts, each folded into one row.
fn fold(entries: &[LogEntry], local: &dyn Fn(i64) -> Local) -> Vec<Row> {
    let same_day = |a: i64, b: i64| {
        let (a, b) = (local(a), local(b));
        (a.year, a.month, a.day) == (b.year, b.month, b.day)
    };
    let mut rows: Vec<Row> = Vec::new();
    let mut i = 0;
    while i < entries.len() {
        let entry = &entries[i];
        let next = entries.get(i + 1);
        // Newest first: a restart is `started`, then the `stopped` before it.
        if entry.kind == "daemon"
            && entry.text == "started"
            && next.is_some_and(|n| {
                n.kind == "daemon" && n.text == "stopped" && entry.at - n.at <= RESTART_SECS
            })
        {
            let time = hhmm(local(entry.at));
            match rows.last_mut() {
                Some(last)
                    if last.kind == "roam"
                        && last.text.starts_with("restarted")
                        && same_day(last.at, entry.at) =>
                {
                    if last.text == "restarted" {
                        last.text = format!("restarted (also {time})");
                    } else {
                        last.text
                            .insert_str(last.text.len() - 1, &format!(", {time}"));
                    }
                }
                _ => rows.push(Row {
                    at: entry.at,
                    kind: "roam".into(),
                    text: "restarted".into(),
                }),
            }
            i += 2;
            continue;
        }
        if entry.kind == "peer"
            && let Some(machine) = entry.text.strip_suffix(" connected")
            && let Some(n) = next
            && n.kind == "peer"
            && n.text == format!("{machine} disconnected")
            && entry.at - n.at <= FLAP_SECS
        {
            rows.push(Row {
                at: n.at,
                kind: machine.to_string(),
                text: format!("disconnected, back at {}", hhmm(local(entry.at))),
            });
            i += 2;
            continue;
        }
        if entry.kind == "peer"
            && let Some((machine, what)) = entry.text.split_once(' ')
        {
            rows.push(Row {
                at: entry.at,
                kind: machine.to_string(),
                text: what.to_string(),
            });
            i += 1;
            continue;
        }
        if entry.kind == "conflict"
            && let Some(repo) = housekeeping(&entry.text)
        {
            let mut count = 1;
            while entries.get(i + count).is_some_and(|n| {
                n.kind == "conflict"
                    && housekeeping(&n.text) == Some(repo)
                    && (entry.at - n.at).abs() <= 60
            }) {
                count += 1;
            }
            let text = if count == 1 {
                entry.text.clone()
            } else {
                format!("{repo}/.git: {count} git housekeeping files, older copies dropped")
            };
            rows.push(Row {
                at: entry.at,
                kind: entry.kind.clone(),
                text,
            });
            i += count;
            continue;
        }
        rows.push(Row {
            at: entry.at,
            kind: if entry.kind == "daemon" {
                "roam".into()
            } else {
                entry.kind.clone()
            },
            text: entry.text.clone(),
        });
        i += 1;
    }
    rows
}

/// The repository of a conflict on a file git rewrites by itself
/// (`FETCH_HEAD`, reflogs), where the older copy was dropped.
fn housekeeping(text: &str) -> Option<&str> {
    let (repo, _) = text.split_once("/.git/")?;
    text.ends_with("(older copy dropped)").then_some(repo)
}

fn hhmm(at: Local) -> String {
    format!("{:02}:{:02}", at.hour, at.minute)
}

/// Folder names for folder IDs, `~` for home, "roam settings" for roam's
/// own folder, long lists cut.
fn clean(text: &str, names: &Names) -> String {
    let mut text = text.to_string();
    for (id, name) in &names.folders {
        text = text.replace(id.as_str(), name);
    }
    if !names.home.is_empty() {
        text = text
            .replace(&format!("{}/.roam", names.home), "roam settings")
            .replace(&names.home, "~");
    }
    // "transport: unreachable: transport: …"
    text = text.replace("transport: ", "");
    cut_lists(&without_device_ids(&text))
}

/// ` (XXXXXXX-…-XXXXXXX)`, a Syncthing device ID beside a machine's name,
/// left out.
fn without_device_ids(text: &str) -> String {
    let is_id = |s: &str| {
        let groups: Vec<&str> = s.split('-').collect();
        groups.len() == 8
            && groups.iter().all(|g| {
                g.len() == 7
                    && g.bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            })
    };
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find(" (") {
        let after = &rest[start + 2..];
        match after.find(')') {
            Some(end) if is_id(&after[..end]) => {
                out.push_str(&rest[..start]);
                rest = &after[end + 1..];
            }
            _ => {
                out.push_str(&rest[..start + 2]);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// `a, b, c, d, e, f, g` → `a, b, c, d, e and 2 more`.
fn cut_lists(text: &str) -> String {
    let parts: Vec<&str> = text.split(", ").collect();
    if parts.len() <= LIST_MAX + 1 {
        return text.to_string();
    }
    let last = parts[parts.len() - 1];
    // "…, and 2 more" already counted some.
    let (parts, already) = match last
        .strip_prefix("and ")
        .and_then(|r| r.strip_suffix(" more"))
    {
        Some(n) => (&parts[..parts.len() - 1], n.parse::<usize>().unwrap_or(0)),
        None => (&parts[..], 0),
    };
    let more = parts.len() - LIST_MAX + already;
    // What follows the last item: `x (1a2b3c4) still missing objects`.
    let tail = parts[parts.len() - 1]
        .split_once(") ")
        .map(|(_, rest)| format!(" {rest}"))
        .unwrap_or_default();
    format!("{} and {more} more{tail}", parts[..LIST_MAX].join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    // 2026-12-09 16:53:30 UTC, a Wednesday.
    const NOW: i64 = 1_796_835_210;
    const DAY: i64 = 86_400;

    fn entry(ago: i64, kind: &str, text: &str) -> LogEntry {
        LogEntry {
            at: NOW - ago,
            kind: kind.into(),
            text: text.into(),
        }
    }

    fn lines(entries: &[LogEntry], names: &Names) -> Vec<String> {
        log_lines(entries, Local::utc(NOW), &Local::utc, names)
    }

    #[test]
    fn days_restarts_and_flaps_fold() {
        let entries = [
            entry(0, "handoff", "no peer connected"),
            entry(600, "daemon", "started"),
            entry(610, "daemon", "stopped"),
            entry(3600, "daemon", "started"),
            entry(3630, "daemon", "stopped"),
            entry(7200, "peer", "mini connected"),
            entry(7260, "peer", "mini disconnected"),
            entry(DAY + 60, "peer", "mini disconnected"),
            entry(
                2 * DAY,
                "conflict",
                "acme/api/.git/FETCH_HEAD (older copy dropped)",
            ),
            entry(
                2 * DAY + 1,
                "conflict",
                "acme/api/.git/logs/HEAD (older copy dropped)",
            ),
            entry(
                2 * DAY + 2,
                "conflict",
                "acme/NOTES.md (mini's newer kept, yours saved)",
            ),
        ];
        assert_eq!(
            lines(&entries, &Names::default()),
            [
                "Today",
                "  16:53  handoff   no peer connected",
                "  16:43  roam      restarted (also 15:53)",
                "  14:52  mini      disconnected, back at 14:53",
                "",
                "Yesterday",
                "  16:52  mini      disconnected",
                "",
                "Monday 7 Dec",
                "  16:53  conflict  acme/api/.git: 2 git housekeeping files, older copies dropped",
                "  16:53  conflict  acme/NOTES.md (mini's newer kept, yours saved)",
            ]
        );
    }

    #[test]
    fn internal_names_and_long_lists() {
        let names = Names {
            folders: [("roam-ade789f257b1cd81".to_string(), "acme".to_string())].into(),
            home: "/Users/a".into(),
        };
        let entries = [
            entry(
                0,
                "reconcile",
                "share /Users/a/.roam, write ignores for roam-ade789f257b1cd81",
            ),
            entry(
                1,
                "git",
                "acme/api: a (1), b (2), c (3), d (4), e (5), f (6), g (7) still missing",
            ),
            entry(2, "reconcile", "a, b, c, d, e, f, and 2 more"),
            entry(
                3,
                "transport",
                "unreachable: transport: Syncthing is not running",
            ),
        ];
        let out = lines(&entries, &names);
        assert_eq!(
            out[1],
            "  16:53  reconcile  share roam settings, write ignores for acme"
        );
        assert_eq!(
            out[2],
            "  16:53  git        acme/api: a (1), b (2), c (3), d (4), e (5) and 2 more still missing"
        );
        assert_eq!(out[3], "  16:53  reconcile  a, b, c, d, e and 3 more");
        assert_eq!(
            out[4],
            "  16:53  transport  unreachable: Syncthing is not running"
        );
    }

    #[test]
    fn device_ids_are_left_out() {
        let id = "BBBBBBB-BBBBBBB-BBBBBBB-BBBBBBB-BBBBBBB-BBBBBBB-BBBBBBB-BBBBBBB";
        assert_eq!(
            without_device_ids(&format!("add device desktop ({id}), share x (y)")),
            "add device desktop, share x (y)"
        );
    }
}
