//! Profiles reaching processes: `hook`, `hook-env`, `which`, `env`, `run`,
//! `exec` and `login`. None of these needs the daemon.

use crate::args::Args;
use crate::glyphs;
use crate::link::SocketLink;
use crate::util::{self, Result, fail, tilde, usage};
use roam_core::Layout;
use roam_profiles::adapter::{Vars, expand};
use roam_profiles::env::{Environment, environment_for_chain};
use roam_profiles::hook::{self, Shell};
use roam_profiles::resolve::{Overrides, Source, resolve};
use roam_profiles::wiring::save_login_args;
use roam_profiles::{Registry, Resolved};
use std::ffi::OsString;
use std::path::Path;
use std::process::Command;

/// Exported by the shell hook while the shell is inside a synced folder:
/// the sync root. Entering another one shows its sync state once.
pub const ROOT_VAR: &str = "__ROAM_ROOT";

/// `roam hook-env <shell>`: the exports and unsets for the current
/// directory. It runs on every directory change, so it never fails the
/// prompt: problems go to stderr and the environment is left alone.
pub fn hook_env(mut args: Args) -> Result<i32> {
    let Some(shell) = args.next().and_then(|name| name.parse::<Shell>().ok()) else {
        esay!("roam: hook-env needs zsh, bash or fish");
        return Ok(0);
    };
    let (Ok(layout), Ok(dir)) = (Layout::from_env(), std::env::current_dir()) else {
        return Ok(0);
    };
    let overrides = Overrides::from_env().unwrap_or_default();
    let chain = match layout.chain(&dir) {
        Ok(chain) => chain,
        Err(e) => {
            esay!("roam: {e}");
            return Ok(0);
        }
    };
    let registry = Registry::load(&layout).unwrap_or_else(|_| Registry::built_in());
    let machine = layout.machine_name().ok().flatten();
    let mut desired = match environment_for_chain(
        &dir,
        &chain,
        &registry,
        &overrides,
        &layout,
        machine.as_deref(),
    ) {
        Ok(env) => env.vars(),
        Err(e) => {
            esay!("roam: {e}");
            return Ok(0);
        }
    };
    // The sync root is the outermost non-root context of the chain.
    let root = chain
        .iter()
        .rfind(|ctx| ctx.kind != roam_core::ContextKind::Root);
    if let Some(root) = root {
        desired.insert(ROOT_VAR.to_string(), root.root.display().to_string());
        // Read-only git commands stop rewriting `.git/index` in the synced
        // repo; the value the shell had comes back on leaving.
        let (name, value) = roam_profiles::env::GIT_OPTIONAL_LOCKS;
        desired.insert(name.to_string(), value.to_string());
    }
    let previous_root = std::env::var(ROOT_VAR).ok();
    print!(
        "{}",
        hook::hook_env(shell, |name| std::env::var(name).ok(), &desired)
    );
    // Entering a sync root: its state, once. The hook never waits (it
    // runs before every prompt); files still arriving are said here, and
    // an agent started in the folder waits for them.
    if let Some(root) = root
        && previous_root.as_deref() != Some(&*root.root.to_string_lossy())
        && let Ok((summary, _)) = SocketLink::new(&layout).query(&dir)
    {
        let name = summary.folder.clone().unwrap_or_else(|| root.name());
        if let Some(line) = crate::link::hook_line(&summary, &name) {
            esay!("{line}");
        }
    }
    Ok(0)
}

/// `roam hook <shell>`: the script for the shell's rc file.
pub fn hook(mut args: Args) -> Result {
    let shell: Shell = args.need("shell (zsh, bash or fish)")?.parse()?;
    args.finish()?;
    print!("{}", hook::script(shell, &util::roam_bin_for_shell()));
    Ok(())
}

/// Context, registry and environment for a directory.
struct Here {
    layout: Layout,
    dir: std::path::PathBuf,
    chain: Vec<roam_core::Context>,
    registry: Registry,
    machine: Option<String>,
}

impl Here {
    fn load() -> Result<Here> {
        let layout = util::layout()?;
        let dir = util::cwd()?;
        let chain = layout.chain(&dir)?;
        let registry = Registry::load(&layout)?;
        let machine = layout.machine_name()?;
        Ok(Here {
            layout,
            dir,
            chain,
            registry,
            machine,
        })
    }

    fn environment(&self, overrides: &Overrides) -> Result<Environment> {
        Ok(environment_for_chain(
            &self.dir,
            &self.chain,
            &self.registry,
            overrides,
            &self.layout,
            self.machine.as_deref(),
        )?)
    }

    fn resolve(&self, tool: &str, overrides: &Overrides) -> Result<Resolved> {
        Ok(resolve(tool, &self.chain, overrides, &self.layout)?)
    }

    /// The command for `run`/`exec`/`login`, with the environment set.
    fn command(&self, program: &OsString, overrides: &Overrides) -> Result<Command> {
        let env = self.environment(overrides)?.for_child();
        for warning in &env.warnings {
            esay!("⚠ {warning}");
        }
        let mut command = Command::new(program);
        command.envs(env.vars());
        if !overrides.0.is_empty() {
            // Nested roam calls (and the shell hook in a subshell) keep them.
            command.env(
                roam_profiles::resolve::OVERRIDE_VAR,
                overrides.to_env_value(),
            );
        }
        Ok(command)
    }
}

/// `roam which <tool>`.
pub fn which(mut args: Args) -> Result {
    let tool = args.need("tool")?;
    args.finish()?;
    let here = Here::load()?;
    let resolved = here.resolve(&tool, &Overrides::from_env()?)?;
    let adapter = here.registry.get(&tool);
    let usual = adapter.and_then(|a| a.default_home(&here.layout.home));
    for line in which_lines(&resolved, &here.layout, usual.as_deref()) {
        say!("{line}");
    }
    if adapter.is_none() {
        say!("⚠ no adapter for {tool}, so no profile reaches it: roam adapter new {tool}");
    } else if let Some(hint) = which_hint(&resolved, adapter.is_some_and(|a| a.login.is_some())) {
        say!("{}", crate::style::dim(&hint));
    }
    Ok(())
}

/// What `roam which` shows: the profile in use and where it lives, then
/// every folder from here up, nearest first, and which one set it. Found on
/// a real machine: `chain: acme ❌ → default` read as an error, where
/// ✗ only meant "doesn't set one".
fn which_lines(resolved: &Resolved, layout: &Layout, usual: Option<&Path>) -> Vec<String> {
    let tool = &resolved.tool;
    let at = |path: &Path| format!(" ({})", tilde(path, &layout.home));
    let usual_at = usual.map(at).unwrap_or_default();
    let selected = resolved
        .chain
        .iter()
        .find(|l| l.selected)
        .map(|l| l.name.clone());
    let first = match (&resolved.source, &resolved.home) {
        (Source::Override, None) => format!("{tool} → your usual config{usual_at}, by --as"),
        (Source::Override, Some(home)) => format!(
            "{tool} → the {} profile{}, by --as",
            resolved.profile.as_deref().unwrap_or("?"),
            at(home)
        ),
        (Source::Context, Some(home)) => match &resolved.profile {
            Some(profile) => format!("{tool} → the {profile} profile{}", at(home)),
            None => format!(
                "{tool} → {}'s profile{}",
                selected.as_deref().unwrap_or("?"),
                at(home)
            ),
        },
        _ => format!("{tool} → your usual config{usual_at}"),
    };
    let mut lines = vec![first];
    let mut rows: Vec<(String, String)> = Vec::new();
    let mut reached = resolved.source != Source::Override;
    for level in &resolved.chain {
        if level.kind == roam_core::ContextKind::Root && !level.hit {
            continue;
        }
        let what = if level.selected && reached {
            reached = false;
            match &resolved.profile {
                Some(profile) => format!("✓ sets the {profile} profile   ← used"),
                None => "✓ sets its own   ← used".to_string(),
            }
        } else if level.hit {
            "· sets one (not reached)".to_string()
        } else {
            format!("- no {tool} profile")
        };
        rows.push((level.name.clone(), what));
    }
    let usual_row = if resolved.source == Source::Default {
        "your usual config   ← used"
    } else {
        "your usual config"
    };
    rows.push(("~".to_string(), usual_row.to_string()));
    if rows.len() > 1 || resolved.source == Source::Override {
        let width = rows
            .iter()
            .map(|(n, _)| glyphs::width(n))
            .max()
            .unwrap_or(0);
        for (name, what) in rows {
            lines.push(format!("  {}  {what}", glyphs::pad(&name, width)));
        }
    }
    lines
}

/// The next step after `roam which`: log in to the profile in use, or give
/// the nearest folder its own.
fn which_hint(resolved: &Resolved, has_login: bool) -> Option<String> {
    let tool = &resolved.tool;
    match resolved.source {
        Source::Context | Source::Override if resolved.home.is_some() && has_login => Some(
            format!("roam login {tool}: log in with this profile, once per machine"),
        ),
        Source::Default => resolved
            .chain
            .iter()
            .find(|l| l.kind != roam_core::ContextKind::Root)
            .map(|l| format!("roam use {tool}: give {} its own", l.name)),
        _ => None,
    }
}

/// `roam env [--export]`.
pub fn env(mut args: Args) -> Result {
    let export = args.flag(&["--export"]);
    args.finish()?;
    let here = Here::load()?;
    let env = here.environment(&Overrides::from_env()?)?;
    for entry in &env.entries {
        if export {
            println!("export {}={}", entry.name, hook::posix_quote(&entry.value));
        } else {
            let value = if Path::new(&entry.value).is_absolute() {
                tilde(Path::new(&entry.value), &here.layout.home)
            } else {
                entry.value.clone()
            };
            println!("{}={value}", entry.name);
        }
    }
    if env.entries.is_empty() && !export {
        esay!("no profile applies here: every tool uses its normal config");
    }
    for warning in &env.warnings {
        esay!("⚠ {warning}");
    }
    Ok(())
}

/// `roam run [--as tool=profile]… <tool> [args…]`: exec the tool.
pub fn run(mut args: Args) -> Result {
    let mut raw = args.rest_raw();
    let mut pairs = Vec::new();
    while let Some(first) = raw.first().map(|a| a.to_string_lossy().into_owned()) {
        if first == "--as" {
            raw.remove(0);
            if raw.is_empty() {
                return Err(usage("--as needs tool=profile"));
            }
            pairs.push(raw.remove(0).to_string_lossy().into_owned());
        } else if let Some(value) = first.strip_prefix("--as=") {
            pairs.push(value.to_string());
            raw.remove(0);
        } else if first == "--" {
            raw.remove(0);
            break;
        } else {
            break;
        }
    }
    if raw.is_empty() {
        return Err(usage(
            "missing tool: roam run [--as tool=profile] <tool> [args…]",
        ));
    }
    let tool = raw.remove(0);
    let here = Here::load()?;
    let overrides = Overrides::from_env()?.merged(Overrides::parse(&pairs.join(","))?);
    let name = tool.to_string_lossy().into_owned();
    let program: OsString = match here.registry.get(&name) {
        Some(adapter) => adapter.binary().into(),
        None => tool,
    };
    let mut command = here.command(&program, &overrides)?;
    command.args(raw);
    Err(util::exec(command, &program.to_string_lossy()))
}

/// `roam exec -- <cmd> [args…]`.
pub fn exec(mut args: Args) -> Result {
    let mut raw = args.rest_raw();
    if raw.is_empty() {
        return Err(usage("missing command: roam exec -- <cmd> [args…]"));
    }
    let program = raw.remove(0);
    let here = Here::load()?;
    let mut command = here.command(&program, &Overrides::from_env()?)?;
    command.args(raw);
    Err(util::exec(command, &program.to_string_lossy()))
}

/// `roam login <tool> [--yes] [args…]`: the tool's own login with this
/// context's profile, with `args` added to it (`roam login argocd <server>`).
/// The arguments are saved with the context's declaration, so the next
/// `roam login <tool>`, on any machine, reuses them. In an SSH session it
/// offers to unlock the login keychain first.
pub fn login(mut args: Args) -> Result {
    let yes = args.flag(&["--yes", "-y"]);
    let tool = args.need("tool")?;
    let given: Vec<String> = args
        .rest_raw()
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let here = Here::load()?;
    let overrides = Overrides::from_env()?;
    let resolved = here.resolve(&tool, &overrides)?;
    let adapter = here
        .registry
        .get(&tool)
        .ok_or_else(|| fail(format!("no adapter for {tool}: roam adapter new {tool}")))?;
    let template = adapter
        .login
        .as_deref()
        .ok_or_else(|| fail(format!("the {tool} adapter has no login command")))?;
    let home = resolved
        .home
        .clone()
        .or_else(|| adapter.default_home(&here.layout.home))
        .unwrap_or_else(|| here.layout.home.clone());
    let ctx = resolved.context.clone().unwrap_or_else(|| here.dir.clone());
    // The declaration the arguments belong to: a context's, or `[defaults]`.
    let owner = match resolved.source {
        Source::Context => resolved.context.clone(),
        Source::Default if resolved.decl.is_some() => Some(here.layout.home.clone()),
        _ => None,
    };
    let saved = resolved
        .decl
        .as_ref()
        .map(|d| d.login_args.clone())
        .unwrap_or_default();
    let extra = if given.is_empty() {
        saved
    } else {
        given.clone()
    };
    let line = expand(
        template,
        &Vars {
            home: &home,
            ctx: &ctx,
            machine: here.machine.as_deref(),
        },
    )?;
    let words = roam_doctor::runner::split_command(&line);
    let Some((program, rest)) = words.split_first() else {
        return Err(fail(format!("the {tool} adapter's login command is empty")));
    };

    offer_keychain_unlock(&here.layout, yes);

    let profile = which_lines(
        &resolved,
        &here.layout,
        adapter.default_home(&here.layout.home).as_deref(),
    )
    .swap_remove(0)
    .split_once(" → ")
    .map(|(_, p)| p.to_string())
    .unwrap_or_default();
    let shown: Vec<&str> = std::iter::once(line.as_str())
        .chain(extra.iter().map(String::as_str))
        .collect();
    say!("→ {} (profile: {profile})", shown.join(" "));
    if !given.is_empty() && looks_secret(&given) {
        say!(
            "{}",
            crate::style::dim("  not saved: the arguments look like they carry a secret")
        );
    } else if !given.is_empty()
        && let Some(owner) = &owner
        && save_login_args(owner, &tool, &given, &here.layout)?
    {
        say!(
            "{}",
            crate::style::dim(&format!("  saved: next time, roam login {tool} is enough"))
        );
    }
    let mut command = here.command(&OsString::from(program), &overrides)?;
    command.args(rest);
    command.args(extra);
    Err(util::exec(command, program))
}

/// Whether login arguments may carry a credential (`--password x`,
/// `--auth-token=x`, `-p x`). Those stay out of `roam.toml`, which syncs.
fn looks_secret(args: &[String]) -> bool {
    const WORDS: &[&str] = &["pass", "token", "secret", "key", "credential", "auth"];
    args.iter().any(|arg| {
        let lower = arg.to_ascii_lowercase();
        let option = lower.split('=').next().unwrap_or_default();
        (option.starts_with("--") && WORDS.iter().any(|w| option.contains(w))) || option == "-p"
    })
}

/// In an SSH session the login keychain is locked and tools fall back to
/// plain-text files: offer to unlock it (it asks for the password). Only
/// macOS has the login keychain.
fn offer_keychain_unlock(layout: &Layout, yes: bool) {
    let ssh = std::env::var("SSH_CONNECTION").ok();
    if ssh.is_none() || !crate::os::MACOS {
        return;
    }
    let platform = roam_platform::MacOs::new(layout).with_ssh_connection(ssh.as_deref());
    use roam_core::platform::Platform;
    if !platform.credential_store_locked().unwrap_or(false) {
        return;
    }
    say!(
        "⚠ the login keychain is locked in this SSH session; without it the login may be saved as a plain-text file"
    );
    if !util::confirm("unlock the keychain now?", yes) {
        return;
    }
    match platform.unlock_keychain_command() {
        Ok(cmd) => match Command::new(&cmd.program).args(&cmd.args).status() {
            Ok(status) if status.success() => say!("✓ keychain unlocked"),
            Ok(_) => say!("⚠ the keychain is still locked"),
            Err(e) => say!("⚠ {}: {e}", cmd.program),
        },
        Err(e) => say!("⚠ {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_arguments_with_a_secret_are_recognised() {
        let words = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(!looks_secret(&words(&[
            "argocd.example.com",
            "--sso",
            "--grpc-web"
        ])));
        assert!(!looks_secret(&words(&["registry.example.com", "-u", "me"])));
        assert!(looks_secret(&words(&["srv", "--password", "x"])));
        assert!(looks_secret(&words(&["srv", "--auth-token=x"])));
        assert!(looks_secret(&words(&["srv", "-p", "x"])));
        assert!(looks_secret(&words(&["srv", "--PASSWORD-stdin"])));
    }
}
