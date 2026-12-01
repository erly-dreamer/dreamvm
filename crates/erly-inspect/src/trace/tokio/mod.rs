//! Async tokio client for the OTP `dbg` tracer.
//!
//! Drive a recipe-driven trace session against a remote BEAM node:
//! install trace patterns and process selectors described by a
//! [`Recipe`], then pull typed events from a [`TraceTokioSession`] until
//! the caller stops the session or the remote closes the trace stream.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_inspect::trace::tokio::{
//!     ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole,
//!     Limits, Pattern, PatternAction, PatternScope, ProcessFlags,
//!     ProcessSelector, Recipe, TraceTokioClient,
//! };
//! use erly_symbols::{Atom, NodeName};
//!
//! # #[tokio::main]
//! # async fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("erly@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//!
//! let mut client = TraceTokioClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default()
//! ).await?;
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
//!     limits: Limits { max_events: Some(10), max_duration: None, read_timeout: None },
//! };
//!
//! let mut session = client.trace(&recipe).await?;
//! while let Some(event) = session.next_event().await? {
//!     println!("{:?}", event);
//! }
//!
//! let summary = session.stop().await?;
//! println!(
//!     "{} events in {:?}: {:?}",
//!     summary.events_seen, summary.duration, summary.stop_reason
//! );
//!
//! client.close().await;
//! # Ok(())
//! # }
//! ```
//!
//! ## Background
//!
//! Erlang's `dbg` module (in `runtime_tools`) attaches a tracer to a
//! live node and emits call, return, send, receive, and scheduling
//! events. Driving it from a non-BEAM process means assembling several
//! RPC calls (`dbg:tracer`, `dbg:tp` / `dbg:tpl`, `dbg:p`), opening a
//! TCP listener the remote node's trace-port driver connects back to,
//! decoding the resulting binary event stream, and remembering to tear
//! the dbg session down on every exit path. This crate wraps that whole
//! loop behind a [`Recipe`] value and an async iterator.
//!
//! If you are coming from the Rust side: a [`Recipe`] is the declarative
//! description of "trace these MFAs on these processes for this long."
//! If you are coming from the BEAM side: this is the Rust equivalent of
//! pointing redbug at a remote node, except the event stream is typed
//! ([`TraceEvent`]) rather than raw tuples.
//!
//! ## Main entry points
//!
//! - [`TraceTokioClient`] - the async client handle. Construct via
//!   [`TraceTokioClient::connect`] (standalone TCP) or
//!   [`TraceTokioClient::with_adapter`] (pre-existing transport).
//! - [`TraceTokioClient::probe`] - verifies control-plane reachability
//!   without starting a trace.
//! - [`TraceTokioClient::trace`] - installs the recipe on the remote
//!   node and returns a live [`TraceTokioSession`].
//! - [`TraceTokioSession::next_event`] - async pull of the next typed
//!   event.
//! - [`TraceTokioSession::stop`] - explicit early stop with a typed
//!   [`TraceSummary`].
//! - [`Recipe`], [`Pattern`], [`ProcessSelector`], [`ProcessFlags`],
//!   [`Limits`] - the recipe value the session is built from.
//!
//! ## Related crates
//!
//! - `erly_inspect::trace::blocking` - blocking sibling with the same recipe
//!   shape and event stream.
//! - `erly-trace-events` - the typed [`TraceEvent`] model and the
//!   binary-to-event decoder used to parse the trace stream.
//! - `erly-tracer-client` - the lower-level driver for the trace-port
//!   TCP stream.
//!
//! ## Runtime stance and limitations
//!
//! Tokio. The client drives a per-peer background task for the control
//! plane. One persistent `tokio::task::spawn_blocking` reader drives the
//! blocking tracer TCP stream for each session and feeds a bounded channel,
//! so the async runtime is not blocked and no task is allocated per event.
//!
//! At most one [`TraceTokioSession`] may be alive per [`TraceTokioClient`]
//! at a time; the `&mut self` borrow on [`TraceTokioClient::trace`]
//! enforces this at compile time. That borrow is a client-side guarantee
//! only: the peer's default `dbg` tracer is node-global, and a second
//! `dbg:tracer` install on the same peer refuses with
//! `{error, already_started}` while one is installed, regardless of
//! which connection owns it. Concurrent traces against one peer need
//! dbg's explicit named sessions, which these clients do not expose.
//!
//! The session enforces the recipe's `max_events` and `max_duration`
//! limits while the caller drives it through
//! [`TraceTokioSession::next_event`]. Before each blocking stream read,
//! the recipe's `read_timeout` is tightened to the remaining
//! `max_duration`.
mod error;
mod session;

pub use crate::deps::erly_erldist::AsyncAdapter;
pub use error::TraceTokioClientError;
pub use session::{StopReason, TraceSummary, TraceTokioClient, TraceTokioSession};

// Re-export Recipe types from the blocking sibling.
pub use crate::trace::blocking::{
    Limits, Pattern, PatternAction, PatternScope, ProcessFlags, ProcessSelector, Recipe,
};

// Re-export upstream dist / connection types callers compose with.
pub use crate::deps::erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use crate::deps::erly_erldist_tokio::{ConnectOptions, DistTokioError};

// Re-export the workspace types this crate's own public surface hands
// back, so a caller does not need a second dependency to name
// something it was given.
pub use crate::deps::erly_rpc::{Rpc, ZeroCreation};
pub use crate::deps::erly_trace_events::TraceEvent;
pub use crate::tracer_client::TracerError;
pub use erly_etf::Term;
pub use erly_symbols::{Atom, NodeName};

// Re-export `ShutdownResult` and `ClosedReason` so callers of `close()` /
// `NodeDown { reason, .. }` can name the types without adding `erly-dist`
// as a direct dep.
pub use crate::deps::erly_rpc_tokio::{ClosedReason, ShutdownResult};

// `TraceTokioClientError::SpawnNotNegotiated` carries this as its
// `#[source]`, so callers matching on it need to be able to name it
// without adding `erly-dist` as a direct dep.
pub use crate::deps::erly_rpc::SpawnNotNegotiated;
