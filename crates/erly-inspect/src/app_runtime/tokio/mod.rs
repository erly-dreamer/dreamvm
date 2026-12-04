//! Async tokio client for OTP application queries and lifecycle mutations.
//!
//! Wraps the sans-io codec ([`crate::app_runtime`]) and exposes its typed
//! API as async methods, each driven over a tokio dist adapter. A tool
//! builder calls [`AppRuntimeClient::connect`] and gets typed values back
//! without hand-assembling RPC envelopes or per-key term decoding.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_inspect::app_runtime::tokio::{
//!     AppRuntimeClient, ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole,
//! };
//! use erly_symbols::NodeName;
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("erly@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//! let client = AppRuntimeClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default()
//! ).await?;
//!
//! let apps = client.which_applications().await?;
//! for app in &apps {
//!     println!("{}: {}", app.name.as_str(), app.version);
//! }
//!
//! client.close().await;
//! # Ok(())
//! # }
//! ```
//!
//! ## Background
//!
//! This module mirrors `crate::app_runtime::blocking` method-for-method
//! (feature `blocking`). The difference is runtime: the blocking client
//! blocks on each call; this client drives the same codec over a tokio
//! task and awaits each call. Use this when your application is already
//! tokio-based and you want non-blocking application introspection and
//! control.
//!
//! If you are coming from the BEAM side: this is like calling
//! `rpc:call/4` from inside a GenServer, where the caller's process is
//! free to handle other messages while the RPC is in flight.
//!
//! ## Main entry points
//!
//! - [`AppRuntimeClient`] - the async client handle. Construct via
//!   [`AppRuntimeClient::connect`] (standalone) or
//!   [`AppRuntimeClient::with_adapter`] (pre-existing transport).
//! - **Query methods** (all `async`): `which_applications`,
//!   `which_applications_with_timeout`, `loaded_applications`,
//!   `get_all_env`, `get_all_key`, `get_application`, `get_key`.
//! - **Lifecycle mutations** (all `async`): `load`, `unload`, `start`,
//!   `start_with_type`, `stop`, `ensure_started`,
//!   `ensure_started_with_type`, `ensure_all_started`,
//!   `ensure_all_started_with_type`, `ensure_all_started_with_mode`,
//!   `permit`.
//! - **Environment mutations** (all `async`): `set_env`,
//!   `set_env_with_opts`, `set_env_kv`, `set_env_kv_with_opts`,
//!   `unset_env`, `unset_env_with_opts`.
//! - `close` - async shutdown.
//!
//! The codec types are re-exported from [`crate::app_runtime`] so you do
//! not need a separate dependency for the common cases.
//!
//! ## Related modules
//!
//! - `crate::app_runtime::blocking` - blocking sibling with the same API
//!   (feature `blocking`).
//! - [`crate::app_runtime`] - the sans-io codec shared by both clients.
//!
//! ## Runtime stance
//!
//! Tokio. The client drives a per-peer background task. All public
//! async methods are cancellation-safe: dropping the future leaves the
//! client state consistent, though a cancellation mid-call may leave
//! the peer-side application controller with an in-flight request that
//! will eventually time out.
mod client;
mod error;

pub use client::AppRuntimeClient;
pub use error::AppRuntimeClientError;

// Re-export the sans-io sibling's typed shapes so tokio-client callers
// do not need a second dep just to name `ApplicationEntry` etc. Per
// ADR 0017's API-stability commitment.
pub use crate::app_runtime::{
    AppEnv, AppKeys, AppRuntimeError, AppTimeout, ApplicationEntry, ApplicationKey,
    ApplicationKeyValue, AppsArg, ErrorKey, IntegerOrInfinity, ModCallback, PidOrModule,
    RestartType, SetEnvOpts, StartMode, StartPhase, TermDescription,
};

// Re-export upstream dist / connection types callers compose with.
pub use crate::deps::erly_erldist::{
    AsyncAdapter, DFlags, HandshakeIdentity, HandshakeRole, PeerInfo,
};
pub use crate::deps::erly_erldist_tokio::{ConnectOptions, DistTokioError};

// Re-export the workspace types this crate's own public surface hands
// back, so a caller does not need a second dependency to name
// something it was given.
pub use crate::deps::erly_rpc::{Rpc, ZeroCreation};
pub use erly_etf::Term;
pub use erly_symbols::{Atom, NodeName};

// Re-export `ShutdownResult` and `ClosedReason` so callers of `close()` /
// `NodeDown { reason, .. }` can name the types without adding `erly-dist`
// as a direct dep.
pub use crate::deps::erly_rpc_tokio::{ClosedReason, ShutdownResult};

// Re-export `SpawnNotNegotiated` so callers pattern-matching
// `AppRuntimeClientError::SpawnNotNegotiated` can name the type without
// adding `erly-dist` as a direct dep.
pub use crate::deps::erly_rpc::SpawnNotNegotiated;
