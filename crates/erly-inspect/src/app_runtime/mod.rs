//! Typed request and reply shapes for the OTP `application` module's
//! RPC surface.
//!
//! Encodes `application` module calls as Erlang terms and decodes the typed
//! replies. Pure functions over [`erly_etf::Term`]; no I/O, no connection
//! management. If you want to query a live node from Rust, use the
//! `crate::app_runtime::blocking` (feature `blocking`) or
//! `crate::app_runtime::tokio` (feature `tokio`) clients instead,
//! which drive this codec over a dist connection.
//!
//! ## Quick start
//!
//! ```
//! use erly_inspect::app_runtime::encode_which_applications_call;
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
//! - `which_applications/0` lists currently running applications; a `/1`
//!   form takes an [`AppTimeout`] (see
//!   [`encode_which_applications_with_timeout_call`]).
//! - `loaded_applications/0` lists all loaded applications.
//! - `get_all_env/1` returns the full environment proplist for an app.
//! - `get_all_key/1` returns the controller's fixed spec key row for an
//!   app.
//! - `get_application/1` finds the application a pid or module belongs to.
//! - `get_key/2` returns one spec key for an app.
//!
//! Alongside the queries, this codec also covers the application-lifecycle
//! mutation functions: `load/1`, `unload/1`, `start/1,2`, `stop/1`,
//! `ensure_started/1,2`, `ensure_all_started/1,2,3`, `permit/2`,
//! `set_env/1,2,3,4`, and `unset_env/2,3`.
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
//! [`encode_get_key_call`], [`encode_load_call`], [`encode_unload_call`],
//! [`encode_start_call`], [`encode_start_with_type_call`],
//! [`encode_stop_call`], [`encode_ensure_started_call`],
//! [`encode_ensure_started_with_type_call`],
//! [`encode_ensure_all_started_call`],
//! [`encode_ensure_all_started_with_type_call`],
//! [`encode_ensure_all_started_with_mode_call`], [`encode_permit_call`],
//! [`encode_set_env_call`], [`encode_set_env_with_opts_call`],
//! [`encode_set_env_kv_call`], [`encode_set_env_kv_with_opts_call`],
//! [`encode_unset_env_call`], [`encode_unset_env_with_opts_call`].
//!
//! **Decoding** (parse reply terms): [`parse_which_applications_reply`],
//! [`parse_loaded_applications_reply`], [`parse_get_all_env_reply`],
//! [`parse_get_all_key_reply`], [`parse_get_application_reply`],
//! [`parse_get_key_reply`], [`parse_mutation_reply`] (the shared
//! `ok | {error, Reason}` decoder for `load`/`unload`/`start`/`stop`/
//! `ensure_started`/`permit`), [`parse_ok_reply`] (the shared bare-`ok`
//! decoder for `set_env`/`unset_env`), [`parse_ensure_all_started_reply`].
//!
//! **Types**: [`ApplicationEntry`] (one `{Name, Description, Vsn}` row, as
//! produced by both the running and the loaded listing), [`AppKeys`] (the
//! full spec key set), [`ApplicationKeyValue`] (one key's value),
//! [`ApplicationKey`] (the closed key enum), [`AppTimeout`] (the
//! `which_applications/1` timeout argument), [`PidOrModule`] (the
//! `get_application/1` argument), [`RestartType`] (`start`/`ensure_started`/
//! `ensure_all_started`'s restart classification), [`StartMode`]
//! (`ensure_all_started/3`'s serial/concurrent mode), [`AppsArg`]
//! (`ensure_all_started`'s one-or-many application argument),
//! [`SetEnvOpts`] (the shared `set_env`/`unset_env` options),
//! [`AppEnv`] (one `set_env/1,2` config entry).
//!
//! **Errors**: [`AppRuntimeError`] carries typed failures including
//! `BadRpc` (the peer's RPC layer returned an error), `UnexpectedReply`
//! (the reply did not match the expected shape), `DecodeKey` for a
//! specific key value that did not decode, `MutationFailed` for a
//! mutation function's `{error, Reason}` reply, and `EnsureAllStartedFailed`
//! for `ensure_all_started`'s `{error, {AppName, Reason}}` reply.
//!
//! ## Related modules
//!
//! - `crate::app_runtime::blocking` - blocking client that owns the dist
//!   connection and drives this codec. Start here if you want to query a
//!   live node (feature `blocking`).
//! - `crate::app_runtime::tokio` - async tokio sibling (feature `tokio`).
//!
//! ## Runtime stance
//!
//! Sans-io. Pure functions over [`erly_etf::Term`]. No I/O, no connection
//! management, no threads, no logging.
mod decoding;
mod encoding;
mod error;
mod keys;
mod types;

pub use decoding::{
    parse_ensure_all_started_reply, parse_get_all_env_reply, parse_get_all_key_reply,
    parse_get_application_reply, parse_get_key_reply, parse_loaded_applications_reply,
    parse_mutation_reply, parse_ok_reply, parse_which_applications_reply,
};
pub use encoding::{
    RpcEnvelope, encode_ensure_all_started_call, encode_ensure_all_started_with_mode_call,
    encode_ensure_all_started_with_type_call, encode_ensure_started_call,
    encode_ensure_started_with_type_call, encode_get_all_env_call, encode_get_all_key_call,
    encode_get_application_call, encode_get_key_call, encode_load_call,
    encode_loaded_applications_call, encode_permit_call, encode_set_env_call,
    encode_set_env_kv_call, encode_set_env_kv_with_opts_call, encode_set_env_with_opts_call,
    encode_start_call, encode_start_with_type_call, encode_stop_call, encode_unload_call,
    encode_unset_env_call, encode_unset_env_with_opts_call, encode_which_applications_call,
    encode_which_applications_with_timeout_call,
};
pub use error::{AppRuntimeError, ErrorKey, TermDescription};
pub use keys::ApplicationKey;
pub use types::{
    AppEnv, AppKeys, AppTimeout, ApplicationEntry, ApplicationKeyValue, AppsArg, IntegerOrInfinity,
    ModCallback, PidOrModule, RestartType, SetEnvOpts, StartMode, StartPhase,
};

// The workspace vocabulary this crate's own public surface hands back,
// re-exported so a caller does not need a second dependency to name
// something it was given.
pub use erly_etf::Term;
pub use erly_symbols::{Atom, Pid};

#[cfg(feature = "blocking")]
pub mod blocking;
pub mod calls;
#[cfg(feature = "tokio")]
pub mod tokio;
