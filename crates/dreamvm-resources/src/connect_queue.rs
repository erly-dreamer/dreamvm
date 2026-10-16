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

use dreamvm_term::{PreparedVmNodeEntry, VmIdentityDomain, VmNodePendingConnect};
use erly_symbols::NodeName;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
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
    pending: Option<Arc<PendingConnectGuard>>,
}

impl ConnectReq {
    /// Construct a request. Admission attaches its pending-node lifetime.
    pub fn new(node: NodeName, reply: Option<ConnectReply>) -> Self {
        Self {
            node,
            reply,
            pending: None,
        }
    }

    /// Release this dial's pending lifetime before publishing its result.
    pub fn complete_pending(&mut self) {
        drop(self.pending.take());
    }
}

type PendingIndex = Mutex<HashMap<NodeName, Weak<PendingConnectGuard>>>;

// This weak index routes duplicate work. The directory lease owns membership.
struct PendingConnectGuard {
    node: NodeName,
    index: Arc<PendingIndex>,
    _lease: VmNodePendingConnect,
}

impl Drop for PendingConnectGuard {
    fn drop(&mut self) {
        let mut index = self.index.lock().unwrap_or_else(PoisonError::into_inner);
        if index
            .get(&self.node)
            .is_some_and(|weak| std::ptr::eq(weak.as_ptr(), self))
        {
            index.remove(&self.node);
        }
    }
}

/// Per-VM outbound-connect request and response state.
///
/// A VM owns one shared `Arc<ConnectState>`. Scheduler-thread BIF producers,
/// native host tasks, and the daemon distribution driver all use that same
/// explicit handle. Keeping the queue, work deduplication, and drop counter in
/// one owner prevents one in-process VM from draining or resolving another
/// VM's requests.
pub struct ConnectState {
    queue: Mutex<Vec<ConnectReq>>,
    pending_nodes: Arc<PendingIndex>,
    identity_domain: VmIdentityDomain,
    dropped: AtomicU64,
    prepared_auto_connects: AtomicUsize,
}

/// Storage rejection before a selected auto-connect becomes visible.
#[doc(hidden)]
#[derive(Debug)]
pub enum AutoConnectPreparationRejection {
    /// The bounded request queue has no unreserved seat.
    Capacity,
    /// Queue, work index, or node-entry storage could not be reserved.
    Allocation,
}

/// Private admission to the VM's existing auto-connect queue.
///
/// Queue and deduplication capacity are reserved without marking the node
/// pending. Dropping this admission rolls back the reservation; commit publishes
/// the directory lease and queues the node together without growing storage.
/// Commit deduplicates against work still live at that point. Reserving even
/// when work currently exists lets commit requeue after a competing completion.
#[doc(hidden)]
pub struct PreparedAutoConnect {
    state: Arc<ConnectState>,
    node: Option<NodeName>,
    reserved: bool,
    entry: Option<PreparedVmNodeEntry>,
}

impl PreparedAutoConnect {
    /// Publish the admitted dial after the caller's terminal and watch exist.
    ///
    /// # Panics
    ///
    /// Panics if the admission has lost its node or prepared directory entry,
    /// violating its single-consumption ownership invariant.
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
            if !ConnectState::has_work(&pending, &node) {
                let guard = self.state.pending_guard(
                    node.clone(),
                    self.entry
                        .take()
                        .expect("reserved node admission")
                        .commit_pending(),
                );
                pending.insert(node.clone(), Arc::downgrade(&guard));
                queue.push(ConnectReq {
                    node,
                    reply: None,
                    pending: Some(guard),
                });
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

#[cfg(test)]
impl Default for ConnectState {
    fn default() -> Self {
        Self::new()
    }
}

impl ConnectState {
    fn queue(&self) -> MutexGuard<'_, Vec<ConnectReq>> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn pending_nodes(&self) -> MutexGuard<'_, HashMap<NodeName, Weak<PendingConnectGuard>>> {
        self.pending_nodes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Construct empty state over a throwaway VM identity, for tests.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn new() -> Self {
        Self::with_identity(VmIdentityDomain::new())
    }

    /// Construct a queue bound to the VM's canonical node-entry directory.
    #[doc(hidden)]
    #[must_use]
    pub fn with_identity(identity_domain: VmIdentityDomain) -> Self {
        Self {
            queue: Mutex::new(Vec::new()),
            pending_nodes: Arc::new(Mutex::new(HashMap::new())),
            identity_domain,
            dropped: AtomicU64::new(0),
            prepared_auto_connects: AtomicUsize::new(0),
        }
    }

    fn has_work(index: &HashMap<NodeName, Weak<PendingConnectGuard>>, node: &NodeName) -> bool {
        index.get(node).is_some_and(|weak| weak.strong_count() != 0)
    }

    fn pending_guard(
        &self,
        node: NodeName,
        lease: VmNodePendingConnect,
    ) -> Arc<PendingConnectGuard> {
        Arc::new(PendingConnectGuard {
            node,
            index: Arc::clone(&self.pending_nodes),
            _lease: lease,
        })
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
        let entry = self
            .identity_domain
            .prepare_node_entry(node.as_atom().clone())
            .map_err(|_| AutoConnectPreparationRejection::Allocation)?;
        self.prepared_auto_connects.fetch_add(1, Ordering::Relaxed);
        Ok(PreparedAutoConnect {
            state: Arc::clone(self),
            node: Some(node),
            reserved: true,
            entry: Some(entry),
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
    /// - An auto-connect (`reply: None`) is best-effort. Rejection publishes
    ///   no pending lease, so a later reference can retry admission.
    ///
    /// Rejection drops the reply closure after releasing container locks.
    pub fn push(&self, mut req: ConnectReq) {
        req.complete_pending();
        let mut queue = self.queue();
        let mut pending = self.pending_nodes();
        let prepared = self.prepared_auto_connects.load(Ordering::Relaxed);
        if req.reply.is_none() && Self::has_work(&pending, &req.node) {
            drop(pending);
            drop(queue);
            return;
        }
        let entry = if queue.len() + prepared < CONNECT_QUEUE_CAP
            && queue.try_reserve(prepared + 1).is_ok()
            && pending.try_reserve(prepared + 1).is_ok()
        {
            self.identity_domain
                .prepare_node_entry(req.node.as_atom().clone())
                .ok()
        } else {
            None
        };
        let Some(entry) = entry else {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            drop(pending);
            drop(queue);
            return;
        };
        let guard = self.pending_guard(req.node.clone(), entry.commit_pending());
        pending.insert(req.node.clone(), Arc::downgrade(&guard));
        req.pending = Some(guard);
        queue.push(req);
    }

    /// The number of connect requests refused by the queue bound or storage.
    /// Monotonic; a non-zero value means admission failed at least once.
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

    /// Whether any admitted dial to `node` retains a pending directory entry.
    ///
    /// Drives `erlang:send/3 [noconnect]`'s buffer-vs-drop decision.
    pub fn is_pending(&self, node: &NodeName) -> bool {
        self.identity_domain.node_connection_pending(node.as_atom())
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
        for mut request in requests {
            request.complete_pending();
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

    fn node_name(name: &str) -> NodeName {
        NodeName::parse(name).unwrap()
    }

    #[test]
    fn prepared_auto_connect_is_private_and_drop_restores_admission() {
        let state = Arc::new(ConnectState::new());
        let peer = node_name("prepared@host");
        let admission = state.prepare_auto_connect(peer.clone()).unwrap();
        assert_eq!(state.depth(), 0);
        assert!(!state.is_pending(&peer));
        let known = state.identity_domain.snapshot_node_entries(|_| {}).unwrap();
        assert_eq!(known.len(), 1, "a reserved peer is not published");
        assert_eq!(
            known[0].node,
            *state.identity_domain.wire_identity().node().as_atom()
        );
        assert!(known[0].connected.is_none());
        drop(admission);
        assert_eq!(state.prepared_auto_connects.load(Ordering::Relaxed), 0);
        state.prepare_auto_connect(peer.clone()).unwrap().commit();
        assert_eq!(state.depth(), 1);
        assert!(state.is_pending(&peer));
    }

    #[test]
    fn prepared_auto_connect_survives_drain_and_competing_deduplication() {
        let state = Arc::new(ConnectState::new());
        let first = node_name("first@host");
        let second = node_name("second@host");
        state.push(ConnectReq::new(first.clone(), None));
        let admission = state.prepare_auto_connect(second.clone()).unwrap();
        assert_eq!(state.drain()[0].node, first);
        assert!(
            state.queue().capacity() >= 1,
            "drain preserves reserved seat"
        );
        admission.commit();
        assert_eq!(state.drain()[0].node, second);
        let admission = state.prepare_auto_connect(first.clone()).unwrap();
        state.push(ConnectReq::new(first.clone(), None));
        admission.commit();
        assert_eq!(state.depth(), 1, "competing producer retains one dial");
        assert_eq!(state.prepared_auto_connects.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn prepared_duplicate_requeues_when_previous_work_finishes_before_commit() {
        let state = Arc::new(ConnectState::new());
        let peer = node_name("completed-before-commit@host");
        state.push(ConnectReq::new(peer.clone(), None));
        let old = state.drain();
        let admission = state.prepare_auto_connect(peer.clone()).unwrap();
        drop(old);
        assert!(!state.is_pending(&peer));
        admission.commit();
        assert_eq!(state.depth(), 1);
        assert!(state.is_pending(&peer));
    }

    #[test]
    fn independent_states_can_queue_the_same_peer_without_cross_drain() {
        let a = ConnectState::new();
        let b = ConnectState::new();
        let peer = node_name("same-peer@host");
        a.push(ConnectReq::new(peer.clone(), None));
        b.push(ConnectReq::new(peer.clone(), None));
        let drained_a = a.drain();
        assert_eq!(drained_a.len(), 1);
        assert_eq!(b.depth(), 1);
        drop(drained_a);
        assert!(!a.is_pending(&peer));
        assert!(b.is_pending(&peer));
    }

    #[test]
    fn only_the_drained_state_fires_its_reply() {
        let a = ConnectState::new();
        let b = ConnectState::new();
        let fired_a = Arc::new(AtomicBool::new(false));
        let fired_b = Arc::new(AtomicBool::new(false));
        for (state, fired) in [(&a, &fired_a), (&b, &fired_b)] {
            let fired = Arc::clone(fired);
            state.push(ConnectReq::new(
                node_name("same-peer@host"),
                Some(Box::new(move |_| fired.store(true, Ordering::SeqCst))),
            ));
        }
        let mut req = a.drain().pop().unwrap();
        req.complete_pending();
        (req.reply.unwrap())(true);
        assert!(fired_a.load(Ordering::SeqCst));
        assert!(!fired_b.load(Ordering::SeqCst));
        assert_eq!(b.depth(), 1);
        assert!(a.drain().is_empty());
    }

    #[test]
    fn distribution_reset_releases_queued_requests_before_reply() {
        let state = Arc::new(ConnectState::new());
        let peer = node_name("old-peer@host");
        let replied = Arc::new(AtomicBool::new(false));
        let reply_state = Arc::clone(&state);
        let reply_peer = peer.clone();
        let reply_flag = Arc::clone(&replied);
        state.push(ConnectReq::new(
            peer.clone(),
            Some(Box::new(move |connected| {
                assert!(!connected);
                assert!(!reply_state.is_pending(&reply_peer));
                reply_flag.store(true, Ordering::SeqCst);
            })),
        ));
        assert_eq!(state.reset_distribution_incarnation(), 1);
        assert!(replied.load(Ordering::SeqCst));
        state.prepare_auto_connect(peer.clone()).unwrap().commit();
        assert!(state.is_pending(&peer));
    }

    #[test]
    fn old_inflight_completion_cannot_remove_reissued_work() {
        let state = Arc::new(ConnectState::new());
        let peer = node_name("reissued@host");
        state.prepare_auto_connect(peer.clone()).unwrap().commit();
        let old = state.drain();
        assert_eq!(state.reset_distribution_incarnation(), 0);
        state.prepare_auto_connect(peer.clone()).unwrap().commit();
        drop(old);
        assert!(state.is_pending(&peer));
        state.prepare_auto_connect(peer.clone()).unwrap().commit();
        assert_eq!(
            state.depth(),
            1,
            "old completion cannot clear new weak index"
        );
        drop(state.drain());
        assert!(!state.is_pending(&peer));
    }

    #[test]
    fn drained_dial_cancellation_releases_membership_without_retaining_vm_state() {
        let domain = VmIdentityDomain::new();
        domain.set_node_table_gc_delay(Some(0));
        let state = ConnectState::with_identity(domain.clone());
        let peer = node_name("cancelled@host");
        state.push(ConnectReq::new(peer.clone(), None));
        let drained = state.drain();
        drop(state);
        assert!(domain.node_connection_pending(peer.as_atom()));
        let local_node = domain.wire_identity().node().as_atom().clone();
        let known = domain.snapshot_node_entries(|_| {}).unwrap();
        assert_eq!(known.len(), 2);
        assert!(known.iter().any(|entry| entry.node == local_node));
        assert!(known.iter().any(|entry| entry.node == *peer.as_atom()));
        assert!(known.iter().all(|entry| entry.connected.is_none()));
        drop(drained);
        assert!(!domain.node_connection_pending(peer.as_atom()));
        let remaining = domain.snapshot_node_entries(|_| {}).unwrap();
        assert_eq!(
            remaining.len(),
            1,
            "only canonical local membership remains"
        );
        assert_eq!(remaining[0].node, local_node);
        assert!(remaining[0].connected.is_none());
    }

    #[test]
    fn poisoned_container_locks_do_not_disable_connect_state() {
        let state = Arc::new(ConnectState::new());
        for poison_queue in [true, false] {
            let owner = Arc::clone(&state);
            assert!(
                std::thread::spawn(move || {
                    if poison_queue {
                        let _guard = owner.queue.lock().unwrap();
                        panic!("poison queue lock");
                    } else {
                        let _guard = owner.pending_nodes.lock().unwrap();
                        panic!("poison work index lock");
                    }
                })
                .join()
                .is_err()
            );
            let peer = node_name("recovery@host");
            state.prepare_auto_connect(peer.clone()).unwrap().commit();
            assert!(state.is_pending(&peer));
            drop(state.drain());
            assert!(!state.is_pending(&peer));
        }
    }

    struct DropCounter(Arc<AtomicUsize>);
    impl Drop for DropCounter {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn queue_bound_holds_under_flood_and_counts_drops() {
        let state = ConnectState::new();
        const OVERFLOW: usize = 256;
        let released = Arc::new(AtomicUsize::new(0));
        for i in 0..(CONNECT_QUEUE_CAP + OVERFLOW) {
            let guard = DropCounter(Arc::clone(&released));
            state.push(ConnectReq::new(
                node_name(&format!("flood-{i}@host")),
                Some(Box::new(move |_| {
                    let _keep = &guard;
                })),
            ));
        }
        assert_eq!(state.depth(), CONNECT_QUEUE_CAP);
        assert_eq!(state.dropped(), OVERFLOW as u64);
        assert_eq!(released.load(Ordering::SeqCst), OVERFLOW);
        drop(state.drain());
        assert_eq!(
            released.load(Ordering::SeqCst),
            CONNECT_QUEUE_CAP + OVERFLOW
        );
    }

    #[test]
    fn rejected_auto_connect_publishes_no_pending_owner_and_can_retry() {
        let state = Arc::new(ConnectState::new());
        for i in 0..CONNECT_QUEUE_CAP {
            state.push(ConnectReq::new(
                node_name(&format!("filler-{i}@host")),
                Some(Box::new(|_| {})),
            ));
        }
        let peer = node_name("auto_drop@host");
        assert!(matches!(
            state.prepare_auto_connect(peer.clone()),
            Err(AutoConnectPreparationRejection::Capacity)
        ));
        state.push(ConnectReq::new(peer.clone(), None));
        assert!(!state.is_pending(&peer));
        drop(state.drain());
        state.prepare_auto_connect(peer.clone()).unwrap().commit();
        assert!(state.is_pending(&peer));
    }
}
