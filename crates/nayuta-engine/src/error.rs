//! Engine error type.

use std::path::PathBuf;

/// Errors raised while loading assets or running the engine.
#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("asset not found: {0}")]
    AssetMissing(PathBuf),

    #[error("assets directory not found (tried: {0})")]
    AssetsDirMissing(String),

    #[error("i/o error while accessing {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("invalid {kind} header: {detail}")]
    BadHeader { kind: &'static str, detail: String },

    #[error("truncated {kind}: needed {needed} bytes, file has {available}")]
    Truncated {
        kind: &'static str,
        needed: usize,
        available: usize,
    },

    #[error("ONNX Runtime unavailable: {0}")]
    OrtUnavailable(String),

    #[error("ONNX inference failed: {0}")]
    Inference(String),

    #[error("{0}")]
    Other(String),
}

impl EngineError {
    pub(crate) fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        EngineError::Io {
            path: path.into(),
            source,
        }
    }

    pub(crate) fn other(msg: impl Into<String>) -> Self {
        EngineError::Other(msg.into())
    }
}

/// Convenience alias used across the crate.
pub type Result<T> = std::result::Result<T, EngineError>;
