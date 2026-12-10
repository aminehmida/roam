//! The event log behind `roam log`: an append-only JSON-lines file under
//! `~/.roam/local/`, rotated by size. It never syncs.

use roam_core::{Error, Layout, Result};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// One line of `roam log`: `18:02  sleep: 14 files → desktop ✓ 3s`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogEntry {
    /// Seconds since the Unix epoch.
    pub at: i64,
    /// `sleep`, `handoff`, `wake`, `mise`, `conflict`, `reconcile`,
    /// `transport`, `peer`, `battery`, `session`, `daemon`.
    pub kind: String,
    pub text: String,
}

impl LogEntry {
    /// The line as `roam log` prints it. `time` formats a Unix time,
    /// normally as local `HH:MM` ([`crate::clock::local_hhmm`]).
    pub fn line(&self, time: &dyn Fn(i64) -> String) -> String {
        format!("{}  {}: {}", time(self.at), self.kind, self.text)
    }
}

#[derive(Debug)]
pub struct EventLog {
    path: PathBuf,
    max_bytes: u64,
    write: Mutex<()>,
}

impl EventLog {
    /// `~/.roam/local/events.jsonl`.
    pub fn path(layout: &Layout) -> PathBuf {
        layout.local_dir().join("events.jsonl")
    }

    /// The log at `path`. Once the file is larger than `max_bytes` it
    /// becomes `<path>.1`, replacing the previous one, so at most twice
    /// that is kept.
    pub fn new(path: impl Into<PathBuf>, max_bytes: u64) -> EventLog {
        EventLog {
            path: path.into(),
            max_bytes,
            write: Mutex::new(()),
        }
    }

    /// The log of this machine, to read it without a running daemon.
    pub fn open(layout: &Layout) -> EventLog {
        EventLog::new(EventLog::path(layout), DEFAULT_MAX_BYTES)
    }

    fn rotated(&self) -> PathBuf {
        let mut name = self.path.as_os_str().to_os_string();
        name.push(".1");
        PathBuf::from(name)
    }

    pub fn append(&self, entry: &LogEntry) -> Result<()> {
        let _guard = self.write.lock().unwrap_or_else(|e| e.into_inner());
        let io = |e| Error::io(&self.path, e);
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
        }
        let size = std::fs::metadata(&self.path).map_or(0, |m| m.len());
        if size > self.max_bytes {
            std::fs::rename(&self.path, self.rotated()).map_err(io)?;
        }
        let mut line = serde_json::to_string(entry).map_err(|e| Error::Json {
            path: self.path.clone(),
            message: e.to_string(),
        })?;
        line.push('\n');
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&self.path).map_err(io)?;
        file.write_all(line.as_bytes()).map_err(io)
    }

    /// The newest `limit` entries, newest first. Lines that do not parse
    /// (a write cut short by a crash) are skipped.
    pub fn tail(&self, limit: usize) -> Result<Vec<LogEntry>> {
        let mut out = read(&self.path)?;
        if out.len() < limit {
            let mut older = read(&self.rotated())?;
            older.append(&mut out);
            out = older;
        }
        out.reverse();
        out.truncate(limit);
        Ok(out)
    }
}

/// Default size at which the log rotates.
pub const DEFAULT_MAX_BYTES: u64 = 1024 * 1024;

fn read(path: &Path) -> Result<Vec<LogEntry>> {
    let text = match std::fs::read(path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(Error::io(path, e)),
    };
    Ok(text
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(at: i64, text: &str) -> LogEntry {
        LogEntry {
            at,
            kind: "sleep".to_string(),
            text: text.to_string(),
        }
    }

    #[test]
    fn appends_rotates_and_tails() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("local/events.jsonl");
        let log = EventLog::new(&path, 200);
        assert!(log.tail(10).unwrap().is_empty());
        for i in 0..20 {
            log.append(&entry(i, &format!("14 files → desktop ✓ {i}s")))
                .unwrap();
        }
        // Rotated at least once, and never more than two files.
        assert!(tmp.path().join("local/events.jsonl.1").is_file());
        assert!(std::fs::metadata(&path).unwrap().len() < 400);
        let tail = log.tail(3).unwrap();
        assert_eq!(tail.iter().map(|e| e.at).collect::<Vec<_>>(), [19, 18, 17]);
        // Reaches into the rotated file when the current one is short.
        let more = log.tail(6).unwrap();
        assert_eq!(more.len(), 6);
        assert!(more.windows(2).all(|w| w[0].at == w[1].at + 1));

        // A torn line is skipped.
        std::fs::write(
            &path,
            "{\"at\":1,\"kind\":\"mise\",\"text\":\"x\"}\n{\"at\":2,",
        )
        .unwrap();
        assert_eq!(log.tail(1).unwrap()[0].kind, "mise");

        let line = entry(18 * 3600 + 120, "14 files → desktop ✓ 3s")
            .line(&roam_reconcile::freshness::hhmm_utc);
        assert_eq!(line, "18:02  sleep: 14 files → desktop ✓ 3s");
    }
}
