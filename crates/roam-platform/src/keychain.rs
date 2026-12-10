//! The login keychain (DESIGN.md §8 "SSH on macOS"): it is locked in SSH
//! sessions, and tools then fall back to plain-text credential files.

use crate::runner::{Cmd, Output};
use roam_core::Result;
use std::path::{Path, PathBuf};

pub const SECURITY: &str = "/usr/bin/security";

/// `security` exits with this when the keychain is locked and it may not
/// ask for the password (`errSecInteractionNotAllowed`, -25308, as a byte).
pub const EXIT_INTERACTION_NOT_ALLOWED: i32 = 36;
/// `errSecNoSuchKeychain` (-25294) as an exit code.
pub const EXIT_NO_SUCH_KEYCHAIN: i32 = 50;

/// `<home>/Library/Keychains/login.keychain-db`.
pub fn login_keychain(home: &Path) -> PathBuf {
    home.join("Library/Keychains/login.keychain-db")
}

/// Whether `SSH_CONNECTION` (pass the variable's value) says this process
/// runs in an SSH session.
pub fn in_ssh_session(ssh_connection: Option<&str>) -> bool {
    ssh_connection.is_some_and(|v| !v.trim().is_empty())
}

/// `security show-keychain-info <keychain>`: succeeds on an unlocked
/// keychain. In a GUI session it may show an unlock dialog for a locked
/// one, so [`crate::MacOs`] only runs it in SSH sessions.
pub fn info_cmd(keychain: &Path) -> Result<Cmd> {
    Ok(Cmd::new(
        SECURITY,
        ["show-keychain-info", crate::launchd::utf8(keychain)?],
    ))
}

/// `security unlock-keychain <keychain>`: asks for the password on the
/// terminal. The CLI runs it interactively, with the terminal attached.
pub fn unlock_cmd(keychain: &Path) -> Result<Cmd> {
    Ok(Cmd::new(
        SECURITY,
        ["unlock-keychain", crate::launchd::utf8(keychain)?],
    ))
}

/// Read the result of [`info_cmd`]. A missing keychain is not a locked
/// one; any other failure is an error.
pub fn parse_locked(cmd: &Cmd, out: &Output) -> Result<bool> {
    match out.code {
        Some(0) => Ok(false),
        Some(EXIT_INTERACTION_NOT_ALLOWED) => Ok(true),
        Some(EXIT_NO_SUCH_KEYCHAIN) => Ok(false),
        _ if out.stderr.contains("User interaction is not allowed") => Ok(true),
        _ => crate::runner::expect_success(cmd, out).map(|()| false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn out(code: i32, stderr: &str) -> Output {
        Output {
            code: Some(code),
            stdout: String::new(),
            stderr: stderr.to_string(),
        }
    }

    #[test]
    fn locked_from_exit_status() {
        let keychain = login_keychain(Path::new("/Users/me"));
        let cmd = info_cmd(&keychain).unwrap();
        assert_eq!(
            cmd.display(),
            "/usr/bin/security show-keychain-info /Users/me/Library/Keychains/login.keychain-db"
        );
        let unlocked = out(
            0,
            "Keychain \"/Users/me/Library/Keychains/login.keychain-db\" no-timeout\n",
        );
        assert!(!parse_locked(&cmd, &unlocked).unwrap());
        let locked = out(
            36,
            "security: SecKeychainCopySettings /Users/me/Library/Keychains/login.keychain-db: User interaction is not allowed.\n",
        );
        assert!(parse_locked(&cmd, &locked).unwrap());
        assert!(parse_locked(&cmd, &out(1, "x: User interaction is not allowed.")).unwrap());
        let missing = out(
            50,
            "security: SecKeychainCopySettings x: The specified keychain could not be found.\n",
        );
        assert!(!parse_locked(&cmd, &missing).unwrap());
        assert!(parse_locked(&cmd, &out(1, "something else")).is_err());
    }

    #[test]
    fn unlock_command_and_ssh() {
        assert_eq!(
            unlock_cmd(&login_keychain(Path::new("/Users/me")))
                .unwrap()
                .display(),
            "/usr/bin/security unlock-keychain /Users/me/Library/Keychains/login.keychain-db"
        );
        assert!(in_ssh_session(Some("192.168.1.5 51234 192.168.1.9 22")));
        assert!(!in_ssh_session(Some("")));
        assert!(!in_ssh_session(None));
    }
}
