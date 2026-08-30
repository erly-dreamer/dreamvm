//! OTP `pg` (process groups) BIFs for the DREAM runtime.
//!
//! Wire BEAM code's calls to OTP's `pg` module onto the DREAM runtime. The
//! crate dispatches `pg:join/3`, `pg:leave/3`, `pg:monitor_scope/1`,
//! `pg:monitor/2`, `pg:demonitor/2`, `pg:get_members/2`,
//! `pg:get_local_members/2`, and `pg:which_groups/1` either to a local
//! process-group host or to a remote peer, so BEAM code that calls `pg`
//! behaves the same as on OTP.
//!
//! ## Quick start
//!
//! Build the two dispatch tables once the node's process-group host and its
//! distribution connection are up, then register them with the BIF table so
//! the interpreter resolves `pg:*` MFA calls:
//!
//! ```no_run
//! # use std::sync::Arc;
//! # use dreamvm_atom_table::AtomTable;
//! # use dreamvm_bif_pg::{PgBifDispatchProd, PgHostBifDispatch, PgScopeProd};
//! # use dreamvm_host_runtime::PgHostHandle;
//! # fn setup(
//! #     host: PgHostHandle,
//! #     remote_scope: PgScopeProd,
//! # ) {
//! let atom_table = Arc::new(AtomTable::new(256));
//!
//! // Mutating BIFs and the merged-overlay reads, backed by the local host.
//! let host_dispatch =
//!     PgHostBifDispatch::new(host, Arc::clone(&atom_table));
//!
//! // Client-only reads against a remote peer's pg server.
//! let client_dispatch = PgBifDispatchProd::new(Arc::new(remote_scope), atom_table);
//! # }
//! ```
//!
//! ## Background: OTP `pg`
//!
//! OTP's `pg` module implements distributed process groups. Each group lives
//! under a named *scope* (an atom). A process joins a group with `pg:join/3`,
//! leaves with `pg:leave/3`, and any node in the scope can ask for the members
//! of a group with `pg:get_members/2` (cluster-wide) or
//! `pg:get_local_members/2` (this node only). `pg:monitor/2` and
//! `pg:monitor_scope/1` subscribe the caller to membership-change messages.
//! Membership is held in a local `data_publisher` scope process and replicated
//! peer to peer; `join` and `leave` reject pids that are not local to the
//! calling node.
//!
//! DREAM hosts that local scope process as a supervised task
//! (`dreamvm-host-runtime`'s `PgHostHandle`) and reaches a remote peer through
//! the `erly-pg-tokio` async client.
//!
//! ## Main entry points
//!
//! - [`PgHostBifDispatch`]: dispatch table for the host-backed BIFs (`join`,
//!   `leave`, `monitor`, `monitor_scope`, `demonitor`, and the merged-overlay
//!   reads).
//! - [`PgBifDispatch`] (alias [`PgBifDispatchProd`]): dispatch table for the
//!   client-only reads against a remote peer.
//! - [`PgScope`] (alias [`PgScopeProd`]): the async pg client the client
//!   dispatch drives.
//! - [`PgBifError`]: the typed error; [`PgBifError::into_exception`] maps it to
//!   a BEAM exception.
//!
//! ## Related crates
//!
//! - `dreamvm-host-runtime` provides the supervised pg scope host that backs
//!   [`PgHostBifDispatch`].
//! - `erly-pg-tokio` provides the async RPC client that backs [`PgScope`].
//! - `dreamvm-term` provides the `Term` values the BIFs take and return.
//! - `dreamvm-error` provides the exception and trap-outcome types.
//!
//! ## Runtime stance
//!
//! Both dispatch surfaces use native trap outcomes for wait-bearing work. The
//! client parks the calling process while an RPC completes; the host admits a
//! command synchronously and parks that process while the supervised host task
//! replies. Neither path blocks a scheduler thread.
//!
//! One client connection may carry several in-flight reads. The erly client
//! task owns its mutable distribution state and correlates each RPC with a
//! separate reply channel, so a slow request does not prevent another request
//! from being admitted.
//!
//! The client path is generic over the distribution adapter so tests inject a
//! mock without a live peer; production code uses the `*Prod` aliases that bind
//! the real tokio distribution connection. Safe Rust only
//! (`#![forbid(unsafe_code)]`); no feature flags.

#![forbid(unsafe_code)]

pub mod dispatch;
pub mod error;
pub mod host_dispatch;
pub mod scope;
#[cfg(feature = "term-heap-kernel-migration")]
mod selected;
pub mod term_conv;

pub use dispatch::{PgBifDispatch, PgBifDispatchProd, PgBifId};
pub use error::PgBifError;
// `PgBifError` hands both of these out as public payloads, so both are nameable
// from this crate's own root rather than only through a direct dependency.
pub use dreamvm_etf::EtfError;
pub use dreamvm_term::IdentityClassificationError;
pub use host_dispatch::{PgHostBifDispatch, PgHostBifId};
pub use scope::{PgScope, PgScopeProd};
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub use selected::{SelectedPgService, install_selected_pg_service};
