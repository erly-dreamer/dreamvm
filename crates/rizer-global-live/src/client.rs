//! `GlobalLive` connection type and BIF wrappers.

use std::time::{Duration, Instant};

use rizer_erldist::{DistEvent, DistMessage, HandshakeIdentity, PeerInfo};
use rizer_erldist_blocking::{Adapter, ConnectOptions, DistConnection};
use rizer_etf::Term;
use rizer_global::{
    RpcEnvelope, encode_registered_names_call, encode_whereis_name_call,
    parse_registered_names_reply, parse_whereis_name_reply,
};
use rizer_rpc::{LocalCaller, PendingId, Rpc, Status};
use rizer_symbols::{NodeName, Pid};

use crate::error::GlobalLiveError;

pub(crate) const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(5);

/// A live connection to a remote BEAM node for querying `global` name
/// registrations.
///
/// Wraps `global:registered_names/0` and `global:whereis_name/1` via the
/// BEAM distribution protocol.
///
/// Generic over the control-plane adapter so tests can substitute a
/// recording mock; production code uses the default [`DistConnection`]
/// adapter via [`GlobalLive::connect`].
pub struct GlobalLive<A: Adapter = DistConnection> {
    adapter: A,
    rpc: Rpc,
    peer_info: PeerInfo,
    rpc_timeout: Duration,
}

impl GlobalLive<DistConnection> {
    /// Connect to a remote BEAM node and prepare for `global` queries.
    ///
    /// Performs the full EPMD lookup + dist handshake via
    /// [`rizer_erldist_blocking::connect`], then synthesises the local
    /// caller identity for the [`Rpc`] state machine.
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, GlobalLiveError> {
        let conn = rizer_erldist_blocking::connect(local, peer, cookie, options)
            .map_err(GlobalLiveError::Connect)?;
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

impl<A: Adapter> GlobalLive<A> {
    /// Build a `GlobalLive` from caller-supplied parts.
    ///
    /// Test-only entry point used to drive the lifecycle through a
    /// recording mock adapter; production code calls
    /// [`GlobalLive::connect`].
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
    /// for a reply before returning [`GlobalLiveError::RpcTimeout`]).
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

    /// Explicit close. Equivalent to letting `GlobalLive` drop;
    /// surfaced for symmetry with `rizer-erldist-blocking::DistConnection`.
    pub fn close(self) {
        drop(self);
    }

    // ----- registered_names -----

    /// Query `global:registered_names()`.
    ///
    /// Returns the list of all globally-registered names in the cluster.
    /// Names are arbitrary `Term` values per the OTP type definition
    /// (`Name :: term()`). Order is whatever OTP's ETS table-scan returns;
    /// sort at the call site if a stable ordering is needed.
    ///
    /// Reference: `lib/kernel/src/global.erl::registered_names/0` spec,
    /// lines 531-535.
    pub fn registered_names(&mut self) -> Result<Vec<Term>, GlobalLiveError> {
        let env = encode_registered_names_call();
        let reply = self.run_rpc(env)?;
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
    pub fn whereis_name(&mut self, name: Term) -> Result<Option<Pid>, GlobalLiveError> {
        let env = encode_whereis_name_call(name);
        let reply = self.run_rpc(env)?;
        parse_whereis_name_reply(reply, "global:whereis_name").map_err(Into::into)
    }

    // ----- internal -----

    /// Drive one RPC round-trip through the adapter.
    fn run_rpc(&mut self, env: RpcEnvelope) -> Result<Term, GlobalLiveError> {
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

fn send_msg<A: Adapter>(adapter: &mut A, msg: DistMessage) -> Result<(), GlobalLiveError> {
    adapter
        .send(msg)
        .map_err(|e| GlobalLiveError::Adapter(Box::new(e)))
}

fn poll_events<A: Adapter>(
    adapter: &mut A,
    timeout: Duration,
) -> Result<Vec<DistEvent>, GlobalLiveError> {
    adapter
        .poll(timeout)
        .map_err(|e| GlobalLiveError::Adapter(Box::new(e)))
}

fn drive_pending<A: Adapter>(
    adapter: &mut A,
    rpc: &mut Rpc,
    pending_id: PendingId,
    label: &'static str,
    rpc_timeout: Duration,
) -> Result<Term, GlobalLiveError> {
    let deadline = Instant::now() + rpc_timeout;
    loop {
        let now = Instant::now();
        let remaining = deadline.saturating_duration_since(now);
        if remaining.is_zero() {
            return Err(GlobalLiveError::RpcTimeout { call: label });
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
                // Deadline is re-checked at the top of the next iteration
                // via `remaining.is_zero()`, so no extra check is needed here.
            }
            Status::Unknown => return Err(GlobalLiveError::NodeDown { call: label }),
        }
    }
}
