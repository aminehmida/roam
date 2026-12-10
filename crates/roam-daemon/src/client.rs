//! The blocking client every `roam` command uses to talk to the daemon.
//!
//! ```no_run
//! use roam_daemon::client::{Client, ClientError};
//! # let layout = roam_core::Layout::from_env()?;
//! match Client::connect(&layout) {
//!     Ok(mut client) => println!("{}", client.freshness(None)?.line),
//!     Err(ClientError::NotRunning) => eprintln!("the roam daemon is not running"),
//!     Err(e) => return Err(e.into()),
//! }
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

use crate::api::{
    ApiError, ContextInfo, FileInfoReport, FreshnessSummary, HandoffSummary, MiseInstall,
    PROTOCOL_VERSION, PlanSummary, Pong, Request, RequestEnvelope, Response, ResponseEnvelope,
    SessionState, SessionWatched, StatusReport,
};
use crate::eventlog::LogEntry;
use roam_core::Layout;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How long [`Client::connect`] waits for the daemon to accept.
pub const CONNECT_TIMEOUT: Duration = Duration::from_millis(500);
/// How long a request waits for its answer, unless it says otherwise.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// Extra time on top of a handoff's own timeout, and for a reconcile.
const SLOW_MARGIN: Duration = Duration::from_secs(30);

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// No daemon listens on the socket.
    #[error("the roam daemon is not running")]
    NotRunning,
    /// The daemon is there and did not answer in time.
    #[error("the roam daemon did not answer in time")]
    Timeout,
    #[error("talking to the roam daemon: {0}")]
    Io(#[source] std::io::Error),
    /// The answer was not what this client understands.
    #[error("unexpected answer from the roam daemon: {0}")]
    Protocol(String),
    /// The daemon answered with an error.
    #[error("{0}")]
    Api(ApiError),
}

impl ClientError {
    fn from_io(e: std::io::Error) -> ClientError {
        use std::io::ErrorKind as K;
        match e.kind() {
            K::NotFound | K::ConnectionRefused => ClientError::NotRunning,
            K::TimedOut | K::WouldBlock => ClientError::Timeout,
            _ => ClientError::Io(e),
        }
    }
}

pub type Result<T> = std::result::Result<T, ClientError>;

#[derive(Debug)]
pub struct Client {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
}

/// Whether a daemon answers on this layout's socket.
pub fn is_running(layout: &Layout) -> bool {
    Client::connect(layout).and_then(|mut c| c.ping()).is_ok()
}

impl Client {
    /// Connect to the daemon of `layout`, waiting at most
    /// [`CONNECT_TIMEOUT`]. [`ClientError::NotRunning`] when there is none.
    pub fn connect(layout: &Layout) -> Result<Client> {
        Client::connect_to(&layout.socket(), CONNECT_TIMEOUT)
    }

    pub fn connect_to(socket: &Path, timeout: Duration) -> Result<Client> {
        if std::fs::symlink_metadata(socket).is_err() {
            return Err(ClientError::NotRunning);
        }
        // std has no connect timeout for Unix sockets, and a daemon whose
        // backlog is full would block: connect on a helper thread.
        let (tx, rx) = std::sync::mpsc::channel();
        let path: PathBuf = socket.to_path_buf();
        std::thread::Builder::new()
            .name("roam-connect".to_string())
            .spawn(move || {
                let _ = tx.send(UnixStream::connect(path));
            })
            .map_err(ClientError::Io)?;
        let stream = match rx.recv_timeout(timeout) {
            Ok(stream) => stream.map_err(ClientError::from_io)?,
            Err(_) => return Err(ClientError::Timeout),
        };
        let reader = BufReader::new(stream.try_clone().map_err(ClientError::Io)?);
        Ok(Client {
            reader,
            writer: stream,
        })
    }

    /// Send a request and wait up to [`REQUEST_TIMEOUT`] for its answer.
    pub fn request(&mut self, request: &Request) -> Result<Response> {
        self.request_with_timeout(request, REQUEST_TIMEOUT)
    }

    pub fn request_with_timeout(
        &mut self,
        request: &Request,
        timeout: Duration,
    ) -> Result<Response> {
        let timeout = Some(timeout.max(Duration::from_millis(1)));
        self.writer
            .set_write_timeout(timeout)
            .map_err(ClientError::Io)?;
        self.reader
            .get_ref()
            .set_read_timeout(timeout)
            .map_err(ClientError::Io)?;
        let envelope = RequestEnvelope {
            v: PROTOCOL_VERSION,
            request: request.clone(),
        };
        let mut line =
            serde_json::to_vec(&envelope).map_err(|e| ClientError::Protocol(e.to_string()))?;
        line.push(b'\n');
        self.writer.write_all(&line).map_err(ClientError::from_io)?;
        self.writer.flush().map_err(ClientError::from_io)?;

        let mut answer = String::new();
        let read = self
            .reader
            .read_line(&mut answer)
            .map_err(ClientError::from_io)?;
        if read == 0 {
            return Err(ClientError::Protocol(
                "the daemon closed the connection".to_string(),
            ));
        }
        let reply: ResponseEnvelope =
            serde_json::from_str(&answer).map_err(|e| ClientError::Protocol(e.to_string()))?;
        match (reply.ok, reply.error) {
            (Some(response), _) => Ok(response),
            (None, Some(error)) => Err(ClientError::Api(error)),
            (None, None) => Err(ClientError::Protocol("empty answer".to_string())),
        }
    }

    pub fn ping(&mut self) -> Result<Pong> {
        match self.request(&Request::Ping)? {
            Response::Pong(pong) => Ok(pong),
            other => Err(unexpected(&other)),
        }
    }

    /// The sync root that contains `dir`, or every folder.
    pub fn status(&mut self, dir: Option<&Path>) -> Result<StatusReport> {
        self.status_request(dir, false)
    }

    /// [`Client::status`] after a rescan of the folder of `dir`: for
    /// `roam status`, which may take a moment.
    pub fn status_fresh(&mut self, dir: Option<&Path>) -> Result<StatusReport> {
        self.status_request(dir, true)
    }

    fn status_request(&mut self, dir: Option<&Path>, fresh: bool) -> Result<StatusReport> {
        let request = Request::Status {
            dir: dir.map(Path::to_path_buf),
            fresh,
        };
        // A fresh status waits up to FRESH_WAIT for the folder on purpose,
        // then reads the transport: on a large folder that left too little
        // of the usual timeout (4.7 s of 5 seen on a real machine).
        let timeout = if fresh {
            REQUEST_TIMEOUT + crate::daemon::FRESH_WAIT
        } else {
            REQUEST_TIMEOUT
        };
        match self.request_with_timeout(&request, timeout)? {
            Response::Status(report) => Ok(report),
            other => Err(unexpected(&other)),
        }
    }

    pub fn ls(&mut self) -> Result<Vec<ContextInfo>> {
        match self.request(&Request::Ls)? {
            Response::Ls(contexts) => Ok(contexts),
            other => Err(unexpected(&other)),
        }
    }

    /// The newest `limit` log entries, newest first.
    pub fn log(&mut self, limit: usize) -> Result<Vec<LogEntry>> {
        match self.request(&Request::Log { limit })? {
            Response::Log(entries) => Ok(entries),
            other => Err(unexpected(&other)),
        }
    }

    /// Send everything now; waits up to `timeout` for the peers.
    pub fn handoff(&mut self, timeout: Duration) -> Result<HandoffSummary> {
        let request = Request::Handoff {
            timeout_secs: timeout.as_secs(),
        };
        match self.request_with_timeout(&request, timeout + SLOW_MARGIN)? {
            Response::Handoff(summary) => Ok(summary),
            other => Err(unexpected(&other)),
        }
    }

    pub fn reconcile(&mut self) -> Result<PlanSummary> {
        match self.request_with_timeout(&Request::Reconcile, SLOW_MARGIN * 2)? {
            Response::Reconcile(summary) => Ok(summary),
            other => Err(unexpected(&other)),
        }
    }

    /// One line for the shell hook and the status line, from the daemon's
    /// cache.
    pub fn freshness(&mut self, dir: Option<&Path>) -> Result<FreshnessSummary> {
        let request = Request::Freshness {
            dir: dir.map(Path::to_path_buf),
        };
        match self.request(&request)? {
            Response::Freshness(summary) => Ok(summary),
            other => Err(unexpected(&other)),
        }
    }

    pub fn session_watch(
        &mut self,
        agent: &str,
        session_id: &str,
        transcript: &Path,
        pid: u32,
        notify: bool,
    ) -> Result<SessionWatched> {
        let request = Request::SessionWatch {
            agent: agent.to_string(),
            session_id: session_id.to_string(),
            transcript: transcript.to_path_buf(),
            pid,
            notify,
        };
        match self.request(&request)? {
            Response::SessionWatched(watched) => Ok(watched),
            other => Err(unexpected(&other)),
        }
    }

    pub fn session_check(&mut self, session_id: &str) -> Result<SessionState> {
        let request = Request::SessionCheck {
            session_id: session_id.to_string(),
        };
        match self.request(&request)? {
            Response::Session(state) => Ok(state),
            other => Err(unexpected(&other)),
        }
    }

    /// Trust and install the mise tools for `dir`. Without `background`
    /// this waits for the install, at most `timeout`.
    pub fn mise_install(
        &mut self,
        dir: &Path,
        background: bool,
        timeout: Duration,
    ) -> Result<MiseInstall> {
        let request = Request::MiseInstall {
            dir: dir.to_path_buf(),
            background,
        };
        match self.request_with_timeout(&request, timeout)? {
            Response::MiseInstall(state) => Ok(state),
            other => Err(unexpected(&other)),
        }
    }

    /// Who last wrote `path`, as the transport knows it.
    pub fn file_info(&mut self, path: &Path) -> Result<FileInfoReport> {
        let request = Request::FileInfo {
            path: path.to_path_buf(),
        };
        match self.request(&request)? {
            Response::FileInfo(report) => Ok(report),
            other => Err(unexpected(&other)),
        }
    }

    pub fn shutdown(&mut self) -> Result<()> {
        match self.request(&Request::Shutdown)? {
            Response::ShuttingDown => Ok(()),
            other => Err(unexpected(&other)),
        }
    }
}

fn unexpected(response: &Response) -> ClientError {
    let text = serde_json::to_string(response).unwrap_or_default();
    ClientError::Protocol(text.chars().take(120).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, Write};
    use std::os::unix::net::UnixListener;

    /// Found on a real machine: a fresh status waits up to `FRESH_WAIT` on
    /// purpose, then reads the transport, and on a large folder the answer
    /// came after the usual timeout. Its timeout covers that wait.
    #[test]
    fn a_fresh_status_may_take_longer_than_other_requests() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("daemon.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let late = REQUEST_TIMEOUT + Duration::from_secs(1);
        assert!(late < REQUEST_TIMEOUT + crate::daemon::FRESH_WAIT);
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert!(line.contains(r#""fresh":true"#), "{line}");
            std::thread::sleep(late);
            let report = serde_json::json!({
                "machine": "laptop", "as_of": 0, "transport": { "ok": true },
                "roots": [], "warnings": [], "conflicts": 0, "known": true
            });
            let answer = serde_json::json!({
                "v": PROTOCOL_VERSION, "ok": { "type": "status", "data": report }
            });
            let mut stream = stream;
            writeln!(stream, "{answer}").unwrap();
        });
        let mut client = Client::connect_to(&socket, Duration::from_secs(1)).unwrap();
        let report = client.status_fresh(Some(Path::new("/h/src/acme"))).unwrap();
        assert_eq!(report.machine, "laptop");
        server.join().unwrap();
    }
}
