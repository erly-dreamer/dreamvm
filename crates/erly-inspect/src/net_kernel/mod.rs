//! Typed request and reply shapes for the OTP `net_kernel` module.
//!
//! Encodes `net_kernel` BIF calls (both queries and mutations) as Erlang
//! terms and decodes the typed replies. Pure functions over
//! [`erly_etf::Term`]; no I/O, no connection management. If you want to
//! query or mutate a live node from Rust, use `erly-net-kernel-blocking` or
//! `erly-net-kernel-tokio` instead, which drive this codec over a dist
//! connection.
//!
//! ## Quick start
//!
//! ```
//! use erly_inspect::net_kernel::encode_get_state_call;
//! use erly_symbols::Atom;
//!
//! let call = encode_get_state_call();
//!
//! // `call` is an `RpcEnvelope` with module=net_kernel, function=get_state.
//! // Hand it to your RPC driver; feed the reply back through
//! // `parse_get_state_reply`.
//! assert_eq!(call.module, Atom::known("net_kernel"));
//! assert_eq!(call.function, Atom::known("get_state"));
//! ```
//!
//! ## Background
//!
//! OTP's `net_kernel` is the process that owns a node's distribution
//! channel: it tracks whether distribution is started, under what name,
//! the net tick time, and which remote nodes are allowed to connect.
//!
//! If you are coming from Rust and have not worked with OTP: the four
//! queries this codec covers are read-only introspection of a remote
//! node's distribution state, asked over an RPC call:
//!
//! - `nodename/0` returns the node's own atom name.
//! - `get_state/0` returns a map describing how distribution was started.
//! - `get_net_ticktime/0` returns the current net tick time in seconds.
//! - `allowed/0` returns the list of explicitly allowed node names.
//! - `dflag_unicode_io/1` returns whether the connection to a pid's
//!   node negotiated `DFLAG_UNICODE_IO` (a C-implemented BIF, not a
//!   gen_server call).
//!
//! Three mutation BIFs are also covered:
//!
//! - `set_net_ticktime/1,2` changes the net tick time, optionally over a
//!   transition period.
//! - `allow/1` extends the peer's allow-list (which nodes may connect).
//! - `setopts/2` sets inet socket options on a connected node's
//!   distribution socket, or on all future connections (target `new`).
//!   The typed option list comes from [`erly_dist::inet_opts::InetOpt`], whose
//!   argument types are re-exported here for convenience.
//!
//! **Sans-io** means these are pure encode/decode functions. You call
//! `encode_*` to build the wire term, send it through whatever transport
//! you use, and pass the reply term to `parse_*` for a typed result. The
//! codec does not own a socket or a runtime.
//!
//! ## Main entry points
//!
//! **Encoding** (build call terms):
//! - [`encode_nodename_call`], [`encode_get_state_call`],
//!   [`encode_get_net_ticktime_call`], [`encode_allowed_call`] (all
//!   zero-arity queries).
//! - [`encode_dflag_unicode_io_call`] (pid-argument query: whether the
//!   connection to a pid's node negotiated `DFLAG_UNICODE_IO`).
//! - [`encode_set_net_ticktime_call`], [`encode_allow_call`],
//!   [`encode_setopts_call`] (mutations).
//!
//! **Decoding** (parse reply terms):
//! - [`parse_nodename_reply`], [`parse_get_state_reply`],
//!   [`parse_get_net_ticktime_reply`], [`parse_allowed_reply`].
//! - [`parse_dflag_unicode_io_reply`] (returns `bool`).
//! - [`parse_set_net_ticktime_reply`], [`parse_allow_reply`],
//!   [`parse_setopts_reply`].
//!
//! **Types**: [`NodenameOutcome`], [`AllowedNodes`], [`DistState`], [`StartedKind`],
//! [`NameType`], [`NameDomain`], [`NetTicktime`], [`NetTicktimeChange`],
//! [`AllowOutcome`], [`SetoptsOutcome`]. The `setopts` argument types
//! ([`InetOpt`] and its sub-enums) are re-exported from
//! [`erly_dist::inet_opts`].
//!
//! **Errors**: [`NetKernelError`] carries typed failures including
//! `BadRpc` (the peer's RPC layer returned an error), `UnexpectedReply`
//! (the reply did not match the expected shape), `MissingStateKey` (a
//! required key was absent from the `get_state` map), and `DecodeState`
//! (an unrecognised enum atom in the `get_state` map).
//!
//! ## Related crates
//!
//! - `erly-net-kernel-blocking` - blocking client that owns the dist
//!   connection and drives this codec. Start here if you want to query a
//!   live node.
//! - `erly-net-kernel-tokio` - async tokio sibling.
//!
//! ## Runtime stance
//!
//! Sans-io. Pure functions over [`erly_etf::Term`]. No I/O, no
//! connection management, no threads, no logging.
mod decoding;
mod encoding;
mod error;
mod types;

pub use decoding::{
    parse_allow_reply, parse_allowed_reply, parse_dflag_unicode_io_reply,
    parse_get_net_ticktime_reply, parse_get_state_reply, parse_nodename_reply,
    parse_set_net_ticktime_reply, parse_setopts_reply,
};
pub use encoding::{
    RpcEnvelope, encode_allow_call, encode_allowed_call, encode_dflag_unicode_io_call,
    encode_get_net_ticktime_call, encode_get_state_call, encode_nodename_call,
    encode_set_net_ticktime_call, encode_setopts_call,
};
pub use error::{NetKernelError, TermDescription};
pub use types::{
    AllowOutcome, AllowedNodes, DistState, NameDomain, NameType, NetTicktime, NetTicktimeChange,
    NodenameOutcome, SetoptsOutcome, StartedKind,
};

// Re-export the `setopts` argument types so callers can name the inet
// option model without adding `erly-inet-opts` as a direct dep. The
// `net_kernel:setopts/2` codec (`encode_setopts_call`) takes `&[InetOpt]`.
pub use crate::deps::erly_inet_opts::{
    Active, Deliver, InetOpt, Linger, Mode, Packet, SendTimeout,
};

// Re-export `Pid` from `erly-symbols` so callers of
// `encode_dflag_unicode_io_call` can name its argument type without adding
// `erly-symbols` as a direct dep. The `net_kernel:dflag_unicode_io/1` codec
// takes a `Pid`.
pub use erly_symbols::Pid;

// The workspace vocabulary this crate's own public surface hands back,
// re-exported so a caller does not need a second dependency to name
// something it was given.
pub use erly_etf::Term;
pub use erly_symbols::Atom;

#[cfg(feature = "blocking")]
pub mod blocking;
pub mod calls;
#[cfg(feature = "tokio")]
pub mod tokio;
