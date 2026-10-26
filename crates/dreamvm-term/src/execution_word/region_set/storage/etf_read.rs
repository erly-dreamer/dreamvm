//! Inert source coordinates for the fenced ETF consumer.
//!
//! A resident word anchors each immutable Store route. Fragment descendants
//! retain their physical locus, so a deep tuple or list does not replay its
//! ancestors. Only a transition into another Store extends the route.

#![forbid(unsafe_code)]

use super::*;
use crate::execution_word::persistent_map::PersistentRootProjection;
use crate::execution_word::persistent_map_store::{
    PersistentMapSnapshotBorrowedSelection, PersistentMapSnapshotCheckpoint,
    PersistentMapSnapshotDirection, PersistentSemanticPlan, SocketPersistentObject,
    socket_persistent_field_with_plan, socket_persistent_header, socket_persistent_native_field,
    socket_persistent_root_value,
};

/// Inert progress anchored in the original fenced process heap.
///
/// This retains no backing, map, root slot or borrow. Projection requires a
/// fresh reader under that heap's qualified yielding-holder claim.
#[doc(hidden)]
pub struct RegionSetEtfEncodeValue {
    place: EncodePlace,
}

/// Canonical identity shells copied by the ETF reader, with the existing
/// deferred MagicRef recovery payload retained until output publication.
#[doc(hidden)]
pub enum RegionSetEtfEncodeIdentity {
    /// Ordinary reference identity.
    Reference(crate::Ref),
    /// Same-VM reference with deferred recovery publication.
    MagicReference {
        /// Reference written on the wire.
        reference: crate::Ref,
        /// Exact independently owned recovery payload.
        payload: crate::MagicPayload,
    },
    /// Port identity.
    Port(crate::Port),
    /// Process identity.
    Pid(crate::Pid),
}

/// Original full-source binary role admitted only after raw encoding completes.
#[doc(hidden)]
pub enum RegionSetEtfEncodeOutputSource {
    /// Original process descriptor, promoted into the existing output root bank.
    Resident(ExecutionWord),
    /// Original immutable Fragment provenance for the existing qualified importer.
    Imported(crate::OwnedTerm),
}

enum EncodePlace {
    Resident(ExecutionWord),
    Persistent {
        anchor: ExecutionWord,
        route: Vec<StoreStep>,
        object: Option<ResolvedFragmentRoot>,
    },
}

#[derive(Clone, Copy)]
struct StoreStep {
    map: Option<ResolvedFragmentRoot>,
    entry: PersistentMapSnapshotCheckpoint,
    value: bool,
    physical: bool,
}

impl RegionSetEtfEncodeValue {
    fn resident(word: ExecutionWord) -> Self {
        Self {
            place: EncodePlace::Resident(word),
        }
    }

    fn with_fragment(
        &self,
        object: ResolvedFragmentRoot,
    ) -> Result<Self, RegionSetTermProjectionRejection> {
        let mut value = self.try_clone()?;
        let EncodePlace::Persistent { object: target, .. } = &mut value.place else {
            return Err(invalid());
        };
        *target = Some(object);
        Ok(value)
    }

    /// Copy only inert traversal coordinates, with fallible scratch growth.
    ///
    /// # Errors
    /// Returns an allocation refusal without changing the original cursor.
    pub fn try_clone(&self) -> Result<Self, RegionSetTermProjectionRejection> {
        Ok(Self {
            place: match &self.place {
                EncodePlace::Resident(word) => EncodePlace::Resident(*word),
                EncodePlace::Persistent {
                    anchor,
                    route,
                    object,
                } => {
                    let mut copied = Vec::new();
                    copied
                        .try_reserve_exact(route.len())
                        .map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
                    copied.extend_from_slice(route);
                    EncodePlace::Persistent {
                        anchor: *anchor,
                        route: copied,
                        object: *object,
                    }
                }
            },
        })
    }
}

fn capture_fragment_field(
    parent: &RegionSetEtfEncodeValue,
    root: &PersistentRoot,
    field: FragmentStorageWord,
) -> Result<RegionSetEtfEncodeValue, RegionSetTermProjectionRejection> {
    let proof = crate::execution_word_proof();
    match field.decode().map_err(|_| invalid())? {
        DecodedFragmentStorageWord::Small(value) => proof
            .small(value)
            .map(RegionSetEtfEncodeValue::resident)
            .map_err(|_| invalid()),
        DecodedFragmentStorageWord::Atom(index) => {
            crate::atom_registry::resolve(index).ok_or_else(invalid)?;
            proof
                .atom(index)
                .map(RegionSetEtfEncodeValue::resident)
                .map_err(|_| invalid())
        }
        DecodedFragmentStorageWord::EmptyTuple => {
            Ok(RegionSetEtfEncodeValue::resident(proof.empty_tuple()))
        }
        DecodedFragmentStorageWord::Nil => Ok(RegionSetEtfEncodeValue::resident(proof.nil())),
        DecodedFragmentStorageWord::Local(reference) => {
            let PersistentRootProjection::Fragment { backing, .. } =
                root.project().map_err(|_| invalid())?
            else {
                return Err(invalid());
            };
            parent.with_fragment(
                backing
                    .resolve_reference(reference)
                    .map_err(|_| invalid())?,
            )
        }
        DecodedFragmentStorageWord::Header(_) => Err(invalid()),
    }
}

fn capture_store_entry(
    parent: &RegionSetEtfEncodeValue,
    map: Option<ResolvedFragmentRoot>,
    entry: PersistentMapSnapshotCheckpoint,
    value: bool,
    physical: bool,
) -> Result<RegionSetEtfEncodeValue, RegionSetTermProjectionRejection> {
    let (anchor, original) = match &parent.place {
        EncodePlace::Resident(anchor) => (*anchor, &[][..]),
        EncodePlace::Persistent { anchor, route, .. } => (*anchor, route.as_slice()),
    };
    let mut route = Vec::new();
    route
        .try_reserve_exact(original.len().checked_add(1).ok_or_else(invalid)?)
        .map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
    route.extend_from_slice(original);
    route.push(StoreStep {
        map,
        entry,
        value,
        physical,
    });
    Ok(RegionSetEtfEncodeValue {
        place: EncodePlace::Persistent {
            anchor,
            route,
            object: None,
        },
    })
}

/// Allocation-free physical enumeration progress for one fenced map.
///
/// This owns no provider. Every step rejoins the original map coordinate
/// under a fresh qualified reader, without replaying preceding entries.
#[doc(hidden)]
pub struct RegionSetEtfEncodeMapCursor {
    phase: MapPhase,
    previous: Option<crate::otp_hamt::OtpHamtCursorCheckpoint>,
    entered_internal_bitmaps: usize,
    direct_hamt: Option<DirectHamtPairCursor>,
    bound_public_map: Option<(ExecutionWord, PublicationTargetReceipt)>,
}

#[derive(Clone, Copy)]
enum MapPhase {
    Store(PersistentMapSnapshotCheckpoint),
    Hamt {
        store: PersistentMapSnapshotCheckpoint,
        origin: OriginProgress,
    },
    Indexed(usize),
    DirectHamt,
    Complete,
}

#[derive(Clone, Copy)]
enum OriginProgress {
    Initial,
    At(crate::otp_hamt::OtpHamtCursorCheckpoint),
    Complete,
}

impl Default for RegionSetEtfEncodeMapCursor {
    fn default() -> Self {
        Self {
            phase: MapPhase::Store(PersistentMapSnapshotCheckpoint::Initial),
            previous: None,
            entered_internal_bitmaps: 0,
            direct_hamt: None,
            bound_public_map: None,
        }
    }
}

impl RegionSetEtfEncodeMapCursor {
    fn bind_public_map(
        &mut self,
        word: ExecutionWord,
        marker: &PublicationTargetMarker,
    ) -> Result<(), RegionSetTermProjectionRejection> {
        match &self.bound_public_map {
            Some((bound, publication)) if *bound == word && publication.matches_marker(marker) => {
                Ok(())
            }
            None if matches!(
                self.phase,
                MapPhase::Store(PersistentMapSnapshotCheckpoint::Initial)
            ) =>
            {
                self.bound_public_map = Some((word, marker.pin_receipt()));
                Ok(())
            }
            _ => Err(invalid()),
        }
    }

    /// Consume actual internal bitmap descents selected by the preceding step.
    /// Provider heads, overlay bookkeeping and collisions are never debits.
    #[doc(hidden)]
    pub fn take_internal_bitmap_work(&mut self) -> usize {
        std::mem::take(&mut self.entered_internal_bitmaps)
    }
}

fn store_next(
    parent: &RegionSetEtfEncodeValue,
    store: &PersistentMapStore,
    map: Option<ResolvedFragmentRoot>,
    cursor: &mut RegionSetEtfEncodeMapCursor,
) -> Result<
    Option<(RegionSetEtfEncodeValue, RegionSetEtfEncodeValue)>,
    RegionSetTermProjectionRejection,
> {
    let MapPhase::Store(checkpoint) = cursor.phase else {
        return Err(invalid());
    };
    match store
        .representation_snapshot_borrowed_entry(
            checkpoint,
            if store.len() > 32 {
                PersistentMapSnapshotDirection::Reverse
            } else {
                PersistentMapSnapshotDirection::Forward
            },
        )
        .map_err(|_| invalid())?
    {
        PersistentMapSnapshotBorrowedSelection::End { .. } => Ok(None),
        PersistentMapSnapshotBorrowedSelection::Selected {
            checkpoint,
            next_checkpoint,
            ..
        } => {
            let pair = (
                capture_store_entry(parent, map, checkpoint, false, false)?,
                capture_store_entry(parent, map, checkpoint, true, false)?,
            );
            if let PersistentMapSnapshotCheckpoint::Hamt(current) = checkpoint {
                cursor.entered_internal_bitmaps = current
                    .new_internal_bitmap_containers(cursor.previous)
                    .map_err(|_| invalid())?;
                cursor.previous = Some(current);
            }
            cursor.phase = MapPhase::Store(next_checkpoint);
            Ok(Some(pair))
        }
    }
}

fn resident_hamt_next(
    reader: &RegionSetTermReadLoan<'_>,
    term: &RegionSetTermRef<'_>,
    descriptor: &HamtDescriptor,
    parent: &RegionSetEtfEncodeValue,
    cursor: &mut RegionSetEtfEncodeMapCursor,
) -> Result<
    Option<(RegionSetEtfEncodeValue, RegionSetEtfEncodeValue)>,
    RegionSetTermProjectionRejection,
> {
    let (store, origin) = match cursor.phase {
        MapPhase::Store(PersistentMapSnapshotCheckpoint::Initial) => (
            PersistentMapSnapshotCheckpoint::Initial,
            OriginProgress::Initial,
        ),
        MapPhase::Hamt { store, origin } => (store, origin),
        MapPhase::Complete => return Ok(None),
        _ => return Err(invalid()),
    };
    // The two original providers have disjoint keys and already carry the
    // same canonical HAMT routes. Merge their reverse DFS heads; never sort
    // the complete map or rehash a key to manufacture an iteration order.
    let base = descriptor
        .store
        .physical_hamt_snapshot_borrowed_entry(store, PersistentMapSnapshotDirection::Reverse)
        .map_err(|_| invalid())?;
    let overlay = match origin {
        OriginProgress::Complete => None,
        OriginProgress::Initial => {
            let mut scan = descriptor.origins.map.cursor_rev().map_err(|_| invalid())?;
            if let Some(entry) = scan.current() {
                let selected = (*entry.key(), *entry.value(), entry.hash());
                let next = if scan.advance().map_err(|_| invalid())? {
                    OriginProgress::At(scan.checkpoint().ok_or_else(invalid)?)
                } else {
                    OriginProgress::Complete
                };
                Some((selected, next))
            } else {
                None
            }
        }
        OriginProgress::At(checkpoint) => {
            let mut scan = descriptor
                .origins
                .map
                .cursor_from_checkpoint(checkpoint)
                .map_err(|_| invalid())?;
            let entry = scan.current().ok_or_else(invalid)?;
            let selected = (*entry.key(), *entry.value(), entry.hash());
            let next = if scan.advance().map_err(|_| invalid())? {
                OriginProgress::At(scan.checkpoint().ok_or_else(invalid)?)
            } else {
                OriginProgress::Complete
            };
            Some((selected, next))
        }
    };
    let role_word = |token, role| {
        let qualified = term
            .source
            .ok_or_else(invalid)?
            .qualify_resident_map_origin(descriptor, token, role, RelocationWordLocation::Root(0))
            .map_err(|_| invalid())?;
        qualified
            .descriptor
            .child(qualified.offset)
            .ok_or_else(invalid)
    };
    let take_base = match (&base, &overlay) {
        (PersistentMapSnapshotBorrowedSelection::End { .. }, None) => {
            cursor.phase = MapPhase::Complete;
            return Ok(None);
        }
        (PersistentMapSnapshotBorrowedSelection::End { .. }, Some(_)) => false,
        (_, None) => true,
        (
            PersistentMapSnapshotBorrowedSelection::Selected {
                hash, checkpoint, ..
            },
            Some(((key, _, other_hash), _)),
        ) => {
            let order = crate::otp_hamt::nibble_reversed_route(*hash)
                .cmp(&crate::otp_hamt::nibble_reversed_route(*other_hash));
            if order == Ordering::Equal {
                let left = capture_store_entry(parent, None, *checkpoint, false, true)?;
                let right =
                    RegionSetEtfEncodeValue::resident(role_word(*key, ResidentMapOriginRole::Key)?);
                reader.etf_encode_compare(&left, &right)? == Ordering::Greater
            } else {
                order == Ordering::Greater
            }
        }
    };
    if take_base {
        let PersistentMapSnapshotBorrowedSelection::Selected {
            checkpoint,
            next_checkpoint,
            ..
        } = base
        else {
            return Err(invalid());
        };
        let pair = (
            capture_store_entry(parent, None, checkpoint, false, true)?,
            capture_store_entry(parent, None, checkpoint, true, true)?,
        );
        if let PersistentMapSnapshotCheckpoint::Hamt(current) = checkpoint {
            cursor.entered_internal_bitmaps = current
                .new_internal_bitmap_containers(cursor.previous)
                .map_err(|_| invalid())?;
            cursor.previous = Some(current);
        }
        cursor.phase = MapPhase::Hamt {
            store: next_checkpoint,
            origin,
        };
        Ok(Some(pair))
    } else {
        let ((key, value, _), next) = overlay.ok_or_else(invalid)?;
        let pair = (
            RegionSetEtfEncodeValue::resident(role_word(key, ResidentMapOriginRole::Key)?),
            RegionSetEtfEncodeValue::resident(role_word(value, ResidentMapOriginRole::Value)?),
        );
        cursor.phase = MapPhase::Hamt {
            store,
            origin: next,
        };
        Ok(Some(pair))
    }
}

#[derive(Clone, Copy)]
pub(super) struct PersistentRead<'a> {
    pub(super) root: &'a PersistentRoot,
    pub(super) plan: &'a PersistentSemanticPlan,
    forest: Option<&'a crate::execution_word::persistent_map_store::PersistentSemanticForest>,
    pub(super) object: Option<ResolvedFragmentRoot>,
}

impl<'a> ExactMapKeySemanticSource for PersistentRead<'a> {
    type Object = SocketPersistentObject<'a>;

    fn root_value(&self) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        match self.object {
            Some(resolved) => {
                crate::execution_word::persistent_map_store::socket_persistent_fragment_value(
                    self.root, resolved,
                )
            }
            None => socket_persistent_root_value(self.root),
        }
    }

    fn object_header(
        &self,
        object: Self::Object,
    ) -> Result<SemanticObjectHeader<'_>, PersistentMapRejection> {
        socket_persistent_header(object)
    }

    fn native_record_field_name(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<&str, PersistentMapRejection> {
        socket_persistent_native_field(object, index)
    }

    fn object_field_value(
        &self,
        object: Self::Object,
        index: usize,
    ) -> Result<SemanticValue<'_, Self::Object>, PersistentMapRejection> {
        socket_persistent_field_with_plan(object, index, Some(self.plan))
    }
}

enum EncodeRead<'a> {
    Resident(RegionSetTermRef<'a>),
    Persistent(PersistentRead<'a>),
}

impl EncodeRead<'_> {
    fn with_scalar<R>(
        &self,
        read: impl FnOnce(SemanticScalar<'_>) -> Result<R, RegionSetTermProjectionRejection>,
    ) -> Result<R, RegionSetTermProjectionRejection> {
        match self {
            Self::Resident(term) => {
                let source = term
                    .semantic_source()
                    .map_err(term_ref::map_live_semantic_rejection)?;
                let SemanticValue::Scalar(scalar) = source
                    .root_value()
                    .map_err(term_ref::map_live_semantic_rejection)?
                else {
                    return Err(invalid());
                };
                read(scalar)
            }
            Self::Persistent(source) => {
                let SemanticValue::Scalar(scalar) = source
                    .root_value()
                    .map_err(term_ref::map_live_semantic_rejection)?
                else {
                    return Err(invalid());
                };
                read(scalar)
            }
        }
    }

    fn with_exact_source<R>(
        &self,
        read: impl FnOnce(
            &exact_equality::ExactSource<'_>,
        ) -> Result<R, RegionSetTermProjectionRejection>,
    ) -> Result<R, RegionSetTermProjectionRejection> {
        match self {
            Self::Resident(term) => {
                let source = SocketMessageSource {
                    live: term
                        .semantic_source()
                        .map_err(term_ref::map_live_semantic_rejection)?,
                };
                read(&exact_equality::ExactSource::Resident(&source))
            }
            Self::Persistent(source) => {
                read(&exact_equality::ExactSource::EncodePersistent(source))
            }
        }
    }
}

fn invalid() -> RegionSetTermProjectionRejection {
    RegionSetTermProjectionRejection::OwnerStorageMalformed
}

fn select_root(
    store: &PersistentMapStore,
    step: StoreStep,
) -> Result<&PersistentRoot, RegionSetTermProjectionRejection> {
    let selected = if step.physical {
        store.physical_hamt_snapshot_borrowed_entry(
            step.entry,
            PersistentMapSnapshotDirection::Reverse,
        )
    } else {
        store.representation_snapshot_borrowed_entry(
            step.entry,
            PersistentMapSnapshotDirection::Forward,
        )
    };
    match selected.map_err(|_| invalid())? {
        PersistentMapSnapshotBorrowedSelection::Selected { key, value, .. } => {
            Ok(if step.value { value } else { key })
        }
        PersistentMapSnapshotBorrowedSelection::End { .. } => Err(invalid()),
    }
}

fn nested_store<'a>(
    root: &'a PersistentRoot,
    map: Option<ResolvedFragmentRoot>,
    forest: Option<&'a crate::execution_word::persistent_map_store::PersistentSemanticForest>,
) -> Result<&'a PersistentMapStore, RegionSetTermProjectionRejection> {
    if let (Some(map), Some(forest)) = (map, forest)
        && let Some(store) = forest
            .borrowed_fragment_map_store(root, map)
            .map_err(|_| invalid())?
    {
        return Ok(store);
    }
    match map {
        Some(map) => root
            .borrow_joined_persistent_map_for_lexical(map)
            .map_err(|_| invalid())?
            .ok_or_else(invalid),
        None => match root.project().map_err(|_| invalid())? {
            PersistentRootProjection::NestedMap => root
                .nested_store_edge()
                .map(|edge| edge.store())
                .ok_or_else(invalid),
            PersistentRootProjection::Fragment { resolved, .. } => root
                .borrow_joined_persistent_map_for_lexical(resolved)
                .map_err(|_| invalid())?
                .ok_or_else(invalid),
            PersistentRootProjection::Inline(_) => Err(invalid()),
        },
    }
}

impl RegionSetTermReadLoan<'_> {
    /// Read the original VM identity domain for local encoding options.
    ///
    /// # Errors
    /// Rejects a terminal source domain or malformed owner storage.
    #[doc(hidden)]
    pub fn etf_encode_identity_domain(
        &self,
    ) -> Result<VmIdentityDomain, RegionSetTermProjectionRejection> {
        let source = LiveB5Source::open_region_set_detach(self.owner).map_err(|_| invalid())?;
        source
            .marker()
            .current_encode_identity_domain()
            .map_err(|_| invalid())
    }

    /// Copy serialization-complete callable metadata without its environment.
    ///
    /// # Errors
    /// Rejects malformed coordinates or callable metadata.
    #[doc(hidden)]
    pub fn etf_encode_fun_header(
        &self,
        value: &RegionSetEtfEncodeValue,
    ) -> Result<Option<crate::OwnedTermFunHeader>, RegionSetTermProjectionRejection> {
        self.with_encode_read(value, |read| match read {
            EncodeRead::Resident(term) => {
                Ok(term
                    .fun_metadata()?
                    .map(|metadata| crate::OwnedTermFunHeader {
                        kind: metadata.kind(),
                        module: metadata.module().atom().clone(),
                        function: metadata.function().atom().clone(),
                        arity: metadata.arity(),
                        fun_label: metadata.fun_label(),
                        index: metadata.index(),
                        old_index: metadata.old_index(),
                        old_uniq: metadata.old_uniq(),
                        new_uniq: metadata.new_uniq().copied(),
                        creator: metadata.creator().cloned(),
                        env_len: metadata.environment_len(),
                    }))
            }
            EncodeRead::Persistent(source) => {
                let PersistentRootProjection::Fragment { backing, resolved } =
                    source.root.project().map_err(|_| invalid())?
                else {
                    return Ok(None);
                };
                let resolved = source.object.unwrap_or(resolved);
                if resolved.shape() != FragmentObjectShape::Fun {
                    return Ok(None);
                }
                let fun = backing.fun_projection(resolved).map_err(|_| invalid())?;
                let owner = source.root.fragment_root().ok_or_else(invalid)?;
                let creator = fun
                    .creator
                    .map(|payload| match payload.materialize(owner.vm()) {
                        crate::vm_identity::LocalIdentityMaterialization::Pid(pid) => Ok(pid),
                        _ => Err(invalid()),
                    })
                    .transpose()?;
                Ok(Some(crate::OwnedTermFunHeader {
                    kind: fun.carrier.kind(),
                    module: fun.module.atom().clone(),
                    function: fun.function.atom().clone(),
                    arity: fun.arity,
                    fun_label: fun.fun_label,
                    index: fun.index,
                    old_index: fun.old_index,
                    old_uniq: fun.old_uniq,
                    new_uniq: fun.new_uniq,
                    creator,
                    env_len: fun.env.len(),
                }))
            }
        })
    }

    /// Copy definition-order record metadata without retaining its value graph.
    ///
    /// # Errors
    /// Rejects malformed coordinates or fallible field-name storage.
    #[doc(hidden)]
    pub fn etf_encode_record_header(
        &self,
        value: &RegionSetEtfEncodeValue,
    ) -> Result<Option<crate::OwnedTermNativeRecordHeader>, RegionSetTermProjectionRejection> {
        self.with_encode_read(value, |read| match read {
            EncodeRead::Resident(term) => term
                .with_native_record(|record| {
                    let mut fields = Vec::new();
                    fields
                        .try_reserve_exact(record.field_count())
                        .map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
                    for index in 0..record.field_count() {
                        fields.push(record.field_name(index).ok_or_else(invalid)?.clone());
                    }
                    Ok(crate::OwnedTermNativeRecordHeader {
                        module: record.module().clone(),
                        name: record.name().clone(),
                        is_exported: record.is_exported(),
                        field_names: fields.into_boxed_slice(),
                    })
                })?
                .transpose(),
            EncodeRead::Persistent(source) => {
                let PersistentRootProjection::Fragment { backing, resolved } =
                    source.root.project().map_err(|_| invalid())?
                else {
                    return Ok(None);
                };
                let resolved = source.object.unwrap_or(resolved);
                if resolved.shape() != FragmentObjectShape::NativeRecord {
                    return Ok(None);
                }
                let record = backing
                    .native_record_projection(resolved)
                    .map_err(|_| invalid())?;
                let mut fields = Vec::new();
                fields
                    .try_reserve_exact(record.field_count())
                    .map_err(|_| RegionSetTermProjectionRejection::Allocation)?;
                for index in 0..record.field_count() {
                    fields.push(record.field_name(index).ok_or_else(invalid)?.atom().clone());
                }
                Ok(Some(crate::OwnedTermNativeRecordHeader {
                    module: record.module.atom().clone(),
                    name: record.name.atom().clone(),
                    is_exported: record.is_exported,
                    field_names: fields.into_boxed_slice(),
                }))
            }
        })
    }

    /// Copy the original canonical identity shell without detaching its graph.
    ///
    /// # Errors
    /// Rejects invalid coordinates or malformed identity storage.
    #[doc(hidden)]
    pub fn etf_encode_identity(
        &self,
        value: &RegionSetEtfEncodeValue,
    ) -> Result<Option<RegionSetEtfEncodeIdentity>, RegionSetTermProjectionRejection> {
        use crate::execution_word::fragment_lifecycle::B5ExternalIdentityHandoff;
        use crate::vm_identity::LocalIdentityMaterialization;
        use RegionSetEtfEncodeIdentity as Identity;
        self.with_encode_read(value, |read| match read {
            EncodeRead::Resident(term) => {
                if let Some(reference) = term.with_ordinary_ref(Clone::clone)? {
                    return Ok(Some(Identity::Reference(reference)));
                }
                if let Some((reference, payload)) =
                    term.with_magic_ref(|reference, payload| (reference.clone(), payload.clone()))?
                {
                    return Ok(Some(Identity::MagicReference { reference, payload }));
                }
                if let Some(port) = term.as_port()? {
                    return Ok(Some(Identity::Port(port)));
                }
                Ok(term.with_pid(Clone::clone)?.map(Identity::Pid))
            }
            EncodeRead::Persistent(source) => {
                let PersistentRootProjection::Fragment { backing, resolved } =
                    source.root.project().map_err(|_| invalid())?
                else {
                    return Ok(None);
                };
                let resolved = source.object.unwrap_or(resolved);
                let owner = source.root.fragment_root().ok_or_else(invalid)?;
                if resolved.shape() == FragmentObjectShape::MagicRef {
                    let magic = owner
                        .joined_magic_projection(resolved)
                        .map_err(|_| invalid())?;
                    return Ok(Some(Identity::MagicReference {
                        reference: magic.identity.clone(),
                        payload: magic.payload.clone(),
                    }));
                }
                if !matches!(
                    resolved.shape(),
                    FragmentObjectShape::Ref | FragmentObjectShape::Port | FragmentObjectShape::Pid
                ) {
                    return Ok(None);
                }
                let identity = match owner
                    .clone_external_identity_for_portable(resolved)
                    .map_err(|_| invalid())?
                {
                    Some(B5ExternalIdentityHandoff::Ref(value)) => Identity::Reference(value),
                    Some(B5ExternalIdentityHandoff::Port(value)) => Identity::Port(value),
                    Some(B5ExternalIdentityHandoff::Pid(value)) => Identity::Pid(value),
                    None => match backing
                        .identity_projection(resolved)
                        .map_err(|_| invalid())?
                        .materialize(owner.vm())
                    {
                        LocalIdentityMaterialization::Ref(value) => Identity::Reference(value),
                        LocalIdentityMaterialization::Port(value) => Identity::Port(value),
                        LocalIdentityMaterialization::Pid(value) => Identity::Pid(value),
                    },
                };
                Ok(Some(identity))
            }
        })
    }

    /// Retain a scattered payload's immutable backing before releasing raw
    /// encode coordinates. Its exact resource and source geometry survive
    /// ordinary moving result installation.
    ///
    /// # Errors
    /// Rejects invalid coordinates, malformed binary storage or allocation
    /// refusal while normalizing a bounded inline source.
    #[doc(hidden)]
    pub fn etf_encode_binary_range(
        &self,
        value: &RegionSetEtfEncodeValue,
    ) -> Result<Option<RetainedBinaryRange>, RegionSetTermProjectionRejection> {
        self.with_encode_read(value, |read| {
            let range = match read {
                EncodeRead::Resident(term) => {
                    let Some(source) = term.prepare_binary_match_source()? else {
                        return Ok(None);
                    };
                    RetainedBinaryRange::from_source(RetainedBinaryRangeOrigin::Source, source)
                }
                EncodeRead::Persistent(source) => {
                    let PersistentRootProjection::Fragment { resolved, .. } =
                        source.root.project().map_err(|_| invalid())?
                    else {
                        return Ok(None);
                    };
                    let resolved = source.object.unwrap_or(resolved);
                    if !matches!(
                        resolved.shape(),
                        FragmentObjectShape::Binary | FragmentObjectShape::BitBinary
                    ) {
                        return Ok(None);
                    }
                    source
                        .root
                        .fragment_root()
                        .ok_or_else(invalid)?
                        .retained_binary_range(resolved)
                }
            }
            .map_err(|error| match error {
                RegionSetTermBuildRejection::Allocation => {
                    RegionSetTermProjectionRejection::Allocation
                }
                _ => invalid(),
            })?;
            Ok(Some(range))
        })
    }

    /// Qualify an original full-source iovec binary for completed output.
    ///
    /// The caller retains no projected source during raw traversal. It may
    /// admit this role only once traversal completes, before clearing raw
    /// coordinates and releasing the original heap's movement exclusion.
    /// Resident descriptors must enter the original holder's output roots;
    /// Fragment roles keep their original literal provenance for qualified
    /// import and must not be replaced by a backing-only binary descriptor.
    ///
    /// # Errors
    /// Rejects malformed coordinates or a source that is not a whole-byte binary.
    #[doc(hidden)]
    pub fn etf_encode_output_source(
        &self,
        value: &RegionSetEtfEncodeValue,
    ) -> Result<RegionSetEtfEncodeOutputSource, RegionSetTermProjectionRejection> {
        self.with_encode_read(value, |read| match read {
            EncodeRead::Resident(term) => {
                let LexicalTermClass::Binary { bit_len } = term.class()? else {
                    return Err(invalid());
                };
                if !bit_len.is_multiple_of(8) {
                    return Err(invalid());
                }
                Ok(RegionSetEtfEncodeOutputSource::Resident(term.word))
            }
            EncodeRead::Persistent(source) => {
                let LexicalTermClass::Binary { bit_len } =
                    crate::execution_word::persistent_map_store::lexical_term_class(&source)
                        .map_err(term_ref::map_live_semantic_rejection)?
                else {
                    return Err(invalid());
                };
                if !bit_len.is_multiple_of(8) {
                    return Err(invalid());
                }
                let PersistentRootProjection::Fragment { resolved, .. } =
                    source.root.project().map_err(|_| invalid())?
                else {
                    return Err(invalid());
                };
                let resolved = source.object.unwrap_or(resolved);
                if !matches!(
                    resolved.shape(),
                    FragmentObjectShape::Binary | FragmentObjectShape::BitBinary
                ) {
                    return Err(invalid());
                }
                let root = source
                    .root
                    .fragment_root()
                    .ok_or_else(invalid)?
                    .select_internal_root(resolved)
                    .map_err(|_| invalid())?;
                Ok(RegionSetEtfEncodeOutputSource::Imported(
                    crate::OwnedTerm::from_persistent_map_pair_fragment(root),
                ))
            }
        })
    }

    /// Whether the source uses OTP's aligned referenced iovec payload form.
    ///
    /// # Errors
    /// Rejects malformed binary coordinates or source storage.
    #[doc(hidden)]
    pub fn etf_encode_iovec_scattered(
        &self,
        value: &RegionSetEtfEncodeValue,
    ) -> Result<Option<bool>, RegionSetTermProjectionRejection> {
        self.with_encode_read(value, |read| match read {
            EncodeRead::Resident(term) => term.etf_iovec_scattered_payload(),
            EncodeRead::Persistent(source) => {
                let PersistentRootProjection::Fragment { resolved, .. } =
                    source.root.project().map_err(|_| invalid())?
                else {
                    return Ok(None);
                };
                let resolved = source.object.unwrap_or(resolved);
                let (bit_len, refc, aligned) = source
                    .root
                    .fragment_root()
                    .ok_or_else(invalid)?
                    .joined_binary_observation(resolved)
                    .map_err(|_| invalid())?;
                Ok(Some(
                    bit_len > BINARY_INLINE_BITS_LIMIT && refc.is_some() && aligned,
                ))
            }
        })
    }

    /// Read one immediate integer without retaining a numeric owner.
    ///
    /// # Errors
    /// Rejects invalid coordinates or malformed scalar storage.
    #[doc(hidden)]
    pub fn etf_encode_small(
        &self,
        value: &RegionSetEtfEncodeValue,
    ) -> Result<Option<i64>, RegionSetTermProjectionRejection> {
        self.with_encode_read(value, |source| {
            source.with_scalar(|scalar| {
                Ok(match scalar {
                    SemanticScalar::Small(value) => Some(value.value()),
                    _ => None,
                })
            })
        })
    }

    /// Read a finite float through its existing semantic scalar projection.
    ///
    /// # Errors
    /// Rejects invalid coordinates or malformed scalar storage.
    #[doc(hidden)]
    pub fn etf_encode_float(
        &self,
        value: &RegionSetEtfEncodeValue,
    ) -> Result<Option<f64>, RegionSetTermProjectionRejection> {
        self.with_encode_read(value, |source| {
            source.with_scalar(|scalar| {
                Ok(match scalar {
                    SemanticScalar::Float(value) => Some(f64::from_bits(value.0)),
                    _ => None,
                })
            })
        })
    }

    /// Clone only an atom identity, retaining no graph owner.
    ///
    /// # Errors
    /// Rejects invalid coordinates or malformed scalar storage.
    #[doc(hidden)]
    pub fn etf_encode_atom(
        &self,
        value: &RegionSetEtfEncodeValue,
    ) -> Result<Option<Atom>, RegionSetTermProjectionRejection> {
        self.with_encode_read(value, |source| {
            source.with_scalar(|scalar| match scalar {
                SemanticScalar::Atom(name) => Atom::from_utf8(name.as_bytes())
                    .map(Some)
                    .map_err(|_| invalid()),
                _ => Ok(None),
            })
        })
    }

    /// Read bignum sign and extent without copying its magnitude.
    ///
    /// # Errors
    /// Rejects invalid coordinates or malformed scalar storage.
    #[doc(hidden)]
    pub fn etf_encode_bigint_header(
        &self,
        value: &RegionSetEtfEncodeValue,
    ) -> Result<Option<(FragmentBigIntSign, usize)>, RegionSetTermProjectionRejection> {
        self.with_encode_read(value, |source| {
            source.with_scalar(|scalar| {
                Ok(match scalar {
                    SemanticScalar::BigInt(value) => Some((
                        if value.negative() {
                            FragmentBigIntSign::Negative
                        } else {
                            FragmentBigIntSign::Positive
                        },
                        value.limb_count(),
                    )),
                    _ => None,
                })
            })
        })
    }

    /// Copy one magnitude limb directly from the original descriptor or Fragment.
    ///
    /// # Errors
    /// Rejects invalid coordinates or malformed scalar storage.
    #[doc(hidden)]
    pub fn etf_encode_bigint_limb(
        &self,
        value: &RegionSetEtfEncodeValue,
        index: usize,
    ) -> Result<Option<u64>, RegionSetTermProjectionRejection> {
        self.with_encode_read(value, |source| {
            source.with_scalar(|scalar| {
                Ok(match scalar {
                    SemanticScalar::BigInt(value) => {
                        let limb = value.limb(index);
                        #[cfg(feature = "test-observability")]
                        if limb.is_some() {
                            crate::storage_access_observation::note_etf_bigint_limb_read();
                        }
                        limb
                    }
                    _ => None,
                })
            })
        })
    }

    /// Read up to one machine word of MSB-first binary content.
    ///
    /// # Errors
    /// Rejects invalid coordinates or malformed scalar storage.
    #[doc(hidden)]
    pub fn etf_encode_binary_chunk(
        &self,
        value: &RegionSetEtfEncodeValue,
        start: u64,
    ) -> Result<Option<(u64, u8)>, RegionSetTermProjectionRejection> {
        self.with_encode_read(value, |source| {
            source.with_scalar(|scalar| {
                Ok(match scalar {
                    SemanticScalar::Binary(binary) => {
                        let chunk = binary.chunk_bits(start);
                        #[cfg(feature = "test-observability")]
                        if chunk.is_some() {
                            crate::storage_access_observation::note_etf_binary_chunk_read();
                        }
                        chunk
                    }
                    _ => None,
                })
            })
        })
    }

    /// Compare encoder coordinates with the current synchronous key comparator.
    ///
    /// # Errors
    /// Rejects invalid coordinates or fallible relation scratch reservation.
    #[doc(hidden)]
    pub fn etf_encode_compare(
        &self,
        left: &RegionSetEtfEncodeValue,
        right: &RegionSetEtfEncodeValue,
    ) -> Result<Ordering, RegionSetTermProjectionRejection> {
        self.with_encode_read(left, |left| {
            self.with_encode_read(right, |right| {
                left.with_exact_source(|left| {
                    right.with_exact_source(|right| {
                        exact_equality::encode_order(left, right)
                            .map_err(term_ref::map_live_semantic_rejection)
                    })
                })
            })
        })
    }

    /// Capture the original encode source without admitting another root.
    ///
    /// # Errors
    /// Rejects a word outside this immutable owner reader.
    #[doc(hidden)]
    pub fn etf_encode_source(
        &self,
        word: ExecutionWord,
    ) -> Result<RegionSetEtfEncodeValue, RegionSetTermProjectionRejection> {
        self.with_term_ref(word, |_| ()).map_err(|_| invalid())?;
        Ok(RegionSetEtfEncodeValue {
            place: EncodePlace::Resident(word),
        })
    }

    fn with_encode_read<R>(
        &self,
        value: &RegionSetEtfEncodeValue,
        read: impl FnOnce(EncodeRead<'_>) -> Result<R, RegionSetTermProjectionRejection>,
    ) -> Result<R, RegionSetTermProjectionRejection> {
        match &value.place {
            EncodePlace::Resident(word) => self
                .with_term_ref(*word, |term| read(EncodeRead::Resident(term)))
                .map_err(|_| invalid())?,
            EncodePlace::Persistent {
                anchor,
                route,
                object,
            } => self
                .with_term_ref(*anchor, |term| {
                    let DecodedExecutionWord::External(reference) =
                        anchor.decode().map_err(|_| invalid())?
                    else {
                        return Err(invalid());
                    };
                    let slot = NonZeroU32::new(reference.owner_slot()).ok_or_else(invalid)?;
                    let qualified = term
                        .owner
                        .descriptor_reference_in_source(slot, term.source)
                        .map_err(|_| invalid())?;
                    if qualified.kind != DescriptorRecordKind::HamtMap {
                        return Err(invalid());
                    }
                    let descriptor = term
                        .owner
                        .project_hamt_descriptor_in_source(qualified, term.source)
                        .map_err(|_| invalid())?;
                    let (first, rest) = route.split_first().ok_or_else(invalid)?;
                    let mut root = select_root(&descriptor.store, *first)?;
                    let forest = match &descriptor.semantic {
                        HamtSemanticAuthority::Detached { forest, .. } => Some(forest.as_ref()),
                        HamtSemanticAuthority::Hybrid { .. } => None,
                    };
                    for step in rest {
                        root = select_root(nested_store(root, step.map, forest)?, *step)?;
                    }
                    read(EncodeRead::Persistent(PersistentRead {
                        root,
                        plan: descriptor.semantic_plan(),
                        forest,
                        object: *object,
                    }))
                })
                .map_err(|_| invalid())?,
        }
    }

    /// Classify a retained source coordinate through this exact reader.
    ///
    /// # Errors
    /// Rejects malformed or foreign source progress.
    #[doc(hidden)]
    pub fn etf_encode_class(
        &self,
        value: &RegionSetEtfEncodeValue,
    ) -> Result<LexicalTermClass, RegionSetTermProjectionRejection> {
        self.with_encode_read(value, |read| match read {
            EncodeRead::Resident(term) => term.class(),
            EncodeRead::Persistent(source) => {
                crate::execution_word::persistent_map_store::lexical_term_class(&source)
                    .map_err(term_ref::map_live_semantic_rejection)
            }
        })
    }

    /// Capture a tuple, cons, fun or record child as inert encode progress.
    ///
    /// Cons children use head/tail ordinals zero and one; record children keep
    /// definition order. Map fields use the physical map provider separately.
    ///
    /// # Errors
    /// Rejects malformed storage, an invalid child ordinal or scratch refusal.
    #[doc(hidden)]
    pub fn etf_encode_child(
        &self,
        value: &RegionSetEtfEncodeValue,
        index: usize,
    ) -> Result<RegionSetEtfEncodeValue, RegionSetTermProjectionRejection> {
        self.with_encode_read(value, |read| match read {
            EncodeRead::Resident(term) => {
                let word = match term.class()? {
                    LexicalTermClass::Tuple { .. } => {
                        self.etf_encode_tuple_child(term.word, index)?
                    }
                    LexicalTermClass::ListCell => {
                        let (head, tail) = self.etf_encode_cons(term.word)?.ok_or_else(invalid)?;
                        match index {
                            0 => Some(head),
                            1 => Some(tail),
                            _ => None,
                        }
                    }
                    LexicalTermClass::Function => self.etf_encode_fun_child(term.word, index)?,
                    LexicalTermClass::NativeRecord { .. } => {
                        self.etf_encode_record_child(term.word, index)?
                    }
                    _ => None,
                }
                .ok_or_else(invalid)?;
                Ok(RegionSetEtfEncodeValue::resident(word))
            }
            EncodeRead::Persistent(source) => {
                let SemanticValue::Object(SocketPersistentObject::Fragment { root, resolved }) =
                    source
                        .root_value()
                        .map_err(term_ref::map_live_semantic_rejection)?
                else {
                    return Err(invalid());
                };
                let PersistentRootProjection::Fragment { backing, .. } =
                    root.project().map_err(|_| invalid())?
                else {
                    return Err(invalid());
                };
                let field = if resolved.shape() == FragmentObjectShape::NativeRecord {
                    backing
                        .native_record_projection(resolved)
                        .map_err(|_| invalid())?
                        .value(index)
                        .ok_or_else(invalid)?
                } else {
                    *backing
                        .object_fields(resolved)
                        .map_err(|_| invalid())?
                        .get(index)
                        .ok_or_else(invalid)?
                };
                capture_fragment_field(value, root, field)
            }
        })
    }

    /// Capture the next physical map pair without root admission or replay.
    ///
    /// # Errors
    /// Rejects malformed storage, a foreign cursor or fallible coordinate scratch.
    #[doc(hidden)]
    pub fn etf_encode_map_next(
        &self,
        value: &RegionSetEtfEncodeValue,
        cursor: &mut RegionSetEtfEncodeMapCursor,
    ) -> Result<
        Option<(RegionSetEtfEncodeValue, RegionSetEtfEncodeValue)>,
        RegionSetTermProjectionRejection,
    > {
        self.with_encode_read(value, |read| match read {
            EncodeRead::Resident(term) => {
                if cursor.bound_public_map.is_some() {
                    cursor.bind_public_map(term.word, term.source.ok_or_else(invalid)?.marker())?;
                }
                if let DecodedExecutionWord::Direct(reference) =
                    term.word.decode().map_err(|_| invalid())?
                {
                    let live = term.source.ok_or_else(invalid)?;
                    let (space, start, kind) = live
                        .direct_coordinate(reference, RelocationWordLocation::Root(0))
                        .map_err(|_| invalid())?;
                    if kind == DirectKind::Boxed
                        && let Some(view) = DirectMapAllocationView::at(live, space, start)
                            .map_err(|_| invalid())?
                    {
                        if view.is_private() {
                            return Err(invalid());
                        }
                        cursor.bind_public_map(term.word, live.marker())?;
                        match view.kind() {
                            DirectMapAllocationKind::FlatMap { pair_count } => {
                                let index = match cursor.phase {
                                    MapPhase::Store(PersistentMapSnapshotCheckpoint::Initial) => 0,
                                    MapPhase::Indexed(index) => index,
                                    MapPhase::Complete => return Ok(None),
                                    _ => return Err(invalid()),
                                };
                                if index == pair_count {
                                    cursor.phase = MapPhase::Complete;
                                    return Ok(None);
                                }
                                let semantic = LiveRegionSemanticSource::from_open_source(
                                    term.owner, live, term.word,
                                )
                                .map_err(map_live_semantic_rejection)?;
                                let SemanticValue::Object(LiveSemanticObject::Resident(object)) =
                                    semantic.root_value().map_err(map_live_semantic_rejection)?
                                else {
                                    return Err(invalid());
                                };
                                let value_field =
                                    pair_count.checked_add(index).ok_or_else(invalid)?;
                                let key = semantic
                                    .resident_loader_field_word(object, index)
                                    .map_err(map_live_semantic_rejection)?;
                                let item = semantic
                                    .resident_loader_field_word(object, value_field)
                                    .map_err(map_live_semantic_rejection)?;
                                term.owner
                                    .validate_owner_term_word(key)
                                    .map_err(|_| invalid())?;
                                term.owner
                                    .validate_owner_term_word(item)
                                    .map_err(|_| invalid())?;
                                cursor.phase = MapPhase::Indexed(index + 1);
                                return Ok(Some((
                                    RegionSetEtfEncodeValue::resident(key),
                                    RegionSetEtfEncodeValue::resident(item),
                                )));
                            }
                            DirectMapAllocationKind::HamtHead { map_size, .. } => {
                                if matches!(cursor.phase, MapPhase::Complete) {
                                    return Ok(None);
                                }
                                if matches!(
                                    cursor.phase,
                                    MapPhase::Store(PersistentMapSnapshotCheckpoint::Initial)
                                ) {
                                    cursor.direct_hamt =
                                        Some(DirectHamtPairCursor::new_reverse(map_size));
                                    cursor.phase = MapPhase::DirectHamt;
                                }
                                if !matches!(cursor.phase, MapPhase::DirectHamt) {
                                    return Err(invalid());
                                }
                                let root = DirectHamtNodeRef::Process {
                                    space,
                                    start,
                                    kind: view.kind(),
                                };
                                let selected = cursor
                                    .direct_hamt
                                    .as_mut()
                                    .ok_or_else(invalid)?
                                    .next_pair(live, root)
                                    .map_err(|_| invalid())?;
                                let Some([key, item]) = selected else {
                                    cursor.phase = MapPhase::Complete;
                                    cursor.direct_hamt = None;
                                    return Ok(None);
                                };
                                term.owner
                                    .validate_owner_term_word(key)
                                    .map_err(|_| invalid())?;
                                term.owner
                                    .validate_owner_term_word(item)
                                    .map_err(|_| invalid())?;
                                cursor.entered_internal_bitmaps = cursor
                                    .direct_hamt
                                    .as_mut()
                                    .ok_or_else(invalid)?
                                    .take_internal_bitmap_work();
                                return Ok(Some((
                                    RegionSetEtfEncodeValue::resident(key),
                                    RegionSetEtfEncodeValue::resident(item),
                                )));
                            }
                            DirectMapAllocationKind::Bitmap { .. }
                            | DirectMapAllocationKind::Leaf
                            | DirectMapAllocationKind::Collision { .. } => return Err(invalid()),
                        }
                    }
                }
                if let DecodedExecutionWord::External(reference) =
                    term.word.decode().map_err(|_| invalid())?
                {
                    let slot = NonZeroU32::new(reference.owner_slot()).ok_or_else(invalid)?;
                    let qualified = term
                        .owner
                        .descriptor_reference_in_source(slot, term.source)
                        .map_err(|_| invalid())?;
                    if qualified.kind == DescriptorRecordKind::ResidentLiteralArea {
                        let live = term.source.ok_or_else(invalid)?;
                        let location = RelocationWordLocation::Root(0);
                        let (binding, area) = live
                            .literal_area_binding(reference, location)
                            .map_err(|_| invalid())?;
                        let resolved = area.resolve_external_root(reference).ok_or_else(invalid)?;
                        let kind = LiteralAreaMapAllocationView::public_value_kind(
                            live, reference, location,
                        )
                        .map_err(|_| invalid())?
                        .ok_or_else(invalid)?;
                        let map = LiteralAreaMapAllocationView::at(live, reference, kind, location)
                            .map_err(|_| invalid())?;
                        if map.generation() != binding.generation {
                            return Err(invalid());
                        }
                        cursor.bind_public_map(term.word, live.marker())?;
                        match kind {
                            DirectMapAllocationKind::HamtHead { map_size, .. } => {
                                if matches!(cursor.phase, MapPhase::Complete) {
                                    return Ok(None);
                                }
                                if matches!(
                                    cursor.phase,
                                    MapPhase::Store(PersistentMapSnapshotCheckpoint::Initial)
                                ) {
                                    cursor.direct_hamt =
                                        Some(DirectHamtPairCursor::new_reverse(map_size));
                                    cursor.phase = MapPhase::DirectHamt;
                                }
                                if !matches!(cursor.phase, MapPhase::DirectHamt) {
                                    return Err(invalid());
                                }
                                let root = DirectHamtNodeRef::LiteralArea {
                                    reference,
                                    generation: binding.generation,
                                    kind,
                                };
                                let selected = cursor
                                    .direct_hamt
                                    .as_mut()
                                    .ok_or_else(invalid)?
                                    .next_pair(live, root)
                                    .map_err(|_| invalid())?;
                                let Some([key, item]) = selected else {
                                    cursor.phase = MapPhase::Complete;
                                    cursor.direct_hamt = None;
                                    return Ok(None);
                                };
                                term.owner
                                    .validate_owner_term_word(key)
                                    .map_err(|_| invalid())?;
                                term.owner
                                    .validate_owner_term_word(item)
                                    .map_err(|_| invalid())?;
                                cursor.entered_internal_bitmaps = cursor
                                    .direct_hamt
                                    .as_mut()
                                    .ok_or_else(invalid)?
                                    .take_internal_bitmap_work();
                                return Ok(Some((
                                    RegionSetEtfEncodeValue::resident(key),
                                    RegionSetEtfEncodeValue::resident(item),
                                )));
                            }
                            DirectMapAllocationKind::FlatMap { pair_count } => {
                                let index = match cursor.phase {
                                    MapPhase::Store(PersistentMapSnapshotCheckpoint::Initial) => 0,
                                    MapPhase::Indexed(index) => index,
                                    MapPhase::Complete => return Ok(None),
                                    _ => return Err(invalid()),
                                };
                                if resolved.shape() != FragmentObjectShape::FlatMap {
                                    return Err(invalid());
                                }
                                if index == pair_count {
                                    cursor.phase = MapPhase::Complete;
                                    return Ok(None);
                                }
                                let key_tuple_word =
                                    match map.field_at(2, location).map_err(|_| invalid())? {
                                        Some(LiteralAreaMapAllocationField::PublicValue {
                                            value,
                                        }) => value,
                                        _ => return Err(invalid()),
                                    };
                                let DecodedExecutionWord::External(key_tuple_reference) =
                                    key_tuple_word.decode().map_err(|_| invalid())?
                                else {
                                    return Err(invalid());
                                };
                                let keys =
                                    LiteralAreaObjectView::at(live, key_tuple_reference, location)
                                        .map_err(|_| invalid())?;
                                if keys.generation() != binding.generation
                                    || keys.shape() != FragmentObjectShape::Tuple
                                    || keys.physical_words()
                                        != pair_count.checked_add(1).ok_or_else(invalid)?
                                {
                                    return Err(invalid());
                                }
                                let order = area
                                    .module_literal_map_lineage()
                                    .and_then(|lineage| lineage.flat_order(resolved));
                                if order.is_some_and(|order| order.len() != pair_count) {
                                    return Err(invalid());
                                }
                                let physical = order.map_or(index, |order| order[index]);
                                if physical >= pair_count {
                                    return Err(invalid());
                                }
                                let key_word = keys
                                    .words()
                                    .get(physical + 1)
                                    .copied()
                                    .ok_or_else(invalid)?;
                                let key = keys
                                    .execution_value(key_word, location)
                                    .map_err(|_| invalid())?;
                                let item = match map
                                    .field_at(
                                        physical.checked_add(3).ok_or_else(invalid)?,
                                        location,
                                    )
                                    .map_err(|_| invalid())?
                                {
                                    Some(LiteralAreaMapAllocationField::PublicValue { value }) => {
                                        value
                                    }
                                    _ => return Err(invalid()),
                                };
                                term.owner
                                    .validate_owner_term_word(key)
                                    .map_err(|_| invalid())?;
                                term.owner
                                    .validate_owner_term_word(item)
                                    .map_err(|_| invalid())?;
                                cursor.phase = MapPhase::Indexed(index + 1);
                                return Ok(Some((
                                    RegionSetEtfEncodeValue::resident(key),
                                    RegionSetEtfEncodeValue::resident(item),
                                )));
                            }
                            _ => return Err(invalid()),
                        }
                    }
                    if qualified.kind == DescriptorRecordKind::HamtMap {
                        let descriptor = term
                            .owner
                            .project_hamt_descriptor_in_source(qualified, term.source)
                            .map_err(|_| invalid())?;
                        return resident_hamt_next(self, &term, descriptor, value, cursor);
                    }
                }
                match term.external_descriptor()?.ok_or_else(invalid)? {
                    ResidentDescriptorView::FlatMap(map) => {
                        let index = match cursor.phase {
                            MapPhase::Store(PersistentMapSnapshotCheckpoint::Initial) => 0,
                            MapPhase::Indexed(index) => index,
                            MapPhase::Complete => return Ok(None),
                            _ => return Err(invalid()),
                        };
                        if index == map.pair_count {
                            cursor.phase = MapPhase::Complete;
                            return Ok(None);
                        }
                        let pair = (
                            map.children
                                .slots
                                .get(index * 2)
                                .copied()
                                .ok_or_else(invalid)?,
                            map.children
                                .slots
                                .get(index * 2 + 1)
                                .copied()
                                .ok_or_else(invalid)?,
                        );
                        cursor.phase = MapPhase::Indexed(index + 1);
                        Ok(Some((
                            RegionSetEtfEncodeValue::resident(pair.0),
                            RegionSetEtfEncodeValue::resident(pair.1),
                        )))
                    }
                    _ => Err(invalid()),
                }
            }
            EncodeRead::Persistent(source) => {
                if cursor.bound_public_map.is_some() {
                    return Err(invalid());
                }
                let SemanticValue::Object(object) = source
                    .root_value()
                    .map_err(term_ref::map_live_semantic_rejection)?
                else {
                    return Err(invalid());
                };
                match object {
                    SocketPersistentObject::Map(store) => {
                        if matches!(cursor.phase, MapPhase::Complete) {
                            return Ok(None);
                        }
                        let pair = store_next(value, store, source.object, cursor)?;
                        if pair.is_none() {
                            cursor.phase = MapPhase::Complete;
                        }
                        Ok(pair)
                    }
                    SocketPersistentObject::Fragment { root, resolved } => {
                        if let Some(forest) = source.forest
                            && let Some(store) = forest
                                .borrowed_fragment_map_store(root, resolved)
                                .map_err(|_| invalid())?
                        {
                            let pair = store_next(value, store, Some(resolved), cursor)?;
                            if pair.is_none() {
                                cursor.phase = MapPhase::Complete;
                            }
                            return Ok(pair);
                        }
                        let index = match cursor.phase {
                            MapPhase::Store(PersistentMapSnapshotCheckpoint::Initial) => 0,
                            MapPhase::Indexed(index) => index,
                            MapPhase::Complete => return Ok(None),
                            _ => return Err(invalid()),
                        };
                        let PersistentRootProjection::Fragment { backing, .. } =
                            root.project().map_err(|_| invalid())?
                        else {
                            return Err(invalid());
                        };
                        let map = backing
                            .structural_map_projection(resolved)
                            .map_err(|_| invalid())?;
                        if index == map.pair_count() {
                            cursor.phase = MapPhase::Complete;
                            return Ok(None);
                        }
                        // An ownerless Fragment may retain only its original
                        // pair array after a prepared HAMT retires. That array
                        // is the physical provider; a canonical semantic
                        // schedule must not manufacture a different walk.
                        let physical = root
                            .fragment_root()
                            .and_then(|root| root.module_literal_map_lineage())
                            .and_then(|lineage| lineage.flat_order(resolved))
                            .map_or(Some(index), |order| order.get(index).copied())
                            .ok_or_else(invalid)?;
                        let (key, item) = map.pair(physical).ok_or_else(invalid)?;
                        let pair = (
                            capture_fragment_field(value, root, key)?,
                            capture_fragment_field(value, root, item)?,
                        );
                        cursor.phase = MapPhase::Indexed(index + 1);
                        Ok(Some(pair))
                    }
                }
            }
        })
    }
}

impl RegionSetTermRef<'_> {
    /// Run synchronous ETF sizing through the original immutable owner.
    ///
    /// The callback receives no heap mutation authority. Its source coordinate
    /// is inert and must not be retained after this synchronous read.
    ///
    /// # Errors
    /// Rejects malformed source storage before the callback begins.
    #[doc(hidden)]
    pub fn with_etf_encode_reader<R>(
        &self,
        read: impl for<'loan> FnOnce(&RegionSetTermReadLoan<'loan>, RegionSetEtfEncodeValue) -> R,
    ) -> Result<R, RegionSetTermProjectionRejection> {
        self.owner.with_owner_term_read_loan(|reader| {
            let source = reader.etf_encode_source(self.word)?;
            Ok(read(reader, source))
        })
    }
}
