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
                                    Err(_) => build_panic_term(&entry.call.ref_),
                                }
                            }
                            Err(_) => build_panic_term(&entry.call.ref_),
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

fn build_panic_term(ref_: &Ref) -> Term {
    let reason = Atom::from_utf8(b"erpc_panic").expect("static atom");
    build_error_term(ref_, reason)
}

fn build_error_term(ref_: &Ref, reason: Atom) -> Term {
    let error_atom = Atom::from_utf8(b"error").expect("static atom");
    Term::Tuple(vec![
        Term::Reference(ref_.clone()),
        Term::Atom(error_atom),
        Term::Atom(reason),
        Term::Nil,
    ])
}
