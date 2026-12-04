//! `SupervisorClient` connection type and BIF wrappers.

use std::time::Duration;

use crate::deps::erly_erldist::HandshakeIdentity;
use crate::deps::erly_erldist::PeerInfo;
use crate::deps::erly_erldist_blocking::{Adapter, ConnectOptions, DistConnection};
use crate::deps::erly_rpc::Rpc;
use crate::deps::erly_rpc_blocking::BlockingClient;
use crate::supervisor::{
    AutoShutdown, ChildCounts, ChildInfo, ChildSpec, ChildSpecValidation, RestartChildOk,
    StartChildResult, SupervisorTimeout, encode_check_childspecs_call,
    encode_check_childspecs_with_auto_shutdown_call, encode_count_children_call,
    encode_delete_child_call, encode_get_callback_module_call, encode_get_childspec_call,
    encode_restart_child_call, encode_start_child_call, encode_start_child_call_typed,
    encode_stop_call, encode_stop_with_reason_call, encode_terminate_child_call,
    encode_which_child_call, encode_which_children_call, parse_check_childspecs_reply,
    parse_count_children_reply, parse_delete_child_reply, parse_get_callback_module_reply,
    parse_get_childspec_reply, parse_restart_child_reply, parse_start_child_reply,
    parse_stop_reply, parse_terminate_child_reply, parse_which_child_reply,
    parse_which_children_reply,
};
use erly_etf::Term;
use erly_symbols::{Atom, NodeName, Pid};

use crate::supervisor::blocking::error::SupervisorClientError;

/// A live connection to a remote BEAM node for querying `supervisor` state.
///
/// Wraps `supervisor:which_children/1`, `supervisor:count_children/1`,
/// `supervisor:get_childspec/2`, `supervisor:get_callback_module/1`,
/// `supervisor:restart_child/2`, `supervisor:terminate_child/2`, and
/// `supervisor:delete_child/2` via the BEAM distribution protocol.
///
/// A thin newtype over the shared [`BlockingClient`] (which owns the adapter,
/// the RPC correlation state machine, and the per-call timeout); this type
/// adds the typed supervisor query and mutation surface. Generic over the
/// control-plane adapter so tests can substitute a recording mock; production
/// code uses the default [`DistConnection`] adapter via
/// [`SupervisorClient::connect`].
pub struct SupervisorClient<A: Adapter = DistConnection>(BlockingClient<A, SupervisorClientError>);

impl SupervisorClient<DistConnection> {
    /// Connect to a remote BEAM node and prepare for `supervisor` queries.
    ///
    /// Validates the local caller identity first, rejecting a zero
    /// creation before any network I/O, then performs the full EPMD
    /// lookup + dist handshake via [`erly_dist::blocking::connect`].
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, SupervisorClientError> {
        BlockingClient::connect(local, peer, cookie, options).map(Self)
    }
}

impl<A: Adapter> SupervisorClient<A> {
    /// Build a `SupervisorClient` from caller-supplied parts.
    ///
    /// Constructor for sharing an existing adapter across
    /// multiple BIF families or wiring a non-default transport (TLS,
    /// bespoke). Bypasses [`SupervisorClient::connect`] when the
    /// caller already holds an authenticated `(adapter, rpc,
    /// peer_info)` triple -- chain several client constructors on a
    /// single connection without re-running EPMD lookup + dist
    /// handshake. Also the entry point tests use to drive the
    /// lifecycle through a recording `dreamvm_test_support::otp_harness::mock::MockAdapter`.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self(BlockingClient::with_adapter(adapter, rpc, peer_info))
    }

    /// The per-call RPC timeout (the round-trip deadline each query waits
    /// for a reply before returning [`SupervisorClientError::RpcTimeout`]).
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

    /// Explicit close. Equivalent to letting `SupervisorClient` drop;
    /// surfaced for symmetry with `erly_dist::blocking::DistConnection`.
    pub fn close(self) {
        self.0.close();
    }

    // ----- which_children -----

    /// Query `supervisor:which_children(SupRef)`.
    ///
    /// Returns a list of [`ChildInfo`] structs, one per child specification
    /// and its current process state.
    ///
    /// `sup_ref` is an arbitrary `term()` encoding one of the five
    /// `sup_ref()` forms: `atom()`, `{Name, Node}`, `{global, Name}`,
    /// `{via, Mod, Name}`, or `pid()`. Use [`crate::supervisor::sup_local`]
    /// or [`crate::supervisor::sup_pid`] for the two most common forms.
    ///
    /// Reference: `lib/stdlib/src/supervisor.erl::which_children/1` spec,
    /// lines 777-784.
    pub fn which_children(
        &mut self,
        sup_ref: Term,
    ) -> Result<Vec<ChildInfo>, SupervisorClientError> {
        let reply = self.0.run_rpc(encode_which_children_call(sup_ref))?;
        parse_which_children_reply(reply, "supervisor:which_children").map_err(Into::into)
    }

    /// Query `supervisor:which_child(SupRef, Id)` on OTP 28 or later.
    ///
    /// Returns `None` when the child identifier is not present.
    pub fn which_child(
        &mut self,
        sup_ref: Term,
        id: Term,
    ) -> Result<Option<ChildInfo>, SupervisorClientError> {
        let reply = self.0.run_rpc(encode_which_child_call(sup_ref, id))?;
        parse_which_child_reply(reply, "supervisor:which_child").map_err(Into::into)
    }

    /// Validate child specifications without starting a supervisor.
    pub fn check_childspecs(
        &mut self,
        child_specs: Term,
    ) -> Result<ChildSpecValidation, SupervisorClientError> {
        let reply = self.0.run_rpc(encode_check_childspecs_call(child_specs))?;
        parse_check_childspecs_reply(reply, "supervisor:check_childspecs").map_err(Into::into)
    }

    /// Validate child specifications for an `auto_shutdown` mode.
    pub fn check_childspecs_with_auto_shutdown(
        &mut self,
        child_specs: Term,
        auto_shutdown: AutoShutdown,
    ) -> Result<ChildSpecValidation, SupervisorClientError> {
        let reply = self
            .0
            .run_rpc(encode_check_childspecs_with_auto_shutdown_call(
                child_specs,
                auto_shutdown,
            ))?;
        parse_check_childspecs_reply(reply, "supervisor:check_childspecs").map_err(Into::into)
    }

    // ----- count_children -----

    /// Query `supervisor:count_children(SupRef)`.
    ///
    /// Returns [`ChildCounts`] with the four guaranteed counter fields.
    ///
    /// Reference: `lib/stdlib/src/supervisor.erl::count_children/1` spec,
    /// lines 822-830.
    pub fn count_children(&mut self, sup_ref: Term) -> Result<ChildCounts, SupervisorClientError> {
        let reply = self.0.run_rpc(encode_count_children_call(sup_ref))?;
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
    ) -> Result<Option<Term>, SupervisorClientError> {
        let reply = self.0.run_rpc(encode_get_childspec_call(sup_ref, id))?;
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
    pub fn get_callback_module(&mut self, pid: Pid) -> Result<Atom, SupervisorClientError> {
        let reply = self.0.run_rpc(encode_get_callback_module_call(pid))?;
        parse_get_callback_module_reply(reply, "supervisor:get_callback_module").map_err(Into::into)
    }

    // ----- restart_child -----

    /// **DESTRUCTIVE.** `supervisor:restart_child(SupRef, Id)`.
    ///
    /// Restarts a previously-terminated child by id. Returns
    /// `Ok(RestartChildOk { child, info })` -- `child` is `Some(pid)`
    /// when the restart produced a live process, or `None` when the
    /// child's start function returned `ignore` (`{ok, undefined}` on
    /// the wire; `supervisor.erl:1049-1054`). `info` is `Some(Term)`
    /// for the `{ok, Child, Info}` 3-tuple form, `None` for the
    /// `{ok, Child}` 2-tuple form. OTP's typed error reasons
    /// (`running`, `restarting`, `not_found`) and any term-shaped
    /// start-link failures surface via
    /// `SupervisorClientError::ChildMutationFailed { reason }`.
    ///
    /// Reference: `lib/stdlib/src/supervisor.erl::restart_child/2`.
    pub fn restart_child(
        &mut self,
        sup_ref: Term,
        id: Term,
    ) -> Result<RestartChildOk, SupervisorClientError> {
        let reply = self.0.run_rpc(encode_restart_child_call(sup_ref, id))?;
        parse_restart_child_reply(reply, "supervisor:restart_child").map_err(Into::into)
    }

    // ----- terminate_child -----

    /// **DESTRUCTIVE.** `supervisor:terminate_child(SupRef, Id)`.
    ///
    /// Terminates a running child by id. Returns `Ok(())` on the
    /// documented `ok` reply. Typed error reasons (`not_found`,
    /// `simple_one_for_one`) surface via
    /// `SupervisorClientError::ChildMutationFailed { reason }`.
    ///
    /// Reference: `lib/stdlib/src/supervisor.erl::terminate_child/2`.
    pub fn terminate_child(
        &mut self,
        sup_ref: Term,
        id: Term,
    ) -> Result<(), SupervisorClientError> {
        let reply = self.0.run_rpc(encode_terminate_child_call(sup_ref, id))?;
        parse_terminate_child_reply(reply, "supervisor:terminate_child").map_err(Into::into)
    }

    // ----- delete_child -----

    /// **DESTRUCTIVE.** `supervisor:delete_child(SupRef, Id)`.
    ///
    /// Removes a child spec by id. The child must already be stopped
    /// (call `terminate_child` first). Returns `Ok(())` on the
    /// documented `ok` reply. Typed error reasons (`running`,
    /// `restarting`, `not_found`, `simple_one_for_one`) surface via
    /// `SupervisorClientError::ChildMutationFailed { reason }`.
    ///
    /// Reference: `lib/stdlib/src/supervisor.erl::delete_child/2`.
    pub fn delete_child(&mut self, sup_ref: Term, id: Term) -> Result<(), SupervisorClientError> {
        let reply = self.0.run_rpc(encode_delete_child_call(sup_ref, id))?;
        parse_delete_child_reply(reply, "supervisor:delete_child").map_err(Into::into)
    }

    // ----- stop -----

    /// **DESTRUCTIVE.** Stop a supervisor and its process tree.
    ///
    /// Calls `supervisor:stop(SupRef)`, which uses reason `normal` and waits
    /// indefinitely. The call returns only after the supervisor has stopped.
    ///
    /// This operation requires an OTP 29 or later peer.
    pub fn stop(&mut self, sup_ref: Term) -> Result<(), SupervisorClientError> {
        let reply = self.0.run_rpc(encode_stop_call(sup_ref))?;
        parse_stop_reply(reply, "supervisor:stop").map_err(Into::into)
    }

    /// **DESTRUCTIVE.** Stop a supervisor with an explicit reason and timeout.
    ///
    /// Calls `supervisor:stop(SupRef, Reason, Timeout)`. `reason` is any
    /// Erlang term. `timeout` is a non-negative millisecond count or
    /// [`SupervisorTimeout::Infinity`]. The call returns only after the
    /// supervisor has stopped, or surfaces the peer's timeout exit as
    /// [`SupervisorClientError::BadRpc`].
    ///
    /// This operation requires an OTP 29 or later peer.
    pub fn stop_with_reason(
        &mut self,
        sup_ref: Term,
        reason: Term,
        timeout: SupervisorTimeout,
    ) -> Result<(), SupervisorClientError> {
        let reply = self
            .0
            .run_rpc(encode_stop_with_reason_call(sup_ref, reason, timeout))?;
        parse_stop_reply(reply, "supervisor:stop").map_err(Into::into)
    }

    // ----- start_child -----

    /// **DESTRUCTIVE.** `supervisor:start_child(SupRef, ChildSpecOrArgs)`.
    ///
    /// Dynamically adds a child specification and starts the corresponding
    /// child process. For `simple_one_for_one` supervisors, `child_spec_or_args`
    /// is a list of extra args appended to the existing spec's start args.
    ///
    /// `child_spec_or_args` is an open `Term`: the caller constructs the child
    /// spec (map form `#{id => ..., start => ...}` since OTP-18, or legacy
    /// 6-tuple for backward compat) or extra-args list. For the typed
    /// map-form builder see [`Self::start_child_typed`].
    ///
    /// Returns [`StartChildResult`] covering all five OTP reply shapes:
    /// - `Started { child }` -- `{ok, Pid | undefined}` (None = ignore case).
    /// - `StartedWithInfo { child, info }` -- `{ok, Pid | undefined, Info}`.
    /// - `AlreadyPresent` -- `{error, already_present}` (spec exists, no process).
    /// - `AlreadyStarted { child }` -- `{error, {already_started, Pid | undefined}}`.
    /// - `StartError { reason }` -- `{error, term()}` (start function failed).
    ///
    /// Wire-shape mismatches surface as
    /// `SupervisorClientError::UnexpectedReply`.
    ///
    /// Reference: `lib/stdlib/src/supervisor.erl::start_child/2`,
    /// lines 644-651; `startchild_ret/0` type, lines 607-608.
    pub fn start_child(
        &mut self,
        sup_ref: Term,
        child_spec_or_args: Term,
    ) -> Result<StartChildResult, SupervisorClientError> {
        let reply = self
            .0
            .run_rpc(encode_start_child_call(sup_ref, child_spec_or_args))?;
        parse_start_child_reply(reply, "supervisor:start_child").map_err(Into::into)
    }

    /// **DESTRUCTIVE.** `supervisor:start_child(SupRef, ChildSpec)` from a
    /// typed [`ChildSpec`] builder.
    ///
    /// Encodes `spec` to the OTP map form and delegates to the wire encoder.
    /// This is the typed companion to [`Self::start_child`]; both submit an
    /// identical RPC envelope -- the distinction is map-form builder vs
    /// raw-`Term` construction. Map-form only for v0.1; canonical since
    /// OTP-18. The raw-Term path remains for legacy 6-tuple or
    /// `simple_one_for_one` extra-arg lists.
    ///
    /// Returns [`StartChildResult`]; same reply shapes as [`Self::start_child`].
    ///
    /// Reference: `lib/stdlib/src/supervisor.erl::start_child/2`,
    /// lines 644-651; `child_spec()` type lines 410-421.
    pub fn start_child_typed(
        &mut self,
        sup_ref: Term,
        spec: &ChildSpec,
    ) -> Result<StartChildResult, SupervisorClientError> {
        let reply = self
            .0
            .run_rpc(encode_start_child_call_typed(sup_ref, spec))?;
        parse_start_child_reply(reply, "supervisor:start_child").map_err(Into::into)
    }
}
