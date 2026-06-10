//! Async tokio client for `instrument:allocations/1` and
//! `instrument:carriers/1`.
//!
//! The async counterpart of `erly-instrument-blocking`. Wire encoding is
//! shared via `erly-instrument-blocking::_internals`; only the drive loop
//! differs (`AsyncClient` from `erly-rpc-tokio` instead of `BlockingClient`).
//!
//! See `docs/crates/erly-instrument-tokio.md` for full scope, behavioural
//! guarantees, performance budget, test strategy, and design notes.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `erly-erldist-tokio` (also layer 5) per ADR 0009.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_instrument_tokio::{
//!     ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole,
//!     InstrumentTokioClient, AllocationsOptions,
//! };
//! use erly_symbols::NodeName;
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
//! let client = InstrumentTokioClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default()
//! ).await?;
//!
//! let data = client.allocations(&AllocationsOptions::default()).await?;
//! println!("origins: {}", data.origins().len());
//!
//! client.close().await;
//! # Ok(())
//! # }
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;

pub use client::InstrumentTokioClient;
pub use erly_erldist::AsyncAdapter;
pub use error::InstrumentTokioClientError;

// Re-export AllocationsOptions / CarriersOptions from the blocking sibling
// so consumers need only one dep for the live client and its argument vocabulary.
pub use erly_instrument_blocking::{AllocationFlags, AllocationsOptions, CarriersOptions};

// Re-export erly-instrument public types so consumers get the full typed
// output without needing a direct dep on erly-instrument.
pub use erly_instrument::{
    AllocationOrigin, Allocations, CarrierAllocation, CarrierEntry, Carriers, InstrumentError,
    OriginEntry, TypeHistogram,
};

// Re-export upstream dist / connection types consumers compose with.
pub use erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use erly_erldist_tokio::ConnectOptions;

// Re-export `ShutdownResult` and `ClosedReason` so consumers of `close()` /
// `NodeDown { reason, .. }` can name the types without adding `erly-rpc-tokio`
// as a direct dep.
pub use erly_rpc_tokio::{ClosedReason, ShutdownResult};
