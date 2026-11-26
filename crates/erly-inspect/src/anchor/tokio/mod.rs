//! Async tokio client for the peer-side cleanup-on-disconnect primitive.
//!
//! Install an [`AsyncAnchorClient`] on a connected BEAM peer with a list of
//! typed [`CleanupAction`]s. When the distribution channel drops for any
//! reason (caller crash, network break, orderly shutdown), a companion
//! process on the peer detects the loss via `erlang:monitor_node/2` and runs
//! the registered actions.
//!
//! This is the async sibling of `erly_inspect::anchor::Anchor`: the same lifecycle
//! and wire shapes, driven over a tokio dist adapter so each call is an
//! `async fn` you can `.await` inside an existing tokio application.
//!
//! ## Quick start
//!
//! ```no_run
//! use std::time::Duration;
//! use erly_inspect::anchor::tokio::{
//!     AsyncAnchorClient, CleanupAction, DFlags, HandshakeIdentity, HandshakeRole,
//! };
//! use erly_symbols::{Atom, NodeName};
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("erly@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//! let local_node = NodeName::parse("erly@127.0.0.1").unwrap();
//! let table_name = Atom::known("my_table");
//!
//! let mut client = AsyncAnchorClient::connect(
//!     &local, &peer, "cookie", &Default::default(),
//! ).await?;
//!
//! client.install(
//!     local_node,
//!     vec![CleanupAction::DeleteEtsTable(table_name)],
//!     Duration::from_secs(5),
//! ).await?;
//!
//! // When the dist channel drops, the peer-side process runs the actions.
//! // For explicit cleanup instead of drop-triggered cleanup:
//! client.cleanup_now(Duration::from_secs(10)).await?;
//! # Ok(())
//! # }
//! ```
//!
//! ## Background
//!
//! This crate gives a Rust tool builder a typed handle for the "revert this
//! if I vanish" pattern: register cleanup actions on a BEAM peer that fire
//! automatically when your connection goes away. The BEAM equivalent is a
//! monitor-linked process that runs a cleanup function on
//! `{nodedown, Node}`; this module ships that companion process (bundled as
//! `.beam` bytes via `erly_beam::companion`) and drives the install, update,
//! ping, and cleanup RPCs from Rust.
//!
//! If you are coming from the BEAM side: this is like calling `rpc:call/4`
//! from inside a GenServer, where the caller's process is free to handle
//! other messages while the RPC is in flight.
//!
//! ## Main entry points
//!
//! - [`AsyncAnchorClient`] - the async client handle. Construct via
//!   [`AsyncAnchorClient::connect`] (standalone) or
//!   [`AsyncAnchorClient::with_adapter`] (pre-existing transport).
//! - [`CleanupAction`] - the typed action list: delete an ETS table, stop
//!   the tracer, revert a module's coverage instrumentation, turn off
//!   native coverage, unregister a name, or apply an arbitrary MFA.
//! - [`AsyncAnchorClient::install`] - load the companion and spawn the
//!   peer-side anchor process.
//! - [`AsyncAnchorClient::update`] - replace the action list on a live
//!   anchor.
//! - [`AsyncAnchorClient::ping`] - confirm the peer-side process is alive.
//! - [`AsyncAnchorClient::cleanup_now`] - run the actions immediately and
//!   exit.
//! - [`AsyncAnchorClient::dismiss`] - exit the peer-side process without
//!   running the actions.
//! - [`crate::anchor::min_cleanup_timeout`] - shortest caller-side timeout
//!   that still lets the companion report cleanup completion.
//!
//! ## Related modules and crates
//!
//! - `erly_inspect::anchor` - the blocking sibling with the same lifecycle; this
//!   module re-uses its wire encoding and reply decoding.
//! - `erly_beam::companion` - the bundled `.beam` bytes loaded onto the
//!   peer during install.
//!
//! ## Runtime stance and limitations
//!
//! Tokio. The client drives a background task per connection. All public
//! async methods are safe to drop mid-`.await` in the sense that no Rust
//! state is left half-written -- but an `install` dropped after the driver
//! admitted its command may still complete on the peer: the driver issues
//! the request independently, and the client publishes the returned pid
//! only when the future runs to completion. The client therefore keeps
//! its previous lease state while the peer may hold an untracked anchor.
//! Treat a dropped `install` as an install whose outcome is unknown
//! (reconnect or tear the client down, which closes the channel and fires
//! the peer's cleanup-on-disconnect). The bundled companion must match
//! the peer's OTP major version; [`AsyncAnchorClient::install`] surfaces a
//! typed error if no matching `.beam` is available (see
//! `erly-companion-beams` for the supported range).
mod client;
mod decoding;
mod error;

pub use client::AsyncAnchorClient;
pub use error::AnchorTokioClientError;

// Re-export the codec's typed shapes so callers see the vocabulary this
// crate hands back from one crate. The codec's `min_cleanup_timeout`
// helper is not forwarded: reaching for it means taking the `erly-anchor`
// dependency deliberately.
pub use crate::anchor::{
    ActionCountOverflow, ActionFailure, CleanupAction, CompanionError, MIN_COMPANION_VERSION,
    OrphanState, TermDescription,
};

// Re-export upstream dist / connection types callers compose with.
pub use crate::deps::erly_erldist::{
    AsyncAdapter, DFlags, HandshakeIdentity, HandshakeRole, PeerInfo,
};
// `ConnectOptions` is what `connect` takes; `DistTokioError` is what
// `AnchorTokioClientError::Connect` carries when it fails.
pub use crate::deps::erly_erldist_tokio::{ConnectOptions, DistTokioError};

// Re-export `ShutdownResult` and `ClosedReason` so callers of `close()` /
// `NodeDown { reason, .. }` can name the types without adding `erly-rpc-tokio`
// as a direct dep.
pub use crate::deps::erly_rpc_tokio::{ClosedReason, ShutdownResult};

// Re-export `Status` so callers can match on `NodeDown { status, .. }`
// without adding `erly-rpc` as a direct dep.
pub use crate::deps::erly_rpc::Status;

// Re-export Term and the rpc identity types that appear in public error
// variants so callers can name them without adding direct deps.
pub use crate::deps::erly_rpc::{SpawnNotNegotiated, ZeroCreation};
pub use erly_etf::Term;

// `AsyncAnchorClient::anchor_pid` returns `Option<&Pid>`; re-export the
// identity type so callers need no direct `erly-symbols` dependency.
pub use erly_symbols::{Atom, Pid};

// `connect` takes the peer's `NodeName` and `install` the local one;
// `with_adapter` takes a caller-built `Rpc`.
pub use crate::deps::erly_rpc::Rpc;
pub use erly_symbols::NodeName;
