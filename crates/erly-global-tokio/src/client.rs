//! `GlobalClient` connection type and async BIF wrappers.

use std::time::Duration;

use erly_erldist::{AsyncAdapter, HandshakeIdentity, PeerInfo};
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
use erly_rpc::{LocalCaller, Rpc};
use erly_rpc_tokio::{AsyncClient, ShutdownResult};
use erly_symbols::{NodeName, Pid};

use crate::error::GlobalClientError;

/// An async connection to a remote BEAM node for `global` name
/// registrations, locks, and cluster synchronization.
///
/// Wraps the query BIFs (`global:registered_names/0`,
/// `global:whereis_name/1`) and the mutation BIFs (`register_name/2`,
/// `unregister_name/1`, `re_register_name/2`, `set_lock/1,2,3`,
/// `del_lock/1,2`, `sync/0,1`, `disconnect/0`) via the BEAM
/// distribution protocol. The undocumented `info/0` diagnostic is also
/// available as an opaque [`Term`].
///
/// A thin newtype over [`AsyncClient`] (which owns the adapter task, the RPC
/// correlation state machine, and the per-call timeout); this type adds the
/// typed `global` query surface. Generic over the control-plane adapter so
/// tests can substitute a recording mock; production code uses the default
/// [`erly_erldist_tokio::DistConnection`] adapter via [`GlobalClient::connect`].
pub struct GlobalClient<A: AsyncAdapter + Send + 'static>(
    AsyncClient<A, GlobalClientError>,
    PeerInfo,
);

impl GlobalClient<erly_erldist_tokio::DistConnection> {
    /// Connect to a remote BEAM node and prepare for `global` queries.
    ///
    /// Performs the full EPMD lookup + dist handshake via
    /// [`erly_erldist_tokio::connect`], then synthesises the local
    /// caller identity for the RPC state machine.
    pub async fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &erly_erldist_tokio::ConnectOptions,
    ) -> Result<Self, GlobalClientError> {
        let conn = erly_erldist_tokio::connect(local, peer, cookie, options)
            .await
            .map_err(GlobalClientError::Connect)?;
        let peer_info = conn.peer().clone();
        let lc = LocalCaller::try_from(local).map_err(GlobalClientError::ZeroCreation)?;
        let rpc = Rpc::new(lc, false);
        let inner = AsyncClient::spawn(conn, rpc);
        Ok(Self(inner, peer_info))
    }
}

impl<A: AsyncAdapter + Send + 'static> GlobalClient<A> {
    /// Build a `GlobalClient` from caller-supplied parts.
    ///
    /// Constructor for sharing an existing adapter across
    /// multiple BIF families or wiring a non-default transport (TLS,
    /// bespoke). Bypasses [`GlobalClient::connect`] when the caller
    /// already holds an authenticated `(adapter, rpc, peer_info)`
    /// triple -- chain several client constructors on a single
    /// connection without re-running EPMD lookup + dist handshake.
    /// Also the entry point tests use to drive the lifecycle through
    /// a recording `erly_otp_harness::mock_async::MockAsyncAdapter`.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self(AsyncClient::spawn(adapter, rpc), peer_info)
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

    // ----- registered_names -----

    /// Query `global:registered_names()`.
    ///
    /// Returns the list of all globally-registered names in the cluster.
    /// Names are arbitrary `Term` values per the OTP type definition
    /// (`Name :: term()`). Order is whatever OTP's ETS table-scan returns;
    /// sort at the call site if a stable ordering is needed.
    ///
    /// Reference: `lib/kernel/src/global.erl::registered_names/0` spec,
    /// lines 531-535.
    pub async fn registered_names(&self) -> Result<Vec<Term>, GlobalClientError> {
        let reply = self.0.run_rpc(encode_registered_names_call()).await?;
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
    pub async fn whereis_name(&self, name: Term) -> Result<Option<Pid>, GlobalClientError> {
        let reply = self.0.run_rpc(encode_whereis_name_call(name)).await?;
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
    pub async fn register_name(&self, name: Term, pid: Pid) -> Result<bool, GlobalClientError> {
        let reply = self.0.run_rpc(encode_register_name_call(name, pid)).await?;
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
    pub async fn unregister_name(&self, name: Term) -> Result<(), GlobalClientError> {
        let reply = self.0.run_rpc(encode_unregister_name_call(name)).await?;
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
    pub async fn re_register_name(&self, name: Term, pid: Pid) -> Result<(), GlobalClientError> {
        let reply = self
            .0
            .run_rpc(encode_re_register_name_call(name, pid))
            .await?;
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
    pub async fn set_lock(&self, id: LockId) -> Result<bool, GlobalClientError> {
        let reply = self.0.run_rpc(encode_set_lock_call(id)).await?;
        parse_set_lock_reply(reply, "global:set_lock/1").map_err(Into::into)
    }

    /// Call `global:set_lock(Id, Nodes)` (arity 2: explicit node set).
    ///
    /// Same blocking caveat as [`set_lock`](Self::set_lock): `Retries`
    /// still defaults to `infinity` at this arity.
    ///
    /// Reference: `lib/kernel/src/global.erl::set_lock/2` spec,
    /// lines 588-591.
    pub async fn set_lock_nodes(
        &self,
        id: LockId,
        nodes: Vec<NodeName>,
    ) -> Result<bool, GlobalClientError> {
        let reply = self
            .0
            .run_rpc(encode_set_lock_nodes_call(id, nodes))
            .await?;
        parse_set_lock_reply(reply, "global:set_lock/2").map_err(Into::into)
    }

    /// Call `global:set_lock(Id, Nodes, Retries)`.
    ///
    /// [`LockRetries::Finite(0)`] makes one immediate attempt and can return
    /// `Ok(false)` when the resource is contested. Positive finite values
    /// permit bounded retries; [`LockRetries::Infinity`] can await until the
    /// configured RPC timeout when the lock remains contested.
    ///
    /// Reference: `lib/kernel/src/global.erl::set_lock/3` spec and
    /// implementation, lines 626-648.
    pub async fn set_lock_retries(
        &self,
        id: LockId,
        nodes: Vec<NodeName>,
        retries: LockRetries,
    ) -> Result<bool, GlobalClientError> {
        let reply = self
            .0
            .run_rpc(encode_set_lock_retries_call(id, nodes, retries))
            .await?;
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
    pub async fn del_lock(&self, id: LockId) -> Result<(), GlobalClientError> {
        let reply = self.0.run_rpc(encode_del_lock_call(id)).await?;
        parse_del_lock_reply(reply, "global:del_lock/1").map_err(Into::into)
    }

    /// Call `global:del_lock(Id, Nodes)` (arity 2: explicit node set).
    ///
    /// Reference: `lib/kernel/src/global.erl::del_lock/2` spec,
    /// lines 658-660.
    pub async fn del_lock_nodes(
        &self,
        id: LockId,
        nodes: Vec<NodeName>,
    ) -> Result<(), GlobalClientError> {
        let reply = self
            .0
            .run_rpc(encode_del_lock_nodes_call(id, nodes))
            .await?;
        parse_del_lock_reply(reply, "global:del_lock/2").map_err(Into::into)
    }

    // ----- sync -----

    /// Synchronize the connected node's global name table with every
    /// currently connected node via `global:sync/0`.
    ///
    /// OTP returns `ok` after synchronization or `{error, Reason}` when
    /// its `global_groups` configuration is invalid.
    pub async fn sync(&self) -> Result<(), GlobalClientError> {
        let reply = self.0.run_rpc(encode_sync_call()).await?;
        parse_sync_reply(reply, "global:sync/0").map_err(Into::into)
    }

    /// Synchronize the connected node's global name table with `nodes`
    /// via the undocumented `global:sync/1`.
    ///
    /// An empty vector is encoded as the empty Erlang list.
    pub async fn sync_nodes(&self, nodes: Vec<NodeName>) -> Result<(), GlobalClientError> {
        let reply = self.0.run_rpc(encode_sync_nodes_call(nodes)).await?;
        parse_sync_reply(reply, "global:sync/1").map_err(Into::into)
    }

    /// Disconnect every node currently known to the peer's `global`
    /// name server via `global:disconnect/0`.
    ///
    /// Returns the nodes from which OTP attempted to disconnect.
    pub async fn disconnect(&self) -> Result<Vec<NodeName>, GlobalClientError> {
        let reply = self.0.run_rpc(encode_disconnect_call()).await?;
        parse_disconnect_reply(reply, "global:disconnect/0").map_err(Into::into)
    }

    /// Return the undocumented internal state from `global:info/0`.
    ///
    /// OTP exposes its private `#state{}` record here. The result remains
    /// an opaque [`Term`] because that record is not a public contract.
    pub async fn info(&self) -> Result<Term, GlobalClientError> {
        let reply = self.0.run_rpc(encode_info_call()).await?;
        parse_info_reply(reply, "global:info/0").map_err(Into::into)
    }
}
