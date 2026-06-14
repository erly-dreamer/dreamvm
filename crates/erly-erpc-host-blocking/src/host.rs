//! [`ErpcHost`]: handles inbound `erpc:call` spawn requests, generic over the
//! [`NodeSubstrate`](erly_node_substrate::NodeSubstrate) seam (ADR 0034).

use std::sync::{Arc, Mutex};
use std::thread;

use crossbeam_channel::{Receiver, Sender, bounded};
use erly_etf::Term;
use erly_node_substrate::{NodeSubstrate, SpawnRequest, SpawnResponse, SubstrateEvent};
use erly_symbols::{Atom, Pid, Ref};

use crate::call::ErpcCall;
use crate::error::ErpcHostError;

/// `ErpcHostError` specialised to a substrate's error.
type SubErr<S> = ErpcHostError<<S as NodeSubstrate>::Error>;

// ---------------------------------------------------------------------------
// Work item (internal)
// ---------------------------------------------------------------------------

struct WorkItem {
    call: ErpcCall,
    /// The pid allocated for this spawned process. Sent to the caller in the
    /// `SpawnResponse::Accepted` reply, then used in `exit` to deliver the erpc
    /// result via the monitor-down mechanism.
    pid: Pid,
}

// ---------------------------------------------------------------------------
// ErpcHost
// ---------------------------------------------------------------------------

/// Handles inbound `erpc:call` requests, generic over the substrate.
///
/// `ErpcHost` reacts to [`SubstrateEvent::SpawnRequest`] events whose MFA is
/// `erpc:execute_call/4`, dispatches the call to a consumer-supplied callback on
/// a crossbeam thread pool, and replies via the OTP erpc wire protocol:
///
/// 1. `SpawnResponse::Accepted { pid }` -- a local pid allocated for the spawned
///    process, sent via [`NodeSubstrate::reply_spawn_request`].
/// 2. `exit(pid, {Ref, return, ReturnValue})` -- the monitor-down delivery that
///    the OTP caller's `erpc:call` unwraps as the return value.
///
/// For a panicking handler the result is
/// `{Ref, error, erpc_panic, [{M, F, A, []}]}`.
///
/// The same host logic serves `erly-node-blocking`, `erly-node-tokio`, and a
/// bring-your-own cooperative scheduler (DREAM): the generic
/// [`handle_event`](Self::handle_event) / [`drain_results`](Self::drain_results)
/// run over any substrate; the concrete blocking
/// [`handle_node_events`](Self::handle_node_events) convenience bridges a
/// `NodeEvent::SpawnRequest` into a `SubstrateEvent::SpawnRequest`.
///
/// # Event-driven, no installed handler
///
/// Every inbound `SPAWN_REQUEST` surfaces to the host as a
/// `SubstrateEvent::SpawnRequest`; there is no synchronous spawn-handler
/// callback. The host decides accept / refuse / dispatch in the consumer's
/// event loop and replies by request ref (ADR 0034 follow-on). A non-erpc MFA
/// (or malformed args) is refused immediately; an accepted call is dispatched to
/// the pool and answered `Accepted` only once the work is queued.
///
/// # Drive loop integration
///
/// ```ignore
/// let mut host = ErpcHost::build(|call| {
///     // consumer-supplied handler
///     Term::Atom(Atom::known("ok"))
/// }, 4);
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
/// negotiated during the dist handshake. See
/// `docs/crates/erly-erpc-host-blocking.md`.
pub struct ErpcHost {
    results_rx: Receiver<(Pid, Term)>,
    work_tx: Sender<WorkItem>,
    /// Thread pool handles (kept alive for the pool lifetime).
    _workers: Vec<thread::JoinHandle<()>>,
}

impl ErpcHost {
    /// Build an `ErpcHost` with a worker thread pool.
    ///
    /// # Parameters
    ///
    /// - `handler_fn`: the call handler; receives a decoded [`ErpcCall`] and
    ///   returns the result [`Term`]. Panics are caught and translated to an
    ///   erpc error reply.
    /// - `worker_threads`: thread pool size (clamped to at least 1).
    ///
    /// Unlike the pre-seam design, this returns just the host -- there is no
    /// `SpawnHandler` to install in `NodeConfig`. The host is driven entirely by
    /// `SubstrateEvent::SpawnRequest` events: feed them via
    /// [`handle_event`](Self::handle_event) (generic) or
    /// [`handle_node_events`](Self::handle_node_events) (concrete `Node`).
    pub fn build<F>(handler_fn: F, worker_threads: usize) -> Self
    where
        F: Fn(ErpcCall) -> Term + Send + Sync + 'static,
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
                    let _ = result_tx.send((item.pid, reply_term));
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
    /// `Accepted { pid }` via [`NodeSubstrate::reply_spawn_request`]. A non-erpc
    /// MFA (or malformed args) is refused. If the pool is shut down the enqueue
    /// fails, so the request is refused instead (the erpc caller fails fast via
    /// `{spawn_reply, ReqId, error, Reason}` rather than monitoring a process
    /// that never emits a DOWN) and [`ErpcEvent::PoolShutdown`] is surfaced. All
    /// other event variants are ignored. The substrate-neutral entry point a
    /// foreign driver (DREAM) calls.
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
    /// substrate produces `SubstrateEvent::SpawnRequest`s directly.
    pub fn handle_node_events(
        &mut self,
        events: &[erly_node_blocking::NodeEvent],
        node: &mut erly_node_blocking::Node,
    ) -> Result<Vec<ErpcEvent>, ErpcHostError<erly_node_blocking::NodeError>> {
        let mut out = Vec::new();
        for event in events {
            if let erly_node_blocking::NodeEvent::SpawnRequest { request } = event {
                let mut evs = self.handle_event(
                    node,
                    SubstrateEvent::SpawnRequest {
                        request: Box::new(request.as_ref().clone()),
                    },
                )?;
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
        // Only `erpc:execute_call/4` is an erpc call; everything else is
        // refused. The decode step produces a typed reason so the OTP caller
        // sees a diagnostic atom that matches what a real OTP node would send
        // (erts_internal.erl:1065 and spawn_request BIF in erl_process.c).
        let call = match decode_erpc_call(&request) {
            Ok(c) => c,
            Err(reason) => {
                substrate
                    .reply_spawn_request(
                        &request.ref_,
                        &request.from,
                        SpawnResponse::Refused { reason },
                    )
                    .map_err(ErpcHostError::Substrate)?;
                return Ok(());
            }
        };

        let pid = substrate.local_pid();
        let item = WorkItem {
            call,
            pid: pid.clone(),
        };

        // Enqueue to the pool FIRST. Only commit to `Accepted` if the work is
        // actually queued: if the pool is shut down the worker would never run,
        // so an `Accepted` here would leave the peer monitoring a process that
        // emits no DOWN -- a permanent hang. Refuse instead so the caller's
        // `erpc:call` fails fast (erpc.erl result/4 line 1387).
        if self.work_tx.send(item).is_err() {
            substrate
                .reply_spawn_request(
                    &request.ref_,
                    &request.from,
                    SpawnResponse::default_refused(),
                )
                .map_err(ErpcHostError::Substrate)?;
            events.push(ErpcEvent::PoolShutdown);
        } else {
            substrate
                .reply_spawn_request(
                    &request.ref_,
                    &request.from,
                    SpawnResponse::Accepted { pid },
                )
                .map_err(ErpcHostError::Substrate)?;
        }
        Ok(())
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

/// Decode an `erpc:execute_call(Ref, M, F, ArgList)` request into an
/// [`ErpcCall`].
///
/// Returns `Ok(ErpcCall)` on success.
///
/// Returns `Err(reason)` with a typed refuse-reason atom:
/// - `system_limit` -- MFA is not `erpc:execute_call/4` (this request is not
///   for us; `system_limit` is the conventional catch-all per `SpawnResponse`).
/// - `argument_list_decode_failure` -- the MFA matches but the argument list
///   cannot be decoded (non-list, wrong element count, non-Reference Ref
///   element, non-Atom module/function). Canonical OTP atom from
///   `erts_internal.erl:1065`.
///
/// The wire arg shape is a proper list `[Ref, M, F, ArgList]` (4 elements).
/// Reference: `erpc.erl::execute_call/4` lines 1260-1261; caller passes
/// `[Res, M, F, A]` at `erpc.erl:305`.
fn decode_erpc_call(request: &SpawnRequest) -> Result<ErpcCall, Atom> {
    let erpc_atom = Atom::from_utf8(b"erpc").expect("static atom");
    let execute_call_atom = Atom::from_utf8(b"execute_call").expect("static atom");
    if request.mfa.module != erpc_atom
        || request.mfa.function != execute_call_atom
        || request.mfa.arity != 4
    {
        let reason = Atom::from_utf8(b"system_limit").expect("static atom");
        return Err(reason);
    }

    let arg_decode_failure =
        || Atom::from_utf8(b"argument_list_decode_failure").expect("static atom");

    let elements = match &request.args {
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => elements,
        _ => return Err(arg_decode_failure()),
    };
    if elements.len() != 4 {
        return Err(arg_decode_failure());
    }
    let ref_ = match &elements[0] {
        Term::Reference(r) => r.clone(),
        _ => return Err(arg_decode_failure()),
    };
    let module = match &elements[1] {
        Term::Atom(a) => a.clone(),
        _ => return Err(arg_decode_failure()),
    };
    let function = match &elements[2] {
        Term::Atom(a) => a.clone(),
        _ => return Err(arg_decode_failure()),
    };
    let args = elements[3].clone();
    Ok(ErpcCall {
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

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use erly_node_substrate::{SpawnMfa, SpawnOpts};

    fn test_ref() -> Ref {
        Ref::new(Atom::known("test@127.0.0.1"), 1, &[1, 0, 0]).expect("valid ref")
    }

    fn test_pid() -> Pid {
        Pid::new(Atom::known("peer@127.0.0.1"), 1, 0, 1)
    }

    fn erpc_spawn_request() -> SpawnRequest {
        let args = Term::List {
            elements: vec![
                Term::Reference(
                    Ref::new(Atom::known("test@127.0.0.1"), 1, &[2, 0, 0]).expect("valid ref"),
                ),
                Term::Atom(Atom::known("mymod")),
                Term::Atom(Atom::known("my_func")),
                Term::Nil,
            ],
            tail: Box::new(Term::Nil),
        };
        SpawnRequest {
            from: test_pid(),
            ref_: test_ref(),
            group_leader: test_pid(),
            mfa: SpawnMfa {
                module: Atom::known("erpc"),
                function: Atom::known("execute_call"),
                arity: 4,
            },
            args,
            opts: SpawnOpts {
                link: false,
                monitor: true,
                ..SpawnOpts::default()
            },
            trace_token: None,
        }
    }

    /// F-0003: a non-erpc MFA yields `system_limit` (not our request to handle).
    #[test]
    fn non_erpc_mfa_refuses_with_system_limit() {
        let mut req = erpc_spawn_request();
        req.mfa.module = Atom::known("rpc");
        let err = decode_erpc_call(&req).expect_err("non-erpc MFA must be Err");
        assert_eq!(err.as_str(), "system_limit");
    }

    /// F-0003: a well-formed erpc request decodes successfully.
    #[test]
    fn valid_erpc_request_decodes_ok() {
        let req = erpc_spawn_request();
        let call = decode_erpc_call(&req).expect("valid erpc request must decode");
        assert_eq!(call.module.as_str(), "mymod");
        assert_eq!(call.function.as_str(), "my_func");
    }

    /// F-0003: wrong element count in arg list yields
    /// `argument_list_decode_failure`, not `system_limit`.
    #[test]
    fn arg_list_wrong_length_refuses_with_argument_list_decode_failure() {
        let mut req = erpc_spawn_request();
        req.args = Term::List {
            elements: vec![
                Term::Reference(test_ref()),
                Term::Atom(Atom::known("m")),
                Term::Atom(Atom::known("f")),
            ],
            tail: Box::new(Term::Nil),
        };
        let err = decode_erpc_call(&req).expect_err("wrong arg length must be Err");
        assert_eq!(
            err.as_str(),
            "argument_list_decode_failure",
            "wrong length should yield argument_list_decode_failure, got: {}",
            err.as_str()
        );
    }

    /// F-0003: non-list args yields `argument_list_decode_failure`.
    #[test]
    fn non_list_args_refuses_with_argument_list_decode_failure() {
        let mut req = erpc_spawn_request();
        req.args = Term::Atom(Atom::known("not_a_list"));
        let err = decode_erpc_call(&req).expect_err("non-list args must be Err");
        assert_eq!(
            err.as_str(),
            "argument_list_decode_failure",
            "non-list args should yield argument_list_decode_failure, got: {}",
            err.as_str()
        );
    }

    /// F-0003: non-Ref first element yields `argument_list_decode_failure`.
    #[test]
    fn non_ref_first_element_refuses_with_argument_list_decode_failure() {
        let mut req = erpc_spawn_request();
        req.args = Term::List {
            elements: vec![
                Term::Atom(Atom::known("not_a_ref")),
                Term::Atom(Atom::known("m")),
                Term::Atom(Atom::known("f")),
                Term::Nil,
            ],
            tail: Box::new(Term::Nil),
        };
        let err = decode_erpc_call(&req).expect_err("non-Ref first element must be Err");
        assert_eq!(
            err.as_str(),
            "argument_list_decode_failure",
            "non-Ref first element should yield argument_list_decode_failure, got: {}",
            err.as_str()
        );
    }
}
