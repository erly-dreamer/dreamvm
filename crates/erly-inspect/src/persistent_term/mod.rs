//! Encode and decode the OTP `persistent_term` surface as Erlang terms.
//!
//! Pure functions over [`erly_etf::Term`]; no I/O, no connection
//! management, no `Adapter`. If you want to call a live
//! `persistent_term` from Rust, use `erly-persistent-term-blocking`
//! or `erly-persistent-term-tokio`, which drive this codec over a
//! dist connection.
//!
//! ## Quick start
//!
//! ```
//! use erly_inspect::persistent_term::encode_info_call;
//! use erly_symbols::Atom;
//!
//! let call = encode_info_call();
//!
//! // `call` is an `RpcEnvelope` with module=persistent_term, function=info.
//! // Hand it to your RPC driver; feed the reply back through
//! // `parse_info_reply`.
//! assert_eq!(call.module, Atom::known("persistent_term"));
//! assert_eq!(call.function, Atom::known("info"));
//! ```
//!
//! ## Background
//!
//! OTP's `persistent_term` module is a process-local store for terms
//! that change rarely and are read from many processes. A
//! `put(Key, Value)` stores a term; `get(Key)` reads it back without
//! copying. The BIFs this codec covers:
//!
//! - `get/0` returns the entire dictionary as a list of `{Key, Value}`
//!   2-tuples.
//! - `get/1` returns the value for a key; raises `error:badarg` if the
//!   key is absent (the decoder maps the wrapped EXIT shape to `None`).
//! - `get/2` returns the value for a key, or a caller-supplied default
//!   if the key is absent; never raises.
//! - `info/0` returns `#{count, memory}` statistics as a typed
//!   [`PersistentTermInfo`].
//! - `put/2` stores a value under a key; returns `ok`.
//! - `put_new/2` stores only when absent; returns `ok` for a new key or the
//!   same existing value and raises `badarg` for a different existing value.
//! - `erase/1` removes the term under a key; returns `true` if a term
//!   was present, `false` otherwise.
//!
//! If you are coming from Rust: think of `persistent_term` as a
//! read-mostly concurrent map shared across the BEAM, where reads are
//! cheap because the term is shared by reference rather than copied
//! per reader.
//!
//! ## Main entry points
//!
//! **Encoding** (build call terms):
//! - [`encode_get_all_call`], [`encode_get_call`],
//!   [`encode_get_default_call`], [`encode_info_call`],
//!   [`encode_put_call`], [`encode_put_new_call`], [`encode_erase_call`].
//!
//! **Decoding** (parse reply terms):
//! - [`parse_get_all_reply`], [`parse_get_reply`],
//!   [`parse_get_default_reply`], [`parse_info_reply`],
//!   [`parse_put_reply`], [`parse_put_new_reply`], [`parse_erase_reply`].
//!
//! **Types**: [`PersistentTermInfo`] (the `info/0` reply struct).
//!
//! **Errors**: [`PersistentTermError`] carries typed failures:
//! `BadRpc` (the peer's RPC layer returned an error) and
//! `UnexpectedReply` (the reply did not match the expected shape).
//!
//! ## Related crates
//!
//! - `erly-persistent-term-blocking` - blocking client that owns the
//!   dist connection and drives this codec. Start here if you want to
//!   call a live node.
//! - `erly-persistent-term-tokio` - async tokio sibling.
//!
//! ## Runtime stance
//!
//! Sans-io. Pure functions over [`erly_etf::Term`]. No I/O, no
//! connection management, no threads, no logging. The codec covers the
//! query BIFs (`get/0`, `get/1`, `get/2`, `info/0`) and the mutation
//! BIFs (`put/2`, `put_new/2`, `erase/1`). `put_new/2` requires an OTP
//! 28.4+ peer; older peers return their normal `undef` RPC error.
mod decoding;
mod encoding;
mod error;
mod types;

pub use decoding::{
    parse_erase_reply, parse_get_all_reply, parse_get_default_reply, parse_get_reply,
    parse_info_reply, parse_put_new_reply, parse_put_reply,
};
pub use encoding::{
    RpcEnvelope, encode_erase_call, encode_get_all_call, encode_get_call, encode_get_default_call,
    encode_info_call, encode_put_call, encode_put_new_call,
};
pub use error::PersistentTermError;
pub use types::PersistentTermInfo;

// The workspace vocabulary this crate's own public surface hands back,
// re-exported so a caller does not need a second dependency to name
// something it was given.
pub use erly_etf::Term;

#[cfg(feature = "blocking")]
pub mod blocking;
pub mod calls;
#[cfg(feature = "tokio")]
pub mod tokio;
