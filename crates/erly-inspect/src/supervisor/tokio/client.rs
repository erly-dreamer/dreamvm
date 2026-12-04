//! `SupervisorClient` connection type and async BIF wrappers.

use std::time::Duration;

use crate::deps::erly_erldist::{AsyncAdapter, HandshakeIdentity, PeerInfo};
use crate::deps::erly_rpc::{LocalCaller, Rpc};
use crate::deps::erly_rpc_tokio::{AsyncClient, ShutdownResult};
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

use crate::supervisor::tokio::error::SupervisorClientError;

/// An async connection to a remote BEAM node for querying `supervisor` state.
///
/// Wraps `supervisor:which_children/1`, `supervisor:count_children/1`,
/// `supervisor:get_childspec/2`, `supervisor:get_callback_module/1`,
/// `supervisor:restart_child/2`, `supervisor:terminate_child/2`,
/// `supervisor:delete_child/2`, and `supervisor:start_child/2` via the BEAM
/// distribution protocol.
///
/// A thin newtype over [`AsyncClient`] (which owns the adapter task, the RPC
/// correlation state machine, and the per-call timeout); this type adds the
/// typed supervisor query and mutation surface. Generic over the control-plane
/// adapter so tests can substitute a recording mock; production code uses the
/// default [`erly_dist::tokio::DistConnection`] adapter via
/// [`SupervisorClient::connect`].
pub struct SupervisorClient<A: AsyncAdapter + Send + 'static>(
    AsyncClient<A, SupervisorClientError>,
    PeerInfo,
);

impl SupervisorClient<crate::deps::erly_erldist_tokio::DistConnection> {
    /// Connect to a remote BEAM node and prepare for `supervisor` queries.
    ///
    /// Performs the full EPMD lookup + dist handshake via
    /// [`erly_dist::tokio::connect`], then synthesises the local
    /// caller identity for the RPC state machine. A zero creation is
    /// rejected before any network I/O.
    pub async fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &crate::deps::erly_erldist_tokio::ConnectOptions,
    ) -> Result<Self, SupervisorClientError> {
        let lc = LocalCaller::try_from(local).map_err(SupervisorClientError::ZeroCreation)?;
        let conn = crate::deps::erly_erldist_tokio::connect(local, peer, cookie, options)
            .await
            .map_err(SupervisorClientError::Connect)?;
        let peer_info = conn.peer().clone();
        let rpc = Rpc::new(lc, false);
        let inner = AsyncClient::spawn(conn, rpc);
        Ok(Self(inner, peer_info))
    }
}

impl<A: AsyncAdapter + Send + 'static> SupervisorClient<A> {
    /// Build a `SupervisorClient` from caller-supplied parts.
    ///
    /// Constructor for sharing an existing adapter across
    /// multiple BIF families or wiring a non-default transport (TLS,
    /// bespoke). Bypasses [`SupervisorClient::connect`] when the caller
    /// already holds an authenticated `(adapter, rpc, peer_info)`
    /// triple -- chain several client constructors on a single
    /// connection without re-running EPMD lookup + dist handshake.
    /// Also the entry point tests use to drive the lifecycle through
    /// a recording `dreamvm_test_support::otp_harness::mock_async::MockAsyncAdapter`.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self(AsyncClient::spawn(adapter, rpc), peer_info)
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
        &self.1
    }

    /// Graceful shutdown of the async driver task.
    ///
    /// Returns [`ShutdownResult`] so callers can observe whether the driver
    /// task exited cleanly (`clean: true`) or panicked (`clean: false`).
    /// Callers who do not care can use `let _ = client.close().await`.
    pub async fn close(self) -> ShutdownResult {
        self.0.shutdown().await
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
    pub async fn which_children(
        &self,
        sup_ref: Term,
    ) -> Result<Vec<ChildInfo>, SupervisorClientError> {
        let reply = self.0.run_rpc(encode_which_children_call(sup_ref)).await?;
        parse_which_children_reply(reply, "supervisor:which_children").map_err(Into::into)
    }

    /// Query `supervisor:which_child(SupRef, Id)` on OTP 28 or later.
    ///
    /// Returns `None` when the child identifier is not present.
    pub async fn which_child(
        &self,
        sup_ref: Term,
        id: Term,
    ) -> Result<Option<ChildInfo>, SupervisorClientError> {
        let reply = self.0.run_rpc(encode_which_child_call(sup_ref, id)).await?;
        parse_which_child_reply(reply, "supervisor:which_child").map_err(Into::into)
    }

    /// Validate child specifications without starting a supervisor.
    pub async fn check_childspecs(
        &self,
        child_specs: Term,
    ) -> Result<ChildSpecValidation, SupervisorClientError> {
        let reply = self
            .0
            .run_rpc(encode_check_childspecs_call(child_specs))
            .await?;
        parse_check_childspecs_reply(reply, "supervisor:check_childspecs").map_err(Into::into)
    }

    /// Validate child specifications for an `auto_shutdown` mode.
    pub async fn check_childspecs_with_auto_shutdown(
        &self,
        child_specs: Term,
        auto_shutdown: AutoShutdown,
    ) -> Result<ChildSpecValidation, SupervisorClientError> {
        let reply = self
            .0
            .run_rpc(encode_check_childspecs_with_auto_shutdown_call(
                child_specs,
                auto_shutdown,
            ))
            .await?;
        parse_check_childspecs_reply(reply, "supervisor:check_childspecs").map_err(Into::into)
    }

    // ----- count_children -----

    /// Query `supervisor:count_children(SupRef)`.
    ///
    /// Returns [`ChildCounts`] with the four guaranteed counter fields.
    ///
    /// Reference: `lib/stdlib/src/supervisor.erl::count_children/1` spec,
    /// lines 822-830.
    pub async fn count_children(
        &self,
        sup_ref: Term,
    ) -> Result<ChildCounts, SupervisorClientError> {
        let reply = self.0.run_rpc(encode_count_children_call(sup_ref)).await?;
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
    pub async fn get_childspec(
        &self,
        sup_ref: Term,
        id: Term,
    ) -> Result<Option<Term>, SupervisorClientError> {
        let reply = self
            .0
            .run_rpc(encode_get_childspec_call(sup_ref, id))
            .await?;
        parse_get_childspec_reply(reply, "supervisor:get_childspec").map_err(Into::into)
    }

    // ----- get_callback_module -----

    /// Query `supervisor:get_callback_module(Pid)`.
    ///
    /// Returns the supervisor's callback module as a bare `Atom`.
    ///
    /// Reference: `lib/stdlib/src/supervisor.erl::get_callback_module/1`
    /// spec, lines 917-929.
    pub async fn get_callback_module(&self, pid: Pid) -> Result<Atom, SupervisorClientError> {
        let reply = self.0.run_rpc(encode_get_callback_module_call(pid)).await?;
        parse_get_callback_module_reply(reply, "supervisor:get_callback_module").map_err(Into::into)
    }

    // ----- restart_child -----

    /// **DESTRUCTIVE.** `supervisor:restart_child(SupRef, Id)`.
    ///
    /// Reference: `lib/stdlib/src/supervisor.erl::restart_child/2`.
    pub async fn restart_child(
        &self,
        sup_ref: Term,
        id: Term,
    ) -> Result<RestartChildOk, SupervisorClientError> {
        let reply = self
            .0
            .run_rpc(encode_restart_child_call(sup_ref, id))
            .await?;
        parse_restart_child_reply(reply, "supervisor:restart_child").map_err(Into::into)
    }

    // ----- terminate_child -----

    /// **DESTRUCTIVE.** `supervisor:terminate_child(SupRef, Id)`.
    ///
    /// Reference: `lib/stdlib/src/supervisor.erl::terminate_child/2`.
    pub async fn terminate_child(
        &self,
        sup_ref: Term,
        id: Term,
    ) -> Result<(), SupervisorClientError> {
        let reply = self
            .0
            .run_rpc(encode_terminate_child_call(sup_ref, id))
            .await?;
        parse_terminate_child_reply(reply, "supervisor:terminate_child").map_err(Into::into)
    }

    // ----- delete_child -----

    /// **DESTRUCTIVE.** `supervisor:delete_child(SupRef, Id)`.
    ///
    /// Reference: `lib/stdlib/src/supervisor.erl::delete_child/2`.
    pub async fn delete_child(&self, sup_ref: Term, id: Term) -> Result<(), SupervisorClientError> {
        let reply = self
            .0
            .run_rpc(encode_delete_child_call(sup_ref, id))
            .await?;
        parse_delete_child_reply(reply, "supervisor:delete_child").map_err(Into::into)
    }

    // ----- stop -----

    /// **DESTRUCTIVE.** Stop a supervisor and its process tree.
    ///
    /// Calls `supervisor:stop(SupRef)`, which uses reason `normal` and waits
    /// indefinitely. The call returns only after the supervisor has stopped.
    ///
    /// This operation requires an OTP 29 or later peer.
    pub async fn stop(&self, sup_ref: Term) -> Result<(), SupervisorClientError> {
        let reply = self.0.run_rpc(encode_stop_call(sup_ref)).await?;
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
    pub async fn stop_with_reason(
        &self,
        sup_ref: Term,
        reason: Term,
        timeout: SupervisorTimeout,
    ) -> Result<(), SupervisorClientError> {
        let reply = self
            .0
            .run_rpc(encode_stop_with_reason_call(sup_ref, reason, timeout))
            .await?;
        parse_stop_reply(reply, "supervisor:stop").map_err(Into::into)
    }

    // ----- start_child -----

    /// **DESTRUCTIVE.** `supervisor:start_child(SupRef, ChildSpecOrArgs)`.
    ///
    /// Reference: `lib/stdlib/src/supervisor.erl::start_child/2`.
    pub async fn start_child(
        &self,
        sup_ref: Term,
        child_spec_or_args: Term,
    ) -> Result<StartChildResult, SupervisorClientError> {
        let reply = self
            .0
            .run_rpc(encode_start_child_call(sup_ref, child_spec_or_args))
            .await?;
        parse_start_child_reply(reply, "supervisor:start_child").map_err(Into::into)
    }

    /// **DESTRUCTIVE.** `supervisor:start_child(SupRef, ChildSpec)` from a
    /// typed [`ChildSpec`] builder.
    ///
    /// Encodes `spec` to OTP's map form. Use [`Self::start_child`] for a
    /// legacy tuple-form child specification or `simple_one_for_one`
    /// extra-argument list.
    ///
    /// Reference: `lib/stdlib/src/supervisor.erl::start_child/2`.
    pub async fn start_child_typed(
        &self,
        sup_ref: Term,
        spec: &ChildSpec,
    ) -> Result<StartChildResult, SupervisorClientError> {
        let reply = self
            .0
            .run_rpc(encode_start_child_call_typed(sup_ref, spec))
            .await?;
        parse_start_child_reply(reply, "supervisor:start_child").map_err(Into::into)
    }
}
