//! Private derived lookup for the measured modern-socket exit candidate.
//!
//! This table never authorizes a PID, descriptor, or operation. Callers retain
//! the original registry and operation-queue checks. In particular, controller
//! lookup must happen under the original live-slot lock, independently of the
//! earlier requestor lookup.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use dreamvm_term::{Pid, VmIdentityDomain};

type SocketKey = [u32; 3];

#[cfg(test)]
type SnapshotHook = Arc<dyn Fn(&Pid) + Send + Sync>;

pub(super) struct Source {
    associations: Arc<Associations>,
    socket: SocketKey,
}

impl Source {
    pub(super) fn new(associations: Arc<Associations>, socket: SocketKey) -> Self {
        Self {
            associations,
            socket,
        }
    }

    pub(super) fn try_associate(&self, owner: &Pid) -> Result<Ticket, ()> {
        self.associations.try_associate(owner, self.socket)
    }

    pub(super) fn try_associate_requestor(&self, owner: &Pid) -> Result<Ticket, ()> {
        self.associations
            .try_associate_checked(owner, self.socket, true)
    }
}

pub(super) struct Associations {
    identity_domain: VmIdentityDomain,
    by_process: Mutex<HashMap<Pid, HashMap<SocketKey, usize>>>,
    process_liveness: OnceLock<super::ProcessLiveness>,
    #[cfg(test)]
    fail_reservation: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    fail_snapshots: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    requestor_snapshot_hook: Mutex<Option<SnapshotHook>>,
}

impl Associations {
    pub(super) fn new(identity_domain: VmIdentityDomain) -> Self {
        Self {
            identity_domain,
            by_process: Mutex::new(HashMap::new()),
            process_liveness: OnceLock::new(),
            #[cfg(test)]
            fail_reservation: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            fail_snapshots: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            requestor_snapshot_hook: Mutex::new(None),
        }
    }

    #[cfg(feature = "socket-exit-bench")]
    pub(super) fn component_footprint(&self) -> (usize, usize, usize, usize, usize) {
        let rows = self
            .by_process
            .lock()
            .expect("socket associations poisoned");
        let (pairs, tickets, socket_capacity) =
            rows.values()
                .fold((0, 0, 0), |(pairs, tickets, capacity), sockets| {
                    (
                        pairs + sockets.len(),
                        tickets + sockets.values().sum::<usize>(),
                        capacity + sockets.capacity(),
                    )
                });
        (rows.len(), pairs, tickets, rows.capacity(), socket_capacity)
    }

    #[cfg(test)]
    pub(super) fn fail_next_reservation(&self) {
        self.fail_reservation
            .store(true, std::sync::atomic::Ordering::Release);
    }

    #[cfg(test)]
    pub(super) fn fail_next_snapshots(&self, count: usize) {
        self.fail_snapshots
            .store(count, std::sync::atomic::Ordering::Release);
    }

    #[cfg(test)]
    pub(super) fn set_requestor_snapshot_hook(&self, hook: SnapshotHook) {
        *self.requestor_snapshot_hook.lock().unwrap() = Some(hook);
    }

    #[cfg(test)]
    pub(super) fn after_requestor_snapshot(&self, owner: &Pid) {
        let hook = self.requestor_snapshot_hook.lock().unwrap().clone();
        if let Some(hook) = hook {
            hook(owner);
        }
    }

    pub(super) fn bind_process_liveness(&self, probe: super::ProcessLiveness) {
        if let Some(bound) = self.process_liveness.get() {
            assert!(Arc::ptr_eq(bound, &probe));
        } else {
            assert!(self.process_liveness.set(probe).is_ok());
        }
    }

    /// Reserve lookup membership before publishing its original owner.
    ///
    /// Allocation refusal leaves the table unchanged. The returned ticket is
    /// the inverse for every later preparation failure; dropping it does not
    /// acquire a registry, owner, queue, registration-state, or descriptor lock.
    pub(super) fn try_associate(
        self: &Arc<Self>,
        owner: &Pid,
        socket: SocketKey,
    ) -> Result<Ticket, ()> {
        self.try_associate_checked(owner, socket, false)
    }

    fn try_associate_checked(
        self: &Arc<Self>,
        owner: &Pid,
        socket: SocketKey,
        requestor: bool,
    ) -> Result<Ticket, ()> {
        if owner.local_parts(&self.identity_domain).is_none() {
            return Err(());
        }
        let mut by_process = self
            .by_process
            .lock()
            .expect("socket associations poisoned");
        // Production binds the original VM LiveSet view before dispatch.
        // Closing is published before its observer snapshots this table, and
        // the observer holds neither LiveSet shard nor arrival-state locks.
        // A first late request therefore either enters the exit cohort here
        // or observes Closing and never publishes a registration.
        // Controller publication retains its separate original slots-lock
        // handshake and must not replace an accepted transfer with refusal.
        if requestor
            && self
                .process_liveness
                .get()
                .is_some_and(|probe| !probe(owner))
        {
            return Err(());
        }
        #[cfg(test)]
        if self
            .fail_reservation
            .swap(false, std::sync::atomic::Ordering::AcqRel)
        {
            return Err(());
        }
        if let Some(sockets) = by_process.get_mut(owner) {
            if let Some(count) = sockets.get_mut(&socket) {
                *count = count.checked_add(1).ok_or(())?;
            } else {
                sockets.try_reserve(1).map_err(|_| ())?;
                sockets.insert(socket, 1);
            }
        } else {
            // Prepare the complete inner row before inserting any state.
            let mut sockets = HashMap::new();
            sockets.try_reserve(1).map_err(|_| ())?;
            sockets.insert(socket, 1);
            by_process.try_reserve(1).map_err(|_| ())?;
            by_process.insert(owner.clone(), sockets);
        }
        Ok(Ticket {
            associations: Arc::clone(self),
            owner: owner.clone(),
            socket,
        })
    }

    /// Copy keys without retaining any socket or taking another owner's lock.
    pub(super) fn try_keys(&self, owner: &Pid) -> Result<Vec<SocketKey>, ()> {
        if owner.local_parts(&self.identity_domain).is_none() {
            return Ok(Vec::new());
        }
        #[cfg(test)]
        if self
            .fail_snapshots
            .fetch_update(
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
                |remaining| remaining.checked_sub(1),
            )
            .is_ok()
        {
            return Err(());
        }
        let by_process = self
            .by_process
            .lock()
            .expect("socket associations poisoned");
        let Some(sockets) = by_process.get(owner) else {
            return Ok(Vec::new());
        };
        let mut keys = Vec::new();
        keys.try_reserve_exact(sockets.len()).map_err(|_| ())?;
        keys.extend(sockets.keys().copied());
        Ok(keys)
    }
}

/// One controller or original select-registration membership. Keeping this
/// ticket through the registration's final Arc drop may conservatively retain
/// stale keys after cancellation. It cannot omit a still-live requestor, does
/// not retain a socket, and cannot change readiness publication or FIFO order.
pub(super) struct Ticket {
    associations: Arc<Associations>,
    owner: Pid,
    socket: SocketKey,
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let mut by_process = self
            .associations
            .by_process
            .lock()
            .expect("socket associations poisoned");
        let sockets = by_process
            .get_mut(&self.owner)
            .expect("live socket association must retain its PID row");
        let count = sockets
            .get_mut(&self.socket)
            .expect("live socket association must retain its socket row");
        *count -= 1;
        if *count == 0 {
            sockets.remove(&self.socket);
        }
        if sockets.is_empty() {
            by_process.remove(&self.owner);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_requestor_cannot_publish_its_first_late_association() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let domain = VmIdentityDomain::new();
        let owner = domain.mint_pid(51, 0).unwrap();
        let associations = Arc::new(Associations::new(domain));
        let alive = Arc::new(AtomicBool::new(true));
        associations.bind_process_liveness({
            let alive = Arc::clone(&alive);
            Arc::new(move |_| alive.load(Ordering::Acquire))
        });
        let source = Source::new(Arc::clone(&associations), [1, 0, 0]);
        let original = source.try_associate_requestor(&owner).unwrap();
        alive.store(false, Ordering::Release);
        assert!(source.try_associate_requestor(&owner).is_err());
        let late = Source::new(Arc::clone(&associations), [2, 0, 0]);
        assert!(late.try_associate_requestor(&owner).is_err());
        assert_eq!(associations.try_keys(&owner).unwrap(), vec![[1, 0, 0]]);
        drop(original);
        assert!(associations.try_keys(&owner).unwrap().is_empty());
        // Controller publication has its separate slots-lock/liveness
        // handshake. Reserving that inverse must not reinterpret its result.
        let controller = source.try_associate(&owner).unwrap();
        drop(controller);
    }

    #[test]
    fn association_tickets_preserve_other_classes_and_withdraw_final_rows() {
        let domain = VmIdentityDomain::new();
        let owner = domain.mint_pid(51, 0).unwrap();
        let other = domain.mint_pid(52, 0).unwrap();
        let associations = Arc::new(Associations::new(domain));
        let first = associations.try_associate(&owner, [1, 0, 0]).unwrap();
        let same_socket = associations.try_associate(&owner, [1, 0, 0]).unwrap();
        let high_word = associations.try_associate(&owner, [1, 0, 1]).unwrap();
        let other_owner = associations.try_associate(&other, [1, 0, 0]).unwrap();
        assert_eq!(associations.try_keys(&owner).unwrap().len(), 2);
        drop(first);
        assert_eq!(associations.try_keys(&owner).unwrap().len(), 2);
        drop(same_socket);
        assert_eq!(associations.try_keys(&owner).unwrap(), vec![[1, 0, 1]]);
        drop(high_word);
        assert!(associations.try_keys(&owner).unwrap().is_empty());
        assert_eq!(associations.try_keys(&other).unwrap(), vec![[1, 0, 0]]);
        drop(other_owner);
        assert!(associations.by_process.lock().unwrap().is_empty());
    }

    #[test]
    fn equal_wire_foreign_pid_cannot_query_or_admit_membership() {
        let domain = VmIdentityDomain::new();
        let owner = domain.mint_pid(51, 0).unwrap();
        let foreign = VmIdentityDomain::new().mint_pid(51, 0).unwrap();
        assert_eq!(owner, foreign);
        let associations = Arc::new(Associations::new(domain));
        let ticket = associations.try_associate(&owner, [1, 0, 0]).unwrap();
        assert!(associations.try_keys(&foreign).unwrap().is_empty());
        assert!(associations.try_associate(&foreign, [1, 0, 0]).is_err());
        assert_eq!(associations.try_keys(&owner).unwrap(), vec![[1, 0, 0]]);
        drop(ticket);
    }
}
