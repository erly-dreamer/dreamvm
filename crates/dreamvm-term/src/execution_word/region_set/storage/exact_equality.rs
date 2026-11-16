//! Synchronous equality under one immutable storage loan.

#![forbid(unsafe_code)]

use super::*;
use crate::execution_word::otp_internal_hash::{OtpMapHashPath, otp_internal_hash_with_workspace};
use crate::execution_word::persistent_map_store::{
    compare_object_headers, hash_persistent_fragment_object, socket_persistent_field_with_plan,
};
use crate::otp_hamt::{OtpHamtBorrowedCandidates, OtpHamtIter};

#[path = "term_order.rs"]
mod term_order;

/// A persistent child retains its publication plan as well as its actual
/// borrowed root. Raw Fragment pair order alone carries no semantic proof.
#[derive(Clone, Copy)]
pub(super) enum ExactObject<'a> {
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
    // An actual child word copied under the enclosing resident source loan.
    ResidentWord(ExecutionWord),
    Field(ExactObject<'a>, usize),
    Persistent(&'a PersistentRoot, &'a PersistentSemanticPlan),
}

pub(super) enum ExactSource<'a> {
    Resident(&'a SocketMessageSource<'a>),
    Activated(&'a ActivatedModuleLiteralTermRef<'a>),
}

#[derive(Clone, Copy)]
enum FlatMapView<'a> {
    Resident {
        source: &'a LiveRegionSemanticSource<'a>,
        object: LiveResidentSemanticObject,
        pair_count: usize,
    },
}

impl FlatMapView<'_> {
    fn pair_count(self) -> usize {
        match self {
            Self::Resident { pair_count, .. } => pair_count,
        }
    }

    fn loader_field_word(self, index: usize) -> Result<ExecutionWord, PersistentMapRejection> {
        match self {
            Self::Resident { source, object, .. } => {
                source.resident_loader_field_word(object, index)
            }
        }
    }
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
            ExactNode::ResidentWord(word) => {
                let Self::Resident(source) = self else {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                };
                Ok(match source.word_value(word)? {
                    SemanticValue::Scalar(value) => SemanticValue::Scalar(value),
                    SemanticValue::Object(object) => {
                        SemanticValue::Object(ExactObject::Live(object))
                    }
                })
            }
            ExactNode::Field(object, index) => self.object_field_value(object, index),
            ExactNode::Persistent(root, plan) => Self::persistent(root, plan),
        }
    }

    fn map(
        &self,
        object: ExactObject<'a>,
        count: usize,
    ) -> Result<ExactMap<'_>, PersistentMapRejection> {
        if let Some(flat) = self.resident_flat_map(object)?
            && flat.pair_count() > 32
        {
            return Ok(ExactMap::WideFlat(flat));
        }
        if let ExactObject::Live(SocketMessageObject::Live(live_object)) = object
            && let Self::Resident(source) = self
            && let Some((root, map_size)) = source.live.direct_hamt_root(live_object)?
        {
            if map_size != count {
                return Err(PersistentMapRejection::InvalidFragmentProjection);
            }
            return Ok(ExactMap::DirectHamt {
                source: &source.live,
                root,
                pair_count: map_size,
            });
        }
        match object {
            ExactObject::Persistent(SocketPersistentObject::Map(store), plan) => {
                Ok(ExactMap::Store(store, plan))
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

    fn resident_flat_map(
        &self,
        object: ExactObject<'a>,
    ) -> Result<Option<FlatMapView<'a>>, PersistentMapRejection> {
        let ExactObject::Live(SocketMessageObject::Live(LiveSemanticObject::Resident(object))) =
            object
        else {
            return Ok(None);
        };
        let Self::Resident(source) = self else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        match object {
            LiveResidentSemanticObject::Descriptor(_) => Ok(None),
            LiveResidentSemanticObject::Direct { space, start } => {
                let Some(view) = DirectMapAllocationView::at(&source.live.source, space, start)
                    .map_err(semantic_source::map_direct_hamt_semantic_rejection)?
                else {
                    return Ok(None);
                };
                let DirectMapAllocationKind::FlatMap { pair_count } = view.kind() else {
                    return Ok(None);
                };
                Ok(Some(FlatMapView::Resident {
                    source: &source.live,
                    object,
                    pair_count,
                }))
            }
            LiveResidentSemanticObject::LiteralArea { reference, .. } => {
                let kind = LiteralAreaMapAllocationView::public_value_kind(
                    &source.live.source,
                    reference,
                    RelocationWordLocation::Root(reference.word_offset() as usize),
                )
                .map_err(semantic_source::map_direct_hamt_semantic_rejection)?;
                let Some(DirectMapAllocationKind::FlatMap { pair_count }) = kind else {
                    return Ok(None);
                };
                Ok(Some(FlatMapView::Resident {
                    source: &source.live,
                    object,
                    pair_count,
                }))
            }
        }
    }

    fn same_source(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Resident(a), Self::Resident(b)) => core::ptr::eq(a.live.owner, b.live.owner),
            (Self::Activated(a), Self::Activated(b)) => core::ptr::eq(*a, *b),
            _ => false,
        }
    }

    #[inline]
    fn resolve_resident_word(
        &self,
        node: &mut ExactNode<'a>,
    ) -> Result<Option<ExecutionWord>, PersistentMapRejection> {
        let Self::Resident(source) = self else {
            return Ok(None);
        };
        match *node {
            ExactNode::ResidentWord(word) => Ok(Some(word)),
            ExactNode::Field(
                ExactObject::Live(SocketMessageObject::Live(LiveSemanticObject::Resident(object))),
                index,
            ) => {
                let word = source.live.resident_field_word(object, index)?;
                *node = ExactNode::ResidentWord(word);
                Ok(Some(word))
            }
            _ => Ok(None),
        }
    }
}

#[inline]
fn is_validated_same_source_immediate(word: ExecutionWord) -> Result<bool, PersistentMapRejection> {
    match word
        .decode()
        .map_err(|_| PersistentMapRejection::InvalidFragmentWord)?
    {
        DecodedExecutionWord::Small(_)
        | DecodedExecutionWord::LocalPid { .. }
        | DecodedExecutionWord::Nil
        | DecodedExecutionWord::EmptyTuple => Ok(true),
        DecodedExecutionWord::Atom(index) => {
            if crate::atom_registry::resolve(index).is_none() {
                return Err(PersistentMapRejection::UnknownCanonicalAtom { index });
            }
            Ok(true)
        }
        DecodedExecutionWord::Direct(_) | DecodedExecutionWord::External(_) => Ok(false),
        DecodedExecutionWord::NonValue => Err(PersistentMapRejection::InvalidFragmentWord),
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

    fn map_hash_node(
        &self,
        object: Self::Object,
    ) -> Result<
        Option<crate::otp_hamt::OtpHamtHashNode<'_, PersistentRoot, PersistentRoot>>,
        PersistentMapRejection,
    > {
        match object {
            ExactObject::Persistent(SocketPersistentObject::Map(store), _) => {
                Ok(store.semantic_hash_root_node())
            }
            ExactObject::Persistent(_, _) => Ok(None),
            ExactObject::Live(object) => {
                let Self::Resident(source) = self else {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                };
                source.map_hash_node(object)
            }
            ExactObject::Activated(object) => {
                let Self::Activated(source) = self else {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                };
                source.map_hash_node(object)
            }
        }
    }

    fn map_hash_entry_at(
        &self,
        map: Self::Object,
        path: OtpMapHashPath,
        index: usize,
        role: OtpHashEntryRole,
    ) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        Ok(match map {
            ExactObject::Persistent(SocketPersistentObject::Map(store), plan) => {
                let root = store
                    .semantic_hash_root_node()
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?;
                let node = path.resolve(root)?;
                let Some(crate::otp_hamt::OtpHamtHashChild::Entry(entry)) = node.child(index)
                else {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                };
                let root = match role {
                    OtpHashEntryRole::Key => entry.key(),
                    OtpHashEntryRole::Value => entry.value(),
                };
                match socket_persistent_root_value(root)? {
                    SemanticValue::Scalar(scalar) => SemanticValue::Scalar(scalar),
                    SemanticValue::Object(object) => {
                        SemanticValue::Object(ExactObject::Persistent(object, plan))
                    }
                }
            }
            ExactObject::Persistent(_, _) => {
                return Err(PersistentMapRejection::InvalidFragmentProjection);
            }
            ExactObject::Live(object) => {
                let Self::Resident(source) = self else {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                };
                match source.map_hash_entry_at(object, path, index, role)? {
                    SemanticValue::Scalar(scalar) => SemanticValue::Scalar(scalar),
                    SemanticValue::Object(object) => {
                        SemanticValue::Object(ExactObject::Live(object))
                    }
                }
            }
            ExactObject::Activated(object) => {
                let Self::Activated(source) = self else {
                    return Err(PersistentMapRejection::InvalidFragmentProjection);
                };
                match source.map_hash_entry_at(object, path, index, role)? {
                    SemanticValue::Scalar(scalar) => SemanticValue::Scalar(scalar),
                    SemanticValue::Object(object) => {
                        SemanticValue::Object(ExactObject::Activated(object))
                    }
                }
            }
        })
    }

    fn resident_map_hash_node(
        &self,
        object: Self::Object,
    ) -> Result<Option<ResidentMapHashNode<Self::Object>>, PersistentMapRejection> {
        let ExactObject::Live(object) = object else {
            return Ok(None);
        };
        let Self::Resident(source) = self else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        Ok(source
            .resident_map_hash_node(object)?
            .map(|node| node.map_object(ExactObject::Live)))
    }

    fn resident_map_hash_child<'borrow>(
        &'borrow self,
        node: ResidentMapHashNode<Self::Object>,
        index: usize,
    ) -> Result<ResidentMapHashChild<'borrow, Self::Object>, PersistentMapRejection> {
        let ExactObject::Live(object) = node.object() else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        let Self::Resident(source) = self else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        match source.resident_map_hash_child(node.map_object(|_| object), index)? {
            ResidentMapHashChild::Node(child) => Ok(ResidentMapHashChild::Node(
                child.map_object(ExactObject::Live),
            )),
            ResidentMapHashChild::Entry { key, value } => {
                let wrap = |value| match value {
                    SemanticValue::Scalar(scalar) => SemanticValue::Scalar(scalar),
                    SemanticValue::Object(object) => {
                        SemanticValue::Object(ExactObject::Live(object))
                    }
                };
                Ok(ResidentMapHashChild::Entry {
                    key: wrap(key),
                    value: wrap(value),
                })
            }
        }
    }

    fn object_field_magic_resource(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<Option<SemanticResourceIdentity<'_>>, PersistentMapRejection> {
        let ExactObject::Live(object) = object else {
            return Ok(None);
        };
        let Self::Resident(source) = self else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        source.object_field_magic_resource(object, index)
    }
}

pub(super) fn encode_order(
    left: &ExactSource<'_>,
    right: &ExactSource<'_>,
) -> Result<Ordering, PersistentMapRejection> {
    term_order::order(left, right, term_order::OrderMode::Total)
}

#[derive(Clone, Copy)]
enum ExactMap<'a> {
    Indexed(ExactObject<'a>, usize),
    WideFlat(FlatMapView<'a>),
    DirectHamt {
        source: &'a LiveRegionSemanticSource<'a>,
        root: DirectHamtNodeRef,
        pair_count: usize,
    },
    Store(&'a PersistentMapStore, &'a PersistentSemanticPlan),
}

impl<'a> ExactMap<'a> {
    fn is_indexed(self) -> bool {
        matches!(self, Self::Indexed(..) | Self::WideFlat(..))
    }

    fn indexed_entries(self) -> Result<IndexedEntries<'a>, PersistentMapRejection> {
        match self {
            Self::Indexed(object, count) => Ok(IndexedEntries {
                source: IndexedSource::Object(object),
                count,
                next: 0,
                atom_order: Vec::new(),
                atom_start: 0,
            }),
            Self::WideFlat(flat) => {
                #[cfg(test)]
                WIDE_FLAT_PREPARATIONS.with(|count| count.set(count.get() + 1));
                // Only the atom run differs between canonical-at-build order
                // and semantic order. Retain its permutation for this map,
                // rather than sorting again for each projected field.
                let mut atom_order = Vec::new();
                for pair in 0..flat.pair_count() {
                    let word = flat.loader_field_word(pair)?;
                    if let DecodedExecutionWord::Atom(index) = word
                        .decode()
                        .map_err(|_| PersistentMapRejection::InvalidFragmentWord)?
                    {
                        let entry = crate::atom_registry::resolve(index)
                            .ok_or(PersistentMapRejection::UnknownCanonicalAtom { index })?;
                        push(&mut atom_order, (pair, entry))?;
                    }
                }
                let atom_start = atom_order.first().map_or(0, |(pair, _)| *pair);
                atom_order.sort_unstable_by(|left, right| left.1.name().cmp(right.1.name()));
                Ok(IndexedEntries {
                    source: IndexedSource::Flat(flat),
                    count: flat.pair_count(),
                    next: 0,
                    atom_start,
                    atom_order,
                })
            }
            _ => Err(PersistentMapRejection::InvalidFragmentProjection),
        }
    }

    fn entries(self) -> Result<ExactEntries<'a>, PersistentMapRejection> {
        Ok(match self {
            Self::Indexed(..) | Self::WideFlat(..) => {
                ExactEntries::Indexed(self.indexed_entries()?)
            }
            Self::Store(store, plan) => ExactEntries::Store {
                entries: store.borrowed_entries(),
                plan,
            },
            Self::DirectHamt {
                source,
                root,
                pair_count,
            } => ExactEntries::DirectHamt {
                source,
                root,
                cursor: DirectHamtPairCursor::new(pair_count),
            },
        })
    }

    fn candidates(self, hash: MapKeyHash64) -> Result<ExactCandidates<'a>, PersistentMapRejection> {
        Ok(match self {
            Self::Store(store, plan) => ExactCandidates::Store {
                base: store.borrowed_candidates(hash)?,
                plan,
                next: 0,
            },
            Self::DirectHamt { source, root, .. } => ExactCandidates::DirectHamt {
                source,
                route: direct_hamt_point_route_from_node(&source.source, root, hash)
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?,
                next: 0,
            },
            Self::Indexed(..) | Self::WideFlat(..) => {
                return Err(PersistentMapRejection::InvalidFragmentProjection);
            }
        })
    }
}

type ExactEntry<'a> = (ExactNode<'a>, ExactNode<'a>, Option<MapKeyHash64>);

#[derive(Clone, Copy)]
enum IndexedSource<'a> {
    Object(ExactObject<'a>),
    Flat(FlatMapView<'a>),
}

struct IndexedEntries<'a> {
    source: IndexedSource<'a>,
    count: usize,
    next: usize,
    atom_order: Vec<(usize, &'static crate::atom_registry::AtomEntry)>,
    atom_start: usize,
}

impl<'a> IndexedEntries<'a> {
    fn next(&mut self) -> Result<Option<ExactEntry<'a>>, PersistentMapRejection> {
        if self.next == self.count {
            return Ok(None);
        }
        let pair = self.next;
        self.next += 1;
        if let IndexedSource::Flat(flat) = self.source {
            let physical =
                if pair >= self.atom_start && pair - self.atom_start < self.atom_order.len() {
                    self.atom_order[pair - self.atom_start].0
                } else {
                    pair
                };
            return Ok(Some((
                ExactNode::ResidentWord(flat.loader_field_word(physical)?),
                ExactNode::ResidentWord(flat.loader_field_word(physical + self.count)?),
                None,
            )));
        }
        let IndexedSource::Object(object) = self.source else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        Ok(Some((
            ExactNode::Field(object, pair),
            ExactNode::Field(object, pair + self.count),
            None,
        )))
    }
}

// The fixed HAMT cursor contains its bounded route stack. This enum is used
// only by actual map traversals, separately from ordinary remainder frames.
// Keeping the cursor inline avoids an allocation for each visited map.
#[allow(
    clippy::large_enum_variant,
    reason = "the direct HAMT route uses fixed inline storage to avoid per-map allocations"
)]
enum ExactEntries<'a> {
    Indexed(IndexedEntries<'a>),
    DirectHamt {
        source: &'a LiveRegionSemanticSource<'a>,
        root: DirectHamtNodeRef,
        cursor: DirectHamtPairCursor,
    },
    Store {
        entries: OtpHamtIter<'a, PersistentRoot, PersistentRoot>,
        plan: &'a PersistentSemanticPlan,
    },
}

impl<'a> ExactEntries<'a> {
    fn next(&mut self) -> Result<Option<ExactEntry<'a>>, PersistentMapRejection> {
        match self {
            Self::Indexed(entries) => entries.next(),
            Self::DirectHamt {
                source,
                root,
                cursor,
            } => cursor
                .next_pair(&source.source, *root)
                .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)
                .map(|pair| {
                    pair.map(|[key, value]| {
                        (
                            ExactNode::ResidentWord(key),
                            ExactNode::ResidentWord(value),
                            None,
                        )
                    })
                }),
            Self::Store { entries, plan } => Ok(entries.next().map(|entry| {
                (
                    ExactNode::Persistent(entry.key(), plan),
                    ExactNode::Persistent(entry.value(), plan),
                    Some(entry.hash()),
                )
            })),
        }
    }
}

#[allow(
    clippy::large_enum_variant,
    reason = "direct HAMT candidates retain their fixed-depth route without a lookup allocation"
)]
enum ExactCandidates<'a> {
    Store {
        base: OtpHamtBorrowedCandidates<'a, PersistentRoot, PersistentRoot>,
        plan: &'a PersistentSemanticPlan,
        next: usize,
    },
    DirectHamt {
        source: &'a LiveRegionSemanticSource<'a>,
        route: DirectHamtPointRoute,
        next: usize,
    },
}

impl<'a> ExactCandidates<'a> {
    fn next(&mut self) -> Result<Option<(ExactNode<'a>, ExactNode<'a>)>, PersistentMapRejection> {
        match self {
            Self::DirectHamt {
                source,
                route,
                next,
            } => {
                let index = *next;
                if index >= route.candidate_count() {
                    return Ok(None);
                }
                *next += 1;
                let key = route
                    .candidate_key(&source.source, index)
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                let value = route
                    .candidate_value(&source.source, index)
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                Ok(Some((
                    ExactNode::ResidentWord(key),
                    ExactNode::ResidentWord(value),
                )))
            }
            Self::Store { base, plan, next } => {
                let index = *next;
                *next += 1;
                Ok(base.get(index).map(|entry| {
                    (
                        ExactNode::Persistent(entry.key(), plan),
                        ExactNode::Persistent(entry.value(), plan),
                    )
                }))
            }
        }
    }
}

#[cfg(test)]
thread_local! {
    static REFUSE_STACK_RESERVATION: Cell<bool> = const { Cell::new(false) };
    static WIDE_FLAT_PREPARATIONS: Cell<usize> = const { Cell::new(0) };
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

/// The equality dependency hashes the source-qualified candidate with the
/// same OTP event stream that supplied its stored route.
#[expect(
    clippy::mutable_key_type,
    reason = "visited keys use immutable source coordinates, not retained Arc state"
)]
fn key_hash<'a>(
    source: &'a ExactSource<'a>,
    root: ExactNode<'a>,
) -> Result<u64, PersistentMapRejection> {
    let root = source.value(root)?;
    // A selected persistent child still carries its original Fragment owner.
    // Its raw physical map shape may predate the canonical route threshold;
    // prepare that one key under the same semantic workspace as Store queries.
    let fragment = match &root {
        SemanticValue::Object(ExactObject::Persistent(
            SocketPersistentObject::Fragment { root, resolved },
            _,
        ))
        | SemanticValue::Object(ExactObject::Live(SocketMessageObject::Persistent(
            SocketPersistentObject::Fragment { root, resolved },
        ))) => Some((*root, *resolved)),
        _ => None,
    };
    if let Some((root, resolved)) = fragment {
        return hash_persistent_fragment_object(root, resolved);
    }
    let mut tasks = Vec::new();
    let mut visited = HashMap::new();
    let (hash, _) =
        otp_internal_hash_with_workspace(source, root, &mut tasks, &mut visited, true, None)?;
    Ok(hash)
}

enum EqualityFrame<'a> {
    Fields {
        left: ExactObject<'a>,
        right: ExactObject<'a>,
        next: usize,
        count: usize,
        relation: SemanticEquality,
    },
    Map,
    Candidates,
}

struct EqualityCandidateFrame<'a> {
    key: ExactNode<'a>,
    value: ExactNode<'a>,
    from_left: bool,
    relation: SemanticEquality,
    candidates: ExactCandidates<'a>,
    candidate_value: ExactNode<'a>,
}

struct EqualityMapFrame<'a> {
    entries: ExactEntries<'a>,
    target: ExactMap<'a>,
    indexed_target: Option<IndexedEntries<'a>>,
    values: Option<(ExactNode<'a>, ExactNode<'a>)>,
    from_left: bool,
    relation: SemanticEquality,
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
    let same_source = left.same_source(right);
    let mut stack: Vec<EqualityFrame<'a>> = Vec::new();
    // Each Map marker owns the top iterator. Nested maps push and retire
    // their own iterators before the containing marker resumes.
    let mut maps: Vec<EqualityMapFrame<'a>> = Vec::new();
    let mut candidate_frames = Vec::new();
    let mut next = Some((ExactNode::Root, ExactNode::Root, relation));
    let mut equal = true;
    loop {
        if let Some((mut left_node, mut right_node, relation)) = next.take() {
            #[cfg(feature = "test-observability")]
            crate::storage_access_observation::note_exact_pair();
            if same_source
                && let Some(left_word) = left.resolve_resident_word(&mut left_node)?
                && let Some(right_word) = right.resolve_resident_word(&mut right_node)?
                && left_word == right_word
                && is_validated_same_source_immediate(left_word)?
            {
                equal = true;
            } else {
                equal = match (left.value(left_node)?, right.value(right_node)?) {
                    (SemanticValue::Scalar(a), SemanticValue::Scalar(b)) => {
                        scalar_equal_with(&a, &b, relation)
                    }
                    (SemanticValue::Object(a), SemanticValue::Object(b)) => {
                        if same_source && a == b {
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
                                        let (source, target, from_left) =
                                            if b_map.is_indexed() && !a_map.is_indexed() {
                                                (b_map, a_map, false)
                                            } else {
                                                (a_map, b_map, true)
                                            };
                                        let indexed_target = if target.is_indexed() {
                                            Some(target.indexed_entries()?)
                                        } else {
                                            None
                                        };
                                        push(
                                            &mut maps,
                                            EqualityMapFrame {
                                                entries: source.entries()?,
                                                target,
                                                indexed_target,
                                                values: None,
                                                from_left,
                                                relation,
                                            },
                                        )?;
                                        push(&mut stack, EqualityFrame::Map)?;
                                    }
                                    _ if count == 0 => {}
                                    _ => {
                                        if count > 1 {
                                            push(
                                                &mut stack,
                                                EqualityFrame::Fields {
                                                    left: a,
                                                    right: b,
                                                    next: 1,
                                                    count,
                                                    relation,
                                                },
                                            )?;
                                        }
                                        next = Some((
                                            ExactNode::Field(a, 0),
                                            ExactNode::Field(b, 0),
                                            relation,
                                        ));
                                    }
                                }
                                true
                            }
                        }
                    }
                    (
                        SemanticValue::Scalar(SemanticScalar::EmptyTuple),
                        SemanticValue::Object(object),
                    ) => matches!(
                        right.object_header(object)?,
                        SemanticObjectHeader::Tuple { arity: 0 }
                    ),
                    (
                        SemanticValue::Object(object),
                        SemanticValue::Scalar(SemanticScalar::EmptyTuple),
                    ) => matches!(
                        left.object_header(object)?,
                        SemanticObjectHeader::Tuple { arity: 0 }
                    ),
                    _ => false,
                };
            }
        }
        if next.is_some() {
            continue;
        }
        loop {
            if let Some(EqualityFrame::Fields {
                left,
                right,
                next: index,
                count,
                relation,
            }) = stack.last_mut()
            {
                let left_obj = *left;
                let right_obj = *right;
                let current_index = *index;
                let field_count = *count;
                let field_relation = *relation;
                if !equal || current_index == field_count {
                    stack.pop();
                    continue;
                }
                if current_index + 1 < field_count {
                    *index = current_index + 1;
                } else {
                    stack.pop();
                }
                next = Some((
                    ExactNode::Field(left_obj, current_index),
                    ExactNode::Field(right_obj, current_index),
                    field_relation,
                ));
                break;
            }
            let Some(frame) = stack.pop() else {
                return Ok(equal);
            };
            match frame {
                EqualityFrame::Fields { .. } => unreachable!("handled by last_mut fast path"),
                EqualityFrame::Map => {
                    let mut map = maps.pop().expect("the map marker retains its iterator");
                    if !equal {
                        continue;
                    }
                    let relation = map.relation;
                    if let Some((left, right)) = map.values.take() {
                        push(&mut maps, map)?;
                        push(&mut stack, EqualityFrame::Map)?;
                        next = Some((left, right, relation));
                        break;
                    }
                    let Some((key, value, hash)) = map.entries.next()? else {
                        continue;
                    };
                    let from_left = map.from_left;
                    if let Some(target) = &mut map.indexed_target {
                        let Some((candidate_key, candidate_value, _)) = target.next()? else {
                            return Err(PersistentMapRejection::InvalidFragmentProjection);
                        };
                        map.values = Some(orient(from_left, value, candidate_value));
                        push(&mut maps, map)?;
                        push(&mut stack, EqualityFrame::Map)?;
                        let (left, right) = orient(from_left, key, candidate_key);
                        next = Some((left, right, SemanticEquality::Exact));
                        break;
                    }
                    let source = if from_left { left } else { right };
                    let hash = match hash {
                        Some(hash) => hash,
                        None => MapKeyHash64::from_raw(key_hash(source, key)?),
                    };
                    let mut candidates = map.target.candidates(hash)?;
                    let Some((candidate_key, candidate_value)) = candidates.next()? else {
                        equal = false;
                        continue;
                    };
                    push(&mut maps, map)?;
                    push(&mut stack, EqualityFrame::Map)?;
                    push(
                        &mut candidate_frames,
                        EqualityCandidateFrame {
                            key,
                            value,
                            from_left,
                            candidates,
                            candidate_value,
                            relation,
                        },
                    )?;
                    push(&mut stack, EqualityFrame::Candidates)?;
                    let (left, right) = orient(from_left, key, candidate_key);
                    next = Some((left, right, SemanticEquality::Exact));
                    break;
                }
                EqualityFrame::Candidates => {
                    let EqualityCandidateFrame {
                        key,
                        value,
                        from_left,
                        mut candidates,
                        candidate_value,
                        relation,
                    } = candidate_frames
                        .pop()
                        .expect("the candidate marker retains its route");
                    if equal {
                        let (left, right) = orient(from_left, value, candidate_value);
                        next = Some((left, right, relation));
                        break;
                    }
                    if let Some((candidate_key, candidate_value)) = candidates.next()? {
                        push(
                            &mut candidate_frames,
                            EqualityCandidateFrame {
                                key,
                                value,
                                from_left,
                                candidates,
                                candidate_value,
                                relation,
                            },
                        )?;
                        push(&mut stack, EqualityFrame::Candidates)?;
                        let (left, right) = orient(from_left, key, candidate_key);
                        next = Some((left, right, SemanticEquality::Exact));
                        break;
                    }
                }
            }
        }
    }
}

// Checked views into one immutable direct buffer. Cold and map subtrees
// continue through the existing semantic comparator under this same loan.
enum DirectEqualityValue<'a> {
    Cons(&'a [ObjectStorageWord]),
    Tuple(&'a [ObjectStorageWord]),
    BigInt(DirectBigIntView<'a>),
    Float(u64),
    Reference(LocalRefPayload),
    Binary {
        bit_len: u64,
        words: &'a [ObjectStorageWord],
    },
    LeasedBinaryBytes(&'a [u8]),
}

#[inline]
fn inline_binary_words_equal_bytes(
    bit_len: u64,
    words: &[ObjectStorageWord],
    bytes: &[u8],
) -> bool {
    if !bit_len.is_multiple_of(8) || bit_len / 8 != bytes.len() as u64 {
        return false;
    }
    for (idx, chunk) in bytes.chunks(8).enumerate() {
        let Some(word) = words.get(idx) else {
            return false;
        };
        let be = word.raw().to_be_bytes();
        if be[..chunk.len()] != *chunk {
            return false;
        }
    }
    true
}

#[inline(always)]
pub(super) fn compare_same_source_immediates(
    left: ExecutionWord,
    right: ExecutionWord,
) -> Result<Option<bool>, PersistentMapRejection> {
    if left == right {
        return match left
            .decode()
            .map_err(|_| PersistentMapRejection::InvalidFragmentWord)?
        {
            DecodedExecutionWord::Small(_)
            | DecodedExecutionWord::LocalPid { .. }
            | DecodedExecutionWord::Nil
            | DecodedExecutionWord::EmptyTuple => Ok(Some(true)),
            DecodedExecutionWord::Atom(index) => {
                if crate::atom_registry::resolve(index).is_none() {
                    return Err(PersistentMapRejection::UnknownCanonicalAtom { index });
                }
                Ok(Some(true))
            }
            DecodedExecutionWord::Direct(_) | DecodedExecutionWord::External(_) => Ok(None),
            DecodedExecutionWord::NonValue => Err(PersistentMapRejection::InvalidFragmentWord),
        };
    }
    let left_imm = is_validated_same_source_immediate(left)?;
    let right_imm = is_validated_same_source_immediate(right)?;
    if left_imm && right_imm {
        Ok(Some(false))
    } else {
        Ok(None)
    }
}

#[inline(always)]
fn direct_equality_value<'a>(
    source: &'a LiveB5Source<'a>,
    word: ExecutionWord,
) -> Result<Option<DirectEqualityValue<'a>>, PersistentMapRejection> {
    let bad = || PersistentMapRejection::InvalidFragmentProjection;
    let DecodedExecutionWord::Direct(reference) = word
        .decode()
        .map_err(|_| PersistentMapRejection::InvalidFragmentWord)?
    else {
        return Ok(None);
    };
    let (space, start, kind) =
        qualified_direct_coord(source.core, reference, RelocationWordLocation::Root(0))
            .map_err(|_| bad())?;
    let direct = source.core.direct(space);
    let live_words = owner_read::direct_live_words(source.core, space).ok_or_else(bad)?;
    if kind == DirectKind::Cons {
        let end = start
            .checked_add(2)
            .filter(|&end| end <= live_words.len())
            .ok_or_else(bad)?;
        direct
            .validate_interior_range(space, start + 1, end)
            .map_err(|_| bad())?;
        return Ok(Some(DirectEqualityValue::Cons(
            live_words.get(start..end).ok_or_else(bad)?,
        )));
    }
    let header = match live_words
        .get(start)
        .copied()
        .ok_or_else(bad)?
        .decode_control()
        .map_err(|_| bad())?
    {
        ObjectStorageControl::Header(header) => header,
        _ => return Err(bad()),
    };
    if header.kind() == ObjectKind::Tuple {
        let end = usize::try_from(
            header
                .checked_end_word(start as u64, live_words.len() as u64)
                .map_err(|_| bad())?,
        )
        .map_err(|_| bad())?;
        direct
            .validate_interior_range(space, start + 1, end)
            .map_err(|_| bad())?;
        return Ok(Some(DirectEqualityValue::Tuple(
            live_words.get(start + 1..end).ok_or_else(bad)?,
        )));
    }
    direct_other_equality_value(source, direct, space, start, header)
}

#[cold]
#[inline(never)]
fn direct_other_equality_value<'a>(
    source: &'a LiveB5Source<'a>,
    direct: &'a super::physical::DirectBuffer,
    space: DirectSpace,
    start: usize,
    header: crate::execution_word::ObjectHeader,
) -> Result<Option<DirectEqualityValue<'a>>, PersistentMapRejection> {
    let bad = || PersistentMapRejection::InvalidFragmentProjection;
    Ok(Some(match header.kind() {
        ObjectKind::BigInt => DirectEqualityValue::BigInt(
            source
                .direct_bigint_view(space, start, header)
                .map_err(|_| bad())?,
        ),
        ObjectKind::Float => DirectEqualityValue::Float(
            source
                .direct_float_bits(space, start, header)
                .map_err(|_| bad())?,
        ),
        ObjectKind::Ref => DirectEqualityValue::Reference(
            source
                .direct_ref_payload(space, start, header)
                .map_err(|_| bad())?,
        ),
        ObjectKind::Binary | ObjectKind::BitBinary => {
            let (window, descriptor) = source
                .validate_binary_window_with_lease(space, start, header)
                .map_err(|_| bad())?;
            if let (Some(bit_start), Some(descriptor)) = (window.bit_start, descriptor) {
                if !window.bit_len.is_multiple_of(8) || !bit_start.is_multiple_of(8) {
                    return Ok(None);
                }
                let byte_start = usize::try_from(bit_start / 8).map_err(|_| bad())?;
                let byte_len = usize::try_from(window.bit_len / 8).map_err(|_| bad())?;
                let byte_end = byte_start.checked_add(byte_len).ok_or_else(bad)?;
                let bytes = descriptor
                    .owner()
                    .accessible_bytes()
                    .get(byte_start..byte_end)
                    .ok_or_else(bad)?;
                DirectEqualityValue::LeasedBinaryBytes(bytes)
            } else {
                let data_words = usize::try_from(window.bit_len.div_ceil(64)).map_err(|_| bad())?;
                let end = start
                    .checked_add(3)
                    .and_then(|s| s.checked_add(data_words))
                    .ok_or_else(bad)?;
                DirectEqualityValue::Binary {
                    bit_len: window.bit_len,
                    words: direct.words.get(start + 3..end).ok_or_else(bad)?,
                }
            }
        }
        _ => return Ok(None),
    }))
}

fn equal_resident_pair<'a>(
    owner: &'a RegionSetOwner,
    source: &'a LiveB5Source<'a>,
    left: ExecutionWord,
    right: ExecutionWord,
) -> Result<bool, PersistentMapRejection> {
    let left_source = SocketMessageSource {
        live: LiveRegionSemanticSource::from_open_source(owner, source, left)?,
    };
    let right_source = SocketMessageSource {
        live: LiveRegionSemanticSource::from_open_source(owner, source, right)?,
    };
    equal(
        &ExactSource::Resident(&left_source),
        &ExactSource::Resident(&right_source),
        SemanticEquality::Exact,
    )
}

fn equal_resident_pair_bounded<'a>(
    owner: &'a RegionSetOwner,
    source: &'a LiveB5Source<'a>,
    left: ExecutionWord,
    right: ExecutionWord,
    work: &mut crate::execution_word::persistent_map_store::InlineWork,
) -> Result<Option<bool>, PersistentMapRejection> {
    use crate::execution_word::persistent_map_store::ExactMapKeySemanticSource;
    let left_source = SocketMessageSource {
        live: LiveRegionSemanticSource::from_open_source(owner, source, left)?,
    };
    let right_source = SocketMessageSource {
        live: LiveRegionSemanticSource::from_open_source(owner, source, right)?,
    };
    let left_root = left_source.root_value()?;
    let right_root = right_source.root_value()?;
    crate::execution_word::persistent_map_store::semantic_values_equal_bounded(
        &left_source,
        left_root,
        &right_source,
        right_root,
        SemanticEquality::Exact,
        work,
    )
}

pub(super) fn equal_resident_direct<'a>(
    owner: &'a RegionSetOwner,
    source: &'a LiveB5Source<'a>,
    left: ExecutionWord,
    right: ExecutionWord,
) -> Result<bool, PersistentMapRejection> {
    Ok(equal_resident_direct_inner(owner, source, left, right, None)?.expect("unbounded"))
}

pub(super) fn equal_resident_direct_bounded<'a>(
    owner: &'a RegionSetOwner,
    source: &'a LiveB5Source<'a>,
    left: ExecutionWord,
    right: ExecutionWord,
    work: &mut crate::execution_word::persistent_map_store::InlineWork,
) -> Result<Option<bool>, PersistentMapRejection> {
    equal_resident_direct_inner(owner, source, left, right, Some(work))
}

fn equal_resident_direct_inner<'a>(
    owner: &'a RegionSetOwner,
    source: &'a LiveB5Source<'a>,
    mut left: ExecutionWord,
    mut right: ExecutionWord,
    mut work: Option<&mut crate::execution_word::persistent_map_store::InlineWork>,
) -> Result<Option<bool>, PersistentMapRejection> {
    #[cfg(feature = "test-observability")]
    crate::storage_access_observation::note_exact_comparison();
    source
        .ensure_domain_live()
        .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
    // A frame borrows the remaining fields, so even wide tuples need only one
    // continuation. Decode each field when reached, preserving rejection order.
    let mut fields = smallvec::SmallVec::<[(&[ObjectStorageWord], &[ObjectStorageWord]); 8]>::new();
    'outer: loop {
        if let Some(work) = work.as_deref_mut()
            && !work.charge(1)
        {
            return Ok(None);
        }
        #[cfg(feature = "test-observability")]
        crate::storage_access_observation::note_exact_pair();
        let mut children = None;
        let same = if let Some(eq) = compare_same_source_immediates(left, right)? {
            eq
        } else {
            match (
                direct_equality_value(source, left)?,
                direct_equality_value(source, right)?,
            ) {
                (Some(DirectEqualityValue::Cons(a)), Some(DirectEqualityValue::Cons(b)))
                | (Some(DirectEqualityValue::Tuple(a)), Some(DirectEqualityValue::Tuple(b))) => {
                    if a.len() != b.len() {
                        return Ok(Some(false));
                    }
                    if let Some(work) = work.as_deref_mut()
                        && !work.charge(a.len())
                    {
                        return Ok(None);
                    }
                    if left != right && !a.is_empty() {
                        children = Some((a, b));
                    }
                    true
                }
                (Some(DirectEqualityValue::BigInt(a)), Some(DirectEqualityValue::BigInt(b))) => {
                    a == b
                }
                (Some(DirectEqualityValue::Float(a)), Some(DirectEqualityValue::Float(b))) => {
                    a == b
                }
                (
                    Some(DirectEqualityValue::Reference(a)),
                    Some(DirectEqualityValue::Reference(b)),
                ) => {
                    crate::execution_word::persistent_map_store::compare_reference_words(
                        a.ids(),
                        b.ids(),
                    ) == Ordering::Equal
                }
                (
                    Some(DirectEqualityValue::Binary {
                        bit_len: a_bits,
                        words: a,
                    }),
                    Some(DirectEqualityValue::Binary {
                        bit_len: b_bits,
                        words: b,
                    }),
                ) => {
                    if let Some(work) = work.as_deref_mut()
                        && !work.charge(usize::try_from(a_bits / 512).unwrap_or(usize::MAX))
                    {
                        return Ok(None);
                    }
                    a_bits == b_bits
                        && a.iter()
                            .map(|word| word.raw())
                            .eq(b.iter().map(|word| word.raw()))
                }
                (
                    Some(DirectEqualityValue::LeasedBinaryBytes(a)),
                    Some(DirectEqualityValue::LeasedBinaryBytes(b)),
                ) => {
                    if let Some(work) = work.as_deref_mut()
                        && !work.charge(a.len() / 64)
                    {
                        return Ok(None);
                    }
                    a == b
                }
                (
                    Some(DirectEqualityValue::Binary { bit_len, words }),
                    Some(DirectEqualityValue::LeasedBinaryBytes(bytes)),
                )
                | (
                    Some(DirectEqualityValue::LeasedBinaryBytes(bytes)),
                    Some(DirectEqualityValue::Binary { bit_len, words }),
                ) => {
                    if let Some(work) = work.as_deref_mut()
                        && !work.charge(bytes.len() / 64)
                    {
                        return Ok(None);
                    }
                    inline_binary_words_equal_bytes(bit_len, words, bytes)
                }
                (Some(_), Some(_)) => false,
                _ => match work.as_deref_mut() {
                    Some(work) => {
                        match equal_resident_pair_bounded(owner, source, left, right, work)? {
                            Some(eq) => eq,
                            None => return Ok(None),
                        }
                    }
                    None => equal_resident_pair(owner, source, left, right)?,
                },
            }
        };
        if !same {
            return Ok(Some(false));
        }
        let mut active = match children {
            Some(pair) => pair,
            None => match fields.pop() {
                Some(pair) => pair,
                None => return Ok(Some(true)),
            },
        };
        loop {
            let (a, b) = active;
            let mut idx = 0;
            while idx < a.len() {
                if let Some(work) = work.as_deref_mut()
                    && !work.charge(1)
                {
                    return Ok(None);
                }
                let la = a[idx]
                    .decode_execution()
                    .map_err(|_| PersistentMapRejection::InvalidFragmentWord)?;
                let rb = b[idx]
                    .decode_execution()
                    .map_err(|_| PersistentMapRejection::InvalidFragmentWord)?;
                if let Some(eq) = compare_same_source_immediates(la, rb)? {
                    #[cfg(feature = "test-observability")]
                    crate::storage_access_observation::note_exact_pair();
                    if !eq {
                        return Ok(Some(false));
                    }
                    idx += 1;
                    continue;
                }
                if idx + 1 < a.len() {
                    #[cfg(test)]
                    if fields.len() == fields.capacity() && REFUSE_STACK_RESERVATION.with(Cell::get)
                    {
                        return Err(PersistentMapRejection::Storage {
                            stage: "direct exact equality continuations",
                        });
                    }
                    fields
                        .try_reserve(1)
                        .map_err(|_| PersistentMapRejection::Storage {
                            stage: "direct exact equality continuations",
                        })?;
                    fields.push((&a[idx + 1..], &b[idx + 1..]));
                }
                left = la;
                right = rb;
                continue 'outer;
            }
            match fields.pop() {
                Some(pair) => active = pair,
                None => return Ok(Some(true)),
            }
        }
    }
}

enum DirectSlicePairOutcome<'a> {
    Equal,
    NotEqual,
    Slices(&'a [ObjectStorageWord], &'a [ObjectStorageWord]),
}

#[inline(always)]
fn validate_root_in_qualified_core(
    core: &RegionSetCore,
    word: ExecutionWord,
) -> Result<Option<(DirectSpace, usize, DirectKind)>, RegionSetTermRefRejection> {
    if word.is_valid_public_non_atom_immediate() || word.try_atom_index().is_some() {
        return Ok(None);
    }
    if let Some(reference) = word.try_direct_reference() {
        let coord = qualified_direct_coord(core, reference, RelocationWordLocation::Root(0))
            .map_err(map_root_storage_rejection)
            .map_err(RegionSetTermRefRejection::Root)?;
        return Ok(Some(coord));
    }
    validate_non_direct_root_in_core_cold(core, word).map(|()| None)
}

#[cold]
#[inline(never)]
fn validate_non_direct_root_in_core_cold(
    core: &RegionSetCore,
    word: ExecutionWord,
) -> Result<(), RegionSetTermRefRejection> {
    let decoded = word.decode().map_err(|error| {
        RegionSetTermRefRejection::Root(RegionRootValidationRejection::Word(error))
    })?;
    match decoded {
        DecodedExecutionWord::NonValue => Err(RegionSetTermRefRejection::NonValue),
        DecodedExecutionWord::External(reference) => LiveB5Source::from_qualified_core(core)
            .validate_external(reference, RelocationWordLocation::Root(0))
            .map_err(map_root_storage_rejection)
            .map_err(RegionSetTermRefRejection::Root),
        DecodedExecutionWord::Small(_)
        | DecodedExecutionWord::LocalPid { .. }
        | DecodedExecutionWord::Atom(_)
        | DecodedExecutionWord::EmptyTuple
        | DecodedExecutionWord::Nil => Ok(()),
        DecodedExecutionWord::Direct(reference) => {
            qualified_direct_coord(core, reference, RelocationWordLocation::Root(0))
                .map(|_| ())
                .map_err(map_root_storage_rejection)
                .map_err(RegionSetTermRefRejection::Root)
        }
    }
}

#[inline(always)]
fn extract_cons_or_tuple_slice(
    core: &RegionSetCore,
    space: DirectSpace,
    start: usize,
    kind: DirectKind,
) -> Result<Option<&[ObjectStorageWord]>, PersistentMapRejection> {
    let bad = || PersistentMapRejection::InvalidFragmentProjection;
    let direct = core.direct(space);
    let live_words = owner_read::direct_live_words(core, space).ok_or_else(bad)?;
    if kind == DirectKind::Cons {
        let end = start
            .checked_add(2)
            .filter(|&end| end <= live_words.len())
            .ok_or_else(bad)?;
        direct
            .validate_interior_range(space, start + 1, end)
            .map_err(|_| bad())?;
        return Ok(Some(live_words.get(start..end).ok_or_else(bad)?));
    }
    let header_word = *live_words.get(start).ok_or_else(bad)?;
    if let Some(arity) = header_word.try_tuple_arity() {
        let end = start
            .checked_add(1)
            .and_then(|body| body.checked_add(arity))
            .filter(|&end| end <= live_words.len())
            .ok_or_else(bad)?;
        direct
            .validate_interior_range(space, start + 1, end)
            .map_err(|_| bad())?;
        return Ok(Some(&live_words[start + 1..end]));
    }
    match header_word.decode_control().map_err(|_| bad())? {
        ObjectStorageControl::Header(_) => Ok(None),
        _ => Err(bad()),
    }
}

#[inline(always)]
fn try_direct_cons_or_tuple_pair<'a>(
    core: &'a RegionSetCore,
    left: ExecutionWord,
    left_coord: (DirectSpace, usize, DirectKind),
    right: ExecutionWord,
    right_coord: (DirectSpace, usize, DirectKind),
) -> Result<Option<DirectSlicePairOutcome<'a>>, PersistentMapRejection> {
    if left_coord.2 != right_coord.2 {
        return Ok(None);
    }
    let Some(a) = extract_cons_or_tuple_slice(core, left_coord.0, left_coord.1, left_coord.2)?
    else {
        return Ok(None);
    };
    let Some(b) = extract_cons_or_tuple_slice(core, right_coord.0, right_coord.1, right_coord.2)?
    else {
        return Ok(None);
    };
    if a.len() != b.len() {
        return Ok(Some(DirectSlicePairOutcome::NotEqual));
    }
    if left == right || a.is_empty() {
        return Ok(Some(DirectSlicePairOutcome::Equal));
    }
    Ok(Some(DirectSlicePairOutcome::Slices(a, b)))
}

#[cold]
#[inline(never)]
fn push_spill_continuation<'a>(
    spill: &mut Vec<(&'a [ObjectStorageWord], &'a [ObjectStorageWord])>,
    pair: (&'a [ObjectStorageWord], &'a [ObjectStorageWord]),
) -> Result<(), PersistentMapRejection> {
    #[cfg(test)]
    if spill.len() == spill.capacity() && REFUSE_STACK_RESERVATION.with(Cell::get) {
        return Err(PersistentMapRejection::Storage {
            stage: "direct exact equality continuations",
        });
    }
    spill
        .try_reserve(1)
        .map_err(|_| PersistentMapRejection::Storage {
            stage: "direct exact equality continuations",
        })?;
    spill.push(pair);
    Ok(())
}

#[cold]
#[inline(never)]
fn equal_resident_cold_pair_in_core(
    owner: &RegionSetOwner,
    core: &RegionSetCore,
    left: ExecutionWord,
    right: ExecutionWord,
) -> Result<bool, PersistentMapRejection> {
    let source = LiveB5Source::from_qualified_core(core);
    if let Some(eq) = compare_same_source_immediates(left, right)? {
        return Ok(eq);
    }
    match (
        direct_equality_value(&source, left)?,
        direct_equality_value(&source, right)?,
    ) {
        (Some(DirectEqualityValue::BigInt(a)), Some(DirectEqualityValue::BigInt(b))) => Ok(a == b),
        (
            Some(DirectEqualityValue::LeasedBinaryBytes(a)),
            Some(DirectEqualityValue::LeasedBinaryBytes(b)),
        ) => Ok(a == b),
        (
            Some(DirectEqualityValue::Binary { bit_len, words }),
            Some(DirectEqualityValue::LeasedBinaryBytes(bytes)),
        )
        | (
            Some(DirectEqualityValue::LeasedBinaryBytes(bytes)),
            Some(DirectEqualityValue::Binary { bit_len, words }),
        ) => Ok(inline_binary_words_equal_bytes(bit_len, words, bytes)),
        (Some(DirectEqualityValue::Float(a)), Some(DirectEqualityValue::Float(b))) => Ok(a == b),
        (Some(DirectEqualityValue::Reference(a)), Some(DirectEqualityValue::Reference(b))) => Ok(
            crate::execution_word::persistent_map_store::compare_reference_words(a.ids(), b.ids())
                == Ordering::Equal,
        ),
        (
            Some(DirectEqualityValue::Binary {
                bit_len: a_bits,
                words: a,
            }),
            Some(DirectEqualityValue::Binary {
                bit_len: b_bits,
                words: b,
            }),
        ) => Ok(a_bits == b_bits
            && a.iter()
                .map(|word| word.raw())
                .eq(b.iter().map(|word| word.raw()))),
        (Some(_), Some(_)) => Ok(false),
        _ => equal_resident_pair(owner, &source, left, right),
    }
}

#[inline]
pub(super) fn equal_resident_in_qualified_core(
    owner: &RegionSetOwner,
    core: &RegionSetCore,
    left: ExecutionWord,
    right: ExecutionWord,
) -> Result<Result<bool, RegionSetTermProjectionRejection>, RegionSetTermRefRejection> {
    let left_direct = validate_root_in_qualified_core(core, left)?;
    let right_direct = validate_root_in_qualified_core(core, right)?;
    if left == right {
        return Ok(Ok(true));
    }
    Ok(
        equal_validated_roots_in_core(owner, core, left, left_direct, right, right_direct)
            .map_err(term_ref::map_live_semantic_rejection),
    )
}

#[inline(always)]
fn equal_validated_roots_in_core(
    owner: &RegionSetOwner,
    core: &RegionSetCore,
    left: ExecutionWord,
    left_direct: Option<(DirectSpace, usize, DirectKind)>,
    right: ExecutionWord,
    right_direct: Option<(DirectSpace, usize, DirectKind)>,
) -> Result<bool, PersistentMapRejection> {
    #[cfg(feature = "test-observability")]
    crate::storage_access_observation::note_exact_comparison();
    #[cfg(feature = "test-observability")]
    crate::storage_access_observation::note_exact_pair();

    let (mut a, mut b) = match (left_direct, right_direct) {
        (Some(lc), Some(rc)) => match try_direct_cons_or_tuple_pair(core, left, lc, right, rc)? {
            Some(DirectSlicePairOutcome::Equal) => return Ok(true),
            Some(DirectSlicePairOutcome::NotEqual) => return Ok(false),
            Some(DirectSlicePairOutcome::Slices(sa, sb)) => (sa, sb),
            None => return equal_resident_cold_pair_in_core(owner, core, left, right),
        },
        (None, None)
            if (left.is_valid_public_non_atom_immediate() || left.try_atom_index().is_some())
                && (right.is_valid_public_non_atom_immediate()
                    || right.try_atom_index().is_some()) =>
        {
            if let Some(index) = left.try_atom_index()
                && crate::atom_registry::resolve(index).is_none()
            {
                return Err(PersistentMapRejection::UnknownCanonicalAtom { index });
            }
            if let Some(index) = right.try_atom_index()
                && crate::atom_registry::resolve(index).is_none()
            {
                return Err(PersistentMapRejection::UnknownCanonicalAtom { index });
            }
            return Ok(false);
        }
        _ => return equal_resident_cold_pair_in_core(owner, core, left, right),
    };

    let mut idx = 0usize;
    while idx < a.len() {
        let wa = a[idx];
        let wb = b[idx];
        if wa == wb
            && let Some(imm) = wa.try_decode_public_immediate()
        {
            if let Some(index) = imm.try_atom_index()
                && crate::atom_registry::resolve(index).is_none()
            {
                return Err(PersistentMapRejection::UnknownCanonicalAtom { index });
            }
            #[cfg(feature = "test-observability")]
            crate::storage_access_observation::note_exact_pair();
            idx += 1;
            continue;
        }
        if let (Some(ia), Some(ib)) = (
            wa.try_decode_public_immediate(),
            wb.try_decode_public_immediate(),
        ) {
            if let Some(index) = ia.try_atom_index()
                && crate::atom_registry::resolve(index).is_none()
            {
                return Err(PersistentMapRejection::UnknownCanonicalAtom { index });
            }
            if let Some(index) = ib.try_atom_index()
                && crate::atom_registry::resolve(index).is_none()
            {
                return Err(PersistentMapRejection::UnknownCanonicalAtom { index });
            }
            #[cfg(feature = "test-observability")]
            crate::storage_access_observation::note_exact_pair();
            return Ok(false);
        }
        if let (Some((la, ref_a)), Some((rb, ref_b))) =
            (wa.try_decode_direct(), wb.try_decode_direct())
            && ref_a.kind() == ref_b.kind()
        {
            let lc = qualified_direct_coord(core, ref_a, RelocationWordLocation::Root(0))
                .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
            let rc = qualified_direct_coord(core, ref_b, RelocationWordLocation::Root(0))
                .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
            if let Some(outcome) = try_direct_cons_or_tuple_pair(core, la, lc, rb, rc)? {
                #[cfg(feature = "test-observability")]
                crate::storage_access_observation::note_exact_pair();
                match outcome {
                    DirectSlicePairOutcome::NotEqual => return Ok(false),
                    DirectSlicePairOutcome::Equal => {
                        idx += 1;
                        continue;
                    }
                    DirectSlicePairOutcome::Slices(ca, cb) => {
                        if idx + 1 < a.len() {
                            return equal_branching_slices_in_core(
                                owner,
                                core,
                                ca,
                                cb,
                                (&a[idx + 1..], &b[idx + 1..]),
                            );
                        }
                        a = ca;
                        b = cb;
                        idx = 0;
                        continue;
                    }
                }
            }
        }
        let la = wa
            .decode_execution()
            .map_err(|_| PersistentMapRejection::InvalidFragmentWord)?;
        let rb = wb
            .decode_execution()
            .map_err(|_| PersistentMapRejection::InvalidFragmentWord)?;
        #[cfg(feature = "test-observability")]
        crate::storage_access_observation::note_exact_pair();
        if !equal_resident_cold_pair_in_core(owner, core, la, rb)? {
            return Ok(false);
        }
        idx += 1;
    }
    Ok(true)
}

#[inline(never)]
fn equal_branching_slices_in_core<'a>(
    owner: &RegionSetOwner,
    core: &'a RegionSetCore,
    mut a: &'a [ObjectStorageWord],
    mut b: &'a [ObjectStorageWord],
    first_rem: (&'a [ObjectStorageWord], &'a [ObjectStorageWord]),
) -> Result<bool, PersistentMapRejection> {
    let mut inline_cont: [(&[ObjectStorageWord], &[ObjectStorageWord]); 4] = [(&[], &[]); 4];
    inline_cont[0] = first_rem;
    let mut inline_len = 1usize;
    let mut spill_cont: Vec<(&[ObjectStorageWord], &[ObjectStorageWord])> = Vec::new();
    let mut idx = 0usize;

    loop {
        while idx < a.len() {
            let wa = a[idx];
            let wb = b[idx];
            if wa == wb
                && let Some(imm) = wa.try_decode_public_immediate()
            {
                if let Some(index) = imm.try_atom_index()
                    && crate::atom_registry::resolve(index).is_none()
                {
                    return Err(PersistentMapRejection::UnknownCanonicalAtom { index });
                }
                #[cfg(feature = "test-observability")]
                crate::storage_access_observation::note_exact_pair();
                idx += 1;
                continue;
            }
            if let (Some(ia), Some(ib)) = (
                wa.try_decode_public_immediate(),
                wb.try_decode_public_immediate(),
            ) {
                if let Some(index) = ia.try_atom_index()
                    && crate::atom_registry::resolve(index).is_none()
                {
                    return Err(PersistentMapRejection::UnknownCanonicalAtom { index });
                }
                if let Some(index) = ib.try_atom_index()
                    && crate::atom_registry::resolve(index).is_none()
                {
                    return Err(PersistentMapRejection::UnknownCanonicalAtom { index });
                }
                #[cfg(feature = "test-observability")]
                crate::storage_access_observation::note_exact_pair();
                return Ok(false);
            }
            if let (Some((la, ref_a)), Some((rb, ref_b))) =
                (wa.try_decode_direct(), wb.try_decode_direct())
                && ref_a.kind() == ref_b.kind()
            {
                let lc = qualified_direct_coord(core, ref_a, RelocationWordLocation::Root(0))
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                let rc = qualified_direct_coord(core, ref_b, RelocationWordLocation::Root(0))
                    .map_err(|_| PersistentMapRejection::InvalidFragmentProjection)?;
                if let Some(outcome) = try_direct_cons_or_tuple_pair(core, la, lc, rb, rc)? {
                    #[cfg(feature = "test-observability")]
                    crate::storage_access_observation::note_exact_pair();
                    match outcome {
                        DirectSlicePairOutcome::NotEqual => return Ok(false),
                        DirectSlicePairOutcome::Equal => {
                            idx += 1;
                            continue;
                        }
                        DirectSlicePairOutcome::Slices(ca, cb) => {
                            if idx + 1 < a.len() {
                                let rem = (&a[idx + 1..], &b[idx + 1..]);
                                if inline_len < inline_cont.len() && spill_cont.is_empty() {
                                    inline_cont[inline_len] = rem;
                                    inline_len += 1;
                                } else {
                                    push_spill_continuation(&mut spill_cont, rem)?;
                                }
                            }
                            a = ca;
                            b = cb;
                            idx = 0;
                            continue;
                        }
                    }
                }
            }
            let la = wa
                .decode_execution()
                .map_err(|_| PersistentMapRejection::InvalidFragmentWord)?;
            let rb = wb
                .decode_execution()
                .map_err(|_| PersistentMapRejection::InvalidFragmentWord)?;
            #[cfg(feature = "test-observability")]
            crate::storage_access_observation::note_exact_pair();
            if !equal_resident_cold_pair_in_core(owner, core, la, rb)? {
                return Ok(false);
            }
            idx += 1;
        }
        if let Some(pair) = spill_cont.pop() {
            a = pair.0;
            b = pair.1;
            idx = 0;
        } else if inline_len > 0 {
            inline_len -= 1;
            let pair = inline_cont[inline_len];
            a = pair.0;
            b = pair.1;
            idx = 0;
        } else {
            return Ok(true);
        }
    }
}

impl RegionSetTermRef<'_> {
    pub(super) fn equal_synchronous(
        &self,
        other: &RegionSetTermRef<'_>,
        relation: SemanticEquality,
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        if core::ptr::eq(self.owner, other.owner) {
            if self.word == other.word {
                return Ok(true);
            }
            if relation == SemanticEquality::Exact {
                let opened;
                let source = match self.source {
                    Some(source) => source,
                    None => {
                        opened = LiveB5Source::open_region_set_detach(self.owner)
                            .map_err(|_| RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                        &opened
                    }
                };
                return equal_resident_direct(self.owner, source, self.word, other.word)
                    .map_err(term_ref::map_live_semantic_rejection);
            }
        }
        let left_source = SocketMessageSource {
            live: self
                .semantic_source()
                .map_err(term_ref::map_live_semantic_rejection)?,
        };
        let right_source = SocketMessageSource {
            live: other
                .semantic_source()
                .map_err(term_ref::map_live_semantic_rejection)?,
        };
        let left = ExactSource::Resident(&left_source);
        let right = ExactSource::Resident(&right_source);
        equal(&left, &right, relation).map_err(term_ref::map_live_semantic_rejection)
    }

    pub(super) fn equal_activated_synchronous(
        &self,
        other: &ActivatedModuleLiteralTermRef<'_>,
        relation: SemanticEquality,
    ) -> Result<bool, RegionSetTermProjectionRejection> {
        let left_source = SocketMessageSource {
            live: self
                .semantic_source()
                .map_err(term_ref::map_live_semantic_rejection)?,
        };
        let left = ExactSource::Resident(&left_source);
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

#[cfg(test)]
pub(super) fn wide_flat_preparations() -> usize {
    WIDE_FLAT_PREPARATIONS.with(Cell::get)
}

#[cfg(test)]
mod frame_tests {
    use super::*;

    #[test]
    fn ordinary_frames_exclude_map_cursor_storage() {
        assert!(core::mem::size_of::<ExactSource<'_>>() <= 2 * core::mem::size_of::<usize>());
        assert!(
            core::mem::size_of::<EqualityFrame<'_>>()
                <= 4 * core::mem::size_of::<ExactObject<'_>>()
        );
        assert!(
            core::mem::size_of::<ExactEntries<'_>>()
                < 2 * core::mem::size_of::<OtpHamtIter<'_, PersistentRoot, PersistentRoot>>()
        );
    }
}
