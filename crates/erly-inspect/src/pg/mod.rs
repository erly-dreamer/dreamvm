//! Typed request and reply shapes for the OTP `pg` process-groups module.
//!
//! Encodes `pg` query calls as Erlang terms and decodes the typed
//! replies. Pure functions over [`erly_etf::Term`]; no I/O, no
//! connection management. If you want to call a live `pg` scope from
//! Rust, use `erly_inspect::pg::blocking` (feature `blocking`) or
//! `erly_inspect::pg::tokio` (feature `tokio`) instead, which
//! drive this codec over a dist connection.
//!
//! ## Quick start
//!
//! ```
//! use erly_inspect::pg::{Atom, Term, default_scope, encode_get_members_call};
//!
//! let scope = default_scope();
//! let group = Term::Atom(Atom::known("my_group"));
//! let call = encode_get_members_call(scope, group);
//!
//! // `call` is an `RpcEnvelope` with module=pg, function=get_members.
//! // Hand it to your RPC driver; feed the reply back through
//! // `parse_get_members_reply`.
//! assert_eq!(call.module, Atom::known("pg"));
//! assert_eq!(call.function, Atom::known("get_members"));
//! ```
//!
//! ## Background
//!
//! OTP's `pg` module implements dynamic process groups: named groups
//! of pids, optionally scoped, that span a distributed Erlang cluster.
//! A process joins a group with `pg:join/2` and leaves with
//! `pg:leave/2`; any node in the cluster can query the membership.
//!
//! If you are coming from Rust and have not worked with OTP: `pg` is
//! roughly Erlang's process-group registry. The functions this codec covers:
//!
//! - `which_groups/1` lists the group names known to a scope.
//! - `get_members/2` lists the pids (cluster-wide) joined to a group.
//! - `get_local_members/2` lists the pids on the peer node for a group.
//! - `join/3` adds pids to a group (returns `ok`).
//! - `leave/3` removes pids from a group (returns `ok | not_joined`,
//!   modelled as [`LeaveOutcome`]).
//!
//! `get_members` and `get_local_members` share the same reply shape
//! (`[pid()]`); the crate re-exports one decoder under both names. The
//! encoders differ because the OTP function names differ.
//!
//! Note that `join`/`leave` require the pids to be **local to the node
//! running the `pg` scope** (OTP's `ensure_local`); over RPC that means
//! the pids must live on the peer node. See [`encode_join_call`].
//!
//! OTP also exports `which_local_groups/0,1` for internal use, but marks
//! both forms `@private` and `-doc false` in `pg.erl`. Exported Erlang
//! functions are callable; they are not necessarily supported public API.
//! This crate follows OTP's documentation boundary and intentionally does
//! not wrap that private helper.
//!
//! ## Subscription boundary
//!
//! OTP's public `monitor_scope`, `monitor`, and `demonitor` functions are
//! process-bound subscriptions rather than request/reply calls.
//! `data_publisher` records and monitors the calling pid, sends future
//! updates to that pid's mailbox, and removes the subscription when the
//! caller exits. A remote `rpc:call` executes in a short-lived peer worker,
//! so wrapping these functions in an [`RpcEnvelope`] would return the
//! initial snapshot and then immediately lose the subscription.
//! `demonitor` must also run in the subscribing process to flush that
//! process's mailbox.
//!
//! Remote subscriptions therefore require a long-lived peer-side bridge
//! that forwards updates to an erly mailbox and owns cleanup. They do not
//! belong in this point-query codec or its standard blocking and Tokio
//! clients.
//!
//! **Sans-io** means these are pure encode/decode functions. You call
//! `encode_*` to build the wire term, send it through whatever
//! transport you use, and pass the reply term to `parse_*` for a typed
//! result. The codec does not own a socket or a runtime.
//!
//! ## Main entry points
//!
//! **Encoding** (build call terms):
//! - [`encode_which_groups_call`] builds `pg:which_groups(Scope)`.
//! - [`encode_get_members_call`] builds `pg:get_members(Scope, Group)`.
//! - [`encode_get_local_members_call`] builds `pg:get_local_members(Scope, Group)`.
//! - [`encode_join_call`] builds `pg:join(Scope, Group, Pids)`.
//! - [`encode_leave_call`] builds `pg:leave(Scope, Group, Pids)`.
//! - [`default_scope`] returns the atom `pg` (the OTP default scope).
//!
//! **Decoding** (parse reply terms):
//! - [`parse_which_groups_reply`] parses the list of group-name terms.
//! - [`parse_get_members_reply`] parses the list of pids for a group.
//! - [`parse_get_local_members_reply`] aliases [`parse_get_members_reply`]
//!   (same wire shape).
//! - [`parse_join_reply`] parses the `ok` reply from `join/3`.
//! - [`parse_leave_reply`] parses the `ok | not_joined` reply from
//!   `leave/3` into a [`LeaveOutcome`].
//!
//! **Errors**: [`PgError`] carries typed failures including `BadRpc`
//! (the peer's RPC layer returned an error), `UnexpectedReply` (the
//! reply did not match the expected shape), and `DecodeMember` (a
//! member-list element was not a pid). `BadRpc` retains the peer's
//! reason term verbatim without rebuilding its nested storage.
//!
//! ## Related modules
//!
//! - `erly_inspect::pg::blocking` (feature `blocking`) - blocking
//!   client that owns the dist connection and drives this codec. Start
//!   here if you want to call a live `pg` scope.
//! - `erly_inspect::pg::tokio` (feature `tokio`) - async tokio sibling.
//!
//! ## Runtime stance
//!
//! Sans-io. Pure functions over [`erly_etf::Term`]. No I/O, no
//! connection management, no threads, no logging. This crate covers the
//! `pg` query functions (`which_groups`, `get_members`, `get_local_members`)
//! and the membership mutations (`join`, `leave`).
mod calls;
mod decoding;
mod encoding;
mod error;
mod types;

pub use calls::{GetLocalMembers, GetMembers, Join, Leave, WhichGroups};
pub use decoding::{
    parse_get_members_reply, parse_join_reply, parse_leave_reply, parse_which_groups_reply,
};
// `get_local_members` and `get_members` share the identical wire shape;
// the same decoder serves both.
pub use crate::deps::erly_rpc::RpcCall;
pub use decoding::parse_get_members_reply as parse_get_local_members_reply;
pub use encoding::{
    RpcEnvelope, default_scope, encode_get_local_members_call, encode_get_members_call,
    encode_join_call, encode_leave_call, encode_which_groups_call,
};
pub use error::{PgError, TermDescription};
pub use types::LeaveOutcome;

// The workspace vocabulary this crate's own public surface hands back,
// re-exported so a caller does not need a second dependency to name
// something it was given.
pub use erly_etf::Term;
pub use erly_symbols::{Atom, Pid};

#[cfg(feature = "blocking")]
pub mod blocking;
#[cfg(feature = "tokio")]
pub mod tokio;
