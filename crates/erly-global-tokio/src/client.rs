//! `GlobalClient` connection type and async BIF wrappers.

use std::time::Duration;

use erly_erldist::{AsyncAdapter, HandshakeIdentity, PeerInfo};
use erly_etf::Term;
use erly_global::{
    encode_registered_names_call, encode_whereis_name_call, parse_registered_names_reply,
    parse_whereis_name_reply,
};
use erly_rpc::{LocalCaller, Rpc};
use erly_rpc_tokio::{AsyncClient, ShutdownResult};
use erly_symbols::{NodeName, Pid};

use crate::error::GlobalClientError;

/// An async connection to a remote BEAM node for querying `global` name
/// registrations.
///
/// Wraps `global:registered_names/0` and `global:whereis_name/1` via the
/// BEAM distribution protocol.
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
    /// ADR-0024 constructor for sharing an existing adapter across
    /// multiple BIF families or wiring a non-default transport (TLS,
    /// bespoke). Bypasses [`GlobalClient::connect`] when the consumer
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
}
