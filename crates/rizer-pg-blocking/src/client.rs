//! `PgClient` connection type and BIF wrappers.

use std::time::Duration;

use rizer_erldist::HandshakeIdentity;
use rizer_erldist::PeerInfo;
use rizer_erldist_blocking::{Adapter, ConnectOptions, DistConnection};
use rizer_etf::Term;
use rizer_pg::{
    encode_get_local_members_call, encode_get_members_call, encode_which_groups_call,
    parse_get_local_members_reply, parse_get_members_reply, parse_which_groups_reply,
};
use rizer_rpc::Rpc;
use rizer_rpc_blocking::BlockingClient;
use rizer_symbols::{Atom, NodeName, Pid};

use crate::error::PgClientError;

/// A blocking connection to a remote BEAM node for querying `pg` process groups.
///
/// Wraps `pg:which_groups/1`, `pg:get_members/2`, and
/// `pg:get_local_members/2` via the BEAM distribution protocol.
///
/// A thin newtype over the shared [`BlockingClient`] (which owns the adapter,
/// the RPC correlation state machine, and the per-call timeout); this type
/// adds the typed `pg` query surface. Generic over the control-plane adapter
/// so tests can substitute a recording mock; production code uses the default
/// [`DistConnection`] adapter via [`PgClient::connect`].
pub struct PgClient<A: Adapter = DistConnection>(BlockingClient<A, PgClientError>);

impl PgClient<DistConnection> {
    /// Connect to a remote BEAM node and prepare for `pg` queries.
    ///
    /// Performs the full EPMD lookup + dist handshake via
    /// [`rizer_erldist_blocking::connect`], then synthesises the local
    /// caller identity for the RPC state machine.
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, PgClientError> {
        BlockingClient::connect(local, peer, cookie, options).map(Self)
    }
}

impl<A: Adapter> PgClient<A> {
    /// Build a `PgClient` from caller-supplied parts.
    ///
    /// Test-only entry point used to drive the lifecycle through a
    /// recording mock adapter; production code calls
    /// [`PgClient::connect`].
    #[doc(hidden)]
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self(BlockingClient::with_adapter(adapter, rpc, peer_info))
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
        self.0.peer()
    }

    /// Explicit close. Equivalent to letting `PgClient` drop;
    /// surfaced for symmetry with `rizer-erldist-blocking::DistConnection`.
    pub fn close(self) {
        self.0.close();
    }

    // ----- which_groups -----

    /// Query `pg:which_groups(Scope)`.
    ///
    /// Returns the list of non-empty group names currently known in the scope.
    /// Groups are arbitrary `Term` values per the OTP type definition
    /// (`group() :: term()`).
    ///
    /// **Unknown scope is asymmetric with [`get_members`](Self::get_members) /
    /// [`get_local_members`](Self::get_local_members).** `which_groups/1`
    /// (`pg.erl` lines 411-413) calls `ets:match` with **no `try`/`catch`**
    /// around it; an unknown scope therefore lets the ETS `badarg` escape,
    /// the rex worker exits, and the reply arrives as
    /// `{badrpc, {'EXIT', {badarg, _}}}`. This wrapper surfaces that as
    /// [`Err(PgClientError::BadRpc)`](PgClientError::BadRpc) (via
    /// `rpc.erl::execute_call/3` lines 306-323) -- it is **not** an
    /// empty-list reply. Contrast with `get_members/2`
    /// (lines 369-375) and `get_local_members/2` (lines 391-398), which
    /// both wrap their `ets:lookup_element` in `try`/`catch error:badarg -> []`
    /// and so return `[]` for an unknown scope. The asymmetry is in OTP
    /// itself, not in this client.
    ///
    /// Reference: `lib/kernel/src/pg.erl::which_groups/1` spec, lines 403-413.
    pub fn which_groups(&mut self, scope: Atom) -> Result<Vec<Term>, PgClientError> {
        let reply = self.0.run_rpc(encode_which_groups_call(scope))?;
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
    pub fn get_members(&mut self, scope: Atom, group: Term) -> Result<Vec<Pid>, PgClientError> {
        let reply = self.0.run_rpc(encode_get_members_call(scope, group))?;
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
    pub fn get_local_members(
        &mut self,
        scope: Atom,
        group: Term,
    ) -> Result<Vec<Pid>, PgClientError> {
        let reply = self
            .0
            .run_rpc(encode_get_local_members_call(scope, group))?;
        parse_get_local_members_reply(reply, "pg:get_local_members").map_err(Into::into)
    }
}
