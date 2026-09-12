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
//! ## Sharing one client
//!
//! `PgClient` takes `&self` on queries but the BIF dispatch layer needs to
//! share one connection across multiple calls. An `Arc` lets the default
//! runtime's `PgBifDispatch` hand out cloneable scope references
//! without serializing whole network round trips.
//!
//! The client is safe to share directly because its async driver task owns the
//! mutable distribution adapter and RPC correlation state. Each query sends a
//! command to that task and waits on its own reply channel, so several queries
//! can be in flight on the same ordered connection at once.
//!
//! ## Generic over the adapter
//!
//! [`PgScope`] is generic over `A: AsyncAdapter + Send + 'static`. Production
//! code instantiates `PgScope<erly_erldist_tokio::DistConnection>`; tests
//! substitute a `MockAsyncAdapter`. Both share the same query paths and
//! dispatch code.
//!
//! ## `Send + Sync + 'static` bound
//!
//! `PgScope<A: AsyncAdapter + Send + 'static>: Send + Sync + 'static`.
//! `PgClient` stores the command sender and driver task handle rather than the
//! adapter itself; the task exclusively owns the adapter. The production
//! `erly_erldist_tokio::DistConnection` therefore only needs to be `Send`, not
//! `Sync`.

use std::sync::Arc;

use erly_erldist_tokio::AsyncAdapter;
use erly_etf::Term as EtfTerm;
use erly_pg_tokio::{PgClient, PgClientError};
use erly_symbols::{Atom as ErlAtom, Pid as ErlPid};

/// A shared, async-capable pg client scoped to one remote peer's pg server.
///
/// Clone cheaply (inner `Arc`); all clones share the same underlying
/// `PgClient` connection.
///
/// Generic over `A: AsyncAdapter` so tests can substitute
/// `MockAsyncAdapter` without a live peer. Production code uses
/// `PgScope<erly_erldist_tokio::DistConnection>`.
pub struct PgScope<A: AsyncAdapter + Send + 'static> {
    inner: Arc<PgClient<A>>,
}

impl<A: AsyncAdapter + Send + 'static> Clone for PgScope<A> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

/// Production alias: `PgScope` backed by the real tokio distribution connection.
pub type PgScopeProd = PgScope<erly_erldist_tokio::DistConnection>;

impl PgScope<erly_erldist_tokio::DistConnection> {
    /// Wrap an already-connected `PgClient`.
    pub fn new(client: PgClient<erly_erldist_tokio::DistConnection>) -> Self {
        Self {
            inner: Arc::new(client),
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
            inner: Arc::new(client),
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
        self.inner.which_groups(scope).await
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
        self.inner.get_members(scope, group).await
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
        self.inner.get_local_members(scope, group).await
    }
}
