//! Per-VM OS-signal subscriptions and delivery queue.
//!
//! OS signals belong to the host process, not to any one VM. Each VM watcher
//! captures its typed inbox, and each VM drains only its own queue into
//! `erl_signal_server` and native `Env::trap_signal` subscribers.
//!
//! A replacement VM starts with an empty queue and subscription set. Async I/O
//! and watcher lifetimes stay in `dreamvm-bif-erlang`; this module remains
//! sans-I/O.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use erly_symbols::Pid;

/// One host signal occurrence pending delivery inside a VM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsSignalEvent {
    /// The Erlang atom name, for example `"sigwinch"`.
    pub signal_name: String,
}

#[derive(Debug, Default)]
struct SubscriptionState {
    subscribers: HashMap<String, Vec<Pid>>,
    pending_arms: Vec<String>,
    server_delivery: HashSet<String>,
}

/// Queue and BEAM subscriptions owned by one VM.
#[derive(Debug, Default)]
pub struct OsSignalInbox {
    events: Mutex<Vec<OsSignalEvent>>,
    queued: AtomicUsize,
    subscriptions: Mutex<SubscriptionState>,
    pending_arms: AtomicBool,
}

impl OsSignalInbox {
    /// Construct an empty VM signal inbox.
    pub fn new() -> Self {
        Self::default()
    }

    /// Queue one occurrence for this VM.
    pub fn push(&self, signal_name: impl Into<String>) {
        let depth = {
            let mut events = self.events.lock().expect("OS signal inbox poisoned");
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
        let mut events = self.events.lock().expect("OS signal inbox poisoned");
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
    pub fn subscribe(&self, pid: Pid, signal_name: &str) {
        let mut state = self
            .subscriptions
            .lock()
            .expect("OS signal subscriptions poisoned");
        let subscribers = state.subscribers.entry(signal_name.to_owned()).or_default();
        let first_for_signal = subscribers.is_empty();
        if !subscribers.contains(&pid) {
            subscribers.push(pid);
        }
        if first_for_signal && !state.pending_arms.iter().any(|name| name == signal_name) {
            state.pending_arms.push(signal_name.to_owned());
            self.pending_arms.store(true, Ordering::Relaxed);
        }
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
            .expect("OS signal subscriptions poisoned");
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
            .expect("OS signal subscriptions poisoned")
            .subscribers
            .get(signal_name)
            .cloned()
            .unwrap_or_default()
    }

    /// Remove a dead native subscriber.
    pub fn prune_subscriber(&self, signal_name: &str, pid: &Pid) {
        let mut state = self
            .subscriptions
            .lock()
            .expect("OS signal subscriptions poisoned");
        if let Some(subscribers) = state.subscribers.get_mut(signal_name) {
            subscribers.retain(|subscriber| subscriber != pid);
            if subscribers.is_empty() {
                state.subscribers.remove(signal_name);
            }
        }
    }

    /// Configure whether this VM delivers a signal to `erl_signal_server`.
    pub fn set_server_delivery(&self, signal_name: &str, enabled: bool) {
        let mut state = self
            .subscriptions
            .lock()
            .expect("OS signal subscriptions poisoned");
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
            .expect("OS signal subscriptions poisoned")
            .server_delivery
            .contains(signal_name)
    }

    /// Whether a native process in this VM still subscribes to the signal.
    pub fn has_native_subscribers(&self, signal_name: &str) -> bool {
        self.subscriptions
            .lock()
            .expect("OS signal subscriptions poisoned")
            .subscribers
            .get(signal_name)
            .is_some_and(|subscribers| !subscribers.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn independent_vm_queues_do_not_consume_each_other() {
        let vm_a = OsSignalInbox::new();
        let vm_b = OsSignalInbox::new();
        vm_a.push("sigwinch");
        vm_b.push("sigwinch");
        assert_eq!(vm_a.drain().len(), 1);
        assert_eq!(vm_b.drain().len(), 1);
    }

    #[test]
    fn recreated_vm_starts_empty() {
        let old_vm = OsSignalInbox::new();
        old_vm.push("sigcont");
        assert_eq!(old_vm.drain().len(), 1);
        drop(old_vm);

        let new_vm = OsSignalInbox::new();
        assert!(new_vm.drain().is_empty());
    }

    #[test]
    fn watcher_readiness_tracks_pending_arms() {
        let inbox = OsSignalInbox::new();
        let pid = Pid::new(erly_symbols::Atom::known("nonode@nohost"), 1, 0, 0);

        assert!(!inbox.has_pending_arms());
        inbox.subscribe(pid, "sigterm");
        assert!(inbox.has_pending_arms());
        assert_eq!(inbox.take_pending_arms(), vec!["sigterm"]);
        assert!(!inbox.has_pending_arms());
    }
}
