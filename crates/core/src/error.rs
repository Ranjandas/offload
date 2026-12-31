use std::path::PathBuf;

use thiserror::Error;

/// Unified error type for `offload-core`.
#[derive(Debug, Error)]
pub enum OffloadError {
    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("device not found: {0}")]
    DeviceNotFound(String),

    #[error("device is busy or locked: {0}")]
    DeviceBusy(String),

    #[error("media item not found: {0}")]
    MediaNotFound(String),

    #[error("preview extraction failed for {path}: {reason}")]
    Preview { path: PathBuf, reason: String },

    #[error("camera backend error: {0}")]
    Camera(String),

    #[error("verification failed for {path}: {reason}")]
    Verification { path: PathBuf, reason: String },

    #[error("operation cancelled")]
    Cancelled,
}

impl OffloadError {
    pub fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }
}

pub type Result<T> = std::result::Result<T, OffloadError>;
