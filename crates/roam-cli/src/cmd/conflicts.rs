//! `roam conflicts [diff | take | done]`. Reads the conflict store
//! directly: no daemon needed.

use crate::args::Args;
use crate::util::{self, Result, tilde, usage};
use roam_conflicts::{DiffOutput, Record, Store, Take};
use std::io::IsTerminal;

fn number(args: &mut Args) -> Result<u64> {
    let n = args.need("conflict number")?;
    n.parse().map_err(|_| {
        usage(format!(
            "{n:?}: a conflict number from roam conflicts expected"
        ))
    })
}

/// `26 Oct 13:32` from Syncthing's stamp (`20261026-133202`, the local time
/// of the machine that found the conflict), with the year when it is not
/// `this_year`. Found on a real machine: without a date, two conflicts
/// from October read as if they had just happened.
fn stamp_text(stamp: &str, this_year: &str) -> Option<String> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let (date, time) = stamp.split_once('-')?;
    if date.len() != 8 || time.len() < 4 || !stamp.bytes().all(|b| b.is_ascii_digit() || b == b'-')
    {
        return None;
    }
    let month: usize = date[4..6].parse().ok()?;
    let name = MONTHS.get(month.checked_sub(1)?)?;
    let day: u32 = date[6..8].parse().ok()?;
    let year = &date[..4];
    let year = if year == this_year {
        String::new()
    } else {
        format!(" {year}")
    };
    Some(format!("{day} {name}{year} {}:{}", &time[..2], &time[2..4]))
}

/// The current year, as Syncthing's stamps write it.
fn this_year() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    // Days since 1970 to a civil year (Howard Hinnant's algorithm).
    let z = now.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    year.to_string()
}

/// Whose copy it is: `mini's`, `yours`, or nothing when unknown.
fn owner(origin: &roam_conflicts::Origin) -> Option<String> {
    match (origin.side, &origin.machine) {
        (roam_conflicts::Side::Mine, _) => Some("yours".to_string()),
        (_, Some(machine)) => Some(format!("{machine}'s")),
        _ => None,
    }
}

const RED: &str = "\x1b[31m";
const GREEN: &str = "\x1b[32m";
const CYAN: &str = "\x1b[36m";
const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const RESET: &str = "\x1b[0m";

/// `roam conflicts diff`: a header that says which copy is which, the
/// changes coloured (red: only in the saved copy, green: only in the kept
/// one), each hunk under the line it starts at in the kept copy, and
/// what to do next. `text` is the store's unified diff (`---` saved,
/// `+++` kept).
///
/// The body is the user's file: it is printed as it is, never through
/// [`crate::glyphs::pretty`].
fn render_diff(
    record: &Record,
    text: &str,
    color: bool,
    emoji: bool,
    this_year: &str,
) -> Vec<String> {
    let paint = |code: &str, s: &str| {
        if color {
            format!("{code}{s}{RESET}")
        } else {
            s.to_string()
        }
    };
    let body: Vec<&str> = text
        .lines()
        .filter(|l| !l.starts_with("--- ") && !l.starts_with("+++ "))
        .collect();
    let removed = body.iter().filter(|l| l.starts_with('-')).count();
    let added = body.iter().filter(|l| l.starts_with('+')).count();
    let when = stamp_text(&record.conflict_stamp, this_year)
        .map(|w| format!(" from {w}"))
        .unwrap_or_default();
    let whose =
        |o: &roam_conflicts::Origin| owner(o).map(|w| format!(" ({w})")).unwrap_or_default();
    let mut out = vec![
        paint(
            BOLD,
            &format!("{}{}", if emoji { "📄 " } else { "" }, record.display),
        ) + &paint(DIM, &format!("  conflict {}{when}", record.id)),
        format!(
            "   {} kept, in place{}",
            paint(GREEN, "+"),
            whose(&record.current_from)
        ),
        format!("   {} saved{}", paint(RED, "-"), whose(&record.saved_from)),
        format!(
            "   {} {}",
            paint(GREEN, &format!("+{added}")),
            paint(RED, &format!("-{removed}"))
        ),
    ];
    for line in body {
        if let Some(rest) = line.strip_prefix("@@") {
            // `@@ -1,737 +1,7 @@ …`: the kept copy's start line.
            let start = rest
                .split_whitespace()
                .find_map(|part| part.strip_prefix('+'))
                .and_then(|range| range.split(',').next())
                .unwrap_or("1");
            out.push(String::new());
            out.push(paint(CYAN, &format!("── line {start} ──")));
        } else if line.starts_with('-') {
            out.push(paint(RED, line));
        } else if line.starts_with('+') {
            out.push(paint(GREEN, line));
        } else if line.starts_with('\\') {
            out.push(paint(DIM, line));
        } else {
            out.push(line.to_string());
        }
    }
    let n = record.id;
    out.extend([
        String::new(),
        paint(DIM, &format!("roam conflicts done {n}: keep it as it is · roam conflicts take {n} --saved: bring the saved copy back")),
    ]);
    out
}

/// Print `lines`, through a pager when they don't fit the terminal (as
/// git does: `$PAGER`, else `less`, with `LESS=FRX` unless set, so a short
/// diff prints and returns).
fn page(lines: &[String], terminal: bool) {
    use std::io::Write;
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    if terminal {
        let pager = std::env::var("PAGER")
            .ok()
            .filter(|p| !p.trim().is_empty())
            .unwrap_or_else(|| "less".to_string());
        let mut command = std::process::Command::new("sh");
        command
            .arg("-c")
            .arg(&pager)
            .stdin(std::process::Stdio::piped());
        if std::env::var_os("LESS").is_none() {
            command.env("LESS", "FRX");
        }
        if let Ok(mut child) = command.spawn() {
            if let Some(mut stdin) = child.stdin.take() {
                // The reader may quit early (q): a broken pipe is fine.
                let _ = stdin.write_all(text.as_bytes());
            }
            let _ = child.wait();
            return;
        }
    }
    print!("{text}");
}

/// The list, then what to do about it while one is open.
fn rows(records: &[Record], this_year: &str) -> Vec<String> {
    let column = |cells: Vec<String>| {
        let width = cells.iter().map(|c| c.chars().count()).max().unwrap_or(0);
        cells
            .into_iter()
            .map(|c| format!("{c:<width$}"))
            .collect::<Vec<_>>()
    };
    let ids = column(records.iter().map(|r| r.id.to_string()).collect());
    let names = column(records.iter().map(|r| r.display.clone()).collect());
    let dates = column(
        records
            .iter()
            .map(|r| stamp_text(&r.conflict_stamp, this_year).unwrap_or_default())
            .collect(),
    );
    let mut out: Vec<String> = records
        .iter()
        .enumerate()
        .map(|(i, record)| {
            let closed = if record.is_open() { "" } else { "  (done)" };
            format!(
                "{}  {}  {}  {}{closed}",
                ids[i],
                names[i],
                dates[i],
                record.summary()
            )
        })
        .collect();
    if let Some(open) = records.iter().find(|r| r.is_open()) {
        let n = open.id;
        out.extend([
            String::new(),
            "Each changed on two machines before they synced: roam kept the newer version in place and saved the other.".to_string(),
            format!("  roam conflicts diff {n}            what differs"),
            format!("  roam conflicts done {n}            the kept copy is right: close it"),
            format!("  roam conflicts take {n} --saved    bring the saved copy back instead"),
        ]);
    }
    out
}

pub fn conflicts(mut args: Args) -> Result {
    let all = args.flag(&["--all", "-a"]);
    let layout = util::layout()?;
    let store = Store::at(layout.conflicts_dir());
    match args.next().as_deref() {
        None | Some("list") | Some("ls") => {
            args.finish()?;
            let records = if all { store.list()? } else { store.pending()? };
            if records.is_empty() {
                say!("✓ no conflicts to review");
            } else {
                for line in rows(&records, &this_year()) {
                    say!("{line}");
                }
            }
            Ok(())
        }
        Some("diff") => {
            let id = number(&mut args)?;
            args.finish()?;
            match store.diff(id)? {
                DiffOutput::Identical => say!("the two copies are identical"),
                DiffOutput::Text(text) => {
                    let record = store.get(id)?;
                    let color = std::io::stdout().is_terminal();
                    let year = this_year();
                    let emoji = crate::glyphs::enabled();
                    let lines = render_diff(&record, &text, color, emoji, &year);
                    page(&lines, color);
                }
                DiffOutput::Binary {
                    saved_size,
                    current_size,
                } => {
                    let size =
                        |s: Option<u64>| s.map_or("missing".to_string(), |b| format!("{b} bytes"));
                    say!(
                        "binary files differ: saved copy {}, copy in place {}",
                        size(saved_size),
                        size(current_size)
                    );
                }
            }
            Ok(())
        }
        Some("take") => {
            let mine = args.flag(&["--mine"]);
            let theirs = args.flag(&["--theirs"]);
            let saved = args.flag(&["--saved"]);
            let current = args.flag(&["--current"]);
            let id = number(&mut args)?;
            args.finish()?;
            let which = match (mine, theirs, saved, current) {
                (true, false, false, false) => Take::Mine,
                (false, true, false, false) => Take::Theirs,
                (false, false, true, false) => Take::Saved,
                (false, false, false, true) => Take::Current,
                _ => {
                    return Err(usage(
                        "say which copy: roam conflicts take <n> --mine (or --theirs, --saved, --current)",
                    ));
                }
            };
            let record = store.take(id, which)?;
            say!(
                "✓ {} {}: {} in place",
                record.id,
                record.display,
                match which {
                    Take::Mine => "your version",
                    Take::Theirs => "their version",
                    Take::Saved => "the saved copy",
                    Take::Current => "the current copy",
                }
            );
            if let Some(saved) = &record.saved {
                say!("  the other copy stays at {}", tilde(saved, &layout.home));
            }
            Ok(())
        }
        Some("done") => {
            let id = number(&mut args)?;
            args.finish()?;
            let record = store.done(id)?;
            say!("✓ {} {}: done", record.id, record.display);
            Ok(())
        }
        Some(other) => Err(usage(format!(
            "unknown conflicts command {other:?}: list, diff, take or done"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> Record {
        serde_json::from_value(serde_json::json!({
            "id": 3, "kind": "other", "sync_root": "/h/src/acme", "path": "NOTES.md",
            "display": "acme/NOTES.md", "current": "/h/src/acme/NOTES.md",
            "conflict_file": "/h/src/acme/NOTES.sync-conflict-20261026-133202-ABCDEF7.md",
            "saved": "/h/.roam/conflicts/2026-10-26/acme/NOTES.md",
            "resolution": "newest_kept",
            "current_from": { "side": "theirs", "machine": "mini" },
            "saved_from": { "side": "mine" },
            "conflict_stamp": "20261026-133202", "detected_at": 0, "state": "open"
        }))
        .unwrap()
    }

    const DIFF: &str = "--- acme/NOTES.md (saved, yours)\n+++ acme/NOTES.md (current, mini's)\n\
@@ -1,3 +1,3 @@\n same\n-old ✓ line\n+new line\n same too\n";

    #[test]
    fn a_diff_says_which_copy_is_which() {
        let out = render_diff(&record(), DIFF, false, true, "2026");
        assert_eq!(
            out,
            [
                "📄 acme/NOTES.md  conflict 3 from 26 Oct 13:32",
                "   + kept, in place (mini's)",
                "   - saved (yours)",
                "   +1 -1",
                "",
                "── line 1 ──",
                " same",
                // The file's own text: never turned into emoji.
                "-old ✓ line",
                "+new line",
                " same too",
                "",
                "roam conflicts done 3: keep it as it is · roam conflicts take 3 --saved: bring the saved copy back",
            ]
        );
        // Plain symbols elsewhere: no emoji in the title.
        let plain = render_diff(&record(), DIFF, false, false, "2026");
        assert_eq!(plain[0], "acme/NOTES.md  conflict 3 from 26 Oct 13:32");
        // Colour: removed lines red, added green, hunks cyan.
        let colored = render_diff(&record(), DIFF, true, true, "2026");
        assert!(colored.contains(&format!("{RED}-old ✓ line{RESET}")));
        assert!(colored.contains(&format!("{GREEN}+new line{RESET}")));
        assert!(colored.contains(&format!("{CYAN}── line 1 ──{RESET}")));
    }

    #[test]
    fn a_conflict_shows_when_it_happened() {
        assert_eq!(
            stamp_text("20261026-133202", "2026").as_deref(),
            Some("26 Oct 13:32")
        );
        assert_eq!(
            stamp_text("20250103-090000", "2026").as_deref(),
            Some("3 Jan 2025 09:00")
        );
        assert_eq!(stamp_text("", "2026"), None);
        assert_eq!(stamp_text("2026-10-26", "2026"), None);
        assert_eq!(stamp_text("20261326-133202", "2026"), None);
        assert_eq!(this_year().len(), 4);
    }
}
