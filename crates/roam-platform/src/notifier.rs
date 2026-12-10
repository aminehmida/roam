//! roam.app: a small app bundle, written to `~/Applications/roam.app`, that
//! posts roam's notifications under roam's own name and icon. `osascript`
//! notifications are filed under Script Editor, whose settings decide
//! whether they show.
//!
//! The roam binary carries the app's executable (built from
//! `notifier/main.swift` by build.rs) and icon. The bundle is written and
//! signed (ad hoc) when it is missing or from another build, so an upgraded
//! roam updates it the next time it notifies. macOS keeps the user's
//! notification choice by bundle identifier.

use crate::runner::Cmd;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

pub const BUNDLE_ID: &str = "dev.roam.app";
pub const EXECUTABLE: &str = "roam-notify";
/// Exit code of the executable when notifications are off for roam.
pub const EXIT_NOT_ALLOWED: i32 = 3;
pub const CODESIGN: &str = "/usr/bin/codesign";
pub const OPEN: &str = "/usr/bin/open";
pub const LSREGISTER: &str = "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister";

/// The executable, when this build has one (a macOS build with `swiftc`).
#[cfg(roam_notifier)]
pub const BUILT_EXECUTABLE: Option<&[u8]> =
    Some(include_bytes!(concat!(env!("OUT_DIR"), "/roam-notify")));
#[cfg(not(roam_notifier))]
pub const BUILT_EXECUTABLE: Option<&[u8]> = None;

/// The icon, in builds that have the executable.
#[cfg(roam_notifier)]
pub const ICON: &[u8] = include_bytes!("../notifier/roam.icns");
#[cfg(not(roam_notifier))]
pub const ICON: &[u8] = &[];

/// What macOS lets roam.app do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Permission {
    Allowed,
    Denied,
    /// Never asked: the first notification (or opening the app) asks.
    NotAsked,
    Other(String),
}

/// The `--status` line of the executable.
pub fn parse_status(stdout: &str) -> Permission {
    match stdout.trim() {
        "authorized" | "provisional" | "ephemeral" => Permission::Allowed,
        "denied" => Permission::Denied,
        "not-determined" => Permission::NotAsked,
        other => Permission::Other(other.to_string()),
    }
}

/// A 64-bit FNV-1a hash: enough to tell two builds apart.
fn fnv(parts: &[&[u8]]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for byte in *part {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

#[derive(Debug, Clone)]
pub struct Notifier {
    /// `~/Applications/roam.app`
    pub app: PathBuf,
    executable: &'static [u8],
    version: String,
}

impl Notifier {
    /// The app under `home`, with this build's executable; `None` when the
    /// build has none.
    pub fn for_home(home: &Path) -> Option<Notifier> {
        BUILT_EXECUTABLE.map(|exe| Notifier::new(home, exe, env!("CARGO_PKG_VERSION")))
    }

    pub fn new(home: &Path, executable: &'static [u8], version: &str) -> Notifier {
        Notifier {
            app: home.join("Applications/roam.app"),
            executable,
            version: version.to_string(),
        }
    }

    pub fn executable(&self) -> PathBuf {
        self.app.join("Contents/MacOS").join(EXECUTABLE)
    }

    fn stamp_path(&self) -> PathBuf {
        self.app.join("Contents/Resources/roam-build")
    }

    pub fn info_plist(&self) -> String {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleIdentifier</key>
	<string>{BUNDLE_ID}</string>
	<key>CFBundleName</key>
	<string>roam</string>
	<key>CFBundleDisplayName</key>
	<string>roam</string>
	<key>CFBundleExecutable</key>
	<string>{EXECUTABLE}</string>
	<key>CFBundleIconFile</key>
	<string>roam</string>
	<key>CFBundlePackageType</key>
	<string>APPL</string>
	<key>CFBundleShortVersionString</key>
	<string>{version}</string>
	<key>CFBundleVersion</key>
	<string>{version}</string>
	<key>LSMinimumSystemVersion</key>
	<string>13.0</string>
	<key>LSUIElement</key>
	<true/>
</dict>
</plist>
"#,
            version = self.version
        )
    }

    /// Identifies this build of the bundle. Stored in the bundle, since
    /// signing changes the executable's bytes.
    pub fn stamp(&self) -> String {
        format!(
            "{} {:016x}\n",
            self.version,
            fnv(&[self.executable, ICON, self.info_plist().as_bytes()])
        )
    }

    /// The bundle on disk is this build's, complete and signed.
    pub fn is_current(&self) -> bool {
        fs::read_to_string(self.stamp_path()).is_ok_and(|s| s == self.stamp())
            && self.executable().is_file()
            && self
                .app
                .join("Contents/_CodeSignature/CodeResources")
                .is_file()
    }

    /// Write the bundle, replacing any other build. It still has to be
    /// signed ([`Notifier::sign_cmd`]); the stamp is written last, so a
    /// half-written bundle is never taken as current.
    pub fn write(&self) -> io::Result<()> {
        let contents = self.app.join("Contents");
        if self.app.exists() {
            fs::remove_dir_all(&self.app)?;
        }
        fs::create_dir_all(contents.join("MacOS"))?;
        fs::create_dir_all(contents.join("Resources"))?;
        fs::write(contents.join("Info.plist"), self.info_plist())?;
        fs::write(contents.join("Resources/roam.icns"), ICON)?;
        let exe = self.executable();
        fs::write(&exe, self.executable)?;
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755))?;
        Ok(())
    }

    /// Mark the bundle current; after a successful signature.
    pub fn write_stamp(&self) -> io::Result<()> {
        fs::write(self.stamp_path(), self.stamp())
    }

    /// Ad-hoc signature: notifications need a signed bundle. The stamp is
    /// written before signing so the signature covers it.
    pub fn sign_cmd(&self) -> Cmd {
        Cmd::new(
            CODESIGN,
            ["--force", "--sign", "-", &self.app.display().to_string()],
        )
    }

    /// Tell Launch Services about the bundle, so macOS knows its name and
    /// icon before it first posts.
    pub fn register_cmd(&self) -> Cmd {
        Cmd::new(LSREGISTER, ["-f", &self.app.display().to_string()])
    }

    pub fn post_cmd(&self, title: &str, body: &str) -> Cmd {
        Cmd::new(&self.executable().display().to_string(), [title, body])
    }

    pub fn status_cmd(&self) -> Cmd {
        Cmd::new(&self.executable().display().to_string(), ["--status"])
    }

    /// Open the app as a user would: macOS asks for permission the first
    /// time, and the app posts a test notification.
    pub fn open_cmd(&self) -> Cmd {
        Cmd::new(OPEN, ["-n", &self.app.display().to_string()])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXE: &[u8] = b"\xcf\xfa\xed\xfe fake executable";

    #[test]
    fn statuses() {
        assert_eq!(parse_status("authorized\n"), Permission::Allowed);
        assert_eq!(parse_status("provisional"), Permission::Allowed);
        assert_eq!(parse_status("denied\n"), Permission::Denied);
        assert_eq!(parse_status("not-determined\n"), Permission::NotAsked);
        assert_eq!(parse_status("?"), Permission::Other("?".into()));
    }

    #[test]
    fn the_bundle_is_written_and_known_by_its_stamp() {
        let tmp = tempfile::tempdir().unwrap();
        let n = Notifier::new(tmp.path(), EXE, "0.1.0");
        assert_eq!(n.app, tmp.path().join("Applications/roam.app"));
        assert!(!n.is_current());

        n.write().unwrap();
        let exe = n.executable();
        assert_eq!(fs::read(&exe).unwrap(), EXE);
        assert_eq!(
            fs::metadata(&exe).unwrap().permissions().mode() & 0o777,
            0o755
        );
        let plist = fs::read_to_string(n.app.join("Contents/Info.plist")).unwrap();
        assert!(plist.contains("<string>dev.roam.app</string>"));
        assert!(plist.contains("<key>CFBundleExecutable</key>\n\t<string>roam-notify</string>"));
        assert!(plist.contains("<key>LSUIElement</key>\n\t<true/>"));
        assert_eq!(
            fs::read(n.app.join("Contents/Resources/roam.icns")).unwrap(),
            ICON
        );
        // Not current until signed and stamped.
        assert!(!n.is_current());
        n.write_stamp().unwrap();
        assert!(!n.is_current(), "no signature yet");
        fs::create_dir_all(n.app.join("Contents/_CodeSignature")).unwrap();
        fs::write(n.app.join("Contents/_CodeSignature/CodeResources"), "").unwrap();
        assert!(n.is_current());

        // Another build (an upgrade) is not current, and rewriting replaces
        // the old bundle whole.
        let newer = Notifier::new(tmp.path(), EXE, "0.1.1");
        assert!(!newer.is_current());
        newer.write().unwrap();
        assert!(!n.app.join("Contents/_CodeSignature").exists());
        assert!(
            fs::read_to_string(newer.app.join("Contents/Info.plist"))
                .unwrap()
                .contains("<string>0.1.1</string>")
        );
        let other_exe = Notifier::new(tmp.path(), b"other", "0.1.1");
        assert_ne!(other_exe.stamp(), newer.stamp());
    }

    #[test]
    fn commands() {
        let n = Notifier::new(Path::new("/Users/a"), EXE, "0.1.0");
        let app = "/Users/a/Applications/roam.app";
        assert_eq!(
            n.sign_cmd(),
            Cmd::new(CODESIGN, ["--force", "--sign", "-", app])
        );
        assert_eq!(n.register_cmd(), Cmd::new(LSREGISTER, ["-f", app]));
        assert_eq!(n.open_cmd(), Cmd::new(OPEN, ["-n", app]));
        let exe = format!("{app}/Contents/MacOS/roam-notify");
        assert_eq!(
            n.post_cmd("roam", "1 conflict"),
            Cmd::new(&exe, ["roam", "1 conflict"])
        );
        assert_eq!(n.status_cmd(), Cmd::new(&exe, ["--status"]));
    }
}
