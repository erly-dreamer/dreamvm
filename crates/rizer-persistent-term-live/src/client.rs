//! `PersistentTermLive` connection type and BIF wrappers.

use std::time::{Duration, Instant};

use rizer_erldist::{DistEvent, DistMessage, HandshakeIdentity, PeerInfo};
use rizer_erldist_blocking::{Adapter, ConnectOptions, DistConnection};
use rizer_etf::Term;
use rizer_persistent_term::{
    RpcEnvelope, encode_get_all_call, encode_get_call, encode_get_default_call, encode_info_call,
    parse_get_all_reply, parse_get_default_reply, parse_get_reply, parse_info_reply,
};
use rizer_rpc::{LocalCaller, PendingId, Rpc, Status};
use rizer_symbols::NodeName;

use crate::error::PersistentTermLiveError;

pub(crate) use rizer_persistent_term::PersistentTermInfo;

pub(crate) const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(5);

/// A live connection to a remote BEAM node for querying `persistent_term` state.
///
/// Wraps `persistent_term:get/0`, `persistent_term:get/1`,
/// `persistent_term:get/2`, and `persistent_term:info/0` via the BEAM
/// distribution protocol.
///
/// Generic over the control-plane adapter so tests can substitute a recording
/// mock; production code uses the default [`DistConnection`] adapter via
/// [`PersistentTermLive::connect`].
pub struct PersistentTermLive<A: Adapter = DistConnection> {
    adapter: A,
    rpc: Rpc,
    peer_info: PeerInfo,
    rpc_timeout: Duration,
}

impl PersistentTermLive<DistConnection> {
    /// Connect to a remote BEAM node and prepare for `persistent_term` queries.
    ///
    /// Performs the full EPMD lookup + dist handshake via
    /// [`rizer_erldist_blocking::connect`], then synthesises the local
    /// caller identity for the [`Rpc`] state machine.
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, PersistentTermLiveError> {
        let conn = rizer_erldist_blocking::connect(local, peer, cookie, options)
            .map_err(PersistentTermLiveError::Connect)?;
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

impl<A: Adapter> PersistentTermLive<A> {
    /// Build a `PersistentTermLive` from caller-supplied parts.
    ///
    /// Test-only entry point used to drive the lifecycle through a recording
    /// mock adapter; production code calls [`PersistentTermLive::connect`].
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
    /// for a reply before returning [`PersistentTermLiveError::RpcTimeout`]).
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

    /// Explicit close. Equivalent to letting `PersistentTermLive` drop;
    /// surfaced for symmetry with `rizer-erldist-blocking::DistConnection`.
    pub fn close(self) {
        drop(self);
    }

    // ----- get/0 -----

    /// Query `persistent_term:get/0`.
    ///
    /// Returns all stored persistent terms as a list of `(Key, Value)` pairs.
    /// Both Key and Value are arbitrary `term()` and are returned opaque.
    /// Returns an empty Vec when the persistent term dictionary is empty.
    ///
    /// Reference: `erts/preloaded/src/persistent_term.erl::get/0` spec,
    /// lines 173-176.
    pub fn get_all(&mut self) -> Result<Vec<(Term, Term)>, PersistentTermLiveError> {
        let env = encode_get_all_call();
        let reply = self.run_rpc(env)?;
        parse_get_all_reply(reply, "persistent_term:get/0").map_err(Into::into)
    }

    // ----- get/1 -----

    /// Query `persistent_term:get/1`.
    ///
    /// Returns `Ok(Some(value))` when the key is present. Returns `Ok(None)`
    /// when the key is absent (the BIF raises `error:badarg`, which
    /// `rpc:call/4` wraps as `{badrpc, {'EXIT', {badarg, _}}}`; the codec
    /// maps that shape to `None`).
    ///
    /// `key` is an arbitrary `term()` per `key() :: term()`.
    ///
    /// Reference: `erts/preloaded/src/persistent_term.erl::get/1` spec,
    /// lines 192-196.
    pub fn get(&mut self, key: Term) -> Result<Option<Term>, PersistentTermLiveError> {
        let env = encode_get_call(key);
        let reply = self.run_rpc(env)?;
        Ok(parse_get_reply(reply))
    }

    // ----- get/2 -----

    /// Query `persistent_term:get/2`.
    ///
    /// Returns the stored value if the key is present, or `default` if the
    /// key is absent. The BIF never raises; the returned term is the stored
    /// value or the caller-supplied default. The codec cannot distinguish
    /// between the two cases.
    ///
    /// Reference: `erts/preloaded/src/persistent_term.erl::get/2` spec,
    /// lines 211-216.
    pub fn get_with_default(
        &mut self,
        key: Term,
        default: Term,
    ) -> Result<Term, PersistentTermLiveError> {
        let env = encode_get_default_call(key, default);
        let reply = self.run_rpc(env)?;
        Ok(parse_get_default_reply(reply))
    }

    // ----- info/0 -----

    /// Query `persistent_term:info/0`.
    ///
    /// Returns [`PersistentTermInfo`] with the `count` and `memory` fields
    /// from OTP's statistics map.
    ///
    /// Reference: `erts/preloaded/src/persistent_term.erl::info/0` spec,
    /// lines 229-234.
    pub fn info(&mut self) -> Result<PersistentTermInfo, PersistentTermLiveError> {
        let env = encode_info_call();
        let reply = self.run_rpc(env)?;
        parse_info_reply(reply, "persistent_term:info").map_err(Into::into)
    }

    // ----- internal -----

    /// Drive one RPC round-trip through the adapter.
    fn run_rpc(&mut self, env: RpcEnvelope) -> Result<Term, PersistentTermLiveError> {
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

fn send_msg<A: Adapter>(adapter: &mut A, msg: DistMessage) -> Result<(), PersistentTermLiveError> {
    adapter
        .send(msg)
        .map_err(|e| PersistentTermLiveError::Adapter(Box::new(e)))
}

fn poll_events<A: Adapter>(
    adapter: &mut A,
    timeout: Duration,
) -> Result<Vec<DistEvent>, PersistentTermLiveError> {
    adapter
        .poll(timeout)
        .map_err(|e| PersistentTermLiveError::Adapter(Box::new(e)))
}

fn drive_pending<A: Adapter>(
    adapter: &mut A,
    rpc: &mut Rpc,
    pending_id: PendingId,
    label: &'static str,
    rpc_timeout: Duration,
) -> Result<Term, PersistentTermLiveError> {
    let deadline = Instant::now() + rpc_timeout;
    loop {
        let now = Instant::now();
        let remaining = deadline.saturating_duration_since(now);
        if remaining.is_zero() {
            return Err(PersistentTermLiveError::RpcTimeout { call: label });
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
                    return Err(PersistentTermLiveError::RpcTimeout { call: label });
                }
            }
            Status::Unknown => return Err(PersistentTermLiveError::NodeDown { call: label }),
        }
    }
}
