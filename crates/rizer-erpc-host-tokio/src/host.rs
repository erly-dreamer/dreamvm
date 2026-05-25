//! [`ErpcHost`]: handles inbound `erpc:call` spawn requests via the Node's
//! spawn-handler hook (tokio variant).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use rizer_etf::Term;
use rizer_node_tokio::{Node, NodeEvent, SpawnDecision, SpawnHandler, SpawnRequest, SpawnResponse};
use rizer_symbols::{Atom, Ref};
use tokio::sync::mpsc;

use crate::call::ErpcCall;
use crate::error::ErpcHostError;

// ---------------------------------------------------------------------------
// Shared state
// ---------------------------------------------------------------------------

// Mode A scaffolding: these fields are populated by the SpawnHandler and will
// be consumed by the drive loop when Mode B/C lands. All fields are
// structurally correct; the dead_code lint fires because Mode A never reaches
// the dispatch path.
#[allow(dead_code)]
struct PendingEntry {
    call: ErpcCall,
    from: rizer_symbols::Pid,
    request_ref: Ref,
    link: bool,
    monitor: bool,
}

struct SharedState {
    pending: HashMap<Ref, PendingEntry>,
    #[allow(dead_code)]
    results_tx: mpsc::UnboundedSender<(rizer_symbols::Pid, Term)>,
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

        let correlation_ref = call.ref_.clone();
        {
            let mut state = self.state.lock().expect("erpc tokio state lock poisoned");
            state.pending.insert(
                correlation_ref,
                PendingEntry {
                    call,
                    from: request.from.clone(),
                    request_ref: request.ref_.clone(),
                    link: request.opts.link,
                    monitor: request.opts.monitor,
                },
            );
        }

        // Return `Reply(Refused)` with a dummy refused for Mode A.
        // At v0.1, rizer-node-tokio is Mode A (initiator-only); inbound
        // `SPAWN_REQUEST` messages do not arrive. This handler is present
        // for API symmetry with the blocking variant and for Mode B/C readiness.
        // When Mode B/C lands, return `Defer(handle)` using the same pattern
        // as `rizer-erpc-host-blocking`. The pending map is populated so the
        // handler is ready to pivot.
        //
        // Mode A note: the only reachable code path here is via tests that
        // manually inject a SpawnRequest via `SpawnRequested` events, which
        // the tokio node surfaces (event type differs from blocking). The
        // `SpawnRequested` event carries only from/ref; actual dispatch uses
        // the `pending` map keyed by the erpc correlation ref.
        SpawnDecision::Reply(SpawnResponse::default_refused())
    }
}

// ---------------------------------------------------------------------------
// ErpcHost
// ---------------------------------------------------------------------------

/// Handles inbound `erpc:call` requests on an async [`Node`].
///
/// At v0.1 (Mode A), `rizer-node-tokio` is initiator-only; inbound
/// `SPAWN_REQUEST` messages do not arrive. `ErpcHost` is present for API
/// symmetry and for consumers who want to compose the same host-crate pattern
/// across both runtimes, or who intend to upgrade to Mode B/C.
///
/// When Mode B/C lands, the host will:
/// 1. Defer spawn requests via `SpawnDecision::Defer`.
/// 2. Spawn a tokio task per request.
/// 3. Send `SpawnResponse::Accepted { pid }` via `NodeReplyHandle`.
/// 4. Deliver the result via `Node::exit(pid, {Ref, return, Result})`.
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
/// `erpc:call` requires OTP 23+ (`DFLAG_SPAWN`). Mode B/C required for
/// inbound connections. See `docs/crates/rizer-erpc-host-tokio.md`.
pub struct ErpcHost {
    #[allow(dead_code)]
    state: Arc<Mutex<SharedState>>,
    #[allow(dead_code)]
    results_rx: mpsc::UnboundedReceiver<(rizer_symbols::Pid, Term)>,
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
        let (results_tx, results_rx) = mpsc::unbounded_channel::<(rizer_symbols::Pid, Term)>();

        let state = Arc::new(Mutex::new(SharedState {
            pending: HashMap::new(),
            results_tx,
        }));

        // Capture handler_fn for future Mode B/C dispatch.
        let _handler_fn = handler_fn;

        let spawn_handler = Box::new(ErpcSpawnHandler {
            state: Arc::clone(&state),
        });

        let host = ErpcHost { state, results_rx };
        (spawn_handler, host)
    }

    /// Process `NodeEvent`s from the node's event stream.
    ///
    /// At v0.1 (Mode A) `SpawnRequested` events do not fire. This method is
    /// present for drive-loop symmetry and future Mode B/C readiness.
    pub async fn handle_node_events(
        &mut self,
        _events: &[NodeEvent],
        _node: &Node,
    ) -> Result<Vec<ErpcEvent>, ErpcHostError> {
        // Mode A: no inbound spawn requests; no-op.
        Ok(vec![])
    }

    /// Drain completed erpc results.
    ///
    /// At v0.1 (Mode A) the results channel is always empty. This method is
    /// present for drive-loop symmetry.
    pub async fn drain_results(&mut self, _node: &Node) -> Result<usize, ErpcHostError> {
        // Mode A: no results to drain.
        Ok(0)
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
