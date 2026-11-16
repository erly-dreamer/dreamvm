//! Feature-gated aggregate observation for explicit code-service work.
//!
//! The observer is VM-local, fixed-size, and content-blind. It retains no
//! module, application, function, process, address, term, or bytecode identity.
//! The carrier types remain available in every build so cross-crate context
//! layouts stay stable. Ordinary builds install no handle and compile out every
//! recording call. An observer-enabled runtime waits for code-service workers
//! to stop, then consumes the VM's snapshot exactly once.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Instant;

use crate::code_service::{CodeServiceOperation, ModuleStatusRequest};

/// Closed explicit-code operation classes in stable report order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum CodeServiceOperationKind {
    /// `code:ensure_loaded/1`.
    EnsureLoaded,
    /// `code:ensure_modules_loaded/1`.
    EnsureModulesLoaded,
    /// `code:load_file/1`.
    LoadFile,
    /// `code:load_abs/1`.
    LoadAbs,
    /// `code:load_binary/3`.
    LoadBinary,
    /// `code:atomic_load/1`.
    AtomicLoad,
    /// `erlang:finish_loading/1`.
    FinishLoading,
    /// Successful `erlang:finish_after_on_load/2` publication.
    FinishAfterOnLoad,
    /// `code:all_available/0`.
    AllAvailable,
    /// `code:module_status/0`.
    ModuleStatusAll,
    /// `code:module_status/1` with one module.
    ModuleStatusOne,
    /// `code:module_status/1` with a module list.
    ModuleStatusMany,
    /// `code:modified_modules/0`.
    ModifiedModules,
    /// `code:stick_dir/1` or `code:unstick_dir/1`.
    StickDir,
    /// `code:stick_mod/1` or `code:unstick_mod/1`.
    StickModule,
    /// The `code:add_path*` family.
    AddPath,
    /// The plural `code:add_paths*` family.
    AddPaths,
    /// `code:replace_path/2`.
    ReplacePath,
    /// `code:del_path/1`.
    DelPath,
    /// `code:set_path/1,2`.
    SetPath,
    /// `code:delete/1` or `erlang:delete_module/1`.
    Delete,
    /// `code:is_loaded/1`.
    IsLoaded,
    /// `code:which/1`.
    Which,
    /// `code:get_object_code/1`.
    GetObjectCode,
    /// `code:where_is_file/1`.
    WhereIsFile,
    /// The off-thread release-install validation query.
    ReleaseInstallCheck,
    /// Native diagnostic metadata from the exact VM code owner.
    NativeInfo,
}

impl CodeServiceOperationKind {
    /// Number of closed operation classes.
    pub const COUNT: usize = 27;

    /// Every operation class in stable report order.
    pub const ALL: [Self; Self::COUNT] = [
        Self::EnsureLoaded,
        Self::EnsureModulesLoaded,
        Self::LoadFile,
        Self::LoadAbs,
        Self::LoadBinary,
        Self::AtomicLoad,
        Self::FinishLoading,
        Self::FinishAfterOnLoad,
        Self::AllAvailable,
        Self::ModuleStatusAll,
        Self::ModuleStatusOne,
        Self::ModuleStatusMany,
        Self::ModifiedModules,
        Self::StickDir,
        Self::StickModule,
        Self::AddPath,
        Self::AddPaths,
        Self::ReplacePath,
        Self::DelPath,
        Self::SetPath,
        Self::Delete,
        Self::IsLoaded,
        Self::Which,
        Self::GetObjectCode,
        Self::WhereIsFile,
        Self::ReleaseInstallCheck,
        Self::NativeInfo,
    ];

    /// Stable report name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::EnsureLoaded => "ensure_loaded",
            Self::EnsureModulesLoaded => "ensure_modules_loaded",
            Self::LoadFile => "load_file",
            Self::LoadAbs => "load_abs",
            Self::LoadBinary => "load_binary",
            Self::AtomicLoad => "atomic_load",
            Self::FinishLoading => "finish_loading",
            Self::FinishAfterOnLoad => "finish_after_on_load",
            Self::AllAvailable => "all_available",
            Self::ModuleStatusAll => "module_status_all",
            Self::ModuleStatusOne => "module_status_one",
            Self::ModuleStatusMany => "module_status_many",
            Self::ModifiedModules => "modified_modules",
            Self::StickDir => "stick_dir",
            Self::StickModule => "stick_module",
            Self::AddPath => "add_path",
            Self::AddPaths => "add_paths",
            Self::ReplacePath => "replace_path",
            Self::DelPath => "del_path",
            Self::SetPath => "set_path",
            Self::Delete => "delete",
            Self::IsLoaded => "is_loaded",
            Self::Which => "which",
            Self::GetObjectCode => "get_object_code",
            Self::WhereIsFile => "where_is_file",
            Self::ReleaseInstallCheck => "release_install_check",
            Self::NativeInfo => "native_info",
        }
    }

    const fn index(self) -> usize {
        self as usize
    }
}

/// Synchronous compatibility paths that bypass a trapped submission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum CodeServiceFallback {
    /// A recognized `code:*` call had invalid arguments.
    InvalidCodeArguments,
    /// A normalized `code:*` call ran in a context without the service.
    CodeServiceUnavailable,
    /// A normalized `code:*` call had no current caller identity.
    CallerUnavailable,
}

impl CodeServiceFallback {
    /// Number of closed fallback classes.
    pub const COUNT: usize = 3;

    /// Every fallback in stable report order.
    pub const ALL: [Self; Self::COUNT] = [
        Self::InvalidCodeArguments,
        Self::CodeServiceUnavailable,
        Self::CallerUnavailable,
    ];

    /// Stable report name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::InvalidCodeArguments => "invalid_code_arguments",
            Self::CodeServiceUnavailable => "code_service_unavailable",
            Self::CallerUnavailable => "caller_unavailable",
        }
    }

    const fn index(self) -> usize {
        self as usize
    }
}

/// Terminal classification for one trapped submission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum CodeServiceTerminal {
    /// The service sent a success or typed error reply.
    Reply,
    /// The caller dropped its receiver during terminal delivery.
    ReplyDropped,
    /// Caller interest ended before the operation was claimed.
    CancelledQueued,
    /// Caller interest ended after the serialized operation was claimed.
    CancelledActive,
    /// A concurrent-query worker could not be started.
    QueryWorkerSpawnFailed,
}

impl CodeServiceTerminal {
    /// Number of closed terminal classes.
    pub const COUNT: usize = 5;

    /// Every terminal in stable report order.
    pub const ALL: [Self; Self::COUNT] = [
        Self::Reply,
        Self::ReplyDropped,
        Self::CancelledQueued,
        Self::CancelledActive,
        Self::QueryWorkerSpawnFailed,
    ];

    /// Stable report name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Reply => "reply",
            Self::ReplyDropped => "reply_dropped",
            Self::CancelledQueued => "cancelled_queued",
            Self::CancelledActive => "cancelled_active",
            Self::QueryWorkerSpawnFailed => "query_worker_spawn_failed",
        }
    }

    const fn index(self) -> usize {
        self as usize
    }
}

/// Monotonic start instant retained only in an observer build.
#[derive(Clone, Copy, Debug)]
pub struct CodeServiceTimer(Instant);

/// Content-blind metadata for one trapped submission.
#[derive(Clone, Copy, Debug)]
pub struct CodeServiceObservationTicket {
    kind: CodeServiceOperationKind,
    whole: CodeServiceTimer,
}

impl CodeServiceObservationTicket {
    /// Closed operation class carried by this submission.
    #[must_use]
    pub const fn kind(self) -> CodeServiceOperationKind {
        self.kind
    }
}

/// Fixed aggregate for one operation class.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CodeServiceOperationSnapshot {
    submissions: u64,
    serialized_claims: u64,
    concurrent_query_claims: u64,
    terminals: [u64; CodeServiceTerminal::COUNT],
    requested_modules: u64,
    max_requested_module_batch: u64,
    prepared_modules: u64,
    max_prepared_module_batch: u64,
    preparation_failures: u64,
    worker_starts: u64,
    worker_completions: u64,
    worker_panics: u64,
    queue_wait_ns: u64,
    max_queue_wait_ns: u64,
    preparation_ns: u64,
    max_preparation_ns: u64,
    apply_ns: u64,
    max_apply_ns: u64,
    whole_operation_ns: u64,
    max_whole_operation_ns: u64,
    code_server_lock_acquisitions: u64,
    code_server_lock_wait_ns: u64,
    max_code_server_lock_wait_ns: u64,
}

impl CodeServiceOperationSnapshot {
    /// Trapped submissions in this class.
    #[must_use]
    pub const fn submissions(self) -> u64 {
        self.submissions
    }

    /// Serialized mutation-lane claims.
    #[must_use]
    pub const fn serialized_claims(self) -> u64 {
        self.serialized_claims
    }

    /// Concurrent read-only query claims.
    #[must_use]
    pub const fn concurrent_query_claims(self) -> u64 {
        self.concurrent_query_claims
    }

    /// Terminal count for one closed outcome.
    #[must_use]
    pub const fn terminal(self, terminal: CodeServiceTerminal) -> u64 {
        self.terminals[terminal.index()]
    }

    /// Sum of every terminal class.
    #[must_use]
    pub fn terminal_count(self) -> u64 {
        self.terminals.iter().copied().sum()
    }

    /// Requested load-module count.
    #[must_use]
    pub const fn requested_modules(self) -> u64 {
        self.requested_modules
    }

    /// Largest requested load batch.
    #[must_use]
    pub const fn max_requested_module_batch(self) -> u64 {
        self.max_requested_module_batch
    }

    /// Successfully prepared load-module count.
    #[must_use]
    pub const fn prepared_modules(self) -> u64 {
        self.prepared_modules
    }

    /// Largest successfully prepared load batch.
    #[must_use]
    pub const fn max_prepared_module_batch(self) -> u64 {
        self.max_prepared_module_batch
    }

    /// Preparation errors, including contained worker panics.
    #[must_use]
    pub const fn preparation_failures(self) -> u64 {
        self.preparation_failures
    }

    /// Worker bodies started for this operation.
    #[must_use]
    pub const fn worker_starts(self) -> u64 {
        self.worker_starts
    }

    /// Worker bodies that left their guard.
    #[must_use]
    pub const fn worker_completions(self) -> u64 {
        self.worker_completions
    }

    /// Worker panics contained by the code-service boundary.
    #[must_use]
    pub const fn worker_panics(self) -> u64 {
        self.worker_panics
    }

    /// Sum of submission-to-claim monotonic wall time.
    #[must_use]
    pub const fn queue_wait_ns(self) -> u64 {
        self.queue_wait_ns
    }

    /// Maximum submission-to-claim monotonic wall time.
    #[must_use]
    pub const fn max_queue_wait_ns(self) -> u64 {
        self.max_queue_wait_ns
    }

    /// Sum of worker preparation monotonic wall time.
    #[must_use]
    pub const fn preparation_ns(self) -> u64 {
        self.preparation_ns
    }

    /// Maximum worker preparation monotonic wall time.
    #[must_use]
    pub const fn max_preparation_ns(self) -> u64 {
        self.max_preparation_ns
    }

    /// Sum of preparation-delivery-to-terminal monotonic wall time.
    #[must_use]
    pub const fn apply_ns(self) -> u64 {
        self.apply_ns
    }

    /// Maximum preparation-delivery-to-terminal monotonic wall time.
    #[must_use]
    pub const fn max_apply_ns(self) -> u64 {
        self.max_apply_ns
    }

    /// Sum of submission-to-terminal monotonic wall time.
    #[must_use]
    pub const fn whole_operation_ns(self) -> u64 {
        self.whole_operation_ns
    }

    /// Maximum submission-to-terminal monotonic wall time.
    #[must_use]
    pub const fn max_whole_operation_ns(self) -> u64 {
        self.max_whole_operation_ns
    }

    /// Code-server mutex acquisitions made inside the explicit service.
    #[must_use]
    pub const fn code_server_lock_acquisitions(self) -> u64 {
        self.code_server_lock_acquisitions
    }

    /// Sum of monotonic wall time waiting for those mutex acquisitions.
    #[must_use]
    pub const fn code_server_lock_wait_ns(self) -> u64 {
        self.code_server_lock_wait_ns
    }

    /// Maximum wait for one code-server mutex acquisition.
    #[must_use]
    pub const fn max_code_server_lock_wait_ns(self) -> u64 {
        self.max_code_server_lock_wait_ns
    }
}

/// Complete fixed-size VM code-service snapshot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CodeServiceObservationSnapshot {
    operations: [CodeServiceOperationSnapshot; CodeServiceOperationKind::COUNT],
    fallbacks: [u64; CodeServiceFallback::COUNT],
    saturated: bool,
}

impl CodeServiceObservationSnapshot {
    /// Snapshot for one closed operation class.
    #[must_use]
    pub const fn operation(&self, kind: CodeServiceOperationKind) -> CodeServiceOperationSnapshot {
        self.operations[kind.index()]
    }

    /// Count for one synchronous compatibility path.
    #[must_use]
    pub const fn fallback(&self, fallback: CodeServiceFallback) -> u64 {
        self.fallbacks[fallback.index()]
    }

    /// Whether any saturating sum exceeded `u64` capacity.
    #[must_use]
    pub const fn saturated(&self) -> bool {
        self.saturated
    }

    /// Whether every trapped submission reached exactly one terminal.
    #[must_use]
    pub fn terminals_conserve(&self) -> bool {
        self.operations
            .iter()
            .all(|row| row.submissions == row.terminal_count())
    }
}

struct AtomicOperationRow {
    submissions: AtomicU64,
    serialized_claims: AtomicU64,
    concurrent_query_claims: AtomicU64,
    terminals: [AtomicU64; CodeServiceTerminal::COUNT],
    requested_modules: AtomicU64,
    max_requested_module_batch: AtomicU64,
    prepared_modules: AtomicU64,
    max_prepared_module_batch: AtomicU64,
    preparation_failures: AtomicU64,
    worker_starts: AtomicU64,
    worker_completions: AtomicU64,
    worker_panics: AtomicU64,
    queue_wait_ns: AtomicU64,
    max_queue_wait_ns: AtomicU64,
    preparation_ns: AtomicU64,
    max_preparation_ns: AtomicU64,
    apply_ns: AtomicU64,
    max_apply_ns: AtomicU64,
    whole_operation_ns: AtomicU64,
    max_whole_operation_ns: AtomicU64,
    code_server_lock_acquisitions: AtomicU64,
    code_server_lock_wait_ns: AtomicU64,
    max_code_server_lock_wait_ns: AtomicU64,
}

impl Default for AtomicOperationRow {
    fn default() -> Self {
        Self {
            submissions: AtomicU64::new(0),
            serialized_claims: AtomicU64::new(0),
            concurrent_query_claims: AtomicU64::new(0),
            terminals: std::array::from_fn(|_| AtomicU64::new(0)),
            requested_modules: AtomicU64::new(0),
            max_requested_module_batch: AtomicU64::new(0),
            prepared_modules: AtomicU64::new(0),
            max_prepared_module_batch: AtomicU64::new(0),
            preparation_failures: AtomicU64::new(0),
            worker_starts: AtomicU64::new(0),
            worker_completions: AtomicU64::new(0),
            worker_panics: AtomicU64::new(0),
            queue_wait_ns: AtomicU64::new(0),
            max_queue_wait_ns: AtomicU64::new(0),
            preparation_ns: AtomicU64::new(0),
            max_preparation_ns: AtomicU64::new(0),
            apply_ns: AtomicU64::new(0),
            max_apply_ns: AtomicU64::new(0),
            whole_operation_ns: AtomicU64::new(0),
            max_whole_operation_ns: AtomicU64::new(0),
            code_server_lock_acquisitions: AtomicU64::new(0),
            code_server_lock_wait_ns: AtomicU64::new(0),
            max_code_server_lock_wait_ns: AtomicU64::new(0),
        }
    }
}

/// VM-local fixed aggregate shared with scheduler and blocking worker threads.
pub struct CodeServiceObservation {
    operations: [AtomicOperationRow; CodeServiceOperationKind::COUNT],
    fallbacks: [AtomicU64; CodeServiceFallback::COUNT],
    saturated: AtomicBool,
    active_workers: AtomicU64,
    worker_wait: Mutex<()>,
    worker_idle: Condvar,
}

impl Default for CodeServiceObservation {
    fn default() -> Self {
        Self {
            operations: std::array::from_fn(|_| AtomicOperationRow::default()),
            fallbacks: std::array::from_fn(|_| AtomicU64::new(0)),
            saturated: AtomicBool::new(false),
            active_workers: AtomicU64::new(0),
            worker_wait: Mutex::new(()),
            worker_idle: Condvar::new(),
        }
    }
}

impl CodeServiceObservation {
    /// Begin one trapped submission and retain no request identity or content.
    #[must_use]
    pub fn begin_submission(
        &self,
        operation: &CodeServiceOperation,
    ) -> CodeServiceObservationTicket {
        let kind = operation.observation_kind();
        let requested_modules = operation.observation_requested_modules();
        let row = self.row(kind);
        self.add(&row.submissions, 1);
        self.add(&row.requested_modules, requested_modules);
        if requested_modules > 0 {
            row.max_requested_module_batch
                .fetch_max(requested_modules, Ordering::Relaxed);
        }
        CodeServiceObservationTicket {
            kind,
            whole: self.start_timer(),
        }
    }

    /// Record one synchronous compatibility path.
    pub fn record_fallback(&self, fallback: CodeServiceFallback) {
        self.add(&self.fallbacks[fallback.index()], 1);
    }

    /// Record one serialized claim and its queue wait.
    pub fn record_serialized_claim(&self, ticket: CodeServiceObservationTicket) {
        let row = self.row(ticket.kind);
        self.add(&row.serialized_claims, 1);
        self.record_duration(&row.queue_wait_ns, &row.max_queue_wait_ns, ticket.whole);
    }

    /// Record one concurrent query claim and its queue wait.
    pub fn record_concurrent_query_claim(&self, ticket: CodeServiceObservationTicket) {
        let row = self.row(ticket.kind);
        self.add(&row.concurrent_query_claims, 1);
        self.record_duration(&row.queue_wait_ns, &row.max_queue_wait_ns, ticket.whole);
    }

    /// Start one monotonic interval.
    #[must_use]
    pub fn start_timer(&self) -> CodeServiceTimer {
        CodeServiceTimer(Instant::now())
    }

    /// Reserve one submitted worker before handing it to an executor.
    ///
    /// Reserving before submission makes a stopped snapshot wait for queued
    /// worker bodies that have not started yet.
    #[must_use]
    pub fn reserve_worker(
        self: &std::sync::Arc<Self>,
        ticket: CodeServiceObservationTicket,
    ) -> (CodeServiceWorkerSubmission, CodeServiceWorkerGuard) {
        self.active_workers.fetch_add(1, Ordering::AcqRel);
        let state = std::sync::Arc::new(CodeServiceWorkerReservationState {
            observation: std::sync::Arc::clone(self),
            ticket,
            phase: Mutex::new(CodeServiceWorkerPhase::Reserved),
        });
        (
            CodeServiceWorkerSubmission {
                state: std::sync::Arc::clone(&state),
                resolved: false,
            },
            CodeServiceWorkerGuard { state },
        )
    }

    /// Record one preparation interval and its successfully prepared modules.
    pub fn record_preparation(
        &self,
        ticket: CodeServiceObservationTicket,
        timer: CodeServiceTimer,
        prepared_modules: usize,
        failed: bool,
    ) {
        let row = self.row(ticket.kind);
        self.record_duration(&row.preparation_ns, &row.max_preparation_ns, timer);
        let prepared_modules = usize_u64(prepared_modules);
        self.add(&row.prepared_modules, prepared_modules);
        if prepared_modules > 0 {
            row.max_prepared_module_batch
                .fetch_max(prepared_modules, Ordering::Relaxed);
        }
        if failed {
            self.add(&row.preparation_failures, 1);
        }
    }

    /// Record a worker panic contained by the code-service boundary.
    pub fn record_worker_panic(&self, ticket: CodeServiceObservationTicket) {
        self.add(&self.row(ticket.kind).worker_panics, 1);
    }

    /// Record one code-server mutex acquisition owned by this service.
    pub fn record_code_server_lock(&self, kind: CodeServiceOperationKind, timer: CodeServiceTimer) {
        let row = self.row(kind);
        self.add(&row.code_server_lock_acquisitions, 1);
        self.record_duration(
            &row.code_server_lock_wait_ns,
            &row.max_code_server_lock_wait_ns,
            timer,
        );
    }

    /// Record one terminal and the optional apply interval.
    pub fn record_terminal(
        &self,
        ticket: CodeServiceObservationTicket,
        terminal: CodeServiceTerminal,
        apply: Option<CodeServiceTimer>,
    ) {
        let row = self.row(ticket.kind);
        self.add(&row.terminals[terminal.index()], 1);
        self.record_duration(
            &row.whole_operation_ns,
            &row.max_whole_operation_ns,
            ticket.whole,
        );
        if let Some(apply) = apply {
            self.record_duration(&row.apply_ns, &row.max_apply_ns, apply);
        }
    }

    /// Wait for every code-service worker to leave, then consume and reset.
    #[must_use]
    pub fn wait_for_workers_and_take(&self) -> CodeServiceObservationSnapshot {
        let mut guard = self
            .worker_wait
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while self.active_workers.load(Ordering::Acquire) != 0 {
            guard = self
                .worker_idle
                .wait(guard)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        drop(guard);
        self.take()
    }

    fn row(&self, kind: CodeServiceOperationKind) -> &AtomicOperationRow {
        &self.operations[kind.index()]
    }

    fn record_duration(&self, sum: &AtomicU64, max: &AtomicU64, timer: CodeServiceTimer) {
        let elapsed = u64::try_from(timer.0.elapsed().as_nanos()).unwrap_or(u64::MAX);
        self.add(sum, elapsed);
        max.fetch_max(elapsed, Ordering::Relaxed);
    }

    fn add(&self, value: &AtomicU64, amount: u64) {
        if amount == 0 {
            return;
        }
        if value
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |old| {
                old.checked_add(amount).or(Some(u64::MAX))
            })
            .is_ok_and(|old| old.checked_add(amount).is_none())
        {
            self.saturated.store(true, Ordering::Relaxed);
        }
    }

    fn release_worker(&self) {
        let previous = self.active_workers.fetch_sub(1, Ordering::AcqRel);
        debug_assert!(previous > 0, "code-service worker count underflow");
        if previous == 1 {
            let _guard = self
                .worker_wait
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.worker_idle.notify_all();
        }
    }

    fn take(&self) -> CodeServiceObservationSnapshot {
        let operations = std::array::from_fn(|index| {
            let row = &self.operations[index];
            CodeServiceOperationSnapshot {
                submissions: row.submissions.swap(0, Ordering::Relaxed),
                serialized_claims: row.serialized_claims.swap(0, Ordering::Relaxed),
                concurrent_query_claims: row.concurrent_query_claims.swap(0, Ordering::Relaxed),
                terminals: std::array::from_fn(|terminal| {
                    row.terminals[terminal].swap(0, Ordering::Relaxed)
                }),
                requested_modules: row.requested_modules.swap(0, Ordering::Relaxed),
                max_requested_module_batch: row
                    .max_requested_module_batch
                    .swap(0, Ordering::Relaxed),
                prepared_modules: row.prepared_modules.swap(0, Ordering::Relaxed),
                max_prepared_module_batch: row.max_prepared_module_batch.swap(0, Ordering::Relaxed),
                preparation_failures: row.preparation_failures.swap(0, Ordering::Relaxed),
                worker_starts: row.worker_starts.swap(0, Ordering::Relaxed),
                worker_completions: row.worker_completions.swap(0, Ordering::Relaxed),
                worker_panics: row.worker_panics.swap(0, Ordering::Relaxed),
                queue_wait_ns: row.queue_wait_ns.swap(0, Ordering::Relaxed),
                max_queue_wait_ns: row.max_queue_wait_ns.swap(0, Ordering::Relaxed),
                preparation_ns: row.preparation_ns.swap(0, Ordering::Relaxed),
                max_preparation_ns: row.max_preparation_ns.swap(0, Ordering::Relaxed),
                apply_ns: row.apply_ns.swap(0, Ordering::Relaxed),
                max_apply_ns: row.max_apply_ns.swap(0, Ordering::Relaxed),
                whole_operation_ns: row.whole_operation_ns.swap(0, Ordering::Relaxed),
                max_whole_operation_ns: row.max_whole_operation_ns.swap(0, Ordering::Relaxed),
                code_server_lock_acquisitions: row
                    .code_server_lock_acquisitions
                    .swap(0, Ordering::Relaxed),
                code_server_lock_wait_ns: row.code_server_lock_wait_ns.swap(0, Ordering::Relaxed),
                max_code_server_lock_wait_ns: row
                    .max_code_server_lock_wait_ns
                    .swap(0, Ordering::Relaxed),
            }
        });
        let fallbacks =
            std::array::from_fn(|index| self.fallbacks[index].swap(0, Ordering::Relaxed));
        CodeServiceObservationSnapshot {
            operations,
            fallbacks,
            saturated: self.saturated.swap(false, Ordering::Relaxed),
        }
    }
}

#[derive(Clone, Copy)]
enum CodeServiceWorkerPhase {
    Reserved,
    Accepted,
    Started,
    DroppedBeforeAccept,
    Resolved,
}

struct CodeServiceWorkerReservationState {
    observation: std::sync::Arc<CodeServiceObservation>,
    ticket: CodeServiceObservationTicket,
    phase: Mutex<CodeServiceWorkerPhase>,
}

impl CodeServiceWorkerReservationState {
    fn with_phase<T>(&self, update: impl FnOnce(&mut CodeServiceWorkerPhase) -> T) -> T {
        let mut phase = self
            .phase
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        update(&mut phase)
    }

    fn record_cancelled_before_start(&self) {
        self.observation
            .record_terminal(self.ticket, CodeServiceTerminal::CancelledActive, None);
        self.observation.release_worker();
    }
}

/// Submission-side proof that an executor accepted or rejected reserved work.
///
/// Dropping this proof without an explicit spawn failure treats the executor
/// submission as accepted. If the worker closure was already dropped without
/// starting, that transition records one active-cancellation terminal.
pub struct CodeServiceWorkerSubmission {
    state: std::sync::Arc<CodeServiceWorkerReservationState>,
    resolved: bool,
}

impl CodeServiceWorkerSubmission {
    /// Mark the worker closure as accepted by its executor.
    pub fn accepted(mut self) {
        self.resolve_accepted();
        self.resolved = true;
    }

    /// Release a reservation after the executor explicitly rejects submission.
    ///
    /// The caller retains ownership of the operation's terminal because a
    /// concurrent query and a serialized operation have different failure
    /// replies. The worker guard cannot record a cancellation terminal for this
    /// explicit rejection.
    pub fn spawn_failed(mut self) {
        self.resolved = true;
        self.state.with_phase(|phase| match *phase {
            CodeServiceWorkerPhase::Reserved | CodeServiceWorkerPhase::DroppedBeforeAccept => {
                *phase = CodeServiceWorkerPhase::Resolved;
            }
            CodeServiceWorkerPhase::Accepted
            | CodeServiceWorkerPhase::Started
            | CodeServiceWorkerPhase::Resolved => {
                panic!("accepted code-service worker reported spawn failure")
            }
        });
        self.state.observation.release_worker();
    }

    fn resolve_accepted(&self) {
        let cancelled = self.state.with_phase(|phase| match *phase {
            CodeServiceWorkerPhase::Reserved => {
                *phase = CodeServiceWorkerPhase::Accepted;
                false
            }
            CodeServiceWorkerPhase::DroppedBeforeAccept => {
                *phase = CodeServiceWorkerPhase::Resolved;
                true
            }
            CodeServiceWorkerPhase::Accepted
            | CodeServiceWorkerPhase::Started
            | CodeServiceWorkerPhase::Resolved => false,
        });
        if cancelled {
            self.state.record_cancelled_before_start();
        }
    }
}

impl Drop for CodeServiceWorkerSubmission {
    fn drop(&mut self) {
        if !self.resolved {
            self.resolve_accepted();
        }
    }
}

/// Worker-side guard proving one reservation starts or selects cancellation.
pub struct CodeServiceWorkerGuard {
    state: std::sync::Arc<CodeServiceWorkerReservationState>,
}

impl CodeServiceWorkerGuard {
    /// Mark the reserved worker body as started.
    #[must_use]
    pub fn start(self) -> Self {
        self.state.with_phase(|phase| match *phase {
            CodeServiceWorkerPhase::Reserved | CodeServiceWorkerPhase::Accepted => {
                *phase = CodeServiceWorkerPhase::Started;
            }
            _ => panic!("code-service worker started after reservation resolved"),
        });
        self.state.observation.add(
            &self
                .state
                .observation
                .row(self.state.ticket.kind)
                .worker_starts,
            1,
        );
        self
    }
}

impl Drop for CodeServiceWorkerGuard {
    fn drop(&mut self) {
        enum Resolution {
            None,
            Cancelled,
            Completed,
        }

        let resolution = self.state.with_phase(|phase| match *phase {
            CodeServiceWorkerPhase::Reserved => {
                *phase = CodeServiceWorkerPhase::DroppedBeforeAccept;
                Resolution::None
            }
            CodeServiceWorkerPhase::Accepted => {
                *phase = CodeServiceWorkerPhase::Resolved;
                Resolution::Cancelled
            }
            CodeServiceWorkerPhase::Started => {
                *phase = CodeServiceWorkerPhase::Resolved;
                Resolution::Completed
            }
            CodeServiceWorkerPhase::Resolved => Resolution::None,
            CodeServiceWorkerPhase::DroppedBeforeAccept => {
                panic!("code-service worker guard dropped twice")
            }
        });
        match resolution {
            Resolution::None => {}
            Resolution::Cancelled => self.state.record_cancelled_before_start(),
            Resolution::Completed => {
                self.state.observation.add(
                    &self
                        .state
                        .observation
                        .row(self.state.ticket.kind)
                        .worker_completions,
                    1,
                );
                self.state.observation.release_worker();
            }
        }
    }
}

impl CodeServiceOperation {
    fn observation_kind(&self) -> CodeServiceOperationKind {
        match self {
            Self::NativeInfo(_) => CodeServiceOperationKind::NativeInfo,
            Self::EnsureLoaded(_) | Self::BootEnsureLoaded { .. } => {
                CodeServiceOperationKind::EnsureLoaded
            }
            Self::EnsureModulesLoaded(_) | Self::BootEnsureModulesLoaded { .. } => {
                CodeServiceOperationKind::EnsureModulesLoaded
            }
            Self::LoadFile(_) => CodeServiceOperationKind::LoadFile,
            Self::LoadAbs { .. } => CodeServiceOperationKind::LoadAbs,
            Self::LoadBinary { .. } => CodeServiceOperationKind::LoadBinary,
            Self::AtomicLoad(_) => CodeServiceOperationKind::AtomicLoad,
            Self::FinishLoading { .. } => CodeServiceOperationKind::FinishLoading,
            Self::FinishAfterOnLoad(_) => CodeServiceOperationKind::FinishAfterOnLoad,
            Self::AllAvailable => CodeServiceOperationKind::AllAvailable,
            Self::ModuleStatus(ModuleStatusRequest::All) => {
                CodeServiceOperationKind::ModuleStatusAll
            }
            Self::ModuleStatus(ModuleStatusRequest::One(_)) => {
                CodeServiceOperationKind::ModuleStatusOne
            }
            Self::ModuleStatus(ModuleStatusRequest::Many(_)) => {
                CodeServiceOperationKind::ModuleStatusMany
            }
            Self::ModifiedModules => CodeServiceOperationKind::ModifiedModules,
            Self::StickDir { .. } => CodeServiceOperationKind::StickDir,
            Self::StickModule { .. } => CodeServiceOperationKind::StickModule,
            Self::AddPath { .. } => CodeServiceOperationKind::AddPath,
            Self::AddPaths { .. } => CodeServiceOperationKind::AddPaths,
            Self::ReplacePath { .. } => CodeServiceOperationKind::ReplacePath,
            Self::DelPath(_) => CodeServiceOperationKind::DelPath,
            Self::SetPath(_) => CodeServiceOperationKind::SetPath,
            Self::Delete { .. } => CodeServiceOperationKind::Delete,
            Self::IsLoaded(_) => CodeServiceOperationKind::IsLoaded,
            Self::Which(_) => CodeServiceOperationKind::Which,
            Self::GetObjectCode(_) => CodeServiceOperationKind::GetObjectCode,
            Self::WhereIsFile(_) => CodeServiceOperationKind::WhereIsFile,
            Self::ReleaseInstallCheck { .. } => CodeServiceOperationKind::ReleaseInstallCheck,
        }
    }

    fn observation_requested_modules(&self) -> u64 {
        let count = match self {
            Self::EnsureLoaded(_)
            | Self::BootEnsureLoaded { .. }
            | Self::LoadFile(_)
            | Self::LoadAbs { .. }
            | Self::LoadBinary { .. } => 1,
            Self::EnsureModulesLoaded(modules) | Self::BootEnsureModulesLoaded { modules, .. } => {
                modules.len()
            }
            Self::AtomicLoad(inputs) => inputs.len(),

            Self::FinishLoading { handles, .. } => handles.len(),
            Self::FinishAfterOnLoad(_) => 1,

            Self::NativeInfo(_) => 0,
            Self::AllAvailable
            | Self::ModuleStatus(_)
            | Self::ModifiedModules
            | Self::StickDir { .. }
            | Self::StickModule { .. }
            | Self::AddPath { .. }
            | Self::AddPaths { .. }
            | Self::ReplacePath { .. }
            | Self::DelPath(_)
            | Self::SetPath(_)
            | Self::Delete { .. }
            | Self::IsLoaded(_)
            | Self::Which(_)
            | Self::GetObjectCode(_)
            | Self::WhereIsFile(_)
            | Self::ReleaseInstallCheck { .. } => 0,
        };
        usize_u64(count)
    }
}

fn usize_u64(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Barrier};
    use std::thread;

    use super::*;
    use erly_symbols::Atom;

    fn ensure_loaded() -> CodeServiceOperation {
        CodeServiceOperation::EnsureLoaded(Atom::from_utf8(b"sample").expect("atom"))
    }

    #[test]
    fn closed_rows_conserve_and_take_resets() {
        let observation = Arc::new(CodeServiceObservation::default());
        let ticket = observation.begin_submission(&ensure_loaded());
        observation.record_serialized_claim(ticket);
        let preparation = observation.start_timer();
        {
            let (submission, worker) = observation.reserve_worker(ticket);
            submission.accepted();
            let _worker = worker.start();
            observation.record_preparation(ticket, preparation, 1, false);
        }
        let apply = observation.start_timer();
        observation.record_terminal(ticket, CodeServiceTerminal::Reply, Some(apply));
        observation.record_fallback(CodeServiceFallback::InvalidCodeArguments);

        let snapshot = observation.wait_for_workers_and_take();
        let row = snapshot.operation(CodeServiceOperationKind::EnsureLoaded);
        assert_eq!(row.submissions(), 1);
        assert_eq!(row.serialized_claims(), 1);
        assert_eq!(row.worker_starts(), 1);
        assert_eq!(row.worker_completions(), 1);
        assert_eq!(row.requested_modules(), 1);
        assert_eq!(row.prepared_modules(), 1);
        assert_eq!(row.terminal(CodeServiceTerminal::Reply), 1);
        assert!(snapshot.terminals_conserve());
        assert_eq!(
            snapshot.fallback(CodeServiceFallback::InvalidCodeArguments),
            1
        );
        assert_eq!(
            observation.wait_for_workers_and_take(),
            CodeServiceObservationSnapshot::default()
        );
    }

    #[test]
    fn stopped_take_waits_for_worker_guard() {
        let observation = Arc::new(CodeServiceObservation::default());
        let ticket = observation.begin_submission(&ensure_loaded());
        let (submission, reservation) = observation.reserve_worker(ticket);
        submission.accepted();
        let entered = Arc::new(Barrier::new(2));
        let worker_entered = Arc::clone(&entered);
        let worker = thread::spawn(move || {
            let _worker = reservation.start();
            worker_entered.wait();
        });
        entered.wait();
        let snapshot = observation.wait_for_workers_and_take();
        worker.join().expect("worker");
        let row = snapshot.operation(CodeServiceOperationKind::EnsureLoaded);
        assert_eq!(row.worker_starts(), 1);
        assert_eq!(row.worker_completions(), 1);
    }

    #[test]
    fn accepted_unstarted_worker_selects_one_terminal_and_releases_take() {
        let observation = Arc::new(CodeServiceObservation::default());
        let ticket = observation.begin_submission(&ensure_loaded());
        let (submission, worker) = observation.reserve_worker(ticket);
        submission.accepted();
        drop(worker);

        let snapshot = observation.wait_for_workers_and_take();
        let row = snapshot.operation(CodeServiceOperationKind::EnsureLoaded);
        assert_eq!(row.worker_starts(), 0);
        assert_eq!(row.worker_completions(), 0);
        assert_eq!(row.terminal(CodeServiceTerminal::CancelledActive), 1);
        assert_eq!(row.terminal_count(), 1);
        assert!(snapshot.terminals_conserve());
    }

    #[test]
    fn explicit_spawn_failure_releases_without_selecting_a_terminal() {
        let observation = Arc::new(CodeServiceObservation::default());
        let ticket = observation.begin_submission(&ensure_loaded());
        let (submission, worker) = observation.reserve_worker(ticket);
        drop(worker);
        submission.spawn_failed();
        observation.record_preparation(ticket, observation.start_timer(), 0, true);
        observation.record_terminal(ticket, CodeServiceTerminal::QueryWorkerSpawnFailed, None);

        let snapshot = observation.wait_for_workers_and_take();
        let row = snapshot.operation(CodeServiceOperationKind::EnsureLoaded);
        assert_eq!(row.worker_starts(), 0);
        assert_eq!(row.worker_completions(), 0);
        assert_eq!(row.preparation_failures(), 1);
        assert_eq!(row.terminal(CodeServiceTerminal::QueryWorkerSpawnFailed), 1);
        assert_eq!(row.terminal_count(), 1);
        assert!(snapshot.terminals_conserve());
    }

    #[test]
    fn caught_worker_panic_releases_stopped_take() {
        let observation = Arc::new(CodeServiceObservation::default());
        let ticket = observation.begin_submission(&ensure_loaded());
        let (submission, reservation) = observation.reserve_worker(ticket);
        submission.accepted();
        let preparation = observation.start_timer();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _worker = reservation.start();
            panic!("contained worker panic");
        }));
        assert!(result.is_err());
        observation.record_worker_panic(ticket);
        observation.record_preparation(ticket, preparation, 0, true);
        observation.record_terminal(ticket, CodeServiceTerminal::Reply, None);

        let snapshot = observation.wait_for_workers_and_take();
        let row = snapshot.operation(CodeServiceOperationKind::EnsureLoaded);
        assert_eq!(row.worker_starts(), 1);
        assert_eq!(row.worker_completions(), 1);
        assert_eq!(row.worker_panics(), 1);
        assert_eq!(row.preparation_failures(), 1);
        assert!(snapshot.terminals_conserve());
    }
}
