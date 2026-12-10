//! Fakes for tests (cargo feature `fake`): a [`Platform`] that records
//! calls and lets a test fire power events and set what the machine
//! reports, and a [`CommandRunner`] that answers from a closure.

use crate::runner::{Cmd, CommandRunner, Output};
use roam_core::platform::{Battery, Platform, PowerEvent, ServiceStatus, SleepAck};
use roam_core::{Error, Result};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

type Respond = Box<dyn Fn(&Cmd) -> Result<Output> + Send + Sync>;

/// Answers every command from a closure and records the commands.
pub struct FakeRunner {
    respond: Respond,
    calls: Mutex<Vec<Cmd>>,
}

impl FakeRunner {
    pub fn new(respond: impl Fn(&Cmd) -> Result<Output> + Send + Sync + 'static) -> FakeRunner {
        FakeRunner {
            respond: Box::new(respond),
            calls: Mutex::new(Vec::new()),
        }
    }

    /// Every command run so far, in order.
    pub fn calls(&self) -> Vec<Cmd> {
        lock(&self.calls).clone()
    }

    /// [`FakeRunner::calls`] as one line each.
    pub fn lines(&self) -> Vec<String> {
        lock(&self.calls).iter().map(Cmd::display).collect()
    }
}

impl CommandRunner for FakeRunner {
    fn run(&self, cmd: &Cmd) -> Result<Output> {
        lock(&self.calls).push(cmd.clone());
        (self.respond)(cmd)
    }
}

enum Message {
    Event(PowerEvent),
    Stop,
}

#[derive(Default)]
struct State {
    battery: Option<Battery>,
    idle_sleep_minutes: Option<u32>,
    notification_setup: Option<String>,
    credential_store_locked: bool,
    services: BTreeMap<String, ServiceStatus>,
    starts_at_login: BTreeMap<String, bool>,
    notifications: Vec<(String, String)>,
    calls: Vec<String>,
    fail: BTreeMap<String, String>,
}

struct Inner {
    state: Mutex<State>,
    sender: Mutex<Sender<Message>>,
    /// Taken by `run_power_events` while it runs.
    receiver: Mutex<Option<Receiver<Message>>>,
}

/// An in-memory [`Platform`]. Clones share one state, so a test can hand
/// `Box::new(fake.clone())` to the code under test and keep its own handle.
///
/// Defaults: no battery, unknown idle sleep, unlocked credential store, no
/// services, and `None` for every `starts_at_login`.
#[derive(Clone)]
pub struct FakePlatform {
    inner: Arc<Inner>,
}

impl Default for FakePlatform {
    fn default() -> Self {
        FakePlatform::new()
    }
}

/// Tells whether the code under test allowed a sleep fired with
/// [`FakePlatform::fire_will_sleep`].
pub struct SleepProbe {
    allowed: Receiver<()>,
}

impl SleepProbe {
    /// Waits up to `timeout` for the ack to be called (or dropped).
    pub fn allowed_within(&self, timeout: Duration) -> bool {
        self.allowed.recv_timeout(timeout).is_ok()
    }

    /// Whether the ack has been called (or dropped) already.
    pub fn allowed(&self) -> bool {
        self.allowed.try_recv().is_ok()
    }
}

impl FakePlatform {
    pub fn new() -> FakePlatform {
        let (sender, receiver) = mpsc::channel();
        FakePlatform {
            inner: Arc::new(Inner {
                state: Mutex::new(State::default()),
                sender: Mutex::new(sender),
                receiver: Mutex::new(Some(receiver)),
            }),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.inner.state)
    }

    /// Records the call and returns the scripted failure, if any.
    fn called(&self, method: &str, detail: String) -> Result<MutexGuard<'_, State>> {
        let mut state = self.state();
        state.calls.push(if detail.is_empty() {
            method.to_string()
        } else {
            format!("{method} {detail}")
        });
        match state.fail.get(method) {
            Some(message) => Err(Error::Other(message.clone())),
            None => Ok(state),
        }
    }

    pub fn set_battery(&self, battery: Option<Battery>) {
        self.state().battery = battery;
    }

    /// What [`Platform::setup_notifications`] answers (fails with
    /// `fail("setup_notifications", …)`).
    pub fn set_notification_setup(&self, note: Option<&str>) {
        self.state().notification_setup = note.map(str::to_string);
    }

    pub fn set_idle_sleep_minutes(&self, minutes: Option<u32>) {
        self.state().idle_sleep_minutes = minutes;
    }

    pub fn set_credential_store_locked(&self, locked: bool) {
        self.state().credential_store_locked = locked;
    }

    /// What `service_status(label)` reports; `None` for "not installed".
    pub fn set_service_status(&self, label: &str, status: Option<ServiceStatus>) {
        let mut state = self.state();
        match status {
            Some(status) => state.services.insert(label.to_string(), status),
            None => state.services.remove(label),
        };
    }

    pub fn set_starts_at_login(&self, program: &str, starts: Option<bool>) {
        let mut state = self.state();
        match starts {
            Some(starts) => state.starts_at_login.insert(program.to_string(), starts),
            None => state.starts_at_login.remove(program),
        };
    }

    /// Make the trait method `method` (for example `"install_service"`)
    /// fail with `message` from now on.
    pub fn fail(&self, method: &str, message: &str) {
        self.state()
            .fail
            .insert(method.to_string(), message.to_string());
    }

    pub fn clear_failures(&self) {
        self.state().fail.clear();
    }

    /// Every trait call so far, in order: the method name, then its
    /// arguments separated by spaces (`install_service dev.roam.daemon
    /// /bin/roam /tmp/log`, `notify roam: 2 conflicts`).
    pub fn calls(&self) -> Vec<String> {
        self.state().calls.clone()
    }

    /// The `(title, body)` of every notification shown.
    pub fn notifications(&self) -> Vec<(String, String)> {
        self.state().notifications.clone()
    }

    fn send(&self, message: Message) {
        // The receiver lives as long as `inner`, so this cannot fail.
        let _ = lock(&self.inner.sender).send(message);
    }

    /// Announce sleep. The event is delivered by `run_power_events`, also
    /// when that starts later.
    pub fn fire_will_sleep(&self) -> SleepProbe {
        let (allow, allowed) = mpsc::channel();
        let ack = SleepAck::new(move || {
            let _ = allow.send(());
        });
        self.send(Message::Event(PowerEvent::WillSleep(ack)));
        SleepProbe { allowed }
    }

    pub fn fire_did_wake(&self) {
        self.send(Message::Event(PowerEvent::DidWake));
    }

    /// Make `run_power_events` return `Ok(())` after the events fired so
    /// far. The real one never returns.
    pub fn stop_power_events(&self) {
        self.send(Message::Stop);
    }
}

impl Platform for FakePlatform {
    fn notify(&self, title: &str, body: &str) -> Result<()> {
        let mut state = self.called("notify", format!("{title}: {body}"))?;
        state
            .notifications
            .push((title.to_string(), body.to_string()));
        Ok(())
    }

    fn setup_notifications(&self) -> Result<Option<String>> {
        let state = self.called("setup_notifications", String::new())?;
        Ok(state.notification_setup.clone())
    }

    fn run_power_events(&self, handler: Box<dyn Fn(PowerEvent) + Send>) -> Result<()> {
        drop(self.called("run_power_events", String::new())?);
        let receiver = lock(&self.inner.receiver)
            .take()
            .ok_or_else(|| Error::Other("run_power_events is already running".to_string()))?;
        while let Ok(Message::Event(event)) = receiver.recv() {
            handler(event);
        }
        *lock(&self.inner.receiver) = Some(receiver);
        Ok(())
    }

    fn battery(&self) -> Result<Option<Battery>> {
        Ok(self.called("battery", String::new())?.battery.clone())
    }

    fn idle_sleep_minutes(&self) -> Result<Option<u32>> {
        Ok(self
            .called("idle_sleep_minutes", String::new())?
            .idle_sleep_minutes)
    }

    fn credential_store_locked(&self) -> Result<bool> {
        Ok(self
            .called("credential_store_locked", String::new())?
            .credential_store_locked)
    }

    fn service_status(&self, label: &str) -> Result<ServiceStatus> {
        let state = self.called("service_status", label.to_string())?;
        Ok(state.services.get(label).cloned().unwrap_or(ServiceStatus {
            installed: false,
            running: false,
            starts_at_login: false,
        }))
    }

    /// The service is then installed, running and set to start at login.
    fn install_service(&self, label: &str, exe: &Path, log: &Path) -> Result<()> {
        let detail = format!("{label} {} {}", exe.display(), log.display());
        let mut state = self.called("install_service", detail)?;
        state.services.insert(
            label.to_string(),
            ServiceStatus {
                installed: true,
                running: true,
                starts_at_login: true,
            },
        );
        Ok(())
    }

    fn uninstall_service(&self, label: &str) -> Result<()> {
        let mut state = self.called("uninstall_service", label.to_string())?;
        state.services.remove(label);
        Ok(())
    }

    fn starts_at_login(&self, program: &str) -> Result<Option<bool>> {
        let state = self.called("starts_at_login", program.to_string())?;
        Ok(state.starts_at_login.get(program).copied())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn records_calls_and_reports_what_was_set() {
        let fake = FakePlatform::new();
        let platform: Box<dyn Platform> = Box::new(fake.clone());
        assert_eq!(platform.battery().unwrap(), None);
        fake.set_battery(Some(Battery {
            percent: 9,
            on_ac: false,
        }));
        fake.set_idle_sleep_minutes(Some(0));
        fake.set_credential_store_locked(true);
        fake.set_starts_at_login("syncthing", Some(true));
        assert_eq!(platform.battery().unwrap().unwrap().percent, 9);
        assert_eq!(platform.idle_sleep_minutes().unwrap(), Some(0));
        assert!(platform.credential_store_locked().unwrap());
        assert_eq!(platform.starts_at_login("syncthing").unwrap(), Some(true));
        assert_eq!(platform.starts_at_login("other").unwrap(), None);

        platform.notify("roam", "2 conflicts").unwrap();
        assert_eq!(
            fake.notifications(),
            [("roam".to_string(), "2 conflicts".to_string())]
        );

        assert!(
            !platform
                .service_status("dev.roam.daemon")
                .unwrap()
                .installed
        );
        platform
            .install_service(
                "dev.roam.daemon",
                Path::new("/bin/roam"),
                Path::new("/tmp/log"),
            )
            .unwrap();
        assert!(platform.service_status("dev.roam.daemon").unwrap().running);
        platform.uninstall_service("dev.roam.daemon").unwrap();
        assert!(
            !platform
                .service_status("dev.roam.daemon")
                .unwrap()
                .installed
        );

        fake.fail("install_service", "launchctl said no");
        let err = platform
            .install_service("x", Path::new("/a"), Path::new("/b"))
            .unwrap_err();
        assert_eq!(err.to_string(), "launchctl said no");
        fake.clear_failures();

        let calls = fake.calls();
        assert_eq!(calls[0], "battery");
        assert!(calls.contains(&"notify roam: 2 conflicts".to_string()));
        assert!(calls.contains(&"install_service dev.roam.daemon /bin/roam /tmp/log".to_string()));
        assert!(calls.contains(&"uninstall_service dev.roam.daemon".to_string()));
    }

    #[test]
    fn delivers_power_events_and_tracks_the_ack() {
        let fake = FakePlatform::new();
        // Fired before the loop starts: queued.
        let dropped = fake.fire_will_sleep();
        assert!(!dropped.allowed());

        let runner = fake.clone();
        let wakes = Arc::new(AtomicUsize::new(0));
        let seen = wakes.clone();
        let held = Arc::new(Mutex::new(Vec::new()));
        let keep = held.clone();
        let thread = std::thread::spawn(move || {
            runner.run_power_events(Box::new(move |event| match event {
                PowerEvent::WillSleep(ack) => {
                    let mut kept = keep.lock().unwrap();
                    // Drop the first ack, keep the second.
                    if kept.is_empty() && seen.load(Ordering::SeqCst) == 0 {
                        seen.fetch_add(100, Ordering::SeqCst);
                        drop(ack);
                    } else {
                        kept.push(ack);
                    }
                }
                PowerEvent::DidWake => {
                    seen.fetch_add(1, Ordering::SeqCst);
                }
            }))
        });
        assert!(dropped.allowed_within(Duration::from_secs(5)));

        let kept = fake.fire_will_sleep();
        fake.fire_did_wake();
        fake.stop_power_events();
        thread.join().unwrap().unwrap();
        assert_eq!(wakes.load(Ordering::SeqCst), 101);
        assert!(!kept.allowed());
        held.lock().unwrap().pop().unwrap().allow();
        assert!(kept.allowed());

        // The loop can run again after a stop.
        fake.stop_power_events();
        fake.run_power_events(Box::new(|_| {})).unwrap();
    }
}
