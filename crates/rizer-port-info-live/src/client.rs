//! `PortInfoLive` connection type and BIF wrappers.

use std::time::{Duration, Instant};

use rizer_erldist::{DistEvent, DistMessage, HandshakeIdentity, PeerInfo};
use rizer_erldist_blocking::{Adapter, ConnectOptions, DistConnection};
use rizer_etf::Term;
use rizer_port_info::{
    Item, PortInfo, PortInfoItem, RpcEnvelope, encode_port_info_call_all,
    encode_port_info_call_item, encode_ports_call, parse_port_info_item_reply,
    parse_port_info_reply, parse_ports_reply,
};
use rizer_rpc::{LocalCaller, PendingId, Rpc, Status};
use rizer_symbols::{NodeName, Port};

use crate::error::PortInfoLiveError;

pub(crate) const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(5);

/// A live connection to a remote BEAM node for querying port information.
///
/// Wraps `erlang:ports/0`, `erlang:port_info/1`, and `erlang:port_info/2`
/// via the BEAM distribution protocol.
///
/// Generic over the control-plane adapter so tests can substitute a
/// recording mock; production code uses the default [`DistConnection`]
/// adapter via [`PortInfoLive::connect`].
pub struct PortInfoLive<A: Adapter = DistConnection> {
    adapter: A,
    rpc: Rpc,
    peer_info: PeerInfo,
    rpc_timeout: Duration,
}

impl PortInfoLive<DistConnection> {
    /// Connect to a remote BEAM node and prepare for port-info queries.
    ///
    /// Performs the full EPMD lookup + dist handshake via
    /// [`rizer_erldist_blocking::connect`], then synthesises the local
    /// caller identity for the [`Rpc`] state machine.
    ///
    /// Entry point: standalone Mode-A consumer per ADR 0022. The identity
    /// is fabricated (`LocalCaller::try_from(local)`); no `rizer-node` needed.
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, PortInfoLiveError> {
        let conn = rizer_erldist_blocking::connect(local, peer, cookie, options)
            .map_err(PortInfoLiveError::Connect)?;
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

impl<A: Adapter> PortInfoLive<A> {
    /// Build a `PortInfoLive` from caller-supplied parts.
    ///
    /// First-class entry point for non-default transports (TLS, bespoke
    /// adapters) and for tests using `MockAdapter`. Production code that
    /// wants plaintext dist uses [`PortInfoLive::connect`].
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self {
            adapter,
            rpc,
            peer_info,
            rpc_timeout: DEFAULT_RPC_TIMEOUT,
        }
    }

    /// The per-call RPC timeout (the round-trip deadline each query waits
    /// for a reply before returning [`PortInfoLiveError::RpcTimeout`]).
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

    /// Explicit close. Equivalent to letting `PortInfoLive` drop;
    /// surfaced for symmetry with `rizer-erldist-blocking::DistConnection`.
    pub fn close(self) {
        drop(self);
    }

    // ----- ports -----

    /// Query `erlang:ports()`.
    ///
    /// Returns the list of all live port identifiers on the remote node.
    ///
    /// Reference: `erts/preloaded/src/erlang.erl:5085-5087`.
    pub fn ports(&mut self) -> Result<Vec<Port>, PortInfoLiveError> {
        let env = encode_ports_call();
        let reply = self.run_rpc(env)?;
        parse_ports_reply(reply, "erlang:ports").map_err(Into::into)
    }

    // ----- info -----

    /// Query `erlang:port_info(Port)`.
    ///
    /// Returns the typed proplist for the given port.
    ///
    /// Returns `Err(PortInfoLiveError::PortDead { port })` when OTP returns
    /// `undefined` (the port is not open). Use [`info_item`] if you only need
    /// one key and prefer a `None` signal for dead ports.
    ///
    /// Reference: `erts/preloaded/src/erlang.erl:12248-12267`.
    pub fn info(&mut self, port: Port) -> Result<PortInfo, PortInfoLiveError> {
        let env = encode_port_info_call_all(&port);
        let reply = self.run_rpc(env)?;
        let opt = parse_port_info_reply(reply, "erlang:port_info/1")?;
        opt.ok_or(PortInfoLiveError::PortDead { port })
    }

    // ----- info_item -----

    /// Query `erlang:port_info(Port, Item)`.
    ///
    /// Returns `Ok(None)` when the port is not open (OTP returned
    /// `undefined`). Returns `Ok(Some(item))` for a live port.
    ///
    /// For the `RegisteredName` key, OTP returns `[]` when the port has no
    /// registered name; the decoder maps that to
    /// `Some(PortInfoItem::RegisteredName(None))`.
    ///
    /// Reference: `erts/preloaded/src/erlang.erl:12269-12322`.
    pub fn info_item(
        &mut self,
        port: Port,
        item: Item,
    ) -> Result<Option<PortInfoItem>, PortInfoLiveError> {
        let env = encode_port_info_call_item(&port, &item);
        let reply = self.run_rpc(env)?;
        parse_port_info_item_reply(reply, &item, "erlang:port_info/2").map_err(Into::into)
    }

    // ----- internal -----

    /// Drive one RPC round-trip through the adapter.
    fn run_rpc(&mut self, env: RpcEnvelope) -> Result<Term, PortInfoLiveError> {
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

fn send_msg<A: Adapter>(adapter: &mut A, msg: DistMessage) -> Result<(), PortInfoLiveError> {
    adapter
        .send(msg)
        .map_err(|e| PortInfoLiveError::Adapter(Box::new(e)))
}

fn poll_events<A: Adapter>(
    adapter: &mut A,
    timeout: Duration,
) -> Result<Vec<DistEvent>, PortInfoLiveError> {
    adapter
        .poll(timeout)
        .map_err(|e| PortInfoLiveError::Adapter(Box::new(e)))
}

fn drive_pending<A: Adapter>(
    adapter: &mut A,
    rpc: &mut Rpc,
    pending_id: PendingId,
    label: &'static str,
    rpc_timeout: Duration,
) -> Result<Term, PortInfoLiveError> {
    let deadline = Instant::now() + rpc_timeout;
    loop {
        let now = Instant::now();
        let remaining = deadline.saturating_duration_since(now);
        if remaining.is_zero() {
            return Err(PortInfoLiveError::RpcTimeout { call: label });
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
                    return Err(PortInfoLiveError::RpcTimeout { call: label });
                }
            }
            Status::Unknown => return Err(PortInfoLiveError::NodeDown { call: label }),
        }
    }
}
