//! `TraceClient` and `TraceSession` runtime.

use std::io::BufReader;
use std::net::TcpStream;
use std::time::Duration;

use crate::deps::erly_erldist::{DistMessage, HandshakeIdentity, PeerInfo};
use crate::deps::erly_erldist_blocking::{ConnectOptions, DistConnection};
use crate::deps::erly_rpc::{LocalCaller, PendingId, Rpc, is_badrpc, take_badrpc_reason};
use crate::deps::erly_rpc_blocking::DEFAULT_RPC_TIMEOUT;
use crate::tracer_client::{TraceEvent, TracerClient, TracerError, is_idle_timeout};
use erly_etf::Term;
use erly_symbols::{Atom, NodeName, Pid};

use crate::deps::erly_erldist_blocking::Adapter;

use crate::trace::blocking::error::TraceClientError;
use crate::trace::blocking::limits::{LimitDecision, LimitTracker};
use crate::trace::blocking::recipe::{
    Recipe, RpcEnvelope, accepts_saved_entries, encode_receive_match_spec_call,
    encode_recipe_envelopes, encode_session_destroy_call, encode_trace_port_control_call,
    encode_trace_port_spec_call, encode_tracer_call, is_zero_arg_fun,
};

type TraceStream = BufReader<TcpStream>;

/// A live tracer attached to a remote BEAM node.
///
/// Owns the dist control plane (an [`Adapter`]) and an [`Rpc`] state
/// machine. Allows at most one [`TraceSession`] at a time; the
/// borrow on `&'a mut self` enforces this at compile time.
///
/// Generic over the control-plane adapter so tests can substitute a
/// recording mock; production code uses the default
/// [`DistConnection`] adapter via [`TraceClient::connect`].
pub struct TraceClient<A: Adapter = DistConnection> {
    adapter: A,
    rpc: Rpc,
    peer_info: PeerInfo,
    rpc_timeout: Duration,
}

impl TraceClient<DistConnection> {
    /// Connect to a remote BEAM node and prepare for tracing.
    ///
    /// Validates the local caller identity first, rejecting a zero
    /// creation before any network I/O, then performs the full EPMD
    /// lookup + dist handshake via [`erly_dist::blocking::connect`].
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, TraceClientError> {
        let lc = LocalCaller::try_from(local).map_err(TraceClientError::ZeroCreation)?;
        let conn = crate::deps::erly_erldist_blocking::connect(local, peer, cookie, options)
            .map_err(TraceClientError::Connect)?;
        let peer_info = conn.peer().clone();
        let rpc = Rpc::new(lc, false);
        Ok(Self {
            adapter: conn,
            rpc,
            peer_info,
            rpc_timeout: DEFAULT_RPC_TIMEOUT,
        })
    }
}

impl<A: Adapter> TraceClient<A> {
    /// Build a `TraceClient` from caller-supplied parts.
    ///
    /// Constructor for wiring a non-default transport (TLS, bespoke) for
    /// the control connection (the `dbg` setup and teardown RPCs).
    /// Bypasses [`TraceClient::connect`] when the caller already
    /// holds an authenticated `(adapter, rpc, peer_info)` triple,
    /// letting several client constructors share a single connection
    /// without re-running EPMD lookup + dist handshake. Also the
    /// entry point tests use to drive the lifecycle through a
    /// recording `dreamvm_test_support::otp_harness::mock::MockAdapter`.
    ///
    /// The adapter covers the control connection only. The trace data
    /// stream is separate: session setup always opens its own plain TCP
    /// socket to the tracer listen port, so a bespoke control transport
    /// needs its own data path too.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self {
            adapter,
            rpc,
            peer_info,
            rpc_timeout: DEFAULT_RPC_TIMEOUT,
        }
    }

    /// Borrow the underlying adapter.
    ///
    /// Test-only access used to inspect the recording mock.
    /// Production callers should not depend on this.
    #[doc(hidden)]
    pub fn _adapter_for_test(&self) -> &A {
        &self.adapter
    }

    /// Construct a [`TraceSession`] without performing any RPC
    /// setup.
    ///
    /// Test-only helper for exercising the cleanup-on-`Drop` and
    /// cleanup-on-`stop` paths through a recording mock adapter.
    /// Production code obtains a `TraceSession` via
    /// [`TraceClient::trace`].
    #[doc(hidden)]
    pub fn _test_session(&mut self, limits: crate::trace::blocking::Limits) -> TraceSession<'_, A> {
        TraceSession {
            parent: self,
            tracer: None,
            // Placeholder dbg-server pid for sessions built outside `trace()`.
            dbg_server: Pid::new(Atom::known("target@127.0.0.1"), 1, 0, 1),
            limits: LimitTracker::new(limits),
            stopped: true,
            stop_reason: StopReason::UserStop,
            cleanup_done: false,
        }
    }

    /// The validated identity of the remote peer.
    pub fn peer(&self) -> &PeerInfo {
        &self.peer_info
    }

    /// The deadline applied to each control-plane RPC round trip.
    ///
    /// Defaults to [`DEFAULT_RPC_TIMEOUT`].
    pub fn rpc_timeout(&self) -> Duration {
        self.rpc_timeout
    }

    /// Set the deadline applied to every subsequent control-plane RPC.
    pub fn set_rpc_timeout(&mut self, timeout: Duration) {
        self.rpc_timeout = timeout;
    }

    /// Explicit close. Equivalent to letting `TraceClient` drop; surfaced
    /// for symmetry with the adapter's own `close`. The default
    /// [`DistConnection`] destructor flushes pending writes and shuts the
    /// dist socket down while ignoring errors; use the connection's own
    /// `close` when the flush/shutdown result matters.
    pub fn close(self) {
        // Drop ordering on `self` runs the adapter's Drop
        // (`DistConnection::drop` performs the dist socket
        // shutdown). No explicit work needed here.
        drop(self);
    }

    /// Round-trip a zero-side-effect RPC (`erlang:node/0`) to verify the
    /// peer is reachable and the dist control plane is alive.
    ///
    /// Useful as a no-op sentinel for callers that need to check
    /// liveness without starting a trace, and as the sentinel for
    /// `dreamvm_test_support::otp_harness::OtpFixture::connect_live_with_retry` in
    /// realotp tests (TraceClient has no other read-only RPC).
    ///
    /// Returns the peer's `node()` atom on success.
    pub fn probe(&mut self) -> Result<Atom, TraceClientError> {
        let mut term = self.run_rpc(RpcEnvelope {
            module: Atom::known("erlang"),
            function: Atom::known("node"),
            args: Term::Nil,
            label: "erlang:node",
        })?;
        if let Some(reason) = take_badrpc_reason(&mut term) {
            return Err(TraceClientError::BadRpc {
                call: "erlang:node",
                reason: Box::new(reason),
            });
        }
        match &term {
            Term::Atom(a) => Ok(a.clone()),
            _ => Err(TraceClientError::UnexpectedReply {
                call: "erlang:node",
                term: Box::new(term),
            }),
        }
    }

    /// Start a trace session per `recipe`.
    ///
    /// Issues the setup RPCs (`dbg:trace_port`, `dbg:tracer`, one
    /// `dbg:tp` / `dbg:tpl` per pattern, the `dbg:tpe` receive
    /// discriminator when the recipe enables `receive`, and one
    /// `dbg:p` per process selector entry) and connects to the remote
    /// tracer port.
    ///
    /// Failures are classified by when they fire. An explicit refusal
    /// (`{error, _}` from `dbg:tracer`) fires before any remote state
    /// was claimed and needs no cleanup. A failure after `dbg:tracer`
    /// acknowledged `{ok, DbgServer}` triggers a best-effort
    /// `dbg:session_destroy(DbgServer)` rollback before propagating.
    /// A control-plane RPC deadline -- including on the `dbg:tracer`
    /// round trip itself -- returns an error *without* cleanup: the
    /// install was never acknowledged, so the remote dbg state is
    /// unconfirmed, and a blind stop could destroy a dbg server owned
    /// by another client.
    ///
    /// Returns a [`TraceSession`] that yields typed events.
    pub fn trace(&mut self, recipe: &Recipe) -> Result<TraceSession<'_, A>, TraceClientError> {
        recipe.validate()?;

        // Step 1: ask the remote node for an ip-port spec fun.
        let mut port_fun = self.run_rpc(encode_trace_port_spec_call())?;
        // Guard before step 2: a {badrpc, Reason} from dbg:trace_port/2
        // (e.g. nodedown during the call, system_limit on spawn) must not
        // be forwarded as the fun argument to dbg:tracer/2.  Without this
        // check the badrpc tuple reaches encode_tracer_call and the failure
        // surfaces as an incorrect "dbg:tracer" call label rather than the
        // true "dbg:trace_port" origin.
        if let Some(reason) = take_badrpc_reason(&mut port_fun) {
            return Err(TraceClientError::BadRpc {
                call: "dbg:trace_port",
                reason: Box::new(reason),
            });
        }
        // The spec-fun reply must be a zero-argument fun term (the
        // remote tracer calls the factory with no arguments). Anything
        // else would be forwarded as the fun argument to `dbg:tracer/2`
        // below and surface as a confusing `dbg:tracer` failure, so
        // classify it against the call that produced it.
        if !is_zero_arg_fun(&port_fun) {
            return Err(TraceClientError::UnexpectedReply {
                call: "dbg:trace_port",
                term: Box::new(port_fun),
            });
        }

        // Step 2: install the tracer using the spec fun. Errors
        // surface as RemoteRefused. A successful install acknowledges
        // the dbg server pid that now owns our tracer and trace
        // session; teardown and rollback target that pid.
        let mut tracer_reply = self.run_rpc(encode_tracer_call(port_fun))?;
        if let Some(reason) = take_badrpc_reason(&mut tracer_reply) {
            return Err(TraceClientError::BadRpc {
                call: "dbg:tracer",
                reason: Box::new(reason),
            });
        }
        let dbg_server = match &tracer_reply {
            Term::Tuple(elements)
                if elements.len() == 2 && atom_eq(&elements[0], "ok") && is_pid(&elements[1]) =>
            {
                let Term::Pid(pid) = &elements[1] else {
                    unreachable!("checked is_pid above");
                };
                pid.clone()
            }
            Term::Tuple(elements) if elements.len() >= 2 && atom_eq(&elements[0], "error") => {
                return Err(TraceClientError::RemoteRefused {
                    call: "dbg:tracer",
                    reason: Box::new(elements[1].clone()),
                });
            }
            _ => {
                return Err(TraceClientError::UnexpectedReply {
                    call: "dbg:tracer",
                    term: Box::new(tracer_reply),
                });
            }
        };

        // Steps 3-5 run after the remote tracer is installed. Any error
        // here must trigger a best-effort cleanup before propagating,
        // because the tracer process is already alive on the remote node
        // and would otherwise leak.
        let setup_result = self.setup_after_tracer(recipe);
        match setup_result {
            Ok(tracer_client) => Ok(TraceSession {
                parent: self,
                tracer: Some(tracer_client),
                dbg_server,
                limits: LimitTracker::new(recipe.limits),
                stopped: false,
                stop_reason: StopReason::UserStop, // updated when the session ends
                cleanup_done: false,
            }),
            Err(setup_err) => {
                // Best-effort: destroy the acquired dbg session and
                // discard the result. The original setup error is what
                // the caller needs to see.
                let _ = self.run_one_shot_cleanup(&dbg_server);
                Err(setup_err)
            }
        }
    }

    /// Steps 3-5 of trace setup, executed after the remote tracer is
    /// already running.
    ///
    /// Extracted so `trace()` can wrap the call and run cleanup on any
    /// error without a nested closure borrowing `self` mutably twice.
    fn setup_after_tracer(
        &mut self,
        recipe: &Recipe,
    ) -> Result<TracerClient<TraceStream>, TraceClientError> {
        // Step 3: ask for the listen port.
        let listen_port = {
            let node_atom = node_atom(&self.peer_info.name)?;
            let reply = self.run_rpc(encode_trace_port_control_call(node_atom))?;
            parse_listen_port_reply(&reply)?
        };

        // Step 4a: install the sender-discriminator receive match spec on
        // the traced dbg session for every session that enables the
        // 'receive' flag. `dbg:session_destroy` releases the session's
        // patterns, so a cached per-client success would be stale after
        // the first session. The operation is idempotent.
        if recipe.flags.recv {
            let env = encode_receive_match_spec_call();
            let label = env.label;
            let reply = self.run_rpc(env)?;
            check_setup_reply(label, &reply)?;
        }

        // Step 4b: install patterns and process flags.
        let envelopes = encode_recipe_envelopes(recipe)?;
        for env in envelopes {
            let label = env.label;
            let reply = self.run_rpc(env)?;
            check_setup_reply(label, &reply)?;
        }

        // Step 5: connect to the tracer port.
        let host = self.peer_info.name.host();
        connect_tracer_port(host, listen_port, recipe.limits.read_timeout)
    }

    /// Destroy the acquired dbg session and drive the call to
    /// completion, ignoring the reply.
    ///
    /// Used as best-effort cleanup when setup fails after the remote
    /// tracer is already running. Errors are swallowed; the caller
    /// holds the real error to surface.
    fn run_one_shot_cleanup(&mut self, dbg_server: &Pid) -> Result<(), TraceClientError> {
        let env = encode_session_destroy_call(dbg_server);
        let RpcEnvelope {
            module,
            function,
            args,
            label,
        } = env;
        let (pending_id, msg) = self.rpc.call(module, function, args);
        if let Err(error) = send_msg(&mut self.adapter, msg) {
            self.rpc.cancel(pending_id);
            return Err(error);
        }
        drive_pending(
            &mut self.adapter,
            &mut self.rpc,
            pending_id,
            label,
            self.rpc_timeout,
        )?;
        Ok(())
    }

    /// Drive one RPC round-trip through the adapter.
    ///
    /// Sends the envelope, polls until the reply lands, and returns
    /// the reply term. Maps adapter / RPC errors into
    /// [`TraceClientError`]. A failed initial send retires the
    /// provisional correlation before propagating: this client owns
    /// the entry and nothing else will drive or cancel it.
    fn run_rpc(&mut self, env: RpcEnvelope) -> Result<Term, TraceClientError> {
        let RpcEnvelope {
            module,
            function,
            args,
            label,
        } = env;
        let (pending_id, msg) = self.rpc.call(module, function, args);
        if let Err(error) = send_msg(&mut self.adapter, msg) {
            self.rpc.cancel(pending_id);
            return Err(error);
        }
        drive_pending(
            &mut self.adapter,
            &mut self.rpc,
            pending_id,
            label,
            self.rpc_timeout,
        )
    }
}

/// A live trace session.
///
/// Yields typed events from the remote tracer port until a limit is
/// reached, the caller calls [`TraceSession::stop`], or the remote
/// closes. Dropping the session issues a best-effort
/// `dbg:session_destroy(Pid)` cleanup RPC against the dbg server that
/// acknowledged the tracer install.
pub struct TraceSession<'a, A: Adapter = DistConnection> {
    parent: &'a mut TraceClient<A>,
    tracer: Option<TracerClient<TraceStream>>,
    dbg_server: Pid,
    limits: LimitTracker,
    stopped: bool,
    stop_reason: StopReason,
    cleanup_done: bool,
}

/// Outcome of a trace-session read.
#[derive(Debug, PartialEq, Eq)]
pub enum SessionPoll {
    /// A complete trace event was received.
    Event(Box<TraceEvent>),
    /// The read timed out; the session can still receive events.
    Idle,
    /// A limit was reached, the session was stopped, or the tracer closed.
    Stopped,
}

impl<'a, A: Adapter> TraceSession<'a, A> {
    /// Pull the next typed event, waiting across idle read timeouts.
    ///
    /// Returns `Ok(None)` on clean stop (limit reached, time up, or
    /// remote tracer closed); `Err(_)` on framing, transport, or RPC
    /// failure. Use [`Self::poll_event`] to handle controls between idle
    /// reads instead of waiting for an event or stop.
    pub fn next_event(&mut self) -> Result<Option<TraceEvent>, TraceClientError> {
        loop {
            match self.poll_event()? {
                SessionPoll::Event(event) => return Ok(Some(*event)),
                SessionPoll::Idle => {}
                SessionPoll::Stopped => return Ok(None),
            }
        }
    }

    /// Read until an event, an idle timeout, or a clean stop.
    ///
    /// Each blocking read uses the shorter of the recipe's `read_timeout`
    /// and remaining `max_duration`. An idle timeout returns
    /// [`SessionPoll::Idle`] unless the duration cap has elapsed, in which
    /// case it returns [`SessionPoll::Stopped`]. Partial frame bytes are
    /// retained for the next call. Idle ticks do not count as events.
    ///
    /// This method blocks on the socket. With neither timeout nor duration
    /// configured, it can wait indefinitely. Framing, transport, and RPC
    /// failures return `Err(_)` and end the session.
    pub fn poll_event(&mut self) -> Result<SessionPoll, TraceClientError> {
        if self.stopped {
            return Ok(SessionPoll::Stopped);
        }

        if let LimitDecision::StopMaxDuration = self.limits.check_duration() {
            self.stopped = true;
            self.stop_reason = StopReason::MaxDuration;
            return Ok(SessionPoll::Stopped);
        }

        let read_timeout = self.limits.effective_read_timeout();
        if read_timeout.is_some_and(|timeout| timeout.is_zero()) {
            self.stopped = true;
            self.stop_reason = StopReason::MaxDuration;
            return Ok(SessionPoll::Stopped);
        }

        let tracer = match self.tracer.as_mut() {
            Some(t) => t,
            None => {
                self.stopped = true;
                self.stop_reason = StopReason::RemoteClosed;
                return Ok(SessionPoll::Stopped);
            }
        };

        if let Err(error) = configure_tracer_read_timeout(tracer, read_timeout) {
            self.stopped = true;
            self.stop_reason = StopReason::Error;
            return Err(TraceClientError::TraceStream(TracerError::Io(error)));
        }

        match tracer.next_event_resumable() {
            Ok(Some(event)) => {
                match self.limits.record_event() {
                    LimitDecision::Continue => {}
                    LimitDecision::StopMaxEvents => {
                        self.stopped = true;
                        self.stop_reason = StopReason::MaxEvents;
                    }
                    LimitDecision::StopMaxDuration => {
                        self.stopped = true;
                        self.stop_reason = StopReason::MaxDuration;
                    }
                }
                Ok(SessionPoll::Event(Box::new(event)))
            }
            Ok(None) => {
                self.stopped = true;
                self.stop_reason = StopReason::RemoteClosed;
                Ok(SessionPoll::Stopped)
            }
            Err(TracerError::Io(error)) if is_idle_timeout(&error) => {
                if let LimitDecision::StopMaxDuration = self.limits.check_duration() {
                    self.stopped = true;
                    self.stop_reason = StopReason::MaxDuration;
                    Ok(SessionPoll::Stopped)
                } else {
                    Ok(SessionPoll::Idle)
                }
            }
            Err(e) => {
                self.stopped = true;
                self.stop_reason = StopReason::Error;
                Err(TraceClientError::TraceStream(e))
            }
        }
    }

    /// Stop the session early, surfacing the cleanup result.
    ///
    /// Destroys the acquired dbg session over RPC, waits for the
    /// reply, and returns a [`TraceSummary`]. The [`Drop`] impl then
    /// runs as a no-op because `cleanup_done` is set on success.
    pub fn stop(mut self) -> Result<TraceSummary, TraceClientError> {
        let prior_stopped = self.stopped;
        self.stopped = true;
        if !prior_stopped {
            // Caller-driven stop -- the natural reason is UserStop.
            self.stop_reason = StopReason::UserStop;
        }
        let result = self.run_cleanup_rpc_full();
        self.cleanup_done = true;
        // Closing the tracer TCP unblocks any future read.
        drop(self.tracer.take());
        let summary = TraceSummary {
            events_seen: self.limits.events_seen(),
            stop_reason: self.stop_reason,
            duration: self.limits.duration(),
        };
        result.map(|()| summary)
    }

    /// Destroy the acquired dbg session and drive the round-trip to
    /// completion. Used by [`TraceSession::stop`] which surfaces
    /// errors.
    fn run_cleanup_rpc_full(&mut self) -> Result<(), TraceClientError> {
        let (pending_id, label) = self.send_cleanup_rpc()?;
        let mut reply = drive_pending(
            &mut self.parent.adapter,
            &mut self.parent.rpc,
            pending_id,
            label,
            self.parent.rpc_timeout,
        )?;
        if let Some(reason) = take_badrpc_reason(&mut reply) {
            return Err(TraceClientError::BadRpc {
                call: label,
                reason: Box::new(reason),
            });
        }
        // dbg:session_destroy/1 returns `ok` once the dbg server is down.
        match &reply {
            Term::Atom(a) if a.as_str() == "ok" => Ok(()),
            _ => Err(TraceClientError::UnexpectedReply {
                call: label,
                term: Box::new(reply),
            }),
        }
    }

    /// Destroy the acquired dbg session without waiting for the reply.
    ///
    /// Used by [`Drop`]: a destructor cannot block on a peer that
    /// may already be unhealthy. The sent bytes still drain to the
    /// remote rex server through the kernel socket buffer; the
    /// server processes the request even if our process exits
    /// immediately afterwards. The caller retires the returned
    /// correlation: a destructor cannot consume the reply, and an
    /// abandoned pending entry would retain it in the parent's RPC
    /// state.
    fn send_cleanup_rpc(&mut self) -> Result<(PendingId, &'static str), TraceClientError> {
        let env = encode_session_destroy_call(&self.dbg_server);
        let RpcEnvelope {
            module,
            function,
            args,
            label,
        } = env;
        let (pending_id, msg) = self.parent.rpc.call(module, function, args);
        if let Err(error) = send_msg(&mut self.parent.adapter, msg) {
            self.parent.rpc.cancel(pending_id);
            return Err(error);
        }
        Ok((pending_id, label))
    }
}

impl<'a, A: Adapter> Iterator for TraceSession<'a, A> {
    type Item = Result<TraceEvent, TraceClientError>;

    fn next(&mut self) -> Option<Self::Item> {
        // No iter-level `if self.stopped { return None; }` guard:
        // `next_event` short-circuits on `self.stopped` itself, and
        // every terminal path in `next_event` sets `self.stopped =
        // true` before returning, so subsequent calls fall through
        // the short-circuit and return `Ok(None)` here. Adding the
        // guard at this layer too is defensive duplication of the
        // caller's safe arm -- see the "defensive belt-and-
        // suspenders state as load-bearing without checking the
        // caller's safety arm" pitfall in AGENTS.md.
        match self.next_event() {
            Ok(Some(event)) => Some(Ok(event)),
            Ok(None) => None,
            Err(e) => {
                // next_event already set stopped + stop_reason.
                Some(Err(e))
            }
        }
    }
}

impl<'a, A: Adapter> Drop for TraceSession<'a, A> {
    fn drop(&mut self) {
        if self.cleanup_done {
            return;
        }
        // Best-effort: send the cleanup envelope and swallow any
        // error. We deliberately do not wait for the reply -- a
        // destructor cannot block the caller's exit path on a
        // potentially-unhealthy peer. See scope doc *Behavioural
        // guarantee #1*.
        // The correlation is retired either way: the destructor
        // cannot consume a reply, and an abandoned pending entry
        // would retain one in the parent's RPC state after the
        // borrow ends.
        if let Ok((pending_id, _)) = self.send_cleanup_rpc() {
            self.parent.rpc.cancel(pending_id);
        }
        self.cleanup_done = true;
    }
}

/// Outcome of a [`TraceSession`].
#[derive(Debug, Clone)]
pub struct TraceSummary {
    /// Total events delivered to the caller (including events
    /// returned from the most recent `next_event` call).
    pub events_seen: u64,
    /// Why the session ended.
    pub stop_reason: StopReason,
    /// Wall-clock duration from session start to stop.
    pub duration: Duration,
}

/// Reason a [`TraceSession`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    /// `Limits::max_events` reached.
    MaxEvents,
    /// `Limits::max_duration` elapsed.
    MaxDuration,
    /// Remote tracer closed the TCP socket (orderly).
    RemoteClosed,
    /// Caller invoked [`TraceSession::stop`].
    UserStop,
    /// Transport or RPC error; see the propagated [`TraceClientError`].
    Error,
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn send_msg<A: Adapter>(adapter: &mut A, msg: DistMessage) -> Result<(), TraceClientError> {
    adapter
        .send(msg)
        .map_err(|e| TraceClientError::Adapter(Box::new(e)))
}

/// Drive a pending RPC to completion or timeout.
fn drive_pending<A: Adapter>(
    adapter: &mut A,
    rpc: &mut Rpc,
    pending_id: PendingId,
    label: &'static str,
    timeout: Duration,
) -> Result<Term, TraceClientError> {
    crate::deps::erly_rpc_blocking::drive(adapter, rpc, pending_id, timeout).map_err(|e| match e {
        crate::deps::erly_rpc_blocking::DriveError::Timeout => {
            TraceClientError::RpcTimeout { call: label }
        }
        crate::deps::erly_rpc_blocking::DriveError::NodeDown => {
            TraceClientError::NodeDown { call: label }
        }
        crate::deps::erly_rpc_blocking::DriveError::Adapter(e) => {
            TraceClientError::Adapter(Box::new(e))
        }
    })
}

/// Check the reply from a `dbg:tp` / `dbg:tpl` / `dbg:tpe` /
/// `dbg:p` setup call.
///
/// A successful call returns `{ok, MatchDescList}` where each item is
/// a `{matched, Node, Count}` tuple; pattern-setup replies
/// (`dbg:tp` / `dbg:tpl` / `dbg:tpe`) may also carry a `{saved, Id}`
/// entry, which the process-flag reply (`dbg:p`) never does. A
/// per-node failure is a `{matched, Node, 0, Else}` 4-tuple; a
/// remote error reply is a 2-tuple `{error, Reason}`. Any other shape
/// is unexpected.
fn check_setup_reply(label: &'static str, reply: &Term) -> Result<(), TraceClientError> {
    // dbg:tp / dbg:tpl reply: `{ok, [{matched, _Node, N}]}` or
    //   `{error, Reason}` or `{ok, []}` for no-match.
    // dbg:p reply: `{ok, [{matched, _Node, N}]}` or `{error, Reason}`.
    if let Some(reason) = is_badrpc(reply) {
        return Err(TraceClientError::BadRpc {
            call: label,
            reason: Box::new(reason.clone()),
        });
    }
    match reply {
        Term::Tuple(elements) if elements.len() >= 2 && atom_eq(&elements[0], "error") => {
            Err(TraceClientError::RemoteRefused {
                call: label,
                reason: Box::new(elements[1].clone()),
            })
        }
        Term::Tuple(elements) if elements.len() == 2 && atom_eq(&elements[0], "ok") => {
            // The second element must be a list (possibly empty/Nil).
            // Walk the match list: a {matched, Node, 0, Else} 4-tuple signals a
            // per-node failure from dbg:do_tp_on_nodes (dbg.erl lines 656-665).
            // The 3-tuple {matched, Node, N} is the success shape.
            match &elements[1] {
                Term::Nil => Ok(()),
                Term::List {
                    elements: items,
                    tail,
                } if matches!(tail.as_ref(), Term::Nil) => {
                    for item in items {
                        match item {
                            Term::Tuple(t)
                                if t.len() == 3
                                    && atom_eq(&t[0], "matched")
                                    && matches!(&t[1], Term::Atom(_))
                                    && is_nonnegative_integer(&t[2]) => {}
                            Term::Tuple(t)
                                if t.len() == 4
                                    && atom_eq(&t[0], "matched")
                                    && matches!(&t[1], Term::Atom(_))
                                    && is_integer_zero(&t[2]) =>
                            {
                                return Err(TraceClientError::TracePatternRefused {
                                    call: label,
                                    node: Box::new(t[1].clone()),
                                    rpc_error: Box::new(t[3].clone()),
                                });
                            }
                            Term::Tuple(t)
                                if t.len() == 2
                                    && atom_eq(&t[0], "saved")
                                    && is_pattern_id(&t[1])
                                    && accepts_saved_entries(label) => {}
                            _ => {
                                return Err(TraceClientError::UnexpectedReply {
                                    call: label,
                                    term: Box::new(item.clone()),
                                });
                            }
                        }
                    }
                    Ok(())
                }
                other => Err(TraceClientError::UnexpectedReply {
                    call: label,
                    term: Box::new(other.clone()),
                }),
            }
        }
        _ => Err(TraceClientError::UnexpectedReply {
            call: label,
            term: Box::new(reply.clone()),
        }),
    }
}

fn is_nonnegative_integer(term: &Term) -> bool {
    match term {
        Term::SmallInteger(_) => true,
        Term::Integer(value) => *value >= 0,
        Term::BigInt(value) => value.sign == erly_etf::Sign::Positive,
        _ => false,
    }
}

fn is_integer_zero(term: &Term) -> bool {
    match term {
        Term::SmallInteger(value) => *value == 0,
        Term::Integer(value) => *value == 0,
        Term::BigInt(value) => {
            value.sign == erly_etf::Sign::Positive && value.digits.iter().all(|digit| *digit == 0)
        }
        _ => false,
    }
}

fn is_pattern_id(term: &Term) -> bool {
    match term {
        Term::Atom(_) => true,
        Term::SmallInteger(value) => *value > 0,
        Term::Integer(value) => *value > 0,
        Term::BigInt(value) => {
            value.sign == erly_etf::Sign::Positive && value.digits.iter().any(|digit| *digit != 0)
        }
        _ => false,
    }
}

fn parse_listen_port_reply(reply: &Term) -> Result<u16, TraceClientError> {
    // dbg:trace_port_control(Node, get_listen_port) returns
    // `{ok, Port}` or `{error, Reason}`.
    if let Some(reason) = is_badrpc(reply) {
        return Err(TraceClientError::BadRpc {
            call: "dbg:trace_port_control",
            reason: Box::new(reason.clone()),
        });
    }
    match reply {
        Term::Tuple(elements) if elements.len() == 2 && atom_eq(&elements[0], "ok") => {
            match &elements[1] {
                // The `get_listen_port` reply is the port the trace-ip
                // driver's listen socket already resolved (the driver
                // replaces an ephemeral allocation request of 0 with the
                // assigned port before reporting it), so zero is not a
                // usable success value. Reject it at the parse boundary
                // instead of failing later on a connect to port 0.
                Term::SmallInteger(n) if *n > 0 => Ok(*n as u16),
                Term::Integer(n) if (1..=u16::MAX as i32).contains(n) => Ok(*n as u16),
                _ => Err(TraceClientError::UnexpectedReply {
                    call: "dbg:trace_port_control",
                    term: Box::new(reply.clone()),
                }),
            }
        }
        Term::Tuple(elements) if elements.len() >= 2 && atom_eq(&elements[0], "error") => {
            Err(TraceClientError::RemoteRefused {
                call: "dbg:trace_port_control",
                reason: Box::new(elements[1].clone()),
            })
        }
        _ => Err(TraceClientError::UnexpectedReply {
            call: "dbg:trace_port_control",
            term: Box::new(reply.clone()),
        }),
    }
}

fn connect_tracer_port(
    host: &str,
    port: u16,
    read_timeout: Option<Duration>,
) -> Result<TracerClient<TraceStream>, TraceClientError> {
    connect_tracer_stream(host, port, read_timeout).map(TracerClient::new)
}

fn connect_tracer_stream(
    host: &str,
    port: u16,
    read_timeout: Option<Duration>,
) -> Result<TraceStream, TraceClientError> {
    // The remote node reports its hostname in `peer.name`. We
    // connect there directly; v0.1 does not silently rewrite the
    // host to localhost on failure, since on remote-node deployments
    // that would mask a misconfiguration by connecting to a
    // potentially-unrelated local port.
    //
    // The TCP connect itself is bounded by the same read timeout the
    // caller configured for the stream: an unresponsive peer must not
    // stall setup far past the caller's stream budget. The bound is one
    // budget across every resolved address; `None` keeps the OS default
    // connect timeout (reads stay unbounded in that case too). DNS
    // resolution in `to_socket_addrs` stays outside this bound, same as
    // with a plain `TcpStream::connect((host, port))`.
    let stream = match read_timeout {
        Some(bound) => crate::tracer_client::connect_with_timeout((host, port), bound),
        None => TcpStream::connect((host, port)),
    }
    .map_err(TraceClientError::TracerListen)?;
    configure_read_timeout(&stream, read_timeout).map_err(TraceClientError::TracerListen)?;
    Ok(BufReader::new(stream))
}

fn configure_read_timeout(
    stream: &TcpStream,
    read_timeout: Option<Duration>,
) -> std::io::Result<()> {
    stream.set_read_timeout(read_timeout)
}

fn configure_tracer_read_timeout(
    tracer: &mut TracerClient<TraceStream>,
    read_timeout: Option<Duration>,
) -> std::io::Result<()> {
    configure_read_timeout(tracer.get_mut().get_mut(), read_timeout)
}

fn node_atom(node_name: &NodeName) -> Result<Atom, TraceClientError> {
    Atom::from_utf8(node_name.as_str().as_bytes())
        .map_err(|_| TraceClientError::InvalidRecipe("peer node name does not fit in an OTP atom"))
}

fn atom_eq(t: &Term, name: &str) -> bool {
    matches!(t, Term::Atom(a) if a.as_str() == name)
}

fn is_pid(t: &Term) -> bool {
    matches!(t, Term::Pid(_))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Placeholder dbg-server pid for sessions built outside `trace()`.
    fn mock_dbg_server_pid() -> Pid {
        Pid::new(Atom::known("target@127.0.0.1"), 1, 0, 1)
    }

    // --- provisional correlation retirement ---

    #[test]
    fn failed_initial_send_retires_the_provisional_correlation() {
        use dreamvm_test_support::otp_harness::mock::{MockAdapter, mock_peer_info, mock_rpc};

        let (adapter, _sent) = MockAdapter::failing();
        let mut live = TraceClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
        let recipe = Recipe {
            patterns: vec![],
            processes: crate::trace::blocking::ProcessSelector::All,
            flags: crate::trace::blocking::ProcessFlags::default(),
            limits: crate::trace::blocking::Limits::default(),
        };
        let err = live.trace(&recipe).err().expect("expected error");
        assert!(
            matches!(err, TraceClientError::Adapter(_)),
            "expected Adapter error on send failure, got {err:?}"
        );
        assert_eq!(
            live.rpc._test_pending_count(),
            0,
            "send failure must cancel the provisional pending entry"
        );
    }

    #[test]
    fn failed_probe_send_retires_the_provisional_correlation() {
        use dreamvm_test_support::otp_harness::mock::{MockAdapter, mock_peer_info, mock_rpc};

        let (adapter, _sent) = MockAdapter::failing();
        let mut live = TraceClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
        let err = live.probe().unwrap_err();
        assert!(matches!(err, TraceClientError::Adapter(_)));
        assert_eq!(live.rpc._test_pending_count(), 0);
    }

    #[test]
    fn drop_session_retires_its_cleanup_correlation() {
        use dreamvm_test_support::otp_harness::mock::{MockAdapter, mock_peer_info, mock_rpc};

        let (adapter, _sent) = MockAdapter::new(vec![]);
        let mut live = TraceClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
        let session = live._test_session(crate::trace::blocking::Limits::default());
        drop(session);
        assert_eq!(
            live.rpc._test_pending_count(),
            0,
            "Drop must cancel the cleanup correlation it registered"
        );
    }

    #[test]
    fn drop_with_failing_adapter_retires_its_cleanup_correlation() {
        use dreamvm_test_support::otp_harness::mock::{MockAdapter, mock_peer_info, mock_rpc};

        let (adapter, _sent) = MockAdapter::failing();
        let mut live = TraceClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
        let session = live._test_session(crate::trace::blocking::Limits::default());
        drop(session);
        assert_eq!(live.rpc._test_pending_count(), 0);
    }

    fn connected_tracer_stream(read_timeout: Option<Duration>) -> TraceStream {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind listener");
        let port = listener.local_addr().expect("listener address").port();
        let stream =
            connect_tracer_stream("127.0.0.1", port, read_timeout).expect("connect tracer stream");
        let (_peer, _) = listener.accept().expect("accept tracer client");
        stream
    }

    #[test]
    fn tracer_port_uses_default_read_timeout() {
        let read_timeout = crate::trace::blocking::Limits::default().read_timeout;
        let stream = connected_tracer_stream(read_timeout);

        assert_eq!(
            stream.get_ref().read_timeout().expect("read timeout"),
            read_timeout
        );
    }

    #[test]
    fn tracer_port_uses_custom_read_timeout() {
        let read_timeout = Some(Duration::from_secs(2));
        let stream = connected_tracer_stream(read_timeout);

        assert_eq!(
            stream.get_ref().read_timeout().expect("read timeout"),
            read_timeout
        );
    }

    #[test]
    fn quiet_stream_stops_at_remaining_max_duration() {
        use dreamvm_test_support::otp_harness::mock::{MockAdapter, mock_peer_info, mock_rpc};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind listener");
        let addr = listener.local_addr().expect("listener address");
        let (release, wait_for_release) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let (_stream, _) = listener.accept().expect("accept tracer client");
            let _ = wait_for_release.recv_timeout(Duration::from_secs(2));
        });
        let stream = TcpStream::connect(addr).expect("connect tracer stream");
        let tracer = TracerClient::new(BufReader::new(stream));
        let (adapter, _sent) = MockAdapter::new(vec![]);
        let mut parent = TraceClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
        let mut session = TraceSession {
            parent: &mut parent,
            tracer: Some(tracer),
            dbg_server: mock_dbg_server_pid(),
            limits: LimitTracker::new(crate::trace::blocking::Limits {
                max_events: None,
                max_duration: Some(Duration::from_millis(50)),
                read_timeout: None,
            }),
            stopped: false,
            stop_reason: StopReason::UserStop,
            cleanup_done: true,
        };

        let started = std::time::Instant::now();
        let event = session.next_event().expect("duration stop is clean");

        assert!(event.is_none());
        assert_eq!(session.stop_reason, StopReason::MaxDuration);
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "remaining max_duration must tighten an otherwise unbounded read"
        );
        release.send(()).expect("release server");
        server.join().expect("server thread");
    }

    #[test]
    fn idle_read_timeouts_poll_until_max_duration() {
        use dreamvm_test_support::otp_harness::mock::{MockAdapter, mock_peer_info, mock_rpc};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind listener");
        let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (_peer, _) = listener.accept().unwrap();
        let (adapter, _sent) = MockAdapter::new(vec![]);
        let mut parent = TraceClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
        let mut session = TraceSession {
            parent: &mut parent,
            tracer: Some(TracerClient::new(BufReader::new(stream))),
            dbg_server: mock_dbg_server_pid(),
            limits: LimitTracker::new(crate::trace::blocking::Limits {
                max_events: None,
                max_duration: Some(Duration::from_secs(1)),
                read_timeout: Some(Duration::from_millis(100)),
            }),
            stopped: false,
            stop_reason: StopReason::UserStop,
            cleanup_done: true,
        };

        assert!(
            session
                .next_event()
                .expect("idle timeout is not fatal")
                .is_none()
        );
        assert_eq!(session.stop_reason, StopReason::MaxDuration);
        assert_eq!(session.limits.events_seen(), 0);
        assert!(session.limits.duration() >= Duration::from_secs(1));
        assert!(session.limits.duration() < Duration::from_secs(2));
        assert!(session.next_event().unwrap().is_none());
    }

    fn assert_frame_survives_idle_timeout(split: usize) {
        use dreamvm_test_support::otp_harness::mock::{MockAdapter, mock_peer_info, mock_rpc};
        use std::io::Write;

        let bytes = include_bytes!("../../../../erly-trace/tests/fixtures/events/call-return.trc");
        let expected: Vec<_> = crate::deps::erly_trace_events::events(bytes)
            .map(Result::unwrap)
            .collect();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut peer, _) = listener.accept().unwrap();
        peer.write_all(&bytes[..split]).unwrap();
        let server = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            // Return write errors to the caller so it can join before asserting.
            peer.write_all(&bytes[split..])
        });
        let (adapter, _sent) = MockAdapter::new(vec![]);
        let mut parent = TraceClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
        let mut session = TraceSession {
            parent: &mut parent,
            tracer: Some(TracerClient::new(BufReader::new(stream))),
            dbg_server: mock_dbg_server_pid(),
            limits: LimitTracker::new(crate::trace::blocking::Limits {
                max_events: Some(expected.len() as u64),
                max_duration: Some(Duration::from_secs(2)),
                read_timeout: Some(Duration::from_millis(30)),
            }),
            stopped: false,
            stop_reason: StopReason::UserStop,
            cleanup_done: true,
        };

        let result: Result<Vec<_>, _> = session.by_ref().collect();
        server.join().unwrap().unwrap();
        assert_eq!(result.expect("frame survives idle timeout"), expected);
        assert_eq!(session.stop_reason, StopReason::MaxEvents);
    }

    #[test]
    fn partial_header_survives_idle_timeout() {
        assert_frame_survives_idle_timeout(2);
    }

    #[test]
    fn partial_body_survives_idle_timeout() {
        assert_frame_survives_idle_timeout(6);
    }

    #[test]
    fn truncated_socket_frame_is_still_a_transport_error() {
        use dreamvm_test_support::otp_harness::mock::{MockAdapter, mock_peer_info, mock_rpc};
        use std::io::{ErrorKind, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut peer, _) = listener.accept().unwrap();
        peer.write_all(&[0, 0, 0, 0, 3, 131]).unwrap();
        peer.shutdown(std::net::Shutdown::Write).unwrap();
        let (adapter, _sent) = MockAdapter::new(vec![]);
        let mut parent = TraceClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
        let mut session = TraceSession {
            parent: &mut parent,
            tracer: Some(TracerClient::new(BufReader::new(stream))),
            dbg_server: mock_dbg_server_pid(),
            limits: LimitTracker::new(crate::trace::blocking::Limits {
                max_events: None,
                max_duration: Some(Duration::from_secs(1)),
                read_timeout: Some(Duration::from_millis(100)),
            }),
            stopped: false,
            stop_reason: StopReason::UserStop,
            cleanup_done: true,
        };

        assert!(matches!(
            session.next_event(),
            Err(TraceClientError::TraceStream(TracerError::Io(error)))
                if error.kind() == ErrorKind::UnexpectedEof
        ));
        assert_eq!(session.stop_reason, StopReason::Error);
        assert!(session.next_event().unwrap().is_none());
    }

    #[test]
    fn truncated_socket_frame_after_max_duration_is_still_an_error() {
        use dreamvm_test_support::otp_harness::mock::{MockAdapter, mock_peer_info, mock_rpc};
        use std::io::{ErrorKind, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut peer, _) = listener.accept().unwrap();
        peer.write_all(&[0, 0, 0, 0, 20]).unwrap();
        let (start, wait_for_start) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            wait_for_start.recv().unwrap();
            // Each byte arrives within the initial socket timeout, while
            // the incomplete frame spans the session's duration cap.
            for _ in 0..5 {
                std::thread::sleep(Duration::from_millis(50));
                peer.write_all(&[131])?;
            }
            peer.shutdown(std::net::Shutdown::Write)
        });
        let (adapter, _sent) = MockAdapter::new(vec![]);
        let mut parent = TraceClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
        let mut session = TraceSession {
            parent: &mut parent,
            tracer: Some(TracerClient::new(BufReader::new(stream))),
            dbg_server: mock_dbg_server_pid(),
            limits: LimitTracker::new(crate::trace::blocking::Limits {
                max_events: None,
                max_duration: Some(Duration::from_millis(200)),
                read_timeout: None,
            }),
            stopped: false,
            stop_reason: StopReason::UserStop,
            cleanup_done: true,
        };

        start.send(()).unwrap();
        let result = session.next_event();
        server.join().unwrap().unwrap();
        assert!(session.limits.duration() >= Duration::from_millis(200));
        assert!(matches!(
            result,
            Err(TraceClientError::TraceStream(TracerError::Io(error)))
                if error.kind() == ErrorKind::UnexpectedEof
        ));
        assert_eq!(session.stop_reason, StopReason::Error);
        assert!(session.next_event().unwrap().is_none());
    }

    #[test]
    fn poll_event_yields_idle_then_whole_split_frames() {
        use crate::trace::blocking::SessionPoll;
        use dreamvm_test_support::otp_harness::mock::{MockAdapter, mock_peer_info, mock_rpc};
        use std::io::Write;

        let bytes = include_bytes!("../../../../erly-trace/tests/fixtures/events/call-return.trc");
        let expected: Vec<_> = crate::deps::erly_trace_events::events(bytes)
            .map(Result::unwrap)
            .collect();
        for split in [2, 6] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            let (mut peer, _) = listener.accept().unwrap();
            peer.write_all(&bytes[..split]).unwrap();
            let (adapter, _sent) = MockAdapter::new(vec![]);
            let mut parent = TraceClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
            let mut session = TraceSession {
                parent: &mut parent,
                tracer: Some(TracerClient::new(BufReader::new(stream))),
                dbg_server: mock_dbg_server_pid(),
                limits: LimitTracker::new(crate::trace::blocking::Limits {
                    max_events: Some(expected.len() as u64),
                    max_duration: None,
                    read_timeout: Some(Duration::from_millis(20)),
                }),
                stopped: false,
                stop_reason: StopReason::UserStop,
                cleanup_done: true,
            };

            assert_eq!(session.poll_event().unwrap(), SessionPoll::Idle);
            assert_eq!(session.poll_event().unwrap(), SessionPoll::Idle);
            assert!(!session.stopped);
            assert_eq!(session.limits.events_seen(), 0);
            // The caller regains control even without a duration limit.
            peer.write_all(&bytes[split..]).unwrap();
            for event in &expected {
                assert_eq!(
                    session.poll_event().unwrap(),
                    SessionPoll::Event(Box::new(event.clone()))
                );
            }
            assert_eq!(session.poll_event().unwrap(), SessionPoll::Stopped);
            assert_eq!(session.stop_reason, StopReason::MaxEvents);
        }
    }

    #[test]
    fn poll_event_yields_idle_until_max_duration_then_stopped() {
        use crate::trace::blocking::SessionPoll;
        use dreamvm_test_support::otp_harness::mock::{MockAdapter, mock_peer_info, mock_rpc};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (_peer, _) = listener.accept().unwrap();
        let (adapter, _sent) = MockAdapter::new(vec![]);
        let mut parent = TraceClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
        let mut session = TraceSession {
            parent: &mut parent,
            tracer: Some(TracerClient::new(BufReader::new(stream))),
            dbg_server: mock_dbg_server_pid(),
            limits: LimitTracker::new(crate::trace::blocking::Limits {
                max_events: None,
                max_duration: Some(Duration::from_millis(100)),
                read_timeout: Some(Duration::from_millis(20)),
            }),
            stopped: false,
            stop_reason: StopReason::UserStop,
            cleanup_done: true,
        };

        // A thread delayed past the whole idle window sees Stopped on this
        // first poll instead of Idle; that is the same MaxDuration outcome
        // the loop below waits for, not a failure of the idle machinery.
        match session.poll_event().unwrap() {
            SessionPoll::Idle | SessionPoll::Stopped => {}
            SessionPoll::Event(event) => panic!("quiet peer sent an event: {event:?}"),
        }
        loop {
            match session.poll_event().unwrap() {
                SessionPoll::Idle => {}
                SessionPoll::Stopped => break,
                SessionPoll::Event(event) => panic!("quiet peer sent an event: {event:?}"),
            }
        }
        assert_eq!(session.stop_reason, StopReason::MaxDuration);
        assert_eq!(session.limits.events_seen(), 0);
        assert!(session.limits.duration() >= Duration::from_millis(100));
        assert!(session.limits.duration() < Duration::from_secs(1));
        assert_eq!(session.poll_event().unwrap(), SessionPoll::Stopped);
        assert!(session.next_event().unwrap().is_none());
    }

    // --- is_badrpc detection across all parsers ---

    #[test]
    fn check_setup_reply_detects_badrpc() {
        let reply = Term::Tuple(vec![
            Term::Atom(Atom::known("badrpc")),
            Term::Atom(Atom::known("nodedown")),
        ]);
        let err = check_setup_reply("dbg:tp", &reply).unwrap_err();
        assert!(
            matches!(err, TraceClientError::BadRpc { call: "dbg:tp", .. }),
            "expected BadRpc for dbg:tp, got {err:?}"
        );
    }

    #[test]
    fn parse_listen_port_reply_detects_badrpc() {
        let reply = Term::Tuple(vec![
            Term::Atom(Atom::known("badrpc")),
            Term::Atom(Atom::known("nodedown")),
        ]);
        let err = parse_listen_port_reply(&reply).unwrap_err();
        assert!(
            matches!(
                err,
                TraceClientError::BadRpc {
                    call: "dbg:trace_port_control",
                    ..
                }
            ),
            "expected BadRpc for dbg:trace_port_control, got {err:?}"
        );
    }

    // --- TracePatternRefused detection ---

    #[test]
    fn check_setup_reply_detects_four_tuple_failure() {
        // {ok, [{matched, 'node@host', 0, {error, some_reason}}]}
        // models the shape dbg:do_tp_on_nodes emits when per-node tp fails.
        let rpc_error = Term::Tuple(vec![
            Term::Atom(Atom::known("error")),
            Term::Atom(Atom::known("some_reason")),
        ]);
        let reply = Term::Tuple(vec![
            Term::Atom(Atom::known("ok")),
            Term::List {
                elements: vec![Term::Tuple(vec![
                    Term::Atom(Atom::known("matched")),
                    Term::Atom(Atom::known("node@host")),
                    Term::SmallInteger(0),
                    rpc_error.clone(),
                ])],
                tail: Box::new(Term::Nil),
            },
        ]);
        let err = check_setup_reply("dbg:tp", &reply).unwrap_err();
        match err {
            TraceClientError::TracePatternRefused {
                call,
                node,
                rpc_error: returned,
            } => {
                assert_eq!(call, "dbg:tp");
                assert_eq!(*node, Term::Atom(Atom::known("node@host")));
                assert_eq!(*returned, rpc_error);
            }
            other => panic!("expected TracePatternRefused, got {other:?}"),
        }
    }

    #[test]
    fn check_setup_reply_accepts_ok_match_list() {
        let reply = Term::Tuple(vec![
            Term::Atom(Atom::known("ok")),
            Term::List {
                elements: vec![Term::Tuple(vec![
                    Term::Atom(Atom::known("matched")),
                    Term::Atom(Atom::known("node@host")),
                    Term::SmallInteger(3),
                ])],
                tail: Box::new(Term::Nil),
            },
        ]);
        assert!(check_setup_reply("dbg:tp", &reply).is_ok());
    }

    fn saved_entry_reply() -> Term {
        Term::Tuple(vec![
            Term::Atom(Atom::known("ok")),
            Term::List {
                elements: vec![Term::Tuple(vec![
                    Term::Atom(Atom::known("saved")),
                    Term::SmallInteger(1),
                ])],
                tail: Box::new(Term::Nil),
            },
        ])
    }

    #[test]
    fn check_setup_reply_accepts_saved_pattern() {
        assert!(check_setup_reply("dbg:tp", &saved_entry_reply()).is_ok());
        assert!(check_setup_reply("dbg:tpl", &saved_entry_reply()).is_ok());
        assert!(check_setup_reply("dbg:tpe", &saved_entry_reply()).is_ok());
    }

    #[test]
    fn check_setup_reply_rejects_saved_entry_for_process_flags() {
        // OTP reserves `{saved, Id}` for pattern setup; the dbg:p
        // process-flag reply lists matched entries only.
        let err = check_setup_reply("dbg:p", &saved_entry_reply()).unwrap_err();
        assert!(
            matches!(err, TraceClientError::UnexpectedReply { call: "dbg:p", .. }),
            "expected UnexpectedReply for a saved entry on dbg:p, got {err:?}"
        );
    }

    #[test]
    fn check_setup_reply_rejects_malformed_match_items() {
        let malformed_items = [
            Term::Atom(Atom::known("matched")),
            Term::Tuple(vec![
                Term::Atom(Atom::known("unknown")),
                Term::Atom(Atom::known("node@host")),
                Term::SmallInteger(1),
            ]),
            Term::Tuple(vec![
                Term::Atom(Atom::known("matched")),
                Term::SmallInteger(7),
                Term::SmallInteger(1),
            ]),
            Term::Tuple(vec![
                Term::Atom(Atom::known("matched")),
                Term::Atom(Atom::known("node@host")),
                Term::Atom(Atom::known("one")),
            ]),
            Term::Tuple(vec![
                Term::Atom(Atom::known("matched")),
                Term::Atom(Atom::known("node@host")),
                Term::SmallInteger(1),
                Term::Atom(Atom::known("not_a_zero_count_failure")),
            ]),
            Term::Tuple(vec![
                Term::Atom(Atom::known("saved")),
                Term::SmallInteger(0),
            ]),
        ];

        for item in malformed_items {
            let reply = Term::Tuple(vec![
                Term::Atom(Atom::known("ok")),
                Term::List {
                    elements: vec![item.clone()],
                    tail: Box::new(Term::Nil),
                },
            ]);
            let error = check_setup_reply("dbg:tp", &reply).unwrap_err();
            assert!(
                matches!(
                    &error,
                    TraceClientError::UnexpectedReply {
                        call: "dbg:tp",
                        term,
                    } if **term == item
                ),
                "expected UnexpectedReply for {item:?}, got {error:?}"
            );
        }
    }

    #[test]
    fn check_setup_reply_surfaces_error() {
        let reply = Term::Tuple(vec![
            Term::Atom(Atom::known("error")),
            Term::Atom(Atom::known("badarg")),
        ]);
        let err = check_setup_reply("dbg:tp", &reply).unwrap_err();
        match &err {
            TraceClientError::RemoteRefused { call, reason } => {
                assert_eq!(*call, "dbg:tp");
                assert!(matches!(reason.as_ref(), Term::Atom(a) if a.as_str() == "badarg"));
            }
            other => panic!("expected RemoteRefused, got {other:?}"),
        }
    }

    #[test]
    fn check_setup_reply_unexpected_shape() {
        let reply = Term::Atom(Atom::known("yolo"));
        let err = check_setup_reply("dbg:tp", &reply).unwrap_err();
        assert!(matches!(
            err,
            TraceClientError::UnexpectedReply { call: "dbg:tp", .. }
        ));
    }

    #[test]
    fn parse_listen_port_reply_ok() {
        let reply = Term::Tuple(vec![Term::Atom(Atom::known("ok")), Term::Integer(54321)]);
        assert_eq!(parse_listen_port_reply(&reply).unwrap(), 54321);
    }

    #[test]
    fn parse_listen_port_reply_small_integer() {
        let reply = Term::Tuple(vec![Term::Atom(Atom::known("ok")), Term::SmallInteger(42)]);
        assert_eq!(parse_listen_port_reply(&reply).unwrap(), 42);
    }

    #[test]
    fn parse_listen_port_reply_error_term() {
        let reply = Term::Tuple(vec![
            Term::Atom(Atom::known("error")),
            Term::Atom(Atom::known("not_a_port")),
        ]);
        let err = parse_listen_port_reply(&reply).unwrap_err();
        assert!(matches!(
            err,
            TraceClientError::RemoteRefused {
                call: "dbg:trace_port_control",
                ..
            }
        ));
    }

    #[test]
    fn parse_listen_port_reply_unexpected_shape() {
        let reply = Term::Atom(Atom::known("nope"));
        let err = parse_listen_port_reply(&reply).unwrap_err();
        assert!(matches!(err, TraceClientError::UnexpectedReply { .. }));
    }

    #[test]
    fn check_setup_reply_non_list_second_element_is_unexpected() {
        // {ok, not_a_list} -- second element must be a list or Nil.
        let reply = Term::Tuple(vec![
            Term::Atom(Atom::known("ok")),
            Term::Atom(Atom::known("not_a_list")),
        ]);
        let err = check_setup_reply("dbg:tp", &reply).unwrap_err();
        assert!(matches!(
            err,
            TraceClientError::UnexpectedReply { call: "dbg:tp", .. }
        ));
    }

    #[test]
    fn check_setup_reply_improper_list_is_unexpected() {
        let payload = Term::List {
            elements: vec![Term::Tuple(vec![
                Term::Atom(Atom::known("matched")),
                Term::Atom(Atom::known("node@host")),
                Term::SmallInteger(1),
            ])],
            tail: Box::new(Term::Atom(Atom::known("improper_tail"))),
        };
        let reply = Term::Tuple(vec![Term::Atom(Atom::known("ok")), payload.clone()]);
        let err = check_setup_reply("dbg:tp", &reply).unwrap_err();
        assert!(
            matches!(
                &err,
                TraceClientError::UnexpectedReply {
                    call: "dbg:tp",
                    term,
                } if **term == payload
            ),
            "expected UnexpectedReply for an improper match list, got {err:?}"
        );
    }

    // --- validate-before-transport connect ordering ---

    #[test]
    fn connect_rejects_zero_creation_before_any_network_io() {
        use crate::deps::erly_erldist_blocking::ConnectOptions;
        use crate::trace::blocking::{HandshakeIdentity, HandshakeRole};

        let local = HandshakeIdentity::new(
            NodeName::parse("erly@127.0.0.1").expect("valid node name"),
            0,
            HandshakeRole::Initiator,
            crate::deps::erly_erldist::DFlags::default(),
        );
        let peer = NodeName::parse("peer@127.0.0.1").expect("valid peer name");
        let err = TraceClient::connect(&local, &peer, "cookie", &ConnectOptions::default())
            .err()
            .expect("zero creation must be rejected");
        assert!(
            matches!(err, TraceClientError::ZeroCreation(_)),
            "expected ZeroCreation before any transport work, got {err:?}"
        );
    }

    // --- trace_port spec-fun reply shape ---

    #[test]
    fn trace_port_spec_reply_must_be_a_fun() {
        use dreamvm_test_support::otp_harness::mock::{MockAdapter, mock_peer_info, mock_rpc};

        let (adapter, _sent) = MockAdapter::new(vec![Term::Atom(Atom::known("not_a_fun"))]);
        let mut live = TraceClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
        let recipe = Recipe {
            patterns: vec![],
            processes: crate::trace::blocking::ProcessSelector::All,
            flags: crate::trace::blocking::ProcessFlags::default(),
            limits: crate::trace::blocking::Limits::default(),
        };
        let err = live.trace(&recipe).err().expect("expected error");
        assert!(
            matches!(
                err,
                TraceClientError::UnexpectedReply {
                    call: "dbg:trace_port",
                    ..
                }
            ),
            "expected UnexpectedReply for a non-fun trace_port reply, got {err:?}"
        );
    }

    #[test]
    fn trace_port_spec_reply_arity_one_fun_is_rejected() {
        use dreamvm_test_support::otp_harness::mock::{MockAdapter, mock_peer_info, mock_rpc};

        // The remote tracer calls the factory with zero arguments, so an
        // arity-1 fun cannot be the factory result and must not reach
        // dbg:tracer.
        let (adapter, _sent) = MockAdapter::new(vec![Term::Export(erly_etf::Export {
            module: Atom::known("dbg"),
            function: Atom::known("trace_port_ip"),
            arity: 1,
        })]);
        let mut live = TraceClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
        let recipe = Recipe {
            patterns: vec![],
            processes: crate::trace::blocking::ProcessSelector::All,
            flags: crate::trace::blocking::ProcessFlags::default(),
            limits: crate::trace::blocking::Limits::default(),
        };
        let err = live.trace(&recipe).err().expect("expected error");
        assert!(
            matches!(
                err,
                TraceClientError::UnexpectedReply {
                    call: "dbg:trace_port",
                    ..
                }
            ),
            "expected UnexpectedReply for an arity-1 factory fun, got {err:?}"
        );
    }

    #[test]
    fn trace_port_spec_reply_fun_shape_is_accepted() {
        use dreamvm_test_support::otp_harness::mock::{MockAdapter, mock_peer_info, mock_rpc};

        // The fun placeholder gets the client to step 2; the tracer reply
        // is a plain atom so the run fails there with a *tracer* error,
        // proving the spec-fun gate did not fire first.
        let port_fun = Term::Export(erly_etf::Export {
            module: Atom::known("dbg"),
            function: Atom::known("trace_port_ip"),
            arity: 0,
        });
        let (adapter, _sent) = MockAdapter::new(vec![port_fun, Term::Atom(Atom::known("refused"))]);
        let mut live = TraceClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
        let recipe = Recipe {
            patterns: vec![],
            processes: crate::trace::blocking::ProcessSelector::All,
            flags: crate::trace::blocking::ProcessFlags::default(),
            limits: crate::trace::blocking::Limits::default(),
        };
        let err = live.trace(&recipe).err().expect("expected error");
        assert!(
            matches!(
                err,
                TraceClientError::UnexpectedReply {
                    call: "dbg:tracer",
                    ..
                }
            ),
            "expected the failure to surface at dbg:tracer, got {err:?}"
        );
    }

    // --- listen-port bounds ---

    #[test]
    fn parse_listen_port_reply_rejects_zero() {
        // The trace-ip driver resolves an ephemeral allocation before
        // reporting, so a success reply of zero is a protocol violation,
        // not a usable destination.
        for zero in [Term::SmallInteger(0), Term::Integer(0)] {
            let reply = Term::Tuple(vec![Term::Atom(Atom::known("ok")), zero]);
            let err = parse_listen_port_reply(&reply).unwrap_err();
            assert!(
                matches!(
                    err,
                    TraceClientError::UnexpectedReply {
                        call: "dbg:trace_port_control",
                        ..
                    }
                ),
                "expected UnexpectedReply for a zero listen port, got {err:?}"
            );
        }
        assert_eq!(
            parse_listen_port_reply(&Term::Tuple(vec![
                Term::Atom(Atom::known("ok")),
                Term::Integer(1)
            ]))
            .unwrap(),
            1,
            "the smallest usable port stays accepted"
        );
    }
}
