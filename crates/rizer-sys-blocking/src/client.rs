//! `SysClient` connection type and BIF wrappers.

use std::time::Duration;

use rizer_erldist::HandshakeIdentity;
use rizer_erldist::PeerInfo;
use rizer_erldist_blocking::{Adapter, ConnectOptions, DistConnection};
use rizer_etf::Term;
use rizer_rpc::Rpc;
use rizer_rpc_blocking::BlockingClient;
use rizer_symbols::NodeName;
use rizer_sys::{
    LogFlag, StatisticsFlag, encode_get_state_call, encode_get_status_call, encode_log_call,
    encode_resume_call, encode_statistics_call, encode_suspend_call, parse_get_state_reply,
    parse_get_status_reply, parse_log_reply, parse_resume_reply, parse_statistics_reply,
    parse_suspend_reply,
};

use crate::error::SysClientError;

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
    /// [`rizer_erldist_blocking::connect`], then synthesises the local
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
    /// Test-only entry point used to drive the lifecycle through a
    /// recording mock adapter; production code calls [`SysClient::connect`].
    #[doc(hidden)]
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

    /// Explicit close. Equivalent to letting `SysClient` drop; surfaced as a
    /// shape-mirror of `rizer-erldist-blocking::DistConnection::close` so
    /// call-site code reads the same way. The generic `SysClient<A>` cannot
    /// surface an adapter-typed close error (the adapter type is opaque
    /// here); consumers that need to inspect the close result drive the
    /// adapter directly.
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
    /// 102-104). Use [`rizer_sys::name_local`] or [`rizer_sys::name_pid`]
    /// for the two most common forms.
    ///
    /// Reference: `lib/stdlib/src/sys.erl::get_status/1`, lines 296-305.
    ///
    /// [`SysStatus`]: rizer_sys::SysStatus
    pub fn get_status(&mut self, name: Term) -> Result<rizer_sys::SysStatus, SysClientError> {
        let reply = self.0.run_rpc(encode_get_status_call(name))?;
        parse_get_status_reply(reply, "sys:get_status").map_err(Into::into)
    }

    // ----- get_state -----

    /// Query `sys:get_state(Name)`.
    ///
    /// Returns the callback module's state as an opaque `Term`. The exact
    /// shape varies per OTP behaviour: gen_server returns the callback state,
    /// gen_statem returns `{CurrentState, Data}`, gen_event returns a list of
    /// per-handler state tuples.
    ///
    /// Reference: `lib/stdlib/src/sys.erl::get_state/1`, lines 336-345.
    pub fn get_state(&mut self, name: Term) -> Result<Term, SysClientError> {
        let reply = self.0.run_rpc(encode_get_state_call(name))?;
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
    /// [`LogReply::Ok`]: rizer_sys::LogReply::Ok
    /// [`LogReply::Events`]: rizer_sys::LogReply::Events
    pub fn log(
        &mut self,
        name: Term,
        flag: LogFlag,
    ) -> Result<rizer_sys::LogReply, SysClientError> {
        let reply = self.0.run_rpc(encode_log_call(name, flag))?;
        parse_log_reply(reply, "sys:log").map_err(Into::into)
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
    /// [`StatisticsReply::Ok`]: rizer_sys::StatisticsReply::Ok
    /// [`StatisticsReply::NoStatistics`]: rizer_sys::StatisticsReply::NoStatistics
    /// [`StatisticsReply::Stats`]: rizer_sys::StatisticsReply::Stats
    /// [`Statistics`]: rizer_sys::Statistics
    pub fn statistics(
        &mut self,
        name: Term,
        flag: StatisticsFlag,
    ) -> Result<rizer_sys::StatisticsReply, SysClientError> {
        let reply = self.0.run_rpc(encode_statistics_call(name, flag))?;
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

    // ----- resume -----

    /// **DESTRUCTIVE.** `sys:resume(Name)`.
    ///
    /// Resumes a previously-suspended sys-behaviour process. Returns
    /// `Ok(())` on the documented `ok` reply. Calling `resume` on a
    /// process that is not currently suspended is a no-op at the OTP
    /// level (the BIF returns `ok` either way).
    pub fn resume(&mut self, name: Term) -> Result<(), SysClientError> {
        let reply = self.0.run_rpc(encode_resume_call(name))?;
        parse_resume_reply(reply, "sys:resume").map_err(Into::into)
    }
}
