//! `NetKernelClient` connection type and BIF wrappers.

use std::time::Duration;

use erly_erldist::HandshakeIdentity;
use erly_erldist::PeerInfo;
use erly_erldist_blocking::{Adapter, ConnectOptions, DistConnection};
use erly_net_kernel::{
    AllowedNodes, NodeName as NetKernelNodeName, encode_allowed_call, encode_get_net_ticktime_call,
    encode_get_state_call, encode_nodename_call, parse_allowed_reply, parse_get_net_ticktime_reply,
    parse_get_state_reply, parse_nodename_reply,
};
use erly_rpc::Rpc;
use erly_rpc_blocking::BlockingClient;
use erly_symbols::NodeName;

use crate::error::NetKernelClientError;

pub(crate) use erly_net_kernel::{DistState, NetTicktime};

/// A live connection to a remote BEAM node for querying `net_kernel` state.
///
/// Wraps `net_kernel:nodename/0`, `net_kernel:get_state/0`,
/// `net_kernel:get_net_ticktime/0`, and `net_kernel:allowed/0` via the
/// BEAM distribution protocol.
///
/// A thin newtype over the shared [`BlockingClient`] (which owns the adapter,
/// the RPC correlation state machine, and the per-call timeout); this type
/// adds the typed `net_kernel` query surface. Generic over the control-plane
/// adapter so tests can substitute a recording mock; production code uses the
/// default [`DistConnection`] adapter via [`NetKernelClient::connect`].
pub struct NetKernelClient<A: Adapter = DistConnection>(BlockingClient<A, NetKernelClientError>);

impl NetKernelClient<DistConnection> {
    /// Connect to a remote BEAM node and prepare for `net_kernel` queries.
    ///
    /// Performs the full EPMD lookup + dist handshake via
    /// [`erly_erldist_blocking::connect`], then synthesises the local
    /// caller identity for the [`Rpc`] state machine.
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, NetKernelClientError> {
        BlockingClient::connect(local, peer, cookie, options).map(Self)
    }
}

impl<A: Adapter> NetKernelClient<A> {
    /// Build a `NetKernelClient` from caller-supplied parts.
    ///
    /// ADR-0024 constructor for sharing an existing adapter across
    /// multiple BIF families or wiring a non-default transport (TLS,
    /// bespoke). Bypasses [`NetKernelClient::connect`] when the
    /// consumer already holds an authenticated `(adapter, rpc,
    /// peer_info)` triple -- chain several client constructors on a
    /// single connection without re-running EPMD lookup + dist
    /// handshake. Also the entry point tests use to drive the
    /// lifecycle through a recording `erly_otp_harness::mock::MockAdapter`.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self(BlockingClient::with_adapter(adapter, rpc, peer_info))
    }

    /// The per-call RPC timeout (the round-trip deadline each query waits
    /// for a reply before returning [`NetKernelClientError::RpcTimeout`]).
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

    /// Explicit close. Equivalent to letting `NetKernelClient` drop;
    /// surfaced for symmetry with `erly-erldist-blocking::DistConnection`.
    pub fn close(self) {
        self.0.close();
    }

    // ----- nodename -----

    /// Query `net_kernel:nodename/0`.
    ///
    /// Returns the atom node name of the remote peer (e.g. `'peer@host'`)
    /// as [`NetKernelNodeName::Named`], or [`NetKernelNodeName::Ignored`]
    /// when the `net_kernel` gen_server is unavailable on the remote peer
    /// (the `ignored` sentinel from `retry_request_maybe/1`).
    ///
    /// Reference: `lib/kernel/src/net_kernel.erl::nodename/0` line 282;
    /// `handle_call(nodename, ...)` lines 1242-1243;
    /// `request/1` lines 745-758; `retry_request_maybe/1` lines 760-771.
    pub fn nodename(&mut self) -> Result<NetKernelNodeName, NetKernelClientError> {
        let reply = self.0.run_rpc(encode_nodename_call())?;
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
    pub fn get_state(&mut self) -> Result<DistState, NetKernelClientError> {
        let reply = self.0.run_rpc(encode_get_state_call())?;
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
    pub fn get_net_ticktime(&mut self) -> Result<NetTicktime, NetKernelClientError> {
        let reply = self.0.run_rpc(encode_get_net_ticktime_call())?;
        parse_get_net_ticktime_reply(reply, "net_kernel:get_net_ticktime").map_err(Into::into)
    }

    // ----- allowed -----

    /// Query `net_kernel:allowed/0`.
    ///
    /// Returns the list of explicitly allowed nodes:
    /// - [`AllowedNodes::Open`] -- no restriction (`{ok, []}`); any node
    ///   with the matching cookie may connect.
    /// - [`AllowedNodes::Restricted`] -- explicit allow-list (`{ok, [node(), ...]}`).
    /// - [`AllowedNodes::Ignored`] -- the `net_kernel` gen_server was
    ///   unavailable; the bare atom `ignored` was returned via
    ///   `retry_request_maybe/1`.
    ///
    /// Available since OTP 26.0 (exported; documented since OTP 28.0).
    ///
    /// Reference: `lib/kernel/src/net_kernel.erl::allowed/0` line 276;
    /// spec lines 274-275; `handle_call(allowed, ...)` lines 1222-1223.
    pub fn allowed(&mut self) -> Result<AllowedNodes, NetKernelClientError> {
        let reply = self.0.run_rpc(encode_allowed_call())?;
        parse_allowed_reply(reply, "net_kernel:allowed").map_err(Into::into)
    }
}
