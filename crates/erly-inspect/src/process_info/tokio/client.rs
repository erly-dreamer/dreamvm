//! `ProcessInfoTokioClient` connection type and async BIF wrappers.

use std::time::Duration;

use crate::deps::erly_erldist::{AsyncAdapter, HandshakeIdentity, PeerInfo};
use crate::deps::erly_rpc::{LocalCaller, Rpc};
use crate::deps::erly_rpc_tokio::{AsyncClient, ShutdownResult};
use crate::process_info::{
    Item, ProcessInfo, QueryForm, encode_process_flag_save_calls_call, encode_process_info_call,
    encode_process_info_items_call, encode_processes_call, parse_process_flag_save_calls_reply,
    parse_process_info_reply, parse_processes_reply,
};
use erly_symbols::{NodeName, Pid};

use crate::process_info::tokio::error::ProcessInfoTokioClientError;

/// An async connection to a remote BEAM node for querying process information.
///
/// Wraps `erlang:process_info/1,2` and `erlang:processes/0` via the
/// BEAM distribution protocol.
///
/// A thin newtype over [`AsyncClient`] (which owns the adapter task, the RPC
/// correlation state machine, and the per-call timeout); this type adds the
/// typed `process_info` query surface. Generic over the control-plane adapter
/// so tests can substitute a recording mock; production code uses the default
/// [`erly_dist::tokio::DistConnection`] adapter via
/// [`ProcessInfoTokioClient::connect`].
pub struct ProcessInfoTokioClient<A: AsyncAdapter + Send + 'static>(
    AsyncClient<A, ProcessInfoTokioClientError>,
    PeerInfo,
);

impl ProcessInfoTokioClient<crate::deps::erly_erldist_tokio::DistConnection> {
    /// Connect to a remote BEAM node and prepare for process-info queries.
    ///
    /// Validates the local caller identity first, rejecting a zero
    /// creation before any network I/O, then performs the full EPMD
    /// lookup + dist handshake via [`erly_dist::tokio::connect`]. A zero creation is
    /// rejected before any network I/O.
    pub async fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &crate::deps::erly_erldist_tokio::ConnectOptions,
    ) -> Result<Self, ProcessInfoTokioClientError> {
        let lc = LocalCaller::try_from(local).map_err(ProcessInfoTokioClientError::ZeroCreation)?;
        let conn = crate::deps::erly_erldist_tokio::connect(local, peer, cookie, options)
            .await
            .map_err(ProcessInfoTokioClientError::Connect)?;
        let peer_info = conn.peer().clone();
        let rpc = Rpc::new(lc, false);
        let inner = AsyncClient::spawn(conn, rpc);
        Ok(Self(inner, peer_info))
    }
}

impl<A: AsyncAdapter + Send + 'static> ProcessInfoTokioClient<A> {
    /// Build a `ProcessInfoTokioClient` from caller-supplied parts.
    ///
    /// Constructor for sharing an existing adapter across multiple BIF
    /// families or wiring a non-default transport (TLS, bespoke).
    /// Bypasses [`ProcessInfoTokioClient::connect`] when the caller
    /// already holds an authenticated `(adapter, rpc, peer_info)` triple,
    /// chaining several client constructors on a single connection
    /// without re-running EPMD lookup + dist handshake. Also the entry
    /// point tests use to drive the lifecycle through a recording
    /// `dreamvm_test_support::otp_harness::mock_async::MockAsyncAdapter`.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self(AsyncClient::spawn(adapter, rpc), peer_info)
    }

    /// The per-call RPC timeout (the round-trip deadline each query waits
    /// for a reply before returning
    /// [`ProcessInfoTokioClientError::RpcTimeout`]). Defaults to 5s.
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
    /// Sends a shutdown command to the driver, awaits its exit, and returns a
    /// [`ShutdownResult`]. Inspect `result.clean` to detect driver-task panics:
    /// `true` means the driver exited normally; `false` means the underlying
    /// tokio task panicked (e.g. a bug in the adapter or drive loop). Callers
    /// who do not care about panics can use `let _ = client.close().await`.
    pub async fn close(self) -> ShutdownResult {
        self.0.shutdown().await
    }

    /// Query `erlang:process_info(Pid)` with the BIF's default item selectors.
    ///
    /// Returns `Ok(None)` if the process has exited (BIF returns `undefined`).
    /// The reply proplist is decoded by reading atom keys from each entry;
    /// the selectors are whatever the BIF chooses, not a client-side
    /// constant, and the reply can hold fewer entries than selectors (for
    /// example no `registered_name` entry for an unregistered process).
    ///
    /// Takes ownership of `pid` so values returned by [`list_processes`] can
    /// move directly into a process sweep. Clone the pid explicitly when it
    /// must be queried again.
    ///
    /// [`list_processes`]: Self::list_processes
    pub async fn info(&self, pid: Pid) -> Result<Option<ProcessInfo>, ProcessInfoTokioClientError> {
        let reply = self.0.run_rpc(encode_process_info_call(pid)).await?;
        parse_process_info_reply(reply, "erlang:process_info", QueryForm::Default, &[])
            .map_err(Into::into)
    }

    /// Query `erlang:process_info(Pid, [Items])` for a specific subset.
    ///
    /// Items are forwarded verbatim (atom or `{dictionary, Key}` tuple).
    /// Returns `Ok(None)` if the process has exited. The reply proplist
    /// is decoded by atom-key dispatch (same as [`info`]).
    ///
    /// Takes ownership of `pid` so values returned by
    /// [`list_processes`](Self::list_processes)
    /// move directly into request envelopes during a process sweep.
    ///
    /// [`info`]: ProcessInfoTokioClient::info
    /// [`list_processes`]: Self::list_processes
    pub async fn info_items(
        &self,
        pid: Pid,
        items: &[Item],
    ) -> Result<Option<ProcessInfo>, ProcessInfoTokioClientError> {
        let reply = self
            .0
            .run_rpc(encode_process_info_items_call(pid, items))
            .await?;
        parse_process_info_reply(reply, "erlang:process_info", QueryForm::ItemList, items)
            .map_err(Into::into)
    }

    /// Enumerate all live processes via `erlang:processes/0`.
    ///
    /// Returns the full pid list verbatim from the remote BIF. Pairs
    /// naturally with [`info`] / [`info_items`] for per-process sweeps.
    ///
    /// [`info`]: ProcessInfoTokioClient::info
    /// [`info_items`]: ProcessInfoTokioClient::info_items
    pub async fn list_processes(&self) -> Result<Vec<Pid>, ProcessInfoTokioClientError> {
        let reply = self.0.run_rpc(encode_processes_call()).await?;
        parse_processes_reply(reply, "erlang:processes").map_err(Into::into)
    }

    /// Call `erlang:process_flag(Pid, save_calls, n)`.
    ///
    /// Sets the `save_calls` flag on `pid` and returns its previous value.
    /// `n` must be in `0..=10000` (OTP's documented range for this flag);
    /// `n` = `0` disables call saving.
    ///
    /// **`pid` must be local to the peer node.** OTP's `process_flag/3`
    /// raises `badarg` for a non-local pid (`erlang.erl` line 5514); over
    /// RPC that surfaces as [`ProcessInfoTokioClientError::BadRpc`]. Unlike
    /// `process_flag/2` (which always targets the calling process --
    /// useless over RPC, see the crate's scope doc), `process_flag/3`
    /// targets an explicit pid, typically one obtained from
    /// [`list_processes`](Self::list_processes) or [`info`](Self::info).
    ///
    /// Takes ownership of `pid` so values returned by
    /// [`list_processes`](Self::list_processes) move directly into request
    /// envelopes. Clone the pid explicitly when it must also be used to
    /// restore the previous flag value.
    ///
    /// Reference: `erts/preloaded/src/erlang.erl::process_flag/3` spec,
    /// lines 5517-5521.
    pub async fn process_flag_save_calls(
        &self,
        pid: Pid,
        n: u16,
    ) -> Result<u16, ProcessInfoTokioClientError> {
        let reply = self
            .0
            .run_rpc(encode_process_flag_save_calls_call(pid, n))
            .await?;
        parse_process_flag_save_calls_reply(reply, "erlang:process_flag/3").map_err(Into::into)
    }
}
