//! Selected port-task activity retained at the worker source.
//!
//! OTP records runnable-port edges at task enqueue and when the last task
//! leaves execution (`erl_port_task.c::enqueue_task` / `finalize_exec`). A
//! selected OS write can outlive its calling BEAM slot, so the worker keeps a
//! reservation for both possible edges until completion. The table drains the
//! source only after the scheduler admits delivery.

use std::collections::VecDeque;

#[cfg(not(loom))]
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
#[cfg(not(loom))]
use std::sync::{Arc, Mutex};

#[cfg(loom)]
use loom::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
#[cfg(loom)]
use loom::sync::{Arc, Mutex};

use std::sync::OnceLock;

use dreamvm_term::Port;
use dreamvm_trace::message::TraceTimestampSnapshot;
use tokio::sync::Notify;

pub type PortProfileReservation = PortActivityToken;

/// Existing source capture callback bound by the canonical port-table owner.
#[doc(hidden)]
pub type TimestampSource = dyn Fn() -> Option<(u64, TraceTimestampSnapshot)> + Send + Sync;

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

/// Driver callback byte totals for the original canonical port source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct PortIoSnapshot {
    /// Bytes accepted from driver output callbacks, excluding term messages.
    pub input: u64,
    /// Bytes accepted by driver command callbacks, including protocol envelopes.
    pub output: u64,
}

#[derive(Default)]
struct PortIoCounters {
    input: AtomicU64,
    output: AtomicU64,
}

/// The same exact port's operation admission shared with its native backing.
/// The table owns the journal drain; this source owns no membership or socket.
#[derive(Clone)]
#[doc(hidden)]
pub struct PortActivitySource {
    port: Port,
    journal: Arc<PortProfileJournal>,
    active_workers: Arc<AtomicUsize>,
    io: Arc<PortIoCounters>,
}

impl PortActivitySource {
    /// Create source accounting before any host effect or port publication.
    #[must_use]
    pub fn new(port: Port, journal: Arc<PortProfileJournal>) -> Self {
        Self {
            port,
            journal,
            active_workers: Arc::new(AtomicUsize::new(0)),
            io: Arc::new(PortIoCounters::default()),
        }
    }

    /// Borrow the original canonical port retained by this source.
    #[doc(hidden)]
    #[must_use]
    pub fn port(&self) -> &Port {
        &self.port
    }

    /// Compare the original source custody without replacing its accounting.
    #[must_use]
    pub fn same_source(&self, other: &Self) -> bool {
        self.port == other.port
            && Arc::ptr_eq(&self.journal, &other.journal)
            && Arc::ptr_eq(&self.active_workers, &other.active_workers)
            && Arc::ptr_eq(&self.io, &other.io)
    }

    /// Borrow the actual operation count used by both callback and reader tokens.
    #[must_use]
    pub fn active_workers(&self) -> Arc<AtomicUsize> {
        Arc::clone(&self.active_workers)
    }

    /// Observe this same source's accepted driver callback byte totals.
    #[must_use]
    pub fn io_snapshot(&self) -> PortIoSnapshot {
        PortIoSnapshot {
            input: self.io.input.load(Ordering::Relaxed),
            output: self.io.output.load(Ordering::Relaxed),
        }
    }

    /// Record one accepted byte-output callback before mailbox publication.
    pub fn record_driver_input(&self, bytes: usize) {
        self.io.input.fetch_add(bytes as u64, Ordering::Relaxed);
    }

    /// Record one accepted command, independently of its later host result.
    pub fn record_driver_output(&self, bytes: usize) {
        self.io.output.fetch_add(bytes as u64, Ordering::Relaxed);
    }

    /// Reserve the original enqueue and completion obligation before effects.
    ///
    /// # Errors
    /// Returns refusal without effects when the original journal is unavailable.
    #[allow(
        clippy::result_unit_err,
        reason = "source admission preserves the original operation on bounded storage refusal"
    )]
    pub fn reserve(&self) -> Result<Arc<PortActivityToken>, ()> {
        self.journal
            .reserve(self.port.clone(), Arc::clone(&self.active_workers))
    }

    /// Admit actual reader work while the reader retains its original bytes.
    /// Cancellation before activation releases both reserved edges.
    pub async fn reserve_reader(&self) -> Option<Arc<PortActivityToken>> {
        self.journal
            .reserve_reader(&self.port, &self.active_workers)
            .await
    }
}

/// One table-wide FIFO, shared by its selected OS workers.
#[doc(hidden)]
pub struct PortProfileJournal {
    // Derived only from queued edges under state; reserved credits are not edges.
    pending_edges: AtomicBool,
    state: Mutex<JournalState>,
    timestamp: OnceLock<std::sync::Arc<TimestampSource>>,
    cancel: OnceLock<std::sync::Arc<dyn Fn(u64) + Send + Sync>>,
    notify: std::sync::Arc<Notify>,
    capacity_notify: Notify,
}

impl PortProfileJournal {
    const MAX_EDGES: usize = 1024;

    /// Create the sole journal for one canonical port-table owner.
    #[must_use]
    pub fn new(notify: std::sync::Arc<Notify>) -> Arc<Self> {
        Arc::new(Self {
            pending_edges: AtomicBool::new(false),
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

    /// Bind the existing source capture authority exactly once.
    ///
    /// # Panics
    /// Panics when an owner attempts a second binding.
    pub fn bind_timestamp(&self, source: std::sync::Arc<TimestampSource>) {
        assert!(
            self.timestamp.set(source).is_ok(),
            "selected port profile timestamp source is bound once"
        );
    }

    /// Bind the existing ordinal cancellation authority exactly once.
    ///
    /// # Panics
    /// Panics when an owner attempts a second binding.
    pub fn bind_cancel(&self, callback: std::sync::Arc<dyn Fn(u64) + Send + Sync>) {
        assert!(
            self.cancel.set(callback).is_ok(),
            "port profile cancel is bound once"
        );
    }

    /// Reserve both possible edges before one operation effect.
    ///
    /// # Errors
    /// Returns refusal without publication when storage or the journal is unavailable.
    #[allow(
        clippy::result_unit_err,
        reason = "existing source admission returns an unchanged operation on bounded storage refusal"
    )]
    pub fn reserve(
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
            captured_activation: AtomicBool::new(false),
        }))
    }

    /// Wait for bounded profile storage after a reader has already received
    /// bytes. The reader keeps those bytes local and performs no mailbox
    /// publication until its activity token is admitted.
    pub async fn reserve_reader(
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

    fn record(
        &self,
        state: &mut JournalState,
        port: &Port,
        active: bool,
        captured: Option<&AtomicBool>,
    ) -> bool {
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
            self.pending_edges.store(true, Ordering::Release);
            if let Some(captured) = captured {
                captured.store(true, Ordering::Release);
            }
            self.notify.notify_one();
            return true;
        }
        false
    }

    /// Inspect the next original edge at the sole table drain.
    #[must_use]
    pub fn front(&self) -> Option<PortProfileEdge> {
        // A false snapshot may race publication. record() uses notify_one(),
        // retaining a permit for a later owner wait. A true snapshot still
        // rechecks the authoritative queue.
        if !self.pending_edges.load(Ordering::Acquire) {
            return None;
        }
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

    /// Consume the admitted original edge at the sole table drain.
    pub fn pop(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = state.events.pop_front();
        self.pending_edges
            .store(!state.events.is_empty(), Ordering::Release);
        self.capacity_notify.notify_waiters();
    }

    /// Close the only table drain and retire every still-queued ordinal.
    /// Workers may retain this Arc after the table dies; `closed` prevents
    /// their later completion edges from capturing unconsumable ordinals.
    pub fn close_and_cancel(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.closed = true;
        self.capacity_notify.notify_waiters();
        while let Some(edge) = state.events.pop_front() {
            self.pending_edges
                .store(!state.events.is_empty(), Ordering::Release);
            if let Some(cancel) = self.cancel.get() {
                cancel(edge.sequence);
            }
        }
    }
}

/// Two admitted event slots travel with one OS write until its worker ends.
#[doc(hidden)]
pub struct PortActivityToken {
    journal: Arc<PortProfileJournal>,
    port: Port,
    active_workers: Arc<AtomicUsize>,
    activated: AtomicBool,
    captured_activation: AtomicBool,
}

impl PortActivityToken {
    /// Whether this original activation published its edge before notification.
    #[doc(hidden)]
    #[must_use]
    pub fn captured_activation(&self) -> bool {
        self.captured_activation.load(Ordering::Acquire)
    }

    /// Publish enqueue once and retain the matching completion obligation.
    ///
    /// # Panics
    /// Panics if the same operation activates twice or its source capture
    /// callback panics.
    #[must_use]
    pub fn activate(&self) -> bool {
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
        let recorded = previous == 0
            && self.journal.record(
                &mut state,
                &self.port,
                true,
                Some(&self.captured_activation),
            );
        drop(state);
        // Returned capacity must reach a reader parked in `reserve_reader`;
        // without a recorded edge no `pop` will ever announce it.
        self.journal.capacity_notify.notify_waiters();
        recorded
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
                let _ = self.journal.record(&mut state, &self.port, false, None);
            }
        } else {
            state.reserved -= 2;
        }
        drop(state);
        self.journal.capacity_notify.notify_waiters();
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;
    use dreamvm_term::VmIdentityDomain;

    #[tokio::test]
    async fn released_reservations_wake_a_reader_parked_at_capacity() {
        let domain = VmIdentityDomain::new();
        let port = domain.mint_port(1).expect("local port");
        // No timestamp source is bound: profiling is off, so no edge is ever
        // recorded and capacity returns only through token release.
        let journal = PortProfileJournal::new(Arc::new(Notify::new()));
        let active = Arc::new(AtomicUsize::new(0));
        let mut held = Vec::new();
        while let Ok(token) = journal.reserve(port.clone(), Arc::clone(&active)) {
            held.push(token);
        }
        let reader = {
            let journal = Arc::clone(&journal);
            let port = port.clone();
            let active = Arc::clone(&active);
            tokio::spawn(async move { journal.reserve_reader(&port, &active).await.is_some() })
        };
        tokio::task::yield_now().await;
        assert!(!reader.is_finished(), "journal is at capacity");

        held.pop();

        let admitted = tokio::time::timeout(std::time::Duration::from_secs(2), reader)
            .await
            .expect("returned capacity wakes the parked reader")
            .expect("reader task");
        assert!(admitted);
    }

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
        assert!(token.activate());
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

#[cfg(all(test, not(loom)))]
#[path = "port_profile_behaviour.rs"]
mod behaviour;

#[cfg(all(test, target_os = "linux", not(loom)))]
#[path = "port_profile_perf.rs"]
mod perf;
