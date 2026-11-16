//! Selected-send fee facts collected during the existing detach discovery.

use super::*;
use crate::ResidentLiteralAreaAdmissionRejection;

const COPY_FEE_WORD_LIMIT: usize = 256_000;

/// Copy purpose of one original selected-send role.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedSendCopyRole {
    /// The sent value uses OTP's literal-optimized copy.
    PayloadLitopt,
    /// A sequence-token label uses ordinary copy semantics.
    Ordinary,
    /// A duplicate retained only for tracing contributes no send-copy fee.
    Ignore,
}

/// Why provisional literal eligibility cannot authorize final publication.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedSendLiteralAdmissionFailure {
    /// A source closed admission. Prepare a real owning replacement first.
    NeedsReprice,
    /// The existing Area admission counter cannot represent another claim.
    CounterOverflow,
}

/// Temporary literal admissions held only by the nonyielding publication tail.
///
/// Drop this after the accepted message joins ordered release inventory, or
/// before returning any refusal. It must never be parked in a send holder or
/// retained by a queued message.
#[doc(hidden)]
#[must_use]
pub struct SelectedSendLiteralClaims<'observation> {
    claims: &'observation mut Vec<ResidentLiteralAreaAdmission>,
}

impl Drop for SelectedSendLiteralClaims<'_> {
    fn drop(&mut self) {
        self.claims.clear();
    }
}

/// Completed occurrence-expanded copy fees and provisional original Areas.
///
/// These capped fee quantities do not describe construction space. Eligibility
/// is observed without retaining admissions. A publisher must acquire the
/// temporary final claims after reserving all publication storage.
#[doc(hidden)]
pub struct SelectedSendCopyObservation {
    roles: Vec<SelectedSendCopyRole>,
    words: Vec<usize>,
    areas: DetachMap<usize, ResidentLiteralArea>,
    needs_reprice: bool,
    claim_storage: Vec<ResidentLiteralAreaAdmission>,
}

impl SelectedSendCopyObservation {
    /// Whether final admission has invalidated this entire observation.
    /// False still requires the final provisional-Area admission check.
    #[must_use]
    pub fn requires_reprice(&self) -> bool {
        self.needs_reprice
    }

    /// Whether this observation still owns original literal Areas or claims.
    /// Owner-free fee metadata may retire without dropping an Area's payloads.
    #[doc(hidden)]
    #[must_use]
    #[inline]
    pub fn retains_literal_area_owners(&self) -> bool {
        !self.areas.is_empty() || !self.claim_storage.is_empty()
    }

    /// Fee words for an original role, capped only at the maximum send debit.
    #[must_use]
    pub fn role_words(&self, role: usize) -> Option<usize> {
        (!self.needs_reprice)
            .then(|| self.words.get(role).copied())
            .flatten()
    }

    /// Admit every still-borrowed original Area for an atomic publication.
    ///
    /// No partial claims survive an error. Once eligibility changes, the old
    /// output and its old fee remain unusable until owning preparation replaces
    /// them. Repeated retries cannot revive the old literal decision.
    ///
    /// # Errors
    /// Returns `NeedsReprice` when any original Area has closed admission, or
    /// `CounterOverflow` when its admission count cannot grow.
    pub fn try_admit_literal_areas(
        &mut self,
    ) -> Result<SelectedSendLiteralClaims<'_>, SelectedSendLiteralAdmissionFailure> {
        if self.needs_reprice {
            return Err(SelectedSendLiteralAdmissionFailure::NeedsReprice);
        }
        // Discovery reserves these empty seats before any publication lock.
        debug_assert!(self.claim_storage.is_empty());
        debug_assert!(self.claim_storage.capacity() >= self.areas.len());
        for area in self.areas.values() {
            match area.try_admit() {
                Ok(claim) => self.claim_storage.push(claim),
                Err(ResidentLiteralAreaAdmissionRejection::CounterOverflow) => {
                    self.claim_storage.clear();
                    return Err(SelectedSendLiteralAdmissionFailure::CounterOverflow);
                }
                Err(_) => {
                    self.needs_reprice = true;
                    self.claim_storage.clear();
                    return Err(SelectedSendLiteralAdmissionFailure::NeedsReprice);
                }
            }
        }
        Ok(SelectedSendLiteralClaims {
            claims: &mut self.claim_storage,
        })
    }

    pub(super) fn new(
        roles: Vec<SelectedSendCopyRole>,
    ) -> Result<Self, RegionSetFragmentDetachRejection> {
        let mut words = Vec::new();
        words
            .try_reserve_exact(roles.len())
            .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
        words.resize(roles.len(), 0);
        Ok(Self {
            roles,
            words,
            areas: DetachMap::with_hasher_in(Default::default(), capture_allocator()),
            needs_reprice: false,
            claim_storage: Vec::new(),
        })
    }

    fn retain_area(
        &mut self,
        area: &ResidentLiteralArea,
    ) -> Result<bool, RegionSetFragmentDetachRejection> {
        let identity = area.admission_identity();
        if let Some(retained) = self.areas.get(&identity) {
            return Ok(retained.is_live());
        }
        self.areas
            .try_reserve(1)
            .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
        self.claim_storage
            .try_reserve(self.areas.len() + 1)
            .map_err(|_| RegionSetFragmentDetachRejection::AllocationFailure)?;
        let live = area.is_live();
        self.needs_reprice |= !live;
        self.areas.insert(identity, area.clone());
        Ok(live)
    }
}

#[derive(Clone, Copy)]
pub(super) struct CopyNode {
    plain: usize,
    litopt: usize,
    literal: bool,
    pub(super) complete: bool,
}

impl CopyNode {
    fn add(&mut self, child: Self) {
        self.plain = self
            .plain
            .saturating_add(child.plain)
            .min(COPY_FEE_WORD_LIMIT);
        if !self.literal {
            self.litopt = self
                .litopt
                .saturating_add(child.litopt)
                .min(COPY_FEE_WORD_LIMIT);
        }
    }
}

/// Add one occurrence, including an already completed shared child. Active
/// ancestors cannot recur in a valid immutable BEAM value graph.
pub(super) fn add_occurrence(
    traversal: &mut RegionSetDetachTraversal,
    path: RegionSetDetachSourcePath,
    subtotal: CopyNode,
) -> Result<(), RegionSetFragmentDetachRejection> {
    if !subtotal.complete {
        return Err(RegionSetFragmentDetachRejection::OwnerStorageInvariant);
    }
    match path {
        RegionSetDetachSourcePath::Field { parent, .. } => {
            traversal.nodes[parent]
                .copy
                .as_mut()
                .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?
                .add(subtotal);
        }
        RegionSetDetachSourcePath::Root(role) => {
            let observation = traversal
                .copy
                .as_mut()
                .ok_or(RegionSetFragmentDetachRejection::OwnerStorageInvariant)?;
            observation.words[role] = match observation.roles[role] {
                SelectedSendCopyRole::PayloadLitopt => subtotal.litopt,
                SelectedSendCopyRole::Ordinary => subtotal.plain,
                SelectedSendCopyRole::Ignore => 0,
            };
        }
    }
    Ok(())
}

pub(super) fn begin_node(
    source_view: RegionSetDetachSource<'_, '_>,
    node: &RegionSetDetachNode,
    observation: &mut SelectedSendCopyObservation,
) -> Result<CopyNode, RegionSetFragmentDetachRejection> {
    let invalid = || RegionSetFragmentDetachRejection::OwnerStorageInvariant;
    if let RegionSetDetachSource::Original(source) = source_view {
        let (shell, global_fun, origin) = source.selected_copy_facts(node)?;
        // Permanent fun semantics do not remove the original carrier's
        // physical Area dependency while unchanged owned input is retained.
        let area_literal = if let Some(origin) = origin.filter(|origin| origin.borrowable) {
            let area = origin.origin.resident_area().ok_or_else(invalid)?;
            observation.retain_area(&area)?
        } else {
            false
        };
        let literal = global_fun || area_literal;
        let shell = shell.min(COPY_FEE_WORD_LIMIT);
        return Ok(CopyNode {
            plain: shell,
            litopt: if literal { 0 } else { shell },
            literal,
            complete: node.field_count == 0,
        });
    }
    let RegionSetDetachSource::Resident(source) = source_view else {
        return Err(invalid());
    };
    let mut literal = false;
    let shell = match node.coordinate {
        RegionSetDetachCoordinate::LocalPid { .. } => 0,
        RegionSetDetachCoordinate::Direct { space, index } => {
            if let Some(map) =
                DirectMapAllocationView::at(source, space, index).map_err(|_| invalid())?
            {
                usize::try_from(map.semantic_words())
                    .map_err(|_| RegionSetFragmentDetachRejection::Capacity)?
            } else if matches!(
                node.shape,
                FragmentObjectShape::Binary | FragmentObjectShape::BitBinary
            ) {
                let window = detach_direct_plan(source, space, index)?
                    .binary_window
                    .ok_or_else(invalid)?;
                if window.lease.is_some() {
                    ERL_REFC_BITS_WORDS
                } else {
                    2 + usize::try_from(window.bit_len)
                        .map_err(|_| invalid())?
                        .div_ceil(64)
                }
            } else if node.shape == FragmentObjectShape::Ref {
                let header = LiveRegionSemanticSource::direct_header(source, space, index)
                    .map_err(|_| invalid())?;
                source
                    .direct_ref_payload(space, index, header)
                    .map_err(|_| invalid())?
                    .semantic_words()
            } else if node.shape == FragmentObjectShape::BigInt {
                let header = LiveRegionSemanticSource::direct_header(source, space, index)
                    .map_err(|_| invalid())?;
                source
                    .direct_bigint_view(space, index, header)
                    .map_err(|_| invalid())?
                    .semantic_words()
            } else {
                node.fragment_span
            }
        }
        RegionSetDetachCoordinate::Descriptor {
            slot_index,
            slot_generation,
            ..
        } => {
            let (slot, plan, record) = source.record_pointer(slot_index).map_err(|_| invalid())?;
            if slot.generation != slot_generation {
                return Err(invalid());
            }
            match plan.kind {
                DescriptorRecordKind::ResidentLiteralArea => {
                    let location = RelocationWordLocation::Root(0);
                    let (reference, private_kind) = match node.selection {
                        RegionSetDetachSelection::Resident(word) => {
                            let DecodedExecutionWord::External(reference) =
                                word.decode().map_err(|_| invalid())?
                            else {
                                return Err(invalid());
                            };
                            (reference, None)
                        }
                        RegionSetDetachSelection::PrivateMap(
                            DirectMapAllocationLink::LiteralArea {
                                reference, kind, ..
                            },
                        ) => (reference, Some(kind)),
                        _ => return Err(invalid()),
                    };
                    let (_, area) = if let Some(kind) = private_kind {
                        source.literal_area_map_binding(reference, kind, location)
                    } else {
                        source.literal_area_binding(reference, location)
                    }
                    .map_err(|_| invalid())?;
                    literal = observation.retain_area(area)?;
                    let kind = match private_kind {
                        Some(kind) => Some(kind),
                        None => LiteralAreaMapAllocationView::public_root_kind(
                            source, reference, location,
                        )
                        .map_err(|_| invalid())?,
                    };
                    if let Some(kind) = kind {
                        usize::try_from(
                            LiteralAreaMapAllocationView::at(source, reference, kind, location)
                                .map_err(|_| invalid())?
                                .semantic_words()
                                .map_err(|_| invalid())?,
                        )
                        .map_err(|_| invalid())?
                    } else {
                        let root = area.resolve_external_root(reference).ok_or_else(invalid)?;
                        let edge = area.select_internal_root(root).ok_or_else(invalid)?;
                        fragment_shell(node, &edge, root)?
                    }
                }
                DescriptorRecordKind::ResidentRef => {
                    usize::try_from(record.reference().identity.beam_heap_words())
                        .map_err(|_| invalid())?
                }
                DescriptorRecordKind::ResidentPid => {
                    usize::try_from(record.pid().identity.beam_heap_words())
                        .map_err(|_| invalid())?
                }
                DescriptorRecordKind::ResidentPort => {
                    usize::try_from(record.port().identity.beam_heap_words())
                        .map_err(|_| invalid())?
                }
                DescriptorRecordKind::ResidentMagicRef | DescriptorRecordKind::ResidentResource => {
                    ERTS_MAGIC_REF_WORDS
                }
                DescriptorRecordKind::ResidentFun => {
                    literal = record.fun().carrier == FunCarrier::GlobalExport;
                    record
                        .fun()
                        .carrier
                        .literal_copy()
                        .heap_words(record.fun().children.len())
                        .ok_or_else(invalid)?
                }
                DescriptorRecordKind::ResidentNativeRecord => {
                    record.native_record().field_count() + RECORD_INST_HEADER_WORDS
                }
                _ => return Err(invalid()),
            }
        }
        _ => return Err(invalid()),
    };
    let shell = shell.min(COPY_FEE_WORD_LIMIT);
    Ok(CopyNode {
        plain: shell,
        litopt: if literal { 0 } else { shell },
        literal,
        complete: node.field_count == 0,
    })
}

fn fragment_shell(
    node: &RegionSetDetachNode,
    edge: &SharedFragmentRoot,
    root: ResolvedFragmentRoot,
) -> Result<usize, RegionSetFragmentDetachRejection> {
    let invalid = || RegionSetFragmentDetachRejection::OwnerStorageInvariant;
    Ok(match node.shape {
        FragmentObjectShape::Binary | FragmentObjectShape::BitBinary => usize::try_from(
            edge.joined_binary_semantic_view(root)
                .map_err(|_| invalid())?
                .flat_copy_words(),
        )
        .map_err(|_| invalid())?,
        FragmentObjectShape::Fun => {
            let (backing, _) = edge.projection().map_err(|_| invalid())?;
            let fun = backing.fun_projection(root).map_err(|_| invalid())?;
            fun.carrier
                .literal_copy()
                .heap_words(node.field_count)
                .ok_or_else(invalid)?
        }
        FragmentObjectShape::Ref | FragmentObjectShape::Port | FragmentObjectShape::Pid => {
            if let Some(identity) = edge
                .joined_external_identity_semantic(root)
                .map_err(|_| invalid())?
            {
                usize::try_from(identity.flat_copy_words()).map_err(|_| invalid())?
            } else if node.shape == FragmentObjectShape::Ref {
                let (backing, _) = edge.projection().map_err(|_| invalid())?;
                let crate::vm_identity::ValidatedLocalIdentityPayload::Reference { len, .. } =
                    backing.identity_projection(root).map_err(|_| invalid())?
                else {
                    return Err(invalid());
                };
                3 + usize::from(len == 5)
            } else {
                0
            }
        }
        FragmentObjectShape::MagicRef | FragmentObjectShape::Resource => ERTS_MAGIC_REF_WORDS,
        FragmentObjectShape::BigInt => node.fragment_span.checked_sub(1).ok_or_else(invalid)?,
        // The Fragment's ordinary object layout includes the real definition
        // child of NativeRecord. Its child is priced by the same field walk.
        _ => node.fragment_span,
    })
}
