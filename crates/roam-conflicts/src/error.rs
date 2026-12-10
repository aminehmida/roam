use std::path::{Path, PathBuf};

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Core(#[from] roam_core::Error),
    #[error("{0}: not a Syncthing conflict file")]
    NotAConflict(PathBuf),
    #[error("{path}: not inside the sync root {root}")]
    OutsideRoot { path: PathBuf, root: PathBuf },
    #[error("{0}: not a regular file")]
    NotAFile(PathBuf),
    #[error("{0}: missing")]
    Missing(PathBuf),
    #[error("no conflict numbered {0}")]
    NoSuchRecord(u64),
    #[error("conflict {0} has no saved copy: {1}")]
    NoSavedCopy(u64, String),
    #[error(
        "conflict {0}: cannot tell which copy is yours; take the saved or the current copy explicitly"
    )]
    UnknownSide(u64),
}

pub(crate) fn io(path: impl AsRef<Path>, source: std::io::Error) -> Error {
    Error::Core(roam_core::Error::io(path.as_ref(), source))
}
