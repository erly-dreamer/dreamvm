//! Sans-io codec for whole-file, metadata, mutation, and link operations in
//! OTP's `file` module.
//!
//! Encodes file-system calls as Erlang terms and decodes the
//! typed replies ([`FileInfo`], [`FileType`], [`Access`]) and POSIX
//! error atoms ([`PosixError`]). Pure functions over
//! [`erly_etf::Term`]; no I/O, no connection management. If you want
//! to call a live node from Rust, use `erly-file-blocking` or
//! `erly-file-tokio`.
//!
//! ## Quick start
//!
//! ```
//! use erly_inspect::file::encode_read_file_call;
//! use erly_symbols::Atom;
//!
//! let call = encode_read_file_call("/etc/hostname");
//!
//! // `call` is an `RpcEnvelope` with module=file, function=read_file.
//! // Hand it to your RPC driver; feed the reply back through
//! // `parse_read_file_reply`.
//! assert_eq!(call.module, Atom::known("file"));
//! assert_eq!(call.function, Atom::known("read_file"));
//! ```
//!
//! ## Background
//!
//! OTP's `file` module is the standard-library entry point for
//! filesystem operations. This crate covers whole-file reads and writes,
//! directory inspection and mutation, metadata queries and changes, and hard
//! and symbolic links. Stateful file handles from `file:open/2` remain a
//! separate protocol.
//!
//! **Sans-io** means these are pure encode and decode functions. You
//! call an `encode_*` function to build the wire term, send it
//! through whatever transport you use, and pass the reply term to a
//! `parse_*` function for a typed result. The codec does not own a
//! socket or a runtime.
//!
//! ## Main entry points
//!
//! **Encoding** (build call terms):
//! - Reads and metadata: [`encode_read_file_call`],
//!   [`encode_list_dir_call`], [`encode_read_file_info_call`].
//! - Mutations: [`encode_write_file_call`],
//!   [`encode_write_file_with_options_call`], [`encode_delete_call`],
//!   [`encode_rename_call`], [`encode_make_dir_call`],
//!   [`encode_del_dir_call`], [`encode_change_owner_call`],
//!   [`encode_change_mode_call`], [`encode_change_time_call`].
//! - Links: [`encode_read_link_call`], [`encode_read_link_info_call`],
//!   [`encode_make_link_call`], [`encode_make_symlink_call`].
//!
//! **Decoding** (parse reply terms):
//! - [`parse_read_file_reply`] (takes an optional `max_bytes` cap),
//!   [`parse_list_dir_reply`], [`parse_file_info_reply`],
//!   [`parse_read_link_reply`], [`parse_mutation_reply`].
//!
//! **Types**: [`FileInfo`] (the `#file_info{}` mirror), [`FileType`],
//! [`Access`], [`FileTime`], [`FileTimeFormat`], [`FileInfoOptions`],
//! [`WriteFileOption`], [`FileDateTime`].
//! Every `FileInfo` field is an `Option`: OTP's record contract permits
//! `undefined` in every slot, and the codec preserves that absence instead of
//! substituting a zero or guessed value.
//!
//! **Errors**: [`FileError`] carries typed failures including `BadRpc`
//! (the peer's RPC layer returned an error), `Posix` (a typed POSIX
//! atom from the `file` module), and `UnexpectedReply` (the reply did
//! not match the expected shape). `BadRpc` retains the peer's reason
//! term verbatim without rebuilding its nested storage.
//!
//! ## Related crates
//!
//! - `erly-file-blocking` - blocking client that owns the dist
//!   connection and drives this codec. Start here if you want to call
//!   a live node.
//! - `erly-file-tokio` - async client for tokio applications.
//!
//! ## Runtime stance and limitations
//!
//! Sans-io. Pure functions over [`erly_etf::Term`]. No I/O, no
//! connection management, no threads, no logging.
//!
//! The `max_bytes` parameter on [`parse_read_file_reply`] is a memory
//! cap for callers who know the file size is bounded. It is not a
//! defence against untrusted input. Pass `None` to accept any size.
mod decoding;
mod encoding;
mod error;
mod types;

pub use decoding::{
    parse_file_info_reply, parse_list_dir_reply, parse_mutation_reply, parse_read_file_info_reply,
    parse_read_file_reply, parse_read_link_reply,
};
pub use encoding::{
    RpcEnvelope, encode_change_mode_call, encode_change_owner_call, encode_change_time_call,
    encode_del_dir_call, encode_delete_call, encode_list_dir_call, encode_make_dir_call,
    encode_make_link_call, encode_make_symlink_call, encode_read_file_call,
    encode_read_file_info_call, encode_read_file_info_with_options_call,
    encode_read_file_info_with_opts_call, encode_read_link_call, encode_read_link_info_call,
    encode_read_link_info_with_options_call, encode_rename_call, encode_write_file_call,
    encode_write_file_with_options_call,
};
pub use error::{FileError, PosixError, TermDescription};
pub use types::{
    Access, FileDateTime, FileInfo, FileInfoOptions, FileTime, FileTimeFormat, FileType,
    WriteFileOption,
};

// The workspace vocabulary this crate's own public surface hands back,
// re-exported so a caller does not need a second dependency to name
// something it was given.
pub use erly_etf::Term;

#[cfg(feature = "blocking")]
pub mod blocking;
pub mod calls;
#[cfg(feature = "tokio")]
pub mod tokio;
