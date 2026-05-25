//! `ProcessInfoClient` connection type and BIF wrappers.

use std::time::Duration;

use rizer_erldist::HandshakeIdentity;
use rizer_erldist::PeerInfo;
use rizer_erldist_blocking::{Adapter, ConnectOptions, DistConnection};
use rizer_process_info::{
    Item, ProcessInfo, encode_process_info_call, encode_process_info_items_call,
    encode_processes_call, parse_process_info_reply, parse_processes_reply,
};
use rizer_rpc::Rpc;
use rizer_rpc_blocking::BlockingClient;
use rizer_symbols::{NodeName, Pid};

use crate::error::ProcessInfoClientError;

/// A blocking connection to a remote BEAM node for querying process information.
///
/// Wraps `erlang:process_info/1,2` and `erlang:processes/0` via the
/// BEAM distribution protocol.
///
/// A thin newtype over the shared [`BlockingClient`] (which owns the adapter,
/// the RPC correlation state machine, and the per-call timeout); this type
/// adds the typed `process_info` query surface. Generic over the control-plane
/// adapter so tests can substitute a recording mock; production code uses the
/// default [`DistConnection`] adapter via [`ProcessInfoClient::connect`].
pub struct ProcessInfoClient<A: Adapter = DistConnection>(
    BlockingClient<A, ProcessInfoClientError>,
);

impl ProcessInfoClient<DistConnection> {
    /// Connect to a remote BEAM node and prepare for process-info queries.
    ///
    /// Performs the full EPMD lookup + dist handshake via
    /// [`rizer_erldist_blocking::connect`], then synthesises the local
    /// caller identity for the RPC state machine.
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, ProcessInfoClientError> {
        BlockingClient::connect(local, peer, cookie, options).map(Self)
    }
}

impl<A: Adapter> ProcessInfoClient<A> {
    /// Build a `ProcessInfoClient` from caller-supplied parts.
    ///
    /// Test-only entry point used to drive the lifecycle through a
    /// recording mock adapter; production code calls
    /// [`ProcessInfoClient::connect`].
    #[doc(hidden)]
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self(BlockingClient::with_adapter(adapter, rpc, peer_info))
    }

    /// The per-call RPC timeout (the round-trip deadline each query waits
    /// for a reply before returning [`ProcessInfoClientError::RpcTimeout`]).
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

    /// Explicit close. Equivalent to letting `ProcessInfoClient` drop;
    /// surfaced for symmetry with `rizer-erldist-blocking::DistConnection`.
    pub fn close(self) {
        self.0.close();
    }

    /// Query `erlang:process_info(Pid)` -- the default 17-item set.
    ///
    /// Returns `Ok(None)` if the process has exited (BIF returns `undefined`).
    /// The reply proplist is decoded by reading atom keys from each entry;
    /// the 17 default items are whatever the BIF chooses, not a client-side
    /// constant.
    pub fn info(&mut self, pid: &Pid) -> Result<Option<ProcessInfo>, ProcessInfoClientError> {
        let reply = self.0.run_rpc(encode_process_info_call(pid))?;
        parse_process_info_reply(reply, "erlang:process_info", &[]).map_err(Into::into)
    }

    /// Query `erlang:process_info(Pid, [Items])` for a specific subset.
    ///
    /// Items are forwarded verbatim (atom or `{dictionary, Key}` tuple).
    /// Returns `Ok(None)` if the process has exited. The reply proplist
    /// is decoded by atom-key dispatch (same as [`info`]).
    ///
    /// [`info`]: ProcessInfoClient::info
    pub fn info_items(
        &mut self,
        pid: &Pid,
        items: &[Item],
    ) -> Result<Option<ProcessInfo>, ProcessInfoClientError> {
        let reply = self.0.run_rpc(encode_process_info_items_call(pid, items))?;
        parse_process_info_reply(reply, "erlang:process_info", items).map_err(Into::into)
    }

    /// Enumerate all live processes via `erlang:processes/0`.
    ///
    /// Returns the full pid list verbatim from the remote BIF. Pairs
    /// naturally with [`info`] / [`info_items`] for per-process sweeps.
    ///
    /// [`info`]: ProcessInfoClient::info
    /// [`info_items`]: ProcessInfoClient::info_items
    pub fn list_processes(&mut self) -> Result<Vec<Pid>, ProcessInfoClientError> {
        let reply = self.0.run_rpc(encode_processes_call())?;
        parse_processes_reply(reply, "erlang:processes").map_err(Into::into)
    }
}
