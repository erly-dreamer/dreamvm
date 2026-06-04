//! Live client for `file:read_file/1`, `file:list_dir/1`, and
//! `file:read_file_info/1`.
//!
//! This crate wraps the sans-io `erly-file` codec with a blocking I/O
//! adapter and exposes the three BIFs as direct method calls on
//! [`FileClient`].
//!
//! ## Entry points
//!
//! - [`FileClient::connect`] -- standalone Mode-A consumer (fabricated identity,
//!   no `erly-node-blocking` needed). Uses [`erly_erldist_blocking::DistConnection`].
//! - [`FileClient::with_adapter`] -- non-default transports (TLS, bespoke
//!   adapters) and test injection via `MockAdapter`. Per ADR 0024, a future
//!   `with_node(&Node)` entry point will cover multi-family adapter sharing.
//!
//! ## Default cap
//!
//! `read_file` applies a default cap of 16 MiB. Use [`FileClient::read_file_with_max`]
//! for an explicit cap when the file size is known to be bounded differently.
//!
//! See `docs/crates/erly-file-blocking.md` for full scope, behavioural
//! guarantees, and test strategy.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Sans-io rule: std::net
//! only, no tokio, no async-std.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;

pub use client::{DEFAULT_MAX_BYTES, FileClient};
pub use erly_file::{Access, FileError, FileInfo, FileTime, FileTimeFormat, FileType, PosixError};
pub use error::FileClientError;
