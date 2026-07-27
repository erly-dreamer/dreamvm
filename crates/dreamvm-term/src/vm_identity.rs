use std::cmp::Ordering;
use std::collections::HashMap;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, LazyLock, Mutex, Weak};

use arc_swap::ArcSwap;
use erly_symbols::NodeName;

/// One atomically observed wire identity for a DREAM VM.
///
/// The node name and creation are one snapshot rather than independent cells,
/// so readers cannot combine values from different distribution incarnations.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VmWireIdentity {
    node: NodeName,
    creation: u32,
}

impl VmWireIdentity {
    /// Construct a complete wire-identity snapshot.
    #[doc(hidden)]
    #[must_use]
    pub fn new(node: NodeName, creation: u32) -> Self {
        Self { node, creation }
    }

    /// The snapshot's canonical node name.
    #[doc(hidden)]
    #[must_use]
    pub fn node(&self) -> &NodeName {
        &self.node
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
    node: NodeName,
    creation: u32,
}

impl NodeIdentityKey {
    fn wire_identity(&self) -> VmWireIdentity {
        VmWireIdentity::new(self.node.clone(), self.creation)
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

struct ExternalNodeLeaseState {
    key: NodeIdentityKey,
    generation: u64,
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
        let key = NodeIdentityKey { node, creation };
        let mut registry = LIVE_NODE_IDENTITIES.lock().unwrap();
        if let Some(LiveNodeIdentityEntry::Live { lease, .. }) = registry.entries.get(&key)
            && let Some(lease) = lease.upgrade()
        {
            return Self(lease);
        }

        let generation = registry.next_generation();
        let lease = Arc::new(ExternalNodeLeaseState {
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
    pub fn wire_identity(&self) -> VmWireIdentity {
        self.0.key.wire_identity()
    }
}

impl fmt::Debug for ExternalNodeLease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ExternalNodeLease(..)")
    }
}

impl Drop for ExternalNodeLeaseState {
    fn drop(&mut self) {
        let mut registry = LIVE_NODE_IDENTITIES.lock().unwrap();
        let is_current = matches!(
            registry.entries.get(&self.key),
            Some(LiveNodeIdentityEntry::Live { generation, .. })
                if *generation == self.generation
        );
        if is_current {
            registry.entries.remove(&self.key);
        }
    }
}

/// A proposed exact node/creation pair is already live.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeIdentityCollision {
    node: NodeName,
    creation: u32,
}

impl NodeIdentityCollision {
    /// The colliding node name.
    #[doc(hidden)]
    #[must_use]
    pub fn node(&self) -> &NodeName {
        &self.node
    }

    /// The colliding creation.
    #[doc(hidden)]
    #[must_use]
    pub fn creation(&self) -> u32 {
        self.creation
    }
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
        let mut registry = LIVE_NODE_IDENTITIES.lock().unwrap();
        let mut creation = requested_creation.max(4);
        loop {
            let key = NodeIdentityKey {
                node: node.clone(),
                creation,
            };
            if !registry.pair_is_live(&key) {
                let generation = registry.next_generation();
                registry
                    .entries
                    .insert(key.clone(), LiveNodeIdentityEntry::Reserved(generation));
                return Self {
                    key,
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
        let key = NodeIdentityKey { node, creation };
        let mut registry = LIVE_NODE_IDENTITIES.lock().unwrap();
        if registry.pair_is_live(&key) {
            return Err(NodeIdentityCollision {
                node: key.node,
                creation: key.creation,
            });
        }
        let generation = registry.next_generation();
        registry
            .entries
            .insert(key.clone(), LiveNodeIdentityEntry::Reserved(generation));
        Ok(Self {
            key,
            generation,
            state: NodeIdentityReservationState::Pending,
        })
    }

    /// The exact pair selected by this reservation.
    #[doc(hidden)]
    #[must_use]
    pub fn wire_identity(&self) -> VmWireIdentity {
        self.key.wire_identity()
    }

    fn commit(&mut self) -> Result<ExternalNodeLease, NodeIdentityCollision> {
        match &self.state {
            NodeIdentityReservationState::Committed(lease) => return Ok(lease.clone()),
            NodeIdentityReservationState::Lost => {
                return Err(NodeIdentityCollision {
                    node: self.key.node.clone(),
                    creation: self.key.creation,
                });
            }
            NodeIdentityReservationState::Pending => {}
        }

        let mut registry = LIVE_NODE_IDENTITIES.lock().unwrap();
        let owns_reservation = matches!(
            registry.entries.get(&self.key),
            Some(LiveNodeIdentityEntry::Reserved(generation))
                if *generation == self.generation
        );
        if !owns_reservation {
            self.state = NodeIdentityReservationState::Lost;
            return Err(NodeIdentityCollision {
                node: self.key.node.clone(),
                creation: self.key.creation,
            });
        }

        let lease = Arc::new(ExternalNodeLeaseState {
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
        let mut registry = LIVE_NODE_IDENTITIES.lock().unwrap();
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

#[derive(Clone, Debug)]
enum VmIdentityLifecycle {
    NonDistributed,
    Activating(Arc<VmIdentityIncarnationMarker>),
    Distributed {
        wire: VmWireIdentity,
        owner: Arc<VmIdentityIncarnationMarker>,
        lease: ExternalNodeLease,
    },
    Terminal {
        wire: VmWireIdentity,
        _lease: Option<ExternalNodeLease>,
    },
}

impl VmIdentityLifecycle {
    fn wire_identity(&self) -> VmWireIdentity {
        match self {
            Self::NonDistributed | Self::Activating(_) => non_distributed_wire_identity(),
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

struct VmIdentityState {
    lifecycle: ArcSwap<VmIdentityLifecycle>,
    transition: Mutex<()>,
    runtime_owner: Arc<VmIdentityRuntimeOwnerGroup>,
}

#[derive(Debug)]
struct VmIdentityIncarnationMarker;

struct VmIdentityRuntimeOwnerGroup {
    state: Mutex<VmIdentityRuntimeOwnerGroupState>,
}

struct VmIdentityRuntimeOwnerGroupState {
    active: usize,
    closed: bool,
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
/// This is the construction nucleus for ADR 0040. Distribution activation
/// retains collision leases through this domain; pid/port/reference wrapper
/// provenance does not consume it yet.
#[doc(hidden)]
#[derive(Clone)]
pub struct VmIdentityDomain(Arc<VmIdentityState>);

impl VmIdentityDomain {
    /// Construct a non-distributed VM identity.
    #[must_use]
    pub fn new() -> Self {
        Self::from_lifecycle(VmIdentityLifecycle::NonDistributed)
    }

    fn from_lifecycle(lifecycle: VmIdentityLifecycle) -> Self {
        Self(Arc::new(VmIdentityState {
            lifecycle: ArcSwap::from_pointee(lifecycle),
            transition: Mutex::new(()),
            runtime_owner: Arc::new(VmIdentityRuntimeOwnerGroup {
                state: Mutex::new(VmIdentityRuntimeOwnerGroupState {
                    active: 0,
                    closed: false,
                }),
            }),
        }))
    }

    /// Whether two handles belong to the same VM identity domain.
    #[must_use]
    pub fn same_vm(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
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
        let _transition = self.0.transition.lock().unwrap();
        let current = self.0.lifecycle.load_full();
        match current.as_ref() {
            VmIdentityLifecycle::NonDistributed => {
                let owner = Arc::new(VmIdentityIncarnationMarker);
                self.0
                    .lifecycle
                    .store(Arc::new(VmIdentityLifecycle::Activating(owner.clone())));
                Ok(VmIdentityIncarnationToken {
                    domain: self.clone(),
                    owner,
                    finished: false,
                })
            }
            VmIdentityLifecycle::Activating(_) | VmIdentityLifecycle::Distributed { .. } => {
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
        let _transition = self.0.transition.lock().unwrap();
        let current = self.0.lifecycle.load_full();
        let wire = reservation.wire_identity();
        match current.as_ref() {
            VmIdentityLifecycle::Activating(owner)
                if token.belongs_to(self) && Arc::ptr_eq(owner, &token.owner) =>
            {
                let lease = reservation.commit().map_err(|collision| {
                    VmIdentityLifecycleError::IdentityCollision {
                        node: collision.node,
                        creation: collision.creation,
                    }
                })?;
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
            VmIdentityLifecycle::NonDistributed
            | VmIdentityLifecycle::Activating(_)
            | VmIdentityLifecycle::Distributed { .. } => {
                let active = current.wire_identity();
                Err(VmIdentityLifecycleError::DistributionIncarnationOwned {
                    current_node: active.node().clone(),
                    current_creation: active.creation(),
                })
            }
            VmIdentityLifecycle::Terminal { .. } => Err(VmIdentityLifecycleError::Terminal),
        }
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
        let _transition = self.0.transition.lock().unwrap();
        let current = self.0.lifecycle.load_full();
        match current.as_ref() {
            VmIdentityLifecycle::Activating(owner)
            | VmIdentityLifecycle::Distributed { owner, .. }
                if token.belongs_to(self) && Arc::ptr_eq(owner, &token.owner) =>
            {
                self.0
                    .lifecycle
                    .store(Arc::new(VmIdentityLifecycle::NonDistributed));
                token.finished = true;
                Ok(())
            }
            VmIdentityLifecycle::NonDistributed
            | VmIdentityLifecycle::Activating(_)
            | VmIdentityLifecycle::Distributed { .. } => {
                let active = current.wire_identity();
                Err(VmIdentityLifecycleError::DistributionIncarnationOwned {
                    current_node: active.node().clone(),
                    current_creation: active.creation(),
                })
            }
            VmIdentityLifecycle::Terminal { .. } => Err(VmIdentityLifecycleError::Terminal),
        }
    }

    /// Freeze this domain at final VM teardown.
    ///
    /// Terminalization is idempotent. The final complete snapshot stays
    /// projectable through retained handles, while every lifecycle mutation is
    /// rejected.
    fn terminalize(&self) {
        let _transition = self.0.transition.lock().unwrap();
        let current = self.0.lifecycle.load_full();
        if matches!(current.as_ref(), VmIdentityLifecycle::Terminal { .. }) {
            return;
        }
        let (wire, lease) = match current.as_ref() {
            VmIdentityLifecycle::Distributed { wire, lease, .. } => {
                (wire.clone(), Some(lease.clone()))
            }
            _ => (current.wire_identity(), None),
        };
        self.0
            .lifecycle
            .store(Arc::new(VmIdentityLifecycle::Terminal {
                wire,
                _lease: lease,
            }));
    }

    #[cfg(test)]
    fn is_terminal(&self) -> bool {
        matches!(
            self.0.lifecycle.load().as_ref(),
            VmIdentityLifecycle::Terminal { .. }
        )
    }

    fn identity(&self) -> usize {
        Arc::as_ptr(&self.0) as usize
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
        let _transition = self.domain.0.transition.lock().unwrap();
        let current = self.domain.0.lifecycle.load_full();
        if let VmIdentityLifecycle::Activating(owner) = current.as_ref()
            && Arc::ptr_eq(owner, &self.owner)
        {
            self.domain
                .0
                .lifecycle
                .store(Arc::new(VmIdentityLifecycle::NonDistributed));
        }
    }
}

impl Default for VmIdentityDomain {
    fn default() -> Self {
        Self::new()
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
        let terminalize = {
            let mut state = self.group.state.lock().unwrap();
            assert!(state.active > 0, "runtime-owner count underflow");
            state.active -= 1;
            if state.active == 0 {
                state.closed = true;
                true
            } else {
                false
            }
        };
        if terminalize {
            self.domain.terminalize();
        }
    }
}

impl VmIdentityRuntimeOwner {
    /// Start the active-runtime lifetime for `domain`.
    #[doc(hidden)]
    #[must_use]
    pub fn new(domain: VmIdentityDomain) -> Self {
        let group = Arc::clone(&domain.0.runtime_owner);
        {
            let mut state = group.state.lock().unwrap();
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
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wire(name: &str, creation: u32) -> VmWireIdentity {
        VmWireIdentity::new(NodeName::parse(name).unwrap(), creation)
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
    }

    #[test]
    fn selection_clamps_small_creations_and_increments_past_live_pairs() {
        let node = NodeName::parse("selection@registry.test").unwrap();
        let _four = ExternalNodeLease::acquire(node.clone(), 4);
        let _five = ExternalNodeLease::acquire(node.clone(), 5);

        let selected = NodeIdentityReservation::select(node.clone(), 1);
        assert_eq!(selected.wire_identity(), VmWireIdentity::new(node, 6));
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
        drop(domain.begin_distribution_incarnation().unwrap());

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

        let owner = VmIdentityRuntimeOwner::new(domain.clone());
        let sibling_owner = owner.clone();
        drop(owner);
        assert!(!domain.is_terminal());

        drop(sibling_owner);
        assert!(domain.is_terminal());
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
    fn non_distributed_terminal_snapshot_remains_encodable() {
        let domain = VmIdentityDomain::new();
        let retained = domain.clone();
        drop(VmIdentityRuntimeOwner::new(domain));

        assert!(retained.is_terminal());
        assert_eq!(retained.wire_identity(), non_distributed_wire_identity());
    }

    #[test]
    fn concurrent_readers_never_observe_a_torn_wire_identity() {
        let first = wire("reader-first@host", 11);
        let second = wire("reader-second@host", 22);
        let non_distributed = non_distributed_wire_identity();
        let domain = VmIdentityDomain::new();
        let writer_domain = domain.clone();
        let writer_first = first.clone();
        let writer_second = second.clone();
        let writer = std::thread::spawn(move || {
            for index in 0..20_000 {
                let token = writer_domain.begin_distribution_incarnation().unwrap();
                let selected = if index % 2 == 0 {
                    writer_first.clone()
                } else {
                    writer_second.clone()
                };
                let mut reservation =
                    NodeIdentityReservation::exact(selected.node().clone(), selected.creation())
                        .unwrap();
                writer_domain
                    .activate_distribution(&token, &mut reservation)
                    .unwrap();
                writer_domain.finish_distribution_stop(token).unwrap();
            }
        });

        for _ in 0..20_000 {
            let observed = domain.wire_identity();
            assert!(
                observed == non_distributed || observed == first || observed == second,
                "node and creation must come from one published snapshot"
            );
        }
        writer.join().expect("wire-identity writer");
    }
}
