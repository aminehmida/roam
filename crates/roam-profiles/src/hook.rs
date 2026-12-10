//! The shell hook (DESIGN.md §9), direnv-style.
//!
//! `eval "$(roam hook zsh)"` installs a prompt hook. When the directory
//! changed, the hook evaluates the output of `roam hook-env <shell>`: the
//! exports and unsets that move the shell from the previous directory's
//! environment to the new one.
//!
//! What roam set, and what was there before, is kept in one exported
//! variable (`__ROAM_STATE`), so leaving a context restores the previous
//! values.

use roam_core::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::str::FromStr;

/// Holds the [`HookState`] as JSON. Exported, so `roam hook-env` sees it.
pub const STATE_VAR: &str = "__ROAM_STATE";
/// The directory the hook last ran in. A plain shell variable, not exported.
pub const PWD_VAR: &str = "__ROAM_PWD";
/// Subcommands that change which profiles apply. After one of them the
/// shell wrapper makes the hook run again at the next prompt.
pub const REFRESH_AFTER: &[&str] = &["use", "unuse", "init", "adopt"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shell {
    Zsh,
    Bash,
    Fish,
}

impl FromStr for Shell {
    type Err = roam_core::Error;

    fn from_str(name: &str) -> Result<Shell> {
        match name {
            "zsh" => Ok(Shell::Zsh),
            "bash" => Ok(Shell::Bash),
            "fish" => Ok(Shell::Fish),
            other => Err(crate::util::other(format!(
                "unsupported shell {other:?}: use zsh, bash or fish"
            ))),
        }
    }
}

impl Shell {
    pub fn name(self) -> &'static str {
        match self {
            Shell::Zsh => "zsh",
            Shell::Bash => "bash",
            Shell::Fish => "fish",
        }
    }
}

/// The script `roam hook <shell>` prints. `roam_bin` is how the hook calls
/// roam: `roam`, or an absolute path.
///
/// The hook costs one string comparison per prompt while the directory is
/// the same; `roam hook-env` only runs after a directory change, or after a
/// roam command that changes profiles (see [`REFRESH_AFTER`]).
pub fn script(shell: Shell, roam_bin: &str) -> String {
    let refresh = REFRESH_AFTER.join(if shell == Shell::Fish { " " } else { "|" });
    match shell {
        Shell::Zsh => {
            let bin = posix_quote(roam_bin);
            format!(
                r#"_roam_hook() {{
  local roam_status=$?
  if [[ "$PWD" != "${{{PWD_VAR}-}}" ]]; then
    {PWD_VAR}=$PWD
    eval "$(command {bin} hook-env zsh)"
  fi
  return $roam_status
}}
roam() {{
  command {bin} "$@"
  local roam_status=$?
  case "${{1-}}" in
    {refresh}) unset {PWD_VAR} ;;
  esac
  return $roam_status
}}
typeset -ag precmd_functions chpwd_functions
(( ${{precmd_functions[(I)_roam_hook]}} )) || precmd_functions=(_roam_hook $precmd_functions)
(( ${{chpwd_functions[(I)_roam_hook]}} )) || chpwd_functions=(_roam_hook $chpwd_functions)
"#
            )
        }
        Shell::Bash => {
            let bin = posix_quote(roam_bin);
            format!(
                r#"_roam_hook() {{
  local roam_status=$?
  if [[ "$PWD" != "${{{PWD_VAR}-}}" ]]; then
    {PWD_VAR}=$PWD
    eval "$(command {bin} hook-env bash)"
  fi
  return $roam_status
}}
roam() {{
  command {bin} "$@"
  local roam_status=$?
  case "${{1-}}" in
    {refresh}) unset {PWD_VAR} ;;
  esac
  return $roam_status
}}
if [[ ";${{PROMPT_COMMAND[*]:-}};" != *";_roam_hook;"* ]]; then
  if [[ "$(declare -p PROMPT_COMMAND 2>&1)" == "declare -a"* ]]; then
    PROMPT_COMMAND=(_roam_hook "${{PROMPT_COMMAND[@]}}")
  else
    PROMPT_COMMAND="_roam_hook${{PROMPT_COMMAND:+;$PROMPT_COMMAND}}"
  fi
fi
"#
            )
        }
        Shell::Fish => {
            let bin = fish_quote(roam_bin);
            format!(
                r#"function __roam_hook --on-event fish_prompt --on-variable PWD
    if test "$PWD" != "${PWD_VAR}"
        set -g {PWD_VAR} $PWD
        command {bin} hook-env fish | source
    end
end
function roam --wraps roam
    command {bin} $argv
    set -l roam_status $status
    if contains -- "$argv[1]" {refresh}
        set -e {PWD_VAR}
    end
    return $roam_status
end
"#
            )
        }
    }
}

/// What roam did to one variable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saved {
    /// The value roam set.
    pub set: String,
    /// The value before roam touched it; `None` when it was unset.
    pub prev: Option<String>,
}

/// Every variable roam currently has set in a shell.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct HookState {
    pub vars: BTreeMap<String, Saved>,
}

impl HookState {
    /// Decode the value of [`STATE_VAR`]. Missing or damaged state is empty
    /// state: the hook must never fail a prompt over it.
    pub fn decode(value: Option<&str>) -> HookState {
        value
            .and_then(|text| serde_json::from_str(text).ok())
            .unwrap_or_default()
    }

    pub fn encode(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string())
    }
}

/// One change to apply to the shell's environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvOp {
    Set(String, String),
    Unset(String),
}

/// The changes that take a shell from `state` (what roam set earlier) to
/// `desired` (what the current directory needs), and the new state.
///
/// - A variable roam set that is no longer wanted goes back to its previous
///   value, unless the user changed it in the meantime: then it is theirs
///   and roam leaves it.
/// - A wanted variable is set, and the value it replaces is remembered once,
///   so moving between contexts never loses the original.
///
/// `current` reads the shell's environment as `roam hook-env` inherited it.
pub fn diff(
    current: impl Fn(&str) -> Option<String>,
    state: &HookState,
    desired: &BTreeMap<String, String>,
) -> (Vec<EnvOp>, HookState) {
    let mut ops = Vec::new();
    let mut next = HookState::default();

    for (name, saved) in &state.vars {
        if desired.contains_key(name) {
            continue;
        }
        if current(name).as_deref() == Some(saved.set.as_str()) {
            ops.push(match &saved.prev {
                Some(prev) => EnvOp::Set(name.clone(), prev.clone()),
                None => EnvOp::Unset(name.clone()),
            });
        }
    }
    for (name, value) in desired {
        let now = current(name);
        let prev = match state.vars.get(name) {
            Some(saved) => saved.prev.clone(),
            None => now.clone(),
        };
        if now.as_deref() != Some(value.as_str()) {
            ops.push(EnvOp::Set(name.clone(), value.clone()));
        }
        next.vars.insert(
            name.clone(),
            Saved {
                set: value.clone(),
                prev,
            },
        );
    }
    (ops, next)
}

/// Render changes as shell code to `eval`. Names that are not plain
/// identifiers are dropped: the output is executed by the user's shell.
pub fn render(shell: Shell, ops: &[EnvOp]) -> String {
    let mut out = String::new();
    for op in ops {
        let (EnvOp::Set(name, _) | EnvOp::Unset(name)) = op;
        if !is_identifier(name) {
            continue;
        }
        match (shell, op) {
            (Shell::Fish, EnvOp::Set(name, value)) => {
                out.push_str(&format!("set -gx {name} {};\n", fish_quote(value)))
            }
            (Shell::Fish, EnvOp::Unset(name)) => out.push_str(&format!("set -e {name};\n")),
            (_, EnvOp::Set(name, value)) => {
                out.push_str(&format!("export {name}={};\n", posix_quote(value)))
            }
            (_, EnvOp::Unset(name)) => out.push_str(&format!("unset {name};\n")),
        }
    }
    out
}

/// The whole output of `roam hook-env <shell>`: the variable changes plus
/// the updated [`STATE_VAR`]. Empty when nothing changes.
pub fn hook_env(
    shell: Shell,
    current: impl Fn(&str) -> Option<String>,
    desired: &BTreeMap<String, String>,
) -> String {
    let raw_state = current(STATE_VAR);
    let state = HookState::decode(raw_state.as_deref());
    let (mut ops, next) = diff(&current, &state, desired);
    if next.vars.is_empty() {
        if raw_state.is_some() {
            ops.push(EnvOp::Unset(STATE_VAR.to_string()));
        }
    } else {
        let encoded = next.encode();
        if raw_state.as_deref() != Some(encoded.as_str()) {
            ops.push(EnvOp::Set(STATE_VAR.to_string(), encoded));
        }
    }
    render(shell, &ops)
}

fn is_identifier(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Quote for zsh, bash and sh: single quotes, with `'` as `'\''`.
pub fn posix_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

/// Quote for fish: single quotes, with `\` and `'` escaped.
pub fn fish_quote(value: &str) -> String {
    format!("'{}'", value.replace('\\', r"\\").replace('\'', r"\'"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::process::Command;

    fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    /// Apply ops to a fake shell environment.
    fn apply(env: &mut BTreeMap<String, String>, ops: &[EnvOp]) {
        for op in ops {
            match op {
                EnvOp::Set(name, value) => {
                    env.insert(name.clone(), value.clone());
                }
                EnvOp::Unset(name) => {
                    env.remove(name);
                }
            }
        }
    }

    fn step(
        env: &mut BTreeMap<String, String>,
        state: &HookState,
        desired: &BTreeMap<String, String>,
    ) -> (Vec<EnvOp>, HookState) {
        let snapshot = env.clone();
        let (ops, next) = diff(|name| snapshot.get(name).cloned(), state, desired);
        apply(env, &ops);
        (ops, next)
    }

    #[test]
    fn entering_moving_and_leaving_restores_previous_values() {
        let mut env = map(&[("GH_CONFIG_DIR", "/user/gh"), ("PATH", "/bin")]);
        let start = env.clone();
        let state = HookState::default();

        // Enter acme: one variable replaces the user's, one is new.
        let acme = map(&[
            ("GH_CONFIG_DIR", "/acme/gh"),
            ("GLAB_CONFIG_DIR", "/acme/glab"),
        ]);
        let (ops, state) = step(&mut env, &state, &acme);
        assert_eq!(ops.len(), 2);
        assert_eq!(env["GH_CONFIG_DIR"], "/acme/gh");
        assert_eq!(
            state.vars["GH_CONFIG_DIR"].prev.as_deref(),
            Some("/user/gh")
        );
        assert_eq!(state.vars["GLAB_CONFIG_DIR"].prev, None);

        // Same directory again: nothing to do.
        let (ops, same) = step(&mut env, &state, &acme);
        assert!(ops.is_empty());
        assert_eq!(same, state);

        // Move to a sibling context: the original value is still remembered.
        let other = map(&[("GH_CONFIG_DIR", "/other/gh")]);
        let (ops, state) = step(&mut env, &state, &other);
        assert_eq!(
            ops,
            [
                EnvOp::Unset("GLAB_CONFIG_DIR".into()),
                EnvOp::Set("GH_CONFIG_DIR".into(), "/other/gh".into())
            ]
        );
        assert_eq!(
            state.vars["GH_CONFIG_DIR"].prev.as_deref(),
            Some("/user/gh")
        );

        // Leave every context: back to where we started.
        let (_, state) = step(&mut env, &state, &BTreeMap::new());
        assert_eq!(env, start);
        assert!(state.vars.is_empty());
    }

    #[test]
    fn a_value_the_user_changed_is_left_alone() {
        let mut env = BTreeMap::new();
        let acme = map(&[("GH_CONFIG_DIR", "/acme/gh")]);
        let (_, state) = step(&mut env, &HookState::default(), &acme);
        env.insert("GH_CONFIG_DIR".into(), "/mine".into());
        let (ops, state) = step(&mut env, &state, &BTreeMap::new());
        assert!(ops.is_empty());
        assert_eq!(env["GH_CONFIG_DIR"], "/mine");
        assert!(state.vars.is_empty());
    }

    #[test]
    fn hook_env_output_round_trips_through_the_state_variable() {
        let mut env = map(&[("CODEX_HOME", "/before")]);
        let acme = map(&[("CODEX_HOME", "/acme/it's")]);
        let snapshot = env.clone();
        let out = hook_env(Shell::Zsh, |n| snapshot.get(n).cloned(), &acme);
        assert!(out.contains(r"export CODEX_HOME='/acme/it'\''s';"), "{out}");
        assert!(out.contains("export __ROAM_STATE="));

        // Feed the state back, as the shell would.
        let (ops, next) = diff(|n| snapshot.get(n).cloned(), &HookState::default(), &acme);
        apply(&mut env, &ops);
        env.insert(STATE_VAR.into(), next.encode());
        let snapshot = env.clone();
        assert_eq!(
            hook_env(Shell::Bash, |n| snapshot.get(n).cloned(), &acme),
            ""
        );
        let out = hook_env(Shell::Fish, |n| snapshot.get(n).cloned(), &BTreeMap::new());
        assert_eq!(out, "set -gx CODEX_HOME '/before';\nset -e __ROAM_STATE;\n");

        // Damaged state is treated as empty, and nothing wanted prints nothing.
        let broken = map(&[(STATE_VAR, "not json")]);
        let out = hook_env(Shell::Zsh, |n| broken.get(n).cloned(), &BTreeMap::new());
        assert_eq!(out, "unset __ROAM_STATE;\n");
        assert_eq!(hook_env(Shell::Zsh, |_| None, &BTreeMap::new()), "");
    }

    #[test]
    fn render_quotes_values_and_drops_unsafe_names() {
        let ops = [
            EnvOp::Set("A".into(), "x y $(rm) `z`".into()),
            EnvOp::Set("B; rm -rf /".into(), "v".into()),
            EnvOp::Unset("C".into()),
        ];
        assert_eq!(
            render(Shell::Bash, &ops),
            "export A='x y $(rm) `z`';\nunset C;\n"
        );
        assert_eq!(
            render(Shell::Fish, &ops),
            "set -gx A 'x y $(rm) `z`';\nset -e C;\n"
        );
        assert_eq!(fish_quote(r"a\'b"), r"'a\\\'b'");
        assert!("tcsh".parse::<Shell>().is_err());
        assert_eq!("fish".parse::<Shell>().unwrap().name(), "fish");
    }

    /// Run the real hook script in a real shell against a fake `roam` that
    /// counts its calls. Skipped when the shell isn't installed.
    fn run_in_shell(shell: Shell, dir: &Path) -> Option<String> {
        let fake = dir.join("fake roam");
        let count = dir.join("count");
        std::fs::write(
            &fake,
            format!(
                "#!/bin/sh\necho \"$*\" >> {count}\necho \"export FAKE_DIR='$PWD';\"\n",
                count = posix_quote(&count.display().to_string())
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::create_dir_all(dir.join("a")).unwrap();
        std::fs::create_dir_all(dir.join("b")).unwrap();
        let hook = script(shell, &fake.display().to_string());
        let body = format!(
            "{hook}\ncd {a}\n_roam_hook\n_roam_hook\necho \"1=$FAKE_DIR\"\n\
             (exit 7)\n_roam_hook\necho \"status=$?\"\n\
             cd {b}\n_roam_hook\necho \"2=$FAKE_DIR\"\n\
             roam use gh\n_roam_hook\n_roam_hook\n",
            a = posix_quote(&dir.join("a").display().to_string()),
            b = posix_quote(&dir.join("b").display().to_string()),
        );
        let flag = if shell == Shell::Zsh { "-f" } else { "--norc" };
        let output = Command::new(shell.name())
            .args([flag, "-c", &body])
            .env_remove(STATE_VAR)
            .env_remove("PROMPT_COMMAND")
            .output()
            .ok()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let calls = std::fs::read_to_string(&count).unwrap();
        // One call per directory, one after `roam use`, plus `use gh` itself.
        assert_eq!(
            calls.lines().collect::<Vec<_>>(),
            [
                format!("hook-env {}", shell.name()),
                format!("hook-env {}", shell.name()),
                "use gh".to_string(),
                format!("hook-env {}", shell.name()),
            ],
            "{shell:?}"
        );
        Some(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    #[test]
    fn hook_scripts_run_once_per_directory_change() {
        for shell in [Shell::Zsh, Shell::Bash] {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path().canonicalize().unwrap();
            let Some(out) = run_in_shell(shell, &dir) else {
                continue;
            };
            let lines: Vec<&str> = out.lines().filter(|l| !l.starts_with("export")).collect();
            assert_eq!(
                lines,
                [
                    format!("1={}", dir.join("a").display()),
                    "status=7".to_string(),
                    format!("2={}", dir.join("b").display()),
                ],
                "{shell:?}: {out}"
            );
        }
    }

    #[test]
    fn fish_script_mentions_the_right_commands() {
        let text = script(Shell::Fish, "roam");
        assert!(text.contains("command 'roam' hook-env fish | source"));
        assert!(text.contains("contains -- \"$argv[1]\" use unuse init adopt"));
        assert!(text.contains("test \"$PWD\" != \"$__ROAM_PWD\""));
    }
}
