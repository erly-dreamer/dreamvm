//! [`ErpcHost`]: handles inbound `erpc:call` spawn requests via the
//! [`NodeSubstrate`](erly_node_substrate::NodeSubstrate) seam (tokio variant,
//! ADR 0034/0035).

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use erly_etf::Term;
use erly_node_substrate::{NodeSubstrate, SpawnRequest, SpawnResponse, SubstrateEvent};
use erly_symbols::{Atom, Pid, Ref};
use futures_util::FutureExt;
use tokio::sync::mpsc;

use crate::call::ErpcCall;
use crate::error::ErpcHostError;

/// `ErpcHostError` specialised to a substrate's error.
type SubErr<S> = ErpcHostError<<S as NodeSubstrate>::Error>;

type HandlerFuture = Pin<Box<dyn Future<Output = Term> + Send>>;
type HandlerFn = dyn Fn(ErpcCall) -> HandlerFuture + Send + Sync;

/// Default capacity for the bounded results channel.
///
/// 1024 slots is generous for normal workloads and small enough to bound memory
/// growth. Use [`ErpcHost::build_with_reply_channel_capacity`] to override.
pub const DEFAULT_REPLY_CHANNEL_CAPACITY: usize = 1024;

// ---------------------------------------------------------------------------
// ErpcHost
// ---------------------------------------------------------------------------

/// Handles inbound `erpc:call` requests, generic over the substrate (tokio
/// variant).
///
/// `ErpcHost` reacts to [`SubstrateEvent::SpawnRequest`] events whose MFA is
/// `erpc:execute_call/4`, dispatches the consumer's async future via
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
/// `SubstrateEvent::SpawnRequest`; there is no synchronous spawn-handler
/// callback. The host decides accept / refuse in the consumer's event loop and
/// replies by request ref (ADR 0034/0035).
///
/// # Drive loop integration (tokio Node)
///
/// Use `Node::pending_events_notified` (arm before drain) so the loop wakes
/// promptly on an inbound `SpawnRequest` without a polling tick:
///
/// ```ignore
/// let mut host = ErpcHost::build(|call| async move {
///     Term::Atom(Atom::known("ok"))
/// });
///
/// loop {
///     // Arm BEFORE drain so a push between arm and drain wakes us next.
///     let notified = node.pending_events_notified();
///
///     let events = node.take_pending_events().await;
///     {
///         let mut sub = node.substrate().await;
///         host.handle_node_events(&events, &mut sub).expect("handle");
///     }
///     {
///         let mut sub = node.substrate().await;
///         host.drain_results(&mut sub).expect("drain");
///     }
///
///     // Wait for a new NodeEvent (SpawnRequest, etc.) without polling.
///     notified.await;
/// }
/// ```
///
/// # OTP version compatibility
///
/// `erpc:call` requires OTP 23+ (`DFLAG_SPAWN`). See
/// `docs/crates/erly-erpc-host-tokio.md`.
pub struct ErpcHost {
    results_rx: mpsc::Receiver<(Pid, Term)>,
    results_tx: mpsc::Sender<(Pid, Term)>,
    handler_fn: Arc<HandlerFn>,
}

impl ErpcHost {
    /// Build an `ErpcHost` with the default reply-channel capacity
    /// ([`DEFAULT_REPLY_CHANNEL_CAPACITY`]).
    ///
    /// - `handler_fn`: the async call handler; receives a decoded [`ErpcCall`]
    ///   and returns a `Future<Output = Term>`. Panics (at the closure or
    ///   future level) are caught and translated to an erpc error reply.
    ///
    /// Unlike the pre-seam design, this returns just the host -- there is no
    /// `SpawnHandler` to install in `NodeConfig`. The host is driven entirely by
    /// `SubstrateEvent::SpawnRequest` events: feed them via
    /// [`handle_event`](Self::handle_event) (generic) or
    /// [`handle_node_events`](Self::handle_node_events) (concrete tokio `Node`
    /// bridge).
    ///
    /// # Back-pressure
    ///
    /// The internal results channel is bounded. A handler task that has
    /// completed its async work awaits delivery of the result into the channel
    /// when the channel is full. The channel fills when the drive loop's
    /// `drain_results` call is not keeping pace with completed tasks. In
    /// practice, `drain_results` empties the channel on every loop iteration, so
    /// back-pressure only engages when the drive loop is stalled. This is the
    /// correct behaviour: it prevents unbounded result queuing when the consumer
    /// is slow. For deployments with unusually high call rates or stricter memory
    /// bounds, pass a custom capacity to
    /// [`build_with_reply_channel_capacity`](Self::build_with_reply_channel_capacity).
    pub fn build<F, Fut>(handler_fn: F) -> Self
    where
        F: Fn(ErpcCall) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Term> + Send + 'static,
    {
        Self::build_with_reply_channel_capacity(handler_fn, DEFAULT_REPLY_CHANNEL_CAPACITY)
    }

    /// Build an `ErpcHost` with a custom reply-channel capacity.
    ///
    /// Identical to [`build`](Self::build) except the internal results channel
    /// is created with `capacity` slots instead of
    /// [`DEFAULT_REPLY_CHANNEL_CAPACITY`]. A handler task that has completed
    /// its work awaits delivery into the channel when it is full; `capacity`
    /// therefore bounds how many completed-but-undelivered results can accumulate
    /// before back-pressure engages.
    ///
    /// Panics if `capacity` is 0 (a zero-capacity `mpsc::channel` is unusable
    /// as a results buffer).
    pub fn build_with_reply_channel_capacity<F, Fut>(handler_fn: F, capacity: usize) -> Self
    where
        F: Fn(ErpcCall) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Term> + Send + 'static,
    {
        assert!(capacity > 0, "reply_channel_capacity must be > 0");
        let (results_tx, results_rx) = mpsc::channel::<(Pid, Term)>(capacity);
        let handler_fn: Arc<HandlerFn> = Arc::new(move |call: ErpcCall| Box::pin(handler_fn(call)));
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
    /// [`NodeSubstrate::reply_spawn_request`]. A non-erpc MFA (or malformed
    /// args) is refused. Because `tokio::spawn` cannot fail inside a running
    /// runtime (which the drive loop always is), there is no pool-shutdown
    /// path; all valid erpc calls are `Accepted`. All other event variants are
    /// ignored.
    ///
    /// SYNC: `tokio::spawn` is callable from synchronous code inside a runtime.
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
    /// the guard's lifetime short and release it between calls.
    pub fn handle_node_events<S: NodeSubstrate>(
        &mut self,
        events: &[erly_node_tokio::NodeEvent],
        substrate: &mut S,
    ) -> Result<(), SubErr<S>> {
        for event in events {
            if let erly_node_tokio::NodeEvent::SpawnRequest { request } = event {
                self.handle_event(
                    substrate,
                    SubstrateEvent::SpawnRequest {
                        request: Box::new(request.as_ref().clone()),
                    },
                )?;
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
    /// Returns the number of results drained. SYNC.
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

        // Dispatch the handler future via tokio::spawn before sending Accepted.
        // tokio::spawn cannot fail inside a running runtime (the drive loop
        // always is), so we always proceed to Accepted for a valid erpc call.
        //
        // The results channel is bounded; `.send(...).await` blocks the task
        // when the channel is full (back-pressure: the drive loop's
        // drain_results is stalled). `Err` from send means the receiver was
        // dropped (host teardown); the result is silently discarded in that
        // case -- nothing to back-signal to the caller.
        let results_tx = self.results_tx.clone();
        let handler_fn = Arc::clone(&self.handler_fn);
        let reply_pid = pid.clone();
        tokio::spawn(async move {
            let future =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handler_fn(call.clone())));
            let reply_term = match future {
                Ok(future) => match std::panic::AssertUnwindSafe(future).catch_unwind().await {
                    Ok(result) => build_return_term(&call.ref_, result),
                    Err(_) => build_panic_term(&call),
                },
                Err(_) => build_panic_term(&call),
            };
            let _ = results_tx.send((reply_pid, reply_term)).await;
        });

        substrate
            .reply_spawn_request(
                &request.ref_,
                &request.from,
                SpawnResponse::Accepted { pid },
            )
            .map_err(ErpcHostError::Substrate)?;

        Ok(())
    }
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

fn build_panic_term(call: &ErpcCall) -> Term {
    let reason = Atom::from_utf8(b"erpc_panic").expect("static atom");
    build_error_term(call, reason)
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
    use erly_symbols::Pid;

    fn test_ref() -> Ref {
        let node_atom = Atom::known("test@127.0.0.1");
        Ref::new(node_atom, 1, &[1, 0, 0]).expect("valid ref")
    }

    fn test_pid() -> Pid {
        let node_atom = Atom::known("peer@127.0.0.1");
        Pid::new(node_atom, 1, 0, 1)
    }

    fn test_call(module: &str, function: &str, args: Term) -> ErpcCall {
        ErpcCall {
            ref_: test_ref(),
            module: Atom::known(module),
            function: Atom::known(function),
            args,
            from: test_pid(),
        }
    }

    fn assert_error_stack_is_one_frame_mfa(
        term: &Term,
        expected_module: &str,
        expected_function: &str,
    ) {
        let elements = match term {
            Term::Tuple(els) => els,
            other => panic!("expected Tuple, got {other:?}"),
        };
        assert_eq!(elements.len(), 4, "error tuple must have 4 elements");

        // 4th element: [{M, F, Args, []}]
        let stack = &elements[3];
        let stack_elements = match stack {
            Term::List { elements, tail } => {
                assert!(
                    matches!(tail.as_ref(), Term::Nil),
                    "stack list tail must be Nil"
                );
                elements
            }
            Term::Nil => panic!(
                "stack is Term::Nil -- pre-fix bug: 4th element must be \
                 [{{M,F,Args,[]}}], not []"
            ),
            other => panic!("stack must be a list, got {other:?}"),
        };
        assert_eq!(stack_elements.len(), 1, "stack must have exactly one frame");

        let frame = match &stack_elements[0] {
            Term::Tuple(els) => els,
            other => panic!("stack frame must be a Tuple, got {other:?}"),
        };
        assert_eq!(
            frame.len(),
            4,
            "stack frame must be a 4-tuple {{M, F, A, []}}"
        );

        let module = match &frame[0] {
            Term::Atom(a) => a.as_str().to_owned(),
            other => panic!("frame[0] (module) must be Atom, got {other:?}"),
        };
        let function = match &frame[1] {
            Term::Atom(a) => a.as_str().to_owned(),
            other => panic!("frame[1] (function) must be Atom, got {other:?}"),
        };
        assert_eq!(module, expected_module, "frame module mismatch");
        assert_eq!(function, expected_function, "frame function mismatch");
        assert!(
            matches!(&frame[3], Term::Nil),
            "frame[3] (location) must be Nil, got {:?}",
            frame[3]
        );
    }

    /// `build_error_term` produces `{Ref, error, Reason, [{M, F, Args, []}]}`.
    ///
    /// The 4th element is a one-element list whose frame carries the called
    /// MFA, matching OTP erpc.erl trim_stack/4 lines 1322-1323.
    #[test]
    fn build_error_term_has_one_frame_stack_with_called_mfa() {
        let call = test_call("mymod", "my_func", Term::Nil);
        let reason = Atom::known("some_error");
        let term = build_error_term(&call, reason);
        assert_error_stack_is_one_frame_mfa(&term, "mymod", "my_func");
    }

    /// `build_panic_term` produces `{Ref, error, erpc_panic, [{M, F, Args, []}]}`.
    ///
    /// Same shape as `build_error_term`; panic is just a specific reason atom.
    #[test]
    fn build_panic_term_has_one_frame_stack_with_called_mfa() {
        let call = test_call("panic_mod", "panic_fn", Term::Nil);
        let term = build_panic_term(&call);
        assert_error_stack_is_one_frame_mfa(&term, "panic_mod", "panic_fn");

        // Confirm the reason is erpc_panic
        let elements = match &term {
            Term::Tuple(els) => els,
            other => panic!("expected Tuple, got {other:?}"),
        };
        let reason = match &elements[2] {
            Term::Atom(a) => a.as_str().to_owned(),
            other => panic!("reason must be Atom, got {other:?}"),
        };
        assert_eq!(reason, "erpc_panic");
    }

    /// `build_error_term` threads the args term into the stack frame.
    #[test]
    fn build_error_term_frame_carries_args() {
        let args = Term::List {
            elements: vec![
                Term::Atom(Atom::known("arg1")),
                Term::Atom(Atom::known("arg2")),
            ],
            tail: Box::new(Term::Nil),
        };
        let call = test_call("mymod", "my_func", args.clone());
        let reason = Atom::known("badarg");
        let term = build_error_term(&call, reason);

        let elements = match &term {
            Term::Tuple(els) => els,
            other => panic!("expected Tuple, got {other:?}"),
        };
        let stack_list = match &elements[3] {
            Term::List { elements, .. } => elements,
            other => panic!("stack must be a list, got {other:?}"),
        };
        let frame = match &stack_list[0] {
            Term::Tuple(els) => els,
            other => panic!("frame must be Tuple, got {other:?}"),
        };
        // frame[2] must be the args term
        assert_eq!(
            format!("{:?}", frame[2]),
            format!("{args:?}"),
            "frame args mismatch"
        );
    }

    fn erpc_spawn_request_for_decode() -> SpawnRequest {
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

    /// F-0003: a non-erpc MFA yields `system_limit`.
    #[test]
    fn non_erpc_mfa_refuses_with_system_limit() {
        let mut req = erpc_spawn_request_for_decode();
        req.mfa.module = Atom::known("rpc");
        let err = decode_erpc_call(&req).expect_err("non-erpc MFA must be Err");
        assert_eq!(err.as_str(), "system_limit");
    }

    /// F-0003: a well-formed erpc request decodes successfully.
    #[test]
    fn valid_erpc_request_decodes_ok() {
        let req = erpc_spawn_request_for_decode();
        let call = decode_erpc_call(&req).expect("valid erpc request must decode");
        assert_eq!(call.module.as_str(), "mymod");
        assert_eq!(call.function.as_str(), "my_func");
    }

    /// F-0003: wrong element count yields `argument_list_decode_failure`.
    #[test]
    fn arg_list_wrong_length_refuses_with_argument_list_decode_failure() {
        let mut req = erpc_spawn_request_for_decode();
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
        let mut req = erpc_spawn_request_for_decode();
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
        let mut req = erpc_spawn_request_for_decode();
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
