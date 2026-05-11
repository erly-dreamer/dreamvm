//! `SupervisorLive` connection type and BIF wrappers.

use std::time::{Duration, Instant};

use rizer_erldist::{DistEvent, DistMessage, HandshakeIdentity, PeerInfo};
use rizer_erldist_blocking::{Adapter, ConnectOptions, DistConnection};
use rizer_etf::Term;
use rizer_rpc::{LocalCaller, PendingId, Rpc, Status};
use rizer_supervisor::{
    RpcEnvelope, encode_count_children_call, encode_get_childspec_call, encode_which_children_call,
    parse_count_children_reply, parse_get_childspec_reply, parse_which_children_reply,
};
use rizer_symbols::NodeName;

use crate::error::SupervisorLiveError;

pub(crate) use rizer_supervisor::{ChildCounts, ChildInfo};

pub(crate) const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(5);

/// A live connection to a remote BEAM node for querying `supervisor` state.
///
/// Wraps `supervisor:which_children/1`, `supervisor:count_children/1`,
/// and `supervisor:get_childspec/2` via the BEAM distribution protocol.
///
/// Generic over the control-plane adapter so tests can substitute a
/// recording mock; production code uses the default [`DistConnection`]
/// adapter via [`SupervisorLive::connect`].
pub struct SupervisorLive<A: Adapter = DistConnection> {
    adapter: A,
    rpc: Rpc,
    peer_info: PeerInfo,
}

impl SupervisorLive<DistConnection> {
    /// Connect to a remote BEAM node and prepare for `supervisor` queries.
    ///
    /// Performs the full EPMD lookup + dist handshake via
    /// [`rizer_erldist_blocking::connect`], then synthesises the local
    /// caller identity for the [`Rpc`] state machine.
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, SupervisorLiveError> {
        let conn = rizer_erldist_blocking::connect(local, peer, cookie, options)
            .map_err(SupervisorLiveError::Connect)?;
        let peer_info = conn.peer().clone();
        let local_caller = LocalCaller {
            node: local.node_name.clone(),
            creation: local.creation(),
        };
        let rpc = Rpc::new(local_caller)?;
        Ok(Self {
            adapter: conn,
            rpc,
            peer_info,
        })
    }
}

impl<A: Adapter> SupervisorLive<A> {
    /// Build a `SupervisorLive` from caller-supplied parts.
    ///
    /// Test-only entry point used to drive the lifecycle through a
    /// recording mock adapter; production code calls
    /// [`SupervisorLive::connect`].
    #[doc(hidden)]
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self {
            adapter,
            rpc,
            peer_info,
        }
    }

    /// The validated identity of the remote peer.
    pub fn peer(&self) -> &PeerInfo {
        &self.peer_info
    }

    /// Explicit close. Equivalent to letting `SupervisorLive` drop;
    /// surfaced for symmetry with `rizer-erldist-blocking::DistConnection`.
    pub fn close(self) {
        drop(self);
    }

    // ----- which_children -----

    /// Query `supervisor:which_children(SupRef)`.
    ///
    /// Returns a list of [`ChildInfo`] structs, one per child specification
    /// and its current process state.
    ///
    /// `sup_ref` is an arbitrary `term()` encoding one of the five
    /// `sup_ref()` forms: `atom()`, `{Name, Node}`, `{global, Name}`,
    /// `{via, Mod, Name}`, or `pid()`. Use [`rizer_supervisor::sup_local`]
    /// or [`rizer_supervisor::sup_pid`] for the two most common forms.
    ///
    /// Reference: `lib/stdlib/src/supervisor.erl::which_children/1` spec,
    /// lines 784-800.
    pub fn which_children(&mut self, sup_ref: Term) -> Result<Vec<ChildInfo>, SupervisorLiveError> {
        let env = encode_which_children_call(sup_ref);
        let reply = self.run_rpc(env)?;
        parse_which_children_reply(reply, "supervisor:which_children").map_err(Into::into)
    }

    // ----- count_children -----

    /// Query `supervisor:count_children(SupRef)`.
    ///
    /// Returns [`ChildCounts`] with the four guaranteed counter fields.
    ///
    /// Reference: `lib/stdlib/src/supervisor.erl::count_children/1` spec,
    /// lines 822-830.
    pub fn count_children(&mut self, sup_ref: Term) -> Result<ChildCounts, SupervisorLiveError> {
        let env = encode_count_children_call(sup_ref);
        let reply = self.run_rpc(env)?;
        parse_count_children_reply(reply, "supervisor:count_children").map_err(Into::into)
    }

    // ----- get_childspec -----

    /// Query `supervisor:get_childspec(SupRef, Id)`.
    ///
    /// Returns `Ok(Some(Term))` when the child exists (the `ChildSpec` term
    /// is returned opaque at v0.1), or `Ok(None)` when it does not.
    ///
    /// `id` is an arbitrary `term()` (`child_id() :: term()`).
    ///
    /// Reference: `lib/stdlib/src/supervisor.erl::get_childspec/2` spec,
    /// lines 752-758.
    pub fn get_childspec(
        &mut self,
        sup_ref: Term,
        id: Term,
    ) -> Result<Option<Term>, SupervisorLiveError> {
        let env = encode_get_childspec_call(sup_ref, id);
        let reply = self.run_rpc(env)?;
        parse_get_childspec_reply(reply, "supervisor:get_childspec").map_err(Into::into)
    }

    // ----- internal -----

    /// Drive one RPC round-trip through the adapter.
    fn run_rpc(&mut self, env: RpcEnvelope) -> Result<Term, SupervisorLiveError> {
        let RpcEnvelope {
            module,
            function,
            args,
            label,
        } = env;
        let (pending_id, msg) = self.rpc.call(module, function, args);
        send_msg(&mut self.adapter, msg)?;
        drive_pending(&mut self.adapter, &mut self.rpc, pending_id, label)
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn send_msg<A: Adapter>(adapter: &mut A, msg: DistMessage) -> Result<(), SupervisorLiveError> {
    adapter
        .send(msg)
        .map_err(|e| SupervisorLiveError::Adapter(Box::new(e)))
}

fn poll_events<A: Adapter>(
    adapter: &mut A,
    timeout: Duration,
) -> Result<Vec<DistEvent>, SupervisorLiveError> {
    adapter
        .poll(timeout)
        .map_err(|e| SupervisorLiveError::Adapter(Box::new(e)))
}

fn drive_pending<A: Adapter>(
    adapter: &mut A,
    rpc: &mut Rpc,
    pending_id: PendingId,
    label: &'static str,
) -> Result<Term, SupervisorLiveError> {
    let deadline = Instant::now() + DEFAULT_RPC_TIMEOUT;
    loop {
        let now = Instant::now();
        let remaining = deadline.saturating_duration_since(now);
        if remaining.is_zero() {
            return Err(SupervisorLiveError::RpcTimeout { call: label });
        }
        let events = poll_events(adapter, remaining.min(Duration::from_millis(200)))?;
        for ev in &events {
            rpc.on_event(ev);
        }
        match rpc.poll(pending_id) {
            Status::Ready(reply) => return Ok(reply),
            Status::Pending => {
                if Instant::now() >= deadline {
                    return Err(SupervisorLiveError::RpcTimeout { call: label });
                }
            }
            Status::Unknown => return Err(SupervisorLiveError::NodeDown { call: label }),
        }
    }
}
