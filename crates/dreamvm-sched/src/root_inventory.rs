//! The scheduler's single process-GC root schema.
//!
//! Running, hibernate/0, hibernate/3, and taskless collection select typed
//! lifecycle scopes and then walk this one schema. An immutable plan declares
//! exact category dispositions before one mutable enumeration fills a
//! representation-neutral seal. The default collector consumes verified
//! `Term` slots through [`dreamvm_gc::Rootset`]. The selected migration admits
//! every `ExecutionWord` through the process RegionSet before exposing that
//! same collector surface. The poison diagnostic reuses the provider schema.
//! No caller maintains a parallel field list.

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_gc::ProcessHeap;
use dreamvm_gc::Rootset;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_gc::{ProcessRegionPostCollection, ProcessRegionRootAdmission};
use dreamvm_interp::{
    HibernateContinuation, InterpreterExecutionRootCounts, InterpreterExecutionRootLifecycle,
    InterpreterExecutionRootRole, InterpreterRootAuthorities, LatencyPolicy,
    Process as InterpreterProcess, PublicCallRootAuthority,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_interp::{
    LexicalSemanticRootAdmission, MapUpdateSemanticRootAdmission,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::{
    DetachedProcessRootAuthority, Inbox, InboxFragmentRootAuthority, InboxRootKind,
    OpaqueProcessRootAuthority, ProcessRareState, SeqTraceToken,
};
use dreamvm_process::{
    OutboundDistributionRootAuthority, Process, ProcessStateDetachedRootAuthority,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_process::{ProcessExecutionRootKind, ProcessSelectedExecutionRootCensus};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::ExecutionWord as RootWord;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::Term as RootWord;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{
    PreparedMapUpdateCandidateSemanticWorkspace, RegionRootValidationRejection, TermBuildRootMap,
    TermBuildRootMapRejection,
};
use dreamvm_timer::TimerRootAuthority;

use crate::process_kernel::{
    BeamResidentRootAuthorities, TaskNativeOwnerAuthority, TasklessNativeOwnerAuthority,
    TasklessResidentRootAuthorities,
};
#[cfg(feature = "term-heap-kernel-migration")]
use crate::process_kernel::{RustHostNativeOwnerAuthority, RustHostResidentRootAuthorities};
#[cfg(feature = "term-heap-kernel-migration")]
use crate::resident_store::RustHostResidentStoreRootAuthority;
use crate::resident_store::{BeamResidentStoreRootAuthority, TasklessResidentStoreRootAuthority};
use crate::task::{TaskDetachedRootAuthority, TaskGcRootParts};

/// Lifecycle whose root policy produced a report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RootLifecycle {
    /// Ordinary interpreter slot boundary.
    Running,
    /// `erlang:hibernate/0`, which retains its caller continuation.
    Hibernate0,
    /// `erlang:hibernate/3`, which retains only the replacement MFA.
    Hibernate3,
    /// Process record with no interpreter task.
    Taskless,
    /// Process record owned by one exact opaque Rust host attachment.
    #[cfg(feature = "term-heap-kernel-migration")]
    RustHost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RootCategoryDisposition {
    MutableSlots,
    TypedZero,
}

macro_rules! define_root_categories {
    ($($category:ident => ($disposition:ident, $name:literal)),+ $(,)?) => {
        /// Semantic owner of one mutable process-heap term slot.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        #[repr(usize)]
        pub(crate) enum RootCategory {
            $($category),+
        }

        impl RootCategory {
            // Cardinality and enumeration share this declaration, but COUNT
            // does not derive from ALL. Adding a category therefore changes
            // the array type and cannot leave an undersized backing table.
            const COUNT: usize = 0 $(+ define_root_categories!(@one $category))+;

            pub(crate) const ALL: [Self; Self::COUNT] = [$(Self::$category),+];

            const fn index(self) -> usize {
                self as usize
            }

            const fn disposition(self) -> RootCategoryDisposition {
                match self {
                    $(Self::$category => RootCategoryDisposition::$disposition),+
                }
            }

            #[cfg(feature = "unsafe-arena")]
            pub(crate) const fn name(self) -> &'static str {
                match self {
                    $(Self::$category => $name),+
                }
            }
        }
    };
    (@one $category:ident) => {
        1usize
    };
}

define_root_categories! {
    XRegister => (MutableSlots, "x_register"),
    YStack => (MutableSlots, "y_stack"),
    ProcessDictionaryKey => (MutableSlots, "process_dictionary_key"),
    ProcessDictionaryValue => (MutableSlots, "process_dictionary_value"),
    CaughtStacktrace => (MutableSlots, "caught_stacktrace"),
    CaughtCatchValue => (MutableSlots, "caught_catch_value"),
    Exception => (MutableSlots, "exception"),
    PendingApply => (MutableSlots, "pending_apply"),
    ModuleActivationRetry => (MutableSlots, "module_activation_retry"),
    YieldingBif => (MutableSlots, "yielding_bif"),
    ResidentOperand => (MutableSlots, "resident_operand"),
    ResidentSelectVal => (MutableSlots, "resident_select_val"),
    ResidentGetMapElementsSource => (MutableSlots, "resident_get_map_elements_source"),
    ResidentMapUpdate => (MutableSlots, "resident_map_update"),
    ResidentSendDetach => (MutableSlots, "resident_send_detach"),
    ResidentSendOptions => (MutableSlots, "resident_send_options"),
    ResidentPersistentTermDetach => (MutableSlots, "resident_persistent_term_detach"),
    ResidentTracePatternDetach => (MutableSlots, "resident_trace_pattern_detach"),
    ResidentCallTraceSource => (MutableSlots, "resident_call_trace_source"),
    ResidentLexicalSemantic => (MutableSlots, "resident_lexical_semantic"),
    ResidentNifInit => (MutableSlots, "resident_nif_init"),
    ResidentEts => (MutableSlots, "resident_ets"),
    ResidentWritableConstruction => (MutableSlots, "resident_writable_construction"),
    ResidentPutRecord => (MutableSlots, "resident_put_record"),
    ResidentModuleInfo => (MutableSlots, "resident_module_info"),
    ResidentStatelessBif => (MutableSlots, "resident_stateless_bif"),
    ResidentIntrospectSource => (MutableSlots, "resident_introspect_source"),
    ResidentProcessSendDetach => (MutableSlots, "resident_process_send_detach"),
    ResidentNativeMailboxDetach => (MutableSlots, "resident_native_mailbox_detach"),
    ResidentMailboxAwaitMessage => (MutableSlots, "resident_mailbox_await_message"),
    ResidentSignalFold => (MutableSlots, "resident_signal_fold"),
    ActiveSeqTraceLabel => (MutableSlots, "active_seq_trace_label"),
    InboxMessage => (MutableSlots, "inbox_message"),
    InboxSeqTraceLabel => (MutableSlots, "inbox_seq_trace_label"),
    InboxSignalExitReason => (MutableSlots, "inbox_signal_exit_reason"),
    InboxSignalSeqTraceLabel => (MutableSlots, "inbox_signal_seq_trace_label"),
    InboxSignalDownTag => (MutableSlots, "inbox_signal_down_tag"),
    InboxSignalDownReason => (MutableSlots, "inbox_signal_down_reason"),
    InboxSignalSystemTaskRequestId => (MutableSlots, "inbox_signal_system_task_request_id"),
    PendingSystemGcRequestId => (MutableSlots, "pending_system_gc_request_id"),
    PendingSystemCodeCheckRequestId => (MutableSlots, "pending_system_code_check_request_id"),
    InboxSignalAliasMessage => (MutableSlots, "inbox_signal_alias_message"),
    InboxSignalAliasSeqTraceLabel => (MutableSlots, "inbox_signal_alias_seq_trace_label"),
    DeferredMessage => (MutableSlots, "deferred_message"),
    IoOption => (MutableSlots, "io_option"),
    PendingOwnerExitReason => (MutableSlots, "pending_owner_exit_reason"),
    OpaqueTrapCapture => (TypedZero, "opaque_trap_capture"),
    OpaqueMailboxAwaitCapture => (TypedZero, "opaque_mailbox_await_capture"),
    DetachedProcessBoundary => (TypedZero, "detached_process_boundary"),
    OutboundDistribution => (TypedZero, "outbound_distribution"),
    TimerPayload => (TypedZero, "timer_payload"),
    PublicCall => (TypedZero, "public_call"),
    AttachedFragment => (TypedZero, "attached_fragment"),
    SchedulerTaskBoundary => (TypedZero, "scheduler_task_boundary"),
    NativeFiberResume => (TypedZero, "native_fiber_resume"),
    OpaqueNativeExecutionOwner => (TypedZero, "opaque_native_execution_owner"),
}

const fn selected_root_category_disposition(category: RootCategory) -> RootCategoryDisposition {
    category.disposition()
}

/// Exact category counts produced by one schema traversal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RootCategoryCounts {
    slots: [usize; RootCategory::COUNT],
    zero_contracts: [bool; RootCategory::COUNT],
    classified: [bool; RootCategory::COUNT],
}

impl Default for RootCategoryCounts {
    fn default() -> Self {
        Self {
            slots: [0; RootCategory::COUNT],
            zero_contracts: [false; RootCategory::COUNT],
            classified: [false; RootCategory::COUNT],
        }
    }
}

impl RootCategoryCounts {
    fn classify_slots(&mut self, category: RootCategory) {
        let index = category.index();
        assert!(
            !self.classified[index],
            "process GC root category classified more than once"
        );
        self.classified[index] = true;
    }

    fn record(&mut self, category: RootCategory) {
        self.record_n(category, 1);
    }

    fn record_n(&mut self, category: RootCategory, amount: usize) {
        let index = category.index();
        assert!(
            self.classified[index] && !self.zero_contracts[index],
            "mutable root count requires a classified slot category"
        );
        let count = &mut self.slots[index];
        *count = count
            .checked_add(amount)
            .expect("process GC root category count overflow");
    }

    fn classify_zero(&mut self, category: RootCategory) {
        let index = category.index();
        assert!(
            !self.classified[index],
            "process GC root category classified more than once"
        );
        self.classified[index] = true;
        self.zero_contracts[index] = true;
    }

    fn set_slot_count(&mut self, category: RootCategory, amount: usize) {
        let index = category.index();
        assert!(
            self.classified[index] && !self.zero_contracts[index],
            "mutable root count requires a classified slot category"
        );
        self.slots[index] = amount;
    }

    pub(crate) const fn get(self, category: RootCategory) -> usize {
        self.slots[category.index()]
    }

    pub(crate) fn total(self) -> usize {
        self.slots.iter().copied().fold(0usize, |total, count| {
            total
                .checked_add(count)
                .expect("process GC total root count overflow")
        })
    }

    #[cfg(test)]
    pub(crate) const fn has_zero_contract(self, category: RootCategory) -> bool {
        self.zero_contracts[category.index()]
    }

    #[cfg(test)]
    pub(crate) const fn is_classified(self, category: RootCategory) -> bool {
        self.classified[category.index()]
    }
}

/// Exact category-major subrange in one verified mutable-slot seal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct RootCategoryRange {
    start: usize,
    len: usize,
}

impl RootCategoryRange {
    #[cfg(test)]
    const fn start(self) -> usize {
        self.start
    }

    #[cfg(test)]
    const fn len(self) -> usize {
        self.len
    }
}

/// Verified category-major ranges for one root enumeration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RootCategoryRanges {
    ranges: [RootCategoryRange; RootCategory::COUNT],
}

impl RootCategoryRanges {
    #[cfg(test)]
    const fn get(self, category: RootCategory) -> RootCategoryRange {
        self.ranges[category.index()]
    }
}

/// Structural work performed by one typed root-category seal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RootSealObservation {
    enumerations: usize,
    placed_slots: usize,
    retained_zero_categories: usize,
    inbox_front_slots: usize,
    inbox_back_slots: usize,
}

impl RootSealObservation {
    #[cfg(any(test, feature = "test-observability"))]
    pub(crate) const fn enumerations(self) -> usize {
        self.enumerations
    }

    #[cfg(any(test, feature = "test-observability"))]
    pub(crate) const fn placed_slots(self) -> usize {
        self.placed_slots
    }

    #[cfg(any(test, feature = "test-observability"))]
    pub(crate) const fn retained_zero_categories(self) -> usize {
        self.retained_zero_categories
    }

    #[cfg(any(test, feature = "test-observability"))]
    pub(crate) const fn inbox_front_slots(self) -> usize {
        self.inbox_front_slots
    }

    #[cfg(any(test, feature = "test-observability"))]
    pub(crate) const fn inbox_back_slots(self) -> usize {
        self.inbox_back_slots
    }
}

/// Category and examined-extent report from one root traversal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RootReport {
    lifecycle: RootLifecycle,
    counts: RootCategoryCounts,
    x_extent: usize,
    y_extent: usize,
    seal: RootSealObservation,
}

impl RootReport {
    #[cfg(test)]
    pub(crate) const fn lifecycle(self) -> RootLifecycle {
        self.lifecycle
    }

    #[cfg(any(test, feature = "test-observability"))]
    pub(crate) const fn counts(self) -> RootCategoryCounts {
        self.counts
    }

    #[cfg(any(test, feature = "test-observability"))]
    pub(crate) const fn x_extent(self) -> usize {
        self.x_extent
    }

    #[cfg(any(test, feature = "test-observability"))]
    pub(crate) const fn y_extent(self) -> usize {
        self.y_extent
    }

    #[cfg(any(test, feature = "test-observability"))]
    pub(crate) const fn seal(self) -> RootSealObservation {
        self.seal
    }
}

trait RootSink<'roots, Word> {
    fn root(&mut self, category: RootCategory, slot: &'roots mut Word);
}

/// Representation-neutral placement seal for one mutable provider traversal.
///
/// The seal reserves one flat slot allocation from immutable declarations,
/// routes an interleaved provider enumeration into category-major ranges, and
/// refuses to expose the allocation until every slot and zero disposition is
/// verified. The current instantiation uses [`Term`]. Slice 5b can instantiate
/// the same seal with `ExecutionWord` without changing the provider contract.
struct RootCategorySeal<'roots, Word> {
    plan: RootCountPlan,
    slots: Vec<Option<&'roots mut Word>>,
    starts: [usize; RootCategory::COUNT],
    observed: [usize; RootCategory::COUNT],
    inbox_start: usize,
    inbox_end: usize,
    error: Option<RootInventoryError>,
}

struct VerifiedRootCategorySeal<'roots, Word> {
    slots: Vec<Option<&'roots mut Word>>,
    ranges: RootCategoryRanges,
    report: RootReport,
}

/// Adapter from the verified semantic seal to the collector rootset.
///
/// Both word representations consume the same verified category seal. No
/// scheduler caller can bypass category verification by constructing a
/// rootset directly.
pub(crate) struct CollectorRootsetAdapter<'roots> {
    roots: Rootset<'roots>,
}

impl<'roots> CollectorRootsetAdapter<'roots> {
    fn from_verified(
        seal: VerifiedRootCategorySeal<'roots, RootWord>,
    ) -> (Self, RootCategoryRanges, RootReport) {
        let VerifiedRootCategorySeal {
            slots,
            ranges,
            report,
        } = seal;
        let roots = match Rootset::from_complete_slots(slots) {
            Some(roots) => roots,
            None => unreachable!("a verified category seal cannot contain an empty slot"),
        };
        (Self { roots }, ranges, report)
    }

    pub(crate) fn rootset_mut(&mut self) -> &mut Rootset<'roots> {
        &mut self.roots
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn into_rootset(self) -> Rootset<'roots> {
        self.roots
    }

    #[cfg(not(feature = "unsafe-arena"))]
    pub(crate) fn rootset(&self) -> &Rootset<'roots> {
        &self.roots
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
struct ProcessRootScope<'roots> {
    inbox: &'roots mut Inbox,
    active_seq_trace_token: &'roots mut Option<SeqTraceToken>,
    rare: &'roots mut Option<Box<ProcessRareState>>,
    opaque: OpaqueProcessRootAuthority<'roots>,
    detached: DetachedProcessRootAuthority,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct ProcessRootScope<'roots> {
    process: &'roots mut Process,
}

struct TableZeroRoots<'scope> {
    store_detached: StoreZeroRoots<'scope>,
    state_detached: ProcessStateDetachedRootAuthority,
    outbound_distribution: OutboundDistributionRootAuthority,
    timer_payloads: TimerRootAuthority,
}

enum StoreZeroRoots<'scope> {
    Beam(BeamResidentStoreRootAuthority<'scope>),
    Taskless(TasklessResidentStoreRootAuthority<'scope>),
    #[cfg(feature = "term-heap-kernel-migration")]
    RustHost(RustHostResidentStoreRootAuthority<'scope>),
}

impl StoreZeroRoots<'_> {
    fn retain(&self) {
        match self {
            Self::Beam(authority) => authority.retain(),
            Self::Taskless(authority) => authority.retain(),
            #[cfg(feature = "term-heap-kernel-migration")]
            Self::RustHost(authority) => authority.retain(),
        }
    }
}

struct InterpreterZeroRoots<'roots> {
    public_call: PublicCallRootAuthority,
    task: &'roots TaskDetachedRootAuthority,
    native_owner: TaskNativeOwnerAuthority<'roots>,
}

struct MapUpdatePostCollectionAuthority<'roots> {
    #[cfg(feature = "term-heap-kernel-migration")]
    update_generation: u64,
    #[cfg(feature = "term-heap-kernel-migration")]
    roots_len: usize,
    #[cfg(feature = "term-heap-kernel-migration")]
    semantic_roots_len: usize,
    #[cfg(feature = "term-heap-kernel-migration")]
    workspace: &'roots mut PreparedMapUpdateCandidateSemanticWorkspace,
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    _marker: core::marker::PhantomData<&'roots mut ()>,
}

struct MapQueryPostCollectionAuthority<'roots> {
    #[cfg(feature = "term-heap-kernel-migration")]
    update_generation: u64,
    #[cfg(feature = "term-heap-kernel-migration")]
    roots_len: usize,
    #[cfg(feature = "term-heap-kernel-migration")]
    semantic_roots_len: usize,
    #[cfg(feature = "term-heap-kernel-migration")]
    workspace: &'roots mut PreparedMapUpdateCandidateSemanticWorkspace,
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    _marker: core::marker::PhantomData<&'roots mut ()>,
}

struct LexicalSemanticPostCollectionAuthority<'roots> {
    #[cfg(feature = "term-heap-kernel-migration")]
    update_generation: u64,
    #[cfg(feature = "term-heap-kernel-migration")]
    roots_len: usize,
    #[cfg(feature = "term-heap-kernel-migration")]
    semantic_roots_len: usize,
    #[cfg(feature = "term-heap-kernel-migration")]
    workspace: &'roots mut PreparedMapUpdateCandidateSemanticWorkspace,
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    _marker: core::marker::PhantomData<&'roots mut ()>,
}

#[cfg(feature = "term-heap-kernel-migration")]
type YieldingMapSnapshotPostCollectionAuthority<'roots> =
    dreamvm_gc::ProcessRegionYieldingMapSnapshotPostCollection<'roots>;

#[cfg(feature = "term-heap-kernel-migration")]
type YieldingSemanticPairPostCollectionAuthority<'roots> =
    dreamvm_gc::ProcessRegionYieldingSemanticPairPostCollection<'roots>;

#[cfg(not(feature = "term-heap-kernel-migration"))]
struct YieldingMapSnapshotPostCollectionAuthority<'roots> {
    _marker: core::marker::PhantomData<&'roots mut ()>,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
struct YieldingSemanticPairPostCollectionAuthority<'roots> {
    _marker: core::marker::PhantomData<&'roots mut ()>,
}

type ExecutionPostCollectionAuthorities<'roots> = (
    Option<MapUpdatePostCollectionAuthority<'roots>>,
    Option<MapQueryPostCollectionAuthority<'roots>>,
    Option<LexicalSemanticPostCollectionAuthority<'roots>>,
    Vec<YieldingMapSnapshotPostCollectionAuthority<'roots>>,
    Option<YieldingSemanticPairPostCollectionAuthority<'roots>>,
);

impl<'scope> From<BeamResidentRootAuthorities<'scope>> for TableZeroRoots<'scope> {
    fn from(authorities: BeamResidentRootAuthorities<'scope>) -> Self {
        let BeamResidentRootAuthorities { state, store } = authorities;
        let (state_detached, outbound_distribution, timer_payloads) = state.into_parts();
        Self {
            store_detached: StoreZeroRoots::Beam(store),
            state_detached,
            outbound_distribution,
            timer_payloads,
        }
    }
}

impl<'scope> From<TasklessResidentRootAuthorities<'scope>> for TableZeroRoots<'scope> {
    fn from(authorities: TasklessResidentRootAuthorities<'scope>) -> Self {
        let TasklessResidentRootAuthorities { state, store } = authorities;
        let (state_detached, outbound_distribution, timer_payloads) = state.into_parts();
        Self {
            store_detached: StoreZeroRoots::Taskless(store),
            state_detached,
            outbound_distribution,
            timer_payloads,
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl<'scope> From<RustHostResidentRootAuthorities<'scope>> for TableZeroRoots<'scope> {
    fn from(authorities: RustHostResidentRootAuthorities<'scope>) -> Self {
        let RustHostResidentRootAuthorities { state, store } = authorities;
        let (state_detached, outbound_distribution, timer_payloads) = state.into_parts();
        Self {
            store_detached: StoreZeroRoots::RustHost(store),
            state_detached,
            outbound_distribution,
            timer_payloads,
        }
    }
}

impl TableZeroRoots<'_> {
    fn classify(&self, categories: &mut RootZeroCategorySet) {
        let Self {
            store_detached,
            state_detached,
            outbound_distribution,
            timer_payloads,
        } = self;
        let _: &StoreZeroRoots<'_> = store_detached;
        let _: &ProcessStateDetachedRootAuthority = state_detached;
        let _: &OutboundDistributionRootAuthority = outbound_distribution;
        let _: &TimerRootAuthority = timer_payloads;
        store_detached.retain();
        state_detached.retain();
        outbound_distribution.retain();
        timer_payloads.retain();
        // Both detached owners establish one semantic boundary category.
        categories.insert(RootCategory::DetachedProcessBoundary);
        categories.insert(RootCategory::OutboundDistribution);
        categories.insert(RootCategory::TimerPayload);
    }
}

impl<'roots> InterpreterZeroRoots<'roots> {
    fn new(
        authorities: InterpreterRootAuthorities,
        task: &'roots TaskDetachedRootAuthority,
        native_owner: TaskNativeOwnerAuthority<'roots>,
    ) -> Self {
        let public_call = authorities.into_public_call();
        Self {
            public_call,
            task,
            native_owner,
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
struct ProcessZeroRoots<'roots> {
    opaque: OpaqueProcessRootAuthority<'roots>,
    detached: DetachedProcessRootAuthority,
    attached_fragment: InboxFragmentRootAuthority,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct ProcessZeroRoots {
    complete: ProcessSelectedExecutionRootCensus,
}

enum ExecutionZeroRoots<'roots> {
    Interpreter(InterpreterZeroRoots<'roots>),
    Taskless(TasklessNativeOwnerAuthority<'roots>),
    #[cfg(feature = "term-heap-kernel-migration")]
    RustHost(RustHostNativeOwnerAuthority<'roots>),
}

/// Typed zero-root proofs retained for the complete collector borrow.
///
/// These values are deliberately not acknowledged and discarded during
/// enumeration. Their owner borrows remain live beside the mutable slots until
/// the inventory and collector view are dropped.
pub(crate) struct RetainedZeroRoots<'roots> {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    process: ProcessZeroRoots<'roots>,
    #[cfg(feature = "term-heap-kernel-migration")]
    process: ProcessZeroRoots,
    execution: ExecutionZeroRoots<'roots>,
    table: TableZeroRoots<'roots>,
    #[cfg(feature = "term-heap-kernel-migration")]
    map_update_post_collection: Option<MapUpdatePostCollectionAuthority<'roots>>,
    #[cfg(feature = "term-heap-kernel-migration")]
    map_query_post_collection: Option<MapQueryPostCollectionAuthority<'roots>>,
    #[cfg(feature = "term-heap-kernel-migration")]
    lexical_semantic_post_collection: Option<LexicalSemanticPostCollectionAuthority<'roots>>,
    #[cfg(feature = "term-heap-kernel-migration")]
    yielding_map_snapshot_post_collection: Vec<YieldingMapSnapshotPostCollectionAuthority<'roots>>,
    #[cfg(feature = "term-heap-kernel-migration")]
    yielding_semantic_pair_post_collection:
        Option<YieldingSemanticPairPostCollectionAuthority<'roots>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RootZeroCategorySet {
    categories: [bool; RootCategory::COUNT],
}

impl RootZeroCategorySet {
    fn empty() -> Self {
        Self {
            categories: [false; RootCategory::COUNT],
        }
    }

    fn insert(&mut self, category: RootCategory) {
        let present = &mut self.categories[category.index()];
        assert!(!*present, "zero-root category classified more than once");
        *present = true;
    }

    const fn contains(self, category: RootCategory) -> bool {
        self.categories[category.index()]
    }

    fn len(self) -> usize {
        self.categories.iter().filter(|present| **present).count()
    }

    #[cfg(test)]
    fn current_contract() -> Self {
        let mut categories = Self::empty();
        for category in RootCategory::ALL {
            if selected_root_category_disposition(category) == RootCategoryDisposition::TypedZero {
                categories.insert(category);
            }
        }
        categories
    }
}

impl RetainedZeroRoots<'_> {
    fn categories(&self) -> RootZeroCategorySet {
        let mut categories = RootZeroCategorySet::empty();
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let ProcessZeroRoots {
            opaque,
            detached: process_detached,
            attached_fragment,
        } = &self.process;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            let _: &OpaqueProcessRootAuthority<'_> = opaque;
            let _: &DetachedProcessRootAuthority = process_detached;
            let _: &InboxFragmentRootAuthority = attached_fragment;
            opaque.retain_current_owning_contract();
            process_detached.retain();
            attached_fragment.retain();
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            let ProcessZeroRoots { complete } = &self.process;
            complete.retain_selected();
        }
        categories.insert(RootCategory::OpaqueTrapCapture);
        categories.insert(RootCategory::OpaqueMailboxAwaitCapture);
        categories.insert(RootCategory::AttachedFragment);

        match &self.execution {
            ExecutionZeroRoots::Interpreter(zero) => {
                let InterpreterZeroRoots {
                    public_call,
                    task,
                    native_owner,
                } = zero;
                let _: &PublicCallRootAuthority = public_call;
                let _: &&TaskDetachedRootAuthority = task;
                let _: &TaskNativeOwnerAuthority<'_> = native_owner;
                public_call.retain();
                task.retain();
                native_owner.retain();
                categories.insert(RootCategory::PublicCall);
                categories.insert(RootCategory::SchedulerTaskBoundary);
                categories.insert(RootCategory::NativeFiberResume);
                categories.insert(RootCategory::OpaqueNativeExecutionOwner);

            }
            ExecutionZeroRoots::Taskless(native_owner) => {
                let _: &TasklessNativeOwnerAuthority<'_> = native_owner;
                native_owner.retain();
                // With no interpreter task, public-call, statepoint, and task
                // storage are impossible by the typed lifecycle variant.
                categories.insert(RootCategory::PublicCall);
                categories.insert(RootCategory::SchedulerTaskBoundary);
                categories.insert(RootCategory::NativeFiberResume);
                categories.insert(RootCategory::OpaqueNativeExecutionOwner);

            }
            #[cfg(feature = "term-heap-kernel-migration")]
            ExecutionZeroRoots::RustHost(native_owner) => {
                let _: &RustHostNativeOwnerAuthority<'_> = native_owner;
                native_owner.retain();
                categories.insert(RootCategory::PublicCall);
                categories.insert(RootCategory::SchedulerTaskBoundary);
                categories.insert(RootCategory::NativeFiberResume);
                categories.insert(RootCategory::OpaqueNativeExecutionOwner);

            }
        }

        self.table.classify(&mut categories);
        categories
    }
}

enum ExecutionRoots<'roots> {
    Running {
        interp: &'roots mut InterpreterProcess,
        x_extent: usize,
        y_extent: usize,
        zero: InterpreterZeroRoots<'roots>,
    },
    Hibernate0 {
        interp: &'roots mut InterpreterProcess,
        continuation: HibernateContinuation,
        zero: InterpreterZeroRoots<'roots>,
    },
    Hibernate3 {
        interp: &'roots mut InterpreterProcess,
        continuation: HibernateContinuation,
        arity: usize,
        zero: InterpreterZeroRoots<'roots>,
    },
    Taskless {
        native_owner: TasklessNativeOwnerAuthority<'roots>,
    },
    #[cfg(feature = "term-heap-kernel-migration")]
    RustHost {
        native_owner: RustHostNativeOwnerAuthority<'roots>,
    },
}

/// Typed set of process fields available at one collection lifecycle.
pub(crate) struct RootScope<'roots> {
    process: ProcessRootScope<'roots>,
    execution: ExecutionRoots<'roots>,
    table: TableZeroRoots<'roots>,
}

impl<'roots> RootScope<'roots> {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn split_running(
        process: &'roots mut Process,
        task: &'roots mut TaskGcRootParts<'_, LatencyPolicy>,
        native_owner: TaskNativeOwnerAuthority<'roots>,
        x_extent: usize,
        y_extent: usize,
        table: BeamResidentRootAuthorities<'roots>,
    ) -> (&'roots mut ProcessHeap, Self) {
        let zero = InterpreterZeroRoots::new(
            task.interp.gc_root_authorities(),
            &task.detached,
            native_owner,
        );
        let interp = &mut *task.interp;
        let (heap, process) = split_process(process);
        (
            heap,
            Self {
                process,
                execution: ExecutionRoots::Running {
                    interp,
                    x_extent,
                    y_extent,
                    zero,
                },
                table: table.into(),
            },
        )
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn split_running(
        process: &'roots mut Process,
        task: &'roots mut TaskGcRootParts<'_, LatencyPolicy>,
        native_owner: TaskNativeOwnerAuthority<'roots>,
        x_extent: usize,
        y_extent: usize,
        table: BeamResidentRootAuthorities<'roots>,
    ) -> Self {
        let zero = InterpreterZeroRoots::new(
            task.interp.gc_root_authorities(),
            &task.detached,
            native_owner,
        );
        let interp = &mut *task.interp;
        Self {
            process: split_process(process),
            execution: ExecutionRoots::Running {
                interp,
                x_extent,
                y_extent,
                zero,
            },
            table: table.into(),
        }
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn split_hibernate(
        process: &'roots mut Process,
        task: &'roots mut TaskGcRootParts<'_, LatencyPolicy>,
        native_owner: TaskNativeOwnerAuthority<'roots>,
        continuation: HibernateContinuation,
        table: BeamResidentRootAuthorities<'roots>,
    ) -> (&'roots mut ProcessHeap, Self) {
        let zero = InterpreterZeroRoots::new(
            task.interp.gc_root_authorities(),
            &task.detached,
            native_owner,
        );
        let interp = &mut *task.interp;
        let execution = match continuation {
            HibernateContinuation::ResumeCaller { .. } => ExecutionRoots::Hibernate0 {
                interp,
                continuation,
                zero,
            },
            HibernateContinuation::ResumeMfa { arity, .. } => ExecutionRoots::Hibernate3 {
                interp,
                continuation,
                arity,
                zero,
            },
        };
        let (heap, process) = split_process(process);
        (
            heap,
            Self {
                process,
                execution,
                table: table.into(),
            },
        )
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn split_hibernate(
        process: &'roots mut Process,
        task: &'roots mut TaskGcRootParts<'_, LatencyPolicy>,
        native_owner: TaskNativeOwnerAuthority<'roots>,
        continuation: HibernateContinuation,
        table: BeamResidentRootAuthorities<'roots>,
    ) -> Self {
        let zero = InterpreterZeroRoots::new(
            task.interp.gc_root_authorities(),
            &task.detached,
            native_owner,
        );
        let interp = &mut *task.interp;
        let execution = match continuation {
            HibernateContinuation::ResumeCaller { .. } => ExecutionRoots::Hibernate0 {
                interp,
                continuation,
                zero,
            },
            HibernateContinuation::ResumeMfa { arity, .. } => ExecutionRoots::Hibernate3 {
                interp,
                continuation,
                arity,
                zero,
            },
        };
        Self {
            process: split_process(process),
            execution,
            table: table.into(),
        }
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn split_taskless(
        process: &'roots mut Process,
        table: TasklessResidentRootAuthorities<'roots>,
        native_owner: TasklessNativeOwnerAuthority<'roots>,
    ) -> (&'roots mut ProcessHeap, Self) {
        let (heap, process) = split_process(process);
        (
            heap,
            Self {
                process,
                execution: ExecutionRoots::Taskless { native_owner },
                table: table.into(),
            },
        )
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn split_rust_host(
        process: &'roots mut Process,
        table: RustHostResidentRootAuthorities<'roots>,
        native_owner: RustHostNativeOwnerAuthority<'roots>,
    ) -> Self {
        Self {
            process: split_process(process),
            execution: ExecutionRoots::RustHost { native_owner },
            table: table.into(),
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn split_taskless(
        process: &'roots mut Process,
        table: TasklessResidentRootAuthorities<'roots>,
        native_owner: TasklessNativeOwnerAuthority<'roots>,
    ) -> Self {
        Self {
            process: split_process(process),
            execution: ExecutionRoots::Taskless { native_owner },
            table: table.into(),
        }
    }

    fn metadata(&self) -> (RootLifecycle, usize, usize) {
        match &self.execution {
            ExecutionRoots::Running {
                x_extent, y_extent, ..
            } => (RootLifecycle::Running, *x_extent, *y_extent),
            ExecutionRoots::Hibernate0 { interp, .. } => {
                let (_, y_extent) = interp.suspended_execution_root_extents();
                (RootLifecycle::Hibernate0, 1, y_extent)
            }
            ExecutionRoots::Hibernate3 { arity, .. } => (RootLifecycle::Hibernate3, *arity, 0),
            ExecutionRoots::Taskless { .. } => (RootLifecycle::Taskless, 0, 0),
            #[cfg(feature = "term-heap-kernel-migration")]
            ExecutionRoots::RustHost { .. } => (RootLifecycle::RustHost, 0, 0),
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn split_process(process: &mut Process) -> (&mut ProcessHeap, ProcessRootScope<'_>) {
    let parts = process.split_gc_roots();
    (
        parts.heap,
        ProcessRootScope {
            inbox: parts.inbox,
            active_seq_trace_token: parts.active_seq_trace_token,
            rare: parts.rare,
            opaque: parts.opaque,
            detached: parts.detached,
        },
    )
}

#[cfg(feature = "term-heap-kernel-migration")]
fn split_process(process: &mut Process) -> ProcessRootScope<'_> {
    ProcessRootScope { process }
}

#[derive(Clone, Copy)]
enum ExecutionLifecycle {
    Running { x_extent: usize, y_extent: usize },
    Hibernate0,
    Hibernate3 { arity: usize },
}

/// Immutable exact-count contract for one later mutable root enumeration.
///
/// Capacity planning reads only typed fields and the immutable count methods
/// of opaque continuation providers. It never invokes a mutable root visitor.
/// [`RootInventory::collect`] checks the subsequent single enumeration against
/// this contract before exposing a rootset to a collector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RootCountPlan {
    lifecycle: RootLifecycle,
    counts: RootCategoryCounts,
    inbox_roots: usize,
    x_extent: usize,
    y_extent: usize,
}

/// Segment whose immutable declaration disagreed with enumeration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RootCountSegment {
    Category(RootCategory),
    ZeroAuthority(RootCategory),
    Unclassified(RootCategory),
    Inbox,
    Lifecycle,
    XExtent,
    YExtent,
}

/// Fail-closed root inventory error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RootInventoryError {
    pub(crate) segment: RootCountSegment,
    pub(crate) declared: usize,
    pub(crate) observed: usize,
}

/// Why an exact running X-register prefix could not become a local build-root
/// cohort.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum XRegisterTermBuildRootMapRejection {
    /// The requested prefix exceeds the X-register roots in this exact plan.
    PrefixOutOfRange {
        /// Number of X-register roots requested by the semantic build.
        requested: usize,
        /// Exact X-register root count in the complete inventory.
        available: usize,
    },
    /// Exact ordinal scratch could not be allocated.
    Allocation,
    /// The term owner rejected the derived complete-inventory ordinals.
    Map(TermBuildRootMapRejection),
}

/// Why one resident-exception source could not be mapped into the complete
/// running inventory.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum ResidentExceptionTermBuildRootMapRejection {
    RegisterOutOfRange,
    Allocation,
    Map(TermBuildRootMapRejection),
}

/// Why one selected map-query result could not become a local build root.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum MapQueryTermBuildRootMapRejection {
    RootOutOfRange,
    Allocation,
    Map(TermBuildRootMapRejection),
}

/// Why the complete exact resident-exception category could not become one
/// local build-root cohort.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ExceptionTermBuildRootMapRejection {
    /// Exact ordinal scratch could not be allocated.
    Allocation,
    /// The term owner rejected the derived complete-inventory ordinals.
    Map(TermBuildRootMapRejection),
}

/// Why fresh-record inputs could not become one exact local-root cohort.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PutRecordTermBuildRootMapRejection {
    /// The requested prefix exceeds the exact holder category.
    PrefixOutOfRange { requested: usize, available: usize },
    /// Exact ordinal scratch could not be allocated.
    Allocation,
    /// The term owner rejected the derived complete-inventory ordinals.
    Map(TermBuildRootMapRejection),
}

/// Why exact `update_record` register coordinates could not become one local
/// build-root cohort.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum UpdateRecordTermBuildRootMapRejection {
    /// A logical register lies outside this exact suspended root extent.
    RegisterOutOfRange,
    /// Exact ordinal scratch or coordinate arithmetic was refused.
    Allocation,
    /// The term owner rejected the derived complete-inventory ordinals.
    Map(TermBuildRootMapRejection),
}

/// Why process-dictionary coordinates could not become one exact local-root
/// cohort inside the complete running inventory.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ProcessDictionaryTermBuildRootMapRejection {
    /// One entry coordinate exceeds the dictionary represented by this plan.
    CoordinateOutOfRange,
    /// Exact ordinal scratch or category arithmetic was refused.
    Allocation,
    /// The term owner rejected the derived complete-inventory ordinals.
    Map(TermBuildRootMapRejection),
}

/// Why a root-free scheduler terminal build could not be bound to the
/// complete running inventory.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TerminalTermBuildRootMapRejection {
    /// The term owner rejected the empty local-root cohort.
    Map(TermBuildRootMapRejection),
}

/// Why one process-owned deferred-message builder could not select its exact
/// local roots from the complete destination inventory.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DeferredMessageTermBuildRootMapRejection {
    /// A builder-local root lies outside that builder's retained range.
    OrdinalOutOfRange,
    /// Exact ordinal scratch or category arithmetic was refused.
    Allocation,
    /// The term owner rejected the derived local-root map.
    Map(TermBuildRootMapRejection),
}

/// Why continuation-local yielding roots could not join the complete
/// category-major inventory.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum YieldingBifRootMapRejection {
    /// A local ordinal is outside the occupied yielding-root category.
    OrdinalOutOfRange { ordinal: usize, available: usize },
    /// Complete-inventory ordinal arithmetic overflowed.
    Allocation,
    /// The term owner rejected the derived local-root map.
    Map(TermBuildRootMapRejection),
}

/// Why a writable-holder local root could not join the complete inventory.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum WritableConstructionRootOrdinalRejection {
    /// The local ordinal is outside the occupied writable-holder category.
    OrdinalOutOfRange { ordinal: usize, available: usize },
    /// Complete-inventory ordinal arithmetic overflowed.
    Allocation,
}

/// Fail-closed rejection from exact execution-word admission.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RootInventoryAdmissionError {
    /// One root word does not belong to the active process RegionSet.
    Region {
        category: RootCategory,
        ordinal: usize,
        rejection: RegionRootValidationRejection,
    },
    /// Immutable declarations disagree with the sole mutable enumeration.
    Inventory(RootInventoryError),
}

#[cfg(feature = "term-heap-kernel-migration")]
impl From<RootInventoryError> for RootInventoryAdmissionError {
    fn from(error: RootInventoryError) -> Self {
        Self::Inventory(error)
    }
}

impl RootCountPlan {
    pub(crate) fn running(
        process: &Process,
        interp: &InterpreterProcess,
        x_extent: usize,
        y_extent: usize,
    ) -> Self {
        #[cfg(feature = "unsafe-arena")]
        {
            Self::running_with_admission::<true>(process, interp, x_extent, y_extent)
        }
        #[cfg(not(feature = "unsafe-arena"))]
        {
            Self::running_with_admission::<false>(process, interp, x_extent, y_extent)
        }
    }

    fn running_with_admission<const HEAP_BEARING_ONLY: bool>(
        process: &Process,
        interp: &InterpreterProcess,
        x_extent: usize,
        y_extent: usize,
    ) -> Self {
        let mut plan = Self::new(RootLifecycle::Running, x_extent, y_extent);
        plan.count_execution::<HEAP_BEARING_ONLY>(
            interp,
            ExecutionLifecycle::Running { x_extent, y_extent },
        );
        plan.count_process(process);
        plan
    }

    pub(crate) fn hibernate(
        process: &Process,
        interp: &InterpreterProcess,
        continuation: HibernateContinuation,
    ) -> Self {
        #[cfg(feature = "unsafe-arena")]
        {
            Self::hibernate_with_admission::<true>(process, interp, continuation)
        }
        #[cfg(not(feature = "unsafe-arena"))]
        {
            Self::hibernate_with_admission::<false>(process, interp, continuation)
        }
    }

    fn hibernate_with_admission<const HEAP_BEARING_ONLY: bool>(
        process: &Process,
        interp: &InterpreterProcess,
        continuation: HibernateContinuation,
    ) -> Self {
        let (lifecycle, execution, x_extent, y_extent) = match continuation {
            HibernateContinuation::ResumeCaller { .. } => (
                RootLifecycle::Hibernate0,
                ExecutionLifecycle::Hibernate0,
                1,
                interp.suspended_execution_root_extents().1,
            ),
            HibernateContinuation::ResumeMfa { arity, .. } => (
                RootLifecycle::Hibernate3,
                ExecutionLifecycle::Hibernate3 { arity },
                arity,
                0,
            ),
        };
        let mut plan = Self::new(lifecycle, x_extent, y_extent);
        plan.count_execution::<HEAP_BEARING_ONLY>(interp, execution);
        plan.count_process(process);
        plan
    }

    pub(crate) fn taskless(process: &Process) -> Self {
        let mut plan = Self::new(RootLifecycle::Taskless, 0, 0);
        plan.count_process(process);
        plan
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn rust_host(process: &Process) -> Self {
        let mut plan = Self::new(RootLifecycle::RustHost, 0, 0);
        plan.count_process(process);
        plan
    }

    /// Derive the local build-root map for one exact X-register prefix.
    ///
    /// X registers are the first category in the category-major inventory, so
    /// local ordinal `i` maps to complete ordinal `i`. The method validates
    /// the requested prefix against this immutable plan and prepares exact
    /// move-only ordinal scratch before any heap or holder mutation.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn x_register_prefix_term_build_root_map(
        self,
        root_count: usize,
    ) -> Result<TermBuildRootMap, XRegisterTermBuildRootMapRejection> {
        let available = self.counts.get(RootCategory::XRegister);
        if root_count > available {
            return Err(XRegisterTermBuildRootMapRejection::PrefixOutOfRange {
                requested: root_count,
                available,
            });
        }
        let mut ordinals = Vec::new();
        ordinals
            .try_reserve_exact(root_count)
            .map_err(|_| XRegisterTermBuildRootMapRejection::Allocation)?;
        if ordinals.capacity() != root_count {
            return Err(XRegisterTermBuildRootMapRejection::Allocation);
        }
        ordinals.extend(0..root_count);
        TermBuildRootMap::from_complete_inventory_ordinals(
            self.capacity(),
            ordinals.into_boxed_slice(),
        )
        .map_err(XRegisterTermBuildRootMapRejection::Map)
    }

    /// Derive the exact build roots retained by one exception request.
    ///
    /// Logical Y registers are stored from the top of the physical Y stack,
    /// while root enumeration visits the backing slice from bottom to top.
    /// Translate that coordinate here, under the immutable complete plan, so
    /// neither a raw word nor a physical stack index leaves the interpreter.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn resident_exception_term_build_root_map(
        self,
        selection: &dreamvm_interp::ResidentExceptionRootSelection,
    ) -> Result<TermBuildRootMap, ResidentExceptionTermBuildRootMapRejection> {
        let register_ordinal = |register| {
            let (category, local) = match register {
                dreamvm_ir::Register::X(index) => {
                    let local = usize::from(index);
                    if local >= self.x_extent {
                        return Err(ResidentExceptionTermBuildRootMapRejection::RegisterOutOfRange);
                    }
                    (RootCategory::XRegister, local)
                }
                dreamvm_ir::Register::Y(index) => {
                    let logical = usize::from(index);
                    if logical >= self.y_extent {
                        return Err(ResidentExceptionTermBuildRootMapRejection::RegisterOutOfRange);
                    }
                    (RootCategory::YStack, self.y_extent - 1 - logical)
                }
            };
            self.category_start(category)
                .ok_or(ResidentExceptionTermBuildRootMapRejection::Allocation)?
                .checked_add(local)
                .ok_or(ResidentExceptionTermBuildRootMapRejection::Allocation)
        };
        if let Some(count) = selection.x_prefix_count() {
            return self.x_register_prefix_term_build_root_map(count).map_err(
                |failure| match failure {
                    XRegisterTermBuildRootMapRejection::PrefixOutOfRange { .. } => {
                        ResidentExceptionTermBuildRootMapRejection::RegisterOutOfRange
                    }
                    XRegisterTermBuildRootMapRejection::Allocation => {
                        ResidentExceptionTermBuildRootMapRejection::Allocation
                    }
                    XRegisterTermBuildRootMapRejection::Map(failure) => {
                        ResidentExceptionTermBuildRootMapRejection::Map(failure)
                    }
                },
            );
        }
        if let Some((argument_count, fun_register)) = selection.call_fun_coordinates() {
            if argument_count > self.x_extent {
                return Err(ResidentExceptionTermBuildRootMapRejection::RegisterOutOfRange);
            }
            let fun_is_appended = fun_register.is_some_and(|register| {
                !matches!(register, dreamvm_ir::Register::X(index)
                    if usize::from(index) < argument_count)
            });
            let root_count = argument_count
                .checked_add(usize::from(fun_is_appended))
                .ok_or(ResidentExceptionTermBuildRootMapRejection::Allocation)?;
            let mut ordinals = Vec::new();
            ordinals
                .try_reserve_exact(root_count)
                .map_err(|_| ResidentExceptionTermBuildRootMapRejection::Allocation)?;
            if ordinals.capacity() != root_count {
                return Err(ResidentExceptionTermBuildRootMapRejection::Allocation);
            }
            ordinals.extend(0..argument_count);
            if fun_is_appended {
                let register = fun_register
                    .ok_or(ResidentExceptionTermBuildRootMapRejection::RegisterOutOfRange)?;
                ordinals.push(register_ordinal(register)?);
            }
            return TermBuildRootMap::from_complete_inventory_ordinals(
                self.capacity(),
                ordinals.into_boxed_slice(),
            )
            .map_err(ResidentExceptionTermBuildRootMapRejection::Map);
        }
        if let Some(resident_roles) = selection.map_query_bif_resident_roles() {
            let selected = RootCategory::ResidentGetMapElementsSource;
            let available = self.counts.get(selected);
            let start = self
                .category_start(selected)
                .ok_or(ResidentExceptionTermBuildRootMapRejection::Allocation)?;
            let mut ordinals = Vec::new();
            ordinals
                .try_reserve_exact(resident_roles.len())
                .map_err(|_| ResidentExceptionTermBuildRootMapRejection::Allocation)?;
            if ordinals.capacity() != resident_roles.len() {
                return Err(ResidentExceptionTermBuildRootMapRejection::Allocation);
            }
            for local in resident_roles {
                if *local >= available {
                    return Err(ResidentExceptionTermBuildRootMapRejection::RegisterOutOfRange);
                }
                ordinals.push(
                    start
                        .checked_add(*local)
                        .ok_or(ResidentExceptionTermBuildRootMapRejection::Allocation)?,
                );
            }
            return TermBuildRootMap::from_complete_inventory_ordinals(
                self.capacity(),
                ordinals.into_boxed_slice(),
            )
            .map_err(ResidentExceptionTermBuildRootMapRejection::Map);
        }
        if let Some(local) = selection.get_map_elements_source_root_ordinal() {
            let selected = RootCategory::ResidentGetMapElementsSource;
            if local >= self.counts.get(selected) {
                return Err(ResidentExceptionTermBuildRootMapRejection::RegisterOutOfRange);
            }
            let ordinal = self
                .category_start(selected)
                .and_then(|start| start.checked_add(local))
                .ok_or(ResidentExceptionTermBuildRootMapRejection::Allocation)?;
            let mut ordinals = Vec::new();
            ordinals
                .try_reserve_exact(1)
                .map_err(|_| ResidentExceptionTermBuildRootMapRejection::Allocation)?;
            if ordinals.capacity() != 1 {
                return Err(ResidentExceptionTermBuildRootMapRejection::Allocation);
            }
            ordinals.push(ordinal);
            return TermBuildRootMap::from_complete_inventory_ordinals(
                self.capacity(),
                ordinals.into_boxed_slice(),
            )
            .map_err(ResidentExceptionTermBuildRootMapRejection::Map);
        }
        if selection.map_update_generation().is_some() {
            let mut ordinals = Vec::new();
            if let Some(local) = selection.map_update_root_ordinal() {
                let selected = RootCategory::ResidentMapUpdate;
                if local >= self.counts.get(selected) {
                    return Err(ResidentExceptionTermBuildRootMapRejection::RegisterOutOfRange);
                }
                ordinals
                    .try_reserve_exact(1)
                    .map_err(|_| ResidentExceptionTermBuildRootMapRejection::Allocation)?;
                if ordinals.capacity() != 1 {
                    return Err(ResidentExceptionTermBuildRootMapRejection::Allocation);
                }
                let ordinal = self
                    .category_start(selected)
                    .ok_or(ResidentExceptionTermBuildRootMapRejection::Allocation)?
                    .checked_add(local)
                    .ok_or(ResidentExceptionTermBuildRootMapRejection::Allocation)?;
                ordinals.push(ordinal);
            }
            return TermBuildRootMap::from_complete_inventory_ordinals(
                self.capacity(),
                ordinals.into_boxed_slice(),
            )
            .map_err(ResidentExceptionTermBuildRootMapRejection::Map);
        }
        if selection.writable_construction_generation().is_some() {
            let mut ordinals = Vec::new();
            if let Some(local) = selection.writable_construction_root_ordinal() {
                let selected = RootCategory::ResidentWritableConstruction;
                if local >= self.counts.get(selected) {
                    return Err(ResidentExceptionTermBuildRootMapRejection::RegisterOutOfRange);
                }
                ordinals
                    .try_reserve_exact(1)
                    .map_err(|_| ResidentExceptionTermBuildRootMapRejection::Allocation)?;
                if ordinals.capacity() != 1 {
                    return Err(ResidentExceptionTermBuildRootMapRejection::Allocation);
                }
                let ordinal = self
                    .category_start(selected)
                    .ok_or(ResidentExceptionTermBuildRootMapRejection::Allocation)?
                    .checked_add(local)
                    .ok_or(ResidentExceptionTermBuildRootMapRejection::Allocation)?;
                ordinals.push(ordinal);
            }
            return TermBuildRootMap::from_complete_inventory_ordinals(
                self.capacity(),
                ordinals.into_boxed_slice(),
            )
            .map_err(ResidentExceptionTermBuildRootMapRejection::Map);
        }
        if let Some(register) = selection.register_coordinate() {
            let ordinal = register_ordinal(register)?;
            let mut ordinals = Vec::new();
            ordinals
                .try_reserve_exact(1)
                .map_err(|_| ResidentExceptionTermBuildRootMapRejection::Allocation)?;
            if ordinals.capacity() != 1 {
                return Err(ResidentExceptionTermBuildRootMapRejection::Allocation);
            }
            ordinals.push(ordinal);
            TermBuildRootMap::from_complete_inventory_ordinals(
                self.capacity(),
                ordinals.into_boxed_slice(),
            )
            .map_err(ResidentExceptionTermBuildRootMapRejection::Map)
        } else {
            Err(ResidentExceptionTermBuildRootMapRejection::RegisterOutOfRange)
        }
    }

    /// Map one holder-local selected map-query result into the complete
    /// running inventory.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn map_query_result_term_build_root_map(
        self,
        local: usize,
    ) -> Result<TermBuildRootMap, MapQueryTermBuildRootMapRejection> {
        let selected = RootCategory::ResidentGetMapElementsSource;
        if local >= self.counts.get(selected) {
            return Err(MapQueryTermBuildRootMapRejection::RootOutOfRange);
        }
        let complete = self
            .category_start(selected)
            .ok_or(MapQueryTermBuildRootMapRejection::Allocation)?
            .checked_add(local)
            .ok_or(MapQueryTermBuildRootMapRejection::Allocation)?;
        let mut ordinals = Vec::new();
        ordinals
            .try_reserve_exact(1)
            .map_err(|_| MapQueryTermBuildRootMapRejection::Allocation)?;
        if ordinals.capacity() != 1 {
            return Err(MapQueryTermBuildRootMapRejection::Allocation);
        }
        ordinals.push(complete);
        TermBuildRootMap::from_complete_inventory_ordinals(
            self.capacity(),
            ordinals.into_boxed_slice(),
        )
        .map_err(MapQueryTermBuildRootMapRejection::Map)
    }

    /// Translate the captured take value and removed map under the complete
    /// existing map-update inventory.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn map_take_term_build_root_map(
        self,
        local: [usize; 2],
    ) -> Result<TermBuildRootMap, MapQueryTermBuildRootMapRejection> {
        let selected = RootCategory::ResidentMapUpdate;
        let start = self
            .category_start(selected)
            .ok_or(MapQueryTermBuildRootMapRejection::Allocation)?;
        let mut ordinals = Vec::new();
        ordinals
            .try_reserve_exact(2)
            .map_err(|_| MapQueryTermBuildRootMapRejection::Allocation)?;
        for ordinal in local {
            if ordinal >= self.counts.get(selected) {
                return Err(MapQueryTermBuildRootMapRejection::RootOutOfRange);
            }
            ordinals.push(
                start
                    .checked_add(ordinal)
                    .ok_or(MapQueryTermBuildRootMapRejection::Allocation)?,
            );
        }
        TermBuildRootMap::from_complete_inventory_ordinals(
            self.capacity(),
            ordinals.into_boxed_slice(),
        )
        .map_err(MapQueryTermBuildRootMapRejection::Map)
    }

    /// Derive the local build-root map for the complete exact Exception
    /// category.
    ///
    /// The category remains private and no caller selects, truncates, or
    /// observes its complete-inventory range. This plan derives every ordinal
    /// from the same category-major reservation later verified by
    /// [`RootInventory::collect`].
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn exception_term_build_root_map(
        self,
    ) -> Result<TermBuildRootMap, ExceptionTermBuildRootMapRejection> {
        let ordinals = self
            .exception_term_build_root_ordinals()
            .map_err(|()| ExceptionTermBuildRootMapRejection::Allocation)?;
        TermBuildRootMap::from_complete_inventory_ordinals(self.capacity(), ordinals)
            .map_err(ExceptionTermBuildRootMapRejection::Map)
    }

    /// Derive the resident input prefix for one fresh-record build.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn put_record_input_term_build_root_map(
        self,
        input_count: usize,
    ) -> Result<TermBuildRootMap, PutRecordTermBuildRootMapRejection> {
        let selected = RootCategory::ResidentPutRecord;
        let available = self.counts.get(selected);
        if input_count > available {
            return Err(PutRecordTermBuildRootMapRejection::PrefixOutOfRange {
                requested: input_count,
                available,
            });
        }
        let start = self
            .category_start(selected)
            .ok_or(PutRecordTermBuildRootMapRejection::Allocation)?;
        let mut ordinals = Vec::new();
        ordinals
            .try_reserve_exact(input_count)
            .map_err(|_| PutRecordTermBuildRootMapRejection::Allocation)?;
        if ordinals.capacity() != input_count {
            return Err(PutRecordTermBuildRootMapRejection::Allocation);
        }
        ordinals.extend(start..start + input_count);
        TermBuildRootMap::from_complete_inventory_ordinals(
            self.capacity(),
            ordinals.into_boxed_slice(),
        )
        .map_err(PutRecordTermBuildRootMapRejection::Map)
    }

    /// Derive the exact local build roots for one shallow tuple update.
    ///
    /// Logical Y registers count down from the active stack top, while the
    /// complete inventory enumerates the physical live slice bottom-up. This
    /// translation uses the active frame top within the complete physical scan.
    /// No execution word or mutable slot reference crosses into the request.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn update_record_term_build_root_map(
        self,
        registers: &[dreamvm_ir::Register],
        active_y_top: usize,
    ) -> Result<TermBuildRootMap, UpdateRecordTermBuildRootMapRejection> {
        if active_y_top > self.y_extent {
            return Err(UpdateRecordTermBuildRootMapRejection::RegisterOutOfRange);
        }
        let mut ordinals = Vec::new();
        ordinals
            .try_reserve_exact(registers.len())
            .map_err(|_| UpdateRecordTermBuildRootMapRejection::Allocation)?;
        if ordinals.capacity() != registers.len() {
            return Err(UpdateRecordTermBuildRootMapRejection::Allocation);
        }
        for register in registers {
            let (category, local) = match register {
                dreamvm_ir::Register::X(index) => {
                    let local = usize::from(*index);
                    if local >= self.x_extent {
                        return Err(UpdateRecordTermBuildRootMapRejection::RegisterOutOfRange);
                    }
                    (RootCategory::XRegister, local)
                }
                dreamvm_ir::Register::Y(index) => {
                    let logical = usize::from(*index);
                    if logical >= active_y_top {
                        return Err(UpdateRecordTermBuildRootMapRejection::RegisterOutOfRange);
                    }
                    (RootCategory::YStack, active_y_top - 1 - logical)
                }
            };
            let ordinal = self
                .category_start(category)
                .ok_or(UpdateRecordTermBuildRootMapRejection::Allocation)?
                .checked_add(local)
                .ok_or(UpdateRecordTermBuildRootMapRejection::Allocation)?;
            ordinals.push(ordinal);
        }
        TermBuildRootMap::from_complete_inventory_ordinals(
            self.capacity(),
            ordinals.into_boxed_slice(),
        )
        .map_err(UpdateRecordTermBuildRootMapRejection::Map)
    }

    /// Derive the exact process-dictionary roots selected by one BIF result.
    ///
    /// Keys and values occupy separate category-major ranges even though the
    /// interpreter stores each entry as an adjacent pair. Translating the
    /// logical entry coordinates here keeps raw words and root slots private
    /// to the one complete running inventory.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn process_dictionary_term_build_root_map(
        self,
        roots: &[dreamvm_interp::ProcessDictionaryBuildRoot],
    ) -> Result<TermBuildRootMap, ProcessDictionaryTermBuildRootMapRejection> {
        let available_keys = self.counts.get(RootCategory::ProcessDictionaryKey);
        let available_values = self.counts.get(RootCategory::ProcessDictionaryValue);
        let key_start = self
            .category_start(RootCategory::ProcessDictionaryKey)
            .ok_or(ProcessDictionaryTermBuildRootMapRejection::Allocation)?;
        let value_start = self
            .category_start(RootCategory::ProcessDictionaryValue)
            .ok_or(ProcessDictionaryTermBuildRootMapRejection::Allocation)?;
        let mut ordinals = Vec::new();
        ordinals
            .try_reserve_exact(roots.len())
            .map_err(|_| ProcessDictionaryTermBuildRootMapRejection::Allocation)?;
        if ordinals.capacity() != roots.len() {
            return Err(ProcessDictionaryTermBuildRootMapRejection::Allocation);
        }
        for root in roots {
            let (start, available, index) = match *root {
                dreamvm_interp::ProcessDictionaryBuildRoot::Key(index) => {
                    (key_start, available_keys, index)
                }
                dreamvm_interp::ProcessDictionaryBuildRoot::Value(index) => {
                    (value_start, available_values, index)
                }
            };
            if index >= available {
                return Err(ProcessDictionaryTermBuildRootMapRejection::CoordinateOutOfRange);
            }
            ordinals.push(
                start
                    .checked_add(index)
                    .ok_or(ProcessDictionaryTermBuildRootMapRejection::Allocation)?,
            );
        }
        TermBuildRootMap::from_complete_inventory_ordinals(
            self.capacity(),
            ordinals.into_boxed_slice(),
        )
        .map_err(ProcessDictionaryTermBuildRootMapRejection::Map)
    }

    /// Bind a scalar-only scheduler terminal build to this complete inventory.
    ///
    /// The build receives no process value as a semantic input. The complete
    /// running inventory is still admitted for the heap transaction, while the
    /// local build-root cohort remains structurally empty.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn terminal_term_build_root_map(
        self,
    ) -> Result<TermBuildRootMap, TerminalTermBuildRootMapRejection> {
        TermBuildRootMap::from_complete_inventory_ordinals(self.capacity(), Box::new([]))
            .map_err(TerminalTermBuildRootMapRejection::Map)
    }

    /// Map one retained deferred builder's local roots into the complete
    /// category-major process inventory.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn deferred_message_term_build_root_map(
        self,
        builder_offset: usize,
        local_roots: Box<[usize]>,
    ) -> Result<TermBuildRootMap, DeferredMessageTermBuildRootMapRejection> {
        let available = self.counts.get(RootCategory::DeferredMessage);
        let start = self
            .category_start(RootCategory::DeferredMessage)
            .ok_or(DeferredMessageTermBuildRootMapRejection::Allocation)?;
        let mut ordinals = local_roots.into_vec();
        for ordinal in &mut ordinals {
            let local = builder_offset
                .checked_add(*ordinal)
                .ok_or(DeferredMessageTermBuildRootMapRejection::Allocation)?;
            if local >= available {
                return Err(DeferredMessageTermBuildRootMapRejection::OrdinalOutOfRange);
            }
            *ordinal = start
                .checked_add(local)
                .ok_or(DeferredMessageTermBuildRootMapRejection::Allocation)?;
        }
        TermBuildRootMap::from_complete_inventory_ordinals(
            self.capacity(),
            ordinals.into_boxed_slice(),
        )
        .map_err(DeferredMessageTermBuildRootMapRejection::Map)
    }

    /// Bind the exact roots retained by the process-owned signal fold.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn resident_signal_fold_term_build_root_map(
        self,
        root_count: usize,
    ) -> Result<TermBuildRootMap, DeferredMessageTermBuildRootMapRejection> {
        let available = self.counts.get(RootCategory::ResidentSignalFold);
        if root_count != available {
            return Err(DeferredMessageTermBuildRootMapRejection::OrdinalOutOfRange);
        }
        let start = self
            .category_start(RootCategory::ResidentSignalFold)
            .ok_or(DeferredMessageTermBuildRootMapRejection::Allocation)?;
        let mut ordinals = Vec::new();
        ordinals
            .try_reserve_exact(root_count)
            .map_err(|_| DeferredMessageTermBuildRootMapRejection::Allocation)?;
        for local in 0..root_count {
            ordinals.push(
                start
                    .checked_add(local)
                    .ok_or(DeferredMessageTermBuildRootMapRejection::Allocation)?,
            );
        }
        TermBuildRootMap::from_complete_inventory_ordinals(
            self.capacity(),
            ordinals.into_boxed_slice(),
        )
        .map_err(DeferredMessageTermBuildRootMapRejection::Map)
    }

    /// Translate continuation-local yielding-root ordinals into one exact
    /// term-build cohort inside the complete category-major inventory.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn yielding_bif_term_build_root_map(
        self,
        mut ordinals: Box<[usize]>,
    ) -> Result<TermBuildRootMap, YieldingBifRootMapRejection> {
        let start = self
            .category_start(RootCategory::YieldingBif)
            .ok_or(YieldingBifRootMapRejection::Allocation)?;
        let available = self.counts.get(RootCategory::YieldingBif);
        for ordinal in &mut ordinals {
            if *ordinal >= available {
                return Err(YieldingBifRootMapRejection::OrdinalOutOfRange {
                    ordinal: *ordinal,
                    available,
                });
            }
            *ordinal = start
                .checked_add(*ordinal)
                .ok_or(YieldingBifRootMapRejection::Allocation)?;
        }
        TermBuildRootMap::from_complete_inventory_ordinals(self.capacity(), ordinals)
            .map_err(YieldingBifRootMapRejection::Map)
    }

    /// Translate one yielding-root category ordinal into its complete ordinal.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn yielding_bif_complete_ordinal(
        self,
        ordinal: usize,
    ) -> Result<usize, YieldingBifRootMapRejection> {
        let available = self.counts.get(RootCategory::YieldingBif);
        if ordinal >= available {
            return Err(YieldingBifRootMapRejection::OrdinalOutOfRange { ordinal, available });
        }
        self.category_start(RootCategory::YieldingBif)
            .and_then(|start| start.checked_add(ordinal))
            .ok_or(YieldingBifRootMapRejection::Allocation)
    }

    /// Translate one writable-holder local ordinal into its complete ordinal.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn writable_construction_complete_ordinal(
        self,
        ordinal: usize,
    ) -> Result<usize, WritableConstructionRootOrdinalRejection> {
        let available = self.counts.get(RootCategory::ResidentWritableConstruction);
        if ordinal >= available {
            return Err(
                WritableConstructionRootOrdinalRejection::OrdinalOutOfRange { ordinal, available },
            );
        }
        self.category_start(RootCategory::ResidentWritableConstruction)
            .and_then(|start| start.checked_add(ordinal))
            .ok_or(WritableConstructionRootOrdinalRejection::Allocation)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn exception_term_build_root_ordinals(self) -> Result<Box<[usize]>, ()> {
        let selected = RootCategory::Exception;
        let mut start = 0usize;
        for category in RootCategory::ALL.into_iter().take(selected.index()) {
            let count = match category {
                RootCategory::InboxMessage => self.inbox_roots,
                RootCategory::InboxSeqTraceLabel => 0,
                _ => self.counts.get(category),
            };
            start = start
                .checked_add(count)
                .expect("process GC root range overflowed");
        }
        let root_count = self.counts.get(selected);
        let end = start
            .checked_add(root_count)
            .expect("process GC root range overflowed");
        debug_assert!(end <= self.capacity());

        let mut ordinals = Vec::new();
        ordinals.try_reserve_exact(root_count).map_err(|_| ())?;
        if ordinals.capacity() != root_count {
            return Err(());
        }
        ordinals.extend(start..end);
        Ok(ordinals.into_boxed_slice())
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn category_start(self, selected: RootCategory) -> Option<usize> {
        let mut start = 0usize;
        for category in RootCategory::ALL.into_iter().take(selected.index()) {
            let count = match category {
                RootCategory::InboxMessage => self.inbox_roots,
                RootCategory::InboxSeqTraceLabel => 0,
                _ => self.counts.get(category),
            };
            start = start.checked_add(count)?;
        }
        Some(start)
    }

    fn new(lifecycle: RootLifecycle, x_extent: usize, y_extent: usize) -> Self {
        let mut counts = RootCategoryCounts::default();
        for category in RootCategory::ALL {
            match selected_root_category_disposition(category) {
                RootCategoryDisposition::MutableSlots => counts.classify_slots(category),
                RootCategoryDisposition::TypedZero => counts.classify_zero(category),
            }
        }
        assert!(
            RootCategory::ALL
                .iter()
                .all(|category| counts.classified[category.index()]),
            "every root category must have an explicit slot or zero disposition"
        );
        Self {
            lifecycle,
            counts,
            inbox_roots: 0,
            x_extent,
            y_extent,
        }
    }

    fn count_execution<const HEAP_BEARING_ONLY: bool>(
        &mut self,
        interp: &InterpreterProcess,
        lifecycle: ExecutionLifecycle,
    ) {
        let lifecycle = match lifecycle {
            ExecutionLifecycle::Running { x_extent, y_extent } => {
                InterpreterExecutionRootLifecycle::Running { x_extent, y_extent }
            }
            ExecutionLifecycle::Hibernate0 => InterpreterExecutionRootLifecycle::Hibernate0,
            ExecutionLifecycle::Hibernate3 { arity } => {
                InterpreterExecutionRootLifecycle::Hibernate3 { arity }
            }
        };
        let counts = interp.execution_root_counts(lifecycle, HEAP_BEARING_ONLY);
        self.record_interpreter_execution_counts(counts);
    }

    fn record_interpreter_execution_counts(&mut self, counts: InterpreterExecutionRootCounts) {
        for (role, category) in [
            (
                InterpreterExecutionRootRole::XRegister,
                RootCategory::XRegister,
            ),
            (InterpreterExecutionRootRole::YStack, RootCategory::YStack),
            (
                InterpreterExecutionRootRole::ProcessDictionaryKey,
                RootCategory::ProcessDictionaryKey,
            ),
            (
                InterpreterExecutionRootRole::ProcessDictionaryValue,
                RootCategory::ProcessDictionaryValue,
            ),
            (
                InterpreterExecutionRootRole::CaughtStacktrace,
                RootCategory::CaughtStacktrace,
            ),
            (
                InterpreterExecutionRootRole::CaughtCatchValue,
                RootCategory::CaughtCatchValue,
            ),
            (
                InterpreterExecutionRootRole::Exception,
                RootCategory::Exception,
            ),
            (
                InterpreterExecutionRootRole::PendingApply,
                RootCategory::PendingApply,
            ),
            (
                InterpreterExecutionRootRole::ModuleActivationRetry,
                RootCategory::ModuleActivationRetry,
            ),
            (
                InterpreterExecutionRootRole::YieldingBif,
                RootCategory::YieldingBif,
            ),
            (
                InterpreterExecutionRootRole::ResidentOperand,
                RootCategory::ResidentOperand,
            ),
            (
                InterpreterExecutionRootRole::ResidentSelectVal,
                RootCategory::ResidentSelectVal,
            ),
            (
                InterpreterExecutionRootRole::ResidentGetMapElementsSource,
                RootCategory::ResidentGetMapElementsSource,
            ),
            (
                InterpreterExecutionRootRole::ResidentMapUpdate,
                RootCategory::ResidentMapUpdate,
            ),
            (
                InterpreterExecutionRootRole::ResidentSendDetach,
                RootCategory::ResidentSendDetach,
            ),
            (
                InterpreterExecutionRootRole::ResidentSendOptions,
                RootCategory::ResidentSendOptions,
            ),
            (
                InterpreterExecutionRootRole::ResidentPersistentTermDetach,
                RootCategory::ResidentPersistentTermDetach,
            ),
            (
                InterpreterExecutionRootRole::ResidentTracePatternDetach,
                RootCategory::ResidentTracePatternDetach,
            ),
            (
                InterpreterExecutionRootRole::ResidentCallTraceSource,
                RootCategory::ResidentCallTraceSource,
            ),
            (
                InterpreterExecutionRootRole::ResidentLexicalSemantic,
                RootCategory::ResidentLexicalSemantic,
            ),
            (
                InterpreterExecutionRootRole::ResidentNifInit,
                RootCategory::ResidentNifInit,
            ),
            (
                InterpreterExecutionRootRole::ResidentEts,
                RootCategory::ResidentEts,
            ),
            (
                InterpreterExecutionRootRole::ResidentWritableConstruction,
                RootCategory::ResidentWritableConstruction,
            ),
            (
                InterpreterExecutionRootRole::ResidentPutRecord,
                RootCategory::ResidentPutRecord,
            ),
            (
                InterpreterExecutionRootRole::ResidentModuleInfo,
                RootCategory::ResidentModuleInfo,
            ),
            (
                InterpreterExecutionRootRole::ResidentStatelessBif,
                RootCategory::ResidentStatelessBif,
            ),
            (
                InterpreterExecutionRootRole::ResidentIntrospectSource,
                RootCategory::ResidentIntrospectSource,
            ),
        ] {
            self.counts.record_n(category, counts.get(role));
        }
    }

    fn count_process(&mut self, process: &Process) {
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            let counts = process.execution_root_counts();
            self.inbox_roots = counts
                .get(ProcessExecutionRootKind::InboxMessage)
                .checked_add(counts.get(ProcessExecutionRootKind::InboxSeqTraceLabel))
                .expect("selected inbox root count overflowed");
            for (kind, category) in [
                (
                    ProcessExecutionRootKind::ActiveSeqTraceLabel,
                    RootCategory::ActiveSeqTraceLabel,
                ),
                (
                    ProcessExecutionRootKind::InboxSignalExitReason,
                    RootCategory::InboxSignalExitReason,
                ),
                (
                    ProcessExecutionRootKind::InboxSignalSeqTraceLabel,
                    RootCategory::InboxSignalSeqTraceLabel,
                ),
                (
                    ProcessExecutionRootKind::InboxSignalDownTag,
                    RootCategory::InboxSignalDownTag,
                ),
                (
                    ProcessExecutionRootKind::InboxSignalDownReason,
                    RootCategory::InboxSignalDownReason,
                ),
                (
                    ProcessExecutionRootKind::InboxSignalSystemTaskRequestId,
                    RootCategory::InboxSignalSystemTaskRequestId,
                ),
                (
                    ProcessExecutionRootKind::PendingSystemGcRequestId,
                    RootCategory::PendingSystemGcRequestId,
                ),
                (
                    ProcessExecutionRootKind::PendingSystemCodeCheckRequestId,
                    RootCategory::PendingSystemCodeCheckRequestId,
                ),
                (
                    ProcessExecutionRootKind::InboxSignalAliasMessage,
                    RootCategory::InboxSignalAliasMessage,
                ),
                (
                    ProcessExecutionRootKind::InboxSignalAliasSeqTraceLabel,
                    RootCategory::InboxSignalAliasSeqTraceLabel,
                ),
                (
                    ProcessExecutionRootKind::DeferredMessage,
                    RootCategory::DeferredMessage,
                ),
                (ProcessExecutionRootKind::IoOption, RootCategory::IoOption),
                (
                    ProcessExecutionRootKind::PendingOwnerExitReason,
                    RootCategory::PendingOwnerExitReason,
                ),
                (
                    ProcessExecutionRootKind::ResidentIntrospectSource,
                    RootCategory::ResidentIntrospectSource,
                ),
                (
                    ProcessExecutionRootKind::ResidentProcessSendDetach,
                    RootCategory::ResidentProcessSendDetach,
                ),
                (
                    ProcessExecutionRootKind::ResidentNativeMailboxDetach,
                    RootCategory::ResidentNativeMailboxDetach,
                ),
                (
                    ProcessExecutionRootKind::ResidentMailboxAwaitMessage,
                    RootCategory::ResidentMailboxAwaitMessage,
                ),
                (
                    ProcessExecutionRootKind::ResidentSignalFold,
                    RootCategory::ResidentSignalFold,
                ),
            ] {
                self.counts.record_n(category, counts.get(kind));
            }
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            if process.flags.seq_trace_token.is_some() {
                self.counts.record(RootCategory::ActiveSeqTraceLabel);
            }
            self.inbox_roots = process.inbox.gc_root_capacity_hint();
            if let Some(rare) = process.rare_opt() {
                let deferred = rare
                    .deferred_message_builders
                    .values()
                    .map(|builder| builder.term_root_count())
                    .try_fold(0usize, usize::checked_add)
                    .expect("deferred message root count overflowed");
                self.counts
                    .record_n(RootCategory::DeferredMessage, deferred);
                self.counts
                    .record_n(RootCategory::IoOption, rare.io_opts.len());
            }
        }
    }

    pub(crate) fn capacity(self) -> usize {
        self.counts
            .total()
            .checked_add(self.inbox_roots)
            .expect("process GC total root count overflowed")
    }

    fn verify(self, report: RootReport) -> Result<(), RootInventoryError> {
        let lifecycle = |value| match value {
            RootLifecycle::Running => 0,
            RootLifecycle::Hibernate0 => 1,
            RootLifecycle::Hibernate3 => 2,
            RootLifecycle::Taskless => 3,
            #[cfg(feature = "term-heap-kernel-migration")]
            RootLifecycle::RustHost => 4,
        };
        if report.lifecycle != self.lifecycle {
            return Err(RootInventoryError {
                segment: RootCountSegment::Lifecycle,
                declared: lifecycle(self.lifecycle),
                observed: lifecycle(report.lifecycle),
            });
        }
        for category in RootCategory::ALL {
            if !self.counts.classified[category.index()] {
                return Err(RootInventoryError {
                    segment: RootCountSegment::Unclassified(category),
                    declared: 1,
                    observed: 0,
                });
            }
            if matches!(
                category,
                RootCategory::InboxMessage | RootCategory::InboxSeqTraceLabel
            ) {
                continue;
            }
            let declared = self.counts.get(category);
            let observed = report.counts.get(category);
            if declared != observed {
                return Err(RootInventoryError {
                    segment: RootCountSegment::Category(category),
                    declared,
                    observed,
                });
            }
        }
        let observed_inbox = report
            .counts
            .get(RootCategory::InboxMessage)
            .checked_add(report.counts.get(RootCategory::InboxSeqTraceLabel))
            .expect("inbox root count overflowed");
        if observed_inbox != self.inbox_roots {
            return Err(RootInventoryError {
                segment: RootCountSegment::Inbox,
                declared: self.inbox_roots,
                observed: observed_inbox,
            });
        }
        for (segment, declared, observed) in [
            (RootCountSegment::XExtent, self.x_extent, report.x_extent),
            (RootCountSegment::YExtent, self.y_extent, report.y_extent),
        ] {
            if declared != observed {
                return Err(RootInventoryError {
                    segment,
                    declared,
                    observed,
                });
            }
        }
        Ok(())
    }
}

impl<'roots, Word> RootCategorySeal<'roots, Word> {
    fn new(plan: RootCountPlan) -> Self {
        let capacity = plan.capacity();
        let mut starts = [0usize; RootCategory::COUNT];
        let mut next = 0usize;
        let mut inbox_start = 0usize;
        let mut inbox_end = 0usize;

        for category in RootCategory::ALL {
            starts[category.index()] = next;
            match category {
                RootCategory::InboxMessage => {
                    inbox_start = next;
                    next = next
                        .checked_add(plan.inbox_roots)
                        .expect("process GC root range overflowed");
                    inbox_end = next;
                }
                RootCategory::InboxSeqTraceLabel => {
                    // The exact split is learned from the inbox's one mutable
                    // traversal. Its aggregate reservation was consumed by the
                    // immediately preceding message category.
                }
                _ => {
                    next = next
                        .checked_add(plan.counts.get(category))
                        .expect("process GC root range overflowed");
                }
            }
        }
        assert_eq!(
            next, capacity,
            "category ranges must cover the exact root reservation"
        );

        let mut slots = Vec::with_capacity(capacity);
        slots.resize_with(capacity, || None);
        Self {
            plan,
            slots,
            starts,
            observed: [0; RootCategory::COUNT],
            inbox_start,
            inbox_end,
            error: None,
        }
    }

    fn record_error(&mut self, error: RootInventoryError) {
        if self.error.is_none() {
            self.error = Some(error);
        }
    }

    fn place(&mut self, category: RootCategory, slot: &'roots mut Word) {
        let category_index = category.index();
        let observed = self.observed[category_index]
            .checked_add(1)
            .expect("process GC root category count overflow");
        self.observed[category_index] = observed;

        let target = match category {
            RootCategory::InboxMessage | RootCategory::InboxSeqTraceLabel => {
                let observed_inbox = self.observed[RootCategory::InboxMessage.index()]
                    .checked_add(self.observed[RootCategory::InboxSeqTraceLabel.index()])
                    .expect("inbox root count overflowed");
                if observed_inbox > self.plan.inbox_roots {
                    self.record_error(RootInventoryError {
                        segment: RootCountSegment::Inbox,
                        declared: self.plan.inbox_roots,
                        observed: observed_inbox,
                    });
                    return;
                }
                match category {
                    RootCategory::InboxMessage => self
                        .inbox_start
                        .checked_add(observed - 1)
                        .expect("inbox message root range overflowed"),
                    RootCategory::InboxSeqTraceLabel => self
                        .inbox_end
                        .checked_sub(observed)
                        .expect("inbox label root range underflowed"),
                    _ => unreachable!(),
                }
            }
            _ => {
                let declared = self.plan.counts.get(category);
                if self.plan.counts.zero_contracts[category_index] || observed > declared {
                    self.record_error(RootInventoryError {
                        segment: RootCountSegment::Category(category),
                        declared,
                        observed,
                    });
                    return;
                }
                self.starts[category_index]
                    .checked_add(observed - 1)
                    .expect("process GC root range overflowed")
            }
        };

        let Some(destination) = self.slots.get_mut(target) else {
            self.record_error(RootInventoryError {
                segment: RootCountSegment::Category(category),
                declared: self.plan.counts.get(category),
                observed,
            });
            return;
        };
        assert!(
            destination.is_none(),
            "disjoint root-category ranges cannot alias one slot"
        );
        *destination = Some(slot);
    }

    fn finish(
        mut self,
        lifecycle: RootLifecycle,
        x_extent: usize,
        y_extent: usize,
        zero_categories: RootZeroCategorySet,
    ) -> Result<VerifiedRootCategorySeal<'roots, Word>, RootInventoryError> {
        // Observed-count setters assume a classified plan. Reject a malformed
        // disposition before those internal preconditions can fire.
        if let Some(category) = RootCategory::ALL
            .into_iter()
            .find(|category| !self.plan.counts.classified[category.index()])
        {
            return Err(RootInventoryError {
                segment: RootCountSegment::Unclassified(category),
                declared: 1,
                observed: 0,
            });
        }
        for category in RootCategory::ALL {
            let declared_zero = self.plan.counts.zero_contracts[category.index()];
            let retained_zero = zero_categories.contains(category);
            if declared_zero != retained_zero {
                self.record_error(RootInventoryError {
                    segment: RootCountSegment::ZeroAuthority(category),
                    declared: usize::from(declared_zero),
                    observed: usize::from(retained_zero),
                });
            }
        }
        if let Some(error) = self.error {
            return Err(error);
        }

        let mut counts = self.plan.counts;
        for category in RootCategory::ALL {
            if selected_root_category_disposition(category) == RootCategoryDisposition::MutableSlots
            {
                counts.set_slot_count(category, self.observed[category.index()]);
            }
        }
        let seal = RootSealObservation {
            enumerations: 1,
            placed_slots: self
                .observed
                .iter()
                .copied()
                .try_fold(0usize, |total, count| total.checked_add(count))
                .expect("process GC total root count overflow"),
            retained_zero_categories: zero_categories.len(),
            inbox_front_slots: self.observed[RootCategory::InboxMessage.index()],
            inbox_back_slots: self.observed[RootCategory::InboxSeqTraceLabel.index()],
        };
        let report = RootReport {
            lifecycle,
            counts,
            x_extent,
            y_extent,
            seal,
        };
        self.plan.verify(report)?;

        let message_count = self.observed[RootCategory::InboxMessage.index()];
        let label_count = self.observed[RootCategory::InboxSeqTraceLabel.index()];
        let label_start = self
            .inbox_start
            .checked_add(message_count)
            .expect("inbox label root range overflowed");
        debug_assert_eq!(label_start.checked_add(label_count), Some(self.inbox_end));
        self.slots[label_start..self.inbox_end].reverse();

        let mut ranges = [RootCategoryRange::default(); RootCategory::COUNT];
        for category in RootCategory::ALL {
            ranges[category.index()] = RootCategoryRange {
                start: self.starts[category.index()],
                len: self.observed[category.index()],
            };
        }
        ranges[RootCategory::InboxMessage.index()] = RootCategoryRange {
            start: self.inbox_start,
            len: message_count,
        };
        ranges[RootCategory::InboxSeqTraceLabel.index()] = RootCategoryRange {
            start: label_start,
            len: label_count,
        };

        if let Some(hole) = self.slots.iter().position(Option::is_none) {
            let category = RootCategory::ALL
                .into_iter()
                .find(|category| {
                    let range = ranges[category.index()];
                    hole >= range.start && hole < range.start.saturating_add(range.len)
                })
                .expect("every reserved root slot belongs to one category range");
            return Err(RootInventoryError {
                segment: RootCountSegment::Category(category),
                declared: self.plan.counts.get(category),
                observed: self.observed[category.index()],
            });
        }

        Ok(VerifiedRootCategorySeal {
            slots: self.slots,
            ranges: RootCategoryRanges { ranges },
            report,
        })
    }
}

impl<'roots, Word> RootSink<'roots, Word> for RootCategorySeal<'roots, Word> {
    fn root(&mut self, category: RootCategory, slot: &'roots mut Word) {
        self.place(category, slot);
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct ExecutionWordAdmissionSink<'sink, 'roots, 'scan> {
    seal: &'sink mut RootCategorySeal<'roots, RootWord>,
    admission: &'sink mut ProcessRegionRootAdmission<'scan>,
    ordinals: [usize; RootCategory::COUNT],
    error: Option<RootInventoryAdmissionError>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl<'roots> RootSink<'roots, RootWord> for ExecutionWordAdmissionSink<'_, 'roots, '_> {
    fn root(&mut self, category: RootCategory, slot: &'roots mut RootWord) {
        let index = category.index();
        let ordinal = self.ordinals[index];
        self.ordinals[index] = ordinal
            .checked_add(1)
            .expect("execution-word root ordinal overflow");
        if self.error.is_some() {
            return;
        }
        match self.admission.admit(*slot) {
            Ok(_) => self.seal.root(category, slot),
            Err(rejection) => {
                self.error = Some(RootInventoryAdmissionError::Region {
                    category,
                    ordinal,
                    rejection,
                });
            }
        }
    }
}

/// One exact root inventory and its collector adapter.
pub(crate) struct RootInventory<'roots> {
    adapter: CollectorRootsetAdapter<'roots>,
    _zero_roots: RetainedZeroRoots<'roots>,
    #[cfg(any(feature = "unsafe-arena", feature = "term-heap-kernel-migration"))]
    ranges: RootCategoryRanges,
    #[cfg(any(test, feature = "test-observability"))]
    report: RootReport,
}

/// Unadmitted selected running scope retained only until one heap transaction
/// supplies its narrow owner-bound validator.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct RunningRootInventory<'roots> {
    scope: RootScope<'roots>,
    plan: RootCountPlan,
}

/// Result of one bounded owner-scoped deferred-message service pass.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum DeferredMessageSliceOutcome {
    Absent,
    Retry,
    Yielded { retirement_incident: bool },
    Installed { retirement_incident: bool },
}

/// Result of one bounded process-owned signal-fold message build.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum ResidentSignalFoldSliceOutcome {
    Absent,
    Retry,
    Installed { retirement_incident: bool },
}

/// Unadmitted selected hibernate scope retained until the exact collection
/// supplies its owner-bound root validator.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct HibernateRootInventory<'roots> {
    scope: RootScope<'roots>,
    plan: RootCountPlan,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl<'roots> HibernateRootInventory<'roots> {
    pub(crate) fn new(scope: RootScope<'roots>, plan: RootCountPlan) -> Self {
        Self { scope, plan }
    }

    pub(crate) fn admit(
        self,
        admission: &mut ProcessRegionRootAdmission<'_>,
    ) -> Result<RootInventory<'roots>, RootInventoryAdmissionError> {
        RootInventory::admit(self.scope, self.plan, admission)
    }
}

/// Complete selected process inventory retained by one exact Rust host.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct RustHostRootInventory<'roots> {
    scope: RootScope<'roots>,
    plan: RootCountPlan,
}

/// Result of one Rust-host-owned destination-plan build.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum RustHostOwnedBuildOutcome {
    Ready {
        source: dreamvm_term::OwnedTerm,
        retirement_incident: bool,
    },
    Precommit {
        owned: Vec<dreamvm_term::OwnedTerm>,
        plan: dreamvm_term::PreparedTermBuildPlan,
        failure: RustHostOwnedBuildPrecommitFailure,
    },
    Postcommit {
        failure: RustHostOwnedBuildPostcommitFailure,
        retirement_incident: bool,
    },
}

/// Exact precommit refusal which still owns the original native recipe.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum RustHostOwnedBuildPrecommitFailure {
    TermDomain(dreamvm_term::TermDomainClockRejection),
    Build(dreamvm_term::OwnedTermTermBuildPreparationRejection<dreamvm_atom_table::AtomTableError>),
    Inventory(RootInventoryAdmissionError),
    RootScratchAllocation,
    Install(dreamvm_term::RegionSetFragmentInstallFailure),
}

/// Exact committed failure after the destination heap already changed.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum RustHostOwnedBuildPostcommitFailure {
    Detach(dreamvm_term::RegionSetDetachedTermDetachRejection),
    Publication(dreamvm_term::OwnedTermPublicationRejection),
}

/// Exact selected send-source refusal under one RustHost inventory.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct RustHostOwnedSendPreparationFailure {
    pub(crate) source: dreamvm_term::OwnedTerm,
    pub(crate) failure: dreamvm_process::ResidentSendSourcePreparationFailure,
}

/// One bounded Rust-host send source step under its process-owned slot.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum RustHostResidentSendDetachOutcome {
    Retry {
        work_charged: usize,
    },
    Ready {
        work_charged: usize,
        sources: dreamvm_process::ResidentSendSources,
    },
}

#[cfg(feature = "term-heap-kernel-migration")]
fn build_deferred_message_slice<'roots>(
    heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    term_lease: &dreamvm_term::SchedulerTermLease,
    atom_table: &dreamvm_atom_table::AtomTable,
    plan: dreamvm_term::PreparedTermBuildPlan,
    root_map: dreamvm_term::TermBuildRootMap,
    admit: impl FnOnce(
        &mut ProcessRegionRootAdmission<'_>,
    ) -> Result<RootInventory<'roots>, RootInventoryAdmissionError>,
) -> Result<(dreamvm_gc::ProcessBuiltTerm, bool), ()> {
    use dreamvm_gc::ProcessRegionTermBuildPreparationFailure as PreparationFailure;

    let mut retained_zero_roots = None;
    let prepared = heap_scope.prepare_term_build(
        term_lease,
        plan,
        root_map,
        |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
        |admission| {
            let inventory = admit(admission).map_err(|_| ())?;
            let (roots, zero_roots) = inventory.into_process_region_install_parts();
            retained_zero_roots = Some(zero_roots);
            Ok::<_, ()>(roots)
        },
    );
    let prepared = match prepared {
        Ok(prepared) => prepared,
        Err(
            PreparationFailure::TermDomain(_)
            | PreparationFailure::Plan(_)
            | PreparationFailure::Pins(_)
            | PreparationFailure::Inventory(_)
            | PreparationFailure::RootScratchAllocationFailure,
        ) => return Err(()),
    };
    let retained_zero_roots = retained_zero_roots.ok_or(())?;
    let commit = prepared.build().map_err(|_| ())?;
    let (built, _objects, _words, retirement_incident) = commit.into_parts();
    drop(retained_zero_roots);
    Ok((built, retirement_incident))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn drive_deferred_message_slice(
    scope: RootScope<'_>,
    root_plan: RootCountPlan,
    heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    term_lease: &dreamvm_term::SchedulerTermLease,
    atom_table: &dreamvm_atom_table::AtomTable,
    index: usize,
    id: u64,
) -> DeferredMessageSliceOutcome {
    let RootScope {
        process,
        execution,
        table,
    } = scope;
    let ProcessRootScope { process } = process;
    let Some(prepared) = process.prepare_selected_deferred_message_builder(id) else {
        return DeferredMessageSliceOutcome::Absent;
    };
    let Ok((prepared, builder_offset)) = prepared else {
        return DeferredMessageSliceOutcome::Retry;
    };
    let (plan, local_roots, reductions, disposition) = prepared.into_parts();
    let Ok(root_map) = root_plan.deferred_message_term_build_root_map(builder_offset, local_roots)
    else {
        return DeferredMessageSliceOutcome::Retry;
    };
    let message_count = match disposition {
        dreamvm_error::DeferredMessageBuildDisposition::Yielded => None,
        dreamvm_error::DeferredMessageBuildDisposition::Complete { message_count } => {
            Some(message_count)
        }
    };
    let mut publication = match message_count {
        None => None,
        Some(message_count) => {
            match process
                .inbox
                .reserve_deferred_message_publication(index, id, message_count)
            {
                Ok(publication) => Some(publication),
                Err(()) => return DeferredMessageSliceOutcome::Retry,
            }
        }
    };
    let build_scope = RootScope {
        process: ProcessRootScope {
            process: &mut *process,
        },
        execution,
        table,
    };
    let built = build_deferred_message_slice(
        heap_scope,
        term_lease,
        atom_table,
        plan,
        root_map,
        |admission| RootInventory::admit(build_scope, root_plan, admission),
    );
    let (built, retirement_incident) = match built {
        Ok(built) => built,
        Err(()) => {
            if let Some(publication) = publication.take() {
                let _ = process
                    .inbox
                    .cancel_deferred_message_publication(publication);
            }
            return DeferredMessageSliceOutcome::Retry;
        }
    };
    match disposition {
        dreamvm_error::DeferredMessageBuildDisposition::Yielded => {
            process.commit_selected_deferred_message_yield(id, built, reductions);
            DeferredMessageSliceOutcome::Yielded {
                retirement_incident,
            }
        }
        dreamvm_error::DeferredMessageBuildDisposition::Complete { message_count } => {
            let mut messages = [heap_scope.nil(); 2];
            if heap_scope
                .unpack_built_tuple_into_slice(built, &mut messages[..message_count])
                .is_err()
            {
                panic!("a deferred-message plan selected its exact tuple arity");
            }
            process.inbox.publish_deferred_messages(
                publication
                    .take()
                    .expect("a complete deferred slice reserved publication"),
                &messages[..message_count],
            );
            process.finish_selected_deferred_message_builder(id, reductions);
            DeferredMessageSliceOutcome::Installed {
                retirement_incident,
            }
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn drive_resident_signal_fold_slice<'roots>(
    scope: RootScope<'roots>,
    root_plan: RootCountPlan,
    heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    term_lease: &dreamvm_term::SchedulerTermLease,
    atom_table: &dreamvm_atom_table::AtomTable,
    request: dreamvm_process::ResidentSignalFoldRequest,
    message_plan: dreamvm_process::ResidentSignalFoldMessagePlan,
    priority: bool,
    monitor_ref: Option<dreamvm_term::Ref>,
) -> ResidentSignalFoldSliceOutcome {
    let RootScope {
        process,
        execution,
        table,
    } = scope;
    let ProcessRootScope { process } = process;
    if process.resident_signal_fold_request() != Some(request) {
        return ResidentSignalFoldSliceOutcome::Absent;
    }
    let mut publication =
        match process.reserve_resident_signal_fold_publication(request, priority, monitor_ref) {
            Ok(publication) => Some(publication),
            Err(()) => return ResidentSignalFoldSliceOutcome::Retry,
        };
    let (plan, root_count) = message_plan.into_parts();
    let Ok(root_map) = root_plan.resident_signal_fold_term_build_root_map(root_count) else {
        let _ = process.cancel_resident_signal_fold_publication(
            publication
                .take()
                .expect("one signal-fold map rejection retains its reservation"),
        );
        return ResidentSignalFoldSliceOutcome::Retry;
    };
    let build_scope = RootScope {
        process: ProcessRootScope {
            process: &mut *process,
        },
        execution,
        table,
    };
    let built = build_deferred_message_slice(
        heap_scope,
        term_lease,
        atom_table,
        plan,
        root_map,
        |admission| RootInventory::admit(build_scope, root_plan, admission),
    );
    let (built, retirement_incident) = match built {
        Ok(built) => built,
        Err(()) => {
            let _ = process.cancel_resident_signal_fold_publication(
                publication
                    .take()
                    .expect("one failed signal-fold build retains its reservation"),
            );
            return ResidentSignalFoldSliceOutcome::Retry;
        }
    };
    let mut message = [heap_scope.nil()];
    if heap_scope
        .unpack_built_tuple_into_slice(built, &mut message)
        .is_err()
    {
        panic!("one signal-fold plan selects its single-message tuple");
    }
    process.publish_resident_signal_fold(
        request,
        publication
            .take()
            .expect("one completed signal fold retains its reservation"),
        message[0],
    );
    ResidentSignalFoldSliceOutcome::Installed {
        retirement_incident,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl<'roots> RustHostRootInventory<'roots> {
    pub(crate) fn new(scope: RootScope<'roots>, plan: RootCountPlan) -> Self {
        Self { scope, plan }
    }

    pub(crate) fn admit(
        self,
        admission: &mut ProcessRegionRootAdmission<'_>,
    ) -> Result<RootInventory<'roots>, RootInventoryAdmissionError> {
        RootInventory::admit(self.scope, self.plan, admission)
    }

    /// Build one deferred-message slice under this host's complete inventory.
    pub(crate) fn build_deferred_message_slice(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        atom_table: &dreamvm_atom_table::AtomTable,
        plan: dreamvm_term::PreparedTermBuildPlan,
        root_map: dreamvm_term::TermBuildRootMap,
    ) -> Result<(dreamvm_gc::ProcessBuiltTerm, bool), ()> {
        build_deferred_message_slice(
            heap_scope,
            term_lease,
            atom_table,
            plan,
            root_map,
            |admission| self.admit(admission),
        )
    }

    /// Build one selected signal-fold message from its process-owned roots.
    pub(crate) fn build_resident_signal_fold(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        atom_table: &dreamvm_atom_table::AtomTable,
        plan: dreamvm_term::PreparedTermBuildPlan,
        root_count: usize,
    ) -> Result<(dreamvm_gc::ProcessBuiltTerm, bool), ()> {
        let root_map = self
            .plan
            .resident_signal_fold_term_build_root_map(root_count)
            .map_err(|_| ())?;
        build_deferred_message_slice(
            heap_scope,
            term_lease,
            atom_table,
            plan,
            root_map,
            |admission| self.admit(admission),
        )
    }

    /// Drive one retained host-owned deferred-message placeholder.
    pub(crate) fn drive_deferred_message_slice(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        atom_table: &dreamvm_atom_table::AtomTable,
        index: usize,
        id: u64,
    ) -> DeferredMessageSliceOutcome {
        drive_deferred_message_slice(
            self.scope, self.plan, heap_scope, term_lease, atom_table, index, id,
        )
    }

    /// Drive one host-owned signal-fold message under complete inventory.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn drive_resident_signal_fold_slice(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        atom_table: &dreamvm_atom_table::AtomTable,
        request: dreamvm_process::ResidentSignalFoldRequest,
        message_plan: dreamvm_process::ResidentSignalFoldMessagePlan,
        priority: bool,
        monitor_ref: Option<dreamvm_term::Ref>,
    ) -> ResidentSignalFoldSliceOutcome {
        drive_resident_signal_fold_slice(
            self.scope,
            self.plan,
            heap_scope,
            term_lease,
            atom_table,
            request,
            message_plan,
            priority,
            monitor_ref,
        )
    }

    /// Build and detach one native recipe without exposing a resident word.
    pub(crate) fn build_owned_plan(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        atom_table: &dreamvm_atom_table::AtomTable,
        owned: Vec<dreamvm_term::OwnedTerm>,
        plan: dreamvm_term::PreparedTermBuildPlan,
    ) -> RustHostOwnedBuildOutcome {
        use dreamvm_gc::{
            ProcessRecoverableOwnedTermBuildFailure,
            ProcessRegionOwnedTermTermBuildPreparationFailure as PreparationFailure,
        };

        let mut owned = Some(owned);
        let mut plan = Some(plan);
        let mut retained_zero_roots = None;
        let installer = heap_scope.prepare_guarded_owned_term_term_build(
            term_lease,
            &mut owned,
            &mut plan,
            |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
            |admission| {
                let inventory = self.admit(admission)?;
                let (roots, zero_roots) = inventory.into_process_region_install_parts();
                retained_zero_roots = Some(zero_roots);
                Ok(roots)
            },
        );
        let installer = match installer {
            Ok(installer) => installer,
            Err(failure) => {
                let failure = match failure {
                    PreparationFailure::TermDomain(failure) => {
                        RustHostOwnedBuildPrecommitFailure::TermDomain(failure)
                    }
                    PreparationFailure::Build(failure) => {
                        RustHostOwnedBuildPrecommitFailure::Build(failure)
                    }
                    PreparationFailure::Inventory(failure) => {
                        RustHostOwnedBuildPrecommitFailure::Inventory(failure)
                    }
                    PreparationFailure::RootScratchAllocationFailure => {
                        RustHostOwnedBuildPrecommitFailure::RootScratchAllocation
                    }
                };
                return RustHostOwnedBuildOutcome::Precommit {
                    owned: owned
                        .take()
                        .expect("a rejected RustHost build retains its owned roles"),
                    plan: plan
                        .take()
                        .expect("a rejected RustHost build retains its semantic plan"),
                    failure,
                };
            }
        };
        let retained_zero_roots =
            retained_zero_roots.expect("a prepared RustHost encoding admitted every process root");
        let outcome = match installer.build_owned() {
            Ok((source, _objects, _words, retirement_incident)) => {
                RustHostOwnedBuildOutcome::Ready {
                    source,
                    retirement_incident,
                }
            }
            Err(ProcessRecoverableOwnedTermBuildFailure::Install {
                owned,
                plan,
                failure,
            }) => RustHostOwnedBuildOutcome::Precommit {
                owned,
                plan,
                failure: RustHostOwnedBuildPrecommitFailure::Install(failure),
            },
            Err(ProcessRecoverableOwnedTermBuildFailure::Detach {
                failure,
                retirement_incident,
            }) => RustHostOwnedBuildOutcome::Postcommit {
                failure: RustHostOwnedBuildPostcommitFailure::Detach(failure),
                retirement_incident,
            },
            Err(ProcessRecoverableOwnedTermBuildFailure::Publication {
                failure,
                retirement_incident,
            }) => RustHostOwnedBuildOutcome::Postcommit {
                failure: RustHostOwnedBuildPostcommitFailure::Publication(failure),
                retirement_incident,
            },
        };
        drop(retained_zero_roots);
        outcome
    }

    /// Install one already-owned send into a fresh process detach generation.
    ///
    /// The root plan deliberately describes the pre-install process. The
    /// caller returns to the scheduler immediately after success so the next
    /// pass recounts every root added by the lower transaction before any
    /// progress or collection is permitted.
    pub(crate) fn start_owned_send_source_detach(
        self,
        term_context: &dreamvm_process::ProcessTermContext<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        source: dreamvm_term::OwnedTerm,
        ordinary_trace_count: usize,
    ) -> Result<dreamvm_process::ResidentSendSourceDetachRequest, RustHostOwnedSendPreparationFailure>
    {
        let Self { scope, plan } = self;
        let RootScope {
            process,
            execution,
            table,
        } = scope;
        let ProcessRootScope { process } = process;
        let ExecutionRoots::RustHost { native_owner } = execution else {
            unreachable!("a RustHost send terminal requires its exact inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::rust_host(process),
            "a RustHost send terminal retains its complete process root plan"
        );
        let request = match process.prepare_resident_send_source_detach_slot() {
            Ok(request) => request,
            Err(()) => {
                return Err(RustHostOwnedSendPreparationFailure {
                    source,
                    failure: dreamvm_process::ResidentSendSourcePreparationFailure::Storage,
                });
            }
        };
        let detach = term_context
            .start_owned_resident_send_source_detach(
                process,
                term_lease,
                source,
                ordinary_trace_count,
                dreamvm_process::ResidentSendSeqTraceEffect::AdvanceAndEmit,
            )
            .map_err(|failure| {
                let (source, failure) = failure.into_parts();
                RustHostOwnedSendPreparationFailure { source, failure }
            })?;
        process.install_resident_send_source_detach(request, detach);
        drop((native_owner, table));
        Ok(request)
    }

    /// Advance one installed process-owned Rust-host send detach.
    pub(crate) fn advance_owned_send_source_detach(
        self,
        term_context: &dreamvm_process::ProcessTermContext<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        request: dreamvm_process::ResidentSendSourceDetachRequest,
    ) -> Result<
        RustHostResidentSendDetachOutcome,
        dreamvm_process::ResidentSendSourcePreparationFailure,
    > {
        let Self { scope, plan } = self;
        let RootScope {
            process,
            execution,
            table,
        } = scope;
        let ProcessRootScope { process } = process;
        let ExecutionRoots::RustHost { native_owner } = execution else {
            unreachable!("a RustHost send detach requires its exact inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::rust_host(process),
            "a RustHost send detach retains its complete process root plan"
        );
        if !process.resident_send_source_detach_installed(request) {
            drop((native_owner, table));
            return Err(
                dreamvm_process::ResidentSendSourcePreparationFailure::Detach(
                    dreamvm_gc::ProcessOwnedTermCohortDetachFailure::Fragment(
                        dreamvm_term::RegionSetFragmentDetachRejection::OwnerStorageInvariant,
                    ),
                ),
            );
        }
        let refresh_work = process
            .with_resident_send_source_detach_mut(request, |detach| {
                term_context
                    .refresh_exact_resident_send_source_detach_after_collection(term_lease, detach)
            })
            .map_err(|_| {
                dreamvm_process::ResidentSendSourcePreparationFailure::Detach(
                    dreamvm_gc::ProcessOwnedTermCohortDetachFailure::Fragment(
                        dreamvm_term::RegionSetFragmentDetachRejection::OwnerStorageInvariant,
                    ),
                )
            })??;
        let progress = process
            .with_resident_send_source_detach_mut(request, |detach| {
                term_context.advance_exact_resident_send_source_detach(term_lease, detach)
            })
            .map_err(|_| {
                dreamvm_process::ResidentSendSourcePreparationFailure::Detach(
                    dreamvm_gc::ProcessOwnedTermCohortDetachFailure::Fragment(
                        dreamvm_term::RegionSetFragmentDetachRejection::OwnerStorageInvariant,
                    ),
                )
            })??;
        let charged = |work| {
            refresh_work
                .checked_add(work)
                .expect("RustHost send detach charge fits usize")
        };
        let outcome = match progress {
            dreamvm_process::ResidentSendSourceDetachProgress::Pending { work_charged }
            | dreamvm_process::ResidentSendSourceDetachProgress::NeedEntryAllocation {
                work_charged,
            } => RustHostResidentSendDetachOutcome::Retry {
                work_charged: charged(work_charged),
            },
            dreamvm_process::ResidentSendSourceDetachProgress::NeedCapacity {
                work_charged,
                need,
            } => {
                process
                    .with_resident_send_source_detach_mut(request, |detach| {
                        term_context
                            .reserve_exact_resident_send_source_detach_capacity(detach, need)
                    })
                    .map_err(|_| {
                        dreamvm_process::ResidentSendSourcePreparationFailure::Detach(
                            dreamvm_gc::ProcessOwnedTermCohortDetachFailure::Fragment(
                                dreamvm_term::RegionSetFragmentDetachRejection::OwnerStorageInvariant,
                            ),
                        )
                    })??;
                RustHostResidentSendDetachOutcome::Retry {
                    work_charged: charged(work_charged),
                }
            }
            dreamvm_process::ResidentSendSourceDetachProgress::NeedResidentSemanticRoot {
                work_charged,
                need,
                placeholder_prepared,
            } => {
                process
                    .with_resident_send_source_detach_mut(request, |detach| {
                        if placeholder_prepared {
                            term_context
                                .fulfill_exact_resident_send_source_detach_semantic_root(
                                    term_lease,
                                    detach,
                                    &need,
                                )
                        } else {
                            term_context
                                .prepare_exact_resident_send_source_detach_semantic_root(
                                    detach,
                                    &need,
                                )
                        }
                    })
                    .map_err(|_| {
                        dreamvm_process::ResidentSendSourcePreparationFailure::Detach(
                            dreamvm_gc::ProcessOwnedTermCohortDetachFailure::Fragment(
                                dreamvm_term::RegionSetFragmentDetachRejection::OwnerStorageInvariant,
                            ),
                        )
                    })??;
                RustHostResidentSendDetachOutcome::Retry {
                    work_charged: charged(work_charged),
                }
            }
            dreamvm_process::ResidentSendSourceDetachProgress::Ready { work_charged } => {
                let detach = process
                    .take_resident_send_source_detach(request)
                    .map_err(|_| {
                        dreamvm_process::ResidentSendSourcePreparationFailure::Detach(
                            dreamvm_gc::ProcessOwnedTermCohortDetachFailure::Fragment(
                                dreamvm_term::RegionSetFragmentDetachRejection::OwnerStorageInvariant,
                            ),
                        )
                    })?;
                let sources = term_context
                    .finish_exact_resident_send_source_detach(process, term_lease, detach)?;
                RustHostResidentSendDetachOutcome::Ready {
                    work_charged: charged(work_charged),
                    sources,
                }
            }
        };
        drop((native_owner, table));
        Ok(outcome)
    }
}

/// Why the complete running inventory could not prepare one receive removal.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum RunningResidentReceivePreparationFailure {
    /// The task-private candidate request no longer names its register root.
    Candidate(dreamvm_interp::ResidentReceiveFailure),
    /// The process-owned source could not prevalidate or detach its trace roles.
    Source(dreamvm_process::ResidentReceiveRemovalPreparationFailure),
}

/// Why the complete running inventory could not detach one send cohort.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum RunningResidentSendPreparationFailure {
    Request(dreamvm_interp::SelectedSendFailure),
    Source(dreamvm_process::ResidentSendSourcePreparationFailure),
}

/// One bounded ordinary-send source step under the complete running holder.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum RunningResidentSendDetachOutcome {
    Retry {
        work_charged: usize,
    },
    Ready {
        work_charged: usize,
        sources: dreamvm_process::ResidentSendSources,
    },
}

/// Why one complete running inventory could not advance Rustler load-info.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum RunningResidentNifInitPreparationFailure {
    Request(dreamvm_interp::ResidentNifInitFailure),
    Source(dreamvm_gc::ProcessOwnedTermCohortDetachFailure),
}

/// One bounded Rustler load-info detach step under its owning interpreter.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum RunningResidentNifInitDetachOutcome {
    Retry { work_charged: usize },
    DocumentReady { work_charged: usize },
}

/// Why one complete running inventory could not advance persistent-term input.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum RunningResidentPersistentTermDetachFailure {
    Request(dreamvm_interp::ResidentPersistentTermFailure),
    Source {
        failure: dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
        work_charged: usize,
        retry_safe: bool,
    },
}

#[cfg(feature = "term-heap-kernel-migration")]
fn cohort_detach_allocation_failure(
    failure: &dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
) -> bool {
    matches!(
        failure,
        dreamvm_gc::ProcessOwnedTermCohortDetachFailure::Scratch
            | dreamvm_gc::ProcessOwnedTermCohortDetachFailure::Cohort(
                dreamvm_term::OwnedTermCohortRejection::Storage,
            )
            | dreamvm_gc::ProcessOwnedTermCohortDetachFailure::Fragment(
                dreamvm_term::RegionSetFragmentDetachRejection::AllocationFailure,
            )
    )
}

/// One bounded persistent-term input detach step under its owning interpreter.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum RunningResidentPersistentTermDetachOutcome {
    Retry { work_charged: usize },
    SourcesReady { work_charged: usize },
}

/// Failure while detaching the exact Rustler call argument cohort.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum RunningResidentRustlerCallDetachFailure {
    Request(dreamvm_interp::ResidentStatelessBifFailure),
    Source {
        failure: dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
        work_charged: usize,
        retry_safe: bool,
    },
}

/// Charged progress of the retained Rustler argument cohort.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum RunningResidentRustlerCallDetachOutcome {
    Retry { work_charged: usize },
    SourcesReady { work_charged: usize },
}

/// Why the exact running inventory could not detach configuration sources.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum RunningResidentConfigFdDetachFailure {
    Request(dreamvm_interp::ResidentStatelessBifFailure),
    Source {
        failure: dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
        work_charged: usize,
        retry_safe: bool,
    },
}

/// One bounded configuration source detach under its current holder.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum RunningResidentConfigFdDetachOutcome {
    Retry { work_charged: usize },
    SourcesReady { work_charged: usize },
}

/// Failure at the exact call-argument detach boundary.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum RunningSelectedCallTraceSourceFailure {
    Request(dreamvm_interp::SelectedCallTraceEmissionFailure),
    Source {
        failure: dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
        work_charged: usize,
        retry_safe: bool,
    },
}

/// Why the complete running inventory could not advance a trace-pattern source.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum RunningSelectedTracePatternDetachFailure {
    Request(dreamvm_interp::SelectedTracePatternSourceFailure),
    Source {
        failure: dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
        work_charged: usize,
        retry_safe: bool,
    },
}

/// One bounded selected trace-pattern source detach step.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum RunningSelectedTracePatternDetachOutcome {
    Retry { work_charged: usize },
    SourceReady { work_charged: usize },
}

/// Why the complete running inventory could not qualify one native send.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct RunningResidentOwnedSendPreparationFailure {
    pub(crate) source: dreamvm_term::OwnedTerm,
    pub(crate) failure: dreamvm_process::ResidentSendSourcePreparationFailure,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl<'roots> RunningRootInventory<'roots> {
    pub(crate) fn new(scope: RootScope<'roots>, plan: RootCountPlan) -> Self {
        Self { scope, plan }
    }

    /// Fulfill one exact resident-map semantic placeholder under this
    /// complete category partition.
    ///
    /// Raw global ordinals remain inside this typed join. The GC facade sees
    /// only the source and target positions derived from the verified
    /// `ResidentMapUpdate` range, and the term owner writes the target only
    /// after revalidating the logical need.
    pub(crate) fn fulfill_map_update_semantic_root(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        admission: &mut MapUpdateSemanticRootAdmission,
    ) -> Result<
        (),
        dreamvm_gc::ProcessRegionMapUpdateSemanticRootFailure<RootInventoryAdmissionError>,
    > {
        if !admission.begin_fulfillment() {
            return Err(dreamvm_gc::ProcessRegionMapUpdateSemanticRootFailure::RootOrdinal);
        }
        let retained = heap_scope.fulfill_map_update_resident_semantic_root(
            term_lease,
            admission.update_generation(),
            admission.source_role(),
            admission.need(),
            |owner_admission| {
                let inventory = self.admit(owner_admission)?;
                let source = inventory
                    .category_global_ordinal(
                        RootCategory::ResidentMapUpdate,
                        admission.source_category_ordinal(),
                    )
                    .ok_or(RootInventoryAdmissionError::Inventory(RootInventoryError {
                        segment: RootCountSegment::Category(RootCategory::ResidentMapUpdate),
                        declared: admission.source_category_ordinal(),
                        observed: inventory.ranges.ranges[RootCategory::ResidentMapUpdate.index()]
                            .len,
                    }))?;
                let target = inventory
                    .category_global_ordinal(
                        RootCategory::ResidentMapUpdate,
                        admission.target_category_ordinal(),
                    )
                    .ok_or(RootInventoryAdmissionError::Inventory(RootInventoryError {
                        segment: RootCountSegment::Category(RootCategory::ResidentMapUpdate),
                        declared: admission.target_category_ordinal(),
                        observed: inventory.ranges.ranges[RootCategory::ResidentMapUpdate.index()]
                            .len,
                    }))?;
                let (roots, zero) = inventory.into_process_region_install_parts();
                Ok((roots, zero, source, target))
            },
        );
        let retained = match retained {
            Ok(retained) => retained,
            Err(failure) => {
                admission.restore_unfulfilled();
                return Err(failure);
            }
        };
        drop(retained);
        admission.mark_fulfilled();
        Ok(())
    }

    /// Fulfill one exact ordinary lexical descendant root.
    pub(crate) fn fulfill_lexical_semantic_root(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        admission: &mut LexicalSemanticRootAdmission,
    ) -> Result<
        (),
        dreamvm_gc::ProcessRegionMapUpdateSemanticRootFailure<RootInventoryAdmissionError>,
    > {
        if !admission.begin_fulfillment() {
            return Err(dreamvm_gc::ProcessRegionMapUpdateSemanticRootFailure::RootOrdinal);
        }
        let retained = heap_scope.fulfill_map_update_resident_semantic_root(
            term_lease,
            u64::try_from(admission.resume_ip())
                .ok()
                .and_then(|ip| ip.checked_add(1))
                .ok_or(dreamvm_gc::ProcessRegionMapUpdateSemanticRootFailure::RootOrdinal)?,
            admission.source_role(),
            admission.need(),
            |owner_admission| {
                let inventory = self.admit(owner_admission)?;
                let source = inventory
                    .category_global_ordinal(
                        RootCategory::ResidentLexicalSemantic,
                        admission.source_role(),
                    )
                    .ok_or(RootInventoryAdmissionError::Inventory(RootInventoryError {
                        segment: RootCountSegment::Category(RootCategory::ResidentLexicalSemantic),
                        declared: admission.source_role(),
                        observed: inventory.ranges.ranges
                            [RootCategory::ResidentLexicalSemantic.index()]
                        .len,
                    }))?;
                let target = inventory
                    .category_global_ordinal(
                        RootCategory::ResidentLexicalSemantic,
                        admission.target_role(),
                    )
                    .ok_or(RootInventoryAdmissionError::Inventory(RootInventoryError {
                        segment: RootCountSegment::Category(RootCategory::ResidentLexicalSemantic),
                        declared: admission.target_role(),
                        observed: inventory.ranges.ranges
                            [RootCategory::ResidentLexicalSemantic.index()]
                        .len,
                    }))?;
                let (roots, zero) = inventory.into_process_region_install_parts();
                Ok((roots, zero, source, target))
            },
        );
        match retained {
            Ok(retained) => {
                drop(retained);
                admission.mark_fulfilled();
                Ok(())
            }
            Err(failure) => {
                admission.restore_unfulfilled();
                Err(failure)
            }
        }
    }

    /// Fulfill one GetMapElements semantic placeholder under its category.
    pub(crate) fn fulfill_get_map_elements_semantic_root(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        admission: &mut dreamvm_interp::GetMapElementsSemanticRootAdmission,
    ) -> Result<
        (),
        dreamvm_gc::ProcessRegionMapUpdateSemanticRootFailure<RootInventoryAdmissionError>,
    > {
        if !admission.begin_fulfillment() {
            return Err(dreamvm_gc::ProcessRegionMapUpdateSemanticRootFailure::RootOrdinal);
        }
        let retained = heap_scope.fulfill_map_update_resident_semantic_root(
            term_lease,
            admission.update_generation(),
            admission.source_role(),
            admission.need(),
            |owner_admission| {
                let inventory = self.admit(owner_admission)?;
                let category = RootCategory::ResidentGetMapElementsSource;
                let source = inventory
                    .category_global_ordinal(category, admission.source_category_ordinal())
                    .ok_or(RootInventoryAdmissionError::Inventory(RootInventoryError {
                        segment: RootCountSegment::Category(category),
                        declared: admission.source_category_ordinal(),
                        observed: inventory.ranges.ranges[category.index()].len,
                    }))?;
                let target = inventory
                    .category_global_ordinal(category, admission.target_category_ordinal())
                    .ok_or(RootInventoryAdmissionError::Inventory(RootInventoryError {
                        segment: RootCountSegment::Category(category),
                        declared: admission.target_category_ordinal(),
                        observed: inventory.ranges.ranges[category.index()].len,
                    }))?;
                let (roots, zero) = inventory.into_process_region_install_parts();
                Ok((roots, zero, source, target))
            },
        );
        let retained = match retained {
            Ok(retained) => retained,
            Err(failure) => {
                admission.restore_unfulfilled();
                return Err(failure);
            }
        };
        drop(retained);
        admission.mark_fulfilled();
        Ok(())
    }

    /// Fulfill one yielding-map snapshot semantic placeholder under its
    /// verified `YieldingBif` category partition.
    pub(crate) fn fulfill_yielding_map_snapshot_semantic_root(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        capability: &dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
        admission: &mut dreamvm_interp::YieldingMapSnapshotSemanticRootAdmission,
    ) -> Result<
        (),
        dreamvm_gc::ProcessRegionMapUpdateSemanticRootFailure<RootInventoryAdmissionError>,
    > {
        let retained = heap_scope.fulfill_lexical_map_update_resident_semantic_root(
            term_lease,
            capability,
            admission.generation(),
            admission.source_role(),
            admission.need(),
            |owner_admission| {
                let inventory = self.admit(owner_admission)?;
                let category = RootCategory::YieldingBif;
                let source = inventory
                    .category_global_ordinal(category, admission.source_category_ordinal())
                    .ok_or(RootInventoryAdmissionError::Inventory(RootInventoryError {
                        segment: RootCountSegment::Category(category),
                        declared: admission.source_category_ordinal(),
                        observed: inventory.ranges.ranges[category.index()].len,
                    }))?;
                let target = inventory
                    .category_global_ordinal(category, admission.target_category_ordinal())
                    .ok_or(RootInventoryAdmissionError::Inventory(RootInventoryError {
                        segment: RootCountSegment::Category(category),
                        declared: admission.target_category_ordinal(),
                        observed: inventory.ranges.ranges[category.index()].len,
                    }))?;
                let (roots, zero) = inventory.into_process_region_install_parts();
                Ok((roots, zero, source, target))
            },
        )?;
        drop(retained);
        admission.mark_fulfilled();
        Ok(())
    }

    /// Fulfill one yielding semantic-pair descendant under `YieldingBif`.
    pub(crate) fn fulfill_yielding_semantic_pair_root(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        admission: &mut dreamvm_interp::YieldingSemanticPairRootAdmission,
    ) -> Result<
        (),
        dreamvm_gc::ProcessRegionMapUpdateSemanticRootFailure<RootInventoryAdmissionError>,
    > {
        let retained = heap_scope.fulfill_map_update_resident_semantic_root(
            term_lease,
            admission.generation(),
            admission.source_role(),
            admission.need(),
            |owner_admission| {
                let inventory = self.admit(owner_admission)?;
                let category = RootCategory::YieldingBif;
                let source = inventory
                    .category_global_ordinal(category, admission.source_category_ordinal())
                    .ok_or(RootInventoryAdmissionError::Inventory(RootInventoryError {
                        segment: RootCountSegment::Category(category),
                        declared: admission.source_category_ordinal(),
                        observed: inventory.ranges.ranges[category.index()].len,
                    }))?;
                let target = inventory
                    .category_global_ordinal(category, admission.target_category_ordinal())
                    .ok_or(RootInventoryAdmissionError::Inventory(RootInventoryError {
                        segment: RootCountSegment::Category(category),
                        declared: admission.target_category_ordinal(),
                        observed: inventory.ranges.ranges[category.index()].len,
                    }))?;
                let (roots, zero) = inventory.into_process_region_install_parts();
                Ok((roots, zero, source, target))
            },
        )?;
        drop(retained);
        admission.mark_fulfilled();
        Ok(())
    }

    /// Fulfill one portable-hash Hybrid child under `YieldingBif`.
    pub(crate) fn fulfill_yielding_portable_hash_root(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        admission: &mut dreamvm_interp::YieldingPortableHashRootAdmission,
    ) -> Result<
        (),
        dreamvm_gc::ProcessRegionMapUpdateSemanticRootFailure<RootInventoryAdmissionError>,
    > {
        let retained = heap_scope.fulfill_map_update_resident_semantic_root(
            term_lease,
            admission.generation(),
            0,
            admission.need(),
            |owner_admission| {
                let inventory = self.admit(owner_admission)?;
                let category = RootCategory::YieldingBif;
                let source = inventory
                    .category_global_ordinal(category, admission.source_category_ordinal())
                    .ok_or(RootInventoryAdmissionError::Inventory(RootInventoryError {
                        segment: RootCountSegment::Category(category),
                        declared: admission.source_category_ordinal(),
                        observed: inventory.ranges.ranges[category.index()].len,
                    }))?;
                let target = inventory
                    .category_global_ordinal(category, admission.target_category_ordinal())
                    .ok_or(RootInventoryAdmissionError::Inventory(RootInventoryError {
                        segment: RootCountSegment::Category(category),
                        declared: admission.target_category_ordinal(),
                        observed: inventory.ranges.ranges[category.index()].len,
                    }))?;
                let (roots, zero) = inventory.into_process_region_install_parts();
                Ok((roots, zero, source, target))
            },
        )?;
        drop(retained);
        admission.mark_fulfilled();
        Ok(())
    }

    /// Install one holder-private map point under the complete inventory.
    ///
    /// All retained ordinals are local to `ResidentMapUpdate`. Translation to
    /// raw global positions occurs only inside this typed stopped join.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn install_map_update_point(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        update_generation: u64,
        current_map_category_ordinal: usize,
        key_category_ordinal: usize,
        value_category_ordinal: usize,
        hash: u64,
        route: dreamvm_term::PreparedMapUpdatePointRoute,
        promotion: Option<dreamvm_term::PreparedMapUpdateFlatPromotion>,
    ) -> Result<
        dreamvm_gc::ProcessRegionMapUpdatePointCommit,
        dreamvm_gc::ProcessRegionMapUpdatePointFailure<RootInventoryAdmissionError>,
    > {
        let (_, commit) = heap_scope.install_map_update_point(
            term_lease,
            update_generation,
            hash,
            route,
            promotion,
            |owner_admission| {
                let inventory = self.admit(owner_admission)?;
                let translate = |category_ordinal| {
                    inventory
                        .category_global_ordinal(RootCategory::ResidentMapUpdate, category_ordinal)
                        .ok_or(RootInventoryAdmissionError::Inventory(RootInventoryError {
                            segment: RootCountSegment::Category(RootCategory::ResidentMapUpdate),
                            declared: category_ordinal,
                            observed: inventory.ranges.ranges
                                [RootCategory::ResidentMapUpdate.index()]
                            .len,
                        }))
                };
                let current = translate(current_map_category_ordinal)?;
                let key = translate(key_category_ordinal)?;
                let value = translate(value_category_ordinal)?;
                let (roots, zero) = inventory.into_process_region_install_parts();
                Ok((roots, zero, current, key, value))
            },
        )?;
        Ok(commit)
    }

    /// Install one selected point deletion under the complete running roots.
    ///
    /// The source and key roles may alias when a map is used as its own key.
    pub(crate) fn install_map_remove_point(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        update_generation: u64,
        current_map_category_ordinal: usize,
        key_category_ordinal: usize,
        hash: u64,
        route: dreamvm_term::PreparedMapUpdatePointRoute,
    ) -> Result<
        dreamvm_gc::ProcessRegionMapUpdatePointCommit,
        dreamvm_gc::ProcessRegionMapUpdatePointFailure<RootInventoryAdmissionError>,
    > {
        let (_, commit) = heap_scope.install_map_remove_point(
            term_lease,
            update_generation,
            hash,
            route,
            |owner_admission| {
                let inventory = self.admit(owner_admission)?;
                let translate = |category_ordinal| {
                    inventory
                        .category_global_ordinal(RootCategory::ResidentMapUpdate, category_ordinal)
                        .ok_or(RootInventoryAdmissionError::Inventory(RootInventoryError {
                            segment: RootCountSegment::Category(RootCategory::ResidentMapUpdate),
                            declared: category_ordinal,
                            observed: inventory.ranges.ranges
                                [RootCategory::ResidentMapUpdate.index()]
                            .len,
                        }))
                };
                let current = translate(current_map_category_ordinal)?;
                let key = translate(key_category_ordinal)?;
                let (roots, zero) = inventory.into_process_region_install_parts();
                Ok((roots, zero, current, key))
            },
        )?;
        Ok(commit)
    }

    /// Build one deferred-message slice under the complete running or
    /// taskless inventory.
    pub(crate) fn build_deferred_message_slice(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        atom_table: &dreamvm_atom_table::AtomTable,
        plan: dreamvm_term::PreparedTermBuildPlan,
        root_map: dreamvm_term::TermBuildRootMap,
    ) -> Result<(dreamvm_gc::ProcessBuiltTerm, bool), ()> {
        build_deferred_message_slice(
            heap_scope,
            term_lease,
            atom_table,
            plan,
            root_map,
            |admission| self.admit(admission),
        )
    }

    /// Build one selected signal-fold message from its process-owned roots.
    pub(crate) fn build_resident_signal_fold(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        atom_table: &dreamvm_atom_table::AtomTable,
        plan: dreamvm_term::PreparedTermBuildPlan,
        root_count: usize,
    ) -> Result<(dreamvm_gc::ProcessBuiltTerm, bool), ()> {
        let root_map = self
            .plan
            .resident_signal_fold_term_build_root_map(root_count)
            .map_err(|_| ())?;
        build_deferred_message_slice(
            heap_scope,
            term_lease,
            atom_table,
            plan,
            root_map,
            |admission| self.admit(admission),
        )
    }

    /// Drive one retained running or taskless deferred-message placeholder.
    pub(crate) fn drive_deferred_message_slice(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        atom_table: &dreamvm_atom_table::AtomTable,
        index: usize,
        id: u64,
    ) -> DeferredMessageSliceOutcome {
        drive_deferred_message_slice(
            self.scope, self.plan, heap_scope, term_lease, atom_table, index, id,
        )
    }

    /// Drive one running or taskless signal-fold message under inventory.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn drive_resident_signal_fold_slice(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        atom_table: &dreamvm_atom_table::AtomTable,
        request: dreamvm_process::ResidentSignalFoldRequest,
        message_plan: dreamvm_process::ResidentSignalFoldMessagePlan,
        priority: bool,
        monitor_ref: Option<dreamvm_term::Ref>,
    ) -> ResidentSignalFoldSliceOutcome {
        drive_resident_signal_fold_slice(
            self.scope,
            self.plan,
            heap_scope,
            term_lease,
            atom_table,
            request,
            message_plan,
            priority,
            monitor_ref,
        )
    }

    /// Detach one direct process-BIF argument while its complete running
    /// inventory remains withdrawn.
    ///
    /// The scheduler supplies only the validated lexical call and argument
    /// coordinate. The owned scope resolves that coordinate through its
    /// enclosed interpreter and retains every process, execution, and table
    /// root until immutable ownership exists. No process word or owner escapes
    /// this terminal.
    pub(crate) fn detach_direct_process_bif_argument(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        call: &dreamvm_interp::ResidentProcessBifCall,
        argument: usize,
    ) -> Result<dreamvm_term::OwnedTerm, dreamvm_interp::ResidentStatelessBifFailure> {
        let Self { scope, plan } = self;
        let RootScope {
            process,
            execution,
            table,
        } = scope;
        let ProcessRootScope { process } = process;
        let ExecutionRoots::Running {
            interp,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("a direct process-BIF detach requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent),
            "a direct process-BIF detach retains its complete running root plan"
        );
        let detached =
            interp.detach_direct_process_bif_argument(call, heap_scope, term_lease, argument);
        drop((process, zero, table));
        detached
    }

    /// Detach print message and label roles while the complete caller scope is retained.
    pub(crate) fn detach_direct_process_bif_seq_trace_print_roles(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        call: &dreamvm_interp::ResidentProcessBifCall,
        argument: usize,
        prepared: &dreamvm_process::PreparedResidentSeqTraceSend,
    ) -> Result<
        Result<
            (dreamvm_term::OwnedTerm, dreamvm_term::OwnedTerm),
            dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
        >,
        dreamvm_interp::ResidentStatelessBifFailure,
    > {
        let Self { scope, plan } = self;
        let RootScope {
            process,
            execution,
            table,
        } = scope;
        let ProcessRootScope { process } = process;
        let ExecutionRoots::Running {
            interp,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("print detachment requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent),
            "print detachment retains the complete caller root plan"
        );
        let detached = interp.detach_direct_process_bif_seq_trace_print_roles(
            call, heap_scope, term_lease, process, prepared, argument,
        );
        drop((process, zero, table));
        detached
    }

    /// Detach one tuple child from a direct process-BIF argument while its
    /// complete running inventory remains withdrawn.
    ///
    /// The lexical argument and child coordinates stay opaque to the
    /// scheduler. The enclosed interpreter resolves both while every root
    /// authority remains owned by this one-shot scope.
    pub(crate) fn detach_direct_process_bif_tuple_element(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        call: &dreamvm_interp::ResidentProcessBifCall,
        argument: usize,
        element: usize,
    ) -> Result<dreamvm_term::OwnedTerm, dreamvm_interp::ResidentStatelessBifFailure> {
        let Self { scope, plan } = self;
        let RootScope {
            process,
            execution,
            table,
        } = scope;
        let ProcessRootScope { process } = process;
        let ExecutionRoots::Running {
            interp,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("a direct process-BIF detach requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent),
            "a direct process-BIF detach retains its complete running root plan"
        );
        let detached = interp.detach_direct_process_bif_tuple_element(
            call, heap_scope, term_lease, argument, element,
        );
        drop((process, zero, table));
        detached
    }

    /// Detach only the last tagged asynchronous suspension option under all roots.
    pub(crate) fn detach_direct_process_bif_suspend_tag(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        call: &dreamvm_interp::ResidentProcessBifCall,
        option_index: usize,
    ) -> Result<dreamvm_term::OwnedTerm, dreamvm_interp::ResidentStatelessBifFailure> {
        let Self { scope, plan } = self;
        let RootScope {
            process,
            execution,
            table,
        } = scope;
        let ProcessRootScope { process } = process;
        let ExecutionRoots::Running {
            interp,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("a direct process-BIF detach requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent),
            "a direct process-BIF detach retains its complete running root plan"
        );
        let detached = interp.detach_direct_process_bif_suspend_tag(
            call, heap_scope, term_lease, option_index,
        );
        drop((process, zero, table));
        detached
    }

    /// Detach only the final monitor tag under the complete running roots.
    pub(crate) fn detach_direct_process_bif_monitor_tag(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        call: &dreamvm_interp::ResidentProcessBifCall,
        option_index: usize,
    ) -> Result<dreamvm_term::OwnedTerm, dreamvm_interp::ResidentStatelessBifFailure> {
        let Self { scope, plan } = self;
        let RootScope {
            process,
            execution,
            table,
        } = scope;
        let ProcessRootScope { process } = process;
        let ExecutionRoots::Running {
            interp,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("a direct process-BIF detach requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent),
            "a direct process-BIF detach retains its complete running root plan"
        );
        let detached = interp.detach_direct_process_bif_monitor_tag(
            call, heap_scope, term_lease, option_index,
        );
        drop((process, zero, table));
        detached
    }

    /// Detach one exact yielding-root cohort while every running root remains
    /// in the withdrawn resident inventory.
    ///
    /// The continuation supplies only opaque root identities. The task-owned
    /// interpreter resolves them while its root slab is still part of this
    /// complete scope, then releases the slots only after the immutable cohort
    /// exists. No execution word or process owner crosses the terminal.
    pub(crate) fn take_owned_yielding_roots(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        roots: &[dreamvm_error::YieldingRootId],
    ) -> Result<Vec<dreamvm_term::OwnedTerm>, dreamvm_error::YieldingResumeFailure> {
        let Self { scope, plan } = self;
        let RootScope {
            process,
            execution,
            table,
        } = scope;
        let ProcessRootScope { process } = process;
        let ExecutionRoots::Running {
            interp,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("a yielding detach requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent),
            "a yielding detach retains its complete running root plan"
        );
        let detached = interp.take_resident_yielding_owned_roots(heap_scope, term_lease, roots);
        drop((zero, table));
        detached
    }

    /// Prepare one exact selected receive without exposing a process word.
    ///
    /// This purpose terminal consumes the complete running holder scope. The
    /// interpreter lends its task-private scalar candidate directly to the
    /// process term context, which validates and selects the already-inventoried
    /// mailbox payload, then detaches the message and optional live label as one
    /// cohort. Only the rootless removal proof and owned trace inputs may leave
    /// the terminal.
    pub(crate) fn prepare_exact_resident_receive_removal(
        self,
        term_context: &dreamvm_process::ProcessTermContext<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        request: &dreamvm_interp::ResidentReceiveRemovalRequest,
        identity_domain: &dreamvm_term::VmIdentityDomain,
    ) -> Result<
        (
            dreamvm_process::PreparedResidentReceiveRemoval,
            Option<(dreamvm_term::OwnedTerm, dreamvm_process::OwnedSeqTraceToken)>,
        ),
        RunningResidentReceivePreparationFailure,
    > {
        let Self { scope, plan } = self;
        let RootScope {
            process,
            execution,
            table,
        } = scope;
        let ProcessRootScope { process } = process;
        let ExecutionRoots::Running {
            interp,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("a selected receive terminal requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent),
            "a selected receive terminal retains its complete running root plan"
        );

        let result = interp
            .with_resident_receive_removal_source(request, |candidate| {
                assert_eq!(
                    candidate.generation(),
                    request.generation(),
                    "the task and scheduler retain one receive generation"
                );
                term_context.prepare_exact_resident_receive_removal(
                    process,
                    term_lease,
                    candidate,
                    identity_domain,
                )
            })
            .map_err(RunningResidentReceivePreparationFailure::Candidate)?
            .map_err(RunningResidentReceivePreparationFailure::Source);

        // Keep every zero-root authority live through source prevalidation and
        // cohort detach. Neither authority can escape this purpose terminal.
        drop((zero, table));
        result
    }

    /// Inspect and prepare one selected BEAM-fiber receive candidate.
    ///
    /// This sibling purpose terminal retains the synthetic interpreter task,
    /// every process and Store root, and the exact term scope through lexical
    /// classification and one-cohort detach. It does not use the
    /// interpreter-specific candidate/register lender. Only the process-owned
    /// rootless removal proof and immutable application/trace roles leave.
    pub(crate) fn prepare_next_exact_resident_fiber_receive(
        self,
        term_context: &dreamvm_process::ProcessTermContext<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        selection: dreamvm_process::ResidentFiberReceiveSelection<'_>,
        identity_domain: &dreamvm_term::VmIdentityDomain,
    ) -> Result<
        dreamvm_process::ResidentFiberReceivePreparation,
        dreamvm_process::ResidentFiberReceivePreparationFailure,
    > {
        let Self { scope, plan } = self;
        let RootScope {
            process,
            execution,
            table,
        } = scope;
        let ProcessRootScope { process } = process;
        let ExecutionRoots::Running {
            interp,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("a selected fiber receive requires a running inventory")
        };
        assert!(
            process.flags.is_fiber,
            "only a selected BEAM fiber may use the fiber receive terminal"
        );
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent),
            "a selected fiber receive retains its complete running root plan"
        );

        let result = term_context.prepare_next_exact_resident_fiber_receive(
            process,
            term_lease,
            selection,
            identity_domain,
        );
        drop((interp, zero, table));
        result
    }

    /// Inspect and prepare one selected classic-inet mailbox transfer step.
    ///
    /// The complete running inventory remains live through lexical socket
    /// classification and cohort detach. Only the process-owned removal proof
    /// and immutable message/trace roles leave this purpose terminal.
    pub(crate) fn prepare_next_exact_resident_inet_control_message(
        self,
        term_context: &dreamvm_process::ProcessTermContext<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        source: &dyn dreamvm_resources::inet_control::SelectedPausedInetControlSource,
        identity_domain: &dreamvm_term::VmIdentityDomain,
    ) -> Result<
        dreamvm_process::ResidentInetControlMailboxPreparation,
        dreamvm_process::ResidentInetControlMailboxPreparationFailure,
    > {
        let Self { scope, plan } = self;
        let RootScope {
            process,
            execution,
            table,
        } = scope;
        let ExecutionRoots::Running {
            interp,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("an inet mailbox transfer requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process.process, interp, x_extent, y_extent),
            "an inet mailbox transfer retains its complete running root plan"
        );

        let result = term_context.prepare_next_exact_resident_inet_control_message(
            process.process,
            term_lease,
            source,
            identity_domain,
        );
        drop((interp, zero, table));
        result
    }

    /// Detach one BEAM send source through the complete running inventory.
    ///
    /// The interpreter re-resolves the unchanged X1 root only inside this
    /// purpose terminal. The process context repeats all payload, ordinary
    /// trace, and sequential trace roles in one exact immutable cohort before
    /// the token clock may commit.
    pub(crate) fn prepare_exact_resident_send_sources(
        self,
        term_context: &dreamvm_process::ProcessTermContext<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        request: &dreamvm_interp::SelectedSendRequest,
        ordinary_trace_count: usize,
    ) -> Result<dreamvm_process::ResidentSendSources, RunningResidentSendPreparationFailure> {
        let Self { scope, plan } = self;
        let RootScope {
            process,
            execution,
            table,
        } = scope;
        let ProcessRootScope { process } = process;
        let ExecutionRoots::Running {
            interp,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("a selected send terminal requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent),
            "a selected send terminal retains its complete running root plan"
        );
        let message = interp
            .selected_send_message_word(request)
            .map_err(RunningResidentSendPreparationFailure::Request)?;
        let result = term_context
            .prepare_exact_resident_send_sources(process, term_lease, message, ordinary_trace_count)
            .map_err(RunningResidentSendPreparationFailure::Source);
        drop((zero, table));
        result
    }

    /// Advance one bounded BEAM-send source transaction without opcode replay.
    pub(crate) fn advance_exact_resident_send_source_detach(
        self,
        term_context: &dreamvm_process::ProcessTermContext<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        request: &dreamvm_interp::SelectedSendRequest,
        ordinary_trace_count: usize,
        seq_trace_effect: dreamvm_process::ResidentSendSeqTraceEffect,
    ) -> Result<RunningResidentSendDetachOutcome, RunningResidentSendPreparationFailure> {
        let Self { scope, plan } = self;
        let RootScope {
            process,
            execution,
            table,
        } = scope;
        let ProcessRootScope { process } = process;
        let ExecutionRoots::Running {
            interp,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("a bounded selected send requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent),
            "a bounded selected send retains its complete running root plan"
        );

        if !interp
            .selected_send_detach_installed(request)
            .map_err(RunningResidentSendPreparationFailure::Request)?
        {
            let message = interp
                .selected_send_message_word(request)
                .map_err(RunningResidentSendPreparationFailure::Request)?;
            let port_target = interp
                .selected_send_targets_port(request)
                .map_err(RunningResidentSendPreparationFailure::Request)?;
            let detach = if port_target {
                let project_command_data = interp
                    .selected_port_send_projects_command_data(request)
                    .map_err(RunningResidentSendPreparationFailure::Request)?;
                let include_message_return = interp
                    .selected_port_send_includes_message_return(request)
                    .map_err(RunningResidentSendPreparationFailure::Request)?;
                term_context.start_exact_resident_port_send_source_detach(
                    process,
                    term_lease,
                    message,
                    project_command_data,
                    include_message_return,
                    ordinary_trace_count,
                    seq_trace_effect,
                )
            } else {
                let authored_trace_target = interp
                    .selected_send_authored_target_word(request)
                    .map_err(RunningResidentSendPreparationFailure::Request)?
                    .map(dreamvm_process::ResidentSendAuthoredTargetSource::from_inventoried_word);
                term_context.start_exact_resident_send_source_detach(
                    process,
                    term_lease,
                    message,
                    ordinary_trace_count,
                    seq_trace_effect,
                    authored_trace_target,
                )
            }
            .map_err(RunningResidentSendPreparationFailure::Source)?;
            interp
                .install_selected_send_detach(request, detach)
                .map_err(RunningResidentSendPreparationFailure::Request)?;
            drop((zero, table));
            return Ok(RunningResidentSendDetachOutcome::Retry { work_charged: 0 });
        }

        let refresh_work = interp
            .with_selected_send_detach_mut(request, |detach| {
                term_context
                    .refresh_exact_resident_send_source_detach_after_collection(term_lease, detach)
            })
            .map_err(RunningResidentSendPreparationFailure::Request)?
            .map_err(RunningResidentSendPreparationFailure::Source)?;
        let progress = interp
            .with_selected_send_detach_mut(request, |detach| {
                term_context.advance_exact_resident_send_source_detach(term_lease, detach)
            })
            .map_err(RunningResidentSendPreparationFailure::Request)?
            .map_err(RunningResidentSendPreparationFailure::Source)?;
        let outcome = match progress {
            dreamvm_process::ResidentSendSourceDetachProgress::Pending { work_charged }
            | dreamvm_process::ResidentSendSourceDetachProgress::NeedEntryAllocation {
                work_charged,
            } => RunningResidentSendDetachOutcome::Retry {
                work_charged: refresh_work
                    .checked_add(work_charged)
                    .expect("bounded send detach refresh charge fits usize"),
            },
            dreamvm_process::ResidentSendSourceDetachProgress::NeedCapacity {
                work_charged,
                need,
            } => {
                interp
                    .with_selected_send_detach_mut(request, |detach| {
                        term_context
                            .reserve_exact_resident_send_source_detach_capacity(detach, need)
                    })
                    .map_err(RunningResidentSendPreparationFailure::Request)?
                    .map_err(RunningResidentSendPreparationFailure::Source)?;
                RunningResidentSendDetachOutcome::Retry {
                    work_charged: refresh_work
                        .checked_add(work_charged)
                        .expect("bounded send detach capacity charge fits usize"),
                }
            }
            dreamvm_process::ResidentSendSourceDetachProgress::NeedResidentSemanticRoot {
                work_charged,
                need,
                placeholder_prepared,
            } => {
                if placeholder_prepared {
                    interp
                        .with_selected_send_detach_mut(request, |detach| {
                            term_context.fulfill_exact_resident_send_source_detach_semantic_root(
                                term_lease, detach, &need,
                            )
                        })
                        .map_err(RunningResidentSendPreparationFailure::Request)?
                        .map_err(RunningResidentSendPreparationFailure::Source)?;
                } else {
                    interp
                        .with_selected_send_detach_mut(request, |detach| {
                            term_context.prepare_exact_resident_send_source_detach_semantic_root(
                                detach, &need,
                            )
                        })
                        .map_err(RunningResidentSendPreparationFailure::Request)?
                        .map_err(RunningResidentSendPreparationFailure::Source)?;
                }
                RunningResidentSendDetachOutcome::Retry {
                    work_charged: refresh_work
                        .checked_add(work_charged)
                        .expect("bounded send detach semantic charge fits usize"),
                }
            }
            dreamvm_process::ResidentSendSourceDetachProgress::Ready { work_charged } => {
                let detach = interp
                    .take_selected_send_detach(request)
                    .map_err(RunningResidentSendPreparationFailure::Request)?;
                let sources = term_context
                    .finish_exact_resident_send_source_detach(process, term_lease, detach)
                    .map_err(RunningResidentSendPreparationFailure::Source)?;
                RunningResidentSendDetachOutcome::Ready {
                    work_charged: refresh_work
                        .checked_add(work_charged)
                        .expect("bounded send detach finish charge fits usize"),
                    sources,
                }
            }
        };
        drop((zero, table));
        Ok(outcome)
    }

    /// Advance one bounded Rustler load-info detach without opcode replay.
    pub(crate) fn advance_resident_nif_init_detach(
        self,
        term_context: &dreamvm_process::ProcessTermContext<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        request: &dreamvm_interp::ResidentNifInitRequest,
    ) -> Result<RunningResidentNifInitDetachOutcome, RunningResidentNifInitPreparationFailure> {
        let Self { scope, plan } = self;
        let RootScope {
            process,
            execution,
            table,
        } = scope;
        let ProcessRootScope { process } = process;
        let ExecutionRoots::Running {
            interp,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("a resident NIF-init detach requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent),
            "a resident NIF-init detach retains its complete running root plan"
        );

        if !interp
            .resident_nif_init_detach_installed(request)
            .map_err(RunningResidentNifInitPreparationFailure::Request)?
        {
            let source = interp
                .resident_nif_init_detach_source(request)
                .map_err(RunningResidentNifInitPreparationFailure::Request)?;
            let detach = term_context
                .start_resident_nif_init_detach(term_lease, source)
                .map_err(RunningResidentNifInitPreparationFailure::Source)?;
            interp
                .install_resident_nif_init_detach(request, detach)
                .map_err(RunningResidentNifInitPreparationFailure::Request)?;
            drop((process, zero, table));
            return Ok(RunningResidentNifInitDetachOutcome::Retry { work_charged: 0 });
        }

        let refresh_work = interp
            .with_resident_nif_init_detach_mut(request, |detach| {
                term_context.refresh_resident_nif_init_detach_after_collection(term_lease, detach)
            })
            .map_err(RunningResidentNifInitPreparationFailure::Request)?
            .map_err(RunningResidentNifInitPreparationFailure::Source)?;
        let progress = interp
            .with_resident_nif_init_detach_mut(request, |detach| {
                term_context.advance_resident_nif_init_detach(term_lease, detach)
            })
            .map_err(RunningResidentNifInitPreparationFailure::Request)?
            .map_err(RunningResidentNifInitPreparationFailure::Source)?;
        let work_charged = |work| {
            refresh_work
                .checked_add(work)
                .expect("resident NIF-init detach charge fits usize")
        };
        let outcome = match progress {
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::Pending { work_charged: work }
            | dreamvm_gc::ProcessOwnedTermCohortDetachProgress::NeedEntryAllocation {
                work_charged: work,
            } => RunningResidentNifInitDetachOutcome::Retry {
                work_charged: work_charged(work),
            },
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::NeedCapacity {
                work_charged: work,
                need,
            } => {
                interp
                    .with_resident_nif_init_detach_mut(request, |detach| {
                        term_context.reserve_resident_nif_init_detach_capacity(detach, need)
                    })
                    .map_err(RunningResidentNifInitPreparationFailure::Request)?
                    .map_err(RunningResidentNifInitPreparationFailure::Source)?;
                RunningResidentNifInitDetachOutcome::Retry {
                    work_charged: work_charged(work),
                }
            }
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::NeedResidentSemanticRoot {
                work_charged: work,
                need,
                placeholder_prepared,
            } => {
                if placeholder_prepared {
                    interp
                        .with_resident_nif_init_detach_mut(request, |detach| {
                            term_context.fulfill_resident_nif_init_detach_semantic_root(
                                term_lease, detach, &need,
                            )
                        })
                        .map_err(RunningResidentNifInitPreparationFailure::Request)?
                        .map_err(RunningResidentNifInitPreparationFailure::Source)?;
                } else {
                    interp
                        .with_resident_nif_init_detach_mut(request, |detach| {
                            term_context
                                .prepare_resident_nif_init_detach_semantic_root(detach, &need)
                        })
                        .map_err(RunningResidentNifInitPreparationFailure::Request)?
                        .map_err(RunningResidentNifInitPreparationFailure::Source)?;
                }
                RunningResidentNifInitDetachOutcome::Retry {
                    work_charged: work_charged(work),
                }
            }
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::Ready { work_charged: work } => {
                let detach = interp
                    .take_resident_nif_init_detach(request)
                    .map_err(RunningResidentNifInitPreparationFailure::Request)?;
                let source = term_context
                    .finish_resident_nif_init_detach(term_lease, detach)
                    .map_err(RunningResidentNifInitPreparationFailure::Source)?;
                interp
                    .install_resident_nif_init_document_session(request, source)
                    .map_err(RunningResidentNifInitPreparationFailure::Request)?;
                RunningResidentNifInitDetachOutcome::DocumentReady {
                    work_charged: work_charged(work),
                }
            }
        };
        drop((process, zero, table));
        Ok(outcome)
    }

    /// Advance one Rustler argument source cohort without argument replay.
    pub(crate) fn advance_resident_rustler_call_detach(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        call: &dreamvm_interp::ResidentProcessBifCall,
    ) -> Result<
        RunningResidentRustlerCallDetachOutcome,
        RunningResidentRustlerCallDetachFailure,
    > {
        let Self { scope, plan } = self;
        let RootScope {
            process,
            execution,
            table,
        } = scope;
        let ProcessRootScope { process } = process;
        let ExecutionRoots::Running {
            interp,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("a Rustler argument detach requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent),
            "a Rustler argument detach retains its complete running root plan"
        );

        if !interp
            .resident_rustler_call_detach_installed(call)
            .map_err(RunningResidentRustlerCallDetachFailure::Request)?
        {
            let start = interp.start_resident_rustler_call_detach(call, heap_scope, term_lease);
            start
                .map_err(RunningResidentRustlerCallDetachFailure::Request)?
                .map_err(
                    |failure| RunningResidentRustlerCallDetachFailure::Source {
                        retry_safe: cohort_detach_allocation_failure(&failure),
                        failure,
                        work_charged: 0,
                    },
                )?;
            drop((process, zero, table));
            return Ok(RunningResidentRustlerCallDetachOutcome::Retry { work_charged: 0 });
        }

        let refresh_work = interp
            .with_resident_rustler_call_detach_mut(call, |detach| {
                heap_scope.refresh_owned_term_cohort_detach_after_collection(term_lease, detach)
            })
            .map_err(RunningResidentRustlerCallDetachFailure::Request)?
            .map_err(
                |failure| RunningResidentRustlerCallDetachFailure::Source {
                    retry_safe: cohort_detach_allocation_failure(&failure),
                    failure,
                    work_charged: 0,
                },
            )?;
        let progress = interp
            .with_resident_rustler_call_detach_mut(call, |detach| {
                heap_scope.advance_owned_term_cohort_detach(term_lease, detach)
            })
            .map_err(RunningResidentRustlerCallDetachFailure::Request)?
            .map_err(
                |failure| RunningResidentRustlerCallDetachFailure::Source {
                    retry_safe: cohort_detach_allocation_failure(&failure),
                    failure,
                    work_charged: refresh_work,
                },
            )?;
        let charged = |work| {
            refresh_work
                .checked_add(work)
                .expect("Rustler argument detach charge fits usize")
        };
        let outcome = match progress {
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::Pending { work_charged }
            | dreamvm_gc::ProcessOwnedTermCohortDetachProgress::NeedEntryAllocation {
                work_charged,
            } => RunningResidentRustlerCallDetachOutcome::Retry {
                work_charged: charged(work_charged),
            },
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::NeedCapacity {
                work_charged,
                need,
            } => {
                interp
                    .with_resident_rustler_call_detach_mut(call, |detach| {
                        heap_scope.reserve_owned_term_cohort_detach_capacity(detach, need)
                    })
                    .map_err(RunningResidentRustlerCallDetachFailure::Request)?
                    .map_err(
                        |failure| RunningResidentRustlerCallDetachFailure::Source {
                            retry_safe: cohort_detach_allocation_failure(&failure),
                            failure,
                            work_charged: charged(work_charged),
                        },
                    )?;
                RunningResidentRustlerCallDetachOutcome::Retry {
                    work_charged: charged(work_charged),
                }
            }
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::NeedResidentSemanticRoot {
                work_charged,
                need,
                placeholder_prepared,
            } => {
                interp
                    .with_resident_rustler_call_detach_mut(call, |detach| {
                        if placeholder_prepared {
                            heap_scope.fulfill_owned_term_cohort_detach_semantic_root(
                                term_lease, detach, &need,
                            )
                        } else {
                            heap_scope.prepare_owned_term_cohort_detach_semantic_root(detach, &need)
                        }
                    })
                    .map_err(RunningResidentRustlerCallDetachFailure::Request)?
                    .map_err(
                        |failure| RunningResidentRustlerCallDetachFailure::Source {
                            retry_safe: cohort_detach_allocation_failure(&failure),
                            failure,
                            work_charged: charged(work_charged),
                        },
                    )?;
                RunningResidentRustlerCallDetachOutcome::Retry {
                    work_charged: charged(work_charged),
                }
            }
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::Ready { work_charged } => {
                let detach = interp
                    .take_resident_rustler_call_detach(call)
                    .map_err(RunningResidentRustlerCallDetachFailure::Request)?;
                let cohort = heap_scope
                    .finish_owned_term_cohort_detach(term_lease, detach)
                    .map_err(
                        |failure| RunningResidentRustlerCallDetachFailure::Source {
                            // The lower finish consumes its session. Its receipt
                            // proves that every allocation need was already
                            // satisfied, so any failure here is terminal.
                            retry_safe: false,
                            failure,
                            work_charged: charged(work_charged),
                        },
                    )?;
                let finish = interp.finish_resident_rustler_call_detach(call, cohort);
                if let Err((failure, cohort)) = finish {
                    drop(cohort);
                    return Err(RunningResidentRustlerCallDetachFailure::Request(failure));
                }
                RunningResidentRustlerCallDetachOutcome::SourcesReady {
                    work_charged: charged(work_charged),
                }
            }
        };
        drop((process, zero, table));
        Ok(outcome)
    }

    /// Advance one configuration-cache source cohort without argument replay.
    pub(crate) fn advance_resident_init_config_fd_detach(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        target: dreamvm_interp::PreparedResidentStatelessBifTarget,
        updated_map: bool,
    ) -> Result<
        RunningResidentConfigFdDetachOutcome,
        RunningResidentConfigFdDetachFailure,
    > {
        let Self { scope, plan } = self;
        let RootScope {
            process,
            execution,
            table,
        } = scope;
        let ProcessRootScope { process } = process;
        let ExecutionRoots::Running {
            interp,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("a configuration-cache detach requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent),
            "a configuration-cache detach retains its complete running root plan"
        );

        if !interp
            .init_config_fd_detach_installed(target)
            .map_err(RunningResidentConfigFdDetachFailure::Request)?
        {
            let start = if updated_map {
                interp.start_init_config_fd_result_detach(target, heap_scope, term_lease)
            } else {
                interp.start_init_config_fd_detach(target, heap_scope, term_lease)
            };
            start
                .map_err(RunningResidentConfigFdDetachFailure::Request)?
                .map_err(
                    |failure| RunningResidentConfigFdDetachFailure::Source {
                        retry_safe: cohort_detach_allocation_failure(&failure),
                        failure,
                        work_charged: 0,
                    },
                )?;
            drop((process, zero, table));
            return Ok(RunningResidentConfigFdDetachOutcome::Retry { work_charged: 0 });
        }

        let refresh_work = interp
            .with_init_config_fd_detach_mut(target, |detach| {
                heap_scope.refresh_owned_term_cohort_detach_after_collection(term_lease, detach)
            })
            .map_err(RunningResidentConfigFdDetachFailure::Request)?
            .map_err(
                |failure| RunningResidentConfigFdDetachFailure::Source {
                    retry_safe: cohort_detach_allocation_failure(&failure),
                    failure,
                    work_charged: 0,
                },
            )?;
        let progress = interp
            .with_init_config_fd_detach_mut(target, |detach| {
                heap_scope.advance_owned_term_cohort_detach(term_lease, detach)
            })
            .map_err(RunningResidentConfigFdDetachFailure::Request)?
            .map_err(
                |failure| RunningResidentConfigFdDetachFailure::Source {
                    retry_safe: cohort_detach_allocation_failure(&failure),
                    failure,
                    work_charged: refresh_work,
                },
            )?;
        let charged = |work| {
            refresh_work
                .checked_add(work)
                .expect("configuration-cache detach charge fits usize")
        };
        let outcome = match progress {
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::Pending { work_charged }
            | dreamvm_gc::ProcessOwnedTermCohortDetachProgress::NeedEntryAllocation {
                work_charged,
            } => RunningResidentConfigFdDetachOutcome::Retry {
                work_charged: charged(work_charged),
            },
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::NeedCapacity {
                work_charged,
                need,
            } => {
                interp
                    .with_init_config_fd_detach_mut(target, |detach| {
                        heap_scope.reserve_owned_term_cohort_detach_capacity(detach, need)
                    })
                    .map_err(RunningResidentConfigFdDetachFailure::Request)?
                    .map_err(
                        |failure| RunningResidentConfigFdDetachFailure::Source {
                            retry_safe: cohort_detach_allocation_failure(&failure),
                            failure,
                            work_charged: charged(work_charged),
                        },
                    )?;
                RunningResidentConfigFdDetachOutcome::Retry {
                    work_charged: charged(work_charged),
                }
            }
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::NeedResidentSemanticRoot {
                work_charged,
                need,
                placeholder_prepared,
            } => {
                interp
                    .with_init_config_fd_detach_mut(target, |detach| {
                        if placeholder_prepared {
                            heap_scope.fulfill_owned_term_cohort_detach_semantic_root(
                                term_lease, detach, &need,
                            )
                        } else {
                            heap_scope.prepare_owned_term_cohort_detach_semantic_root(detach, &need)
                        }
                    })
                    .map_err(RunningResidentConfigFdDetachFailure::Request)?
                    .map_err(
                        |failure| RunningResidentConfigFdDetachFailure::Source {
                            retry_safe: cohort_detach_allocation_failure(&failure),
                            failure,
                            work_charged: charged(work_charged),
                        },
                    )?;
                RunningResidentConfigFdDetachOutcome::Retry {
                    work_charged: charged(work_charged),
                }
            }
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::Ready { work_charged } => {
                let detach = interp
                    .take_init_config_fd_detach(target)
                    .map_err(RunningResidentConfigFdDetachFailure::Request)?;
                let cohort = heap_scope
                    .finish_owned_term_cohort_detach(term_lease, detach)
                    .map_err(
                        |failure| RunningResidentConfigFdDetachFailure::Source {
                            // The lower finish consumes its session. Its receipt
                            // proves that every allocation need was already
                            // satisfied, so any failure here is terminal.
                            retry_safe: false,
                            failure,
                            work_charged: charged(work_charged),
                        },
                    )?;
                let finish = if updated_map {
                    interp.finish_init_config_fd_result_detach(target, cohort)
                } else {
                    interp.finish_init_config_fd_detach(target, cohort)
                };
                if let Err((failure, cohort)) = finish {
                    drop(cohort);
                    return Err(RunningResidentConfigFdDetachFailure::Request(failure));
                }
                RunningResidentConfigFdDetachOutcome::SourcesReady {
                    work_charged: charged(work_charged),
                }
            }
        };
        drop((process, zero, table));
        Ok(outcome)
    }

    /// Advance one persistent-term source cohort without argument replay.
    pub(crate) fn advance_resident_persistent_term_detach(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        request: &dreamvm_interp::ResidentPersistentTermRequest,
    ) -> Result<
        RunningResidentPersistentTermDetachOutcome,
        RunningResidentPersistentTermDetachFailure,
    > {
        let Self { scope, plan } = self;
        let RootScope {
            process,
            execution,
            table,
        } = scope;
        let ProcessRootScope { process } = process;
        let ExecutionRoots::Running {
            interp,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("a persistent-term detach requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent),
            "a persistent-term detach retains its complete running root plan"
        );

        if !interp
            .persistent_term_detach_installed(request)
            .map_err(RunningResidentPersistentTermDetachFailure::Request)?
        {
            interp
                .start_persistent_term_detach(request, heap_scope, term_lease)
                .map_err(RunningResidentPersistentTermDetachFailure::Request)?
                .map_err(
                    |failure| RunningResidentPersistentTermDetachFailure::Source {
                        retry_safe: cohort_detach_allocation_failure(&failure),
                        failure,
                        work_charged: 0,
                    },
                )?;
            drop((process, zero, table));
            return Ok(RunningResidentPersistentTermDetachOutcome::Retry { work_charged: 0 });
        }

        let refresh_work = interp
            .with_persistent_term_detach_mut(request, |detach| {
                heap_scope.refresh_owned_term_cohort_detach_after_collection(term_lease, detach)
            })
            .map_err(RunningResidentPersistentTermDetachFailure::Request)?
            .map_err(
                |failure| RunningResidentPersistentTermDetachFailure::Source {
                    retry_safe: cohort_detach_allocation_failure(&failure),
                    failure,
                    work_charged: 0,
                },
            )?;
        let progress = interp
            .with_persistent_term_detach_mut(request, |detach| {
                heap_scope.advance_owned_term_cohort_detach(term_lease, detach)
            })
            .map_err(RunningResidentPersistentTermDetachFailure::Request)?
            .map_err(
                |failure| RunningResidentPersistentTermDetachFailure::Source {
                    retry_safe: cohort_detach_allocation_failure(&failure),
                    failure,
                    work_charged: refresh_work,
                },
            )?;
        let charged = |work| {
            refresh_work
                .checked_add(work)
                .expect("persistent-term detach charge fits usize")
        };
        let outcome = match progress {
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::Pending { work_charged }
            | dreamvm_gc::ProcessOwnedTermCohortDetachProgress::NeedEntryAllocation {
                work_charged,
            } => RunningResidentPersistentTermDetachOutcome::Retry {
                work_charged: charged(work_charged),
            },
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::NeedCapacity {
                work_charged,
                need,
            } => {
                interp
                    .with_persistent_term_detach_mut(request, |detach| {
                        heap_scope.reserve_owned_term_cohort_detach_capacity(detach, need)
                    })
                    .map_err(RunningResidentPersistentTermDetachFailure::Request)?
                    .map_err(
                        |failure| RunningResidentPersistentTermDetachFailure::Source {
                            retry_safe: cohort_detach_allocation_failure(&failure),
                            failure,
                            work_charged: charged(work_charged),
                        },
                    )?;
                RunningResidentPersistentTermDetachOutcome::Retry {
                    work_charged: charged(work_charged),
                }
            }
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::NeedResidentSemanticRoot {
                work_charged,
                need,
                placeholder_prepared,
            } => {
                interp
                    .with_persistent_term_detach_mut(request, |detach| {
                        if placeholder_prepared {
                            heap_scope.fulfill_owned_term_cohort_detach_semantic_root(
                                term_lease, detach, &need,
                            )
                        } else {
                            heap_scope.prepare_owned_term_cohort_detach_semantic_root(detach, &need)
                        }
                    })
                    .map_err(RunningResidentPersistentTermDetachFailure::Request)?
                    .map_err(
                        |failure| RunningResidentPersistentTermDetachFailure::Source {
                            retry_safe: cohort_detach_allocation_failure(&failure),
                            failure,
                            work_charged: charged(work_charged),
                        },
                    )?;
                RunningResidentPersistentTermDetachOutcome::Retry {
                    work_charged: charged(work_charged),
                }
            }
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::Ready { work_charged } => {
                let detach = interp
                    .take_persistent_term_detach(request)
                    .map_err(RunningResidentPersistentTermDetachFailure::Request)?;
                let cohort = heap_scope
                    .finish_owned_term_cohort_detach(term_lease, detach)
                    .map_err(
                        |failure| RunningResidentPersistentTermDetachFailure::Source {
                            // The lower finish consumes its session. Its receipt
                            // proves that every allocation need was already
                            // satisfied, so any failure here is terminal.
                            retry_safe: false,
                            failure,
                            work_charged: charged(work_charged),
                        },
                    )?;
                if let Err((failure, cohort)) =
                    interp.finish_persistent_term_detach(request, cohort)
                {
                    drop(cohort);
                    return Err(RunningResidentPersistentTermDetachFailure::Request(failure));
                }
                RunningResidentPersistentTermDetachOutcome::SourcesReady {
                    work_charged: charged(work_charged),
                }
            }
        };
        drop((process, zero, table));
        Ok(outcome)
    }

    /// Advance one selected trace-pattern source without argument replay.
    pub(crate) fn advance_selected_trace_pattern_detach(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        request: &dreamvm_interp::SelectedTracePatternSourceRequest,
        backtrace_depth: usize,
    ) -> Result<RunningSelectedTracePatternDetachOutcome, RunningSelectedTracePatternDetachFailure>
    {
        let Self { scope, plan } = self;
        let RootScope {
            process,
            execution,
            table,
        } = scope;
        let ProcessRootScope { process } = process;
        let ExecutionRoots::Running {
            interp,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("a trace-pattern detach requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent),
            "a trace-pattern detach retains its complete running root plan"
        );

        if !interp
            .selected_trace_pattern_detach_installed(request)
            .map_err(RunningSelectedTracePatternDetachFailure::Request)?
        {
            interp
                .start_selected_trace_pattern_detach(request, heap_scope, term_lease)
                .map_err(RunningSelectedTracePatternDetachFailure::Request)?
                .map_err(|failure| RunningSelectedTracePatternDetachFailure::Source {
                    retry_safe: cohort_detach_allocation_failure(&failure),
                    failure,
                    work_charged: 0,
                })?;
            drop((process, zero, table));
            return Ok(RunningSelectedTracePatternDetachOutcome::Retry { work_charged: 0 });
        }

        let refresh_work = interp
            .with_selected_trace_pattern_detach_mut(request, |detach| {
                heap_scope.refresh_owned_term_cohort_detach_after_collection(term_lease, detach)
            })
            .map_err(RunningSelectedTracePatternDetachFailure::Request)?
            .map_err(|failure| RunningSelectedTracePatternDetachFailure::Source {
                retry_safe: cohort_detach_allocation_failure(&failure),
                failure,
                work_charged: 0,
            })?;
        let progress = interp
            .with_selected_trace_pattern_detach_mut(request, |detach| {
                heap_scope.advance_owned_term_cohort_detach(term_lease, detach)
            })
            .map_err(RunningSelectedTracePatternDetachFailure::Request)?
            .map_err(|failure| RunningSelectedTracePatternDetachFailure::Source {
                retry_safe: cohort_detach_allocation_failure(&failure),
                failure,
                work_charged: refresh_work,
            })?;
        let charged = |work| {
            refresh_work
                .checked_add(work)
                .expect("trace-pattern detach charge fits usize")
        };
        let outcome = match progress {
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::Pending { work_charged }
            | dreamvm_gc::ProcessOwnedTermCohortDetachProgress::NeedEntryAllocation {
                work_charged,
            } => RunningSelectedTracePatternDetachOutcome::Retry {
                work_charged: charged(work_charged),
            },
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::NeedCapacity {
                work_charged,
                need,
            } => {
                interp
                    .with_selected_trace_pattern_detach_mut(request, |detach| {
                        heap_scope.reserve_owned_term_cohort_detach_capacity(detach, need)
                    })
                    .map_err(RunningSelectedTracePatternDetachFailure::Request)?
                    .map_err(|failure| RunningSelectedTracePatternDetachFailure::Source {
                        retry_safe: cohort_detach_allocation_failure(&failure),
                        failure,
                        work_charged: charged(work_charged),
                    })?;
                RunningSelectedTracePatternDetachOutcome::Retry {
                    work_charged: charged(work_charged),
                }
            }
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::NeedResidentSemanticRoot {
                work_charged,
                need,
                placeholder_prepared,
            } => {
                interp
                    .with_selected_trace_pattern_detach_mut(request, |detach| {
                        if placeholder_prepared {
                            heap_scope.fulfill_owned_term_cohort_detach_semantic_root(
                                term_lease, detach, &need,
                            )
                        } else {
                            heap_scope.prepare_owned_term_cohort_detach_semantic_root(detach, &need)
                        }
                    })
                    .map_err(RunningSelectedTracePatternDetachFailure::Request)?
                    .map_err(|failure| RunningSelectedTracePatternDetachFailure::Source {
                        retry_safe: cohort_detach_allocation_failure(&failure),
                        failure,
                        work_charged: charged(work_charged),
                    })?;
                RunningSelectedTracePatternDetachOutcome::Retry {
                    work_charged: charged(work_charged),
                }
            }
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::Ready { work_charged } => {
                let detach = interp
                    .take_selected_trace_pattern_detach(request)
                    .map_err(RunningSelectedTracePatternDetachFailure::Request)?;
                let cohort = heap_scope
                    .finish_owned_term_cohort_detach(term_lease, detach)
                    .map_err(|failure| RunningSelectedTracePatternDetachFailure::Source {
                        retry_safe: false,
                        failure,
                        work_charged: charged(work_charged),
                    })?;
                if let Err((failure, cohort)) =
                    interp.finish_selected_trace_pattern_detach(request, cohort, backtrace_depth)
                {
                    drop(cohort);
                    return Err(RunningSelectedTracePatternDetachFailure::Request(failure));
                }
                RunningSelectedTracePatternDetachOutcome::SourceReady {
                    work_charged: charged(work_charged),
                }
            }
        };
        drop((process, zero, table));
        Ok(outcome)
    }

    /// Advance one selected call-trace source without argument replay.
    pub(crate) fn advance_selected_call_trace_source_detach(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        request: &dreamvm_interp::SelectedCallTraceSourceRequest,
    ) -> Result<RunningSelectedTracePatternDetachOutcome, RunningSelectedCallTraceSourceFailure>
    {
        let Self { scope, plan } = self;
        let RootScope {
            process,
            execution,
            table,
        } = scope;
        let ProcessRootScope { process } = process;
        let ExecutionRoots::Running {
            interp,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("a call-trace source detach requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent),
            "a call-trace source detach retains its complete running root plan"
        );

        if !interp
            .selected_call_trace_source_detach_installed(request)
            .map_err(RunningSelectedCallTraceSourceFailure::Request)?
        {
            interp
                .start_selected_call_trace_source_detach(request, heap_scope, term_lease)
                .map_err(RunningSelectedCallTraceSourceFailure::Request)?
                .map_err(|failure| RunningSelectedCallTraceSourceFailure::Source {
                    retry_safe: cohort_detach_allocation_failure(&failure),
                    failure,
                    work_charged: 0,
                })?;
            drop((process, zero, table));
            return Ok(RunningSelectedTracePatternDetachOutcome::Retry { work_charged: 0 });
        }

        let refresh_work = interp
            .with_selected_call_trace_source_detach_mut(request, |detach| {
                heap_scope.refresh_owned_term_cohort_detach_after_collection(term_lease, detach)
            })
            .map_err(RunningSelectedCallTraceSourceFailure::Request)?
            .map_err(|failure| RunningSelectedCallTraceSourceFailure::Source {
                retry_safe: cohort_detach_allocation_failure(&failure),
                failure,
                work_charged: 0,
            })?;
        let progress = interp
            .with_selected_call_trace_source_detach_mut(request, |detach| {
                heap_scope.advance_owned_term_cohort_detach(term_lease, detach)
            })
            .map_err(RunningSelectedCallTraceSourceFailure::Request)?
            .map_err(|failure| RunningSelectedCallTraceSourceFailure::Source {
                retry_safe: cohort_detach_allocation_failure(&failure),
                failure,
                work_charged: refresh_work,
            })?;
        let charged = |work| {
            refresh_work
                .checked_add(work)
                .expect("call-trace source detach charge fits usize")
        };
        let outcome = match progress {
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::Pending { work_charged }
            | dreamvm_gc::ProcessOwnedTermCohortDetachProgress::NeedEntryAllocation {
                work_charged,
            } => RunningSelectedTracePatternDetachOutcome::Retry {
                work_charged: charged(work_charged),
            },
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::NeedCapacity {
                work_charged,
                need,
            } => {
                interp
                    .with_selected_call_trace_source_detach_mut(request, |detach| {
                        heap_scope.reserve_owned_term_cohort_detach_capacity(detach, need)
                    })
                    .map_err(RunningSelectedCallTraceSourceFailure::Request)?
                    .map_err(|failure| RunningSelectedCallTraceSourceFailure::Source {
                        retry_safe: cohort_detach_allocation_failure(&failure),
                        failure,
                        work_charged: charged(work_charged),
                    })?;
                RunningSelectedTracePatternDetachOutcome::Retry {
                    work_charged: charged(work_charged),
                }
            }
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::NeedResidentSemanticRoot {
                work_charged,
                need,
                placeholder_prepared,
            } => {
                interp
                    .with_selected_call_trace_source_detach_mut(request, |detach| {
                        if placeholder_prepared {
                            heap_scope.fulfill_owned_term_cohort_detach_semantic_root(
                                term_lease, detach, &need,
                            )
                        } else {
                            heap_scope.prepare_owned_term_cohort_detach_semantic_root(detach, &need)
                        }
                    })
                    .map_err(RunningSelectedCallTraceSourceFailure::Request)?
                    .map_err(|failure| RunningSelectedCallTraceSourceFailure::Source {
                        retry_safe: cohort_detach_allocation_failure(&failure),
                        failure,
                        work_charged: charged(work_charged),
                    })?;
                RunningSelectedTracePatternDetachOutcome::Retry {
                    work_charged: charged(work_charged),
                }
            }
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::Ready { work_charged } => {
                let detach = interp
                    .take_selected_call_trace_source_detach(request)
                    .map_err(RunningSelectedCallTraceSourceFailure::Request)?;
                let cohort = heap_scope
                    .finish_owned_term_cohort_detach(term_lease, detach)
                    .map_err(|failure| RunningSelectedCallTraceSourceFailure::Source {
                        retry_safe: false,
                        failure,
                        work_charged: charged(work_charged),
                    })?;
                interp
                    .finish_selected_call_trace_source_detach(request, cohort)
                    .map_err(RunningSelectedCallTraceSourceFailure::Request)?;
                RunningSelectedTracePatternDetachOutcome::SourceReady {
                    work_charged: charged(work_charged),
                }
            }
        };
        drop((process, zero, table));
        Ok(outcome)
    }

    /// Detach one runtime debugger envelope without sequential trace roles.
    ///
    /// The event remains rooted in the selected stateless-BIF holder until
    /// this complete running inventory repeats the payload and ordinary trace
    /// roles into one immutable cohort. OTP's NIF send path does not observe or
    /// advance the process sequential-trace token.
    pub(crate) fn prepare_exact_runtime_debugger_send_sources(
        self,
        term_context: &dreamvm_process::ProcessTermContext<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        request: &dreamvm_interp::RuntimeDebuggerSendRequest,
        ordinary_trace_count: usize,
    ) -> Result<dreamvm_process::ResidentSendSources, RunningResidentSendPreparationFailure> {
        let Self { scope, plan } = self;
        let RootScope {
            process,
            execution,
            table,
        } = scope;
        let ProcessRootScope { process } = process;
        let ExecutionRoots::Running {
            interp,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("a runtime debugger send requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent),
            "a runtime debugger send retains its complete running root plan"
        );
        let message = interp
            .runtime_debugger_send_message_word(request)
            .map_err(RunningResidentSendPreparationFailure::Request)?;
        let result = term_context
            .prepare_exact_resident_nif_send_sources(term_lease, message, ordinary_trace_count)
            .map_err(RunningResidentSendPreparationFailure::Source);
        drop((process, zero, table));
        result
    }

    /// Qualify one canonical native payload through the running owner.
    ///
    /// The payload already has immutable selected ownership. This terminal
    /// retains the complete process and Task inventory only while it detaches
    /// the sender's live sequential-trace label and snapshots the matching
    /// token clock. Any refusal returns the exact application source.
    pub(crate) fn prepare_owned_resident_send_sources(
        self,
        term_context: &dreamvm_process::ProcessTermContext<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        source: dreamvm_term::OwnedTerm,
        ordinary_trace_count: usize,
    ) -> Result<dreamvm_process::ResidentSendSources, RunningResidentOwnedSendPreparationFailure>
    {
        let Self { scope, plan } = self;
        let RootScope {
            process,
            execution,
            table,
        } = scope;
        let ProcessRootScope { process } = process;
        let ExecutionRoots::Running {
            interp,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("a selected native send requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent),
            "a selected native send retains its complete running root plan"
        );
        let result = term_context
            .prepare_owned_resident_send_sources(process, term_lease, source, ordinary_trace_count)
            .map_err(|failure| {
                let (source, failure) = failure.into_parts();
                RunningResidentOwnedSendPreparationFailure { source, failure }
            });
        drop((zero, table));
        result
    }

    /// Qualify one canonical Rustler NIF payload through the complete running
    /// owner without consulting or advancing the process sequential token.
    pub(crate) fn prepare_owned_resident_nif_send_sources(
        self,
        term_context: &dreamvm_process::ProcessTermContext<'_>,
        source: dreamvm_term::OwnedTerm,
        ordinary_trace_count: usize,
    ) -> Result<dreamvm_process::ResidentSendSources, RunningResidentOwnedSendPreparationFailure>
    {
        let Self { scope, plan } = self;
        let RootScope {
            process,
            execution,
            table,
        } = scope;
        let ProcessRootScope { process } = process;
        let ExecutionRoots::Running {
            interp,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("a selected runtime NIF send requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent),
            "a selected runtime NIF send retains its complete running root plan"
        );
        let result = term_context
            .prepare_owned_resident_nif_send_sources(source, ordinary_trace_count)
            .map_err(|failure| {
                let (source, failure) = failure.into_parts();
                RunningResidentOwnedSendPreparationFailure { source, failure }
            });
        drop((process, zero, table));
        result
    }

    /// Consume the stopped holders into one admitted exact inventory.
    pub(crate) fn admit(
        self,
        admission: &mut ProcessRegionRootAdmission<'_>,
    ) -> Result<RootInventory<'roots>, RootInventoryAdmissionError> {
        RootInventory::admit(self.scope, self.plan, admission)
    }
}

impl<'roots> RootInventory<'roots> {
    #[cfg(feature = "term-heap-kernel-migration")]
    fn category_global_ordinal(&self, category: RootCategory, ordinal: usize) -> Option<usize> {
        let range = self.ranges.ranges[category.index()];
        (ordinal < range.len).then(|| range.start + ordinal)
    }

    /// Traverse the schema once and retain the roots for collection.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn collect(
        scope: RootScope<'roots>,
        plan: RootCountPlan,
    ) -> Result<Self, RootInventoryError> {
        #[cfg(feature = "unsafe-arena")]
        {
            Self::collect_with_admission::<true>(scope, plan)
        }
        #[cfg(not(feature = "unsafe-arena"))]
        {
            Self::collect_with_admission::<false>(scope, plan)
        }
    }

    /// Admit and seal one selected inventory through the heap's narrow
    /// owner-bound validator.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn admit(
        scope: RootScope<'roots>,
        plan: RootCountPlan,
        admission: &mut ProcessRegionRootAdmission<'_>,
    ) -> Result<Self, RootInventoryAdmissionError> {
        let (lifecycle, x_extent, y_extent) = scope.metadata();
        let mut seal = RootCategorySeal::new(plan);
        let mut sink = ExecutionWordAdmissionSink {
            seal: &mut seal,
            admission,
            ordinals: [0; RootCategory::COUNT],
            error: None,
        };
        let zero_roots = visit_scope::<false>(scope, &mut sink);
        if let Some(error) = sink.error {
            return Err(error);
        }
        let zero_categories = zero_roots.categories();
        let verified = seal.finish(lifecycle, x_extent, y_extent, zero_categories)?;
        let (adapter, ranges, report) = CollectorRootsetAdapter::from_verified(verified);
        #[cfg(not(any(test, feature = "test-observability")))]
        let _ = report;
        Ok(Self {
            adapter,
            _zero_roots: zero_roots,
            ranges,
            #[cfg(any(test, feature = "test-observability"))]
            report,
        })
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn collect_with_admission<const HEAP_BEARING_ONLY: bool>(
        scope: RootScope<'roots>,
        plan: RootCountPlan,
    ) -> Result<Self, RootInventoryError> {
        let (lifecycle, x_extent, y_extent) = scope.metadata();
        let mut seal = RootCategorySeal::new(plan);
        let zero_roots = visit_scope::<HEAP_BEARING_ONLY>(scope, &mut seal);
        let zero_categories = zero_roots.categories();
        let verified = seal.finish(lifecycle, x_extent, y_extent, zero_categories)?;
        let (adapter, ranges, report) = CollectorRootsetAdapter::from_verified(verified);
        #[cfg(not(any(feature = "unsafe-arena", feature = "term-heap-kernel-migration")))]
        let _ = ranges;
        #[cfg(not(any(test, feature = "test-observability")))]
        let _ = report;
        Ok(Self {
            adapter,
            _zero_roots: zero_roots,
            #[cfg(any(feature = "unsafe-arena", feature = "term-heap-kernel-migration"))]
            ranges,
            #[cfg(any(test, feature = "test-observability"))]
            report,
        })
    }

    /// Inspect the already verified exact inventory after collection.
    ///
    /// This keeps the poison diagnostic inside the same withdrawn-resident
    /// proof as the collection. It must not mint a second, unkeyed authority.
    #[cfg(feature = "unsafe-arena")]
    pub(crate) fn diagnose_retained(
        &self,
        mut callback: impl FnMut(RootCategory, usize, &RootWord),
    ) {
        for category in RootCategory::ALL {
            let range = self.ranges.ranges[category.index()];
            for (ordinal, slot) in self
                .adapter
                .roots
                .iter()
                .skip(range.start)
                .take(range.len)
                .enumerate()
            {
                callback(category, ordinal, slot);
            }
        }
    }

    pub(crate) fn rootset_mut(&mut self) -> &mut Rootset<'roots> {
        self.adapter.rootset_mut()
    }

    /// Return the verified contiguous range containing every queued message
    /// root and queued sequence-trace label root.
    ///
    /// The category seal reserves these two categories as one aggregate and
    /// verifies every slot before this inventory exists. This projection adds
    /// no second traversal or independently minted root authority.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn selected_mailbox_root_range(&self) -> dreamvm_term::RegionSetCollectionRootRange {
        let messages = self.ranges.ranges[RootCategory::InboxMessage.index()];
        let labels = self.ranges.ranges[RootCategory::InboxSeqTraceLabel.index()];
        let message_end = messages
            .start
            .checked_add(messages.len)
            .expect("verified inbox message range cannot overflow");
        assert_eq!(
            message_end, labels.start,
            "verified inbox message and label ranges remain contiguous"
        );
        let len = messages
            .len
            .checked_add(labels.len)
            .expect("verified inbox aggregate range cannot overflow");
        let end = messages
            .start
            .checked_add(len)
            .expect("verified inbox aggregate range cannot overflow");
        assert!(
            end <= self.adapter.roots.len(),
            "verified inbox aggregate range fits the complete root view"
        );
        dreamvm_term::RegionSetCollectionRootRange::new(messages.start, len)
    }

    /// Consume the verified mutable slots while retaining every zero owner.
    ///
    /// The scheduler keeps the second value live beside the one-shot heap
    /// transaction. No raw RegionSet owner or root-scan identity crosses this
    /// boundary.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn into_process_region_install_parts(
        self,
    ) -> (Rootset<'roots>, RetainedZeroRoots<'roots>) {
        let Self {
            adapter,
            _zero_roots,
            #[cfg(any(feature = "unsafe-arena", feature = "term-heap-kernel-migration"))]
                ranges: _,
            #[cfg(any(test, feature = "test-observability"))]
                report: _,
        } = self;
        (adapter.into_rootset(), _zero_roots)
    }

    /// Consume one admitted inventory for selected RegionSet collection.
    ///
    /// The post-rewrite operation is derived from the same verified category
    /// ranges as the rootset. It retains only the purpose-private semantic
    /// workspace borrow and logical holder geometry until the collector has
    /// rewritten every slot.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn into_process_region_collection_parts(
        self,
    ) -> (
        Rootset<'roots>,
        RetainedZeroRoots<'roots>,
        ProcessRegionPostCollection<'roots>,
    ) {
        let Self {
            adapter,
            mut _zero_roots,
            ranges,
            #[cfg(any(test, feature = "test-observability"))]
                report: _,
        } = self;
        let map_update_range = ranges.ranges[RootCategory::ResidentMapUpdate.index()];
        let mut post_collection = match _zero_roots.map_update_post_collection.take() {
            Some(authority) => ProcessRegionPostCollection::map_update(
                authority.update_generation,
                map_update_range.start,
                map_update_range.len,
                authority.roots_len,
                authority.semantic_roots_len,
                authority.workspace,
            ),
            None => {
                assert_eq!(
                    map_update_range.len, 0,
                    "a nonempty map-update category retains postcollection authority"
                );
                ProcessRegionPostCollection::none()
            }
        };
        let map_query_range = ranges.ranges[RootCategory::ResidentGetMapElementsSource.index()];
        match _zero_roots.map_query_post_collection.take() {
            Some(authority) => {
                post_collection = post_collection.with_map_query(
                    authority.update_generation,
                    map_query_range.start,
                    map_query_range.len,
                    authority.roots_len,
                    authority.semantic_roots_len,
                    authority.workspace,
                );
            }
            None => assert_eq!(
                map_query_range.len, 0,
                "a nonempty map-query category retains postcollection authority"
            ),
        }
        let lexical_semantic_range = ranges.ranges[RootCategory::ResidentLexicalSemantic.index()];
        match _zero_roots.lexical_semantic_post_collection.take() {
            Some(authority) => {
                post_collection = post_collection.with_lexical_semantic(
                    authority.update_generation,
                    lexical_semantic_range.start,
                    lexical_semantic_range.len,
                    authority.roots_len,
                    authority.semantic_roots_len,
                    authority.workspace,
                );
            }
            None => assert_eq!(
                lexical_semantic_range.len, 0,
                "a nonempty lexical semantic category retains postcollection authority"
            ),
        }
        let yielding_bif_range = ranges.ranges[RootCategory::YieldingBif.index()];
        post_collection = post_collection.with_yielding_map_snapshots(
            yielding_bif_range.start,
            yielding_bif_range.len,
            core::mem::take(&mut _zero_roots.yielding_map_snapshot_post_collection),
        );
        post_collection = post_collection.with_yielding_semantic_pair(
            yielding_bif_range.start,
            yielding_bif_range.len,
            _zero_roots.yielding_semantic_pair_post_collection.take(),
        );
        (adapter.into_rootset(), _zero_roots, post_collection)
    }

    #[cfg(not(feature = "unsafe-arena"))]
    pub(crate) fn rootset(&self) -> &Rootset<'roots> {
        self.adapter.rootset()
    }

    #[cfg(any(test, feature = "test-observability"))]
    pub(crate) const fn report(&self) -> RootReport {
        self.report
    }
}

fn visit_scope<'roots, const HEAP_BEARING_ONLY: bool>(
    scope: RootScope<'roots>,
    sink: &mut impl RootSink<'roots, RootWord>,
) -> RetainedZeroRoots<'roots> {
    let RootScope {
        process,
        execution,
        table,
    } = scope;

    #[cfg(feature = "term-heap-kernel-migration")]
    let mut map_update_post_collection = None;
    #[cfg(feature = "term-heap-kernel-migration")]
    let mut map_query_post_collection = None;
    #[cfg(feature = "term-heap-kernel-migration")]
    let mut lexical_semantic_post_collection = None;
    #[cfg(feature = "term-heap-kernel-migration")]
    let mut yielding_map_snapshot_post_collection = Vec::new();
    #[cfg(feature = "term-heap-kernel-migration")]
    let mut yielding_semantic_pair_post_collection = None;
    let execution = match execution {
        ExecutionRoots::Running {
            interp,
            x_extent,
            y_extent,
            zero,
        } => {
            let retained = visit_execution::<HEAP_BEARING_ONLY>(
                interp,
                ExecutionLifecycle::Running { x_extent, y_extent },
                sink,
            );
            #[cfg(feature = "term-heap-kernel-migration")]
            {
                map_update_post_collection = retained.0;
                map_query_post_collection = retained.1;
                lexical_semantic_post_collection = retained.2;
                yielding_map_snapshot_post_collection = retained.3;
                yielding_semantic_pair_post_collection = retained.4;
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            assert!(
                retained.0.is_none()
                    && retained.1.is_none()
                    && retained.2.is_none()
                    && retained.3.is_empty()
                    && retained.4.is_none()
            );
            ExecutionZeroRoots::Interpreter(zero)
        }
        ExecutionRoots::Hibernate0 {
            interp,
            continuation,
            zero,
        } => {
            interp.assert_hibernate_handoff(continuation);
            let retained =
                visit_execution::<HEAP_BEARING_ONLY>(interp, ExecutionLifecycle::Hibernate0, sink);
            assert!(
                retained.0.is_none()
                    && retained.1.is_none()
                    && retained.2.is_none()
                    && retained.3.is_empty()
                    && retained.4.is_none(),
                "hibernate cannot retain map semantic postcollection work"
            );
            ExecutionZeroRoots::Interpreter(zero)
        }
        ExecutionRoots::Hibernate3 {
            interp,
            continuation,
            arity,
            zero,
        } => {
            interp.assert_hibernate_handoff(continuation);
            let retained = visit_execution::<HEAP_BEARING_ONLY>(
                interp,
                ExecutionLifecycle::Hibernate3 { arity },
                sink,
            );
            assert!(
                retained.0.is_none()
                    && retained.1.is_none()
                    && retained.2.is_none()
                    && retained.3.is_empty()
                    && retained.4.is_none(),
                "hibernate/3 cannot retain map semantic postcollection work"
            );
            ExecutionZeroRoots::Interpreter(zero)
        }
        ExecutionRoots::Taskless { native_owner } => ExecutionZeroRoots::Taskless(native_owner),
        #[cfg(feature = "term-heap-kernel-migration")]
        ExecutionRoots::RustHost { native_owner } => ExecutionZeroRoots::RustHost(native_owner),
    };

    let process = visit_process(process, sink);
    RetainedZeroRoots {
        process,
        execution,
        table,
        #[cfg(feature = "term-heap-kernel-migration")]
        map_update_post_collection,
        #[cfg(feature = "term-heap-kernel-migration")]
        map_query_post_collection,
        #[cfg(feature = "term-heap-kernel-migration")]
        lexical_semantic_post_collection,
        #[cfg(feature = "term-heap-kernel-migration")]
        yielding_map_snapshot_post_collection,
        #[cfg(feature = "term-heap-kernel-migration")]
        yielding_semantic_pair_post_collection,
    }
}

fn visit_execution<'roots, const HEAP_BEARING_ONLY: bool>(
    interp: &'roots mut InterpreterProcess,
    lifecycle: ExecutionLifecycle,
    sink: &mut impl RootSink<'roots, RootWord>,
) -> ExecutionPostCollectionAuthorities<'roots> {
    let lifecycle = match lifecycle {
        ExecutionLifecycle::Running { x_extent, y_extent } => {
            InterpreterExecutionRootLifecycle::Running { x_extent, y_extent }
        }
        ExecutionLifecycle::Hibernate0 => InterpreterExecutionRootLifecycle::Hibernate0,
        ExecutionLifecycle::Hibernate3 { arity } => {
            InterpreterExecutionRootLifecycle::Hibernate3 { arity }
        }
    };
    #[cfg_attr(
        not(feature = "term-heap-kernel-migration"),
        allow(unused_mut, unused_variables, unused_assignments)
    )]
    let mut map_update_post_collection = None;
    #[cfg_attr(
        not(feature = "term-heap-kernel-migration"),
        allow(unused_mut, unused_variables, unused_assignments)
    )]
    let mut map_query_post_collection = None;
    #[cfg_attr(
        not(feature = "term-heap-kernel-migration"),
        allow(unused_mut, unused_variables, unused_assignments)
    )]
    let mut lexical_semantic_post_collection = None;
    #[cfg_attr(
        not(feature = "term-heap-kernel-migration"),
        allow(unused_mut, unused_variables)
    )]
    let mut yielding_map_snapshot_post_collection = Vec::new();
    #[cfg_attr(
        not(feature = "term-heap-kernel-migration"),
        allow(unused_mut, unused_variables)
    )]
    let mut yielding_semantic_pair_post_collection = None;
    interp.visit_execution_roots_mut(
        lifecycle,
        |role, slot| {
            let category = match role {
                InterpreterExecutionRootRole::XRegister => RootCategory::XRegister,
                InterpreterExecutionRootRole::YStack => RootCategory::YStack,
                InterpreterExecutionRootRole::ProcessDictionaryKey => {
                    RootCategory::ProcessDictionaryKey
                }
                InterpreterExecutionRootRole::ProcessDictionaryValue => {
                    RootCategory::ProcessDictionaryValue
                }
                InterpreterExecutionRootRole::CaughtStacktrace => RootCategory::CaughtStacktrace,
                InterpreterExecutionRootRole::CaughtCatchValue => RootCategory::CaughtCatchValue,
                InterpreterExecutionRootRole::Exception => RootCategory::Exception,
                InterpreterExecutionRootRole::PendingApply => RootCategory::PendingApply,
                InterpreterExecutionRootRole::ModuleActivationRetry => {
                    RootCategory::ModuleActivationRetry
                }
                InterpreterExecutionRootRole::YieldingBif => RootCategory::YieldingBif,
                InterpreterExecutionRootRole::ResidentOperand => RootCategory::ResidentOperand,
                InterpreterExecutionRootRole::ResidentSelectVal => RootCategory::ResidentSelectVal,
                InterpreterExecutionRootRole::ResidentGetMapElementsSource => {
                    RootCategory::ResidentGetMapElementsSource
                }
                InterpreterExecutionRootRole::ResidentMapUpdate => RootCategory::ResidentMapUpdate,
                InterpreterExecutionRootRole::ResidentSendDetach => {
                    RootCategory::ResidentSendDetach
                }
                InterpreterExecutionRootRole::ResidentSendOptions => {
                    RootCategory::ResidentSendOptions
                }
                InterpreterExecutionRootRole::ResidentPersistentTermDetach => {
                    RootCategory::ResidentPersistentTermDetach
                }
                InterpreterExecutionRootRole::ResidentTracePatternDetach => {
                    RootCategory::ResidentTracePatternDetach
                }
                InterpreterExecutionRootRole::ResidentCallTraceSource => {
                    RootCategory::ResidentCallTraceSource
                }
                InterpreterExecutionRootRole::ResidentLexicalSemantic => {
                    RootCategory::ResidentLexicalSemantic
                }
                InterpreterExecutionRootRole::ResidentNifInit => RootCategory::ResidentNifInit,
                InterpreterExecutionRootRole::ResidentEts => RootCategory::ResidentEts,
                InterpreterExecutionRootRole::ResidentWritableConstruction => {
                    RootCategory::ResidentWritableConstruction
                }
                InterpreterExecutionRootRole::ResidentPutRecord => RootCategory::ResidentPutRecord,
                InterpreterExecutionRootRole::ResidentModuleInfo => {
                    RootCategory::ResidentModuleInfo
                }
                InterpreterExecutionRootRole::ResidentStatelessBif => {
                    RootCategory::ResidentStatelessBif
                }
                InterpreterExecutionRootRole::ResidentIntrospectSource => {
                    RootCategory::ResidentIntrospectSource
                }
            };
            if !matches!(
                role,
                InterpreterExecutionRootRole::XRegister | InterpreterExecutionRootRole::YStack
            ) || admit_execution_slot::<HEAP_BEARING_ONLY>(slot)
            {
                sink.root(category, slot);
            }
        },
        #[cfg(feature = "term-heap-kernel-migration")]
        |update_generation, roots_len, semantic_roots_len, workspace| {
            assert!(
                map_update_post_collection.is_none(),
                "one interpreter owns at most one map-update workspace"
            );
            map_update_post_collection = Some(MapUpdatePostCollectionAuthority {
                update_generation,
                roots_len,
                semantic_roots_len,
                workspace,
            });
        },
        #[cfg(feature = "term-heap-kernel-migration")]
        |update_generation, roots_len, semantic_roots_len, workspace| {
            assert!(
                map_query_post_collection.is_none(),
                "one interpreter owns at most one map-query workspace"
            );
            map_query_post_collection = Some(MapQueryPostCollectionAuthority {
                update_generation,
                roots_len,
                semantic_roots_len,
                workspace,
            });
        },
        #[cfg(feature = "term-heap-kernel-migration")]
        |update_generation, roots_len, semantic_roots_len, workspace| {
            assert!(
                lexical_semantic_post_collection.is_none(),
                "one interpreter owns at most one lexical semantic workspace"
            );
            lexical_semantic_post_collection = Some(LexicalSemanticPostCollectionAuthority {
                update_generation,
                roots_len,
                semantic_roots_len,
                workspace,
            });
        },
        #[cfg(feature = "term-heap-kernel-migration")]
        |snapshot_generation,
         source_category_ordinal,
         semantic_category_start,
         semantic_roots_len,
         workspace| {
            yielding_map_snapshot_post_collection.push(
                YieldingMapSnapshotPostCollectionAuthority::new(
                    snapshot_generation,
                    source_category_ordinal,
                    semantic_category_start,
                    semantic_roots_len,
                    workspace,
                ),
            );
        },
        #[cfg(feature = "term-heap-kernel-migration")]
        |generation,
         left_category_ordinal,
         right_category_ordinal,
         semantic_category_start,
         semantic_roots_len,
         workspace| {
            assert!(
                yielding_semantic_pair_post_collection.is_none(),
                "one yielding BIF owns at most one semantic-pair workspace"
            );
            yielding_semantic_pair_post_collection =
                Some(YieldingSemanticPairPostCollectionAuthority::new(
                    generation,
                    left_category_ordinal,
                    right_category_ordinal,
                    semantic_category_start,
                    semantic_roots_len,
                    workspace,
                ));
        },
    );
    (
        map_update_post_collection,
        map_query_post_collection,
        lexical_semantic_post_collection,
        yielding_map_snapshot_post_collection,
        yielding_semantic_pair_post_collection,
    )
}

#[inline]
fn admit_execution_slot<const HEAP_BEARING_ONLY: bool>(slot: &RootWord) -> bool {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        !HEAP_BEARING_ONLY || !slot.is_immediate()
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        let _ = (HEAP_BEARING_ONLY, slot);
        true
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn visit_process<'roots>(
    process: ProcessRootScope<'roots>,
    sink: &mut impl RootSink<'roots, RootWord>,
) -> ProcessZeroRoots<'roots> {
    let ProcessRootScope {
        inbox,
        active_seq_trace_token,
        rare,
        opaque,
        detached,
    } = process;

    if let Some(token) = active_seq_trace_token {
        sink.root(RootCategory::ActiveSeqTraceLabel, &mut token.label);
    }
    let fragment_authority = inbox.visit_roots_mut(|kind, slot| {
        let category = match kind {
            InboxRootKind::Message => RootCategory::InboxMessage,
            InboxRootKind::SeqTraceLabel => RootCategory::InboxSeqTraceLabel,
        };
        sink.root(category, slot);
    });

    if let Some(rare) = rare.as_deref_mut() {
        for builder in rare.deferred_message_builders.values_mut() {
            for slot in builder.term_roots_mut() {
                sink.root(RootCategory::DeferredMessage, slot);
            }
        }
        for value in rare.io_opts.values_mut() {
            sink.root(RootCategory::IoOption, value);
        }
    }

    ProcessZeroRoots {
        opaque,
        detached,
        attached_fragment: fragment_authority,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn visit_process<'roots>(
    process: ProcessRootScope<'roots>,
    sink: &mut impl RootSink<'roots, RootWord>,
) -> ProcessZeroRoots {
    let complete = process.process.visit_execution_roots_mut(|kind, slot| {
        let category = match kind {
            ProcessExecutionRootKind::ActiveSeqTraceLabel => RootCategory::ActiveSeqTraceLabel,
            ProcessExecutionRootKind::InboxMessage => RootCategory::InboxMessage,
            ProcessExecutionRootKind::InboxSeqTraceLabel => RootCategory::InboxSeqTraceLabel,
            ProcessExecutionRootKind::InboxSignalExitReason => RootCategory::InboxSignalExitReason,
            ProcessExecutionRootKind::InboxSignalSeqTraceLabel => {
                RootCategory::InboxSignalSeqTraceLabel
            }
            ProcessExecutionRootKind::InboxSignalDownTag => RootCategory::InboxSignalDownTag,
            ProcessExecutionRootKind::InboxSignalDownReason => RootCategory::InboxSignalDownReason,
            ProcessExecutionRootKind::InboxSignalSystemTaskRequestId => {
                RootCategory::InboxSignalSystemTaskRequestId
            }
            ProcessExecutionRootKind::PendingSystemGcRequestId => {
                RootCategory::PendingSystemGcRequestId
            }
            ProcessExecutionRootKind::PendingSystemCodeCheckRequestId => {
                RootCategory::PendingSystemCodeCheckRequestId
            }
            ProcessExecutionRootKind::InboxSignalAliasMessage => {
                RootCategory::InboxSignalAliasMessage
            }
            ProcessExecutionRootKind::InboxSignalAliasSeqTraceLabel => {
                RootCategory::InboxSignalAliasSeqTraceLabel
            }
            ProcessExecutionRootKind::DeferredMessage => RootCategory::DeferredMessage,
            ProcessExecutionRootKind::IoOption => RootCategory::IoOption,
            ProcessExecutionRootKind::PendingOwnerExitReason => {
                RootCategory::PendingOwnerExitReason
            }
            ProcessExecutionRootKind::ResidentIntrospectSource => {
                RootCategory::ResidentIntrospectSource
            }
            ProcessExecutionRootKind::ResidentProcessSendDetach => {
                RootCategory::ResidentProcessSendDetach
            }
            ProcessExecutionRootKind::ResidentNativeMailboxDetach => {
                RootCategory::ResidentNativeMailboxDetach
            }
            ProcessExecutionRootKind::ResidentMailboxAwaitMessage => {
                RootCategory::ResidentMailboxAwaitMessage
            }
            ProcessExecutionRootKind::ResidentSignalFold => RootCategory::ResidentSignalFold,
        };
        sink.root(category, slot);
    });
    ProcessZeroRoots { complete }
}

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    #[cfg(feature = "unsafe-arena")]
    use std::sync::Arc;

    use dreamvm_error::{
        ApplyFunContinuation, ApplyFunExecution, DeferredMessageBuildStep, DeferredMessageBuilder,
        Exception, YieldingBifContinuation, YieldingBifStep,
    };
    use dreamvm_interp::{LatencyPolicy, Process as InterpreterProcess};
    use dreamvm_process::{MsgToken, PendingApplyFun, SeqTraceToken, SpawnIntent, SpawnOpts};
    use dreamvm_term::{OffHeapTerm, Pid, Term};
    use proptest::prelude::*;

    use super::*;
    use crate::{ProcessKernel, Task};

    struct OneRootYield(Term);

    impl YieldingBifContinuation for OneRootYield {
        fn resume(&mut self) -> YieldingBifStep {
            unreachable!("root inventory does not resume yielding work")
        }

        fn term_roots_mut(&mut self) -> Box<dyn Iterator<Item = &mut Term> + '_> {
            Box::new(std::iter::once(&mut self.0))
        }

        fn term_root_count(&self) -> usize {
            1
        }
    }

    struct OneRootBuilder(Term);

    impl DeferredMessageBuilder for OneRootBuilder {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn resume(&mut self) -> DeferredMessageBuildStep {
            unreachable!("root inventory does not resume deferred builders")
        }

        fn term_roots_mut(&mut self) -> Box<dyn Iterator<Item = &mut Term> + '_> {
            Box::new(std::iter::once(&mut self.0))
        }

        fn term_root_count(&self) -> usize {
            1
        }
    }

    struct ManyRootYield(Vec<Term>);

    impl YieldingBifContinuation for ManyRootYield {
        fn resume(&mut self) -> YieldingBifStep {
            unreachable!("root inventory does not resume yielding work")
        }

        fn term_roots_mut(&mut self) -> Box<dyn Iterator<Item = &mut Term> + '_> {
            Box::new(self.0.iter_mut())
        }

        fn term_root_count(&self) -> usize {
            self.0.len()
        }
    }

    struct ManyRootBuilder(Vec<Term>);

    impl DeferredMessageBuilder for ManyRootBuilder {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn resume(&mut self) -> DeferredMessageBuildStep {
            unreachable!("root inventory does not resume deferred builders")
        }

        fn term_roots_mut(&mut self) -> Box<dyn Iterator<Item = &mut Term> + '_> {
            Box::new(self.0.iter_mut())
        }

        fn term_root_count(&self) -> usize {
            self.0.len()
        }
    }

    struct BadRootCountYield(Term);

    impl YieldingBifContinuation for BadRootCountYield {
        fn resume(&mut self) -> YieldingBifStep {
            unreachable!("root inventory does not resume yielding work")
        }

        fn term_roots_mut(&mut self) -> Box<dyn Iterator<Item = &mut Term> + '_> {
            Box::new(std::iter::once(&mut self.0))
        }

        fn term_root_count(&self) -> usize {
            0
        }
    }

    struct Harness {
        kernel: ProcessKernel,
        pid: Pid,
    }

    impl Harness {
        fn new() -> Self {
            let mut kernel = ProcessKernel::new();
            kernel
                .claim_resident_home()
                .expect("the root fixture starts on its final thread");
            let pid = kernel
                .test_admit_pending_beam(
                    SpawnOpts::default(),
                    SpawnIntent::BadFunTuple {
                        tuple: OffHeapTerm::detach(&Term::nil()),
                    },
                )
                .expect("root fixture pending admission");
            let module = crate::portable_return_test_module("root_inventory_test");
            let activated = crate::activate_test_module_for_state(kernel.state(), module);
            let task = Task::new(pid.clone(), InterpreterProcess::new(pid.clone()), activated);
            assert!(kernel.activate_pending_beam(&pid, task, |_| {}));
            Self { kernel, pid }
        }

        #[cfg(feature = "unsafe-arena")]
        fn with_task<R>(&self, read: impl FnOnce(&Task<LatencyPolicy>) -> R) -> R {
            self.kernel
                .with_beam_task(&self.pid, read)
                .expect("resident task")
        }

        fn with_task_mut<R>(&mut self, write: impl FnOnce(&mut Task<LatencyPolicy>) -> R) -> R {
            self.kernel
                .with_beam_task_mut(&self.pid, write)
                .expect("resident task")
        }

        fn running_report(&mut self, x_extent: usize, y_extent: usize) -> RootReport {
            if cfg!(feature = "unsafe-arena") {
                self.running_report_with_admission::<true>(x_extent, y_extent)
            } else {
                self.running_report_with_admission::<false>(x_extent, y_extent)
            }
        }

        fn running_report_with_admission<const HEAP_BEARING_ONLY: bool>(
            &mut self,
            x_extent: usize,
            y_extent: usize,
        ) -> RootReport {
            let plan =
                self.running_prediction_with_admission::<HEAP_BEARING_ONLY>(x_extent, y_extent);
            self.with_running_inventory::<HEAP_BEARING_ONLY, _>(
                x_extent,
                y_extent,
                plan,
                |_, inventory| inventory.report(),
            )
        }

        fn with_running_inventory<const HEAP_BEARING_ONLY: bool, R>(
            &mut self,
            x_extent: usize,
            y_extent: usize,
            plan: RootCountPlan,
            run: impl for<'roots> FnOnce(
                &'roots mut dreamvm_gc::ProcessHeap,
                &mut RootInventory<'roots>,
            ) -> R,
        ) -> R {
            self.with_running_root_scope_for_test(x_extent, y_extent, |heap, scope| {
                let mut inventory =
                    RootInventory::collect_with_admission::<HEAP_BEARING_ONLY>(scope, plan)
                        .expect("count contract matches enumeration");
                run(heap, &mut inventory)
            })
        }

        fn with_running_root_scope_for_test<R>(
            &mut self,
            x_extent: usize,
            y_extent: usize,
            run: impl for<'roots> FnOnce(&'roots mut dreamvm_gc::ProcessHeap, RootScope<'roots>) -> R,
        ) -> R {
            self.kernel
                .drive_next_beam(|scope| {
                    let (task, mut resident) = scope.into_parts();
                    resident
                        .with_running_root_scope_for_test(task, x_extent, y_extent, run)
                        .expect("the root fixture has no native execution owner")
                })
                .expect("root fixture Store stays coherent")
                .expect("root fixture is runnable")
                .value
        }

        fn running_prediction(&self, x_extent: usize, y_extent: usize) -> RootCountPlan {
            self.running_prediction_with_admission::<false>(x_extent, y_extent)
        }

        fn running_prediction_with_admission<const HEAP_BEARING_ONLY: bool>(
            &self,
            x_extent: usize,
            y_extent: usize,
        ) -> RootCountPlan {
            self.kernel
                .with_resident(&self.pid, |process| {
                    self.kernel
                        .with_beam_task(&self.pid, |task| {
                            RootCountPlan::running_with_admission::<HEAP_BEARING_ONLY>(
                                process,
                                &task.interp,
                                x_extent,
                                y_extent,
                            )
                        })
                        .expect("resident task")
                })
                .expect("resident process")
        }

        fn hibernate_report(&mut self, continuation: HibernateContinuation) -> RootReport {
            if cfg!(feature = "unsafe-arena") {
                self.hibernate_report_with_admission::<true>(continuation)
            } else {
                self.hibernate_report_with_admission::<false>(continuation)
            }
        }

        fn hibernate_report_with_admission<const HEAP_BEARING_ONLY: bool>(
            &mut self,
            continuation: HibernateContinuation,
        ) -> RootReport {
            let plan = self
                .kernel
                .with_resident(&self.pid, |process| {
                    self.kernel
                        .with_beam_task(&self.pid, |task| {
                            RootCountPlan::hibernate_with_admission::<HEAP_BEARING_ONLY>(
                                process,
                                &task.interp,
                                continuation,
                            )
                        })
                        .expect("resident task")
                })
                .expect("resident process");
            self.kernel
                .drive_next_beam(|scope| {
                    let (task, mut resident) = scope.into_parts();
                    resident
                        .with_hibernate_root_scope_for_test(task, continuation, |_, scope| {
                            RootInventory::collect_with_admission::<HEAP_BEARING_ONLY>(scope, plan)
                                .expect("count contract matches enumeration")
                                .report()
                        })
                        .expect("the root fixture has no native execution owner")
                })
                .expect("root fixture Store stays coherent")
                .expect("root fixture is runnable")
                .value
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    macro_rules! with_running_root_scope {
        ($harness:expr, |$heap:ident, $scope:ident| $body:block) => {{
            let harness = &mut *$harness;
            harness.with_running_root_scope_for_test(0, 0, |$heap, $scope| $body)
        }};
    }

    fn heap_term(value: i64) -> Term {
        Term::cons(Term::int(value), Term::nil())
    }

    fn expected_filtered_extent(full: usize, heap_terms: usize) -> usize {
        if cfg!(feature = "unsafe-arena") {
            heap_terms
        } else {
            full
        }
    }

    #[cfg(feature = "unsafe-arena")]
    fn assert_singleton(term: &Term, expected: i64) {
        let (head, tail) = term
            .as_cons()
            .expect("root remains a cons after collection");
        assert_eq!(head.as_int(), Some(expected));
        assert!(tail.is_nil());
    }

    #[cfg(feature = "unsafe-arena")]
    fn singleton_value(term: &Term) -> i64 {
        let (head, tail) = term
            .as_cons()
            .expect("root remains a cons after collection");
        assert!(tail.is_nil());
        head.as_int().expect("singleton head remains an integer")
    }

    #[cfg(feature = "unsafe-arena")]
    struct LegacyAppendSink<'roots> {
        roots: Rootset<'roots>,
    }

    #[cfg(feature = "unsafe-arena")]
    impl<'roots> RootSink<'roots, Term> for LegacyAppendSink<'roots> {
        fn root(&mut self, _category: RootCategory, slot: &'roots mut Term) {
            self.roots.push(slot);
        }
    }

    #[cfg(feature = "unsafe-arena")]
    struct LegacyReferenceInventory<'roots> {
        roots: Rootset<'roots>,
        _zero_roots: RetainedZeroRoots<'roots>,
    }

    fn synthetic_interleaved_plan(
        dictionary_entries: usize,
        inbox_messages: usize,
        inbox_labels: usize,
    ) -> RootCountPlan {
        let mut plan = RootCountPlan::new(RootLifecycle::Running, 0, 0);
        plan.counts
            .set_slot_count(RootCategory::ProcessDictionaryKey, dictionary_entries);
        plan.counts
            .set_slot_count(RootCategory::ProcessDictionaryValue, dictionary_entries);
        plan.inbox_roots = inbox_messages
            .checked_add(inbox_labels)
            .expect("synthetic inbox root count overflowed");
        plan
    }

    fn synthetic_words(seal: &VerifiedRootCategorySeal<'_, u64>) -> Vec<u64> {
        seal.slots
            .iter()
            .map(|slot| **slot.as_ref().expect("verified slot"))
            .collect()
    }

    #[test]
    fn category_table_is_an_exact_ordinal_bijection() {
        assert_eq!(RootCategory::COUNT, 60);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        assert_eq!(RootZeroCategorySet::current_contract().len(), 11);
        #[cfg(feature = "term-heap-kernel-migration")]
        assert_eq!(RootZeroCategorySet::current_contract().len(), 12);
        assert_eq!(RootCategory::ALL.len(), RootCategory::COUNT);
        let mut seen = [false; RootCategory::COUNT];

        for category in RootCategory::ALL {
            let ordinal = category.index();
            assert!(ordinal < RootCategory::COUNT, "{category:?}");
            assert!(!seen[ordinal], "duplicate ordinal for {category:?}");
            seen[ordinal] = true;
        }

        assert!(seen.into_iter().all(|present| present));
    }

    #[test]
    fn interpreter_execution_role_table_is_an_exact_ordinal_bijection() {
        let mut seen = [false; InterpreterExecutionRootRole::ALL.len()];

        for role in InterpreterExecutionRootRole::ALL {
            let ordinal = role as usize;
            assert!(ordinal < seen.len(), "{role:?}");
            assert!(!seen[ordinal], "duplicate ordinal for {role:?}");
            seen[ordinal] = true;
        }

        assert!(seen.into_iter().all(|present| present));
    }

    #[test]
    fn every_category_has_one_explicit_slot_or_zero_disposition() {
        let plan = RootCountPlan::new(RootLifecycle::Taskless, 0, 0);

        for category in RootCategory::ALL {
            assert!(plan.counts.is_classified(category), "{category:?}");
            assert_eq!(
                plan.counts.has_zero_contract(category),
                selected_root_category_disposition(category) == RootCategoryDisposition::TypedZero,
                "{category:?}"
            );
        }
    }

    #[test]
    fn resident_authorities_classify_state_and_store_once() {
        let mut harness = Harness::new();
        let report = harness.running_report(0, 0);
        let counts = report.counts();

        assert!(counts.has_zero_contract(RootCategory::DetachedProcessBoundary));
        assert!(counts.has_zero_contract(RootCategory::OutboundDistribution));
        assert!(counts.has_zero_contract(RootCategory::TimerPayload));
    }

    #[test]
    fn category_seal_rejects_a_missing_typed_zero_authority() {
        let plan = RootCountPlan::new(RootLifecycle::Taskless, 0, 0);
        let seal = RootCategorySeal::<u64>::new(plan);
        let mut zeros = RootZeroCategorySet::current_contract();
        zeros.categories[RootCategory::TimerPayload.index()] = false;

        assert_eq!(
            seal.finish(RootLifecycle::Taskless, 0, 0, zeros).err(),
            Some(RootInventoryError {
                segment: RootCountSegment::ZeroAuthority(RootCategory::TimerPayload),
                declared: 1,
                observed: 0,
            })
        );
    }

    #[test]
    fn category_seal_rejects_an_extra_typed_zero_authority() {
        let plan = RootCountPlan::new(RootLifecycle::Taskless, 0, 0);
        let seal = RootCategorySeal::<u64>::new(plan);
        let mut zeros = RootZeroCategorySet::current_contract();
        zeros.categories[RootCategory::XRegister.index()] = true;

        assert_eq!(
            seal.finish(RootLifecycle::Taskless, 0, 0, zeros).err(),
            Some(RootInventoryError {
                segment: RootCountSegment::ZeroAuthority(RootCategory::XRegister),
                declared: 0,
                observed: 1,
            })
        );
    }

    #[test]
    fn category_seal_rejects_an_ordinary_reserved_hole_without_mutation() {
        let mut plan = RootCountPlan::new(RootLifecycle::Taskless, 0, 0);
        plan.counts.set_slot_count(RootCategory::IoOption, 2);
        let mut present = 0x11_u64;
        let absent = 0x12_u64;
        let original = (present, absent);
        let mut seal = RootCategorySeal::new(plan);
        seal.root(RootCategory::IoOption, &mut present);

        let error = seal
            .finish(
                RootLifecycle::Taskless,
                0,
                0,
                RootZeroCategorySet::current_contract(),
            )
            .err();

        assert_eq!(
            error,
            Some(RootInventoryError {
                segment: RootCountSegment::Category(RootCategory::IoOption),
                declared: 2,
                observed: 1,
            })
        );
        assert_eq!((present, absent), original);
    }

    #[test]
    fn category_seal_rejects_an_unclassified_disposition_without_mutation() {
        let mut plan = RootCountPlan::new(RootLifecycle::Taskless, 0, 0);
        plan.counts.set_slot_count(RootCategory::IoOption, 1);
        plan.counts.classified[RootCategory::IoOption.index()] = false;
        let mut word = 0x21_u64;
        let original = word;
        let mut seal = RootCategorySeal::new(plan);
        seal.root(RootCategory::IoOption, &mut word);

        let error = seal
            .finish(
                RootLifecycle::Taskless,
                0,
                0,
                RootZeroCategorySet::current_contract(),
            )
            .err();

        assert_eq!(
            error,
            Some(RootInventoryError {
                segment: RootCountSegment::Unclassified(RootCategory::IoOption),
                declared: 1,
                observed: 0,
            })
        );
        assert_eq!(word, original);
    }

    #[test]
    fn category_seal_rejects_an_ordinary_overfill_without_mutation() {
        let mut plan = RootCountPlan::new(RootLifecycle::Taskless, 0, 0);
        plan.counts.set_slot_count(RootCategory::IoOption, 1);
        let mut first = 0x31_u64;
        let mut second = 0x32_u64;
        let original = (first, second);
        let mut seal = RootCategorySeal::new(plan);
        seal.root(RootCategory::IoOption, &mut first);
        seal.root(RootCategory::IoOption, &mut second);

        let error = seal
            .finish(
                RootLifecycle::Taskless,
                0,
                0,
                RootZeroCategorySet::current_contract(),
            )
            .err();

        assert_eq!(
            error,
            Some(RootInventoryError {
                segment: RootCountSegment::Category(RootCategory::IoOption),
                declared: 1,
                observed: 2,
            })
        );
        assert_eq!((first, second), original);
    }

    #[test]
    fn category_seal_rejects_inbox_underfill_without_mutation() {
        let mut plan = RootCountPlan::new(RootLifecycle::Taskless, 0, 0);
        plan.inbox_roots = 3;
        let mut message = 0x41_u64;
        let mut label = 0x42_u64;
        let original = (message, label);
        let mut seal = RootCategorySeal::new(plan);
        seal.root(RootCategory::InboxMessage, &mut message);
        seal.root(RootCategory::InboxSeqTraceLabel, &mut label);

        let error = seal
            .finish(
                RootLifecycle::Taskless,
                0,
                0,
                RootZeroCategorySet::current_contract(),
            )
            .err();

        assert_eq!(
            error,
            Some(RootInventoryError {
                segment: RootCountSegment::Inbox,
                declared: 3,
                observed: 2,
            })
        );
        assert_eq!((message, label), original);
    }

    #[test]
    fn category_seal_rejects_inbox_overfill_without_mutation() {
        let mut plan = RootCountPlan::new(RootLifecycle::Taskless, 0, 0);
        plan.inbox_roots = 1;
        let mut message = 0x51_u64;
        let mut label = 0x52_u64;
        let original = (message, label);
        let mut seal = RootCategorySeal::new(plan);
        seal.root(RootCategory::InboxMessage, &mut message);
        seal.root(RootCategory::InboxSeqTraceLabel, &mut label);

        let error = seal
            .finish(
                RootLifecycle::Taskless,
                0,
                0,
                RootZeroCategorySet::current_contract(),
            )
            .err();

        assert_eq!(
            error,
            Some(RootInventoryError {
                segment: RootCountSegment::Inbox,
                declared: 1,
                observed: 2,
            })
        );
        assert_eq!((message, label), original);
    }

    #[test]
    fn category_seal_accepts_an_empty_inventory() {
        let plan = RootCountPlan::new(RootLifecycle::Taskless, 0, 0);
        let verified = RootCategorySeal::<u64>::new(plan)
            .finish(
                RootLifecycle::Taskless,
                0,
                0,
                RootZeroCategorySet::current_contract(),
            )
            .expect("an empty inventory exactly fills an empty reservation");

        assert!(verified.slots.is_empty());
        assert_eq!(
            verified.ranges.get(RootCategory::InboxMessage),
            RootCategoryRange { start: 0, len: 0 }
        );
        assert_eq!(
            verified.ranges.get(RootCategory::InboxSeqTraceLabel),
            RootCategoryRange { start: 0, len: 0 }
        );
    }

    #[test]
    fn category_seal_preserves_a_message_only_inbox() {
        let mut plan = RootCountPlan::new(RootLifecycle::Taskless, 0, 0);
        plan.inbox_roots = 3;
        let mut messages = [0x61_u64, 0x62, 0x63];
        let mut seal = RootCategorySeal::new(plan);
        for message in &mut messages {
            seal.root(RootCategory::InboxMessage, message);
        }
        let verified = seal
            .finish(
                RootLifecycle::Taskless,
                0,
                0,
                RootZeroCategorySet::current_contract(),
            )
            .expect("messages exactly fill the aggregate inbox reservation");

        assert_eq!(synthetic_words(&verified), [0x61, 0x62, 0x63]);
        assert_eq!(
            verified.ranges.get(RootCategory::InboxMessage),
            RootCategoryRange { start: 0, len: 3 }
        );
        assert_eq!(
            verified.ranges.get(RootCategory::InboxSeqTraceLabel),
            RootCategoryRange { start: 3, len: 0 }
        );
    }

    #[test]
    fn category_seal_reverses_a_label_only_inbox_into_provider_order() {
        let mut plan = RootCountPlan::new(RootLifecycle::Taskless, 0, 0);
        plan.inbox_roots = 3;
        let mut labels = [0x71_u64, 0x72, 0x73];
        let mut seal = RootCategorySeal::new(plan);
        for label in &mut labels {
            seal.root(RootCategory::InboxSeqTraceLabel, label);
        }
        let verified = seal
            .finish(
                RootLifecycle::Taskless,
                0,
                0,
                RootZeroCategorySet::current_contract(),
            )
            .expect("labels exactly fill the aggregate inbox reservation");

        assert_eq!(synthetic_words(&verified), [0x71, 0x72, 0x73]);
        assert_eq!(
            verified.ranges.get(RootCategory::InboxMessage),
            RootCategoryRange { start: 0, len: 0 }
        );
        assert_eq!(
            verified.ranges.get(RootCategory::InboxSeqTraceLabel),
            RootCategoryRange { start: 0, len: 3 }
        );
    }

    #[test]
    fn category_seal_splits_an_odd_interleaved_inbox_without_reordering() {
        let mut plan = RootCountPlan::new(RootLifecycle::Taskless, 0, 0);
        plan.inbox_roots = 5;
        let mut message_a = 0x81_u64;
        let mut message_b = 0x82_u64;
        let mut message_c = 0x83_u64;
        let mut label_a = 0x91_u64;
        let mut label_b = 0x92_u64;
        let mut seal = RootCategorySeal::new(plan);
        seal.root(RootCategory::InboxMessage, &mut message_a);
        seal.root(RootCategory::InboxSeqTraceLabel, &mut label_a);
        seal.root(RootCategory::InboxMessage, &mut message_b);
        seal.root(RootCategory::InboxSeqTraceLabel, &mut label_b);
        seal.root(RootCategory::InboxMessage, &mut message_c);
        let verified = seal
            .finish(
                RootLifecycle::Taskless,
                0,
                0,
                RootZeroCategorySet::current_contract(),
            )
            .expect("front and back placement exactly fill an odd reservation");

        assert_eq!(synthetic_words(&verified), [0x81, 0x82, 0x83, 0x91, 0x92]);
        assert_eq!(
            verified.ranges.get(RootCategory::InboxMessage),
            RootCategoryRange { start: 0, len: 3 }
        );
        assert_eq!(
            verified.ranges.get(RootCategory::InboxSeqTraceLabel),
            RootCategoryRange { start: 3, len: 2 }
        );
        assert_eq!(verified.report.seal().inbox_front_slots(), 3);
        assert_eq!(verified.report.seal().inbox_back_slots(), 2);
    }

    #[test]
    fn interleaved_providers_seal_into_exact_category_major_ranges() {
        let mut dictionary = [(10_u64, 20_u64), (11, 21), (12, 22)];
        let mut inbox = [(30_u64, Some(40_u64)), (31, None), (32, Some(42))];
        let plan = synthetic_interleaved_plan(dictionary.len(), inbox.len(), 2);
        let mut seal = RootCategorySeal::new(plan);

        for (key, value) in &mut dictionary {
            seal.root(RootCategory::ProcessDictionaryKey, key);
            seal.root(RootCategory::ProcessDictionaryValue, value);
        }
        for (message, label) in &mut inbox {
            seal.root(RootCategory::InboxMessage, message);
            if let Some(label) = label {
                seal.root(RootCategory::InboxSeqTraceLabel, label);
            }
        }
        let verified = seal
            .finish(
                RootLifecycle::Running,
                0,
                0,
                RootZeroCategorySet::current_contract(),
            )
            .expect("synthetic counts and zero authorities match");
        let words: Vec<u64> = verified
            .slots
            .iter()
            .map(|slot| **slot.as_ref().expect("verified slot"))
            .collect();

        assert_eq!(words, [10, 11, 12, 20, 21, 22, 30, 31, 32, 40, 42]);
        let dictionary_keys = verified.ranges.get(RootCategory::ProcessDictionaryKey);
        assert_eq!((dictionary_keys.start(), dictionary_keys.len()), (0, 3));
        let dictionary_values = verified.ranges.get(RootCategory::ProcessDictionaryValue);
        assert_eq!((dictionary_values.start(), dictionary_values.len()), (3, 3));
        let inbox_messages = verified.ranges.get(RootCategory::InboxMessage);
        assert_eq!((inbox_messages.start(), inbox_messages.len()), (6, 3));
        let inbox_labels = verified.ranges.get(RootCategory::InboxSeqTraceLabel);
        assert_eq!((inbox_labels.start(), inbox_labels.len()), (9, 2));
        assert_eq!(verified.report.seal().enumerations(), 1);
        assert_eq!(verified.report.seal().placed_slots(), 11);
        assert_eq!(verified.report.seal().retained_zero_categories(), 11);
        assert_eq!(verified.report.seal().inbox_front_slots(), 3);
        assert_eq!(verified.report.seal().inbox_back_slots(), 2);
    }

    proptest! {
        #[test]
        fn representation_neutral_seal_preserves_each_category_order(
            mut dictionary in prop::collection::vec((any::<u16>(), any::<u16>()), 0..32),
            mut inbox in prop::collection::vec(
                (any::<u16>(), prop::option::of(any::<u16>())),
                0..32,
            ),
        ) {
            let dictionary_keys: Vec<_> = dictionary.iter().map(|(key, _)| *key).collect();
            let dictionary_values: Vec<_> =
                dictionary.iter().map(|(_, value)| *value).collect();
            let inbox_messages: Vec<_> = inbox.iter().map(|(message, _)| *message).collect();
            let inbox_labels: Vec<_> = inbox
                .iter()
                .filter_map(|(_, label)| *label)
                .collect();
            let plan = synthetic_interleaved_plan(
                dictionary.len(),
                inbox.len(),
                inbox_labels.len(),
            );
            let mut seal = RootCategorySeal::new(plan);
            for (key, value) in &mut dictionary {
                seal.root(RootCategory::ProcessDictionaryKey, key);
                seal.root(RootCategory::ProcessDictionaryValue, value);
            }
            for (message, label) in &mut inbox {
                seal.root(RootCategory::InboxMessage, message);
                if let Some(label) = label {
                    seal.root(RootCategory::InboxSeqTraceLabel, label);
                }
            }

            let verified = seal
                .finish(
                    RootLifecycle::Running,
                    0,
                    0,
                    RootZeroCategorySet::current_contract(),
                )
                .expect("generated counts and zero authorities match");
            let observed: Vec<u16> = verified
                .slots
                .iter()
                .map(|slot| **slot.as_ref().expect("verified slot"))
                .collect();
            let expected: Vec<u16> = dictionary_keys
                .into_iter()
                .chain(dictionary_values)
                .chain(inbox_messages)
                .chain(inbox_labels)
                .collect();

            prop_assert_eq!(observed, expected);
            prop_assert_eq!(verified.report.seal().enumerations(), 1);
            prop_assert_eq!(
                verified.report.seal().placed_slots(),
                verified.report.counts().total(),
            );
        }
    }

    #[test]
    fn running_scope_reports_the_exact_category_matrix_once() {
        let mut harness = Harness::new();
        let io_key = harness
            .kernel
            .atom_table()
            .intern("root_inventory_io")
            .expect("test atom");
        harness.with_task_mut(|task| {
            task.interp.x_regs[0] = heap_term(1);
            task.interp.x_regs[1] = Term::int(2);
            task.interp.y_stack = vec![heap_term(3), Term::int(4)];
            task.interp.pdict.push((Term::int(5), heap_term(6)));
            task.interp.exception = Some(Exception::error(heap_term(7)));
            task.interp.yielding_bif = Some(Box::new(OneRootYield(heap_term(10))));
        });
        {
            let pid = harness.pid.clone();
            harness
                .kernel
                .with_resident_mut(&pid, |process| {
                    process.flags.seq_trace_token = Some(SeqTraceToken::default());
                    process
                        .inbox
                        .push_message(heap_term(11), MsgToken::Token(Box::default()));
                    let rare = process.rare_mut();
                    rare.io_opts.insert(io_key, heap_term(14));
                    rare.deferred_message_builders
                        .insert(1, Box::new(OneRootBuilder(heap_term(15))));
                })
                .expect("resident process");
        }

        let safe_report = harness.running_report_with_admission::<false>(2, 2);
        let arena_report = harness.running_report_with_admission::<true>(2, 2);
        assert_eq!(safe_report.counts().total(), 14);
        assert_eq!(arena_report.counts().total(), 13);
        let report = harness.running_report(2, 2);
        let counts = report.counts();
        assert_eq!(report.lifecycle(), RootLifecycle::Running);
        assert_eq!(report.x_extent(), 2);
        assert_eq!(report.y_extent(), 2);
        assert_eq!(
            counts.get(RootCategory::XRegister),
            expected_filtered_extent(2, 1)
        );
        assert_eq!(
            counts.get(RootCategory::YStack),
            expected_filtered_extent(2, 1)
        );
        for category in [
            RootCategory::ProcessDictionaryKey,
            RootCategory::ProcessDictionaryValue,
            RootCategory::CaughtStacktrace,
            RootCategory::Exception,
            RootCategory::YieldingBif,
            RootCategory::ActiveSeqTraceLabel,
            RootCategory::InboxMessage,
            RootCategory::InboxSeqTraceLabel,
            RootCategory::DeferredMessage,
            RootCategory::IoOption,
        ] {
            assert_eq!(counts.get(category), 1, "{category:?}");
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        assert_eq!(counts.get(RootCategory::CaughtCatchValue), 0);
        #[cfg(feature = "term-heap-kernel-migration")]
        assert_eq!(counts.get(RootCategory::CaughtCatchValue), 1);
        assert_eq!(counts.get(RootCategory::PendingApply), 0);
        assert_eq!(counts.total(), expected_filtered_extent(2, 1) * 2 + 12);
        for category in [
            RootCategory::OpaqueTrapCapture,
            RootCategory::OpaqueMailboxAwaitCapture,
            RootCategory::DetachedProcessBoundary,
            RootCategory::OutboundDistribution,
            RootCategory::TimerPayload,
            RootCategory::PublicCall,
            RootCategory::AttachedFragment,
            RootCategory::SchedulerTaskBoundary,
            RootCategory::NativeFiberResume,
            RootCategory::OpaqueNativeExecutionOwner,
        ] {
            assert!(counts.has_zero_contract(category), "{category:?}");
        }
    }

    #[cfg(feature = "unsafe-arena")]
    #[test]
    #[allow(unsafe_code)]
    fn running_inventory_rewrites_every_mutable_category_after_a_move() {
        let mut harness = Harness::new();
        let io_key = harness
            .kernel
            .atom_table()
            .intern("moving_root_inventory_io")
            .expect("test atom");
        let pid = harness.pid.clone();
        let arena = harness
            .kernel
            .with_resident_mut(&pid, |process| {
                // SAFETY: the guard is dropped before `harness`, this test keeps
                // the heap alive throughout, and every arena term is installed
                // in a slot admitted by the inventory before collection.
                unsafe { process.heap.install_arena() }
            })
            .expect("resident process");

        harness.with_task_mut(|task| {
            task.interp.x_regs[0] = heap_term(61);
            task.interp.y_stack = vec![heap_term(62)];
            task.interp.pdict.push((heap_term(63), heap_term(64)));
            task.interp.caught_stacktrace = heap_term(65);
            task.interp.exception = Some(Exception::error(heap_term(66)));
            task.interp.pending_apply_fun.push(PendingApplyFun {
                continuation: ApplyFunContinuation::MapsUpdateWith3 {
                    pairs: vec![(heap_term(69), heap_term(70))],
                    key: heap_term(71),
                    idx: 0,
                },
                execution: ApplyFunExecution::Bytecode { entry_ip: 0 },
                resume_ip: 0,
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                omit_raise_site_frame: false,
            });
            task.interp.yielding_bif = Some(Box::new(OneRootYield(heap_term(72))));
        });
        harness
            .kernel
            .with_resident_mut(&pid, |process| {
                process.flags.seq_trace_token = Some(SeqTraceToken {
                    label: heap_term(73),
                    ..SeqTraceToken::default()
                });
                process.inbox.push_message(
                    heap_term(74),
                    MsgToken::Token(Box::new(SeqTraceToken {
                        label: heap_term(75),
                        ..SeqTraceToken::default()
                    })),
                );
                let rare = process.rare_mut();
                rare.deferred_message_builders
                    .insert(1, Box::new(OneRootBuilder(heap_term(76))));
                rare.io_opts.insert(io_key.clone(), heap_term(79));
            })
            .expect("resident process");

        let root_plan = harness.running_prediction_with_admission::<true>(1, 1);
        harness.with_running_inventory::<true, _>(1, 1, root_plan, |heap, inventory| {
            assert!(
                heap.young_len() >= 38,
                "every seeded singleton root occupies two young words"
            );
            heap.gc_minor_roots(inventory.rootset_mut(), None);
        });

        harness.with_task_mut(|task| {
            assert_singleton(&task.interp.x_regs[0], 61);
            assert_singleton(&task.interp.y_stack[0], 62);
            assert_singleton(&task.interp.pdict[0].0, 63);
            assert_singleton(&task.interp.pdict[0].1, 64);
            assert_singleton(&task.interp.caught_stacktrace, 65);
            assert_singleton(
                &task.interp.exception.as_ref().expect("exception").value,
                66,
            );
            let mut apply_index = 0usize;
            task.interp.pending_apply_fun[0].visit_term_roots_mut(|slot| {
                let expected = [69, 70, 71][apply_index];
                apply_index += 1;
                assert_singleton(slot, expected);
            });
            assert_eq!(apply_index, 3);
            let yielding = task
                .interp
                .yielding_bif
                .as_mut()
                .expect("yielding continuation");
            let mut yielding_roots = yielding.term_roots_mut();
            assert_singleton(yielding_roots.next().expect("yielding root"), 72);
            assert!(yielding_roots.next().is_none());
        });
        harness
            .kernel
            .with_resident_mut(&pid, |process| {
                assert_singleton(
                    &process
                        .flags
                        .seq_trace_token
                        .as_ref()
                        .expect("active token")
                        .label,
                    73,
                );
                assert_singleton(&process.inbox.peek_all()[0], 74);
                assert_singleton(
                    &process
                        .inbox
                        .message_token(0)
                        .flatten()
                        .expect("message token")
                        .label,
                    75,
                );
                let rare = process.rare_opt_mut().expect("seeded rare process state");
                let builder = rare
                    .deferred_message_builders
                    .get_mut(&1)
                    .expect("deferred builder");
                let mut builder_roots = builder.term_roots_mut();
                assert_singleton(builder_roots.next().expect("deferred root"), 76);
                assert!(builder_roots.next().is_none());
                drop(builder_roots);
                assert_singleton(rare.io_opts.get(&io_key).expect("io option"), 79);
            })
            .expect("resident process");
        drop(arena);
    }

    #[cfg(feature = "unsafe-arena")]
    #[test]
    #[allow(unsafe_code)]
    fn category_major_seal_matches_legacy_append_collection_semantics() {
        fn collect(use_category_seal: bool) -> Vec<i64> {
            let mut harness = Harness::new();
            let pid = harness.pid.clone();
            let arena = harness
                .kernel
                .with_resident_mut(&pid, |process| {
                    // SAFETY: the guard is dropped before `harness`, every
                    // seeded term belongs to this process heap, and both
                    // inventories retain every admitted mutable slot through
                    // collection.
                    unsafe { process.heap.install_arena() }
                })
                .expect("resident process");
            harness.with_task_mut(|task| {
                task.interp.x_regs[0] = heap_term(101);
                task.interp.pdict = vec![
                    (heap_term(102), heap_term(103)),
                    (heap_term(104), heap_term(105)),
                ];
            });
            harness
                .kernel
                .with_resident_mut(&pid, |process| {
                    process.flags.seq_trace_token = Some(SeqTraceToken {
                        label: heap_term(106),
                        ..SeqTraceToken::default()
                    });
                    process.inbox.push_message(
                        heap_term(107),
                        MsgToken::Token(Box::new(SeqTraceToken {
                            label: heap_term(108),
                            ..SeqTraceToken::default()
                        })),
                    );
                    process
                        .inbox
                        .push_message(heap_term(109), MsgToken::Undefined);
                })
                .expect("resident process");

            let plan = harness.running_prediction_with_admission::<true>(1, 0);
            let capacity = plan.capacity();
            if use_category_seal {
                harness.with_running_inventory::<true, _>(1, 0, plan, |heap, inventory| {
                    heap.gc_minor_roots(inventory.rootset_mut(), None);
                });
            } else {
                harness.with_running_root_scope_for_test(1, 0, |heap, scope| {
                    let mut sink = LegacyAppendSink {
                        roots: Rootset::with_capacity(capacity),
                    };
                    let zero_roots = visit_scope::<true>(scope, &mut sink);
                    let mut inventory = LegacyReferenceInventory {
                        roots: sink.roots,
                        _zero_roots: zero_roots,
                    };
                    heap.gc_minor_roots(&mut inventory.roots, None);
                });
            }

            let mut values = harness.with_task(|task| {
                vec![
                    singleton_value(&task.interp.x_regs[0]),
                    singleton_value(&task.interp.pdict[0].0),
                    singleton_value(&task.interp.pdict[0].1),
                    singleton_value(&task.interp.pdict[1].0),
                    singleton_value(&task.interp.pdict[1].1),
                ]
            });
            harness
                .kernel
                .with_resident(&pid, |process| {
                    values.extend([
                        singleton_value(
                            &process
                                .flags
                                .seq_trace_token
                                .as_ref()
                                .expect("active token")
                                .label,
                        ),
                        singleton_value(&process.inbox.peek_all()[0]),
                        singleton_value(
                            &process
                                .inbox
                                .message_token(0)
                                .flatten()
                                .expect("message token")
                                .label,
                        ),
                        singleton_value(&process.inbox.peek_all()[1]),
                    ]);
                })
                .expect("resident process");
            drop(arena);
            values
        }

        assert_eq!(collect(true), collect(false));
    }

    #[test]
    fn safe_prediction_and_collection_use_the_same_admitted_schema() {
        fn seed(harness: &mut Harness) {
            harness.with_task_mut(|task| {
                task.interp.x_regs[0] = heap_term(41);
                task.interp.x_regs[1] = Term::int(42);
                task.interp.y_stack = vec![heap_term(43)];
                task.interp.pdict.push((Term::int(44), heap_term(45)));
            });
        }

        let mut prediction = Harness::new();
        seed(&mut prediction);
        let predicted = prediction.running_prediction(2, 1);
        let mut collection = Harness::new();
        seed(&mut collection);
        let collected = collection.running_report_with_admission::<false>(2, 1);
        assert_eq!(predicted.capacity(), collected.counts().total());
    }

    #[test]
    fn bad_dynamic_root_count_fails_closed_before_collection() {
        let mut harness = Harness::new();
        harness.with_task_mut(|task| {
            task.interp.yielding_bif = Some(Box::new(BadRootCountYield(heap_term(50))));
        });
        let plan = harness.running_prediction(0, 0);
        let young_before = harness
            .kernel
            .with_resident(&harness.pid, |process| process.heap.young_len())
            .expect("resident process");
        let error = harness.with_running_root_scope_for_test(0, 0, |_, scope| {
            RootInventory::collect(scope, plan).err()
        });
        assert_eq!(
            error,
            Some(RootInventoryError {
                segment: RootCountSegment::Category(RootCategory::YieldingBif),
                declared: 0,
                observed: 1,
            })
        );
        assert_eq!(
            harness
                .kernel
                .with_resident(&harness.pid, |process| process.heap.young_len())
                .expect("resident process"),
            young_before,
            "a rejected inventory never reaches the moving collector"
        );
    }

    #[test]
    fn root_dense_running_inventory_fills_one_exact_reservation() {
        const ROOTS: usize = 128;
        const X_ROOTS: usize = 16;

        let mut harness = Harness::new();
        let io_keys: Vec<_> = (0..ROOTS)
            .map(|index| {
                harness
                    .kernel
                    .atom_table()
                    .intern(&format!("root_dense_io_{index}"))
                    .expect("test atom")
            })
            .collect();
        harness.with_task_mut(|task| {
            assert_eq!(task.interp.x_regs.len(), X_ROOTS);
            for (index, slot) in task.interp.x_regs[..X_ROOTS].iter_mut().enumerate() {
                *slot = heap_term(index as i64);
            }
            task.interp.y_stack = (0..ROOTS)
                .map(|index| heap_term((1_000 + index) as i64))
                .collect();
            task.interp.pdict = (0..ROOTS)
                .map(|index| {
                    (
                        heap_term((2_000 + index) as i64),
                        heap_term((3_000 + index) as i64),
                    )
                })
                .collect();
            task.interp.pending_apply_fun.push(PendingApplyFun {
                continuation: ApplyFunContinuation::MapsUpdateWith3 {
                    pairs: (0..ROOTS)
                        .map(|index| {
                            (
                                heap_term((6_000 + index) as i64),
                                heap_term((7_000 + index) as i64),
                            )
                        })
                        .collect(),
                    key: heap_term(8_000),
                    idx: 0,
                },
                execution: ApplyFunExecution::Bytecode { entry_ip: 0 },
                resume_ip: 0,
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                omit_raise_site_frame: false,
            });
            task.interp.yielding_bif = Some(Box::new(ManyRootYield(
                (0..ROOTS)
                    .map(|index| heap_term((9_000 + index) as i64))
                    .collect(),
            )));
        });
        {
            let pid = harness.pid.clone();
            harness
                .kernel
                .with_resident_mut(&pid, |process| {
                    for index in 0..ROOTS {
                        process.inbox.push_message(
                            heap_term((10_000 + index) as i64),
                            MsgToken::Token(Box::new(SeqTraceToken {
                                label: heap_term((11_000 + index) as i64),
                                ..SeqTraceToken::default()
                            })),
                        );
                    }
                    let rare = process.rare_mut();
                    rare.deferred_message_builders.insert(
                        1,
                        Box::new(ManyRootBuilder(
                            (0..ROOTS)
                                .map(|index| heap_term((12_000 + index) as i64))
                                .collect(),
                        )),
                    );
                    for (index, key) in io_keys.into_iter().enumerate() {
                        rare.io_opts.insert(key, heap_term((15_000 + index) as i64));
                    }
                })
                .expect("resident process");
        }

        let plan = harness.running_prediction(X_ROOTS, ROOTS);
        let capacity = plan.capacity();
        assert!(capacity > ROOTS * 10, "fixture must be root dense");
        let rootset_len =
            harness.with_running_inventory::<false, _>(X_ROOTS, ROOTS, plan, |_, inventory| {
                inventory.rootset_mut().len()
            });

        assert_eq!(rootset_len, capacity);
    }

    #[cfg(feature = "unsafe-arena")]
    #[test]
    fn mailbox_capacity_hint_covers_roots_without_reserving_off_heap_entries() {
        const ON_HEAP: usize = 512;
        const OFF_HEAP: usize = 512;

        let mut harness = Harness::new();
        let pid = harness.pid.clone();
        harness
            .kernel
            .with_resident_mut(&pid, |process| {
                for value in 0..ON_HEAP {
                    process
                        .inbox
                        .push_message(Term::int(value as i64), MsgToken::Undefined);
                }
                for value in 0..OFF_HEAP {
                    process.inbox.push_message_with_residency(
                        Term::int(value as i64),
                        MsgToken::Undefined,
                        true,
                    );
                }
                assert_eq!(process.inbox.message_len(), ON_HEAP + OFF_HEAP);
                assert_eq!(process.inbox.gc_root_capacity_hint(), ON_HEAP);
            })
            .expect("resident process");

        let plan = harness.running_prediction_with_admission::<true>(0, 0);
        let capacity = plan.capacity();
        let root_count = harness.with_running_inventory::<true, _>(0, 0, plan, |_, inventory| {
            let root_count = inventory.report().counts().total();
            assert_eq!(inventory.rootset_mut().len(), root_count);
            root_count
        });
        assert!(
            root_count == capacity,
            "the exact O(1) plan must fill the root vector without growth"
        );
        assert!(
            capacity < ON_HEAP + OFF_HEAP,
            "off-heap messages must not inflate the root-vector reservation"
        );
    }

    #[test]
    fn safe_prediction_refreshes_after_intervening_inbox_mutation() {
        let mut harness = Harness::new();
        let before = harness.running_prediction(0, 0);
        let pid = harness.pid.clone();
        harness
            .kernel
            .with_resident_mut(&pid, |process| {
                process
                    .inbox
                    .push_message(heap_term(46), MsgToken::Undefined);
            })
            .expect("resident process");
        let refreshed = harness.running_prediction(0, 0);
        let collected = harness.running_report_with_admission::<false>(0, 0);

        assert_ne!(
            before, refreshed,
            "an intervening trace-style inbox delivery changes the root inventory"
        );
        assert_eq!(refreshed.capacity(), collected.counts().total());
    }

    #[test]
    fn hibernate0_preserves_x0_full_y_and_shared_process_roots() {
        let mut harness = Harness::new();
        harness.with_task_mut(|task| {
            task.interp.x_regs[0] = Term::atom(erly_symbols::Atom::known("ok"));
            task.interp.x_regs[1] = heap_term(21);
            task.interp.y_stack = vec![heap_term(22), Term::int(23)];
        });
        let continuation = HibernateContinuation::ResumeCaller { resume_ip: 1 };
        let safe_report = harness.hibernate_report_with_admission::<false>(continuation);
        let arena_report = harness.hibernate_report_with_admission::<true>(continuation);
        assert_eq!(safe_report.counts().total(), 4);
        assert_eq!(arena_report.counts().total(), 2);
        let report = harness.hibernate_report(continuation);
        let counts = report.counts();
        assert_eq!(report.lifecycle(), RootLifecycle::Hibernate0);
        assert_eq!(report.x_extent(), 1);
        assert_eq!(report.y_extent(), 2);
        assert_eq!(
            counts.get(RootCategory::XRegister),
            expected_filtered_extent(1, 0)
        );
        assert_eq!(
            counts.get(RootCategory::YStack),
            expected_filtered_extent(2, 1)
        );
        assert_eq!(counts.get(RootCategory::CaughtStacktrace), 1);
        for category in [
            RootCategory::CaughtCatchValue,
            RootCategory::Exception,
            RootCategory::YieldingBif,
        ] {
            assert_eq!(counts.get(category), 0, "{category:?}");
        }
        for category in [
            RootCategory::NativeFiberResume,
            RootCategory::OpaqueNativeExecutionOwner,
        ] {
            assert!(counts.has_zero_contract(category), "{category:?}");
        }
    }

    #[cfg(feature = "unsafe-arena")]
    #[test]
    #[allow(unsafe_code)]
    fn hibernate0_rewrites_caller_stack_and_pending_apply_roots() {
        let mut harness = Harness::new();
        let pid = harness.pid.clone();
        let arena = harness
            .kernel
            .with_resident_mut(&pid, |process| {
                // SAFETY: the guard and every arena term remain owned by this
                // harness until after the hibernate collection and assertions.
                unsafe { process.heap.install_arena() }
            })
            .expect("resident process");
        harness.with_task_mut(|task| {
            // H0's lifecycle contract requires the literal atom `ok` in X0;
            // that immediate cannot relocate. Mutable X-prefix relocation is
            // exercised by running and H3, while H0 exercises its full caller
            // stack and pending higher-order continuation below.
            task.interp.x_regs[0] = Term::atom(erly_symbols::Atom::known("ok"));
            task.interp.y_stack = vec![heap_term(82), heap_term(83)];
            task.interp.pdict.push((heap_term(84), heap_term(85)));
            task.interp.caught_stacktrace = heap_term(86);
            task.interp.install_pending_apply_fun_root_fixture(
                Arc::clone(&task.module),
                PendingApplyFun {
                    continuation: ApplyFunContinuation::MapsUpdateWith3 {
                        pairs: vec![(heap_term(87), heap_term(88))],
                        key: heap_term(89),
                        idx: 0,
                    },
                    execution: ApplyFunExecution::Bytecode { entry_ip: 0 },
                    resume_ip: 1,
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    omit_raise_site_frame: false,
                },
            );
        });
        let continuation = HibernateContinuation::ResumeCaller { resume_ip: 1 };
        let root_plan = harness
            .kernel
            .with_resident(&pid, |process| {
                harness.with_task(|task| {
                    RootCountPlan::hibernate_with_admission::<true>(
                        process,
                        &task.interp,
                        continuation,
                    )
                })
            })
            .expect("resident process");
        harness
            .kernel
            .drive_next_beam(|scope| {
                let (task, mut resident) = scope.into_parts();
                resident
                    .with_hibernate_root_inventory(
                        task,
                        continuation,
                        root_plan,
                        |heap, inventory| heap.hibernate_roots(inventory.rootset_mut(), None),
                    )
                    .expect("count contract matches enumeration")
            })
            .expect("root fixture Store stays coherent")
            .expect("root fixture is runnable");

        harness.with_task_mut(|task| {
            assert!(matches!(
                task.interp.x_regs[0].view(),
                dreamvm_term::ReprView::Atom(_)
            ));
            assert_singleton(&task.interp.y_stack[0], 82);
            assert_singleton(&task.interp.y_stack[1], 83);
            assert_singleton(&task.interp.pdict[0].0, 84);
            assert_singleton(&task.interp.pdict[0].1, 85);
            assert_singleton(&task.interp.caught_stacktrace, 86);
            let mut apply_index = 0usize;
            task.interp.pending_apply_fun[0].visit_term_roots_mut(|slot| {
                let expected = [87, 88, 89][apply_index];
                apply_index += 1;
                assert_singleton(slot, expected);
            });
            assert_eq!(apply_index, 3);
        });
        drop(arena);
    }

    #[test]
    fn hibernate3_preserves_only_the_replacement_mfa_x_prefix() {
        let mut harness = Harness::new();
        harness.with_task_mut(|task| {
            task.interp.x_regs[0] = heap_term(31);
            task.interp.x_regs[1] = Term::int(32);
            task.interp.x_regs[2] = heap_term(33);
            task.interp.y_stack.clear();
            task.interp.hibernating = true;
        });
        let continuation = HibernateContinuation::ResumeMfa {
            resume_ip: 1,
            arity: 2,
        };
        let safe_report = harness.hibernate_report_with_admission::<false>(continuation);
        let arena_report = harness.hibernate_report_with_admission::<true>(continuation);
        assert_eq!(safe_report.counts().total(), 3);
        assert_eq!(arena_report.counts().total(), 2);
        let report = harness.hibernate_report(continuation);
        let counts = report.counts();
        assert_eq!(report.lifecycle(), RootLifecycle::Hibernate3);
        assert_eq!(report.x_extent(), 2);
        assert_eq!(report.y_extent(), 0);
        assert_eq!(
            counts.get(RootCategory::XRegister),
            expected_filtered_extent(2, 1)
        );
        assert_eq!(counts.get(RootCategory::YStack), 0);
        assert_eq!(counts.get(RootCategory::CaughtStacktrace), 1);
        assert_eq!(counts.get(RootCategory::CaughtCatchValue), 0);
        assert_eq!(counts.get(RootCategory::PendingApply), 0);
        for category in [
            RootCategory::NativeFiberResume,
            RootCategory::OpaqueNativeExecutionOwner,
        ] {
            assert!(counts.has_zero_contract(category), "{category:?}");
        }
    }

    #[test]
    fn one_beam_lease_mints_sequential_running_and_hibernate_store_proofs() {
        let mut harness = Harness::new();
        let continuation = HibernateContinuation::ResumeMfa {
            resume_ip: 1,
            arity: 0,
        };
        harness.with_task_mut(|task| task.interp.hibernating = true);
        let running_plan = harness.running_prediction(0, 0);
        let hibernate_plan = harness
            .kernel
            .with_resident(&harness.pid, |process| {
                harness
                    .kernel
                    .with_beam_task(&harness.pid, |task| {
                        RootCountPlan::hibernate(process, &task.interp, continuation)
                    })
                    .expect("resident task")
            })
            .expect("resident process");

        let (running, hibernate) = harness
            .kernel
            .drive_next_beam(|scope| {
                let (task, mut resident) = scope.into_parts();
                let running = resident
                    .with_running_root_inventory(task, 0, 0, running_plan, |_, inventory| {
                        inventory.report()
                    })
                    .expect("running inventory has exact Store authority");
                let hibernate = resident
                    .with_hibernate_root_inventory(
                        task,
                        continuation,
                        hibernate_plan,
                        |_, inventory| inventory.report(),
                    )
                    .expect("hibernate inventory remints exact Store authority");
                (running, hibernate)
            })
            .expect("root fixture Store stays coherent")
            .expect("root fixture is runnable")
            .value;

        assert_eq!(running.lifecycle(), RootLifecycle::Running);
        assert_eq!(hibernate.lifecycle(), RootLifecycle::Hibernate3);
        assert_eq!(running.seal().enumerations(), 1);
        assert_eq!(hibernate.seal().enumerations(), 1);
    }

    #[cfg(feature = "unsafe-arena")]
    #[test]
    #[allow(unsafe_code)]
    fn hibernate3_rewrites_the_replacement_mfa_prefix() {
        let mut harness = Harness::new();
        let pid = harness.pid.clone();
        let arena = harness
            .kernel
            .with_resident_mut(&pid, |process| {
                // SAFETY: the guard and every arena term remain owned by this
                // harness until after the hibernate collection and assertions.
                unsafe { process.heap.install_arena() }
            })
            .expect("resident process");
        harness.with_task_mut(|task| {
            task.interp.x_regs[0] = heap_term(91);
            task.interp.x_regs[1] = heap_term(92);
            task.interp.x_regs[2] = Term::int(93);
            task.interp.pdict.push((heap_term(94), heap_term(95)));
            task.interp.caught_stacktrace = heap_term(96);
            task.interp.y_stack.clear();
            task.interp.hibernating = true;
        });
        let continuation = HibernateContinuation::ResumeMfa {
            resume_ip: 1,
            arity: 2,
        };
        let root_plan = harness
            .kernel
            .with_resident(&pid, |process| {
                harness.with_task(|task| {
                    RootCountPlan::hibernate_with_admission::<true>(
                        process,
                        &task.interp,
                        continuation,
                    )
                })
            })
            .expect("resident process");
        harness
            .kernel
            .drive_next_beam(|scope| {
                let (task, mut resident) = scope.into_parts();
                resident
                    .with_hibernate_root_inventory(
                        task,
                        continuation,
                        root_plan,
                        |heap, inventory| heap.hibernate_roots(inventory.rootset_mut(), None),
                    )
                    .expect("count contract matches enumeration")
            })
            .expect("root fixture Store stays coherent")
            .expect("root fixture is runnable");

        harness.with_task(|task| {
            assert_singleton(&task.interp.x_regs[0], 91);
            assert_singleton(&task.interp.x_regs[1], 92);
            assert_eq!(task.interp.x_regs[2].as_int(), Some(93));
            assert_singleton(&task.interp.pdict[0].0, 94);
            assert_singleton(&task.interp.pdict[0].1, 95);
            assert_singleton(&task.interp.caught_stacktrace, 96);
        });
        drop(arena);
    }
}

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
mod selected_tests {
    use dreamvm_gc::{ProcessHeap, ProcessRegionCollectionFailure};
    use dreamvm_term::{
        AtomIndex, ExternalKind, PreparedTermBuildPlan, RegionRootValidationRejection,
        RegionSetCollectionKind, VmIdentityDomain, VmIdentityRuntimeOwner, execution_word_proof,
    };

    use super::*;

    fn admitted_rootset<'roots>(
        admission: &mut ProcessRegionRootAdmission<'_>,
        category: RootCategory,
        slots: impl IntoIterator<Item = &'roots mut RootWord>,
    ) -> Result<Rootset<'roots>, RootInventoryAdmissionError> {
        let mut slots: Vec<_> = slots.into_iter().collect();
        let mut plan = RootCountPlan::new(RootLifecycle::Running, 0, 0);
        plan.counts.set_slot_count(category, slots.len());
        let mut seal = RootCategorySeal::new(plan);
        let error = {
            let mut sink = ExecutionWordAdmissionSink {
                seal: &mut seal,
                admission,
                ordinals: [0; RootCategory::COUNT],
                error: None,
            };
            for slot in slots.drain(..) {
                sink.root(category, slot);
            }
            sink.error
        };
        if let Some(error) = error {
            return Err(error);
        }
        let verified = seal.finish(
            RootLifecycle::Running,
            0,
            0,
            RootZeroCategorySet::current_contract(),
        )?;
        Ok(CollectorRootsetAdapter::from_verified(verified)
            .0
            .into_rootset())
    }

    #[test]
    fn selected_sink_admits_every_slot_before_category_sealing() {
        let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
        let proof = execution_word_proof();
        let mut first = proof.small(11).unwrap();
        let mut second = proof.small(12).unwrap();

        heap.collect_with_region_root_inventory(
            &lease,
            RegionSetCollectionKind::Full,
            |admission| {
                let roots = admitted_rootset(
                    admission,
                    RootCategory::ResidentOperand,
                    [&mut first, &mut second],
                )?;
                assert_eq!(roots.iter().copied().collect::<Vec<_>>(), [first, second]);
                Ok::<_, RootInventoryAdmissionError>((roots, ProcessRegionPostCollection::none()))
            },
        )
        .unwrap();
    }

    #[test]
    fn selected_sink_reports_the_exact_foreign_locus() {
        let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
        let mut foreign = execution_word_proof()
            .external(ExternalKind::Boxed, 1, 0)
            .unwrap();

        let rejection = heap
            .collect_with_region_root_inventory(
                &lease,
                RegionSetCollectionKind::Full,
                |admission| {
                    admitted_rootset(admission, RootCategory::ResidentOperand, [&mut foreign])
                        .map(|roots| (roots, ProcessRegionPostCollection::none()))
                },
            )
            .unwrap_err();

        assert_eq!(
            rejection,
            ProcessRegionCollectionFailure::Inventory(RootInventoryAdmissionError::Region {
                category: RootCategory::ResidentOperand,
                ordinal: 0,
                rejection: RegionRootValidationRejection::ExternalSlotMissing,
            })
        );
    }

    #[test]
    fn selected_x_prefix_map_uses_only_exact_x_register_ordinals() {
        let mut plan = RootCountPlan::new(RootLifecycle::Running, 4, 2);
        plan.counts.set_slot_count(RootCategory::XRegister, 4);
        plan.counts.set_slot_count(RootCategory::YStack, 2);
        let root_map = plan.x_register_prefix_term_build_root_map(3).unwrap();
        let prepared = PreparedTermBuildPlan::build(3, |builder, roots| {
            let first = builder.existing(roots.get(0).unwrap())?;
            let second = builder.existing(roots.get(1).unwrap())?;
            let third = builder.existing(roots.get(2).unwrap())?;
            let tuple = builder.tuple(&[first, second, third])?;
            builder.select_result(tuple)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            root_map,
        );
        assert!(prepared.is_ok());
        assert!(matches!(
            plan.x_register_prefix_term_build_root_map(5),
            Err(XRegisterTermBuildRootMapRejection::PrefixOutOfRange {
                requested: 5,
                available: 4,
            })
        ));
    }

    #[test]
    fn selected_exception_map_uses_the_complete_exact_category() {
        let mut plan = RootCountPlan::new(RootLifecycle::Running, 2, 1);
        plan.counts.set_slot_count(RootCategory::XRegister, 2);
        plan.counts.set_slot_count(RootCategory::YStack, 1);
        plan.counts
            .set_slot_count(RootCategory::ProcessDictionaryKey, 1);
        plan.counts
            .set_slot_count(RootCategory::ProcessDictionaryValue, 1);
        plan.counts
            .set_slot_count(RootCategory::CaughtStacktrace, 1);
        plan.counts.set_slot_count(RootCategory::Exception, 3);
        plan.counts
            .set_slot_count(RootCategory::PendingApply, 2);

        assert_eq!(
            plan.exception_term_build_root_ordinals().unwrap().as_ref(),
            [6, 7, 8]
        );
        let root_map = plan.exception_term_build_root_map().unwrap();
        let prepared = PreparedTermBuildPlan::build(3, |builder, roots| {
            let first = builder.existing(roots.get(0).unwrap())?;
            let second = builder.existing(roots.get(1).unwrap())?;
            let third = builder.existing(roots.get(2).unwrap())?;
            let tuple = builder.tuple(&[first, second, third])?;
            builder.select_result(tuple)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            root_map,
        );
        assert!(prepared.is_ok());

        plan.counts.set_slot_count(RootCategory::Exception, 0);
        assert!(
            plan.exception_term_build_root_ordinals()
                .unwrap()
                .is_empty()
        );
        let empty_map = plan.exception_term_build_root_map().unwrap();
        let empty = PreparedTermBuildPlan::build(0, |builder, _roots| {
            let result = builder.small(0)?;
            builder.select_result(result)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            empty_map,
        );
        assert!(empty.is_ok());
    }

    #[test]
    fn selected_yielding_map_translates_local_ordinals_exactly() {
        let mut plan = RootCountPlan::new(RootLifecycle::Running, 2, 1);
        plan.counts.set_slot_count(RootCategory::XRegister, 2);
        plan.counts.set_slot_count(RootCategory::YStack, 1);
        plan.counts.set_slot_count(RootCategory::Exception, 3);
        plan.counts.set_slot_count(RootCategory::PendingApply, 1);
        plan.counts.set_slot_count(RootCategory::YieldingBif, 3);
        plan.counts.set_slot_count(RootCategory::ResidentOperand, 2);

        assert_eq!(plan.yielding_bif_complete_ordinal(0).unwrap(), 7);
        assert_eq!(plan.yielding_bif_complete_ordinal(2).unwrap(), 9);
        assert_eq!(
            plan.yielding_bif_complete_ordinal(3),
            Err(YieldingBifRootMapRejection::OrdinalOutOfRange {
                ordinal: 3,
                available: 3,
            })
        );

        let root_map = plan
            .yielding_bif_term_build_root_map(vec![2, 0].into_boxed_slice())
            .unwrap();
        let prepared = PreparedTermBuildPlan::build(2, |builder, roots| {
            let last = builder.existing(roots.get(0).unwrap())?;
            let first = builder.existing(roots.get(1).unwrap())?;
            let tuple = builder.tuple(&[last, first])?;
            builder.select_result(tuple)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            root_map,
        );
        assert!(prepared.is_ok());
        assert!(matches!(
            plan.yielding_bif_term_build_root_map(vec![3].into_boxed_slice()),
            Err(YieldingBifRootMapRejection::OrdinalOutOfRange {
                ordinal: 3,
                available: 3,
            })
        ));
    }

    #[test]
    fn selected_terminal_map_carries_no_private_process_root() {
        let mut plan = RootCountPlan::new(RootLifecycle::Running, 3, 2);
        plan.counts.set_slot_count(RootCategory::XRegister, 3);
        plan.counts.set_slot_count(RootCategory::YStack, 2);
        plan.counts.set_slot_count(RootCategory::Exception, 4);
        plan.counts.set_slot_count(RootCategory::ResidentOperand, 1);

        let root_map = plan.terminal_term_build_root_map().unwrap();
        let prepared = PreparedTermBuildPlan::build(0, |builder, roots| {
            assert_eq!(roots.len(), 0);
            let result = builder.small(0)?;
            builder.select_result(result)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            root_map,
        );

        assert!(prepared.is_ok());
    }
}
