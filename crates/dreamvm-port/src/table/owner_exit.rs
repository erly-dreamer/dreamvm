//! Owner-exit receipts, port monitor-down staging, and trace monitor-down retention.

use super::*;

/// The DOWN object of a `port` monitor: what appears in the fourth position of
/// `{'DOWN', Ref, port, Object, Reason}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortDownObject {
    /// A by-handle monitor: the object is the port itself.
    Handle(DreamPort),
    /// A by-name monitor: the object is `{Name, node()}`, not the bare port
    /// (mirroring a by-name process monitor). The node is the local node,
    /// supplied by the delivery site when it builds the term.
    Name(AtomIndex),
}

/// Scalar retirement fence for one original owner-exit Home operation.
/// It holds no reason, result, process word, or table authority.
#[doc(hidden)]
#[derive(Clone)]
pub struct PortOwnerExitReceipt(Arc<PortOwnerExitReceiptState>);

struct PortOwnerExitReceiptState {
    settled: std::sync::atomic::AtomicU8,
    released: std::sync::atomic::AtomicBool,
    source_notify: Arc<Notify>,
    target_notify: std::sync::Mutex<Option<Arc<Notify>>>,
    wake_incident: std::sync::Mutex<Option<Box<dyn std::any::Any + Send>>>,
}

impl Drop for PortOwnerExitReceiptState {
    fn drop(&mut self) {
        // A withdrawn source can no longer absorb the observer incident. Never
        // unwind from the acknowledgement token's destructor a second time.
        if let Some(incident) = self
            .wake_incident
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            && let Err(replacement) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
        {
            std::mem::forget(replacement);
        }
    }
}

impl std::fmt::Debug for PortOwnerExitReceipt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PortOwnerExitReceipt")
            .finish_non_exhaustive()
    }
}

impl PortOwnerExitReceipt {
    /// Admit the scalar fence before transferring the original Home request.
    #[must_use]
    pub fn new(source_notify: Arc<Notify>) -> Self {
        Self(Arc::new(PortOwnerExitReceiptState {
            settled: std::sync::atomic::AtomicU8::new(0),
            released: std::sync::atomic::AtomicBool::new(false),
            source_notify,
            target_notify: std::sync::Mutex::new(None),
            wake_incident: std::sync::Mutex::new(None),
        }))
    }

    /// Bind the original target wake before its accepted close callback.
    ///
    /// # Panics
    /// Panics if a retained operation is moved to a different table Home.
    pub fn bind_target(&self, notify: &Arc<Notify>) {
        let mut target = self
            .0
            .target_notify
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(previous) = target.as_ref() {
            assert!(
                Arc::ptr_eq(previous, notify),
                "owner exit retains its original Home"
            );
        } else {
            *target = Some(Arc::clone(notify));
        }
    }

    /// Record effect completion or source withdrawal after all target loans.
    pub fn settle(&self) {
        if self
            .0
            .settled
            .compare_exchange(
                0,
                1,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .is_ok()
        {
            if let Err(incident) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.0.source_notify.notify_one();
            })) {
                *self
                    .0
                    .wake_incident
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(incident);
            }
            // Publish completion only after retaining any wake incident. An
            // early wake observes Pending and uses the existing terminal retry.
            self.0
                .settled
                .store(2, std::sync::atomic::Ordering::Release);
        }
    }

    /// Withdraw the first wake incident into the original terminal off-lease.
    ///
    /// # Errors
    /// Returns the original observer panic after effect acknowledgement.
    pub fn take_wake_incident(&self) -> std::thread::Result<()> {
        self.0
            .wake_incident
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .map_or(Ok(()), Err)
    }

    /// Whether the original target has completed its effect and retirement.
    #[must_use]
    pub fn is_settled(&self) -> bool {
        self.0.settled.load(std::sync::atomic::Ordering::Acquire) == 2
    }

    /// Release Port DOWN only after the original process fanout is committed.
    pub fn release_downs(&self) {
        self.0
            .released
            .store(true, std::sync::atomic::Ordering::Release);
        let target = self
            .0
            .target_notify
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(target) = target {
            target.notify_one();
        }
    }

    /// Whether process death publication has preceded this Port DOWN.
    #[must_use]
    pub fn downs_released(&self) -> bool {
        self.0.released.load(std::sync::atomic::Ordering::Acquire)
    }
}

/// A pending `port` monitor DOWN queued when a monitored port terminates,
/// drained by the scheduler and delivered to `observer` as
/// `{'DOWN', mref, port, object, reason}`.
#[derive(Debug, Clone)]
pub struct PortMonitorDown {
    /// The monitoring process to notify.
    pub observer: DreamPid,
    /// The monitor reference (the DOWN's `Ref`).
    pub mref: DreamRef,
    /// The DOWN object (port handle, or `{Name, Node}` for a by-name monitor).
    pub object: PortDownObject,

    /// Immutable reason retained independently of the exiting owner's heap.
    pub reason: OwnedTerm,
    /// Original owner-death publication fence, absent for ordinary close.
    pub owner_exit_receipt: Option<PortOwnerExitReceipt>,
}

impl PortMonitorDown {
    /// Retire one committed DOWN source after its destination publication.
    ///
    /// # Errors
    ///
    /// Returns a contained panic payload if retiring the retained reason panics.
    pub fn retire(self) -> std::thread::Result<()> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self)))
    }
}

/// The original close's detached monitor suffix and original FIFO seats.
/// This token never grants notification publication to a different table.
#[doc(hidden)]
#[must_use = "retained DOWNs must restore to their original queue or retire offloan"]
pub struct PreparedPortTraceMonitorDownRetention {
    pub(super) credits: Arc<AtomicUsize>,
    pub(super) prepared_count: usize,
    pub(super) reserved_count: usize,
    pub(super) downs: Vec<PortMonitorDown>,
}

impl PreparedPortTraceMonitorDownRetention {
    pub(super) fn release_credit(&mut self) {
        let reserved = std::mem::take(&mut self.reserved_count);
        if reserved != 0 {
            let previous = self.credits.fetch_sub(reserved, Ordering::AcqRel);
            assert!(
                previous >= reserved,
                "original DOWN queue credit is consumed once"
            );
        }
    }

    /// Qualify the same original owner-exit completion on the retained suffix.
    pub fn fence_owner_exit(&mut self, receipt: &PortOwnerExitReceipt) {
        for down in &mut self.downs {
            down.owner_exit_receipt = Some(receipt.clone());
        }
    }

    /// Retire every original source independently after all table loans.
    ///
    /// # Errors
    /// Returns the first incident after attempting every source retirement.
    pub fn retire(mut self) -> std::thread::Result<()> {
        self.release_credit();
        let mut first = None;
        for down in self.downs.drain(..) {
            if let Err(incident) = down.retire() {
                if first.is_none() {
                    first = Some(incident);
                } else if let Err(secondary) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                {
                    std::mem::forget(secondary);
                }
            }
        }
        first.map_or(Ok(()), Err)
    }
}

impl Drop for PreparedPortTraceMonitorDownRetention {
    fn drop(&mut self) {
        self.release_credit();
    }
}

impl PortTable {
    /// Refuse one linked setup backing preparation after the host effect.
    #[cfg(any(test, feature = "fault-inject"))]
    #[doc(hidden)]
    pub fn fail_next_linked_backing_preparation_for_test(&mut self) {
        self.fail_next_linked_backing_preparation = true;
    }

    /// Reject the next selected monitor-DOWN reserve before close mutation.
    #[cfg(any(test, feature = "fault-inject"))]
    #[doc(hidden)]
    pub fn fail_next_monitor_down_reservation_for_test(&mut self) {
        self.fail_next_monitor_down_reservation = true;
    }

    /// Observe whether the original injected DOWN reservation refusal is unspent.
    #[cfg(feature = "fault-inject")]
    #[doc(hidden)]
    #[must_use]
    pub fn monitor_down_reservation_failure_pending_for_test(&self) -> bool {
        self.fail_next_monitor_down_reservation
    }

    /// Whether one queued selected port-monitor DOWN has this exact ref.
    ///
    /// The query validates only scalar identity and leaves the source in its
    /// guarded FIFO for a later prepared demonitor or ordinary publication.
    #[doc(hidden)]
    pub fn has_pending_monitor_down(&self, mref: &DreamRef) -> Result<bool, PortIdentityError> {
        self.require_local_ref(mref)?;
        Ok(self
            .pending_monitor_downs
            .iter()
            .any(|down| &down.mref == mref))
    }

    /// Move every monitor on a terminating port into the pending-DOWN queue.
    ///
    /// Called by each port-removal path as the port dies. `port` is the port's
    /// VM-owned handle, used as the DOWN object for by-handle monitors; by-name
    /// monitors carry their own `{Name, Node}`. `reason` is the death reason
    /// that removal path carries; it is retained independently because the
    /// owner-exit path's process heap is dropped before the scheduler delivers
    /// the DOWN. The scheduler later drains
    /// [`Self::pending_monitor_downs`] and delivers the DOWNs.
    pub(super) fn drain_monitors_to_downs_canonical(
        &mut self,
        port_id: u64,
        port: &DreamPort,
        reason: &RetainedPortMonitorReason,
    ) -> Option<crate::port_id::SelectedPortLiveRetirement> {
        let observer = self.id_gen.withdraw_selected_port(port_id);
        self.drain_monitors_with_retirement(port_id, port, reason, observer)
    }

    pub(super) fn drain_monitors_with_retirement(
        &mut self,
        port_id: u64,
        port: &DreamPort,
        reason: &RetainedPortMonitorReason,
        observer: Option<crate::port_id::SelectedPortLiveRetirement>,
    ) -> Option<crate::port_id::SelectedPortLiveRetirement> {
        let Some(monitors) = self.monitored_by.remove(&port_id) else {
            return observer;
        };
        for m in monitors {
            let object = match m.name {
                Some(name) => PortDownObject::Name(name),
                None => PortDownObject::Handle(port.clone()),
            };
            self.pending_monitor_downs.push_back(PortMonitorDown {
                owner_exit_receipt: None,
                observer: m.observer,
                mref: m.mref,
                object,
                reason: reason.clone(),
            });
        }
        observer
    }

    /// Reserve exact selected pending-DOWN storage before port mutation.
    pub(super) fn reserve_selected_monitor_downs(
        &mut self,
        additional: usize,
    ) -> Result<(), PortIdentityError> {
        #[cfg(any(test, feature = "fault-inject"))]
        if std::mem::take(&mut self.fail_next_monitor_down_reservation) {
            return Err(PortIdentityError::Storage);
        }
        let admitted = self
            .pending_monitor_down_credits
            .load(Ordering::Acquire)
            .checked_add(additional)
            .ok_or(PortIdentityError::Storage)?;
        self.pending_monitor_downs
            .try_reserve(admitted)
            .map_err(|_| PortIdentityError::Storage)
    }

    /// Reserve retained storage for the original close's exact monitor cohort.
    /// No table, monitor or notification mutation occurs on refusal.
    ///
    /// # Errors
    /// Returns the original identity or allocation refusal.
    #[doc(hidden)]
    pub fn prepare_trace_monitor_down_retention(
        &self,
        port: &DreamPort,
    ) -> Result<PreparedPortTraceMonitorDownRetention, PortIdentityError> {
        let key = self.require_local_port(port)?;
        let count = self.monitored_by.get(&key).map_or(0, Vec::len);
        self.pending_monitor_down_credits
            .load(Ordering::Acquire)
            .checked_add(count)
            .ok_or(PortIdentityError::Storage)?;
        let mut downs = Vec::new();
        downs
            .try_reserve_exact(count)
            .map_err(|_| PortIdentityError::Storage)?;
        Ok(PreparedPortTraceMonitorDownRetention {
            credits: Arc::clone(&self.pending_monitor_down_credits),
            prepared_count: count,
            reserved_count: 0,
            downs,
        })
    }

    /// Move only the same synchronous close's pending-DOWN suffix.
    /// Each withdrawn slot remains reserved in the same original queue.
    ///
    /// # Panics
    /// Panics if the original suffix, queue or preadmitted capacity was lost.
    #[doc(hidden)]
    pub fn withdraw_trace_monitor_down_suffix(
        &mut self,
        checkpoint: usize,
        retained: &mut PreparedPortTraceMonitorDownRetention,
    ) {
        assert!(Arc::ptr_eq(
            &retained.credits,
            &self.pending_monitor_down_credits
        ));
        assert!(retained.downs.is_empty() && retained.reserved_count == 0);
        assert!(checkpoint <= self.pending_monitor_downs.len());
        assert_eq!(
            self.pending_monitor_downs.len() - checkpoint,
            retained.prepared_count
        );
        assert!(retained.prepared_count <= retained.downs.capacity());
        let previous = retained
            .credits
            .fetch_add(retained.prepared_count, Ordering::AcqRel);
        assert!(
            previous.checked_add(retained.prepared_count).is_some(),
            "close queue credit was preadmitted"
        );
        retained.reserved_count = retained.prepared_count;
        while self.pending_monitor_downs.len() > checkpoint {
            retained.downs.push(
                self.pending_monitor_downs
                    .pop_back()
                    .expect("same close suffix"),
            );
        }
        retained.downs.reverse();
    }

    /// Restore the original close's DOWNs using their original queue credit.
    /// Every other producer reserves around these outstanding physical seats.
    ///
    /// # Panics
    /// Panics if the original queue, suffix or admitted capacity was lost.
    #[doc(hidden)]
    pub fn restore_trace_monitor_down_suffix(
        &mut self,
        retained: &mut PreparedPortTraceMonitorDownRetention,
    ) {
        assert!(Arc::ptr_eq(
            &retained.credits,
            &self.pending_monitor_down_credits
        ));
        assert_eq!(retained.reserved_count, retained.downs.len());
        assert!(
            self.pending_monitor_downs.capacity() - self.pending_monitor_downs.len()
                >= retained.downs.len()
        );
        retained.release_credit();
        self.pending_monitor_downs.extend(retained.downs.drain(..));
    }

    /// Capture the original pending-DOWN suffix boundary before owner close.
    #[doc(hidden)]
    #[must_use]
    pub fn monitor_down_checkpoint(&self) -> usize {
        self.pending_monitor_downs.len()
    }

    /// Fence only DOWNs appended by the same synchronous close callback.
    ///
    /// # Panics
    /// Panics if the original FIFO checkpoint has been withdrawn concurrently.
    #[doc(hidden)]
    pub fn fence_owner_exit_downs(&mut self, checkpoint: usize, receipt: &PortOwnerExitReceipt) {
        assert!(checkpoint <= self.pending_monitor_downs.len());
        for down in self.pending_monitor_downs.iter_mut().skip(checkpoint) {
            down.owner_exit_receipt = Some(receipt.clone());
        }
    }

    /// Borrow the selected pending-DOWN FIFO without withdrawing a source.
    ///
    /// The consumer may inspect and prepare the front, then commit that exact
    /// source allocation-free. Dropping this guard leaves every uncommitted
    /// source in original order.
    #[doc(hidden)]
    pub fn guard_monitor_downs(&mut self) -> GuardedPortMonitorDowns<'_> {
        GuardedPortMonitorDowns {
            pending: &mut self.pending_monitor_downs,
        }
    }

    pub(super) fn retain_first_incident(
        first: &mut Option<Box<dyn std::any::Any + Send>>,
        result: std::thread::Result<()>,
    ) {
        if let Err(incident) = result {
            if first.is_none() {
                *first = Some(incident);
            } else if let Err(secondary) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
            {
                std::mem::forget(secondary);
            }
        }
    }

    /// Retire every queued monitor DOWN during committed whole-VM shutdown.
    ///
    /// Global halt suppresses process notification, but the immutable reason
    /// owners already queued by earlier port deaths must still be destroyed
    /// under containment before the port table itself is released.
    #[doc(hidden)]
    pub fn shutdown_retire_monitor_downs(&mut self) -> Option<Box<dyn std::any::Any + Send>> {
        let mut incident = None;
        while let Some(down) = self.pending_monitor_downs.pop_front() {
            Self::retain_first_incident(&mut incident, down.retire());
        }
        incident
    }

    /// Drop a queued-but-undelivered DOWN for `mref` (`demonitor(Ref, [flush])`).
    ///
    /// Returns `true` if an entry was removed. A monitored port that dies moves
    /// its DOWN out of the port's observer set and into the pending-delivery
    /// queue in one step, so between the death and the scheduler's delivery the
    /// DOWN is in neither the observer set ([`Self::remove_port_monitor`]) nor
    /// the observer's mailbox. `[flush]` sweeps all three places, so it discards
    /// the DOWN whichever window it lands in.
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalRef` if `mref` is not local to this
    /// table's identity domain.
    pub fn discard_pending_monitor_down(
        &mut self,
        mref: &DreamRef,
    ) -> Result<bool, PortIdentityError> {
        {
            let Some(down) = self.take_pending_monitor_down(mref)? else {
                return Ok(false);
            };
            down.retire()
                .map(|()| true)
                .map_err(|_| PortIdentityError::Storage)
        }
    }

    /// Withdraw one selected queued DOWN for a demonitor flush.
    ///
    /// Unlike the default discard-only boundary, this selected method returns
    /// the exact source so its retained reason can be retired outside
    /// port-table authority and under the caller's containment discipline.
    /// Removal is allocation-free and preserves the order of every other
    /// pending notification.
    #[doc(hidden)]
    pub fn take_pending_monitor_down(
        &mut self,
        mref: &DreamRef,
    ) -> Result<Option<PortMonitorDown>, PortIdentityError> {
        self.require_local_ref(mref)?;
        let Some(position) = self
            .pending_monitor_downs
            .iter()
            .position(|down| &down.mref == mref)
        else {
            return Ok(None);
        };
        Ok(self.pending_monitor_downs.remove(position))
    }
}
