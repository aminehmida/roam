use std::path::PathBuf;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Core(#[from] roam_core::Error),
    #[error("unknown machine {machine:?} (known: {known})")]
    UnknownMachine { machine: String, known: String },
    #[error("{0} is not inside a roam context")]
    NotInContext(PathBuf),
    #[error("{0} is not a roam context")]
    NotAContext(PathBuf),
    #[error("{path} is outside the context {context}")]
    PathOutsideContext { path: PathBuf, context: PathBuf },
    #[error("invalid versioning {0:?} (expected `trashcan:<N>d` or `off`)")]
    InvalidVersioning(String),
    #[error("{0}")]
    Invalid(String),
    /// An action of a plan failed; the actions after it were not run.
    #[error("{action}: {source}")]
    Apply {
        action: String,
        #[source]
        source: roam_core::Error,
    },
}
