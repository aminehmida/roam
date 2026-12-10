//! Just enough of the XML property-list format: escaping for the plist
//! roam writes, and a small reader for launchd agent files written by
//! others (Homebrew, the user). Binary plists are not read.

/// A property-list value. Numbers, dates and data are not needed and are
/// all [`Value::Other`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Dict(Vec<(String, Value)>),
    Array(Vec<Value>),
    String(String),
    Bool(bool),
    Other,
}

impl Value {
    /// The value under `key`, when this is a dict that has it.
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Dict(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Value]> {
        match self {
            Value::Array(items) => Some(items),
            _ => None,
        }
    }
}

/// Escape text for an XML element body.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        let known = rest.find(';').and_then(|end| {
            let c = match &rest[1..end] {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                entity => {
                    let code = match entity.strip_prefix("#x") {
                        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                        None => entity.strip_prefix('#')?.parse().ok()?,
                    };
                    char::from_u32(code)?
                }
            };
            Some((c, end))
        });
        match known {
            Some((c, end)) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Parse an XML property list. `None` for anything else, including binary
/// plists and malformed XML.
pub fn parse(text: &str) -> Option<Value> {
    let mut reader = Reader { rest: text };
    loop {
        let tag = reader.next_tag()?;
        if tag.name == "plist" {
            continue;
        }
        return reader.value(&tag, 0);
    }
}

const MAX_DEPTH: usize = 64;

#[derive(Debug, PartialEq)]
enum Kind {
    Open,
    Close,
    Empty,
}

struct Tag<'a> {
    name: &'a str,
    kind: Kind,
}

struct Reader<'a> {
    rest: &'a str,
}

impl<'a> Reader<'a> {
    /// The next element tag, skipping text, comments, the XML declaration
    /// and the doctype.
    fn next_tag(&mut self) -> Option<Tag<'a>> {
        loop {
            let start = self.rest.find('<')?;
            self.rest = &self.rest[start..];
            if let Some(after) = self.rest.strip_prefix("<!--") {
                self.rest = &after[after.find("-->")? + 3..];
                continue;
            }
            let end = self.rest.find('>')?;
            let inner = &self.rest[1..end];
            self.rest = &self.rest[end + 1..];
            if inner.starts_with('?') || inner.starts_with('!') {
                continue;
            }
            let (inner, kind) = if let Some(name) = inner.strip_prefix('/') {
                (name, Kind::Close)
            } else if let Some(name) = inner.strip_suffix('/') {
                (name, Kind::Empty)
            } else {
                (inner, Kind::Open)
            };
            // Drop attributes such as `<plist version="1.0">`.
            let name = inner.split_whitespace().next()?;
            return Some(Tag { name, kind });
        }
    }

    /// The text up to `</name>`, for an element without child elements.
    fn text(&mut self, name: &str) -> Option<String> {
        let end = self.rest.find('<')?;
        let text = &self.rest[..end];
        self.rest = &self.rest[end..];
        let close = self.next_tag()?;
        (close.kind == Kind::Close && close.name == name).then(|| unescape(text))
    }

    fn value(&mut self, tag: &Tag<'a>, depth: usize) -> Option<Value> {
        if depth > MAX_DEPTH || tag.kind == Kind::Close {
            return None;
        }
        let empty = tag.kind == Kind::Empty;
        Some(match tag.name {
            "true" => Value::Bool(true),
            "false" => Value::Bool(false),
            "dict" if empty => Value::Dict(Vec::new()),
            "array" if empty => Value::Array(Vec::new()),
            "string" if empty => Value::String(String::new()),
            "dict" => {
                let mut entries = Vec::new();
                loop {
                    let key = self.next_tag()?;
                    match (key.name, &key.kind) {
                        ("dict", Kind::Close) => break,
                        ("key", Kind::Open) => {}
                        _ => return None,
                    }
                    let key = self.text("key")?;
                    let tag = self.next_tag()?;
                    entries.push((key, self.value(&tag, depth + 1)?));
                }
                Value::Dict(entries)
            }
            "array" => {
                let mut items = Vec::new();
                loop {
                    let tag = self.next_tag()?;
                    if tag.kind == Kind::Close {
                        if tag.name != "array" {
                            return None;
                        }
                        break;
                    }
                    items.push(self.value(&tag, depth + 1)?);
                }
                Value::Array(items)
            }
            "string" => Value::String(self.text("string")?),
            _ if empty => Value::Other,
            name => {
                self.text(name)?;
                Value::Other
            }
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// What `brew services start syncthing` installs.
    pub(crate) const HOMEBREW_SYNCTHING: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>KeepAlive</key>
	<dict>
		<key>Crashed</key>
		<true/>
		<key>SuccessfulExit</key>
		<false/>
	</dict>
	<key>Label</key>
	<string>homebrew.mxcl.syncthing</string>
	<key>LimitLoadToSessionType</key>
	<array>
		<string>Aqua</string>
		<string>Background</string>
	</array>
	<key>ProcessType</key>
	<string>Background</string>
	<key>ProgramArguments</key>
	<array>
		<string>/opt/homebrew/opt/syncthing/bin/syncthing</string>
		<string>--no-browser</string>
		<string>--no-restart</string>
	</array>
	<key>RunAtLoad</key>
	<true/>
	<key>ThrottleInterval</key>
	<integer>60</integer>
	<key>StandardErrorPath</key>
	<string>/opt/homebrew/var/log/syncthing.log</string>
</dict>
</plist>
"#;

    #[test]
    fn reads_a_homebrew_plist() {
        let v = parse(HOMEBREW_SYNCTHING).unwrap();
        assert_eq!(
            v.get("Label").and_then(Value::as_str),
            Some("homebrew.mxcl.syncthing")
        );
        assert_eq!(v.get("RunAtLoad").and_then(Value::as_bool), Some(true));
        let args = v.get("ProgramArguments").and_then(Value::as_array).unwrap();
        assert_eq!(args.len(), 3);
        assert_eq!(args[1].as_str(), Some("--no-browser"));
        assert_eq!(v.get("ThrottleInterval"), Some(&Value::Other));
        assert_eq!(
            v.get("KeepAlive").and_then(|k| k.get("SuccessfulExit")),
            Some(&Value::Bool(false))
        );
        assert_eq!(v.get("Missing"), None);
    }

    #[test]
    fn escape_round_trips() {
        let raw = r#"/a b/<x>&"it's" é"#;
        let escaped = escape(raw);
        assert_eq!(escaped, "/a b/&lt;x&gt;&amp;&quot;it&apos;s&quot; é");
        let doc = format!("<plist><array><string>{escaped}</string><string/></array></plist>");
        assert_eq!(
            parse(&doc),
            Some(Value::Array(vec![
                Value::String(raw.to_string()),
                Value::String(String::new())
            ]))
        );
        assert_eq!(unescape("&#65;&#x42; &unknown; & x"), "AB &unknown; & x");
    }

    #[test]
    fn rejects_what_it_cannot_read() {
        assert_eq!(parse("bplist00\u{1}\u{2}"), None);
        assert_eq!(parse(""), None);
        assert_eq!(parse("<plist><dict><key>A</key></dict></plist>"), None);
        assert_eq!(
            parse("<plist><dict><string>A</string></dict></plist>"),
            None
        );
        assert_eq!(parse("<plist><array><string>A</array></plist>"), None);
        assert_eq!(parse("<plist><dict><key>A</key><true/>"), None);
        // Comments and empty containers are fine.
        assert_eq!(
            parse("<!-- c --><plist><dict><!-- <key> --><key>A</key><dict/></dict></plist>"),
            Some(Value::Dict(vec![("A".into(), Value::Dict(vec![]))]))
        );
        let deep = "<array>".repeat(200);
        assert_eq!(parse(&deep), None);
    }
}
