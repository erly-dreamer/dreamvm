//! Per-VM monitors for classic inet socket resources.
//!
//! OTP implements `inet:monitor/1` for classic sockets with a port monitor.
//! DREAM's classic sockets are resources instead of ports, so their monitor
//! lifecycle lives here: registration records the observing process and its
//! VM-local mailbox-delivery handles, cancellation removes a live record, and
//! socket teardown drains every record for that resource exactly once.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use dreamvm_resources::native_message_inbox::NativeMessageInbox;
use dreamvm_resources::socket_delivery::SocketDeliveryWaker;
use dreamvm_term::{OffHeapTerm, Pid, ReprView, Term, VmIdentityDomain};

/// One process's monitor of one classic inet socket.
struct SocketMonitor {
    socket_key: usize,
    watcher: Pid,
    socket: OffHeapTerm,
    inbox: Arc<NativeMessageInbox>,
    waker: SocketDeliveryWaker,
    cancelable: bool,
}

#[derive(Default)]
struct MonitorState {
    by_ref: HashMap<OffHeapTerm, SocketMonitor>,
    by_socket: HashMap<usize, Vec<OffHeapTerm>>,
}

/// Active classic-socket monitors owned by one VM.
///
/// References and socket terms are detached because a monitor may outlive the
/// process heap on which `inet:monitor/1` was called. Each record also captures
/// the VM's async inbox and scheduler waker, so teardown from an owner-exit path
/// cannot accidentally route the `DOWN` message through another VM's ambient
/// thread-local state.
pub struct InetMonitorRegistry {
    identity_domain: VmIdentityDomain,
    state: Mutex<MonitorState>,
}

impl InetMonitorRegistry {
    /// Create an empty monitor registry for one VM.
    #[must_use]
    pub fn new() -> Self {
        Self::new_in_domain(VmIdentityDomain::new())
    }

    /// Create an empty monitor registry in an established VM identity domain.
    #[doc(hidden)]
    #[must_use]
    pub fn new_in_domain(identity_domain: VmIdentityDomain) -> Self {
        Self {
            identity_domain,
            state: Mutex::new(MonitorState::default()),
        }
    }

    /// The VM identity domain whose references and watchers this registry owns.
    #[doc(hidden)]
    #[must_use]
    pub fn identity_domain(&self) -> &VmIdentityDomain {
        &self.identity_domain
    }

    /// Register `mref` as `watcher`'s monitor of `socket`.
    pub(crate) fn register(
        &self,
        socket_key: usize,
        socket: &Term,
        mref: &Term,
        watcher: Pid,
        inbox: Arc<NativeMessageInbox>,
        waker: SocketDeliveryWaker,
    ) -> bool {
        if watcher.local_parts(&self.identity_domain).is_none()
            || !matches!(
                mref.view(),
                ReprView::Ref(reference)
                    if reference.local_parts(&self.identity_domain).is_some()
            )
        {
            return false;
        }
        let mref = OffHeapTerm::detach(mref);
        let monitor = SocketMonitor {
            socket_key,
            watcher,
            socket: OffHeapTerm::detach(socket),
            inbox,
            waker,
            cancelable: true,
        };
        let mut state = self.state.lock().expect("inet monitor registry poisoned");
        state
            .by_socket
            .entry(socket_key)
            .or_default()
            .push(mref.clone());
        state.by_ref.insert(mref, monitor);
        true
    }

    /// Cancel a live monitor belonging to `watcher`.
    ///
    /// Returns `false` for an unknown, already-fired, or already-cancelled
    /// reference. If another process attempts cancellation, OTP's global
    /// `inet_db` lookup is consumed even though that process's `demonitor`
    /// fails; the real monitor remains and later delivers `DOWN`. The
    /// `cancelable` bit preserves that unusual but observable behavior.
    pub(crate) fn cancel(&self, mref: &Term, watcher: &Pid) -> bool {
        if watcher.local_parts(&self.identity_domain).is_none()
            || !matches!(
                mref.view(),
                ReprView::Ref(reference)
                    if reference.local_parts(&self.identity_domain).is_some()
            )
        {
            return false;
        }
        let mut state = self.state.lock().expect("inet monitor registry poisoned");
        let socket_key = {
            let Some(monitor) = state.by_ref.get_mut(mref) else {
                return false;
            };
            if !monitor.cancelable {
                return false;
            }
            if &monitor.watcher != watcher {
                monitor.cancelable = false;
                return false;
            }
            monitor.socket_key
        };
        state.by_ref.remove(mref);
        if let Some(refs) = state.by_socket.get_mut(&socket_key) {
            refs.retain(|stored| stored.as_term() != mref);
        }
        state.by_socket.retain(|_, refs| !refs.is_empty());
        true
    }

    /// Deliver `DOWN` to every active monitor of `socket_key` and retire them.
    pub(crate) fn socket_down(&self, socket_key: usize, reason: &Term) {
        let monitors = {
            let mut state = self.state.lock().expect("inet monitor registry poisoned");
            let refs = state.by_socket.remove(&socket_key).unwrap_or_default();
            refs.into_iter()
                .filter_map(|mref| {
                    state
                        .by_ref
                        .remove(mref.as_term())
                        .map(|monitor| (mref, monitor))
                })
                .collect::<Vec<_>>()
        };

        for (mref, monitor) in monitors {
            deliver_down(mref.as_term(), monitor, reason);
        }
    }

    /// Forget monitors owned by a process that is itself exiting.
    ///
    /// The dying process cannot consume their eventual `DOWN` messages. Removing
    /// them before its owned sockets close also prevents self-monitor deliveries
    /// from being stranded in the per-VM inbox.
    ///
    /// # Panics
    ///
    /// Panics if the monitor registry mutex is poisoned, which only happens
    /// if a prior holder of that lock panicked while it was held.
    pub fn remove_watcher(&self, watcher: &Pid) {
        if watcher.local_parts(&self.identity_domain).is_none() {
            return;
        }
        let mut state = self.state.lock().expect("inet monitor registry poisoned");
        let dead_refs = state
            .by_ref
            .iter()
            .filter(|(_, monitor)| &monitor.watcher == watcher)
            .map(|(mref, monitor)| (mref.clone(), monitor.socket_key))
            .collect::<Vec<_>>();
        for (mref, socket_key) in dead_refs {
            state.by_ref.remove(mref.as_term());
            if let Some(refs) = state.by_socket.get_mut(&socket_key) {
                refs.retain(|stored| stored != &mref);
            }
        }
        state.by_socket.retain(|_, refs| !refs.is_empty());
    }

    /// Number of active records, used by isolation and lifecycle tests.
    #[cfg(test)]
    fn len(&self) -> usize {
        self.state
            .lock()
            .expect("inet monitor registry poisoned")
            .by_ref
            .len()
    }

    /// Number of processes currently monitoring one socket.
    ///
    /// This is the port's `monitored_by` relationship in OTP terminology, not
    /// the outgoing `monitors` field returned by classic `inet:info/1`.
    #[cfg(test)]
    pub(crate) fn watcher_count(&self, socket_key: usize) -> usize {
        self.state
            .lock()
            .expect("inet monitor registry poisoned")
            .by_socket
            .get(&socket_key)
            .map_or(0, Vec::len)
    }
}

impl Default for InetMonitorRegistry {
    fn default() -> Self {
        Self::new()
    }
}

fn deliver_down(mref: &Term, monitor: SocketMonitor, reason: &Term) {
    let atom = |name: &str| Term::atom(name.parse().expect("static atom is valid"));
    let msg = Term::tuple(vec![
        atom("DOWN"),
        mref.clone(),
        atom("port"),
        monitor.socket.as_term().clone(),
        reason.clone(),
    ]);
    monitor
        .inbox
        .push(monitor.watcher, OffHeapTerm::detach(&msg));
    monitor.waker.wake();
}

thread_local! {
    static CURRENT_MONITOR_REGISTRY: RefCell<Option<Arc<InetMonitorRegistry>>> =
        const { RefCell::new(None) };
    static STANDALONE_MONITOR_REGISTRY: Arc<InetMonitorRegistry> =
        Arc::new(InetMonitorRegistry::new());
}

/// Install the classic-inet monitor registry for the current VM.
pub fn set_current_monitor_registry(registry: Arc<InetMonitorRegistry>) {
    CURRENT_MONITOR_REGISTRY.with(|current| *current.borrow_mut() = Some(registry));
}

/// Clear the current VM's classic-inet monitor registry.
pub fn clear_current_monitor_registry() {
    CURRENT_MONITOR_REGISTRY.with(|current| *current.borrow_mut() = None);
}

/// Resolve the scheduler-installed registry or the direct-test fallback.
pub(crate) fn current_or_standalone_monitor_registry() -> Arc<InetMonitorRegistry> {
    CURRENT_MONITOR_REGISTRY.with(|current| {
        current
            .borrow()
            .clone()
            .unwrap_or_else(|| STANDALONE_MONITOR_REGISTRY.with(Arc::clone))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_resources::socket_delivery::SocketDeliveryRegistry;

    fn pid(registry: &InetMonitorRegistry, id: u32) -> Pid {
        registry
            .identity_domain
            .mint_pid(id, 0)
            .expect("valid test pid")
    }

    fn mref(registry: &InetMonitorRegistry, id: u32) -> Term {
        Term::reference(
            registry
                .identity_domain
                .mint_ref([id, 0, 0])
                .expect("valid test ref"),
        )
    }

    #[test]
    fn close_delivers_once_and_cancel_after_fire_is_false() {
        let registry = InetMonitorRegistry::new();
        let inbox = Arc::new(NativeMessageInbox::new());
        let socket_delivery = SocketDeliveryRegistry::new(registry.identity_domain.clone());
        let watcher = pid(&registry, 1);
        let socket = Term::atom("socket_handle".parse().unwrap());
        let mref = mref(&registry, 10);
        assert!(registry.register(
            7,
            &socket,
            &mref,
            watcher.clone(),
            Arc::clone(&inbox),
            socket_delivery.waker(),
        ));

        registry.socket_down(7, &Term::atom("normal".parse().unwrap()));
        registry.socket_down(7, &Term::atom("normal".parse().unwrap()));

        let delivered = inbox.drain();
        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0].to, watcher);
        assert!(
            matches!(delivered[0].msg.view(), dreamvm_term::ReprView::Tuple(items)
            if items.len() == 5
                && matches!(items[0].view(), dreamvm_term::ReprView::Atom(a) if a.atom().as_str() == "DOWN")
                && items[1] == mref
                && matches!(items[2].view(), dreamvm_term::ReprView::Atom(a) if a.atom().as_str() == "port")
                && items[3] == socket
                && matches!(items[4].view(), dreamvm_term::ReprView::Atom(a) if a.atom().as_str() == "normal"))
        );
        assert!(!registry.cancel(&mref, &pid(&registry, 1)));
        assert_eq!(registry.len(), 0);
    }

    #[test]
    fn cancel_is_owned_and_prevents_delivery() {
        let registry = InetMonitorRegistry::new();
        let inbox = Arc::new(NativeMessageInbox::new());
        let socket_delivery = SocketDeliveryRegistry::new(registry.identity_domain.clone());
        let watcher = pid(&registry, 1);
        let mref = mref(&registry, 11);
        assert!(registry.register(
            8,
            &Term::atom("socket_handle".parse().unwrap()),
            &mref,
            watcher.clone(),
            Arc::clone(&inbox),
            socket_delivery.waker(),
        ));

        assert!(registry.cancel(&mref, &watcher));
        assert!(!registry.cancel(&mref, &watcher));
        registry.socket_down(8, &Term::atom("normal".parse().unwrap()));
        assert!(inbox.is_empty());
    }

    #[test]
    fn foreign_cancel_consumes_lookup_but_keeps_delivery() {
        let registry = InetMonitorRegistry::new();
        let inbox = Arc::new(NativeMessageInbox::new());
        let socket_delivery = SocketDeliveryRegistry::new(registry.identity_domain.clone());
        let watcher = pid(&registry, 1);
        let mref = mref(&registry, 12);
        assert!(registry.register(
            9,
            &Term::atom("socket_handle".parse().unwrap()),
            &mref,
            watcher.clone(),
            Arc::clone(&inbox),
            socket_delivery.waker(),
        ));

        assert!(!registry.cancel(&mref, &pid(&registry, 2)));
        assert!(!registry.cancel(&mref, &watcher));
        registry.socket_down(9, &Term::atom("normal".parse().unwrap()));
        assert_eq!(inbox.drain().len(), 1);
    }

    #[test]
    fn exact_visible_external_ref_cannot_cancel_local_monitor() {
        let registry = InetMonitorRegistry::new();
        let inbox = Arc::new(NativeMessageInbox::new());
        let socket_delivery = SocketDeliveryRegistry::new(registry.identity_domain.clone());
        let watcher = pid(&registry, 1);
        let mref = mref(&registry, 13);
        assert!(registry.register(
            10,
            &Term::atom("socket_handle".parse().unwrap()),
            &mref,
            watcher.clone(),
            inbox,
            socket_delivery.waker(),
        ));

        let ReprView::Ref(reference) = mref.view() else {
            panic!("test monitor reference");
        };
        let external = Term::reference(dreamvm_term::Ref::external(reference.to_erly()));
        assert_eq!(external, mref, "the BEAM-visible identity is exact");
        assert!(!registry.cancel(&external, &watcher));
        assert!(registry.cancel(&mref, &watcher));
    }
}
