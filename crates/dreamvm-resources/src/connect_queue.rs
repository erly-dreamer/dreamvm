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
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

/// Hard cap on the number of BEAM-triggered connect requests that may sit
/// undrained in the queue at once (resilience bound, item #203).
///
/// This is a *correctness bound*, not a resource quota: it exists so that a
/// process spraying `net_kernel:connect_node/1` (or a storm of remote-name
/// references driving auto-connects) cannot grow the queue without limit while
/// the daemon serve loop is between drains. A real cluster never has anywhere
/// near this many distinct dials pending simultaneously -- OTP nodes number in
/// the tens-to-hundreds -- so a legitimate workload never touches the cap.
///
/// The over-cap policy is defined in [`push_connect_req`]: a request that
/// arrives while the queue is full is DROPPED (reject-newest), and the drop is
/// safe for both request shapes -- see that function's docs.
pub const CONNECT_QUEUE_CAP: usize = 1024;

/// Count of connect requests dropped because the queue was at [`CONNECT_QUEUE_CAP`].
///
/// Process-global, monotonic, `Relaxed` -- the same advisory-counter shape as
/// [`crate::socket_io_accounting`]. A non-zero value means the connect queue hit
/// its resilience bound at least once; observability / tests read it via
/// [`connect_queue_dropped`].
static CONNECT_QUEUE_DROPPED: AtomicU64 = AtomicU64::new(0);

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
///
/// # Over-cap policy (resilience bound, item #203)
///
/// The queue is capped at [`CONNECT_QUEUE_CAP`]. When a request arrives while
/// the queue is already at the cap it is DROPPED (reject-newest) and
/// [`CONNECT_QUEUE_DROPPED`] is bumped. Reject-newest is chosen because both
/// request shapes degrade gracefully when dropped -- no hang, no wire
/// corruption:
///
/// - A `connect_node/1` request (`reply: Some(_)`) owns the `tokio::oneshot`
///   sender inside its reply closure. Dropping the `ConnectReq` drops that
///   closure, which drops the sender, which closes the caller's receiver -- the
///   BIF trap's `rx.await.unwrap_or(false)` then resolves the call to `false`.
///   The caller gets a definitive "could not connect" under overload rather
///   than blocking forever. We deliberately do NOT invoke the reply inline: it
///   must run on the daemon serve-loop thread, not on this producer thread.
/// - An auto-connect (`reply: None`) is best-effort. Dropping it means no dial
///   right now, but the caller has already marked the node pending
///   ([`mark_connect_pending`]); left as-is the dedup set would wedge (the
///   daemon never drains it, so it is never cleared, so a future reference
///   never re-queues). So a dropped auto-connect clears its pending mark here,
///   letting the next reference re-trigger the dial once the queue drains.
///
/// The producer thread never blocks and the reply is never called cross-thread,
/// so this cannot deadlock regardless of whether the caller runs under the
/// multi-thread daemon or the synchronous no-runtime path.
pub fn push_connect_req(req: ConnectReq) {
    if let Ok(mut q) = connect_queue().lock() {
        if q.len() >= CONNECT_QUEUE_CAP {
            CONNECT_QUEUE_DROPPED.fetch_add(1, Ordering::Relaxed);
            // Drop `req` (below). For an auto-connect, clear the pending mark so
            // the dedup set does not wedge; a reply-bearing request needs no
            // cleanup -- dropping its closure closes the caller's oneshot.
            if req.reply.is_none() {
                drop(q); // release the queue lock before taking the pending lock
                clear_connect_pending(&req.node);
            }
            return;
        }
        q.push(req);
    }
}

/// The number of connect requests dropped because the queue was at
/// [`CONNECT_QUEUE_CAP`]. Monotonic; a non-zero value means the resilience bound
/// tripped at least once.
pub fn connect_queue_dropped() -> u64 {
    CONNECT_QUEUE_DROPPED.load(Ordering::Relaxed)
}

/// The current number of undrained connect requests. Always `<= CONNECT_QUEUE_CAP`.
pub fn connect_queue_depth() -> usize {
    connect_queue().lock().map(|q| q.len()).unwrap_or(0)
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
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    /// Serializes the tests that mutate the process-global connect queue in
    /// bulk. The queue is a `OnceLock<Mutex<Vec>>` shared by every test thread
    /// in this process, so a flood test asserting an exact depth/drop count
    /// would race a concurrent drain. Tests that push or drain many entries lock
    /// this first; the poisoned guard is recovered because a panicking sibling
    /// must not wedge the rest.
    static TEST_SERIAL: Mutex<()> = Mutex::new(());

    #[test]
    fn push_then_drain_returns_request_and_invokes_reply() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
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

    /// A reply closure captures this guard; its `Drop` counts how many reply
    /// closures were released. Because the flood test never *invokes* a reply,
    /// every drop here is a "released without being called" -- exactly what a
    /// reject-newest drop of a `connect_node/1` request does (closing the
    /// caller's oneshot so the trap resolves `false`).
    struct DropCounter(Arc<AtomicUsize>);
    impl Drop for DropCounter {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// The cap holds under a flood: pushing past [`CONNECT_QUEUE_CAP`] never
    /// grows the queue beyond the cap, the overflow is counted, and every
    /// rejected request's reply closure is released (never leaked, never
    /// invoked). The test completing at all is the no-deadlock proof.
    #[test]
    fn queue_bound_holds_under_flood_and_counts_drops() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        // Start from a known-empty queue.
        let _ = drain_connect_reqs();

        const OVERFLOW: usize = 256;
        let released = Arc::new(AtomicUsize::new(0));
        let dropped_before = connect_queue_dropped();

        for i in 0..(CONNECT_QUEUE_CAP + OVERFLOW) {
            let guard = DropCounter(Arc::clone(&released));
            push_connect_req(ConnectReq {
                node: format!("flood-{i}@host"),
                // The closure captures `guard`; dropping the closure drops it.
                reply: Some(Box::new(move |_connected| {
                    let _keep = &guard;
                })),
            });
        }

        // The bound: the queue never exceeds the cap, no matter how much we push.
        assert!(
            connect_queue_depth() <= CONNECT_QUEUE_CAP,
            "queue depth {} must not exceed cap {CONNECT_QUEUE_CAP}",
            connect_queue_depth()
        );
        // Serialized + no daemon draining, so the counts are exact.
        assert_eq!(
            connect_queue_depth(),
            CONNECT_QUEUE_CAP,
            "queue fills exactly to the cap"
        );
        assert_eq!(
            connect_queue_dropped() - dropped_before,
            OVERFLOW as u64,
            "every over-cap push is counted as a drop"
        );
        assert_eq!(
            released.load(Ordering::SeqCst),
            OVERFLOW,
            "each rejected request released its reply closure"
        );

        // Draining releases the retained CAP requests' reply closures too.
        let drained = drain_connect_reqs();
        assert_eq!(
            drained.len(),
            CONNECT_QUEUE_CAP,
            "drain returns exactly the cap"
        );
        drop(drained);
        assert_eq!(
            released.load(Ordering::SeqCst),
            CONNECT_QUEUE_CAP + OVERFLOW,
            "all reply closures released after drain"
        );
    }

    /// A dropped AUTO-connect (reply-less) request clears its pending mark, so
    /// the dedup set does not wedge -- a later reference can re-trigger the dial.
    #[test]
    fn dropped_auto_connect_clears_pending_mark() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _ = drain_connect_reqs();

        // Fill the queue to the cap with reply-bearing fillers.
        for i in 0..CONNECT_QUEUE_CAP {
            push_connect_req(ConnectReq {
                node: format!("filler-{i}@host"),
                reply: Some(Box::new(|_| {})),
            });
        }

        // Mirror `enqueue_auto_connect`: mark pending, then enqueue a reply-less
        // request. It is rejected (queue full) and must clear its own mark.
        let node = "auto_drop_unique@host";
        clear_connect_pending(node);
        assert!(
            mark_connect_pending(node),
            "auto-connect marks the node pending"
        );
        push_connect_req(ConnectReq {
            node: node.to_owned(),
            reply: None,
        });
        assert!(
            !is_connect_pending(node),
            "a dropped auto-connect must clear its pending mark so it can re-trigger"
        );

        let _ = drain_connect_reqs();
        clear_connect_pending(node);
    }
}
