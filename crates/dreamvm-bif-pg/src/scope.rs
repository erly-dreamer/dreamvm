//! `PgScope` -- async pg client wrapper for DREAM BIF dispatch.
//!
//! `PgScope<A>` wraps an `erly_pg_tokio::PgClient<A>` (connected to a remote C
//! BEAM node running the pg server) and exposes async query methods for the
//! three read-only pg BIFs DREAM supports at v0.4:
//!
//! - `which_groups(scope)` -> `Vec<erly_etf::Term>`
//! - `get_members(scope, group)` -> `Vec<erly_symbols::Pid>`
//! - `get_local_members(scope, group)` -> `Vec<erly_symbols::Pid>`
//!
//! These methods return `erly_etf`-layer values; the DREAM-term conversion
//! happens in `dreamvm_bif_pg::dispatch` after the async call returns.
//!
//! ## Why the `Arc<Mutex<PgClient>>` wrapper
//!
//! `PgClient` takes `&self` on queries but the BIF dispatch layer needs to
//! share one connection across multiple calls (BIF dispatch is not async-aware
//! at v0.4). The `Mutex` serializes queries on the single underlying connection;
//! the `Arc` lets `PgBifDispatch` hand out cloneable scope references.
//!
//! At v0.5, when the scheduler runs inside a full tokio executor, this becomes
//! a pool via `erly-pg-tokio`'s connection-pool extension point.
//!
//! ## Generic over the adapter
//!
//! `PgScope<A>` is generic over `A: erly_erldist_tokio::AsyncAdapter + Send +
//! 'static`. Production code instantiates
//! `PgScope<erly_erldist_tokio::DistConnection>`; tests substitute a
//! `MockAsyncAdapter`. Both share the same query paths and dispatch code.
//!
//! ## v0.4 scope
//!
//! Client-only: DREAM queries a C BEAM pg host. `join` / `leave` /
//! `monitor` / `demonitor` require a local pg scope process and defer to v0.5
//! host-side pg (see `docs/crates/dreamvm-bif-pg.md`, Deferred section).
//!
//! OTP reference: `lib/kernel/src/pg.erl` (which_groups/1 lines 412-413;
//! get_members/2 lines 357-375; get_local_members/2 lines 380-398).

use std::sync::Arc;

use erly_erldist_tokio::AsyncAdapter;
use erly_etf::Term as EtfTerm;
use erly_pg_tokio::{PgClient, PgClientError};
use erly_symbols::{Atom as ErlAtom, Pid as ErlPid};
use tokio::runtime::Handle;
use tokio::sync::Mutex;

use crate::error::PgBifError;

/// A shared, async-capable pg client scoped to one remote C BEAM pg host.
///
/// Clone cheaply (inner `Arc`); all clones share the same underlying
/// `PgClient` connection and the same tokio runtime handle.
///
/// Generic over `A: AsyncAdapter` so tests can substitute
/// `MockAsyncAdapter` without a live C BEAM peer. Production code uses
/// `PgScope<erly_erldist_tokio::DistConnection>`.
#[derive(Clone)]
pub struct PgScope<A: AsyncAdapter + Send + 'static> {
    inner: Arc<Mutex<PgClient<A>>>,
    handle: Handle,
}

/// Production alias: `PgScope` backed by the real tokio distribution connection.
pub type PgScopeProd = PgScope<erly_erldist_tokio::DistConnection>;

impl PgScope<erly_erldist_tokio::DistConnection> {
    /// Wrap an already-connected `PgClient` and a tokio runtime handle.
    ///
    /// `handle` must be a live handle to the runtime that owns the
    /// underlying `DistConnection`'s I/O tasks. Pass
    /// `tokio::runtime::Handle::current()` from within async context, or
    /// store the handle at runtime startup and pass it in here.
    pub fn new(client: PgClient<erly_erldist_tokio::DistConnection>, handle: Handle) -> Self {
        Self {
            inner: Arc::new(Mutex::new(client)),
            handle,
        }
    }
}

impl<A: AsyncAdapter + Send + 'static> PgScope<A> {
    /// Wrap a `PgClient<A>` and a tokio runtime handle.
    ///
    /// Used by tests to drive the scope through a `MockAsyncAdapter`.
    /// Production code should use [`PgScope::new`].
    #[doc(hidden)]
    pub fn with_adapter(client: PgClient<A>, handle: Handle) -> Self {
        Self {
            inner: Arc::new(Mutex::new(client)),
            handle,
        }
    }

    /// Query `pg:which_groups(Scope)`.
    ///
    /// Returns the list of non-empty group names as `erly_etf::Term` values
    /// (the raw wire shape, before DREAM term conversion).
    ///
    /// OTP reference: `lib/kernel/src/pg.erl` which_groups/1 lines 412-413.
    pub async fn which_groups(&self, scope: ErlAtom) -> Result<Vec<EtfTerm>, PgClientError> {
        let guard = self.inner.lock().await;
        guard.which_groups(scope).await
    }

    /// Query `pg:get_members(Scope, Group)`.
    ///
    /// Returns all pids across the cluster that are members of `group`
    /// in `scope`.
    ///
    /// OTP reference: `lib/kernel/src/pg.erl` get_members/2 lines 357-375.
    pub async fn get_members(
        &self,
        scope: ErlAtom,
        group: EtfTerm,
    ) -> Result<Vec<ErlPid>, PgClientError> {
        let guard = self.inner.lock().await;
        guard.get_members(scope, group).await
    }

    /// Query `pg:get_local_members(Scope, Group)`.
    ///
    /// Returns pids on the peer node only that are members of `group`.
    ///
    /// OTP reference: `lib/kernel/src/pg.erl` get_local_members/2 lines 380-398.
    pub async fn get_local_members(
        &self,
        scope: ErlAtom,
        group: EtfTerm,
    ) -> Result<Vec<ErlPid>, PgClientError> {
        let guard = self.inner.lock().await;
        guard.get_local_members(scope, group).await
    }

    /// Synchronous bridge: run an async future to completion on the stored
    /// tokio runtime handle.
    ///
    /// Used by `PgBifDispatch::dispatch` to bridge the synchronous BIF
    /// dispatch interface to the async pg client. Must NOT be called from
    /// within an async context (panics via `block_on` contract).
    pub fn block_on<F, T>(&self, future: F) -> T
    where
        F: std::future::Future<Output = T>,
    {
        self.handle.block_on(future)
    }

    /// Map a `PgClientError` to `PgBifError`.
    pub fn client_err(e: PgClientError) -> PgBifError {
        PgBifError::Client(e)
    }
}
