//! The [`ErpcHost`] handle: answers inbound `erpc:call` spawn requests by
//! dispatching caller futures on the tokio runtime and replying through the
//! [`NodeSubstrate`](erly_node_substrate::NodeSubstrate) seam.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use erly_etf::Term;
use erly_node_substrate::{NodeSubstrate, SpawnRequest, SpawnResponse, SubstrateEvent};
use erly_symbols::Pid;
use futures_util::FutureExt;
use tokio::sync::mpsc;

use crate::error::ErpcHostError;
use erly_erpc_host_core::{
    DecodedRequest, ErpcCall, ErpcOutcome, build_outcome_term, build_panic_term,
    decode_erpc_request,
};

/// `ErpcHostError` specialised to a substrate's error.
type SubErr<S> = ErpcHostError<<S as NodeSubstrate>::Error>;

type HandlerFuture = Pin<Box<dyn Future<Output = ErpcOutcome> + Send>>;
type HandlerFn = dyn Fn(ErpcCall) -> HandlerFuture + Send + Sync;

/// Default capacity for the bounded results channel.
///
/// 1024 slots is generous for normal workloads and small enough to bound memory
/// growth. Use [`ErpcHost::build_with_reply_channel_capacity`] to override.
pub const DEFAULT_REPLY_CHANNEL_CAPACITY: usize = 1024;

// ---------------------------------------------------------------------------
// ErpcHost
// ---------------------------------------------------------------------------

/// Answers inbound `erpc:call` requests, generic over the substrate.
///
/// `ErpcHost` reacts to [`SubstrateEvent::SpawnRequest`] events whose MFA is
/// `erpc:execute_call/4`, dispatches the caller's async future via
/// `tokio::spawn`, and replies via the OTP erpc wire protocol:
///
/// 1. `SpawnResponse::Accepted { pid }` -- a local pid allocated for the
///    spawned process, sent via
///    [`NodeSubstrate::reply_spawn_request`].
/// 2. `exit(pid, {Ref, return, ReturnValue})` -- the monitor-down delivery
///    that the OTP caller's `erpc:call` unwraps as the return value.
///
/// For a panicking handler the result is
/// `{Ref, error, erpc_panic, [{M, F, A, []}]}`.
///
/// # Event-driven, no installed handler
///
/// Every inbound `SPAWN_REQUEST` surfaces to the host as a
/// [`SubstrateEvent::SpawnRequest`]; there is no synchronous spawn-handler
/// callback to install. The host decides accept or refuse inside the
/// caller's event loop and replies by request ref.
///
/// # Drive loop
///
/// See the crate-root quick start for a complete tokio drive loop. The
/// short shape: drain pending events from the [`Node`](erly_node_tokio::Node),
/// feed them in with [`handle_node_events`](Self::handle_node_events), then
/// flush completed results with [`drain_results`](Self::drain_results) on
/// every iteration. Arm the node's `pending_events_notified` future before
/// draining so an event arriving between arm and drain wakes the next pass.
///
/// # OTP version compatibility
///
/// `erpc:call` requires OTP 23+ (the `DFLAG_SPAWN` capability).
pub struct ErpcHost {
    results_rx: mpsc::Receiver<(Pid, Term)>,
    results_tx: mpsc::Sender<(Pid, Term)>,
    handler_fn: Arc<HandlerFn>,
}

impl ErpcHost {
    /// Build an [`ErpcHost`] with the default reply-channel capacity
    /// ([`DEFAULT_REPLY_CHANNEL_CAPACITY`]).
    ///
    /// `handler_fn` is the async call handler: it receives a decoded
    /// [`ErpcCall`] and returns a future whose output converts into an
    /// [`ErpcOutcome`] -- a bare [`Term`] is taken as a `return` value, or an
    /// explicit `ErpcOutcome` selects the `throw` / `exit` / `error` exit class
    /// the caller observes. Panics raised at the closure or future level are
    /// caught and translated to the `erpc_panic` error reply.
    ///
    /// The host is driven entirely by [`SubstrateEvent::SpawnRequest`] events:
    /// feed them via [`handle_event`](Self::handle_event) (generic) or
    /// [`handle_node_events`](Self::handle_node_events) (concrete tokio
    /// [`Node`](erly_node_tokio::Node) bridge).
    ///
    /// # Back-pressure
    ///
    /// The internal results channel is bounded. A handler task that has
    /// completed its async work awaits delivery of the result into the channel
    /// when the channel is full. The channel fills when the drive loop's
    /// [`drain_results`](Self::drain_results) call is not keeping pace with
    /// completed tasks. In practice, `drain_results` empties the channel on
    /// every loop iteration, so back-pressure only engages when the drive loop
    /// is stalled. This prevents unbounded result queuing when the caller is
    /// slow. For deployments with unusually high call rates or stricter memory
    /// bounds, pass a custom capacity to
    /// [`build_with_reply_channel_capacity`](Self::build_with_reply_channel_capacity).
    pub fn build<F, Fut, R>(handler_fn: F) -> Self
    where
        F: Fn(ErpcCall) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: Into<ErpcOutcome> + 'static,
    {
        Self::build_with_reply_channel_capacity(handler_fn, DEFAULT_REPLY_CHANNEL_CAPACITY)
    }

    /// Build an [`ErpcHost`] with a custom reply-channel capacity.
    ///
    /// Identical to [`build`](Self::build) except the internal results channel
    /// is created with `capacity` slots instead of
    /// [`DEFAULT_REPLY_CHANNEL_CAPACITY`]. A handler task that has completed
    /// its work awaits delivery into the channel when it is full; `capacity`
    /// therefore bounds how many completed-but-undelivered results can
    /// accumulate before back-pressure engages.
    ///
    /// # Panics
    ///
    /// Panics if `capacity` is 0. A zero-capacity `mpsc::channel` cannot hold
    /// any value, so it is unusable as a results buffer.
    pub fn build_with_reply_channel_capacity<F, Fut, R>(handler_fn: F, capacity: usize) -> Self
    where
        F: Fn(ErpcCall) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = R> + Send + 'static,
        R: Into<ErpcOutcome> + 'static,
    {
        assert!(capacity > 0, "reply_channel_capacity must be > 0");
        let (results_tx, results_rx) = mpsc::channel::<(Pid, Term)>(capacity);
        let handler_fn: Arc<HandlerFn> =
            Arc::new(move |call: ErpcCall| Box::pin(handler_fn(call).map(Into::into)));
        ErpcHost {
            results_rx,
            results_tx,
            handler_fn,
        }
    }

    /// Handle a single driver-fed [`SubstrateEvent`] over any substrate.
    ///
    /// On a [`SubstrateEvent::SpawnRequest`] whose MFA is
    /// `erpc:execute_call/4`, allocates a local pid, dispatches the handler
    /// future via `tokio::spawn`, and replies `Accepted { pid }` via
    /// [`NodeSubstrate::reply_spawn_request`]. A request whose MFA is
    /// `erpc:execute_cast/3` is dispatched fire-and-forget via `tokio::spawn`:
    /// the handler future runs but no `SPAWN_REPLY` is sent and no result exit
    /// signal is delivered (`erpc.erl::cast/4` lines 1243-1251 spawn with
    /// `{reply, no}`). A non-erpc MFA (or malformed args) is refused. Because
    /// `tokio::spawn` cannot fail inside a running runtime (which the drive loop
    /// always is), there is no pool-shutdown path; all valid erpc calls are
    /// `Accepted`. All other event variants are ignored.
    pub fn handle_event<S: NodeSubstrate>(
        &mut self,
        substrate: &mut S,
        event: SubstrateEvent,
    ) -> Result<(), SubErr<S>> {
        if let SubstrateEvent::SpawnRequest { request } = event {
            self.dispatch_spawn_request(substrate, *request)?;
        }
        Ok(())
    }

    /// Process `NodeEvent`s from `Node::take_pending_events` (concrete tokio
    /// driver bridge).
    ///
    /// Bridges each `NodeEvent::SpawnRequest` into a
    /// [`SubstrateEvent::SpawnRequest`] and threads it through the
    /// substrate-neutral [`handle_event`](Self::handle_event). The substrate
    /// is the `NodeSubstrateGuard` returned by `Node::substrate().await`; keep
    /// the guard's lifetime short and release it between calls. The event
    /// vector is consumed so request payloads move into dispatch without a
    /// deep clone.
    pub fn handle_node_events<S: NodeSubstrate>(
        &mut self,
        events: Vec<erly_node_tokio::NodeEvent>,
        substrate: &mut S,
    ) -> Result<(), SubErr<S>> {
        for event in events {
            if let erly_node_tokio::NodeEvent::SpawnRequest { request } = event {
                self.handle_event(substrate, SubstrateEvent::SpawnRequest { request })?;
            }
        }
        Ok(())
    }

    /// Drain completed erpc results and deliver exit signals via the substrate.
    ///
    /// For each completed call, sends `exit(pid, {Ref, return, Result})` (on
    /// success) or `exit(pid, {Ref, error, Reason, [{M, F, A, []}]})` (on
    /// panic). The OTP caller's `erpc:call` unpackages the result from the
    /// monitor-down reason.
    ///
    /// Returns the number of results drained.
    pub fn drain_results<S: NodeSubstrate>(
        &mut self,
        substrate: &mut S,
    ) -> Result<usize, SubErr<S>> {
        let mut count = 0;
        while let Ok((pid, result)) = self.results_rx.try_recv() {
            substrate
                .exit(pid, result)
                .map_err(ErpcHostError::Substrate)?;
            count += 1;
        }
        Ok(count)
    }

    fn dispatch_spawn_request<S: NodeSubstrate>(
        &mut self,
        substrate: &mut S,
        request: SpawnRequest,
    ) -> Result<(), SubErr<S>> {
        // `erpc:execute_call/4` is a call; `erpc:execute_cast/3` is a cast;
        // everything else is refused. The decode step produces a typed reason so
        // the OTP caller sees a diagnostic atom that matches what a real OTP node
        // would send (erts_internal.erl:1065 and spawn_request BIF in
        // erl_process.c).
        let request_ref = request.ref_.clone();
        let request_from = request.from.clone();
        match decode_erpc_request(request) {
            DecodedRequest::Refuse { reason } => {
                substrate
                    .reply_spawn_request(
                        &request_ref,
                        &request_from,
                        SpawnResponse::refused(reason),
                    )
                    .map_err(ErpcHostError::Substrate)?;
            }
            DecodedRequest::Call { call, reply_ref } => {
                let pid = substrate.local_pid();

                // Dispatch the handler future via tokio::spawn before sending
                // Accepted. tokio::spawn cannot fail inside a running runtime
                // (the drive loop always is), so we always proceed to Accepted
                // for a valid erpc call.
                //
                // The results channel is bounded; `.send(...).await` blocks the
                // task when the channel is full (back-pressure: the drive loop's
                // drain_results is stalled). `Err` from send means the receiver
                // was dropped (host teardown); the result is silently discarded
                // in that case -- nothing to back-signal to the caller.
                let results_tx = self.results_tx.clone();
                let handler_fn = Arc::clone(&self.handler_fn);
                let reply_pid = pid.clone();
                tokio::spawn(async move {
                    let future = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        handler_fn(call.clone())
                    }));
                    let reply_term = match future {
                        Ok(future) => {
                            match std::panic::AssertUnwindSafe(future).catch_unwind().await {
                                Ok(outcome) => build_outcome_term(&reply_ref, &call, outcome),
                                Err(_) => build_panic_term(&reply_ref, &call),
                            }
                        }
                        Err(_) => build_panic_term(&reply_ref, &call),
                    };
                    let _ = results_tx.send((reply_pid, reply_term)).await;
                });

                substrate
                    .reply_spawn_request(&request_ref, &request_from, SpawnResponse::accepted(pid))
                    .map_err(ErpcHostError::Substrate)?;
            }
            DecodedRequest::Cast { call } => {
                // Fire-and-forget: the caller spawned with `{reply, no}` and no
                // monitor (`erpc.erl::cast/4` lines 1243-1251), so we send no
                // `SPAWN_REPLY` and deliver no exit signal. The handler future
                // still runs on the runtime; its outcome and any panic are
                // discarded.
                let handler_fn = Arc::clone(&self.handler_fn);
                tokio::spawn(async move {
                    let future =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handler_fn(call)));
                    if let Ok(future) = future {
                        let _ = std::panic::AssertUnwindSafe(future).catch_unwind().await;
                    }
                });
            }
        }

        Ok(())
    }
}
