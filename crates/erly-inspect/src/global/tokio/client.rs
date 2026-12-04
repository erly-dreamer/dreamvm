//! `GlobalClient` connection type and async BIF wrappers.

use std::time::Duration;

use crate::deps::erly_erldist::{AsyncAdapter, HandshakeIdentity, PeerInfo};
use crate::deps::erly_rpc::{LocalCaller, Rpc, RpcCall};
use crate::deps::erly_rpc_tokio::{AsyncClient, ShutdownResult};
use crate::global::{
    DelLock, DelLockNodes, Disconnect, GlobalError, Info, LockId, LockRetries, ReRegisterName,
    RegisterName, RegisteredNames, SetLock, SetLockNodes, SetLockRetries, Sync, SyncNodes,
    UnregisterName, WhereisName,
};
use erly_etf::Term;
use erly_symbols::{NodeName, Pid};

use crate::global::tokio::error::GlobalClientError;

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
/// [`erly_dist::tokio::DistConnection`] adapter via [`GlobalClient::connect`].
pub struct GlobalClient<A: AsyncAdapter + Send + 'static>(
    AsyncClient<A, GlobalClientError>,
    PeerInfo,
);

impl GlobalClient<crate::deps::erly_erldist_tokio::DistConnection> {
    /// Connect to a remote BEAM node and prepare for `global` queries.
    ///
    /// Validates the local caller identity first, rejecting a zero
    /// creation before any network I/O, then performs the full EPMD
    /// lookup + dist handshake via [`erly_dist::tokio::connect`]. A local identity
    /// with a zero creation is rejected with
    /// [`GlobalClientError::ZeroCreation`] before any network I/O.
    pub async fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &crate::deps::erly_erldist_tokio::ConnectOptions,
    ) -> Result<Self, GlobalClientError> {
        let lc = LocalCaller::try_from(local).map_err(GlobalClientError::ZeroCreation)?;
        let conn = crate::deps::erly_erldist_tokio::connect(local, peer, cookie, options)
            .await
            .map_err(GlobalClientError::Connect)?;
        let peer_info = conn.peer().clone();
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
    /// a recording `dreamvm_test_support::otp_harness::mock_async::MockAsyncAdapter`.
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

    async fn execute<C>(&self, call: C) -> Result<C::Output, GlobalClientError>
    where
        C: RpcCall<Error = GlobalError>,
    {
        self.0.call(call).await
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
        self.execute(RegisteredNames).await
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
        self.execute(WhereisName { name }).await
    }

    // ----- register_name -----

    /// Call `global:register_name(Name, Pid)`.
    ///
    /// Returns `Ok(true)` (`yes`) when the name was registered, or
    /// `Ok(false)` (`no`) when the name is already in use or -- under
    /// OTP's default duplicate-PID policy -- `Pid` is already registered
    /// under a different name. Kernel's `global_multi_name_action = allow`
    /// opts out of that duplicate-PID rejection; the unused-name rule
    /// always holds. Uses OTP's default conflict-resolution fun
    /// internally; no fun crosses the RPC wire (see
    /// [`crate::global::encode_register_name_call`]).
    ///
    /// Reference: `lib/kernel/src/global.erl::register_name/2` spec,
    /// lines 399-402.
    pub async fn register_name(&self, name: Term, pid: Pid) -> Result<bool, GlobalClientError> {
        self.execute(RegisterName { name, pid }).await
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
        self.execute(UnregisterName { name }).await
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
        self.execute(ReRegisterName { name, pid }).await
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
    /// accordingly before calling this. That deadline bounds only the
    /// local reply wait: a worker already admitted by the peer's `rex`
    /// keeps retrying on the peer and may still acquire the lock after
    /// this call has returned an error.
    ///
    /// # Lock custody is worker-scoped
    ///
    /// The call travels through the peer's `rex` worker, and `global` records
    /// the lock against that worker's pid and monitors it
    /// (`global.erl::handle_call({set_lock, _}, {Pid, _}, ..)`). The worker
    /// exits right after returning the reply, and its `'DOWN'` removes the
    /// lock participation. `Ok(true)` is therefore a worker-scoped
    /// acknowledgement: the lock does not survive the RPC, and no Rust-side
    /// critical section is protected. To hold a lock across an operation, run
    /// the protected section on the peer (for example `global:trans/2`) or
    /// through a dedicated peer-side lock-owner process.
    /// Reference: `lib/kernel/src/global.erl::set_lock/1` spec,
    /// lines 580-582.
    pub async fn set_lock(&self, id: LockId) -> Result<bool, GlobalClientError> {
        self.execute(SetLock { id }).await
    }

    /// Call `global:set_lock(Id, Nodes)` (arity 2: explicit node set).
    ///
    /// Same blocking caveat and worker-scoped custody as
    /// [`set_lock`](Self::set_lock): `Retries` still defaults to
    /// `infinity` at this arity.
    ///
    /// Reference: `lib/kernel/src/global.erl::set_lock/2` spec,
    /// lines 588-591.
    pub async fn set_lock_nodes(
        &self,
        id: LockId,
        nodes: Vec<NodeName>,
    ) -> Result<bool, GlobalClientError> {
        self.execute(SetLockNodes { id, nodes }).await
    }

    /// Call `global:set_lock(Id, Nodes, Retries)`.
    ///
    /// `LockRetries::Finite(0)` makes one immediate attempt and can return
    /// `Ok(false)` when the resource is contested. Positive finite values
    /// permit bounded retries; [`LockRetries::Infinity`] can await until the
    /// configured RPC timeout when the lock remains contested. Same
    /// worker-scoped custody as [`set_lock`](Self::set_lock), and the same
    /// timeout caveat: the deadline bounds only the local reply wait, so
    /// a worker already admitted by the peer's `rex` keeps retrying on
    /// the peer and may still acquire the lock after this call has
    /// returned an error.
    ///
    /// Reference: `lib/kernel/src/global.erl::set_lock/3` spec and
    /// implementation, lines 626-648.
    pub async fn set_lock_retries(
        &self,
        id: LockId,
        nodes: Vec<NodeName>,
        retries: LockRetries,
    ) -> Result<bool, GlobalClientError> {
        self.execute(SetLockRetries { id, nodes, retries }).await
    }

    // ----- del_lock -----

    /// Call `global:del_lock(Id)` (arity 1: `Nodes` defaults to
    /// `[node() | nodes()]` on the peer).
    ///
    /// Always returns `Ok(())` on the `true` reply. That reply acknowledges
    /// call completion only: OTP's `del_lock` returns `true`
    /// unconditionally (`global.erl::del_lock/2` discards the multi-call
    /// results) and the peer's `global` server removes only the calling
    /// worker's participation, so it says nothing about a lock held by a
    /// different holder. Delete from the same peer owner that acquired the
    /// lock when release must be established.
    ///
    /// Reference: `lib/kernel/src/global.erl::del_lock/1` spec,
    /// lines 652-653.
    pub async fn del_lock(&self, id: LockId) -> Result<(), GlobalClientError> {
        self.execute(DelLock { id }).await
    }

    /// Call `global:del_lock(Id, Nodes)` (arity 2: explicit node set).
    ///
    /// Same acknowledgement semantics as [`del_lock`](Self::del_lock): the
    /// `true` reply acknowledges call completion only and says nothing
    /// about a lock held by a different holder. Delete from the same peer
    /// owner that acquired the lock when release must be established.
    ///
    /// Reference: `lib/kernel/src/global.erl::del_lock/2` spec,
    /// lines 658-660.
    pub async fn del_lock_nodes(
        &self,
        id: LockId,
        nodes: Vec<NodeName>,
    ) -> Result<(), GlobalClientError> {
        self.execute(DelLockNodes { id, nodes }).await
    }

    // ----- sync -----

    /// Synchronize the connected node's global name table with every
    /// currently connected node via `global:sync/0`.
    ///
    /// OTP returns `ok` after synchronization or `{error, Reason}` when
    /// its `global_groups` configuration is invalid.
    pub async fn sync(&self) -> Result<(), GlobalClientError> {
        self.execute(Sync).await
    }

    /// Synchronize the connected node's global name table with `nodes`
    /// via the undocumented `global:sync/1`.
    ///
    /// An empty vector is encoded as the empty Erlang list.
    pub async fn sync_nodes(&self, nodes: Vec<NodeName>) -> Result<(), GlobalClientError> {
        self.execute(SyncNodes { nodes }).await
    }

    /// Disconnect every node currently known to the peer's `global`
    /// name server via `global:disconnect/0`.
    ///
    /// Returns the nodes from which OTP attempted to disconnect.
    pub async fn disconnect(&self) -> Result<Vec<NodeName>, GlobalClientError> {
        self.execute(Disconnect).await
    }

    /// Return the undocumented internal state from `global:info/0`.
    ///
    /// OTP exposes its private `#state{}` record here. The result remains
    /// an opaque [`Term`] because that record is not a public contract.
    pub async fn info(&self) -> Result<Term, GlobalClientError> {
        self.execute(Info).await
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use crate::deps::erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole};
    use erly_symbols::NodeName;

    use super::*;

    /// A local identity with creation 0 is rejected with `ZeroCreation`
    /// before any transport setup: no EPMD lookup or handshake runs, so
    /// an unreachable peer cannot preempt the local-identity error.
    #[tokio::test]
    async fn connect_rejects_zero_creation_before_transport_setup() {
        let local = HandshakeIdentity::new(
            NodeName::parse("erly@127.0.0.1").expect("valid node name"),
            0,
            HandshakeRole::Initiator,
            DFlags::default(),
        );
        let peer = NodeName::parse("nosuchpeer@127.0.0.1").expect("valid node name");
        let result = GlobalClient::connect(
            &local,
            &peer,
            "cookie",
            &crate::deps::erly_erldist_tokio::ConnectOptions::default(),
        )
        .await;
        let Err(err) = result else {
            panic!("expected ZeroCreation before transport setup, got Ok");
        };
        assert!(
            matches!(err, GlobalClientError::ZeroCreation(_)),
            "expected ZeroCreation before transport setup, got {err:?}"
        );
    }
}
