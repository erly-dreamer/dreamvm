//! Sans-io codec for `file:read_file/1`, `file:list_dir/1`, and
//! `file:read_file_info/1`.
//!
//! This crate owns the wire encoders, reply decoders, the typed reply shapes
//! (`FileInfo`, `FileType`, `Access`), the posix-error enum (`PosixError`),
//! and the codec error type (`FileError`). Pure functions over
//! `rizer_etf::Term`; no I/O, no connection management, no `Adapter`.
//!
//! Consumers compose the codec with their own I/O strategy:
//!
//! - The live consumer: `rizer-file-blocking` calls the encoders, drives the
//!   round trips through a `rizer-erldist-blocking` adapter, and feeds replies
//!   back through the decoders.
//! - Any sans-io consumer that wants to inspect remote file-system entries
//!   without owning a connection.
//!
//! The `max_bytes` parameter on `parse_read_file_reply` is a correctness bound
//! (not a security limit): it lets the caller cap memory consumption when the
//! file size is known to be bounded. Pass `None` to accept any size.
//!
//! See `docs/crates/rizer-file.md` for full scope, behavioural guarantees,
//! performance budget, and test strategy.
//!
//! Layer 4 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `rizer-rpc` per ADR 0009. Sans-io per ADR 0002.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod decoding;
mod encoding;
mod error;
mod types;

pub use decoding::{parse_list_dir_reply, parse_read_file_info_reply, parse_read_file_reply};
pub use encoding::{
    RpcEnvelope, encode_list_dir_call, encode_read_file_call, encode_read_file_info_call,
    encode_read_file_info_with_opts_call,
};
pub use error::{FileError, PosixError, TermDescription};
pub use types::{Access, FileInfo, FileTime, FileTimeFormat, FileType};
