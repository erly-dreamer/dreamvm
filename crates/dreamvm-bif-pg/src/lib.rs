//! `dreamvm-bif-pg`: OTP `pg` (process groups) BIFs.
//!
//! ## What this crate is
//!
//! Provides the BIF surface for OTP's `:pg` (process groups) module. It carries
//! two dispatch surfaces:
//!
//! - **Client surface** ([`PgBifDispatch`], v0.4 C3): the read-only BIFs
//!   (`which_groups`, `get_members`, `get_local_members`) as async RPC to a peer
//!   pg host via `erly-pg-tokio`, returning `NativeOutcome::Trap(future)` so the
//!   scheduler thread never blocks.
//! - **Host surface** ([`PgHostBifDispatch`], v0.5 C7): the mutating BIFs OTP
//!   keeps node-local (`join/3`, `leave/3`, `monitor_scope/1`, `monitor/2`,
//!   `demonitor/2`) plus the host-backed read BIFs, driven against a supervised
//!   local pg scope server (`dreamvm-host-runtime`'s `PgHostHandle`).
//!
//! ## Why the host surface exists (C7 lifted the v0.4 deferral)
//!
//! `pg:join`, `pg:leave`, `pg:monitor`, `pg:demonitor` **require a local pg
//! scope process** on the DREAM node. OTP's `pg:join/3` calls
//! `ensure_local(PidOrPids)` (which rejects non-local pids) and then dispatches
//! to the local scope server (`pg.erl` lines 235-238). This is a local
//! operation, not an RPC to a remote host. At v0.4 DREAM had no local scope
//! process, so these were deferred; C6's `dreamvm-host-runtime` now provides one
//! and C7 implements them against it.
//!
//! ## Read BIFs (`which_groups/1`, `get_members/2`, `get_local_members/2`)
//!
//! - On the client surface, RPC calls to the peer pg host.
//! - On the host surface, served from the host's merged overlay (local + every
//!   connected peer's contribution), which is what OTP's `get_members` reflects.
//!
//! ## BIFs shipped at v0.5 C7 (host-side pg)
//!
//! Backed by `dreamvm-host-runtime`'s supervised pg scope server
//! ([`PgHostBifDispatch`]); the v0.4 deferral is lifted now that DREAM hosts a
//! local scope process:
//!
//! - `pg:join/3` -- add local pid(s) to a group (host `ensure_local` enforces
//!   locality, matching OTP `ensure_local/1`).
//! - `pg:leave/3` -- remove local pid(s) from a group.
//! - `pg:monitor_scope/1` -- subscribe to every group; returns `{Ref, #{Group
//!   => [Pid]}}`.
//! - `pg:monitor/2` -- subscribe to one group; returns `{Ref, [Pid]}`.
//! - `pg:demonitor/2` -- cancel a subscription; always returns `ok` (OTP 29
//!   idempotent shape: `data_publisher:unsubscribe/2` then `flush/1`).
//!
//! The cross-node sync rides over DREAM's distribution (the scope is a
//! registered process; discover/local_data/update cross via REG_SEND) -- see
//! `docs/crates/dreamvm-host-runtime.md` and `dreamvm-node`.
//!
//! ## Layer
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Depends on
//! `dreamvm-distribution` (layer 8), `dreamvm-atom-table` (layer 5),
//! `dreamvm-term` (layer 4), `dreamvm-error` (layer 5),
//! `erly-pg-tokio` (erly layer 5, external).
//!
//! ## Test approach
//!
//! The client surface uses `MockAsyncAdapter` from `erly-otp-harness` to drive
//! `PgClient::with_adapter` through the BIF dispatch layer without a live C BEAM
//! peer (`tests/bif_dispatch.rs`); the `erly-pg-tokio` client itself is already
//! tested against the real OTP wire in its own integration tests, so mocking at
//! the adapter boundary is the right seam. The host surface drives
//! `PgHostBifDispatch` against a *real* supervised pg host -- no mocking of the
//! host (`tests/host_bif_dispatch.rs`). `tests/oracle.rs` loads the committed
//! `tests/oracles/pg_oracle.toml` and asserts each entry against the live host
//! (and the client mock for the standalone-pg badarg entry), per ADR 0008.
//!
//! ## OTP citations
//!
//! - `pg:which_groups/1`: `lib/kernel/src/pg.erl` lines 406-413.
//! - `pg:get_members/2`: `lib/kernel/src/pg.erl` lines 357-375.
//! - `pg:get_local_members/2`: `lib/kernel/src/pg.erl` lines 380-398.
//! - `pg:join/3` local-only semantics: `lib/kernel/src/pg.erl` lines 236-238
//!   (`ensure_local` + `data_publisher:update`).

#![forbid(unsafe_code)]

pub mod dispatch;
pub mod error;
pub mod host_dispatch;
pub mod scope;
pub mod term_conv;

pub use dispatch::{PgBifDispatch, PgBifDispatchProd, PgBifId};
pub use error::PgBifError;
pub use host_dispatch::{PgHostBifDispatch, PgHostBifId};
pub use scope::{PgScope, PgScopeProd};
