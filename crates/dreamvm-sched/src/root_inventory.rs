//! The scheduler's single process-GC root schema.
//!
//! Running, hibernate/0, hibernate/3, and taskless collection select typed
//! lifecycle scopes and then walk this one schema. An immutable plan declares
//! exact category dispositions before one mutable enumeration fills a
//! placement seal. Every `ExecutionWord` is admitted through the process
//! RegionSet before verified slots reach [`dreamvm_gc::Rootset`]. The poison
//! diagnostic reuses the provider schema.
//! No caller maintains a parallel field list.

use allocator_api2::vec::Vec as AllocatorVec;
use dreamvm_alloc::{OriginAllocator, capture_allocator};
use dreamvm_gc::Rootset;

use dreamvm_gc::{ProcessRegionPostCollection, ProcessRegionRootAdmission};
use dreamvm_interp::{
    HibernateContinuation, InterpreterExecutionRootCounts, InterpreterExecutionRootLifecycle,
    InterpreterExecutionRootRole, InterpreterRootAuthorities, Process as InterpreterProcess,
    PublicCallRootAuthority,
};

use dreamvm_process::{
    OutboundDistributionRootAuthority, Process, ProcessStateDetachedRootAuthority,
};

use dreamvm_process::{ProcessExecutionRootKind, ProcessSelectedExecutionRootCensus};

use dreamvm_term::ExecutionWord as RootWord;

use dreamvm_term::{
    PreparedMapUpdateCandidateSemanticWorkspace, RegionRootValidationRejection,
    RegionSetLiteralAreaFragmentSpan, RegionSetLiteralAreaGcNeedRootSource,
    RegionSetLiteralAreaGcNeedRootSpan, RegionSetTermBuildRejection, TermBuildRootMap,
    TermBuildRootMapRejection,
};
use dreamvm_timer::TimerRootAuthority;

use crate::process_kernel::{
    BeamResidentRootAuthorities, TaskNativeOwnerAuthority, TasklessNativeOwnerAuthority,
    TasklessResidentRootAuthorities,
};

use crate::process_kernel::{RustHostNativeOwnerAuthority, RustHostResidentRootAuthorities};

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


        }
    };
    (@one $category:ident) => {
        1usize
    };
}

define_root_categories! {
    XRegister => (MutableSlots, "x_register"),
    YStack => (MutableSlots, "y_stack"),
    NativeIntegerX => (MutableSlots, "native_integer_x"),
    NativeIntegerY => (MutableSlots, "native_integer_y"),
    NativeIntegerParent => (MutableSlots, "native_integer_parent"),
    ProcessDictionaryBucket => (MutableSlots, "process_dictionary_bucket"),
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
    ResidentMatchSpecTestSource => (MutableSlots, "resident_match_spec_test_source"),
    ResidentLexicalSemantic => (MutableSlots, "resident_lexical_semantic"),
    ResidentNifInit => (MutableSlots, "resident_nif_init"),
    ResidentEts => (MutableSlots, "resident_ets"),
    ResidentPortSource => (MutableSlots, "resident_port_source"),
    ResidentCompletedReturn => (MutableSlots, "resident_completed_return"),
    ResidentWritableConstruction => (MutableSlots, "resident_writable_construction"),
    ResidentPutRecord => (MutableSlots, "resident_put_record"),
    ResidentModuleInfo => (MutableSlots, "resident_module_info"),
    ResidentStatelessBif => (MutableSlots, "resident_stateless_bif"),
    ResidentIntrospectSource => (MutableSlots, "resident_introspect_source"),
    ResidentProcessSendDetach => (MutableSlots, "resident_process_send_detach"),
    ResidentNativeMailboxDetach => (MutableSlots, "resident_native_mailbox_detach"),
    ResidentMailboxAwaitMessage => (MutableSlots, "resident_mailbox_await_message"),
    SelectedSendTrace => (MutableSlots, "selected_send_trace"),
    SelectedReceiveTrace => (MutableSlots, "selected_receive_trace"),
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
}

/// Exact category-major subrange in one verified mutable-slot seal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct RootCategoryRange {
    start: usize,
    len: usize,
}

/// Verified category-major ranges for one root enumeration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RootCategoryRanges {
    ranges: [RootCategoryRange; RootCategory::COUNT],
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

/// Category and examined-extent report from one root traversal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RootReport {
    lifecycle: RootLifecycle,
    counts: RootCategoryCounts,
    x_extent: usize,
    y_extent: usize,
    seal: RootSealObservation,
}

#[cfg(feature = "test-observability")]
impl RootReport {
    pub(crate) fn record_committed_running_collection(
        self,
        counters: &mut crate::gc_root_observation::RunningProcessGcRootCounters,
    ) {
        assert_eq!(self.lifecycle, RootLifecycle::Running);
        let x = self.counts.get(RootCategory::XRegister);
        let y = self.counts.get(RootCategory::YStack);
        counters.record_collection(
            crate::gc_root_observation::RunningProcessGcRootObservation {
                x_register_slots: x,
                y_stack_slots: y,
                other_slots: self.counts.total() - x - y,
                x_register_extent: self.x_extent,
                y_stack_extent: self.y_extent,
                category_seal_enumerations: self.seal.enumerations,
                category_seal_slots: self.seal.placed_slots,
                retained_zero_categories: self.seal.retained_zero_categories,
                inbox_front_slots: self.seal.inbox_front_slots,
                inbox_back_slots: self.seal.inbox_back_slots,
            },
        );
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
/// verified. The process inventory instantiates this seal with `ExecutionWord`.
struct RootCategorySeal<'roots, Word> {
    plan: RootCountPlan,
    slots: AllocatorVec<Option<&'roots mut Word>, OriginAllocator>,
    starts: [usize; RootCategory::COUNT],
    observed: [usize; RootCategory::COUNT],
    inbox_start: usize,
    inbox_end: usize,
    error: Option<RootInventoryError>,
}

struct VerifiedRootCategorySeal<'roots, Word> {
    slots: AllocatorVec<Option<&'roots mut Word>, OriginAllocator>,
    ranges: RootCategoryRanges,
    report: RootReport,
}

/// Adapter from the verified semantic seal to the collector rootset.
///
/// The collector consumes the verified execution-word category seal. No
/// scheduler caller can bypass category verification by constructing a rootset
/// directly.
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
        let roots = match Rootset::from_complete_allocator_slots(slots) {
            Some(roots) => roots,
            None => unreachable!("a verified category seal cannot contain an empty slot"),
        };
        (Self { roots }, ranges, report)
    }

    fn into_rootset(self) -> Rootset<'roots> {
        self.roots
    }
}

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

    RustHost(RustHostResidentStoreRootAuthority<'scope>),
}

impl StoreZeroRoots<'_> {
    fn retain(&self) {
        match self {
            Self::Beam(authority) => authority.retain(),
            Self::Taskless(authority) => authority.retain(),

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
    update_generation: u64,

    roots_len: usize,

    semantic_roots_len: usize,

    pending_point_roots_len: usize,

    workspace: &'roots mut PreparedMapUpdateCandidateSemanticWorkspace,
}

struct MapQueryPostCollectionAuthority<'roots> {
    update_generation: u64,

    roots_len: usize,

    semantic_roots_len: usize,

    workspace: &'roots mut PreparedMapUpdateCandidateSemanticWorkspace,
}

struct LexicalSemanticPostCollectionAuthority<'roots> {
    update_generation: u64,

    roots_len: usize,

    semantic_roots_len: usize,

    workspace: &'roots mut PreparedMapUpdateCandidateSemanticWorkspace,
}

type YieldingMapSnapshotPostCollectionAuthority<'roots> =
    dreamvm_gc::ProcessRegionYieldingMapSnapshotPostCollection<'roots>;

type YieldingSemanticPairPostCollectionAuthority<'roots> =
    dreamvm_gc::ProcessRegionYieldingSemanticPairPostCollection<'roots>;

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

struct ProcessZeroRoots<'roots> {
    complete: ProcessSelectedExecutionRootCensus<'roots>,
    send_pair: Option<YieldingSemanticPairPostCollectionAuthority<'roots>>,
    receive_pair: Option<YieldingSemanticPairPostCollectionAuthority<'roots>>,
}

type LiteralAreaFragmentRoot<'roots> = dreamvm_gc::ProcessRegionQueuedFragment<'roots>;

struct LiteralAreaFragmentRoots<'roots> {
    mbuf: AllocatorVec<LiteralAreaFragmentRoot<'roots>, OriginAllocator>,
    on_heap_count: usize,
}

impl<'roots> LiteralAreaFragmentRoots<'roots> {
    fn new(mbuf_count: usize) -> Result<Self, RootInventoryAdmissionError> {
        let mut mbuf = AllocatorVec::new_in(capture_allocator());
        mbuf.try_reserve_exact(mbuf_count)
            .map_err(|_| RootInventoryAdmissionError::Allocation)?;
        Ok(Self {
            mbuf,
            on_heap_count: 0,
        })
    }

    fn retain(&mut self, root: LiteralAreaFragmentRoot<'roots>) {
        self.on_heap_count += usize::from(
            root.kind == dreamvm_gc::ProcessRegionQueuedFragmentKind::Message && !root.off_heap,
        );
        assert!(
            self.mbuf.len() < self.mbuf.capacity(),
            "fragment seats are preadmitted"
        );
        self.mbuf.push(root);
    }

    fn finish(&mut self) {
        self.mbuf.sort_unstable_by_key(|root| {
            (
                root.kind != dreamvm_gc::ProcessRegionQueuedFragmentKind::Message || root.off_heap,
                root.kind as u8,
                root.message_ordinal,
                root.payload_root_ordinal,
            )
        });
    }
}

enum ExecutionZeroRoots<'roots> {
    Interpreter(InterpreterZeroRoots<'roots>),
    Taskless(TasklessNativeOwnerAuthority<'roots>),

    RustHost(RustHostNativeOwnerAuthority<'roots>),
}

/// Typed zero-root proofs retained for the complete collector borrow.
///
/// These values are deliberately not acknowledged and discarded during
/// enumeration. Their owner borrows remain live beside the mutable slots until
/// the inventory and collector view are dropped.
pub(crate) struct RetainedZeroRoots<'roots> {
    process: ProcessZeroRoots<'roots>,
    execution: ExecutionZeroRoots<'roots>,
    table: TableZeroRoots<'roots>,

    map_update_post_collection: Option<MapUpdatePostCollectionAuthority<'roots>>,

    map_query_post_collection: Option<MapQueryPostCollectionAuthority<'roots>>,

    lexical_semantic_post_collection: Option<LexicalSemanticPostCollectionAuthority<'roots>>,

    yielding_map_snapshot_post_collection: Vec<YieldingMapSnapshotPostCollectionAuthority<'roots>>,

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
    pub(crate) fn try_reserve_next_inbox_fragment_slot(&mut self) -> Result<(), ()> {
        self.process.complete.try_reserve_matched_fragment_slot()
    }

    pub(crate) fn try_reserve_literal_release_fragment_slot(&mut self) -> Result<(), ()> {
        self.process
            .complete
            .try_reserve_literal_release_matched_fragment_slot()
    }

    fn categories(&self) -> RootZeroCategorySet {
        let mut categories = RootZeroCategorySet::empty();

        {
            let ProcessZeroRoots { complete, .. } = &self.process;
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
        parked: Option<&'roots mut crate::Task>,
        x_extent: usize,
        y_extent: usize,
        zero: InterpreterZeroRoots<'roots>,
    },
    Hibernate0 {
        interp: &'roots mut InterpreterProcess,
        parked: Option<&'roots mut crate::Task>,
        continuation: HibernateContinuation,
        zero: InterpreterZeroRoots<'roots>,
    },
    Hibernate3 {
        interp: &'roots mut InterpreterProcess,
        parked: Option<&'roots mut crate::Task>,
        continuation: HibernateContinuation,
        arity: usize,
        zero: InterpreterZeroRoots<'roots>,
    },
    Taskless {
        native_owner: TasklessNativeOwnerAuthority<'roots>,
    },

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
    fn try_reserve_next_inbox_fragment_slot(&mut self) -> Result<(), ()> {
        self.process.process.try_reserve_next_inbox_fragment_slot()
    }

    pub(crate) fn split_running(
        process: &'roots mut Process,
        task: &'roots mut TaskGcRootParts<'_>,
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
        let parked = task.parked_task.take();
        let interp = &mut *task.interp;
        Self {
            process: split_process(process),
            execution: ExecutionRoots::Running {
                interp,
                parked,
                x_extent,
                y_extent,
                zero,
            },
            table: table.into(),
        }
    }

    pub(crate) fn split_hibernate(
        process: &'roots mut Process,
        task: &'roots mut TaskGcRootParts<'_>,
        native_owner: TaskNativeOwnerAuthority<'roots>,
        continuation: HibernateContinuation,
        table: BeamResidentRootAuthorities<'roots>,
    ) -> Self {
        let zero = InterpreterZeroRoots::new(
            task.interp.gc_root_authorities(),
            &task.detached,
            native_owner,
        );
        let parked = task.parked_task.take();
        let interp = &mut *task.interp;
        let execution = match continuation {
            HibernateContinuation::ResumeCaller { .. } => ExecutionRoots::Hibernate0 {
                interp,
                parked,
                continuation,
                zero,
            },
            HibernateContinuation::ResumeMfa { arity, .. } => ExecutionRoots::Hibernate3 {
                interp,
                parked,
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

            ExecutionRoots::RustHost { .. } => (RootLifecycle::RustHost, 0, 0),
        }
    }

    fn argument_register_prefix(&self) -> Option<usize> {
        match &self.execution {
            ExecutionRoots::Running { interp, .. } => interp.saved_otp_argument_register_count(),
            ExecutionRoots::Hibernate0 { continuation, .. }
            | ExecutionRoots::Hibernate3 { continuation, .. } => Some(continuation.live_x()),
            ExecutionRoots::Taskless { .. } | ExecutionRoots::RustHost { .. } => Some(0),
        }
    }

    fn additional_argument_register(&self) -> Option<usize> {
        match &self.execution {
            ExecutionRoots::Running { interp, .. } => interp.saved_otp_additional_x_register(),
            ExecutionRoots::Hibernate0 { .. }
            | ExecutionRoots::Hibernate3 { .. }
            | ExecutionRoots::Taskless { .. }
            | ExecutionRoots::RustHost { .. } => None,
        }
    }

    fn otp_stack_scan_words(&self) -> usize {
        match &self.execution {
            ExecutionRoots::Running { interp, .. }
            | ExecutionRoots::Hibernate0 { interp, .. }
            | ExecutionRoots::Hibernate3 { interp, .. } => interp.stack_words,
            ExecutionRoots::Taskless { .. } | ExecutionRoots::RustHost { .. } => 0,
        }
    }
}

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
pub(crate) enum ResidentExceptionTermBuildRootMapRejection {
    RegisterOutOfRange,
    Allocation,
    Map,
}

/// Why one selected map-query result could not become a local build root.
pub(crate) enum MapQueryTermBuildRootMapRejection {
    RootOutOfRange,
    Allocation,
    Map,
}

/// Why the complete exact resident-exception category could not become one
/// local build-root cohort.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ExceptionTermBuildRootMapRejection {
    /// Exact ordinal scratch could not be allocated.
    Allocation,
    /// The term owner rejected the derived complete-inventory ordinals.
    Map(TermBuildRootMapRejection),
}

/// Why fresh-record inputs could not become one exact local-root cohort.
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
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum UpdateRecordTermBuildRootMapRejection {
    /// A logical register lies outside this exact suspended root extent.
    RegisterOutOfRange,
    /// Exact ordinal scratch or coordinate arithmetic was refused.
    Allocation,
    /// The term owner rejected the derived complete-inventory ordinals.
    Map(TermBuildRootMapRejection),
}

/// Failure binding the current ETS holder's fixed cons operands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ResidentEtsTermBuildRootMapRejection {
    /// The admitted current holder cannot supply the selected seats.
    OrdinalOutOfRange,
    /// Exact ordinal scratch or category arithmetic was refused.
    Allocation,
    /// The term owner rejected the complete-inventory projection.
    Map(TermBuildRootMapRejection),
}

/// Why a root-free scheduler terminal build could not be bound to the
/// complete running inventory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TerminalTermBuildRootMapRejection {
    /// The term owner rejected the empty local-root cohort.
    Map(TermBuildRootMapRejection),
}

/// Why one process-owned deferred-message builder could not select its exact
/// local roots from the complete destination inventory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DeferredMessageTermBuildRootMapRejection {
    /// A builder-local root lies outside that builder's retained range.
    OrdinalOutOfRange,
    /// Exact ordinal scratch or category arithmetic was refused.
    Allocation,
    /// The term owner rejected the derived local-root map.
    Map(TermBuildRootMapRejection),
}

/// Failure binding one prepared mailbox candidate to the admitted categories.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MessageTermBuildRootMapRejection {
    OrdinalOutOfRange,
    Allocation,
    Map(TermBuildRootMapRejection),
}

/// Why continuation-local yielding roots could not join the complete
/// category-major inventory.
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
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum WritableConstructionRootOrdinalRejection {
    /// The local ordinal is outside the occupied writable-holder category.
    OrdinalOutOfRange { ordinal: usize, available: usize },
    /// Complete-inventory ordinal arithmetic overflowed.
    Allocation,
}

/// Fail-closed rejection from exact execution-word admission.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RootInventoryAdmissionError {
    /// Complete root scratch could not be reserved before mutable enumeration.
    Allocation,
    /// One root word does not belong to the active process RegionSet.
    Region {
        category: RootCategory,
        ordinal: usize,
        rejection: RegionRootValidationRejection,
    },
    /// Immutable declarations disagree with the sole mutable enumeration.
    Inventory(RootInventoryError),
}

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
        parked: Option<&crate::Task>,
    ) -> Self {
        Self::running_with_admission::<false>(process, interp, x_extent, y_extent, parked)
    }

    fn running_with_admission<const HEAP_BEARING_ONLY: bool>(
        process: &Process,
        interp: &InterpreterProcess,
        x_extent: usize,
        y_extent: usize,
        parked: Option<&crate::Task>,
    ) -> Self {
        let mut plan = Self::new(RootLifecycle::Running, x_extent, y_extent);
        plan.count_execution::<HEAP_BEARING_ONLY>(
            interp,
            ExecutionLifecycle::Running { x_extent, y_extent },
        );
        let mut parked = parked;
        while let Some(task) = parked {
            let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
            plan.count_execution::<HEAP_BEARING_ONLY>(
                &task.interp,
                ExecutionLifecycle::Running { x_extent, y_extent },
            );
            parked = task.parked_apply_task();
        }
        plan.count_process(process);
        plan
    }

    pub(crate) fn hibernate(
        process: &Process,
        interp: &InterpreterProcess,
        continuation: HibernateContinuation,
        parked: Option<&crate::Task>,
    ) -> Self {
        Self::hibernate_with_admission::<false>(process, interp, continuation, parked)
    }

    fn hibernate_with_admission<const HEAP_BEARING_ONLY: bool>(
        process: &Process,
        interp: &InterpreterProcess,
        continuation: HibernateContinuation,
        parked: Option<&crate::Task>,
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
        let mut parked = parked;
        while let Some(task) = parked {
            let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
            plan.count_execution::<HEAP_BEARING_ONLY>(
                &task.interp,
                ExecutionLifecycle::Running { x_extent, y_extent },
            );
            parked = task.parked_apply_task();
        }
        plan.count_process(process);
        plan
    }

    pub(crate) fn taskless(process: &Process) -> Self {
        let mut plan = Self::new(RootLifecycle::Taskless, 0, 0);
        plan.count_process(process);
        plan
    }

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
    /// Logical Y registers are stored from the active frame top
    /// (`active_y_top`, which latent storage may leave below the physical Y
    /// length), while root enumeration visits the backing slice from bottom to
    /// top. Translate that coordinate here, under the immutable complete plan, so
    /// neither a raw word nor a physical stack index leaves the interpreter.
    pub(crate) fn resident_exception_term_build_root_map(
        self,
        selection: &dreamvm_interp::ResidentExceptionRootSelection,
        active_y_top: usize,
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
                    if logical >= active_y_top || active_y_top > self.y_extent {
                        return Err(ResidentExceptionTermBuildRootMapRejection::RegisterOutOfRange);
                    }
                    (RootCategory::YStack, active_y_top - 1 - logical)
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
                    XRegisterTermBuildRootMapRejection::Map(_) => {
                        ResidentExceptionTermBuildRootMapRejection::Map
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
            .map_err(|_| ResidentExceptionTermBuildRootMapRejection::Map);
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
            .map_err(|_| ResidentExceptionTermBuildRootMapRejection::Map);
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
            .map_err(|_| ResidentExceptionTermBuildRootMapRejection::Map);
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
            .map_err(|_| ResidentExceptionTermBuildRootMapRejection::Map);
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
            .map_err(|_| ResidentExceptionTermBuildRootMapRejection::Map);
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
            .map_err(|_| ResidentExceptionTermBuildRootMapRejection::Map)
        } else {
            Err(ResidentExceptionTermBuildRootMapRejection::RegisterOutOfRange)
        }
    }

    /// Map one holder-local selected map-query result into the complete
    /// running inventory.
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
        .map_err(|_| MapQueryTermBuildRootMapRejection::Map)
    }

    /// Translate the captured take value and removed map under the complete
    /// existing map-update inventory.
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
        .map_err(|_| MapQueryTermBuildRootMapRejection::Map)
    }

    /// Derive the local build-root map for the complete exact Exception
    /// category.
    ///
    /// The category remains private and no caller selects, truncates, or
    /// observes its complete-inventory range. This plan derives every ordinal
    /// from the same category-major reservation later verified by
    /// [`RootInventory::collect`].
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

    /// Map the active ETS holder's qualified fixed cons operands. The active
    /// holder precedes parked fold holders in the canonical root visitor.
    pub(crate) fn resident_ets_term_build_root_map(
        self,
        local: [usize; 2],
    ) -> Result<TermBuildRootMap, ResidentEtsTermBuildRootMapRejection> {
        let available = self.counts.get(RootCategory::ResidentEts);
        let start = self
            .category_start(RootCategory::ResidentEts)
            .ok_or(ResidentEtsTermBuildRootMapRejection::Allocation)?;
        let mut ordinals = Vec::new();
        ordinals
            .try_reserve_exact(2)
            .map_err(|_| ResidentEtsTermBuildRootMapRejection::Allocation)?;
        if ordinals.capacity() != 2 {
            return Err(ResidentEtsTermBuildRootMapRejection::Allocation);
        }
        for ordinal in local {
            if ordinal >= available {
                return Err(ResidentEtsTermBuildRootMapRejection::OrdinalOutOfRange);
            }
            ordinals.push(
                start
                    .checked_add(ordinal)
                    .ok_or(ResidentEtsTermBuildRootMapRejection::Allocation)?,
            );
        }
        TermBuildRootMap::from_complete_inventory_ordinals(
            self.capacity(),
            ordinals.into_boxed_slice(),
        )
        .map_err(ResidentEtsTermBuildRootMapRejection::Map)
    }

    /// Bind a scalar-only scheduler terminal build to this complete inventory.
    ///
    /// The build receives no process value as a semantic input. The complete
    /// running inventory is still admitted for the heap transaction, while the
    /// local build-root cohort remains structurally empty.
    pub(crate) fn terminal_term_build_root_map(
        self,
    ) -> Result<TermBuildRootMap, TerminalTermBuildRootMapRejection> {
        TermBuildRootMap::from_complete_inventory_ordinals(self.capacity(), Box::new([]))
            .map_err(TerminalTermBuildRootMapRejection::Map)
    }

    /// Map one retained deferred builder's local roots into the complete
    /// category-major process inventory.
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
                InterpreterExecutionRootRole::NativeIntegerX,
                RootCategory::NativeIntegerX,
            ),
            (
                InterpreterExecutionRootRole::NativeIntegerY,
                RootCategory::NativeIntegerY,
            ),
            (
                InterpreterExecutionRootRole::NativeIntegerParent,
                RootCategory::NativeIntegerParent,
            ),
            (
                InterpreterExecutionRootRole::ProcessDictionaryBucket,
                RootCategory::ProcessDictionaryBucket,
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
                InterpreterExecutionRootRole::ResidentMatchSpecTestSource,
                RootCategory::ResidentMatchSpecTestSource,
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
                InterpreterExecutionRootRole::ResidentPortSource,
                RootCategory::ResidentPortSource,
            ),
            (
                InterpreterExecutionRootRole::ResidentCompletedReturn,
                RootCategory::ResidentCompletedReturn,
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
        {
            let counts = process.execution_root_counts();
            self.inbox_roots = counts
                .get(ProcessExecutionRootKind::InboxMessage)
                .checked_add(counts.get(ProcessExecutionRootKind::InboxSeqTraceLabel))
                .expect("selected inbox root count overflowed");
            for (kind, category) in [
                (
                    ProcessExecutionRootKind::ProcessDictionaryBucket,
                    RootCategory::ProcessDictionaryBucket,
                ),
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
                (
                    ProcessExecutionRootKind::SelectedSendTrace,
                    RootCategory::SelectedSendTrace,
                ),
                (
                    ProcessExecutionRootKind::SelectedReceiveTrace,
                    RootCategory::SelectedReceiveTrace,
                ),
            ] {
                self.counts.record_n(category, counts.get(kind));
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
    fn new(plan: RootCountPlan) -> Result<Self, RootInventoryAdmissionError> {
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

        // Retain the admitting owner through verification and collector release.
        let mut slots = AllocatorVec::new_in(capture_allocator());
        slots
            .try_reserve_exact(capacity)
            .map_err(|_| RootInventoryAdmissionError::Allocation)?;
        slots.resize_with(capacity, || None);
        Ok(Self {
            plan,
            slots,
            starts,
            observed: [0; RootCategory::COUNT],
            inbox_start,
            inbox_end,
            error: None,
        })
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
            .iter()
            .copied()
            .find(|category| !self.plan.counts.classified[category.index()])
        {
            return Err(RootInventoryError {
                segment: RootCountSegment::Unclassified(category),
                declared: 1,
                observed: 0,
            });
        }
        for category in RootCategory::ALL.iter().copied() {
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
        for category in RootCategory::ALL.iter().copied() {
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
        for category in RootCategory::ALL.iter().copied() {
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
                .iter()
                .copied()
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

struct ExecutionWordAdmissionSink<'sink, 'roots, 'scan> {
    seal: &'sink mut RootCategorySeal<'roots, RootWord>,
    admission: &'sink mut ProcessRegionRootAdmission<'scan>,
    ordinals: [usize; RootCategory::COUNT],
    error: Option<RootInventoryAdmissionError>,
}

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

    ranges: RootCategoryRanges,
    argument_register_count: Option<usize>,
    additional_argument_register: Option<usize>,
    stack_semantic_words: usize,
    literal_area_fragment_roots: LiteralAreaFragmentRoots<'roots>,
    retain_off_heap_messages: bool,
    heap_root_placements:
        Option<AllocatorVec<dreamvm_term::RegionSetHeapRootPlacement, OriginAllocator>>,
    literal_message_carriers: Option<
        AllocatorVec<dreamvm_gc::ProcessRegionLiteralMessageCarrier<'roots>, OriginAllocator>,
    >,
    #[cfg(feature = "test-observability")]
    report: RootReport,
}

fn argument_register_span_words(
    registers: RootCategoryRange,
    root_extent: usize,
    prefix: usize,
    additional: Option<usize>,
) -> Option<usize> {
    if registers.start.checked_add(registers.len)? > root_extent
        || prefix > registers.len
        || additional.is_some_and(|register| register < prefix || register >= registers.len)
    {
        return None;
    }
    prefix.checked_add(usize::from(additional.is_some()))
}

fn inspect_argument_register_span(
    roots: &Rootset<'_>,
    registers: RootCategoryRange,
    prefix: usize,
    additional: Option<usize>,
    is_area_reference: &mut dyn FnMut(RootWord) -> bool,
) -> Option<u64> {
    let semantic_words =
        argument_register_span_words(registers, roots.len(), prefix, additional)?;
    let mut needs_collection = false;
    for index in 0..prefix {
        let word = roots.copied_word(registers.start.checked_add(index)?)?;
        if is_area_reference(word) {
            needs_collection = true;
            break;
        }
    }
    if !needs_collection
        && let Some(register) = additional
    {
        let word = roots.copied_word(registers.start.checked_add(register)?)?;
        let _ = is_area_reference(word);
    }
    u64::try_from(semantic_words).ok()
}

impl RegionSetLiteralAreaGcNeedRootSource for RootInventory<'_> {
    fn span_count(&self, span: RegionSetLiteralAreaGcNeedRootSpan) -> Option<usize> {
        match span {
            RegionSetLiteralAreaGcNeedRootSpan::Fvalue
            | RegionSetLiteralAreaGcNeedRootSpan::Stack
            | RegionSetLiteralAreaGcNeedRootSpan::Dictionary => Some(1),
            RegionSetLiteralAreaGcNeedRootSpan::AbandonedHeap => Some(0),
            RegionSetLiteralAreaGcNeedRootSpan::MbufFragment => {
                Some(self.literal_area_fragment_roots.on_heap_count)
            }
            RegionSetLiteralAreaGcNeedRootSpan::MatchedMessageFragment => {
                Some(self._zero_roots.process.complete.matched_fragment_count())
            }
            RegionSetLiteralAreaGcNeedRootSpan::ArgumentRegisters => {
                let registers = self.ranges.ranges[RootCategory::XRegister.index()];
                argument_register_span_words(
                    registers,
                    self.adapter.roots.len(),
                    self.argument_register_count?,
                    self.additional_argument_register,
                )
                .map(|_| 1)
            }
        }
    }

    fn inspect_span(
        &self,
        span: RegionSetLiteralAreaGcNeedRootSpan,
        ordinal: usize,
        is_area_reference: &mut dyn FnMut(RootWord) -> bool,
    ) -> Option<u64> {
        if ordinal != 0 {
            return None;
        }
        let checked_words = |start: usize,
                             root_words: usize,
                             semantic_words: usize,
                             is_area_reference: &mut dyn FnMut(RootWord) -> bool|
         -> Option<u64> {
            for index in start..start.checked_add(root_words)? {
                let word = self.adapter.roots.copied_word(index)?;
                if is_area_reference(word) {
                    break;
                }
            }
            u64::try_from(semantic_words).ok()
        };
        match span {
            RegionSetLiteralAreaGcNeedRootSpan::Fvalue => {
                let exception = self.ranges.ranges[RootCategory::Exception.index()];
                if exception.len != 0 {
                    let value = self.adapter.roots.copied_word(exception.start)?;
                    let _ = is_area_reference(value);
                }
                Some(1)
            }
            RegionSetLiteralAreaGcNeedRootSpan::Stack => {
                let stack = self.ranges.ranges[RootCategory::YStack.index()];
                checked_words(
                    stack.start,
                    stack.len,
                    self.stack_semantic_words,
                    is_area_reference,
                )
            }
            RegionSetLiteralAreaGcNeedRootSpan::AbandonedHeap => Some(0),
            RegionSetLiteralAreaGcNeedRootSpan::Dictionary => {
                let buckets = self.ranges.ranges[RootCategory::ProcessDictionaryBucket.index()];
                checked_words(buckets.start, buckets.len, buckets.len, is_area_reference)
            }
            RegionSetLiteralAreaGcNeedRootSpan::ArgumentRegisters => inspect_argument_register_span(
                &self.adapter.roots,
                self.ranges.ranges[RootCategory::XRegister.index()],
                self.argument_register_count?,
                self.additional_argument_register,
                is_area_reference,
            ),
            RegionSetLiteralAreaGcNeedRootSpan::MbufFragment
            | RegionSetLiteralAreaGcNeedRootSpan::MatchedMessageFragment => None,
        }
    }

    fn fragment_span(
        &self,
        span: RegionSetLiteralAreaGcNeedRootSpan,
        ordinal: usize,
    ) -> Option<(&RegionSetLiteralAreaFragmentSpan, usize)> {
        let root = match span {
            RegionSetLiteralAreaGcNeedRootSpan::MbufFragment => {
                if ordinal >= self.literal_area_fragment_roots.on_heap_count {
                    return None;
                }
                self.literal_area_fragment_roots.mbuf.get(ordinal)?
            }
            RegionSetLiteralAreaGcNeedRootSpan::MatchedMessageFragment => {
                return self
                    ._zero_roots
                    .process
                    .complete
                    .matched_fragment_span(ordinal);
            }
            _ => return None,
        };
        Some((root.source.as_deref()?, root.fragment_words))
    }
}

/// Unadmitted selected running scope retained only until one heap transaction
/// supplies its narrow owner-bound validator.
pub(crate) struct RunningRootInventory<'roots> {
    scope: RootScope<'roots>,
    plan: RootCountPlan,
}

/// Original owning input retired only after the resident and heap restore.
pub(crate) enum DeferredSliceRetirement {
    Message(dreamvm_process::DeferredMessageEntry),
    SystemTaskId(dreamvm_term::OwnedTerm),
}

/// Result of one bounded owner-scoped deferred-message service pass.
pub(crate) enum DeferredMessageSliceOutcome {
    Absent,
    Retry,
    Yielded {
        retirement_incident: bool,
    },
    Installed {
        retirement_incident: bool,
        retired: Option<DeferredSliceRetirement>,
    },
}

/// Result of one bounded process-owned signal-fold message build.
pub(crate) enum ResidentSignalFoldSliceOutcome {
    Absent,
    Retry,
    Installed {
        retirement_incident: bool,
        priority_insert_count_units: u64,
    },
}

/// Unadmitted selected hibernate scope retained until the exact collection
/// supplies its owner-bound root validator.
pub(crate) struct HibernateRootInventory<'roots> {
    scope: RootScope<'roots>,
    plan: RootCountPlan,
}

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

/// Preserve OTP's semantic final-size input for a hibernate collection.
pub(crate) fn hibernate_collection_capacity(
    interp: &InterpreterProcess,
    continuation: dreamvm_interp::HibernateContinuation,
) -> dreamvm_gc::ProcessRegionCollectionCapacity {
    let stopped_stack_words = match continuation {
        dreamvm_interp::HibernateContinuation::ResumeCaller { .. } => interp.stack_words,
        dreamvm_interp::HibernateContinuation::ResumeMfa { .. } => {
            // OTP 29.0.5 hibernate/3 sets `stop = hend - CP_SIZE` before
            // collection. The selected no-frame-pointer build has CP_SIZE=1;
            // its S_RESERVED is already included by STACK_HEAP_RESERVED_WORDS.
            1
        }
    };
    let stack_and_guard_words =
        stopped_stack_words.saturating_add(dreamvm_gc::STACK_HEAP_RESERVED_WORDS);
    dreamvm_gc::ProcessRegionCollectionCapacity::new(
        stack_and_guard_words,
        stack_and_guard_words,
        0,
    )
}

/// Complete selected process inventory retained by one exact Rust host.
pub(crate) struct RustHostRootInventory<'roots> {
    scope: RootScope<'roots>,
    plan: RootCountPlan,
}

/// Result of one Rust-host-owned destination-plan build.
#[allow(
    clippy::large_enum_variant,
    reason = "precommit refusal returns the original owned sources and plan without another fallible allocation"
)]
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
pub(crate) enum RustHostOwnedBuildPrecommitFailure {
    TermDomain,
    Build(dreamvm_term::OwnedTermTermBuildPreparationRejection<dreamvm_atom_table::AtomTableError>),
    Inventory,
    RootScratchAllocation,
    Install(dreamvm_term::RegionSetFragmentInstallFailure),
}

/// Terminal classification of an unpublished host recipe failure.
pub(crate) struct RustHostOwnedBuildPrecommitDisposition {
    pub(crate) hard_atom_cap: bool,
    pub(crate) retirement_incident: bool,
}

impl RustHostOwnedBuildPrecommitFailure {
    /// Consume the lower refusal before restoring the recipe for retry.
    /// Atom caps cannot recover; a retired Fragment's incident must survive
    /// even though the original recipe and plan remain independently owned.
    pub(crate) fn into_disposition(self) -> RustHostOwnedBuildPrecommitDisposition {
        use dreamvm_term::{
            OwnedTermImportBatchPreparationRejection as ImportFailure,
            OwnedTermTermBuildPreparationRejection as BuildFailure,
            TermBuildPlanPreparationRejection as PlanFailure,
        };
        let (hard_atom_cap, retirement_incident) = match self {
            Self::Build(BuildFailure::OwnedTerm(ImportFailure::AtomResolution(error)))
            | Self::Build(BuildFailure::Plan(PlanFailure::AtomResolution(error))) => (
                matches!(
                    error,
                    dreamvm_atom_table::AtomTableError::CapExceeded { .. }
                        | dreamvm_atom_table::AtomTableError::ProcessCapacityExceeded { .. }
                ),
                false,
            ),
            Self::Install(failure) => (false, failure.retirement_incident),
            Self::TermDomain | Self::Build(_) | Self::Inventory | Self::RootScratchAllocation => {
                (false, false)
            }
        };
        RustHostOwnedBuildPrecommitDisposition {
            hard_atom_cap,
            retirement_incident,
        }
    }
}

/// Exact committed failure after the destination heap already changed.
pub(crate) enum RustHostOwnedBuildPostcommitFailure {
    Detach,
    Publication,
}

/// Exact selected send-source refusal under one RustHost inventory.
pub(crate) struct RustHostOwnedSendPreparationFailure {
    pub(crate) source: dreamvm_term::OwnedTerm,
    pub(crate) failure: dreamvm_process::ResidentSendSourcePreparationFailure,
}

/// One bounded Rust-host send source step under its process-owned slot.
// The ready source cohort stays inline so completing detachment cannot require
// another allocation after the source ownership transfer.
#[allow(clippy::large_enum_variant)]
pub(crate) enum RustHostResidentSendDetachOutcome {
    Retry {
        work_charged: usize,
    },
    Ready {
        work_charged: usize,
        sources: dreamvm_process::ResidentSendSources,
    },
}

fn build_deferred_message_slice<'roots>(
    heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    term_lease: &dreamvm_term::SchedulerTermLease,
    atom_table: &dreamvm_atom_table::AtomTable,
    plan: dreamvm_term::PreparedTermBuildPlan,
    root_map: dreamvm_term::TermBuildRootMap,
    ref_events: Option<&mut dyn FnMut([u32; 3])>,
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
    let commit = match ref_events {
        Some(events) => prepared.build_tuple_payload_with_ref_events(events),
        None => prepared.build(),
    }
    .map_err(|_| ())?;
    let (built, _objects, _words, retirement_incident) = commit.into_parts();
    drop(retained_zero_roots);
    Ok((built, retirement_incident))
}

fn build_owned_deferred_message_slice<'roots>(
    heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    term_lease: &dreamvm_term::SchedulerTermLease,
    atom_table: &dreamvm_atom_table::AtomTable,
    plan: dreamvm_term::PreparedTermBuildPlan,
    owned: &[dreamvm_term::OwnedTerm],
    ref_events: Option<&mut dyn FnMut([u32; 3])>,
    admit: impl FnOnce(
        &mut ProcessRegionRootAdmission<'_>,
    ) -> Result<RootInventory<'roots>, RootInventoryAdmissionError>,
) -> Result<(dreamvm_gc::ProcessBuiltTerm, bool), ()> {
    let mut retained_zero_roots = None;
    let prepared = heap_scope
        .prepare_borrowed_owned_term_term_build(
            term_lease,
            owned,
            plan,
            |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
            |admission| {
                let inventory = admit(admission).map_err(|_| ())?;
                let (roots, zero) = inventory.into_process_region_install_parts();
                retained_zero_roots = Some(zero);
                Ok::<_, ()>(roots)
            },
        )
        .map_err(|_| ())?;
    let commit = match ref_events {
        Some(events) => prepared.install_tuple_payload_with_ref_events(events),
        None => prepared.install(),
    }
    .map_err(|_| ())?;
    let (built, _, _, incident) = commit.into_parts();
    drop(retained_zero_roots);
    Ok((built, incident))
}

fn drive_pending_system_task_id_slice(
    scope: RootScope<'_>,
    root_plan: RootCountPlan,
    heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    term_lease: &dreamvm_term::SchedulerTermLease,
    atom_table: &dreamvm_atom_table::AtomTable,
) -> DeferredMessageSliceOutcome {
    let RootScope {
        process,
        execution,
        table,
    } = scope;
    let ProcessRootScope { process } = process;
    let Some(request) = process.take_pending_owned_system_task_id() else {
        return DeferredMessageSliceOutcome::Absent;
    };
    let plan = match dreamvm_term::PreparedTermBuildPlan::build(1, |builder, roots| {
        let id = builder.existing(
            roots
                .get(0)
                .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
        )?;
        builder.select_result(id)
    }) {
        Ok(plan) => plan,
        Err(_) => {
            process.restore_pending_owned_system_task_id(request);
            return DeferredMessageSliceOutcome::Retry;
        }
    };
    let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let scope = RootScope {
            process: ProcessRootScope {
                process: &mut *process,
            },
            execution,
            table,
        };
        build_owned_deferred_message_slice(
            heap_scope,
            term_lease,
            atom_table,
            plan,
            core::slice::from_ref(request.owned_id()),
            None,
            |admission| RootInventory::admit(scope, root_plan, admission),
        )
    }));
    let (built, retirement_incident) = match built {
        Ok(Ok(built)) => built,
        Ok(Err(())) => {
            process.restore_pending_owned_system_task_id(request);
            return DeferredMessageSliceOutcome::Retry;
        }
        Err(incident) => {
            process.restore_pending_owned_system_task_id(request);
            std::panic::resume_unwind(incident);
        }
    };
    let original = process.complete_pending_owned_system_task_id(request, built, heap_scope.nil());
    DeferredMessageSliceOutcome::Installed {
        retirement_incident,
        retired: Some(DeferredSliceRetirement::SystemTaskId(original)),
    }
}

fn install_message_queue_data_conversion(
    scope: RootScope<'_>,
    root_plan: RootCountPlan,
    heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    term_lease: &dreamvm_term::SchedulerTermLease,
    candidate: dreamvm_process::InboxMessageConversionCandidate,
    pending: dreamvm_gc::PreparedProcessSameOwnerMessageConversion,
) -> Result<
    Option<(dreamvm_process::MessageQueueDataConversionStep, bool)>,
    RegionSetTermBuildRejection,
> {
    let RootScope {
        process,
        execution,
        table,
    } = scope;
    let ProcessRootScope { process } = process;
    let Some((payload_ordinal, label_ordinal)) =
        process.message_queue_data_conversion_root_ordinals(candidate)
    else {
        return Ok(None);
    };
    // The short carrier loan reserves its actual attachment seat and counters,
    // then ends before the complete inventory borrows those same root slots.
    let prepared = {
        let Some(mut carrier) = process.prepare_message_queue_data_conversion_candidate(candidate)
        else {
            return Ok(None);
        };
        match carrier
            .prepare_copy_commit(pending.fragment_words(), pending.requires_fragment_slot())
        {
            Ok(prepared) => prepared,
            Err(dreamvm_process::InboxMessageConversionPrepareError::StaleSource) => {
                return Ok(None);
            }
            Err(dreamvm_process::InboxMessageConversionPrepareError::Allocation) => {
                return Err(RegionSetTermBuildRejection::Allocation);
            }
            Err(dreamvm_process::InboxMessageConversionPrepareError::CapacityOverflow) => {
                return Err(RegionSetTermBuildRejection::Capacity);
            }
            Err(dreamvm_process::InboxMessageConversionPrepareError::InvalidFragmentSpan) => {
                return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
            }
        }
    };
    let mut retained_zero_roots = None;
    let installed = heap_scope.install_prepared_same_owner_message_conversion_with_inventory(
        term_lease,
        pending,
        |admission| {
            let scope = RootScope {
                process: ProcessRootScope {
                    process: &mut *process,
                },
                execution,
                table,
            };
            let inventory =
                RootInventory::admit(scope, root_plan, admission).map_err(|error| match error {
                    RootInventoryAdmissionError::Allocation => {
                        RegionSetTermBuildRejection::Allocation
                    }
                    RootInventoryAdmissionError::Region { .. }
                    | RootInventoryAdmissionError::Inventory(_) => {
                        RegionSetTermBuildRejection::OwnerStorageInvariant
                    }
                })?;
            let root_map = inventory
                .message_term_build_root_map(payload_ordinal, label_ordinal)
                .map_err(|error| match error {
                    MessageTermBuildRootMapRejection::Allocation => {
                        RegionSetTermBuildRejection::Allocation
                    }
                    MessageTermBuildRootMapRejection::OrdinalOutOfRange
                    | MessageTermBuildRootMapRejection::Map(_) => {
                        RegionSetTermBuildRejection::OwnerStorageInvariant
                    }
                })?;
            let (roots, zero_roots) = inventory.into_process_region_install_parts();
            retained_zero_roots = Some(zero_roots);
            Ok::<_, RegionSetTermBuildRejection>((roots, root_map))
        },
    );
    drop(retained_zero_roots);
    let (built, _, _, retirement_incident) = installed
        .map_err(|error| match error {
            dreamvm_gc::ProcessSameOwnerMessageConversionFailure::Inventory(error)
            | dreamvm_gc::ProcessSameOwnerMessageConversionFailure::Build(error) => error,
            dreamvm_gc::ProcessSameOwnerMessageConversionFailure::Roots(
                dreamvm_term::RegionSetPinnedTermBatchRejection::Allocation,
            ) => RegionSetTermBuildRejection::Allocation,
            dreamvm_gc::ProcessSameOwnerMessageConversionFailure::Roots(_) => {
                RegionSetTermBuildRejection::OwnerStorageInvariant
            }
        })?
        .into_parts();
    let copied_words = built.fragment_words();
    let (cohort, span) = built
        .into_cohort_and_fragment_span()
        .unwrap_or_else(|_| panic!("queue conversion returns its payload and optional label"));
    let output_count = 1 + usize::from(label_ordinal.is_some());
    assert_eq!(cohort.len(), output_count);
    let mut outputs = [heap_scope.nil(); 2];
    let mut built_outputs = cohort.into_values();
    for (slot, mut output) in outputs.iter_mut().zip(built_outputs.by_ref()) {
        let _literal_area_admissions = output.take_literal_area_admission_custody();
        output.publish_into(slot);
    }
    // No Inbox mutation or yield occurs between preadmission and this terminal.
    // Growth has rewritten the original row, so reacquiring it must succeed.
    process
        .prepare_message_queue_data_conversion_candidate(candidate)
        .expect("the stopped queue copy retains its exact original row")
        .commit_copy(
            outputs[0],
            label_ordinal.map(|_| outputs[1]),
            span,
            prepared,
        );
    let step = process.commit_message_queue_data_conversion_candidate(candidate, copied_words);
    drop(built_outputs);
    Ok(Some((step, retirement_incident)))
}

fn drive_deferred_message_slice(
    scope: RootScope<'_>,
    root_plan: RootCountPlan,
    heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    term_lease: &dreamvm_term::SchedulerTermLease,
    atom_table: &dreamvm_atom_table::AtomTable,
    candidate: Option<(usize, u64)>,
) -> DeferredMessageSliceOutcome {
    if heap_scope.is_encode_fenced() {
        return DeferredMessageSliceOutcome::Absent;
    }
    if scope.process.process.has_pending_owned_system_task_ids() {
        return drive_pending_system_task_id_slice(
            scope, root_plan, heap_scope, term_lease, atom_table,
        );
    }
    let Some((index, id)) = candidate else {
        return DeferredMessageSliceOutcome::Absent;
    };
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
    let mut owned_builder = process.take_owned_deferred_message_builder(id);
    if owned_builder.is_some()
        && matches!(
            disposition,
            dreamvm_error::DeferredMessageBuildDisposition::Yielded
        )
    {
        process.restore_owned_deferred_message_builder(
            id,
            owned_builder
                .take()
                .expect("the owned input remains intact"),
        );
        return DeferredMessageSliceOutcome::Retry;
    }
    let root_map = if owned_builder.is_some() {
        None
    } else {
        match root_plan.deferred_message_term_build_root_map(builder_offset, local_roots) {
            Ok(map) => Some(map),
            Err(_) => return DeferredMessageSliceOutcome::Retry,
        }
    };
    let message_count = match disposition {
        dreamvm_error::DeferredMessageBuildDisposition::Yielded => None,
        dreamvm_error::DeferredMessageBuildDisposition::Complete { message_count } => {
            Some(message_count)
        }
        dreamvm_error::DeferredMessageBuildDisposition::CompleteSignal { .. } => Some(1),
    };
    let mut publication = match message_count {
        None => None,
        Some(message_count) => {
            match process
                .inbox
                .reserve_deferred_message_publication(index, id, message_count)
            {
                Ok(publication) => Some(publication),
                Err(()) => {
                    if let Some(builder) = owned_builder.take() {
                        process.restore_owned_deferred_message_builder(id, builder);
                    }
                    return DeferredMessageSliceOutcome::Retry;
                }
            }
        }
    };
    let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let scan_priority_refs = matches!(
            disposition,
            dreamvm_error::DeferredMessageBuildDisposition::CompleteSignal { .. }
        ) && publication
            .as_ref()
            .is_some_and(|reserved| reserved.is_priority());
        let mut observe_ref = |reference| {
            publication
                .as_mut()
                .expect("a complete priority message retains its reservation")
                .observe_priority_marker_reference(reference);
        };
        let ref_events = scan_priority_refs.then_some(&mut observe_ref as &mut dyn FnMut([u32; 3]));
        let build_scope = RootScope {
            process: ProcessRootScope {
                process: &mut *process,
            },
            execution,
            table,
        };
        if let Some(builder) = &owned_builder {
            build_owned_deferred_message_slice(
                heap_scope,
                term_lease,
                atom_table,
                plan,
                builder
                    .owned_inputs()
                    .expect("the withdrawn builder retains its owned roles"),
                ref_events,
                |admission| RootInventory::admit(build_scope, root_plan, admission),
            )
        } else {
            build_deferred_message_slice(
                heap_scope,
                term_lease,
                atom_table,
                plan,
                root_map.expect("resident-input builders retain their exact root map"),
                ref_events,
                |admission| RootInventory::admit(build_scope, root_plan, admission),
            )
        }
    }));
    let built = match built {
        Ok(result) => result,
        Err(incident) => {
            if let Some(builder) = owned_builder.take() {
                process.restore_owned_deferred_message_builder(id, builder);
            }
            if let Some(publication) = publication.take() {
                let _ = process
                    .inbox
                    .cancel_deferred_message_publication(publication);
            }
            std::panic::resume_unwind(incident);
        }
    };
    let (built, retirement_incident) = match built {
        Ok(built) => built,
        Err(()) => {
            if let Some(builder) = owned_builder.take() {
                process.restore_owned_deferred_message_builder(id, builder);
            }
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
        dreamvm_error::DeferredMessageBuildDisposition::Complete { .. }
        | dreamvm_error::DeferredMessageBuildDisposition::CompleteSignal { .. } => {
            let message_count = match disposition {
                dreamvm_error::DeferredMessageBuildDisposition::Complete { message_count } => {
                    message_count
                }
                dreamvm_error::DeferredMessageBuildDisposition::CompleteSignal {
                    has_trace_label,
                } => 1 + usize::from(has_trace_label),
                _ => unreachable!(),
            };
            let mut messages = [heap_scope.nil(); 2];
            let _literal_area_admissions = heap_scope
                .unpack_built_tuple_into_slice(built, &mut messages[..message_count])
                .unwrap_or_else(|_| {
                    panic!("a deferred-message plan selected its exact tuple arity")
                });
            let publication = publication
                .take()
                .expect("a complete deferred slice reserved publication");
            let (bookmark, priority_insert_count_units) = match disposition {
                dreamvm_error::DeferredMessageBuildDisposition::CompleteSignal {
                    has_trace_label,
                } => process.inbox.publish_deferred_signal_message(
                    publication,
                    messages[0],
                    has_trace_label.then_some(messages[1]),
                ),
                _ => process
                    .inbox
                    .publish_deferred_messages(publication, &messages[..message_count]),
            };
            if matches!(
                disposition,
                dreamvm_error::DeferredMessageBuildDisposition::CompleteSignal { .. }
            ) {
                process.add_signal_count_units(priority_insert_count_units);
            }
            let mut retired = if let Some(builder) = owned_builder.take() {
                process.reductions = process.reductions.saturating_add(u64::from(reductions));
                builder
            } else {
                process.finish_selected_deferred_message_builder(id, reductions)
            };
            process.complete_deferred_message_trace(&mut retired, bookmark);
            DeferredMessageSliceOutcome::Installed {
                retirement_incident,
                retired: Some(DeferredSliceRetirement::Message(retired)),
            }
        }
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "complete root scope, heap authority, and signal operands join in one bounded transaction"
)]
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
    if heap_scope.is_encode_fenced() || process.resident_signal_fold_has_owned_source(request) {
        return match process.defer_resident_signal_fold_message(request, priority, monitor_ref) {
            Ok(()) => ResidentSignalFoldSliceOutcome::Installed {
                retirement_incident: false,
                priority_insert_count_units: 0,
            },
            Err(()) => ResidentSignalFoldSliceOutcome::Retry,
        };
    }
    let mut publication = match process.reserve_resident_signal_fold_message_publication(
        request,
        priority,
        monitor_ref,
    ) {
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
    let scan_priority_refs = publication
        .as_ref()
        .is_some_and(|reserved| reserved.is_priority());
    let mut observe_ref = |reference| {
        publication
            .as_mut()
            .expect("one priority signal retains its publication reservation")
            .observe_priority_marker_reference(reference);
    };
    let built = build_deferred_message_slice(
        heap_scope,
        term_lease,
        atom_table,
        plan,
        root_map,
        scan_priority_refs.then_some(&mut observe_ref as &mut dyn FnMut([u32; 3])),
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
    let _literal_area_admissions = heap_scope
        .unpack_built_tuple_into_slice(built, &mut message)
        .unwrap_or_else(|_| panic!("one signal-fold plan selects its single-message tuple"));
    let priority_insert_count_units = process.publish_resident_signal_fold(
        request,
        publication
            .take()
            .expect("one completed signal fold retains its reservation"),
        message[0],
    );
    ResidentSignalFoldSliceOutcome::Installed {
        retirement_incident,
        priority_insert_count_units,
    }
}

impl<'roots> RustHostRootInventory<'roots> {
    /// Lend complete message carrier seats only for unread literal copying.
    pub(crate) fn admit_literal_messages(
        self,
        admission: &mut ProcessRegionRootAdmission<'_>,
    ) -> Result<RootInventory<'roots>, RootInventoryAdmissionError> {
        RootInventory::admit_with_literal_messages(self.scope, self.plan, admission, true)
    }

    pub(crate) fn new(scope: RootScope<'roots>, plan: RootCountPlan) -> Self {
        Self { scope, plan }
    }

    pub(crate) fn admit(
        self,
        admission: &mut ProcessRegionRootAdmission<'_>,
    ) -> Result<RootInventory<'roots>, RootInventoryAdmissionError> {
        RootInventory::admit(self.scope, self.plan, admission)
    }

    pub(crate) fn try_reserve_next_inbox_fragment_slot(&mut self) -> Result<(), ()> {
        self.scope.try_reserve_next_inbox_fragment_slot()
    }

    pub(crate) fn install_message_queue_data_conversion(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        candidate: dreamvm_process::InboxMessageConversionCandidate,
        pending: dreamvm_gc::PreparedProcessSameOwnerMessageConversion,
    ) -> Result<
        Option<(dreamvm_process::MessageQueueDataConversionStep, bool)>,
        RegionSetTermBuildRejection,
    > {
        install_message_queue_data_conversion(
            self.scope, self.plan, heap_scope, term_lease, candidate, pending,
        )
    }

    /// Drive one retained host-owned deferred-message placeholder.
    pub(crate) fn drive_deferred_message_slice(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        atom_table: &dreamvm_atom_table::AtomTable,
        candidate: Option<(usize, u64)>,
    ) -> DeferredMessageSliceOutcome {
        drive_deferred_message_slice(
            self.scope, self.plan, heap_scope, term_lease, atom_table, candidate,
        )
    }

    /// Drive one host-owned signal-fold message under complete inventory.
    #[allow(
        clippy::too_many_arguments,
        reason = "complete root scope, heap authority, and signal operands join in one bounded transaction"
    )]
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
                Ok::<_, RootInventoryAdmissionError>(roots)
            },
        );
        let installer = match installer {
            Ok(installer) => installer,
            Err(failure) => {
                let failure = match failure {
                    PreparationFailure::TermDomain(_) => {
                        RustHostOwnedBuildPrecommitFailure::TermDomain
                    }
                    PreparationFailure::Build(failure) => {
                        RustHostOwnedBuildPrecommitFailure::Build(failure)
                    }
                    PreparationFailure::Inventory(_) => {
                        RustHostOwnedBuildPrecommitFailure::Inventory
                    }
                    PreparationFailure::RootScratchAllocationFailure
                    | PreparationFailure::EncodeFenced => {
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
                failure: _,
                retirement_incident,
            }) => RustHostOwnedBuildOutcome::Postcommit {
                failure: RustHostOwnedBuildPostcommitFailure::Detach,
                retirement_incident,
            },
            Err(ProcessRecoverableOwnedTermBuildFailure::Publication {
                failure: _,
                retirement_incident,
            }) => RustHostOwnedBuildOutcome::Postcommit {
                failure: RustHostOwnedBuildPostcommitFailure::Publication,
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
        // Consume the lexical proofs before resuming access to their owners.
        let _ = (native_owner, table);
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
            // Consume the lexical proofs before resuming access to their owners.
            let _ = (native_owner, table);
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
        // Consume the lexical proofs before resuming access to their owners.
        let _ = (native_owner, table);
        Ok(outcome)
    }
}

/// Why the complete running inventory could not prepare one receive removal.
pub(crate) enum RunningResidentReceivePreparationFailure {
    /// The task-private candidate request no longer names its register root.
    Candidate(dreamvm_interp::ResidentReceiveFailure),
    /// The process-owned source could not prevalidate or detach its trace roles.
    Source(dreamvm_process::ResidentReceiveRemovalPreparationFailure),
}

/// Why the exact running source could not detach one send cohort.
pub(crate) enum RunningResidentSendPreparationFailure {
    Request(dreamvm_interp::SelectedSendFailure),
    Source(dreamvm_process::ResidentSendSourcePreparationFailure),
}

/// One bounded ordinary-send source step under the original running holder.
// The ready source cohort stays inline so completing detachment cannot require
// another allocation after the source ownership transfer.
#[allow(clippy::large_enum_variant)]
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
pub(crate) enum RunningResidentNifInitPreparationFailure {
    Request(dreamvm_interp::ResidentNifInitFailure),
    Source,
}

/// One bounded Rustler load-info detach step under its owning interpreter.
pub(crate) enum RunningResidentNifInitDetachOutcome {
    Retry { work_charged: usize },
    DocumentReady { work_charged: usize },
}

/// Why one complete running inventory could not advance persistent-term input.
pub(crate) enum RunningResidentPersistentTermDetachFailure {
    Request(dreamvm_interp::ResidentPersistentTermFailure),
    Source {
        failure: dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
        work_charged: usize,
        retry_safe: bool,
    },
}

pub(crate) fn cohort_detach_allocation_failure(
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
pub(crate) enum RunningResidentPersistentTermDetachOutcome {
    Retry { work_charged: usize },
    SourcesReady { work_charged: usize },
}

pub(crate) enum RunningResidentEtsDetachFailure {
    Request(dreamvm_interp::ResidentEtsFailure),
    Source {
        failure: dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
        work_charged: usize,
        retry_safe: bool,
    },
}

pub(crate) enum RunningResidentEtsDetachOutcome {
    Retry { work_charged: usize },
    SourcesReady { work_charged: usize },
}

pub(crate) enum RunningResidentDirectPortDetachFailure {
    Request(dreamvm_interp::ResidentStatelessBifFailure),
    Source {
        failure: dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
        work_charged: usize,
        retry_safe: bool,
    },
}

pub(crate) enum RunningResidentDirectPortDetachOutcome {
    Retry { work_charged: usize },
    SourcesReady { work_charged: usize },
}

pub(crate) enum RunningResidentCompletedReturnDetachFailure {
    Request(dreamvm_interp::ResidentStatelessBifFailure),
    Source {
        failure: dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
        work_charged: usize,
        retry_safe: bool,
    },
}

pub(crate) enum RunningResidentCompletedReturnDetachOutcome {
    Retry { work_charged: usize },
    SourcesReady { work_charged: usize },
}

pub(crate) enum RunningResidentInitNotificationDetachFailure {
    Request(dreamvm_interp::ResidentStatelessBifFailure),
    Source {
        failure: dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
        work_charged: usize,
        retry_safe: bool,
    },
}

pub(crate) enum RunningResidentInitNotificationDetachOutcome {
    Retry { work_charged: usize },
    SourcesReady { work_charged: usize },
}

/// Failure while detaching the exact Rustler call argument cohort.
pub(crate) enum RunningResidentRustlerCallDetachFailure {
    Request(dreamvm_interp::ResidentStatelessBifFailure),
    Source {
        failure: dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
        work_charged: usize,
        retry_safe: bool,
    },
}

/// Charged progress of the retained Rustler argument cohort.
pub(crate) enum RunningResidentRustlerCallDetachOutcome {
    Retry { work_charged: usize },
    SourcesReady { work_charged: usize },
}

/// The exact authored call whose bounded source session is being advanced.
#[derive(Clone, Copy)]
pub(crate) enum ResidentCallSourceDetachPurpose {
    ConfigFd { updated_map: bool },
    CodeAtomicLoad,
    RemoteFlag,
}

/// Why the exact running inventory could not detach configuration sources.
pub(crate) enum RunningResidentCallSourceDetachFailure {
    Request(dreamvm_interp::ResidentStatelessBifFailure),
    Source {
        failure: dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
        work_charged: usize,
        retry_safe: bool,
    },
}

/// One bounded configuration source detach under its current holder.
pub(crate) enum RunningResidentCallSourceDetachOutcome {
    Retry { work_charged: usize },
    SourcesReady { work_charged: usize },
}

/// Failure at the exact call-argument detach boundary.
pub(crate) enum RunningSelectedCallTraceSourceFailure {
    Request(dreamvm_interp::SelectedCallTraceEmissionFailure),
    Source {
        failure: dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
        work_charged: usize,
        retry_safe: bool,
    },
}

/// Why the complete running inventory could not advance a trace-pattern source.
pub(crate) enum RunningSelectedTracePatternDetachFailure {
    Request(dreamvm_interp::SelectedTracePatternSourceFailure),
    Source {
        failure: dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
        work_charged: usize,
        retry_safe: bool,
    },
}

/// Why the full running inventory could not detach one match-spec test call.
pub(crate) enum RunningSelectedMatchSpecDetachFailure {
    Request(dreamvm_interp::SelectedMatchSpecSourceFailure),
    Source {
        failure: dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
        work_charged: usize,
        retry_safe: bool,
    },
}

/// One bounded selected trace-pattern source detach step.
pub(crate) enum RunningSelectedTracePatternDetachOutcome {
    Retry { work_charged: usize },
    SourceReady { work_charged: usize },
}

/// Why the complete running inventory could not qualify one native send.
pub(crate) struct RunningResidentOwnedSendPreparationFailure {
    pub(crate) source: dreamvm_term::OwnedTerm,
    pub(crate) failure: dreamvm_process::ResidentSendSourcePreparationFailure,
}

impl<'roots> RunningRootInventory<'roots> {
    /// Lend complete message carrier seats only for unread literal copying.
    pub(crate) fn admit_literal_messages(
        self,
        admission: &mut ProcessRegionRootAdmission<'_>,
    ) -> Result<RootInventory<'roots>, RootInventoryAdmissionError> {
        RootInventory::admit_with_literal_messages(self.scope, self.plan, admission, true)
    }

    pub(crate) fn new(scope: RootScope<'roots>, plan: RootCountPlan) -> Self {
        Self { scope, plan }
    }

    pub(crate) fn try_reserve_next_inbox_fragment_slot(&mut self) -> Result<(), ()> {
        self.scope.try_reserve_next_inbox_fragment_slot()
    }

    /// Install one retained map point miss under the complete inventory.
    ///
    /// All retained ordinals are local to `ResidentMapUpdate`. Translation to
    /// raw global positions occurs only inside this typed stopped join.
    #[allow(clippy::too_many_arguments)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the exact move-only retry owner without allocating on failure"
    )]
    pub(crate) fn install_prepared_map_update_point(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        pending: dreamvm_gc::PreparedProcessRegionMapUpdatePoint,
        current_map_category_ordinal: usize,
        key_category_ordinal: usize,
        value_category_ordinal: usize,
    ) -> Result<
        dreamvm_gc::ProcessRegionMapUpdatePointCommit,
        dreamvm_gc::ProcessRegionMapUpdatePointFailure<RootInventoryAdmissionError>,
    > {
        let (_, commit) = heap_scope.install_prepared_map_update_point(
            term_lease,
            pending,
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

    pub(crate) fn install_message_queue_data_conversion(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        candidate: dreamvm_process::InboxMessageConversionCandidate,
        pending: dreamvm_gc::PreparedProcessSameOwnerMessageConversion,
    ) -> Result<
        Option<(dreamvm_process::MessageQueueDataConversionStep, bool)>,
        RegionSetTermBuildRejection,
    > {
        install_message_queue_data_conversion(
            self.scope, self.plan, heap_scope, term_lease, candidate, pending,
        )
    }

    /// Drive one retained running or taskless deferred-message placeholder.
    pub(crate) fn drive_deferred_message_slice(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        atom_table: &dreamvm_atom_table::AtomTable,
        candidate: Option<(usize, u64)>,
    ) -> DeferredMessageSliceOutcome {
        drive_deferred_message_slice(
            self.scope, self.plan, heap_scope, term_lease, atom_table, candidate,
        )
    }

    /// Drive one running or taskless signal-fold message under inventory.
    #[allow(
        clippy::too_many_arguments,
        reason = "complete root scope, heap authority, and signal operands join in one bounded transaction"
    )]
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
            parked,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("a direct process-BIF detach requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent, parked.as_deref()),
            "a direct process-BIF detach retains its complete running root plan"
        );
        let detached =
            interp.detach_direct_process_bif_argument(call, heap_scope, term_lease, argument);
        // Consume the lexical proofs before resuming access to their owners.
        let _ = (process, zero, table);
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
            parked,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("print detachment requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent, parked.as_deref()),
            "print detachment retains the complete caller root plan"
        );
        let detached = interp.detach_direct_process_bif_seq_trace_print_roles(
            call, heap_scope, term_lease, process, prepared, argument,
        );
        // Consume the lexical proofs before resuming access to their owners.
        let _ = (process, zero, table);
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
            parked,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("a direct process-BIF detach requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent, parked.as_deref()),
            "a direct process-BIF detach retains its complete running root plan"
        );
        let detached = interp.detach_direct_process_bif_tuple_element(
            call, heap_scope, term_lease, argument, element,
        );
        // Consume the lexical proofs before resuming access to their owners.
        let _ = (process, zero, table);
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
            parked,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("a direct process-BIF detach requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent, parked.as_deref()),
            "a direct process-BIF detach retains its complete running root plan"
        );
        let detached = interp.detach_direct_process_bif_suspend_tag(
            call,
            heap_scope,
            term_lease,
            option_index,
        );
        // Consume the lexical proofs before resuming access to their owners.
        let _ = (process, zero, table);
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
            parked,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("a direct process-BIF detach requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent, parked.as_deref()),
            "a direct process-BIF detach retains its complete running root plan"
        );
        let detached = interp.detach_direct_process_bif_monitor_tag(
            call,
            heap_scope,
            term_lease,
            option_index,
        );
        // Consume the lexical proofs before resuming access to their owners.
        let _ = (process, zero, table);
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
            parked,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("a yielding detach requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent, parked.as_deref()),
            "a yielding detach retains its complete running root plan"
        );
        let detached = interp.take_resident_yielding_owned_roots(heap_scope, term_lease, roots);
        // Consume the lexical proofs before resuming access to their owners.
        let _ = (zero, table);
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
            parked,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("a selected receive terminal requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent, parked.as_deref()),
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
        // Consume the lexical proofs before resuming access to their owners.
        let _ = (zero, table);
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
            parked,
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
            RootCountPlan::running(process, interp, x_extent, y_extent, parked.as_deref()),
            "a selected fiber receive retains its complete running root plan"
        );

        let result = term_context.prepare_next_exact_resident_fiber_receive(
            process,
            term_lease,
            selection,
            identity_domain,
        );
        // Consume the lexical proofs before resuming access to their owners.
        let _ = (interp, zero, table);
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
            parked,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("an inet mailbox transfer requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(
                process.process,
                interp,
                x_extent,
                y_extent,
                parked.as_deref()
            ),
            "an inet mailbox transfer retains its complete running root plan"
        );

        let result = term_context.prepare_next_exact_resident_inet_control_message(
            process.process,
            term_lease,
            source,
            identity_domain,
        );
        // Consume the lexical proofs before resuming access to their owners.
        let _ = (interp, zero, table);
        result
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
            parked,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("a resident NIF-init detach requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent, parked.as_deref()),
            "a resident NIF-init detach retains its complete running root plan"
        );

        // Mutually exclusive detach phases keep their move-only carriers in
        // separate frames while this complete inventory remains borrowed.
        let outcome = if !interp
            .resident_nif_init_detach_installed(request)
            .map_err(RunningResidentNifInitPreparationFailure::Request)?
        {
            Self::start_resident_nif_init_detach_phase(interp, term_context, term_lease, request)
        } else {
            Self::resume_resident_nif_init_detach_phase(interp, term_context, term_lease, request)
        };
        // Consume the lexical proofs before resuming access to their owners.
        let _ = (process, zero, table);
        outcome
    }

    #[inline(never)]
    fn start_resident_nif_init_detach_phase(
        interp: &mut InterpreterProcess,
        term_context: &dreamvm_process::ProcessTermContext<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        request: &dreamvm_interp::ResidentNifInitRequest,
    ) -> Result<RunningResidentNifInitDetachOutcome, RunningResidentNifInitPreparationFailure> {
        let source = interp
            .resident_nif_init_detach_source(request)
            .map_err(RunningResidentNifInitPreparationFailure::Request)?;
        let detach = term_context
            .start_resident_nif_init_detach(term_lease, source)
            .map_err(|_| RunningResidentNifInitPreparationFailure::Source)?;
        interp
            .install_resident_nif_init_detach(request, detach)
            .map_err(RunningResidentNifInitPreparationFailure::Request)?;
        Ok(RunningResidentNifInitDetachOutcome::Retry { work_charged: 0 })
    }

    #[inline(never)]
    fn resume_resident_nif_init_detach_phase(
        interp: &mut InterpreterProcess,
        term_context: &dreamvm_process::ProcessTermContext<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        request: &dreamvm_interp::ResidentNifInitRequest,
    ) -> Result<RunningResidentNifInitDetachOutcome, RunningResidentNifInitPreparationFailure> {
        let refresh_work = interp
            .with_resident_nif_init_detach_mut(request, |detach| {
                term_context.refresh_resident_nif_init_detach_after_collection(term_lease, detach)
            })
            .map_err(RunningResidentNifInitPreparationFailure::Request)?
            .map_err(|_| RunningResidentNifInitPreparationFailure::Source)?;
        let progress = interp
            .with_resident_nif_init_detach_mut(request, |detach| {
                term_context.advance_resident_nif_init_detach(term_lease, detach)
            })
            .map_err(RunningResidentNifInitPreparationFailure::Request)?
            .map_err(|_| RunningResidentNifInitPreparationFailure::Source)?;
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
                    .map_err(|_| RunningResidentNifInitPreparationFailure::Source)?;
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
                        .map_err(|_| RunningResidentNifInitPreparationFailure::Source)?;
                } else {
                    interp
                        .with_resident_nif_init_detach_mut(request, |detach| {
                            term_context
                                .prepare_resident_nif_init_detach_semantic_root(detach, &need)
                        })
                        .map_err(RunningResidentNifInitPreparationFailure::Request)?
                        .map_err(|_| RunningResidentNifInitPreparationFailure::Source)?;
                }
                RunningResidentNifInitDetachOutcome::Retry {
                    work_charged: work_charged(work),
                }
            }
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::Ready { work_charged: work } => {
                Self::finish_resident_nif_init_detach_phase(
                    interp,
                    term_context,
                    term_lease,
                    request,
                )?;
                RunningResidentNifInitDetachOutcome::DocumentReady {
                    work_charged: work_charged(work),
                }
            }
        };
        Ok(outcome)
    }

    #[inline(never)]
    fn finish_resident_nif_init_detach_phase(
        interp: &mut InterpreterProcess,
        term_context: &dreamvm_process::ProcessTermContext<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        request: &dreamvm_interp::ResidentNifInitRequest,
    ) -> Result<(), RunningResidentNifInitPreparationFailure> {
        let detach = interp
            .take_resident_nif_init_detach(request)
            .map_err(RunningResidentNifInitPreparationFailure::Request)?;
        let source = term_context
            .finish_resident_nif_init_detach(term_lease, detach)
            .map_err(|_| RunningResidentNifInitPreparationFailure::Source)?;
        interp
            .install_resident_nif_init_document_session(request, source)
            .map_err(RunningResidentNifInitPreparationFailure::Request)?;
        Ok(())
    }

    /// Advance one Rustler argument source cohort without argument replay.
    pub(crate) fn advance_resident_rustler_call_detach(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        call: &dreamvm_interp::ResidentProcessBifCall,
    ) -> Result<RunningResidentRustlerCallDetachOutcome, RunningResidentRustlerCallDetachFailure>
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
            parked,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("a Rustler argument detach requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent, parked.as_deref()),
            "a Rustler argument detach retains its complete running root plan"
        );

        if !interp
            .resident_rustler_call_detach_installed(call)
            .map_err(RunningResidentRustlerCallDetachFailure::Request)?
        {
            let start = interp.start_resident_rustler_call_detach(call, heap_scope, term_lease);
            start
                .map_err(RunningResidentRustlerCallDetachFailure::Request)?
                .map_err(|failure| RunningResidentRustlerCallDetachFailure::Source {
                    retry_safe: cohort_detach_allocation_failure(&failure),
                    failure,
                    work_charged: 0,
                })?;
            // Consume the lexical proofs before resuming access to their owners.
            let _ = (process, zero, table);
            return Ok(RunningResidentRustlerCallDetachOutcome::Retry { work_charged: 0 });
        }

        let refresh_work = interp
            .with_resident_rustler_call_detach_mut(call, |detach| {
                heap_scope.refresh_owned_term_cohort_detach_after_collection(term_lease, detach)
            })
            .map_err(RunningResidentRustlerCallDetachFailure::Request)?
            .map_err(|failure| RunningResidentRustlerCallDetachFailure::Source {
                retry_safe: cohort_detach_allocation_failure(&failure),
                failure,
                work_charged: 0,
            })?;
        let progress = interp
            .with_resident_rustler_call_detach_mut(call, |detach| {
                heap_scope.advance_owned_term_cohort_detach(term_lease, detach)
            })
            .map_err(RunningResidentRustlerCallDetachFailure::Request)?
            .map_err(|failure| RunningResidentRustlerCallDetachFailure::Source {
                retry_safe: cohort_detach_allocation_failure(&failure),
                failure,
                work_charged: refresh_work,
            })?;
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
                    .map_err(|failure| RunningResidentRustlerCallDetachFailure::Source {
                        retry_safe: cohort_detach_allocation_failure(&failure),
                        failure,
                        work_charged: charged(work_charged),
                    })?;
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
                    .map_err(|failure| RunningResidentRustlerCallDetachFailure::Source {
                        retry_safe: cohort_detach_allocation_failure(&failure),
                        failure,
                        work_charged: charged(work_charged),
                    })?;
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
                    .map_err(|failure| RunningResidentRustlerCallDetachFailure::Source {
                        // The lower finish consumes its session. Its receipt
                        // proves that every allocation need was already
                        // satisfied, so any failure here is terminal.
                        retry_safe: false,
                        failure,
                        work_charged: charged(work_charged),
                    })?;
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
        // Consume the lexical proofs before resuming access to their owners.
        let _ = (process, zero, table);
        Ok(outcome)
    }

    /// Advance one configuration-cache source cohort without argument replay.
    pub(crate) fn advance_resident_call_source_detach(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        target: dreamvm_interp::PreparedResidentStatelessBifTarget,
        purpose: ResidentCallSourceDetachPurpose,
    ) -> Result<RunningResidentCallSourceDetachOutcome, RunningResidentCallSourceDetachFailure>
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
            parked,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("a authored-call detach requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent, parked.as_deref()),
            "a authored-call detach retains its complete running root plan"
        );

        let installed = match purpose {
            ResidentCallSourceDetachPurpose::ConfigFd { .. } => {
                interp.init_config_fd_detach_installed(target)
            }
            ResidentCallSourceDetachPurpose::CodeAtomicLoad => {
                interp.code_atomic_load_detach_installed(target)
            }
            ResidentCallSourceDetachPurpose::RemoteFlag => {
                interp.remote_flag_detach_installed(target)
            }
        }
        .map_err(RunningResidentCallSourceDetachFailure::Request)?;
        if !installed {
            let start = match purpose {
                ResidentCallSourceDetachPurpose::ConfigFd { updated_map: true } => {
                    interp.start_init_config_fd_result_detach(target, heap_scope, term_lease)
                }
                ResidentCallSourceDetachPurpose::ConfigFd { updated_map: false } => {
                    interp.start_init_config_fd_detach(target, heap_scope, term_lease)
                }
                ResidentCallSourceDetachPurpose::CodeAtomicLoad => {
                    interp.start_code_atomic_load_detach(target, heap_scope, term_lease)
                }
                ResidentCallSourceDetachPurpose::RemoteFlag => {
                    interp.start_remote_flag_detach(target, heap_scope, term_lease)
                }
            };
            start
                .map_err(RunningResidentCallSourceDetachFailure::Request)?
                .map_err(|failure| RunningResidentCallSourceDetachFailure::Source {
                    retry_safe: cohort_detach_allocation_failure(&failure),
                    failure,
                    work_charged: 0,
                })?;
            // Consume the lexical proofs before resuming access to their owners.
            let _ = (process, zero, table);
            return Ok(RunningResidentCallSourceDetachOutcome::Retry { work_charged: 0 });
        }

        let refresh_work = match purpose {
            ResidentCallSourceDetachPurpose::ConfigFd { .. } => interp
                .with_init_config_fd_detach_mut(target, |detach| {
                    heap_scope.refresh_owned_term_cohort_detach_after_collection(term_lease, detach)
                }),
            ResidentCallSourceDetachPurpose::CodeAtomicLoad => interp
                .with_code_atomic_load_detach_mut(target, |detach| {
                    heap_scope.refresh_owned_term_cohort_detach_after_collection(term_lease, detach)
                }),
            ResidentCallSourceDetachPurpose::RemoteFlag => {
                interp.with_remote_flag_detach_mut(target, |detach| {
                    heap_scope.refresh_owned_term_cohort_detach_after_collection(term_lease, detach)
                })
            }
        }
        .map_err(RunningResidentCallSourceDetachFailure::Request)?
        .map_err(|failure| RunningResidentCallSourceDetachFailure::Source {
            retry_safe: cohort_detach_allocation_failure(&failure),
            failure,
            work_charged: 0,
        })?;
        let progress = match purpose {
            ResidentCallSourceDetachPurpose::ConfigFd { .. } => interp
                .with_init_config_fd_detach_mut(target, |detach| {
                    heap_scope.advance_owned_term_cohort_detach(term_lease, detach)
                }),
            ResidentCallSourceDetachPurpose::CodeAtomicLoad => interp
                .with_code_atomic_load_detach_mut(target, |detach| {
                    heap_scope.advance_owned_term_cohort_detach(term_lease, detach)
                }),
            ResidentCallSourceDetachPurpose::RemoteFlag => interp
                .with_remote_flag_detach_mut(target, |detach| {
                    heap_scope.advance_owned_term_cohort_detach(term_lease, detach)
                }),
        }
        .map_err(RunningResidentCallSourceDetachFailure::Request)?
        .map_err(|failure| RunningResidentCallSourceDetachFailure::Source {
            retry_safe: cohort_detach_allocation_failure(&failure),
            failure,
            work_charged: refresh_work,
        })?;
        let charged = |work| {
            refresh_work
                .checked_add(work)
                .expect("authored-call detach charge fits usize")
        };
        let outcome = match progress {
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::Pending { work_charged }
            | dreamvm_gc::ProcessOwnedTermCohortDetachProgress::NeedEntryAllocation {
                work_charged,
            } => RunningResidentCallSourceDetachOutcome::Retry {
                work_charged: charged(work_charged),
            },
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::NeedCapacity {
                work_charged,
                need,
            } => {
                match purpose {
                    ResidentCallSourceDetachPurpose::ConfigFd { .. } => interp
                        .with_init_config_fd_detach_mut(target, |detach| {
                            heap_scope.reserve_owned_term_cohort_detach_capacity(detach, need)
                        }),
                    ResidentCallSourceDetachPurpose::CodeAtomicLoad => interp
                        .with_code_atomic_load_detach_mut(target, |detach| {
                            heap_scope.reserve_owned_term_cohort_detach_capacity(detach, need)
                        }),
                    ResidentCallSourceDetachPurpose::RemoteFlag => interp
                        .with_remote_flag_detach_mut(target, |detach| {
                            heap_scope.reserve_owned_term_cohort_detach_capacity(detach, need)
                        }),
                }
                .map_err(RunningResidentCallSourceDetachFailure::Request)?
                .map_err(|failure| {
                    RunningResidentCallSourceDetachFailure::Source {
                        retry_safe: cohort_detach_allocation_failure(&failure),
                        failure,
                        work_charged: charged(work_charged),
                    }
                })?;
                RunningResidentCallSourceDetachOutcome::Retry {
                    work_charged: charged(work_charged),
                }
            }
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::NeedResidentSemanticRoot {
                work_charged,
                need,
                placeholder_prepared,
            } => {
                let mut semantic =
                    |detach: &mut dreamvm_gc::ProcessOwnedTermCohortDetachSession| {
                        if placeholder_prepared {
                            heap_scope.fulfill_owned_term_cohort_detach_semantic_root(
                                term_lease, detach, &need,
                            )
                        } else {
                            heap_scope.prepare_owned_term_cohort_detach_semantic_root(detach, &need)
                        }
                    };
                match purpose {
                    ResidentCallSourceDetachPurpose::ConfigFd { .. } => {
                        interp.with_init_config_fd_detach_mut(target, &mut semantic)
                    }
                    ResidentCallSourceDetachPurpose::CodeAtomicLoad => {
                        interp.with_code_atomic_load_detach_mut(target, &mut semantic)
                    }
                    ResidentCallSourceDetachPurpose::RemoteFlag => {
                        interp.with_remote_flag_detach_mut(target, &mut semantic)
                    }
                }
                .map_err(RunningResidentCallSourceDetachFailure::Request)?
                .map_err(|failure| {
                    RunningResidentCallSourceDetachFailure::Source {
                        retry_safe: cohort_detach_allocation_failure(&failure),
                        failure,
                        work_charged: charged(work_charged),
                    }
                })?;
                RunningResidentCallSourceDetachOutcome::Retry {
                    work_charged: charged(work_charged),
                }
            }
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::Ready { work_charged } => {
                let detach = match purpose {
                    ResidentCallSourceDetachPurpose::ConfigFd { .. } => {
                        interp.take_init_config_fd_detach(target)
                    }
                    ResidentCallSourceDetachPurpose::CodeAtomicLoad => {
                        interp.take_code_atomic_load_detach(target)
                    }
                    ResidentCallSourceDetachPurpose::RemoteFlag => {
                        interp.take_remote_flag_detach(target)
                    }
                }
                .map_err(RunningResidentCallSourceDetachFailure::Request)?;
                let cohort = heap_scope
                    .finish_owned_term_cohort_detach(term_lease, detach)
                    .map_err(|failure| RunningResidentCallSourceDetachFailure::Source {
                        // The lower finish consumes its session. Its receipt
                        // proves that every allocation need was already
                        // satisfied, so any failure here is terminal.
                        retry_safe: false,
                        failure,
                        work_charged: charged(work_charged),
                    })?;
                let finish = match purpose {
                    ResidentCallSourceDetachPurpose::ConfigFd { updated_map: true } => {
                        interp.finish_init_config_fd_result_detach(target, cohort)
                    }
                    ResidentCallSourceDetachPurpose::ConfigFd { updated_map: false } => {
                        interp.finish_init_config_fd_detach(target, cohort)
                    }
                    ResidentCallSourceDetachPurpose::CodeAtomicLoad => {
                        interp.finish_code_atomic_load_detach(target, cohort)
                    }
                    ResidentCallSourceDetachPurpose::RemoteFlag => {
                        interp.finish_remote_flag_detach(target, cohort)
                    }
                };
                if let Err((failure, cohort)) = finish {
                    drop(cohort);
                    return Err(RunningResidentCallSourceDetachFailure::Request(failure));
                }
                RunningResidentCallSourceDetachOutcome::SourcesReady {
                    work_charged: charged(work_charged),
                }
            }
        };
        // Consume the lexical proofs before resuming access to their owners.
        let _ = (process, zero, table);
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
            parked,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("a persistent-term detach requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent, parked.as_deref()),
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
            // Consume the lexical proofs before resuming access to their owners.
            let _ = (process, zero, table);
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
                            // Finish consumes the session, so failure cannot
                            // preserve this transaction for another retry.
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
        // Consume the lexical proofs before resuming access to their owners.
        let _ = (process, zero, table);
        Ok(outcome)
    }

    pub(crate) fn advance_resident_ets_source_detach(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        request: &dreamvm_interp::ResidentEtsRequest,
        source: dreamvm_interp::ResidentEtsDetachSource,
    ) -> Result<RunningResidentEtsDetachOutcome, RunningResidentEtsDetachFailure> {
        let Self { scope, plan } = self;
        let RootScope {
            process,
            execution,
            table,
        } = scope;
        let ProcessRootScope { process } = process;
        let ExecutionRoots::Running {
            interp,
            parked,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("a ETS detach requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent, parked.as_deref()),
            "a ETS detach retains its complete running root plan"
        );

        if !interp
            .ets_source_detach_installed(request, source)
            .map_err(RunningResidentEtsDetachFailure::Request)?
        {
            interp
                .start_ets_source_detach(request, source, heap_scope, term_lease)
                .map_err(RunningResidentEtsDetachFailure::Request)?
                .map_err(|failure| RunningResidentEtsDetachFailure::Source {
                    retry_safe: cohort_detach_allocation_failure(&failure),
                    failure,
                    work_charged: 0,
                })?;
            // Consume the lexical proofs before resuming access to their owners.
            let _ = (process, zero, table);
            return Ok(RunningResidentEtsDetachOutcome::Retry { work_charged: 0 });
        }

        let refresh_work = interp
            .with_ets_source_detach_mut(request, |detach| {
                heap_scope.refresh_owned_term_cohort_detach_after_collection(term_lease, detach)
            })
            .map_err(RunningResidentEtsDetachFailure::Request)?
            .map_err(|failure| RunningResidentEtsDetachFailure::Source {
                retry_safe: cohort_detach_allocation_failure(&failure),
                failure,
                work_charged: 0,
            })?;
        let progress = interp
            .with_ets_source_detach_mut(request, |detach| {
                heap_scope.advance_owned_term_cohort_detach(term_lease, detach)
            })
            .map_err(RunningResidentEtsDetachFailure::Request)?
            .map_err(|failure| RunningResidentEtsDetachFailure::Source {
                retry_safe: cohort_detach_allocation_failure(&failure),
                failure,
                work_charged: refresh_work,
            })?;
        let charged = |work| {
            refresh_work
                .checked_add(work)
                .expect("ETS detach charge fits usize")
        };
        let outcome = match progress {
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::Pending { work_charged }
            | dreamvm_gc::ProcessOwnedTermCohortDetachProgress::NeedEntryAllocation {
                work_charged,
            } => RunningResidentEtsDetachOutcome::Retry {
                work_charged: charged(work_charged),
            },
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::NeedCapacity {
                work_charged,
                need,
            } => {
                interp
                    .with_ets_source_detach_mut(request, |detach| {
                        heap_scope.reserve_owned_term_cohort_detach_capacity(detach, need)
                    })
                    .map_err(RunningResidentEtsDetachFailure::Request)?
                    .map_err(|failure| RunningResidentEtsDetachFailure::Source {
                        retry_safe: cohort_detach_allocation_failure(&failure),
                        failure,
                        work_charged: charged(work_charged),
                    })?;
                RunningResidentEtsDetachOutcome::Retry {
                    work_charged: charged(work_charged),
                }
            }
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::NeedResidentSemanticRoot {
                work_charged,
                need,
                placeholder_prepared,
            } => {
                interp
                    .with_ets_source_detach_mut(request, |detach| {
                        if placeholder_prepared {
                            heap_scope.fulfill_owned_term_cohort_detach_semantic_root(
                                term_lease, detach, &need,
                            )
                        } else {
                            heap_scope.prepare_owned_term_cohort_detach_semantic_root(detach, &need)
                        }
                    })
                    .map_err(RunningResidentEtsDetachFailure::Request)?
                    .map_err(|failure| RunningResidentEtsDetachFailure::Source {
                        retry_safe: cohort_detach_allocation_failure(&failure),
                        failure,
                        work_charged: charged(work_charged),
                    })?;
                RunningResidentEtsDetachOutcome::Retry {
                    work_charged: charged(work_charged),
                }
            }
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::Ready { work_charged } => {
                let detach = interp
                    .take_ets_source_detach(request)
                    .map_err(RunningResidentEtsDetachFailure::Request)?;
                let cohort = heap_scope
                    .finish_owned_term_cohort_detach(term_lease, detach)
                    .map_err(|failure| RunningResidentEtsDetachFailure::Source {
                        // Finish consumes the session, so failure cannot
                        // preserve this transaction for another retry.
                        retry_safe: false,
                        failure,
                        work_charged: charged(work_charged),
                    })?;
                if let Err(failure) = interp.finish_ets_source_detach(request, source, cohort) {
                    return Err(RunningResidentEtsDetachFailure::Request(failure));
                }
                RunningResidentEtsDetachOutcome::SourcesReady {
                    work_charged: charged(work_charged),
                }
            }
        };
        // Consume the lexical proofs before resuming access to their owners.
        let _ = (process, zero, table);
        Ok(outcome)
    }

    pub(crate) fn advance_resident_direct_port_source_detach(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        request: &dreamvm_interp::ResidentPortSettlementRequest,
        argument: usize,
    ) -> Result<RunningResidentDirectPortDetachOutcome, RunningResidentDirectPortDetachFailure>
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
            parked,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("a direct port detach requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent, parked.as_deref()),
            "a direct port detach retains its complete running root plan"
        );

        if !interp
            .direct_port_source_installed(request, argument)
            .map_err(RunningResidentDirectPortDetachFailure::Request)?
        {
            interp
                .start_direct_port_source_detach(request, argument, heap_scope, term_lease)
                .map_err(RunningResidentDirectPortDetachFailure::Request)?
                .map_err(|failure| RunningResidentDirectPortDetachFailure::Source {
                    retry_safe: cohort_detach_allocation_failure(&failure),
                    failure,
                    work_charged: 0,
                })?;
            // Consume the lexical proofs before resuming access to their owners.
            let _ = (process, zero, table);
            return Ok(RunningResidentDirectPortDetachOutcome::Retry { work_charged: 0 });
        }

        let refresh_work = interp
            .with_direct_port_source_detach_mut(request, |detach| {
                heap_scope.refresh_owned_term_cohort_detach_after_collection(term_lease, detach)
            })
            .map_err(RunningResidentDirectPortDetachFailure::Request)?
            .map_err(|failure| RunningResidentDirectPortDetachFailure::Source {
                retry_safe: cohort_detach_allocation_failure(&failure),
                failure,
                work_charged: 0,
            })?;
        let progress = interp
            .with_direct_port_source_detach_mut(request, |detach| {
                heap_scope.advance_owned_term_cohort_detach(term_lease, detach)
            })
            .map_err(RunningResidentDirectPortDetachFailure::Request)?
            .map_err(|failure| RunningResidentDirectPortDetachFailure::Source {
                retry_safe: cohort_detach_allocation_failure(&failure),
                failure,
                work_charged: refresh_work,
            })?;
        let charged = |work| {
            refresh_work
                .checked_add(work)
                .expect("direct port detach charge fits usize")
        };
        let outcome = match progress {
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::Pending { work_charged }
            | dreamvm_gc::ProcessOwnedTermCohortDetachProgress::NeedEntryAllocation {
                work_charged,
            } => RunningResidentDirectPortDetachOutcome::Retry {
                work_charged: charged(work_charged),
            },
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::NeedCapacity {
                work_charged,
                need,
            } => {
                interp
                    .with_direct_port_source_detach_mut(request, |detach| {
                        heap_scope.reserve_owned_term_cohort_detach_capacity(detach, need)
                    })
                    .map_err(RunningResidentDirectPortDetachFailure::Request)?
                    .map_err(|failure| RunningResidentDirectPortDetachFailure::Source {
                        retry_safe: cohort_detach_allocation_failure(&failure),
                        failure,
                        work_charged: charged(work_charged),
                    })?;
                RunningResidentDirectPortDetachOutcome::Retry {
                    work_charged: charged(work_charged),
                }
            }
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::NeedResidentSemanticRoot {
                work_charged,
                need,
                placeholder_prepared,
            } => {
                interp
                    .with_direct_port_source_detach_mut(request, |detach| {
                        if placeholder_prepared {
                            heap_scope.fulfill_owned_term_cohort_detach_semantic_root(
                                term_lease, detach, &need,
                            )
                        } else {
                            heap_scope.prepare_owned_term_cohort_detach_semantic_root(detach, &need)
                        }
                    })
                    .map_err(RunningResidentDirectPortDetachFailure::Request)?
                    .map_err(|failure| RunningResidentDirectPortDetachFailure::Source {
                        retry_safe: cohort_detach_allocation_failure(&failure),
                        failure,
                        work_charged: charged(work_charged),
                    })?;
                RunningResidentDirectPortDetachOutcome::Retry {
                    work_charged: charged(work_charged),
                }
            }
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::Ready { work_charged } => {
                let detach = interp
                    .take_direct_port_source_detach(request)
                    .map_err(RunningResidentDirectPortDetachFailure::Request)?;
                let cohort = heap_scope
                    .finish_owned_term_cohort_detach(term_lease, detach)
                    .map_err(|failure| RunningResidentDirectPortDetachFailure::Source {
                        // Finish consumes the session, so failure cannot
                        // preserve this transaction for another retry.
                        retry_safe: false,
                        failure,
                        work_charged: charged(work_charged),
                    })?;
                if let Err(failure) = interp.finish_direct_port_source_detach(request, cohort) {
                    return Err(RunningResidentDirectPortDetachFailure::Request(failure));
                }
                RunningResidentDirectPortDetachOutcome::SourcesReady {
                    work_charged: charged(work_charged),
                }
            }
        };
        // Consume the lexical proofs before resuming access to their owners.
        let _ = (process, zero, table);
        Ok(outcome)
    }

    pub(crate) fn advance_resident_completed_return_source_detach(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        RunningResidentCompletedReturnDetachOutcome,
        RunningResidentCompletedReturnDetachFailure,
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
            parked,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("a completed return detach requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent, parked.as_deref()),
            "a completed return detach retains its complete running root plan"
        );

        if !interp
            .completed_return_source_installed()
            .map_err(RunningResidentCompletedReturnDetachFailure::Request)?
        {
            interp
                .start_completed_return_source_detach(heap_scope, term_lease)
                .map_err(RunningResidentCompletedReturnDetachFailure::Request)?
                .map_err(
                    |failure| RunningResidentCompletedReturnDetachFailure::Source {
                        retry_safe: cohort_detach_allocation_failure(&failure),
                        failure,
                        work_charged: 0,
                    },
                )?;
            // Consume the lexical proofs before resuming access to their owners.
            let _ = (process, zero, table);
            return Ok(RunningResidentCompletedReturnDetachOutcome::Retry { work_charged: 0 });
        }

        let refresh_work = interp
            .with_completed_return_source_detach_mut(|detach| {
                heap_scope.refresh_owned_term_cohort_detach_after_collection(term_lease, detach)
            })
            .map_err(RunningResidentCompletedReturnDetachFailure::Request)?
            .map_err(
                |failure| RunningResidentCompletedReturnDetachFailure::Source {
                    retry_safe: cohort_detach_allocation_failure(&failure),
                    failure,
                    work_charged: 0,
                },
            )?;
        let progress = interp
            .with_completed_return_source_detach_mut(|detach| {
                heap_scope.advance_owned_term_cohort_detach(term_lease, detach)
            })
            .map_err(RunningResidentCompletedReturnDetachFailure::Request)?
            .map_err(
                |failure| RunningResidentCompletedReturnDetachFailure::Source {
                    retry_safe: cohort_detach_allocation_failure(&failure),
                    failure,
                    work_charged: refresh_work,
                },
            )?;
        let charged = |work| {
            refresh_work
                .checked_add(work)
                .expect("completed return detach charge fits usize")
        };
        let outcome = match progress {
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::Pending { work_charged }
            | dreamvm_gc::ProcessOwnedTermCohortDetachProgress::NeedEntryAllocation {
                work_charged,
            } => RunningResidentCompletedReturnDetachOutcome::Retry {
                work_charged: charged(work_charged),
            },
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::NeedCapacity {
                work_charged,
                need,
            } => {
                interp
                    .with_completed_return_source_detach_mut(|detach| {
                        heap_scope.reserve_owned_term_cohort_detach_capacity(detach, need)
                    })
                    .map_err(RunningResidentCompletedReturnDetachFailure::Request)?
                    .map_err(
                        |failure| RunningResidentCompletedReturnDetachFailure::Source {
                            retry_safe: cohort_detach_allocation_failure(&failure),
                            failure,
                            work_charged: charged(work_charged),
                        },
                    )?;
                RunningResidentCompletedReturnDetachOutcome::Retry {
                    work_charged: charged(work_charged),
                }
            }
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::NeedResidentSemanticRoot {
                work_charged,
                need,
                placeholder_prepared,
            } => {
                interp
                    .with_completed_return_source_detach_mut(|detach| {
                        if placeholder_prepared {
                            heap_scope.fulfill_owned_term_cohort_detach_semantic_root(
                                term_lease, detach, &need,
                            )
                        } else {
                            heap_scope.prepare_owned_term_cohort_detach_semantic_root(detach, &need)
                        }
                    })
                    .map_err(RunningResidentCompletedReturnDetachFailure::Request)?
                    .map_err(
                        |failure| RunningResidentCompletedReturnDetachFailure::Source {
                            retry_safe: cohort_detach_allocation_failure(&failure),
                            failure,
                            work_charged: charged(work_charged),
                        },
                    )?;
                RunningResidentCompletedReturnDetachOutcome::Retry {
                    work_charged: charged(work_charged),
                }
            }
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::Ready { work_charged } => {
                let detach = interp
                    .take_completed_return_source_detach()
                    .map_err(RunningResidentCompletedReturnDetachFailure::Request)?;
                let cohort = heap_scope
                    .finish_owned_term_cohort_detach(term_lease, detach)
                    .map_err(
                        |failure| RunningResidentCompletedReturnDetachFailure::Source {
                            // Finish consumes the session, so failure cannot
                            // preserve this transaction for another retry.
                            retry_safe: false,
                            failure,
                            work_charged: charged(work_charged),
                        },
                    )?;
                if let Err(failure) = interp.finish_completed_return_source_detach(cohort) {
                    return Err(RunningResidentCompletedReturnDetachFailure::Request(
                        failure,
                    ));
                }
                RunningResidentCompletedReturnDetachOutcome::SourcesReady {
                    work_charged: charged(work_charged),
                }
            }
        };
        // Consume the lexical proofs before resuming access to their owners.
        let _ = (process, zero, table);
        Ok(outcome)
    }

    /// Advance the original notification target under the complete call inventory.
    pub(crate) fn advance_resident_init_notification_detach(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        request: &dreamvm_interp::ResidentStatelessBifRequest,
    ) -> Result<
        RunningResidentInitNotificationDetachOutcome,
        RunningResidentInitNotificationDetachFailure,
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
            parked,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("a init notification detach requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent, parked.as_deref()),
            "a init notification detach retains its complete running root plan"
        );

        if !interp
            .resident_init_notification_detach_installed(request)
            .map_err(RunningResidentInitNotificationDetachFailure::Request)?
        {
            interp
                .start_resident_init_notification_detach(request, heap_scope, term_lease)
                .map_err(RunningResidentInitNotificationDetachFailure::Request)?
                .map_err(
                    |failure| RunningResidentInitNotificationDetachFailure::Source {
                        retry_safe: cohort_detach_allocation_failure(&failure),
                        failure,
                        work_charged: 0,
                    },
                )?;
            // Consume the lexical proofs before resuming access to their owners.
            let _ = (process, zero, table);
            return Ok(RunningResidentInitNotificationDetachOutcome::Retry { work_charged: 0 });
        }

        let refresh_work = interp
            .with_resident_init_notification_detach_mut(request, |detach| {
                heap_scope.refresh_owned_term_cohort_detach_after_collection(term_lease, detach)
            })
            .map_err(RunningResidentInitNotificationDetachFailure::Request)?
            .map_err(
                |failure| RunningResidentInitNotificationDetachFailure::Source {
                    retry_safe: cohort_detach_allocation_failure(&failure),
                    failure,
                    work_charged: 0,
                },
            )?;
        let progress = interp
            .with_resident_init_notification_detach_mut(request, |detach| {
                heap_scope.advance_owned_term_cohort_detach(term_lease, detach)
            })
            .map_err(RunningResidentInitNotificationDetachFailure::Request)?
            .map_err(
                |failure| RunningResidentInitNotificationDetachFailure::Source {
                    retry_safe: cohort_detach_allocation_failure(&failure),
                    failure,
                    work_charged: refresh_work,
                },
            )?;
        let charged = |work| {
            refresh_work
                .checked_add(work)
                .expect("init notification detach charge fits usize")
        };
        let outcome = match progress {
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::Pending { work_charged }
            | dreamvm_gc::ProcessOwnedTermCohortDetachProgress::NeedEntryAllocation {
                work_charged,
            } => RunningResidentInitNotificationDetachOutcome::Retry {
                work_charged: charged(work_charged),
            },
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::NeedCapacity {
                work_charged,
                need,
            } => {
                interp
                    .with_resident_init_notification_detach_mut(request, |detach| {
                        heap_scope.reserve_owned_term_cohort_detach_capacity(detach, need)
                    })
                    .map_err(RunningResidentInitNotificationDetachFailure::Request)?
                    .map_err(
                        |failure| RunningResidentInitNotificationDetachFailure::Source {
                            retry_safe: cohort_detach_allocation_failure(&failure),
                            failure,
                            work_charged: charged(work_charged),
                        },
                    )?;
                RunningResidentInitNotificationDetachOutcome::Retry {
                    work_charged: charged(work_charged),
                }
            }
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::NeedResidentSemanticRoot {
                work_charged,
                need,
                placeholder_prepared,
            } => {
                interp
                    .with_resident_init_notification_detach_mut(request, |detach| {
                        if placeholder_prepared {
                            heap_scope.fulfill_owned_term_cohort_detach_semantic_root(
                                term_lease, detach, &need,
                            )
                        } else {
                            heap_scope.prepare_owned_term_cohort_detach_semantic_root(detach, &need)
                        }
                    })
                    .map_err(RunningResidentInitNotificationDetachFailure::Request)?
                    .map_err(
                        |failure| RunningResidentInitNotificationDetachFailure::Source {
                            retry_safe: cohort_detach_allocation_failure(&failure),
                            failure,
                            work_charged: charged(work_charged),
                        },
                    )?;
                RunningResidentInitNotificationDetachOutcome::Retry {
                    work_charged: charged(work_charged),
                }
            }
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::Ready { work_charged } => {
                let detach = interp
                    .take_resident_init_notification_detach(request)
                    .map_err(RunningResidentInitNotificationDetachFailure::Request)?;
                let cohort = heap_scope
                    .finish_owned_term_cohort_detach(term_lease, detach)
                    .map_err(
                        |failure| RunningResidentInitNotificationDetachFailure::Source {
                            // Finish consumes the session, so failure cannot
                            // preserve this transaction for another retry.
                            retry_safe: false,
                            failure,
                            work_charged: charged(work_charged),
                        },
                    )?;
                if let Err(failure) =
                    interp.finish_resident_init_notification_detach(request, cohort)
                {
                    return Err(RunningResidentInitNotificationDetachFailure::Request(
                        failure,
                    ));
                }
                RunningResidentInitNotificationDetachOutcome::SourcesReady {
                    work_charged: charged(work_charged),
                }
            }
        };
        // Consume the lexical proofs before resuming access to their owners.
        let _ = (process, zero, table);
        Ok(outcome)
    }

    /// Advance one selected match-spec test source without argument replay.
    pub(crate) fn advance_selected_match_spec_detach(
        self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        term_lease: &dreamvm_term::SchedulerTermLease,
        request: &dreamvm_interp::SelectedMatchSpecSourceRequest,
    ) -> Result<RunningSelectedTracePatternDetachOutcome, RunningSelectedMatchSpecDetachFailure>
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
            parked,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("a match-spec test detach requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent, parked.as_deref()),
            "a match-spec test detach retains its complete running root plan"
        );

        if !interp
            .selected_match_spec_detach_installed(request)
            .map_err(RunningSelectedMatchSpecDetachFailure::Request)?
        {
            interp
                .start_selected_match_spec_detach(request, heap_scope, term_lease)
                .map_err(RunningSelectedMatchSpecDetachFailure::Request)?
                .map_err(|failure| RunningSelectedMatchSpecDetachFailure::Source {
                    retry_safe: cohort_detach_allocation_failure(&failure),
                    failure,
                    work_charged: 0,
                })?;
            // Consume the lexical proofs before resuming access to their owners.
            let _ = (process, zero, table);
            return Ok(RunningSelectedTracePatternDetachOutcome::Retry { work_charged: 0 });
        }

        let refresh_work = interp
            .with_selected_match_spec_detach_mut(request, |detach| {
                heap_scope.refresh_owned_term_cohort_detach_after_collection(term_lease, detach)
            })
            .map_err(RunningSelectedMatchSpecDetachFailure::Request)?
            .map_err(|failure| RunningSelectedMatchSpecDetachFailure::Source {
                retry_safe: cohort_detach_allocation_failure(&failure),
                failure,
                work_charged: 0,
            })?;
        let progress = interp
            .with_selected_match_spec_detach_mut(request, |detach| {
                heap_scope.advance_owned_term_cohort_detach(term_lease, detach)
            })
            .map_err(RunningSelectedMatchSpecDetachFailure::Request)?
            .map_err(|failure| RunningSelectedMatchSpecDetachFailure::Source {
                retry_safe: cohort_detach_allocation_failure(&failure),
                failure,
                work_charged: refresh_work,
            })?;
        let charged = |work| {
            refresh_work
                .checked_add(work)
                .expect("match-spec test detach charge fits usize")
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
                    .with_selected_match_spec_detach_mut(request, |detach| {
                        heap_scope.reserve_owned_term_cohort_detach_capacity(detach, need)
                    })
                    .map_err(RunningSelectedMatchSpecDetachFailure::Request)?
                    .map_err(|failure| RunningSelectedMatchSpecDetachFailure::Source {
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
                    .with_selected_match_spec_detach_mut(request, |detach| {
                        if placeholder_prepared {
                            heap_scope.fulfill_owned_term_cohort_detach_semantic_root(
                                term_lease, detach, &need,
                            )
                        } else {
                            heap_scope.prepare_owned_term_cohort_detach_semantic_root(detach, &need)
                        }
                    })
                    .map_err(RunningSelectedMatchSpecDetachFailure::Request)?
                    .map_err(|failure| RunningSelectedMatchSpecDetachFailure::Source {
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
                    .take_selected_match_spec_detach(request)
                    .map_err(RunningSelectedMatchSpecDetachFailure::Request)?;
                let cohort = heap_scope
                    .finish_owned_term_cohort_detach(term_lease, detach)
                    .map_err(|failure| RunningSelectedMatchSpecDetachFailure::Source {
                        retry_safe: false,
                        failure,
                        work_charged: charged(work_charged),
                    })?;
                if let Err((failure, cohort)) =
                    interp.finish_selected_match_spec_detach(request, cohort)
                {
                    drop(cohort);
                    return Err(RunningSelectedMatchSpecDetachFailure::Request(failure));
                }
                RunningSelectedTracePatternDetachOutcome::SourceReady {
                    work_charged: charged(work_charged),
                }
            }
        };
        // Consume the lexical proofs before resuming access to their owners.
        let _ = (process, zero, table);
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
            parked,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("a trace-pattern detach requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent, parked.as_deref()),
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
            // Consume the lexical proofs before resuming access to their owners.
            let _ = (process, zero, table);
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
        // Consume the lexical proofs before resuming access to their owners.
        let _ = (process, zero, table);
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
            parked,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("a call-trace source detach requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent, parked.as_deref()),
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
            // Consume the lexical proofs before resuming access to their owners.
            let _ = (process, zero, table);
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
        // Consume the lexical proofs before resuming access to their owners.
        let _ = (process, zero, table);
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
            parked,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("a runtime debugger send requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent, parked.as_deref()),
            "a runtime debugger send retains its complete running root plan"
        );
        let message = interp
            .runtime_debugger_send_message_word(request)
            .map_err(RunningResidentSendPreparationFailure::Request)?;
        let result = term_context
            .prepare_exact_resident_nif_send_sources(term_lease, message, ordinary_trace_count)
            .map_err(RunningResidentSendPreparationFailure::Source);
        // Consume the lexical proofs before resuming access to their owners.
        let _ = (process, zero, table);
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
            parked,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("a selected native send requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent, parked.as_deref()),
            "a selected native send retains its complete running root plan"
        );
        let result = term_context
            .prepare_owned_resident_send_sources(process, term_lease, source, ordinary_trace_count)
            .map_err(|failure| {
                let (source, failure) = failure.into_parts();
                RunningResidentOwnedSendPreparationFailure { source, failure }
            });
        // Consume the lexical proofs before resuming access to their owners.
        let _ = (zero, table);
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
            parked,
            x_extent,
            y_extent,
            zero,
        } = execution
        else {
            unreachable!("a selected runtime NIF send requires a running inventory")
        };
        assert_eq!(
            plan,
            RootCountPlan::running(process, interp, x_extent, y_extent, parked.as_deref()),
            "a selected runtime NIF send retains its complete running root plan"
        );
        let result = term_context
            .prepare_owned_resident_nif_send_sources(source, ordinary_trace_count)
            .map_err(|failure| {
                let (source, failure) = failure.into_parts();
                RunningResidentOwnedSendPreparationFailure { source, failure }
            });
        // Consume the lexical proofs before resuming access to their owners.
        let _ = (process, zero, table);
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
    fn category_global_ordinal(&self, category: RootCategory, ordinal: usize) -> Option<usize> {
        let range = self.ranges.ranges[category.index()];
        (ordinal < range.len).then(|| range.start + ordinal)
    }

    /// Admit and seal one selected inventory through the heap's narrow
    /// owner-bound validator.
    pub(crate) fn admit(
        scope: RootScope<'roots>,
        plan: RootCountPlan,
        admission: &mut ProcessRegionRootAdmission<'_>,
    ) -> Result<Self, RootInventoryAdmissionError> {
        Self::admit_with_literal_messages(scope, plan, admission, false)
    }

    fn admit_with_literal_messages(
        scope: RootScope<'roots>,
        plan: RootCountPlan,
        admission: &mut ProcessRegionRootAdmission<'_>,
        capture_message_carriers: bool,
    ) -> Result<Self, RootInventoryAdmissionError> {
        let (lifecycle, x_extent, y_extent) = scope.metadata();
        let argument_register_count = scope.argument_register_prefix();
        let additional_argument_register = scope.additional_argument_register();
        let stack_semantic_words = scope.otp_stack_scan_words();
        let retain_off_heap_messages = scope.process.process.flags.message_queue_data_off_heap;
        if capture_message_carriers && plan.inbox_roots != 0 {
            scope
                .process
                .process
                .inbox
                .try_reserve_literal_message_fragment_state()
                .map_err(|_| RootInventoryAdmissionError::Allocation)?;
        }
        let (mbuf_fragment_count, matched_fragment_count) =
            scope.process.process.literal_area_fragment_span_counts();
        let mut literal_area_fragment_roots = LiteralAreaFragmentRoots::new(mbuf_fragment_count)?;
        let mut literal_message_carriers = if capture_message_carriers {
            let mut carriers = AllocatorVec::new_in(capture_allocator());
            carriers
                .try_reserve_exact(plan.inbox_roots)
                .map_err(|_| RootInventoryAdmissionError::Allocation)?;
            Some(carriers)
        } else {
            None
        };
        let mut seal = RootCategorySeal::new(plan)?;
        let mut sink = ExecutionWordAdmissionSink {
            seal: &mut seal,
            admission,
            ordinals: [0; RootCategory::COUNT],
            error: None,
        };
        let zero_roots = visit_scope::<false>(
            scope,
            &mut sink,
            &mut literal_area_fragment_roots,
            &mut literal_message_carriers,
        );
        if let Some(error) = sink.error {
            return Err(error);
        }
        literal_area_fragment_roots.finish();
        let captured_message_fragments = literal_message_carriers.as_ref().map_or(0, |carriers| {
            carriers
                .iter()
                .filter(|carrier| *carrier.fragment_words != 0 || carrier.source.is_some())
                .count()
        });
        assert_eq!(
            literal_area_fragment_roots.mbuf.len() + captured_message_fragments,
            mbuf_fragment_count,
            "the exact queued-fragment census matches its mutable custody walk"
        );
        assert_eq!(
            zero_roots.process.complete.matched_fragment_count(),
            matched_fragment_count,
            "the retained matched-fragment authority matches its owner census"
        );
        let zero_categories = zero_roots.categories();
        let verified = seal.finish(lifecycle, x_extent, y_extent, zero_categories)?;
        let (adapter, ranges, report) = CollectorRootsetAdapter::from_verified(verified);
        let mut heap_root_placements =
            None::<AllocatorVec<dreamvm_term::RegionSetHeapRootPlacement, OriginAllocator>>;
        for fragment in &mut literal_area_fragment_roots.mbuf {
            use dreamvm_gc::ProcessRegionQueuedFragmentKind as Kind;
            let (payload_category, label_category) = match fragment.kind {
                Kind::Message => (RootCategory::InboxMessage, RootCategory::InboxSeqTraceLabel),
                Kind::AliasSignal => (
                    RootCategory::InboxSignalAliasMessage,
                    RootCategory::InboxSignalAliasSeqTraceLabel,
                ),
                Kind::DeferredSignal => (
                    RootCategory::DeferredMessage,
                    RootCategory::InboxSignalSeqTraceLabel,
                ),
                Kind::FoldedAliasSignal => (
                    RootCategory::ResidentSignalFold,
                    RootCategory::ResidentSignalFold,
                ),
            };
            let payloads = ranges.ranges[payload_category.index()];
            assert!(fragment.payload_root_ordinal < payloads.len);
            fragment.payload_root_ordinal += payloads.start;
            if let Some(label) = &mut fragment.label_root_ordinal {
                let labels = ranges.ranges[label_category.index()];
                assert!(*label < labels.len);
                *label += labels.start;
            }
            let retained = fragment.kind != dreamvm_gc::ProcessRegionQueuedFragmentKind::Message
                || (retain_off_heap_messages && fragment.off_heap);
            if heap_root_placements.is_none() {
                let mut placements = AllocatorVec::new_in(capture_allocator());
                placements
                    .try_reserve_exact(adapter.roots.len())
                    .map_err(|_| RootInventoryAdmissionError::Allocation)?;
                placements.resize(
                    adapter.roots.len(),
                    dreamvm_term::RegionSetHeapRootPlacement::Ordinary,
                );
                heap_root_placements = Some(placements);
            }
            let placements = heap_root_placements
                .as_mut()
                .expect("attached fragments have root placements");
            let placement = if retained {
                dreamvm_term::RegionSetHeapRootPlacement::OffHeap
            } else {
                dreamvm_term::RegionSetHeapRootPlacement::OnHeapFragment
            };
            placements[fragment.payload_root_ordinal] = placement;
            if let Some(label) = fragment.label_root_ordinal {
                placements[label] = placement;
            }
        }

        #[cfg(not(feature = "test-observability"))]
        let _ = report;
        Ok(Self {
            adapter,
            _zero_roots: zero_roots,
            ranges,
            argument_register_count,
            additional_argument_register,
            stack_semantic_words,
            literal_area_fragment_roots,
            retain_off_heap_messages,
            heap_root_placements,
            literal_message_carriers,
            #[cfg(feature = "test-observability")]
            report,
        })
    }

    #[cfg(feature = "test-observability")]
    pub(crate) fn verified_report(&self) -> RootReport {
        self.report
    }

    /// Translate the actual Inbox message cohorts into this admitted inventory.
    /// Payload and live-label categories are independently sealed; their words
    /// need not be adjacent for one original message.
    pub(crate) fn qualify_message_root_cohorts(&self, cohorts: &mut [(usize, Option<usize>)]) {
        let messages = self.ranges.ranges[RootCategory::InboxMessage.index()];
        let labels = self.ranges.ranges[RootCategory::InboxSeqTraceLabel.index()];
        assert_eq!(
            cohorts.len(),
            messages.len,
            "the original message traversal covers its verified category"
        );
        let mut label_count = 0usize;
        for (ordinal, (payload, label)) in cohorts.iter_mut().enumerate() {
            assert_eq!(
                *payload, ordinal,
                "payload ordinals follow the original Inbox traversal"
            );
            *payload = self
                .category_global_ordinal(RootCategory::InboxMessage, ordinal)
                .expect("the sealed message category contains this original payload");
            if let Some(label) = label {
                assert_eq!(
                    *label, label_count,
                    "live labels follow the original Inbox traversal"
                );
                *label = self
                    .category_global_ordinal(RootCategory::InboxSeqTraceLabel, label_count)
                    .expect("the sealed trace-label category contains this original label");
                label_count += 1;
            }
        }
        assert_eq!(
            label_count, labels.len,
            "the original message traversal covers every verified live label"
        );
    }

    /// Bind one original message candidate only when its copy needs the
    /// complete-root growth path. Fitting copies use their current source loan.
    pub(crate) fn message_term_build_root_map(
        &self,
        payload_ordinal: usize,
        label_ordinal: Option<usize>,
    ) -> Result<TermBuildRootMap, MessageTermBuildRootMapRejection> {
        let payload = self
            .category_global_ordinal(RootCategory::InboxMessage, payload_ordinal)
            .ok_or(MessageTermBuildRootMapRejection::OrdinalOutOfRange)?;
        let label = label_ordinal
            .map(|ordinal| {
                self.category_global_ordinal(RootCategory::InboxSeqTraceLabel, ordinal)
                    .ok_or(MessageTermBuildRootMapRejection::OrdinalOutOfRange)
            })
            .transpose()?;
        let mut ordinals = Vec::new();
        ordinals
            .try_reserve_exact(1 + usize::from(label.is_some()))
            .map_err(|_| MessageTermBuildRootMapRejection::Allocation)?;
        ordinals.push(payload);
        ordinals.extend(label);
        TermBuildRootMap::from_complete_inventory_ordinals(
            self.adapter.roots.len(),
            ordinals.into_boxed_slice(),
        )
        .map_err(MessageTermBuildRootMapRejection::Map)
    }

    /// Convert the original message inventory into the still-live portion of
    /// one release signal's frozen lane prefixes.
    pub(crate) fn qualify_retired_literal_message_roots(
        &self,
        rows: &mut [(
            dreamvm_term::RegionSetLiteralMessageLane,
            dreamvm_term::RegionSetLiteralMessageOrdinal,
            usize,
            Option<usize>,
            usize,
        )],
        frontier: [Option<dreamvm_term::RegionSetLiteralMessageOrdinal>; 3],
        cursors: [Option<dreamvm_term::RegionSetLiteralMessageOrdinal>; 3],
    ) -> Result<Vec<dreamvm_term::RegionSetLiteralMessageRoots>, RootInventoryAdmissionError> {
        rows.sort_unstable_by_key(|row| {
            let lane = match row.0 {
                dreamvm_term::RegionSetLiteralMessageLane::SameOwner => 0,
                dreamvm_term::RegionSetLiteralMessageLane::Priority => 1,
                dreamvm_term::RegionSetLiteralMessageLane::Ordinary => 2,
            };
            (lane, row.1)
        });
        let mut cohorts = Vec::new();
        cohorts
            .try_reserve_exact(rows.len())
            .map_err(|_| RootInventoryAdmissionError::Allocation)?;
        cohorts.extend(rows.iter().map(|row| (row.2, row.3)));
        self.qualify_message_root_cohorts(&mut cohorts);

        let selected_count = rows
            .iter()
            .filter(|row| {
                let lane = match row.0 {
                    dreamvm_term::RegionSetLiteralMessageLane::SameOwner => 0,
                    dreamvm_term::RegionSetLiteralMessageLane::Priority => 1,
                    dreamvm_term::RegionSetLiteralMessageLane::Ordinary => 2,
                };
                frontier[lane].is_some_and(|cutoff| row.1.sequence() <= cutoff.sequence())
                    && cursors[lane].is_none_or(|cursor| row.1 > cursor)
            })
            .count();
        let mut selected = Vec::new();
        selected
            .try_reserve_exact(selected_count)
            .map_err(|_| RootInventoryAdmissionError::Allocation)?;
        for (row, (payload, label)) in rows.iter().zip(cohorts) {
            let lane_index = match row.0 {
                dreamvm_term::RegionSetLiteralMessageLane::SameOwner => 0,
                dreamvm_term::RegionSetLiteralMessageLane::Priority => 1,
                dreamvm_term::RegionSetLiteralMessageLane::Ordinary => 2,
            };
            if frontier[lane_index].is_some_and(|cutoff| row.1.sequence() <= cutoff.sequence())
                && cursors[lane_index].is_none_or(|cursor| row.1 > cursor)
            {
                selected.push(dreamvm_term::RegionSetLiteralMessageRoots::new(
                    row.0, row.1, payload, label, row.4,
                ));
            }
        }
        Ok(selected)
    }

    /// Return the verified contiguous range containing every queued message
    /// root and queued sequence-trace label root.
    ///
    /// The category seal reserves these two categories as one aggregate and
    /// verifies every slot before this inventory exists. This projection adds
    /// no second traversal or independently minted root authority.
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
    pub(crate) fn into_process_region_install_parts(
        self,
    ) -> (Rootset<'roots>, RetainedZeroRoots<'roots>) {
        let (mut roots, zero_roots, refresh) = self.into_process_region_collection_parts();
        roots.retain_post_rewrite(refresh);
        (roots, zero_roots)
    }

    /// Consume one admitted inventory for selected RegionSet collection.
    ///
    /// The post-rewrite operation is derived from the same verified category
    /// ranges as the rootset. It retains only the purpose-private semantic
    /// workspace borrow and logical holder geometry until the collector has
    /// rewritten every slot.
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
            argument_register_count: _,
            additional_argument_register: _,
            stack_semantic_words: _,
            literal_area_fragment_roots,
            retain_off_heap_messages,
            heap_root_placements,
            literal_message_carriers,
            #[cfg(feature = "test-observability")]
                report: _,
        } = self;
        let map_update_range = ranges.ranges[RootCategory::ResidentMapUpdate.index()];
        let mut post_collection = match _zero_roots.map_update_post_collection.take() {
            Some(authority) => ProcessRegionPostCollection::map_update_with_pending_point_roots(
                authority.update_generation,
                map_update_range.start,
                map_update_range.len,
                authority.roots_len,
                authority.semantic_roots_len,
                authority.pending_point_roots_len,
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
        let send_range = ranges.ranges[RootCategory::SelectedSendTrace.index()];
        let receive_range = ranges.ranges[RootCategory::SelectedReceiveTrace.index()];
        post_collection = post_collection.with_message_trace_semantic_pairs(
            _zero_roots
                .process
                .send_pair
                .take()
                .map(|pair| (send_range.start, send_range.len, pair)),
            _zero_roots
                .process
                .receive_pair
                .take()
                .map(|pair| (receive_range.start, receive_range.len, pair)),
        );
        let payload_range = ranges.ranges[RootCategory::InboxMessage.index()];
        let mut fragments = literal_area_fragment_roots.mbuf;
        fragments.retain(|fragment| {
            (retain_off_heap_messages && fragment.off_heap)
                || fragment.kind != dreamvm_gc::ProcessRegionQueuedFragmentKind::Message
        });
        post_collection = post_collection.with_queued_fragments(fragments, heap_root_placements);
        if let Some(carriers) = literal_message_carriers
            && !carriers.is_empty()
        {
            post_collection = post_collection.with_literal_message_carriers(
                carriers,
                _zero_roots
                    .process
                    .complete
                    .take_literal_message_fragment_accounting(),
                payload_range.start..payload_range.start + payload_range.len,
            );
        }
        (adapter.into_rootset(), _zero_roots, post_collection)
    }
}

fn visit_scope<'roots, const HEAP_BEARING_ONLY: bool>(
    scope: RootScope<'roots>,
    sink: &mut impl RootSink<'roots, RootWord>,
    literal_area_fragment_roots: &mut LiteralAreaFragmentRoots<'roots>,
    literal_message_carriers: &mut Option<
        AllocatorVec<dreamvm_gc::ProcessRegionLiteralMessageCarrier<'roots>, OriginAllocator>,
    >,
) -> RetainedZeroRoots<'roots> {
    let RootScope {
        process,
        execution,
        table,
    } = scope;

    let mut map_update_post_collection = None;

    let mut map_query_post_collection = None;

    let mut lexical_semantic_post_collection = None;

    let mut yielding_map_snapshot_post_collection = Vec::new();

    let mut yielding_semantic_pair_post_collection = None;
    let execution = match execution {
        ExecutionRoots::Running {
            interp,
            parked,
            x_extent,
            y_extent,
            zero,
        } => {
            let retained = visit_execution::<HEAP_BEARING_ONLY>(
                interp,
                ExecutionLifecycle::Running { x_extent, y_extent },
                sink,
            );

            {
                map_update_post_collection = retained.0;
                map_query_post_collection = retained.1;
                lexical_semantic_post_collection = retained.2;
                yielding_map_snapshot_post_collection = retained.3;
                yielding_semantic_pair_post_collection = retained.4;
            }

            visit_parked_apply_tasks::<HEAP_BEARING_ONLY>(parked, sink);
            ExecutionZeroRoots::Interpreter(zero)
        }
        ExecutionRoots::Hibernate0 {
            interp,
            parked,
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
            visit_parked_apply_tasks::<HEAP_BEARING_ONLY>(parked, sink);
            ExecutionZeroRoots::Interpreter(zero)
        }
        ExecutionRoots::Hibernate3 {
            interp,
            parked,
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
            visit_parked_apply_tasks::<HEAP_BEARING_ONLY>(parked, sink);
            ExecutionZeroRoots::Interpreter(zero)
        }
        ExecutionRoots::Taskless { native_owner } => ExecutionZeroRoots::Taskless(native_owner),

        ExecutionRoots::RustHost { native_owner } => ExecutionZeroRoots::RustHost(native_owner),
    };

    let process = visit_process(
        process,
        sink,
        literal_area_fragment_roots,
        literal_message_carriers,
    );
    RetainedZeroRoots {
        process,
        execution,
        table,

        map_update_post_collection,

        map_query_post_collection,

        lexical_semantic_post_collection,

        yielding_map_snapshot_post_collection,

        yielding_semantic_pair_post_collection,
    }
}

fn visit_parked_apply_tasks<'roots, const HEAP_BEARING_ONLY: bool>(
    mut parked: Option<&'roots mut crate::Task>,
    sink: &mut impl RootSink<'roots, RootWord>,
) {
    while let Some(task) = parked {
        let TaskGcRootParts {
            interp,
            parked_task,
            detached,
        } = task.split_gc_roots();
        detached.retain();
        interp.gc_root_authorities().into_public_call().retain();
        visit_parked_interpreter::<HEAP_BEARING_ONLY>(Some(interp), sink);
        parked = parked_task;
    }
}

fn visit_parked_interpreter<'roots, const HEAP_BEARING_ONLY: bool>(
    parked: Option<&'roots mut InterpreterProcess>,
    sink: &mut impl RootSink<'roots, RootWord>,
) {
    if let Some(parked) = parked {
        let (x_extent, y_extent) = parked.suspended_execution_root_extents();
        let retained = visit_execution::<HEAP_BEARING_ONLY>(
            parked,
            ExecutionLifecycle::Running { x_extent, y_extent },
            sink,
        );
        assert!(
            retained.0.is_none()
                && retained.1.is_none()
                && retained.2.is_none()
                && retained.3.is_empty()
                && retained.4.is_none(),
            "a parked caller bank has no pending semantic operation"
        );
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

    let mut map_update_post_collection = None;

    let mut map_query_post_collection = None;

    let mut lexical_semantic_post_collection = None;

    let mut yielding_map_snapshot_post_collection = Vec::new();

    let mut yielding_semantic_pair_post_collection = None;
    interp.visit_execution_roots_mut(
        lifecycle,
        |role, slot| {
            let category = match role {
                InterpreterExecutionRootRole::XRegister => RootCategory::XRegister,
                InterpreterExecutionRootRole::YStack => RootCategory::YStack,
                InterpreterExecutionRootRole::NativeIntegerX => RootCategory::NativeIntegerX,
                InterpreterExecutionRootRole::NativeIntegerY => RootCategory::NativeIntegerY,
                InterpreterExecutionRootRole::NativeIntegerParent => {
                    RootCategory::NativeIntegerParent
                }
                InterpreterExecutionRootRole::ProcessDictionaryBucket => {
                    RootCategory::ProcessDictionaryBucket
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
                InterpreterExecutionRootRole::ResidentMatchSpecTestSource => {
                    RootCategory::ResidentMatchSpecTestSource
                }
                InterpreterExecutionRootRole::ResidentLexicalSemantic => {
                    RootCategory::ResidentLexicalSemantic
                }
                InterpreterExecutionRootRole::ResidentNifInit => RootCategory::ResidentNifInit,
                InterpreterExecutionRootRole::ResidentEts => RootCategory::ResidentEts,
                InterpreterExecutionRootRole::ResidentPortSource => {
                    RootCategory::ResidentPortSource
                }
                InterpreterExecutionRootRole::ResidentCompletedReturn => {
                    RootCategory::ResidentCompletedReturn
                }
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
                InterpreterExecutionRootRole::XRegister
                    | InterpreterExecutionRootRole::YStack
                    | InterpreterExecutionRootRole::NativeIntegerX
                    | InterpreterExecutionRootRole::NativeIntegerY
                    | InterpreterExecutionRootRole::NativeIntegerParent
            ) || admit_execution_slot::<HEAP_BEARING_ONLY>(slot)
            {
                sink.root(category, slot);
            }
        },
        |update_generation, roots_len, semantic_roots_len, pending_point_roots_len, workspace| {
            assert!(
                map_update_post_collection.is_none(),
                "one interpreter owns at most one map-update workspace"
            );
            map_update_post_collection = Some(MapUpdatePostCollectionAuthority {
                update_generation,
                roots_len,
                semantic_roots_len,
                pending_point_roots_len,
                workspace,
            });
        },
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
    {
        let _ = (HEAP_BEARING_ONLY, slot);
        true
    }
}

fn visit_process<'roots>(
    process: ProcessRootScope<'roots>,
    sink: &mut impl RootSink<'roots, RootWord>,
    literal_area_fragment_roots: &mut LiteralAreaFragmentRoots<'roots>,
    literal_message_carriers: &mut Option<
        AllocatorVec<dreamvm_gc::ProcessRegionLiteralMessageCarrier<'roots>, OriginAllocator>,
    >,
) -> ProcessZeroRoots<'roots> {
    let mut send_pair = None;
    let mut receive_pair = None;
    let complete = process
        .process
        .visit_execution_roots_with_message_trace_pairs_and_literal_message_carriers_mut(
            |kind, slot| {
                let category = match kind {
                    ProcessExecutionRootKind::ProcessDictionaryBucket => {
                        RootCategory::ProcessDictionaryBucket
                    }
                    ProcessExecutionRootKind::ActiveSeqTraceLabel => {
                        RootCategory::ActiveSeqTraceLabel
                    }
                    ProcessExecutionRootKind::InboxMessage => RootCategory::InboxMessage,
                    ProcessExecutionRootKind::InboxSeqTraceLabel => {
                        RootCategory::InboxSeqTraceLabel
                    }
                    ProcessExecutionRootKind::InboxSignalExitReason => {
                        RootCategory::InboxSignalExitReason
                    }
                    ProcessExecutionRootKind::InboxSignalSeqTraceLabel => {
                        RootCategory::InboxSignalSeqTraceLabel
                    }
                    ProcessExecutionRootKind::InboxSignalDownTag => {
                        RootCategory::InboxSignalDownTag
                    }
                    ProcessExecutionRootKind::InboxSignalDownReason => {
                        RootCategory::InboxSignalDownReason
                    }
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
                    ProcessExecutionRootKind::ResidentSignalFold => {
                        RootCategory::ResidentSignalFold
                    }
                    ProcessExecutionRootKind::SelectedSendTrace => RootCategory::SelectedSendTrace,
                    ProcessExecutionRootKind::SelectedReceiveTrace => {
                        RootCategory::SelectedReceiveTrace
                    }
                };
                sink.root(category, slot);
            },
            |kind, generation, left, right, start, len, workspace| {
                let slot = match kind {
                    ProcessExecutionRootKind::SelectedSendTrace => &mut send_pair,
                    ProcessExecutionRootKind::SelectedReceiveTrace => &mut receive_pair,
                    _ => unreachable!("only original message banks retain message comparison work"),
                };
                assert!(
                    slot.is_none(),
                    "one original message bank retains one comparison"
                );
                *slot = Some(YieldingSemanticPairPostCollectionAuthority::new(
                    generation, left, right, start, len, workspace,
                ));
            },
            |carrier| {
                use dreamvm_gc::ProcessRegionQueuedFragmentKind as Kind;
                use dreamvm_process::InboxLiteralMessageCarrier as Carrier;
                match carrier {
                    Carrier::Message {
                        ordinal,
                        payload_root_index,
                        label_root_index,
                        fragment_span,
                        fragment_words,
                        data_mode,
                        ..
                    } => {
                        if let Some(carriers) = literal_message_carriers.as_mut() {
                            assert!(
                                carriers.len() < carriers.capacity(),
                                "CLA carrier seats are preadmitted"
                            );
                            carriers.push(dreamvm_gc::ProcessRegionLiteralMessageCarrier {
                                payload_root_ordinal: payload_root_index,
                                source: fragment_span,
                                fragment_words,
                                off_heap: data_mode.is_off_heap(),
                            });
                        } else if *fragment_words != 0 || fragment_span.is_some() {
                            literal_area_fragment_roots.retain(LiteralAreaFragmentRoot {
                                kind: Kind::Message,
                                source: fragment_span.as_mut(),
                                fragment_words: *fragment_words as usize,
                                message_ordinal: Some(ordinal),
                                payload_root_ordinal: payload_root_index,
                                label_root_ordinal: label_root_index,
                                off_heap: data_mode.is_off_heap(),
                            });
                        }
                    }
                    Carrier::AliasSignal {
                        payload_root_index,
                        label_root_index,
                        fragment_span,
                        fragment_words,
                        data_mode,
                        ..
                    } => {
                        if *fragment_words != 0 || fragment_span.is_some() {
                            literal_area_fragment_roots.retain(LiteralAreaFragmentRoot {
                                kind: Kind::AliasSignal,
                                source: fragment_span.as_mut(),
                                fragment_words: *fragment_words as usize,
                                message_ordinal: None,
                                payload_root_ordinal: payload_root_index,
                                label_root_ordinal: label_root_index,
                                off_heap: data_mode.is_off_heap(),
                            });
                        }
                    }
                    Carrier::DeferredSignal {
                        payload_root_index,
                        label_root_index,
                        fragment_span,
                        fragment_words,
                        data_mode,
                        ..
                    } => {
                        if *fragment_words != 0 || fragment_span.is_some() {
                            literal_area_fragment_roots.retain(LiteralAreaFragmentRoot {
                                kind: Kind::DeferredSignal,
                                source: fragment_span.as_mut(),
                                fragment_words: *fragment_words as usize,
                                message_ordinal: None,
                                payload_root_ordinal: payload_root_index.expect(
                                    "a deferred fragment retains its original builder payload",
                                ),
                                label_root_ordinal: label_root_index,
                                off_heap: data_mode.is_off_heap(),
                            });
                        }
                    }
                    Carrier::FoldedAliasSignal {
                        payload_root_index,
                        label_root_index,
                        fragment_span,
                        fragment_words,
                        data_mode,
                        ..
                    } => {
                        if *fragment_words != 0 || fragment_span.is_some() {
                            literal_area_fragment_roots.retain(LiteralAreaFragmentRoot {
                                kind: Kind::FoldedAliasSignal,
                                source: fragment_span.as_mut(),
                                fragment_words: *fragment_words as usize,
                                message_ordinal: None,
                                payload_root_ordinal: payload_root_index,
                                label_root_ordinal: label_root_index,
                                off_heap: data_mode.is_off_heap(),
                            });
                        }
                    }
                    Carrier::MatchedFragment { .. } => {}
                }
            },
        );
    ProcessZeroRoots {
        complete,
        send_pair,
        receive_pair,
    }
}

#[cfg(test)]
mod selected_tests {
    #[test]
    fn host_build_precommit_preserves_fragment_retirement_incident() {
        let disposition = super::RustHostOwnedBuildPrecommitFailure::Install(
            dreamvm_term::RegionSetFragmentInstallFailure {
                rejection: dreamvm_term::RegionSetFragmentInstallRejection::InvalidSource,
                retirement_incident: true,
            },
        )
        .into_disposition();
        assert!(!disposition.hard_atom_cap);
        assert!(disposition.retirement_incident);
    }

    use dreamvm_gc::{ProcessHeap, ProcessRegionCollectionFailure};
    use dreamvm_term::{
        AtomIndex, ExternalKind, PreparedTermBuildPlan, RegionRootValidationRejection,
        RegionSetCollectionKind, VmIdentityDomain, VmIdentityRuntimeOwner, execution_word_proof,
    };

    use super::*;

    #[test]
    fn argument_register_span_scans_the_fun_without_billing_x_holes() {
        let range = RootCategoryRange { start: 2, len: 6 };
        assert_eq!(argument_register_span_words(range, 8, 7, None), None);
        assert_eq!(argument_register_span_words(range, 8, 3, Some(2)), None);
        assert_eq!(argument_register_span_words(range, 8, 0, Some(6)), None);
        assert_eq!(
            argument_register_span_words(
                RootCategoryRange { start: 7, len: 2 },
                8,
                0,
                None,
            ),
            None,
        );

        let proof = execution_word_proof();
        let area_word = proof.small(31).unwrap();
        let ordinary_word = proof.small(37).unwrap();

        let mut words = [
            ordinary_word,
            ordinary_word,
            ordinary_word,
            area_word,
            area_word,
            area_word,
            area_word,
            ordinary_word,
        ];
        let roots = {
            let mut roots = Rootset::with_capacity(words.len());
            roots.extend(words.iter_mut());
            roots
        };
        let mut visited = Vec::new();
        let semantic_words = inspect_argument_register_span(
            &roots,
            range,
            0,
            Some(5),
            &mut |word| {
                visited.push(word);
                word == area_word
            },
        );
        assert_eq!(semantic_words, Some(1));
        assert_eq!(visited, [ordinary_word], "area words in X1..X4 are holes, not roots");
        drop(roots);

        words[7] = area_word;
        let roots = {
            let mut roots = Rootset::with_capacity(words.len());
            roots.extend(words.iter_mut());
            roots
        };
        let mut visited = Vec::new();
        let semantic_words = inspect_argument_register_span(
            &roots,
            range,
            0,
            Some(5),
            &mut |word| {
                visited.push(word);
                word == area_word
            },
        );
        assert_eq!(semantic_words, Some(1));
        assert_eq!(visited, [area_word], "the singleton X fun is inspected");
        drop(roots);

        words[2] = area_word;
        let roots = {
            let mut roots = Rootset::with_capacity(words.len());
            roots.extend(words.iter_mut());
            roots
        };
        let mut visited = Vec::new();
        let semantic_words = inspect_argument_register_span(
            &roots,
            range,
            2,
            Some(5),
            &mut |word| {
                visited.push(word);
                word == area_word
            },
        );
        assert_eq!(semantic_words, Some(3));
        assert_eq!(visited, [area_word], "the prefix hit stops probing but keeps full billing");
    }

    fn admitted_rootset<'roots>(
        admission: &mut ProcessRegionRootAdmission<'_>,
        category: RootCategory,
        slots: impl IntoIterator<Item = &'roots mut RootWord>,
    ) -> Result<Rootset<'roots>, RootInventoryAdmissionError> {
        let mut slots: Vec<_> = slots.into_iter().collect();
        let mut plan = RootCountPlan::new(RootLifecycle::Running, 0, 0);
        plan.counts.set_slot_count(category, slots.len());
        let mut seal = RootCategorySeal::new(plan)?;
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
    fn parked_fiber_bank_is_counted_before_sealing_and_relocated() {
        let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
        let pid = dreamvm_term::Pid::external(erly_symbols::Pid::new(
            erly_symbols::Atom::known("fiber-roots@host"),
            1,
            0,
            0,
        ));
        let mut child =
            heap.with_term_scope(|scope| InterpreterProcess::new_in_term_scope(pid.clone(), scope));
        let mut parked =
            heap.with_term_scope(|scope| InterpreterProcess::new_in_term_scope(pid, scope));
        heap.with_term_scope(|mut scope| {
            let recipe = PreparedTermBuildPlan::build(0, |builder, _| {
                let value = builder.small(73)?;
                let tuple = builder.tuple(&[value])?;
                builder.select_result(tuple)
            })
            .unwrap();
            // Both fresh banks contain only nil immediates at this point.
            let built = scope
                .prepare_term_build(
                    &lease,
                    recipe,
                    dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(
                        0,
                        Box::new([]),
                    )
                    .unwrap(),
                    |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                    |_| Ok::<_, core::convert::Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()
                .unwrap();
            parked
                .with_selected_spawn_argument_slots(1, |slots| {
                    built.into_parts().0.publish_into(&mut slots[0])
                })
                .unwrap();
        });
        let (x_extent, y_extent) = child.suspended_execution_root_extents();
        let (parked_x, parked_y) = parked.suspended_execution_root_extents();
        let lifecycle = ExecutionLifecycle::Running { x_extent, y_extent };
        let mut plan = RootCountPlan::new(RootLifecycle::Running, x_extent, y_extent);
        plan.count_execution::<false>(&child, lifecycle);
        let child_slots = plan.counts.get(RootCategory::XRegister);
        plan.count_execution::<false>(
            &parked,
            ExecutionLifecycle::Running {
                x_extent: parked_x,
                y_extent: parked_y,
            },
        );
        assert!(plan.counts.get(RootCategory::XRegister) > child_slots);
        let mut truncated = plan;
        truncated
            .counts
            .set_slot_count(RootCategory::XRegister, child_slots);

        // Refusal precedes collection and preserves the original parked word.
        let failure = heap
            .collect_with_region_root_inventory(
                &lease,
                RegionSetCollectionKind::Full,
                |admission| {
                    let mut seal = RootCategorySeal::new(truncated)?;
                    let mut sink = ExecutionWordAdmissionSink {
                        seal: &mut seal,
                        admission,
                        ordinals: [0; RootCategory::COUNT],
                        error: None,
                    };
                    let _ = visit_execution::<false>(&mut child, lifecycle, &mut sink);
                    visit_parked_interpreter::<false>(Some(&mut parked), &mut sink);
                    if let Some(error) = sink.error {
                        return Err(error);
                    }
                    let verified = seal.finish(
                        RootLifecycle::Running,
                        x_extent,
                        y_extent,
                        RootZeroCategorySet::current_contract(),
                    )?;
                    Ok::<_, RootInventoryAdmissionError>((
                        CollectorRootsetAdapter::from_verified(verified)
                            .0
                            .into_rootset(),
                        ProcessRegionPostCollection::none(),
                    ))
                },
            )
            .unwrap_err();
        assert!(matches!(
            failure,
            ProcessRegionCollectionFailure::Inventory(RootInventoryAdmissionError::Inventory(_))
        ));
        heap.collect_with_region_root_inventory(
            &lease,
            RegionSetCollectionKind::Full,
            |admission| {
                let mut seal = RootCategorySeal::new(plan)?;
                let mut sink = ExecutionWordAdmissionSink {
                    seal: &mut seal,
                    admission,
                    ordinals: [0; RootCategory::COUNT],
                    error: None,
                };
                let _ = visit_execution::<false>(&mut child, lifecycle, &mut sink);
                visit_parked_interpreter::<false>(Some(&mut parked), &mut sink);
                if let Some(error) = sink.error {
                    return Err(error);
                }
                let verified = seal.finish(
                    RootLifecycle::Running,
                    x_extent,
                    y_extent,
                    RootZeroCategorySet::current_contract(),
                )?;
                Ok::<_, RootInventoryAdmissionError>((
                    CollectorRootsetAdapter::from_verified(verified)
                        .0
                        .into_rootset(),
                    ProcessRegionPostCollection::none(),
                ))
            },
        )
        .unwrap();
        heap.with_term_scope(|mut scope| {
            parked
                .with_selected_spawn_argument_slots(1, |slots| {
                    let mut value = scope.nil();
                    assert!(
                        scope
                            .project_tuple_element_into(slots[0], 0, &mut value)
                            .unwrap()
                    );
                    assert_eq!(value, scope.small(73).unwrap());
                })
                .unwrap();
        });
    }

    #[test]
    fn selected_sink_admits_every_slot_before_category_sealing() {
        let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
        let proof = execution_word_proof();
        let mut first = proof.small(11).unwrap();
        let mut second = proof.small(12).unwrap();
        let expected = [first, second];

        heap.collect_with_region_root_inventory(
            &lease,
            RegionSetCollectionKind::Full,
            |admission| {
                let roots = admitted_rootset(
                    admission,
                    RootCategory::ResidentOperand,
                    [&mut first, &mut second],
                )?;
                assert_eq!(roots.iter().copied().collect::<Vec<_>>(), expected);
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

        assert!(matches!(
            rejection,
            ProcessRegionCollectionFailure::Inventory(RootInventoryAdmissionError::Region {
                category: RootCategory::ResidentOperand,
                ordinal: 0,
                rejection: RegionRootValidationRejection::ExternalSlotMissing,
            })
        ));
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
            .set_slot_count(RootCategory::ProcessDictionaryBucket, 2);
        plan.counts
            .set_slot_count(RootCategory::CaughtStacktrace, 1);
        plan.counts.set_slot_count(RootCategory::Exception, 3);
        plan.counts.set_slot_count(RootCategory::PendingApply, 2);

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
