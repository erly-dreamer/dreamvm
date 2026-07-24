//! Async pg client wrapper used by the client-side BIF dispatch.
//!
//! [`PgScope`]`<A>` wraps an `erly_pg_tokio::PgClient<A>` connected to a remote
//! peer running the pg server, and exposes async query methods for the three
//! read-only pg BIFs:
//!
//! - [`PgScope::which_groups`] returns `Vec<erly_etf::Term>`
//! - [`PgScope::get_members`] returns `Vec<erly_symbols::Pid>`
//! - [`PgScope::get_local_members`] returns `Vec<erly_symbols::Pid>`
//!
//! These methods return `erly_etf`-layer values; the DREAM-term conversion
//! happens in [`crate::dispatch`] after the async call returns.
//!
//! ## Why the `Arc<Mutex<PgClient>>` wrapper
//!
//! `PgClient` takes `&self` on queries but the BIF dispatch layer needs to
//! share one connection across multiple calls. The `Mutex` serializes queries
//! on the single underlying connection; the `Arc` lets [`crate::dispatch::PgBifDispatch`]
//! hand out cloneable scope references.
//!
//! ## Generic over the adapter
//!
//! [`PgScope`] is generic over `A: AsyncAdapter + Send + 'static`. Production
//! code instantiates `PgScope<erly_erldist_tokio::DistConnection>`; tests
//! substitute a `MockAsyncAdapter`. Both share the same query paths and
//! dispatch code.
//!
//! ## `Send + 'static` bound
//!
//! `PgScope<A: AsyncAdapter + Send + 'static>: Send + 'static`. The chain:
//! `Arc<Mutex<PgClient<A>>>` is `Send + Sync` when `PgClient<A>: Send`, which
//! holds because `AsyncClient` wraps an `mpsc::Sender` and a `JoinHandle`
//! (both `Send`) and `PeerInfo: Send`; `erly_erldist_tokio::DistConnection` is
//! itself `Send`.

use std::sync::Arc;

use erly_erldist_tokio::AsyncAdapter;
use erly_etf::Term as EtfTerm;
use erly_pg_tokio::{PgClient, PgClientError};
use erly_symbols::{Atom as ErlAtom, Pid as ErlPid};
use tokio::sync::Mutex;

/// A shared, async-capable pg client scoped to one remote peer's pg server.
///
/// Clone cheaply (inner `Arc`); all clones share the same underlying
/// `PgClient` connection.
///
/// Generic over `A: AsyncAdapter` so tests can substitute
/// `MockAsyncAdapter` without a live peer. Production code uses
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
    /// # Errors
    ///
    /// Returns `Err(PgClientError)` if the RPC fails or the peer reports a
    /// stopped/unknown scope (which surfaces as `{badrpc, ...}`).
    pub async fn which_groups(&self, scope: ErlAtom) -> Result<Vec<EtfTerm>, PgClientError> {
        let guard = self.inner.lock().await;
        guard.which_groups(scope).await
    }

    /// Query `pg:get_members(Scope, Group)`.
    ///
    /// Returns all pids across the cluster that are members of `group` in
    /// `scope`.
    ///
    /// # Errors
    ///
    /// Returns `Err(PgClientError)` if the RPC fails or the peer reports a
    /// stopped/unknown scope.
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
    /// # Errors
    ///
    /// Returns `Err(PgClientError)` if the RPC fails or the peer reports a
    /// stopped/unknown scope.
    pub async fn get_local_members(
        &self,
        scope: ErlAtom,
        group: EtfTerm,
    ) -> Result<Vec<ErlPid>, PgClientError> {
        let guard = self.inner.lock().await;
        guard.get_local_members(scope, group).await
    }
}
