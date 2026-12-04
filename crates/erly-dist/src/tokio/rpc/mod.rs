//! Drive an [`Rpc`] state machine over a tokio [`AsyncAdapter`], running
//! `rpc:call/4` round trips against a BEAM node.
//!
//! Exposes [`AsyncClient`] for the standalone case, plus the
//! [`AsyncRpcDriver`] and [`drive_loop`] primitives for hosts that want to
//! compose their own select loop. (The tokio pool's per-peer actor drives
//! its adapter and `Rpc` directly instead, because its `with_peer` closures
//! need `&mut` access to both; see `crate::pool::tokio::actor`.)
//!
//! ## Quick start
//!
//! Most callers embed [`AsyncClient`] in a higher-level type that adds
//! typed query methods; use this crate directly when writing such a host
//! or driving an ad-hoc RPC by hand.
//!
//! [`AsyncClient::spawn`] takes a connected adapter and an [`Rpc`] state
//! machine and runs the drive loop on its own tokio task. Build a connected
//! adapter with [`connect`](crate::tokio::connect); the no-EPMD
//! [`bind_without_epmd`](crate::tokio::bind_without_epmd) helper returns a
//! listener whose accepted connections are the adapter. Each
//! [`AsyncClient::run_rpc`] is one typed round trip:
//!
//! ```no_run
//! use erly_dist::{DFlags, HandshakeIdentity, HandshakeRole};
//! use erly_etf::Term;
//! use erly_dist::rpc::{LocalCaller, Rpc, RpcEnvelope};
//! use erly_dist::tokio::rpc::AsyncClient;
//! use erly_symbols::{Atom, NodeName};
//! // `adapter` is a connected tokio dist adapter.
//! // `MyError` is your error type, converting from DriveError<A::Error>.
//! # #[derive(Debug)]
//! # struct MyError;
//! # impl std::fmt::Display for MyError {
//! #     fn fmt(&self, _: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { Ok(()) }
//! # }
//! # impl std::error::Error for MyError {}
//! # impl From<erly_dist::tokio::rpc::DriveError<dreamvm_test_support::otp_harness::mock_async::MockAsyncError>> for MyError {
//! #     fn from(_: erly_dist::tokio::rpc::DriveError<dreamvm_test_support::otp_harness::mock_async::MockAsyncError>) -> Self { Self }
//! # }
//! # fn adapter() -> dreamvm_test_support::otp_harness::mock_async::MockAsyncAdapter {
//! #     dreamvm_test_support::otp_harness::mock_async::MockAsyncAdapter::new(vec![]).0
//! # }
//! # async fn run() -> Result<(), MyError> {
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("erly@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let local_caller = LocalCaller::try_from(&local).unwrap();
//!
//! let client: AsyncClient<_, MyError> =
//!     AsyncClient::spawn(adapter(), Rpc::new(local_caller, false));
//!
//! let env = RpcEnvelope {
//!     module: Atom::known("erlang"),
//!     function: Atom::known("node"),
//!     args: Term::Nil,
//!     label: "erlang:node",
//! };
//! let _reply: Term = client.run_rpc(env).await?;
//! client.shutdown().await;
//! # Ok(())
//! # }
//! ```
//!
//! ## Background
//!
//! This crate fills the same slot for [`crate::rpc`] that
//! this module fills for [`crate`]: a sans-io state
//! machine on one layer, the async loop that pumps it on the next.
//! [`Rpc`] encodes call envelopes, ingests dist events, and tracks the
//! status of each pending call, but performs no I/O. [`AsyncRpcDriver`]
//! owns one [`Rpc`] plus a waker map and outbound queue; the host task
//! ([`drive_loop`], or its own select loop) interleaves command intake
//! with one [`AsyncRpcDriver::step`] per iteration.
//!
//! For a BEAM reader: each [`AsyncClient::run_rpc`] future corresponds to one
//! synchronous `rpc:call(Node, M, F, A)` (OTP delegates it to `erpc:call`,
//! which blocks its calling process in a receive until the reply or
//! timeout). The difference is scheduling granularity: a BEAM caller
//! dedicating a helper process per call keeps the rest of the node
//! responsive; here the caller's task can select over several in-flight
//! `run_rpc` futures (or other work) without one process per call.
//!
//! ## Main entry points
//!
//! - [`AsyncClient`] - the standalone client handle. Generic over the
//!   adapter `A` (so tests substitute a mock) and the caller's error type
//!   `E`, which must implement `From<DriveError<A::Error>>`. Construct via
//!   [`AsyncClient::spawn`].
//! - [`AsyncRpcDriver`] - the per-peer driver for hosts that already own a
//!   task (a dist pool, a node supervisor). Call [`AsyncRpcDriver::step`]
//!   in a select loop interleaved with command intake.
//! - [`drive_loop`] - the canonical select loop [`AsyncClient`] runs.
//! - [`DriverCmd`] / [`DriverEvent`] - the command and lifecycle-event
//!   channels between a host task and the driver.
//! - [`DriveError`] / [`ClosedReason`] - the error types threaded through
//!   the per-call oneshot and the [`StepResult`] the loop returns.
//!
//! ## Related modules
//!
//! - [`crate::rpc`] - the sans-io codec this module drives. Use it directly
//!   with your own runtime if you are not on tokio.
//! - `crate::blocking::rpc` - the blocking sibling, for std-only callers.
//! - [`crate::tokio`] - the default [`AsyncAdapter`] (`DistConnection`)
//!   this module drives over.
//!
//! ## Runtime stance
//!
//! Tokio. [`AsyncClient::spawn`] runs the drive loop on a tokio task; the
//! loop is one `select!` over adapter [`AsyncAdapter::poll`] and the
//! command channel. All public async methods are cancellation-safe:
//! dropping an [`AsyncClient`] call future leaves the driver's waker map and
//! [`Rpc`] state consistent and sends a best-effort [`DriverCmd::Cancel`] to
//! reclaim the pending correlation promptly. A cancellation mid-call does not
//! retract an already-admitted request from the peer; any late peer reply is
//! discarded. Direct [`AsyncRpcDriver`] callers using the default
//! [`ProactiveCancel::OnDispatch`] policy that drop raw reply receivers
//! without calling [`AsyncRpcDriver::cancel`] reclaim entries when a matching
//! outcome arrives, when a deferred request is retried, or on disconnect (use
//! [`ProactiveCancel::EveryNthStep`] for periodic sweeps).

mod client;
mod driver;
pub mod error;

pub use client::{AsyncClient, AsyncRpcClient, DEFAULT_RPC_TIMEOUT, ShutdownResult};
pub use driver::{
    AsyncRpcDriver, CallOutcome, CastFailure, DriverCmd, DriverConfig, DriverEvent,
    ProactiveCancel, StepResult, drive_loop,
};
pub use error::{ClosedReason, DriveError, TryRpcCastError};

// Re-export the core types callers need so they don't also have to depend on
// erly-etf / erly-symbols directly for the driver tier.
pub use crate::AsyncAdapter;
pub use crate::rpc::{
    ErpcOptions, ErpcReply, PendingId, QueryCall, Rpc, RpcCall, RpcCallEnvelope, RpcCast,
    RpcEnvelope, SpawnNotNegotiated, StatelessRpcEnvelope, Status,
};
pub use erly_etf::Term;
pub use erly_symbols::Atom;
