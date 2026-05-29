//! [`ErpcHost`]: handles inbound `erpc:call` spawn requests via the Node's
//! spawn-handler hook (tokio variant).

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use erly_etf::Term;
use erly_node_tokio::{
    Node, NodeEvent, SpawnDecision, SpawnHandler, SpawnRequest, SpawnRequestHandle, SpawnResponse,
};
use erly_symbols::{Atom, NodeName, Ref};
use futures_util::FutureExt;
use tokio::sync::mpsc;

use crate::call::ErpcCall;
use crate::error::ErpcHostError;

// ---------------------------------------------------------------------------
// Shared state
// ---------------------------------------------------------------------------

struct PendingEntry {
    handle: SpawnRequestHandle,
    call: ErpcCall,
}

struct SharedState {
    /// Pending deferred requests keyed by the spawn request ref emitted on
    /// `NodeEvent::SpawnRequestDeferred`.
    pending: HashMap<Ref, PendingEntry>,
    results_tx: mpsc::UnboundedSender<(erly_symbols::Pid, Term)>,
}

type HandlerFuture = Pin<Box<dyn Future<Output = Term> + Send>>;
type HandlerFn = dyn Fn(ErpcCall) -> HandlerFuture + Send + Sync;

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

        if request.mfa.module != erpc_atom
            || request.mfa.function != execute_call_atom
            || request.mfa.arity != 4
        {
            return SpawnDecision::Reply(SpawnResponse::default_refused());
        }

        let call = match decode_erpc_args(&request) {
            Some(c) => c,
            None => return SpawnDecision::Reply(SpawnResponse::default_refused()),
        };

        let peer = match NodeName::parse(request.from.node().as_str()) {
            Ok(peer) => peer,
            Err(_) => return SpawnDecision::Reply(SpawnResponse::default_refused()),
        };
        let handle = SpawnRequestHandle::new(
            peer,
            request.ref_.clone(),
            request.from.clone(),
            request.opts.link,
            request.opts.monitor,
        );
        let event_ref = request.ref_.clone();
        {
            let mut state = self.state.lock().expect("erpc tokio state lock poisoned");
            state
                .pending
                .insert(event_ref, PendingEntry { handle, call });
        }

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

/// Handles inbound `erpc:call` requests on an async [`Node`].
///
/// `ErpcHost` intercepts `SPAWN_REQUEST` messages with MFA
/// `erpc:execute_call/4`, defers them from the node drive task, sends
/// `SpawnResponse::Accepted { pid }`, runs the consumer future on a tokio
/// task, and later delivers `{Ref, return, Result}` through `Node::exit`.
///
/// # Drive loop integration
///
/// ```ignore
/// let (handler, mut host) = ErpcHost::build(|call| async move {
///     Term::Atom(atom("ok"))
/// });
/// // Install handler in NodeConfig::spawn_handler.
///
/// loop {
///     let events = node.next_events().await;
///     host.handle_node_events(&events, &node).await?;
///     host.drain_results(&node).await?;
/// }
/// ```
///
/// # OTP version compatibility
///
/// `erpc:call` requires OTP 23+ (`DFLAG_SPAWN`). See
/// `docs/crates/erly-erpc-host-tokio.md`.
pub struct ErpcHost {
    state: Arc<Mutex<SharedState>>,
    results_rx: mpsc::UnboundedReceiver<(erly_symbols::Pid, Term)>,
    handler_fn: Arc<HandlerFn>,
}

impl ErpcHost {
    /// Build an `ErpcHost` and the `SpawnHandler` to install in `NodeConfig`.
    ///
    /// Returns `(handler, host)`. Install `handler` in
    /// `NodeConfig::spawn_handler` before constructing the node.
    pub fn build<F, Fut>(handler_fn: F) -> (Box<dyn SpawnHandler>, Self)
    where
        F: Fn(ErpcCall) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Term> + Send + 'static,
    {
        let (results_tx, results_rx) = mpsc::unbounded_channel::<(erly_symbols::Pid, Term)>();

        let state = Arc::new(Mutex::new(SharedState {
            pending: HashMap::new(),
            results_tx,
        }));

        let handler_fn: Arc<HandlerFn> = Arc::new(move |call: ErpcCall| Box::pin(handler_fn(call)));

        let spawn_handler = Box::new(ErpcSpawnHandler {
            state: Arc::clone(&state),
        });

        let host = ErpcHost {
            state,
            results_rx,
            handler_fn,
        };
        (spawn_handler, host)
    }

    /// Process `NodeEvent`s from the node's event stream.
    pub async fn handle_node_events(
        &mut self,
        events: &[NodeEvent],
        node: &Node,
    ) -> Result<Vec<ErpcEvent>, ErpcHostError> {
        let erpc_events = Vec::new();
        for event in events {
            if let NodeEvent::SpawnRequestDeferred { ref_, .. } = event {
                let entry = {
                    let mut state = self.state.lock().expect("erpc tokio state lock poisoned");
                    state.pending.remove(ref_)
                };
                if let Some(entry) = entry {
                    let pid = node.local_pid().await;
                    node.reply_handle()
                        .reply_spawn_request(
                            entry.handle,
                            SpawnResponse::Accepted { pid: pid.clone() },
                        )
                        .await?;

                    let results_tx = {
                        self.state
                            .lock()
                            .expect("erpc tokio state lock poisoned")
                            .results_tx
                            .clone()
                    };
                    let handler_fn = Arc::clone(&self.handler_fn);
                    tokio::spawn(async move {
                        let future = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            handler_fn(entry.call.clone())
                        }));
                        let reply_term = match future {
                            Ok(future) => {
                                match std::panic::AssertUnwindSafe(future).catch_unwind().await {
                                    Ok(result) => build_return_term(&entry.call.ref_, result),
                                    Err(_) => build_panic_term(&entry.call),
                                }
                            }
                            Err(_) => build_panic_term(&entry.call),
                        };
                        let _ = results_tx.send((pid, reply_term));
                    });
                }
            }
        }
        Ok(erpc_events)
    }

    /// Drain completed erpc results and deliver them through `Node::exit`.
    pub async fn drain_results(&mut self, node: &Node) -> Result<usize, ErpcHostError> {
        let mut count = 0;
        while let Ok((pid, result)) = self.results_rx.try_recv() {
            node.exit(pid, result).await?;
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
    /// The task runtime shut down; the pending request could not be dispatched.
    RuntimeShutdown,
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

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
    use erly_symbols::{NodeName, Pid};

    fn atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).expect("valid atom")
    }

    fn test_ref() -> Ref {
        let node_atom = atom("test@127.0.0.1");
        Ref::new(node_atom, 1, &[1, 0, 0]).expect("valid ref")
    }

    fn test_pid() -> Pid {
        let node_atom = atom("peer@127.0.0.1");
        Pid::new(node_atom, 1, 0, 1)
    }

    fn test_call(module: &str, function: &str, args: Term) -> ErpcCall {
        ErpcCall {
            ref_: test_ref(),
            module: atom(module),
            function: atom(function),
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
        let reason = atom("some_error");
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
            elements: vec![Term::Atom(atom("arg1")), Term::Atom(atom("arg2"))],
            tail: Box::new(Term::Nil),
        };
        let call = test_call("mymod", "my_func", args.clone());
        let reason = atom("badarg");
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

    // Confirm the NodeName constructor used in tests compiles (it's visible
    // only under #[cfg(test)] and must stay importable).
    fn _use_node_name(_: NodeName) {}
}
