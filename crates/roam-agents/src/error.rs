use std::path::PathBuf;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Core(#[from] roam_core::Error),
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{path}: {message}")]
    Settings { path: PathBuf, message: String },
    #[error("no session matches {0:?}")]
    NoSuchSession(String),
    #[error("{selector:?} matches {} sessions: {}", .candidates.len(), .candidates.join(", "))]
    AmbiguousSession {
        selector: String,
        /// Ids of the sessions that match.
        candidates: Vec<String>,
    },
    #[error(
        "session {id} ran in {dir}, which does not exist on this machine{}",
        .machine.as_ref().map(|m| format!(" (last written on {m})")).unwrap_or_default()
    )]
    DirectoryMissing {
        id: String,
        dir: PathBuf,
        /// The machine that last wrote the session, when known.
        machine: Option<String>,
    },
    #[error("session {id}: its working directory is not recorded in {transcript}")]
    DirectoryUnknown { id: String, transcript: PathBuf },
    #[error("no adapter with a `sessions` table for {0:?}")]
    NotAnAgent(String),
    #[error("{0}")]
    Other(String),
}

impl Error {
    pub(crate) fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Error {
        Error::Io {
            path: path.into(),
            source,
        }
    }
}
