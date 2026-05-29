//! Per-peer actor: command intake interleaved with adapter I/O.
//!
//! [`PeerActor`] holds one [`AsyncAdapter`] + [`Rpc`] state machine and a
//! command receiver. Its [`PeerActor::run`] method is the body spawned by the
//! pool -- either as a `tokio::spawn`'d task (`TaskPerPeer` layout) or as a
//! future polled by a coordinator (`Multiplexed` layout).
//!
//! ## Why we hold adapter + Rpc separately (not AsyncRpcDriver)
//!
//! The public `with_peer` API hands `(&mut A, &mut Rpc)` to the user closure.
//! `AsyncRpcDriver`'s fields are private, so we cannot extract those refs
//! from an externally-owned driver. Holding `adapter` and `rpc` directly in
//! the actor gives the closure direct access.
//! The I/O step logic is a short inline port of `AsyncRpcDriver::step`:
//! poll -> feed Rpc -> drain outbound.
//!
//! ## Why `run` returns `Option<PeerDownReason>`
//!
//! The actor does not emit `PoolEvent::PeerDown` itself. It returns the
//! reason for exit (`Some` for adapter-close / error, `None` for an explicit
//! `Shutdown` command) and lets the pool's supervisor task drive the
//! after-`Up` state transition (`Up -> Reconnecting` / `Failed`), event
//! emission, and reconnect scheduling. Centralising that in one place keeps
//! the entry state and the observable event consistent.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use erly_dist_pool_types::PeerDownReason;
use erly_erldist::{AsyncAdapter, DistEvent, DistMessage, NodeDownReason};
use erly_rpc::Rpc;
use tokio::sync::{Notify, mpsc, oneshot};

const MAX_OUTBOUND_PER_STEP: usize = 64;

// ---------------------------------------------------------------------------
// Per-peer work function type
// ---------------------------------------------------------------------------

/// Type-erased work function sent to a peer actor via its command channel.
///
/// When the pool dispatches `with_peer(f)`, it wraps `f` into a `WorkFn` that:
/// 1. Calls `f(&mut A, &mut Rpc)`, driving the user's future to completion.
/// 2. Sends the result via a captured `oneshot::Sender`.
///
/// The erased form keeps the channel type `ActorRequest<A>` without threading
/// `R` or `Fut` through it.
///
/// We use `for<'a>` HRTB to express that the boxed future borrows `adapter`
/// and `rpc` only for the duration of the call, not the `'static` lifetime.
pub(crate) type WorkFnBox<A> = Box<
    dyn for<'a> FnOnce(&'a mut A, &'a mut Rpc) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>>
        + Send,
>;

// ---------------------------------------------------------------------------
// Actor requests
// ---------------------------------------------------------------------------

/// Type-erased request sent to a peer actor over its command channel.
///
/// Teardown is *not* a request variant: the reliable shutdown path is the
/// `Arc<Notify>` passed to [`PeerActor::run`] (armed by `remove_peer` /
/// `shutdown`), which is not bounded by the command channel's capacity. A
/// dropped command channel (every `cmd_tx` clone gone) is the secondary
/// exit path.
pub(crate) enum ActorRequest<A: AsyncAdapter> {
    /// Run a closure on `(&mut A, &mut Rpc)` and deliver result via oneshot.
    WithPeer { work: WorkFnBox<A> },
}

/// Build an [`ActorRequest::WithPeer`] from a user-supplied closure `f` and
/// a reply channel.
///
/// `F` must return a boxed future (`Pin<Box<dyn Future<Output = R> + Send + '_>>`)
/// so the future's lifetime can be tied to the `&'a mut A` / `&'a mut Rpc`
/// borrows via HRTB. The pool's `with_peer` method wraps the user's `Fut` in
/// `Box::pin` at the call site.
pub(crate) fn make_with_peer_request<A, F, R>(f: F, reply_tx: oneshot::Sender<R>) -> ActorRequest<A>
where
    A: AsyncAdapter + Send + 'static,
    F: for<'a> FnOnce(&'a mut A, &'a mut Rpc) -> Pin<Box<dyn Future<Output = R> + Send + 'a>>
        + Send
        + 'static,
    R: Send + 'static,
{
    let work: WorkFnBox<A> = Box::new(move |adapter, rpc| {
        let fut = f(adapter, rpc);
        Box::pin(async move {
            let result = fut.await;
            // Discard errors: reply_tx may be closed if the caller dropped the
            // with_peer future. The operation ran to completion; discarding the
            // result is correct (cancel-safe).
            let _ = reply_tx.send(result);
        })
    });
    ActorRequest::WithPeer { work }
}

// ---------------------------------------------------------------------------
// PeerActor
// ---------------------------------------------------------------------------

/// The per-peer async actor.
///
/// Drives adapter I/O interleaved with command intake. Owned exclusively by
/// its host task. Carries no identity field: the wrapper (in
/// `crate::pool::build_peer_body`) holds the `NodeName` and stamps it onto
/// the [`crate::pool::ExitNotice`] when the actor returns.
pub(crate) struct PeerActor<A: AsyncAdapter> {
    adapter: A,
    rpc: Rpc,
    pending_sends: VecDeque<DistMessage>,
}

impl<A: AsyncAdapter + Send + 'static> PeerActor<A> {
    pub(crate) fn new(adapter: A, rpc: Rpc) -> Self {
        Self {
            adapter,
            rpc,
            pending_sends: VecDeque::new(),
        }
    }

    /// Run the actor loop until the adapter closes, a `Shutdown` arrives, or
    /// the `shutdown` notify fires.
    ///
    /// Returns `Some(reason)` if the actor exits because the adapter closed
    /// or errored; `None` if it observed the `shutdown` notify or its command
    /// channel was dropped. The wrapper (see `crate::pool::build_peer_body`)
    /// forwards this to the pool's supervisor task.
    ///
    /// The `shutdown` notify is the *reliable* teardown path: it is not
    /// subject to the bounded command channel's capacity, so a full command
    /// channel (many in-flight `with_peer` requests) cannot drop the
    /// teardown signal. `remove_peer` / `shutdown` arm it directly.
    /// Command-channel close (every `cmd_tx` clone dropped) is the secondary
    /// exit path.
    pub(crate) async fn run(
        mut self,
        mut cmd_rx: mpsc::Receiver<ActorRequest<A>>,
        shutdown: Arc<Notify>,
    ) -> Option<PeerDownReason> {
        loop {
            tokio::select! {
                biased;

                () = shutdown.notified() => return None,

                cmd = cmd_rx.recv() => {
                    match cmd {
                        None => return None,
                        Some(ActorRequest::WithPeer { work }) => {
                            work(&mut self.adapter, &mut self.rpc).await;
                        }
                    }
                }

                poll_result = self.adapter.poll() => {
                    if let StepOutcome::Closed(reason) = self.step_inbound(poll_result).await {
                        return Some(reason);
                    }
                }
            }
        }
    }

    async fn step_inbound(&mut self, poll_result: Result<Vec<DistEvent>, A::Error>) -> StepOutcome {
        let events = match poll_result {
            Ok(evs) => evs,
            Err(e) => return StepOutcome::Closed(PeerDownReason::AdapterError(e.to_string())),
        };

        let mut closed_reason: Option<PeerDownReason> = None;

        for ev in &events {
            self.rpc.on_event(ev);
            if let DistEvent::Closed { reason } = ev {
                closed_reason = Some(map_nodedown_reason(*reason));
            }
        }

        // Drain outbound: Rpc auto-replies then caller-enqueued sends.
        let mut sent = 0;
        while sent < MAX_OUTBOUND_PER_STEP {
            let Some(msg) = self.rpc.take_outbound() else {
                break;
            };
            if let Err(e) = self.adapter.send(msg).await {
                return StepOutcome::Closed(PeerDownReason::AdapterError(e.to_string()));
            }
            sent += 1;
        }
        while sent < MAX_OUTBOUND_PER_STEP {
            let Some(msg) = self.pending_sends.pop_front() else {
                break;
            };
            if let Err(e) = self.adapter.send(msg).await {
                return StepOutcome::Closed(PeerDownReason::AdapterError(e.to_string()));
            }
            sent += 1;
        }

        if let Some(reason) = closed_reason {
            return StepOutcome::Closed(reason);
        }

        StepOutcome::Continue
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

enum StepOutcome {
    Continue,
    Closed(PeerDownReason),
}

fn map_nodedown_reason(reason: NodeDownReason) -> PeerDownReason {
    match reason {
        NodeDownReason::NetTickTimeout => PeerDownReason::PeerNotResponding,
        NodeDownReason::ConnectionClosed => PeerDownReason::Closed,
        NodeDownReason::SendNetTickFailed => PeerDownReason::SendNetTickFailed,
        NodeDownReason::ConnectionSetupFailed => PeerDownReason::ConnectionSetupFailed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every `NodeDownReason` maps to its own distinct `PeerDownReason`; the
    /// mapping is 1:1 so the OTP `nodedown_reason` identity survives the pool
    /// boundary rather than collapsing into a generic bucket.
    #[test]
    fn nodedown_reason_maps_one_to_one() {
        assert!(matches!(
            map_nodedown_reason(NodeDownReason::NetTickTimeout),
            PeerDownReason::PeerNotResponding
        ));
        assert!(matches!(
            map_nodedown_reason(NodeDownReason::ConnectionClosed),
            PeerDownReason::Closed
        ));
        assert!(matches!(
            map_nodedown_reason(NodeDownReason::SendNetTickFailed),
            PeerDownReason::SendNetTickFailed
        ));
        assert!(matches!(
            map_nodedown_reason(NodeDownReason::ConnectionSetupFailed),
            PeerDownReason::ConnectionSetupFailed
        ));
    }
}
