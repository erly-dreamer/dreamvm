//! Async tokio client for OTP supervisor queries and mutations.
//!
//! The async counterpart of `erly_inspect::supervisor::blocking`. Wraps the same
//! sans-io codec ([`crate::supervisor`]) and exposes the same typed API,
//! but each method is `async fn` driven over a tokio dist adapter.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_inspect::supervisor::tokio::{
//!     ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole,
//!     SupervisorClient,
//! };
//! use erly_inspect::supervisor::sup_local;
//! use erly_symbols::{Atom, NodeName};
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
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
//! ).await?;
//!
//! let sup_ref = sup_local(Atom::known("my_sup"));
//!
//! let children = client.which_children(sup_ref.clone()).await?;
//! for child in &children {
//!     eprintln!("child: {:?}", child.id);
//! }
//!
//! let counts = client.count_children(sup_ref).await?;
//! eprintln!("specs={} active={}", counts.specs, counts.active);
//!
//! client.close().await;
//! # Ok(())
//! # }
//! ```
//!
//! ## Background
//!
//! This module mirrors `erly_inspect::supervisor::blocking` method-for-method.
//! The difference is runtime: the blocking client owns a thread and
//! blocks on each call; this client drives the same codec over a tokio
//! task and awaits each call. Use this when your application is already
//! tokio-based and you want non-blocking BEAM introspection.
//!
//! If you are coming from the BEAM side: this is like calling
//! `rpc:call/4` from inside a GenServer, where the caller's process is
//! free to handle other messages while the RPC is in flight.
//!
//! ## Main entry points
//!
//! - [`SupervisorClient`] - the async client handle. Construct via
//!   [`SupervisorClient::connect`] (standalone) or
//!   [`SupervisorClient::with_adapter`] (pre-existing transport).
//! - **Query methods** (all `async`): `which_children`, `count_children`,
//!   `get_childspec`, `get_callback_module`.
//! - **Mutation methods** (all `async`): `start_child`,
//!   `start_child_typed`, `restart_child`, `terminate_child`,
//!   `delete_child`, `stop`, `stop_with_reason`.
//! - `close` - async shutdown.
//!
//! The codec types are re-exported from [`crate::supervisor`] so you do
//! not need a separate dependency for the common cases.
//!
//! ## Related modules
//!
//! - `erly_inspect::supervisor::blocking` - blocking sibling with the same API.
//! - `erly_inspect::supervisor` - the sans-io codec shared by both clients.
//!
//! ## Runtime stance
//!
//! Tokio. The client drives a per-peer background task. All public
//! async methods are cancellation-safe: dropping the future leaves the
//! client state consistent, though a cancellation mid-call may leave
//! the peer-side supervisor with an in-flight request that will
//! eventually time out.
pub mod client;
pub mod error;

pub use client::SupervisorClient;
pub use error::SupervisorClientError;

// Re-export the codec types this client's own surface hands a caller, so
// they don't have to depend on `erly-supervisor` directly to name one.
//
// `ChildModules` is here because it is a public field of the `ChildInfo`
// that `which_children` / `which_child` return: without it a consumer
// cannot match on the `modules` field of a value this crate handed them.
pub use crate::supervisor::{
    AutoShutdown, ChildCounts, ChildInfo, ChildModules, ChildMutationReason, ChildSpec,
    ChildSpecType, ChildSpecValidation, ChildStart, ChildState, ChildType, Modules, Restart,
    RestartChildOk, Shutdown, StartChildResult, SupervisorTimeout, TermDescription,
};

// Re-export `ShutdownResult` and `ClosedReason` so callers of `close()` /
// `NodeDown { reason, .. }` can name the types without adding `erly-rpc-tokio`
// as a direct dep.
pub use crate::deps::erly_rpc_tokio::{ClosedReason, ShutdownResult};

// Re-export `SpawnNotNegotiated` so callers pattern-matching
// `SpawnNotNegotiated(_)` can name the type without adding `erly-rpc` as a
// direct dep.
pub use crate::deps::erly_rpc::SpawnNotNegotiated;

// Re-export dist / connection types callers compose with, matching the
// blocking sibling's pattern. `AsyncAdapter` is the bound on
// `SupervisorClient`'s own generic parameter, so a caller cannot spell the
// type without it.
pub use crate::deps::erly_erldist::{
    AsyncAdapter, DFlags, HandshakeIdentity, HandshakeRole, PeerInfo,
};
pub use crate::deps::erly_erldist_tokio::{ConnectOptions, DistTokioError};

// `Rpc` is an argument to `with_adapter`; `ZeroCreation` and `Term` are
// payloads of `SupervisorClientError` variants. Re-exported so a caller
// does not need `erly-rpc` / `erly-etf` as direct deps to name them.
pub use crate::deps::erly_rpc::{Rpc, ZeroCreation};
pub use erly_etf::Term;

// The identity vocabulary the client's own methods speak: `connect` takes
// a `NodeName`, `get_callback_module` takes a `Pid` and returns an `Atom`.
pub use erly_symbols::{Atom, NodeName, Pid};
