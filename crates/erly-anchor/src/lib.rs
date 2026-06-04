//! Peer-side cleanup-on-disconnect primitive for the erly toolbox.
//!
//! A tool builder installs an [`Anchor`] on a connected BEAM peer with a list
//! of typed [`CleanupAction`]s; when the dist channel drops -- for any reason,
//! including `kill -9` of the consumer, network breakage, or orderly shutdown
//! -- a companion-side process detects the loss via `erlang:monitor_node/2`
//! and runs the registered actions.
//!
//! ## Quick start
//!
//! ```no_run
//! use std::time::Duration;
//!
//! use erly_anchor::{Anchor, CleanupAction};
//! use erly_rpc::Rpc;
//! use erly_symbols::{Atom, NodeName};
//!
//! # fn example(rpc: &mut Rpc, adapter: &mut erly_erldist_blocking::DistConnection) {
//! let local_node = NodeName::parse("tool@127.0.0.1").unwrap();
//! let table_name = Atom::from_utf8(b"my_table").unwrap();
//! let actions = vec![CleanupAction::DeleteEtsTable(table_name)];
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
//! // When anchor drops without explicit cleanup_now(), the peer-side
//! // process runs actions on {nodedown, _}. For explicit cleanup:
//! anchor.cleanup_now(Duration::from_secs(5)).expect("cleanup");
//! # }
//! ```
//!
//! See `docs/crates/erly-anchor.md` for scope, behavioural guarantees,
//! install failure semantics, and design notes.
//!
//! Layer 6 per `crates/xtask/src/main.rs::layer_map`. Lifecycle-oriented
//! single crate; ADR 0017 sans-io / -live split does not apply.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod anchor;
mod decoding;
mod encoding;
pub mod error;
mod types;

pub use anchor::{Anchor, MIN_COMPANION_VERSION, min_cleanup_timeout};
/// Re-exported for `erly-cover-blocking` (and future live-family consumers) that
/// stash only the `anchor_pid` rather than the full `Anchor` handle to avoid
/// borrow co-ownership with the session. The session calls `cleanup_anchor`
/// and `update_anchor` directly from the stashed pid; re-exporting the
/// argument builders avoids duplicating the 3-line term-building in each
/// consumer.
pub use encoding::{args_cleanup_anchor, args_update_anchor};
pub use erly_erldist::Adapter;
pub use error::{
    ActionCountOverflow, ActionFailure, AnchorError, CompanionError, OrphanState, TermDescription,
};
pub use types::CleanupAction;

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
