use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, LazyLock, Mutex};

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
    },
    Terminal(VmWireIdentity),
}

impl VmIdentityLifecycle {
    fn wire_identity(&self) -> VmWireIdentity {
        match self {
            Self::NonDistributed | Self::Activating(_) => non_distributed_wire_identity(),
            Self::Distributed { wire, .. } | Self::Terminal(wire) => wire.clone(),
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
/// This is the construction nucleus for ADR 0040. Pid/port/reference wrapper
/// provenance and collision leases do not consume it yet.
#[doc(hidden)]
#[derive(Clone)]
pub struct VmIdentityDomain(Arc<VmIdentityState>);

impl VmIdentityDomain {
    /// Construct a non-distributed VM identity.
    #[must_use]
    pub fn new() -> Self {
        Self::from_lifecycle(VmIdentityLifecycle::NonDistributed)
    }

    /// Construct a VM identity from one complete initial wire snapshot.
    ///
    /// This is for isolated runtime adapters which already have a fixed live
    /// identity at construction. VM assembly that starts non-distributed uses
    /// [`Self::new`] and later calls [`Self::activate_distribution`].
    #[doc(hidden)]
    #[must_use]
    pub fn with_wire_identity(wire: VmWireIdentity) -> Self {
        if wire == non_distributed_wire_identity() {
            Self::new()
        } else {
            Self::from_lifecycle(VmIdentityLifecycle::Distributed {
                wire,
                owner: Arc::new(VmIdentityIncarnationMarker),
            })
        }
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
            VmIdentityLifecycle::Terminal(_) => Err(VmIdentityLifecycleError::Terminal),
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
        wire: VmWireIdentity,
    ) -> Result<(), VmIdentityLifecycleError> {
        let _transition = self.0.transition.lock().unwrap();
        let current = self.0.lifecycle.load_full();
        match current.as_ref() {
            VmIdentityLifecycle::Activating(owner)
                if token.belongs_to(self) && Arc::ptr_eq(owner, &token.owner) =>
            {
                self.0
                    .lifecycle
                    .store(Arc::new(VmIdentityLifecycle::Distributed {
                        wire,
                        owner: owner.clone(),
                    }));
                Ok(())
            }
            VmIdentityLifecycle::Distributed {
                wire: active,
                owner,
            } if token.belongs_to(self) && Arc::ptr_eq(owner, &token.owner) && active == &wire => {
                Ok(())
            }
            VmIdentityLifecycle::Distributed {
                wire: active,
                owner,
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
            VmIdentityLifecycle::Terminal(_) => Err(VmIdentityLifecycleError::Terminal),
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
            VmIdentityLifecycle::Terminal(_) => Err(VmIdentityLifecycleError::Terminal),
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
        if matches!(current.as_ref(), VmIdentityLifecycle::Terminal(_)) {
            return;
        }
        self.0
            .lifecycle
            .store(Arc::new(VmIdentityLifecycle::Terminal(
                current.wire_identity(),
            )));
    }

    #[cfg(test)]
    fn is_terminal(&self) -> bool {
        matches!(
            self.0.lifecycle.load().as_ref(),
            VmIdentityLifecycle::Terminal(_)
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
    fn lifecycle_requires_complete_stop_before_rebind() {
        let domain = VmIdentityDomain::new();
        let first = wire("first@host", 11);
        let second = wire("second@host", 22);

        let first_token = domain.begin_distribution_incarnation().unwrap();
        domain
            .activate_distribution(&first_token, first.clone())
            .unwrap();
        domain
            .activate_distribution(&first_token, first.clone())
            .unwrap();
        assert_eq!(
            domain.activate_distribution(&first_token, second.clone()),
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
            .activate_distribution(&second_token, second.clone())
            .unwrap();
        assert_eq!(domain.wire_identity(), second);
    }

    #[test]
    fn only_the_exact_incarnation_token_can_reset_an_active_domain() {
        let domain = VmIdentityDomain::new();
        let active = wire("active@host", 31);
        let token = domain.begin_distribution_incarnation().unwrap();
        domain
            .activate_distribution(&token, active.clone())
            .unwrap();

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
        domain
            .activate_distribution(&token, active.clone())
            .unwrap();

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
        let first = wire("first@host", 11);
        let second = wire("second@host", 22);
        let non_distributed = non_distributed_wire_identity();
        let domain = VmIdentityDomain::new();
        let writer_domain = domain.clone();
        let writer_first = first.clone();
        let writer_second = second.clone();
        let writer = std::thread::spawn(move || {
            for index in 0..20_000 {
                let token = writer_domain.begin_distribution_incarnation().unwrap();
                writer_domain
                    .activate_distribution(
                        &token,
                        if index % 2 == 0 {
                            writer_first.clone()
                        } else {
                            writer_second.clone()
                        },
                    )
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
