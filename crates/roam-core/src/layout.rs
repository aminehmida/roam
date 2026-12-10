//! Where roam's files live on this machine, as explicit paths.
//!
//! Every crate takes a `&Layout` instead of reading `HOME` and `ROAM_HOME`
//! itself, so tests never touch the process environment. `paths` remains
//! for the two environment lookups behind [`Layout::from_env`].

use crate::config::{self, ContextConfig, ControlConfig};
use crate::context::{Context, ContextKind};
use crate::error::{Error, Result};
use crate::paths;
use crate::state::MachineState;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    /// `$HOME`, the root context.
    pub home: PathBuf,
    /// The control folder, `~/.roam` or `$ROAM_HOME`.
    pub control_dir: PathBuf,
}

impl Layout {
    pub fn new(home: impl Into<PathBuf>, control_dir: impl Into<PathBuf>) -> Layout {
        Layout {
            home: home.into(),
            control_dir: control_dir.into(),
        }
    }

    /// From `HOME` and `ROAM_HOME`.
    pub fn from_env() -> Result<Layout> {
        Ok(Layout {
            home: paths::home()?,
            control_dir: paths::control_dir()?,
        })
    }

    /// `<home>` and `<home>/.roam`.
    pub fn under(home: &Path) -> Layout {
        Layout::new(home, home.join(paths::ROAM_DIR))
    }

    pub fn control_config(&self) -> PathBuf {
        self.control_dir.join(paths::CONFIG_FILE)
    }

    /// `~/.roam/adapters/`: the user's adapter files.
    pub fn adapters_dir(&self) -> PathBuf {
        self.control_dir.join("adapters")
    }

    /// `~/.roam/profiles/<tool>/<name>`: a named profile.
    pub fn named_profile(&self, tool: &str, name: &str) -> PathBuf {
        self.control_dir.join("profiles").join(tool).join(name)
    }

    /// `~/.roam/contexts/`: the context registry.
    pub fn contexts_dir(&self) -> PathBuf {
        self.control_dir.join("contexts")
    }

    /// `~/.roam/conflicts/`: conflict copies. Never synced.
    pub fn conflicts_dir(&self) -> PathBuf {
        self.control_dir.join("conflicts")
    }

    /// `~/.roam/local/`: per-machine files. Never synced.
    pub fn local_dir(&self) -> PathBuf {
        self.control_dir.join("local")
    }

    /// `~/.roam/local/machine`: this machine's name, one line.
    pub fn machine_file(&self) -> PathBuf {
        self.local_dir().join("machine")
    }

    /// `~/.roam/local/gitconfig`: the git config file roam generates.
    pub fn managed_gitconfig(&self) -> PathBuf {
        self.local_dir().join("gitconfig")
    }

    /// `~/.roam/local/daemon.sock`: the daemon's Unix socket.
    pub fn socket(&self) -> PathBuf {
        self.local_dir().join("daemon.sock")
    }

    /// `~/.roam/local/daemon.log`.
    pub fn daemon_log(&self) -> PathBuf {
        self.local_dir().join("daemon.log")
    }

    pub fn machine_state_file(&self, machine: &str) -> PathBuf {
        self.control_dir
            .join("machines")
            .join(format!("{machine}.json"))
    }

    /// The control config; a missing file is the default config.
    pub fn load_control(&self) -> Result<ControlConfig> {
        Ok(config::load(&self.control_config())?.unwrap_or_default())
    }

    pub fn save_control(&self, control: &ControlConfig) -> Result<()> {
        config::save(&self.control_config(), control)
    }

    /// This machine's name, or `None` before `roam setup`.
    pub fn machine_name(&self) -> Result<Option<String>> {
        let path = self.machine_file();
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                let name = text.trim();
                Ok((!name.is_empty()).then(|| name.to_string()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(Error::io(path, e)),
        }
    }

    /// Like [`Layout::machine_name`], but an unset name is an error.
    pub fn require_machine_name(&self) -> Result<String> {
        self.machine_name()?.ok_or(Error::MachineNameUnset)
    }

    pub fn set_machine_name(&self, name: &str) -> Result<()> {
        validate_machine_name(name)?;
        config::write_atomic(&self.machine_file(), format!("{name}\n").as_bytes())
    }

    pub fn load_machine_state(&self, machine: &str) -> Result<Option<MachineState>> {
        MachineState::load_from(&self.machine_state_file(machine))
    }

    pub fn save_machine_state(&self, state: &MachineState) -> Result<()> {
        state.save_to(&self.machine_state_file(&state.machine))
    }

    /// The contexts at or above `dir`, nearest first, without the root
    /// context. `dir` must be absolute.
    pub fn contexts_above(&self, dir: &Path) -> Result<Vec<Context>> {
        let mut out = Vec::new();
        for ancestor in dir.ancestors() {
            if ancestor == self.home {
                break;
            }
            if let Some(ctx) = Context::load(ancestor)? {
                out.push(ctx);
            }
        }
        Ok(out)
    }

    /// The full chain for `dir`, nearest first, ending with the root
    /// context when `dir` is at or under `home`.
    pub fn chain(&self, dir: &Path) -> Result<Vec<Context>> {
        let mut out = self.contexts_above(dir)?;
        if dir.starts_with(&self.home) {
            out.push(self.root_context()?);
        }
        Ok(out)
    }

    /// The root context (`$HOME`). Its tools are the control config's
    /// `[defaults]`; `~/.roam/roam.toml` is never read as a context file.
    pub fn root_context(&self) -> Result<Context> {
        let control = self.load_control()?;
        Ok(Context {
            root: self.home.clone(),
            kind: ContextKind::Root,
            config: ContextConfig {
                machines: control.machines.keys().cloned().collect(),
                exclude: Vec::new(),
                tools: control.defaults,
            },
        })
    }

    /// The sync root of `dir`: the outermost non-root context at or above
    /// it. It is one transport folder; nested contexts travel with it.
    pub fn sync_root(&self, dir: &Path) -> Result<Option<Context>> {
        Ok(self.contexts_above(dir)?.pop())
    }
}

/// A machine name is used as a file name and as a TOML key.
pub fn validate_machine_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if ok {
        Ok(())
    } else {
        Err(Error::InvalidMachineName(name.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ToolDecl;

    #[test]
    fn chain_sync_root_and_machine_name() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let layout = Layout::under(&home);
        let mut control = ControlConfig::default();
        control.defaults.insert("gh".into(), ToolDecl::default());
        layout.save_control(&control).unwrap();

        let acme = home.join("src/acme");
        let api = acme.join("api");
        std::fs::create_dir_all(api.join(".git")).unwrap();
        config::save(&paths::context_config(&acme), &ContextConfig::default()).unwrap();
        config::save(&paths::context_config(&api), &ContextConfig::default()).unwrap();

        let kinds: Vec<_> = layout
            .chain(&api.join("src"))
            .unwrap()
            .iter()
            .map(|c| c.kind)
            .collect();
        assert_eq!(
            kinds,
            [ContextKind::Repo, ContextKind::Workspace, ContextKind::Root]
        );
        assert_eq!(layout.sync_root(&api).unwrap().unwrap().root, acme);
        assert_eq!(layout.sync_root(&home.join("src")).unwrap(), None);
        // The control file is not a context file.
        assert_eq!(layout.chain(&home).unwrap().len(), 1);

        assert_eq!(layout.machine_name().unwrap(), None);
        assert!(layout.set_machine_name("../x").is_err());
        layout.set_machine_name("laptop").unwrap();
        assert_eq!(layout.require_machine_name().unwrap(), "laptop");
    }
}
