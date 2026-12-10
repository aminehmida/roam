//! launchd user agents: the plist, the `launchctl` commands and parsers for
//! what `launchctl` prints. Nothing here runs a program; [`crate::MacOs`]
//! does, through its command runner.

use crate::plist;
use crate::runner::Cmd;
use roam_core::Result;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const LAUNCHCTL: &str = "/bin/launchctl";

/// What goes into the agent's plist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceSpec {
    pub label: String,
    /// The program and its arguments: `[exe, "daemon"]`.
    pub program_arguments: Vec<String>,
    /// Receives the service's stdout and stderr.
    pub log: String,
    /// Extra environment. launchd gives agents a minimal `PATH`.
    pub env: BTreeMap<String, String>,
}

impl ServiceSpec {
    /// The service that runs `<exe> daemon`.
    pub fn daemon(label: &str, exe: &Path, log: &Path) -> Result<ServiceSpec> {
        validate_label(label)?;
        if !exe.is_absolute() {
            return Err(crate::other(format!(
                "the service program must be an absolute path, got {}",
                exe.display()
            )));
        }
        if !log.is_absolute() {
            return Err(crate::other(format!(
                "the service log must be an absolute path, got {}",
                log.display()
            )));
        }
        Ok(ServiceSpec {
            label: label.to_string(),
            program_arguments: vec![utf8(exe)?.to_string(), "daemon".to_string()],
            log: utf8(log)?.to_string(),
            env: BTreeMap::new(),
        })
    }
}

/// A label is also a file name and part of a launchctl service target.
pub fn validate_label(label: &str) -> Result<()> {
    let ok = !label.is_empty()
        && !label.starts_with('.')
        && label
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if ok {
        Ok(())
    } else {
        Err(crate::other(format!(
            "invalid service label {label:?}: use letters, digits, `-`, `_` and `.`"
        )))
    }
}

pub(crate) fn utf8(path: &Path) -> Result<&str> {
    path.to_str()
        .ok_or_else(|| crate::other(format!("{}: the path is not valid UTF-8", path.display())))
}

/// The agent's property list: started at login and at install
/// (`RunAtLoad`), restarted when it exits (`KeepAlive`), treated as
/// background work by the scheduler.
pub fn plist_xml(spec: &ServiceSpec) -> String {
    let mut x = String::new();
    x.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    x.push_str(
        "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
         \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n",
    );
    x.push_str("<plist version=\"1.0\">\n<dict>\n");
    let string = |x: &mut String, indent: &str, tag: &str, text: &str| {
        x.push_str(&format!("{indent}<{tag}>{}</{tag}>\n", plist::escape(text)));
    };
    string(&mut x, "\t", "key", "Label");
    string(&mut x, "\t", "string", &spec.label);
    string(&mut x, "\t", "key", "ProgramArguments");
    x.push_str("\t<array>\n");
    for arg in &spec.program_arguments {
        string(&mut x, "\t\t", "string", arg);
    }
    x.push_str("\t</array>\n");
    if !spec.env.is_empty() {
        string(&mut x, "\t", "key", "EnvironmentVariables");
        x.push_str("\t<dict>\n");
        for (key, value) in &spec.env {
            string(&mut x, "\t\t", "key", key);
            string(&mut x, "\t\t", "string", value);
        }
        x.push_str("\t</dict>\n");
    }
    x.push_str("\t<key>RunAtLoad</key>\n\t<true/>\n");
    x.push_str("\t<key>KeepAlive</key>\n\t<true/>\n");
    string(&mut x, "\t", "key", "ProcessType");
    string(&mut x, "\t", "string", "Background");
    string(&mut x, "\t", "key", "StandardOutPath");
    string(&mut x, "\t", "string", &spec.log);
    string(&mut x, "\t", "key", "StandardErrorPath");
    string(&mut x, "\t", "string", &spec.log);
    x.push_str("</dict>\n</plist>\n");
    x
}

/// `<agents_dir>/<label>.plist`.
pub fn plist_path(agents_dir: &Path, label: &str) -> PathBuf {
    agents_dir.join(format!("{label}.plist"))
}

/// The per-user GUI domain: `gui/<uid>`.
pub fn domain(uid: u32) -> String {
    format!("gui/{uid}")
}

/// `gui/<uid>/<label>`.
pub fn service_target(uid: u32, label: &str) -> String {
    format!("gui/{uid}/{label}")
}

/// Load the agent and, with `RunAtLoad`, start it.
pub fn bootstrap_cmd(uid: u32, plist: &Path) -> Result<Cmd> {
    Ok(Cmd::new(
        LAUNCHCTL,
        [
            "bootstrap".to_string(),
            domain(uid),
            utf8(plist)?.to_string(),
        ],
    ))
}

/// Stop the agent and unload it.
pub fn bootout_cmd(uid: u32, label: &str) -> Cmd {
    Cmd::new(
        LAUNCHCTL,
        ["bootout".to_string(), service_target(uid, label)],
    )
}

/// Undo an earlier `launchctl disable`, which would make bootstrap fail.
pub fn enable_cmd(uid: u32, label: &str) -> Cmd {
    Cmd::new(
        LAUNCHCTL,
        ["enable".to_string(), service_target(uid, label)],
    )
}

/// Exits with 0 only when the agent is loaded; see [`parse_print`].
pub fn print_cmd(uid: u32, label: &str) -> Cmd {
    Cmd::new(LAUNCHCTL, ["print".to_string(), service_target(uid, label)])
}

/// Lists the labels disabled in the user's domain; see [`parse_disabled`].
pub fn print_disabled_cmd(uid: u32) -> Cmd {
    Cmd::new(LAUNCHCTL, ["print-disabled".to_string(), domain(uid)])
}

/// What `launchctl print gui/<uid>/<label>` says about a loaded agent.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PrintInfo {
    /// The `state` field: `running`, `not running`, `spawn scheduled`, …
    pub state: Option<String>,
    pub pid: Option<u32>,
}

impl PrintInfo {
    pub fn running(&self) -> bool {
        match &self.state {
            Some(state) => state == "running",
            None => self.pid.is_some(),
        }
    }
}

/// Parse the stdout of a successful `launchctl print <service-target>`.
/// Only fields of the service itself count, not those of nested blocks
/// (which are indented further).
pub fn parse_print(stdout: &str) -> PrintInfo {
    let mut info = PrintInfo::default();
    for line in stdout.lines() {
        let Some(field) = line.strip_prefix('\t') else {
            continue;
        };
        if field.starts_with(char::is_whitespace) {
            continue;
        }
        let Some((key, value)) = field.split_once(" = ") else {
            continue;
        };
        match key {
            "state" if info.state.is_none() => info.state = Some(value.trim().to_string()),
            "pid" if info.pid.is_none() => info.pid = value.trim().parse().ok(),
            _ => {}
        }
    }
    info
}

/// Whether `label` is disabled according to `launchctl print-disabled`.
/// `None` when the label is not listed. Handles both spellings macOS has
/// used: `=> disabled` / `=> enabled` and `=> true` / `=> false`.
pub fn parse_disabled(stdout: &str, label: &str) -> Option<bool> {
    let quoted = format!("\"{label}\"");
    stdout.lines().find_map(|line| {
        let (name, value) = line.split_once("=>")?;
        if name.trim() != quoted {
            return None;
        }
        match value.trim() {
            "disabled" | "true" => Some(true),
            "enabled" | "false" => Some(false),
            _ => None,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plist::Value;

    #[test]
    fn plist_has_what_launchd_needs() {
        let mut spec = ServiceSpec::daemon(
            "dev.roam.daemon",
            Path::new("/opt/homebrew/bin/roam"),
            Path::new("/Users/me/.roam/local/daemon.log"),
        )
        .unwrap();
        let xml = plist_xml(&spec);
        assert_eq!(
            xml,
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>dev.roam.daemon</string>
	<key>ProgramArguments</key>
	<array>
		<string>/opt/homebrew/bin/roam</string>
		<string>daemon</string>
	</array>
	<key>RunAtLoad</key>
	<true/>
	<key>KeepAlive</key>
	<true/>
	<key>ProcessType</key>
	<string>Background</string>
	<key>StandardOutPath</key>
	<string>/Users/me/.roam/local/daemon.log</string>
	<key>StandardErrorPath</key>
	<string>/Users/me/.roam/local/daemon.log</string>
</dict>
</plist>
"#
        );

        spec.env
            .insert("ROAM_HOME".into(), "/Volumes/a&b/<roam>".into());
        spec.program_arguments[0] = "/Users/me/my \"apps\"/roam".into();
        let v = plist::parse(&plist_xml(&spec)).unwrap();
        let args = v.get("ProgramArguments").and_then(Value::as_array).unwrap();
        assert_eq!(args[0].as_str(), Some("/Users/me/my \"apps\"/roam"));
        assert_eq!(
            v.get("EnvironmentVariables")
                .and_then(|e| e.get("ROAM_HOME"))
                .and_then(Value::as_str),
            Some("/Volumes/a&b/<roam>")
        );
        assert_eq!(v.get("KeepAlive"), Some(&Value::Bool(true)));
    }

    #[test]
    fn spec_rejects_bad_input() {
        let exe = Path::new("/bin/roam");
        let log = Path::new("/tmp/log");
        for label in ["", ".hidden", "a/b", "../x", "a b"] {
            assert!(ServiceSpec::daemon(label, exe, log).is_err(), "{label:?}");
        }
        assert!(ServiceSpec::daemon("dev.roam.daemon", Path::new("roam"), log).is_err());
        assert!(ServiceSpec::daemon("dev.roam.daemon", exe, Path::new("log")).is_err());
    }

    #[test]
    fn commands() {
        let plist = plist_path(
            Path::new("/Users/me/Library/LaunchAgents"),
            "dev.roam.daemon",
        );
        assert_eq!(
            bootstrap_cmd(501, &plist).unwrap().display(),
            "/bin/launchctl bootstrap gui/501 /Users/me/Library/LaunchAgents/dev.roam.daemon.plist"
        );
        assert_eq!(
            bootout_cmd(501, "dev.roam.daemon").display(),
            "/bin/launchctl bootout gui/501/dev.roam.daemon"
        );
        assert_eq!(
            enable_cmd(501, "dev.roam.daemon").display(),
            "/bin/launchctl enable gui/501/dev.roam.daemon"
        );
        assert_eq!(
            print_cmd(501, "dev.roam.daemon").display(),
            "/bin/launchctl print gui/501/dev.roam.daemon"
        );
        assert_eq!(
            print_disabled_cmd(501).display(),
            "/bin/launchctl print-disabled gui/501"
        );
    }

    /// Captured from `launchctl print gui/501/com.apple.Finder` (macOS 26).
    const PRINT_RUNNING: &str = "gui/501/com.apple.Finder = {\n\tactive count = 7\n\tpath = /System/Library/LaunchAgents/com.apple.Finder.plist\n\ttype = LaunchAgent\n\tstate = running\n\tbundle id = com.apple.finder\n\n\tprogram = /System/Library/CoreServices/Finder.app/Contents/MacOS/Finder\n\tinherited environment = {\n\t}\n\n\tdefault environment = {\n\t\tPATH => /usr/bin:/bin:/usr/sbin:/sbin\n\t}\n\n\tenvironment = {\n\t\tOSLogRateLimit => 64\n\t\tXPC_SERVICE_NAME => com.apple.Finder\n\t}\n\n\tdomain = gui/501 [100015]\n\tasid = 100015\n\tminimum runtime = 1\n\texit timeout = 5\n\truns = 1\n\tpid = 1435\n\timmediate reason = non-ipc demand\n\tforks = 0\n\texecs = 1\n}\n";

    #[test]
    fn parses_print() {
        let info = parse_print(PRINT_RUNNING);
        assert_eq!(info.state.as_deref(), Some("running"));
        assert_eq!(info.pid, Some(1435));
        assert!(info.running());

        let stopped = "gui/501/x = {\n\tstate = not running\n\truns = 3\n\tlast exit code = 1\n\tsub = {\n\t\tstate = running\n\t\tpid = 9\n\t}\n}\n";
        let info = parse_print(stopped);
        assert_eq!(info.state.as_deref(), Some("not running"));
        assert_eq!(info.pid, None);
        assert!(!info.running());

        assert!(!parse_print("").running());
        assert!(parse_print("x = {\n\tpid = 12\n}\n").running());
    }

    #[test]
    fn parses_disabled() {
        // Captured from `launchctl print-disabled gui/501` (macOS 26).
        let new = "\tdisabled services = {\n\t\t\"com.docker.helper\" => enabled\n\t\t\"com.apple.Siri.agent\" => disabled\n\t}\n";
        assert_eq!(parse_disabled(new, "com.apple.Siri.agent"), Some(true));
        assert_eq!(parse_disabled(new, "com.docker.helper"), Some(false));
        assert_eq!(parse_disabled(new, "com.docker"), None);
        assert_eq!(parse_disabled(new, "dev.roam.daemon"), None);
        let old = "\tdisabled services = {\n\t\t\"a.b\" => true\n\t\t\"c.d\" => false\n\t}\n";
        assert_eq!(parse_disabled(old, "a.b"), Some(true));
        assert_eq!(parse_disabled(old, "c.d"), Some(false));
    }
}
