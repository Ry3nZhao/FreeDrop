//! Error type shared by the whole crate.

use std::io;

/// Convenience alias used throughout FreeDrop.
pub type Result<T> = std::result::Result<T, Error>;

/// Everything that can go wrong inside the core library.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("i/o error: {0}")]
    Io(#[from] io::Error),
    /// The peer sent something that violates the protocol.
    #[error("protocol error: {0}")]
    Protocol(String),
    /// The peer answered with an explicit error frame.
    #[error("peer reported an error ({code}): {message}")]
    Remote { code: String, message: String },
    #[error("no compatible protocol version (peer supports {peer_min}..={peer_max})")]
    Version { peer_min: u16, peer_max: u16 },
    #[error("device not found: {0}")]
    DeviceNotFound(String),
    #[error("device is not reachable right now")]
    Offline,
    #[error("transfer not found")]
    TransferNotFound,
    #[error("invalid state: {0}")]
    InvalidState(String),
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("pairing failed: {0}")]
    Pairing(String),
    #[error("cryptographic check failed: {0}")]
    Crypto(String),
    #[error("transport error: {0}")]
    Transport(String),
    #[error("discovery error: {0}")]
    Discovery(String),
    #[error("storage error: {0}")]
    Storage(String),
    #[error("unsafe path rejected: {0}")]
    UnsafePath(String),
    #[error("cancelled")]
    Cancelled,
    #[error("timed out")]
    Timeout,
}

impl Error {
    pub(crate) fn protocol(msg: impl Into<String>) -> Self {
        Error::Protocol(msg.into())
    }
}
