//! Async tokio client for OTP whole-file, metadata, mutation, and link calls.
//!
//! [`FileTokioClient`] drives the sans-io `erly-file` codec over a tokio
//! distribution adapter. Its operation names match `erly-file-blocking`, but
//! calls await a shared background driver instead of blocking the current
//! thread.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_inspect::file::tokio::{
//!     ConnectOptions, DFlags, FileTokioClient, HandshakeIdentity,
//!     HandshakeRole,
//! };
//! use erly_symbols::NodeName;
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("erly@127.0.0.1")?,
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1")?;
//! let client = FileTokioClient::connect(
//!     &local,
//!     &peer,
//!     "cookie",
//!     &ConnectOptions::default(),
//! )
//! .await?;
//! let bytes = client.read_file("/etc/hostname").await?;
//! assert!(!bytes.is_empty());
//! let _ = client.close().await;
//! # Ok(())
//! # }
//! ```
//!
//! All public async calls are cancellation-state-safe. Dropping a call future
//! leaves the client usable, though the peer may finish an already-sent RPC.
mod client;
mod error;

pub use client::{DEFAULT_MAX_BYTES, FileTokioClient};
pub use error::FileTokioClientError;

pub use crate::deps::erly_erldist::{
    AsyncAdapter, DFlags, HandshakeIdentity, HandshakeRole, PeerInfo,
};
pub use crate::deps::erly_erldist_tokio::{ConnectOptions, DistTokioError};

// Re-export the workspace types this crate's own public surface hands
// back, so a caller does not need a second dependency to name
// something it was given.
pub use crate::deps::erly_rpc::Rpc;
pub use crate::deps::erly_rpc_tokio::{ClosedReason, ShutdownResult};
pub use crate::file::{
    Access, FileDateTime, FileError, FileInfo, FileInfoOptions, FileTime, FileTimeFormat, FileType,
    PosixError, TermDescription, WriteFileOption,
};
pub use erly_symbols::NodeName;

// Re-export the term and rpc-marker types carried by public error
// variants (`BadRpc { reason }`, `ZeroCreation`, `SpawnNotNegotiated`) so
// callers pattern-matching them need no direct `erly-etf` / `erly-dist`
// dependency.
pub use crate::deps::erly_rpc::{SpawnNotNegotiated, ZeroCreation};
pub use erly_etf::Term;
