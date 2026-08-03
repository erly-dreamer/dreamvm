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

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use dreamvm_term::{Pid, VmIdentityDomain};

/// One host signal occurrence pending delivery inside a VM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsSignalEvent {
    /// The Erlang atom name, for example `"sigwinch"`.
    pub signal_name: String,
}

impl OsSignalEvent {
    fn assert_gc_field_contract(&self) {
        let Self { signal_name } = self;
        let _: &String = signal_name;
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
    events: Mutex<Vec<OsSignalEvent>>,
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
        let _: &Mutex<Vec<OsSignalEvent>> = events;
        let _: &AtomicUsize = queued;
        let _: &Mutex<SubscriptionState> = subscriptions;
        let _: &AtomicBool = pending_arms;
        let _: fn(&OsSignalEvent) = OsSignalEvent::assert_gc_field_contract;
        let _: fn(&SubscriptionState) = SubscriptionState::assert_gc_field_contract;
    }

    /// Construct an empty VM signal inbox.
    pub fn new(identity_domain: VmIdentityDomain) -> Self {
        Self {
            identity_domain,
            events: Mutex::new(Vec::new()),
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
        self.queued.store(depth, Ordering::Relaxed);
    }

    /// Drain every occurrence currently queued for this VM.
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

    #[test]
    fn independent_vm_queues_do_not_consume_each_other() {
        let vm_a = inbox();
        let vm_b = inbox();
        vm_a.push("sigwinch");
        vm_b.push("sigwinch");
        assert_eq!(vm_a.drain().len(), 1);
        assert_eq!(vm_b.drain().len(), 1);
    }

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
        assert_eq!(inbox.subscribers_for("sigterm"), vec![local.clone()]);

        assert!(!inbox.prune_subscriber("sigterm", &foreign));
        assert!(!inbox.prune_subscriber("sigterm", &external));
        assert_eq!(inbox.subscribers_for("sigterm"), vec![local.clone()]);
        assert!(inbox.prune_subscriber("sigterm", &local));
        assert!(inbox.subscribers_for("sigterm").is_empty());
    }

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
        assert_eq!(inbox.drain().len(), 1);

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
        assert!(inbox.server_delivery_enabled("sigterm"));
        assert!(inbox.take_pending_arms().is_empty());
    }
}
