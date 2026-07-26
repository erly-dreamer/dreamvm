use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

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

struct VmIdentityState {
    wire: ArcSwap<VmWireIdentity>,
}

/// VM-lifetime identity shared by runtime components belonging to one VM.
///
/// Cloning this handle preserves the same opaque VM ownership identity.
/// Independently constructed domains remain distinct even when their current
/// wire node and creation are equal.
///
/// This is the construction nucleus for ADR 0040. Pid/port/reference wrapper
/// provenance and codec classification do not consume it yet.
#[doc(hidden)]
#[derive(Clone)]
pub struct VmIdentityDomain(Arc<VmIdentityState>);

impl VmIdentityDomain {
    /// Construct a non-distributed VM identity.
    #[must_use]
    pub fn new() -> Self {
        Self::with_wire_identity(VmWireIdentity::new(
            NodeName::parse("nonode@nohost").expect("the default node name is valid"),
            0,
        ))
    }

    /// Construct a VM identity from one complete initial wire snapshot.
    #[doc(hidden)]
    #[must_use]
    pub fn with_wire_identity(wire: VmWireIdentity) -> Self {
        Self(Arc::new(VmIdentityState {
            wire: ArcSwap::from_pointee(wire),
        }))
    }

    /// Whether two handles belong to the same VM identity domain.
    #[must_use]
    pub fn same_vm(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// Read the current node and creation as one consistent snapshot.
    #[doc(hidden)]
    #[must_use]
    pub fn wire_identity(&self) -> VmWireIdentity {
        self.0.wire.load_full().as_ref().clone()
    }

    /// Publish one complete node-and-creation snapshot.
    ///
    /// Distribution lifecycle policy remains outside this nucleus. The later
    /// ADR 0040 lifecycle slice owns collision-free activation and terminal
    /// state; construction code uses this only to share current identity.
    #[doc(hidden)]
    pub fn assign_wire_identity(&self, wire: VmWireIdentity) {
        self.0.wire.store(Arc::new(wire));
    }

    /// Publish a node name while retaining the snapshot's current creation.
    #[doc(hidden)]
    pub fn assign_node(&self, node: NodeName) {
        self.0.wire.rcu(move |wire| {
            Arc::new(VmWireIdentity {
                node: node.clone(),
                creation: wire.creation,
            })
        });
    }

    fn identity(&self) -> usize {
        Arc::as_ptr(&self.0) as usize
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clones_share_one_domain_and_independent_vms_do_not_alias() {
        assert_eq!(
            std::mem::size_of::<VmIdentityDomain>(),
            std::mem::size_of::<usize>(),
            "the shared VM capability remains one pointer-sized handle"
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
    fn node_and_creation_publish_as_one_snapshot() {
        let domain = VmIdentityDomain::new();
        let distributed = VmWireIdentity::new(
            NodeName::parse("dream@host").expect("test node name is valid"),
            17,
        );

        domain.assign_wire_identity(distributed.clone());
        assert_eq!(domain.wire_identity(), distributed);

        domain.assign_node(NodeName::parse("renamed@host").expect("test node name is valid"));
        let renamed = domain.wire_identity();
        assert_eq!(renamed.node().as_str(), "renamed@host");
        assert_eq!(renamed.creation(), 17);
    }

    #[test]
    fn concurrent_readers_never_observe_a_torn_wire_identity() {
        let first = VmWireIdentity::new(
            NodeName::parse("first@host").expect("test node name is valid"),
            11,
        );
        let second = VmWireIdentity::new(
            NodeName::parse("second@host").expect("test node name is valid"),
            22,
        );
        let domain = VmIdentityDomain::with_wire_identity(first.clone());
        let writer_domain = domain.clone();
        let writer_first = first.clone();
        let writer_second = second.clone();
        let writer = std::thread::spawn(move || {
            for index in 0..20_000 {
                writer_domain.assign_wire_identity(if index % 2 == 0 {
                    writer_first.clone()
                } else {
                    writer_second.clone()
                });
            }
        });

        for _ in 0..20_000 {
            let observed = domain.wire_identity();
            assert!(
                observed == first || observed == second,
                "node and creation must come from one published snapshot"
            );
        }
        writer.join().expect("wire-identity writer");
    }
}
