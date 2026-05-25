//! [`ErpcHost`]: handles inbound `erpc:call` spawn requests via the Node's
//! spawn-handler hook.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::thread;

use crossbeam_channel::{Receiver, Sender, bounded};
use rizer_etf::Term;
use rizer_node_blocking::{
    Node, NodeEvent, NodeReplyHandle, SpawnDecision, SpawnHandler, SpawnRequest,
    SpawnRequestHandle, SpawnResponse,
};
use rizer_symbols::{Atom, NodeName, Ref};

use crate::call::ErpcCall;
use crate::error::ErpcHostError;

// ---------------------------------------------------------------------------
// Work item (internal)
// ---------------------------------------------------------------------------

struct WorkItem {
    call: ErpcCall,
    /// The pid allocated for this spawned process. Sent to caller in
    /// `SpawnResponse::Accepted`, then used in `Node::exit` to deliver the
    /// erpc result via the monitor-down mechanism.
    pid: rizer_symbols::Pid,
    /// Channel to push the completed result back to the drive loop.
    results_tx: Sender<(rizer_symbols::Pid, Term)>,
}

// ---------------------------------------------------------------------------
// Shared state between SpawnHandler and ErpcHost
// ---------------------------------------------------------------------------

struct PendingEntry {
    /// The deferred-reply handle (needed by `NodeReplyHandle::reply_spawn_request`).
    handle: SpawnRequestHandle,
    /// Decoded erpc call.
    call: ErpcCall,
    /// `NodeReplyHandle` clone for sending `SpawnResponse::Accepted` from the
    /// drive loop.
    reply_handle: NodeReplyHandle,
}

struct SharedState {
    /// Pending deferred requests keyed by the erpc correlation `Ref`.
    ///
    /// `SpawnHandler::handle` inserts; `ErpcHost::handle_node_events` drains.
    pending: HashMap<Ref, PendingEntry>,
    /// Sender half of the completed-results channel.
    results_tx: Sender<(rizer_symbols::Pid, Term)>,
}

// ---------------------------------------------------------------------------
// SpawnHandler implementation
// ---------------------------------------------------------------------------

pub(crate) struct ErpcSpawnHandler {
    state: Arc<Mutex<SharedState>>,
    reply_handle: NodeReplyHandle,
}

impl SpawnHandler for ErpcSpawnHandler {
    fn handle(&self, request: SpawnRequest) -> SpawnDecision {
        let erpc_atom = Atom::from_utf8(b"erpc").expect("static atom");
        let execute_call_atom = Atom::from_utf8(b"execute_call").expect("static atom");

        // Only accept `erpc:execute_call/4`. Refuse everything else.
        if request.mfa.module != erpc_atom
            || request.mfa.function != execute_call_atom
            || request.mfa.arity != 4
        {
            return SpawnDecision::Reply(SpawnResponse::default_refused());
        }

        // Decode the args: `[Ref, M, F, ArgList]`.
        let call = match decode_erpc_args(&request) {
            Some(c) => c,
            None => return SpawnDecision::Reply(SpawnResponse::default_refused()),
        };

        // Build the peer `NodeName` from the requesting pid's node atom.
        let peer = match NodeName::parse(request.from.node().as_str()) {
            Ok(n) => n,
            Err(_) => return SpawnDecision::Reply(SpawnResponse::default_refused()),
        };

        // Build the deferred-reply handle. `link` and `monitor` come from the
        // spawn opts (erpc always requests `monitor`; see erpc.erl:305-306).
        let handle = SpawnRequestHandle::new(
            peer,
            request.ref_.clone(),
            request.from.clone(),
            request.opts.link,
            request.opts.monitor,
        );

        let correlation_ref = call.ref_.clone();
        {
            let mut state = self.state.lock().expect("erpc state lock poisoned");
            state.pending.insert(
                correlation_ref,
                PendingEntry {
                    handle,
                    call,
                    reply_handle: self.reply_handle.clone(),
                },
            );
        }

        // Return `Defer` with a sentinel handle (no reply_queue injected, so
        // the drop guard does not fire a spurious refused). The real reply is
        // sent from the drive loop after allocating a local pid.
        //
        // The sentinel's `peer` / `to` / `request_id` are deliberately dummy
        // values: the node drops the sentinel and only records a
        // `NodeEvent::SpawnRequestDeferred` for the drive loop.
        let sentinel_peer =
            NodeName::parse("erpc_sentinel@localhost").expect("valid sentinel name");
        let sentinel =
            SpawnRequestHandle::new(sentinel_peer, request.ref_, request.from, false, false);
        SpawnDecision::Defer(sentinel)
    }
}

// ---------------------------------------------------------------------------
// ErpcHost
// ---------------------------------------------------------------------------

/// Handles inbound `erpc:call` requests on a blocking [`Node`].
///
/// `ErpcHost` intercepts `SPAWN_REQUEST` messages with MFA
/// `erpc:execute_call/4`, dispatches them to a consumer-supplied callback on
/// a crossbeam thread pool, and replies via the OTP erpc wire protocol:
///
/// 1. `SPAWN_REPLY` with `SpawnResponse::Accepted { pid }` -- allocates a
///    local pid for the spawned process.
/// 2. `Node::exit(pid, {Ref, return, ReturnValue})` -- the monitor-down
///    delivery that the OTP caller's `erpc:call` unwraps as the return value.
///
/// For a panicking handler the result is `{Ref, error, erpc_panic, []}`.
///
/// # Deferred reply (ADR 0023)
///
/// Work is dispatched to the thread pool via [`SpawnDecision::Defer`]. The
/// drive loop later sends `SpawnResponse::Accepted` via `NodeReplyHandle` and
/// drains completed results via [`ErpcHost::drain_results`].
///
/// # Drive loop integration
///
/// ```ignore
/// let (handler, mut host) = ErpcHost::build(node.reply_handle(), |call| {
///     // consumer-supplied handler
///     Term::Atom(atom("ok"))
/// }, 4);
/// // Install `handler` in `NodeConfig::spawn_handler` before node starts.
///
/// loop {
///     let events = node.poll(timeout);
///     host.handle_node_events(&events, &mut node)?;
///     host.drain_results(&mut node)?;
/// }
/// ```
///
/// # OTP version compatibility
///
/// `erpc:call` requires OTP 23+. The spawn-request path requires `DFLAG_SPAWN`
/// negotiated during the dist handshake. See `docs/crates/rizer-erpc-host-blocking.md`.
pub struct ErpcHost {
    state: Arc<Mutex<SharedState>>,
    results_rx: Receiver<(rizer_symbols::Pid, Term)>,
    work_tx: Sender<WorkItem>,
    /// Thread pool handles (kept alive for the pool lifetime).
    _workers: Vec<thread::JoinHandle<()>>,
}

impl ErpcHost {
    /// Build an `ErpcHost` and the `SpawnHandler` to install in `NodeConfig`.
    ///
    /// Returns `(handler, host)`. The `handler` is a `Box<dyn SpawnHandler>`;
    /// assign it to `NodeConfig::spawn_handler` before starting the node.
    ///
    /// # Parameters
    ///
    /// - `reply_handle`: from `Node::reply_handle()`.
    /// - `handler_fn`: the call handler; receives a decoded [`ErpcCall`] and
    ///   returns the result [`Term`]. Panics are caught and translated to an
    ///   erpc error reply.
    /// - `worker_threads`: thread pool size (clamped to at least 1).
    pub fn build<F>(
        reply_handle: NodeReplyHandle,
        handler_fn: F,
        worker_threads: usize,
    ) -> (Box<dyn SpawnHandler>, Self)
    where
        F: Fn(ErpcCall) -> Term + Send + Sync + 'static,
    {
        let (results_tx, results_rx) = bounded::<(rizer_symbols::Pid, Term)>(1024);
        let (work_tx, work_rx) = bounded::<WorkItem>(256);

        let state = Arc::new(Mutex::new(SharedState {
            pending: HashMap::new(),
            results_tx,
        }));

        let handler_fn = Arc::new(handler_fn);

        // Wrap the receiver in a Mutex so multiple worker threads can pull
        // from the same channel without racing.
        let work_rx_shared = Arc::new(Mutex::new(work_rx));
        let num_workers = worker_threads.max(1);
        let mut workers = Vec::with_capacity(num_workers);

        for _ in 0..num_workers {
            let rx = Arc::clone(&work_rx_shared);
            let hfn = Arc::clone(&handler_fn);
            let handle = thread::spawn(move || {
                loop {
                    // Hold the lock only long enough to call recv().
                    let item = match rx.lock().expect("work rx lock poisoned").recv() {
                        Ok(item) => item,
                        Err(_) => break, // sender dropped; pool shutdown
                    };

                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        hfn(item.call.clone())
                    }));

                    let reply_term = match result {
                        Ok(ret) => build_return_term(&item.call.ref_, ret),
                        Err(_panic) => {
                            let reason = Atom::from_utf8(b"erpc_panic").expect("static atom");
                            build_error_term(&item.call.ref_, reason)
                        }
                    };
                    // If the channel is full or closed, silently drop the result.
                    let _ = item.results_tx.send((item.pid, reply_term));
                }
            });
            workers.push(handle);
        }

        let spawn_handler = Box::new(ErpcSpawnHandler {
            state: Arc::clone(&state),
            reply_handle,
        });

        let host = ErpcHost {
            state,
            results_rx,
            work_tx,
            _workers: workers,
        };

        (spawn_handler, host)
    }

    /// Process `NodeEvent`s from `Node::poll`.
    ///
    /// For each `SpawnRequestDeferred` event that matches a pending erpc
    /// request: allocates a local pid, sends `SpawnResponse::Accepted{pid}`,
    /// and dispatches the work to the thread pool.
    ///
    /// # Events surfaced
    ///
    /// Returns any [`ErpcEvent`]s produced (e.g. unknown MFA notices). In the
    /// current implementation all non-erpc spawn requests are refused in the
    /// handler, so this list is typically empty.
    pub fn handle_node_events(
        &mut self,
        events: &[NodeEvent],
        node: &mut Node,
    ) -> Result<Vec<ErpcEvent>, ErpcHostError> {
        let mut erpc_events = Vec::new();
        for event in events {
            if let NodeEvent::SpawnRequestDeferred { ref_, .. } = event {
                let entry = {
                    let mut state = self.state.lock().expect("erpc state lock poisoned");
                    state.pending.remove(ref_)
                };
                if let Some(pr) = entry {
                    let pid = node.local_pid();
                    // Send SPAWN_REPLY with the allocated pid.
                    pr.reply_handle.reply_spawn_request(
                        pr.handle,
                        SpawnResponse::Accepted { pid: pid.clone() },
                    );
                    // Dispatch work to the pool.
                    let results_tx = {
                        self.state
                            .lock()
                            .expect("erpc state lock poisoned")
                            .results_tx
                            .clone()
                    };
                    let item = WorkItem {
                        call: pr.call,
                        pid,
                        results_tx,
                    };
                    if self.work_tx.send(item).is_err() {
                        // Pool shut down. Consumer needs to handle this
                        // gracefully; we surface it as an event here
                        // rather than a hard error so the drive loop can
                        // continue draining other events.
                        erpc_events.push(ErpcEvent::PoolShutdown);
                    }
                }
            }
        }
        Ok(erpc_events)
    }

    /// Drain completed erpc results and deliver exit signals via `Node::exit`.
    ///
    /// For each completed call, sends `Node::exit(pid, {Ref, return, Result})`
    /// (on success) or `Node::exit(pid, {Ref, error, Reason, []})` (on panic).
    /// The OTP caller's `erpc:call` unpackages the result from the monitor-down
    /// reason.
    ///
    /// Returns the number of results drained.
    pub fn drain_results(&mut self, node: &mut Node) -> Result<usize, ErpcHostError> {
        let mut count = 0;
        while let Ok((pid, result)) = self.results_rx.try_recv() {
            node.exit(pid, result)?;
            count += 1;
        }
        Ok(count)
    }
}

// ---------------------------------------------------------------------------
// Public event type
// ---------------------------------------------------------------------------

/// An event surfaced to the consumer's drive loop by [`ErpcHost`].
#[derive(Debug)]
pub enum ErpcEvent {
    /// The thread pool shut down; the pending request could not be dispatched.
    PoolShutdown,
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Decode `erpc:execute_call(Ref, M, F, ArgList)` args from a `SpawnRequest`.
///
/// The wire shape is a proper list `[Ref, M, F, ArgList]` (4 elements).
/// Reference: `erpc.erl::execute_call/4` lines 1260-1261; the caller side
/// passes `[Res, M, F, A]` at `erpc.erl:305`.
fn decode_erpc_args(request: &SpawnRequest) -> Option<ErpcCall> {
    let elements = match &request.args {
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => elements,
        _ => return None,
    };
    if elements.len() != 4 {
        return None;
    }
    let ref_ = match &elements[0] {
        Term::Reference(r) => r.clone(),
        _ => return None,
    };
    let module = match &elements[1] {
        Term::Atom(a) => a.clone(),
        _ => return None,
    };
    let function = match &elements[2] {
        Term::Atom(a) => a.clone(),
        _ => return None,
    };
    let args = elements[3].clone();
    Some(ErpcCall {
        ref_,
        module,
        function,
        args,
        from: request.from.clone(),
    })
}

/// Build `{Ref, return, ReturnValue}` -- the OTP erpc success exit reason.
///
/// Reference: `erpc.erl::execute_call/4` line 1262.
fn build_return_term(ref_: &Ref, return_value: Term) -> Term {
    let return_atom = Atom::from_utf8(b"return").expect("static atom");
    Term::Tuple(vec![
        Term::Reference(ref_.clone()),
        Term::Atom(return_atom),
        return_value,
    ])
}

/// Build `{Ref, error, Reason, []}` -- the OTP erpc error exit reason.
///
/// Reference: `erpc.erl::execute_call/4` lines 1271-1277.
fn build_error_term(ref_: &Ref, reason: Atom) -> Term {
    let error_atom = Atom::from_utf8(b"error").expect("static atom");
    Term::Tuple(vec![
        Term::Reference(ref_.clone()),
        Term::Atom(error_atom),
        Term::Atom(reason),
        Term::Nil,
    ])
}
