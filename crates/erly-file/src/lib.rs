//! Sans-io codec for `file:read_file/1`, `file:list_dir/1`, and
//! `file:read_file_info/1`.
//!
//! Encodes the three file-system BIFs as Erlang terms and decodes the
//! typed replies ([`FileInfo`], [`FileType`], [`Access`]) and POSIX
//! error atoms ([`PosixError`]). Pure functions over
//! [`erly_etf::Term`]; no I/O, no connection management. If you want
//! to call a live node from Rust, use `erly-file-blocking`, which
//! drives this codec over a dist connection.
//!
//! ## Quick start
//!
//! ```
//! use erly_file::encode_read_file_call;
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
//! filesystem operations. The three BIFs this crate covers are the
//! common introspection surface: `read_file/1` reads an entire file
//! into a binary, `list_dir/1` lists directory entries, and
//! `read_file_info/1` returns a `#file_info{}` record with size,
//! type, timestamps, and Unix mode and ownership fields.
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
//! - [`encode_read_file_call`], [`encode_list_dir_call`],
//!   [`encode_read_file_info_call`],
//!   [`encode_read_file_info_with_opts_call`] (controls the
//!   `{time, local | universal | posix}` option).
//!
//! **Decoding** (parse reply terms):
//! - [`parse_read_file_reply`] (takes an optional `max_bytes` cap),
//!   [`parse_list_dir_reply`], [`parse_read_file_info_reply`].
//!
//! **Types**: [`FileInfo`] (the `#file_info{}` mirror), [`FileType`],
//! [`Access`], [`FileTime`], [`FileTimeFormat`].
//! Every `FileInfo` field is an `Option`: OTP's record contract permits
//! `undefined` in every slot, and the codec preserves that absence instead of
//! substituting a zero or guessed value.
//!
//! **Errors**: [`FileError`] carries typed failures including `BadRpc`
//! (the peer's RPC layer returned an error), `Posix` (a typed POSIX
//! atom from the `file` module), and `UnexpectedReply` (the reply did
//! not match the expected shape).
//!
//! ## Related crates
//!
//! - `erly-file-blocking` - blocking client that owns the dist
//!   connection and drives this codec. Start here if you want to call
//!   a live node.
//!
//! ## Runtime stance and limitations
//!
//! Sans-io. Pure functions over [`erly_etf::Term`]. No I/O, no
//! connection management, no threads, no logging.
//!
//! The `max_bytes` parameter on [`parse_read_file_reply`] is a memory
//! cap for callers who know the file size is bounded. It is not a
//! defence against untrusted input. Pass `None` to accept any size.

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
