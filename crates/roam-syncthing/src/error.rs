//! Errors of the Syncthing transport.

use std::path::PathBuf;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Nothing answered at the REST address.
    #[error("Syncthing is not running or not reachable at {url} ({detail})")]
    NotRunning { url: String, detail: String },
    /// Syncthing answered 401 or 403: the API key is wrong or missing.
    #[error(
        "Syncthing at {url} rejected the API key (HTTP {status}); \
         check the key in Syncthing's config.xml or ROAM_SYNCTHING_API_KEY"
    )]
    Unauthorized { url: String, status: u16 },
    #[error("Syncthing did not answer {method} {path} within {seconds}s")]
    Timeout {
        method: &'static str,
        path: String,
        seconds: u64,
    },
    /// Any other non-success status. `message` is Syncthing's own text.
    #[error("Syncthing answered {method} {path} with HTTP {status}: {message}")]
    Api {
        method: &'static str,
        path: String,
        status: u16,
        message: String,
    },
    /// The answer was not the JSON roam expects.
    #[error("unexpected answer from Syncthing for {path}: {message}")]
    Protocol { path: String, message: String },
    #[error(
        "Syncthing's config.xml was not found (looked in: {tried}). \
         Is Syncthing installed and started once? \
         Set ROAM_SYNCTHING_CONFIG to its config.xml or folder if it lives elsewhere"
    )]
    ConfigNotFound { tried: String },
    /// config.xml exists but can't be read or used.
    #[error("{path}: {message}")]
    Config { path: PathBuf, message: String },
    /// A setup roam can't talk to yet (HTTPS GUI, Unix socket GUI).
    #[error("{0}")]
    Unsupported(String),
    #[error("{0}")]
    Invalid(String),
}

impl Error {
    pub(crate) fn protocol(path: &str, message: impl Into<String>) -> Self {
        Error::Protocol {
            path: path.to_string(),
            message: message.into(),
        }
    }
}

impl From<Error> for roam_core::Error {
    fn from(e: Error) -> Self {
        roam_core::Error::Transport(e.to_string())
    }
}
