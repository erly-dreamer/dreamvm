//! Blocking client for OTP supervisor queries and mutations.
//!
//! Connects to a BEAM node over the Erlang distribution protocol and
//! calls supervisor BIFs with typed results. Owns the dist connection;
//! each method is a synchronous round-trip.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_supervisor_blocking::{
//!     ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole,
//!     SupervisorClient,
//! };
//! use erly_supervisor::sup_local;
//! use erly_symbols::Atom;
//! use erly_symbols::NodeName;
//!
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("erly@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//!
//! let mut client = SupervisorClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default(),
//! ).unwrap();
//!
//! let sup_ref = sup_local(Atom::known("my_sup"));
//!
//! let children = client.which_children(sup_ref.clone()).unwrap();
//! for child in &children {
//!     eprintln!("child: {:?}", child.id);
//! }
//!
//! let counts = client.count_children(sup_ref).unwrap();
//! eprintln!("specs={} active={}", counts.specs, counts.active);
//!
//! client.close();
//! ```
//!
//! ## Background
//!
//! This crate is the blocking sibling in the supervisor family. The
//! sans-io codec ([`erly_supervisor`]) owns the wire shapes and reply
//! parsers; this crate owns the connection lifecycle and the
//! request/reply round-trip. You call [`SupervisorClient::connect`],
//! invoke methods, and get typed values back without hand-assembling
//! RPC envelopes.
//!
//! If you are coming from the BEAM side: this is the Rust equivalent of
//! calling `rpc:call(Node, supervisor, which_children, [Sup])` from an
//! Erlang shell, except the reply is typed (`Vec<ChildInfo>` rather
//! than a raw proplist).
//!
//! If you need async rather than blocking, use
//! `erly-supervisor-tokio`. If you need full protocol control (custom
//! transport, pooling, etc.), use the [`erly_supervisor`] codec
//! directly.
//!
//! ## Main entry points
//!
//! - [`SupervisorClient`] - the client handle. Construct via
//!   [`SupervisorClient::connect`] (standalone) or
//!   [`SupervisorClient::with_adapter`] (pre-existing transport).
//! - **Query methods**: `which_children`, `count_children`,
//!   `get_childspec`, `get_callback_module`.
//! - **Mutation methods**: `start_child`, `start_child_typed`,
//!   `restart_child`, `terminate_child`, `delete_child`, `stop`,
//!   `stop_with_reason`.
//! - `close` - shuts down the connection.
//! - `set_rpc_timeout` / `rpc_timeout` - per-client timeout control.
//!
//! The codec types ([`erly_supervisor::ChildSpec`], [`ChildCounts`],
//! [`ChildInfo`], etc.) are re-exported so you do not need a separate
//! `erly-supervisor` dependency for the common cases.
//!
//! ## Related crates
//!
//! - `erly-supervisor` - the sans-io codec. Use directly if you drive
//!   your own transport.
//! - `erly-supervisor-tokio` - async tokio sibling with the same API
//!   shape.
//!
//! ## Runtime stance
//!
//! Blocking. The client owns a TCP connection thread. Each method call
//! blocks until the reply arrives or the configured timeout expires.
//! [`SupervisorClient`] is not `Clone`; share it via `Arc<Mutex<>>` if
//! multiple callers need access.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;

pub use client::SupervisorClient;
pub use erly_erldist_blocking::Adapter;
pub use error::SupervisorClientError;

// Re-export the sans-io sibling's public surface so live-client callers
// do not need a second dep just to name the codec types. Per ADR 0017's
// API-stability commitment.
//
// `ChildStart` is here because `ChildSpec::new(id, start)` is the only
// constructor `ChildSpec` has: without it `start_child_typed` cannot be
// called at all by a consumer holding this crate alone.
pub use erly_supervisor::{
    AutoShutdown, ChildCounts, ChildInfo, ChildModules, ChildMutationReason, ChildSpec,
    ChildSpecType, ChildSpecValidation, ChildStart, ChildState, ChildType, Modules, Restart,
    RestartChildOk, RpcEnvelope, Shutdown, StartChildResult, SupervisorError, SupervisorTimeout,
    TermDescription,
    encode_check_childspecs_call, encode_check_childspecs_with_auto_shutdown_call,
    encode_count_children_call, encode_get_callback_module_call, encode_get_childspec_call,
    encode_start_child_call, encode_start_child_call_typed, encode_which_child_call,
    encode_which_children_call, parse_check_childspecs_reply, parse_count_children_reply,
    parse_get_callback_module_reply, parse_get_childspec_reply, parse_start_child_reply,
    parse_which_child_reply, parse_which_children_reply, sup_local, sup_pid,
};

// Re-export upstream dist / connection types callers compose with.
pub use erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use erly_erldist_blocking::{ConnectOptions, DistBlockingError, DistConnection};

// `Rpc` is an argument to `with_adapter`; `ZeroCreation` and `Term` are
// payloads of `SupervisorClientError` variants. Re-exported so a caller
// does not need `erly-rpc` / `erly-etf` as direct deps to name them.
pub use erly_etf::Term;
pub use erly_rpc::{Rpc, ZeroCreation};

// The identity vocabulary the client's own methods speak: `connect` takes
// a `NodeName`, `get_callback_module` takes a `Pid` and returns an `Atom`.
pub use erly_symbols::{Atom, NodeName, Pid};
