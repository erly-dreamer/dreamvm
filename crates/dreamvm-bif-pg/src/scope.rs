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
//! share one connection across multiple calls. The `Mutex` serializes queries
//! on the single underlying connection; the `Arc` lets `PgBifDispatch` hand
//! out cloneable scope references.
//!
//! ## Generic over the adapter
//!
//! `PgScope<A>` is generic over `A: erly_erldist_tokio::AsyncAdapter + Send +
//! 'static`. Production code instantiates
//! `PgScope<erly_erldist_tokio::DistConnection>`; tests substitute a
//! `MockAsyncAdapter`. Both share the same query paths and dispatch code.
//!
//! ## Send + 'static bound (Q3 verification)
//!
//! `PgScope<A: AsyncAdapter + Send + 'static>: Send + 'static`. The chain:
//! - `Arc<Mutex<PgClient<A>>>`: `Arc` is `Send + Sync` when `Mutex<T>: Send +
//!   Sync`, which holds when `T: Send`; `PgClient<A> = (AsyncClient<A,
//!   PgClientError>, PeerInfo)` is `Send` because `AsyncClient` wraps
//!   `mpsc::Sender` and `JoinHandle` (both `Send`) and `PhantomData<fn() ->
//!   (A, E)>` (variance-safe); `PeerInfo: Send`.
//! - `erly_erldist_tokio::DistConnection: Send` (documented in its own module:
//!   "all fields are `Send`").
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
use tokio::sync::Mutex;

/// A shared, async-capable pg client scoped to one remote C BEAM pg host.
///
/// Clone cheaply (inner `Arc`); all clones share the same underlying
/// `PgClient` connection.
///
/// Generic over `A: AsyncAdapter` so tests can substitute
/// `MockAsyncAdapter` without a live C BEAM peer. Production code uses
/// `PgScope<erly_erldist_tokio::DistConnection>`.
#[derive(Clone)]
pub struct PgScope<A: AsyncAdapter + Send + 'static> {
    inner: Arc<Mutex<PgClient<A>>>,
}

/// Production alias: `PgScope` backed by the real tokio distribution connection.
pub type PgScopeProd = PgScope<erly_erldist_tokio::DistConnection>;

impl PgScope<erly_erldist_tokio::DistConnection> {
    /// Wrap an already-connected `PgClient`.
    pub fn new(client: PgClient<erly_erldist_tokio::DistConnection>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(client)),
        }
    }
}

impl<A: AsyncAdapter + Send + 'static> PgScope<A> {
    /// Wrap a `PgClient<A>`.
    ///
    /// Used by tests to drive the scope through a `MockAsyncAdapter`.
    /// Production code should use [`PgScope::new`].
    #[doc(hidden)]
    pub fn with_adapter(client: PgClient<A>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(client)),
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
}
