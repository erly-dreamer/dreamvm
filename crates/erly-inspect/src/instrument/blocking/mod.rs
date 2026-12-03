//! Blocking client for OTP allocator instrumentation snapshots.
//!
//! Connect to a BEAM node over the Erlang distribution protocol and
//! call `instrument:allocations/1` and `instrument:carriers/1` with
//! typed results. The client owns the dist connection; each method is
//! a synchronous round-trip.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_inspect::instrument::blocking::{
//!     AllocationsOptions, CarriersOptions, ConnectOptions,
//!     DFlags, HandshakeIdentity, HandshakeRole, InstrumentClient,
//! };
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
//! let mut client = InstrumentClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default(),
//! ).unwrap();
//!
//! let allocs = client.allocations(&AllocationsOptions::default()).unwrap();
//! eprintln!("origins: {}", allocs.origins().len());
//!
//! let carriers = client.carriers(&CarriersOptions::default()).unwrap();
//! eprintln!("carriers: {}", carriers.carriers().len());
//!
//! client.close();
//! ```
//!
//! ## Background
//!
//! OTP's `instrument` module (in the `runtime_tools` application)
//! snapshots what each allocator is doing: per-origin allocation
//! histograms from `instrument:allocations/1`, and per-carrier memory
//! layout from `instrument:carriers/1`. Both BIFs require the VM to be
//! started with `+M<S>atags true` (or equivalent); if instrumentation
//! is not enabled, every call returns `{error, not_enabled}`, which
//! this crate surfaces as `InstrumentClientError::NotEnabled`.
//!
//! This crate is the blocking sibling in the instrument family. The
//! sans-io codec (`erly_trace::instrument`) owns the wire shapes and reply
//! parsers; this crate owns the connection lifecycle and the
//! request/reply round-trip. The typed output ([`Allocations`],
//! [`Carriers`]) is the same shape `erly-instrument` produces from a
//! saved ETF blob, so the same caller code handles a live snapshot
//! and an offline capture.
//!
//! If you are coming from the BEAM side: this is the Rust equivalent of
//! calling `rpc:call(Node, instrument, allocations, [Opts])` from an
//! Erlang shell, except the reply is typed ([`Allocations`] rather than
//! a raw proplist-of-proplists).
//!
//! If you need async rather than blocking, use `erly-instrument-tokio`.
//! If you need full protocol control (custom transport, pooling, etc.),
//! use the `erly_trace::instrument` codec directly.
//!
//! ## Main entry points
//!
//! - `InstrumentClient` (feature `blocking`) - the client handle.
//!   Construct via `InstrumentClient::connect` (standalone TCP) or
//!   `InstrumentClient::with_adapter` (pre-existing transport).
//! - `InstrumentClient::allocations` / `InstrumentClient::carriers`
//!   - the two snapshot methods.
//! - [`AllocationsOptions`] / [`CarriersOptions`] - per-call option
//!   structs (scheduler subset, allocator subset, histogram bounds).
//! - [`AllocationFlags`] - per-process / per-port / per-mfa attribution
//!   toggles for `allocations`.
//! - `close` - shuts down the connection.
//! - `set_rpc_timeout` / `rpc_timeout` - per-client timeout control.
//!
//! The codec output types ([`Allocations`], [`Carriers`],
//! [`AllocationOrigin`], [`CarrierEntry`], [`TypeHistogram`], etc.) are
//! re-exported so you do not need a separate `erly-instrument`
//! dependency for the common cases.
//!
//! ## Related crates
//!
//! - `erly-instrument` - the sans-io codec and parser. Use directly if
//!   you drive your own transport or parse saved ETF captures.
//! - `erly-instrument-tokio` - async tokio sibling with the same API
//!   shape.
//!
//! ## Runtime stance
//!
//! Blocking. The client drives its dist connection synchronously on
//! the calling thread; each method call blocks until the reply arrives
//! or the configured timeout expires. `InstrumentClient` is not
//! `Clone`; share it via `Arc<Mutex<>>` if multiple callers need access.
#[cfg(feature = "blocking")]
mod client;
#[cfg(feature = "blocking")]
mod error;
mod options;

#[cfg(feature = "blocking")]
pub use crate::deps::erly_erldist_blocking::Adapter;
#[cfg(feature = "blocking")]
pub use client::InstrumentClient;
#[cfg(feature = "blocking")]
pub use error::InstrumentClientError;
pub use options::{AllocationFlags, AllocationsOptions, CarriersOptions};

// Re-export erly-instrument public types so callers get the full
// typed output without needing a direct dep on erly-instrument.
pub use crate::deps::erly_instrument::{
    AllocationOrigin, Allocations, CarrierAllocation, CarrierEntry, Carriers, OriginEntry,
    TypeHistogram,
};

// Re-export upstream dist / connection types callers compose with.
pub use crate::deps::erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
#[cfg(feature = "blocking")]
pub use crate::deps::erly_erldist_blocking::ConnectOptions;

// Re-export the term, identity, and rpc-marker types carried by public
// fields and error variants (`UnexpectedReply { term }`,
// `InstrumentError::Etf`, `AllocationOrigin::{Named, Pid, Port}`,
// `AllocationsOptions::allocator_types`, `SpawnNotNegotiated`,
// `ZeroCreation`) so callers need no direct `erly-etf` / `erly-symbols` /
// `erly-dist` dependency.
pub use crate::deps::erly_rpc::{SpawnNotNegotiated, ZeroCreation};
pub use erly_etf::{DecodeError, Term};
pub use erly_symbols::{Atom, Pid, Port};

// The connection machinery a caller composes with, plus the codec error
// `InstrumentClientError::Decode` sources: `DistConnection` is
// `InstrumentClient`'s default adapter, `with_adapter` takes an `Rpc`,
// and `connect` a `NodeName`.
#[cfg(feature = "blocking")]
pub use crate::deps::erly_erldist_blocking::{DistBlockingError, DistConnection};
pub use crate::deps::erly_instrument::InstrumentError;
pub use crate::deps::erly_rpc::Rpc;
pub use erly_symbols::NodeName;

/// Internal option-encoding helpers, exposed for tests only.
///
/// Production callers should not depend on this module: shape and
/// signatures may change without notice. The integration tests under
/// `tests/options_encoding.rs` exercise the encoders here.
#[doc(hidden)]
pub mod _internals {
    pub use crate::instrument::blocking::options::{
        RpcEnvelope, encode_allocations_call, encode_carriers_call,
    };
}
