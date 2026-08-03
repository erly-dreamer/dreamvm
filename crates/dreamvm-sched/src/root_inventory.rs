//! The scheduler's single process-GC root schema.
//!
//! Running, hibernate/0, hibernate/3, and taskless collection select typed
//! lifecycle scopes and then walk this one schema. The visitor can retain slots
//! in the collector's [`dreamvm_gc::Rootset`], count them for the safe snapshot
//! model, or inspect them for the poison diagnostic. No caller maintains a
//! parallel field list.

use dreamvm_gc::{ProcessHeap, Rootset};
use dreamvm_interp::{
    HibernateContinuation, InterpreterRootAuthorities, LatencyPolicy,
    NativeStatepointRootAuthority, Process as InterpreterProcess, PublicCallRootAuthority,
};
use dreamvm_process::{
    DetachedProcessRootAuthority, Inbox, InboxFragmentRootAuthority, InboxRootKind,
    OpaqueProcessRootAuthority, OutboundDistributionRootAuthority, Process,
    ProcessRareState, ProcessTableRootAuthorities, SeqTraceToken, TableDetachedRootAuthority,
};
use dreamvm_term::Term;
use dreamvm_timer::TimerRootAuthority;

#[cfg(test)]
use crate::process_kernel::TaskGcOwnerParts;
use crate::process_kernel::{TaskNativeOwnerAuthority, TasklessNativeOwnerAuthority};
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
}

/// Semantic owner of one mutable process-heap term slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum RootCategory {
    XRegister,
    YStack,
    ProcessDictionaryKey,
    ProcessDictionaryValue,
    CaughtStacktrace,
    Exception,
    PendingExceptionClass,
    PendingExceptionValue,
    PendingApply,
    YieldingBif,
    ActiveSeqTraceLabel,
    InboxMessage,
    InboxSeqTraceLabel,
    DeferredMessage,
    PendingProcessDictionaryKey,
    PendingProcessDictionaryValue,
    IoOption,
    OpaqueTrapCapture,
    OpaqueMailboxAwaitCapture,
    DetachedProcessBoundary,
    OutboundDistribution,
    TimerPayload,
    PublicCall,
    AttachedFragment,
    NativeStatepoint,
    SchedulerTaskBoundary,
    NativeFiberResume,
    OpaqueNativeExecutionOwner,
}

impl RootCategory {
    pub(crate) const ALL: [Self; 28] = [
        Self::XRegister,
        Self::YStack,
        Self::ProcessDictionaryKey,
        Self::ProcessDictionaryValue,
        Self::CaughtStacktrace,
        Self::Exception,
        Self::PendingExceptionClass,
        Self::PendingExceptionValue,
        Self::PendingApply,
        Self::YieldingBif,
        Self::ActiveSeqTraceLabel,
        Self::InboxMessage,
        Self::InboxSeqTraceLabel,
        Self::DeferredMessage,
        Self::PendingProcessDictionaryKey,
        Self::PendingProcessDictionaryValue,
        Self::IoOption,
        Self::OpaqueTrapCapture,
        Self::OpaqueMailboxAwaitCapture,
        Self::DetachedProcessBoundary,
        Self::OutboundDistribution,
        Self::TimerPayload,
        Self::PublicCall,
        Self::AttachedFragment,
        Self::NativeStatepoint,
        Self::SchedulerTaskBoundary,
        Self::NativeFiberResume,
        Self::OpaqueNativeExecutionOwner,
    ];

    const COUNT: usize = Self::ALL.len();

    const fn index(self) -> usize {
        self as usize
    }

    #[cfg(feature = "unsafe-arena")]
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::XRegister => "x_register",
            Self::YStack => "y_stack",
            Self::ProcessDictionaryKey => "process_dictionary_key",
            Self::ProcessDictionaryValue => "process_dictionary_value",
            Self::CaughtStacktrace => "caught_stacktrace",
            Self::Exception => "exception",
            Self::PendingExceptionClass => "pending_exception_class",
            Self::PendingExceptionValue => "pending_exception_value",
            Self::PendingApply => "pending_apply",
            Self::YieldingBif => "yielding_bif",
            Self::ActiveSeqTraceLabel => "active_seq_trace_label",
            Self::InboxMessage => "inbox_message",
            Self::InboxSeqTraceLabel => "inbox_seq_trace_label",
            Self::DeferredMessage => "deferred_message",
            Self::PendingProcessDictionaryKey => "pending_process_dictionary_key",
            Self::PendingProcessDictionaryValue => "pending_process_dictionary_value",
            Self::IoOption => "io_option",
            Self::OpaqueTrapCapture => "opaque_trap_capture",
            Self::OpaqueMailboxAwaitCapture => "opaque_mailbox_await_capture",
            Self::DetachedProcessBoundary => "detached_process_boundary",
            Self::OutboundDistribution => "outbound_distribution",
            Self::TimerPayload => "timer_payload",
            Self::PublicCall => "public_call",
            Self::AttachedFragment => "attached_fragment",
            Self::NativeStatepoint => "native_statepoint",
            Self::SchedulerTaskBoundary => "scheduler_task_boundary",
            Self::NativeFiberResume => "native_fiber_resume",
            Self::OpaqueNativeExecutionOwner => "opaque_native_execution_owner",
        }
    }
}

/// Exact category counts produced by one schema traversal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RootCategoryCounts {
    slots: [usize; RootCategory::COUNT],
    zero_contracts: [bool; RootCategory::COUNT],
}

impl Default for RootCategoryCounts {
    fn default() -> Self {
        Self {
            slots: [0; RootCategory::COUNT],
            zero_contracts: [false; RootCategory::COUNT],
        }
    }
}

impl RootCategoryCounts {
    fn record(&mut self, category: RootCategory) {
        self.record_n(category, 1);
    }

    fn record_n(&mut self, category: RootCategory, amount: usize) {
        let count = &mut self.slots[category.index()];
        *count = count
            .checked_add(amount)
            .expect("process GC root category count overflow");
    }

    fn classify_zero(&mut self, category: RootCategory) {
        self.zero_contracts[category.index()] = true;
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
}

/// Category and examined-extent report from one root traversal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RootReport {
    lifecycle: RootLifecycle,
    counts: RootCategoryCounts,
    x_extent: usize,
    y_extent: usize,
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
}

trait RootSink<'roots> {
    fn root(&mut self, category: RootCategory, slot: &'roots mut Term);

    fn zero(&mut self, category: RootCategory);
}

/// Adapter from the semantic inventory to the collector's current root API.
///
/// The representation vertical will replace this adapter, not copy the root
/// list into another collector-specific call site.
pub(crate) struct LegacyRootsetAdapter<'roots> {
    roots: Rootset<'roots>,
    counts: RootCategoryCounts,
    declared_capacity: usize,
}

impl<'roots> LegacyRootsetAdapter<'roots> {
    fn with_capacity(capacity: usize) -> Self {
        Self {
            roots: Rootset::with_capacity(capacity),
            counts: RootCategoryCounts::default(),
            declared_capacity: capacity,
        }
    }

    pub(crate) fn rootset_mut(&mut self) -> &mut Rootset<'roots> {
        &mut self.roots
    }

    #[cfg(not(feature = "unsafe-arena"))]
    pub(crate) fn rootset(&self) -> &Rootset<'roots> {
        &self.roots
    }
}

impl<'roots> RootSink<'roots> for LegacyRootsetAdapter<'roots> {
    fn root(&mut self, category: RootCategory, slot: &'roots mut Term) {
        self.counts.record(category);
        if self.roots.len() < self.declared_capacity {
            self.roots.push(slot);
        }
    }

    fn zero(&mut self, category: RootCategory) {
        self.counts.classify_zero(category);
    }
}

#[cfg(feature = "unsafe-arena")]
struct DiagnosticSink<'callback> {
    ordinals: [usize; RootCategory::COUNT],
    callback: &'callback mut dyn FnMut(RootCategory, usize, &Term),
}

#[cfg(feature = "unsafe-arena")]
impl<'roots> RootSink<'roots> for DiagnosticSink<'_> {
    fn root(&mut self, category: RootCategory, slot: &'roots mut Term) {
        let ordinal = self.ordinals[category.index()];
        self.ordinals[category.index()] = ordinal
            .checked_add(1)
            .expect("diagnostic root ordinal overflow");
        (self.callback)(category, ordinal, slot);
    }

    fn zero(&mut self, _category: RootCategory) {}
}

struct ProcessRootScope<'roots> {
    inbox: &'roots mut Inbox,
    active_seq_trace_token: &'roots mut Option<SeqTraceToken>,
    rare: &'roots mut Option<Box<ProcessRareState>>,
    opaque: OpaqueProcessRootAuthority<'roots>,
    detached: DetachedProcessRootAuthority,
}

struct TableZeroSegments {
    detached: TableDetachedRootAuthority,
    outbound_distribution: OutboundDistributionRootAuthority,
    timer_payloads: TimerRootAuthority,
}

struct InterpreterZeroSegments<'roots> {
    public_call: PublicCallRootAuthority,
    native_statepoint: NativeStatepointRootAuthority,
    task: &'roots TaskDetachedRootAuthority,
    native_owner: TaskNativeOwnerAuthority<'roots>,
}

impl From<ProcessTableRootAuthorities> for TableZeroSegments {
    fn from(authorities: ProcessTableRootAuthorities) -> Self {
        let (detached, outbound_distribution, timer_payloads) = authorities.into_parts();
        Self {
            detached,
            outbound_distribution,
            timer_payloads,
        }
    }
}

impl<'roots> InterpreterZeroSegments<'roots> {
    fn new(
        authorities: InterpreterRootAuthorities,
        task: &'roots TaskDetachedRootAuthority,
        native_owner: TaskNativeOwnerAuthority<'roots>,
    ) -> Self {
        let (public_call, native_statepoint) = authorities.into_parts();
        Self {
            public_call,
            native_statepoint,
            task,
            native_owner,
        }
    }
}

enum ExecutionRoots<'roots> {
    Running {
        interp: &'roots mut InterpreterProcess,
        x_extent: usize,
        y_extent: usize,
        zero: InterpreterZeroSegments<'roots>,
    },
    Hibernate0 {
        interp: &'roots mut InterpreterProcess,
        continuation: HibernateContinuation,
        zero: InterpreterZeroSegments<'roots>,
    },
    Hibernate3 {
        interp: &'roots mut InterpreterProcess,
        continuation: HibernateContinuation,
        arity: usize,
        zero: InterpreterZeroSegments<'roots>,
    },
    Taskless {
        native_owner: TasklessNativeOwnerAuthority<'roots>,
    },
}

/// Typed set of process fields available at one collection lifecycle.
pub(crate) struct RootScope<'roots> {
    process: ProcessRootScope<'roots>,
    execution: ExecutionRoots<'roots>,
    table: TableZeroSegments,
}

impl<'roots> RootScope<'roots> {
    pub(crate) fn split_running(
        process: &'roots mut Process,
        task: &'roots mut TaskGcRootParts<'_, LatencyPolicy>,
        native_owner: TaskNativeOwnerAuthority<'roots>,
        x_extent: usize,
        y_extent: usize,
        table: ProcessTableRootAuthorities,
    ) -> (&'roots mut ProcessHeap, Self) {
        let zero = InterpreterZeroSegments::new(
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

    pub(crate) fn split_hibernate(
        process: &'roots mut Process,
        task: &'roots mut TaskGcRootParts<'_, LatencyPolicy>,
        native_owner: TaskNativeOwnerAuthority<'roots>,
        continuation: HibernateContinuation,
        table: ProcessTableRootAuthorities,
    ) -> (&'roots mut ProcessHeap, Self) {
        let zero = InterpreterZeroSegments::new(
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

    pub(crate) fn split_taskless(
        process: &'roots mut Process,
        table: ProcessTableRootAuthorities,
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

    fn metadata(&self) -> (RootLifecycle, usize, usize) {
        match &self.execution {
            ExecutionRoots::Running {
                x_extent,
                y_extent,
                ..
            } => (RootLifecycle::Running, *x_extent, *y_extent),
            ExecutionRoots::Hibernate0 { interp, .. } => {
                (RootLifecycle::Hibernate0, 1, interp.y_stack.len())
            }
            ExecutionRoots::Hibernate3 { arity, .. } => {
                (RootLifecycle::Hibernate3, *arity, 0)
            }
            ExecutionRoots::Taskless { .. } => (RootLifecycle::Taskless, 0, 0),
        }
    }
}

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
            ExecutionLifecycle::Running {
                x_extent,
                y_extent,
            },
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
                interp.y_stack.len(),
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

    const fn new(lifecycle: RootLifecycle, x_extent: usize, y_extent: usize) -> Self {
        Self {
            lifecycle,
            counts: RootCategoryCounts {
                slots: [0; RootCategory::COUNT],
                zero_contracts: [false; RootCategory::COUNT],
            },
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
        let (x_extent, y_extent) = match lifecycle {
            ExecutionLifecycle::Running {
                x_extent,
                y_extent,
            } => (x_extent, y_extent),
            ExecutionLifecycle::Hibernate0 => (1, interp.y_stack.len()),
            ExecutionLifecycle::Hibernate3 { arity } => (arity, 0),
        };
        assert!(
            x_extent <= interp.x_regs.len(),
            "GC X-register extent exceeds allocated storage"
        );
        assert!(
            y_extent <= interp.y_stack.len(),
            "GC Y-stack extent exceeds allocated storage"
        );
        self.counts.record_n(
            RootCategory::XRegister,
            interp.x_regs[..x_extent]
                .iter()
                .filter(|slot| admit_execution_slot::<HEAP_BEARING_ONLY>(slot))
                .count(),
        );
        self.counts.record_n(
            RootCategory::YStack,
            interp.y_stack[..y_extent]
                .iter()
                .filter(|slot| admit_execution_slot::<HEAP_BEARING_ONLY>(slot))
                .count(),
        );
        self.counts
            .record_n(RootCategory::ProcessDictionaryKey, interp.pdict.len());
        self.counts
            .record_n(RootCategory::ProcessDictionaryValue, interp.pdict.len());
        self.counts.record(RootCategory::CaughtStacktrace);

        match lifecycle {
            ExecutionLifecycle::Running { .. } => {
                if let Some(exception) = &interp.exception {
                    self.counts
                        .record_n(RootCategory::Exception, exception.term_root_count());
                }
                self.counts.record_n(
                    RootCategory::PendingExceptionClass,
                    interp.pending_exception_from.len(),
                );
                self.counts.record_n(
                    RootCategory::PendingExceptionValue,
                    interp.pending_exception_from.len(),
                );
                if let Some(continuation) = &interp.yielding_bif {
                    self.counts.record_n(
                        RootCategory::YieldingBif,
                        continuation.term_root_count(),
                    );
                }
            }
            ExecutionLifecycle::Hibernate0 | ExecutionLifecycle::Hibernate3 { .. } => {
                assert!(
                    interp.exception.is_none(),
                    "hibernate root scope excludes an in-flight exception"
                );
                assert!(
                    interp.pending_exception_from.is_empty(),
                    "hibernate root scope excludes pending exception trace events"
                );
                assert!(
                    interp.yielding_bif.is_none(),
                    "hibernate root scope excludes yielding native work"
                );
            }
        }

        match lifecycle {
            ExecutionLifecycle::Running { .. } | ExecutionLifecycle::Hibernate0 => {
                let count = interp
                    .pending_apply_fun
                    .iter()
                    .map(dreamvm_process::PendingApplyFun::term_root_count)
                    .try_fold(0usize, usize::checked_add)
                    .expect("pending apply root count overflowed");
                self.counts.record_n(RootCategory::PendingApply, count);
            }
            ExecutionLifecycle::Hibernate3 { .. } => assert!(
                interp.pending_apply_fun.is_empty(),
                "hibernate/3 root scope excludes the abandoned caller continuation"
            ),
        }
    }

    fn count_process(&mut self, process: &Process) {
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
            self.counts.record_n(
                RootCategory::PendingProcessDictionaryKey,
                rare.pending_pdict_writes.len(),
            );
            self.counts.record_n(
                RootCategory::PendingProcessDictionaryValue,
                rare.pending_pdict_writes.len(),
            );
            self.counts
                .record_n(RootCategory::IoOption, rare.io_opts.len());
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
        };
        if report.lifecycle != self.lifecycle {
            return Err(RootInventoryError {
                segment: RootCountSegment::Lifecycle,
                declared: lifecycle(self.lifecycle),
                observed: lifecycle(report.lifecycle),
            });
        }
        for category in RootCategory::ALL {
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

/// One root inventory and its legacy collector adapter.
pub(crate) struct RootInventory<'roots> {
    adapter: LegacyRootsetAdapter<'roots>,
    #[cfg(any(test, feature = "test-observability"))]
    report: RootReport,
}

impl<'roots> RootInventory<'roots> {
    /// Traverse the schema once and retain the roots for collection.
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

    fn collect_with_admission<const HEAP_BEARING_ONLY: bool>(
        scope: RootScope<'roots>,
        plan: RootCountPlan,
    ) -> Result<Self, RootInventoryError> {
        let (lifecycle, x_extent, y_extent) = scope.metadata();
        let capacity = plan.capacity();
        let mut adapter = LegacyRootsetAdapter::with_capacity(capacity);
        visit_scope::<HEAP_BEARING_ONLY>(scope, &mut adapter);
        let report = RootReport {
            lifecycle,
            counts: adapter.counts,
            x_extent,
            y_extent,
        };
        plan.verify(report)?;
        assert_eq!(
            adapter.roots.len(),
            capacity,
            "verified root inventory must fill its exact declared capacity"
        );
        Ok(Self {
            adapter,
            #[cfg(any(test, feature = "test-observability"))]
            report,
        })
    }

    /// Reuse the schema for an explicitly requested read-only diagnostic.
    #[cfg(feature = "unsafe-arena")]
    pub(crate) fn diagnose(
        scope: RootScope<'roots>,
        mut callback: impl FnMut(RootCategory, usize, &Term),
    ) {
        let mut sink = DiagnosticSink {
            ordinals: [0; RootCategory::COUNT],
            callback: &mut callback,
        };
        visit_scope::<true>(scope, &mut sink);
    }

    pub(crate) fn rootset_mut(&mut self) -> &mut Rootset<'roots> {
        self.adapter.rootset_mut()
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
    sink: &mut impl RootSink<'roots>,
) {
    let RootScope {
        process,
        execution,
        table,
    } = scope;

    match execution {
        ExecutionRoots::Running {
            interp,
            x_extent,
            y_extent,
            zero,
        } => {
            visit_execution::<HEAP_BEARING_ONLY>(
                interp,
                ExecutionLifecycle::Running {
                    x_extent,
                    y_extent,
                },
                sink,
            );
            classify_interpreter_zero(zero, sink);
        }
        ExecutionRoots::Hibernate0 {
            interp,
            continuation,
            zero,
        } => {
            interp.assert_hibernate_handoff(continuation);
            visit_execution::<HEAP_BEARING_ONLY>(
                interp,
                ExecutionLifecycle::Hibernate0,
                sink,
            );
            classify_interpreter_zero(zero, sink);
        }
        ExecutionRoots::Hibernate3 {
            interp,
            continuation,
            arity,
            zero,
        } => {
            interp.assert_hibernate_handoff(continuation);
            visit_execution::<HEAP_BEARING_ONLY>(
                interp,
                ExecutionLifecycle::Hibernate3 { arity },
                sink,
            );
            classify_interpreter_zero(zero, sink);
        }
        ExecutionRoots::Taskless { native_owner } => {
            // No interpreter object exists in this variant, so public-call and
            // native-statepoint storage are impossible by type.
            sink.zero(RootCategory::PublicCall);
            sink.zero(RootCategory::NativeStatepoint);
            sink.zero(RootCategory::SchedulerTaskBoundary);
            native_owner.acknowledge();
            sink.zero(RootCategory::NativeFiberResume);
            sink.zero(RootCategory::OpaqueNativeExecutionOwner);
        }
    }

    visit_process(process, sink);
    classify_table_zero(table, sink);
}

fn classify_interpreter_zero<'roots>(
    zero: InterpreterZeroSegments<'_>,
    sink: &mut impl RootSink<'roots>,
) {
    let InterpreterZeroSegments {
        public_call,
        native_statepoint,
        task,
        native_owner,
    } = zero;
    public_call.acknowledge();
    sink.zero(RootCategory::PublicCall);
    native_statepoint.acknowledge();
    sink.zero(RootCategory::NativeStatepoint);
    task.acknowledge();
    sink.zero(RootCategory::SchedulerTaskBoundary);
    native_owner.acknowledge();
    sink.zero(RootCategory::NativeFiberResume);
    sink.zero(RootCategory::OpaqueNativeExecutionOwner);
}

fn classify_table_zero<'roots>(zero: TableZeroSegments, sink: &mut impl RootSink<'roots>) {
    let TableZeroSegments {
        detached,
        outbound_distribution,
        timer_payloads,
    } = zero;
    detached.acknowledge();
    sink.zero(RootCategory::DetachedProcessBoundary);
    outbound_distribution.acknowledge();
    sink.zero(RootCategory::OutboundDistribution);
    timer_payloads.acknowledge();
    sink.zero(RootCategory::TimerPayload);
}

fn visit_execution<'roots, const HEAP_BEARING_ONLY: bool>(
    interp: &'roots mut InterpreterProcess,
    lifecycle: ExecutionLifecycle,
    sink: &mut impl RootSink<'roots>,
) {
    let (x_extent, y_extent) = match lifecycle {
        ExecutionLifecycle::Running {
            x_extent,
            y_extent,
        } => (x_extent, y_extent),
        ExecutionLifecycle::Hibernate0 => (1, interp.y_stack.len()),
        ExecutionLifecycle::Hibernate3 { arity } => (arity, 0),
    };
    assert!(
        x_extent <= interp.x_regs.len(),
        "GC X-register extent exceeds allocated storage"
    );
    assert!(
        y_extent <= interp.y_stack.len(),
        "GC Y-stack extent exceeds allocated storage"
    );

    for slot in &mut interp.x_regs[..x_extent] {
        if admit_execution_slot::<HEAP_BEARING_ONLY>(slot) {
            sink.root(RootCategory::XRegister, slot);
        }
    }
    for slot in &mut interp.y_stack[..y_extent] {
        if admit_execution_slot::<HEAP_BEARING_ONLY>(slot) {
            sink.root(RootCategory::YStack, slot);
        }
    }
    for (key, value) in &mut interp.pdict {
        sink.root(RootCategory::ProcessDictionaryKey, key);
        sink.root(RootCategory::ProcessDictionaryValue, value);
    }
    sink.root(
        RootCategory::CaughtStacktrace,
        &mut interp.caught_stacktrace,
    );

    match lifecycle {
        ExecutionLifecycle::Running { .. } => {
            if let Some(exception) = interp.exception.as_mut() {
                for slot in exception.term_roots_mut() {
                    sink.root(RootCategory::Exception, slot);
                }
            }
            for event in &mut interp.pending_exception_from {
                sink.root(RootCategory::PendingExceptionClass, &mut event.class);
                sink.root(RootCategory::PendingExceptionValue, &mut event.value);
            }
            if let Some(continuation) = interp.yielding_bif.as_mut() {
                for slot in continuation.term_roots_mut() {
                    sink.root(RootCategory::YieldingBif, slot);
                }
            }
        }
        ExecutionLifecycle::Hibernate0 | ExecutionLifecycle::Hibernate3 { .. } => {
            assert!(
                interp.exception.is_none(),
                "hibernate root scope excludes an in-flight exception"
            );
            assert!(
                interp.pending_exception_from.is_empty(),
                "hibernate root scope excludes pending exception trace events"
            );
            assert!(
                interp.yielding_bif.is_none(),
                "hibernate root scope excludes yielding native work"
            );
        }
    }

    match lifecycle {
        ExecutionLifecycle::Running { .. } | ExecutionLifecycle::Hibernate0 => {
            for pending in &mut interp.pending_apply_fun {
                pending.visit_term_roots_mut(|slot| {
                    sink.root(RootCategory::PendingApply, slot);
                });
            }
        }
        ExecutionLifecycle::Hibernate3 { .. } => {
            assert!(
                interp.pending_apply_fun.is_empty(),
                "hibernate/3 root scope excludes the abandoned caller continuation"
            );
        }
    }
}

#[inline]
fn admit_execution_slot<const HEAP_BEARING_ONLY: bool>(slot: &Term) -> bool {
    !HEAP_BEARING_ONLY || !slot.is_immediate()
}

fn visit_process<'roots>(
    process: ProcessRootScope<'roots>,
    sink: &mut impl RootSink<'roots>,
) {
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
        for (key, value) in &mut rare.pending_pdict_writes {
            sink.root(RootCategory::PendingProcessDictionaryKey, key);
            sink.root(RootCategory::PendingProcessDictionaryValue, value);
        }
        for value in rare.io_opts.values_mut() {
            sink.root(RootCategory::IoOption, value);
        }
    }

    classify_opaque_zero(opaque, sink);
    detached.acknowledge();
    consume_fragment_authority(fragment_authority);
    sink.zero(RootCategory::AttachedFragment);
}

fn classify_opaque_zero<'roots>(
    opaque: OpaqueProcessRootAuthority<'_>,
    sink: &mut impl RootSink<'roots>,
) {
    opaque.acknowledge_current_owning_contract();
    sink.zero(RootCategory::OpaqueTrapCapture);
    sink.zero(RootCategory::OpaqueMailboxAwaitCapture);
}

fn consume_fragment_authority(authority: InboxFragmentRootAuthority) {
    let _ = authority;
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use dreamvm_error::{
        ApplyFunContinuation, ApplyFunExecution, DeferredMessageBuildStep, DeferredMessageBuilder,
        Exception, YieldingBifContinuation, YieldingBifStep,
    };
    use dreamvm_interp::{LatencyPolicy, PendingExceptionFrom, Process as InterpreterProcess};
    use dreamvm_ir::{DreamModule, Instruction, Label, LabelOffsets};
    use dreamvm_process::{MsgToken, PendingApplyFun, SeqTraceToken, SpawnOpts};
    use dreamvm_term::{Pid, Term};

    use super::*;
    use crate::{Pool, Priority, ProcessKernel, Task};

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
        pool: Pool<LatencyPolicy>,
        pid: Pid,
    }

    impl Harness {
        fn new() -> Self {
            let mut kernel = ProcessKernel::new();
            let pid = kernel.table.spawn(SpawnOpts::default());
            let module_name = kernel
                .table
                .atom_table()
                .intern("root_inventory_test")
                .expect("test atom");
            let module = Arc::new(DreamModule::with_defaults(
                module_name,
                vec![],
                vec![Instruction::Return],
                LabelOffsets::from_iter([(Label(1), 0)]),
            ));
            let task = Task::new(
                pid.clone(),
                InterpreterProcess::new(pid.clone()),
                module,
                Priority::Normal,
            );
            let mut pool = Pool::new();
            pool.enqueue(pid.clone(), task, Priority::Normal);
            Self { kernel, pool, pid }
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
            let plan = RootCountPlan::running_with_admission::<HEAP_BEARING_ONLY>(
                self.kernel.table.get(&self.pid).expect("resident process"),
                &self.pool.get_task(&self.pid).expect("resident task").interp,
                x_extent,
                y_extent,
            );
            let TaskGcOwnerParts {
                table,
                table_authorities,
                native_owner,
            } = self
                .kernel
                .split_task_gc_owner(&self.pid)
                .expect("interpreter task is the exclusive execution owner");
            let mut task = self
                .pool
                .split_task_gc_roots(&self.pid)
                .expect("resident task");
            let process = table.get_mut(&self.pid).expect("resident process");
            let (_, scope) = RootScope::split_running(
                process,
                &mut task,
                native_owner,
                x_extent,
                y_extent,
                table_authorities,
            );
            RootInventory::collect_with_admission::<HEAP_BEARING_ONLY>(scope, plan)
                .expect("count contract matches enumeration")
                .report()
        }

        fn running_prediction(&self, x_extent: usize, y_extent: usize) -> RootCountPlan {
            RootCountPlan::running_with_admission::<false>(
                self.kernel.table.get(&self.pid).expect("resident process"),
                &self.pool.get_task(&self.pid).expect("resident task").interp,
                x_extent,
                y_extent,
            )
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
            let plan = RootCountPlan::hibernate_with_admission::<HEAP_BEARING_ONLY>(
                self.kernel.table.get(&self.pid).expect("resident process"),
                &self.pool.get_task(&self.pid).expect("resident task").interp,
                continuation,
            );
            let TaskGcOwnerParts {
                table,
                table_authorities,
                native_owner,
            } = self
                .kernel
                .split_task_gc_owner(&self.pid)
                .expect("interpreter task is the exclusive execution owner");
            let mut task = self
                .pool
                .split_task_gc_roots(&self.pid)
                .expect("resident task");
            let process = table.get_mut(&self.pid).expect("resident process");
            let (_, scope) = RootScope::split_hibernate(
                process,
                &mut task,
                native_owner,
                continuation,
                table_authorities,
            );
            RootInventory::collect_with_admission::<HEAP_BEARING_ONLY>(scope, plan)
                .expect("count contract matches enumeration")
                .report()
        }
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

    fn assert_singleton(term: &Term, expected: i64) {
        let (head, tail) = term.as_cons().expect("root remains a cons after collection");
        assert_eq!(head.as_int(), Some(expected));
        assert!(tail.is_nil());
    }

    #[test]
    fn running_scope_reports_the_exact_category_matrix_once() {
        let mut harness = Harness::new();
        let io_key = harness
            .kernel
            .table
            .atom_table()
            .intern("root_inventory_io")
            .expect("test atom");
        {
            let task = harness.pool.get_task_mut(&harness.pid).expect("resident task");
            task.interp.x_regs[0] = heap_term(1);
            task.interp.x_regs[1] = Term::int(2);
            task.interp.y_stack = vec![heap_term(3), Term::int(4)];
            task.interp.pdict.push((Term::int(5), heap_term(6)));
            task.interp.exception = Some(Exception::error(heap_term(7)));
            task.interp.pending_exception_from.push(PendingExceptionFrom {
                module: "m".to_owned(),
                function: "f".to_owned(),
                arity: 0,
                tracer: harness.pid.clone(),
                class: Term::int(8),
                value: heap_term(9),
            });
            task.interp.yielding_bif = Some(Box::new(OneRootYield(heap_term(10))));
        }
        {
            let process = harness
                .kernel
                .table
                .get_mut(&harness.pid)
                .expect("resident process");
            process.flags.seq_trace_token = Some(SeqTraceToken::default());
            process.inbox.push_message(
                heap_term(11),
                MsgToken::Token(Box::default()),
            );
            let rare = process.rare_mut();
            rare.pending_pdict_writes
                .push((Term::int(12), heap_term(13)));
            rare.io_opts.insert(io_key, heap_term(14));
            rare.deferred_message_builders
                .insert(1, Box::new(OneRootBuilder(heap_term(15))));
        }

        let safe_report = harness.running_report_with_admission::<false>(2, 2);
        let arena_report = harness.running_report_with_admission::<true>(2, 2);
        assert_eq!(safe_report.counts().total(), 18);
        assert_eq!(arena_report.counts().total(), 16);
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
            RootCategory::PendingExceptionClass,
            RootCategory::PendingExceptionValue,
            RootCategory::YieldingBif,
            RootCategory::ActiveSeqTraceLabel,
            RootCategory::InboxMessage,
            RootCategory::InboxSeqTraceLabel,
            RootCategory::DeferredMessage,
            RootCategory::PendingProcessDictionaryKey,
            RootCategory::PendingProcessDictionaryValue,
            RootCategory::IoOption,
        ] {
            assert_eq!(counts.get(category), 1, "{category:?}");
        }
        assert_eq!(counts.get(RootCategory::PendingApply), 0);
        assert_eq!(
            counts.total(),
            expected_filtered_extent(2, 1) * 2 + 14
        );
        for category in [
            RootCategory::OpaqueTrapCapture,
            RootCategory::OpaqueMailboxAwaitCapture,
            RootCategory::DetachedProcessBoundary,
            RootCategory::OutboundDistribution,
            RootCategory::TimerPayload,
            RootCategory::PublicCall,
            RootCategory::AttachedFragment,
            RootCategory::NativeStatepoint,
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
            .table
            .atom_table()
            .intern("moving_root_inventory_io")
            .expect("test atom");
        let arena = {
            let process = harness
                .kernel
                .table
                .get_mut(&harness.pid)
                .expect("resident process");
            // SAFETY: the guard is dropped before `harness`, this test keeps
            // the heap alive throughout, and every arena term is installed in
            // a slot admitted by the inventory before collection.
            unsafe { process.heap.install_arena() }
        };

        {
            let task = harness.pool.get_task_mut(&harness.pid).expect("resident task");
            task.interp.x_regs[0] = heap_term(61);
            task.interp.y_stack = vec![heap_term(62)];
            task.interp.pdict.push((heap_term(63), heap_term(64)));
            task.interp.caught_stacktrace = heap_term(65);
            task.interp.exception = Some(Exception::error(heap_term(66)));
            task.interp.pending_exception_from.push(PendingExceptionFrom {
                module: "m".to_owned(),
                function: "f".to_owned(),
                arity: 0,
                tracer: harness.pid.clone(),
                class: heap_term(67),
                value: heap_term(68),
            });
            task.interp.pending_apply_fun.push(PendingApplyFun {
                continuation: ApplyFunContinuation::MapsUpdateWith3 {
                    pairs: vec![(heap_term(69), heap_term(70))],
                    key: heap_term(71),
                    idx: 0,
                },
                execution: ApplyFunExecution::Bytecode { entry_ip: 0 },
                resume_ip: 0,
            });
            task.interp.yielding_bif = Some(Box::new(OneRootYield(heap_term(72))));
        }
        {
            let process = harness
                .kernel
                .table
                .get_mut(&harness.pid)
                .expect("resident process");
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
            rare.pending_pdict_writes
                .push((heap_term(77), heap_term(78)));
            rare.io_opts.insert(io_key.clone(), heap_term(79));
        }

        let root_plan = RootCountPlan::running(
            harness
                .kernel
                .table
                .get(&harness.pid)
                .expect("resident process"),
            &harness
                .pool
                .get_task(&harness.pid)
                .expect("resident task")
                .interp,
            1,
            1,
        );
        let TaskGcOwnerParts {
            table,
            table_authorities,
            native_owner,
        } = harness
            .kernel
            .split_task_gc_owner(&harness.pid)
            .expect("interpreter task is the exclusive execution owner");
        let mut task = harness
            .pool
            .split_task_gc_roots(&harness.pid)
            .expect("resident task");
        let process = table.get_mut(&harness.pid).expect("resident process");
        let (heap, scope) = RootScope::split_running(
            process,
            &mut task,
            native_owner,
            1,
            1,
            table_authorities,
        );
        let mut inventory = RootInventory::collect(scope, root_plan)
            .expect("count contract matches enumeration");
        assert!(
            heap.young_len() >= 38,
            "every seeded singleton root occupies two young words"
        );
        heap.gc_minor_roots(inventory.rootset_mut(), None);
        drop(inventory);

        {
            let task = harness
                .pool
                .get_task_mut(&harness.pid)
                .expect("resident task");
            assert_singleton(&task.interp.x_regs[0], 61);
            assert_singleton(&task.interp.y_stack[0], 62);
            assert_singleton(&task.interp.pdict[0].0, 63);
            assert_singleton(&task.interp.pdict[0].1, 64);
            assert_singleton(&task.interp.caught_stacktrace, 65);
            assert_singleton(
                &task.interp.exception.as_ref().expect("exception").value,
                66,
            );
            assert_singleton(&task.interp.pending_exception_from[0].class, 67);
            assert_singleton(&task.interp.pending_exception_from[0].value, 68);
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
        }
        let process = harness
            .kernel
            .table
            .get_mut(&harness.pid)
            .expect("resident process");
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
        assert_singleton(&rare.pending_pdict_writes[0].0, 77);
        assert_singleton(&rare.pending_pdict_writes[0].1, 78);
        assert_singleton(rare.io_opts.get(&io_key).expect("io option"), 79);
        drop(arena);
    }

    #[test]
    fn safe_prediction_and_collection_use_the_same_admitted_schema() {
        fn seed(harness: &mut Harness) {
            let task = harness.pool.get_task_mut(&harness.pid).expect("resident task");
            task.interp.x_regs[0] = heap_term(41);
            task.interp.x_regs[1] = Term::int(42);
            task.interp.y_stack = vec![heap_term(43)];
            task.interp.pdict.push((Term::int(44), heap_term(45)));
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
        harness
            .pool
            .get_task_mut(&harness.pid)
            .expect("resident task")
            .interp
            .yielding_bif = Some(Box::new(BadRootCountYield(heap_term(50))));
        let plan = RootCountPlan::running(
            harness
                .kernel
                .table
                .get(&harness.pid)
                .expect("resident process"),
            &harness
                .pool
                .get_task(&harness.pid)
                .expect("resident task")
                .interp,
            0,
            0,
        );
        let young_before = harness
            .kernel
            .table
            .get(&harness.pid)
            .expect("resident process")
            .heap
            .young_len();
        let TaskGcOwnerParts {
            table,
            table_authorities,
            native_owner,
        } = harness
            .kernel
            .split_task_gc_owner(&harness.pid)
            .expect("interpreter task is the exclusive execution owner");
        let mut task = harness
            .pool
            .split_task_gc_roots(&harness.pid)
            .expect("resident task");
        let process = table.get_mut(&harness.pid).expect("resident process");
        let (_, scope) = RootScope::split_running(
            process,
            &mut task,
            native_owner,
            0,
            0,
            table_authorities,
        );

        assert_eq!(
            RootInventory::collect(scope, plan).err(),
            Some(RootInventoryError {
                segment: RootCountSegment::Category(RootCategory::YieldingBif),
                declared: 0,
                observed: 1,
            })
        );
        assert_eq!(
            harness
                .kernel
                .table
                .get(&harness.pid)
                .expect("resident process")
                .heap
                .young_len(),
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
                    .table
                    .atom_table()
                    .intern(&format!("root_dense_io_{index}"))
                    .expect("test atom")
            })
            .collect();
        {
            let task = harness.pool.get_task_mut(&harness.pid).expect("resident task");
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
            task.interp.pending_exception_from = (0..ROOTS)
                .map(|index| PendingExceptionFrom {
                    module: "m".to_owned(),
                    function: "f".to_owned(),
                    arity: 0,
                    tracer: harness.pid.clone(),
                    class: heap_term((4_000 + index) as i64),
                    value: heap_term((5_000 + index) as i64),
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
            });
            task.interp.yielding_bif = Some(Box::new(ManyRootYield(
                (0..ROOTS)
                    .map(|index| heap_term((9_000 + index) as i64))
                    .collect(),
            )));
        }
        {
            let process = harness
                .kernel
                .table
                .get_mut(&harness.pid)
                .expect("resident process");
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
            rare.pending_pdict_writes = (0..ROOTS)
                .map(|index| {
                    (
                        heap_term((13_000 + index) as i64),
                        heap_term((14_000 + index) as i64),
                    )
                })
                .collect();
            for (index, key) in io_keys.into_iter().enumerate() {
                rare.io_opts
                    .insert(key, heap_term((15_000 + index) as i64));
            }
        }

        let plan = RootCountPlan::running(
            harness
                .kernel
                .table
                .get(&harness.pid)
                .expect("resident process"),
            &harness
                .pool
                .get_task(&harness.pid)
                .expect("resident task")
                .interp,
            X_ROOTS,
            ROOTS,
        );
        let capacity = plan.capacity();
        assert!(capacity > ROOTS * 10, "fixture must be root dense");
        let TaskGcOwnerParts {
            table,
            table_authorities,
            native_owner,
        } = harness
            .kernel
            .split_task_gc_owner(&harness.pid)
            .expect("interpreter task is the exclusive execution owner");
        let mut task = harness
            .pool
            .split_task_gc_roots(&harness.pid)
            .expect("resident task");
        let process = table.get_mut(&harness.pid).expect("resident process");
        let (_, scope) = RootScope::split_running(
            process,
            &mut task,
            native_owner,
            X_ROOTS,
            ROOTS,
            table_authorities,
        );
        let mut inventory = RootInventory::collect(scope, plan)
            .expect("every declared dense segment matches enumeration");

        assert_eq!(inventory.rootset_mut().len(), capacity);
    }

    #[cfg(feature = "unsafe-arena")]
    #[test]
    fn mailbox_capacity_hint_covers_roots_without_reserving_off_heap_entries() {
        const ON_HEAP: usize = 512;
        const OFF_HEAP: usize = 512;

        let mut harness = Harness::new();
        {
            let process = harness
                .kernel
                .table
                .get_mut(&harness.pid)
                .expect("resident process");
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
        }

        let plan = RootCountPlan::running_with_admission::<true>(
            harness
                .kernel
                .table
                .get(&harness.pid)
                .expect("resident process"),
            &harness
                .pool
                .get_task(&harness.pid)
                .expect("resident task")
                .interp,
            0,
            0,
        );
        let capacity = plan.capacity();
        let TaskGcOwnerParts {
            table,
            table_authorities,
            native_owner,
        } = harness
            .kernel
            .split_task_gc_owner(&harness.pid)
            .expect("interpreter task is the exclusive execution owner");
        let mut task = harness
            .pool
            .split_task_gc_roots(&harness.pid)
            .expect("resident task");
        let process = table.get_mut(&harness.pid).expect("resident process");
        let (_, scope) = RootScope::split_running(
            process,
            &mut task,
            native_owner,
            0,
            0,
            table_authorities,
        );
        let mut inventory = RootInventory::collect_with_admission::<true>(scope, plan)
            .expect("count contract matches enumeration");
        let root_count = inventory.report().counts().total();

        assert_eq!(inventory.rootset_mut().len(), root_count);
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
        harness
            .kernel
            .table
            .get_mut(&harness.pid)
            .expect("resident process")
            .inbox
            .push_message(heap_term(46), MsgToken::Undefined);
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
        {
            let task = harness.pool.get_task_mut(&harness.pid).expect("resident task");
            task.interp.x_regs[0] = Term::atom(erly_symbols::Atom::known("ok"));
            task.interp.x_regs[1] = heap_term(21);
            task.interp.y_stack = vec![heap_term(22), Term::int(23)];
        }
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
            RootCategory::Exception,
            RootCategory::PendingExceptionClass,
            RootCategory::PendingExceptionValue,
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
        let arena = {
            let process = harness
                .kernel
                .table
                .get_mut(&harness.pid)
                .expect("resident process");
            // SAFETY: the guard and every arena term remain owned by this
            // harness until after the hibernate collection and assertions.
            unsafe { process.heap.install_arena() }
        };
        {
            let task = harness.pool.get_task_mut(&harness.pid).expect("resident task");
            let caller_module = Arc::clone(&task.module);
            // H0's lifecycle contract requires the literal atom `ok` in X0;
            // that immediate cannot relocate. Mutable X-prefix relocation is
            // exercised by running and H3, while H0 exercises its full caller
            // stack and pending higher-order continuation below.
            task.interp.x_regs[0] = Term::atom(erly_symbols::Atom::known("ok"));
            task.interp.y_stack = vec![heap_term(82), heap_term(83)];
            task.interp.pdict.push((heap_term(84), heap_term(85)));
            task.interp.caught_stacktrace = heap_term(86);
            task.interp.pending_apply_fun.push(PendingApplyFun {
                continuation: ApplyFunContinuation::MapsUpdateWith3 {
                    pairs: vec![(heap_term(87), heap_term(88))],
                    key: heap_term(89),
                    idx: 0,
                },
                execution: ApplyFunExecution::Bytecode { entry_ip: 0 },
                resume_ip: 1,
            });
            task.interp.ho_caller_modules.push(caller_module);
        }
        let continuation = HibernateContinuation::ResumeCaller { resume_ip: 1 };
        let root_plan = RootCountPlan::hibernate(
            harness
                .kernel
                .table
                .get(&harness.pid)
                .expect("resident process"),
            &harness
                .pool
                .get_task(&harness.pid)
                .expect("resident task")
                .interp,
            continuation,
        );
        let TaskGcOwnerParts {
            table,
            table_authorities,
            native_owner,
        } = harness
            .kernel
            .split_task_gc_owner(&harness.pid)
            .expect("interpreter task is the exclusive execution owner");
        let mut task = harness
            .pool
            .split_task_gc_roots(&harness.pid)
            .expect("resident task");
        let process = table.get_mut(&harness.pid).expect("resident process");
        let (heap, scope) = RootScope::split_hibernate(
            process,
            &mut task,
            native_owner,
            continuation,
            table_authorities,
        );
        let mut inventory = RootInventory::collect(scope, root_plan)
            .expect("count contract matches enumeration");
        heap.hibernate_roots(inventory.rootset_mut(), None);
        drop(inventory);

        let task = harness.pool.get_task_mut(&harness.pid).expect("resident task");
        assert!(matches!(task.interp.x_regs[0].view(), dreamvm_term::ReprView::Atom(_)));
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
        drop(arena);
    }

    #[test]
    fn hibernate3_preserves_only_the_replacement_mfa_x_prefix() {
        let mut harness = Harness::new();
        {
            let task = harness.pool.get_task_mut(&harness.pid).expect("resident task");
            task.interp.x_regs[0] = heap_term(31);
            task.interp.x_regs[1] = Term::int(32);
            task.interp.x_regs[2] = heap_term(33);
            task.interp.y_stack.clear();
            task.interp.hibernating = true;
        }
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
        assert_eq!(counts.get(RootCategory::PendingApply), 0);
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
    fn hibernate3_rewrites_the_replacement_mfa_prefix() {
        let mut harness = Harness::new();
        let arena = {
            let process = harness
                .kernel
                .table
                .get_mut(&harness.pid)
                .expect("resident process");
            // SAFETY: the guard and every arena term remain owned by this
            // harness until after the hibernate collection and assertions.
            unsafe { process.heap.install_arena() }
        };
        {
            let task = harness.pool.get_task_mut(&harness.pid).expect("resident task");
            task.interp.x_regs[0] = heap_term(91);
            task.interp.x_regs[1] = heap_term(92);
            task.interp.x_regs[2] = Term::int(93);
            task.interp.pdict.push((heap_term(94), heap_term(95)));
            task.interp.caught_stacktrace = heap_term(96);
            task.interp.y_stack.clear();
            task.interp.hibernating = true;
        }
        let continuation = HibernateContinuation::ResumeMfa {
            resume_ip: 1,
            arity: 2,
        };
        let root_plan = RootCountPlan::hibernate(
            harness
                .kernel
                .table
                .get(&harness.pid)
                .expect("resident process"),
            &harness
                .pool
                .get_task(&harness.pid)
                .expect("resident task")
                .interp,
            continuation,
        );
        let TaskGcOwnerParts {
            table,
            table_authorities,
            native_owner,
        } = harness
            .kernel
            .split_task_gc_owner(&harness.pid)
            .expect("interpreter task is the exclusive execution owner");
        let mut task = harness
            .pool
            .split_task_gc_roots(&harness.pid)
            .expect("resident task");
        let process = table.get_mut(&harness.pid).expect("resident process");
        let (heap, scope) = RootScope::split_hibernate(
            process,
            &mut task,
            native_owner,
            continuation,
            table_authorities,
        );
        let mut inventory = RootInventory::collect(scope, root_plan)
            .expect("count contract matches enumeration");
        heap.hibernate_roots(inventory.rootset_mut(), None);
        drop(inventory);

        let task = harness.pool.get_task(&harness.pid).expect("resident task");
        assert_singleton(&task.interp.x_regs[0], 91);
        assert_singleton(&task.interp.x_regs[1], 92);
        assert_eq!(task.interp.x_regs[2].as_int(), Some(93));
        assert_singleton(&task.interp.pdict[0].0, 94);
        assert_singleton(&task.interp.pdict[0].1, 95);
        assert_singleton(&task.interp.caught_stacktrace, 96);
        drop(arena);
    }
}
