//! BEAM-triggered outbound-connect queue (shared lower home for the connect
//! request/response state).
//!
//! DREAM owns its distribution transport OUTSIDE the BEAM `net_kernel`
//! gen_server, so a BEAM process that wants to DIAL a peer
//! (`net_kernel:connect_node/1`, the `gen:call` auto-connect leg) cannot reach
//! the node coordinator (layer 9) from where it runs. Two layers need to park a
//! dial here:
//!
//!   * the BIF surface (`dreamvm-bif-erlang`, layer 6) -- the
//!     `dreamvm_dist:connect_node/1` BIF trap + the monitor auto-connect hook;
//!   * the native `net_kernel` host (`dreamvm-host-runtime`, layer 8) -- the
//!     `{connect, _, Node}` `'$gen_call'` it serves when the scripted-boot path
//!     gives it the registered `net_kernel` name.
//!
//! Both producers and the daemon serve-loop consumer (`dreamvm-cli`, layer 9)
//! depend on THIS crate (layer 5), so the queue lives here -- a shared lower
//! home that neither producer reaches through a new upward dep edge. The daemon
//! drains it once per serve-loop iteration, dials each peer via
//! `DreamNode::connect`, and answers any [`ConnectReq::reply`] callback.
//!
//! # Why a type-erased reply callback (not a `tokio::oneshot`)
//!
//! A `connect_node/1` request must report a `true`/`false` RESULT to its caller;
//! an auto-connect (the `net_adm:ping` leg) wants none. The result delivery
//! mechanism differs per producer -- the BIF trap awaits a `tokio::oneshot`, the
//! native host replies a `'$gen_call'` via the substrate -- so the producer
//! supplies a `FnOnce(bool)` closure that performs ITS reply. This keeps this
//! crate `tokio`-free (the deliberate layer-5 discipline -- see `dist_inbox`),
//! while letting each producer correlate the result however it must.

use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

/// A type-erased reply for a BEAM-triggered connect.
///
/// Invoked by the daemon serve loop once the dial resolves, with `true`
/// (connected, or already connected) or `false` (dial failed). The producer
/// builds the closure so the result reaches ITS caller: the BIF trap's
/// `tokio::oneshot` sender, or the native host's `'$gen_call'` reply.
pub type ConnectReply = Box<dyn FnOnce(bool) + Send>;

/// A pending BEAM-triggered connect request queued for the daemon's serve loop.
///
/// A `connect_node/1` request carries a [`ConnectReply`] the daemon invokes with
/// the dial outcome. An AUTO-connect request (the implicit connect a `gen:call`
/// to a remote registered name performs -- the `net_adm:ping` leg) wants no
/// reply (the monitor/send it rides reports the result), so `reply` is `None`.
pub struct ConnectReq {
    /// The peer node name to dial (`name@host`).
    pub node: String,
    /// The reply callback for `net_kernel:connect_node/1`, or `None` for an
    /// auto-connect (no synchronous caller waiting on the bool).
    pub reply: Option<ConnectReply>,
}

/// Pending connect requests, drained by the daemon serve loop.
///
/// Seeded lazily; only drained by the daemon. Mirrors the disconnect queue's
/// `OnceLock<Mutex<Vec>>` shape (`std`-only, no tokio).
fn connect_queue() -> &'static Mutex<Vec<ConnectReq>> {
    static QUEUE: OnceLock<Mutex<Vec<ConnectReq>>> = OnceLock::new();
    QUEUE.get_or_init(|| Mutex::new(Vec::new()))
}

/// Nodes with an auto-connect in flight (queued but not yet resolved by the
/// daemon).
///
/// Two jobs:
/// 1. Dedupe: a second reference to the same disconnected node does not enqueue
///    a redundant dial while one is already pending.
/// 2. `[noconnect]` buffering: while a node is in this set, an
///    `erlang:send/3 [noconnect]` to it buffers (queues a pending dist send)
///    instead of returning the atom `noconnect` -- OTP's "buffer onto a
///    connection being set up" semantics the `gen:call` path relies on. Cleared
///    by the daemon once the dial resolves.
fn pending_connect_nodes() -> &'static Mutex<HashSet<String>> {
    static SET: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    SET.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Push a connect request onto the queue for the daemon serve loop to drain.
///
/// No liveness gate here (that belongs at the producer's front door); the daemon
/// dials each entry and the dial fails gracefully if distribution is not up.
pub fn push_connect_req(req: ConnectReq) {
    if let Ok(mut q) = connect_queue().lock() {
        q.push(req);
    }
}

/// Drain all pending connect requests for the daemon serve loop to process.
///
/// Returns the drained requests; the daemon dials each via `DreamNode::connect`
/// and invokes any `reply` callback with the outcome.
pub fn drain_connect_reqs() -> Vec<ConnectReq> {
    if let Ok(mut q) = connect_queue().lock() {
        std::mem::take(&mut *q)
    } else {
        Vec::new()
    }
}

/// Mark an auto-connect to `node` pending. Returns `true` if it was newly
/// inserted (the caller should enqueue the dial), `false` if one is already in
/// flight (dedupe) or the lock is poisoned.
pub fn mark_connect_pending(node: &str) -> bool {
    if let Ok(mut pending) = pending_connect_nodes().lock() {
        pending.insert(node.to_owned())
    } else {
        false
    }
}

/// Whether an auto-connect to `node` is currently in flight (the node is in the
/// pending set). Drives `erlang:send/3 [noconnect]`'s buffer-vs-drop decision.
pub fn is_connect_pending(node: &str) -> bool {
    pending_connect_nodes()
        .lock()
        .map(|s| s.contains(node))
        .unwrap_or(false)
}

/// Clear `node` from the pending-auto-connect set (the daemon calls this once a
/// dial resolves, success or failure).
pub fn clear_connect_pending(node: &str) {
    if let Ok(mut pending) = pending_connect_nodes().lock() {
        pending.remove(node);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn push_then_drain_returns_request_and_invokes_reply() {
        let answered = Arc::new(AtomicBool::new(false));
        let a = Arc::clone(&answered);
        push_connect_req(ConnectReq {
            node: "drainme@host".to_owned(),
            reply: Some(Box::new(move |connected| {
                a.store(connected, Ordering::SeqCst)
            })),
        });

        let drained = drain_connect_reqs();
        let mine: Vec<_> = drained
            .into_iter()
            .filter(|r| r.node == "drainme@host")
            .collect();
        assert_eq!(mine.len(), 1, "the pushed request must drain exactly once");
        // A second drain is empty for our node (mem::take cleared it).
        assert!(
            !drain_connect_reqs()
                .iter()
                .any(|r| r.node == "drainme@host"),
            "drain must consume the queue"
        );

        let req = mine.into_iter().next().expect("one request");
        (req.reply.expect("reply present"))(true);
        assert!(
            answered.load(Ordering::SeqCst),
            "reply callback ran with true"
        );
    }

    #[test]
    fn mark_pending_dedupes_until_cleared() {
        // Use a unique node name so the global set is not polluted by siblings.
        let node = "dedupe_unique_node@host";
        clear_connect_pending(node);
        assert!(mark_connect_pending(node), "first mark is newly inserted");
        assert!(is_connect_pending(node), "node is now pending");
        assert!(
            !mark_connect_pending(node),
            "second mark while pending dedupes to false"
        );
        clear_connect_pending(node);
        assert!(
            !is_connect_pending(node),
            "cleared node is no longer pending"
        );
        assert!(
            mark_connect_pending(node),
            "after clear, a fresh mark inserts again"
        );
        clear_connect_pending(node);
    }
}
