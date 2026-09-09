//! Per-VM OS-signal subscriptions and delivery queue.
//!
//! OS signals belong to the host process, not to any one VM. Each VM watcher
//! captures its typed inbox, and each VM drains only its own queue into
//! `erl_signal_server` and native `Env::trap_signal` subscribers.
//!
//! A replacement VM starts with an empty queue and subscription set. The inbox
//! is bound to that VM's identity domain, so a same-looking pid imported from
//! another VM cannot subscribe or prune a local subscriber. Async I/O and
//! watcher lifetimes stay in `dreamvm-bif-erlang`; this module remains sans-I/O.

#[cfg(feature = "term-heap-kernel-migration")]
use std::collections::VecDeque;
use std::collections::{HashMap, HashSet};
#[cfg(feature = "term-heap-kernel-migration")]
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use dreamvm_term::{Pid, VmIdentityDomain};

/// One host signal occurrence pending delivery inside a VM.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsSignalEvent {
    /// The Erlang atom name, for example `"sigwinch"`.
    pub signal_name: String,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl OsSignalEvent {
    fn assert_gc_field_contract(&self) {
        let Self { signal_name } = self;
        let _: &String = signal_name;
    }
}

/// One recipient in a selected OS-signal fan-out snapshot.
///
/// The server, when enabled and registered, is always the first recipient.
/// Native subscribers follow in subscription order. Keeping the purpose with
/// the exact pid lets the scheduler prune only dead native subscribers.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedOsSignalRecipient {
    /// The registered `erl_signal_server` observed when the front was claimed.
    Server(Pid),
    /// One native `Env::trap_signal` subscriber.
    Native(Pid),
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedOsSignalRecipient {
    /// Return the exact target without discarding its snapshot purpose.
    #[must_use]
    pub fn target(&self) -> &Pid {
        match self {
            Self::Server(pid) | Self::Native(pid) => pid,
        }
    }

    /// Whether disappearance should prune a native subscription.
    #[must_use]
    pub fn is_native(&self) -> bool {
        matches!(self, Self::Native(_))
    }
}

/// The current recipient of one selected VM-global signal-front claim.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct SelectedOsSignalDelivery {
    signal_name: Arc<str>,
    recipient: SelectedOsSignalRecipient,
}

/// Why the selected queue front could not be claimed.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedOsSignalClaimError {
    /// The complete recipient snapshot could not reserve storage.
    Storage,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedOsSignalDelivery {
    /// Return the immutable signal atom spelling retained by the queue.
    #[must_use]
    pub fn signal_name(&self) -> &str {
        &self.signal_name
    }

    /// Return the snapshot recipient and its server/native purpose.
    #[must_use]
    pub fn recipient(&self) -> &SelectedOsSignalRecipient {
        &self.recipient
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
struct SelectedQueuedOsSignalEvent {
    signal_name: Arc<str>,
    recipients: Option<Vec<SelectedOsSignalRecipient>>,
    next_recipient: usize,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug, Default)]
struct SelectedOsSignalQueue {
    events: VecDeque<SelectedQueuedOsSignalEvent>,
    active_claim: Option<u64>,
    next_claim: u64,
}

/// One exclusive claim on the VM-global OS-signal queue front.
///
/// Recipient progress lives in the inbox rather than in this handle. Dropping
/// the handle therefore releases the claim without allocating and exposes only
/// the undelivered suffix. Events pushed meanwhile remain behind this front.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
#[doc(hidden)]
#[must_use = "an OS-signal front claim must advance, commit, or restore on drop"]
pub struct SelectedOsSignalFrontClaim {
    inbox: Arc<OsSignalInbox>,
    claim: u64,
    active: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedOsSignalFrontClaim {
    /// Snapshot the current undelivered recipient.
    ///
    /// # Panics
    ///
    /// Panics if an internal caller corrupted the exclusive claim identity or
    /// removed its queue front before committing the claim.
    #[must_use]
    pub fn current(&self) -> Option<SelectedOsSignalDelivery> {
        let queue = self
            .inbox
            .events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(queue.active_claim, Some(self.claim));
        let event = queue
            .events
            .front()
            .expect("one active OS-signal claim retains the queue front");
        event
            .recipients
            .as_ref()
            .and_then(|recipients| recipients.get(event.next_recipient))
            .cloned()
            .map(|recipient| SelectedOsSignalDelivery {
                signal_name: Arc::clone(&event.signal_name),
                recipient,
            })
    }

    /// Advance past the exact current recipient after a settled delivery.
    ///
    /// Returns whether every snapshotted recipient has now settled.
    ///
    /// # Panics
    ///
    /// Panics if the claim identity or current recipient no longer matches the
    /// queue-owned front. Those are internal scheduler ownership invariants.
    #[must_use]
    pub fn advance(&mut self) -> bool {
        let mut queue = self
            .inbox
            .events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(queue.active_claim, Some(self.claim));
        let event = queue
            .events
            .front_mut()
            .expect("one active OS-signal claim retains the queue front");
        let recipients = event
            .recipients
            .as_ref()
            .expect("one selected OS-signal claim snapshots its recipients");
        assert!(event.next_recipient < recipients.len());
        event.next_recipient += 1;
        event.next_recipient == recipients.len()
    }

    /// Remove the queue front after every snapshotted recipient settled.
    ///
    /// # Panics
    ///
    /// Panics if the claim is not the active front or if a recipient remains
    /// undelivered.
    pub fn commit(mut self) {
        {
            let mut queue = self
                .inbox
                .events
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert_eq!(queue.active_claim, Some(self.claim));
            let event = queue
                .events
                .front()
                .expect("one active OS-signal claim retains the queue front");
            let recipients = event
                .recipients
                .as_ref()
                .expect("one selected OS-signal claim snapshots its recipients");
            assert_eq!(event.next_recipient, recipients.len());
            queue.events.pop_front();
            queue.active_claim = None;
            self.inbox
                .queued
                .store(queue.events.len(), Ordering::Relaxed);
        }
        self.active = false;
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Drop for SelectedOsSignalFrontClaim {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let mut queue = self
            .inbox
            .events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if queue.active_claim == Some(self.claim) {
            queue.active_claim = None;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LocalPidKey {
    id: u32,
    serial: u32,
}

impl LocalPidKey {
    fn assert_gc_field_contract(&self) {
        let Self { id, serial } = self;
        let _: &u32 = id;
        let _: &u32 = serial;
    }
}

#[derive(Debug)]
struct Subscriber {
    key: LocalPidKey,
    pid: Pid,
}

impl Subscriber {
    fn assert_gc_field_contract(&self) {
        let Self { key, pid } = self;
        let _: &LocalPidKey = key;
        let _: &Pid = pid;
        let _: fn(&LocalPidKey) = LocalPidKey::assert_gc_field_contract;
    }
}

#[derive(Debug, Default)]
struct SubscriptionState {
    subscribers: HashMap<String, Vec<Subscriber>>,
    pending_arms: Vec<String>,
    server_delivery: HashSet<String>,
}

impl SubscriptionState {
    fn assert_gc_field_contract(&self) {
        let Self {
            subscribers,
            pending_arms,
            server_delivery,
        } = self;
        let _: &HashMap<String, Vec<Subscriber>> = subscribers;
        let _: &Vec<String> = pending_arms;
        let _: &HashSet<String> = server_delivery;
        let _: fn(&Subscriber) = Subscriber::assert_gc_field_contract;
    }
}

/// Queue and BEAM subscriptions owned by one VM.
#[derive(Debug)]
pub struct OsSignalInbox {
    identity_domain: VmIdentityDomain,
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    events: Mutex<Vec<OsSignalEvent>>,
    #[cfg(feature = "term-heap-kernel-migration")]
    events: Mutex<SelectedOsSignalQueue>,
    queued: AtomicUsize,
    subscriptions: Mutex<SubscriptionState>,
    pending_arms: AtomicBool,
}

impl OsSignalInbox {
    /// Compile-time ownership contract for the VM-global OS signal inbox.
    #[doc(hidden)]
    pub fn assert_detached_root_contract(&self) {
        let Self {
            identity_domain,
            events,
            queued,
            subscriptions,
            pending_arms,
        } = self;
        let _: &VmIdentityDomain = identity_domain;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _: &Mutex<Vec<OsSignalEvent>> = events;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &Mutex<SelectedOsSignalQueue> = events;
        let _: &AtomicUsize = queued;
        let _: &Mutex<SubscriptionState> = subscriptions;
        let _: &AtomicBool = pending_arms;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _: fn(&OsSignalEvent) = OsSignalEvent::assert_gc_field_contract;
        let _: fn(&SubscriptionState) = SubscriptionState::assert_gc_field_contract;
    }

    /// Construct an empty VM signal inbox.
    pub fn new(identity_domain: VmIdentityDomain) -> Self {
        Self {
            identity_domain,
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            events: Mutex::new(Vec::new()),
            #[cfg(feature = "term-heap-kernel-migration")]
            events: Mutex::new(SelectedOsSignalQueue::default()),
            queued: AtomicUsize::new(0),
            subscriptions: Mutex::new(SubscriptionState::default()),
            pending_arms: AtomicBool::new(false),
        }
    }

    fn local_pid_key(&self, pid: &Pid) -> Option<LocalPidKey> {
        let (id, serial) = pid.local_parts(&self.identity_domain)?;
        Some(LocalPidKey { id, serial })
    }

    /// Queue one occurrence for this VM.
    pub fn push(&self, signal_name: impl Into<String>) {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let depth = {
            let mut events = self
                .events
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            events.push(OsSignalEvent {
                signal_name: signal_name.into(),
            });
            events.len()
        };
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            let mut queue = self
                .events
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            queue.events.push_back(SelectedQueuedOsSignalEvent {
                signal_name: Arc::from(signal_name.into()),
                recipients: None,
                next_recipient: 0,
            });
            self.queued.store(queue.events.len(), Ordering::Relaxed);
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        self.queued.store(depth, Ordering::Relaxed);
    }

    /// Drain every occurrence currently queued for this VM.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn drain(&self) -> Vec<OsSignalEvent> {
        if !self.has_pending() {
            return Vec::new();
        }
        let mut events = self
            .events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let drained = std::mem::take(&mut *events);
        self.queued.store(0, Ordering::Relaxed);
        drained
    }

    /// Exclusively claim the oldest selected occurrence and snapshot fan-out.
    ///
    /// A registered signal server is inserted first when server delivery is
    /// enabled for this signal. Native subscribers follow in stable
    /// subscription order. A storage refusal leaves the untouched queue front
    /// available for a later attempt.
    ///
    /// # Errors
    ///
    /// Returns [`SelectedOsSignalClaimError::Storage`] if the complete
    /// recipient snapshot cannot reserve storage.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn claim_front(
        self: &Arc<Self>,
        signal_server: Option<Pid>,
    ) -> Result<Option<SelectedOsSignalFrontClaim>, SelectedOsSignalClaimError> {
        let mut queue = self
            .events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if queue.active_claim.is_some() || queue.events.is_empty() {
            return Ok(None);
        }
        if queue
            .events
            .front()
            .is_some_and(|event| event.recipients.is_none())
        {
            let signal_name = Arc::clone(
                &queue
                    .events
                    .front()
                    .expect("one selected signal front was observed")
                    .signal_name,
            );
            let subscriptions = self
                .subscriptions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let server = subscriptions.server_delivery.contains(signal_name.as_ref());
            let native = subscriptions
                .subscribers
                .get(signal_name.as_ref())
                .map_or(&[][..], Vec::as_slice);
            let count = native.len() + usize::from(server && signal_server.is_some());
            let mut recipients = Vec::new();
            recipients
                .try_reserve_exact(count)
                .map_err(|_| SelectedOsSignalClaimError::Storage)?;
            if server && let Some(pid) = signal_server {
                recipients.push(SelectedOsSignalRecipient::Server(pid));
            }
            recipients.extend(
                native
                    .iter()
                    .map(|subscriber| SelectedOsSignalRecipient::Native(subscriber.pid.clone())),
            );
            queue
                .events
                .front_mut()
                .expect("one selected signal front was observed")
                .recipients = Some(recipients);
        }
        let claim = queue.next_claim;
        queue.next_claim = queue.next_claim.wrapping_add(1);
        queue.active_claim = Some(claim);
        Ok(Some(SelectedOsSignalFrontClaim {
            inbox: Arc::clone(self),
            claim,
            active: true,
        }))
    }

    /// Whether this VM has an occurrence waiting for delivery.
    #[inline]
    pub fn has_pending(&self) -> bool {
        self.queued.load(Ordering::Relaxed) != 0
    }

    /// Subscribe a native process and request the host watcher once per signal.
    pub fn subscribe(&self, pid: Pid, signal_name: &str) -> bool {
        let Some(key) = self.local_pid_key(&pid) else {
            return false;
        };
        let mut state = self
            .subscriptions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let subscribers = state.subscribers.entry(signal_name.to_owned()).or_default();
        let first_for_signal = subscribers.is_empty();
        if !subscribers.iter().any(|subscriber| subscriber.key == key) {
            subscribers.push(Subscriber { key, pid });
        }
        if first_for_signal && !state.pending_arms.iter().any(|name| name == signal_name) {
            state.pending_arms.push(signal_name.to_owned());
            self.pending_arms.store(true, Ordering::Relaxed);
        }
        true
    }

    /// Whether this VM has a watcher request waiting to be serviced.
    #[inline]
    pub fn has_pending_arms(&self) -> bool {
        self.pending_arms.load(Ordering::Relaxed)
    }

    /// Take this VM's pending watcher requests.
    pub fn take_pending_arms(&self) -> Vec<String> {
        if !self.has_pending_arms() {
            return Vec::new();
        }
        let mut state = self
            .subscriptions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let pending = std::mem::take(&mut state.pending_arms);
        // Writers hold the same mutex while publishing `true`, so resetting the
        // readiness flag before releasing the guard cannot hide a concurrent
        // subscription added after this drain.
        self.pending_arms.store(false, Ordering::Relaxed);
        pending
    }

    /// Snapshot the native subscribers for one signal.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn subscribers_for(&self, signal_name: &str) -> Vec<Pid> {
        self.subscriptions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .subscribers
            .get(signal_name)
            .map(|subscribers| {
                subscribers
                    .iter()
                    .map(|subscriber| subscriber.pid.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Remove a dead native subscriber.
    pub fn prune_subscriber(&self, signal_name: &str, pid: &Pid) -> bool {
        let Some(key) = self.local_pid_key(pid) else {
            return false;
        };
        let mut state = self
            .subscriptions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(subscribers) = state.subscribers.get_mut(signal_name) {
            subscribers.retain(|subscriber| subscriber.key != key);
            if subscribers.is_empty() {
                state.subscribers.remove(signal_name);
            }
        }
        true
    }

    /// Configure whether this VM delivers a signal to `erl_signal_server`.
    pub fn set_server_delivery(&self, signal_name: &str, enabled: bool) {
        let mut state = self
            .subscriptions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if enabled {
            state.server_delivery.insert(signal_name.to_owned());
        } else {
            state.server_delivery.remove(signal_name);
        }
    }

    /// Whether this VM currently handles a signal through `erl_signal_server`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn server_delivery_enabled(&self, signal_name: &str) -> bool {
        self.subscriptions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .server_delivery
            .contains(signal_name)
    }

    /// Whether a native process in this VM still subscribes to the signal.
    pub fn has_native_subscribers(&self, signal_name: &str) -> bool {
        self.subscriptions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .subscribers
            .get(signal_name)
            .is_some_and(|subscribers| !subscribers.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inbox() -> OsSignalInbox {
        OsSignalInbox::new(VmIdentityDomain::new())
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn independent_vm_queues_do_not_consume_each_other() {
        let vm_a = inbox();
        let vm_b = inbox();
        vm_a.push("sigwinch");
        vm_b.push("sigwinch");
        assert_eq!(vm_a.drain().len(), 1);
        assert_eq!(vm_b.drain().len(), 1);
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn recreated_vm_starts_empty() {
        let old_vm = inbox();
        old_vm.push("sigcont");
        assert_eq!(old_vm.drain().len(), 1);
        drop(old_vm);

        let new_vm = inbox();
        assert!(new_vm.drain().is_empty());
    }

    #[test]
    fn watcher_readiness_tracks_pending_arms() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let inbox = OsSignalInbox::new(domain.clone());
        let pid = domain.mint_pid(1, 0).expect("test pid");

        assert!(!inbox.has_pending_arms());
        assert!(inbox.subscribe(pid, "sigterm"));
        assert!(inbox.has_pending_arms());
        assert_eq!(inbox.take_pending_arms(), vec!["sigterm"]);
        assert!(!inbox.has_pending_arms());
    }

    #[test]
    fn same_visible_foreign_and_external_pids_cannot_change_subscriptions() {
        let domain = VmIdentityDomain::new();
        let inbox = OsSignalInbox::new(domain.clone());
        let local = domain.mint_pid(7, 3).expect("local pid");
        let foreign = VmIdentityDomain::new().mint_pid(7, 3).expect("foreign pid");
        let external = Pid::external(local.to_erly());

        assert!(!inbox.subscribe(foreign.clone(), "sigterm"));
        assert!(!inbox.subscribe(external.clone(), "sigterm"));
        assert!(inbox.subscribe(local.clone(), "sigterm"));
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        assert_eq!(inbox.subscribers_for("sigterm"), vec![local.clone()]);
        #[cfg(feature = "term-heap-kernel-migration")]
        assert!(inbox.has_native_subscribers("sigterm"));

        assert!(!inbox.prune_subscriber("sigterm", &foreign));
        assert!(!inbox.prune_subscriber("sigterm", &external));
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        assert_eq!(inbox.subscribers_for("sigterm"), vec![local.clone()]);
        #[cfg(feature = "term-heap-kernel-migration")]
        assert!(inbox.has_native_subscribers("sigterm"));
        assert!(inbox.prune_subscriber("sigterm", &local));
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        assert!(inbox.subscribers_for("sigterm").is_empty());
        #[cfg(feature = "term-heap-kernel-migration")]
        assert!(!inbox.has_native_subscribers("sigterm"));
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn subscriber_identity_survives_distribution_activation() {
        use dreamvm_term::{NodeIdentityReservation, NodeName};

        let domain = VmIdentityDomain::new();
        let inbox = OsSignalInbox::new(domain.clone());
        let pid = domain.mint_pid(9, 1).expect("local pid");
        assert!(inbox.subscribe(pid.clone(), "sigcont"));

        let token = domain.begin_distribution_incarnation().unwrap();
        let node = NodeName::parse("signals@lifecycle.test").unwrap();
        let mut reservation = NodeIdentityReservation::exact(node.clone(), 17).unwrap();
        domain
            .activate_distribution(&token, &mut reservation)
            .unwrap();

        let subscribers = inbox.subscribers_for("sigcont");
        assert_eq!(subscribers, vec![pid.clone()]);
        assert_eq!(subscribers[0].node_atom().as_str(), node.as_str());
        assert!(inbox.prune_subscriber("sigcont", &pid));
        assert!(inbox.subscribers_for("sigcont").is_empty());
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_claim_snapshots_server_then_native_and_restores_only_suffix() {
        let domain = VmIdentityDomain::new();
        let inbox = Arc::new(OsSignalInbox::new(domain.clone()));
        let server = domain.mint_pid(1, 0).expect("signal server pid");
        let first = domain.mint_pid(2, 0).expect("first subscriber pid");
        let second = domain.mint_pid(3, 0).expect("second subscriber pid");
        assert!(inbox.subscribe(first.clone(), "sigterm"));
        assert!(inbox.subscribe(second.clone(), "sigterm"));
        inbox.set_server_delivery("sigterm", true);
        inbox.push("sigterm");
        inbox.push("sigcont");

        let mut claim = inbox
            .claim_front(Some(server.clone()))
            .expect("snapshot has capacity")
            .expect("front claim");
        assert!(
            inbox
                .claim_front(Some(server.clone()))
                .expect("competing claim has no allocation")
                .is_none()
        );
        assert_eq!(
            claim.current().expect("server front").recipient(),
            &SelectedOsSignalRecipient::Server(server)
        );
        assert!(!claim.advance());
        drop(claim);

        // A later occurrence remains behind the restored undelivered suffix.
        inbox.push("sigwinch");
        let mut claim = inbox
            .claim_front(None)
            .expect("saved snapshot needs no allocation")
            .expect("restored front claim");
        let delivery = claim.current().expect("first native suffix");
        assert_eq!(delivery.signal_name(), "sigterm");
        assert_eq!(
            delivery.recipient(),
            &SelectedOsSignalRecipient::Native(first)
        );
        assert!(!claim.advance());
        assert_eq!(
            claim.current().expect("second native suffix").recipient(),
            &SelectedOsSignalRecipient::Native(second)
        );
        assert!(claim.advance());
        claim.commit();

        let claim = inbox
            .claim_front(None)
            .expect("second event snapshot")
            .expect("second event remains next");
        assert!(claim.current().is_none());
        claim.commit();
        let claim = inbox
            .claim_front(None)
            .expect("third event snapshot")
            .expect("third event remains last");
        assert!(claim.current().is_none());
        claim.commit();
        assert!(!inbox.has_pending());
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_claim_keeps_snapshot_after_subscription_changes() {
        let domain = VmIdentityDomain::new();
        let inbox = Arc::new(OsSignalInbox::new(domain.clone()));
        let subscribed = domain.mint_pid(4, 0).expect("subscriber pid");
        assert!(inbox.subscribe(subscribed.clone(), "sigterm"));
        inbox.push("sigterm");

        let mut claim = inbox
            .claim_front(None)
            .expect("snapshot has capacity")
            .expect("front claim");
        assert!(inbox.prune_subscriber("sigterm", &subscribed));
        assert_eq!(
            claim.current().expect("snapshot recipient").recipient(),
            &SelectedOsSignalRecipient::Native(subscribed)
        );
        assert!(claim.advance());
        claim.commit();
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_first_recipient_refusal_restores_the_same_front() {
        let domain = VmIdentityDomain::new();
        let inbox = Arc::new(OsSignalInbox::new(domain.clone()));
        let first = domain.mint_pid(5, 0).expect("subscriber pid");
        assert!(inbox.subscribe(first.clone(), "sigterm"));
        inbox.push("sigterm");

        let claim = inbox
            .claim_front(None)
            .expect("snapshot has capacity")
            .expect("first front claim");
        assert_eq!(
            claim.current().expect("first recipient").recipient(),
            &SelectedOsSignalRecipient::Native(first.clone())
        );
        drop(claim);

        let mut retried = inbox
            .claim_front(None)
            .expect("the persisted snapshot needs no allocation")
            .expect("retry front claim");
        assert_eq!(
            retried.current().expect("same recipient").recipient(),
            &SelectedOsSignalRecipient::Native(first)
        );
        assert!(retried.advance());
        retried.commit();
    }

    // -- Mutex poisoning ----------------------------------------------------
    //
    // A contained panic (BIF, native process, fiber) can land while a
    // scheduler holds one of this module's locks. `resilience.md` ("Mutex
    // poisoning") requires a later acquisition to recover rather than
    // re-raise: these critical sections are plain container operations, so
    // the guarded value still satisfies its own invariants. Resolving the
    // poison with `unwrap` would re-raise the contained panic on whatever
    // thread arrived next, often outside any `catch_unwind`.

    #[test]
    fn poisoned_locks_do_not_disable_signal_queueing() {
        let inbox = std::sync::Arc::new(inbox());

        let owner = std::sync::Arc::clone(&inbox);
        assert!(
            std::thread::spawn(move || {
                let _guard = owner.events.lock().expect("event lock");
                panic!("poison the event queue");
            })
            .join()
            .is_err()
        );
        inbox.push("sigterm");
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        assert_eq!(inbox.drain().len(), 1);
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            let claim = inbox
                .claim_front(None)
                .expect("poison recovery preserves queue")
                .expect("queued signal remains");
            assert!(claim.current().is_none());
            claim.commit();
        }

        let owner = std::sync::Arc::clone(&inbox);
        assert!(
            std::thread::spawn(move || {
                let _guard = owner.subscriptions.lock().expect("subscription lock");
                panic!("poison the subscription table");
            })
            .join()
            .is_err()
        );
        inbox.set_server_delivery("sigterm", true);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        assert!(inbox.server_delivery_enabled("sigterm"));
        #[cfg(feature = "term-heap-kernel-migration")]
        assert!(
            inbox
                .subscriptions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .server_delivery
                .contains("sigterm")
        );
        assert!(inbox.take_pending_arms().is_empty());
    }
}
