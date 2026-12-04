//! `TraceTokioClient` and `TraceTokioSession` runtime.

use std::io::{BufReader, Read};
use std::net::TcpStream;
use std::time::Duration;

use crate::deps::erly_erldist::{AsyncAdapter, HandshakeIdentity, PeerInfo};
use crate::deps::erly_rpc::{LocalCaller, Rpc, RpcEnvelope, is_badrpc, take_badrpc_reason};
use crate::deps::erly_rpc_tokio::{AsyncClient, ShutdownResult};
use crate::trace::blocking::{_recipe_internals as recipe, Recipe, TraceClientError};
use crate::tracer_client::{TraceEvent, TracerClient, TracerError, is_idle_timeout};
use erly_etf::Term;
use erly_symbols::{Atom, NodeName, Pid};

use crate::trace::tokio::error::TraceTokioClientError;

type TraceStream = BufReader<TcpStream>;

struct TraceReadMessage {
    result: Result<Option<TraceEvent>, TracerError>,
    stop_reason: Option<StopReason>,
}

struct TraceReader {
    messages: tokio::sync::mpsc::Receiver<TraceReadMessage>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl TraceReader {
    fn spawn(tracer: TracerClient<TraceStream>, limits: recipe::LimitTracker) -> Self {
        Self::spawn_with_timeout(tracer, limits, |reader, read_timeout| {
            configure_read_timeout(reader.get_mut(), read_timeout)
        })
    }

    #[cfg(test)]
    fn spawn_unconfigured<R>(tracer: TracerClient<R>, limits: recipe::LimitTracker) -> Self
    where
        R: Read + Send + 'static,
    {
        Self::spawn_with_timeout(tracer, limits, |_, _| Ok(()))
    }

    fn spawn_with_timeout<R, F>(
        mut tracer: TracerClient<R>,
        mut limits: recipe::LimitTracker,
        mut configure_timeout: F,
    ) -> Self
    where
        R: Read + Send + 'static,
        F: FnMut(&mut R, Option<Duration>) -> std::io::Result<()> + Send + 'static,
    {
        // A single queued event bounds read-ahead while keeping the blocking
        // reader independent of the async caller's polling cadence.
        let (sender, messages) = tokio::sync::mpsc::channel(1);
        let task = tokio::task::spawn_blocking(move || {
            loop {
                if let recipe::LimitDecision::StopMaxDuration = limits.check_duration() {
                    let _ = sender.blocking_send(TraceReadMessage {
                        result: Ok(None),
                        stop_reason: Some(StopReason::MaxDuration),
                    });
                    break;
                }

                let read_timeout = limits.effective_read_timeout();
                if read_timeout.is_some_and(|timeout| timeout.is_zero()) {
                    let _ = sender.blocking_send(TraceReadMessage {
                        result: Ok(None),
                        stop_reason: Some(StopReason::MaxDuration),
                    });
                    break;
                }
                if let Err(error) = configure_timeout(tracer.get_mut(), read_timeout) {
                    let _ = sender.blocking_send(TraceReadMessage {
                        result: Err(TracerError::Io(error)),
                        stop_reason: Some(StopReason::Error),
                    });
                    break;
                }

                // Resumable pull: an idle read timeout must not latch the
                // client's finished flag, or every later read would
                // short-circuit to a closed stream.
                let message = match tracer.next_event_resumable() {
                    Ok(Some(event)) => {
                        let stop_reason = match limits.record_event() {
                            recipe::LimitDecision::Continue => None,
                            recipe::LimitDecision::StopMaxEvents => Some(StopReason::MaxEvents),
                            recipe::LimitDecision::StopMaxDuration => Some(StopReason::MaxDuration),
                        };
                        TraceReadMessage {
                            result: Ok(Some(event)),
                            stop_reason,
                        }
                    }
                    Ok(None) => TraceReadMessage {
                        result: Ok(None),
                        stop_reason: Some(StopReason::RemoteClosed),
                    },
                    // An idle read timeout is resumable, not terminal:
                    // the socket stays open and partial frame bytes are
                    // retained. It ends the session cleanly only when
                    // the wall-clock cap has elapsed. Framing, decoding,
                    // and other transport failures keep their error
                    // precedence and are never rewritten into a clean
                    // duration stop.
                    Err(TracerError::Io(error)) if is_idle_timeout(&error) => {
                        // `check_duration` never reports StopMaxEvents.
                        match limits.check_duration() {
                            recipe::LimitDecision::StopMaxDuration => TraceReadMessage {
                                result: Ok(None),
                                stop_reason: Some(StopReason::MaxDuration),
                            },
                            recipe::LimitDecision::Continue
                            | recipe::LimitDecision::StopMaxEvents => TraceReadMessage {
                                result: Ok(None),
                                stop_reason: None,
                            },
                        }
                    }
                    Err(error) => TraceReadMessage {
                        result: Err(error),
                        stop_reason: Some(StopReason::Error),
                    },
                };
                let finished = message.stop_reason.is_some();

                if sender.blocking_send(message).is_err() || finished {
                    break;
                }
            }
        });

        Self {
            messages,
            task: Some(task),
        }
    }

    async fn next_message(&mut self) -> Result<TraceReadMessage, TraceTokioClientError> {
        if let Some(message) = self.messages.recv().await {
            return Ok(message);
        }

        // The channel is closed: the reader task has dropped its sender.
        // Poll the join handle in place so a cancelled await cannot lose
        // the sole handle (a taken-and-dropped `JoinHandle` detaches the
        // worker and would panic the next call on the emptied field).
        // Await it exactly once: a completed `JoinHandle` panics if
        // polled again, so the finished handle is removed before the
        // error surfaces. `next_event` treats this outcome as terminal
        // (it marks the session stopped and returns the error), so no
        // later call re-enters the join.
        let joined = std::future::poll_fn(|cx| {
            let task = self
                .task
                .as_mut()
                .expect("trace reader task is only awaited after its channel closes");
            std::pin::Pin::new(task).poll(cx)
        })
        .await;
        self.task = None;
        match joined {
            Ok(()) => Err(TraceTokioClientError::TraceStream(TracerError::Io(
                std::io::Error::other("trace reader exited without a terminal message"),
            ))),
            Err(error) => Err(TraceTokioClientError::TraceStream(TracerError::Io(
                std::io::Error::other(error),
            ))),
        }
    }
}

/// Map a `TraceClientError` from the blocking recipe encoders into the
/// equivalent `TraceTokioClientError`.
///
/// The recipe encoders (encode_recipe_envelopes, Limits::validate) return
/// `TraceClientError`; only `InvalidRecipe` can occur from encoding.
/// Any other variant (Connect, Adapter, ...) would indicate a programming
/// error in the encoder, surfaced as InvalidRecipe with a static message.
fn map_recipe_error(e: TraceClientError) -> TraceTokioClientError {
    match e {
        TraceClientError::InvalidRecipe(msg) => TraceTokioClientError::InvalidRecipe(msg),
        _ => TraceTokioClientError::InvalidRecipe("unexpected error from recipe encoder"),
    }
}

/// An async live tracer attached to a remote BEAM node.
///
/// Owns the dist control plane (via [`AsyncClient`]) and a [`Rpc`] state
/// machine. At most one [`TraceTokioSession`] can be active at a time;
/// the borrow on `&'a mut self` enforces this at compile time.
///
/// Generic over the control-plane adapter so tests can substitute a
/// recording mock; production code uses the default
/// [`erly_dist::tokio::DistConnection`] adapter via
/// [`TraceTokioClient::connect`].
pub struct TraceTokioClient<A: AsyncAdapter + Send + 'static> {
    inner: AsyncClient<A, TraceTokioClientError>,
    peer_info: PeerInfo,
}

impl TraceTokioClient<crate::deps::erly_erldist_tokio::DistConnection> {
    /// Connect to a remote BEAM node and prepare for tracing.
    pub async fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &crate::deps::erly_erldist_tokio::ConnectOptions,
    ) -> Result<Self, TraceTokioClientError> {
        let lc = LocalCaller::try_from(local).map_err(TraceTokioClientError::ZeroCreation)?;
        let conn = crate::deps::erly_erldist_tokio::connect(local, peer, cookie, options)
            .await
            .map_err(TraceTokioClientError::Connect)?;
        let peer_info = conn.peer().clone();
        let rpc = Rpc::new(lc, false);
        let inner = AsyncClient::spawn(conn, rpc);
        Ok(Self { inner, peer_info })
    }
}

impl<A: AsyncAdapter + Send + 'static> TraceTokioClient<A> {
    /// Build a `TraceTokioClient` from caller-supplied parts.
    ///
    /// Constructor for wiring a non-default transport (TLS, bespoke)
    /// for the control connection (the `dbg` setup and teardown RPCs).
    /// Bypasses [`TraceTokioClient::connect`] when the caller
    /// already holds an authenticated `(adapter, rpc, peer_info)`
    /// triple -- chain several client constructors on a single
    /// connection without re-running EPMD lookup + dist handshake.
    /// Also the entry point tests use to drive the lifecycle through
    /// a recording `dreamvm_test_support::otp_harness::mock_async::MockAsyncAdapter`.
    ///
    /// The adapter covers the control connection only. The trace data
    /// stream is separate: session setup always opens its own plain TCP
    /// socket to the tracer listen port, so a bespoke control transport
    /// needs its own data path too.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self {
            inner: AsyncClient::spawn(adapter, rpc),
            peer_info,
        }
    }

    /// The per-call RPC timeout.
    pub fn rpc_timeout(&self) -> Duration {
        self.inner.rpc_timeout()
    }

    /// Set the per-call RPC timeout.
    pub fn set_rpc_timeout(&mut self, timeout: Duration) {
        self.inner.set_rpc_timeout(timeout);
    }

    /// The validated identity of the remote peer.
    pub fn peer(&self) -> &PeerInfo {
        &self.peer_info
    }

    /// Verify peer reachability with a side-effect-free `erlang:node/0` RPC.
    ///
    /// Returns the node atom reported by the connected peer. This exercises
    /// the distribution control plane without starting a trace session.
    pub async fn probe(&mut self) -> Result<Atom, TraceTokioClientError> {
        let mut term = self
            .inner
            .run_rpc(RpcEnvelope {
                module: Atom::known("erlang"),
                function: Atom::known("node"),
                args: Term::Nil,
                label: "erlang:node",
            })
            .await?;
        if let Some(reason) = take_badrpc_reason(&mut term) {
            return Err(TraceTokioClientError::BadRpc {
                call: "erlang:node",
                reason: Box::new(reason),
            });
        }
        match &term {
            Term::Atom(atom) => Ok(atom.clone()),
            _ => Err(TraceTokioClientError::UnexpectedReply {
                call: "erlang:node",
                term: Box::new(term),
            }),
        }
    }

    /// Graceful shutdown of the async driver task.
    ///
    /// Returns [`ShutdownResult`] so callers can observe whether the driver
    /// task exited cleanly (`clean: true`) or panicked (`clean: false`).
    /// Callers who do not care can use `let _ = client.close().await`.
    pub async fn close(self) -> ShutdownResult {
        self.inner.shutdown().await
    }

    /// Install `recipe` on the remote node and start a live trace session.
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
    /// Returns a [`TraceTokioSession`] that yields typed events. The
    /// `&mut self` borrow keeps the session alive; at most one session
    /// can be active per client.
    pub async fn trace(
        &mut self,
        recipe_cfg: &Recipe,
    ) -> Result<TraceTokioSession<'_, A>, TraceTokioClientError> {
        recipe_cfg.validate().map_err(map_recipe_error)?;

        // Step 1: ask the remote node for an ip-port spec fun.
        let mut port_fun = self
            .inner
            .run_rpc(recipe::encode_trace_port_spec_call())
            .await?;
        if let Some(reason) = take_badrpc_reason(&mut port_fun) {
            return Err(TraceTokioClientError::BadRpc {
                call: "dbg:trace_port",
                reason: Box::new(reason),
            });
        }
        // The spec-fun reply must be a zero-argument fun term (the
        // remote tracer calls the factory with no arguments). Anything
        // else would be forwarded as the fun argument to `dbg:tracer/2`
        // below and surface as a confusing `dbg:tracer` failure, so
        // classify it against the call that produced it.
        if !recipe::is_zero_arg_fun(&port_fun) {
            return Err(TraceTokioClientError::UnexpectedReply {
                call: "dbg:trace_port",
                term: Box::new(port_fun),
            });
        }

        // Step 2: install the tracer using the spec fun. A successful
        // install acknowledges the dbg server pid that now owns our
        // tracer and trace session; teardown and rollback target that
        // pid.
        let mut tracer_reply = self
            .inner
            .run_rpc(recipe::encode_tracer_call(port_fun))
            .await?;
        if let Some(reason) = take_badrpc_reason(&mut tracer_reply) {
            return Err(TraceTokioClientError::BadRpc {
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
                return Err(TraceTokioClientError::RemoteRefused {
                    call: "dbg:tracer",
                    reason: Box::new(elements[1].clone()),
                });
            }
            _ => {
                return Err(TraceTokioClientError::UnexpectedReply {
                    call: "dbg:tracer",
                    term: Box::new(tracer_reply),
                });
            }
        };

        // Steps 3-5: run after the tracer is installed. Any error triggers
        // a best-effort cleanup before propagating. The guard keeps that
        // cleanup ownership across cancellation: a caller that drops the
        // setup future during this window cannot reach the explicit
        // rollback branch below, so the guard's `Drop` queues the same
        // best-effort destroy cast the session destructor uses.
        let mut cleanup_guard = TraceSetupGuard {
            client: &self.inner,
            dbg_server: Some(dbg_server.clone()),
        };
        let setup_result = self.setup_after_tracer(recipe_cfg).await;
        match setup_result {
            Ok(tracer_client) => {
                // The session owns cleanup from here on.
                cleanup_guard.disarm();
                Ok(TraceTokioSession {
                    client: &self.inner,
                    tracer: Some(tracer_client),
                    reader: None,
                    dbg_server,
                    limits: recipe::LimitTracker::new(recipe_cfg.limits),
                    stopped: false,
                    stop_reason: StopReason::UserStop,
                    cleanup_done: false,
                })
            }
            Err(setup_err) => {
                // Best-effort awaited cleanup; the guard stays armed so a
                // cancellation during this await still queues the cast.
                let _ = self
                    .inner
                    .run_rpc(recipe::encode_session_destroy_call(&dbg_server))
                    .await;
                cleanup_guard.disarm();
                Err(setup_err)
            }
        }
    }

    /// Steps 3-5 of trace setup, after the remote tracer is running.
    async fn setup_after_tracer(
        &self,
        recipe_cfg: &Recipe,
    ) -> Result<TracerClient<TraceStream>, TraceTokioClientError> {
        // Step 3: ask for the listen port.
        let listen_port = {
            let node_atom = node_atom(&self.peer_info.name)?;
            let reply = self
                .inner
                .run_rpc(recipe::encode_trace_port_control_call(node_atom))
                .await?;
            parse_listen_port_reply(&reply)?
        };

        // Step 4a: install the receive match spec on the traced dbg
        // session for every receive-enabled session.
        // `dbg:session_destroy` releases the session's patterns, so a
        // cached per-client success would be stale after the first
        // session. The operation is idempotent.
        if recipe_cfg.flags.recv {
            let env = recipe::encode_receive_match_spec_call();
            let label = env.label;
            let reply = self.inner.run_rpc(env).await?;
            check_setup_reply(label, &reply)?;
        }

        // Step 4b: install patterns and process flags.
        let envelopes = recipe::encode_recipe_envelopes(recipe_cfg).map_err(map_recipe_error)?;
        for env in envelopes {
            let label = env.label;
            let reply = self.inner.run_rpc(env).await?;
            check_setup_reply(label, &reply)?;
        }

        // Step 5: connect to the tracer port.
        let host = self.peer_info.name.host();
        connect_tracer_port(host, listen_port, recipe_cfg.limits.read_timeout).await
    }
}

/// Cleanup owner for the window between the remote tracer
/// acknowledgement and [`TraceTokioSession`] construction.
///
/// `TraceTokioClient::trace` awaits several RPCs and a TCP connect after
/// the peer has published the tracer. If the caller cancels the setup
/// future during that window, no session exists to run
/// `dbg:session_destroy`, so the guard's `Drop` queues the same
/// best-effort destroy cast the session destructor uses. Disarm exactly
/// once when ownership transfers to the session or the awaited rollback
/// has completed.
struct TraceSetupGuard<'a, A: AsyncAdapter + Send + 'static> {
    client: &'a AsyncClient<A, TraceTokioClientError>,
    dbg_server: Option<Pid>,
}

impl<A: AsyncAdapter + Send + 'static> TraceSetupGuard<'_, A> {
    fn disarm(&mut self) {
        self.dbg_server = None;
    }
}

impl<A: AsyncAdapter + Send + 'static> Drop for TraceSetupGuard<'_, A> {
    fn drop(&mut self) {
        if let Some(dbg_server) = self.dbg_server.take() {
            let _ = self
                .client
                .try_rpc_cast(recipe::encode_session_destroy_call(&dbg_server));
        }
    }
}

/// A live async trace session.
///
/// Yields typed events from the remote tracer port until the caller calls
/// [`TraceTokioSession::stop`] or the remote closes. The tracer TCP stream is
/// driven by one persistent `tokio::task::spawn_blocking` reader so the async
/// runtime is not blocked on reads and per-event task allocation is avoided.
///
/// **Cleanup**: call [`stop`](TraceTokioSession::stop) for a clean shutdown
/// with a checked `dbg:session_destroy(Pid)` round trip against the dbg
/// server that acknowledged the tracer install. Dropping an unstopped
/// session queues a best-effort destroy cast through the runtime-owned RPC
/// driver, including when no Tokio runtime is currently entered.
pub struct TraceTokioSession<'a, A: AsyncAdapter + Send + 'static> {
    client: &'a AsyncClient<A, TraceTokioClientError>,
    tracer: Option<TracerClient<TraceStream>>,
    reader: Option<TraceReader>,
    dbg_server: Pid,
    limits: recipe::LimitTracker,
    stopped: bool,
    stop_reason: StopReason,
    cleanup_done: bool,
}

impl<'a, A: AsyncAdapter + Send + 'static> TraceTokioSession<'a, A> {
    /// Pull the next typed event asynchronously.
    ///
    /// The tracer stream is driven by one persistent blocking reader and a
    /// bounded channel, so the async runtime is not blocked on the TCP read
    /// and no task is allocated per event. Returns `Ok(None)` on clean stop
    /// (limit reached, remote closed, or session stopped); `Err(_)` on
    /// framing, transport, or RPC failure. An idle read timeout
    /// (`read_timeout`) does not end the session: like the blocking
    /// sibling, the read is retried until an event arrives, a limit fires,
    /// or the remote closes.
    ///
    /// Cancellation-safe: cancelling this future does not remove a message
    /// from the channel. The persistent reader retains the in-flight socket
    /// read, and the next call yields that event or error.
    pub async fn next_event(&mut self) -> Result<Option<TraceEvent>, TraceTokioClientError> {
        if self.stopped {
            return Ok(None);
        }

        if self.reader.is_none() {
            // Enforce the wall-clock cap before starting each read. Mirrors
            // the blocking sibling (`erly_inspect::trace::blocking` session.rs): a
            // quiet stream that has already exceeded `max_duration` stops
            // here rather than starting the persistent reader.
            if let recipe::LimitDecision::StopMaxDuration = self.limits.check_duration() {
                self.stopped = true;
                self.stop_reason = StopReason::MaxDuration;
                return Ok(None);
            }

            let tracer = match self.tracer.take() {
                Some(t) => t,
                None => {
                    self.stopped = true;
                    self.stop_reason = StopReason::RemoteClosed;
                    return Ok(None);
                }
            };

            self.reader = Some(TraceReader::spawn(tracer, self.limits.fork()));
        }

        loop {
            let message_result = self
                .reader
                .as_mut()
                .expect("trace reader installed above")
                .next_message()
                .await;
            let message = match message_result {
                Ok(message) => message,
                Err(error) => {
                    self.stopped = true;
                    self.stop_reason = StopReason::Error;
                    return Err(error);
                }
            };

            match message.result {
                Ok(Some(event)) => {
                    let _ = self.limits.record_event();
                    if let Some(reason) = message.stop_reason {
                        self.stopped = true;
                        self.stop_reason = reason;
                    }
                    return Ok(Some(event));
                }
                Ok(None) => {
                    let Some(reason) = message.stop_reason else {
                        // Idle read timeout: the reader keeps the stream
                        // open and retains partial frame bytes; keep
                        // waiting for the next message.
                        continue;
                    };
                    self.stopped = true;
                    self.stop_reason = reason;
                    return Ok(None);
                }
                Err(error) => {
                    self.stopped = true;
                    self.stop_reason = message.stop_reason.unwrap_or(StopReason::Error);
                    return Err(TraceTokioClientError::TraceStream(error));
                }
            }
        }
    }

    /// Stop the session early, destroying the acquired dbg session and
    /// returning a [`TraceSummary`].
    pub async fn stop(mut self) -> Result<TraceSummary, TraceTokioClientError> {
        let prior_stopped = self.stopped;
        self.stopped = true;
        if !prior_stopped {
            self.stop_reason = StopReason::UserStop;
        }
        let result = self.run_cleanup_rpc().await;
        self.cleanup_done = true;
        drop(self.tracer.take());
        drop(self.reader.take());
        let summary = TraceSummary {
            events_seen: self.limits.events_seen(),
            stop_reason: self.stop_reason,
            duration: self.limits.duration(),
        };
        result.map(|()| summary)
    }

    /// Send `dbg:session_destroy(Pid)` for the acquired dbg server and
    /// wait for the reply.
    async fn run_cleanup_rpc(&self) -> Result<(), TraceTokioClientError> {
        let env = recipe::encode_session_destroy_call(&self.dbg_server);
        let label = env.label;
        let mut reply = self.client.run_rpc(env).await?;
        if let Some(reason) = take_badrpc_reason(&mut reply) {
            return Err(TraceTokioClientError::BadRpc {
                call: label,
                reason: Box::new(reason),
            });
        }
        match &reply {
            Term::Atom(a) if a.as_str() == "ok" => Ok(()),
            _ => Err(TraceTokioClientError::UnexpectedReply {
                call: label,
                term: Box::new(reply),
            }),
        }
    }
}

impl<A: AsyncAdapter + Send + 'static> Drop for TraceTokioSession<'_, A> {
    fn drop(&mut self) {
        if self.cleanup_done {
            return;
        }
        let _ = self
            .client
            .try_rpc_cast(recipe::encode_session_destroy_call(&self.dbg_server));
        self.cleanup_done = true;
    }
}

/// Outcome of a [`TraceTokioSession`].
#[derive(Debug, Clone)]
pub struct TraceSummary {
    /// Number of trace events delivered by [`TraceTokioSession::next_event`].
    pub events_seen: u64,
    /// Why the session ended.
    pub stop_reason: StopReason,
    /// Wall-clock time from session creation through cleanup.
    pub duration: Duration,
}

/// Reason a [`TraceTokioSession`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    /// `Limits::max_events` reached.
    MaxEvents,
    /// `Limits::max_duration` elapsed.
    MaxDuration,
    /// Remote tracer closed the TCP socket (orderly).
    RemoteClosed,
    /// Caller invoked [`TraceTokioSession::stop`].
    UserStop,
    /// Transport or RPC error.
    Error,
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn check_setup_reply(label: &'static str, reply: &Term) -> Result<(), TraceTokioClientError> {
    if let Some(reason) = is_badrpc(reply) {
        return Err(TraceTokioClientError::BadRpc {
            call: label,
            reason: Box::new(reason.clone()),
        });
    }
    match reply {
        Term::Tuple(elements) if elements.len() >= 2 && atom_eq(&elements[0], "error") => {
            Err(TraceTokioClientError::RemoteRefused {
                call: label,
                reason: Box::new(elements[1].clone()),
            })
        }
        Term::Tuple(elements) if elements.len() == 2 && atom_eq(&elements[0], "ok") => {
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
                                return Err(TraceTokioClientError::TracePatternRefused {
                                    call: label,
                                    node: Box::new(t[1].clone()),
                                    rpc_error: Box::new(t[3].clone()),
                                });
                            }
                            Term::Tuple(t)
                                if t.len() == 2
                                    && atom_eq(&t[0], "saved")
                                    && is_pattern_id(&t[1])
                                    && recipe::accepts_saved_entries(label) => {}
                            _ => {
                                return Err(TraceTokioClientError::UnexpectedReply {
                                    call: label,
                                    term: Box::new(item.clone()),
                                });
                            }
                        }
                    }
                    Ok(())
                }
                other => Err(TraceTokioClientError::UnexpectedReply {
                    call: label,
                    term: Box::new(other.clone()),
                }),
            }
        }
        _ => Err(TraceTokioClientError::UnexpectedReply {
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

fn parse_listen_port_reply(reply: &Term) -> Result<u16, TraceTokioClientError> {
    if let Some(reason) = is_badrpc(reply) {
        return Err(TraceTokioClientError::BadRpc {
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
                _ => Err(TraceTokioClientError::UnexpectedReply {
                    call: "dbg:trace_port_control",
                    term: Box::new(reply.clone()),
                }),
            }
        }
        Term::Tuple(elements) if elements.len() >= 2 && atom_eq(&elements[0], "error") => {
            Err(TraceTokioClientError::RemoteRefused {
                call: "dbg:trace_port_control",
                reason: Box::new(elements[1].clone()),
            })
        }
        _ => Err(TraceTokioClientError::UnexpectedReply {
            call: "dbg:trace_port_control",
            term: Box::new(reply.clone()),
        }),
    }
}

async fn connect_tracer_port(
    host: &str,
    port: u16,
    read_timeout: Option<Duration>,
) -> Result<TracerClient<TraceStream>, TraceTokioClientError> {
    connect_tracer_stream(host, port, read_timeout)
        .await
        .map(TracerClient::new)
}

async fn connect_tracer_stream(
    host: &str,
    port: u16,
    read_timeout: Option<Duration>,
) -> Result<TraceStream, TraceTokioClientError> {
    let host = host.to_owned();
    tokio::task::spawn_blocking(move || {
        // Same connect-bound contract as the blocking sibling: the TCP
        // connect is bounded by the caller's read timeout when one is
        // configured; `None` keeps the OS default. DNS resolution stays
        // outside that bound.
        let stream = match read_timeout {
            Some(bound) => crate::tracer_client::connect_with_timeout((host.as_str(), port), bound),
            None => TcpStream::connect((host.as_str(), port)),
        }
        .map_err(TraceTokioClientError::TracerListen)?;
        configure_read_timeout(&stream, read_timeout)
            .map_err(TraceTokioClientError::TracerListen)?;
        Ok(BufReader::new(stream))
    })
    .await
    .map_err(|e| TraceTokioClientError::TracerListen(std::io::Error::other(e)))?
}

fn configure_read_timeout(
    stream: &TcpStream,
    read_timeout: Option<Duration>,
) -> std::io::Result<()> {
    stream.set_read_timeout(read_timeout)
}

fn node_atom(node_name: &erly_symbols::NodeName) -> Result<Atom, TraceTokioClientError> {
    Atom::from_utf8(node_name.as_str().as_bytes()).map_err(|_| {
        TraceTokioClientError::InvalidRecipe("peer node name does not fit in an OTP atom")
    })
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
    use std::io::Cursor;

    /// Placeholder dbg-server pid for sessions built outside `trace()`.
    fn mock_dbg_server_pid() -> Pid {
        Pid::new(Atom::known("target@127.0.0.1"), 1, 0, 1)
    }

    fn drop_frame(count: u32) -> Vec<u8> {
        let mut frame = vec![1];
        frame.extend_from_slice(&count.to_be_bytes());
        frame
    }

    async fn connected_tracer_stream(read_timeout: Option<Duration>) -> TraceStream {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind listener");
        let port = listener.local_addr().expect("listener address").port();
        let accept = std::thread::spawn(move || listener.accept().expect("accept tracer client"));
        let stream = connect_tracer_stream("127.0.0.1", port, read_timeout)
            .await
            .expect("connect tracer stream");
        let _ = accept.join().expect("accept thread");
        stream
    }

    #[tokio::test]
    async fn tracer_port_connect_is_awaitable() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind listener");
        let port = listener.local_addr().expect("listener address").port();
        let accept = std::thread::spawn(move || listener.accept().expect("accept tracer client"));

        let client = connect_tracer_port("127.0.0.1", port, None)
            .await
            .expect("connect tracer port");
        drop(client);
        let _ = accept.join().expect("accept thread");
    }

    #[tokio::test]
    async fn tracer_port_uses_default_read_timeout() {
        let read_timeout = crate::trace::blocking::Limits::default().read_timeout;
        let stream = connected_tracer_stream(read_timeout).await;

        assert_eq!(
            stream.get_ref().read_timeout().expect("read timeout"),
            read_timeout
        );
    }

    #[tokio::test]
    async fn tracer_port_uses_custom_read_timeout() {
        let read_timeout = Some(Duration::from_secs(2));
        let stream = connected_tracer_stream(read_timeout).await;

        assert_eq!(
            stream.get_ref().read_timeout().expect("read timeout"),
            read_timeout
        );
    }

    #[tokio::test]
    async fn quiet_stream_stops_at_remaining_max_duration() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind listener");
        let addr = listener.local_addr().expect("listener address");
        let (release, wait_for_release) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let (_stream, _) = listener.accept().expect("accept tracer client");
            let _ = wait_for_release.recv_timeout(Duration::from_secs(2));
        });
        let stream = TcpStream::connect(addr).expect("connect tracer stream");
        let tracer = TracerClient::new(BufReader::new(stream));
        let limits = recipe::LimitTracker::new(crate::trace::blocking::Limits {
            max_events: None,
            max_duration: Some(Duration::from_millis(50)),
            read_timeout: None,
        });
        let mut reader = TraceReader::spawn(tracer, limits);

        let started = std::time::Instant::now();
        let message = reader.next_message().await.expect("duration stop message");

        assert!(matches!(
            message,
            TraceReadMessage {
                result: Ok(None),
                stop_reason: Some(StopReason::MaxDuration),
            }
        ));
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "remaining max_duration must tighten an otherwise unbounded read"
        );
        release.send(()).expect("release server");
        server.join().expect("server thread");
    }

    #[tokio::test]
    async fn trace_reader_pump_streams_multiple_events() {
        let mut frames = drop_frame(3);
        frames.extend_from_slice(&drop_frame(5));
        let tracer = TracerClient::new(std::io::Cursor::new(frames));
        let limits = recipe::LimitTracker::new(crate::trace::blocking::Limits::default());
        let mut reader = TraceReader::spawn_unconfigured(tracer, limits);

        let first = reader.next_message().await.expect("first reader message");
        assert!(matches!(
            first,
            TraceReadMessage {
                result: Ok(Some(TraceEvent::Drop(3))),
                stop_reason: None,
            }
        ));

        let second = reader.next_message().await.expect("second reader message");
        assert!(matches!(
            second,
            TraceReadMessage {
                result: Ok(Some(TraceEvent::Drop(5))),
                stop_reason: None,
            }
        ));

        let terminal = reader
            .next_message()
            .await
            .expect("terminal reader message");
        assert!(matches!(
            terminal,
            TraceReadMessage {
                result: Ok(None),
                stop_reason: Some(StopReason::RemoteClosed),
            }
        ));
    }

    #[tokio::test]
    async fn trace_reader_stops_before_reading_past_max_events() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct CountingReader {
            inner: std::io::Cursor<Vec<u8>>,
            bytes_read: Arc<AtomicUsize>,
        }

        impl Read for CountingReader {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let read = self.inner.read(buf)?;
                self.bytes_read.fetch_add(read, Ordering::Relaxed);
                Ok(read)
            }
        }

        let mut frames = drop_frame(1);
        frames.extend_from_slice(&drop_frame(2));
        frames.extend_from_slice(&drop_frame(3));
        let bytes_read = Arc::new(AtomicUsize::new(0));
        let tracer = TracerClient::new(CountingReader {
            inner: std::io::Cursor::new(frames),
            bytes_read: Arc::clone(&bytes_read),
        });
        let limits = recipe::LimitTracker::new(crate::trace::blocking::Limits {
            max_events: Some(2),
            max_duration: None,
            read_timeout: None,
        });
        let mut reader = TraceReader::spawn_unconfigured(tracer, limits);

        let first = reader.next_message().await.expect("first reader message");
        assert!(matches!(
            first,
            TraceReadMessage {
                result: Ok(Some(TraceEvent::Drop(1))),
                stop_reason: None,
            }
        ));

        let second = reader.next_message().await.expect("second reader message");
        assert!(matches!(
            second,
            TraceReadMessage {
                result: Ok(Some(TraceEvent::Drop(2))),
                stop_reason: Some(StopReason::MaxEvents),
            }
        ));
        assert_eq!(
            bytes_read.load(Ordering::Relaxed),
            10,
            "reader must not consume the third frame after reaching max_events"
        );
    }

    // Session-level limit enforcement.
    //
    // The persistent-reader tests above exercise `max_events` with
    // in-memory frames. The `max_duration` short-circuit fires in
    // `check_duration` before any read, so it is testable here without
    // a live peer: once the wall-clock budget is spent, `next_event`
    // returns `Ok(None)` with `StopReason::MaxDuration`.
    #[tokio::test]
    async fn next_event_stops_on_max_duration() {
        use crate::trace::blocking::Limits;
        use dreamvm_test_support::otp_harness::mock_async::{MockAsyncAdapter, mock_rpc};

        let (adapter, _sent) = MockAsyncAdapter::new(vec![Term::Atom(Atom::known("ok"))]);
        let client = AsyncClient::spawn(adapter, mock_rpc());
        let mut session: TraceTokioSession<'_, MockAsyncAdapter> = TraceTokioSession {
            client: &client,
            tracer: None,
            reader: None,
            dbg_server: mock_dbg_server_pid(),
            limits: recipe::LimitTracker::new(Limits {
                max_events: None,
                max_duration: Some(Duration::from_millis(1)),
                read_timeout: None,
            }),
            stopped: false,
            stop_reason: StopReason::UserStop,
            cleanup_done: false,
        };

        // Exhaust the wall-clock budget.
        tokio::time::sleep(Duration::from_millis(5)).await;

        let ev = session
            .next_event()
            .await
            .expect("next_event should stop cleanly, not error");
        assert!(ev.is_none(), "expected None once max_duration elapsed");
        assert_eq!(session.stop_reason, StopReason::MaxDuration);

        // A stopped session stays stopped and keeps returning Ok(None).
        assert!(session.next_event().await.expect("still ok").is_none());

        let summary = session.stop().await.expect("stop session");
        assert_eq!(summary.events_seen, 0);
        assert_eq!(summary.stop_reason, StopReason::MaxDuration);
        assert!(summary.duration >= Duration::from_millis(5));
    }

    #[tokio::test]
    async fn cancelling_next_event_preserves_in_flight_read() {
        use std::io::Write;

        use crate::trace::blocking::Limits;
        use dreamvm_test_support::otp_harness::mock_async::{MockAsyncAdapter, mock_rpc};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind listener");
        let addr = listener.local_addr().expect("listener address");
        let writer = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept tracer client");
            std::thread::sleep(Duration::from_millis(100));
            stream.write_all(&drop_frame(7)).expect("write drop frame");
        });
        let stream = TcpStream::connect(addr).expect("connect tracer stream");

        let (adapter, _sent) = MockAsyncAdapter::new(vec![]);
        let client = AsyncClient::spawn(adapter, mock_rpc());
        let mut session: TraceTokioSession<'_, MockAsyncAdapter> = TraceTokioSession {
            client: &client,
            tracer: Some(TracerClient::new(BufReader::new(stream))),
            reader: None,
            dbg_server: mock_dbg_server_pid(),
            limits: recipe::LimitTracker::new(Limits::default()),
            stopped: false,
            stop_reason: StopReason::UserStop,
            cleanup_done: true,
        };

        let timed_out = tokio::time::timeout(Duration::from_millis(20), session.next_event()).await;
        assert!(timed_out.is_err(), "first read should still be in flight");

        let event = session
            .next_event()
            .await
            .expect("resumed read should succeed");
        assert!(
            matches!(event, Some(TraceEvent::Drop(7))),
            "cancellation must not discard the in-flight read; got {event:?}"
        );
        writer.join().expect("writer thread");
    }

    #[tokio::test]
    async fn stop_reports_delivered_events_and_session_duration() {
        use crate::trace::blocking::Limits;
        use dreamvm_test_support::otp_harness::mock_async::{MockAsyncAdapter, mock_rpc};

        let limits = recipe::LimitTracker::new(Limits {
            max_events: Some(2),
            max_duration: None,
            read_timeout: None,
        });
        let mut frames = drop_frame(3);
        frames.extend_from_slice(&drop_frame(5));
        let reader = TraceReader::spawn_unconfigured(
            TracerClient::new(std::io::Cursor::new(frames)),
            limits.fork(),
        );
        let (adapter, _sent) = MockAsyncAdapter::new(vec![Term::Atom(Atom::known("ok"))]);
        let client = AsyncClient::spawn(adapter, mock_rpc());
        let mut session: TraceTokioSession<'_, MockAsyncAdapter> = TraceTokioSession {
            client: &client,
            tracer: None,
            dbg_server: mock_dbg_server_pid(),
            reader: Some(reader),
            limits,
            stopped: false,
            stop_reason: StopReason::UserStop,
            cleanup_done: false,
        };

        assert!(matches!(
            session.next_event().await.expect("first event"),
            Some(TraceEvent::Drop(3))
        ));
        assert!(matches!(
            session.next_event().await.expect("second event"),
            Some(TraceEvent::Drop(5))
        ));
        tokio::time::sleep(Duration::from_millis(2)).await;

        let summary = session.stop().await.expect("stop session");
        assert_eq!(summary.events_seen, 2);
        assert_eq!(summary.stop_reason, StopReason::MaxEvents);
        assert!(summary.duration >= Duration::from_millis(2));
    }

    #[tokio::test]
    async fn user_stop_reports_zero_events() {
        use crate::trace::blocking::Limits;
        use dreamvm_test_support::otp_harness::mock_async::{MockAsyncAdapter, mock_rpc};

        let (adapter, sent) = MockAsyncAdapter::new(vec![Term::Atom(Atom::known("ok"))]);
        let client = AsyncClient::spawn(adapter, mock_rpc());
        let session: TraceTokioSession<'_, MockAsyncAdapter> = TraceTokioSession {
            client: &client,
            tracer: None,
            reader: None,
            dbg_server: mock_dbg_server_pid(),
            limits: recipe::LimitTracker::new(Limits::default()),
            stopped: false,
            stop_reason: StopReason::MaxDuration,
            cleanup_done: false,
        };

        let summary = session.stop().await.expect("stop session");
        assert_eq!(summary.events_seen, 0);
        assert_eq!(summary.stop_reason, StopReason::UserStop);
        assert_eq!(
            sent.lock().unwrap().len(),
            1,
            "explicit stop must not queue a second cleanup from Drop"
        );
    }

    #[test]
    fn drop_queues_cleanup_outside_a_tokio_runtime() {
        use crate::deps::erly_erldist::DistMessage;
        use crate::trace::blocking::Limits;
        use dreamvm_test_support::otp_harness::mock_async::{MockAsyncAdapter, mock_rpc};

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let (client, sent) = runtime.block_on(async {
            let (adapter, sent) = MockAsyncAdapter::new(vec![]);
            (AsyncClient::spawn(adapter, mock_rpc()), sent)
        });
        assert!(tokio::runtime::Handle::try_current().is_err());

        let session: TraceTokioSession<'_, MockAsyncAdapter> = TraceTokioSession {
            client: &client,
            tracer: None,
            reader: None,
            dbg_server: mock_dbg_server_pid(),
            limits: recipe::LimitTracker::new(Limits::default()),
            stopped: false,
            stop_reason: StopReason::UserStop,
            cleanup_done: false,
        };
        drop(session);

        let shutdown = runtime.block_on(client.shutdown());
        assert!(
            shutdown.clean,
            "driver should process cleanup before shutdown"
        );
        let sent = sent.lock().unwrap();
        let [
            DistMessage::RegSend {
                to_name, message, ..
            },
        ] = sent.as_slice()
        else {
            panic!("expected one cleanup RegSend, got {sent:?}");
        };
        assert_eq!(to_name.as_str(), "rex");
        let Term::Tuple(envelope) = message else {
            panic!("expected gen cast envelope, got {message:?}");
        };
        assert!(matches!(&envelope[0], Term::Atom(tag) if tag.as_str() == "$gen_cast"));
        let Term::Tuple(request) = &envelope[1] else {
            panic!("expected rex cast request, got {:?}", envelope[1]);
        };
        assert!(matches!(&request[0], Term::Atom(tag) if tag.as_str() == "cast"));
        assert!(matches!(&request[1], Term::Atom(module) if module.as_str() == "dbg"));
        assert!(
            matches!(&request[2], Term::Atom(function) if function.as_str() == "session_destroy")
        );
        let Term::List { elements, tail } = &request[3] else {
            panic!("expected a one-arg list, got {:?}", request[3]);
        };
        assert!(matches!(tail.as_ref(), Term::Nil));
        assert_eq!(elements.len(), 1);
        assert!(
            matches!(&elements[0], Term::Pid(pid) if *pid == mock_dbg_server_pid()),
            "cleanup must target the acquired dbg server pid, got {:?}",
            elements[0]
        );
    }

    #[test]
    fn check_setup_reply_detects_badrpc() {
        let reply = Term::Tuple(vec![
            Term::Atom(Atom::known("badrpc")),
            Term::Atom(Atom::known("nodedown")),
        ]);
        let err = check_setup_reply("dbg:tp", &reply).unwrap_err();
        assert!(
            matches!(err, TraceTokioClientError::BadRpc { call: "dbg:tp", .. }),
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
                TraceTokioClientError::BadRpc {
                    call: "dbg:trace_port_control",
                    ..
                }
            ),
            "expected BadRpc for dbg:trace_port_control, got {err:?}"
        );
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

    #[test]
    fn check_setup_reply_accepts_saved_pattern() {
        let reply = Term::Tuple(vec![
            Term::Atom(Atom::known("ok")),
            Term::List {
                elements: vec![Term::Tuple(vec![
                    Term::Atom(Atom::known("saved")),
                    Term::SmallInteger(1),
                ])],
                tail: Box::new(Term::Nil),
            },
        ]);

        assert!(check_setup_reply("dbg:tp", &reply).is_ok());
    }

    #[test]
    fn check_setup_reply_rejects_saved_entry_for_process_flags() {
        // OTP reserves `{saved, Id}` for pattern setup; the dbg:p
        // process-flag reply lists matched entries only.
        let reply = Term::Tuple(vec![
            Term::Atom(Atom::known("ok")),
            Term::List {
                elements: vec![Term::Tuple(vec![
                    Term::Atom(Atom::known("saved")),
                    Term::SmallInteger(1),
                ])],
                tail: Box::new(Term::Nil),
            },
        ]);
        let err = check_setup_reply("dbg:p", &reply).unwrap_err();
        assert!(
            matches!(
                err,
                TraceTokioClientError::UnexpectedReply { call: "dbg:p", .. }
            ),
            "expected UnexpectedReply for a saved entry on dbg:p, got {err:?}"
        );
    }

    #[tokio::test]
    async fn trace_port_spec_reply_arity_one_fun_is_rejected() {
        use dreamvm_test_support::otp_harness::mock::mock_rpc;
        use dreamvm_test_support::otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info};

        // The remote tracer calls the factory with zero arguments, so an
        // arity-1 fun cannot be the factory result and must not reach
        // dbg:tracer.
        let (adapter, _sent) = MockAsyncAdapter::new(vec![Term::Export(erly_etf::Export {
            module: Atom::known("dbg"),
            function: Atom::known("trace_port_ip"),
            arity: 1,
        })]);
        let mut live = TraceTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
        let recipe_cfg = crate::trace::blocking::Recipe {
            patterns: vec![],
            processes: crate::trace::blocking::ProcessSelector::All,
            flags: crate::trace::blocking::ProcessFlags::default(),
            limits: crate::trace::blocking::Limits::default(),
        };
        let err = live.trace(&recipe_cfg).await.err().expect("expected error");
        assert!(
            matches!(
                err,
                TraceTokioClientError::UnexpectedReply {
                    call: "dbg:trace_port",
                    ..
                }
            ),
            "expected UnexpectedReply for an arity-1 factory fun, got {err:?}"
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
                    TraceTokioClientError::UnexpectedReply {
                        call: "dbg:tp",
                        term,
                    } if **term == item
                ),
                "expected UnexpectedReply for {item:?}, got {error:?}"
            );
        }
    }

    #[test]
    fn check_setup_reply_rejects_non_list_ok_payload() {
        let payload = Term::Atom(Atom::known("not_a_match_list"));
        let reply = Term::Tuple(vec![Term::Atom(Atom::known("ok")), payload.clone()]);
        let err = check_setup_reply("dbg:tp", &reply).unwrap_err();
        assert!(
            matches!(
                &err,
                TraceTokioClientError::UnexpectedReply {
                    call: "dbg:tp",
                    term,
                } if **term == payload
            ),
            "expected UnexpectedReply for a non-list setup payload, got {err:?}"
        );
    }

    #[test]
    fn check_setup_reply_rejects_improper_match_list() {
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
                TraceTokioClientError::UnexpectedReply {
                    call: "dbg:tp",
                    term,
                } if **term == payload
            ),
            "expected UnexpectedReply for an improper match list, got {err:?}"
        );
    }

    #[test]
    fn check_setup_reply_detects_four_tuple_failure() {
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
            TraceTokioClientError::TracePatternRefused {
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

    /// Yields one `WouldBlock` (an idle read timeout), then the real
    /// bytes, then clean EOF.
    struct IdleOnceReader {
        inner: Cursor<Vec<u8>>,
        idle_armed: bool,
    }

    impl Read for IdleOnceReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.idle_armed {
                self.idle_armed = false;
                return Err(std::io::Error::from(std::io::ErrorKind::WouldBlock));
            }
            self.inner.read(buf)
        }
    }

    /// Serves a 20-byte frame header, then stalls past a wall-clock
    /// budget before failing the incomplete body with `UnexpectedEof`.
    struct LateTruncationReader {
        header_sent: bool,
    }

    impl Read for LateTruncationReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if !self.header_sent {
                self.header_sent = true;
                // Op 0, declared body size 20; no body bytes follow.
                buf[..5].copy_from_slice(&[0, 0, 0, 0, 20]);
                return Ok(5);
            }
            std::thread::sleep(Duration::from_millis(150));
            Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof))
        }
    }

    #[tokio::test]
    async fn idle_read_timeout_keeps_the_session_live() {
        let tracer = TracerClient::new(IdleOnceReader {
            inner: Cursor::new(drop_frame(7)),
            idle_armed: true,
        });
        let limits = recipe::LimitTracker::new(crate::trace::blocking::Limits::default());
        let mut reader = TraceReader::spawn_unconfigured(tracer, limits);

        let idle = reader.next_message().await.expect("idle tick message");
        assert!(
            matches!(
                idle,
                TraceReadMessage {
                    result: Ok(None),
                    stop_reason: None,
                }
            ),
            "an idle read timeout must be a resumable tick"
        );

        let event = reader.next_message().await.expect("event after idle");
        assert!(matches!(
            event,
            TraceReadMessage {
                result: Ok(Some(TraceEvent::Drop(7))),
                stop_reason: None,
            }
        ));

        let terminal = reader.next_message().await.expect("terminal message");
        assert!(matches!(
            terminal,
            TraceReadMessage {
                result: Ok(None),
                stop_reason: Some(StopReason::RemoteClosed),
            }
        ));
    }

    #[tokio::test]
    async fn session_treats_idle_ticks_as_resumable() {
        use dreamvm_test_support::otp_harness::mock_async::{MockAsyncAdapter, mock_rpc};

        let mut frames = drop_frame(7);
        frames.extend_from_slice(&drop_frame(9));
        let tracer = TracerClient::new(IdleOnceReader {
            inner: Cursor::new(frames),
            idle_armed: true,
        });
        let (adapter, _sent) = MockAsyncAdapter::new(vec![]);
        let client = AsyncClient::spawn(adapter, mock_rpc());
        let mut session: TraceTokioSession<'_, MockAsyncAdapter> = TraceTokioSession {
            client: &client,
            tracer: None,
            reader: Some(TraceReader::spawn_unconfigured(
                tracer,
                recipe::LimitTracker::new(crate::trace::blocking::Limits::default()),
            )),
            dbg_server: mock_dbg_server_pid(),
            limits: recipe::LimitTracker::new(crate::trace::blocking::Limits::default()),
            stopped: false,
            stop_reason: StopReason::UserStop,
            cleanup_done: true,
        };

        let event = session
            .next_event()
            .await
            .expect("idle tick must not error the session");
        assert!(
            matches!(event, Some(TraceEvent::Drop(7))),
            "expected the event after the idle tick, got {event:?}"
        );
    }

    #[tokio::test]
    async fn framing_error_after_max_duration_is_still_an_error() {
        let tracer = TracerClient::new(LateTruncationReader { header_sent: false });
        let limits = recipe::LimitTracker::new(crate::trace::blocking::Limits {
            max_events: None,
            max_duration: Some(Duration::from_millis(50)),
            read_timeout: None,
        });
        let mut reader = TraceReader::spawn_unconfigured(tracer, limits);

        let message = reader.next_message().await.expect("terminal message");
        let error = message.result.expect_err("truncation must stay an error");
        assert!(
            matches!(&error, TracerError::Io(e) if e.kind() == std::io::ErrorKind::UnexpectedEof),
            "expected the truncated-frame error, got {error:?}"
        );
        assert_eq!(message.stop_reason, Some(StopReason::Error));
    }

    #[tokio::test]
    async fn cancelled_join_keeps_the_reader_handle_for_the_next_call() {
        // Closed channel + a worker that is still running: exactly the
        // abnormal-close window where the sole join handle must survive a
        // cancelled await.
        let (_sender, messages) = tokio::sync::mpsc::channel::<TraceReadMessage>(1);
        drop(_sender);
        let task = tokio::task::spawn_blocking(|| {
            std::thread::sleep(Duration::from_millis(300));
        });
        let mut reader = TraceReader {
            messages,
            task: Some(task),
        };

        // The channel is already closed but the worker has not finished;
        // a short timeout cancels the pending join. The handle must stay
        // in the reader rather than detach with the dropped future.
        let first = tokio::time::timeout(Duration::from_millis(30), reader.next_message()).await;
        assert!(
            first.is_err(),
            "join should stay pending while the worker runs"
        );

        // The next call rejoins the same handle and surfaces the worker's
        // outcome instead of panicking on an emptied field.
        let second = reader.next_message().await;
        assert!(
            second.is_err(),
            "abnormal close without a terminal message must surface an error"
        );
    }

    #[tokio::test]
    async fn cancelled_setup_after_tracer_ack_queues_cleanup_cast() {
        use crate::deps::erly_erldist::DistMessage;
        use dreamvm_test_support::otp_harness::mock::{mock_rpc, ok_reply};
        use dreamvm_test_support::otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info};

        let pid = mock_dbg_server_pid();
        let replies = vec![
            // Step 1: dbg:trace_port -> fun-shaped placeholder.
            Term::Export(erly_etf::Export {
                module: Atom::known("dbg"),
                function: Atom::known("trace_port_ip"),
                arity: 0,
            }),
            // Step 2: dbg:tracer -> {ok, DbgServer}.
            ok_reply(Term::Pid(pid)),
            // Step 3: dbg:trace_port_control reply withheld, so setup stays
            // pending after the tracer was acknowledged.
        ];
        let (adapter, sent) = MockAsyncAdapter::new(replies);
        let mut client = TraceTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
        let recipe = crate::trace::blocking::Recipe {
            patterns: vec![],
            processes: crate::trace::blocking::ProcessSelector::All,
            flags: crate::trace::blocking::ProcessFlags::default(),
            limits: crate::trace::blocking::Limits::default(),
        };

        let pending = tokio::time::timeout(Duration::from_millis(100), client.trace(&recipe)).await;
        assert!(
            pending.is_err(),
            "setup should stay pending on the withheld port-control reply"
        );
        // End the (never-materialised) session borrow before shutdown.
        drop(pending);

        // Dropping the setup future must have queued the best-effort
        // destroy cast; the driver sends it before a clean shutdown.
        let shutdown = client.close().await;
        assert!(
            shutdown.clean,
            "driver should process the queued cleanup cast before exit"
        );
        let sent = sent.lock().unwrap();
        assert_eq!(
            sent.len(),
            4,
            "expected 3 setup RPCs + the cancellation cleanup cast, got {sent:?}"
        );
        let DistMessage::RegSend {
            to_name, message, ..
        } = &sent[3]
        else {
            panic!(
                "expected RegSend for the cancellation cast, got {:?}",
                sent[3]
            );
        };
        assert_eq!(to_name.as_str(), "rex");
        let Term::Tuple(envelope) = message else {
            panic!("expected gen cast envelope, got {message:?}");
        };
        assert!(matches!(&envelope[0], Term::Atom(tag) if tag.as_str() == "$gen_cast"));
        let Term::Tuple(request) = &envelope[1] else {
            panic!("expected rex cast request, got {:?}", envelope[1]);
        };
        assert!(
            matches!(&request[2], Term::Atom(function) if function.as_str() == "session_destroy"),
            "cancellation must queue dbg:session_destroy, got {request:?}"
        );
    }

    #[test]
    fn parse_listen_port_reply_rejects_zero() {
        for zero in [Term::SmallInteger(0), Term::Integer(0)] {
            let reply = Term::Tuple(vec![Term::Atom(Atom::known("ok")), zero]);
            let err = parse_listen_port_reply(&reply).unwrap_err();
            assert!(
                matches!(
                    err,
                    TraceTokioClientError::UnexpectedReply {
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

    #[tokio::test]
    async fn trace_port_spec_reply_must_be_a_fun() {
        use dreamvm_test_support::otp_harness::mock::{atom_term, mock_rpc};
        use dreamvm_test_support::otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info};

        let (adapter, _sent) = MockAsyncAdapter::new(vec![atom_term("not_a_fun")]);
        let mut live = TraceTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
        let recipe = crate::trace::blocking::Recipe {
            patterns: vec![],
            processes: crate::trace::blocking::ProcessSelector::All,
            flags: crate::trace::blocking::ProcessFlags::default(),
            limits: crate::trace::blocking::Limits::default(),
        };
        let err = live.trace(&recipe).await.err().expect("expected error");
        assert!(
            matches!(
                err,
                TraceTokioClientError::UnexpectedReply {
                    call: "dbg:trace_port",
                    ..
                }
            ),
            "expected UnexpectedReply for a non-fun trace_port reply, got {err:?}"
        );
    }
}
