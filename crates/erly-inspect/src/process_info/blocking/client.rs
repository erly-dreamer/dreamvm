//! `ProcessInfoClient` connection type and BIF wrappers.

use std::time::Duration;

use crate::deps::erly_erldist::HandshakeIdentity;
use crate::deps::erly_erldist::PeerInfo;
use crate::deps::erly_erldist_blocking::{Adapter, ConnectOptions, DistConnection};
use crate::deps::erly_rpc::Rpc;
use crate::deps::erly_rpc_blocking::BlockingClient;
use crate::process_info::{
    Item, ProcessInfo, QueryForm, encode_process_flag_save_calls_call, encode_process_info_call,
    encode_process_info_items_call, encode_processes_call, parse_process_flag_save_calls_reply,
    parse_process_info_reply, parse_processes_reply,
};
use erly_symbols::{NodeName, Pid};

use crate::process_info::blocking::error::ProcessInfoClientError;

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
    /// Validates the local caller identity first, rejecting a zero
    /// creation before any network I/O, then performs the full EPMD
    /// lookup + dist handshake via [`erly_dist::blocking::connect`].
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
    /// Used in two scenarios:
    /// 1. Tests drive the lifecycle through a recording mock adapter.
    /// 2. Sharing an existing adapter across BIF families. A caller
    ///    that already holds an authenticated `(adapter, rpc,
    ///    peer_info)` triple chains several client constructors on a
    ///    single connection without re-running EPMD lookup and the dist
    ///    handshake.
    ///
    /// Ordinary production callers use [`ProcessInfoClient::connect`]
    /// (standalone construction with EPMD lookup + handshake) or
    /// `erly_node_blocking::Node::start_process_info_blocking` (the
    /// Node-bound entry point).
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
    /// surfaced for symmetry with `erly_dist::blocking::DistConnection`.
    pub fn close(self) {
        self.0.close();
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
    pub fn info(&mut self, pid: Pid) -> Result<Option<ProcessInfo>, ProcessInfoClientError> {
        let reply = self.0.run_rpc(encode_process_info_call(pid))?;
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
    /// [`info`]: ProcessInfoClient::info
    /// [`list_processes`]: Self::list_processes
    pub fn info_items(
        &mut self,
        pid: Pid,
        items: &[Item],
    ) -> Result<Option<ProcessInfo>, ProcessInfoClientError> {
        let reply = self.0.run_rpc(encode_process_info_items_call(pid, items))?;
        parse_process_info_reply(reply, "erlang:process_info", QueryForm::ItemList, items)
            .map_err(Into::into)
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

    /// Call `erlang:process_flag(Pid, save_calls, n)`.
    ///
    /// Sets the `save_calls` flag on `pid` and returns its previous value.
    /// `n` must be in `0..=10000` (OTP's documented range for this flag);
    /// `n` = `0` disables call saving.
    ///
    /// **`pid` must be local to the peer node.** OTP's `process_flag/3`
    /// raises `badarg` for a non-local pid (`erlang.erl` line 5514); over
    /// RPC that surfaces as [`ProcessInfoClientError::BadRpc`]. Unlike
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
    pub fn process_flag_save_calls(
        &mut self,
        pid: Pid,
        n: u16,
    ) -> Result<u16, ProcessInfoClientError> {
        let reply = self
            .0
            .run_rpc(encode_process_flag_save_calls_call(pid, n))?;
        parse_process_flag_save_calls_reply(reply, "erlang:process_flag/3").map_err(Into::into)
    }
}
