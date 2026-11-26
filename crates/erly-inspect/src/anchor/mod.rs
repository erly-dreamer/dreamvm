//! Peer-side cleanup-on-disconnect primitive for BEAM nodes.
//!
//! Install an [`Anchor`] on a connected BEAM peer with a list of typed
//! [`CleanupAction`]s. When the distribution channel drops for any reason
//! (caller crash, network break, orderly shutdown), a companion process
//! on the peer detects the loss via `erlang:monitor_node/2` and runs the
//! registered actions.
//!
//! ## Quick start
//!
//! ```no_run
//! use std::time::Duration;
//!
//! use erly_inspect::anchor::{Anchor, CleanupAction, min_cleanup_timeout};
//! use erly_dist::rpc::Rpc;
//! use erly_symbols::{Atom, NodeName};
//!
//! # fn example(rpc: &mut Rpc, adapter: &mut erly_dist::blocking::DistConnection) {
//! let local_node = NodeName::parse("tool@127.0.0.1").unwrap();
//! let actions = vec![CleanupAction::DeleteEtsTable(Atom::known("my_table"))];
//! // cleanup_now's timeout must cover the companion's per-action reply
//! // window; min_cleanup_timeout derives that floor from the action count.
//! let cleanup_budget = min_cleanup_timeout(actions.len());
//!
//! let anchor = Anchor::install(
//!     rpc,
//!     adapter,
//!     local_node,
//!     actions,
//!     Duration::from_secs(5),
//! )
//! .expect("install anchor");
//!
//! // Run cleanup explicitly when done. If you drop the handle instead,
//! // the peer-side process runs the actions when it sees {nodedown, _}.
//! anchor.cleanup_now(cleanup_budget).expect("cleanup");
//! # }
//! ```
//!
//! ## Background
//!
//! This crate gives a Rust tool builder a typed handle for the "revert this
//! if I vanish" pattern. The BEAM equivalent is a monitor-linked process
//! that runs a cleanup function on `{nodedown, Node}`; this crate ships
//! that companion process (bundled as `.beam` bytes via
//! `erly-companion-beams`) and drives the install, update, ping,
//! cleanup, and dismiss RPCs from Rust.
//!
//! The handle borrows the caller's `Rpc` state machine and [`Adapter`] for
//! the lifetime of the install; it does not own the connection.
//!
//! ## Main entry points
//!
//! - [`Anchor`] - the live handle. Construct via [`Anchor::install`].
//! - [`CleanupAction`] - the typed action list: delete an ETS table, stop
//!   the tracer, revert a module's coverage instrumentation, turn off
//!   native coverage, unregister a name, or apply an arbitrary MFA.
//! - [`Anchor::update`] - replace the action list on a live anchor.
//! - [`Anchor::ping`] - confirm the peer-side process is alive.
//! - [`Anchor::cleanup_now`] - run the actions immediately and exit.
//! - [`Anchor::dismiss`] - exit the peer-side process without running the
//!   actions.
//! - [`min_cleanup_timeout`] - shortest caller-side timeout that still
//!   lets the companion report cleanup completion.
//!
//! ## Related modules and crates
//!
//! - `erly_inspect::anchor::tokio` - async sibling with the same API shape.
//! - `erly_beam::companion` - the bundled `.beam` bytes this module loads
//!   onto the peer.
//! - `erly-dist` - the RPC and distribution layer the handle drives.
//!
//! ## Runtime stance and limitations
//!
//! Blocking. The handle borrows an `Rpc` and an [`Adapter`] supplied by
//! the caller; each method is a synchronous round-trip. There is no
//! internal thread and no internal socket. The crate does not own the
//! connection lifecycle, and the bundled companion must match the peer's
//! OTP major version (see `erly_beam::companion` for the supported
//! range).
#[allow(clippy::module_inception)]
mod anchor;
mod decoding;
mod encoding;
pub mod error;
mod types;

pub use crate::deps::erly_erldist::Adapter;
pub use anchor::{Anchor, MIN_COMPANION_VERSION, min_cleanup_timeout};
/// Argument builders re-exported for sibling modules (for example
/// `erly_inspect::cover::blocking`) that stash only the `anchor_pid` rather than the
/// full [`Anchor`] handle, to avoid sharing it across a session. Those
/// callers call `cleanup_anchor` / `update_anchor` over RPC directly;
/// re-exporting the builders avoids duplicating the wire-shape
/// construction in each one.
pub use encoding::{args_cleanup_anchor, args_update_anchor};
pub use error::{
    ActionCountOverflow, ActionFailure, AnchorError, CompanionError, OrphanState, TermDescription,
};
pub use types::CleanupAction;

// Re-export the term, identity, and rpc-marker types carried by public
// fields, variants, and signatures (`CleanupAction::CoverUncover`,
// `AnchorError::{UnexpectedReply, CleanupFailure, SpawnNotNegotiated}`,
// `Anchor::anchor_pid`, `args_update_anchor`) so callers need no direct
// `erly-etf` / `erly-symbols` / `erly-rpc` dependency.
pub use crate::deps::erly_rpc::SpawnNotNegotiated;
pub use erly_etf::Term;
pub use erly_symbols::{Atom, Pid};

// Every `Anchor` entry point is driven by a caller-owned `Rpc`, keyed on
// the local `NodeName`, and reports an incomplete round-trip as
// `AnchorError::Rpc(Status)`. All three are spelled by anyone using the
// handle at all.
pub use crate::deps::erly_rpc::{Rpc, Status};
pub use erly_symbols::NodeName;

/// Internal codec helpers re-exported for `erly-anchor-tokio`.
///
/// Not part of the public API contract; prefixed with `_` per workspace
/// convention for sibling-crate-only internals. The decoding functions are
/// generic over the adapter error type so they can be projected into the
/// tokio error space by the sibling without duplicating the decode logic.
#[doc(hidden)]
pub mod _decoding {
    pub use super::decoding::{
        decode_cleanup_anchor, decode_dismiss_anchor, decode_install_anchor, decode_load_binary,
        decode_otp_release, decode_ping_anchor, decode_update_anchor, decode_version,
    };
}

#[cfg(feature = "tokio")]
pub mod tokio;
