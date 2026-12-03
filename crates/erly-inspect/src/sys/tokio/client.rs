//! `SysTokioClient` connection type and async RPC wrappers.

use std::time::Duration;

use crate::deps::erly_erldist::{AsyncAdapter, HandshakeIdentity, PeerInfo};
use crate::deps::erly_rpc::{LocalCaller, Rpc};
use crate::deps::erly_rpc_tokio::{AsyncClient, ShutdownResult};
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

use crate::sys::tokio::error::SysTokioClientError;

/// An async connection to a remote BEAM node for querying `sys` state.
///
/// Wraps `sys:get_status/1`, `sys:get_state/1`, `sys:log/2`, and
/// `sys:statistics/2` (plus the lifecycle and debug-state mutation verbs)
/// via the BEAM distribution protocol.
///
/// A thin newtype over [`AsyncClient`] (which owns the adapter task, the RPC
/// correlation state machine, and the per-call timeout); this type adds the
/// typed `sys` query and mutation surface. Generic over the control-plane
/// adapter so tests can substitute a recording mock; production code uses the
/// default [`erly_dist::tokio::DistConnection`] adapter via
/// [`SysTokioClient::connect`].
pub struct SysTokioClient<A: AsyncAdapter + Send + 'static>(
    AsyncClient<A, SysTokioClientError>,
    PeerInfo,
);

impl SysTokioClient<crate::deps::erly_erldist_tokio::DistConnection> {
    /// Connect to a remote BEAM node and prepare for `sys` queries.
    ///
    /// Validates the local caller identity before network I/O, then performs
    /// the full EPMD lookup + dist handshake via
    /// [`erly_dist::tokio::connect`].
    pub async fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &crate::deps::erly_erldist_tokio::ConnectOptions,
    ) -> Result<Self, SysTokioClientError> {
        let lc = LocalCaller::try_from(local).map_err(SysTokioClientError::ZeroCreation)?;
        let conn = crate::deps::erly_erldist_tokio::connect(local, peer, cookie, options)
            .await
            .map_err(SysTokioClientError::Connect)?;
        let peer_info = conn.peer().clone();
        let rpc = Rpc::new(lc, false);
        let inner = AsyncClient::spawn(conn, rpc);
        Ok(Self(inner, peer_info))
    }
}

impl<A: AsyncAdapter + Send + 'static> SysTokioClient<A> {
    /// Build a `SysTokioClient` from caller-supplied parts.
    ///
    /// Takes ownership of one already-authenticated
    /// `(adapter, rpc, peer_info)` triple to wire a non-default
    /// transport (TLS, bespoke) without re-running EPMD lookup + dist
    /// handshake. `peer_info` from the `connect` route is the
    /// handshake-validated remote identity; here it is caller-supplied
    /// and stored as-is. Also the entry point tests use to drive
    /// the lifecycle through a recording
    /// `dreamvm_test_support::otp_harness::mock_async::MockAsyncAdapter`.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self(AsyncClient::spawn(adapter, rpc), peer_info)
    }

    /// The per-call RPC timeout (the round-trip deadline each query waits
    /// for a reply before returning [`SysTokioClientError::RpcTimeout`]).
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
    pub async fn get_status(
        &self,
        name: Term,
    ) -> Result<crate::sys::SysStatus, SysTokioClientError> {
        let reply = self.0.run_rpc(encode_get_status_call(name)).await?;
        parse_get_status_reply(reply, "sys:get_status").map_err(Into::into)
    }

    /// Query `sys:get_status(Name, Timeout)`.
    pub async fn get_status_with_timeout(
        &self,
        name: Term,
        timeout: SysTimeout,
    ) -> Result<crate::sys::SysStatus, SysTokioClientError> {
        let reply = self
            .0
            .run_rpc(crate::sys::encode_get_status_with_timeout_call(
                name, timeout,
            ))
            .await?;
        parse_get_status_reply(reply, "sys:get_status").map_err(Into::into)
    }

    /// Sequentially dispatches `get_status` against each owned name;
    /// per-entry errors are isolated in the returned `Vec` rather than
    /// aborting the batch.
    ///
    /// OTP exposes no batched operation, so the implementation is a sequential
    /// `await` loop over the existing [`get_status`] method. A failure on
    /// one entry (e.g. `{badrpc, noproc}` for a dead process) is stored in
    /// that slot and iteration continues; the caller receives one `Result`
    /// per input name. The iterator yields owned [`Term`] values so names can
    /// move into the request encoder without deep cloning.
    ///
    /// [`get_status`]: SysTokioClient::get_status
    pub async fn get_status_many<I>(
        &self,
        names: I,
    ) -> Vec<Result<crate::sys::SysStatus, SysTokioClientError>>
    where
        I: IntoIterator<Item = Term>,
    {
        let names = names.into_iter();
        let mut out = Vec::with_capacity(names.size_hint().0);
        for name in names {
            out.push(self.get_status(name).await);
        }
        out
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
    pub async fn get_state(&self, name: Term) -> Result<Term, SysTokioClientError> {
        let reply = self.0.run_rpc(encode_get_state_call(name)).await?;
        parse_get_state_reply(reply, "sys:get_state").map_err(Into::into)
    }

    /// Query `sys:get_state(Name, Timeout)`.
    pub async fn get_state_with_timeout(
        &self,
        name: Term,
        timeout: SysTimeout,
    ) -> Result<Term, SysTokioClientError> {
        let reply = self
            .0
            .run_rpc(crate::sys::encode_get_state_with_timeout_call(
                name, timeout,
            ))
            .await?;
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
    pub async fn log(
        &self,
        name: Term,
        flag: LogFlag,
    ) -> Result<crate::sys::LogReply, SysTokioClientError> {
        let reply = self.0.run_rpc(encode_log_call(name, flag)).await?;
        parse_log_reply(reply, "sys:log").map_err(Into::into)
    }

    /// Query `sys:log(Name, Flag, Timeout)`.
    pub async fn log_with_timeout(
        &self,
        name: Term,
        flag: LogFlag,
        timeout: SysTimeout,
    ) -> Result<crate::sys::LogReply, SysTokioClientError> {
        let reply = self
            .0
            .run_rpc(crate::sys::encode_log_with_timeout_call(
                name, flag, timeout,
            ))
            .await?;
        parse_log_reply(reply, "sys:log").map_err(Into::into)
    }

    /// Enable or disable `sys` event tracing on the target process.
    ///
    /// Traced events are formatted by the target and printed to its
    /// `standard_io`. Returns `Ok(())` for OTP's `ok` reply.
    pub async fn trace(&self, name: Term, flag: TraceFlag) -> Result<(), SysTokioClientError> {
        let reply = self.0.run_rpc(encode_trace_call(name, flag)).await?;
        parse_trace_reply(reply, "sys:trace").map_err(Into::into)
    }

    /// Enable or disable tracing with an explicit peer-side timeout.
    pub async fn trace_with_timeout(
        &self,
        name: Term,
        flag: TraceFlag,
        timeout: SysTimeout,
    ) -> Result<(), SysTokioClientError> {
        let reply = self
            .0
            .run_rpc(encode_trace_with_timeout_call(name, flag, timeout))
            .await?;
        parse_trace_reply(reply, "sys:trace").map_err(Into::into)
    }

    /// Extract logged events from an opaque `sys` debug structure.
    ///
    /// Pass [`crate::sys::SysStatus::debug`] from [`Self::get_status`].
    /// This wraps OTP's process-implementation utility `sys:get_log/1`;
    /// the argument is not a process name.
    pub async fn get_log(&self, debug: Term) -> Result<Vec<Term>, SysTokioClientError> {
        let reply = self.0.run_rpc(encode_get_log_call(debug)).await?;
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
    pub async fn statistics(
        &self,
        name: Term,
        flag: StatisticsFlag,
    ) -> Result<crate::sys::StatisticsReply, SysTokioClientError> {
        let reply = self.0.run_rpc(encode_statistics_call(name, flag)).await?;
        parse_statistics_reply(reply, "sys:statistics").map_err(Into::into)
    }

    /// Query `sys:statistics(Name, Flag, Timeout)`.
    pub async fn statistics_with_timeout(
        &self,
        name: Term,
        flag: StatisticsFlag,
        timeout: SysTimeout,
    ) -> Result<crate::sys::StatisticsReply, SysTokioClientError> {
        let reply = self
            .0
            .run_rpc(crate::sys::encode_statistics_with_timeout_call(
                name, flag, timeout,
            ))
            .await?;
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
    pub async fn suspend(&self, name: Term) -> Result<(), SysTokioClientError> {
        let reply = self.0.run_rpc(encode_suspend_call(name)).await?;
        parse_suspend_reply(reply, "sys:suspend").map_err(Into::into)
    }

    /// Suspend with an explicit peer-side timeout.
    pub async fn suspend_with_timeout(
        &self,
        name: Term,
        timeout: SysTimeout,
    ) -> Result<(), SysTokioClientError> {
        let reply = self
            .0
            .run_rpc(crate::sys::encode_suspend_with_timeout_call(name, timeout))
            .await?;
        parse_suspend_reply(reply, "sys:suspend").map_err(Into::into)
    }

    // ----- resume -----

    /// **DESTRUCTIVE.** `sys:resume(Name)`.
    ///
    /// Resumes a previously-suspended sys-behaviour process. Returns
    /// `Ok(())` on the documented `ok` reply. Calling `resume` on a
    /// process that is not currently suspended is a no-op at the OTP
    /// level (the operation returns `ok` either way).
    pub async fn resume(&self, name: Term) -> Result<(), SysTokioClientError> {
        let reply = self.0.run_rpc(encode_resume_call(name)).await?;
        parse_resume_reply(reply, "sys:resume").map_err(Into::into)
    }

    /// Resume with an explicit peer-side timeout.
    pub async fn resume_with_timeout(
        &self,
        name: Term,
        timeout: SysTimeout,
    ) -> Result<(), SysTokioClientError> {
        let reply = self
            .0
            .run_rpc(crate::sys::encode_resume_with_timeout_call(name, timeout))
            .await?;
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
    pub async fn terminate(&self, name: Term, reason: Term) -> Result<(), SysTokioClientError> {
        let reply = self.0.run_rpc(encode_terminate_call(name, reason)).await?;
        parse_terminate_reply(reply, "sys:terminate").map_err(Into::into)
    }

    /// Terminate with an explicit peer-side timeout.
    pub async fn terminate_with_timeout(
        &self,
        name: Term,
        reason: Term,
        timeout: SysTimeout,
    ) -> Result<(), SysTokioClientError> {
        let reply = self
            .0
            .run_rpc(crate::sys::encode_terminate_with_timeout_call(
                name, reason, timeout,
            ))
            .await?;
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
    pub async fn no_debug(&self, name: Term) -> Result<(), SysTokioClientError> {
        let reply = self.0.run_rpc(encode_no_debug_call(name)).await?;
        parse_no_debug_reply(reply, "sys:no_debug").map_err(Into::into)
    }

    /// Cancel debugging with an explicit peer-side timeout.
    pub async fn no_debug_with_timeout(
        &self,
        name: Term,
        timeout: SysTimeout,
    ) -> Result<(), SysTokioClientError> {
        let reply = self
            .0
            .run_rpc(crate::sys::encode_no_debug_with_timeout_call(name, timeout))
            .await?;
        parse_no_debug_reply(reply, "sys:no_debug").map_err(Into::into)
    }

    // ----- change_code -----

    /// **DESTRUCTIVE.** `sys:change_code(Name, Module, OldVsn, Extra)`.
    ///
    /// Tells the target process to hot-code-swap via
    /// `Module:system_code_change/4` on the peer. The target must already
    /// be suspended (see [`SysTokioClient::suspend`]) for the peer to accept
    /// the change; OTP does not enforce this from the caller side.
    ///
    /// Returns `Ok(())` on the documented `ok` reply;
    /// `Err(SysTokioClientError::ChangeCodeFailed)` on the documented
    /// `{error, Reason}` reply (an arbitrary term the callback's
    /// `system_code_change/4` returned).
    ///
    /// Reference: `lib/stdlib/src/sys.erl::change_code/4`, lines 517-524.
    pub async fn change_code(
        &self,
        name: Term,
        module: Atom,
        old_vsn: Term,
        extra: Term,
    ) -> Result<(), SysTokioClientError> {
        let reply = self
            .0
            .run_rpc(encode_change_code_call(name, module, old_vsn, extra))
            .await?;
        parse_change_code_reply(reply, "sys:change_code").map_err(Into::into)
    }

    /// Change code with an explicit peer-side timeout.
    pub async fn change_code_with_timeout(
        &self,
        name: Term,
        module: Atom,
        old_vsn: Term,
        extra: Term,
        timeout: SysTimeout,
    ) -> Result<(), SysTokioClientError> {
        let reply = self
            .0
            .run_rpc(crate::sys::encode_change_code_with_timeout_call(
                name, module, old_vsn, extra, timeout,
            ))
            .await?;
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
    pub async fn remove(
        &self,
        name: Term,
        func_or_func_id: Term,
    ) -> Result<(), SysTokioClientError> {
        let reply = self
            .0
            .run_rpc(encode_remove_call(name, func_or_func_id))
            .await?;
        parse_remove_reply(reply, "sys:remove").map_err(Into::into)
    }

    /// Remove a debug function with an explicit peer-side timeout.
    pub async fn remove_with_timeout(
        &self,
        name: Term,
        func_or_func_id: Term,
        timeout: SysTimeout,
    ) -> Result<(), SysTokioClientError> {
        let reply = self
            .0
            .run_rpc(crate::sys::encode_remove_with_timeout_call(
                name,
                func_or_func_id,
                timeout,
            ))
            .await?;
        parse_remove_reply(reply, "sys:remove").map_err(Into::into)
    }
}
