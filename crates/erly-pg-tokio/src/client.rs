//! `PgClient` connection type and async BIF wrappers.

use std::time::Duration;

use erly_erldist::{AsyncAdapter, HandshakeIdentity, PeerInfo};
use erly_etf::Term;
use erly_pg::{
    LeaveOutcome, encode_get_local_members_call, encode_get_members_call, encode_join_call,
    encode_leave_call, encode_which_groups_call, parse_get_local_members_reply,
    parse_get_members_reply, parse_join_reply, parse_leave_reply, parse_which_groups_reply,
};
use erly_rpc::{LocalCaller, Rpc};
use erly_rpc_tokio::{AsyncClient, ShutdownResult};
use erly_symbols::{Atom, NodeName, Pid};

use crate::error::PgClientError;

/// An async connection to a remote BEAM node for `pg` process groups.
///
/// Wraps the query BIFs (`pg:which_groups/1`, `pg:get_members/2`,
/// `pg:get_local_members/2`) and the membership mutations (`pg:join/3`,
/// `pg:leave/3`) via the BEAM distribution protocol.
///
/// A thin newtype over [`AsyncClient`] (which owns the adapter task, the RPC
/// correlation state machine, and the per-call timeout); this type adds the
/// typed `pg` query surface. Generic over the control-plane adapter so tests
/// can substitute a recording mock; production code uses the default
/// [`erly_erldist_tokio::DistConnection`] adapter via [`PgClient::connect`].
pub struct PgClient<A: AsyncAdapter + Send + 'static>(AsyncClient<A, PgClientError>, PeerInfo);

impl PgClient<erly_erldist_tokio::DistConnection> {
    /// Connect to a remote BEAM node and prepare for `pg` queries.
    ///
    /// Performs the full EPMD lookup + dist handshake via
    /// [`erly_erldist_tokio::connect`], then synthesises the local
    /// caller identity for the RPC state machine.
    pub async fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &erly_erldist_tokio::ConnectOptions,
    ) -> Result<Self, PgClientError> {
        let conn = erly_erldist_tokio::connect(local, peer, cookie, options)
            .await
            .map_err(PgClientError::Connect)?;
        let peer_info = conn.peer().clone();
        let lc = LocalCaller::try_from(local).map_err(PgClientError::ZeroCreation)?;
        let rpc = Rpc::new(lc, false);
        let inner = AsyncClient::spawn(conn, rpc);
        Ok(Self(inner, peer_info))
    }
}

impl<A: AsyncAdapter + Send + 'static> PgClient<A> {
    /// Build a `PgClient` from caller-supplied parts.
    ///
    /// Constructor for sharing an existing adapter across
    /// multiple BIF families or wiring a non-default transport (TLS,
    /// bespoke). Bypasses [`PgClient::connect`] when the caller
    /// already holds an authenticated `(adapter, rpc, peer_info)`
    /// triple -- chain several client constructors on a single
    /// connection without re-running EPMD lookup + dist handshake.
    /// Also the entry point tests use to drive the lifecycle through
    /// a recording `erly_otp_harness::mock_async::MockAsyncAdapter`.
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

    // ----- which_groups -----

    /// Query `pg:which_groups(Scope)`.
    ///
    /// Returns the list of group names currently known in the scope. In
    /// single-node use those groups normally have members because OTP deletes
    /// empty local rows; in multi-node use, transient empty-membership rows can
    /// appear and are passed through.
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
        let reply = self.0.run_rpc(encode_which_groups_call(scope)).await?;
        parse_which_groups_reply(reply, "pg:which_groups").map_err(Into::into)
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
        let reply = self
            .0
            .run_rpc(encode_get_members_call(scope, group))
            .await?;
        parse_get_members_reply(reply, "pg:get_members").map_err(Into::into)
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
        let reply = self
            .0
            .run_rpc(encode_get_local_members_call(scope, group))
            .await?;
        parse_get_local_members_reply(reply, "pg:get_local_members").map_err(Into::into)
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
        let reply = self.0.run_rpc(encode_join_call(scope, group, pids)).await?;
        parse_join_reply(reply, "pg:join/3").map_err(Into::into)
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
        let reply = self
            .0
            .run_rpc(encode_leave_call(scope, group, pids))
            .await?;
        parse_leave_reply(reply, "pg:leave/3").map_err(Into::into)
    }
}
