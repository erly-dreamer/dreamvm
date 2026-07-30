//! The [`ErpcHost`] handle: answers inbound `erpc:call` spawn requests by
//! dispatching caller closures on a crossbeam thread pool and replying
//! through the [`NodeSubstrate`](erly_node_substrate::NodeSubstrate) seam.

use std::sync::{Arc, Mutex};
use std::thread;

use crossbeam_channel::{Receiver, Sender, bounded};
use erly_etf::Term;
use erly_node_substrate::{NodeSubstrate, SpawnRequest, SpawnResponse, SubstrateEvent};
use erly_symbols::{Pid, Ref};

use crate::error::ErpcHostError;
use erly_erpc_host_core::{
    DecodedRequest, ErpcCall, ErpcOutcome, build_outcome_term, build_panic_term,
    decode_erpc_request,
};

/// `ErpcHostError` specialised to a substrate's error.
type SubErr<S> = ErpcHostError<<S as NodeSubstrate>::Error>;

// ---------------------------------------------------------------------------
// Work item (internal)
// ---------------------------------------------------------------------------

/// Where a completed call's result exit signal is delivered.
struct ReplyTarget {
    /// The pid allocated for this spawned process. Sent to the caller in the
    /// `SpawnResponse::Accepted` reply, then used in `exit` to deliver the erpc
    /// result via the monitor-down mechanism.
    pid: Pid,
    /// The erpc correlation reference echoed in the exit-reason tuple.
    ref_: Ref,
}

struct WorkItem {
    call: ErpcCall,
    /// `Some` for a call: the worker builds the exit-reason term and hands it to
    /// `reply` for delivery. `None` for a cast: the handler runs for its effects
    /// and the outcome is discarded (`erpc.erl::execute_cast/3` lines 1284-1298).
    reply: Option<ReplyTarget>,
}

// ---------------------------------------------------------------------------
// ErpcHost
// ---------------------------------------------------------------------------

/// Answers inbound `erpc:call` requests, generic over the substrate.
///
/// `ErpcHost` reacts to [`SubstrateEvent::SpawnRequest`] events whose MFA is
/// `erpc:execute_call/4`, dispatches the caller's closure on a crossbeam
/// worker thread, and replies via the OTP erpc wire protocol:
///
/// 1. `SpawnResponse::Accepted { pid }` -- a local pid allocated for the
///    spawned process, sent via [`NodeSubstrate::reply_spawn_request`].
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
/// See the crate-root quick start for a complete blocking drive loop. The
/// short shape: poll the [`Node`](erly_node_blocking::Node) for events, feed
/// them in with [`handle_node_events`](Self::handle_node_events), then flush
/// completed results with [`drain_results`](Self::drain_results) on every
/// iteration.
///
/// # OTP version compatibility
///
/// `erpc:call` requires OTP 23+ (the `DFLAG_SPAWN` capability).
pub struct ErpcHost {
    results_rx: Receiver<(Pid, Term)>,
    work_tx: Sender<WorkItem>,
    /// Thread pool handles (kept alive for the pool lifetime).
    _workers: Vec<thread::JoinHandle<()>>,
}

impl ErpcHost {
    /// Build an [`ErpcHost`] with a worker thread pool.
    ///
    /// # Parameters
    ///
    /// - `handler_fn`: the call handler; receives a decoded [`ErpcCall`] and
    ///   returns anything convertible into an [`ErpcOutcome`] -- a bare
    ///   [`Term`] is taken as a `return` value, or an explicit `ErpcOutcome`
    ///   selects the `throw` / `exit` / `error` exit class the caller observes.
    ///   Panics are caught and translated to the `erpc_panic` error reply.
    /// - `worker_threads`: thread pool size (clamped to at least 1).
    ///
    /// The host is driven entirely by [`SubstrateEvent::SpawnRequest`] events:
    /// feed them via [`handle_event`](Self::handle_event) (generic) or
    /// [`handle_node_events`](Self::handle_node_events) (concrete
    /// [`Node`](erly_node_blocking::Node) bridge).
    pub fn build<F, R>(handler_fn: F, worker_threads: usize) -> Self
    where
        F: Fn(ErpcCall) -> R + Send + Sync + 'static,
        R: Into<ErpcOutcome>,
    {
        let (results_tx, results_rx) = bounded::<(Pid, Term)>(1024);
        let (work_tx, work_rx) = bounded::<WorkItem>(256);

        let handler_fn = Arc::new(handler_fn);

        // Wrap the receiver in a Mutex so multiple worker threads can pull from
        // the same channel without racing.
        let work_rx_shared = Arc::new(Mutex::new(work_rx));
        let num_workers = worker_threads.max(1);
        let mut workers = Vec::with_capacity(num_workers);

        for _ in 0..num_workers {
            let rx = Arc::clone(&work_rx_shared);
            let hfn = Arc::clone(&handler_fn);
            let result_tx = results_tx.clone();
            let handle = thread::spawn(move || {
                loop {
                    // Hold the lock only long enough to call recv(). Recover from
                    // a poisoned lock rather than propagating the panic: a single
                    // handler panic on one worker must not cascade and wedge every
                    // other worker out of the shared receiver.
                    let item = match rx
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .recv()
                    {
                        Ok(item) => item,
                        Err(_) => break, // sender dropped; pool shutdown
                    };

                    // A cast (`reply` is `None`) runs the handler for its
                    // effects and discards the outcome: no exit signal is
                    // delivered (`erpc.erl::execute_cast/3` lines 1284-1298).
                    let WorkItem { call, reply } = item;
                    let Some(target) = reply else {
                        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            let _: ErpcOutcome = hfn(call).into();
                        }));
                        continue;
                    };

                    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        hfn(call.clone()).into()
                    }));
                    let reply_term = match outcome {
                        Ok(outcome) => build_outcome_term(&target.ref_, &call, outcome),
                        Err(_panic) => build_panic_term(&target.ref_, &call),
                    };
                    // If the channel is full or closed, silently drop the result.
                    let _ = result_tx.send((target.pid, reply_term));
                }
            });
            workers.push(handle);
        }

        ErpcHost {
            results_rx,
            work_tx,
            _workers: workers,
        }
    }

    /// Handle a single driver-fed [`SubstrateEvent`] over any substrate.
    ///
    /// On a [`SubstrateEvent::SpawnRequest`] whose MFA is `erpc:execute_call/4`,
    /// allocates a local pid, dispatches the work to the pool, and replies
    /// `Accepted { pid }` via [`NodeSubstrate::reply_spawn_request`]. A request
    /// whose MFA is `erpc:execute_cast/3` is dispatched fire-and-forget: the
    /// handler runs but no `SPAWN_REPLY` is sent and no result exit signal is
    /// delivered (`erpc.erl::cast/4` lines 1243-1251 spawn with `{reply, no}`).
    /// A non-erpc MFA (or malformed args) is refused. If the pool is shut down
    /// the enqueue fails, so a call is refused instead (the erpc caller fails
    /// fast via `{spawn_reply, ReqId, error, Reason}` rather than monitoring a
    /// process that never emits a DOWN) and [`ErpcEvent::PoolShutdown`] is
    /// surfaced; a cast that cannot be enqueued is dropped (fire-and-forget has
    /// no channel to signal failure back on) with the same event surfaced. All
    /// other event variants are ignored. The substrate-neutral entry point a
    /// foreign driver calls.
    pub fn handle_event<S: NodeSubstrate>(
        &mut self,
        substrate: &mut S,
        event: SubstrateEvent,
    ) -> Result<Vec<ErpcEvent>, SubErr<S>> {
        let mut events = Vec::new();
        if let SubstrateEvent::SpawnRequest { request } = event {
            self.dispatch_spawn_request(substrate, *request, &mut events)?;
        }
        Ok(events)
    }

    /// Process `NodeEvent`s from `Node::poll` (concrete blocking driver).
    ///
    /// Bridges each `NodeEvent::SpawnRequest` into a
    /// [`SubstrateEvent::SpawnRequest`] and threads it through the
    /// substrate-neutral [`handle_event`](Self::handle_event). A foreign
    /// substrate produces `SubstrateEvent::SpawnRequest`s directly. The event
    /// vector is consumed so request payloads move into dispatch without a
    /// deep clone.
    pub fn handle_node_events(
        &mut self,
        events: Vec<erly_node_blocking::NodeEvent>,
        node: &mut erly_node_blocking::Node,
    ) -> Result<Vec<ErpcEvent>, ErpcHostError<erly_node_blocking::NodeError>> {
        let mut out = Vec::new();
        for event in events {
            if let erly_node_blocking::NodeEvent::SpawnRequest { request } = event {
                let mut evs = self.handle_event(node, SubstrateEvent::SpawnRequest { request })?;
                out.append(&mut evs);
            }
        }
        Ok(out)
    }

    /// Drain completed erpc results and deliver exit signals via the substrate.
    ///
    /// For each completed call, sends `exit(pid, {Ref, return, Result})` (on
    /// success) or `exit(pid, {Ref, error, Reason, [{M, F, A, []}]})` (on panic).
    /// The OTP caller's `erpc:call` unpackages the result from the monitor-down
    /// reason.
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
        events: &mut Vec<ErpcEvent>,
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
                let item = WorkItem {
                    call,
                    reply: Some(ReplyTarget {
                        pid: pid.clone(),
                        ref_: reply_ref,
                    }),
                };

                // Enqueue to the pool FIRST. Only commit to `Accepted` if the
                // work is actually queued: if the pool is shut down the worker
                // would never run, so an `Accepted` here would leave the peer
                // monitoring a process that emits no DOWN -- a permanent hang.
                // Refuse instead so the caller's `erpc:call` fails fast
                // (erpc.erl result/4 line 1387).
                if self.work_tx.send(item).is_err() {
                    substrate
                        .reply_spawn_request(
                            &request_ref,
                            &request_from,
                            SpawnResponse::refused_system_limit(),
                        )
                        .map_err(ErpcHostError::Substrate)?;
                    events.push(ErpcEvent::PoolShutdown);
                } else {
                    substrate
                        .reply_spawn_request(
                            &request_ref,
                            &request_from,
                            SpawnResponse::accepted(pid),
                        )
                        .map_err(ErpcHostError::Substrate)?;
                }
            }
            DecodedRequest::Cast { call } => {
                // Fire-and-forget: the caller spawned with `{reply, no}` and no
                // monitor (`erpc.erl::cast/4` lines 1243-1251), so we send no
                // `SPAWN_REPLY` and deliver no exit signal. If the pool is shut
                // down the work is dropped -- there is no reply channel to fail
                // the caller on -- but the collapse is still surfaced.
                let item = WorkItem { call, reply: None };
                if self.work_tx.send(item).is_err() {
                    events.push(ErpcEvent::PoolShutdown);
                }
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Public event type
// ---------------------------------------------------------------------------

/// An event surfaced to the caller's drive loop by [`ErpcHost`].
#[derive(Debug)]
pub enum ErpcEvent {
    /// The thread pool shut down; the pending request could not be dispatched.
    PoolShutdown,
}
