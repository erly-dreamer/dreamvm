//! Blocking client for running recipe-driven `dbg` traces against a
//! remote BEAM node.
//!
//! Connect to a node over the Erlang distribution protocol, install a
//! set of trace patterns and process flags described by a [`Recipe`],
//! and iterate the resulting [`TraceEvent`] stream until a limit fires
//! or the caller stops the session. Setup and teardown are fully
//! owned: dropping the session sends a best-effort
//! `dbg:session_destroy(Pid)` for the dbg server that acknowledged the
//! tracer install, so a forgotten cleanup never leaks a tracer process
//! on the remote node.
//!
//! ## Quick start
//!
//! The example below is gated on the `blocking` feature: this module is
//! also published when only `tokio` is enabled (the async sibling shares
//! the recipe types), and the client types it names do not exist without
//! the feature.
//!
//! ```no_run
//! #[cfg(feature = "blocking")]
//! fn main() {
//! use std::time::Duration;
//! use erly_inspect::trace::blocking::{
//!     ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole, Limits,
//!     Pattern, PatternAction, PatternScope, ProcessFlags, ProcessSelector,
//!     Recipe, TraceClient,
//! };
//! use erly_symbols::{Atom, NodeName};
//!
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("erly@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//! let mut client = TraceClient::connect(&local, &peer, "cookie", &ConnectOptions::default())
//!     .unwrap();
//!
//! let recipe = Recipe {
//!     patterns: vec![Pattern::Mfa {
//!         module: Atom::known("lists"),
//!         function: Atom::known("seq"),
//!         arity: 2,
//!         action: PatternAction::ReturnTrace,
//!         scope: PatternScope::Exported,
//!     }],
//!     processes: ProcessSelector::All,
//!     flags: ProcessFlags::default(),
//!     limits: Limits {
//!         max_events: Some(10),
//!         max_duration: Some(Duration::from_secs(30)),
//!         read_timeout: Some(Duration::from_secs(5)),
//!     },
//! };
//!
//! let mut session = client.trace(&recipe).unwrap();
//! while let Some(event) = session.next_event().unwrap() {
//!     println!("{:?}", event);
//! }
//! let summary = session.stop().unwrap();
//! eprintln!("saw {} events, stopped: {:?}", summary.events_seen, summary.stop_reason);
//! }
//! ```
//!
//! ## Background
//!
//! Erlang's `dbg` module (in `runtime_tools`) is the standard way to
//! attach a tracer that emits `call`, `return_from`, `send`, `receive`,
//! `procs`, and scheduling events. Driving it by hand from a non-BEAM
//! process means assembling several RPC calls (`dbg:tracer`,
//! `dbg:tp` / `dbg:tpl`, `dbg:p`), opening a TCP listener the remote
//! node's trace-port driver connects back to, decoding the resulting
//! binary event stream, and remembering to tear the dbg session down
//! on every exit path. This crate wraps that whole loop behind a
//! [`Recipe`] value and a blocking iterator.
//!
//! If you are coming from the Rust side: a [`Recipe`] is the
//! declarative description of "trace these MFAs on these processes for
//! this long." If you are coming from the BEAM side: this is the
//! Rust equivalent of pointing redbug at a remote node, except the
//! event stream is typed ([`TraceEvent`]) rather than raw tuples.
//!
//! For an async sibling with the same recipe shape, use
//! `erly_inspect::trace::tokio`.
//!
//! ## Main entry points
//!
//! - `TraceClient` (feature `blocking`) - the client handle. Construct
//!   via `TraceClient::connect` (standalone TCP) or
//!   `TraceClient::with_adapter` (pre-existing transport).
//! - `TraceClient::set_rpc_timeout` / `TraceClient::rpc_timeout` -
//!   configure the deadline for each control-plane RPC.
//! - `TraceClient::trace` - installs the recipe on the remote node
//!   and returns a live `TraceSession`.
//! - `TraceSession::next_event` - blocking pull of the next typed
//!   event; honours the recipe's `max_events`, `max_duration`, and
//!   `read_timeout` limits.
//! - `TraceSession::poll_event` - returns `SessionPoll::Idle` on an
//!   idle read timeout so the caller can handle controls between reads.
//! - `TraceSession::stop` - explicit early stop with a typed
//!   `TraceSummary`.
//! - [`Recipe`], [`Pattern`], [`ProcessSelector`], [`ProcessFlags`],
//!   [`Limits`] - the recipe value the session is built from.
//!
//! ## Related crates
//!
//! - `erly_inspect::trace::tokio` - async tokio sibling with the same recipe
//!   shape and event stream.
//! - `erly-trace-events` - the typed [`TraceEvent`] model and the
//!   binary-to-event decoder used to parse the trace stream.
//! - `erly-tracer-client` - the lower-level driver for the
//!   trace-port TCP stream; used internally for frame decoding.
//!
//! ## Runtime stance and limitations
//!
//! Blocking. The client owns a TCP connection for the dist
//! control plane and a second TCP connection for the trace data
//! stream, driven synchronously on the calling thread. Each
//! `TraceSession::next_event` call blocks until an
//! event arrives or the session stops. `TraceSession::poll_event` also
//! returns on an idle read timeout. `TraceClient` is not `Clone`; share
//! it via `Arc<Mutex<>>`
//! if multiple callers need access.
//!
//! At most one `TraceSession` may be alive per `TraceClient` at a
//! time; the `&mut self` borrow on `TraceClient::trace` enforces
//! this at compile time. That borrow is a client-side guarantee only:
//! the peer's default `dbg` tracer is node-global, and a second
//! `dbg:tracer` install on the same peer refuses with
//! `{error, already_started}` while one is installed, regardless of
//! which connection owns it. Concurrent traces against one peer need
//! dbg's explicit named sessions, which these clients do not expose.
mod error;
mod limits;
mod recipe;
#[cfg(feature = "blocking")]
mod session;

#[cfg(feature = "blocking")]
pub use crate::deps::erly_erldist_blocking::Adapter;
pub use error::TraceClientError;
pub use recipe::{
    Limits, Pattern, PatternAction, PatternScope, ProcessFlags, ProcessSelector, Recipe,
};
#[cfg(feature = "blocking")]
pub use session::{SessionPoll, StopReason, TraceClient, TraceSession, TraceSummary};

/// Internal recipe-encoding helpers and the session limit tracker,
/// exposed for tests and the `erly_inspect::trace::tokio` sibling only.
///
/// Production callers should not depend on this module: shape and
/// signatures may change without notice. The integration tests under
/// `tests/recipe_encoding.rs` exercise the encoders here; the
/// `LimitTracker` / `LimitDecision` re-exports let the tokio client
/// enforce the same `max_events` / `max_duration` budget without
/// duplicating the decision logic.
#[doc(hidden)]
pub mod _recipe_internals {
    pub use crate::trace::blocking::limits::{LimitDecision, LimitTracker};
    pub use crate::trace::blocking::recipe::{
        RpcEnvelope, accepts_saved_entries, encode_receive_match_spec_call,
        encode_recipe_envelopes, encode_session_destroy_call, encode_trace_port_control_call,
        encode_trace_port_spec_call, encode_tracer_call, is_zero_arg_fun,
    };
}

// Re-export upstream types callers compose with.
pub use crate::deps::erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
#[cfg(feature = "blocking")]
pub use crate::deps::erly_erldist_blocking::{ConnectOptions, DistBlockingError, DistConnection};

// Re-export the workspace types this crate's own public surface hands
// back, so a caller does not need a second dependency to name
// something it was given.
pub use crate::deps::erly_rpc::{Rpc, RpcEnvelope, ZeroCreation};
pub use crate::deps::erly_trace_events::TraceEvent;
pub use crate::tracer_client::TracerError;
pub use erly_etf::Term;
pub use erly_symbols::{Atom, NodeName, Pid};

// `TraceClientError::SpawnNotNegotiated` carries this as its `#[source]`,
// so callers matching on it need to be able to name it without adding
// `erly-dist` as a direct dep.
pub use crate::deps::erly_rpc::SpawnNotNegotiated;
