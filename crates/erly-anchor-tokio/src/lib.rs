//! Async tokio client over the peer-side cleanup-on-disconnect primitive.
//!
//! The async counterpart of `erly-anchor`. Reply decoding is shared via
//! `erly_anchor::_decoding`; only the drive loop and error type differ
//! (`AsyncClient` instead of `BlockingClient`/drive).
//!
//! A tool builder calls [`AsyncAnchorClient::connect`] to establish the dist
//! connection, then [`AsyncAnchorClient::install`] to load the
//! `erly_companion` library onto the peer and spawn the peer-side anchor
//! process. When the dist channel drops for any reason -- including `kill -9`
//! of the consumer, network breakage, or orderly shutdown -- the companion-side
//! process detects the loss via `erlang:monitor_node/2` and runs the registered
//! actions.
//!
//! See `docs/crates/erly-anchor-tokio.md` for scope, behavioural guarantees,
//! install failure semantics, and design notes.
//!
//! Layer 7 per `crates/xtask/src/main.rs::layer_map`. Tokio sibling of
//! `erly-anchor` (layer 6).
//!
//! ## Quick start
//!
//! ```no_run
//! use std::time::Duration;
//! use erly_anchor_tokio::{AsyncAnchorClient, CleanupAction, DFlags, HandshakeIdentity, HandshakeRole};
//! use erly_symbols::{Atom, NodeName};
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
//! let local_node = NodeName::parse("erly@127.0.0.1").unwrap();
//! let table_name = Atom::from_utf8(b"my_table").unwrap();
//!
//! let mut client = AsyncAnchorClient::connect(
//!     &local, &peer, "cookie", &Default::default()
//! ).await?;
//!
//! client.install(
//!     local_node,
//!     vec![CleanupAction::DeleteEtsTable(table_name)],
//!     Duration::from_secs(5),
//! ).await?;
//!
//! // When the dist channel drops, the peer-side process runs actions.
//! // For explicit cleanup:
//! client.cleanup_now(Duration::from_secs(10)).await?;
//! # Ok(())
//! # }
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod decoding;
mod error;

pub use client::AsyncAnchorClient;
pub use error::AnchorTokioClientError;

// Re-export OrphanState so consumers see the full vocabulary from one crate.
pub use erly_anchor::{
    ActionCountOverflow, ActionFailure, CleanupAction, CompanionError, MIN_COMPANION_VERSION,
    OrphanState, TermDescription, min_cleanup_timeout,
};

// Re-export upstream dist / connection types consumers compose with.
pub use erly_erldist::{AsyncAdapter, DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use erly_erldist_tokio::ConnectOptions;

// Re-export `ShutdownResult` and `ClosedReason` so consumers of `close()` /
// `NodeDown { reason, .. }` can name the types without adding `erly-rpc-tokio`
// as a direct dep.
pub use erly_rpc_tokio::{ClosedReason, ShutdownResult};

// Re-export `Status` so consumers can match on `NodeDown { status, .. }`
// without adding `erly-rpc` as a direct dep.
pub use erly_rpc::Status;
