//! Blocking client for OTP file-system queries.
//!
//! Connects to a BEAM node over the Erlang distribution protocol and reads
//! files, mutates paths, and manages links with typed results. Owns the dist
//! connection; each method is a synchronous round-trip.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_inspect::file::blocking::{
//!     ConnectOptions, DFlags, FileClient, HandshakeIdentity, HandshakeRole,
//! };
//! use erly_symbols::NodeName;
//!
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("erly@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//!
//! let mut client = FileClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default(),
//! ).unwrap();
//!
//! let hostname = client.read_file("/etc/hostname").unwrap();
//! let entries = client.list_dir("/etc").unwrap();
//!
//! client.close();
//! ```
//!
//! ## Background
//!
//! This crate is the blocking sibling of the file family. The sans-io codec
//! (`erly-file`) owns the wire shapes and reply parsers; this crate owns the
//! connection lifecycle and the request/reply round-trip. You call
//! [`FileClient::connect`], invoke methods, and get typed values back without
//! hand-assembling RPC envelopes.
//!
//! If you are coming from the BEAM side: this is the Rust equivalent of calling
//! `rpc:call(Node, file, read_file, [Path])` from an Erlang shell, except the
//! reply is typed (`Vec<u8>` rather than a raw binary, [`FileInfo`] rather than
//! a `#file_info{}` record tuple).
//!
//! If you need full protocol control (custom transport, pooling, etc.), use the
//! `erly-file` codec directly.
//!
//! ## Main entry points
//!
//! - [`FileClient`] - the client handle. Construct via
//!   [`FileClient::connect`] (standalone) or [`FileClient::with_adapter`]
//!   (pre-existing transport).
//! - **Query methods**: `read_file`, `read_file_with_max`, `list_dir`,
//!   `read_file_info`, `read_link`, `read_link_info`.
//! - **Mutation methods**: `write_file`, `delete`, `rename`, `make_dir`,
//!   `del_dir`, `change_owner`, `change_mode`, `change_time`, `make_link`,
//!   `make_symlink`.
//! - `close` - shuts down the connection.
//! - `set_rpc_timeout` / `rpc_timeout` - per-client timeout control.
//!
//! The codec types ([`FileInfo`], [`FileType`], [`Access`], etc.) are
//! re-exported so you do not need a separate `erly-file` dependency for the
//! common cases.
//!
//! ## Related crates
//!
//! - `erly-file` - the sans-io codec. Use directly if you drive your own
//!   transport.
//! - `erly-file-tokio` - async sibling with the same operation surface.
//!
//! ## Runtime stance
//!
//! Blocking. The client owns a TCP connection thread. Each method call blocks
//! until the reply arrives or the configured timeout expires. [`FileClient`] is
//! not `Clone`; share it via `Arc<Mutex<>>` if multiple callers need access.
//!
//! `read_file` applies a default cap of [`DEFAULT_MAX_BYTES`] (16 MiB) to bound
//! heap use when the file size is not known in advance. Override per-call with
//! [`FileClient::read_file_with_max`].
mod client;
mod error;

pub use crate::file::{
    Access, FileDateTime, FileError, FileInfo, FileInfoOptions, FileTime, FileTimeFormat, FileType,
    PosixError, TermDescription, WriteFileOption,
};
pub use client::{DEFAULT_MAX_BYTES, FileClient};
pub use error::FileClientError;

// Re-export the upstream dist / connection types callers compose with, so a
// live-client caller does not need a second dep just to name them.
pub use crate::deps::erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use crate::deps::erly_erldist_blocking::{
    Adapter, ConnectOptions, DistBlockingError, DistConnection,
};

// Re-export the term and rpc-marker types carried by public error
// variants (`BadRpc { reason }`, `ZeroCreation`) so callers
// pattern-matching them need no direct `erly-etf` / `erly-dist`
// dependency.
pub use crate::deps::erly_rpc::{Rpc, ZeroCreation};
pub use erly_etf::Term;
pub use erly_symbols::NodeName;
