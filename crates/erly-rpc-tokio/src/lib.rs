//! Async RPC driver wrapping the sans-io [`erly_rpc::Rpc`] state machine
//! over a tokio [`AsyncAdapter`].
//!
//! `erly-rpc` is the sans-io state machine; this crate adds the async driver
//! and a thin [`AsyncClient<A, E>`](AsyncClient) standalone wrapper for the
//! no-pool / no-node case.
//!
//! The primary entry point is [`AsyncRpcDriver`] with its [`AsyncRpcDriver::step`]
//! method. A pool or node task calls `step()` in its own `tokio::select!` loop
//! alongside command intake. The [`drive_loop`] function provides the canonical
//! combined loop so both [`AsyncClient`] and `erly-dist-pool-tokio`'s per-peer
//! tasks can call it without duplicating the select logic.
//!
//! For the no-pool / standalone case, [`AsyncClient::spawn`] wraps the driver
//! in a per-client task and exposes [`AsyncClient::run_rpc`] for a single
//! typed call round trip.
//!
//! Layer 5 same-layer DAG above `erly-rpc` (layer 4) and `erly-erldist`
//! (layer 4) per ADR 0009. Async per ADR 0002 (tokio only; no blocking I/O).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod driver;
pub mod error;

pub use client::{AsyncClient, DEFAULT_RPC_TIMEOUT, ShutdownResult};
pub use driver::{
    AsyncRpcDriver, CallOutcome, DriverCmd, DriverConfig, DriverEvent, ProactiveCancel, StepResult,
    drive_loop,
};
pub use error::{ClosedReason, DriveError};

// Re-export the core types consumers need so they don't also have to depend on
// erly-rpc / erly-erldist directly for the driver tier.
pub use erly_erldist::AsyncAdapter;
pub use erly_rpc::{PendingId, Rpc, RpcEnvelope, Status};
