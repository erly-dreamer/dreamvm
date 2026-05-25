//! Typed live wrapper over `instrument:allocations/0,1` and
//! `instrument:carriers/0,1`.
//!
//! A tool builder calls [`InstrumentClient::allocations`] or
//! [`InstrumentClient::carriers`] and gets back an [`Allocations`] or
//! [`Carriers`] value -- the same typed shapes `rizer-instrument`
//! produces from a saved ETF file -- without hand-assembling RPC
//! envelopes or feeding raw bytes through the static parser.
//!
//! See `docs/crates/rizer-instrument-blocking.md` for full scope,
//! behavioural guarantees, performance budget, test strategy, and
//! design notes.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `rizer-erldist-blocking` (also layer 5) per ADR 0009.
//!
//! ## Quick start
//!
//! ```no_run
//! use rizer_instrument_blocking::{
//!     AllocationsOptions, CarriersOptions, ConnectOptions,
//!     DFlags, HandshakeIdentity, HandshakeRole, InstrumentClient,
//! };
//! use rizer_symbols::NodeName;
//!
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("rizer@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//! let mut live = InstrumentClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default()
//! ).unwrap();
//!
//! let allocs = live.allocations(&AllocationsOptions::default()).unwrap();
//! println!("origins: {}", allocs.origins().len());
//!
//! let carriers = live.carriers(&CarriersOptions::default()).unwrap();
//! println!("carriers: {}", carriers.carriers().len());
//!
//! live.close();
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;
mod options;

pub use client::InstrumentClient;
pub use error::InstrumentClientError;
pub use options::{AllocationFlags, AllocationsOptions, CarriersOptions};
pub use rizer_erldist_blocking::Adapter;

// Re-export rizer-instrument public types so consumers get the full
// typed output without needing a direct dep on rizer-instrument.
pub use rizer_instrument::{
    AllocationOrigin, Allocations, CarrierAllocation, CarrierEntry, Carriers, OriginEntry,
    TypeHistogram,
};

// Re-export upstream dist / connection types consumers compose with.
pub use rizer_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use rizer_erldist_blocking::ConnectOptions;

/// Internal option-encoding helpers, exposed for tests only.
///
/// Production consumers should not depend on this module: shape and
/// signatures may change without notice. The integration tests under
/// `tests/options_encoding.rs` exercise the encoders here.
#[doc(hidden)]
pub mod _internals {
    pub use crate::options::{RpcEnvelope, encode_allocations_call, encode_carriers_call};
}
