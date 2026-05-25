//! Async tokio client for `instrument:allocations/1` and
//! `instrument:carriers/1`.
//!
//! The async counterpart of `rizer-instrument-blocking`. Wire encoding is
//! shared via `rizer-instrument-blocking::_internals`; only the drive loop
//! differs (`AsyncClient` from `rizer-rpc-tokio` instead of `BlockingClient`).
//!
//! See `docs/crates/rizer-instrument-tokio.md` for full scope, behavioural
//! guarantees, performance budget, test strategy, and design notes.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `rizer-erldist-tokio` (also layer 5) per ADR 0009.
//!
//! ## Quick start
//!
//! ```no_run
//! use rizer_instrument_tokio::{
//!     ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole,
//!     InstrumentTokioClient, AllocationsOptions,
//! };
//! use rizer_symbols::NodeName;
//!
//! # #[tokio::main]
//! # async fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("rizer@127.0.0.1").unwrap(),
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
pub use error::InstrumentTokioClientError;
pub use rizer_erldist::AsyncAdapter;

// Re-export AllocationsOptions / CarriersOptions from the blocking sibling
// so consumers need only one dep for the live client and its argument vocabulary.
pub use rizer_instrument_blocking::{AllocationFlags, AllocationsOptions, CarriersOptions};

// Re-export rizer-instrument public types so consumers get the full typed
// output without needing a direct dep on rizer-instrument.
pub use rizer_instrument::{
    AllocationOrigin, Allocations, CarrierAllocation, CarrierEntry, Carriers, InstrumentError,
    OriginEntry, TypeHistogram,
};

// Re-export upstream dist / connection types consumers compose with.
pub use rizer_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use rizer_erldist_tokio::ConnectOptions;
