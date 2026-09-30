//! Port identity generator.
//!
//! `PortIdGenerator` issues monotonically-increasing numeric port IDs. The
//! owning [`dreamvm_term::VmIdentityDomain`] turns those numbers into
//! provenance-bearing port terms; the counter has no node-name authority.

#[cfg(feature = "term-heap-kernel-migration")]
use std::collections::HashSet;
use std::sync::Arc;
#[cfg(feature = "term-heap-kernel-migration")]
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Default)]
struct SelectedLivePorts {
    ids: HashSet<u64>,
    reserved: usize,
    close_observer: Option<Arc<dyn Fn(u64) + Send + Sync>>,
}

/// Capacity for one unpublished port. Only its PortTable can publish it.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct SelectedPortLiveReservation {
    live: Option<Arc<Mutex<SelectedLivePorts>>>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedPortLiveReservation {
    pub(crate) fn commit(mut self, id: u64) {
        let live = self.live.take().expect("port reservation commits once");
        let mut state = live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.reserved -= 1;
        let inserted = state.ids.insert(id);
        assert!(inserted, "a port ID is published once");
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Drop for SelectedPortLiveReservation {
    fn drop(&mut self) {
        if let Some(live) = self.live.take() {
            let mut state = live
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.reserved -= 1;
        }
    }
}

/// Generator for local numeric port identifiers.
///
/// Clones share one atomic sequence, so every scheduler in a VM can allocate
/// from the same node-wide ID space while retaining its own port table.
///
/// OTP: port IDs on a single node are drawn from a strictly increasing
/// counter in `erl_port.c`. DREAM mirrors this with a simple `AtomicU64`.
#[derive(Clone)]
pub struct PortIdGenerator {
    next_id: Arc<AtomicU64>,
    #[cfg(feature = "term-heap-kernel-migration")]
    live: Arc<Mutex<SelectedLivePorts>>,
}

impl PortIdGenerator {
    /// Create a generator whose first issued ID is one.
    pub fn new() -> Self {
        Self {
            next_id: Arc::new(AtomicU64::new(1)),
            #[cfg(feature = "term-heap-kernel-migration")]
            live: Arc::new(Mutex::new(SelectedLivePorts::default())),
        }
    }

    /// Issue the next unique numeric port ID.
    ///
    /// Uses `Ordering::Relaxed` because uniqueness depends only on the atomic
    /// modification order; allocating an ID does not publish other state.
    pub fn next(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Observe the exact committed local port set across sibling tables.
    /// PortTable alone changes this index when a port becomes live or dies.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[must_use]
    pub fn selected_port_is_live(&self, id: u64) -> bool {
        self.live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .ids
            .contains(&id)
    }

    /// Count committed local port identities across all sibling tables.
    /// Unpublished reservations do not contribute.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[must_use]
    pub fn selected_port_count(&self) -> usize {
        self.live.lock().unwrap_or_else(std::sync::PoisonError::into_inner).ids.len()
    }

    /// Attach the VM receiver cleanup before any BEAM port can open.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn bind_selected_port_close_observer(&self, observer: Arc<dyn Fn(u64) + Send + Sync>) {
        let mut state = self
            .live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(
            state.close_observer.is_none(),
            "one VM binds one port close observer"
        );
        state.close_observer = Some(observer);
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn reserve_selected_port_live(
        &self,
    ) -> Result<SelectedPortLiveReservation, std::collections::TryReserveError> {
        let mut state = self
            .live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let additional = state.reserved + 1;
        state.ids.try_reserve(additional)?;
        state.reserved += 1;
        Ok(SelectedPortLiveReservation {
            live: Some(Arc::clone(&self.live)),
        })
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn retire_selected_port(&self, id: u64) {
        let (removed, observer) = {
            let mut state = self
                .live
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let removed = state.ids.remove(&id);
            (removed, state.close_observer.clone())
        };
        debug_assert!(removed, "only a live port can be retired");
        if removed && let Some(observer) = observer {
            observer(id);
        }
    }
}

impl Default for PortIdGenerator {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_and_increasing() {
        let id_gen = PortIdGenerator::new();
        let a = id_gen.next();
        let b = id_gen.next();
        let c = id_gen.next();
        assert!(a < b, "ids must be increasing");
        assert!(b < c, "ids must be increasing");
        assert_ne!(a, b);
        assert_ne!(b, c);
    }

    #[test]
    fn clones_share_one_id_sequence() {
        let first = PortIdGenerator::new();
        let second = first.clone();
        assert_eq!(first.next(), 1);
        assert_eq!(second.next(), 2);
        assert_eq!(first.next(), 3);
    }
}
