//! Typed request and reply shapes for the OTP `code` module.
//!
//! Encodes `code` BIF calls as Erlang terms and decodes the typed
//! replies. Pure functions over [`erly_etf::Term`]; no I/O, no
//! connection management. If you want to call a live code server
//! from Rust, use `erly-code-blocking` or `erly-code-tokio` instead,
//! which drive this codec over a dist connection.
//!
//! ## Quick start
//!
//! ```
//! use erly_code::encode_all_loaded_call;
//! use erly_symbols::Atom;
//!
//! let call = encode_all_loaded_call();
//!
//! // `call` is an `RpcEnvelope` with module=code, function=all_loaded.
//! // Hand it to your RPC driver; feed the reply back through
//! // `parse_all_loaded_reply`.
//! assert_eq!(call.module, Atom::known("code"));
//! assert_eq!(call.function, Atom::known("all_loaded"));
//! ```
//!
//! ## Background
//!
//! OTP's `code` module manages the BEAM's loaded-module table: which
//! modules are loaded, where their on-disk `.beam` files live, whether
//! the in-memory version still matches the file, and how old code
//! versions are retired when modules are hot-reloaded.
//!
//! If you are coming from Rust and have not worked with OTP: the BEAM
//! supports hot code loading. A running module can have two versions
//! alive at once (current and old); `code:purge/1` and
//! `code:soft_purge/1` retire the old version. `code:module_status/1`
//! tells you whether the loaded code still matches the file on disk.
//!
//! The codec covers nine BIF surfaces, split between read-only
//! inspection (`all_loaded`, `which`, `module_status`, `get_path`,
//! `get_mode`) and destructive mutation (`purge`, `soft_purge`).
//!
//! **Sans-io** means these are pure encode/decode functions. You call
//! `encode_*` to build the wire term, send it through whatever
//! transport you use, and pass the reply term to `parse_*` for a typed
//! result. The codec does not own a socket or a runtime.
//!
//! ## Main entry points
//!
//! **Encoding** (build call terms):
//! - [`encode_all_loaded_call`], [`encode_which_call`],
//!   [`encode_module_status_call`], [`encode_module_status_list_call`],
//!   [`encode_module_status_all_call`], [`encode_get_path_call`],
//!   [`encode_get_mode_call`].
//! - Mutating: [`encode_purge_call`], [`encode_soft_purge_call`].
//!
//! **Decoding** (parse reply terms):
//! - [`parse_all_loaded_reply`], [`parse_which_reply`],
//!   [`parse_module_status_reply`], [`parse_module_status_list_reply`],
//!   [`parse_module_status_all_reply`], [`parse_get_path_reply`],
//!   [`parse_get_mode_reply`].
//! - Mutating: [`parse_purge_reply`], [`parse_soft_purge_reply`].
//!
//! **Types**: [`ModuleEntry`], [`ModuleSource`], [`ModuleStatus`],
//! [`CodeMode`], [`PurgeResult`], [`SoftPurgeResult`].
//!
//! **Errors**: [`CodeError`] carries typed failures including `BadRpc`
//! (the peer's RPC layer returned an error), `UnexpectedReply` (the
//! reply did not match the expected shape), and per-field mismatch
//! variants for specific decoder failures.
//!
//! ## Related crates
//!
//! - `erly-code-blocking` - blocking client that owns the dist
//!   connection and drives this codec. Start here if you want to call
//!   a live code server.
//! - `erly-code-tokio` - async tokio sibling.
//!
//! ## Runtime stance
//!
//! Sans-io. Pure functions over [`erly_etf::Term`]. No I/O, no
//! connection management, no threads, no logging.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod decoding;
mod encoding;
mod error;
mod types;

pub use decoding::{
    parse_all_loaded_reply, parse_get_mode_reply, parse_get_path_reply,
    parse_module_status_all_reply, parse_module_status_list_reply, parse_module_status_reply,
    parse_purge_reply, parse_soft_purge_reply, parse_which_reply,
};
pub use encoding::{
    RpcEnvelope, encode_all_loaded_call, encode_get_mode_call, encode_get_path_call,
    encode_module_status_all_call, encode_module_status_call, encode_module_status_list_call,
    encode_purge_call, encode_soft_purge_call, encode_which_call,
};
pub use error::{CodeError, TermDescription};
pub use types::{CodeMode, ModuleEntry, ModuleSource, ModuleStatus, PurgeResult, SoftPurgeResult};
