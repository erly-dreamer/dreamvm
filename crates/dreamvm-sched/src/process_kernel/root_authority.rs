//! Owner and GC root authorities for resident and native holders.

use crate::process_kernel::*;

#[cfg(not(feature = "beam"))]
use allocator_api2::vec::Vec as AllocatorVec;
#[cfg(not(feature = "beam"))]
use dreamvm_alloc::capture_allocator;

/// Lifetime-bound proof that no opaque native execution owner is resident.
///
/// The shared registry borrows prevent either registry from changing between
/// the absence check and inventory consumption. ProcessState and the exact
/// leased resident remain disjoint mutable borrows so collection can still
/// rewrite process-owned roots.
#[cfg(feature = "beam")]
pub(crate) struct NativeOwnerAbsence<'owner> {
    pub(crate) host_attachments: &'owner HostAttachmentStore,
    pub(crate) fibers: &'owner NativeFiberRegistry,
}

#[cfg(feature = "beam")]
impl NativeOwnerAbsence<'_> {
    fn retain(&self) {
        let Self {
            host_attachments,
            fibers,
        } = self;
        let _: &HostAttachmentStore = host_attachments;
        let _: &NativeFiberRegistry = fibers;
    }

    pub(crate) fn reborrow(&self) -> NativeOwnerAbsence<'_> {
        NativeOwnerAbsence {
            host_attachments: self.host_attachments,
            fibers: self.fibers,
        }
    }
}

/// Exact native execution owner held while one selected process root set is
/// admitted. Opaque Rust state retains independently owned values; the only
/// movable process words are visited through `Process` below.
#[cfg(not(feature = "beam"))]
pub(crate) enum NativeSelectedHolderRootAuthority<'owner> {
    Taskless {
        hosts: &'owner HostAttachmentStore,
        fibers: &'owner NativeFiberRegistry,
        pid: &'owner DreamPid,
    },
    RustHost {
        attachment: RustHostAttachmentRootAuthority<'owner>,
        fibers: &'owner NativeFiberRegistry,
        pid: &'owner DreamPid,
    },
    Fiber {
        entry: &'owner NativeFiberEntry,
        hosts: &'owner HostAttachmentStore,
        pid: &'owner DreamPid,
    },
}

#[cfg(not(feature = "beam"))]
impl NativeSelectedHolderRootAuthority<'_> {
    fn retain(&self) {
        match self {
            Self::Taskless { hosts, fibers, pid } => {
                assert!(!hosts.contains(pid) && !fibers.contains(pid));
            }
            Self::RustHost {
                attachment,
                fibers,
                pid,
            } => {
                attachment.retain();
                assert!(!fibers.contains(pid));
            }
            Self::Fiber { entry, hosts, pid } => {
                assert!(!hosts.contains(pid));
                entry.fiber.assert_selected_gc_field_contract();
            }
        }
    }
}

#[cfg(not(feature = "beam"))]
pub(crate) fn native_selected_holder_root_authority<'owner>(
    kind: ResidentExecutionKind,
    pid: &'owner DreamPid,
    directory: dreamvm_process::DirectoryGeneration,
    hosts: &'owner HostAttachmentStore,
    fibers: &'owner NativeFiberRegistry,
) -> Option<NativeSelectedHolderRootAuthority<'owner>> {
    match kind {
        ResidentExecutionKind::Taskless => {
            Some(NativeSelectedHolderRootAuthority::Taskless { hosts, fibers, pid })
        }
        ResidentExecutionKind::RustHost => Some(NativeSelectedHolderRootAuthority::RustHost {
            attachment: hosts.exact_active_root_authority(pid, directory)?,
            fibers,
            pid,
        }),
        ResidentExecutionKind::Fiber => Some(NativeSelectedHolderRootAuthority::Fiber {
            entry: fibers.exact_selected_root_authority(pid, directory)?,
            hosts,
            pid,
        }),
        ResidentExecutionKind::PendingSpawn => None,
    }
}

/// Builders use process visitation ordinals; collection groups only unread
/// message and label roots for its exact off-heap exclusion query.
#[cfg(not(feature = "beam"))]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeSelectedRootOrder {
    ProcessVisit,
    MailboxPrefix,
}

/// Zero-root proofs retained beside the exact mutable process-word slots
/// until the selected destination publication finishes.
#[cfg(not(feature = "beam"))]
pub(crate) struct NativeSelectedZeroRoots<'roots, 'owner> {
    detached: dreamvm_process::ProcessStateDetachedRootAuthority,
    distribution: dreamvm_process::OutboundDistributionRootAuthority,
    timers: dreamvm_timer::TimerRootAuthority,
    store: NativeSelectedResidentStoreRootAuthority<'roots>,
    holder: NativeSelectedHolderRootAuthority<'owner>,
    census: dreamvm_process::ProcessSelectedExecutionRootCensus<'roots>,
    mailbox_range: Option<dreamvm_term::RegionSetCollectionRootRange>,
}

#[cfg(not(feature = "beam"))]
impl<'roots, 'owner> NativeSelectedZeroRoots<'roots, 'owner> {
    pub(crate) fn selected_mailbox_root_range(&self) -> dreamvm_term::RegionSetCollectionRootRange {
        self.mailbox_range
            .expect("collection admits the exact mailbox prefix")
    }

    pub(crate) fn retain(&self) {
        self.detached.retain();
        self.distribution.retain();
        self.timers.retain();
        self.store.retain();
        self.holder.retain();
        self.census.retain_selected();
    }

    pub(crate) fn try_reserve_next_inbox_fragment_slot(&mut self) -> Result<(), ()> {
        self.census.try_reserve_matched_fragment_slot()
    }
}

#[cfg(not(feature = "beam"))]
pub(crate) enum NativeSelectedRootAdmissionFailure {
    Allocation,
    Root(dreamvm_term::RegionRootValidationRejection),
    Inventory,
}

#[cfg(not(feature = "beam"))]
impl core::fmt::Debug for NativeSelectedRootAdmissionFailure {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Allocation => formatter.write_str("Allocation"),
            Self::Root(rejection) => formatter.debug_tuple("Root").field(rejection).finish(),
            Self::Inventory => formatter.write_str("Inventory"),
        }
    }
}

#[cfg(not(feature = "beam"))]
pub(crate) fn admit_native_selected_process_roots<'roots, 'owner>(
    process: &'roots mut dreamvm_process::Process,
    state: ProcessStateRootAuthorities,
    store: NativeSelectedResidentStoreRootAuthority<'roots>,
    holder: NativeSelectedHolderRootAuthority<'owner>,
    admission: &mut dreamvm_gc::ProcessRegionRootAdmission<'_>,
    order: NativeSelectedRootOrder,
) -> Result<
    (
        dreamvm_gc::Rootset<'roots>,
        NativeSelectedZeroRoots<'roots, 'owner>,
        dreamvm_gc::ProcessRegionPostCollection<'roots>,
    ),
    NativeSelectedRootAdmissionFailure,
> {
    let counts = process.execution_root_counts();
    // TRACE expression producers require the BEAM composition's original
    // evaluator and primitive service. A native-only collection cannot carry
    // their workspaces through this words-only admission boundary.
    assert_eq!(
        counts.get(dreamvm_process::ProcessExecutionRootKind::SelectedSendTrace),
        0
    );
    assert_eq!(
        counts.get(dreamvm_process::ProcessExecutionRootKind::SelectedReceiveTrace),
        0
    );
    let expected = counts.total();
    let (carrier_count, matched_fragment_count) = process.literal_area_fragment_span_counts();
    let retain_off_heap_messages = process.message_queue_data_off_heap();
    const CARRIER_ROLES: [dreamvm_process::ProcessExecutionRootKind; 7] = [
        dreamvm_process::ProcessExecutionRootKind::InboxMessage,
        dreamvm_process::ProcessExecutionRootKind::InboxSeqTraceLabel,
        dreamvm_process::ProcessExecutionRootKind::InboxSignalAliasMessage,
        dreamvm_process::ProcessExecutionRootKind::InboxSignalAliasSeqTraceLabel,
        dreamvm_process::ProcessExecutionRootKind::InboxSignalSeqTraceLabel,
        dreamvm_process::ProcessExecutionRootKind::DeferredMessage,
        dreamvm_process::ProcessExecutionRootKind::ResidentSignalFold,
    ];
    let mut carrier_root_positions = (carrier_count != 0)
        .then(|| core::array::from_fn::<_, 7, _>(|index| (CARRIER_ROLES[index], Vec::new())));
    if let Some(positions) = carrier_root_positions.as_mut() {
        for (kind, roots) in positions {
            let count = counts.get(*kind);
            roots
                .try_reserve_exact(count)
                .map_err(|_| NativeSelectedRootAdmissionFailure::Allocation)?;
            if roots.capacity() < count {
                return Err(NativeSelectedRootAdmissionFailure::Inventory);
            }
        }
    }
    let mut fragments = AllocatorVec::new_in(capture_allocator());
    fragments
        .try_reserve_exact(carrier_count)
        .map_err(|_| NativeSelectedRootAdmissionFailure::Allocation)?;
    if fragments.capacity() < carrier_count {
        return Err(NativeSelectedRootAdmissionFailure::Inventory);
    }
    let mut slots = Vec::new();
    slots
        .try_reserve_exact(expected)
        .map_err(|_| NativeSelectedRootAdmissionFailure::Allocation)?;
    if slots.capacity() < expected {
        return Err(NativeSelectedRootAdmissionFailure::Inventory);
    }
    let mailbox_roots = counts
        .get(dreamvm_process::ProcessExecutionRootKind::InboxMessage)
        .checked_add(counts.get(dreamvm_process::ProcessExecutionRootKind::InboxSeqTraceLabel))
        .ok_or(NativeSelectedRootAdmissionFailure::Inventory)?;
    let collection_order = order == NativeSelectedRootOrder::MailboxPrefix;
    if collection_order {
        slots.resize_with(expected, || None);
    }
    let mut next_mailbox = 0usize;
    let mut next_other = mailbox_roots;
    let mut rejection = None;
    let census = process
        .visit_execution_roots_with_message_trace_pairs_and_literal_message_carriers_mut(
            |kind, slot| {
                let index = if collection_order {
                    let cursor = if matches!(
                        kind,
                        dreamvm_process::ProcessExecutionRootKind::InboxMessage
                            | dreamvm_process::ProcessExecutionRootKind::InboxSeqTraceLabel
                    ) {
                        &mut next_mailbox
                    } else {
                        &mut next_other
                    };
                    let index = *cursor;
                    *cursor += 1;
                    index
                } else {
                    slots.len()
                };
                if let Some(positions) = carrier_root_positions.as_mut()
                    && let Some((_, roots)) = positions.iter_mut().find(|(role, _)| *role == kind)
                {
                    roots.push(index);
                }
                if let Err(failure) = admission.admit(*slot) {
                    rejection.get_or_insert(failure);
                }
                if collection_order {
                    assert!(
                        index < slots.len() && slots[index].is_none(),
                        "the exact process census preadmits each root once"
                    );
                    slots[index] = Some(slot);
                } else {
                    slots.push(Some(slot));
                }
            },
            |_, _, _, _, _, _, _| {},
            |carrier| {
                use dreamvm_gc::ProcessRegionQueuedFragmentKind as Kind;
                use dreamvm_process::InboxLiteralMessageCarrier as Carrier;
                let (
                    kind,
                    payload_root_ordinal,
                    label_root_ordinal,
                    fragment_span,
                    fragment_words,
                    off_heap,
                    message_ordinal,
                ) = match carrier {
                    Carrier::Message {
                        ordinal,
                        payload_root_index,
                        label_root_index,
                        fragment_span,
                        fragment_words,
                        data_mode,
                        ..
                    } => (
                        Kind::Message,
                        payload_root_index,
                        label_root_index,
                        fragment_span,
                        fragment_words,
                        data_mode.is_off_heap(),
                        Some(ordinal),
                    ),
                    Carrier::AliasSignal {
                        payload_root_index,
                        label_root_index,
                        fragment_span,
                        fragment_words,
                        data_mode,
                        ..
                    } => (
                        Kind::AliasSignal,
                        payload_root_index,
                        label_root_index,
                        fragment_span,
                        fragment_words,
                        data_mode.is_off_heap(),
                        None,
                    ),
                    Carrier::DeferredSignal {
                        payload_root_index,
                        label_root_index,
                        fragment_span,
                        fragment_words,
                        data_mode,
                        ..
                    } => (
                        Kind::DeferredSignal,
                        payload_root_index.unwrap_or(usize::MAX),
                        label_root_index,
                        fragment_span,
                        fragment_words,
                        data_mode.is_off_heap(),
                        None,
                    ),
                    Carrier::FoldedAliasSignal {
                        payload_root_index,
                        label_root_index,
                        fragment_span,
                        fragment_words,
                        data_mode,
                        ..
                    } => (
                        Kind::FoldedAliasSignal,
                        payload_root_index,
                        label_root_index,
                        fragment_span,
                        fragment_words,
                        data_mode.is_off_heap(),
                        None,
                    ),
                    Carrier::MatchedFragment { .. } => return,
                };
                if *fragment_words != 0 || fragment_span.is_some() {
                    assert!(
                        fragments.len() < fragments.capacity(),
                        "the exact fragment census preadmits every carrier"
                    );
                    fragments.push(dreamvm_gc::ProcessRegionQueuedFragment {
                        kind,
                        source: fragment_span.as_mut(),
                        fragment_words: *fragment_words as usize,
                        message_ordinal,
                        payload_root_ordinal,
                        label_root_ordinal,
                        off_heap,
                    });
                }
            },
        );
    if let Some(rejection) = rejection {
        return Err(NativeSelectedRootAdmissionFailure::Root(rejection));
    }
    if slots.len() != expected
        || (collection_order && (next_mailbox != mailbox_roots || next_other != expected))
    {
        return Err(NativeSelectedRootAdmissionFailure::Inventory);
    }
    if fragments.len() != carrier_count || census.matched_fragment_count() != matched_fragment_count
    {
        return Err(NativeSelectedRootAdmissionFailure::Inventory);
    }
    let mut placements = None;
    if !fragments.is_empty() {
        let positions = carrier_root_positions
            .as_ref()
            .ok_or(NativeSelectedRootAdmissionFailure::Inventory)?;
        let lookup = |kind, ordinal| {
            positions
                .iter()
                .find(|(role, _)| *role == kind)
                .and_then(|(_, roots)| roots.get(ordinal))
                .copied()
                .ok_or(NativeSelectedRootAdmissionFailure::Inventory)
        };
        let mut root_placements = AllocatorVec::new_in(capture_allocator());
        root_placements
            .try_reserve_exact(expected)
            .map_err(|_| NativeSelectedRootAdmissionFailure::Allocation)?;
        if root_placements.capacity() < expected {
            return Err(NativeSelectedRootAdmissionFailure::Inventory);
        }
        root_placements.resize(expected, dreamvm_term::RegionSetHeapRootPlacement::Ordinary);
        for fragment in &mut fragments {
            use dreamvm_gc::ProcessRegionQueuedFragmentKind as Kind;
            use dreamvm_process::ProcessExecutionRootKind as Role;
            let (payload_role, label_role) = match fragment.kind {
                Kind::Message => (Role::InboxMessage, Role::InboxSeqTraceLabel),
                Kind::AliasSignal => (
                    Role::InboxSignalAliasMessage,
                    Role::InboxSignalAliasSeqTraceLabel,
                ),
                Kind::DeferredSignal => (Role::DeferredMessage, Role::InboxSignalSeqTraceLabel),
                Kind::FoldedAliasSignal => (Role::ResidentSignalFold, Role::ResidentSignalFold),
            };
            fragment.payload_root_ordinal = lookup(payload_role, fragment.payload_root_ordinal)?;
            if let Some(label) = &mut fragment.label_root_ordinal {
                *label = lookup(label_role, *label)?;
            }
            let retained =
                fragment.kind != Kind::Message || (retain_off_heap_messages && fragment.off_heap);
            let placement = if retained {
                dreamvm_term::RegionSetHeapRootPlacement::OffHeap
            } else {
                dreamvm_term::RegionSetHeapRootPlacement::OnHeapFragment
            };
            root_placements[fragment.payload_root_ordinal] = placement;
            if let Some(label) = fragment.label_root_ordinal {
                root_placements[label] = placement;
            }
        }
        placements = Some(root_placements);
    }
    let refresh = dreamvm_gc::ProcessRegionPostCollection::none()
        .with_queued_fragments(fragments, placements);
    let roots = dreamvm_gc::Rootset::from_complete_slots(slots)
        .ok_or(NativeSelectedRootAdmissionFailure::Inventory)?;
    let (detached, distribution, timers) = state.into_parts();
    let zero = NativeSelectedZeroRoots {
        detached,
        distribution,
        timers,
        store,
        holder,
        census,
        mailbox_range: collection_order
            .then(|| dreamvm_term::RegionSetCollectionRootRange::new(0, mailbox_roots)),
    };
    zero.retain();
    Ok((roots, zero, refresh))
}

/// Proof that a taskless process has no opaque native execution owner.
///
/// The process kernel alone can mint this after checking both native owner
/// registries. A resident Rust host or stackful fiber blocks collection: safe
/// Rust cannot inspect arbitrary user state or a suspended coroutine stack,
/// and neither public type proves that all possible captures are detached.
#[cfg(feature = "beam")]
pub(crate) struct TasklessNativeOwnerAuthority<'owner> {
    pub(crate) absence: NativeOwnerAbsence<'owner>,
}

#[cfg(feature = "beam")]
impl TasklessNativeOwnerAuthority<'_> {
    pub(crate) fn retain(&self) {
        self.absence.retain();
    }
}

/// Exact opaque Rust-host owner retained beside one complete process root set.
///
/// The attachment proof binds the active host key and directory generation.
/// The fiber-registry borrow proves that no stackful native owner shares this
/// resident while the process heap and mailbox are admitted.
#[cfg(feature = "beam")]
pub(crate) struct RustHostNativeOwnerAuthority<'owner> {
    pub(crate) attachment: RustHostAttachmentRootAuthority<'owner>,
    pub(crate) fibers: &'owner NativeFiberRegistry,
    pub(crate) pid: &'owner DreamPid,
}

#[cfg(feature = "beam")]
impl RustHostNativeOwnerAuthority<'_> {
    pub(crate) fn retain(&self) {
        self.attachment.retain();
        assert!(
            !self.fibers.contains(self.pid),
            "one RustHost root scope excludes a stackful fiber owner"
        );
    }

    pub(crate) fn reborrow(&self) -> RustHostNativeOwnerAuthority<'_> {
        RustHostNativeOwnerAuthority {
            attachment: self.attachment.reborrow(),
            fibers: self.fibers,
            pid: self.pid,
        }
    }

    pub(crate) fn attachment_key(&self) -> HostAttachmentKey {
        self.attachment.key()
    }

    pub(crate) fn receive_trace_pending(&self) -> bool {
        self.attachment.receive_trace_pending()
    }
}

/// Proof that a scheduler task is the process's only execution owner.
///
/// [`TaskGcRootParts`](crate::task::TaskGcRootParts) proves that the scheduler
/// owns an interpreter task. This complementary authority is minted only by
/// the process kernel after it checks that neither native-owner registry has
/// the same pid. Together they make task/native-owner exclusivity explicit at
/// the running and hibernation GC boundaries.
#[cfg(feature = "beam")]
pub(crate) struct TaskNativeOwnerAuthority<'owner> {
    pub(crate) absence: NativeOwnerAbsence<'owner>,
}

#[cfg(feature = "beam")]
impl<'owner> TaskNativeOwnerAuthority<'owner> {
    pub(crate) fn retain(&self) {
        self.absence.retain();
    }
}

#[cfg(feature = "beam")]
pub(crate) type ParkedBeamGcOutcome = (u32, bool, Option<crate::host_attachment::HostPanic>);

#[cfg(feature = "beam")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TasklessGcBlock {
    RustHost,
    NativeFiber,
    NotBeam,
}

#[cfg(feature = "beam")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RustHostGcBlock {
    MissingAttachment,
    NativeFiber,
}

#[cfg(feature = "beam")]
pub(crate) struct BeamResidentRootAuthorities<'scope> {
    pub(crate) state: ProcessStateRootAuthorities,
    pub(crate) store: BeamResidentStoreRootAuthority<'scope>,
}

#[cfg(feature = "beam")]
pub(crate) enum BeamOwnerTransferInventoryRefusal {
    NativeOwner(TasklessGcBlock),
    Inventory(crate::root_inventory::RootInventoryAdmissionError),
}

#[cfg(feature = "beam")]
impl core::fmt::Debug for BeamOwnerTransferInventoryRefusal {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::NativeOwner(reason) => {
                formatter.debug_tuple("NativeOwner").field(reason).finish()
            }
            Self::Inventory(reason) => formatter.debug_tuple("Inventory").field(reason).finish(),
        }
    }
}

/// Admit the original stopped BEAM owner through its ordinary root inventory.
/// The Store supplies the exact withdrawn-body proof; this module supplies the
/// actual State and native-owner absence. No flight exposes a root visitor.
#[cfg(feature = "beam")]
pub(crate) fn admit_beam_owner_transfer_inventory(
    state: &ProcessState,
    hosts: &HostAttachmentStore,
    fibers: &NativeFiberRegistry,
    parts: crate::resident_store::ResidentBodyTransferRootParts<'_>,
    admission: &mut dreamvm_gc::ProcessRegionRootAdmission<'_>,
) -> Result<(), BeamOwnerTransferInventoryRefusal> {
    let crate::resident_store::ResidentBodyTransferRootParts {
        task,
        process,
        pending_gc,
        pending_owner_exit,
        deferred_owner_exit,
        pending_relationship_trace,
        store,
    } = parts;
    if hosts.contains(&process.pid) {
        return Err(BeamOwnerTransferInventoryRefusal::NativeOwner(
            TasklessGcBlock::RustHost,
        ));
    }
    if fibers.contains(&process.pid) {
        return Err(BeamOwnerTransferInventoryRefusal::NativeOwner(
            TasklessGcBlock::NativeFiber,
        ));
    }
    // The kernel retains its original detached holders through admission.
    // This proof classifies their owned roots without granting movement of a
    // canonical closing route or changing the ordinary resident inventory.
    let detached = retain_beam_terminal_detached_roots(
        pending_owner_exit,
        deferred_owner_exit,
        pending_relationship_trace,
    );
    let (task, store) = match (task, store) {
        (
            Some(task),
            crate::resident_store::ResidentBodyTransferStoreRootAuthority::Running(store),
        ) => (task, store),
        (None, crate::resident_store::ResidentBodyTransferStoreRootAuthority::Pending(store)) => {
            let plan = RootCountPlan::taskless(process);
            let scope = RootScope::split_taskless(
                process,
                TasklessResidentRootAuthorities {
                    state: state.gc_root_authorities(),
                    store,
                },
                TasklessNativeOwnerAuthority {
                    absence: NativeOwnerAbsence {
                        host_attachments: hosts,
                        fibers,
                    },
                },
            );
            let result = RunningRootInventory::new(scope, plan)
                .admit(admission)
                .map(drop)
                .map_err(BeamOwnerTransferInventoryRefusal::Inventory);
            detached.retain();
            return result;
        }
        _ => unreachable!("the original Store joins execution and its exact root authority"),
    };
    let root_plan = task.owner_transfer_root_plan(process, pending_gc.as_ref());
    let native_owner = TaskNativeOwnerAuthority {
        absence: NativeOwnerAbsence {
            host_attachments: hosts,
            fibers,
        },
    };
    let authorities = BeamResidentRootAuthorities {
        state: state.gc_root_authorities(),
        store,
    };
    let mut task = task.split_gc_roots();
    let (scope, plan) = match root_plan {
        crate::task::TaskOwnerTransferRootPlan::Running {
            x_extent,
            y_extent,
            plan,
        } => (
            RootScope::split_running(
                process,
                &mut task,
                native_owner,
                x_extent,
                y_extent,
                authorities,
            ),
            plan,
        ),
        crate::task::TaskOwnerTransferRootPlan::Hibernate { continuation, plan } => (
            RootScope::split_hibernate(process, &mut task, native_owner, continuation, authorities),
            plan,
        ),
    };
    let result = RunningRootInventory::new(scope, plan)
        .admit(admission)
        .map(drop)
        .map_err(BeamOwnerTransferInventoryRefusal::Inventory);
    detached.retain();
    result
}

#[cfg(feature = "beam")]
pub(crate) struct TasklessResidentRootAuthorities<'scope> {
    pub(crate) state: ProcessStateRootAuthorities,
    pub(crate) store: TasklessResidentStoreRootAuthority<'scope>,
}

#[cfg(feature = "beam")]
pub(crate) struct RustHostResidentRootAuthorities<'scope> {
    pub(crate) state: ProcessStateRootAuthorities,
    pub(crate) store: RustHostResidentStoreRootAuthority<'scope>,
}
