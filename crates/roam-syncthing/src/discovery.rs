//! Finding the local Syncthing: its `config.xml`, GUI address and API key.
//!
//! Every function that depends on the environment takes it as a lookup
//! closure, so tests never read or set the real one.

use crate::error::{Error, Result};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Path to `config.xml`, or to the folder that holds it. Skips the search.
pub const ENV_CONFIG: &str = "ROAM_SYNCTHING_CONFIG";
/// REST base URL, for example `http://127.0.0.1:8384`. Skips the GUI
/// address from `config.xml`.
pub const ENV_URL: &str = "ROAM_SYNCTHING_URL";
/// API key. Skips the key from `config.xml`.
pub const ENV_API_KEY: &str = "ROAM_SYNCTHING_API_KEY";

pub const CONFIG_FILE: &str = "config.xml";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    MacOs,
    /// Linux and the other Unixes, which follow the XDG layout.
    Linux,
}

impl Os {
    pub fn current() -> Os {
        if cfg!(target_os = "macos") {
            Os::MacOs
        } else {
            Os::Linux
        }
    }
}

/// The `<gui>` element of `config.xml`.
#[derive(Clone, PartialEq, Eq)]
pub struct GuiConfig {
    /// As written: `127.0.0.1:8384`, `0.0.0.0:8384`, `[::1]:8384`, a Unix
    /// socket path, …
    pub address: String,
    pub api_key: String,
    pub tls: bool,
    pub enabled: bool,
}

impl std::fmt::Debug for GuiConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GuiConfig")
            .field("address", &self.address)
            .field("api_key", &"<redacted>")
            .field("tls", &self.tls)
            .field("enabled", &self.enabled)
            .finish()
    }
}

/// Where to reach the REST API.
#[derive(Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub url: String,
    pub api_key: String,
}

impl std::fmt::Debug for Endpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Endpoint")
            .field("url", &self.url)
            .field("api_key", &"<redacted>")
            .finish()
    }
}

fn var(env: &dyn Fn(&str) -> Option<OsString>, name: &str) -> Option<OsString> {
    env(name).filter(|v| !v.is_empty())
}

/// The places `config.xml` may be, most likely first.
///
/// `ROAM_SYNCTHING_CONFIG` replaces the whole list. Otherwise:
/// - macOS: `~/Library/Application Support/Syncthing`, then the XDG places
///   (some installs use them);
/// - Linux: `$XDG_CONFIG_HOME/syncthing` or `~/.config/syncthing` (the
///   legacy place, which Syncthing itself keeps using when it exists),
///   then `$XDG_STATE_HOME/syncthing` or `~/.local/state/syncthing`.
pub fn config_candidates(os: Os, env: &dyn Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    if let Some(explicit) = var(env, ENV_CONFIG) {
        let path = PathBuf::from(explicit);
        let is_file = path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("xml"))
            && !path.is_dir();
        return vec![if is_file {
            path
        } else {
            path.join(CONFIG_FILE)
        }];
    }
    let home = var(env, "HOME").map(PathBuf::from);
    let mut dirs: Vec<PathBuf> = Vec::new();
    if os == Os::MacOs
        && let Some(home) = &home
    {
        dirs.push(home.join("Library/Application Support/Syncthing"));
    }
    for (xdg, fallback) in [
        ("XDG_CONFIG_HOME", ".config"),
        ("XDG_STATE_HOME", ".local/state"),
    ] {
        if let Some(dir) = var(env, xdg) {
            dirs.push(PathBuf::from(dir).join("syncthing"));
        }
        if let Some(home) = &home {
            let dir = home.join(fallback).join("syncthing");
            if !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
    }
    dirs.into_iter().map(|d| d.join(CONFIG_FILE)).collect()
}

/// The first candidate that exists.
pub fn find_config(os: Os, env: &dyn Fn(&str) -> Option<OsString>) -> Result<PathBuf> {
    let candidates = config_candidates(os, env);
    match candidates.iter().find(|p| p.is_file()) {
        Some(found) => Ok(found.clone()),
        None => Err(Error::ConfigNotFound {
            tried: candidates
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", "),
        }),
    }
}

/// Read the `<gui>` element of a `config.xml`.
pub fn read_config(path: &Path) -> Result<GuiConfig> {
    let config_err = |message: String| Error::Config {
        path: path.to_path_buf(),
        message,
    };
    let xml = std::fs::read_to_string(path).map_err(|e| config_err(e.to_string()))?;
    parse_config_xml(&xml).map_err(config_err)
}

/// The REST endpoint, from the environment and `config.xml`.
pub fn discover_with(os: Os, env: &dyn Fn(&str) -> Option<OsString>) -> Result<Endpoint> {
    let text = |name: &str| -> Result<Option<String>> {
        match var(env, name) {
            None => Ok(None),
            Some(v) => v
                .into_string()
                .map(Some)
                .map_err(|_| Error::Invalid(format!("{name} is not valid UTF-8"))),
        }
    };
    let url = text(ENV_URL)?;
    let key = text(ENV_API_KEY)?;
    if let (Some(url), Some(api_key)) = (&url, &key) {
        return Ok(Endpoint {
            url: url.clone(),
            api_key: api_key.clone(),
        });
    }
    let path = find_config(os, env)?;
    let gui = read_config(&path)?;
    let in_file = |message: String| Error::Config {
        path: path.clone(),
        message,
    };
    let url = match url {
        Some(url) => url,
        None => {
            if !gui.enabled {
                return Err(in_file(
                    "the Syncthing GUI and REST API are disabled (<gui enabled=\"false\">)".into(),
                ));
            }
            base_url(&gui)?
        }
    };
    let api_key = match key {
        Some(key) => key,
        None if gui.api_key.is_empty() => {
            return Err(in_file("no <apikey> in the <gui> element".into()));
        }
        None => gui.api_key,
    };
    Ok(Endpoint { url, api_key })
}

/// Turn the GUI listen address into a URL this machine can call.
pub fn base_url(gui: &GuiConfig) -> Result<String> {
    let address = gui.address.trim();
    if address.starts_with('/') || address.starts_with("unix://") || address.starts_with("unixs://")
    {
        return Err(Error::Unsupported(format!(
            "the Syncthing GUI listens on a Unix socket ({address}), which roam does not support \
             yet; set a TCP GUI address such as 127.0.0.1:8384"
        )));
    }
    let (mut tls, mut rest) = (gui.tls, address);
    for (prefix, prefix_tls) in [
        ("https://", Some(true)),
        ("http://", Some(false)),
        ("tcp://", None),
    ] {
        if let Some(stripped) = address.strip_prefix(prefix) {
            rest = stripped;
            tls = prefix_tls.unwrap_or(tls);
        }
    }
    let rest = rest.trim_end_matches('/');
    let invalid = || {
        Error::Invalid(format!(
            "can't understand the Syncthing GUI address {address:?}"
        ))
    };
    let (host, port) = rest.rsplit_once(':').ok_or_else(invalid)?;
    if port.parse::<u16>().is_err() {
        return Err(invalid());
    }
    // A wildcard listen address is reached through loopback.
    let host = match host {
        "" | "0.0.0.0" => "127.0.0.1",
        "[::]" => "[::1]",
        other => other,
    };
    if tls {
        return Err(https_unsupported());
    }
    Ok(format!("http://{host}:{port}"))
}

pub(crate) fn https_unsupported() -> Error {
    Error::Unsupported(
        "the Syncthing GUI uses HTTPS, which roam does not support yet; \
         turn off \"Use HTTPS for GUI\" in Syncthing's GUI settings"
            .into(),
    )
}

/// Extract `<configuration><gui>` from a Syncthing `config.xml`.
///
/// A small scanner instead of an XML crate: the file is machine-written,
/// and only one element with two text children is needed. It handles
/// comments, processing instructions, CDATA, self-closing tags and the
/// standard entities.
pub fn parse_config_xml(xml: &str) -> std::result::Result<GuiConfig, String> {
    let mut stack: Vec<&str> = Vec::new();
    let mut found = false;
    let (mut enabled, mut tls) = (true, false);
    let (mut address, mut api_key) = (String::new(), String::new());
    let mut pos = 0;

    // Which text field, if any, the scanner is inside.
    fn target<'a>(
        stack: &[&str],
        address: &'a mut String,
        api_key: &'a mut String,
    ) -> Option<&'a mut String> {
        match stack {
            ["configuration", "gui", "address"] => Some(address),
            ["configuration", "gui", "apikey"] => Some(api_key),
            _ => None,
        }
    }

    while let Some(offset) = xml[pos..].find('<') {
        let start = pos + offset;
        if let Some(field) = target(&stack, &mut address, &mut api_key) {
            field.push_str(&unescape(&xml[pos..start]));
        }
        let rest = &xml[start..];
        let skip_past = |end: &str| -> std::result::Result<usize, String> {
            rest.find(end)
                .map(|i| start + i + end.len())
                .ok_or_else(|| format!("invalid XML: missing {end:?}"))
        };
        if rest.starts_with("<!--") {
            pos = skip_past("-->")?;
        } else if rest.starts_with("<?") {
            pos = skip_past("?>")?;
        } else if let Some(cdata) = rest.strip_prefix("<![CDATA[") {
            let end = cdata.find("]]>").ok_or("invalid XML: unterminated CDATA")?;
            if let Some(field) = target(&stack, &mut address, &mut api_key) {
                field.push_str(&cdata[..end]);
            }
            pos = start + "<![CDATA[".len() + end + "]]>".len();
        } else if rest.starts_with("<!") {
            pos = skip_past(">")?;
        } else {
            let len = tag_len(rest).ok_or("invalid XML: unterminated tag")?;
            let inner = &rest[1..len - 1];
            pos = start + len;
            if let Some(name) = inner.strip_prefix('/') {
                if stack.pop() != Some(name.trim()) {
                    return Err(format!("invalid XML: unexpected </{}>", name.trim()));
                }
                continue;
            }
            let (inner, self_closing) = match inner.strip_suffix('/') {
                Some(inner) => (inner, true),
                None => (inner, false),
            };
            let name_end = inner.find(char::is_whitespace).unwrap_or(inner.len());
            let name = &inner[..name_end];
            if stack == ["configuration"] && name == "gui" {
                found = true;
                for (key, value) in attributes(&inner[name_end..]) {
                    match key {
                        "enabled" => enabled = value != "false",
                        "tls" => tls = value == "true",
                        _ => {}
                    }
                }
            }
            if !self_closing {
                stack.push(name);
            }
        }
    }
    if !found {
        return Err("no <gui> element: is this a Syncthing config.xml?".into());
    }
    Ok(GuiConfig {
        address: address.trim().to_string(),
        api_key: api_key.trim().to_string(),
        tls,
        enabled,
    })
}

/// Length of the tag at the start of `s`, up to and including its `>`.
/// A `>` inside a quoted attribute value does not end it.
fn tag_len(s: &str) -> Option<usize> {
    let mut quote: Option<u8> = None;
    for (i, byte) in s.bytes().enumerate() {
        match (quote, byte) {
            (Some(q), b) if b == q => quote = None,
            (Some(_), _) => {}
            (None, b'"' | b'\'') => quote = Some(byte),
            (None, b'>') => return Some(i + 1),
            _ => {}
        }
    }
    None
}

fn attributes(mut s: &str) -> Vec<(&str, String)> {
    let mut out = Vec::new();
    loop {
        s = s.trim_start();
        let Some((key, rest)) = s.split_once('=') else {
            return out;
        };
        let rest = rest.trim_start();
        let Some(quote) = rest.chars().next().filter(|c| *c == '"' || *c == '\'') else {
            return out;
        };
        let Some(end) = rest[1..].find(quote) else {
            return out;
        };
        out.push((key.trim(), unescape(&rest[1..1 + end])));
        s = &rest[end + 2..];
    }
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        let decoded = rest.find(';').and_then(|semi| {
            let entity = &rest[1..semi];
            let ch = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ => {
                    let code = entity.strip_prefix('#')?;
                    let number = match code.strip_prefix(['x', 'X']) {
                        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                        None => code.parse().ok()?,
                    };
                    char::from_u32(number)
                }
            };
            ch.map(|ch| (ch, semi + 1))
        });
        match decoded {
            Some((ch, len)) => {
                out.push(ch);
                rest = &rest[len..];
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
