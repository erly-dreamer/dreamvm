//! Synchronous equality under one immutable storage loan.

#![forbid(unsafe_code)]

use super::*;
use crate::execution_word::persistent_map_store::{
    SemanticHashHeader, compare_object_headers, finish_semantic_object_hash, hash_object_header,
    socket_persistent_field_with_plan,
};
use crate::otp_hamt::{OtpHamtBorrowedCandidates, OtpHamtIter};

/// A persistent child retains its publication plan as well as its actual
/// borrowed root. Raw Fragment pair order alone carries no semantic proof.
#[derive(Clone, Copy)]
enum ExactObject<'a> {
    Live(SocketMessageObject<'a>),
    Persistent(SocketPersistentObject<'a>, &'a PersistentSemanticPlan),
    Activated(PreparedSemanticObject),
}

impl PartialEq for ExactObject<'_> {
    fn eq(&self, other: &Self) -> bool {
        match (*self, *other) {
            (Self::Live(a), Self::Live(b)) => a == b,
            (Self::Persistent(a, x), Self::Persistent(b, y)) => a == b && core::ptr::eq(x, y),
            (Self::Activated(a), Self::Activated(b)) => a == b,
            _ => false,
        }
    }
}
impl Eq for ExactObject<'_> {}
impl Hash for ExactObject<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        core::mem::discriminant(self).hash(state);
        match self {
            Self::Live(object) => object.hash(state),
            Self::Persistent(object, plan) => {
                object.hash(state);
                core::ptr::from_ref(*plan).hash(state);
            }
            Self::Activated(object) => object.hash(state),
        }
    }
}

#[derive(Clone, Copy)]
enum ExactNode<'a> {
    Root,
    Field(ExactObject<'a>, usize),
    Persistent(&'a PersistentRoot, &'a PersistentSemanticPlan),
    Origin(
        &'a HamtDescriptor,
        ResidentMapOriginToken,
        ResidentMapOriginRole,
    ),
}

enum ExactSource<'a> {
    Resident(SocketMessageSource<'a>),
    Activated(&'a ActivatedModuleLiteralTermRef<'a>),
}

impl<'a> ExactSource<'a> {
    fn persistent(
        root: &'a PersistentRoot,
        plan: &'a PersistentSemanticPlan,
    ) -> Result<SemanticValue<'a, ExactObject<'a>>, PersistentMapRejection> {
        Ok(match socket_persistent_root_value(root)? {
            SemanticValue::Scalar(value) => SemanticValue::Scalar(value),
            SemanticValue::Object(object) => {
                SemanticValue::Object(ExactObject::Persistent(object, plan))
            }
        })
    }

    fn value(
        &self,
        node: ExactNode<'a>,
    ) -> Result<SemanticValue<'_, ExactObject<'a>>, PersistentMapRejection> {
        match node {
            ExactNode::Root => self.root_value(),
            ExactNode::Field(object, index) => self.object_field_value(object, index),
            ExactNode::Persistent(root, plan) => Self::persistent(root, plan),
            ExactNode::Origin(descriptor, token, role) => {
                let Self::Resident(source) = self else {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                };
                Ok(match source.origin_value(descriptor, token, role)? {
                    SemanticValue::Scalar(value) => SemanticValue::Scalar(value),
                    SemanticValue::Object(object) => {
                        SemanticValue::Object(ExactObject::Live(object))
                    }
                })
            }
        }
    }

    fn map(
        &self,
        object: ExactObject<'a>,
        count: usize,
    ) -> Result<ExactMap<'_>, PersistentMapRejection> {
        match object {
            ExactObject::Persistent(SocketPersistentObject::Map(store), plan) => {
                Ok(ExactMap::Store(store, plan))
            }
            ExactObject::Live(SocketMessageObject::Live(LiveSemanticObject::Resident(
                LiveResidentSemanticObject::Descriptor(reference),
            ))) if reference.kind == DescriptorRecordKind::HamtMap => {
                let Self::Resident(source) = self else {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                };
                Ok(ExactMap::Hybrid(
                    source
                        .live
                        .owner
                        .project_hamt_descriptor_in_source(reference, Some(&source.live.source))
                        .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?,
                ))
            }
            ExactObject::Activated(object) => {
                let Self::Activated(source) = self else {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                };
                Ok(match source.borrowed_exact_map_store(object)? {
                    Some((store, plan)) => ExactMap::Store(store, plan),
                    None => ExactMap::Indexed(ExactObject::Activated(object), count),
                })
            }
            _ => Ok(ExactMap::Indexed(object, count)),
        }
    }

    fn same_source(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Resident(a), Self::Resident(b)) => core::ptr::eq(a.live.owner, b.live.owner),
            (Self::Activated(a), Self::Activated(b)) => core::ptr::eq(*a, *b),
            _ => false,
        }
    }
}

impl<'a> ExactMapKeySemanticSource for ExactSource<'a> {
    type Object = ExactObject<'a>;

    fn root_value(&self) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        Ok(match self {
            Self::Resident(source) => match source.root_value()? {
                SemanticValue::Scalar(value) => SemanticValue::Scalar(value),
                SemanticValue::Object(object) => SemanticValue::Object(ExactObject::Live(object)),
            },
            Self::Activated(source) => match source.root_value()? {
                SemanticValue::Scalar(value) => SemanticValue::Scalar(value),
                SemanticValue::Object(object) => {
                    SemanticValue::Object(ExactObject::Activated(object))
                }
            },
        })
    }

    fn object_header(
        &self,
        object: Self::Object,
    ) -> Result<SemanticObjectHeader<'_>, PersistentMapRejection> {
        match object {
            ExactObject::Persistent(object, _) => socket_persistent_header(object),
            ExactObject::Live(object) => {
                let Self::Resident(source) = self else {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                };
                source.object_header(object)
            }
            ExactObject::Activated(object) => {
                let Self::Activated(source) = self else {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                };
                source.object_header(object)
            }
        }
    }

    fn native_record_field_name(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<&str, PersistentMapRejection> {
        match object {
            ExactObject::Persistent(object, _) => socket_persistent_native_field(object, index),
            ExactObject::Live(object) => {
                let Self::Resident(source) = self else {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                };
                source.native_record_field_name(object, index)
            }
            ExactObject::Activated(object) => {
                let Self::Activated(source) = self else {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                };
                source.native_record_field_name(object, index)
            }
        }
    }

    fn object_field_value(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        Ok(match object {
            ExactObject::Persistent(object, plan) => {
                match socket_persistent_field_with_plan(object, index, Some(plan))? {
                    SemanticValue::Scalar(value) => SemanticValue::Scalar(value),
                    SemanticValue::Object(object) => {
                        SemanticValue::Object(ExactObject::Persistent(object, plan))
                    }
                }
            }
            ExactObject::Live(object) => {
                let Self::Resident(source) = self else {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                };
                match source.object_field_value(object, index)? {
                    SemanticValue::Scalar(value) => SemanticValue::Scalar(value),
                    SemanticValue::Object(object) => {
                        SemanticValue::Object(ExactObject::Live(object))
                    }
                }
            }
            ExactObject::Activated(object) => {
                let Self::Activated(source) = self else {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                };
                match source.object_field_value(object, index)? {
                    SemanticValue::Scalar(value) => SemanticValue::Scalar(value),
                    SemanticValue::Object(object) => {
                        SemanticValue::Object(ExactObject::Activated(object))
                    }
                }
            }
        })
    }
}

#[derive(Clone, Copy)]
enum ExactMap<'a> {
    Indexed(ExactObject<'a>, usize),
    Store(&'a PersistentMapStore, &'a PersistentSemanticPlan),
    Hybrid(&'a HamtDescriptor),
}

impl<'a> ExactMap<'a> {
    fn entries(self) -> ExactEntries<'a> {
        match self {
            Self::Indexed(object, count) => ExactEntries::Indexed {
                object,
                count,
                next: 0,
            },
            Self::Store(store, plan) => ExactEntries::Store {
                entries: store.borrowed_entries(),
                plan,
            },
            Self::Hybrid(descriptor) => ExactEntries::Hybrid {
                descriptor,
                base: descriptor.store.borrowed_entries(),
                overlay: descriptor.origins.map.iter(),
            },
        }
    }

    fn candidates(self, hash: MapKeyHash64) -> Result<ExactCandidates<'a>, PersistentMapRejection> {
        Ok(match self {
            Self::Store(store, plan) => ExactCandidates {
                base: store.borrowed_candidates(hash)?,
                plan,
                overlay: None,
                next: 0,
            },
            Self::Hybrid(descriptor) => ExactCandidates {
                base: descriptor.store.borrowed_candidates(hash)?,
                plan: descriptor.semantic_plan(),
                overlay: Some((
                    descriptor,
                    descriptor
                        .origins
                        .map
                        .borrowed_candidates(hash)
                        .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?,
                )),
                next: 0,
            },
            Self::Indexed(..) => return Err(PersistentMapRejection::InvalidFragmentProjection),
        })
    }
}

type ExactEntry<'a> = (ExactNode<'a>, ExactNode<'a>, Option<MapKeyHash64>);

enum ExactEntries<'a> {
    Indexed {
        object: ExactObject<'a>,
        count: usize,
        next: usize,
    },
    Store {
        entries: OtpHamtIter<'a, PersistentRoot, PersistentRoot>,
        plan: &'a PersistentSemanticPlan,
    },
    Hybrid {
        descriptor: &'a HamtDescriptor,
        base: OtpHamtIter<'a, PersistentRoot, PersistentRoot>,
        overlay: OtpHamtIter<'a, ResidentMapOriginToken, ResidentMapOriginToken>,
    },
}

impl<'a> Iterator for ExactEntries<'a> {
    type Item = ExactEntry<'a>;
    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Indexed {
                object,
                count,
                next,
            } => {
                if *next == *count {
                    return None;
                }
                let pair = *next;
                *next += 1;
                Some((
                    ExactNode::Field(*object, pair),
                    ExactNode::Field(*object, pair + *count),
                    None,
                ))
            }
            Self::Store { entries, plan } => entries.next().map(|entry| {
                (
                    ExactNode::Persistent(entry.key(), plan),
                    ExactNode::Persistent(entry.value(), plan),
                    Some(entry.hash()),
                )
            }),
            Self::Hybrid {
                descriptor,
                base,
                overlay,
            } => {
                if let Some(entry) = base.next() {
                    let plan = descriptor.semantic_plan();
                    return Some((
                        ExactNode::Persistent(entry.key(), plan),
                        ExactNode::Persistent(entry.value(), plan),
                        Some(entry.hash()),
                    ));
                }
                overlay.next().map(|entry| {
                    (
                        ExactNode::Origin(descriptor, *entry.key(), ResidentMapOriginRole::Key),
                        ExactNode::Origin(descriptor, *entry.value(), ResidentMapOriginRole::Value),
                        Some(entry.hash()),
                    )
                })
            }
        }
    }
}

struct ExactCandidates<'a> {
    base: OtpHamtBorrowedCandidates<'a, PersistentRoot, PersistentRoot>,
    plan: &'a PersistentSemanticPlan,
    overlay: Option<(
        &'a HamtDescriptor,
        OtpHamtBorrowedCandidates<'a, ResidentMapOriginToken, ResidentMapOriginToken>,
    )>,
    next: usize,
}

impl<'a> Iterator for ExactCandidates<'a> {
    type Item = (ExactNode<'a>, ExactNode<'a>);
    fn next(&mut self) -> Option<Self::Item> {
        let index = self.next;
        self.next += 1;
        let overlay_len = self
            .overlay
            .as_ref()
            .map_or(0, |(_, entries)| entries.len());
        if index < overlay_len {
            let (descriptor, entries) = self.overlay.as_ref()?;
            let entry = entries.get(index)?;
            return Some((
                ExactNode::Origin(descriptor, *entry.key(), ResidentMapOriginRole::Key),
                ExactNode::Origin(descriptor, *entry.value(), ResidentMapOriginRole::Value),
            ));
        }
        self.base.get(index - overlay_len).map(|entry| {
            (
                ExactNode::Persistent(entry.key(), self.plan),
                ExactNode::Persistent(entry.value(), self.plan),
            )
        })
    }
}

#[cfg(test)]
thread_local! {
    static REFUSE_STACK_RESERVATION: Cell<bool> = const { Cell::new(false) };
}

#[cfg(test)]
pub(super) struct StackReservationFault;

#[cfg(test)]
impl Drop for StackReservationFault {
    fn drop(&mut self) {
        REFUSE_STACK_RESERVATION.with(|fault| fault.set(false));
    }
}

#[cfg(test)]
pub(super) fn refuse_stack_reservations() -> StackReservationFault {
    REFUSE_STACK_RESERVATION.with(|fault| {
        assert!(
            !fault.replace(true),
            "one exact stack reservation fault per thread"
        );
    });
    StackReservationFault
}

fn push<T>(stack: &mut Vec<T>, frame: T) -> Result<(), PersistentMapRejection> {
    #[cfg(test)]
    if stack.len() == stack.capacity() && REFUSE_STACK_RESERVATION.with(Cell::get) {
        return Err(PersistentMapRejection::Storage {
            stage: "exact comparison stack",
        });
    }
    stack
        .try_reserve(1)
        .map_err(|_| PersistentMapRejection::Storage {
            stage: "exact comparison stack",
        })?;
    stack.push(frame);
    Ok(())
}

enum HashChildren<'a> {
    Fields {
        object: ExactObject<'a>,
        next: usize,
        count: usize,
    },
    Map {
        entries: ExactEntries<'a>,
        value: Option<ExactNode<'a>>,
    },
}

impl<'a> HashChildren<'a> {
    fn next(&mut self) -> Option<ExactNode<'a>> {
        match self {
            Self::Fields {
                object,
                next,
                count,
            } => {
                if *next == *count {
                    return None;
                }
                let index = *next;
                *next += 1;
                Some(ExactNode::Field(*object, index))
            }
            Self::Map { entries, value } => {
                if let Some(value) = value.take() {
                    return Some(value);
                }
                let (key, next_value, _) = entries.next()?;
                *value = Some(next_value);
                Some(key)
            }
        }
    }
}

struct HashFrame<'a> {
    header: SemanticHashHeader,
    children: HashChildren<'a>,
    start: usize,
}

/// The equality dependency uses the same hash law as stored routing hashes.
/// It owns only traversal frames and child digests, with no graph memoization.
fn key_hash<'a>(
    source: &'a ExactSource<'a>,
    root: ExactNode<'a>,
) -> Result<u64, PersistentMapRejection> {
    let routing = FixedMapKeyState;
    let mut work = SemanticWork::default();
    let mut frames: Vec<HashFrame<'a>> = Vec::new();
    let mut digests = Vec::new();
    let mut next = Some(root);
    loop {
        if let Some(node) = next.take() {
            match source.value(node)? {
                SemanticValue::Scalar(value) => {
                    push(&mut digests, hash_scalar(&routing, &value, &mut work)?)?
                }
                SemanticValue::Object(object) => {
                    let header = source.object_header(object)?;
                    let children = match header {
                        SemanticObjectHeader::Map { pair_count, .. } => HashChildren::Map {
                            entries: source.map(object, pair_count)?.entries(),
                            value: None,
                        },
                        _ => HashChildren::Fields {
                            object,
                            next: 0,
                            count: header.value_count(),
                        },
                    };
                    push(
                        &mut frames,
                        HashFrame {
                            header: hash_object_header(
                                &routing, source, object, header, &mut work,
                            )?,
                            children,
                            start: digests.len(),
                        },
                    )?;
                }
            }
        }
        loop {
            let Some(frame) = frames.last_mut() else {
                return digests
                    .pop()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection);
            };
            if let Some(child) = frame.children.next() {
                next = Some(child);
                break;
            }
            let frame = frames.pop().expect("the current hash frame exists");
            let digest = finish_semantic_object_hash(
                &routing,
                frame.header,
                &digests[frame.start..],
                &mut work,
            )?;
            digests.truncate(frame.start);
            push(&mut digests, digest)?;
        }
    }
}

enum EqualityFrame<'a> {
    Fields {
        left: ExactObject<'a>,
        right: ExactObject<'a>,
        next: usize,
        count: usize,
        relation: SemanticEquality,
        exact_keys: usize,
    },
    Map {
        entries: ExactEntries<'a>,
        target: ExactMap<'a>,
        from_left: bool,
        relation: SemanticEquality,
    },
    Candidates {
        key: ExactNode<'a>,
        value: ExactNode<'a>,
        from_left: bool,
        relation: SemanticEquality,
        candidates: ExactCandidates<'a>,
        candidate_value: ExactNode<'a>,
    },
}

fn orient<'a>(
    from_left: bool,
    source: ExactNode<'a>,
    target: ExactNode<'a>,
) -> (ExactNode<'a>, ExactNode<'a>) {
    if from_left {
        (source, target)
    } else {
        (target, source)
    }
}

fn equal<'a>(
    left: &'a ExactSource<'a>,
    right: &'a ExactSource<'a>,
    relation: SemanticEquality,
) -> Result<bool, PersistentMapRejection> {
    #[cfg(feature = "test-observability")]
    crate::storage_access_observation::note_exact_comparison();
    let mut stack: Vec<EqualityFrame<'a>> = Vec::new();
    let mut next = Some((ExactNode::Root, ExactNode::Root, relation));
    let mut equal = true;
    loop {
        if let Some((left_node, right_node, relation)) = next.take() {
            #[cfg(feature = "test-observability")]
            crate::storage_access_observation::note_exact_pair();
            equal = match (left.value(left_node)?, right.value(right_node)?) {
                (SemanticValue::Scalar(a), SemanticValue::Scalar(b)) => {
                    scalar_equal_with(&a, &b, relation)
                }
                (SemanticValue::Object(a), SemanticValue::Object(b)) => {
                    if left.same_source(right) && a == b {
                        true
                    } else {
                        let a_header = left.object_header(a)?;
                        let b_header = right.object_header(b)?;
                        if compare_object_headers(left, a, a_header, right, b, b_header)?
                            != Ordering::Equal
                        {
                            false
                        } else {
                            let count = a_header.value_count();
                            if count != b_header.value_count() {
                                return Err(PersistentMapRejection::InvalidFragmentProjection);
                            }
                            match a_header {
                                SemanticObjectHeader::Map { pair_count, .. } => {
                                    let a_map = left.map(a, pair_count)?;
                                    let b_map = right.map(b, pair_count)?;
                                    match (a_map, b_map) {
                                        (ExactMap::Indexed(..), ExactMap::Indexed(..)) => push(
                                            &mut stack,
                                            EqualityFrame::Fields {
                                                left: a,
                                                right: b,
                                                next: 0,
                                                count,
                                                relation,
                                                exact_keys: pair_count,
                                            },
                                        )?,
                                        (_, ExactMap::Indexed(..)) => push(
                                            &mut stack,
                                            EqualityFrame::Map {
                                                entries: b_map.entries(),
                                                target: a_map,
                                                from_left: false,
                                                relation,
                                            },
                                        )?,
                                        _ => push(
                                            &mut stack,
                                            EqualityFrame::Map {
                                                entries: a_map.entries(),
                                                target: b_map,
                                                from_left: true,
                                                relation,
                                            },
                                        )?,
                                    }
                                }
                                _ => push(
                                    &mut stack,
                                    EqualityFrame::Fields {
                                        left: a,
                                        right: b,
                                        next: 0,
                                        count,
                                        relation,
                                        exact_keys: 0,
                                    },
                                )?,
                            }
                            true
                        }
                    }
                }
                _ => false,
            };
        }
        loop {
            let Some(frame) = stack.pop() else {
                return Ok(equal);
            };
            match frame {
                EqualityFrame::Fields {
                    left,
                    right,
                    next: index,
                    count,
                    relation,
                    exact_keys,
                } => {
                    if !equal || index == count {
                        continue;
                    }
                    if index + 1 < count {
                        push(
                            &mut stack,
                            EqualityFrame::Fields {
                                left,
                                right,
                                next: index + 1,
                                count,
                                relation,
                                exact_keys,
                            },
                        )?;
                    }
                    next = Some((
                        ExactNode::Field(left, index),
                        ExactNode::Field(right, index),
                        if index < exact_keys {
                            SemanticEquality::Exact
                        } else {
                            relation
                        },
                    ));
                    break;
                }
                EqualityFrame::Map {
                    mut entries,
                    target,
                    from_left,
                    relation,
                } => {
                    if !equal {
                        continue;
                    }
                    let Some((key, value, hash)) = entries.next() else {
                        continue;
                    };
                    let source = if from_left { left } else { right };
                    let hash = match hash {
                        Some(hash) => hash,
                        None => MapKeyHash64::from_raw(key_hash(source, key)?),
                    };
                    let mut candidates = target.candidates(hash)?;
                    let Some((candidate_key, candidate_value)) = candidates.next() else {
                        equal = false;
                        continue;
                    };
                    push(
                        &mut stack,
                        EqualityFrame::Map {
                            entries,
                            target,
                            from_left,
                            relation,
                        },
                    )?;
                    push(
                        &mut stack,
                        EqualityFrame::Candidates {
                            key,
                            value,
                            from_left,
                            candidates,
                            candidate_value,
                            relation,
                        },
                    )?;
                    let (left, right) = orient(from_left, key, candidate_key);
                    next = Some((left, right, SemanticEquality::Exact));
                    break;
                }
                EqualityFrame::Candidates {
                    key,
                    value,
                    from_left,
                    mut candidates,
                    candidate_value,
                    relation,
                } => {
                    if equal {
                        let (left, right) = orient(from_left, value, candidate_value);
                        next = Some((left, right, relation));
                        break;
                    }
                    if let Some((candidate_key, candidate_value)) = candidates.next() {
                        push(
                            &mut stack,
                            EqualityFrame::Candidates {
                                key,
                                value,
                                from_left,
                                candidates,
                                candidate_value,
                                relation,
                            },
                        )?;
                        let (left, right) = orient(from_left, key, candidate_key);
                        next = Some((left, right, SemanticEquality::Exact));
                        break;
                    }
                }
            }
        }
    }
}

impl RegionSetTermRef<'_> {
    pub(super) fn equal_synchronous(
        &self,
        other: &RegionSetTermRef<'_>,
        relation: SemanticEquality,
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        if core::ptr::eq(self.owner, other.owner) && self.word == other.word {
            return Ok(true);
        }
        let left = ExactSource::Resident(SocketMessageSource {
            live: self
                .semantic_source()
                .map_err(term_ref::map_live_semantic_rejection)?,
        });
        let right = ExactSource::Resident(SocketMessageSource {
            live: other
                .semantic_source()
                .map_err(term_ref::map_live_semantic_rejection)?,
        });
        equal(&left, &right, relation).map_err(term_ref::map_live_semantic_rejection)
    }

    pub(super) fn equal_activated_synchronous(
        &self,
        other: &ActivatedModuleLiteralTermRef<'_>,
        relation: SemanticEquality,
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        let left = ExactSource::Resident(SocketMessageSource {
            live: self
                .semantic_source()
                .map_err(term_ref::map_live_semantic_rejection)?,
        });
        let right = ExactSource::Activated(other);
        equal(&left, &right, relation).map_err(term_ref::map_live_semantic_rejection)
    }
}

impl ActivatedModuleLiteralTermRef<'_> {
    /// Compare two activated literal values with BEAM exact equality.
    ///
    /// The comparison completes in this immutable borrow without charging
    /// traversal reductions or retaining roots for a continuation.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for malformed storage or stack refusal.
    pub fn exact_equal(
        &self,
        other: &ActivatedModuleLiteralTermRef<'_>,
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        let left = ExactSource::Activated(self);
        let right = ExactSource::Activated(other);
        equal(&left, &right, SemanticEquality::Exact).map_err(term_ref::map_live_semantic_rejection)
    }
}

impl ActivatedModuleLiteralTermRef<'_> {
    /// Compare two activated values with BEAM `==` equality.
    ///
    /// Numeric values compare by mathematical value, while map keys remain
    /// exact. The comparison completes in this immutable borrow without
    /// traversal reductions or roots retained for a continuation.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection for malformed storage or stack refusal.
    pub fn equivalent_equal(
        &self,
        other: &ActivatedModuleLiteralTermRef<'_>,
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        let left = ExactSource::Activated(self);
        let right = ExactSource::Activated(other);
        equal(&left, &right, SemanticEquality::Equivalent)
            .map_err(term_ref::map_live_semantic_rejection)
    }
}
