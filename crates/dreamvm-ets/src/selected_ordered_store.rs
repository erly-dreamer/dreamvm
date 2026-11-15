//! Persistent ordered-set storage for selected ETS execution.
//!
//! The upper resident semantic engine supplies OTP's arithmetic comparison.
//! This owner retains the resulting search path and performs only callback-free
//! AVL path copies, so no process word or comparison authority enters the
//! VM-wide table.

use std::cmp::Ordering;
use std::sync::{Arc, RwLock, Weak};

use dreamvm_alloc::{AccountingContext, AllocationCategory};
use dreamvm_term::{OwnedTerm, VmIdentityDomain};

use crate::TableId;

fn with_ets_accounting<R>(accounting: &Option<AccountingContext>, f: impl FnOnce() -> R) -> R {
    match accounting {
        Some(context) => context.with_scope(f),
        None => dreamvm_alloc::with_current_category(AllocationCategory::Ets, f),
    }
}

type Link = Option<Arc<ResidentEtsOrderedNode>>;

struct ResidentEtsOrderedNode {
    key: OwnedTerm,
    objects: Arc<[OwnedTerm]>,
    left: Link,
    right: Link,
    height: u16,
    key_count: usize,
}

impl ResidentEtsOrderedNode {
    fn new(key: OwnedTerm, objects: Arc<[OwnedTerm]>, left: Link, right: Link) -> Arc<Self> {
        let height = height(&left)
            .max(height(&right))
            .checked_add(1)
            .expect("an AVL height fits while its usize key count fits");
        let key_count = key_count(&left)
            .checked_add(key_count(&right))
            .and_then(|count| count.checked_add(1))
            .expect("an AVL node count is bounded by the version key count");
        Arc::new(Self {
            key,
            objects,
            left,
            right,
            height,
            key_count,
        })
    }
}

/// Why selected ordered storage could not complete a bounded operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentEtsOrderedRejection {
    /// Exact route storage could not be reserved.
    Allocation,
    /// A checked count or generation bound was exceeded.
    SystemLimit,
    /// Another successful mutation advanced the table publication.
    StalePublication,
    /// The caller supplied an impossible route decision or private state.
    Invariant,
}

/// One independently owned ordered-set comparison candidate.
pub struct ResidentEtsOrderedCandidate {
    /// Candidate key for OTP arithmetic comparison in the upper engine.
    pub key: OwnedTerm,
    /// Number of objects retained under this key.
    pub object_count: usize,
}

#[derive(Clone, Copy)]
enum ResidentEtsOrderedBranch {
    Left,
    Right,
}

struct ResidentEtsOrderedFrame {
    node: Arc<ResidentEtsOrderedNode>,
    branch: ResidentEtsOrderedBranch,
}

/// One immutable ordered-set search route.
#[must_use = "an ordered ETS route must advance, prepare, or retire"]
pub struct ResidentEtsOrderedQueryRoute {
    cached_path: Option<ResidentEtsOrderedTraversal>,
    check_cached: bool,
    vm: VmIdentityDomain,
    key_count: usize,
    object_count: usize,
    current: Link,
    path: Vec<ResidentEtsOrderedFrame>,
}

impl ResidentEtsOrderedQueryRoute {
    /// Clone the current comparison candidate, or report an absent position.
    pub fn candidate(&self) -> Option<ResidentEtsOrderedCandidate> {
        self.current
            .as_ref()
            .map(|node| ResidentEtsOrderedCandidate {
                key: node.key.clone(),
                object_count: node.objects.len(),
            })
    }

    /// Apply one upper-proven arithmetic comparison result.
    ///
    /// # Errors
    /// Returns the intact route on allocation refusal or an absent candidate.
    ///
    /// # Panics
    /// Panics only if the private route invariant is broken: `check_cached`
    /// requires the cached traversal retained by route construction.
    pub fn advance(
        mut self,
        query_to_candidate: Ordering,
    ) -> Result<ResidentEtsOrderedQueryStep, ResidentEtsOrderedRouteFailure> {
        if self.check_cached {
            let cached = self
                .cached_path
                .as_ref()
                .expect("cached check retains its read seat");
            if query_to_candidate != Ordering::Equal {
                self.current = cached.root.clone();
                self.check_cached = false;
                return Ok(ResidentEtsOrderedQueryStep::Next(self));
            }
            if self
                .path
                .try_reserve(cached.nodes.len().saturating_sub(1))
                .is_err()
            {
                return Err(ResidentEtsOrderedRouteFailure {
                    route: self,
                    rejection: ResidentEtsOrderedRejection::Allocation,
                });
            }
            for pair in cached.nodes.windows(2) {
                let branch = if pair[0]
                    .left
                    .as_ref()
                    .is_some_and(|child| Arc::ptr_eq(child, &pair[1]))
                {
                    ResidentEtsOrderedBranch::Left
                } else {
                    assert!(
                        pair[0]
                            .right
                            .as_ref()
                            .is_some_and(|child| Arc::ptr_eq(child, &pair[1]))
                    );
                    ResidentEtsOrderedBranch::Right
                };
                self.path.push(ResidentEtsOrderedFrame {
                    node: Arc::clone(&pair[0]),
                    branch,
                });
            }
            self.check_cached = false;
        }
        let Some(node) = self.current.take() else {
            return Err(ResidentEtsOrderedRouteFailure {
                route: self,
                rejection: ResidentEtsOrderedRejection::Invariant,
            });
        };
        if query_to_candidate == Ordering::Equal {
            return Ok(ResidentEtsOrderedQueryStep::Selected(
                ResidentEtsOrderedSelectedRoute {
                    _cached_path: self.cached_path,
                    vm: self.vm,
                    key_count: self.key_count,
                    object_count: self.object_count,
                    node,
                    path: self.path,
                },
            ));
        }
        if self.path.try_reserve(1).is_err() {
            self.current = Some(node);
            return Err(ResidentEtsOrderedRouteFailure {
                route: self,
                rejection: ResidentEtsOrderedRejection::Allocation,
            });
        }
        let (branch, next) = match query_to_candidate {
            Ordering::Less => (ResidentEtsOrderedBranch::Left, node.left.clone()),
            Ordering::Greater => (ResidentEtsOrderedBranch::Right, node.right.clone()),
            Ordering::Equal => unreachable!(),
        };
        self.path.push(ResidentEtsOrderedFrame { node, branch });
        self.current = next;
        if self.current.is_none() {
            Ok(ResidentEtsOrderedQueryStep::Missing(
                ResidentEtsOrderedMissingRoute {
                    _cached_path: self.cached_path,
                    vm: self.vm,
                    key_count: self.key_count,
                    object_count: self.object_count,
                    path: self.path,
                },
            ))
        } else {
            Ok(ResidentEtsOrderedQueryStep::Next(self))
        }
    }
}

/// One ordered query transition.
pub enum ResidentEtsOrderedQueryStep {
    /// Another candidate needs upper arithmetic comparison.
    Next(ResidentEtsOrderedQueryRoute),
    /// The query is absent at this exact retained path.
    Missing(ResidentEtsOrderedMissingRoute),
    /// The upper comparison selected an arithmetic-equivalent key.
    Selected(ResidentEtsOrderedSelectedRoute),
}

/// A failed route advance retaining the unchanged route.
#[must_use = "a failed ordered route advance retains its exact continuation"]
pub struct ResidentEtsOrderedRouteFailure {
    route: ResidentEtsOrderedQueryRoute,
    rejection: ResidentEtsOrderedRejection,
}

impl ResidentEtsOrderedRouteFailure {
    /// Consume the failure into its route and reason.
    pub fn into_parts(self) -> (ResidentEtsOrderedQueryRoute, ResidentEtsOrderedRejection) {
        (self.route, self.rejection)
    }
}

/// One upper-proven missing ordered key position.
#[must_use = "a missing ordered route must prepare or retire"]
pub struct ResidentEtsOrderedMissingRoute {
    _cached_path: Option<ResidentEtsOrderedTraversal>,
    vm: VmIdentityDomain,
    key_count: usize,
    object_count: usize,
    path: Vec<ResidentEtsOrderedFrame>,
}

impl ResidentEtsOrderedMissingRoute {
    /// Prepare one callback-free AVL insertion at this exact position.
    ///
    /// # Errors
    /// Retains the route, key, and objects if counts overflow or objects are empty.
    // A refusal must move existing owners without allocating to report failure.
    #[allow(clippy::result_large_err)]
    pub fn prepare_insert(
        self,
        key: OwnedTerm,
        objects: Vec<OwnedTerm>,
    ) -> Result<ResidentEtsOrderedPreparedVersion, ResidentEtsOrderedPrepareFailure> {
        let next_keys = match self.key_count.checked_add(1) {
            Some(count) => count,
            None => {
                return Err(ordered_owned_failure(
                    self,
                    key,
                    objects,
                    ResidentEtsOrderedRejection::SystemLimit,
                ));
            }
        };
        let next_objects = match self.object_count.checked_add(objects.len()) {
            Some(count) if !objects.is_empty() => count,
            Some(_) => {
                return Err(ordered_owned_failure(
                    self,
                    key,
                    objects,
                    ResidentEtsOrderedRejection::Invariant,
                ));
            }
            None => {
                return Err(ordered_owned_failure(
                    self,
                    key,
                    objects,
                    ResidentEtsOrderedRejection::SystemLimit,
                ));
            }
        };
        let objects: Arc<[OwnedTerm]> = Arc::from(objects.into_boxed_slice());
        let root = rebuild_path(
            self.path,
            Some(ResidentEtsOrderedNode::new(key, objects, None, None)),
        );
        debug_assert_eq!(key_count(&root), next_keys);
        Ok(ResidentEtsOrderedPreparedVersion {
            version: ResidentEtsOrderedStoreVersion {
                vm: self.vm,
                root,
                key_count: next_keys,
                object_count: next_objects,
            },
            preserve_update_path: false,
            kind: ResidentEtsOrderedMutationKind::Put { inserted: true },
        })
    }
}

/// One upper-proven arithmetic-equivalent ordered key.
#[must_use = "a selected ordered route must read, prepare, or retire"]
pub struct ResidentEtsOrderedSelectedRoute {
    _cached_path: Option<ResidentEtsOrderedTraversal>,
    vm: VmIdentityDomain,
    key_count: usize,
    object_count: usize,
    node: Arc<ResidentEtsOrderedNode>,
    path: Vec<ResidentEtsOrderedFrame>,
}

impl ResidentEtsOrderedSelectedRoute {
    /// Clone a bounded cursor over the selected object vector.
    pub fn objects(&self) -> ResidentEtsOrderedObjectCursor {
        ResidentEtsOrderedObjectCursor {
            objects: Arc::clone(&self.node.objects),
            next: 0,
        }
    }

    /// Prepare a callback-free replacement, including the retained key form.
    ///
    /// # Errors
    /// Retains all inputs on count overflow, inconsistent counts, or empty objects.
    // Reporting refusal must not require another allocation for retained owners.
    #[allow(clippy::result_large_err)]
    pub fn prepare_replace(
        self,
        key: OwnedTerm,
        objects: Vec<OwnedTerm>,
    ) -> Result<ResidentEtsOrderedPreparedVersion, ResidentEtsOrderedPrepareFailure> {
        let Some(without_old) = self.object_count.checked_sub(self.node.objects.len()) else {
            return Err(ordered_selected_owned_failure(
                self,
                key,
                objects,
                ResidentEtsOrderedRejection::Invariant,
            ));
        };
        let next_objects = match without_old.checked_add(objects.len()) {
            Some(count) if !objects.is_empty() => count,
            Some(_) => {
                return Err(ordered_selected_owned_failure(
                    self,
                    key,
                    objects,
                    ResidentEtsOrderedRejection::Invariant,
                ));
            }
            None => {
                return Err(ordered_selected_owned_failure(
                    self,
                    key,
                    objects,
                    ResidentEtsOrderedRejection::SystemLimit,
                ));
            }
        };
        let objects = Arc::from(objects.into_boxed_slice());
        let replacement = ResidentEtsOrderedNode::new(
            key,
            objects,
            self.node.left.clone(),
            self.node.right.clone(),
        );
        Ok(ResidentEtsOrderedPreparedVersion {
            version: ResidentEtsOrderedStoreVersion {
                vm: self.vm,
                root: rebuild_path(self.path, Some(replacement)),
                key_count: self.key_count,
                object_count: next_objects,
            },
            preserve_update_path: false,
            kind: ResidentEtsOrderedMutationKind::Put { inserted: false },
        })
    }

    /// Prepare callback-free removal of this exact arithmetic key.
    ///
    /// # Panics
    /// Panics if a selected key or its objects are absent from version counts.
    pub fn prepare_remove(self) -> ResidentEtsOrderedPreparedVersion {
        let removed_objects = self.node.objects.len();
        let replacement = remove_selected_node(&self.node);
        ResidentEtsOrderedPreparedVersion {
            version: ResidentEtsOrderedStoreVersion {
                vm: self.vm,
                root: rebuild_path(self.path, replacement),
                key_count: self
                    .key_count
                    .checked_sub(1)
                    .expect("selected ordered key contributes to the key count"),
                object_count: self
                    .object_count
                    .checked_sub(removed_objects)
                    .expect("selected ordered objects contribute to the object count"),
            },
            preserve_update_path: false,
            kind: ResidentEtsOrderedMutationKind::Remove { removed_objects },
        }
    }
}

/// One independently owned cursor over selected ordered-set objects.
#[must_use = "an ordered object cursor retains its exact immutable vector"]
pub struct ResidentEtsOrderedObjectCursor {
    objects: Arc<[OwnedTerm]>,
    next: usize,
}

// The original publication owns one retained physical traversal path. A
// concurrent borrower uses an uncached path, as OTP get_any_stack does.
enum ResidentEtsOrderedTraversalSeat {
    Available(Vec<Arc<ResidentEtsOrderedNode>>),
    Borrowed,
    PreservedBorrowed,
    InvalidatedBorrowed,
}

struct ResidentEtsOrderedTraversal {
    root: Link,
    nodes: Vec<Arc<ResidentEtsOrderedNode>>,
    seat: Option<(Weak<RwLock<ResidentEtsOrderedPublication>>, u64)>,
}

impl ResidentEtsOrderedTraversal {
    fn new(root: Link) -> Result<Self, ResidentEtsOrderedRejection> {
        let mut nodes = Vec::new();
        nodes
            .try_reserve_exact(usize::from(height(&root)))
            .map_err(|_| ResidentEtsOrderedRejection::Allocation)?;
        Ok(Self {
            root,
            nodes,
            seat: None,
        })
    }

    fn reset_root(&mut self) {
        self.nodes.clear();
        if let Some(root) = &self.root {
            self.nodes.push(Arc::clone(root));
        }
    }

    fn descend_extreme(&mut self, reverse: bool) {
        while let Some(node) = self.nodes.last() {
            let next = if reverse { &node.right } else { &node.left };
            let Some(next) = next else { break };
            assert!(
                self.nodes.len() < self.nodes.capacity(),
                "qualified AVL path fits reserved height"
            );
            self.nodes.push(Arc::clone(next));
        }
    }

    fn advance_physical(&mut self, reverse: bool) {
        let Some(node) = self.nodes.last() else {
            return;
        };
        let next = if reverse { &node.left } else { &node.right };
        if let Some(next) = next {
            assert!(
                self.nodes.len() < self.nodes.capacity(),
                "qualified AVL child fits reserved height"
            );
            self.nodes.push(Arc::clone(next));
            self.descend_extreme(reverse);
            return;
        }
        let mut child = self.nodes.pop().expect("checked traversal node");
        while let Some(parent) = self.nodes.last() {
            let preceding = if reverse { &parent.right } else { &parent.left };
            if preceding
                .as_ref()
                .is_some_and(|node| Arc::ptr_eq(node, &child))
            {
                return;
            }
            child = self.nodes.pop().expect("checked traversal parent");
        }
    }
}

fn rebind_traversal_path(nodes: &mut [Arc<ResidentEtsOrderedNode>], root: &Link) {
    if nodes.is_empty() {
        return;
    }
    let mut current = Arc::clone(
        root.as_ref()
            .expect("a preserved nonempty path retains its root"),
    );
    for index in 0..nodes.len() {
        let next = nodes.get(index + 1).map(|old_child| {
            if nodes[index]
                .left
                .as_ref()
                .is_some_and(|child| Arc::ptr_eq(child, old_child))
            {
                Arc::clone(
                    current
                        .left
                        .as_ref()
                        .expect("update preserves the physical left edge"),
                )
            } else {
                assert!(
                    nodes[index]
                        .right
                        .as_ref()
                        .is_some_and(|child| Arc::ptr_eq(child, old_child))
                );
                Arc::clone(
                    current
                        .right
                        .as_ref()
                        .expect("update preserves the physical right edge"),
                )
            }
        });
        nodes[index] = current;
        if let Some(next) = next {
            current = next;
        } else {
            break;
        }
    }
}

impl Drop for ResidentEtsOrderedTraversal {
    fn drop(&mut self) {
        let Some((publication, generation)) = self.seat.take() else {
            return;
        };
        let Some(publication) = publication.upgrade() else {
            return;
        };
        let mut publication = publication
            .write()
            .expect("selected ETS traversal publication poisoned");
        assert!(matches!(
            publication.traversal,
            ResidentEtsOrderedTraversalSeat::Borrowed
                | ResidentEtsOrderedTraversalSeat::PreservedBorrowed
                | ResidentEtsOrderedTraversalSeat::InvalidatedBorrowed
        ));
        // A mutation keeps this unique seat borrowed but invalidates its old
        // generation. Stale coordinates retire with this original cursor.
        let preserved = matches!(
            publication.traversal,
            ResidentEtsOrderedTraversalSeat::PreservedBorrowed
        );
        let valid = preserved
            || (publication.generation == generation
                && matches!(
                    publication.traversal,
                    ResidentEtsOrderedTraversalSeat::Borrowed
                ));
        if preserved {
            rebind_traversal_path(&mut self.nodes, &publication.version.root);
        }
        publication.traversal = ResidentEtsOrderedTraversalSeat::Available(if valid {
            std::mem::take(&mut self.nodes)
        } else {
            Vec::new()
        });
        drop(publication);
    }
}

pub(crate) struct ResidentEtsOrderedNeighborCursor {
    traversal: ResidentEtsOrderedTraversal,
    reverse: bool,
    phase: ResidentEtsOrderedNeighborPhase,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ResidentEtsOrderedNeighborPhase {
    CachedCheck,
    Search,
    Extreme,
    Ascend,
    Ready,
}

impl ResidentEtsOrderedNeighborCursor {
    pub(crate) fn candidate(&self) -> Option<OwnedTerm> {
        self.traversal.nodes.last().map(|node| node.key.clone())
    }
    pub(crate) fn ready(&self) -> bool {
        self.phase == ResidentEtsOrderedNeighborPhase::Ready
    }
    pub(crate) fn needs_comparison(&self) -> bool {
        matches!(
            self.phase,
            ResidentEtsOrderedNeighborPhase::CachedCheck | ResidentEtsOrderedNeighborPhase::Search
        )
    }
    pub(crate) fn current_objects(&self) -> Option<ResidentEtsOrderedObjectCursor> {
        self.traversal
            .nodes
            .last()
            .map(|node| ResidentEtsOrderedObjectCursor {
                objects: Arc::clone(&node.objects),
                next: 0,
            })
    }
    fn begin_neighbor(&mut self) {
        let Some(node) = self.traversal.nodes.last() else {
            return;
        };
        let next = if self.reverse {
            &node.left
        } else {
            &node.right
        };
        if let Some(next) = next {
            assert!(self.traversal.nodes.len() < self.traversal.nodes.capacity());
            self.traversal.nodes.push(Arc::clone(next));
            self.phase = ResidentEtsOrderedNeighborPhase::Extreme;
        } else {
            self.phase = ResidentEtsOrderedNeighborPhase::Ascend;
            self.ascend_one();
        }
    }

    fn ascend_one(&mut self) {
        let Some(child) = self.traversal.nodes.pop() else {
            return;
        };
        let Some(parent) = self.traversal.nodes.last() else {
            self.phase = ResidentEtsOrderedNeighborPhase::Ready;
            return;
        };
        let preceding = if self.reverse {
            &parent.right
        } else {
            &parent.left
        };
        if preceding
            .as_ref()
            .is_some_and(|node| Arc::ptr_eq(node, &child))
        {
            self.phase = ResidentEtsOrderedNeighborPhase::Ready;
        }
    }

    pub(crate) fn advance(&mut self, order: Ordering) {
        if self.phase == ResidentEtsOrderedNeighborPhase::Ascend {
            self.ascend_one();
            return;
        }
        let Some(node) = self.traversal.nodes.last() else {
            return;
        };
        if self.phase == ResidentEtsOrderedNeighborPhase::Extreme {
            let next = if self.reverse {
                &node.right
            } else {
                &node.left
            };
            if let Some(next) = next {
                assert!(self.traversal.nodes.len() < self.traversal.nodes.capacity());
                self.traversal.nodes.push(Arc::clone(next));
            } else {
                self.phase = ResidentEtsOrderedNeighborPhase::Ready;
            }
            return;
        }
        if self.phase == ResidentEtsOrderedNeighborPhase::CachedCheck && order != Ordering::Equal {
            self.traversal.reset_root();
            self.phase = ResidentEtsOrderedNeighborPhase::Search;
            return;
        }
        if order == Ordering::Equal {
            self.begin_neighbor();
            return;
        }
        let next = if order == Ordering::Less {
            &node.left
        } else {
            &node.right
        };
        if let Some(next) = next {
            assert!(self.traversal.nodes.len() < self.traversal.nodes.capacity());
            self.traversal.nodes.push(Arc::clone(next));
        } else if (self.reverse && order == Ordering::Less)
            || (!self.reverse && order == Ordering::Greater)
        {
            self.begin_neighbor();
        } else {
            self.phase = ResidentEtsOrderedNeighborPhase::Ready;
        }
    }
}

/// One bounded physical-rank lookup in an immutable singleton ordered version.
#[cfg(feature = "ordered-slot-rank")]
#[doc(hidden)]
#[must_use = "an ordered slot cursor retains its exact immutable version"]
pub struct ResidentEtsOrderedSlotCursor {
    traversal: ResidentEtsOrderedTraversal,
    rank: usize,
    emitted: bool,
}

#[cfg(feature = "ordered-slot-rank")]
impl ResidentEtsOrderedSlotCursor {
    pub(crate) fn advance(
        &mut self,
        budget: usize,
    ) -> Result<dreamvm_term::ResidentEtsHashSlotStep, (ResidentEtsOrderedRejection, usize)> {
        use dreamvm_term::ResidentEtsHashSlotStep as Step;
        if self.emitted {
            return Ok(Step::End { work: 0 });
        }
        for index in 0..budget {
            let work = index + 1;
            let node = self
                .traversal
                .nodes
                .last()
                .ok_or((ResidentEtsOrderedRejection::Invariant, work))?;
            let left = key_count(&node.left);
            if self.rank == left {
                // Every admitted node has at least one object. Equal total
                // object/key counts therefore prove one object in every node.
                assert_eq!(
                    node.objects.len(),
                    1,
                    "rank traversal qualified singleton nodes"
                );
                let object = node.objects[0].clone();
                self.emitted = true;
                return Ok(Step::Object { object, work });
            }
            let (next, rank) = if self.rank < left {
                (&node.left, self.rank)
            } else {
                (&node.right, self.rank - left - 1)
            };
            let next = Arc::clone(
                next.as_ref()
                    .ok_or((ResidentEtsOrderedRejection::Invariant, work))?,
            );
            assert!(
                self.traversal.nodes.len() < self.traversal.nodes.capacity(),
                "qualified rank path fits reserved AVL height"
            );
            self.traversal.nodes.push(next);
            self.rank = rank;
        }
        Ok(Step::Pending { work: budget })
    }
}

/// One version-bound traversal of every object in an ordered table.
#[must_use = "an ordered ETS traversal retains its exact immutable version"]
pub struct ResidentEtsOrderedSnapshotCursor {
    traversal: ResidentEtsOrderedTraversal,
    objects: Option<Arc<[OwnedTerm]>>,
    object_position: usize,
    reverse: bool,
}

impl ResidentEtsOrderedSnapshotCursor {
    fn new(root: &Link, reverse: bool) -> Result<Self, ResidentEtsOrderedRejection> {
        let mut traversal = ResidentEtsOrderedTraversal::new(root.clone())?;
        traversal.reset_root();
        traversal.descend_extreme(reverse);
        Ok(Self {
            traversal,
            objects: None,
            object_position: 0,
            reverse,
        })
    }
    /// Retain the exact object vector of the most recently returned key.
    #[must_use]
    pub fn current_objects(&self) -> Option<ResidentEtsOrderedObjectCursor> {
        self.objects
            .as_ref()
            .map(|objects| ResidentEtsOrderedObjectCursor {
                objects: Arc::clone(objects),
                next: 0,
            })
    }
    /// Clone at most one independently owned object and advance.
    ///
    /// # Errors
    /// Rejects object-position overflow without advancing its source.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Result<Option<OwnedTerm>, ResidentEtsOrderedRejection> {
        loop {
            if let Some(objects) = self.objects.as_ref() {
                let index = if self.reverse {
                    self.object_position.checked_sub(1)
                } else if self.object_position < objects.len() {
                    Some(self.object_position)
                } else {
                    None
                };
                if let Some(index) = index {
                    let object = objects[index].clone();
                    self.object_position = if self.reverse {
                        index
                    } else {
                        index
                            .checked_add(1)
                            .ok_or(ResidentEtsOrderedRejection::SystemLimit)?
                    };
                    return Ok(Some(object));
                }
                self.objects = None;
                self.traversal.advance_physical(self.reverse);
            }
            let Some(node) = self.traversal.nodes.last() else {
                return Ok(None);
            };
            self.object_position = if self.reverse { node.objects.len() } else { 0 };
            self.objects = Some(Arc::clone(&node.objects));
        }
    }
}

impl ResidentEtsOrderedObjectCursor {
    /// Number of objects in the selected vector.
    #[must_use]
    pub fn len(&self) -> usize {
        self.objects.len()
    }

    /// Whether the retained object vector is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.objects.is_empty()
    }
}

impl Iterator for ResidentEtsOrderedObjectCursor {
    type Item = OwnedTerm;

    fn next(&mut self) -> Option<Self::Item> {
        let object = self.objects.get(self.next)?.clone();
        self.next += 1;
        Some(object)
    }
}

/// One immutable selected ordered-set version.
#[must_use = "an ordered ETS version owns every retained key and object"]
pub struct ResidentEtsOrderedStoreVersion {
    vm: VmIdentityDomain,
    root: Link,
    key_count: usize,
    object_count: usize,
}

impl Clone for ResidentEtsOrderedStoreVersion {
    fn clone(&self) -> Self {
        Self {
            vm: self.vm.clone(),
            root: self.root.clone(),
            key_count: self.key_count,
            object_count: self.object_count,
        }
    }
}

impl ResidentEtsOrderedStoreVersion {
    /// Create one empty ordered-set owner in an exact VM domain.
    pub fn new(vm: VmIdentityDomain) -> Self {
        Self {
            vm,
            root: None,
            key_count: 0,
            object_count: 0,
        }
    }

    /// Number of arithmetic-equivalent key classes.
    #[must_use]
    pub const fn key_count(&self) -> usize {
        self.key_count
    }

    /// Number of retained objects.
    #[must_use]
    pub const fn object_count(&self) -> usize {
        self.object_count
    }

    /// Begin one arithmetic-comparison route.
    #[must_use]
    pub fn query(&self) -> ResidentEtsOrderedQueryStep {
        let route = ResidentEtsOrderedQueryRoute {
            cached_path: None,
            check_cached: false,
            vm: self.vm.clone(),
            key_count: self.key_count,
            object_count: self.object_count,
            current: self.root.clone(),
            path: Vec::new(),
        };
        match route.current {
            Some(_) => ResidentEtsOrderedQueryStep::Next(route),
            None => ResidentEtsOrderedQueryStep::Missing(ResidentEtsOrderedMissingRoute {
                _cached_path: route.cached_path,
                vm: route.vm,
                key_count: route.key_count,
                object_count: route.object_count,
                path: route.path,
            }),
        }
    }
}

/// Semantic kind of one ordered-set mutation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentEtsOrderedMutationKind {
    /// One key was inserted or replaced.
    Put {
        /// Whether the arithmetic key class was absent.
        inserted: bool,
    },
    /// One key and its objects were removed.
    Remove {
        /// Number of objects removed with the key.
        removed_objects: usize,
    },
}

/// One allocation-complete unpublished ordered-set version.
#[must_use = "an ordered ETS prepared version must publish or retire"]
pub struct ResidentEtsOrderedPreparedVersion {
    version: ResidentEtsOrderedStoreVersion,
    kind: ResidentEtsOrderedMutationKind,
    preserve_update_path: bool,
}

impl ResidentEtsOrderedPreparedVersion {
    /// Semantic kind of the mutation.
    #[must_use]
    pub const fn kind(&self) -> ResidentEtsOrderedMutationKind {
        self.kind
    }
}

enum ResidentEtsOrderedRetryRoute {
    Missing(ResidentEtsOrderedMissingRoute),
    Selected(ResidentEtsOrderedSelectedRoute),
    Nonterminal(ResidentEtsOrderedQueryRoute),
}

/// A prepublication refusal retaining the route and exact input owners.
#[must_use = "an ordered ETS refusal retains its route and inputs"]
pub struct ResidentEtsOrderedPrepareFailure {
    route: ResidentEtsOrderedRetryRoute,
    key: OwnedTerm,
    objects: Vec<OwnedTerm>,
    rejection: ResidentEtsOrderedRejection,
}

impl ResidentEtsOrderedPrepareFailure {
    /// Why preparation stopped before publication.
    #[must_use]
    pub const fn rejection(&self) -> ResidentEtsOrderedRejection {
        self.rejection
    }

    /// Retry using the exact retained route and input owners.
    ///
    /// # Errors
    /// Preserves the inputs on preparation refusal or a nonterminal route.
    // The existing refused owners remain inline without a failure allocation.
    #[allow(clippy::result_large_err)]
    pub fn retry(
        self,
    ) -> Result<ResidentEtsOrderedPreparedVersion, ResidentEtsOrderedPrepareFailure> {
        match self.route {
            ResidentEtsOrderedRetryRoute::Missing(route) => {
                route.prepare_insert(self.key, self.objects)
            }
            ResidentEtsOrderedRetryRoute::Selected(route) => {
                route.prepare_replace(self.key, self.objects)
            }
            ResidentEtsOrderedRetryRoute::Nonterminal(route) => {
                Err(ResidentEtsOrderedPrepareFailure {
                    route: ResidentEtsOrderedRetryRoute::Nonterminal(route),
                    key: self.key,
                    objects: self.objects,
                    rejection: self.rejection,
                })
            }
        }
    }
}

struct ResidentEtsOrderedPublication {
    generation: u64,
    version: ResidentEtsOrderedStoreVersion,
    traversal: ResidentEtsOrderedTraversalSeat,
}

/// One immutable generation-qualified ordered table snapshot.
#[must_use = "an ordered ETS snapshot retains its exact publication"]
pub struct ResidentEtsOrderedTableSnapshot {
    publication: Option<Weak<RwLock<ResidentEtsOrderedPublication>>>,
    table: TableId,
    generation: u64,
    version: ResidentEtsOrderedStoreVersion,
    accounting: Option<AccountingContext>,
}

impl ResidentEtsOrderedTableSnapshot {
    fn traversal(
        &self,
        reuse: bool,
    ) -> Result<ResidentEtsOrderedTraversal, ResidentEtsOrderedRejection> {
        let required_capacity = usize::from(height(&self.version.root));
        let mut borrowed = None;
        if let Some(publication) = self.publication.as_ref().and_then(Weak::upgrade) {
            let mut current = publication
                .write()
                .expect("selected ETS traversal publication poisoned");
            if current.generation == self.generation
                && match (&current.version.root, &self.version.root) {
                    (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                    (None, None) => true,
                    _ => false,
                }
                && let ResidentEtsOrderedTraversalSeat::Available(nodes) = &mut current.traversal
                && nodes.capacity() >= required_capacity
            {
                let path = std::mem::take(nodes);
                current.traversal = ResidentEtsOrderedTraversalSeat::Borrowed;
                borrowed = Some((path, Arc::downgrade(&publication)));
            }
        }
        if let Some((mut nodes, publication_weak)) = borrowed {
            if !reuse {
                nodes.clear();
            }
            return Ok(ResidentEtsOrderedTraversal {
                root: self.version.root.clone(),
                nodes,
                seat: Some((publication_weak, self.generation)),
            });
        }
        let mut traversal = with_ets_accounting(&self.accounting, || {
            ResidentEtsOrderedTraversal::new(self.version.root.clone())
        })?;
        let mut retired_seat = None;
        if let Some(publication) = self.publication.as_ref().and_then(Weak::upgrade) {
            let mut current = publication
                .write()
                .expect("selected ETS traversal publication poisoned");
            if current.generation == self.generation
                && match (&current.version.root, &self.version.root) {
                    (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                    (None, None) => true,
                    _ => false,
                }
                && let ResidentEtsOrderedTraversalSeat::Available(nodes) = &mut current.traversal
            {
                if nodes.capacity() >= traversal.nodes.capacity() {
                    std::mem::swap(nodes, &mut traversal.nodes);
                }
                retired_seat = Some(std::mem::replace(
                    &mut current.traversal,
                    ResidentEtsOrderedTraversalSeat::Borrowed,
                ));
                traversal.seat = Some((Arc::downgrade(&publication), self.generation));
            }
        }
        drop(retired_seat);
        if !reuse {
            traversal.nodes.clear();
        }
        Ok(traversal)
    }

    pub(crate) fn neighbor(
        &self,
        reverse: bool,
    ) -> Result<ResidentEtsOrderedNeighborCursor, ResidentEtsOrderedRejection> {
        let mut traversal = self.traversal(true)?;
        let phase = if traversal.nodes.is_empty() {
            traversal.reset_root();
            ResidentEtsOrderedNeighborPhase::Search
        } else {
            ResidentEtsOrderedNeighborPhase::CachedCheck
        };
        Ok(ResidentEtsOrderedNeighborCursor {
            traversal,
            reverse,
            phase,
        })
    }

    /// Begin traversal using the original table's available static path seat.
    ///
    /// # Errors
    /// Refuses path capacity before borrowing or changing the original seat.
    pub fn begin_navigation_objects(
        &self,
        reverse: bool,
    ) -> Result<ResidentEtsOrderedSnapshotCursor, ResidentEtsOrderedRejection> {
        let mut traversal = self.traversal(false)?;
        traversal.reset_root();
        traversal.descend_extreme(reverse);
        Ok(ResidentEtsOrderedSnapshotCursor {
            traversal,
            objects: None,
            object_position: 0,
            reverse,
        })
    }

    #[cfg(feature = "ordered-slot-rank")]
    pub(crate) fn begin_slot_rank(
        &self,
        rank: usize,
    ) -> Result<ResidentEtsOrderedSlotCursor, ResidentEtsOrderedRejection> {
        if rank >= self.key_count() || self.object_count() != self.key_count() {
            return Err(ResidentEtsOrderedRejection::Invariant);
        }
        // Keep the original allocation/seat-borrowing protocol. Rank descent
        // itself happens one edge at a time in the charged advance operation.
        let mut traversal = self.traversal(false)?;
        traversal.reset_root();
        Ok(ResidentEtsOrderedSlotCursor {
            traversal,
            rank,
            emitted: false,
        })
    }

    fn invalidate_traversal(&self) {
        let Some(publication) = self.publication.as_ref().and_then(Weak::upgrade) else {
            return;
        };
        let mut publication = publication
            .write()
            .expect("selected ETS traversal publication poisoned");
        if publication.generation != self.generation
            || !match (&publication.version.root, &self.version.root) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            }
        {
            return;
        }
        match &mut publication.traversal {
            ResidentEtsOrderedTraversalSeat::Available(path) => path.clear(),
            ResidentEtsOrderedTraversalSeat::Borrowed
            | ResidentEtsOrderedTraversalSeat::PreservedBorrowed => {
                publication.traversal = ResidentEtsOrderedTraversalSeat::InvalidatedBorrowed
            }
            ResidentEtsOrderedTraversalSeat::InvalidatedBorrowed => {}
        }
        // The live version still owns every node, so clearing shared path
        // coordinates cannot run a table-term finalizer under this lock.
    }

    /// Begin a cached-top-qualified ordinary ordered read.
    ///
    /// # Errors
    /// Refuses path capacity before borrowing the original static seat.
    pub fn read_query(
        &self,
    ) -> Result<ResidentEtsOrderedTableQueryStep, ResidentEtsOrderedRejection> {
        let traversal = self.traversal(true)?;
        let check_cached = !traversal.nodes.is_empty();
        let current = if check_cached {
            traversal.nodes.last().cloned()
        } else {
            traversal.root.clone()
        };
        let route = ResidentEtsOrderedQueryRoute {
            cached_path: Some(traversal),
            check_cached,
            vm: self.version.vm.clone(),
            key_count: self.version.key_count,
            object_count: self.version.object_count,
            current,
            path: Vec::new(),
        };
        let step = if route.current.is_some() {
            ResidentEtsOrderedQueryStep::Next(route)
        } else {
            ResidentEtsOrderedQueryStep::Missing(ResidentEtsOrderedMissingRoute {
                _cached_path: route.cached_path,
                vm: route.vm,
                key_count: route.key_count,
                object_count: route.object_count,
                path: route.path,
            })
        };
        Ok(match step {
            ResidentEtsOrderedQueryStep::Next(route) => ResidentEtsOrderedTableQueryStep::Next {
                table: self.table,
                generation: self.generation,
                route,
                accounting: self.accounting.clone(),
            },
            ResidentEtsOrderedQueryStep::Missing(route) => {
                ResidentEtsOrderedTableQueryStep::Missing {
                    table: self.table,
                    generation: self.generation,
                    route,
                    accounting: self.accounting.clone(),
                }
            }
            ResidentEtsOrderedQueryStep::Selected(_) => {
                unreachable!("a read begins before comparison")
            }
        })
    }

    /// Begin a mutation search after invalidating the original static path.
    #[must_use]
    pub fn mutation_query(&self) -> ResidentEtsOrderedTableQueryStep {
        self.invalidate_traversal();
        self.query()
    }

    /// Clear an available traversal seat for a terminal slot coordinate.
    ///
    /// # Panics
    /// Panics if the original table publication lock is poisoned.
    pub fn end_navigation(&self) {
        let Some(publication) = self.publication.as_ref().and_then(Weak::upgrade) else {
            return;
        };
        let mut publication = publication
            .write()
            .expect("selected ETS traversal publication poisoned");
        if publication.generation == self.generation
            && match (&publication.version.root, &self.version.root) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            }
            && let ResidentEtsOrderedTraversalSeat::Available(path) = &mut publication.traversal
        {
            path.clear();
        }
        // A concurrent borrower retains its own static path, just as an OTP
        // dynamic stack cannot clear another call's busy static stack.
    }

    /// Retain an unpublished successor from this exact table generation.
    /// Successive preparations preserve the original generation for one atomic
    /// list publication; no intermediate version becomes visible.
    ///
    /// # Errors
    /// Rejects a different table or base generation without changing the snapshot.
    pub fn stage_mutation(
        &mut self,
        mutation: &ResidentEtsOrderedTableMutation,
    ) -> Result<(), ResidentEtsOrderedRejection> {
        if mutation.table != self.table || mutation.base_generation != self.generation {
            return Err(ResidentEtsOrderedRejection::Invariant);
        }
        self.version = mutation.prepared.version.clone();
        Ok(())
    }

    /// Exact publication generation.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Number of retained keys.
    #[must_use]
    pub const fn key_count(&self) -> usize {
        self.version.key_count()
    }

    /// Number of retained objects in this exact publication.
    #[must_use]
    pub const fn object_count(&self) -> usize {
        self.version.object_count()
    }

    /// Begin one allocation-complete forward or reverse traversal.
    ///
    /// # Errors
    /// Rejects traversal storage allocation or inconsistent retained AVL height.
    pub fn begin_objects(
        &self,
        reverse: bool,
    ) -> Result<ResidentEtsOrderedSnapshotCursor, ResidentEtsOrderedRejection> {
        ResidentEtsOrderedSnapshotCursor::new(&self.version.root, reverse)
    }

    /// Begin one arithmetic query route tied to this version.
    #[must_use]
    pub fn query(&self) -> ResidentEtsOrderedTableQueryStep {
        match self.version.query() {
            ResidentEtsOrderedQueryStep::Next(route) => ResidentEtsOrderedTableQueryStep::Next {
                table: self.table,
                generation: self.generation,
                route,
                accounting: self.accounting.clone(),
            },
            ResidentEtsOrderedQueryStep::Missing(route) => {
                ResidentEtsOrderedTableQueryStep::Missing {
                    table: self.table,
                    generation: self.generation,
                    route,
                    accounting: self.accounting.clone(),
                }
            }
            ResidentEtsOrderedQueryStep::Selected(_) => {
                unreachable!("an ordered query is not selected before comparison")
            }
        }
    }
}

/// Version-qualified ordered route state.
pub enum ResidentEtsOrderedTableQueryStep {
    /// Another candidate needs arithmetic comparison.
    Next {
        /// Exact table identity.
        table: TableId,
        /// Exact source generation.
        generation: u64,
        /// Callback-free comparison route.
        route: ResidentEtsOrderedQueryRoute,
        /// Original table allocation account for retained route work.
        accounting: Option<AccountingContext>,
    },
    /// The query is absent at this position.
    Missing {
        /// Exact table identity.
        table: TableId,
        /// Exact source generation.
        generation: u64,
        /// Callback-free missing position.
        route: ResidentEtsOrderedMissingRoute,
        /// Original table allocation account for retained route work.
        accounting: Option<AccountingContext>,
    },
    /// One arithmetic-equivalent key was selected.
    Selected {
        /// Exact table identity.
        table: TableId,
        /// Exact source generation.
        generation: u64,
        /// Callback-free selected position.
        route: ResidentEtsOrderedSelectedRoute,
        /// Original table allocation account for retained route work.
        accounting: Option<AccountingContext>,
    },
}

impl ResidentEtsOrderedTableQueryStep {
    /// Apply one upper-proven comparison while retaining publication identity.
    ///
    /// # Errors
    /// Returns the intact route and publication on allocation or candidate refusal.
    ///
    /// The error retains the move-only route and publication. Boxing it would
    /// add a fallible allocation to the refusal path that must return both.
    #[allow(clippy::result_large_err)]
    pub fn advance(self, relation: Ordering) -> Result<Self, ResidentEtsOrderedTableRouteFailure> {
        let Self::Next {
            table,
            generation,
            route,
            accounting,
        } = self
        else {
            return Ok(self);
        };
        let step =
            with_ets_accounting(&accounting, || route.advance(relation)).map_err(|failure| {
                ResidentEtsOrderedTableRouteFailure {
                    table,
                    generation,
                    failure,
                    accounting: accounting.clone(),
                }
            })?;
        Ok(match step {
            ResidentEtsOrderedQueryStep::Next(route) => Self::Next {
                table,
                generation,
                route,
                accounting,
            },
            ResidentEtsOrderedQueryStep::Missing(route) => Self::Missing {
                table,
                generation,
                route,
                accounting,
            },
            ResidentEtsOrderedQueryStep::Selected(route) => Self::Selected {
                table,
                generation,
                route,
                accounting,
            },
        })
    }

    /// Borrow the next comparison candidate.
    #[must_use]
    pub fn candidate(&self) -> Option<ResidentEtsOrderedCandidate> {
        match self {
            Self::Next { route, .. } => route.candidate(),
            Self::Missing { .. } | Self::Selected { .. } => None,
        }
    }

    /// Prepare insertion or replacement from this terminal route.
    ///
    /// # Errors
    /// Retains exact inputs on count overflow, empty objects, or a nonterminal route.
    // A refusal transfers existing owners without adding a reporting allocation.
    #[allow(clippy::result_large_err)]
    pub fn prepare_put(
        self,
        key: OwnedTerm,
        objects: Vec<OwnedTerm>,
    ) -> Result<ResidentEtsOrderedTableMutation, ResidentEtsOrderedTablePrepareFailure> {
        match self {
            Self::Missing {
                table,
                generation,
                route,
                accounting,
            } => with_ets_accounting(&accounting, || route.prepare_insert(key, objects))
                .map(|prepared| ResidentEtsOrderedTableMutation {
                    table,
                    base_generation: generation,
                    prepared,
                })
                .map_err(|failure| ResidentEtsOrderedTablePrepareFailure {
                    table,
                    base_generation: generation,
                    failure,
                    accounting,
                }),
            Self::Selected {
                table,
                generation,
                route,
                accounting,
            } => with_ets_accounting(&accounting, || route.prepare_replace(key, objects))
                .map(|prepared| ResidentEtsOrderedTableMutation {
                    table,
                    base_generation: generation,
                    prepared,
                })
                .map_err(|failure| ResidentEtsOrderedTablePrepareFailure {
                    table,
                    base_generation: generation,
                    failure,
                    accounting,
                }),
            step @ Self::Next { .. } => {
                let (table, generation, accounting) = match &step {
                    Self::Next {
                        table,
                        generation,
                        accounting,
                        ..
                    } => (*table, *generation, accounting.clone()),
                    _ => unreachable!(),
                };
                Err(ResidentEtsOrderedTablePrepareFailure {
                    table,
                    base_generation: generation,
                    failure: ordered_nonterminal_failure(step, key, objects),
                    accounting,
                })
            }
        }
    }

    /// Clone a cursor over the exactly selected objects.
    pub fn objects(&self) -> Option<ResidentEtsOrderedObjectCursor> {
        match self {
            Self::Selected { route, .. } => Some(route.objects()),
            Self::Next { .. } | Self::Missing { .. } => None,
        }
    }

    /// Prepare removal of an exactly selected key.
    #[must_use]
    pub fn prepare_remove(self) -> Option<ResidentEtsOrderedTableMutation> {
        let Self::Selected {
            table,
            generation,
            route,
            accounting,
        } = self
        else {
            return None;
        };
        Some(ResidentEtsOrderedTableMutation {
            table,
            base_generation: generation,
            prepared: with_ets_accounting(&accounting, || route.prepare_remove()),
        })
    }
}

/// Failed version-qualified route advance.
#[must_use = "a failed ordered route advance retains its table and route"]
pub struct ResidentEtsOrderedTableRouteFailure {
    table: TableId,
    generation: u64,
    failure: ResidentEtsOrderedRouteFailure,
    accounting: Option<AccountingContext>,
}

impl ResidentEtsOrderedTableRouteFailure {
    /// Consume the failure into the unchanged table route and reason.
    pub fn into_parts(
        self,
    ) -> (
        ResidentEtsOrderedTableQueryStep,
        ResidentEtsOrderedRejection,
    ) {
        let (route, rejection) = self.failure.into_parts();
        (
            ResidentEtsOrderedTableQueryStep::Next {
                table: self.table,
                generation: self.generation,
                route,
                accounting: self.accounting,
            },
            rejection,
        )
    }
}

/// One version-qualified unpublished ordered mutation.
#[must_use = "an ordered ETS mutation must publish or retire"]
pub struct ResidentEtsOrderedTableMutation {
    table: TableId,
    base_generation: u64,
    prepared: ResidentEtsOrderedPreparedVersion,
}

impl ResidentEtsOrderedTableMutation {
    /// Qualify an existing-row update that OTP performs without resizing.
    /// The caller proves every supplied intermediate update has that property;
    /// ordinary insertion and a default-row insertion never qualify.
    ///
    /// # Panics
    /// Panics if the caller qualifies an insertion or removal as an update.
    pub fn qualify_update_without_resize(&mut self) {
        assert!(
            matches!(
                self.prepared.kind,
                ResidentEtsOrderedMutationKind::Put { inserted: false }
            ),
            "only an existing-row replacement can preserve the update path"
        );
        self.prepared.preserve_update_path = true;
    }
}

/// Failed version-qualified preparation retaining exact input owners.
#[must_use = "a failed ordered preparation retains its table, route, and inputs"]
pub struct ResidentEtsOrderedTablePrepareFailure {
    table: TableId,
    base_generation: u64,
    failure: ResidentEtsOrderedPrepareFailure,
    accounting: Option<AccountingContext>,
}

impl ResidentEtsOrderedTablePrepareFailure {
    /// Why preparation stopped before publication.
    #[must_use]
    pub const fn rejection(&self) -> ResidentEtsOrderedRejection {
        self.failure.rejection()
    }

    /// Retry with the exact retained route and owners.
    ///
    /// # Errors
    /// Returns the intact inputs when the retained preparation is still refused.
    // Retry refusal must not allocate a box merely to transfer its owners.
    #[allow(clippy::result_large_err)]
    pub fn retry(
        self,
    ) -> Result<ResidentEtsOrderedTableMutation, ResidentEtsOrderedTablePrepareFailure> {
        let Self {
            table,
            base_generation,
            failure,
            accounting,
        } = self;
        with_ets_accounting(&accounting, || failure.retry())
            .map(|prepared| ResidentEtsOrderedTableMutation {
                table,
                base_generation,
                prepared,
            })
            .map_err(|failure| ResidentEtsOrderedTablePrepareFailure {
                table,
                base_generation,
                failure,
                accounting,
            })
    }
}

/// One bounded borrowed lookup outcome on a [`ResidentEtsOrderedTable`].
#[doc(hidden)]
#[derive(Debug, PartialEq, Eq)]
pub enum ResidentEtsOrderedBorrowedLookup<R> {
    /// Lookup completed within the bounded comparison limit; `Some(R)` on hit, `None` on miss.
    Decided(Option<R>),
    /// Comparison limit reached or comparator declined inline comparison; fall back to full route.
    Fallback,
}

/// One selected ordered-set publication owner.
pub struct ResidentEtsOrderedTable {
    table: TableId,
    publication: Arc<RwLock<ResidentEtsOrderedPublication>>,
    accounting: Option<AccountingContext>,
}

impl ResidentEtsOrderedTable {
    /// Descend the current AVL tree directly against borrowed node keys without
    /// cloning per-node `Arc` handles or reserving route vectors, stopping at
    /// 64 comparisons (`Fallback`) or returning `Decided(None)` / `Decided(Some(r))`.
    ///
    /// # Errors
    /// Propagates any error returned by `compare` or `on_found`.
    ///
    /// # Panics
    /// Panics if the table publication lock is poisoned.
    #[doc(hidden)]
    pub fn with_borrowed_lookup<R, E>(
        &self,
        mut compare: impl FnMut(&OwnedTerm) -> Result<Option<Ordering>, E>,
        on_found: impl FnOnce(&OwnedTerm, &[OwnedTerm]) -> Result<R, E>,
    ) -> Result<ResidentEtsOrderedBorrowedLookup<R>, E> {
        const MAX_BORROWED_COMPARISONS: usize = 64;
        let root = self
            .publication
            .read()
            .expect("selected ordered ETS publication poisoned")
            .version
            .root
            .clone();
        let mut current = root.as_deref();
        let mut comparisons = 0_usize;
        while let Some(node) = current {
            if comparisons >= MAX_BORROWED_COMPARISONS {
                return Ok(ResidentEtsOrderedBorrowedLookup::Fallback);
            }
            comparisons += 1;
            let Some(ordering) = compare(&node.key)? else {
                return Ok(ResidentEtsOrderedBorrowedLookup::Fallback);
            };
            match ordering {
                Ordering::Equal => {
                    return on_found(&node.key, &node.objects)
                        .map(|result| ResidentEtsOrderedBorrowedLookup::Decided(Some(result)));
                }
                Ordering::Less => current = node.left.as_deref(),
                Ordering::Greater => current = node.right.as_deref(),
            }
        }
        Ok(ResidentEtsOrderedBorrowedLookup::Decided(None))
    }
    /// Publish an empty version only against the exact observed generation.
    /// The displaced version remains owned by the caller for postlease cleanup.
    pub(crate) fn commit_clear(
        &self,
        snapshot: &ResidentEtsOrderedTableSnapshot,
        replacement: &mut Option<ResidentEtsOrderedStoreVersion>,
    ) -> Result<ResidentEtsOrderedStoreVersion, ResidentEtsOrderedRejection> {
        if replacement.is_none() {
            return Err(ResidentEtsOrderedRejection::Invariant);
        }
        let mut publication = self
            .publication
            .write()
            .expect("selected ETS clear publication poisoned");
        if snapshot.table != self.table {
            return Err(ResidentEtsOrderedRejection::Invariant);
        }
        if snapshot.generation != publication.generation {
            return Err(ResidentEtsOrderedRejection::StalePublication);
        }
        let generation = publication
            .generation
            .checked_add(1)
            .ok_or(ResidentEtsOrderedRejection::SystemLimit)?;
        let replacement = replacement
            .take()
            .expect("an uncommitted clear retains its empty version");
        match &mut publication.traversal {
            ResidentEtsOrderedTraversalSeat::Available(path) => path.clear(),
            ResidentEtsOrderedTraversalSeat::Borrowed
            | ResidentEtsOrderedTraversalSeat::PreservedBorrowed => {
                publication.traversal = ResidentEtsOrderedTraversalSeat::InvalidatedBorrowed
            }
            ResidentEtsOrderedTraversalSeat::InvalidatedBorrowed => {}
        }
        let retired = core::mem::replace(&mut publication.version, replacement);
        publication.generation = generation;
        drop(publication);
        Ok(retired)
    }

    /// Create one empty ordered table in an exact VM domain.
    pub fn new(table: TableId, vm: VmIdentityDomain) -> Self {
        dreamvm_alloc::with_current_category(AllocationCategory::Ets, || Self {
            table,
            accounting: dreamvm_alloc::capture_context(),
            publication: Arc::new(RwLock::new(ResidentEtsOrderedPublication {
                generation: 0,
                version: ResidentEtsOrderedStoreVersion::new(vm),
                traversal: ResidentEtsOrderedTraversalSeat::Available(Vec::new()),
            })),
        })
    }

    /// Read the current count without retaining a snapshot capability.
    ///
    /// # Panics
    /// Panics if the table publication lock is poisoned.
    pub(crate) fn object_count(&self) -> usize {
        self.publication
            .read()
            .expect("selected ordered ETS publication poisoned")
            .version
            .object_count()
    }

    /// Read the count only if the publication lock is free and unpoisoned.
    pub(crate) fn try_object_count(&self) -> Option<usize> {
        Some(self.publication.try_read().ok()?.version.object_count())
    }

    /// Retain one immutable publication snapshot.
    ///
    /// # Panics
    /// Panics if the table publication lock is poisoned.
    pub fn snapshot(&self) -> ResidentEtsOrderedTableSnapshot {
        let publication = self
            .publication
            .read()
            .expect("selected ordered ETS publication poisoned");
        ResidentEtsOrderedTableSnapshot {
            publication: Some(Arc::downgrade(&self.publication)),
            table: self.table,
            generation: publication.generation,
            version: publication.version.clone(),
            accounting: self.accounting.clone(),
        }
    }

    /// Retain the current version only when its publication lock is free.
    ///
    /// A panic-hook crashdump skips ETS data if a writer already owns this
    /// lock, rather than waiting for that scheduler to make progress.
    #[must_use]
    pub fn try_snapshot(&self) -> Option<ResidentEtsOrderedTableSnapshot> {
        let publication = self.publication.try_read().ok()?;
        Some(ResidentEtsOrderedTableSnapshot {
            publication: Some(Arc::downgrade(&self.publication)),
            table: self.table,
            generation: publication.generation,
            version: publication.version.clone(),
            accounting: self.accounting.clone(),
        })
    }

    /// Publish one allocation-complete ordered mutation.
    ///
    /// # Errors
    /// Returns the intact mutation for a foreign table, stale base generation,
    /// or exhausted generation counter, leaving the publication unchanged.
    ///
    /// # Panics
    /// Panics if the table publication lock is poisoned.
    pub fn commit(
        &self,
        mutation: ResidentEtsOrderedTableMutation,
    ) -> Result<ResidentEtsOrderedCommitOutcome, ResidentEtsOrderedCommitFailure> {
        let (outcome, retired) = self.commit_retaining_version(mutation)?;
        drop(retired);
        Ok(outcome)
    }

    /// Publish an allocation-complete mutation and return its displaced version.
    /// The caller must retire that version after releasing its resident lease.
    ///
    /// # Errors
    /// Returns the intact mutation for a foreign table, stale generation, or
    /// exhausted publication generation, without changing the table.
    ///
    /// # Panics
    /// Panics if the publication lock is poisoned.
    pub fn commit_retaining_version(
        &self,
        mutation: ResidentEtsOrderedTableMutation,
    ) -> Result<
        (
            ResidentEtsOrderedCommitOutcome,
            ResidentEtsOrderedStoreVersion,
        ),
        ResidentEtsOrderedCommitFailure,
    > {
        let mut publication = self
            .publication
            .write()
            .expect("selected ordered ETS publication poisoned");
        let rejection = if mutation.table != self.table {
            Some(ResidentEtsOrderedRejection::Invariant)
        } else if mutation.base_generation != publication.generation {
            Some(ResidentEtsOrderedRejection::StalePublication)
        } else {
            None
        };
        if let Some(rejection) = rejection {
            return Err(ResidentEtsOrderedCommitFailure {
                mutation,
                rejection,
            });
        }
        let Some(generation) = publication.generation.checked_add(1) else {
            return Err(ResidentEtsOrderedCommitFailure {
                mutation,
                rejection: ResidentEtsOrderedRejection::SystemLimit,
            });
        };
        let kind = mutation.prepared.kind;
        if mutation.prepared.preserve_update_path {
            match &mut publication.traversal {
                ResidentEtsOrderedTraversalSeat::Available(path) => {
                    rebind_traversal_path(path, &mutation.prepared.version.root);
                }
                ResidentEtsOrderedTraversalSeat::Borrowed => {
                    publication.traversal = ResidentEtsOrderedTraversalSeat::PreservedBorrowed
                }
                ResidentEtsOrderedTraversalSeat::PreservedBorrowed
                | ResidentEtsOrderedTraversalSeat::InvalidatedBorrowed => {}
            }
        } else {
            match &mut publication.traversal {
                ResidentEtsOrderedTraversalSeat::Available(path) => path.clear(),
                ResidentEtsOrderedTraversalSeat::Borrowed
                | ResidentEtsOrderedTraversalSeat::PreservedBorrowed => {
                    publication.traversal = ResidentEtsOrderedTraversalSeat::InvalidatedBorrowed
                }
                ResidentEtsOrderedTraversalSeat::InvalidatedBorrowed => {}
            }
        }
        let retired = core::mem::replace(&mut publication.version, mutation.prepared.version);
        publication.generation = generation;
        drop(publication);
        Ok((
            ResidentEtsOrderedCommitOutcome { generation, kind },
            retired,
        ))
    }
}

/// Successful ordered-set publication.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResidentEtsOrderedCommitOutcome {
    /// New exact publication generation.
    pub generation: u64,
    /// Semantic result of the mutation.
    pub kind: ResidentEtsOrderedMutationKind,
}

/// Failed ordered-set publication retaining the prepared version.
#[must_use = "a failed ordered ETS commit retains its mutation"]
pub struct ResidentEtsOrderedCommitFailure {
    mutation: ResidentEtsOrderedTableMutation,
    rejection: ResidentEtsOrderedRejection,
}

impl ResidentEtsOrderedCommitFailure {
    /// Consume the failure into the exact mutation and reason.
    pub fn into_parts(self) -> (ResidentEtsOrderedTableMutation, ResidentEtsOrderedRejection) {
        (self.mutation, self.rejection)
    }
}

fn ordered_owned_failure(
    route: ResidentEtsOrderedMissingRoute,
    key: OwnedTerm,
    objects: Vec<OwnedTerm>,
    rejection: ResidentEtsOrderedRejection,
) -> ResidentEtsOrderedPrepareFailure {
    ResidentEtsOrderedPrepareFailure {
        route: ResidentEtsOrderedRetryRoute::Missing(route),
        key,
        objects,
        rejection,
    }
}

fn ordered_selected_owned_failure(
    route: ResidentEtsOrderedSelectedRoute,
    key: OwnedTerm,
    objects: Vec<OwnedTerm>,
    rejection: ResidentEtsOrderedRejection,
) -> ResidentEtsOrderedPrepareFailure {
    ResidentEtsOrderedPrepareFailure {
        route: ResidentEtsOrderedRetryRoute::Selected(route),
        key,
        objects,
        rejection,
    }
}

fn ordered_nonterminal_failure(
    step: ResidentEtsOrderedTableQueryStep,
    key: OwnedTerm,
    objects: Vec<OwnedTerm>,
) -> ResidentEtsOrderedPrepareFailure {
    let ResidentEtsOrderedTableQueryStep::Next { route, .. } = step else {
        unreachable!("terminal ordered steps prepare directly")
    };
    ResidentEtsOrderedPrepareFailure {
        route: ResidentEtsOrderedRetryRoute::Nonterminal(route),
        key,
        objects,
        rejection: ResidentEtsOrderedRejection::Invariant,
    }
}

fn rebuild_path(mut path: Vec<ResidentEtsOrderedFrame>, mut child: Link) -> Link {
    while let Some(frame) = path.pop() {
        let rebuilt = match frame.branch {
            ResidentEtsOrderedBranch::Left => balance(
                frame.node.key.clone(),
                Arc::clone(&frame.node.objects),
                child,
                frame.node.right.clone(),
            ),
            ResidentEtsOrderedBranch::Right => balance(
                frame.node.key.clone(),
                Arc::clone(&frame.node.objects),
                frame.node.left.clone(),
                child,
            ),
        };
        child = Some(rebuilt);
    }
    child
}

// Select the existing rotation before allocating its parent. The owned parent
// parts move into their final node; every retained node still uses new's checks.
fn balance(
    key: OwnedTerm,
    objects: Arc<[OwnedTerm]>,
    left: Link,
    right: Link,
) -> Arc<ResidentEtsOrderedNode> {
    let skew = i32::from(height(&left)) - i32::from(height(&right));
    if skew > 1 {
        let child = left.as_ref().expect("left-heavy AVL node has a left child");
        if height(&child.left) < height(&child.right) {
            return rotate_left_right(key, objects, left, right);
        }
        return rotate_right(key, objects, left, right);
    }
    if skew < -1 {
        let child = right
            .as_ref()
            .expect("right-heavy AVL node has a right child");
        if height(&child.right) < height(&child.left) {
            return rotate_right_left(key, objects, left, right);
        }
        return rotate_left(key, objects, left, right);
    }
    ResidentEtsOrderedNode::new(key, objects, left, right)
}

fn rotate_right(
    key: OwnedTerm,
    objects: Arc<[OwnedTerm]>,
    left: Link,
    right: Link,
) -> Arc<ResidentEtsOrderedNode> {
    let left = left.as_ref().expect("right rotation has a left child");
    let right = ResidentEtsOrderedNode::new(key, objects, left.right.clone(), right);
    ResidentEtsOrderedNode::new(
        left.key.clone(),
        Arc::clone(&left.objects),
        left.left.clone(),
        Some(right),
    )
}

fn rotate_left(
    key: OwnedTerm,
    objects: Arc<[OwnedTerm]>,
    left: Link,
    right: Link,
) -> Arc<ResidentEtsOrderedNode> {
    let right = right.as_ref().expect("left rotation has a right child");
    let left = ResidentEtsOrderedNode::new(key, objects, left, right.left.clone());
    ResidentEtsOrderedNode::new(
        right.key.clone(),
        Arc::clone(&right.objects),
        Some(left),
        right.right.clone(),
    )
}

fn rotate_left_right(
    key: OwnedTerm,
    objects: Arc<[OwnedTerm]>,
    left: Link,
    right: Link,
) -> Arc<ResidentEtsOrderedNode> {
    let left = left.as_ref().expect("double rotation has a left child");
    let pivot = left
        .right
        .as_ref()
        .expect("left-right rotation has a pivot");
    let new_left = ResidentEtsOrderedNode::new(
        left.key.clone(),
        Arc::clone(&left.objects),
        left.left.clone(),
        pivot.left.clone(),
    );
    let new_right = ResidentEtsOrderedNode::new(key, objects, pivot.right.clone(), right);
    ResidentEtsOrderedNode::new(
        pivot.key.clone(),
        Arc::clone(&pivot.objects),
        Some(new_left),
        Some(new_right),
    )
}

fn rotate_right_left(
    key: OwnedTerm,
    objects: Arc<[OwnedTerm]>,
    left: Link,
    right: Link,
) -> Arc<ResidentEtsOrderedNode> {
    let right = right.as_ref().expect("double rotation has a right child");
    let pivot = right
        .left
        .as_ref()
        .expect("right-left rotation has a pivot");
    let new_left = ResidentEtsOrderedNode::new(key, objects, left, pivot.left.clone());
    let new_right = ResidentEtsOrderedNode::new(
        right.key.clone(),
        Arc::clone(&right.objects),
        pivot.right.clone(),
        right.right.clone(),
    );
    ResidentEtsOrderedNode::new(
        pivot.key.clone(),
        Arc::clone(&pivot.objects),
        Some(new_left),
        Some(new_right),
    )
}

fn remove_selected_node(node: &Arc<ResidentEtsOrderedNode>) -> Link {
    match (&node.left, &node.right) {
        (None, right) => right.clone(),
        (left, None) => left.clone(),
        (Some(left), Some(right)) => {
            let (new_left, predecessor) = remove_max(Arc::clone(left));
            Some(balance(
                predecessor.key.clone(),
                Arc::clone(&predecessor.objects),
                new_left,
                Some(Arc::clone(right)),
            ))
        }
    }
}

fn remove_max(node: Arc<ResidentEtsOrderedNode>) -> (Link, Arc<ResidentEtsOrderedNode>) {
    let Some(right) = node.right.as_ref() else {
        return (node.left.clone(), node);
    };
    let (new_right, maximum) = remove_max(Arc::clone(right));
    let rebuilt = balance(
        node.key.clone(),
        Arc::clone(&node.objects),
        node.left.clone(),
        new_right,
    );
    (Some(rebuilt), maximum)
}

fn height(link: &Link) -> u16 {
    match link {
        Some(node) => node.height,
        None => 0,
    }
}

fn key_count(link: &Link) -> usize {
    match link {
        Some(node) => node.key_count,
        None => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn small(value: i64) -> OwnedTerm {
        OwnedTerm::portable_small(value).unwrap()
    }

    fn small_node(key: i64, left: Link, right: Link) -> Arc<ResidentEtsOrderedNode> {
        ResidentEtsOrderedNode::new(small(key), Arc::from(vec![small(key * 10)]), left, right)
    }

    type SmallNodeShape = (i64, Option<i64>, Option<i64>, u16, usize);

    fn small_shape(root: &Link) -> Vec<SmallNodeShape> {
        fn visit(root: &Link, out: &mut Vec<SmallNodeShape>) {
            if let Some(node) = root {
                let key = |child: &Link| {
                    child
                        .as_ref()
                        .map(|node| node.key.as_portable_small().unwrap())
                };
                out.push((
                    node.key.as_portable_small().unwrap(),
                    key(&node.left),
                    key(&node.right),
                    node.height,
                    node.key_count,
                ));
                visit(&node.left, out);
                visit(&node.right, out);
            }
        }
        let mut result = Vec::new();
        visit(root, &mut result);
        result
    }

    fn checked_small_tree(root: &Link) -> Vec<i64> {
        fn visit(root: &Link, keys: &mut Vec<i64>) -> (u16, usize) {
            let Some(node) = root else { return (0, 0) };
            let (left_height, left_count) = visit(&node.left, keys);
            let key = node.key.as_portable_small().unwrap();
            if let Some(previous) = keys.last() {
                assert!(*previous < key);
            }
            keys.push(key);
            assert_eq!(node.objects.len(), 1);
            assert_eq!(node.objects[0].as_portable_small(), Some(key * 10));
            let (right_height, right_count) = visit(&node.right, keys);
            assert!(left_height.abs_diff(right_height) <= 1);
            assert_eq!(node.height, left_height.max(right_height) + 1);
            assert_eq!(node.key_count, left_count + right_count + 1);
            (node.height, node.key_count)
        }
        let mut keys = Vec::new();
        visit(root, &mut keys);
        keys
    }

    fn small_put(
        version: &ResidentEtsOrderedStoreVersion,
        key: i64,
    ) -> ResidentEtsOrderedStoreVersion {
        let mut step = version.query();
        loop {
            step = match step {
                ResidentEtsOrderedQueryStep::Next(route) => {
                    let current = route.candidate().unwrap().key.as_portable_small().unwrap();
                    route
                        .advance(key.cmp(&current))
                        .unwrap_or_else(|_| panic!("small unit route advances"))
                }
                ResidentEtsOrderedQueryStep::Missing(route) => {
                    return route
                        .prepare_insert(small(key), vec![small(key * 10)])
                        .unwrap_or_else(|_| panic!("small insertion prepares"))
                        .version;
                }
                ResidentEtsOrderedQueryStep::Selected(_) => panic!("test keys are distinct"),
            };
        }
    }

    fn small_remove(
        version: &ResidentEtsOrderedStoreVersion,
        key: i64,
    ) -> ResidentEtsOrderedStoreVersion {
        let mut step = version.query();
        loop {
            step = match step {
                ResidentEtsOrderedQueryStep::Next(route) => {
                    let current = route.candidate().unwrap().key.as_portable_small().unwrap();
                    route
                        .advance(key.cmp(&current))
                        .unwrap_or_else(|_| panic!("small removal route advances"))
                }
                ResidentEtsOrderedQueryStep::Selected(route) => {
                    return route.prepare_remove().version;
                }
                ResidentEtsOrderedQueryStep::Missing(_) => panic!("test key exists"),
            };
        }
    }

    fn small_find(root: &Link, key: i64) -> &Arc<ResidentEtsOrderedNode> {
        let node = root.as_ref().expect("test key exists");
        match key.cmp(&node.key.as_portable_small().unwrap()) {
            Ordering::Less => small_find(&node.left, key),
            Ordering::Greater => small_find(&node.right, key),
            Ordering::Equal => node,
        }
    }

    #[test]
    fn all_four_owned_part_rotations_keep_topology_and_old_versions() {
        for keys in [[3, 2, 1], [1, 2, 3], [3, 1, 2], [1, 3, 2]] {
            let mut version = ResidentEtsOrderedStoreVersion::new(VmIdentityDomain::new());
            let mut retained = Vec::new();
            for key in keys {
                retained.push((version.clone(), small_shape(&version.root)));
                version = small_put(&version, key);
                assert_eq!(checked_small_tree(&version.root).len(), version.key_count());
            }
            assert_eq!(
                small_shape(&version.root),
                vec![
                    (2, Some(1), Some(3), 2, 3),
                    (1, None, None, 1, 1),
                    (3, None, None, 1, 1)
                ]
            );
            for (old, shape) in retained {
                assert_eq!(small_shape(&old.root), shape);
                checked_small_tree(&old.root);
            }
        }
    }

    #[test]
    fn deletion_child_height_ties_keep_single_rotation_and_shared_subtrees() {
        for (keys, deleted, expected_root, shared) in [
            ([4, 2, 5, 1, 3], 5, 2, [1, 3]),
            ([2, 1, 4, 3, 5], 1, 4, [3, 5]),
        ] {
            let mut version = ResidentEtsOrderedStoreVersion::new(VmIdentityDomain::new());
            for key in keys {
                version = small_put(&version, key);
            }
            let shape = small_shape(&version.root);
            let removed = small_remove(&version, deleted);
            assert_eq!(
                removed.root.as_ref().unwrap().key.as_portable_small(),
                Some(expected_root)
            );
            let expected = keys
                .into_iter()
                .filter(|key| *key != deleted)
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>();
            assert_eq!(checked_small_tree(&removed.root), expected);
            assert_eq!(removed.object_count(), 4);
            for key in shared {
                assert!(Arc::ptr_eq(
                    small_find(&version.root, key),
                    small_find(&removed.root, key)
                ));
            }
            assert_eq!(small_shape(&version.root), shape);
            assert_eq!(checked_small_tree(&version.root).len(), 5);
        }
    }

    #[test]
    fn deep_predecessor_removal_balances_path_without_changing_old_topology() {
        for double in [false, true] {
            let leaf = |key| Some(small_node(key, None, None));
            let left_untouched = small_node(
                4,
                Some(small_node(2, leaf(1), leaf(3))),
                Some(small_node(6, leaf(5), leaf(7))),
            );
            let right_untouched = small_node(
                20,
                Some(small_node(18, leaf(17), leaf(19))),
                Some(small_node(22, leaf(21), leaf(23))),
            );
            // Removing maximum14 makes node12 left-heavy. Its child is either
            // tied (single rotation) or right-heavy (left-right rotation).
            let inner = if double {
                small_node(9, None, leaf(10))
            } else {
                small_node(10, leaf(9), leaf(11))
            };
            let left = small_node(
                8,
                Some(Arc::clone(&left_untouched)),
                Some(small_node(12, Some(inner), leaf(14))),
            );
            let root = small_node(
                16,
                Some(Arc::clone(&left)),
                Some(Arc::clone(&right_untouched)),
            );
            let count = root.key_count;
            let version = ResidentEtsOrderedStoreVersion {
                vm: VmIdentityDomain::new(),
                root: Some(root),
                key_count: count,
                object_count: count,
            };
            let before = small_shape(&version.root);
            let old_keys = checked_small_tree(&version.root);
            let (without_max, maximum) = remove_max(Arc::clone(&left));
            assert!(Arc::ptr_eq(
                &maximum,
                small_find(&Some(Arc::clone(&left)), 14)
            ));
            assert_eq!(
                small_find(&without_max, 8)
                    .right
                    .as_ref()
                    .unwrap()
                    .key
                    .as_portable_small(),
                Some(10)
            );
            assert_eq!(
                checked_small_tree(&without_max),
                old_keys
                    .iter()
                    .copied()
                    .filter(|key| *key < 16 && *key != 14)
                    .collect::<Vec<_>>()
            );
            let removed = small_remove(&version, 16);
            assert_eq!(
                removed.root.as_ref().unwrap().key.as_portable_small(),
                Some(14),
                "left maximum remains physical replacement"
            );
            assert_eq!(
                checked_small_tree(&removed.root),
                old_keys
                    .into_iter()
                    .filter(|key| *key != 16)
                    .collect::<Vec<_>>()
            );
            assert!(Arc::ptr_eq(small_find(&removed.root, 4), &left_untouched));
            assert!(Arc::ptr_eq(small_find(&removed.root, 20), &right_untouched));
            assert!(Arc::ptr_eq(
                &removed.root.as_ref().unwrap().objects,
                &maximum.objects
            ));
            assert_eq!(
                (removed.key_count(), removed.object_count()),
                (count - 1, count - 1)
            );
            assert_eq!(small_shape(&version.root), before);
            checked_small_tree(&version.root);
        }
    }

    fn insert(
        version: &ResidentEtsOrderedStoreVersion,
        relation_path: &[Ordering],
        key: i64,
        object: i64,
    ) -> ResidentEtsOrderedStoreVersion {
        let mut step = version.query();
        for relation in relation_path {
            step = match step {
                ResidentEtsOrderedQueryStep::Next(route) => route
                    .advance(*relation)
                    .unwrap_or_else(|_| panic!("route advances")),
                _ => panic!("relation path ended early"),
            };
        }
        let ResidentEtsOrderedQueryStep::Missing(route) = step else {
            panic!("insertion path must be absent")
        };
        route
            .prepare_insert(small(key), vec![small(object)])
            .unwrap_or_else(|_| panic!("insert prepares"))
            .version
    }

    #[test]
    fn qualified_update_rebinds_borrowed_static_path_to_published_row() {
        let domain = VmIdentityDomain::new();
        let table = ResidentEtsOrderedTable::new(TableId(12), domain.clone());
        let zero = ResidentEtsOrderedStoreVersion::new(domain);
        let one = insert(&zero, &[], 2, 20);
        let two = insert(&one, &[Ordering::Less], 1, 10);
        table.publication.write().unwrap().version = two;
        // Qualify an actual warm-buffer borrower in either allocation policy.
        drop(table.snapshot().begin_navigation_objects(false).unwrap());
        let mut cursor = table.snapshot().begin_navigation_objects(false).unwrap();
        assert_eq!(
            cursor.next().unwrap().unwrap().as_portable_small(),
            Some(10)
        );
        let step = table
            .snapshot()
            .query()
            .advance(Ordering::Less)
            .unwrap_or_else(|_| panic!("root search reaches left row"));
        let step = step
            .advance(Ordering::Equal)
            .unwrap_or_else(|_| panic!("left row selected"));
        let mut mutation = step
            .prepare_put(small(1), vec![small(11)])
            .unwrap_or_else(|_| panic!("replacement prepares"));
        mutation.qualify_update_without_resize();
        let (_, retired) = table
            .commit_retaining_version(mutation)
            .unwrap_or_else(|_| panic!("qualified replacement publishes"));
        // The accepted reader keeps its original objects until retirement.
        assert_eq!(
            cursor
                .current_objects()
                .unwrap()
                .next()
                .unwrap()
                .as_portable_small(),
            Some(10)
        );
        drop(cursor);
        let current = table.snapshot().traversal(true).unwrap();
        assert_eq!(current.nodes.len(), 2);
        assert_eq!(
            current.nodes.last().unwrap().objects[0].as_portable_small(),
            Some(11)
        );
        drop(current);
        drop(retired);
    }

    #[cfg(feature = "ordered-slot-rank")]
    fn rank_fixture() -> ResidentEtsOrderedTable {
        let domain = VmIdentityDomain::new();
        let table = ResidentEtsOrderedTable::new(TableId(71), domain.clone());
        let mut version = ResidentEtsOrderedStoreVersion::new(domain);
        for (key, path) in [
            (4, vec![]),
            (2, vec![Ordering::Less]),
            (6, vec![Ordering::Greater]),
            (1, vec![Ordering::Less, Ordering::Less]),
            (3, vec![Ordering::Less, Ordering::Greater]),
            (5, vec![Ordering::Greater, Ordering::Less]),
            (7, vec![Ordering::Greater, Ordering::Greater]),
        ] {
            version = insert(&version, &path, key, key * 10);
        }
        table.publication.write().unwrap().version = version;
        table
    }

    #[test]
    fn ordered_routes_refuse_empty_object_arrays_without_changing_source() {
        let source = ResidentEtsOrderedStoreVersion::new(VmIdentityDomain::new());
        let ResidentEtsOrderedQueryStep::Missing(route) = source.query() else {
            panic!("empty source")
        };
        let Err(failure) = route.prepare_insert(small(1), Vec::new()) else {
            panic!("empty insertion refuses")
        };
        assert_eq!(failure.rejection, ResidentEtsOrderedRejection::Invariant);
        assert!(failure.objects.is_empty());
        assert_eq!(source.key_count(), 0);
        let one = insert(&source, &[], 1, 10);
        let ResidentEtsOrderedQueryStep::Next(route) = one.query() else {
            panic!("one live node")
        };
        let selected = route
            .advance(Ordering::Equal)
            .unwrap_or_else(|_| panic!("one selected node"));
        let ResidentEtsOrderedQueryStep::Selected(route) = selected else {
            panic!("exact row")
        };
        let Err(failure) = route.prepare_replace(small(1), Vec::new()) else {
            panic!("empty replacement refuses")
        };
        assert_eq!(failure.rejection, ResidentEtsOrderedRejection::Invariant);
        assert!(failure.objects.is_empty());
        assert_eq!((one.key_count(), one.object_count()), (1, 1));
        assert_eq!(
            one.root.as_ref().unwrap().objects[0].as_portable_small(),
            Some(10)
        );
    }

    #[cfg(feature = "ordered-slot-rank")]
    fn finish_rank(cursor: &mut ResidentEtsOrderedSlotCursor, budget: usize) -> (OwnedTerm, usize) {
        use dreamvm_term::ResidentEtsHashSlotStep as Step;
        assert!(budget > 0);
        let mut charged = 0;
        for _ in 0..16 {
            match cursor
                .advance(budget)
                .unwrap_or_else(|_| panic!("valid rank advances"))
            {
                Step::Pending { work } => {
                    assert_eq!(work, budget);
                    charged += work;
                }
                Step::Object { object, work } => {
                    assert!((1..=budget).contains(&work));
                    return (object, charged + work);
                }
                _ => panic!("the exact rank emits one original object"),
            }
        }
        panic!("seven-node rank fixture has bounded depth")
    }

    #[cfg(feature = "ordered-slot-rank")]
    #[test]
    fn rank_slot_charges_edges_preserves_exact_root_and_exhausts_without_work() {
        use dreamvm_term::ResidentEtsHashSlotStep as Step;
        for budget in [1, 2, 64] {
            let table = rank_fixture();
            let source = table.snapshot();
            for rank in 0..7 {
                let mut cursor = source.begin_slot_rank(rank).unwrap();
                assert!(Arc::ptr_eq(
                    cursor.traversal.root.as_ref().unwrap(),
                    source.version.root.as_ref().unwrap()
                ));
                assert!(matches!(cursor.advance(0), Ok(Step::Pending { work: 0 })));
                assert_eq!(cursor.traversal.nodes.len(), 1);
                let independent = source.traversal(true).unwrap();
                assert!(
                    independent.seat.is_none(),
                    "concurrent borrower gets no static seat"
                );
                drop(independent);
                let (object, work) = finish_rank(&mut cursor, budget);
                assert_eq!(object.as_portable_small(), Some((rank as i64 + 1) * 10));
                assert_eq!(
                    work,
                    cursor.traversal.nodes.len(),
                    "one charge for each inspected physical node"
                );
                assert!(matches!(cursor.advance(0), Ok(Step::End { work: 0 })));
                assert!(matches!(cursor.advance(64), Ok(Step::End { work: 0 })));
            }
        }
    }

    #[cfg(feature = "ordered-slot-rank")]
    #[test]
    fn partial_rank_path_remains_a_valid_read_and_neighbor_cache() {
        let table = rank_fixture();
        let source = table.snapshot();
        let mut cursor = source.begin_slot_rank(0).unwrap();
        assert!(matches!(
            cursor.advance(1),
            Ok(dreamvm_term::ResidentEtsHashSlotStep::Pending { work: 1 })
        ));
        assert_eq!(
            cursor
                .traversal
                .nodes
                .last()
                .unwrap()
                .key
                .as_portable_small(),
            Some(2)
        );
        drop(cursor);
        let query = source.read_query().unwrap();
        let ResidentEtsOrderedTableQueryStep::Next { route, .. } = &query else {
            panic!("cached read candidate")
        };
        assert_eq!(route.candidate().unwrap().key.as_portable_small(), Some(2));
        let selected = query
            .advance(Ordering::Equal)
            .unwrap_or_else(|_| panic!("exact cached row"));
        assert_eq!(
            selected
                .objects()
                .unwrap()
                .next()
                .unwrap()
                .as_portable_small(),
            Some(20)
        );
        drop(selected);
        let mut neighbor = source.neighbor(false).unwrap();
        for _ in 0..16 {
            if neighbor.ready() {
                break;
            }
            let candidate = neighbor.candidate().unwrap().as_portable_small().unwrap();
            neighbor.advance(2i64.cmp(&candidate));
        }
        assert!(neighbor.ready());
        assert_eq!(neighbor.candidate().unwrap().as_portable_small(), Some(3));
    }

    #[cfg(feature = "ordered-slot-rank")]
    #[test]
    fn rank_borrow_survives_preserved_update_and_rebinds_after_partial_seek() {
        for initial_steps in [0, 1] {
            let table = rank_fixture();
            let source = table.snapshot();
            let mut cursor = source.begin_slot_rank(1).unwrap();
            if initial_steps != 0 {
                assert!(matches!(
                    cursor.advance(1),
                    Ok(dreamvm_term::ResidentEtsHashSlotStep::Pending { work: 1 })
                ));
            }
            let step = table
                .snapshot()
                .query()
                .advance(Ordering::Less)
                .unwrap_or_else(|_| panic!("left row query"));
            let step = step
                .advance(Ordering::Equal)
                .unwrap_or_else(|_| panic!("left row selected"));
            let mut mutation = step
                .prepare_put(small(2), vec![small(21)])
                .unwrap_or_else(|_| panic!("same-sized update prepares"));
            mutation.qualify_update_without_resize();
            let (_, retired) = table
                .commit_retaining_version(mutation)
                .unwrap_or_else(|_| panic!("preserving update publishes"));
            let (object, _) = finish_rank(&mut cursor, 1);
            assert_eq!(
                object.as_portable_small(),
                Some(20),
                "accepted cursor keeps original row"
            );
            drop(cursor);
            let current = table.snapshot().traversal(true).unwrap();
            assert_eq!(
                current.nodes.last().unwrap().objects[0].as_portable_small(),
                Some(21)
            );
            assert!(Arc::ptr_eq(
                current.nodes.first().unwrap(),
                current.root.as_ref().unwrap()
            ));
            drop(current);
            drop(retired);
        }
    }

    #[cfg(feature = "ordered-slot-rank")]
    #[test]
    fn rank_borrow_keeps_old_rows_but_cannot_restore_invalidated_path() {
        for clear in [false, true] {
            let table = rank_fixture();
            let source = table.snapshot();
            let mut cursor = source.begin_slot_rank(6).unwrap();
            assert!(matches!(
                cursor.advance(1),
                Ok(dreamvm_term::ResidentEtsHashSlotStep::Pending { work: 1 })
            ));
            if clear {
                let mut empty = Some(ResidentEtsOrderedStoreVersion::new(
                    source.version.vm.clone(),
                ));
                let retired = table.commit_clear(&source, &mut empty).unwrap();
                let (object, _) = finish_rank(&mut cursor, 1);
                assert_eq!(object.as_portable_small(), Some(70));
                drop(cursor);
                drop(retired);
            } else {
                let selected = table
                    .snapshot()
                    .mutation_query()
                    .advance(Ordering::Equal)
                    .unwrap_or_else(|_| panic!("old root selected"));
                let mutation = selected.prepare_remove().unwrap();
                let (_, retired) = table
                    .commit_retaining_version(mutation)
                    .unwrap_or_else(|_| panic!("root deletion publishes"));
                let (object, _) = finish_rank(&mut cursor, 1);
                assert_eq!(object.as_portable_small(), Some(70));
                drop(cursor);
                drop(retired);
            }
            let current = table.snapshot().traversal(true).unwrap();
            assert!(
                current.nodes.is_empty(),
                "invalidated borrower cannot republish old coordinates"
            );
            drop(current);
            let mut stale = source.begin_slot_rank(0).unwrap();
            assert!(stale.traversal.seat.is_none());
            assert_eq!(finish_rank(&mut stale, 1).0.as_portable_small(), Some(10));
        }
    }

    #[test]
    fn borrowed_static_path_cannot_return_after_table_clear() {
        let domain = VmIdentityDomain::new();
        let table = ResidentEtsOrderedTable::new(TableId(11), domain.clone());
        let zero = ResidentEtsOrderedStoreVersion::new(domain.clone());
        let one = insert(&zero, &[], 2, 20);
        let two = insert(&one, &[Ordering::Less], 1, 10);
        table.publication.write().unwrap().version = two;
        let snapshot = table.snapshot();
        drop(snapshot.begin_navigation_objects(false).unwrap());
        let mut cursor = snapshot.begin_navigation_objects(false).unwrap();
        assert_eq!(
            cursor.next().unwrap().unwrap().as_portable_small(),
            Some(10)
        );
        // A second caller cannot borrow or replace the active static seat.
        let independent = snapshot.traversal(true).unwrap();
        assert!(independent.seat.is_none());
        let mut empty = Some(ResidentEtsOrderedStoreVersion::new(domain));
        let retired = table.commit_clear(&snapshot, &mut empty).unwrap();
        assert_eq!(
            cursor.next().unwrap().unwrap().as_portable_small(),
            Some(20)
        );
        drop(cursor);
        let current = table.snapshot().traversal(true).unwrap();
        assert!(current.nodes.is_empty());
        assert!(current.root.is_none());
        assert!(current.seat.is_some());
        drop(current);
        drop(independent);
        drop(retired);
    }

    #[test]
    fn ordered_routes_path_copy_and_rebalance_without_mutating_sources() {
        let zero = ResidentEtsOrderedStoreVersion::new(VmIdentityDomain::new());
        let one = insert(&zero, &[], 2, 20);
        let two = insert(&one, &[Ordering::Less], 1, 10);
        let three = insert(&two, &[Ordering::Greater], 3, 30);
        assert_eq!(zero.key_count(), 0);
        assert_eq!(three.key_count(), 3);
        assert_eq!(three.object_count(), 3);

        let ResidentEtsOrderedQueryStep::Next(route) = three.query() else {
            panic!("three-node AVL has a root")
        };
        let ResidentEtsOrderedQueryStep::Selected(selected) = route
            .advance(Ordering::Equal)
            .unwrap_or_else(|_| panic!("equal relation selects root"))
        else {
            panic!("equal relation must select")
        };
        let removed = selected.prepare_remove();
        assert_eq!(removed.version.key_count(), 2);
        // OTP delsub replaces a two-child root with its physical predecessor.
        // Retained identity ordering can change later, so topology is observable.
        assert_eq!(
            removed
                .version
                .root
                .as_ref()
                .unwrap()
                .key
                .as_portable_small(),
            Some(1)
        );
        assert_eq!(
            three.root.as_ref().unwrap().key.as_portable_small(),
            Some(2)
        );
        assert_eq!(three.key_count(), 3);
    }

    #[test]
    fn ordered_remove_is_unpublished_and_requeries_after_stale_commit() {
        let table = ResidentEtsOrderedTable::new(TableId(8), VmIdentityDomain::new());
        let first = table
            .snapshot()
            .query()
            .prepare_put(small(1), vec![small(10)])
            .unwrap_or_else(|_| panic!("first ordered key prepares"));
        table
            .commit(first)
            .unwrap_or_else(|_| panic!("first ordered key publishes"));

        let stale_snapshot = table.snapshot();
        let selected = stale_snapshot
            .query()
            .advance(Ordering::Equal)
            .unwrap_or_else(|_| panic!("equal relation selects first key"));
        let stale_remove = selected
            .prepare_remove()
            .unwrap_or_else(|| panic!("selected ordered removal prepares"));

        let missing = stale_snapshot
            .query()
            .advance(Ordering::Greater)
            .unwrap_or_else(|_| panic!("greater relation advances"));
        let second = missing
            .prepare_put(small(2), vec![small(20)])
            .unwrap_or_else(|_| panic!("second ordered key prepares"));
        table
            .commit(second)
            .unwrap_or_else(|_| panic!("second ordered key publishes"));
        let (_stale_remove, rejection) = table.commit(stale_remove).unwrap_err().into_parts();
        assert_eq!(rejection, ResidentEtsOrderedRejection::StalePublication);
        assert_eq!(table.snapshot().key_count(), 2);

        let selected = table
            .snapshot()
            .query()
            .advance(Ordering::Equal)
            .unwrap_or_else(|_| panic!("current equal relation selects first key"));
        let remove = selected
            .prepare_remove()
            .unwrap_or_else(|| panic!("current ordered removal prepares"));
        let outcome = table
            .commit(remove)
            .unwrap_or_else(|_| panic!("current ordered removal publishes"));
        assert_eq!(
            outcome.kind,
            ResidentEtsOrderedMutationKind::Remove { removed_objects: 1 }
        );
        assert_eq!(table.snapshot().key_count(), 1);
        assert_eq!(table.snapshot().object_count(), 1);
    }

    #[test]
    fn arithmetic_equal_relation_replaces_one_key_class() {
        let zero = ResidentEtsOrderedStoreVersion::new(VmIdentityDomain::new());
        let one = insert(&zero, &[], 1, 10);
        let ResidentEtsOrderedQueryStep::Next(route) = one.query() else {
            panic!("one-node AVL has a root")
        };
        let ResidentEtsOrderedQueryStep::Selected(selected) = route
            .advance(Ordering::Equal)
            .unwrap_or_else(|_| panic!("arithmetic alias selects retained key"))
        else {
            panic!("arithmetic alias must select")
        };
        let replaced = selected
            .prepare_replace(small(1), vec![small(11)])
            .unwrap_or_else(|_| panic!("replacement prepares"));
        assert_eq!(replaced.version.key_count(), 1);
        assert_eq!(replaced.version.object_count(), 1);
        assert_eq!(
            replaced.kind(),
            ResidentEtsOrderedMutationKind::Put { inserted: false }
        );
    }

    #[test]
    fn snapshot_cursor_walks_forward_and_exactly_reversed() {
        let zero = ResidentEtsOrderedStoreVersion::new(VmIdentityDomain::new());
        let one = insert(&zero, &[], 2, 20);
        let two = insert(&one, &[Ordering::Less], 1, 10);
        let three = insert(&two, &[Ordering::Greater], 3, 30);
        let snapshot = ResidentEtsOrderedTableSnapshot {
            publication: None,
            table: TableId(7),
            generation: 0,
            version: three,
            accounting: None,
        };
        let collect = |reverse| {
            let mut cursor = snapshot.begin_objects(reverse).unwrap();
            let mut values = Vec::new();
            while let Some(object) = cursor.next().unwrap() {
                values.push(object.as_portable_small().unwrap());
            }
            values
        };
        let forward = collect(false);
        let mut reverse = collect(true);
        reverse.reverse();
        assert_eq!(forward, vec![10, 20, 30]);
        assert_eq!(reverse, forward);
    }

    #[test]
    fn foldr_sums_all_values() {
        let zero = ResidentEtsOrderedStoreVersion::new(VmIdentityDomain::new());
        let one = insert(&zero, &[], 1, 5);
        let two = insert(&one, &[Ordering::Greater], 2, 15);
        let snapshot = ResidentEtsOrderedTableSnapshot {
            publication: None,
            table: TableId(8),
            generation: 0,
            version: two,
            accounting: None,
        };
        let mut cursor = snapshot.begin_objects(true).unwrap();
        let mut sum = 0;
        while let Some(object) = cursor.next().unwrap() {
            sum += object.as_portable_small().unwrap();
        }
        assert_eq!(sum, 20);
    }

    #[test]
    fn foldr_ordered_set_visits_in_reverse_key_order() {
        let zero = ResidentEtsOrderedStoreVersion::new(VmIdentityDomain::new());
        let one = insert(&zero, &[], 2, 20);
        let two = insert(&one, &[Ordering::Less], 1, 10);
        let three = insert(&two, &[Ordering::Greater], 3, 30);
        let snapshot = ResidentEtsOrderedTableSnapshot {
            publication: None,
            table: TableId(9),
            generation: 0,
            version: three,
            accounting: None,
        };
        let mut cursor = snapshot.begin_objects(true).unwrap();
        let mut visited = Vec::new();
        while let Some(object) = cursor.next().unwrap() {
            visited.push(object.as_portable_small().unwrap());
        }
        assert_eq!(visited, vec![30, 20, 10]);
    }

    #[test]
    fn warm_traversal_reuses_available_seat_buffer_without_allocation() {
        let table = ResidentEtsOrderedTable::new(TableId(15), VmIdentityDomain::new());
        let put1 = table
            .snapshot()
            .query()
            .prepare_put(small(1), vec![small(10)])
            .unwrap_or_else(|_| panic!("prepare put1"));
        table.commit(put1).unwrap_or_else(|_| panic!("commit put1"));
        let put2 = table
            .snapshot()
            .query()
            .advance(Ordering::Greater)
            .unwrap_or_else(|_| panic!("advance put2"))
            .prepare_put(small(2), vec![small(20)])
            .unwrap_or_else(|_| panic!("prepare put2"));
        table.commit(put2).unwrap_or_else(|_| panic!("commit put2"));
        let put3 = table
            .snapshot()
            .query()
            .advance(Ordering::Greater)
            .unwrap_or_else(|_| panic!("advance put3 root"))
            .advance(Ordering::Greater)
            .unwrap_or_else(|_| panic!("advance put3 right"))
            .prepare_put(small(3), vec![small(30)])
            .unwrap_or_else(|_| panic!("prepare put3"));
        table.commit(put3).unwrap_or_else(|_| panic!("commit put3"));

        let snapshot = table.snapshot();
        // First navigation primes the traversal seat
        let cursor = snapshot.begin_navigation_objects(false).unwrap();
        drop(cursor);

        // Publication seat should now be Available with capacity >= height
        let (buf_ptr, buf_cap) = match &table.publication.read().unwrap().traversal {
            ResidentEtsOrderedTraversalSeat::Available(nodes) => {
                assert!(nodes.capacity() > 0);
                (nodes.as_ptr(), nodes.capacity())
            }
            _ => panic!("seat must be available after dropping cursor"),
        };

        // Second navigation should take the warm seat without fresh allocation
        let cursor2 = snapshot.begin_navigation_objects(false).unwrap();
        assert_eq!(cursor2.traversal.nodes.as_ptr(), buf_ptr);
        assert_eq!(cursor2.traversal.nodes.capacity(), buf_cap);

        // While cursor2 is active, seat must be Borrowed
        assert!(matches!(
            table.publication.read().unwrap().traversal,
            ResidentEtsOrderedTraversalSeat::Borrowed
        ));

        // When cursor2 drops, seat returns to Available with the same buffer
        drop(cursor2);
        match &table.publication.read().unwrap().traversal {
            ResidentEtsOrderedTraversalSeat::Available(nodes) => {
                assert_eq!(nodes.as_ptr(), buf_ptr);
                assert_eq!(nodes.capacity(), buf_cap);
            }
            _ => panic!("seat must be available again after dropping cursor2"),
        }
    }

    #[test]
    fn borrowed_lookup_hits_misses_and_respects_bounded_comparisons() {
        let domain = VmIdentityDomain::new();
        let table = ResidentEtsOrderedTable::new(TableId(77), domain.clone());
        let mut version = ResidentEtsOrderedStoreVersion::new(domain);
        version = insert(&version, &[], 5, 50);
        version = insert(&version, &[Ordering::Less], 3, 30);
        version = insert(&version, &[Ordering::Greater], 8, 80);
        table.publication.write().unwrap().version = version;

        let lookup_i64 = |target: i64| {
            table
                .with_borrowed_lookup(
                    |key| {
                        let k = key.as_portable_small().expect("small key");
                        Ok::<_, ()>(Some(target.cmp(&k)))
                    },
                    |_, objects| Ok(objects[0].as_portable_small()),
                )
                .unwrap()
        };
        assert_eq!(
            lookup_i64(3),
            ResidentEtsOrderedBorrowedLookup::Decided(Some(Some(30)))
        );
        assert_eq!(
            lookup_i64(8),
            ResidentEtsOrderedBorrowedLookup::Decided(Some(Some(80)))
        );
        assert_eq!(
            lookup_i64(6),
            ResidentEtsOrderedBorrowedLookup::Decided(None)
        );
        // Comparator declining inline comparison triggers Fallback.
        let declined: ResidentEtsOrderedBorrowedLookup<()> = table
            .with_borrowed_lookup(|_| Ok::<_, ()>(None), |_, _| Ok(()))
            .unwrap();
        assert_eq!(declined, ResidentEtsOrderedBorrowedLookup::Fallback);

        // Deep chain exceeding 64 comparisons falls back cleanly without error.
        let mut deep_root: Link = None;
        for k in (1..=70_i64).rev() {
            deep_root = Some(ResidentEtsOrderedNode::new(
                small(k),
                Arc::from([small(k * 10)]),
                None,
                deep_root,
            ));
        }
        table.publication.write().unwrap().version.root = deep_root;
        let overflowed = table
            .with_borrowed_lookup(
                |key| {
                    let k = key.as_portable_small().expect("small key");
                    Ok::<_, ()>(Some(70_i64.cmp(&k)))
                },
                |_, objects| Ok(objects[0].as_portable_small()),
            )
            .unwrap();
        assert_eq!(overflowed, ResidentEtsOrderedBorrowedLookup::Fallback);
    }
}
