//! Errors for the tokio EPMD host.

use std::io;
use std::net::SocketAddr;

use thiserror::Error;

/// Errors raised while binding or serving the EPMD host.
#[derive(Debug, Error)]
pub enum EpmdHostError {
    /// Binding the listener socket failed.
    #[error("failed to bind EPMD listener on {addr}: {source}")]
    Bind {
        /// The address the listener tried to bind.
        addr: SocketAddr,
        /// The underlying I/O error.
        source: io::Error,
    },
    /// Querying the listener's own bound address failed.
    #[error("failed to query the bound EPMD address: {source}")]
    LocalAddress {
        /// The underlying I/O error.
        source: io::Error,
    },
    /// Accepting a connection failed.
    #[error("failed to accept EPMD connection: {source}")]
    Accept {
        /// The underlying I/O error.
        source: io::Error,
    },
}
