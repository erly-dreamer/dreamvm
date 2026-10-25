//! Resident children for copied Store maps and borrowed persistent values.
//!
//! Child sources join the original multi-source transaction. The caller
//! writes the canonical resident map graph after preparing every child.

use super::*;

impl RegionSetOwner {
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
