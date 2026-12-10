//! What differs between the systems roam runs on. macOS has the full
//! platform (launchd, power events, the keychain). Linux has the
//! background service as a systemd user unit and notifications, not sleep
//! events yet. Elsewhere `roam_platform::current()` is a stub that answers
//! "unknown" and refuses changes, and the commands skip those steps instead
//! of failing.

use roam_core::Layout;
use roam_core::platform::Platform;
use std::path::{Path, PathBuf};

/// Built for macOS: the background service, power events and the keychain
/// work. Every place that differs takes this as an argument, so tests can
/// ask for either system.
pub const MACOS: bool = cfg!(target_os = "macos");

/// Built for Linux: the background service is a systemd user unit.
pub const LINUX: bool = cfg!(target_os = "linux");

/// The detail of the doctor rows roam can't check here.
pub const NOT_SUPPORTED: &str = "not supported on this OS";

/// The platform for this system. On macOS: launchd with the SSH session
/// (§8) and, for `roam setup`, the `PATH` the service runs with. On Linux:
/// the systemd user unit, with that `PATH` too. Elsewhere:
/// `roam_platform::current()`.
pub fn platform(layout: &Layout) -> Box<dyn Platform> {
    let current = std::env::var("PATH").ok();
    let path = || service_path(current.as_deref(), &layout.home, &|dir| dir.is_dir());
    if MACOS {
        let ssh = std::env::var("SSH_CONNECTION").ok();
        let mac = roam_platform::MacOs::new(layout)
            .with_ssh_connection(ssh.as_deref())
            .with_service_env("PATH", &path());
        Box::new(mac)
    } else if LINUX {
        Box::new(roam_platform::Linux::new(layout).with_service_env("PATH", &path()))
    } else {
        roam_platform::current(layout)
    }
}

/// roam can install its background service here: always on macOS, on
/// Linux when a systemd user session answers (not in most containers).
pub fn service_supported(layout: &Layout) -> bool {
    MACOS || (LINUX && roam_platform::Linux::new(layout).has_user_services())
}

/// The `PATH` the service gets: the current one, without the versioned
/// folders an activated mise adds (they go stale), then the usual places of
/// mise, git, agent CLIs and Homebrew that exist here. launchd's own is
/// `/usr/bin:/bin:/usr/sbin:/sbin`, and an SSH session's often no better,
/// so without these a service set up over SSH could not find mise.
pub fn service_path(current: Option<&str>, home: &Path, exists: &dyn Fn(&Path) -> bool) -> String {
    let mise_installs = home.join(".local/share/mise/installs");
    let usual = [
        home.join(".local/bin"),
        home.join(".cargo/bin"),
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/opt/homebrew/sbin"),
        PathBuf::from("/usr/local/bin"),
    ];
    let mut dirs: Vec<PathBuf> = Vec::new();
    let current = current
        .unwrap_or_default()
        .split(':')
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .filter(|d| !d.starts_with(&mise_installs));
    let usual = usual.into_iter().filter(|d| exists(d));
    let system = ["/usr/bin", "/bin", "/usr/sbin", "/sbin"].map(PathBuf::from);
    for dir in current.chain(usual).chain(system) {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs.iter()
        .map(|d| d.to_string_lossy())
        .collect::<Vec<_>>()
        .join(":")
}

/// The command that starts Syncthing now and at every login. Syncthing.app
/// (the macOS wrapper) keeps its own switch and registers itself as a
/// login item when it starts; Homebrew's syncthing is a launchd service.
pub fn syncthing_start_hint(macos: bool, app: bool) -> &'static str {
    match (macos, app) {
        (true, true) => {
            "defaults write com.github.xor-gate.syncthing-macosx StartAtLogin -bool true && open -a Syncthing"
        }
        (true, false) => "brew services start syncthing",
        (false, _) => "systemctl --user enable --now syncthing",
    }
}

/// Whether Syncthing.app is installed (in `/Applications` or `~/Applications`).
pub fn syncthing_app(home: &Path) -> bool {
    MACOS
        && [PathBuf::from("/Applications"), home.join("Applications")]
            .iter()
            .any(|dir| dir.join("Syncthing.app").is_dir())
}

/// How to get Syncthing installed and running.
pub fn syncthing_install_hint(macos: bool) -> &'static str {
    if macos {
        "brew install syncthing && brew services start syncthing"
    } else {
        "install syncthing with your package manager, then: systemctl --user enable --now syncthing"
    }
}

/// VS Code's user settings file.
pub fn vscode_user_settings(home: &Path, macos: bool) -> PathBuf {
    if macos {
        home.join("Library/Application Support/Code/User/settings.json")
    } else {
        home.join(".config/Code/User/settings.json")
    }
}

/// What `roam setup` says when it can't install the background service.
pub fn no_service_line(os: &str) -> String {
    format!(
        "⚠ no background service on {os} (no systemd user session here): run `roam daemon` under your own supervisor to keep folders in sync"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hints_follow_the_system() {
        assert!(syncthing_start_hint(true, false).starts_with("brew"));
        assert!(syncthing_start_hint(true, true).contains("StartAtLogin -bool true"));
        assert!(syncthing_start_hint(true, true).ends_with("open -a Syncthing"));
        assert!(syncthing_start_hint(false, false).starts_with("systemctl --user"));
        assert!(syncthing_start_hint(false, true).starts_with("systemctl --user"));
        assert!(syncthing_install_hint(true).contains("brew install"));
        assert!(!syncthing_install_hint(false).contains("brew"));
        let home = Path::new("/home/me");
        assert_eq!(
            vscode_user_settings(home, false),
            Path::new("/home/me/.config/Code/User/settings.json")
        );
        assert!(vscode_user_settings(home, true).starts_with("/home/me/Library"));
        assert!(no_service_line("linux").contains("roam daemon"));
    }

    /// Found on real machines: setup over SSH on the Mac mini would have
    /// given the service `/usr/bin:/bin:/usr/sbin:/sbin`, without mise.
    #[test]
    fn the_service_path_finds_the_usual_tools() {
        let home = Path::new("/Users/me");
        let here = |d: &Path| {
            [
                Path::new("/opt/homebrew/bin"),
                Path::new("/Users/me/.local/bin"),
            ]
            .contains(&d)
        };
        assert_eq!(
            service_path(Some("/usr/bin:/bin:/usr/sbin:/sbin"), home, &here),
            "/usr/bin:/bin:/usr/sbin:/sbin:/Users/me/.local/bin:/opt/homebrew/bin"
        );
        assert_eq!(
            service_path(None, home, &|_| false),
            "/usr/bin:/bin:/usr/sbin:/sbin"
        );
        // An activated mise's versioned folders are dropped, the rest kept
        // in order, without duplicates.
        assert_eq!(
            service_path(
                Some(
                    "/opt/homebrew/bin:/Users/me/.local/share/mise/installs/node/24/bin:/x/bin::/opt/homebrew/bin"
                ),
                home,
                &here
            ),
            "/opt/homebrew/bin:/x/bin:/Users/me/.local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
        );
    }

    /// BUG-1: off macOS the platform never runs launchctl.
    #[test]
    fn platform_is_the_one_for_this_system() {
        let tmp = tempfile::tempdir().unwrap();
        let layout = Layout::new(tmp.path().to_path_buf(), tmp.path().join(".roam"));
        let platform = platform(&layout);
        if !MACOS && !LINUX {
            // The stub refuses to install and runs nothing (no launchctl).
            assert!(
                platform
                    .install_service(
                        "dev.roam.test",
                        Path::new("/bin/true"),
                        &tmp.path().join("log")
                    )
                    .is_err()
            );
            assert!(!platform.service_status("dev.roam.test").unwrap().installed);
            assert_eq!(platform.starts_at_login("syncthing").unwrap(), None);
        }
    }
}
