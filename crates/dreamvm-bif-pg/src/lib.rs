//! `dreamvm-bif-pg`: client-side `pg` group membership BIFs.
//!
//! ## What this crate is
//!
//! Provides the BIF surface for OTP's `:pg` (process groups) module,
//! consuming `erly-pg-tokio` for the pg query protocol. At v0.4 the scope is
//! client-side, read-only: DREAM queries pg groups hosted on a C BEAM peer.
//!
//! ## v0.4 scope (confirmed during C3 buildout)
//!
//! **Client-only against a C BEAM pg host.** This is the correct v0.4 scope.
//!
//! The read-only BIFs (`which_groups`, `get_members`, `get_local_members`) are
//! implemented as RPC calls to the remote C BEAM node via `erly-pg-tokio`.
//!
//! `pg:join`, `pg:leave`, `pg:monitor`, `pg:demonitor` **require a local pg
//! scope process** on the DREAM node. OTP's `pg:join/3` calls
//! `ensure_local(PidOrPids)` (which rejects non-local pids) and then calls
//! `data_publisher:update/2` on the local scope server (`pg.erl` lines
//! 236-238). This is a local operation, not an RPC to the remote host. DREAM
//! cannot implement these without hosting a local `data_publisher` / pg scope
//! process, which is the v0.5 host-side scope work. Deferral is principled.
//!
//! ## BIFs shipped at v0.4 C3
//!
//! - `pg:which_groups/1` -- list non-empty groups in a scope.
//! - `pg:get_members/2` -- list all pids in a group (cluster-wide).
//! - `pg:get_local_members/2` -- list pids on the peer node in a group.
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
//! - `pg:demonitor/2` -- cancel a subscription; returns `ok | false`.
//!
//! The host-backed read BIFs (`get_members/2`, `get_local_members/2`,
//! `which_groups/1`) return the merged overlay (local + every connected peer's
//! contribution), which is what OTP's `get_members` reflects. The cross-node
//! sync rides over DREAM's distribution (the scope is a registered process;
//! discover/local_data/update cross via REG_SEND) -- see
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
//! **Option B** (mock + smoke deferred). Tests use `MockAsyncAdapter` from
//! `erly-otp-harness` to drive `PgClient::with_adapter` through the BIF
//! dispatch layer without a live C BEAM peer. Real integration (Option A) is
//! deferred to Z2 smoke-test alongside the full distribution acceptance
//! criterion. Engineering reason: the BIF dispatch layer is the thing under
//! test here; the `erly-pg-tokio` client itself is already tested against the
//! real OTP wire in `erly-pg-tokio`'s own integration tests. Mocking the
//! adapter at the `erly-pg-tokio` level is the right boundary.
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
