use std::cmp::Ordering;
use std::collections::{HashMap, hash_map::RandomState};
use std::fmt;
use std::hash::{BuildHasher, Hash, Hasher};
use std::sync::atomic::{AtomicU32, Ordering as AtomicOrdering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use erly_symbols::{Atom, NodeName};

#[cfg(test)]
use crate::external_manifest::ExternalOwnerGeneration;
use crate::{MagicPayload, MagicReferenceRecovery, Pid, Port, Ref};

/// Lock without propagating poison.
///
/// A panic under these locks (a charge or visit callback, or a failed
/// invariant check) must stay with the panicking caller: re-raising it from
/// the next acquisition, including a lease `Drop`, would abort the VM.
/// Callbacks run before any directory mutation, and the mutating sections
/// check before they apply, so the recovered value is coherent.
fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// One atomically observed wire identity for a DREAM VM.
///
/// The node name and creation are one snapshot rather than independent cells,
/// so readers cannot combine values from different distribution incarnations.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VmWireIdentity {
    node: NodeName,
    atom: Atom,
    creation: u32,
}

impl VmWireIdentity {
    /// Construct a complete wire-identity snapshot.
    #[doc(hidden)]
    #[must_use]
    pub fn new(node: NodeName, creation: u32) -> Self {
        let atom = node.as_atom().clone();
        Self {
            node,
            atom,
            creation,
        }
    }

    /// The snapshot's canonical node name.
    #[doc(hidden)]
    #[must_use]
    pub fn node(&self) -> &NodeName {
        &self.node
    }

    /// The snapshot's canonical node atom.
    #[doc(hidden)]
    #[must_use]
    pub fn atom(&self) -> &Atom {
        &self.atom
    }

    /// The snapshot's distribution creation.
    #[doc(hidden)]
    #[must_use]
    pub fn creation(&self) -> u32 {
        self.creation
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct NodeIdentityKey {
    node: Atom,
    creation: u32,
}

impl NodeIdentityKey {
    fn wire_atom(&self) -> &Atom {
        &self.node
    }
}

enum LiveNodeIdentityEntry {
    Reserved(u64),
    Live {
        generation: u64,
        lease: Weak<ExternalNodeLeaseState>,
    },
}

struct LiveNodeIdentityRegistry {
    entries: HashMap<NodeIdentityKey, LiveNodeIdentityEntry>,
    next_generation: u64,
}

impl LiveNodeIdentityRegistry {
    fn next_generation(&mut self) -> u64 {
        let generation = self.next_generation;
        self.next_generation = self
            .next_generation
            .checked_add(1)
            .expect("live node-identity registry generation exhausted");
        generation
    }

    fn pair_is_live(&mut self, key: &NodeIdentityKey) -> bool {
        let stale = matches!(
            self.entries.get(key),
            Some(LiveNodeIdentityEntry::Live { lease, .. }) if lease.strong_count() == 0
        );
        if stale {
            self.entries.remove(key);
        }
        self.entries.contains_key(key)
    }
}

static LIVE_NODE_IDENTITIES: LazyLock<Mutex<LiveNodeIdentityRegistry>> = LazyLock::new(|| {
    Mutex::new(LiveNodeIdentityRegistry {
        entries: HashMap::new(),
        next_generation: 1,
    })
});

/// An exact node/creation pair that is already live in this host process.
///
/// Clones share one registry entry. The final clone releases that pair for a
/// later collision-free VM activation.
#[doc(hidden)]
#[derive(Clone)]
pub struct ExternalNodeLease(Arc<ExternalNodeLeaseState>);

enum ExternalNodeLeaseState {
    Canonical {
        key: NodeIdentityKey,
        generation: u64,
    },
    Qualified {
        collision: ExternalNodeLease,
        membership: VmNodeEntryLease,
    },
}

impl ExternalNodeLease {
    /// Retain one exact external node/creation pair.
    ///
    /// Repeated acquisition shares the live entry. If an activation had only
    /// reserved this pair, the already-live external carrier wins and the
    /// activation will fail when it tries to commit.
    #[doc(hidden)]
    #[must_use]
    pub fn acquire(node: NodeName, creation: u32) -> Self {
        Self::acquire_atom(Atom::known(node.as_str()), creation)
    }

    /// Retain one exact external node-atom/creation pair.
    ///
    /// Raw ETF permits a canonical atom without a parsed [`NodeName`]. Such a
    /// value still participates in the process-wide collision registry; only
    /// distribution activation itself requires `name@host` validation.
    #[doc(hidden)]
    #[must_use]
    pub fn acquire_atom(node: Atom, creation: u32) -> Self {
        let key = NodeIdentityKey { node, creation };
        let mut registry = lock_unpoisoned(&LIVE_NODE_IDENTITIES);
        if let Some(LiveNodeIdentityEntry::Live { lease, .. }) = registry.entries.get(&key)
            && let Some(lease) = lease.upgrade()
        {
            return Self(lease);
        }

        let generation = registry.next_generation();
        let lease = Arc::new(ExternalNodeLeaseState::Canonical {
            key: key.clone(),
            generation,
        });
        registry.entries.insert(
            key,
            LiveNodeIdentityEntry::Live {
                generation,
                lease: Arc::downgrade(&lease),
            },
        );
        Self(lease)
    }

    /// The exact pair retained by this lease.
    #[doc(hidden)]
    #[must_use]
    pub fn node_atom(&self) -> &Atom {
        self.canonical_key().wire_atom()
    }

    /// The retained creation.
    #[doc(hidden)]
    #[must_use]
    pub fn creation(&self) -> u32 {
        self.canonical_key().creation
    }

    fn canonical(&self) -> &Self {
        match self.0.as_ref() {
            ExternalNodeLeaseState::Canonical { .. } => self,
            ExternalNodeLeaseState::Qualified { collision, .. } => collision,
        }
    }

    fn canonical_key(&self) -> &NodeIdentityKey {
        match self.canonical().0.as_ref() {
            ExternalNodeLeaseState::Canonical { key, .. } => key,
            ExternalNodeLeaseState::Qualified { .. } => {
                unreachable!("qualified node leases retain a canonical collision lease")
            }
        }
    }

    pub(crate) fn same_lease(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.canonical().0, &other.canonical().0)
    }

    /// Whether this lease retains `node` at `creation`.
    #[doc(hidden)]
    #[must_use]
    pub fn matches(&self, node: &Atom, creation: u32) -> bool {
        self.node_atom() == node && self.creation() == creation
    }
}

impl fmt::Debug for ExternalNodeLease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ExternalNodeLease(..)")
    }
}

impl Drop for ExternalNodeLeaseState {
    fn drop(&mut self) {
        let Self::Canonical { key, generation } = self else {
            return;
        };
        let mut registry = lock_unpoisoned(&LIVE_NODE_IDENTITIES);
        let is_current = matches!(
            registry.entries.get(key),
            Some(LiveNodeIdentityEntry::Live { generation: current, .. })
                if current == generation
        );
        if is_current {
            registry.entries.remove(key);
        }
    }
}

/// Visibility negotiated by one live distribution connection.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VmNodeVisibility {
    /// The peer negotiated DFLAG_PUBLISHED.
    Visible,
    /// The peer did not negotiate DFLAG_PUBLISHED.
    Hidden,
}

/// Copied metadata for one connected node entry.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VmNodeConnectedEntrySnapshot {
    /// The connection's OTP 24-bit identifier.
    pub connection_id: u32,
    /// The peer creation advertised by the handshake.
    pub creation: u32,
    /// The negotiated visibility.
    pub visibility: VmNodeVisibility,
}

/// A rootless snapshot of one VM-owned node-name entry.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct VmNodeEntrySnapshot {
    /// The canonical node atom, including names permitted by raw ETF.
    pub node: Atom,
    /// Connected metadata, or None for idle and pending known entries.
    pub connected: Option<VmNodeConnectedEntrySnapshot>,
}

// This directory owns per-VM node-name retention. The global registry above
// owns only canonical node/creation collision leases. OTP keeps these roles
// separate: each ErlNode owns a reference to its name-keyed DistEntry
// (erl_node_tables.c:832), and deleting the ErlNode releases it (:849).
struct VmNodeEntryDirectory {
    state: Mutex<VmNodeEntryDirectoryState>,
}

struct VmNodeEntryDirectoryState {
    names: HashMap<Atom, usize>,
    slots: Vec<VmNodeEntrySlot>,
    free: Option<usize>,
    next_generation: u64,
    prepared_names: usize,
    retirement_cursor: usize,
    delete_delay: Option<Duration>,
    #[cfg(test)]
    fail_admission: bool,
}

struct VmNodeEntrySlot {
    generation: u64,
    entry: Option<VmNodeEntry>,
    next_free: Option<usize>,
}

struct VmNodeEntry {
    node: Atom,
    identities: usize,
    pending: usize,
    controllers: usize,
    connection_id: u32,
    connection_serial: u64,
    connected: Option<VmNodeConnectedEntrySnapshot>,
    retired_at: Option<Instant>,
}

struct VmNodeEntryLease {
    directory: Arc<VmNodeEntryDirectory>,
    slot: usize,
    generation: u64,
}

impl fmt::Debug for VmNodeEntryLease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("VmNodeEntryLease(..)")
    }
}

/// Reserved node-entry storage which has published no pending connection.
///
/// Dropping this move-only admission releases its capacity reservation. Commit
/// joins the current name entry, even if another admission published it first.
#[doc(hidden)]
#[must_use = "commit the prepared pending connection or drop its reservation"]
pub struct PreparedVmNodeEntry {
    directory: Arc<VmNodeEntryDirectory>,
    node: Option<Atom>,
}

/// One published pending connection owner, retained across queueing and dialing.
///
/// Cancellation releases only this generation's pending reference. Other dials,
/// resident identities, and a current connection keep the entry alive.
#[doc(hidden)]
#[must_use = "the pending lease must remain owned until completion or cancellation"]
pub struct VmNodePendingConnect {
    directory: Arc<VmNodeEntryDirectory>,
    slot: usize,
    generation: u64,
}

/// One exact connected incarnation of a VM-owned node entry.
///
/// A replacement connection gets a fresh serial. Dropping a displaced token
/// cannot clear that replacement, and the token keeps its original connection
/// identifier available for the old connection's node-down notification.
#[doc(hidden)]
#[must_use = "retain the connection lease with its live peer owner"]
pub struct VmNodeConnectionLease {
    directory: Arc<VmNodeEntryDirectory>,
    slot: usize,
    generation: u64,
    serial: u64,
    metadata: VmNodeConnectedEntrySnapshot,
}

/// Exact VM-owned connection incarnation, without retaining its controller.
///
/// Equality qualifies the original directory, reusable slot, nonwrapping entry generation and
/// connection serial. This token grants no transport or term authority.
#[doc(hidden)]
#[derive(Clone)]
pub struct VmNodeConnectionEpoch {
    directory: Arc<VmNodeEntryDirectory>,
    slot: usize,
    generation: u64,
    serial: u64,
}
impl PartialEq for VmNodeConnectionEpoch {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.directory, &other.directory)
            && self.slot == other.slot
            && self.generation == other.generation
            && self.serial == other.serial
    }
}
impl Eq for VmNodeConnectionEpoch {}
impl std::hash::Hash for VmNodeConnectionEpoch {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        // The retained directory makes this opaque equality identity stable.
        // The pointer is hashed only, never reconstructed or dereferenced.
        std::hash::Hash::hash(&Arc::as_ptr(&self.directory), state);
        std::hash::Hash::hash(&self.slot, state);
        std::hash::Hash::hash(&self.generation, state);
        std::hash::Hash::hash(&self.serial, state);
    }
}

impl std::fmt::Debug for VmNodeConnectionEpoch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VmNodeConnectionEpoch")
            .field("slot", &self.slot)
            .field("generation", &self.generation)
            .field("serial", &self.serial)
            .finish_non_exhaustive()
    }
}

static NODE_ENTRY_CLOCK_ORIGIN: LazyLock<Instant> = LazyLock::new(Instant::now);
const OTP_NODE_CONNECTION_ID_MASK: u32 = 0x00ff_ffff;

fn initial_node_connection_id() -> u32 {
    // erl_node_tables.c:162 seeds each DistEntry from monotonic time, and
    // external.h:137 masks the value to 24 bits. This is a clock projection,
    // not a process-wide connection counter or a timer service.
    let masked =
        NODE_ENTRY_CLOCK_ORIGIN.elapsed().as_nanos() & u128::from(OTP_NODE_CONNECTION_ID_MASK);
    u32::try_from(masked).expect("the connection-id mask fits u32")
}

impl VmNodeEntryDirectory {
    fn new() -> Self {
        Self {
            state: Mutex::new(VmNodeEntryDirectoryState {
                names: HashMap::new(),
                slots: Vec::new(),
                free: None,
                next_generation: 1,
                prepared_names: 0,
                retirement_cursor: 0,
                // erl_node_tables.h:67, ERTS_NODE_TAB_DELAY_GC_DEFAULT.
                delete_delay: Some(Duration::from_secs(60)),
                #[cfg(test)]
                fail_admission: false,
            }),
        }
    }

    fn with_initial_identity(node: Atom) -> (Arc<Self>, Arc<VmNodeEntryLease>) {
        // The mandatory first entry follows the domain constructor's ordinary
        // infallible allocation convention. Later admissions remain fallible.
        let mut directory = Self::new();
        let state = directory.state.get_mut().unwrap();
        let (slot, generation) = state.publish_name(node);
        state.slots[slot].entry.as_mut().unwrap().identities = 1;
        let directory = Arc::new(directory);
        let membership = Arc::new(VmNodeEntryLease {
            directory: Arc::clone(&directory),
            slot,
            generation,
        });
        (directory, membership)
    }

    fn retain_identity(
        self: &Arc<Self>,
        node: Atom,
        now: Instant,
    ) -> Result<VmNodeEntryLease, IdentityClassificationError> {
        let mut state = lock_unpoisoned(&self.state);
        state.check_admission_fault()?;
        if let Some(&slot) = state.names.get(&node) {
            state.expire_slot(slot, now);
        }
        let (slot, generation) = if let Some(&slot) = state.names.get(&node) {
            let entry = state.slots[slot]
                .entry
                .as_mut()
                .expect("published node entry");
            entry.identities = entry
                .identities
                .checked_add(1)
                .ok_or(IdentityClassificationError::NodeEntryCapacity)?;
            entry.retired_at = None;
            (slot, state.slots[slot].generation)
        } else {
            state.reserve_name_capacity()?;
            let (slot, generation) = state.publish_name(node);
            state.slots[slot]
                .entry
                .as_mut()
                .expect("published node entry")
                .identities = 1;
            (slot, generation)
        };
        Ok(VmNodeEntryLease {
            directory: Arc::clone(self),
            slot,
            generation,
        })
    }

    fn prepare_name(
        self: &Arc<Self>,
        node: Atom,
    ) -> Result<PreparedVmNodeEntry, IdentityClassificationError> {
        let mut state = lock_unpoisoned(&self.state);
        state.check_admission_fault()?;
        state.reserve_name_capacity()?;
        state.prepared_names = state
            .prepared_names
            .checked_add(1)
            .expect("reserved name capacity bounds its reservation count");
        Ok(PreparedVmNodeEntry {
            directory: Arc::clone(self),
            node: Some(node),
        })
    }

    fn snapshot(
        &self,
        charge: impl FnOnce(usize),
        now: Instant,
    ) -> Result<Vec<VmNodeEntrySnapshot>, IdentityClassificationError> {
        let mut state = lock_unpoisoned(&self.state);
        // Charge the complete physical walk before reservation or deletion, so
        // a refused attempt cannot leave source traversal uncharged. This one
        // lock supplies OTP's coherent typed snapshot, not a second node owner.
        charge(state.slots.len());
        state.check_admission_fault()?;
        let mut entries = Vec::new();
        entries
            .try_reserve_exact(state.names.len())
            .map_err(|_| IdentityClassificationError::NodeEntryCapacity)?;
        for slot in 0..state.slots.len() {
            state.expire_slot(slot, now);
            if let Some(entry) = state.slots[slot].entry.as_ref() {
                entries.push(VmNodeEntrySnapshot {
                    node: entry.node.clone(),
                    connected: entry.connected,
                });
            }
        }
        Ok(entries)
    }

    fn retire_step(&self, budget: usize, now: Instant) -> usize {
        let mut state = lock_unpoisoned(&self.state);
        let work = budget.min(state.slots.len());
        for _ in 0..work {
            if state.retirement_cursor == state.slots.len() {
                state.retirement_cursor = 0;
            }
            let slot = state.retirement_cursor;
            state.retirement_cursor += 1;
            state.expire_slot(slot, now);
        }
        work
    }
}

impl VmNodeEntryDirectoryState {
    fn commit_prepared_name(&mut self, node: Atom) -> (usize, u64) {
        self.prepared_names = self
            .prepared_names
            .checked_sub(1)
            .expect("one committed preparation consumes one reservation");
        if let Some(&slot) = self.names.get(&node) {
            self.expire_slot(slot, Instant::now());
        }
        match self.names.get(&node).copied() {
            Some(slot) => (slot, self.slots[slot].generation),
            None => self.publish_name(node),
        }
    }

    fn check_admission_fault(&mut self) -> Result<(), IdentityClassificationError> {
        #[cfg(test)]
        if std::mem::take(&mut self.fail_admission) {
            return Err(IdentityClassificationError::NodeEntryCapacity);
        }
        Ok(())
    }

    fn reserve_name_capacity(&mut self) -> Result<(), IdentityClassificationError> {
        let seats = self
            .prepared_names
            .checked_add(1)
            .ok_or(IdentityClassificationError::NodeEntryCapacity)?;
        let generation_seats =
            u64::try_from(seats).map_err(|_| IdentityClassificationError::NodeEntryCapacity)?;
        self.next_generation
            .checked_add(generation_seats)
            .ok_or(IdentityClassificationError::NodeEntryCapacity)?;
        // Every mutation preserves outstanding preparation seats. A commit
        // publishes a new name without allocation even after interleaved
        // identity admissions or other preparations for the same name.
        self.names
            .try_reserve(seats)
            .map_err(|_| IdentityClassificationError::NodeEntryCapacity)?;
        self.slots
            .try_reserve(seats)
            .map_err(|_| IdentityClassificationError::NodeEntryCapacity)?;
        Ok(())
    }

    fn publish_name(&mut self, node: Atom) -> (usize, u64) {
        let generation = self.next_generation;
        self.next_generation = generation
            .checked_add(1)
            .expect("name preparation reserves its generation before publication");
        let entry = VmNodeEntry {
            node: node.clone(),
            identities: 0,
            pending: 0,
            controllers: 0,
            connection_id: initial_node_connection_id(),
            connection_serial: 0,
            connected: None,
            retired_at: None,
        };
        let held = VmNodeEntrySlot {
            generation,
            entry: Some(entry),
            next_free: None,
        };
        let slot = match self.free {
            Some(slot) => {
                self.free = self.slots[slot].next_free;
                self.slots[slot] = held;
                slot
            }
            None => {
                let slot = self.slots.len();
                self.slots.push(held);
                slot
            }
        };
        self.names.insert(node, slot);
        (slot, generation)
    }

    fn expire_slot(&mut self, slot: usize, now: Instant) {
        let expired = self.slots[slot].entry.as_ref().is_some_and(|entry| {
            entry.identities == 0
                && entry.pending == 0
                && entry.controllers == 0
                && entry.connected.is_none()
                && entry
                    .retired_at
                    .zip(self.delete_delay)
                    .is_some_and(|(retired, delay)| now.saturating_duration_since(retired) >= delay)
        });
        if expired {
            let entry = self.slots[slot].entry.take().expect("expired node entry");
            self.names.remove(&entry.node);
            self.slots[slot].next_free = self.free;
            self.free = Some(slot);
        }
    }

    fn entry_mut(&mut self, slot: usize, generation: u64) -> Option<&mut VmNodeEntry> {
        self.slots
            .get_mut(slot)
            .filter(|held| held.generation == generation)
            .and_then(|held| held.entry.as_mut())
    }

    fn mark_retired_if_idle(entry: &mut VmNodeEntry, now: Instant) {
        if entry.identities == 0
            && entry.pending == 0
            && entry.controllers == 0
            && entry.connected.is_none()
        {
            entry.retired_at = Some(now);
        }
    }

    fn release_identity(&mut self, slot: usize, generation: u64, now: Instant) {
        let Some(entry) = self.entry_mut(slot, generation) else {
            return;
        };
        entry.identities = entry
            .identities
            .checked_sub(1)
            .expect("node membership releases only its own live reference");
        Self::mark_retired_if_idle(entry, now);
    }
}

impl PreparedVmNodeEntry {
    fn commit_identity(mut self) -> VmNodeEntryLease {
        let node = self
            .node
            .take()
            .expect("a prepared node entry commits once");
        let mut state = lock_unpoisoned(&self.directory.state);
        let (slot, generation) = state.commit_prepared_name(node);
        let entry = state.slots[slot]
            .entry
            .as_mut()
            .expect("published node entry");
        entry.identities = entry
            .identities
            .checked_add(1)
            .expect("each identity reference has an admitted live carrier");
        entry.retired_at = None;
        VmNodeEntryLease {
            directory: Arc::clone(&self.directory),
            slot,
            generation,
        }
    }

    /// Publish one pending reference after the caller has installed its owner.
    ///
    /// All name, slot, and generation storage was reserved during preparation.
    /// The publication lock joins concurrent admissions for the same name.
    ///
    /// # Panics
    ///
    /// Panics if the directory lock is poisoned or an internal reservation,
    /// entry, or live-reference invariant is broken.
    pub fn commit_pending(mut self) -> VmNodePendingConnect {
        let node = self
            .node
            .take()
            .expect("a prepared node entry commits once");
        let mut state = lock_unpoisoned(&self.directory.state);
        let (slot, generation) = state.commit_prepared_name(node);
        let entry = state.slots[slot]
            .entry
            .as_mut()
            .expect("published node entry");
        if entry.pending == 0 && entry.connected.is_none() {
            // erl_node_tables.c:716 advances this DistEntry on entering PENDING.
            entry.connection_id = entry.connection_id.wrapping_add(1) & OTP_NODE_CONNECTION_ID_MASK;
        }
        entry.pending = entry
            .pending
            .checked_add(1)
            .expect("each pending reference has an admitted live carrier");
        entry.retired_at = None;
        VmNodePendingConnect {
            directory: Arc::clone(&self.directory),
            slot,
            generation,
        }
    }
}

impl Drop for PreparedVmNodeEntry {
    fn drop(&mut self) {
        if self.node.is_some() {
            let mut state = lock_unpoisoned(&self.directory.state);
            state.prepared_names = state
                .prepared_names
                .checked_sub(1)
                .expect("one dropped preparation releases one reservation");
        }
    }
}

impl VmNodePendingConnect {
    /// Publish the peer controller against this exact pending entry.
    ///
    /// Failure reserves no controller and leaves the pending token to retire
    /// normally. Replacing a connected controller advances through PENDING
    /// under the same lock; a displaced lease cannot clear the replacement.
    ///
    /// # Errors
    ///
    /// Returns [`IdentityClassificationError::NodeEntryCapacity`] if the
    /// connection serial or controller count cannot advance.
    ///
    /// # Panics
    ///
    /// Panics if the directory lock is poisoned or this live pending token
    /// no longer retains its exact entry generation.
    pub fn publish_connection(
        self,
        creation: u32,
        visibility: VmNodeVisibility,
    ) -> Result<VmNodeConnectionLease, IdentityClassificationError> {
        let mut state = lock_unpoisoned(&self.directory.state);
        let entry = state
            .entry_mut(self.slot, self.generation)
            .expect("a live pending reference retains its exact entry generation");
        let serial = entry
            .connection_serial
            .checked_add(1)
            .ok_or(IdentityClassificationError::NodeEntryCapacity)?;
        let controllers = entry
            .controllers
            .checked_add(1)
            .ok_or(IdentityClassificationError::NodeEntryCapacity)?;
        if entry.connected.is_some() {
            entry.connection_id = entry.connection_id.wrapping_add(1) & OTP_NODE_CONNECTION_ID_MASK;
        }
        let metadata = VmNodeConnectedEntrySnapshot {
            connection_id: entry.connection_id,
            creation,
            visibility,
        };
        entry.connection_serial = serial;
        entry.controllers = controllers;
        entry.connected = Some(metadata);
        entry.retired_at = None;
        Ok(VmNodeConnectionLease {
            directory: Arc::clone(&self.directory),
            slot: self.slot,
            generation: self.generation,
            serial,
            metadata,
        })
    }
}

impl Drop for VmNodePendingConnect {
    fn drop(&mut self) {
        let mut state = lock_unpoisoned(&self.directory.state);
        let Some(entry) = state.entry_mut(self.slot, self.generation) else {
            return;
        };
        entry.pending = entry
            .pending
            .checked_sub(1)
            .expect("a pending token releases only its own reference");
        VmNodeEntryDirectoryState::mark_retired_if_idle(entry, Instant::now());
    }
}

impl VmNodeConnectionLease {
    /// Retain this exact incarnation's identity without its controller lease.
    #[must_use]
    pub fn epoch(&self) -> VmNodeConnectionEpoch {
        VmNodeConnectionEpoch {
            directory: Arc::clone(&self.directory),
            slot: self.slot,
            generation: self.generation,
            serial: self.serial,
        }
    }

    /// This exact connection's copied metadata, including its stable identifier.
    #[must_use]
    pub fn metadata(&self) -> VmNodeConnectedEntrySnapshot {
        self.metadata
    }
}

impl Drop for VmNodeConnectionLease {
    fn drop(&mut self) {
        let mut state = lock_unpoisoned(&self.directory.state);
        let Some(entry) = state.entry_mut(self.slot, self.generation) else {
            return;
        };
        entry.controllers = entry
            .controllers
            .checked_sub(1)
            .expect("a connection lease releases its own controller reference");
        if entry.connection_serial == self.serial {
            entry.connected = None;
        }
        VmNodeEntryDirectoryState::mark_retired_if_idle(entry, Instant::now());
    }
}

impl Drop for VmNodeEntryLease {
    fn drop(&mut self) {
        lock_unpoisoned(&self.directory.state).release_identity(
            self.slot,
            self.generation,
            Instant::now(),
        );
    }
}

/// A proposed exact node/creation pair is already live.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeIdentityCollision {
    node: NodeName,
    creation: u32,
}

impl fmt::Display for NodeIdentityCollision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "node identity {}/{} is already live",
            self.node, self.creation
        )
    }
}

impl std::error::Error for NodeIdentityCollision {}

enum NodeIdentityReservationState {
    Pending,
    Committed(ExternalNodeLease),
    Lost,
}

/// A collision-free local distribution identity awaiting publication.
///
/// Dropping an uncommitted value rolls the reservation back. Committing it
/// yields the same shared lease used by external values and peer connections.
#[doc(hidden)]
pub struct NodeIdentityReservation {
    key: NodeIdentityKey,
    wire: VmWireIdentity,
    generation: u64,
    state: NodeIdentityReservationState,
}

impl NodeIdentityReservation {
    /// Select the first free creation at or after `requested_creation`.
    ///
    /// OTP reserves creations 0 through 3. Selection therefore begins at 4
    /// and wraps from `u32::MAX` back to 4 while skipping every live pair.
    #[doc(hidden)]
    #[must_use]
    pub fn select(node: NodeName, requested_creation: u32) -> Self {
        let mut registry = lock_unpoisoned(&LIVE_NODE_IDENTITIES);
        let node_atom = node.as_atom().clone();
        let mut creation = requested_creation.max(4);
        loop {
            let key = NodeIdentityKey {
                node: node_atom.clone(),
                creation,
            };
            if !registry.pair_is_live(&key) {
                let generation = registry.next_generation();
                registry
                    .entries
                    .insert(key.clone(), LiveNodeIdentityEntry::Reserved(generation));
                let wire = VmWireIdentity {
                    node,
                    atom: node_atom,
                    creation,
                };
                return Self {
                    key,
                    wire,
                    generation,
                    state: NodeIdentityReservationState::Pending,
                };
            }
            creation = creation.wrapping_add(1).max(4);
        }
    }

    /// Reserve the exact pair proposed by a dynamic-name handshake.
    ///
    /// Dynamic distribution has no retry exchange, so a live pair is rejected
    /// instead of selecting another creation.
    #[doc(hidden)]
    pub fn exact(node: NodeName, creation: u32) -> Result<Self, NodeIdentityCollision> {
        let wire = VmWireIdentity::new(node.clone(), creation);
        let key = NodeIdentityKey {
            node: wire.atom().clone(),
            creation,
        };
        let mut registry = lock_unpoisoned(&LIVE_NODE_IDENTITIES);
        if registry.pair_is_live(&key) {
            return Err(NodeIdentityCollision { node, creation });
        }
        let generation = registry.next_generation();
        registry
            .entries
            .insert(key.clone(), LiveNodeIdentityEntry::Reserved(generation));
        Ok(Self {
            key,
            wire,
            generation,
            state: NodeIdentityReservationState::Pending,
        })
    }

    /// The exact pair selected by this reservation.
    #[doc(hidden)]
    #[must_use]
    pub fn wire_identity(&self) -> VmWireIdentity {
        self.wire.clone()
    }

    fn commit(&mut self) -> Result<ExternalNodeLease, NodeIdentityCollision> {
        match &self.state {
            NodeIdentityReservationState::Committed(lease) => return Ok(lease.clone()),
            NodeIdentityReservationState::Lost => {
                return Err(NodeIdentityCollision {
                    node: self.wire.node().clone(),
                    creation: self.key.creation,
                });
            }
            NodeIdentityReservationState::Pending => {}
        }

        let mut registry = lock_unpoisoned(&LIVE_NODE_IDENTITIES);
        let owns_reservation = matches!(
            registry.entries.get(&self.key),
            Some(LiveNodeIdentityEntry::Reserved(generation))
                if *generation == self.generation
        );
        if !owns_reservation {
            self.state = NodeIdentityReservationState::Lost;
            return Err(NodeIdentityCollision {
                node: self.wire.node().clone(),
                creation: self.key.creation,
            });
        }

        let lease = Arc::new(ExternalNodeLeaseState::Canonical {
            key: self.key.clone(),
            generation: self.generation,
        });
        registry.entries.insert(
            self.key.clone(),
            LiveNodeIdentityEntry::Live {
                generation: self.generation,
                lease: Arc::downgrade(&lease),
            },
        );
        let lease = ExternalNodeLease(lease);
        self.state = NodeIdentityReservationState::Committed(lease.clone());
        Ok(lease)
    }
}

impl fmt::Debug for NodeIdentityReservation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("NodeIdentityReservation(..)")
    }
}

impl Drop for NodeIdentityReservation {
    fn drop(&mut self) {
        if !matches!(self.state, NodeIdentityReservationState::Pending) {
            return;
        }
        let mut registry = lock_unpoisoned(&LIVE_NODE_IDENTITIES);
        let owns_reservation = matches!(
            registry.entries.get(&self.key),
            Some(LiveNodeIdentityEntry::Reserved(generation))
                if *generation == self.generation
        );
        if owns_reservation {
            registry.entries.remove(&self.key);
        }
    }
}

/// A rejected VM identity lifecycle transition.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VmIdentityLifecycleError {
    /// The VM node directory cannot admit a local lifecycle entry.
    NodeEntryCapacity,
    /// Another coordinator owns the current distribution incarnation.
    DistributionIncarnationOwned {
        /// The currently projected node name.
        current_node: NodeName,
        /// The currently projected creation.
        current_creation: u32,
    },
    /// A different distribution incarnation is still active.
    DistributionStillActive {
        /// The active node name.
        current_node: NodeName,
        /// The active creation.
        current_creation: u32,
        /// The requested node name.
        requested_node: NodeName,
        /// The requested creation.
        requested_creation: u32,
    },
    /// The selected pair became live before this activation committed.
    IdentityCollision {
        /// The colliding node name.
        node: NodeName,
        /// The colliding creation.
        creation: u32,
    },
    /// A torn-down VM cannot be rebound.
    Terminal,
}

impl fmt::Display for VmIdentityLifecycleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NodeEntryCapacity => {
                f.write_str("the VM node directory cannot admit a local entry")
            }
            Self::DistributionIncarnationOwned {
                current_node,
                current_creation,
            } => write!(
                f,
                "the distribution incarnation {current_node}/{current_creation} \
                 is owned by another coordinator"
            ),
            Self::DistributionStillActive {
                current_node,
                current_creation,
                requested_node,
                requested_creation,
            } => write!(
                f,
                "cannot activate distribution as {requested_node}/{requested_creation}; \
                 {current_node}/{current_creation} is still active"
            ),
            Self::IdentityCollision { node, creation } => {
                write!(
                    f,
                    "node identity {node}/{creation} became live before activation"
                )
            }
            Self::Terminal => f.write_str("the VM identity domain is terminal"),
        }
    }
}

impl std::error::Error for VmIdentityLifecycleError {}

/// Why a VM identity domain has no active distribution wire identity.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VmActiveIdentityError {
    /// Distribution has not activated yet, or is between reservation and
    /// activation.
    Dormant,
    /// The VM completed final teardown.
    Terminal,
}

impl fmt::Display for VmActiveIdentityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Dormant => f.write_str("the VM has no active distribution identity"),
            Self::Terminal => f.write_str("the VM identity domain is terminal"),
        }
    }
}

impl std::error::Error for VmActiveIdentityError {}

/// A VM-owned identity could not be minted or classified.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VmIdentityError {
    /// The VM has completed final teardown.
    Terminal,
    /// A locally minted pid exceeded OTP's internal 28-bit number bound.
    PidNumberOutOfRange,
    /// A locally minted port exceeded OTP's internal 60-bit number bound.
    PortNumberOutOfRange,
    /// A locally minted ordinary reference had an invalid word count or marker.
    InvalidOrdinaryRef,
    /// A locally minted magic reference did not carry OTP's exact marker shape.
    InvalidMagicRef,
    /// A locally minted pid-reference alias did not carry OTP's exact marker shape.
    InvalidPidRef,
}

impl fmt::Display for VmIdentityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Terminal => f.write_str("the VM identity domain is terminal"),
            Self::PidNumberOutOfRange => {
                f.write_str("an internal pid number must fit OTP's 28-bit field")
            }
            Self::PortNumberOutOfRange => {
                f.write_str("an internal port number must fit OTP's 60-bit field")
            }
            Self::InvalidOrdinaryRef => {
                f.write_str("an internal ordinary reference must contain 1..=5 unmarked OTP words")
            }
            Self::InvalidMagicRef => {
                f.write_str("an internal magic reference must be three OTP magic-marked words")
            }
            Self::InvalidPidRef => {
                f.write_str("an internal pid reference must be five OTP pid-marked words")
            }
        }
    }
}

impl std::error::Error for VmIdentityError {}

/// The VM-local reference category recognized by OTP's textual parser.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalTextRefKind {
    /// An ordinary reference, including a three-word pid-marked reference.
    Ordinary,
    /// A five-word pid reference with a valid embedded internal-pid tag.
    Pid,
    /// A three-word identity that may name a live magic-reference payload.
    MagicCandidate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LocalTextRefShape {
    Ordinary([u32; 3]),
    Pid([u32; 5]),
    MagicCandidate([u32; 3]),
}

/// A validated VM-local reference parsed from OTP's textual representation.
///
/// Its fields are private so callers cannot bypass the exact word-count,
/// first-word, scheduler, marker, or embedded-pid checks performed by
/// [`VmIdentityDomain::classify_local_text_ref`]. `list_to_ref/1` may inspect
/// the category and words to perform a VM-service lookup for a magic candidate,
/// then pass the same validated value to
/// [`VmIdentityDomain::materialize_local_text_ref`].
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalTextRef {
    shape: LocalTextRefShape,
}

impl LocalTextRef {
    /// The validated reference category.
    #[doc(hidden)]
    #[must_use]
    pub fn kind(&self) -> LocalTextRefKind {
        match self.shape {
            LocalTextRefShape::Ordinary(_) => LocalTextRefKind::Ordinary,
            LocalTextRefShape::Pid(_) => LocalTextRefKind::Pid,
            LocalTextRefShape::MagicCandidate(_) => LocalTextRefKind::MagicCandidate,
        }
    }

    /// The validated reference words in internal order.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn words(&self) -> &[u32] {
        match &self.shape {
            LocalTextRefShape::Ordinary(words) | LocalTextRefShape::MagicCandidate(words) => words,
            LocalTextRefShape::Pid(words) => words,
        }
    }
}

/// A VM-local textual reference could not be classified.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalTextRefError {
    /// The VM has completed final teardown.
    Terminal,
    /// OTP local references contain exactly three or five encoded words.
    InvalidWordCount,
    /// The first reference word exceeded OTP's 18-bit bound.
    ReferenceNumberOutOfRange,
    /// The encoded scheduler/thread id exceeded this VM's scheduler count.
    SchedulerIdOutOfRange,
    /// A five-word pid reference did not contain an internal-pid immediate.
    InvalidPidReference,
}

impl fmt::Display for LocalTextRefError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Terminal => f.write_str("the VM identity domain is terminal"),
            Self::InvalidWordCount => {
                f.write_str("a local textual reference must contain three or five words")
            }
            Self::ReferenceNumberOutOfRange => {
                f.write_str("a local textual reference number exceeds OTP's 18-bit limit")
            }
            Self::SchedulerIdOutOfRange => {
                f.write_str("a local textual reference names an unavailable scheduler")
            }
            Self::InvalidPidReference => {
                f.write_str("a local textual pid reference carries an invalid internal-pid tag")
            }
        }
    }
}

impl std::error::Error for LocalTextRefError {}

/// A source-erased canonical identity could not be classified for a VM.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdentityClassificationError {
    /// The VM could not reserve a retained external node entry.
    NodeEntryCapacity,
    /// The exact-current value arrived after final VM teardown.
    Terminal,
    /// An exact-current pid exceeded OTP's internal 28-bit number bound.
    PidNumberOutOfRange,
    /// An exact-current port exceeded OTP's internal 60-bit number bound.
    PortNumberOutOfRange,
    /// An exact-current reference exceeded OTP's internal first-word bound.
    ReferenceNumberOutOfRange,
    /// An exact-current pid-reference payload was not a tagged internal pid.
    InvalidPidReference,
}

impl fmt::Display for IdentityClassificationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NodeEntryCapacity => {
                f.write_str("the VM could not reserve an external node entry")
            }
            Self::Terminal => f.write_str("the VM identity domain is terminal"),
            Self::PidNumberOutOfRange => {
                f.write_str("exact-current pid number exceeds OTP's internal limit")
            }
            Self::PortNumberOutOfRange => {
                f.write_str("exact-current port number exceeds OTP's internal limit")
            }
            Self::ReferenceNumberOutOfRange => {
                f.write_str("exact-current reference number exceeds OTP's internal limit")
            }
            Self::InvalidPidReference => {
                f.write_str("exact-current pid reference carries an invalid internal-pid payload")
            }
        }
    }
}

impl std::error::Error for IdentityClassificationError {}

fn valid_pid_ref_payload(words: &[u32; 5]) -> bool {
    let encoded_pid = u64::from(words[3]) | (u64::from(words[4]) << 32);
    encoded_pid & 0x0f == 0x03
}

/// A VM-local identity shell in a structural Fragment was malformed.
///
/// This vocabulary stays private to structural Fragment validation shared by
/// the inactive Fragment-to-B5 copy kernel and the private persistent-map
/// semantic projection. It validates scalar storage only and grants no
/// identity-domain authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LocalIdentityPayloadRejection {
    ReferenceWordCount,
    ReferenceWordWidth { index: usize },
    ReferenceNumberOutOfRange,
    InvalidReferenceMarkerShape,
    InvalidPidReference,
    PortWordCount,
    PortNumberOutOfRange,
    PidWordCount,
    PidIdWidth,
    PidNumberOutOfRange,
    PidSerialWidth,
}

/// One validated numeric shell for an exact VM-local identity.
///
/// The payload deliberately retains no node, creation, or VM handle. The
/// Fragment backing carries the exact source VM. The same-VM heap-copy
/// admission supplies that domain only when the shell is materialized. The
/// private persistent-map semantic projection reads only this numeric shell
/// and gains no materialization or domain authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ValidatedLocalIdentityPayload {
    Reference {
        words: [u32; erly_symbols::REF_MAX_IDS],
        len: u8,
    },
    Port {
        id: u64,
    },
    Pid {
        id: u32,
        serial: u32,
    },
}

/// Why an already-valid reference cannot project as one exact VM's local shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LocalReferenceProjectionRejection {
    /// The reference carries external node/incarnation provenance.
    ExternalIdentityProvenance,
    /// The reference is internal to a different VM.
    ForeignVm,
}

/// A validated scalar shell materialized against the Fragment's exact VM.
pub(crate) enum LocalIdentityMaterialization {
    Ref(Ref),
    Port(Port),
    Pid(Pid),
}

impl ValidatedLocalIdentityPayload {
    const PID_MARKER: u32 = 1 << 16;
    const MAGIC_MARKER: u32 = 1 << 17;
    const REF_NUMBER_LIMIT: u32 = 1 << 18;

    pub(crate) fn reference(scalar_words: &[u64]) -> Result<Self, LocalIdentityPayloadRejection> {
        use LocalIdentityPayloadRejection as Rejection;

        if scalar_words.is_empty() || scalar_words.len() > erly_symbols::REF_MAX_IDS {
            return Err(Rejection::ReferenceWordCount);
        }
        let mut words = [0; erly_symbols::REF_MAX_IDS];
        for (index, scalar) in scalar_words.iter().copied().enumerate() {
            words[index] =
                u32::try_from(scalar).map_err(|_| Rejection::ReferenceWordWidth { index })?;
        }
        if words[0] >= Self::REF_NUMBER_LIMIT {
            return Err(Rejection::ReferenceNumberOutOfRange);
        }

        let marker_word = words.get(1).copied().unwrap_or(0);
        let has_pid_marker = marker_word & Self::PID_MARKER != 0;
        let has_magic_marker = marker_word & Self::MAGIC_MARKER != 0;
        match scalar_words.len() {
            // OTP's local text and magic fallback paths can construct exact
            // three-word Ref shells carrying either marker. ObjectKind::Ref
            // preserves those shells; ObjectKind::MagicRef remains separate.
            3 => {}
            5 if has_pid_marker => {
                if !valid_pid_ref_payload(&words) {
                    return Err(Rejection::InvalidPidReference);
                }
            }
            5 if has_magic_marker => {
                return Err(Rejection::InvalidReferenceMarkerShape);
            }
            1 | 2 | 4 if has_pid_marker || has_magic_marker => {
                return Err(Rejection::InvalidReferenceMarkerShape);
            }
            1 | 2 | 4 | 5 => {}
            _ => unreachable!("the reference word-count bound was checked"),
        }

        Ok(Self::Reference {
            words,
            len: u8::try_from(scalar_words.len())
                .expect("REF_MAX_IDS fits in the scalar identity shell"),
        })
    }

    /// Copy one already-valid internal reference shell for an exact VM.
    ///
    /// This projection deliberately consults provenance rather than current VM
    /// liveness. A retained internal identity remains semantically stable after
    /// its runtime owner terminalizes. No node, creation, domain, reference, or
    /// lease authority enters the returned numeric shell.
    pub(crate) fn from_same_vm_reference(
        reference: &Ref,
        vm: &VmIdentityDomain,
    ) -> Result<Self, LocalReferenceProjectionRejection> {
        let Some(owner) = reference.internal_domain() else {
            return Err(LocalReferenceProjectionRejection::ExternalIdentityProvenance);
        };
        if !owner.same_vm(vm) {
            return Err(LocalReferenceProjectionRejection::ForeignVm);
        }
        let ids = reference.ids();
        let mut words = [0; erly_symbols::REF_MAX_IDS];
        words[..ids.len()].copy_from_slice(ids);
        Ok(Self::Reference {
            words,
            len: u8::try_from(ids.len())
                .expect("an already-valid reference fits the canonical word bound"),
        })
    }

    pub(crate) fn port(scalar_words: &[u64]) -> Result<Self, LocalIdentityPayloadRejection> {
        use LocalIdentityPayloadRejection as Rejection;

        let [id] = scalar_words else {
            return Err(Rejection::PortWordCount);
        };
        if *id >= 1 << 60 {
            return Err(Rejection::PortNumberOutOfRange);
        }
        Ok(Self::Port { id: *id })
    }

    pub(crate) fn pid(scalar_words: &[u64]) -> Result<Self, LocalIdentityPayloadRejection> {
        use LocalIdentityPayloadRejection as Rejection;

        let [id, serial] = scalar_words else {
            return Err(Rejection::PidWordCount);
        };
        let id = u32::try_from(*id).map_err(|_| Rejection::PidIdWidth)?;
        let serial = u32::try_from(*serial).map_err(|_| Rejection::PidSerialWidth)?;
        if id >= 1 << 28 {
            return Err(Rejection::PidNumberOutOfRange);
        }
        Ok(Self::Pid { id, serial })
    }

    /// Bind this already-validated scalar shell to the exact source VM.
    ///
    /// The private heap-copy admission proves that this domain is also the
    /// destination VM. Direct construction is intentional here: the public
    /// minting paths impose narrower caller-specific marker rules.
    pub(crate) fn materialize(self, domain: &VmIdentityDomain) -> LocalIdentityMaterialization {
        match self {
            Self::Reference { words, len } => LocalIdentityMaterialization::Ref(
                Ref::from_internal(domain.clone(), &words[..usize::from(len)]),
            ),
            Self::Port { id } => {
                LocalIdentityMaterialization::Port(Port::from_internal(domain.clone(), id))
            }
            Self::Pid { id, serial } => {
                LocalIdentityMaterialization::Pid(Pid::from_internal(domain.clone(), id, serial))
            }
        }
    }
}

#[derive(Clone, Debug)]
enum VmIdentityLifecycle {
    NonDistributed {
        membership: Arc<VmNodeEntryLease>,
    },
    Activating {
        owner: Arc<VmIdentityIncarnationMarker>,
        membership: Arc<VmNodeEntryLease>,
    },
    Distributed {
        wire: VmWireIdentity,
        owner: Arc<VmIdentityIncarnationMarker>,
        lease: ExternalNodeLease,
    },
    Terminal {
        wire: VmWireIdentity,
        _lease: Option<ExternalNodeLease>,
        _membership: Option<Arc<VmNodeEntryLease>>,
    },
}

impl VmIdentityLifecycle {
    fn wire_identity(&self) -> VmWireIdentity {
        match self {
            Self::NonDistributed { .. } | Self::Activating { .. } => {
                non_distributed_wire_identity()
            }
            Self::Distributed { wire, .. } | Self::Terminal { wire, .. } => wire.clone(),
        }
    }
}

static NON_DISTRIBUTED_WIRE_IDENTITY: LazyLock<VmWireIdentity> = LazyLock::new(|| {
    VmWireIdentity::new(
        NodeName::parse("nonode@nohost").expect("the default node name is valid"),
        0,
    )
});

fn non_distributed_wire_identity() -> VmWireIdentity {
    NON_DISTRIBUTED_WIRE_IDENTITY.clone()
}

static LOCAL_EXT_PROCESS_SECRET: LazyLock<u32> =
    LazyLock::new(|| RandomState::new().hash_one(std::process::id()) as u32);
static NEXT_LOCAL_EXT_DOMAIN: AtomicU32 = AtomicU32::new(0);

fn next_local_ext_seed() -> u32 {
    // Multiplication by an odd value is a permutation of all u32 values. This
    // keeps every in-process VM distinct until the counter itself wraps, while
    // RandomState's process-private key makes equal construction order in two
    // OS processes overwhelmingly unlikely to select the same seed.
    let ordinal = NEXT_LOCAL_EXT_DOMAIN.fetch_add(1, AtomicOrdering::Relaxed);
    LOCAL_EXT_PROCESS_SECRET.wrapping_add(ordinal.wrapping_mul(0x9e37_79b9))
}

struct BuiltinResourceMagicTable {
    sweep_threshold: usize,
    by_ref: HashMap<[u32; 3], (std::sync::Weak<dyn crate::ErasedResource>, &'static str)>,
    by_ptr: HashMap<usize, ([u32; 3], std::sync::Weak<dyn crate::ErasedResource>)>,
}

impl Default for BuiltinResourceMagicTable {
    fn default() -> Self {
        Self {
            by_ref: HashMap::new(),
            by_ptr: HashMap::new(),
            sweep_threshold: 64,
        }
    }
}

struct VmIdentityState {
    boot_init_pid: OnceLock<(u32, u32)>,
    lifecycle: ArcSwap<VmIdentityLifecycle>,
    is_terminal: std::sync::atomic::AtomicBool,
    transition: Mutex<()>,
    runtime_owner: Arc<VmIdentityRuntimeOwnerGroup>,
    magic_reference_recovery: Mutex<Vec<Weak<dyn MagicReferenceRecovery>>>,
    builtin_resource_magic: Mutex<BuiltinResourceMagicTable>,
    local_ext_seed: u32,
    fragment_generation: std::sync::atomic::AtomicU64,
    node_entries: Arc<VmNodeEntryDirectory>,
}

#[cfg(test)]
enum FragmentGenerationCursor {
    Running(std::num::NonZeroU64),
    Exhausted,
}

#[cfg(test)]
impl FragmentGenerationCursor {
    fn mint(&mut self) -> Result<std::num::NonZeroU64, FragmentGenerationMintError> {
        match *self {
            Self::Running(next) => {
                *self = match next
                    .get()
                    .checked_add(1)
                    .and_then(std::num::NonZeroU64::new)
                {
                    Some(next) => Self::Running(next),
                    None => Self::Exhausted,
                };
                Ok(next)
            }
            Self::Exhausted => Err(FragmentGenerationMintError::Exhausted),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FragmentGenerationMintError {
    Terminal,
    Exhausted,
}

#[derive(Debug)]
struct VmIdentityIncarnationMarker;

struct VmIdentityRuntimeOwnerGroup {
    state: Mutex<VmIdentityRuntimeOwnerGroupState>,
}

struct VmIdentityRuntimeOwnerGroupState {
    active: usize,
    closed: bool,
    term_domain_claimed: bool,
}

/// VM-lifetime identity shared by runtime components belonging to one VM.
///
/// Cloning this handle preserves the same opaque VM ownership identity.
/// Independently constructed domains remain distinct even when their current
/// wire node and creation are equal.
///
/// Distribution transitions are explicit and serialized. Listener-only
/// shutdown does not reset a domain; the complete distribution owner calls
/// [`Self::finish_distribution_stop`] only after the old peer incarnation is
/// fenced. A runtime owner terminalizes the domain at final VM teardown, while
/// retained handles keep the final projection available without retaining the
/// runtime itself.
///
/// Distribution activation and pid/port/reference wrappers retain incarnation
/// leases through this domain, so stale and foreign identities remain stable
/// while the VM's current wire identity advances.
#[doc(hidden)]
#[derive(Clone)]
pub struct VmIdentityDomain(Arc<VmIdentityState>);

/// Test-only weak probe for one VM identity allocation.
#[cfg(test)]
#[derive(Clone)]
pub(crate) struct VmIdentityWeakLivenessProbe(Weak<VmIdentityState>);

#[cfg(test)]
impl VmIdentityWeakLivenessProbe {
    /// Count live strong owners without upgrading the probe.
    pub(crate) fn strong_count(&self) -> usize {
        self.0.strong_count()
    }

    /// Whether the VM identity allocation still has a live strong owner.
    pub(crate) fn is_live(&self) -> bool {
        self.0.upgrade().is_some()
    }
}

impl Default for VmIdentityDomain {
    fn default() -> Self {
        Self::new()
    }
}

impl VmIdentityDomain {
    /// Construct a non-distributed VM identity.
    #[must_use]
    pub fn new() -> Self {
        let (node_entries, membership) = VmNodeEntryDirectory::with_initial_identity(
            non_distributed_wire_identity().atom().clone(),
        );
        Self(Arc::new(VmIdentityState {
            boot_init_pid: OnceLock::new(),
            lifecycle: ArcSwap::from_pointee(VmIdentityLifecycle::NonDistributed { membership }),
            is_terminal: std::sync::atomic::AtomicBool::new(false),
            transition: Mutex::new(()),
            runtime_owner: Arc::new(VmIdentityRuntimeOwnerGroup {
                state: Mutex::new(VmIdentityRuntimeOwnerGroupState {
                    active: 0,
                    closed: false,
                    term_domain_claimed: false,
                }),
            }),
            magic_reference_recovery: Mutex::new(Vec::new()),
            builtin_resource_magic: Mutex::new(BuiltinResourceMagicTable::default()),
            local_ext_seed: next_local_ext_seed(),
            fragment_generation: std::sync::atomic::AtomicU64::new(1),
            node_entries,
        }))
    }

    /// Whether two handles belong to the same VM identity domain.
    #[must_use]
    pub fn same_vm(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    pub(crate) fn mint_fragment_generation(
        &self,
    ) -> Result<std::num::NonZeroU64, FragmentGenerationMintError> {
        loop {
            if self.0.is_terminal.load(AtomicOrdering::Acquire) {
                return Err(FragmentGenerationMintError::Terminal);
            }
            let current = self.0.fragment_generation.load(AtomicOrdering::Relaxed);
            let Some(value) = std::num::NonZeroU64::new(current) else {
                return Err(FragmentGenerationMintError::Exhausted);
            };
            let next = current.checked_add(1).unwrap_or(0);
            if self
                .0
                .fragment_generation
                .compare_exchange_weak(
                    current,
                    next,
                    AtomicOrdering::Relaxed,
                    AtomicOrdering::Relaxed,
                )
                .is_ok()
            {
                return Ok(value);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn mint_fragment_external_owner_generation(
        &self,
    ) -> Result<ExternalOwnerGeneration, FragmentGenerationMintError> {
        self.mint_fragment_generation()
            .map(ExternalOwnerGeneration::new)
    }

    #[cfg(test)]
    pub(crate) fn exhaust_fragment_generation_for_test(&self) {
        self.0.fragment_generation.store(0, AtomicOrdering::Relaxed);
    }

    #[inline]
    pub(crate) fn accepts_fragment_publication(&self) -> bool {
        !self.0.is_terminal.load(AtomicOrdering::Acquire)
    }

    /// Bind this VM identity to its weak magic-reference recovery service.
    ///
    /// Rebinding the same service is harmless. Multiple independently owned
    /// native-resource domains may coexist in one VM, so the identity domain
    /// keeps a deduplicated set of weak services.
    #[doc(hidden)]
    pub fn bind_magic_reference_recovery(&self, recovery: Weak<dyn MagicReferenceRecovery>) {
        let incoming = recovery
            .upgrade()
            .expect("a bound magic-reference recovery service must be live");
        let mut bound = self
            .0
            .magic_reference_recovery
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        bound.retain(|existing| existing.strong_count() != 0);
        if bound
            .iter()
            .filter_map(Weak::upgrade)
            .any(|existing| Arc::ptr_eq(&existing, &incoming))
        {
            return;
        }
        bound.push(recovery);
    }

    /// Mint a fresh magic reference for a built-in resource or reuse the
    /// active reference identity already minted for this allocation.
    #[doc(hidden)]
    pub fn mint_or_reuse_builtin_resource_magic_ref(
        &self,
        candidate_words: [u32; 3],
        resource: &crate::ResourceRef,
    ) -> Result<Ref, VmIdentityError> {
        let mut table = lock_unpoisoned(&self.0.builtin_resource_magic);
        if table.by_ref.len() >= table.sweep_threshold {
            table.by_ref.retain(|_, (weak, _)| weak.strong_count() > 0);
            table.by_ptr.retain(|_, (_, weak)| weak.strong_count() > 0);
            table.sweep_threshold = table.by_ref.len().saturating_mul(2).max(64);
        }
        let ptr_addr = resource.raw_ptr_address();
        if let Some((words, weak)) = table.by_ptr.get(&ptr_addr) {
            if weak.strong_count() > 0 {
                return self.mint_magic_ref(*words);
            }
            let expired_words = *words;
            table.by_ref.remove(&expired_words);
        }
        let reference = self.mint_magic_ref(candidate_words)?;
        table
            .by_ptr
            .insert(ptr_addr, (candidate_words, resource.downgrade_erased()));
        table.by_ref.insert(
            candidate_words,
            (resource.downgrade_erased(), resource.type_name()),
        );
        Ok(reference)
    }

    /// Recover a live payload for one canonical three-word magic reference.
    ///
    /// Missing, expired, foreign, ordinary, and pid-reference identities all
    /// remain ordinary reference terms.
    #[doc(hidden)]
    pub fn recover_magic_reference(&self, reference: &Ref) -> Option<MagicPayload> {
        const PID_MARKER: u32 = 1 << 16;
        const MAGIC_MARKER: u32 = 1 << 17;
        let words: [u32; 3] = reference.local_parts(self)?.try_into().ok()?;
        let [_, marker, _] = words;
        if marker & MAGIC_MARKER == 0 || marker & PID_MARKER != 0 {
            return None;
        }
        let recovery = {
            let mut bound = self
                .0
                .magic_reference_recovery
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            bound.retain(|service| service.strong_count() != 0);
            bound.iter().filter_map(Weak::upgrade).collect::<Vec<_>>()
        };
        if let Some(payload) = recovery
            .into_iter()
            .find_map(|service| service.recover_magic_reference(reference))
        {
            return Some(payload);
        }

        let mut table = lock_unpoisoned(&self.0.builtin_resource_magic);
        if let Some((weak, type_name)) = table.by_ref.get(&words) {
            if let Some(resource_ref) = crate::ResourceRef::from_weak_erased(weak, type_name) {
                return Some(MagicPayload::new(Arc::new(resource_ref)));
            } else {
                table.by_ref.remove(&words);
            }
        }
        None
    }

    /// Read the current node and creation as one consistent snapshot.
    ///
    /// This remains one lock-free `ArcSwap` load on the ordinary projection
    /// path.
    #[doc(hidden)]
    #[must_use]
    pub fn wire_identity(&self) -> VmWireIdentity {
        self.0.lifecycle.load().wire_identity()
    }

    /// Return this VM's opaque `LOCAL_EXT` block-hash seed.
    ///
    /// OTP derives one process-lifetime value from host, OS-process, and time
    /// state during emulator startup. DREAM keeps the equivalent authority on
    /// the VM identity domain because multiple independent VMs can coexist in
    /// one host process. The value is intentionally opaque: only a caller that
    /// already holds the exact domain may create or validate local ETF.
    #[doc(hidden)]
    #[must_use]
    pub fn local_ext_seed(&self) -> u32 {
        self.0.local_ext_seed
    }

    /// Atomically snapshot the exact active distribution identity.
    ///
    /// Unlike separately asking whether the domain accepts local identities
    /// and then reading [`Self::wire_identity`], this classifies lifecycle
    /// state and clones its wire snapshot from one `ArcSwap` load. Runtime
    /// adapters use it when binding state that must never cross an incarnation.
    #[doc(hidden)]
    pub fn active_wire_identity(&self) -> Result<VmWireIdentity, VmActiveIdentityError> {
        let lifecycle = self.0.lifecycle.load();
        match lifecycle.as_ref() {
            VmIdentityLifecycle::NonDistributed { .. } | VmIdentityLifecycle::Activating { .. } => {
                Err(VmActiveIdentityError::Dormant)
            }
            VmIdentityLifecycle::Distributed { wire, .. } => Ok(wire.clone()),
            VmIdentityLifecycle::Terminal { .. } => Err(VmActiveIdentityError::Terminal),
        }
    }

    /// Borrow one complete current wire snapshot for the duration of `f`.
    ///
    /// The ArcSwap guard remains live until the callback returns, so callers
    /// that only need to inspect or encode an identity avoid cloning either
    /// the node name or its canonical atom.
    pub(crate) fn with_wire_identity<R>(&self, f: impl FnOnce(&VmWireIdentity) -> R) -> R {
        let lifecycle = self.0.lifecycle.load();
        match lifecycle.as_ref() {
            VmIdentityLifecycle::NonDistributed { .. } | VmIdentityLifecycle::Activating { .. } => {
                f(&NON_DISTRIBUTED_WIRE_IDENTITY)
            }
            VmIdentityLifecycle::Distributed { wire, .. }
            | VmIdentityLifecycle::Terminal { wire, .. } => f(wire),
        }
    }

    /// Return whether this VM currently has an active or terminal non-default
    /// distribution wire identity without cloning the `nonode@nohost` atom.
    #[doc(hidden)]
    #[inline]
    #[must_use]
    pub fn has_distribution_identity(&self) -> bool {
        let lifecycle = self.0.lifecycle.load();
        match lifecycle.as_ref() {
            VmIdentityLifecycle::NonDistributed { .. } | VmIdentityLifecycle::Activating { .. } => {
                false
            }
            VmIdentityLifecycle::Distributed { wire, .. }
            | VmIdentityLifecycle::Terminal { wire, .. } => wire.atom().as_str() != "nonode@nohost",
        }
    }

    /// Compare `node` against this VM's current wire atom without cloning it.
    #[doc(hidden)]
    #[inline]
    #[must_use]
    pub fn is_wire_node(&self, node: &erly_symbols::Atom) -> bool {
        self.with_wire_identity(|wire| wire.atom() == node)
    }

    /// Retain the first init process admitted by an explicit runtime boot.
    ///
    /// The caller qualifies the actual live boot process. A later admission
    /// never replaces that identity, including after unregistration or exit.
    /// No process or runtime owner is retained by these numeric fields.
    #[doc(hidden)]
    #[must_use]
    pub fn admit_boot_init_process(&self, pid: &Pid) -> bool {
        let Some(parts) = pid.local_parts(self) else {
            return false;
        };
        self.0.boot_init_pid.get_or_init(|| parts);
        true
    }

    /// Project the stable init identity without retaining runtime membership.
    ///
    /// Minimal embeddings without explicit OTP bring-up retain the reserved
    /// numeric pair. Stored fun anchors observe a later boot admission too.
    #[doc(hidden)]
    #[must_use]
    pub fn init_process_pid(&self) -> Pid {
        let (id, serial) = self.0.boot_init_pid.get().copied().unwrap_or((0, 0));
        Pid::from_internal(self.clone(), id, serial)
    }

    /// Mint a pid owned by this VM.
    #[doc(hidden)]
    pub fn mint_pid(&self, id: u32, serial: u32) -> Result<Pid, VmIdentityError> {
        self.ensure_active()?;
        if id >= 1 << 28 {
            return Err(VmIdentityError::PidNumberOutOfRange);
        }
        Ok(Pid::from_internal(self.clone(), id, serial))
    }

    /// Mint a port owned by this VM.
    #[doc(hidden)]
    pub fn mint_port(&self, id: u64) -> Result<Port, VmIdentityError> {
        self.ensure_active()?;
        if id >= 1 << 60 {
            return Err(VmIdentityError::PortNumberOutOfRange);
        }
        Ok(Port::from_internal(self.clone(), id))
    }

    /// Mint a reference owned by this VM.
    #[doc(hidden)]
    pub fn mint_ref(&self, ids: [u32; 3]) -> Result<Ref, VmIdentityError> {
        self.mint_ref_words(&ids)
    }

    /// Mint an ordinary reference with OTP's canonical external word limit.
    ///
    /// This general constructor accepts one through five unmarked words.
    /// OTP's VM-local `list_to_ref/1` parser has the narrower three-or-five
    /// shape and must use [`Self::classify_local_text_ref`] followed by
    /// [`Self::materialize_local_text_ref`].
    #[doc(hidden)]
    pub fn mint_ref_words(&self, ids: &[u32]) -> Result<Ref, VmIdentityError> {
        self.ensure_active()?;
        const REF0_MASK: u32 = (1 << 18) - 1;
        const MARKERS: u32 = (1 << 16) | (1 << 17);
        if ids.is_empty()
            || ids.len() > erly_symbols::REF_MAX_IDS
            || ids[0] > REF0_MASK
            || ids.get(1).is_some_and(|word| word & MARKERS != 0)
        {
            return Err(VmIdentityError::InvalidOrdinaryRef);
        }
        Ok(Ref::from_internal(self.clone(), ids))
    }

    /// Mint a magic/resource reference owned by this VM.
    #[doc(hidden)]
    pub fn mint_magic_ref(&self, ids: [u32; 3]) -> Result<Ref, VmIdentityError> {
        self.ensure_active()?;
        const REF0_MASK: u32 = (1 << 18) - 1;
        const PID_MARKER: u32 = 1 << 16;
        const MAGIC_MARKER: u32 = 1 << 17;
        if ids[0] > REF0_MASK || ids[1] & MAGIC_MARKER == 0 || ids[1] & PID_MARKER != 0 {
            return Err(VmIdentityError::InvalidMagicRef);
        }
        Ok(Ref::from_internal(self.clone(), &ids))
    }

    /// Mint a five-word pid-reference alias owned by this VM.
    #[doc(hidden)]
    pub fn mint_pid_ref(&self, ids: [u32; 5]) -> Result<Ref, VmIdentityError> {
        self.ensure_active()?;
        const REF0_MASK: u32 = (1 << 18) - 1;
        const PID_MARKER: u32 = 1 << 16;
        const MAGIC_MARKER: u32 = 1 << 17;
        if ids[0] > REF0_MASK
            || ids[1] & PID_MARKER == 0
            || ids[1] & MAGIC_MARKER != 0
            || !valid_pid_ref_payload(&ids)
        {
            return Err(VmIdentityError::InvalidPidRef);
        }
        Ok(Ref::from_internal(self.clone(), &ids))
    }

    /// Mint an owner-bearing process alias using the canonical pid-ref layout.
    #[doc(hidden)]
    pub fn mint_process_alias(&self, owner: &Pid) -> Result<Ref, VmIdentityError> {
        let (number, serial) = owner
            .local_parts(self)
            .ok_or(VmIdentityError::InvalidPidRef)?;
        let words = crate::ref_counter_words(crate::next_ref_counter());
        self.mint_pid_ref([
            words[0],
            words[1] | (1 << 16),
            words[2],
            (number << 4) | 3,
            serial,
        ])
    }

    /// Recover the owner encoded by a qualified local pid-reference.
    #[doc(hidden)]
    #[must_use]
    pub fn process_alias_owner(&self, reference: &Ref) -> Option<Pid> {
        let words: &[u32; 5] = reference.local_parts(self)?.try_into().ok()?;
        if words[0] >= 1 << 18 || words[1] & (1 << 16) == 0 || !valid_pid_ref_payload(words) {
            return None;
        }
        self.mint_pid(words[3] >> 4, words[4]).ok()
    }

    /// Classify the encoded words from a VM-local `#Ref<...>` string.
    ///
    /// OTP accepts exactly three ordinary-reference words or five
    /// pid-reference-capable words. Five ordinary words are canonicalized to
    /// the first three internal words. A pid marker has precedence only for a
    /// five-word input; a three-word pid marker falls through to magic lookup
    /// and then ordinary-reference construction in OTP.
    ///
    /// `max_scheduler_id` is the VM's configured total scheduler count. Zero
    /// remains a valid unstamped reference id; a nonzero encoded id must not
    /// exceed this bound.
    ///
    /// This method does not consult a magic-payload registry. Callers must
    /// resolve a [`LocalTextRefKind::MagicCandidate`] through the appropriate
    /// VM-owned service and fall back to an ordinary reference on a miss.
    #[doc(hidden)]
    pub fn classify_local_text_ref(
        &self,
        ids: &[u32],
        max_scheduler_id: u16,
    ) -> Result<LocalTextRef, LocalTextRefError> {
        if matches!(
            self.0.lifecycle.load().as_ref(),
            VmIdentityLifecycle::Terminal { .. }
        ) {
            return Err(LocalTextRefError::Terminal);
        }
        if ids.len() != 3 && ids.len() != 5 {
            return Err(LocalTextRefError::InvalidWordCount);
        }
        if ids[0] >= 1 << 18 {
            return Err(LocalTextRefError::ReferenceNumberOutOfRange);
        }

        const THREAD_ID_MASK: u32 = (1 << 16) - 1;
        const PID_MARKER: u32 = 1 << 16;
        const MAGIC_MARKER: u32 = 1 << 17;
        if ids[1] & THREAD_ID_MASK > u32::from(max_scheduler_id) {
            return Err(LocalTextRefError::SchedulerIdOutOfRange);
        }

        let ordinary_words = [ids[0], ids[1], ids[2]];
        let marker_word = ids[1];
        if marker_word & PID_MARKER != 0 && ids.len() == 5 {
            let words: [u32; 5] = ids
                .try_into()
                .expect("the exact pid-reference length was checked");
            if !valid_pid_ref_payload(&words) {
                return Err(LocalTextRefError::InvalidPidReference);
            }
            return Ok(LocalTextRef {
                shape: LocalTextRefShape::Pid(words),
            });
        }
        if marker_word & MAGIC_MARKER != 0 {
            return Ok(LocalTextRef {
                shape: LocalTextRefShape::MagicCandidate(ordinary_words),
            });
        }
        Ok(LocalTextRef {
            shape: LocalTextRefShape::Ordinary(ordinary_words),
        })
    }

    /// Materialize one reference previously returned by
    /// [`Self::classify_local_text_ref`].
    ///
    /// This is deliberately separate from the general minting constructors.
    /// OTP may fall back to an ordinary reference whose word-one marker bits
    /// remain set after a magic-reference lookup misses, and a valid five-word
    /// pid reference keeps pid precedence even when its magic bit is also set.
    /// Weak magic-payload recovery happens above this identity layer; callers
    /// pass the missed validated magic candidate here for the ordinary
    /// fallback. [`LocalTextRef`]'s private representation prevents another
    /// internal caller from forging a shape that bypasses the classifier's
    /// scheduler or marker validation.
    #[doc(hidden)]
    pub fn materialize_local_text_ref(
        &self,
        classified: LocalTextRef,
    ) -> Result<Ref, VmIdentityError> {
        self.ensure_active()?;
        const REF0_MASK: u32 = (1 << 18) - 1;
        const PID_MARKER: u32 = 1 << 16;
        const MAGIC_MARKER: u32 = 1 << 17;

        match classified.shape {
            LocalTextRefShape::Ordinary(words) => {
                if words[0] > REF0_MASK || words[1] & MAGIC_MARKER != 0 {
                    return Err(VmIdentityError::InvalidOrdinaryRef);
                }
                Ok(Ref::from_internal(self.clone(), &words))
            }
            LocalTextRefShape::Pid(words) => {
                if words[0] > REF0_MASK
                    || words[1] & PID_MARKER == 0
                    || !valid_pid_ref_payload(&words)
                {
                    return Err(VmIdentityError::InvalidPidRef);
                }
                Ok(Ref::from_internal(self.clone(), &words))
            }
            LocalTextRefShape::MagicCandidate(words) => {
                if words[0] > REF0_MASK || words[1] & MAGIC_MARKER == 0 {
                    return Err(VmIdentityError::InvalidMagicRef);
                }
                Ok(Ref::from_internal(self.clone(), &words))
            }
        }
    }

    /// Reserve a node-entry admission without making the name pending.
    #[doc(hidden)]
    pub fn prepare_node_entry(
        &self,
        node: Atom,
    ) -> Result<PreparedVmNodeEntry, IdentityClassificationError> {
        self.0.node_entries.prepare_name(node)
    }

    /// Copy one coherent node-entry snapshot after charging its physical walk.
    ///
    /// The charge callback must only account work; it runs under the directory
    /// lock and must not reenter a node-entry operation. Output reservation and
    /// lazy expiry happen after that charge, including on a refused attempt.
    #[doc(hidden)]
    pub fn snapshot_node_entries(
        &self,
        charge: impl FnOnce(usize),
    ) -> Result<Vec<VmNodeEntrySnapshot>, IdentityClassificationError> {
        self.0.node_entries.snapshot(charge, Instant::now())
    }

    /// Visit connected entries under one coherent directory read.
    ///
    /// Existing native and diagnostic Vec APIs allocate their output according
    /// to their infallible collection contract. This visitor allocates no
    /// temporary snapshot. Both callbacks run under the lock and must not
    /// reenter node-entry operations; borrowed names cannot escape the visit.
    #[doc(hidden)]
    pub fn visit_connected_node_entries(
        &self,
        charge: impl FnOnce(usize),
        mut visit: impl FnMut(&Atom, VmNodeConnectedEntrySnapshot),
    ) {
        let state = lock_unpoisoned(&self.0.node_entries.state);
        charge(state.slots.len());
        for slot in &state.slots {
            if let Some(entry) = &slot.entry
                && let Some(connected) = entry.connected
            {
                visit(&entry.node, connected);
            }
        }
    }

    /// Read one connected entry without retaining its controller.
    #[doc(hidden)]
    pub fn connected_node_entry(&self, node: &Atom) -> Option<VmNodeConnectedEntrySnapshot> {
        let state = lock_unpoisoned(&self.0.node_entries.state);
        state
            .names
            .get(node)
            .and_then(|slot| state.slots[*slot].entry.as_ref())
            .and_then(|entry| entry.connected)
    }

    /// Capture the current exact connected incarnation under its directory lock.
    #[doc(hidden)]
    pub fn connected_node_epoch(&self, node: &Atom) -> Option<VmNodeConnectionEpoch> {
        let state = lock_unpoisoned(&self.0.node_entries.state);
        let slot = *state.names.get(node)?;
        let record = &state.slots[slot];
        let entry = record.entry.as_ref()?;
        entry.connected?;
        Some(VmNodeConnectionEpoch {
            directory: Arc::clone(&self.0.node_entries),
            slot,
            generation: record.generation,
            serial: entry.connection_serial,
        })
    }

    /// Whether one name has a published pending connection reference.
    #[doc(hidden)]
    pub fn node_connection_pending(&self, node: &Atom) -> bool {
        let state = lock_unpoisoned(&self.0.node_entries.state);
        state
            .names
            .get(node)
            .and_then(|slot| state.slots[*slot].entry.as_ref())
            .is_some_and(|entry| entry.pending != 0)
    }

    /// Apply the validated startup deletion delay; None means infinity.
    #[doc(hidden)]
    pub fn set_node_table_gc_delay(&self, seconds: Option<u32>) {
        lock_unpoisoned(&self.0.node_entries.state).delete_delay =
            seconds.map(|value| Duration::from_secs(u64::from(value)));
    }

    /// The configured startup deletion delay; None means infinity.
    #[doc(hidden)]
    pub fn node_table_gc_delay(&self) -> Option<u32> {
        lock_unpoisoned(&self.0.node_entries.state)
            .delete_delay
            .map(|delay| {
                u32::try_from(delay.as_secs()).expect("node deletion delay came from u32 seconds")
            })
    }

    /// Retire at most `budget` unreferenced node-entry slots whose delay elapsed.
    ///
    /// The distribution driver's ordinary polling owns this bounded timer work.
    /// Nodes queries can also expire entries during their charged source walk.
    #[doc(hidden)]
    pub fn retire_node_entries(&self, budget: usize) -> usize {
        self.0.node_entries.retire_step(budget, Instant::now())
    }

    #[cfg(test)]
    pub(crate) fn retained_node_identity_count(&self, node: &Atom) -> usize {
        let state = lock_unpoisoned(&self.0.node_entries.state);
        state
            .names
            .get(node)
            .and_then(|slot| state.slots[*slot].entry.as_ref())
            .map_or(0, |entry| entry.identities)
    }

    #[cfg(test)]
    pub(crate) fn fail_next_node_identity_admission(&self) {
        lock_unpoisoned(&self.0.node_entries.state).fail_admission = true;
    }

    /// Retain an external incarnation in this VM without changing its identity.
    ///
    /// The process-wide lease still prevents wire-identity collisions. This
    /// qualification adds only this VM's live node-name membership, as an OTP
    /// ErlNode retains its DistEntry. It does not reclassify External provenance.
    #[doc(hidden)]
    pub fn retain_external_lease(
        &self,
        lease: &ExternalNodeLease,
    ) -> Result<ExternalNodeLease, IdentityClassificationError> {
        if let ExternalNodeLeaseState::Qualified { membership, .. } = lease.0.as_ref()
            && Arc::ptr_eq(&membership.directory, &self.0.node_entries)
        {
            return Ok(lease.clone());
        }
        let membership = self
            .0
            .node_entries
            .retain_identity(lease.node_atom().clone(), Instant::now())?;
        Ok(ExternalNodeLease(Arc::new(
            ExternalNodeLeaseState::Qualified {
                collision: lease.canonical().clone(),
                membership,
            },
        )))
    }

    /// Classify a source-erased canonical pid for this VM.
    #[doc(hidden)]
    pub fn classify_pid(
        &self,
        value: erly_symbols::Pid,
        external_lease: Option<&ExternalNodeLease>,
    ) -> Result<Pid, IdentityClassificationError> {
        if !self.is_exact_current(value.node(), value.creation())? {
            let lease = external_lease
                .filter(|lease| lease.matches(value.node(), value.creation()))
                .cloned()
                .unwrap_or_else(|| {
                    ExternalNodeLease::acquire_atom(value.node().clone(), value.creation())
                });
            let lease = self.retain_external_lease(&lease)?;
            return Ok(Pid::external_with_lease(value, lease));
        }
        if value.id() >= 1 << 28 {
            return Err(IdentityClassificationError::PidNumberOutOfRange);
        }
        Ok(Pid::from_internal(self.clone(), value.id(), value.serial()))
    }

    /// Classify a source-erased canonical port for this VM.
    #[doc(hidden)]
    pub fn classify_port(
        &self,
        value: erly_symbols::Port,
        external_lease: Option<&ExternalNodeLease>,
    ) -> Result<Port, IdentityClassificationError> {
        if !self.is_exact_current(value.node(), value.creation())? {
            let lease = external_lease
                .filter(|lease| lease.matches(value.node(), value.creation()))
                .cloned()
                .unwrap_or_else(|| {
                    ExternalNodeLease::acquire_atom(value.node().clone(), value.creation())
                });
            let lease = self.retain_external_lease(&lease)?;
            return Ok(Port::external_with_lease(value, lease));
        }
        if value.id() >= 1 << 60 {
            return Err(IdentityClassificationError::PortNumberOutOfRange);
        }
        Ok(Port::from_internal(self.clone(), value.id()))
    }

    /// Classify a source-erased canonical reference for this VM.
    ///
    /// Five-word pid references carry a raw 64-bit internal-pid word in their
    /// last two fields. OTP validates only that word's immediate tag; process
    /// or alias liveness is a later routing concern.
    #[doc(hidden)]
    pub fn classify_ref(
        &self,
        value: erly_symbols::Ref,
        external_lease: Option<&ExternalNodeLease>,
    ) -> Result<Ref, IdentityClassificationError> {
        if !self.is_exact_current(value.node(), value.creation())? {
            let lease = external_lease
                .filter(|lease| lease.matches(value.node(), value.creation()))
                .cloned()
                .unwrap_or_else(|| {
                    ExternalNodeLease::acquire_atom(value.node().clone(), value.creation())
                });
            let lease = self.retain_external_lease(&lease)?;
            return Ok(Ref::external_with_lease(value, lease));
        }

        let ids = value.ids();
        if ids[0] >= 1 << 18 {
            return Err(IdentityClassificationError::ReferenceNumberOutOfRange);
        }

        const PID_MARKER: u32 = 1 << 16;
        let marker_word = ids.get(1).copied().unwrap_or(0);
        if marker_word & PID_MARKER != 0 && ids.len() == 5 {
            let words: [u32; 5] = ids
                .try_into()
                .expect("the exact pid-reference length was checked");
            if !valid_pid_ref_payload(&words) {
                return Err(IdentityClassificationError::InvalidPidReference);
            }
            return Ok(Ref::from_internal(self.clone(), &words));
        }

        // OTP pads shorter ordinary references and truncates longer ordinary
        // or unrecovered magic-reference encodings to its three internal words.
        let words = [
            ids[0],
            ids.get(1).copied().unwrap_or(0),
            ids.get(2).copied().unwrap_or(0),
        ];
        Ok(Ref::from_internal(self.clone(), &words))
    }

    fn is_exact_current(
        &self,
        node: &Atom,
        creation: u32,
    ) -> Result<bool, IdentityClassificationError> {
        let lifecycle = self.0.lifecycle.load();
        let wire = match lifecycle.as_ref() {
            VmIdentityLifecycle::NonDistributed { .. } | VmIdentityLifecycle::Activating { .. } => {
                &*NON_DISTRIBUTED_WIRE_IDENTITY
            }
            VmIdentityLifecycle::Distributed { wire, .. }
            | VmIdentityLifecycle::Terminal { wire, .. } => wire,
        };
        let exact = wire.atom() == node && wire.creation() == creation;
        if exact && matches!(lifecycle.as_ref(), VmIdentityLifecycle::Terminal { .. }) {
            Err(IdentityClassificationError::Terminal)
        } else {
            Ok(exact)
        }
    }

    fn ensure_active(&self) -> Result<(), VmIdentityError> {
        if matches!(
            self.0.lifecycle.load().as_ref(),
            VmIdentityLifecycle::Terminal { .. }
        ) {
            Err(VmIdentityError::Terminal)
        } else {
            Ok(())
        }
    }

    /// Reserve the next distribution incarnation for one coordinator.
    ///
    /// The returned token is intentionally non-cloneable and cannot be
    /// reconstructed from a wire identity. Dropping it before activation rolls
    /// the reservation back. Dropping it after activation leaves the domain
    /// fail-closed in the active state.
    #[doc(hidden)]
    pub fn begin_distribution_incarnation(
        &self,
    ) -> Result<VmIdentityIncarnationToken, VmIdentityLifecycleError> {
        let _transition = lock_unpoisoned(&self.0.transition);
        let current = self.0.lifecycle.load_full();
        match current.as_ref() {
            VmIdentityLifecycle::NonDistributed { membership } => {
                // Reserve stop's bootstrap admission while the original token
                // is still unissued. The seat holds no node membership.
                let bootstrap = self
                    .prepare_node_entry(non_distributed_wire_identity().atom().clone())
                    .map_err(|_| VmIdentityLifecycleError::NodeEntryCapacity)?;
                let owner = Arc::new(VmIdentityIncarnationMarker);
                self.0
                    .lifecycle
                    .store(Arc::new(VmIdentityLifecycle::Activating {
                        owner: owner.clone(),
                        membership: membership.clone(),
                    }));
                Ok(VmIdentityIncarnationToken {
                    domain: self.clone(),
                    owner,
                    bootstrap: Some(bootstrap),
                    finished: false,
                })
            }
            VmIdentityLifecycle::Activating { .. } | VmIdentityLifecycle::Distributed { .. } => {
                let wire = current.wire_identity();
                Err(VmIdentityLifecycleError::DistributionIncarnationOwned {
                    current_node: wire.node().clone(),
                    current_creation: wire.creation(),
                })
            }
            VmIdentityLifecycle::Terminal { .. } => Err(VmIdentityLifecycleError::Terminal),
        }
    }

    /// Commit one complete distribution identity for the reserved incarnation.
    ///
    /// Repeating the exact active snapshot is idempotent only for the same
    /// non-forgeable token. A different coordinator cannot acquire reset or
    /// idempotence authority merely by presenting the same node and creation.
    #[doc(hidden)]
    pub fn activate_distribution(
        &self,
        token: &VmIdentityIncarnationToken,
        reservation: &mut NodeIdentityReservation,
    ) -> Result<(), VmIdentityLifecycleError> {
        let _transition = lock_unpoisoned(&self.0.transition);
        let current = self.0.lifecycle.load_full();
        let wire = reservation.wire_identity();
        let result = match current.as_ref() {
            VmIdentityLifecycle::Activating { owner, .. }
                if token.belongs_to(self) && Arc::ptr_eq(owner, &token.owner) =>
            {
                let prepared = self
                    .prepare_node_entry(wire.atom().clone())
                    .map_err(|_| VmIdentityLifecycleError::NodeEntryCapacity)?;
                let collision = reservation.commit().map_err(|collision| {
                    VmIdentityLifecycleError::IdentityCollision {
                        node: collision.node,
                        creation: collision.creation,
                    }
                })?;
                let lease = ExternalNodeLease(Arc::new(ExternalNodeLeaseState::Qualified {
                    collision,
                    membership: prepared.commit_identity(),
                }));
                self.0
                    .lifecycle
                    .store(Arc::new(VmIdentityLifecycle::Distributed {
                        wire,
                        owner: owner.clone(),
                        lease,
                    }));
                Ok(())
            }
            VmIdentityLifecycle::Distributed {
                wire: active,
                owner,
                ..
            } if token.belongs_to(self) && Arc::ptr_eq(owner, &token.owner) && active == &wire => {
                Ok(())
            }
            VmIdentityLifecycle::Distributed {
                wire: active,
                owner,
                ..
            } if token.belongs_to(self) && Arc::ptr_eq(owner, &token.owner) => {
                Err(VmIdentityLifecycleError::DistributionStillActive {
                    current_node: active.node().clone(),
                    current_creation: active.creation(),
                    requested_node: wire.node().clone(),
                    requested_creation: wire.creation(),
                })
            }
            VmIdentityLifecycle::NonDistributed { .. }
            | VmIdentityLifecycle::Activating { .. }
            | VmIdentityLifecycle::Distributed { .. } => {
                let active = current.wire_identity();
                Err(VmIdentityLifecycleError::DistributionIncarnationOwned {
                    current_node: active.node().clone(),
                    current_creation: active.creation(),
                })
            }
            VmIdentityLifecycle::Terminal { .. } => Err(VmIdentityLifecycleError::Terminal),
        };
        // Keep the old local lease alive until the transition loan is gone.
        drop(_transition);
        drop(current);
        result
    }

    /// Reset to the non-distributed identity after complete distribution stop.
    ///
    /// The lifecycle owner must close admission, fence worker and peer work,
    /// and release every old-incarnation route before consuming the exact
    /// active token in this operation.
    #[doc(hidden)]
    pub fn finish_distribution_stop(
        &self,
        mut token: VmIdentityIncarnationToken,
    ) -> Result<(), VmIdentityLifecycleError> {
        let _transition = lock_unpoisoned(&self.0.transition);
        let current = self.0.lifecycle.load_full();
        let result = match current.as_ref() {
            VmIdentityLifecycle::Activating { owner, .. }
            | VmIdentityLifecycle::Distributed { owner, .. }
                if token.belongs_to(self) && Arc::ptr_eq(owner, &token.owner) =>
            {
                let membership = Arc::new(
                    token
                        .bootstrap
                        .take()
                        .expect("the incarnation token reserves stop admission")
                        .commit_identity(),
                );
                self.0
                    .lifecycle
                    .store(Arc::new(VmIdentityLifecycle::NonDistributed { membership }));
                token.finished = true;
                Ok(())
            }
            VmIdentityLifecycle::NonDistributed { .. }
            | VmIdentityLifecycle::Activating { .. }
            | VmIdentityLifecycle::Distributed { .. } => {
                let active = current.wire_identity();
                Err(VmIdentityLifecycleError::DistributionIncarnationOwned {
                    current_node: active.node().clone(),
                    current_creation: active.creation(),
                })
            }
            VmIdentityLifecycle::Terminal { .. } => Err(VmIdentityLifecycleError::Terminal),
        };
        drop(_transition);
        drop(current);
        result
    }

    /// Freeze this domain at final VM teardown.
    ///
    /// Terminalization is idempotent. The final complete snapshot stays
    /// projectable through retained handles, while every lifecycle mutation is
    /// rejected.
    fn terminalize(&self) {
        let _transition = lock_unpoisoned(&self.0.transition);
        let current = self.0.lifecycle.load_full();
        if matches!(current.as_ref(), VmIdentityLifecycle::Terminal { .. }) {
            return;
        }
        let (wire, lease, membership) = match current.as_ref() {
            VmIdentityLifecycle::Distributed { wire, lease, .. } => {
                (wire.clone(), Some(lease.clone()), None)
            }
            VmIdentityLifecycle::NonDistributed { membership }
            | VmIdentityLifecycle::Activating { membership, .. } => {
                (current.wire_identity(), None, Some(membership.clone()))
            }
            VmIdentityLifecycle::Terminal { .. } => {
                unreachable!("terminal lifecycle returned above")
            }
        };
        self.0
            .lifecycle
            .store(Arc::new(VmIdentityLifecycle::Terminal {
                wire,
                _lease: lease,
                _membership: membership,
            }));
        self.0.is_terminal.store(true, AtomicOrdering::Release);
    }

    #[cfg(test)]
    fn is_terminal(&self) -> bool {
        self.0.is_terminal.load(AtomicOrdering::Acquire)
    }

    pub(crate) fn identity(&self) -> usize {
        Arc::as_ptr(&self.0) as usize
    }

    /// Whether the VM is still able to mint and classify local identities.
    #[doc(hidden)]
    #[must_use]
    #[inline]
    pub fn accepts_local_identity(&self) -> bool {
        !self.0.is_terminal.load(AtomicOrdering::Acquire)
    }

    /// Atomically snapshot a portable distributed identity and its collision
    /// lease.
    ///
    /// Non-distributed domains have no cross-VM ownership claim. A terminal
    /// domain remains portable only when it froze a distributed incarnation.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn portable_identity(&self) -> Option<(VmWireIdentity, ExternalNodeLease)> {
        let lifecycle = self.0.lifecycle.load_full();
        match lifecycle.as_ref() {
            VmIdentityLifecycle::Distributed { wire, lease, .. } => {
                Some((wire.clone(), lease.clone()))
            }
            VmIdentityLifecycle::Terminal {
                wire,
                _lease: Some(lease),
                ..
            } => Some((wire.clone(), lease.clone())),
            VmIdentityLifecycle::NonDistributed { .. }
            | VmIdentityLifecycle::Activating { .. }
            | VmIdentityLifecycle::Terminal { _lease: None, .. } => None,
        }
    }
}

/// Exclusive authority for one coordinator-owned distribution incarnation.
///
/// This token is deliberately non-cloneable. Wire identity equality does not
/// confer lifecycle authority.
#[doc(hidden)]
pub struct VmIdentityIncarnationToken {
    domain: VmIdentityDomain,
    owner: Arc<VmIdentityIncarnationMarker>,
    bootstrap: Option<PreparedVmNodeEntry>,
    finished: bool,
}

impl VmIdentityIncarnationToken {
    fn belongs_to(&self, domain: &VmIdentityDomain) -> bool {
        self.domain.same_vm(domain)
    }
}

impl fmt::Debug for VmIdentityIncarnationToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("VmIdentityIncarnationToken(..)")
    }
}

impl Drop for VmIdentityIncarnationToken {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        let _transition = lock_unpoisoned(&self.domain.0.transition);
        let current = self.domain.0.lifecycle.load_full();
        if let VmIdentityLifecycle::Activating { owner, membership } = current.as_ref()
            && Arc::ptr_eq(owner, &self.owner)
        {
            self.domain
                .0
                .lifecycle
                .store(Arc::new(VmIdentityLifecycle::NonDistributed {
                    membership: membership.clone(),
                }));
        }
    }
}

impl PartialEq for VmIdentityDomain {
    fn eq(&self, other: &Self) -> bool {
        self.same_vm(other)
    }
}

impl Eq for VmIdentityDomain {}

impl PartialOrd for VmIdentityDomain {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for VmIdentityDomain {
    fn cmp(&self, other: &Self) -> Ordering {
        self.identity().cmp(&other.identity())
    }
}

impl Hash for VmIdentityDomain {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.identity().hash(state);
    }
}

impl fmt::Debug for VmIdentityDomain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("VmIdentityDomain(..)")
    }
}

/// The active-runtime lifetime for one [`VmIdentityDomain`].
///
/// Clone this only into components which jointly own the running VM. Ordinary
/// domain handles, terms, native call arenas, and retained host handles do not
/// carry this token. Dropping the last owner terminalizes the domain while
/// those retained projection handles can continue to observe its final wire
/// identity.
#[doc(hidden)]
#[derive(Clone)]
pub struct VmIdentityRuntimeOwner {
    _state: Arc<VmIdentityRuntimeOwnerState>,
}

struct VmIdentityRuntimeOwnerState {
    group: Arc<VmIdentityRuntimeOwnerGroup>,
    domain: VmIdentityDomain,
}

impl Drop for VmIdentityRuntimeOwnerState {
    fn drop(&mut self) {
        let mut state = lock_unpoisoned(&self.group.state);
        assert!(state.active > 0, "runtime-owner count underflow");
        state.active -= 1;
        if state.active == 0 {
            state.closed = true;
            // Publish the terminal lifecycle before releasing the owner-group
            // lock. A concurrent `new` can therefore never observe `closed`
            // while minting and lifecycle transitions still observe an active
            // domain. This is the only group -> transition lock acquisition;
            // lifecycle operations never acquire the owner-group lock.
            self.domain.terminalize();
        }
    }
}

impl VmIdentityRuntimeOwner {
    /// Match the exact identity domain retained by this original runtime owner.
    #[doc(hidden)]
    #[must_use]
    pub fn belongs_to_vm(&self, domain: &VmIdentityDomain) -> bool {
        self._state.domain.same_vm(domain)
    }

    /// Start the active-runtime lifetime for `domain`.
    #[doc(hidden)]
    #[must_use]
    pub fn new(domain: VmIdentityDomain) -> Self {
        let group = Arc::clone(&domain.0.runtime_owner);
        {
            let mut state = lock_unpoisoned(&group.state);
            assert!(
                !state.closed,
                "a terminal VM identity domain cannot acquire a new runtime owner"
            );
            state.active = state
                .active
                .checked_add(1)
                .expect("runtime-owner count exhausted");
        }
        Self {
            _state: Arc::new(VmIdentityRuntimeOwnerState { group, domain }),
        }
    }

    /// Capture a test-only weak VM-identity allocation probe.
    #[cfg(test)]
    pub(crate) fn weak_identity_liveness_probe(&self) -> VmIdentityWeakLivenessProbe {
        VmIdentityWeakLivenessProbe(Arc::downgrade(&self._state.domain.0))
    }

    /// Claim the sole term-domain owner bound to this VM runtime lifetime.
    ///
    /// Clones and independently acquired runtime owners share one claim bit.
    /// Once claimed, the VM identity can never construct or reopen another
    /// term domain, even after the first term domain terminalizes.
    ///
    /// # Errors
    ///
    /// Returns [`TermDomainOwnerClaimRejection::AlreadyClaimed`] after any
    /// runtime owner in this VM identity group has made the one-shot claim.
    #[doc(hidden)]
    pub fn claim_term_domain_owner(
        &self,
    ) -> Result<
        (
            crate::execution_word::term_domain::TermDomainOwner,
            crate::execution_word::term_domain::SchedulerTermLease,
        ),
        TermDomainOwnerClaimRejection,
    > {
        let domain = {
            let mut state = lock_unpoisoned(&self._state.group.state);
            if state.term_domain_claimed {
                return Err(TermDomainOwnerClaimRejection::AlreadyClaimed);
            }
            state.term_domain_claimed = true;
            self._state.domain.clone()
        };
        Ok(crate::execution_word::term_domain::TermDomainOwner::from_runtime_claim(domain))
    }
}

/// Why a runtime identity owner could not claim its VM's term domain.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TermDomainOwnerClaimRejection {
    /// A runtime owner in this exact VM identity group already claimed it.
    AlreadyClaimed,
}

impl fmt::Display for TermDomainOwnerClaimRejection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyClaimed => formatter.write_str("the VM term domain is already claimed"),
        }
    }
}

impl std::error::Error for TermDomainOwnerClaimRejection {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_resource_magic_sweeps_grow_with_live_entries_and_reclaim_dead_entries() {
        struct Payload;
        impl crate::ErasedResource for Payload {
            fn is_closed(&self) -> bool {
                false
            }
            fn force_close(&self) {}
            fn as_any(&self) -> &dyn std::any::Any {
                self
            }
        }
        let vm = VmIdentityDomain::new();
        let mut resources = Vec::new();
        for _ in 0..256 {
            let resource = crate::ResourceRef::from_erased(std::sync::Arc::new(Payload), "payload");
            let candidate =
                crate::identity::magic_ref_counter_words(crate::identity::next_ref_counter());
            let reference = vm
                .mint_or_reuse_builtin_resource_magic_ref(candidate, &resource)
                .unwrap();
            assert_eq!(
                vm.mint_or_reuse_builtin_resource_magic_ref(candidate, &resource)
                    .unwrap(),
                reference
            );
            resources.push(resource);
        }
        {
            let table = lock_unpoisoned(&vm.0.builtin_resource_magic);
            assert_eq!(table.by_ref.len(), 256);
            assert_eq!(table.sweep_threshold, 512);
        }
        resources.truncate(1);
        // Reach the next sweep with fresh live resources. Dead weak entries
        // retire while the surviving resource keeps its original identity.
        for _ in 0..257 {
            let resource = crate::ResourceRef::from_erased(std::sync::Arc::new(Payload), "payload");
            let candidate =
                crate::identity::magic_ref_counter_words(crate::identity::next_ref_counter());
            vm.mint_or_reuse_builtin_resource_magic_ref(candidate, &resource)
                .unwrap();
            resources.push(resource);
        }
        let table = lock_unpoisoned(&vm.0.builtin_resource_magic);
        assert_eq!(table.by_ref.len(), resources.len());
        assert_eq!(table.by_ptr.len(), resources.len());
        assert_eq!(table.sweep_threshold, 514);
    }

    #[test]
    fn boot_init_projection_retains_first_identity_and_original_fun_anchor() {
        let domain = VmIdentityDomain::new();
        let foreign = VmIdentityDomain::new();
        let anchor = domain.mint_pid(0, 0).unwrap();
        assert_eq!(anchor.init_process(), anchor);
        assert!(!domain.admit_boot_init_process(&foreign.mint_pid(19, 3).unwrap()));
        assert_eq!(anchor.init_process(), anchor);
        let init = domain.mint_pid(17, 2).unwrap();
        assert!(domain.admit_boot_init_process(&init));
        assert_eq!(anchor.init_process(), init);
        assert_eq!(anchor.local_parts(&domain), Some((0, 0)));
        assert_eq!(anchor.fun_creator_anchor(), anchor);
        assert!(domain.admit_boot_init_process(&domain.mint_pid(23, 4).unwrap()));
        assert_eq!(domain.init_process_pid(), init);
        assert_eq!(
            foreign.init_process_pid().local_parts(&foreign),
            Some((0, 0))
        );
    }

    use erly_symbols::{Pid as ErlPid, Port as ErlPort, Ref as ErlRef};

    fn wire(name: &str, creation: u32) -> VmWireIdentity {
        VmWireIdentity::new(NodeName::parse(name).unwrap(), creation)
    }

    fn nonode_atom() -> Atom {
        Atom::known("nonode@nohost")
    }

    fn node_entry_names(domain: &VmIdentityDomain) -> Vec<Atom> {
        let mut names = domain
            .snapshot_node_entries(|_| {})
            .unwrap()
            .into_iter()
            .map(|entry| entry.node)
            .collect::<Vec<_>>();
        names.sort();
        names
    }

    fn assert_local_text_ref(
        domain: &VmIdentityDomain,
        ids: &[u32],
        max_scheduler_id: u16,
        kind: LocalTextRefKind,
        words: &[u32],
    ) {
        let classified = domain
            .classify_local_text_ref(ids, max_scheduler_id)
            .expect("text reference should classify");
        assert_eq!(classified.kind(), kind);
        assert_eq!(classified.words(), words);
    }

    #[test]
    fn fragment_local_identity_payload_rejects_malformed_scalar_shells() {
        use LocalIdentityPayloadRejection as Rejection;

        assert_eq!(
            ValidatedLocalIdentityPayload::reference(&[]),
            Err(Rejection::ReferenceWordCount)
        );
        assert_eq!(
            ValidatedLocalIdentityPayload::reference(&[0; erly_symbols::REF_MAX_IDS + 1]),
            Err(Rejection::ReferenceWordCount)
        );
        assert_eq!(
            ValidatedLocalIdentityPayload::reference(&[1_u64 << 32]),
            Err(Rejection::ReferenceWordWidth { index: 0 })
        );
        assert_eq!(
            ValidatedLocalIdentityPayload::reference(&[1 << 18]),
            Err(Rejection::ReferenceNumberOutOfRange)
        );
        for words in [vec![1, 1 << 16], vec![1, 1 << 17, 3, 4]] {
            assert_eq!(
                ValidatedLocalIdentityPayload::reference(&words),
                Err(Rejection::InvalidReferenceMarkerShape)
            );
        }
        assert_eq!(
            ValidatedLocalIdentityPayload::reference(&[1, 1 << 17, 3, 4, 5]),
            Err(Rejection::InvalidReferenceMarkerShape)
        );
        assert_eq!(
            ValidatedLocalIdentityPayload::reference(&[1, 1 << 16, 3, 0, 0]),
            Err(Rejection::InvalidPidReference)
        );

        assert_eq!(
            ValidatedLocalIdentityPayload::port(&[]),
            Err(Rejection::PortWordCount)
        );
        assert_eq!(
            ValidatedLocalIdentityPayload::port(&[1 << 60]),
            Err(Rejection::PortNumberOutOfRange)
        );
        assert_eq!(
            ValidatedLocalIdentityPayload::pid(&[0]),
            Err(Rejection::PidWordCount)
        );
        assert_eq!(
            ValidatedLocalIdentityPayload::pid(&[1 << 28, 0]),
            Err(Rejection::PidNumberOutOfRange)
        );
        assert_eq!(
            ValidatedLocalIdentityPayload::pid(&[1_u64 << 32, 0]),
            Err(Rejection::PidIdWidth)
        );
        assert_eq!(
            ValidatedLocalIdentityPayload::pid(&[0, 1_u64 << 32]),
            Err(Rejection::PidSerialWidth)
        );
    }

    #[test]
    fn process_alias_ref_recovers_only_its_local_encoded_owner() {
        let domain = VmIdentityDomain::new();
        let other = VmIdentityDomain::new();
        let owner = domain.mint_pid((1 << 28) - 1, u32::MAX).unwrap();
        let alias = domain.mint_process_alias(&owner).unwrap();
        assert_eq!(domain.process_alias_owner(&alias), Some(owner));
        assert_eq!(other.process_alias_owner(&alias), None);
        let both_markers =
            Ref::from_internal(domain.clone(), &[1, (1 << 16) | (1 << 17), 0, 0x43, 0]);
        assert_eq!(
            domain.process_alias_owner(&both_markers),
            Some(domain.mint_pid(4, 0).unwrap())
        );
        let ordinary = domain.mint_ref([1, 0, 0]).unwrap();
        assert_eq!(domain.process_alias_owner(&ordinary), None);
        let foreign_owner = other.mint_pid(5, 7).unwrap();
        assert!(domain.mint_process_alias(&foreign_owner).is_err());
    }

    #[test]
    fn fragment_local_identity_payload_materializes_against_current_vm_identity() {
        use std::collections::hash_map::DefaultHasher;

        fn digest(value: &Ref) -> u64 {
            let mut hasher = DefaultHasher::new();
            value.hash(&mut hasher);
            hasher.finish()
        }

        let domain = VmIdentityDomain::new();
        let ordinary_short = ValidatedLocalIdentityPayload::reference(&[7, 9]).unwrap();
        let ordinary_wide = ValidatedLocalIdentityPayload::reference(&[7, 9, 0, 0, 0]).unwrap();
        let pid_fallback = ValidatedLocalIdentityPayload::reference(&[7, 1 << 16, 3]).unwrap();
        let magic_fallback = ValidatedLocalIdentityPayload::reference(&[7, 1 << 17, 3]).unwrap();
        let both_fallback =
            ValidatedLocalIdentityPayload::reference(&[7, (1 << 16) | (1 << 17), 3]).unwrap();
        let pid_ref =
            ValidatedLocalIdentityPayload::reference(&[1, (1 << 16) | (1 << 17), 3, 0x43, 0])
                .unwrap();
        let port = ValidatedLocalIdentityPayload::port(&[(1 << 60) - 1]).unwrap();
        let pid =
            ValidatedLocalIdentityPayload::pid(&[(1 << 28) - 1, u64::from(u32::MAX)]).unwrap();

        for len in 1..=erly_symbols::REF_MAX_IDS {
            let mut words = [0_u64; erly_symbols::REF_MAX_IDS];
            words[0] = 13;
            let payload = ValidatedLocalIdentityPayload::reference(&words[..len]).unwrap();
            let LocalIdentityMaterialization::Ref(reference) = payload.materialize(&domain) else {
                panic!("ordinary reference materialized as the wrong family");
            };
            let expected = words[..len]
                .iter()
                .copied()
                .map(|word| u32::try_from(word).unwrap())
                .collect::<Vec<_>>();
            assert_eq!(reference.local_parts(&domain), Some(expected.as_slice()));
        }

        let LocalIdentityMaterialization::Ref(short) = ordinary_short.materialize(&domain) else {
            panic!("ordinary ref materialized as the wrong family");
        };
        let LocalIdentityMaterialization::Ref(wide) = ordinary_wide.materialize(&domain) else {
            panic!("ordinary ref materialized as the wrong family");
        };
        let LocalIdentityMaterialization::Ref(pid_fallback) = pid_fallback.materialize(&domain)
        else {
            panic!("pid-marker fallback materialized as the wrong family");
        };
        let LocalIdentityMaterialization::Ref(magic_fallback) = magic_fallback.materialize(&domain)
        else {
            panic!("magic-marker fallback materialized as the wrong family");
        };
        let LocalIdentityMaterialization::Ref(both_fallback) = both_fallback.materialize(&domain)
        else {
            panic!("combined-marker fallback materialized as the wrong family");
        };
        let LocalIdentityMaterialization::Ref(pid_ref) = pid_ref.materialize(&domain) else {
            panic!("pid-ref materialized as the wrong family");
        };
        let LocalIdentityMaterialization::Port(port) = port.materialize(&domain) else {
            panic!("port materialized as the wrong family");
        };
        let LocalIdentityMaterialization::Pid(pid) = pid.materialize(&domain) else {
            panic!("pid materialized as the wrong family");
        };

        assert_eq!(short.local_parts(&domain), Some(&[7, 9][..]));
        assert_eq!(wide.local_parts(&domain), Some(&[7, 9, 0, 0, 0][..]));
        assert_eq!(short, wide);
        assert_eq!(digest(&short), digest(&wide));
        assert_eq!(
            pid_fallback.local_parts(&domain),
            Some(&[7, 1 << 16, 3][..])
        );
        assert_eq!(
            magic_fallback.local_parts(&domain),
            Some(&[7, 1 << 17, 3][..])
        );
        assert_eq!(
            both_fallback.local_parts(&domain),
            Some(&[7, (1 << 16) | (1 << 17), 3][..])
        );
        assert_eq!(
            pid_ref.local_parts(&domain),
            Some(&[1, (1 << 16) | (1 << 17), 3, 0x43, 0][..])
        );
        assert_eq!(port.local_parts(&domain), Some((1 << 60) - 1));
        assert_eq!(pid.local_parts(&domain), Some(((1 << 28) - 1, u32::MAX)));
    }

    #[test]
    fn source_erased_classifier_uses_exact_domain_and_otp_numeric_bounds() {
        let domain = VmIdentityDomain::new();
        assert_eq!(
            domain.mint_pid(1 << 28, 0),
            Err(VmIdentityError::PidNumberOutOfRange)
        );
        assert_eq!(
            domain.mint_port(1 << 60),
            Err(VmIdentityError::PortNumberOutOfRange)
        );
        assert_eq!(
            domain.mint_pid_ref([1, 1 << 16, 0, 0, 0]),
            Err(VmIdentityError::InvalidPidRef)
        );
        let local = domain
            .classify_pid(ErlPid::new(nonode_atom(), 7, 3, 0), None)
            .unwrap();
        assert_eq!(local.local_parts(&domain), Some((7, 3)));

        let foreign = domain
            .classify_pid(
                ErlPid::new(Atom::known("peer@classify.test"), 7, 3, 4),
                None,
            )
            .unwrap();
        assert_eq!(foreign.local_parts(&domain), None);

        assert_eq!(
            domain.classify_pid(ErlPid::new(nonode_atom(), 1 << 28, 0, 0), None),
            Err(IdentityClassificationError::PidNumberOutOfRange)
        );
        assert_eq!(
            domain.classify_port(ErlPort::new(nonode_atom(), 1 << 60, 0), None),
            Err(IdentityClassificationError::PortNumberOutOfRange)
        );
    }

    #[test]
    fn reference_classifier_matches_otp_pid_marker_precedence_and_fallback() {
        const PID: u32 = 1 << 16;
        const MAGIC: u32 = 1 << 17;
        let domain = VmIdentityDomain::new();

        let four = ErlRef::new(nonode_atom(), 0, &[1, PID, 3, 4]).unwrap();
        let classified = domain.classify_ref(four, None).unwrap();
        assert_eq!(classified.local_parts(&domain), Some(&[1, PID, 3][..]));

        let both = [1, PID | MAGIC, 3, 0x0000_0043, 0];
        let valid = domain
            .classify_ref(ErlRef::new(nonode_atom(), 0, &both).unwrap(), None)
            .unwrap();
        assert_eq!(valid.local_parts(&domain), Some(&both[..]));

        assert_eq!(
            domain.classify_ref(
                ErlRef::new(nonode_atom(), 0, &[1, PID | MAGIC, 3, 4, 5]).unwrap(),
                None,
            ),
            Err(IdentityClassificationError::InvalidPidReference)
        );
    }

    #[test]
    fn local_text_reference_classifier_matches_otp_shape_matrix() {
        const PID: u32 = 1 << 16;
        const MAGIC: u32 = 1 << 17;
        let domain = VmIdentityDomain::new();

        for ids in [
            vec![1],
            vec![1, 0],
            vec![1, 0, 3, 4],
            vec![1, 0, 3, 4, 5, 6],
        ] {
            assert_eq!(
                domain.classify_local_text_ref(&ids, 4),
                Err(LocalTextRefError::InvalidWordCount),
                "word-count case {ids:?}"
            );
        }

        assert_local_text_ref(
            &domain,
            &[1, 2, 3],
            4,
            LocalTextRefKind::Ordinary,
            &[1, 2, 3],
        );
        assert_local_text_ref(
            &domain,
            &[1, 2, 3, 4, 5],
            4,
            LocalTextRefKind::Ordinary,
            &[1, 2, 3],
        );
        assert_local_text_ref(
            &domain,
            &[1, PID, 3],
            4,
            LocalTextRefKind::Ordinary,
            &[1, PID, 3],
        );
        assert_local_text_ref(
            &domain,
            &[1, MAGIC, 3],
            4,
            LocalTextRefKind::MagicCandidate,
            &[1, MAGIC, 3],
        );
        assert_local_text_ref(
            &domain,
            &[1, PID | MAGIC, 3],
            4,
            LocalTextRefKind::MagicCandidate,
            &[1, PID | MAGIC, 3],
        );
        assert_local_text_ref(
            &domain,
            &[1, MAGIC, 3, 4, 5],
            4,
            LocalTextRefKind::MagicCandidate,
            &[1, MAGIC, 3],
        );
    }

    #[test]
    fn local_text_reference_classifier_checks_bounds_and_pid_payload() {
        const PID: u32 = 1 << 16;
        const MAGIC: u32 = 1 << 17;
        let domain = VmIdentityDomain::new();

        assert_local_text_ref(
            &domain,
            &[(1 << 18) - 1, 0, 0],
            4,
            LocalTextRefKind::Ordinary,
            &[(1 << 18) - 1, 0, 0],
        );
        assert_eq!(
            domain.classify_local_text_ref(&[1 << 18, 0, 0], 4),
            Err(LocalTextRefError::ReferenceNumberOutOfRange)
        );
        assert_local_text_ref(
            &domain,
            &[1, 4, 0],
            4,
            LocalTextRefKind::Ordinary,
            &[1, 4, 0],
        );
        assert_eq!(
            domain.classify_local_text_ref(&[1, 5, 0], 4),
            Err(LocalTextRefError::SchedulerIdOutOfRange)
        );

        let valid_pid = [1, PID, 3, 0x43, 0];
        assert_local_text_ref(&domain, &valid_pid, 4, LocalTextRefKind::Pid, &valid_pid);
        let valid_both = [1, PID | MAGIC, 3, 0x43, 0];
        assert_local_text_ref(&domain, &valid_both, 4, LocalTextRefKind::Pid, &valid_both);
        assert_eq!(
            domain.classify_local_text_ref(&[1, PID, 3, 0x44, 0], 4),
            Err(LocalTextRefError::InvalidPidReference)
        );
    }

    #[test]
    fn local_text_reference_materializer_preserves_otp_marker_fallbacks() {
        const PID: u32 = 1 << 16;
        const MAGIC: u32 = 1 << 17;
        let domain = VmIdentityDomain::new();

        let classified = domain.classify_local_text_ref(&[1, PID, 3], 4).unwrap();
        let short_pid = domain.materialize_local_text_ref(classified).unwrap();
        assert_eq!(
            short_pid.local_parts(&domain),
            Some(&[1, PID, 3][..]),
            "a three-word pid marker remains an ordinary reference"
        );

        let classified = domain
            .classify_local_text_ref(&[1, PID | MAGIC, 3], 4)
            .unwrap();
        let missed_magic = domain.materialize_local_text_ref(classified).unwrap();
        assert_eq!(
            missed_magic.local_parts(&domain),
            Some(&[1, PID | MAGIC, 3][..]),
            "a missed magic lookup preserves the three encoded identity words"
        );

        let pid_and_magic = [1, PID | MAGIC, 3, 0x43, 0];
        let classified = domain.classify_local_text_ref(&pid_and_magic, 4).unwrap();
        let pid_ref = domain.materialize_local_text_ref(classified).unwrap();
        assert_eq!(
            pid_ref.local_parts(&domain),
            Some(&pid_and_magic[..]),
            "a valid five-word pid keeps precedence when the magic bit is also set"
        );
    }

    #[test]
    fn local_text_reference_materializer_only_accepts_classifier_results() {
        const PID: u32 = 1 << 16;
        let domain = VmIdentityDomain::new();

        assert_eq!(
            domain.classify_local_text_ref(&[1, 1, 3], 0),
            Err(LocalTextRefError::SchedulerIdOutOfRange)
        );
        assert_eq!(
            domain.classify_local_text_ref(&[1, PID, 3, 4], 4),
            Err(LocalTextRefError::InvalidWordCount)
        );
        assert_eq!(
            domain.classify_local_text_ref(&[1, PID, 3, 0x44, 0], 4),
            Err(LocalTextRefError::InvalidPidReference)
        );
    }

    #[test]
    fn local_text_reference_classifier_rejects_a_terminal_domain() {
        let domain = VmIdentityDomain::new();
        let owner = VmIdentityRuntimeOwner::new(domain.clone());
        drop(owner);

        assert_eq!(
            domain.classify_local_text_ref(&[1, 0, 0], 1),
            Err(LocalTextRefError::Terminal)
        );
    }

    #[test]
    fn exact_current_classifier_rejects_terminal_domain() {
        let domain = VmIdentityDomain::new();
        let owner = VmIdentityRuntimeOwner::new(domain.clone());
        let pid = domain.mint_pid(1, 0).unwrap();
        let port = domain.mint_port(1).unwrap();
        let reference = domain.mint_ref([1, 0, 0]).unwrap();
        assert_eq!(pid.local_parts(&domain), Some((1, 0)));
        assert_eq!(port.local_parts(&domain), Some(1));
        assert_eq!(reference.local_parts(&domain), Some(&[1, 0, 0][..]));
        drop(owner);
        assert_eq!(pid.local_parts(&domain), None);
        assert_eq!(port.local_parts(&domain), None);
        assert_eq!(reference.local_parts(&domain), None);
        assert_eq!(
            domain.classify_pid(ErlPid::new(nonode_atom(), 1, 0, 0), None),
            Err(IdentityClassificationError::Terminal)
        );
    }

    #[test]
    fn fragment_generation_issues_maximum_once_then_terminalizes_exhaustion() {
        let mut cursor = FragmentGenerationCursor::Running(std::num::NonZeroU64::MAX);
        assert_eq!(cursor.mint().unwrap(), std::num::NonZeroU64::MAX);
        assert_eq!(cursor.mint(), Err(FragmentGenerationMintError::Exhausted));
        assert_eq!(cursor.mint(), Err(FragmentGenerationMintError::Exhausted));
    }

    #[test]
    fn clones_share_one_domain_and_independent_vms_do_not_alias() {
        assert_eq!(
            std::mem::size_of::<VmIdentityDomain>(),
            std::mem::size_of::<usize>(),
            "the shared VM capability remains one pointer-sized handle"
        );
        assert_eq!(
            std::mem::size_of::<VmIdentityRuntimeOwner>(),
            std::mem::size_of::<usize>(),
            "the runtime owner remains one pointer-sized handle"
        );
        let first = VmIdentityDomain::new();
        let clone = first.clone();
        let second = VmIdentityDomain::new();

        assert!(first.same_vm(&clone));
        assert_eq!(first, clone);
        assert!(!first.same_vm(&second));
        assert_ne!(first, second);
        assert_eq!(first.wire_identity(), second.wire_identity());
        assert_eq!(first.local_ext_seed(), clone.local_ext_seed());
        assert_ne!(
            first.local_ext_seed(),
            second.local_ext_seed(),
            "independent in-process VMs must reject each other's LOCAL_EXT bytes"
        );
    }

    #[test]
    fn local_node_membership_preserves_abort_and_admission_refusal() {
        let domain = VmIdentityDomain::new();
        let bootstrap = nonode_atom();
        assert_eq!(domain.retained_node_identity_count(&bootstrap), 1);
        domain.fail_next_node_identity_admission();
        assert!(matches!(
            domain.begin_distribution_incarnation(),
            Err(VmIdentityLifecycleError::NodeEntryCapacity)
        ));
        assert_eq!(domain.wire_identity(), non_distributed_wire_identity());
        assert_eq!(
            domain.0.node_entries.state.lock().unwrap().prepared_names,
            0
        );

        let token = domain.begin_distribution_incarnation().unwrap();
        assert_eq!(
            domain.0.node_entries.state.lock().unwrap().prepared_names,
            1
        );
        let named = NodeName::parse("local-admission@identity.test").unwrap();
        let mut reservation = NodeIdentityReservation::select(named.clone(), 4);
        domain.fail_next_node_identity_admission();
        assert_eq!(
            domain.activate_distribution(&token, &mut reservation),
            Err(VmIdentityLifecycleError::NodeEntryCapacity)
        );
        assert!(matches!(
            reservation.state,
            NodeIdentityReservationState::Pending
        ));
        assert_eq!(domain.wire_identity(), non_distributed_wire_identity());
        assert_eq!(domain.retained_node_identity_count(&bootstrap), 1);
        assert_eq!(domain.retained_node_identity_count(named.as_atom()), 0);
        assert_eq!(
            domain.0.node_entries.state.lock().unwrap().prepared_names,
            1
        );
        drop(token);
        assert_eq!(
            domain.0.node_entries.state.lock().unwrap().prepared_names,
            0
        );
        assert_eq!(domain.retained_node_identity_count(&bootstrap), 1);
        assert!(matches!(
            domain.0.lifecycle.load().as_ref(),
            VmIdentityLifecycle::NonDistributed { .. }
        ));

        let token = domain.begin_distribution_incarnation().unwrap();
        domain
            .activate_distribution(&token, &mut reservation)
            .unwrap();
        domain.finish_distribution_stop(token).unwrap();
        assert_eq!(
            domain.0.node_entries.state.lock().unwrap().prepared_names,
            0
        );
        assert_eq!(domain.retained_node_identity_count(&bootstrap), 1);
    }

    #[test]
    fn local_node_retirement_reuses_directory_leases_and_reserved_stop_admission() {
        for retain_bootstrap in [false, true] {
            let domain = VmIdentityDomain::new();
            domain.set_node_table_gc_delay(Some(0));
            let bootstrap = nonode_atom();
            let bootstrap_ref = retain_bootstrap.then(|| {
                let canonical = ExternalNodeLease::acquire_atom(bootstrap.clone(), 0);
                Ref::external_with_lease(
                    ErlRef::new(bootstrap.clone(), 0, &[1, 2, 3]).unwrap(),
                    domain.retain_external_lease(&canonical).unwrap(),
                )
            });
            let token = domain.begin_distribution_incarnation().unwrap();
            let named = NodeName::parse("local-retirement@identity.test").unwrap();
            let mut reservation = NodeIdentityReservation::select(named.clone(), 4);
            domain
                .activate_distribution(&token, &mut reservation)
                .unwrap();
            domain.retire_node_entries(8);
            assert_eq!(
                domain
                    .0
                    .node_entries
                    .state
                    .lock()
                    .unwrap()
                    .names
                    .contains_key(&bootstrap),
                retain_bootstrap,
                "a reservation alone must not keep the former local node known"
            );
            let (wire, lease) = domain.portable_identity().unwrap();
            let named_ref = Ref::external_with_lease(
                ErlRef::new(named.as_atom().clone(), wire.creation(), &[4, 5, 6]).unwrap(),
                lease,
            );
            drop(reservation);
            // Interleaved admissions must preserve the token's original seat.
            let unrelated = domain
                .prepare_node_entry(Atom::known("interleaved@identity.test"))
                .unwrap();
            drop(unrelated);
            domain.fail_next_node_identity_admission();
            domain.finish_distribution_stop(token).unwrap();
            {
                let mut state = domain.0.node_entries.state.lock().unwrap();
                assert!(
                    state.fail_admission,
                    "stop consumes reserved storage, without admission"
                );
                state.fail_admission = false;
                assert_eq!(state.prepared_names, 0);
            }
            assert_eq!(domain.wire_identity(), non_distributed_wire_identity());
            domain.retire_node_entries(8);
            assert_eq!(domain.retained_node_identity_count(named.as_atom()), 1);
            assert_eq!(
                domain.retained_node_identity_count(&bootstrap),
                1 + usize::from(retain_bootstrap)
            );
            drop((named_ref, bootstrap_ref));
            domain.retire_node_entries(8);
            let entries = domain.snapshot_node_entries(|_| {}).unwrap();
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].node, bootstrap);
            assert_eq!(domain.retained_node_identity_count(&bootstrap), 1);
        }
    }

    #[test]
    fn selection_clamps_small_creations_and_increments_past_live_pairs() {
        let node = NodeName::parse("selection@registry.test").unwrap();
        let _four = ExternalNodeLease::acquire(node.clone(), 4);
        let _five = ExternalNodeLease::acquire(node.clone(), 5);

        let selected = NodeIdentityReservation::select(node.clone(), 1);
        let wire = selected.wire_identity();
        assert_eq!(wire, VmWireIdentity::new(node.clone(), 6));
        assert!(
            std::ptr::eq(wire.atom().as_str().as_ptr(), node.as_str().as_ptr()),
            "creation probing must retain the input node atom backing"
        );
    }

    #[test]
    fn independent_domains_cannot_activate_the_same_requested_pair() {
        let node = NodeName::parse("independent@registry.test").unwrap();
        let first_domain = VmIdentityDomain::new();
        let first_token = first_domain.begin_distribution_incarnation().unwrap();
        let mut first = NodeIdentityReservation::select(node.clone(), 0);
        first_domain
            .activate_distribution(&first_token, &mut first)
            .unwrap();

        let second_domain = VmIdentityDomain::new();
        let second_token = second_domain.begin_distribution_incarnation().unwrap();
        let mut second = NodeIdentityReservation::select(node.clone(), 0);
        second_domain
            .activate_distribution(&second_token, &mut second)
            .unwrap();

        assert_eq!(
            first_domain.wire_identity(),
            VmWireIdentity::new(node.clone(), 4)
        );
        assert_eq!(second_domain.wire_identity(), VmWireIdentity::new(node, 5));
    }

    #[test]
    fn selection_wraps_from_the_last_creation_back_to_four() {
        let node = NodeName::parse("wrap@registry.test").unwrap();
        let _last = ExternalNodeLease::acquire(node.clone(), u32::MAX);

        let selected = NodeIdentityReservation::select(node.clone(), u32::MAX);
        assert_eq!(selected.wire_identity(), VmWireIdentity::new(node, 4));
    }

    #[test]
    fn exact_live_pair_is_reference_counted_until_the_last_lease_drops() {
        let node = NodeName::parse("refcount@registry.test").unwrap();
        let first = ExternalNodeLease::acquire(node.clone(), 44);
        let second = ExternalNodeLease::acquire(node.clone(), 44);

        assert!(NodeIdentityReservation::exact(node.clone(), 44).is_err());
        drop(first);
        assert!(NodeIdentityReservation::exact(node.clone(), 44).is_err());
        drop(second);
        assert!(NodeIdentityReservation::exact(node, 44).is_ok());
    }

    #[test]
    fn dropping_an_uncommitted_exact_reservation_rolls_back() {
        let node = NodeName::parse("rollback@registry.test").unwrap();
        let reservation = NodeIdentityReservation::exact(node.clone(), 45).unwrap();

        assert!(NodeIdentityReservation::exact(node.clone(), 45).is_err());
        drop(reservation);
        assert!(NodeIdentityReservation::exact(node, 45).is_ok());
    }

    #[test]
    fn an_external_carrier_that_wins_before_commit_invalidates_the_reservation() {
        let node = NodeName::parse("commit-race@registry.test").unwrap();
        let domain = VmIdentityDomain::new();
        let token = domain.begin_distribution_incarnation().unwrap();
        let mut reservation = NodeIdentityReservation::exact(node.clone(), 46).unwrap();
        let external = ExternalNodeLease::acquire(node.clone(), 46);

        assert_eq!(
            domain.activate_distribution(&token, &mut reservation),
            Err(VmIdentityLifecycleError::IdentityCollision {
                node: node.clone(),
                creation: 46,
            })
        );
        drop(reservation);
        assert!(NodeIdentityReservation::exact(node.clone(), 46).is_err());
        drop(external);
        assert!(NodeIdentityReservation::exact(node, 46).is_ok());
    }

    #[test]
    fn concurrent_selection_never_reserves_the_same_pair_twice() {
        use std::collections::HashSet;
        use std::sync::Barrier;

        const WORKERS: usize = 12;
        let node = NodeName::parse("concurrent@registry.test").unwrap();
        let barrier = Arc::new(Barrier::new(WORKERS + 1));
        let mut workers = Vec::new();
        for _ in 0..WORKERS {
            let node = node.clone();
            let barrier = Arc::clone(&barrier);
            workers.push(std::thread::spawn(move || {
                let reservation = NodeIdentityReservation::select(node, 4);
                let creation = reservation.wire_identity().creation();
                barrier.wait();
                creation
            }));
        }
        barrier.wait();

        let creations: HashSet<_> = workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect();
        assert_eq!(creations.len(), WORKERS);
    }

    #[test]
    fn lifecycle_requires_complete_stop_before_rebind() {
        let domain = VmIdentityDomain::new();
        let first = wire("lifecycle-first@host", 11);
        let second = wire("lifecycle-second@host", 22);

        let first_token = domain.begin_distribution_incarnation().unwrap();
        let mut first_reservation =
            NodeIdentityReservation::exact(first.node().clone(), first.creation()).unwrap();
        domain
            .activate_distribution(&first_token, &mut first_reservation)
            .unwrap();
        domain
            .activate_distribution(&first_token, &mut first_reservation)
            .unwrap();
        let mut second_reservation =
            NodeIdentityReservation::exact(second.node().clone(), second.creation()).unwrap();
        assert_eq!(
            domain.activate_distribution(&first_token, &mut second_reservation),
            Err(VmIdentityLifecycleError::DistributionStillActive {
                current_node: first.node().clone(),
                current_creation: first.creation(),
                requested_node: second.node().clone(),
                requested_creation: second.creation(),
            })
        );
        assert_eq!(domain.wire_identity(), first);

        domain.finish_distribution_stop(first_token).unwrap();
        assert_eq!(domain.wire_identity(), non_distributed_wire_identity());
        let second_token = domain.begin_distribution_incarnation().unwrap();
        domain
            .activate_distribution(&second_token, &mut second_reservation)
            .unwrap();
        assert_eq!(domain.wire_identity(), second);
    }

    #[test]
    fn only_the_exact_incarnation_token_can_reset_an_active_domain() {
        let domain = VmIdentityDomain::new();
        let active = wire("active@host", 31);
        let token = domain.begin_distribution_incarnation().unwrap();
        let mut reservation =
            NodeIdentityReservation::exact(active.node().clone(), active.creation()).unwrap();
        domain
            .activate_distribution(&token, &mut reservation)
            .unwrap();
        drop(reservation);

        assert!(matches!(
            domain.begin_distribution_incarnation(),
            Err(VmIdentityLifecycleError::DistributionIncarnationOwned {
                current_node,
                current_creation: 31,
            }) if current_node == *active.node()
        ));
        drop(token);
        assert_eq!(
            domain.wire_identity(),
            active,
            "dropping active authority must fail closed"
        );
    }

    #[test]
    fn abandoned_pre_activation_reservation_rolls_back() {
        let domain = VmIdentityDomain::new();
        assert_eq!(
            domain.active_wire_identity(),
            Err(VmActiveIdentityError::Dormant)
        );
        let token = domain.begin_distribution_incarnation().unwrap();
        assert_eq!(
            domain.active_wire_identity(),
            Err(VmActiveIdentityError::Dormant)
        );
        drop(token);

        assert_eq!(domain.wire_identity(), non_distributed_wire_identity());
        assert!(domain.begin_distribution_incarnation().is_ok());
    }

    #[test]
    fn last_runtime_owner_freezes_retained_projection_and_rejects_mutation() {
        let domain = VmIdentityDomain::new();
        let retained = domain.clone();
        let active = wire("dream@host", 17);
        let token = domain.begin_distribution_incarnation().unwrap();
        let mut reservation =
            NodeIdentityReservation::exact(active.node().clone(), active.creation()).unwrap();
        domain
            .activate_distribution(&token, &mut reservation)
            .unwrap();
        drop(reservation);
        assert_eq!(domain.active_wire_identity(), Ok(active.clone()));

        let owner = VmIdentityRuntimeOwner::new(domain.clone());
        let sibling_owner = owner.clone();
        drop(owner);
        assert!(!domain.is_terminal());

        drop(sibling_owner);
        assert!(domain.is_terminal());
        assert_eq!(
            domain.active_wire_identity(),
            Err(VmActiveIdentityError::Terminal)
        );
        assert_eq!(retained.wire_identity(), active);
        assert_eq!(
            retained.finish_distribution_stop(token),
            Err(VmIdentityLifecycleError::Terminal)
        );
        assert!(matches!(
            retained.begin_distribution_incarnation(),
            Err(VmIdentityLifecycleError::Terminal)
        ));
        assert!(
            NodeIdentityReservation::exact(active.node().clone(), active.creation()).is_err(),
            "a distributed terminal domain retains its exact live pair"
        );
        drop(domain);
        assert!(
            NodeIdentityReservation::exact(active.node().clone(), active.creation()).is_err(),
            "a retained projection keeps the terminal pair live"
        );
        drop(retained);
        assert!(
            NodeIdentityReservation::exact(active.node().clone(), active.creation()).is_ok(),
            "the pair becomes reusable after the final retained domain owner drops"
        );
    }

    #[test]
    fn separately_acquired_runtime_owners_share_one_last_drop_group() {
        let domain = VmIdentityDomain::new();
        let retained = domain.clone();
        let first = VmIdentityRuntimeOwner::new(domain.clone());
        let second = VmIdentityRuntimeOwner::new(domain);

        drop(first);
        assert!(!retained.is_terminal());
        drop(second);
        assert!(retained.is_terminal());
    }

    #[test]
    fn terminal_domain_rejects_a_new_runtime_owner_group() {
        let domain = VmIdentityDomain::new();
        drop(VmIdentityRuntimeOwner::new(domain.clone()));

        assert!(std::panic::catch_unwind(|| VmIdentityRuntimeOwner::new(domain)).is_err());
    }

    #[test]
    fn observable_owner_group_close_precedes_concurrent_mint_and_transition_rejection() {
        use std::sync::Barrier;

        let domain = VmIdentityDomain::new();
        let owner = VmIdentityRuntimeOwner::new(domain.clone());
        let group = Arc::clone(&domain.0.runtime_owner);
        std::thread::spawn(move || drop(owner)).join().unwrap();

        let state = group.state.lock().unwrap();
        assert!(state.closed);
        assert!(
            domain.is_terminal(),
            "closed must not become observable before terminal lifecycle publication"
        );
        drop(state);

        let barrier = Arc::new(Barrier::new(3));
        let mint_domain = domain.clone();
        let mint_barrier = Arc::clone(&barrier);
        let mint = std::thread::spawn(move || {
            mint_barrier.wait();
            mint_domain.mint_pid(1, 0)
        });
        let transition_domain = domain.clone();
        let transition_barrier = Arc::clone(&barrier);
        let transition = std::thread::spawn(move || {
            transition_barrier.wait();
            transition_domain.begin_distribution_incarnation()
        });
        barrier.wait();

        assert_eq!(mint.join().unwrap(), Err(VmIdentityError::Terminal));
        assert!(matches!(
            transition.join().unwrap(),
            Err(VmIdentityLifecycleError::Terminal)
        ));
    }

    #[test]
    fn non_distributed_terminal_snapshot_remains_encodable() {
        let domain = VmIdentityDomain::new();
        let retained = domain.clone();
        drop(VmIdentityRuntimeOwner::new(domain));

        assert!(retained.is_terminal());
        assert_eq!(retained.wire_identity(), non_distributed_wire_identity());
    }

    #[test]
    fn concurrent_readers_never_observe_a_torn_wire_identity() {
        let first_node = NodeName::parse("reader-first@host").unwrap();
        let second_node = NodeName::parse("reader-second@host").unwrap();
        let non_distributed = non_distributed_wire_identity();
        let domain = VmIdentityDomain::new();
        let writer_domain = domain.clone();
        let writer_first = first_node.clone();
        let writer_second = second_node.clone();
        let writer = std::thread::spawn(move || {
            for index in 0..20_000 {
                let token = writer_domain.begin_distribution_incarnation().unwrap();
                let (selected_node, creation) = if index % 2 == 0 {
                    (writer_first.clone(), index + 1)
                } else {
                    (writer_second.clone(), index + 1)
                };
                let mut reservation =
                    NodeIdentityReservation::exact(selected_node, creation).unwrap();
                writer_domain
                    .activate_distribution(&token, &mut reservation)
                    .unwrap();
                writer_domain.finish_distribution_stop(token).unwrap();
            }
        });

        for _ in 0..20_000 {
            let observed = domain.wire_identity();
            let correlated = (observed.node() == &first_node
                && !observed.creation().is_multiple_of(2))
                || (observed.node() == &second_node && observed.creation().is_multiple_of(2));
            assert!(
                observed == non_distributed || correlated,
                "node and creation must come from one published snapshot"
            );
        }
        writer.join().expect("wire-identity writer");
    }
    #[test]
    fn qualified_node_entries_preserve_canonical_identity_and_vm_isolation() {
        use std::collections::hash_map::DefaultHasher;
        fn hash(value: &impl Hash) -> u64 {
            let mut hasher = DefaultHasher::new();
            value.hash(&mut hasher);
            hasher.finish()
        }
        let node = Atom::known("qualified-isolation@host");
        let canonical = ExternalNodeLease::acquire_atom(node.clone(), 23);
        let plain =
            Pid::external_with_lease(ErlPid::new(node.clone(), 51, 7, 23), canonical.clone());
        let left = VmIdentityDomain::new();
        let right = VmIdentityDomain::new();
        let absent = VmIdentityDomain::new();
        let pid = left
            .classify_pid(plain.to_erly(), Some(&canonical))
            .unwrap();
        let reference = left
            .classify_ref(
                ErlRef::new(node.clone(), 23, &[5, 6, 7]).unwrap(),
                Some(&canonical),
            )
            .unwrap();
        let port = left
            .classify_port(ErlPort::new(node.clone(), 42, 23), Some(&canonical))
            .unwrap();
        let plain_reference = Ref::external_with_lease(
            ErlRef::new(node.clone(), 23, &[5, 6, 7]).unwrap(),
            canonical.clone(),
        );
        let plain_port =
            Port::external_with_lease(ErlPort::new(node.clone(), 42, 23), canonical.clone());
        assert_eq!(plain_reference, reference);
        assert_eq!(hash(&plain_reference), hash(&reference));
        assert_eq!(plain_port, port);
        assert_eq!(hash(&plain_port), hash(&port));
        assert!(!reference.is_internal());
        assert!(!port.is_internal());
        assert_eq!(plain, pid);
        assert_eq!(hash(&plain), hash(&pid));
        assert!(!pid.is_internal());
        assert!(pid.retains_external_lease(&canonical));
        assert_eq!(
            reference.to_erly(),
            ErlRef::new(node.clone(), 23, &[5, 6, 7]).unwrap()
        );
        assert_eq!(port.to_erly(), ErlPort::new(node.clone(), 42, 23));
        let clone = pid.retained_in(&left).unwrap();
        let rebound = pid.retained_in(&right).unwrap();
        assert_eq!(plain, rebound);
        assert_eq!(hash(&plain), hash(&rebound));
        let left_directory = Arc::clone(&left.0.node_entries);
        {
            let state = left_directory.state.lock().unwrap();
            let slot = state.names[&node];
            assert_eq!(state.slots[slot].entry.as_ref().unwrap().identities, 3);
        }
        assert_eq!(right.0.node_entries.state.lock().unwrap().names.len(), 2);
        assert_eq!(node_entry_names(&absent), vec![nonode_atom()]);
        let probe = Arc::downgrade(&left.0);
        drop(left);
        assert!(
            probe.upgrade().is_none(),
            "qualification retains the directory, not the source VM"
        );
        drop((clone, pid, reference, port));
        let state = left_directory.state.lock().unwrap();
        let slot = state.names[&node];
        assert_eq!(state.slots[slot].entry.as_ref().unwrap().identities, 0);
        assert_eq!(
            rebound, plain,
            "another VM's live qualification is independent"
        );
    }

    #[test]
    fn qualified_node_entries_retire_with_bounded_work_and_reject_stale_generations() {
        let directory = Arc::new(VmNodeEntryDirectory::new());
        let start = Instant::now();
        let first_node = Atom::known("qualified-retire-first@host");
        let second_node = Atom::known("qualified-retire-second@host");
        let first = directory
            .retain_identity(first_node.clone(), start)
            .unwrap();
        let second = directory
            .retain_identity(second_node.clone(), start)
            .unwrap();
        let first_slot = first.slot;
        let old_generation = first.generation;
        drop(first);
        let deadline = {
            let state = directory.state.lock().unwrap();
            state.slots[first_slot]
                .entry
                .as_ref()
                .unwrap()
                .retired_at
                .unwrap()
                + state.delete_delay.unwrap()
        };
        assert_eq!(
            directory.retire_step(1, deadline - Duration::from_secs(1)),
            1
        );
        assert!(
            directory
                .state
                .lock()
                .unwrap()
                .names
                .contains_key(&first_node)
        );
        // Both physical slots are visited in separate bounded turns. A live
        // carrier prevents deletion regardless of the elapsed delay.
        assert_eq!(
            directory.retire_step(1, deadline + Duration::from_secs(1)),
            1
        );
        assert_eq!(
            directory.retire_step(1, deadline + Duration::from_secs(1)),
            1
        );
        assert!(
            !directory
                .state
                .lock()
                .unwrap()
                .names
                .contains_key(&first_node)
        );
        assert!(
            directory
                .state
                .lock()
                .unwrap()
                .names
                .contains_key(&second_node)
        );
        let replacement_node = Atom::known("qualified-retire-replacement@host");
        let replacement = directory
            .retain_identity(replacement_node.clone(), deadline + Duration::from_secs(1))
            .unwrap();
        assert_eq!(replacement.slot, first_slot);
        assert_ne!(replacement.generation, old_generation);
        let mut state = directory.state.lock().unwrap();
        state.release_identity(
            first_slot,
            old_generation,
            deadline + Duration::from_secs(2),
        );
        let entry = state.slots[first_slot].entry.as_ref().unwrap();
        assert_eq!(entry.identities, 1);
        assert_eq!(entry.node, replacement_node);
        drop(state);
        drop((replacement, second));
    }

    #[test]
    fn qualified_node_entry_admission_refusal_keeps_existing_retention_and_retries() {
        let domain = VmIdentityDomain::new();
        let node = Atom::known("qualified-admission@host");
        let canonical = ExternalNodeLease::acquire_atom(node.clone(), 41);
        let retained = domain.retain_external_lease(&canonical).unwrap();
        domain.0.node_entries.state.lock().unwrap().fail_admission = true;
        assert!(matches!(
            domain.retain_external_lease(&canonical),
            Err(IdentityClassificationError::NodeEntryCapacity)
        ));
        // Already qualified clones require no new admission, even under refusal.
        domain.fail_next_node_identity_admission();
        let clone = domain.retain_external_lease(&retained).unwrap();
        assert!(Arc::ptr_eq(&retained.0, &clone.0));
        {
            let state = domain.0.node_entries.state.lock().unwrap();
            assert!(
                state.fail_admission,
                "qualified cloning does not attempt admission"
            );
            assert_eq!(state.names.len(), 2);
            assert_eq!(
                state.slots[state.names[&node]]
                    .entry
                    .as_ref()
                    .unwrap()
                    .identities,
                1
            );
        }
        domain.0.node_entries.state.lock().unwrap().fail_admission = false;
        let retry = domain.retain_external_lease(&canonical).unwrap();
        assert!(retry.same_lease(&canonical));
        let state = domain.0.node_entries.state.lock().unwrap();
        assert_eq!(
            state.slots[state.names[&node]]
                .entry
                .as_ref()
                .unwrap()
                .identities,
            2
        );
    }

    #[test]
    fn panicking_directory_callbacks_do_not_wedge_node_entries_or_lease_drop() {
        let domain = VmIdentityDomain::new();
        let node = Atom::known("poisoned-visitor@identity.test");
        let canonical = ExternalNodeLease::acquire_atom(node, 43);
        let retained = domain.retain_external_lease(&canonical).unwrap();

        let charge_panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = domain.snapshot_node_entries(|_| panic!("charge callback"));
        }));
        assert!(charge_panic.is_err());
        assert!(
            domain
                .snapshot_node_entries(|_| ())
                .unwrap()
                .iter()
                .any(|entry| entry.node == nonode_atom()),
            "the directory serves later callers after a callback panic"
        );
        drop(retained);
    }

    #[test]
    fn node_entry_preparation_is_private_and_pending_cancellation_preserves_other_owners() {
        let vm = VmIdentityDomain::new();
        vm.set_node_table_gc_delay(Some(0));
        let node = Atom::known("pending-directory@identity.test");
        let abandoned = vm.prepare_node_entry(node.clone()).unwrap();
        assert!(
            vm.snapshot_node_entries(|work| assert_eq!(work, 1))
                .unwrap()
                .iter()
                .all(|entry| entry.node == nonode_atom())
        );
        assert!(!vm.node_connection_pending(&node));
        drop(abandoned);
        assert_eq!(vm.0.node_entries.state.lock().unwrap().prepared_names, 0);
        let first = vm.prepare_node_entry(node.clone()).unwrap();
        let second = vm.prepare_node_entry(node.clone()).unwrap();
        let carrier = vm
            .classify_pid(ErlPid::new(node.clone(), 7, 3, 47), None)
            .unwrap();
        let first = first.commit_pending();
        let second = second.commit_pending();
        assert!(vm.node_connection_pending(&node));
        assert_eq!(vm.snapshot_node_entries(|_| {}).unwrap().len(), 2);
        drop(first);
        assert!(
            vm.node_connection_pending(&node),
            "one cancelled dial cannot retire another published lease"
        );
        drop(second);
        assert!(!vm.node_connection_pending(&node));
        assert_eq!(vm.snapshot_node_entries(|_| {}).unwrap().len(), 2);
        drop(carrier);
        assert_eq!(node_entry_names(&vm), vec![nonode_atom()]);
    }

    #[test]
    fn node_entry_connection_ids_wrap_per_entry_and_displaced_tokens_cannot_clear_replacements() {
        let vm = VmIdentityDomain::new();
        vm.set_node_table_gc_delay(Some(0));
        let node = Atom::known("connection-directory@identity.test");
        let carrier = vm
            .classify_pid(ErlPid::new(node.clone(), 11, 13, 53), None)
            .unwrap();
        {
            let mut state = vm.0.node_entries.state.lock().unwrap();
            let slot = state.names[&node];
            state.slots[slot].entry.as_mut().unwrap().connection_id = OTP_NODE_CONNECTION_ID_MASK;
        }
        let first = vm
            .prepare_node_entry(node.clone())
            .unwrap()
            .commit_pending()
            .publish_connection(53, VmNodeVisibility::Visible)
            .unwrap();
        assert_eq!(first.metadata().connection_id, 0);
        let first_epoch = first.epoch();
        let foreign = VmIdentityDomain::new()
            .prepare_node_entry(node.clone())
            .unwrap()
            .commit_pending()
            .publish_connection(53, VmNodeVisibility::Visible)
            .unwrap();
        let foreign_epoch = foreign.epoch();
        assert_eq!(first_epoch.slot, foreign_epoch.slot);
        assert_eq!(first_epoch.generation, foreign_epoch.generation);
        assert_eq!(first_epoch.serial, foreign_epoch.serial);
        assert_ne!(first_epoch, foreign_epoch);
        drop(foreign);
        let replacement = vm
            .prepare_node_entry(node.clone())
            .unwrap()
            .commit_pending()
            .publish_connection(59, VmNodeVisibility::Hidden)
            .unwrap();
        assert_eq!(replacement.metadata().connection_id, 1);
        assert_ne!(first_epoch, replacement.epoch());
        assert_eq!(vm.connected_node_epoch(&node), Some(replacement.epoch()));
        assert_eq!(replacement.metadata().creation, 59);
        assert_eq!(vm.connected_node_entry(&node), Some(replacement.metadata()));
        let mut visited = Vec::new();
        let traversed = std::cell::Cell::new(0);
        vm.visit_connected_node_entries(
            |extent| traversed.set(extent),
            |name, metadata| visited.push((name.clone(), metadata)),
        );
        assert_eq!(visited, vec![(node.clone(), replacement.metadata())]);
        assert!(traversed.get() >= visited.len());
        drop(first);
        assert_eq!(vm.connected_node_entry(&node), Some(replacement.metadata()));
        drop(replacement);
        assert_eq!(vm.connected_node_epoch(&node), None);
        assert_eq!(first_epoch, first_epoch.clone());
        let idle = vm.snapshot_node_entries(|_| {}).unwrap();
        assert_eq!(idle.len(), 2);
        let idle_peer = idle.iter().find(|entry| entry.node == node).unwrap();
        assert_eq!(idle_peer.connected, None);
        let reconnected = vm
            .prepare_node_entry(node.clone())
            .unwrap()
            .commit_pending()
            .publish_connection(59, VmNodeVisibility::Visible)
            .unwrap();
        assert_eq!(reconnected.metadata().connection_id, 2);
        let last = vm
            .prepare_node_entry(node.clone())
            .unwrap()
            .commit_pending()
            .publish_connection(61, VmNodeVisibility::Hidden)
            .unwrap();
        drop(carrier);
        assert_eq!(vm.connected_node_entry(&node), Some(last.metadata()));
        drop(last);
        assert_eq!(vm.connected_node_entry(&node), None);
        assert_eq!(
            vm.snapshot_node_entries(|_| {}).unwrap().len(),
            2,
            "the current node and a displaced but retained controller still owns its name entry"
        );
        drop(reconnected);
        assert_eq!(node_entry_names(&vm), vec![nonode_atom()]);
    }

    #[test]
    fn node_entry_snapshot_charges_refusal_and_infinity_retains_only_published_names() {
        use std::cell::Cell;
        let vm = VmIdentityDomain::new();
        assert_eq!(vm.node_table_gc_delay(), Some(60));
        vm.set_node_table_gc_delay(None);
        let node = Atom::known("snapshot-directory@identity.test");
        let carrier = vm
            .classify_port(ErlPort::new(node.clone(), 17, 67), None)
            .unwrap();
        vm.fail_next_node_identity_admission();
        let charged = Cell::new(0);
        assert!(matches!(
            vm.snapshot_node_entries(|work| charged.set(work)),
            Err(IdentityClassificationError::NodeEntryCapacity)
        ));
        assert_eq!(charged.get(), 2);
        assert_eq!(vm.retained_node_identity_count(&node), 1);
        drop(carrier);
        let directory = &vm.0.node_entries;
        let future = Instant::now() + Duration::from_secs(100_000_001);
        assert_eq!(
            directory
                .snapshot(|work| assert_eq!(work, 2), future)
                .unwrap()
                .len(),
            2
        );
        let unpublished = vm
            .prepare_node_entry(Atom::known("private-directory@identity.test"))
            .unwrap();
        assert_eq!(directory.snapshot(|_| {}, future).unwrap().len(), 2);
        drop(unpublished);
        vm.set_node_table_gc_delay(Some(0));
        assert_eq!(node_entry_names(&vm), vec![nonode_atom()]);
    }

    #[test]
    fn node_entry_controller_serial_exhaustion_refuses_publication_without_losing_identity_retention()
     {
        let vm = VmIdentityDomain::new();
        let node = Atom::known("serial-directory@identity.test");
        let carrier = vm
            .classify_ref(ErlRef::new(node.clone(), 71, &[19, 23, 29]).unwrap(), None)
            .unwrap();
        {
            let mut state = vm.0.node_entries.state.lock().unwrap();
            let slot = state.names[&node];
            state.slots[slot].entry.as_mut().unwrap().connection_serial = u64::MAX;
        }
        let pending = vm
            .prepare_node_entry(node.clone())
            .unwrap()
            .commit_pending();
        assert!(matches!(
            pending.publish_connection(71, VmNodeVisibility::Visible),
            Err(IdentityClassificationError::NodeEntryCapacity)
        ));
        assert!(!vm.node_connection_pending(&node));
        assert_eq!(vm.connected_node_entry(&node), None);
        assert_eq!(vm.retained_node_identity_count(&node), 1);
        drop(carrier);
    }
}
