//! `PgClient` connection type and async RPC wrappers.

use std::time::Duration;

use crate::deps::erly_erldist::{AsyncAdapter, HandshakeIdentity, PeerInfo};
use crate::deps::erly_rpc::{LocalCaller, Rpc, RpcCall};
use crate::deps::erly_rpc_tokio::{AsyncClient, ShutdownResult};
use crate::pg::{GetLocalMembers, GetMembers, Join, Leave, LeaveOutcome, PgError, WhichGroups};
use erly_etf::Term;
use erly_symbols::{Atom, NodeName, Pid};

use crate::pg::tokio::error::PgClientError;

/// An async connection to a remote BEAM node for `pg` process groups.
///
/// Wraps the query functions (`pg:which_groups/1`, `pg:get_members/2`,
/// `pg:get_local_members/2`) and the membership mutations (`pg:join/3`,
/// `pg:leave/3`) via the BEAM distribution protocol.
///
/// A thin newtype over [`AsyncClient`] (which owns the adapter task, the RPC
/// correlation state machine, and the per-call timeout); this type adds the
/// typed `pg` query surface. Generic over the control-plane adapter so tests
/// can substitute a recording mock; production code uses the default
/// [`erly_dist::tokio::DistConnection`] adapter via [`PgClient::connect`].
pub struct PgClient<A: AsyncAdapter + Send + 'static>(AsyncClient<A, PgClientError>, PeerInfo);

impl PgClient<crate::deps::erly_erldist_tokio::DistConnection> {
    /// Connect to a remote BEAM node and prepare for `pg` queries.
    ///
    /// Validates the local caller identity first, rejecting a zero
    /// creation before any network I/O, then performs the full EPMD
    /// lookup + dist handshake via [`erly_dist::tokio::connect`].
    pub async fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &crate::deps::erly_erldist_tokio::ConnectOptions,
    ) -> Result<Self, PgClientError> {
        // Validate the local caller identity before any network I/O so a
        // zero-creation identity fails typed and local, matching the other
        // tokio clients in this crate.
        let lc = LocalCaller::try_from(local).map_err(PgClientError::ZeroCreation)?;
        let conn = crate::deps::erly_erldist_tokio::connect(local, peer, cookie, options)
            .await
            .map_err(PgClientError::Connect)?;
        let peer_info = conn.peer().clone();
        let rpc = Rpc::new(lc, false);
        let inner = AsyncClient::spawn(conn, rpc);
        Ok(Self(inner, peer_info))
    }
}

impl<A: AsyncAdapter + Send + 'static> PgClient<A> {
    /// Build a `PgClient` from caller-supplied parts.
    ///
    /// Takes ownership of one already-authenticated
    /// `(adapter, rpc, peer_info)` triple to wire a non-default
    /// transport (TLS, bespoke) without re-running EPMD lookup + dist
    /// handshake. `peer_info` from the `connect` route is the
    /// handshake-validated remote identity; here it is caller-supplied
    /// and stored as-is. Also the entry point tests use to drive the
    /// lifecycle through a recording
    /// `dreamvm_test_support::otp_harness::mock_async::MockAsyncAdapter`.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self(AsyncClient::spawn(adapter, rpc), peer_info)
    }

    /// The per-call RPC timeout (the round-trip deadline each query waits
    /// for a reply before returning [`PgClientError::RpcTimeout`]).
    /// Defaults to 5s.
    pub fn rpc_timeout(&self) -> Duration {
        self.0.rpc_timeout()
    }

    /// Set the per-call RPC timeout. Tool builders tune this to their
    /// deployment: a short timeout for interactive use, a longer one for
    /// slow operations. Applies to every subsequent query on this client.
    pub fn set_rpc_timeout(&mut self, timeout: Duration) {
        self.0.set_rpc_timeout(timeout);
    }

    /// The validated identity of the remote peer.
    pub fn peer(&self) -> &PeerInfo {
        &self.1
    }

    /// Graceful shutdown of the async driver task.
    ///
    /// Returns [`ShutdownResult`] so callers can observe whether the driver
    /// task exited cleanly (`clean: true`) or panicked (`clean: false`).
    /// Callers who do not care can use `let _ = client.close().await`.
    pub async fn close(self) -> ShutdownResult {
        self.0.shutdown().await
    }

    async fn execute<C>(&self, call: C) -> Result<C::Output, PgClientError>
    where
        C: RpcCall<Error = PgError>,
    {
        self.0.call(call).await
    }

    // ----- which_groups -----

    /// Query `pg:which_groups(Scope)`.
    ///
    /// Returns the list of group names currently known in the scope. A
    /// join with an empty pid list can expose an empty-membership group
    /// even on a single node, and such rows are passed through.
    /// Groups are arbitrary `Term` values per the OTP type definition
    /// (`group() :: term()`).
    ///
    /// **Unknown scope is asymmetric with [`get_members`](Self::get_members) /
    /// [`get_local_members`](Self::get_local_members).** `which_groups/1`
    /// (`pg.erl` lines 411-413) calls `ets:match` with **no `try`/`catch`**
    /// around it; an unknown scope therefore lets the ETS `badarg` escape and
    /// surfaces as `{badrpc, {'EXIT', {badarg, _}}}` ->
    /// [`PgClientError::BadRpc`]. Contrast with `get_members/2` and
    /// `get_local_members/2`, which catch `error:badarg` and return `[]`.
    ///
    /// Reference: `lib/kernel/src/pg.erl::which_groups/1` spec at line 411
    /// and implementation at lines 412-413.
    pub async fn which_groups(&self, scope: Atom) -> Result<Vec<Term>, PgClientError> {
        self.execute(WhichGroups { scope }).await
    }

    // ----- get_members -----

    /// Query `pg:get_members(Scope, Group)`.
    ///
    /// Returns all pids across the cluster that are members of the group.
    /// Returns `Ok(vec![])` for unknown groups or when the scope table does
    /// not exist (OTP returns `[]` in both cases).
    ///
    /// `Group` is an arbitrary `term()` per OTP.
    ///
    /// Reference: `lib/kernel/src/pg.erl::get_members/2` spec, lines 357-375.
    pub async fn get_members(&self, scope: Atom, group: Term) -> Result<Vec<Pid>, PgClientError> {
        self.execute(GetMembers { scope, group }).await
    }

    // ----- get_local_members -----

    /// Query `pg:get_local_members(Scope, Group)`.
    ///
    /// Returns pids on the peer node only that are members of the group.
    /// Returns `Ok(vec![])` for unknown groups or when the scope table does
    /// not exist.
    ///
    /// `Group` is an arbitrary `term()` per OTP.
    ///
    /// Reference: `lib/kernel/src/pg.erl::get_local_members/2` spec, lines 380-398.
    pub async fn get_local_members(
        &self,
        scope: Atom,
        group: Term,
    ) -> Result<Vec<Pid>, PgClientError> {
        self.execute(GetLocalMembers { scope, group }).await
    }

    // ----- join -----

    /// Call `pg:join(Scope, Group, Pids)`.
    ///
    /// Adds each pid in `pids` to the group. Returns `Ok(())` on the `ok`
    /// reply. The iterator consumes owned pids directly into the request; a
    /// single pid can use `std::iter::once(pid)`.
    ///
    /// **The pids must be local to the peer node** (OTP's `ensure_local`);
    /// a non-local pid surfaces as [`PgClientError::BadRpc`] carrying a
    /// `{nolocal, _}` reason. Callers typically pass a pid obtained from the
    /// peer itself (e.g. from [`get_members`](Self::get_members)).
    ///
    /// Reference: `lib/kernel/src/pg.erl::join/3` spec, lines 235-238.
    pub async fn join<I>(&self, scope: Atom, group: Term, pids: I) -> Result<(), PgClientError>
    where
        I: IntoIterator<Item = Pid>,
    {
        self.execute(Join { scope, group, pids }).await
    }

    // ----- leave -----

    /// Call `pg:leave(Scope, Group, Pids)`.
    ///
    /// Removes each pid in `pids` from the group. Returns
    /// [`LeaveOutcome::Left`] when at least one pid was a member, or
    /// [`LeaveOutcome::NotJoined`] when none of them were. Both are success
    /// outcomes. The iterator consumes owned pids directly into the request.
    ///
    /// **The pids must be local to the peer node** (OTP's `ensure_local`),
    /// same as [`join`](Self::join).
    ///
    /// Reference: `lib/kernel/src/pg.erl::leave/3` spec, lines 258-267.
    pub async fn leave<I>(
        &self,
        scope: Atom,
        group: Term,
        pids: I,
    ) -> Result<LeaveOutcome, PgClientError>
    where
        I: IntoIterator<Item = Pid>,
    {
        self.execute(Leave { scope, group, pids }).await
    }
}
