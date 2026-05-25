//! Synchronously drive a sans-io [`rizer_rpc::Rpc`] to completion over a
//! blocking [`rizer_erldist::Adapter`], plus the shared
//! [`BlockingClient<A, E>`](BlockingClient) base and [`BlockingError`] trait
//! used by the `-blocking` wrapper crates.
//!
//! `rizer-rpc` is the sans-io RPC state machine: it encodes envelopes, ingests
//! [`DistEvent`](rizer_erldist::DistEvent)s, and exposes the status of each
//! pending call -- but it does no I/O. A blocking client therefore repeats one
//! loop for every call: poll the adapter, feed events to the `Rpc`, drain and
//! send whatever the `Rpc` queued in reply, and check the pending slot, until
//! the call resolves or the budget runs out. That loop lives once here as
//! [`drive`].
//!
//! The phase-9.5 `-blocking` wrappers (`rizer-process-info-blocking`,
//! `rizer-supervisor-blocking`, ...) are each a thin
//! `struct XClient<A>(BlockingClient<A, XClientError>)` newtype that delegates
//! the lifecycle and calls [`BlockingClient::run_rpc`] from each typed query
//! method. [`BlockingError`] is the trait each wrapper error implements so the
//! shared `BlockingClient` can build the `Connect` / `Adapter` / `RpcTimeout` /
//! `NodeDown` variants without knowing the concrete type.
//!
//! Borrow-based clients (`rizer-cover-blocking`) and lifecycle-session wrappers
//! (`rizer-trace-blocking`'s `TraceSession`) do not fit this shape and stay
//! standalone.
//!
//! Sans-io posture: this crate performs no I/O itself. The blocking happens
//! inside the consumer-supplied [`Adapter`](rizer_erldist::Adapter); `drive`
//! only orchestrates the poll/drain/send sequence.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod blocking_error;
pub mod client;
mod drive;

pub use blocking_error::BlockingError;
pub use client::{BlockingClient, DEFAULT_RPC_TIMEOUT};
pub use drive::{DriveError, drive};
