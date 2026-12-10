//! The socket server and the threads around the daemon's steps.
//!
//! The socket is `Layout::socket()`, mode 0600, in `~/.roam/local` (mode
//! 0700). Where the OS tells who is on the other end, a peer with another
//! uid is refused.

use crate::api::{ApiError, ErrorCode, PROTOCOL_VERSION, RequestEnvelope, ResponseEnvelope};
use crate::daemon::Daemon;
use crate::{Error, Result};
use roam_core::Layout;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// Why [`Daemon::serve`] returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// It served and was asked to stop.
    Shutdown,
    /// Another daemon already serves this socket; nothing was started.
    AlreadyRunning,
}

/// The longest request line the server reads.
const MAX_LINE: u64 = 1024 * 1024;

/// Create `dir` if needed and make it reachable by the user only.
pub(crate) fn private_dir(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).map_err(|e| Error::io(dir, e))?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| Error::io(dir, e))
}

static SIGNALLED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_signal: libc::c_int) {
    // Only an atomic store: all that is safe in a signal handler.
    SIGNALLED.store(true, Ordering::SeqCst);
}

fn install_signal_handlers() {
    let handler = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
    // SAFETY: `on_signal` is async-signal-safe (one atomic store).
    unsafe {
        libc::signal(libc::SIGTERM, handler);
        libc::signal(libc::SIGINT, handler);
    }
}

/// The uid of the process on the other end, where the OS can tell.
fn peer_uid(stream: &UnixStream) -> Option<u32> {
    let fd = stream.as_raw_fd();
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    {
        let mut uid: libc::uid_t = 0;
        let mut gid: libc::gid_t = 0;
        // SAFETY: `fd` is an open socket and both pointers are valid.
        let result = unsafe { libc::getpeereid(fd, &mut uid, &mut gid) };
        (result == 0).then_some(uid)
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        // SAFETY: `cred` is a plain C struct, valid when zeroed, and `len`
        // is its size.
        unsafe {
            let mut cred: libc::ucred = std::mem::zeroed();
            let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
            let result = libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&raw mut cred).cast(),
                &mut len,
            );
            (result == 0).then_some(cred.uid)
        }
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
        target_os = "linux",
        target_os = "android"
    )))]
    {
        let _ = fd;
        None
    }
}

fn own_uid() -> u32 {
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

enum Bound {
    /// The listener, and the lock file that says a daemon is running for
    /// as long as it stays open.
    Listening(UnixListener, File),
    AlreadyRunning,
}

/// Take the daemon lock and bind the socket. A socket file nobody listens
/// on (a daemon that crashed) is replaced.
fn bind(layout: &Layout) -> Result<Bound> {
    let local = layout.local_dir();
    private_dir(&local)?;
    let lock_path = local.join("daemon.lock");
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .map_err(|e| Error::io(&lock_path, e))?;
    // SAFETY: `lock` is an open file. The lock goes with the open file, so
    // it is released when the daemon exits, however it exits.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let e = std::io::Error::last_os_error();
        return if e.kind() == std::io::ErrorKind::WouldBlock {
            Ok(Bound::AlreadyRunning)
        } else {
            Err(Error::io(&lock_path, e))
        };
    }
    let socket = layout.socket();
    if std::fs::symlink_metadata(&socket).is_ok() {
        // A daemon from before the lock file existed, or one whose lock
        // was removed by hand.
        if UnixStream::connect(&socket).is_ok() {
            return Ok(Bound::AlreadyRunning);
        }
        std::fs::remove_file(&socket).map_err(|e| Error::io(&socket, e))?;
    }
    let listener = UnixListener::bind(&socket).map_err(|e| Error::io(&socket, e))?;
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| Error::io(&socket, e))?;
    Ok(Bound::Listening(listener, lock))
}

fn error(code: ErrorCode, message: impl Into<String>) -> ResponseEnvelope {
    ResponseEnvelope {
        v: PROTOCOL_VERSION,
        ok: None,
        error: Some(ApiError {
            code,
            message: message.into(),
        }),
    }
}

/// Answer one request line.
pub(crate) fn answer(daemon: &Daemon, line: &[u8]) -> ResponseEnvelope {
    let value: serde_json::Value = match serde_json::from_slice(line) {
        Ok(value) => value,
        Err(e) => return error(ErrorCode::BadRequest, format!("not JSON: {e}")),
    };
    let version = value.get("v").and_then(serde_json::Value::as_u64);
    if version != Some(u64::from(PROTOCOL_VERSION)) {
        let sent = version.map_or_else(|| "none".to_string(), |v| v.to_string());
        return error(
            ErrorCode::UnsupportedVersion,
            format!(
                "the daemon speaks protocol {PROTOCOL_VERSION} and the request is {sent}; \
                 restart the daemon after an upgrade"
            ),
        );
    }
    let envelope: RequestEnvelope = match serde_json::from_value(value) {
        Ok(envelope) => envelope,
        Err(e) => return error(ErrorCode::BadRequest, format!("unknown request: {e}")),
    };
    match daemon.handle(envelope.request) {
        Ok(response) => ResponseEnvelope {
            v: PROTOCOL_VERSION,
            ok: Some(response),
            error: None,
        },
        Err(e) => ResponseEnvelope {
            v: PROTOCOL_VERSION,
            ok: None,
            error: Some(e),
        },
    }
}

fn send(stream: &mut UnixStream, reply: &ResponseEnvelope) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(reply)?;
    line.push(b'\n');
    stream.write_all(&line)?;
    stream.flush()
}

fn connection(daemon: &Daemon, mut stream: UnixStream) {
    if peer_uid(&stream).is_some_and(|uid| uid != own_uid()) {
        let _ = send(
            &mut stream,
            &error(ErrorCode::BadRequest, "this socket belongs to another user"),
        );
        return;
    }
    let _ = stream.set_read_timeout(Some(Duration::from_secs(60)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let Ok(read_half) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(read_half);
    loop {
        let mut line = Vec::new();
        match (&mut reader).take(MAX_LINE).read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        if line.last() != Some(&b'\n') && line.len() as u64 >= MAX_LINE {
            let _ = send(
                &mut stream,
                &error(ErrorCode::BadRequest, "request too long"),
            );
            return;
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let reply = answer(daemon, &line);
        if send(&mut stream, &reply).is_err() || daemon.is_shutting_down() {
            return;
        }
    }
}

fn spawn(name: &str, work: impl FnOnce() + Send + 'static) -> Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name(format!("roam-{name}"))
        .spawn(work)
        .map_err(|e| Error::io("thread", e))
}

impl Daemon {
    /// Bind the socket, start the loops and block until shutdown.
    pub fn serve(&self) -> Result<Exit> {
        let layout = self.layout().clone();
        let (listener, _lock) = match bind(&layout)? {
            Bound::Listening(listener, lock) => (listener, lock),
            Bound::AlreadyRunning => return Ok(Exit::AlreadyRunning),
        };
        let opts = self.inner.opts.clone();
        if opts.handle_signals {
            install_signal_handlers();
        }
        self.log("daemon", "started");
        let active = Arc::new(AtomicUsize::new(0));

        let accept = {
            let daemon = self.clone();
            let active = Arc::clone(&active);
            spawn("api", move || {
                for stream in listener.incoming() {
                    if daemon.is_shutting_down() {
                        break;
                    }
                    let Ok(stream) = stream else {
                        std::thread::sleep(Duration::from_millis(50));
                        continue;
                    };
                    let daemon = daemon.clone();
                    let counter = Arc::clone(&active);
                    counter.fetch_add(1, Ordering::SeqCst);
                    let started = spawn("conn", move || {
                        connection(&daemon, stream);
                        counter.fetch_sub(1, Ordering::SeqCst);
                    });
                    if started.is_err() {
                        active.fetch_sub(1, Ordering::SeqCst);
                    }
                }
            })?
        };

        // Housekeeping: reconcile, conflicts, refresh, state file.
        {
            let daemon = self.clone();
            let interval = opts.tick_interval;
            spawn("tick", move || {
                loop {
                    daemon.tick();
                    if daemon.inner.shutdown.wait(interval) {
                        break;
                    }
                }
            })?;
        }
        // Transport events. A long poll cannot be interrupted, so this
        // thread is not joined.
        {
            let daemon = self.clone();
            let timeout = opts.events_timeout;
            let (min, max) = (opts.retry_min, opts.retry_max.max(opts.retry_min));
            spawn("events", move || {
                let mut backoff = min;
                while !daemon.is_shutting_down() {
                    let asked = Instant::now();
                    let pause = match daemon.poll_events(timeout) {
                        Ok(handled) => {
                            backoff = min;
                            // A transport that answers "nothing" at once
                            // must not make this loop spin.
                            let quick = asked.elapsed() < Duration::from_millis(50);
                            (handled == 0 && quick).then_some(Duration::from_millis(200))
                        }
                        Err(_) => {
                            let pause = backoff;
                            backoff = (backoff * 2).min(max);
                            Some(pause)
                        }
                    };
                    if let Some(pause) = pause
                        && daemon.inner.shutdown.wait(pause)
                    {
                        break;
                    }
                }
            })?;
        }
        // mise: one job at a time, off the other loops.
        {
            let daemon = self.clone();
            spawn("mise", move || {
                loop {
                    daemon.run_mise_queue();
                    if daemon.inner.shutdown.wait(Duration::from_millis(500)) {
                        break;
                    }
                }
            })?;
        }
        // Power events. The platform's loop blocks for good, and a sleep
        // handoff takes seconds, so each event gets its own thread.
        {
            let daemon = self.clone();
            spawn("power", move || {
                let handler = {
                    let daemon = daemon.clone();
                    Box::new(move |event| {
                        let daemon = daemon.clone();
                        let _ = spawn("power-event", move || daemon.on_power(event));
                    })
                };
                if let Err(e) = daemon.inner.platform.run_power_events(handler) {
                    daemon.log("daemon", format!("no sleep and wake events: {e}"));
                }
            })?;
        }

        loop {
            if self.inner.shutdown.wait(Duration::from_millis(200)) {
                break;
            }
            if opts.handle_signals && SIGNALLED.load(Ordering::SeqCst) {
                self.shutdown();
            }
        }

        // Wake the accept loop, then let open connections finish their
        // answer (the one that asked for the shutdown among them).
        let _ = UnixStream::connect(layout.socket());
        let _ = accept.join();
        let deadline = Instant::now() + Duration::from_secs(1);
        while active.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        self.write_state(true);
        let _ = std::fs::remove_file(layout.socket());
        self.log("daemon", "stopped");
        Ok(Exit::Shutdown)
    }
}
