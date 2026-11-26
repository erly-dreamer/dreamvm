//! Typed request and reply shapes for the OTP `global` name-registration
//! module.
//!
//! Encodes the query and mutation BIFs of OTP's `global` module as Erlang
//! terms and decodes the typed replies. Pure functions over
//! [`erly_etf::Term`]; no I/O, no connection management, no `Adapter`. If
//! you want to call a live `global` registry from Rust, use
//! `erly-global-blocking` or `erly-global-tokio` instead, which drive this
//! codec over a dist connection.
//!
//! ## Quick start
//!
//! ```
//! use erly_etf::Term;
//! use erly_inspect::global::{encode_registered_names_call, encode_whereis_name_call};
//! use erly_symbols::Atom;
//!
//! // Encode `global:registered_names()` (no arguments).
//! let call = encode_registered_names_call();
//! assert_eq!(call.module, Atom::known("global"));
//! assert_eq!(call.function, Atom::known("registered_names"));
//!
//! // Encode `global:whereis_name(my_service)`.
//! let name = Term::Atom(Atom::known("my_service"));
//! let call = encode_whereis_name_call(name);
//!
//! assert_eq!(call.function, Atom::known("whereis_name"));
//! ```
//!
//! ## Background
//!
//! OTP's `global` module is a cluster-wide name registry: a process
//! registers a name on any node, and any other node in the connected
//! cluster can look up the pid registered under that name. The registry
//! serialises registration across a fully-connected node mesh and
//! guarantees that at most one pid holds a given name cluster-wide at
//! any time.
//!
//! If you are coming from Rust and have not worked with OTP: `global`
//! behaves like a distributed `HashMap<Name, Pid>` with strong
//! cluster-wide uniqueness, plus a cluster-wide mutex (`set_lock` /
//! `del_lock`). The BIFs this codec covers:
//!
//! - `registered_names/0` lists every name currently registered
//!   cluster-wide.
//! - `whereis_name/1` returns the pid currently holding a given name,
//!   or the atom `undefined` when no process is registered under it.
//! - `register_name/2` associates a name with a pid cluster-wide
//!   (`yes`/`no`).
//! - `unregister_name/1` removes a name (always `ok`).
//! - `re_register_name/2` atomically re-associates a name with a
//!   different pid (always `yes`).
//! - `set_lock/1,2,3` and `del_lock/1,2` set/delete a cluster-wide lock
//!   identified by `{ResourceId, LockRequesterId}` (see [`LockId`]).
//!   Arity 3 accepts [`LockRetries`] for immediate or bounded attempts.
//! - `sync/0,1` synchronizes global state with every connected node or an
//!   explicit node subset.
//! - `disconnect/0` disconnects the peer from every node known to `global`.
//! - `info/0` returns OTP's undocumented internal state as an opaque term.
//!
//! Note that `register_name/2` and `re_register_name/2` use OTP's default
//! conflict-resolution fun internally -- the fun runs on the peer node and
//! never crosses the RPC wire, so both are legitimately callable over RPC
//! even though the 3-arity forms (explicit `Resolve` fun) are not. See
//! [`encode_register_name_call`].
//!
//! **Sans-io** means these are pure encode/decode functions. You call
//! `encode_*` to build the wire term, send it through whatever transport
//! you use, and pass the reply term to `parse_*` for a typed result. The
//! codec does not own a socket or a runtime.
//!
//! ## Main entry points
//!
//! **Encoding** (build call terms):
//! - [`encode_registered_names_call`] lists all globally-registered
//!   names.
//! - [`encode_whereis_name_call`] looks up the pid for a given name.
//! - [`encode_register_name_call`] registers a name.
//! - [`encode_unregister_name_call`] removes a name.
//! - [`encode_re_register_name_call`] re-associates a name.
//! - [`encode_set_lock_call`] / [`encode_set_lock_nodes_call`] /
//!   [`encode_set_lock_retries_call`] acquire a lock.
//! - [`encode_del_lock_call`] / [`encode_del_lock_nodes_call`] release a
//!   lock.
//! - [`encode_sync_call`] / [`encode_sync_nodes_call`] synchronize global
//!   state.
//! - [`encode_disconnect_call`] disconnects every node known to `global`.
//! - [`encode_info_call`] requests OTP's internal diagnostic state.
//!
//! **Decoding** (parse reply terms):
//! - [`parse_registered_names_reply`] decodes the name list into
//!   `Vec<Term>`.
//! - [`parse_whereis_name_reply`] decodes a pid-or-`undefined` reply
//!   into `Option<Pid>`.
//! - [`parse_register_name_reply`] decodes `yes`/`no` into `bool`.
//! - [`parse_unregister_name_reply`] decodes the always-`ok` reply.
//! - [`parse_re_register_name_reply`] decodes the always-`yes` reply.
//! - [`parse_set_lock_reply`] decodes the `boolean()` lock-acquired reply.
//! - [`parse_del_lock_reply`] decodes the always-`true` reply.
//! - [`parse_sync_reply`] decodes `ok` or preserves `{error, Reason}`.
//! - [`parse_disconnect_reply`] validates the returned node-name list.
//! - [`parse_info_reply`] preserves the private state record as an opaque
//!   term.
//!
//! **Errors**: [`GlobalError`] carries typed failures: `BadRpc` (the
//! peer's RPC layer returned a `{badrpc, Reason}` envelope),
//! `SyncFailed` (`global:sync/0,1` returned `{error, Reason}`), and
//! `UnexpectedReply` (the reply did not match the expected shape).
//! `BadRpc` retains the peer's reason term verbatim.
//!
//! **Types**: [`LockId`] models the `{ResourceId, LockRequesterId}`
//! 2-tuple used by `set_lock` / `del_lock`; [`LockRetries`] models the
//! finite-or-infinite retry policy accepted by `set_lock/3`.
//!
//! ## Related crates
//!
//! - `erly-global-blocking` - blocking client that owns the dist
//!   connection and drives this codec. Start here if you want to query a
//!   live `global` registry.
//! - `erly-global-tokio` - async tokio sibling.
//!
//! ## Runtime stance
//!
//! Sans-io. Pure functions over [`erly_etf::Term`]. No I/O, no
//! connection management, no threads, no logging. This crate covers the
//! `global` query BIFs (`registered_names`, `whereis_name`) and the
//! mutation BIFs (`register_name/2`, `unregister_name/1`,
//! `re_register_name/2`, `set_lock/1,2,3`, `del_lock/1,2`, `sync/0,1`,
//! `disconnect/0`). The undocumented `info/0` diagnostic is preserved
//! without interpreting OTP's private record.
mod calls;
mod decoding;
mod encoding;
mod error;
mod types;

pub use crate::deps::erly_rpc::RpcCall;
pub use calls::{
    DelLock, DelLockNodes, Disconnect, Info, ReRegisterName, RegisterName, RegisteredNames,
    SetLock, SetLockNodes, SetLockRetries, Sync, SyncNodes, UnregisterName, WhereisName,
};
pub use decoding::{
    parse_del_lock_reply, parse_disconnect_reply, parse_info_reply, parse_re_register_name_reply,
    parse_register_name_reply, parse_registered_names_reply, parse_set_lock_reply,
    parse_sync_reply, parse_unregister_name_reply, parse_whereis_name_reply,
};
pub use encoding::{
    RpcEnvelope, encode_del_lock_call, encode_del_lock_nodes_call, encode_disconnect_call,
    encode_info_call, encode_re_register_name_call, encode_register_name_call,
    encode_registered_names_call, encode_set_lock_call, encode_set_lock_nodes_call,
    encode_set_lock_retries_call, encode_sync_call, encode_sync_nodes_call,
    encode_unregister_name_call, encode_whereis_name_call,
};
pub use error::GlobalError;
pub use types::{LockId, LockRetries};

// Single-source call labels shared by the owned wire envelopes and the
// borrowed codec descriptors in `calls.rs` (crate-private).
pub(crate) use encoding::labels;

// The workspace vocabulary this crate's own public surface hands back,
// re-exported so a caller does not need a second dependency to name
// something it was given.
pub use erly_etf::Term;
pub use erly_symbols::{NodeName, Pid};

#[cfg(feature = "blocking")]
pub mod blocking;
#[cfg(feature = "tokio")]
pub mod tokio;
