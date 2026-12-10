//! [`Platform`] for macOS: launchd, IOKit, `pmset`, `osascript` and
//! `security`, with every program run through a [`CommandRunner`].

use crate::notifier::{self, Notifier, Permission};
use crate::runner::{Cmd, CommandRunner, Output, SystemRunner, expect_success};
use crate::{keychain, launchd, login, notify, plist, pmset};
use roam_core::platform::{Battery, Platform, PowerEvent, ServiceStatus};
use roam_core::{Error, Layout, Result};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// How often and how long to look for a booted-out service to be gone
/// before loading it again.
const UNLOAD_POLL: Duration = Duration::from_millis(200);
const UNLOAD_POLLS: u32 = 25;

#[cfg(unix)]
fn current_uid() -> u32 {
    unsafe extern "C" {
        // <unistd.h>: cannot fail and touches no memory.
        safe fn getuid() -> u32;
    }
    getuid()
}

#[cfg(not(unix))]
fn current_uid() -> u32 {
    0
}

pub struct MacOs {
    runner: Arc<dyn CommandRunner>,
    home: PathBuf,
    uid: u32,
    agents_dir: PathBuf,
    system_agent_dirs: Vec<PathBuf>,
    app_dirs: Vec<PathBuf>,
    ssh_session: bool,
    query_login_items: bool,
    service_env: BTreeMap<String, String>,
    notifier: Option<Notifier>,
}

impl MacOs {
    /// For the user who owns `layout.home`: agents in
    /// `<home>/Library/LaunchAgents`, the current uid, the real programs.
    /// When the control folder is not `<home>/.roam`, the service gets
    /// `ROAM_HOME` so the daemon finds it.
    pub fn new(layout: &Layout) -> MacOs {
        let home = layout.home.clone();
        let mut service_env = BTreeMap::new();
        if layout.control_dir != Layout::under(&home).control_dir
            && let Some(dir) = layout.control_dir.to_str()
        {
            service_env.insert("ROAM_HOME".to_string(), dir.to_string());
        }
        MacOs {
            runner: Arc::new(SystemRunner),
            uid: current_uid(),
            agents_dir: home.join("Library/LaunchAgents"),
            system_agent_dirs: vec![
                PathBuf::from("/Library/LaunchAgents"),
                PathBuf::from("/Library/LaunchDaemons"),
            ],
            app_dirs: vec![PathBuf::from("/Applications"), home.join("Applications")],
            ssh_session: false,
            query_login_items: true,
            service_env,
            notifier: Notifier::for_home(&home),
            home,
        }
    }

    /// The app that posts notifications (default `~/Applications/roam.app`
    /// when this build carries it); `None` means `osascript` only.
    pub fn with_notifier(mut self, notifier: Option<Notifier>) -> MacOs {
        self.notifier = notifier;
        self
    }

    /// Write and sign roam.app unless this build's is already there.
    fn ensure_notifier(&self, n: &Notifier) -> Result<()> {
        if n.is_current() {
            return Ok(());
        }
        let wrote = n.write().and_then(|()| n.write_stamp());
        wrote.map_err(|e| crate::other(format!("cannot write {}: {e}", n.app.display())))?;
        self.run_ok(&n.sign_cmd())?;
        // Only helps macOS show the name and icon early.
        let _ = self.run(&n.register_cmd());
        Ok(())
    }

    /// roam.app's permission, once it is installed.
    fn notifier_permission(&self, n: &Notifier) -> Result<Permission> {
        let out = self.run_ok(&n.status_cmd())?;
        Ok(notifier::parse_status(&out.stdout))
    }

    /// Run programs through `runner` instead of for real.
    pub fn with_runner(mut self, runner: Arc<dyn CommandRunner>) -> MacOs {
        self.runner = runner;
        self
    }

    /// The user id in launchd's `gui/<uid>` domain.
    pub fn with_uid(mut self, uid: u32) -> MacOs {
        self.uid = uid;
        self
    }

    /// Where the user's agents live (default `~/Library/LaunchAgents`).
    pub fn with_launch_agents_dir(mut self, dir: impl Into<PathBuf>) -> MacOs {
        self.agents_dir = dir.into();
        self
    }

    /// The machine-wide job folders [`Platform::starts_at_login`] also
    /// reads (default `/Library/LaunchAgents` and `/Library/LaunchDaemons`).
    pub fn with_system_agent_dirs(mut self, dirs: Vec<PathBuf>) -> MacOs {
        self.system_agent_dirs = dirs;
        self
    }

    /// Where apps are installed (default `/Applications`, `~/Applications`).
    pub fn with_app_dirs(mut self, dirs: Vec<PathBuf>) -> MacOs {
        self.app_dirs = dirs;
        self
    }

    /// Pass the value of `SSH_CONNECTION`. The keychain is only checked in
    /// SSH sessions (see [`Platform::credential_store_locked`]).
    pub fn with_ssh_connection(mut self, ssh_connection: Option<&str>) -> MacOs {
        self.ssh_session = keychain::in_ssh_session(ssh_connection);
        self
    }

    /// Whether [`Platform::starts_at_login`] may ask System Events for the
    /// login items (default yes). macOS can show a permission dialog the
    /// first time.
    pub fn with_login_item_query(mut self, allowed: bool) -> MacOs {
        self.query_login_items = allowed;
        self
    }

    /// An environment variable for the service, for example a `PATH` that
    /// includes Homebrew: launchd agents start with `/usr/bin:/bin:/usr/sbin:/sbin`.
    pub fn with_service_env(mut self, key: &str, value: &str) -> MacOs {
        self.service_env.insert(key.to_string(), value.to_string());
        self
    }

    pub fn in_ssh_session(&self) -> bool {
        self.ssh_session
    }

    pub fn launch_agents_dir(&self) -> &Path {
        &self.agents_dir
    }

    /// The plist file of the service `label`.
    pub fn service_plist(&self, label: &str) -> PathBuf {
        launchd::plist_path(&self.agents_dir, label)
    }

    /// Whether the login keychain is locked, checked in any kind of
    /// session. In a GUI session macOS may show an unlock dialog.
    pub fn keychain_locked(&self) -> Result<bool> {
        let cmd = keychain::info_cmd(&keychain::login_keychain(&self.home))?;
        let out = self.runner.run(&cmd)?;
        keychain::parse_locked(&cmd, &out)
    }

    /// The command that unlocks the login keychain. It asks for the
    /// password, so the CLI runs it with the terminal attached.
    pub fn unlock_keychain_command(&self) -> Result<Cmd> {
        keychain::unlock_cmd(&keychain::login_keychain(&self.home))
    }

    fn run(&self, cmd: &Cmd) -> Result<Output> {
        self.runner.run(cmd)
    }

    fn run_ok(&self, cmd: &Cmd) -> Result<Output> {
        let out = self.run(cmd)?;
        expect_success(cmd, &out)?;
        Ok(out)
    }

    /// `launchctl print` output when the service is loaded.
    fn loaded(&self, label: &str) -> Result<Option<launchd::PrintInfo>> {
        let out = self.run(&launchd::print_cmd(self.uid, label))?;
        Ok(out.success().then(|| launchd::parse_print(&out.stdout)))
    }

    /// Whether the user disabled `label` with `launchctl disable`.
    /// Unknown counts as not disabled.
    fn disabled(&self, label: &str) -> bool {
        self.run(&launchd::print_disabled_cmd(self.uid))
            .ok()
            .filter(Output::success)
            .and_then(|out| launchd::parse_disabled(&out.stdout, label))
            .unwrap_or(false)
    }

    /// Stop and unload a loaded service, then wait until launchd has let
    /// go of it (bootout returns before the process is gone).
    fn bootout(&self, label: &str) -> Result<()> {
        let cmd = launchd::bootout_cmd(self.uid, label);
        let out = self.run(&cmd)?;
        for attempt in 0..UNLOAD_POLLS {
            if self.loaded(label)?.is_none() {
                return Ok(());
            }
            if attempt == 0 {
                // Still loaded: a failed bootout is the reason to report.
                expect_success(&cmd, &out)?;
            }
            std::thread::sleep(UNLOAD_POLL);
        }
        Err(crate::other(format!(
            "the service {label} did not stop after `{}`",
            cmd.display()
        )))
    }

    /// The agents in one folder, with `None` for files that cannot be read
    /// as XML plists.
    fn agents_in(dir: &Path) -> Vec<(String, Option<login::Agent>)> {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut paths: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|ext| ext == "plist"))
            .collect();
        paths.sort();
        paths
            .into_iter()
            .map(|path| {
                let stem = path
                    .file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                let agent = std::fs::read_to_string(&path)
                    .ok()
                    .and_then(|text| plist::parse(&text))
                    .map(|value| login::Agent::from_plist(&value, &stem));
                (stem, agent)
            })
            .collect()
    }
}

impl Platform for MacOs {
    fn notify(&self, title: &str, body: &str) -> Result<()> {
        if let Some(n) = &self.notifier {
            let posted = self
                .ensure_notifier(n)
                .and_then(|()| self.run(&n.post_cmd(title, body)));
            match posted {
                Ok(out) if out.success() => return Ok(()),
                // The user turned roam's notifications off: respect that
                // rather than post as Script Editor.
                Ok(out) if out.code == Some(notifier::EXIT_NOT_ALLOWED) => return Ok(()),
                // Anything else: the old way, so the message is not lost.
                _ => {}
            }
        }
        self.run_ok(&notify::notify_cmd(title, body)).map(|_| ())
    }

    fn setup_notifications(&self) -> Result<Option<String>> {
        let Some(n) = &self.notifier else {
            return Ok(None);
        };
        self.ensure_notifier(n)?;
        let settings = "System Settings › Notifications › roam";
        Ok(match self.notifier_permission(n)? {
            Permission::Allowed => None,
            Permission::NotAsked => {
                self.run_ok(&n.open_cmd())?;
                Some(format!(
                    "macOS asks whether roam may send notifications: choose Allow \
                     (later: {settings})"
                ))
            }
            Permission::Denied => Some(format!(
                "notifications from roam are off: turn them on in {settings}"
            )),
            Permission::Other(status) => Some(format!(
                "notification permission for roam is {status:?}: see {settings}"
            )),
        })
    }

    #[cfg(target_os = "macos")]
    fn run_power_events(&self, handler: Box<dyn Fn(PowerEvent) + Send>) -> Result<()> {
        crate::power::run(handler)
    }

    #[cfg(not(target_os = "macos"))]
    fn run_power_events(&self, _handler: Box<dyn Fn(PowerEvent) + Send>) -> Result<()> {
        Err(crate::other("IOKit power events need macOS"))
    }

    fn battery(&self) -> Result<Option<Battery>> {
        let out = self.run_ok(&pmset::battery_cmd())?;
        Ok(pmset::parse_battery(&out.stdout))
    }

    fn idle_sleep_minutes(&self) -> Result<Option<u32>> {
        let out = self.run_ok(&pmset::settings_cmd())?;
        if let Some(minutes) = pmset::parse_ac_idle_sleep(&out.stdout) {
            return Ok(Some(minutes));
        }
        // No per-source list: the live settings are right when on AC.
        let on_ac = self.battery()?.is_none_or(|b| b.on_ac);
        if !on_ac {
            return Ok(None);
        }
        let out = self.run_ok(&pmset::live_settings_cmd())?;
        Ok(pmset::parse_live_idle_sleep(&out.stdout))
    }

    /// The login keychain, in an SSH session only: after a GUI login it is
    /// unlocked, and asking there could show a dialog.
    fn credential_store_locked(&self) -> Result<bool> {
        if !self.ssh_session {
            return Ok(false);
        }
        self.keychain_locked()
    }

    fn service_status(&self, label: &str) -> Result<ServiceStatus> {
        launchd::validate_label(label)?;
        let path = self.service_plist(label);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => Some(text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(Error::io(path, e)),
        };
        let installed = text.is_some();
        let running = self.loaded(label)?.is_some_and(|info| info.running());
        let starts_at_login = text
            .and_then(|text| plist::parse(&text))
            .map(|value| login::Agent::from_plist(&value, label))
            .is_some_and(|agent| agent.starts_at_load && !agent.disabled)
            && !self.disabled(label);
        Ok(ServiceStatus {
            installed,
            running,
            starts_at_login,
        })
    }

    /// Writes the plist and (re)loads the agent, which starts it. Safe to
    /// repeat, for example after an upgrade moved the executable.
    fn install_service(&self, label: &str, exe: &Path, log: &Path) -> Result<()> {
        let mut spec = launchd::ServiceSpec::daemon(label, exe, log)?;
        spec.env = self.service_env.clone();
        let path = self.service_plist(label);
        let bootstrap = launchd::bootstrap_cmd(self.uid, &path)?;
        // launchd does not create the folder of the log file.
        if let Some(parent) = log.parent() {
            std::fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
        }
        // launchd refuses plists that others can write.
        roam_core::config::write_atomic_mode(
            &path,
            launchd::plist_xml(&spec).as_bytes(),
            Some(0o644),
        )?;
        if self.loaded(label)?.is_some() {
            self.bootout(label)?;
        }
        // Best effort: only matters after an earlier `launchctl disable`.
        let _ = self.run(&launchd::enable_cmd(self.uid, label));
        self.run_ok(&bootstrap).map(|_| ())
    }

    /// Stops and unloads the agent and removes its plist. Not an error
    /// when it was not installed.
    fn uninstall_service(&self, label: &str) -> Result<()> {
        launchd::validate_label(label)?;
        if self.loaded(label)?.is_some() {
            self.bootout(label)?;
        }
        let path = self.service_plist(label);
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(Error::io(path, e)),
        }
    }

    /// See [`crate::login`] for what is checked. `Some(true)` needs
    /// evidence, `Some(false)` means nothing that could start `program`
    /// was found, `None` means something was found that cannot be read.
    fn starts_at_login(&self, program: &str) -> Result<Option<bool>> {
        if program.is_empty() {
            return Ok(None);
        }
        let mut unsure = false;
        let user_dir = std::iter::once((&self.agents_dir, true));
        let system_dirs = self.system_agent_dirs.iter().map(|dir| (dir, false));
        for (dir, user) in user_dir.chain(system_dirs) {
            for (stem, agent) in Self::agents_in(dir) {
                let Some(agent) = agent else {
                    // A binary or broken plist that looks like the program's.
                    unsure |= stem.to_lowercase().contains(&program.to_lowercase());
                    continue;
                };
                if agent.runs(program)
                    && agent.starts_at_load
                    && !agent.disabled
                    && !(user && self.disabled(&agent.label))
                {
                    return Ok(Some(true));
                }
            }
        }
        if let Some(app) = login::find_app(&self.app_dirs, program) {
            // The app's own switch, when it has one (Syncthing.app does).
            let own = login::bundle_id(&app).and_then(|id| {
                login::APP_LOGIN_KEYS.iter().find_map(|key| {
                    let out = self.run(&login::app_default_cmd(&id, key)).ok()?;
                    out.success()
                        .then(|| login::parse_default_bool(&out.stdout))
                        .flatten()
                })
            });
            if own == Some(true) {
                return Ok(Some(true));
            }
            if self.query_login_items
                && let Ok(out) = self.run(&login::login_items_cmd())
                && out.success()
                && login::is_login_item(&login::parse_login_items(&out.stdout), program)
            {
                return Ok(Some(true));
            }
            // Switched off in the app and not a listed login item: no.
            // Otherwise the app may start itself through SMAppService,
            // which cannot be read from here.
            return Ok(if own == Some(false) {
                Some(false)
            } else {
                None
            });
        }
        Ok(if unsure { None } else { Some(false) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeRunner;
    use crate::plist::tests::HOMEBREW_SYNCTHING;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const LABEL: &str = "dev.roam.daemon";

    fn ok(stdout: &str) -> Result<Output> {
        Ok(Output {
            code: Some(0),
            stdout: stdout.to_string(),
            stderr: String::new(),
        })
    }

    fn fail(code: i32, stderr: &str) -> Result<Output> {
        Ok(Output {
            code: Some(code),
            stdout: String::new(),
            stderr: stderr.to_string(),
        })
    }

    fn not_loaded() -> Result<Output> {
        fail(
            113,
            "Could not find service \"dev.roam.daemon\" in domain for user gui: 501",
        )
    }

    struct Fixture {
        _tmp: tempfile::TempDir,
        home: PathBuf,
        runner: Arc<FakeRunner>,
        mac: MacOs,
    }

    /// A `MacOs` that only sees a temp home and a scripted runner.
    fn fixture(respond: impl Fn(&Cmd) -> Result<Output> + Send + Sync + 'static) -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let runner = Arc::new(FakeRunner::new(respond));
        let mac = MacOs::new(&Layout::under(&home))
            .with_runner(runner.clone())
            .with_uid(501)
            .with_system_agent_dirs(vec![home.join("SystemAgents")])
            .with_app_dirs(vec![home.join("Applications")])
            .with_notifier(None);
        Fixture {
            _tmp: tmp,
            home,
            runner,
            mac,
        }
    }

    #[test]
    fn defaults_come_from_the_layout() {
        let layout = Layout::new("/Users/me", "/Volumes/x/roam");
        let mac = MacOs::new(&layout);
        assert_eq!(
            mac.launch_agents_dir(),
            Path::new("/Users/me/Library/LaunchAgents")
        );
        assert_eq!(
            mac.service_plist(LABEL),
            Path::new("/Users/me/Library/LaunchAgents/dev.roam.daemon.plist")
        );
        assert_eq!(mac.service_env["ROAM_HOME"], "/Volumes/x/roam");
        assert!(
            MacOs::new(&Layout::under(Path::new("/Users/me")))
                .service_env
                .is_empty()
        );
        assert!(!mac.in_ssh_session());
        assert_eq!(
            mac.unlock_keychain_command().unwrap().display(),
            "/usr/bin/security unlock-keychain /Users/me/Library/Keychains/login.keychain-db"
        );
    }

    #[test]
    fn install_writes_the_plist_and_bootstraps() {
        let f = fixture(|cmd| match cmd.args[0].as_str() {
            "print" => not_loaded(),
            _ => ok(""),
        });
        let mac = f
            .mac
            .with_service_env("PATH", "/opt/homebrew/bin:/usr/bin:/bin");
        let log = f.home.join(".roam/local/daemon.log");
        mac.install_service(LABEL, Path::new("/opt/homebrew/bin/roam"), &log)
            .unwrap();

        let plist_path = f.home.join("Library/LaunchAgents/dev.roam.daemon.plist");
        let value = plist::parse(&std::fs::read_to_string(&plist_path).unwrap()).unwrap();
        let args = value
            .get("ProgramArguments")
            .and_then(plist::Value::as_array)
            .unwrap();
        assert_eq!(args[0].as_str(), Some("/opt/homebrew/bin/roam"));
        assert_eq!(args[1].as_str(), Some("daemon"));
        assert_eq!(
            value
                .get("StandardErrorPath")
                .and_then(plist::Value::as_str),
            log.to_str()
        );
        assert_eq!(
            value
                .get("EnvironmentVariables")
                .and_then(|e| e.get("PATH"))
                .and_then(plist::Value::as_str),
            Some("/opt/homebrew/bin:/usr/bin:/bin")
        );
        assert!(log.parent().unwrap().is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&plist_path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o644);
        }
        assert_eq!(
            f.runner.lines(),
            [
                "/bin/launchctl print gui/501/dev.roam.daemon".to_string(),
                "/bin/launchctl enable gui/501/dev.roam.daemon".to_string(),
                format!("/bin/launchctl bootstrap gui/501 {}", plist_path.display()),
            ]
        );
    }

    #[test]
    fn reinstall_boots_out_first_and_waits_for_it() {
        let prints = AtomicUsize::new(0);
        let f = fixture(move |cmd| match cmd.args[0].as_str() {
            // Loaded before the bootout and once more right after it.
            "print" if prints.fetch_add(1, Ordering::SeqCst) < 2 => {
                ok("x = {\n\tstate = running\n}\n")
            }
            "print" => not_loaded(),
            _ => ok(""),
        });
        f.mac
            .install_service(
                LABEL,
                Path::new("/bin/roam"),
                &f.home.join("log/daemon.log"),
            )
            .unwrap();
        let verbs: Vec<String> = f.runner.calls().iter().map(|c| c.args[0].clone()).collect();
        assert_eq!(
            verbs,
            ["print", "bootout", "print", "print", "enable", "bootstrap"]
        );
    }

    #[test]
    fn install_reports_launchctl_failures() {
        let f = fixture(|cmd| match cmd.args[0].as_str() {
            "print" => not_loaded(),
            "bootstrap" => fail(5, "Bootstrap failed: 5: Input/output error"),
            _ => ok(""),
        });
        let err = f
            .mac
            .install_service(LABEL, Path::new("/bin/roam"), &f.home.join("daemon.log"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("bootstrap gui/501"), "{err}");
        assert!(err.contains("Bootstrap failed: 5"), "{err}");

        // Bad input never reaches launchctl or the disk.
        let before = f.runner.calls().len();
        assert!(
            f.mac
                .install_service("../x", Path::new("/bin/roam"), Path::new("/l"))
                .is_err()
        );
        assert!(
            f.mac
                .install_service(LABEL, Path::new("roam"), Path::new("/l"))
                .is_err()
        );
        assert_eq!(f.runner.calls().len(), before);
        assert!(!f.home.join("Library/x.plist").exists());
    }

    #[test]
    fn uninstall_boots_out_and_removes_the_plist() {
        let booted_out = AtomicUsize::new(0);
        let f = fixture(move |cmd| match cmd.args[0].as_str() {
            "bootout" => {
                booted_out.store(1, Ordering::SeqCst);
                ok("")
            }
            "print" if booted_out.load(Ordering::SeqCst) == 0 => ok("x = {\n\tpid = 7\n}\n"),
            _ => not_loaded(),
        });
        let plist_path = f.mac.service_plist(LABEL);
        std::fs::create_dir_all(plist_path.parent().unwrap()).unwrap();
        std::fs::write(&plist_path, "x").unwrap();
        f.mac.uninstall_service(LABEL).unwrap();
        assert!(!plist_path.exists());
        assert_eq!(
            f.runner.lines(),
            [
                "/bin/launchctl print gui/501/dev.roam.daemon",
                "/bin/launchctl bootout gui/501/dev.roam.daemon",
                "/bin/launchctl print gui/501/dev.roam.daemon",
            ]
        );
        // Again, with nothing installed: fine, and no bootout.
        f.mac.uninstall_service(LABEL).unwrap();
        assert_eq!(f.runner.calls().len(), 4);
    }

    #[test]
    fn uninstall_keeps_the_plist_when_bootout_fails() {
        let f = fixture(|cmd| match cmd.args[0].as_str() {
            "print" => ok("x = {\n\tstate = running\n}\n"),
            _ => fail(1, "Boot-out failed: 1: Operation not permitted"),
        });
        let plist_path = f.mac.service_plist(LABEL);
        std::fs::create_dir_all(plist_path.parent().unwrap()).unwrap();
        std::fs::write(&plist_path, "x").unwrap();
        let err = f.mac.uninstall_service(LABEL).unwrap_err().to_string();
        assert!(err.contains("Operation not permitted"), "{err}");
        assert!(plist_path.exists());
    }

    #[test]
    fn service_status_combines_plist_and_launchctl() {
        let f = fixture(|cmd| match cmd.args[0].as_str() {
            "print" => ok("x = {\n\tstate = running\n\tpid = 42\n}\n"),
            "print-disabled" => ok("\tdisabled services = {\n\t\t\"other\" => disabled\n\t}\n"),
            _ => fail(1, "unexpected"),
        });
        let status = |mac: &MacOs| mac.service_status(LABEL).unwrap();
        // Loaded by hand from somewhere else: running, but not installed.
        assert_eq!(
            status(&f.mac),
            ServiceStatus {
                installed: false,
                running: true,
                starts_at_login: false
            }
        );
        let spec =
            launchd::ServiceSpec::daemon(LABEL, Path::new("/bin/roam"), Path::new("/l")).unwrap();
        let plist_path = f.mac.service_plist(LABEL);
        std::fs::create_dir_all(plist_path.parent().unwrap()).unwrap();
        std::fs::write(&plist_path, launchd::plist_xml(&spec)).unwrap();
        assert_eq!(
            status(&f.mac),
            ServiceStatus {
                installed: true,
                running: true,
                starts_at_login: true
            }
        );

        // Installed, stopped and disabled by the user.
        let stopped = Arc::new(FakeRunner::new(|cmd| match cmd.args[0].as_str() {
            "print" => ok("x = {\n\tstate = not running\n}\n"),
            _ => ok("\t\t\"dev.roam.daemon\" => disabled\n"),
        }));
        let mac = f.mac.with_runner(stopped);
        assert_eq!(
            status(&mac),
            ServiceStatus {
                installed: true,
                running: false,
                starts_at_login: false
            }
        );
    }

    #[test]
    fn battery_and_idle_sleep() {
        let f = fixture(|cmd| match cmd.display().as_str() {
            "/usr/bin/pmset -g batt" => ok(
                "Now drawing from 'AC Power'\n -InternalBattery-0 (id=1)\t80%; charging; 0:30 remaining present: true\n",
            ),
            "/usr/bin/pmset -g custom" => {
                ok("Battery Power:\n sleep                1\nAC Power:\n sleep                0\n")
            }
            other => fail(1, other),
        });
        assert_eq!(
            f.mac.battery().unwrap(),
            Some(Battery {
                percent: 80,
                on_ac: true
            })
        );
        assert_eq!(f.mac.idle_sleep_minutes().unwrap(), Some(0));

        // Without a per-source list, the live value counts only on AC.
        let on_battery = fixture(|cmd| match cmd.display().as_str() {
            "/usr/bin/pmset -g batt" => ok(
                "Now drawing from 'Battery Power'\n -InternalBattery-0 (id=1)\t80%; discharging present: true\n",
            ),
            "/usr/bin/pmset -g custom" => ok(""),
            _ => ok(" sleep                1\n"),
        });
        assert_eq!(on_battery.mac.idle_sleep_minutes().unwrap(), None);
        let desktop = fixture(|cmd| match cmd.display().as_str() {
            "/usr/bin/pmset -g batt" => ok("Now drawing from 'AC Power'\n"),
            "/usr/bin/pmset -g custom" => ok(""),
            _ => ok(" sleep                10 (sleep prevented by powerd)\n"),
        });
        assert_eq!(desktop.mac.battery().unwrap(), None);
        assert_eq!(desktop.mac.idle_sleep_minutes().unwrap(), Some(10));

        let broken = fixture(|_| fail(1, "pmset: boom"));
        assert!(broken.mac.battery().is_err());
    }

    #[test]
    fn notify_runs_osascript_with_an_escaped_script() {
        let f = fixture(|_| ok(""));
        f.mac.notify("roam", "say \"hi\"").unwrap();
        let calls = f.runner.calls();
        assert_eq!(calls[0].program, "/usr/bin/osascript");
        assert_eq!(
            calls[0].args[1],
            r#"display notification "say \"hi\"" with title "roam""#
        );
        let denied = fixture(|_| fail(1, "execution error: Not authorized"));
        assert!(denied.mac.notify("a", "b").is_err());
    }

    /// A fixture with roam.app: `codesign` leaves a signature behind, and
    /// roam-notify answers `post` (its exit code) and `status`.
    fn with_app(post: i32, status: &'static str) -> Fixture {
        let f = fixture(move |cmd| {
            if cmd.program == notifier::CODESIGN {
                let app = Path::new(cmd.args.last().unwrap());
                let sig = app.join("Contents/_CodeSignature");
                std::fs::create_dir_all(&sig).unwrap();
                std::fs::write(sig.join("CodeResources"), "").unwrap();
                return ok("");
            }
            if cmd.program.ends_with("/roam-notify") {
                return match cmd.args.first().map(String::as_str) {
                    Some("--status") => ok(status),
                    _ if post == 0 => ok(""),
                    _ => fail(post, "roam-notify: no"),
                };
            }
            ok("")
        });
        let n = Notifier::new(&f.home, b"exe", "0.1.0");
        Fixture {
            mac: f.mac.with_notifier(Some(n)),
            ..f
        }
    }

    fn programs(f: &Fixture) -> Vec<String> {
        f.runner
            .calls()
            .iter()
            .map(|c| c.program.rsplit('/').next().unwrap().to_string())
            .collect()
    }

    #[test]
    fn notifications_go_through_roam_app() {
        let f = with_app(0, "authorized");
        f.mac.notify("roam", "1 conflict").unwrap();
        // Installed and signed first, then posted; no Script Editor.
        assert_eq!(programs(&f), ["codesign", "lsregister", "roam-notify"]);
        let app = f.home.join("Applications/roam.app");
        assert!(app.join("Contents/MacOS/roam-notify").is_file());
        assert_eq!(
            f.runner.calls()[2].args,
            ["roam".to_string(), "1 conflict".to_string()]
        );
        // Installed once.
        f.mac.notify("roam", "again").unwrap();
        assert_eq!(programs(&f).len(), 4);

        // The user turned roam's notifications off: nothing else is tried.
        let off = with_app(notifier::EXIT_NOT_ALLOWED, "denied");
        off.mac.notify("roam", "x").unwrap();
        assert!(!programs(&off).contains(&"osascript".to_string()));

        // Any other failure: osascript, so the message is not lost.
        let broken = with_app(1, "authorized");
        broken.mac.notify("roam", "x").unwrap();
        assert_eq!(programs(&broken).last().unwrap(), "osascript");
    }

    #[test]
    fn setup_asks_for_notification_permission_once() {
        let f = with_app(0, "not-determined");
        let note = f.mac.setup_notifications().unwrap().unwrap();
        assert!(note.contains("choose Allow"), "{note}");
        assert_eq!(programs(&f).last().unwrap(), "open");

        let allowed = with_app(0, "authorized");
        assert_eq!(allowed.mac.setup_notifications().unwrap(), None);
        assert!(!programs(&allowed).contains(&"open".to_string()));

        let denied = with_app(0, "denied");
        let note = denied.mac.setup_notifications().unwrap().unwrap();
        assert!(
            note.contains("System Settings › Notifications › roam"),
            "{note}"
        );
        assert!(!programs(&denied).contains(&"open".to_string()));

        // A build without the app has nothing to set up.
        assert_eq!(fixture(|_| ok("")).mac.setup_notifications().unwrap(), None);
    }

    #[test]
    fn keychain_is_only_checked_in_ssh_sessions() {
        let f = fixture(|_| {
            fail(
                36,
                "security: SecKeychainCopySettings: User interaction is not allowed.",
            )
        });
        assert!(!f.mac.credential_store_locked().unwrap());
        assert!(f.runner.calls().is_empty());

        let mac = f
            .mac
            .with_ssh_connection(Some("10.0.0.2 50000 10.0.0.3 22"));
        assert!(mac.in_ssh_session());
        assert!(mac.credential_store_locked().unwrap());
        assert_eq!(
            f.runner.lines(),
            [format!(
                "/usr/bin/security show-keychain-info {}/Library/Keychains/login.keychain-db",
                f.home.display()
            )]
        );
        let unlocked = mac.with_runner(Arc::new(FakeRunner::new(|_| ok(""))));
        assert!(!unlocked.credential_store_locked().unwrap());
    }

    fn write(path: PathBuf, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn starts_at_login_from_launch_agents() {
        let f = fixture(|cmd| match cmd.args[0].as_str() {
            "print-disabled" => ok(""),
            _ => fail(1, "unexpected"),
        });
        // Nothing anywhere.
        assert_eq!(f.mac.starts_at_login("syncthing").unwrap(), Some(false));
        assert_eq!(f.mac.starts_at_login("").unwrap(), None);

        let agents = f.home.join("Library/LaunchAgents");
        write(
            agents.join("com.example.other.plist"),
            "<plist><dict><key>RunAtLoad</key><true/></dict></plist>",
        );
        write(agents.join("notes.txt"), "syncthing");
        assert_eq!(f.mac.starts_at_login("syncthing").unwrap(), Some(false));

        write(
            agents.join("homebrew.mxcl.syncthing.plist"),
            HOMEBREW_SYNCTHING,
        );
        assert_eq!(f.mac.starts_at_login("syncthing").unwrap(), Some(true));
        assert_eq!(f.mac.starts_at_login("Syncthing").unwrap(), Some(true));
        assert_eq!(f.mac.starts_at_login("mise").unwrap(), Some(false));
        // Only launchctl print-disabled was asked, never System Events.
        assert!(
            f.runner
                .calls()
                .iter()
                .all(|c| c.args[0] == "print-disabled")
        );
    }

    #[test]
    fn starts_at_login_respects_disabled_and_system_folders() {
        let f = fixture(|cmd| match cmd.args[0].as_str() {
            "print-disabled" => ok("\t\t\"homebrew.mxcl.syncthing\" => disabled\n"),
            _ => fail(1, "unexpected"),
        });
        let agents = f.home.join("Library/LaunchAgents");
        write(
            agents.join("homebrew.mxcl.syncthing.plist"),
            HOMEBREW_SYNCTHING,
        );
        assert_eq!(f.mac.starts_at_login("syncthing").unwrap(), Some(false));

        // A machine-wide job is not affected by the user's disabled list.
        write(
            f.home.join("SystemAgents/net.syncthing.plist"),
            "<plist><dict><key>Program</key><string>/usr/local/bin/syncthing</string>\
             <key>RunAtLoad</key><true/></dict></plist>",
        );
        assert_eq!(f.mac.starts_at_login("syncthing").unwrap(), Some(true));
    }

    #[test]
    fn starts_at_login_is_unsure_about_unreadable_plists() {
        let f = fixture(|_| fail(1, "unexpected"));
        let agents = f.home.join("Library/LaunchAgents");
        write(
            agents.join("homebrew.mxcl.syncthing.plist"),
            "bplist00\u{1}\u{2}",
        );
        write(
            agents.join("com.example.binary.plist"),
            "bplist00\u{1}\u{2}",
        );
        assert_eq!(f.mac.starts_at_login("syncthing").unwrap(), None);
        assert_eq!(f.mac.starts_at_login("mise").unwrap(), Some(false));
        assert!(f.runner.calls().is_empty());
    }

    #[test]
    fn starts_at_login_from_the_app() {
        let f = fixture(|cmd| match cmd.program.as_str() {
            "/usr/bin/osascript" => ok("Docker, Syncthing\n"),
            _ => fail(1, "unexpected"),
        });
        std::fs::create_dir_all(f.home.join("Applications/Syncthing.app")).unwrap();
        assert_eq!(f.mac.starts_at_login("syncthing").unwrap(), Some(true));
        assert_eq!(f.runner.calls().len(), 1);
        // No app of that name: System Events is not asked.
        assert_eq!(f.mac.starts_at_login("docker").unwrap(), Some(false));
        assert_eq!(f.runner.calls().len(), 1);

        // Installed but not a listed login item, or the query is refused
        // or switched off: unknown.
        for runner in [
            FakeRunner::new(|_| ok("Docker\n")),
            FakeRunner::new(|_| fail(1, "Not authorized to send Apple events to System Events.")),
        ] {
            let other = fixture(|_| fail(1, "unused"));
            std::fs::create_dir_all(other.home.join("Applications/Syncthing.app")).unwrap();
            let mac = other.mac.with_runner(Arc::new(runner));
            assert_eq!(mac.starts_at_login("syncthing").unwrap(), None);
        }
        let quiet = f.mac.with_login_item_query(false);
        assert_eq!(quiet.starts_at_login("syncthing").unwrap(), None);
        assert_eq!(f.runner.calls().len(), 1);
    }

    /// Syncthing.app keeps its own `StartAtLogin` switch in its defaults
    /// (seen on both test Macs: 1 on one, 0 on the other).
    #[test]
    fn starts_at_login_from_the_apps_own_switch() {
        fn app_with_switch(value: &'static str, login_items: &'static str) -> Fixture {
            let f = fixture(move |cmd| match cmd.program.as_str() {
                "/usr/bin/defaults" if cmd.args.last().unwrap() == "StartAtLogin" => ok(value),
                "/usr/bin/defaults" => fail(1, "does not exist"),
                "/usr/bin/osascript" => ok(login_items),
                _ => fail(1, "unexpected"),
            });
            let app = f.home.join("Applications/Syncthing.app/Contents");
            std::fs::create_dir_all(&app).unwrap();
            std::fs::write(
                app.join("Info.plist"),
                "<plist version=\"1.0\"><dict><key>CFBundleIdentifier</key>\
                 <string>com.github.xor-gate.syncthing-macosx</string></dict></plist>",
            )
            .unwrap();
            f
        }

        // On: yes, without asking System Events (no permission dialog).
        let on = app_with_switch("1\n", "");
        assert_eq!(on.mac.starts_at_login("syncthing").unwrap(), Some(true));
        assert_eq!(
            on.runner.lines(),
            ["/usr/bin/defaults read com.github.xor-gate.syncthing-macosx StartAtLogin"]
        );

        // Off and not a login item: no, rather than unknown.
        let off = app_with_switch("0\n", "Docker\n");
        assert_eq!(off.mac.starts_at_login("syncthing").unwrap(), Some(false));
        let quiet = off.mac.with_login_item_query(false);
        assert_eq!(quiet.starts_at_login("syncthing").unwrap(), Some(false));

        // Off in the app but added as a login item by hand: yes.
        let by_hand = app_with_switch("0\n", "Syncthing\n");
        assert_eq!(
            by_hand.mac.starts_at_login("syncthing").unwrap(),
            Some(true)
        );
    }
}
