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
