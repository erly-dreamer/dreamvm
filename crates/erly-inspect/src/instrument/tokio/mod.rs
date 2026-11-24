//! Async tokio client for OTP allocator instrumentation snapshots.
//!
//! Connect to a BEAM node over the Erlang distribution protocol and call
//! `instrument:allocations/1` and `instrument:carriers/1` with typed
//! results. Each method is an `async fn` driven over a tokio dist adapter.
//! Wire encoding and reply parsers are shared with the blocking sibling
//! ([`crate::instrument::blocking`]); only the drive loop differs.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_inspect::instrument::tokio::{
//!     AllocationsOptions, ConnectOptions, DFlags, HandshakeIdentity,
//!     HandshakeRole, InstrumentTokioClient,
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
//! let client = InstrumentTokioClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default(),
//! ).await?;
//!
//! let data = client.allocations(&AllocationsOptions::default()).await?;
//! eprintln!("origins: {}", data.origins().len());
//!
//! client.close().await;
//! # Ok(())
//! # }
//! ```
//!
//! ## Background
//!
//! OTP's `instrument` module (in the `runtime_tools` application) snapshots
//! what each allocator is doing: per-origin allocation histograms from
//! `instrument:allocations/1`, and per-carrier memory layout from
//! `instrument:carriers/1`. Both BIFs require the VM to be started with
//! `+M<S>atags true` (or equivalent); if instrumentation is not enabled,
//! every call returns `{error, not_enabled}`, which this crate surfaces as
//! [`InstrumentTokioClientError::NotEnabled`].
//!
//! This crate is the async tokio sibling in the instrument family. The
//! sans-io codec (`erly_trace::instrument`) owns the wire shapes and reply
//! parsers; this crate owns the async connection lifecycle and the
//! request/reply round-trip. The typed output ([`Allocations`],
//! [`Carriers`]) is the same shape `erly-instrument` produces from a saved
//! ETF blob, so the same caller code handles a live snapshot and an
//! offline capture.
//!
//! If you are coming from the BEAM side: this is like calling
//! `rpc:call(Node, instrument, allocations, [Opts])` from inside a
//! GenServer, where the caller's process is free to handle other messages
//! while the RPC is in flight.
//!
//! ## Main entry points
//!
//! - [`InstrumentTokioClient`] - the async client handle. Construct via
//!   [`InstrumentTokioClient::connect`] (standalone TCP) or
//!   [`InstrumentTokioClient::with_adapter`] (pre-existing transport).
//! - [`InstrumentTokioClient::allocations`] /
//!   [`InstrumentTokioClient::carriers`] - the two snapshot methods.
//! - [`AllocationsOptions`] / [`CarriersOptions`] - per-call option structs
//!   (scheduler subset, allocator subset, histogram bounds).
//! - [`AllocationFlags`] - per-process / per-port / per-mfa attribution
//!   toggles for `allocations`.
//! - `close` - async shutdown.
//! - `set_rpc_timeout` / `rpc_timeout` - per-client timeout control.
//!
//! The codec output types ([`Allocations`], [`Carriers`],
//! [`AllocationOrigin`], [`CarrierEntry`], [`TypeHistogram`], etc.) are
//! re-exported so you do not need a separate `erly-instrument` dependency
//! for the common cases.
//!
//! ## Related crates
//!
//! - `erly-instrument-blocking` - blocking sibling with the same API shape.
//! - `erly-instrument` - the sans-io codec and parser. Use directly if you
//!   drive your own transport or parse saved ETF captures.
//!
//! ## Runtime stance
//!
//! Tokio. The client drives a per-peer background task. All public async
//! methods are cancellation-safe: dropping the future leaves the client
//! state consistent, though a cancellation mid-call may leave the peer with
//! an in-flight request that will eventually time out.
mod client;
mod error;

pub use crate::deps::erly_erldist::AsyncAdapter;
pub use client::InstrumentTokioClient;
pub use error::InstrumentTokioClientError;

// Re-export AllocationsOptions / CarriersOptions from the blocking sibling
// so callers need only one dep for the live client and its argument vocabulary.
pub use crate::instrument::blocking::{AllocationFlags, AllocationsOptions, CarriersOptions};

// Re-export erly-instrument public types so callers get the full typed
// output without needing a direct dep on erly-instrument.
pub use crate::deps::erly_instrument::{
    AllocationOrigin, Allocations, CarrierAllocation, CarrierEntry, Carriers, InstrumentError,
    OriginEntry, TypeHistogram,
};

// Re-export upstream dist / connection types callers compose with.
pub use crate::deps::erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use crate::deps::erly_erldist_tokio::ConnectOptions;

// Re-export `ShutdownResult` and `ClosedReason` so callers of `close()` /
// `NodeDown { reason, .. }` can name the types without adding `erly-rpc-tokio`
// as a direct dep.
pub use crate::deps::erly_rpc_tokio::{ClosedReason, ShutdownResult};

// Re-export the term, identity, and rpc-marker types carried by public
// fields and error variants (`UnexpectedReply { term }`,
// `InstrumentError::Etf`, `AllocationOrigin::{Named, Pid, Port}`,
// `AllocationsOptions::allocator_types`, `SpawnNotNegotiated`,
// `ZeroCreation`) so callers need no direct `erly-etf` / `erly-symbols` /
// `erly-rpc` dependency.
pub use crate::deps::erly_rpc::{SpawnNotNegotiated, ZeroCreation};
pub use erly_etf::{DecodeError, Term};
pub use erly_symbols::{Atom, Pid, Port};

// The connection machinery a caller composes with.
pub use crate::deps::erly_erldist_tokio::DistTokioError;
pub use crate::deps::erly_rpc::Rpc;
pub use erly_symbols::NodeName;
