//! `PortInfoClient` connection type and BIF wrappers.

use std::time::Duration;

use erly_erldist::HandshakeIdentity;
use erly_erldist::PeerInfo;
use erly_erldist_blocking::{Adapter, ConnectOptions, DistConnection};
use erly_port_info::{
    Item, PortInfo, PortInfoItem, encode_port_info_call_all, encode_port_info_call_item,
    encode_ports_call, parse_port_info_item_reply, parse_port_info_reply, parse_ports_reply,
};
use erly_rpc::Rpc;
use erly_rpc_blocking::BlockingClient;
use erly_symbols::{NodeName, Port};

use crate::error::PortInfoClientError;

/// A blocking connection to a remote BEAM node for querying port information.
///
/// Wraps `erlang:ports/0`, `erlang:port_info/1`, and `erlang:port_info/2`
/// via the BEAM distribution protocol.
///
/// A thin newtype over the shared [`BlockingClient`] (which owns the adapter,
/// the RPC correlation state machine, and the per-call timeout); this type
/// adds the typed port-info query surface. Generic over the control-plane
/// adapter so tests can substitute a recording mock; production code uses the
/// default [`DistConnection`] adapter via [`PortInfoClient::connect`].
pub struct PortInfoClient<A: Adapter = DistConnection>(BlockingClient<A, PortInfoClientError>);

impl PortInfoClient<DistConnection> {
    /// Connect to a remote BEAM node and prepare for port-info queries.
    ///
    /// Performs the full EPMD lookup + dist handshake via
    /// [`erly_erldist_blocking::connect`], then synthesises the local
    /// caller identity for the RPC state machine.
    ///
    /// Entry point: standalone Mode-A consumer per ADR 0022. The identity
    /// is fabricated (`LocalCaller::try_from(local)`); no `erly-node-blocking` needed.
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, PortInfoClientError> {
        BlockingClient::connect(local, peer, cookie, options).map(Self)
    }
}

impl<A: Adapter> PortInfoClient<A> {
    /// Build a `PortInfoClient` from caller-supplied parts.
    ///
    /// First-class entry point for non-default transports (TLS, bespoke
    /// adapters) and for tests using `MockAdapter`. Production code that
    /// wants plaintext dist uses [`PortInfoClient::connect`].
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self(BlockingClient::with_adapter(adapter, rpc, peer_info))
    }

    /// The per-call RPC timeout (the round-trip deadline each query waits
    /// for a reply before returning [`PortInfoClientError::RpcTimeout`]).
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

    /// Explicit close. Equivalent to letting `PortInfoClient` drop;
    /// surfaced for symmetry with `erly-erldist-blocking::DistConnection`.
    pub fn close(self) {
        self.0.close();
    }

    // ----- ports -----

    /// Query `erlang:ports()`.
    ///
    /// Returns the list of all live port identifiers on the remote node.
    ///
    /// Reference: `erts/preloaded/src/erlang.erl:5085-5087`.
    pub fn ports(&mut self) -> Result<Vec<Port>, PortInfoClientError> {
        let reply = self.0.run_rpc(encode_ports_call())?;
        parse_ports_reply(reply, "erlang:ports").map_err(Into::into)
    }

    // ----- info -----

    /// Query `erlang:port_info(Port)`.
    ///
    /// Returns the typed proplist for the given port.
    ///
    /// Returns `Err(PortInfoClientError::PortDead { port })` when OTP returns
    /// `undefined` (the port is not open). Use [`info_item`](Self::info_item) if you only need
    /// one key and prefer a `None` signal for dead ports.
    ///
    /// Reference: `erts/preloaded/src/erlang.erl:12248-12267`.
    pub fn info(&mut self, port: Port) -> Result<PortInfo, PortInfoClientError> {
        let reply = self.0.run_rpc(encode_port_info_call_all(&port))?;
        let opt = parse_port_info_reply(reply, "erlang:port_info/1")?;
        opt.ok_or(PortInfoClientError::PortDead { port })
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
    ) -> Result<Option<PortInfoItem>, PortInfoClientError> {
        let reply = self.0.run_rpc(encode_port_info_call_item(&port, &item))?;
        parse_port_info_item_reply(reply, &item, "erlang:port_info/2").map_err(Into::into)
    }
}
