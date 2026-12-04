//! `SystemInfoTokioClient` connection type and async BIF wrappers.

use std::time::Duration;

use crate::deps::erly_erldist::{AsyncAdapter, HandshakeIdentity, PeerInfo};
use crate::deps::erly_rpc::{LocalCaller, Rpc};
use crate::deps::erly_rpc_tokio::{AsyncClient, ShutdownResult};
use crate::system_info::{
    MemorySnapshot, MemoryType, NodeFilter, NodeInfo, NodesInfoOptions, StatisticsKey,
    StatisticsValue, SystemFlag, SystemFlagPrevious, SystemInfo, SystemInfoKey, SystemInfoValue,
    apply_system_info_value, encode_memory_call, encode_memory_one_call, encode_nodes_call,
    encode_nodes_filtered_call, encode_nodes_with_info_call, encode_statistics_call,
    encode_system_flag_call, encode_system_info_call, parse_memory_one_reply, parse_memory_reply,
    parse_nodes_reply, parse_nodes_with_info_reply, parse_statistics_reply,
    parse_system_flag_reply, parse_system_info_reply,
};
use erly_symbols::NodeName;

use crate::system_info::tokio::error::SystemInfoTokioClientError;

/// An async connection to a remote BEAM node for querying VM-wide information.
///
/// Wraps `erlang:system_info/1`, `erlang:system_flag/2`,
/// `erlang:statistics/1`, `erlang:memory/0,1`, and `erlang:nodes/0,1,2`
/// via the BEAM distribution protocol.
///
/// A thin newtype over [`AsyncClient`] (which owns the adapter task, the RPC
/// correlation state machine, and the per-call timeout); this type adds the
/// typed system-info query surface. Generic over the control-plane adapter
/// so tests can substitute a recording mock; production code uses the default
/// [`erly_dist::tokio::DistConnection`] adapter via
/// [`SystemInfoTokioClient::connect`].
pub struct SystemInfoTokioClient<A: AsyncAdapter + Send + 'static>(
    AsyncClient<A, SystemInfoTokioClientError>,
    PeerInfo,
);

impl SystemInfoTokioClient<crate::deps::erly_erldist_tokio::DistConnection> {
    /// Connect to a remote BEAM node and prepare for system-info queries.
    ///
    /// Performs the full EPMD lookup + dist handshake via
    /// [`erly_dist::tokio::connect`], then synthesises the local
    /// caller identity for the RPC state machine. A zero creation is
    /// rejected before any network I/O.
    pub async fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &crate::deps::erly_erldist_tokio::ConnectOptions,
    ) -> Result<Self, SystemInfoTokioClientError> {
        let lc = LocalCaller::try_from(local).map_err(SystemInfoTokioClientError::ZeroCreation)?;
        let conn = crate::deps::erly_erldist_tokio::connect(local, peer, cookie, options)
            .await
            .map_err(SystemInfoTokioClientError::Connect)?;
        let peer_info = conn.peer().clone();
        let rpc = Rpc::new(lc, false);
        let inner = AsyncClient::spawn(conn, rpc);
        Ok(Self(inner, peer_info))
    }
}

impl<A: AsyncAdapter + Send + 'static> SystemInfoTokioClient<A> {
    /// Build a `SystemInfoTokioClient` from caller-supplied parts.
    ///
    /// Constructor for sharing an existing adapter across multiple BIF
    /// families or wiring a non-default transport (TLS, bespoke).
    /// Bypasses [`SystemInfoTokioClient::connect`] when the caller
    /// already holds an authenticated `(adapter, rpc, peer_info)`
    /// triple, chaining several client constructors on a single
    /// connection without re-running EPMD lookup + dist handshake.
    /// Also the entry point tests use to drive the lifecycle through
    /// a recording `dreamvm_test_support::otp_harness::mock_async::MockAsyncAdapter`.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self(AsyncClient::spawn(adapter, rpc), peer_info)
    }

    /// The per-call RPC timeout (the round-trip deadline each query waits
    /// for a reply before returning [`SystemInfoTokioClientError::RpcTimeout`]).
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

    // ----- system_info -----

    /// Query `erlang:system_info(Key)` for a single key.
    ///
    /// Each key requires one round trip; the BIF takes a single atom per call.
    ///
    /// Reference: `erts/preloaded/src/erlang.erl::system_info/1`, lines 10409-10510.
    pub async fn system_info(
        &self,
        key: SystemInfoKey,
    ) -> Result<SystemInfoValue, SystemInfoTokioClientError> {
        let reply = self.0.run_rpc(encode_system_info_call(key.clone())).await?;
        parse_system_info_reply(reply, key, "erlang:system_info").map_err(Into::into)
    }

    /// Query `erlang:system_info/1` for multiple keys, assembling a [`SystemInfo`].
    ///
    /// **N round trips**: the BIF takes one key per call; this wrapper loops
    /// on the local side. A single decode error short-circuits and returns
    /// immediately; the connection remains usable.
    ///
    /// Keys with no aggregate projection -- opaque-term keys such as
    /// `cpu_topology`, and the parameterized `{wordsize, internal |
    /// external}` variants -- are rejected with
    /// [`SystemInfoTokioClientError::NoAggregateProjection`] once their
    /// reply decodes: this wrapper would otherwise discard the decoded
    /// value. Fetch those keys with `system_info(key)` directly.
    ///
    /// Reference: `erts/preloaded/src/erlang.erl::system_info/1`, lines 10409-10510.
    pub async fn system_info_many(
        &self,
        keys: &[SystemInfoKey],
    ) -> Result<SystemInfo, SystemInfoTokioClientError> {
        let mut info = SystemInfo::default();
        for key in keys {
            let val = self.system_info(key.clone()).await?;
            let before = info.clone();
            apply_system_info_value(&mut info, key, val);
            if info == before {
                return Err(SystemInfoTokioClientError::NoAggregateProjection { key: key.clone() });
            }
        }
        Ok(info)
    }

    // ----- statistics -----

    /// Query `erlang:statistics(Key)` for a single key.
    ///
    /// Reference: `erts/preloaded/src/erlang.erl::statistics/1`, lines 9372-9432.
    pub async fn statistics(
        &self,
        key: StatisticsKey,
    ) -> Result<StatisticsValue, SystemInfoTokioClientError> {
        let reply = self.0.run_rpc(encode_statistics_call(key)).await?;
        parse_statistics_reply(reply, key, "erlang:statistics").map_err(Into::into)
    }

    // ----- memory -----

    /// Query `erlang:memory()` -- full snapshot of all memory categories.
    ///
    /// Returns a [`MemorySnapshot`] with `Option<u64>` per category.
    /// Unknown categories from newer OTP releases are silently ignored.
    ///
    /// Reference: `erts/preloaded/src/erlang.erl::memory/0`, lines 13018-13035.
    pub async fn memory(&self) -> Result<MemorySnapshot, SystemInfoTokioClientError> {
        let reply = self.0.run_rpc(encode_memory_call()).await?;
        parse_memory_reply(reply, "erlang:memory").map_err(Into::into)
    }

    /// Query `erlang:memory(Type)` for a single memory category.
    ///
    /// Returns a `u64` byte count for the requested type.
    ///
    /// Reference: `erts/preloaded/src/erlang.erl::memory/1`, lines 13062-13099.
    pub async fn memory_one(&self, ty: MemoryType) -> Result<u64, SystemInfoTokioClientError> {
        let reply = self.0.run_rpc(encode_memory_one_call(ty)).await?;
        parse_memory_one_reply(reply, ty, "erlang:memory").map_err(Into::into)
    }

    // ----- nodes -----

    /// Query `erlang:nodes()` -- visible connected nodes.
    ///
    /// Reference: `erts/preloaded/src/erlang.erl::nodes/0`, lines 11530-11639.
    pub async fn nodes(&self) -> Result<Vec<NodeName>, SystemInfoTokioClientError> {
        let reply = self.0.run_rpc(encode_nodes_call()).await?;
        parse_nodes_reply(reply, "erlang:nodes").map_err(Into::into)
    }

    /// Query `erlang:nodes(Filter)` -- filtered node list.
    ///
    /// Reference: `erts/preloaded/src/erlang.erl::nodes/1`, lines 11530-11639.
    pub async fn nodes_filtered(
        &self,
        filter: NodeFilter,
    ) -> Result<Vec<NodeName>, SystemInfoTokioClientError> {
        let envelope =
            encode_nodes_filtered_call(&filter).map_err(SystemInfoTokioClientError::from)?;
        let reply = self.0.run_rpc(envelope).await?;
        parse_nodes_reply(reply, "erlang:nodes").map_err(Into::into)
    }

    /// Query `erlang:nodes(Filters, Options)` -- filtered node list with per-node info.
    ///
    /// Reference: `erts/preloaded/src/erlang.erl::nodes/2`, lines 11625-11639.
    pub async fn nodes_with_info(
        &self,
        filter: NodeFilter,
        opts: NodesInfoOptions,
    ) -> Result<Vec<NodeInfo>, SystemInfoTokioClientError> {
        let envelope = encode_nodes_with_info_call(&filter, &opts)
            .map_err(SystemInfoTokioClientError::from)?;
        let reply = self.0.run_rpc(envelope).await?;
        parse_nodes_with_info_reply(reply, &filter, &opts, "erlang:nodes").map_err(Into::into)
    }

    // ----- system_flag -----

    /// Set a VM-wide flag and return its previous value.
    ///
    /// Only the typed [`SystemFlag`] variants are exposed. The BIF
    /// returns the previous flag value directly (not wrapped in
    /// `{ok, ...}`).
    ///
    /// The flag operation runs inside the transient worker process the
    /// peer's `rpc` machinery spawns for the call (`rpc.erl`
    /// `do_call`), not inside a caller-owned process. That worker exits
    /// right after replying, so flags whose semantics are tied to the
    /// calling process are scoped to the call: a
    /// [`SystemFlag::MultiScheduling`] block is released and
    /// `SystemFlag::SchedulerWallTime` accounting stops when the worker
    /// dies. Keep a long-lived peer-side owner process for flags that
    /// must outlive the call.
    ///
    /// Heap policy maps use [`crate::system_info::MaxHeapSizeOptions`].
    /// Omitted booleans preserve their current defaults, and the previous
    /// policy is returned as a normalized
    /// [`crate::system_info::MaxHeapSizeSettings`] value.
    ///
    /// Reference: `erts/preloaded/src/erlang.erl::system_flag/2`, lines 9912-9975.
    pub async fn system_flag(
        &self,
        flag: SystemFlag,
    ) -> Result<SystemFlagPrevious, SystemInfoTokioClientError> {
        let env = encode_system_flag_call(&flag).map_err(SystemInfoTokioClientError::from)?;
        let reply = self.0.run_rpc(env).await?;
        parse_system_flag_reply(reply, &flag, "erlang:system_flag").map_err(Into::into)
    }

    // ----- convenience -----

    /// Equivalent to `system_info(SchedulersOnline)` with the integer cast to `u32`.
    ///
    /// One round trip. Sugar over the typed `system_info` call.
    pub async fn schedulers_online(&self) -> Result<u32, SystemInfoTokioClientError> {
        let val = self.system_info(SystemInfoKey::SchedulersOnline).await?;
        match val {
            SystemInfoValue::UnsignedInteger(n) => {
                u32::try_from(n).map_err(|_| SystemInfoTokioClientError::DecodeKey {
                    call: "erlang:system_info",
                    key: crate::system_info::ErrorKey::SystemInfo(SystemInfoKey::SchedulersOnline),
                    // Never render a wrong-sign value: magnitudes above
                    // `i64::MAX` fall to `OtherShape` (see `describe_u64`).
                    got: crate::system_info::describe_u64(n),
                })
            }
            _other => Err(SystemInfoTokioClientError::DecodeKey {
                call: "erlang:system_info",
                key: crate::system_info::ErrorKey::SystemInfo(SystemInfoKey::SchedulersOnline),
                got: crate::system_info::TermDescription::OtherShape,
            }),
        }
    }
}
