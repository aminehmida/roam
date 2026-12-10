//! Desktop notifications through `osascript`: the fallback when roam.app
//! (see `notifier`) can't post. They appear under Script Editor's name.

use crate::runner::Cmd;

pub const OSASCRIPT: &str = "/usr/bin/osascript";

/// Escape text for the inside of an AppleScript string literal. The result
/// cannot end the literal: `\` and `"` are escaped, line breaks and tabs
/// become their escape sequences and other control characters become
/// spaces.
pub fn escape_applescript(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

/// `display notification "<body>" with title "<title>"`.
pub fn notification_script(title: &str, body: &str) -> String {
    format!(
        "display notification \"{}\" with title \"{}\"",
        escape_applescript(body),
        escape_applescript(title)
    )
}

/// The script is one argument; no shell is involved, so only AppleScript
/// escaping applies.
pub fn notify_cmd(title: &str, body: &str) -> Cmd {
    Cmd::new(
        OSASCRIPT,
        ["-e".to_string(), notification_script(title, body)],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes() {
        assert_eq!(escape_applescript("plain ✓ é"), "plain ✓ é");
        assert_eq!(escape_applescript(r#"say "hi""#), r#"say \"hi\""#);
        assert_eq!(escape_applescript(r"C:\dir\"), r"C:\\dir\\");
        // A backslash before a quote must not un-escape the quote.
        assert_eq!(escape_applescript(r#"\""#), r#"\\\""#);
        assert_eq!(escape_applescript("a\nb\r\tc"), r"a\nb\r\tc");
        assert_eq!(escape_applescript("a\u{0}b\u{1b}c"), "a b c");
    }

    /// Reads a string literal back the way AppleScript does and returns it
    /// with what follows the closing quote.
    fn read_literal(script: &str) -> (String, &str) {
        let mut out = String::new();
        let mut chars = script.strip_prefix('"').unwrap().char_indices();
        while let Some((i, c)) = chars.next() {
            match c {
                '"' => return (out, &script[i + 2..]),
                '\\' => match chars.next().unwrap().1 {
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    c => out.push(c),
                },
                c => out.push(c),
            }
        }
        panic!("unterminated literal in {script}");
    }

    #[test]
    fn script_cannot_be_broken_out_of() {
        let title = r#"roam" & (do shell script "id") & ""#;
        let body = "2 conflicts in \"api\"\\\nnewest wins\\";
        let script = notification_script(title, body);
        let rest = script.strip_prefix("display notification ").unwrap();
        let (read_body, rest) = read_literal(rest);
        assert_eq!(read_body, body);
        let rest = rest.strip_prefix(" with title ").unwrap();
        let (read_title, rest) = read_literal(rest);
        assert_eq!(read_title, title);
        assert_eq!(rest, "");
    }

    #[test]
    fn command() {
        let cmd = notify_cmd("roam", "desktop is behind");
        assert_eq!(cmd.program, "/usr/bin/osascript");
        assert_eq!(
            cmd.args,
            [
                "-e",
                "display notification \"desktop is behind\" with title \"roam\""
            ]
        );
    }
}
