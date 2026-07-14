//! Typed request and reply shapes for the OTP `application` BIF family.
//!
//! Encodes `application` module calls as Erlang terms and decodes the typed
//! replies. Pure functions over [`erly_etf::Term`]; no I/O, no connection
//! management. If you want to query a live node from Rust, use
//! `erly-app-runtime-blocking` or `erly-app-runtime-tokio` instead,
//! which drive this codec over a dist connection.
//!
//! ## Quick start
//!
//! ```
//! use erly_app_runtime::encode_which_applications_call;
//! use erly_symbols::Atom;
//!
//! let call = encode_which_applications_call();
//!
//! // `call` is an `RpcEnvelope` ready to hand to your RPC driver. Feed
//! // the reply back through `parse_which_applications_reply`.
//! assert_eq!(call.module, Atom::known("application"));
//! assert_eq!(call.function, Atom::known("which_applications"));
//! ```
//!
//! ## Background
//!
//! OTP's `application` behaviour groups code and resources into a named
//! unit described by a `.app` resource: modules, registered names,
//! dependencies, a callback module, and an environment proplist. The
//! `application` module in `kernel` introspects running and loaded
//! applications, reads their environment, and looks up spec keys.
//!
//! If you are coming from Rust and have not worked with OTP: an
//! application is roughly an OS-level service or library, started and
//! stopped as a unit. The six queries this codec covers:
//!
//! - `which_applications/0` lists currently running applications.
//! - `loaded_applications/0` lists all loaded applications.
//! - `get_all_env/1` returns the full environment proplist for an app.
//! - `get_all_key/1` returns the full spec key set for an app.
//! - `get_application/1` finds the application a pid or module belongs to.
//! - `get_key/2` returns one spec key for an app.
//!
//! **Sans-io** means these are pure encode/decode functions. You call
//! `encode_*` to build the wire term, send it through whatever transport
//! you use, and pass the reply term to `parse_*` for a typed result. The
//! codec does not own a socket or a runtime.
//!
//! ## Main entry points
//!
//! **Encoding** (build call terms): [`encode_which_applications_call`],
//! [`encode_which_applications_with_timeout_call`],
//! [`encode_loaded_applications_call`], [`encode_get_all_env_call`],
//! [`encode_get_all_key_call`], [`encode_get_application_call`],
//! [`encode_get_key_call`].
//!
//! **Decoding** (parse reply terms): [`parse_which_applications_reply`],
//! [`parse_loaded_applications_reply`], [`parse_get_all_env_reply`],
//! [`parse_get_all_key_reply`], [`parse_get_application_reply`],
//! [`parse_get_key_reply`].
//!
//! **Types**: [`ApplicationEntry`] (one running-app row), [`AppKeys`] (the
//! full spec key set), [`ApplicationKeyValue`] (one key's value),
//! [`ApplicationKey`] (the closed key enum), [`AppTimeout`] (the
//! `which_applications/1` timeout argument), [`PidOrModule`] (the
//! `get_application/1` argument).
//!
//! **Errors**: [`AppRuntimeError`] carries typed failures including
//! `BadRpc` (the peer's RPC layer returned an error), `UnexpectedReply`
//! (the reply did not match the expected shape), and `DecodeKey` for a
//! specific key value that did not decode.
//!
//! ## Related crates
//!
//! - `erly-app-runtime-blocking` - blocking client that owns the dist
//!   connection and drives this codec. Start here if you want to query a
//!   live node.
//! - `erly-app-runtime-tokio` - async tokio sibling.
//!
//! ## Runtime stance
//!
//! Sans-io. Pure functions over [`erly_etf::Term`]. No I/O, no connection
//! management, no threads, no logging.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod decoding;
mod encoding;
mod error;
mod keys;
mod types;

pub use decoding::{
    parse_get_all_env_reply, parse_get_all_key_reply, parse_get_application_reply,
    parse_get_key_reply, parse_loaded_applications_reply, parse_which_applications_reply,
};
pub use encoding::{
    RpcEnvelope, encode_get_all_env_call, encode_get_all_key_call, encode_get_application_call,
    encode_get_key_call, encode_loaded_applications_call, encode_which_applications_call,
    encode_which_applications_with_timeout_call,
};
pub use error::{AppRuntimeError, ErrorKey, TermDescription};
pub use keys::ApplicationKey;
pub use types::{
    AppKeys, AppTimeout, ApplicationEntry, ApplicationKeyValue, IntegerOrInfinity, ModCallback,
    PidOrModule, StartPhase,
};
