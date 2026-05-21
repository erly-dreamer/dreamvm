//! `SupervisorLive` connection type and BIF wrappers.

use std::time::Duration;

use rizer_erldist::{DistMessage, HandshakeIdentity, PeerInfo};
use rizer_erldist_blocking::{Adapter, ConnectOptions, DistConnection};
use rizer_etf::Term;
use rizer_rpc::{LocalCaller, PendingId, Rpc};
use rizer_supervisor::{
    ChildCounts, ChildInfo, RestartChildOk, RpcEnvelope, encode_count_children_call,
    encode_delete_child_call, encode_get_callback_module_call, encode_get_childspec_call,
    encode_restart_child_call, encode_terminate_child_call, encode_which_children_call,
    parse_count_children_reply, parse_delete_child_reply, parse_get_callback_module_reply,
    parse_get_childspec_reply, parse_restart_child_reply, parse_terminate_child_reply,
    parse_which_children_reply,
};
use rizer_symbols::{Atom, NodeName, Pid};

use crate::error::SupervisorLiveError;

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
    rpc_timeout: Duration,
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
            rpc_timeout: DEFAULT_RPC_TIMEOUT,
        }
    }

    /// The per-call RPC timeout (the round-trip deadline each query waits
    /// for a reply before returning [`SupervisorLiveError::RpcTimeout`]).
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
    /// lines 777-784.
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

    // ----- get_callback_module -----

    /// Query `supervisor:get_callback_module(Pid)`.
    ///
    /// Returns the supervisor's callback module as a bare `Atom`. Unlike
    /// the other queries this takes a `pid()` (the OTP spec is
    /// `Pid :: pid()`), so the supervisor must be referenced by pid --
    /// obtain it from [`Self::which_children`] on a parent or
    /// `erlang:whereis/1`. A non-supervisor pid makes the peer-side
    /// `sys:get_status/1` fail and surfaces as an RPC error.
    ///
    /// Reference: `lib/stdlib/src/supervisor.erl::get_callback_module/1`
    /// spec, lines 917-929.
    pub fn get_callback_module(&mut self, pid: Pid) -> Result<Atom, SupervisorLiveError> {
        let env = encode_get_callback_module_call(pid);
        let reply = self.run_rpc(env)?;
        parse_get_callback_module_reply(reply, "supervisor:get_callback_module").map_err(Into::into)
    }

    // ----- restart_child -----

    /// **DESTRUCTIVE.** `supervisor:restart_child(SupRef, Id)`.
    ///
    /// Restarts a previously-terminated child by id. Returns
    /// `Ok(RestartChildOk { pid, info })` -- `info` is `Some(Term)`
    /// for the `{ok, Pid, Info}` 3-tuple form, `None` for the
    /// `{ok, Pid}` 2-tuple form. OTP's typed error reasons
    /// (`running`, `restarting`, `not_found`) and any term-shaped
    /// start-link failures surface via
    /// `SupervisorLiveError::Codec(SupervisorError::ChildMutationFailed)`.
    ///
    /// Reference: `lib/stdlib/src/supervisor.erl::restart_child/2`.
    pub fn restart_child(
        &mut self,
        sup_ref: Term,
        id: Term,
    ) -> Result<RestartChildOk, SupervisorLiveError> {
        let env = encode_restart_child_call(sup_ref, id);
        let reply = self.run_rpc(env)?;
        parse_restart_child_reply(reply, "supervisor:restart_child").map_err(Into::into)
    }

    // ----- terminate_child -----

    /// **DESTRUCTIVE.** `supervisor:terminate_child(SupRef, Id)`.
    ///
    /// Terminates a running child by id. Returns `Ok(())` on the
    /// documented `ok` reply. Typed error reasons (`not_found`,
    /// `simple_one_for_one`) surface via
    /// `SupervisorLiveError::Codec(SupervisorError::ChildMutationFailed)`.
    ///
    /// Reference: `lib/stdlib/src/supervisor.erl::terminate_child/2`.
    pub fn terminate_child(&mut self, sup_ref: Term, id: Term) -> Result<(), SupervisorLiveError> {
        let env = encode_terminate_child_call(sup_ref, id);
        let reply = self.run_rpc(env)?;
        parse_terminate_child_reply(reply, "supervisor:terminate_child").map_err(Into::into)
    }

    // ----- delete_child -----

    /// **DESTRUCTIVE.** `supervisor:delete_child(SupRef, Id)`.
    ///
    /// Removes a child spec by id. The child must already be stopped
    /// (call `terminate_child` first). Returns `Ok(())` on the
    /// documented `ok` reply. Typed error reasons (`running`,
    /// `restarting`, `not_found`, `simple_one_for_one`) surface via
    /// `SupervisorLiveError::Codec(SupervisorError::ChildMutationFailed)`.
    ///
    /// Reference: `lib/stdlib/src/supervisor.erl::delete_child/2`.
    pub fn delete_child(&mut self, sup_ref: Term, id: Term) -> Result<(), SupervisorLiveError> {
        let env = encode_delete_child_call(sup_ref, id);
        let reply = self.run_rpc(env)?;
        parse_delete_child_reply(reply, "supervisor:delete_child").map_err(Into::into)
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

fn send_msg<A: Adapter>(adapter: &mut A, msg: DistMessage) -> Result<(), SupervisorLiveError> {
    adapter
        .send(msg)
        .map_err(|e| SupervisorLiveError::Adapter(Box::new(e)))
}

fn drive_pending<A: Adapter>(
    adapter: &mut A,
    rpc: &mut Rpc,
    pending_id: PendingId,
    label: &'static str,
    rpc_timeout: Duration,
) -> Result<Term, SupervisorLiveError> {
    rizer_rpc_blocking::drive(adapter, rpc, pending_id, rpc_timeout).map_err(|e| match e {
        rizer_rpc_blocking::DriveError::Timeout => SupervisorLiveError::RpcTimeout { call: label },
        rizer_rpc_blocking::DriveError::NodeDown => SupervisorLiveError::NodeDown { call: label },
        rizer_rpc_blocking::DriveError::Adapter(e) => SupervisorLiveError::Adapter(Box::new(e)),
    })
}
