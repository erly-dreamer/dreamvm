//! `GlobalClient` connection type and BIF wrappers.

use std::time::Duration;

use erly_erldist::HandshakeIdentity;
use erly_erldist::PeerInfo;
use erly_erldist_blocking::{Adapter, ConnectOptions, DistConnection};
use erly_etf::Term;
use erly_global::{
    encode_registered_names_call, encode_whereis_name_call, parse_registered_names_reply,
    parse_whereis_name_reply,
};
use erly_rpc::Rpc;
use erly_rpc_blocking::BlockingClient;
use erly_symbols::{NodeName, Pid};

use crate::error::GlobalClientError;

/// A live connection to a remote BEAM node for querying `global` name
/// registrations.
///
/// Wraps `global:registered_names/0` and `global:whereis_name/1` via the
/// BEAM distribution protocol.
///
/// A thin newtype over the shared [`BlockingClient`] (which owns the adapter,
/// the RPC correlation state machine, and the per-call timeout); this type
/// adds the typed `global` query surface. Generic over the control-plane
/// adapter so tests can substitute a recording mock; production code uses the
/// default [`DistConnection`] adapter via [`GlobalClient::connect`].
pub struct GlobalClient<A: Adapter = DistConnection>(BlockingClient<A, GlobalClientError>);

impl GlobalClient<DistConnection> {
    /// Connect to a remote BEAM node and prepare for `global` queries.
    ///
    /// Performs the full EPMD lookup + dist handshake via
    /// [`erly_erldist_blocking::connect`], then synthesises the local
    /// caller identity for the RPC state machine.
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, GlobalClientError> {
        BlockingClient::connect(local, peer, cookie, options).map(Self)
    }
}

impl<A: Adapter> GlobalClient<A> {
    /// Build a `GlobalClient` from caller-supplied parts.
    ///
    /// ADR-0024 constructor for sharing an existing adapter across
    /// multiple BIF families or wiring a non-default transport (TLS,
    /// bespoke). Bypasses [`GlobalClient::connect`] when the consumer
    /// already holds an authenticated `(adapter, rpc, peer_info)`
    /// triple -- chain several client constructors on a single
    /// connection without re-running EPMD lookup + dist handshake.
    /// Also the entry point tests use to drive the lifecycle through
    /// a recording `erly_otp_harness::mock::MockAdapter`.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self(BlockingClient::with_adapter(adapter, rpc, peer_info))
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
        self.0.peer()
    }

    /// Explicit close. Equivalent to letting `GlobalClient` drop;
    /// surfaced for symmetry with `erly-erldist-blocking::DistConnection`.
    pub fn close(self) {
        self.0.close();
    }

    // ----- registered_names -----

    /// Query `global:registered_names()`.
    ///
    /// Returns the globally-registered names visible in the connected node's
    /// local `global` replica. Names from a disconnected partition are not
    /// visible until OTP's `global` tables converge again. Names are arbitrary
    /// `Term` values per the OTP type definition (`Name :: term()`). Order is
    /// whatever OTP's ETS table-scan returns; sort at the call site if a stable
    /// ordering is needed.
    ///
    /// Reference: `lib/kernel/src/global.erl::registered_names/0` spec,
    /// lines 531-535.
    pub fn registered_names(&mut self) -> Result<Vec<Term>, GlobalClientError> {
        let reply = self.0.run_rpc(encode_registered_names_call())?;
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
    pub fn whereis_name(&mut self, name: Term) -> Result<Option<Pid>, GlobalClientError> {
        let reply = self.0.run_rpc(encode_whereis_name_call(name))?;
        parse_whereis_name_reply(reply, "global:whereis_name").map_err(Into::into)
    }
}
