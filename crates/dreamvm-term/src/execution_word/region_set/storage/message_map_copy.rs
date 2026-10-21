//! Resident children for copied Message maps and borrowed persistent values.
//!
//! Child sources join the original multi-source transaction. A large map uses
//! the same resident HAMT origins as flat-map promotion, so later lookup and
//! update select the admitted process words instead of importing Store roots.

use super::*;

/// Rows arrive in exact BEAM key order, with the original canonical hashes.
/// Slot order therefore supplies comparison only while sealing this overlay;
/// ordinary queries use the existing owner-qualified token semantics.
struct CopiedMapTokenOrder;

impl CopiedMapTokenOrder {
    fn rank(token: &ResidentMapOriginToken) -> u32 {
        let DecodedExecutionWord::External(reference) = token
            .word
            .decode()
            .expect("a prepared map-copy token is a valid execution word")
        else {
            unreachable!("a prepared map-copy token is external");
        };
        reference.owner_slot()
    }
}

impl KeySemantics<ResidentMapOriginToken> for CopiedMapTokenOrder {
    type Error = core::convert::Infallible;
    type Workspace = ();

    fn strict_eq(
        &self,
        left: &ResidentMapOriginToken,
        right: &ResidentMapOriginToken,
        (): &mut (),
    ) -> Result<bool, Self::Error> {
        Ok(left == right)
    }

    fn compare(
        &self,
        left: &ResidentMapOriginToken,
        right: &ResidentMapOriginToken,
        (): &mut (),
    ) -> Result<Ordering, Self::Error> {
        Ok(Self::rank(left).cmp(&Self::rank(right)))
    }
}

impl BulkKeySemantics<ResidentMapOriginToken> for CopiedMapTokenOrder {
    fn strict_total_compare(
        &self,
        left: &ResidentMapOriginToken,
        right: &ResidentMapOriginToken,
        workspace: &mut (),
    ) -> Result<Ordering, Self::Error> {
        self.compare(left, right, workspace)
    }
}

impl RegionSetOwner {
    pub(super) fn prepare_copied_map_records(
        &self,
        lease: &SchedulerTermLease,
        destination: &FragmentHeapCopyDestination,
        store: Arc<PersistentMapStore>,
        map_slot: usize,
        sources: &mut Vec<FragmentHeapCopySource>,
        persistent_value: Option<&Arc<PersistentTermValueSource>>,
    ) -> Result<Vec<PreparedFragmentDescriptor>, FragmentHeapCopyRejection> {
        let rows = store
            .materialize_resident_copy_rows()
            .map_err(FragmentHeapCopyRejection::MapSemantics)?;
        let mut prepared = Vec::new();
        prepared
            .try_reserve_exact(rows.len())
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        for (hash, key, value) in rows {
            let key =
                self.prepare_copied_map_field(lease, destination, key, sources, persistent_value)?;
            let value = self.prepare_copied_map_field(
                lease,
                destination,
                value,
                sources,
                persistent_value,
            )?;
            prepared.push((hash, key, value));
        }
        Self::prepare_copied_map_records_from_rows(lease, map_slot, prepared)
    }

    pub(super) fn prepare_copied_map_records_from_rows(
        lease: &SchedulerTermLease,
        map_slot: usize,
        rows: PreparedCopiedMapRows,
    ) -> Result<Vec<PreparedFragmentDescriptor>, FragmentHeapCopyRejection> {
        const FLAT_MAP_LIMIT: usize = 32;
        let count = rows.len();
        let large = count > FLAT_MAP_LIMIT;
        let record_count = if large { count.checked_add(1) } else { Some(1) }
            .ok_or(FragmentHeapCopyRejection::Capacity)?;
        map_slot
            .checked_add(record_count)
            .filter(|end| *end <= MAX_EXECUTION_EXTERNAL_OWNER_SLOT as usize)
            .ok_or(FragmentHeapCopyRejection::Capacity)?;
        let mut records = Vec::new();
        records
            .try_reserve_exact(record_count)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        if !has_exact_capacity(&records, record_count) {
            return Err(FragmentHeapCopyRejection::Allocation);
        }
        let mut fields = Vec::new();
        let field_count = count
            .checked_mul(2)
            .ok_or(FragmentHeapCopyRejection::Capacity)?;
        fields
            .try_reserve_exact(field_count)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        if !has_exact_capacity(&fields, field_count) {
            return Err(FragmentHeapCopyRejection::Allocation);
        }
        let mut routes = Vec::new();
        if large {
            routes
                .try_reserve_exact(count)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        }
        for (pair, (hash, key, value)) in rows.into_iter().enumerate() {
            fields.push(key);
            fields.push(value);
            if large {
                let origin_slot = map_slot
                    .checked_add(pair)
                    .and_then(|index| index.checked_add(2))
                    .and_then(|index| u32::try_from(index).ok())
                    .ok_or(FragmentHeapCopyRejection::Capacity)?;
                let token = |role: ResidentMapOriginRole| {
                    ExecutionWord::external(ExternalKind::Boxed, origin_slot, role.offset())
                        .map(|word| ResidentMapOriginToken {
                            word,
                            generation: DescriptorSlotGeneration::INITIAL,
                        })
                        .map_err(|_| FragmentHeapCopyRejection::InvalidReference)
                };
                routes.push(PreplannedRow::new(
                    hash,
                    token(ResidentMapOriginRole::Key)?,
                    token(ResidentMapOriginRole::Value)?,
                ));
            }
        }
        if large {
            let overlay = OtpHamtMap::build_preplanned(routes, &CopiedMapTokenOrder, &mut ())
                .map_err(|failure| {
                    let (cause, _) = failure.into_parts();
                    FragmentHeapCopyRejection::MapSemantics(map_overlay_query_rejection(cause))
                })?;
            if overlay.len() != count {
                return Err(FragmentHeapCopyRejection::InvalidReference);
            }
            let empty = Arc::new(PersistentMapStore::new_hamt_dynamic(
                lease.vm_identity_domain(),
            ));
            let forest = PersistentSemanticForest::from_store(Arc::clone(&empty))
                .map_err(FragmentHeapCopyRejection::MapSemantics)?;
            records.push(PreparedFragmentDescriptor::CopiedHamt {
                descriptor: HamtDescriptor::relocated(
                    empty,
                    HamtSemanticAuthority::Hybrid {
                        plan: Arc::clone(forest.semantic_plan()),
                    },
                    Arc::new(ResidentMapOriginOverlay::changed(overlay)),
                    BinaryLeaseGeneration::Young,
                ),
                origins: count,
            });
            for pair in fields.chunks_exact(2) {
                records.push(PreparedFragmentDescriptor::CopiedMapOrigin([
                    pair[0], pair[1],
                ]));
            }
        } else {
            let mut destination_children = Vec::new();
            destination_children
                .try_reserve_exact(field_count)
                .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
            if !has_exact_capacity(&destination_children, field_count) {
                return Err(FragmentHeapCopyRejection::Allocation);
            }
            records.push(PreparedFragmentDescriptor::CopiedFlatMap(
                PreparedCopiedFlatMap {
                    fields: finish_exact_box(fields, field_count)
                        .map_err(|_| FragmentHeapCopyRejection::Allocation)?,
                    destination_children,
                },
            ));
        }
        Ok(records)
    }

    pub(super) fn prepare_copied_map_field(
        &self,
        lease: &SchedulerTermLease,
        destination: &FragmentHeapCopyDestination,
        root: PersistentMapPairRoot,
        sources: &mut Vec<FragmentHeapCopySource>,
        persistent_value: Option<&Arc<PersistentTermValueSource>>,
    ) -> Result<PreparedCopiedMapField, FragmentHeapCopyRejection> {
        let term = match root {
            PersistentMapPairRoot::Inline(value) => {
                let word = if let Some(value) = value.as_small() {
                    ExecutionWord::small(value)
                } else if let Some(atom) = value.as_atom() {
                    let index = crate::atom_registry::try_intern_atom(atom)
                        .map_err(|_| FragmentHeapCopyRejection::Capacity)?;
                    ExecutionWord::atom(index.index())
                } else if value.is_empty_tuple() {
                    Ok(ExecutionWord::empty_tuple())
                } else if value.is_nil() {
                    Ok(ExecutionWord::nil())
                } else {
                    return Err(FragmentHeapCopyRejection::InvalidReference);
                }
                .map_err(|_| FragmentHeapCopyRejection::InvalidReference)?;
                return Ok(PreparedCopiedMapField::Inline(word));
            }
            PersistentMapPairRoot::Fragment(root) => {
                OwnedTerm::from_persistent_map_pair_fragment(root)
            }
            PersistentMapPairRoot::NestedMap(edge) => {
                let (fragment, _) = seal_nested_store_owned_fragment(lease, &edge)
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
                fragment
                    .into_detached_root(0)
                    .map_err(|_| FragmentHeapCopyRejection::InvalidRoot)?
                    .into_owned()
                    .map_err(|_| FragmentHeapCopyRejection::Allocation)?
            }
        };
        let mut terms = Vec::new();
        terms
            .try_reserve_exact(1)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        terms.push(term);
        let (roles, shared) = OwnedTerm::prepare_same_vm_process_import_batch(
            terms,
            |_| -> Result<AtomIndex, core::convert::Infallible> {
                unreachable!("a selected compound map field is not a portable atom")
            },
        )
        .map_err(|rejection| match rejection {
            OwnedTermImportBatchPreparationRejection::Storage => {
                FragmentHeapCopyRejection::Allocation
            }
            _ => FragmentHeapCopyRejection::InvalidReference,
        })?
        .into_import_parts();
        if !matches!(
            roles.as_ref(),
            [PreparedOwnedTermImportRole::SharedRoot { source: 0, root: 0 }]
        ) || shared.len() != 1
        {
            return Err(FragmentHeapCopyRejection::InvalidRoot);
        }
        sources
            .try_reserve(1)
            .map_err(|_| FragmentHeapCopyRejection::Allocation)?;
        let (_, binding) = self
            .begin_fragment_heap_copy(lease)
            .map_err(FragmentHeapCopyRejection::TermDomain)?;
        let mut source = shared
            .into_vec()
            .pop()
            .ok_or(FragmentHeapCopyRejection::InvalidRoot)?;
        if let Some(value) = persistent_value
            && !source.qualify_persistent_value_source(value)
        {
            return Err(FragmentHeapCopyRejection::InvalidReference);
        }
        let source = source
            .into_import_heap_copy_transit(binding)
            .into_heap_copy_source(destination)
            .map_err(|failure| {
                if failure.retirement_panicked {
                    FragmentHeapCopyRejection::PreparationPanicked
                } else {
                    FragmentHeapCopyRejection::Admission(failure.rejection)
                }
            })?;
        let ordinal = sources.len();
        sources.push(source);
        // The source is registered before this fallible projection. Map-only
        // roots name their actual locus, independently of caller export roles.
        let root = sources[ordinal]
            .resolve_root(0)
            .map_err(|_| FragmentHeapCopyRejection::InvalidRoot)?;
        Ok(PreparedCopiedMapField::Source {
            source: ordinal,
            root,
        })
    }
}
