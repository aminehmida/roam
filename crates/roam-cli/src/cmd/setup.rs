//! `roam setup`: attach to the Syncthing already on this machine, name the
//! machine, add it (and the Syncthing peers) to the control config, install
//! the background service and print the shell hook line. v0.1 never
//! installs or manages Syncthing. Every change is asked first; `--yes`
//! answers yes.

use super::install_claude_hooks;
use crate::args::Args;
use crate::os;
use crate::util::{self, Result, fail, tilde};
use roam_core::platform::{Platform, SERVICE_LABEL};
use roam_core::transport::{FolderOptions, FolderSpec, Transport, folder_id};
use roam_core::{Layout, MachineEntry};
use roam_syncthing::Syncthing;
use std::path::Path;
use std::time::{Duration, Instant};

/// How long setup waits for a peer's control folder to arrive.
const JOIN_WAIT: Duration = Duration::from_secs(30);

/// A machine name from any text: lower case, letters, digits and `-`.
pub fn sanitize(name: &str) -> String {
    let mut out = String::new();
    for c in name.trim().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if matches!(c, '-' | '_' | '.' | ' ') && !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let out = out.trim_end_matches('-').to_string();
    if out.is_empty() {
        "machine".to_string()
    } else {
        out
    }
}

fn hostname() -> String {
    // macOS: the Bonjour name, which is what the Mac calls itself.
    if os::MACOS
        && let Some(name) = command_line("/usr/sbin/scutil", &["--get", "LocalHostName"])
    {
        return name;
    }
    // Linux: the kernel's name, without a command.
    for file in ["/proc/sys/kernel/hostname", "/etc/hostname"] {
        if let Some(name) = std::fs::read_to_string(file)
            .ok()
            .and_then(|text| first_label(&text))
        {
            return name;
        }
    }
    command_line("hostname", &["-s"])
        .or_else(|| command_line("/bin/hostname", &["-s"]))
        .unwrap_or_else(|| "machine".to_string())
}

/// `laptop` from `laptop.local\n`.
fn first_label(text: &str) -> Option<String> {
    let name = text.trim().split('.').next()?.trim();
    (!name.is_empty()).then(|| name.to_string())
}

fn command_line(program: &str, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new(program)
        .args(args)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    first_label(&String::from_utf8_lossy(&out.stdout))
}

/// Attach to Syncthing, or explain how to get one and stop.
fn attach(home: &Path) -> Result<Syncthing> {
    let syncthing = Syncthing::discover().map_err(|e| match e {
        roam_syncthing::Error::ConfigNotFound { .. } => fail(format!(
            "Syncthing not found. roam v0.1 uses your own Syncthing: install and start it, then run roam setup again:\n  {}",
            os::syncthing_install_hint(os::MACOS)
        )),
        other => fail(format!("Syncthing: {other}")),
    })?;
    syncthing.ping().map_err(|e| match e {
        roam_syncthing::Error::NotRunning { .. } => fail(format!(
            "Syncthing is installed but not running ({e}). Start it, then run roam setup again:\n  {}",
            os::syncthing_start_hint(os::MACOS, os::syncthing_app(home))
        )),
        other => fail(format!("Syncthing: {other}")),
    })?;
    Ok(syncthing)
}

pub fn setup(mut args: Args) -> Result {
    let yes = args.flag(&["--yes", "-y"]);
    let name_arg = args.value("--name")?;
    args.finish()?;
    let layout = util::layout()?;

    let syncthing = attach(&layout.home)?;
    say!("✓ Syncthing found (using your install)");
    let my_id = syncthing.device_id()?;
    let devices = syncthing.devices().unwrap_or_default();

    join_control_folder(&layout, &syncthing, &devices, yes)?;

    // This machine. A peer may already have added it under some name.
    let mut control = layout.load_control()?;
    let config = tilde(&layout.control_config(), &layout.home);
    let name = match (layout.machine_name()?, name_arg) {
        (Some(name), None) => name,
        (current, wanted) => {
            let given = wanted.is_some();
            let default = sanitize(
                &wanted
                    .or(current)
                    .or_else(|| listed_name(&control, &my_id))
                    .unwrap_or_else(hostname),
            );
            let answer = if yes || given {
                default.clone()
            } else {
                util::ask("name this machine", &default, false)
            };
            let name = sanitize(&answer);
            roam_core::layout::validate_machine_name(&name)?;
            check_own_name(&control, &my_id, &name, &config)?;
            layout.set_machine_name(&name)?;
            name
        }
    };
    let listed = control.machines.get(&name).map(|e| e.syncthing.as_str()) == Some(my_id.as_str());
    if !listed {
        if !util::confirm(&format!("add {name} to {config}?"), yes) {
            return Err(fail(
                "nothing more done: this machine must be in the control config to sync",
            ));
        }
        control.machines.insert(
            name.clone(),
            MachineEntry {
                syncthing: my_id.clone(),
            },
        );
        layout.save_control(&control)?;
    }
    say!("✓ this machine: {name}");

    // Peers already paired in Syncthing.
    let mut changed = false;
    for device in &devices {
        if control.machines.values().any(|e| e.syncthing == device.id) {
            continue;
        }
        let shown = if device.name.is_empty() {
            &device.id[..7.min(device.id.len())]
        } else {
            &device.name
        };
        if !util::confirm(&format!("Syncthing peer \"{shown}\" found. Add it?"), yes) {
            continue;
        }
        // The name given here is the one the peer's own `roam setup` keeps.
        let peer = sanitize(&util::ask("  name it", &sanitize(shown), yes));
        if let Err(e) = roam_core::layout::validate_machine_name(&peer) {
            say!("⚠ {e}; add {shown:?} by hand to {config}");
            continue;
        }
        if control.machines.contains_key(&peer) {
            say!(
                "⚠ {peer} is already the name of another machine; add {shown:?} by hand to {config}"
            );
            continue;
        }
        control.machines.insert(
            peer,
            MachineEntry {
                syncthing: device.id.clone(),
            },
        );
        changed = true;
    }
    if changed {
        layout.save_control(&control)?;
    }

    // The background service.
    let platform = os::platform(&layout);
    let line = service_step(
        platform.as_ref(),
        os::service_supported(&layout),
        &util::roam_exe(),
        &layout.daemon_log(),
        &mut |question| util::confirm(question, yes),
    )?;
    say!("{line}");

    // Things roam reports but leaves to the user.
    if platform.starts_at_login("syncthing").ok().flatten() == Some(false) {
        say!(
            "⚠ Syncthing doesn't start at login → run: {}",
            os::syncthing_start_hint(os::MACOS, os::syncthing_app(&layout.home))
        );
    }
    if let Some(line) = sleep_warning(platform.as_ref()) {
        say!("{line}");
    }
    if let Some(line) = notifications_step(platform.as_ref()) {
        say!("{line}");
    }

    // Claude Code's default profile.
    let claude = layout.home.join(".claude");
    if claude.is_dir() {
        let settings = claude.join("settings.json");
        let installed =
            roam_agents::claude::settings::status(&settings).is_ok_and(|s| s.complete());
        if !installed
            && util::confirm(
                &format!(
                    "add roam's hooks and status line to Claude Code ({})?",
                    tilde(&settings, &layout.home)
                ),
                yes,
            )
        {
            install_claude_hooks(&settings, &layout);
        }
    }

    shell_hook_line(&layout);
    if roam_daemon::client::is_running(&layout) {
        util::nudge_daemon(&layout);
    }
    Ok(())
}

/// The name `id` already has in the control config, if any.
fn listed_name(control: &roam_core::ControlConfig, id: &str) -> Option<String> {
    control
        .machines
        .iter()
        .find(|(_, entry)| entry.syncthing == id)
        .map(|(name, _)| name.clone())
}

/// Checks `name` for this machine (`my_id`): it must not be another
/// machine's name, nor a second name for this machine when a peer already
/// added it. Two entries with one Syncthing ID would make every machine
/// plan for a machine that never shows up.
fn check_own_name(
    control: &roam_core::ControlConfig,
    my_id: &str,
    name: &str,
    config: &str,
) -> Result {
    if let Some(entry) = control.machines.get(name)
        && entry.syncthing != my_id
    {
        return Err(fail(format!(
            "{name} is already the name of another machine ({}): choose another with --name",
            entry.syncthing
        )));
    }
    if let Some(listed) = listed_name(control, my_id)
        && listed != name
    {
        return Err(fail(format!(
            "this machine is already in {config} as {listed} (a peer added it): run roam setup --name {listed}, or rename it in {config} first"
        )));
    }
    Ok(())
}

/// A machine without a battery that sleeps when idle stops syncing. A
/// laptop is expected to sleep: it hands off first (doctor says the same).
/// Install the notification app and let macOS ask for permission. Never
/// fails setup: notifications are a nicety.
fn notifications_step(platform: &dyn Platform) -> Option<String> {
    match platform.setup_notifications() {
        Ok(note) => note.map(|n| format!("→ {n}")),
        Err(e) => Some(format!("⚠ notifications: {e}")),
    }
}

fn sleep_warning(platform: &dyn Platform) -> Option<String> {
    if matches!(platform.battery(), Ok(Some(_))) {
        return None;
    }
    match platform.idle_sleep_minutes() {
        Ok(Some(minutes)) if minutes > 0 => Some(format!(
            "⚠ sleeps after {minutes} min idle → run: {}",
            roam_doctor::SLEEP_FIX
        )),
        _ => None,
    }
}

/// The background service: installed when missing (asked first). Where
/// roam has no service (`supported` false: neither macOS nor a Linux
/// with a systemd user session)
/// nothing is asked or installed, and the line says how to run the daemon
/// instead; setup carries on with its other steps.
fn service_step(
    platform: &dyn Platform,
    supported: bool,
    exe: &Path,
    log: &Path,
    confirm: &mut dyn FnMut(&str) -> bool,
) -> Result<String> {
    const ON: &str = "✓ background service on (starts at login)";
    if !supported {
        return Ok(os::no_service_line(std::env::consts::OS));
    }
    let status = platform.service_status(SERVICE_LABEL)?;
    if status.installed && status.running {
        return Ok(ON.to_string());
    }
    if confirm("install the background service (starts at login)?") {
        platform.install_service(SERVICE_LABEL, exe, log)?;
        Ok(ON.to_string())
    } else {
        Ok("⚠ no background service: nothing syncs until you run roam daemon".to_string())
    }
}

/// On a machine whose control folder lives elsewhere already: accept the
/// control folder a peer offers, and wait for its config to arrive, so
/// this machine adds itself to that config instead of starting a second
/// one that would conflict.
fn join_control_folder(
    layout: &Layout,
    syncthing: &Syncthing,
    devices: &[roam_core::transport::DeviceSpec],
    yes: bool,
) -> Result {
    if layout.control_config().exists() {
        return Ok(());
    }
    let id = folder_id(&layout.control_dir);
    let Ok(pending) = syncthing.pending_folders() else {
        return Ok(());
    };
    let Some(offer) = pending.iter().find(|p| p.id == id) else {
        return Ok(());
    };
    let peer = devices
        .iter()
        .find(|d| d.id == offer.offered_by)
        .map(|d| sanitize(&d.name))
        .unwrap_or_else(|| offer.offered_by.clone());
    if !util::confirm(
        &format!("{peer} offers its roam control folder. Join it?"),
        yes,
    ) {
        return Ok(());
    }
    syncthing.put_folder(&FolderSpec {
        id,
        label: layout.control_dir.display().to_string(),
        path: layout.control_dir.clone(),
        devices: vec![offer.offered_by.clone()],
        options: FolderOptions::default(),
    })?;
    let start = Instant::now();
    while start.elapsed() < JOIN_WAIT {
        if layout.control_config().exists() {
            // Its name in roam, now that the config is here.
            let name = layout
                .load_control()
                .ok()
                .and_then(|control| listed_name(&control, &offer.offered_by))
                .unwrap_or(peer);
            say!("✓ joined {name}");
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    Err(fail(format!(
        "{peer}'s control folder hasn't arrived yet: keep both machines awake and run roam setup again"
    )))
}

fn shell_hook_line(layout: &Layout) {
    let shell = std::env::var("SHELL").unwrap_or_default();
    let (rc, line) = match shell.rsplit('/').next() {
        Some("bash") => (
            layout.home.join(".bashrc"),
            "eval \"$(roam hook bash)\"".to_string(),
        ),
        Some("fish") => (
            layout.home.join(".config/fish/config.fish"),
            "roam hook fish | source".to_string(),
        ),
        _ => (
            layout.home.join(".zshrc"),
            "eval \"$(roam hook zsh)\"".to_string(),
        ),
    };
    let present = std::fs::read_to_string(&rc).is_ok_and(|text| text.contains("roam hook"));
    if present {
        say!("✓ shell hook in {}", tilde(&rc, &layout.home));
    } else {
        say!("→ add to {}:  {line}", tilde(&rc, &layout.home));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use roam_core::platform::{Battery, PowerEvent, ServiceStatus};
    use std::cell::RefCell;

    /// Records installs; `service_status` answers `status`.
    struct Recording {
        status: ServiceStatus,
        installs: std::sync::Mutex<Vec<String>>,
    }

    impl Recording {
        fn new(installed: bool) -> Recording {
            Recording {
                status: ServiceStatus {
                    installed,
                    running: installed,
                    starts_at_login: installed,
                },
                installs: Default::default(),
            }
        }
    }

    impl Platform for Recording {
        fn notify(&self, _: &str, _: &str) -> roam_core::Result<()> {
            Ok(())
        }
        fn run_power_events(&self, _: Box<dyn Fn(PowerEvent) + Send>) -> roam_core::Result<()> {
            Ok(())
        }
        fn battery(&self) -> roam_core::Result<Option<Battery>> {
            Ok(None)
        }
        fn idle_sleep_minutes(&self) -> roam_core::Result<Option<u32>> {
            Ok(None)
        }
        fn credential_store_locked(&self) -> roam_core::Result<bool> {
            Ok(false)
        }
        fn service_status(&self, _: &str) -> roam_core::Result<ServiceStatus> {
            Ok(self.status.clone())
        }
        fn install_service(&self, label: &str, _: &Path, _: &Path) -> roam_core::Result<()> {
            self.installs.lock().unwrap().push(label.to_string());
            Ok(())
        }
        fn uninstall_service(&self, _: &str) -> roam_core::Result<()> {
            Ok(())
        }
        fn starts_at_login(&self, _: &str) -> roam_core::Result<Option<bool>> {
            Ok(None)
        }
    }

    fn step(platform: &dyn Platform, supported: bool, answer: bool) -> (String, Vec<String>) {
        let asked = RefCell::new(Vec::new());
        let line = service_step(
            platform,
            supported,
            Path::new("/usr/local/bin/roam"),
            Path::new("/tmp/roam.log"),
            &mut |q| {
                asked.borrow_mut().push(q.to_string());
                answer
            },
        )
        .unwrap();
        (line, asked.into_inner())
    }

    /// BUG-1: where there is no service, setup neither asks nor installs,
    /// says how to run the daemon, and goes on (no error).
    #[test]
    fn unsupported_system_skips_the_service() {
        let platform = Recording::new(false);
        let (line, asked) = step(&platform, false, true);
        assert!(
            line.contains("roam daemon") && line.contains("supervisor"),
            "{line}"
        );
        assert!(asked.is_empty());
        assert!(platform.installs.lock().unwrap().is_empty());
    }

    /// The real stub of this system when it is not macOS: still no error.
    #[test]
    fn the_unsupported_stub_does_not_fail_setup() {
        let (line, _) = step(&roam_platform::Unsupported, false, true);
        assert!(line.starts_with("⚠ no background service"), "{line}");
    }

    #[test]
    fn supported_system_installs_when_asked() {
        let platform = Recording::new(false);
        let (line, asked) = step(&platform, true, true);
        assert_eq!(line, "✓ background service on (starts at login)");
        assert_eq!(asked.len(), 1);
        assert_eq!(*platform.installs.lock().unwrap(), [SERVICE_LABEL]);

        let platform = Recording::new(false);
        let (line, _) = step(&platform, true, false);
        assert!(line.contains("nothing syncs until you run roam daemon"));
        assert!(platform.installs.lock().unwrap().is_empty());

        let platform = Recording::new(true);
        let (line, asked) = step(&platform, true, true);
        assert!(line.starts_with('✓') && asked.is_empty());
        assert!(platform.installs.lock().unwrap().is_empty());
    }

    fn control(machines: &[(&str, &str)]) -> roam_core::ControlConfig {
        let mut control = roam_core::ControlConfig::default();
        for (name, id) in machines {
            control.machines.insert(
                name.to_string(),
                MachineEntry {
                    syncthing: id.to_string(),
                },
            );
        }
        control
    }

    /// Found on real machines: the laptop added the Mac mini from its
    /// Syncthing name ("Mac mini" → mac-mini); `roam setup --name mini` on
    /// the mini must not add the same device a second time.
    #[test]
    fn a_machine_already_listed_keeps_its_name() {
        let c = control(&[("laptop", "LAPTOP-ID"), ("mac-mini", "MINI-ID")]);
        assert_eq!(listed_name(&c, "MINI-ID").as_deref(), Some("mac-mini"));
        assert_eq!(listed_name(&c, "OTHER-ID"), None);
        assert!(check_own_name(&c, "MINI-ID", "mac-mini", "~/.roam/roam.toml").is_ok());
        let err = check_own_name(&c, "MINI-ID", "mini", "~/.roam/roam.toml")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("already in ~/.roam/roam.toml as mac-mini"),
            "{err}"
        );
        assert!(err.contains("--name mac-mini"), "{err}");
        // Another machine's name.
        let err = check_own_name(&c, "MINI-ID", "laptop", "x")
            .unwrap_err()
            .to_string();
        assert!(err.contains("another machine"), "{err}");
        // Not listed yet: any free name.
        assert!(check_own_name(&c, "NEW-ID", "desktop", "x").is_ok());
    }

    /// Found on real machines: setup told the laptop to turn off idle sleep.
    #[test]
    fn only_a_machine_without_battery_is_told_about_idle_sleep() {
        let fake = roam_platform::fake::FakePlatform::new();
        fake.set_idle_sleep_minutes(Some(10));
        fake.set_battery(Some(Battery {
            percent: 80,
            on_ac: true,
        }));
        assert_eq!(sleep_warning(&fake), None);
        fake.set_battery(None);
        let line = sleep_warning(&fake).unwrap();
        assert!(line.contains("sleeps after 10 min idle"), "{line}");
        fake.set_idle_sleep_minutes(Some(0));
        assert_eq!(sleep_warning(&fake), None);
    }

    #[test]
    fn notification_setup_is_reported_never_fatal() {
        let fake = roam_platform::fake::FakePlatform::new();
        assert_eq!(notifications_step(&fake), None);
        fake.set_notification_setup(Some("macOS asks whether roam may send notifications"));
        assert_eq!(
            notifications_step(&fake).unwrap(),
            "→ macOS asks whether roam may send notifications"
        );
        fake.fail("setup_notifications", "codesign failed");
        assert_eq!(
            notifications_step(&fake).unwrap(),
            "⚠ notifications: codesign failed"
        );
    }

    #[test]
    fn hostname_first_label() {
        assert_eq!(first_label("laptop.local\n").as_deref(), Some("laptop"));
        assert_eq!(first_label("  \n"), None);
    }
}
