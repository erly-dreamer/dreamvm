//! Shared blocking live-RPC client base for the `-live` wrapper crates.
//!
//! The phase-9.5 `-live` wrappers (`rizer-process-info-live`,
//! `rizer-supervisor-live`, ...) were each a near-identical
//! `struct XLive<A> { adapter, rpc, peer_info, rpc_timeout }` with the same
//! `connect` / `with_adapter` / `peer` / `close` / `run_rpc` plumbing,
//! differing only in their typed error. This crate hosts that plumbing once as
//! [`LiveClient<A, E>`] plus the [`LiveError`] trait each wrapper's error
//! implements; a wrapper becomes a thin `XLive<A>(LiveClient<A, XLiveError>)`
//! newtype that delegates the lifecycle and calls [`LiveClient::run_rpc`] from
//! each typed query method.
//!
//! Borrow-based clients (`rizer-cover-blocking`) and lifecycle-session wrappers
//! (`rizer-trace-live`'s `TraceSession`) do not fit this shape and stay
//! standalone.
//!
//! Layer 5 per ADR 0009 (same-layer DAG with `rizer-rpc-blocking` and the
//! `-live` clients). Blocking, not sans-io: it owns the drive loop.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;

pub use client::{DEFAULT_RPC_TIMEOUT, LiveClient};
pub use error::LiveError;
