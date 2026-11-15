//! Resident ETS requests, holders and settlement.

use crate::*;

pub(crate) fn selected_public_ets_operation(
    function: &str,
    arity: u32,
) -> Option<(ResidentEtsOperation, &'static str)> {
    SELECTED_PUBLIC_ETS_ENTRIES
        .iter()
        .find_map(|&(name, arities, operation)| {
            (name == function && arities.contains(&arity)).then_some((operation, name))
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ResidentEtsFoldSentinel {
    pub(crate) generation: core::num::NonZeroU64,
    pub(crate) call_depth: usize,
}

/// One selected ordinary ETS operation owned by the resident table path.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentEtsOperation {
    Whereis,
    New,
    All,
    /// Return a fresh reference and exactly one directory reply per scheduler.
    InternalRequestAll,
    Info,
    /// Change a table's current name without changing its anonymous identity.
    Rename,
    /// Change protection or heir metadata for the current table owner.
    SetOptions,
    /// Transfer the exact table and arbitrary gift to another local process.
    GiveAway,
    /// Change this caller's nested fixation count through canonical metadata.
    Fixation,
    DeleteTable,
    /// Atomically remove every object while retaining the table identity.
    ClearObjects,
    /// Update integer fields of an existing set or ordered-set row.
    UpdateCounter,
    /// Update integer fields, supplying a tuple when the key is absent.
    UpdateCounterDefault,
    UpdateElement,
    UpdateElementDefault,
    Lookup,
    LookupElement,
    LookupElementDefault,
    Member,
    Take,
    DeleteKey,
    DeleteObject,
    Insert,
    InsertNew,
    FoldLeft,
    FoldRight,
    MatchObject,
    Match,
    Select,
    SelectReverse,
    SelectDelete,
    SelectReplace,
    SelectCount,
    CompileMatchSpec,
    IsCompiledMatchSpec,
    RunMatchSpec,
    RawFirst,
    RawLast,
    RawNext,
    RawPrevious,
    Slot,
    NextLookup,
    PreviousLookup,
    FirstLookup,
    LastLookup,
    SuperUser,
    LookupBinaryInfo,
}

pub(crate) struct ResidentEtsClearRetirementRecord {
    pub(crate) state: ResidentEtsClearRetirementState,
    pub(crate) pid: Pid,
    pub(crate) registry: std::sync::Weak<ResidentEtsRegistry>,
    pub(crate) generation: core::num::NonZeroU64,
    pub(crate) resume_ip: usize,
}

/// Detached storage withdrawn from an atomic selected ETS clear.
/// Both the source snapshot and displaced version remain pinned until cleanup
/// after the resident lease ends. This owner contains no execution words.
#[doc(hidden)]
#[must_use = "clear storage must retire outside the resident lease"]
pub struct ResidentEtsClearRetirementOwner(pub(crate) Box<[ResidentEtsClearRetirementRecord; 1]>);

const _: () = assert!(core::mem::size_of::<Option<ResidentEtsClearRetirementOwner>>() == 8);

/// Root-free payload in the one operation-admitted retirement slot.
#[doc(hidden)]
pub struct ResidentEtsClearRetirementState {
    pub(crate) cancellation: Option<Box<[selected_ets_cold_holder::CancellationSources; 1]>>,
    pub(crate) next: Option<Box<[ResidentEtsClearRetirementOwner; 1]>>,
    pub(crate) pagination: Option<Box<[ResidentEtsPagination; 1]>>,
    pub(crate) receipt: Option<Box<[dreamvm_ets::ResidentEtsPreparedClear; 1]>>,
    pub(crate) displaced: Option<Box<[dreamvm_ets::ResidentEtsClearRetirement; 1]>>,
    pub(crate) point: Option<Box<[ResidentEtsPointRetirement; 1]>>,
    pub(crate) counter_source: Option<Box<[ResidentEtsCounterSourceRetirement; 1]>>,
    pub(crate) select_step: Option<Box<[selected_ets_delete::RetiredStep; 1]>>,
    pub(crate) select_publication: Option<Box<[selected_ets_delete::Publication; 1]>>,
    pub(crate) owner_transfer: Option<Box<[dreamvm_ets::ResidentEtsOwnerTransfer; 1]>>,
    pub(crate) transfer_publisher: Option<Arc<dyn dreamvm_ets::ResidentEtsOwnerTransferPublisher>>,
}

const _: () = assert!(core::mem::size_of::<ResidentEtsClearRetirementState>() <= 256);

pub(crate) struct ReservedRetirementBox<T>(Vec<T>);

impl<T> ReservedRetirementBox<T> {
    pub(crate) fn try_reserve() -> Result<Self, ResidentEtsFailure> {
        let mut vec = Vec::new();
        vec.try_reserve_exact(1)
            .map_err(|_| ResidentEtsFailure::Allocation)?;
        if core::mem::size_of::<T>() != 0 && vec.capacity() != 1 {
            return Err(ResidentEtsFailure::Allocation);
        }
        Ok(Self(vec))
    }

    pub(crate) fn fill(mut self, value: T) -> Box<[T; 1]> {
        debug_assert!(self.0.is_empty());
        self.0.push(value);
        self.0
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("exact singleton retirement box"))
    }

    pub(crate) fn recycle(boxed: Box<[T; 1]>) -> Self {
        let slice: Box<[T]> = boxed;
        let mut vec = slice.into_vec();
        vec.clear();
        debug_assert!(core::mem::size_of::<T>() == 0 || vec.capacity() == 1);
        Self(vec)
    }
}

pub(crate) fn box_array<T>(value: T) -> Box<[T; 1]> {
    Box::new([value])
}

impl ResidentEtsClearRetirementState {
    pub(crate) fn empty() -> Self {
        Self {
            cancellation: None,
            next: None,
            pagination: None,
            receipt: None,
            displaced: None,
            point: None,
            counter_source: None,
            select_step: None,
            select_publication: None,
            owner_transfer: None,
            transfer_publisher: None,
        }
    }
}

pub(crate) struct ResidentEtsPointRetirement {
    pub(crate) table: Option<Arc<ResidentEtsTable>>,
    pub(crate) route: Option<ResidentEtsInsertRoute>,
    pub(crate) key: Option<dreamvm_term::OwnedTerm>,
    pub(crate) object: Option<dreamvm_term::OwnedTerm>,
}

// The stage carries only immutable owners, cursors and root-index recipes.
// Counter execution words stay in the separately inventoried holder seats.
pub(crate) struct ResidentEtsCounterSourceRetirement {
    pub(crate) match_compile: Option<SelectedTraceMatchCompileWorkspace>,
    pub(crate) match_program: Option<Arc<SelectedTraceMatchProgram>>,
    pub(crate) match_candidate: Option<dreamvm_term::OwnedTerm>,
    pub(crate) match_retirement: Option<dreamvm_term::OwnedTerm>,
    pub(crate) element_plan: Option<selected_ets_counter::ElementResultPlan>,
    pub(crate) stage: Option<ResidentEtsStage>,
    pub(crate) input: Option<selected_ets_counter::CounterInput>,
    pub(crate) recipe: Option<selected_ets_counter::CounterRecipe>,
    pub(crate) plan: Option<selected_ets_counter::CounterResultPlan>,
    pub(crate) prepared_plan: Option<PreparedTermBuildPlan>,
    pub(crate) decoded_values: Option<[Option<num_bigint::BigInt>; 3]>,
    pub(crate) original_integers: Option<Vec<Option<num_bigint::BigInt>>>,
}

impl core::ops::Deref for ResidentEtsClearRetirementOwner {
    type Target = ResidentEtsClearRetirementState;

    fn deref(&self) -> &Self::Target {
        &self.0[0].state
    }
}

impl core::ops::DerefMut for ResidentEtsClearRetirementOwner {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0[0].state
    }
}

impl ResidentEtsClearRetirementOwner {
    pub(crate) fn pid(&self) -> &Pid {
        &self.0[0].pid
    }

    pub(crate) fn registry(&self) -> &std::sync::Weak<ResidentEtsRegistry> {
        &self.0[0].registry
    }

    pub(crate) fn generation(&self) -> core::num::NonZeroU64 {
        self.0[0].generation
    }

    pub(crate) fn resume_ip(&self) -> usize {
        self.0[0].resume_ip
    }

    fn try_new(
        generation: core::num::NonZeroU64,
        resume_ip: usize,
        pid: Pid,
        registry: std::sync::Weak<ResidentEtsRegistry>,
    ) -> Result<Self, ResidentEtsFailure> {
        let reserved = ReservedRetirementBox::<ResidentEtsClearRetirementRecord>::try_reserve()?;
        Ok(Self(reserved.fill(ResidentEtsClearRetirementRecord {
            state: ResidentEtsClearRetirementState::empty(),
            pid,
            registry,
            generation,
            resume_ip,
        })))
    }

    fn is_empty(&self) -> bool {
        self.cancellation.is_none()
            && self.next.is_none()
            && self.pagination.is_none()
            && self.receipt.is_none()
            && self.displaced.is_none()
            && self.point.is_none()
            && self.counter_source.is_none()
            && self.select_step.is_none()
            && self.select_publication.is_none()
            && self.owner_transfer.is_none()
            && self.transfer_publisher.is_none()
    }

    pub(crate) fn fill(token: &mut Option<Self>, state: ResidentEtsClearRetirementState) -> Self {
        let mut owner = token
            .take()
            .expect("ETS admission retains its unique cleanup slot");
        assert!(
            owner.is_empty(),
            "ETS cleanup admission contains no displaced owner"
        );
        *owner = state;
        owner
    }

    /// Retire the exact payload and return its empty admitted slot for the
    /// same operation. Cleanup incidents do not discard that admission.
    #[doc(hidden)]
    pub fn retire_and_reuse(mut self) -> (Self, std::thread::Result<()>) {
        let result = self.retire_all_payloads();
        (self, result)
    }

    /// Retire each persistent owner after the resident lease ends, preserving
    /// the first cleanup incident while still attempting the remaining owner.
    ///
    /// # Errors
    /// Returns the first cleanup panic after every owner has retired.
    pub fn retire(mut self) -> std::thread::Result<()> {
        self.retire_all_payloads()
    }

    fn retire_all_payloads(&mut self) -> std::thread::Result<()> {
        let mut incident = self.retire_payload().err();
        while let Some(next_box) = self.next.take() {
            let [mut next] = *next_box;
            let following = next.next.take();
            if let Err(error) = next.retire_payload() {
                if incident.is_none() {
                    incident = Some(error);
                } else {
                    contain_inline_owned_drop(error);
                }
            }
            self.next = following;
        }
        incident.map_or(Ok(()), Err)
    }

    fn retire_payload(&mut self) -> std::thread::Result<()> {
        let mut incident = None;
        let mut point = self.point.take();
        let mut counter_source = self.counter_source.take();
        let mut pagination = self.pagination.take();
        let transfer = self.owner_transfer.take();
        let publisher = self.transfer_publisher.take();
        let notification = match (publisher, transfer) {
            (Some(publisher), Some(transfer)) => {
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let [transfer] = *transfer;
                    publisher.publish(transfer)
                })) {
                    Ok(result) => result,
                    Err(incident) => Err(incident),
                }
            }
            (_, None) => Ok(()),
            (None, Some(transfer)) => {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(transfer)))
            }
        };
        for result in [
            notification,
            self.cancellation.take().map_or(Ok(()), |cancellation| {
                let [cancellation] = *cancellation;
                selected_ets_cold_holder::CancellationSources::retire(cancellation)
            }),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(pagination.as_mut().and_then(|page| page[0].last_key.take()))
            })),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(
                    pagination
                        .as_mut()
                        .and_then(|page| page[0].resume_key.take()),
                )
            })),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(pagination.as_mut().and_then(|page| page[0].overflow.take()))
            })),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(
                    pagination
                        .as_mut()
                        .and_then(|page| page[0].end_condition.take()),
                )
            })),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(
                    pagination
                        .as_mut()
                        .and_then(|page| page[0].program_reference.take()),
                )
            })),
            pagination
                .as_mut()
                .and_then(|page| page[0].ordered_bounds.take())
                .map_or(Ok(()), selected_ets_page_bounds::OrderedBounds::retire),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(pagination.take()))),
            self.select_step.take().map_or(Ok(()), |step| {
                let [step] = *step;
                selected_ets_delete::RetiredStep::retire(step)
            }),
            self.select_publication
                .take()
                .map_or(Ok(()), |publication| {
                    let [publication] = *publication;
                    selected_ets_delete::Publication::retire(publication)
                }),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(
                    counter_source
                        .as_mut()
                        .and_then(|source| source[0].match_retirement.take()),
                )
            })),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(
                    counter_source
                        .as_mut()
                        .and_then(|source| source[0].match_candidate.take()),
                )
            })),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(
                    counter_source
                        .as_mut()
                        .and_then(|source| source[0].match_compile.take()),
                )
            })),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(
                    counter_source
                        .as_mut()
                        .and_then(|source| source[0].match_program.take()),
                )
            })),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(
                    counter_source
                        .as_mut()
                        .and_then(|source| source[0].element_plan.take()),
                )
            })),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(
                    counter_source
                        .as_mut()
                        .and_then(|source| source[0].original_integers.take()),
                )
            })),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(
                    counter_source
                        .as_mut()
                        .and_then(|source| source[0].decoded_values.take()),
                )
            })),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(
                    counter_source
                        .as_mut()
                        .and_then(|source| source[0].prepared_plan.take()),
                )
            })),
            counter_source
                .as_mut()
                .and_then(|source| source[0].stage.take())
                .map_or(Ok(()), retire_resident_ets_source_stage),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(
                    counter_source
                        .as_mut()
                        .and_then(|source| source[0].input.take()),
                )
            })),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(
                    counter_source
                        .as_mut()
                        .and_then(|source| source[0].recipe.take()),
                )
            })),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(
                    counter_source
                        .as_mut()
                        .and_then(|source| source[0].plan.take()),
                )
            })),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(point.as_mut().and_then(|point| point[0].route.take()))
            })),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(point.as_mut().and_then(|point| point[0].key.take()))
            })),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(point.as_mut().and_then(|point| point[0].object.take()))
            })),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop(point.as_mut().and_then(|point| point[0].table.take()))
            })),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.displaced.take()))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.receipt.take()))),
        ] {
            if let Err(next) = result {
                if incident.is_none() {
                    incident = Some(next);
                } else {
                    contain_inline_owned_drop(next);
                }
            }
        }
        incident.map_or(Ok(()), Err)
    }
}

/// Failure to preserve one selected ETS point transaction.
#[doc(hidden)]
#[derive(Debug, Error)]
pub enum ResidentEtsFailure {
    #[error("ETS request identity exhausted")]
    RequestExhausted,
    #[error("stale ETS request")]
    StaleRequest,
    #[error("ETS destination reservation failed")]
    DestinationReservation,
    #[error("ETS semantic or owner storage was refused")]
    Allocation,
    #[error("ETS publication changed before commit")]
    Retry,
    #[error("ETS table locator or access is invalid")]
    Badarg,
    #[error("ETS semantic projection failed")]
    Projection,
    #[error("ETS complete root inventory was refused")]
    RootInventory,
    #[error("ETS process-owned detach or import failed")]
    HeapInstall,
    #[error("ETS table publication failed")]
    Table,
}

/// Rootless exact-call request for one selected ETS point transaction.
#[doc(hidden)]
#[must_use = "an ETS request must settle or terminate"]
pub struct ResidentEtsRequest {
    resume_ip: usize,
    pub(crate) owner: ExecutionModuleDispatchBorrow,
    operation: ResidentEtsOperation,
    destination: ResidentOperandDestination,
    pub(crate) generation: core::num::NonZeroU64,
    _thread_bound: core::marker::PhantomData<std::cell::Cell<()>>,
}

impl core::fmt::Debug for ResidentEtsRequest {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("ResidentEtsRequest")
            .field("resume_ip", &self.resume_ip)
            .field("operation", &self.operation)
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResidentEtsSetOptionsPhase {
    ProjectOption,
    ParseOption,
    ProjectGift,
    DetachGift,
    Prepare,
}

pub(crate) struct ResidentEtsSetOptionsSource {
    pub(crate) table: Arc<ResidentEtsTable>,
    pub(crate) locator: Option<Atom>,
    pub(crate) options: dreamvm_ets::ResidentEtsSetOptions,
    pub(crate) tuple: bool,
}

impl ResidentEtsSetOptionsSource {
    fn retire(self) -> [std::thread::Result<()>; 2] {
        let Self { table, options, .. } = self;
        [
            options.retire(),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(table))),
        ]
    }
}

pub(crate) fn retire_resident_ets_source_stage(stage: ResidentEtsStage) -> std::thread::Result<()> {
    let results = match stage {
        ResidentEtsStage::RawLookup {
            cursor,
            objects,
            owned,
        } => [
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(cursor))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(objects))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(owned))),
        ],
        ResidentEtsStage::SlotLookup { cursor, owned, .. } => [
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(cursor))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(owned))),
            Ok(()),
        ],
        ResidentEtsStage::GiveAway { receipt, .. } => {
            let [gift, table] = receipt.retire();
            [gift, table, Ok(())]
        }
        ResidentEtsStage::SetOptions { source, .. } => {
            let [gift, table] = source.retire();
            [gift, table, Ok(())]
        }
        ResidentEtsStage::SetOptionsBuild { receipt, .. } => {
            let [gift, table] = receipt.retire();
            [gift, table, Ok(())]
        }
        ResidentEtsStage::FixationBuild {
            receipt, displaced, ..
        } => [
            receipt.retire(),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(displaced))),
            Ok(()),
        ],
        ResidentEtsStage::CandidateImport {
            continuation: Some(ResidentEtsCandidateContinuation::RawKeys { cursor, .. }),
            owned,
            plan,
        } => [
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(cursor))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(owned))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(plan))),
        ],
        ResidentEtsStage::ResultImport { owned, plan } => [
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(owned))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(plan))),
            Ok(()),
        ],
        other => return std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(other))),
    };
    let mut incident = None;
    for result in results {
        if let Err(next) = result {
            if incident.is_none() {
                incident = Some(next);
            } else {
                contain_inline_owned_drop(next);
            }
        }
    }
    incident.map_or(Ok(()), Err)
}

// Preserve the admitted cursor and bounded result session together through
// refusal and postlease retirement. Boxing a phase transition would add a new
// allocation failure after scan progress; physical stage size remains measured.
#[allow(clippy::large_enum_variant)]
pub(crate) enum ResidentEtsStage {
    DeleteObjectValidate {
        table: Arc<ResidentEtsTable>,
    },
    DeleteObjectDetach {
        table: Arc<ResidentEtsTable>,
    },
    ResolveTable,
    RawStart {
        table: Arc<ResidentEtsTable>,
    },
    RawKeys {
        cursor: ResidentEtsRawKeyCursor,
        ordered: bool,
        seen_anchor: bool,
        candidate_live: bool,
    },
    RawLookup {
        cursor: ResidentEtsRawKeyCursor,
        objects: dreamvm_ets::ResidentEtsRawLookupCursor,
        owned: Vec<OwnedTerm>,
    },
    SlotLookup {
        cursor: dreamvm_ets::ResidentEtsSlotCursor,
        owned: Vec<OwnedTerm>,
        complete: bool,
    },
    RawEnd,
    AllStart {
        request_identity: Option<(dreamvm_term::Ref, usize)>,
    },
    AllBuild {
        snapshot: ResidentEtsDirectorySnapshot,
        next: usize,
        plan: Option<PreparedTermBuildPlan>,
        replies: Option<(usize, bool)>,
    },
    InfoBuild {
        value: ResidentEtsInfoValue,
    },
    InfoFixationStart {
        table: Arc<ResidentEtsTable>,
        monotonic: bool,
    },
    InfoFixation {
        observation: dreamvm_ets::ResidentEtsFixationObservation,
        monotonic: bool,
        phase: selected_ets_fixation::InfoPhase,
        plan: Option<PreparedTermBuildPlan>,
    },
    FixationBuild {
        receipt: dreamvm_ets::ResidentEtsPreparedFixation,
        displaced: Option<dreamvm_ets::ResidentEtsClearRetirement>,
        ready: bool,
    },
    RenameBuild {
        receipt: dreamvm_ets::ResidentEtsPreparedRename,
        value: ResidentEtsInfoValue,
    },
    SetOptions {
        source: ResidentEtsSetOptionsSource,
        phase: ResidentEtsSetOptionsPhase,
    },
    GiveAway {
        receipt: dreamvm_ets::ResidentEtsPreparedGiveAway,
        recipient_qualified: bool,
    },
    SetOptionsBuild {
        receipt: dreamvm_ets::ResidentEtsPreparedSetOptions,
        value: ResidentEtsInfoValue,
    },
    InfoBinaryStart {
        source: ResidentEtsBinaryInfoStart,
    },
    InfoBinaryScan {
        cursor: ResidentEtsBinaryInfoCursor,
        descriptors: Vec<dreamvm_term::BinaryRefcInfo>,
        pending: Option<(dreamvm_term::BinaryRefcInfo, usize)>,
    },
    InfoBinaryBuild {
        descriptors: Vec<dreamvm_term::BinaryRefcInfo>,
        next: usize,
        plan: Option<PreparedTermBuildPlan>,
    },
    NewProjectHeirData {
        option_ordinal: usize,
        name: Option<Atom>,
        options: Option<ResidentEtsCreateOptions>,
    },
    NewDetachHeirData {
        name: Option<Atom>,
        options: Option<ResidentEtsCreateOptions>,
    },
    NewPrepare {
        name: Option<Atom>,
        options: Option<ResidentEtsCreateOptions>,
    },
    NewBuildResult {
        prepared: Option<ResidentEtsPreparedCreate>,
        plan: Option<PreparedTermBuildPlan>,
    },
    NewCommit {
        prepared: Option<ResidentEtsPreparedCreate>,
    },
    DeleteTable {
        receipt: Option<ResidentEtsDeleteReceipt>,
    },
    ClearBuildCount {
        receipt: Option<dreamvm_ets::ResidentEtsPreparedClear>,
    },
    ClearCommit {
        receipt: Option<dreamvm_ets::ResidentEtsPreparedClear>,
    },
    FoldStart {
        table: Arc<ResidentEtsTable>,
    },
    FoldCursor {
        cursor: ResidentEtsFoldCursor,
    },
    FoldCallback {
        cursor: ResidentEtsFoldCursor,
    },
    MatchPatternDetach {
        table: Option<Arc<ResidentEtsTable>>,
    },
    MatchPatternCompile {
        table: Option<Arc<ResidentEtsTable>>,
    },
    PageBoundsCompare {
        table: Arc<ResidentEtsTable>,
    },
    CompiledMatchSpecResult,
    PageResumeProject {
        table: Arc<ResidentEtsTable>,
    },
    PageRefreshTable,
    PageCompare {
        cursor: ResidentEtsFoldCursor,
    },
    PageResult {
        cursor: ResidentEtsFoldCursor,
        session: dreamvm_term::SelectedTermBuildSession,
        next: usize,
    },
    RunNext,
    RunCandidateDetach,
    RunCallback,
    RunAttachNext,
    RunAttachBuild,
    SelectDeleteDrive,
    SelectDeleteCount,
    SelectCountResult {
        cursor: ResidentEtsFoldCursor,
    },

    Hash {
        table: Arc<ResidentEtsTable>,
    },
    HashCandidates {
        table: Arc<ResidentEtsTable>,
        route: ResidentEtsHashTableQueryRoute,
        candidate: usize,
        collision_insertion: usize,
    },
    OrderedCandidates {
        table: Arc<ResidentEtsTable>,
        step: ResidentEtsOrderedTableQueryStep,
    },
    SelectedHash {
        table: Arc<ResidentEtsTable>,
        selected: ResidentEtsHashTableSelectedRoute,
    },
    SelectedOrdered {
        table: Arc<ResidentEtsTable>,
        selected: ResidentEtsOrderedTableQueryStep,
    },
    ProjectInsertKey {
        table: Arc<ResidentEtsTable>,
    },
    LookupHash {
        cursor: dreamvm_term::ResidentEtsObjectCursor,
        owned: Vec<dreamvm_term::OwnedTerm>,
    },
    LookupOrdered {
        cursor: dreamvm_ets::ResidentEtsOrderedObjectCursor,
        owned: Vec<dreamvm_term::OwnedTerm>,
    },
    TakeHash {
        cursor: dreamvm_term::ResidentEtsObjectCursor,
        owned: Vec<dreamvm_term::OwnedTerm>,
        route: Option<ResidentEtsDeleteRoute>,
    },
    TakeOrdered {
        cursor: dreamvm_ets::ResidentEtsOrderedObjectCursor,
        owned: Vec<dreamvm_term::OwnedTerm>,
        route: Option<ResidentEtsDeleteRoute>,
    },
    LookupElementHash {
        cursor: dreamvm_term::ResidentEtsObjectCursor,
        owned: Vec<dreamvm_term::OwnedTerm>,
        pending: Option<ResidentEtsElementProjection>,
        remaining: usize,
        bag: bool,
    },
    LookupElementOrdered {
        cursor: dreamvm_ets::ResidentEtsOrderedObjectCursor,
        owned: Vec<dreamvm_term::OwnedTerm>,
        pending: Option<ResidentEtsElementProjection>,
        remaining: usize,
        bag: bool,
    },
    BagObjects {
        table: Arc<ResidentEtsTable>,
        selected: ResidentEtsHashTableSelectedRoute,
        cursor: dreamvm_term::ResidentEtsObjectCursor,
        objects: Vec<dreamvm_term::OwnedTerm>,
    },
    BagCandidates {
        table: Arc<ResidentEtsTable>,
        selected: ResidentEtsHashTableSelectedRoute,
        objects: Vec<dreamvm_term::OwnedTerm>,
        candidate: usize,
    },
    Missing {
        /// Retain the table until the missing-result terminal publishes.
        _retained_table: Arc<ResidentEtsTable>,
    },
    MissingHashInsert {
        table: Arc<ResidentEtsTable>,
        route: ResidentEtsHashTableQueryRoute,
        collision_insertion: usize,
    },
    MissingOrderedInsert {
        table: Arc<ResidentEtsTable>,
        step: ResidentEtsOrderedTableQueryStep,
    },
    InsertSources {
        route: Option<ResidentEtsInsertRoute>,
        key: Option<dreamvm_term::OwnedTerm>,
        object: Option<dreamvm_term::OwnedTerm>,
    },
    Delete {
        route: Option<ResidentEtsDeleteRoute>,
    },
    CandidateImport {
        continuation: Option<ResidentEtsCandidateContinuation>,
        owned: Option<Vec<dreamvm_term::OwnedTerm>>,
        plan: Option<PreparedTermBuildPlan>,
    },
    ResultImport {
        owned: Option<Vec<dreamvm_term::OwnedTerm>>,
        plan: Option<PreparedTermBuildPlan>,
    },
    TakeResultImport {
        owned: Option<Vec<dreamvm_term::OwnedTerm>>,
        plan: Option<PreparedTermBuildPlan>,
        route: Option<ResidentEtsDeleteRoute>,
    },
    MatchResultPlan {
        session: dreamvm_term::SelectedTermBuildSession,
        next: usize,
    },
    InsertNoop,
    Ready,
    Badarg,
    SystemLimit,
}

#[derive(Clone, Copy)]
pub(crate) enum ResidentEtsMatchResultStep {
    Root(usize),
    Nil,
    List(usize),
}

// The selected cursor retains its exact table snapshot without another allocation.
#[allow(clippy::large_enum_variant)]
pub(crate) enum ResidentEtsBinaryInfoStart {
    Table(Arc<ResidentEtsTable>),
    Key(Option<ResidentEtsBinaryInfoCursor>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResidentEtsTerminal {
    Ready,
    Badarg { cause: Option<&'static str> },
    SystemLimit,
}

pub(crate) enum ResidentEtsCandidateContinuation {
    PageBoundsCompare {
        table: Arc<ResidentEtsTable>,
    },
    PageRestart,
    PageBoundaryEndpoint {
        cursor: ResidentEtsFoldCursor,
    },
    PageEndpoint {
        cursor: ResidentEtsFoldCursor,
    },
    PageCompare {
        cursor: ResidentEtsFoldCursor,
    },
    PagePattern {
        table: Arc<ResidentEtsTable>,
    },
    Counter {
        route: ResidentEtsInsertRoute,
    },
    RawKeys {
        cursor: ResidentEtsRawKeyCursor,
        ordered: bool,
        seen_anchor: bool,
        candidate_live: bool,
    },
    Hash {
        table: Arc<ResidentEtsTable>,
        route: ResidentEtsHashTableQueryRoute,
        candidate: usize,
        collision_insertion: usize,
    },
    Ordered {
        table: Arc<ResidentEtsTable>,
        step: ResidentEtsOrderedTableQueryStep,
    },
    Bag {
        table: Arc<ResidentEtsTable>,
        selected: ResidentEtsHashTableSelectedRoute,
        objects: Vec<dreamvm_term::OwnedTerm>,
        candidate: usize,
    },
    Fold {
        cursor: ResidentEtsFoldCursor,
    },
    SelectDeleteKey,
}

pub(crate) struct ResidentEtsFoldCursor {
    source: ResidentEtsFoldSource,
    remaining: usize,
}

pub(crate) struct ResidentEtsElementProjection {
    source: dreamvm_term::OwnedTerm,
    paths: Box<[dreamvm_term::OwnedTermRolePath]>,
}

pub(crate) enum ResidentEtsElementProjectionStep {
    Advanced,
    Complete,
    Invalid,
}

// The hash snapshot remains the sole retained fold source across retries.
#[allow(clippy::large_enum_variant)]
pub(crate) enum ResidentEtsFoldSource {
    Hash(dreamvm_term::ResidentEtsHashSnapshot),
    HashSlots(dreamvm_term::ResidentEtsHashSlotCursor),
    Ordered(dreamvm_ets::ResidentEtsOrderedSnapshotCursor),
}

pub(crate) enum ResidentEtsInsertRoute {
    HashSelected {
        table: Arc<ResidentEtsTable>,
        selected: ResidentEtsHashTableSelectedRoute,
        objects: Option<Vec<dreamvm_term::OwnedTerm>>,
    },
    HashMissing {
        table: Arc<ResidentEtsTable>,
        route: ResidentEtsHashTableQueryRoute,
        collision_insertion: usize,
    },
    Ordered {
        table: Arc<ResidentEtsTable>,
        step: ResidentEtsOrderedTableQueryStep,
    },
    HashRetry {
        table: Arc<ResidentEtsTable>,
        failure: dreamvm_ets::ResidentEtsHashTablePrepareFailure,
    },
    OrderedRetry {
        table: Arc<ResidentEtsTable>,
        failure: dreamvm_ets::ResidentEtsOrderedTablePrepareFailure,
    },
    HashPrepared {
        table: Arc<ResidentEtsTable>,
        mutation: dreamvm_ets::ResidentEtsHashPreparedTableMutation,
    },
    OrderedPrepared {
        table: Arc<ResidentEtsTable>,
        mutation: dreamvm_ets::ResidentEtsOrderedTableMutation,
    },
}

pub(crate) enum ResidentEtsDeleteRoute {
    HashRetry {
        table: Arc<ResidentEtsTable>,
        failure: dreamvm_ets::ResidentEtsHashTableRemovalFailure,
    },
    HashPrepared {
        table: Arc<ResidentEtsTable>,
        mutation: dreamvm_ets::ResidentEtsHashPreparedTableMutation,
    },
    OrderedPrepared {
        table: Arc<ResidentEtsTable>,
        mutation: dreamvm_ets::ResidentEtsOrderedTableMutation,
    },
}

/// One bounded projection from the admitted ETS argument/root seats.
#[doc(hidden)]
pub enum ResidentEtsHeirDataProjection {
    /// Consume one current options-list cell.
    OptionsList(ProcessWord),
    /// Validate a single tuple option without constructing a list wrapper.
    OptionsTuple(ProcessWord),
    /// Project field two of the retained three-tuple option.
    GiftTuple(ProcessWord),
    /// Advance one cell toward an admitted `new/2` heir option.
    NewList {
        /// The admitted current list tail.
        cursor: ProcessWord,
        /// Cells still preceding the exact heir option.
        remaining: usize,
    },
}

/// Source role retained by one bounded ETS detach transaction.
#[doc(hidden)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ResidentEtsDetachSource {
    MatchPattern,
    RunCandidate,
    HeirData,
    InsertKey,
    InsertObject,
    DeleteObject,
}

/// Counter progress belongs to the existing ETS call owner. Every resident
/// source is visited by the same complete inventory as the point-call roots.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResidentEtsCounterPhase {
    Project,
    Decode,
    Prepare,
    Compute,
    Build,
    Import,
    Mutation,
}

pub(crate) struct ResidentEtsCounterOperation {
    fields: [ProcessWord; 4],
    arity: usize,
    position: i64,
    next: usize,
    pub(crate) values: [Option<num_bigint::BigInt>; 3],
    copy_remaining: Option<usize>,
    increment: bool,
    list: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum EtsUpdateStorage {
    Immediate,
    SelfContained(usize),
    RequiresResize,
}

pub(crate) struct ResidentEtsCounter {
    pub(crate) element: bool,
    pub(crate) no_resize_element: bool,
    pub(crate) immediate_element_updates: bool,
    pub(crate) element_list: Option<bool>,
    pub(crate) element_complete: bool,
    pub(crate) element_plan: Option<selected_ets_counter::ElementResultPlan>,
    pub(crate) operations_root: ProcessWord,
    pub(crate) operations_cursor: Option<ProcessWord>,
    pub(crate) pending_operation: Option<ProcessWord>,
    pub(crate) fields: Vec<ProcessWord>,
    pub(crate) replacement_root: Option<ProcessWord>,
    pub(crate) input: Option<selected_ets_counter::CounterInput>,
    pub(crate) recipe: Option<selected_ets_counter::CounterRecipe>,
    pub(crate) plan: Option<selected_ets_counter::CounterResultPlan>,
    pub(crate) next_field: usize,
    pub(crate) original_integers: Vec<Option<num_bigint::BigInt>>,
    pub(crate) keypos: Option<usize>,
    pub(crate) default_checked: bool,
    pub(crate) phase: ResidentEtsCounterPhase,
    pub(crate) missing: bool,
    pub(crate) prepared_plan: Option<PreparedTermBuildPlan>,
    pub(crate) operation_decode: Option<ResidentEtsCounterOperation>,
    pub(crate) field_copy_remaining: Option<usize>,
    pub(crate) preparation_work: usize,
    pub(crate) operation_copy_work: usize,
}

impl ResidentEtsCounter {
    pub(crate) fn root_count(&self) -> usize {
        self.fields
            .len()
            .checked_add(1)
            .and_then(|count| {
                count.checked_add(if self.operation_decode.is_some() {
                    4
                } else {
                    0
                })
            })
            .and_then(|count| count.checked_add(usize::from(self.operations_cursor.is_some())))
            .and_then(|count| count.checked_add(usize::from(self.pending_operation.is_some())))
            .and_then(|count| count.checked_add(usize::from(self.replacement_root.is_some())))
            .expect("counter root count overflowed")
    }

    pub(crate) fn visit_roots_mut<'roots>(
        &'roots mut self,
        mut visit: impl FnMut(&'roots mut ProcessWord),
    ) {
        if let Some(operation) = self.operation_decode.as_mut() {
            for field in &mut operation.fields {
                visit(field);
            }
        }
        visit(&mut self.operations_root);
        if let Some(cursor) = self.operations_cursor.as_mut() {
            visit(cursor);
        }
        if let Some(operation) = self.pending_operation.as_mut() {
            visit(operation);
        }
        for field in &mut self.fields {
            visit(field);
        }
        if let Some(replacement) = self.replacement_root.as_mut() {
            visit(replacement);
        }
    }
}

// Pagination state is immutable graph ownership and scalar progress only.
// Live operand coordinates remain in the existing holder root seats.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResidentEtsPagePattern {
    Select,
    Match,
    Object,
}

#[derive(Clone, Copy)]
pub(crate) struct ResidentEtsPaginationRequest {
    pub(crate) arity: u32,
    pub(crate) pattern: ResidentEtsPagePattern,
}

pub(crate) struct ResidentEtsEndpointFrame {
    cons: bool,
    arity: usize,
    next: usize,
}

#[derive(Default)]
pub(crate) struct ResidentEtsEndpointCompare {
    pub(crate) path: Vec<ResidentEtsEndpointFrame>,
    pub(crate) projected: usize,
    pub(crate) leaf_ready: bool,
    pub(crate) leaf_numeric_tags_differ: bool,
    pub(crate) equal_pending: bool,
    pub(crate) mode: ResidentEtsEndpointMode,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum ResidentEtsEndpointMode {
    #[default]
    Row,
    Lesser,
    Greater,
    BoundEqual,
}

pub(crate) enum ResidentEtsEndpointStep {
    Pending,
    Leaf,
    Ready(core::cmp::Ordering),
    Extrema { improves: bool, done: bool },
}

pub(crate) struct ResidentEtsPagination {
    pub(crate) table: Arc<ResidentEtsTable>,
    pub(crate) limit: usize,
    pub(crate) hash: bool,
    pub(crate) slot: usize,
    pub(crate) surplus: usize,
    pub(crate) chunk_size: i64,
    pub(crate) reverse_word: i64,
    pub(crate) reverse: bool,
    pub(crate) last_key: Option<dreamvm_term::OwnedTerm>,
    pub(crate) candidate_prepared: bool,
    pub(crate) resumed: bool,
    pub(crate) seek_complete: bool,
    pub(crate) initial_seek: bool,
    pub(crate) pattern_synthesized: bool,
    pub(crate) ordered_bounds: Option<selected_ets_page_bounds::OrderedBounds>,
    pub(crate) endpoint_root_ready: bool,
    pub(crate) endpoint_checked: bool,
    pub(crate) endpoint_compare: Option<ResidentEtsEndpointCompare>,
    pub(crate) ordered_rows: usize,
    pub(crate) endpoint_boundary: bool,
    pub(crate) single_bound_key: bool,
    pub(crate) chunked: bool,
    pub(crate) overflow_count: i64,
    pub(crate) buffered_count: usize,
    pub(crate) result_count: usize,
    pub(crate) buffer_complete: bool,
    pub(crate) visited: bool,
    pub(crate) stopped: bool,
    pub(crate) resume_key: Option<dreamvm_term::OwnedTerm>,
    pub(crate) end_condition: Option<dreamvm_term::OwnedTerm>,
    pub(crate) overflow: Option<dreamvm_term::OwnedTerm>,
    pub(crate) program_reference: Option<(dreamvm_term::Ref, dreamvm_term::MagicPayload)>,
    pub(crate) exhausted: bool,
}

crate::resident_owner_transfer::cold_custody_box!(
    pub(crate) struct ResidentEtsStageBox(pub(crate) ResidentEtsStage);
);
crate::resident_owner_transfer::cold_custody_box!(
    pub(crate) struct ResidentEtsCounterBox(pub(crate) ResidentEtsCounter);
);
crate::resident_owner_transfer::cold_custody_box!(
    pub(crate) struct ResidentEtsCounterSourceRetirementBox(
        pub(crate) ResidentEtsCounterSourceRetirement,
    );
);
crate::resident_owner_transfer::cold_custody_box!(
    pub(crate) struct ResidentEtsSourceDetachBox(
        pub(crate)  (
            ResidentEtsDetachSource,
            dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        ),
    );
);
crate::resident_owner_transfer::cold_plain_box!(
    pub(crate) struct SelectedTraceMatchCompileWorkspaceBox(
        pub(crate) SelectedTraceMatchCompileWorkspace,
    );
);
crate::resident_owner_transfer::cold_plain_box!(
    pub(crate) struct SelectedEtsPatternMatchWorkspaceBox(
        pub(crate) dreamvm_ets::SelectedEtsPatternMatchWorkspace,
    );
);
crate::resident_owner_transfer::cold_plain_box!(
    pub(crate) struct SelectedEtsInsertBatchBox(pub(crate) selected_ets_insert::Batch);
);
crate::resident_owner_transfer::cold_plain_box!(
    pub(crate) struct SelectedEtsInsertCancellationBox(
        pub(crate) selected_ets_insert::CancellationSources,
    );
);
crate::resident_owner_transfer::cold_plain_box!(
    pub(crate) struct SelectedEtsDeletePublicationBox(pub(crate) selected_ets_delete::Publication);
);
crate::resident_owner_transfer::cold_plain_box!(
    pub(crate) struct ResidentEtsPaginationBox(pub(crate) ResidentEtsPagination);
);

pub(crate) struct ResidentEtsHolder {
    pub(crate) retirement_token: Option<ResidentEtsClearRetirementOwner>,
    pub(crate) generation: core::num::NonZeroU64,
    pub(crate) resume_ip: usize,
    pub(crate) owner: ExecutionModuleDispatchBorrow,
    pub(crate) operation: ResidentEtsOperation,
    pub(crate) export_arity: u32,
    pub(crate) destination: ResidentOperandDestination,
    pub(crate) registry: Arc<ResidentEtsRegistry>,
    pub(crate) ets_super_user_target: Option<bool>,
    pub(crate) endpoint_badarg_cause: Option<&'static str>,
    pub(crate) lookup_element_index: Option<usize>,
    pub(crate) key_root: Option<ProcessWord>,
    pub(crate) candidate_root: Option<ProcessWord>,
    pub(crate) default_root: Option<ProcessWord>,
    pub(crate) result_root: Option<ProcessWord>,
    pub(crate) heir_data_root: Option<ProcessWord>,
    pub(crate) fold_fun_root: Option<ProcessWord>,
    pub(crate) fold_acc_root: Option<ProcessWord>,
    pub(crate) match_compile: Option<SelectedTraceMatchCompileWorkspaceBox>,
    pub(crate) match_program: Option<Arc<SelectedTraceMatchProgram>>,
    pub(crate) match_object_compile: Option<SelectedTraceMatchCompileWorkspaceBox>,
    pub(crate) match_evaluation: Option<SelectedEtsPatternMatchWorkspaceBox>,
    pub(crate) match_candidate: Option<dreamvm_term::OwnedTerm>,
    // Detached original row retained until scheduler postlease retirement.
    pub(crate) match_retirement: Option<dreamvm_term::OwnedTerm>,
    pub(crate) match_results: Vec<dreamvm_term::OwnedTerm>,
    pub(crate) match_binding_next: Option<usize>,
    pub(crate) match_binding_count: usize,
    pub(crate) match_row_count: usize,
    pub(crate) match_result_steps: Vec<ResidentEtsMatchResultStep>,
    pub(crate) source_detach: Option<ResidentEtsSourceDetachBox>,
    pub(crate) insert_batch: Option<SelectedEtsInsertBatchBox>,
    pub(crate) counter: Option<ResidentEtsCounterBox>,
    pub(crate) select_delete_table: Option<Arc<ResidentEtsTable>>,
    pub(crate) select_delete: Option<SelectedEtsDeletePublicationBox>,
    pub(crate) pagination: Option<ResidentEtsPaginationBox>,
    pub(crate) pagination_request: Option<ResidentEtsPaginationRequest>,
    pub(crate) tail_call: bool,
    pub(crate) stage: ResidentEtsStageBox,
}

const _: () = assert!(core::mem::size_of::<ResidentEtsHolder>() <= 512);

/// Disposition of the original selected counter publication action.
#[doc(hidden)]
pub enum ResidentEtsCounterCommitProgress {
    /// The original result is published and the action is complete.
    Published,
    /// An earlier cleanup still owns its retirement seat; retain this action.
    AwaitingRetirement,
    /// A stale mutation was consumed and the same holder restored its query.
    Restarted,
}

/// Next scheduler-owned action for one selected ETS point call.
#[doc(hidden)]
pub enum ResidentEtsAction {
    /// Advance one bounded canonical fixation preparation before result build.
    AdvanceFixation,
    /// Project the exact ordered continuation anchor into an existing root seat.
    ProjectPageResume,
    AdvanceCounter,
    BuildCounterResult,
    CommitCounter,
    /// Resume point routing after one bounded insert-batch transition.
    AdvanceInsertBatch,
    /// Freeze one exact directory generation and seed its nil tail.
    BeginAll,
    /// Build one public table handle onto the retained list tail.
    BuildAllItem,
    /// Publish the completed version-bound table list.
    FinishAll,
    /// Publish one exact self-reply before advancing its retained progress.
    PublishAllReply,
    /// Build one frozen scalar or identity `ets:info/2` result.
    BuildInfo,
    /// Freeze one table version and seed a nil tail for binary diagnostics.
    /// Admit one bounded fixation observation and seed its inventoried tail.
    BeginInfoFixation,
    /// Copy one revision-qualified per-process fixation count.
    AdvanceInfoFixation,
    /// Build one PID/count cell or the final clock/list tuple.
    BuildInfoFixationItem,
    /// Publish completed fixation information and withdraw its observation.
    FinishInfoFixation,
    BeginInfoBinary,
    /// Advance one source-free table or object-graph observation step.
    AdvanceInfoBinary,
    /// Build one `{BinaryId, Size, Refcount}` cell onto the retained tail.
    BuildInfoBinaryItem,
    /// Publish the complete binary descriptor list.
    FinishInfoBinary,
    /// Project a three-element heir option's transfer data into an inventoried
    /// holder slot.
    ProjectHeirData,
    /// Detach the projected heir data into table-owned storage.
    DetachHeirData,
    /// Qualify the original recipient before any gift graph detachment.
    QualifyGiveAway,
    /// Commit the original table transfer after its return and ingress exist.
    CommitGiveAway,
    /// Allocate one unpublished table draft and exact handle shell.
    PrepareCreate,
    /// Build the anonymous tid result before directory publication.
    BuildCreateResult,
    /// Atomically publish the prepared table after its result exists.
    CommitCreate,
    /// Atomically remove one exact live table from every directory index.
    CommitDeleteTable,
    /// Publish one prepared empty object version after its numeric result exists.
    CommitClearObjects,
    /// Freeze one exact table version for a forward or reverse fold.
    BeginFold,
    /// Import or finish at most one object from the frozen fold version.
    AdvanceFold,
    /// Advance at most one selected raw ETS key under the process budget.
    AdvanceRawKeys,
    /// Detach the inventoried ETS pattern for bounded compilation.
    DetachMatchPattern,
    /// Validate one bounded slice of the standalone ETS pattern.
    AdvanceMatchPatternCompile,
    /// Prepare a completed table program as its canonical magic reference.
    BuildCompiledMatchSpec,
    /// Project one inventoried input cell without advancing on refusal.
    AdvanceCompiledMatchSpecRun,
    /// Detach the exact current input head.
    DetachCompiledMatchSpecSource,
    /// Cons an imported matched value onto the original resident accumulator.
    BuildCompiledMatchSpecCons,
    /// Advance exact matched-object survivor preparation and publication.
    AdvanceSelectDelete,
    /// Compare one bounded slice of a frozen object with the compiled pattern.
    AdvanceMatchCandidate,
    /// Publish one retained canonical pattern binding under scheduler authority.
    ExtractMatchBinding,
    /// Stage and seal one bounded slice of the nested binding result lists.
    AdvanceMatchResultPlan,
    /// Project the configured tuple key into an inventoried holder slot.
    ProjectInsertKey,
    /// Validate the authored tuple at the configured key position.
    ValidateDeleteObject,
    /// Detach the validated authored object for exact comparison.
    DetachDeleteObject,
    /// Import one table-owned collision candidate for exact comparison.
    ImportCandidate,
    /// Import and build the final lookup result.
    ImportResult,
    /// Copy at most one table-owned object into the bounded lookup recipe.
    AdvanceLookup,
    /// Detach the already projected key into table-owned storage.
    DetachInsertKey,
    /// Detach the complete source object into table-owned storage.
    DetachInsertObject,
    /// Prepare and publish one exact set or ordered-set point mutation.
    CommitInsert,
    /// Publish one allocation-complete exact-key bucket removal.
    CommitDelete,
    /// Publish one allocation-complete removal and its retained result.
    CommitTake,
    /// Publish canonical nil for a missing lookup.
    LookupMissing,
    /// Publish the exact retained default for a missing `lookup_element/4` key.
    LookupElementDefault(ProcessWord),
    /// Publish one boolean membership result.
    Boolean(bool),
    /// The result is installed and may publish X0 plus the continuation.
    Ready,
    /// Raise the operation's canonical `badarg` without replaying table work.
    Badarg,
    /// Raise the canonical `system_limit` creation failure.
    SystemLimit,
}

pub(crate) fn resolve_resident_ets_locator(
    registry: &ResidentEtsRegistry,
    locator: RegionSetTermRef<'_>,
) -> Result<ResidentEtsTableLookup, ()> {
    if let Some(name) = locator.as_atom().map_err(|_| ())? {
        return Ok(registry.resolve_name(&name));
    }
    if let Some(lookup) = locator
        .with_magic_ref(|identity, payload| registry.resolve_tid(identity, Some(payload)))
        .map_err(|_| ())?
    {
        return Ok(lookup);
    }
    if let Some(lookup) = locator
        .with_ordinary_ref(|identity| registry.resolve_tid(identity, None))
        .map_err(|_| ())?
    {
        return Ok(lookup);
    }
    Ok(ResidentEtsTableLookup::InvalidReference)
}

pub(crate) struct ResidentEtsPageHeader {
    pub(crate) limit: i64,
    pub(crate) reverse: i64,
    pub(crate) overflow_count: i64,
    pub(crate) slot: usize,
    pub(crate) program: Arc<SelectedTraceMatchProgram>,
    pub(crate) reference: dreamvm_term::Ref,
    pub(crate) payload: dreamvm_term::MagicPayload,
}

pub(crate) fn parse_resident_ets_page_header(
    context: &dreamvm_process::ProcessTermContext<'_>,
    registry: &ResidentEtsRegistry,
    word: ProcessWord,
    hash: bool,
) -> Result<Option<ResidentEtsPageHeader>, ()> {
    with_selected_resident_term(context, word, |term| {
        let Some(parsed) = term
            .with_tuple(|tuple| {
                if tuple.arity() != if hash { 6 } else { 8 } {
                    return Ok(None);
                }
                let limit = tuple
                    .with_element(if hash { 2 } else { 3 }, |field| field.as_small())
                    .map_err(|_| ())?;
                let reverse = if hash {
                    Some(0)
                } else {
                    tuple
                        .with_element(6, |field| field.as_small())
                        .map_err(|_| ())?
                };
                let overflow_count = tuple
                    .with_element(if hash { 5 } else { 7 }, |field| field.as_small())
                    .map_err(|_| ())?;
                let (Some(limit), Some(reverse), Some(overflow_count)) =
                    (limit, reverse, overflow_count)
                else {
                    return Ok(None);
                };
                let slot = if hash {
                    if limit < 0 || overflow_count < 0 {
                        return Ok(None);
                    }
                    let slot = tuple
                        .with_element(1, |field| field.as_small())
                        .map_err(|_| ())?;
                    match slot {
                        Some(-1) => 16,
                        Some(slot) if (0..=16).contains(&slot) => slot as usize,
                        _ => return Ok(None),
                    }
                } else {
                    0
                };
                let overflow = tuple
                    .with_element(if hash { 4 } else { 5 }, |field| {
                        Ok::<_, ()>(
                            field.is_nil() || field.with_cons(|_, _| ()).map_err(|_| ())?.is_some(),
                        )
                    })
                    .map_err(|_| ())??;
                if !overflow {
                    return Ok(None);
                }
                let program = tuple
                    .with_element(if hash { 3 } else { 4 }, |field| {
                        field
                            .with_magic_ref(|identity, payload| {
                                dreamvm_ets::SelectedEtsCompiledMatchSpec::from_reference(
                                    registry.identity_domain(),
                                    identity,
                                    Some(payload),
                                )
                                .map(|program| {
                                    (Arc::clone(program), identity.clone(), payload.clone())
                                })
                            })
                            .map_err(|_| ())
                    })
                    .map_err(|_| ())??;
                let Some((program, reference, payload)) = program.flatten() else {
                    return Ok(None);
                };
                Ok(Some(ResidentEtsPageHeader {
                    limit,
                    reverse,
                    overflow_count,
                    slot,
                    program,
                    reference,
                    payload,
                }))
            })
            .map_err(|_| ())?
        else {
            return Ok(None);
        };
        parsed
    })
}

pub(crate) enum ParsedResidentEtsSetOption {
    Protection(dreamvm_ets::AccessMode),
    Heir { pid: Option<Pid>, gift: bool },
}

pub(crate) fn parse_resident_ets_set_option(
    context: &dreamvm_process::ProcessTermContext<'_>,
    registry: &ResidentEtsRegistry,
    word: ExecutionWord,
) -> Result<Option<ParsedResidentEtsSetOption>, ()> {
    with_selected_resident_term(context, word, |option| {
        let Some(parsed) = option
            .with_tuple(|tuple| {
                let arity = tuple.arity();
                if !matches!(arity, 2 | 3) {
                    return Ok(None);
                }
                let key = match tuple.with_element(0, |field| field.as_atom()) {
                    Ok(Ok(Some(key))) => key,
                    Ok(Err(_)) => return Err(()),
                    _ => return Ok(None),
                };
                match key.as_str() {
                    "protection" if arity == 2 => {
                        let access = match tuple.with_element(1, |field| field.as_atom()) {
                            Ok(Ok(Some(atom))) => match atom.as_str() {
                                "private" => dreamvm_ets::AccessMode::Private,
                                "protected" => dreamvm_ets::AccessMode::Protected,
                                "public" => dreamvm_ets::AccessMode::Public,
                                _ => return Ok(None),
                            },
                            Ok(Err(_)) => return Err(()),
                            _ => return Ok(None),
                        };
                        Ok(Some(ParsedResidentEtsSetOption::Protection(access)))
                    }
                    "heir" => {
                        let heir =
                            tuple.with_element(1, |field| -> Result<Option<Option<Pid>>, ()> {
                                if arity == 2
                                    && field
                                        .as_atom()
                                        .map_err(|_| ())?
                                        .is_some_and(|atom| atom.as_str() == "none")
                                {
                                    return Ok(Some(None));
                                }
                                Ok(field
                                    .with_pid(Clone::clone)
                                    .map_err(|_| ())?
                                    .filter(|pid| {
                                        pid.local_parts(registry.identity_domain()).is_some()
                                    })
                                    .map(Some))
                            });
                        match heir {
                            Ok(Ok(Some(pid))) => Ok(Some(ParsedResidentEtsSetOption::Heir {
                                pid,
                                gift: arity == 3,
                            })),
                            Ok(Err(_)) => Err(()),
                            _ => Ok(None),
                        }
                    }
                    _ => Ok(None),
                }
            })
            .map_err(|_| ())?
        else {
            return Ok(None);
        };
        parsed
    })
}

pub(crate) struct ParsedResidentEtsCreateOptions {
    pub(crate) options: ResidentEtsCreateOptions,
    heir_data_option: Option<usize>,
}

pub(crate) fn parse_resident_ets_create_options(
    context: &dreamvm_process::ProcessTermContext<'_>,
    registry: &ResidentEtsRegistry,
    word: ExecutionWord,
) -> Result<ParsedResidentEtsCreateOptions, ()> {
    with_selected_resident_term(context, word, |list| {
        let mut options = ResidentEtsCreateOptions::default();
        let mut heir_data_option = None;
        let mut option_ordinal = 0usize;
        let mut rejected = false;
        let mut is_decentralized_counters = false;
        let mut decentralized_counters_option: Option<bool> = None;
        let visit = list.visit_list(usize::MAX, |item| {
            let RegionSetListItem::Element(option) = item else {
                rejected = true;
                return false;
            };
            let current_ordinal = option_ordinal;
            option_ordinal = match option_ordinal.checked_add(1) {
                Some(next) => next,
                None => {
                    rejected = true;
                    return false;
                }
            };
            if let Ok(Some(atom)) = option.as_atom() {
                match atom.as_str() {
                    // OTP treats the default `set` and `protected` atoms as
                    // no-ops, rather than undoing an earlier option.
                    "set" | "protected" => {}
                    "bag" => options.table_type = dreamvm_ets::TableType::Bag,
                    "duplicate_bag" => {
                        options.table_type = dreamvm_ets::TableType::DuplicateBag;
                    }
                    "ordered_set" => {
                        is_decentralized_counters = true;
                        options.table_type = dreamvm_ets::TableType::OrderedSet;
                    }
                    "public" => options.access = dreamvm_ets::AccessMode::Public,
                    "private" => options.access = dreamvm_ets::AccessMode::Private,
                    "named_table" => options.named_table = true,
                    "compressed" => options.compressed = true,
                    _ => rejected = true,
                }
                return !rejected;
            }
            let parsed = option
                .with_tuple(|tuple| -> Result<bool, ()> {
                    let arity = tuple.arity();
                    if !matches!(arity, 2 | 3) {
                        return Ok(false);
                    }
                    let key = match tuple.with_element(0, |field| field.as_atom()) {
                        Ok(Ok(Some(key))) => key,
                        _ => return Ok(false),
                    };
                    let parsed = if arity == 3 {
                        if key.as_str() != "heir" {
                            false
                        } else {
                            match tuple.with_element(1, |field| {
                                field.with_pid(Clone::clone).map_err(|_| ())
                            }) {
                                Ok(Ok(Some(pid)))
                                    if pid.local_parts(registry.identity_domain()).is_some() =>
                                {
                                    options.heir = Some((pid, None));
                                    heir_data_option = Some(current_ordinal);
                                    true
                                }
                                _ => false,
                            }
                        }
                    } else {
                        match key.as_str() {
                            "keypos" => match tuple.with_element(1, |field| field.as_small()) {
                                Ok(Some(value)) if value > 0 => {
                                    options.keypos = usize::try_from(value)
                                        .expect("a positive signed small fits the host usize");
                                    true
                                }
                                _ => false,
                            },
                            "read_concurrency" => {
                                match tuple.with_element(1, |field| field.as_atom()) {
                                    Ok(Ok(Some(value)))
                                        if matches!(value.as_str(), "true" | "false") =>
                                    {
                                        options.read_concurrency = value.as_str() == "true";
                                        true
                                    }
                                    _ => false,
                                }
                            }
                            "decentralized_counters" => {
                                match tuple.with_element(1, |field| field.as_atom()) {
                                    Ok(Ok(Some(value)))
                                        if matches!(value.as_str(), "true" | "false") =>
                                    {
                                        decentralized_counters_option =
                                            Some(value.as_str() == "true");
                                        true
                                    }
                                    _ => false,
                                }
                            }
                            "write_concurrency" => tuple
                                .with_element(
                                    1,
                                    |field| -> Result<Option<dreamvm_ets::WriteConcurrency>, ()> {
                                        if let Some(value) = field.as_atom().map_err(|_| ())? {
                                            return Ok(match value.as_str() {
                                                "false" => Some(dreamvm_ets::WriteConcurrency::Off),
                                                "true" => Some(dreamvm_ets::WriteConcurrency::On),
                                                "auto" => Some(dreamvm_ets::WriteConcurrency::Auto),
                                                _ => None,
                                            });
                                        }
                                        let nested = field
                                            .with_tuple(
                                                |pair| -> Result<
                                                    Option<dreamvm_ets::WriteConcurrency>,
                                                    (),
                                                > {
                                                    if pair.arity() != 2 {
                                                        return Ok(None);
                                                    }
                                                    let tag = pair
                                                        .with_element(0, |part| part.as_atom())
                                                        .map_err(|_| ())?
                                                        .map_err(|_| ())?
                                                        .ok_or(())?;
                                                    if tag.as_str()
                                                        != "debug_hash_fixed_number_of_locks"
                                                    {
                                                        return Ok(None);
                                                    }
                                                    let requested = pair
                                                        .with_element(1, |part| part.as_small())
                                                        .map_err(|_| ())?
                                                        .filter(|count| {
                                                            (1..=32_768).contains(count)
                                                        });
                                                    Ok(requested.map(|count| {
                                                    let requested = count as u32;
                                                    let reduced = 1u32
                                                        << (u32::BITS
                                                            - 1
                                                            - requested.leading_zeros());
                                                    dreamvm_ets::WriteConcurrency::ExplicitLocks(
                                                        reduced.max(64),
                                                    )
                                                }))
                                                },
                                            )
                                            .ok()
                                            .flatten()
                                            .and_then(Result::ok)
                                            .flatten();
                                        Ok(nested)
                                    },
                                )
                                .ok()
                                .and_then(Result::ok)
                                .flatten()
                                .is_some_and(|value| {
                                    match value {
                                        dreamvm_ets::WriteConcurrency::Auto
                                        | dreamvm_ets::WriteConcurrency::ExplicitLocks(_) => {
                                            is_decentralized_counters = true;
                                        }
                                        dreamvm_ets::WriteConcurrency::On => {
                                            if options.table_type
                                                != dreamvm_ets::TableType::OrderedSet
                                            {
                                                is_decentralized_counters = false;
                                            }
                                        }
                                        dreamvm_ets::WriteConcurrency::Off => {}
                                    }
                                    options.write_concurrency = value;
                                    true
                                }),
                            "heir" => tuple
                                .with_element(1, |field| -> Result<Option<Pid>, ()> {
                                    if field
                                        .as_atom()
                                        .map_err(|_| ())?
                                        .is_some_and(|atom| atom.as_str() == "none")
                                    {
                                        return Ok(None);
                                    }
                                    let pid = field.with_pid(Clone::clone).map_err(|_| ())?;
                                    Ok(pid.filter(|pid| {
                                        pid.local_parts(registry.identity_domain()).is_some()
                                    }))
                                })
                                .ok()
                                .and_then(Result::ok)
                                .is_some_and(|heir| {
                                    options.heir = heir.map(|pid| (pid, None));
                                    heir_data_option = None;
                                    true
                                }),
                            _ => false,
                        }
                    };
                    Ok(parsed)
                })
                .ok()
                .flatten()
                .and_then(Result::ok)
                .unwrap_or(false);
            if !parsed {
                rejected = true;
            }
            !rejected
        });
        if rejected
            || !matches!(visit, Ok(RegionSetListVisit::Proper { .. }))
            || (options.table_type == dreamvm_ets::TableType::OrderedSet
                && matches!(
                    options.write_concurrency,
                    dreamvm_ets::WriteConcurrency::ExplicitLocks(_)
                ))
        {
            return Err(());
        }
        options.decentralized_counters =
            decentralized_counters_option.unwrap_or(is_decentralized_counters);
        Ok(ParsedResidentEtsCreateOptions {
            options,
            heir_data_option,
        })
    })
}

// Preserve inline scheduler handoffs without allocating on the Err path.
#[allow(clippy::result_large_err)]
impl ProcessImpl {
    pub(crate) fn validate_ets_request(
        &self,
        request: &ResidentEtsRequest,
    ) -> Result<(), ResidentEtsFailure> {
        let same_owner = self
            .dispatch_module
            .as_ref()
            .is_some_and(|owner| request.owner.same_owner(owner));
        self.validate_ets_request_geometry(request, same_owner)
    }

    pub(crate) fn validate_ets_request_geometry(
        &self,
        request: &ResidentEtsRequest,
        same_owner: bool,
    ) -> Result<(), ResidentEtsFailure> {
        let Some(holder) = self.resident_ets.as_ref() else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        if self.ip != request.resume_ip
            || !same_owner
            || holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || holder.operation != request.operation
            || !holder.owner.same_dispatch_owner(&request.owner)
            || holder.destination != request.destination
            || !self.prepared_operand_destination_matches(Register::X(0), request.destination)
        {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        Ok(())
    }

    pub(crate) fn begin_ets_settlement(
        &mut self,
        owner: ExecutionModuleDispatchBorrow,
        operation: ResidentEtsOperation,
        export_arity: u32,
        registry: Arc<ResidentEtsRegistry>,
    ) -> Result<(), ResidentEtsFailure> {
        if self.resident_ets.is_some() {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        let next_generation = self
            .next_resident_ets_generation
            .get()
            .checked_add(1)
            .and_then(core::num::NonZeroU64::new)
            .ok_or(ResidentEtsFailure::RequestExhausted)?;
        // Reserve the sole holder before any destination, generation or source moves.
        let holder_spare = ReservedRetirementBox::<ResidentEtsHolder>::try_reserve()?;
        let stage_spare = ReservedRetirementBox::<ResidentEtsStage>::try_reserve()?;
        let counter_spare = matches!(
            operation,
            ResidentEtsOperation::UpdateCounter
                | ResidentEtsOperation::UpdateCounterDefault
                | ResidentEtsOperation::UpdateElement
                | ResidentEtsOperation::UpdateElementDefault
        )
        .then(ReservedRetirementBox::<ResidentEtsCounter>::try_reserve)
        .transpose()?;
        let retirement_token = ResidentEtsClearRetirementOwner::try_new(
            self.next_resident_ets_generation,
            self.ip,
            self.pid.clone(),
            Arc::downgrade(&registry),
        )?;
        let destination = match self.reserve_operand_destination(Register::X(0)) {
            Ok(destination) => destination,
            Err(_) => return Err(ResidentEtsFailure::DestinationReservation),
        };
        let generation = self.next_resident_ets_generation;
        self.next_resident_ets_generation = next_generation;
        let admitted = ResidentEtsOwner::from_reserved(
            holder_spare,
            ResidentEtsHolder {
                retirement_token: Some(retirement_token),
                pagination: None,
                pagination_request: None,
                generation,
                resume_ip: self.ip,
                owner: owner.shared_dispatch_borrow(),
                operation,
                export_arity,
                destination,
                registry,
                ets_super_user_target: None,
                endpoint_badarg_cause: None,
                lookup_element_index: None,
                key_root: matches!(
                    operation,
                    ResidentEtsOperation::CompileMatchSpec | ResidentEtsOperation::RunMatchSpec
                )
                .then_some(self.x_regs[0])
                .or_else(|| {
                    matches!(
                        operation,
                        ResidentEtsOperation::UpdateCounter
                            | ResidentEtsOperation::UpdateCounterDefault
                            | ResidentEtsOperation::UpdateElement
                            | ResidentEtsOperation::UpdateElementDefault
                            | ResidentEtsOperation::MatchObject
                            | ResidentEtsOperation::Match
                            | ResidentEtsOperation::Select
                            | ResidentEtsOperation::SelectReverse
                            | ResidentEtsOperation::SelectDelete
                            | ResidentEtsOperation::SelectReplace
                            | ResidentEtsOperation::SelectCount
                            | ResidentEtsOperation::RawNext
                            | ResidentEtsOperation::RawPrevious
                            | ResidentEtsOperation::Slot
                            | ResidentEtsOperation::NextLookup
                            | ResidentEtsOperation::PreviousLookup
                            | ResidentEtsOperation::LookupBinaryInfo
                    )
                    .then_some(self.x_regs[1])
                }),
                candidate_root: None,
                default_root: matches!(
                    operation,
                    ResidentEtsOperation::LookupElementDefault
                        | ResidentEtsOperation::UpdateCounterDefault
                        | ResidentEtsOperation::UpdateElementDefault
                )
                .then_some(self.x_regs[3]),
                result_root: None,
                heir_data_root: None,
                fold_fun_root: matches!(
                    operation,
                    ResidentEtsOperation::FoldLeft | ResidentEtsOperation::FoldRight
                )
                .then_some(self.x_regs[0]),
                fold_acc_root: (operation == ResidentEtsOperation::RunMatchSpec)
                    .then_some(self.x_regs[2])
                    .or_else(|| {
                        matches!(
                            operation,
                            ResidentEtsOperation::FoldLeft | ResidentEtsOperation::FoldRight
                        )
                        .then_some(self.x_regs[1])
                    }),
                match_compile: None,
                match_program: None,
                match_object_compile: None,
                match_evaluation: None,
                match_candidate: None,
                match_retirement: None,
                match_results: Vec::new(),
                match_binding_next: None,
                match_binding_count: 0,
                match_row_count: 0,
                match_result_steps: Vec::new(),
                source_detach: None,
                insert_batch: None,
                counter: counter_spare.map(|spare| {
                    ResidentEtsCounterBox(spare.fill(ResidentEtsCounter {
                        element: matches!(
                            operation,
                            ResidentEtsOperation::UpdateElement
                                | ResidentEtsOperation::UpdateElementDefault
                        ),
                        element_list: None,
                        element_complete: false,
                        element_plan: None,
                        operations_root: self.x_regs[2],
                        operations_cursor: None,
                        pending_operation: None,
                        fields: Vec::new(),
                        replacement_root: None,
                        input: None,
                        recipe: None,
                        plan: None,
                        next_field: 0,
                        original_integers: Vec::new(),
                        no_resize_element: true,
                        immediate_element_updates: true,
                        keypos: None,
                        default_checked: matches!(
                            operation,
                            ResidentEtsOperation::UpdateCounter
                                | ResidentEtsOperation::UpdateElement
                        ),
                        phase: ResidentEtsCounterPhase::Project,
                        missing: false,
                        prepared_plan: None,
                        operation_decode: None,
                        field_copy_remaining: None,
                        preparation_work: 0,
                        operation_copy_work: 0,
                    }))
                }),
                select_delete_table: None,
                select_delete: None,
                tail_call: false,
                stage: ResidentEtsStageBox(stage_spare.fill(
                    if matches!(
                        operation,
                        ResidentEtsOperation::All | ResidentEtsOperation::InternalRequestAll
                    ) {
                        ResidentEtsStage::AllStart {
                            request_identity: None,
                        }
                    } else if operation == ResidentEtsOperation::CompileMatchSpec {
                        ResidentEtsStage::MatchPatternDetach { table: None }
                    } else {
                        ResidentEtsStage::ResolveTable
                    },
                )),
            },
        );
        self.resident_ets = admitted;
        self.record_saved_otp_argument_register_count(export_arity as usize);
        Ok(())
    }

    /// Withdraw detached on-load pattern sources after the running owner ends.
    #[doc(hidden)]
    pub fn take_on_load_trace_retirement(
        &mut self,
    ) -> Option<dreamvm_bif_erlang::trace::SelectedOnLoadTraceRetirement> {
        self.cold
            .as_mut_opt()
            .and_then(|cold| cold.pending_on_load_trace_retirement.take())
            .map(|boxed| {
                let [retirement] = *boxed;
                retirement
            })
    }

    /// Withdraw the original selected table row after the running owner ends.
    /// The detached owner carries no resident execution word.
    #[doc(hidden)]
    pub fn take_ets_candidate_retirement(&mut self) -> Option<dreamvm_term::OwnedTerm> {
        self.resident_ets
            .as_mut()
            .and_then(|holder| holder.match_retirement.take())
    }

    /// Withdraw displaced table storage only after the running owner ends.
    #[doc(hidden)]
    pub fn take_ets_clear_retirement(&mut self) -> Option<ResidentEtsClearRetirementOwner> {
        self.pending_ets_clear_retirement.take()
    }

    /// Restore the unique emptied cleanup slot only to its exact operation.
    #[doc(hidden)]
    pub fn restore_ets_retirement_token(
        &mut self,
        token: ResidentEtsClearRetirementOwner,
    ) -> Option<ResidentEtsClearRetirementOwner> {
        let Some(holder) = self.resident_ets.as_mut() else {
            return Some(token);
        };
        if !token.is_empty()
            || self.pid != *token.pid()
            || !std::ptr::eq(token.registry().as_ptr(), Arc::as_ptr(&holder.registry))
            || holder.generation != token.generation()
            || holder.resume_ip != token.resume_ip()
        {
            return Some(token);
        }
        assert!(
            holder.retirement_token.is_none(),
            "one operation owns one cleanup slot"
        );
        assert!(
            self.pending_ets_clear_retirement.is_none(),
            "restore follows receipt withdrawal"
        );
        holder.retirement_token = Some(token);
        None
    }

    /// Withdraw all clear storage through exact terminal ownership.
    #[doc(hidden)]
    pub fn take_ets_clear_cancellation(&mut self) -> Option<ResidentEtsClearRetirementOwner> {
        self.cancel_ets_holders_from(0);
        self.pending_ets_clear_retirement.take()
    }

    pub(crate) fn withdraw_ets_clear_receipt(&mut self) {
        if self.resident_ets.as_ref().is_some_and(|holder| {
            matches!(
                *holder.stage,
                ResidentEtsStage::InfoFixationStart { .. } | ResidentEtsStage::InfoFixation { .. }
            )
        }) {
            self.withdraw_ets_stage_source();
            return;
        }
        if self
            .resident_ets
            .as_ref()
            .is_some_and(|holder| matches!(*holder.stage, ResidentEtsStage::FixationBuild { .. }))
        {
            self.withdraw_ets_stage_source();
            return;
        }
        let Some(holder) = self.resident_ets.as_mut() else {
            return;
        };
        if matches!(
            holder.operation,
            ResidentEtsOperation::RawFirst
                | ResidentEtsOperation::RawLast
                | ResidentEtsOperation::RawNext
                | ResidentEtsOperation::RawPrevious
        ) && matches!(
            &*holder.stage,
            ResidentEtsStage::RawStart { .. }
                | ResidentEtsStage::RawKeys { .. }
                | ResidentEtsStage::CandidateImport { .. }
                | ResidentEtsStage::ResultImport { .. }
        ) {
            let stage = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
            let retirement = self.pending_ets_clear_retirement.get_or_insert_with(|| {
                ResidentEtsClearRetirementOwner::fill(
                    &mut holder.retirement_token,
                    ResidentEtsClearRetirementState::empty(),
                )
            });
            let source = retirement.counter_source.get_or_insert_with(|| {
                box_array(ResidentEtsCounterSourceRetirement {
                    match_compile: None,
                    match_program: None,
                    match_candidate: None,
                    match_retirement: None,
                    element_plan: None,
                    stage: None,
                    input: None,
                    recipe: None,
                    plan: None,
                    prepared_plan: None,
                    decoded_values: None,
                    original_integers: None,
                })
            });
            if source[0].stage.is_some() {
                // A first-key cursor may already await postlease retirement.
                // Its one-key import can be cancelled before that receipt drains.
                let ResidentEtsStage::ResultImport { mut owned, plan } = stage else {
                    unreachable!("only a first-key import can follow a retired raw cursor")
                };
                assert!(source[0].match_retirement.is_none() && source[0].prepared_plan.is_none());
                source[0].match_retirement = owned.as_mut().and_then(Vec::pop);
                assert!(owned.as_ref().is_none_or(Vec::is_empty));
                source[0].prepared_plan = plan;
            } else {
                source[0].stage = Some(stage);
            }
            return;
        }
        if let Some(pagination) = holder.pagination.take() {
            let source = ResidentEtsCounterSourceRetirement {
                match_compile: holder
                    .match_compile
                    .take()
                    .map(SelectedTraceMatchCompileWorkspaceBox::into_inner),
                match_program: holder.match_program.take(),
                match_candidate: holder.match_candidate.take(),
                match_retirement: holder.match_retirement.take(),
                element_plan: None,
                stage: Some(core::mem::replace(
                    &mut *holder.stage,
                    ResidentEtsStage::Badarg,
                )),
                input: None,
                recipe: None,
                plan: None,
                prepared_plan: None,
                decoded_values: None,
                original_integers: None,
            };
            let retirement = self.pending_ets_clear_retirement.get_or_insert_with(|| {
                ResidentEtsClearRetirementOwner::fill(
                    &mut holder.retirement_token,
                    ResidentEtsClearRetirementState::empty(),
                )
            });
            assert!(retirement.pagination.is_none() && retirement.counter_source.is_none());
            retirement.select_publication =
                Some(box_array(selected_ets_delete::Publication::for_retirement(
                    Arc::clone(&pagination.table),
                    core::mem::take(&mut holder.match_results),
                )));
            retirement.pagination = Some(pagination.0);
            retirement.counter_source = Some(box_array(source));
            return;
        }
        if matches!(
            holder.operation,
            ResidentEtsOperation::Rename
                | ResidentEtsOperation::SetOptions
                | ResidentEtsOperation::GiveAway
        ) {
            if !matches!(
                *holder.stage,
                ResidentEtsStage::RenameBuild { .. }
                    | ResidentEtsStage::SetOptions { .. }
                    | ResidentEtsStage::SetOptionsBuild { .. }
                    | ResidentEtsStage::GiveAway { .. }
            ) {
                return;
            }
            let source = ResidentEtsCounterSourceRetirement {
                match_compile: None,
                match_program: None,
                match_candidate: None,
                match_retirement: holder.match_retirement.take(),
                element_plan: None,
                stage: Some(core::mem::replace(
                    &mut *holder.stage,
                    ResidentEtsStage::Badarg,
                )),
                input: None,
                recipe: None,
                plan: None,
                prepared_plan: None,
                decoded_values: None,
                original_integers: None,
            };
            let retirement = self.pending_ets_clear_retirement.get_or_insert_with(|| {
                ResidentEtsClearRetirementOwner::fill(
                    &mut holder.retirement_token,
                    ResidentEtsClearRetirementState::empty(),
                )
            });
            assert!(retirement.counter_source.is_none());
            retirement.counter_source = Some(box_array(source));
            return;
        }
        if matches!(
            holder.operation,
            ResidentEtsOperation::SelectCount | ResidentEtsOperation::SelectReplace
        ) {
            if matches!(
                *holder.stage,
                ResidentEtsStage::Ready | ResidentEtsStage::Badarg | ResidentEtsStage::SystemLimit
            ) && holder.match_compile.is_none()
                && holder.match_program.is_none()
                && holder.match_candidate.is_none()
                && holder.match_retirement.is_none()
                && holder.select_delete.is_none()
                && holder.select_delete_table.is_none()
                && holder.match_results.is_empty()
            {
                return;
            }
            let source = ResidentEtsCounterSourceRetirement {
                match_compile: holder
                    .match_compile
                    .take()
                    .map(SelectedTraceMatchCompileWorkspaceBox::into_inner),
                match_program: holder.match_program.take(),
                match_candidate: holder.match_candidate.take(),
                match_retirement: holder.match_retirement.take(),
                stage: Some(std::mem::replace(
                    &mut *holder.stage,
                    ResidentEtsStage::Badarg,
                )),
                element_plan: None,
                input: None,
                recipe: None,
                plan: None,
                prepared_plan: None,
                decoded_values: None,
                original_integers: None,
            };
            let retirement = self.pending_ets_clear_retirement.get_or_insert_with(|| {
                ResidentEtsClearRetirementOwner::fill(
                    &mut holder.retirement_token,
                    ResidentEtsClearRetirementState::empty(),
                )
            });
            assert!(retirement.counter_source.is_none());
            retirement.counter_source = Some(box_array(source));
            retirement.select_publication = holder
                .select_delete
                .take()
                .map(|boxed| boxed.0)
                .or_else(|| {
                    holder.select_delete_table.take().map(|table| {
                        box_array(selected_ets_delete::Publication::for_retirement(
                            table,
                            core::mem::take(&mut holder.match_results),
                        ))
                    })
                });
            assert!(
                holder.match_results.is_empty(),
                "replacement results retain their table cohort"
            );
            return;
        }
        if let Some(counter) = holder.counter.as_deref_mut() {
            let stage = if matches!(
                *holder.stage,
                ResidentEtsStage::Ready | ResidentEtsStage::Badarg | ResidentEtsStage::SystemLimit
            ) {
                None
            } else {
                Some(std::mem::replace(
                    &mut *holder.stage,
                    ResidentEtsStage::Badarg,
                ))
            };
            let source = ResidentEtsCounterSourceRetirement {
                match_compile: None,
                match_program: None,
                match_candidate: None,
                match_retirement: None,
                element_plan: counter.element_plan.take(),
                stage,
                input: counter.input.take(),
                recipe: counter.recipe.take(),
                plan: counter.plan.take(),
                prepared_plan: counter.prepared_plan.take(),
                decoded_values: counter
                    .operation_decode
                    .as_mut()
                    .map(|operation| std::mem::take(&mut operation.values)),
                original_integers: (!counter.original_integers.is_empty())
                    .then(|| std::mem::take(&mut counter.original_integers)),
            };
            if source.element_plan.is_some()
                || source.stage.is_some()
                || source.input.is_some()
                || source.recipe.is_some()
                || source.plan.is_some()
                || source.prepared_plan.is_some()
                || source.decoded_values.is_some()
                || source.original_integers.is_some()
            {
                let retirement = self.pending_ets_clear_retirement.get_or_insert_with(|| {
                    ResidentEtsClearRetirementOwner::fill(
                        &mut holder.retirement_token,
                        ResidentEtsClearRetirementState::empty(),
                    )
                });
                assert!(retirement.counter_source.is_none());
                retirement.counter_source = Some(box_array(source));
            }
            return;
        }
        let receipt = match &mut *holder.stage {
            ResidentEtsStage::ClearBuildCount { receipt }
            | ResidentEtsStage::ClearCommit { receipt } => receipt.take(),
            _ => None,
        };
        if let Some(receipt) = receipt {
            assert!(self.pending_ets_clear_retirement.is_none());
            let mut state = ResidentEtsClearRetirementState::empty();
            state.receipt = Some(box_array(receipt));
            self.pending_ets_clear_retirement = Some(ResidentEtsClearRetirementOwner::fill(
                &mut holder.retirement_token,
                state,
            ));
        }
    }

    pub(crate) fn ets_request(&self) -> Result<ResidentEtsRequest, ResidentEtsFailure> {
        let holder = self
            .resident_ets
            .as_ref()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        Ok(ResidentEtsRequest {
            resume_ip: holder.resume_ip,
            owner: holder.owner.shared_dispatch_borrow(),
            operation: holder.operation,
            destination: holder.destination,
            generation: holder.generation,
            _thread_bound: core::marker::PhantomData,
        })
    }

    /// Freeze the exact selected directory generation and retain its nil tail.
    #[doc(hidden)]
    pub fn begin_ets_all(
        &mut self,
        request: &ResidentEtsRequest,
        tail: ProcessWord,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        if !matches!(*holder.stage, ResidentEtsStage::AllStart { .. }) {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        let snapshot = holder
            .registry
            .snapshot_all()
            .map_err(|_| ResidentEtsFailure::Allocation)?;
        let next = snapshot.len();
        holder.result_root = Some(tail);
        *holder.stage = ResidentEtsStage::AllBuild {
            snapshot,
            next,
            plan: None,
            replies: None,
        };
        Ok(())
    }

    /// Qualify the exact private request operation before any mailbox effect.
    #[doc(hidden)]
    pub fn ets_all_is_request(
        &self,
        request: &ResidentEtsRequest,
    ) -> Result<bool, ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        Ok(request.operation == ResidentEtsOperation::InternalRequestAll)
    }

    /// Observe a previously admitted identity without minting another on retry.
    #[doc(hidden)]
    pub fn ets_all_request_identity(
        &self,
        request: &ResidentEtsRequest,
    ) -> Result<Option<(dreamvm_term::Ref, usize)>, ResidentEtsFailure> {
        if !self.ets_all_is_request(request)? {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        let holder = self.resident_ets.as_ref().expect("validated holder");
        let ResidentEtsStage::AllStart { request_identity } = &*holder.stage else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        Ok(request_identity.clone())
    }

    /// Retain the sole fresh request identity before reference construction.
    #[doc(hidden)]
    pub fn retain_ets_all_request_identity(
        &mut self,
        request: &ResidentEtsRequest,
        reference: dreamvm_term::Ref,
        schedulers: usize,
    ) -> Result<(), ResidentEtsFailure> {
        if !self.ets_all_is_request(request)? || schedulers == 0 {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        let holder = self.resident_ets.as_mut().expect("validated holder");
        let ResidentEtsStage::AllStart { request_identity } = &mut *holder.stage else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        if request_identity.is_some() {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        *request_identity = Some((reference, schedulers));
        Ok(())
    }

    /// Retain the installed reference and actual VM scheduler reply count.
    #[doc(hidden)]
    pub fn begin_ets_all_request(
        &mut self,
        request: &ResidentEtsRequest,
        tail: ProcessWord,
        reference: ProcessWord,
        schedulers: usize,
    ) -> Result<(), ResidentEtsFailure> {
        if !self.ets_all_is_request(request)? || schedulers == 0 {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        self.begin_ets_all(request, tail)?;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        holder.key_root = Some(reference);
        let ResidentEtsStage::AllBuild { replies, .. } = &mut *holder.stage else {
            unreachable!("all request seeded its list")
        };
        *replies = Some((schedulers, true));
        Ok(())
    }

    /// Lend only inventoried roots for the next still-unpublished self-reply.
    #[doc(hidden)]
    pub fn ets_all_reply_roots(
        &self,
        request: &ResidentEtsRequest,
    ) -> Result<(ProcessWord, Option<ProcessWord>), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_ref().expect("validated holder");
        let ResidentEtsStage::AllBuild {
            next: 0,
            plan: None,
            replies: Some((remaining, first)),
            ..
        } = &*holder.stage
        else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        if *remaining == 0 {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        Ok((
            holder.key_root.ok_or(ResidentEtsFailure::StaleRequest)?,
            if *first {
                Some(holder.result_root.ok_or(ResidentEtsFailure::StaleRequest)?)
            } else {
                None
            },
        ))
    }

    /// Advance only after the exact reserved mailbox publication commits.
    #[doc(hidden)]
    pub fn finish_ets_all_reply(
        &mut self,
        request: &ResidentEtsRequest,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        let ResidentEtsStage::AllBuild {
            next: 0,
            plan: None,
            replies: Some((remaining, first)),
            ..
        } = &mut *holder.stage
        else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        *remaining = remaining
            .checked_sub(1)
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        *first = false;
        Ok(())
    }

    fn ets_all_item_plan(
        handle: ResidentEtsPublicHandle,
    ) -> Result<PreparedTermBuildPlan, ResidentEtsFailure> {
        PreparedTermBuildPlan::build(1, move |builder, roots| {
            let tail = builder.existing(
                roots
                    .get(0)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let head = match handle {
                ResidentEtsPublicHandle::Named(name) => builder.atom(name)?,
                ResidentEtsPublicHandle::Anonymous(tid) => {
                    builder.magic_reference(tid.identity().clone(), tid.payload())?
                }
            };
            let list = builder.cons(head, tail)?;
            builder.select_result(list)
        })
        .map_err(|rejection| {
            if matches!(rejection, RegionSetTermBuildRejection::Allocation) {
                ResidentEtsFailure::Allocation
            } else {
                ResidentEtsFailure::Projection
            }
        })
    }

    /// Rebuild or move the current one-handle list recipe without recapturing
    /// the directory snapshot.
    #[doc(hidden)]
    pub fn take_ets_all_build(
        &mut self,
        request: &ResidentEtsRequest,
    ) -> Result<(ProcessWord, PreparedTermBuildPlan), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        let tail = holder.result_root.ok_or(ResidentEtsFailure::StaleRequest)?;
        let ResidentEtsStage::AllBuild {
            snapshot,
            next,
            plan,
            ..
        } = &mut *holder.stage
        else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        let ordinal = next
            .checked_sub(1)
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        if plan.is_none() {
            let handle = snapshot
                .handle(ordinal)
                .ok_or(ResidentEtsFailure::StaleRequest)?
                .clone();
            *plan = Some(Self::ets_all_item_plan(handle)?);
        }
        let plan = plan.take().ok_or(ResidentEtsFailure::StaleRequest)?;
        Ok((tail, plan))
    }

    /// Retain one completed list cell and advance exactly one frozen handle.
    #[doc(hidden)]
    pub fn finish_ets_all_item(
        &mut self,
        request: &ResidentEtsRequest,
        result: ProcessWord,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        let ResidentEtsStage::AllBuild { next, plan, .. } = &mut *holder.stage else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        if plan.is_some() || *next == 0 {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        *next -= 1;
        holder.result_root = Some(result);
        Ok(())
    }

    /// Publish the completed list only after every frozen handle was built.
    #[doc(hidden)]
    pub fn finish_ets_all(
        &mut self,
        request: &ResidentEtsRequest,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_ref().expect("validated holder");
        if !matches!(
            *holder.stage,
            ResidentEtsStage::AllBuild {
                next: 0,
                plan: None,
                replies: None | Some((0, _)),
                ..
            }
        ) {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        let result = if holder.operation == ResidentEtsOperation::InternalRequestAll {
            holder.key_root
        } else {
            holder.result_root
        }
        .ok_or(ResidentEtsFailure::StaleRequest)?;
        // The frozen directory can own the last deleted table reference.
        // Move it into the admitted postlease seat before replacing its stage.
        self.withdraw_ets_stage_source();
        self.finish_ets_result(request, result)
    }

    fn ets_info_plan(
        value: &ResidentEtsInfoValue,
    ) -> Result<PreparedTermBuildPlan, ResidentEtsFailure> {
        fn build_value<'build>(
            builder: &mut dreamvm_term::TermBuilder<'build>,
            value: &ResidentEtsInfoValue,
        ) -> Result<dreamvm_term::BuiltTerm<'build>, RegionSetTermBuildRejection> {
            Ok(match value {
                ResidentEtsInfoValue::Fields(fields) => {
                    let mut result = builder.nil()?;
                    for (name, value) in fields {
                        let name = builder.atom(name.clone())?;
                        let value = build_value(builder, value)?;
                        let field = builder.tuple(&[name, value])?;
                        result = builder.cons(field, result)?;
                    }
                    result
                }
                ResidentEtsInfoValue::Atom(atom) => builder.atom(atom.clone())?,
                ResidentEtsInfoValue::Boolean(value) => {
                    builder.atom(erly_symbols::Atom::known(if *value {
                        "true"
                    } else {
                        "false"
                    }))?
                }
                ResidentEtsInfoValue::Unsigned(value) => builder.unsigned_integer(*value)?,
                ResidentEtsInfoValue::Pid(pid) => builder.pid(pid.clone())?,
                ResidentEtsInfoValue::Tid(tid) => {
                    builder.magic_reference(tid.identity().clone(), tid.payload())?
                }
                ResidentEtsInfoValue::WriteConcurrency(value) => match value {
                    dreamvm_ets::WriteConcurrency::Off => {
                        builder.atom(erly_symbols::Atom::known("false"))?
                    }
                    dreamvm_ets::WriteConcurrency::On => {
                        builder.atom(erly_symbols::Atom::known("true"))?
                    }
                    dreamvm_ets::WriteConcurrency::Auto => {
                        builder.atom(erly_symbols::Atom::known("auto"))?
                    }
                    dreamvm_ets::WriteConcurrency::ExplicitLocks(locks) => {
                        let item = builder.atom(erly_symbols::Atom::known(
                            "debug_hash_fixed_number_of_locks",
                        ))?;
                        let locks = builder.unsigned_integer(u64::from(*locks))?;
                        builder.tuple(&[item, locks])?
                    }
                },
                ResidentEtsInfoValue::Statistics(statistics) => {
                    let fields = [
                        builder.unsigned_integer(statistics.active_slots as u64)?,
                        builder.float(statistics.average)?,
                        builder.float(statistics.real_deviation)?,
                        builder.float(statistics.expected_deviation)?,
                        builder.unsigned_integer(statistics.minimum as u64)?,
                        builder.unsigned_integer(statistics.maximum as u64)?,
                        builder.unsigned_integer(statistics.kept_items as u64)?,
                        builder.unsigned_integer(statistics.locks as u64)?,
                    ];
                    builder.tuple(&fields)?
                }
            })
        }
        PreparedTermBuildPlan::build(0, |builder, _roots| {
            let built = build_value(builder, value)?;
            builder.select_result(built)
        })
        .map_err(|rejection| {
            if matches!(rejection, RegionSetTermBuildRejection::Allocation) {
                ResidentEtsFailure::Allocation
            } else {
                ResidentEtsFailure::Projection
            }
        })
    }

    pub(crate) fn install_ets_info_value(
        &mut self,
        value: ResidentEtsInfoValue,
    ) -> Result<(), ResidentEtsFailure> {
        let holder = self
            .resident_ets
            .as_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        if !matches!(
            holder.operation,
            ResidentEtsOperation::Info
                | ResidentEtsOperation::Whereis
                | ResidentEtsOperation::SuperUser
                | ResidentEtsOperation::IsCompiledMatchSpec
        ) || !matches!(*holder.stage, ResidentEtsStage::ResolveTable)
        {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        *holder.stage = ResidentEtsStage::InfoBuild { value };
        Ok(())
    }

    /// Finish bounded fixed-table clear preparation before admitting its result.
    /// Ordinary information and already prepared clears need no work here.
    ///
    /// # Errors
    /// Returns exact-request, allocation, or storage refusal with the clear
    /// receipt and original table version retained.
    #[doc(hidden)]
    pub fn advance_ets_clear_preparation(
        &mut self,
        request: &ResidentEtsRequest,
    ) -> Result<bool, ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        let ResidentEtsStage::ClearBuildCount {
            receipt: Some(receipt),
        } = &mut *holder.stage
        else {
            return Ok(true);
        };
        if receipt.is_prepared() {
            return Ok(true);
        }
        if self.fcalls <= 0 {
            return Ok(false);
        }
        let budget = usize::try_from(self.fcalls).unwrap_or(usize::MAX).min(64);
        self.fcalls = self.fcalls.saturating_sub(budget as i32);
        holder
            .registry
            .advance_clear(receipt, budget)
            .map_err(|rejection| match rejection {
                dreamvm_term::ResidentEtsSetStoreRejection::Allocation => {
                    ResidentEtsFailure::Allocation
                }
                dreamvm_term::ResidentEtsSetStoreRejection::SystemLimit => {
                    ResidentEtsFailure::Table
                }
                _ => ResidentEtsFailure::Table,
            })
    }

    /// Rebuild a frozen ETS information or mutation-count result recipe without
    /// replaying table resolution, metadata observation, or committed mutation.
    ///
    /// # Errors
    /// Returns a stale request, invalid result geometry, or allocation refusal.
    #[doc(hidden)]
    pub fn ets_info_build_plan(
        &self,
        request: &ResidentEtsRequest,
    ) -> Result<PreparedTermBuildPlan, ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_ref().expect("validated holder");
        if let ResidentEtsStage::ClearBuildCount {
            receipt: Some(receipt),
        } = &*holder.stage
        {
            let count = u64::try_from(receipt.object_count())
                .map_err(|_| ResidentEtsFailure::Projection)?;
            return Self::ets_info_plan(&ResidentEtsInfoValue::Unsigned(count));
        }
        if matches!(*holder.stage, ResidentEtsStage::FixationBuild { .. }) {
            return Self::ets_info_plan(&ResidentEtsInfoValue::Boolean(true));
        }
        if let ResidentEtsStage::SelectCountResult { cursor } = &*holder.stage {
            if cursor.remaining != 0 {
                return Err(ResidentEtsFailure::StaleRequest);
            }
            return Self::ets_info_plan(&ResidentEtsInfoValue::Unsigned(
                u64::try_from(holder.match_row_count)
                    .map_err(|_| ResidentEtsFailure::Allocation)?,
            ));
        }
        if matches!(*holder.stage, ResidentEtsStage::SelectDeleteCount) {
            if holder.operation == ResidentEtsOperation::DeleteObject {
                return Self::ets_info_plan(&ResidentEtsInfoValue::Atom(
                    erly_symbols::Atom::known("true"),
                ));
            }
            return Self::ets_info_plan(&ResidentEtsInfoValue::Unsigned(
                self.ets_select_delete_pending_count()?,
            ));
        }
        let value = match &*holder.stage {
            ResidentEtsStage::InfoBuild { value }
            | ResidentEtsStage::RenameBuild { value, .. }
            | ResidentEtsStage::SetOptionsBuild { value, .. } => value,
            _ => return Err(ResidentEtsFailure::StaleRequest),
        };
        Self::ets_info_plan(value)
    }

    /// Borrow the exact prepared options heir for immediate scheduler lookup.
    ///
    /// # Errors
    /// Returns an exact request refusal before exposing any retained identity.
    #[doc(hidden)]
    pub fn ets_setopts_heir_target(
        &self,
        request: &ResidentEtsRequest,
    ) -> Result<Option<&Pid>, ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_ref().expect("validated holder");
        Ok(match &*holder.stage {
            ResidentEtsStage::SetOptionsBuild { receipt, .. } => receipt.heir(),
            _ => None,
        })
    }

    pub(crate) fn finish_ets_setopts_option(
        &mut self,
        parsed: Option<ParsedResidentEtsSetOption>,
    ) -> Result<(), ResidentEtsFailure> {
        let holder = self
            .resident_ets
            .as_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        let ResidentEtsStage::SetOptions { source, phase } = &mut *holder.stage else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        if *phase != ResidentEtsSetOptionsPhase::ParseOption {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        let gift = match parsed {
            Some(ParsedResidentEtsSetOption::Protection(access))
                if source.options.protection.is_none() =>
            {
                source.options.protection = Some(access);
                false
            }
            Some(ParsedResidentEtsSetOption::Heir { pid, gift })
                if source.options.heir.is_none() =>
            {
                source.options.heir = Some(pid.map(|pid| (pid, None)));
                gift
            }
            _ => {
                self.withdraw_ets_clear_receipt();
                *self.resident_ets.as_mut().expect("admitted holder").stage =
                    ResidentEtsStage::Badarg;
                return Ok(());
            }
        };
        *phase = if gift {
            ResidentEtsSetOptionsPhase::ProjectGift
        } else if source.tuple {
            ResidentEtsSetOptionsPhase::Prepare
        } else {
            ResidentEtsSetOptionsPhase::ProjectOption
        };
        if !gift {
            holder.candidate_root = None;
        }
        self.fcalls = self.fcalls.saturating_sub(1);
        Ok(())
    }

    pub(crate) fn prepare_ets_setopts_result(&mut self) -> Result<(), ResidentEtsFailure> {
        let holder = self
            .resident_ets
            .as_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        let ResidentEtsStage::SetOptions {
            source,
            phase: ResidentEtsSetOptionsPhase::Prepare,
        } = &*holder.stage
        else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        // OTP parses every option before enforcing its owner-only check.
        if source.table.owner() != self.pid {
            self.withdraw_ets_clear_receipt();
            *self.resident_ets.as_mut().expect("admitted holder").stage = ResidentEtsStage::Badarg;
            return Ok(());
        }
        let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
        let ResidentEtsStage::SetOptions { source, .. } = old else {
            unreachable!("qualified options source")
        };
        let receipt = holder.registry.prepare_setopts(
            source.table,
            source.locator,
            self.pid.clone(),
            source.options,
        );
        holder.key_root = None;
        holder.candidate_root = None;
        *holder.stage = ResidentEtsStage::SetOptionsBuild {
            receipt,
            value: ResidentEtsInfoValue::Atom(Atom::known("true")),
        };
        Ok(())
    }

    /// Publish a completely built frozen ETS information or mutation count.
    /// A clear count remains rooted until its exact empty version commits.
    ///
    /// # Errors
    /// Returns the exact request or stage rejection before result publication.
    #[doc(hidden)]
    pub fn finish_ets_info(
        &mut self,
        request: &ResidentEtsRequest,
        result: ProcessWord,
        heir_alive: bool,
        fixation_time: dreamvm_ets::ResidentEtsFixationTime,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        if self
            .resident_ets
            .as_ref()
            .is_some_and(|holder| matches!(*holder.stage, ResidentEtsStage::FixationBuild { .. }))
        {
            return self.commit_ets_fixation(request, result, fixation_time);
        }
        if self
            .resident_ets
            .as_ref()
            .is_some_and(|holder| matches!(*holder.stage, ResidentEtsStage::SetOptionsBuild { .. }))
        {
            let holder = self.resident_ets.as_mut().expect("validated holder");
            let ResidentEtsStage::SetOptionsBuild { receipt, .. } = &mut *holder.stage else {
                unreachable!("qualified options build")
            };
            let outcome = holder.registry.commit_setopts(receipt, heir_alive);
            match outcome {
                Ok(displaced) => {
                    assert!(holder.match_retirement.is_none());
                    holder.match_retirement = displaced;
                    self.withdraw_ets_clear_receipt();
                    self.finish_ets_result_validated(result);
                }
                Err(
                    dreamvm_ets::ResidentEtsSetOptionsRejection::Missing
                    | dreamvm_ets::ResidentEtsSetOptionsRejection::Access,
                ) => {
                    self.withdraw_ets_clear_receipt();
                    *self.resident_ets.as_mut().expect("validated holder").stage =
                        ResidentEtsStage::Badarg;
                }
                Err(dreamvm_ets::ResidentEtsSetOptionsRejection::Invariant) => {
                    return Err(ResidentEtsFailure::Table);
                }
            }
            return Ok(());
        }

        if self
            .resident_ets
            .as_ref()
            .is_some_and(|holder| matches!(*holder.stage, ResidentEtsStage::RenameBuild { .. }))
        {
            let holder = self.resident_ets.as_ref().expect("validated holder");
            let ResidentEtsStage::RenameBuild { receipt, .. } = &*holder.stage else {
                unreachable!("qualified rename stage")
            };
            let outcome = holder.registry.commit_rename(receipt);
            match outcome {
                Err(dreamvm_ets::ResidentEtsRenameRejection::Allocation) => {
                    return Err(ResidentEtsFailure::Allocation);
                }
                Err(dreamvm_ets::ResidentEtsRenameRejection::Invariant) => {
                    return Err(ResidentEtsFailure::Table);
                }
                _ => {}
            }
            // Preserve the exact table owner through physical postlease cleanup,
            // including a table removed while its return value was built.
            self.withdraw_ets_clear_receipt();
            match outcome {
                Ok(()) => self.finish_ets_result_validated(result),
                Err(dreamvm_ets::ResidentEtsRenameRejection::SystemLimit) => {
                    *self.resident_ets.as_mut().expect("validated holder").stage =
                        ResidentEtsStage::SystemLimit;
                }
                Err(_) => {
                    *self.resident_ets.as_mut().expect("validated holder").stage =
                        ResidentEtsStage::Badarg;
                }
            }
            return Ok(());
        }
        if self.resident_ets.as_ref().is_some_and(|holder| {
            matches!(*holder.stage, ResidentEtsStage::SelectCountResult { .. })
        }) {
            self.withdraw_ets_clear_receipt();
            self.finish_ets_result_validated(result);
            return Ok(());
        }

        if let Some(holder) = self.resident_ets.as_mut()
            && let ResidentEtsStage::ClearBuildCount { receipt } = &mut *holder.stage
        {
            let receipt = receipt.take().ok_or(ResidentEtsFailure::StaleRequest)?;
            holder.result_root = Some(result);
            *holder.stage = ResidentEtsStage::ClearCommit {
                receipt: Some(receipt),
            };
            return Ok(());
        }
        if self
            .resident_ets
            .as_ref()
            .is_some_and(|holder| matches!(*holder.stage, ResidentEtsStage::SelectDeleteCount))
        {
            return self.finish_ets_select_delete_count(request, result);
        }
        if !matches!(
            self.resident_ets.as_ref().map(|holder| &*holder.stage),
            Some(ResidentEtsStage::InfoBuild { .. })
        ) {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        self.finish_ets_result(request, result)
    }

    pub(crate) fn install_ets_info_binary_table(
        &mut self,
        table: Arc<ResidentEtsTable>,
    ) -> Result<(), ResidentEtsFailure> {
        let holder = self
            .resident_ets
            .as_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        if holder.operation != ResidentEtsOperation::Info
            || !matches!(*holder.stage, ResidentEtsStage::ResolveTable)
        {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        *holder.stage = ResidentEtsStage::InfoBinaryStart {
            source: ResidentEtsBinaryInfoStart::Table(table),
        };
        Ok(())
    }

    /// Freeze one live table publication and retain the empty binary-info
    /// list tail before traversal begins.
    #[doc(hidden)]
    pub fn begin_ets_info_binary(
        &mut self,
        request: &ResidentEtsRequest,
        tail: ProcessWord,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        let ResidentEtsStage::InfoBinaryStart { source } = &mut *holder.stage else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        let cursor = match source {
            ResidentEtsBinaryInfoStart::Table(table) => {
                table
                    .begin_binary_info()
                    .map_err(|rejection| match rejection {
                        ResidentEtsBinaryInfoRejection::Allocation => {
                            ResidentEtsFailure::Allocation
                        }
                        ResidentEtsBinaryInfoRejection::Projection => {
                            ResidentEtsFailure::Projection
                        }
                    })?
            }
            ResidentEtsBinaryInfoStart::Key(cursor) => {
                cursor.take().ok_or(ResidentEtsFailure::StaleRequest)?
            }
        };
        holder.result_root = Some(tail);
        *holder.stage = ResidentEtsStage::InfoBinaryScan {
            cursor,
            descriptors: Vec::new(),
            pending: None,
        };
        Ok(())
    }

    /// Advance one immutable table or term-graph step without recapturing the
    /// selected publication.
    #[doc(hidden)]
    pub fn advance_ets_info_binary(
        &mut self,
        request: &ResidentEtsRequest,
    ) -> Result<usize, ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let progress = {
            let holder = self.resident_ets.as_mut().expect("validated holder");
            let ResidentEtsStage::InfoBinaryScan {
                cursor, pending, ..
            } = &mut *holder.stage
            else {
                return Err(ResidentEtsFailure::StaleRequest);
            };
            pending.is_none().then(|| cursor.advance())
        };
        if let Some(progress) = &progress {
            let scan_work = match progress {
                Ok(
                    ResidentEtsBinaryInfoProgress::Pending { scan_work, .. }
                    | ResidentEtsBinaryInfoProgress::Descriptor { scan_work, .. }
                    | ResidentEtsBinaryInfoProgress::End { scan_work },
                ) => *scan_work,
                Err(failure) => failure.scan_work,
            };
            self.charge_reductions(u32::try_from(scan_work).unwrap_or(u32::MAX));
        }
        let holder = self.resident_ets.as_mut().expect("validated holder");
        let ResidentEtsStage::InfoBinaryScan {
            cursor: _,
            descriptors,
            pending,
        } = &mut *holder.stage
        else {
            return Err(ResidentEtsFailure::StaleRequest);
        };

        if let Some(progress) = progress {
            match progress.map_err(|failure| match failure.rejection {
                ResidentEtsBinaryInfoRejection::Allocation => ResidentEtsFailure::Allocation,
                ResidentEtsBinaryInfoRejection::Projection => ResidentEtsFailure::Projection,
            })? {
                ResidentEtsBinaryInfoProgress::Pending { work_charged, .. } => {
                    return Ok(work_charged);
                }
                ResidentEtsBinaryInfoProgress::Descriptor {
                    info, work_charged, ..
                } => {
                    *pending = Some((info, work_charged));
                    if descriptors.len() == descriptors.capacity()
                        && descriptors.try_reserve(1).is_err()
                    {
                        return Err(ResidentEtsFailure::Allocation);
                    }
                    let (info, work_charged) = pending
                        .take()
                        .expect("the observed descriptor and its charge are retained");
                    descriptors.push(info);
                    return Ok(work_charged);
                }
                ResidentEtsBinaryInfoProgress::End { .. } => {}
            }
        } else {
            if descriptors.len() == descriptors.capacity() && descriptors.try_reserve(1).is_err() {
                return Err(ResidentEtsFailure::Allocation);
            }
            let (info, work_charged) = pending
                .take()
                .expect("a refused descriptor and its charge remain retained");
            descriptors.push(info);
            return Ok(work_charged);
        }

        let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
        let ResidentEtsStage::InfoBinaryScan {
            cursor: _,
            descriptors,
            pending: None,
        } = old
        else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        let next = descriptors.len();
        *holder.stage = ResidentEtsStage::InfoBinaryBuild {
            descriptors,
            next,
            plan: None,
        };
        Ok(0)
    }

    fn ets_info_binary_item_plan(
        info: dreamvm_term::BinaryRefcInfo,
    ) -> Result<PreparedTermBuildPlan, ResidentEtsFailure> {
        let id = u64::try_from(info.id).map_err(|_| ResidentEtsFailure::Allocation)?;
        let size = u64::try_from(info.size).map_err(|_| ResidentEtsFailure::Allocation)?;
        let refcount = u64::try_from(info.refcount).map_err(|_| ResidentEtsFailure::Allocation)?;
        PreparedTermBuildPlan::build(1, move |builder, roots| {
            let tail = builder.existing(
                roots
                    .get(0)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let id = builder.unsigned_integer(id)?;
            let size = builder.unsigned_integer(size)?;
            let refcount = builder.unsigned_integer(refcount)?;
            let descriptor = builder.tuple(&[id, size, refcount])?;
            let list = builder.cons(descriptor, tail)?;
            builder.select_result(list)
        })
        .map_err(|rejection| {
            if matches!(rejection, RegionSetTermBuildRejection::Allocation) {
                ResidentEtsFailure::Allocation
            } else {
                ResidentEtsFailure::Projection
            }
        })
    }

    /// Move or reconstruct the current one-descriptor build without advancing
    /// the frozen graph cursor.
    #[doc(hidden)]
    pub fn take_ets_info_binary_build(
        &mut self,
        request: &ResidentEtsRequest,
    ) -> Result<(ProcessWord, PreparedTermBuildPlan), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        let tail = holder.result_root.ok_or(ResidentEtsFailure::StaleRequest)?;
        let ResidentEtsStage::InfoBinaryBuild {
            descriptors,
            next,
            plan,
        } = &mut *holder.stage
        else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        let ordinal = next
            .checked_sub(1)
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        if plan.is_none() {
            let info = *descriptors
                .get(ordinal)
                .ok_or(ResidentEtsFailure::StaleRequest)?;
            *plan = Some(Self::ets_info_binary_item_plan(info)?);
        }
        Ok((tail, plan.take().ok_or(ResidentEtsFailure::StaleRequest)?))
    }

    /// Retain one complete descriptor cell and advance the frozen result
    /// sequence exactly once.
    #[doc(hidden)]
    pub fn finish_ets_info_binary_item(
        &mut self,
        request: &ResidentEtsRequest,
        result: ProcessWord,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        let ResidentEtsStage::InfoBinaryBuild { next, plan, .. } = &mut *holder.stage else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        if plan.is_some() || *next == 0 {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        *next -= 1;
        holder.result_root = Some(result);
        Ok(())
    }

    /// Publish the complete version-bound descriptor list.
    #[doc(hidden)]
    pub fn finish_ets_info_binary(
        &mut self,
        request: &ResidentEtsRequest,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_ref().expect("validated holder");
        if !matches!(
            *holder.stage,
            ResidentEtsStage::InfoBinaryBuild {
                next: 0,
                plan: None,
                ..
            }
        ) {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        let result = holder.result_root.ok_or(ResidentEtsFailure::StaleRequest)?;
        self.finish_ets_result(request, result)
    }

    pub(crate) fn install_ets_new_options(
        &mut self,
        name: Atom,
        parsed: ParsedResidentEtsCreateOptions,
    ) -> Result<(), ResidentEtsFailure> {
        let holder = self
            .resident_ets
            .as_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        if holder.operation != ResidentEtsOperation::New
            || !matches!(*holder.stage, ResidentEtsStage::ResolveTable)
        {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        *holder.stage = if let Some(option_ordinal) = parsed.heir_data_option {
            ResidentEtsStage::NewProjectHeirData {
                option_ordinal,
                name: Some(name),
                options: Some(parsed.options),
            }
        } else {
            ResidentEtsStage::NewPrepare {
                name: Some(name),
                options: Some(parsed.options),
            }
        };
        Ok(())
    }

    /// Select one qualified option cursor or gift tuple for bounded projection.
    ///
    /// # Errors
    /// Returns an exact request or stage rejection without changing its roots.
    #[doc(hidden)]
    pub fn ets_heir_data_projection(
        &self,
        request: &ResidentEtsRequest,
    ) -> Result<ResidentEtsHeirDataProjection, ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_ref().expect("validated holder");
        match &*holder.stage {
            ResidentEtsStage::NewProjectHeirData { option_ordinal, .. } => {
                Ok(ResidentEtsHeirDataProjection::NewList {
                    cursor: holder.heir_data_root.unwrap_or(self.x_regs[1]),
                    remaining: *option_ordinal,
                })
            }
            ResidentEtsStage::SetOptions {
                source,
                phase: ResidentEtsSetOptionsPhase::ProjectOption,
            } => {
                let cursor = holder.key_root.ok_or(ResidentEtsFailure::StaleRequest)?;
                Ok(if source.tuple {
                    ResidentEtsHeirDataProjection::OptionsTuple(cursor)
                } else {
                    ResidentEtsHeirDataProjection::OptionsList(cursor)
                })
            }
            ResidentEtsStage::SetOptions {
                phase: ResidentEtsSetOptionsPhase::ProjectGift,
                ..
            } => Ok(ResidentEtsHeirDataProjection::GiftTuple(
                holder
                    .candidate_root
                    .ok_or(ResidentEtsFailure::StaleRequest)?,
            )),
            _ => Err(ResidentEtsFailure::StaleRequest),
        }
    }

    /// Retain one advanced options cursor without rereading its original prefix.
    ///
    /// # Errors
    /// Returns an exact request or stage refusal before changing roots.
    #[doc(hidden)]
    pub fn advance_ets_heir_data_projection(
        &mut self,
        request: &ResidentEtsRequest,
        cursor: ProcessWord,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        let ResidentEtsStage::NewProjectHeirData { option_ordinal, .. } = &mut *holder.stage else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        *option_ordinal = option_ordinal
            .checked_sub(1)
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        holder.heir_data_root = Some(cursor);
        Ok(())
    }

    /// Bind a projected option and remaining list tail into existing root seats.
    ///
    /// # Errors
    /// Returns a stale request or stage without consuming its source.
    #[doc(hidden)]
    pub fn finish_ets_setopts_option_projection(
        &mut self,
        request: &ResidentEtsRequest,
        option: Option<ProcessWord>,
        tail: ProcessWord,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        let ResidentEtsStage::SetOptions { phase, .. } = &mut *holder.stage else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        if *phase != ResidentEtsSetOptionsPhase::ProjectOption {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        holder.key_root = Some(tail);
        holder.candidate_root = option;
        *phase = if option.is_some() {
            ResidentEtsSetOptionsPhase::ParseOption
        } else {
            ResidentEtsSetOptionsPhase::Prepare
        };
        Ok(())
    }

    /// Reject malformed options only after withdrawing their retained owners.
    ///
    /// # Errors
    /// Returns an exact request refusal without changing another operation.
    #[doc(hidden)]
    pub fn reject_ets_setopts_options(
        &mut self,
        request: &ResidentEtsRequest,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        if request.operation != ResidentEtsOperation::SetOptions {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        self.withdraw_ets_clear_receipt();
        *self.resident_ets.as_mut().expect("validated holder").stage = ResidentEtsStage::Badarg;
        Ok(())
    }

    /// Bind the projected gift field before its bounded detach can collect.
    ///
    /// # Errors
    /// Returns an exact request or stage refusal without losing its source.
    #[doc(hidden)]
    pub fn finish_ets_heir_data_projection(
        &mut self,
        request: &ResidentEtsRequest,
        data: ProcessWord,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        if let ResidentEtsStage::SetOptions { phase, .. } = &mut *holder.stage {
            if *phase != ResidentEtsSetOptionsPhase::ProjectGift {
                return Err(ResidentEtsFailure::StaleRequest);
            }
            holder.heir_data_root = Some(data);
            *phase = ResidentEtsSetOptionsPhase::DetachGift;
            return Ok(());
        }
        if !matches!(*holder.stage, ResidentEtsStage::NewProjectHeirData { .. }) {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
        let ResidentEtsStage::NewProjectHeirData { name, options, .. } = old else {
            unreachable!("qualified new heir projection")
        };
        holder.heir_data_root = Some(data);
        *holder.stage = ResidentEtsStage::NewDetachHeirData { name, options };
        Ok(())
    }

    /// Return the inventoried heir-data source for table-owned detachment.
    #[doc(hidden)]
    pub fn ets_heir_data_source(
        &self,
        request: &ResidentEtsRequest,
    ) -> Result<ProcessWord, ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_ref().expect("validated holder");
        if !matches!(
            *holder.stage,
            ResidentEtsStage::NewDetachHeirData { .. }
                | ResidentEtsStage::GiveAway { .. }
                | ResidentEtsStage::SetOptions {
                    phase: ResidentEtsSetOptionsPhase::DetachGift,
                    ..
                }
        ) {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        holder
            .heir_data_root
            .ok_or(ResidentEtsFailure::StaleRequest)
    }

    /// Install the detached heir data and advance without re-reading the
    /// options list.
    #[doc(hidden)]
    pub fn finish_ets_heir_data_detach(
        &mut self,
        request: &ResidentEtsRequest,
        data: dreamvm_term::OwnedTerm,
    ) -> Result<(), (ResidentEtsFailure, dreamvm_term::OwnedTerm)> {
        if let Err(failure) = self.validate_ets_request(request) {
            return Err((failure, data));
        }
        let holder = self.resident_ets.as_mut().expect("validated holder");
        if let ResidentEtsStage::GiveAway { receipt, .. } = &mut *holder.stage {
            if let Err(data) = receipt.install_gift(data) {
                return Err((ResidentEtsFailure::StaleRequest, data));
            }
            holder.heir_data_root = None;
            return Ok(());
        }
        if let ResidentEtsStage::SetOptions { source, phase } = &mut *holder.stage {
            if *phase != ResidentEtsSetOptionsPhase::DetachGift {
                return Err((ResidentEtsFailure::StaleRequest, data));
            }
            let Some(Some((_, slot))) = source.options.heir.as_mut() else {
                return Err((ResidentEtsFailure::StaleRequest, data));
            };
            if slot.is_some() {
                return Err((ResidentEtsFailure::StaleRequest, data));
            }
            *slot = Some(data);
            holder.heir_data_root = None;
            holder.candidate_root = None;
            *phase = if source.tuple {
                ResidentEtsSetOptionsPhase::Prepare
            } else {
                ResidentEtsSetOptionsPhase::ProjectOption
            };
            return Ok(());
        }
        let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
        let ResidentEtsStage::NewDetachHeirData {
            name,
            options: Some(mut options),
        } = old
        else {
            return Err((ResidentEtsFailure::StaleRequest, data));
        };
        let Some((_heir, slot)) = options.heir.as_mut() else {
            return Err((ResidentEtsFailure::StaleRequest, data));
        };
        if slot.is_some() {
            return Err((ResidentEtsFailure::StaleRequest, data));
        }
        *slot = Some(data);
        holder.heir_data_root = None;
        *holder.stage = ResidentEtsStage::NewPrepare {
            name,
            options: Some(options),
        };
        Ok(())
    }

    /// Allocate one unpublished table draft. Every refusal restores the exact
    /// name, owner, options, and heir-data owner to the holder.
    #[doc(hidden)]
    pub fn prepare_ets_create(
        &mut self,
        request: &ResidentEtsRequest,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
        let ResidentEtsStage::NewPrepare {
            name: Some(name),
            options: Some(options),
        } = old
        else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        let create = ResidentEtsCreateRequest::new(name, self.pid.clone(), options);
        let prepared = match holder.registry.prepare_create(create) {
            Ok(prepared) => prepared,
            Err(failure) => {
                let (create, reason) = failure.into_parts();
                let (name, _owner, options) = create.into_parts();
                *holder.stage = ResidentEtsStage::NewPrepare {
                    name: Some(name),
                    options: Some(options),
                };
                return match reason {
                    ResidentEtsCreateFailure::Allocation => Err(ResidentEtsFailure::Allocation),
                    ResidentEtsCreateFailure::SystemLimit => {
                        *holder.stage = ResidentEtsStage::SystemLimit;
                        Ok(())
                    }
                    ResidentEtsCreateFailure::NameExists => {
                        holder.endpoint_badarg_cause = Some("already_exists");
                        *holder.stage = ResidentEtsStage::Badarg;
                        Ok(())
                    }
                    ResidentEtsCreateFailure::ForeignVm
                    | ResidentEtsCreateFailure::InvalidOptions => {
                        *holder.stage = ResidentEtsStage::Badarg;
                        Ok(())
                    }
                    ResidentEtsCreateFailure::Invariant => Err(ResidentEtsFailure::Table),
                };
            }
        };
        match prepared.public_handle() {
            ResidentEtsPublicHandle::Named(_) => {
                holder.result_root = Some(self.x_regs[0]);
                *holder.stage = ResidentEtsStage::NewCommit {
                    prepared: Some(prepared),
                };
            }
            ResidentEtsPublicHandle::Anonymous(tid) => {
                let plan = Self::ets_anonymous_result_plan(tid)?;
                *holder.stage = ResidentEtsStage::NewBuildResult {
                    prepared: Some(prepared),
                    plan: Some(plan),
                };
            }
        }
        Ok(())
    }

    fn ets_anonymous_result_plan(
        tid: dreamvm_ets::ResidentEtsTid,
    ) -> Result<PreparedTermBuildPlan, ResidentEtsFailure> {
        let identity = tid.identity().clone();
        let payload = tid.payload();
        PreparedTermBuildPlan::build(0, move |builder, roots| {
            if !roots.is_empty() {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            let tid = builder.magic_reference(identity, payload)?;
            builder.select_result(tid)
        })
        .map_err(|_| ResidentEtsFailure::Allocation)
    }

    /// Move the anonymous handle plan into the stopped heap build.
    #[doc(hidden)]
    pub fn take_ets_create_build(
        &mut self,
        request: &ResidentEtsRequest,
    ) -> Result<PreparedTermBuildPlan, ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        let ResidentEtsStage::NewBuildResult { prepared, plan } = &mut *holder.stage else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        if plan.is_none() {
            let tid = match prepared
                .as_ref()
                .ok_or(ResidentEtsFailure::StaleRequest)?
                .public_handle()
            {
                ResidentEtsPublicHandle::Anonymous(tid) => tid,
                ResidentEtsPublicHandle::Named(_) => {
                    return Err(ResidentEtsFailure::StaleRequest);
                }
            };
            *plan = Some(Self::ets_anonymous_result_plan(tid)?);
        }
        plan.take().ok_or(ResidentEtsFailure::StaleRequest)
    }

    /// Retain the built anonymous handle and advance to the allocation-free
    /// directory commit.
    #[doc(hidden)]
    pub fn finish_ets_create_build(
        &mut self,
        request: &ResidentEtsRequest,
        result: ProcessWord,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
        let ResidentEtsStage::NewBuildResult {
            prepared: Some(prepared),
            plan: None,
        } = old
        else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        holder.result_root = Some(result);
        *holder.stage = ResidentEtsStage::NewCommit {
            prepared: Some(prepared),
        };
        Ok(())
    }

    /// Publish one prepared table only after its exact return term is resident.
    #[doc(hidden)]
    pub fn commit_ets_create(
        &mut self,
        request: &ResidentEtsRequest,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
        let ResidentEtsStage::NewCommit {
            prepared: Some(prepared),
        } = old
        else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        match holder.registry.commit_create(prepared) {
            Ok(_table) => {
                let result = holder.result_root.ok_or(ResidentEtsFailure::StaleRequest)?;
                let destination = holder.destination;
                holder.result_root = None;
                *holder.stage = ResidentEtsStage::Ready;
                *self.prepared_operand_destination_slot(destination) = result;
                Ok(())
            }
            Err(failure) => {
                let (prepared, reason) = failure.into_parts();
                *holder.stage = ResidentEtsStage::NewCommit {
                    prepared: Some(prepared),
                };
                match reason {
                    ResidentEtsCreateFailure::Allocation => Err(ResidentEtsFailure::Allocation),
                    ResidentEtsCreateFailure::SystemLimit => {
                        *holder.stage = ResidentEtsStage::SystemLimit;
                        Ok(())
                    }
                    ResidentEtsCreateFailure::NameExists => {
                        holder.endpoint_badarg_cause = Some("already_exists");
                        *holder.stage = ResidentEtsStage::Badarg;
                        Ok(())
                    }
                    ResidentEtsCreateFailure::ForeignVm
                    | ResidentEtsCreateFailure::InvalidOptions
                    | ResidentEtsCreateFailure::Invariant => Err(ResidentEtsFailure::Table),
                }
            }
        }
    }

    /// Atomically delete one exact qualified live table.
    #[doc(hidden)]
    pub fn commit_ets_delete_table(
        &mut self,
        request: &ResidentEtsRequest,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
        let ResidentEtsStage::DeleteTable {
            receipt: Some(receipt),
        } = old
        else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        match holder.registry.commit_delete(receipt) {
            Ok(_table) => {
                *holder.stage = ResidentEtsStage::Ready;
                Ok(())
            }
            Err(failure) => {
                let (receipt, reason) = failure.into_parts();
                *holder.stage = ResidentEtsStage::DeleteTable {
                    receipt: Some(receipt),
                };
                match reason {
                    ResidentEtsTableLookup::Missing
                    | ResidentEtsTableLookup::InvalidReference
                    | ResidentEtsTableLookup::Foreign => {
                        *holder.stage = ResidentEtsStage::Badarg;
                        Ok(())
                    }
                    ResidentEtsTableLookup::Invariant | ResidentEtsTableLookup::Live(_) => {
                        Err(ResidentEtsFailure::Table)
                    }
                }
            }
        }
    }

    /// Commit an exact delete-all after its count is rooted and ready.
    ///
    /// # Errors
    /// Returns a stale request, absent rooted result, pending cleanup retry, or
    /// structural table refusal. Ordinary stale versions are re-resolved.
    #[doc(hidden)]
    pub fn commit_ets_clear_objects(
        &mut self,
        request: &ResidentEtsRequest,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        if self.pending_ets_clear_retirement.is_some() {
            return Err(ResidentEtsFailure::Retry);
        }
        let receipt_slot = ReservedRetirementBox::try_reserve()?;
        let displaced_slot = ReservedRetirementBox::try_reserve()?;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        let result = holder.result_root.ok_or(ResidentEtsFailure::StaleRequest)?;
        let ResidentEtsStage::ClearCommit {
            receipt: Some(receipt),
        } = &mut *holder.stage
        else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        let outcome = holder.registry.commit_clear(receipt);
        let ResidentEtsStage::ClearCommit { receipt } = &mut *holder.stage else {
            unreachable!()
        };
        let receipt = receipt
            .take()
            .expect("the clear retained its receipt through publication");
        let mut state = ResidentEtsClearRetirementState::empty();
        state.receipt = Some(receipt_slot.fill(receipt));
        self.pending_ets_clear_retirement = Some(ResidentEtsClearRetirementOwner::fill(
            &mut holder.retirement_token,
            state,
        ));
        match outcome {
            Ok(displaced) => {
                self.pending_ets_clear_retirement
                    .as_mut()
                    .expect("retirement seat")
                    .displaced = Some(displaced_slot.fill(displaced));
                self.finish_ets_result_validated(result);
                Ok(())
            }
            Err(dreamvm_ets::ResidentEtsClearRejection::StalePublication) => {
                holder.result_root = None;
                *holder.stage = ResidentEtsStage::ResolveTable;
                Ok(())
            }
            Err(dreamvm_ets::ResidentEtsClearRejection::Missing) => {
                *holder.stage = ResidentEtsStage::Badarg;
                Ok(())
            }
            Err(dreamvm_ets::ResidentEtsClearRejection::SystemLimit) => {
                *holder.stage = ResidentEtsStage::SystemLimit;
                Ok(())
            }
            Err(dreamvm_ets::ResidentEtsClearRejection::Invariant) => {
                Err(ResidentEtsFailure::Table)
            }
        }
    }

    pub(crate) fn install_ets_table(
        &mut self,
        table: Arc<ResidentEtsTable>,
    ) -> Result<(), ResidentEtsFailure> {
        let holder = self
            .resident_ets
            .as_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        if !matches!(*holder.stage, ResidentEtsStage::ResolveTable) {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        *holder.stage = ResidentEtsStage::Hash { table };
        Ok(())
    }

    /// Return the authored object and configured key position after write access checks.
    #[doc(hidden)]
    pub fn ets_delete_object_projection(
        &self,
        request: &ResidentEtsRequest,
    ) -> Result<(ProcessWord, usize), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let ResidentEtsStage::DeleteObjectValidate { table } =
            &*self.resident_ets.as_ref().expect("ETS holder").stage
        else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        Ok((
            self.x_regs[1],
            table
                .keypos()
                .checked_sub(1)
                .ok_or(ResidentEtsFailure::Table)?,
        ))
    }

    /// Admit detachment only after validating the complete authored tuple.
    #[doc(hidden)]
    pub fn finish_ets_delete_object_projection(
        &mut self,
        request: &ResidentEtsRequest,
        valid: bool,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_mut().expect("ETS holder");
        let ResidentEtsStage::DeleteObjectValidate { table } = &*holder.stage else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        *holder.stage = if valid {
            ResidentEtsStage::DeleteObjectDetach {
                table: Arc::clone(table),
            }
        } else {
            ResidentEtsStage::Badarg
        };
        Ok(())
    }

    /// Return the live source tuple and configured zero-based key field.
    #[doc(hidden)]
    pub fn ets_insert_key_projection(
        &self,
        request: &ResidentEtsRequest,
    ) -> Result<(ProcessWord, usize, bool), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_ref().expect("validated holder");
        let ResidentEtsStage::ProjectInsertKey { table } = &*holder.stage else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        let key_index = table
            .keypos()
            .checked_sub(1)
            .ok_or(ResidentEtsFailure::Table)?;
        let source = holder
            .insert_batch
            .as_ref()
            .and_then(|batch| batch.cursor)
            .unwrap_or(self.x_regs[1]);
        Ok((
            source,
            key_index,
            holder
                .insert_batch
                .as_ref()
                .is_some_and(|batch| batch.list_tail),
        ))
    }

    /// Publish one allocation-free tuple-key projection into the holder.
    #[doc(hidden)]
    pub fn finish_ets_insert_key_projection(
        &mut self,
        request: &ResidentEtsRequest,
        projection: Option<(ProcessWord, ProcessWord)>,
        tail: Option<ProcessWord>,
    ) -> Result<(), ResidentEtsFailure> {
        self.finish_ets_insert_member(request, projection, tail)
    }

    pub(crate) fn install_ets_hash_route(&mut self, hash: u64) -> Result<(), ResidentEtsFailure> {
        let holder = self
            .resident_ets
            .as_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        let ResidentEtsStage::Hash { table } = &*holder.stage else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        let Some(hash_table) = table.hash() else {
            return Err(ResidentEtsFailure::Table);
        };
        let route = holder
            .insert_batch
            .as_ref()
            .map_or_else(
                || hash_table.snapshot().query(hash),
                |batch| batch.hash_query(hash),
            )
            .map_err(|_| ResidentEtsFailure::Table)?;
        let table = Arc::clone(table);
        *holder.stage = ResidentEtsStage::HashCandidates {
            table,
            route,
            candidate: 0,
            collision_insertion: 0,
        };
        Ok(())
    }

    pub(crate) fn consume_ets_terminal(
        &mut self,
        owner: &ExecutionModuleDispatchBorrow,
        operation: ResidentEtsOperation,
        export_arity: u32,
    ) -> Result<Option<ResidentEtsTerminal>, ResidentEtsFailure> {
        let Some(holder) = self.resident_ets.as_ref() else {
            return Ok(None);
        };
        if holder.resume_ip != self.ip
            || holder.operation != operation
            || holder.export_arity != export_arity
            || !holder.owner.same_dispatch_owner(owner)
        {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        let terminal = match *holder.stage {
            ResidentEtsStage::Ready => Some(ResidentEtsTerminal::Ready),
            ResidentEtsStage::Badarg => Some(ResidentEtsTerminal::Badarg {
                cause: holder.endpoint_badarg_cause,
            }),
            ResidentEtsStage::SystemLimit => Some(ResidentEtsTerminal::SystemLimit),
            _ => None,
        };
        if terminal.is_some() {
            if terminal == Some(ResidentEtsTerminal::Ready)
                && operation == ResidentEtsOperation::SuperUser
            {
                self.ets_super_user = holder
                    .ets_super_user_target
                    .expect("ready super-user settlement retains its validated flag");
            }
            self.cancel_current_ets_holder();
        }
        Ok(terminal)
    }

    /// Retire one exact ETS holder before fatal containment.
    #[doc(hidden)]
    pub fn abort_ets_settlement(
        &mut self,
        request: ResidentEtsRequest,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(&request)?;
        if let Some(holder) = self.selected_call_trace.as_ref()
            && matches!(&holder.purpose, SelectedCallTracePurpose::EtsPredicate { ets_generation, owner }
                if *ets_generation == request.generation && owner.same_dispatch_owner(&request.owner))
        {
            let origin = (holder.generation, holder.resume_ip);
            if self
                .yielding_bif
                .as_ref()
                .is_some_and(|wrapper| wrapper.trace_origin == Some(origin))
            {
                self.yielding_bif = None;
            }
            self.clear_selected_call_trace();
        }
        self.cancel_current_ets_holder();
        Ok(())
    }

    pub(crate) fn ets_existing_plan() -> Result<PreparedTermBuildPlan, ResidentEtsFailure> {
        PreparedTermBuildPlan::build(1, |builder, roots| {
            let result = builder.existing(
                roots
                    .get(0)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            builder.select_result(result)
        })
        .map_err(|_| ResidentEtsFailure::Allocation)
    }

    fn ets_lookup_plan(root_count: usize) -> Result<PreparedTermBuildPlan, ResidentEtsFailure> {
        PreparedTermBuildPlan::build(root_count, move |builder, roots| {
            let mut list = builder.nil()?;
            for ordinal in (0..root_count).rev() {
                let object = builder.existing(
                    roots
                        .get(ordinal)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                list = builder.cons(object, list)?;
            }
            builder.select_result(list)
        })
        .map_err(|_| ResidentEtsFailure::Allocation)
    }

    fn ets_lookup_element_plan(
        root_count: usize,
        bag: bool,
    ) -> Result<PreparedTermBuildPlan, ResidentEtsFailure> {
        if bag {
            return Self::ets_lookup_plan(root_count);
        }
        if root_count != 1 {
            return Err(ResidentEtsFailure::Table);
        }
        Self::ets_existing_plan()
    }

    fn ets_lookup_element_paths(
        index: usize,
    ) -> Result<Box<[dreamvm_term::OwnedTermRolePath]>, ResidentEtsFailure> {
        let path = dreamvm_term::OwnedTermRolePath::root()
            .tuple_field(index)
            .map_err(|_| ResidentEtsFailure::Allocation)?;
        let mut paths = Vec::new();
        paths
            .try_reserve_exact(1)
            .map_err(|_| ResidentEtsFailure::Allocation)?;
        if paths.capacity() != 1 {
            return Err(ResidentEtsFailure::Allocation);
        }
        paths.push(path);
        Ok(paths.into_boxed_slice())
    }

    fn advance_ets_element_projection(
        owned: &mut Vec<dreamvm_term::OwnedTerm>,
        pending: &mut Option<ResidentEtsElementProjection>,
        remaining: &mut usize,
        index: usize,
        next: impl FnOnce() -> Result<Option<dreamvm_term::OwnedTerm>, ResidentEtsFailure>,
    ) -> Result<ResidentEtsElementProjectionStep, ResidentEtsFailure> {
        if *remaining == 0 {
            return Ok(ResidentEtsElementProjectionStep::Complete);
        }
        if owned.len() >= owned.capacity() {
            return Err(ResidentEtsFailure::Allocation);
        }
        let projection = if let Some(projection) = pending.take() {
            projection
        } else {
            let paths = Self::ets_lookup_element_paths(index)?;
            let source = next()?.ok_or(ResidentEtsFailure::Table)?;
            ResidentEtsElementProjection { source, paths }
        };
        match projection
            .source
            .select_same_backing_roles(projection.paths)
        {
            Ok(selection) => {
                let mut roles = selection.into_roles().into_iter();
                let field = roles.next().ok_or(ResidentEtsFailure::Table)?;
                if roles.next().is_some() {
                    return Err(ResidentEtsFailure::Table);
                }
                owned.push(field);
                *remaining = remaining.checked_sub(1).ok_or(ResidentEtsFailure::Table)?;
                Ok(ResidentEtsElementProjectionStep::Advanced)
            }
            Err(failure)
                if failure.rejection == dreamvm_term::OwnedTermRoleSelectionRejection::Storage =>
            {
                *pending = Some(ResidentEtsElementProjection {
                    source: failure.source,
                    paths: failure.paths,
                });
                Err(ResidentEtsFailure::Allocation)
            }
            Err(_) => Ok(ResidentEtsElementProjectionStep::Invalid),
        }
    }

    fn prepare_ets_insert(holder: &mut ResidentEtsHolder) -> Result<(), ResidentEtsFailure> {
        let ResidentEtsStage::InsertSources {
            route: route_slot,
            key: Some(key),
            object: Some(object),
        } = &mut *holder.stage
        else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        let route = route_slot.take().ok_or(ResidentEtsFailure::StaleRequest)?;
        let next = match route {
            ResidentEtsInsertRoute::HashSelected {
                table,
                selected,
                objects: existing,
            } => {
                let objects = if let Some(mut existing) = existing {
                    if existing.len() >= existing.capacity() {
                        *route_slot = Some(ResidentEtsInsertRoute::HashSelected {
                            table,
                            selected,
                            objects: Some(existing),
                        });
                        return Err(ResidentEtsFailure::Allocation);
                    }
                    existing.push(object.clone());
                    existing
                } else {
                    let mut objects = Vec::new();
                    if objects.try_reserve_exact(1).is_err() {
                        *route_slot = Some(ResidentEtsInsertRoute::HashSelected {
                            table,
                            selected,
                            objects: None,
                        });
                        return Err(ResidentEtsFailure::Allocation);
                    }
                    objects.push(object.clone());
                    objects
                };
                match selected.prepare_replace(key.clone(), objects) {
                    Ok(mutation) => ResidentEtsInsertRoute::HashPrepared { table, mutation },
                    Err(failure) => {
                        let allocation = matches!(
                            failure.rejection(),
                            dreamvm_term::ResidentEtsSetStoreRejection::Allocation
                        );
                        *route_slot = Some(ResidentEtsInsertRoute::HashRetry { table, failure });
                        return Err(if allocation {
                            ResidentEtsFailure::Allocation
                        } else {
                            ResidentEtsFailure::Table
                        });
                    }
                }
            }
            ResidentEtsInsertRoute::HashMissing {
                table,
                route: hash_route,
                collision_insertion,
            } => {
                let mut objects = Vec::new();
                if objects.try_reserve_exact(1).is_err() {
                    *route_slot = Some(ResidentEtsInsertRoute::HashMissing {
                        table,
                        route: hash_route,
                        collision_insertion,
                    });
                    return Err(ResidentEtsFailure::Allocation);
                }
                objects.push(object.clone());
                match hash_route.prepare_missing_insert(key.clone(), objects, collision_insertion) {
                    Ok(mutation) => ResidentEtsInsertRoute::HashPrepared { table, mutation },
                    Err(failure) => {
                        let allocation = matches!(
                            failure.rejection(),
                            dreamvm_term::ResidentEtsSetStoreRejection::Allocation
                        );
                        *route_slot = Some(ResidentEtsInsertRoute::HashRetry { table, failure });
                        return Err(if allocation {
                            ResidentEtsFailure::Allocation
                        } else {
                            ResidentEtsFailure::Table
                        });
                    }
                }
            }
            ResidentEtsInsertRoute::Ordered { table, step } => {
                let mut objects = Vec::new();
                if objects.try_reserve_exact(1).is_err() {
                    *route_slot = Some(ResidentEtsInsertRoute::Ordered { table, step });
                    return Err(ResidentEtsFailure::Allocation);
                }
                objects.push(object.clone());
                match step.prepare_put(key.clone(), objects) {
                    Ok(mutation) => ResidentEtsInsertRoute::OrderedPrepared { table, mutation },
                    Err(failure) => {
                        let allocation = matches!(
                            failure.rejection(),
                            dreamvm_ets::ResidentEtsOrderedRejection::Allocation
                        );
                        *route_slot = Some(ResidentEtsInsertRoute::OrderedRetry { table, failure });
                        return Err(if allocation {
                            ResidentEtsFailure::Allocation
                        } else {
                            ResidentEtsFailure::Table
                        });
                    }
                }
            }
            ResidentEtsInsertRoute::HashRetry { table, failure } => match failure.retry() {
                Ok(mutation) => ResidentEtsInsertRoute::HashPrepared { table, mutation },
                Err(failure) => {
                    let allocation = matches!(
                        failure.rejection(),
                        dreamvm_term::ResidentEtsSetStoreRejection::Allocation
                    );
                    *route_slot = Some(ResidentEtsInsertRoute::HashRetry { table, failure });
                    return Err(if allocation {
                        ResidentEtsFailure::Allocation
                    } else {
                        ResidentEtsFailure::Table
                    });
                }
            },
            ResidentEtsInsertRoute::OrderedRetry { table, failure } => match failure.retry() {
                Ok(mutation) => ResidentEtsInsertRoute::OrderedPrepared { table, mutation },
                Err(failure) => {
                    let allocation = matches!(
                        failure.rejection(),
                        dreamvm_ets::ResidentEtsOrderedRejection::Allocation
                    );
                    *route_slot = Some(ResidentEtsInsertRoute::OrderedRetry { table, failure });
                    return Err(if allocation {
                        ResidentEtsFailure::Allocation
                    } else {
                        ResidentEtsFailure::Table
                    });
                }
            },
            prepared @ (ResidentEtsInsertRoute::HashPrepared { .. }
            | ResidentEtsInsertRoute::OrderedPrepared { .. }) => prepared,
        };
        let mut next = next;
        if let ResidentEtsInsertRoute::OrderedPrepared { table, mutation } = &mut next
            && let Some(counter) = &holder.counter
            && !counter.missing
            && if counter.element {
                if table.compressed() {
                    counter.immediate_element_updates
                } else {
                    counter.no_resize_element
                }
            } else {
                counter
                    .recipe
                    .as_ref()
                    .is_some_and(|recipe| recipe.preserves_update_path(table.compressed()))
            }
        {
            mutation.qualify_update_without_resize();
        }
        *route_slot = Some(next);
        Ok(())
    }

    fn prepare_ets_remove_route(
        route_slot: &mut Option<ResidentEtsDeleteRoute>,
    ) -> Result<(), ResidentEtsFailure> {
        let route = route_slot.take().ok_or(ResidentEtsFailure::StaleRequest)?;
        let next = match route {
            ResidentEtsDeleteRoute::HashRetry { table, failure } => match failure.retry() {
                Ok(mutation) => ResidentEtsDeleteRoute::HashPrepared { table, mutation },
                Err(failure) => {
                    let allocation = matches!(
                        failure.rejection(),
                        dreamvm_term::ResidentEtsSetStoreRejection::Allocation
                    );
                    *route_slot = Some(ResidentEtsDeleteRoute::HashRetry { table, failure });
                    return Err(if allocation {
                        ResidentEtsFailure::Allocation
                    } else {
                        ResidentEtsFailure::Table
                    });
                }
            },
            prepared @ (ResidentEtsDeleteRoute::HashPrepared { .. }
            | ResidentEtsDeleteRoute::OrderedPrepared { .. }) => prepared,
        };
        *route_slot = Some(next);
        Ok(())
    }

    fn prepare_ets_delete(holder: &mut ResidentEtsHolder) -> Result<(), ResidentEtsFailure> {
        let ResidentEtsStage::Delete { route } = &mut *holder.stage else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        Self::prepare_ets_remove_route(route)
    }

    /// Select the next bounded scheduler action for one exact ETS request.
    #[doc(hidden)]
    pub fn start_or_resume_ets_settlement(
        &mut self,
        request: &ResidentEtsRequest,
    ) -> Result<ResidentEtsAction, ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        if selected_ets_insert::advance_validation(holder)? {
            return Ok(ResidentEtsAction::AdvanceInsertBatch);
        }
        let operation = if holder
            .insert_batch
            .as_ref()
            .is_some_and(|batch| batch.inserting)
            && request.operation == ResidentEtsOperation::InsertNew
        {
            ResidentEtsOperation::Insert
        } else {
            request.operation
        };
        if let Some(counter) = holder.counter.as_ref()
            && matches!(*holder.stage, ResidentEtsStage::InsertSources { .. })
            && counter.phase != ResidentEtsCounterPhase::Mutation
        {
            return Ok(if counter.phase == ResidentEtsCounterPhase::Import {
                ResidentEtsAction::BuildCounterResult
            } else {
                ResidentEtsAction::AdvanceCounter
            });
        }
        match &*holder.stage {
            ResidentEtsStage::DeleteObjectValidate { .. } => {
                Ok(ResidentEtsAction::ValidateDeleteObject)
            }
            ResidentEtsStage::DeleteObjectDetach { .. } => {
                Ok(ResidentEtsAction::DetachDeleteObject)
            }
            ResidentEtsStage::AllStart { .. } => Ok(ResidentEtsAction::BeginAll),
            ResidentEtsStage::AllBuild {
                next: 0,
                replies: Some((remaining, _)),
                ..
            } if *remaining != 0 => Ok(ResidentEtsAction::PublishAllReply),
            ResidentEtsStage::AllBuild { next: 0, .. } => Ok(ResidentEtsAction::FinishAll),
            ResidentEtsStage::AllBuild { .. } => Ok(ResidentEtsAction::BuildAllItem),
            ResidentEtsStage::InfoBuild { .. }
            | ResidentEtsStage::RenameBuild { .. }
            | ResidentEtsStage::SetOptionsBuild { .. }
            | ResidentEtsStage::ClearBuildCount { .. } => Ok(ResidentEtsAction::BuildInfo),
            ResidentEtsStage::FixationBuild { ready, .. } => Ok(if *ready {
                ResidentEtsAction::BuildInfo
            } else {
                ResidentEtsAction::AdvanceFixation
            }),
            ResidentEtsStage::ClearCommit { .. } => Ok(ResidentEtsAction::CommitClearObjects),
            ResidentEtsStage::SelectDeleteCount | ResidentEtsStage::SelectCountResult { .. } => {
                Ok(ResidentEtsAction::BuildInfo)
            }
            ResidentEtsStage::SelectDeleteDrive => Ok(ResidentEtsAction::AdvanceSelectDelete),
            ResidentEtsStage::InfoFixationStart { .. } => Ok(ResidentEtsAction::BeginInfoFixation),
            ResidentEtsStage::InfoFixation { phase, .. } => Ok(match phase {
                selected_ets_fixation::InfoPhase::Scan => ResidentEtsAction::AdvanceInfoFixation,
                selected_ets_fixation::InfoPhase::Build { .. } => {
                    ResidentEtsAction::BuildInfoFixationItem
                }
                selected_ets_fixation::InfoPhase::Finish => ResidentEtsAction::FinishInfoFixation,
            }),
            ResidentEtsStage::InfoBinaryStart { .. } => Ok(ResidentEtsAction::BeginInfoBinary),
            ResidentEtsStage::InfoBinaryScan { .. } => Ok(ResidentEtsAction::AdvanceInfoBinary),
            ResidentEtsStage::InfoBinaryBuild { next: 0, .. } => {
                Ok(ResidentEtsAction::FinishInfoBinary)
            }
            ResidentEtsStage::InfoBinaryBuild { .. } => Ok(ResidentEtsAction::BuildInfoBinaryItem),
            ResidentEtsStage::SetOptions {
                phase:
                    ResidentEtsSetOptionsPhase::ProjectOption | ResidentEtsSetOptionsPhase::ProjectGift,
                ..
            } => Ok(ResidentEtsAction::ProjectHeirData),
            ResidentEtsStage::SetOptions {
                phase: ResidentEtsSetOptionsPhase::DetachGift,
                ..
            } => Ok(ResidentEtsAction::DetachHeirData),
            ResidentEtsStage::SetOptions { .. } => Err(ResidentEtsFailure::StaleRequest),
            ResidentEtsStage::GiveAway {
                recipient_qualified: false,
                ..
            } => Ok(ResidentEtsAction::QualifyGiveAway),
            ResidentEtsStage::GiveAway { receipt, .. } => Ok(if receipt.has_gift() {
                ResidentEtsAction::CommitGiveAway
            } else {
                ResidentEtsAction::DetachHeirData
            }),
            ResidentEtsStage::NewProjectHeirData { .. } => Ok(ResidentEtsAction::ProjectHeirData),
            ResidentEtsStage::NewDetachHeirData { .. } => Ok(ResidentEtsAction::DetachHeirData),
            ResidentEtsStage::NewPrepare { .. } => Ok(ResidentEtsAction::PrepareCreate),
            ResidentEtsStage::NewBuildResult { .. } => Ok(ResidentEtsAction::BuildCreateResult),
            ResidentEtsStage::NewCommit { .. } => Ok(ResidentEtsAction::CommitCreate),
            ResidentEtsStage::DeleteTable { .. } => Ok(ResidentEtsAction::CommitDeleteTable),
            ResidentEtsStage::FoldStart { .. } => Ok(ResidentEtsAction::BeginFold),
            ResidentEtsStage::FoldCursor { .. } => Ok(ResidentEtsAction::AdvanceFold),
            ResidentEtsStage::RawStart { .. } | ResidentEtsStage::RawKeys { .. } => {
                Ok(ResidentEtsAction::AdvanceRawKeys)
            }
            ResidentEtsStage::RawLookup { .. } | ResidentEtsStage::SlotLookup { .. } => {
                Ok(ResidentEtsAction::AdvanceLookup)
            }
            ResidentEtsStage::MatchPatternDetach { .. } => {
                Ok(ResidentEtsAction::DetachMatchPattern)
            }
            ResidentEtsStage::MatchPatternCompile { .. } => {
                Ok(ResidentEtsAction::AdvanceMatchPatternCompile)
            }
            ResidentEtsStage::PageResumeProject { .. } => Ok(ResidentEtsAction::ProjectPageResume),
            ResidentEtsStage::PageCompare { .. } | ResidentEtsStage::PageBoundsCompare { .. } => {
                Err(ResidentEtsFailure::StaleRequest)
            }
            ResidentEtsStage::PageResult { .. }
                if holder
                    .pagination
                    .as_ref()
                    .is_some_and(|page| !page.exhausted && page.program_reference.is_none()) =>
            {
                Ok(ResidentEtsAction::BuildCompiledMatchSpec)
            }
            ResidentEtsStage::PageResult { .. } => Ok(ResidentEtsAction::AdvanceMatchResultPlan),
            ResidentEtsStage::CompiledMatchSpecResult => {
                Ok(ResidentEtsAction::BuildCompiledMatchSpec)
            }
            ResidentEtsStage::RunNext | ResidentEtsStage::RunAttachNext => {
                Ok(ResidentEtsAction::AdvanceCompiledMatchSpecRun)
            }
            ResidentEtsStage::RunAttachBuild => Ok(ResidentEtsAction::BuildCompiledMatchSpecCons),
            ResidentEtsStage::RunCandidateDetach => {
                holder
                    .match_results
                    .try_reserve(1)
                    .map_err(|_| ResidentEtsFailure::Allocation)?;
                Ok(ResidentEtsAction::DetachCompiledMatchSpecSource)
            }
            ResidentEtsStage::ProjectInsertKey { .. } => Ok(ResidentEtsAction::ProjectInsertKey),
            ResidentEtsStage::HashCandidates {
                route, candidate, ..
            } if holder.candidate_root.is_none() => {
                let candidate = route
                    .candidate(*candidate)
                    .map_err(|rejection| {
                        if matches!(
                            rejection,
                            dreamvm_term::ResidentEtsSetStoreRejection::Allocation
                        ) {
                            ResidentEtsFailure::Allocation
                        } else {
                            ResidentEtsFailure::Table
                        }
                    })?
                    .ok_or(ResidentEtsFailure::StaleRequest)?;
                let plan = Self::ets_existing_plan()?;
                let mut owned = Vec::new();
                owned
                    .try_reserve_exact(1)
                    .map_err(|_| ResidentEtsFailure::Allocation)?;
                owned.push(candidate.key);
                let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
                let ResidentEtsStage::HashCandidates {
                    table,
                    route,
                    candidate,
                    collision_insertion,
                } = old
                else {
                    unreachable!("the hash candidate stage was checked")
                };
                *holder.stage = ResidentEtsStage::CandidateImport {
                    continuation: Some(ResidentEtsCandidateContinuation::Hash {
                        table,
                        route,
                        candidate,
                        collision_insertion,
                    }),
                    owned: Some(owned),
                    plan: Some(plan),
                };
                Ok(ResidentEtsAction::ImportCandidate)
            }
            ResidentEtsStage::OrderedCandidates { step, .. } if holder.candidate_root.is_none() => {
                let candidate = step.candidate().ok_or(ResidentEtsFailure::StaleRequest)?;
                let plan = Self::ets_existing_plan()?;
                let mut owned = Vec::new();
                owned
                    .try_reserve_exact(1)
                    .map_err(|_| ResidentEtsFailure::Allocation)?;
                owned.push(candidate.key);
                let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
                let ResidentEtsStage::OrderedCandidates { table, step } = old else {
                    unreachable!("the ordered candidate stage was checked")
                };
                *holder.stage = ResidentEtsStage::CandidateImport {
                    continuation: Some(ResidentEtsCandidateContinuation::Ordered { table, step }),
                    owned: Some(owned),
                    plan: Some(plan),
                };
                Ok(ResidentEtsAction::ImportCandidate)
            }
            ResidentEtsStage::BagCandidates {
                objects, candidate, ..
            } if holder.candidate_root.is_none() && *candidate < objects.len() => {
                let plan = Self::ets_existing_plan()?;
                let mut owned = Vec::new();
                owned
                    .try_reserve_exact(1)
                    .map_err(|_| ResidentEtsFailure::Allocation)?;
                owned.push(
                    objects
                        .get(*candidate)
                        .cloned()
                        .ok_or(ResidentEtsFailure::StaleRequest)?,
                );
                let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
                let ResidentEtsStage::BagCandidates {
                    table,
                    selected,
                    objects,
                    candidate,
                } = old
                else {
                    unreachable!("the bag candidate stage was checked")
                };
                *holder.stage = ResidentEtsStage::CandidateImport {
                    continuation: Some(ResidentEtsCandidateContinuation::Bag {
                        table,
                        selected,
                        objects,
                        candidate,
                    }),
                    owned: Some(owned),
                    plan: Some(plan),
                };
                Ok(ResidentEtsAction::ImportCandidate)
            }
            ResidentEtsStage::CandidateImport { .. } => Ok(ResidentEtsAction::ImportCandidate),
            ResidentEtsStage::SelectedHash { selected, .. }
                if operation == ResidentEtsOperation::LookupBinaryInfo =>
            {
                let objects = selected.objects().map_err(|rejection| {
                    if matches!(
                        rejection,
                        dreamvm_term::ResidentEtsSetStoreRejection::Allocation
                    ) {
                        ResidentEtsFailure::Allocation
                    } else {
                        ResidentEtsFailure::Table
                    }
                })?;
                *holder.stage = ResidentEtsStage::InfoBinaryStart {
                    source: ResidentEtsBinaryInfoStart::Key(Some(
                        ResidentEtsBinaryInfoCursor::from_hash_key(objects),
                    )),
                };
                Ok(ResidentEtsAction::BeginInfoBinary)
            }
            ResidentEtsStage::SelectedOrdered { selected, .. }
                if operation == ResidentEtsOperation::LookupBinaryInfo =>
            {
                let objects = selected.objects().ok_or(ResidentEtsFailure::Table)?;
                *holder.stage = ResidentEtsStage::InfoBinaryStart {
                    source: ResidentEtsBinaryInfoStart::Key(Some(
                        ResidentEtsBinaryInfoCursor::from_ordered_key(objects),
                    )),
                };
                Ok(ResidentEtsAction::BeginInfoBinary)
            }
            ResidentEtsStage::Missing { .. }
                if operation == ResidentEtsOperation::LookupBinaryInfo =>
            {
                *holder.stage = ResidentEtsStage::InfoBinaryStart {
                    source: ResidentEtsBinaryInfoStart::Key(Some(
                        ResidentEtsBinaryInfoCursor::empty_key(),
                    )),
                };
                Ok(ResidentEtsAction::BeginInfoBinary)
            }
            ResidentEtsStage::SelectedHash { selected, .. }
                if operation == ResidentEtsOperation::Take =>
            {
                let cursor = selected.objects().map_err(|rejection| {
                    if matches!(
                        rejection,
                        dreamvm_term::ResidentEtsSetStoreRejection::Allocation
                    ) {
                        ResidentEtsFailure::Allocation
                    } else {
                        ResidentEtsFailure::Table
                    }
                })?;
                let mut owned = Vec::new();
                owned
                    .try_reserve_exact(cursor.len())
                    .map_err(|_| ResidentEtsFailure::Allocation)?;
                let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
                let ResidentEtsStage::SelectedHash { table, selected } = old else {
                    unreachable!("the selected take stage was checked")
                };
                let route = match selected.prepare_remove() {
                    Ok(mutation) => ResidentEtsDeleteRoute::HashPrepared { table, mutation },
                    Err(failure) => {
                        let allocation = matches!(
                            failure.rejection(),
                            dreamvm_term::ResidentEtsSetStoreRejection::Allocation
                        );
                        *holder.stage = ResidentEtsStage::TakeHash {
                            cursor,
                            owned,
                            route: Some(ResidentEtsDeleteRoute::HashRetry { table, failure }),
                        };
                        return Err(if allocation {
                            ResidentEtsFailure::Allocation
                        } else {
                            ResidentEtsFailure::Table
                        });
                    }
                };
                *holder.stage = ResidentEtsStage::TakeHash {
                    cursor,
                    owned,
                    route: Some(route),
                };
                Ok(ResidentEtsAction::AdvanceLookup)
            }
            ResidentEtsStage::SelectedOrdered { selected, .. }
                if operation == ResidentEtsOperation::Take =>
            {
                let cursor = selected.objects().ok_or(ResidentEtsFailure::Table)?;
                let mut owned = Vec::new();
                owned
                    .try_reserve_exact(cursor.len())
                    .map_err(|_| ResidentEtsFailure::Allocation)?;
                let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
                let ResidentEtsStage::SelectedOrdered { table, selected } = old else {
                    unreachable!("the selected take stage was checked")
                };
                let mutation = selected
                    .prepare_remove()
                    .ok_or(ResidentEtsFailure::StaleRequest)?;
                *holder.stage = ResidentEtsStage::TakeOrdered {
                    cursor,
                    owned,
                    route: Some(ResidentEtsDeleteRoute::OrderedPrepared { table, mutation }),
                };
                Ok(ResidentEtsAction::AdvanceLookup)
            }
            ResidentEtsStage::SelectedHash { selected, .. }
                if operation == ResidentEtsOperation::Lookup =>
            {
                let cursor = selected.objects().map_err(|rejection| {
                    if matches!(
                        rejection,
                        dreamvm_term::ResidentEtsSetStoreRejection::Allocation
                    ) {
                        ResidentEtsFailure::Allocation
                    } else {
                        ResidentEtsFailure::Table
                    }
                })?;
                let mut owned = Vec::new();
                owned
                    .try_reserve_exact(cursor.len())
                    .map_err(|_| ResidentEtsFailure::Allocation)?;
                *holder.stage = ResidentEtsStage::LookupHash { cursor, owned };
                Ok(ResidentEtsAction::AdvanceLookup)
            }
            ResidentEtsStage::SelectedOrdered { selected, .. }
                if operation == ResidentEtsOperation::Lookup =>
            {
                let cursor = selected.objects().ok_or(ResidentEtsFailure::Table)?;
                let mut owned = Vec::new();
                owned
                    .try_reserve_exact(cursor.len())
                    .map_err(|_| ResidentEtsFailure::Allocation)?;
                *holder.stage = ResidentEtsStage::LookupOrdered { cursor, owned };
                Ok(ResidentEtsAction::AdvanceLookup)
            }
            ResidentEtsStage::SelectedHash { table, selected }
                if matches!(
                    operation,
                    ResidentEtsOperation::LookupElement
                        | ResidentEtsOperation::LookupElementDefault
                ) =>
            {
                let cursor = selected.objects().map_err(|rejection| {
                    if matches!(
                        rejection,
                        dreamvm_term::ResidentEtsSetStoreRejection::Allocation
                    ) {
                        ResidentEtsFailure::Allocation
                    } else {
                        ResidentEtsFailure::Table
                    }
                })?;
                let remaining = cursor.len();
                let mut owned = Vec::new();
                owned
                    .try_reserve_exact(remaining)
                    .map_err(|_| ResidentEtsFailure::Allocation)?;
                let bag = matches!(
                    table.table_type(),
                    dreamvm_ets::TableType::Bag | dreamvm_ets::TableType::DuplicateBag
                );
                *holder.stage = ResidentEtsStage::LookupElementHash {
                    cursor,
                    owned,
                    pending: None,
                    remaining,
                    bag,
                };
                Ok(ResidentEtsAction::AdvanceLookup)
            }
            ResidentEtsStage::SelectedOrdered { table, selected }
                if matches!(
                    operation,
                    ResidentEtsOperation::LookupElement
                        | ResidentEtsOperation::LookupElementDefault
                ) =>
            {
                let cursor = selected.objects().ok_or(ResidentEtsFailure::Table)?;
                let remaining = cursor.len();
                let mut owned = Vec::new();
                owned
                    .try_reserve_exact(remaining)
                    .map_err(|_| ResidentEtsFailure::Allocation)?;
                let bag = matches!(
                    table.table_type(),
                    dreamvm_ets::TableType::Bag | dreamvm_ets::TableType::DuplicateBag
                );
                *holder.stage = ResidentEtsStage::LookupElementOrdered {
                    cursor,
                    owned,
                    pending: None,
                    remaining,
                    bag,
                };
                Ok(ResidentEtsAction::AdvanceLookup)
            }
            ResidentEtsStage::LookupHash { .. }
            | ResidentEtsStage::LookupOrdered { .. }
            | ResidentEtsStage::TakeHash { .. }
            | ResidentEtsStage::TakeOrdered { .. }
            | ResidentEtsStage::LookupElementHash { .. }
            | ResidentEtsStage::LookupElementOrdered { .. } => {
                let route = match &mut *holder.stage {
                    ResidentEtsStage::TakeHash { route, .. }
                    | ResidentEtsStage::TakeOrdered { route, .. } => Some(route),
                    _ => None,
                };
                if let Some(route) = route {
                    Self::prepare_ets_remove_route(route)?;
                }
                Ok(ResidentEtsAction::AdvanceLookup)
            }
            ResidentEtsStage::BagObjects { .. } => Ok(ResidentEtsAction::AdvanceLookup),
            ResidentEtsStage::SelectedHash { .. }
            | ResidentEtsStage::SelectedOrdered { .. }
            | ResidentEtsStage::Missing { .. }
                if matches!(
                    operation,
                    ResidentEtsOperation::SelectDelete
                        | ResidentEtsOperation::SelectReplace
                        | ResidentEtsOperation::DeleteObject
                ) =>
            {
                self.install_ets_select_delete_bucket(request)?;
                Ok(ResidentEtsAction::AdvanceSelectDelete)
            }
            ResidentEtsStage::SelectedHash { .. } | ResidentEtsStage::SelectedOrdered { .. }
                if operation == ResidentEtsOperation::Member =>
            {
                Ok(ResidentEtsAction::Boolean(true))
            }
            ResidentEtsStage::SelectedHash { .. } | ResidentEtsStage::SelectedOrdered { .. }
                if operation == ResidentEtsOperation::DeleteKey =>
            {
                let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
                let route = match old {
                    ResidentEtsStage::SelectedHash { table, selected } => {
                        match selected.prepare_remove() {
                            Ok(mutation) => {
                                ResidentEtsDeleteRoute::HashPrepared { table, mutation }
                            }
                            Err(failure) => {
                                let allocation = matches!(
                                    failure.rejection(),
                                    dreamvm_term::ResidentEtsSetStoreRejection::Allocation
                                );
                                *holder.stage = ResidentEtsStage::Delete {
                                    route: Some(ResidentEtsDeleteRoute::HashRetry {
                                        table,
                                        failure,
                                    }),
                                };
                                return Err(if allocation {
                                    ResidentEtsFailure::Allocation
                                } else {
                                    ResidentEtsFailure::Table
                                });
                            }
                        }
                    }
                    ResidentEtsStage::SelectedOrdered { table, selected } => {
                        let mutation = selected
                            .prepare_remove()
                            .ok_or(ResidentEtsFailure::StaleRequest)?;
                        ResidentEtsDeleteRoute::OrderedPrepared { table, mutation }
                    }
                    _ => unreachable!("the selected delete stage was checked"),
                };
                *holder.stage = ResidentEtsStage::Delete { route: Some(route) };
                Ok(ResidentEtsAction::CommitDelete)
            }
            ResidentEtsStage::Missing { .. } if operation == ResidentEtsOperation::Lookup => {
                Ok(ResidentEtsAction::LookupMissing)
            }
            ResidentEtsStage::Missing { .. } if operation == ResidentEtsOperation::Member => {
                Ok(ResidentEtsAction::Boolean(false))
            }
            ResidentEtsStage::Missing { .. }
                if operation == ResidentEtsOperation::LookupElement =>
            {
                holder.endpoint_badarg_cause = Some("badkey");
                *holder.stage = ResidentEtsStage::Badarg;
                Ok(ResidentEtsAction::Badarg)
            }
            ResidentEtsStage::Missing { .. }
                if operation == ResidentEtsOperation::LookupElementDefault =>
            {
                let result = holder
                    .default_root
                    .ok_or(ResidentEtsFailure::StaleRequest)?;
                Ok(ResidentEtsAction::LookupElementDefault(result))
            }
            ResidentEtsStage::Missing { .. } if operation == ResidentEtsOperation::Take => {
                Ok(ResidentEtsAction::LookupMissing)
            }
            ResidentEtsStage::Missing { .. } if operation == ResidentEtsOperation::DeleteKey => {
                Ok(ResidentEtsAction::Boolean(true))
            }
            ResidentEtsStage::InsertNoop
                if holder
                    .insert_batch
                    .as_ref()
                    .is_some_and(|batch| batch.next < batch.roots.len()) =>
            {
                selected_ets_insert::advance_noop(holder)?;
                Ok(ResidentEtsAction::AdvanceInsertBatch)
            }
            ResidentEtsStage::InsertNoop
                if holder
                    .insert_batch
                    .as_ref()
                    .is_some_and(|batch| batch.has_pending_mutation()) =>
            {
                Ok(ResidentEtsAction::CommitInsert)
            }
            ResidentEtsStage::InsertNoop => Ok(ResidentEtsAction::Boolean(true)),
            ResidentEtsStage::SelectedHash { .. } | ResidentEtsStage::SelectedOrdered { .. }
                if operation == ResidentEtsOperation::InsertNew =>
            {
                Ok(ResidentEtsAction::Boolean(false))
            }
            ResidentEtsStage::SelectedHash { table, selected }
                if operation == ResidentEtsOperation::Insert
                    && matches!(
                        table.table_type(),
                        dreamvm_ets::TableType::Bag | dreamvm_ets::TableType::DuplicateBag
                    ) =>
            {
                let cursor = selected.objects().map_err(|rejection| {
                    if matches!(
                        rejection,
                        dreamvm_term::ResidentEtsSetStoreRejection::Allocation
                    ) {
                        ResidentEtsFailure::Allocation
                    } else {
                        ResidentEtsFailure::Table
                    }
                })?;
                let capacity = cursor
                    .len()
                    .checked_add(1)
                    .ok_or(ResidentEtsFailure::Allocation)?;
                let mut objects = Vec::new();
                objects
                    .try_reserve_exact(capacity)
                    .map_err(|_| ResidentEtsFailure::Allocation)?;
                if objects.capacity() < capacity {
                    return Err(ResidentEtsFailure::Allocation);
                }
                let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
                let ResidentEtsStage::SelectedHash { table, selected } = old else {
                    unreachable!("the selected bag stage was checked")
                };
                *holder.stage = ResidentEtsStage::BagObjects {
                    table,
                    selected,
                    cursor,
                    objects,
                };
                Ok(ResidentEtsAction::AdvanceLookup)
            }
            ResidentEtsStage::BagCandidates {
                objects, candidate, ..
            } if *candidate >= objects.len() => {
                let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
                let ResidentEtsStage::BagCandidates {
                    table,
                    selected,
                    objects,
                    ..
                } = old
                else {
                    unreachable!("the exhausted bag candidate stage was checked")
                };
                *holder.stage = ResidentEtsStage::InsertSources {
                    route: Some(ResidentEtsInsertRoute::HashSelected {
                        table,
                        selected,
                        objects: Some(objects),
                    }),
                    key: None,
                    object: None,
                };
                Ok(ResidentEtsAction::DetachInsertKey)
            }
            ResidentEtsStage::SelectedHash { .. }
            | ResidentEtsStage::SelectedOrdered { .. }
            | ResidentEtsStage::MissingHashInsert { .. }
            | ResidentEtsStage::MissingOrderedInsert { .. }
                if holder.counter.is_some() =>
            {
                let missing = matches!(
                    *holder.stage,
                    ResidentEtsStage::MissingHashInsert { .. }
                        | ResidentEtsStage::MissingOrderedInsert { .. }
                );
                if missing && operation == ResidentEtsOperation::UpdateElement {
                    return Ok(ResidentEtsAction::Boolean(false));
                }
                if missing && operation == ResidentEtsOperation::UpdateCounter {
                    holder.endpoint_badarg_cause = Some("badkey");
                    self.finish_ets_badarg(request)?;
                    return Ok(ResidentEtsAction::Badarg);
                }
                let mut owned = Vec::new();
                owned
                    .try_reserve_exact(1)
                    .map_err(|_| ResidentEtsFailure::Allocation)?;
                if !missing {
                    let source = match &*holder.stage {
                        ResidentEtsStage::SelectedHash { selected, .. } => selected
                            .objects()
                            .map_err(|_| ResidentEtsFailure::Allocation)?
                            .next()
                            .map_err(|_| ResidentEtsFailure::Table)?,
                        ResidentEtsStage::SelectedOrdered { selected, .. } => {
                            selected.objects().ok_or(ResidentEtsFailure::Table)?.next()
                        }
                        _ => unreachable!(),
                    }
                    .ok_or(ResidentEtsFailure::Table)?;
                    owned.push(source);
                }
                let plan = if missing {
                    None
                } else {
                    Some(Self::ets_existing_plan()?)
                };
                let old = std::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
                let route = match old {
                    ResidentEtsStage::SelectedHash { table, selected } => {
                        ResidentEtsInsertRoute::HashSelected {
                            table,
                            selected,
                            objects: None,
                        }
                    }
                    ResidentEtsStage::SelectedOrdered { table, selected } => {
                        ResidentEtsInsertRoute::Ordered {
                            table,
                            step: selected,
                        }
                    }
                    ResidentEtsStage::MissingHashInsert {
                        table,
                        route,
                        collision_insertion,
                    } => ResidentEtsInsertRoute::HashMissing {
                        table,
                        route,
                        collision_insertion,
                    },
                    ResidentEtsStage::MissingOrderedInsert { table, step } => {
                        ResidentEtsInsertRoute::Ordered { table, step }
                    }
                    _ => unreachable!(),
                };
                holder
                    .counter
                    .as_deref_mut()
                    .expect("counter owner")
                    .missing = missing;
                if missing {
                    holder.candidate_root = holder.default_root;
                    *holder.stage = ResidentEtsStage::InsertSources {
                        route: Some(route),
                        key: None,
                        object: None,
                    };
                    Ok(ResidentEtsAction::AdvanceCounter)
                } else {
                    *holder.stage = ResidentEtsStage::CandidateImport {
                        continuation: Some(ResidentEtsCandidateContinuation::Counter { route }),
                        owned: Some(owned),
                        plan,
                    };
                    Ok(ResidentEtsAction::ImportCandidate)
                }
            }
            ResidentEtsStage::SelectedHash { .. }
            | ResidentEtsStage::SelectedOrdered { .. }
            | ResidentEtsStage::MissingHashInsert { .. }
            | ResidentEtsStage::MissingOrderedInsert { .. }
                if operation == ResidentEtsOperation::Insert
                    || operation == ResidentEtsOperation::InsertNew =>
            {
                let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
                let route = match old {
                    ResidentEtsStage::SelectedHash { table, selected } => {
                        ResidentEtsInsertRoute::HashSelected {
                            table,
                            selected,
                            objects: None,
                        }
                    }
                    ResidentEtsStage::SelectedOrdered { table, selected } => {
                        ResidentEtsInsertRoute::Ordered {
                            table,
                            step: selected,
                        }
                    }
                    ResidentEtsStage::MissingHashInsert {
                        table,
                        route,
                        collision_insertion,
                    } => ResidentEtsInsertRoute::HashMissing {
                        table,
                        route,
                        collision_insertion,
                    },
                    ResidentEtsStage::MissingOrderedInsert { table, step } => {
                        ResidentEtsInsertRoute::Ordered { table, step }
                    }
                    _ => unreachable!("the insert route stage was checked"),
                };
                *holder.stage = ResidentEtsStage::InsertSources {
                    route: Some(route),
                    key: None,
                    object: None,
                };
                Ok(ResidentEtsAction::DetachInsertKey)
            }
            ResidentEtsStage::InsertSources { key: None, .. } => {
                Ok(ResidentEtsAction::DetachInsertKey)
            }
            ResidentEtsStage::InsertSources {
                key: Some(_),
                object: None,
                ..
            } => Ok(ResidentEtsAction::DetachInsertObject),
            ResidentEtsStage::InsertSources {
                route:
                    Some(
                        ResidentEtsInsertRoute::HashPrepared { .. }
                        | ResidentEtsInsertRoute::OrderedPrepared { .. },
                    ),
                key: Some(_),
                object: Some(_),
            } => Ok(if holder.counter.is_some() {
                ResidentEtsAction::CommitCounter
            } else {
                ResidentEtsAction::CommitInsert
            }),
            ResidentEtsStage::InsertSources {
                route: Some(_),
                key: Some(_),
                object: Some(_),
            } => {
                Self::prepare_ets_insert(holder)?;
                Ok(if holder.counter.is_some() {
                    ResidentEtsAction::CommitCounter
                } else {
                    ResidentEtsAction::CommitInsert
                })
            }
            ResidentEtsStage::Delete {
                route:
                    Some(
                        ResidentEtsDeleteRoute::HashPrepared { .. }
                        | ResidentEtsDeleteRoute::OrderedPrepared { .. },
                    ),
            } => Ok(if operation == ResidentEtsOperation::Take {
                ResidentEtsAction::CommitTake
            } else {
                ResidentEtsAction::CommitDelete
            }),
            ResidentEtsStage::Delete { route: Some(_) } => {
                Self::prepare_ets_delete(holder)?;
                Ok(if operation == ResidentEtsOperation::Take {
                    ResidentEtsAction::CommitTake
                } else {
                    ResidentEtsAction::CommitDelete
                })
            }
            ResidentEtsStage::ResultImport { .. } => Ok(ResidentEtsAction::ImportResult),
            ResidentEtsStage::TakeResultImport { .. } => Ok(ResidentEtsAction::ImportResult),
            ResidentEtsStage::Ready => Ok(ResidentEtsAction::Ready),
            ResidentEtsStage::Badarg => Ok(ResidentEtsAction::Badarg),
            ResidentEtsStage::SystemLimit => Ok(ResidentEtsAction::SystemLimit),
            ResidentEtsStage::MatchResultPlan { .. } => {
                Ok(ResidentEtsAction::AdvanceMatchResultPlan)
            }
            ResidentEtsStage::FoldCallback { .. } if holder.match_binding_next.is_some() => {
                Ok(ResidentEtsAction::ExtractMatchBinding)
            }
            ResidentEtsStage::FoldCallback { .. }
                if matches!(
                    operation,
                    ResidentEtsOperation::MatchObject | ResidentEtsOperation::Match
                ) =>
            {
                Ok(ResidentEtsAction::AdvanceMatchCandidate)
            }
            ResidentEtsStage::ResolveTable
            | ResidentEtsStage::PageRefreshTable
            | ResidentEtsStage::RawEnd
            | ResidentEtsStage::FoldCallback { .. }
            | ResidentEtsStage::RunCallback
            | ResidentEtsStage::Hash { .. }
            | ResidentEtsStage::HashCandidates { .. }
            | ResidentEtsStage::OrderedCandidates { .. }
            | ResidentEtsStage::SelectedHash { .. }
            | ResidentEtsStage::SelectedOrdered { .. }
            | ResidentEtsStage::Missing { .. }
            | ResidentEtsStage::MissingHashInsert { .. }
            | ResidentEtsStage::MissingOrderedInsert { .. }
            | ResidentEtsStage::BagCandidates { .. }
            | ResidentEtsStage::InsertSources { .. }
            | ResidentEtsStage::Delete { .. } => Err(ResidentEtsFailure::StaleRequest),
        }
    }

    /// Freeze the table version traversed by one selected fold.
    #[doc(hidden)]
    pub fn begin_ets_fold(
        &mut self,
        request: &ResidentEtsRequest,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        let cursor = match &*holder.stage {
            ResidentEtsStage::FoldStart { table } => {
                let reverse = holder.pagination.as_ref().map_or_else(
                    || {
                        matches!(
                            request.operation,
                            ResidentEtsOperation::FoldRight | ResidentEtsOperation::SelectReverse
                        )
                    },
                    |page| page.reverse == page.chunked,
                );
                if let Some(ordered) = table.ordered() {
                    let snapshot = ordered.snapshot();
                    let remaining = snapshot.object_count();
                    ResidentEtsFoldCursor {
                        source: ResidentEtsFoldSource::Ordered(
                            snapshot
                                .begin_navigation_objects(reverse)
                                .map_err(|rejection| {
                                    if rejection
                                        == dreamvm_ets::ResidentEtsOrderedRejection::Allocation
                                    {
                                        ResidentEtsFailure::Allocation
                                    } else {
                                        ResidentEtsFailure::Table
                                    }
                                })?,
                        ),
                        remaining,
                    }
                } else {
                    let snapshot = table.hash().ok_or(ResidentEtsFailure::Table)?.snapshot();
                    if let Some(page) = holder.pagination.as_ref() {
                        ResidentEtsFoldCursor {
                            source: ResidentEtsFoldSource::HashSlots(
                                snapshot.begin_slots(page.slot).map_err(|rejection| {
                                    if rejection
                                        == dreamvm_term::ResidentEtsSetStoreRejection::Allocation
                                    {
                                        ResidentEtsFailure::Allocation
                                    } else {
                                        ResidentEtsFailure::Badarg
                                    }
                                })?,
                            ),
                            remaining: usize::MAX,
                        }
                    } else {
                        let remaining = snapshot.object_count();
                        ResidentEtsFoldCursor {
                            source: ResidentEtsFoldSource::Hash(
                                snapshot
                                    .begin_objects(
                                        request.operation == ResidentEtsOperation::FoldRight,
                                    )
                                    .map_err(|rejection| {
                                        if rejection
                                        == dreamvm_term::ResidentEtsSetStoreRejection::Allocation
                                    {
                                        ResidentEtsFailure::Allocation
                                    } else {
                                        ResidentEtsFailure::Table
                                    }
                                    })?,
                            ),
                            remaining,
                        }
                    }
                }
            }
            _ => return Err(ResidentEtsFailure::StaleRequest),
        };
        if matches!(
            holder.operation,
            ResidentEtsOperation::MatchObject
                | ResidentEtsOperation::Match
                | ResidentEtsOperation::Select
                | ResidentEtsOperation::SelectReverse
        ) && holder.match_program.is_none()
        {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        *holder.stage = ResidentEtsStage::FoldCursor { cursor };
        Ok(())
    }

    /// Retain the complete source graph across bounded ETS detach steps.
    #[doc(hidden)]
    pub fn ets_source_detach_installed(
        &self,
        request: &ResidentEtsRequest,
        source: ResidentEtsDetachSource,
    ) -> Result<bool, ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        match self
            .resident_ets
            .as_ref()
            .expect("validated holder")
            .source_detach
            .as_deref()
        {
            Some((retained, _)) if *retained != source => Err(ResidentEtsFailure::StaleRequest),
            retained => Ok(retained.is_some()),
        }
    }

    #[doc(hidden)]
    pub fn start_ets_source_detach(
        &mut self,
        request: &ResidentEtsRequest,
        source: ResidentEtsDetachSource,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Result<(), dreamvm_gc::ProcessOwnedTermCohortDetachFailure>, ResidentEtsFailure>
    {
        if self.ets_source_detach_installed(request, source)? {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        let word = match source {
            ResidentEtsDetachSource::MatchPattern => self.ets_match_pattern_source_word(request)?,
            ResidentEtsDetachSource::RunCandidate => {
                let holder = self.resident_ets.as_ref().expect("validated holder");
                if !matches!(*holder.stage, ResidentEtsStage::RunCandidateDetach) {
                    return Err(ResidentEtsFailure::StaleRequest);
                }
                holder
                    .candidate_root
                    .ok_or(ResidentEtsFailure::StaleRequest)?
            }
            ResidentEtsDetachSource::HeirData => self.ets_heir_data_source(request)?,
            ResidentEtsDetachSource::InsertKey => self.ets_insert_source_word(request, true)?,
            ResidentEtsDetachSource::InsertObject => self.ets_insert_source_word(request, false)?,
            ResidentEtsDetachSource::DeleteObject => {
                if !matches!(
                    self.resident_ets.as_ref().map(|holder| &*holder.stage),
                    Some(ResidentEtsStage::DeleteObjectDetach { .. })
                ) {
                    return Err(ResidentEtsFailure::StaleRequest);
                }
                self.x_regs[1]
            }
        };
        let detach_spare = ReservedRetirementBox::try_reserve()?;
        let detach = match heap_scope.start_owned_term_cohort_detach(lease, vec![word]) {
            Ok(detach) => detach,
            Err(failure) => return Ok(Err(failure)),
        };
        self.resident_ets
            .as_mut()
            .expect("validated holder")
            .source_detach = Some(ResidentEtsSourceDetachBox(
            detach_spare.fill((source, detach)),
        ));
        Ok(Ok(()))
    }

    #[doc(hidden)]
    pub fn with_ets_source_detach_mut<R>(
        &mut self,
        request: &ResidentEtsRequest,
        use_detach: impl FnOnce(&mut dreamvm_gc::ProcessOwnedTermCohortDetachSession) -> R,
    ) -> Result<R, ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let (_, detach) = self
            .resident_ets
            .as_mut()
            .expect("validated holder")
            .source_detach
            .as_deref_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        Ok(use_detach(detach))
    }

    #[doc(hidden)]
    pub fn take_ets_source_detach(
        &mut self,
        request: &ResidentEtsRequest,
    ) -> Result<dreamvm_gc::ProcessOwnedTermCohortDetachSession, ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        Ok(self
            .resident_ets
            .as_mut()
            .expect("validated holder")
            .source_detach
            .take()
            .ok_or(ResidentEtsFailure::StaleRequest)?
            .into_inner()
            .1)
    }

    #[doc(hidden)]
    pub fn finish_ets_source_detach(
        &mut self,
        request: &ResidentEtsRequest,
        source: ResidentEtsDetachSource,
        cohort: dreamvm_term::OwnedTermCohort,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        if cohort.len() != 1 {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        let owned = cohort.into_terms().next().expect("single source cohort");
        let result = match source {
            ResidentEtsDetachSource::MatchPattern => {
                self.install_ets_match_pattern_source(request, owned)
            }
            ResidentEtsDetachSource::RunCandidate => {
                let holder = self.resident_ets.as_mut().expect("validated holder");
                match (source, &*holder.stage) {
                    (
                        ResidentEtsDetachSource::RunCandidate,
                        ResidentEtsStage::RunCandidateDetach,
                    ) => {
                        holder.match_candidate = Some(owned);
                        *holder.stage = ResidentEtsStage::RunCallback;
                    }
                    _ => return Err(ResidentEtsFailure::StaleRequest),
                }
                Ok(())
            }
            ResidentEtsDetachSource::HeirData => self.finish_ets_heir_data_detach(request, owned),
            ResidentEtsDetachSource::InsertKey => {
                self.install_ets_insert_source(request, true, owned)
            }
            ResidentEtsDetachSource::InsertObject => {
                self.install_ets_insert_source(request, false, owned)
            }
            ResidentEtsDetachSource::DeleteObject => {
                self.install_ets_delete_object_source(request, owned)
            }
        };
        result.map_err(|(failure, owned)| {
            drop(owned);
            failure
        })
    }

    /// Return the still-inventoried pattern before its table-independent
    /// bounded compilation starts.
    #[doc(hidden)]
    pub fn ets_match_pattern_source_word(
        &self,
        request: &ResidentEtsRequest,
    ) -> Result<ProcessWord, ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_ref().expect("validated holder");
        if !matches!(&*holder.stage, ResidentEtsStage::MatchPatternDetach { .. }) {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        holder.key_root.ok_or(ResidentEtsFailure::StaleRequest)
    }

    /// Retain a detached copy of the source while the process root continues
    /// to represent the original pattern for exact semantic comparisons.
    #[doc(hidden)]
    pub fn install_ets_match_pattern_source(
        &mut self,
        request: &ResidentEtsRequest,
        source: dreamvm_term::OwnedTerm,
    ) -> Result<(), (ResidentEtsFailure, dreamvm_term::OwnedTerm)> {
        if let Err(failure) = self.validate_ets_request(request) {
            return Err((failure, source));
        }
        let holder = self.resident_ets.as_mut().expect("validated holder");
        if !matches!(*holder.stage, ResidentEtsStage::MatchPatternDetach { .. }) {
            return Err((ResidentEtsFailure::StaleRequest, source));
        }
        if holder.pagination.as_ref().is_some_and(|page| page.resumed) {
            let hash = holder.pagination.as_ref().expect("resume descriptor").hash;
            // Keep the exact continuation graph roles. These are immutable
            // aliases, not a second traversal or continuation authority.
            let paths = match (|| {
                let mut paths = Vec::new();
                let count = if hash { 1 } else { 3 };
                paths
                    .try_reserve_exact(count)
                    .map_err(|_| ResidentEtsFailure::Allocation)?;
                if paths.capacity() != count {
                    return Err(ResidentEtsFailure::Allocation);
                }
                for &index in if hash { &[4][..] } else { &[1, 2, 5][..] } {
                    paths.push(
                        dreamvm_term::OwnedTermRolePath::root()
                            .tuple_field(index)
                            .map_err(|_| ResidentEtsFailure::Allocation)?,
                    );
                }
                Ok(paths.into_boxed_slice())
            })() {
                Ok(paths) => paths,
                Err(failure) => return Err((failure, source)),
            };
            let selection = match source.clone().select_same_backing_roles(paths) {
                Ok(selection) => selection,
                Err(failure) => {
                    return Err((
                        if failure.rejection
                            == dreamvm_term::OwnedTermRoleSelectionRejection::Storage
                        {
                            ResidentEtsFailure::Allocation
                        } else {
                            ResidentEtsFailure::Projection
                        },
                        source,
                    ));
                }
            };
            let mut roles = selection.into_roles();
            let overflow = roles.pop().expect("continuation accumulator role");
            if hash {
                let page = holder.pagination.as_mut().expect("hash continuation");
                page.overflow = Some(overflow);
                page.seek_complete = true;
                let table = Arc::clone(&page.table);
                holder.key_root = None;
                *holder.stage = ResidentEtsStage::FoldStart { table };
                return Ok(());
            }
            let end_condition = roles.pop().expect("continuation end role");
            let key = roles.pop().expect("continuation anchor role");
            let page = holder.pagination.as_mut().expect("validated continuation");
            page.resume_key = Some(key);
            page.end_condition = Some(end_condition);
            page.overflow = Some(overflow);
            let table = Arc::clone(&page.table);
            *holder.stage = ResidentEtsStage::PageResumeProject { table };
            return Ok(());
        }
        if holder
            .pagination
            .as_ref()
            .is_some_and(|page| !page.pattern_synthesized)
            && holder
                .pagination_request
                .is_some_and(|request| request.pattern != ResidentEtsPagePattern::Select)
        {
            let pattern_kind = holder.pagination_request.expect("page request").pattern;
            let plan = match PreparedTermBuildPlan::build(1, |builder, roots| {
                let pattern = builder.existing(roots.get(0).expect("one exact pattern root"))?;
                let guards = builder.nil()?;
                let expression = builder.atom(Atom::known(
                    if pattern_kind == ResidentEtsPagePattern::Match {
                        "$$"
                    } else {
                        "$_"
                    },
                ))?;
                let body = builder.cons(expression, guards)?;
                let clause = builder.tuple(&[pattern, guards, body])?;
                let source = builder.cons(clause, guards)?;
                builder.select_result(source)
            }) {
                Ok(plan) => plan,
                Err(_) => return Err((ResidentEtsFailure::Allocation, source)),
            };
            let mut owned = Vec::new();
            if owned.try_reserve_exact(1).is_err() {
                return Err((ResidentEtsFailure::Allocation, source));
            }
            owned.push(source);
            let table = Arc::clone(&holder.pagination.as_ref().expect("page table").table);
            *holder.stage = ResidentEtsStage::CandidateImport {
                continuation: Some(ResidentEtsCandidateContinuation::PagePattern { table }),
                owned: Some(owned),
                plan: Some(plan),
            };
            return Ok(());
        }
        let Ok(compile_spare) =
            ReservedRetirementBox::<SelectedTraceMatchCompileWorkspace>::try_reserve()
        else {
            return Err((ResidentEtsFailure::Allocation, source));
        };
        let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
        let ResidentEtsStage::MatchPatternDetach { table } = old else {
            *holder.stage = old;
            return Err((ResidentEtsFailure::StaleRequest, source));
        };
        holder.match_compile = Some(SelectedTraceMatchCompileWorkspaceBox(compile_spare.fill(
            if matches!(
                holder.operation,
                ResidentEtsOperation::Select
                    | ResidentEtsOperation::SelectReverse
                    | ResidentEtsOperation::SelectDelete
                    | ResidentEtsOperation::SelectReplace
                    | ResidentEtsOperation::SelectCount
                    | ResidentEtsOperation::CompileMatchSpec
            ) {
                if matches!(
                    holder.operation,
                    ResidentEtsOperation::SelectDelete | ResidentEtsOperation::SelectReplace
                ) {
                    holder.select_delete_table =
                        Some(Arc::clone(table.as_ref().expect("table deletion source")));
                }
                if holder.operation == ResidentEtsOperation::SelectReplace {
                    SelectedTraceMatchCompileWorkspace::new_ets_replace_match_spec(
                        source,
                        table.as_ref().expect("replacement table").keypos(),
                    )
                } else if holder.pagination.as_ref().is_some_and(|page| !page.hash) {
                    SelectedTraceMatchCompileWorkspace::new_ets_ordered_match_spec(source)
                } else {
                    SelectedTraceMatchCompileWorkspace::new_ets_match_spec(source)
                }
            } else {
                SelectedTraceMatchCompileWorkspace::new_ets_pattern(source)
            },
        )));
        *holder.stage = ResidentEtsStage::MatchPatternCompile { table };
        Ok(())
    }

    /// Borrow the original continuation operand only for its exact projection action.
    #[doc(hidden)]
    pub fn ets_page_resume_source(
        &self,
        request: &ResidentEtsRequest,
    ) -> Result<ProcessWord, ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        if !self.resident_ets.as_ref().is_some_and(|holder| {
            matches!(*holder.stage, ResidentEtsStage::PageResumeProject { .. })
                && holder.pagination.as_ref().is_some_and(|page| page.resumed)
        }) {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        Ok(self.x_regs[0])
    }

    /// Restore only the current request's anchor projection, before fresh scanning.
    #[doc(hidden)]
    pub fn finish_ets_page_resume_projection(
        &mut self,
        request: &ResidentEtsRequest,
        anchor: ProcessWord,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_mut().expect("validated page holder");
        let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
        let ResidentEtsStage::PageResumeProject { table } = old else {
            *holder.stage = old;
            return Err(ResidentEtsFailure::StaleRequest);
        };
        holder.key_root = Some(anchor);
        *holder.stage = ResidentEtsStage::FoldStart { table };
        Ok(())
    }

    /// Identify the two existing ETS slots used by a fixed cons build.
    /// The ordinals follow the canonical ResidentEts root visitor.
    #[doc(hidden)]
    pub fn ets_compiled_run_cons_root_ordinals(
        &self,
        request: &ResidentEtsRequest,
    ) -> Result<[usize; 2], ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_ref().expect("validated holder");
        if !matches!(*holder.stage, ResidentEtsStage::RunAttachBuild)
            || holder.source_detach.is_some()
            || holder.insert_batch.is_some()
            || holder.key_root.is_none()
            || holder.candidate_root.is_none()
            || holder.result_root.is_none()
            || holder.fold_acc_root.is_none()
            || holder.default_root.is_some()
            || holder.heir_data_root.is_some()
            || holder.fold_fun_root.is_some()
        {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        Ok([1, 3])
    }

    /// Prepare a constant-size cons from the imported head and original tail.
    #[doc(hidden)]
    pub fn ets_compiled_run_cons_plan(
        &self,
        request: &ResidentEtsRequest,
    ) -> Result<PreparedTermBuildPlan, ResidentEtsFailure> {
        self.ets_compiled_run_cons_root_ordinals(request)?;
        let mut session = dreamvm_term::SelectedTermBuildSession::with_source_root_count(2);
        let result = (|| {
            session.apply_existing_source_root(0)?;
            session.apply_existing_source_root(1)?;
            session.apply_bounded(dreamvm_term::SelectedTermBuildStep::List(1), 1)?;
            session.finish()
        })();
        result.map_err(|failure| match failure {
            RegionSetTermBuildRejection::Allocation => ResidentEtsFailure::Allocation,
            _ => ResidentEtsFailure::Projection,
        })
    }

    /// Commit the fixed cons only after its complete-root build succeeds.
    #[doc(hidden)]
    pub fn finish_ets_compiled_run_cons(
        &mut self,
        request: &ResidentEtsRequest,
        result: ProcessWord,
    ) -> Result<(), ResidentEtsFailure> {
        self.ets_compiled_run_cons_root_ordinals(request)?;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        holder.fold_acc_root = Some(result);
        holder.candidate_root = None;
        *holder.stage = ResidentEtsStage::RunAttachNext;
        self.fcalls = self.fcalls.saturating_sub(1);
        Ok(())
    }

    /// Select the exact rooted run source before its bounded detach.
    #[doc(hidden)]
    pub fn ets_compiled_run_detach_source(
        &self,
        request: &ResidentEtsRequest,
    ) -> Result<ResidentEtsDetachSource, ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        match *self.resident_ets.as_ref().expect("validated holder").stage {
            ResidentEtsStage::RunCandidateDetach => Ok(ResidentEtsDetachSource::RunCandidate),
            _ => Err(ResidentEtsFailure::StaleRequest),
        }
    }

    /// Lend the inventoried input cursor for one owner-qualified list step.
    #[doc(hidden)]
    pub fn ets_compiled_run_cursor(
        &self,
        request: &ResidentEtsRequest,
    ) -> Result<ProcessWord, ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_ref().expect("validated holder");
        match *holder.stage {
            ResidentEtsStage::RunNext => holder.key_root.ok_or(ResidentEtsFailure::StaleRequest),
            ResidentEtsStage::RunAttachNext => {
                holder.result_root.ok_or(ResidentEtsFailure::StaleRequest)
            }
            _ => Err(ResidentEtsFailure::StaleRequest),
        }
    }

    /// Retain a projected head and tail only after their exact owner loan
    /// succeeds. Nil advances the retained result stage.
    #[doc(hidden)]
    pub fn finish_ets_compiled_run_cell(
        &mut self,
        request: &ResidentEtsRequest,
        cell: dreamvm_term::RegionSetResidentListCell,
        tail: ProcessWord,
        head: ProcessWord,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        if matches!(*holder.stage, ResidentEtsStage::RunAttachNext) {
            match cell {
                dreamvm_term::RegionSetResidentListCell::Cons => {
                    holder.result_root = Some(tail);
                    holder.candidate_root = Some(head);
                    *holder.stage = ResidentEtsStage::RunAttachBuild;
                }
                dreamvm_term::RegionSetResidentListCell::Nil => {
                    let result = holder
                        .fold_acc_root
                        .ok_or(ResidentEtsFailure::StaleRequest)?;
                    self.finish_ets_result_validated(result);
                }
                dreamvm_term::RegionSetResidentListCell::Improper => {
                    return Err(ResidentEtsFailure::Projection);
                }
            }
            self.fcalls = self.fcalls.saturating_sub(1);
            return Ok(());
        }
        if !matches!(*holder.stage, ResidentEtsStage::RunNext) {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        match cell {
            dreamvm_term::RegionSetResidentListCell::Cons => {
                holder.key_root = Some(tail);
                holder.candidate_root = Some(head);
                *holder.stage = ResidentEtsStage::RunCandidateDetach;
            }
            dreamvm_term::RegionSetResidentListCell::Nil => {
                if holder.match_results.is_empty() {
                    let result = holder
                        .fold_acc_root
                        .ok_or(ResidentEtsFailure::StaleRequest)?;
                    self.finish_ets_result_validated(result);
                } else {
                    *holder.stage = ResidentEtsStage::MatchResultPlan {
                        session: dreamvm_term::SelectedTermBuildSession::with_source_root_count(
                            holder.match_results.len(),
                        ),
                        next: 0,
                    };
                }
            }
            dreamvm_term::RegionSetResidentListCell::Improper => {
                *holder.stage = ResidentEtsStage::Badarg
            }
        }
        self.fcalls = self.fcalls.saturating_sub(1);
        Ok(())
    }

    /// Prepare one completed table program for the existing complete-root
    /// result import. The prepared program/reference plan survives result-import retries.
    #[doc(hidden)]
    pub fn prepare_ets_compiled_match_spec_result(
        &mut self,
        request: &ResidentEtsRequest,
        vm: dreamvm_term::VmIdentityDomain,
        identity: dreamvm_term::Ref,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        let page_result = matches!(*holder.stage, ResidentEtsStage::PageResult { .. });
        if !(page_result
            || (holder.operation == ResidentEtsOperation::CompileMatchSpec
                && matches!(*holder.stage, ResidentEtsStage::CompiledMatchSpecResult)))
            || identity.local_parts(&vm).is_none()
        {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        let program = holder
            .match_program
            .as_ref()
            .ok_or(ResidentEtsFailure::StaleRequest)?
            .clone();
        let payload = dreamvm_ets::SelectedEtsCompiledMatchSpec::prepare_payload(
            Arc::clone(&holder.registry),
            identity.clone(),
            program,
        )
        .map_err(|_| ResidentEtsFailure::Allocation)?
        .ok_or(ResidentEtsFailure::Projection)?;
        if page_result {
            let page = holder
                .pagination
                .as_mut()
                .ok_or(ResidentEtsFailure::StaleRequest)?;
            if page.exhausted || page.program_reference.is_some() {
                return Err(ResidentEtsFailure::StaleRequest);
            }
            page.program_reference = Some((identity, payload));
            return Ok(());
        }
        let plan = PreparedTermBuildPlan::build(0, move |builder, roots| {
            if !roots.is_empty() {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            let value = builder.magic_reference(identity, payload)?;
            builder.select_result(value)
        })
        .map_err(|_| ResidentEtsFailure::Allocation)?;
        *holder.stage = ResidentEtsStage::ResultImport {
            owned: Some(Vec::new()),
            plan: Some(plan),
        };
        Ok(())
    }

    /// Withdraw a normalization plan from the exact retained ETS compiler.
    #[doc(hidden)]
    pub fn take_ets_match_source_build(
        &mut self,
        request: &ResidentEtsRequest,
    ) -> Result<Option<PreparedTermBuildPlan>, ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        if !matches!(*holder.stage, ResidentEtsStage::MatchPatternCompile { .. }) {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        Ok(holder
            .match_compile
            .as_mut()
            .and_then(|workspace| workspace.take_source_build()))
    }

    /// Restore a refused build to its original ETS compiler.
    #[doc(hidden)]
    pub fn restore_ets_match_source_build(
        &mut self,
        request: &ResidentEtsRequest,
        plan: PreparedTermBuildPlan,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        self.resident_ets
            .as_mut()
            .and_then(|holder| holder.match_compile.as_mut())
            .ok_or(ResidentEtsFailure::StaleRequest)?
            .restore_source_build(plan)
            .map_err(|_| ResidentEtsFailure::Projection)
    }

    /// Install the canonical execution source without replacing its compiler.
    #[doc(hidden)]
    pub fn finish_ets_match_source_build(
        &mut self,
        request: &ResidentEtsRequest,
        source: OwnedTerm,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        self.resident_ets
            .as_mut()
            .and_then(|holder| holder.match_compile.as_mut())
            .ok_or(ResidentEtsFailure::StaleRequest)?
            .finish_source_build(source)
            .map_err(|_| ResidentEtsFailure::Projection)
    }

    /// Charge bounded pattern validation before taking a table snapshot.
    #[doc(hidden)]
    pub fn advance_ets_match_pattern_compile(
        &mut self,
        request: &ResidentEtsRequest,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        if self.fcalls <= 0 {
            return Ok(());
        }
        let holder = self.resident_ets.as_mut().expect("validated holder");
        if !matches!(&*holder.stage, ResidentEtsStage::MatchPatternCompile { .. }) {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        if holder
            .pagination
            .as_ref()
            .is_some_and(|page| page.ordered_bounds.is_some())
        {
            return self.advance_ets_ordered_bounds();
        }
        let workspace = holder
            .match_compile
            .as_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        let budget = usize::try_from(self.fcalls).unwrap_or(usize::MAX).min(64);
        let progress = workspace.resume(budget);
        let charged = match &progress {
            Ok(dreamvm_ets::SelectedTraceMatchCompileProgress::Pending { work_charged })
            | Ok(dreamvm_ets::SelectedTraceMatchCompileProgress::NeedCapacity {
                work_charged,
                ..
            })
            | Ok(dreamvm_ets::SelectedTraceMatchCompileProgress::NeedSourceBuild {
                work_charged,
            })
            | Ok(dreamvm_ets::SelectedTraceMatchCompileProgress::Ready { work_charged, .. }) => {
                *work_charged
            }
            Err(failure) => failure.work_charged,
        };
        self.fcalls = self
            .fcalls
            .saturating_sub(i32::try_from(charged).unwrap_or(i32::MAX));
        match progress {
            Ok(
                dreamvm_ets::SelectedTraceMatchCompileProgress::Pending { .. }
                | dreamvm_ets::SelectedTraceMatchCompileProgress::NeedSourceBuild { .. },
            ) => Ok(()),
            Ok(dreamvm_ets::SelectedTraceMatchCompileProgress::NeedCapacity {
                required, ..
            }) => workspace
                .reserve_capacity(required)
                .map_err(|rejection| match rejection {
                    dreamvm_ets::SelectedTraceMatchCompileRejection::Storage => {
                        ResidentEtsFailure::Allocation
                    }
                    _ => ResidentEtsFailure::Projection,
                }),
            Ok(dreamvm_ets::SelectedTraceMatchCompileProgress::Ready { program, .. }) => {
                let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
                let ResidentEtsStage::MatchPatternCompile { table } = old else {
                    return Err(ResidentEtsFailure::StaleRequest);
                };
                holder.match_compile = None;
                if let Some(page) = holder.pagination.as_mut()
                    && !page.hash
                    && !page.resumed
                {
                    page.ordered_bounds =
                        Some(selected_ets_page_bounds::OrderedBounds::new(&program));
                    holder.match_program = Some(program);
                    *holder.stage = ResidentEtsStage::MatchPatternCompile { table };
                    return Ok(());
                }
                holder.match_program = Some(program);
                *holder.stage = match table {
                    Some(table) => ResidentEtsStage::FoldStart { table },
                    None => ResidentEtsStage::CompiledMatchSpecResult,
                };
                Ok(())
            }
            Err(failure) => {
                *holder.stage = match failure.rejection {
                    dreamvm_ets::SelectedTraceMatchCompileRejection::Invalid(_) => {
                        ResidentEtsStage::Badarg
                    }
                    dreamvm_ets::SelectedTraceMatchCompileRejection::SystemLimit => {
                        ResidentEtsStage::SystemLimit
                    }
                    dreamvm_ets::SelectedTraceMatchCompileRejection::Storage => {
                        ResidentEtsStage::SystemLimit
                    }
                    _ => return Err(ResidentEtsFailure::Projection),
                };
                holder.match_compile = None;
                Ok(())
            }
        }
    }

    pub(crate) fn select_ets_raw_lookup(
        &mut self,
        request: &ResidentEtsRequest,
        owner: &ExecutionModuleDispatchBorrow,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request_geometry(request, request.owner.same_dispatch_owner(owner))?;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        let ResidentEtsStage::RawKeys { cursor, .. } = &*holder.stage else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        let (key, objects) = cursor.selected_lookup().map_err(|reason| match reason {
            ResidentEtsRawKeyRejection::Allocation => ResidentEtsFailure::Allocation,
            ResidentEtsRawKeyRejection::Projection => ResidentEtsFailure::Projection,
        })?;
        let capacity = objects
            .len()
            .checked_add(1)
            .ok_or(ResidentEtsFailure::Allocation)?;
        let mut owned = Vec::new();
        owned
            .try_reserve_exact(capacity)
            .map_err(|_| ResidentEtsFailure::Allocation)?;
        owned.push(key);
        let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
        let ResidentEtsStage::RawKeys { cursor, .. } = old else {
            unreachable!("checked raw stage");
        };
        holder.candidate_root = None;
        *holder.stage = ResidentEtsStage::RawLookup {
            cursor,
            objects,
            owned,
        };
        Ok(())
    }

    fn advance_ets_raw_lookup(&mut self) -> Result<bool, ResidentEtsFailure> {
        if self.fcalls <= 0 {
            return Ok(false);
        }
        let holder = self.resident_ets.as_mut().expect("validated holder");
        let ResidentEtsStage::RawLookup { objects, owned, .. } = &mut *holder.stage else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        if owned.len() <= objects.len() {
            if owned.len() >= owned.capacity() {
                return Err(ResidentEtsFailure::Allocation);
            }
            let object = objects
                .next()
                .map_err(|reason| match reason {
                    ResidentEtsRawKeyRejection::Allocation => ResidentEtsFailure::Allocation,
                    ResidentEtsRawKeyRejection::Projection => ResidentEtsFailure::Projection,
                })?
                .ok_or(ResidentEtsFailure::Projection)?;
            owned.push(object);
            self.fcalls = self.fcalls.saturating_sub(1);
            return Ok(false);
        }
        self.fcalls = self.fcalls.saturating_sub(1);
        let root_count = owned.len();
        let plan = PreparedTermBuildPlan::build(root_count, move |builder, roots| {
            let key = builder.existing(
                roots
                    .get(0)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let mut list = builder.nil()?;
            for ordinal in (1..root_count).rev() {
                let object = builder.existing(
                    roots
                        .get(ordinal)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                list = builder.cons(object, list)?;
            }
            let result = builder.tuple(&[key, list])?;
            builder.select_result(result)
        })
        .map_err(|_| ResidentEtsFailure::Allocation)?;
        let owned = core::mem::take(owned);
        self.withdraw_ets_stage_source();
        *self.resident_ets.as_mut().expect("admitted holder").stage =
            ResidentEtsStage::ResultImport {
                owned: Some(owned),
                plan: Some(plan),
            };
        Ok(true)
    }

    /// Advance one raw table key from a version-bound cursor. Both the
    /// candidate and final result enter the process only through the
    /// recoverable ETS import action.
    #[doc(hidden)]
    pub fn advance_ets_raw_keys(
        &mut self,
        request: &ResidentEtsRequest,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        if let ResidentEtsStage::RawStart { table } = &*holder.stage {
            let reverse = matches!(
                holder.operation,
                ResidentEtsOperation::RawLast
                    | ResidentEtsOperation::RawPrevious
                    | ResidentEtsOperation::PreviousLookup
                    | ResidentEtsOperation::LastLookup
            );
            let cursor = if matches!(
                holder.operation,
                ResidentEtsOperation::RawNext
                    | ResidentEtsOperation::RawPrevious
                    | ResidentEtsOperation::NextLookup
                    | ResidentEtsOperation::PreviousLookup
            ) {
                table.begin_raw_neighbor(reverse)
            } else {
                table.begin_raw_keys(reverse)
            }
            .map_err(|rejection| match rejection {
                ResidentEtsRawKeyRejection::Allocation => ResidentEtsFailure::Allocation,
                ResidentEtsRawKeyRejection::Projection => ResidentEtsFailure::Projection,
            })?;
            let ordered = table.ordered().is_some();
            *holder.stage = ResidentEtsStage::RawKeys {
                cursor,
                ordered,
                seen_anchor: false,
                candidate_live: true,
            };
            return Ok(());
        }
        // Import restores RawKeys with its inventoried candidate. A yielded
        // semantic comparison returns through this scheduler action too;
        // resume that exact pair before advancing the immutable cursor again.
        if matches!(&*holder.stage, ResidentEtsStage::RawKeys { .. })
            && holder.candidate_root.is_some()
        {
            return Ok(());
        }
        if self.fcalls <= 0 {
            return Ok(());
        }
        let plan = Self::ets_existing_plan()?;
        let point_slot = ReservedRetirementBox::try_reserve()?;
        let counter_source_slot = ReservedRetirementBox::try_reserve()?;
        let mut owned = Vec::new();
        owned
            .try_reserve_exact(1)
            .map_err(|_| ResidentEtsFailure::Allocation)?;
        if holder.candidate_root.is_some() {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        let key = match &mut *holder.stage {
            ResidentEtsStage::RawKeys { cursor, .. } => {
                cursor
                    .next_with_liveness()
                    .map_err(|rejection| match rejection {
                        ResidentEtsRawKeyRejection::Allocation => ResidentEtsFailure::Allocation,
                        ResidentEtsRawKeyRejection::Projection => ResidentEtsFailure::Projection,
                    })?
            }
            _ => return Err(ResidentEtsFailure::StaleRequest),
        };
        self.fcalls = self.fcalls.saturating_sub(1);
        let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
        let ResidentEtsStage::RawKeys {
            cursor,
            ordered,
            seen_anchor,
            ..
        } = old
        else {
            unreachable!("the raw key stage was checked")
        };
        let mut retired_cursor = None;
        match key {
            Some((key, live)) => {
                if !live
                    && matches!(
                        holder.operation,
                        ResidentEtsOperation::RawFirst
                            | ResidentEtsOperation::RawLast
                            | ResidentEtsOperation::FirstLookup
                            | ResidentEtsOperation::LastLookup
                    )
                {
                    *holder.stage = ResidentEtsStage::RawKeys {
                        cursor,
                        ordered,
                        seen_anchor,
                        candidate_live: false,
                    };
                    assert!(self.pending_ets_clear_retirement.is_none());
                    let mut state = ResidentEtsClearRetirementState::empty();
                    state.point = Some(point_slot.fill(ResidentEtsPointRetirement {
                        table: None,
                        route: None,
                        key: Some(key),
                        object: None,
                    }));
                    self.pending_ets_clear_retirement = Some(
                        ResidentEtsClearRetirementOwner::fill(&mut holder.retirement_token, state),
                    );
                    return Ok(());
                }
                owned.push(key);
                *holder.stage = if matches!(
                    holder.operation,
                    ResidentEtsOperation::RawFirst | ResidentEtsOperation::RawLast
                ) {
                    retired_cursor = Some(ResidentEtsStage::RawKeys {
                        cursor,
                        ordered,
                        seen_anchor,
                        candidate_live: live,
                    });
                    ResidentEtsStage::ResultImport {
                        owned: Some(owned),
                        plan: Some(plan),
                    }
                } else {
                    ResidentEtsStage::CandidateImport {
                        continuation: Some(ResidentEtsCandidateContinuation::RawKeys {
                            cursor,
                            ordered,
                            seen_anchor,
                            candidate_live: live,
                        }),
                        owned: Some(owned),
                        plan: Some(plan),
                    }
                };
            }
            None => {
                retired_cursor = Some(ResidentEtsStage::RawKeys {
                    cursor,
                    ordered,
                    seen_anchor,
                    candidate_live: false,
                });
                *holder.stage = if matches!(
                    holder.operation,
                    ResidentEtsOperation::RawNext
                        | ResidentEtsOperation::RawPrevious
                        | ResidentEtsOperation::NextLookup
                        | ResidentEtsOperation::PreviousLookup
                ) && !ordered
                    && !seen_anchor
                {
                    ResidentEtsStage::Badarg
                } else {
                    ResidentEtsStage::RawEnd
                };
            }
        }
        if let Some(stage) = retired_cursor {
            // A deleted table can leave this cursor as the final version owner.
            // Retire its immutable graph through the same postlease carrier.
            assert!(self.pending_ets_clear_retirement.is_none());
            let mut state = ResidentEtsClearRetirementState::empty();
            state.counter_source = Some(counter_source_slot.fill(
                ResidentEtsCounterSourceRetirement {
                    match_compile: None,
                    match_program: None,
                    match_candidate: None,
                    match_retirement: None,
                    element_plan: None,
                    stage: Some(stage),
                    input: None,
                    recipe: None,
                    plan: None,
                    prepared_plan: None,
                    decoded_values: None,
                    original_integers: None,
                },
            ));
            self.pending_ets_clear_retirement = Some(ResidentEtsClearRetirementOwner::fill(
                &mut holder.retirement_token,
                state,
            ));
        }
        Ok(())
    }

    pub(crate) fn skip_ets_raw_candidate(
        &mut self,
        request: &ResidentEtsRequest,
        owner: &ExecutionModuleDispatchBorrow,
        anchor_found: bool,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request_geometry(request, request.owner.same_dispatch_owner(owner))?;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        let ResidentEtsStage::RawKeys { seen_anchor, .. } = &mut *holder.stage else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        if holder.candidate_root.take().is_none() {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        *seen_anchor |= anchor_found;
        Ok(())
    }

    pub(crate) fn advance_ets_raw_neighbor(
        &mut self,
        request: &ResidentEtsRequest,
        owner: &ExecutionModuleDispatchBorrow,
        order: core::cmp::Ordering,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request_geometry(request, request.owner.same_dispatch_owner(owner))?;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        let ResidentEtsStage::RawKeys { cursor, .. } = &mut *holder.stage else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        if holder.candidate_root.is_none() {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        cursor.advance_ordered_neighbor(order);
        holder.candidate_root.take();
        Ok(())
    }

    fn prepare_ets_page_result(&mut self) -> Result<(), ResidentEtsFailure> {
        let holder = self
            .resident_ets
            .as_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        let ResidentEtsStage::FoldCursor { .. } = &*holder.stage else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        let page = holder
            .pagination
            .as_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        if page.hash && page.chunked {
            page.surplus =
                usize::try_from(page.overflow_count.saturating_sub(page.chunk_size).max(0))
                    .map_err(|_| ResidentEtsFailure::Badarg)?;
            if page.surplus > holder.match_results.len() {
                return Err(ResidentEtsFailure::Badarg);
            }
        }
        let exhausted = if page.hash {
            !page.chunked || (page.slot == 16 && page.surplus == 0)
        } else {
            // OTP's analyze_pattern exact-key branch cannot have another
            // matching ordered object, even when this page fills its limit.
            page.exhausted
                || page.single_bound_key
                || !page.chunked
                || page.overflow_count < page.chunk_size
                || !page.visited
        };
        let extras = if !page.chunked {
            1
        } else if exhausted || page.hash {
            0
        } else {
            1 + usize::from(page.end_condition.is_some())
        };
        holder
            .match_results
            .try_reserve(extras)
            .map_err(|_| ResidentEtsFailure::Allocation)?;
        page.result_count = holder.match_results.len();
        if !exhausted && !page.hash {
            let key = page
                .last_key
                .take()
                .ok_or(ResidentEtsFailure::StaleRequest)?;
            holder.match_results.push(key);
            if let Some(end) = page.end_condition.as_ref() {
                holder.match_results.push(end.clone());
            }
        } else if !page.chunked {
            holder.match_results.push(
                page.overflow
                    .as_ref()
                    .ok_or(ResidentEtsFailure::StaleRequest)?
                    .clone(),
            );
        }
        page.exhausted = exhausted;
        let roots = holder.match_results.len();
        let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
        let ResidentEtsStage::FoldCursor { cursor } = old else {
            unreachable!("validated page cursor")
        };
        *holder.stage = ResidentEtsStage::PageResult {
            cursor,
            session: dreamvm_term::SelectedTermBuildSession::with_source_root_count(roots),
            next: 0,
        };
        Ok(())
    }

    // Retain the exact current key before the evaluator can replace its row by
    // an arbitrary body value. A preceding key retires in the existing seat.
    pub(crate) fn prepare_ets_page_candidate(&mut self) -> Result<bool, ResidentEtsFailure> {
        let holder = self
            .resident_ets
            .as_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        let Some(page) = holder.pagination.as_mut() else {
            return Ok(false);
        };
        if page.hash {
            return Ok(false);
        }
        // Retire the original start role before importing the end into key_root.
        if holder.match_retirement.is_some() {
            return Ok(true);
        }
        if !page.resumed
            && !page.endpoint_root_ready
            && let Some(endpoint) = (if page.initial_seek {
                page.resume_key.as_ref()
            } else {
                page.end_condition.as_ref()
            })
        {
            let plan = Self::ets_existing_plan()?;
            let mut owned = Vec::new();
            owned
                .try_reserve_exact(1)
                .map_err(|_| ResidentEtsFailure::Allocation)?;
            owned.push(endpoint.clone());
            let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
            let ResidentEtsStage::FoldCallback { cursor } = old else {
                *holder.stage = old;
                return Err(ResidentEtsFailure::StaleRequest);
            };
            *holder.stage = ResidentEtsStage::CandidateImport {
                continuation: Some(ResidentEtsCandidateContinuation::PageEndpoint { cursor }),
                owned: Some(owned),
                plan: Some(plan),
            };
            return Ok(true);
        }
        if page.candidate_prepared {
            let endpoint = !page.resumed
                && (page.initial_seek || (page.end_condition.is_some() && !page.endpoint_checked));
            if page.seek_complete && !endpoint {
                return Ok(false);
            }
            if holder.match_retirement.is_some() {
                return Ok(true);
            }
            let plan = Self::ets_existing_plan()?;
            let mut owned = Vec::new();
            owned
                .try_reserve_exact(1)
                .map_err(|_| ResidentEtsFailure::Allocation)?;
            owned.push(
                page.last_key
                    .as_ref()
                    .ok_or(ResidentEtsFailure::StaleRequest)?
                    .clone(),
            );
            let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
            let ResidentEtsStage::FoldCallback { cursor } = old else {
                *holder.stage = old;
                return Err(ResidentEtsFailure::StaleRequest);
            };
            holder.candidate_root = None;
            if endpoint {
                page.endpoint_compare = Some(ResidentEtsEndpointCompare::default());
                holder.fold_fun_root = None;
                holder.fold_acc_root = None;
            }
            *holder.stage = ResidentEtsStage::CandidateImport {
                continuation: Some(ResidentEtsCandidateContinuation::PageCompare { cursor }),
                owned: Some(owned),
                plan: Some(plan),
            };
            return Ok(true);
        }
        if holder.match_retirement.is_some() {
            return Ok(true);
        }
        let object = holder
            .match_candidate
            .as_ref()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        let index = page
            .table
            .keypos()
            .checked_sub(1)
            .ok_or(ResidentEtsFailure::Projection)?;
        let paths = Self::ets_lookup_element_paths(index)?;
        let selection = object
            .clone()
            .select_same_backing_roles(paths)
            .map_err(|failure| {
                // The original inventoried candidate still pins every source owner.
                match failure.rejection {
                    dreamvm_term::OwnedTermRoleSelectionRejection::Storage => {
                        ResidentEtsFailure::Allocation
                    }
                    _ => ResidentEtsFailure::Projection,
                }
            })?;
        let key = selection
            .into_roles()
            .pop()
            .ok_or(ResidentEtsFailure::Projection)?;
        holder.match_retirement = page.last_key.replace(key);
        page.candidate_prepared = true;
        self.fcalls = self.fcalls.saturating_sub(1);
        Ok(holder.match_retirement.is_some()
            || !page.seek_complete
            || (!page.resumed && page.end_condition.is_some() && !page.endpoint_checked))
    }

    // Tree select transitions to an internal continuation after 1000
    // evaluated rows. Resumed batches check their original endpoint here.
    // Scheduler slices do not change this boundary; chunk equality wins.
    fn prepare_ets_page_boundary(&mut self) -> Result<bool, ResidentEtsFailure> {
        let holder = self
            .resident_ets
            .as_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        let Some(page) = holder.pagination.as_mut() else {
            return Ok(false);
        };
        if page.hash || page.ordered_rows != 1000 || page.stopped {
            return Ok(false);
        }
        if holder.match_retirement.is_some() {
            return Ok(true);
        }
        let Some(endpoint) = page
            .end_condition
            .as_ref()
            .filter(|end| !end.is_portable_nil())
        else {
            self.restart_ets_page_table();
            return Ok(true);
        };
        let plan = Self::ets_existing_plan()?;
        let mut owned = Vec::new();
        owned
            .try_reserve_exact(1)
            .map_err(|_| ResidentEtsFailure::Allocation)?;
        owned.push(if page.endpoint_root_ready {
            page.last_key
                .as_ref()
                .ok_or(ResidentEtsFailure::Projection)?
                .clone()
        } else {
            endpoint.clone()
        });
        let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
        let ResidentEtsStage::FoldCursor { cursor } = old else {
            *holder.stage = old;
            return Err(ResidentEtsFailure::StaleRequest);
        };
        let continuation = if page.endpoint_root_ready {
            page.endpoint_compare = Some(ResidentEtsEndpointCompare::default());
            page.endpoint_boundary = true;
            holder.fold_fun_root = None;
            holder.fold_acc_root = None;
            ResidentEtsCandidateContinuation::PageCompare { cursor }
        } else {
            ResidentEtsCandidateContinuation::PageBoundaryEndpoint { cursor }
        };
        holder.candidate_root = None;
        *holder.stage = ResidentEtsStage::CandidateImport {
            continuation: Some(continuation),
            owned: Some(owned),
            plan: Some(plan),
        };
        Ok(true)
    }

    fn restart_ets_page_table(&mut self) {
        // The dispatcher drains this admitted receipt before a new snapshot.
        self.withdraw_ets_stage_source();
        *self
            .resident_ets
            .as_mut()
            .expect("admitted page holder")
            .stage = ResidentEtsStage::PageRefreshTable;
    }

    pub(crate) fn prepare_ets_page_refresh(&mut self) -> Result<(), ResidentEtsFailure> {
        let holder = self
            .resident_ets
            .as_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        if !matches!(*holder.stage, ResidentEtsStage::PageRefreshTable)
            || holder.retirement_token.is_none()
            || self.pending_ets_clear_retirement.is_some()
        {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        let page = holder
            .pagination
            .as_ref()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        if page.hash || page.ordered_rows != 1000 {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        let tid = page.table.continuation_tid();
        let table = match holder
            .registry
            .resolve_tid(tid.identity(), Some(&tid.payload()))
        {
            ResidentEtsTableLookup::Live(table) if Arc::ptr_eq(&table, &page.table) => table,
            ResidentEtsTableLookup::Invariant | ResidentEtsTableLookup::Live(_) => {
                return Err(ResidentEtsFailure::Table);
            }
            _ => {
                *holder.stage = ResidentEtsStage::Badarg;
                return Ok(());
            }
        };
        if !self.ets_super_user
            && table.access() == dreamvm_ets::AccessMode::Private
            && table.owner() != self.pid
        {
            *holder.stage = ResidentEtsStage::Badarg;
            return Ok(());
        }
        let plan = Self::ets_existing_plan()?;
        let mut owned = Vec::new();
        owned
            .try_reserve_exact(1)
            .map_err(|_| ResidentEtsFailure::Allocation)?;
        owned.push(
            page.last_key
                .as_ref()
                .ok_or(ResidentEtsFailure::Projection)?
                .clone(),
        );
        *holder.stage = ResidentEtsStage::CandidateImport {
            continuation: Some(ResidentEtsCandidateContinuation::PageRestart),
            owned: Some(owned),
            plan: Some(plan),
        };
        self.fcalls = self.fcalls.saturating_sub(1);
        Ok(())
    }

    // The path contains only child ordinals. Every projected operand occupies
    // an existing inventoried holder seat before this function can yield.
    pub(crate) fn advance_ets_endpoint_comparison(
        &mut self,
        terms: &dreamvm_process::ProcessTermContext<'_>,
    ) -> Result<ResidentEtsEndpointStep, ResidentEtsFailure> {
        let holder = self
            .resident_ets
            .as_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        let compare = holder
            .pagination
            .as_mut()
            .and_then(|page| page.endpoint_compare.as_mut())
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        if self.fcalls <= 0 {
            return Ok(ResidentEtsEndpointStep::Pending);
        }
        self.fcalls = self.fcalls.saturating_sub(1);
        if compare.equal_pending {
            if let Some(frame) = compare.path.last_mut() {
                if frame.next < frame.arity {
                    frame.next += 1;
                    compare.equal_pending = false;
                    compare.projected = 0;
                    holder.fold_fun_root = None;
                    holder.fold_acc_root = None;
                } else {
                    compare.path.pop();
                }
                return Ok(ResidentEtsEndpointStep::Pending);
            }
            return Ok(
                if matches!(
                    compare.mode,
                    ResidentEtsEndpointMode::Lesser | ResidentEtsEndpointMode::Greater
                ) {
                    ResidentEtsEndpointStep::Extrema {
                        improves: false,
                        done: false,
                    }
                } else {
                    ResidentEtsEndpointStep::Ready(core::cmp::Ordering::Equal)
                },
            );
        }
        if compare.leaf_ready {
            return Ok(ResidentEtsEndpointStep::Leaf);
        }
        if holder.fold_fun_root.is_none() {
            if compare.mode == ResidentEtsEndpointMode::Row {
                holder.fold_fun_root = Some(holder.key_root.ok_or(ResidentEtsFailure::Projection)?);
                holder.fold_acc_root = Some(
                    holder
                        .candidate_root
                        .ok_or(ResidentEtsFailure::Projection)?,
                );
            } else {
                let pair = holder
                    .candidate_root
                    .ok_or(ResidentEtsFailure::Projection)?;
                let mut left = pair;
                let mut right = pair;
                if !terms
                    .project_tuple_element_into(pair, 0, &mut left)
                    .map_err(|_| ResidentEtsFailure::Projection)?
                    || !terms
                        .project_tuple_element_into(pair, 1, &mut right)
                        .map_err(|_| ResidentEtsFailure::Projection)?
                {
                    return Err(ResidentEtsFailure::Projection);
                }
                holder.fold_fun_root = Some(left);
                holder.fold_acc_root = Some(right);
            }
        }
        if let Some(frame) = compare.path.get(compare.projected) {
            for word in [&mut holder.fold_fun_root, &mut holder.fold_acc_root] {
                let source = word.ok_or(ResidentEtsFailure::Projection)?;
                let mut child = source;
                if frame.cons {
                    let mut tail = source;
                    if terms
                        .project_list_cell_into(&mut tail, &mut child)
                        .map_err(|_| ResidentEtsFailure::Projection)?
                        != dreamvm_term::RegionSetResidentListCell::Cons
                    {
                        return Err(ResidentEtsFailure::Projection);
                    }
                    if frame.next == 2 {
                        child = tail;
                    }
                } else if !terms
                    .project_tuple_element_into(source, frame.next - 1, &mut child)
                    .map_err(|_| ResidentEtsFailure::Projection)?
                {
                    return Err(ResidentEtsFailure::Projection);
                }
                *word = Some(child);
            }
            compare.projected += 1;
            return Ok(ResidentEtsEndpointStep::Pending);
        }
        let left = holder.fold_fun_root.ok_or(ResidentEtsFailure::Projection)?;
        let right = holder.fold_acc_root.ok_or(ResidentEtsFailure::Projection)?;
        let program = holder
            .match_program
            .as_ref()
            .ok_or(ResidentEtsFailure::Projection)?;
        let mut shape = None;
        terms
            .with_term_ref_pair(left, right, &mut |left, right| {
                shape = Some((|| {
                    let wildcard = left.as_atom().map_err(|_| ())?.is_some_and(|atom| {
                        program.ordered_endpoint_atom_is_variable(atom.as_str())
                    });
                    let right_wildcard = right.as_atom().map_err(|_| ())?.is_some_and(|atom| {
                        program.ordered_endpoint_atom_is_variable(atom.as_str())
                    });
                    let left_tuple = left.tuple_arity().map_err(|_| ())?;
                    let right_tuple = right.tuple_arity().map_err(|_| ())?;
                    let cons = left.with_cons(|_, _| ()).map_err(|_| ())?.is_some()
                        && right.with_cons(|_, _| ()).map_err(|_| ())?.is_some();
                    Ok::<_, ()>((
                        wildcard,
                        left_tuple,
                        right_tuple,
                        cons,
                        right_wildcard,
                        left.same_tagged_word(&right).map_err(|_| ())?,
                        matches!(
                            (
                                left.class().map_err(|_| ())?,
                                right.class().map_err(|_| ())?
                            ),
                            (LexicalTermClass::Integer, LexicalTermClass::Float)
                                | (LexicalTermClass::Float, LexicalTermClass::Integer)
                        ),
                    ))
                })());
            })
            .map_err(|_| ResidentEtsFailure::Projection)?;
        let shape = shape
            .ok_or(ResidentEtsFailure::Projection)?
            .map_err(|_| ResidentEtsFailure::Projection)?;
        let directional = matches!(
            compare.mode,
            ResidentEtsEndpointMode::Lesser | ResidentEtsEndpointMode::Greater
        );
        if directional && (shape.0 || shape.4) {
            return Ok(ResidentEtsEndpointStep::Extrema {
                improves: shape.0 && !shape.4,
                done: true,
            });
        }
        if compare.mode == ResidentEtsEndpointMode::Row && shape.0 {
            return Ok(ResidentEtsEndpointStep::Ready(core::cmp::Ordering::Equal));
        }
        // OTP checks the exact original locus before descending a compound.
        // Equal shared subterms do not finish an enclosing extrema comparison.
        if directional && shape.5 {
            return Ok(ResidentEtsEndpointStep::Extrema {
                improves: false,
                done: false,
            });
        }
        let compound = match (shape.1, shape.2) {
            (Some(left), Some(right)) if left != right => {
                return Ok(if directional {
                    ResidentEtsEndpointStep::Extrema {
                        improves: if compare.mode == ResidentEtsEndpointMode::Lesser {
                            left < right
                        } else {
                            left > right
                        },
                        done: false,
                    }
                } else {
                    ResidentEtsEndpointStep::Ready(left.cmp(&right))
                });
            }
            (Some(arity), Some(_)) => Some((false, arity)),
            _ if shape.3 => Some((true, 2)),
            _ => None,
        };
        if let Some((cons, arity)) = compound {
            if arity == 0 {
                compare.equal_pending = true;
            } else {
                compare
                    .path
                    .try_reserve(1)
                    .map_err(|_| ResidentEtsFailure::Allocation)?;
                compare.path.push(ResidentEtsEndpointFrame {
                    cons,
                    arity,
                    next: 1,
                });
                compare.projected = 0;
                holder.fold_fun_root = None;
                holder.fold_acc_root = None;
            }
            return Ok(ResidentEtsEndpointStep::Pending);
        }
        compare.leaf_ready = true;
        // OTP extrema stop at different numeric tags even when CMP is equal.
        // The row endpoint comparator follows its separate wildcard law.
        compare.leaf_numeric_tags_differ = directional && shape.6;
        Ok(ResidentEtsEndpointStep::Leaf)
    }

    pub(crate) fn finish_ets_endpoint_leaf(
        &mut self,
        ordering: core::cmp::Ordering,
    ) -> Result<Option<core::cmp::Ordering>, ResidentEtsFailure> {
        let compare = self
            .resident_ets
            .as_mut()
            .and_then(|holder| holder.pagination.as_mut())
            .and_then(|page| page.endpoint_compare.as_mut())
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        if !compare.leaf_ready {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        if ordering != core::cmp::Ordering::Equal {
            return Ok(Some(ordering));
        }
        compare.leaf_ready = false;
        compare.equal_pending = true;
        Ok(None)
    }

    pub(crate) fn finish_ets_page_comparison(
        &mut self,
        ordering: core::cmp::Ordering,
    ) -> Result<(), ResidentEtsFailure> {
        let holder = self
            .resident_ets
            .as_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        let page = holder
            .pagination
            .as_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        if page.endpoint_compare.is_some() {
            let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
            let ResidentEtsStage::PageCompare { cursor } = old else {
                *holder.stage = old;
                return Err(ResidentEtsFailure::StaleRequest);
            };
            let beyond = if page.reverse == page.chunked {
                ordering == core::cmp::Ordering::Greater
            } else {
                ordering == core::cmp::Ordering::Less
            };
            page.endpoint_compare = None;
            page.endpoint_checked = true;
            holder.candidate_root = None;
            holder.fold_fun_root = None;
            holder.fold_acc_root = None;
            if page.initial_seek {
                let before_start = if page.reverse {
                    ordering == core::cmp::Ordering::Less
                } else {
                    ordering == core::cmp::Ordering::Greater
                };
                page.endpoint_checked = false;
                if before_start {
                    if holder.match_retirement.is_some() {
                        return Err(ResidentEtsFailure::StaleRequest);
                    }
                    holder.match_retirement = holder.match_candidate.take();
                    *holder.stage = ResidentEtsStage::FoldCursor { cursor };
                } else {
                    if holder.match_retirement.is_some() {
                        return Err(ResidentEtsFailure::StaleRequest);
                    }
                    holder.match_retirement = page.resume_key.take();
                    page.initial_seek = false;
                    page.seek_complete = true;
                    page.endpoint_root_ready = false;
                    page.visited = true;
                    holder.key_root = None;
                    *holder.stage = ResidentEtsStage::FoldCallback { cursor };
                }
                return Ok(());
            }
            if page.endpoint_boundary {
                page.endpoint_boundary = false;
                if beyond {
                    page.stopped = true;
                    page.exhausted = true;
                }
                *holder.stage = ResidentEtsStage::FoldCursor { cursor };
                if !beyond {
                    self.restart_ets_page_table();
                }
                return Ok(());
            }
            if beyond {
                if holder.match_retirement.is_some() {
                    return Err(ResidentEtsFailure::StaleRequest);
                }
                page.stopped = true;
                page.exhausted = true;
                holder.match_retirement = holder.match_candidate.take();
                *holder.stage = ResidentEtsStage::FoldCursor { cursor };
            } else {
                *holder.stage = ResidentEtsStage::FoldCallback { cursor };
            }
            return Ok(());
        }
        let wanted = if page.reverse == page.chunked {
            core::cmp::Ordering::Less
        } else {
            core::cmp::Ordering::Greater
        };
        let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
        let ResidentEtsStage::PageCompare { cursor } = old else {
            *holder.stage = old;
            return Err(ResidentEtsFailure::StaleRequest);
        };
        holder.candidate_root = None;
        if ordering == wanted {
            page.seek_complete = true;
            page.visited = true;
            *holder.stage = ResidentEtsStage::FoldCallback { cursor };
        } else {
            if holder.match_retirement.is_some() {
                return Err(ResidentEtsFailure::StaleRequest);
            }
            holder.match_retirement = holder.match_candidate.take();
            *holder.stage = ResidentEtsStage::FoldCursor { cursor };
        }
        Ok(())
    }

    // Consume one buffered cons through exact immutable roles. The original
    // cursor retires in the existing postlease seat before another step.
    fn advance_ets_page_buffer(&mut self) -> Result<bool, ResidentEtsFailure> {
        let holder = self
            .resident_ets
            .as_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        let Some(page) = holder.pagination.as_mut() else {
            return Ok(false);
        };
        if page.buffer_complete || !matches!(*holder.stage, ResidentEtsStage::FoldCursor { .. }) {
            return Ok(false);
        }
        if !page.chunked
            || page
                .overflow
                .as_ref()
                .is_some_and(|value| value.is_portable_nil())
        {
            page.buffer_complete = true;
            return Ok(false);
        }
        let source = page
            .overflow
            .as_ref()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        holder
            .match_results
            .try_reserve(1)
            .map_err(|_| ResidentEtsFailure::Allocation)?;
        let mut paths = Vec::new();
        paths
            .try_reserve_exact(2)
            .map_err(|_| ResidentEtsFailure::Allocation)?;
        if paths.capacity() != 2 {
            return Err(ResidentEtsFailure::Allocation);
        }
        let root = dreamvm_term::OwnedTermRolePath::root();
        paths.push(
            root.cons_head()
                .map_err(|_| ResidentEtsFailure::Allocation)?,
        );
        paths.push(
            root.cons_tail()
                .map_err(|_| ResidentEtsFailure::Allocation)?,
        );
        let selection = source
            .clone()
            .select_same_backing_roles(paths.into_boxed_slice())
            .map_err(|failure| {
                if failure.rejection == dreamvm_term::OwnedTermRoleSelectionRejection::Storage {
                    ResidentEtsFailure::Allocation
                } else {
                    ResidentEtsFailure::Badarg
                }
            })?;
        let mut roles = selection.into_roles();
        let tail = roles.pop().expect("buffer tail");
        let head = roles.pop().expect("buffer head");
        holder.match_retirement = page.overflow.replace(tail);
        holder.match_results.push(head);
        page.buffered_count += 1;
        self.fcalls = self.fcalls.saturating_sub(1);
        Ok(true)
    }

    /// Advance one exact fold object without replaying a completed callback.
    #[doc(hidden)]
    pub fn advance_ets_fold(
        &mut self,
        request: &ResidentEtsRequest,
    ) -> Result<bool, ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        if self
            .resident_ets
            .as_ref()
            .is_some_and(|holder| holder.pagination.is_some() && holder.match_retirement.is_some())
        {
            return Ok(false);
        }
        if self.advance_ets_page_buffer()? {
            return Ok(false);
        }
        if self.prepare_ets_page_boundary()? {
            return Ok(true);
        }
        if let Some(page) = self
            .resident_ets
            .as_mut()
            .and_then(|holder| holder.pagination.as_mut())
            && page.hash
            && page.resumed
            && !page.visited
            && page.chunked
            && page.buffer_complete
            && page.overflow_count >= page.chunk_size
        {
            page.stopped = true;
        }
        if self.resident_ets.as_ref().is_some_and(|holder| {
            holder.pagination.as_ref().is_some_and(|page| page.stopped)
                || (holder.pagination.is_some() && matches!(&*holder.stage, ResidentEtsStage::FoldCursor { cursor } if cursor.remaining == 0))
        }) {
            if let Some(holder) = self.resident_ets.as_mut() {
                holder.match_object_compile = None;
            }
            self.prepare_ets_page_result()?;
            return Ok(true);
        }
        if self.resident_ets.as_ref().is_some_and(|holder| {
            matches!(
                holder.operation,
                ResidentEtsOperation::SelectCount | ResidentEtsOperation::SelectReplace
            ) && holder.match_retirement.is_some()
        }) {
            return Ok(false);
        }
        if self
            .resident_ets
            .as_ref()
            .and_then(|holder| match &*holder.stage {
                ResidentEtsStage::FoldCursor { cursor } => Some(cursor.remaining),
                _ => None,
            })
            .ok_or(ResidentEtsFailure::StaleRequest)?
            == 0
        {
            if self
                .resident_ets
                .as_ref()
                .is_some_and(|holder| holder.operation == ResidentEtsOperation::SelectCount)
            {
                let holder = self.resident_ets.as_mut().expect("validated holder");
                let old = std::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
                let ResidentEtsStage::FoldCursor { cursor } = old else {
                    unreachable!()
                };
                *holder.stage = ResidentEtsStage::SelectCountResult { cursor };
                return Ok(true);
            }
            if self.resident_ets.as_ref().is_some_and(|holder| {
                matches!(
                    holder.operation,
                    ResidentEtsOperation::SelectDelete | ResidentEtsOperation::SelectReplace
                )
            }) {
                self.begin_ets_select_delete_publication(request)?;
                return Ok(true);
            }
            if self
                .resident_ets
                .as_ref()
                .is_some_and(|holder| holder.operation == ResidentEtsOperation::Match)
            {
                let holder = self.resident_ets.as_mut().expect("validated holder");
                holder.match_object_compile = None;
                holder
                    .match_result_steps
                    .try_reserve(2)
                    .map_err(|_| ResidentEtsFailure::Allocation)?;
                holder
                    .match_result_steps
                    .push(ResidentEtsMatchResultStep::Nil);
                holder
                    .match_result_steps
                    .push(ResidentEtsMatchResultStep::List(holder.match_row_count));
                holder.key_root = None;
                holder.match_program = None;
                *holder.stage = ResidentEtsStage::MatchResultPlan {
                    session: dreamvm_term::SelectedTermBuildSession::with_source_root_count(
                        holder.match_results.len(),
                    ),
                    next: 0,
                };
                return Ok(true);
            }
            if self.resident_ets.as_ref().is_some_and(|holder| {
                matches!(
                    holder.operation,
                    ResidentEtsOperation::MatchObject
                        | ResidentEtsOperation::Select
                        | ResidentEtsOperation::SelectReverse
                )
            }) {
                let holder = self.resident_ets.as_mut().expect("validated holder");
                holder.match_object_compile = None;
                let plan = Self::ets_lookup_plan(holder.match_results.len())?;
                let results = core::mem::take(&mut holder.match_results);
                holder.match_candidate = None;
                holder.candidate_root = None;
                holder.key_root = None;
                holder.match_program = None;
                *holder.stage = ResidentEtsStage::ResultImport {
                    owned: Some(results),
                    plan: Some(plan),
                };
            } else {
                let holder = self.resident_ets.as_ref().expect("validated holder");
                let result = holder
                    .fold_acc_root
                    .ok_or(ResidentEtsFailure::StaleRequest)?;
                let destination = holder.destination;
                *self.prepared_operand_destination_slot(destination) = result;
                *self.resident_ets.as_mut().expect("validated holder").stage =
                    ResidentEtsStage::Ready;
            }
            return Ok(true);
        }
        if self.fcalls <= 0 {
            return Ok(false);
        }
        let match_object = self.resident_ets.as_ref().is_some_and(|holder| {
            matches!(
                holder.operation,
                ResidentEtsOperation::MatchObject
                    | ResidentEtsOperation::Match
                    | ResidentEtsOperation::Select
                    | ResidentEtsOperation::SelectReverse
                    | ResidentEtsOperation::SelectDelete
                    | ResidentEtsOperation::SelectReplace
                    | ResidentEtsOperation::SelectCount
            )
        });
        let plan = if match_object {
            None
        } else {
            Some(Self::ets_existing_plan()?)
        };
        let mut owned = Vec::new();
        if !match_object {
            owned
                .try_reserve_exact(1)
                .map_err(|_| ResidentEtsFailure::Allocation)?;
            if owned.capacity() < 1 {
                return Err(ResidentEtsFailure::Allocation);
            }
        }

        let holder = self.resident_ets.as_mut().expect("validated holder");
        let next = match &mut *holder.stage {
            ResidentEtsStage::FoldCursor {
                cursor:
                    ResidentEtsFoldCursor {
                        source: ResidentEtsFoldSource::HashSlots(cursor),
                        remaining,
                    },
            } => {
                let step =
                    cursor.advance(usize::try_from(self.fcalls).unwrap_or(usize::MAX).min(64));
                let work = match &step {
                    Ok(
                        dreamvm_term::ResidentEtsHashSlotStep::Pending { work }
                        | dreamvm_term::ResidentEtsHashSlotStep::Object { work, .. }
                        | dreamvm_term::ResidentEtsHashSlotStep::SlotEnd { work, .. }
                        | dreamvm_term::ResidentEtsHashSlotStep::End { work },
                    ) => *work,
                    Err(failure) => failure.work,
                };
                self.fcalls = self
                    .fcalls
                    .saturating_sub(i32::try_from(work).unwrap_or(i32::MAX));
                match step {
                    Ok(dreamvm_term::ResidentEtsHashSlotStep::Object { object, .. }) => {
                        Some(object)
                    }
                    Ok(dreamvm_term::ResidentEtsHashSlotStep::Pending { .. }) => return Ok(false),
                    Ok(dreamvm_term::ResidentEtsHashSlotStep::SlotEnd { next_slot, .. }) => {
                        let page = holder.pagination.as_mut().expect("slot page");
                        page.slot = next_slot;
                        page.stopped = page.chunked && page.overflow_count >= page.chunk_size;
                        return Ok(false);
                    }
                    Ok(dreamvm_term::ResidentEtsHashSlotStep::End { .. }) => {
                        *remaining = 0;
                        holder.pagination.as_mut().expect("slot page").slot = 16;
                        return Ok(false);
                    }
                    Err(failure) => {
                        return Err(
                            if failure.rejection
                                == dreamvm_term::ResidentEtsSetStoreRejection::Allocation
                            {
                                ResidentEtsFailure::Allocation
                            } else {
                                ResidentEtsFailure::Table
                            },
                        );
                    }
                }
            }
            ResidentEtsStage::FoldCursor {
                cursor:
                    ResidentEtsFoldCursor {
                        source: ResidentEtsFoldSource::Hash(cursor),
                        ..
                    },
            } => {
                let step =
                    cursor.advance(usize::try_from(self.fcalls).unwrap_or(usize::MAX).min(64));
                let work = match &step {
                    Ok(
                        dreamvm_term::ResidentEtsHashSnapshotStep::Pending { work }
                        | dreamvm_term::ResidentEtsHashSnapshotStep::Object { work, .. }
                        | dreamvm_term::ResidentEtsHashSnapshotStep::End { work },
                    ) => *work,
                    Err(failure) => failure.work,
                };
                self.fcalls = self
                    .fcalls
                    .saturating_sub(i32::try_from(work).unwrap_or(i32::MAX));
                match step {
                    Ok(dreamvm_term::ResidentEtsHashSnapshotStep::Pending { .. }) => {
                        return Ok(false);
                    }
                    Ok(dreamvm_term::ResidentEtsHashSnapshotStep::End { .. }) => None,
                    Ok(dreamvm_term::ResidentEtsHashSnapshotStep::Object { object, .. }) => {
                        Some(object)
                    }
                    Err(failure) => {
                        return Err(
                            if failure.rejection
                                == dreamvm_term::ResidentEtsSetStoreRejection::Allocation
                            {
                                ResidentEtsFailure::Allocation
                            } else {
                                ResidentEtsFailure::Table
                            },
                        );
                    }
                }
            }
            ResidentEtsStage::FoldCursor {
                cursor:
                    ResidentEtsFoldCursor {
                        source: ResidentEtsFoldSource::Ordered(cursor),
                        ..
                    },
            } => cursor.next().map_err(|rejection| {
                if rejection == dreamvm_ets::ResidentEtsOrderedRejection::Allocation {
                    ResidentEtsFailure::Allocation
                } else {
                    ResidentEtsFailure::Table
                }
            })?,
            _ => return Err(ResidentEtsFailure::StaleRequest),
        };
        let object = next.ok_or(ResidentEtsFailure::Table)?;
        let cursor = match &mut *holder.stage {
            ResidentEtsStage::FoldCursor { cursor } => cursor,
            _ => unreachable!("the fold cursor stage was checked"),
        };
        cursor.remaining = cursor
            .remaining
            .checked_sub(1)
            .ok_or(ResidentEtsFailure::Table)?;
        let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
        let ResidentEtsStage::FoldCursor { cursor } = old else {
            unreachable!("the fold cursor stage was checked")
        };
        if match_object {
            if let Some(page) = holder.pagination.as_mut() {
                page.candidate_prepared = false;
                page.endpoint_checked = false;
                if page.seek_complete {
                    page.visited = true;
                }
            }
            holder.match_candidate = Some(object);
            *holder.stage = ResidentEtsStage::FoldCallback { cursor };
        } else {
            owned.push(object);
            *holder.stage = ResidentEtsStage::CandidateImport {
                continuation: Some(ResidentEtsCandidateContinuation::Fold { cursor }),
                owned: Some(owned),
                plan,
            };
        }
        self.fcalls = self.fcalls.saturating_sub(1);
        Ok(false)
    }

    fn advance_ets_slot(&mut self) -> Result<bool, ResidentEtsFailure> {
        if self.fcalls <= 0 {
            return Ok(false);
        }
        let holder = self.resident_ets.as_mut().expect("validated holder");
        let ResidentEtsStage::SlotLookup {
            cursor,
            owned,
            complete,
        } = &mut *holder.stage
        else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        if !*complete {
            // Admit the next result seat before any source coordinate advances.
            owned
                .try_reserve(1)
                .map_err(|_| ResidentEtsFailure::Allocation)?;
            use dreamvm_term::ResidentEtsHashSlotStep as Step;
            let step = match cursor.advance(1) {
                Ok(step) => step,
                Err((reason, work)) => {
                    self.fcalls = self
                        .fcalls
                        .saturating_sub(i32::try_from(work).unwrap_or(i32::MAX));
                    return Err(match reason {
                        ResidentEtsRawKeyRejection::Allocation => ResidentEtsFailure::Allocation,
                        ResidentEtsRawKeyRejection::Projection => ResidentEtsFailure::Projection,
                    });
                }
            };
            let work = match step {
                Step::Pending { work } => work,
                Step::Object { object, work } => {
                    assert!(
                        owned.len() < owned.capacity(),
                        "the next result seat is admitted before cursor advancement"
                    );
                    owned.push(object);
                    work
                }
                Step::SlotEnd { work, .. } | Step::End { work } => {
                    *complete = true;
                    work
                }
            };
            self.fcalls = self
                .fcalls
                .saturating_sub(i32::try_from(work).unwrap_or(i32::MAX));
            if !*complete {
                return Ok(false);
            }
        }
        let plan = Self::ets_lookup_plan(owned.len())?;
        let owned = core::mem::take(owned);
        self.withdraw_ets_stage_source();
        *self.resident_ets.as_mut().expect("admitted holder").stage =
            ResidentEtsStage::ResultImport {
                owned: Some(owned),
                plan: Some(plan),
            };
        Ok(true)
    }

    /// Advance one object of a selected lookup and freeze the final list plan.
    #[doc(hidden)]
    pub fn advance_ets_lookup(
        &mut self,
        request: &ResidentEtsRequest,
    ) -> Result<bool, ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        if matches!(
            *self.resident_ets.as_ref().expect("validated holder").stage,
            ResidentEtsStage::SlotLookup { .. }
        ) {
            return self.advance_ets_slot();
        }
        if matches!(
            *self.resident_ets.as_ref().expect("validated holder").stage,
            ResidentEtsStage::RawLookup { .. }
        ) {
            return self.advance_ets_raw_lookup();
        }
        if self.fcalls <= 0 {
            return Ok(false);
        }
        let holder = self.resident_ets.as_mut().expect("validated holder");
        let mut invalid_element = false;
        let complete = match &mut *holder.stage {
            ResidentEtsStage::LookupHash { cursor, owned } => match cursor.next() {
                Ok(Some(object)) => {
                    if owned.len() >= owned.capacity() {
                        return Err(ResidentEtsFailure::Allocation);
                    }
                    owned.push(object);
                    false
                }
                Ok(None) => true,
                Err(rejection) => {
                    return Err(
                        if matches!(
                            rejection,
                            dreamvm_term::ResidentEtsSetStoreRejection::Allocation
                        ) {
                            ResidentEtsFailure::Allocation
                        } else {
                            ResidentEtsFailure::Table
                        },
                    );
                }
            },
            ResidentEtsStage::LookupOrdered { cursor, owned } => match cursor.next() {
                Some(object) => {
                    if owned.len() >= owned.capacity() {
                        return Err(ResidentEtsFailure::Allocation);
                    }
                    owned.push(object);
                    false
                }
                None => true,
            },
            ResidentEtsStage::TakeHash { cursor, owned, .. } => match cursor.next() {
                Ok(Some(object)) => {
                    if owned.len() >= owned.capacity() {
                        return Err(ResidentEtsFailure::Allocation);
                    }
                    owned.push(object);
                    false
                }
                Ok(None) => true,
                Err(rejection) => {
                    return Err(
                        if matches!(
                            rejection,
                            dreamvm_term::ResidentEtsSetStoreRejection::Allocation
                        ) {
                            ResidentEtsFailure::Allocation
                        } else {
                            ResidentEtsFailure::Table
                        },
                    );
                }
            },
            ResidentEtsStage::TakeOrdered { cursor, owned, .. } => match cursor.next() {
                Some(object) => {
                    if owned.len() >= owned.capacity() {
                        return Err(ResidentEtsFailure::Allocation);
                    }
                    owned.push(object);
                    false
                }
                None => true,
            },
            ResidentEtsStage::LookupElementHash {
                cursor,
                owned,
                pending,
                remaining,
                ..
            } => {
                let index = holder
                    .lookup_element_index
                    .ok_or(ResidentEtsFailure::StaleRequest)?;
                match Self::advance_ets_element_projection(
                    owned,
                    pending,
                    remaining,
                    index,
                    || {
                        cursor.next().map_err(|rejection| {
                            if matches!(
                                rejection,
                                dreamvm_term::ResidentEtsSetStoreRejection::Allocation
                            ) {
                                ResidentEtsFailure::Allocation
                            } else {
                                ResidentEtsFailure::Table
                            }
                        })
                    },
                )? {
                    ResidentEtsElementProjectionStep::Advanced => false,
                    ResidentEtsElementProjectionStep::Complete => true,
                    ResidentEtsElementProjectionStep::Invalid => {
                        invalid_element = true;
                        true
                    }
                }
            }
            ResidentEtsStage::LookupElementOrdered {
                cursor,
                owned,
                pending,
                remaining,
                ..
            } => {
                let index = holder
                    .lookup_element_index
                    .ok_or(ResidentEtsFailure::StaleRequest)?;
                match Self::advance_ets_element_projection(
                    owned,
                    pending,
                    remaining,
                    index,
                    || Ok(cursor.next()),
                )? {
                    ResidentEtsElementProjectionStep::Advanced => false,
                    ResidentEtsElementProjectionStep::Complete => true,
                    ResidentEtsElementProjectionStep::Invalid => {
                        invalid_element = true;
                        true
                    }
                }
            }
            ResidentEtsStage::BagObjects {
                cursor, objects, ..
            } => match cursor.next() {
                Ok(Some(object)) => {
                    if objects.len() >= objects.capacity() {
                        return Err(ResidentEtsFailure::Allocation);
                    }
                    objects.push(object);
                    false
                }
                Ok(None) => true,
                Err(rejection) => {
                    return Err(
                        if matches!(
                            rejection,
                            dreamvm_term::ResidentEtsSetStoreRejection::Allocation
                        ) {
                            ResidentEtsFailure::Allocation
                        } else {
                            ResidentEtsFailure::Table
                        },
                    );
                }
            },
            _ => return Err(ResidentEtsFailure::StaleRequest),
        };
        if invalid_element {
            *holder.stage = ResidentEtsStage::Badarg;
            self.fcalls = self.fcalls.saturating_sub(1);
            return Ok(true);
        }
        if !complete {
            self.fcalls = self.fcalls.saturating_sub(1);
            return Ok(false);
        }
        if matches!(*holder.stage, ResidentEtsStage::BagObjects { .. }) {
            let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
            let ResidentEtsStage::BagObjects {
                table,
                selected,
                objects,
                ..
            } = old
            else {
                unreachable!("the completed bag object stage was checked")
            };
            if table.table_type() == dreamvm_ets::TableType::DuplicateBag {
                *holder.stage = ResidentEtsStage::InsertSources {
                    route: Some(ResidentEtsInsertRoute::HashSelected {
                        table,
                        selected,
                        objects: Some(objects),
                    }),
                    key: None,
                    object: None,
                };
            } else {
                *holder.stage = ResidentEtsStage::BagCandidates {
                    table,
                    selected,
                    objects,
                    candidate: 0,
                };
            }
            return Ok(true);
        }
        let (root_count, element_bag) = match &*holder.stage {
            ResidentEtsStage::LookupHash { owned, .. }
            | ResidentEtsStage::LookupOrdered { owned, .. }
            | ResidentEtsStage::TakeHash { owned, .. }
            | ResidentEtsStage::TakeOrdered { owned, .. } => (owned.len(), None),
            ResidentEtsStage::LookupElementHash { owned, bag, .. }
            | ResidentEtsStage::LookupElementOrdered { owned, bag, .. } => {
                (owned.len(), Some(*bag))
            }
            _ => unreachable!("the lookup stage was checked"),
        };
        let plan = if let Some(bag) = element_bag {
            Self::ets_lookup_element_plan(root_count, bag)?
        } else {
            Self::ets_lookup_plan(root_count)?
        };
        let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
        *holder.stage = match old {
            ResidentEtsStage::LookupHash { owned, .. }
            | ResidentEtsStage::LookupOrdered { owned, .. }
            | ResidentEtsStage::LookupElementHash { owned, .. }
            | ResidentEtsStage::LookupElementOrdered { owned, .. } => {
                ResidentEtsStage::ResultImport {
                    owned: Some(owned),
                    plan: Some(plan),
                }
            }
            ResidentEtsStage::TakeHash {
                owned,
                route: Some(route),
                ..
            }
            | ResidentEtsStage::TakeOrdered {
                owned,
                route: Some(route),
                ..
            } => ResidentEtsStage::TakeResultImport {
                owned: Some(owned),
                plan: Some(plan),
                route: Some(route),
            },
            _ => unreachable!("the lookup stage was checked"),
        };
        Ok(true)
    }

    /// Move one prepared ETS import into the fused process-heap transaction.
    #[doc(hidden)]
    pub fn take_ets_import(
        &mut self,
        request: &ResidentEtsRequest,
        candidate: bool,
    ) -> Result<(Vec<dreamvm_term::OwnedTerm>, PreparedTermBuildPlan), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        let matching_stage = matches!(
            (&*holder.stage, candidate),
            (ResidentEtsStage::CandidateImport { .. }, true)
                | (ResidentEtsStage::ResultImport { .. }, false)
                | (ResidentEtsStage::TakeResultImport { .. }, false)
        );
        if !matching_stage {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        let (owned, plan) = match &mut *holder.stage {
            ResidentEtsStage::CandidateImport { owned, plan, .. }
            | ResidentEtsStage::ResultImport { owned, plan }
            | ResidentEtsStage::TakeResultImport { owned, plan, .. } => (owned, plan),
            _ => unreachable!("the import stage was checked"),
        };
        Ok((
            owned.take().ok_or(ResidentEtsFailure::StaleRequest)?,
            plan.take().ok_or(ResidentEtsFailure::StaleRequest)?,
        ))
    }

    /// Restore one allocation-rejected ETS import without semantic replay.
    #[doc(hidden)]
    pub fn restore_ets_import(
        &mut self,
        request: &ResidentEtsRequest,
        candidate: bool,
        owned: Vec<dreamvm_term::OwnedTerm>,
        plan: PreparedTermBuildPlan,
    ) -> Result<(), (Vec<dreamvm_term::OwnedTerm>, PreparedTermBuildPlan)> {
        if self.validate_ets_request(request).is_err() {
            return Err((owned, plan));
        }
        let holder = self.resident_ets.as_mut().expect("validated holder");
        let (owned_slot, plan_slot) = match (&mut *holder.stage, candidate) {
            (ResidentEtsStage::CandidateImport { owned, plan, .. }, true)
            | (ResidentEtsStage::ResultImport { owned, plan }, false)
            | (ResidentEtsStage::TakeResultImport { owned, plan, .. }, false) => (owned, plan),
            _ => return Err((owned, plan)),
        };
        if owned_slot.is_some() || plan_slot.is_some() {
            return Err((owned, plan));
        }
        *owned_slot = Some(owned);
        *plan_slot = Some(plan);
        Ok(())
    }

    /// Return one still-rooted source for table-owned detachment.
    #[doc(hidden)]
    pub fn ets_insert_source_word(
        &self,
        request: &ResidentEtsRequest,
        key: bool,
    ) -> Result<ProcessWord, ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_ref().expect("validated holder");
        let ResidentEtsStage::InsertSources {
            key: owned_key,
            object,
            ..
        } = &*holder.stage
        else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        if key {
            if owned_key.is_some() {
                return Err(ResidentEtsFailure::StaleRequest);
            }
            holder.key_root.ok_or(ResidentEtsFailure::StaleRequest)
        } else {
            if object.is_some() {
                return Err(ResidentEtsFailure::StaleRequest);
            }
            if let Some(counter) = holder.counter.as_ref() {
                return counter
                    .replacement_root
                    .ok_or(ResidentEtsFailure::StaleRequest);
            }
            Ok(holder
                .insert_batch
                .as_ref()
                .and_then(|batch| batch.roots.get(batch.next))
                .map_or(self.x_regs[1], |roots| roots[0]))
        }
    }

    /// Restore one independently detached insert source to the holder.
    #[doc(hidden)]
    pub fn install_ets_insert_source(
        &mut self,
        request: &ResidentEtsRequest,
        key: bool,
        owned: dreamvm_term::OwnedTerm,
    ) -> Result<(), (ResidentEtsFailure, dreamvm_term::OwnedTerm)> {
        if let Err(failure) = self.validate_ets_request(request) {
            return Err((failure, owned));
        }
        let holder = self.resident_ets.as_mut().expect("validated holder");
        let ResidentEtsStage::InsertSources {
            key: owned_key,
            object,
            ..
        } = &mut *holder.stage
        else {
            return Err((ResidentEtsFailure::StaleRequest, owned));
        };
        let slot = if key { owned_key } else { object };
        if slot.is_some() {
            return Err((ResidentEtsFailure::StaleRequest, owned));
        }
        *slot = Some(owned);
        Ok(())
    }

    /// Validate the authored default immediately after exact write access,
    /// including when the selected key already exists. No row is published.
    #[doc(hidden)]
    pub fn check_ets_counter_default(
        &mut self,
        request: &ResidentEtsRequest,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        keypos: usize,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        let counter = holder
            .counter
            .as_deref_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        if keypos == 0 || counter.keypos.is_some_and(|previous| previous != keypos) {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        if !counter.default_checked {
            let default = holder
                .default_root
                .ok_or(ResidentEtsFailure::StaleRequest)?;
            let arity = scope
                .with_term_ref(default, |term| term.tuple_arity())
                .map_err(|_| ResidentEtsFailure::Projection)?
                .map_err(|_| ResidentEtsFailure::Projection)?;
            if arity.is_none_or(|arity| arity < keypos) {
                return Err(ResidentEtsFailure::Badarg);
            }
            counter.default_checked = true;
        }
        counter.keypos = Some(keypos);
        Ok(())
    }

    /// Project original row fields into the existing complete ETS inventory.
    /// Capacity is admitted before any field cursor or root seat changes.
    #[doc(hidden)]
    pub fn project_ets_counter_fields(
        &mut self,
        request: &ResidentEtsRequest,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        budget: usize,
    ) -> Result<(bool, usize), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        let row = holder
            .candidate_root
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        let counter = holder
            .counter
            .as_deref_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        if !counter.default_checked || counter.keypos.is_none() {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        let arity = scope
            .with_term_ref(row, |term| term.tuple_arity())
            .map_err(|_| ResidentEtsFailure::Projection)?
            .map_err(|_| ResidentEtsFailure::Projection)?
            .ok_or(ResidentEtsFailure::Badarg)?;
        if arity < counter.keypos.expect("checked key position") {
            return Err(ResidentEtsFailure::Badarg);
        }
        let count = budget.min(1).min(arity.saturating_sub(counter.next_field));
        counter
            .fields
            .try_reserve(count)
            .map_err(|_| ResidentEtsFailure::Allocation)?;
        counter
            .original_integers
            .try_reserve(count)
            .map_err(|_| ResidentEtsFailure::Allocation)?;
        let start = counter.next_field;
        let mut charged_work = 0;
        while counter.next_field < start + count {
            let mut field = row;
            scope
                .project_tuple_element_into(row, counter.next_field, &mut field)
                .map_err(|_| ResidentEtsFailure::Projection)?;
            if counter.element {
                counter.fields.push(field);
                counter.next_field += 1;
                charged_work = 1;
                continue;
            }
            let (integer, work, copy_work) = Self::decode_ets_counter_integer(
                scope,
                field,
                &mut counter.field_copy_remaining,
                budget.clamp(1, 64),
            )?;
            let Some(integer) = integer else {
                return Ok((false, work));
            };
            counter.preparation_work = counter
                .preparation_work
                .checked_add(copy_work)
                .and_then(|work| work.checked_add(1))
                .ok_or(ResidentEtsFailure::Allocation)?;
            charged_work = work;
            counter.fields.push(field);
            counter.original_integers.push(integer);
            counter.next_field += 1;
        }
        Ok((counter.next_field == arity, charged_work))
    }

    fn decode_ets_counter_integer(
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        word: ProcessWord,
        remaining: &mut Option<usize>,
        budget: usize,
    ) -> Result<(Option<Option<num_bigint::BigInt>>, usize, usize), ResidentEtsFailure> {
        let limbs = scope
            .with_term_ref(word, |term| term.copy_integer_limb_window(0, &mut []))
            .map_err(|_| ResidentEtsFailure::Projection)?
            .map_err(|_| ResidentEtsFailure::Projection)?;
        let Some(limbs) = limbs else {
            return Ok((Some(None), 1, 0));
        };
        let copy_work = limbs
            .checked_mul(3)
            .and_then(|work| work.checked_add(1))
            .ok_or(ResidentEtsFailure::Allocation)?;
        let left = remaining.get_or_insert(copy_work);
        let work = (*left).min(budget.max(1));
        if *left > work {
            *left -= work;
            return Ok((None, work, 0));
        }
        let value = scope
            .with_term_ref(word, |term| term.as_number())
            .map_err(|_| ResidentEtsFailure::Projection)?
            .map_err(|failure| {
                if matches!(
                    failure,
                    dreamvm_term::RegionSetTermProjectionRejection::Allocation
                ) {
                    ResidentEtsFailure::Allocation
                } else {
                    ResidentEtsFailure::Projection
                }
            })?;
        let value = match value {
            Some(dreamvm_term::RegionSetNumber::Small(value)) => Some(value.into()),
            Some(dreamvm_term::RegionSetNumber::BigInt(value)) => Some(value),
            _ => return Err(ResidentEtsFailure::Projection),
        };
        *remaining = None;
        Ok((Some(value), work, copy_work))
    }

    /// Decode a retained fixed operation or one proper-list cell. Numeric
    /// projection is charged before its owned conversion, and previously
    /// decoded operands survive later storage refusal without being recopied.
    #[doc(hidden)]
    pub fn decode_ets_counter_operation(
        &mut self,
        request: &ResidentEtsRequest,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    ) -> Result<bool, ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let budget = self.fcalls.clamp(1, 64) as usize;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        let counter = holder
            .counter
            .as_deref_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        if holder.candidate_root.is_none() || !counter.default_checked {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        if counter.operation_decode.is_none() {
            let list = matches!(
                counter.input,
                Some(selected_ets_counter::CounterInput::Many(_))
            );
            let word = if list {
                let Some(cursor) = counter.operations_cursor.as_mut() else {
                    return Ok(true);
                };
                let Some(selected_ets_counter::CounterInput::Many(updates)) =
                    counter.input.as_mut()
                else {
                    unreachable!()
                };
                updates
                    .try_reserve(1)
                    .map_err(|_| ResidentEtsFailure::Allocation)?;
                if counter.pending_operation.is_none() {
                    let mut head = *cursor;
                    match scope
                        .project_list_cell_into(cursor, &mut head)
                        .map_err(|_| ResidentEtsFailure::Projection)?
                    {
                        dreamvm_term::RegionSetResidentListCell::Nil => {
                            counter.operations_cursor = None;
                            return Ok(true);
                        }
                        dreamvm_term::RegionSetResidentListCell::Improper => {
                            return Err(ResidentEtsFailure::Badarg);
                        }
                        dreamvm_term::RegionSetResidentListCell::Cons => {
                            counter.pending_operation = Some(head)
                        }
                    }
                }
                counter.pending_operation.expect("retained list head")
            } else if counter.input.is_some() {
                return Ok(true);
            } else {
                counter.operations_root
            };
            let (integer, arity) = scope
                .with_term_ref(word, |term| {
                    Ok::<_, dreamvm_term::RegionSetTermProjectionRejection>((
                        term.copy_integer_limb_window(0, &mut [])?.is_some(),
                        term.tuple_arity()?,
                    ))
                })
                .map_err(|_| ResidentEtsFailure::Projection)?
                .map_err(|_| ResidentEtsFailure::Projection)?;
            let increment = integer && !list;
            if !increment && arity.is_none() && !list {
                counter.input = Some(selected_ets_counter::CounterInput::Many(Vec::new()));
                counter.operations_cursor = Some(word);
                self.charge_reductions(1);
                return Ok(false);
            }
            let arity = if increment {
                0
            } else {
                arity
                    .filter(|arity| matches!(arity, 2 | 4))
                    .ok_or(ResidentEtsFailure::Badarg)?
            };
            let mut fields = [word; 4];
            for (index, field) in fields.iter_mut().take(arity).enumerate() {
                scope
                    .project_tuple_element_into(word, index, field)
                    .map_err(|_| ResidentEtsFailure::Projection)?;
            }
            let position = if increment {
                0
            } else {
                scope
                    .with_term_ref(fields[0], |term| term.as_small())
                    .map_err(|_| ResidentEtsFailure::Projection)?
                    .ok_or(ResidentEtsFailure::Badarg)?
            };
            counter.operation_decode = Some(ResidentEtsCounterOperation {
                fields,
                arity,
                position,
                next: 0,
                values: [None, None, None],
                copy_remaining: None,
                increment,
                list,
            });
        }
        let operation = counter
            .operation_decode
            .as_mut()
            .expect("retained operation");
        let word = operation.fields[if operation.increment {
            0
        } else {
            operation.next + 1
        }];
        let (value, work, copy_work) =
            Self::decode_ets_counter_integer(scope, word, &mut operation.copy_remaining, budget)?;
        let Some(value) = value else {
            self.charge_reductions(work as u32);
            return Ok(false);
        };
        operation.values[operation.next] = Some(value.ok_or(ResidentEtsFailure::Badarg)?);
        operation.next += 1;
        counter.preparation_work = counter
            .preparation_work
            .checked_add(copy_work)
            .ok_or(ResidentEtsFailure::Allocation)?;
        counter.operation_copy_work = counter
            .operation_copy_work
            .checked_add(copy_work)
            .ok_or(ResidentEtsFailure::Allocation)?;
        let complete = operation.next == if operation.arity == 4 { 3 } else { 1 };
        if complete {
            let mut operation = counter
                .operation_decode
                .take()
                .expect("completed operation");
            if operation.increment {
                let position = counter
                    .keypos
                    .and_then(|keypos| keypos.checked_add(1))
                    .ok_or(ResidentEtsFailure::Badarg)?;
                if position == 0 || position > counter.original_integers.len() {
                    let holder = self.resident_ets.as_mut().unwrap();
                    holder.endpoint_badarg_cause = Some("position");
                    return Err(ResidentEtsFailure::Badarg);
                }
                if counter
                    .original_integers
                    .get(position - 1)
                    .and_then(Option::as_ref)
                    .is_none()
                {
                    let holder = self.resident_ets.as_mut().unwrap();
                    holder.endpoint_badarg_cause = None;
                    return Err(ResidentEtsFailure::Badarg);
                }
                counter.input = Some(selected_ets_counter::CounterInput::Increment(
                    operation.values[0].take().unwrap(),
                ));
            } else {
                let Ok(position) = usize::try_from(operation.position) else {
                    let holder = self.resident_ets.as_mut().unwrap();
                    holder.endpoint_badarg_cause = Some("position");
                    return Err(ResidentEtsFailure::Badarg);
                };
                if Some(position) == counter.keypos {
                    let holder = self.resident_ets.as_mut().unwrap();
                    holder.endpoint_badarg_cause = Some("keypos");
                    return Err(ResidentEtsFailure::Badarg);
                }
                if position == 0 || position > counter.original_integers.len() {
                    let holder = self.resident_ets.as_mut().unwrap();
                    holder.endpoint_badarg_cause = Some("position");
                    return Err(ResidentEtsFailure::Badarg);
                }
                if counter
                    .original_integers
                    .get(position - 1)
                    .and_then(Option::as_ref)
                    .is_none()
                {
                    let holder = self.resident_ets.as_mut().unwrap();
                    holder.endpoint_badarg_cause = None;
                    return Err(ResidentEtsFailure::Badarg);
                }
                let update = selected_ets_counter::CounterUpdate {
                    position: operation.position,
                    increment: operation.values[0].take().unwrap(),
                    threshold: if operation.arity == 4 {
                        Some((
                            operation.values[1].take().unwrap(),
                            operation.values[2].take().unwrap(),
                        ))
                    } else {
                        None
                    },
                };
                if operation.list {
                    let Some(selected_ets_counter::CounterInput::Many(updates)) =
                        counter.input.as_mut()
                    else {
                        unreachable!()
                    };
                    updates.push(update);
                    counter.pending_operation = None;
                } else {
                    counter.input = Some(selected_ets_counter::CounterInput::Single(update));
                }
            }
        }
        self.charge_reductions(work as u32);
        Ok(complete
            && self
                .resident_ets
                .as_ref()
                .unwrap()
                .counter
                .as_ref()
                .unwrap()
                .operations_cursor
                .is_none())
    }

    // OTP db_do_update_element retains original row storage only for
    // immediates or same-word-size self-contained numeric values.
    fn ets_update_storage(
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        word: ProcessWord,
    ) -> Result<EtsUpdateStorage, ResidentEtsFailure> {
        scope
            .with_term_ref(word, |term| {
                if term.atom_registry_index().is_some()
                    || term.is_nil()
                    || term.as_small().is_some_and(selected_ets_counter::otp_immediate_small)
                {
                    return Ok(EtsUpdateStorage::Immediate);
                }
                if term.with_pid(|pid| pid.is_internal())? == Some(true)
                    || term.as_port()?.is_some_and(|port| port.is_internal())
                {
                    return Ok(EtsUpdateStorage::Immediate);
                }
                match term.integer_sign_magnitude()? {
                    dreamvm_term::RegionSetIntegerSignMagnitude::Float => {
                        Ok(EtsUpdateStorage::SelfContained(1 + 64 / usize::BITS as usize))
                    }
                    dreamvm_term::RegionSetIntegerSignMagnitude::NotInteger => {
                        // The selected binary view retains its logical window,
                        // not OTP caller HEAP_BITS versus SUB_BITS provenance.
                        // Do not infer in-place copy from byte length alone.
                        Ok(EtsUpdateStorage::RequiresResize)
                    }
                    _ => {
                        let count = term.copy_integer_limb_window(0, &mut [])?
                            .expect("qualified integer has magnitude limbs");
                        let mut top = [0_u64];
                        term.copy_integer_limb_window(count.saturating_sub(1), &mut top)?;
                        let bits = count.saturating_sub(1).checked_mul(64)
                            .and_then(|base| base.checked_add(64 - top[0].leading_zeros() as usize))
                            .ok_or(dreamvm_term::RegionSetTermProjectionRejection::OwnerStorageMalformed)?;
                        Ok(EtsUpdateStorage::SelfContained(1 + bits.div_ceil(usize::BITS as usize)))
                    }
                }
            })
            .map_err(|_| ResidentEtsFailure::Projection)?
            .map_err(|failure| match failure {
                dreamvm_term::RegionSetTermProjectionRejection::Allocation => ResidentEtsFailure::Allocation,
                _ => ResidentEtsFailure::Projection,
            })
    }

    /// Validate one element update per turn and retain arbitrary replacement
    /// values in the complete point-call root inventory before publication.
    fn advance_ets_element(
        &mut self,
        request: &ResidentEtsRequest,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        budget: usize,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let phase = self
            .resident_ets
            .as_ref()
            .unwrap()
            .counter
            .as_ref()
            .unwrap()
            .phase;
        if phase == ResidentEtsCounterPhase::Project {
            let (ready, work) = self.project_ets_counter_fields(request, scope, budget)?;
            if ready {
                self.resident_ets
                    .as_mut()
                    .unwrap()
                    .counter
                    .as_deref_mut()
                    .unwrap()
                    .phase = ResidentEtsCounterPhase::Decode;
            }
            self.charge_reductions(u32::try_from(work).unwrap_or(u32::MAX));
            return Ok(());
        }
        let counter = self
            .resident_ets
            .as_mut()
            .unwrap()
            .counter
            .as_deref_mut()
            .unwrap();
        if phase == ResidentEtsCounterPhase::Decode {
            if counter.element_complete {
                counter.phase = ResidentEtsCounterPhase::Build;
                return Ok(());
            }
            if counter.element_list.is_none() {
                let arity = scope
                    .with_term_ref(counter.operations_root, |term| term.tuple_arity())
                    .map_err(|_| ResidentEtsFailure::Projection)?
                    .map_err(|_| ResidentEtsFailure::Projection)?;
                counter.element_list = Some(arity.is_none());
                if arity.is_none() {
                    counter.operations_cursor = Some(counter.operations_root);
                }
            }
            let list = counter.element_list.unwrap();
            let word = if list {
                let cursor = counter
                    .operations_cursor
                    .as_mut()
                    .ok_or(ResidentEtsFailure::StaleRequest)?;
                if counter.pending_operation.is_none() {
                    let mut head = *cursor;
                    match scope
                        .project_list_cell_into(cursor, &mut head)
                        .map_err(|_| ResidentEtsFailure::Projection)?
                    {
                        dreamvm_term::RegionSetResidentListCell::Nil => {
                            counter.operations_cursor = None;
                            counter.element_complete = true;
                            self.charge_reductions(1);
                            return Ok(());
                        }
                        dreamvm_term::RegionSetResidentListCell::Improper => {
                            return Err(ResidentEtsFailure::Badarg);
                        }
                        dreamvm_term::RegionSetResidentListCell::Cons => {
                            counter.pending_operation = Some(head)
                        }
                    }
                }
                counter.pending_operation.unwrap()
            } else {
                counter.operations_root
            };
            let arity = scope
                .with_term_ref(word, |term| term.tuple_arity())
                .map_err(|_| ResidentEtsFailure::Projection)?
                .map_err(|_| ResidentEtsFailure::Projection)?;
            if arity != Some(2) {
                return Err(ResidentEtsFailure::Badarg);
            }
            let mut position = word;
            let mut value = word;
            scope
                .project_tuple_element_into(word, 0, &mut position)
                .map_err(|_| ResidentEtsFailure::Projection)?;
            scope
                .project_tuple_element_into(word, 1, &mut value)
                .map_err(|_| ResidentEtsFailure::Projection)?;
            let position = scope
                .with_term_ref(position, |term| term.as_small())
                .map_err(|_| ResidentEtsFailure::Projection)?
                .ok_or(ResidentEtsFailure::Badarg)?;
            let Ok(position) = usize::try_from(position) else {
                let holder = self.resident_ets.as_mut().unwrap();
                holder.endpoint_badarg_cause = Some("position");
                return Err(ResidentEtsFailure::Badarg);
            };
            if Some(position) == counter.keypos {
                let holder = self.resident_ets.as_mut().unwrap();
                holder.endpoint_badarg_cause = Some("keypos");
                return Err(ResidentEtsFailure::Badarg);
            }
            if position == 0 || position > counter.fields.len() {
                let holder = self.resident_ets.as_mut().unwrap();
                holder.endpoint_badarg_cause = Some("position");
                return Err(ResidentEtsFailure::Badarg);
            }
            let old_storage = Self::ets_update_storage(scope, counter.fields[position - 1])?;
            let new_storage = Self::ets_update_storage(scope, value)?;
            counter.no_resize_element &=
                old_storage == new_storage && old_storage != EtsUpdateStorage::RequiresResize;
            counter.immediate_element_updates &= old_storage == EtsUpdateStorage::Immediate
                && new_storage == EtsUpdateStorage::Immediate;
            counter.fields[position - 1] = value;
            counter.pending_operation = None;
            if !list {
                counter.element_complete = true;
            }
            self.charge_reductions(1);
            return Ok(());
        }
        if phase != ResidentEtsCounterPhase::Build {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        if counter.element_plan.is_none() {
            counter.element_plan = Some(
                selected_ets_counter::ElementResultPlan::new(
                    counter.fields.len(),
                    counter
                        .missing
                        .then_some(counter.keypos.ok_or(ResidentEtsFailure::StaleRequest)? - 1),
                )
                .map_err(|_| ResidentEtsFailure::Allocation)?,
            );
        }
        let (plan, work) = counter
            .element_plan
            .as_mut()
            .unwrap()
            .resume(budget)
            .map_err(|failure| match failure {
                selected_ets_counter::CounterFailure::Allocation => ResidentEtsFailure::Allocation,
                _ => ResidentEtsFailure::Projection,
            })?;
        if let Some(plan) = plan {
            counter.prepared_plan = Some(plan);
            counter.phase = ResidentEtsCounterPhase::Import;
        }
        self.charge_reductions(u32::try_from(work).unwrap_or(u32::MAX));
        Ok(())
    }

    /// Advance the retained counter recipe without any table publication.
    #[doc(hidden)]
    pub fn advance_ets_counter(
        &mut self,
        request: &ResidentEtsRequest,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        budget: usize,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        if self
            .resident_ets
            .as_ref()
            .and_then(|holder| holder.counter.as_ref())
            .is_some_and(|counter| counter.element)
        {
            return self.advance_ets_element(request, scope, budget);
        }
        let phase = self
            .resident_ets
            .as_ref()
            .and_then(|holder| holder.counter.as_ref())
            .ok_or(ResidentEtsFailure::StaleRequest)?
            .phase;
        let budget = budget.clamp(1, 64);
        match phase {
            ResidentEtsCounterPhase::Project => {
                let (ready, work) = self.project_ets_counter_fields(request, scope, budget)?;
                self.charge_reductions(u32::try_from(work).unwrap_or(u32::MAX));
                if ready {
                    self.resident_ets
                        .as_mut()
                        .unwrap()
                        .counter
                        .as_deref_mut()
                        .unwrap()
                        .phase = ResidentEtsCounterPhase::Decode;
                }
            }
            ResidentEtsCounterPhase::Decode => {
                let ready = self.decode_ets_counter_operation(request, scope)?;
                if ready {
                    self.resident_ets
                        .as_mut()
                        .unwrap()
                        .counter
                        .as_deref_mut()
                        .unwrap()
                        .phase = ResidentEtsCounterPhase::Prepare;
                }
            }
            ResidentEtsCounterPhase::Prepare => {
                let holder = self.resident_ets.as_mut().unwrap();
                let counter = holder.counter.as_deref_mut().unwrap();
                let work = counter.preparation_work.min(budget);
                counter.preparation_work -= work;
                self.fcalls = self.fcalls.saturating_sub(work as i32);
                if counter.preparation_work == 0 {
                    let prepared = selected_ets_counter::CounterRecipe::prepare(
                        counter
                            .input
                            .as_ref()
                            .ok_or(ResidentEtsFailure::StaleRequest)?,
                        &mut counter.original_integers,
                        counter.keypos.ok_or(ResidentEtsFailure::StaleRequest)?,
                    );
                    match prepared {
                        Ok(recipe) => {
                            counter.recipe = Some(recipe);
                            counter.phase = ResidentEtsCounterPhase::Compute;
                        }
                        Err(selected_ets_counter::CounterFailure::Allocation) => {
                            return Err(ResidentEtsFailure::Allocation);
                        }
                        Err(selected_ets_counter::CounterFailure::Badarg(cause)) => {
                            holder.endpoint_badarg_cause = cause;
                            return Err(ResidentEtsFailure::Badarg);
                        }
                        Err(selected_ets_counter::CounterFailure::NotReady) => {
                            return Err(ResidentEtsFailure::Badarg);
                        }
                    }
                }
            }
            ResidentEtsCounterPhase::Compute => {
                let counter = self
                    .resident_ets
                    .as_mut()
                    .unwrap()
                    .counter
                    .as_deref_mut()
                    .unwrap();
                let (ready, work) = counter
                    .recipe
                    .as_mut()
                    .ok_or(ResidentEtsFailure::StaleRequest)?
                    .resume(budget);
                if ready {
                    counter.phase = ResidentEtsCounterPhase::Build;
                }
                self.charge_reductions(u32::try_from(work).unwrap_or(u32::MAX));
            }
            ResidentEtsCounterPhase::Build => {
                let counter = self
                    .resident_ets
                    .as_mut()
                    .unwrap()
                    .counter
                    .as_deref_mut()
                    .unwrap();
                let count = counter.fields.len();
                let recipe = counter
                    .recipe
                    .as_ref()
                    .ok_or(ResidentEtsFailure::StaleRequest)?;
                if counter.plan.is_none() {
                    counter.plan = Some(
                        recipe
                            .begin_result_plan(
                                count.checked_add(1).ok_or(ResidentEtsFailure::Allocation)?,
                                count,
                                counter.missing.then_some((
                                    counter.keypos.ok_or(ResidentEtsFailure::StaleRequest)? - 1,
                                    count,
                                )),
                            )
                            .map_err(|_| ResidentEtsFailure::Allocation)?,
                    );
                }
                let (plan, work) = counter
                    .plan
                    .as_mut()
                    .unwrap()
                    .resume(recipe, budget)
                    .map_err(|failure| match failure {
                        selected_ets_counter::CounterFailure::Allocation => {
                            ResidentEtsFailure::Allocation
                        }
                        _ => ResidentEtsFailure::Projection,
                    })?;
                if let Some(plan) = plan {
                    counter.prepared_plan = Some(plan);
                    counter.phase = ResidentEtsCounterPhase::Import;
                }
                self.charge_reductions(u32::try_from(work).unwrap_or(u32::MAX));
            }
            _ => return Err(ResidentEtsFailure::StaleRequest),
        }
        Ok(())
    }

    /// Pin the exact source seats before withdrawing the completed plan.
    ///
    /// The plan remains in its holder until every field and the key are
    /// pinned. A projection refusal therefore leaves it for ordinary holder
    /// cancellation; a final pin-vector reservation refusal resets the plan to
    /// the existing Build retry phase.
    #[doc(hidden)]
    pub fn take_ets_counter_build(
        &mut self,
        request: &ResidentEtsRequest,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    ) -> Result<(Vec<RegionSetPinnedTerm>, PreparedTermBuildPlan), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let (source_count, key) = {
            let holder = self.resident_ets.as_ref().unwrap();
            let key = holder.key_root.ok_or(ResidentEtsFailure::StaleRequest)?;
            let counter = holder
                .counter
                .as_ref()
                .ok_or(ResidentEtsFailure::StaleRequest)?;
            if counter.phase != ResidentEtsCounterPhase::Import || counter.prepared_plan.is_none() {
                return Err(ResidentEtsFailure::StaleRequest);
            }
            (
                counter
                    .fields
                    .len()
                    .checked_add(1)
                    .ok_or(ResidentEtsFailure::Allocation)?,
                key,
            )
        };

        let mut pins = Vec::new();
        if pins.try_reserve_exact(source_count).is_err() {
            // The former final-pin reservation reset the completed plan after
            // withdrawal. Preserve that retry phase and its reduction charges.
            self.retry_ets_counter_build(request)?;
            return Err(ResidentEtsFailure::Allocation);
        }

        let counter = self
            .resident_ets
            .as_ref()
            .unwrap()
            .counter
            .as_ref()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        for source in counter.fields.iter().copied().chain(std::iter::once(key)) {
            let pin = scope
                .with_term_ref(source, |term| {
                    dreamvm_gc::ProcessTermScope::pin_term_ref(&term)
                })
                .map_err(|_| ResidentEtsFailure::Projection)?
                .map_err(|_| ResidentEtsFailure::Projection)?;
            pins.push(pin);
        }

        let counter = self
            .resident_ets
            .as_mut()
            .unwrap()
            .counter
            .as_deref_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        Ok((pins, counter.prepared_plan.take().expect("ready plan")))
    }

    /// Rebuild only a refused numeric import plan, never the arithmetic.
    #[doc(hidden)]
    pub fn retry_ets_counter_build(
        &mut self,
        request: &ResidentEtsRequest,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let counter = self
            .resident_ets
            .as_mut()
            .unwrap()
            .counter
            .as_deref_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        counter.plan = None;
        counter.element_plan = None;
        counter.prepared_plan = None;
        counter.phase = ResidentEtsCounterPhase::Build;
        Ok(())
    }

    /// Root the replacement and answer before preparing any point mutation.
    #[doc(hidden)]
    pub fn finish_ets_counter_build(
        &mut self,
        request: &ResidentEtsRequest,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        result: ProcessWord,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_mut().unwrap();
        let counter = holder
            .counter
            .as_deref_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        if counter.phase != ResidentEtsCounterPhase::Import {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        let mut replacement = result;
        let mut answer = result;
        scope
            .project_tuple_element_into(result, 0, &mut replacement)
            .map_err(|_| ResidentEtsFailure::Projection)?;
        scope
            .project_tuple_element_into(result, 1, &mut answer)
            .map_err(|_| ResidentEtsFailure::Projection)?;
        counter.replacement_root = Some(replacement);
        holder.result_root = Some(answer);
        counter.phase = ResidentEtsCounterPhase::Mutation;
        Ok(())
    }

    /// Retain counter refusal sources for postlease retirement before raising.
    #[doc(hidden)]
    pub fn finish_ets_badarg(
        &mut self,
        request: &ResidentEtsRequest,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        self.withdraw_ets_clear_receipt();
        *self.resident_ets.as_mut().expect("validated holder").stage = ResidentEtsStage::Badarg;
        Ok(())
    }

    /// Commit a prepared counter replacement only after the numeric answer
    /// exists. Rejected mutation sources enter the same postlease cleanup seat.
    #[doc(hidden)]
    pub fn commit_ets_counter(
        &mut self,
        request: &ResidentEtsRequest,
    ) -> Result<ResidentEtsCounterCommitProgress, ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        if self.pending_ets_clear_retirement.is_some() {
            return Ok(ResidentEtsCounterCommitProgress::AwaitingRetirement);
        }
        let holder = self.resident_ets.as_mut().expect("validated holder");
        if !matches!(
            holder.operation,
            ResidentEtsOperation::UpdateCounter
                | ResidentEtsOperation::UpdateCounterDefault
                | ResidentEtsOperation::UpdateElement
                | ResidentEtsOperation::UpdateElementDefault
        ) || holder.counter.is_none()
            || holder.result_root.is_none()
            || !matches!(
                *holder.stage,
                ResidentEtsStage::InsertSources {
                    route: Some(
                        ResidentEtsInsertRoute::HashPrepared { .. }
                            | ResidentEtsInsertRoute::OrderedPrepared { .. }
                    ),
                    key: Some(_),
                    object: Some(_),
                }
            )
        {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        let point_slot = ReservedRetirementBox::try_reserve()?;
        let displaced_slot = ReservedRetirementBox::try_reserve()?;
        let result = holder.result_root.expect("validated answer");
        let ResidentEtsStage::InsertSources { route, key, object } =
            std::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg)
        else {
            unreachable!()
        };
        let mut retirement = ResidentEtsPointRetirement {
            table: None,
            route,
            key,
            object,
        };
        let (table, outcome) = match retirement.route.take().expect("prepared route") {
            ResidentEtsInsertRoute::HashPrepared { table, mutation } => {
                let outcome = match holder.registry.commit_hash_mutation(&table, mutation) {
                    Ok((_, displaced)) => Ok(displaced),
                    Err((mutation, rejection)) => {
                        retirement.route = Some(ResidentEtsInsertRoute::HashPrepared {
                            table: Arc::clone(&table),
                            mutation,
                        });
                        Err(rejection)
                    }
                };
                (table, outcome)
            }
            ResidentEtsInsertRoute::OrderedPrepared { table, mutation } => {
                let outcome = match holder.registry.commit_ordered_mutation(&table, mutation) {
                    Ok((_, displaced)) => Ok(displaced),
                    Err((mutation, rejection)) => {
                        retirement.route = Some(ResidentEtsInsertRoute::OrderedPrepared {
                            table: Arc::clone(&table),
                            mutation,
                        });
                        Err(rejection)
                    }
                };
                (table, outcome)
            }
            _ => unreachable!("prepared route was checked"),
        };
        retirement.table = Some(Arc::clone(&table));
        let mut state = ResidentEtsClearRetirementState::empty();
        state.point = Some(point_slot.fill(retirement));
        self.pending_ets_clear_retirement = Some(ResidentEtsClearRetirementOwner::fill(
            &mut holder.retirement_token,
            state,
        ));
        match outcome {
            Ok(displaced) => {
                self.pending_ets_clear_retirement
                    .as_mut()
                    .expect("cleanup seat")
                    .displaced = Some(displaced_slot.fill(displaced));
                self.finish_ets_result_validated(result);
                Ok(ResidentEtsCounterCommitProgress::Published)
            }
            Err(dreamvm_ets::ResidentEtsClearRejection::StalePublication) => {
                holder.result_root = None;
                holder.candidate_root = None;
                if let Some(counter) = holder.counter.as_deref_mut() {
                    counter.fields.clear();
                    counter.original_integers.clear();
                    counter.no_resize_element = true;
                    counter.immediate_element_updates = true;
                    counter.next_field = 0;
                    counter.recipe = None;
                    counter.plan = None;
                    counter.element_plan = None;
                    counter.element_list = None;
                    counter.element_complete = false;
                    counter.operations_cursor = None;
                    counter.pending_operation = None;
                    counter.replacement_root = None;
                    counter.phase = ResidentEtsCounterPhase::Project;
                    counter.prepared_plan = None;
                    counter.operation_decode = None;
                    counter.field_copy_remaining = None;
                    counter.preparation_work = counter.operation_copy_work;
                }
                *holder.stage = if let Some(ordered) = table.ordered() {
                    ResidentEtsStage::OrderedCandidates {
                        table: Arc::clone(&table),
                        step: ordered.snapshot().query(),
                    }
                } else {
                    ResidentEtsStage::Hash { table }
                };
                Ok(ResidentEtsCounterCommitProgress::Restarted)
            }
            Err(dreamvm_ets::ResidentEtsClearRejection::Missing) => Err(ResidentEtsFailure::Badarg),
            Err(dreamvm_ets::ResidentEtsClearRejection::SystemLimit) => {
                Err(ResidentEtsFailure::Allocation)
            }
            Err(dreamvm_ets::ResidentEtsClearRejection::Invariant) => {
                Err(ResidentEtsFailure::Table)
            }
        }
    }

    /// Borrow the exact recipient before capturing its existing runtime ingress.
    #[doc(hidden)]
    pub fn ets_give_away_recipient(
        &self,
        request: &ResidentEtsRequest,
    ) -> Result<&Pid, ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        match &*self.resident_ets.as_ref().expect("validated holder").stage {
            ResidentEtsStage::GiveAway { receipt, .. } => Ok(receipt.recipient()),
            _ => Err(ResidentEtsFailure::StaleRequest),
        }
    }

    /// Qualify the original recipient before detaching its arbitrary gift.
    /// Table lookup and owner validation have already succeeded. Commit repeats
    /// the liveness check to resolve an exit during bounded gift preparation.
    ///
    /// # Errors
    /// Returns exact request or stage refusal without advancing another call.
    #[doc(hidden)]
    pub fn qualify_ets_give_away_recipient(
        &mut self,
        request: &ResidentEtsRequest,
        recipient_is_live: bool,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        let ResidentEtsStage::GiveAway {
            receipt,
            recipient_qualified,
        } = &mut *holder.stage
        else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        if *recipient_qualified {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        let is_live_local = receipt
            .recipient()
            .local_parts(holder.registry.identity_domain())
            .is_some()
            && recipient_is_live;
        if !is_live_local {
            self.withdraw_ets_clear_receipt();
            let holder = self.resident_ets.as_mut().expect("validated holder");
            holder.endpoint_badarg_cause = None;
            *holder.stage = ResidentEtsStage::Badarg;
        } else if receipt.table().owner() != self.pid {
            self.withdraw_ets_clear_receipt();
            let holder = self.resident_ets.as_mut().expect("validated holder");
            holder.endpoint_badarg_cause = Some("not_owner");
            *holder.stage = ResidentEtsStage::Badarg;
        } else if receipt.recipient() == &self.pid {
            self.withdraw_ets_clear_receipt();
            let holder = self.resident_ets.as_mut().expect("validated holder");
            holder.endpoint_badarg_cause = Some("owner");
            *holder.stage = ResidentEtsStage::Badarg;
        } else {
            *recipient_qualified = true;
        }
        Ok(())
    }

    /// Commit ownership with its admitted result and captured notification lane.
    /// The same original retirement token delivers the gift even if the caller
    /// exits before the ordinary next instruction.
    ///
    /// # Errors
    /// Returns exact request or table invariant refusal without changing another
    /// operation. User target/ownership refusal publishes the normal badarg stage.
    #[doc(hidden)]
    pub fn commit_ets_give_away(
        &mut self,
        request: &ResidentEtsRequest,
        result: ProcessWord,
        publisher: Option<Arc<dyn dreamvm_ets::ResidentEtsOwnerTransferPublisher>>,
        recipient_is_live: impl FnMut(&Pid) -> bool,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let transfer_slot = ReservedRetirementBox::try_reserve()?;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        let ResidentEtsStage::GiveAway { receipt, .. } = &mut *holder.stage else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        let outcome = if publisher.is_some() {
            holder.registry.commit_give_away(receipt, recipient_is_live)
        } else {
            Err(dreamvm_ets::ResidentEtsSetOptionsRejection::Access)
        };
        // The empty slot is preadmitted before commit. Move its receipt first,
        // then retain the captured publisher and accepted notification there.
        self.withdraw_ets_clear_receipt();
        let retirement = self
            .pending_ets_clear_retirement
            .as_mut()
            .expect("withdrawn transfer receipt");
        assert!(retirement.transfer_publisher.is_none());
        retirement.transfer_publisher = publisher;
        match outcome {
            Ok(transfer) => {
                retirement.owner_transfer = Some(transfer_slot.fill(transfer));
                self.finish_ets_result_validated(result);
                Ok(())
            }
            Err(dreamvm_ets::ResidentEtsSetOptionsRejection::Invariant) => {
                Err(ResidentEtsFailure::Table)
            }
            Err(_) => {
                *self.resident_ets.as_mut().expect("validated holder").stage =
                    ResidentEtsStage::Badarg;
                Ok(())
            }
        }
    }

    /// Publish one allocation-complete set or ordered-set insert.
    #[doc(hidden)]
    pub fn commit_ets_insert(
        &mut self,
        request: &ResidentEtsRequest,
    ) -> Result<bool, ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        selected_ets_insert::commit(self.resident_ets.as_mut().expect("validated holder"))
    }

    /// Publish one allocation-complete exact-key bucket removal.
    #[doc(hidden)]
    pub fn commit_ets_delete(
        &mut self,
        request: &ResidentEtsRequest,
    ) -> Result<bool, ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
        let ResidentEtsStage::Delete { route: Some(route) } = old else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        let stale_table = match route {
            ResidentEtsDeleteRoute::HashPrepared { table, mutation } => {
                let hash = table.hash().ok_or(ResidentEtsFailure::Table)?;
                match hash.commit(mutation) {
                    Ok(_) => return Ok(true),
                    Err(failure) => {
                        let (_mutation, rejection) = failure.into_parts();
                        if rejection != dreamvm_ets::ResidentEtsSetCommitRejection::StalePublication
                        {
                            return Err(ResidentEtsFailure::Table);
                        }
                        table
                    }
                }
            }
            ResidentEtsDeleteRoute::OrderedPrepared { table, mutation } => {
                let ordered = table.ordered().ok_or(ResidentEtsFailure::Table)?;
                match ordered.commit(mutation) {
                    Ok(_) => return Ok(true),
                    Err(failure) => {
                        let (_mutation, rejection) = failure.into_parts();
                        if rejection != dreamvm_ets::ResidentEtsOrderedRejection::StalePublication {
                            return Err(ResidentEtsFailure::Table);
                        }
                        table
                    }
                }
            }
            ResidentEtsDeleteRoute::HashRetry { .. } => {
                return Err(ResidentEtsFailure::StaleRequest);
            }
        };
        holder.candidate_root = None;
        *holder.stage = if stale_table.ordered().is_some() {
            let step = stale_table
                .ordered()
                .expect("ordered table kind is stable")
                .snapshot()
                .mutation_query();
            ResidentEtsStage::OrderedCandidates {
                table: stale_table,
                step,
            }
        } else {
            ResidentEtsStage::Hash { table: stale_table }
        };
        Err(ResidentEtsFailure::Retry)
    }

    /// Publish one allocation-complete removal, then expose its retained list.
    #[doc(hidden)]
    pub fn commit_ets_take(
        &mut self,
        request: &ResidentEtsRequest,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let (destination, result) = {
            let holder = self.resident_ets.as_ref().expect("validated holder");
            if holder.operation != ResidentEtsOperation::Take {
                return Err(ResidentEtsFailure::StaleRequest);
            }
            (
                holder.destination,
                holder.result_root.ok_or(ResidentEtsFailure::StaleRequest)?,
            )
        };
        let route = {
            let holder = self.resident_ets.as_mut().expect("validated holder");
            let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
            let ResidentEtsStage::Delete { route: Some(route) } = old else {
                return Err(ResidentEtsFailure::StaleRequest);
            };
            route
        };
        let stale_table = match route {
            ResidentEtsDeleteRoute::HashPrepared { table, mutation } => {
                let hash = table.hash().ok_or(ResidentEtsFailure::Table)?;
                match hash.commit(mutation) {
                    Ok(_) => None,
                    Err(failure) => {
                        let (_mutation, rejection) = failure.into_parts();
                        if rejection != dreamvm_ets::ResidentEtsSetCommitRejection::StalePublication
                        {
                            return Err(ResidentEtsFailure::Table);
                        }
                        Some(table)
                    }
                }
            }
            ResidentEtsDeleteRoute::OrderedPrepared { table, mutation } => {
                let ordered = table.ordered().ok_or(ResidentEtsFailure::Table)?;
                match ordered.commit(mutation) {
                    Ok(_) => None,
                    Err(failure) => {
                        let (_mutation, rejection) = failure.into_parts();
                        if rejection != dreamvm_ets::ResidentEtsOrderedRejection::StalePublication {
                            return Err(ResidentEtsFailure::Table);
                        }
                        Some(table)
                    }
                }
            }
            ResidentEtsDeleteRoute::HashRetry { .. } => {
                return Err(ResidentEtsFailure::StaleRequest);
            }
        };
        if let Some(stale_table) = stale_table {
            let holder = self.resident_ets.as_mut().expect("validated holder");
            holder.candidate_root = None;
            holder.result_root = None;
            *holder.stage = if stale_table.ordered().is_some() {
                let step = stale_table
                    .ordered()
                    .expect("ordered table kind is stable")
                    .snapshot()
                    .mutation_query();
                ResidentEtsStage::OrderedCandidates {
                    table: stale_table,
                    step,
                }
            } else {
                ResidentEtsStage::Hash { table: stale_table }
            };
            return Err(ResidentEtsFailure::Retry);
        }
        *self.prepared_operand_destination_slot(destination) = result;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        holder.candidate_root = None;
        holder.result_root = None;
        *holder.stage = ResidentEtsStage::Ready;
        Ok(())
    }

    /// Publish one imported collision candidate and resume its exact route.
    #[doc(hidden)]
    pub fn finish_ets_candidate_import(
        &mut self,
        request: &ResidentEtsRequest,
        candidate: ProcessWord,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
        let ResidentEtsStage::CandidateImport {
            continuation: Some(continuation),
            owned: None,
            plan: None,
        } = old
        else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        holder.candidate_root = Some(candidate);
        *holder.stage = match continuation {
            ResidentEtsCandidateContinuation::PageRestart => {
                holder.key_root = Some(candidate);
                holder.candidate_root = None;
                let page = holder
                    .pagination
                    .as_mut()
                    .ok_or(ResidentEtsFailure::StaleRequest)?;
                page.ordered_rows = 0;
                // Subsequent batches follow the internal continuation path,
                // while the original public entry MFA and program stay owned.
                page.resumed = true;
                page.seek_complete = false;
                page.endpoint_root_ready = false;
                ResidentEtsStage::FoldStart {
                    table: Arc::clone(&page.table),
                }
            }
            ResidentEtsCandidateContinuation::PageBoundaryEndpoint { cursor } => {
                holder.key_root = Some(candidate);
                holder.candidate_root = None;
                holder
                    .pagination
                    .as_mut()
                    .ok_or(ResidentEtsFailure::StaleRequest)?
                    .endpoint_root_ready = true;
                ResidentEtsStage::FoldCursor { cursor }
            }
            ResidentEtsCandidateContinuation::PageEndpoint { cursor } => {
                holder.key_root = Some(candidate);
                holder.candidate_root = None;
                holder
                    .pagination
                    .as_mut()
                    .ok_or(ResidentEtsFailure::StaleRequest)?
                    .endpoint_root_ready = true;
                ResidentEtsStage::FoldCallback { cursor }
            }
            ResidentEtsCandidateContinuation::PageCompare { cursor } => {
                ResidentEtsStage::PageCompare { cursor }
            }
            ResidentEtsCandidateContinuation::PageBoundsCompare { table } => {
                ResidentEtsStage::PageBoundsCompare { table }
            }
            ResidentEtsCandidateContinuation::PagePattern { table } => {
                holder.key_root = Some(candidate);
                holder.candidate_root = None;
                holder
                    .pagination
                    .as_mut()
                    .ok_or(ResidentEtsFailure::StaleRequest)?
                    .pattern_synthesized = true;
                ResidentEtsStage::MatchPatternDetach { table: Some(table) }
            }
            ResidentEtsCandidateContinuation::Counter { route } => {
                ResidentEtsStage::InsertSources {
                    route: Some(route),
                    key: None,
                    object: None,
                }
            }
            ResidentEtsCandidateContinuation::RawKeys {
                cursor,
                ordered,
                seen_anchor,
                candidate_live,
            } => ResidentEtsStage::RawKeys {
                cursor,
                ordered,
                seen_anchor,
                candidate_live,
            },
            ResidentEtsCandidateContinuation::Hash {
                table,
                route,
                candidate,
                collision_insertion,
            } => ResidentEtsStage::HashCandidates {
                table,
                route,
                candidate,
                collision_insertion,
            },
            ResidentEtsCandidateContinuation::Ordered { table, step } => {
                ResidentEtsStage::OrderedCandidates { table, step }
            }
            ResidentEtsCandidateContinuation::Bag {
                table,
                selected,
                objects,
                candidate,
            } => ResidentEtsStage::BagCandidates {
                table,
                selected,
                objects,
                candidate,
            },
            ResidentEtsCandidateContinuation::Fold { cursor } => {
                ResidentEtsStage::FoldCallback { cursor }
            }
            ResidentEtsCandidateContinuation::SelectDeleteKey => {
                holder.key_root = Some(candidate);
                holder.candidate_root = None;
                let table = Arc::clone(
                    &holder
                        .select_delete
                        .as_ref()
                        .ok_or(ResidentEtsFailure::StaleRequest)?
                        .table,
                );
                if let Some(ordered) = table.ordered() {
                    ResidentEtsStage::OrderedCandidates {
                        table: Arc::clone(&table),
                        step: ordered.snapshot().mutation_query(),
                    }
                } else {
                    ResidentEtsStage::Hash { table }
                }
            }
        };
        Ok(())
    }

    /// Commit one completed object-pattern decision. The table-owned source
    /// survives matching, so the result list retains the exact snapshot
    /// object without copying it through the process heap.
    #[doc(hidden)]
    pub fn finish_ets_match_candidate(
        &mut self,
        request: &ResidentEtsRequest,
        matched: bool,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        self.finish_ets_match_candidate_validated(matched)
    }

    // The dispatcher lends its actual issuing owner before parking it. Every
    // remaining request check is shared with the scheduler's parked-owner path.

    pub(crate) fn finish_ets_match_candidate_in_dispatch(
        &mut self,
        request: &ResidentEtsRequest,
        owner: &ExecutionModuleDispatchBorrow,
        matched: bool,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request_geometry(request, request.owner.same_dispatch_owner(owner))?;
        self.finish_ets_match_candidate_validated(matched)
    }

    fn finish_ets_match_candidate_validated(
        &mut self,
        matched: bool,
    ) -> Result<(), ResidentEtsFailure> {
        let holder = self.resident_ets.as_mut().expect("validated holder");
        if !matches!(
            holder.operation,
            ResidentEtsOperation::MatchObject
                | ResidentEtsOperation::Match
                | ResidentEtsOperation::Select
                | ResidentEtsOperation::SelectReverse
                | ResidentEtsOperation::SelectDelete
                | ResidentEtsOperation::SelectReplace
                | ResidentEtsOperation::SelectCount
                | ResidentEtsOperation::RunMatchSpec
        ) {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        if holder.match_candidate.is_none() {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        if holder.operation == ResidentEtsOperation::SelectCount {
            if holder.match_retirement.is_some() {
                return Err(ResidentEtsFailure::StaleRequest);
            }
            let Some(count) = holder.match_row_count.checked_add(usize::from(matched)) else {
                self.withdraw_ets_clear_receipt();
                *self.resident_ets.as_mut().expect("validated holder").stage =
                    ResidentEtsStage::SystemLimit;
                return Ok(());
            };
            let old = std::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
            let ResidentEtsStage::FoldCallback { cursor } = old else {
                *holder.stage = old;
                return Err(ResidentEtsFailure::StaleRequest);
            };
            holder.match_retirement = holder.match_candidate.take();
            holder.match_row_count = count;
            holder.candidate_root = None;
            *holder.stage = ResidentEtsStage::FoldCursor { cursor };
            return Ok(());
        }
        if matched
            && holder.operation == ResidentEtsOperation::SelectReplace
            && holder.match_retirement.is_none()
        {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        if matched
            && holder.operation != ResidentEtsOperation::Match
            && holder.match_results.len().saturating_add(
                if holder.operation == ResidentEtsOperation::SelectReplace {
                    2
                } else {
                    1
                },
            ) > holder.match_results.capacity()
        {
            return Err(ResidentEtsFailure::Allocation);
        }
        if holder.operation == ResidentEtsOperation::RunMatchSpec {
            if !matches!(*holder.stage, ResidentEtsStage::RunCallback) {
                return Err(ResidentEtsFailure::StaleRequest);
            }
            let candidate = holder.match_candidate.take().expect("checked candidate");
            if matched {
                holder.match_results.push(candidate);
            }
            holder.candidate_root = None;
            *holder.stage = ResidentEtsStage::RunNext;
            return Ok(());
        }
        let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
        let ResidentEtsStage::FoldCallback { cursor } = old else {
            *holder.stage = old;
            return Err(ResidentEtsFailure::StaleRequest);
        };
        let candidate = holder
            .match_candidate
            .take()
            .expect("candidate was checked");
        if let Some(page) = holder.pagination.as_mut() {
            if matched && page.chunked {
                page.overflow_count = page
                    .overflow_count
                    .checked_add(1)
                    .ok_or(ResidentEtsFailure::StaleRequest)?;
            }
            if !page.hash {
                page.ordered_rows = page
                    .ordered_rows
                    .checked_add(1)
                    .filter(|rows| *rows <= 1000)
                    .ok_or(ResidentEtsFailure::StaleRequest)?;
                page.stopped = page.chunked && page.overflow_count == page.chunk_size;
            }
        }
        if matched && holder.operation != ResidentEtsOperation::Match {
            if holder.operation == ResidentEtsOperation::SelectReplace {
                let original = holder
                    .match_retirement
                    .take()
                    .ok_or(ResidentEtsFailure::StaleRequest)?;
                holder.match_results.push(original);
            }
            holder.match_results.push(candidate);
        }
        holder.candidate_root = None;
        if let Some(matcher) = holder.match_evaluation.take()
            && let Some(compiler) = holder.match_object_compile.as_mut()
        {
            let _reused = compiler.recycle_completed_ets_object(matcher.into_inner());
        }
        *holder.stage = ResidentEtsStage::FoldCursor { cursor };
        Ok(())
    }

    /// Project and compare one snapshot object under bounded host-only work.
    /// Both source owners are immutable detached values; this path neither
    /// mutates the table nor lends a process-heap coordinate across yields.
    #[doc(hidden)]
    pub fn advance_ets_match_candidate(
        &mut self,
        request: &ResidentEtsRequest,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        if self.fcalls <= 0 {
            return Ok(());
        }
        let budget = usize::try_from(self.fcalls).unwrap_or(usize::MAX).min(64);
        let holder = self.resident_ets.as_mut().expect("validated holder");
        if !matches!(
            holder.operation,
            ResidentEtsOperation::MatchObject | ResidentEtsOperation::Match
        ) || !matches!(&*holder.stage, ResidentEtsStage::FoldCallback { .. })
        {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        if holder.match_results.len() >= holder.match_results.capacity() {
            holder
                .match_results
                .try_reserve(1)
                .map_err(|_| ResidentEtsFailure::Allocation)?;
        }
        if holder.match_evaluation.is_none() {
            let restart_object_compile = holder
                .match_object_compile
                .as_deref()
                .is_some_and(SelectedTraceMatchCompileWorkspace::is_completed_ets_object);
            if holder.match_object_compile.is_none() || restart_object_compile {
                let source = holder
                    .match_candidate
                    .as_ref()
                    .ok_or(ResidentEtsFailure::StaleRequest)?
                    .clone();
                if let Some(compiler) = holder.match_object_compile.as_mut() {
                    compiler
                        .prepare_next_ets_object(source)
                        .map_err(|_| ResidentEtsFailure::StaleRequest)?;
                } else {
                    let spare = ReservedRetirementBox::try_reserve()?;
                    holder.match_object_compile = Some(SelectedTraceMatchCompileWorkspaceBox(
                        spare.fill(SelectedTraceMatchCompileWorkspace::new_ets_object(source)),
                    ));
                }
            }
            let compiler = holder
                .match_object_compile
                .as_mut()
                .ok_or(ResidentEtsFailure::StaleRequest)?;
            let progress = compiler.resume(budget);
            let charged = match &progress {
                Ok(dreamvm_ets::SelectedTraceMatchCompileProgress::Pending { work_charged })
                | Ok(dreamvm_ets::SelectedTraceMatchCompileProgress::NeedCapacity {
                    work_charged,
                    ..
                })
                | Ok(dreamvm_ets::SelectedTraceMatchCompileProgress::NeedSourceBuild {
                    work_charged,
                })
                | Ok(dreamvm_ets::SelectedTraceMatchCompileProgress::Ready {
                    work_charged, ..
                }) => *work_charged,
                Err(failure) => failure.work_charged,
            };
            self.fcalls = self
                .fcalls
                .saturating_sub(i32::try_from(charged).unwrap_or(i32::MAX));
            match progress {
                Ok(dreamvm_ets::SelectedTraceMatchCompileProgress::NeedSourceBuild { .. }) => {
                    return Err(ResidentEtsFailure::Projection);
                }
                Ok(dreamvm_ets::SelectedTraceMatchCompileProgress::Pending { .. }) => {}
                Ok(dreamvm_ets::SelectedTraceMatchCompileProgress::NeedCapacity {
                    required,
                    ..
                }) => compiler
                    .reserve_capacity(required)
                    .map_err(|rejection| match rejection {
                        dreamvm_ets::SelectedTraceMatchCompileRejection::Storage => {
                            ResidentEtsFailure::Allocation
                        }
                        _ => ResidentEtsFailure::Projection,
                    })?,
                Ok(dreamvm_ets::SelectedTraceMatchCompileProgress::Ready { program, .. }) => {
                    let pattern = holder
                        .match_program
                        .as_ref()
                        .ok_or(ResidentEtsFailure::StaleRequest)?
                        .clone();
                    let eval_spare = ReservedRetirementBox::try_reserve()?;
                    let matcher =
                        dreamvm_ets::SelectedEtsPatternMatchWorkspace::new(pattern, program)
                            .map_err(|_| ResidentEtsFailure::Projection)?;
                    holder.match_evaluation = Some(SelectedEtsPatternMatchWorkspaceBox(
                        eval_spare.fill(matcher),
                    ));
                }
                Err(failure) => {
                    holder.match_object_compile = None;
                    holder.match_candidate = None;
                    *holder.stage = match failure.rejection {
                        dreamvm_ets::SelectedTraceMatchCompileRejection::Storage
                        | dreamvm_ets::SelectedTraceMatchCompileRejection::SystemLimit => {
                            ResidentEtsStage::SystemLimit
                        }
                        _ => return Err(ResidentEtsFailure::Projection),
                    };
                }
            }
            return Ok(());
        }
        let matcher = holder
            .match_evaluation
            .as_mut()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        let progress = matcher
            .resume(budget)
            .map_err(|_| ResidentEtsFailure::Projection)?;
        let charged = match &progress {
            dreamvm_ets::SelectedEtsPatternMatchProgress::Pending { work_charged }
            | dreamvm_ets::SelectedEtsPatternMatchProgress::NeedCapacity { work_charged, .. }
            | dreamvm_ets::SelectedEtsPatternMatchProgress::Ready { work_charged, .. } => {
                *work_charged
            }
        };
        self.fcalls = self
            .fcalls
            .saturating_sub(i32::try_from(charged).unwrap_or(i32::MAX));
        match progress {
            dreamvm_ets::SelectedEtsPatternMatchProgress::Pending { .. } => Ok(()),
            dreamvm_ets::SelectedEtsPatternMatchProgress::NeedCapacity { required, .. } => matcher
                .reserve_capacity(required)
                .map_err(|rejection| match rejection {
                    dreamvm_ets::SelectedEtsPatternMatchRejection::Storage => {
                        ResidentEtsFailure::Allocation
                    }
                    _ => ResidentEtsFailure::Projection,
                }),
            dreamvm_ets::SelectedEtsPatternMatchProgress::Ready { matched, .. } => {
                if matched && holder.operation == ResidentEtsOperation::Match {
                    holder.match_binding_next = Some(0);
                    holder.match_binding_count = 0;
                    Ok(())
                } else {
                    self.finish_ets_match_candidate(request, matched)
                }
            }
        }
    }

    /// Retain the next completed binding's canonical detached node owner.
    #[doc(hidden)]
    pub fn ets_match_binding_source(
        &self,
        request: &ResidentEtsRequest,
    ) -> Result<Option<dreamvm_term::OwnedTermNodeSource>, ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_ref().expect("validated holder");
        if holder.operation != ResidentEtsOperation::Match {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        let variable = holder
            .match_binding_next
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        let matcher = holder
            .match_evaluation
            .as_ref()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        let Some(node) = matcher.binding_node(variable) else {
            return Ok(None);
        };
        matcher
            .object_program()
            .owned_object_node(node)
            .map(Some)
            .ok_or(ResidentEtsFailure::Projection)
    }

    /// Append one canonical binding owner or finish one successful empty row.
    #[doc(hidden)]
    pub fn finish_ets_match_binding(
        &mut self,
        request: &ResidentEtsRequest,
        owned: Option<dreamvm_term::OwnedTerm>,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        if holder.operation != ResidentEtsOperation::Match {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        let variable = holder
            .match_binding_next
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        let matcher = holder
            .match_evaluation
            .as_ref()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        if variable >= matcher.binding_slot_count() {
            if owned.is_some() {
                return Err(ResidentEtsFailure::StaleRequest);
            }
            let row_count = holder
                .match_row_count
                .checked_add(1)
                .ok_or(ResidentEtsFailure::Allocation)?;
            holder
                .match_result_steps
                .try_reserve(2)
                .map_err(|_| ResidentEtsFailure::Allocation)?;
            holder
                .match_result_steps
                .push(ResidentEtsMatchResultStep::Nil);
            holder
                .match_result_steps
                .push(ResidentEtsMatchResultStep::List(holder.match_binding_count));
            holder.match_row_count = row_count;
            holder.match_binding_next = None;
            self.fcalls = self.fcalls.saturating_sub(1);
            return self.finish_ets_match_candidate(request, true);
        }
        if matcher.binding_node(variable).is_some() != owned.is_some() {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        if let Some(owned) = owned {
            holder
                .match_results
                .try_reserve(1)
                .map_err(|_| ResidentEtsFailure::Allocation)?;
            holder
                .match_result_steps
                .try_reserve(1)
                .map_err(|_| ResidentEtsFailure::Allocation)?;
            holder
                .match_result_steps
                .push(ResidentEtsMatchResultStep::Root(holder.match_results.len()));
            holder.match_results.push(owned);
            holder.match_binding_count += 1;
        }
        holder.match_binding_next = Some(variable + 1);
        self.fcalls = self.fcalls.saturating_sub(1);
        Ok(())
    }

    /// Build one ordered page and its ordinary OTP continuation tuple.
    /// The recipe retains only immutable sources; sealing and imports remain
    /// bounded by the existing result session and complete-root transaction.
    fn advance_ets_page_result(
        &mut self,
        request: &ResidentEtsRequest,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        if self
            .resident_ets
            .as_ref()
            .and_then(|holder| holder.pagination.as_ref())
            .is_some_and(|page| page.hash)
        {
            return self.advance_ets_hash_page_result(request);
        }
        if self.fcalls <= 0 {
            return Ok(());
        }
        let budget = usize::try_from(self.fcalls).unwrap_or(usize::MAX).min(64);
        let holder = self.resident_ets.as_mut().expect("validated page holder");
        let page = holder
            .pagination
            .as_ref()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        let root_count = holder.match_results.len();
        let count = page.result_count;
        let ResidentEtsStage::PageResult {
            cursor,
            session,
            next,
        } = &mut *holder.stage
        else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        if cursor.remaining != 0 && !page.stopped {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        let progress = (|| {
            // Every result role is pushed in scan order. The last extra role,
            // when present, is the exact last key rather than a table snapshot.
            if page.overflow_count == 0 && page.exhausted && page.chunked {
                if *next == 0 {
                    let terminal = Atom::known("$end_of_table");
                    let progress = session.apply_bounded(
                        dreamvm_term::SelectedTermBuildStep::Atom(&terminal),
                        budget,
                    )?;
                    return Ok(match progress {
                        dreamvm_term::SelectedTermBuildProgress::Pending { work } => (None, work),
                        dreamvm_term::SelectedTermBuildProgress::Complete { work } => {
                            *next += 1;
                            (None, work)
                        }
                    });
                }
                return session.finish_bounded(budget);
            }
            if *next < count {
                let index = if page.chunked && *next < page.buffered_count {
                    page.buffered_count - 1 - *next
                } else if !page.chunked {
                    count - 1 - *next
                } else {
                    *next
                };
                session.apply_existing_source_root(index)?;
                *next += 1;
                return Ok((None, 1));
            }
            let offset = *next - count;
            let terminal;
            let tid;
            let tid_payload;
            let step = if offset == 0 {
                if !page.chunked {
                    session.apply_existing_source_root(count)?;
                    *next += 1;
                    return Ok((None, 1));
                }
                Some(dreamvm_term::SelectedTermBuildStep::Nil)
            } else if offset == 1 {
                Some(dreamvm_term::SelectedTermBuildStep::List(count))
            } else if !page.chunked {
                None
            } else if page.exhausted {
                match offset {
                    2 => {
                        terminal = Atom::known("$end_of_table");
                        Some(dreamvm_term::SelectedTermBuildStep::Atom(&terminal))
                    }
                    3 => Some(dreamvm_term::SelectedTermBuildStep::Tuple(2)),
                    _ => None,
                }
            } else {
                let (reference, payload) = page
                    .program_reference
                    .as_ref()
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                match offset {
                    2 => {
                        tid = page.table.continuation_tid();
                        tid_payload = tid.payload();
                        Some(dreamvm_term::SelectedTermBuildStep::MagicReference {
                            reference: tid.identity(),
                            payload: &tid_payload,
                        })
                    }
                    3 => {
                        session.apply_existing_source_root(count)?;
                        *next += 1;
                        return Ok((None, 1));
                    }
                    4 if page.end_condition.is_some() => {
                        session.apply_existing_source_root(count + 1)?;
                        *next += 1;
                        return Ok((None, 1));
                    }
                    4 | 7 => Some(dreamvm_term::SelectedTermBuildStep::Nil),
                    5 => Some(dreamvm_term::SelectedTermBuildStep::Small(page.chunk_size)),
                    6 => Some(dreamvm_term::SelectedTermBuildStep::MagicReference {
                        reference,
                        payload,
                    }),
                    8 => Some(dreamvm_term::SelectedTermBuildStep::Small(
                        page.reverse_word,
                    )),
                    9 => Some(dreamvm_term::SelectedTermBuildStep::Small(0)),
                    10 => Some(dreamvm_term::SelectedTermBuildStep::Tuple(8)),
                    11 => Some(dreamvm_term::SelectedTermBuildStep::Tuple(2)),
                    _ => None,
                }
            };
            match step {
                Some(step) => Ok(match session.apply_bounded(step, budget)? {
                    dreamvm_term::SelectedTermBuildProgress::Pending { work } => (None, work),
                    dreamvm_term::SelectedTermBuildProgress::Complete { work } => {
                        *next += 1;
                        (None, work)
                    }
                }),
                None => session.finish_bounded(budget),
            }
        })();
        let (plan, charged) = match progress {
            Ok(progress) => progress,
            Err(failure) => {
                *session =
                    dreamvm_term::SelectedTermBuildSession::with_source_root_count(root_count);
                *next = 0;
                return Err(match failure {
                    RegionSetTermBuildRejection::Allocation => ResidentEtsFailure::Allocation,
                    _ => ResidentEtsFailure::Projection,
                });
            }
        };
        self.fcalls = self
            .fcalls
            .saturating_sub(i32::try_from(charged).unwrap_or(i32::MAX));
        if let Some(plan) = plan {
            let roots = core::mem::take(&mut holder.match_results);
            // Withdraw cursor, program and pagination sources before replacing
            // the stage. Their final owners retire after the resident lease.
            self.withdraw_ets_clear_receipt();
            *self
                .resident_ets
                .as_mut()
                .expect("page holder survives withdrawal")
                .stage = ResidentEtsStage::ResultImport {
                owned: Some(roots),
                plan: Some(plan),
            };
        }
        Ok(())
    }

    // Hash pages stop only at canonical head-slot boundaries. Surplus results
    // stay in the visible tuple6, never in a VM continuation directory.
    fn advance_ets_hash_page_result(
        &mut self,
        request: &ResidentEtsRequest,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        if self.fcalls <= 0 {
            return Ok(());
        }
        let budget = usize::try_from(self.fcalls).unwrap_or(usize::MAX).min(64);
        let holder = self.resident_ets.as_mut().expect("hash page holder");
        let page = holder
            .pagination
            .as_ref()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        let roots = holder.match_results.len();
        let count = page.result_count;
        let page_count = count
            .checked_sub(page.surplus)
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        let scan_count = count
            .checked_sub(page.buffered_count)
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        let source_index = |position: usize| {
            if position < scan_count {
                count - 1 - position
            } else {
                position - scan_count
            }
        };
        let ResidentEtsStage::PageResult {
            cursor,
            session,
            next,
        } = &mut *holder.stage
        else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        if !page.hash || (cursor.remaining != 0 && !page.stopped) {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        let progress = (|| {
            if page.chunked && page.exhausted && count == 0 {
                if *next == 0 {
                    let terminal = Atom::known("$end_of_table");
                    return Ok(
                        match session.apply_bounded(
                            dreamvm_term::SelectedTermBuildStep::Atom(&terminal),
                            budget,
                        )? {
                            dreamvm_term::SelectedTermBuildProgress::Pending { work } => {
                                (None, work)
                            }
                            dreamvm_term::SelectedTermBuildProgress::Complete { work } => {
                                *next += 1;
                                (None, work)
                            }
                        },
                    );
                }
                return session.finish_bounded(budget);
            }
            if *next < page_count {
                session.apply_existing_source_root(source_index(page.surplus + *next))?;
                *next += 1;
                return Ok((None, 1));
            }
            let offset = *next - page_count;
            let terminal;
            let tid;
            let tid_payload;
            let step = if offset == 0 {
                if !page.chunked {
                    session.apply_existing_source_root(count)?;
                    *next += 1;
                    return Ok((None, 1));
                }
                Some(dreamvm_term::SelectedTermBuildStep::Nil)
            } else if offset == 1 {
                Some(dreamvm_term::SelectedTermBuildStep::List(page_count))
            } else if !page.chunked {
                None
            } else if page.exhausted {
                match offset {
                    2 => {
                        terminal = Atom::known("$end_of_table");
                        Some(dreamvm_term::SelectedTermBuildStep::Atom(&terminal))
                    }
                    3 => Some(dreamvm_term::SelectedTermBuildStep::Tuple(2)),
                    _ => None,
                }
            } else {
                let (reference, payload) = page
                    .program_reference
                    .as_ref()
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                match offset {
                    2 => {
                        tid = page.table.continuation_tid();
                        tid_payload = tid.payload();
                        Some(dreamvm_term::SelectedTermBuildStep::MagicReference {
                            reference: tid.identity(),
                            payload: &tid_payload,
                        })
                    }
                    3 => Some(dreamvm_term::SelectedTermBuildStep::Small(
                        if page.slot == 16 {
                            -1
                        } else {
                            page.slot as i64
                        },
                    )),
                    4 => Some(dreamvm_term::SelectedTermBuildStep::Small(page.chunk_size)),
                    5 => Some(dreamvm_term::SelectedTermBuildStep::MagicReference {
                        reference,
                        payload,
                    }),
                    n if n < 6 + page.surplus => {
                        let position = if page.resumed {
                            page.surplus - 1 - (n - 6)
                        } else {
                            n - 6
                        };
                        session.apply_existing_source_root(source_index(position))?;
                        *next += 1;
                        return Ok((None, 1));
                    }
                    n if n == 6 + page.surplus => Some(dreamvm_term::SelectedTermBuildStep::Nil),
                    n if n == 7 + page.surplus => {
                        Some(dreamvm_term::SelectedTermBuildStep::List(page.surplus))
                    }
                    n if n == 8 + page.surplus => Some(dreamvm_term::SelectedTermBuildStep::Small(
                        i64::try_from(page.surplus)
                            .map_err(|_| RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )),
                    n if n == 9 + page.surplus => {
                        Some(dreamvm_term::SelectedTermBuildStep::Tuple(6))
                    }
                    n if n == 10 + page.surplus => {
                        Some(dreamvm_term::SelectedTermBuildStep::Tuple(2))
                    }
                    _ => None,
                }
            };
            match step {
                Some(step) => Ok(match session.apply_bounded(step, budget)? {
                    dreamvm_term::SelectedTermBuildProgress::Pending { work } => (None, work),
                    dreamvm_term::SelectedTermBuildProgress::Complete { work } => {
                        *next += 1;
                        (None, work)
                    }
                }),
                None => session.finish_bounded(budget),
            }
        })();
        let (plan, charged) = match progress {
            Ok(progress) => progress,
            Err(rejection) => {
                *session = dreamvm_term::SelectedTermBuildSession::with_source_root_count(roots);
                *next = 0;
                return Err(if rejection == RegionSetTermBuildRejection::Allocation {
                    ResidentEtsFailure::Allocation
                } else {
                    ResidentEtsFailure::Projection
                });
            }
        };
        self.fcalls = self
            .fcalls
            .saturating_sub(i32::try_from(charged).unwrap_or(i32::MAX));
        if let Some(plan) = plan {
            let roots = core::mem::take(&mut holder.match_results);
            self.withdraw_ets_clear_receipt();
            *self.resident_ets.as_mut().expect("hash page holder").stage =
                ResidentEtsStage::ResultImport {
                    owned: Some(roots),
                    plan: Some(plan),
                };
        }
        Ok(())
    }

    /// Build the nested result list under charged postfix and sealing work.
    #[doc(hidden)]
    pub fn advance_ets_match_result_plan(
        &mut self,
        request: &ResidentEtsRequest,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        if self
            .resident_ets
            .as_ref()
            .is_some_and(|holder| matches!(*holder.stage, ResidentEtsStage::PageResult { .. }))
        {
            return self.advance_ets_page_result(request);
        }
        if self.fcalls <= 0 {
            return Ok(());
        }
        let budget = usize::try_from(self.fcalls).unwrap_or(usize::MAX).min(64);
        let holder = self.resident_ets.as_mut().expect("validated holder");
        let ResidentEtsStage::MatchResultPlan { session, next } = &mut *holder.stage else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        let progress = (|| {
            let step = if holder.operation == ResidentEtsOperation::RunMatchSpec {
                let count = holder.match_results.len();
                if *next < count {
                    Some(ResidentEtsMatchResultStep::Root(*next))
                } else if *next == count {
                    Some(ResidentEtsMatchResultStep::Nil)
                } else if *next == count + 1 {
                    Some(ResidentEtsMatchResultStep::List(count))
                } else {
                    None
                }
            } else {
                holder.match_result_steps.get(*next).copied()
            };
            if let Some(step) = step {
                let work = match step {
                    ResidentEtsMatchResultStep::Root(ordinal) => {
                        session.apply_existing_source_root(ordinal)?;
                        *next += 1;
                        1
                    }
                    ResidentEtsMatchResultStep::Nil | ResidentEtsMatchResultStep::List(_) => {
                        let instruction = match step {
                            ResidentEtsMatchResultStep::Nil => {
                                dreamvm_term::SelectedTermBuildStep::Nil
                            }
                            ResidentEtsMatchResultStep::List(count) => {
                                dreamvm_term::SelectedTermBuildStep::List(count)
                            }
                            ResidentEtsMatchResultStep::Root(_) => {
                                unreachable!("root steps are handled above")
                            }
                        };
                        match session.apply_bounded(instruction, budget)? {
                            dreamvm_term::SelectedTermBuildProgress::Pending { work } => work,
                            dreamvm_term::SelectedTermBuildProgress::Complete { work } => {
                                *next += 1;
                                work
                            }
                        }
                    }
                };
                Ok::<_, RegionSetTermBuildRejection>((None, work))
            } else {
                session.finish_bounded(budget)
            }
        })();
        let (plan, charged) = match progress {
            Ok(progress) => progress,
            Err(failure) => {
                // The immutable recipe and its canonical source cohort survive
                // refusal. A rejected builder must restart rather than reuse
                // partially staged nodes or reachability marks.
                *session = dreamvm_term::SelectedTermBuildSession::with_source_root_count(
                    holder.match_results.len(),
                );
                *next = 0;
                return Err(match failure {
                    RegionSetTermBuildRejection::Allocation => ResidentEtsFailure::Allocation,
                    _ => ResidentEtsFailure::Projection,
                });
            }
        };
        if let Some(plan) = plan {
            let roots = core::mem::take(&mut holder.match_results);
            holder.match_result_steps.clear();
            *holder.stage = ResidentEtsStage::ResultImport {
                owned: Some(roots),
                plan: Some(plan),
            };
        }
        self.fcalls = self
            .fcalls
            .saturating_sub(i32::try_from(charged).unwrap_or(i32::MAX));
        Ok(())
    }

    /// Retain an imported take result until its table removal commits.
    #[doc(hidden)]
    pub fn finish_ets_import_result(
        &mut self,
        request: &ResidentEtsRequest,
        result: ProcessWord,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        if self
            .resident_ets
            .as_ref()
            .is_some_and(|holder| holder.operation == ResidentEtsOperation::RunMatchSpec)
        {
            let holder = self.resident_ets.as_mut().expect("validated holder");
            if !matches!(
                *holder.stage,
                ResidentEtsStage::ResultImport {
                    owned: None,
                    plan: None
                }
            ) {
                return Err(ResidentEtsFailure::StaleRequest);
            }
            holder.result_root = Some(result);
            *holder.stage = ResidentEtsStage::RunAttachNext;
            return Ok(());
        }
        let taking = self
            .resident_ets
            .as_ref()
            .is_some_and(|holder| holder.operation == ResidentEtsOperation::Take);
        if !taking {
            return self.finish_ets_result(request, result);
        }
        let holder = self.resident_ets.as_mut().expect("validated holder");
        let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
        let ResidentEtsStage::TakeResultImport {
            owned: None,
            plan: None,
            route: Some(route),
        } = old
        else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        holder.result_root = Some(result);
        *holder.stage = ResidentEtsStage::Delete { route: Some(route) };
        Ok(())
    }

    pub(crate) fn park_ets_fold_callback(
        &mut self,
    ) -> Result<(ReturnAttachmentBox, [ProcessWord; 3]), ResidentEtsFailure> {
        let holder = self
            .resident_ets
            .as_ref()
            .ok_or(ResidentEtsFailure::StaleRequest)?;
        if !matches!(*holder.stage, ResidentEtsStage::FoldCallback { .. }) {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        if let Some(frame) = self.call_stack.last()
            && frame.return_ip == APPLY_FUN_RETURN_SENTINEL
        {
            let Some(parent) = frame.resident_ets_fold() else {
                return Err(ResidentEtsFailure::StaleRequest);
            };
            if parent.call_depth.checked_add(1) != Some(self.call_stack.len())
                || self
                    .cold
                    .parked_resident_ets_folds
                    .last()
                    .is_none_or(|outer| {
                        outer.generation != parent.generation
                            || !matches!(*outer.stage, ResidentEtsStage::FoldCallback { .. })
                    })
            {
                return Err(ResidentEtsFailure::StaleRequest);
            }
        }
        let sentinel = ResidentEtsFoldSentinel {
            generation: holder.generation,
            call_depth: self.call_stack.len(),
        };
        let roots = [
            holder
                .candidate_root
                .ok_or(ResidentEtsFailure::StaleRequest)?,
            holder
                .fold_acc_root
                .ok_or(ResidentEtsFailure::StaleRequest)?,
            holder
                .fold_fun_root
                .ok_or(ResidentEtsFailure::StaleRequest)?,
        ];
        self.cold
            .try_ensure_mut()
            .ok_or(ResidentEtsFailure::Allocation)?
            .parked_resident_ets_folds
            .try_reserve(1)
            .map_err(|_| ResidentEtsFailure::Allocation)?;
        self.try_reserve_return_frames(1)
            .map_err(|_| ResidentEtsFailure::Allocation)?;
        let mut attachment =
            ReturnAttachmentBox::try_empty().map_err(|_| ResidentEtsFailure::Allocation)?;
        attachment.resident_ets_fold = Some(sentinel);
        let holder = self
            .resident_ets
            .take()
            .expect("the checked fold callback retains its holder");
        self.cold
            .as_mut_opt()
            .expect("reserved cold ETS fold stack")
            .parked_resident_ets_folds
            .push(holder);
        Ok((attachment, roots))
    }

    pub(crate) fn finish_ets_fold_callback(
        &mut self,
        generation: core::num::NonZeroU64,
        result: ProcessWord,
    ) -> Result<(), ResidentEtsFailure> {
        if self.resident_ets.is_some()
            || self
                .cold
                .parked_resident_ets_folds
                .last()
                .is_none_or(|holder| {
                    holder.generation != generation
                        || !matches!(*holder.stage, ResidentEtsStage::FoldCallback { .. })
                })
        {
            return Err(ResidentEtsFailure::StaleRequest);
        }
        let mut holder = self
            .cold
            .as_mut_opt()
            .and_then(|cold| cold.parked_resident_ets_folds.pop())
            .expect("a validated fold generation retains its parked holder");
        let old = core::mem::replace(&mut *holder.stage, ResidentEtsStage::Badarg);
        let ResidentEtsStage::FoldCallback { cursor } = old else {
            return Err(ResidentEtsFailure::StaleRequest);
        };
        holder.fold_acc_root = Some(result);
        holder.candidate_root = None;
        *holder.stage = ResidentEtsStage::FoldCursor { cursor };
        let export_arity = holder.export_arity;
        self.ip = holder.resume_ip;
        self.resident_ets = holder;
        // The callback changed the running X prefix. The restored ETS holder
        // owns the original call before any same-IP stop can service signals.
        self.record_saved_otp_argument_register_count(export_arity as usize);
        Ok(())
    }

    /// Publish one lookup or membership result at its reserved destination.
    #[doc(hidden)]
    pub fn finish_ets_result(
        &mut self,
        request: &ResidentEtsRequest,
        result: ProcessWord,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request(request)?;
        self.finish_ets_result_validated(result);
        Ok(())
    }

    // Active dispatch lends the issuing owner; all other geometry checks remain
    // identical to the scheduler's parked-owner result settlement.
    pub(crate) fn finish_ets_result_in_dispatch(
        &mut self,
        request: &ResidentEtsRequest,
        owner: &ExecutionModuleDispatchBorrow,
        result: ProcessWord,
    ) -> Result<(), ResidentEtsFailure> {
        self.validate_ets_request_geometry(request, request.owner.same_dispatch_owner(owner))?;
        self.finish_ets_result_validated(result);
        Ok(())
    }

    pub(crate) fn finish_ets_result_validated(&mut self, result: ProcessWord) {
        if self.resident_ets.as_ref().is_some_and(|holder| {
            matches!(
                holder.operation,
                ResidentEtsOperation::RawFirst
                    | ResidentEtsOperation::RawLast
                    | ResidentEtsOperation::RawNext
                    | ResidentEtsOperation::RawPrevious
            )
        }) {
            self.withdraw_ets_clear_receipt();
        }
        let destination = self
            .resident_ets
            .as_ref()
            .expect("validated holder")
            .destination;
        *self.prepared_operand_destination_slot(destination) = result;
        let holder = self.resident_ets.as_mut().expect("validated holder");
        holder.candidate_root = None;
        *holder.stage = ResidentEtsStage::Ready;
    }
}

#[cfg(test)]
mod retirement_layout_tests {
    use super::ResidentEtsClearRetirementState;
    use crate::resident_owner_transfer::custody::ResidentEtsClearRetirementStateOwnerFlight;

    #[test]
    fn ets_clear_retirement_state_and_flight_stay_compact() {
        let state_size = core::mem::size_of::<ResidentEtsClearRetirementState>();
        let flight_size = core::mem::size_of::<ResidentEtsClearRetirementStateOwnerFlight>();
        assert!(state_size <= 256);
        assert!(flight_size <= 256);
    }
}
