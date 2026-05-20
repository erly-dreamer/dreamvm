//! `ProcessInfoLive` connection type and BIF wrappers.

use std::time::{Duration, Instant};

use rizer_erldist::{DistEvent, DistMessage, HandshakeIdentity, PeerInfo};
use rizer_erldist_blocking::{Adapter, ConnectOptions, DistConnection};
use rizer_etf::Term;
use rizer_process_info::{
    Item, ProcessInfo, RpcEnvelope, encode_process_info_call, encode_process_info_items_call,
    encode_processes_call, parse_process_info_reply, parse_processes_reply,
};
use rizer_rpc::{LocalCaller, PendingId, Rpc, Status};
use rizer_symbols::{NodeName, Pid};

use crate::error::ProcessInfoLiveError;

pub(crate) const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(5);

/// A live connection to a remote BEAM node for querying process information.
///
/// Wraps `erlang:process_info/1,2` and `erlang:processes/0` via the
/// BEAM distribution protocol.
///
/// Generic over the control-plane adapter so tests can substitute a
/// recording mock; production code uses the default [`DistConnection`]
/// adapter via [`ProcessInfoLive::connect`].
pub struct ProcessInfoLive<A: Adapter = DistConnection> {
    adapter: A,
    rpc: Rpc,
    peer_info: PeerInfo,
    rpc_timeout: Duration,
}

impl ProcessInfoLive<DistConnection> {
    /// Connect to a remote BEAM node and prepare for process-info queries.
    ///
    /// Performs the full EPMD lookup + dist handshake via
    /// [`rizer_erldist_blocking::connect`], then synthesises the local
    /// caller identity for the [`Rpc`] state machine.
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, ProcessInfoLiveError> {
        let conn = rizer_erldist_blocking::connect(local, peer, cookie, options)
            .map_err(ProcessInfoLiveError::Connect)?;
        let peer_info = conn.peer().clone();
        let lc = LocalCaller::try_from(local)
            .expect("caller-supplied HandshakeIdentity must carry non-zero creation for distribution-tier RPC");
        let rpc = Rpc::new(lc, false);
        Ok(Self {
            adapter: conn,
            rpc,
            peer_info,
            rpc_timeout: DEFAULT_RPC_TIMEOUT,
        })
    }
}

impl<A: Adapter> ProcessInfoLive<A> {
    /// Build a `ProcessInfoLive` from caller-supplied parts.
    ///
    /// Test-only entry point used to drive the lifecycle through a
    /// recording mock adapter; production code calls
    /// [`ProcessInfoLive::connect`].
    #[doc(hidden)]
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self {
            adapter,
            rpc,
            peer_info,
            rpc_timeout: DEFAULT_RPC_TIMEOUT,
        }
    }

    /// The per-call RPC timeout (the round-trip deadline each query waits
    /// for a reply before returning [`ProcessInfoLiveError::RpcTimeout`]).
    /// Defaults to [`DEFAULT_RPC_TIMEOUT`] (5s).
    pub fn rpc_timeout(&self) -> Duration {
        self.rpc_timeout
    }

    /// Set the per-call RPC timeout. Tool builders tune this to their
    /// deployment: a short timeout for interactive use, a longer one for
    /// slow operations. Applies to every subsequent query on this client.
    pub fn set_rpc_timeout(&mut self, timeout: Duration) {
        self.rpc_timeout = timeout;
    }

    /// The validated identity of the remote peer.
    pub fn peer(&self) -> &PeerInfo {
        &self.peer_info
    }

    /// Explicit close. Equivalent to letting `ProcessInfoLive` drop;
    /// surfaced for symmetry with `rizer-erldist-blocking::DistConnection`.
    pub fn close(self) {
        drop(self);
    }

    /// Query `erlang:process_info(Pid)` -- the default 17-item set.
    ///
    /// Returns `Ok(None)` if the process has exited (BIF returns `undefined`).
    /// The reply proplist is decoded by reading atom keys from each entry;
    /// the 17 default items are whatever the BIF chooses, not a client-side
    /// constant.
    pub fn info(&mut self, pid: &Pid) -> Result<Option<ProcessInfo>, ProcessInfoLiveError> {
        let env = encode_process_info_call(pid);
        let reply = self.run_rpc(env)?;
        parse_process_info_reply(reply, "erlang:process_info", &[]).map_err(Into::into)
    }

    /// Query `erlang:process_info(Pid, [Items])` for a specific subset.
    ///
    /// Items are forwarded verbatim (atom or `{dictionary, Key}` tuple).
    /// Returns `Ok(None)` if the process has exited. The reply proplist
    /// is decoded by atom-key dispatch (same as [`info`]).
    ///
    /// [`info`]: ProcessInfoLive::info
    pub fn info_items(
        &mut self,
        pid: &Pid,
        items: &[Item],
    ) -> Result<Option<ProcessInfo>, ProcessInfoLiveError> {
        let env = encode_process_info_items_call(pid, items);
        let reply = self.run_rpc(env)?;
        parse_process_info_reply(reply, "erlang:process_info", items).map_err(Into::into)
    }

    /// Enumerate all live processes via `erlang:processes/0`.
    ///
    /// Returns the full pid list verbatim from the remote BIF. Pairs
    /// naturally with [`info`] / [`info_items`] for per-process sweeps.
    ///
    /// [`info`]: ProcessInfoLive::info
    /// [`info_items`]: ProcessInfoLive::info_items
    pub fn list_processes(&mut self) -> Result<Vec<Pid>, ProcessInfoLiveError> {
        let env = encode_processes_call();
        let reply = self.run_rpc(env)?;
        parse_processes_reply(reply, "erlang:processes").map_err(Into::into)
    }

    /// Drive one RPC round-trip through the adapter.
    fn run_rpc(&mut self, env: RpcEnvelope) -> Result<Term, ProcessInfoLiveError> {
        let RpcEnvelope {
            module,
            function,
            args,
            label,
        } = env;
        let (pending_id, msg) = self.rpc.call(module, function, args);
        send_msg(&mut self.adapter, msg)?;
        drive_pending(
            &mut self.adapter,
            &mut self.rpc,
            pending_id,
            label,
            self.rpc_timeout,
        )
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn send_msg<A: Adapter>(adapter: &mut A, msg: DistMessage) -> Result<(), ProcessInfoLiveError> {
    adapter
        .send(msg)
        .map_err(|e| ProcessInfoLiveError::Adapter(Box::new(e)))
}

fn poll_events<A: Adapter>(
    adapter: &mut A,
    timeout: Duration,
) -> Result<Vec<DistEvent>, ProcessInfoLiveError> {
    adapter
        .poll(timeout)
        .map_err(|e| ProcessInfoLiveError::Adapter(Box::new(e)))
}

fn drive_pending<A: Adapter>(
    adapter: &mut A,
    rpc: &mut Rpc,
    pending_id: PendingId,
    label: &'static str,
    rpc_timeout: Duration,
) -> Result<Term, ProcessInfoLiveError> {
    let deadline = Instant::now() + rpc_timeout;
    loop {
        let now = Instant::now();
        let remaining = deadline.saturating_duration_since(now);
        if remaining.is_zero() {
            return Err(ProcessInfoLiveError::RpcTimeout { call: label });
        }
        let events = poll_events(adapter, remaining.min(Duration::from_millis(200)))?;
        for ev in &events {
            rpc.on_event(ev);
        }
        while let Some(out) = rpc.take_outbound() {
            send_msg(adapter, out)?;
        }
        match rpc.poll(pending_id) {
            Status::Ready(reply) => return Ok(reply),
            Status::Pending => {
                if Instant::now() >= deadline {
                    return Err(ProcessInfoLiveError::RpcTimeout { call: label });
                }
            }
            Status::Unknown => return Err(ProcessInfoLiveError::NodeDown { call: label }),
        }
    }
}
