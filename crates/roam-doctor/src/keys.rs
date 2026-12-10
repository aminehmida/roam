//! The stable names checks are stored under in
//! `MachineState.checks`. A check about one context is
//! `<name>:<context path>`; about one tool in a context,
//! `<name>:<context path>#<tool>`. `MachineState.logins` uses
//! `<context path>#<tool>`.

use std::path::Path;

/// The transport answers and is the device the control config names.
pub const TRANSPORT: &str = "transport";
/// The transport starts at login.
pub const TRANSPORT_LOGIN: &str = "transport.login";
/// The machine does not fall asleep when idle.
pub const SLEEP: &str = "sleep";
/// roam's background service is installed and running.
pub const SERVICE: &str = "service";
/// The shell rc file evaluates `roam hook`.
pub const SHELL_HOOK: &str = "shell-hook";
/// `~/.gitconfig` includes the managed file, and that file is current.
pub const GIT_INCLUDE: &str = "git.include";
/// Per context: the identity file has `user.name` and `user.email`.
pub const GIT_IDENTITY: &str = "git.identity";
/// Per repo context: `.roam/` is in `.git/info/exclude`.
pub const GIT_EXCLUDE: &str = "git.exclude";
/// mise is installed.
pub const MISE: &str = "mise";
/// Per context: its mise configs are trusted.
pub const MISE_TRUST: &str = "mise.trust";
/// Per context: its mise tools are installed.
pub const MISE_TOOLS: &str = "mise.tools";
/// Per context and tool: why a login check could not run. Present only
/// next to a `false` in `MachineState.logins`.
pub const LOGIN: &str = "login";
/// Per context and tool: plain-text secrets in the profile.
pub const SECRETS: &str = "secrets";
/// Every folder's ignore file equals what the reconciler would write.
pub const IGNORES: &str = "ignores";
/// Folders and devices the reconciler still has to change.
pub const FOLDERS: &str = "folders";
/// Conflicts waiting for review.
pub const CONFLICTS: &str = "conflicts";
/// Per context and agent: the transcript retention setting.
pub const RETENTION: &str = "retention";
/// Per context: a Docker build would include `.roam/`.
pub const LEAK_DOCKER: &str = "leak.docker";
/// Per context: `npm publish` would include `.roam/`.
pub const LEAK_NPM: &str = "leak.npm";
/// `GIT_OPTIONAL_LOCKS=0` is set in the shell.
pub const GIT_OPTIONAL_LOCKS: &str = "git.optional-locks";
/// IDE auto-fetch is off: bare for the user's settings, per context for
/// `.vscode/settings.json`.
pub const AUTOFETCH: &str = "autofetch";

/// `<name>:<context>` or `<name>:<context>#<tool>`.
pub fn scoped(name: &str, context: &Path, tool: Option<&str>) -> String {
    match tool {
        Some(tool) => format!("{name}:{}#{tool}", context.display()),
        None => format!("{name}:{}", context.display()),
    }
}

/// The key of `MachineState.logins`: `<context>#<tool>`.
pub fn login(context: &Path, tool: &str) -> String {
    format!("{}#{tool}", context.display())
}

/// The parts of a check key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key<'a> {
    pub name: &'a str,
    pub context: Option<&'a str>,
    pub tool: Option<&'a str>,
}

pub fn parse(key: &str) -> Key<'_> {
    let Some((name, scope)) = key.split_once(':') else {
        return Key {
            name: key,
            context: None,
            tool: None,
        };
    };
    let (context, tool) = match scope.rsplit_once('#') {
        Some((context, tool)) if !tool.contains('/') => (context, Some(tool)),
        _ => (scope, None),
    };
    Key {
        name,
        context: Some(context),
        tool,
    }
}

/// Split a `MachineState.logins` key into context and tool.
pub fn parse_login(key: &str) -> Option<(&str, &str)> {
    key.rsplit_once('#')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_round_trip() {
        let ctx = Path::new("/h/src/acme");
        assert_eq!(
            parse("service"),
            Key {
                name: "service",
                context: None,
                tool: None
            }
        );
        assert_eq!(
            parse(&scoped(MISE_TRUST, ctx, None)),
            Key {
                name: "mise.trust",
                context: Some("/h/src/acme"),
                tool: None
            }
        );
        assert_eq!(
            parse(&scoped(SECRETS, ctx, Some("gh"))),
            Key {
                name: "secrets",
                context: Some("/h/src/acme"),
                tool: Some("gh")
            }
        );
        assert_eq!(
            parse_login(&login(ctx, "glab")),
            Some(("/h/src/acme", "glab"))
        );
    }
}
