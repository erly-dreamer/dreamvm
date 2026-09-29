//! BEAM-triggered outbound-connect queue, shared between the connect request
//! and response state.
//!
//! DREAM owns its distribution transport outside the BEAM `net_kernel`
//! gen_server, so a BEAM process that wants to dial a peer
//! (`net_kernel:connect_node/1`, the `gen:call` auto-connect leg) cannot reach
//! the node coordinator from where it runs. Two producers need to park a dial
//! here:
//!
//!   * the BIF surface (`dreamvm-bif-erlang`), for the
//!     `dreamvm_internal:connect_node/1` BIF trap plus the monitor auto-connect
//!     hook;
//!   * the native `net_kernel` host (`dreamvm-host-runtime`), for the
//!     `{connect, _, Node}` `'$gen_call'` it serves when the scripted-boot path
//!     gives it the registered `net_kernel` name.
//!
//! Both producers and the daemon serve-loop consumer (`dreamvm-cli`) depend on
//! this crate, so the queue lives here as a shared lower home that neither
//! producer reaches through a new upward dependency edge. The daemon drains it
//! once per serve-loop iteration, dials each peer via `DreamNode::connect`, and
//! answers any [`ConnectReq::reply`] callback.
//!
//! # Why a type-erased reply callback (not a `tokio::oneshot`)
//!
//! A `connect_node/1` request must report a `true`/`false` result to its
//! caller; an auto-connect (the `net_adm:ping` leg) wants none. The result
//! delivery mechanism differs per producer: the BIF trap awaits a
//! `tokio::oneshot`, the native host replies a `'$gen_call'` via the substrate.
//! The producer therefore supplies a `FnOnce(bool)` closure that performs its
//! reply. This keeps this crate free of a `tokio` dependency (see
//! [`crate::dist_inbox`] for the same discipline), while letting each producer
//! correlate the result however it must.

use erly_symbols::NodeName;
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// Hard cap on the number of BEAM-triggered connect requests that may sit
/// undrained in the queue at once.
///
/// This is a correctness bound, not a resource quota: it exists so that a
/// process spraying `net_kernel:connect_node/1` (or a storm of remote-name
/// references driving auto-connects) cannot grow the queue without limit while
/// the daemon serve loop is between drains. A real cluster never has anywhere
/// near this many distinct dials pending simultaneously (OTP nodes number in the
/// tens to hundreds), so a legitimate workload never touches the cap.
///
/// The over-cap policy is defined in [`ConnectState::push`]: a request that
/// arrives while the queue is full is dropped (reject-newest), and the drop is
/// safe for both request shapes. See that function's docs.
pub const CONNECT_QUEUE_CAP: usize = 1024;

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
/// the dial outcome. An auto-connect request (the implicit connect a `gen:call`
/// to a remote registered name performs, the `net_adm:ping` leg) wants no
/// reply (the monitor or send it rides reports the result), so `reply` is
/// `None`.
pub struct ConnectReq {
    /// The peer node name to dial (`name@host`).
    pub node: NodeName,
    /// The reply callback for `net_kernel:connect_node/1`, or `None` for an
    /// auto-connect (no synchronous caller waiting on the bool).
    pub reply: Option<ConnectReply>,
}

/// Per-VM outbound-connect request and response state.
///
/// A VM owns one shared `Arc<ConnectState>`. Scheduler-thread BIF producers,
/// native host tasks, and the daemon distribution driver all use that same
/// explicit handle. Keeping the queue, pending-node set, and drop counter in
/// one owner prevents one in-process VM from draining or resolving another
/// VM's requests.
pub struct ConnectState {
    queue: Mutex<Vec<ConnectReq>>,
    pending_nodes: Mutex<HashSet<NodeName>>,
    dropped: AtomicU64,
    prepared_auto_connects: AtomicUsize,
}

/// Storage rejection before a selected auto-connect becomes visible.
#[doc(hidden)]
#[derive(Debug)]
pub enum AutoConnectPreparationRejection {
    /// The bounded request queue has no unreserved seat.
    Capacity,
    /// Queue or pending-set storage could not be reserved.
    Allocation,
}

/// Private admission to the VM's existing auto-connect queue.
///
/// Queue and deduplication capacity are reserved without marking the node
/// pending. Dropping this admission rolls back the reservation; commit marks
/// and queues the node together without allocation. An already-pending node
/// needs no new seat and retains the existing dial's completion authority.
#[doc(hidden)]
pub struct PreparedAutoConnect {
    state: Arc<ConnectState>,
    node: Option<NodeName>,
    reserved: bool,
}

impl PreparedAutoConnect {
    /// Publish the admitted dial after the caller's terminal and watch exist.
    pub fn commit(mut self) {
        let node = self
            .node
            .take()
            .expect("one auto-connect admission commits once");
        let mut queue = self.state.queue();
        let mut pending = self.state.pending_nodes();
        if self.reserved {
            self.state
                .prepared_auto_connects
                .fetch_sub(1, Ordering::Relaxed);
            self.reserved = false;
            if pending.insert(node.clone()) {
                queue.push(ConnectReq { node, reply: None });
            }
        }
    }
}

impl Drop for PreparedAutoConnect {
    fn drop(&mut self) {
        if self.reserved {
            let _queue = self.state.queue();
            let _pending = self.state.pending_nodes();
            self.state
                .prepared_auto_connects
                .fetch_sub(1, Ordering::Relaxed);
        }
    }
}

impl Default for ConnectState {
    fn default() -> Self {
        Self::new()
    }
}

impl ConnectState {
    fn queue(&self) -> MutexGuard<'_, Vec<ConnectReq>> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn pending_nodes(&self) -> MutexGuard<'_, HashSet<NodeName>> {
        self.pending_nodes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Construct empty state for one VM.
    #[must_use]
    pub fn new() -> Self {
        Self {
            queue: Mutex::new(Vec::new()),
            pending_nodes: Mutex::new(HashSet::new()),
            dropped: AtomicU64::new(0),
            prepared_auto_connects: AtomicUsize::new(0),
        }
    }

    /// Reserve one selected auto-connect without publishing a request or mark.
    ///
    /// # Errors
    ///
    /// Rejects a full queue or storage refusal before either owner changes.
    pub fn prepare_auto_connect(
        self: &Arc<Self>,
        node: NodeName,
    ) -> Result<PreparedAutoConnect, AutoConnectPreparationRejection> {
        let mut queue = self.queue();
        let mut pending = self.pending_nodes();
        let reserved = !pending.contains(&node);
        if reserved {
            let prepared = self.prepared_auto_connects.load(Ordering::Relaxed);
            if queue.len() + prepared >= CONNECT_QUEUE_CAP {
                return Err(AutoConnectPreparationRejection::Capacity);
            }
            queue
                .try_reserve(prepared + 1)
                .map_err(|_| AutoConnectPreparationRejection::Allocation)?;
            pending
                .try_reserve(prepared + 1)
                .map_err(|_| AutoConnectPreparationRejection::Allocation)?;
            self.prepared_auto_connects.fetch_add(1, Ordering::Relaxed);
        }
        Ok(PreparedAutoConnect {
            state: Arc::clone(self),
            node: Some(node),
            reserved,
        })
    }

    /// Push a connect request onto the queue for the daemon serve loop to drain.
    ///
    /// No liveness gate here (that belongs at the producer's front door); the daemon
    /// dials each entry and the dial fails gracefully if distribution is not up.
    ///
    /// # Over-cap policy
    ///
    /// The queue is capped at [`CONNECT_QUEUE_CAP`]. When a request arrives while
    /// the queue is already at the cap it is dropped (reject-newest) and
    /// the state's dropped counter is bumped. Reject-newest is chosen because both
    /// request shapes degrade gracefully when dropped (no hang, no wire
    /// corruption):
    ///
    /// - A `connect_node/1` request (`reply: Some(_)`) owns the `tokio::oneshot`
    ///   sender inside its reply closure. Dropping the `ConnectReq` drops that
    ///   closure, which drops the sender, which closes the caller's receiver, so
    ///   the BIF trap's `rx.await.unwrap_or(false)` then resolves the call to
    ///   `false`. The caller gets a definitive "could not connect" under overload
    ///   rather than blocking forever. The reply is deliberately not invoked
    ///   inline: it must run on the daemon serve-loop thread, not on this
    ///   producer thread.
    /// - An auto-connect (`reply: None`) is best-effort. Dropping it means no
    ///   dial right now, but the caller has already marked the node pending
    ///   ([`ConnectState::mark_pending`]); left as-is the dedup set would wedge
    ///   (the daemon never drains it, so it is never cleared, so a future
    ///   reference never re-queues). A dropped auto-connect therefore clears its
    ///   pending mark here, letting the next reference re-trigger the dial once
    ///   the queue drains.
    ///
    /// The producer thread never blocks and the reply is never called
    /// cross-thread, so this cannot deadlock regardless of whether the caller
    /// runs under the multi-thread daemon or the synchronous no-runtime path.
    pub fn push(&self, req: ConnectReq) {
        let mut q = self.queue();
        let prepared = self.prepared_auto_connects.load(Ordering::Relaxed);
        if q.len() + prepared >= CONNECT_QUEUE_CAP || q.try_reserve(prepared + 1).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            // Drop `req` (below). For an auto-connect, clear the pending mark so
            // the dedup set does not wedge; a reply-bearing request needs no
            // cleanup -- dropping its closure closes the caller's oneshot.
            if req.reply.is_none() {
                drop(q); // release the queue lock before taking the pending lock
                self.clear_pending(&req.node);
            }
            return;
        }
        q.push(req);
    }

    /// The number of connect requests dropped because the queue was at
    /// [`CONNECT_QUEUE_CAP`]. Monotonic; a non-zero value means the resilience bound
    /// tripped at least once.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// The current number of undrained connect requests. Always `<= CONNECT_QUEUE_CAP`.
    pub fn depth(&self) -> usize {
        self.queue().len()
    }

    /// Drain all pending connect requests for the daemon serve loop to process.
    ///
    /// Returns the drained requests; the daemon dials each via `DreamNode::connect`
    /// and invokes any `reply` callback with the outcome.
    pub fn drain(&self) -> Vec<ConnectReq> {
        let mut queue = self.queue();
        let mut replacement = Vec::new();
        let prepared = self.prepared_auto_connects.load(Ordering::Relaxed);
        if replacement.try_reserve(prepared).is_err() {
            return Vec::new();
        }
        std::mem::replace(&mut *queue, replacement)
    }

    /// Mark an auto-connect to `node` pending. Returns `true` if it was newly
    /// inserted (the caller should enqueue the dial), `false` if one is already in
    /// flight (dedupe).
    pub fn mark_pending(&self, node: &NodeName) -> bool {
        let mut pending = self.pending_nodes();
        let prepared = self.prepared_auto_connects.load(Ordering::Relaxed);
        if pending.try_reserve(prepared + 1).is_err() {
            return false;
        }
        pending.insert(node.clone())
    }

    /// Whether an auto-connect to `node` is currently in flight (the node is in the
    /// pending set). Drives `erlang:send/3 [noconnect]`'s buffer-vs-drop decision.
    pub fn is_pending(&self, node: &NodeName) -> bool {
        self.pending_nodes().contains(node)
    }

    /// Clear `node` from the pending-auto-connect set (the daemon calls this once a
    /// dial resolves, success or failure).
    pub fn clear_pending(&self, node: &NodeName) {
        self.pending_nodes().remove(node);
    }

    /// Retire every request and deduplication mark owned by one distribution
    /// incarnation.
    ///
    /// The distribution owner calls this only after it has stopped accepting
    /// new ingress. Reply-bearing requests complete with `false`; auto-connect
    /// requests have no reply. The monotonic overload counter is deliberately
    /// retained across restarts.
    pub fn reset_distribution_incarnation(&self) -> usize {
        let requests = self.drain();
        let count = requests.len();
        self.pending_nodes().clear();
        for request in requests {
            if let Some(reply) = request.reply {
                reply(false);
            }
        }
        count
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;

    fn node_name(name: &str) -> NodeName {
        NodeName::parse(name).unwrap()
    }

    #[test]
    fn prepared_auto_connect_is_private_and_drop_restores_admission() {
        let state = Arc::new(ConnectState::new());
        let peer = node_name("prepared@host");
        let admission = state
            .prepare_auto_connect(peer.clone())
            .expect("reserve dial");
        assert_eq!(state.depth(), 0);
        assert!(!state.is_pending(&peer));
        drop(admission);
        assert_eq!(state.prepared_auto_connects.load(Ordering::Relaxed), 0);
        state
            .prepare_auto_connect(peer.clone())
            .expect("reserve again")
            .commit();
        assert_eq!(state.depth(), 1);
        assert!(state.is_pending(&peer));
    }

    #[test]
    fn prepared_auto_connect_survives_drain_and_competing_deduplication() {
        let state = Arc::new(ConnectState::new());
        let first = node_name("first@host");
        let second = node_name("second@host");
        state.push(ConnectReq {
            node: first.clone(),
            reply: None,
        });
        let admission = state
            .prepare_auto_connect(second.clone())
            .expect("reserve second dial");
        assert_eq!(state.drain()[0].node, first);
        assert!(
            state.queue().capacity() >= 1,
            "drain preserves the reserved seat"
        );
        admission.commit();
        assert_eq!(state.drain()[0].node, second);
        let admission = state
            .prepare_auto_connect(first.clone())
            .expect("reserve first dial");
        assert!(state.mark_pending(&first));
        admission.commit();
        assert_eq!(
            state.depth(),
            0,
            "a competing producer retains the one existing dial"
        );
        assert_eq!(state.prepared_auto_connects.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn independent_states_can_queue_the_same_peer_without_cross_drain() {
        let a = ConnectState::new();
        let b = ConnectState::new();
        let peer = node_name("same-peer@host");

        assert!(a.mark_pending(&peer));
        assert!(b.mark_pending(&peer));
        a.push(ConnectReq {
            node: peer.clone(),
            reply: None,
        });
        b.push(ConnectReq {
            node: peer.clone(),
            reply: None,
        });

        let drained_a = a.drain();
        assert_eq!(drained_a.len(), 1);
        assert_eq!(drained_a[0].node, peer);
        assert_eq!(a.depth(), 0);
        assert_eq!(b.depth(), 1, "draining A must not consume B's request");
        assert!(b.is_pending(&peer), "A's drain must not resolve B's peer");
    }

    #[test]
    fn only_the_drained_state_fires_its_reply() {
        let a = ConnectState::new();
        let b = ConnectState::new();
        let fired_a = Arc::new(AtomicBool::new(false));
        let fired_b = Arc::new(AtomicBool::new(false));

        for (state, fired) in [(&a, &fired_a), (&b, &fired_b)] {
            let fired = Arc::clone(fired);
            state.push(ConnectReq {
                node: node_name("same-peer@host"),
                reply: Some(Box::new(move |_| fired.store(true, Ordering::SeqCst))),
            });
        }

        let req = a.drain().pop().expect("A request");
        (req.reply.expect("A reply"))(true);
        assert!(fired_a.load(Ordering::SeqCst));
        assert!(!fired_b.load(Ordering::SeqCst));
        assert_eq!(b.depth(), 1);
    }

    #[test]
    fn distribution_reset_fails_pending_replies_and_clears_deduplication() {
        let state = ConnectState::new();
        let peer = node_name("old-peer@host");
        let replied = Arc::new(AtomicBool::new(false));
        let replied_clone = Arc::clone(&replied);

        assert!(state.mark_pending(&peer));
        state.push(ConnectReq {
            node: peer.clone(),
            reply: Some(Box::new(move |connected| {
                assert!(!connected);
                replied_clone.store(true, Ordering::SeqCst);
            })),
        });

        assert_eq!(state.reset_distribution_incarnation(), 1);
        assert!(replied.load(Ordering::SeqCst));
        assert_eq!(state.depth(), 0);
        assert!(!state.is_pending(&peer));
        assert!(
            state.mark_pending(&peer),
            "a later incarnation may dial again"
        );
    }

    #[test]
    fn push_then_drain_returns_request_and_invokes_reply() {
        let state = ConnectState::new();
        let answered = Arc::new(AtomicBool::new(false));
        let a = Arc::clone(&answered);
        state.push(ConnectReq {
            node: node_name("drainme@host"),
            reply: Some(Box::new(move |connected| {
                a.store(connected, Ordering::SeqCst)
            })),
        });

        let drained = state.drain();
        let mine: Vec<_> = drained
            .into_iter()
            .filter(|r| r.node.as_str() == "drainme@host")
            .collect();
        assert_eq!(mine.len(), 1, "the pushed request must drain exactly once");
        // A second drain is empty for our node (mem::take cleared it).
        assert!(
            !state
                .drain()
                .iter()
                .any(|r| r.node.as_str() == "drainme@host"),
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
        let state = ConnectState::new();
        let node = node_name("dedupe_unique_node@host");
        assert!(state.mark_pending(&node), "first mark is newly inserted");
        assert!(state.is_pending(&node), "node is now pending");
        assert!(
            !state.mark_pending(&node),
            "second mark while pending dedupes to false"
        );
        state.clear_pending(&node);
        assert!(
            !state.is_pending(&node),
            "cleared node is no longer pending"
        );
        assert!(
            state.mark_pending(&node),
            "after clear, a fresh mark inserts again"
        );
        state.clear_pending(&node);
    }

    #[test]
    fn poisoned_container_locks_do_not_disable_connect_state() {
        let state = Arc::new(ConnectState::new());

        let queue_owner = Arc::clone(&state);
        assert!(std::thread::spawn(move || {
            let _queue = queue_owner.queue.lock().expect("queue lock");
            panic!("poison queue lock");
        })
        .join()
        .is_err());

        state.push(ConnectReq {
            node: node_name("queue-recovery@host"),
            reply: None,
        });
        assert_eq!(state.depth(), 1);
        assert_eq!(
            state.drain().pop().expect("recovered queued request").node,
            node_name("queue-recovery@host")
        );

        let pending_owner = Arc::clone(&state);
        assert!(std::thread::spawn(move || {
            let _pending = pending_owner
                .pending_nodes
                .lock()
                .expect("pending-node lock");
            panic!("poison pending-node lock");
        })
        .join()
        .is_err());

        let peer = node_name("pending-recovery@host");
        assert!(state.mark_pending(&peer));
        assert!(state.is_pending(&peer));
        state.clear_pending(&peer);
        assert!(!state.is_pending(&peer));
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
        let state = ConnectState::new();

        const OVERFLOW: usize = 256;
        let released = Arc::new(AtomicUsize::new(0));
        let dropped_before = state.dropped();

        for i in 0..(CONNECT_QUEUE_CAP + OVERFLOW) {
            let guard = DropCounter(Arc::clone(&released));
            state.push(ConnectReq {
                node: node_name(&format!("flood-{i}@host")),
                // The closure captures `guard`; dropping the closure drops it.
                reply: Some(Box::new(move |_connected| {
                    let _keep = &guard;
                })),
            });
        }

        // The bound: the queue never exceeds the cap, no matter how much we push.
        assert!(
            state.depth() <= CONNECT_QUEUE_CAP,
            "queue depth {} must not exceed cap {CONNECT_QUEUE_CAP}",
            state.depth()
        );
        // Serialized + no daemon draining, so the counts are exact.
        assert_eq!(
            state.depth(),
            CONNECT_QUEUE_CAP,
            "queue fills exactly to the cap"
        );
        assert_eq!(
            state.dropped() - dropped_before,
            OVERFLOW as u64,
            "every over-cap push is counted as a drop"
        );
        assert_eq!(
            released.load(Ordering::SeqCst),
            OVERFLOW,
            "each rejected request released its reply closure"
        );

        // Draining releases the retained CAP requests' reply closures too.
        let drained = state.drain();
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
        let state = ConnectState::new();

        // Fill the queue to the cap with reply-bearing fillers.
        for i in 0..CONNECT_QUEUE_CAP {
            state.push(ConnectReq {
                node: node_name(&format!("filler-{i}@host")),
                reply: Some(Box::new(|_| {})),
            });
        }

        // Mirror `enqueue_auto_connect`: mark pending, then enqueue a reply-less
        // request. It is rejected (queue full) and must clear its own mark.
        let node = node_name("auto_drop_unique@host");
        assert!(
            state.mark_pending(&node),
            "auto-connect marks the node pending"
        );
        state.push(ConnectReq {
            node: node.clone(),
            reply: None,
        });
        assert!(
            !state.is_pending(&node),
            "a dropped auto-connect must clear its pending mark so it can re-trigger"
        );

        let _ = state.drain();
        state.clear_pending(&node);
    }
}
