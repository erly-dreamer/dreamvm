//! Port identity generator.
//!
//! `PortIdGenerator` issues monotonically-increasing numeric port IDs. The
//! owning [`dreamvm_term::VmIdentityDomain`] turns those numbers into
//! provenance-bearing port terms; the counter has no node-name authority.

use std::collections::HashMap;
use std::sync::Arc;

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Clone, Copy, PartialEq, Eq)]
enum SelectedPortPhase {
    Live,
    Closing,
}

struct SelectedLivePort {
    parallelism: bool,
    phase: SelectedPortPhase,
    home: usize,
    port: dreamvm_term::Port,
    links: Vec<dreamvm_term::Pid>,
    reserved_links: usize,
}

struct SelectedLivePorts {
    ids: HashMap<u64, SelectedLivePort>,
    reserved: usize,
    max_ports: u32,
    close_observer: Option<Arc<dyn Fn(u64) + Send + Sync>>,
}

impl Default for SelectedLivePorts {
    fn default() -> Self {
        Self {
            ids: HashMap::new(),
            reserved: 0,
            max_ports: crate::PortTable::DEFAULT_MAX_PORTS,
            close_observer: None,
        }
    }
}

/// Capacity for one unpublished port. Only its PortTable can publish it.
pub(crate) struct SelectedPortLiveReservation {
    parallelism: bool,
    home: usize,
    live: Option<Arc<Mutex<SelectedLivePorts>>>,
    links: Vec<dreamvm_term::Pid>,
}

impl SelectedPortLiveReservation {
    pub(crate) fn with_parallelism(mut self, parallelism: bool) -> Self {
        self.parallelism = parallelism;
        self
    }

    pub(crate) fn commit(mut self, id: u64, port: &dreamvm_term::Port, owner: &dreamvm_term::Pid) {
        let live = self.live.take().expect("port reservation commits once");
        let mut state = live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.reserved -= 1;
        self.links.push(owner.clone());
        let displaced = state.ids.insert(
            id,
            SelectedLivePort {
                parallelism: self.parallelism,
                phase: SelectedPortPhase::Live,
                home: self.home,
                port: port.clone(),
                links: std::mem::take(&mut self.links),
                reserved_links: 0,
            },
        );
        assert!(displaced.is_none(), "a port ID is published once");
    }
}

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

#[repr(align(64))]
struct CacheAligned<T>(T);

impl<T> std::ops::Deref for CacheAligned<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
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
    next_id: Arc<CacheAligned<AtomicU64>>,

    live: Arc<Mutex<SelectedLivePorts>>,
}

impl PortIdGenerator {
    /// Create a generator whose first issued ID is one.
    pub fn new() -> Self {
        Self {
            next_id: Arc::new(CacheAligned(AtomicU64::new(1))),

            live: Arc::new(Mutex::new(SelectedLivePorts::default())),
        }
    }

    /// Issue the next unique numeric port ID.
    ///
    /// Uses `Ordering::Relaxed` because uniqueness depends only on the atomic
    /// modification order; allocating an ID does not publish other state.
    ///
    /// # Panics
    ///
    /// Panics after the canonical 60-bit Port identity sequence is exhausted.
    pub fn next(&self) -> u64 {
        self.try_next()
            .expect("canonical Port identity sequence exhausted")
    }

    /// Consume one nonwrapping numeric ID from the canonical sequence.
    /// Exhaustion leaves the sequence terminal; consumed IDs are not reused.
    #[doc(hidden)]
    pub fn try_next(&self) -> Option<u64> {
        self.next_id
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| {
                (id < (1_u64 << 60)).then(|| id + 1)
            })
            .ok()
    }

    /// Borrow the scheduler hint from the same canonical committed seat.
    pub(crate) fn selected_port_parallelism(&self, id: u64) -> Option<bool> {
        self.live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .ids
            .get(&id)
            .map(|row| row.parallelism)
    }

    /// Observe the exact committed local port set across sibling tables.
    /// PortTable alone changes this index when a port becomes live or dies.
    #[must_use]
    pub fn selected_port_is_live(&self, id: u64) -> bool {
        self.live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .ids
            .get(&id)
            .is_some_and(|row| row.phase == SelectedPortPhase::Live)
    }

    /// Observe the immutable original table home of an exact committed Port.
    /// Unpublished reservations and foreign or sealed identities have no route.
    #[doc(hidden)]
    #[must_use]
    pub fn selected_port_home(
        &self,
        port: &dreamvm_term::Port,
        domain: &dreamvm_term::VmIdentityDomain,
    ) -> Option<usize> {
        let id = port.local_parts(domain)?;
        let state = self
            .live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state
            .ids
            .get(&id)
            .filter(|row| {
                row.phase == SelectedPortPhase::Live
                    && row.port.local_parts(domain).is_some()
                    && &row.port == port
            })
            .map(|row| row.home)
    }

    pub(crate) fn selected_port_home_and_parallelism(
        &self,
        port: &dreamvm_term::Port,
        domain: &dreamvm_term::VmIdentityDomain,
    ) -> Option<(usize, bool)> {
        let id = port.local_parts(domain)?;
        let state = self
            .live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state
            .ids
            .get(&id)
            .filter(|row| {
                row.phase == SelectedPortPhase::Live
                    && row.port.local_parts(domain).is_some()
                    && &row.port == port
            })
            .map(|row| (row.home, row.parallelism))
    }

    /// Borrow the original Home for an exact name transaction or Info query,
    /// including the Closing row retained by its sole retirement token.
    pub(crate) fn selected_port_name_home(
        &self,
        port: &dreamvm_term::Port,
        domain: &dreamvm_term::VmIdentityDomain,
    ) -> Option<usize> {
        let id = port.local_parts(domain)?;
        let state = self
            .live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state
            .ids
            .get(&id)
            .filter(|row| &row.port == port)
            .map(|row| row.home)
    }

    /// Count committed local port identities across all sibling tables.
    /// Unpublished reservations do not contribute.
    #[must_use]
    pub fn selected_port_count(&self) -> usize {
        self.live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .ids
            .len()
    }

    /// Snapshot exact committed identities without borrowing sibling tables.
    pub(crate) fn selected_port_identities(
        &self,
    ) -> Result<Vec<dreamvm_term::Port>, crate::PortIdentityError> {
        let state = self
            .live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let live = state.ids.values();
        let mut ports = Vec::new();
        ports
            .try_reserve(live.clone().count())
            .map_err(|_| crate::PortIdentityError::Storage)?;
        ports.extend(live.map(|row| row.port.clone()));
        Ok(ports)
    }

    pub(crate) fn selected_max_ports(&self) -> u32 {
        self.live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .max_ports
    }

    pub(crate) fn set_selected_max_ports(&self, limit: u32) {
        self.live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .max_ports = limit;
    }

    pub(crate) fn selected_at_port_limit(&self) -> bool {
        let state = self
            .live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.ids.len().saturating_add(state.reserved) >= state.max_ports as usize
    }

    /// Attach the VM receiver cleanup before any BEAM port can open.
    ///
    /// # Panics
    ///
    /// Panics if this VM already has a port close observer.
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

    pub(crate) fn prepare_selected_port_link(
        &self,
        id: u64,
        port: &dreamvm_term::Port,
        target: &dreamvm_term::Pid,
    ) -> Result<PreparedSelectedPortLink, crate::PortIdentityError> {
        let mut state = self
            .live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let row = state
            .ids
            .get_mut(&id)
            .filter(|row| row.phase == SelectedPortPhase::Live && &row.port == port)
            .ok_or(crate::PortIdentityError::NonLocalPort)?;
        let additional = row
            .reserved_links
            .checked_add(1)
            .ok_or(crate::PortIdentityError::Storage)?;
        row.links
            .try_reserve(additional)
            .map_err(|_| crate::PortIdentityError::Storage)?;
        row.reserved_links = additional;
        Ok(PreparedSelectedPortLink {
            live: Arc::clone(&self.live),
            id,
            port: port.clone(),
            target: target.clone(),
            pending: true,
        })
    }
    pub(crate) fn selected_port_linked_to(&self, id: u64, target: &dreamvm_term::Pid) -> bool {
        self.live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .ids
            .get(&id)
            .is_some_and(|row| row.phase == SelectedPortPhase::Live && row.links.contains(target))
    }
    pub(crate) fn unlink_selected_port(&self, id: u64, target: &dreamvm_term::Pid) -> bool {
        let mut state = self
            .live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(row) = state
            .ids
            .get_mut(&id)
            .filter(|row| row.phase == SelectedPortPhase::Live)
        else {
            return false;
        };
        let Some(index) = row.links.iter().position(|pid| pid == target) else {
            return false;
        };
        row.links.remove(index);
        true
    }
    pub(crate) fn selected_port_identity(&self, id: u64) -> Option<dreamvm_term::Port> {
        self.live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .ids
            .get(&id)
            .filter(|row| row.phase == SelectedPortPhase::Live)
            .map(|row| row.port.clone())
    }
    pub(crate) fn selected_port_links(
        &self,
        id: u64,
    ) -> Result<Vec<dreamvm_term::Pid>, crate::PortIdentityError> {
        let state = self
            .live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(row) = state
            .ids
            .get(&id)
            .filter(|row| row.phase == SelectedPortPhase::Live)
        else {
            return Ok(Vec::new());
        };
        let mut links = Vec::new();
        links
            .try_reserve_exact(row.links.len())
            .map_err(|_| crate::PortIdentityError::Storage)?;
        links.extend(row.links.iter().cloned());
        Ok(links)
    }

    pub(crate) fn reserve_selected_port_live(
        &self,
        home: usize,
    ) -> Result<SelectedPortLiveReservation, crate::ResidentPortOpenError> {
        let mut links = Vec::new();
        links
            .try_reserve_exact(1)
            .map_err(|_| crate::ResidentPortOpenError::SystemLimit)?;
        let mut state = self
            .live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.ids.len().saturating_add(state.reserved) >= state.max_ports as usize {
            return Err(crate::ResidentPortOpenError::SystemLimit);
        }
        let additional = state
            .reserved
            .checked_add(1)
            .ok_or(crate::ResidentPortOpenError::SystemLimit)?;
        state
            .ids
            .try_reserve(additional)
            .map_err(|_| crate::ResidentPortOpenError::SystemLimit)?;
        state.reserved = additional;
        Ok(SelectedPortLiveReservation {
            parallelism: false,
            home,
            live: Some(Arc::clone(&self.live)),
            links,
        })
    }

    pub(crate) fn retire_selected_port(&self, id: u64) {
        if let Some(observer) = self.withdraw_selected_port(id)
            && let Err(incident) = observer.notify()
        {
            std::panic::resume_unwind(incident);
        }
    }

    /// Validate the prepared driver graph and withdraw under the same lock
    /// used by an independently delivered controlling-process grant.
    pub(crate) fn withdraw_driver_port(
        &self,
        id: u64,
        port: &dreamvm_term::Port,
        links: &[dreamvm_term::Pid],
        connected: &dreamvm_term::Pid,
        owner_is_current: impl FnOnce() -> bool,
    ) -> Option<SelectedPortLiveRetirement> {
        let mut state = self
            .live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let observer = state.close_observer.clone();
        let row = state.ids.get_mut(&id)?;
        if row.phase != SelectedPortPhase::Live
            || &row.port != port
            || !row
                .links
                .iter()
                .filter(|pid| *pid != connected)
                .eq(links.iter())
            || !owner_is_current()
        {
            return None;
        }
        row.links.retain(|pid| pid != connected);
        row.phase = SelectedPortPhase::Closing;
        Some(SelectedPortLiveRetirement {
            id,
            port: row.port.clone(),
            live: Arc::clone(&self.live),
            observer,
        })
    }

    pub(crate) fn withdraw_selected_port(&self, id: u64) -> Option<SelectedPortLiveRetirement> {
        let mut state = self
            .live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let observer = state.close_observer.clone();
        let row = state.ids.get_mut(&id)?;
        assert!(
            row.phase == SelectedPortPhase::Live,
            "only the original Live row withdraws once"
        );
        row.phase = SelectedPortPhase::Closing;
        Some(SelectedPortLiveRetirement {
            id,
            port: row.port.clone(),
            live: Arc::clone(&self.live),
            observer,
        })
    }
}

/// Sole cleanup token retaining an exact original Closing Port name route.
#[doc(hidden)]
pub struct SelectedPortLiveRetirement {
    id: u64,
    port: dreamvm_term::Port,
    live: Arc<Mutex<SelectedLivePorts>>,
    observer: Option<Arc<dyn Fn(u64) + Send + Sync>>,
}

impl SelectedPortLiveRetirement {
    pub(crate) fn notify_observer(&mut self) -> std::thread::Result<()> {
        let Some(observer) = self.observer.take() else {
            return Ok(());
        };
        let mut first =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| observer(self.id))).err();
        if let Err(incident) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(observer)))
        {
            if first.is_none() {
                first = Some(incident);
            } else if let Err(secondary) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
            {
                std::mem::forget(secondary);
            }
        }
        first.map_or(Ok(()), Err)
    }
    pub(crate) fn notify(mut self) -> std::thread::Result<()> {
        self.notify_observer()
    }
}

impl Drop for SelectedPortLiveRetirement {
    fn drop(&mut self) {
        let removed = {
            let mut state = self
                .live
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert!(
                state.ids.get(&self.id).is_some_and(
                    |row| row.phase == SelectedPortPhase::Closing && row.port == self.port
                ),
                "the original cleanup token retains its exact Closing row"
            );
            state.ids.remove(&self.id)
        };
        drop(removed);
    }
}

impl dreamvm_resources::port_membership::SelectedPortMembership for PortIdGenerator {
    fn is_live(&self, id: u64) -> bool {
        self.selected_port_is_live(id)
    }
    fn linked_ports(&self, owner: &dreamvm_term::Pid) -> Result<Vec<dreamvm_term::Port>, ()> {
        let state = self
            .live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut ports = Vec::new();
        for row in state.ids.values() {
            if row.phase == SelectedPortPhase::Live && row.links.contains(owner) {
                ports.try_reserve(1).map_err(|_| ())?;
                ports.push(row.port.clone());
            }
        }
        Ok(ports)
    }
}

pub(crate) struct PreparedSelectedPortLink {
    live: Arc<Mutex<SelectedLivePorts>>,
    id: u64,
    port: dreamvm_term::Port,
    target: dreamvm_term::Pid,
    pending: bool,
}
impl PreparedSelectedPortLink {
    pub(crate) fn commit_target_owner(
        &mut self,
        add_link: bool,
        created: &mut bool,
        update: &mut dyn FnMut() -> bool,
    ) -> bool {
        if !self.pending {
            return false;
        }
        let mut state = self
            .live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(row) = state
            .ids
            .get_mut(&self.id)
            .filter(|row| row.phase == SelectedPortPhase::Live && row.port == self.port)
        else {
            return false;
        };
        if !update() {
            return false;
        }
        row.reserved_links -= 1;
        *created = add_link && !row.links.contains(&self.target);
        if *created {
            row.links.push(self.target.clone());
        }
        self.pending = false;
        true
    }

    pub(crate) fn commit(mut self) -> bool {
        let mut state = self
            .live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let row = state
            .ids
            .get_mut(&self.id)
            .filter(|row| row.phase == SelectedPortPhase::Live && row.port == self.port)
            .expect("prepared original port link retains its live identity");
        row.reserved_links -= 1;
        let created = !row.links.contains(&self.target);
        if created {
            row.links.push(self.target.clone());
        }
        self.pending = false;
        created
    }
}
pub(crate) struct PreparedClassicOwnerLink {
    pub(crate) link: PreparedSelectedPortLink,
    pub(crate) old_owner: dreamvm_term::Pid,
}
impl dreamvm_resources::inet_control::SelectedInetOwnerLinkTransfer for PreparedClassicOwnerLink {
    fn commit_with_owner(&mut self, set_owner: &mut dyn FnMut() -> bool) -> bool {
        let transfer = self;
        let mut state = transfer
            .link
            .live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(row) = state
            .ids
            .get_mut(&transfer.link.id)
            .filter(|row| row.phase == SelectedPortPhase::Live && row.port == transfer.link.port)
        else {
            return false;
        };
        if !set_owner() {
            return false;
        }
        row.reserved_links -= 1;
        if !row.links.contains(&transfer.link.target) {
            row.links.push(transfer.link.target.clone());
        }
        if transfer.old_owner != transfer.link.target {
            row.links.retain(|pid| pid != &transfer.old_owner);
        }
        transfer.link.pending = false;
        true
    }
}

impl Drop for PreparedSelectedPortLink {
    fn drop(&mut self) {
        if self.pending {
            let mut state = self
                .live
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(row) = state
                .ids
                .get_mut(&self.id)
                .filter(|row| row.port == self.port)
            {
                row.reserved_links -= 1;
            }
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
    fn closing_index_retains_queries_without_new_graph_admission() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let owner = domain.mint_pid(1, 0).unwrap();
        let ids = PortIdGenerator::new();
        let id = ids.next();
        let port = domain.mint_port(id).unwrap();
        ids.reserve_selected_port_live(7)
            .unwrap()
            .commit(id, &port, &owner);
        let retirement = ids.withdraw_selected_port(id).unwrap();
        assert!(!ids.selected_port_is_live(id));
        assert_eq!(ids.selected_port_home(&port, &domain), None);
        assert!(ids.prepare_selected_port_link(id, &port, &owner).is_err());
        assert_eq!(ids.selected_port_name_home(&port, &domain), Some(7));
        assert_eq!(ids.selected_port_parallelism(id), Some(false));
        assert_eq!(ids.selected_port_count(), 1);
        assert_eq!(
            ids.selected_port_identities().unwrap().as_slice(),
            std::slice::from_ref(&port)
        );
        drop(retirement);
        assert_eq!(ids.selected_port_count(), 0);
        assert!(ids.selected_port_identities().unwrap().is_empty());
        assert_eq!(ids.selected_port_name_home(&port, &domain), None);
    }

    #[test]
    fn clones_share_one_id_sequence() {
        let first = PortIdGenerator::new();
        let second = first.clone();
        assert_eq!(first.next(), 1);
        assert_eq!(second.try_next(), Some(2));
        assert_eq!(first.next(), 3);
        first.next_id.store((1_u64 << 60) - 1, Ordering::Relaxed);
        assert_eq!(second.try_next(), Some((1_u64 << 60) - 1));
        assert_eq!(first.try_next(), None);
        assert_eq!(second.try_next(), None);
        assert!(std::panic::catch_unwind(|| first.next()).is_err());
        assert_eq!(second.try_next(), None);
    }
}
