//! `SysClient` connection type and RPC wrappers.

use std::time::Duration;

use crate::deps::erly_erldist::HandshakeIdentity;
use crate::deps::erly_erldist::PeerInfo;
use crate::deps::erly_erldist_blocking::{Adapter, ConnectOptions, DistConnection};
use crate::deps::erly_rpc::Rpc;
use crate::deps::erly_rpc_blocking::BlockingClient;
use crate::sys::{
    LogFlag, StatisticsFlag, SysTimeout, TraceFlag, encode_change_code_call, encode_get_log_call,
    encode_get_state_call, encode_get_status_call, encode_log_call, encode_no_debug_call,
    encode_remove_call, encode_resume_call, encode_statistics_call, encode_suspend_call,
    encode_terminate_call, encode_trace_call, encode_trace_with_timeout_call,
    parse_change_code_reply, parse_get_log_reply, parse_get_state_reply, parse_get_status_reply,
    parse_log_reply, parse_no_debug_reply, parse_remove_reply, parse_resume_reply,
    parse_statistics_reply, parse_suspend_reply, parse_terminate_reply, parse_trace_reply,
};
use erly_etf::Term;
use erly_symbols::{Atom, NodeName};

use crate::sys::blocking::error::SysClientError;

/// A live connection to a remote BEAM node for querying `sys` state.
///
/// Wraps `sys:get_status/1`, `sys:get_state/1`, `sys:log/2`, and
/// `sys:statistics/2` via the BEAM distribution protocol.
///
/// A thin newtype over the shared [`BlockingClient`] (which owns the adapter,
/// the RPC correlation state machine, and the per-call timeout); this type
/// adds the typed `sys` query surface. Generic over the control-plane adapter
/// so tests can substitute a recording mock; production code uses the default
/// [`DistConnection`] adapter via [`SysClient::connect`].
pub struct SysClient<A: Adapter = DistConnection>(BlockingClient<A, SysClientError>);

impl SysClient<DistConnection> {
    /// Connect to a remote BEAM node and prepare for `sys` queries.
    ///
    /// Performs the full EPMD lookup + dist handshake via
    /// [`erly_dist::blocking::connect`], then synthesises the local
    /// caller identity for the [`Rpc`] state machine.
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, SysClientError> {
        BlockingClient::connect(local, peer, cookie, options).map(Self)
    }
}

impl<A: Adapter> SysClient<A> {
    /// Build a `SysClient` from caller-supplied parts.
    ///
    /// Takes ownership of one already-authenticated
    /// `(adapter, rpc, peer_info)` triple to wire a non-default
    /// transport (TLS, bespoke) without re-running EPMD lookup + dist
    /// handshake. `peer_info` from the `connect` route is the
    /// handshake-validated remote identity; here it is caller-supplied
    /// and stored as-is. Also the entry point tests use to drive
    /// the lifecycle through a recording `dreamvm_test_support::otp_harness::mock::MockAdapter`.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self(BlockingClient::with_adapter(adapter, rpc, peer_info))
    }

    /// The per-call RPC timeout (the round-trip deadline each query waits
    /// for a reply before returning [`SysClientError::RpcTimeout`]).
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

    /// Explicit close. Equivalent to letting `SysClient` drop; surfaced for
    /// symmetry with `erly_dist::blocking::DistConnection`.
    pub fn close(self) {
        self.0.close();
    }

    // ----- get_status -----

    /// Query `sys:get_status(Name)`.
    ///
    /// Returns a [`SysStatus`] with the pid, callback module, sys-state,
    /// parent, and opaque `pdict`, `debug`, `misc` payloads.
    ///
    /// `name` is an arbitrary `term()` per `sys:name()` (sys.erl lines
    /// 102-104). Use [`crate::sys::name_local`] or [`crate::sys::name_pid`]
    /// for the two most common forms.
    ///
    /// Reference: `lib/stdlib/src/sys.erl::get_status/1`, lines 296-305.
    ///
    /// [`SysStatus`]: crate::sys::SysStatus
    pub fn get_status(&mut self, name: Term) -> Result<crate::sys::SysStatus, SysClientError> {
        let reply = self.0.run_rpc(encode_get_status_call(name))?;
        parse_get_status_reply(reply, "sys:get_status").map_err(Into::into)
    }

    /// Query `sys:get_status(Name, Timeout)`.
    pub fn get_status_with_timeout(
        &mut self,
        name: Term,
        timeout: SysTimeout,
    ) -> Result<crate::sys::SysStatus, SysClientError> {
        let reply = self
            .0
            .run_rpc(crate::sys::encode_get_status_with_timeout_call(
                name, timeout,
            ))?;
        parse_get_status_reply(reply, "sys:get_status").map_err(Into::into)
    }

    /// Sequentially dispatches `get_status` against each owned name;
    /// per-entry errors are isolated in the returned `Vec` rather than
    /// aborting the batch.
    ///
    /// OTP exposes no batched operation, so the implementation is a blocking
    /// sequential loop over the existing [`get_status`] method. A failure on
    /// one entry (e.g. `{badrpc, noproc}` for a dead process) is stored in
    /// that slot and iteration continues; the caller receives one `Result`
    /// per input name. The iterator yields owned [`Term`] values so names can
    /// move into the request encoder without deep cloning.
    ///
    /// [`get_status`]: SysClient::get_status
    pub fn get_status_many<I>(
        &mut self,
        names: I,
    ) -> Vec<Result<crate::sys::SysStatus, SysClientError>>
    where
        I: IntoIterator<Item = Term>,
    {
        names
            .into_iter()
            .map(|name| self.get_status(name))
            .collect()
    }

    // ----- get_state -----

    /// Query `sys:get_state(Name)`.
    ///
    /// Returns the callback module's state as an opaque `Term`. The exact
    /// shape varies per OTP behaviour: gen_server returns the callback state,
    /// gen_statem returns `{CurrentState, Data}`, gen_event returns a list of
    /// per-handler state tuples.
    ///
    /// OTP permits any state term, including `{badrpc, Reason}`. Legacy rex
    /// uses that same shape for remote failures, so this method returns such
    /// a reply as state rather than guessing which meaning the peer intended.
    /// Transport failures detected by the RPC driver remain typed errors.
    ///
    /// Reference: `lib/stdlib/src/sys.erl::get_state/1`, lines 336-345.
    pub fn get_state(&mut self, name: Term) -> Result<Term, SysClientError> {
        let reply = self.0.run_rpc(encode_get_state_call(name))?;
        parse_get_state_reply(reply, "sys:get_state").map_err(Into::into)
    }

    /// Query `sys:get_state(Name, Timeout)`.
    pub fn get_state_with_timeout(
        &mut self,
        name: Term,
        timeout: SysTimeout,
    ) -> Result<Term, SysClientError> {
        let reply = self
            .0
            .run_rpc(crate::sys::encode_get_state_with_timeout_call(
                name, timeout,
            ))?;
        parse_get_state_reply(reply, "sys:get_state").map_err(Into::into)
    }

    // ----- log -----

    /// Query `sys:log(Name, Flag)`.
    ///
    /// Returns [`LogReply::Ok`] for the `On`, `OnLast`, `Off`, and `Print`
    /// flags; returns [`LogReply::Events`] (the list of recorded
    /// `system_event()` terms) for the `Get` flag.
    ///
    /// Reference: `lib/stdlib/src/sys.erl::log/2`, lines 570-577.
    ///
    /// [`LogReply::Ok`]: crate::sys::LogReply::Ok
    /// [`LogReply::Events`]: crate::sys::LogReply::Events
    pub fn log(
        &mut self,
        name: Term,
        flag: LogFlag,
    ) -> Result<crate::sys::LogReply, SysClientError> {
        let reply = self.0.run_rpc(encode_log_call(name, flag))?;
        parse_log_reply(reply, "sys:log").map_err(Into::into)
    }

    /// Query `sys:log(Name, Flag, Timeout)`.
    pub fn log_with_timeout(
        &mut self,
        name: Term,
        flag: LogFlag,
        timeout: SysTimeout,
    ) -> Result<crate::sys::LogReply, SysClientError> {
        let reply = self.0.run_rpc(crate::sys::encode_log_with_timeout_call(
            name, flag, timeout,
        ))?;
        parse_log_reply(reply, "sys:log").map_err(Into::into)
    }

    /// Enable or disable `sys` event tracing on the target process.
    ///
    /// Traced events are formatted by the target and printed to its
    /// `standard_io`. Returns `Ok(())` for OTP's `ok` reply.
    pub fn trace(&mut self, name: Term, flag: TraceFlag) -> Result<(), SysClientError> {
        let reply = self.0.run_rpc(encode_trace_call(name, flag))?;
        parse_trace_reply(reply, "sys:trace").map_err(Into::into)
    }

    /// Enable or disable tracing with an explicit peer-side timeout.
    pub fn trace_with_timeout(
        &mut self,
        name: Term,
        flag: TraceFlag,
        timeout: SysTimeout,
    ) -> Result<(), SysClientError> {
        let reply = self
            .0
            .run_rpc(encode_trace_with_timeout_call(name, flag, timeout))?;
        parse_trace_reply(reply, "sys:trace").map_err(Into::into)
    }

    /// Extract logged events from an opaque `sys` debug structure.
    ///
    /// Pass [`crate::sys::SysStatus::debug`] from [`Self::get_status`].
    /// This wraps OTP's process-implementation utility `sys:get_log/1`;
    /// the argument is not a process name.
    pub fn get_log(&mut self, debug: Term) -> Result<Vec<Term>, SysClientError> {
        let reply = self.0.run_rpc(encode_get_log_call(debug))?;
        parse_get_log_reply(reply, "sys:get_log").map_err(Into::into)
    }

    // ----- statistics -----

    /// Query `sys:statistics(Name, Flag)`.
    ///
    /// Returns [`StatisticsReply::Ok`] for the `On` and `Off` flags;
    /// [`StatisticsReply::NoStatistics`] when `Get` is called but stats are
    /// not enabled; [`StatisticsReply::Stats`] with the five-field
    /// [`Statistics`] struct when `Get` is called with stats enabled.
    ///
    /// Reference: `lib/stdlib/src/sys.erl::statistics/2`, lines 639-652.
    ///
    /// [`StatisticsReply::Ok`]: crate::sys::StatisticsReply::Ok
    /// [`StatisticsReply::NoStatistics`]: crate::sys::StatisticsReply::NoStatistics
    /// [`StatisticsReply::Stats`]: crate::sys::StatisticsReply::Stats
    /// [`Statistics`]: crate::sys::Statistics
    pub fn statistics(
        &mut self,
        name: Term,
        flag: StatisticsFlag,
    ) -> Result<crate::sys::StatisticsReply, SysClientError> {
        let reply = self.0.run_rpc(encode_statistics_call(name, flag))?;
        parse_statistics_reply(reply, "sys:statistics").map_err(Into::into)
    }

    /// Query `sys:statistics(Name, Flag, Timeout)`.
    pub fn statistics_with_timeout(
        &mut self,
        name: Term,
        flag: StatisticsFlag,
        timeout: SysTimeout,
    ) -> Result<crate::sys::StatisticsReply, SysClientError> {
        let reply = self
            .0
            .run_rpc(crate::sys::encode_statistics_with_timeout_call(
                name, flag, timeout,
            ))?;
        parse_statistics_reply(reply, "sys:statistics").map_err(Into::into)
    }

    // ----- suspend -----

    /// **DESTRUCTIVE.** `sys:suspend(Name)`.
    ///
    /// Suspends the target sys-behaviour process. While suspended the
    /// process only handles system messages (introspection, resume,
    /// terminate); normal mailbox traffic queues. Returns `Ok(())` on
    /// the documented `ok` reply.
    ///
    /// Trust note: this mutates peer-side state. The change persists
    /// until a matching `resume` lands. If the caller crashes between
    /// `suspend` and `resume`, the peer process stays suspended; OTP
    /// has no built-in dead-man's-switch for this verb. Composers that
    /// want recovery should pair this with their own monitoring.
    pub fn suspend(&mut self, name: Term) -> Result<(), SysClientError> {
        let reply = self.0.run_rpc(encode_suspend_call(name))?;
        parse_suspend_reply(reply, "sys:suspend").map_err(Into::into)
    }

    /// Suspend with an explicit peer-side timeout.
    pub fn suspend_with_timeout(
        &mut self,
        name: Term,
        timeout: SysTimeout,
    ) -> Result<(), SysClientError> {
        let reply = self
            .0
            .run_rpc(crate::sys::encode_suspend_with_timeout_call(name, timeout))?;
        parse_suspend_reply(reply, "sys:suspend").map_err(Into::into)
    }

    // ----- resume -----

    /// **DESTRUCTIVE.** `sys:resume(Name)`.
    ///
    /// Resumes a previously-suspended sys-behaviour process. Returns
    /// `Ok(())` on the documented `ok` reply. Calling `resume` on a
    /// process that is not currently suspended is a no-op at the OTP
    /// level (the operation returns `ok` either way).
    pub fn resume(&mut self, name: Term) -> Result<(), SysClientError> {
        let reply = self.0.run_rpc(encode_resume_call(name))?;
        parse_resume_reply(reply, "sys:resume").map_err(Into::into)
    }

    /// Resume with an explicit peer-side timeout.
    pub fn resume_with_timeout(
        &mut self,
        name: Term,
        timeout: SysTimeout,
    ) -> Result<(), SysClientError> {
        let reply = self
            .0
            .run_rpc(crate::sys::encode_resume_with_timeout_call(name, timeout))?;
        parse_resume_reply(reply, "sys:resume").map_err(Into::into)
    }

    // ----- terminate -----

    /// **DESTRUCTIVE.** `sys:terminate(Name, Reason)`.
    ///
    /// Orders the target process to terminate with `Reason`. Termination is
    /// asynchronous: OTP returns `Ok(())` once the terminate message has
    /// been delivered, not once the process has actually exited -- there is
    /// no guarantee of the latter by the time this call returns.
    ///
    /// `reason` is an arbitrary `term()`; no fun is involved, so this call
    /// crosses the RPC wire cleanly (unlike `replace_state` / `install`,
    /// which are out of domain for that reason).
    ///
    /// Reference: `lib/stdlib/src/sys.erl::terminate/2`, lines 547-551.
    pub fn terminate(&mut self, name: Term, reason: Term) -> Result<(), SysClientError> {
        let reply = self.0.run_rpc(encode_terminate_call(name, reason))?;
        parse_terminate_reply(reply, "sys:terminate").map_err(Into::into)
    }

    /// Terminate with an explicit peer-side timeout.
    pub fn terminate_with_timeout(
        &mut self,
        name: Term,
        reason: Term,
        timeout: SysTimeout,
    ) -> Result<(), SysClientError> {
        let reply = self
            .0
            .run_rpc(crate::sys::encode_terminate_with_timeout_call(
                name, reason, timeout,
            ))?;
        parse_terminate_reply(reply, "sys:terminate").map_err(Into::into)
    }

    // ----- no_debug -----

    /// **DESTRUCTIVE.** `sys:no_debug(Name)`.
    ///
    /// Cancels all debugging for the target process: any debug function
    /// installed via `sys:install/2,3`, and any state set up by `log`,
    /// `trace`, or `statistics`. Returns `Ok(())` on the documented `ok`
    /// reply.
    ///
    /// Reference: `lib/stdlib/src/sys.erl::no_debug/1`, lines 673-676.
    pub fn no_debug(&mut self, name: Term) -> Result<(), SysClientError> {
        let reply = self.0.run_rpc(encode_no_debug_call(name))?;
        parse_no_debug_reply(reply, "sys:no_debug").map_err(Into::into)
    }

    /// Cancel debugging with an explicit peer-side timeout.
    pub fn no_debug_with_timeout(
        &mut self,
        name: Term,
        timeout: SysTimeout,
    ) -> Result<(), SysClientError> {
        let reply = self
            .0
            .run_rpc(crate::sys::encode_no_debug_with_timeout_call(name, timeout))?;
        parse_no_debug_reply(reply, "sys:no_debug").map_err(Into::into)
    }

    // ----- change_code -----

    /// **DESTRUCTIVE.** `sys:change_code(Name, Module, OldVsn, Extra)`.
    ///
    /// Tells the target process to hot-code-swap via
    /// `Module:system_code_change/4` on the peer. The target must already
    /// be suspended (see [`SysClient::suspend`]) for the peer to accept the
    /// change; OTP does not enforce this from the caller side.
    ///
    /// Returns `Ok(())` on the documented `ok` reply;
    /// `Err(SysClientError::ChangeCodeFailed)` on the documented
    /// `{error, Reason}` reply (an arbitrary term the callback's
    /// `system_code_change/4` returned).
    ///
    /// Reference: `lib/stdlib/src/sys.erl::change_code/4`, lines 517-524.
    pub fn change_code(
        &mut self,
        name: Term,
        module: Atom,
        old_vsn: Term,
        extra: Term,
    ) -> Result<(), SysClientError> {
        let reply = self
            .0
            .run_rpc(encode_change_code_call(name, module, old_vsn, extra))?;
        parse_change_code_reply(reply, "sys:change_code").map_err(Into::into)
    }

    /// Change code with an explicit peer-side timeout.
    pub fn change_code_with_timeout(
        &mut self,
        name: Term,
        module: Atom,
        old_vsn: Term,
        extra: Term,
        timeout: SysTimeout,
    ) -> Result<(), SysClientError> {
        let reply = self
            .0
            .run_rpc(crate::sys::encode_change_code_with_timeout_call(
                name, module, old_vsn, extra, timeout,
            ))?;
        parse_change_code_reply(reply, "sys:change_code").map_err(Into::into)
    }

    // ----- remove -----

    /// **DESTRUCTIVE.** `sys:remove(Name, FuncOrFuncId)`.
    ///
    /// Removes a previously-installed debug function from the target
    /// process. Returns `Ok(())` on the documented `ok` reply.
    ///
    /// OTP's spec is `Func | FuncId` where `Func :: dbg_fun()`. OTP
    /// matches the value against the installed debug functions, so pass
    /// the same fun that was installed or the `FuncId` it was installed
    /// under. An external fun (`fun M:F/A`) round-trips over ETF as an
    /// `Export` term the peer resolves to the same fun (installed funs
    /// are visible in [`SysStatus::debug`](crate::sys::SysStatus::debug));
    /// the `FuncId` is matched against the debug list. The encoder does
    /// not constrain the shape.
    ///
    /// Reference: `lib/stdlib/src/sys.erl::remove/2`, lines 724-730.
    pub fn remove(&mut self, name: Term, func_or_func_id: Term) -> Result<(), SysClientError> {
        let reply = self.0.run_rpc(encode_remove_call(name, func_or_func_id))?;
        parse_remove_reply(reply, "sys:remove").map_err(Into::into)
    }

    /// Remove a debug function with an explicit peer-side timeout.
    pub fn remove_with_timeout(
        &mut self,
        name: Term,
        func_or_func_id: Term,
        timeout: SysTimeout,
    ) -> Result<(), SysClientError> {
        let reply = self.0.run_rpc(crate::sys::encode_remove_with_timeout_call(
            name,
            func_or_func_id,
            timeout,
        ))?;
        parse_remove_reply(reply, "sys:remove").map_err(Into::into)
    }
}
