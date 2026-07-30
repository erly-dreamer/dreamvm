//! `GlobalClient` connection type and BIF wrappers.

use std::time::Duration;

use erly_erldist::HandshakeIdentity;
use erly_erldist::PeerInfo;
use erly_erldist_blocking::{Adapter, ConnectOptions, DistConnection};
use erly_etf::Term;
use erly_global::{
    LockId, LockRetries, encode_del_lock_call, encode_del_lock_nodes_call, encode_disconnect_call,
    encode_info_call, encode_re_register_name_call, encode_register_name_call,
    encode_registered_names_call, encode_set_lock_call, encode_set_lock_nodes_call,
    encode_set_lock_retries_call, encode_sync_call, encode_sync_nodes_call,
    encode_unregister_name_call, encode_whereis_name_call, parse_del_lock_reply,
    parse_disconnect_reply, parse_info_reply, parse_re_register_name_reply,
    parse_register_name_reply, parse_registered_names_reply, parse_set_lock_reply,
    parse_sync_reply, parse_unregister_name_reply, parse_whereis_name_reply,
};
use erly_rpc::Rpc;
use erly_rpc_blocking::BlockingClient;
use erly_symbols::{NodeName, Pid};

use crate::error::GlobalClientError;

/// A live connection to a remote BEAM node for `global` name
/// registrations, locks, and cluster synchronization.
///
/// Wraps the query BIFs (`global:registered_names/0`,
/// `global:whereis_name/1`) and the mutation BIFs (`register_name/2`,
/// `unregister_name/1`, `re_register_name/2`, `set_lock/1,2,3`,
/// `del_lock/1,2`, `sync/0,1`, `disconnect/0`) via the BEAM
/// distribution protocol. The undocumented `info/0` diagnostic is also
/// available as an opaque [`Term`].
///
/// A thin newtype over the shared [`BlockingClient`] (which owns the adapter,
/// the RPC correlation state machine, and the per-call timeout); this type
/// adds the typed `global` query surface. Generic over the control-plane
/// adapter so tests can substitute a recording mock; production code uses the
/// default [`DistConnection`] adapter via [`GlobalClient::connect`].
pub struct GlobalClient<A: Adapter = DistConnection>(BlockingClient<A, GlobalClientError>);

impl GlobalClient<DistConnection> {
    /// Connect to a remote BEAM node and prepare for `global` queries.
    ///
    /// Performs the full EPMD lookup + dist handshake via
    /// [`erly_erldist_blocking::connect`], then synthesises the local
    /// caller identity for the RPC state machine.
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, GlobalClientError> {
        BlockingClient::connect(local, peer, cookie, options).map(Self)
    }
}

impl<A: Adapter> GlobalClient<A> {
    /// Build a `GlobalClient` from caller-supplied parts.
    ///
    /// Constructor for sharing an existing adapter across
    /// multiple BIF families or wiring a non-default transport (TLS,
    /// bespoke). Bypasses [`GlobalClient::connect`] when the
    /// caller already holds an authenticated `(adapter, rpc,
    /// peer_info)` triple. Use it to chain several client constructors
    /// on a single connection without re-running EPMD lookup + dist
    /// handshake. Also the entry point tests use to drive the lifecycle
    /// through a recording `erly_otp_harness::mock::MockAdapter`.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self(BlockingClient::with_adapter(adapter, rpc, peer_info))
    }

    /// The per-call RPC timeout (the round-trip deadline each query waits
    /// for a reply before returning [`GlobalClientError::RpcTimeout`]).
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

    /// Explicit close. Equivalent to letting `GlobalClient` drop;
    /// surfaced for symmetry with `erly-erldist-blocking::DistConnection`.
    pub fn close(self) {
        self.0.close();
    }

    // ----- registered_names -----

    /// Query `global:registered_names()`.
    ///
    /// Returns the globally-registered names visible in the connected node's
    /// local `global` replica. Names from a disconnected partition are not
    /// visible until OTP's `global` tables converge again. Names are arbitrary
    /// `Term` values per the OTP type definition (`Name :: term()`). Order is
    /// whatever OTP's ETS table-scan returns; sort at the call site if a stable
    /// ordering is needed.
    ///
    /// Reference: `lib/kernel/src/global.erl::registered_names/0` spec,
    /// lines 531-535.
    pub fn registered_names(&mut self) -> Result<Vec<Term>, GlobalClientError> {
        let reply = self.0.run_rpc(encode_registered_names_call())?;
        parse_registered_names_reply(reply, "global:registered_names").map_err(Into::into)
    }

    // ----- whereis_name -----

    /// Query `global:whereis_name(Name)`.
    ///
    /// Returns `Ok(Some(pid))` when the name is globally registered, or
    /// `Ok(None)` when it is not (`undefined` wire reply). Returns an error
    /// for unexpected reply shapes.
    ///
    /// `Name` is an arbitrary `term()` per OTP.
    ///
    /// Reference: `lib/kernel/src/global.erl::whereis_name/1` spec,
    /// lines 380-383.
    pub fn whereis_name(&mut self, name: Term) -> Result<Option<Pid>, GlobalClientError> {
        let reply = self.0.run_rpc(encode_whereis_name_call(name))?;
        parse_whereis_name_reply(reply, "global:whereis_name").map_err(Into::into)
    }

    // ----- register_name -----

    /// Call `global:register_name(Name, Pid)`.
    ///
    /// Returns `Ok(true)` (`yes`) when the name was registered, or
    /// `Ok(false)` (`no`) when the name or pid was already registered.
    /// Uses OTP's default conflict-resolution fun internally; no fun
    /// crosses the RPC wire (see [`erly_global::encode_register_name_call`]).
    ///
    /// Reference: `lib/kernel/src/global.erl::register_name/2` spec,
    /// lines 399-402.
    pub fn register_name(&mut self, name: Term, pid: Pid) -> Result<bool, GlobalClientError> {
        let reply = self.0.run_rpc(encode_register_name_call(name, pid))?;
        parse_register_name_reply(reply, "global:register_name").map_err(Into::into)
    }

    // ----- unregister_name -----

    /// Call `global:unregister_name(Name)`.
    ///
    /// Always returns `Ok(())` on the `ok` reply, whether or not `Name`
    /// was registered.
    ///
    /// Reference: `lib/kernel/src/global.erl::unregister_name/1` spec,
    /// lines 485-486.
    pub fn unregister_name(&mut self, name: Term) -> Result<(), GlobalClientError> {
        let reply = self.0.run_rpc(encode_unregister_name_call(name))?;
        parse_unregister_name_reply(reply, "global:unregister_name").map_err(Into::into)
    }

    // ----- re_register_name -----

    /// Call `global:re_register_name(Name, Pid)`.
    ///
    /// Atomically re-associates `Name` with `Pid`. Always returns
    /// `Ok(())` on the `yes` reply. Same default-resolver note as
    /// [`register_name`](Self::register_name).
    ///
    /// Reference: `lib/kernel/src/global.erl::re_register_name/2` spec,
    /// lines 503-506.
    pub fn re_register_name(&mut self, name: Term, pid: Pid) -> Result<(), GlobalClientError> {
        let reply = self.0.run_rpc(encode_re_register_name_call(name, pid))?;
        parse_re_register_name_reply(reply, "global:re_register_name").map_err(Into::into)
    }

    // ----- set_lock -----

    /// Call `global:set_lock(Id)` (arity 1: `Nodes` defaults to
    /// `[node() | nodes()]` on the peer).
    ///
    /// **Blocks until the lock is acquired or the peer node goes down.**
    /// This arity defaults `Retries` to `infinity`
    /// (`global.erl::set_lock/1` lines 580-582), so `Ok(false)` is not
    /// reachable in practice; a contested lock instead surfaces as
    /// [`GlobalClientError::RpcTimeout`] once the client's per-call
    /// timeout elapses. Size [`set_rpc_timeout`](Self::set_rpc_timeout)
    /// accordingly before calling this.
    ///
    /// Reference: `lib/kernel/src/global.erl::set_lock/1` spec,
    /// lines 580-582.
    pub fn set_lock(&mut self, id: LockId) -> Result<bool, GlobalClientError> {
        let reply = self.0.run_rpc(encode_set_lock_call(id))?;
        parse_set_lock_reply(reply, "global:set_lock/1").map_err(Into::into)
    }

    /// Call `global:set_lock(Id, Nodes)` (arity 2: explicit node set).
    ///
    /// Same blocking caveat as [`set_lock`](Self::set_lock): `Retries`
    /// still defaults to `infinity` at this arity.
    ///
    /// Reference: `lib/kernel/src/global.erl::set_lock/2` spec,
    /// lines 588-591.
    pub fn set_lock_nodes(
        &mut self,
        id: LockId,
        nodes: Vec<NodeName>,
    ) -> Result<bool, GlobalClientError> {
        let reply = self.0.run_rpc(encode_set_lock_nodes_call(id, nodes))?;
        parse_set_lock_reply(reply, "global:set_lock/2").map_err(Into::into)
    }

    /// Call `global:set_lock(Id, Nodes, Retries)`.
    ///
    /// [`LockRetries::Finite(0)`] makes one immediate attempt and can return
    /// `Ok(false)` when the resource is contested. Positive finite values
    /// permit bounded retries; [`LockRetries::Infinity`] can block until the
    /// configured RPC timeout when the lock remains contested.
    ///
    /// Reference: `lib/kernel/src/global.erl::set_lock/3` spec and
    /// implementation, lines 626-648.
    pub fn set_lock_retries(
        &mut self,
        id: LockId,
        nodes: Vec<NodeName>,
        retries: LockRetries,
    ) -> Result<bool, GlobalClientError> {
        let reply = self
            .0
            .run_rpc(encode_set_lock_retries_call(id, nodes, retries))?;
        parse_set_lock_reply(reply, "global:set_lock/3").map_err(Into::into)
    }

    // ----- del_lock -----

    /// Call `global:del_lock(Id)` (arity 1: `Nodes` defaults to
    /// `[node() | nodes()]` on the peer).
    ///
    /// Always returns `Ok(())` on the `true` reply.
    ///
    /// Reference: `lib/kernel/src/global.erl::del_lock/1` spec,
    /// lines 652-653.
    pub fn del_lock(&mut self, id: LockId) -> Result<(), GlobalClientError> {
        let reply = self.0.run_rpc(encode_del_lock_call(id))?;
        parse_del_lock_reply(reply, "global:del_lock/1").map_err(Into::into)
    }

    /// Call `global:del_lock(Id, Nodes)` (arity 2: explicit node set).
    ///
    /// Reference: `lib/kernel/src/global.erl::del_lock/2` spec,
    /// lines 658-660.
    pub fn del_lock_nodes(
        &mut self,
        id: LockId,
        nodes: Vec<NodeName>,
    ) -> Result<(), GlobalClientError> {
        let reply = self.0.run_rpc(encode_del_lock_nodes_call(id, nodes))?;
        parse_del_lock_reply(reply, "global:del_lock/2").map_err(Into::into)
    }

    // ----- sync -----

    /// Synchronize the connected node's global name table with every
    /// currently connected node via `global:sync/0`.
    ///
    /// OTP returns `ok` after synchronization or `{error, Reason}` when
    /// its `global_groups` configuration is invalid.
    pub fn sync(&mut self) -> Result<(), GlobalClientError> {
        let reply = self.0.run_rpc(encode_sync_call())?;
        parse_sync_reply(reply, "global:sync/0").map_err(Into::into)
    }

    /// Synchronize the connected node's global name table with `nodes`
    /// via the undocumented `global:sync/1`.
    ///
    /// An empty vector is encoded as the empty Erlang list.
    pub fn sync_nodes(&mut self, nodes: Vec<NodeName>) -> Result<(), GlobalClientError> {
        let reply = self.0.run_rpc(encode_sync_nodes_call(nodes))?;
        parse_sync_reply(reply, "global:sync/1").map_err(Into::into)
    }

    /// Disconnect every node currently known to the peer's `global`
    /// name server via `global:disconnect/0`.
    ///
    /// Returns the nodes from which OTP attempted to disconnect.
    pub fn disconnect(&mut self) -> Result<Vec<NodeName>, GlobalClientError> {
        let reply = self.0.run_rpc(encode_disconnect_call())?;
        parse_disconnect_reply(reply, "global:disconnect/0").map_err(Into::into)
    }

    /// Return the undocumented internal state from `global:info/0`.
    ///
    /// OTP exposes its private `#state{}` record here. The result remains
    /// an opaque [`Term`] because that record is not a public contract.
    pub fn info(&mut self) -> Result<Term, GlobalClientError> {
        let reply = self.0.run_rpc(encode_info_call())?;
        parse_info_reply(reply, "global:info/0").map_err(Into::into)
    }
}
