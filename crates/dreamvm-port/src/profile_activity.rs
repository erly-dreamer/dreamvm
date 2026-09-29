//! Selected port-task activity retained at the worker source.
//!
//! OTP records runnable-port edges at task enqueue and when the last task
//! leaves execution (`erl_port_task.c::enqueue_task` / `finalize_exec`). A
//! selected OS write can outlive its calling BEAM slot, so the worker keeps a
//! reservation for both possible edges until completion. The table drains the
//! source only after the scheduler admits delivery.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use dreamvm_term::Port;
use dreamvm_trace::message::TraceTimestampSnapshot;
use tokio::sync::Notify;

type TimestampSource = dyn Fn() -> Option<(u64, TraceTimestampSnapshot)> + Send + Sync;

/// One source-captured transition in the selected port task queue.
#[doc(hidden)]
pub struct PortProfileEdge {
    /// The exact port whose task queue transitioned.
    pub port: Port,
    /// `true` on empty to nonempty, `false` when the last task finishes.
    pub active: bool,
    /// VM-wide source capture order across process, scheduler, and port edges.
    pub sequence: u64,
    /// Timestamp captured at the producer transition.
    pub timestamp: TraceTimestampSnapshot,
}

struct JournalState {
    events: VecDeque<PortProfileEdge>,
    reserved: usize,
    closed: bool,
}

/// One table-wide FIFO, shared by its selected OS workers.
pub(crate) struct PortProfileJournal {
    state: Mutex<JournalState>,
    timestamp: OnceLock<Arc<TimestampSource>>,
    cancel: OnceLock<Arc<dyn Fn(u64) + Send + Sync>>,
    notify: Arc<Notify>,
    capacity_notify: Notify,
}

impl PortProfileJournal {
    const MAX_EDGES: usize = 1024;

    pub(crate) fn new(notify: Arc<Notify>) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(JournalState {
                events: VecDeque::new(),
                reserved: 0,
                closed: false,
            }),
            timestamp: OnceLock::new(),
            cancel: OnceLock::new(),
            notify,
            capacity_notify: Notify::new(),
        })
    }

    pub(crate) fn bind_timestamp(&self, source: Arc<TimestampSource>) {
        assert!(
            self.timestamp.set(source).is_ok(),
            "selected port profile timestamp source is bound once"
        );
    }

    pub(crate) fn bind_cancel(&self, callback: Arc<dyn Fn(u64) + Send + Sync>) {
        assert!(
            self.cancel.set(callback).is_ok(),
            "port profile cancel is bound once"
        );
    }

    pub(crate) fn reserve(
        self: &Arc<Self>,
        port: Port,
        active_workers: Arc<AtomicUsize>,
    ) -> Result<Arc<PortActivityToken>, ()> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.closed {
            return Err(());
        }
        let needed = state.reserved.checked_add(2).ok_or(())?;
        if state.events.len().checked_add(needed).ok_or(())? > Self::MAX_EDGES {
            return Err(());
        }
        state.events.try_reserve(needed).map_err(|_| ())?;
        state.reserved = needed;
        Ok(Arc::new(PortActivityToken {
            journal: Arc::clone(self),
            port,
            active_workers,
            activated: AtomicBool::new(false),
        }))
    }

    /// Wait for bounded profile storage after a reader has already received
    /// bytes. The reader keeps those bytes local and performs no mailbox
    /// publication until its activity token is admitted.
    pub(crate) async fn reserve_reader(
        self: &Arc<Self>,
        port: &Port,
        active_workers: &Arc<AtomicUsize>,
    ) -> Option<Arc<PortActivityToken>> {
        loop {
            let notified = self.capacity_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Ok(token) = self.reserve(port.clone(), Arc::clone(active_workers)) {
                return Some(token);
            }
            if self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .closed
            {
                return None;
            }
            notified.await;
        }
    }

    fn record(&self, state: &mut JournalState, port: &Port, active: bool) -> bool {
        if state.closed {
            return false;
        }
        if let Some((sequence, timestamp)) = self.timestamp.get().and_then(|source| source()) {
            debug_assert!(state.events.len() < state.events.capacity());
            state.events.push_back(PortProfileEdge {
                port: port.clone(),
                active,
                sequence,
                timestamp,
            });
            self.notify.notify_one();
            return true;
        }
        false
    }

    pub(crate) fn front(&self) -> Option<PortProfileEdge> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.events.front().map(|edge| PortProfileEdge {
            port: edge.port.clone(),
            active: edge.active,
            sequence: edge.sequence,
            timestamp: edge.timestamp,
        })
    }

    pub(crate) fn pop(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = state.events.pop_front();
        self.capacity_notify.notify_waiters();
    }

    /// Close the only table drain and retire every still-queued ordinal.
    /// Workers may retain this Arc after the table dies; `closed` prevents
    /// their later completion edges from capturing unconsumable ordinals.
    pub(crate) fn close_and_cancel(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.closed = true;
        self.capacity_notify.notify_waiters();
        while let Some(edge) = state.events.pop_front() {
            if let Some(cancel) = self.cancel.get() {
                cancel(edge.sequence);
            }
        }
    }
}

/// Two admitted event slots travel with one OS write until its worker ends.
pub(crate) struct PortActivityToken {
    journal: Arc<PortProfileJournal>,
    port: Port,
    active_workers: Arc<AtomicUsize>,
    activated: AtomicBool,
}

impl PortActivityToken {
    pub(crate) fn activate(&self) -> bool {
        assert!(
            !self.activated.swap(true, Ordering::AcqRel),
            "one selected port worker has one enqueue edge"
        );
        let mut state = self
            .journal
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let previous = self.active_workers.fetch_add(1, Ordering::AcqRel);
        state.reserved -= 1;
        if previous == 0 {
            self.journal.record(&mut state, &self.port, true)
        } else {
            false
        }
    }
}

impl Drop for PortActivityToken {
    fn drop(&mut self) {
        let mut state = self
            .journal
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.activated.load(Ordering::Acquire) {
            let previous = self.active_workers.fetch_sub(1, Ordering::AcqRel);
            assert!(previous > 0, "a selected port worker must be active");
            state.reserved -= 1;
            if previous == 1 {
                let _ = self.journal.record(&mut state, &self.port, false);
            }
        } else {
            state.reserved -= 2;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_term::VmIdentityDomain;

    #[test]
    fn selected_port_activity_retains_order_until_worker_finishes() {
        let domain = VmIdentityDomain::new();
        let port = domain.mint_port(1).expect("local port");
        let journal = PortProfileJournal::new(Arc::new(Notify::new()));
        let capture_order = Arc::new(std::sync::atomic::AtomicU64::new(0));
        journal.bind_timestamp(Arc::new(move || {
            let sequence = capture_order.fetch_add(1, Ordering::Relaxed);
            Some((
                sequence,
                TraceTimestampSnapshot::Now {
                    mega_seconds: 0,
                    seconds: 0,
                    microseconds: 0,
                },
            ))
        }));
        let active = Arc::new(AtomicUsize::new(0));
        let token = journal
            .reserve(port.clone(), Arc::clone(&active))
            .expect("reserve both transitions");
        let worker = Arc::clone(&token);
        token.activate();
        drop(token);
        assert!(
            journal
                .front()
                .is_some_and(|edge| edge.port == port && edge.active)
        );
        journal.pop();
        assert!(journal.front().is_none(), "worker still owns inactive edge");
        drop(worker);
        assert!(
            journal
                .front()
                .is_some_and(|edge| edge.port == port && !edge.active)
        );
        journal.pop();
        assert!(journal.front().is_none());
        assert_eq!(active.load(Ordering::Relaxed), 0);
    }
}
