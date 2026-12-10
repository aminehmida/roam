//! `roam statusline`: one short string for Claude Code's status line
//! (DESIGN.md §13): `⇅ ✓`, `⇣ 12`, `⇡ 14`, `⚠ desktop 3d`, `⚠ 2 conflicts`.
//!
//! Claude Code runs the status line command with session JSON on stdin and
//! shows what it prints. The directory is `workspace.current_dir`, with
//! the top-level `cwd` as the same value under its older name.

use crate::claude::hooks::plural;
use crate::link::{DaemonLink, Freshness};
use serde_json::Value;
use std::path::PathBuf;

/// Shown when the daemon cannot be asked: sync state is unknown, and that
/// must be visible.
pub const DAEMON_DOWN: &str = "⚠ roam off";

/// The directory Claude Code's status line JSON is about.
pub fn directory(stdin: &str) -> Option<PathBuf> {
    let input: Value = serde_json::from_str(stdin).ok()?;
    input
        .pointer("/workspace/current_dir")
        .or_else(|| input.get("cwd"))
        .and_then(Value::as_str)
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
}

/// The status line text for Claude Code's stdin JSON. Empty when there is
/// nothing to show: unreadable stdin, or a folder that is not synced.
/// `now` is seconds since the Unix epoch.
pub fn statusline(stdin: &str, link: &dyn DaemonLink, now: i64) -> String {
    let Some(dir) = directory(stdin) else {
        return String::new();
    };
    match link.freshness(&dir) {
        Ok(fresh) => render(&fresh, now),
        Err(_) => DAEMON_DOWN.to_string(),
    }
}

/// The most urgent thing about a folder, in a few characters: conflicts,
/// then a peer that may have newer work, then files arriving, then files
/// leaving, then in sync.
pub fn render(fresh: &Freshness, now: i64) -> String {
    if !fresh.synced {
        String::new()
    } else if fresh.conflicts > 0 {
        format!("⚠ {}", plural(fresh.conflicts, "conflict"))
    } else if let Some(stale) = &fresh.stale {
        format!("⚠ {} {}", stale.machine, age(now - stale.since))
    } else if fresh.receiving > 0 {
        format!("⇣ {}", fresh.receiving)
    } else if fresh.sending > 0 {
        format!("⇡ {}", fresh.sending)
    } else {
        "⇅ ✓".to_string()
    }
}

/// `5m`, `7h`, `3d`.
fn age(seconds: i64) -> String {
    let minutes = seconds.max(0) / 60;
    if minutes < 60 {
        format!("{minutes}m")
    } else if minutes < 48 * 60 {
        format!("{}h", minutes / 60)
    } else {
        format!("{}d", minutes / (24 * 60))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::StalePeer;

    #[test]
    fn the_design_strings() {
        let synced = Freshness {
            synced: true,
            ..Freshness::default()
        };
        let now = 1_000_000;
        assert_eq!(render(&Freshness::default(), now), "");
        assert_eq!(render(&synced, now), "⇅ ✓");
        assert_eq!(
            render(
                &Freshness {
                    receiving: 12,
                    sending: 3,
                    ..synced.clone()
                },
                now
            ),
            "⇣ 12"
        );
        assert_eq!(
            render(
                &Freshness {
                    sending: 14,
                    ..synced.clone()
                },
                now
            ),
            "⇡ 14"
        );
        let stale = Freshness {
            receiving: 4,
            stale: Some(StalePeer {
                machine: "desktop".into(),
                since: now - 3 * 86_400 - 60,
            }),
            ..synced.clone()
        };
        assert_eq!(render(&stale, now), "⚠ desktop 3d");
        assert_eq!(
            render(
                &Freshness {
                    conflicts: 2,
                    ..stale.clone()
                },
                now
            ),
            "⚠ 2 conflicts"
        );
        assert_eq!(
            render(
                &Freshness {
                    conflicts: 1,
                    ..synced
                },
                now
            ),
            "⚠ 1 conflict"
        );
        assert_eq!(age(59), "0m");
        assert_eq!(age(47 * 3600), "47h");
        assert_eq!(age(-5), "0m");
    }
}
