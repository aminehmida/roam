//! Colour, the same way in every command: only when stdout is a terminal,
//! never with `NO_COLOR` set or `TERM=dumb`, never in tests. Piped output
//! stays plain data.

use std::io::IsTerminal;
use std::sync::OnceLock;

/// Whether to colour stdout.
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !cfg!(test)
            && std::io::stdout().is_terminal()
            && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty())
            && std::env::var("TERM").map_or(true, |t| t != "dumb")
    })
}

fn paint(code: &str, text: &str) -> String {
    if enabled() {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text.to_string()
    }
}

/// Hints, footers, things that are not the point.
pub fn dim(text: &str) -> String {
    paint("2", text)
}

/// Headings and what the command is about.
pub fn bold(text: &str) -> String {
    paint("1", text)
}
