//! The [`ErpcHost`] handle: answers inbound `erpc:call` spawn requests by
//! dispatching caller futures on the tokio runtime and replying through the
//! [`NodeSubstrate`](erly_node_substrate::NodeSubstrate) seam.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, LazyLock};

use erly_etf::Term;
use erly_node_substrate::{NodeSubstrate, SpawnRequest, SpawnResponse, SubstrateEvent};
use erly_symbols::{Atom, Pid, Ref};
use futures_util::FutureExt;
use tokio::sync::mpsc;

use crate::call::ErpcCall;
use crate::error::ErpcHostError;
use crate::outcome::ErpcOutcome;

/// `ErpcHostError` specialised to a substrate's error.
type SubErr<S> = ErpcHostError<<S as NodeSubstrate>::Error>;

static ERPC_ATOM: LazyLock<Atom> = LazyLock::new(|| Atom::known("erpc"));
static SYSTEM_LIMIT_ATOM: LazyLock<Atom> = LazyLock::new(|| Atom::known("system_limit"));
static ARG_DECODE_FAILURE_ATOM: LazyLock<Atom> =
    LazyLock::new(|| Atom::known("argument_list_decode_failure"));
static RETURN_ATOM: LazyLock<Atom> = LazyLock::new(|| Atom::known("return"));
static THROW_ATOM: LazyLock<Atom> = LazyLock::new(|| Atom::known("throw"));
static EXIT_ATOM: LazyLock<Atom> = LazyLock::new(|| Atom::known("exit"));
static ERROR_ATOM: LazyLock<Atom> = LazyLock::new(|| Atom::known("error"));
static ERPC_PANIC_ATOM: LazyLock<Atom> = LazyLock::new(|| Atom::known("erpc_panic"));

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

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// The classified outcome of decoding an inbound `SPAWN_REQUEST`.
enum DecodedRequest {
    /// `erpc:execute_call/4`: reply `Accepted` and deliver the result exit.
    /// `reply_ref` is the erpc correlation reference (also carried as
    /// `call.ref_ == Some(reply_ref)`).
    Call { call: ErpcCall, reply_ref: Ref },
    /// `erpc:execute_cast/3`: run the handler fire-and-forget; no reply, no exit.
    Cast { call: ErpcCall },
    /// Not an erpc request, or malformed: reply `Refused` with this reason atom.
    Refuse { reason: Atom },
}

/// Decode an inbound `SPAWN_REQUEST` into a classified [`DecodedRequest`].
///
/// - `erpc:execute_call/4` with args `[Ref, M, F, ArgList]` decodes to
///   [`DecodedRequest::Call`] (`erpc.erl::execute_call/4` lines 1260-1261;
///   caller passes `[Res, M, F, A]` at `erpc.erl:305`).
/// - `erpc:execute_cast/3` with args `[M, F, ArgList]` decodes to
///   [`DecodedRequest::Cast`] (`erpc.erl::cast/4` line 1247 spawns
///   `execute_cast` with `[Mod, Fun, Args]`).
/// - Anything else yields [`DecodedRequest::Refuse`]:
///   - `system_limit` -- MFA is neither erpc entry point (not for us;
///     `system_limit` is the conventional catch-all per `SpawnResponse`).
///   - `argument_list_decode_failure` -- the MFA matches but the argument list
///     cannot be decoded (non-list, wrong element count, non-Reference `Ref`
///     element, non-Atom module/function). Canonical OTP atom from
///     `erts_internal.erl:1065`.
fn decode_erpc_request(request: SpawnRequest) -> DecodedRequest {
    if request.mfa.module.as_str() != ERPC_ATOM.as_str() {
        return DecodedRequest::Refuse {
            reason: SYSTEM_LIMIT_ATOM.clone(),
        };
    }
    let function = request.mfa.function.as_str();
    if function == "execute_call" && request.mfa.arity == 4 {
        decode_call_args(request)
    } else if function == "execute_cast" && request.mfa.arity == 3 {
        decode_cast_args(request)
    } else {
        DecodedRequest::Refuse {
            reason: SYSTEM_LIMIT_ATOM.clone(),
        }
    }
}

/// Refuse reason for a well-formed erpc MFA whose argument list is malformed.
fn arg_decode_failure() -> DecodedRequest {
    DecodedRequest::Refuse {
        reason: ARG_DECODE_FAILURE_ATOM.clone(),
    }
}

/// Decode the `[Ref, M, F, ArgList]` argument list of `erpc:execute_call/4`.
fn decode_call_args(mut request: SpawnRequest) -> DecodedRequest {
    let elements = match &mut request.args {
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => {
            std::mem::take(elements)
        }
        _ => return arg_decode_failure(),
    };
    let [ref_term, module_term, function_term, args] = match <[Term; 4]>::try_from(elements) {
        Ok(elements) => elements,
        Err(_) => return arg_decode_failure(),
    };
    let ref_ = match &ref_term {
        Term::Reference(r) => r.clone(),
        _ => return arg_decode_failure(),
    };
    let module = match &module_term {
        Term::Atom(a) => a.clone(),
        _ => return arg_decode_failure(),
    };
    let function = match &function_term {
        Term::Atom(a) => a.clone(),
        _ => return arg_decode_failure(),
    };
    DecodedRequest::Call {
        call: ErpcCall {
            ref_: Some(ref_.clone()),
            module,
            function,
            args: Arc::new(args),
            from: request.from,
        },
        reply_ref: ref_,
    }
}

/// Decode the `[M, F, ArgList]` argument list of `erpc:execute_cast/3`.
///
/// A cast carries no correlation reference, so the decoded [`ErpcCall`] has
/// `ref_ == None` (`erpc.erl::execute_cast/3` lines 1284-1298).
fn decode_cast_args(mut request: SpawnRequest) -> DecodedRequest {
    let elements = match &mut request.args {
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => {
            std::mem::take(elements)
        }
        _ => return arg_decode_failure(),
    };
    let [module_term, function_term, args] = match <[Term; 3]>::try_from(elements) {
        Ok(elements) => elements,
        Err(_) => return arg_decode_failure(),
    };
    let module = match &module_term {
        Term::Atom(a) => a.clone(),
        _ => return arg_decode_failure(),
    };
    let function = match &function_term {
        Term::Atom(a) => a.clone(),
        _ => return arg_decode_failure(),
    };
    DecodedRequest::Cast {
        call: ErpcCall {
            ref_: None,
            module,
            function,
            args: Arc::new(args),
            from: request.from,
        },
    }
}

/// Build the OTP erpc exit-reason tuple for a handler [`ErpcOutcome`].
///
/// Each class maps to the shape `erpc:execute_call/4` produces for the same
/// Erlang result class (`erpc.erl` lines 1260-1277):
/// - `Return(v)` -> `{Ref, return, v}` (line 1262);
/// - `Throw(r)` -> `{Ref, throw, r}` (line 1265);
/// - `Exit(r)` -> `{Ref, exit, r}` (line 1267);
/// - `ErpcError(r)` -> `{Ref, error, {erpc, r}}` (line 1271);
/// - `Error(r)` -> `{Ref, error, r, [{M, F, A, []}]}` (line 1274, with the
///   single synthetic stack frame -- see [`build_error_term`]).
fn build_outcome_term(ref_: &Ref, call: &ErpcCall, outcome: ErpcOutcome) -> Term {
    match outcome {
        ErpcOutcome::Return(value) => build_return_term(ref_, value),
        ErpcOutcome::Throw(reason) => build_class_term(ref_, &THROW_ATOM, reason),
        ErpcOutcome::Exit(reason) => build_class_term(ref_, &EXIT_ATOM, reason),
        ErpcOutcome::ErpcError(reason) => build_erpc_error_term(ref_, reason),
        ErpcOutcome::Error(reason) => build_error_term(ref_, call, reason),
    }
}

/// Build `{Ref, return, ReturnValue}` -- the OTP erpc success exit reason.
///
/// Reference: `erpc.erl::execute_call/4` line 1262.
fn build_return_term(ref_: &Ref, return_value: Term) -> Term {
    Term::Tuple(vec![
        Term::Reference(ref_.clone()),
        Term::Atom(RETURN_ATOM.clone()),
        return_value,
    ])
}

/// Build `{Ref, Class, Reason}` for the `throw` / `exit` three-tuple shapes.
///
/// Reference: `erpc.erl::execute_call/4` lines 1265 (`throw`) and 1267 (`exit`).
fn build_class_term(ref_: &Ref, class: &Atom, reason: Term) -> Term {
    Term::Tuple(vec![
        Term::Reference(ref_.clone()),
        Term::Atom(class.clone()),
        reason,
    ])
}

/// Build `{Ref, error, {erpc, Reason}}` -- an OTP erpc protocol error.
///
/// Unlike an application exception, this shape has no stack element. OTP's
/// `result/4` raises `error({erpc, Reason})` directly for it.
///
/// Reference: `erpc.erl::execute_call/4` lines 1268-1274 and `result/4`
/// lines 1379-1382.
fn build_erpc_error_term(ref_: &Ref, reason: Term) -> Term {
    Term::Tuple(vec![
        Term::Reference(ref_.clone()),
        Term::Atom(ERROR_ATOM.clone()),
        Term::Tuple(vec![Term::Atom(ERPC_ATOM.clone()), reason]),
    ])
}

/// Build `{Ref, error, erpc_panic, [{M, F, A, []}]}` for a panicking handler.
///
/// A Rust panic has no Erlang error reason, so the host reports the sentinel
/// atom `erpc_panic` in the `error` exit-reason shape.
fn build_panic_term(ref_: &Ref, call: &ErpcCall) -> Term {
    build_error_term(ref_, call, Term::Atom(ERPC_PANIC_ATOM.clone()))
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
fn build_error_term(ref_: &Ref, call: &ErpcCall, reason: Term) -> Term {
    let frame = Term::Tuple(vec![
        Term::Atom(call.module.clone()),
        Term::Atom(call.function.clone()),
        call.args.as_ref().clone(),
        Term::Nil,
    ]);
    let stack = Term::List {
        elements: vec![frame],
        tail: Box::new(Term::Nil),
    };
    Term::Tuple(vec![
        Term::Reference(ref_.clone()),
        Term::Atom(ERROR_ATOM.clone()),
        reason,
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
        Ref::new(Atom::known("test@127.0.0.1"), 1, &[1, 0, 0]).expect("valid ref")
    }

    fn test_pid() -> Pid {
        Pid::new(Atom::known("peer@127.0.0.1"), 1, 0, 1)
    }

    fn test_call(module: &str, function: &str, args: Term) -> ErpcCall {
        ErpcCall {
            ref_: Some(test_ref()),
            module: Atom::known(module),
            function: Atom::known(function),
            args: Arc::new(args),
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

    // --- Exit-shape encoding (erpc.erl execute_call/4 lines 1260-1277) ---

    /// `Return(v)` encodes `{Ref, return, v}` (erpc.erl line 1262).
    #[test]
    fn return_outcome_encodes_return_tuple() {
        let call = test_call("mymod", "my_func", Term::Nil);
        let value = Term::Atom(Atom::known("the_value"));
        let term = build_outcome_term(&test_ref(), &call, ErpcOutcome::Return(value.clone()));
        match &term {
            Term::Tuple(els) => {
                assert_eq!(els.len(), 3);
                assert!(matches!(&els[1], Term::Atom(a) if a.as_str() == "return"));
                assert_eq!(els[2], value);
            }
            other => panic!("expected 3-tuple, got {other:?}"),
        }
    }

    /// `Throw(r)` encodes `{Ref, throw, r}` (erpc.erl line 1265).
    #[test]
    fn throw_outcome_encodes_throw_tuple() {
        let call = test_call("mymod", "my_func", Term::Nil);
        let reason = Term::Atom(Atom::known("thrown"));
        let term = build_outcome_term(&test_ref(), &call, ErpcOutcome::Throw(reason.clone()));
        match &term {
            Term::Tuple(els) => {
                assert_eq!(els.len(), 3);
                assert!(matches!(&els[1], Term::Atom(a) if a.as_str() == "throw"));
                assert_eq!(els[2], reason);
            }
            other => panic!("expected 3-tuple, got {other:?}"),
        }
    }

    /// `Exit(r)` encodes `{Ref, exit, r}` (erpc.erl line 1267).
    #[test]
    fn exit_outcome_encodes_exit_tuple() {
        let call = test_call("mymod", "my_func", Term::Nil);
        let reason = Term::Atom(Atom::known("shutdown"));
        let term = build_outcome_term(&test_ref(), &call, ErpcOutcome::Exit(reason.clone()));
        match &term {
            Term::Tuple(els) => {
                assert_eq!(els.len(), 3);
                assert!(matches!(&els[1], Term::Atom(a) if a.as_str() == "exit"));
                assert_eq!(els[2], reason);
            }
            other => panic!("expected 3-tuple, got {other:?}"),
        }
    }

    /// `Error(r)` encodes `{Ref, error, r, [{M, F, Args, []}]}` (erpc.erl line
    /// 1274) with the single synthetic stack frame trim_stack/4 guarantees.
    #[test]
    fn error_outcome_encodes_error_tuple_with_one_frame_stack() {
        let call = test_call("mymod", "my_func", Term::Nil);
        let reason = Term::Atom(Atom::known("badarg"));
        let term = build_outcome_term(&test_ref(), &call, ErpcOutcome::Error(reason.clone()));
        assert_error_stack_is_one_frame_mfa(&term, "mymod", "my_func");
        match &term {
            Term::Tuple(els) => assert_eq!(els[2], reason, "error reason threads through"),
            other => panic!("expected Tuple, got {other:?}"),
        }
    }

    /// `ErpcError(r)` encodes `{Ref, error, {erpc, r}}` without a stack.
    #[test]
    fn erpc_error_outcome_encodes_three_tuple_without_stack() {
        let call = test_call("mymod", "my_func", Term::Nil);
        let reason = Term::Atom(Atom::known("system_limit"));
        let term = build_outcome_term(&test_ref(), &call, ErpcOutcome::ErpcError(reason.clone()));
        let elements = match &term {
            Term::Tuple(elements) => elements,
            other => panic!("expected 3-tuple, got {other:?}"),
        };
        assert_eq!(elements.len(), 3);
        assert!(matches!(&elements[1], Term::Atom(a) if a.as_str() == "error"));
        assert_eq!(
            elements[2],
            Term::Tuple(vec![Term::Atom(Atom::known("erpc")), reason])
        );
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
        let term = build_error_term(&test_ref(), &call, Term::Atom(Atom::known("badarg")));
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
        assert_eq!(
            format!("{:?}", frame[2]),
            format!("{args:?}"),
            "frame args mismatch"
        );
    }

    /// A panicking handler encodes `{Ref, error, erpc_panic, [{M, F, A, []}]}`.
    #[test]
    fn panic_term_reason_is_erpc_panic() {
        let call = test_call("panic_mod", "panic_fn", Term::Nil);
        let term = build_panic_term(&test_ref(), &call);
        assert_error_stack_is_one_frame_mfa(&term, "panic_mod", "panic_fn");
        let elements = match &term {
            Term::Tuple(els) => els,
            other => panic!("expected Tuple, got {other:?}"),
        };
        assert!(matches!(&elements[2], Term::Atom(a) if a.as_str() == "erpc_panic"));
    }

    // --- Request decode classification ---

    fn call_spawn_request() -> SpawnRequest {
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

    fn cast_spawn_request() -> SpawnRequest {
        // Cast args: [Module, Function, ArgList] -- no correlation Ref.
        let args = Term::List {
            elements: vec![
                Term::Atom(Atom::known("castmod")),
                Term::Atom(Atom::known("cast_func")),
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
                function: Atom::known("execute_cast"),
                arity: 3,
            },
            args,
            // erpc:cast/4 spawns with `[{reply, no}]` and no monitor.
            opts: SpawnOpts {
                link: false,
                monitor: false,
                reply: Some(Atom::known("no")),
                ..SpawnOpts::default()
            },
            trace_token: None,
        }
    }

    fn expect_refuse(req: SpawnRequest) -> String {
        match decode_erpc_request(req) {
            DecodedRequest::Refuse { reason } => reason.as_str().to_owned(),
            DecodedRequest::Call { .. } => panic!("expected Refuse, got Call"),
            DecodedRequest::Cast { .. } => panic!("expected Refuse, got Cast"),
        }
    }

    /// F-0003: a non-erpc module yields `system_limit`.
    #[test]
    fn non_erpc_module_refuses_with_system_limit() {
        let mut req = call_spawn_request();
        req.mfa.module = Atom::known("rpc");
        assert_eq!(expect_refuse(req), "system_limit");
    }

    /// A well-formed `erpc:execute_call/4` decodes to a `Call` with a ref.
    #[test]
    fn valid_call_request_decodes_to_call() {
        match decode_erpc_request(call_spawn_request()) {
            DecodedRequest::Call { call, reply_ref } => {
                assert_eq!(call.module.as_str(), "mymod");
                assert_eq!(call.function.as_str(), "my_func");
                assert_eq!(call.ref_.as_ref(), Some(&reply_ref));
            }
            _ => panic!("expected Call"),
        }
    }

    /// Decoding consumes the request and moves the potentially large argument
    /// payload into the handler call.
    #[test]
    fn call_request_decode_moves_argument_payload() {
        let payload = vec![7_u8; 8 * 1024];
        let payload_ptr = payload.as_ptr();
        let mut request = call_spawn_request();
        let Term::List { elements, .. } = &mut request.args else {
            panic!("call request args must be a list");
        };
        elements[3] = Term::Binary(payload);

        match decode_erpc_request(request) {
            DecodedRequest::Call { call, .. } => match call.args.as_ref() {
                Term::Binary(bytes) => assert_eq!(bytes.as_ptr(), payload_ptr),
                other => panic!("expected binary argument payload, got {other:?}"),
            },
            _ => panic!("expected Call"),
        }
    }

    /// A well-formed `erpc:execute_cast/3` decodes to a `Cast` with no ref.
    #[test]
    fn valid_cast_request_decodes_to_cast() {
        match decode_erpc_request(cast_spawn_request()) {
            DecodedRequest::Cast { call } => {
                assert_eq!(call.module.as_str(), "castmod");
                assert_eq!(call.function.as_str(), "cast_func");
                assert!(call.ref_.is_none(), "a cast carries no correlation ref");
            }
            _ => panic!("expected Cast"),
        }
    }

    /// `execute_cast` with the wrong arity is refused with `system_limit`.
    #[test]
    fn cast_wrong_arity_refuses_with_system_limit() {
        let mut req = cast_spawn_request();
        req.mfa.arity = 4;
        assert_eq!(expect_refuse(req), "system_limit");
    }

    /// A cast whose arg list has the wrong element count yields
    /// `argument_list_decode_failure`.
    #[test]
    fn cast_wrong_arg_length_refuses_with_argument_list_decode_failure() {
        let mut req = cast_spawn_request();
        req.args = Term::List {
            elements: vec![Term::Atom(Atom::known("m")), Term::Atom(Atom::known("f"))],
            tail: Box::new(Term::Nil),
        };
        assert_eq!(expect_refuse(req), "argument_list_decode_failure");
    }

    /// F-0003: wrong element count in the call arg list yields
    /// `argument_list_decode_failure`, not `system_limit`.
    #[test]
    fn call_wrong_arg_length_refuses_with_argument_list_decode_failure() {
        let mut req = call_spawn_request();
        req.args = Term::List {
            elements: vec![
                Term::Reference(test_ref()),
                Term::Atom(Atom::known("m")),
                Term::Atom(Atom::known("f")),
            ],
            tail: Box::new(Term::Nil),
        };
        assert_eq!(expect_refuse(req), "argument_list_decode_failure");
    }

    /// F-0003: non-list call args yields `argument_list_decode_failure`.
    #[test]
    fn non_list_args_refuses_with_argument_list_decode_failure() {
        let mut req = call_spawn_request();
        req.args = Term::Atom(Atom::known("not_a_list"));
        assert_eq!(expect_refuse(req), "argument_list_decode_failure");
    }

    /// F-0003: non-Ref first element yields `argument_list_decode_failure`.
    #[test]
    fn non_ref_first_element_refuses_with_argument_list_decode_failure() {
        let mut req = call_spawn_request();
        req.args = Term::List {
            elements: vec![
                Term::Atom(Atom::known("not_a_ref")),
                Term::Atom(Atom::known("m")),
                Term::Atom(Atom::known("f")),
                Term::Nil,
            ],
            tail: Box::new(Term::Nil),
        };
        assert_eq!(expect_refuse(req), "argument_list_decode_failure");
    }
}
