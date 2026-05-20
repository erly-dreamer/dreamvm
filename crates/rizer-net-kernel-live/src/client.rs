//! `NetKernelLive` connection type and BIF wrappers.

use std::time::{Duration, Instant};

use rizer_erldist::{DistEvent, DistMessage, HandshakeIdentity, PeerInfo};
use rizer_erldist_blocking::{Adapter, ConnectOptions, DistConnection};
use rizer_etf::Term;
use rizer_net_kernel::{
    RpcEnvelope, encode_get_net_ticktime_call, encode_get_state_call, encode_nodename_call,
    parse_get_net_ticktime_reply, parse_get_state_reply, parse_nodename_reply,
};
use rizer_rpc::{LocalCaller, PendingId, Rpc, Status};
use rizer_symbols::{Atom, NodeName};

use crate::error::NetKernelLiveError;

pub(crate) use rizer_net_kernel::{DistState, NetTicktime};

pub(crate) const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(5);

/// A live connection to a remote BEAM node for querying `net_kernel` state.
///
/// Wraps `net_kernel:nodename/0`, `net_kernel:get_state/0`, and
/// `net_kernel:get_net_ticktime/0` via the BEAM distribution protocol.
///
/// Generic over the control-plane adapter so tests can substitute a
/// recording mock; production code uses the default [`DistConnection`]
/// adapter via [`NetKernelLive::connect`].
pub struct NetKernelLive<A: Adapter = DistConnection> {
    adapter: A,
    rpc: Rpc,
    peer_info: PeerInfo,
    rpc_timeout: Duration,
}

impl NetKernelLive<DistConnection> {
    /// Connect to a remote BEAM node and prepare for `net_kernel` queries.
    ///
    /// Performs the full EPMD lookup + dist handshake via
    /// [`rizer_erldist_blocking::connect`], then synthesises the local
    /// caller identity for the [`Rpc`] state machine.
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, NetKernelLiveError> {
        let conn = rizer_erldist_blocking::connect(local, peer, cookie, options)
            .map_err(NetKernelLiveError::Connect)?;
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

impl<A: Adapter> NetKernelLive<A> {
    /// Build a `NetKernelLive` from caller-supplied parts.
    ///
    /// Test-only entry point used to drive the lifecycle through a
    /// recording mock adapter; production code calls
    /// [`NetKernelLive::connect`].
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
    /// for a reply before returning [`NetKernelLiveError::RpcTimeout`]).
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

    /// Explicit close. Equivalent to letting `NetKernelLive` drop;
    /// surfaced for symmetry with `rizer-erldist-blocking::DistConnection`.
    pub fn close(self) {
        drop(self);
    }

    // ----- nodename -----

    /// Query `net_kernel:nodename/0`.
    ///
    /// Returns the atom node name of the remote peer (e.g. `'peer@host'`).
    /// The reply is a bare atom delivered by `handle_call(nodename, ...)`
    /// returning `State#state.node`.
    ///
    /// Reference: `lib/kernel/src/net_kernel.erl::nodename/0` line 282;
    /// `handle_call(nodename, ...)` lines 1242-1243.
    pub fn nodename(&mut self) -> Result<Atom, NetKernelLiveError> {
        let env = encode_nodename_call();
        let reply = self.run_rpc(env)?;
        parse_nodename_reply(reply, "net_kernel:nodename").map_err(Into::into)
    }

    // ----- get_state -----

    /// Query `net_kernel:get_state/0`.
    ///
    /// Returns a [`DistState`] describing how distribution is running on
    /// the remote node. Available on OTP 25.0+ peers.
    ///
    /// Reference: `lib/kernel/src/net_kernel.erl::get_state/0` lines 328-339;
    /// spec lines 324-327.
    pub fn get_state(&mut self) -> Result<DistState, NetKernelLiveError> {
        let env = encode_get_state_call();
        let reply = self.run_rpc(env)?;
        parse_get_state_reply(reply, "net_kernel:get_state").map_err(Into::into)
    }

    // ----- get_net_ticktime -----

    /// Query `net_kernel:get_net_ticktime/0`.
    ///
    /// Returns the current net tick time in seconds, whether a tick time
    /// change is in progress, or [`NetTicktime::Ignored`] if distribution
    /// is not running on the peer.
    ///
    /// Reference: `lib/kernel/src/net_kernel.erl::get_net_ticktime/0`
    /// lines 465-466; spec lines 462-464.
    pub fn get_net_ticktime(&mut self) -> Result<NetTicktime, NetKernelLiveError> {
        let env = encode_get_net_ticktime_call();
        let reply = self.run_rpc(env)?;
        parse_get_net_ticktime_reply(reply, "net_kernel:get_net_ticktime").map_err(Into::into)
    }

    // ----- internal -----

    /// Drive one RPC round-trip through the adapter.
    fn run_rpc(&mut self, env: RpcEnvelope) -> Result<Term, NetKernelLiveError> {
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

fn send_msg<A: Adapter>(adapter: &mut A, msg: DistMessage) -> Result<(), NetKernelLiveError> {
    adapter
        .send(msg)
        .map_err(|e| NetKernelLiveError::Adapter(Box::new(e)))
}

fn poll_events<A: Adapter>(
    adapter: &mut A,
    timeout: Duration,
) -> Result<Vec<DistEvent>, NetKernelLiveError> {
    adapter
        .poll(timeout)
        .map_err(|e| NetKernelLiveError::Adapter(Box::new(e)))
}

fn drive_pending<A: Adapter>(
    adapter: &mut A,
    rpc: &mut Rpc,
    pending_id: PendingId,
    label: &'static str,
    rpc_timeout: Duration,
) -> Result<Term, NetKernelLiveError> {
    let deadline = Instant::now() + rpc_timeout;
    loop {
        let now = Instant::now();
        let remaining = deadline.saturating_duration_since(now);
        if remaining.is_zero() {
            return Err(NetKernelLiveError::RpcTimeout { call: label });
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
                    return Err(NetKernelLiveError::RpcTimeout { call: label });
                }
            }
            Status::Unknown => return Err(NetKernelLiveError::NodeDown { call: label }),
        }
    }
}
