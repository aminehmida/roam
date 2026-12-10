//! Emoji where the terminal shows them, the plain symbols elsewhere.
//!
//! The daemon and the rest of roam speak in one-column symbols (`✓`, `⇣`,
//! `⚠`, …): they survive any terminal, a log file and a test. Just before
//! printing, [`pretty`] swaps them for emoji (`✅`, `📥`, `⚠️`, …) when
//! [`enabled`] says the output can show them:
//!
//! - `ROAM_EMOJI=1` or `ROAM_EMOJI=0` decides, whatever else is set;
//! - otherwise a terminal that can't (`TERM=dumb`, the Linux console) or a
//!   locale that isn't UTF-8 gets the plain symbols;
//! - everything else gets emoji.
//!
//! Emoji take two columns: tables measure with [`width`].

use std::sync::OnceLock;
use unicode_width::UnicodeWidthStr;

/// Whether to print emoji, decided once per process from the environment.
pub fn enabled() -> bool {
    // Unit tests compare the plain symbols, whatever the developer's
    // terminal; the mapping itself is tested through `emojify`.
    if cfg!(test) {
        return false;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| decide(&|name| std::env::var(name).ok()))
}

/// The rule of [`enabled`], over any environment.
pub fn decide(env: &dyn Fn(&str) -> Option<String>) -> bool {
    match env("ROAM_EMOJI").as_deref().map(str::trim) {
        Some("0" | "no" | "never" | "false" | "off") => return false,
        Some("1" | "yes" | "always" | "true" | "on") => return true,
        _ => {}
    }
    let term = env("TERM").unwrap_or_default();
    if term == "dumb" || term == "linux" || term.starts_with("vt") {
        return false;
    }
    // The first locale variable that is set wins, as in setlocale(3).
    let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
        .iter()
        .find_map(|name| env(name).filter(|v| !v.is_empty()))
        .unwrap_or_default()
        .to_ascii_lowercase();
    locale.contains("utf-8") || locale.contains("utf8")
}

/// `text` with emoji, when [`enabled`].
pub fn pretty(text: &str) -> String {
    if enabled() {
        emojify(text)
    } else {
        text.to_string()
    }
}

/// Columns `text` takes in a terminal.
pub fn width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

/// Pad `text` to `columns` terminal columns.
pub fn pad(text: &str, columns: usize) -> String {
    format!("{text}{}", " ".repeat(columns.saturating_sub(width(text))))
}

/// The status line's pairs read as one sign.
const PAIRS: [(&str, &str); 4] = [("⇅ ✓", "✅"), ("⇅ ?", "❓"), ("⇅ ⟳", "🔄"), ("⇅ …", "⏳")];

/// Emoji in place of roam's symbols. Running it twice changes nothing.
pub fn emojify(text: &str) -> String {
    let mut text = text.to_string();
    for (from, to) in PAIRS {
        text = text.replace(from, to);
    }
    let mut out = String::with_capacity(text.len() + 8);
    let mut chars = text.chars().peekable();
    let mut line_start = true;
    while let Some(c) = chars.next() {
        let next = chars.peek().copied();
        // `?` and `…` are ordinary text, except as the sign of a line.
        let sign = line_start && next == Some(' ');
        let swapped = match c {
            '✓' => Some("✅"),
            '✗' => Some("❌"),
            '⚠' if next != Some('\u{fe0f}') => Some("⚠️"),
            '⇣' => Some("📥"),
            '⇡' => Some("📤"),
            '⟳' => Some("🔄"),
            // `⇅` alone marks a line as roam's and stays: as 🔁 it doubled
            // the line's own sign (`🔁 acme: ✅ in sync`).
            '?' if sign => Some("❓"),
            '…' if sign => Some("⏳"),
            _ => None,
        };
        match swapped {
            Some(emoji) => out.push_str(emoji),
            None => out.push(c),
        }
        line_start = c == '\n';
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |name| {
            pairs
                .iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| v.to_string())
        }
    }

    #[test]
    fn emoji_where_the_terminal_can_show_them() {
        assert!(decide(&env(&[
            ("LANG", "en_GB.UTF-8"),
            ("TERM", "xterm-256color")
        ])));
        assert!(decide(&env(&[("LC_ALL", "C.utf8")])));
        // The first locale variable set wins.
        assert!(!decide(&env(&[("LC_ALL", "C"), ("LANG", "en_GB.UTF-8")])));
        assert!(!decide(&env(&[])));
        assert!(!decide(&env(&[("LANG", "en_GB.UTF-8"), ("TERM", "dumb")])));
        assert!(!decide(&env(&[("LANG", "C.UTF-8"), ("TERM", "linux")])));
        // The override beats everything.
        assert!(!decide(&env(&[
            ("LANG", "en_GB.UTF-8"),
            ("ROAM_EMOJI", "0")
        ])));
        assert!(decide(&env(&[("TERM", "dumb"), ("ROAM_EMOJI", "1")])));
    }

    #[test]
    fn symbols_become_emoji_and_text_stays() {
        assert_eq!(
            emojify("✓ in sync with mini (it handed off cleanly at 13:41)"),
            "✅ in sync with mini (it handed off cleanly at 13:41)"
        );
        assert_eq!(emojify("⇣ 1 file from mini"), "📥 1 file from mini");
        assert_eq!(emojify("⇡ 3 files to mini"), "📤 3 files to mini");
        assert_eq!(
            emojify("⟳ checking for changes with mini\n⚠ 2 conflicts: roam conflicts"),
            "🔄 checking for changes with mini\n⚠️ 2 conflicts: roam conflicts"
        );
        assert_eq!(
            emojify("✗ acme: Syncthing stopped syncing it"),
            "❌ acme: Syncthing stopped syncing it"
        );
        assert_eq!(
            emojify("14 files → desktop ✓ 3s"),
            "14 files → desktop ✅ 3s"
        );
        // `?` and `…` lead a line as signs; in a sentence they are text.
        assert_eq!(
            emojify("? acme: sync state unknown yet\n… acme: waiting for the first sync"),
            "❓ acme: sync state unknown yet\n⏳ acme: waiting for the first sync"
        );
        assert_eq!(emojify("why? then… go"), "why? then… go");
        // The status line.
        assert_eq!(emojify("⇅ ✓"), "✅");
        assert_eq!(emojify("⇅ ?"), "❓");
        assert_eq!(emojify("⇅ ⟳"), "🔄");
        assert_eq!(emojify("⇅ acme: ✓ in sync"), "⇅ acme: ✅ in sync");
        assert_eq!(emojify("⇣ 12"), "📥 12");
        assert_eq!(emojify("⚠ desktop 3d"), "⚠️ desktop 3d");
        // Twice is once.
        let once = emojify("⚠ ✓ ⇣ ? x");
        assert_eq!(emojify(&once), once);
    }

    #[test]
    fn padding_counts_columns() {
        assert_eq!(width("✅ in sync"), 10);
        assert_eq!(width("⚠️ x"), 4);
        assert_eq!(pad("✅", 4), "✅  ");
        assert_eq!(pad("✓", 4), "✓   ");
    }
}
