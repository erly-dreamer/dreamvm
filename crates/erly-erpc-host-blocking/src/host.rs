//! [`ErpcHost`]: handles inbound `erpc:call` spawn requests via the Node's
//! spawn-handler hook.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::thread;

use crossbeam_channel::{Receiver, Sender, bounded};
use erly_etf::Term;
use erly_node_blocking::{
    Node, NodeEvent, SpawnDecision, SpawnHandler, SpawnRequest, SpawnRequestHandle, SpawnResponse,
};
use erly_symbols::{Atom, NodeName, Ref};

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
    pid: erly_symbols::Pid,
    /// Channel to push the completed result back to the drive loop.
    results_tx: Sender<(erly_symbols::Pid, Term)>,
}

// ---------------------------------------------------------------------------
// Shared state between SpawnHandler and ErpcHost
// ---------------------------------------------------------------------------

struct PendingEntry {
    /// The deferred-reply handle (needed by `NodeReplyHandle::reply_spawn_request`).
    handle: SpawnRequestHandle,
    /// Decoded erpc call.
    call: ErpcCall,
}

struct SharedState {
    /// Pending deferred requests keyed by the SPAWN_REQUEST's own `Ref`
    /// (the `ReqId`), which is what `NodeEvent::SpawnRequestDeferred` carries.
    ///
    /// This is deliberately NOT the erpc correlation `Res` (`call.ref_`):
    /// the drive loop looks entries up by the `ref_` on the deferred event,
    /// and that ref is `request.ref_`, not the embedded correlation ref.
    ///
    /// `SpawnHandler::handle` inserts; `ErpcHost::handle_node_events` drains.
    pending: HashMap<Ref, PendingEntry>,
    /// Sender half of the completed-results channel.
    results_tx: Sender<(erly_symbols::Pid, Term)>,
}

// ---------------------------------------------------------------------------
// SpawnHandler implementation
// ---------------------------------------------------------------------------

pub(crate) struct ErpcSpawnHandler {
    state: Arc<Mutex<SharedState>>,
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

        // Key by the SPAWN_REQUEST's own ref (the `ReqId`). This is the ref the
        // node echoes on `NodeEvent::SpawnRequestDeferred`, so it is what the
        // drive loop looks up. The erpc correlation ref (`call.ref_` = `Res`)
        // is kept inside the entry for building the exit-reason term later.
        let event_ref = request.ref_.clone();
        {
            let mut state = self.state.lock().expect("erpc state lock poisoned");
            state
                .pending
                .insert(event_ref, PendingEntry { handle, call });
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
/// For a panicking handler the result is
/// `{Ref, error, erpc_panic, [{M, F, A, []}]}`.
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
/// let (handler, mut host) = ErpcHost::build(|call| {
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
/// negotiated during the dist handshake. See `docs/crates/erly-erpc-host-blocking.md`.
pub struct ErpcHost {
    state: Arc<Mutex<SharedState>>,
    results_rx: Receiver<(erly_symbols::Pid, Term)>,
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
    /// - `handler_fn`: the call handler; receives a decoded [`ErpcCall`] and
    ///   returns the result [`Term`]. Panics are caught and translated to an
    ///   erpc error reply.
    /// - `worker_threads`: thread pool size (clamped to at least 1).
    ///
    /// The `SPAWN_REPLY` is enqueued through the node's own reply handle in
    /// [`handle_node_events`](Self::handle_node_events), which takes `&mut Node`
    /// -- so no reply handle needs to be threaded in here. (A handle minted
    /// before `Node::start` would point at a throwaway queue the node never
    /// drains, silently dropping every `Accepted` reply.)
    pub fn build<F>(handler_fn: F, worker_threads: usize) -> (Box<dyn SpawnHandler>, Self)
    where
        F: Fn(ErpcCall) -> Term + Send + Sync + 'static,
    {
        let (results_tx, results_rx) = bounded::<(erly_symbols::Pid, Term)>(1024);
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
                    // Hold the lock only long enough to call recv(). Recover
                    // from a poisoned lock rather than propagating the panic:
                    // a single handler panic on one worker must not cascade and
                    // wedge every other worker out of the shared receiver.
                    let item = match rx
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .recv()
                    {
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
                            build_error_term(&item.call, reason)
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
                    let results_tx = {
                        self.state
                            .lock()
                            .expect("erpc state lock poisoned")
                            .results_tx
                            .clone()
                    };
                    let item = WorkItem {
                        call: pr.call,
                        pid: pid.clone(),
                        results_tx,
                    };
                    // Reply through the node's OWN reply handle: that is the
                    // queue `Node::poll` drains. A handle captured at build time
                    // (before `Node::start`) would target a throwaway queue, so
                    // the `Accepted` reply would never reach the peer.
                    let reply_handle = node.reply_handle();
                    // Enqueue to the pool FIRST. Only commit to `Accepted` if
                    // the work is actually queued: if the pool is shut down the
                    // worker would never run, so an `Accepted` here would leave
                    // the peer monitoring a process that emits no DOWN -- a
                    // permanent hang. Instead, refuse the spawn so the caller's
                    // `erpc:call` fails fast via `{spawn_reply, ReqId, error,
                    // Reason}` (erpc.erl result/4 line 1387).
                    if self.work_tx.send(item).is_err() {
                        reply_handle
                            .reply_spawn_request(pr.handle, SpawnResponse::default_refused());
                        erpc_events.push(ErpcEvent::PoolShutdown);
                    } else {
                        reply_handle
                            .reply_spawn_request(pr.handle, SpawnResponse::Accepted { pid });
                    }
                }
            }
        }
        Ok(erpc_events)
    }

    /// Drain completed erpc results and deliver exit signals via `Node::exit`.
    ///
    /// For each completed call, sends `Node::exit(pid, {Ref, return, Result})`
    /// (on success) or `Node::exit(pid, {Ref, error, Reason, [{M, F, A, []}]})`
    /// (on panic).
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

/// Build `{Ref, error, Reason, [{M, F, A, []}]}` -- the OTP erpc error exit
/// reason with a single synthetic stack frame.
///
/// The stack is never empty: OTP's `trim_stack/4` collapses the
/// `erpc:execute_call` cut frame to a single synthetic frame `[{M, F, A, []}]`
/// (`erpc.erl` lines 1322-1323), where `A` is the original argument list.
/// Emitting `[]` here diverges from every reason `execute_call/4` can produce
/// and would feed `result/4`'s `error({exception, Error, Stack})` clause
/// (`erpc.erl` line 1379) an unrepresentable empty stack.
///
/// Reference: `erpc.erl::execute_call/4` lines 1271-1276 (the
/// `{Ref, error, Reason, ErpcStack}` shape) and `trim_stack/4` lines
/// 1322-1331 (the one-frame minimum).
fn build_error_term(call: &ErpcCall, reason: Atom) -> Term {
    let error_atom = Atom::from_utf8(b"error").expect("static atom");
    let frame = Term::Tuple(vec![
        Term::Atom(call.module.clone()),
        Term::Atom(call.function.clone()),
        call.args.clone(),
        Term::Nil,
    ]);
    let stack = Term::List {
        elements: vec![frame],
        tail: Box::new(Term::Nil),
    };
    Term::Tuple(vec![
        Term::Reference(call.ref_.clone()),
        Term::Atom(error_atom),
        Term::Atom(reason),
        stack,
    ])
}
