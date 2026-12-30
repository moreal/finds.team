//! Use cases and the ports they need. Adapters implement [`ports`]; nothing here performs I/O.

pub mod actor;
pub mod audit;
pub mod command;
pub mod connection;
pub mod crawl;
pub mod identity;
pub mod maintenance;
pub mod operations;
pub mod ports;
pub mod registration;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
pub mod wire;

use finds_domain::Invalid;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// An adapter failure. The message must not contain bound values or personal data.
    #[error("{0}")]
    Infrastructure(String),
    #[error("{0}")]
    Invariant(&'static str),
    /// Unsupported persisted data must never be treated as a fresh reservation.
    #[error("Unsupported stored command result")]
    UnsupportedCommandResult,
    #[error(transparent)]
    Invalid(#[from] Invalid),
}

pub type Result<T> = std::result::Result<T, Error>;

pub(crate) fn require(condition: bool, message: &'static str) -> std::result::Result<(), Invalid> {
    if condition { Ok(()) } else { Err(Invalid(message)) }
}
